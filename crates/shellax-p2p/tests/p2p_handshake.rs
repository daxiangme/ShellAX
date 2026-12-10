use std::sync::Arc;
use std::time::Duration;

use shellax_p2p::auth::{
    HostAuthGate, HostPasswordHash, OutboundAuth, RemoteAccessMode, TofuDecision, TrustedPeerStore,
};
use shellax_p2p::network::NetworkRouteMode;
use shellax_p2p::node::P2pNode;
use shellax_p2p_proto::stream::StreamKind;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn direct_two_nodes_password_and_tofu_and_lock() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let host_node = P2pNode::bind([0x11; 32], None, NetworkRouteMode::Auto)
        .await
        .unwrap();
    let client_node = P2pNode::bind([0x22; 32], None, NetworkRouteMode::Auto)
        .await
        .unwrap();

    let (tofu_tx, tofu_rx) = flume::unbounded();
    let gate = HostAuthGate::new(host_node.peer_id, TrustedPeerStore::in_memory(), Some(tofu_tx));
    gate.set_host_enabled(true);
    gate.set_access_mode(RemoteAccessMode::PasswordAndTofu);
    gate.set_password_hash(Some(HostPasswordHash::create("remote-pass-99").unwrap()));

    let _accept = host_node.spawn_accept_loop(
        gate.clone(),
        Arc::new(|kind, _meta, mut stream, _rec| {
            tokio::spawn(async move {
                if kind == StreamKind::SshTunnel {
                    let mut buf = [0u8; 5];
                    if stream.read_exact(&mut buf).await.is_ok() {
                        let _ = stream.write_all(&buf).await;
                        let _ = stream.flush().await;
                    }
                }
            });
        }),
    );

    let host_addr = host_node.endpoint.addr();
    client_node.add_direct_peer(host_node.peer_id, host_addr.clone());

    // 1. Password authentication + stream echo
    let conn = client_node
        .connect_peer(
            host_node.peer_id,
            None,
            &[],
            &OutboundAuth {
                client_alias: "Laptop".into(),
                client_os: "macos".into(),
                client_version: "1.5.10".into(),
                password: Some("remote-pass-99".into()),
                allow_tofu_fallback: false,
                tofu_note: String::new(),
            },
        )
        .await
        .unwrap();

    let mut st = conn.open_stream(StreamKind::SshTunnel, "{}").await.unwrap();
    st.write_all(b"hello").await.unwrap();
    st.flush().await.unwrap();
    let mut echo = [0u8; 5];
    st.read_exact(&mut echo).await.unwrap();
    assert_eq!(&echo, b"hello");

    // 2. TOFU fallback when no password supplied
    let client_tofu = P2pNode::bind([0x33; 32], None, NetworkRouteMode::Auto)
        .await
        .unwrap();
    client_tofu.add_direct_peer(host_node.peer_id, host_addr);
    tokio::spawn(async move {
        let p = tofu_rx.recv_async().await.unwrap();
        let _ = p.reply.send(TofuDecision::AllowOnce);
    });
    let conn2 = client_tofu
        .connect_peer(
            host_node.peer_id,
            None,
            &[],
            &OutboundAuth {
                client_alias: "Work-PC".into(),
                client_os: "windows".into(),
                client_version: "1.5.10".into(),
                password: None,
                allow_tofu_fallback: true,
                tofu_note: "need check agent".into(),
            },
        )
        .await
        .unwrap();
    assert!(!conn2.is_closed());

    // 3. Global lock closes active connections
    gate.set_locked(true);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(conn.is_closed());

    client_node.close().await;
    client_tofu.close().await;
    host_node.close().await;
}
