use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use bytes::Bytes;
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use serde::{Deserialize, Serialize};
use shellax_p2p_proto::rpc::{AgentStateWire, RunningAgentInfo};
use shellax_p2p_proto::signaling::AgentSummary;
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;

use crate::shell_env::{
    capture_login_env, default_home_dir, default_shell, detect_installed_agent_clis,
};

/// 2 MiB circular output buffer per hosted PTY session.
pub const RING_CAPACITY: usize = 2 * 1024 * 1024;
/// Coalesce fast bursts of PTY bytes for up to 4 ms before broadcasting.
const COALESCE_WINDOW: Duration = Duration::from_millis(4);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRunState {
    #[default]
    Idle,
    Working,
    WaitingApproval,
    Done,
    Exited,
}

impl From<AgentRunState> for AgentStateWire {
    fn from(s: AgentRunState) -> Self {
        match s {
            AgentRunState::Idle => Self::Idle,
            AgentRunState::Working => Self::Working,
            AgentRunState::WaitingApproval => Self::Blocked,
            AgentRunState::Done => Self::Done,
            AgentRunState::Exited => Self::Done,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionMeta {
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub shell: String,
    pub agent_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orig_session_id: Option<String>,
    pub agent_state: AgentRunState,
    pub created_at_unix: i64,
    pub alive: bool,
    pub exit_code: Option<i32>,
    pub next_offset: u64,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Clone, Debug)]
pub struct OutputChunk {
    pub offset: u64,
    pub bytes: Bytes,
}

#[derive(Clone, Debug, Default)]
pub struct CreateSessionOpts {
    pub session_id: Option<String>,
    pub orig_session_id: Option<String>,
    pub title: Option<String>,
    pub cwd: Option<PathBuf>,
    pub program: Option<String>,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub agent_kind: Option<String>,
    pub cols: u16,
    pub rows: u16,
    /// Register session metadata without spawning the child PTY until `ensure_started`
    /// is called by the first attaching SSH/DirectPty client.
    pub defer_start: bool,
}

#[derive(Debug)]
struct RingBuffer {
    buf: VecDeque<u8>,
    capacity: usize,
    next_offset: u64,
}

impl RingBuffer {
    fn new(capacity: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(capacity.min(64 * 1024)),
            capacity,
            next_offset: 0,
        }
    }

    fn start_offset(&self) -> u64 {
        self.next_offset.saturating_sub(self.buf.len() as u64)
    }

    fn push(&mut self, data: &[u8]) -> u64 {
        let chunk_start = self.next_offset;
        if data.len() >= self.capacity {
            self.buf.clear();
            let tail = &data[data.len() - self.capacity..];
            self.buf.extend(tail.iter().copied());
        } else {
            let overflow = (self.buf.len() + data.len()).saturating_sub(self.capacity);
            if overflow > 0 {
                self.buf.drain(..overflow);
            }
            self.buf.extend(data.iter().copied());
        }
        self.next_offset = self.next_offset.saturating_add(data.len() as u64);
        chunk_start
    }

    /// Returns `(bytes_from_offset, current_next_offset)`.
    fn snapshot_since(&self, since_offset: Option<u64>) -> (Vec<u8>, u64) {
        let start = self.start_offset();
        let req = since_offset.unwrap_or(0);
        if req >= self.next_offset {
            return (Vec::new(), self.next_offset);
        }
        let skip = if req > start {
            (req - start) as usize
        } else {
            0
        };
        let bytes: Vec<u8> = self.buf.iter().skip(skip).copied().collect();
        (bytes, self.next_offset)
    }
}

enum PtyInput {
    Write(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    NudgeResize { cols: u16, rows: u16 },
    Kill,
}

struct PendingSpawn {
    program: String,
    args: Vec<String>,
    cwd_path: PathBuf,
    env: HashMap<String, String>,
}

pub struct ManagedSession {
    pub session_id: String,
    orig_session_id: Option<String>,
    title: RwLock<String>,
    cwd: RwLock<String>,
    shell: String,
    agent_kind: RwLock<Option<String>>,
    agent_state: RwLock<AgentRunState>,
    created_at_unix: i64,
    alive: AtomicBool,
    started: AtomicBool,
    exit_code: Mutex<Option<i32>>,
    dims: Mutex<(u16, u16)>,
    ring: Mutex<RingBuffer>,
    out_tx: broadcast::Sender<OutputChunk>,
    in_tx: Mutex<Option<mpsc::UnboundedSender<PtyInput>>>,
    pending_spawn: Mutex<Option<PendingSpawn>>,
}

impl ManagedSession {
    /// Creates a `ManagedSession` with its metadata and launch configuration prepared,
    /// without spawning the child PTY until `ensure_started` is called.
    pub fn new_deferred(opts: CreateSessionOpts) -> Arc<Self> {
        let session_id = opts
            .session_id
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let cols = if opts.cols == 0 { 120 } else { opts.cols };
        let rows = if opts.rows == 0 { 36 } else { opts.rows };

        let default_sh = default_shell();
        let program = opts.program.unwrap_or(default_sh.program);
        let args = if opts.args.is_empty() && program == default_sh.label {
            default_sh.args
        } else {
            opts.args
        };
        let cwd_path = opts.cwd.unwrap_or_else(default_home_dir);
        let cwd_str = cwd_path.display().to_string();
        let shell_name = std::path::Path::new(&program)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("shell")
            .to_string();
        let title = opts.title.unwrap_or_else(|| {
            opts.agent_kind
                .clone()
                .unwrap_or_else(|| shell_name.clone())
        });

        let mut env = capture_login_env();
        let invalid_term = env
            .get("TERM")
            .is_none_or(|t| t.trim().is_empty() || t.eq_ignore_ascii_case("dumb"));
        if invalid_term {
            env.insert("TERM".into(), "xterm-256color".into());
        }
        env.entry("COLORTERM".into())
            .or_insert_with(|| "truecolor".into());
        env.insert("SHELLAX_SESSION".into(), session_id.clone());
        #[cfg(windows)]
        env.entry("PYTHONUTF8".into()).or_insert_with(|| "1".into());
        for (k, v) in opts.env {
            if k == "TERM" && (v.trim().is_empty() || v.eq_ignore_ascii_case("dumb")) {
                continue;
            }
            env.insert(k, v);
        }
        if opts.agent_kind.is_some() {
            let merged = opencode_cli_config_disable_tabs(
                env.get("OPENCODE_CLI_CONFIG_CONTENT").map(String::as_str),
            );
            env.insert("OPENCODE_CLI_CONFIG_CONTENT".into(), merged);
        }

        let (out_tx, _) = broadcast::channel(512);
        let initial_state = if opts.agent_kind.is_some() {
            AgentRunState::Working
        } else {
            AgentRunState::Idle
        };

        Arc::new(Self {
            session_id,
            orig_session_id: opts.orig_session_id,
            title: RwLock::new(title),
            cwd: RwLock::new(cwd_str),
            shell: shell_name,
            agent_kind: RwLock::new(opts.agent_kind),
            agent_state: RwLock::new(initial_state),
            created_at_unix: now_unix(),
            alive: AtomicBool::new(true),
            started: AtomicBool::new(false),
            exit_code: Mutex::new(None),
            dims: Mutex::new((cols, rows)),
            ring: Mutex::new(RingBuffer::new(RING_CAPACITY)),
            out_tx,
            in_tx: Mutex::new(None),
            pending_spawn: Mutex::new(Some(PendingSpawn {
                program,
                args,
                cwd_path,
                env,
            })),
        })
    }

