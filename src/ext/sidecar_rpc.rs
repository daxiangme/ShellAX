//! Host-side NDJSON JSON-RPC client for the `win-ops` native sidecar (`shellax-ext-winops`).
//!
//! Wire protocol (one compact JSON object per line over stdin/stdout):
//! - Request:  `{"id": 1, "method": "ping", "params": {}}`
//! - Response: `{"id": 1, "ok": true, "result": ...}` or `{"id": 1, "ok": false, "error": "..."}`
//! - Event:    `{"event": "rdp.frame"|"rdp.closed"|"rdp.error"|"rdp.clipboard", "session_id": "...", "data": {...}}`
//!
//! Also supports `--manifest` probing and pure-Rust RFC 1950 zlib BGRA frame decoding
//! (reusing `zip_extract::inflate_raw` without adding external dependencies).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::hosts::HostEntry;
use crate::hosttools::{
    self, Proc, Service, WinEventRow, WinIisSnapshot, WinMonitorSample, WinTaskRow,
};

use super::catalog::PROTOCOL_API;
use super::registry::{bundled_ext_dirs, resolve_sidecar_binary};
use super::zip_extract::inflate_raw;

const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RDP_FRAME_BYTES: usize = 64 * 1024 * 1024; // 64 MiB safety cap

fn default_protocol_api() -> u32 {
    PROTOCOL_API
}

fn default_winrm_auth() -> String {
    "auto".to_string()
}

/// Manifest JSON returned by `shellax-ext-winops --manifest`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarManifest {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default = "default_protocol_api")]
    pub protocol_api: u32,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// Result of `ping` RPC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PingResult {
    #[serde(default)]
    pub ok: bool,
    #[serde(default = "default_protocol_api")]
    pub protocol_api: u32,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// Connection parameters shared across all `winrm.*` RPC calls.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinRmTarget {
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub tls: bool,
    #[serde(default)]
    pub insecure_tls: bool,
    pub username: String,
    pub password: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// `"auto"` | `"ntlm"` | `"basic"`
    #[serde(default = "default_winrm_auth")]
    pub auth: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

impl WinRmTarget {
    /// Builds a [`WinRmTarget`] from a [`HostEntry`] and resolved credentials.
    pub fn from_host(
        entry: &HostEntry,
        username: String,
        password: String,
        domain: Option<String>,
    ) -> Self {
        let tls = entry.winrm_tls.unwrap_or(false);
        Self {
            host: entry.host.clone(),
            port: entry.effective_winrm_port(),
            tls,
            insecure_tls: tls, // Windows Server self-signed WinRM HTTPS certs are common in labs/intranets
            username,
            password,
            domain: domain.filter(|d| !d.trim().is_empty()),
            auth: default_winrm_auth(),
            timeout_secs: Some(30),
        }
    }

    fn to_json_map(&self) -> serde_json::Map<String, Value> {
        let mut m = serde_json::Map::new();
        m.insert("host".into(), Value::String(self.host.clone()));
        m.insert("port".into(), json!(self.port));
        m.insert("tls".into(), Value::Bool(self.tls));
        m.insert("insecure_tls".into(), Value::Bool(self.insecure_tls));
        m.insert("username".into(), Value::String(self.username.clone()));
        m.insert("password".into(), Value::String(self.password.clone()));
        if let Some(d) = self.domain.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            m.insert("domain".into(), Value::String(d.to_string()));
        }
        let auth = if self.auth.trim().is_empty() {
            "auto"
        } else {
            self.auth.trim()
        };
        m.insert("auth".into(), Value::String(auth.to_string()));
        if let Some(secs) = self.timeout_secs {
            m.insert("timeout_secs".into(), json!(secs));
        }
        m
    }
}

/// Result of `winrm.test`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinRmTestResult {
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub os_caption: String,
    #[serde(default)]
    pub ps_version: String,
    #[serde(default)]
    pub latency_ms: u64,
}

