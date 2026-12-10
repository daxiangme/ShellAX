use std::collections::HashSet;

use anyhow::{bail, ensure, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::peer::{PeerId, ShortId};

type HmacSha256 = Hmac<Sha256>;

/// Maximum allowed WebSocket control frame payload on `/api/v1/ws` (16 KiB).
pub const MAX_WS_FRAME_BYTES: usize = 16 * 1024;
/// Allowed clock skew window for HMAC request authentication.
pub const HMAC_WINDOW_SECS: i64 = 60;
/// Minimum required length for `SHELLAX_SERVER_KEY`.
pub const MIN_SERVER_KEY_LEN: usize = 32;

pub const HDR_PEER: &str = "x-shellax-peer";
pub const HDR_TS: &str = "x-shellax-ts";
pub const HDR_SIG: &str = "x-shellax-sig";

/// Enforces minimum length and character diversity for `Server Key`.
pub fn validate_server_key_strength(raw: &str) -> Result<()> {
    ensure!(
        raw.len() >= MIN_SERVER_KEY_LEN,
        "server key must be at least {MIN_SERVER_KEY_LEN} characters"
    );
    ensure!(
        !raw.chars().any(|c| c.is_control() || c.is_whitespace()),
        "server key must not contain whitespace or control characters"
    );
    let unique: HashSet<char> = raw.chars().collect();
    ensure!(
        unique.len() >= 8,
        "server key entropy too low (needs >= 8 distinct characters)"
    );
    Ok(())
}

/// Derives the tenant isolation identifier `SHA-256("ns:" || server_key)`.
pub fn tenant_id(server_key: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"ns:");
    h.update(server_key.as_bytes());
    h.finalize().into()
}

pub fn tenant_hex(server_key: &str) -> String {
    hex::encode(tenant_id(server_key))
}

/// Computes `b64url(HMAC-SHA256(server_key, peer_hex + "\n" + ts + "\n" + method + "\n" + path))`.
pub fn compute_hmac_sig(
    server_key: &str,
    peer: &PeerId,
    ts_unix: i64,
    method: &str,
    path: &str,
) -> String {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(server_key.as_bytes())
        .expect("HMAC accepts arbitrary key lengths");
    mac.update(peer.to_hex().as_bytes());
    mac.update(b"\n");
    mac.update(ts_unix.to_string().as_bytes());
    mac.update(b"\n");
    mac.update(method.to_ascii_uppercase().as_bytes());
    mac.update(b"\n");
    mac.update(path.as_bytes());
    URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
}

