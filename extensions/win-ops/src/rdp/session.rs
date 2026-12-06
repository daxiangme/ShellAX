//! Async IronRDP session task: TCP -> X.224 -> Rustls TLS -> CredSSP/NLA -> ActiveStage
//! with BGRA framebuffer decoding, zlib dirty-rect streaming, FastPath input, and DisplayControl resize.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use ironrdp_connector::connection_activation::ConnectionActivationState;
use ironrdp_connector::{
    ClientConnector, ConnectionOutcome, ConnectorError, ConnectorErrorExt as _, ConnectorResult,
    Credentials, DesktopSize, Sequence as _, ServerName, State as _,
};
use ironrdp_core::WriteBuf;
use ironrdp_displaycontrol::client::DisplayControlClient;
use ironrdp_displaycontrol::pdu::MonitorLayoutEntry;
use ironrdp_dvc::DrdynvcClient;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_input::{Database as InputDatabase, MouseButton, MousePosition, Operation, Scancode, WheelRotations};
use ironrdp_pdu::gcc::{ConnectionType, KeyboardType};
use ironrdp_pdu::geometry::InclusiveRectangle;
use ironrdp_pdu::rdp::capability_sets::{MajorPlatformType, RailSupportLevel};
use ironrdp_pdu::rdp::client_info::{CompressionType, PerformanceFlags, TimezoneInfo};
use ironrdp_session::image::DecodedImage;
use ironrdp_session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};
use ironrdp_tls::CertificateValidation;
use ironrdp_tokio::{FramedWrite as _, NetworkClient, TokioFramed};
use serde_json::json;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, warn};

use crate::protocol::{
    encode_zlib_bgra, PushEvent, RdpClosedData, RdpConnectParams, RdpErrorData, RdpFrameData,
    RdpInputParams, FRAME_ENCODING_ZLIB_BGRA,
};
use crate::rpc::OutboundSink;

const RDP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Commands sent from JSON-RPC handlers to a running RDP session task.
pub enum SessionCommand {
    Input(Vec<Operation>),
    Resize {
        width: u16,
        height: u16,
        reply: oneshot::Sender<Result<(u16, u16, bool)>>,
    },
    Disconnect,
}

/// Minimal `NetworkClient` for IronRDP CredSSP (NTLM requires no external KDC HTTP calls).
struct NoopNetworkClient;

impl NetworkClient for NoopNetworkClient {
    async fn send(
        &mut self,
        _network_request: &ironrdp_connector::sspi::generator::NetworkRequest,
    ) -> ConnectorResult<Vec<u8>> {
        Err(ConnectorError::general(
            "external KDC proxy network requests are not configured",
        ))
    }
}

/// Normalize requested RDP desktop dimensions per MS-RDPEDISP (`200..=8192`, even width).
pub fn normalize_desktop_size(width: u16, height: u16) -> (u16, u16) {
    let (w, h) = MonitorLayoutEntry::adjust_display_size(u32::from(width), u32::from(height));
    (w.min(u32::from(u16::MAX)) as u16, h.min(u32::from(u16::MAX)) as u16)
}

