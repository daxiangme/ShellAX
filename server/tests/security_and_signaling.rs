use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use http::{header, Request};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use shellax_p2p_proto::cert_pin::PinnedCertVerifier;
use shellax_p2p_proto::peer::PeerId;
use shellax_p2p_proto::signaling::{
    compute_hmac_sig, AgentSummary, ClientWsMsg, HostCapabilities, HostOsKind, ServerWsMsg,
    AccessModeHint, HDR_PEER, HDR_SIG, HDR_TS, MAX_WS_FRAME_BYTES,
};
use shellax_p2p_proto::uri::TlsMode;
use shellax_server::{start, ServerConfig};
use tokio::net::UdpSocket;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async_tls_with_config, Connector};

fn temp_dir(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "shellax-srv-test-{name}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn test_cfg(dir: std::path::PathBuf) -> ServerConfig {
    ServerConfig {
        tcp_listen: "127.0.0.1:0".parse().unwrap(),
        udp_listen: "127.0.0.1:0".parse().unwrap(),
        public_host: "127.0.0.1".into(),
        public_tcp_port: 0,
        public_udp_port: 0,
        data_dir: dir,
        explicit_server_key: None,
        tls_mode: TlsMode::Pin,
        max_peers_per_tenant: 16,
        max_conn_per_ip: 32,
        rate_limit_mbps: None,
        establish_timeout: Duration::from_secs(5),
    }
}

fn pinned_connector(pin: [u8; 32]) -> Connector {
    let cfg = Arc::new(
        rustls::ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(PinnedCertVerifier::arc(pin))
            .with_no_client_auth(),
    );
    Connector::Rustls(cfg)
}