    /// Spawns the child PTY at `(cols, rows)` if this session was created with `defer_start`.
    /// Returns `Ok(true)` if spawned on this call, `Ok(false)` if already started.
    pub fn ensure_started(self: &Arc<Self>, cols: u16, rows: u16) -> Result<bool> {
        let Some(pending) = self.pending_spawn.lock().unwrap().take() else {
            return Ok(false);
        };
        let (cols, rows) = if cols > 0 && rows > 0 {
            *self.dims.lock().unwrap() = (cols, rows);
            (cols, rows)
        } else {
            *self.dims.lock().unwrap()
        };

        let spawn_res = (|| -> Result<()> {
            let pty_system = native_pty_system();
            #[cfg(windows)]
            let _cp_guard = Utf8ConsoleGuard::enter();
            let pair = pty_system.openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })?;

            let mut cmd = CommandBuilder::new(&pending.program);
            for a in &pending.args {
                cmd.arg(a);
            }
            if pending.cwd_path.is_dir() {
                cmd.cwd(&pending.cwd_path);
            }
            for (k, v) in &pending.env {
                cmd.env(k, v);
            }

            let mut child = pair.slave.spawn_command(cmd)?;
            drop(pair.slave);

            let reader = pair.master.try_clone_reader()?;
            let writer = pair.master.take_writer()?;
            let master: Arc<Mutex<Box<dyn MasterPty + Send>>> = Arc::new(Mutex::new(pair.master));

            let (in_tx, mut in_rx) = mpsc::unbounded_channel();
            *self.in_tx.lock().unwrap() = Some(in_tx);

            // Reader thread: reads raw PTY bytes, coalesces 4ms bursts, pushes to ring & broadcasts.
            // Never exits just because all clients detached!
            let sess_reader = self.clone();
            let sess_wait = self.clone();
            std::thread::Builder::new()
                .name(format!(
                    "host-pty-read-{}",
                    &self.session_id[..8.min(self.session_id.len())]
                ))
                .spawn(move || {
                    pty_read_loop(reader, sess_reader);
                    if let Ok(status) = child.wait() {
                        *sess_wait.exit_code.lock().unwrap() = Some(status.exit_code() as i32);
                    }
                    sess_wait.alive.store(false, Ordering::Release);
                    *sess_wait.agent_state.write().unwrap() = AgentRunState::Exited;
                })?;

            // Writer thread: drives PTY stdin, resize, and explicit kill.
            let master_wr = master.clone();
            std::thread::Builder::new()
                .name(format!(
                    "host-pty-write-{}",
                    &self.session_id[..8.min(self.session_id.len())]
                ))
                .spawn(move || {
                    let mut writer = writer;
                    while let Some(msg) = in_rx.blocking_recv() {
                        match msg {
                            PtyInput::Write(b) => {
                                #[cfg(windows)]
                                let b = conpty_input(b);
                                if writer.write_all(&b).is_err() {
                                    break;
                                }
                                let _ = writer.flush();
                            }
                            PtyInput::Resize { cols, rows } => {
                                let _ = master_wr.lock().unwrap().resize(PtySize {
                                    rows,
                                    cols,
                                    pixel_width: 0,
                                    pixel_height: 0,
                                });
                            }
                            PtyInput::NudgeResize { cols, rows } => {
                                if cols > 2 {
                                    let _ = master_wr.lock().unwrap().resize(PtySize {
                                        rows,
                                        cols: cols - 1,
                                        pixel_width: 0,
                                        pixel_height: 0,
                                    });
                                    std::thread::sleep(Duration::from_millis(15));
                                }
                                let _ = master_wr.lock().unwrap().resize(PtySize {
                                    rows,
                                    cols,
                                    pixel_width: 0,
                                    pixel_height: 0,
                                });
                            }
                            PtyInput::Kill => {
                                drop(writer);
                                break;
                            }
                        }
                    }
                })?;

            self.started.store(true, Ordering::Release);
            Ok(())
        })();

