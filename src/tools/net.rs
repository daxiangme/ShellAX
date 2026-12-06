//! Network calculations, public-IP geolocation, TCP latency, TLS cert inspection, DNS lookup, and HTTP/TCP probe.
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};

use super::{Args, Output, Row, RowFmt, Tone};
use crate::i18n::{t, tf};

fn tr(en: &'static str, zh: &'static str) -> &'static str {
    match crate::i18n::current() {
        crate::i18n::Lang::ZhCn => zh,
        crate::i18n::Lang::En => en,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Public,
    Private,
    Loopback,
    LinkLocal,
    Multicast,
    Unspecified,
    Reserved,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Public => t("tools.net_kind_public"),
            Self::Private => t("tools.net_kind_private"),
            Self::Loopback => t("tools.net_kind_loopback"),
            Self::LinkLocal => t("tools.net_kind_link"),
            Self::Multicast => t("tools.net_kind_multicast"),
            Self::Unspecified => t("tools.net_kind_unspecified"),
            Self::Reserved => t("tools.net_kind_reserved"),
        }
    }
    fn queries_geo(self) -> bool {
        self == Self::Public
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Geo {
    country: String,
    region: String,
    city: String,
    isp: String,
}

const GEO_CACHE_MAX: usize = 512;
static GEO_CACHE: Mutex<Option<HashMap<String, Geo>>> = Mutex::new(None);

fn kind_of(ip: IpAddr) -> Kind {
    match ip {
        IpAddr::V4(v) => kind_v4(v),
        IpAddr::V6(v) => kind_v6(v),
    }
}

fn kind_v4(v: Ipv4Addr) -> Kind {
    let o = v.octets();
    if v.is_unspecified() {
        Kind::Unspecified
    } else if v.is_loopback() {
        Kind::Loopback
    } else if v.is_private() || (o[0] == 100 && (o[1] & 0xc0) == 64) {
        Kind::Private
    } else if v.is_link_local() {
        Kind::LinkLocal
    } else if v.is_multicast() || v.is_broadcast() {
        Kind::Multicast
    } else if is_reserved_v4(o) {
        Kind::Reserved
    } else {
        Kind::Public
    }
}

fn is_reserved_v4(o: [u8; 4]) -> bool {
    // TEST-NET, benchmarking, IETF protocol assignments.
    (o[0] == 192 && o[1] == 0 && o[2] == 2)
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
        || (o[0] == 198 && o[1] >= 18 && o[1] <= 19)
        || o[0] == 0
        || o[0] >= 240
}

fn kind_v6(v: Ipv6Addr) -> Kind {
    let s = v.segments();
    if v.is_unspecified() {
        Kind::Unspecified
    } else if v.is_loopback() {
        Kind::Loopback
    } else if (s[0] & 0xfe00) == 0xfc00 {
        Kind::Private
    } else if (s[0] & 0xffc0) == 0xfe80 {
        Kind::LinkLocal
    } else if v.is_multicast() {
        Kind::Multicast
    } else if s[0] == 0x2001 && s[1] == 0x0db8 {
        Kind::Reserved
    } else {
        Kind::Public
    }
}

fn parse_ip(s: &str) -> Result<IpAddr> {
    let s = s.trim();
    if s.is_empty() {
        bail!(t("tools.net_need_ip"));
    }
    s.parse::<IpAddr>()
        .or_else(|_| {
            s.split_once('/')
                .map(|(ip, _)| ip)
                .unwrap_or(s)
                .parse::<IpAddr>()
        })
        .map_err(|_| anyhow::anyhow!(tf("tools.net_bad_ip", &[("v", &s)])))
}

pub fn lookup_rows(a: &Args) -> Result<Output> {
    let mut rows = Vec::new();
    if a.on("mine") {
        let geo = fetch_geo("")?;
        rows.push(Row::kv(t("tools.net_address"), &geo.ip).primary());
        rows.push(Row::kv(t("tools.net_kind"), Kind::Public.label()).tag(t("tools.net_kind_public"), Tone::Good));
        push_geo(&mut rows, &geo.place);
        return Ok(Output::kv(rows, RowFmt::Colon));
    }
    let ip = parse_ip(a.get("input"))?;
    let kind = kind_of(ip);
    rows.push(Row::kv(t("tools.net_address"), ip.to_string()).primary());
    rows.push(Row::kv(t("tools.net_version"), if ip.is_ipv4() { "IPv4" } else { "IPv6" }));
    rows.push(Row::kv(t("tools.net_kind"), kind.label()));
    if kind.queries_geo() {
        match fetch_geo(&ip.to_string()) {
            Ok(g) => push_geo(&mut rows, &g.place),
            Err(e) => {
                rows.push(
                    Row::kv(t("tools.net_geo"), e.to_string()).tone(Tone::Warn),
                );
            }
        }
    }
    Ok(Output::kv(rows, RowFmt::Colon))
}

struct Fetched {
    ip: String,
    place: Geo,
}

fn push_geo(rows: &mut Vec<Row>, g: &Geo) {
    if !g.country.is_empty() {
        rows.push(Row::kv(t("tools.net_country"), &g.country));
    }
    if !g.region.is_empty() {
        rows.push(Row::kv(t("tools.net_region"), &g.region));
    }
    if !g.city.is_empty() {
        rows.push(Row::kv(t("tools.net_city"), &g.city));
    }
    if !g.isp.is_empty() {
        rows.push(Row::kv(t("tools.net_isp"), &g.isp));
    }
}

fn fetch_geo(ip: &str) -> Result<Fetched> {
    if !ip.is_empty() {
        if let Some(hit) = GEO_CACHE
            .lock()
            .ok()
            .and_then(|g| g.as_ref().and_then(|m| m.get(ip).cloned()))
        {
            return Ok(Fetched {
                ip: ip.to_string(),
                place: hit,
            });
        }
    }
    let url = if ip.is_empty() {
        "https://ipwho.is/".to_string()
    } else {
        format!("https://ipwho.is/{ip}")
    };
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(8))
        .build();
    let body = agent
        .get(&url)
        .call()
        .map_err(|e| anyhow::anyhow!(tf("tools.net_geo_failed", &[("e", &e.to_string())])))?
        .into_string()
        .map_err(|e| anyhow::anyhow!(tf("tools.net_geo_failed", &[("e", &e.to_string())])))?;
    let v: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| anyhow::anyhow!(tf("tools.net_geo_failed", &[("e", &e.to_string())])))?;
    if v.get("success").and_then(|s| s.as_bool()) == Some(false) {
        let msg = v
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("lookup failed");
        bail!(tf("tools.net_geo_failed", &[("e", &msg)]));
    }
    let place = Geo {
        country: text_of(&v, "country"),
        region: text_of(&v, "region"),
        city: text_of(&v, "city"),
        isp: v
            .pointer("/connection/isp")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string(),
    };
    let got = v
        .get("ip")
        .and_then(|s| s.as_str())
        .unwrap_or(ip)
        .to_string();
    if !got.is_empty() {
        if let Ok(mut g) = GEO_CACHE.lock() {
            let map = g.get_or_insert_with(HashMap::new);
            if map.len() >= GEO_CACHE_MAX && !map.contains_key(&got) {
                map.clear();
            }
            map.insert(got.clone(), place.clone());
        }
    }
    Ok(Fetched { ip: got, place })
}

fn text_of(v: &serde_json::Value, key: &str) -> String {
    v.get(key)
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string()
}

pub fn iface_rows() -> Output {
    let networks = sysinfo::Networks::new_with_refreshed_list();
    let mut rows = Vec::new();
    for (name, data) in &networks {
        let mac = data.mac_address().to_string();
        let ips = data.ip_networks();
        if ips.is_empty() {
            rows.push(Row::kv(name.to_string(), mac));
            continue;
        }
        for ip in ips {
            rows.push(
                Row::kv(name.to_string(), format!("{}/{}", ip.addr, ip.prefix)).hint(mac.clone()),
            );
        }
    }
    if rows.is_empty() {
        return Output::text(t("tools.net_no_iface").to_string());
    }
    Output::kv(rows, RowFmt::Colon)
}

#[derive(Clone, Copy)]
struct Net {
    start: u128,
    end: u128,
    prefix: u8,
    v6: bool,
}

fn parse_net(s: &str) -> Result<Net> {
    let s = s.trim();
    if s.is_empty() {
        bail!(t("tools.net_need_cidr"));
    }
    let (addr, pref) = match s.split_once('/') {
        Some((a, p)) => (a.trim(), p.trim()),
        None => bail!(tf("tools.net_bad_cidr", &[("v", &s)])),
    };
    let ip: IpAddr = addr
        .parse()
        .map_err(|_| anyhow::anyhow!(tf("tools.net_bad_cidr", &[("v", &s)])))?;
    let prefix: u8 = pref
        .parse()
        .map_err(|_| anyhow::anyhow!(tf("tools.net_bad_cidr", &[("v", &s)])))?;
    let (bits, width, v6) = match ip {
        IpAddr::V4(v) => (u32::from(v) as u128, 32u8, false),
        IpAddr::V6(v) => (u128::from(v), 128u8, true),
    };
    if prefix > width {
        bail!(tf("tools.net_bad_cidr", &[("v", &s)]));
    }
    let mask = if prefix == 0 {
        0
    } else {
        u128::MAX << (width - prefix)
    };
    let start = bits & mask;
    let end = start | !mask;
    // For IPv4 the unused high bits of the mask shift must stay zero above bit 32.
    let start = if v6 { start } else { start & 0xffff_ffff };
    let end = if v6 { end } else { end & 0xffff_ffff };
    Ok(Net {
        start,
        end,
        prefix,
        v6,
    })
}

fn show_addr(n: &Net, bits: u128) -> String {
    if n.v6 {
        Ipv6Addr::from(bits).to_string()
    } else {
        Ipv4Addr::from(bits as u32).to_string()
    }
}

pub fn cidr_rows(a: &Args) -> Result<Output> {
    let n = parse_net(a.get("input"))?;
    let width = if n.v6 { 128u8 } else { 32 };
    let mask_bits = if n.prefix == 0 {
        0
    } else {
        u128::MAX << (width - n.prefix)
    };
    let mask_bits = if n.v6 { mask_bits } else { mask_bits & 0xffff_ffff };
    let wild = (!mask_bits) & if n.v6 { u128::MAX } else { 0xffff_ffff };
    let size = if n.prefix == 0 && !n.v6 {
        1u128 << 32
    } else if n.prefix == 0 && n.v6 {
        // 2^128 does not fit. Show the exponent instead of a number.
        0
    } else {
        1u128 << (width - n.prefix)
    };
    let mut rows = vec![
        Row::kv(t("tools.net_network"), show_addr(&n, n.start)).primary(),
        Row::kv(t("tools.net_prefix"), n.prefix.to_string()),
    ];
    if !n.v6 {
        rows.push(Row::kv(t("tools.net_mask"), show_addr(&n, mask_bits)));
        rows.push(Row::kv(t("tools.net_wildcard"), show_addr(&n, wild)));
        rows.push(Row::kv(t("tools.net_broadcast"), show_addr(&n, n.end)));
    }
    let (first, last, hosts) = usable(&n, size);
    rows.push(Row::kv(t("tools.net_first"), first));
    rows.push(Row::kv(t("tools.net_last"), last));
    rows.push(Row::kv(
        t("tools.net_count"),
        if n.v6 && n.prefix == 0 {
            "2^128".into()
        } else {
            hosts.to_string()
        },
    ));
    Ok(Output::kv(rows, RowFmt::Colon))
}

fn usable(n: &Net, size: u128) -> (String, String, u128) {
    if n.v6 || n.prefix >= 31 {
        (show_addr(n, n.start), show_addr(n, n.end), size.max(1))
    } else if size >= 2 {
        (
            show_addr(n, n.start + 1),
            show_addr(n, n.end - 1),
            size - 2,
        )
    } else {
        (show_addr(n, n.start), show_addr(n, n.end), size)
    }
}

pub fn overlap_rows(a: &Args) -> Result<Output> {
    let x = parse_net(a.get("a"))?;
    let y = parse_net(a.get("b"))?;
    if x.v6 != y.v6 {
        bail!(t("tools.net_family"));
    }
    let overlap = x.start <= y.end && y.start <= x.end;
    let x_has_y = x.start <= y.start && x.end >= y.end;
    let y_has_x = y.start <= x.start && y.end >= x.end;
    let yes = t("tools.net_yes");
    let no = t("tools.net_no");
    let flag = |on| if on { yes } else { no };
    Ok(Output::kv(
        vec![
            Row::kv(t("tools.net_overlap"), flag(overlap)).primary(),
            Row::kv(t("tools.net_a_contains"), flag(x_has_y)),
            Row::kv(t("tools.net_b_contains"), flag(y_has_x)),
        ],
        RowFmt::Colon,
    ))
}

pub fn convert_rows(a: &Args) -> Result<Output> {
    let mode = a.get("mode");
    let input = a.get("input").trim();
    if input.is_empty() {
        bail!(t("tools.net_need_value"));
    }
    let rows = match mode {
        "mask_to_prefix" => {
            let ip: Ipv4Addr = input
                .parse()
                .map_err(|_| anyhow::anyhow!(tf("tools.net_bad_mask", &[("v", &input)])))?;
            let prefix = prefix_of_mask(u32::from(ip))?;
            vec![Row::kv(t("tools.net_prefix"), prefix.to_string()).primary()]
        }
        "ipv4_to_int" => {
            let ip: Ipv4Addr = input
                .parse()
                .map_err(|_| anyhow::anyhow!(tf("tools.net_bad_ip", &[("v", &input)])))?;
            let n = u32::from(ip);
            vec![
                Row::kv(t("tools.net_decimal"), n.to_string()).primary(),
                Row::kv(t("tools.net_hex"), format!("0x{n:08x}")),
            ]
        }
        "int_to_ipv4" => {
            let n = parse_u32(input)?;
            vec![Row::kv(t("tools.net_address"), Ipv4Addr::from(n).to_string()).primary()]
        }
        _ => {
            let prefix: u8 = input
                .parse()
                .map_err(|_| anyhow::anyhow!(tf("tools.net_bad_prefix", &[("v", &input)])))?;
            if prefix > 32 {
                bail!(tf("tools.net_bad_prefix", &[("v", &input)]));
            }
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix)
            };
            vec![
                Row::kv(t("tools.net_mask"), Ipv4Addr::from(mask).to_string()).primary(),
                Row::kv(
                    t("tools.net_wildcard"),
                    Ipv4Addr::from(!mask).to_string(),
                ),
            ]
        }
    };
    Ok(Output::kv(rows, RowFmt::Colon))
}

fn prefix_of_mask(mask: u32) -> Result<u8> {
    let inv = !mask;
    if inv & (inv + 1) != 0 {
        bail!(t("tools.net_mask_holes"));
    }
    Ok(mask.count_ones() as u8)
}

const LATENCY_TIMEOUT: Duration = Duration::from_secs(2);
const LATENCY_COUNT_MAX: i64 = 8;

/// 一次探测。拒绝也算主机有响应，超时和其他错误不计入平均。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Probe {
    Ok(Duration),
    Refused(Duration),
    Lost,
}

fn normalize_host(raw: &str) -> Result<&str> {
    let s = raw.trim();
    if s.is_empty() {
        bail!(t("tools.net_need_host"));
    }
    if s.contains('/') || s.contains(char::is_whitespace) {
        bail!(tf("tools.net_bad_host", &[("v", &s)]));
    }
    let s = s.trim_matches(|c| c == '[' || c == ']');
    if s.is_empty() {
        bail!(tf("tools.net_bad_host", &[("v", &raw.trim())]));
    }
    Ok(s)
}

fn port_of(a: &Args) -> Result<u16> {
    let raw = a.get("port").trim();
    if raw.is_empty() {
        return Ok(443);
    }
    let n = a.num("port")?.round() as i64;
    if (1..=65535).contains(&n) {
        Ok(n as u16)
    } else {
        bail!(tf("tools.net_bad_port", &[("v", &raw)]))
    }
}

fn probe_count(a: &Args) -> Result<usize> {
    if a.get("count").trim().is_empty() {
        return Ok(4);
    }
    Ok(a.int("count", 1, LATENCY_COUNT_MAX)? as usize)
}

fn resolve_all(host: &str, port: u16) -> Result<(Vec<SocketAddr>, Duration)> {
    let started = Instant::now();
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| {
            anyhow::anyhow!(tf(
                "tools.net_resolve_failed",
                &[("e", &e.to_string())],
            ))
        })?
        .collect();
    if addrs.is_empty() {
        bail!(tf("tools.net_resolve_failed", &[("e", &host)]));
    }
    Ok((addrs, started.elapsed()))
}

fn resolve_once(host: &str, port: u16) -> Result<(SocketAddr, Duration)> {
    let (addrs, dur) = resolve_all(host, port)?;
    Ok((addrs[0], dur))
}

/// 依次尝试多个候选地址（IPv4/IPv6 双栈回退），返回首个成功建立 TCP 连接的流与目标地址。
fn connect_any_addr(
    addrs: &[SocketAddr],
    timeout: Duration,
) -> std::io::Result<(TcpStream, SocketAddr, Duration)> {
    let mut last_err = None;
    for &addr in addrs {
        let started = Instant::now();
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => return Ok((stream, addr, started.elapsed())),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(ErrorKind::AddrNotAvailable, "no resolved addresses")
    }))
}

/// 多候选地址探测：首轮依次尝试各地址直到命中响应（Ok/Refused），后续轮次复用该地址。
fn probe_multi_addr(addrs: &[SocketAddr], count: usize, timeout: Duration) -> (SocketAddr, Vec<Probe>) {
    if addrs.len() <= 1 || count == 0 {
        let addr = addrs[0];
        let probes = (0..count).map(|_| probe_once(addr, timeout)).collect();
        return (addr, probes);
    }
    let mut chosen = addrs[0];
    let mut first_probe = Probe::Lost;
    for &cand in addrs {
        let p = probe_once(cand, timeout);
        if !matches!(p, Probe::Lost) {
            chosen = cand;
            first_probe = p;
            break;
        }
    }
    let mut probes = Vec::with_capacity(count);
    probes.push(first_probe);
    for _ in 1..count {
        probes.push(probe_once(chosen, timeout));
    }
    (chosen, probes)
}

fn is_refused(err: &std::io::Error) -> bool {
    err.kind() == ErrorKind::ConnectionRefused
        || matches!(err.raw_os_error(), Some(61 | 111 | 10061))
}

fn probe_once(addr: SocketAddr, timeout: Duration) -> Probe {
    let started = Instant::now();
    match TcpStream::connect_timeout(&addr, timeout) {
        Ok(stream) => {
            let elapsed = started.elapsed();
            drop(stream);
            Probe::Ok(elapsed)
        }
        Err(e) if is_refused(&e) => Probe::Refused(started.elapsed()),
        Err(_) => Probe::Lost,
    }
}

fn fmt_ms(d: Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    if ms < 100.0 {
        format!("{ms:.1} ms")
    } else {
        format!("{ms:.0} ms")
    }
}

fn average(samples: &[Duration]) -> Option<Duration> {
    if samples.is_empty() {
        return None;
    }
    let sum: u128 = samples.iter().map(|d| d.as_nanos()).sum();
    Some(Duration::from_nanos((sum / samples.len() as u128) as u64))
}