async fn connect_ws(
    url: &str,
    pin: [u8; 32],
    server_key: &str,
    peer: PeerId,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    tokio_tungstenite::tungstenite::Error,
> {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let sig = compute_hmac_sig(server_key, &peer, ts, "GET", "/api/v1/ws");
    let mut req = url.into_client_request().unwrap();
    req.headers_mut()
        .insert(HDR_PEER, peer.to_hex().parse().unwrap());
    req.headers_mut()
        .insert(HDR_TS, ts.to_string().parse().unwrap());
    req.headers_mut().insert(HDR_SIG, sig.parse().unwrap());

    let (ws, _) = connect_async_tls_with_config(req, None, false, Some(pinned_connector(pin)))
        .await?;
    Ok(ws)
}

#[tokio::test]
async fn weak_server_key_is_rejected() {
    let dir = temp_dir("weak-key");
    let mut cfg = test_cfg(dir.clone());
    cfg.explicit_server_key = Some("too-short".into());
    assert!(start(cfg).await.is_err());

    let mut cfg2 = test_cfg(dir.clone());
    cfg2.explicit_server_key = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
    assert!(start(cfg2).await.is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn stealth_404_and_auth_ban() {
    let dir = temp_dir("stealth-ban");
    let srv = start(test_cfg(dir.clone())).await.unwrap();
    let pin = srv.server_uri.cert_pin_sha256.unwrap();

    let tls_cfg = Arc::new(
        rustls::ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(PinnedCertVerifier::arc(pin))
            .with_no_client_auth(),
    );
    let connector = TlsConnector::from(tls_cfg);

    // Unauthenticated HTTPS GET probes must return 404 with no Server header
    for path in ["/", "/api/v1/health", "/api/v1/ws", "/unknown"] {
        let tcp = tokio::net::TcpStream::connect(srv.tcp_addr).await.unwrap();
        let sn = rustls_pki_types::ServerName::try_from("127.0.0.1").unwrap();
        let tls = connector.connect(sn, tcp).await.unwrap();
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .unwrap();
        tokio::spawn(conn);
        let req = Request::builder()
            .method("GET")
            .uri(path)
            .header(header::HOST, "127.0.0.1")
            .body(http_body_util::Empty::<Bytes>::new())
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), 404, "path {path} must return 404");
        assert!(resp.headers().get(header::SERVER).is_none());
    }

    // Repeated bad HMAC auth attempts trigger 10-failure IP ban
    let wss_url = format!("wss://127.0.0.1:{}/api/v1/ws", srv.tcp_addr.port());
    for i in 0..11 {
        let res = connect_ws(&wss_url, pin, "wrong-key-0123456789abcdef0123456789", PeerId([i; 32])).await;
        assert!(res.is_err());
    }
    // Even with the valid server_key, banned IP must still be denied immediately
    let res_valid_while_banned = connect_ws(
        &wss_url,
        pin,
        &srv.server_uri.server_key,
        PeerId([0x99; 32]),
    )
    .await;
    assert!(res_valid_while_banned.is_err());

    srv.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn peers_discover_sanitize_ping_and_reject_oversized_frame() {
    let dir = temp_dir("discover");
    let srv = start(test_cfg(dir.clone())).await.unwrap();
    let pin = srv.server_uri.cert_pin_sha256.unwrap();
    let wss_url = format!("wss://127.0.0.1:{}/api/v1/ws", srv.tcp_addr.port());

    let peer_a = PeerId([0xAA; 32]);
    let peer_b = PeerId([0xBB; 32]);

    let mut ws_a = connect_ws(&wss_url, pin, &srv.server_uri.server_key, peer_a)
        .await
        .unwrap();
    let reg_a = ClientWsMsg::Register {
        alias: "MacBook-A".into(),
        os: HostOsKind::Macos,
        arch: "aarch64".into(),
        host_enabled: true,
        access_mode: AccessModeHint::PasswordAndTofu,
        direct_addrs: vec![],
        capabilities: HostCapabilities {
            shells: vec!["zsh".into()],
            has_docker: true,
            version: "1.5.10".into(),
        },
        agent_summary: AgentSummary {
            running: 1,
            waiting: 0,
            clis: vec!["claude".into(), "/secret/repo/path".into()],
        },
    };
    ws_a.send(Message::Text(serde_json::to_string(&reg_a).unwrap().into()))
        .await
        .unwrap();

    let welcome_a: ServerWsMsg = match ws_a.next().await.unwrap().unwrap() {
        Message::Text(t) => serde_json::from_str(&t).unwrap(),
        other => panic!("unexpected msg {other:?}"),
    };
    let ticket_a = match welcome_a {
        ServerWsMsg::Welcome {
            relay_ticket,
            peers,
            ..
        } => {
            assert!(peers.is_empty());
            relay_ticket
        }
        other => panic!("expected Welcome, got {other:?}"),
    };
    assert!(srv.auth_state.verify_relay_ticket(&ticket_a, &peer_a).is_ok());
    assert!(srv.auth_state.verify_relay_ticket(&ticket_a, &peer_b).is_err());

    // Peer B joins -> sees Peer A (with sanitized clis), Peer A receives PeerUpsert
    let mut ws_b = connect_ws(&wss_url, pin, &srv.server_uri.server_key, peer_b)
        .await
        .unwrap();
    let reg_b = ClientWsMsg::Register {
        alias: "Studio-B".into(),
        os: HostOsKind::Linux,
        arch: "x86_64".into(),
        host_enabled: true,
        access_mode: AccessModeHint::PasswordOnly,
        direct_addrs: vec![],
        capabilities: HostCapabilities::default(),
        agent_summary: AgentSummary::default(),
    };
    ws_b.send(Message::Text(serde_json::to_string(&reg_b).unwrap().into()))
        .await
        .unwrap();

    let welcome_b: ServerWsMsg = match ws_b.next().await.unwrap().unwrap() {
        Message::Text(t) => serde_json::from_str(&t).unwrap(),
        other => panic!("unexpected msg {other:?}"),
    };
    match welcome_b {
        ServerWsMsg::Welcome { peers, .. } => {
            assert_eq!(peers.len(), 1);
            assert_eq!(peers[0].peer_id, peer_a);
            assert_eq!(peers[0].agent_summary.clis, vec!["claude"]);
        }
        other => panic!("expected Welcome, got {other:?}"),
    }

    let upsert_a: ServerWsMsg = match ws_a.next().await.unwrap().unwrap() {
        Message::Text(t) => serde_json::from_str(&t).unwrap(),
        other => panic!("unexpected msg {other:?}"),
    };
    assert!(matches!(upsert_a, ServerWsMsg::PeerUpsert { peer } if peer.peer_id == peer_b));

    // Ping -> Pong RTT probe
    ws_a.send(Message::Text(
        serde_json::to_string(&ClientWsMsg::Ping {
            seq: 7,
            client_ms: 12345,
        })
        .unwrap()
        .into(),
    ))
    .await
    .unwrap();
    let pong: ServerWsMsg = match ws_a.next().await.unwrap().unwrap() {
        Message::Text(t) => serde_json::from_str(&t).unwrap(),
        other => panic!("unexpected msg {other:?}"),
    };
    assert!(matches!(pong, ServerWsMsg::Pong { seq: 7, client_ms: 12345, .. }));

    // Oversized WS frame (> 16 KiB) must drop the connection
    let huge = "x".repeat(MAX_WS_FRAME_BYTES + 128);
    let _ = ws_b.send(Message::Text(huge.into())).await;
    let after_huge = tokio::time::timeout(Duration::from_secs(2), ws_b.next()).await;
    assert!(
        matches!(after_huge, Ok(None) | Ok(Some(Err(_))) | Ok(Some(Ok(Message::Close(_))))),
        "oversized frame should terminate WS connection: {after_huge:?}"
    );

    // UDP QAD port must not amplify short garbage probes
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    udp.send_to(b"hello", srv.udp_addr).await.unwrap();
    let mut rbuf = [0u8; 2048];
    let udp_res = tokio::time::timeout(Duration::from_millis(150), udp.recv_from(&mut rbuf)).await;
    if let Ok(Ok((n, _))) = udp_res {
        assert!(n <= 5, "UDP must never amplify unverified probes (got {n} bytes)");
    }

    srv.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
