//! NDJSON JSON-RPC server over stdin/stdout (or any async stream pair).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::Result;
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, Notify};
use tracing::{debug, warn};

use crate::protocol::{
    PingResult, PushEvent, RdpConnectParams, RdpDisconnectParams, RdpInputParams, RdpResizeParams,
    RpcRequest, RpcResponse, ShutdownResult, WinEventsParams, WinProcessesParams, WinRmConnParams,
    WinRmExecParams,
};
use crate::rdp::RdpManager;
use crate::winrm;

/// Maximum number of outbound `rdp.frame` NDJSON lines buffered while stdout is backpressured.
/// When full, the oldest superseded frame is dropped so memory stays bounded.
pub const MAX_QUEUED_RDP_FRAMES: usize = 16;

enum WriterMsg {
    Line(String),
    FlushAndStop,
}

/// Bounded ring-buffer queue for outbound RDP video frames.
/// Drops the oldest superseded frame when full so backpressure never causes unbounded memory growth.
struct BoundedFrameQueue {
    buf: StdMutex<VecDeque<String>>,
    notify: Notify,
    cap: usize,
}

impl BoundedFrameQueue {
    fn new(cap: usize) -> Self {
        Self {
            buf: StdMutex::new(VecDeque::with_capacity(cap.min(64))),
            notify: Notify::new(),
            cap: cap.max(1),
        }
    }

    /// Enqueues a serialized `rdp.frame` line, evicting the oldest queued frame if at capacity.
    /// Returns `true` if an older superseded frame was dropped.
    fn push_drop_oldest(&self, line: String) -> bool {
        let mut dropped = false;
        if let Ok(mut q) = self.buf.lock() {
            while q.len() >= self.cap {
                q.pop_front();
                dropped = true;
            }
            q.push_back(line);
        }
        self.notify.notify_one();
        dropped
    }

    fn pop(&self) -> Option<String> {
        self.buf.lock().ok().and_then(|mut q| q.pop_front())
    }

    fn len(&self) -> usize {
        self.buf.lock().map(|q| q.len()).unwrap_or(0)
    }

    fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }
}

/// Thread-safe handle for writing serialized NDJSON lines to stdout (responses & push events).
/// Control messages (RPC responses, `rdp.error`, `rdp.closed`) are prioritized and never dropped;
/// `rdp.frame` events flow through a bounded queue that drops oldest superseded frames on backpressure.
#[derive(Clone)]
pub struct OutboundSink {
    tx: mpsc::UnboundedSender<WriterMsg>,
    frames: Arc<BoundedFrameQueue>,
}

impl OutboundSink {
    fn new(tx: mpsc::UnboundedSender<WriterMsg>, frames: Arc<BoundedFrameQueue>) -> Self {
        Self { tx, frames }
    }

    pub fn send_response(&self, resp: &RpcResponse) {
        match serde_json::to_string(resp) {
            Ok(line) => {
                let _ = self.tx.send(WriterMsg::Line(line));
            }
            Err(e) => {
                warn!("failed to serialize RPC response: {e}");
            }
        }
    }

    pub fn send_event(&self, evt: &PushEvent) {
        if evt.event == "rdp.frame" {
            let _ = self.send_frame_event(evt);
            return;
        }
        match serde_json::to_string(evt) {
            Ok(line) => {
                let _ = self.tx.send(WriterMsg::Line(line));
            }
            Err(e) => {
                warn!("failed to serialize push event: {e}");
            }
        }
    }

    /// Enqueues an `rdp.frame` push event onto the bounded frame queue, dropping the oldest
    /// superseded frame if backpressured. Returns `true` if an older frame was evicted.
    pub fn send_frame_event(&self, evt: &PushEvent) -> bool {
        match serde_json::to_string(evt) {
            Ok(line) => {
                let dropped = self.frames.push_drop_oldest(line);
                if dropped {
                    debug!("outbound RDP frame queue full; dropped oldest superseded frame");
                }
                dropped
            }
            Err(e) => {
                warn!("failed to serialize RDP frame event: {e}");
                false
            }
        }
    }

    pub fn queued_frame_count(&self) -> usize {
        self.frames.len()
    }

    fn flush_and_stop(&self) {
        let _ = self.tx.send(WriterMsg::FlushAndStop);
    }
}

