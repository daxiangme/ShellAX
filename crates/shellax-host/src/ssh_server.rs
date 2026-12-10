use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use rand::RngCore;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::PrivateKey;
use russh::server::{Auth, ChannelOpenHandle, Config, Handler, Msg, Session};
use russh::{Channel, ChannelId, ChannelOpenFailure, Pty};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Mutex};

use crate::guard::HostGuard;
use crate::session_mgr::{CreateSessionOpts, ManagedSession, SessionManager};
use crate::sftp_server::EmbeddedSftpHandler;
use crate::shell_env::capture_login_env;

#[derive(Clone)]
pub struct HostSshConfig {
    pub expected_token: String,
    pub sessions: Arc<SessionManager>,
    pub allowed_dirs: Vec<PathBuf>,
    pub guard: Arc<HostGuard>,
    pub allow_shell: bool,
    pub allow_sftp: bool,
    pub allow_forward: bool,
}

/// Generates an in-memory ephemeral Ed25519 SSH host key (never written to disk).
pub fn generate_ephemeral_host_key() -> PrivateKey {
    let mut seed = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut seed);
    Ed25519Keypair::from_seed(&seed).into()
}

/// Serves an embedded SSH + SFTP + Port-Forwarding session strictly over an already-authenticated
/// QUIC/duplex stream (never binds any OS TCP port).
pub async fn serve_ssh_stream<S>(
    stream: S,
    host_key: PrivateKey,
    cfg: HostSshConfig,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let ssh_cfg = Arc::new(Config {
        inactivity_timeout: None,
        auth_rejection_time: Duration::from_millis(50),
        keys: vec![host_key],
        ..Default::default()
    });
    let handler = EmbeddedSshHandler::new(cfg);
    let running = russh::server::run_stream(ssh_cfg, stream, handler).await?;
    running.await?;
    Ok(())
}

#[derive(Default)]
struct ChannelState {
    channel: Option<Channel<Msg>>,
    term: Option<String>,
    cols: u16,
    rows: u16,
    env: HashMap<String, String>,
    attached: Option<Arc<ManagedSession>>,
    detach_tx: Option<oneshot::Sender<()>>,
}

type ReverseListeners = Arc<Mutex<HashMap<(String, u32), oneshot::Sender<()>>>>;

struct EmbeddedSshHandler {
    cfg: HostSshConfig,
    authed: bool,
    channels: HashMap<ChannelId, ChannelState>,
    reverse_listeners: ReverseListeners,
}

