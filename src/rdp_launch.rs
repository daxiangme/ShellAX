//! External RDP launcher with optional SSH jump-host port-forwarding support.
//!
//! Launches the platform-native RDP client (`mstsc.exe` on Windows, Windows App / Microsoft
//! Remote Desktop on macOS, `xfreerdp3` / `xfreerdp` / `remmina` on Linux) either directly
//! against a Windows Server host or through an ephemeral local SSH `-L` tunnel backed by
//! [`crate::forward::Running::start_ephemeral`].
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, ensure, Result};

use crate::forward::{self, Running};
use crate::hosts::HostEntry;
use crate::ssh::Conn;

/// Standard RDP TCP port.
pub const DEFAULT_RDP_PORT: u16 = 3389;

/// Connection target for an external RDP session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RdpTarget {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub domain: Option<String>,
    /// Optional human-readable label (e.g. saved host name) used in temp `.rdp` filenames.
    pub label: Option<String>,
    /// Local port of an active SSH `-L` tunnel (`127.0.0.1:<local_port>`).
    /// When set, the RDP client connects through the loopback tunnel instead of `host:port`.
    pub tunnel_local_port: Option<u16>,
    /// Optional desktop dimensions `(width, height)`.
    pub resolution: Option<(u32, u32)>,
    /// Launch in fullscreen mode when true.
    pub fullscreen: bool,
}

impl RdpTarget {
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port: DEFAULT_RDP_PORT,
            ..Default::default()
        }
    }

    /// Construct an [`RdpTarget`] from a saved [`HostEntry`].
    /// Splits `DOMAIN\user` into `(domain, username)` when present.
    pub fn from_host(entry: &HostEntry) -> Self {
        let (domain, username) = match entry.user.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            Some(u) => match u.split_once('\\') {
                Some((d, name)) if !d.is_empty() && !name.is_empty() => {
                    (Some(d.to_string()), Some(name.to_string()))
                }
                _ => (None, Some(u.to_string())),
            },
            None => (None, None),
        };
        Self {
            host: entry.host.clone(),
            port: entry.effective_rdp_port(),
            username,
            domain,
            label: (!entry.name.trim().is_empty()).then(|| entry.name.clone()),
            tunnel_local_port: None,
            resolution: None,
            fullscreen: false,
        }
    }

    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    pub fn with_username(mut self, username: impl Into<String>) -> Self {
        let u = username.into();
        self.username = (!u.trim().is_empty()).then_some(u);
        self
    }

    pub fn with_domain(mut self, domain: impl Into<String>) -> Self {
        let d = domain.into();
        self.domain = (!d.trim().is_empty()).then_some(d);
        self
    }

    /// Route this RDP target through a local SSH tunnel listening on `127.0.0.1:<local_port>`.
    pub fn with_tunnel_port(mut self, local_port: u16) -> Self {
        self.tunnel_local_port = Some(local_port);
        self
    }

    pub fn with_resolution(mut self, width: u32, height: u32) -> Self {
        self.resolution = Some((width, height));
        self
    }

    pub fn with_fullscreen(mut self, fullscreen: bool) -> Self {
        self.fullscreen = fullscreen;
        self
    }

    /// Destination host passed to the RDP client (`127.0.0.1` when tunneled).
    pub fn effective_host(&self) -> &str {
        if self.tunnel_local_port.is_some() {
            "127.0.0.1"
        } else {
            self.host.trim()
        }
    }

    /// Destination port passed to the RDP client (local tunnel port, else configured/default 3389).
    pub fn effective_port(&self) -> u16 {
        self.tunnel_local_port
            .unwrap_or_else(|| if self.port == 0 { DEFAULT_RDP_PORT } else { self.port })
    }

    /// `host:port` endpoint string (brackets raw IPv6 literals as `[addr]:port`).
    pub fn effective_endpoint(&self) -> String {
        let h = self.effective_host();
        let p = self.effective_port();
        if h.contains(':') && !h.starts_with('[') {
            format!("[{h}]:{p}")
        } else {
            format!("{h}:{p}")
        }
    }

    /// Username formatted as `DOMAIN\user` when both are provided and username has no domain prefix/UPN.
    pub fn effective_username(&self) -> Option<String> {
        let u = self.username.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
        if let Some(d) = self.domain.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !u.contains('\\') && !u.contains('@') {
                return Some(format!("{d}\\{u}"));
            }
        }
        Some(u.to_string())
    }

    /// Validate fields before generating a `.rdp` file or CLI invocation.
    pub fn validate(&self) -> Result<()> {
        let host = self.effective_host();
        ensure!(!host.is_empty(), "RDP host must not be empty");
        ensure!(
            !has_line_break_or_nul(host),
            "RDP host contains invalid control characters"
        );
        if self.tunnel_local_port == Some(0) {
            bail!("RDP tunnel local port must be 1-65535");
        }
        if let Some(u) = self.username.as_deref() {
            ensure!(
                !has_line_break_or_nul(u),
                "RDP username contains invalid control characters"
            );
        }
        if let Some(d) = self.domain.as_deref() {
            ensure!(
                !has_line_break_or_nul(d),
                "RDP domain contains invalid control characters"
            );
        }
        Ok(())
    }
}