        if let Err(e) = spawn_res {
            self.alive.store(false, Ordering::Release);
            *self.agent_state.write().unwrap() = AgentRunState::Exited;
            return Err(e);
        }
        Ok(true)
    }

    pub fn spawn(opts: CreateSessionOpts) -> Result<Arc<Self>> {
        let cols = if opts.cols == 0 { 120 } else { opts.cols };
        let rows = if opts.rows == 0 { 36 } else { opts.rows };
        let sess = Self::new_deferred(opts);
        sess.ensure_started(cols, rows)?;
        Ok(sess)
    }

    pub fn meta(&self) -> SessionMeta {
        let (cols, rows) = *self.dims.lock().unwrap();
        let next_offset = self.ring.lock().unwrap().next_offset;
        SessionMeta {
            session_id: self.session_id.clone(),
            title: self.title.read().unwrap().clone(),
            cwd: self.cwd.read().unwrap().clone(),
            shell: self.shell.clone(),
            agent_kind: self.agent_kind.read().unwrap().clone(),
            orig_session_id: self.orig_session_id.clone(),
            agent_state: *self.agent_state.read().unwrap(),
            created_at_unix: self.created_at_unix,
            alive: self.alive.load(Ordering::Acquire),
            exit_code: *self.exit_code.lock().unwrap(),
            next_offset,
            cols,
            rows,
        }
    }

