#![forbid(unsafe_code)]
//! Security-hardened single-binary signaling + relay server for ShellAX P2P.

pub mod auth;
pub mod guard;
pub mod registry;
pub mod relay;
pub mod tls;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use shellax_p2p_proto::uri::{ServerUri, TlsMode};
use tokio::sync::oneshot;

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub tcp_listen: SocketAddr,
    pub udp_listen: SocketAddr,
    pub public_host: String,
    pub public_tcp_port: u16,
    pub public_udp_port: u16,
    pub data_dir: PathBuf,
    pub explicit_server_key: Option<String>,
    pub tls_mode: TlsMode,
    pub max_peers_per_tenant: usize,
    pub max_conn_per_ip: usize,
    pub rate_limit_mbps: Option<u32>,
    pub establish_timeout: Duration,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            tcp_listen: "0.0.0.0:8443".parse().unwrap(),
            udp_listen: "0.0.0.0:3478".parse().unwrap(),
            public_host: "127.0.0.1".into(),
            public_tcp_port: 443,
            public_udp_port: 3478,
            data_dir: PathBuf::from("/data"),
            explicit_server_key: None,
            tls_mode: TlsMode::Pin,
            max_peers_per_tenant: 64,
            max_conn_per_ip: 16,
            rate_limit_mbps: None,
            establish_timeout: Duration::from_secs(5),
        }
    }
}

pub struct RunningServer {
    pub tcp_addr: SocketAddr,
    pub udp_addr: SocketAddr,
    pub server_uri: ServerUri,
    pub auth_state: Arc<auth::AuthState>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join: tokio::task::JoinHandle<()>,
}

impl RunningServer {
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.join.await;
    }
}

pub async fn start(cfg: ServerConfig) -> Result<RunningServer> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let auth_state = Arc::new(auth::AuthState::load_or_init(
        &cfg.data_dir,
        cfg.explicit_server_key.as_deref(),
    )?);
    let tls_bundle = tls::load_or_generate_tls(&cfg.data_dir, &cfg.public_host)?;
    let guard_state = Arc::new(guard::GuardState::new(cfg.max_conn_per_ip));
    let registry_state = Arc::new(registry::RegistryState::new(cfg.max_peers_per_tenant));

    let listener = tokio::net::TcpListener::bind(cfg.tcp_listen).await?;
    let tcp_addr = listener.local_addr()?;

    let public_tcp_port = if cfg.public_tcp_port == 0 {
        tcp_addr.port()
    } else {
        cfg.public_tcp_port
    };
    let relay_url_str = if cfg.public_host.contains(':') {
        format!("https://[{}]:{public_tcp_port}", cfg.public_host)
    } else {
        format!("https://{}:{public_tcp_port}", cfg.public_host)
    };

    let (relay_service, qad_server, udp_addr) = relay::spawn_relay_and_qad(
        cfg.udp_listen,
        tls_bundle.server_config.as_ref().clone(),
        &relay_url_str,
        auth_state.clone(),
        cfg.rate_limit_mbps,
    )
    .await?;

    let public_udp_port = if cfg.public_udp_port == 0 {
        udp_addr.port()
    } else {
        cfg.public_udp_port
    };

    let server_uri = ServerUri {
        host: cfg.public_host.clone(),
        port: public_tcp_port,
        server_key: auth_state.server_key().to_string(),
        cert_pin_sha256: Some(tls_bundle.spki_sha256),
        udp_port: public_udp_port,
        tls_mode: cfg.tls_mode,
    };

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let tls_acceptor = tokio_rustls::TlsAcceptor::from(tls_bundle.server_config.clone());
    let establish_timeout = cfg.establish_timeout;
    let auth_loop = auth_state.clone();
    let guard_loop = guard_state.clone();
    let reg_loop = registry_state.clone();

    let join = tokio::spawn(async move {
        let mut conn_tasks = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = &mut shutdown_rx => break,
                Some(_) = conn_tasks.join_next() => {},
                res = listener.accept() => {
                    let Ok((stream, remote_addr)) = res else { continue };
                    let ip = remote_addr.ip();
                    let Some(ip_permit) = guard_loop.try_acquire_ip(ip) else {
                        drop(stream);
                        continue;
                    };
                    let tls_acceptor = tls_acceptor.clone();
                    let relay_service = relay_service.clone();
                    let auth = auth_loop.clone();
                    let guard = guard_loop.clone();
                    let registry = reg_loop.clone();
                    let relay_url = relay_url_str.clone();
                    conn_tasks.spawn(async move {
                        let _permit = ip_permit;
                        let _ = stream.set_nodelay(true);
                        let tls_stream = match tokio::time::timeout(
                            establish_timeout,
                            tls_acceptor.accept(stream),
                        ).await {
                            Ok(Ok(s)) => s,
                            _ => return,
                        };
                        relay::serve_tls_connection(
                            tls_stream,
                            ip,
                            establish_timeout,
                            relay_service,
                            auth,
                            guard,
                            registry,
                            relay_url,
                        ).await;
                    });
                }
            }
        }
        relay_service.shutdown().await;
        drop(qad_server);
        conn_tasks.shutdown().await;
    });

    Ok(RunningServer {
        tcp_addr,
        udp_addr,
        server_uri,
        auth_state,
        shutdown_tx: Some(shutdown_tx),
        join,
    })
}
