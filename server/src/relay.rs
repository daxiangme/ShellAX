use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroU32;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use http::{header, Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::service::Service;
use hyper_util::rt::TokioIo;
use iroh_relay::http::RELAY_RELATIVE_PATH;
use iroh_relay::server::http_server::{BytesBody, HyperError, RelayService, RelayServiceWithNotify};
use iroh_relay::server::streams::MaybeTlsStream;
use iroh_relay::server::{
    Access, AccessControl, ClientRateLimit, ClientRequest, QuicConfig, RelayUrls, Server as IrohServer,
    ServerConfig as IrohServerConfig,
};
use shellax_p2p_proto::peer::PeerId;
use shellax_p2p_proto::signaling::{
    ClientWsMsg, PeerSummary, ServerWsMsg, HDR_PEER, HDR_SIG, HDR_TS, MAX_WS_FRAME_BYTES,
};
use tokio::sync::{mpsc, Notify};
use tokio_rustls::server::TlsStream;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{Message, Role, WebSocketConfig};
use tokio_tungstenite::WebSocketStream;

use crate::auth::{now_millis, AuthState};
use crate::guard::GuardState;
use crate::registry::RegistryState;

#[derive(Debug)]
struct TicketAccessControl {
    auth: Arc<AuthState>,
}

impl AccessControl for TicketAccessControl {
    async fn on_connect(&self, request: &ClientRequest) -> Access {
        let Some(token) = request.auth_token() else {
            return Access::Deny {
                reason: Some("missing relay ticket".into()),
            };
        };
        let peer = PeerId::from_bytes(*request.endpoint_id().as_bytes());
        match self.auth.verify_relay_ticket(&token, &peer) {
            Ok(_) => Access::Allow,
            Err(_) => Access::Deny {
                reason: Some("invalid or expired relay ticket".into()),
            },
        }
    }
}

pub async fn spawn_relay_and_qad(
    udp_listen: SocketAddr,
    rustls_cfg: rustls::ServerConfig,
    relay_url: &str,
    auth: Arc<AuthState>,
    rate_limit_mbps: Option<u32>,
) -> anyhow::Result<(RelayService, IrohServer, SocketAddr)> {
    let urls = RelayUrls::new([relay_url.parse()?])?;
    let mut builder = RelayService::builder()
        .access(Arc::new(TicketAccessControl { auth }))
        .relay_urls(urls);
    if let Some(mbps) = rate_limit_mbps.filter(|m| *m > 0) {
        let bps = (mbps as u64).saturating_mul(125_000).min(u32::MAX as u64) as u32;
        if let Some(nz) = NonZeroU32::new(bps) {
            builder = builder.client_rx_ratelimit(ClientRateLimit::new(nz));
        }
    }
    let relay_service = builder.build()?;

    let mut quic_cfg = QuicConfig::new(udp_listen);
    quic_cfg.server_config = Some(rustls_cfg);
    let mut iroh_cfg = IrohServerConfig::default();
    iroh_cfg.quic = Some(quic_cfg);
    let qad_server = IrohServer::spawn(iroh_cfg).await?;
    let udp_addr = qad_server
        .quic_addr()
        .ok_or_else(|| anyhow::anyhow!("QAD QUIC server missing bound address"))?;

    Ok((relay_service, qad_server, udp_addr))
}

#[derive(Clone)]
struct MultiplexService {
    ip: IpAddr,
    relay: RelayServiceWithNotify,
    on_ws_establish: Arc<Notify>,
    auth: Arc<AuthState>,
    guard: Arc<GuardState>,
    registry: Arc<RegistryState>,
    relay_url: String,
}

fn empty_404() -> Response<BytesBody> {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .body(Box::new(Full::new(Bytes::new())) as BytesBody)
        .expect("404 response")
}

impl Service<Request<Incoming>> for MultiplexService {
    type Response = Response<BytesBody>;
    type Error = HyperError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn call(&self, req: Request<Incoming>) -> Self::Future {
        let path = req.uri().path();
        if req.method() == http::Method::GET && path.strip_prefix('/') == Some(RELAY_RELATIVE_PATH)
        {
            let fut = self.relay.call(req);
            return Box::pin(fut);
        }
        if req.method() == http::Method::GET && (path == "/generate_204" || path == "/ping") {
            let mut builder = Response::builder().status(StatusCode::NO_CONTENT);
            if let Some(ch) = req.headers().get("x-iroh-challenge") {
                builder = builder.header("x-iroh-response", ch);
            }
            let resp = builder
                .body(Box::new(Full::new(Bytes::new())) as BytesBody)
                .expect("204 response");
            return Box::pin(std::future::ready(Ok(resp)));
        }
        if req.method() == http::Method::GET && path == "/api/v1/ws" {
            return Box::pin(std::future::ready(Ok(self.handle_ws_upgrade(req))));
        }
        Box::pin(std::future::ready(Ok(empty_404())))
    }
}

impl MultiplexService {
    fn handle_ws_upgrade(&self, mut req: Request<Incoming>) -> Response<BytesBody> {
        if self.guard.is_banned(self.ip) {
            return empty_404();
        }
        let Some((peer, ts, sig)) = extract_hmac_headers(&req) else {
            self.guard.record_auth_failure(self.ip, "missing hmac headers");
            return empty_404();
        };
        let Some(tenant) = self
            .auth
            .verify_ws_auth(&peer, ts, "GET", "/api/v1/ws", &sig)
        else {
            self.guard.record_auth_failure(self.ip, "invalid hmac");
            return empty_404();
        };

        let Some(ws_key) = req.headers().get(header::SEC_WEBSOCKET_KEY).cloned() else {
            return empty_404();
        };
        let is_upgrade = req
            .headers()
            .get(header::UPGRADE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
        if !is_upgrade {
            return empty_404();
        }

        self.guard.record_auth_success(self.ip);
        self.on_ws_establish.notify_waiters();

        let auth = self.auth.clone();
        let registry = self.registry.clone();
        let relay_url = self.relay_url.clone();

        tokio::spawn(async move {
            let Ok(upgraded) = hyper::upgrade::on(&mut req).await else {
                return;
            };
            let ws_cfg = WebSocketConfig::default()
                .max_message_size(Some(MAX_WS_FRAME_BYTES))
                .max_frame_size(Some(MAX_WS_FRAME_BYTES));
            let ws = WebSocketStream::from_raw_socket(
                TokioIo::new(upgraded),
                Role::Server,
                Some(ws_cfg),
            )
            .await;
            run_ws_session(ws, peer, tenant, auth, registry, relay_url).await;
        });

        Response::builder()
            .status(StatusCode::SWITCHING_PROTOCOLS)
            .header(header::UPGRADE, "websocket")
            .header(header::CONNECTION, "upgrade")
            .header(
                header::SEC_WEBSOCKET_ACCEPT,
                derive_accept_key(ws_key.as_bytes()),
            )
            .body(Box::new(Full::new(Bytes::new())) as BytesBody)
            .expect("101 response")
    }
}

fn extract_hmac_headers(req: &Request<Incoming>) -> Option<(PeerId, i64, String)> {
    let peer_hex = req.headers().get(HDR_PEER)?.to_str().ok()?;
    let ts_str = req.headers().get(HDR_TS)?.to_str().ok()?;
    let sig = req.headers().get(HDR_SIG)?.to_str().ok()?.to_string();
    let peer = PeerId::from_hex(peer_hex).ok()?;
    let ts: i64 = ts_str.parse().ok()?;
    Some((peer, ts, sig))
}

async fn run_ws_session<S>(
    ws: WebSocketStream<S>,
    peer_id: PeerId,
    tenant: [u8; 32],
    auth: Arc<AuthState>,
    registry: Arc<RegistryState>,
    relay_url: String,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut ws_tx, mut ws_rx) = ws.split();
    let (out_tx, mut out_rx) = mpsc::channel::<ServerWsMsg>(64);

    // Require initial Register frame within 5s
    let first_msg = match tokio::time::timeout(Duration::from_secs(5), ws_rx.next()).await {
        Ok(Some(Ok(Message::Text(txt)))) if txt.len() <= MAX_WS_FRAME_BYTES => {
            match serde_json::from_str::<ClientWsMsg>(&txt) {
                Ok(m) => m,
                Err(_) => return,
            }
        }
        _ => return,
    };

    let ClientWsMsg::Register {
        alias,
        os,
        arch,
        host_enabled,
        access_mode,
        direct_addrs,
        mut capabilities,
        mut agent_summary,
    } = first_msg
    else {
        return;
    };

    capabilities.sanitize();
    agent_summary.sanitize();

    let mut summary = PeerSummary {
        peer_id,
        short_id: peer_id.short_id(),
        alias: alias.chars().take(64).collect(),
        os,
        arch: arch.chars().take(24).collect(),
        host_enabled,
        access_mode,
        direct_addrs: direct_addrs.into_iter().take(16).collect(),
        capabilities,
        agent_summary,
        last_seen_ms: now_millis(),
    };

    let Ok((conn_seq, others)) = registry.register_peer(tenant, summary.clone(), out_tx.clone())
    else {
        return;
    };

    let welcome = ServerWsMsg::Welcome {
        short_id: peer_id.short_id(),
        relay_url,
        relay_ticket: auth.issue_relay_ticket(&peer_id, &tenant),
        server_ts_ms: now_millis(),
        peers: others,
    };
    if out_tx.send(welcome).await.is_err() {
        registry.remove_peer(tenant, peer_id, conn_seq);
        return;
    }

    let writer_task = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let Ok(json) = serde_json::to_string(&msg) else {
                continue;
            };
            if ws_tx.send(Message::Text(json.into())).await.is_err() {
                break;
            }
        }
    });

    let mut ticket_interval = tokio::time::interval(Duration::from_secs(1800));
    ticket_interval.tick().await;

    loop {
        tokio::select! {
            _ = ticket_interval.tick() => {
                let refresh = ServerWsMsg::TicketRefresh {
                    relay_ticket: auth.issue_relay_ticket(&peer_id, &tenant),
                };
                if out_tx.send(refresh).await.is_err() {
                    break;
                }
            }
            next = ws_rx.next() => match next {
                Some(Ok(Message::Text(txt))) => {
                    if txt.len() > MAX_WS_FRAME_BYTES {
                        break;
                    }
                    let Ok(msg) = serde_json::from_str::<ClientWsMsg>(&txt) else {
                        break;
                    };
                    match msg {
                        ClientWsMsg::StatusUpdate {
                            host_enabled,
                            access_mode,
                            direct_addrs,
                            mut agent_summary,
                        } => {
                            agent_summary.sanitize();
                            summary.host_enabled = host_enabled;
                            summary.access_mode = access_mode;
                            summary.direct_addrs = direct_addrs.into_iter().take(16).collect();
                            summary.agent_summary = agent_summary;
                            summary.last_seen_ms = now_millis();
                            registry.update_peer(tenant, conn_seq, summary.clone());
                        }
                        ClientWsMsg::Ping { seq, client_ms } => {
                            summary.last_seen_ms = now_millis();
                            let pong = ServerWsMsg::Pong {
                                seq,
                                client_ms,
                                server_ts_ms: summary.last_seen_ms,
                            };
                            if out_tx.send(pong).await.is_err() {
                                break;
                            }
                        }
                        ClientWsMsg::Register { .. } => break,
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                _ => break,
            }
        }
    }

    registry.remove_peer(tenant, peer_id, conn_seq);
    writer_task.abort();
}

#[allow(clippy::too_many_arguments)]
pub async fn serve_tls_connection(
    tls_stream: TlsStream<tokio::net::TcpStream>,
    ip: IpAddr,
    establish_timeout: Duration,
    relay_service: RelayService,
    auth: Arc<AuthState>,
    guard: Arc<GuardState>,
    registry: Arc<RegistryState>,
    relay_url: String,
) {
    let on_establish = Arc::new(Notify::new());
    let relay_notify =
        RelayServiceWithNotify::with_timeout(relay_service, on_establish.clone(), Duration::from_secs(15));
    let svc = MultiplexService {
        ip,
        relay: relay_notify,
        on_ws_establish: on_establish.clone(),
        auth,
        guard,
        registry,
        relay_url,
    };

    let io = TokioIo::new(MaybeTlsStream::Tls(tls_stream));
    let serve_fut = hyper::server::conn::http1::Builder::new()
        .serve_connection(io, svc)
        .with_upgrades();

    tokio::select! {
        _ = serve_fut => {}
        _ = async {
            tokio::select! {
                _ = on_establish.notified() => std::future::pending::<()>().await,
                _ = tokio::time::sleep(establish_timeout) => {}
            }
        } => {}
    }
}