    pub fn dims(&self) -> (u16, u16) {
        *self.dims.lock().unwrap()
    }

    pub fn is_started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Subscribes BEFORE taking snapshot so no bytes are missed across network reconnects.
    pub fn attach(&self, since_offset: Option<u64>) -> (Vec<u8>, u64, broadcast::Receiver<OutputChunk>) {
        let rx = self.out_tx.subscribe();
        let (snapshot, next_offset) = self.ring.lock().unwrap().snapshot_since(since_offset);
        (snapshot, next_offset, rx)
    }

    pub fn write_input(&self, data: &[u8]) {
        if let Some(tx) = self.in_tx.lock().unwrap().as_ref() {
            let _ = tx.send(PtyInput::Write(data.to_vec()));
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        if cols > 0 && rows > 0 {
            *self.dims.lock().unwrap() = (cols, rows);
            if let Some(tx) = self.in_tx.lock().unwrap().as_ref() {
                let _ = tx.send(PtyInput::Resize { cols, rows });
            }
        }
    }

    /// Briefly nudges PTY width by 1 column and restores `(cols, rows)` to force a SIGWINCH redraw
    /// when re-attaching at the same dimensions.
    pub fn nudge_redraw(&self, cols: u16, rows: u16) {
        if cols > 0 && rows > 0 {
            *self.dims.lock().unwrap() = (cols, rows);
            if let Some(tx) = self.in_tx.lock().unwrap().as_ref() {
                let _ = tx.send(PtyInput::NudgeResize { cols, rows });
            }
        }
    }

    pub fn kill(&self) {
        self.pending_spawn.lock().unwrap().take();
        if let Some(tx) = self.in_tx.lock().unwrap().as_ref() {
            let _ = tx.send(PtyInput::Kill);
        } else if !self.is_started() {
            self.alive.store(false, Ordering::Release);
            *self.agent_state.write().unwrap() = AgentRunState::Exited;
        }
    }

    pub fn set_agent_meta(&self, agent_kind: Option<String>, state: AgentRunState) {
        *self.agent_kind.write().unwrap() = agent_kind;
        *self.agent_state.write().unwrap() = state;
    }

    pub fn set_title(&self, title: String) {
        *self.title.write().unwrap() = title;
    }
}

fn pty_read_loop(mut reader: Box<dyn Read + Send>, sess: Arc<ManagedSession>) {
    let mut buf = vec![0u8; 32 * 1024];
    let mut pending = Vec::new();
    let mut last_flush = std::time::Instant::now();
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => {
                if !pending.is_empty() {
                    commit_chunk(&sess, &mut pending);
                }
                break;
            }
            Ok(n) => {
                pending.extend_from_slice(&buf[..n]);
                if pending.len() >= 16 * 1024 || last_flush.elapsed() >= COALESCE_WINDOW {
                    commit_chunk(&sess, &mut pending);
                    last_flush = std::time::Instant::now();
                } else if n < buf.len() {
                    // Drain immediately after a partial read so interactive keystroke echoes stay snappy.
                    commit_chunk(&sess, &mut pending);
                    last_flush = std::time::Instant::now();
                }
            }
        }
    }
}

