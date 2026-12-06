//! Concurrent embedded RDP session manager keyed by `session_id`.

pub mod session;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::protocol::{
    RdpConnectParams, RdpConnectResult, RdpDisconnectResult, RdpInputParams, RdpResizeParams,
    RdpResizeResult,
};
use crate::rpc::OutboundSink;
use session::{normalize_desktop_size, translate_input_operations, SessionCommand};

struct SessionEntry {
    cmd_tx: mpsc::UnboundedSender<SessionCommand>,
    width: u16,
    height: u16,
    join: Option<JoinHandle<()>>,
}

/// Manages multiple concurrent IronRDP sessions inside the sidecar process.
pub struct RdpManager {
    sink: OutboundSink,
    sessions: Arc<Mutex<HashMap<String, SessionEntry>>>,
}

impl RdpManager {
    pub fn new(sink: OutboundSink) -> Self {
        Self {
            sink,
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn active_session_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// Spawn a new async IronRDP session and return `{ session_id, width, height }` immediately.
    /// Frame updates, errors, and disconnects are streamed via `rdp.frame` / `rdp.error` / `rdp.closed`.
    pub async fn connect(&self, params: RdpConnectParams) -> Result<RdpConnectResult> {
        if params.host.trim().is_empty() {
            bail!("rdp.connect host must not be empty");
        }
        if params.port == 0 {
            bail!("rdp.connect port must be between 1 and 65535");
        }

        let session_id = params
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("rdp-{}", Uuid::new_v4()));

        let (width, height) = normalize_desktop_size(params.width, params.height);

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();

        // Insert session slot BEFORE spawning so a fast-failing task can never race `on_exit`
        // ahead of insertion and leave a stale entry behind.
        {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if guard.contains_key(&session_id) {
                bail!("RDP session '{session_id}' already exists");
            }
            guard.insert(
                session_id.clone(),
                SessionEntry {
                    cmd_tx,
                    width,
                    height,
                    join: None,
                },
            );
        }

        let sessions_ref = Arc::clone(&self.sessions);
        let on_exit: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |sid: &str| {
            if let Ok(mut map) = sessions_ref.lock() {
                map.remove(sid);
            }
        });

        let sid_for_task = session_id.clone();
        let sink_for_task = self.sink.clone();
        let join = tokio::spawn(async move {
            session::run_session(
                sid_for_task,
                params,
                width,
                height,
                cmd_rx,
                sink_for_task,
                on_exit,
            )
            .await;
        });

        {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.get_mut(&session_id) {
                entry.join = Some(join);
            }
        }

        Ok(RdpConnectResult {
            session_id,
            width,
            height,
        })
    }

    /// Translate and forward an input event to the active RDP session.
    pub async fn send_input(&self, params: RdpInputParams) -> Result<()> {
        let ops = translate_input_operations(&params)?;
        let tx = {
            let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .get(&params.session_id)
                .map(|e| e.cmd_tx.clone())
                .ok_or_else(|| anyhow!("RDP session '{}' not found", params.session_id))?
        };
        tx.send(SessionCommand::Input(ops))
            .map_err(|_| anyhow!("RDP session '{}' is no longer running", params.session_id))?;
        Ok(())
    }

    /// Request a DisplayControl desktop resize (or record desired viewport until ready).
    pub async fn resize(&self, params: RdpResizeParams) -> Result<RdpResizeResult> {
        let (adj_w, adj_h) = normalize_desktop_size(params.width, params.height);
        let tx = {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard
                .get_mut(&params.session_id)
                .ok_or_else(|| anyhow!("RDP session '{}' not found", params.session_id))?;
            entry.width = adj_w;
            entry.height = adj_h;
            entry.cmd_tx.clone()
        };

        let (reply_tx, reply_rx) = oneshot::channel();
        if tx
            .send(SessionCommand::Resize {
                width: adj_w,
                height: adj_h,
                reply: reply_tx,
            })
            .is_err()
        {
            bail!("RDP session '{}' is no longer running", params.session_id);
        }

        // If the session is still completing its initial handshake, don't hang RPC callers forever.
        match tokio::time::timeout(Duration::from_secs(2), reply_rx).await {
            Ok(Ok(Ok((w, h, sent)))) => Ok(RdpResizeResult {
                width: w,
                height: h,
                sent,
            }),
            Ok(Ok(Err(e))) => Err(e),
            Ok(Err(_)) => Ok(RdpResizeResult {
                width: adj_w,
                height: adj_h,
                sent: false,
            }),
            Err(_) => Ok(RdpResizeResult {
                width: adj_w,
                height: adj_h,
                sent: false,
            }),
        }
    }

    /// Cleanly disconnect a specific RDP session.
    pub async fn disconnect(&self, session_id: &str) -> Result<RdpDisconnectResult> {
        let entry = {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(session_id)
        };
        let Some(entry) = entry else {
            return Ok(RdpDisconnectResult {
                disconnected: false,
            });
        };
        let _ = entry.cmd_tx.send(SessionCommand::Disconnect);
        if let Some(join) = entry.join {
            let _ = tokio::time::timeout(Duration::from_secs(2), join).await;
        }
        Ok(RdpDisconnectResult { disconnected: true })
    }

    /// Cleanly disconnect all active RDP sessions (called on `shutdown` RPC or stdin EOF).
    pub async fn shutdown_all(&self) {
        let entries: Vec<SessionEntry> = {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            guard.drain().map(|(_, v)| v).collect()
        };
        for entry in &entries {
            let _ = entry.cmd_tx.send(SessionCommand::Disconnect);
        }
        for entry in entries {
            if let Some(join) = entry.join {
                let _ = tokio::time::timeout(Duration::from_secs(1), join).await;
            }
        }
    }
}
