//! Wire protocol types for `shellax-ext-winops` (NDJSON JSON-RPC v1).

use std::io::{Read, Write};

use anyhow::{Context, Result};
use base64::Engine as _;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROTOCOL_API: u32 = 1;
pub const CAPABILITIES: &[&str] = &["rdp", "winrm", "win-ops"];
pub const MANIFEST_JSON: &str = r#"{"id":"win-ops","name":"Windows Server & Ops Suite","version":"0.1.0","kind":"sidecar","protocol_api":1,"capabilities":["rdp","winrm","win-ops"]}"#;
pub const FRAME_ENCODING_ZLIB_BGRA: &str = "zlib_bgra";

/// Manifest emitted by `--manifest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: String,
    pub protocol_api: u32,
    pub capabilities: Vec<String>,
}

impl Manifest {
    pub fn current() -> Self {
        Self {
            id: "win-ops".to_string(),
            name: "Windows Server & Ops Suite".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            kind: "sidecar".to_string(),
            protocol_api: PROTOCOL_API,
            capabilities: CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
        }
    }
}

/// Incoming NDJSON request frame on stdin.
#[derive(Debug, Clone, Deserialize)]
pub struct RpcRequest {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// Outgoing NDJSON response frame on stdout.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcResponse {
    pub id: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl RpcResponse {
    pub fn ok(id: u64, result: Value) -> Self {
        Self {
            id,
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: u64, error: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            result: None,
            error: Some(error.into()),
        }
    }
}

/// Outgoing asynchronous server push event on stdout.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushEvent {
    pub event: String,
    pub session_id: String,
    pub data: Value,
}

impl PushEvent {
    pub fn new(event: impl Into<String>, session_id: impl Into<String>, data: Value) -> Self {
        Self {
            event: event.into(),
            session_id: session_id.into(),
            data,
        }
    }
}

/// Response payload for `ping`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PingResult {
    pub ok: bool,
    pub protocol_api: u32,
    pub capabilities: Vec<String>,
}

impl PingResult {
    pub fn current() -> Self {
        Self {
            ok: true,
            protocol_api: PROTOCOL_API,
            capabilities: CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
        }
    }
}

/// Response payload for `shutdown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShutdownResult {
    pub shutdown: bool,
}