/// Create an `OutboundSink` backed by an unbounded receiver of raw NDJSON strings (for tests).
pub fn channel_sink() -> (OutboundSink, mpsc::UnboundedReceiver<String>) {
    let (wtx, mut wrx) = mpsc::unbounded_channel::<WriterMsg>();
    let frames = Arc::new(BoundedFrameQueue::new(MAX_QUEUED_RDP_FRAMES));
    let frames_writer = Arc::clone(&frames);
    let (out_tx, out_rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        loop {
            if let Ok(msg) = wrx.try_recv() {
                match msg {
                    WriterMsg::Line(s) => {
                        if out_tx.send(s).is_err() {
                            break;
                        }
                    }
                    WriterMsg::FlushAndStop => break,
                }
                continue;
            }
            if let Some(line) = frames_writer.pop() {
                if out_tx.send(line).is_err() {
                    break;
                }
                continue;
            }
            tokio::select! {
                biased;
                msg = wrx.recv() => match msg {
                    Some(WriterMsg::Line(s)) => {
                        if out_tx.send(s).is_err() {
                            break;
                        }
                    }
                    Some(WriterMsg::FlushAndStop) | None => break,
                },
                () = frames_writer.notified() => {}
            }
        }
    });
    (OutboundSink::new(wtx, frames), out_rx)
}

/// Run the NDJSON JSON-RPC loop until `shutdown` RPC is received or `reader` hits EOF.
pub async fn serve_ndjson<R, W>(mut reader: R, mut writer: W) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (tx, mut rx) = mpsc::unbounded_channel::<WriterMsg>();
    let frames = Arc::new(BoundedFrameQueue::new(MAX_QUEUED_RDP_FRAMES));
    let frames_writer = Arc::clone(&frames);
    let sink = OutboundSink::new(tx, frames);
    let rdp = Arc::new(RdpManager::new(sink.clone()));

    let writer_task = tokio::spawn(async move {
        loop {
            if let Ok(msg) = rx.try_recv() {
                match msg {
                    WriterMsg::Line(mut line) => {
                        line.push('\n');
                        if writer.write_all(line.as_bytes()).await.is_err() {
                            break;
                        }
                        if writer.flush().await.is_err() {
                            break;
                        }
                    }
                    WriterMsg::FlushAndStop => {
                        let _ = writer.flush().await;
                        break;
                    }
                }
                continue;
            }
            if let Some(mut line) = frames_writer.pop() {
                line.push('\n');
                if writer.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if writer.flush().await.is_err() {
                    break;
                }
                continue;
            }
            tokio::select! {
                biased;
                msg = rx.recv() => match msg {
                    Some(WriterMsg::Line(mut line)) => {
                        line.push('\n');
                        if writer.write_all(line.as_bytes()).await.is_err() {
                            break;
                        }
                        if writer.flush().await.is_err() {
                            break;
                        }
                    }
                    Some(WriterMsg::FlushAndStop) => {
                        let _ = writer.flush().await;
                        break;
                    }
                    None => break,
                },
                () = frames_writer.notified() => {}
            }
        }
        let _ = writer.flush().await;
    });

    let in_flight = Arc::new(AtomicUsize::new(0));
    let drained_notify = Arc::new(Notify::new());
    let mut explicit_shutdown = false;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            debug!("stdin reached EOF; shutting down sidecar");
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: RpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                sink.send_response(&RpcResponse::err(0, format!("invalid JSON request: {e}")));
                continue;
            }
        };

        if req.method == "ping" {
            let payload = serde_json::to_value(PingResult::current())
                .unwrap_or_else(|_| json!({ "ok": true, "protocol_api": 1 }));
            sink.send_response(&RpcResponse::ok(req.id, payload));
            continue;
        }

        if req.method == "shutdown" {
            debug!(id = req.id, "received shutdown RPC");
            rdp.shutdown_all().await;
            // Allow already-pipelined fast requests (e.g. control/error RPCs sent just ahead of
            // shutdown on stdin) a short window to finish emitting their responses without hanging
            // on slow network requests.
            if in_flight.load(Ordering::Acquire) > 0 {
                let _ = tokio::time::timeout(Duration::from_millis(250), async {
                    while in_flight.load(Ordering::Acquire) > 0 {
                        drained_notify.notified().await;
                    }
                })
                .await;
            }
            let payload = serde_json::to_value(ShutdownResult { shutdown: true })
                .unwrap_or_else(|_| json!({ "shutdown": true }));
            sink.send_response(&RpcResponse::ok(req.id, payload));
            explicit_shutdown = true;
            break;
        }

        in_flight.fetch_add(1, Ordering::AcqRel);
        let in_flight_cloned = Arc::clone(&in_flight);
        let drained_cloned = Arc::clone(&drained_notify);
        let sink_cloned = sink.clone();
        let rdp_cloned = Arc::clone(&rdp);
        tokio::spawn(async move {
            let response = dispatch_request(req, rdp_cloned).await;
            sink_cloned.send_response(&response);
            if in_flight_cloned.fetch_sub(1, Ordering::AcqRel) == 1 {
                drained_cloned.notify_waiters();
            }
        });
    }

    if !explicit_shutdown {
        rdp.shutdown_all().await;
    } else {
        sink.flush_and_stop();
    }

    // Release our handle so EOF waits for in-flight RPC tasks to drain and flush cleanly.
    drop(rdp);
    drop(sink);
    let _ = writer_task.await;
    Ok(())
}

