use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use anyhow::{bail, ensure, Result};
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, RelayUrl, SecretKey, TransportAddr};
use iroh_relay::tls::CaTlsConfig;
use iroh_relay::{RelayConfig, RelayQuicConfig};
use shellax_p2p_proto::cert_pin::PinnedCertVerifier;
use shellax_p2p_proto::peer::PeerId;
use shellax_p2p_proto::stream::{ControlMsg, StreamHeader, StreamKind, P2P_ALPN};
use shellax_p2p_proto::uri::{ServerUri, TlsMode};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::auth::{
    respond_to_auth_methods, AuthSuccess, HostAuthGate, OutboundAuth, TrustedPeerRecord,
};
use crate::network::{NetworkRouteMode, ProxyConfig};

/// Bidirectional QUIC stream implementing `tokio::io::AsyncRead + AsyncWrite + Unpin + Send`.
pub struct QuicBiStream {
    send: SendStream,
    recv: RecvStream,
}

impl QuicBiStream {
    pub fn new(send: SendStream, recv: RecvStream) -> Self {
        Self { send, recv }
    }

    pub fn into_split(self) -> (SendStream, RecvStream) {
        (self.send, self.recv)
    }
}

impl AsyncRead for QuicBiStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.recv).poll_read(cx, buf)
    }
}

impl AsyncWrite for QuicBiStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.send)
            .poll_write(cx, buf)
            .map_err(io::Error::other)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send)
            .poll_flush(cx)
            .map_err(io::Error::other)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.send)
            .poll_shutdown(cx)
            .map_err(io::Error::other)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathTelemetry {
    pub is_direct: bool,
    pub rtt_ms: Option<u32>,
}

/// Authenticated outbound peer connection wrapping `iroh::endpoint::Connection`.
pub struct P2pConn {
    pub remote_peer: PeerId,
    pub conn: Connection,
    pub auth: AuthSuccess,
}

impl P2pConn {
    pub fn is_closed(&self) -> bool {
        self.conn.close_reason().is_some()
    }

    pub fn telemetry(&self) -> PathTelemetry {
        let mut is_direct = false;
        let mut rtt_ms = None;
        for p in self.conn.paths().iter() {
            if p.is_selected() {
                is_direct = p.is_ip();
                rtt_ms = Some(p.rtt().as_millis() as u32);
                break;
            }
        }
        PathTelemetry { is_direct, rtt_ms }
    }

    pub async fn open_stream(&self, kind: StreamKind, meta_json: &str) -> Result<QuicBiStream> {
        let (mut send, recv) = self.conn.open_bi().await?;
        let hdr = StreamHeader {
            kind,
            meta_json: meta_json.to_string(),
        }
        .encode()?;
        send.write_all(&hdr).await?;
        Ok(QuicBiStream::new(send, recv))
    }
}

pub type StreamHandler = Arc<
    dyn Fn(StreamKind, String, QuicBiStream, TrustedPeerRecord) + Send + Sync + 'static,
>;

/// Derives the stable public `PeerId` from a 32-byte Ed25519 secret seed.
pub fn peer_id_from_secret(secret_key_bytes: &[u8; 32]) -> PeerId {
    let secret = SecretKey::from_bytes(secret_key_bytes);
    PeerId::from_bytes(*secret.public().as_bytes())
}

/// Private `iroh` endpoint completely isolated from public relays and public DNS.
pub struct P2pNode {
    pub endpoint: Endpoint,
    pub peer_id: PeerId,
    pub mem_lookup: MemoryLookup,
    pub relay_map: RelayMap,
    pub route_mode: NetworkRouteMode,
}

impl P2pNode {
    pub async fn bind(
        secret_key_bytes: [u8; 32],
        server_uri: Option<&ServerUri>,
        route_mode: NetworkRouteMode,
    ) -> Result<Self> {
        Self::bind_with_proxy(
            secret_key_bytes,
            server_uri,
            route_mode,
            &ProxyConfig::default(),
        )
        .await
    }