fn latency_output(addr: SocketAddr, dns: Duration, probes: &[Probe]) -> Output {
    let responded: Vec<Duration> = probes
        .iter()
        .filter_map(|p| match p {
            Probe::Ok(d) | Probe::Refused(d) => Some(*d),
            Probe::Lost => None,
        })
        .collect();
    let ok_n = probes.iter().filter(|p| matches!(p, Probe::Ok(_))).count();
    let refused_n = probes
        .iter()
        .filter(|p| matches!(p, Probe::Refused(_)))
        .count();
    let lost_n = probes.len() - ok_n - refused_n;
    let mut rows = vec![
        Row::kv(t("tools.net_latency_resolved"), addr.to_string()),
        Row::kv(t("tools.net_latency_dns"), fmt_ms(dns)),
    ];
    if let Some(avg) = average(&responded) {
        rows.push(Row::kv(t("tools.net_latency_avg"), fmt_ms(avg)).primary());
        rows.push(Row::kv(
            t("tools.net_latency_min"),
            fmt_ms(responded.iter().copied().min().unwrap_or(avg)),
        ));
        rows.push(Row::kv(
            t("tools.net_latency_max"),
            fmt_ms(responded.iter().copied().max().unwrap_or(avg)),
        ));
    }
    rows.push(Row::kv(t("tools.net_latency_ok"), ok_n.to_string()));
    if refused_n > 0 {
        rows.push(Row::kv(
            t("tools.net_latency_refused"),
            refused_n.to_string(),
        ));
    }
    rows.push(Row::kv(t("tools.net_latency_timeout"), lost_n.to_string()));
    for (i, probe) in probes.iter().enumerate() {
        let label = tf("tools.net_latency_probe", &[("n", &(i + 1))]);
        rows.push(match probe {
            Probe::Ok(d) => Row::kv(label, fmt_ms(*d)).tone(Tone::Good),
            Probe::Refused(d) => Row::kv(label, fmt_ms(*d))
                .tag(t("tools.net_latency_port_closed"), Tone::Warn)
                .tone(Tone::Warn),
            Probe::Lost => Row::kv(label, t("tools.net_latency_lost")).tone(Tone::Danger),
        });
    }
    let (tone, banner) = if probes.is_empty() || lost_n == probes.len() {
        (Tone::Danger, t("tools.net_latency_none"))
    } else if lost_n > 0 {
        (Tone::Warn, t("tools.net_latency_partial"))
    } else if ok_n == 0 {
        (Tone::Good, t("tools.net_latency_refused_all"))
    } else if refused_n > 0 {
        (Tone::Good, t("tools.net_latency_responded"))
    } else {
        (Tone::Good, t("tools.net_latency_all_ok"))
    };
    Output::kv(rows, RowFmt::Colon).verdict(tone, banner)
}

/// 对一个地址的一个端口做几次 TCP 连接，汇总最小、平均、最大耗时。
pub fn latency_rows(a: &Args) -> Result<Output> {
    let host = normalize_host(a.get("input"))?;
    let port = port_of(a)?;
    let count = probe_count(a)?;
    let (addrs, dns) = resolve_all(host, port)?;
    let (addr, probes) = probe_multi_addr(&addrs, count, LATENCY_TIMEOUT);
    Ok(latency_output(addr, dns, &probes))
}

fn parse_u32(s: &str) -> Result<u32> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16)
            .map_err(|_| anyhow::anyhow!(tf("tools.net_bad_int", &[("v", &s)])))
    } else {
        s.parse::<u32>()
            .map_err(|_| anyhow::anyhow!(tf("tools.net_bad_int", &[("v", &s)])))
    }
}

// ============================================================================
// Tool 1: TLS / SSL Certificate Inspector (`tls_cert`)
// ============================================================================

const TLS_DEFAULT_TIMEOUT_SECS: u64 = 5;
const TLS_MAX_TIMEOUT_SECS: i64 = 30;

#[derive(Clone, Debug, PartialEq, Eq)]
struct TlsTarget {
    host: String,
    port: u16,
}

fn parse_host_port_authority(authority: &str) -> Result<(String, Option<u16>)> {
    let authority = authority.trim();
    if authority.is_empty() || authority.contains(char::is_whitespace) {
        bail!(tf("tools.net_bad_host", &[("v", &authority)]));
    }
    // Strip optional userinfo (`user@host`).
    let authority = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    if authority.is_empty() {
        bail!(tf("tools.net_bad_host", &[("v", &authority)]));
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((host, tail)) = rest.split_once(']') else {
            bail!(tf("tools.net_bad_host", &[("v", &authority)]));
        };
        if host.is_empty() {
            bail!(tf("tools.net_bad_host", &[("v", &authority)]));
        }
        let port = if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(parse_port_str(p)?)
        } else {
            bail!(tf("tools.net_bad_host", &[("v", &authority)]));
        };
        return Ok((host.to_string(), port));
    }
    // Bare IPv6 literal without brackets (contains multiple colons).
    if authority.parse::<Ipv6Addr>().is_ok() {
        return Ok((authority.to_string(), None));
    }
    if let Some((host, p)) = authority.rsplit_once(':') {
        if host.is_empty() || host.contains(':') {
            bail!(tf("tools.net_bad_host", &[("v", &authority)]));
        }
        return Ok((host.trim_end_matches('.').to_string(), Some(parse_port_str(p)?)));
    }
    let host = authority.trim_end_matches('.');
    if host.is_empty() {
        bail!(tf("tools.net_bad_host", &[("v", &authority)]));
    }
    Ok((host.to_string(), None))
}

fn parse_port_str(raw: &str) -> Result<u16> {
    let s = raw.trim();
    let n: u32 = s
        .parse()
        .map_err(|_| anyhow!(tf("tools.net_bad_port", &[("v", &s)])))?;
    if (1..=65535).contains(&n) {
        Ok(n as u16)
    } else {
        bail!(tf("tools.net_bad_port", &[("v", &s)]))
    }
}

fn parse_tls_target(raw: &str, option_port: Option<u16>) -> Result<TlsTarget> {
    let s = raw.trim();
    if s.is_empty() {
        bail!(t("tools.net_need_host"));
    }
    if s.contains(char::is_whitespace) {
        bail!(tf("tools.net_bad_host", &[("v", &s)]));
    }
    let without_scheme = if let Some(idx) = s.find("://") {
        let scheme = &s[..idx];
        if !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            || scheme.is_empty()
        {
            bail!(tf("tools.net_bad_host", &[("v", &s)]));
        }
        &s[idx + 3..]
    } else {
        s
    };
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    let (host, explicit_port) = parse_host_port_authority(authority)?;
    let port = explicit_port.or(option_port).unwrap_or(443);
    Ok(TlsTarget { host, port })
}

fn timeout_secs_of(a: &Args, default_secs: u64) -> Result<Duration> {
    let raw = a.get("timeout").trim();
    if raw.is_empty() {
        return Ok(Duration::from_secs(default_secs));
    }
    let secs = a.int("timeout", 1, TLS_MAX_TIMEOUT_SECS)? as u64;
    Ok(Duration::from_secs(secs))
}

// --- Minimal Pure-Rust ASN.1 DER X.509 Certificate Parser ---

#[derive(Clone, Copy, Debug)]
struct DerTlv<'a> {
    tag: u8,
    value: &'a [u8],
    raw: &'a [u8],
}

struct DerReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> DerReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.data.len()
    }

    fn peek_tag(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    fn next(&mut self) -> Result<DerTlv<'a>> {
        let start = self.pos;
        let tag = *self
            .data
            .get(self.pos)
            .ok_or_else(|| anyhow!("DER: unexpected EOF reading tag"))?;
        self.pos += 1;
        // High-tag-number form (low 5 bits all 1): skip continuation octets safely.
        if (tag & 0x1f) == 0x1f {
            let mut guard = 0usize;
            loop {
                let b = *self
                    .data
                    .get(self.pos)
                    .ok_or_else(|| anyhow!("DER: unexpected EOF in high tag"))?;
                self.pos += 1;
                guard += 1;
                if guard > 4 {
                    bail!("DER: tag number too large");
                }
                if (b & 0x80) == 0 {
                    break;
                }
            }
        }
        let len_byte = *self
            .data
            .get(self.pos)
            .ok_or_else(|| anyhow!("DER: unexpected EOF reading length"))?;
        self.pos += 1;
        let len = if (len_byte & 0x80) == 0 {
            len_byte as usize
        } else {
            let num_octets = (len_byte & 0x7f) as usize;
            if num_octets == 0 || num_octets > 4 {
                bail!("DER: unsupported length encoding (octets={num_octets})");
            }
            if self.pos + num_octets > self.data.len() {
                bail!("DER: unexpected EOF reading multi-byte length");
            }
            let mut v = 0usize;
            for &b in &self.data[self.pos..self.pos + num_octets] {
                v = (v << 8) | (b as usize);
            }
            self.pos += num_octets;
            v
        };
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| anyhow!("DER: length overflow"))?;
        if end > self.data.len() {
            bail!("DER: value length {len} exceeds remaining bytes");
        }
        let value = &self.data[self.pos..end];
        let raw = &self.data[start..end];
        self.pos = end;
        Ok(DerTlv { tag, value, raw })
    }

    fn expect(&mut self, expected_tag: u8) -> Result<DerTlv<'a>> {
        let tlv = self.next()?;
        if tlv.tag != expected_tag {
            bail!(
                "DER: expected tag 0x{expected_tag:02x}, got 0x{:02x}",
                tlv.tag
            );
        }
        Ok(tlv)
    }
}

fn decode_oid(bytes: &[u8]) -> Result<String> {
    if bytes.is_empty() {
        bail!("DER: empty OID");
    }
    let first_byte = bytes[0];
    let (first, second) = if first_byte >= 80 {
        (2u64, (first_byte - 80) as u64)
    } else {
        ((first_byte / 40) as u64, (first_byte % 40) as u64)
    };
    let mut parts = vec![first.to_string(), second.to_string()];
    let mut val = 0u64;
    let mut in_arc = false;
    for &b in &bytes[1..] {
        in_arc = true;
        val = val
            .checked_shl(7)
            .ok_or_else(|| anyhow!("DER: OID arc overflow"))?
            | ((b & 0x7f) as u64);
        if (b & 0x80) == 0 {
            parts.push(val.to_string());
            val = 0;
            in_arc = false;
        }
    }
    if in_arc {
        bail!("DER: truncated OID arc");
    }
    Ok(parts.join("."))
}

fn decode_der_string(tlv: DerTlv<'_>) -> String {
    match tlv.tag {
        // BMPString: UTF-16BE
        0x1e if tlv.value.len() % 2 == 0 => {
            let u16s: Vec<u16> = tlv
                .value
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&u16s)
        }
        // UniversalString: UTF-32BE
        0x1c if tlv.value.len() % 4 == 0 => tlv
            .value
            .chunks_exact(4)
            .filter_map(|c| char::from_u32(u32::from_be_bytes([c[0], c[1], c[2], c[3]])))
            .collect(),
        _ => String::from_utf8_lossy(tlv.value).into_owned(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DistinguishedName {
    cn: Option<String>,
    o: Option<String>,
    ou: Option<String>,
    l: Option<String>,
    st: Option<String>,
    c: Option<String>,
    formatted: String,
    raw: Vec<u8>,
}

fn parse_x500_name(tlv: DerTlv<'_>) -> Result<DistinguishedName> {
    let mut seq = DerReader::new(tlv.value);
    let mut cn = None;
    let mut o = None;
    let mut ou = None;
    let mut l = None;
    let mut st = None;
    let mut c = None;
    let mut parts: Vec<String> = Vec::new();
    while !seq.is_empty() {
        let rdn_set = seq.expect(0x31)?;
        let mut set_r = DerReader::new(rdn_set.value);
        while !set_r.is_empty() {
            let atv = set_r.expect(0x30)?;
            let mut atv_r = DerReader::new(atv.value);
            let oid_tlv = atv_r.expect(0x06)?;
            let val_tlv = atv_r.next()?;
            let oid = decode_oid(oid_tlv.value)?;
            let val = decode_der_string(val_tlv);
            let short = match oid.as_str() {
                "2.5.4.3" => {
                    if cn.is_none() {
                        cn = Some(val.clone());
                    }
                    Some("CN")
                }
                "2.5.4.10" => {
                    if o.is_none() {
                        o = Some(val.clone());
                    }
                    Some("O")
                }
                "2.5.4.11" => {
                    if ou.is_none() {
                        ou = Some(val.clone());
                    }
                    Some("OU")
                }
                "2.5.4.7" => {
                    if l.is_none() {
                        l = Some(val.clone());
                    }
                    Some("L")
                }
                "2.5.4.8" => {
                    if st.is_none() {
                        st = Some(val.clone());
                    }
                    Some("ST")
                }
                "2.5.4.6" => {
                    if c.is_none() {
                        c = Some(val.clone());
                    }
                    Some("C")
                }
                _ => None,
            };
            if let Some(k) = short {
                parts.push(format!("{k}={val}"));
            }
        }
    }
    let formatted = if parts.is_empty() {
        "—".to_string()
    } else {
        // Put CN and O first, followed by OU, L, ST, C.
        let mut ordered = Vec::new();
        if let Some(v) = &cn {
            ordered.push(format!("CN={v}"));
        }
        if let Some(v) = &o {
            ordered.push(format!("O={v}"));
        }
        if let Some(v) = &ou {
            ordered.push(format!("OU={v}"));
        }
        if let Some(v) = &l {
            ordered.push(format!("L={v}"));
        }
        if let Some(v) = &st {
            ordered.push(format!("ST={v}"));
        }
        if let Some(v) = &c {
            ordered.push(format!("C={v}"));
        }
        if ordered.is_empty() {
            parts.join(", ")
        } else {
            ordered.join(", ")
        }
    };
    Ok(DistinguishedName {
        cn,
        o,
        ou,
        l,
        st,
        c,
        formatted,
        raw: tlv.raw.to_vec(),
    })
}

fn parse_digits(s: &str) -> Result<u32> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        bail!("DER time: non-digit field '{s}'");
    }
    s.parse::<u32>()
        .map_err(|_| anyhow!("DER time: invalid integer '{s}'"))
}

fn parse_asn1_time(tlv: DerTlv<'_>) -> Result<DateTime<Utc>> {
    if !tlv.value.is_ascii() {
        bail!("DER time: non-ASCII bytes");
    }
    let raw = std::str::from_utf8(tlv.value)
        .map_err(|_| anyhow!("DER time: non-UTF8 bytes"))?;
    let is_utc = match tlv.tag {
        0x17 => true,  // UTCTime
        0x18 => false, // GeneralizedTime
        other => bail!("DER time: unexpected tag 0x{other:02x}"),
    };
    // Split timezone suffix (`Z`, `+HHMM`, `-HHMM`).
    let (body, tz_offset_secs): (&str, i64) = if let Some(b) = raw.strip_suffix('Z') {
        (b, 0)
    } else if raw.len() >= 5 {
        let split_at = raw.len() - 5;
        let sign = raw.as_bytes()[split_at];
        if sign == b'+' || sign == b'-' {
            let hh = parse_digits(&raw[split_at + 1..split_at + 3])? as i64;
            let mm = parse_digits(&raw[split_at + 3..split_at + 5])? as i64;
            let secs = hh * 3600 + mm * 60;
            (&raw[..split_at], if sign == b'+' { secs } else { -secs })
        } else {
            bail!("DER time: missing timezone in '{raw}'");
        }
    } else {
        bail!("DER time: too short '{raw}'");
    };
    // Strip optional fractional seconds (GeneralizedTime).
    let body = body.split('.').next().unwrap_or(body);
    let (year, rest) = if is_utc {
        if body.len() < 10 {
            bail!("DER UTCTime too short: '{raw}'");
        }
        let yy = parse_digits(&body[..2])? as i32;
        let year = if yy >= 50 { 1900 + yy } else { 2000 + yy };
        (year, &body[2..])
    } else {
        if body.len() < 12 {
            bail!("DER GeneralizedTime too short: '{raw}'");
        }
        let year = parse_digits(&body[..4])? as i32;
        (year, &body[4..])
    };
    if rest.len() != 8 && rest.len() != 10 {
        bail!("DER time: unexpected length '{raw}'");
    }
    let month = parse_digits(&rest[0..2])?;
    let day = parse_digits(&rest[2..4])?;
    let hour = parse_digits(&rest[4..6])?;
    let min = parse_digits(&rest[6..8])?;
    let sec = if rest.len() == 10 {
        parse_digits(&rest[8..10])?
    } else {
        0
    };
    let naive = NaiveDate::from_ymd_opt(year, month, day)
        .and_then(|d| d.and_hms_opt(hour, min, sec))
        .ok_or_else(|| anyhow!("DER time: out-of-range date '{raw}'"))?;
    let dt = Utc.from_utc_datetime(&naive) - chrono::Duration::seconds(tz_offset_secs);
    Ok(dt)
}

fn sig_alg_name(oid: &str) -> String {
    match oid {
        "1.2.840.113549.1.1.5" => "SHA1-RSA".into(),
        "1.2.840.113549.1.1.11" => "SHA256-RSA".into(),
        "1.2.840.113549.1.1.12" => "SHA384-RSA".into(),
        "1.2.840.113549.1.1.13" => "SHA512-RSA".into(),
        "1.2.840.113549.1.1.10" => "RSA-PSS".into(),
        "1.2.840.10045.4.3.2" => "ECDSA-SHA256".into(),
        "1.2.840.10045.4.3.3" => "ECDSA-SHA384".into(),
        "1.2.840.10045.4.3.4" => "ECDSA-SHA512".into(),
        "1.3.101.112" => "Ed25519".into(),
        "1.3.101.113" => "Ed448".into(),
        other => other.to_string(),
    }
}

fn parse_spki_key_type(spki_value: &[u8]) -> String {
    let mut r = DerReader::new(spki_value);
    let Ok(alg_seq) = r.expect(0x30) else {
        return "Unknown".into();
    };
    let mut ar = DerReader::new(alg_seq.value);
    let Ok(oid_tlv) = ar.expect(0x06) else {
        return "Unknown".into();
    };
    let Ok(oid) = decode_oid(oid_tlv.value) else {
        return "Unknown".into();
    };
    match oid.as_str() {
        "1.2.840.113549.1.1.1" => {
            if let Ok(bit_str) = r.expect(0x03) {
                if bit_str.value.len() > 1 && bit_str.value[0] == 0 {
                    let mut kr = DerReader::new(&bit_str.value[1..]);
                    if let Ok(rsa_seq) = kr.expect(0x30) {
                        let mut mr = DerReader::new(rsa_seq.value);
                        if let Ok(mod_int) = mr.expect(0x02) {
                            let bytes = mod_int
                                .value
                                .iter()
                                .skip_while(|&&b| b == 0)
                                .copied()
                                .collect::<Vec<u8>>();
                            if let Some(&first) = bytes.first() {
                                let bits =
                                    (bytes.len() - 1) * 8 + (8 - first.leading_zeros() as usize);
                                if bits >= 512 {
                                    return format!("RSA {bits}");
                                }
                            }
                        }
                    }
                }
            }
            "RSA".into()
        }
        "1.2.840.10045.2.1" => {
            if let Ok(param) = ar.next() {
                if param.tag == 0x06 {
                    if let Ok(curve) = decode_oid(param.value) {
                        return match curve.as_str() {
                            "1.2.840.10045.3.1.7" => "EC P-256".into(),
                            "1.3.132.0.34" => "EC P-384".into(),
                            "1.3.132.0.35" => "EC P-521".into(),
                            _ => format!("EC ({curve})"),
                        };
                    }
                }
            }
            "EC".into()
        }
        "1.3.101.112" => "Ed25519".into(),
        "1.3.101.113" => "Ed448".into(),
        other => other.to_string(),
    }
}

fn fmt_colon_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(3));
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            out.push(':');
        }
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02X}");
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum San {
    Dns(String),
    Ip(IpAddr),
}

impl std::fmt::Display for San {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            San::Dns(s) => f.write_str(s),
            San::Ip(ip) => write!(f, "{ip}"),
        }
    }
}

