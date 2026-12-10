use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use serde::{Deserialize, Serialize};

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
}