async fn dispatch_request(req: RpcRequest, rdp: Arc<RdpManager>) -> RpcResponse {
    let id = req.id;
    match handle_method(&req.method, req.params, &rdp).await {
        Ok(val) => RpcResponse::ok(id, val),
        Err(e) => RpcResponse::err(id, format!("{e:#}")),
    }
}

async fn handle_method(method: &str, params: Value, rdp: &Arc<RdpManager>) -> Result<Value> {
    match method {
        "ping" => Ok(serde_json::to_value(PingResult::current())?),

        // --- WinRM / WS-Man ---
        "winrm.test" => {
            let conn: WinRmConnParams = parse_params(params)?;
            let res = winrm::test_connection(&conn).await?;
            Ok(serde_json::to_value(res)?)
        }
        "winrm.exec" => {
            let exec: WinRmExecParams = parse_params(params)?;
            let res = winrm::exec_command(&exec).await?;
            Ok(serde_json::to_value(res)?)
        }
        "winrm.stats" => {
            let conn: WinRmConnParams = parse_params(params)?;
            let res = winrm::fetch_stats(&conn).await?;
            Ok(serde_json::to_value(res)?)
        }
        "winrm.processes" => {
            let p: WinProcessesParams = parse_params(params)?;
            let res = winrm::fetch_processes(&p.conn, p.limit.unwrap_or(40)).await?;
            Ok(serde_json::to_value(res)?)
        }
        "winrm.services" => {
            let conn: WinRmConnParams = parse_params(params)?;
            let res = winrm::fetch_services(&conn).await?;
            Ok(serde_json::to_value(res)?)
        }
        "winrm.events" => {
            let p: WinEventsParams = parse_params(params)?;
            let res = winrm::fetch_events(
                &p.conn,
                p.log_name.as_deref().unwrap_or("System"),
                p.level.as_deref(),
                p.max_events.unwrap_or(50),
            )
            .await?;
            Ok(serde_json::to_value(res)?)
        }
        "winrm.tasks" => {
            let conn: WinRmConnParams = parse_params(params)?;
            let res = winrm::fetch_tasks(&conn).await?;
            Ok(serde_json::to_value(res)?)
        }
        "winrm.iis" => {
            let conn: WinRmConnParams = parse_params(params)?;
            let res = winrm::fetch_iis(&conn).await?;
            Ok(serde_json::to_value(res)?)
        }

        // --- Embedded RDP ---
        "rdp.connect" => {
            let p: RdpConnectParams = parse_params(params)?;
            let res = rdp.connect(p).await?;
            Ok(serde_json::to_value(res)?)
        }
        "rdp.input" => {
            let p: RdpInputParams = parse_params(params)?;
            rdp.send_input(p).await?;
            Ok(json!({ "ok": true }))
        }
        "rdp.resize" => {
            let p: RdpResizeParams = parse_params(params)?;
            let res = rdp.resize(p).await?;
            Ok(serde_json::to_value(res)?)
        }
        "rdp.disconnect" => {
            let p: RdpDisconnectParams = parse_params(params)?;
            let res = rdp.disconnect(&p.session_id).await?;
            Ok(serde_json::to_value(res)?)
        }

        other => anyhow::bail!("unknown method: {other}"),
    }
}

fn parse_params<T: serde::de::DeserializeOwned>(params: Value) -> Result<T> {
    let val = if params.is_null() {
        Value::Object(serde_json::Map::new())
    } else {
        params
    };
    serde_json::from_value(val).map_err(|e| anyhow::anyhow!("invalid params: {e}"))
}
