//! Embedded Remote Desktop (RDP) tab backed by the `win-ops` native sidecar (`shellax-ext-winops`).
//!
//! When `shellax-ext-winops` is installed, connects asynchronously (establishing an ephemeral SSH
//! jump-host tunnel first when `host.jump` is configured), decodes dirty-rect `zlib_bgra` frames on
//! the background executor into a persistent BGRA framebuffer, swaps `Arc<gpui::RenderImage>` into
//! the canvas (dropping superseded GPU textures via `window.drop_image`), and forwards mouse,
//! keyboard, and clipboard events. When `win-ops` is not yet installed, presents an onboarding card
//! offering one-click navigation to Settings › Extensions or fallback to the OS external RDP client.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gpui::{
    canvas, div, fill, point, prelude::*, px, size, Bounds, ClipboardItem, Context, EventEmitter,
    FocusHandle, FontWeight, KeyDownEvent, KeyUpEvent, Modifiers, ModifiersChangedEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, NavigationDirection, Pixels,
    RenderImage, ScrollDelta, ScrollWheelEvent, SharedString, Window,
};
use ssh_term_proto::credentials;
use ssh_term_proto::ext::{
    self, decode_rdp_frame_bgra, RdpConnectParams, RdpFrameEvent, RdpInput, RdpMouseButton,
    SidecarEvent, WinOpsClient,
};
use ssh_term_proto::forward::Running;
use ssh_term_proto::hosts::{self, HostEntry};
use ssh_term_proto::i18n::{t, tf};
use ssh_term_proto::rdp_launch::{self, RdpTarget};
use ssh_term_proto::session_store::PaneSave;
use ssh_term_proto::ssh;

use crate::config;
use crate::theme::{c, cur};
use crate::ui::{self, icon, IconName};

pub enum RdpEvent {
    OpenExtensionSettings,
    LaunchExternal(String),
    Toast(crate::ToastKind, String),
}

impl EventEmitter<RdpEvent> for RdpView {}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RdpState {
    Checking,
    MissingSidecar,
    Connecting(String),
    Connected,
    Disconnected(String),
    Error(String),
}

/// Persistent BGRA32 desktop framebuffer updated off the UI thread.
struct Framebuffer {
    w: u16,
    h: u16,
    bgra: Vec<u8>,
}

impl Framebuffer {
    fn new(w: u16, h: u16) -> Self {
        let w = w.max(1);
        let h = h.max(1);
        Self {
            w,
            h,
            bgra: vec![0u8; (w as usize) * (h as usize) * 4],
        }
    }

    /// Blits a decoded BGRA dirty rectangle into the persistent framebuffer without allocating
    /// a `RenderImage` (so inactive background tabs never clone the framebuffer or accumulate GPU images).
    fn blit_frame(&mut self, frame: &RdpFrameEvent, pixels: &[u8]) -> Option<(u16, u16)> {
        let target_w = if frame.fb_w > 0 {
            frame.fb_w
        } else {
            self.w.max(frame.x.saturating_add(frame.w))
        }
        .max(1);
        let target_h = if frame.fb_h > 0 {
            frame.fb_h
        } else {
            self.h.max(frame.y.saturating_add(frame.h))
        }
        .max(1);

        let expected_fb = (target_w as usize)
            .checked_mul(target_h as usize)
            .and_then(|n| n.checked_mul(4))?;
        if self.w != target_w || self.h != target_h || self.bgra.len() != expected_fb {
            self.w = target_w;
            self.h = target_h;
            self.bgra = vec![0u8; expected_fb];
        }

        let rect_w = frame.w as usize;
        let rect_h = frame.h as usize;
        let src_stride = rect_w.saturating_mul(4);
        let dst_stride = (self.w as usize).saturating_mul(4);

        if rect_w > 0 && rect_h > 0 && pixels.len() >= rect_h.saturating_mul(src_stride) {
            let start_x = frame.x as usize;
            let start_y = frame.y as usize;
            let copy_w = rect_w.min((self.w as usize).saturating_sub(start_x));
            let copy_h = rect_h.min((self.h as usize).saturating_sub(start_y));
            let row_bytes = copy_w * 4;
            for row in 0..copy_h {
                let src_off = row * src_stride;
                let dst_off = (start_y + row) * dst_stride + start_x * 4;
                let dst_slice = &mut self.bgra[dst_off..dst_off + row_bytes];
                dst_slice.copy_from_slice(&pixels[src_off..src_off + row_bytes]);
                // Guarantee opaque desktop pixels (some RDP encoders emit 0 in the padding/alpha byte).
                for px in dst_slice.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
        }

        Some((self.w, self.h))
    }

    /// Builds a `gpui::RenderImage` snapshot of the current framebuffer lazily when painting.
    fn build_render_image(&self) -> Option<Arc<RenderImage>> {
        let img = image::RgbaImage::from_raw(self.w as u32, self.h as u32, self.bgra.clone())?;
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(img)])))
    }
}

