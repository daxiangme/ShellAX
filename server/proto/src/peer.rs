use std::fmt;

use anyhow::{bail, Result};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// 32-byte Ed25519 public key identifying a ShellAX P2P peer (client or host).
///
/// Kept as raw bytes to isolate callers from external crypto crate major versions.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PeerId(pub [u8; 32]);

impl PeerId {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    pub fn from_hex(s: &str) -> Result<Self> {
        let raw = hex::decode(s.trim())?;
        if raw.len() != 32 {
            bail!("peer id must be 32 bytes (64 hex chars), got {}", raw.len());
        }
        let mut out = [0u8; 32];
        out.copy_from_slice(&raw);
        Ok(Self(out))
    }

    /// Deterministic 8-digit short ID (`XXXX-XXXX`) for human-friendly display.
    pub fn short_id(&self) -> ShortId {
        let mut h = Sha256::new();
        h.update(b"shellax:short_id:v1:");
        h.update(self.0);
        let d = h.finalize();
        let n = u32::from_be_bytes([d[0], d[1], d[2], d[3]]) % 100_000_000;
        ShortId(n)
    }

    pub fn ct_eq(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerId({})", &self.to_hex()[..12])
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl Serialize for PeerId {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for PeerId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        PeerId::from_hex(&s).map_err(serde::de::Error::custom)
    }
}

/// Human-readable 8-digit short ID formatted as `XXXX-XXXX`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ShortId(u32);

impl ShortId {
    pub fn as_u32(&self) -> u32 {
        self.0
    }

    pub fn parse(s: &str) -> Result<Self> {
        let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.len() != 8 {
            bail!("short id must contain 8 digits");
        }
        let n: u32 = digits.parse()?;
        Ok(Self(n))
    }
}

impl fmt::Display for ShortId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:04}", self.0 / 10_000, self.0 % 10_000)
    }
}

impl Serialize for ShortId {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for ShortId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        ShortId::parse(&s).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_id_roundtrip_and_short_id() {
        let p = PeerId([0x42; 32]);
        let hex_str = p.to_hex();
        assert_eq!(hex_str.len(), 64);
        assert_eq!(PeerId::from_hex(&hex_str).unwrap(), p);

        let sid = p.short_id();
        let formatted = sid.to_string();
        assert_eq!(formatted.len(), 9);
        assert_eq!(formatted.chars().nth(4), Some('-'));
        assert_eq!(ShortId::parse(&formatted).unwrap(), sid);

        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<PeerId>(&json).unwrap(), p);
    }
}
