use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use shellax_host::RemoteHostRuntime;
use shellax_p2p::auth::{HostAuthGate, HostPasswordHash, RemoteAccessMode, TrustedPeerStore};
use shellax_p2p::discovery::{spawn_discovery, DiscoveryEvent, LocalNodeStatus};
use shellax_p2p::network::NetworkRouteMode;
use shellax_p2p::node::P2pNode;
use shellax_p2p_proto::signaling::{AccessModeHint, HostCapabilities, HostOsKind};
use shellax_p2p_proto::uri::ServerUri;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonConfig {
    pub server_uri: String,
    pub alias: String,
    pub node_secret_hex: String,
    pub password_hash: Option<HostPasswordHash>,
    #[serde(default)]
    pub network_mode: NetworkRouteMode,
    #[serde(default)]
    pub allowed_dirs: Vec<String>,
}

fn default_config_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("shellax-daemon");
        }
    }
    #[cfg(windows)]
    if let Ok(app) = std::env::var("APPDATA") {
        return PathBuf::from(app).join("shellax-daemon");
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join(".config")
        .join("shellax-daemon")
}

fn default_config_path() -> PathBuf {
    default_config_dir().join("daemon.toml")
}

fn write_private_file(path: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut opts = OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(content)?;
    }
    std::fs::rename(tmp, path)?;
    Ok(())
}

pub fn build_daemon_config(
    server_uri: &str,
    password: &str,
    alias: Option<String>,
    allowed_dirs: Vec<String>,
) -> Result<DaemonConfig> {
    let _ = ServerUri::parse(server_uri).context("invalid shellax:// URI")?;
    let hash = HostPasswordHash::create(password)?;
    let mut sk = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut sk);
    let alias = alias
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("HOSTNAME")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "ShellAX-Headless".into());
    Ok(DaemonConfig {
        server_uri: server_uri.trim().to_string(),
        alias,
        node_secret_hex: hex::encode(sk),
        password_hash: Some(hash),
        network_mode: NetworkRouteMode::Auto,
        allowed_dirs,
    })
}

pub fn render_systemd_unit(exec_path: &Path, config_path: &Path) -> String {
    format!(
        "[Unit]\n\
Description=ShellAX Headless P2P Remote Host Daemon\n\
After=network-online.target\n\
Wants=network-online.target\n\
\n\
[Service]\n\
Type=simple\n\
ExecStart={} run --config {}\n\
Restart=on-failure\n\
RestartSec=3\n\
NoNewPrivileges=yes\n\
PrivateTmp=yes\n\
\n\
[Install]\n\
WantedBy=default.target\n",
        exec_path.display(),
        config_path.display()
    )
}

pub fn render_launchd_plist(exec_path: &Path, config_path: &Path) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>me.daxiang.shellax-daemon</string>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
    <string>run</string>
    <string>--config</string>
    <string>{}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
</dict>
</plist>
"#,
        exec_path.display(),
        config_path.display()
    )
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into()))
        .init();

    let args: Vec<String> = std::env::args().collect();
    let sub = args.get(1).map(String::as_str).unwrap_or("run");

    match sub {
        "init" => cmd_init(&args[2..]),
        "run" => cmd_run(&args[2..]).await,
        "install-service" => cmd_install_service(&args[2..]),
        "--help" | "-h" | "help" => {
            print_usage();
            Ok(())
        }
        other => bail!("unknown subcommand '{other}' (expected init, run, or install-service)"),
    }
}

fn print_usage() {
    println!(
        "shellax-daemon <init|run|install-service>\n\
         \n\
         init --uri <shellax://...> --password <pw> [--alias <name>] [--allowed-dirs <d1,d2>] [--config <path>]\n\
         run [--config <path>]\n\
         install-service [--config <path>] [--print-only]"
    );
}

fn flag_val<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == key)
        .map(|w| w[1].as_str())
}

