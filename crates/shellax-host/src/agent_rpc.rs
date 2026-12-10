use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::{anyhow, bail, ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use shellax_p2p_proto::rpc::{
    decode_rpc_len, encode_rpc_frame, ApprovalDecisionWire, ApprovalPush, RpcEnvelope, RpcRequest,
    RpcResponse, RunningAgentInfo,
};
use shellax_p2p_proto::signaling::HostCapabilities;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{oneshot, Mutex};

use crate::session_mgr::{CreateSessionOpts, SessionManager, SessionMeta};
use crate::shell_env::{
    available_shells, capture_login_env, default_home_dir, default_shell,
    detect_installed_agent_clis,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteCapabilitiesReply {
    pub os: String,
    pub arch: String,
    pub alias: String,
    pub shells: Vec<String>,
    pub installed_agents: Vec<String>,
    pub has_docker: bool,
    pub has_brew: bool,
    pub host_caps: HostCapabilities,
    pub default_shell: Option<String>,
    pub home_dir: Option<String>,
    pub hostname: Option<String>,
    pub allowed_dirs: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteHostSummary {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub group: Option<String>,
    pub os: Option<String>,
    pub tags: Vec<String>,
    pub icon: Option<String>,
    pub icon_color: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteGroupSummary {
    pub path: String,
    pub icon: Option<String>,
    pub icon_color: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemotePlaceSummary {
    pub name: String,
    pub path: String,
    pub host: String,
    pub group: String,
    pub icon: Option<String>,
    pub icon_color: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteDbSummary {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub file_path: String,
    pub ssh_via: String,
    pub group: Option<String>,
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteRedisSummary {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub db: u32,
    pub mode: String,
    pub ssh_via: String,
    pub group: Option<String>,
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteDockerSummary {
    pub id: String,
    pub name: String,
    pub socket: String,
    pub ssh_host: String,
    pub group: Option<String>,
    pub tags: Vec<String>,
}

/// Sanitized workspace metadata snapshot returned from the controlled machine.
/// Never carries passwords, private keys, or credential tokens.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteWorkspaceSnapshot {
    pub hosts: Vec<RemoteHostSummary>,
    pub groups: Vec<RemoteGroupSummary>,
    pub places: Vec<RemotePlaceSummary>,
    pub db: Vec<RemoteDbSummary>,
    pub redis: Vec<RemoteRedisSummary>,
    pub docker: Vec<RemoteDockerSummary>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LaunchAgentParams {
    pub agent_id: Option<String>,
    pub program: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub defer_start: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResumeAgentParams {
    pub agent_id: String,
    pub session_id: String,
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub defer_start: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteHistoryEntry {
    pub agent_id: String,
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub model: Option<String>,
    pub updated_at_unix: i64,
    pub project: String,
    pub branch: Option<String>,
    pub messages: u32,
    pub started_at_unix: i64,
    pub first_prompt: Option<String>,
    pub last_prompt: Option<String>,
    pub ctx_used: Option<u64>,
    pub ctx_window: Option<u64>,
    pub ctx_reset: bool,
    pub last_speed_tps_x10: Option<u32>,
    pub last_output_tokens: Option<u64>,
    pub last_turn_ms: Option<u64>,
    pub parent_id: Option<String>,
}

/// Pluggable workbench provider supplied by the host desktop app (`ShellaxWorkbenchProvider`)
/// or standalone `DefaultWorkbenchProvider` for `shellax-daemon` / headless tests.
pub trait HostWorkbenchProvider: Send + Sync {
    fn scan_history(&self) -> Result<Vec<RemoteHistoryEntry>>;
    fn build_resume_argv(&self, agent_id: &str, session_id: &str) -> Result<Vec<String>>;
    fn git_log_snapshot(&self, cwd: &str, limit: usize) -> Result<Value>;
    fn create_task_worktree(&self, repo_dir: &str, task_name: &str) -> Result<Value>;
    fn finish_task_worktree(&self, worktree_dir: &str, remove_branch: bool) -> Result<Value>;
    fn context_quota(&self, agent_id: &str) -> Result<Value>;
    fn context_breakdown(&self, _agent_id: &str, _session_id: &str) -> Result<Value> {
        Ok(Value::Null)
    }
    fn pending_approvals(&self) -> Vec<ApprovalPush>;
    fn resolve_approval(&self, approval_id: u64, decision: ApprovalDecisionWire) -> Result<()>;
    fn allowed_dirs(&self) -> Vec<String> {
        Vec::new()
    }
    fn workspace_snapshot(&self) -> Result<RemoteWorkspaceSnapshot> {
        Ok(RemoteWorkspaceSnapshot::default())
    }
}

/// Validates that a remote session identifier has zero shell metacharacters.
pub fn validate_safe_session_id(session_id: &str) -> Result<()> {
    ensure!(
        !session_id.is_empty() && session_id.len() <= 128,
        "invalid session_id length"
    );
    ensure!(
        session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')),
        "session_id contains disallowed characters"
    );
    Ok(())
}

type PendingApprovalMap =
    StdMutex<HashMap<u64, (ApprovalPush, Option<oneshot::Sender<ApprovalDecisionWire>>)>>;

/// Standalone non-GUI workbench provider used by `shellax-daemon` and automated tests.
pub struct DefaultWorkbenchProvider {
    approvals: PendingApprovalMap,
}

impl Default for DefaultWorkbenchProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl DefaultWorkbenchProvider {
    pub fn new() -> Self {
        Self {
            approvals: StdMutex::new(HashMap::new()),
        }
    }

    /// Registers a pending approval request for tests or local hook callers.
    pub fn push_test_approval(
        &self,
        req: ApprovalPush,
    ) -> oneshot::Receiver<ApprovalDecisionWire> {
        let (tx, rx) = oneshot::channel();
        self.approvals
            .lock()
            .unwrap()
            .insert(req.approval_id, (req, Some(tx)));
        rx
    }
}

impl HostWorkbenchProvider for DefaultWorkbenchProvider {
    fn scan_history(&self) -> Result<Vec<RemoteHistoryEntry>> {
        Ok(Vec::new())
    }

    fn build_resume_argv(&self, agent_id: &str, session_id: &str) -> Result<Vec<String>> {
        validate_safe_session_id(session_id)?;
        let low = agent_id.trim().to_ascii_lowercase();
        let argv = match low.as_str() {
            "claude" | "claude_code" => vec!["claude".into(), "--resume".into(), session_id.into()],
            "codex" => vec!["codex".into(), "resume".into(), session_id.into()],
            "gemini" | "gemini_cli" => vec!["gemini".into(), "--resume".into(), session_id.into()],
            "opencode" | "open-code" => {
                vec!["opencode".into(), "--session".into(), session_id.into()]
            }
            other if !other.is_empty()
                && other
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') =>
            {
                vec![other.to_string(), "--resume".into(), session_id.into()]
            }
            _ => bail!("unsupported agent_id: {agent_id}"),
        };
        Ok(argv)
    }

    fn git_log_snapshot(&self, cwd: &str, limit: usize) -> Result<Value> {
        let dir = Path::new(cwd);
        ensure!(dir.is_dir(), "directory does not exist: {cwd}");
        let lim = limit.clamp(1, 50);
        let branch = std::process::Command::new("git")
            .args(["-C", cwd, "rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let log_out = std::process::Command::new("git")
            .args([
                "-C",
                cwd,
                "log",
                &format!("-n{lim}"),
                "--pretty=format:%h%x1f%s%x1f%cr",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .filter_map(|line| {
                        let mut parts = line.splitn(3, '\x1f');
                        Some(serde_json::json!({
                            "hash": parts.next()?,
                            "subject": parts.next().unwrap_or(""),
                            "when": parts.next().unwrap_or(""),
                        }))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let diff_stat = std::process::Command::new("git")
            .args(["-C", cwd, "diff", "--stat"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        Ok(serde_json::json!({
            "branch": branch,
            "commits": log_out,
            "diff_stat": diff_stat,
        }))
    }

    fn create_task_worktree(&self, repo_dir: &str, task_name: &str) -> Result<Value> {
        let slug: String = task_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let slug = slug.trim_matches('-');
        let slug = if slug.is_empty() { "task" } else { slug };
        let branch = format!("agent/{slug}");
        let wt_dir = Path::new(repo_dir).join(".shellax-worktrees").join(slug);
        if let Some(parent) = wt_dir.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let wt_str = wt_dir.to_string_lossy().to_string();
        let out = std::process::Command::new("git")
            .args(["-C", repo_dir, "worktree", "add", "-b", &branch, &wt_str])
            .output()?;
        ensure!(
            out.status.success(),
            "git worktree add failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(serde_json::json!({
            "worktree_path": wt_str,
            "branch": branch,
        }))
    }

    fn finish_task_worktree(&self, worktree_dir: &str, remove_branch: bool) -> Result<Value> {
        let _ = remove_branch;
        let out = std::process::Command::new("git")
            .args(["worktree", "remove", worktree_dir])
            .output()?;
        ensure!(
            out.status.success(),
            "git worktree remove failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(serde_json::json!({ "removed": worktree_dir }))
    }

    fn context_quota(&self, agent_id: &str) -> Result<Value> {
        Ok(serde_json::json!({
            "agent_id": agent_id,
            "available": false,
        }))
    }

    fn pending_approvals(&self) -> Vec<ApprovalPush> {
        self.approvals
            .lock()
            .unwrap()
            .values()
            .map(|(p, _)| p.clone())
            .collect()
    }

    fn resolve_approval(&self, approval_id: u64, decision: ApprovalDecisionWire) -> Result<()> {
        let entry = self
            .approvals
            .lock()
            .unwrap()
            .remove(&approval_id)
            .ok_or_else(|| anyhow!("approval {approval_id} not found"))?;
        if let Some(tx) = entry.1 {
            let _ = tx.send(decision);
        }
        Ok(())
    }
}

/// Serves structured `StreamKind::AgentRpc` frames on the host side.
pub async fn serve_agent_rpc_stream<S>(
    mut stream: S,
    sessions: Arc<SessionManager>,
    provider: Arc<dyn HostWorkbenchProvider>,
    host_alias: String,
    host_caps: HostCapabilities,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    loop {
        let mut hdr = [0u8; 4];
        match stream.read_exact(&mut hdr).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        }
        let len = decode_rpc_len(hdr)?;
        let mut body = vec![0u8; len];
        stream.read_exact(&mut body).await?;
        let env: RpcEnvelope = serde_json::from_slice(&body)?;
        let RpcEnvelope::Request(req) = env else {
            continue;
        };
        let resp = dispatch_rpc(&sessions, &provider, &host_alias, &host_caps, req).await;
        let frame = encode_rpc_frame(&resp)?;
        stream.write_all(&frame).await?;
        stream.flush().await?;
    }
    Ok(())
}

async fn dispatch_rpc(
    sessions: &Arc<SessionManager>,
    provider: &Arc<dyn HostWorkbenchProvider>,
    host_alias: &str,
    host_caps: &HostCapabilities,
    req: RpcRequest,
) -> RpcResponse {
    let id = req.id;
    match req.method.as_str() {
        "host.capabilities" => {
            let env = capture_login_env();
            let installed_agents = detect_installed_agent_clis(&env);
            let shells: Vec<String> = available_shells().into_iter().map(|s| s.id).collect();
            let has_brew = cfg!(target_os = "macos")
                || env
                    .get("PATH")
                    .is_some_and(|p| std::env::split_paths(p).any(|d| d.join("brew").exists()));
            let def_shell = default_shell().label;
            let home_dir = Some(default_home_dir().to_string_lossy().to_string());
            let hostname = std::env::var("HOSTNAME")
                .or_else(|_| std::env::var("COMPUTERNAME"))
                .ok()
                .filter(|s| !s.trim().is_empty());
            let reply = RemoteCapabilitiesReply {
                os: current_os_name().into(),
                arch: std::env::consts::ARCH.into(),
                alias: host_alias.to_string(),
                shells,
                installed_agents,
                has_docker: host_caps.has_docker,
                has_brew,
                host_caps: host_caps.clone(),
                default_shell: Some(def_shell),
                home_dir,
                hostname,
                allowed_dirs: provider.allowed_dirs(),
            };
            ok_resp(id, serde_json::to_value(reply).unwrap_or(Value::Null))
        }
        "host.workspace_snapshot" => match provider.workspace_snapshot() {
            Ok(snap) => ok_resp(id, serde_json::to_value(snap).unwrap_or(Value::Null)),
            Err(e) => err_resp(id, format!("{e:#}")),
        },
        "agent.list_running" => {
            let running: Vec<RunningAgentInfo> = sessions.list_running_agents();
            let all_sessions: Vec<SessionMeta> = sessions.list();
            ok_resp(
                id,
                serde_json::json!({
                    "running_agents": running,
                    "sessions": all_sessions,
                }),
            )
        }
        "agent.launch" => {
            let params: LaunchAgentParams = match serde_json::from_value(req.params) {
                Ok(p) => p,
                Err(e) => return err_resp(id, format!("invalid params: {e}")),
            };
            let agent_kind = params.agent_id.clone();
            let program = params
                .program
                .or_else(|| agent_kind.clone())
                .filter(|s| !s.is_empty());
            let opts = CreateSessionOpts {
                title: params.title.or_else(|| agent_kind.clone()),
                cwd: params.cwd.map(Into::into),
                program,
                args: params.args,
                agent_kind,
                cols: params.cols.unwrap_or(120),
                rows: params.rows.unwrap_or(36),
                defer_start: params.defer_start,
                ..Default::default()
            };
            match sessions.create_session(opts) {
                Ok(ms) => ok_resp(id, serde_json::to_value(ms.meta()).unwrap_or(Value::Null)),
                Err(e) => err_resp(id, format!("{e:#}")),
            }
        }
        "agent.resume" => {
            let params: ResumeAgentParams = match serde_json::from_value(req.params) {
                Ok(p) => p,
                Err(e) => return err_resp(id, format!("invalid params: {e}")),
            };
            let argv = match provider.build_resume_argv(&params.agent_id, &params.session_id) {
                Ok(a) if !a.is_empty() => a,
                Ok(_) => return err_resp(id, "empty resume argv"),
                Err(e) => return err_resp(id, format!("{e:#}")),
            };
            let program = argv[0].clone();
            let args = argv[1..].to_vec();
            let opts = CreateSessionOpts {
                orig_session_id: Some(params.session_id.clone()),
                title: Some(
                    params
                        .title
                        .unwrap_or_else(|| format!("{} ({})", params.agent_id, params.session_id)),
                ),
                cwd: params.cwd.map(Into::into),
                program: Some(program),
                args,
                agent_kind: Some(params.agent_id),
                cols: params.cols.unwrap_or(120),
                rows: params.rows.unwrap_or(36),
                defer_start: params.defer_start,
                ..Default::default()
            };
            match sessions.create_session(opts) {
                Ok(ms) => ok_resp(id, serde_json::to_value(ms.meta()).unwrap_or(Value::Null)),
                Err(e) => err_resp(id, format!("{e:#}")),
            }
        }
        "agent.scan_history" => match provider.scan_history() {
            Ok(list) => ok_resp(id, serde_json::json!({ "sessions": list })),
            Err(e) => err_resp(id, format!("{e:#}")),
        },
        "agent.create_task" => {
            let repo_dir = req
                .params
                .get("repo_dir")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let task_name = req
                .params
                .get("task_name")
                .and_then(|v| v.as_str())
                .unwrap_or("task");
            if repo_dir.is_empty() {
                return err_resp(id, "missing repo_dir");
            }
            match provider.create_task_worktree(repo_dir, task_name) {
                Ok(val) => ok_resp(id, val),
                Err(e) => err_resp(id, format!("{e:#}")),
            }
        }
        "agent.finish_task" => {
            let wt_dir = req
                .params
                .get("worktree_dir")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let remove_branch = req
                .params
                .get("remove_branch")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if wt_dir.is_empty() {
                return err_resp(id, "missing worktree_dir");
            }
            match provider.finish_task_worktree(wt_dir, remove_branch) {
                Ok(val) => ok_resp(id, val),
                Err(e) => err_resp(id, format!("{e:#}")),
            }
        }
        "git.log_snapshot" => {
            let cwd = req
                .params
                .get("cwd")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let limit = req
                .params
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(10) as usize;
            if cwd.is_empty() {
                return err_resp(id, "missing cwd");
            }
            match provider.git_log_snapshot(cwd, limit) {
                Ok(val) => ok_resp(id, val),
                Err(e) => err_resp(id, format!("{e:#}")),
            }
        }
        "agent.context_quota" => {
            let agent_id = req
                .params
                .get("agent_id")
                .and_then(|v| v.as_str())
                .unwrap_or("claude");
            match provider.context_quota(agent_id) {
                Ok(val) => ok_resp(id, val),
                Err(e) => err_resp(id, format!("{e:#}")),
            }
        }
        "agent.context_breakdown" => {
            let agent_id = req
                .params
                .get("agent_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let session_id = req
                .params
                .get("session_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if agent_id.is_empty() || session_id.is_empty() {
                return err_resp(id, "missing agent_id or session_id");
            }
            match provider.context_breakdown(agent_id, session_id) {
                Ok(val) => ok_resp(id, val),
                Err(e) => err_resp(id, format!("{e:#}")),
            }
        }
        "approval.pending" => ok_resp(
            id,
            serde_json::json!({ "approvals": provider.pending_approvals() }),
        ),
        "approval.resolve" => {
            let approval_id = req
                .params
                .get("approval_id")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let decision_val = req.params.get("decision").cloned().unwrap_or(Value::Null);
            let Ok(decision) = serde_json::from_value::<ApprovalDecisionWire>(decision_val) else {
                return err_resp(id, "invalid approval decision");
            };
            match provider.resolve_approval(approval_id, decision) {
                Ok(()) => ok_resp(id, serde_json::json!({ "resolved": approval_id })),
                Err(e) => err_resp(id, format!("{e:#}")),
            }
        }
        "mcp.open_bridge" => ok_resp(
            id,
            serde_json::json!({
                "supported": true,
                "transport": "ssh-direct-tcpip",
            }),
        ),
        "agent.kill" => {
            let sid = req
                .params
                .get("sid")
                .or_else(|| req.params.get("session_id"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if sid.is_empty() {
                return err_resp(id, "missing sid");
            }
            match sessions.kill(sid) {
                Ok(()) => ok_resp(id, serde_json::json!({ "killed": sid })),
                Err(e) => err_resp(id, format!("{e:#}")),
            }
        }
        other => err_resp(id, format!("unknown RPC method: {other}")),
    }
}

fn ok_resp(id: u64, result: Value) -> RpcResponse {
    RpcResponse {
        id,
        ok: true,
        result: Some(result),
        error: None,
    }
}

fn err_resp(id: u64, msg: impl Into<String>) -> RpcResponse {
    RpcResponse {
        id,
        ok: false,
        result: None,
        error: Some(msg.into()),
    }
}

fn current_os_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unknown"
    }
}

/// Outbound JSON-RPC 2.0 client over `StreamKind::AgentRpc` with multiplexed response routing.
pub struct AgentRpcClient {
    writer: Arc<Mutex<Box<dyn AsyncWrite + Unpin + Send>>>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<RpcResponse>>>>,
    next_id: AtomicU64,
}

impl AgentRpcClient {
    pub fn from_split<R, W>(mut reader: R, writer: W) -> Arc<Self>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<RpcResponse>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let pending_bg = pending.clone();
        tokio::spawn(async move {
            loop {
                let mut hdr = [0u8; 4];
                if reader.read_exact(&mut hdr).await.is_err() {
                    break;
                }
                let Ok(len) = decode_rpc_len(hdr) else {
                    break;
                };
                let mut body = vec![0u8; len];
                if reader.read_exact(&mut body).await.is_err() {
                    break;
                }
                if let Ok(RpcEnvelope::Response(resp)) = serde_json::from_slice(&body) {
                    if let Some(tx) = pending_bg.lock().await.remove(&resp.id) {
                        let _ = tx.send(resp);
                    }
                }
            }
            pending_bg.lock().await.clear();
        });
        Arc::new(Self {
            writer: Arc::new(Mutex::new(Box::new(writer))),
            pending,
            next_id: AtomicU64::new(1),
        })
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = RpcRequest {
            id,
            method: method.to_string(),
            params,
        };
        let frame = encode_rpc_frame(&req)?;
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        {
            let mut wr = self.writer.lock().await;
            if let Err(e) = wr.write_all(&frame).await {
                self.pending.lock().await.remove(&id);
                return Err(e.into());
            }
            let _ = wr.flush().await;
        }
        let resp = rx
            .await
            .map_err(|_| anyhow!("AgentRpc stream closed waiting for {method}"))?;
        ensure!(resp.ok, "{}", resp.error.unwrap_or_else(|| "rpc error".into()));
        Ok(resp.result.unwrap_or(Value::Null))
    }

    pub async fn capabilities(&self) -> Result<RemoteCapabilitiesReply> {
        let v = self.call("host.capabilities", Value::Null).await?;
        Ok(serde_json::from_value(v)?)
    }

    pub async fn workspace_snapshot(&self) -> Result<RemoteWorkspaceSnapshot> {
        let v = self.call("host.workspace_snapshot", Value::Null).await?;
        Ok(serde_json::from_value(v)?)
    }

    pub async fn list_running_sessions(&self) -> Result<(Vec<RunningAgentInfo>, Vec<SessionMeta>)> {
        let v = self.call("agent.list_running", Value::Null).await?;
        let agents = serde_json::from_value(
            v.get("running_agents")
                .cloned()
                .unwrap_or(Value::Array(Vec::new())),
        )?;
        let sessions = serde_json::from_value(
            v.get("sessions")
                .cloned()
                .unwrap_or(Value::Array(Vec::new())),
        )?;
        Ok((agents, sessions))
    }

    pub async fn launch_agent(&self, params: LaunchAgentParams) -> Result<SessionMeta> {
        let v = self
            .call("agent.launch", serde_json::to_value(params)?)
            .await?;
        Ok(serde_json::from_value(v)?)
    }

    pub async fn resume_agent(&self, params: ResumeAgentParams) -> Result<SessionMeta> {
        let v = self
            .call("agent.resume", serde_json::to_value(params)?)
            .await?;
        Ok(serde_json::from_value(v)?)
    }

    pub async fn scan_history(&self) -> Result<Vec<RemoteHistoryEntry>> {
        let v = self.call("agent.scan_history", Value::Null).await?;
        Ok(serde_json::from_value(
            v.get("sessions")
                .cloned()
                .unwrap_or(Value::Array(Vec::new())),
        )?)
    }

    pub async fn git_log_snapshot(&self, cwd: &str, limit: usize) -> Result<Value> {
        self.call(
            "git.log_snapshot",
            serde_json::json!({ "cwd": cwd, "limit": limit }),
        )
        .await
    }

    pub async fn context_quota(&self, agent_id: &str) -> Result<Value> {
        self.call(
            "agent.context_quota",
            serde_json::json!({ "agent_id": agent_id }),
        )
        .await
    }

    pub async fn context_breakdown(&self, agent_id: &str, session_id: &str) -> Result<Value> {
        self.call(
            "agent.context_breakdown",
            serde_json::json!({ "agent_id": agent_id, "session_id": session_id }),
        )
        .await
    }

    pub async fn pending_approvals(&self) -> Result<Vec<ApprovalPush>> {
        let v = self.call("approval.pending", Value::Null).await?;
        Ok(serde_json::from_value(
            v.get("approvals")
                .cloned()
                .unwrap_or(Value::Array(Vec::new())),
        )?)
    }

    pub async fn resolve_approval(
        &self,
        approval_id: u64,
        decision: ApprovalDecisionWire,
    ) -> Result<()> {
        let _ = self
            .call(
                "approval.resolve",
                serde_json::json!({
                    "approval_id": approval_id,
                    "decision": decision,
                }),
            )
            .await?;
        Ok(())
    }

    pub async fn kill_session(&self, sid: &str) -> Result<()> {
        let _ = self
            .call("agent.kill", serde_json::json!({ "sid": sid }))
            .await?;
        Ok(())
    }
}

pub fn rpc_client_from_bi(stream: shellax_p2p::node::QuicBiStream) -> Arc<AgentRpcClient> {
    let (send, recv) = stream.into_split();
    AgentRpcClient::from_split(recv, send)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SnapshotTestProvider;

    impl HostWorkbenchProvider for SnapshotTestProvider {
        fn scan_history(&self) -> Result<Vec<RemoteHistoryEntry>> {
            Ok(Vec::new())
        }
        fn build_resume_argv(&self, _agent_id: &str, _session_id: &str) -> Result<Vec<String>> {
            Ok(Vec::new())
        }
        fn git_log_snapshot(&self, _cwd: &str, _limit: usize) -> Result<Value> {
            Ok(Value::Null)
        }
        fn create_task_worktree(&self, _repo_dir: &str, _task_name: &str) -> Result<Value> {
            Ok(Value::Null)
        }
        fn finish_task_worktree(&self, _worktree_dir: &str, _remove_branch: bool) -> Result<Value> {
            Ok(Value::Null)
        }
        fn context_quota(&self, _agent_id: &str) -> Result<Value> {
            Ok(Value::Null)
        }
        fn pending_approvals(&self) -> Vec<ApprovalPush> {
            Vec::new()
        }
        fn resolve_approval(&self, _approval_id: u64, _decision: ApprovalDecisionWire) -> Result<()> {
            Ok(())
        }
        fn allowed_dirs(&self) -> Vec<String> {
            vec!["/srv/work".into()]
        }
        fn workspace_snapshot(&self) -> Result<RemoteWorkspaceSnapshot> {
            Ok(RemoteWorkspaceSnapshot {
                hosts: vec![RemoteHostSummary {
                    name: "prod-1".into(),
                    host: "10.0.0.5".into(),
                    port: 2222,
                    user: "deploy".into(),
                    ..Default::default()
                }],
                ..Default::default()
            })
        }
    }

    #[test]
    fn remote_capabilities_deserializes_legacy_payload_without_new_fields() {
        let legacy_json = r#"{
            "os": "linux",
            "arch": "x86_64",
            "alias": "lab-box",
            "shells": ["bash"],
            "installed_agents": ["claude"],
            "has_docker": true,
            "has_brew": false,
            "host_caps": {"shells": ["bash"], "has_docker": true, "version": "1.6.0"}
        }"#;
        let parsed: RemoteCapabilitiesReply = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.alias, "lab-box");
        assert!(parsed.default_shell.is_none());
        assert!(parsed.home_dir.is_none());
        assert!(parsed.hostname.is_none());
        assert!(parsed.allowed_dirs.is_empty());
    }

    #[tokio::test]
    async fn agent_rpc_workspace_snapshot_roundtrip() {
        let (s_io, c_io) = tokio::io::duplex(64 * 1024);
        let sessions = SessionManager::new();
        let provider: Arc<dyn HostWorkbenchProvider> = Arc::new(SnapshotTestProvider);
        tokio::spawn(serve_agent_rpc_stream(
            s_io,
            sessions,
            provider,
            "dev-mac".into(),
            HostCapabilities::default(),
        ));
        let (cr2, cw2) = tokio::io::split(c_io);
        let client = AgentRpcClient::from_split(cr2, cw2);
        let caps = client.capabilities().await.unwrap();
        assert_eq!(caps.alias, "dev-mac");
        assert_eq!(caps.allowed_dirs, vec!["/srv/work"]);
        let snap = client.workspace_snapshot().await.unwrap();
        assert_eq!(snap.hosts.len(), 1);
        assert_eq!(snap.hosts[0].name, "prod-1");
        assert_eq!(snap.hosts[0].port, 2222);
    }

    #[test]
    fn remote_history_entry_deserializes_legacy_payload_and_roundtrips_metadata() {
        let legacy = r#"{
            "agent_id": "claude",
            "session_id": "sess-1",
            "title": "Fix bug",
            "cwd": "/srv/repo",
            "model": "claude-sonnet",
            "updated_at_unix": 1700000100
        }"#;
        let parsed: RemoteHistoryEntry = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.agent_id, "claude");
        assert_eq!(parsed.project, "");
        assert!(parsed.branch.is_none());
        assert_eq!(parsed.messages, 0);
        assert_eq!(parsed.started_at_unix, 0);

        let full = RemoteHistoryEntry {
            agent_id: "opencode".into(),
            session_id: "ses_abc123".into(),
            title: "Add feature".into(),
            cwd: "/Users/dev/app".into(),
            model: Some("gemini-4-neon (high)".into()),
            updated_at_unix: 1700000200,
            project: "app".into(),
            branch: Some("feat/x".into()),
            messages: 14,
            started_at_unix: 1700000000,
            first_prompt: Some("First question".into()),
            last_prompt: Some("Follow up".into()),
            ctx_used: Some(58_000),
            ctx_window: Some(1_000_000),
            ctx_reset: false,
            last_speed_tps_x10: Some(852),
            last_output_tokens: Some(420),
            last_turn_ms: Some(4930),
            parent_id: None,
        };
        let encoded = serde_json::to_string(&full).unwrap();
        let decoded: RemoteHistoryEntry = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, full);
        assert!(parsed.ctx_used.is_none());
        assert!(parsed.ctx_window.is_none());
        assert!(!parsed.ctx_reset);
        assert!(parsed.parent_id.is_none());

        let prov = DefaultWorkbenchProvider::new();
        assert_eq!(
            prov.build_resume_argv("opencode", "ses_abc123").unwrap(),
            vec!["opencode", "--session", "ses_abc123"]
        );
    }
}