/// Translate JSON-RPC `rdp.input` parameters into IronRDP input `Operation`s.
pub fn translate_input_operations(params: &RdpInputParams) -> Result<Vec<Operation>> {
    match params.kind.as_str() {
        "key" => {
            let sc_raw = params
                .scancode
                .ok_or_else(|| anyhow!("rdp.input kind='key' requires 'scancode'"))?;
            let sc = match params.extended {
                Some(ext) => Scancode::from_u8(ext, (sc_raw & 0xFF) as u8),
                None => Scancode::from_u16(sc_raw),
            };
            let pressed = params.pressed.unwrap_or(true);
            Ok(vec![if pressed {
                Operation::KeyPressed(sc)
            } else {
                Operation::KeyReleased(sc)
            }])
        }
        "unicode" | "text" => {
            let mut ops = Vec::new();
            if let Some(text) = &params.text {
                for ch in text.chars() {
                    ops.push(Operation::UnicodeKeyPressed(ch));
                    ops.push(Operation::UnicodeKeyReleased(ch));
                }
                if ops.is_empty() {
                    bail!("rdp.input kind='unicode' text must not be empty");
                }
                return Ok(ops);
            }
            let ch = params
                .ch
                .or_else(|| params.codepoint.and_then(char::from_u32))
                .ok_or_else(|| {
                    anyhow!("rdp.input kind='unicode' requires 'text', 'ch', or valid 'codepoint'")
                })?;
            match params.pressed {
                Some(true) => ops.push(Operation::UnicodeKeyPressed(ch)),
                Some(false) => ops.push(Operation::UnicodeKeyReleased(ch)),
                None => {
                    ops.push(Operation::UnicodeKeyPressed(ch));
                    ops.push(Operation::UnicodeKeyReleased(ch));
                }
            }
            Ok(ops)
        }
        "mouse_move" => {
            let x = params
                .x
                .ok_or_else(|| anyhow!("rdp.input kind='mouse_move' requires 'x'"))?;
            let y = params
                .y
                .ok_or_else(|| anyhow!("rdp.input kind='mouse_move' requires 'y'"))?;
            Ok(vec![Operation::MouseMove(MousePosition { x, y })])
        }
        "mouse_button" => {
            let mut ops = Vec::new();
            if let (Some(x), Some(y)) = (params.x, params.y) {
                ops.push(Operation::MouseMove(MousePosition { x, y }));
            }
            let btn = parse_mouse_button(params.button.as_ref())?;
            let pressed = params.pressed.unwrap_or(true);
            ops.push(if pressed {
                Operation::MouseButtonPressed(btn)
            } else {
                Operation::MouseButtonReleased(btn)
            });
            Ok(ops)
        }
        "wheel" => {
            let mut ops = Vec::new();
            if let (Some(x), Some(y)) = (params.x, params.y) {
                ops.push(Operation::MouseMove(MousePosition { x, y }));
            }
            let delta = params
                .delta
                .ok_or_else(|| anyhow!("rdp.input kind='wheel' requires 'delta'"))?;
            let is_vertical = !params.horizontal.unwrap_or(false);
            ops.push(Operation::WheelRotations(WheelRotations {
                is_vertical,
                rotation_units: delta,
            }));
            Ok(ops)
        }
        "ctrl_alt_del" => {
            // Left Ctrl (0x1D), Left Alt (0x38), Extended Delete (0xE053).
            let ctrl = Scancode::from_u8(false, 0x1D);
            let alt = Scancode::from_u8(false, 0x38);
            let del = Scancode::from_u8(true, 0x53);
            Ok(vec![
                Operation::KeyPressed(ctrl),
                Operation::KeyPressed(alt),
                Operation::KeyPressed(del),
                Operation::KeyReleased(del),
                Operation::KeyReleased(alt),
                Operation::KeyReleased(ctrl),
            ])
        }
        other => bail!("unsupported rdp.input kind: '{other}'"),
    }
}

fn parse_mouse_button(val: Option<&serde_json::Value>) -> Result<MouseButton> {
    let v = val.ok_or_else(|| anyhow!("rdp.input kind='mouse_button' requires 'button'"))?;
    if let Some(s) = v.as_str() {
        return match s.to_ascii_lowercase().as_str() {
            "left" | "primary" => Ok(MouseButton::Left),
            "middle" | "wheel" => Ok(MouseButton::Middle),
            "right" | "secondary" => Ok(MouseButton::Right),
            "x1" | "back" => Ok(MouseButton::X1),
            "x2" | "forward" => Ok(MouseButton::X2),
            other => bail!("unknown mouse button '{other}'"),
        };
    }
    if let Some(n) = v.as_u64() {
        return MouseButton::from_web_button(n as u8)
            .ok_or_else(|| anyhow!("unknown numeric mouse button '{n}'"));
    }
    bail!("mouse button must be a string or integer (0..4)")
}

/// Extract tightly packed BGRA pixel bytes (`w * h * 4`) for `rect` from `image`.
pub fn extract_bgra_rect(
    image: &DecodedImage,
    rect: &InclusiveRectangle,
) -> Option<(u16, u16, u16, u16, Vec<u8>)> {
    let fb_w = image.width();
    let fb_h = image.height();
    if fb_w == 0 || fb_h == 0 || rect.left >= fb_w || rect.top >= fb_h {
        return None;
    }
    let right = rect.right.min(fb_w - 1);
    let bottom = rect.bottom.min(fb_h - 1);
    if right < rect.left || bottom < rect.top {
        return None;
    }
    let w = right - rect.left + 1;
    let h = bottom - rect.top + 1;
    let bpp = 4usize;
    let stride = usize::from(fb_w) * bpp;
    let row_bytes = usize::from(w) * bpp;
    let src = image.data();
    let mut packed = Vec::with_capacity(row_bytes * usize::from(h));
    for row in usize::from(rect.top)..=usize::from(bottom) {
        let start = row * stride + usize::from(rect.left) * bpp;
        let end = start + row_bytes;
        if end <= src.len() {
            packed.extend_from_slice(&src[start..end]);
        }
    }
    Some((rect.left, rect.top, w, h, packed))
}