fn der_to_pem(der: &[u8]) -> String {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(der);
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        if let Ok(line) = std::str::from_utf8(chunk) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str("-----END CERTIFICATE-----");
    out
}

fn format_tls_version(v: rustls::ProtocolVersion) -> String {
    match v {
        rustls::ProtocolVersion::TLSv1_3 => "TLS 1.3".into(),
        rustls::ProtocolVersion::TLSv1_2 => "TLS 1.2".into(),
        rustls::ProtocolVersion::TLSv1_1 => "TLS 1.1".into(),
        rustls::ProtocolVersion::TLSv1_0 => "TLS 1.0".into(),
        other => format!("{other:?}"),
    }
}

fn format_cipher_suite(s: rustls::CipherSuite) -> String {
    let raw = format!("{s:?}");
    if let Some(rest) = raw.strip_prefix("TLS13_") {
        format!("TLS_{rest}")
    } else {
        raw
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CertInfo {
    version: u8,
    serial: String,
    sig_alg: String,
    key_type: String,
    issuer: DistinguishedName,
    subject: DistinguishedName,
    not_before: DateTime<Utc>,
    not_after: DateTime<Utc>,
    sans: Vec<San>,
    sha256_fingerprint: String,
    self_signed: bool,
    pem: String,
}

fn parse_san_extension(extn_value: &[u8]) -> Result<Vec<San>> {
    let mut outer = DerReader::new(extn_value);
    let seq = outer.expect(0x30)?;
    let mut r = DerReader::new(seq.value);
    let mut sans = Vec::new();
    while !r.is_empty() {
        let item = r.next()?;
        match item.tag {
            // dNSName [2] IMPLICIT IA5String
            0x82 => {
                if let Ok(s) = std::str::from_utf8(item.value) {
                    if !s.is_empty() {
                        sans.push(San::Dns(s.to_string()));
                    }
                }
            }
            // iPAddress [7] IMPLICIT OCTET STRING
            0x87 => {
                if item.value.len() == 4 {
                    let ip = Ipv4Addr::new(
                        item.value[0],
                        item.value[1],
                        item.value[2],
                        item.value[3],
                    );
                    sans.push(San::Ip(IpAddr::V4(ip)));
                } else if item.value.len() == 16 {
                    let mut octets = [0u8; 16];
                    octets.copy_from_slice(item.value);
                    sans.push(San::Ip(IpAddr::V6(Ipv6Addr::from(octets))));
                }
            }
            _ => {}
        }
    }
    Ok(sans)
}

fn parse_x509_cert(der: &[u8]) -> Result<CertInfo> {
    let mut root = DerReader::new(der);
    let cert_seq = root.expect(0x30)?;
    let mut cert_r = DerReader::new(cert_seq.value);
    let tbs_seq = cert_r.expect(0x30)?;
    let mut tbs = DerReader::new(tbs_seq.value);

    // version [0] EXPLICIT INTEGER DEFAULT v1 (0)
    let version = if tbs.peek_tag() == Some(0xa0) {
        let v_ctx = tbs.next()?;
        let mut vr = DerReader::new(v_ctx.value);
        let v_int = vr.expect(0x02)?;
        v_int.value.last().copied().unwrap_or(0).saturating_add(1)
    } else {
        1
    };

    // serialNumber INTEGER
    let serial_tlv = tbs.expect(0x02)?;
    let serial_bytes = if serial_tlv.value.len() > 1 && serial_tlv.value[0] == 0 {
        &serial_tlv.value[1..]
    } else {
        serial_tlv.value
    };
    let serial = fmt_colon_hex(serial_bytes);

    // signature AlgorithmIdentifier
    let sig_seq = tbs.expect(0x30)?;
    let sig_alg = {
        let mut sr = DerReader::new(sig_seq.value);
        let oid = sr.expect(0x06)?;
        sig_alg_name(&decode_oid(oid.value)?)
    };

    // issuer Name
    let issuer_tlv = tbs.expect(0x30)?;
    let issuer = parse_x500_name(issuer_tlv)?;

    // validity SEQUENCE { notBefore, notAfter }
    let validity_tlv = tbs.expect(0x30)?;
    let (not_before, not_after) = {
        let mut vr = DerReader::new(validity_tlv.value);
        let nb = parse_asn1_time(vr.next()?)?;
        let na = parse_asn1_time(vr.next()?)?;
        (nb, na)
    };

    // subject Name
    let subject_tlv = tbs.expect(0x30)?;
    let subject = parse_x500_name(subject_tlv)?;

    // subjectPublicKeyInfo SEQUENCE
    let spki_tlv = tbs.expect(0x30)?;
    let key_type = parse_spki_key_type(spki_tlv.value);

    // Optional issuerUniqueID [1], subjectUniqueID [2], extensions [3]
    let mut sans = Vec::new();
    while !tbs.is_empty() {
        let field = tbs.next()?;
        if field.tag == 0xa3 {
            let mut ext_outer = DerReader::new(field.value);
            let ext_seq = ext_outer.expect(0x30)?;
            let mut exts = DerReader::new(ext_seq.value);
            while !exts.is_empty() {
                let ext = exts.expect(0x30)?;
                let mut er = DerReader::new(ext.value);
                let oid_tlv = er.expect(0x06)?;
                let oid = decode_oid(oid_tlv.value)?;
                if er.peek_tag() == Some(0x01) {
                    let _critical = er.next()?;
                }
                let val_tlv = er.expect(0x04)?;
                if oid == "2.5.29.17" {
                    if let Ok(parsed) = parse_san_extension(val_tlv.value) {
                        sans = parsed;
                    }
                }
            }
        }
    }

    let digest = Sha256::digest(der);
    let sha256_fingerprint = fmt_colon_hex(&digest);
    let self_signed = !subject.raw.is_empty() && subject.raw == issuer.raw;
    let pem = der_to_pem(der);

    Ok(CertInfo {
        version,
        serial,
        sig_alg,
        key_type,
        issuer,
        subject,
        not_before,
        not_after,
        sans,
        sha256_fingerprint,
        self_signed,
        pem,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CertExpiry {
    NotYetValid { starts_in_days: i64 },
    Expired { ago_days: i64 },
    Valid { remaining_days: i64 },
}

fn eval_cert_expiry(
    not_before: DateTime<Utc>,
    not_after: DateTime<Utc>,
    now: DateTime<Utc>,
) -> CertExpiry {
    if now < not_before {
        let secs = (not_before - now).num_seconds();
        let days = (secs + 86_399) / 86_400;
        CertExpiry::NotYetValid {
            starts_in_days: days.max(0),
        }
    } else if now > not_after {
        let secs = (now - not_after).num_seconds();
        CertExpiry::Expired {
            ago_days: secs / 86_400,
        }
    } else {
        let secs = (not_after - now).num_seconds();
        CertExpiry::Valid {
            remaining_days: secs / 86_400,
        }
    }
}

fn expiry_tone(status: CertExpiry) -> Tone {
    match status {
        CertExpiry::NotYetValid { .. } | CertExpiry::Expired { .. } => Tone::Danger,
        CertExpiry::Valid { remaining_days } if remaining_days > 30 => Tone::Good,
        CertExpiry::Valid { remaining_days } if remaining_days >= 7 => Tone::Warn,
        CertExpiry::Valid { .. } => Tone::Danger,
    }
}

fn dns_pattern_matches(pattern: &str, host: &str) -> bool {
    let p = pattern.trim_end_matches('.').to_ascii_lowercase();
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if p.is_empty() || h.is_empty() {
        return false;
    }
    if p == h {
        return true;
    }
    // Single-label left-most wildcard per RFC 6125: `*.example.com` matches `a.example.com`
    // but not `example.com` or `a.b.example.com`.
    if let Some(suffix) = p.strip_prefix("*.") {
        if !suffix.contains('.') {
            return false;
        }
        if let Some(prefix) = h.strip_suffix(suffix) {
            if let Some(label) = prefix.strip_suffix('.') {
                return !label.is_empty() && !label.contains('.');
            }
        }
    }
    false
}

fn cert_matches_host(cert: &CertInfo, host: &str) -> bool {
    let host = host.trim().trim_matches(|c| c == '[' || c == ']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        if !cert.sans.is_empty() {
            return cert
                .sans
                .iter()
                .any(|s| matches!(s, San::Ip(cand) if *cand == ip));
        }
        return cert
            .subject
            .cn
            .as_deref()
            .and_then(|cn| cn.parse::<IpAddr>().ok())
            .is_some_and(|cn_ip| cn_ip == ip);
    }
    if !cert.sans.is_empty() {
        return cert
            .sans
            .iter()
            .any(|s| matches!(s, San::Dns(pat) if dns_pattern_matches(pat, host)));
    }
    cert.subject
        .cn
        .as_deref()
        .is_some_and(|cn| dns_pattern_matches(cn, host))
}

#[derive(Debug)]
struct CapturedTls {
    chain_der: Vec<Vec<u8>>,
    ocsp_stapled: bool,
    handshake_sig_ok: bool,
}

#[derive(Debug)]
struct CaptureCertVerifier {
    provider: Arc<rustls::crypto::CryptoProvider>,
    captured: Arc<Mutex<Option<CapturedTls>>>,
}

impl ServerCertVerifier for CaptureCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let mut chain = Vec::with_capacity(1 + intermediates.len());
        chain.push(end_entity.as_ref().to_vec());
        for c in intermediates {
            chain.push(c.as_ref().to_vec());
        }
        if let Ok(mut guard) = self.captured.lock() {
            *guard = Some(CapturedTls {
                chain_der: chain,
                ocsp_stapled: !ocsp_response.is_empty(),
                handshake_sig_ok: true,
            });
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        match rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        ) {
            Ok(v) => Ok(v),
            Err(_) => {
                if let Ok(mut guard) = self.captured.lock() {
                    if let Some(c) = guard.as_mut() {
                        c.handshake_sig_ok = false;
                    }
                }
                Ok(HandshakeSignatureValid::assertion())
            }
        }
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        match rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        ) {
            Ok(v) => Ok(v),
            Err(_) => {
                if let Ok(mut guard) = self.captured.lock() {
                    if let Some(c) = guard.as_mut() {
                        c.handshake_sig_ok = false;
                    }
                }
                Ok(HandshakeSignatureValid::assertion())
            }
        }
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TlsTrust {
    /// Verified against OS/WebPKI root store.
    Verified,
    /// Chain linkage, expiry, and hostname checked locally, but OS root store was not verified.
    Unchecked,
    /// Explicit trust or verification failure.
    Untrusted(String),
}

struct TlsHandshakeSummary {
    target: TlsTarget,
    resolved: SocketAddr,
    tcp_time: Duration,
    tls_time: Duration,
    protocol: Option<String>,
    cipher: Option<String>,
    ocsp_stapled: bool,
    handshake_sig_ok: bool,
    handshake_note: Option<String>,
    trust: TlsTrust,
    chain: Vec<CertInfo>,
}

fn tls_cert_output(summary: &TlsHandshakeSummary, now: DateTime<Utc>) -> Output {
    let leaf = &summary.chain[0];
    let expiry = eval_cert_expiry(leaf.not_before, leaf.not_after, now);
    let exp_tone = expiry_tone(expiry);
    let host_ok = cert_matches_host(leaf, &summary.target.host);
    let chain_linked = summary
        .chain
        .windows(2)
        .all(|w| !w[0].issuer.raw.is_empty() && w[0].issuer.raw == w[1].subject.raw);
    let inter_valid = summary.chain.iter().skip(1).all(|c| {
        matches!(
            eval_cert_expiry(c.not_before, c.not_after, now),
            CertExpiry::Valid { .. }
        )
    });

    let (days_value, days_tag) = match expiry {
        CertExpiry::Valid { remaining_days } => {
            let v = if crate::i18n::current() == crate::i18n::Lang::ZhCn {
                format!("{remaining_days} 天")
            } else {
                format!("{remaining_days} days")
            };
            let tag = if remaining_days > 30 {
                tr("Valid", "有效")
            } else {
                tr("Expiring soon", "即将过期")
            };
            (v, tag)
        }
        CertExpiry::Expired { ago_days } => {
            let v = if ago_days == 0 {
                tr("Expired (<1 day ago)", "已过期（不足 1 天）").to_string()
            } else if crate::i18n::current() == crate::i18n::Lang::ZhCn {
                format!("已过期（{ago_days} 天前）")
            } else {
                format!("Expired ({ago_days} days ago)")
            };
            (v, tr("Expired", "已过期"))
        }
        CertExpiry::NotYetValid { starts_in_days } => {
            let v = if crate::i18n::current() == crate::i18n::Lang::ZhCn {
                format!("尚未生效（{starts_in_days} 天后生效）")
            } else {
                format!("Not yet valid (in {starts_in_days} days)")
            };
            (v, tr("Not yet valid", "尚未生效"))
        }
    };

    let mut rows = vec![
        Row::kv(tr("Days Remaining", "剩余有效期"), days_value.clone())
            .primary()
            .tone(exp_tone)
            .tag(days_tag, exp_tone),
        Row::kv(
            tr("Endpoint", "目标端点"),
            format!("{}:{} ({})", summary.target.host, summary.target.port, summary.resolved),
        ),
    ];

    if let Some(proto) = &summary.protocol {
        let tls_val = match &summary.cipher {
            Some(c) => format!("{proto} · {c}"),
            None => proto.clone(),
        };
        let mut r = Row::kv(tr("TLS Protocol", "TLS 协议"), tls_val);
        if summary.ocsp_stapled {
            r = r.tag("OCSP", Tone::Good);
        }
        rows.push(r);
    }

    let mut verify_row = if host_ok {
        Row::kv(tr("Hostname Match", "域名匹配"), tr("Matched", "匹配")).tone(Tone::Good)
    } else {
        Row::kv(tr("Hostname Match", "域名匹配"), tr("Mismatch", "不匹配")).tone(Tone::Warn)
    };
    if leaf.self_signed {
        verify_row = verify_row.tag(tr("Self-signed", "自签名"), Tone::Warn);
    }
    rows.push(verify_row);

    let (trust_tone, trust_text) = if leaf.self_signed {
        (
            Tone::Warn,
            tr(
                "Self-signed (not trusted by public CA)",
                "自签名证书（未受公共 CA 信任）",
            )
            .to_string(),
        )
    } else if !chain_linked {
        (
            Tone::Danger,
            tr(
                "Broken chain (issuer/subject mismatch)",
                "证书链断裂（签发者与上级主题不匹配）",
            )
            .to_string(),
        )
    } else if !inter_valid {
        (
            Tone::Danger,
            tr(
                "Intermediate certificate expired or not yet valid",
                "中间证书已过期或尚未生效",
            )
            .to_string(),
        )
    } else {
        match &summary.trust {
            TlsTrust::Verified => (
                Tone::Good,
                tr("Trusted (chain verified)", "受信任（证书链已校验）").to_string(),
            ),
            TlsTrust::Unchecked => (
                Tone::Warn,
                tr(
                    "Chain/Date OK (Trust not checked against OS store)",
                    "证书链与有效期正常（未校验系统根证书信任库）",
                )
                .to_string(),
            ),
            TlsTrust::Untrusted(reason) => (Tone::Danger, reason.clone()),
        }
    };
    rows.push(Row::kv(tr("Trust Assessment", "信任评估"), trust_text).tone(trust_tone));

    rows.push(Row::kv(tr("Subject", "证书主题"), &leaf.subject.formatted));
    rows.push(Row::kv(tr("Issuer", "签发机构"), &leaf.issuer.formatted));
    rows.push(Row::kv(
        tr("Valid From", "生效时间"),
        leaf.not_before.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
    ));
    rows.push(
        Row::kv(
            tr("Valid Until", "过期时间"),
            leaf.not_after.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
        )
        .tone(exp_tone),
    );

    let san_text = if leaf.sans.is_empty() {
        tr("(none)", "（无）").to_string()
    } else {
        leaf.sans
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut san_row = Row::kv("SAN", san_text);
    if !leaf.sans.is_empty() {
        san_row = san_row.tag(leaf.sans.len().to_string(), Tone::Muted);
    }
    rows.push(san_row);

    rows.push(Row::kv(
        tr("Chain Length", "证书链长度"),
        summary.chain.len().to_string(),
    ));
    rows.push(Row::kv(
        tr("SHA-256 Fingerprint", "SHA-256 指纹"),
        &leaf.sha256_fingerprint,
    ));
    rows.push(Row::kv(tr("Serial Number", "序列号"), &leaf.serial));
    rows.push(Row::kv(
        tr("Signature / Key", "签名 / 公钥"),
        format!("{} · {} (v{})", leaf.sig_alg, leaf.key_type, leaf.version),
    ));
    rows.push(Row::kv(
        tr("Handshake", "握手耗时"),
        format!(
            "{} (TCP {} · TLS {})",
            fmt_ms(summary.tcp_time + summary.tls_time),
            fmt_ms(summary.tcp_time),
            fmt_ms(summary.tls_time)
        ),
    ));

    if !summary.handshake_sig_ok {
        rows.push(
            Row::kv(
                tr("Handshake Sig", "握手签名"),
                tr("Verification failed", "校验失败"),
            )
            .tone(Tone::Danger),
        );
    }
    if let Some(note) = &summary.handshake_note {
        rows.push(Row::kv(tr("TLS Notice", "握手提示"), note).tone(Tone::Warn));
    }

    rows.push(Row::kv(tr("PEM Export", "PEM 导出"), &leaf.pem));

    if summary.chain.len() > 1 {
        rows.push(Row::head(tr("Certificate Chain", "证书链详情")));
        for (idx, c) in summary.chain.iter().enumerate() {
            let label = format!("#{idx}");
            let subj = c
                .subject
                .cn
                .as_deref()
                .unwrap_or(&c.subject.formatted);
            let iss = c
                .issuer
                .cn
                .as_deref()
                .or(c.issuer.o.as_deref())
                .unwrap_or(&c.issuer.formatted);
            rows.push(Row::kv(label, format!("{subj} ← {iss}")));
        }
    }

    let mut banner_tone = exp_tone;
    let mut notes: Vec<&str> = Vec::new();
    if !host_ok {
        if banner_tone == Tone::Good {
            banner_tone = Tone::Warn;
        }
        notes.push(tr("Hostname mismatch", "域名不匹配"));
    }
    if leaf.self_signed {
        if banner_tone == Tone::Good {
            banner_tone = Tone::Warn;
        }
        notes.push(tr("Self-signed", "自签名"));
    }
    if !chain_linked {
        banner_tone = Tone::Danger;
        notes.push(tr("Broken chain", "证书链断裂"));
    } else if !inter_valid {
        banner_tone = Tone::Danger;
        notes.push(tr("Intermediate invalid", "中间证书无效"));
    }
    if !summary.handshake_sig_ok {
        banner_tone = Tone::Danger;
        notes.push(tr("Invalid signature", "签名无效"));
    }
    match &summary.trust {
        TlsTrust::Verified => {}
        TlsTrust::Unchecked => {
            if banner_tone == Tone::Good {
                banner_tone = Tone::Warn;
            }
        }
        TlsTrust::Untrusted(_) => {
            banner_tone = Tone::Danger;
            notes.push(tr("Untrusted", "不受信任"));
        }
    }

    let trust_verified = summary.trust == TlsTrust::Verified
        && !leaf.self_signed
        && chain_linked
        && inter_valid
        && host_ok
        && summary.handshake_sig_ok;

    let mut banner = match expiry {
        CertExpiry::Valid { remaining_days } if remaining_days > 30 => {
            if trust_verified {
                if crate::i18n::current() == crate::i18n::Lang::ZhCn {
                    format!("证书有效 · 剩余 {remaining_days} 天")
                } else {
                    format!("Certificate valid · {remaining_days} days left")
                }
            } else if leaf.self_signed {
                if crate::i18n::current() == crate::i18n::Lang::ZhCn {
                    format!("自签名证书 · 剩余 {remaining_days} 天")
                } else {
                    format!("Self-signed certificate · {remaining_days} days left")
                }
            } else if crate::i18n::current() == crate::i18n::Lang::ZhCn {
                format!("链与有效期正常（未校系统信任库）· 剩余 {remaining_days} 天")
            } else {
                format!("Chain/Date OK (Trust not checked against OS store) · {remaining_days} days left")
            }
        }
        CertExpiry::Valid { remaining_days } => {
            if crate::i18n::current() == crate::i18n::Lang::ZhCn {
                format!("证书即将过期 · 剩余 {remaining_days} 天")
            } else {
                format!("Certificate expiring soon · {remaining_days} days left")
            }
        }
        CertExpiry::Expired { .. } => format!("{}: {days_value}", tr("Certificate", "证书")),
        CertExpiry::NotYetValid { .. } => format!("{}: {days_value}", tr("Certificate", "证书")),
    };
    for note in notes {
        if !banner.contains(note) {
            banner.push_str(" · ");
            banner.push_str(note);
        }
    }

    Output::kv(rows, RowFmt::Colon).verdict(banner_tone, banner)
}

/// 连接目标 TLS 服务，抓取并解析对端 X.509 证书链。
pub fn tls_cert_rows(a: &Args) -> Result<Output> {
    let opt_port = {
        let raw = a.get("port").trim();
        if raw.is_empty() {
            None
        } else {
            Some(parse_port_str(raw)?)
        }
    };
    let target = parse_tls_target(a.get("input"), opt_port)?;
    let timeout = timeout_secs_of(a, TLS_DEFAULT_TIMEOUT_SECS)?;
    let (addrs, _dns) = resolve_all(&target.host, target.port)?;

    let (mut stream, addr, tcp_time) = connect_any_addr(&addrs, timeout).map_err(|e| {
        anyhow!(
            "{}: {e}",
            tr("TCP connection failed", "TCP 连接失败")
        )
    })?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let captured = Arc::new(Mutex::new(None));
    let verifier = Arc::new(CaptureCertVerifier {
        provider: provider.clone(),
        captured: captured.clone(),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| anyhow!("TLS config: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();

    let server_name = ServerName::try_from(target.host.clone()).map_err(|_| {
        anyhow!(tf("tools.net_bad_host", &[("v", &target.host)]))
    })?;
    let mut conn =
        ClientConnection::new(Arc::new(config), server_name).map_err(|e| anyhow!("TLS: {e}"))?;

    let tls_started = Instant::now();
    let mut handshake_note = None;
    while conn.is_handshaking() {
        let Some(rem) = timeout
            .checked_sub(tls_started.elapsed())
            .filter(|d| !d.is_zero())
        else {
            handshake_note = Some(tr("TLS handshake timed out", "TLS 握手超时").into());
            break;
        };
        let _ = stream.set_read_timeout(Some(rem));
        let _ = stream.set_write_timeout(Some(rem));
        match conn.complete_io(&mut stream) {
            Ok((0, 0)) => {
                handshake_note = Some(
                    tr("Unexpected EOF during TLS handshake", "TLS 握手期间连接意外关闭").into(),
                );
                break;
            }
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                handshake_note = Some(e.to_string());
                break;
            }
        }
    }
    let tls_time = tls_started.elapsed();

    let got = captured
        .lock()
        .ok()
        .and_then(|mut g| g.take())
        .ok_or_else(|| {
            if let Some(err) = &handshake_note {
                anyhow!("{}: {err}", tr("TLS handshake failed", "TLS 握手失败"))
            } else {
                anyhow!(tr(
                    "Peer did not present any certificate",
                    "对端未提供任何证书"
                ))
            }
        })?;

    if got.chain_der.is_empty() {
        bail!(tr(
            "Peer did not present any certificate",
            "对端未提供任何证书"
        ));
    }

    let mut chain = Vec::with_capacity(got.chain_der.len());
    for (idx, der) in got.chain_der.iter().enumerate() {
        match parse_x509_cert(der) {
            Ok(info) => chain.push(info),
            Err(e) if idx == 0 => {
                bail!(
                    "{}: {e}",
                    tr("Failed to parse X.509 certificate", "解析 X.509 证书失败")
                );
            }
            Err(_) => {}
        }
    }

    let trust = if !got.handshake_sig_ok {
        TlsTrust::Untrusted(
            tr(
                "Handshake signature verification failed",
                "握手签名校验失败",
            )
            .to_string(),
        )
    } else {
        TlsTrust::Unchecked
    };

    let summary = TlsHandshakeSummary {
        target,
        resolved: addr,
        tcp_time,
        tls_time,
        protocol: conn.protocol_version().map(format_tls_version),
        cipher: conn
            .negotiated_cipher_suite()
            .map(|c| format_cipher_suite(c.suite())),
        ocsp_stapled: got.ocsp_stapled,
        handshake_sig_ok: got.handshake_sig_ok,
        handshake_note,
        trust,
        chain,
    };
    Ok(tls_cert_output(&summary, Utc::now()))
}

// ============================================================================
// Tool 2: Pure-Rust RFC 1035 DNS Lookup (`dns_lookup`)
// ============================================================================

const DNS_TIMEOUT: Duration = Duration::from_secs(4);
const DNS_FALLBACK_SERVERS: &[&str] = &["223.5.5.5:53", "1.1.1.1:53", "8.8.8.8:53"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DnsType {
    A,
    Ns,
    Cname,
    Soa,
    Ptr,
    Mx,
    Txt,
    Aaaa,
    Srv,
    Caa,
    Any,
    Other(u16),
}

impl DnsType {
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_uppercase().as_str() {
            "" | "A" => Ok(Self::A),
            "AAAA" => Ok(Self::AAAA_VARIANT),
            "CNAME" => Ok(Self::Cname),
            "MX" => Ok(Self::Mx),
            "TXT" => Ok(Self::Txt),
            "NS" => Ok(Self::Ns),
            "PTR" => Ok(Self::Ptr),
            "SOA" => Ok(Self::Soa),
            "SRV" => Ok(Self::Srv),
            "CAA" => Ok(Self::Caa),
            "ANY" => Ok(Self::Any),
            other => bail!(
                "{}: {other}",
                tr("Unsupported DNS record type", "不支持的 DNS 记录类型")
            ),
        }
    }

    const AAAA_VARIANT: Self = Self::Aaaa;

    fn code(self) -> u16 {
        match self {
            Self::A => 1,
            Self::Ns => 2,
            Self::Cname => 5,
            Self::Soa => 6,
            Self::Ptr => 12,
            Self::Mx => 15,
            Self::Txt => 16,
            Self::Aaaa => 28,
            Self::Srv => 33,
            Self::Caa => 257,
            Self::Any => 255,
            Self::Other(c) => c,
        }
    }

    fn from_code(code: u16) -> Self {
        match code {
            1 => Self::A,
            2 => Self::Ns,
            5 => Self::Cname,
            6 => Self::Soa,
            12 => Self::Ptr,
            15 => Self::Mx,
            16 => Self::Txt,
            28 => Self::Aaaa,
            33 => Self::Srv,
            257 => Self::Caa,
            255 => Self::Any,
            c => Self::Other(c),
        }
    }

    fn label(self) -> String {
        match self {
            Self::A => "A".into(),
            Self::Ns => "NS".into(),
            Self::Cname => "CNAME".into(),
            Self::Soa => "SOA".into(),
            Self::Ptr => "PTR".into(),
            Self::Mx => "MX".into(),
            Self::Txt => "TXT".into(),
            Self::Aaaa => "AAAA".into(),
            Self::Srv => "SRV".into(),
            Self::Caa => "CAA".into(),
            Self::Any => "ANY".into(),
            Self::Other(13) => "HINFO".into(),
            Self::Other(c) => format!("TYPE{c}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DnsRecord {
    name: String,
    rtype: DnsType,
    ttl: u32,
    data: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DnsResponse {
    id: u16,
    rcode: u8,
    truncated: bool,
    answers: Vec<DnsRecord>,
    authorities: Vec<DnsRecord>,
}

fn rcode_name(rcode: u8) -> &'static str {
    match rcode {
        0 => "NOERROR",
        1 => "FORMERR",
        2 => "SERVFAIL",
        3 => "NXDOMAIN",
        4 => "NOTIMP",
        5 => "REFUSED",
        _ => "ERROR",
    }
}

fn reverse_ip_for_ptr(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, d] = v4.octets();
            format!("{d}.{c}.{b}.{a}.in-addr.arpa")
        }
        IpAddr::V6(v6) => {
            let mut out = String::with_capacity(72);
            for byte in v6.octets().iter().rev() {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "{:x}.{:x}.", byte & 0x0f, byte >> 4);
            }
            out.push_str("ip6.arpa");
            out
        }
    }
}

/// 从可能带 URL 协议/路径/端口的输入中提取纯主机名或 IP。
fn strip_url_to_host(raw: &str) -> Result<String> {
    let mut s = raw.trim();
    if s.is_empty() {
        bail!(tr("Enter a domain name", "请输入域名"));
    }
    if let Some(pos) = s.find("://") {
        s = &s[pos + 3..];
    }
    if let Some(pos) = s.find(['/', '?', '#']) {
        s = &s[..pos];
    }
    if let Some((_, after_at)) = s.rsplit_once('@') {
        s = after_at;
    }
    if s.is_empty() || s.contains(char::is_whitespace) {
        bail!(tf("tools.net_bad_host", &[("v", &raw.trim())]));
    }
    // 处理 `[ipv6]:port` 或 `host:port`（保留裸 IPv6 地址如 `2001:4860:4860::8888`）
    if let Some(rest) = s.strip_prefix('[') {
        let end = rest
            .find(']')
            .ok_or_else(|| anyhow!(tf("tools.net_bad_host", &[("v", &raw.trim())])))?;
        return Ok(rest[..end].to_string());
    }
    if s.parse::<IpAddr>().is_ok() {
        return Ok(s.to_string());
    }
    if let Some((host, port_part)) = s.rsplit_once(':') {
        if !host.contains(':') && !port_part.is_empty() && port_part.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(host.to_string());
        }
    }
    Ok(s.to_string())
}

fn normalize_dns_name(raw: &str, qtype: DnsType) -> Result<String> {
    let s = raw.trim();
    if s.is_empty() {
        bail!(tr("Enter a domain name", "请输入域名"));
    }
    if s.contains(char::is_whitespace) {
        bail!(tf("tools.net_bad_host", &[("v", &s)]));
    }
    let host = strip_url_to_host(s)?;
    let trimmed = host.trim_matches(|c| c == '[' || c == ']');
    if qtype == DnsType::Ptr {
        if let Ok(ip) = trimmed.parse::<IpAddr>() {
            return Ok(reverse_ip_for_ptr(ip));
        }
    }
    let domain = trimmed.trim_end_matches('.');
    if domain.is_empty() {
        if trimmed == "." {
            return Ok(".".into());
        }
        bail!(tf("tools.net_bad_host", &[("v", &s)]));
    }
    Ok(domain.to_string())
}

fn encode_dns_query(id: u16, name: &str, qtype: DnsType) -> Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(&id.to_be_bytes());
    // Flags: standard query, RD=1 (0x0100)
    buf.extend_from_slice(&0x0100u16.to_be_bytes());
    buf.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    buf.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT
    buf.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    buf.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT

    let trimmed = name.trim().trim_end_matches('.');
    let mut wire_len = 1usize; // root zero byte
    if !trimmed.is_empty() {
        for label in trimmed.split('.') {
            if label.is_empty() || label.len() > 63 {
                bail!("DNS: invalid label '{label}' in '{name}'");
            }
            wire_len += 1 + label.len();
            if wire_len > 255 {
                bail!("DNS: domain name exceeds 255 bytes");
            }
            buf.push(label.len() as u8);
            buf.extend_from_slice(label.as_bytes());
        }
    }
    buf.push(0); // root label
    buf.extend_from_slice(&qtype.code().to_be_bytes());
    buf.extend_from_slice(&1u16.to_be_bytes()); // QCLASS = IN
    Ok(buf)
}

fn read_dns_name(pkt: &[u8], offset: &mut usize) -> Result<String> {
    let mut labels: Vec<String> = Vec::new();
    let mut pos = *offset;
    let mut jumped = false;
    let mut jumps = 0usize;
    let mut total_wire_len = 0usize;

    loop {
        let len = *pkt
            .get(pos)
            .ok_or_else(|| anyhow!("DNS: truncated domain name"))?;
        if len == 0 {
            if !jumped {
                *offset = pos + 1;
            }
            break;
        }
        match len & 0xc0 {
            0xc0 => {
                let b2 = *pkt
                    .get(pos + 1)
                    .ok_or_else(|| anyhow!("DNS: truncated compression pointer"))?;
                let ptr = (((len & 0x3f) as usize) << 8) | (b2 as usize);
                if ptr >= pkt.len() {
                    bail!("DNS: compression pointer out of bounds ({ptr})");
                }
                jumps += 1;
                if jumps > 64 {
                    bail!("DNS: compression pointer loop detected");
                }
                if !jumped {
                    *offset = pos + 2;
                    jumped = true;
                }
                pos = ptr;
            }
            0x00 => {
                let n = len as usize;
                total_wire_len = total_wire_len.saturating_add(n + 1);
                if total_wire_len > 255 {
                    bail!("DNS: domain name exceeds 255-byte RFC 1035 limit");
                }
                let start = pos + 1;
                let end = start + n;
                if end > pkt.len() {
                    bail!("DNS: truncated label");
                }
                labels.push(String::from_utf8_lossy(&pkt[start..end]).into_owned());
                pos = end;
            }
            _ => bail!("DNS: invalid label length flags 0x{len:02x}"),
        }
    }
    if labels.is_empty() {
        Ok(".".into())
    } else {
        Ok(labels.join("."))
    }
}

fn read_u16_be(pkt: &[u8], pos: &mut usize) -> Result<u16> {
    if *pos + 2 > pkt.len() {
        bail!("DNS: unexpected EOF reading u16");
    }
    let v = u16::from_be_bytes([pkt[*pos], pkt[*pos + 1]]);
    *pos += 2;
    Ok(v)
}

fn read_u32_be(pkt: &[u8], pos: &mut usize) -> Result<u32> {
    if *pos + 4 > pkt.len() {
        bail!("DNS: unexpected EOF reading u32");
    }
    let v = u32::from_be_bytes([pkt[*pos], pkt[*pos + 1], pkt[*pos + 2], pkt[*pos + 3]]);
    *pos += 4;
    Ok(v)
}

fn decode_dns_rdata(pkt: &[u8], rtype: DnsType, start: usize, len: usize) -> Result<String> {
    let end = start
        .checked_add(len)
        .ok_or_else(|| anyhow!("DNS: RDATA length overflow"))?;
    if end > pkt.len() {
        bail!("DNS: truncated RDATA");
    }
    let rdata = &pkt[start..end];
    match rtype {
        DnsType::A if rdata.len() == 4 => {
            Ok(Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3]).to_string())
        }
        DnsType::Aaaa if rdata.len() == 16 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(rdata);
            Ok(Ipv6Addr::from(octets).to_string())
        }
        DnsType::Ns | DnsType::Cname | DnsType::Ptr => {
            let mut off = start;
            read_dns_name(pkt, &mut off)
        }
        DnsType::Mx if rdata.len() >= 3 => {
            let pref = u16::from_be_bytes([rdata[0], rdata[1]]);
            let mut off = start + 2;
            let exchange = read_dns_name(pkt, &mut off)?;
            Ok(format!("{pref} {exchange}"))
        }
        DnsType::Txt => {
            let mut pos = start;
            let mut text = String::new();
            while pos < end {
                let slen = pkt[pos] as usize;
                pos += 1;
                if pos + slen > end {
                    bail!("DNS: truncated TXT segment");
                }
                text.push_str(&String::from_utf8_lossy(&pkt[pos..pos + slen]));
                pos += slen;
            }
            Ok(text)
        }
        DnsType::Soa => {
            let mut off = start;
            let mname = read_dns_name(pkt, &mut off)?;
            let rname = read_dns_name(pkt, &mut off)?;
            let serial = read_u32_be(pkt, &mut off)?;
            let _refresh = read_u32_be(pkt, &mut off)?;
            let _retry = read_u32_be(pkt, &mut off)?;
            let _expire = read_u32_be(pkt, &mut off)?;
            let minimum = read_u32_be(pkt, &mut off)?;
            Ok(format!("{mname} {rname} (serial {serial}, min {minimum}s)"))
        }
        DnsType::Srv if rdata.len() >= 7 => {
            let mut off = start;
            let priority = read_u16_be(pkt, &mut off)?;
            let weight = read_u16_be(pkt, &mut off)?;
            let port = read_u16_be(pkt, &mut off)?;
            let target = read_dns_name(pkt, &mut off)?;
            Ok(format!("{priority} {weight} {port} {target}"))
        }
        DnsType::Caa if rdata.len() >= 2 => {
            let flags = rdata[0];
            let tag_len = rdata[1] as usize;
            if 2 + tag_len > rdata.len() {
                bail!("DNS: truncated CAA tag");
            }
            let tag = String::from_utf8_lossy(&rdata[2..2 + tag_len]);
            let val = String::from_utf8_lossy(&rdata[2 + tag_len..]);
            Ok(format!("{flags} {tag} \"{val}\""))
        }
        DnsType::Other(13) => {
            // HINFO (often returned by RFC 8482 for ANY)
            let mut pos = start;
            let mut parts = Vec::new();
            while pos < end {
                let slen = pkt[pos] as usize;
                pos += 1;
                if pos + slen > end {
                    break;
                }
                parts.push(String::from_utf8_lossy(&pkt[pos..pos + slen]).into_owned());
                pos += slen;
            }
            Ok(parts.join(" "))
        }
        _ => Ok(format!("{} bytes ({})", rdata.len(), hex::encode(rdata))),
    }
}