    pub async fn bind_with_proxy(
        secret_key_bytes: [u8; 32],
        server_uri: Option<&ServerUri>,
        route_mode: NetworkRouteMode,
        proxy: &ProxyConfig,
    ) -> Result<Self> {
        let secret = SecretKey::from_bytes(&secret_key_bytes);
        let peer_id = PeerId::from_bytes(*secret.public().as_bytes());
        let mem_lookup = MemoryLookup::new();
        let relay_map = RelayMap::empty();

        let mut builder = Endpoint::builder(presets::Minimal)
            .secret_key(secret)
            .alpns(vec![P2P_ALPN.to_vec()])
            .address_lookup(mem_lookup.clone());

        if let Some(uri) = server_uri {
            let relay_url: RelayUrl = uri.relay_url().parse()?;
            let cfg = RelayConfig::new(relay_url.clone(), Some(RelayQuicConfig::new(uri.udp_port)));
            relay_map.insert(relay_url, Arc::new(cfg));
            builder = builder.relay_mode(RelayMode::Custom(relay_map.clone()));

            let tls_cfg = match uri.tls_mode {
                TlsMode::Pin => {
                    let pin = uri
                        .cert_pin_sha256
                        .ok_or_else(|| anyhow::anyhow!("Pin mode requires fp"))?;
                    CaTlsConfig::custom_server_cert_verifier(Arc::new(move |prov| {
                        Ok(Arc::new(PinnedCertVerifier::with_algs(
                            pin,
                            prov.signature_verification_algorithms,
                        )))
                    }))
                }
                TlsMode::Ca => CaTlsConfig::embedded(),
            };
            builder = builder.ca_tls_config(tls_cfg);
        } else {
            builder = builder.relay_mode(RelayMode::Disabled);
        }

        if let Some(raw_proxy) = proxy.resolve_url() {
            if let Ok(parsed) = url::Url::parse(&raw_proxy) {
                if matches!(parsed.scheme(), "http" | "https") {
                    builder = builder.proxy_url(parsed);
                }
            }
        }

        let endpoint = builder.bind().await?;
        Ok(Self {
            endpoint,
            peer_id,
            mem_lookup,
            relay_map,
            route_mode,
        })
    }

    pub fn add_direct_peer(&self, peer_id: PeerId, addr: EndpointAddr) {
        let _ = peer_id;
        self.mem_lookup.add_endpoint_info(addr);
    }

    /// Connects to `target_peer`, executes `Stream 0x01 Control` handshake, and returns `P2pConn`.
    pub async fn connect_peer(
        &self,
        target_peer: PeerId,
        relay_url: Option<&str>,
        direct_addrs: &[std::net::SocketAddr],
        auth: &OutboundAuth,
    ) -> Result<Arc<P2pConn>> {
        let eid = EndpointId::from_bytes(target_peer.as_bytes())?;
        let mut addrs = std::collections::BTreeSet::new();
        if let Some(ru) = relay_url {
            if let Ok(parsed) = ru.parse::<RelayUrl>() {
                addrs.insert(TransportAddr::Relay(parsed));
            }
        }
        if self.route_mode == NetworkRouteMode::Auto {
            for sa in direct_addrs {
                addrs.insert(TransportAddr::Ip(*sa));
            }
        }
        if !addrs.is_empty() {
            self.mem_lookup
                .add_endpoint_info(EndpointAddr { id: eid, addrs });
        }

        let conn = self.endpoint.connect(eid, P2P_ALPN).await?;
        let (mut send, mut recv) = conn.open_bi().await?;
        let hdr = StreamHeader {
            kind: StreamKind::Control,
            meta_json: "{}".into(),
        }
        .encode()?;
        send.write_all(&hdr).await?;

        let hello = ControlMsg::Hello {
            client_peer_id: self.peer_id,
            client_alias: auth.client_alias.clone(),
            os: auth.client_os.clone(),
            version: auth.client_version.clone(),
        };
        write_control_msg(&mut send, &hello).await?;

        let first_resp = read_control_msg(&mut recv).await?;
        let final_msg = match first_resp {
            ok @ ControlMsg::AuthOk { .. } => ok,
            methods @ ControlMsg::AuthMethods { .. } => {
                let req = respond_to_auth_methods(&methods, auth, &self.peer_id, &target_peer)?;
                write_control_msg(&mut send, &req).await?;
                read_control_msg(&mut recv).await?
            }
            ControlMsg::AuthDenied {
                reason,
                retry_after_secs,
            } => {
                if let Some(secs) = retry_after_secs {
                    bail!("auth denied: {reason} (retry in {secs}s)");
                }
                bail!("auth denied: {reason}");
            }
            other => bail!("unexpected control reply: {other:?}"),
        };

        let ControlMsg::AuthOk {
            host_caps: _,
            ssh_ephemeral_token,
            allow_shell,
            allow_sftp,
            allow_forward,
            allow_agent_rpc,
        } = final_msg
        else {
            if let ControlMsg::AuthDenied { reason, .. } = final_msg {
                bail!("auth denied: {reason}");
            }
            bail!("authentication failed");
        };

        let mut rec = TrustedPeerRecord::new_full(target_peer, String::new());
        rec.allow_shell = allow_shell;
        rec.allow_sftp = allow_sftp;
        rec.allow_forward = allow_forward;
        rec.allow_agent_rpc = allow_agent_rpc;

        // Keep control stream alive for HostLocked/Ping notifications until connection closes.
        let conn_watch = conn.clone();
        tokio::spawn(async move {
            let _keep_send = send;
            while let Ok(msg) = read_control_msg(&mut recv).await {
                if let ControlMsg::HostLocked { reason } = msg {
                    tracing::warn!(%reason, "remote host locked connection");
                    conn_watch.close(1u32.into(), reason.as_bytes());
                    break;
                }
            }
        });

        Ok(Arc::new(P2pConn {
            remote_peer: target_peer,
            conn,
            auth: AuthSuccess {
                ssh_ephemeral_token,
                trusted_record: rec,
            },
        }))
    }

