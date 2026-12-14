//! Full-app target context switching (`TargetContext::Local` vs `TargetContext::Remote`)
//! plus the background P2P + embedded Host controller and top-left titlebar remote badge.
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use gpui::{div, prelude::*, px, AnyElement, App, Context, Entity, FontWeight, Window};
use gpui_component::input::InputState;
use rand::RngCore;
use shellax_host::agent_rpc::{
    rpc_client_from_bi, AgentRpcClient, DefaultWorkbenchProvider, HostWorkbenchProvider,
    RemoteCapabilitiesReply, RemoteDbSummary, RemoteDockerSummary, RemoteGroupSummary,
    RemoteHistoryEntry, RemoteHostSummary, RemotePlaceSummary, RemoteRedisSummary,
    RemoteWorkspaceSnapshot, ResumeAgentParams,
};
use shellax_host::guard::ActiveGuest;
use shellax_host::session_mgr::SessionMeta;
use shellax_host::RemoteHostRuntime;
use shellax_p2p::auth::{
    HostAuthGate, HostPasswordHash, OutboundAuth, RemoteAccessMode, TofuDecision, TofuPrompt,
    TrustedPeerRecord, TrustedPeerStore,
};
use shellax_p2p::discovery::{
    spawn_discovery_with_proxy, DiscoveryEvent, DiscoveryHandle, LocalNodeStatus,
    ServerConnectionState,
};
use shellax_p2p::network::{NetworkRouteMode, ProxyConfig, ProxyMode};
use shellax_p2p::node::P2pNode;
use shellax_p2p::pool::P2pPool;
use shellax_p2p_proto::peer::{PeerId, ShortId};
use shellax_p2p_proto::rpc::{ApprovalDecisionWire, ApprovalPush};
use shellax_p2p_proto::signaling::{AccessModeHint, HostOsKind, PeerSummary};
use shellax_p2p_proto::stream::StreamKind;
use shellax_p2p_proto::uri::{ServerUri, TlsMode};
use crate::config;
use ssh_term_proto::i18n::{t, tf};
use ssh_term_proto::ssh::{P2pDialFuture, P2pTarget, SshTarget, P2P_DIALER, SECRETS};

use crate::activity::Tool;
use crate::theme::{c, cur, hover_bg};
use crate::ui::{self, icon, IconName};
use crate::Root;

pub const SECRET_SERVER_KEY: &str = "remote:server_key";
pub const SECRET_HOST_PW_HASH: &str = "remote:host_pw_hash";
pub const SECRET_NODE_KEY_HEX: &str = "remote:node_secret_hex";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteSessionCtx {
    pub peer_id: String,
    pub short_id: String,
    pub alias: String,
    pub os: String,
    pub arch: String,
    pub path_kind: String,
    pub rtt_ms: Option<u32>,
    pub connected: bool,
    pub running_agents: Vec<SessionMeta>,
    pub history_sessions: Vec<RemoteHistoryEntry>,
    pub pending_approvals: Vec<ApprovalPush>,
    pub capabilities: Option<RemoteCapabilitiesReply>,
    pub workspace: RemoteWorkspaceSnapshot,
}

impl RemoteSessionCtx {
    pub fn is_macos(&self) -> bool {
        self.os.eq_ignore_ascii_case("macos")
    }

    pub fn os_kind(&self) -> ssh_term_proto::hosts::HostOs {
        if self.os.eq_ignore_ascii_case("windows") {
            ssh_term_proto::hosts::HostOs::Windows
        } else if self.os.eq_ignore_ascii_case("macos") {
            ssh_term_proto::hosts::HostOs::Macos
        } else {
            ssh_term_proto::hosts::HostOs::Linux
        }
    }

    /// Converts remote conversation entries (plus live un-indexed remote agents) into native
    /// `SessionMeta` records so `agents_panel` / `agent_history_dock` render identically to local.
    pub fn history_as_session_metas(&self) -> Vec<ssh_term_proto::agent_history::SessionMeta> {
        let proj_from_cwd = |p: &str| -> String {
            std::path::Path::new(p)
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(p)
                .to_string()
        };
        let mut out: Vec<ssh_term_proto::agent_history::SessionMeta> = self
            .history_sessions
            .iter()
            .map(|e| {
                let cwd = (!e.cwd.trim().is_empty()).then(|| e.cwd.clone());
                let project = if !e.project.trim().is_empty() {
                    e.project.clone()
                } else {
                    cwd.as_deref().map(proj_from_cwd).unwrap_or_else(|| "~".into())
                };
                let title = (!e.title.trim().is_empty()).then(|| e.title.clone());
                let first_prompt = e
                    .first_prompt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| title.clone());
                let last_prompt = e
                    .last_prompt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                ssh_term_proto::agent_history::SessionMeta {
                    agent: e.agent_id.clone(),
                    id: e.session_id.clone(),
                    path: PathBuf::from(&e.cwd),
                    cwd,
                    project,
                    branch: e.branch.clone(),
                    title,
                    first_prompt,
                    last_prompt,
                    started: if e.started_at_unix > 0 {
                        e.started_at_unix
                    } else {
                        e.updated_at_unix
                    },
                    updated: e.updated_at_unix,
                    messages: e.messages.max(1),
                    ctx_used: e.ctx_used,
                    ctx_window: e.ctx_window,
                    ctx_reset: e.ctx_reset,
                    continued_in: None,
                    model: e.model.clone(),
                    last_speed_tps_x10: e.last_speed_tps_x10,
                    last_output_tokens: e.last_output_tokens,
                    last_turn_ms: e.last_turn_ms,
                    quota: None,
                    parent_id: e.parent_id.clone(),
                }
            })
            .collect();
        for live in &self.running_agents {
            if !live.alive {
                continue;
            }
            let Some(ref agent_kind) = live.agent_kind else {
                continue;
            };
            if out.iter().any(|m| {
                m.id == live.session_id
                    || live.orig_session_id.as_deref() == Some(m.id.as_str())
            }) {
                continue;
            }
            let cwd = (!live.cwd.trim().is_empty()).then(|| live.cwd.clone());
            let project = cwd.as_deref().map(proj_from_cwd).unwrap_or_else(|| "~".into());
            let title = (!live.title.trim().is_empty()).then(|| live.title.clone());
            out.push(ssh_term_proto::agent_history::SessionMeta {
                agent: agent_kind.clone(),
                id: live.session_id.clone(),
                path: PathBuf::from(&live.cwd),
                cwd,
                project,
                branch: None,
                title: title.clone(),
                first_prompt: title,
                last_prompt: None,
                started: live.created_at_unix,
                updated: live.created_at_unix,
                messages: 1,
                ctx_used: None,
                ctx_window: None,
                ctx_reset: false,
                continued_in: None,
                model: None,
                last_speed_tps_x10: None,
                last_output_tokens: None,
                last_turn_ms: None,
                quota: None,
                parent_id: None,
            });
        }
        out
    }

    pub fn ssh_target(&self) -> SshTarget {
        self.ssh_target_for_session(None)
    }

    pub fn ssh_target_for_session(&self, p2p_session_id: Option<String>) -> SshTarget {
        SshTarget {
            host: self.alias.clone(),
            port: 0,
            user: "shellax".into(),
            known_hosts: config::get().known_hosts_path(),
            auth: "password".into(),
            os: Some(self.os_kind()),
            p2p: Some(P2pTarget {
                peer_id: self.peer_id.clone(),
                alias: self.alias.clone(),
            }),
            p2p_session_id,
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TargetContext {
    #[default]
    Local,
    Remote(RemoteSessionCtx),
}

impl TargetContext {
    pub fn is_remote(&self) -> bool {
        matches!(self, Self::Remote(_))
    }

    pub fn peer_id(&self) -> Option<&str> {
        match self {
            Self::Local => None,
            Self::Remote(r) => Some(&r.peer_id),
        }
    }

    pub fn remote(&self) -> Option<&RemoteSessionCtx> {
        match self {
            Self::Local => None,
            Self::Remote(r) => Some(r),
        }
    }

    pub fn is_macos(&self) -> bool {
        match self {
            Self::Local => cfg!(target_os = "macos"),
            Self::Remote(r) => r.is_macos(),
        }
    }
}

#[derive(Debug)]
pub enum RemoteUiEvent {
    ServerState(ServerConnectionState),
    PeersUpdated(Vec<PeerSummary>),
    InboundTofu(TofuPrompt),
    GuestsChanged(Vec<ActiveGuest>),
    EnteredPeer {
        ctx: RemoteSessionCtx,
        open_shell_if_idle: bool,
    },
    PasswordPrompt {
        peer: PeerSummary,
        error: Option<String>,
    },
    RemoteSessionsUpdated {
        peer_id: String,
        running_agents: Vec<SessionMeta>,
        history_sessions: Vec<RemoteHistoryEntry>,
        pending_approvals: Vec<ApprovalPush>,
        rtt_ms: Option<u32>,
        path_kind: String,
        workspace: Option<RemoteWorkspaceSnapshot>,
    },
    RemoteAgentLaunched {
        peer_id: String,
        session: SessionMeta,
        orig_session_id: Option<String>,
        title: Option<String>,
        cwd: Option<String>,
        branch: Option<String>,
    },
    RemoteContextBreakdownLoaded {
        peer_id: String,
        session_id: String,
        breakdown: Option<ssh_term_proto::agent_history::ContextBreakdown>,
    },
    ApprovalResolved {
        peer_id: String,
        approval_id: u64,
    },
    ConnectError(String),
}

/// Host-side workbench implementation connecting `AgentRpc` to ShellAX's `agent_history`,
/// `agent_resume`, `worktree`, and approval bridge.
pub struct ShellaxWorkbenchProvider {
    fallback: DefaultWorkbenchProvider,
    data_dir: PathBuf,
}

impl ShellaxWorkbenchProvider {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            fallback: DefaultWorkbenchProvider::new(),
            data_dir,
        }
    }
}

