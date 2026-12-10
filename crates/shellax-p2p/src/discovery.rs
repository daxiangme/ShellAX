use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use iroh::address_lookup::memory::MemoryLookup;
use iroh::{EndpointAddr, RelayMap, RelayUrl, TransportAddr};
use iroh_relay::{RelayConfig, RelayQuicConfig};
use shellax_p2p_proto::cert_pin::PinnedCertVerifier;
use shellax_p2p_proto::peer::{PeerId, ShortId};
use shellax_p2p_proto::signaling::{
    compute_hmac_sig, AccessModeHint, AgentSummary, ClientWsMsg, HostCapabilities, HostOsKind,
    PeerSummary, ServerWsMsg, HDR_PEER, HDR_SIG, HDR_TS,
};
use shellax_p2p_proto::uri::{ServerUri, TlsMode};
use tokio::sync::{mpsc, Notify};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{client_async_tls_with_config, Connector};

use crate::network::{dial_tcp_with_proxy, ProxyConfig};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerConnectionState {
    Disconnected,
    Connecting,
    Connected {
        server_host: String,
        short_id: ShortId,
        rtt_ms: Option<u32>,
    },
    Error(String),
}

#[derive(Clone, Debug)]
pub enum DiscoveryEvent {
    StateChanged(ServerConnectionState),
    PeersUpdated(Vec<PeerSummary>),
    TicketUpdated(String),
}

#[derive(Clone, Debug)]
pub struct LocalNodeStatus {
    pub alias: String,
    pub os: HostOsKind,
    pub arch: String,
    pub host_enabled: bool,
    pub access_mode: AccessModeHint,
    pub direct_addrs: Vec<String>,
    pub capabilities: HostCapabilities,
    pub agent_summary: AgentSummary,
}

