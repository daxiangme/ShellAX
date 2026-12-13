use crate::i18n::{t, tf};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use russh::keys::{load_secret_key, HashAlg, PrivateKeyWithHashAlg};
use russh::{client, ChannelMsg};
use std::collections::HashMap;
use std::sync::Mutex as StdMutex;

use crate::term::{BackendMsg, Session, Size};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct P2pTarget {
    pub peer_id: String,
    pub alias: String,
}

pub trait P2pSshStream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> P2pSshStream for T {}

pub type P2pDialFuture = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<(Box<dyn P2pSshStream>, String)>> + Send>,
>;
pub type P2pDialer = Arc<dyn Fn(String) -> P2pDialFuture + Send + Sync>;

/// Global dialer registered by the P2P runtime so `ssh::connect()` can tunnel SSH/SFTP/forwards
/// transparently over authenticated QUIC P2P streams.
pub static P2P_DIALER: std::sync::OnceLock<P2pDialer> = std::sync::OnceLock::new();

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SshTarget {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Identity files to try in order.
    pub keys: Vec<PathBuf>,
    /// known_hosts file used for verification and for learning new keys.
    pub known_hosts: PathBuf,
    /// Host is marked production (stricter permission policy, red tag).
    pub production: bool,
    /// "auto" (agent → keys → password), "key", "agent" or "password".
    pub auth: String,
    /// ProxyJump: connect through this host first (direct-tcpip channel).
    pub jump: Option<Box<SshTarget>>,
    /// Request ssh-agent forwarding on the shell channel.
    pub agent_forward: bool,
    /// Preferred key-exchange / cipher algorithm names (empty = russh defaults).
    pub kex: Vec<String>,
    pub ciphers: Vec<String>,
    /// Reverse-forward the local policy service so agent hooks on the remote host can reach it.
    pub remote_hooks: bool,
    /// Persistent session: run the shell inside `tmux new -A -s <name>` on the remote.
    pub tmux: Option<String>,
    /// OpenSSH certificate (`*-cert.pub`) used with the first identity file ("cert" auth step).
    pub cert: Option<PathBuf>,
    /// This hop's TCP connection goes through the configured outbound proxy.
    pub use_proxy: bool,
    /// Target OS hint (`auto` | `linux` | `windows` | `macos`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<crate::hosts::HostOs>,
    /// Preferred remote shell (`auto` | `posix` | `powershell` | `cmd`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// Remote terminal output encoding (`utf8` | `gbk`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    /// Unsaved password / passphrase from the host dialog ("Test connection"); never persisted.
    #[serde(skip)]
    pub password_override: Option<String>,
    #[serde(skip)]
    pub passphrase_override: Option<String>,
    /// Ephemeral local pane identifier injected as `SHELLAX_PANE` on SSH channels.
    #[serde(skip)]
    pub pane_id: Option<String>,
    /// P2P peer destination when connecting to a remote ShellAX device over QUIC.
    #[serde(skip)]
    pub p2p: Option<P2pTarget>,
    /// Optional remote `ManagedSession` id injected as `SHELLAX_SESSION` for live takeover.
    #[serde(skip)]
    pub p2p_session_id: Option<String>,
}
impl SshTarget {
    pub fn is_windows(&self) -> bool {
        self.os == Some(crate::hosts::HostOs::Windows)
    }
    pub fn is_gbk(&self) -> bool {
        self.encoding.as_deref().is_some_and(|e| {
            e.eq_ignore_ascii_case("gbk")
                || e.eq_ignore_ascii_case("gb18030")
                || e.eq_ignore_ascii_case("cp936")
        })
    }
    pub fn label(&self) -> String {
        if let Some(p) = &self.p2p {
            return format!("p2p://{}", p.alias);
        }
        format!("{}@{}:{}", self.user, self.host, self.port)
    }
    /// Pool key: same user/host/port/jump chain → same connection.
    pub fn pool_key(&self) -> String {
        if let Some(p) = &self.p2p {
            return format!("p2p:{}", p.peer_id);
        }
        let via = if self.use_proxy { "+proxy" } else { "" };
        match &self.jump {
            Some(j) => format!("{}>{}{via}", j.pool_key(), self.label()),
            None => format!("{}{via}", self.label()),
        }
    }
    /// Outermost hop: the TCP connection that leaves this machine.
    pub fn first_hop(&self) -> &SshTarget {
        let mut cur = self;
        while let Some(j) = cur.jump.as_ref() {
            cur = j;
        }
        cur
    }
    /// `Some` when this connection asked for a proxy and none is configured (or the URL is invalid).
    /// Matching `ssh.no_proxy` is not a block: that hop connects directly on purpose.
    pub fn proxy_block_message(&self) -> Option<String> {
        let hop = self.first_hop();
        match crate::proxy::for_ssh(&hop.host, hop.use_proxy) {
            Err(e) => Some(format!("{e:#}")),
            Ok(_) => None,
        }
    }
    pub fn password_secret(&self) -> String {
        format!("ssh-password:{}", self.label())
    }
}
pub fn passphrase_secret(path: &std::path::Path) -> String {
    format!("ssh-passphrase:{}", path.display())
}

/// Asked of the UI when a password or key passphrase is needed. Reply `Some((secret, save))`
/// or `None` to cancel. The secret stays inside this process (never in config, logs, audit,
/// or anything an agent can read); with `save` it goes to the OS keychain (or encrypted file).
pub struct AuthPrompt {
    pub label: String,
    pub kind: AuthKind,
    pub reply: flume::Sender<Option<(String, bool)>>,
}
#[derive(Debug, Clone, PartialEq)]
pub enum AuthKind {
    Password,
    Passphrase(PathBuf),
    /// keyboard-interactive (2FA / OTP / PAM) prompt; never saved
    Interactive {
        instructions: String,
        prompt: String,
        echo: bool,
    },
}

/// Channels to the UI for interactive questions during connect.
#[derive(Clone)]
pub struct Prompts {
    pub hostkey: flume::Sender<HostKeyPrompt>,
    pub auth: flume::Sender<AuthPrompt>,
}
impl Prompts {
    /// Prompts that auto-reject (headless / tests).
    pub fn reject_all() -> Self {
        let (a, _) = flume::unbounded();
        let (b, _) = flume::unbounded();
        Self {
            hostkey: a,
            auth: b,
        }
    }
}

/// Secret store used for saved SSH passwords / passphrases (set once by the app).
pub static SECRETS: std::sync::OnceLock<crate::secrets::SecretStore> = std::sync::OnceLock::new();