/// Encode a framebuffer dirty rectangle into an `RdpFrameData` event payload (`zlib_bgra`).
pub fn build_frame_event_data(
    image: &DecodedImage,
    rect: &InclusiveRectangle,
) -> Result<Option<RdpFrameData>> {
    let Some((x, y, w, h, packed)) = extract_bgra_rect(image, rect) else {
        return Ok(None);
    };
    let data_b64 = encode_zlib_bgra(&packed)?;
    Ok(Some(RdpFrameData {
        x,
        y,
        w,
        h,
        fb_w: image.width(),
        fb_h: image.height(),
        encoding: FRAME_ENCODING_ZLIB_BGRA.to_string(),
        data_b64,
    }))
}

/// Async variant of [`build_frame_event_data`] that offloads CPU-intensive zlib compression +
/// Base64 encoding to Tokio's blocking thread pool so the async RDP/RPC worker never stalls.
pub async fn build_frame_event_data_async(
    image: &DecodedImage,
    rect: &InclusiveRectangle,
) -> Result<Option<RdpFrameData>> {
    let Some((x, y, w, h, packed)) = extract_bgra_rect(image, rect) else {
        return Ok(None);
    };
    let fb_w = image.width();
    let fb_h = image.height();
    let data_b64 = tokio::task::spawn_blocking(move || encode_zlib_bgra(&packed))
        .await
        .map_err(|e| anyhow!("RDP frame encode task failed: {e}"))??;
    Ok(Some(RdpFrameData {
        x,
        y,
        w,
        h,
        fb_w,
        fb_h,
        encoding: FRAME_ENCODING_ZLIB_BGRA.to_string(),
        data_b64,
    }))
}