fn has_line_break_or_nul(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '\r' | '\n' | '\0'))
}

/// Format the loopback tunnel endpoint `127.0.0.1:<local_port>`.
pub fn tunnel_endpoint(local_port: u16) -> String {
    format!("127.0.0.1:{local_port}")
}

/// Build an ephemeral local-forward [`forward::Spec`] (`127.0.0.1:0 -> target.host:target.port`)
/// suitable for [`Running::start_ephemeral`].
pub fn tunnel_spec(ssh_host_label: &str, target: &RdpTarget) -> forward::Spec {
    forward::Spec {
        host: ssh_host_label.to_string(),
        kind: forward::Kind::L,
        bind_addr: "127.0.0.1".into(),
        bind_port: 0,
        dest_host: target.host.trim().to_string(),
        dest_port: if target.port == 0 {
            DEFAULT_RDP_PORT
        } else {
            target.port
        },
        auto_start: false,
    }
}

/// Start an ephemeral SSH `-L` tunnel for `target` on `conn` and return both the running tunnel
/// handle and a cloned [`RdpTarget`] pointed at `127.0.0.1:<local_port>`.
pub async fn start_tunnel(conn: Arc<Conn>, target: &RdpTarget) -> Result<(Arc<Running>, RdpTarget)> {
    ensure!(!target.host.trim().is_empty(), "RDP host must not be empty");
    let running = Running::new(tunnel_spec(&conn.label, target));
    let local_port = running.start_ephemeral(conn).await?;
    Ok((running, target.clone().with_tunnel_port(local_port)))
}

/// Render standard Microsoft `.rdp` file contents (CRLF line endings).
pub fn render_rdp_file(target: &RdpTarget) -> Result<String> {
    target.validate()?;
    let mut lines = vec![
        format!("full address:s:{}", target.effective_endpoint()),
        "prompt for credentials:i:1".to_string(),
        "administrative session:i:0".to_string(),
        "negotiate security layer:i:1".to_string(),
        "authentication level:i:2".to_string(),
        "enablecredsspsupport:i:1".to_string(),
        "smart sizing:i:1".to_string(),
    ];
    if let Some(u) = target.effective_username() {
        lines.push(format!("username:s:{u}"));
    }
    if let Some(d) = target.domain.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("domain:s:{d}"));
    }
    if target.fullscreen {
        lines.push("screen mode id:i:2".to_string());
    } else if let Some((w, h)) = target.resolution {
        lines.push("screen mode id:i:1".to_string());
        lines.push(format!("desktopwidth:i:{w}"));
        lines.push(format!("desktopheight:i:{h}"));
    }
    let mut body = lines.join("\r\n");
    body.push_str("\r\n");
    Ok(body)
}

fn sanitize_filename(s: &str) -> String {
    let clean: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    if clean.is_empty() {
        "session".into()
    } else {
        clean
    }
}