impl HostWorkbenchProvider for ShellaxWorkbenchProvider {
    fn scan_history(&self) -> Result<Vec<RemoteHistoryEntry>> {
        let cache_path = self.data_dir.join("agent_history_cache.json");
        let providers = ssh_term_proto::agent_history::default_providers();
        let all = ssh_term_proto::agent_history::scan_all(&cache_path, &providers);
        let list = all
            .into_iter()
            .take(250)
            .map(|m| RemoteHistoryEntry {
                agent_id: m.agent,
                session_id: m.id,
                title: m
                    .title
                    .or_else(|| m.first_prompt.clone())
                    .unwrap_or_default(),
                cwd: m.cwd.unwrap_or_default(),
                model: m.model,
                updated_at_unix: m.updated,
                project: m.project,
                branch: m.branch,
                messages: m.messages,
                started_at_unix: m.started,
                first_prompt: m.first_prompt,
                last_prompt: m.last_prompt,
                ctx_used: m.ctx_used,
                ctx_window: m.ctx_window,
                ctx_reset: m.ctx_reset,
                last_speed_tps_x10: m.last_speed_tps_x10,
                last_output_tokens: m.last_output_tokens,
                last_turn_ms: m.last_turn_ms,
                parent_id: m.parent_id,
            })
            .collect();
        Ok(list)
    }

    fn build_resume_argv(&self, agent_id: &str, session_id: &str) -> Result<Vec<String>> {
        if let Some(sref) = ssh_term_proto::agent_resume::AgentSessionRef::id(session_id) {
            if let Some(plan) = ssh_term_proto::agent_resume::plan(agent_id, &sref) {
                ssh_term_proto::agent_resume::validate_resume_argv(&plan.argv)
                    .map_err(|e| anyhow!(e))?;
                return Ok(plan.argv);
            }
        }
        self.fallback.build_resume_argv(agent_id, session_id)
    }

    fn git_log_snapshot(&self, cwd: &str, limit: usize) -> Result<serde_json::Value> {
        let dir = std::path::Path::new(cwd);
        if let Some(snap) = ssh_term_proto::worktree::git_recent_commits(dir, limit.clamp(1, 50))
        {
            let diff_stat = ssh_term_proto::worktree::git_diff_stat(dir, None);
            let commits: Vec<_> = snap
                .commits
                .into_iter()
                .map(|c| {
                    serde_json::json!({
                        "hash": c.short_hash,
                        "subject": c.subject,
                        "author": c.author,
                        "timestamp": c.timestamp,
                    })
                })
                .collect();
            return Ok(serde_json::json!({
                "branch": snap.branch,
                "dirty_count": snap.dirty_count,
                "commits": commits,
                "diff_stat": diff_stat,
            }));
        }
        self.fallback.git_log_snapshot(cwd, limit)
    }

    fn create_task_worktree(&self, repo_dir: &str, task_name: &str) -> Result<serde_json::Value> {
        let branch = ssh_term_proto::worktree::branch_for_task(
            task_name,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        );
        let root = ssh_term_proto::worktree::default_worktrees_root();
        let repo_name = std::path::Path::new(repo_dir)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo");
        let wt_path = ssh_term_proto::worktree::default_checkout_path(&root, repo_name, &branch);
        if let Some(parent) = wt_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let wt_str = wt_path.to_string_lossy().to_string();
        let out = std::process::Command::new("git")
            .args(["-C", repo_dir, "worktree", "add", "-b", &branch, &wt_str])
            .output()?;
        anyhow::ensure!(
            out.status.success(),
            "git worktree add failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(serde_json::json!({
            "worktree_path": wt_str,
            "branch": branch,
        }))
    }

    fn finish_task_worktree(
        &self,
        worktree_dir: &str,
        remove_branch: bool,
    ) -> Result<serde_json::Value> {
        self.fallback.finish_task_worktree(worktree_dir, remove_branch)
    }

    fn context_quota(&self, agent_id: &str) -> Result<serde_json::Value> {
        let now = ssh_term_proto::agent_history::now_unix_secs();
        let summary = ssh_term_proto::agent_history::summarize_recent_usage(agent_id, now);
        Ok(serde_json::json!({
            "agent_id": agent_id,
            "available": summary.is_some(),
            "tokens_5h": summary.as_ref().map(|s| s.win_5h.total_tokens()),
            "turns_5h": summary.as_ref().map(|s| s.win_5h.turns),
            "tokens_24h": summary.as_ref().map(|s| s.win_24h.total_tokens()),
            "sessions_24h": summary.as_ref().map(|s| s.win_24h.sessions),
        }))
    }

    fn context_breakdown(&self, agent_id: &str, session_id: &str) -> Result<serde_json::Value> {
        let aid = ssh_term_proto::agent::normalize_id(agent_id);
        let bd = if aid == "opencode" {
            ssh_term_proto::agent_history::opencode_db_path().and_then(|db| {
                ssh_term_proto::agent_history::analyze_context_breakdown_for_session(
                    &aid,
                    &db,
                    Some(session_id),
                )
            })
        } else {
            let cache_path = self.data_dir.join("agent_history_cache.json");
            let mut meta = ssh_term_proto::agent_history::load_cached(&cache_path)
                .into_iter()
                .find(|m| m.id == session_id);
            if meta.is_none() {
                let providers = ssh_term_proto::agent_history::default_providers();
                meta = ssh_term_proto::agent_history::scan_all(&cache_path, &providers)
                    .into_iter()
                    .find(|m| m.id == session_id);
            }
            let path = meta.map(|m| m.path).or_else(|| {
                (aid == "agy")
                    .then(|| ssh_term_proto::agent_history::agy_transcript_path_for_session(session_id))
                    .flatten()
            });
            path.and_then(|p| {
                ssh_term_proto::agent_history::analyze_context_breakdown_for_session(
                    &aid,
                    &p,
                    Some(session_id),
                )
            })
        };
        Ok(bd
            .and_then(|b| serde_json::to_value(b).ok())
            .unwrap_or(serde_json::Value::Null))
    }

    fn pending_approvals(&self) -> Vec<ApprovalPush> {
        self.fallback.pending_approvals()
    }

    fn resolve_approval(&self, approval_id: u64, decision: ApprovalDecisionWire) -> Result<()> {
        self.fallback.resolve_approval(approval_id, decision)
    }

    fn allowed_dirs(&self) -> Vec<String> {
        crate::config::get().remote.allowed_dirs.clone()
    }

    fn workspace_snapshot(&self) -> Result<RemoteWorkspaceSnapshot> {
        Ok(build_workspace_snapshot(&crate::config::get()))
    }
}

pub fn build_workspace_snapshot(s: &config::Settings) -> RemoteWorkspaceSnapshot {
    RemoteWorkspaceSnapshot {
        hosts: s
            .hosts
            .iter()
            .map(|h| RemoteHostSummary {
                name: h.name.clone(),
                host: h.host.clone(),
                port: h.port.unwrap_or(22),
                user: h.user.clone().unwrap_or_default(),
                group: h.group.clone(),
                os: h.os.map(|o| format!("{o:?}").to_ascii_lowercase()),
                tags: h.tags.clone(),
                icon: h.icon.clone(),
                icon_color: h.icon_color.clone(),
            })
            .collect(),
        groups: s
            .groups
            .iter()
            .map(|g| RemoteGroupSummary {
                path: g.path.clone(),
                icon: g.icon.clone(),
                icon_color: g.icon_color.clone(),
            })
            .collect(),
        places: s
            .places
            .iter()
            .map(|p| RemotePlaceSummary {
                name: p.name.clone(),
                path: p.path.clone(),
                host: p.host.clone(),
                group: p.group.clone(),
                icon: p.icon.clone(),
                icon_color: p.icon_color.clone(),
            })
            .collect(),
        db: s
            .db
            .iter()
            .map(|d| RemoteDbSummary {
                id: d.id.clone(),
                name: d.name.clone(),
                kind: d.kind.id().to_string(),
                host: d.host.clone(),
                port: d.effective_port(),
                database: d.database.clone(),
                user: d.user.clone(),
                file_path: d.file.clone(),
                ssh_via: d.ssh_via.clone(),
                group: d.group.clone(),
                tags: d.tags.clone(),
            })
            .collect(),
        redis: s
            .redis
            .iter()
            .map(|r| RemoteRedisSummary {
                id: r.id.clone(),
                name: r.name.clone(),
                host: r.host.clone(),
                port: r.effective_port(),
                db: r.db,
                mode: if r.mode.is_empty() {
                    "standalone".into()
                } else {
                    r.mode.clone()
                },
                ssh_via: r.ssh_via.clone(),
                group: r.group.clone(),
                tags: r.tags.clone(),
            })
            .collect(),
        docker: s
            .docker
            .iter()
            .map(|d| RemoteDockerSummary {
                id: d.id.clone(),
                name: d.name.clone(),
                socket: if d.socket.is_empty() {
                    "/var/run/docker.sock".into()
                } else {
                    d.socket.clone()
                },
                ssh_host: d.ssh_host.clone(),
                group: d.group.clone(),
                tags: d.tags.clone(),
            })
            .collect(),
    }
}

struct ActiveEngine {
    relay_url: Option<String>,
    node: Arc<P2pNode>,
    discovery: DiscoveryHandle,
    host_runtime: Arc<RemoteHostRuntime>,
    _accept_task: tokio::task::JoinHandle<()>,
    _disc_pump: tokio::task::JoinHandle<()>,
}

pub struct RemoteRuntime {
    rt: tokio::runtime::Handle,
    node_secret: [u8; 32],
    pub local_peer_id: PeerId,
    pub local_short_id: ShortId,
    pool: Arc<P2pPool>,
    engine: Mutex<Option<ActiveEngine>>,
    rpc_clients: tokio::sync::Mutex<HashMap<PeerId, Arc<AgentRpcClient>>>,
    pub gate: Arc<HostAuthGate>,
    pub event_tx: flume::Sender<RemoteUiEvent>,
}