/// Result of `winrm.exec`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinRmExecResult {
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
    #[serde(default)]
    pub exit_code: i32,
    #[serde(default)]
    pub duration_ms: u64,
}

/// Parameters for `rdp.connect`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RdpConnectParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    pub width: u16,
    pub height: u16,
    #[serde(default)]
    pub insecure_tls: bool,
}

impl Default for RdpConnectParams {
    fn default() -> Self {
        Self {
            session_id: None,
            host: String::new(),
            port: 3389,
            username: String::new(),
            password: String::new(),
            domain: None,
            width: 1280,
            height: 720,
            insecure_tls: true,
        }
    }
}

/// Result of `rdp.connect`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RdpConnectResult {
    pub session_id: String,
    #[serde(default)]
    pub width: u16,
    #[serde(default)]
    pub height: u16,
}

/// Result of `rdp.resize`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RdpResizeResult {
    #[serde(default)]
    pub width: u16,
    #[serde(default)]
    pub height: u16,
    #[serde(default)]
    pub sent: bool,
}

/// Mouse button names accepted by `shellax-ext-winops` `rdp.input`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RdpMouseButton {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

impl RdpMouseButton {
    pub fn as_str(self) -> &'static str {
        match self {
            RdpMouseButton::Left => "left",
            RdpMouseButton::Right => "right",
            RdpMouseButton::Middle => "middle",
            RdpMouseButton::X1 => "x1",
            RdpMouseButton::X2 => "x2",
        }
    }
}

/// Input event forwarded to `rdp.input`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RdpInput {
    Key {
        scancode: u16,
        pressed: bool,
        extended: bool,
    },
    Unicode {
        ch: char,
        pressed: bool,
    },
    Text {
        text: String,
    },
    MouseMove {
        x: u16,
        y: u16,
    },
    MouseButton {
        x: u16,
        y: u16,
        button: RdpMouseButton,
        pressed: bool,
    },
    Wheel {
        x: u16,
        y: u16,
        delta: i16,
        horizontal: bool,
    },
    CtrlAltDel,
}

impl RdpInput {
    pub fn to_params(&self, session_id: &str) -> Value {
        match self {
            RdpInput::Key {
                scancode,
                pressed,
                extended,
            } => json!({
                "session_id": session_id,
                "kind": "key",
                "scancode": scancode,
                "pressed": pressed,
                "extended": extended,
            }),
            RdpInput::Unicode { ch, pressed } => json!({
                "session_id": session_id,
                "kind": "unicode",
                "ch": ch.to_string(),
                "pressed": pressed,
            }),
            RdpInput::Text { text } => json!({
                "session_id": session_id,
                "kind": "text",
                "text": text,
            }),
            RdpInput::MouseMove { x, y } => json!({
                "session_id": session_id,
                "kind": "mouse_move",
                "x": x,
                "y": y,
            }),
            RdpInput::MouseButton {
                x,
                y,
                button,
                pressed,
            } => json!({
                "session_id": session_id,
                "kind": "mouse_button",
                "x": x,
                "y": y,
                "button": button.as_str(),
                "pressed": pressed,
            }),
            RdpInput::Wheel {
                x,
                y,
                delta,
                horizontal,
            } => json!({
                "session_id": session_id,
                "kind": "wheel",
                "x": x,
                "y": y,
                "delta": delta,
                "horizontal": horizontal,
            }),
            RdpInput::CtrlAltDel => json!({
                "session_id": session_id,
                "kind": "ctrl_alt_del",
            }),
        }
    }
}

/// Dirty-rectangle framebuffer update emitted via `rdp.frame` push event.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RdpFrameEvent {
    #[serde(default)]
    pub x: u16,
    #[serde(default)]
    pub y: u16,
    #[serde(default)]
    pub w: u16,
    #[serde(default)]
    pub h: u16,
    #[serde(default)]
    pub fb_w: u16,
    #[serde(default)]
    pub fb_h: u16,
    #[serde(default)]
    pub encoding: String,
    #[serde(default)]
    pub data_b64: String,
}