fn build_connector_config(params: &RdpConnectParams, width: u16, height: u16) -> ironrdp_connector::Config {
    let domain = params
        .domain
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    ironrdp_connector::Config {
        desktop_size: DesktopSize { width, height },
        monitor_layout: None,
        desktop_scale_factor: 0,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        enable_tls: true,
        enable_credssp: true,
        enable_standard_rdp_security: false,
        credentials: Credentials::UsernamePassword {
            username: params.username.clone(),
            password: params.password.clone(),
        },
        domain,
        client_build: 0,
        client_name: "ShellAX".to_string(),
        keyboard_type: KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_functional_keys_count: 12,
        keyboard_layout: 0,
        connection_type: ConnectionType::Lan,
        ime_file_name: String::new(),
        bitmap: None,
        dig_product_id: String::new(),
        client_dir: "C:\\Windows\\System32\\mstscax.dll".to_string(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: RailSupportLevel::empty(),
        #[cfg(windows)]
        platform: MajorPlatformType::WINDOWS,
        #[cfg(target_os = "macos")]
        platform: MajorPlatformType::MACINTOSH,
        #[cfg(not(any(windows, target_os = "macos")))]
        platform: MajorPlatformType::UNIX,
        hardware_id: None,
        request_data: None,
        autologon: true,
        enable_audio_playback: false,
        enable_audio_capture: false,
        performance_flags: PerformanceFlags::default(),
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        compression_type: Some(CompressionType::Rdp61),
        enable_server_pointer: true,
        pointer_software_rendering: true,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: false,
    }
}

/// Run a complete RDP session lifecycle; emits `rdp.frame`, `rdp.error`, and `rdp.closed`.
pub async fn run_session(
    session_id: String,
    params: RdpConnectParams,
    width: u16,
    height: u16,
    mut cmd_rx: mpsc::UnboundedReceiver<SessionCommand>,
    sink: OutboundSink,
    on_exit: Arc<dyn Fn(&str) + Send + Sync>,
) {
    let reason = match run_session_inner(&session_id, &params, width, height, &mut cmd_rx, &sink).await {
        Ok(close_reason) => close_reason,
        Err(err) => {
            let msg = format!("{err:#}");
            warn!(session_id = %session_id, error = %msg, "RDP session error");
            emit_error(&sink, &session_id, &msg);
            msg
        }
    };

    (on_exit)(&session_id);
    emit_closed(&sink, &session_id, &reason);
}

async fn run_session_inner(
    session_id: &str,
    params: &RdpConnectParams,
    width: u16,
    height: u16,
    cmd_rx: &mut mpsc::UnboundedReceiver<SessionCommand>,
    sink: &OutboundSink,
) -> Result<String> {
    let mut pending_resize: Option<(u16, u16)> = None;

    // Allow `rdp.disconnect` to cancel a slow/hung TCP/TLS/CredSSP connect immediately.
    let (conn_result, mut upgraded_framed) = {
        let connect_fut = establish_rdp_connection(session_id, params, width, height);
        tokio::pin!(connect_fut);
        loop {
            tokio::select! {
                res = &mut connect_fut => break res?,
                cmd_opt = cmd_rx.recv() => {
                    match cmd_opt {
                        None | Some(SessionCommand::Disconnect) => {
                            return Ok("disconnected by client".to_string());
                        }
                        Some(SessionCommand::Resize { width: rw, height: rh, reply }) => {
                            let (adj_w, adj_h) = normalize_desktop_size(rw, rh);
                            pending_resize = Some((adj_w, adj_h));
                            let _ = reply.send(Ok((adj_w, adj_h, false)));
                        }
                        Some(SessionCommand::Input(_)) => {
                            // Ignore input events sent before the RDP session is active.
                        }
                    }
                }
            }
        }
    };

    let io_channel_id = conn_result.io_channel_id;
    let user_channel_id = conn_result.user_channel_id;
    let activation_factory = conn_result.activation_factory;

    let mut image = DecodedImage::new(
        PixelFormat::BgrA32,
        conn_result.desktop_size.width,
        conn_result.desktop_size.height,
    );

    let mut active_stage = ActiveStageBuilder {
        static_channels: conn_result.static_channels,
        user_channel_id,
        io_channel_id,
        message_channel_id: conn_result.message_channel_id,
        share_id: conn_result.share_id,
        compression_type: conn_result.compression_type,
        enable_server_pointer: conn_result.enable_server_pointer,
        pointer_software_rendering: conn_result.pointer_software_rendering,
    }
    .build();

    let mut input_db = InputDatabase::new();

    debug!(
        session_id = %session_id,
        w = image.width(),
        h = image.height(),
        "RDP session active"
    );

    loop {
        // Flush any queued resize as soon as DisplayControl receives server capabilities.
        if let Some((pw, ph)) = pending_resize {
            if active_stage.display_control_ready() == Some(true) {
                pending_resize = None;
                if let Some(Ok(frame)) =
                    active_stage.encode_resize(u32::from(pw), u32::from(ph), None, None)
                {
                    if !frame.is_empty() {
                        upgraded_framed
                            .write_all(&frame)
                            .await
                            .context("write deferred RDP resize PDU")?;
                    }
                }
            }
        }

        tokio::select! {
            pdu_res = upgraded_framed.read_pdu() => {
                let (action, payload) = match pdu_res {
                    Ok(v) => v,
                    Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                        return Ok("remote server closed connection".to_string());
                    }
                    Err(e) => {
                        return Err(anyhow!("RDP read PDU failed: {e}"));
                    }
                };
                let received_at = upgraded_framed.last_read_at();
                let outputs = active_stage
                    .process(&mut image, action, &payload, received_at)
                    .map_err(|e| anyhow!("RDP active stage processing error: {e}"))?;

                for out in outputs {
                    match out {
                        ActiveStageOutput::ResponseFrame(frame) => {
                            if !frame.is_empty() {
                                upgraded_framed
                                    .write_all(&frame)
                                    .await
                                    .context("write RDP response frame")?;
                            }
                        }
                        ActiveStageOutput::GraphicsUpdate(rect) => {
                            if let Some(frame_data) = build_frame_event_data_async(&image, &rect).await? {
                                emit_frame(sink, session_id, &frame_data);
                            }
                        }
                        ActiveStageOutput::DeactivateAll => {
                            debug!(session_id = %session_id, "handling RDP DeactivateAll reactivation");
                            let mut activation = activation_factory.create();
                            let mut buf = WriteBuf::new();
                            while !activation.state().is_terminal() {
                                ironrdp_tokio::single_sequence_step(
                                    &mut upgraded_framed,
                                    &mut activation,
                                    &mut buf,
                                )
                                .await
                                .map_err(|e| anyhow!("RDP reactivation failed: {e}"))?;
                            }
                            match activation.connection_activation_state() {
                                ConnectionActivationState::Finalized {
                                    desktop_size,
                                    share_id,
                                    static_channel_chunk_size,
                                    enable_server_pointer,
                                    pointer_software_rendering,
                                    ..
                                } => {
                                    active_stage.reactivate(
                                        io_channel_id,
                                        user_channel_id,
                                        share_id,
                                        enable_server_pointer,
                                        pointer_software_rendering,
                                        static_channel_chunk_size,
                                    );
                                    if desktop_size.width != image.width()
                                        || desktop_size.height != image.height()
                                    {
                                        image = DecodedImage::new(
                                            PixelFormat::BgrA32,
                                            desktop_size.width,
                                            desktop_size.height,
                                        );
                                    }
                                }
                                ConnectionActivationState::Redirected { redirection } => {
                                    bail!("RDP server redirected during reactivation (session {})", redirection.session_id);
                                }
                                other => {
                                    bail!("unexpected RDP reactivation terminal state: {}", other.name());
                                }
                            }
                        }
                        ActiveStageOutput::Terminate(reason) => {
                            return Ok(reason.description());
                        }
                        _ => {}
                    }
                }
            }

            cmd_opt = cmd_rx.recv() => {
                let Some(cmd) = cmd_opt else {
                    let frames = collect_graceful_shutdown_frames(&active_stage);
                    write_shutdown_frames(frames, &mut upgraded_framed).await;
                    return Ok("client closed session".to_string());
                };
                match cmd {
                    SessionCommand::Input(ops) => {
                        let events = input_db.apply(ops);
                        if !events.is_empty() {
                            let outputs = active_stage
                                .process_fastpath_input(&mut image, &events)
                                .map_err(|e| anyhow!("RDP encode fastpath input failed: {e}"))?;
                            for out in outputs {
                                match out {
                                    ActiveStageOutput::ResponseFrame(frame) if !frame.is_empty() => {
                                        upgraded_framed
                                            .write_all(&frame)
                                            .await
                                            .context("write RDP input frame")?;
                                    }
                                    ActiveStageOutput::GraphicsUpdate(rect) => {
                                        if let Some(frame_data) = build_frame_event_data_async(&image, &rect).await? {
                                            emit_frame(sink, session_id, &frame_data);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    SessionCommand::Resize { width, height, reply } => {
                        let (adj_w, adj_h) = normalize_desktop_size(width, height);
                        let res = match active_stage.encode_resize(
                            u32::from(adj_w),
                            u32::from(adj_h),
                            None,
                            None,
                        ) {
                            Some(Ok(frame)) if !frame.is_empty() => {
                                upgraded_framed
                                    .write_all(&frame)
                                    .await
                                    .map(|()| (adj_w, adj_h, true))
                                    .context("write RDP DisplayControl resize frame")
                            }
                            Some(Ok(_)) => Ok((adj_w, adj_h, false)),
                            Some(Err(e)) => Err(anyhow!("RDP encode_resize failed: {e}")),
                            None => {
                                pending_resize = Some((adj_w, adj_h));
                                Ok((adj_w, adj_h, false))
                            }
                        };
                        let _ = reply.send(res);
                    }
                    SessionCommand::Disconnect => {
                        // Release any held keys cleanly before graceful disconnect.
                        let release_events = input_db.release_all();
                        if !release_events.is_empty() {
                            if let Ok(outputs) = active_stage.process_fastpath_input(&mut image, &release_events) {
                                for out in outputs {
                                    if let ActiveStageOutput::ResponseFrame(frame) = out {
                                        if !frame.is_empty() {
                                            let _ = upgraded_framed.write_all(&frame).await;
                                        }
                                    }
                                }
                            }
                        }
                        let frames = collect_graceful_shutdown_frames(&active_stage);
                        write_shutdown_frames(frames, &mut upgraded_framed).await;
                        return Ok("disconnected by client".to_string());
                    }
                }
            }
        }
    }
}

async fn establish_rdp_connection(
    session_id: &str,
    params: &RdpConnectParams,
    width: u16,
    height: u16,
) -> Result<(
    ironrdp_connector::ConnectionResult,
    TokioFramed<ironrdp_tls::TlsStream<TcpStream>>,
)> {
    let addr = format!("{}:{}", params.host, params.port);
    debug!(session_id = %session_id, addr = %addr, "connecting RDP TCP");

    let tcp = tokio::time::timeout(RDP_CONNECT_TIMEOUT, TcpStream::connect(&addr))
        .await
        .map_err(|_| anyhow!("RDP TCP connect to {addr} timed out"))?
        .with_context(|| format!("RDP TCP connect to {addr} failed"))?;
    let _ = tcp.set_nodelay(true);
    let client_addr = tcp.local_addr().context("read RDP local socket address")?;

    let config = build_connector_config(params, width, height);
    let mut framed = TokioFramed::new(tcp);

    let display_control = DisplayControlClient::new(|caps| {
        debug!(?caps, "RDP DisplayControl capabilities received");
        Ok(Vec::new())
    });
    let drdynvc = DrdynvcClient::new().with_dynamic_channel(display_control);
    let mut connector = ClientConnector::new(config, client_addr).with_static_channel(drdynvc);

    let should_upgrade = tokio::time::timeout(
        RDP_CONNECT_TIMEOUT,
        ironrdp_tokio::connect_begin(&mut framed, &mut connector),
    )
    .await
    .map_err(|_| anyhow!("RDP connection initiation timed out"))?
    .map_err(|e| anyhow!("RDP connect_begin failed: {e}"))?;

    let initial_stream = framed.into_inner_no_leftover();
    let cert_validation = if params.insecure_tls {
        CertificateValidation::DangerouslyAcceptInvalidCertificate
    } else {
        CertificateValidation::Strict
    };

    let (tls_stream, server_cert) = tokio::time::timeout(
        RDP_CONNECT_TIMEOUT,
        ironrdp_tls::upgrade_with_certificate_validation(
            initial_stream,
            &params.host,
            cert_validation,
        ),
    )
    .await
    .map_err(|_| anyhow!("RDP TLS upgrade timed out"))?
    .map_err(|e| anyhow!("RDP TLS upgrade failed: {e}"))?;

    let server_public_key = ironrdp_tls::extract_tls_server_public_key(&server_cert)
        .ok_or_else(|| anyhow!("failed to extract RDP server TLS public key"))?
        .to_vec();

    let upgraded = ironrdp_tokio::mark_as_upgraded(should_upgrade, &mut connector);
    let mut upgraded_framed = TokioFramed::new(tls_stream);
    let mut network_client = NoopNetworkClient;

    let outcome = tokio::time::timeout(
        RDP_CONNECT_TIMEOUT,
        ironrdp_tokio::connect_finalize(
            upgraded,
            connector,
            &mut upgraded_framed,
            &mut network_client,
            ServerName::new(params.host.clone()),
            server_public_key,
            None,
        ),
    )
    .await
    .map_err(|_| anyhow!("RDP CredSSP/NLA handshake timed out"))?
    .map_err(|e| anyhow!("RDP connect_finalize failed: {e}"))?;

    let conn_result = match outcome {
        ConnectionOutcome::Connected(res) => res,
        ConnectionOutcome::Redirected(redir) => {
            bail!(
                "RDP server redirected connection to session {}",
                redir.session_id
            );
        }
    };

    Ok((conn_result, upgraded_framed))
}

fn collect_graceful_shutdown_frames(active_stage: &ActiveStage) -> Vec<Vec<u8>> {
    match active_stage.graceful_shutdown() {
        Ok(outputs) => outputs
            .into_iter()
            .filter_map(|out| match out {
                ActiveStageOutput::ResponseFrame(frame) if !frame.is_empty() => Some(frame),
                _ => None,
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

async fn write_shutdown_frames<S>(frames: Vec<Vec<u8>>, framed: &mut TokioFramed<S>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + Sync,
{
    for frame in frames {
        let _ = tokio::time::timeout(Duration::from_secs(2), framed.write_all(&frame)).await;
    }
}

fn emit_frame(sink: &OutboundSink, session_id: &str, data: &RdpFrameData) {
    let val = serde_json::to_value(data).unwrap_or_else(|_| json!({}));
    let _ = sink.send_frame_event(&PushEvent::new("rdp.frame", session_id, val));
}

fn emit_error(sink: &OutboundSink, session_id: &str, message: &str) {
    let val = serde_json::to_value(RdpErrorData {
        message: message.to_string(),
    })
    .unwrap_or_else(|_| json!({ "message": message }));
    sink.send_event(&PushEvent::new("rdp.error", session_id, val));
}

fn emit_closed(sink: &OutboundSink, session_id: &str, reason: &str) {
    let val = serde_json::to_value(RdpClosedData {
        reason: reason.to_string(),
    })
    .unwrap_or_else(|_| json!({ "reason": reason }));
    sink.send_event(&PushEvent::new("rdp.closed", session_id, val));
}
