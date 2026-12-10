use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NetworkRouteMode {
    /// P2P direct preferred with automatic fallback to TCP 443 relay.
    #[default]
    Auto,
    /// Disable UDP hole-punching and force relay over TCP 443.
    ForceRelay,
    /// Connect to relay via configured system/HTTP/SOCKS5 proxy.
    RelayViaProxy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    #[default]
    Direct,
    System,
    Manual,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ProxyConfig {
    pub mode: ProxyMode,
    pub manual_url: Option<String>,
}

impl ProxyConfig {
    pub fn resolve_url(&self) -> Option<String> {
        match self.mode {
            ProxyMode::Direct => None,
            ProxyMode::System => detect_system_proxy(),
            ProxyMode::Manual => self
                .manual_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(normalize_proxy_url),
        }
    }
}

fn normalize_proxy_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    }
}

pub fn parse_scutil_proxy_output(out: &str) -> Option<String> {
    let mut kv = HashMap::new();
    for line in out.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        kv.insert(k.trim(), v.trim());
    }
    let pick = |enable_key: &str, host_key: &str, port_key: &str, scheme: &str| {
        if kv.get(enable_key).copied() != Some("1") {
            return None;
        }
        let host = kv.get(host_key).copied()?.trim();
        let port = kv.get(port_key).copied()?.trim();
        if host.is_empty() || port.is_empty() || port == "0" {
            return None;
        }
        let host_fmt = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        Some(format!("{scheme}://{host_fmt}:{port}"))
    };
    pick("HTTPSEnable", "HTTPSProxy", "HTTPSPort", "http")
        .or_else(|| pick("HTTPEnable", "HTTPProxy", "HTTPPort", "http"))
        .or_else(|| pick("SOCKSEnable", "SOCKSProxy", "SOCKSPort", "socks5"))
}

#[cfg(target_os = "windows")]
fn parse_windows_proxy_server(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if !s.contains('=') {
        return Some(normalize_proxy_url(s));
    }
    let mut https_val = None;
    let mut http_val = None;
    let mut socks_val = None;
    for part in s.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        match k.trim().to_ascii_lowercase().as_str() {
            "https" => https_val = Some(normalize_proxy_url(val)),
            "http" => http_val = Some(normalize_proxy_url(val)),
            "socks" => socks_val = Some(format!("socks5://{val}")),
            _ => {}
        }
    }
    https_val.or(http_val).or(socks_val)
}

pub fn detect_system_proxy() -> Option<String> {
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(normalize_proxy_url(trimmed));
            }
        }
    }

    #[cfg(target_os = "macos")]
    if let Ok(out) = std::process::Command::new("scutil").arg("--proxy").output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some(url) = parse_scutil_proxy_output(&text) {
                return Some(url);
            }
        }
    }

    #[cfg(target_os = "windows")]
    if let Ok(out) = std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
        ])
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut enabled = false;
            let mut server = None;
            for line in text.lines() {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 3 && cols[0].eq_ignore_ascii_case("ProxyEnable") {
                    enabled = cols.last().copied() == Some("0x1") || cols.last().copied() == Some("1");
                } else if cols.len() >= 3 && cols[0].eq_ignore_ascii_case("ProxyServer") {
                    server = Some(cols[2..].join(" "));
                }
            }
            if enabled {
                if let Some(raw) = server {
                    if let Some(url) = parse_windows_proxy_server(&raw) {
                        return Some(url);
                    }
                }
            }
        }
    }

    None
}