pub struct RdpView {
    pub host_name: String,
    pub entry: HostEntry,
    rt: tokio::runtime::Handle,
    prompts: ssh::Prompts,
    focus_handle: FocusHandle,
    state: RdpState,
    client: Option<Arc<WinOpsClient>>,
    session_id: Option<String>,
    tunnel: Option<Arc<Running>>,
    tunnel_endpoint: Option<String>,
    fb: Arc<Mutex<Framebuffer>>,
    fb_w: u16,
    fb_h: u16,
    fb_dirty: bool,
    current_image: Option<Arc<RenderImage>>,
    stale_images: Vec<Arc<RenderImage>>,
    fit_mode: bool,
    viewport_bounds: Rc<Cell<Bounds<Pixels>>>,
    image_bounds: Rc<Cell<Bounds<Pixels>>>,
    input_tx: Option<flume::Sender<RdpInput>>,
    last_modifiers: Modifiers,
    last_clipboard: String,
    connect_seq: u64,
    _connect_task: Option<gpui::Task<()>>,
    _event_task: Option<gpui::Task<()>>,
}

impl RdpView {
    pub fn new(
        entry: HostEntry,
        rt: tokio::runtime::Handle,
        prompts: ssh::Prompts,
        cx: &mut Context<Self>,
    ) -> Self {
        let host_name = entry.name.clone();
        let mut me = Self {
            host_name,
            entry,
            rt,
            prompts,
            focus_handle: cx.focus_handle(),
            state: RdpState::Checking,
            client: None,
            session_id: None,
            tunnel: None,
            tunnel_endpoint: None,
            fb: Arc::new(Mutex::new(Framebuffer::new(1280, 720))),
            fb_w: 1280,
            fb_h: 720,
            fb_dirty: false,
            current_image: None,
            stale_images: Vec::new(),
            fit_mode: true,
            viewport_bounds: Rc::new(Cell::new(Bounds::default())),
            image_bounds: Rc::new(Cell::new(Bounds::default())),
            input_tx: None,
            last_modifiers: Modifiers::default(),
            last_clipboard: String::new(),
            connect_seq: 0,
            _connect_task: None,
            _event_task: None,
        };
        me.connect(cx);
        me
    }

    pub fn title(&self) -> String {
        format!("RDP · {}", self.host_name)
    }

    pub fn crumbs(&self) -> String {
        let ep = self
            .tunnel_endpoint
            .clone()
            .unwrap_or_else(|| format!("{}:{}", self.entry.host, self.entry.effective_rdp_port()));
        format!("RDP · {} ({ep})", self.host_name)
    }

    pub fn save(&self) -> PaneSave {
        PaneSave::Rdp {
            host: self.host_name.clone(),
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    /// Explicitly disconnects the RDP session, stops any jump-host tunnel, and evicts all
    /// cached GPU `RenderImage` textures via `window.drop_image` (called when a tab/pane closes).
    pub fn teardown_with_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.connect_seq = self.connect_seq.wrapping_add(1);
        self.teardown_session_async();
        for old in self.stale_images.drain(..) {
            let _ = window.drop_image(old);
        }
        self.state = RdpState::Disconnected(t("rdp.status_disconnected").to_string());
        cx.notify();
    }

    pub fn handle_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_key_down(ev, window, cx);
    }

    fn endpoint_display(&self) -> String {
        if let Some(ep) = &self.tunnel_endpoint {
            format!(
                "{}:{} → {}",
                self.entry.host,
                self.entry.effective_rdp_port(),
                ep
            )
        } else {
            format!("{}:{}", self.entry.host, self.entry.effective_rdp_port())
        }
    }

    fn desired_dimensions(&self) -> (u16, u16) {
        let b = self.viewport_bounds.get();
        let vw = f32::from(b.size.width);
        let vh = f32::from(b.size.height);
        if vw >= 640.0 && vh >= 480.0 {
            let w = ((vw.round() as u16).clamp(800, 3840)) & !1;
            let h = ((vh.round() as u16).clamp(600, 2160)) & !1;
            (w.max(800), h.max(600))
        } else {
            (1280, 720)
        }
    }