/// Asked of the UI when the server key is not in known_hosts (TOFU).
pub struct HostKeyPrompt {
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint: String,
    pub reply: flume::Sender<HostKeyDecision>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKeyDecision {
    AcceptAndSave,
    AcceptOnce,
    Reject,
}

#[derive(Debug, PartialEq, Eq)]
pub enum KnownHost {
    Match,
    Unknown,
    Changed { line: usize },
}

/// Check `key` for host:port against a known_hosts file (missing file = unknown).
pub fn check_known_host(
    host: &str,
    port: u16,
    key: &russh::keys::PublicKey,
    path: &std::path::Path,
) -> Result<KnownHost> {
    if !path.exists() {
        return Ok(KnownHost::Unknown);
    }
    match russh::keys::check_known_hosts_path(host, port, key, path) {
        Ok(true) => Ok(KnownHost::Match),
        Ok(false) => Ok(KnownHost::Unknown),
        Err(russh::keys::Error::KeyChanged { line }) => Ok(KnownHost::Changed { line }),
        Err(e) => Err(e.into()),
    }
}

/// Remote (-R) forwards: server-side bound port → local destination.
pub type ForwardMap = Arc<StdMutex<HashMap<u32, (String, u16)>>>;

pub struct Handler {
    host: String,
    port: u16,
    known_hosts: PathBuf,
    prompt: flume::Sender<HostKeyPrompt>,
    /// Filled when verification fails, so the error shown is meaningful.
    failure: Arc<std::sync::Mutex<Option<String>>>,
    forwards: ForwardMap,
    /// "algorithm SHA256:…" of the server key, recorded for "Test connection".
    seen: Arc<std::sync::Mutex<Option<String>>>,
    /// P2P connections already verify peer identity via QUIC TLS 1.3 + `HostAuthGate`; skip `known_hosts`.
    p2p_verified: bool,
}
impl client::Handler for Handler {
    type Error = anyhow::Error;
    async fn check_server_key(
        &mut self,
        k: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let key = k.public_key();
        let fp = key.fingerprint(HashAlg::Sha256).to_string();
        *self.seen.lock().unwrap() = Some(format!("{} {fp}", key.algorithm()));
        if self.p2p_verified {
            return Ok(true);
        }
        match check_known_host(&self.host, self.port, &key, &self.known_hosts)? {
            KnownHost::Match => Ok(true),
            KnownHost::Changed { line } => {
                *self.failure.lock().unwrap() = Some(tf(
                    "ssh.hostkey_changed",
                    &[
                        ("host", &self.host),
                        ("port", &self.port),
                        ("fp", &fp),
                        ("file", &self.known_hosts.display()),
                        ("line", &line),
                    ],
                ));
                Ok(false)
            }
            KnownHost::Unknown
                if HOST_KEY_POLICY.load(std::sync::atomic::Ordering::Relaxed) == 1 =>
            {
                *self.failure.lock().unwrap() = Some(tf(
                    "ssh.strict_unknown",
                    &[("host", &self.host), ("port", &self.port), ("fp", &fp)],
                ));
                Ok(false)
            }
            KnownHost::Unknown
                if HOST_KEY_POLICY.load(std::sync::atomic::Ordering::Relaxed) == 2 =>
            {
                russh::keys::known_hosts::learn_known_hosts_path(
                    &self.host,
                    self.port,
                    &key,
                    &self.known_hosts,
                )?;
                Ok(true)
            }
            KnownHost::Unknown => {
                let (tx, rx) = flume::bounded(1);
                if self
                    .prompt
                    .send_async(HostKeyPrompt {
                        host: self.host.clone(),
                        port: self.port,
                        algorithm: key.algorithm().to_string(),
                        fingerprint: fp,
                        reply: tx,
                    })
                    .await
                    .is_err()
                {
                    *self.failure.lock().unwrap() = Some(t("ssh.user_rejected").into());
                    return Ok(false);
                }
                match rx.recv_async().await.unwrap_or(HostKeyDecision::Reject) {
                    HostKeyDecision::AcceptAndSave => {
                        russh::keys::known_hosts::learn_known_hosts_path(
                            &self.host,
                            self.port,
                            &key,
                            &self.known_hosts,
                        )?;
                        Ok(true)
                    }
                    HostKeyDecision::AcceptOnce => Ok(true),
                    HostKeyDecision::Reject => {
                        *self.failure.lock().unwrap() = Some(t("ssh.user_rejected").into());
                        Ok(false)
                    }
                }
            }
        }
    }
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<client::Msg>,
        _ca: &str,
        connected_port: u32,
        _oa: &str,
        _op: u32,
        reply: client::ChannelOpenHandle,
        _s: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let dest = self.forwards.lock().unwrap().get(&connected_port).cloned();
        let Some((h, p)) = dest else {
            drop(reply);
            return Ok(());
        };
        reply.accept().await;
        tokio::spawn(async move {
            if let Ok(mut tcp) = tokio::net::TcpStream::connect((h.as_str(), p)).await {
                let mut st = channel.into_stream();
                let _ = tokio::io::copy_bidirectional(&mut tcp, &mut st).await;
            }
        });
        Ok(())
    }
    async fn server_channel_open_agent_forward(
        &mut self,
        channel: russh::Channel<client::Msg>,
        reply: client::ChannelOpenHandle,
        _s: &mut client::Session,
    ) -> Result<(), Self::Error> {
        #[cfg(not(unix))]
        let _ = (&channel, &reply);
        #[cfg(unix)]
        if let Some(sock) = std::env::var_os("SSH_AUTH_SOCK") {
            reply.accept().await;
            tokio::spawn(async move {
                if let Ok(mut u) = tokio::net::UnixStream::connect(sock).await {
                    let mut st = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut u, &mut st).await;
                }
            });
            return Ok(());
        }
        drop(reply);
        Ok(())
    }
}

/// An authenticated SSH connection, shareable by several terminals, SFTP and forwards.
pub struct Conn {
    pub handle: client::Handle<Handler>,
    pub label: String,
    pub forwards: ForwardMap,
    /// Keeps the jump connection alive.
    _jump: Option<Arc<Conn>>,
    /// Cached remote OS id (`"windows"`, `"ubuntu"`, `"macos"`, …) from config or one-shot probe.
    os_cache: tokio::sync::OnceCell<Option<String>>,
}

