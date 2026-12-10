use std::collections::HashMap;
use std::sync::Mutex;

use shellax_p2p_proto::peer::PeerId;
use shellax_p2p_proto::signaling::{PeerSummary, ServerWsMsg};
use tokio::sync::mpsc;

pub type WsOutTx = mpsc::Sender<ServerWsMsg>;

struct PeerSlot {
    conn_seq: u64,
    summary: PeerSummary,
    tx: WsOutTx,
}

pub struct RegistryState {
    max_peers_per_tenant: usize,
    tenants: Mutex<HashMap<[u8; 32], HashMap<PeerId, PeerSlot>>>,
    next_seq: std::sync::atomic::AtomicU64,
}

impl RegistryState {
    pub fn new(max_peers_per_tenant: usize) -> Self {
        Self {
            max_peers_per_tenant: max_peers_per_tenant.max(1),
            tenants: Mutex::new(HashMap::new()),
            next_seq: std::sync::atomic::AtomicU64::new(1),
        }
    }

    /// Registers/replaces a peer in `tenant`, returning `(conn_seq, current_other_peers)`.
    pub fn register_peer(
        &self,
        tenant: [u8; 32],
        summary: PeerSummary,
        tx: WsOutTx,
    ) -> anyhow::Result<(u64, Vec<PeerSummary>)> {
        let seq = self
            .next_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut tenants = self.tenants.lock().unwrap();
        let peers = tenants.entry(tenant).or_default();
        if !peers.contains_key(&summary.peer_id) && peers.len() >= self.max_peers_per_tenant {
            anyhow::bail!("tenant peer limit reached ({})", self.max_peers_per_tenant);
        }

        let peer_id = summary.peer_id;
        let others: Vec<PeerSummary> = peers
            .iter()
            .filter(|(id, _)| *id != &peer_id)
            .map(|(_, s)| s.summary.clone())
            .collect();

        // Broadcast upsert to existing peers in the same tenant
        let msg = ServerWsMsg::PeerUpsert {
            peer: summary.clone(),
        };
        for (id, slot) in peers.iter() {
            if id != &peer_id {
                let _ = slot.tx.try_send(msg.clone());
            }
        }

        peers.insert(
            peer_id,
            PeerSlot {
                conn_seq: seq,
                summary,
                tx,
            },
        );
        Ok((seq, others))
    }

    pub fn update_peer(&self, tenant: [u8; 32], conn_seq: u64, summary: PeerSummary) {
        let mut tenants = self.tenants.lock().unwrap();
        let Some(peers) = tenants.get_mut(&tenant) else {
            return;
        };
        let peer_id = summary.peer_id;
        let Some(slot) = peers.get_mut(&peer_id) else {
            return;
        };
        if slot.conn_seq != conn_seq {
            return;
        }
        slot.summary = summary.clone();
        let msg = ServerWsMsg::PeerUpsert { peer: summary };
        for (id, s) in peers.iter() {
            if id != &peer_id {
                let _ = s.tx.try_send(msg.clone());
            }
        }
    }

    pub fn remove_peer(&self, tenant: [u8; 32], peer_id: PeerId, conn_seq: u64) {
        let mut tenants = self.tenants.lock().unwrap();
        let Some(peers) = tenants.get_mut(&tenant) else {
            return;
        };
        if peers.get(&peer_id).is_some_and(|s| s.conn_seq == conn_seq) {
            peers.remove(&peer_id);
            let msg = ServerWsMsg::PeerOffline { peer_id };
            for s in peers.values() {
                let _ = s.tx.try_send(msg.clone());
            }
            if peers.is_empty() {
                tenants.remove(&tenant);
            }
        }
    }
}