// ---------- WinRM / WS-Man ----------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WinRmAuth {
    #[default]
    Auto,
    Ntlm,
    Basic,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageEncryption {
    /// Encrypt HTTP+NTLM SOAP messages (`multipart/encrypted`); leave HTTPS (already TLS) unencrypted.
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WinRmConnParams {
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub tls: Option<bool>,
    #[serde(default)]
    pub insecure_tls: bool,
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub auth: WinRmAuth,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub message_encryption: MessageEncryption,
}

impl WinRmConnParams {
    pub fn effective_tls(&self) -> bool {
        self.tls.unwrap_or_else(|| self.port == Some(5986))
    }

    pub fn effective_port(&self) -> u16 {
        self.port
            .unwrap_or_else(|| if self.effective_tls() { 5986 } else { 5985 })
    }

    pub fn effective_timeout_secs(&self, default_secs: u64) -> u64 {
        self.timeout_secs.unwrap_or(default_secs).clamp(1, 3600)
    }

    pub fn validate(&self) -> Result<()> {
        if self.host.trim().is_empty() {
            anyhow::bail!("winrm host must not be empty");
        }
        if self
            .host
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
        {
            anyhow::bail!("winrm host must not contain control or whitespace characters");
        }
        if self.effective_port() == 0 {
            anyhow::bail!("winrm port must be between 1 and 65535");
        }
        if self.username.trim().is_empty() {
            anyhow::bail!("winrm username must not be empty");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WinRmShell {
    #[default]
    #[serde(alias = "ps", alias = "pwsh")]
    PowerShell,
    Cmd,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WinRmExecParams {
    #[serde(flatten)]
    pub conn: WinRmConnParams,
    pub command: String,
    #[serde(default)]
    pub shell: WinRmShell,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinRmTestResult {
    pub hostname: String,
    pub os_caption: String,
    pub ps_version: String,
    pub latency_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinRmExecResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WinDisk {
    pub mount: String,
    pub size_kb: u64,
    pub used_kb: u64,
    pub pct: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WinStats {
    pub cpu: Option<f32>,
    pub cpus: u32,
    pub mem_total_kb: u64,
    pub mem_avail_kb: u64,
    pub swap_total_kb: u64,
    pub swap_free_kb: u64,
    pub uptime_secs: u64,
    pub disks: Vec<WinDisk>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WinProcessesParams {
    #[serde(flatten)]
    pub conn: WinRmConnParams,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WinProcess {
    pub pid: u32,
    pub user: String,
    pub cpu: f32,
    pub mem: f32,
    pub rss_kb: u64,
    pub comm: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinService {
    pub unit: String,
    pub load: String,
    pub active: String,
    pub sub: String,
    pub desc: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WinEventsParams {
    #[serde(flatten)]
    pub conn: WinRmConnParams,
    #[serde(default)]
    pub log_name: Option<String>,
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub max_events: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinEventRow {
    pub time: String,
    pub level: String,
    pub provider: String,
    pub id: u32,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinTaskRow {
    pub name: String,
    pub path: String,
    pub state: String,
    pub last_run: String,
    pub next_run: String,
    pub last_result: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinIisSite {
    pub name: String,
    pub id: u64,
    pub state: String,
    pub bindings: String,
    pub app_pool: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinIisPool {
    pub name: String,
    pub state: String,
    pub runtime: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinIisInfo {
    pub available: bool,
    pub sites: Vec<WinIisSite>,
    pub app_pools: Vec<WinIisPool>,
}

// ---------- Embedded RDP ----------

fn default_rdp_port() -> u16 {
    3389
}

fn default_rdp_width() -> u16 {
    1280
}

fn default_rdp_height() -> u16 {
    800
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct RdpConnectParams {
    #[serde(default)]
    pub session_id: Option<String>,
    pub host: String,
    #[serde(default = "default_rdp_port")]
    pub port: u16,
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default = "default_rdp_width")]
    pub width: u16,
    #[serde(default = "default_rdp_height")]
    pub height: u16,
    #[serde(default = "default_true")]
    pub insecure_tls: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RdpConnectResult {
    pub session_id: String,
    pub width: u16,
    pub height: u16,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RdpInputParams {
    pub session_id: String,
    pub kind: String,
    #[serde(default)]
    pub scancode: Option<u16>,
    #[serde(default)]
    pub extended: Option<bool>,
    #[serde(default)]
    pub pressed: Option<bool>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub ch: Option<char>,
    #[serde(default)]
    pub codepoint: Option<u32>,
    #[serde(default)]
    pub x: Option<u16>,
    #[serde(default)]
    pub y: Option<u16>,
    #[serde(default)]
    pub button: Option<Value>,
    #[serde(default)]
    pub delta: Option<i16>,
    #[serde(default)]
    pub horizontal: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RdpResizeParams {
    pub session_id: String,
    pub width: u16,
    pub height: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RdpResizeResult {
    pub width: u16,
    pub height: u16,
    pub sent: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RdpDisconnectParams {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RdpDisconnectResult {
    pub disconnected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RdpFrameData {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub fb_w: u16,
    pub fb_h: u16,
    pub encoding: String,
    pub data_b64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RdpClosedData {
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RdpErrorData {
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RdpClipboardData {
    pub text: String,
}

/// Compress raw BGRA pixels with fast zlib and encode as standard Base64.
pub fn encode_zlib_bgra(bgra: &[u8]) -> Result<String> {
    let mut encoder = ZlibEncoder::new(Vec::with_capacity(bgra.len() / 2), Compression::fast());
    encoder
        .write_all(bgra)
        .context("compress BGRA frame rect with zlib")?;
    let compressed = encoder.finish().context("finish zlib BGRA frame compression")?;
    Ok(base64::engine::general_purpose::STANDARD.encode(compressed))
}

/// Decode Base64 and inflate a `zlib_bgra` payload back to raw BGRA bytes.
pub fn decode_zlib_bgra(data_b64: &str) -> Result<Vec<u8>> {
    let compressed = base64::engine::general_purpose::STANDARD
        .decode(data_b64)
        .context("decode base64 frame payload")?;
    let mut decoder = ZlibDecoder::new(compressed.as_slice());
    let mut out = Vec::new();
    decoder
        .read_to_end(&mut out)
        .context("inflate zlib BGRA frame payload")?;
    Ok(out)
}