/// Asynchronous server push events emitted on sidecar stdout.
#[derive(Clone, Debug, PartialEq)]
pub enum SidecarEvent {
    RdpFrame {
        session_id: String,
        frame: RdpFrameEvent,
    },
    RdpClosed {
        session_id: String,
        reason: String,
    },
    RdpError {
        session_id: String,
        message: String,
    },
    RdpClipboard {
        session_id: String,
        text: String,
    },
    Unknown {
        event: String,
        session_id: String,
        data: Value,
    },
}

/// Wire request line serialized to sidecar stdin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RpcRequest {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// Wire response line parsed from sidecar stdout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RpcResponse {
    pub id: u64,
    pub ok: bool,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Parsed NDJSON stdout line from a sidecar process.
#[derive(Clone, Debug, PartialEq)]
pub enum WireMessage {
    Response(RpcResponse),
    Event(SidecarEvent),
}

/// Serializes an RPC request into a single NDJSON line (including trailing `\n`).
pub fn encode_rpc_request(id: u64, method: &str, params: &Value) -> Result<String, String> {
    let req = RpcRequest {
        id,
        method: method.to_string(),
        params: params.clone(),
    };
    let mut line =
        serde_json::to_string(&req).map_err(|e| format!("failed to serialize RPC request: {e}"))?;
    line.push('\n');
    Ok(line)
}

/// Parses one NDJSON line emitted by a sidecar into either an [`RpcResponse`] or a [`SidecarEvent`].
pub fn parse_wire_line(line: &str) -> Result<WireMessage, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err("empty wire line".into());
    }
    let val: Value =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid sidecar JSON line: {e}"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| "sidecar message must be a JSON object".to_string())?;

    if let Some(ev_name) = obj.get("event").and_then(|v| v.as_str()) {
        let session_id = obj
            .get("session_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let data = obj.get("data").cloned().unwrap_or(Value::Null);
        let event = match ev_name {
            "rdp.frame" => {
                let frame: RdpFrameEvent = serde_json::from_value(data)
                    .map_err(|e| format!("invalid rdp.frame payload: {e}"))?;
                SidecarEvent::RdpFrame { session_id, frame }
            }
            "rdp.closed" => {
                let reason = extract_text_field(&data, &["reason", "message", "error"]);
                SidecarEvent::RdpClosed { session_id, reason }
            }
            "rdp.error" => {
                let message = extract_text_field(&data, &["message", "error", "reason"]);
                SidecarEvent::RdpError {
                    session_id,
                    message,
                }
            }
            "rdp.clipboard" => {
                let text = extract_text_field(&data, &["text", "content"]);
                SidecarEvent::RdpClipboard { session_id, text }
            }
            other => SidecarEvent::Unknown {
                event: other.to_string(),
                session_id,
                data,
            },
        };
        return Ok(WireMessage::Event(event));
    }

    if obj.contains_key("id") {
        let resp: RpcResponse = serde_json::from_value(val)
            .map_err(|e| format!("invalid sidecar RPC response: {e}"))?;
        return Ok(WireMessage::Response(resp));
    }

    Err("unrecognized sidecar JSON message (expected 'id' or 'event')".into())
}

fn extract_text_field(data: &Value, keys: &[&str]) -> String {
    if let Some(s) = data.as_str() {
        return s.to_string();
    }
    if let Some(obj) = data.as_object() {
        for &k in keys {
            if let Some(s) = obj.get(k).and_then(|v| v.as_str()) {
                return s.to_string();
            }
        }
    }
    String::new()
}