const STALE_RDP_FILE_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(3600);

/// Best-effort cleanup of stale `shellax-rdp-*.rdp` temp files older than `max_age`.
pub(crate) fn cleanup_stale_rdp_files_in(dir: &Path, max_age: std::time::Duration) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0usize;
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !(name_str.starts_with("shellax-rdp-") && name_str.ends_with(".rdp")) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let is_stale = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age >= max_age);
        if is_stale && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Write a temporary `.rdp` file for `target` and return its path.
/// Opportunistically removes stale `shellax-rdp-*.rdp` temp files older than 1 hour.
pub fn write_temp_rdp_file(target: &RdpTarget) -> Result<PathBuf> {
    let dir = std::env::temp_dir();
    cleanup_stale_rdp_files_in(&dir, STALE_RDP_FILE_MAX_AGE);

    let body = render_rdp_file(target)?;
    let name = sanitize_filename(target.label.as_deref().unwrap_or(target.effective_host()));
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = dir.join(format!(
        "shellax-rdp-{name}-{}-{stamp}.rdp",
        std::process::id()
    ));
    std::fs::write(&path, body.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Macos,
    Linux,
}

impl Platform {
    pub fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            Platform::Windows
        }
        #[cfg(target_os = "macos")]
        {
            Platform::Macos
        }
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            Platform::Linux
        }
    }
}

/// Supported external RDP client applications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RdpClient {
    /// Windows built-in Remote Desktop Connection (`mstsc.exe`).
    Mstsc,
    /// macOS "Windows App" (successor to Microsoft Remote Desktop).
    MacWindowsApp,
    /// macOS legacy "Microsoft Remote Desktop".
    MacMicrosoftRemoteDesktop,
    /// macOS `open <file.rdp>` fallback via default `.rdp` file handler.
    MacOpenRdp,
    /// Linux FreeRDP 3 (`xfreerdp3`).
    XFreeRdp3,
    /// Linux FreeRDP 2 (`xfreerdp`).
    XFreeRdp,
    /// Linux Remmina (`remmina -c <file.rdp>`).
    Remmina,
}

impl RdpClient {
    pub fn display_name(self) -> &'static str {
        match self {
            RdpClient::Mstsc => "Remote Desktop Connection (mstsc.exe)",
            RdpClient::MacWindowsApp => "Windows App",
            RdpClient::MacMicrosoftRemoteDesktop => "Microsoft Remote Desktop",
            RdpClient::MacOpenRdp => "macOS Default RDP Handler",
            RdpClient::XFreeRdp3 => "FreeRDP 3 (xfreerdp3)",
            RdpClient::XFreeRdp => "FreeRDP (xfreerdp)",
            RdpClient::Remmina => "Remmina",
        }
    }

    pub fn needs_rdp_file(self, target: &RdpTarget) -> bool {
        match self {
            RdpClient::MacWindowsApp
            | RdpClient::MacMicrosoftRemoteDesktop
            | RdpClient::MacOpenRdp
            | RdpClient::Remmina => true,
            RdpClient::Mstsc => {
                target.effective_username().is_some()
                    || target.resolution.is_some()
                    || target.fullscreen
            }
            RdpClient::XFreeRdp3 | RdpClient::XFreeRdp => false,
        }
    }
}

/// Detect the best external RDP client for `platform` given pluggable probes (for unit tests).
pub fn detect_client_with(
    platform: Platform,
    app_exists: impl Fn(&str) -> bool,
    bin_exists: impl Fn(&str) -> bool,
) -> Option<RdpClient> {
    match platform {
        Platform::Windows => Some(RdpClient::Mstsc),
        Platform::Macos => {
            if app_exists("Windows App") {
                Some(RdpClient::MacWindowsApp)
            } else if app_exists("Microsoft Remote Desktop") {
                Some(RdpClient::MacMicrosoftRemoteDesktop)
            } else {
                Some(RdpClient::MacOpenRdp)
            }
        }
        Platform::Linux => {
            if bin_exists("xfreerdp3") {
                Some(RdpClient::XFreeRdp3)
            } else if bin_exists("xfreerdp") {
                Some(RdpClient::XFreeRdp)
            } else if bin_exists("remmina") {
                Some(RdpClient::Remmina)
            } else {
                None
            }
        }
    }
}