fn read_dns_rr(pkt: &[u8], pos: &mut usize) -> Result<DnsRecord> {
    let name = read_dns_name(pkt, pos)?;
    let rtype = DnsType::from_code(read_u16_be(pkt, pos)?);
    let _rclass = read_u16_be(pkt, pos)?;
    let ttl = read_u32_be(pkt, pos)?;
    let rdlength = read_u16_be(pkt, pos)? as usize;
    let rdata_start = *pos;
    let data = decode_dns_rdata(pkt, rtype, rdata_start, rdlength)?;
    *pos = rdata_start + rdlength;
    Ok(DnsRecord {
        name,
        rtype,
        ttl,
        data,
    })
}

fn decode_dns_response(pkt: &[u8], expected_id: Option<u16>) -> Result<DnsResponse> {
    if pkt.len() < 12 {
        bail!("DNS: response shorter than 12-byte header");
    }
    let mut pos = 0usize;
    let id = read_u16_be(pkt, &mut pos)?;
    if let Some(eid) = expected_id {
        if id != eid {
            bail!("DNS: mismatched transaction ID (expected 0x{eid:04x}, got 0x{id:04x})");
        }
    }
    let flags = read_u16_be(pkt, &mut pos)?;
    if (flags & 0x8000) == 0 {
        bail!("DNS: packet is not a response (QR=0)");
    }
    let truncated = (flags & 0x0200) != 0;
    let rcode = (flags & 0x000f) as u8;
    let qdcount = read_u16_be(pkt, &mut pos)?;
    let ancount = read_u16_be(pkt, &mut pos)?;
    let nscount = read_u16_be(pkt, &mut pos)?;
    let _arcount = read_u16_be(pkt, &mut pos)?;

    for _ in 0..qdcount {
        let _qname = read_dns_name(pkt, &mut pos)?;
        let _qtype = read_u16_be(pkt, &mut pos)?;
        let _qclass = read_u16_be(pkt, &mut pos)?;
    }

    let max_rr = pkt.len() / 12;
    let mut answers = Vec::with_capacity((ancount as usize).min(max_rr));
    for _ in 0..ancount {
        answers.push(read_dns_rr(pkt, &mut pos)?);
    }

    let mut authorities = Vec::with_capacity((nscount as usize).min(max_rr));
    for _ in 0..nscount {
        if pos >= pkt.len() {
            break;
        }
        if let Ok(rr) = read_dns_rr(pkt, &mut pos) {
            authorities.push(rr);
        } else {
            break;
        }
    }

    Ok(DnsResponse {
        id,
        rcode,
        truncated,
        answers,
        authorities,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DnsTransport {
    Udp,
    Tcp,
    System,
}

impl DnsTransport {
    fn label(self) -> &'static str {
        match self {
            Self::Udp => "UDP",
            Self::Tcp => "TCP",
            Self::System => tr("System", "系统"),
        }
    }
}

fn query_dns_tcp(
    server: SocketAddr,
    query: &[u8],
    tx_id: u16,
    timeout: Duration,
) -> Result<DnsResponse> {
    let mut stream = TcpStream::connect_timeout(&server, timeout)?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let len = u16::try_from(query.len()).map_err(|_| anyhow!("DNS query too large"))?;
    stream.write_all(&len.to_be_bytes())?;
    stream.write_all(query)?;
    stream.flush()?;

    let mut len_buf = [0u8; 2];
    stream.read_exact(&mut len_buf)?;
    let resp_len = u16::from_be_bytes(len_buf) as usize;
    if resp_len < 12 {
        bail!("DNS TCP: response too short ({resp_len} bytes)");
    }
    let mut resp_buf = vec![0u8; resp_len];
    stream.read_exact(&mut resp_buf)?;
    decode_dns_response(&resp_buf, Some(tx_id))
}

fn query_dns_server(
    server: SocketAddr,
    name: &str,
    qtype: DnsType,
    timeout: Duration,
) -> Result<(DnsResponse, DnsTransport, Duration)> {
    let tx_id: u16 = rand::random();
    let query = encode_dns_query(tx_id, name, qtype)?;
    let bind_addr = match server {
        SocketAddr::V4(_) => "0.0.0.0:0",
        SocketAddr::V6(_) => "[::]:0",
    };
    let started = Instant::now();
    let sock = UdpSocket::bind(bind_addr)?;
    let _ = sock.set_read_timeout(Some(timeout));
    let _ = sock.set_write_timeout(Some(timeout));
    sock.connect(server)?;
    sock.send(&query)?;
    let mut buf = [0u8; 4096];
    let n = sock.recv(&mut buf)?;
    let resp = decode_dns_response(&buf[..n], Some(tx_id))?;
    if resp.truncated {
        let tcp_resp = query_dns_tcp(server, &query, tx_id, timeout)?;
        return Ok((tcp_resp, DnsTransport::Tcp, started.elapsed()));
    }
    Ok((resp, DnsTransport::Udp, started.elapsed()))
}

fn parse_resolv_conf(text: &str) -> Vec<IpAddr> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line
            .split(['#', ';'])
            .next()
            .unwrap_or("")
            .trim();
        let mut parts = line.split_whitespace();
        if parts.next() == Some("nameserver") {
            if let Some(raw_ip) = parts.next() {
                // Strip IPv6 scope ID (`fe80::1%en0`) if present.
                let clean = raw_ip.split('%').next().unwrap_or(raw_ip);
                if let Ok(ip) = clean.parse::<IpAddr>() {
                    if !out.contains(&ip) {
                        out.push(ip);
                    }
                }
            }
        }
    }
    out
}