pub async fn dial_tcp_with_proxy(
    target_host: &str,
    target_port: u16,
    proxy: &ProxyConfig,
) -> Result<TcpStream> {
    let Some(proxy_raw) = proxy.resolve_url() else {
        return TcpStream::connect((target_host, target_port))
            .await
            .with_context(|| format!("connect {target_host}:{target_port}"));
    };

    let parsed = url::Url::parse(&normalize_proxy_url(&proxy_raw))
        .with_context(|| format!("invalid proxy URL: {proxy_raw}"))?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    let proxy_host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("proxy URL missing host: {proxy_raw}"))?
        .trim_matches(['[', ']'])
        .to_string();
    let default_port = match scheme.as_str() {
        "https" => 443,
        "socks5" | "socks5h" | "socks" => 1080,
        _ => 8080,
    };
    let proxy_port = parsed.port().unwrap_or(default_port);

    let mut stream = TcpStream::connect((proxy_host.as_str(), proxy_port))
        .await
        .with_context(|| format!("connect proxy {proxy_host}:{proxy_port}"))?;

    let user = (!parsed.username().is_empty()).then(|| {
        (
            parsed.username().to_string(),
            parsed.password().unwrap_or("").to_string(),
        )
    });

    match scheme.as_str() {
        "http" | "https" => {
            let target_authority = if target_host.contains(':') && !target_host.starts_with('[') {
                format!("[{target_host}]:{target_port}")
            } else {
                format!("{target_host}:{target_port}")
            };
            let mut req = format!(
                "CONNECT {target_authority} HTTP/1.1\r\nHost: {target_authority}\r\nProxy-Connection: keep-alive\r\n"
            );
            if let Some((u, p)) = user {
                let token = base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}"));
                req.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
            }
            req.push_str("\r\n");
            stream.write_all(req.as_bytes()).await?;

            let mut buf = Vec::with_capacity(512);
            let mut byte = [0u8; 1];
            loop {
                let n = stream.read(&mut byte).await?;
                if n == 0 {
                    bail!("HTTP proxy closed connection during CONNECT");
                }
                buf.push(byte[0]);
                if buf.ends_with(b"\r\n\r\n") {
                    break;
                }
                if buf.len() > 8192 {
                    bail!("HTTP proxy CONNECT response header too large");
                }
            }
            let head = String::from_utf8_lossy(&buf);
            let status_line = head.lines().next().unwrap_or("");
            if !status_line.contains(" 200 ") {
                bail!("HTTP proxy CONNECT failed: {status_line}");
            }
            Ok(stream)
        }
        "socks5" | "socks5h" | "socks" => {
            if user.is_some() {
                stream.write_all(&[0x05, 0x02, 0x00, 0x02]).await?;
            } else {
                stream.write_all(&[0x05, 0x01, 0x00]).await?;
            }
            let mut method_resp = [0u8; 2];
            stream.read_exact(&mut method_resp).await?;
            if method_resp[0] != 0x05 {
                bail!("invalid SOCKS5 version {}", method_resp[0]);
            }
            match method_resp[1] {
                0x00 => {}
                0x02 => {
                    let (u, p) = user.ok_or_else(|| anyhow!("SOCKS5 proxy requires auth"))?;
                    let ub = u.as_bytes();
                    let pb = p.as_bytes();
                    if ub.len() > 255 || pb.len() > 255 {
                        bail!("SOCKS5 credentials exceed 255 bytes");
                    }
                    let mut auth = Vec::with_capacity(3 + ub.len() + pb.len());
                    auth.push(0x01);
                    auth.push(ub.len() as u8);
                    auth.extend_from_slice(ub);
                    auth.push(pb.len() as u8);
                    auth.extend_from_slice(pb);
                    stream.write_all(&auth).await?;
                    let mut auth_resp = [0u8; 2];
                    stream.read_exact(&mut auth_resp).await?;
                    if auth_resp[1] != 0x00 {
                        bail!("SOCKS5 authentication failed");
                    }
                }
                m => bail!("SOCKS5 proxy rejected auth methods (chosen={m})"),
            }

            let clean_host = target_host.trim_matches(['[', ']']);
            let mut req = Vec::with_capacity(10 + clean_host.len());
            req.extend_from_slice(&[0x05, 0x01, 0x00]);
            if let Ok(ip) = clean_host.parse::<IpAddr>() {
                match ip {
                    IpAddr::V4(v4) => {
                        req.push(0x01);
                        req.extend_from_slice(&v4.octets());
                    }
                    IpAddr::V6(v6) => {
                        req.push(0x04);
                        req.extend_from_slice(&v6.octets());
                    }
                }
            } else {
                let hb = clean_host.as_bytes();
                if hb.len() > 255 {
                    bail!("target hostname too long for SOCKS5");
                }
                req.push(0x03);
                req.push(hb.len() as u8);
                req.extend_from_slice(hb);
            }
            req.extend_from_slice(&target_port.to_be_bytes());
            stream.write_all(&req).await?;

            let mut reply = [0u8; 4];
            stream.read_exact(&mut reply).await?;
            if reply[0] != 0x05 || reply[1] != 0x00 {
                bail!("SOCKS5 CONNECT failed (rep={})", reply[1]);
            }
            let tail_len = match reply[3] {
                0x01 => 4 + 2,
                0x04 => 16 + 2,
                0x03 => {
                    let mut len = [0u8; 1];
                    stream.read_exact(&mut len).await?;
                    len[0] as usize + 2
                }
                atyp => bail!("SOCKS5 unknown ATYP {atyp}"),
            };
            let mut discard = vec![0u8; tail_len];
            stream.read_exact(&mut discard).await?;
            Ok(stream)
        }
        other => bail!("unsupported proxy scheme: {other}"),
    }
}

