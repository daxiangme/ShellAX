//! Direct low-overhead PTY stream (`StreamKind::DirectPty = 0x03`) with monotonic `u64`
//! ring-buffer offset tracking so P2P reconnects replay strictly missing bytes without
//! duplicating screen history or killing the hosted PTY/Agent process.
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, bail, ensure, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Mutex;

use crate::session_mgr::{CreateSessionOpts, SessionManager};

const MAX_DIRECT_PTY_FRAME: usize = 4 * 1024 * 1024;

const TAG_ATTACH: u8 = 0x01;
const TAG_INPUT: u8 = 0x02;
const TAG_RESIZE: u8 = 0x03;
const TAG_DETACH: u8 = 0x04;

const TAG_ATTACHED: u8 = 0x81;
const TAG_OUTPUT: u8 = 0x82;
const TAG_EXITED: u8 = 0x83;
const TAG_ERROR: u8 = 0x84;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DirectPtyAttachReq {
    pub session_id: Option<String>,
    pub since_offset: Option<u64>,
    pub cols: u16,
    pub rows: u16,
    pub cwd: Option<String>,
    pub program: Option<String>,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectPtyAttached {
    pub session_id: String,
    pub next_offset: u64,
    pub alive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirectPtyEvent {
    Output { offset: u64, bytes: Vec<u8> },
    Exited { code: i32 },
    Error(String),
}

async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, tag: u8, payload: &[u8]) -> Result<()> {
    ensure!(
        payload.len() <= MAX_DIRECT_PTY_FRAME,
        "DirectPty payload exceeds max frame size"
    );
    let mut hdr = [0u8; 5];
    hdr[0] = tag;
    hdr[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    writer.write_all(&hdr).await?;
    if !payload.is_empty() {
        writer.write_all(payload).await?;
    }
    writer.flush().await?;
    Ok(())
}

async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<(u8, Vec<u8>)>> {
    let mut hdr = [0u8; 5];
    match reader.read_exact(&mut hdr).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let tag = hdr[0];
    let len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    ensure!(len <= MAX_DIRECT_PTY_FRAME, "invalid DirectPty frame len {len}");
    let mut payload = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut payload).await?;
    }
    Ok(Some((tag, payload)))
}