impl Conn {
    pub fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }
    /// Cached OS id if already known (does not execute a probe).
    pub fn cached_os(&self) -> Option<String> {
        self.os_cache.get().and_then(|o| o.clone())
    }
    /// Detect (and cache per connection) the remote OS using [`crate::outline::PROBE`].
    pub async fn detected_os(&self) -> Option<String> {
        self.os_cache
            .get_or_init(|| async {
                match self
                    .exec(crate::outline::PROBE, Duration::from_secs(3))
                    .await
                {
                    Ok((_, body)) => {
                        crate::outline::os_from_probe(&String::from_utf8_lossy(&body))
                    }
                    Err(_) => None,
                }
            })
            .await
            .clone()
    }
    /// True when the remote host is configured or probed as Windows.
    pub async fn is_windows(&self) -> bool {
        self.detected_os().await.as_deref() == Some("windows")
    }
    /// Maximum bytes captured by [`Conn::exec`] before truncating output.
    pub const EXEC_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

    /// Run a command; returns (exit status, stdout+stderr). Bounded by `timeout` and capped at
    /// [`Self::EXEC_MAX_OUTPUT_BYTES`].
    pub async fn exec(&self, cmd: &str, timeout: Duration) -> Result<(Option<u32>, Vec<u8>)> {
        let mut ch = self.handle.channel_open_session().await?;
        ch.exec(true, cmd).await?;
        let mut body = Vec::new();
        let mut truncated = false;
        let mut code = None;
        let mut closed = false;
        let timed_out = tokio::time::timeout(timeout, async {
            while let Some(m) = ch.wait().await {
                match m {
                    ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                        append_capped_bytes(
                            &mut body,
                            &data,
                            Self::EXEC_MAX_OUTPUT_BYTES,
                            &mut truncated,
                        );
                    }
                    ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
                    ChannelMsg::Eof => {}
                    ChannelMsg::Close => {
                        closed = true;
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .is_err();
        if !closed {
            let _ = ch.close().await;
        }
        if timed_out {
            bail!("SSH command timed out after {}s", timeout.as_secs());
        }
        if truncated {
            body.extend_from_slice(b"\n[output truncated: exceeded 8 MB limit]\n");
        }
        Ok((code, body))
    }
    /// Write a file on the remote host through `cat` with a private umask.
    pub async fn write_file(&self, path: &str, content: &[u8]) -> Result<()> {
        let mut ch = self.handle.channel_open_session().await?;
        let dir = path.rsplit_once('/').map(|x| x.0).unwrap_or(".");
        ch.exec(
            true,
            format!(
                "umask 077; mkdir -p {d} && cat > {p}",
                d = sh_quote(dir),
                p = sh_quote(path)
            ),
        )
        .await?;
        ch.data(content).await?;
        ch.eof().await?;
        let mut code = None;
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(m) = ch.wait().await {
                if let ChannelMsg::ExitStatus { exit_status } = m {
                    code = Some(exit_status);
                } else if matches!(m, ChannelMsg::Close) {
                    break;
                }
            }
        })
        .await;
        if code.unwrap_or(1) != 0 {
            bail!("remote write {path} failed");
        }
        Ok(())
    }
    /// -R: ask the server to listen on `bind:port` (0 = any free port) and forward to `to`.
    pub async fn remote_forward(
        &self,
        bind: &str,
        port: u32,
        to_host: &str,
        to_port: u16,
    ) -> Result<u32> {
        let got = self.handle.tcpip_forward(bind, port).await?;
        let actual = if port == 0 { got } else { port };
        self.forwards
            .lock()
            .unwrap()
            .insert(actual, (to_host.to_string(), to_port));
        Ok(actual)
    }
    pub async fn cancel_remote_forward(&self, bind: &str, port: u32) -> Result<()> {
        self.forwards.lock().unwrap().remove(&port);
        self.handle.cancel_tcpip_forward(bind, port).await?;
        Ok(())
    }
    /// Open a direct-tcpip channel as a byte stream.
    pub async fn direct(&self, host: &str, port: u16) -> Result<russh::ChannelStream<client::Msg>> {
        let ch = self
            .handle
            .channel_open_direct_tcpip(host, port as u32, "127.0.0.1", 0)
            .await?;
        Ok(ch.into_stream())
    }
    /// SFTP session on a new channel.
    pub async fn sftp(&self) -> Result<russh_sftp::client::SftpSession> {
        let ch = self.handle.channel_open_session().await?;
        ch.request_subsystem(true, "sftp").await?;
        Ok(russh_sftp::client::SftpSession::new(ch.into_stream()).await?)
    }
}

/// Remote command for a persistent tmux pane (status bar hidden so it looks like a plain shell).
pub fn tmux_command(name: &str) -> String {
    let n = sh_quote(name);
    format!(
        "if command -v tmux >/dev/null 2>&1; then exec tmux new-session -A -s {n} \\; set-option -q status off \\; set-option -q mouse on; else echo '[shellax] tmux not found, plain shell'; exec \"$SHELL\" -l; fi"
    )
}

/// Non-destructive mode reset emitted before an SSH reconnect shell starts so a session
/// interrupted inside a TUI cannot stay stuck in alternate screen, mouse reporting, or
/// application cursor mode while preserving primary scrollback.
pub(crate) const RECONNECT_MODE_RESET: &[u8] =
    b"\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1004l\x1b[?1005l\x1b[?1006l\x1b[?1l\x1b[?2004l\x1b[?25h";

pub fn sh_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+=:@,".contains(c))
    {
        s.into()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn preferred(t: &SshTarget) -> russh::Preferred {
    let mut p = russh::Preferred::default();
    if !t.kex.is_empty() {
        let v: Vec<russh::kex::Name> = t
            .kex
            .iter()
            .filter_map(|n| russh::kex::Name::try_from(n.as_str()).ok())
            .collect();
        if !v.is_empty() {
            p.kex = std::borrow::Cow::Owned(v);
        }
    }
    if !t.ciphers.is_empty() {
        let v: Vec<russh::cipher::Name> = t
            .ciphers
            .iter()
            .filter_map(|n| russh::cipher::Name::try_from(n.as_str()).ok())
            .collect();
        if !v.is_empty() {
            p.cipher = std::borrow::Cow::Owned(v);
        }
    }
    p
}

async fn ask(prompts: &Prompts, label: String, kind: AuthKind) -> Option<(String, bool)> {
    let (tx, rx) = flume::bounded(1);
    prompts
        .auth
        .send_async(AuthPrompt {
            label,
            kind,
            reply: tx,
        })
        .await
        .ok()?;
    rx.recv_async().await.ok().flatten()
}

/// Connect and authenticate (recursively through `jump`).
pub fn connect<'a>(
    tg: &'a SshTarget,
    prompts: &'a Prompts,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Arc<Conn>>> + Send + 'a>> {
    Box::pin(async move {
        use std::sync::atomic::Ordering::Relaxed;
        let failure = Arc::new(std::sync::Mutex::new(None));
        let ka = KEEPALIVE_SECS.load(Relaxed);
        let cfg = Arc::new(client::Config {
            inactivity_timeout: None,
            keepalive_interval: (ka > 0).then(|| Duration::from_secs(ka)),
            keepalive_max: 3,
            preferred: preferred(tg),
            ..Default::default()
        });
        let forwards: ForwardMap = Default::default();
        if let Some(p2p) = &tg.p2p {
            let dialer = P2P_DIALER
                .get()
                .ok_or_else(|| anyhow!("P2P dialer not initialized"))?;
            let secs = CONNECT_TIMEOUT_SECS.load(Relaxed).max(1);
            let (stream, ephemeral_token) =
                tokio::time::timeout(Duration::from_secs(secs), (dialer)(p2p.peer_id.clone()))
                    .await
                    .map_err(|_| anyhow!(tf("ssh.connect_timeout", &[("secs", &secs)])))??;
            let handler = Handler {
                host: tg.host.clone(),
                port: tg.port,
                known_hosts: tg.known_hosts.clone(),
                prompt: prompts.hostkey.clone(),
                failure: failure.clone(),
                forwards: forwards.clone(),
                seen: Default::default(),
                p2p_verified: true,
            };
            let mut h = tokio::time::timeout(
                Duration::from_secs(60),
                client::connect_stream(cfg, stream, handler),
            )
            .await
            .map_err(|_| anyhow!(t("ssh.handshake_timeout")))??;
            if !h
                .authenticate_password(&tg.user, ephemeral_token)
                .await?
                .success()
            {
                return Err(anyhow!("P2P ephemeral SSH authentication failed"));
            }
            let os_cache = match tg.os.and_then(|o| o.badge_id()) {
                Some(id) => tokio::sync::OnceCell::new_with(Some(Some(id.to_string()))),
                None => tokio::sync::OnceCell::new(),
            };
            return Ok(Arc::new(Conn {
                handle: h,
                label: tg.label(),
                forwards,
                _jump: None,
                os_cache,
            }));
        }
        let handler = Handler {
            host: tg.host.clone(),
            port: tg.port,
            known_hosts: tg.known_hosts.clone(),
            prompt: prompts.hostkey.clone(),
            failure: failure.clone(),
            forwards: forwards.clone(),
            seen: Default::default(),
            p2p_verified: false,
        };
        let secs = CONNECT_TIMEOUT_SECS.load(Relaxed).max(1);
        let res: Result<(client::Handle<Handler>, Option<Arc<Conn>>)> = async {
            if let Some(j) = &tg.jump {
                let jc = connect(j, prompts).await.map_err(|e| {
                    anyhow!(tf(
                        "ssh.jump_failed",
                        &[("jump", &j.label()), ("err", &format!("{e:#}"))]
                    ))
                })?;
                let stream =
                    tokio::time::timeout(Duration::from_secs(secs), jc.direct(&tg.host, tg.port))
                        .await
                        .map_err(|_| anyhow!(tf("ssh.connect_timeout", &[("secs", &secs)])))??;
                let h = tokio::time::timeout(
                    Duration::from_secs(300),
                    client::connect_stream(cfg, stream, handler),
                )
                .await
                .map_err(|_| anyhow!(t("ssh.handshake_timeout")))??;
                Ok((h, Some(jc)))
            } else {
                // Opt-in proxy: HTTP CONNECT / SOCKS5 for this hop. Jump hosts ride the first hop's tunnel.
                let tcp = match crate::proxy::for_ssh(&tg.host, tg.use_proxy)? {
                    Some(p) => tokio::time::timeout(
                        Duration::from_secs(secs),
                        crate::proxy::connect(&p, &tg.host, tg.port),
                    )
                    .await
                    .map_err(|_| anyhow!(tf("ssh.connect_timeout", &[("secs", &secs)])))??,
                    None => tokio::time::timeout(
                        Duration::from_secs(secs),
                        tokio::net::TcpStream::connect((tg.host.as_str(), tg.port)),
                    )
                    .await
                    .map_err(|_| anyhow!(tf("ssh.connect_timeout", &[("secs", &secs)])))??,
                };
                let _ = tcp.set_nodelay(true);
                let h = tokio::time::timeout(
                    Duration::from_secs(300),
                    client::connect_stream(cfg, tcp, handler),
                )
                .await
                .map_err(|_| anyhow!(t("ssh.handshake_timeout")))??;
                Ok((h, None))
            }
        }
        .await;
        let (mut h, jump) = match res {
            Ok(x) => x,
            Err(e) => {
                return Err(match failure.lock().unwrap().clone() {
                    Some(f) => anyhow!(f),
                    None => e,
                })
            }
        };
        authenticate(&mut h, tg, prompts).await?;
        let os_cache = match tg.os.and_then(|o| o.badge_id()) {
            Some(id) => tokio::sync::OnceCell::new_with(Some(Some(id.to_string()))),
            None => tokio::sync::OnceCell::new(),
        };
        Ok(Arc::new(Conn {
            handle: h,
            label: tg.label(),
            forwards,
            _jump: jump,
            os_cache,
        }))
    })
}

type DynAgent = russh::keys::agent::client::AgentClient<
    Box<dyn russh::keys::agent::client::AgentStream + Send + Unpin>,
>;

/// Unix: $SSH_AUTH_SOCK. Windows: $SSH_AUTH_SOCK or the Win32-OpenSSH pipe, then Pageant.
async fn connect_agent() -> Result<DynAgent, russh::keys::Error> {
    use russh::keys::agent::client::AgentClient;
    #[cfg(unix)]
    {
        Ok(AgentClient::connect_env().await?.dynamic())
    }
    #[cfg(windows)]
    {
        let pipe = std::env::var_os("SSH_AUTH_SOCK")
            .unwrap_or_else(|| r"\\.\pipe\openssh-ssh-agent".into());
        match AgentClient::connect_named_pipe(&pipe).await {
            Ok(a) => Ok(a.dynamic()),
            Err(e) => AgentClient::connect_pageant()
                .await
                .map(|a| a.dynamic())
                .map_err(|_| e),
        }
    }
}

async fn authenticate(
    h: &mut client::Handle<Handler>,
    tg: &SshTarget,
    prompts: &Prompts,
) -> Result<()> {
    let (mode, no_agent) = match tg.auth.as_str() {
        "" => ("auto", false),
        "auto-noagent" => ("auto", true),
        m => (m, false),
    };
    let mut errors: Vec<String> = Vec::new();
    // ask the server which methods it offers ("none" probe), so we never prompt for a password
    // the server would not accept (e.g. a PAM / 2FA-only host)
    let offered: Option<Vec<russh::MethodKind>> = match h.authenticate_none(&tg.user).await? {
        russh::client::AuthResult::Success => return Ok(()),
        russh::client::AuthResult::Failure {
            remaining_methods, ..
        } => Some(remaining_methods.to_vec()),
    };
    let offers = |m: russh::MethodKind| {
        offered
            .as_ref()
            .is_none_or(|v| v.is_empty() || v.contains(&m))
    };
    // methods in the configured order ("password,key,agent" …); "auto" = agent → keys → password → kbd
    let order: Vec<&str> = if mode == "auto" {
        vec!["agent", "key", "password"]
    } else {
        mode.split(',')
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .collect()
    };
    let single = order.len() == 1;
    for step in order.iter().copied() {
        match step {
            "agent" if !no_agent => match connect_agent().await {
                Ok(mut agent) => {
                    let ids = agent.request_identities().await.unwrap_or_default();
                    if ids.is_empty() {
                        errors.push(t("ssh.agent_empty").into());
                    }
                    for id in ids {
                        let key = match &id {
                            russh::keys::agent::AgentIdentity::PublicKey { key, .. } => key.clone(),
                            _ => continue,
                        };
                        let hash = h.best_supported_rsa_hash().await?.flatten();
                        match h
                            .authenticate_publickey_with(&tg.user, key, hash, &mut agent)
                            .await
                        {
                            Ok(r) if r.success() => return Ok(()),
                            Ok(_) => {}
                            Err(e) => errors.push(format!("agent: {e}")),
                        }
                    }
                }
                Err(e) => {
                    if single || mode != "auto" {
                        errors.push(tf("ssh.agent_unavailable", &[("err", &e)]));
                    }
                }
            },
            "cert" => {
                // OpenSSH certificate + its private key (first identity file)
                let (Some(cp), Some(kp)) = (tg.cert.as_ref(), tg.keys.first()) else {
                    errors.push(t("ssh.cert_missing").into());
                    continue;
                };
                let cert = match russh::keys::Certificate::read_file(cp) {
                    Ok(c) => c,
                    Err(e) => {
                        errors.push(format!("{}: {e}", cp.display()));
                        continue;
                    }
                };
                let pp = match tg.passphrase_override.clone() {
                    Some(p) => Some(p),
                    None => match SECRETS.get() {
                        Some(s) => s.get_async(passphrase_secret(kp)).await.map(|x| x.0),
                        None => None,
                    },
                };
                let key = match load_secret_key(kp, pp.as_deref()) {
                    Ok(k) => k,
                    Err(e) => {
                        errors.push(format!("{}: {e}", kp.display()));
                        continue;
                    }
                };
                if h.authenticate_openssh_cert(&tg.user, Arc::new(key), cert)
                    .await?
                    .success()
                {
                    return Ok(());
                }
                errors.push(tf("ssh.key_rejected", &[("key", &cp.display())]));
            }
            "key" => {
                for kp in &tg.keys {
                    if !kp.exists() {
                        if mode != "auto" {
                            errors.push(format!("{}: not found", kp.display()));
                        }
                        continue;
                    }
                    let key = match load_secret_key(kp, None) {
                        Ok(k) => k,
                        Err(russh::keys::Error::KeyIsEncrypted) => {
                            let saved = match tg.passphrase_override.clone() {
                                Some(p) => Some(p),
                                None => match SECRETS.get() {
                                    Some(s) => s.get_async(passphrase_secret(kp)).await.map(|x| x.0),
                                    None => None,
                                },
                            };
                            let mut loaded = None;
                            if let Some(p) = saved {
                                loaded = load_secret_key(kp, Some(&p)).ok();
                            }
                            let mut tries = 0;
                            while loaded.is_none() && tries < 3 {
                                tries += 1;
                                let Some((p, save)) = ask(
                                    prompts,
                                    kp.display().to_string(),
                                    AuthKind::Passphrase(kp.clone()),
                                )
                                .await
                                else {
                                    break;
                                };
                                if let Ok(k) = load_secret_key(kp, Some(&p)) {
                                    if save {
                                        if let Some(s) = SECRETS.get() {
                                            let _ = s.set_async(passphrase_secret(kp), p).await;
                                        }
                                    }
                                    loaded = Some(k);
                                }
                            }
                            match loaded {
                                Some(k) => k,
                                None => {
                                    errors.push(tf(
                                        "ssh.passphrase_failed",
                                        &[("key", &kp.display())],
                                    ));
                                    continue;
                                }
                            }
                        }
                        Err(e) => {
                            errors.push(format!("{}: {e}", kp.display()));
                            continue;
                        }
                    };
                    let hash = h.best_supported_rsa_hash().await?.flatten();
                    if h.authenticate_publickey(
                        &tg.user,
                        PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                    )
                    .await?
                    .success()
                    {
                        return Ok(());
                    }
                    errors.push(tf("ssh.key_rejected", &[("key", &kp.display())]));
                }
            }
            "password" if offers(russh::MethodKind::Password) => {
                let name = tg.password_secret();
                if let Some(pw) = tg.password_override.clone() {
                    if h.authenticate_password(&tg.user, pw).await?.success() {
                        return Ok(());
                    }
                    errors.push(t("ssh.password_rejected").into());
                    continue;
                }
                let saved_pw = match SECRETS.get() {
                    Some(s) => s.get_async(name.clone()).await.map(|x| x.0),
                    None => None,
                };
                if let Some(pw) = saved_pw {
                    if h.authenticate_password(&tg.user, pw).await?.success() {
                        return Ok(());
                    }
                    errors.push(t("ssh.saved_password_rejected").into());
                }
                for _ in 0..3 {
                    let Some((pw, save)) = ask(prompts, tg.label(), AuthKind::Password).await
                    else {
                        break;
                    };
                    if h.authenticate_password(&tg.user, pw.clone())
                        .await?
                        .success()
                    {
                        if save {
                            if let Some(s) = SECRETS.get() {
                                let _ = s.set_async(name.clone(), pw).await;
                            }
                        }
                        return Ok(());
                    }
                    errors.push(t("ssh.password_rejected").into());
                }
            }
            _ => {}
        }
    }
    // 4. keyboard-interactive (2FA / OTP / PAM): each server prompt goes to the UI, answers are never stored
    if (mode == "auto" || order.iter().any(|m| matches!(*m, "password" | "kbd")))
        && tg.password_override.is_none()
        && offers(russh::MethodKind::KeyboardInteractive)
    {
        use russh::client::KeyboardInteractiveAuthResponse as R;
        let mut r = h
            .authenticate_keyboard_interactive_start(&tg.user, None::<String>)
            .await?;
        let mut rounds = 0;
        loop {
            match r {
                R::Success => return Ok(()),
                R::Failure { .. } => {
                    if rounds > 0 {
                        errors.push(t("ssh.kbd_rejected").into());
                    }
                    break;
                }
                R::InfoRequest {
                    name,
                    instructions,
                    prompts: ps,
                } => {
                    rounds += 1;
                    if rounds > 6 {
                        break;
                    }
                    let head = [name, instructions]
                        .into_iter()
                        .filter(|s| !s.trim().is_empty())
                        .collect::<Vec<_>>()
                        .join("\n");
                    let mut answers = Vec::with_capacity(ps.len());
                    for p in ps {
                        let Some((a, _)) = ask(
                            prompts,
                            tg.label(),
                            AuthKind::Interactive {
                                instructions: head.clone(),
                                prompt: p.prompt.trim().to_string(),
                                echo: p.echo,
                            },
                        )
                        .await
                        else {
                            bail!(tf("ssh.auth_failed", &[("err", &t("ssh.kbd_cancelled"))]))
                        };
                        answers.push(a);
                    }
                    r = h.authenticate_keyboard_interactive_respond(answers).await?;
                }
            }
        }
    }
    if errors.is_empty() {
        errors.push(t("ssh.no_key").into());
    }
    bail!(tf("ssh.auth_failed", &[("err", &errors.join("; "))]))
}

/// One step of "Test connection": 0 DNS, 1 TCP, 2 SSH handshake + host key, 3 authentication.
/// `ok: None` = running.
#[derive(Clone, Debug)]
pub struct TestStep {
    pub idx: u8,
    pub ok: Option<bool>,
    pub ms: u128,
    pub detail: String,
}

/// Diagnose a target step by step (no pooling, no jump/proxy shortcuts: the first hop is tested
/// directly). Each step is bounded by `secs`. Host-key trust and auth prompts go through `prompts`.
pub async fn test_connection(
    tg: &SshTarget,
    prompts: &Prompts,
    secs: u64,
    tx: flume::Sender<TestStep>,
) {
    use std::time::Instant;
    let send = |idx: u8, ok: Option<bool>, ms: u128, detail: String| {
        let _ = tx.send(TestStep {
            idx,
            ok,
            ms,
            detail,
        });
    };
    let lim = Duration::from_secs(secs.max(1));
    let to = |what: &str| tf("ssh.test_timeout", &[("what", &what), ("secs", &secs)]);
    // 1. DNS. A proxied hop lets the proxy resolve the name, so a local lookup failure is not fatal.
    send(0, None, 0, String::new());
    let t0 = Instant::now();
    let via = match crate::proxy::for_ssh(&tg.host, tg.use_proxy) {
        Err(e) => return send(0, Some(false), 0, format!("{e:#}")),
        Ok(v) => v,
    };
    let direct_addr = if via.is_some() {
        let via_detail = if tg.host.parse::<std::net::IpAddr>().is_ok() {
            t("ssh.proxy_ip")
        } else {
            t("ssh.proxy_dns")
        };
        send(0, Some(true), t0.elapsed().as_millis(), via_detail.into());
        None
    } else {
        let addrs =
            match tokio::time::timeout(lim, tokio::net::lookup_host((tg.host.as_str(), tg.port)))
                .await
            {
                Err(_) => return send(0, Some(false), t0.elapsed().as_millis(), to("DNS")),
                Ok(Err(e)) => {
                    return send(0, Some(false), t0.elapsed().as_millis(), format!("{e}"))
                }
                Ok(Ok(a)) => a.collect::<Vec<_>>(),
            };
        let Some(addr) = addrs.first().copied() else {
            return send(
                0,
                Some(false),
                t0.elapsed().as_millis(),
                t("ssh.test_no_address").into(),
            );
        };
        send(
            0,
            Some(true),
            t0.elapsed().as_millis(),
            addr.ip().to_string(),
        );
        Some(addr)
    };
    // 2. TCP
    send(1, None, 0, String::new());
    let t1 = Instant::now();
    let tcp = match via {
        Some(p) => tokio::time::timeout(lim, crate::proxy::connect(&p, &tg.host, tg.port))
            .await
            .map(|r| r.map_err(|e| format!("{e:#}"))),
        None => tokio::time::timeout(lim, tokio::net::TcpStream::connect(direct_addr.unwrap()))
            .await
            .map(|r| {
                r.map_err(|e| match e.kind() {
                    std::io::ErrorKind::ConnectionRefused => t("ssh.test_refused").to_string(),
                    _ => e.to_string(),
                })
            }),
    };
    let tcp = match tcp {
        Err(_) => return send(1, Some(false), t1.elapsed().as_millis(), to("TCP")),
        Ok(Err(e)) => return send(1, Some(false), t1.elapsed().as_millis(), e),
        Ok(Ok(s)) => s,
    };
    let _ = tcp.set_nodelay(true);
    send(
        1,
        Some(true),
        t1.elapsed().as_millis(),
        direct_addr
            .map(|a| a.to_string())
            .unwrap_or_else(|| format!("{}:{}", tg.host, tg.port)),
    );
    // 3. SSH handshake + host key (an unknown key is offered for trust through the normal prompt)
    send(2, None, 0, String::new());
    let t2 = Instant::now();
    let failure = Arc::new(std::sync::Mutex::new(None));
    let seen: Arc<std::sync::Mutex<Option<String>>> = Default::default();
    let cfg = Arc::new(client::Config {
        inactivity_timeout: None,
        preferred: preferred(tg),
        ..Default::default()
    });
    let handler = Handler {
        host: tg.host.clone(),
        port: tg.port,
        known_hosts: tg.known_hosts.clone(),
        prompt: prompts.hostkey.clone(),
        failure: failure.clone(),
        forwards: Default::default(),
        seen: seen.clone(),
        p2p_verified: false,
    };
    // the host-key prompt may wait for the user: allow it beyond the step limit
    let mut h = match tokio::time::timeout(
        Duration::from_secs(120),
        client::connect_stream(cfg, tcp, handler),
    )
    .await
    {
        Err(_) => return send(2, Some(false), t2.elapsed().as_millis(), to("SSH")),
        Ok(Err(e)) => {
            return send(
                2,
                Some(false),
                t2.elapsed().as_millis(),
                failure
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| format!("{e}")),
            )
        }
        Ok(Ok(h)) => h,
    };
    send(
        2,
        Some(true),
        t2.elapsed().as_millis(),
        seen.lock().unwrap().clone().unwrap_or_default(),
    );
    // 4. authentication
    send(3, None, 0, String::new());
    let t3 = Instant::now();
    match tokio::time::timeout(Duration::from_secs(120), authenticate(&mut h, tg, prompts)).await {
        Err(_) => send(3, Some(false), t3.elapsed().as_millis(), to("auth")),
        Ok(Err(e)) => send(3, Some(false), t3.elapsed().as_millis(), format!("{e:#}")),
        Ok(Ok(())) => send(3, Some(true), t3.elapsed().as_millis(), tg.user.clone()),
    }
    let _ = h.disconnect(russh::Disconnect::ByApplication, "", "").await;
}

/// Append `chunk` into `buf` up to `limit` bytes, setting `truncated = true` if any bytes are dropped.
pub(crate) fn append_capped_bytes(
    buf: &mut Vec<u8>,
    chunk: &[u8],
    limit: usize,
    truncated: &mut bool,
) {
    if buf.len() >= limit {
        if !chunk.is_empty() {
            *truncated = true;
        }
        return;
    }
    let rem = limit - buf.len();
    if chunk.len() > rem {
        buf.extend_from_slice(&chunk[..rem]);
        *truncated = true;
    } else {
        buf.extend_from_slice(chunk);
    }
}

/// Lock-free-across-I/O connection pool keyed by target pool key.
/// Never holds the global map mutex while establishing a connection; coalesces concurrent
/// connects for the same key and prunes dead `Weak` entries automatically.
struct ConnPool<T> {
    entries: tokio::sync::Mutex<HashMap<String, std::sync::Weak<T>>>,
    inflight: tokio::sync::Mutex<HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>>,
}

impl<T> Default for ConnPool<T> {
    fn default() -> Self {
        Self {
            entries: tokio::sync::Mutex::new(HashMap::new()),
            inflight: tokio::sync::Mutex::new(HashMap::new()),
        }
    }
}

impl<T> ConnPool<T> {
    async fn get_live(&self, key: &str, is_closed: impl Fn(&T) -> bool) -> Option<Arc<T>> {
        let mut entries = self.entries.lock().await;
        let found = entries
            .get(key)
            .and_then(|w| w.upgrade())
            .filter(|c| !is_closed(c));
        if found.is_none() {
            entries.retain(|_, w| w.strong_count() > 0);
        }
        found
    }

    async fn key_lock(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut inflight = self.inflight.lock().await;
        inflight.retain(|_, w| w.strong_count() > 0);
        if let Some(existing) = inflight.get(key).and_then(|w| w.upgrade()) {
            return existing;
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        inflight.insert(key.to_string(), Arc::downgrade(&lock));
        lock
    }

    async fn get_or_connect<F, Fut>(
        &self,
        key: String,
        reuse: bool,
        is_closed: impl Fn(&T) -> bool,
        dial: F,
    ) -> Result<(Arc<T>, bool)>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<Arc<T>>>,
    {
        if reuse {
            if let Some(c) = self.get_live(&key, &is_closed).await {
                return Ok((c, true));
            }
            // Coalesce concurrent dials for the SAME key without blocking other keys.
            let key_lock = self.key_lock(&key).await;
            let _guard = key_lock.lock().await;
            if let Some(c) = self.get_live(&key, &is_closed).await {
                return Ok((c, true));
            }
            let c = dial().await?;
            let mut entries = self.entries.lock().await;
            entries.retain(|_, w| w.strong_count() > 0);
            entries.insert(key, Arc::downgrade(&c));
            return Ok((c, false));
        }

        // Reuse disabled: dial directly without holding the pool lock, then update latest weak ref.
        let c = dial().await?;
        let mut entries = self.entries.lock().await;
        entries.retain(|_, w| w.strong_count() > 0);
        entries.insert(key, Arc::downgrade(&c));
        Ok((c, false))
    }
}

/// Connection reuse (PRD: multiplexing): one SSH connection per user@host:port (+jump chain).
static POOL: std::sync::LazyLock<ConnPool<Conn>> = std::sync::LazyLock::new(Default::default);
pub static REUSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// Session-only ls/grep colors. Does not rewrite remote shell rc files.
pub static STYLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Remote command that starts an interactive shell with color aliases for this session only.
/// Bash and zsh get a temporary rc file. Alpine and other systems without bash keep `$SHELL`
/// (BusyBox ash reads `$ENV` on interactive startup) instead of failing on `bash: not found`.
pub fn style_shell_command() -> String {
    r#"if [ -n "$ZSH_VERSION" ] || [ "$(basename "${SHELL:-}")" = zsh ]; then
  d=$(mktemp -d /tmp/shellax-style.XXXXXX 2>/dev/null) || d=$(mktemp -d) || exec "${SHELL:-/bin/sh}" -l
  printf '%s\n' '[ -f "$HOME/.zshenv" ] && . "$HOME/.zshenv"' > "$d/.zshenv"
  cat > "$d/.zshrc" << 'END'
[ -f "$HOME/.zshrc" ] && . "$HOME/.zshrc"
if command -v dircolors >/dev/null 2>&1; then eval "$(dircolors -b 2>/dev/null)"; fi
alias ls='ls --color=auto'
alias ll='ls -alF --color=auto'
alias grep='grep --color=auto'
alias egrep='egrep --color=auto'
alias fgrep='fgrep --color=auto'
END
  ZDOTDIR="$d" exec zsh -i
fi
if command -v bash >/dev/null 2>&1; then
  f=$(mktemp /tmp/shellax-style.XXXXXX 2>/dev/null) || f=$(mktemp) || exec "${SHELL:-/bin/sh}" -l
  cat > "$f" << 'END'
[ -f /etc/profile ] && . /etc/profile
[ -f ~/.bashrc ] && . ~/.bashrc
if command -v dircolors >/dev/null 2>&1; then eval "$(dircolors -b 2>/dev/null)"; fi
alias ls='ls --color=auto'
alias ll='ls -alF --color=auto'
alias grep='grep --color=auto'
alias egrep='egrep --color=auto'
alias fgrep='fgrep --color=auto'
END
  exec bash --rcfile "$f" -i
fi
f=$(mktemp /tmp/shellax-style.XXXXXX 2>/dev/null) || f=$(mktemp) || exec "${SHELL:-/bin/sh}" -l
cat > "$f" << 'END'
if command -v dircolors >/dev/null 2>&1; then eval "$(dircolors -b 2>/dev/null)"; fi
alias ls='ls --color=auto'
alias ll='ls -alF --color=auto'
alias grep='grep --color=auto'
alias egrep='egrep --color=auto'
alias fgrep='fgrep --color=auto'
END
ENV="$f" exec "${SHELL:-/bin/sh}" -l -i
"#.to_string()
}

/// A live pooled connection for this target, if one exists. Never connects.
pub async fn pooled(t: &SshTarget) -> Option<Arc<Conn>> {
    POOL.get_live(&t.pool_key(), |c| c.is_closed()).await
}

pub async fn connect_shared(t: &SshTarget, prompts: &Prompts) -> Result<(Arc<Conn>, bool)> {
    let key = t.pool_key();
    let reuse = REUSE.load(Ordering::Relaxed);
    POOL.get_or_connect(key, reuse, |c| c.is_closed(), || connect(t, prompts))
        .await
}

/// Runtime knobs set from the settings page (ssh.keepalive_secs / connect_timeout_secs / host_key_policy).
pub static KEEPALIVE_SECS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(30);
pub static CONNECT_TIMEOUT_SECS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(15);
/// 0 = ask on unknown keys (TOFU prompt), 1 = strict (reject unknown), 2 = accept-new (save without asking).
pub static HOST_KEY_POLICY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Remote history fetch: bash and zsh history, newest 2000 lines each.
const HISTORY_CMD: &str = "for f in ~/.bash_history ~/.zsh_history; do [ -r \"$f\" ] && tail -n 2000 \"$f\"; done 2>/dev/null";

/// Auto-reconnect after an unexpected disconnect (ssh.reconnect).
pub static RECONNECT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// Policy service port on this machine (0 = none) and its token, for remote hook forwarding.
pub static POLICY_ENDPOINT: StdMutex<Option<(u16, String)>> = StdMutex::new(None);

/// Start connecting in the background and return the Session immediately (non-blocking).
/// Connection progress/errors are shown in the terminal and in `Session::conn_error`.
pub fn spawn_ssh(
    rt: &tokio::runtime::Handle,
    target: SshTarget,
    size: Size,
    prompts: Prompts,
) -> Arc<Session> {
    let (session, out_tx, from_ui) = Session::new(size);
    let s = session.clone();
    let _ = out_tx.send(
        format!(
            "{}\r\n",
            tf("ssh.connecting", &[("target", &target.label())])
        )
        .into_bytes(),
    );
    rt.spawn(async move {
        let mut attempt = 0u32;
        loop {
            let res = run_shell(&target, &prompts, &s, &out_tx, &from_ui, attempt > 0).await;
            s.connected.store(false, Ordering::Release);
            if matches!(res, Ok(ShellEnd::Exited) | Ok(ShellEnd::UiGone)) { break; }
            let retryable = match &res { Ok(_) => true, Err(e) => attempt > 0 && !is_fatal(e) };
            if retryable && RECONNECT.load(Ordering::Relaxed) && attempt < 5 {
                attempt += 1;
                let wait = 2u64.pow(attempt.min(4));
                if let Err(e) = &res { let _ = out_tx.send(format!("\r\n\x1b[33m[ssh] {e:#}\x1b[0m").into_bytes()); }
                let _ = out_tx.send(format!("\r\n\x1b[33m[ssh] {}\x1b[0m\r\n", tf("ssh.reconnecting", &[("secs", &wait), ("n", &attempt)])).into_bytes());
                s.poke();
                // wait, but stop if the UI closes the pane (keystrokes while waiting are dropped)
                let sleep = tokio::time::sleep(Duration::from_secs(wait));
                tokio::pin!(sleep);
                let mut gone = false;
                loop { tokio::select! { _ = &mut sleep => break, m = from_ui.recv_async() => if m.is_err() || matches!(m, Ok(BackendMsg::Close)) { gone = true; break } } }
                if gone { break; }
                continue;
            }
            let msg = match res { Ok(_) => t("ssh.connection_lost").to_string(), Err(e) => format!("{e:#}") };
            let _ = out_tx.send(format!("\r\n\x1b[31m[ssh] {msg}\x1b[0m\r\n").into_bytes());
            *s.conn_error.lock().unwrap() = Some(msg);
            s.poke();
            break;
        }
        // dropping out_tx ends the parser thread -> exited
    });
    session
}

fn is_fatal(e: &anyhow::Error) -> bool {
    let m = format!("{e:#}");
    // authentication / host-key problems will not fix themselves
    let auth = tf("ssh.auth_failed", &[("err", &"")]);
    m.contains(t("ssh.user_rejected")) || m.contains("known_hosts") || m.starts_with(auth.trim())
}

enum ShellEnd {
    Exited,
    Lost,
    UiGone,
}

/// How an interactive SSH PTY channel should be started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellLaunch {
    RequestShell,
    Exec(String),
}

/// Decide how to start the interactive shell channel for `target`.
///
/// Windows OpenSSH targets skip POSIX-only `tmux_command` and `style_shell_command()`,
/// using a clean `request_shell()` by default (or the explicitly requested Windows shell).
pub fn shell_launch_mode(target: &SshTarget, is_windows: bool, style: bool) -> ShellLaunch {
    if target.p2p.is_some() {
        return ShellLaunch::RequestShell;
    }
    if is_windows {
        return match target
            .shell
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("powershell") | Some("pwsh") => ShellLaunch::Exec("powershell.exe -NoLogo".into()),
            Some("cmd") => ShellLaunch::Exec("cmd.exe".into()),
            _ => ShellLaunch::RequestShell,
        };
    }
    match &target.tmux {
        Some(name) => ShellLaunch::Exec(tmux_command(name)),
        None if style => ShellLaunch::Exec(style_shell_command()),
        None => ShellLaunch::RequestShell,
    }
}

