use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const AUTH_FAIL_THRESHOLD: u32 = 10;
const AUTH_BAN_DURATION: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
struct IpTrack {
    active_conns: usize,
    failures: u32,
    banned_until: Option<Instant>,
}

pub struct GuardState {
    max_conn_per_ip: usize,
    ips: Mutex<HashMap<IpAddr, IpTrack>>,
}

pub struct IpPermit {
    guard: Arc<GuardState>,
    ip: IpAddr,
}

impl Drop for IpPermit {
    fn drop(&mut self) {
        if let Ok(mut map) = self.guard.ips.lock() {
            if let Some(t) = map.get_mut(&self.ip) {
                t.active_conns = t.active_conns.saturating_sub(1);
                if t.active_conns == 0 && t.failures == 0 && t.banned_until.is_none() {
                    map.remove(&self.ip);
                }
            }
        }
    }
}

impl GuardState {
    pub fn new(max_conn_per_ip: usize) -> Self {
        Self {
            max_conn_per_ip: max_conn_per_ip.max(1),
            ips: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_banned(&self, ip: IpAddr) -> bool {
        let mut map = self.ips.lock().unwrap();
        let now = Instant::now();
        if let Some(t) = map.get_mut(&ip) {
            if let Some(until) = t.banned_until {
                if now < until {
                    return true;
                }
                t.banned_until = None;
                t.failures = 0;
            }
        }
        false
    }

    pub fn try_acquire_ip(self: &Arc<Self>, ip: IpAddr) -> Option<IpPermit> {
        let mut map = self.ips.lock().unwrap();
        let now = Instant::now();
        let entry = map.entry(ip).or_default();
        if let Some(until) = entry.banned_until {
            if now < until {
                return None;
            }
            entry.banned_until = None;
            entry.failures = 0;
        }
        if entry.active_conns >= self.max_conn_per_ip {
            return None;
        }
        entry.active_conns += 1;
        Some(IpPermit {
            guard: self.clone(),
            ip,
        })
    }

    /// Records a failed auth attempt; bans the source IP for 15 minutes after 10 failures.
    pub fn record_auth_failure(&self, ip: IpAddr, reason: &str) {
        let mut map = self.ips.lock().unwrap();
        let entry = map.entry(ip).or_default();
        entry.failures = entry.failures.saturating_add(1);
        if entry.failures >= AUTH_FAIL_THRESHOLD {
            entry.banned_until = Some(Instant::now() + AUTH_BAN_DURATION);
            tracing::warn!(
                target: "shellax_server::security",
                %ip,
                failures = entry.failures,
                ban_secs = AUTH_BAN_DURATION.as_secs(),
                reason,
                "shellax-server auth brute-force ban triggered (fail2ban-match)"
            );
        } else {
            tracing::debug!(%ip, failures = entry.failures, reason, "auth failure");
        }
    }

    pub fn record_auth_success(&self, ip: IpAddr) {
        let mut map = self.ips.lock().unwrap();
        if let Some(entry) = map.get_mut(&ip) {
            entry.failures = 0;
            entry.banned_until = None;
        }
    }
}
