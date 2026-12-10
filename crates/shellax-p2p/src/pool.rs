use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use shellax_p2p_proto::peer::PeerId;
use tokio::sync::Mutex;

use crate::auth::OutboundAuth;
use crate::node::{P2pConn, P2pNode};

/// Connection pool keyed by `PeerId`, coalescing concurrent dials cleanly.
#[derive(Default)]
pub struct P2pPool {
    conns: Mutex<HashMap<PeerId, Arc<P2pConn>>>,
}

impl P2pPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn get_live(&self, peer: &PeerId) -> Option<Arc<P2pConn>> {
        let mut map = self.conns.lock().await;
        map.retain(|_, c| !c.is_closed());
        map.get(peer).cloned()
    }

    pub async fn get_or_connect(
        &self,
        node: &P2pNode,
        target_peer: PeerId,
        relay_url: Option<&str>,
        direct_addrs: &[std::net::SocketAddr],
        auth: &OutboundAuth,
    ) -> Result<Arc<P2pConn>> {
        if let Some(existing) = self.get_live(&target_peer).await {
            return Ok(existing);
        }
        let conn = node
            .connect_peer(target_peer, relay_url, direct_addrs, auth)
            .await?;
        let mut map = self.conns.lock().await;
        map.insert(target_peer, conn.clone());
        Ok(conn)
    }

    pub async fn disconnect(&self, peer: &PeerId) {
        if let Some(c) = self.conns.lock().await.remove(peer) {
            c.conn.close(0u32.into(), b"user disconnect");
        }
    }

    pub async fn disconnect_all(&self) {
        let drained: Vec<_> = self.conns.lock().await.drain().collect();
        for (_, c) in drained {
            c.conn.close(0u32.into(), b"disconnect all");
        }
    }
}
