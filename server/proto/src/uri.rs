use std::collections::HashSet;

use anyhow::{bail, ensure, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::signaling::validate_server_key_strength;

pub const DEFAULT_TCP_PORT: u16 = 443;
pub const DEFAULT_UDP_PORT: u16 = 3478;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TlsMode {
    /// Self-signed / pinned certificate verified by SPKI SHA-256 fingerprint (`fp`).
    #[default]
    Pin,
    /// Public CA / ACME certificate verified against system/webpki roots.
    Ca,
}

impl TlsMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pin => "pin",
            Self::Ca => "ca",
        }
    }
}

/// Parsed `shellax://v1/<host>[:<port>]?k=<key>&fp=<b64url>[&udp=3478][&mode=pin|ca]` link.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerUri {
    pub host: String,
    pub port: u16,
    pub server_key: String,
    pub cert_pin_sha256: Option<[u8; 32]>,
    pub udp_port: u16,
    pub tls_mode: TlsMode,
}

impl ServerUri {
    pub fn https_origin(&self) -> String {
        if self.host.contains(':') {
            format!("https://[{}]:{}", self.host, self.port)
        } else {
            format!("https://{}:{}", self.host, self.port)
        }
    }

    pub fn wss_url(&self) -> String {
        if self.host.contains(':') {
            format!("wss://[{}]:{}/api/v1/ws", self.host, self.port)
        } else {
            format!("wss://{}:{}/api/v1/ws", self.host, self.port)
        }
    }

    pub fn relay_url(&self) -> String {
        if self.host.contains(':') {
            format!("https://[{}]:{}", self.host, self.port)
        } else {
            format!("https://{}:{}", self.host, self.port)
        }
    }

    pub fn to_uri_string(&self) -> String {
        let host_part = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let mut params = vec![format!("k={}", pct_encode(&self.server_key))];
        if let Some(fp) = &self.cert_pin_sha256 {
            params.push(format!("fp={}", URL_SAFE_NO_PAD.encode(fp)));
        }
        if self.udp_port != DEFAULT_UDP_PORT {
            params.push(format!("udp={}", self.udp_port));
        }
        params.push(format!("mode={}", self.tls_mode.as_str()));
        format!("shellax://v1/{host_part}:{}?{}", self.port, params.join("&"))
    }

    pub fn parse(raw: &str) -> Result<Self> {
        let raw = raw.trim();
        let rest = raw
            .strip_prefix("shellax://")
            .ok_or_else(|| anyhow::anyhow!("URI must start with shellax://"))?;
        let rest = rest
            .strip_prefix("v1/")
            .ok_or_else(|| anyhow::anyhow!("unsupported shellax URI version (expected v1/)"))?;
        let (host_port, query) = rest
            .split_once('?')
            .ok_or_else(|| anyhow::anyhow!("shellax URI missing query parameters"))?;
        let host_port = host_port.trim_end_matches('/');

        let (host, port) = if let Some(v6) = host_port.strip_prefix('[') {
            let (h, tail) = v6
                .split_once(']')
                .ok_or_else(|| anyhow::anyhow!("invalid IPv6 host in shellax URI"))?;
            let p = match tail.strip_prefix(':') {
                Some(ps) => parse_port(ps)?,
                None if tail.is_empty() => DEFAULT_TCP_PORT,
                None => bail!("invalid host suffix in shellax URI"),
            };
            (h.to_string(), p)
        } else {
            match host_port.rsplit_once(':') {
                Some((h, ps)) => (h.to_string(), parse_port(ps)?),
                None => (host_port.to_string(), DEFAULT_TCP_PORT),
            }
        };

        ensure!(
            !host.is_empty()
                && !host
                    .chars()
                    .any(|c| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '@' | ';' | '\'')),
            "invalid host in shellax URI"
        );

        let mut server_key: Option<String> = None;
        let mut cert_pin_sha256: Option<[u8; 32]> = None;
        let mut udp_port: u16 = DEFAULT_UDP_PORT;
        let mut tls_mode: Option<TlsMode> = None;
        let mut seen_keys = HashSet::new();