pub fn verify_hmac_sig(
    server_key: &str,
    peer: &PeerId,
    ts_unix: i64,
    now_unix: i64,
    method: &str,
    path: &str,
    provided_sig: &str,
) -> bool {
    if (now_unix - ts_unix).abs() > HMAC_WINDOW_SECS {
        return false;
    }
    let expected = compute_hmac_sig(server_key, peer, ts_unix, method, path);
    expected.as_bytes().ct_eq(provided_sig.as_bytes()).into()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RelayTicketClaims {
    peer: String,
    tenant: String,
    exp: i64,
}

/// Signs a short-lived relay ticket: `<b64url(claims_json)>.<b64url(hmac_sha256)>`.
pub fn sign_relay_ticket(
    relay_secret: &[u8; 32],
    peer: &PeerId,
    tenant: &[u8; 32],
    exp_unix: i64,
) -> String {
    let claims = RelayTicketClaims {
        peer: peer.to_hex(),
        tenant: hex::encode(tenant),
        exp: exp_unix,
    };
    let payload = serde_json::to_vec(&claims).expect("RelayTicketClaims serialization");
    let payload_b64 = URL_SAFE_NO_PAD.encode(&payload);
    let mut mac =
        <HmacSha256 as Mac>::new_from_slice(relay_secret).expect("HMAC accepts 32-byte key");
    mac.update(payload_b64.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{payload_b64}.{sig_b64}")
}

/// Verifies a relay ticket's HMAC signature, expiration, and optional peer binding.
pub fn verify_relay_ticket(
    relay_secret: &[u8; 32],
    ticket: &str,
    expected_peer: Option<&PeerId>,
    now_unix: i64,
) -> Result<(PeerId, [u8; 32])> {
    let (payload_b64, sig_b64) = ticket
        .split_once('.')
        .ok_or_else(|| anyhow::anyhow!("malformed relay ticket"))?;
    let mut mac =
        <HmacSha256 as Mac>::new_from_slice(relay_secret).expect("HMAC accepts 32-byte key");
    mac.update(payload_b64.as_bytes());
    let expected_sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    let sig_ok: bool = expected_sig.as_bytes().ct_eq(sig_b64.as_bytes()).into();
    ensure!(sig_ok, "invalid relay ticket signature");

    let payload = URL_SAFE_NO_PAD.decode(payload_b64)?;
    let claims: RelayTicketClaims = serde_json::from_slice(&payload)?;
    ensure!(claims.exp >= now_unix, "relay ticket expired");

    let peer = PeerId::from_hex(&claims.peer)?;
    if let Some(ep) = expected_peer {
        ensure!(peer.ct_eq(ep), "relay ticket peer mismatch");
    }
    let tenant_vec = hex::decode(&claims.tenant)?;
    if tenant_vec.len() != 32 {
        bail!("invalid tenant in relay ticket");
    }
    let mut tenant = [0u8; 32];
    tenant.copy_from_slice(&tenant_vec);
    Ok((peer, tenant))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum HostOsKind {
    #[default]
    Unknown,
    Macos,
    Linux,
    Windows,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AccessModeHint {
    #[default]
    PasswordAndTofu,
    PasswordOnly,
    TofuOnly,
}

/// Minimal agent summary forwarded through `shellax-server`.
///
/// Strictly contains numeric counts and generic CLI names only (never paths, repos, or prompts).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSummary {
    pub running: u16,
    pub waiting: u16,
    pub clis: Vec<String>,
}

impl AgentSummary {
    pub fn sanitize(&mut self) {
        self.clis.truncate(8);
        self.clis.retain(|c| {
            !c.is_empty()
                && c.len() <= 24
                && c.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        });
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostCapabilities {
    pub shells: Vec<String>,
    pub has_docker: bool,
    pub version: String,
}

impl HostCapabilities {
    pub fn sanitize(&mut self) {
        self.shells.truncate(8);
        self.shells.retain(|s| {
            !s.is_empty()
                && s.len() <= 32
                && !s.chars().any(|c| c.is_control() || c == '/' || c == '\\')
        });
        if self.version.len() > 32 {
            self.version.truncate(32);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerSummary {
    pub peer_id: PeerId,
    pub short_id: ShortId,
    pub alias: String,
    pub os: HostOsKind,
    pub arch: String,
    pub host_enabled: bool,
    pub access_mode: AccessModeHint,
    pub direct_addrs: Vec<String>,
    pub capabilities: HostCapabilities,
    pub agent_summary: AgentSummary,
    pub last_seen_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientWsMsg {
    Register {
        alias: String,
        os: HostOsKind,
        arch: String,
        host_enabled: bool,
        access_mode: AccessModeHint,
        direct_addrs: Vec<String>,
        capabilities: HostCapabilities,
        agent_summary: AgentSummary,
    },
    StatusUpdate {
        host_enabled: bool,
        access_mode: AccessModeHint,
        direct_addrs: Vec<String>,
        agent_summary: AgentSummary,
    },
    Ping {
        seq: u64,
        client_ms: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerWsMsg {
    Welcome {
        short_id: ShortId,
        relay_url: String,
        relay_ticket: String,
        server_ts_ms: u64,
        peers: Vec<PeerSummary>,
    },
    PeerUpsert {
        peer: PeerSummary,
    },
    PeerOffline {
        peer_id: PeerId,
    },
    Pong {
        seq: u64,
        client_ms: u64,
        server_ts_ms: u64,
    },
    TicketRefresh {
        relay_ticket: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_and_relay_ticket_checks() {
        let key = "0123456789abcdef0123456789abcdef";
        validate_server_key_strength(key).unwrap();
        assert!(validate_server_key_strength("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").is_err());

        let peer = PeerId([0x11; 32]);
        let sig = compute_hmac_sig(key, &peer, 1_700_000_000, "GET", "/api/v1/ws");
        assert!(verify_hmac_sig(
            key,
            &peer,
            1_700_000_000,
            1_700_000_020,
            "GET",
            "/api/v1/ws",
            &sig
        ));
        assert!(!verify_hmac_sig(
            key,
            &peer,
            1_700_000_000,
            1_700_000_120,
            "GET",
            "/api/v1/ws",
            &sig
        ));

        let secret = [0x77; 32];
        let tenant = tenant_id(key);
        let ticket = sign_relay_ticket(&secret, &peer, &tenant, 2_000_000_000);
        let (p2, t2) = verify_relay_ticket(&secret, &ticket, Some(&peer), 1_700_000_000).unwrap();
        assert_eq!(p2, peer);
        assert_eq!(t2, tenant);
        assert!(verify_relay_ticket(&secret, &ticket, Some(&PeerId([0x22; 32])), 1_700_000_000).is_err());
        assert!(verify_relay_ticket(&secret, &ticket, Some(&peer), 2_000_000_001).is_err());
    }

    #[test]
    fn agent_summary_sanitize_strips_paths() {
        let mut s = AgentSummary {
            running: 2,
            waiting: 1,
            clis: vec![
                "claude".into(),
                "/Users/secret/path".into(),
                "codex-cli".into(),
            ],
        };
        s.sanitize();
        assert_eq!(s.clis, vec!["claude", "codex-cli"]);
    }
}