fn mac_app_installed(app_name: &str) -> bool {
    let bundle = format!("{app_name}.app");
    if Path::new("/Applications").join(&bundle).exists() {
        return true;
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .is_some_and(|h| h.join("Applications").join(&bundle).exists())
}

fn bin_in_path(bin: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| {
        let cand = dir.join(bin);
        cand.is_file()
    })
}

/// Detect the best installed external RDP client on the current host.
pub fn detect_client() -> Option<RdpClient> {
    detect_client_with(Platform::current(), mac_app_installed, bin_in_path)
}

/// Fully constructed external command ready to spawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCommand {
    pub client: RdpClient,
    pub program: String,
    pub args: Vec<String>,
    /// Temporary `.rdp` file associated with this launch, if one was created.
    pub rdp_file: Option<PathBuf>,
}

/// Build the external command line for `client` and `target`.
pub fn build_command(
    client: RdpClient,
    target: &RdpTarget,
    rdp_file: Option<&Path>,
) -> Result<LaunchCommand> {
    target.validate()?;
    let endpoint = target.effective_endpoint();
    match client {
        RdpClient::Mstsc => {
            let args = match rdp_file {
                Some(p) => vec![p.to_string_lossy().into_owned()],
                None => vec![format!("/v:{endpoint}")],
            };
            Ok(LaunchCommand {
                client,
                program: "mstsc.exe".into(),
                args,
                rdp_file: rdp_file.map(Path::to_path_buf),
            })
        }
        RdpClient::MacWindowsApp => {
            let p = rdp_file.ok_or_else(|| anyhow!("Windows App requires an .rdp file"))?;
            Ok(LaunchCommand {
                client,
                program: "open".into(),
                args: vec![
                    "-a".into(),
                    "Windows App".into(),
                    p.to_string_lossy().into_owned(),
                ],
                rdp_file: Some(p.to_path_buf()),
            })
        }
        RdpClient::MacMicrosoftRemoteDesktop => {
            let p = rdp_file
                .ok_or_else(|| anyhow!("Microsoft Remote Desktop requires an .rdp file"))?;
            Ok(LaunchCommand {
                client,
                program: "open".into(),
                args: vec![
                    "-a".into(),
                    "Microsoft Remote Desktop".into(),
                    p.to_string_lossy().into_owned(),
                ],
                rdp_file: Some(p.to_path_buf()),
            })
        }
        RdpClient::MacOpenRdp => {
            let p = rdp_file.ok_or_else(|| anyhow!("open requires an .rdp file"))?;
            Ok(LaunchCommand {
                client,
                program: "open".into(),
                args: vec![p.to_string_lossy().into_owned()],
                rdp_file: Some(p.to_path_buf()),
            })
        }
        RdpClient::XFreeRdp3 | RdpClient::XFreeRdp => {
            let program = if client == RdpClient::XFreeRdp3 {
                "xfreerdp3"
            } else {
                "xfreerdp"
            };
            let mut args = vec![
                format!("/v:{endpoint}"),
                "/dynamic-resolution".into(),
                "/cert:tofu".into(),
            ];
            if let Some(u) = target.username.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                args.push(format!("/u:{u}"));
            }
            if let Some(d) = target.domain.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                args.push(format!("/d:{d}"));
            }
            if target.fullscreen {
                args.push("/f".into());
            } else if let Some((w, h)) = target.resolution {
                args.push(format!("/size:{w}x{h}"));
            }
            Ok(LaunchCommand {
                client,
                program: program.into(),
                args,
                rdp_file: None,
            })
        }
        RdpClient::Remmina => {
            let p = rdp_file.ok_or_else(|| anyhow!("Remmina requires an .rdp file"))?;
            Ok(LaunchCommand {
                client,
                program: "remmina".into(),
                args: vec!["-c".into(), p.to_string_lossy().into_owned()],
                rdp_file: Some(p.to_path_buf()),
            })
        }
    }
}