impl EmbeddedSshHandler {
    fn new(cfg: HostSshConfig) -> Self {
        Self {
            cfg,
            authed: false,
            channels: HashMap::new(),
            reverse_listeners: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

fn is_allowed_env_name(name: &str) -> bool {
    matches!(
        name,
        "TERM"
            | "COLORTERM"
            | "LANG"
            | "SHELLAX_SESSION"
            | "SHELLAX_PANE"
            | "SHELLAX_CWD"
            | "SHELLAX_SHELL"
    ) || name.starts_with("LC_")
}

impl Handler for EmbeddedSshHandler {
    type Error = anyhow::Error;

    async fn auth_password(&mut self, _user: &str, password: &str) -> Result<Auth> {
        if self.cfg.guard.is_locked() {
            return Ok(Auth::reject());
        }
        let ok: bool = password
            .as_bytes()
            .ct_eq(self.cfg.expected_token.as_bytes())
            .into();
        if ok {
            self.authed = true;
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<()> {
        if !self.authed {
            reply.reject(ChannelOpenFailure::AdministrativelyProhibited).await;
            return Ok(());
        }
        self.channels.insert(
            channel.id(),
            ChannelState {
                channel: Some(channel),
                cols: 120,
                rows: 36,
                ..Default::default()
            },
        );
        reply.accept().await;
        Ok(())
    }

    async fn env_request(
        &mut self,
        channel: ChannelId,
        variable_name: &str,
        variable_value: &str,
        session: &mut Session,
    ) -> Result<()> {
        if let Some(st) = self.channels.get_mut(&channel) {
            if is_allowed_env_name(variable_name) {
                st.env
                    .insert(variable_name.to_string(), variable_value.to_string());
            }
            session.channel_success(channel)?;
        } else {
            session.channel_failure(channel)?;
        }
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        term: &str,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<()> {
        if !self.cfg.allow_shell {
            session.channel_failure(channel)?;
            return Ok(());
        }
        if let Some(st) = self.channels.get_mut(&channel) {
            st.term = Some(term.to_string());
            st.cols = (col_width as u16).max(1);
            st.rows = (row_height as u16).max(1);
            session.channel_success(channel)?;
        } else {
            session.channel_failure(channel)?;
        }
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        session: &mut Session,
    ) -> Result<()> {
        if let Some(st) = self.channels.get_mut(&channel) {
            st.cols = (col_width as u16).max(1);
            st.rows = (row_height as u16).max(1);
            if let Some(ms) = &st.attached {
                if ms.dims() != (st.cols, st.rows) {
                    ms.resize(st.cols, st.rows);
                }
            }
            session.channel_success(channel)?;
        }
        Ok(())
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut Session) -> Result<()> {
        if !self.authed || !self.cfg.allow_shell {
            session.channel_failure(channel)?;
            return Ok(());
        }
        let Some(st) = self.channels.get_mut(&channel) else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        let requested_sid = st.env.get("SHELLAX_SESSION").cloned();
        let cwd = st.env.get("SHELLAX_CWD").map(PathBuf::from);
        let requested_shell = st
            .env
            .get("SHELLAX_SHELL")
            .and_then(|id| {
                crate::shell_env::available_shells()
                    .into_iter()
                    .find(|s| s.id.eq_ignore_ascii_case(id) || s.label.eq_ignore_ascii_case(id))
            });
        let mut extra_env = st.env.clone();
        if let Some(term) = &st.term {
            extra_env.insert("TERM".into(), term.clone());
        }
        let opts = CreateSessionOpts {
            session_id: requested_sid.clone(),
            title: requested_shell.as_ref().map(|s| s.label.clone()),
            cwd,
            program: requested_shell.as_ref().map(|s| s.program.clone()),
            args: requested_shell.map(|s| s.args).unwrap_or_default(),
            env: extra_env,
            cols: st.cols,
            rows: st.rows,
            ..Default::default()
        };
        let ms = self
            .cfg
            .sessions
            .get_or_create(requested_sid.as_deref(), opts)?;

        // Subscribe BEFORE starting/resizing so no initial bytes or resize redraws slip past.
        let (raw_snapshot, snap_end, mut rx) = ms.attach(None);
        let started_now = match ms.ensure_started(st.cols, st.rows) {
            Ok(started) => started,
            Err(e) => {
                session.channel_failure(channel)?;
                return Err(e);
            }
        };
        let snapshot = if started_now {
            Vec::new()
        } else {
            if ms.dims() == (st.cols, st.rows) {
                ms.nudge_redraw(st.cols, st.rows);
            } else {
                ms.resize(st.cols, st.rows);
            }
            crate::session_mgr::strip_terminal_queries(&raw_snapshot)
        };
        st.attached = Some(ms.clone());

        let handle = session.handle();
        let (detach_tx, mut detach_rx) = oneshot::channel();
        st.detach_tx = Some(detach_tx);

        session.channel_success(channel)?;

        tokio::spawn(async move {
            if !snapshot.is_empty() && handle.data(channel, snapshot).await.is_err() {
                return;
            }
            let mut sent_until = snap_end;
            loop {
                tokio::select! {
                    _ = &mut detach_rx => break,
                    chunk = rx.recv() => {
                        match chunk {
                            Ok(c) => {
                                let c_end = c.offset.saturating_add(c.bytes.len() as u64);
                                if c_end <= sent_until {
                                    continue;
                                }
                                let skip = sent_until.saturating_sub(c.offset) as usize;
                                let slice = &c.bytes[skip.min(c.bytes.len())..];
                                sent_until = c_end;
                                if !slice.is_empty() && handle.data(channel, slice.to_vec()).await.is_err() {
                                    break;
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
            if !ms.is_alive() {
                let code = ms.meta().exit_code.unwrap_or(0) as u32;
                let _ = handle.exit_status_request(channel, code).await;
                let _ = handle.eof(channel).await;
                let _ = handle.close(channel).await;
            }
        });
        Ok(())
    }

    async fn data(&mut self, channel: ChannelId, data: &[u8], _session: &mut Session) -> Result<()> {
        if let Some(st) = self.channels.get(&channel) {
            if let Some(ms) = &st.attached {
                ms.write_input(data);
            }
        }
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<()> {
        if !self.authed || !self.cfg.allow_shell {
            session.channel_failure(channel)?;
            return Ok(());
        }
        let cmd_str = String::from_utf8_lossy(data).to_string();
        let extra_env = self
            .channels
            .get(&channel)
            .map(|st| st.env.clone())
            .unwrap_or_default();
        let handle = session.handle();
        session.channel_success(channel)?;

        tokio::spawn(async move {
            let mut env = capture_login_env();
            for (k, v) in extra_env {
                env.insert(k, v);
            }
            #[cfg(windows)]
            let mut cmd = {
                let mut c = tokio::process::Command::new("cmd.exe");
                c.args(["/C", &cmd_str]);
                c
            };
            #[cfg(not(windows))]
            let mut cmd = {
                let sh = std::env::var("SHELL")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "/bin/sh".into());
                let mut c = tokio::process::Command::new(sh);
                c.args(["-c", &cmd_str]);
                c
            };
            cmd.envs(&env)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());

            let Ok(mut child) = cmd.spawn() else {
                let _ = handle.exit_status_request(channel, 127).await;
                let _ = handle.eof(channel).await;
                let _ = handle.close(channel).await;
                return;
            };

            let mut stdout = child.stdout.take();
            let mut stderr = child.stderr.take();
            let h_out = handle.clone();
            let t_out = tokio::spawn(async move {
                if let Some(mut r) = stdout.take() {
                    let mut buf = [0u8; 16 * 1024];
                    while let Ok(n) = r.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        if h_out.data(channel, buf[..n].to_vec()).await.is_err() {
                            break;
                        }
                    }
                }
            });
            let h_err = handle.clone();
            let t_err = tokio::spawn(async move {
                if let Some(mut r) = stderr.take() {
                    let mut buf = [0u8; 16 * 1024];
                    while let Ok(n) = r.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        if h_err
                            .extended_data(channel, 1, buf[..n].to_vec())
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            });

            let _ = t_out.await;
            let _ = t_err.await;
            let code = child
                .wait()
                .await
                .ok()
                .and_then(|s| s.code())
                .unwrap_or(0) as u32;
            let _ = handle.exit_status_request(channel, code).await;
            let _ = handle.eof(channel).await;
            let _ = handle.close(channel).await;
        });

        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<()> {
        if !self.authed || name != "sftp" || !self.cfg.allow_sftp {
            session.channel_failure(channel)?;
            return Ok(());
        }
        let Some(ch) = self
            .channels
            .get_mut(&channel)
            .and_then(|st| st.channel.take())
        else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        session.channel_success(channel)?;
        let sftp = EmbeddedSftpHandler::new(
            self.cfg.allowed_dirs.clone(),
            Some(self.cfg.guard.clone()),
        );
        russh_sftp::server::run(ch.into_stream(), sftp).await;
        Ok(())
    }

    async fn channel_close(&mut self, channel: ChannelId, _session: &mut Session) -> Result<()> {
        // Detach only; NEVER kill ManagedSession on channel close or network drop!
        if let Some(mut st) = self.channels.remove(&channel) {
            if let Some(tx) = st.detach_tx.take() {
                let _ = tx.send(());
            }
        }
        Ok(())
    }

    async fn channel_eof(&mut self, channel: ChannelId, _session: &mut Session) -> Result<()> {
        if let Some(st) = self.channels.get_mut(&channel) {
            if let Some(tx) = st.detach_tx.take() {
                let _ = tx.send(());
            }
        }
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<()> {
        if !self.authed || !self.cfg.allow_forward {
            reply.reject(ChannelOpenFailure::AdministrativelyProhibited).await;
            return Ok(());
        }
        let Ok(port) = u16::try_from(port_to_connect) else {
            reply.reject(ChannelOpenFailure::ConnectFailed).await;
            return Ok(());
        };
        match TcpStream::connect((host_to_connect, port)).await {
            Ok(mut tcp) => {
                let _ = tcp.set_nodelay(true);
                reply.accept().await;
                tokio::spawn(async move {
                    let mut ssh_stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut ssh_stream, &mut tcp).await;
                });
            }
            Err(_) => {
                reply.reject(ChannelOpenFailure::ConnectFailed).await;
            }
        }
        Ok(())
    }

    async fn channel_open_direct_streamlocal(
        &mut self,
        channel: Channel<Msg>,
        socket_path: &str,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<()> {
        #[cfg(unix)]
        {
            if !self.authed || !self.cfg.allow_forward {
                reply.reject(ChannelOpenFailure::AdministrativelyProhibited).await;
                return Ok(());
            }
            match tokio::net::UnixStream::connect(socket_path).await {
                Ok(mut unix) => {
                    reply.accept().await;
                    tokio::spawn(async move {
                        let mut ssh_stream = channel.into_stream();
                        let _ = tokio::io::copy_bidirectional(&mut ssh_stream, &mut unix).await;
                    });
                }
                Err(_) => {
                    reply.reject(ChannelOpenFailure::ConnectFailed).await;
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = (channel, socket_path);
            reply.reject(ChannelOpenFailure::ConnectFailed).await;
        }
        Ok(())
    }

    async fn tcpip_forward(
        &mut self,
        address: &str,
        port: &mut u32,
        session: &mut Session,
    ) -> Result<bool> {
        if !self.authed || !self.cfg.allow_forward {
            return Ok(false);
        }
        let Ok(req_port) = u16::try_from(*port) else {
            return Ok(false);
        };
        let Ok(listener) = TcpListener::bind((address, req_port)).await else {
            return Ok(false);
        };
        let bound_port = listener
            .local_addr()
            .map(|a| a.port() as u32)
            .unwrap_or(*port);
        *port = bound_port;

        let addr_owned = address.to_string();
        let (stop_tx, mut stop_rx) = oneshot::channel();
        self.reverse_listeners
            .lock()
            .await
            .insert((addr_owned.clone(), bound_port), stop_tx);
        let handle = session.handle();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stop_rx => break,
                    acc = listener.accept() => {
                        let Ok((mut tcp, peer)) = acc else { break; };
                        let h = handle.clone();
                        let a = addr_owned.clone();
                        tokio::spawn(async move {
                            let Ok(ch) = h.channel_open_forwarded_tcpip(
                                a,
                                bound_port,
                                peer.ip().to_string(),
                                peer.port() as u32,
                            ).await else {
                                return;
                            };
                            let mut s = ch.into_stream();
                            let _ = tokio::io::copy_bidirectional(&mut s, &mut tcp).await;
                        });
                    }
                }
            }
        });
        Ok(true)
    }

    async fn cancel_tcpip_forward(
        &mut self,
        address: &str,
        port: u32,
        _session: &mut Session,
    ) -> Result<bool> {
        if let Some(tx) = self
            .reverse_listeners
            .lock()
            .await
            .remove(&(address.to_string(), port))
        {
            let _ = tx.send(());
            Ok(true)
        } else {
            Ok(false)
        }
    }
}
