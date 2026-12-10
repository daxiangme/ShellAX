use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use shellax_p2p_proto::peer::PeerId;
use shellax_p2p_proto::signaling::{
    sign_relay_ticket, tenant_id, validate_server_key_strength, verify_hmac_sig,
    verify_relay_ticket,
};

const SERVER_KEY_FILE: &str = "server.key";
pub const RELAY_TICKET_TTL_SECS: i64 = 3600;

#[derive(Serialize, Deserialize)]
struct PersistedKeys {
    server_key: String,
    relay_secret_hex: String,
}

#[derive(Debug)]
pub struct AuthState {
    server_key: String,
    tenant: [u8; 32],
    relay_secret: [u8; 32],
}

impl AuthState {
    pub fn load_or_init(data_dir: &Path, explicit_server_key: Option<&str>) -> Result<Self> {
        let key_path = data_dir.join(SERVER_KEY_FILE);
        let (server_key, relay_secret) = if let Some(explicit) =
            explicit_server_key.map(str::trim).filter(|s| !s.is_empty())
        {
            validate_server_key_strength(explicit)
                .context("SHELLAX_SERVER_KEY rejected by strength check")?;
            let relay_secret = if key_path.is_file() {
                load_persisted_relay_secret(&key_path).unwrap_or_else(|_| random_secret_32())
            } else {
                random_secret_32()
            };
            persist_keys(&key_path, explicit, &relay_secret)?;
            (explicit.to_string(), relay_secret)
        } else if key_path.is_file() {
            let text = std::fs::read_to_string(&key_path).context("read server.key")?;
            let pk: PersistedKeys = serde_json::from_str(&text).context("parse server.key")?;
            validate_server_key_strength(&pk.server_key)?;
            let sec_bytes = hex::decode(&pk.relay_secret_hex)?;
            anyhow::ensure!(sec_bytes.len() == 32, "invalid relay_secret length");
            let mut relay_secret = [0u8; 32];
            relay_secret.copy_from_slice(&sec_bytes);
            (pk.server_key, relay_secret)
        } else {
            let mut raw = [0u8; 32];
            rand::thread_rng().fill_bytes(&mut raw);
            let server_key = URL_SAFE_NO_PAD.encode(raw);
            let relay_secret = random_secret_32();
            persist_keys(&key_path, &server_key, &relay_secret)?;
            (server_key, relay_secret)
        };

        let tenant = tenant_id(&server_key);
        Ok(Self {
            server_key,
            tenant,
            relay_secret,
        })
    }

    pub fn server_key(&self) -> &str {
        &self.server_key
    }

    pub fn tenant(&self) -> &[u8; 32] {
        &self.tenant
    }

    pub fn verify_ws_auth(
        &self,
        peer: &PeerId,
        ts_unix: i64,
        method: &str,
        path: &str,
        provided_sig: &str,
    ) -> Option<[u8; 32]> {
        let now = now_unix();
        if verify_hmac_sig(
            &self.server_key,
            peer,
            ts_unix,
            now,
            method,
            path,
            provided_sig,
        ) {
            Some(self.tenant)
        } else {
            None
        }
    }

    pub fn issue_relay_ticket(&self, peer: &PeerId, tenant: &[u8; 32]) -> String {
        let exp = now_unix() + RELAY_TICKET_TTL_SECS;
        sign_relay_ticket(&self.relay_secret, peer, tenant, exp)
    }

    pub fn verify_relay_ticket(&self, ticket: &str, peer: &PeerId) -> Result<[u8; 32]> {
        let (_, tenant) = verify_relay_ticket(&self.relay_secret, ticket, Some(peer), now_unix())?;
        Ok(tenant)
    }
}

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn random_secret_32() -> [u8; 32] {
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    b
}

fn load_persisted_relay_secret(path: &Path) -> Result<[u8; 32]> {
    let text = std::fs::read_to_string(path)?;
    let pk: PersistedKeys = serde_json::from_str(&text)?;
    let bytes = hex::decode(pk.relay_secret_hex)?;
    anyhow::ensure!(bytes.len() == 32);
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

fn persist_keys(path: &Path, server_key: &str, relay_secret: &[u8; 32]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(&PersistedKeys {
        server_key: server_key.to_string(),
        relay_secret_hex: hex::encode(relay_secret),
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