/// Detect the local RDP client, write a temp `.rdp` file if needed, and return the launch command.
pub fn prepare_launch(target: &RdpTarget) -> Result<LaunchCommand> {
    target.validate()?;
    let client = detect_client().ok_or_else(|| {
        anyhow!(
            "No external RDP client found (install xfreerdp3, xfreerdp, or remmina on Linux; Windows App on macOS)"
        )
    })?;
    let rdp_file = if client.needs_rdp_file(target) {
        Some(write_temp_rdp_file(target)?)
    } else {
        None
    };
    build_command(client, target, rdp_file.as_deref())
}

/// Launch the platform-native external RDP client detached for `target`.
pub fn launch(target: &RdpTarget) -> Result<LaunchCommand> {
    let cmd = prepare_launch(target)?;
    Command::new(&cmd.program)
        .args(&cmd.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| anyhow!("failed to launch {} ({}): {e}", cmd.client.display_name(), cmd.program))?;
    Ok(cmd)
}

/// Per-step progress reported by [`test_rdp_connection`].
#[derive(Debug, Clone)]
pub struct RdpProbeStep {
    pub idx: u8,
    pub ok: Option<bool>,
    pub ms: u128,
    pub detail: String,
}

/// Standard 19-byte TPKT + COTP Connection Request + RDP_NEG_REQ (`PROTOCOL_SSL | PROTOCOL_HYBRID`).
const RDP_X224_CONN_REQ: [u8; 19] = [
    0x03, 0x00, 0x00, 0x13, // TPKT v3, len 19
    0x0e, 0xe0, 0x00, 0x00, 0x00, 0x00, 0x00, // COTP CR (len 14)
    0x01, 0x00, 0x08, 0x00, // RDP_NEG_REQ (type=1, flags=0, len=8)
    0x03, 0x00, 0x00, 0x00, // requestedProtocols = SSL (0x1) | HYBRID/NLA (0x2)
];

/// Parse a TPKT + COTP Connection Confirm (`0xD0`) response from an RDP server.
pub fn parse_x224_response(buf: &[u8]) -> Result<String> {
    if buf.len() < 11 {
        bail!("incomplete RDP response ({} bytes)", buf.len());
    }
    if buf[0] != 0x03 {
        bail!("not an RDP/TPKT service (header 0x{:02x})", buf[0]);
    }
    let tpkt_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    if tpkt_len < 11 {
        bail!("invalid TPKT length ({tpkt_len})");
    }
    // COTP PDU type is upper nibble of buf[5]; 0xD0 = Connection Confirm (CC)
    if (buf[5] & 0xF0) != 0xD0 {
        bail!("unexpected COTP PDU 0x{:02x} (expected CC 0xD0)", buf[5]);
    }
    if buf.len() >= 19 {
        let neg_type = buf[11];
        let val = u32::from_le_bytes([buf[15], buf[16], buf[17], buf[18]]);
        if neg_type == 0x02 {
            let proto = if (val & 0x02) != 0 {
                "NLA / CredSSP"
            } else if (val & 0x01) != 0 {
                "TLS"
            } else {
                "Standard RDP"
            };
            return Ok(format!("RDP ready ({proto})"));
        } else if neg_type == 0x03 {
            let reason = match val {
                1 => "SSL required by server",
                2 => "SSL not allowed by server",
                3 => "SSL cert not on server",
                4 => "inconsistent security flags",
                5 => "Hybrid/NLA required by server",
                6 => "SSL with user auth required",
                _ => "security negotiation rejected",
            };
            return Ok(format!("RDP reachable ({reason})"));
        }
    }
    Ok("RDP ready (X.224 CC)".into())
}