    fn teardown_session_async(&mut self) {
        self._connect_task = None;
        self._event_task = None;
        self.input_tx = None;
        let client = self.client.take();
        let sid = self.session_id.take();
        let tunnel = self.tunnel.take();
        self.tunnel_endpoint = None;
        self.fb_dirty = false;
        if let Some(old) = self.current_image.take() {
            if self.stale_images.len() < 4 {
                self.stale_images.push(old);
            }
        }
        if client.is_some() {
            std::thread::spawn(move || {
                if let Some(c) = client {
                    if let Some(s) = sid {
                        let _ = c.rdp_disconnect(&s);
                    }
                    let _ = c.shutdown();
                }
            });
        }
        if let Some(t) = tunnel {
            let rt = self.rt.clone();
            rt.spawn(async move {
                t.stop().await;
            });
        }
    }

    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.connect_seq = self.connect_seq.wrapping_add(1);
        self.teardown_session_async();
        self.state = RdpState::Disconnected(t("rdp.status_disconnected").to_string());
        cx.notify();
    }

    pub fn connect(&mut self, cx: &mut Context<Self>) {
        self.teardown_session_async();
        self.connect_seq = self.connect_seq.wrapping_add(1);
        let seq = self.connect_seq;
        self.state = RdpState::Connecting(t("rdp.status_checking").to_string());
        cx.notify();

        let (req_w, req_h) = self.desired_dimensions();
        let entry = self.entry.clone();
        let cfg = config::get();
        let all_hosts = cfg.all_hosts();
        let kh = cfg.known_hosts_path();
        let ssh_opts = cfg.ssh_opts();
        let rt = self.rt.clone();
        let prompts = self.prompts.clone();

        let connect_bg = cx.background_executor().spawn(async move {
            let Some(bin) = ext::resolve_winops_binary() else {
                return Err(ConnectFailure::MissingSidecar);
            };

            let templates = credentials::load_templates();
            let secrets = ssh::SECRETS.get();
            let resolved = credentials::resolve_host_credentials(&entry, &templates, secrets);
            let ssh_target = hosts::resolve(&entry, &kh, &all_hosts, &ssh_opts);

            let username = resolved
                .username
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    if !ssh_target.user.trim().is_empty() {
                        Some(ssh_target.user.clone())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| {
                    std::env::var("USER")
                        .or_else(|_| std::env::var("USERNAME"))
                        .unwrap_or_default()
                });
            let password = resolved
                .password
                .or_else(|| secrets.and_then(|s| s.get(&ssh_target.password_secret()).map(|x| x.0)))
                .unwrap_or_default();
            let domain = resolved.domain;

            // Optional ephemeral SSH jump-host tunnel.
            let mut rdp_host = entry.host.trim().to_string();
            let mut rdp_port = entry.effective_rdp_port();
            let mut tunnel_handle: Option<Arc<Running>> = None;
            let mut tunnel_ep: Option<String> = None;

            if let Some(jump_target) = ssh_target.jump.as_deref().cloned() {
                let rdp_t = RdpTarget::from_host(&entry);
                let tun_res = rt.block_on(async move {
                    let (conn, _) = ssh::connect_shared(&jump_target, &prompts).await?;
                    rdp_launch::start_tunnel(conn, &rdp_t).await
                });
                match tun_res {
                    Ok((running, tunneled)) => {
                        rdp_host = tunneled.effective_host().to_string();
                        rdp_port = tunneled.effective_port();
                        tunnel_ep = Some(tunneled.effective_endpoint());
                        tunnel_handle = Some(running);
                    }
                    Err(e) => {
                        return Err(ConnectFailure::Message(format!("{e:#}")));
                    }
                }
            }

            let client = match WinOpsClient::spawn_from(&bin) {
                Ok(c) => Arc::new(c),
                Err(e) => {
                    if let Some(t) = tunnel_handle {
                        rt.spawn(async move {
                            t.stop().await;
                        });
                    }
                    return Err(ConnectFailure::Message(e));
                }
            };

            let params = RdpConnectParams {
                session_id: None,
                host: rdp_host,
                port: rdp_port,
                username,
                password,
                domain,
                width: req_w,
                height: req_h,
                insecure_tls: true,
            };

            match client.rdp_connect(&params) {
                Ok(res) => Ok((client, res, tunnel_handle, tunnel_ep)),
                Err(e) => {
                    let _ = client.shutdown();
                    if let Some(t) = tunnel_handle {
                        rt.spawn(async move {
                            t.stop().await;
                        });
                    }
                    Err(ConnectFailure::Message(e))
                }
            }
        });

        let task = cx.spawn(async move |this, cx| {
            let outcome = connect_bg.await;
            let _ = this.update(cx, |view, cx| {
                if view.connect_seq != seq {
                    // Superseded by a newer connect/disconnect; clean up off the UI thread.
                    if let Ok((client, res, tunnel, _)) = outcome {
                        let sid = res.session_id;
                        std::thread::spawn(move || {
                            let _ = client.rdp_disconnect(&sid);
                            let _ = client.shutdown();
                        });
                        if let Some(t) = tunnel {
                            view.rt.spawn(async move {
                                t.stop().await;
                            });
                        }
                    }
                    return;
                }
                match outcome {
                    Err(ConnectFailure::MissingSidecar) => {
                        view.state = RdpState::MissingSidecar;
                        cx.notify();
                    }
                    Err(ConnectFailure::Message(msg)) => {
                        view.state = RdpState::Error(msg.clone());
                        cx.emit(RdpEvent::Toast(
                            crate::ToastKind::Error,
                            tf("rdp.connect_failed", &[("e", &msg)]),
                        ));
                        cx.notify();
                    }
                    Ok((client, res, tunnel, tunnel_ep)) => {
                        let fb_w = res.width.max(1);
                        let fb_h = res.height.max(1);
                        view.fb = Arc::new(Mutex::new(Framebuffer::new(fb_w, fb_h)));
                        view.fb_w = fb_w;
                        view.fb_h = fb_h;
                        view.session_id = Some(res.session_id.clone());
                        view.tunnel = tunnel;
                        view.tunnel_endpoint = tunnel_ep;
                        view.client = Some(client.clone());
                        view.state = RdpState::Connected;

                        // Spawn background input forwarder so UI events never block the render thread.
                        let (in_tx, in_rx) = flume::unbounded::<RdpInput>();
                        view.input_tx = Some(in_tx);
                        let in_client = client.clone();
                        let in_sid = res.session_id.clone();
                        std::thread::Builder::new()
                            .name("shellax-rdp-input".into())
                            .spawn(move || {
                                while let Ok(mut ev) = in_rx.recv() {
                                    // Coalesce bursty mouse moves so pointer stays low-latency.
                                    if matches!(ev, RdpInput::MouseMove { .. }) {
                                        while let Ok(next) = in_rx.try_recv() {
                                            if matches!(next, RdpInput::MouseMove { .. }) {
                                                ev = next;
                                            } else {
                                                let _ = in_client.rdp_input(&in_sid, &ev);
                                                ev = next;
                                                break;
                                            }
                                        }
                                    }
                                    if in_client.rdp_input(&in_sid, &ev).is_err()
                                        && !in_client.is_alive()
                                    {
                                        break;
                                    }
                                }
                            })
                            .ok();

                        view.spawn_event_loop(seq, client, res.session_id, cx);
                        cx.notify();
                    }
                }
            });
        });
        self._connect_task = Some(task);
    }

    fn spawn_event_loop(
        &mut self,
        seq: u64,
        client: Arc<WinOpsClient>,
        session_id: String,
        cx: &mut Context<Self>,
    ) {
        let events_rx = client.events();
        let fb = self.fb.clone();
        let ev_task = cx.spawn(async move |this, cx| {
            while let Ok(ev) = events_rx.recv_async().await {
                match ev {
                    SidecarEvent::RdpFrame {
                        session_id: ev_sid,
                        frame,
                    } => {
                        if !ev_sid.is_empty() && ev_sid != session_id {
                            continue;
                        }
                        let fb_bg = fb.clone();
                        let decoded = cx
                            .background_executor()
                            .spawn(async move {
                                let pixels = decode_rdp_frame_bgra(&frame)?;
                                let mut guard = fb_bg
                                    .lock()
                                    .map_err(|_| "framebuffer mutex poisoned".to_string())?;
                                guard
                                    .blit_frame(&frame, &pixels)
                                    .ok_or_else(|| "failed to update framebuffer".to_string())
                            })
                            .await;
                        if let Ok((w, h)) = decoded {
                            let alive = this
                                .update(cx, |view, cx| {
                                    if view.connect_seq != seq {
                                        return false;
                                    }
                                    view.fb_w = w;
                                    view.fb_h = h;
                                    view.fb_dirty = true;
                                    cx.notify();
                                    true
                                })
                                .unwrap_or(false);
                            if !alive {
                                break;
                            }
                        }
                    }
                    SidecarEvent::RdpClipboard {
                        session_id: ev_sid,
                        text,
                    } => {
                        if (!ev_sid.is_empty() && ev_sid != session_id) || text.is_empty() {
                            continue;
                        }
                        let _ = this.update(cx, |view, cx| {
                            if view.connect_seq == seq && view.last_clipboard != text {
                                view.last_clipboard = text.clone();
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                            }
                        });
                    }
                    SidecarEvent::RdpError {
                        session_id: ev_sid,
                        message,
                    } => {
                        if !ev_sid.is_empty() && ev_sid != session_id {
                            continue;
                        }
                        let _ = this.update(cx, |view, cx| {
                            if view.connect_seq != seq {
                                return;
                            }
                            let msg = if message.trim().is_empty() {
                                t("rdp.status_error").to_string()
                            } else {
                                message
                            };
                            view.teardown_session_async();
                            view.state = RdpState::Error(msg.clone());
                            cx.emit(RdpEvent::Toast(
                                crate::ToastKind::Error,
                                tf("rdp.connect_failed", &[("e", &msg)]),
                            ));
                            cx.notify();
                        });
                        break;
                    }
                    SidecarEvent::RdpClosed {
                        session_id: ev_sid,
                        reason,
                    } => {
                        if !ev_sid.is_empty() && ev_sid != session_id {
                            continue;
                        }
                        let _ = this.update(cx, |view, cx| {
                            if view.connect_seq != seq {
                                return;
                            }
                            let msg = if reason.trim().is_empty() {
                                t("rdp.status_disconnected").to_string()
                            } else {
                                reason
                            };
                            view.teardown_session_async();
                            view.state = RdpState::Disconnected(msg);
                            cx.notify();
                        });
                        break;
                    }
                    SidecarEvent::Unknown { .. } => {}
                }
            }
            // Sidecar stdout closed unexpectedly while still marked connected.
            let _ = this.update(cx, |view, cx| {
                if view.connect_seq == seq && view.state == RdpState::Connected {
                    view.teardown_session_async();
                    view.state = RdpState::Disconnected(t("rdp.status_disconnected").to_string());
                    cx.notify();
                }
            });
        });
        self._event_task = Some(ev_task);
    }

    fn send_input(&self, input: RdpInput) {
        if let Some(tx) = &self.input_tx {
            let _ = tx.send(input);
        }
    }

    fn map_point(&self, pos: gpui::Point<Pixels>) -> Option<(u16, u16)> {
        let b = self.image_bounds.get();
        let w = f32::from(b.size.width);
        let h = f32::from(b.size.height);
        if w <= 1.0 || h <= 1.0 || self.fb_w == 0 || self.fb_h == 0 {
            return None;
        }
        let rel_x = (f32::from(pos.x - b.origin.x) / w).clamp(0.0, 1.0);
        let rel_y = (f32::from(pos.y - b.origin.y) / h).clamp(0.0, 1.0);
        let x = (rel_x * (self.fb_w.saturating_sub(1) as f32)).round() as u16;
        let y = (rel_y * (self.fb_h.saturating_sub(1) as f32)).round() as u16;
        Some((x, y))
    }

    fn map_mouse_button(btn: MouseButton) -> Option<RdpMouseButton> {
        match btn {
            MouseButton::Left => Some(RdpMouseButton::Left),
            MouseButton::Right => Some(RdpMouseButton::Right),
            MouseButton::Middle => Some(RdpMouseButton::Middle),
            MouseButton::Navigate(NavigationDirection::Back) => Some(RdpMouseButton::X1),
            MouseButton::Navigate(NavigationDirection::Forward) => Some(RdpMouseButton::X2),
        }
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _w: &mut Window, _cx: &mut Context<Self>) {
        if self.state != RdpState::Connected {
            return;
        }
        if let Some((x, y)) = self.map_point(ev.position) {
            self.send_input(RdpInput::MouseMove { x, y });
        }
    }

    fn on_mouse_down(
        &mut self,
        btn: MouseButton,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        if self.state != RdpState::Connected {
            return;
        }
        if let (Some(b), Some((x, y))) = (Self::map_mouse_button(btn), self.map_point(ev.position))
        {
            self.send_input(RdpInput::MouseButton {
                x,
                y,
                button: b,
                pressed: true,
            });
        }
    }

    fn on_mouse_up(
        &mut self,
        btn: MouseButton,
        ev: &MouseUpEvent,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if self.state != RdpState::Connected {
            return;
        }
        if let (Some(b), Some((x, y))) = (Self::map_mouse_button(btn), self.map_point(ev.position))
        {
            self.send_input(RdpInput::MouseButton {
                x,
                y,
                button: b,
                pressed: false,
            });
        }
    }

    fn on_scroll(&mut self, ev: &ScrollWheelEvent, _w: &mut Window, _cx: &mut Context<Self>) {
        if self.state != RdpState::Connected {
            return;
        }
        // In 1:1 native scale mode, let the local scroll container pan when the desktop exceeds viewport.
        if !self.fit_mode {
            let vp = self.viewport_bounds.get();
            if f32::from(vp.size.width) > 1.0
                && (self.fb_w as f32 > f32::from(vp.size.width) + 1.0
                    || self.fb_h as f32 > f32::from(vp.size.height) + 1.0)
            {
                return;
            }
        }
        let Some((x, y)) = self.map_point(ev.position) else {
            return;
        };
        let (dx, dy) = match ev.delta {
            ScrollDelta::Lines(p) => ((p.x * 120.0).round() as i16, (p.y * 120.0).round() as i16),
            ScrollDelta::Pixels(p) => (
                (f32::from(p.x) * 3.0).round().clamp(-3600.0, 3600.0) as i16,
                (f32::from(p.y) * 3.0).round().clamp(-3600.0, 3600.0) as i16,
            ),
        };
        if dy != 0 {
            self.send_input(RdpInput::Wheel {
                x,
                y,
                delta: dy,
                horizontal: false,
            });
        }
        if dx != 0 {
            self.send_input(RdpInput::Wheel {
                x,
                y,
                delta: dx,
                horizontal: true,
            });
        }
    }

    fn on_modifiers_changed(
        &mut self,
        ev: &ModifiersChangedEvent,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if self.state != RdpState::Connected {
            self.last_modifiers = ev.modifiers;
            return;
        }
        let prev = self.last_modifiers;
        let next = ev.modifiers;
        let checks = [
            (prev.shift, next.shift, 0x2A, false),
            (prev.control, next.control, 0x1D, false),
            (prev.alt, next.alt, 0x38, false),
            (prev.platform, next.platform, 0x5B, true),
        ];
        for (was, is, sc, ext) in checks {
            if was != is {
                self.send_input(RdpInput::Key {
                    scancode: sc,
                    pressed: is,
                    extended: ext,
                });
            }
        }
        self.last_modifiers = next;
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.state != RdpState::Connected {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        let ks = &ev.keystroke;
        if let Some((sc, ext)) = key_to_scancode(&ks.key) {
            self.send_input(RdpInput::Key {
                scancode: sc,
                pressed: true,
                extended: ext,
            });
        } else if !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform {
            if let Some(text) = ks.key_char.as_deref().filter(|s| !s.is_empty()) {
                self.send_input(RdpInput::Text {
                    text: text.to_string(),
                });
            }
        }
    }

    fn on_key_up(&mut self, ev: &KeyUpEvent, _w: &mut Window, cx: &mut Context<Self>) {
        if self.state != RdpState::Connected {
            return;
        }
        cx.stop_propagation();
        if let Some((sc, ext)) = key_to_scancode(&ev.keystroke.key) {
            self.send_input(RdpInput::Key {
                scancode: sc,
                pressed: false,
                extended: ext,
            });
        }
    }
}

