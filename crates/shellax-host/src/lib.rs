pub mod agent_rpc;
pub mod direct_pty;
pub mod guard;
pub mod session_mgr;
pub mod sftp_server;
pub mod shell_env;
pub mod ssh_server;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use russh::keys::PrivateKey;
use shellax_p2p::auth::{HostAuthGate, TrustedPeerRecord};
use shellax_p2p::node::{P2pNode, PathTelemetry, QuicBiStream, StreamHandler};
use shellax_p2p_proto::peer::PeerId;
use shellax_p2p_proto::signaling::HostCapabilities;
use shellax_p2p_proto::stream::StreamKind;

use crate::agent_rpc::{
    serve_agent_rpc_stream, DefaultWorkbenchProvider, HostWorkbenchProvider,
};
use crate::direct_pty::serve_direct_pty_stream;
use crate::guard::HostGuard;
use crate::session_mgr::SessionManager;
use crate::shell_env::{default_home_dir, shell_names_only};
use crate::ssh_server::{generate_ephemeral_host_key, serve_ssh_stream, HostSshConfig};

/// Aggregates embedded host services (`SessionManager`, `EmbeddedSshHandler`, `EmbeddedSftpHandler`,
/// `AgentRpc`, `HostGuard`) and attaches them to a `P2pNode` accept loop.
pub struct RemoteHostRuntime {
    pub sessions: Arc<SessionManager>,
    pub guard: Arc<HostGuard>,
    pub gate: Arc<HostAuthGate>,
    host_key: PrivateKey,
    alias: RwLock<String>,
    allowed_dirs: RwLock<Vec<PathBuf>>,
    host_caps: RwLock<HostCapabilities>,
    provider: RwLock<Arc<dyn HostWorkbenchProvider>>,
    /// Tracks active ephemeral tokens per remote PeerId when a connection opens.
    active_tokens: Mutex<HashMap<PeerId, String>>,
}

impl RemoteHostRuntime {
    pub fn new(gate: Arc<HostAuthGate>, alias: String, allowed_dirs: Vec<PathBuf>) -> Arc<Self> {
        Self::with_provider(
            gate,
            alias,
            allowed_dirs,
            Arc::new(DefaultWorkbenchProvider::new()),
        )
    }

    pub fn with_provider(
        gate: Arc<HostAuthGate>,
        alias: String,
        allowed_dirs: Vec<PathBuf>,
        provider: Arc<dyn HostWorkbenchProvider>,
    ) -> Arc<Self> {
        let caps = HostCapabilities {
            shells: shell_names_only(),
            has_docker: detect_docker_available(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        };
        gate.set_host_caps(caps.clone());
        Arc::new(Self {
            sessions: SessionManager::new(),
            guard: HostGuard::new(gate.clone()),
            gate,
            host_key: generate_ephemeral_host_key(),
            alias: RwLock::new(alias),
            allowed_dirs: RwLock::new(allowed_dirs),
            host_caps: RwLock::new(caps),
            provider: RwLock::new(provider),
            active_tokens: Mutex::new(HashMap::new()),
        })
    }

    pub fn set_provider(&self, provider: Arc<dyn HostWorkbenchProvider>) {
        *self.provider.write().unwrap() = provider;
    }

    pub fn set_alias(&self, alias: String) {
        *self.alias.write().unwrap() = alias;
    }

    pub fn set_allowed_dirs(&self, dirs: Vec<PathBuf>) {
        *self.allowed_dirs.write().unwrap() = dirs;
    }

    pub fn host_caps(&self) -> HostCapabilities {
        self.host_caps.read().unwrap().clone()
    }

    /// Registers a per-peer ephemeral token minted during `Control` auth so subsequent
    /// `StreamKind::SshTunnel` streams validate against it.
    pub fn set_peer_token(&self, peer_id: PeerId, token: String) {
        self.active_tokens.lock().unwrap().insert(peer_id, token);
    }

    pub fn start_accept_loop(self: &Arc<Self>, node: &P2pNode) -> tokio::task::JoinHandle<()> {
        let me = self.clone();
        let handler: StreamHandler = Arc::new(
            move |kind: StreamKind,
                  meta_json: String,
                  stream: QuicBiStream,
                  rec: TrustedPeerRecord| {
                let me = me.clone();
                tokio::spawn(async move {
                    me.handle_stream(kind, meta_json, stream, rec).await;
                });
            },
        );
        node.spawn_accept_loop(self.gate.clone(), handler)
    }

    async fn handle_stream(
        self: &Arc<Self>,
        kind: StreamKind,
        meta_json: String,
        stream: QuicBiStream,
        rec: TrustedPeerRecord,
    ) {
        if self.guard.is_locked() {
            return;
        }
        let (conn_id, cancel) = self.guard.register_guest(
            rec.peer_id,
            rec.alias.clone(),
            PathTelemetry {
                is_direct: false,
                rtt_ms: None,
            },
        );

        let _ = meta_json;
        let expected_token = if !rec.session_token.is_empty() {
            rec.session_token.clone()
        } else {
            self.active_tokens
                .lock()
                .unwrap()
                .get(&rec.peer_id)
                .cloned()
                .unwrap_or_default()
        };
        if expected_token.is_empty() {
            return;
        }

        match kind {
            StreamKind::SshTunnel => {
                let allowed_dirs = self.allowed_dirs.read().unwrap().clone();
                let cfg = HostSshConfig {
                    expected_token,
                    sessions: self.sessions.clone(),
                    allowed_dirs,
                    guard: self.guard.clone(),
                    allow_shell: rec.allow_shell,
                    allow_sftp: rec.allow_sftp,
                    allow_forward: rec.allow_forward,
                };
                let hk = self.host_key.clone();
                tokio::select! {
                    _ = cancel.notified() => {}
                    res = serve_ssh_stream(stream, hk, cfg) => {
                        if let Err(e) = res {
                            tracing::debug!(?e, "embedded SSH stream closed");
                        }
                    }
                }
            }
            StreamKind::DirectPty if rec.allow_shell => {
                tokio::select! {
                    _ = cancel.notified() => {}
                    res = serve_direct_pty_stream(stream, self.sessions.clone()) => {
                        if let Err(e) = res {
                            tracing::debug!(?e, "DirectPty stream closed");
                        }
                    }
                }
            }
            StreamKind::AgentRpc if rec.allow_agent_rpc => {
                let alias = self.alias.read().unwrap().clone();
                let caps = self.host_caps.read().unwrap().clone();
                let provider = self.provider.read().unwrap().clone();
                tokio::select! {
                    _ = cancel.notified() => {}
                    res = serve_agent_rpc_stream(stream, self.sessions.clone(), provider, alias, caps) => {
                        if let Err(e) = res {
                            tracing::debug!(?e, "agent RPC stream closed");
                        }
                    }
                }
            }
            _ => {}
        }

        self.guard.unregister_guest(conn_id);
    }

    pub fn home_dir() -> PathBuf {
        default_home_dir()
    }
}

fn detect_docker_available() -> bool {
    #[cfg(unix)]
    {
        std::path::Path::new("/var/run/docker.sock").exists()
    }
    #[cfg(windows)]
    {
        false
    }
}