/// Output stream encoding for SSH terminal channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputEncoding {
    #[default]
    Utf8,
    Gbk,
}

impl OutputEncoding {
    pub fn from_target(target: &SshTarget) -> Self {
        if target.is_gbk() {
            Self::Gbk
        } else {
            Self::Utf8
        }
    }
}

/// Streaming output decoder converting SSH channel bytes to UTF-8 for the terminal grid.
///
/// - `Utf8` passes bytes through untouched.
/// - `Gbk` preserves ASCII (including ANSI/VT escape sequences), buffers trailing GBK lead bytes
///   (`0x81..=0xFE`) across chunk boundaries, accepts valid UTF-8 runs transparently (for modern
///   ConPTY hosts), and gracefully handles legacy CP936/GBK byte pairs without corrupting the grid.
#[derive(Debug, Default)]
pub struct OutputDecoder {
    encoding: OutputEncoding,
    pending: Option<u8>,
}

impl OutputDecoder {
    pub fn new(encoding: OutputEncoding) -> Self {
        Self {
            encoding,
            pending: None,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        if self.encoding == OutputEncoding::Utf8 || (chunk.is_empty() && self.pending.is_none()) {
            return chunk.to_vec();
        }
        let mut buf;
        let data: &[u8] = if let Some(lead) = self.pending.take() {
            buf = Vec::with_capacity(1 + chunk.len());
            buf.push(lead);
            buf.extend_from_slice(chunk);
            &buf
        } else {
            chunk
        };
        // Fast path: pure ASCII or complete valid UTF-8 passes straight through.
        if data.is_ascii() || std::str::from_utf8(data).is_ok() {
            return data.to_vec();
        }
        let mut out = Vec::with_capacity(data.len());
        let mut i = 0;
        while i < data.len() {
            let b = data[i];
            if b < 0x80 {
                out.push(b);
                i += 1;
                continue;
            }
            // Check if a contiguous non-ASCII slice starting here is valid UTF-8.
            let mut end = i;
            while end < data.len() && data[end] >= 0x80 {
                end += 1;
            }
            let slice = &data[i..end];
            if let Ok(valid_utf8) = std::str::from_utf8(slice) {
                out.extend_from_slice(valid_utf8.as_bytes());
                i = end;
                continue;
            }
            // Decode as GBK (CP936) double-byte pairs directly from `data` so trail bytes
            // in the ASCII range `0x40..=0x7E` are consumed together with their lead byte.
            while i < data.len() && data[i] >= 0x80 {
                let lead = data[i];
                if (0x81..=0xFE).contains(&lead) {
                    if i + 1 == data.len() {
                        // Incomplete double-byte sequence at the end of the chunk: wait for next chunk.
                        self.pending = Some(lead);
                        i += 1;
                        break;
                    }
                    let trail = data[i + 1];
                    if (0x40..=0xFE).contains(&trail) && trail != 0x7F {
                        let ch = decode_gbk_pair(lead, trail);
                        let mut utf8 = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut utf8).as_bytes());
                        i += 2;
                        continue;
                    }
                }
                out.extend_from_slice("\u{FFFD}".as_bytes());
                i += 1;
            }
        }
        out
    }

    pub fn flush(&mut self) -> Vec<u8> {
        if self.pending.take().is_some() {
            "\u{FFFD}".as_bytes().to_vec()
        } else {
            Vec::new()
        }
    }
}

