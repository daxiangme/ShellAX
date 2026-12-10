use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};

use crate::peer::PeerId;
use crate::signaling::HostCapabilities;

pub const P2P_ALPN: &[u8] = b"shellax/p2p/1";
pub const STREAM_PROTO_VERSION: u8 = 1;
pub const MAX_STREAM_META_LEN: usize = 8192;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamKind {
    Control = 0x01,
    SshTunnel = 0x02,
    DirectPty = 0x03,
    TcpForward = 0x04,
    AgentRpc = 0x05,
}

impl StreamKind {
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            0x01 => Ok(Self::Control),
            0x02 => Ok(Self::SshTunnel),
            0x03 => Ok(Self::DirectPty),
            0x04 => Ok(Self::TcpForward),
            0x05 => Ok(Self::AgentRpc),
            other => bail!("unknown stream kind {other:#x}"),
        }
    }
}

/// Binary header at the start of every QUIC bidirectional stream:
/// `[version: u8 = 1][kind: u8][meta_len: u16 BE][meta_json]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamHeader {
    pub kind: StreamKind,
    pub meta_json: String,
}

impl StreamHeader {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let meta = self.meta_json.as_bytes();
        ensure!(
            meta.len() <= MAX_STREAM_META_LEN,
            "stream header meta exceeds {MAX_STREAM_META_LEN} bytes"
        );
        let mut out = Vec::with_capacity(4 + meta.len());
        out.push(STREAM_PROTO_VERSION);
        out.push(self.kind as u8);
        out.extend_from_slice(&(meta.len() as u16).to_be_bytes());
        out.extend_from_slice(meta);
        Ok(out)
    }

    pub fn decode_prefix(prefix: [u8; 4]) -> Result<(StreamKind, usize)> {
        ensure!(
            prefix[0] == STREAM_PROTO_VERSION,
            "unsupported stream header version {}",
            prefix[0]
        );
        let kind = StreamKind::from_u8(prefix[1])?;
        let meta_len = u16::from_be_bytes([prefix[2], prefix[3]]) as usize;
        ensure!(
            meta_len <= MAX_STREAM_META_LEN,
            "stream header meta too large ({meta_len})"
        );
        Ok((kind, meta_len))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlMsg {
    Hello {
        client_peer_id: PeerId,
        client_alias: String,
        os: String,
        version: String,
    },
    AuthMethods {
        allow_password: bool,
        allow_tofu: bool,
        salt_hex: Option<String>,
        pbkdf2_iters: Option<u32>,
        nonce_hex: String,
    },
    AuthPassword {
        proof_hex: String,
    },
    AuthRequestTofu {
        note: String,
    },
    AuthOk {
        host_caps: HostCapabilities,
        ssh_ephemeral_token: String,
        allow_shell: bool,
        allow_sftp: bool,
        allow_forward: bool,
        allow_agent_rpc: bool,
    },
    AuthDenied {
        reason: String,
        retry_after_secs: Option<u64>,
    },
    HostLocked {
        reason: String,
    },
    Ping {
        seq: u64,
    },
    Pong {
        seq: u64,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_header_roundtrip() {
        let h = StreamHeader {
            kind: StreamKind::SshTunnel,
            meta_json: r#"{"token":"abc"}"#.into(),
        };
        let bytes = h.encode().unwrap();
        let prefix: [u8; 4] = bytes[..4].try_into().unwrap();
        let (kind, len) = StreamHeader::decode_prefix(prefix).unwrap();
        assert_eq!(kind, StreamKind::SshTunnel);
        assert_eq!(len, h.meta_json.len());
        assert_eq!(&bytes[4..4 + len], h.meta_json.as_bytes());
    }
}
