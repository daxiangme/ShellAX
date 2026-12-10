use std::sync::Arc;
use std::time::Duration;

use shellax_p2p::auth::{HostAuthGate, HostPasswordHash, OutboundAuth, RemoteAccessMode, TrustedPeerStore};
use shellax_p2p::discovery::{spawn_discovery, DiscoveryEvent, LocalNodeStatus, ServerConnectionState};
use shellax_p2p::network::NetworkRouteMode;
use shellax_p2p::node::P2pNode;
use shellax_p2p_proto::stream::StreamKind;
use shellax_p2p_proto::uri::TlsMode;
use shellax_server::{start, ServerConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn two_p2p_nodes_discover_and_connect_via_self_hosted_server() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let dir = std::env::temp_dir().join(format!(
        "shellax-e2e-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let srv = start(ServerConfig {
        tcp_listen: "127.0.0.1:0".parse().unwrap(),
        udp_listen: "127.0.0.1:0".parse().unwrap(),
        public_host: "127.0.0.1".into(),
        public_tcp_port: 0,
        public_udp_port: 0,
        data_dir: dir.clone(),
        explicit_server_key: None,
        tls_mode: TlsMode::Pin,
        max_peers_per_tenant: 16,
        max_conn_per_ip: 32,
        rate_limit_mbps: None,
        establish_timeout: Duration::from_secs(5),
    })
    .await
    .unwrap();

    let uri = srv.server_uri.clone();

    let host_node = P2pNode::bind([0xA1; 32], Some(&uri), NetworkRouteMode::Auto)
        .await
        .unwrap();
    let client_node = P2pNode::bind([0xB2; 32], Some(&uri), NetworkRouteMode::Auto)
        .await
        .unwrap();

    let gate = HostAuthGate::new(host_node.peer_id, TrustedPeerStore::in_memory(), None);
    gate.set_host_enabled(true);
    gate.set_access_mode(RemoteAccessMode::PasswordOnly);
    gate.set_password_hash(Some(HostPasswordHash::create("relay-e2e-pw").unwrap()));

    let _accept = host_node.spawn_accept_loop(
        gate,
        Arc::new(|kind, _meta, mut stream, _rec| {
            tokio::spawn(async move {
                if kind == StreamKind::SshTunnel {
                    let mut buf = [0u8; 4];
                    if stream.read_exact(&mut buf).await.is_ok() {
                        let _ = stream.write_all(&buf).await;
                        let _ = stream.flush().await;
                    }
                }
            });
        }),
    );

    let (ev_tx, ev_rx) = flume::unbounded();
    let mut host_disc = spawn_discovery(
        uri.clone(),
        host_node.peer_id,
        LocalNodeStatus {
            alias: "Home-Host".into(),
            host_enabled: true,
            ..Default::default()
        },
        host_node.mem_lookup.clone(),
        host_node.relay_map.clone(),
        None,
    );
    let mut client_disc = spawn_discovery(
        uri.clone(),
        client_node.peer_id,
        LocalNodeStatus {
            alias: "Travel-Laptop".into(),
            host_enabled: false,
            ..Default::default()
        },
        client_node.mem_lookup.clone(),
        client_node.relay_map.clone(),
        Some(ev_tx),
    );

    // Wait until client_disc sees Home-Host AND has connected state with ticket
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut saw_host = false;
    let mut saw_connected = false;
    while tokio::time::Instant::now() < deadline && (!saw_host || !saw_connected) {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(200), ev_rx.recv_async()).await {
            match ev {
                DiscoveryEvent::StateChanged(ServerConnectionState::Connected { .. }) => {
                    saw_connected = true;
                }
                DiscoveryEvent::PeersUpdated(peers)
                    if peers.iter().any(|p| p.peer_id == host_node.peer_id) =>
                {
                    saw_host = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_connected && saw_host, "client failed to discover host via server");

    // Dial Home-Host using Relay URL + MemoryLookup populated by Discovery
    let relay_url = uri.relay_url();
    let conn = client_node
        .connect_peer(
            host_node.peer_id,
            Some(&relay_url),
            &[],
            &OutboundAuth {
                client_alias: "Travel-Laptop".into(),
                client_os: "macos".into(),
                client_version: "1.5.10".into(),
                password: Some("relay-e2e-pw".into()),
                allow_tofu_fallback: false,
                tofu_note: String::new(),
            },
        )
        .await
        .unwrap();

    let mut st = conn.open_stream(StreamKind::SshTunnel, "{}").await.unwrap();
    st.write_all(b"ping").await.unwrap();
    st.flush().await.unwrap();
    let mut got = [0u8; 4];
    st.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"ping");

    host_disc.stop();
    client_disc.stop();
    client_node.close().await;
    host_node.close().await;
    srv.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
