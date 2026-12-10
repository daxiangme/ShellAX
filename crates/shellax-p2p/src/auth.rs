use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, ensure, Result};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use shellax_p2p_proto::peer::PeerId;
use shellax_p2p_proto::signaling::{AccessModeHint, HostCapabilities};
use shellax_p2p_proto::stream::ControlMsg;
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

pub const DEFAULT_PBKDF2_ITERS: u32 = 210_000;
const AUTH_MAX_FAILURES: u32 = 5;
const AUTH_LOCKOUT_DURATION: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RemoteAccessMode {
    #[default]
    PasswordAndTofu,
    PasswordOnly,
    TofuOnly,
}

impl From<RemoteAccessMode> for AccessModeHint {
    fn from(m: RemoteAccessMode) -> Self {
        match m {
            RemoteAccessMode::PasswordAndTofu => Self::PasswordAndTofu,
            RemoteAccessMode::PasswordOnly => Self::PasswordOnly,
            RemoteAccessMode::TofuOnly => Self::TofuOnly,
        }
    }
}

impl RemoteAccessMode {
    pub fn allows_password(self) -> bool {
        matches!(self, Self::PasswordAndTofu | Self::PasswordOnly)
    }

    pub fn allows_tofu(self) -> bool {
        matches!(self, Self::PasswordAndTofu | Self::TofuOnly)
    }
}

/// PBKDF2-HMAC-SHA256 derived host access key (stored in OS Keychain / encrypted SecretStore).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostPasswordHash {
    pub salt_hex: String,
    pub iters: u32,
    pub key_hex: String,
}

impl HostPasswordHash {
    pub fn create(password: &str) -> Result<Self> {
        ensure!(
            password.len() >= 6,
            "host access password must be at least 6 characters"
        );
        let mut salt = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut salt);
        let key = derive_pbkdf2_sha256(password.as_bytes(), &salt, DEFAULT_PBKDF2_ITERS);
        Ok(Self {
            salt_hex: hex::encode(salt),
            iters: DEFAULT_PBKDF2_ITERS,
            key_hex: hex::encode(key),
        })
    }

    pub fn verify_proof(
        &self,
        nonce: &[u8; 32],
        client_id: &PeerId,
        host_id: &PeerId,
        proof_hex: &str,
    ) -> bool {
        let Ok(key_bytes) = hex::decode(&self.key_hex) else {
            return false;
        };
        if key_bytes.len() != 32 {
            return false;
        }
        let mut key = [0u8; 32];
        key.copy_from_slice(&key_bytes);
        let expected = compute_proof_from_key(&key, nonce, client_id, host_id);
        let Ok(provided) = hex::decode(proof_hex.trim()) else {
            return false;
        };
        if provided.len() != 32 {
            return false;
        }
        expected.ct_eq(&provided).into()
    }
}

pub fn derive_pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let base_mac =
        <HmacSha256 as Mac>::new_from_slice(password).expect("HMAC accepts arbitrary key lengths");
    let mut mac = base_mac.clone();
    mac.update(salt);
    mac.update(&1u32.to_be_bytes());
    let mut u: [u8; 32] = mac.finalize().into_bytes().into();
    let mut t = u;
    for _ in 1..iterations {
        let mut next = base_mac.clone();
        next.update(&u);
        u = next.finalize().into_bytes().into();
        for (dst, src) in t.iter_mut().zip(u.iter()) {
            *dst ^= *src;
        }
    }
    t
}

pub fn compute_proof_from_key(
    auth_key: &[u8; 32],
    nonce: &[u8; 32],
    client_id: &PeerId,
    host_id: &PeerId,
) -> [u8; 32] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(auth_key).expect("HMAC accepts 32-byte key");
    mac.update(b"shellax:auth:v1:");
    mac.update(nonce);
    mac.update(client_id.as_bytes());
    mac.update(host_id.as_bytes());
    mac.finalize().into_bytes().into()
}