    pub fn spawn_accept_loop(
        &self,
        gate: Arc<HostAuthGate>,
        handler: StreamHandler,
    ) -> tokio::task::JoinHandle<()> {
        let ep = self.endpoint.clone();
        tokio::spawn(async move {
            while let Some(incoming) = ep.accept().await {
                let gate = gate.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    let Ok(conn) = incoming.await else {
                        return;
                    };
                    let remote_eid = conn.remote_id();
                    let remote_peer = PeerId::from_bytes(*remote_eid.as_bytes());
                    let _ = handle_inbound_conn(conn, remote_peer, gate, handler).await;
                });
            }
        })
    }

    pub async fn close(self) {
        self.endpoint.close().await;
    }
}

async fn handle_inbound_conn(
    conn: Connection,
    remote_peer: PeerId,
    gate: Arc<HostAuthGate>,
    handler: StreamHandler,
) -> Result<()> {
    // First stream MUST be StreamKind::Control
    let (mut ctrl_send, mut ctrl_recv) = conn.accept_bi().await?;
    let (kind, _meta) = read_stream_header(&mut ctrl_recv).await?;
    ensure!(
        kind == StreamKind::Control,
        "first stream on connection must be Control"
    );

    let hello = read_control_msg(&mut ctrl_recv).await?;
    let ControlMsg::Hello {
        client_peer_id,
        client_alias,
        os,
        version: _,
    } = hello
    else {
        bail!("expected ControlMsg::Hello");
    };
    ensure!(
        client_peer_id.ct_eq(&remote_peer),
        "hello peer id mismatch with TLS identity"
    );

    let trusted_record = match gate.authorize_step_hello(remote_peer, &client_alias) {
        Ok(ok @ ControlMsg::AuthOk { .. }) => {
            write_control_msg(&mut ctrl_send, &ok).await?;
            let mut rec = TrustedPeerRecord::new_full(remote_peer, client_alias);
            if let ControlMsg::AuthOk {
                ssh_ephemeral_token,
                ..
            } = &ok
            {
                rec.session_token = ssh_ephemeral_token.clone();
            }
            rec
        }
        Ok(methods @ ControlMsg::AuthMethods { .. }) => {
            let nonce_hex = match &methods {
                ControlMsg::AuthMethods { nonce_hex, .. } => nonce_hex.clone(),
                _ => unreachable!(),
            };
            write_control_msg(&mut ctrl_send, &methods).await?;
            let resp = read_control_msg(&mut ctrl_recv).await?;
            match resp {
                ControlMsg::AuthPassword { proof_hex } => {
                    match gate.verify_password_step(remote_peer, &client_alias, &nonce_hex, &proof_hex) {
                        Ok((ok, mut rec)) => {
                            write_control_msg(&mut ctrl_send, &ok).await?;
                            if let ControlMsg::AuthOk {
                                ssh_ephemeral_token,
                                ..
                            } = &ok
                            {
                                rec.session_token = ssh_ephemeral_token.clone();
                            }
                            rec
                        }
                        Err(denied) => {
                            let _ = write_control_msg(&mut ctrl_send, &denied).await;
                            conn.close(2u32.into(), b"auth denied");
                            return Ok(());
                        }
                    }
                }
                ControlMsg::AuthRequestTofu { note } => {
                    match gate
                        .verify_tofu_step(remote_peer, client_alias, os, note)
                        .await
                    {
                        Ok((ok, mut rec)) => {
                            write_control_msg(&mut ctrl_send, &ok).await?;
                            if let ControlMsg::AuthOk {
                                ssh_ephemeral_token,
                                ..
                            } = &ok
                            {
                                rec.session_token = ssh_ephemeral_token.clone();
                            }
                            rec
                        }
                        Err(denied) => {
                            let _ = write_control_msg(&mut ctrl_send, &denied).await;
                            conn.close(2u32.into(), b"auth denied");
                            return Ok(());
                        }
                    }
                }
                _ => {
                    conn.close(2u32.into(), b"unexpected auth step");
                    return Ok(());
                }
            }
        }
        Ok(_) => {
            conn.close(2u32.into(), b"unexpected gate state");
            return Ok(());
        }
        Err(denied) => {
            let _ = write_control_msg(&mut ctrl_send, &denied).await;
            conn.close(2u32.into(), b"auth denied");
            return Ok(());
        }
    };

    let mut lock_rx = gate.subscribe_lock();
    let conn_lock = conn.clone();
    tokio::spawn(async move {
        while lock_rx.changed().await.is_ok() {
            if gate.is_locked() || !gate.is_host_enabled() {
                let _ = write_control_msg(
                    &mut ctrl_send,
                    &ControlMsg::HostLocked {
                        reason: "locked by host user".into(),
                    },
                )
                .await;
                conn_lock.close(3u32.into(), b"locked");
                break;
            }
        }
    });

    while let Ok((send, mut recv)) = conn.accept_bi().await {
        let handler = handler.clone();
        let rec = trusted_record.clone();
        tokio::spawn(async move {
            let Ok((kind, meta)) = read_stream_header(&mut recv).await else {
                return;
            };
            let allowed = match kind {
                StreamKind::Control => true,
                StreamKind::SshTunnel => rec.allow_shell || rec.allow_sftp || rec.allow_forward,
                StreamKind::DirectPty => rec.allow_shell,
                StreamKind::TcpForward => rec.allow_forward,
                StreamKind::AgentRpc => rec.allow_agent_rpc,
            };
            if !allowed {
                return;
            }
            handler(kind, meta, QuicBiStream::new(send, recv), rec);
        });
    }

    Ok(())
}

async fn read_stream_header(recv: &mut RecvStream) -> Result<(StreamKind, String)> {
    let mut prefix = [0u8; 4];
    recv.read_exact(&mut prefix).await?;
    let (kind, len) = StreamHeader::decode_prefix(prefix)?;
    let mut meta_bytes = vec![0u8; len];
    if len > 0 {
        recv.read_exact(&mut meta_bytes).await?;
    }
    let meta = String::from_utf8(meta_bytes)?;
    Ok((kind, meta))
}

async fn write_control_msg(send: &mut SendStream, msg: &ControlMsg) -> Result<()> {
    let body = serde_json::to_vec(msg)?;
    ensure!(body.len() <= 64 * 1024, "control msg too large");
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&body);
    send.write_all(&frame).await?;
    Ok(())
}

async fn read_control_msg(recv: &mut RecvStream) -> Result<ControlMsg> {
    let mut len_buf = [0u8; 4];
    recv.read_exact(&mut len_buf).await?;
    let n = u32::from_be_bytes(len_buf) as usize;
    ensure!(n > 0 && n <= 64 * 1024, "invalid control msg len {n}");
    let mut body = vec![0u8; n];
    recv.read_exact(&mut body).await?;
    Ok(serde_json::from_slice(&body)?)
}