impl RemoteRuntime {
    pub fn new(
        rt: tokio::runtime::Handle,
        event_tx: flume::Sender<RemoteUiEvent>,
    ) -> Arc<Self> {
        let node_secret = load_or_create_node_secret();
        let local_peer_id = shellax_p2p::node::peer_id_from_secret(&node_secret);
        let local_short_id = local_peer_id.short_id();
        let trusted_path = ssh_term_proto::platform::config_dir().join("trusted_peers.toml");
        let trusted_store = TrustedPeerStore::load_or_empty(&trusted_path);

        let (tofu_tx, tofu_rx) = flume::unbounded::<TofuPrompt>();
        let gate = HostAuthGate::new(local_peer_id, trusted_store, Some(tofu_tx.clone()));
        let event_tx_tofu = event_tx.clone();
        rt.spawn(async move {
            while let Ok(p) = tofu_rx.recv_async().await {
                let _ = event_tx_tofu.send_async(RemoteUiEvent::InboundTofu(p)).await;
            }
        });

        let me = Arc::new(Self {
            rt,
            node_secret,
            local_peer_id,
            local_short_id,
            pool: Arc::new(P2pPool::new()),
            engine: Mutex::new(None),
            rpc_clients: tokio::sync::Mutex::new(HashMap::new()),
            gate,
            event_tx,
        });
        Self::install_global_dialer(&me);
        me
    }

    fn install_global_dialer(me: &Arc<Self>) {
        let rt_weak = Arc::downgrade(me);
        let _ = P2P_DIALER.set(Arc::new(move |peer_hex: String| -> P2pDialFuture {
            let rt_weak = rt_weak.clone();
            Box::pin(async move {
                let Some(runtime) = rt_weak.upgrade() else {
                    anyhow::bail!("P2P runtime shut down");
                };
                runtime.open_ssh_tunnel(&peer_hex).await
            })
        }));
    }

    async fn open_ssh_tunnel(
        &self,
        peer_hex: &str,
    ) -> Result<(Box<dyn ssh_term_proto::ssh::P2pSshStream>, String)> {
        let peer_id = PeerId::from_hex(peer_hex)?;
        let conn = self
            .pool
            .get_live(&peer_id)
            .await
            .ok_or_else(|| anyhow!("peer not connected — enter the remote device first"))?;
        let token = conn.auth.ssh_ephemeral_token.clone();
        let stream = conn
            .open_stream(StreamKind::SshTunnel, "{}")
            .await?;
        Ok((Box::new(stream), token))
    }

    pub fn stop_engine(&self) {
        let prev = self.engine.lock().unwrap().take();
        if let Some(mut eng) = prev {
            eng.discovery.stop();
            eng._accept_task.abort();
            eng._disc_pump.abort();
            let node = eng.node;
            let pool = self.pool.clone();
            self.rt.spawn(async move {
                pool.disconnect_all().await;
                if let Ok(n) = Arc::try_unwrap(node) {
                    n.close().await;
                }
            });
        }
    }

    /// Reconciles `RemoteConfig` + secrets with the running P2P engine and HostAuthGate.
    pub fn sync_from_config(self: &Arc<Self>, cfg: &config::RemoteConfig) {
        self.apply_host_policy(cfg);
        if !cfg.enabled || cfg.server_url.trim().is_empty() {
            self.stop_engine();
            let _ = self
                .event_tx
                .try_send(RemoteUiEvent::ServerState(ServerConnectionState::Disconnected));
            let _ = self.event_tx.try_send(RemoteUiEvent::PeersUpdated(Vec::new()));
            return;
        }
        let Some(server_key) = load_secret(SECRET_SERVER_KEY) else {
            self.stop_engine();
            let _ = self.event_tx.try_send(RemoteUiEvent::ServerState(
                ServerConnectionState::Error(t("remote.err_missing_server_key").into()),
            ));
            return;
        };
        let uri = match build_server_uri(cfg, &server_key) {
            Ok(u) => u,
            Err(e) => {
                let _ = self.event_tx.try_send(RemoteUiEvent::ServerState(
                    ServerConnectionState::Error(format!("{e:#}")),
                ));
                return;
            }
        };
        let route_mode = parse_network_mode(&cfg.network_mode);
        let proxy_cfg = parse_proxy_config(cfg);
        let initial_status = LocalNodeStatus {
            alias: cfg.device_alias.clone(),
            os: current_host_os_kind(),
            arch: std::env::consts::ARCH.into(),
            host_enabled: cfg.host_enabled && !cfg.host_locked,
            access_mode: parse_access_hint(&cfg.access_mode),
            direct_addrs: Vec::new(),
            capabilities: shellax_p2p_proto::signaling::HostCapabilities {
                shells: shellax_host::shell_env::shell_names_only(),
                has_docker: cfg!(unix) && std::path::Path::new("/var/run/docker.sock").exists(),
                version: env!("CARGO_PKG_VERSION").into(),
            },
            agent_summary: Default::default(),
        };

        let me = self.clone();
        let node_secret = self.node_secret;
        let allowed_dirs: Vec<PathBuf> = cfg.allowed_dirs.iter().map(PathBuf::from).collect();
        let alias = cfg.device_alias.clone();

        self.rt.spawn(async move {
            me.stop_engine();
            let relay_url = Some(uri.relay_url());
            let node = match P2pNode::bind_with_proxy(node_secret, Some(&uri), route_mode, &proxy_cfg).await {
                Ok(n) => Arc::new(n),
                Err(e) => {
                    let _ = me.event_tx.try_send(RemoteUiEvent::ServerState(
                        ServerConnectionState::Error(format!("{e:#}")),
                    ));
                    return;
                }
            };
            let host_runtime = RemoteHostRuntime::with_provider(
                me.gate.clone(),
                alias,
                allowed_dirs,
                Arc::new(ShellaxWorkbenchProvider::new(crate::data_dir())),
            );
            let accept_task = host_runtime.start_accept_loop(&node);

            let (disc_tx, disc_rx) = flume::unbounded();
            let discovery = spawn_discovery_with_proxy(
                uri,
                me.local_peer_id,
                initial_status,
                node.mem_lookup.clone(),
                node.relay_map.clone(),
                Some(disc_tx),
                proxy_cfg,
            );
            let ev_tx = me.event_tx.clone();
            let hr = host_runtime.clone();
            let disc_pump = tokio::spawn(async move {
                let mut guest_tick = tokio::time::interval(Duration::from_secs(2));
                loop {
                    tokio::select! {
                        ev = disc_rx.recv_async() => {
                            match ev {
                                Ok(DiscoveryEvent::StateChanged(st)) => {
                                    let _ = ev_tx.try_send(RemoteUiEvent::ServerState(st));
                                }
                                Ok(DiscoveryEvent::PeersUpdated(list)) => {
                                    let _ = ev_tx.try_send(RemoteUiEvent::PeersUpdated(list));
                                }
                                Ok(DiscoveryEvent::TicketUpdated(_)) => {}
                                Err(_) => break,
                            }
                        }
                        _ = guest_tick.tick() => {
                            let guests = hr.guard.active_guests();
                            let _ = ev_tx.try_send(RemoteUiEvent::GuestsChanged(guests));
                        }
                    }
                }
            });

            *me.engine.lock().unwrap() = Some(ActiveEngine {
                relay_url,
                node,
                discovery,
                host_runtime,
                _accept_task: accept_task,
                _disc_pump: disc_pump,
            });
        });
    }

    pub fn apply_host_policy(&self, cfg: &config::RemoteConfig) {
        self.gate.set_host_enabled(cfg.host_enabled);
        self.gate.set_locked(cfg.host_locked);
        self.gate.set_access_mode(parse_access_mode(&cfg.access_mode));
        if let Some(raw_json) = load_secret(SECRET_HOST_PW_HASH) {
            if let Ok(parsed) = serde_json::from_str::<HostPasswordHash>(&raw_json) {
                self.gate.set_password_hash(Some(parsed));
            }
        } else {
            self.gate.set_password_hash(None);
        }
        let guard_opt = self.engine.lock().unwrap().as_ref().map(|e| {
            e.host_runtime.set_alias(cfg.device_alias.clone());
            e.host_runtime
                .set_allowed_dirs(cfg.allowed_dirs.iter().map(PathBuf::from).collect());
            e.discovery.update_local_status(|st| {
                st.alias = cfg.device_alias.clone();
                st.host_enabled = cfg.host_enabled && !cfg.host_locked;
                st.access_mode = parse_access_hint(&cfg.access_mode);
                st.agent_summary = e.host_runtime.sessions.agent_summary();
            });
            e.host_runtime.guard.clone()
        });
        if cfg.host_locked {
            if let Some(g) = guard_opt {
                g.lock_and_disconnect_all();
            }
        }
    }

    pub fn trigger_ping(&self) {
        if let Some(eng) = self.engine.lock().unwrap().as_ref() {
            eng.discovery.trigger_ping();
        }
    }

    #[allow(dead_code)]
    pub fn active_guests(&self) -> Vec<ActiveGuest> {
        self.engine
            .lock()
            .unwrap()
            .as_ref()
            .map(|e| e.host_runtime.guard.active_guests())
            .unwrap_or_default()
    }

    pub fn lock_and_disconnect_all(&self) {
        if let Some(eng) = self.engine.lock().unwrap().as_ref() {
            eng.host_runtime.guard.lock_and_disconnect_all();
        } else {
            self.gate.set_locked(true);
        }
    }