enum ConnectFailure {
    MissingSidecar,
    Message(String),
}

impl Drop for RdpView {
    fn drop(&mut self) {
        self.teardown_session_async();
    }
}

/// Maps GPUI `Keystroke::key` names to PC AT Set 1 `(scancode, extended)` pairs.
fn key_to_scancode(key: &str) -> Option<(u16, bool)> {
    let k = key.to_ascii_lowercase();
    Some(match k.as_str() {
        "escape" => (0x01, false),
        "1" | "!" => (0x02, false),
        "2" | "@" => (0x03, false),
        "3" | "#" => (0x04, false),
        "4" | "$" => (0x05, false),
        "5" | "%" => (0x06, false),
        "6" | "^" => (0x07, false),
        "7" | "&" => (0x08, false),
        "8" | "*" => (0x09, false),
        "9" | "(" => (0x0A, false),
        "0" | ")" => (0x0B, false),
        "-" | "_" => (0x0C, false),
        "=" | "+" => (0x0D, false),
        "backspace" => (0x0E, false),
        "tab" => (0x0F, false),
        "q" => (0x10, false),
        "w" => (0x11, false),
        "e" => (0x12, false),
        "r" => (0x13, false),
        "t" => (0x14, false),
        "y" => (0x15, false),
        "u" => (0x16, false),
        "i" => (0x17, false),
        "o" => (0x18, false),
        "p" => (0x19, false),
        "[" | "{" => (0x1A, false),
        "]" | "}" => (0x1B, false),
        "enter" | "return" => (0x1C, false),
        "control" | "ctrl" => (0x1D, false),
        "a" => (0x1E, false),
        "s" => (0x1F, false),
        "d" => (0x20, false),
        "f" => (0x21, false),
        "g" => (0x22, false),
        "h" => (0x23, false),
        "j" => (0x24, false),
        "k" => (0x25, false),
        "l" => (0x26, false),
        ";" | ":" => (0x27, false),
        "'" | "\"" => (0x28, false),
        "`" | "~" => (0x29, false),
        "shift" => (0x2A, false),
        "\\" | "|" => (0x2B, false),
        "z" => (0x2C, false),
        "x" => (0x2D, false),
        "c" => (0x2E, false),
        "v" => (0x2F, false),
        "b" => (0x30, false),
        "n" => (0x31, false),
        "m" => (0x32, false),
        "," | "<" => (0x33, false),
        "." | ">" => (0x34, false),
        "/" | "?" => (0x35, false),
        "alt" => (0x38, false),
        "space" | " " => (0x39, false),
        "capslock" => (0x3A, false),
        "f1" => (0x3B, false),
        "f2" => (0x3C, false),
        "f3" => (0x3D, false),
        "f4" => (0x3E, false),
        "f5" => (0x3F, false),
        "f6" => (0x40, false),
        "f7" => (0x41, false),
        "f8" => (0x42, false),
        "f9" => (0x43, false),
        "f10" => (0x44, false),
        "f11" => (0x57, false),
        "f12" => (0x58, false),
        "home" => (0x47, true),
        "up" => (0x48, true),
        "pageup" => (0x49, true),
        "left" => (0x4B, true),
        "right" => (0x4D, true),
        "end" => (0x4F, true),
        "down" => (0x50, true),
        "pagedown" => (0x51, true),
        "insert" => (0x52, true),
        "delete" => (0x53, true),
        "platform" | "super" | "meta" | "win" => (0x5B, true),
        _ => return None,
    })
}