fn cmd_init(args: &[String]) -> Result<()> {
    let uri = flag_val(args, "--uri")
        .map(String::from)
        .or_else(|| std::env::var("SHELLAX_SERVER_URI").ok())
        .ok_or_else(|| anyhow!("missing --uri <shellax://...> or SHELLAX_SERVER_URI"))?;
    let pw = flag_val(args, "--password")
        .map(String::from)
        .or_else(|| std::env::var("SHELLAX_HOST_PASSWORD").ok())
        .ok_or_else(|| anyhow!("missing --password <pw> or SHELLAX_HOST_PASSWORD"))?;
    let alias = flag_val(args, "--alias").map(String::from);
    let dirs = flag_val(args, "--allowed-dirs")
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let cfg_path = flag_val(args, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(default_config_path);

    let cfg = build_daemon_config(&uri, &pw, alias, dirs)?;
    let peer_id = parse_peer_id_from_hex(&cfg.node_secret_hex)?;
    write_private_file(&cfg_path, toml::to_string_pretty(&cfg)?.as_bytes())?;
    println!(
        "Initialized shellax-daemon config at {}\nAlias: {}\nShort ID: {}",
        cfg_path.display(),
        cfg.alias,
        peer_id.short_id()
    );
    Ok(())
}

fn cmd_install_service(args: &[String]) -> Result<()> {
    let cfg_path = flag_val(args, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(default_config_path);
    let print_only = args.iter().any(|a| a == "--print-only");
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("shellax-daemon"));

    if cfg!(target_os = "macos") {
        let plist = render_launchd_plist(&exe, &cfg_path);
        if print_only {
            println!("{plist}");
            return Ok(());
        }
        let target = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("HOME not set"))?
            .join("Library/LaunchAgents/me.daxiang.shellax-daemon.plist");
        write_private_file(&target, plist.as_bytes())?;
        println!("Installed launchd plist at {}", target.display());
    } else {
        let unit = render_systemd_unit(&exe, &cfg_path);
        if print_only {
            println!("{unit}");
            return Ok(());
        }
        let target = default_config_dir()
            .parent()
            .unwrap_or_else(|| Path::new("/tmp"))
            .join("systemd/user/shellax-daemon.service");
        write_private_file(&target, unit.as_bytes())?;
        println!(
            "Installed systemd user unit at {}\nRun: systemctl --user enable --now shellax-daemon",
            target.display()
        );
    }
    Ok(())
}

fn parse_peer_id_from_hex(secret_hex: &str) -> Result<shellax_p2p_proto::peer::PeerId> {
    let raw = hex::decode(secret_hex.trim())?;
    if raw.len() != 32 {
        bail!("node_secret_hex must decode to 32 bytes");
    }
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&raw);
    Ok(shellax_p2p::node::peer_id_from_secret(&seed))
}