    pub fn connect_and_enter(
        self: &Arc<Self>,
        peer: PeerSummary,
        password: Option<String>,
        allow_tofu_fallback: bool,
    ) {
        let me = self.clone();
        self.rt.spawn(async move {
            let (node, relay_url) = {
                let g = me.engine.lock().unwrap();
                let Some(eng) = g.as_ref() else {
                    let _ = me
                        .event_tx
                        .try_send(RemoteUiEvent::ConnectError(t("remote.err_not_connected").into()));
                    return;
                };
                (eng.node.clone(), eng.relay_url.clone())
            };

            let direct_addrs: Vec<SocketAddr> = peer
                .direct_addrs
                .iter()
                .filter_map(|s| s.parse().ok())
                .collect();
            let saved_pw = password.or_else(|| load_secret(&peer_pw_secret_key(&peer.peer_id)));
            let auth = OutboundAuth {
                client_alias: config::get().remote.device_alias.clone(),
                client_os: current_os_tag().into(),
                client_version: env!("CARGO_PKG_VERSION").into(),
                password: saved_pw.clone(),
                allow_tofu_fallback,
                tofu_note: format!("ShellAX ({})", current_os_tag()),
            };

            let conn = match me
                .pool
                .get_or_connect(
                    &node,
                    peer.peer_id,
                    relay_url.as_deref(),
                    &direct_addrs,
                    &auth,
                )
                .await
            {
                Ok(c) => c,
                Err(e) => {
                    let msg = format!("{e:#}");
                    if peer.access_mode != AccessModeHint::TofuOnly
                        && (msg.contains("password")
                            || msg.contains("TOFU")
                            || msg.contains("denied"))
                    {
                        let _ = me.event_tx.try_send(RemoteUiEvent::PasswordPrompt {
                            peer,
                            error: saved_pw.map(|_| msg),
                        });
                    } else {
                        let _ = me.event_tx.try_send(RemoteUiEvent::ConnectError(msg));
                    }
                    return;
                }
            };

            let tele = conn.telemetry();
            let path_kind = if tele.is_direct { "direct" } else { "relay" }.to_string();

            let mut capabilities = None;
            let mut running_agents = Vec::new();
            let mut history_sessions = Vec::new();
            let mut pending_approvals = Vec::new();
            let mut workspace = RemoteWorkspaceSnapshot::default();
            if let Ok(rpc_stream) = conn.open_stream(StreamKind::AgentRpc, "{}").await {
                let rpc = rpc_client_from_bi(rpc_stream);
                capabilities = rpc.capabilities().await.ok();
                if let Ok((_, sessions)) = rpc.list_running_sessions().await {
                    running_agents = sessions;
                }
                if let Ok(hist) = rpc.scan_history().await {
                    history_sessions = hist;
                }
                if let Ok(ap) = rpc.pending_approvals().await {
                    pending_approvals = ap;
                }
                workspace = rpc.workspace_snapshot().await.unwrap_or_default();
                me.rpc_clients.lock().await.insert(peer.peer_id, rpc);
            }

            let open_shell_if_idle = running_agents.is_empty() && history_sessions.is_empty();
            let ctx = RemoteSessionCtx {
                peer_id: peer.peer_id.to_hex(),
                short_id: peer.short_id.to_string(),
                alias: peer.alias.clone(),
                os: os_kind_str(peer.os).into(),
                arch: peer.arch.clone(),
                path_kind,
                rtt_ms: tele.rtt_ms,
                connected: true,
                running_agents,
                history_sessions,
                pending_approvals,
                capabilities,
                workspace,
            };
            let _ = me.event_tx.try_send(RemoteUiEvent::EnteredPeer {
                ctx,
                open_shell_if_idle,
            });
        });
    }

    pub fn refresh_remote_context(self: &Arc<Self>, peer_hex: String) {
        let me = self.clone();
        self.rt.spawn(async move {
            let Ok(peer_id) = PeerId::from_hex(&peer_hex) else {
                return;
            };
            let rpc = me.rpc_clients.lock().await.get(&peer_id).cloned();
            let conn = me.pool.get_live(&peer_id).await;
            let (rtt_ms, path_kind) = match conn {
                Some(c) => {
                    let t = c.telemetry();
                    (
                        t.rtt_ms,
                        if t.is_direct { "direct" } else { "relay" }.to_string(),
                    )
                }
                None => (None, "relay".into()),
            };
            if let Some(client) = rpc {
                if let Ok((_, sessions)) = client.list_running_sessions().await {
                    let history_sessions = client.scan_history().await.unwrap_or_default();
                    let pending_approvals = client.pending_approvals().await.unwrap_or_default();
                    let workspace = client.workspace_snapshot().await.ok();
                    let _ = me.event_tx.try_send(RemoteUiEvent::RemoteSessionsUpdated {
                        peer_id: peer_hex,
                        running_agents: sessions,
                        history_sessions,
                        pending_approvals,
                        rtt_ms,
                        path_kind,
                        workspace,
                    });
                }
            }
        });
    }

    pub fn fetch_context_breakdown(
        self: &Arc<Self>,
        peer_hex: String,
        agent_id: String,
        session_id: String,
    ) {
        let me = self.clone();
        self.rt.spawn(async move {
            let Ok(peer_id) = PeerId::from_hex(&peer_hex) else {
                return;
            };
            let rpc = me.rpc_clients.lock().await.get(&peer_id).cloned();
            let breakdown = if let Some(client) = rpc {
                client
                    .context_breakdown(&agent_id, &session_id)
                    .await
                    .ok()
                    .filter(|v| !v.is_null())
                    .and_then(|v| {
                        serde_json::from_value::<ssh_term_proto::agent_history::ContextBreakdown>(v)
                            .ok()
                    })
            } else {
                None
            };
            let _ = me
                .event_tx
                .try_send(RemoteUiEvent::RemoteContextBreakdownLoaded {
                    peer_id: peer_hex,
                    session_id,
                    breakdown,
                });
        });
    }

    pub fn launch_remote_agent(
        self: &Arc<Self>,
        peer_hex: String,
        agent_id: Option<String>,
        cwd: Option<String>,
        title: Option<String>,
        cols: u16,
        rows: u16,
    ) {
        let me = self.clone();
        self.rt.spawn(async move {
            let Ok(peer_id) = PeerId::from_hex(&peer_hex) else {
                return;
            };
            let rpc = me.rpc_clients.lock().await.get(&peer_id).cloned();
            let Some(client) = rpc else {
                let _ = me
                    .event_tx
                    .try_send(RemoteUiEvent::ConnectError(t("remote.err_not_connected").into()));
                return;
            };
            let res = client
                .launch_agent(shellax_host::agent_rpc::LaunchAgentParams {
                    agent_id,
                    program: None,
                    args: Vec::new(),
                    cwd: cwd.clone(),
                    title: title.clone(),
                    cols: Some(cols.max(10)),
                    rows: Some(rows.max(3)),
                    defer_start: true,
                })
                .await;
            match res {
                Ok(session) => {
                    let _ = me.event_tx.try_send(RemoteUiEvent::RemoteAgentLaunched {
                        peer_id: peer_hex,
                        session,
                        orig_session_id: None,
                        title,
                        cwd,
                        branch: None,
                    });
                }
                Err(e) => {
                    let _ = me
                        .event_tx
                        .try_send(RemoteUiEvent::ConnectError(format!("{e:#}")));
                }
            }
        });
    }

    pub fn resume_remote_session(
        self: &Arc<Self>,
        peer_hex: String,
        agent_id: String,
        session_id: String,
        cwd: Option<String>,
        title: Option<String>,
        branch: Option<String>,
        cols: u16,
        rows: u16,
    ) {
        let me = self.clone();
        self.rt.spawn(async move {
            let Ok(peer_id) = PeerId::from_hex(&peer_hex) else {
                return;
            };
            let rpc = me.rpc_clients.lock().await.get(&peer_id).cloned();
            let Some(client) = rpc else {
                let _ = me
                    .event_tx
                    .try_send(RemoteUiEvent::ConnectError(t("remote.err_not_connected").into()));
                return;
            };
            match client
                .resume_agent(ResumeAgentParams {
                    agent_id,
                    session_id: session_id.clone(),
                    cwd: cwd.clone(),
                    title: title.clone(),
                    cols: Some(cols.max(10)),
                    rows: Some(rows.max(3)),
                    defer_start: true,
                })
                .await
            {
                Ok(session) => {
                    let _ = me.event_tx.try_send(RemoteUiEvent::RemoteAgentLaunched {
                        peer_id: peer_hex,
                        session,
                        orig_session_id: Some(session_id),
                        title,
                        cwd,
                        branch,
                    });
                }
                Err(e) => {
                    let _ = me
                        .event_tx
                        .try_send(RemoteUiEvent::ConnectError(format!("{e:#}")));
                }
            }
        });
    }

    pub fn resolve_remote_approval(
        self: &Arc<Self>,
        peer_hex: String,
        approval_id: u64,
        decision: ApprovalDecisionWire,
    ) {
        let me = self.clone();
        self.rt.spawn(async move {
            let Ok(peer_id) = PeerId::from_hex(&peer_hex) else {
                return;
            };
            let rpc = me.rpc_clients.lock().await.get(&peer_id).cloned();
            let Some(client) = rpc else {
                return;
            };
            if client.resolve_approval(approval_id, decision).await.is_ok() {
                let _ = me.event_tx.try_send(RemoteUiEvent::ApprovalResolved {
                    peer_id: peer_hex,
                    approval_id,
                });
            }
        });
    }
}

pub fn peer_pw_secret_key(peer_id: &PeerId) -> String {
    format!("remote:peer_pw:{}", peer_id.to_hex())
}

pub fn save_secret(name: &str, value: &str) {
    if let Some(s) = SECRETS.get() {
        let _ = s.set(name, value);
    }
}

pub fn load_secret(name: &str) -> Option<String> {
    SECRETS.get().and_then(|s| s.get(name)).map(|(v, _)| v)
}

pub fn delete_secret(name: &str) {
    if let Some(s) = SECRETS.get() {
        s.delete(name);
    }
}

fn load_or_create_node_secret() -> [u8; 32] {
    if let Some(hex_str) = load_secret(SECRET_NODE_KEY_HEX) {
        if let Ok(bytes) = hex::decode(hex_str.trim()) {
            if bytes.len() == 32 {
                let mut out = [0u8; 32];
                out.copy_from_slice(&bytes);
                return out;
            }
        }
    }
    let mut out = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut out);
    save_secret(SECRET_NODE_KEY_HEX, &hex::encode(out));
    out
}