/// 3-step RDP connectivity probe: 0=DNS, 1=TCP connect, 2=RDP X.224 handshake.
pub async fn test_rdp_connection(
    host: &str,
    port: u16,
    timeout_secs: u64,
    tx: flume::Sender<RdpProbeStep>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dur = std::time::Duration::from_secs(timeout_secs.max(2));
    let host = host.trim().to_string();

    // Step 0: DNS resolution
    let t0 = std::time::Instant::now();
    let resolved = match tokio::time::timeout(dur, tokio::net::lookup_host((host.as_str(), port))).await {
        Ok(Ok(addrs)) => {
            let list: Vec<std::net::SocketAddr> = addrs.collect();
            if list.is_empty() {
                Err("no addresses returned".to_string())
            } else {
                Ok(list)
            }
        }
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!("DNS timeout ({timeout_secs}s)")),
    };
    let addrs = match resolved {
        Ok(list) => {
            let _ = tx.send(RdpProbeStep {
                idx: 0,
                ok: Some(true),
                ms: t0.elapsed().as_millis(),
                detail: list[0].ip().to_string(),
            });
            list
        }
        Err(e) => {
            let _ = tx.send(RdpProbeStep {
                idx: 0,
                ok: Some(false),
                ms: t0.elapsed().as_millis(),
                detail: e,
            });
            return;
        }
    };

    // Step 1: TCP connect (try IPv4/IPv6 candidates)
    let t1 = std::time::Instant::now();
    let mut connected: Option<(tokio::net::TcpStream, std::net::SocketAddr)> = None;
    let mut last_err = String::new();
    for addr in addrs.iter().take(4) {
        let rem = dur.saturating_sub(t1.elapsed());
        if rem.is_zero() {
            last_err = format!("TCP timeout ({timeout_secs}s)");
            break;
        }
        match tokio::time::timeout(rem, tokio::net::TcpStream::connect(*addr)).await {
            Ok(Ok(stream)) => {
                connected = Some((stream, *addr));
                break;
            }
            Ok(Err(e)) => last_err = e.to_string(),
            Err(_) => last_err = format!("TCP timeout ({timeout_secs}s)"),
        }
    }
    let mut stream = match connected {
        Some((stream, peer)) => {
            let _ = tx.send(RdpProbeStep {
                idx: 1,
                ok: Some(true),
                ms: t1.elapsed().as_millis(),
                detail: format!("{peer}"),
            });
            stream
        }
        None => {
            let _ = tx.send(RdpProbeStep {
                idx: 1,
                ok: Some(false),
                ms: t1.elapsed().as_millis(),
                detail: last_err,
            });
            return;
        }
    };

    // Step 2: RDP X.224 Connection Request / Confirm
    let t2 = std::time::Instant::now();
    let probe_res = tokio::time::timeout(dur, async {
        stream.write_all(&RDP_X224_CONN_REQ).await?;
        let mut buf = [0u8; 64];
        let n = stream.read(&mut buf).await?;
        parse_x224_response(&buf[..n])
    })
    .await;
    match probe_res {
        Ok(Ok(detail)) => {
            let _ = tx.send(RdpProbeStep {
                idx: 2,
                ok: Some(true),
                ms: t2.elapsed().as_millis(),
                detail,
            });
        }
        Ok(Err(e)) => {
            let _ = tx.send(RdpProbeStep {
                idx: 2,
                ok: Some(false),
                ms: t2.elapsed().as_millis(),
                detail: e.to_string(),
            });
        }
        Err(_) => {
            let _ = tx.send(RdpProbeStep {
                idx: 2,
                ok: Some(false),
                ms: t2.elapsed().as_millis(),
                detail: format!("RDP handshake timeout ({timeout_secs}s)"),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rdp_target_from_host_and_tunnel_endpoint() {
        let entry = HostEntry {
            name: "win-dc01".into(),
            host: "10.10.0.50".into(),
            user: Some(r"CORP\Administrator".into()),
            rdp_port: Some(13389),
            ..Default::default()
        };
        let t = RdpTarget::from_host(&entry);
        assert_eq!(t.host, "10.10.0.50");
        assert_eq!(t.port, 13389);
        assert_eq!(t.domain.as_deref(), Some("CORP"));
        assert_eq!(t.username.as_deref(), Some("Administrator"));
        assert_eq!(
            t.effective_username().as_deref(),
            Some(r"CORP\Administrator")
        );
        assert_eq!(t.effective_endpoint(), "10.10.0.50:13389");

        // Tunnel overrides host/port cleanly to 127.0.0.1:<local_port>
        let tun = t.clone().with_tunnel_port(54321);
        assert_eq!(tun.effective_host(), "127.0.0.1");
        assert_eq!(tun.effective_port(), 54321);
        assert_eq!(tun.effective_endpoint(), tunnel_endpoint(54321));
        assert_eq!(tun.effective_endpoint(), "127.0.0.1:54321");

        // Default port fallback + IPv6 bracketing
        let v6 = RdpTarget::new("fd00::10");
        assert_eq!(v6.effective_endpoint(), "[fd00::10]:3389");

        // Ephemeral SSH forward spec
        let spec = tunnel_spec("ops@bastion:22", &t);
        assert_eq!(spec.kind, forward::Kind::L);
        assert_eq!(spec.bind_addr, "127.0.0.1");
        assert_eq!(spec.bind_port, 0);
        assert_eq!(spec.dest_host, "10.10.0.50");
        assert_eq!(spec.dest_port, 13389);
    }

    #[test]
    fn rdp_file_generation_and_validation() {
        let t = RdpTarget::new("10.0.2.15")
            .with_port(3389)
            .with_domain("PROD")
            .with_username("ops")
            .with_resolution(1920, 1080);
        let rdp = render_rdp_file(&t).unwrap();
        assert!(rdp.contains("full address:s:10.0.2.15:3389\r\n"));
        assert!(rdp.contains("username:s:PROD\\ops\r\n"));
        assert!(rdp.contains("domain:s:PROD\r\n"));
        assert!(rdp.contains("desktopwidth:i:1920\r\n"));
        assert!(rdp.contains("desktopheight:i:1080\r\n"));
        assert!(rdp.contains("enablecredsspsupport:i:1\r\n"));

        // Temp file round-trip
        let path = write_temp_rdp_file(&t).unwrap();
        assert!(path.exists());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), rdp);
        let _ = std::fs::remove_file(&path);

        // Rejects empty host and newline injection
        assert!(render_rdp_file(&RdpTarget::new("")).is_err());
        assert!(render_rdp_file(&RdpTarget::new("10.0.0.1\r\nusername:s:evil")).is_err());
        assert!(
            render_rdp_file(&RdpTarget::new("10.0.0.1").with_username("bad\nuser")).is_err()
        );
    }

    #[test]
    fn platform_client_detection_and_command_builders() {
        assert_eq!(
            detect_client_with(Platform::Windows, |_| false, |_| false),
            Some(RdpClient::Mstsc)
        );
        assert_eq!(
            detect_client_with(Platform::Macos, |a| a == "Windows App", |_| false),
            Some(RdpClient::MacWindowsApp)
        );
        assert_eq!(
            detect_client_with(
                Platform::Macos,
                |a| a == "Microsoft Remote Desktop",
                |_| false
            ),
            Some(RdpClient::MacMicrosoftRemoteDesktop)
        );
        assert_eq!(
            detect_client_with(Platform::Macos, |_| false, |_| false),
            Some(RdpClient::MacOpenRdp)
        );
        assert_eq!(
            detect_client_with(Platform::Linux, |_| false, |b| b == "xfreerdp3"),
            Some(RdpClient::XFreeRdp3)
        );
        assert_eq!(
            detect_client_with(Platform::Linux, |_| false, |b| b == "xfreerdp"),
            Some(RdpClient::XFreeRdp)
        );
        assert_eq!(
            detect_client_with(Platform::Linux, |_| false, |b| b == "remmina"),
            Some(RdpClient::Remmina)
        );
        assert_eq!(
            detect_client_with(Platform::Linux, |_| false, |_| false),
            None
        );

        let direct = RdpTarget::new("10.0.1.5");
        let mstsc_direct = build_command(RdpClient::Mstsc, &direct, None).unwrap();
        assert_eq!(mstsc_direct.program, "mstsc.exe");
        assert_eq!(mstsc_direct.args, vec!["/v:10.0.1.5:3389"]);

        let f = Path::new("/tmp/test.rdp");
        let tun = RdpTarget::new("10.0.1.5")
            .with_username("Administrator")
            .with_domain("CORP")
            .with_tunnel_port(49152)
            .with_fullscreen(true);

        let mstsc_file = build_command(RdpClient::Mstsc, &tun, Some(f)).unwrap();
        assert_eq!(mstsc_file.args, vec!["/tmp/test.rdp"]);

        let mac_app = build_command(RdpClient::MacWindowsApp, &tun, Some(f)).unwrap();
        assert_eq!(mac_app.program, "open");
        assert_eq!(mac_app.args, vec!["-a", "Windows App", "/tmp/test.rdp"]);

        let mac_open = build_command(RdpClient::MacOpenRdp, &tun, Some(f)).unwrap();
        assert_eq!(mac_open.args, vec!["/tmp/test.rdp"]);

        let freerdp = build_command(RdpClient::XFreeRdp3, &tun, None).unwrap();
        assert_eq!(freerdp.program, "xfreerdp3");
        assert_eq!(
            freerdp.args,
            vec![
                "/v:127.0.0.1:49152",
                "/dynamic-resolution",
                "/cert:tofu",
                "/u:Administrator",
                "/d:CORP",
                "/f",
            ]
        );

        let remmina = build_command(RdpClient::Remmina, &tun, Some(f)).unwrap();
        assert_eq!(remmina.program, "remmina");
        assert_eq!(remmina.args, vec!["-c", "/tmp/test.rdp"]);
    }

    #[test]
    fn cleanup_stale_rdp_files_removes_only_matching_stale_files() {
        let dir = std::env::temp_dir().join(format!(
            "shellax-rdp-cleanup-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let rdp1 = dir.join("shellax-rdp-host1-123.rdp");
        let keep_other = dir.join("unrelated-file.rdp");
        let keep_txt = dir.join("shellax-rdp-note.txt");
        std::fs::write(&rdp1, b"a").unwrap();
        std::fs::write(&keep_other, b"b").unwrap();
        std::fs::write(&keep_txt, b"c").unwrap();

        // With 1-hour max_age, brand-new file is NOT deleted
        assert_eq!(
            cleanup_stale_rdp_files_in(&dir, std::time::Duration::from_secs(3600)),
            0
        );
        assert!(rdp1.exists());

        // With 0-second max_age, matching shellax-rdp-*.rdp IS deleted, unrelated files kept
        assert_eq!(
            cleanup_stale_rdp_files_in(&dir, std::time::Duration::ZERO),
            1
        );
        assert!(!rdp1.exists());
        assert!(keep_other.exists());
        assert!(keep_txt.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_x224_response_handles_nla_tls_and_errors() {
        // Valid NLA/CredSSP confirm (19 bytes)
        let nla = [
            0x03, 0x00, 0x00, 0x13, 0x0e, 0xd0, 0x00, 0x00, 0x12, 0x34, 0x00, 0x02, 0x00, 0x08,
            0x00, 0x02, 0x00, 0x00, 0x00,
        ];
        assert!(parse_x224_response(&nla).unwrap().contains("NLA"));

        // Non-TPKT HTTP banner rejected
        assert!(parse_x224_response(b"HTTP/1.1 200 OK\r\n").is_err());

        // Loopback end-to-end test_rdp_connection
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                if let Ok((mut s, _)) = listener.accept().await {
                    let mut req = [0u8; 32];
                    let _ = s.read(&mut req).await;
                    let _ = s.write_all(&nla).await;
                }
            });
            let (tx, rx) = flume::unbounded();
            test_rdp_connection("127.0.0.1", port, 3, tx).await;
            let steps: Vec<_> = rx.try_iter().collect();
            assert_eq!(steps.len(), 3);
            assert!(steps.iter().all(|s| s.ok == Some(true)));
            assert!(steps[2].detail.contains("NLA"));
        });
    }
}