async fn cmd_run(args: &[String]) -> Result<()> {
    let cfg_path = flag_val(args, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(default_config_path);

    let cfg: DaemonConfig = if cfg_path.exists() {
        let raw = std::fs::read_to_string(&cfg_path)
            .with_context(|| format!("reading {}", cfg_path.display()))?;
        toml::from_str(&raw)?
    } else {
        let uri = std::env::var("SHELLAX_SERVER_URI")
            .context("no daemon.toml found and SHELLAX_SERVER_URI not set")?;
        let pw = std::env::var("SHELLAX_HOST_PASSWORD")
            .context("SHELLAX_HOST_PASSWORD must be set in unattended env mode")?;
        let alias = std::env::var("SHELLAX_ALIAS").ok();
        let dirs = std::env::var("SHELLAX_ALLOWED_DIRS")
            .ok()
            .map(|s| {
                s.split(',')
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        build_daemon_config(&uri, &pw, alias, dirs)?
    };

    let uri = ServerUri::parse(&cfg.server_uri)?;
    let secret_vec = hex::decode(cfg.node_secret_hex.trim())?;
    anyhow::ensure!(secret_vec.len() == 32, "invalid node_secret_hex");
    let mut node_secret = [0u8; 32];
    node_secret.copy_from_slice(&secret_vec);
    let peer_id = shellax_p2p::node::peer_id_from_secret(&node_secret);

    let trusted_path = cfg_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("trusted_peers.toml");
    let gate = HostAuthGate::new(peer_id, TrustedPeerStore::load_or_empty(trusted_path), None);
    gate.set_host_enabled(true);
    gate.set_access_mode(RemoteAccessMode::PasswordOnly);
    gate.set_password_hash(cfg.password_hash.clone());

    let node = P2pNode::bind(node_secret, Some(&uri), cfg.network_mode).await?;
    let allowed_dirs: Vec<PathBuf> = cfg.allowed_dirs.iter().map(PathBuf::from).collect();
    let host_runtime = RemoteHostRuntime::new(gate, cfg.alias.clone(), allowed_dirs);
    let _accept_task = host_runtime.start_accept_loop(&node);

    let (ev_tx, ev_rx) = flume::unbounded();
    let initial_status = LocalNodeStatus {
        alias: cfg.alias.clone(),
        os: current_os(),
        arch: std::env::consts::ARCH.into(),
        host_enabled: true,
        access_mode: AccessModeHint::PasswordOnly,
        direct_addrs: Vec::new(),
        capabilities: HostCapabilities {
            shells: shellax_host::shell_env::shell_names_only(),
            has_docker: cfg!(unix) && Path::new("/var/run/docker.sock").exists(),
            version: env!("CARGO_PKG_VERSION").into(),
        },
        agent_summary: host_runtime.sessions.agent_summary(),
    };
    let mut discovery = spawn_discovery(
        uri,
        peer_id,
        initial_status,
        node.mem_lookup.clone(),
        node.relay_map.clone(),
        Some(ev_tx),
    );

    tracing::info!(
        alias = %cfg.alias,
        short_id = %peer_id.short_id(),
        "shellax-daemon starting"
    );

    let hr_tick = host_runtime.clone();
    tokio::spawn(async move {
        while let Ok(ev) = ev_rx.recv_async().await {
            if let DiscoveryEvent::StateChanged(st) = ev {
                tracing::info!(state = ?st, "discovery state");
            }
            let _ = &hr_tick;
        }
    });

    let mut summary_tick = tokio::time::interval(Duration::from_secs(10));
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("shutting down shellax-daemon");
                break;
            }
            _ = summary_tick.tick() => {
                let summary = host_runtime.sessions.agent_summary();
                discovery.update_local_status(|st| {
                    st.agent_summary = summary;
                });
            }
        }
    }

    discovery.stop();
    let _ = Arc::strong_count(&host_runtime);
    node.close().await;
    Ok(())
}

fn current_os() -> HostOsKind {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_config_hashes_password_and_never_stores_plaintext() {
        let secret = "unattended-pass-9876";
        let uri = "shellax://v1/1.2.3.4:443?k=0123456789abcdef0123456789abcdef&fp=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&mode=pin";
        let cfg =
            build_daemon_config(uri, secret, Some("BuildBox".into()), vec!["/srv".into()]).unwrap();
        let serialized = toml::to_string_pretty(&cfg).unwrap();
        assert!(!serialized.contains(secret), "plaintext password leaked!");
        assert!(cfg.password_hash.is_some());
        let parsed: DaemonConfig = toml::from_str(&serialized).unwrap();
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn service_manifests_contain_exec_and_config() {
        let exe = Path::new("/usr/local/bin/shellax-daemon");
        let cfg = Path::new("/home/dev/.config/shellax-daemon/daemon.toml");
        let systemd = render_systemd_unit(exe, cfg);
        assert!(systemd.contains("NoNewPrivileges=yes"));
        assert!(systemd.contains("ExecStart=/usr/local/bin/shellax-daemon run --config"));

        let plist = render_launchd_plist(exe, cfg);
        assert!(plist.contains("<string>me.daxiang.shellax-daemon</string>"));
        assert!(plist.contains("<string>/usr/local/bin/shellax-daemon</string>"));
    }
}