pub fn build_server_uri(cfg: &config::RemoteConfig, server_key: &str) -> Result<ServerUri> {
    let raw = cfg.server_url.trim().trim_end_matches('/');
    let no_scheme = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or(raw);
    let (host, port) = if let Some(v6) = no_scheme.strip_prefix('[') {
        let (h, tail) = v6
            .split_once(']')
            .ok_or_else(|| anyhow!("invalid IPv6 server URL"))?;
        let p = tail
            .strip_prefix(':')
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(443);
        (h.to_string(), p)
    } else if let Some((h, p)) = no_scheme.rsplit_once(':') {
        (h.to_string(), p.parse::<u16>().unwrap_or(443))
    } else {
        (no_scheme.to_string(), 443)
    };
    let tls_mode = if cfg.tls_mode.eq_ignore_ascii_case("ca")
        || cfg.tls_mode.eq_ignore_ascii_case("webpki")
    {
        TlsMode::Ca
    } else {
        TlsMode::Pin
    };
    let cert_pin_sha256 = match cfg.cert_pin_sha256.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(pin_str) => Some(decode_pin_32(pin_str)?),
        None => None,
    };
    Ok(ServerUri {
        host,
        port,
        server_key: server_key.to_string(),
        cert_pin_sha256,
        udp_port: cfg.udp_port,
        tls_mode,
    })
}

fn decode_pin_32(s: &str) -> Result<[u8; 32]> {
    let clean = s.strip_prefix("sha256:").unwrap_or(s).trim();
    if let Ok(b) = URL_SAFE_NO_PAD.decode(clean) {
        if b.len() == 32 {
            let mut out = [0u8; 32];
            out.copy_from_slice(&b);
            return Ok(out);
        }
    }
    if let Ok(b) = hex::decode(clean) {
        if b.len() == 32 {
            let mut out = [0u8; 32];
            out.copy_from_slice(&b);
            return Ok(out);
        }
    }
    anyhow::bail!("invalid certificate pin SHA-256")
}

fn parse_network_mode(s: &str) -> NetworkRouteMode {
    if s == "relay_only" || s == "force_relay" {
        NetworkRouteMode::ForceRelay
    } else if s == "relay_via_proxy" {
        NetworkRouteMode::RelayViaProxy
    } else {
        NetworkRouteMode::Auto
    }
}

fn parse_proxy_config(cfg: &config::RemoteConfig) -> ProxyConfig {
    let mode = match cfg.proxy_mode.as_str() {
        "system" => ProxyMode::System,
        "manual" => ProxyMode::Manual,
        _ => ProxyMode::Direct,
    };
    let manual_url = (!cfg.proxy_url.trim().is_empty()).then(|| cfg.proxy_url.trim().to_string());
    ProxyConfig { mode, manual_url }
}

pub fn parse_access_mode(s: &str) -> RemoteAccessMode {
    match s {
        "password_only" => RemoteAccessMode::PasswordOnly,
        "tofu_only" => RemoteAccessMode::TofuOnly,
        _ => RemoteAccessMode::PasswordAndTofu,
    }
}

fn parse_access_hint(s: &str) -> AccessModeHint {
    match s {
        "password_only" => AccessModeHint::PasswordOnly,
        "tofu_only" => AccessModeHint::TofuOnly,
        _ => AccessModeHint::PasswordAndTofu,
    }
}

fn current_host_os_kind() -> HostOsKind {
    if cfg!(target_os = "macos") {
        HostOsKind::Macos
    } else if cfg!(target_os = "windows") {
        HostOsKind::Windows
    } else if cfg!(target_os = "linux") {
        HostOsKind::Linux
    } else {
        HostOsKind::Unknown
    }
}

fn current_os_tag() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

fn os_kind_str(os: HostOsKind) -> &'static str {
    match os {
        HostOsKind::Macos => "macos",
        HostOsKind::Windows => "windows",
        HostOsKind::Linux => "linux",
        HostOsKind::Unknown => "unknown",
    }
}

pub struct RemotePasswordDialogState {
    pub peer: PeerSummary,
    pub input: Entity<InputState>,
    pub remember: bool,
    pub error: Option<String>,
}