pub fn compute_client_password_proof(
    password: &str,
    salt_hex: &str,
    iters: u32,
    nonce_hex: &str,
    client_id: &PeerId,
    host_id: &PeerId,
) -> Result<String> {
    ensure!(
        (10_000..=2_000_000).contains(&iters),
        "unsupported pbkdf2 iteration count {iters}"
    );
    let salt = hex::decode(salt_hex)?;
    let nonce_vec = hex::decode(nonce_hex)?;
    ensure!(nonce_vec.len() == 32, "invalid auth nonce length");
    let mut nonce = [0u8; 32];
    nonce.copy_from_slice(&nonce_vec);
    let key = derive_pbkdf2_sha256(password.as_bytes(), &salt, iters);
    let proof = compute_proof_from_key(&key, &nonce, client_id, host_id);
    Ok(hex::encode(proof))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPeerRecord {
    pub peer_id: PeerId,
    pub alias: String,
    pub trusted_at_unix: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_unix: Option<i64>,
    #[serde(default = "default_true")]
    pub allow_shell: bool,
    #[serde(default = "default_true")]
    pub allow_sftp: bool,
    #[serde(default = "default_true")]
    pub allow_forward: bool,
    #[serde(default = "default_true")]
    pub allow_agent_rpc: bool,
    #[serde(default)]
    pub allowed_dirs: Vec<String>,
    /// Server-minted per-connection SSH ephemeral token (runtime-only, never persisted).
    #[serde(skip)]
    pub session_token: String,
}

fn default_true() -> bool {
    true
}

impl TrustedPeerRecord {
    pub fn new_full(peer_id: PeerId, alias: String) -> Self {
        Self {
            peer_id,
            alias,
            trusted_at_unix: now_unix(),
            expires_at_unix: None,
            allow_shell: true,
            allow_sftp: true,
            allow_forward: true,
            allow_agent_rpc: true,
            allowed_dirs: Vec::new(),
            session_token: String::new(),
        }
    }

    pub fn is_expired(&self, now: i64) -> bool {
        self.expires_at_unix.is_some_and(|exp| exp < now)
    }
}

#[derive(Default, Serialize, Deserialize)]
struct TrustedPeersFile {
    #[serde(default)]
    peers: Vec<TrustedPeerRecord>,
}

#[derive(Debug)]
pub struct TrustedPeerStore {
    path: Option<PathBuf>,
    peers: HashMap<PeerId, TrustedPeerRecord>,
}

impl TrustedPeerStore {
    pub fn in_memory() -> Self {
        Self {
            path: None,
            peers: HashMap::new(),
        }
    }

    pub fn load_or_empty(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let peers = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| toml::from_str::<TrustedPeersFile>(&s).ok())
            .map(|f| {
                f.peers
                    .into_iter()
                    .map(|r| (r.peer_id, r))
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();
        Self {
            path: Some(path),
            peers,
        }
    }

    pub fn get(&self, peer_id: &PeerId) -> Option<&TrustedPeerRecord> {
        self.peers
            .get(peer_id)
            .filter(|r| !r.is_expired(now_unix()))
    }

    pub fn list(&self) -> Vec<TrustedPeerRecord> {
        let now = now_unix();
        self.peers
            .values()
            .filter(|r| !r.is_expired(now))
            .cloned()
            .collect()
    }

    pub fn upsert(&mut self, record: TrustedPeerRecord) -> Result<()> {
        self.peers.insert(record.peer_id, record);
        self.save()
    }

    pub fn remove(&mut self, peer_id: &PeerId) -> Result<bool> {
        let removed = self.peers.remove(peer_id).is_some();
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(&TrustedPeersFile {
            peers: self.peers.values().cloned().collect(),
        })?;
        let tmp = path.with_extension("tmp");
        {
            let mut opts = OpenOptions::new();
            opts.create(true).write(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            f.write_all(body.as_bytes())?;
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TofuDecision {
    AllowOnce,
    TrustForever,
    Deny,
}

#[derive(Debug)]
pub struct TofuPrompt {
    pub peer_id: PeerId,
    pub short_id: String,
    pub alias: String,
    pub os: String,
    pub note: String,
    pub reply: flume::Sender<TofuDecision>,
}

/// Credentials supplied by the outbound client for connecting to a remote peer.
#[derive(Clone, Debug, Default)]
pub struct OutboundAuth {
    pub client_alias: String,
    pub client_os: String,
    pub client_version: String,
    pub password: Option<String>,
    pub allow_tofu_fallback: bool,
    pub tofu_note: String,
}

#[derive(Clone, Debug)]
pub struct AuthSuccess {
    pub ssh_ephemeral_token: String,
    pub trusted_record: TrustedPeerRecord,
}

/// Host-side gatekeeper enforcing `RemoteAccessMode`, fixed password verification,
/// TOFU interactive confirmation, brute-force lockouts, and emergency lock-all.
pub struct HostAuthGate {
    host_id: PeerId,
    host_enabled: AtomicBool,
    locked: AtomicBool,
    access_mode: RwLock<RemoteAccessMode>,
    password_hash: RwLock<Option<HostPasswordHash>>,
    trusted: RwLock<TrustedPeerStore>,
    host_caps: RwLock<HostCapabilities>,
    failures: Mutex<HashMap<PeerId, (u32, Option<Instant>)>>,
    tofu_tx: Option<flume::Sender<TofuPrompt>>,
    tofu_timeout: Duration,
    lock_notify: tokio::sync::watch::Sender<u64>,
}

impl HostAuthGate {
    pub fn new(
        host_id: PeerId,
        trusted_store: TrustedPeerStore,
        tofu_tx: Option<flume::Sender<TofuPrompt>>,
    ) -> Arc<Self> {
        let (lock_notify, _) = tokio::sync::watch::channel(0u64);
        Arc::new(Self {
            host_id,
            host_enabled: AtomicBool::new(false),
            locked: AtomicBool::new(false),
            access_mode: RwLock::new(RemoteAccessMode::PasswordAndTofu),
            password_hash: RwLock::new(None),
            trusted: RwLock::new(trusted_store),
            host_caps: RwLock::new(HostCapabilities::default()),
            failures: Mutex::new(HashMap::new()),
            tofu_tx,
            tofu_timeout: Duration::from_secs(60),
            lock_notify,
        })
    }

    pub fn with_tofu_timeout(mut self, timeout: Duration) -> Self {
        self.tofu_timeout = timeout;
        self
    }

    pub fn host_id(&self) -> PeerId {
        self.host_id
    }

    pub fn set_host_enabled(&self, enabled: bool) {
        self.host_enabled.store(enabled, Ordering::Release);
        if !enabled {
            self.lock_notify.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    pub fn is_host_enabled(&self) -> bool {
        self.host_enabled.load(Ordering::Acquire) && !self.locked.load(Ordering::Acquire)
    }

    pub fn set_locked(&self, locked: bool) {
        self.locked.store(locked, Ordering::Release);
        if locked {
            self.lock_notify.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    pub fn is_locked(&self) -> bool {
        self.locked.load(Ordering::Acquire)
    }

    pub fn subscribe_lock(&self) -> tokio::sync::watch::Receiver<u64> {
        self.lock_notify.subscribe()
    }

    pub fn set_access_mode(&self, mode: RemoteAccessMode) {
        *self.access_mode.write().unwrap() = mode;
    }

    pub fn access_mode(&self) -> RemoteAccessMode {
        *self.access_mode.read().unwrap()
    }

    pub fn set_password_hash(&self, hash: Option<HostPasswordHash>) {
        *self.password_hash.write().unwrap() = hash;
    }

    pub fn set_host_caps(&self, caps: HostCapabilities) {
        *self.host_caps.write().unwrap() = caps;
    }

    pub fn trusted_peers(&self) -> Vec<TrustedPeerRecord> {
        self.trusted.read().unwrap().list()
    }

    pub fn revoke_trusted_peer(&self, peer_id: &PeerId) -> Result<bool> {
        let removed = self.trusted.write().unwrap().remove(peer_id)?;
        if removed {
            self.lock_notify.send_modify(|n| *n = n.wrapping_add(1));
        }
        Ok(removed)
    }

    pub fn authorize_step_hello(
        &self,
        authenticated_peer: PeerId,
        alias: &str,
    ) -> std::result::Result<ControlMsg, ControlMsg> {
        if !self.host_enabled.load(Ordering::Acquire) || self.locked.load(Ordering::Acquire) {
            return Err(ControlMsg::AuthDenied {
                reason: "remote host access is disabled or locked".into(),
                retry_after_secs: None,
            });
        }

        if let Some(secs) = self.check_lockout(&authenticated_peer) {
            return Err(ControlMsg::AuthDenied {
                reason: "too many failed password attempts".into(),
                retry_after_secs: Some(secs),
            });
        }

        if let Some(rec) = self.trusted.read().unwrap().get(&authenticated_peer).cloned() {
            return Ok(self.build_auth_ok(&rec));
        }

        let mode = *self.access_mode.read().unwrap();
        let hash_guard = self.password_hash.read().unwrap();
        let (allow_password, salt_hex, pbkdf2_iters) = match (mode.allows_password(), &*hash_guard) {
            (true, Some(h)) => (true, Some(h.salt_hex.clone()), Some(h.iters)),
            _ => (false, None, None),
        };
        let allow_tofu = mode.allows_tofu() && self.tofu_tx.is_some();

        if !allow_password && !allow_tofu {
            return Err(ControlMsg::AuthDenied {
                reason: "no authentication method available on host".into(),
                retry_after_secs: None,
            });
        }

        let _ = alias;
        let mut nonce = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut nonce);
        Ok(ControlMsg::AuthMethods {
            allow_password,
            allow_tofu,
            salt_hex,
            pbkdf2_iters,
            nonce_hex: hex::encode(nonce),
        })
    }

    pub fn verify_password_step(
        &self,
        authenticated_peer: PeerId,
        alias: &str,
        nonce_hex: &str,
        proof_hex: &str,
    ) -> std::result::Result<(ControlMsg, TrustedPeerRecord), ControlMsg> {
        if !self.is_host_enabled() {
            return Err(ControlMsg::AuthDenied {
                reason: "remote host access is disabled or locked".into(),
                retry_after_secs: None,
            });
        }
        if let Some(secs) = self.check_lockout(&authenticated_peer) {
            return Err(ControlMsg::AuthDenied {
                reason: "too many failed password attempts".into(),
                retry_after_secs: Some(secs),
            });
        }
        let mode = *self.access_mode.read().unwrap();
        if !mode.allows_password() {
            return Err(ControlMsg::AuthDenied {
                reason: "password authentication is disabled".into(),
                retry_after_secs: None,
            });
        }
        let Ok(nonce_vec) = hex::decode(nonce_hex) else {
            return Err(ControlMsg::AuthDenied {
                reason: "invalid challenge nonce".into(),
                retry_after_secs: None,
            });
        };
        if nonce_vec.len() != 32 {
            return Err(ControlMsg::AuthDenied {
                reason: "invalid challenge nonce".into(),
                retry_after_secs: None,
            });
        }
        let mut nonce = [0u8; 32];
        nonce.copy_from_slice(&nonce_vec);

        let verified = self
            .password_hash
            .read()
            .unwrap()
            .as_ref()
            .is_some_and(|h| h.verify_proof(&nonce, &authenticated_peer, &self.host_id, proof_hex));

        if verified {
            self.clear_failures(&authenticated_peer);
            let rec = TrustedPeerRecord::new_full(authenticated_peer, alias.to_string());
            let ok = self.build_auth_ok(&rec);
            Ok((ok, rec))
        } else {
            let retry_after = self.record_failure(authenticated_peer);
            Err(ControlMsg::AuthDenied {
                reason: "invalid host access password".into(),
                retry_after_secs: retry_after,
            })
        }
    }

    pub async fn verify_tofu_step(
        &self,
        authenticated_peer: PeerId,
        alias: String,
        os: String,
        note: String,
    ) -> std::result::Result<(ControlMsg, TrustedPeerRecord), ControlMsg> {
        if !self.is_host_enabled() {
            return Err(ControlMsg::AuthDenied {
                reason: "remote host access is disabled or locked".into(),
                retry_after_secs: None,
            });
        }
        let mode = *self.access_mode.read().unwrap();
        let Some(tx) = self.tofu_tx.as_ref().filter(|_| mode.allows_tofu()) else {
            return Err(ControlMsg::AuthDenied {
                reason: "interactive TOFU approval is disabled".into(),
                retry_after_secs: None,
            });
        };

        let (reply_tx, reply_rx) = flume::bounded(1);
        if tx
            .send_async(TofuPrompt {
                peer_id: authenticated_peer,
                short_id: authenticated_peer.short_id().to_string(),
                alias: alias.clone(),
                os,
                note,
                reply: reply_tx,
            })
            .await
            .is_err()
        {
            return Err(ControlMsg::AuthDenied {
                reason: "host UI unavailable for approval".into(),
                retry_after_secs: None,
            });
        }

        let decision = match tokio::time::timeout(self.tofu_timeout, reply_rx.recv_async()).await {
            Ok(Ok(d)) => d,
            _ => TofuDecision::Deny,
        };

        match decision {
            TofuDecision::AllowOnce => {
                let rec = TrustedPeerRecord::new_full(authenticated_peer, alias);
                Ok((self.build_auth_ok(&rec), rec))
            }
            TofuDecision::TrustForever => {
                let rec = TrustedPeerRecord::new_full(authenticated_peer, alias);
                let _ = self.trusted.write().unwrap().upsert(rec.clone());
                Ok((self.build_auth_ok(&rec), rec))
            }
            TofuDecision::Deny => Err(ControlMsg::AuthDenied {
                reason: "connection rejected by remote user".into(),
                retry_after_secs: None,
            }),
        }
    }

    pub fn build_auth_ok(&self, rec: &TrustedPeerRecord) -> ControlMsg {
        let mut tok = [0u8; 24];
        rand::thread_rng().fill_bytes(&mut tok);
        ControlMsg::AuthOk {
            host_caps: self.host_caps.read().unwrap().clone(),
            ssh_ephemeral_token: hex::encode(tok),
            allow_shell: rec.allow_shell,
            allow_sftp: rec.allow_sftp,
            allow_forward: rec.allow_forward,
            allow_agent_rpc: rec.allow_agent_rpc,
        }
    }

    fn check_lockout(&self, peer: &PeerId) -> Option<u64> {
        let mut map = self.failures.lock().unwrap();
        let now = Instant::now();
        if let Some((count, until)) = map.get_mut(peer) {
            if let Some(deadline) = *until {
                if now < deadline {
                    return Some((deadline - now).as_secs().max(1));
                }
                *count = 0;
                *until = None;
            }
        }
        None
    }

    fn record_failure(&self, peer: PeerId) -> Option<u64> {
        let mut map = self.failures.lock().unwrap();
        let entry = map.entry(peer).or_insert((0, None));
        entry.0 = entry.0.saturating_add(1);
        if entry.0 >= AUTH_MAX_FAILURES {
            entry.1 = Some(Instant::now() + AUTH_LOCKOUT_DURATION);
            Some(AUTH_LOCKOUT_DURATION.as_secs())
        } else {
            None
        }
    }

    fn clear_failures(&self, peer: &PeerId) {
        self.failures.lock().unwrap().remove(peer);
    }
}

pub fn generate_ephemeral_token() -> String {
    let mut b = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut b);
    hex::encode(b)
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Helper to run outbound client step against `AuthMethods`.
pub fn respond_to_auth_methods(
    methods: &ControlMsg,
    auth: &OutboundAuth,
    client_id: &PeerId,
    host_id: &PeerId,
) -> Result<ControlMsg> {
    let ControlMsg::AuthMethods {
        allow_password,
        allow_tofu,
        salt_hex,
        pbkdf2_iters,
        nonce_hex,
    } = methods
    else {
        bail!("expected AuthMethods");
    };

    if *allow_password {
        if let (Some(pw), Some(salt), Some(iters)) =
            (auth.password.as_deref(), salt_hex.as_deref(), *pbkdf2_iters)
        {
            let proof_hex =
                compute_client_password_proof(pw, salt, iters, nonce_hex, client_id, host_id)?;
            return Ok(ControlMsg::AuthPassword { proof_hex });
        }
    }

    if *allow_tofu && auth.allow_tofu_fallback {
        return Ok(ControlMsg::AuthRequestTofu {
            note: auth.tofu_note.clone(),
        });
    }

    bail!("remote host requires password or TOFU approval")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn password_mode_and_lockout_and_tofu_and_global_lock() {
        let host_id = PeerId([0x01; 32]);
        let client_id = PeerId([0x02; 32]);
        let (tofu_tx, tofu_rx) = flume::unbounded();

        let gate = HostAuthGate::new(host_id, TrustedPeerStore::in_memory(), Some(tofu_tx));
        // Disabled by default
        assert!(matches!(
            gate.authorize_step_hello(client_id, "Mac"),
            Err(ControlMsg::AuthDenied { .. })
        ));

        gate.set_host_enabled(true);
        gate.set_password_hash(Some(HostPasswordHash::create("secret123").unwrap()));
        gate.set_access_mode(RemoteAccessMode::PasswordAndTofu);

        // 1. Valid password succeeds
        let m = gate.authorize_step_hello(client_id, "Mac").unwrap();
        let ControlMsg::AuthMethods {
            allow_password,
            allow_tofu,
            salt_hex,
            pbkdf2_iters,
            nonce_hex,
        } = m
        else {
            panic!("expected AuthMethods");
        };
        assert!(allow_password && allow_tofu);
        let proof = compute_client_password_proof(
            "secret123",
            salt_hex.as_deref().unwrap(),
            pbkdf2_iters.unwrap(),
            &nonce_hex,
            &client_id,
            &host_id,
        )
        .unwrap();
        assert!(gate
            .verify_password_step(client_id, "Mac", &nonce_hex, &proof)
            .is_ok());

        // 2. Five wrong passwords trigger lockout
        for i in 0..5 {
            let bad = gate.verify_password_step(client_id, "Mac", &nonce_hex, &"00".repeat(32));
            match bad {
                Err(ControlMsg::AuthDenied {
                    retry_after_secs, ..
                }) => {
                    if i == 4 {
                        assert!(retry_after_secs.is_some());
                    }
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert!(matches!(
            gate.authorize_step_hello(client_id, "Mac"),
            Err(ControlMsg::AuthDenied {
                retry_after_secs: Some(_),
                ..
            })
        ));

        // 3. TOFU mode: TrustForever persists to TrustedPeerStore
        let client_b = PeerId([0x03; 32]);
        gate.set_access_mode(RemoteAccessMode::TofuOnly);
        let m_b = gate.authorize_step_hello(client_b, "Win").unwrap();
        assert!(matches!(
            m_b,
            ControlMsg::AuthMethods {
                allow_password: false,
                allow_tofu: true,
                ..
            }
        ));
        tokio::spawn(async move {
            let prompt = tofu_rx.recv_async().await.unwrap();
            assert_eq!(prompt.peer_id, client_b);
            let _ = prompt.reply.send(TofuDecision::TrustForever);
        });
        assert!(gate
            .verify_tofu_step(client_b, "Win".into(), "windows".into(), "work".into())
            .await
            .is_ok());

        // Now client_b skips challenge directly via whitelist
        assert!(matches!(
            gate.authorize_step_hello(client_b, "Win"),
            Ok(ControlMsg::AuthOk { .. })
        ));

        // 4. Global lock blocks even trusted peers
        gate.set_locked(true);
        assert!(matches!(
            gate.authorize_step_hello(client_b, "Win"),
            Err(ControlMsg::AuthDenied { .. })
        ));
    }
}