fn detect_system_dns_servers() -> Vec<SocketAddr> {
    #[cfg(unix)]
    {
        if let Ok(text) = std::fs::read_to_string("/etc/resolv.conf") {
            return parse_resolv_conf(&text)
                .into_iter()
                .map(|ip| SocketAddr::new(ip, 53))
                .collect();
        }
    }
    Vec::new()
}

fn parse_dns_server(raw: &str) -> Result<SocketAddr> {
    let s = raw.trim();
    let s = s
        .strip_prefix("udp://")
        .or_else(|| s.strip_prefix("tcp://"))
        .unwrap_or(s);
    if let Ok(sa) = s.parse::<SocketAddr>() {
        return Ok(sa);
    }
    let unbracketed = s.trim_matches(|c| c == '[' || c == ']');
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, 53));
    }
    let (host, port) = parse_host_port_authority(s)?;
    let (addr, _) = resolve_once(&host, port.unwrap_or(53))?;
    Ok(addr)
}

fn system_resolve_a_or_aaaa(name: &str, qtype: DnsType) -> Result<(DnsResponse, Duration)> {
    let started = Instant::now();
    let addrs = (name, 0u16).to_socket_addrs().map_err(|e| {
        anyhow!(tf("tools.net_resolve_failed", &[("e", &e.to_string())]))
    })?;
    let mut answers = Vec::new();
    let mut seen = Vec::new();
    for sa in addrs {
        let ip = sa.ip();
        let wanted = match qtype {
            DnsType::A => ip.is_ipv4(),
            DnsType::Aaaa => ip.is_ipv6(),
            _ => false,
        };
        if wanted && !seen.contains(&ip) {
            seen.push(ip);
            answers.push(DnsRecord {
                name: name.to_string(),
                rtype: qtype,
                ttl: 0,
                data: ip.to_string(),
            });
        }
    }
    Ok((
        DnsResponse {
            id: 0,
            rcode: 0,
            truncated: false,
            answers,
            authorities: Vec::new(),
        },
        started.elapsed(),
    ))
}

fn dns_lookup_output(
    query_name: &str,
    qtype: DnsType,
    server_label: &str,
    transport: DnsTransport,
    latency: Duration,
    resp: &DnsResponse,
) -> Output {
    let rcode_str = rcode_name(resp.rcode);
    let rcode_tone = match resp.rcode {
        0 if !resp.answers.is_empty() => Tone::Good,
        0 => Tone::Warn,
        _ => Tone::Danger,
    };
    let mut rows = vec![
        Row::kv(
            tr("Query", "查询目标"),
            format!("{query_name} ({})", qtype.label()),
        ),
        Row::kv(
            tr("DNS Server", "DNS 服务器"),
            format!("{server_label} ({})", transport.label()),
        ),
        Row::kv(tr("Query Time", "查询耗时"), fmt_ms(latency)),
        Row::kv(tr("Status", "响应状态"), rcode_str).tone(rcode_tone),
    ];

    if !resp.answers.is_empty() {
        rows.push(Row::head(tr("Answer Records", "解析记录")));
        for (idx, rr) in resp.answers.iter().enumerate() {
            let mut row = Row::kv(rr.rtype.label(), &rr.data).hint(rr.name.clone());
            if idx == 0 {
                row = row.primary();
            }
            if transport != DnsTransport::System {
                row = row.tag(format!("TTL {}s", rr.ttl), Tone::Muted);
            }
            rows.push(row);
        }
    } else if !resp.authorities.is_empty() {
        rows.push(Row::head(tr("Authority Section", "权威记录")));
        for rr in &resp.authorities {
            rows.push(
                Row::kv(rr.rtype.label(), &rr.data)
                    .tag(format!("TTL {}s", rr.ttl), Tone::Muted)
                    .hint(rr.name.clone()),
            );
        }
    }

    let (tone, banner) = if resp.rcode != 0 {
        let text = if resp.rcode == 3 {
            tr("NXDOMAIN · Domain does not exist", "域名不存在（NXDOMAIN）").to_string()
        } else {
            format!("{rcode_str} (RCODE {})", resp.rcode)
        };
        (Tone::Danger, text)
    } else if resp.answers.is_empty() {
        let text = if crate::i18n::current() == crate::i18n::Lang::ZhCn {
            format!("未查到 {} 记录（NOERROR）· {}", qtype.label(), fmt_ms(latency))
        } else {
            format!("No {} records (NOERROR) · {}", qtype.label(), fmt_ms(latency))
        };
        (Tone::Warn, text)
    } else {
        let n = resp.answers.len();
        let text = if crate::i18n::current() == crate::i18n::Lang::ZhCn {
            format!("查到 {n} 条记录 · {}", fmt_ms(latency))
        } else {
            format!("{n} record(s) found · {}", fmt_ms(latency))
        };
        (Tone::Good, text)
    };

    Output::kv(rows, RowFmt::Colon).verdict(tone, banner)
}

/// 规范化 DNS 输入并自动处理：去除 URL 协议/路径；当默认 `A` 类型收到裸 IP 时自动切换为 `PTR`。
fn resolve_dns_target(raw_input: &str, raw_qtype: &str) -> Result<(String, DnsType)> {
    let mut qtype = DnsType::from_str(raw_qtype)?;
    let host = strip_url_to_host(raw_input)?;
    let trimmed = host.trim_matches(|c| c == '[' || c == ']');
    if (raw_qtype.trim().is_empty() || raw_qtype.trim().eq_ignore_ascii_case("A"))
        && trimmed.parse::<IpAddr>().is_ok()
    {
        qtype = DnsType::Ptr;
    }
    let query_name = normalize_dns_name(raw_input, qtype)?;
    Ok((query_name, qtype))
}

/// 依次尝试一组 DNS 服务器，返回首个成功响应。
fn query_dns_servers(
    servers: &[SocketAddr],
    query_name: &str,
    qtype: DnsType,
    timeout: Duration,
) -> Result<(SocketAddr, DnsResponse, DnsTransport, Duration)> {
    let mut last_err = None;
    for &srv in servers {
        match query_dns_server(srv, query_name, qtype, timeout) {
            Ok((resp, transport, latency)) => return Ok((srv, resp, transport, latency)),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!(tr("No DNS servers available", "无可用 DNS 服务器"))))
}

/// 执行纯 Rust RFC 1035 DNS 记录查询（支持自定义 DNS、多 nameserver 故障转移、UDP+TCP 回退及系统解析器）。
pub fn dns_lookup_rows(a: &Args) -> Result<Output> {
    let (query_name, qtype) = resolve_dns_target(a.get("input"), a.get("qtype"))?;
    let custom_server = a.get("server").trim();

    if !custom_server.is_empty() {
        let server_addr = parse_dns_server(custom_server)?;
        let (resp, transport, latency) =
            query_dns_server(server_addr, &query_name, qtype, DNS_TIMEOUT).map_err(|e| {
                anyhow!("{}: {e}", tr("DNS query failed", "DNS 查询失败"))
            })?;
        return Ok(dns_lookup_output(
            &query_name,
            qtype,
            &server_addr.to_string(),
            transport,
            latency,
            &resp,
        ));
    }

    // Empty server: try ALL detected system nameservers in order so TTL & all record types work.
    let sys_servers = detect_system_dns_servers();
    if !sys_servers.is_empty() {
        match query_dns_servers(&sys_servers, &query_name, qtype, DNS_TIMEOUT) {
            Ok((srv, resp, transport, latency)) => {
                return Ok(dns_lookup_output(
                    &query_name,
                    qtype,
                    &srv.to_string(),
                    transport,
                    latency,
                    &resp,
                ));
            }
            Err(_) if matches!(qtype, DnsType::A | DnsType::Aaaa) => {
                let (resp, latency) = system_resolve_a_or_aaaa(&query_name, qtype)?;
                return Ok(dns_lookup_output(
                    &query_name,
                    qtype,
                    tr("System resolver", "系统解析器"),
                    DnsTransport::System,
                    latency,
                    &resp,
                ));
            }
            Err(e) => {
                bail!("{}: {e}", tr("DNS query failed", "DNS 查询失败"));
            }
        }
    }

    // No /etc/resolv.conf nameserver (e.g. Windows): use system resolver for A/AAAA, multi-server fallback otherwise.
    if matches!(qtype, DnsType::A | DnsType::Aaaa) {
        let (resp, latency) = system_resolve_a_or_aaaa(&query_name, qtype)?;
        return Ok(dns_lookup_output(
            &query_name,
            qtype,
            tr("System resolver", "系统解析器"),
            DnsTransport::System,
            latency,
            &resp,
        ));
    }

    let fallbacks: Vec<SocketAddr> = DNS_FALLBACK_SERVERS
        .iter()
        .filter_map(|s| s.parse().ok())
        .collect();
    let (srv, resp, transport, latency) =
        query_dns_servers(&fallbacks, &query_name, qtype, DNS_TIMEOUT)
            .map_err(|e| anyhow!("{}: {e}", tr("DNS query failed", "DNS 查询失败")))?;
    let label = if crate::i18n::current() == crate::i18n::Lang::ZhCn {
        format!("{srv}（默认回退）")
    } else {
        format!("{srv} (fallback)")
    };
    Ok(dns_lookup_output(
        &query_name,
        qtype,
        &label,
        transport,
        latency,
        &resp,
    ))
}

// ============================================================================
// Tool 3: HTTP / TCP Probe (`http_probe`)
// ============================================================================

const PROBE_COUNT_MAX: i64 = 10;
const HTTP_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const TCPING_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_REDIRECTS: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
enum ProbeTarget {
    Http(String),
    Tcp { host: String, port: u16 },
}

fn parse_probe_target(raw: &str) -> Result<ProbeTarget> {
    let s = raw.trim();
    if s.is_empty() {
        bail!(tr(
            "Enter a URL (https://...) or host:port",
            "请输入 URL（https://...）或 host:port"
        ));
    }
    if s.contains(char::is_whitespace) {
        bail!(tf("tools.net_bad_host", &[("v", &s)]));
    }
    if let Some(idx) = s.find("://") {
        let scheme = s[..idx].to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            bail!(tr(
                "Only http://, https://, or host:port targets are supported",
                "仅支持 http://、https:// 或 host:port 目标"
            ));
        }
        let rest = &s[idx + 3..];
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() {
            bail!(tf("tools.net_bad_host", &[("v", &s)]));
        }
        let _ = parse_host_port_authority(authority)?;
        return Ok(ProbeTarget::Http(format!("{scheme}://{rest}")));
    }
    if s.contains('/') {
        bail!(tr(
            "Use http:// or https:// for URLs, or host:port for TCPing",
            "HTTP 拨测请带 http:// 或 https://，TCPing 请使用 host:port"
        ));
    }
    let (host, port) = parse_host_port_authority(s)?;
    let Some(port) = port else {
        bail!(tr(
            "Specify a port (host:port) for TCPing, or prefix with https://",
            "TCPing 需要指定端口（host:port），或以 https:// 开头进行 HTTP 拨测"
        ));
    };
    Ok(ProbeTarget::Tcp { host, port })
}

fn parse_http_method(raw: &str) -> Result<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "" | "GET" => Ok("GET"),
        "HEAD" => Ok("HEAD"),
        other => bail!(
            "{}: {other}",
            tr("Unsupported HTTP method (use GET or HEAD)", "仅支持 GET 或 HEAD 方法")
        ),
    }
}

fn probe_repeat_count(a: &Args) -> Result<usize> {
    if a.get("count").trim().is_empty() {
        return Ok(4);
    }
    Ok(a.int("count", 1, PROBE_COUNT_MAX)? as usize)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RttStats {
    min: Duration,
    avg: Duration,
    max: Duration,
    p95: Duration,
}

fn compute_rtt_stats(samples: &[Duration]) -> Option<RttStats> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort();
    let n = sorted.len();
    let min = sorted[0];
    let max = sorted[n - 1];
    let avg = average(&sorted)?;
    // Nearest-rank P95 index: ceil(0.95 * n) - 1
    let p95_idx = (n * 95).div_ceil(100).saturating_sub(1).min(n - 1);
    let p95 = sorted[p95_idx];
    Some(RttStats { min, avg, max, p95 })
}

fn resolve_redirect_url(base: &str, location: &str) -> Option<String> {
    let loc = location.trim();
    if loc.is_empty() {
        return None;
    }
    let lower = loc.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(loc.to_string());
    }
    let scheme_end = base.find("://")?;
    let scheme = &base[..scheme_end];
    if loc.starts_with("//") {
        return Some(format!("{scheme}:{loc}"));
    }
    let after_scheme = &base[scheme_end + 3..];
    let path_start = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let origin = &base[..scheme_end + 3 + path_start];
    if loc.starts_with('/') {
        return Some(format!("{origin}{loc}"));
    }
    let path_part = &after_scheme[path_start..];
    let clean_path = path_part.split(['?', '#']).next().unwrap_or("");
    if loc.starts_with('?') {
        let p = if clean_path.is_empty() { "/" } else { clean_path };
        return Some(format!("{origin}{p}{loc}"));
    }
    if loc.starts_with('#') {
        let without_frag = base.split('#').next().unwrap_or(base);
        return Some(format!("{without_frag}{loc}"));
    }
    let dir = match clean_path.rfind('/') {
        Some(i) => &clean_path[..=i],
        None => "/",
    };
    Some(format!("{origin}{dir}{loc}"))
}

#[derive(Clone, Debug)]
enum HttpRun {
    Ok {
        status: u16,
        status_text: String,
        final_url: String,
        chain: Vec<(u16, String)>,
        server: Option<String>,
        content_type: Option<String>,
        content_length: Option<String>,
        elapsed: Duration,
    },
    Err {
        error: String,
        elapsed: Duration,
    },
}

fn http_status_tone(status: u16) -> Tone {
    match status {
        200..=399 => Tone::Good,
        400..=499 => Tone::Warn,
        _ => Tone::Danger,
    }
}