/// Serves one `StreamKind::DirectPty` attachment backed by `SessionManager`.
/// Dropping or closing the stream detaches cleanly WITHOUT killing the hosted process.
pub async fn serve_direct_pty_stream<S>(stream: S, sessions: Arc<SessionManager>) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let Some((tag, payload)) = read_frame(&mut reader).await? else {
        return Ok(());
    };
    if tag != TAG_ATTACH {
        let _ = write_frame(&mut writer, TAG_ERROR, b"first frame must be Attach").await;
        bail!("expected DirectPty Attach frame");
    }
    let req: DirectPtyAttachReq = match serde_json::from_slice(&payload) {
        Ok(r) => r,
        Err(e) => {
            let msg = format!("invalid Attach payload: {e}");
            let _ = write_frame(&mut writer, TAG_ERROR, msg.as_bytes()).await;
            return Err(anyhow!(msg));
        }
    };

    let ms = match sessions.get_or_create(
        req.session_id.as_deref(),
        CreateSessionOpts {
            session_id: req.session_id.clone(),
            cwd: req.cwd.map(PathBuf::from),
            program: req.program,
            args: req.args,
            cols: if req.cols == 0 { 120 } else { req.cols },
            rows: if req.rows == 0 { 36 } else { req.rows },
            ..Default::default()
        },
    ) {
        Ok(ms) => ms,
        Err(e) => {
            let msg = format!("{e:#}");
            let _ = write_frame(&mut writer, TAG_ERROR, msg.as_bytes()).await;
            return Err(anyhow!(msg));
        }
    };

    // Subscribe BEFORE starting/snapshot so no bytes slip between snapshot & broadcast receiver.
    let (raw_snapshot, snap_end, mut rx) = ms.attach(req.since_offset);
    let raw_len = raw_snapshot.len() as u64;
    let start_cols = if req.cols == 0 { ms.dims().0 } else { req.cols };
    let start_rows = if req.rows == 0 { ms.dims().1 } else { req.rows };
    let started_now = match ms.ensure_started(start_cols, start_rows) {
        Ok(started) => started,
        Err(e) => {
            let msg = format!("{e:#}");
            let _ = write_frame(&mut writer, TAG_ERROR, msg.as_bytes()).await;
            return Err(anyhow!(msg));
        }
    };
    let snapshot = if started_now {
        Vec::new()
    } else {
        if req.cols > 0 && req.rows > 0 && ms.dims() != (req.cols, req.rows) {
            ms.resize(req.cols, req.rows);
        }
        if req.since_offset.is_none() {
            crate::session_mgr::strip_terminal_queries(&raw_snapshot)
        } else {
            raw_snapshot
        }
    };
    let snap_start = snap_end.saturating_sub(raw_len);

    let attached = DirectPtyAttached {
        session_id: ms.session_id.clone(),
        next_offset: snap_end,
        alive: ms.is_alive(),
    };
    write_frame(&mut writer, TAG_ATTACHED, &serde_json::to_vec(&attached)?).await?;

    if !snapshot.is_empty() {
        let mut out_payload = Vec::with_capacity(8 + snapshot.len());
        out_payload.extend_from_slice(&snap_start.to_be_bytes());
        out_payload.extend_from_slice(&snapshot);
        write_frame(&mut writer, TAG_OUTPUT, &out_payload).await?;
    }

    let mut sent_until = snap_end;
    loop {
        tokio::select! {
            inbound = read_frame(&mut reader) => {
                match inbound {
                    Ok(Some((TAG_INPUT, data))) => ms.write_input(&data),
                    Ok(Some((TAG_RESIZE, data))) if data.len() == 4 => {
                        let cols = u16::from_be_bytes([data[0], data[1]]);
                        let rows = u16::from_be_bytes([data[2], data[3]]);
                        ms.resize(cols, rows);
                    }
                    Ok(Some((TAG_DETACH, _))) | Ok(None) | Err(_) => break,
                    Ok(Some(_)) => {}
                }
            }
            chunk = rx.recv() => {
                match chunk {
                    Ok(c) => {
                        let c_end = c.offset.saturating_add(c.bytes.len() as u64);
                        if c_end <= sent_until {
                            continue;
                        }
                        let skip = sent_until.saturating_sub(c.offset) as usize;
                        let slice = &c.bytes[skip.min(c.bytes.len())..];
                        let emit_offset = c.offset.saturating_add(skip as u64);
                        sent_until = c_end;
                        if !slice.is_empty() {
                            let mut out_payload = Vec::with_capacity(8 + slice.len());
                            out_payload.extend_from_slice(&emit_offset.to_be_bytes());
                            out_payload.extend_from_slice(slice);
                            if write_frame(&mut writer, TAG_OUTPUT, &out_payload).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        let code = ms.meta().exit_code.unwrap_or(0);
                        let _ = write_frame(&mut writer, TAG_EXITED, &code.to_be_bytes()).await;
                        break;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Client handle for `StreamKind::DirectPty`, preserving monotonic byte offsets across reconnects.
pub struct DirectPtyClient {
    pub attached: DirectPtyAttached,
    reader: tokio::io::ReadHalf<Box<dyn AsyncReadWrite + Unpin + Send>>,
    writer: Mutex<tokio::io::WriteHalf<Box<dyn AsyncReadWrite + Unpin + Send>>>,
    last_offset: AtomicU64,
}

pub trait AsyncReadWrite: AsyncRead + AsyncWrite {}
impl<T: AsyncRead + AsyncWrite> AsyncReadWrite for T {}

impl DirectPtyClient {
    pub async fn connect<S>(stream: S, req: DirectPtyAttachReq) -> Result<Self>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let boxed: Box<dyn AsyncReadWrite + Unpin + Send> = Box::new(stream);
        let (mut reader, mut writer) = tokio::io::split(boxed);
        write_frame(&mut writer, TAG_ATTACH, &serde_json::to_vec(&req)?).await?;

        let Some((tag, payload)) = read_frame(&mut reader).await? else {
            bail!("DirectPty stream closed before Attach acknowledgement");
        };
        if tag == TAG_ERROR {
            bail!("{}", String::from_utf8_lossy(&payload));
        }
        ensure!(tag == TAG_ATTACHED, "unexpected DirectPty handshake tag {tag:#x}");
        let attached: DirectPtyAttached = serde_json::from_slice(&payload)?;
        let initial_off = req.since_offset.unwrap_or(0);

        Ok(Self {
            attached,
            reader,
            writer: Mutex::new(writer),
            last_offset: AtomicU64::new(initial_off),
        })
    }

    pub fn last_offset(&self) -> u64 {
        self.last_offset.load(Ordering::Acquire)
    }

    pub async fn next_event(&mut self) -> Result<Option<DirectPtyEvent>> {
        let Some((tag, payload)) = read_frame(&mut self.reader).await? else {
            return Ok(None);
        };
        match tag {
            TAG_OUTPUT => {
                ensure!(payload.len() >= 8, "truncated DirectPty output frame");
                let offset = u64::from_be_bytes(payload[..8].try_into().unwrap());
                let bytes = payload[8..].to_vec();
                let end = offset.saturating_add(bytes.len() as u64);
                self.last_offset.fetch_max(end, Ordering::AcqRel);
                Ok(Some(DirectPtyEvent::Output { offset, bytes }))
            }
            TAG_EXITED => {
                let code = if payload.len() >= 4 {
                    i32::from_be_bytes(payload[..4].try_into().unwrap())
                } else {
                    0
                };
                Ok(Some(DirectPtyEvent::Exited { code }))
            }
            TAG_ERROR => Ok(Some(DirectPtyEvent::Error(
                String::from_utf8_lossy(&payload).to_string(),
            ))),
            _ => Ok(None),
        }
    }

    pub async fn write_input(&self, data: &[u8]) -> Result<()> {
        let mut wr = self.writer.lock().await;
        write_frame(&mut *wr, TAG_INPUT, data).await
    }

    pub async fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        let mut buf = [0u8; 4];
        buf[0..2].copy_from_slice(&cols.to_be_bytes());
        buf[2..4].copy_from_slice(&rows.to_be_bytes());
        let mut wr = self.writer.lock().await;
        write_frame(&mut *wr, TAG_RESIZE, &buf).await
    }

    pub async fn detach(&self) -> Result<()> {
        let mut wr = self.writer.lock().await;
        write_frame(&mut *wr, TAG_DETACH, &[]).await
    }
}