fn commit_chunk(sess: &ManagedSession, pending: &mut Vec<u8>) {
    if pending.is_empty() {
        return;
    }
    let bytes = Bytes::from(std::mem::take(pending));
    let offset = sess.ring.lock().unwrap().push(&bytes);
    let _ = sess.out_tx.send(OutputChunk { offset, bytes });
}

#[cfg(any(windows, test))]
fn conpty_input(bytes: Vec<u8>) -> Vec<u8> {
    match bytes.as_slice() {
        [0x03] => b"\x1b[67;46;3;1;8;1_\x1b[67;46;3;0;8;1_".to_vec(),
        [0x1b] => b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_".to_vec(),
        _ => bytes,
    }
}

#[cfg(windows)]
struct Utf8ConsoleGuard {
    _marker: (),
}

#[cfg(windows)]
impl Utf8ConsoleGuard {
    fn enter() -> Self {
        Self { _marker: () }
    }
}

/// Manages persistent PTY & AI Agent sessions on the remote host across client disconnects.
pub struct SessionManager {
    sessions: RwLock<HashMap<String, Arc<ManagedSession>>>,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
        }
    }
}

impl SessionManager {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            sessions: RwLock::new(HashMap::new()),
        })
    }

    pub fn create_session(&self, opts: CreateSessionOpts) -> Result<Arc<ManagedSession>> {
        let sess = if opts.defer_start {
            ManagedSession::new_deferred(opts)
        } else {
            ManagedSession::spawn(opts)?
        };
        self.sessions
            .write()
            .unwrap()
            .insert(sess.session_id.clone(), sess.clone());
        Ok(sess)
    }

    pub fn get_or_create(
        &self,
        session_id: Option<&str>,
        mut opts: CreateSessionOpts,
    ) -> Result<Arc<ManagedSession>> {
        if let Some(id) = session_id.filter(|s| !s.is_empty()) {
            if let Some(existing) = self.get(id) {
                if existing.is_alive() {
                    return Ok(existing);
                }
            }
            opts.session_id = Some(id.to_string());
        }
        self.create_session(opts)
    }

    pub fn get(&self, session_id: &str) -> Option<Arc<ManagedSession>> {
        self.sessions.read().unwrap().get(session_id).cloned()
    }

    pub fn list(&self) -> Vec<SessionMeta> {
        let mut out: Vec<_> = self
            .sessions
            .read()
            .unwrap()
            .values()
            .map(|s| s.meta())
            .collect();
        out.sort_by_key(|m| std::cmp::Reverse(m.created_at_unix));
        out
    }

    pub fn list_running_agents(&self) -> Vec<RunningAgentInfo> {
        self.list()
            .into_iter()
            .filter(|m| m.alive && m.agent_kind.is_some())
            .map(|m| RunningAgentInfo {
                sid: m.session_id,
                agent_id: m.agent_kind.unwrap_or_default(),
                title: m.title,
                cwd: m.cwd,
                state: m.agent_state.into(),
                cols: m.cols,
                rows: m.rows,
                next_offset: m.next_offset,
                task_name: None,
            })
            .collect()
    }

    pub fn kill(&self, session_id: &str) -> Result<()> {
        let sess = self
            .sessions
            .write()
            .unwrap()
            .remove(session_id)
            .ok_or_else(|| anyhow!("session not found: {session_id}"))?;
        sess.kill();
        Ok(())
    }

    pub fn set_agent_meta(
        &self,
        session_id: &str,
        agent_kind: Option<String>,
        state: AgentRunState,
    ) -> bool {
        if let Some(s) = self.get(session_id) {
            s.set_agent_meta(agent_kind, state);
            true
        } else {
            false
        }
    }

    /// Produces a privacy-safe Agent summary suitable for forwarding via signaling server.
    pub fn agent_summary(&self) -> AgentSummary {
        let mut running = 0u16;
        let mut waiting = 0u16;
        for m in self.list() {
            if !m.alive || m.agent_kind.is_none() {
                continue;
            }
            running = running.saturating_add(1);
            if m.agent_state == AgentRunState::WaitingApproval {
                waiting = waiting.saturating_add(1);
            }
        }
        let env = capture_login_env();
        let clis = detect_installed_agent_clis(&env);
        let mut summary = AgentSummary {
            running,
            waiting,
            clis,
        };
        summary.sanitize();
        summary
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn opencode_cli_config_disable_tabs(existing: Option<&str>) -> String {
    let mut root = existing
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let tabs_val = root
        .entry("tabs".to_string())
        .or_insert_with(|| serde_json::json!({}));
    if !tabs_val.is_object() {
        *tabs_val = serde_json::json!({});
    }
    if let Some(tabs_obj) = tabs_val.as_object_mut() {
        if !tabs_obj.contains_key("mode") && !tabs_obj.contains_key("enabled") {
            tabs_obj.insert("mode".to_string(), serde_json::Value::String("off".into()));
        }
    }
    serde_json::Value::Object(root).to_string()
}

/// Strips terminal query escape sequences (DA1/DA2, XTVERSION, DSR/CPR, DECRQM,
/// Kitty keyboard query, XTWINOPS size queries, and OSC color queries) from a replayed
/// ring-buffer snapshot so a newly attached terminal emulator does not emit stale
/// `PtyWrite` replies back into a live TUI's stdin.
pub fn strip_terminal_queries(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i] == 0x1b && i + 1 < data.len() {
            match data[i + 1] {
                b'[' => {
                    let mut j = i + 2;
                    while j < data.len() && (0x20..=0x3f).contains(&data[j]) {
                        j += 1;
                    }
                    if j < data.len() && (0x40..=0x7e).contains(&data[j]) {
                        let params = &data[i + 2..j];
                        let final_byte = data[j];
                        if is_csi_query(params, final_byte) {
                            i = j + 1;
                            continue;
                        }
                    }
                }
                b']' => {
                    let mut j = i + 2;
                    let mut term = None;
                    while j < data.len() {
                        if data[j] == 0x07 {
                            term = Some((j, j + 1));
                            break;
                        }
                        if data[j] == 0x1b {
                            if data.get(j + 1) == Some(&b'\\') {
                                term = Some((j, j + 2));
                            }
                            break;
                        }
                        j += 1;
                    }
                    if let Some((body_end, seq_end)) = term {
                        if is_osc_query(&data[i + 2..body_end]) {
                            i = seq_end;
                            continue;
                        }
                    }
                }
                _ => {}
            }
        }
        out.push(data[i]);
        i += 1;
    }
    out
}

