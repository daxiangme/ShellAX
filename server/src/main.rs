#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use shellax_p2p_proto::uri::TlsMode;
use shellax_server::ServerConfig;

fn env_opt(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    if let Ok(filter) = tracing_subscriber::EnvFilter::try_from_default_env() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .try_init();
    } else {
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .try_init();
    }

    let mut cfg = ServerConfig::default();
    if let Some(v) = env_opt("SHELLAX_TCP_LISTEN") {
        cfg.tcp_listen = v.parse::<SocketAddr>()?;
    }
    if let Some(v) = env_opt("SHELLAX_UDP_LISTEN") {
        cfg.udp_listen = v.parse::<SocketAddr>()?;
    }
    if let Some(v) = env_opt("SHELLAX_PUBLIC_HOST") {
        cfg.public_host = v;
    }
    if let Some(v) = env_opt("SHELLAX_PUBLIC_TCP_PORT") {
        cfg.public_tcp_port = v.parse()?;
    }
    if let Some(v) = env_opt("SHELLAX_PUBLIC_UDP_PORT") {
        cfg.public_udp_port = v.parse()?;
    }
    if let Some(v) = env_opt("SHELLAX_DATA_DIR") {
        cfg.data_dir = PathBuf::from(v);
    }
    cfg.explicit_server_key = env_opt("SHELLAX_SERVER_KEY");
    if let Some(v) = env_opt("SHELLAX_TLS_MODE") {
        cfg.tls_mode = match v.to_ascii_lowercase().as_str() {
            "ca" | "acme" => TlsMode::Ca,
            _ => TlsMode::Pin,
        };
    }
    if let Some(v) = env_opt("SHELLAX_MAX_PEERS") {
        cfg.max_peers_per_tenant = v.parse()?;
    }
    if let Some(v) = env_opt("SHELLAX_MAX_CONN_PER_IP") {
        cfg.max_conn_per_ip = v.parse()?;
    }
    if let Some(v) = env_opt("SHELLAX_RATE_LIMIT_MBPS") {
        cfg.rate_limit_mbps = Some(v.parse()?);
    }

    let running = shellax_server::start(cfg).await?;
    println!("==========================================================");
    println!("ShellAX Remote Relay Server Started (TLS: {:?})", running.server_uri.tls_mode);
    println!("Listen: TCP {}, UDP {}", running.tcp_addr, running.udp_addr);
    println!("Paste into ShellAX -> Remote -> Network Settings:");
    println!();
    println!("  {}", running.server_uri.to_uri_string());
    println!();
    println!("==========================================================");

    tokio::signal::ctrl_c().await?;
    running.shutdown().await;
    Ok(())
}
