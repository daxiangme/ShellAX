use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use shellax_p2p::auth::HostAuthGate;
use shellax_p2p::node::PathTelemetry;
use shellax_p2p_proto::peer::PeerId;
use tokio::sync::Notify;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveGuest {
    pub conn_id: u64,
    pub peer_id: PeerId,
    pub short_id: String,
    pub alias: String,
    pub connected_at_unix: i64,
    pub is_direct: bool,
    pub rtt_ms: Option<u32>,
}

/// Tracks active remote guests and enforces instant emergency disconnect & host lock.
pub struct HostGuard {
    gate: Arc<HostAuthGate>,
    next_conn_id: AtomicU64,
    guests: RwLock<HashMap<u64, (ActiveGuest, Arc<Notify>)>>,
    denied_sftp_count: AtomicU64,
}

impl HostGuard {
    pub fn new(gate: Arc<HostAuthGate>) -> Arc<Self> {
        Arc::new(Self {
            gate,
            next_conn_id: AtomicU64::new(1),
            guests: RwLock::new(HashMap::new()),
            denied_sftp_count: AtomicU64::new(0),
        })
    }

    pub fn gate(&self) -> &Arc<HostAuthGate> {
        &self.gate
    }

    pub fn is_locked(&self) -> bool {
        self.gate.is_locked() || !self.gate.is_host_enabled()
    }

    pub fn register_guest(
        &self,
        peer_id: PeerId,
        alias: String,
        telemetry: PathTelemetry,
    ) -> (u64, Arc<Notify>) {
        let conn_id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        let cancel = Arc::new(Notify::new());
        let guest = ActiveGuest {
            conn_id,
            peer_id,
            short_id: peer_id.short_id().to_string(),
            alias,
            connected_at_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64,
            is_direct: telemetry.is_direct,
            rtt_ms: telemetry.rtt_ms,
        };
        self.guests.write().unwrap().insert(conn_id, (guest, cancel.clone()));
        (conn_id, cancel)
    }

    pub fn unregister_guest(&self, conn_id: u64) {
        self.guests.write().unwrap().remove(&conn_id);
    }

    pub fn active_guests(&self) -> Vec<ActiveGuest> {
        let mut out: Vec<_> = self
            .guests
            .read()
            .unwrap()
            .values()
            .map(|(g, _)| g.clone())
            .collect();
        out.sort_by_key(|g| g.conn_id);
        out
    }

    pub fn guest_count(&self) -> usize {
        self.guests.read().unwrap().len()
    }

    pub fn disconnect_peer(&self, peer_id: &PeerId) {
        let targets: Vec<Arc<Notify>> = self
            .guests
            .read()
            .unwrap()
            .values()
            .filter(|(g, _)| &g.peer_id == peer_id)
            .map(|(_, n)| n.clone())
            .collect();
        for n in targets {
            n.notify_waiters();
        }
    }

    pub fn lock_and_disconnect_all(&self) {
        self.gate.set_locked(true);
        let all: Vec<Arc<Notify>> = self
            .guests
            .read()
            .unwrap()
            .values()
            .map(|(_, n)| n.clone())
            .collect();
        for n in all {
            n.notify_waiters();
        }
    }

    pub fn unlock(&self) {
        self.gate.set_locked(false);
    }

    pub fn record_sftp_denied(&self) {
        self.denied_sftp_count.fetch_add(1, Ordering::Relaxed);
    }

    pub fn denied_sftp_count(&self) -> u64 {
        self.denied_sftp_count.load(Ordering::Relaxed)
    }
}