impl Root {
    /// Applies inbound `RemoteUiEvent` messages onto UI state.
    pub(crate) fn handle_remote_event(
        &mut self,
        ev: RemoteUiEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            RemoteUiEvent::ServerState(st) => {
                self.remote_state.server_state = st;
            }
            RemoteUiEvent::PeersUpdated(peers) => {
                self.remote_state.peers = peers;
            }
            RemoteUiEvent::InboundTofu(prompt) => {
                self.remote_state.pending_tofu.push(prompt);
            }
            RemoteUiEvent::GuestsChanged(guests) => {
                self.remote_state.active_guests = guests;
            }
            RemoteUiEvent::EnteredPeer {
                ctx,
                open_shell_if_idle,
            } => {
                self.remote_state.connecting_peer_id = None;
                self.remote_state.last_error = None;
                self.log(
                    "remote.enter_peer",
                    format!(
                        "peer={} alias={} path={} rtt={:?}",
                        ctx.short_id, ctx.alias, ctx.path_kind, ctx.rtt_ms
                    ),
                );
                let has_agents = ctx
                    .running_agents
                    .iter()
                    .any(|s| s.alive && s.agent_kind.is_some())
                    || !ctx.history_sessions.is_empty()
                    || !ctx.pending_approvals.is_empty();
                let next_ctx = TargetContext::Remote(ctx.clone());
                self.switch_context(next_ctx, window, cx);
                if has_agents {
                    self.select_tool(Tool::Agents, window, cx);
                } else if open_shell_if_idle && self.ws_tabs(cx).is_empty() {
                    self.select_tool(Tool::Hosts, window, cx);
                    self.new_tab(crate::Spec::Ssh(ctx.ssh_target()), window, cx);
                } else {
                    self.select_tool(Tool::Hosts, window, cx);
                }
            }
            RemoteUiEvent::PasswordPrompt { peer, error } => {
                self.remote_state.connecting_peer_id = None;
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(t("remote.password_placeholder"))
                        .masked(true)
                });
                self.remote_state.pw_dialog = Some(RemotePasswordDialogState {
                    peer,
                    input,
                    remember: true,
                    error,
                });
            }
            RemoteUiEvent::RemoteSessionsUpdated {
                peer_id,
                running_agents,
                history_sessions,
                pending_approvals,
                rtt_ms,
                path_kind,
                workspace,
            } => {
                let mut updated_active = false;
                if let TargetContext::Remote(cur_ctx) = &mut self.active_context {
                    if cur_ctx.peer_id == peer_id {
                        cur_ctx.running_agents = running_agents;
                        cur_ctx.history_sessions = history_sessions;
                        cur_ctx.pending_approvals = pending_approvals;
                        cur_ctx.rtt_ms = rtt_ms;
                        cur_ctx.path_kind = path_kind;
                        if let Some(ws) = workspace {
                            cur_ctx.workspace = ws;
                        }
                        updated_active = true;
                    }
                }
                if updated_active {
                    self.agent_hub.invalidate_sessions();
                    self.sync_live_agent_sessions(cx);
                    self.refresh_open_context_popover(cx);
                }
            }
            RemoteUiEvent::RemoteContextBreakdownLoaded {
                peer_id,
                session_id,
                breakdown,
            } => {
                if self
                    .active_context
                    .remote()
                    .is_some_and(|rc| rc.peer_id == peer_id)
                {
                    if let Some(ref mut cur_pop) = self.agent_hub.ctx_popover {
                        if cur_pop.session_id.as_deref() == Some(session_id.as_str()) {
                            cur_pop.breakdown = breakdown;
                            cur_pop.loading = false;
                        }
                    }
                }
            }
            RemoteUiEvent::RemoteAgentLaunched {
                peer_id,
                session,
                orig_session_id,
                title,
                cwd,
                branch,
            } => {
                if let Some(cur_ctx) = self.active_context.remote().cloned() {
                    if cur_ctx.peer_id == peer_id {
                        if let TargetContext::Remote(ctx_mut) = &mut self.active_context {
                            if let Some(slot) = ctx_mut
                                .running_agents
                                .iter_mut()
                                .find(|r| r.session_id == session.session_id)
                            {
                                *slot = session.clone();
                            } else {
                                ctx_mut.running_agents.insert(0, session.clone());
                            }
                        }
                        self.open_remote_agent_session_tab(
                            &cur_ctx,
                            &session,
                            orig_session_id,
                            title,
                            cwd,
                            branch,
                            window,
                            cx,
                        );
                    }
                }
            }
            RemoteUiEvent::ApprovalResolved {
                peer_id,
                approval_id,
            } => {
                if let TargetContext::Remote(cur_ctx) = &mut self.active_context {
                    if cur_ctx.peer_id == peer_id {
                        cur_ctx
                            .pending_approvals
                            .retain(|a| a.approval_id != approval_id);
                    }
                }
                self.log(
                    "remote.approval_resolve",
                    format!("peer={peer_id} approval_id={approval_id}"),
                );
            }
            RemoteUiEvent::ConnectError(msg) => {
                self.remote_state.connecting_peer_id = None;
                self.remote_state.last_error = Some(msg.clone());
                self.log("remote.connect_error", msg.clone());
                self.toast(msg, cx);
            }
        }
        cx.notify();
    }

    /// Estimates the primary terminal viewport size in `(cols, rows)` so newly launched
    /// remote agent PTYs spawn at the exact screen dimensions instead of resizing after startup.
    pub(crate) fn preferred_terminal_size(&self, window: &Window, cx: &App) -> (u16, u16) {
        if let Some(tab) = self.tabs.get(self.active) {
            if let Some(sess) = &tab.focused.read(cx).session {
                let sz = sess.size();
                if sz.cols >= 20 && sz.rows >= 8 {
                    return (sz.cols as u16, sz.rows as u16);
                }
            }
        }
        for tab in &self.tabs {
            for pane in tab.layout.leaves() {
                if let Some(sess) = &pane.read(cx).session {
                    let sz = sess.size();
                    if sz.cols >= 20 && sz.rows >= 8 {
                        return (sz.cols as u16, sz.rows as u16);
                    }
                }
            }
        }
        let vp = window.viewport_size();
        let pad = crate::term_pad();
        let activity_w = 48.0f32;
        let sidebar_w = if self.sidebar_visible { 260.0f32 } else { 0.0f32 };
        let chrome_h = 44.0f32;
        let status_h = 28.0f32;
        let content_w = (f32::from(vp.width) - activity_w - sidebar_w - 2.0 * pad).max(320.0);
        let content_h = (f32::from(vp.height) - chrome_h - status_h - 2.0 * pad).max(160.0);
        let ts = window.text_system();
        let fid = ts.resolve_font(&crate::termview::mono_font(false, false));
        let cw = ts
            .advance(fid, px(crate::font_size()), 'M')
            .map(|a| f32::from(a.width))
            .unwrap_or(8.0)
            .max(4.0);
        let lh = crate::line_h().max(8.0);
        let cols = ((content_w / cw).floor() as u16).clamp(80, 300);
        let rows = ((content_h / lh).floor() as u16).clamp(24, 120);
        (cols, rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_remote_agent_session_tab(
        &mut self,
        cur_ctx: &RemoteSessionCtx,
        session: &SessionMeta,
        orig_session_id: Option<String>,
        title: Option<String>,
        cwd: Option<String>,
        branch: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tg = cur_ctx.ssh_target_for_session(Some(session.session_id.clone()));
        let effective_cwd = cwd
            .filter(|s| !s.trim().is_empty())
            .or_else(|| (!session.cwd.trim().is_empty()).then(|| session.cwd.clone()));
        let effective_title = title
            .filter(|s| !crate::termview::is_generic_title(s, None))
            .or_else(|| {
                (!crate::termview::is_generic_title(&session.title, None))
                    .then(|| session.title.clone())
            });
        let Some(agent_kind) = session.agent_kind.clone() else {
            self.select_tool(Tool::Hosts, window, cx);
            self.new_tab(crate::Spec::Ssh(tg), window, cx);
            return;
        };

        let (pref_cols, pref_rows) = self.preferred_terminal_size(window, cx);
        let (init_cols, init_rows) = if pref_cols >= 20 && pref_rows >= 8 {
            (pref_cols, pref_rows)
        } else if session.cols >= 20 && session.rows >= 8 {
            (session.cols, session.rows)
        } else {
            (120, 36)
        };

        let pane = self.open_pane_with(
            crate::Spec::Ssh(tg),
            crate::PaneInit {
                cwd: effective_cwd.clone(),
                init_size: Some(ssh_term_proto::term::Size {
                    cols: init_cols as usize,
                    rows: init_rows as usize,
                }),
                ..Default::default()
            },
            window,
            cx,
        );
        // Only bind `agent_session_id` up-front when resuming a known logical history session
        // (`orig_session_id`). Fresh remote launches leave `agent_session_id = None` so
        // `sync_live_agent_sessions` can bind (and re-bind on `/new` or `/sessions`) to the real
        // remote agent session ID (e.g. OpenCode `ses_...`), while `tg.p2p_session_id` tracks the PTY.
        let bound_sid = orig_session_id;
        let auto_t = effective_title.is_none();
        let tab_name = effective_title
            .as_deref()
            .map(|t| t.chars().take(28).collect::<String>())
            .filter(|s| !s.is_empty());
        let cwd_for_pane = effective_cwd.clone();
        pane.update(cx, |v, _| {
            v.ws = Some(Tool::Agents);
            v.agent_session_id = bound_sid;
            v.auto_title = auto_t;
            v.agent_started_unix = ssh_term_proto::agent_history::now_unix_secs();
            v.set_launched_agent(&agent_kind);
            if v.initial_cwd.is_none() {
                v.initial_cwd = cwd_for_pane;
            }
        });
        let task_meta = effective_cwd.as_ref().map(|d| ssh_term_proto::session_store::TaskMeta {
            id: ssh_term_proto::session_store::uuid_like(),
            name: tab_name
                .clone()
                .unwrap_or_else(|| ssh_term_proto::agent::display_name(&agent_kind).to_string()),
            repo: PathBuf::from(d),
            worktree: None,
            branch,
            base: None,
            agent: agent_kind.clone(),
            created: ssh_term_proto::agent_history::now_unix_secs(),
            state: ssh_term_proto::session_store::TaskState::Active,
        });
        let fh = pane.read(cx).focus.clone();
        self.tool = Tool::Agents;
        self.set_agent_session_open_for(Some(cur_ctx.peer_id.clone()), true);
        let _ = config::update(|s| s.sidebar.tool = Tool::Agents.id().into());
        self.tabs.push(crate::Tab {
            layout: ssh_term_proto::layout::Node::Leaf(pane.clone()),
            focused: pane.clone(),
            name: tab_name,
            task: task_meta,
            zoomed: None,
            context_peer: Some(cur_ctx.peer_id.clone()),
        });
        self.active = self.tabs.len() - 1;
        if !self.sidebar_visible {
            self.toggle_sidebar(cx);
        }
        self.leave_settings();
        self.overlay = crate::Overlay::None;
        window.focus(&fh, cx);
        cx.notify();
    }

    fn toggle_remote_context_menu(&mut self, cx: &mut Context<Self>) {
        let recently_closed = self
            .remote_state
            .context_menu_closed_at
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(250));
        if self.remote_state.context_menu_open || recently_closed {
            self.remote_state.context_menu_open = false;
            self.remote_state.context_menu_closed_at = None;
        } else {
            self.remote_state.context_menu_open = true;
        }
        cx.notify();
    }

    pub(crate) fn render_remote_context_popover(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.remote_state.context_menu_open {
            return None;
        }
        let ctx = self.active_context.remote()?;
        let th = cur();
        let peers = self.remote_state.peers.clone();
        let local_id = self.remote_rt.as_ref().map(|r| r.local_peer_id);
        let is_direct = ctx.path_kind == "direct";
        let dot_color = if is_direct {
            c(th.success)
        } else {
            c(th.warning)
        };
        let path_lbl = if is_direct {
            t("remote.path_direct")
        } else {
            t("remote.path_relay")
        };
        let rtt_lbl = ctx
            .rtt_ms
            .map(|ms| format!(" {ms}ms"))
            .unwrap_or_default();
        let os_lbl = match ctx.os.to_ascii_lowercase().as_str() {
            "macos" => "macOS",
            "windows" => "Windows",
            "linux" => "Linux",
            _ => ctx.os.as_str(),
        };
        let peer_id_refresh = ctx.peer_id.clone();
        let other_peers: Vec<_> = peers
            .into_iter()
            .filter(|p| {
                Some(p.peer_id) != local_id
                    && p.host_enabled
                    && p.peer_id.to_hex() != ctx.peer_id
            })
            .collect();
        let pos = self
            .remote_state
            .context_menu_anchor
            .get()
            .map(|b| gpui::point(b.left(), b.bottom() + px(6.)))
            .unwrap_or_else(|| gpui::point(px(ui::EDGE_MARGIN), px(crate::chrome::TAB_H + 6.)));

        let header = div()
            .px(px(10.))
            .py(px(8.))
            .rounded(px(ui::R_MD))
            .bg(crate::theme::sub_bg())
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(ui::SP_2))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .flex_1()
                            .min_w_0()
                            .child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(dot_color))
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c(th.text))
                                    .child(ctx.alias.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .child(ui::tag(format!("{path_lbl}{rtt_lbl}"), dot_color)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_size(px(ui::fs_caption()))
                    .text_color(c(th.subtext))
                    .child(format!("{os_lbl} · {}", ctx.arch))
                    .child("·")
                    .child(
                        div()
                            .font_family(ui::mono_family())
                            .text_color(c(th.overlay1))
                            .child(ctx.short_id.clone()),
                    ),
            );

        let pop = ui::popover()
            .id("remote-ctx-menu")
            .occlude()
            .w(px(276.))
            .p(px(5.))
            .flex()
            .flex_col()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.remote_state.context_menu_open = false;
                this.remote_state.context_menu_closed_at = Some(std::time::Instant::now());
                cx.notify();
            }))
            .child(header)
            .when(!other_peers.is_empty(), |menu| {
                menu.child(ui::menu_sep())
                    .child(ui::menu_label(t("remote.switch_device")))
                    .child(
                        div()
                            .id("remote-ctx-peers")
                            .max_h(px(168.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .children(other_peers.into_iter().enumerate().map(|(idx, p)| {
                                let alias = p.alias.clone();
                                let short_id = p.short_id.to_string();
                                let peer_c = p.clone();
                                div()
                                    .id(("remote-ctx-sw-item", idx))
                                    .h(px(ui::H_DEFAULT))
                                    .px(px(10.))
                                    .rounded(px(ui::R_MD))
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(crate::theme::menu_sel_bg()))
                                    .active(|s| s.opacity(0.85))
                                    .child(icon(IconName::Monitor, ui::IC_SM, c(th.overlay1)))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .text_size(px(ui::fs_body()))
                                            .text_color(c(th.text))
                                            .child(alias),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(ui::fs_caption()))
                                            .font_family(ui::mono_family())
                                            .text_color(c(th.overlay1))
                                            .child(short_id),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remote_state.context_menu_open = false;
                                        this.remote_state.context_menu_closed_at = None;
                                        this.begin_enter_peer(peer_c.clone(), cx);
                                    }))
                            })),
                    )
            })
            .child(ui::menu_sep())
            .child(
                ui::menu_item(
                    "remote-menu-refresh",
                    Some(IconName::RefreshCw),
                    t("remote.refresh_data"),
                    true,
                    false,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.remote_state.context_menu_open = false;
                    this.remote_state.context_menu_closed_at = None;
                    if let Some(rt) = &this.remote_rt {
                        rt.refresh_remote_context(peer_id_refresh.clone());
                    }
                    cx.notify();
                })),
            )
            .child(
                ui::menu_item(
                    "remote-menu-hub",
                    Some(IconName::Globe),
                    t("remote.open_hub"),
                    true,
                    false,
                )
                .on_click(cx.listener(|this, _, w, cx| {
                    this.remote_state.context_menu_open = false;
                    this.remote_state.context_menu_closed_at = None;
                    this.select_tool(Tool::Remote, w, cx);
                })),
            )
            .child(ui::menu_sep())
            .child(
                ui::menu_item(
                    "remote-menu-local",
                    Some(IconName::Undo2),
                    t("remote.back_to_local"),
                    true,
                    false,
                )
                .on_click(cx.listener(|this, _, w, cx| {
                    this.remote_state.context_menu_open = false;
                    this.remote_state.context_menu_closed_at = None;
                    this.switch_context(TargetContext::Local, w, cx);
                })),
            );

        Some(
            gpui::deferred(
                gpui::anchored()
                    .anchor(gpui::Anchor::TopLeft)
                    .position(pos)
                    .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                    .child(crate::chrome::pop_in("remote-ctx-pop", pop)),
            )
            .with_priority(10)
            .into_any_element(),
        )
    }

    /// Top-left logo-slot remote switcher shown inside the sidebar titlebar header when expanded.
    pub(crate) fn render_remote_logo_switcher(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ctx = self.active_context.remote()?.clone();
        let th = cur();
        let dot_color = if ctx.path_kind == "direct" {
            c(th.success)
        } else {
            c(th.warning)
        };
        let rtt_lbl = ctx.rtt_ms.map(|ms| format!("{ms}ms"));
        let switcher_open = self.remote_state.context_menu_open;
        let anchor_rec = self.remote_state.context_menu_anchor.clone();

        let pill = div()
            .id("remote-logo-pill")
            .w_full()
            .min_w_0()
            .h(px(ui::H_COMPACT))
            .px(px(ui::SP_2))
            .rounded(px(ui::R_MD))
            .flex()
            .items_center()
            .gap(px(5.))
            .cursor_pointer()
            .hover(|s| s.bg(hover_bg()))
            .when(switcher_open, |d| d.bg(hover_bg()))
            .tooltip(ui::tip(tf("remote.pill_label", &[("alias", &ctx.alias)])))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                this.toggle_remote_context_menu(cx);
            }))
            .child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(dot_color))
            .child(icon(IconName::Globe, ui::IC_SM, c(th.accent)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(ui::fs_body()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c(th.text))
                    .child(ctx.alias.clone()),
            )
            .when_some(rtt_lbl, |d, rtt| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(ui::fs_caption()))
                        .text_color(c(th.overlay1))
                        .whitespace_nowrap()
                        .child(rtt),
                )
            })
            .child(icon(
                if switcher_open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                },
                ui::IC_XS,
                c(th.overlay1),
            ));

        let pill_wrap = div()
            .flex_1()
            .min_w_0()
            .on_children_prepainted(move |bounds, _, _| {
                if let Some(b) = bounds.first().copied() {
                    anchor_rec.set(Some(b));
                }
            })
            .child(pill);

        let back_btn = ui::icon_button(
            "remote-logo-back-local",
            IconName::Undo2,
            ui::IconBtn::Sm,
            t("remote.back_to_local"),
        )
        .flex_shrink_0()
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|this, _, w, cx| {
            this.remote_state.context_menu_open = false;
            this.remote_state.context_menu_closed_at = None;
            this.switch_context(TargetContext::Local, w, cx);
        }));

        Some(
            div()
                .flex_1()
                .min_w_0()
                .pl(px(ui::SP_2))
                .pr(px(ui::SP_2))
                .flex()
                .items_center()
                .gap(px(ui::SP_1))
                .child(pill_wrap)
                .child(back_btn)
                .into_any_element(),
        )
    }

    /// Fallback compact titlebar remote context badge shown in tabbar when sidebar header is hidden.
    pub(crate) fn render_remote_context_pill(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ctx = self.active_context.remote()?.clone();
        let th = cur();
        let path_lbl = if ctx.path_kind == "direct" {
            t("remote.path_direct")
        } else {
            t("remote.path_relay")
        };
        let rtt_lbl = ctx
            .rtt_ms
            .map(|ms| format!(" {ms}ms"))
            .unwrap_or_default();
        let dot_color = if ctx.path_kind == "direct" {
            c(th.success)
        } else {
            c(th.warning)
        };
        let switcher_open = self.remote_state.context_menu_open;
        let anchor_rec = self.remote_state.context_menu_anchor.clone();

        let pill = div()
            .id("remote-ctx-pill")
            .h(px(ui::H_COMPACT))
            .px(px(ui::SP_2))
            .rounded(px(ui::R_MD))
            .flex()
            .items_center()
            .gap(px(6.))
            .cursor_pointer()
            .hover(|s| s.bg(hover_bg()))
            .when(switcher_open, |d| d.bg(hover_bg()))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                this.toggle_remote_context_menu(cx);
            }))
            .child(div().size(px(6.)).rounded_full().bg(dot_color))
            .child(icon(IconName::Globe, ui::IC_SM, c(th.accent)))
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c(th.text))
                    .whitespace_nowrap()
                    .child(ctx.alias.clone()),
            )
            .child(
                div()
                    .text_size(px(ui::fs_caption()))
                    .text_color(c(th.overlay1))
                    .whitespace_nowrap()
                    .child(format!("{path_lbl}{rtt_lbl}")),
            )
            .child(icon(
                if switcher_open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                },
                ui::IC_XS,
                c(th.overlay1),
            ));

        let pill_wrap = div()
            .flex_shrink_0()
            .mr(px(ui::SP_1))
            .on_children_prepainted(move |bounds, _, _| {
                if let Some(b) = bounds.first().copied() {
                    anchor_rec.set(Some(b));
                }
            })
            .child(pill);

        let back_btn = ui::icon_button(
            "remote-ctx-back-local",
            IconName::Undo2,
            ui::IconBtn::Sm,
            t("remote.back_to_local"),
        )
        .mr(px(ui::SP_2))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|this, _, w, cx| {
            this.remote_state.context_menu_open = false;
            this.remote_state.context_menu_closed_at = None;
            this.switch_context(TargetContext::Local, w, cx);
        }));

        Some(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .child(pill_wrap)
                .child(back_btn)
                .into_any_element(),
        )
    }

    pub(crate) fn begin_enter_peer(&mut self, peer: PeerSummary, cx: &mut Context<Self>) {
        if let Some(rt) = &self.remote_rt {
            self.remote_state.connecting_peer_id = Some(peer.peer_id.to_hex());
            self.remote_state.last_error = None;
            rt.connect_and_enter(peer, None, true);
            cx.notify();
        }
    }

    /// Renders optional remote password dialog or inbound TOFU confirmation prompt overlays.
    pub(crate) fn render_remote_overlays(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let th = cur();
        if let Some(pw_dlg) = &self.remote_state.pw_dialog {
            let alias = pw_dlg.peer.alias.clone();
            let short = pw_dlg.peer.short_id.to_string();
            let allow_tofu = pw_dlg.peer.access_mode != AccessModeHint::PasswordOnly;
            let remember = pw_dlg.remember;
            let err = pw_dlg.error.clone();
            let input_ent = pw_dlg.input.clone();

            let card = ui::card(420.)
                .child(ui::dialog_header(
                    Some(IconName::KeyRound),
                    c(th.accent),
                    t("remote.auth_title"),
                    None,
                    Some(ui::dialog_close("remote-pw-close", {
                        let ent = cx.entity();
                        move |_, cx| {
                            let _ = ent.update(cx, |this, cx| {
                                this.remote_state.pw_dialog = None;
                                cx.notify();
                            });
                        }
                    })),
                ))
                .child(
                    ui::dialog_body("remote-pw-body")
                        .child(
                            div()
                                .text_size(px(ui::fs_body()))
                                .text_color(c(th.subtext))
                                .child(tf(
                                    "remote.auth_subtitle",
                                    &[("alias", &alias), ("id", &short)],
                                )),
                        )
                        .when_some(err, |d, msg| {
                            d.child(ui::notice(crate::ui::Notice::Error, msg))
                        })
                        .child(ui::text_field(&input_ent, false))
                        .child(
                            div()
                                .id("remote-pw-rem")
                                .flex()
                                .items_center()
                                .gap(px(ui::SP_2))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(d) = &mut this.remote_state.pw_dialog {
                                        d.remember = !d.remember;
                                        cx.notify();
                                    }
                                }))
                                .child(icon(
                                    if remember {
                                        IconName::CircleCheck
                                    } else {
                                        IconName::Circle
                                    },
                                    ui::IC_SM,
                                    c(if remember { th.accent } else { th.overlay1 }),
                                ))
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .text_color(c(th.subtext))
                                        .child(t("remote.remember_password")),
                                ),
                        ),
                )
                .child(ui::dialog_footer(
                    allow_tofu.then(|| {
                        ui::button_sm("remote-pw-tofu", t("remote.request_tofu"), 0)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let (Some(dlg), Some(rt)) =
                                    (this.remote_state.pw_dialog.take(), this.remote_rt.as_ref())
                                {
                                    this.remote_state.connecting_peer_id =
                                        Some(dlg.peer.peer_id.to_hex());
                                    rt.connect_and_enter(dlg.peer, None, true);
                                    cx.notify();
                                }
                            }))
                            .into_any_element()
                    }),
                    vec![
                        ui::button("remote-pw-cancel", t("ui.cancel"), 0)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.remote_state.pw_dialog = None;
                                cx.notify();
                            }))
                            .into_any_element(),
                        ui::button("remote-pw-ok", t("remote.connect_now"), 1)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let (Some(dlg), Some(rt)) =
                                    (this.remote_state.pw_dialog.take(), this.remote_rt.as_ref())
                                {
                                    let pw = dlg.input.read(cx).value().to_string();
                                    if dlg.remember && !pw.is_empty() {
                                        save_secret(&peer_pw_secret_key(&dlg.peer.peer_id), &pw);
                                    }
                                    this.remote_state.connecting_peer_id =
                                        Some(dlg.peer.peer_id.to_hex());
                                    rt.connect_and_enter(dlg.peer, Some(pw), false);
                                    cx.notify();
                                }
                            }))
                            .into_any_element(),
                    ],
                ));
            return Some(ui::modal(card).into_any_element());
        }

        if let Some(prompt) = self.remote_state.pending_tofu.first() {
            let alias = prompt.alias.clone();
            let short = prompt.short_id.clone();
            let os = prompt.os.clone();
            let card = ui::card(440.)
                .child(ui::dialog_header(
                    Some(IconName::ShieldAlert),
                    c(th.warning),
                    t("remote.tofu_title"),
                    None,
                    Some(ui::dialog_close("remote-tofu-close", {
                        let ent = cx.entity();
                        move |_, cx| {
                            let _ = ent.update(cx, |this, cx| {
                                if !this.remote_state.pending_tofu.is_empty() {
                                    let p = this.remote_state.pending_tofu.remove(0);
                                    let _ = p.reply.send(TofuDecision::Deny);
                                    cx.notify();
                                }
                            });
                        }
                    })),
                ))
                .child(
                    ui::dialog_body("remote-tofu-body")
                        .child(
                            div()
                                .text_size(px(ui::fs_body()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(th.text))
                                .child(tf(
                                    "remote.tofu_desc",
                                    &[("alias", &alias), ("os", &os), ("id", &short)],
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.subtext))
                                .child(t("remote.tofu_warn")),
                        ),
                )
                .child(ui::dialog_footer(
                    Some(
                        ui::button("remote-tofu-deny", t("remote.tofu_deny"), 2)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.remote_state.pending_tofu.is_empty() {
                                    let p = this.remote_state.pending_tofu.remove(0);
                                    this.log("remote.tofu_decision", format!("peer={} decision=deny", p.short_id));
                                    let _ = p.reply.send(TofuDecision::Deny);
                                    cx.notify();
                                }
                            }))
                            .into_any_element(),
                    ),
                    vec![
                        ui::button("remote-tofu-once", t("remote.tofu_allow_once"), 0)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.remote_state.pending_tofu.is_empty() {
                                    let p = this.remote_state.pending_tofu.remove(0);
                                    this.log("remote.tofu_decision", format!("peer={} decision=allow_once", p.short_id));
                                    let _ = p.reply.send(TofuDecision::AllowOnce);
                                    cx.notify();
                                }
                            }))
                            .into_any_element(),
                        ui::button("remote-tofu-forever", t("remote.tofu_trust_forever"), 1)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.remote_state.pending_tofu.is_empty() {
                                    let p = this.remote_state.pending_tofu.remove(0);
                                    this.log("remote.tofu_decision", format!("peer={} decision=trust_forever", p.short_id));
                                    let _ = p.reply.send(TofuDecision::TrustForever);
                                    cx.notify();
                                }
                            }))
                            .into_any_element(),
                    ],
                ));
            return Some(ui::modal(card).into_any_element());
        }

        None
    }

    pub(crate) fn toggle_remote_host_from_tray(&mut self, cx: &mut Context<Self>) {
        let mut cur_cfg = config::get().remote.clone();
        if !cur_cfg.enabled || cur_cfg.server_url.is_empty() {
            self.tool = Tool::Remote;
            self.toast(t("remote.configure_first").into(), cx);
            cx.notify();
            return;
        }
        cur_cfg.host_enabled = !cur_cfg.host_enabled;
        if cur_cfg.host_enabled {
            cur_cfg.host_locked = false;
        }
        let cfg_clone = cur_cfg.clone();
        self.log(
            "remote.host_toggle",
            format!("host_enabled={}", cur_cfg.host_enabled),
        );
        self.report(config::update(|s| s.remote = cur_cfg), cx);
        if let Some(rt) = &self.remote_rt {
            rt.apply_host_policy(&cfg_clone);
        }
        cx.notify();
    }

    pub(crate) fn lock_remote_host_from_tray(&mut self, cx: &mut Context<Self>) {
        if let Some(rt) = &self.remote_rt {
            rt.lock_and_disconnect_all();
        }
        self.log("remote.host_lock", "locked by local user");
        self.report(
            config::update(|s| {
                s.remote.host_locked = true;
            }),
            cx,
        );
        self.toast(t("remote.locked_notice").into(), cx);
        cx.notify();
    }

    /// Unused helper kept available for Wave 3 context-aware audit integration.
    #[allow(dead_code)]
    pub(crate) fn trusted_peers_snapshot(&self) -> Vec<TrustedPeerRecord> {
        self.remote_rt
            .as_ref()
            .map(|r| r.gate.trusted_peers())
            .unwrap_or_default()
    }
}