#[derive(Debug)]
struct InsecureHttpCertVerifier {
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for InsecureHttpCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn insecure_http_tls_config() -> Result<Arc<ClientConfig>> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| anyhow!("TLS config: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(InsecureHttpCertVerifier { provider }))
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

fn http_probe_once(url: &str, method: &str, timeout: Duration, insecure_tls: bool) -> HttpRun {
    let started = Instant::now();
    let mut current_url = url.to_string();
    let mut current_method = method.to_string();
    let mut chain: Vec<(u16, String)> = Vec::new();
    let insecure_cfg = if insecure_tls {
        insecure_http_tls_config().ok()
    } else {
        None
    };

    for _ in 0..=MAX_REDIRECTS {
        let Some(rem) = timeout
            .checked_sub(started.elapsed())
            .filter(|d| !d.is_zero())
        else {
            return HttpRun::Err {
                error: tr("HTTP request timed out", "HTTP 请求超时").into(),
                elapsed: started.elapsed(),
            };
        };
        let mut builder = ureq::AgentBuilder::new().redirects(0).timeout(rem);
        if let Some(cfg) = &insecure_cfg {
            builder = builder.tls_config(cfg.clone());
        }
        let agent = builder.build();
        let req = agent
            .request(&current_method, &current_url)
            .set("Connection", "close")
            .set("User-Agent", "ShellAX-Probe/1.5");
        let resp = match req.call() {
            Ok(r) | Err(ureq::Error::Status(_, r)) => r,
            Err(ureq::Error::Transport(e)) => {
                return HttpRun::Err {
                    error: e.to_string(),
                    elapsed: started.elapsed(),
                };
            }
        };
        let status = resp.status();
        let status_text = resp.status_text().to_string();
        chain.push((status, current_url.clone()));

        if matches!(status, 301 | 302 | 303 | 307 | 308) && chain.len() <= MAX_REDIRECTS {
            if let Some(loc) = resp.header("location") {
                if let Some(next_url) = resolve_redirect_url(&current_url, loc) {
                    if status == 303 && current_method != "HEAD" {
                        current_method = "GET".into();
                    }
                    current_url = next_url;
                    continue;
                }
            }
        }

        let server = resp.header("server").map(str::to_string);
        let content_type = resp.header("content-type").map(str::to_string);
        let content_length = resp.header("content-length").map(str::to_string);
        return HttpRun::Ok {
            status,
            status_text,
            final_url: current_url,
            chain,
            server,
            content_type,
            content_length,
            elapsed: started.elapsed(),
        };
    }

    HttpRun::Err {
        error: tr("Too many redirects", "重定向次数过多").to_string(),
        elapsed: started.elapsed(),
    }
}

fn http_probe_output(url: &str, method: &str, runs: &[HttpRun]) -> Output {
    let total = runs.len();
    let ok_runs: Vec<&HttpRun> = runs
        .iter()
        .filter(|r| matches!(r, HttpRun::Ok { .. }))
        .collect();
    let ok_n = ok_runs.len();
    let err_n = total - ok_n;
    let latencies: Vec<Duration> = runs
        .iter()
        .filter_map(|r| match r {
            HttpRun::Ok { elapsed, .. } => Some(*elapsed),
            HttpRun::Err { .. } => None,
        })
        .collect();
    let stats = compute_rtt_stats(&latencies);

    let last_ok = runs.iter().rev().find_map(|r| match r {
        HttpRun::Ok {
            status,
            status_text,
            final_url,
            chain,
            server,
            content_type,
            content_length,
            ..
        } => Some((
            *status,
            status_text.as_str(),
            final_url.as_str(),
            chain.as_slice(),
            server.as_deref(),
            content_type.as_deref(),
            content_length.as_deref(),
        )),
        HttpRun::Err { .. } => None,
    });

    let mut rows = Vec::new();
    if let Some((status, status_text, final_url, chain, server, content_type, content_length)) =
        last_ok
    {
        let st_tone = http_status_tone(status);
        let status_label = if status_text.is_empty() {
            format!("HTTP {status}")
        } else {
            format!("HTTP {status} {status_text}")
        };
        rows.push(
            Row::kv(tr("Status", "状态码"), status_label)
                .primary()
                .tone(st_tone)
                .tag(format!("{ok_n}/{total}"), if err_n == 0 { st_tone } else { Tone::Warn }),
        );
        rows.push(Row::kv(tr("Method", "请求方法"), method));
        rows.push(Row::kv(tr("Final URL", "最终地址"), final_url));
        if chain.len() > 1 {
            let hops = chain
                .iter()
                .map(|(code, u)| format!("[{code}] {u}"))
                .collect::<Vec<_>>()
                .join(" → ");
            rows.push(
                Row::kv(tr("Redirect Chain", "重定向链"), hops)
                    .tag(format!("{} hops", chain.len() - 1), Tone::Muted),
            );
        }
        if let Some(srv) = server {
            rows.push(Row::kv("Server", srv));
        }
        if let Some(ct) = content_type {
            rows.push(Row::kv("Content-Type", ct));
        }
        if let Some(cl) = content_length {
            rows.push(Row::kv("Content-Length", cl));
        }
    } else {
        rows.push(
            Row::kv(tr("Target", "目标地址"), url)
                .primary()
                .tone(Tone::Danger),
        );
        rows.push(Row::kv(tr("Method", "请求方法"), method));
    }

    if let Some(st) = stats {
        rows.push(Row::kv(t("tools.net_latency_avg"), fmt_ms(st.avg)));
        rows.push(Row::kv(t("tools.net_latency_min"), fmt_ms(st.min)));
        rows.push(Row::kv(t("tools.net_latency_max"), fmt_ms(st.max)));
        rows.push(Row::kv("P95", fmt_ms(st.p95)));
    }

    rows.push(Row::head(tr("Probe Runs", "逐次拨测")));
    for (i, run) in runs.iter().enumerate() {
        let label = tf("tools.net_latency_probe", &[("n", &(i + 1))]);
        match run {
            HttpRun::Ok {
                status, elapsed, ..
            } => {
                rows.push(
                    Row::kv(label, format!("{status} · {}", fmt_ms(*elapsed)))
                        .tone(http_status_tone(*status)),
                );
            }
            HttpRun::Err { error, elapsed } => {
                rows.push(
                    Row::kv(label, format!("{error} ({})", fmt_ms(*elapsed))).tone(Tone::Danger),
                );
            }
        }
    }

    let (tone, banner) = match (last_ok, stats) {
        (None, _) => (
            Tone::Danger,
            tr("All HTTP probes failed", "HTTP 拨测全部失败").to_string(),
        ),
        (Some((status, status_text, ..)), Some(st)) => {
            let tone = if err_n > 0 {
                Tone::Warn
            } else {
                http_status_tone(status)
            };
            let code_str = if status_text.is_empty() {
                format!("HTTP {status}")
            } else {
                format!("HTTP {status} {status_text}")
            };
            let text = if err_n > 0 {
                format!(
                    "{code_str} · {ok_n}/{total} · avg {}",
                    fmt_ms(st.avg)
                )
            } else {
                format!("{code_str} · avg {}", fmt_ms(st.avg))
            };
            (tone, text)
        }
        (Some((status, ..)), None) => (http_status_tone(status), format!("HTTP {status}")),
    };

    Output::kv(rows, RowFmt::Colon).verdict(tone, banner)
}

fn tcping_output(host: &str, port: u16, addr: SocketAddr, dns: Duration, probes: &[Probe]) -> Output {
    let total = probes.len();
    let ok_n = probes.iter().filter(|p| matches!(p, Probe::Ok(_))).count();
    let refused_n = probes
        .iter()
        .filter(|p| matches!(p, Probe::Refused(_)))
        .count();
    let lost_n = total.saturating_sub(ok_n + refused_n);
    let loss_pct = if total == 0 {
        100.0
    } else {
        (lost_n as f64 / total as f64) * 100.0
    };
    let ok_pct = if total == 0 {
        0.0
    } else {
        (ok_n as f64 / total as f64) * 100.0
    };

    let responded: Vec<Duration> = probes
        .iter()
        .filter_map(|p| match p {
            Probe::Ok(d) | Probe::Refused(d) => Some(*d),
            Probe::Lost => None,
        })
        .collect();
    let stats = compute_rtt_stats(&responded);

    let mut rows = vec![
        Row::kv(tr("Target", "目标端点"), format!("{host}:{port} ({addr})")),
        Row::kv(t("tools.net_latency_dns"), fmt_ms(dns)),
    ];

    let rate_tone = if ok_n == total && total > 0 {
        Tone::Good
    } else if ok_n > 0 || refused_n > 0 {
        Tone::Warn
    } else {
        Tone::Danger
    };
    rows.push(
        Row::kv(
            tr("Success / Loss", "成功率 / 丢包率"),
            format!("{ok_n}/{total} ({ok_pct:.0}% ok · {loss_pct:.1}% loss)"),
        )
        .tone(rate_tone),
    );

    if let Some(st) = stats {
        rows.push(Row::kv(t("tools.net_latency_avg"), fmt_ms(st.avg)).primary());
        rows.push(Row::kv(t("tools.net_latency_min"), fmt_ms(st.min)));
        rows.push(Row::kv(t("tools.net_latency_max"), fmt_ms(st.max)));
        rows.push(Row::kv("P95", fmt_ms(st.p95)));
    }

    if refused_n > 0 {
        rows.push(
            Row::kv(t("tools.net_latency_refused"), refused_n.to_string()).tone(Tone::Warn),
        );
    }

    rows.push(Row::head(tr("Probe Runs", "逐次拨测")));
    for (i, probe) in probes.iter().enumerate() {
        let label = tf("tools.net_latency_probe", &[("n", &(i + 1))]);
        rows.push(match probe {
            Probe::Ok(d) => Row::kv(label, fmt_ms(*d)).tone(Tone::Good),
            Probe::Refused(d) => Row::kv(label, fmt_ms(*d))
                .tag(t("tools.net_latency_port_closed"), Tone::Warn)
                .tone(Tone::Warn),
            Probe::Lost => Row::kv(label, t("tools.net_latency_lost")).tone(Tone::Danger),
        });
    }

    let (tone, banner) = if total == 0 || lost_n == total {
        (
            Tone::Danger,
            tr("TCPing failed · 100% loss", "TCPing 失败 · 100% 丢包").to_string(),
        )
    } else if ok_n == total {
        let avg_s = stats.map(|s| fmt_ms(s.avg)).unwrap_or_default();
        (Tone::Good, format!("TCPing OK · 0% loss · avg {avg_s}"))
    } else if ok_n == 0 && refused_n > 0 {
        let avg_s = stats.map(|s| fmt_ms(s.avg)).unwrap_or_default();
        (
            Tone::Warn,
            if crate::i18n::current() == crate::i18n::Lang::ZhCn {
                format!("端口关闭（RST）· 丢包 {loss_pct:.0}% · avg {avg_s}")
            } else {
                format!("Port closed (RST) · {loss_pct:.0}% loss · avg {avg_s}")
            },
        )
    } else {
        let avg_s = stats.map(|s| fmt_ms(s.avg)).unwrap_or_default();
        (
            Tone::Warn,
            format!("TCPing {ok_n}/{total} ok · {loss_pct:.1}% loss · avg {avg_s}"),
        )
    };

    Output::kv(rows, RowFmt::Colon).verdict(tone, banner)
}

/// 对 HTTP(S) URL 或 `host:port` 执行多轮健康检查 / TCPing 拨测。
pub fn http_probe_rows(a: &Args) -> Result<Output> {
    let target = parse_probe_target(a.get("input"))?;
    let count = probe_repeat_count(a)?;
    match target {
        ProbeTarget::Http(url) => {
            let method = parse_http_method(a.get("method"))?;
            let insecure_tls = a.on("insecure_tls");
            let runs: Vec<HttpRun> = (0..count)
                .map(|_| http_probe_once(&url, method, HTTP_PROBE_TIMEOUT, insecure_tls))
                .collect();
            Ok(http_probe_output(&url, method, &runs))
        }
        ProbeTarget::Tcp { host, port } => {
            let (addrs, dns) = resolve_all(&host, port)?;
            let (addr, probes) = probe_multi_addr(&addrs, count, TCPING_TIMEOUT);
            Ok(tcping_output(&host, port, addr, dns, &probes))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_without_a_lookup() {
        assert_eq!(kind_of("10.1.2.3".parse().unwrap()), Kind::Private);
        assert_eq!(kind_of("127.0.0.1".parse().unwrap()), Kind::Loopback);
        assert_eq!(kind_of("169.254.1.1".parse().unwrap()), Kind::LinkLocal);
        assert_eq!(kind_of("224.0.0.1".parse().unwrap()), Kind::Multicast);
        assert_eq!(kind_of("192.0.2.1".parse().unwrap()), Kind::Reserved);
        assert_eq!(kind_of("100.64.0.1".parse().unwrap()), Kind::Private);
        assert_eq!(kind_of("8.8.8.8".parse().unwrap()), Kind::Public);
        assert_eq!(kind_of("fe80::1".parse().unwrap()), Kind::LinkLocal);
        assert_eq!(kind_of("fd00::1".parse().unwrap()), Kind::Private);
        assert!(!Kind::Private.queries_geo());
        assert!(Kind::Public.queries_geo());
    }

    #[test]
    fn cidr_v4_usable_hosts() {
        let mut a = Args::default();
        a.set("input", "192.168.1.20/24");
        let o = cidr_rows(&a).unwrap();
        let val = |label: &str| {
            o.rows
                .iter()
                .find(|r| r.label == label)
                .map(|r| r.value.clone())
                .unwrap_or_default()
        };
        assert_eq!(val(t("tools.net_network")), "192.168.1.0");
        assert_eq!(val(t("tools.net_mask")), "255.255.255.0");
        assert_eq!(val(t("tools.net_wildcard")), "0.0.0.255");
        assert_eq!(val(t("tools.net_broadcast")), "192.168.1.255");
        assert_eq!(val(t("tools.net_first")), "192.168.1.1");
        assert_eq!(val(t("tools.net_last")), "192.168.1.254");
        assert_eq!(val(t("tools.net_count")), "254");
    }

    #[test]
    fn overlap_and_contain() {
        let mut a = Args::default();
        a.set("a", "10.0.0.0/8").set("b", "10.1.0.0/16");
        let o = overlap_rows(&a).unwrap();
        assert_eq!(o.rows[0].value, t("tools.net_yes"));
        assert_eq!(o.rows[1].value, t("tools.net_yes"));
        assert_eq!(o.rows[2].value, t("tools.net_no"));
        a.set("b", "11.0.0.0/8");
        let o = overlap_rows(&a).unwrap();
        assert_eq!(o.rows[0].value, t("tools.net_no"));
    }

    #[test]
    fn converts_prefix_mask_and_int() {
        let mut a = Args::default();
        a.set("mode", "prefix_to_mask").set("input", "24");
        let o = convert_rows(&a).unwrap();
        assert_eq!(o.rows[0].value, "255.255.255.0");
        a.set("mode", "mask_to_prefix").set("input", "255.255.255.0");
        assert_eq!(convert_rows(&a).unwrap().rows[0].value, "24");
        a.set("mode", "ipv4_to_int").set("input", "10.0.0.1");
        assert_eq!(convert_rows(&a).unwrap().rows[0].value, "167772161");
        a.set("mode", "int_to_ipv4").set("input", "167772161");
        assert_eq!(convert_rows(&a).unwrap().rows[0].value, "10.0.0.1");
        a.set("mode", "mask_to_prefix").set("input", "255.0.255.0");
        assert!(convert_rows(&a).is_err());
    }

    fn row<'a>(o: &'a Output, label: &str) -> &'a Row {
        o.rows
            .iter()
            .find(|r| r.label == label)
            .unwrap_or_else(|| panic!("missing {label}"))
    }

    #[test]
    fn latency_formats_milliseconds() {
        assert_eq!(fmt_ms(Duration::from_millis(10)), "10.0 ms");
        assert_eq!(fmt_ms(Duration::from_millis(100)), "100 ms");
        assert_eq!(fmt_ms(Duration::from_micros(400)), "0.4 ms");
    }

    #[test]
    fn latency_summary_mixes_success_refused_and_loss() {
        let addr = SocketAddr::from(([127, 0, 0, 1], 443));
        let o = latency_output(
            addr,
            Duration::from_millis(5),
            &[
                Probe::Ok(Duration::from_millis(10)),
                Probe::Refused(Duration::from_millis(30)),
                Probe::Lost,
            ],
        );
        assert_eq!(o.verdict.as_ref().unwrap().tone, Tone::Warn);
        assert_eq!(o.verdict.as_ref().unwrap().text, t("tools.net_latency_partial"));
        assert_eq!(row(&o, t("tools.net_latency_resolved")).value, "127.0.0.1:443");
        assert_eq!(row(&o, t("tools.net_latency_dns")).value, "5.0 ms");
        assert!(row(&o, t("tools.net_latency_avg")).primary);
        assert_eq!(row(&o, t("tools.net_latency_avg")).value, "20.0 ms");
        assert_eq!(row(&o, t("tools.net_latency_min")).value, "10.0 ms");
        assert_eq!(row(&o, t("tools.net_latency_max")).value, "30.0 ms");
        assert_eq!(row(&o, t("tools.net_latency_ok")).value, "1");
        assert_eq!(row(&o, t("tools.net_latency_refused")).value, "1");
        assert_eq!(row(&o, t("tools.net_latency_timeout")).value, "1");
        let refused = o.rows.iter().find(|r| r.tag.is_some()).unwrap();
        assert_eq!(refused.value, "30.0 ms");
        assert_eq!(
            refused.tag.as_ref().unwrap().0,
            t("tools.net_latency_port_closed")
        );
        assert!(o.rows.iter().any(|r| r.value == t("tools.net_latency_lost")));
    }

    #[test]
    fn latency_summary_banner_follows_responses() {
        let addr = SocketAddr::from(([127, 0, 0, 1], 9));
        let all_ok = latency_output(
            addr,
            Duration::ZERO,
            &[Probe::Ok(Duration::from_millis(10)), Probe::Ok(Duration::from_millis(10))],
        );
        assert_eq!(all_ok.verdict.as_ref().unwrap().tone, Tone::Good);
        assert_eq!(all_ok.verdict.as_ref().unwrap().text, t("tools.net_latency_all_ok"));
        let refused = latency_output(addr, Duration::ZERO, &[Probe::Refused(Duration::from_millis(8))]);
        assert_eq!(refused.verdict.as_ref().unwrap().tone, Tone::Good);
        assert_eq!(
            refused.verdict.as_ref().unwrap().text,
            t("tools.net_latency_refused_all")
        );
        assert_eq!(row(&refused, t("tools.net_latency_avg")).value, "8.0 ms");
        let lost = latency_output(addr, Duration::ZERO, &[Probe::Lost, Probe::Lost]);
        assert_eq!(lost.verdict.as_ref().unwrap().tone, Tone::Danger);
        assert!(lost.rows.iter().all(|r| r.label != t("tools.net_latency_avg")));
    }

    #[test]
    fn latency_rejects_empty_cidr_and_bad_port_without_connecting() {
        assert_eq!(
            latency_rows(&Args::default()).unwrap_err().to_string(),
            t("tools.net_need_host")
        );
        let mut a = Args::default();
        a.set("input", "10.0.0.0/24");
        assert_eq!(
            latency_rows(&a).unwrap_err().to_string(),
            tf("tools.net_bad_host", &[("v", &"10.0.0.0/24")])
        );
        a.set("input", "127.0.0.1").set("port", "0");
        assert!(latency_rows(&a).is_err());
        a.set("port", "65536");
        assert!(latency_rows(&a).is_err());
        assert_eq!(port_of(&Args::default()).unwrap(), 443);
        a.set("count", "100");
        assert_eq!(probe_count(&a).unwrap(), 8);
        a.set("count", "");
        assert_eq!(probe_count(&a).unwrap(), 4);
        assert_eq!(normalize_host("[::1]").unwrap(), "::1");
    }

    #[test]
    fn latency_reaches_a_local_listener() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let _ = listener.accept();
        });
        let mut a = Args::default();
        a.set("input", "127.0.0.1")
            .set("port", port.to_string())
            .set("count", "1");
        let o = latency_rows(&a).unwrap();
        assert_eq!(
            o.verdict.as_ref().map(|v| v.tone),
            Some(Tone::Good),
            "{}",
            o.text
        );
        assert_eq!(o.verdict.as_ref().unwrap().text, t("tools.net_latency_all_ok"));
        assert_eq!(row(&o, t("tools.net_latency_ok")).value, "1");
        assert_eq!(row(&o, t("tools.net_latency_timeout")).value, "0");
        assert!(row(&o, t("tools.net_latency_resolved"))
            .value
            .starts_with("127.0.0.1:"));
    }

    #[test]
    fn latency_counts_a_closed_local_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        // Some Windows stacks drop the first SYN and refuse on the retransmit,
        // which can take about two seconds. Wait past that so the RST is visible.
        let probe = probe_once(addr, Duration::from_secs(4));
        assert!(matches!(probe, Probe::Refused(_)), "{probe:?}");
        let o = latency_output(addr, Duration::ZERO, &[probe]);
        assert_eq!(
            o.verdict.as_ref().unwrap().text,
            t("tools.net_latency_refused_all"),
            "{}",
            o.text
        );
        assert_eq!(row(&o, t("tools.net_latency_ok")).value, "0");
        assert_eq!(row(&o, t("tools.net_latency_timeout")).value, "0");
        assert_eq!(row(&o, t("tools.net_latency_refused")).value, "1");
        assert!(o.rows.iter().any(|r| {
            r.tag
                .as_ref()
                .is_some_and(|tag| tag.0 == t("tools.net_latency_port_closed"))
        }));
    }

    // --- Test DER builder helpers for offline X.509 tests ---

    fn der_tlv(tag: u8, val: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let len = val.len();
        if len < 0x80 {
            out.push(len as u8);
        } else if len <= 0xff {
            out.push(0x81);
            out.push(len as u8);
        } else {
            out.push(0x82);
            out.push((len >> 8) as u8);
            out.push((len & 0xff) as u8);
        }
        out.extend_from_slice(val);
        out
    }

    fn der_seq(parts: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = parts.iter().flat_map(|p| p.iter().copied()).collect();
        der_tlv(0x30, &body)
    }

    fn der_oid(arcs: &[u64]) -> Vec<u8> {
        let mut v = vec![(arcs[0] * 40 + arcs[1]) as u8];
        for &arc in &arcs[2..] {
            if arc == 0 {
                v.push(0);
                continue;
            }
            let mut chunks = Vec::new();
            let mut n = arc;
            while n > 0 {
                chunks.push((n & 0x7f) as u8);
                n >>= 7;
            }
            chunks.reverse();
            for (i, c) in chunks.iter().enumerate() {
                let last = i + 1 == chunks.len();
                v.push(if last { *c } else { *c | 0x80 });
            }
        }
        der_tlv(0x06, &v)
    }

    fn der_dn(entries: &[(&[u64], &str)]) -> Vec<u8> {
        let rdns: Vec<Vec<u8>> = entries
            .iter()
            .map(|(oid, val)| {
                let atv = der_seq(&[der_oid(oid), der_tlv(0x0c, val.as_bytes())]);
                der_tlv(0x31, &atv)
            })
            .collect();
        der_seq(&rdns)
    }

    fn build_test_cert(
        v3: bool,
        serial: &[u8],
        issuer: &[(&[u64], &str)],
        subject: &[(&[u64], &str)],
        not_before: (u8, &str),
        not_after: (u8, &str),
        san_items: &[(u8, &[u8])],
    ) -> Vec<u8> {
        let mut tbs_parts = Vec::new();
        if v3 {
            tbs_parts.push(der_tlv(0xa0, &der_tlv(0x02, &[2]))); // v3
        }
        tbs_parts.push(der_tlv(0x02, serial));
        let sha256_rsa = der_seq(&[der_oid(&[1, 2, 840, 113549, 1, 1, 11]), der_tlv(0x05, &[])]);
        tbs_parts.push(sha256_rsa.clone());
        tbs_parts.push(der_dn(issuer));
        tbs_parts.push(der_seq(&[
            der_tlv(not_before.0, not_before.1.as_bytes()),
            der_tlv(not_after.0, not_after.1.as_bytes()),
        ]));
        tbs_parts.push(der_dn(subject));
        // SPKI: EC P-256
        let spki_alg = der_seq(&[
            der_oid(&[1, 2, 840, 10045, 2, 1]),
            der_oid(&[1, 2, 840, 10045, 3, 1, 7]),
        ]);
        tbs_parts.push(der_seq(&[spki_alg, der_tlv(0x03, &[0x00, 0x04, 0x01])]));
        if v3 && !san_items.is_empty() {
            let gn: Vec<Vec<u8>> = san_items
                .iter()
                .map(|(tag, bytes)| der_tlv(*tag, bytes))
                .collect();
            let san_ext_val = der_seq(&gn);
            let san_ext = der_seq(&[
                der_oid(&[2, 5, 29, 17]),
                der_tlv(0x01, &[0x00]), // explicit critical = false
                der_tlv(0x04, &san_ext_val),
            ]);
            tbs_parts.push(der_tlv(0xa3, &der_seq(&[san_ext])));
        }
        let tbs = der_seq(&tbs_parts);
        der_seq(&[tbs, sha256_rsa, der_tlv(0x03, &[0x00, 0xde, 0xad])])
    }

    #[test]
    fn tls_target_parsing() {
        assert_eq!(
            parse_tls_target("example.com", None).unwrap(),
            TlsTarget {
                host: "example.com".into(),
                port: 443
            }
        );
        assert_eq!(
            parse_tls_target("example.com", Some(8443)).unwrap(),
            TlsTarget {
                host: "example.com".into(),
                port: 8443
            }
        );
        assert_eq!(
            parse_tls_target("example.com:8443", Some(443)).unwrap(),
            TlsTarget {
                host: "example.com".into(),
                port: 8443
            }
        );
        assert_eq!(
            parse_tls_target("https://example.com/healthz?ok=1#top", Some(443)).unwrap(),
            TlsTarget {
                host: "example.com".into(),
                port: 443
            }
        );
        assert_eq!(
            parse_tls_target("https://user@example.com:9443/v1", Some(443)).unwrap(),
            TlsTarget {
                host: "example.com".into(),
                port: 9443
            }
        );
        assert_eq!(
            parse_tls_target("[::1]:8443", Some(443)).unwrap(),
            TlsTarget {
                host: "::1".into(),
                port: 8443
            }
        );
        assert_eq!(
            parse_tls_target("::1", Some(443)).unwrap(),
            TlsTarget {
                host: "::1".into(),
                port: 443
            }
        );
        assert_eq!(
            parse_tls_target("example.com.", None).unwrap(),
            TlsTarget {
                host: "example.com".into(),
                port: 443
            }
        );
        assert!(parse_tls_target("", None).is_err());
        assert!(parse_tls_target("example.com:0", None).is_err());
        assert!(parse_tls_target("example.com:70000", None).is_err());
        assert!(parse_tls_target("bad host", None).is_err());
        assert!(parse_tls_target("://example.com", None).is_err());
    }

    #[test]
    fn x509_der_parses_v3_cert_with_sans_and_fingerprint() {
        let ipv6_bytes = "2001:db8::1".parse::<Ipv6Addr>().unwrap().octets();
        let der = build_test_cert(
            true,
            &[0x00, 0xab, 0xcd, 0xef],
            &[
                (&[2, 5, 4, 3], "Test CA"),
                (&[2, 5, 4, 10], "ShellAX Root"),
                (&[2, 5, 4, 6], "US"),
            ],
            &[
                (&[2, 5, 4, 3], "example.com"),
                (&[2, 5, 4, 10], "ShellAX Ops"),
            ],
            (0x17, "260101000000Z"),
            (0x17, "260401235959Z"),
            &[
                (0x82, b"example.com"),
                (0x82, b"*.example.com"),
                (0x87, &[93, 184, 216, 34]),
                (0x87, &ipv6_bytes),
            ],
        );

        let cert = parse_x509_cert(&der).unwrap();
        assert_eq!(cert.version, 3);
        assert_eq!(cert.serial, "AB:CD:EF");
        assert_eq!(cert.sig_alg, "SHA256-RSA");
        assert_eq!(cert.key_type, "EC P-256");
        assert_eq!(cert.issuer.cn.as_deref(), Some("Test CA"));
        assert_eq!(cert.issuer.o.as_deref(), Some("ShellAX Root"));
        assert_eq!(cert.subject.cn.as_deref(), Some("example.com"));
        assert_eq!(cert.subject.o.as_deref(), Some("ShellAX Ops"));
        assert_eq!(
            cert.not_before,
            Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()
        );
        assert_eq!(
            cert.not_after,
            Utc.with_ymd_and_hms(2026, 4, 1, 23, 59, 59).unwrap()
        );
        assert_eq!(
            cert.sans,
            vec![
                San::Dns("example.com".into()),
                San::Dns("*.example.com".into()),
                San::Ip(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))),
                San::Ip(IpAddr::V6("2001:db8::1".parse().unwrap())),
            ]
        );
        assert!(!cert.self_signed);
        let expected_fp = fmt_colon_hex(&Sha256::digest(&der));
        assert_eq!(cert.sha256_fingerprint, expected_fp);
    }

    #[test]
    fn x509_der_v1_generalized_time_self_signed_and_errors() {
        let self_dn: &[(&[u64], &str)] = &[(&[2, 5, 4, 3], "internal.local")];
        let der = build_test_cert(
            false,
            &[0x01],
            self_dn,
            self_dn,
            (0x18, "20260101000000Z"),
            (0x18, "20500101080000+0800"),
            &[],
        );
        let cert = parse_x509_cert(&der).unwrap();
        assert_eq!(cert.version, 1);
        assert!(cert.self_signed);
        assert!(cert.sans.is_empty());
        assert_eq!(
            cert.not_after,
            Utc.with_ymd_and_hms(2050, 1, 1, 0, 0, 0).unwrap()
        );
        assert!(cert_matches_host(&cert, "internal.local"));
        assert!(!cert_matches_host(&cert, "other.local"));

        // Truncated / malformed DER must fail cleanly without panicking.
        assert!(parse_x509_cert(&[]).is_err());
        assert!(parse_x509_cert(&[0x30, 0x80]).is_err());
        assert!(parse_x509_cert(&der[..der.len() / 2]).is_err());
        assert!(parse_x509_cert(b"not a certificate").is_err());
    }

    #[test]
    fn tls_expiry_tones_wildcard_matching_and_output() {
        let nb = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let na = Utc.with_ymd_and_hms(2026, 4, 1, 0, 0, 0).unwrap();

        let good = eval_cert_expiry(nb, na, na - chrono::Duration::days(31));
        assert_eq!(good, CertExpiry::Valid { remaining_days: 31 });
        assert_eq!(expiry_tone(good), Tone::Good);

        let warn_hi = eval_cert_expiry(nb, na, na - chrono::Duration::days(30));
        assert_eq!(warn_hi, CertExpiry::Valid { remaining_days: 30 });
        assert_eq!(expiry_tone(warn_hi), Tone::Warn);

        let warn_lo = eval_cert_expiry(nb, na, na - chrono::Duration::days(7));
        assert_eq!(warn_lo, CertExpiry::Valid { remaining_days: 7 });
        assert_eq!(expiry_tone(warn_lo), Tone::Warn);

        let crit = eval_cert_expiry(nb, na, na - chrono::Duration::days(6));
        assert_eq!(crit, CertExpiry::Valid { remaining_days: 6 });
        assert_eq!(expiry_tone(crit), Tone::Danger);

        let hours_left = eval_cert_expiry(nb, na, na - chrono::Duration::hours(5));
        assert_eq!(hours_left, CertExpiry::Valid { remaining_days: 0 });
        assert_eq!(expiry_tone(hours_left), Tone::Danger);

        let just_expired = eval_cert_expiry(nb, na, na + chrono::Duration::seconds(1));
        assert_eq!(just_expired, CertExpiry::Expired { ago_days: 0 });
        assert_eq!(expiry_tone(just_expired), Tone::Danger);

        let old_expired = eval_cert_expiry(nb, na, na + chrono::Duration::days(3));
        assert_eq!(old_expired, CertExpiry::Expired { ago_days: 3 });
        assert_eq!(expiry_tone(old_expired), Tone::Danger);

        let future = eval_cert_expiry(nb, na, nb - chrono::Duration::days(5));
        assert_eq!(future, CertExpiry::NotYetValid { starts_in_days: 5 });
        assert_eq!(expiry_tone(future), Tone::Danger);

        // Wildcard matching rules (RFC 6125)
        assert!(dns_pattern_matches("*.example.com", "api.example.com"));
        assert!(dns_pattern_matches("*.EXAMPLE.COM", "API.example.com."));
        assert!(!dns_pattern_matches("*.example.com", "example.com"));
        assert!(!dns_pattern_matches("*.example.com", "a.b.example.com"));
        assert!(!dns_pattern_matches("*.com", "example.com"));

        // Full Output check with 2-cert chain
        let leaf_der = build_test_cert(
            true,
            &[0x10],
            &[(&[2, 5, 4, 3], "Intermediate CA")],
            &[(&[2, 5, 4, 3], "api.example.com")],
            (0x17, "260101000000Z"),
            (0x17, "260601000000Z"),
            &[(0x82, b"*.example.com")],
        );
        let inter_der = build_test_cert(
            true,
            &[0x20],
            &[(&[2, 5, 4, 3], "Root CA")],
            &[(&[2, 5, 4, 3], "Intermediate CA")],
            (0x17, "250101000000Z"),
            (0x17, "300101000000Z"),
            &[],
        );
        let leaf = parse_x509_cert(&leaf_der).unwrap();
        let inter = parse_x509_cert(&inter_der).unwrap();
        let summary = TlsHandshakeSummary {
            target: TlsTarget {
                host: "api.example.com".into(),
                port: 443,
            },
            resolved: SocketAddr::from(([93, 184, 216, 34], 443)),
            tcp_time: Duration::from_millis(12),
            tls_time: Duration::from_millis(28),
            protocol: Some("TLS 1.3".into()),
            cipher: Some("TLS_AES_256_GCM_SHA384".into()),
            ocsp_stapled: true,
            handshake_sig_ok: true,
            handshake_note: None,
            trust: TlsTrust::Verified,
            chain: vec![leaf.clone(), inter],
        };
        let now = Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap();
        let ok = tls_cert_output(&summary, now);
        assert_eq!(ok.verdict.as_ref().unwrap().tone, Tone::Good);
        assert!(ok.rows[0].primary);
        assert!(ok.rows.iter().any(|r| r.value == leaf.sha256_fingerprint));
        assert!(ok.rows.iter().any(|r| r.value.contains("-----BEGIN CERTIFICATE-----")));
        assert!(ok.rows.iter().any(|r| r.head));
        assert!(ok.rows.iter().any(|r| r.label == "#0"));
        assert!(ok.rows.iter().any(|r| r.label == "#1"));

        // Unchecked trust never reports green Good
        let mut unchecked = TlsHandshakeSummary {
            target: summary.target.clone(),
            resolved: summary.resolved,
            tcp_time: summary.tcp_time,
            tls_time: summary.tls_time,
            protocol: summary.protocol.clone(),
            cipher: summary.cipher.clone(),
            ocsp_stapled: summary.ocsp_stapled,
            handshake_sig_ok: summary.handshake_sig_ok,
            handshake_note: summary.handshake_note.clone(),
            trust: TlsTrust::Unchecked,
            chain: summary.chain.clone(),
        };
        let unch = tls_cert_output(&unchecked, now);
        assert_eq!(unch.verdict.as_ref().unwrap().tone, Tone::Warn);

        // Broken chain linkage reports Danger
        unchecked.chain[1] = leaf.clone();
        let broken = tls_cert_output(&unchecked, now);
        assert_eq!(broken.verdict.as_ref().unwrap().tone, Tone::Danger);

        // Hostname mismatch downgrades Good -> Warn
        let mut bad_host = summary;
        bad_host.target.host = "other.org".into();
        let warn = tls_cert_output(&bad_host, now);
        assert_eq!(warn.verdict.as_ref().unwrap().tone, Tone::Warn);
    }

    // --- DNS test helpers ---

    fn dns_write_name(buf: &mut Vec<u8>, name: &str) {
        let trimmed = name.trim_end_matches('.');
        if !trimmed.is_empty() {
            for label in trimmed.split('.') {
                buf.push(label.len() as u8);
                buf.extend_from_slice(label.as_bytes());
            }
        }
        buf.push(0);
    }

    fn dns_push_rr(buf: &mut Vec<u8>, name_bytes: &[u8], rtype: u16, ttl: u32, rdata: &[u8]) {
        buf.extend_from_slice(name_bytes);
        buf.extend_from_slice(&rtype.to_be_bytes());
        buf.extend_from_slice(&1u16.to_be_bytes()); // IN
        buf.extend_from_slice(&ttl.to_be_bytes());
        buf.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        buf.extend_from_slice(rdata);
    }

    #[test]
    fn dns_rfc1035_encode_decode_all_record_types() {
        let q = encode_dns_query(0x1234, "www.example.com", DnsType::A).unwrap();
        assert_eq!(&q[0..2], &[0x12, 0x34]); // ID
        assert_eq!(&q[2..4], &[0x01, 0x00]); // RD=1
        assert_eq!(&q[4..6], &[0x00, 0x01]); // QDCOUNT=1
        assert_eq!(&q[12..16], &[3, b'w', b'w', b'w']);
        assert_eq!(&q[q.len() - 4..], &[0, 1, 0, 1]); // QTYPE=A, QCLASS=IN

        // Build response with compressed names and multiple record types
        let mut resp = Vec::new();
        resp.extend_from_slice(&0x1234u16.to_be_bytes());
        resp.extend_from_slice(&0x8180u16.to_be_bytes()); // QR=1, RD=1, RA=1, NOERROR
        resp.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
        resp.extend_from_slice(&7u16.to_be_bytes()); // ANCOUNT
        resp.extend_from_slice(&1u16.to_be_bytes()); // NSCOUNT (SOA)
        resp.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT

        // Question at offset 12: www.example.com (offset 16 = example.com)
        dns_write_name(&mut resp, "www.example.com");
        resp.extend_from_slice(&255u16.to_be_bytes()); // ANY
        resp.extend_from_slice(&1u16.to_be_bytes());

        let ptr_www = [0xc0u8, 12u8];
        let ptr_example = [0xc0u8, 16u8];

        // 1. A
        dns_push_rr(&mut resp, &ptr_www, 1, 300, &[93, 184, 216, 34]);
        // 2. AAAA
        let v6 = "2606:2800:220:1:248:1893:25c8:1946"
            .parse::<Ipv6Addr>()
            .unwrap()
            .octets();
        dns_push_rr(&mut resp, &ptr_www, 28, 300, &v6);
        // 3. CNAME pointing to cdn.<ptr_example>
        let mut cname_rdata = vec![3, b'c', b'd', b'n'];
        cname_rdata.extend_from_slice(&ptr_example);
        dns_push_rr(&mut resp, &ptr_www, 5, 600, &cname_rdata);
        // 4. MX (pref 10, mail.<ptr_example>)
        let mut mx_rdata = 10u16.to_be_bytes().to_vec();
        mx_rdata.extend_from_slice(&[4, b'm', b'a', b'i', b'l']);
        mx_rdata.extend_from_slice(&ptr_example);
        dns_push_rr(&mut resp, &ptr_example, 15, 3600, &mx_rdata);
        // 5. TXT with two chunks concatenated
        let mut txt_rdata = Vec::new();
        txt_rdata.push(7);
        txt_rdata.extend_from_slice(b"v=spf1 ");
        txt_rdata.push(4);
        txt_rdata.extend_from_slice(b"-all");
        dns_push_rr(&mut resp, &ptr_example, 16, 120, &txt_rdata);
        // 6. NS
        let mut ns_rdata = vec![3, b'n', b's', b'1'];
        ns_rdata.extend_from_slice(&ptr_example);
        dns_push_rr(&mut resp, &ptr_example, 2, 86400, &ns_rdata);
        // 7. CAA
        let mut caa_rdata = vec![0u8, 5u8];
        caa_rdata.extend_from_slice(b"issueletsencrypt.org");
        dns_push_rr(&mut resp, &ptr_example, 257, 3600, &caa_rdata);

        // Authority: SOA
        let mut soa_rdata = vec![3, b'n', b's', b'1'];
        soa_rdata.extend_from_slice(&ptr_example);
        soa_rdata.extend_from_slice(&[5, b'a', b'd', b'm', b'i', b'n']);
        soa_rdata.extend_from_slice(&ptr_example);
        soa_rdata.extend_from_slice(&2026010101u32.to_be_bytes());
        soa_rdata.extend_from_slice(&7200u32.to_be_bytes());
        soa_rdata.extend_from_slice(&900u32.to_be_bytes());
        soa_rdata.extend_from_slice(&1209600u32.to_be_bytes());
        soa_rdata.extend_from_slice(&300u32.to_be_bytes());
        dns_push_rr(&mut resp, &ptr_example, 6, 3600, &soa_rdata);

        let parsed = decode_dns_response(&resp, Some(0x1234)).unwrap();
        assert_eq!(parsed.rcode, 0);
        assert!(!parsed.truncated);
        assert_eq!(parsed.answers.len(), 7);
        assert_eq!(parsed.answers[0].name, "www.example.com");
        assert_eq!(parsed.answers[0].data, "93.184.216.34");
        assert_eq!(parsed.answers[0].ttl, 300);
        assert_eq!(parsed.answers[1].data, "2606:2800:220:1:248:1893:25c8:1946");
        assert_eq!(parsed.answers[2].data, "cdn.example.com");
        assert_eq!(parsed.answers[3].data, "10 mail.example.com");
        assert_eq!(parsed.answers[4].data, "v=spf1 -all");
        assert_eq!(parsed.answers[5].data, "ns1.example.com");
        assert_eq!(parsed.answers[6].data, "0 issue \"letsencrypt.org\"");
        assert_eq!(parsed.authorities.len(), 1);
        assert!(parsed.authorities[0].data.contains("2026010101"));

        // Mismatched ID fails
        assert!(decode_dns_response(&resp, Some(0x9999)).is_err());

        // TC bit & NXDOMAIN detection
        let mut nx = resp[..12].to_vec();
        nx[2] = 0x83; // QR=1, TC=1, RD=1
        nx[3] = 0x83; // RA=1, RCODE=3 (NXDOMAIN)
        nx[4..12].fill(0);
        let nx_parsed = decode_dns_response(&nx, Some(0x1234)).unwrap();
        assert!(nx_parsed.truncated);
        assert_eq!(nx_parsed.rcode, 3);

        // Compression pointer loop must fail safely (never hang)
        let mut bad_loop = vec![0x12, 0x34, 0x81, 0x80, 0, 1, 0, 0, 0, 0, 0, 0];
        bad_loop.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1]);
        assert!(decode_dns_response(&bad_loop, Some(0x1234)).is_err());
    }

    #[test]
    fn dns_ptr_reversal_and_resolv_conf() {
        assert_eq!(
            normalize_dns_name("8.8.4.4", DnsType::Ptr).unwrap(),
            "4.4.8.8.in-addr.arpa"
        );
        assert_eq!(
            normalize_dns_name("2001:4860:4860::8888", DnsType::Ptr).unwrap(),
            "8.8.8.8.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.6.8.4.0.6.8.4.1.0.0.2.ip6.arpa"
        );
        assert_eq!(
            normalize_dns_name("4.4.8.8.in-addr.arpa.", DnsType::Ptr).unwrap(),
            "4.4.8.8.in-addr.arpa"
        );

        let conf = r#"
# generated by resolvconf
search corp.local
nameserver 223.5.5.5
nameserver 223.5.5.5 ; duplicate
nameserver fe80::1%en0
nameserver invalid-ip
nameserver 8.8.8.8 # inline comment
"#;
        let parsed = parse_resolv_conf(conf);
        assert_eq!(
            parsed,
            vec![
                "223.5.5.5".parse::<IpAddr>().unwrap(),
                "fe80::1".parse::<IpAddr>().unwrap(),
                "8.8.8.8".parse::<IpAddr>().unwrap(),
            ]
        );
    }

    #[test]
    fn dns_local_udp_and_tcp_fallback() {
        // 1. Standard UDP query -> response
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let udp_addr = udp.local_addr().unwrap();
        let h_udp = std::thread::spawn(move || {
            let mut req = [0u8; 512];
            let (n, peer) = udp.recv_from(&mut req).unwrap();
            let mut resp = req[..n].to_vec();
            resp[2] = 0x81; // QR=1, RD=1
            resp[3] = 0x80; // RA=1, NOERROR
            resp[6..8].copy_from_slice(&1u16.to_be_bytes()); // ANCOUNT=1
            dns_push_rr(&mut resp, &[0xc0, 12], 1, 120, &[192, 0, 2, 42]);
            let _ = udp.send_to(&resp, peer);
        });

        let mut a = Args::default();
        a.set("input", "test.example")
            .set("qtype", "A")
            .set("server", udp_addr.to_string());
        let o = dns_lookup_rows(&a).unwrap();
        h_udp.join().unwrap();
        assert_eq!(o.verdict.as_ref().unwrap().tone, Tone::Good);
        assert!(o.rows.iter().any(|r| r.value == "192.0.2.42" && r.primary));
        assert!(o.rows.iter().any(|r| r.value.contains("(UDP)")));
        assert!(o
            .rows
            .iter()
            .any(|r| r.tag.as_ref().is_some_and(|t| t.0 == "TTL 120s")));

        // 2. UDP TC=1 truncated -> transparent TCP fallback
        let (udp_tc, tcp_tc, port) = {
            let mut bound = None;
            for _ in 0..10 {
                let u = UdpSocket::bind("127.0.0.1:0").unwrap();
                let p = u.local_addr().unwrap().port();
                if let Ok(t) = std::net::TcpListener::bind(("127.0.0.1", p)) {
                    bound = Some((u, t, p));
                    break;
                }
            }
            bound.expect("bind matching UDP+TCP loopback port")
        };

        let h_tc_udp = std::thread::spawn(move || {
            let mut req = [0u8; 512];
            let (n, peer) = udp_tc.recv_from(&mut req).unwrap();
            let mut resp = req[..n].to_vec();
            resp[2] = 0x83; // QR=1, TC=1, RD=1
            resp[3] = 0x80;
            let _ = udp_tc.send_to(&resp, peer);
        });
        let h_tc_tcp = std::thread::spawn(move || {
            let (mut stream, _) = tcp_tc.accept().unwrap();
            let mut len_buf = [0u8; 2];
            stream.read_exact(&mut len_buf).unwrap();
            let qlen = u16::from_be_bytes(len_buf) as usize;
            let mut req = vec![0u8; qlen];
            stream.read_exact(&mut req).unwrap();
            let mut resp = req;
            resp[2] = 0x81; // QR=1, TC=0, RD=1
            resp[3] = 0x80;
            resp[6..8].copy_from_slice(&1u16.to_be_bytes());
            let mut txt = vec![11u8];
            txt.extend_from_slice(b"v=spf1 -all");
            dns_push_rr(&mut resp, &[0xc0, 12], 16, 300, &txt);
            let rlen = (resp.len() as u16).to_be_bytes();
            let _ = stream.write_all(&rlen);
            let _ = stream.write_all(&resp);
        });

        let mut a = Args::default();
        a.set("input", "txt.example")
            .set("qtype", "TXT")
            .set("server", format!("127.0.0.1:{port}"));
        let o = dns_lookup_rows(&a).unwrap();
        h_tc_udp.join().unwrap();
        h_tc_tcp.join().unwrap();
        assert_eq!(o.verdict.as_ref().unwrap().tone, Tone::Good);
        assert!(o.rows.iter().any(|r| r.value == "v=spf1 -all"));
        assert!(o.rows.iter().any(|r| r.value.contains("(TCP)")));
    }

    #[test]
    fn probe_target_redirect_and_rtt_stats() {
        assert_eq!(
            parse_probe_target("https://example.com/status").unwrap(),
            ProbeTarget::Http("https://example.com/status".into())
        );
        assert_eq!(
            parse_probe_target("HTTP://Example.COM:8080/a").unwrap(),
            ProbeTarget::Http("http://Example.COM:8080/a".into())
        );
        assert_eq!(
            parse_probe_target("1.1.1.1:443").unwrap(),
            ProbeTarget::Tcp {
                host: "1.1.1.1".into(),
                port: 443
            }
        );
        assert_eq!(
            parse_probe_target("[::1]:8080").unwrap(),
            ProbeTarget::Tcp {
                host: "::1".into(),
                port: 8080
            }
        );
        assert!(parse_probe_target("").is_err());
        assert!(parse_probe_target("ftp://example.com").is_err());
        assert!(parse_probe_target("example.com").is_err());
        assert!(parse_probe_target("example.com:0").is_err());

        // Redirect URL resolution
        assert_eq!(
            resolve_redirect_url("https://a.example:8443/x/y", "https://b.example/z").as_deref(),
            Some("https://b.example/z")
        );
        assert_eq!(
            resolve_redirect_url("https://a.example:8443/x/y", "//cdn.example/f").as_deref(),
            Some("https://cdn.example/f")
        );
        assert_eq!(
            resolve_redirect_url("https://a.example:8443/x/y?q=1", "/login").as_deref(),
            Some("https://a.example:8443/login")
        );
        assert_eq!(
            resolve_redirect_url("https://a.example:8443/x/y", "next.html").as_deref(),
            Some("https://a.example:8443/x/next.html")
        );

        // RTT stats (min / avg / max / p95)
        assert!(compute_rtt_stats(&[]).is_none());
        let one = compute_rtt_stats(&[Duration::from_millis(12)]).unwrap();
        assert_eq!(one.min, Duration::from_millis(12));
        assert_eq!(one.p95, Duration::from_millis(12));

        let twenty: Vec<Duration> = (1..=20).rev().map(Duration::from_millis).collect();
        let st = compute_rtt_stats(&twenty).unwrap();
        assert_eq!(st.min, Duration::from_millis(1));
        assert_eq!(st.max, Duration::from_millis(20));
        assert_eq!(st.p95, Duration::from_millis(19));
        assert_eq!(st.avg, Duration::from_micros(10_500));

        // TCPing summary verdicts
        let addr = SocketAddr::from(([127, 0, 0, 1], 443));
        let partial = tcping_output(
            "127.0.0.1",
            443,
            addr,
            Duration::from_millis(2),
            &[
                Probe::Ok(Duration::from_millis(10)),
                Probe::Ok(Duration::from_millis(20)),
                Probe::Lost,
                Probe::Ok(Duration::from_millis(30)),
            ],
        );
        assert_eq!(partial.verdict.as_ref().unwrap().tone, Tone::Warn);
        assert!(partial.text.contains("25.0% loss"));
        assert_eq!(row(&partial, "P95").value, "30.0 ms");

        let all_lost = tcping_output("127.0.0.1", 443, addr, Duration::ZERO, &[Probe::Lost]);
        assert_eq!(all_lost.verdict.as_ref().unwrap().tone, Tone::Danger);
    }

    #[test]
    fn http_probe_local_redirect_and_tcping() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // Serve: 2 rounds of GET (/start -> 302 -> /ok) = 4 conns, 1 round of HEAD (/ok) = 1 conn, 2 TCPing conns = 7 total.
        let srv = std::thread::spawn(move || {
            for _ in 0..7 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                if first_line.contains(" /start ") {
                    let _ = stream.write_all(
                        b"HTTP/1.1 302 Found\r\nLocation: /ok\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                } else if first_line.starts_with("HEAD ") {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nServer: ShellAX-Mock\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\n",
                    );
                } else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nServer: ShellAX-Mock\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    );
                }
            }
        });

        let mut a = Args::default();
        a.set("input", format!("http://127.0.0.1:{port}/start"))
            .set("method", "GET")
            .set("count", "2");
        let o = http_probe_rows(&a).unwrap();
        assert_eq!(o.verdict.as_ref().unwrap().tone, Tone::Good, "{}", o.text);
        assert!(o.text.contains("HTTP 200 OK"));
        assert!(o.text.contains(&format!("http://127.0.0.1:{port}/ok")));
        assert!(o.text.contains("[302]"));
        assert_eq!(row(&o, "Server").value, "ShellAX-Mock");
        assert_eq!(row(&o, "Content-Type").value, "text/plain");
        assert!(o.rows.iter().any(|r| r.label == "P95"));

        // HEAD method test
        let mut a_head = Args::default();
        a_head
            .set("input", format!("http://127.0.0.1:{port}/ok"))
            .set("method", "HEAD")
            .set("count", "1");
        let o_head = http_probe_rows(&a_head).unwrap();
        assert_eq!(o_head.verdict.as_ref().unwrap().tone, Tone::Good);
        assert!(o_head.text.contains("HEAD"));

        // TCPing mode test
        let mut a_tcp = Args::default();
        a_tcp
            .set("input", format!("127.0.0.1:{port}"))
            .set("count", "2");
        let o_tcp = http_probe_rows(&a_tcp).unwrap();
        srv.join().unwrap();
        assert_eq!(o_tcp.verdict.as_ref().unwrap().tone, Tone::Good, "{}", o_tcp.text);
        assert!(o_tcp.text.contains("0.0% loss"));
        assert!(o_tcp.rows.iter().any(|r| r.label == "P95"));
    }

    #[test]
    fn ops_tools_reject_empty_inputs_without_connecting() {
        assert!(tls_cert_rows(&Args::default()).is_err());
        assert!(dns_lookup_rows(&Args::default()).is_err());
        assert!(http_probe_rows(&Args::default()).is_err());
    }

    #[test]
    fn malformed_asn1_time_and_dns_bombs_are_rejected_without_panicking() {
        // Multi-byte UTF-8 inside ASN.1 UTCTime / GeneralizedTime must fail cleanly instead of panicking on slice boundaries.
        for (tag, raw) in [
            (0x17u8, "€1234567890Z".as_bytes()),
            (0x17u8, "250101000000+€00".as_bytes()),
            (0x18u8, "2025€101000000Z".as_bytes()),
        ] {
            let tlv = DerTlv {
                tag,
                value: raw,
                raw,
            };
            assert!(parse_asn1_time(tlv).is_err());
        }

        // Compression pointer bomb: 6 chains of 60-byte labels (> 255 bytes total, well under 64 jumps).
        let mut bomb = Vec::new();
        let mut prev_start = 0usize;
        for i in 0..6u8 {
            let start = bomb.len();
            bomb.push(60);
            bomb.extend_from_slice(&[b'a' + i; 60]);
            if i == 0 {
                bomb.push(0);
            } else {
                // Jump back to the previous 60-byte label (not a loop, just a DAG chain).
                bomb.push(0xc0 | ((prev_start >> 8) as u8));
                bomb.push((prev_start & 0xff) as u8);
            }
            prev_start = start;
        }
        // Start decoding from the last entry (chains through all 6 labels = 366 bytes).
        let mut off = prev_start;
        let err = read_dns_name(&bomb, &mut off).unwrap_err();
        assert!(err.to_string().contains("255"), "{err}");

        // Tiny response claiming 65535 answers & 65535 authorities must not OOM/panic.
        let fake_hdr = [
            0x12, 0x34, // id
            0x81, 0x80, // QR=1 response
            0x00, 0x00, // qdcount=0
            0xff, 0xff, // ancount=65535
            0xff, 0xff, // nscount=65535
            0x00, 0x00, // arcount=0
        ];
        assert!(decode_dns_response(&fake_hdr, None).is_err());
    }

    #[test]
    fn tls_formatting_x500_l_st_and_self_signed_warn() {
        assert_eq!(format_tls_version(rustls::ProtocolVersion::TLSv1_3), "TLS 1.3");
        assert_eq!(format_tls_version(rustls::ProtocolVersion::TLSv1_2), "TLS 1.2");
        assert_eq!(
            format_cipher_suite(rustls::CipherSuite::TLS13_AES_256_GCM_SHA384),
            "TLS_AES_256_GCM_SHA384"
        );

        // X.500 DN includes L and ST
        let cert_der = build_test_cert(
            true,
            &[0x01],
            &[
                (&[2, 5, 4, 3], "self.example"),
                (&[2, 5, 4, 7], "Shenzhen"),
                (&[2, 5, 4, 8], "Guangdong"),
                (&[2, 5, 4, 6], "CN"),
            ],
            &[
                (&[2, 5, 4, 3], "self.example"),
                (&[2, 5, 4, 7], "Shenzhen"),
                (&[2, 5, 4, 8], "Guangdong"),
                (&[2, 5, 4, 6], "CN"),
            ],
            (0x17, "260101000000Z"),
            (0x17, "270101000000Z"),
            &[(0x82, b"self.example")],
        );
        let cert = parse_x509_cert(&cert_der).unwrap();
        assert!(cert.self_signed);
        assert!(
            cert.subject.formatted.contains("L=Shenzhen")
                && cert.subject.formatted.contains("ST=Guangdong"),
            "{}",
            cert.subject.formatted
        );
        assert!(cert.pem.starts_with("-----BEGIN CERTIFICATE-----"));

        let summary = TlsHandshakeSummary {
            target: TlsTarget {
                host: "self.example".into(),
                port: 443,
            },
            resolved: SocketAddr::from(([127, 0, 0, 1], 443)),
            tcp_time: Duration::from_millis(2),
            tls_time: Duration::from_millis(5),
            protocol: Some("TLS 1.3".into()),
            cipher: Some("TLS_AES_256_GCM_SHA384".into()),
            ocsp_stapled: false,
            handshake_sig_ok: true,
            handshake_note: None,
            trust: TlsTrust::Unchecked,
            chain: vec![cert],
        };
        let now = Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap();
        let out = tls_cert_output(&summary, now);
        assert_eq!(out.verdict.as_ref().unwrap().tone, Tone::Warn);
        assert!(out.text.contains("-----BEGIN CERTIFICATE-----"));
    }

    #[test]
    fn dns_url_strip_ptr_auto_switch_and_redirect_query() {
        assert_eq!(
            normalize_dns_name("https://Example.COM:8443/path?a=1#frag", DnsType::A).unwrap(),
            "Example.COM"
        );
        // Raw IP with default A auto-switches to PTR
        let (qname, qtype) = resolve_dns_target("8.8.8.8", "A").unwrap();
        assert_eq!(qtype, DnsType::Ptr);
        assert_eq!(qname, "8.8.8.8.in-addr.arpa");

        let (qname6, qtype6) = resolve_dns_target("2001:4860:4860::8888", "").unwrap();
        assert_eq!(qtype6, DnsType::Ptr);
        assert!(qname6.ends_with(".ip6.arpa"), "{qname6}");

        // ?query-only redirect preserves path instead of dropping filename
        assert_eq!(
            resolve_redirect_url("https://a.example:8443/x/y?old=1", "?page=2").as_deref(),
            Some("https://a.example:8443/x/y?page=2")
        );
        assert_eq!(
            resolve_redirect_url("https://a.example", "?k=v").as_deref(),
            Some("https://a.example/?k=v")
        );
        assert!(insecure_http_tls_config().is_ok());
    }

    #[test]
    fn dns_multi_server_failover_and_multi_addr_connect() {
        // Bind a local UDP socket that answers DNS, plus a closed port as server #1
        let good_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let good_addr = good_sock.local_addr().unwrap();
        let dead_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let dead_addr = dead_sock.local_addr().unwrap();
        drop(dead_sock);

        let handle = std::thread::spawn(move || {
            good_sock
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut req = [0u8; 512];
            if let Ok((n, peer)) = good_sock.recv_from(&mut req) {
                let mut resp = Vec::new();
                resp.extend_from_slice(&req[0..2]); // echo ID
                resp.extend_from_slice(&0x8180u16.to_be_bytes());
                resp.extend_from_slice(&1u16.to_be_bytes());
                resp.extend_from_slice(&1u16.to_be_bytes());
                resp.extend_from_slice(&0u16.to_be_bytes());
                resp.extend_from_slice(&0u16.to_be_bytes());
                resp.extend_from_slice(&req[12..n]);
                dns_push_rr(&mut resp, &[0xc0, 12], 1, 60, &[1, 2, 3, 4]);
                let _ = good_sock.send_to(&resp, peer);
            }
        });

        let (used, resp, _, _) = query_dns_servers(
            &[dead_addr, good_addr],
            "failover.test",
            DnsType::A,
            Duration::from_millis(300),
        )
        .unwrap();
        handle.join().unwrap();
        assert_eq!(used, good_addr);
        assert_eq!(resp.answers[0].data, "1.2.3.4");

        // Multi-addr TCP fallback: dead loopback port -> live listener
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let live_addr = listener.local_addr().unwrap();
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_addr = closed.local_addr().unwrap();
        drop(closed);
        let (_stream, connected_addr, _) =
            connect_any_addr(&[closed_addr, live_addr], Duration::from_secs(1)).unwrap();
        assert_eq!(connected_addr, live_addr);
    }
}