fn is_csi_query(params: &[u8], final_byte: u8) -> bool {
    match final_byte {
        b'c' => matches!(params, b"" | b"0" | b">" | b">0"),
        b'q' => matches!(params, b">" | b">0"),
        b'n' => matches!(params, b"5" | b"6" | b"?6"),
        b'u' => params == b"?",
        b't' => matches!(params, b"14" | b"16" | b"18"),
        b'p' => {
            if let Some(rest) = params.strip_suffix(b"$") {
                let digits = rest.strip_prefix(b"?").unwrap_or(rest);
                !digits.is_empty() && digits.iter().all(|b| b.is_ascii_digit())
            } else {
                false
            }
        }
        _ => false,
    }
}

fn is_osc_query(body: &[u8]) -> bool {
    matches!(body, b"10;?" | b"11;?" | b"12;?" | b"7501;?")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_terminal_queries_removes_probes_and_preserves_tui_output() {
        let input = concat!(
            "\x1b[?2026$p\x1b[?2027$p\x1b[12$p",
            "\x1b]7501;?\x07\x1b]11;?\x07\x1b]10;?\x1b\\\x1b]12;?\x07",
            "\x1b[>c\x1b[c\x1b[0c\x1b[>0c\x1b[>q\x1b[5n\x1b[6n\x1b[?6n\x1b[?u",
            "\x1b[14t\x1b[16t\x1b[18t",
            "\x1b]0;Agent Title\x07\x1b[?1049h\x1b[38;2;66;133;244mHello\x1b[m\r\n"
        )
        .as_bytes();
        let cleaned = strip_terminal_queries(input);
        assert_eq!(
            cleaned,
            b"\x1b]0;Agent Title\x07\x1b[?1049h\x1b[38;2;66;133;244mHello\x1b[m\r\n"
        );
    }

    #[test]
    fn deferred_session_spawns_once_at_attaching_dimensions() {
        let mgr = SessionManager::new();
        let dir = tempfile::tempdir().unwrap();
        let program = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
        let args = if cfg!(windows) {
            vec!["/C".into(), "echo DEFERRED_OK".into()]
        } else {
            vec!["-c".into(), "stty size; echo DEFERRED_OK".into()]
        };
        let ms = mgr
            .create_session(CreateSessionOpts {
                orig_session_id: Some("orig-123".into()),
                cwd: Some(dir.path().to_path_buf()),
                program: Some(program.into()),
                args,
                agent_kind: Some("claude".into()),
                cols: 80,
                rows: 24,
                defer_start: true,
                ..Default::default()
            })
            .unwrap();
        assert!(!ms.is_started());
        assert!(ms.is_alive());
        assert_eq!(ms.meta().orig_session_id.as_deref(), Some("orig-123"));

        let (snap, _off, mut rx) = ms.attach(None);
        assert!(snap.is_empty());
        assert!(ms.ensure_started(137, 42).unwrap());
        assert!(!ms.ensure_started(90, 20).unwrap());
        assert!(ms.is_started());
        assert_eq!(ms.dims(), (137, 42));

        let rt = tokio::runtime::Runtime::new().unwrap();
        let collected = rt.block_on(async {
            let mut buf = Vec::new();
            let dl = tokio::time::Instant::now() + Duration::from_secs(4);
            while tokio::time::Instant::now() < dl {
                if let Ok(Ok(c)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                    buf.extend_from_slice(&c.bytes);
                    if String::from_utf8_lossy(&buf).contains("DEFERRED_OK") {
                        break;
                    }
                }
            }
            buf
        });
        let text = String::from_utf8_lossy(&collected);
        assert!(text.contains("DEFERRED_OK"), "got: {text}");
        #[cfg(not(windows))]
        assert!(text.contains("42 137"), "expected 42x137 stty size, got: {text}");

        let _ = mgr.kill(&ms.session_id);
    }

    #[test]
    fn agent_session_injects_opencode_tabs_off_env_only_for_agents() {
        let ag = ManagedSession::new_deferred(CreateSessionOpts {
            agent_kind: Some("opencode".into()),
            defer_start: true,
            ..Default::default()
        });
        let ag_env = ag
            .pending_spawn
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .env
            .get("OPENCODE_CLI_CONFIG_CONTENT")
            .cloned()
            .expect("agent session should inject OPENCODE_CLI_CONFIG_CONTENT");
        let parsed: serde_json::Value = serde_json::from_str(&ag_env).unwrap();
        assert_eq!(parsed["tabs"]["mode"], "off");

        let sh = ManagedSession::new_deferred(CreateSessionOpts {
            agent_kind: None,
            defer_start: true,
            ..Default::default()
        });
        let sh_env = sh
            .pending_spawn
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .env
            .get("OPENCODE_CLI_CONFIG_CONTENT")
            .cloned();
        assert_eq!(
            sh_env,
            std::env::var("OPENCODE_CLI_CONFIG_CONTENT").ok(),
            "plain shell session should not override OPENCODE_CLI_CONFIG_CONTENT"
        );
    }

    #[test]
    fn conpty_encodes_ctrl_c_and_escape_as_win32_key_records() {
        assert_eq!(
            conpty_input(vec![0x03]),
            b"\x1b[67;46;3;1;8;1_\x1b[67;46;3;0;8;1_"
        );
        assert_eq!(
            conpty_input(vec![0x1b]),
            b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_"
        );
        assert_eq!(conpty_input(b"\x1b[A".to_vec()), b"\x1b[A");
        assert_eq!(conpty_input(b"ls\r".to_vec()), b"ls\r");
    }
}