/// Returns `true` if a network interface name belongs to a known VPN / TUN / container bridge.
pub fn is_virtual_interface_name(name: &str) -> bool {
    let l = name.trim().to_ascii_lowercase();
    l.starts_with("utun")
        || l.starts_with("tun")
        || l.starts_with("tap")
        || l.starts_with("docker")
        || l.starts_with("veth")
        || l.starts_with("br-")
        || l.starts_with("wg")
        || l.contains("clash")
        || l.contains("mihomo")
        || l.contains("wintun")
        || l.contains("tailscale")
        || l.contains("zerotier")
}

/// Returns `true` if `ip` should not be advertised as a direct P2P candidate
/// (loopback, unspecified, link-local, multicast, or Clash Fake-IP `198.18.0.0/15`).
pub fn is_excluded_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_excluded_ipv4(v4),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
        }
    }
}

fn is_excluded_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    let is_clash_fake_ip = o[0] == 198 && (o[1] == 18 || o[1] == 19); // 198.18.0.0/15
    v4.is_loopback()
        || v4.is_unspecified()
        || v4.is_link_local()
        || v4.is_multicast()
        || v4.is_broadcast()
        || is_clash_fake_ip
}

pub fn filter_direct_addrs(addrs: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    addrs
        .into_iter()
        .filter(|sa| sa.port() != 0 && !is_excluded_ip(sa.ip()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_clash_fake_ip_and_virtual_nics() {
        assert!(is_virtual_interface_name("utun4"));
        assert!(is_virtual_interface_name("Mihomo-TUN"));
        assert!(is_virtual_interface_name("Wintun"));
        assert!(is_virtual_interface_name("docker0"));
        assert!(!is_virtual_interface_name("en0"));
        assert!(!is_virtual_interface_name("eth0"));

        let addrs: Vec<SocketAddr> = vec![
            "198.18.0.5:41234".parse().unwrap(),
            "198.19.255.1:41234".parse().unwrap(),
            "127.0.0.1:41234".parse().unwrap(),
            "169.254.10.2:41234".parse().unwrap(),
            "[fe80::1]:41234".parse().unwrap(),
            "192.168.1.42:41234".parse().unwrap(),
            "203.0.113.9:41234".parse().unwrap(),
        ];
        let kept = filter_direct_addrs(addrs);
        assert_eq!(
            kept,
            vec![
                "192.168.1.42:41234".parse().unwrap(),
                "203.0.113.9:41234".parse().unwrap(),
            ]
        );
    }

    #[test]
    fn parses_scutil_proxy_https_then_socks() {
        let sample = r#"
<dictionary> {
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 7890
  HTTPSProxy : 127.0.0.1
  SOCKSEnable : 1
  SOCKSPort : 7891
  SOCKSProxy : 127.0.0.1
}
"#;
        assert_eq!(
            parse_scutil_proxy_output(sample),
            Some("http://127.0.0.1:7890".into())
        );

        let socks_only = r#"
<dictionary> {
  HTTPSEnable : 0
  SOCKSEnable : 1
  SOCKSPort : 1080
  SOCKSProxy : 127.0.0.1
}
"#;
        assert_eq!(
            parse_scutil_proxy_output(socks_only),
            Some("socks5://127.0.0.1:1080".into())
        );
    }

    #[test]
    fn proxy_config_resolves_direct_and_manual() {
        let direct = ProxyConfig {
            mode: ProxyMode::Direct,
            manual_url: Some("http://127.0.0.1:7890".into()),
        };
        assert_eq!(direct.resolve_url(), None);

        let manual_no_scheme = ProxyConfig {
            mode: ProxyMode::Manual,
            manual_url: Some(" 127.0.0.1:7890 ".into()),
        };
        assert_eq!(
            manual_no_scheme.resolve_url(),
            Some("http://127.0.0.1:7890".into())
        );

        let manual_socks = ProxyConfig {
            mode: ProxyMode::Manual,
            manual_url: Some("socks5://127.0.0.1:1080".into()),
        };
        assert_eq!(
            manual_socks.resolve_url(),
            Some("socks5://127.0.0.1:1080".into())
        );
    }
}