        for pair in query.split('&').filter(|s| !s.is_empty()) {
            let (k, v) = pair
                .split_once('=')
                .ok_or_else(|| anyhow::anyhow!("malformed query parameter in shellax URI"))?;
            ensure!(
                seen_keys.insert(k),
                "duplicate query parameter {k:?} in shellax URI"
            );
            match k {
                "k" => {
                    let decoded = pct_decode(v)?;
                    validate_server_key_strength(&decoded)?;
                    server_key = Some(decoded);
                }
                "fp" => {
                    let bytes = URL_SAFE_NO_PAD
                        .decode(v)
                        .map_err(|e| anyhow::anyhow!("invalid fp base64url: {e}"))?;
                    ensure!(bytes.len() == 32, "fp must decode to 32-byte SHA-256");
                    let mut arr = [0u8; 32];
                    arr.copy_from_slice(&bytes);
                    cert_pin_sha256 = Some(arr);
                }
                "udp" => {
                    udp_port = parse_port(v)?;
                }
                "mode" => {
                    tls_mode = Some(match v {
                        "pin" => TlsMode::Pin,
                        "ca" => TlsMode::Ca,
                        other => bail!("unsupported tls mode {other:?}"),
                    });
                }
                other => bail!("unknown shellax URI parameter {other:?}"),
            }
        }

        let server_key =
            server_key.ok_or_else(|| anyhow::anyhow!("shellax URI missing required 'k' parameter"))?;
        let tls_mode = tls_mode.unwrap_or_else(|| {
            if cert_pin_sha256.is_some() {
                TlsMode::Pin
            } else {
                TlsMode::Ca
            }
        });
        if tls_mode == TlsMode::Pin && cert_pin_sha256.is_none() {
            bail!("mode=pin requires 'fp' certificate SPKI SHA-256 fingerprint");
        }

        Ok(Self {
            host,
            port,
            server_key,
            cert_pin_sha256,
            udp_port,
            tls_mode,
        })
    }
}

fn parse_port(s: &str) -> Result<u16> {
    let p: u16 = s.parse()?;
    ensure!(p > 0, "port must be 1..=65535");
    Ok(p)
}

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn pct_decode(s: &str) -> Result<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            ensure!(i + 2 < b.len(), "truncated percent escape");
            let hex_str = std::str::from_utf8(&b[i + 1..i + 3])?;
            let v = u8::from_str_radix(hex_str, 16)?;
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Ok(String::from_utf8(out)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_roundtrip_pin_and_ca() {
        let key = "aB3dE5fG7hJ9kL1mN3pQ5rS7tU9vW1xY3z";
        let fp = [0xABu8; 32];
        let uri = ServerUri {
            host: "1.2.3.4".into(),
            port: 443,
            server_key: key.into(),
            cert_pin_sha256: Some(fp),
            udp_port: 3478,
            tls_mode: TlsMode::Pin,
        };
        let encoded = uri.to_uri_string();
        let parsed = ServerUri::parse(&encoded).unwrap();
        assert_eq!(parsed, uri);
        assert_eq!(parsed.wss_url(), "wss://1.2.3.4:443/api/v1/ws");
        assert_eq!(parsed.relay_url(), "https://1.2.3.4:443");

        let v6 = ServerUri::parse(&format!(
            "shellax://v1/[2001:db8::1]:8443?k={key}&mode=ca&udp=4000"
        ))
        .unwrap();
        assert_eq!(v6.host, "2001:db8::1");
        assert_eq!(v6.port, 8443);
        assert_eq!(v6.udp_port, 4000);
        assert_eq!(v6.tls_mode, TlsMode::Ca);
    }

    #[test]
    fn uri_rejects_weak_key_or_missing_fp() {
        assert!(ServerUri::parse("shellax://v1/1.2.3.4?k=short&mode=ca").is_err());
        assert!(ServerUri::parse(
            "shellax://v1/1.2.3.4?k=aB3dE5fG7hJ9kL1mN3pQ5rS7tU9vW1xY3z&mode=pin"
        )
        .is_err());
    }
}