/// Decode a single GBK (CP936) double-byte pair into a Unicode scalar value.
/// Maps fullwidth ASCII (`0xA3 0xA1..=0xFE`) and common CJK punctuation (`0xA1`) natively;
/// other legacy glyphs degrade cleanly to U+FFFD until full `encoding_rs::GBK` is wired in Wave 2.
fn decode_gbk_pair(lead: u8, trail: u8) -> char {
    match (lead, trail) {
        (0xA1, 0xA1) => '\u{3000}', // Ideographic space
        (0xA1, 0xA2) => '、',
        (0xA1, 0xA3) => '。',
        (0xA1, 0xA4) => '·',
        (0xA1, 0xAA) => '—',
        (0xA1, 0xAD) => '…',
        (0xA1, 0xAE) => '‘',
        (0xA1, 0xAF) => '’',
        (0xA1, 0xB0) => '“',
        (0xA1, 0xB1) => '”',
        (0xA1, 0xB6) => '《',
        (0xA1, 0xB7) => '》',
        (0xA1, 0xBE) => '【',
        (0xA1, 0xBF) => '】',
        (0xA3, 0xA1..=0xFE) => {
            char::from_u32(0xFF01 + (trail - 0xA1) as u32).unwrap_or('\u{FFFD}')
        }
        _ => '\u{FFFD}',
    }
}