impl Default for LocalNodeStatus {
    fn default() -> Self {
        Self {
            alias: "ShellAX".into(),
            os: current_os(),
            arch: std::env::consts::ARCH.into(),
            host_enabled: false,
            access_mode: AccessModeHint::PasswordAndTofu,
            direct_addrs: Vec::new(),
            capabilities: HostCapabilities::default(),
            agent_summary: AgentSummary::default(),
        }
    }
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

pub struct DiscoveryHandle {
    state: Arc<Mutex<ServerConnectionState>>,
    peers: Arc<Mutex<HashMap<PeerId, PeerSummary>>>,
    local_status: Arc<Mutex<LocalNodeStatus>>,
    status_notify: Arc<Notify>,
    ping_notify: Arc<Notify>,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl DiscoveryHandle {
    pub fn state(&self) -> ServerConnectionState {
        self.state.lock().unwrap().clone()
    }

    pub fn peers(&self) -> Vec<PeerSummary> {
        let mut list: Vec<PeerSummary> = self.peers.lock().unwrap().values().cloned().collect();
        list.sort_by(|a, b| a.alias.cmp(&b.alias));
        list
    }

    pub fn get_peer(&self, peer_id: &PeerId) -> Option<PeerSummary> {
        self.peers.lock().unwrap().get(peer_id).cloned()
    }

    pub fn update_local_status(&self, update: impl FnOnce(&mut LocalNodeStatus)) {
        {
            let mut g = self.local_status.lock().unwrap();
            update(&mut g);
        }
        self.status_notify.notify_one();
    }

    pub fn trigger_ping(&self) {
        self.ping_notify.notify_one();
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for DiscoveryHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn build_tls_connector(uri: &ServerUri) -> Result<Connector> {
    let cfg = match uri.tls_mode {
        TlsMode::Pin => {
            let pin = uri
                .cert_pin_sha256
                .ok_or_else(|| anyhow::anyhow!("TlsMode::Pin requires cert_pin_sha256"))?;
            rustls::ClientConfig::builder()
                .dangerous()
                .with_custom_certificate_verifier(PinnedCertVerifier::arc(pin))
                .with_no_client_auth()
        }
        TlsMode::Ca => {
            let root_store = rustls::RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            };
            rustls::ClientConfig::builder()
                .with_root_certificates(root_store)
                .with_no_client_auth()
        }
    };
    Ok(Connector::Rustls(Arc::new(cfg)))
}

pub fn spawn_discovery(
    uri: ServerUri,
    local_peer: PeerId,
    initial_status: LocalNodeStatus,
    mem_lookup: MemoryLookup,
    relay_map: RelayMap,
    event_tx: Option<flume::Sender<DiscoveryEvent>>,
) -> DiscoveryHandle {
    spawn_discovery_with_proxy(
        uri,
        local_peer,
        initial_status,
        mem_lookup,
        relay_map,
        event_tx,
        ProxyConfig::default(),
    )
}

pub fn spawn_discovery_with_proxy(
    uri: ServerUri,
    local_peer: PeerId,
    initial_status: LocalNodeStatus,
    mem_lookup: MemoryLookup,
    relay_map: RelayMap,
    event_tx: Option<flume::Sender<DiscoveryEvent>>,
    proxy: ProxyConfig,
) -> DiscoveryHandle {
    let state = Arc::new(Mutex::new(ServerConnectionState::Connecting));
    let peers = Arc::new(Mutex::new(HashMap::new()));
    let local_status = Arc::new(Mutex::new(initial_status));
    let status_notify = Arc::new(Notify::new());
    let ping_notify = Arc::new(Notify::new());
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    let state_bg = state.clone();
    let peers_bg = peers.clone();
    let status_bg = local_status.clone();
    let status_n = status_notify.clone();
    let ping_n = ping_notify.clone();

    tokio::spawn(async move {
        let mut backoff = Duration::from_secs(1);
        loop {
            set_state(&state_bg, &event_tx, ServerConnectionState::Connecting);
            match run_once(
                &uri,
                local_peer,
                &proxy,
                &state_bg,
                &peers_bg,
                &status_bg,
                &status_n,
                &ping_n,
                &mem_lookup,
                &relay_map,
                &event_tx,
                &mut shutdown_rx,
            )
            .await
            {
                Ok(true) => break, // clean shutdown
                Ok(false) => {
                    backoff = Duration::from_secs(1);
                }
                Err(e) => {
                    set_state(
                        &state_bg,
                        &event_tx,
                        ServerConnectionState::Error(format!("{e:#}")),
                    );
                }
            }
            tokio::select! {
                _ = &mut shutdown_rx => break,
                _ = tokio::time::sleep(backoff) => {}
            }
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
        set_state(&state_bg, &event_tx, ServerConnectionState::Disconnected);
    });

    DiscoveryHandle {
        state,
        peers,
        local_status,
        status_notify,
        ping_notify,
        shutdown_tx: Some(shutdown_tx),
    }
}

fn set_state(
    state: &Mutex<ServerConnectionState>,
    tx: &Option<flume::Sender<DiscoveryEvent>>,
    next: ServerConnectionState,
) {
    *state.lock().unwrap() = next.clone();
    if let Some(tx) = tx {
        let _ = tx.try_send(DiscoveryEvent::StateChanged(next));
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_once(
    uri: &ServerUri,
    local_peer: PeerId,
    proxy: &ProxyConfig,
    state: &Mutex<ServerConnectionState>,
    peers: &Mutex<HashMap<PeerId, PeerSummary>>,
    local_status: &Mutex<LocalNodeStatus>,
    status_notify: &Notify,
    ping_notify: &Notify,
    mem_lookup: &MemoryLookup,
    relay_map: &RelayMap,
    event_tx: &Option<flume::Sender<DiscoveryEvent>>,
    shutdown_rx: &mut tokio::sync::oneshot::Receiver<()>,
) -> Result<bool> {
    let wss_url = uri.wss_url();
    let ts = now_unix();
    let sig = compute_hmac_sig(&uri.server_key, &local_peer, ts, "GET", "/api/v1/ws");
    let mut req = wss_url.into_client_request()?;
    req.headers_mut().insert(HDR_PEER, local_peer.to_hex().parse()?);
    req.headers_mut().insert(HDR_TS, ts.to_string().parse()?);
    req.headers_mut().insert(HDR_SIG, sig.parse()?);

    let connector = build_tls_connector(uri)?;
    let (ws, _) = tokio::time::timeout(Duration::from_secs(10), async {
        let stream = dial_tcp_with_proxy(&uri.host, uri.port, proxy).await?;
        let res = client_async_tls_with_config(req, stream, None, Some(connector)).await?;
        anyhow::Ok(res)
    })
    .await??;

    let (mut ws_tx, mut ws_rx) = ws.split();
    let reg = {
        let st = local_status.lock().unwrap().clone();
        ClientWsMsg::Register {
            alias: st.alias,
            os: st.os,
            arch: st.arch,
            host_enabled: st.host_enabled,
            access_mode: st.access_mode,
            direct_addrs: st.direct_addrs,
            capabilities: st.capabilities,
            agent_summary: st.agent_summary,
        }
    };
    ws_tx
        .send(Message::Text(serde_json::to_string(&reg)?.into()))
        .await?;

    let relay_origin: RelayUrl = uri.relay_url().parse()?;
    let mut short_id_opt: Option<ShortId> = None;
    let mut smoothed_rtt_ms: Option<u32> = None;
    let (out_tx, mut out_rx) = mpsc::channel::<ClientWsMsg>(32);

    let writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let Ok(txt) = serde_json::to_string(&msg) else {
                continue;
            };
            if ws_tx.send(Message::Text(txt.into())).await.is_err() {
                break;
            }
        }
    });

    // Trigger immediate ping after Welcome
    let mut ping_seq: u64 = 1;
    let mut ping_interval = tokio::time::interval(Duration::from_secs(15));
    ping_interval.tick().await;

    let clean_exit = loop {
        tokio::select! {
            _ = &mut *shutdown_rx => break true,
            _ = status_notify.notified() => {
                let st = local_status.lock().unwrap().clone();
                let _ = out_tx.send(ClientWsMsg::StatusUpdate {
                    host_enabled: st.host_enabled,
                    access_mode: st.access_mode,
                    direct_addrs: st.direct_addrs,
                    agent_summary: st.agent_summary,
                }).await;
            }
            _ = ping_notify.notified() => {
                ping_seq += 1;
                let _ = out_tx.send(ClientWsMsg::Ping { seq: ping_seq, client_ms: now_millis() }).await;
            }
            _ = ping_interval.tick() => {
                ping_seq += 1;
                let _ = out_tx.send(ClientWsMsg::Ping { seq: ping_seq, client_ms: now_millis() }).await;
            }
            incoming = ws_rx.next() => match incoming {
                Some(Ok(Message::Text(txt))) => {
                    let Ok(msg) = serde_json::from_str::<ServerWsMsg>(&txt) else {
                        continue;
                    };
                    match msg {
                        ServerWsMsg::Welcome {
                            short_id,
                            relay_url: _,
                            relay_ticket,
                            server_ts_ms: _,
                            peers: initial_peers,
                        } => {
                            short_id_opt = Some(short_id);
                            apply_relay_ticket(relay_map, &relay_origin, uri.udp_port, &relay_ticket);
                            {
                                let mut map = peers.lock().unwrap();
                                map.clear();
                                for p in initial_peers {
                                    add_peer_to_lookup(mem_lookup, &relay_origin, &p);
                                    map.insert(p.peer_id, p);
                                }
                            }
                            emit_peers(peers, event_tx);
                            set_state(
                                state,
                                event_tx,
                                ServerConnectionState::Connected {
                                    server_host: format!("{}:{}", uri.host, uri.port),
                                    short_id,
                                    rtt_ms: smoothed_rtt_ms,
                                },
                            );
                            if let Some(tx) = event_tx {
                                let _ = tx.try_send(DiscoveryEvent::TicketUpdated(relay_ticket));
                            }
                            ping_seq += 1;
                            let _ = out_tx.send(ClientWsMsg::Ping { seq: ping_seq, client_ms: now_millis() }).await;
                        }
                        ServerWsMsg::PeerUpsert { peer } => {
                            add_peer_to_lookup(mem_lookup, &relay_origin, &peer);
                            peers.lock().unwrap().insert(peer.peer_id, peer);
                            emit_peers(peers, event_tx);
                        }
                        ServerWsMsg::PeerOffline { peer_id } => {
                            peers.lock().unwrap().remove(&peer_id);
                            emit_peers(peers, event_tx);
                        }
                        ServerWsMsg::Pong { client_ms, .. } => {
                            let sample = now_millis().saturating_sub(client_ms) as u32;
                            smoothed_rtt_ms = Some(match smoothed_rtt_ms {
                                Some(prev) => ((prev * 3) + sample) / 4,
                                None => sample,
                            });
                            if let Some(short_id) = short_id_opt {
                                set_state(
                                    state,
                                    event_tx,
                                    ServerConnectionState::Connected {
                                        server_host: format!("{}:{}", uri.host, uri.port),
                                        short_id,
                                        rtt_ms: smoothed_rtt_ms,
                                    },
                                );
                            }
                        }
                        ServerWsMsg::TicketRefresh { relay_ticket } => {
                            apply_relay_ticket(relay_map, &relay_origin, uri.udp_port, &relay_ticket);
                            if let Some(tx) = event_tx {
                                let _ = tx.try_send(DiscoveryEvent::TicketUpdated(relay_ticket));
                            }
                        }
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break false,
                _ => {}
            }
        }
    };

    writer.abort();
    Ok(clean_exit)
}

fn apply_relay_ticket(relay_map: &RelayMap, relay_url: &RelayUrl, udp_port: u16, ticket: &str) {
    let cfg = RelayConfig::new(relay_url.clone(), Some(RelayQuicConfig::new(udp_port)))
        .with_auth_token(ticket.to_string());
    relay_map.insert(relay_url.clone(), Arc::new(cfg));
}

fn add_peer_to_lookup(mem_lookup: &MemoryLookup, relay_url: &RelayUrl, peer: &PeerSummary) {
    let Ok(id) = iroh::EndpointId::from_bytes(peer.peer_id.as_bytes()) else {
        return;
    };
    let mut addrs = std::collections::BTreeSet::new();
    addrs.insert(TransportAddr::Relay(relay_url.clone()));
    for raw in &peer.direct_addrs {
        if let Ok(sa) = raw.parse::<std::net::SocketAddr>() {
            addrs.insert(TransportAddr::Ip(sa));
        }
    }
    mem_lookup.add_endpoint_info(EndpointAddr { id, addrs });
}

fn emit_peers(
    peers: &Mutex<HashMap<PeerId, PeerSummary>>,
    tx: &Option<flume::Sender<DiscoveryEvent>>,
) {
    if let Some(tx) = tx {
        let mut list: Vec<PeerSummary> = peers.lock().unwrap().values().cloned().collect();
        list.sort_by(|a, b| a.alias.cmp(&b.alias));
        let _ = tx.try_send(DiscoveryEvent::PeersUpdated(list));
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