/// Computes RFC 1950 Adler-32 checksum using chunked modulo reduction (`NMAX = 5552`)
/// to avoid per-byte modulo division on large RDP frames.
pub(crate) fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    // Largest n such that 255 * n * (n + 1) / 2 + (n + 1) * (MOD_ADLER - 1) <= u32::MAX.
    const NMAX: usize = 5552;
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for chunk in data.chunks(NMAX) {
        for &b in chunk {
            s1 += b as u32;
            s2 += s1;
        }
        s1 %= MOD_ADLER;
        s2 %= MOD_ADLER;
    }
    (s2 << 16) | s1
}

/// Inflates an RFC 1950 zlib stream using our pure-Rust DEFLATE decoder and verifies Adler-32.
pub fn inflate_zlib(zlib: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
    if zlib.len() < 6 {
        return Err("zlib stream too short".into());
    }
    let cmf = zlib[0];
    let flg = zlib[1];
    if (cmf & 0x0f) != 8 {
        return Err(format!("unsupported zlib compression method {}", cmf & 0x0f));
    }
    if ((cmf as u16) * 256 + (flg as u16)) % 31 != 0 {
        return Err("invalid zlib header checksum".into());
    }
    let has_dict = (flg & 0x20) != 0;
    let header_len = if has_dict { 6 } else { 2 };
    if zlib.len() < header_len + 4 {
        return Err("truncated zlib payload".into());
    }
    if has_dict {
        return Err("preset zlib dictionaries are not supported".into());
    }
    let deflate_slice = &zlib[header_len..zlib.len() - 4];
    let expected_adler = u32::from_be_bytes([
        zlib[zlib.len() - 4],
        zlib[zlib.len() - 3],
        zlib[zlib.len() - 2],
        zlib[zlib.len() - 1],
    ]);
    let decoded = inflate_raw(deflate_slice, max_out)?;
    let got_adler = adler32(&decoded);
    if got_adler != expected_adler {
        return Err(format!(
            "zlib Adler-32 mismatch (expected {expected_adler:08x}, got {got_adler:08x})"
        ));
    }
    Ok(decoded)
}