async fn run_shell(
    target: &SshTarget,
    prompts: &Prompts,
    s: &Arc<Session>,
    out_tx: &flume::Sender<Vec<u8>>,
    from_ui: &flume::Receiver<BackendMsg>,
    reconnect: bool,
) -> Result<ShellEnd> {
    let (conn, reused) = connect_shared(target, prompts).await?;
    if reused {
        let _ = out_tx.send(format!("{}\r\n", t("ssh.reused")).into_bytes());
    }
    if reconnect {
        let _ = out_tx.send(RECONNECT_MODE_RESET.to_vec());
        let _ =
            out_tx.send(format!("\x1b[32m[ssh] {}\x1b[0m\r\n", t("ssh.reconnected")).into_bytes());
    }
    let is_windows = match target.os {
        Some(crate::hosts::HostOs::Windows) => true,
        Some(crate::hosts::HostOs::Linux | crate::hosts::HostOs::Macos) => false,
        None | Some(crate::hosts::HostOs::Auto) => conn.is_windows().await,
    };
    // remote history on a separate exec channel (read-only, best effort; POSIX shells only)
    if !is_windows && target.p2p_session_id.is_none() && s.history_seed.lock().unwrap().is_none() {
        if let Ok((_, body)) = conn.exec(HISTORY_CMD, Duration::from_secs(3)).await {
            *s.history_seed.lock().unwrap() = Some(String::from_utf8_lossy(&body).into_owned());
        }
    }
    // remote agent hooks → local policy service (reverse forward + endpoint file on POSIX remotes)
    if target.remote_hooks && !is_windows && !reused {
        let ep = POLICY_ENDPOINT.lock().unwrap().clone();
        if let Some((lport, token)) = ep {
            match conn
                .remote_forward("127.0.0.1", 0, "127.0.0.1", lport)
                .await
            {
                Ok(rport) => {
                    let host = if target.host.is_empty() {
                        target.label()
                    } else {
                        target.host.clone()
                    };
                    let body = serde_json::json!({"url": format!("http://127.0.0.1:{rport}"), "token": token, "pid": 0, "host": host}).to_string();
                    let ok = conn
                        .write_file(".local/share/shellax/policy-endpoint.json", body.as_bytes())
                        .await
                        .is_ok();
                    let _ = out_tx.send(
                        format!(
                            "\x1b[2m[shellax] {}\x1b[0m\r\n",
                            tf(
                                if ok {
                                    "ssh.remote_hooks_on"
                                } else {
                                    "ssh.remote_hooks_write_failed"
                                },
                                &[("port", &rport)]
                            )
                        )
                        .into_bytes(),
                    );
                }
                Err(e) => {
                    let _ = out_tx.send(
                        format!(
                            "\x1b[33m[shellax] {}\x1b[0m\r\n",
                            tf("ssh.remote_hooks_failed", &[("err", &e)])
                        )
                        .into_bytes(),
                    );
                }
            }
        }
    }
    let ch = conn.handle.channel_open_session().await?;
    if target.agent_forward {
        let _ = ch.agent_forward(false).await;
    }
    if target.remote_hooks && !is_windows {
        let _ = ch.set_env(false, "SHELLAX_HOST", target.host.clone()).await;
    }
    if let Some(pid) = target.pane_id.as_ref().filter(|s| !s.is_empty()) {
        let _ = ch.set_env(false, "SHELLAX_PANE", pid.clone()).await;
    }
    if let Some(sid) = target.p2p_session_id.as_ref().filter(|s| !s.is_empty()) {
        let _ = ch.set_env(false, "SHELLAX_SESSION", sid.clone()).await;
    }
    if target.p2p.is_some() {
        if let Some(sh) = target
            .shell
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        {
            let _ = ch.set_env(false, "SHELLAX_SHELL", sh.to_string()).await;
        }
    }
    let sz = s.size();
    let mut last_sent_size = (sz.cols as u16, sz.rows as u16);
    ch.request_pty(
        false,
        "xterm-256color",
        sz.cols as u32,
        sz.rows as u32,
        0,
        0,
        &[],
    )
    .await?;
    match shell_launch_mode(target, is_windows, STYLE.load(Ordering::Relaxed)) {
        ShellLaunch::Exec(cmd) => ch.exec(false, cmd).await?,
        ShellLaunch::RequestShell => ch.request_shell(false).await?,
    }
    let (mut rd, wr) = ch.split();
    s.connected.store(true, Ordering::Release);
    *s.conn_error.lock().unwrap() = None;
    if !reconnect {
        if target.p2p_session_id.is_some() {
            let _ = out_tx.send(b"\x1b[0m\x1b[?1049l\x1b[2J\x1b[3J\x1b[H".to_vec());
        } else {
            let _ = out_tx.send(b"\x1b[2K\r".to_vec());
        }
    }
    let mut decoder = OutputDecoder::new(OutputEncoding::from_target(target));
    let mut exited = false;
    loop {
        tokio::select! {
            m = from_ui.recv_async() => match m {
                Ok(BackendMsg::Input(b)) => { if wr.data_bytes(b).await.is_err() { return Ok(ShellEnd::Lost) } }
                Ok(BackendMsg::Resize { cols, rows }) => {
                    if (cols, rows) != last_sent_size {
                        last_sent_size = (cols, rows);
                        let _ = wr.window_change(cols as u32, rows as u32, 0, 0).await;
                    }
                }
                Ok(BackendMsg::Close) | Err(_) => return Ok(ShellEnd::UiGone),
            },
            m = rd.wait() => match m {
                Some(ChannelMsg::Data { data }) => {
                    let decoded = decoder.push(&data);
                    if !decoded.is_empty() {
                        let _ = out_tx.send(decoded);
                    }
                }
                Some(ChannelMsg::ExtendedData { data, .. }) => {
                    let decoded = decoder.push(&data);
                    if !decoded.is_empty() {
                        let _ = out_tx.send(decoded);
                    }
                }
                Some(ChannelMsg::ExitStatus { .. }) | Some(ChannelMsg::ExitSignal { .. }) => exited = true,
                Some(ChannelMsg::Eof) => {
                    let rem = decoder.flush();
                    if !rem.is_empty() {
                        let _ = out_tx.send(rem);
                    }
                    if exited { return Ok(ShellEnd::Exited) }
                }
                Some(ChannelMsg::Close) => {
                    let rem = decoder.flush();
                    if !rem.is_empty() {
                        let _ = out_tx.send(rem);
                    }
                    return Ok(if exited || !conn.is_closed() { ShellEnd::Exited } else { ShellEnd::Lost });
                }
                None => return Ok(if exited { ShellEnd::Exited } else { ShellEnd::Lost }),
                _ => {}
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn style_command_colors_ls_without_editing_bashrc() {
        let c = style_shell_command();
        assert!(c.contains("alias ls='ls --color=auto'"));
        assert!(c.contains("alias ll='ls -alF --color=auto'"));
        assert!(!c.contains(">>"), "must not append to the remote shell rc");
        assert!(c.contains(". ~/.bashrc"));
        assert!(c.contains("command -v bash"), "bash is optional");
        assert!(
            c.contains("ENV=\"$f\" exec \"${SHELL:-/bin/sh}\" -l -i"),
            "systems without bash, such as Alpine ash, must keep the account shell"
        );
    }

    #[test]
    fn windows_target_skips_posix_style_and_tmux() {
        let t = SshTarget {
            host: "10.0.0.5".into(),
            port: 22,
            user: "Administrator".into(),
            tmux: Some("shellax-1".into()),
            os: Some(crate::hosts::HostOs::Windows),
            ..Default::default()
        };
        assert_eq!(shell_launch_mode(&t, true, true), ShellLaunch::RequestShell);

        let ps = SshTarget {
            shell: Some("powershell".into()),
            ..t.clone()
        };
        assert_eq!(
            shell_launch_mode(&ps, true, true),
            ShellLaunch::Exec("powershell.exe -NoLogo".into())
        );

        let cmd = SshTarget {
            shell: Some("cmd".into()),
            ..t.clone()
        };
        assert_eq!(
            shell_launch_mode(&cmd, true, true),
            ShellLaunch::Exec("cmd.exe".into())
        );

        // Linux target keeps tmux and style_shell_command intact
        let linux = SshTarget {
            os: Some(crate::hosts::HostOs::Linux),
            tmux: None,
            ..t
        };
        assert!(matches!(
            shell_launch_mode(&linux, false, true),
            ShellLaunch::Exec(c) if c.contains("alias ls=")
        ));
        assert_eq!(
            shell_launch_mode(&linux, false, false),
            ShellLaunch::RequestShell
        );
    }

    #[test]
    fn output_decoder_handles_utf8_and_split_gbk_chunks() {
        let mut utf8 = OutputDecoder::new(OutputEncoding::Utf8);
        assert_eq!(utf8.push("hello 中文".as_bytes()), "hello 中文".as_bytes());

        let mut gbk = OutputDecoder::new(OutputEncoding::Gbk);
        // ANSI escapes and ASCII pass through intact
        assert_eq!(gbk.push(b"\x1b[32mC:\\>\x1b[0m"), b"\x1b[32mC:\\>\x1b[0m");
        // Split GBK fullwidth 'Ａ' (0xA3 0xC1) across two SSH chunks
        assert_eq!(gbk.push(&[0xA3]), b"");
        assert_eq!(gbk.push(&[0xC1, b'!']), "Ａ!".as_bytes());
        // GBK pair with ASCII-range trail byte 0x40..=0x7E must consume trail byte without leaking '@'
        assert_eq!(gbk.push(&[0x81, 0x40, b'!']), "\u{FFFD}!".as_bytes());
        // Split GBK pair whose trail byte is 0x40 across chunks
        assert_eq!(gbk.push(&[0x81]), b"");
        assert_eq!(gbk.push(&[0x40, b'!']), "\u{FFFD}!".as_bytes());
        // High-trail GBK pair followed immediately by ASCII-range-trail GBK pair
        assert_eq!(gbk.push(&[0xA3, 0xC1, 0x81, 0x40]), "Ａ\u{FFFD}".as_bytes());
        // Valid UTF-8 emitted by ConPTY still passes through cleanly in GBK mode
        assert_eq!(gbk.push("正常UTF8".as_bytes()), "正常UTF8".as_bytes());
        // Trailing lone lead byte flushes cleanly to replacement char
        assert_eq!(gbk.push(&[0xB0]), b"");
        assert_eq!(gbk.flush(), "\u{FFFD}".as_bytes());
    }

    #[tokio::test]
    async fn conn_pool_does_not_block_other_hosts_and_coalesces_same_key() {
        use std::sync::atomic::AtomicUsize;

        let pool: Arc<ConnPool<usize>> = Arc::new(ConnPool::default());
        let gate = Arc::new(tokio::sync::Notify::new());
        let a_started = Arc::new(tokio::sync::Notify::new());
        let a_dials = Arc::new(AtomicUsize::new(0));

        // 1. Start a slow/blocked connect for host A
        let p_a = pool.clone();
        let gate_a = gate.clone();
        let started_a = a_started.clone();
        let dials_a = a_dials.clone();
        let task_a1 = tokio::spawn(async move {
            p_a.get_or_connect(
                "user@host-a:22".into(),
                true,
                |_| false,
                || async move {
                    dials_a.fetch_add(1, Ordering::SeqCst);
                    started_a.notify_one();
                    gate_a.notified().await;
                    Ok(Arc::new(101usize))
                },
            )
            .await
        });

        a_started.notified().await;

        // 2. While host A is blocked in dial(), host B MUST connect immediately without waiting!
        let (conn_b, reused_b) = tokio::time::timeout(
            Duration::from_millis(200),
            pool.get_or_connect("user@host-b:22".into(), true, |_| false, || async {
                Ok(Arc::new(202usize))
            }),
        )
        .await
        .expect("host B must not be blocked by host A dial")
        .unwrap();
        assert_eq!(*conn_b, 202);
        assert!(!reused_b);

        // 3. A second concurrent connect for host A coalesces onto task_a1's dial
        let p_a2 = pool.clone();
        let dials_a2 = a_dials.clone();
        let task_a2 = tokio::spawn(async move {
            p_a2.get_or_connect(
                "user@host-a:22".into(),
                true,
                |_| false,
                || async move {
                    dials_a2.fetch_add(1, Ordering::SeqCst);
                    Ok(Arc::new(999usize))
                },
            )
            .await
        });
        tokio::task::yield_now().await;

        // Release host A
        gate.notify_waiters();
        let (conn_a1, reused_a1) = task_a1.await.unwrap().unwrap();
        let (conn_a2, reused_a2) = task_a2.await.unwrap().unwrap();
        assert_eq!(*conn_a1, 101);
        assert!(!reused_a1);
        assert_eq!(*conn_a2, 101);
        assert!(reused_a2, "concurrent same-key dial must reuse connection");
        assert_eq!(a_dials.load(Ordering::SeqCst), 1);

        // 4. Dead Weak entries are pruned when all Arcs are dropped
        drop(conn_b);
        assert!(pool.get_live("user@host-b:22", |_| false).await.is_none());
        let entries = pool.entries.lock().await;
        assert!(!entries.contains_key("user@host-b:22"));
    }

    #[test]
    fn append_capped_bytes_truncates_at_limit() {
        let mut buf = Vec::new();
        let mut truncated = false;
        append_capped_bytes(&mut buf, b"hello ", 10, &mut truncated);
        assert!(!truncated);
        append_capped_bytes(&mut buf, b"world!!!", 10, &mut truncated);
        assert!(truncated);
        assert_eq!(&buf, b"hello worl");
        append_capped_bytes(&mut buf, b"more", 10, &mut truncated);
        assert_eq!(&buf, b"hello worl");
    }

    #[test]
    fn tmux_command_enables_session_mouse_and_hides_status() {
        let cmd = tmux_command("shellax-1");
        assert!(cmd.contains("set-option -q status off"));
        assert!(cmd.contains("set-option -q mouse on"));
        assert!(!cmd.contains(" -g "));
    }

    #[test]
    fn reconnect_mode_reset_clears_alt_screen_and_input_modes() {
        use alacritty_terminal::grid::Dimensions;
        use alacritty_terminal::term::TermMode;
        use std::sync::atomic::Ordering;

        let (sess, out, _rx) = crate::term::Session::new(crate::term::Size { cols: 40, rows: 5 });
        let wait_bytes = |target: usize| {
            let t0 = std::time::Instant::now();
            while (sess.bytes.load(Ordering::Relaxed) as usize) < target && t0.elapsed().as_secs() < 3 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };

        let setup = b"line1\r\nline2\r\nline3\r\nline4\r\nline5\r\nline6\r\n\
            \x1b[?1049h\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1004h\x1b[?1006h\x1b[?1h\x1b[?2004h\x1b[?25l";
        out.send(setup.to_vec()).unwrap();
        wait_bytes(setup.len());

        {
            let t = sess.term.lock().unwrap();
            let m = *t.mode();
            assert!(m.contains(TermMode::ALT_SCREEN));
            assert!(m.intersects(TermMode::MOUSE_MODE));
            assert!(m.contains(TermMode::APP_CURSOR));
            assert!(m.contains(TermMode::BRACKETED_PASTE));
            assert!(m.contains(TermMode::FOCUS_IN_OUT));
            assert!(!m.contains(TermMode::SHOW_CURSOR));
        }

        out.send(RECONNECT_MODE_RESET.to_vec()).unwrap();
        wait_bytes(setup.len() + RECONNECT_MODE_RESET.len());

        let t = sess.term.lock().unwrap();
        let m = *t.mode();
        assert!(!m.contains(TermMode::ALT_SCREEN));
        assert!(!m.intersects(TermMode::MOUSE_MODE));
        assert!(!m.contains(TermMode::APP_CURSOR));
        assert!(!m.contains(TermMode::BRACKETED_PASTE));
        assert!(!m.contains(TermMode::FOCUS_IN_OUT));
        assert!(m.contains(TermMode::SHOW_CURSOR));
        assert!(t.grid().history_size() > 0, "primary scrollback must be preserved");
    }
}