impl Render for RdpView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Evict any superseded RenderImage GPU textures immediately to prevent VRAM leaks.
        for old in self.stale_images.drain(..) {
            let _ = window.drop_image(old);
        }
        // Lazily snapshot the BGRA framebuffer into a RenderImage only when this tab actually paints.
        if self.fb_dirty && self.state == RdpState::Connected {
            self.fb_dirty = false;
            let built = self
                .fb
                .lock()
                .ok()
                .and_then(|guard| guard.build_render_image());
            if let Some(img) = built {
                if let Some(old) = self.current_image.replace(img) {
                    let _ = window.drop_image(old);
                }
            }
        }

        let th = cur();
        let connected = self.state == RdpState::Connected;
        let connecting = matches!(self.state, RdpState::Checking | RdpState::Connecting(_));
        let (status_lbl, status_col) = match &self.state {
            RdpState::Checking | RdpState::Connecting(_) => {
                (t("rdp.status_connecting"), c(th.accent))
            }
            RdpState::Connected => (t("rdp.status_connected"), c(th.success)),
            RdpState::MissingSidecar => (t("rdp.status_not_installed"), c(th.warning)),
            RdpState::Disconnected(_) => (t("rdp.status_disconnected"), c(th.overlay1)),
            RdpState::Error(_) => (t("rdp.status_error"), c(th.error)),
        };

        let host_for_ext = self.host_name.clone();
        let scale_lbl = if self.fit_mode {
            t("rdp.scale_fit")
        } else {
            t("rdp.scale_native")
        };
        let toolbar = ui::toolbar()
            .px(px(ui::SP_3))
            .gap(px(ui::SP_2))
            .child(icon(IconName::Monitor, ui::IC_SM, c(th.accent)))
            .child(
                div()
                    .min_w_0()
                    .max_w(px(180.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(ui::fs_body()))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c(th.text))
                    .child(self.host_name.clone()),
            )
            .child(
                div()
                    .min_w_0()
                    .text_size(px(ui::fs_caption()))
                    .font_family(ui::mono_family())
                    .text_color(c(th.subtext))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(self.endpoint_display()),
            )
            .child(ui::tag(status_lbl, status_col))
            .when(connected || self.current_image.is_some(), |d| {
                d.child(ui::tag(
                    format!("{}×{}", self.fb_w, self.fb_h),
                    c(th.overlay1),
                ))
            })
            .child(div().flex_1())
            .when(connected, |d| {
                d.child(
                    ui::button_sm("rdp-cad", t("rdp.ctrl_alt_del"), 0)
                        .tooltip(ui::tip(t("rdp.ctrl_alt_del")))
                        .on_click(cx.listener(|v, _, _, _| v.send_input(RdpInput::CtrlAltDel))),
                )
            })
            .child(
                ui::button_sm("rdp-fit", scale_lbl, 0)
                    .tooltip(ui::tip(scale_lbl))
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.fit_mode = !v.fit_mode;
                        cx.notify();
                    })),
            )
            .child(
                ui::button_sm("rdp-ext", t("rdp.external_btn"), 0)
                    .tooltip(ui::tip(t("rdp.external_btn")))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(RdpEvent::LaunchExternal(host_for_ext.clone()));
                    })),
            )
            .when(!connecting, |d| {
                d.child(
                    ui::button_sm("rdp-reconn", t("rdp.reconnect"), 1)
                        .tooltip(ui::tip(t("rdp.reconnect")))
                        .on_click(cx.listener(|v, _, _, cx| v.connect(cx))),
                )
            })
            .when(connected || connecting, |d| {
                d.child(
                    ui::button_sm("rdp-disc", t("rdp.disconnect"), 2)
                        .tooltip(ui::tip(t("rdp.disconnect")))
                        .on_click(cx.listener(|v, _, _, cx| v.disconnect(cx))),
                )
            });

        let body: gpui::AnyElement = match &self.state {
            RdpState::MissingSidecar => {
                let host_ext2 = self.host_name.clone();
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_6()
                    .child(
                        crate::card_layout::sub_card()
                            .w(px(460.))
                            .max_w_full()
                            .p_6()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_4()
                            .child(
                                div()
                                    .size(px(48.))
                                    .rounded(px(ui::R_LG))
                                    .bg(crate::theme::selected_bg())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon(IconName::Monitor, ui::IC_XL, c(th.accent))),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_title()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c(th.text))
                                    .child(t("rdp.sidecar_missing_title")),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .text_color(c(th.subtext))
                                    .text_center()
                                    .whitespace_normal()
                                    .child(t("rdp.sidecar_missing_desc")),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .pt_2()
                                    .child(
                                        ui::button("rdp-go-ext", t("rdp.go_install_ext"), 1)
                                            .w_full()
                                            .justify_center()
                                            .on_click(cx.listener(|_, _, _, cx| {
                                                cx.emit(RdpEvent::OpenExtensionSettings);
                                            })),
                                    )
                                    .child(
                                        ui::button("rdp-use-ext", t("rdp.use_external"), 0)
                                            .w_full()
                                            .justify_center()
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.emit(RdpEvent::LaunchExternal(
                                                    host_ext2.clone(),
                                                ));
                                            })),
                                    )
                                    .child(
                                        ui::button_sm("rdp-retry-sidecar", t("rdp.recheck"), 3)
                                            .w_full()
                                            .justify_center()
                                            .on_click(cx.listener(|v, _, _, cx| v.connect(cx))),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
            RdpState::Checking | RdpState::Connecting(_) => {
                let msg = match &self.state {
                    RdpState::Connecting(m) => m.clone(),
                    _ => t("rdp.status_checking").to_string(),
                };
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(ui::spinning_icon(
                        "rdp-spin",
                        IconName::LoaderCircle,
                        ui::IC_XL,
                        c(th.accent),
                    ))
                    .child(
                        div()
                            .text_size(px(ui::fs_body()))
                            .text_color(c(th.subtext))
                            .child(SharedString::from(msg)),
                    )
                    .into_any_element()
            }
            RdpState::Disconnected(msg) | RdpState::Error(msg) => {
                let is_err = matches!(self.state, RdpState::Error(_));
                let host_ext2 = self.host_name.clone();
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_6()
                    .child(
                        crate::card_layout::sub_card()
                            .w(px(420.))
                            .max_w_full()
                            .p_5()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_3()
                            .child(icon(
                                if is_err {
                                    IconName::CircleAlert
                                } else {
                                    IconName::Unplug
                                },
                                ui::IC_XL,
                                if is_err { c(th.error) } else { c(th.overlay1) },
                            ))
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .text_color(if is_err { c(th.error) } else { c(th.subtext) })
                                    .text_center()
                                    .whitespace_normal()
                                    .child(SharedString::from(msg.clone())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .pt_1()
                                    .child(
                                        ui::button("rdp-err-reconn", t("rdp.reconnect"), 1)
                                            .on_click(cx.listener(|v, _, _, cx| v.connect(cx))),
                                    )
                                    .child(
                                        ui::button("rdp-err-ext", t("rdp.use_external"), 0)
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                cx.emit(RdpEvent::LaunchExternal(
                                                    host_ext2.clone(),
                                                ));
                                            })),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
            RdpState::Connected => {
                let img = self.current_image.clone();
                let fb_w = self.fb_w.max(1) as f32;
                let fb_h = self.fb_h.max(1) as f32;
                let fit = self.fit_mode;
                let vp_cell = self.viewport_bounds.clone();
                let ib_cell = self.image_bounds.clone();
                let surface_bg = c(th.bg);
                let frame_canvas = canvas(
                    move |bounds, _w, _cx| {
                        if fit {
                            let cw = f32::from(bounds.size.width).max(1.0);
                            let ch = f32::from(bounds.size.height).max(1.0);
                            let scale = (cw / fb_w).min(ch / fb_h);
                            let (dw, dh) = (fb_w * scale, fb_h * scale);
                            let ox = bounds.origin.x + px(((cw - dw) * 0.5).max(0.0));
                            let oy = bounds.origin.y + px(((ch - dh) * 0.5).max(0.0));
                            let dest = Bounds::new(point(ox, oy), size(px(dw), px(dh)));
                            ib_cell.set(dest);
                            dest
                        } else {
                            let dest = Bounds::new(bounds.origin, size(px(fb_w), px(fb_h)));
                            ib_cell.set(dest);
                            dest
                        }
                    },
                    move |bounds, dest, window, _cx| {
                        window.paint_quad(fill(bounds, surface_bg));
                        if let Some(ri) = img.clone() {
                            let _ = window.paint_image(
                                bounds,
                                dest,
                                gpui::Corners::default(),
                                ri,
                                0,
                                false,
                            );
                        }
                    },
                );

                let surface_content: gpui::AnyElement = if fit {
                    frame_canvas.size_full().into_any_element()
                } else {
                    let vp = self.viewport_bounds.get();
                    let vw = f32::from(vp.size.width);
                    let vh = f32::from(vp.size.height);
                    let center_x = vw > 1.0 && fb_w <= vw;
                    let center_y = vh > 1.0 && fb_h <= vh;
                    div()
                        .min_w_full()
                        .min_h_full()
                        .flex()
                        .when(center_x, |d| d.justify_center())
                        .when(center_y, |d| d.items_center())
                        .bg(surface_bg)
                        .child(frame_canvas.w(px(fb_w)).h(px(fb_h)).flex_shrink_0())
                        .into_any_element()
                };

                let surface = div()
                    .id("rdp-surface")
                    .size_full()
                    .relative()
                    .bg(surface_bg)
                    .when(fit, |d| d.overflow_hidden())
                    .when(!fit, |d| d.overflow_scroll())
                    .track_focus(&self.focus_handle)
                    .on_key_down(cx.listener(Self::on_key_down))
                    .on_key_up(cx.listener(Self::on_key_up))
                    .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
                    .on_mouse_move(cx.listener(Self::on_mouse_move))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, ev, w, cx| v.on_mouse_down(MouseButton::Left, ev, w, cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|v, ev, w, cx| v.on_mouse_down(MouseButton::Right, ev, w, cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(|v, ev, w, cx| {
                            v.on_mouse_down(MouseButton::Middle, ev, w, cx)
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|v, ev, w, cx| v.on_mouse_up(MouseButton::Left, ev, w, cx)),
                    )
                    .on_mouse_up(
                        MouseButton::Right,
                        cx.listener(|v, ev, w, cx| v.on_mouse_up(MouseButton::Right, ev, w, cx)),
                    )
                    .on_mouse_up(
                        MouseButton::Middle,
                        cx.listener(|v, ev, w, cx| v.on_mouse_up(MouseButton::Middle, ev, w, cx)),
                    )
                    .on_scroll_wheel(cx.listener(Self::on_scroll))
                    .child(surface_content)
                    .when(self.current_image.is_none(), |d| {
                        d.child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap_2()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.subtext))
                                .child(ui::spinning_icon(
                                    "rdp-frame-wait",
                                    IconName::LoaderCircle,
                                    ui::IC_SM,
                                    c(th.accent),
                                ))
                                .child(t("rdp.waiting_frame")),
                        )
                    });

                // Measure viewport bounds outside the scrolling container so `viewport_bounds`
                // stays current on resize in both `fit` and `1:1` native scale modes.
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .relative()
                    .on_children_prepainted(move |bounds, _, _| {
                        if let Some(b) = bounds.first().copied() {
                            vp_cell.set(b);
                        }
                    })
                    .child(surface)
                    .into_any_element()
            }
        };

        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(toolbar)
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framebuffer_dirty_rect_blit_and_scancodes() {
        let mut fb = Framebuffer::new(4, 4);
        let frame = RdpFrameEvent {
            x: 1,
            y: 1,
            w: 2,
            h: 2,
            fb_w: 4,
            fb_h: 4,
            encoding: "raw_bgra".into(),
            data_b64: String::new(),
        };
        // 2x2 BGRA pixels with alpha=0 (verifies alpha is forced opaque = 255)
        let pixels = vec![
            10, 20, 30, 0, 40, 50, 60, 0, // row 0
            70, 80, 90, 0, 100, 110, 120, 0, // row 1
        ];
        let dims = fb.blit_frame(&frame, &pixels).expect("framebuffer blitted");
        assert_eq!(dims, (4, 4));
        assert_eq!(fb.w, 4);
        assert_eq!(fb.h, 4);
        let off = (1 * 4 + 1) * 4;
        assert_eq!(&fb.bgra[off..off + 4], &[10, 20, 30, 255]);
        let off2 = (2 * 4 + 2) * 4;
        assert_eq!(&fb.bgra[off2..off2 + 4], &[100, 110, 120, 255]);
        let img = fb.build_render_image().expect("render image built");
        let _ = img;

        assert_eq!(key_to_scancode("enter"), Some((0x1C, false)));
        assert_eq!(key_to_scancode("up"), Some((0x48, true)));
        assert_eq!(key_to_scancode("f12"), Some((0x58, false)));
        assert_eq!(key_to_scancode("a"), Some((0x1E, false)));
    }
}