/// Decodes an [`RdpFrameEvent`] (`"zlib_bgra"` or `"raw_bgra"`) into raw BGRA32 pixels.
pub fn decode_rdp_frame_bgra(frame: &RdpFrameEvent) -> Result<Vec<u8>, String> {
    let expected_len = (frame.w as usize)
        .checked_mul(frame.h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "RDP frame dimensions overflow".to_string())?;
    if expected_len > MAX_RDP_FRAME_BYTES {
        return Err(format!(
            "RDP frame exceeds maximum allowed size ({expected_len} > {MAX_RDP_FRAME_BYTES} bytes)"
        ));
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(frame.data_b64.trim())
        .map_err(|e| format!("invalid base64 in RDP frame: {e}"))?;

    let pixels = match frame.encoding.trim().to_ascii_lowercase().as_str() {
        "" | "zlib_bgra" => {
            let cap = if expected_len > 0 {
                expected_len
            } else {
                MAX_RDP_FRAME_BYTES
            };
            inflate_zlib(&raw, cap)?
        }
        "raw_bgra" => raw,
        other => {
            return Err(format!("unsupported RDP frame encoding '{other}'"));
        }
    };

    if expected_len > 0 && pixels.len() != expected_len {
        return Err(format!(
            "RDP BGRA byte length mismatch: expected {expected_len} ({}x{}x4), got {}",
            frame.w,
            frame.h,
            pixels.len()
        ));
    }
    Ok(pixels)
}

/// Executes `<bin> --manifest` and parses its JSON [`SidecarManifest`].
pub fn probe_sidecar_manifest(bin: &Path) -> Result<SidecarManifest, String> {
    if !bin.is_file() {
        return Err(format!("sidecar binary not found: '{}'", bin.display()));
    }
    let mut cmd = Command::new(bin);
    cmd.arg("--manifest")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_console_window(&mut cmd);

    let out = cmd
        .output()
        .map_err(|e| format!("failed to run '{}' --manifest: {e}", bin.display()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "sidecar --manifest exited with {}: {}",
            out.status,
            stderr.trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let trimmed = stdout.trim().trim_start_matches('\u{feff}');
    serde_json::from_str::<SidecarManifest>(trimmed)
        .map_err(|e| format!("invalid sidecar manifest JSON: {e}"))
}

fn hide_console_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

fn winops_bin_names() -> &'static [&'static str] {
    if cfg!(windows) {
        &["shellax-ext-winops.exe", "shellax-ext-win-ops.exe"]
    } else {
        &["shellax-ext-winops", "shellax-ext-win-ops"]
    }
}

/// Resolves the `shellax-ext-winops` executable:
/// 1. Installed/bundled sidecar via [`resolve_sidecar_binary`] (`"win-ops"` / `"winops"`)
/// 2. Bundled directories (`<dir>/win-ops/shellax-ext-winops[.exe]`, `<dir>/shellax-ext-winops[.exe]`)
/// 3. Dev workspace fallback (`extensions/win-ops/target/{release,debug}/shellax-ext-winops[.exe]`)
pub fn resolve_winops_binary() -> Option<PathBuf> {
    if let Some(p) = resolve_sidecar_binary("win-ops") {
        return Some(p);
    }
    if let Some(p) = resolve_sidecar_binary("winops") {
        return Some(p);
    }
    for dir in bundled_ext_dirs() {
        for name in winops_bin_names() {
            for cand in [dir.join("win-ops").join(name), dir.join(name)] {
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    let mut bases = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        bases.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().take(5) {
            bases.push(anc.to_path_buf());
        }
    }
    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        bases.push(PathBuf::from(manifest_dir));
    }
    for base in bases {
        for profile in ["release", "debug"] {
            for name in winops_bin_names() {
                let cand = base
                    .join("extensions")
                    .join("win-ops")
                    .join("target")
                    .join(profile)
                    .join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    None
}

type PendingMap = HashMap<u64, flume::Sender<Result<Value, String>>>;

/// Host-side client managing a spawned `shellax-ext-winops` sidecar process.
pub struct WinOpsClient {
    binary_path: PathBuf,
    child: Mutex<Option<Child>>,
    stdin: Mutex<Option<ChildStdin>>,
    next_id: AtomicU64,
    pending: Arc<Mutex<PendingMap>>,
    events_rx: flume::Receiver<SidecarEvent>,
    alive: Arc<AtomicBool>,
    reader_thread: Mutex<Option<JoinHandle<()>>>,
}

impl WinOpsClient {
    /// Spawns `shellax-ext-winops` resolved via installed/bundled/dev paths.
    pub fn spawn() -> Result<Self, String> {
        let bin = resolve_winops_binary().ok_or_else(|| {
            "win-ops sidecar binary ('shellax-ext-winops') not found; install the Windows Server Ops extension in Settings -> Extensions".to_string()
        })?;
        Self::spawn_from(&bin)
    }

    /// Spawns a sidecar process from an explicit executable path (also used in tests).
    pub fn spawn_from(bin: &Path) -> Result<Self, String> {
        if !bin.is_file() {
            return Err(format!("sidecar binary not found: '{}'", bin.display()));
        }
        let mut cmd = Command::new(bin);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        hide_console_window(&mut cmd);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn sidecar '{}': {e}", bin.display()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "failed to capture sidecar stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "failed to capture sidecar stdout".to_string())?;

        const EVENTS_CHANNEL_CAP: usize = 64;
        let pending: Arc<Mutex<PendingMap>> = Arc::new(Mutex::new(HashMap::new()));
        let (events_tx, events_rx) = flume::bounded(EVENTS_CHANNEL_CAP);
        let drop_rx = events_rx.clone();
        let alive = Arc::new(AtomicBool::new(true));

        let reader_pending = pending.clone();
        let reader_alive = alive.clone();
        let handle = std::thread::Builder::new()
            .name("shellax-winops-rpc-reader".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break, // EOF
                        Ok(_) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            match parse_wire_line(trimmed) {
                                Ok(WireMessage::Response(resp)) => {
                                    let tx = reader_pending
                                        .lock()
                                        .ok()
                                        .and_then(|mut map| map.remove(&resp.id));
                                    if let Some(tx) = tx {
                                        let res = if resp.ok {
                                            Ok(resp.result.unwrap_or(Value::Null))
                                        } else {
                                            Err(resp
                                                .error
                                                .unwrap_or_else(|| "sidecar RPC failed".into()))
                                        };
                                        let _ = tx.send(res);
                                    }
                                }
                                Ok(WireMessage::Event(ev)) => {
                                    // Never block the RPC reader thread on a background/unpolled
                                    // RDP tab: drop excess RdpFrame events under backpressure, and
                                    // evict one stale item if needed to deliver lifecycle events.
                                    match events_tx.try_send(ev) {
                                        Ok(()) => {}
                                        Err(flume::TrySendError::Full(SidecarEvent::RdpFrame {
                                            ..
                                        })) => {}
                                        Err(flume::TrySendError::Full(ctrl_ev)) => {
                                            let _ = drop_rx.try_recv();
                                            let _ = events_tx.try_send(ctrl_ev);
                                        }
                                        Err(flume::TrySendError::Disconnected(_)) => {}
                                    }
                                }
                                Err(_) => {
                                    // Ignore non-JSON diagnostic noise on stdout if any.
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                reader_alive.store(false, Ordering::Release);
                if let Ok(mut map) = reader_pending.lock() {
                    for (_, tx) in map.drain() {
                        let _ = tx.send(Err("sidecar process exited unexpectedly".into()));
                    }
                }
            })
            .map_err(|e| format!("failed to spawn sidecar reader thread: {e}"))?;

        Ok(Self {
            binary_path: bin.to_path_buf(),
            child: Mutex::new(Some(child)),
            stdin: Mutex::new(Some(stdin)),
            next_id: AtomicU64::new(1),
            pending,
            events_rx,
            alive,
            reader_thread: Mutex::new(Some(handle)),
        })
    }

    /// Returns a cloneable receiver for asynchronous sidecar push events (`rdp.*`).
    pub fn events(&self) -> flume::Receiver<SidecarEvent> {
        self.events_rx.clone()
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    pub fn binary_path(&self) -> &Path {
        &self.binary_path
    }

    /// Sends a raw JSON-RPC request and awaits the matching response up to `timeout`.
    pub fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        if !self.is_alive() {
            return Err("sidecar process is not running".into());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let line = encode_rpc_request(id, method, &params)?;
        let (tx, rx) = flume::bounded(1);

        {
            let mut map = self
                .pending
                .lock()
                .map_err(|_| "sidecar pending map poisoned".to_string())?;
            map.insert(id, tx);
        }

        let write_res = {
            let mut stdin_guard = self
                .stdin
                .lock()
                .map_err(|_| "sidecar stdin mutex poisoned".to_string())?;
            match stdin_guard.as_mut() {
                Some(stdin) => stdin
                    .write_all(line.as_bytes())
                    .and_then(|()| stdin.flush())
                    .map_err(|e| format!("failed to write to sidecar stdin: {e}")),
                None => Err("sidecar stdin is closed".into()),
            }
        };

        if let Err(e) = write_res {
            if let Ok(mut map) = self.pending.lock() {
                map.remove(&id);
            }
            return Err(e);
        }

        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(flume::RecvTimeoutError::Timeout) => {
                if let Ok(mut map) = self.pending.lock() {
                    map.remove(&id);
                }
                Err(format!(
                    "sidecar RPC '{method}' timed out after {}s",
                    timeout.as_secs()
                ))
            }
            Err(flume::RecvTimeoutError::Disconnected) => {
                if let Ok(mut map) = self.pending.lock() {
                    map.remove(&id);
                }
                Err("sidecar disconnected before replying".into())
            }
        }
    }

    pub fn ping(&self) -> Result<PingResult, String> {
        let val = self.call("ping", json!({}), Duration::from_secs(5))?;
        serde_json::from_value(val).map_err(|e| format!("invalid ping response: {e}"))
    }

    /// Gracefully shuts down the sidecar process, falling back to kill if it does not exit quickly.
    pub fn shutdown(&self) -> Result<(), String> {
        if self.is_alive() {
            let _ = self.call("shutdown", json!({}), Duration::from_secs(2));
        }
        self.stop_process();
        Ok(())
    }

    fn stop_process(&self) {
        // Close stdin first so the sidecar sees EOF even if `shutdown` RPC wasn't answered.
        if let Ok(mut stdin_guard) = self.stdin.lock() {
            stdin_guard.take();
        }
        if let Ok(mut child_guard) = self.child.lock() {
            if let Some(mut child) = child_guard.take() {
                let deadline = Instant::now() + Duration::from_millis(300);
                let mut exited = false;
                while Instant::now() < deadline {
                    match child.try_wait() {
                        Ok(Some(_)) => {
                            exited = true;
                            break;
                        }
                        Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                        Err(_) => break,
                    }
                }
                if !exited {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
        self.alive.store(false, Ordering::Release);
        if let Ok(mut handle_guard) = self.reader_thread.lock() {
            if let Some(h) = handle_guard.take() {
                let _ = h.join();
            }
        }
    }

    fn timeout_for(target: &WinRmTarget) -> Duration {
        Duration::from_secs(target.timeout_secs.unwrap_or(30).clamp(5, 300) + 5)
    }

    pub fn winrm_test(&self, target: &WinRmTarget) -> Result<WinRmTestResult, String> {
        let val = self.call(
            "winrm.test",
            Value::Object(target.to_json_map()),
            Self::timeout_for(target),
        )?;
        serde_json::from_value(val).map_err(|e| format!("invalid winrm.test result: {e}"))
    }

    pub fn winrm_exec(
        &self,
        target: &WinRmTarget,
        command: &str,
        shell: &str,
        timeout_secs: u64,
    ) -> Result<WinRmExecResult, String> {
        let mut params = target.to_json_map();
        params.insert("command".into(), Value::String(command.to_string()));
        params.insert(
            "shell".into(),
            Value::String(if shell.trim().is_empty() {
                "powershell".into()
            } else {
                shell.trim().to_string()
            }),
        );
        let t_secs = timeout_secs.clamp(5, 600);
        params.insert("timeout_secs".into(), json!(t_secs));
        let val = self.call(
            "winrm.exec",
            Value::Object(params),
            Duration::from_secs(t_secs + 10),
        )?;
        serde_json::from_value(val).map_err(|e| format!("invalid winrm.exec result: {e}"))
    }

    pub fn winrm_stats(&self, target: &WinRmTarget) -> Result<WinMonitorSample, String> {
        let val = self.call(
            "winrm.stats",
            Value::Object(target.to_json_map()),
            Self::timeout_for(target),
        )?;
        let raw = value_to_json_payload(&val);
        hosttools::parse_win_monitor(&raw)
            .ok_or_else(|| "failed to parse winrm.stats payload".to_string())
    }

    pub fn winrm_processes(&self, target: &WinRmTarget) -> Result<Vec<Proc>, String> {
        let val = self.call(
            "winrm.processes",
            Value::Object(target.to_json_map()),
            Self::timeout_for(target),
        )?;
        let raw = value_to_json_payload(&val);
        hosttools::parse_win_ps(&raw)
            .ok_or_else(|| "failed to parse winrm.processes payload".to_string())
    }

    pub fn winrm_services(&self, target: &WinRmTarget) -> Result<Vec<Service>, String> {
        let val = self.call(
            "winrm.services",
            Value::Object(target.to_json_map()),
            Self::timeout_for(target),
        )?;
        let raw = value_to_json_payload(&val);
        hosttools::parse_win_services(&raw)
            .ok_or_else(|| "failed to parse winrm.services payload".to_string())
    }

    pub fn winrm_events(
        &self,
        target: &WinRmTarget,
        log_name: &str,
        level: Option<&str>,
        max_events: u32,
    ) -> Result<Vec<WinEventRow>, String> {
        let mut params = target.to_json_map();
        if !log_name.trim().is_empty() {
            params.insert("log_name".into(), Value::String(log_name.trim().to_string()));
        }
        if let Some(lvl) = level.map(str::trim).filter(|s| !s.is_empty()) {
            params.insert("level".into(), Value::String(lvl.to_string()));
        }
        params.insert("max_events".into(), json!(max_events.clamp(1, 500)));
        let val = self.call(
            "winrm.events",
            Value::Object(params),
            Self::timeout_for(target),
        )?;
        let raw = value_to_json_payload(&val);
        hosttools::parse_win_events(&raw)
            .ok_or_else(|| "failed to parse winrm.events payload".to_string())
    }

    pub fn winrm_tasks(&self, target: &WinRmTarget) -> Result<Vec<WinTaskRow>, String> {
        let val = self.call(
            "winrm.tasks",
            Value::Object(target.to_json_map()),
            Self::timeout_for(target),
        )?;
        let raw = value_to_json_payload(&val);
        hosttools::parse_win_tasks(&raw)
            .ok_or_else(|| "failed to parse winrm.tasks payload".to_string())
    }

    pub fn winrm_iis(&self, target: &WinRmTarget) -> Result<WinIisSnapshot, String> {
        let val = self.call(
            "winrm.iis",
            Value::Object(target.to_json_map()),
            Self::timeout_for(target),
        )?;
        let raw = value_to_json_payload(&val);
        hosttools::parse_win_iis(&raw)
            .ok_or_else(|| "failed to parse winrm.iis payload".to_string())
    }

    pub fn rdp_connect(&self, params: &RdpConnectParams) -> Result<RdpConnectResult, String> {
        let body = serde_json::to_value(params)
            .map_err(|e| format!("failed to serialize rdp.connect params: {e}"))?;
        let val = self.call("rdp.connect", body, DEFAULT_RPC_TIMEOUT)?;
        if let Some(sid) = val.as_str() {
            return Ok(RdpConnectResult {
                session_id: sid.to_string(),
                width: params.width,
                height: params.height,
            });
        }
        serde_json::from_value(val).map_err(|e| format!("invalid rdp.connect result: {e}"))
    }

    pub fn rdp_input(&self, session_id: &str, input: &RdpInput) -> Result<(), String> {
        let _ = self.call(
            "rdp.input",
            input.to_params(session_id),
            Duration::from_secs(5),
        )?;
        Ok(())
    }

    pub fn rdp_resize(
        &self,
        session_id: &str,
        width: u16,
        height: u16,
    ) -> Result<RdpResizeResult, String> {
        let val = self.call(
            "rdp.resize",
            json!({
                "session_id": session_id,
                "width": width,
                "height": height,
            }),
            Duration::from_secs(5),
        )?;
        serde_json::from_value(val).map_err(|e| format!("invalid rdp.resize result: {e}"))
    }

    pub fn rdp_disconnect(&self, session_id: &str) -> Result<bool, String> {
        let val = self.call(
            "rdp.disconnect",
            json!({ "session_id": session_id }),
            Duration::from_secs(5),
        )?;
        Ok(val
            .get("disconnected")
            .and_then(|v| v.as_bool())
            .unwrap_or(true))
    }
}

impl Drop for WinOpsClient {
    fn drop(&mut self) {
        self.stop_process();
    }
}

fn value_to_json_payload(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