#[allow(dead_code)]
fn _duration_zero() -> Duration {
    Duration::from_secs(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssh_term_proto::assets::{DbConn, DbKind, DockerEndpoint, RedisConn};
    use ssh_term_proto::hosts::HostEntry;

    #[test]
    fn build_workspace_snapshot_preserves_metadata_without_secrets() {
        let mut s = config::Settings::default();
        s.hosts.push(HostEntry {
            name: "app-srv".into(),
            host: "192.168.1.50".into(),
            user: Some("ubuntu".into()),
            port: Some(22),
            identity_file: Some("~/.ssh/id_secret".into()),
            credential_id: Some("cred-123".into()),
            ..Default::default()
        });
        s.places.push(config::Place {
            name: "api".into(),
            path: "/srv/api".into(),
            host: String::new(),
            group: String::new(),
            icon: None,
            icon_color: None,
        });
        s.db.push(DbConn {
            id: "db-1".into(),
            name: "Main PG".into(),
            kind: DbKind::Postgres,
            host: "127.0.0.1".into(),
            port: Some(5432),
            user: "postgres".into(),
            database: "app".into(),
            ..Default::default()
        });
        s.redis.push(RedisConn {
            id: "rd-1".into(),
            name: "Cache".into(),
            host: "127.0.0.1".into(),
            port: Some(6379),
            db: 2,
            ..Default::default()
        });
        s.docker.push(DockerEndpoint {
            id: "dk-1".into(),
            name: "Local Docker".into(),
            ..Default::default()
        });

        let snap = build_workspace_snapshot(&s);
        assert_eq!(snap.hosts.len(), 1);
        assert_eq!(snap.hosts[0].name, "app-srv");
        assert_eq!(snap.places.len(), 1);
        assert_eq!(snap.db.len(), 1);
        assert_eq!(snap.db[0].kind, "postgres");
        assert_eq!(snap.redis.len(), 1);
        assert_eq!(snap.redis[0].db, 2);
        assert_eq!(snap.docker.len(), 1);
        let serialized = serde_json::to_string(&snap).unwrap();
        assert!(!serialized.contains("id_secret"));
        assert!(!serialized.contains("cred-123"));
    }

    #[test]
    fn history_as_session_metas_converts_entries_and_merges_live_agents() {
        let ctx = RemoteSessionCtx {
            peer_id: "peer-abc".into(),
            short_id: "ABC".into(),
            alias: "office-mac".into(),
            os: "macos".into(),
            arch: "aarch64".into(),
            path_kind: "direct".into(),
            rtt_ms: Some(8),
            connected: true,
            running_agents: vec![
                SessionMeta {
                    session_id: "h-1".into(),
                    title: "Existing".into(),
                    cwd: "/Users/dev/repo".into(),
                    shell: "zsh".into(),
                    agent_kind: Some("claude".into()),
                    orig_session_id: None,
                    agent_state: shellax_host::session_mgr::AgentRunState::Working,
                    created_at_unix: 100,
                    alive: true,
                    exit_code: None,
                    next_offset: 0,
                    cols: 120,
                    rows: 36,
                },
                SessionMeta {
                    session_id: "pty-uuid-1".into(),
                    title: "Resumed History".into(),
                    cwd: "/Users/dev/repo".into(),
                    shell: "claude".into(),
                    agent_kind: Some("claude".into()),
                    orig_session_id: Some("h-1".into()),
                    agent_state: shellax_host::session_mgr::AgentRunState::Working,
                    created_at_unix: 180,
                    alive: true,
                    exit_code: None,
                    next_offset: 0,
                    cols: 120,
                    rows: 36,
                },
                SessionMeta {
                    session_id: "live-only".into(),
                    title: "Fresh Task".into(),
                    cwd: "/Users/dev/api".into(),
                    shell: "zsh".into(),
                    agent_kind: Some("codex".into()),
                    orig_session_id: None,
                    agent_state: shellax_host::session_mgr::AgentRunState::Working,
                    created_at_unix: 200,
                    alive: true,
                    exit_code: None,
                    next_offset: 0,
                    cols: 120,
                    rows: 36,
                },
            ],
            history_sessions: vec![RemoteHistoryEntry {
                agent_id: "claude".into(),
                session_id: "h-1".into(),
                title: "Refactor UI".into(),
                cwd: "/Users/dev/repo".into(),
                model: Some("claude-sonnet".into()),
                updated_at_unix: 150,
                project: String::new(),
                branch: Some("main".into()),
                messages: 9,
                started_at_unix: 90,
                first_prompt: Some("Refactor UI".into()),
                last_prompt: None,
                ctx_used: Some(42_000),
                ctx_window: Some(200_000),
                ctx_reset: false,
                last_speed_tps_x10: None,
                last_output_tokens: None,
                last_turn_ms: None,
                parent_id: None,
            }],
            pending_approvals: vec![],
            capabilities: None,
            workspace: Default::default(),
        };

        let metas = ctx.history_as_session_metas();
        assert_eq!(metas.len(), 2);
        assert_eq!(metas[0].id, "h-1");
        assert_eq!(metas[0].project, "repo");
        assert_eq!(metas[0].branch.as_deref(), Some("main"));
        assert_eq!(metas[0].messages, 9);
        assert_eq!(metas[0].started, 90);
        assert_eq!(metas[1].id, "live-only");
        assert_eq!(metas[1].agent, "codex");
        assert_eq!(metas[1].project, "api");
    }
}
