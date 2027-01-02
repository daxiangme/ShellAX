#![cfg_attr(windows, windows_subsystem = "windows")]
//! shellax prototype v5 UI: sidebar (host search / groups / function area), tabs with split
//! panes, settings page, command palette, host dialog, tool panels, status bar.
mod actions;
mod ai_ctx;
mod app_menu;
mod card_layout;
mod chrome;
mod motion;
use gpui::AnimationExt as _;
mod activity;
mod agent_changes_dock;
mod agent_history_dock;
mod agent_ui;
mod ai_mention;
mod attention;
mod batch_view;
mod brew_ui;
mod brew_view;
mod chat_view;
mod config;
mod ctxmenu_view;
mod db_dialog;
mod db_editor;
mod db_tree;
mod db_transfer;
mod db_ui;
mod db_view;
mod dir_view;
mod doc_view;
mod dock_view;
mod ext_ui;
mod file_icon;
mod filekind;
mod filelist;
mod host_dialog;
mod host_picker;
mod host_tools_view;
mod hoststats_view;
mod kv_tree;
mod kv_ui;
mod kv_view;
mod library;
mod mcp_backend;
mod mcp_view;
mod migration;
mod palette;
mod pane_api;
mod panels;
mod port_view;
mod rdp_view;
mod remote_ctx;
mod remote_hub;
mod result_list;
mod settings_view;
mod setup_view;
mod sftp_view;
mod sidebar;
mod tabs_ui;
mod termview;
mod theme;
mod tools_layout;
mod tools_ui;
mod tools_view;
mod ui;
mod update_ui;
mod workspace;

use ssh_term_proto::i18n::{t, tf};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use gpui::{
    div, prelude::*, px, size, AnyElement, App, Bounds, Context, Entity, FontWeight, Hsla,
    KeyDownEvent, SharedString, Window, WindowAppearance,
};
use gpui_component::input::{InputEvent, InputState};
use ssh_term_proto::agent::{self, AgentState, Manifest};
use ssh_term_proto::audit::AuditLog;
use ssh_term_proto::hosts::{self, HostEntry};
use ssh_term_proto::layout::{auto_direction, Dir, Node};
use ssh_term_proto::policy::Mode;
use ssh_term_proto::ssh::{self, HostKeyDecision, HostKeyPrompt, SshTarget};
use ssh_term_proto::suggest::History;
use ssh_term_proto::{local, term::Size};

use actions::Action;
use host_dialog::{HostDialog, HostEvent};
use palette::{Item, Palette, PaletteEvent};
use settings_view::{Cat, SettingsEvent, SettingsView};
use termview::{Spec, TermView};
use theme::{c, cur, Appearance, Scheme, Theme};
use ui::{icon, IconName};

pub fn font_size() -> f32 {
    config::get().font.size.clamp(6.0, 48.0)
}
/// Font line metrics (ascent + descent, px at the current font size), measured by the terminal
/// view from the real font (DirectWrite / CoreText / FreeType differ); 0 = not measured yet.
pub static FONT_METRIC_H: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Terminal cell height: font metrics × font.line_height (1.0 = glyph height).
pub fn line_h() -> f32 {
    let f = config::get();
    let m = f32::from_bits(FONT_METRIC_H.load(std::sync::atomic::Ordering::Relaxed));
    let base = if m > 0.0 {
        m
    } else {
        f.font.size.clamp(6.0, 48.0) * 1.2
    };
    (base * f.font.line_height.clamp(0.8, 3.0)).round().max(6.0)
}
/// Terminal content padding (terminal.padding, px).
pub fn term_pad() -> f32 {
    config::get().terminal.padding.clamp(0.0, 40.0)
}

/// True when `family` resolves to a font whose glyphs share one advance. The terminal paints every
/// row as a single shaped string and advances cells by `advance('M')` (see `termview::build_row`),
/// so a proportional family — or a family GPUI cannot resolve and silently replaces with the UI
/// default — misaligns the whole grid: letters drift, CJK overlaps ASCII, the cursor lands elsewhere.
fn monospace_ok(cx: &gpui::App, family: &str, size: f32) -> bool {
    let ts = cx.text_system();
    let fid = ts.resolve_font(&gpui::font(SharedString::from(family.to_string())));
    let advance = |ch: char| {
        ts.advance(fid, px(size), ch)
            .ok()
            .map(|a| f32::from(a.width))
            .unwrap_or(0.0)
    };
    let (i, m, zero) = (advance('i'), advance('M'), advance('0'));
    i > 0.0 && (i - m).abs() < 0.05 && (m - zero).abs() < 0.05
}

/// One shared audit writer (the hash chain needs a single tail cache per process).
pub(crate) fn audit_log() -> Arc<AuditLog> {
    static A: std::sync::OnceLock<Arc<AuditLog>> = std::sync::OnceLock::new();
    A.get_or_init(|| Arc::new(AuditLog::new(config::get().audit_path())))
        .clone()
}

/// API-key storage: OS keychain first, encrypted 0600 file under data_dir() as fallback.
pub(crate) fn secret_store() -> ssh_term_proto::secrets::SecretStore {
    // credentials.use_keychain = false → encrypted local file only
    if config::get().credentials.use_keychain {
        ssh_term_proto::secrets::SecretStore::new(data_dir())
    } else {
        ssh_term_proto::secrets::SecretStore::file_only(data_dir())
    }
}

/// Old dialogs let users type a password into the "private key" field. A value that is not an
/// existing file and does not look like a path is moved into the secret store as that host's
/// password and removed from config.toml (auth becomes "password").
fn migrate_key_field_passwords() {
    let Some(store) = ssh::SECRETS.get() else {
        return;
    };
    let s = config::get();
    let looks_like_path = |v: &str| {
        v.contains(['/', '\\'])
            || v.starts_with('~')
            || v.starts_with('.')
            || v.ends_with(".pem")
            || v.ends_with(".key")
            || v.ends_with(".ppk")
            || v.starts_with("id_")
    };
    let mut moved = vec![];
    for h in &s.hosts {
        let Some(v) = h.identity_file.as_deref().filter(|v| !v.trim().is_empty()) else {
            continue;
        };
        if hosts::expand_tilde(v).exists() || looks_like_path(v) {
            continue;
        }
        let tg = hosts::resolve(
            &HostEntry {
                identity_file: None,
                ..h.clone()
            },
            &s.known_hosts_path(),
            &s.all_hosts(),
            &s.ssh_opts(),
        );
        if store.set(&tg.password_secret(), v).is_ok() {
            moved.push(h.name.clone());
        }
    }
    if moved.is_empty() {
        return;
    }
    let _ = config::update(|s| {
        for h in s.hosts.iter_mut().filter(|h| moved.contains(&h.name)) {
            h.identity_file = None;
            let a = h.auth.clone().unwrap_or_default();
            if !a.split(',').any(|m| m.trim() == "password") {
                h.auth = Some("password".into());
            }
        }
    });
    eprintln!(
        "moved a password from the private-key field into the secret store for: {}",
        moved.join(", ")
    );
}

/// Layout file of this window: layout.json, or the file a "move tab to new window" child was
/// started with (SHELLAX_LAYOUT_FILE, PRD 5.23).
pub(crate) fn layout_file() -> std::path::PathBuf {
    std::env::var_os("SHELLAX_LAYOUT_FILE")
        .map(Into::into)
        .unwrap_or_else(|| data_dir().join("layout.json"))
}
/// A secondary window process (moved tab): no policy service / tray / update check of its own.
pub(crate) fn secondary() -> bool {
    std::env::var_os("SHELLAX_LAYOUT_FILE").is_some()
}

pub(crate) fn data_dir() -> std::path::PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(Into::into)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share")
        })
        .join("shellax")
}

/// Newest `*.log` directly in `dir` or in `dir/logs` (quick start "Agent + tail -f").
fn newest_log(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    [dir.to_path_buf(), dir.join("logs")]
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flat_map(|r| r.flatten())
        .filter(|e| e.path().extension().is_some_and(|x| x == "log") && e.path().is_file())
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
}

// ---------------------------------------------------------------- app shell
#[derive(Default)]
pub(crate) struct PaneInit {
    pub(crate) cwd: Option<String>,
    pub(crate) daemon_id: Option<String>,
    pub(crate) resume: Option<String>,
    pub(crate) pane_id: Option<String>,
    pub(crate) agent_session: Option<ssh_term_proto::session_store::SavedAgentSession>,
    pub(crate) init_size: Option<ssh_term_proto::term::Size>,
    pub(crate) agent_workbench: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToastKind {
    Loading,
    Info,
    Success,
    Warn,
    Error,
}

#[derive(Clone, Debug)]
pub(crate) struct ToastStep {
    /// `None` = running, `Some(true)` = ok, `Some(false)` = failed, `Some` not started = `started == false`.
    pub(crate) started: bool,
    pub(crate) ok: Option<bool>,
    pub(crate) label: String,
    pub(crate) detail: String,
    pub(crate) ms: Option<u128>,
}

struct ToastEntry {
    seq: u64,
    key: Option<String>,
    kind: ToastKind,
    msg: String,
    steps: Vec<ToastStep>,
    closing: bool,
    paused: bool,
    dismiss_gen: u64,
}

#[derive(Clone)]
struct DividerDrag {
    tab: usize,
    path: Vec<bool>,
}
impl Render for DividerDrag {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Dragging a tab horizontally along the tab bar reorders tabs; dragging it onto a pane edge
/// splits it into the active tab (PRD US-03).
#[derive(Clone)]
struct TabDrag {
    key: gpui::EntityId,
    title: SharedString,
}
impl Render for TabDrag {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let th = cur();
        div()
            .px_3()
            .py_1()
            .rounded(px(ui::R_SUB))
            .bg(c(th.base))
            .border_1()
            .border_color(c(th.accent))
            .text_size(px(ui::fs_body()))
            .text_color(c(th.text))
            .child(self.title.clone())
    }
}
/// Dragging a config host onto a group header moves it into that group.
#[derive(Clone)]
struct HostDrag {
    name: String,
}
impl Render for HostDrag {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let th = cur();
        div()
            .px_3()
            .py_1()
            .rounded(px(ui::R_SUB))
            .bg(c(th.base))
            .border_1()
            .border_color(c(th.accent))
            .text_size(px(ui::fs_body()))
            .text_color(c(th.text))
            .child(self.name.clone())
    }
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Clone)]
enum Modal {
    Broadcast(Vec<String>),
    Snapshots,
    Recordings,
    QuickStart { dir: String },
}

pub(crate) struct Tab {
    layout: Node<Entity<TermView>>,
    focused: Entity<TermView>,
    /** custom name (PRD 5.23) */
    name: Option<String>,
    pub(crate) task: Option<ssh_term_proto::session_store::TaskMeta>,
    /// When `Some(id)`, only the leaf with this `EntityId` fills the tab content area.
    pub(crate) zoomed: Option<gpui::EntityId>,
    /// `None` = local workbench tab; `Some(peer_id_hex)` = remote computer context tab.
    pub(crate) context_peer: Option<String>,
}

impl Tab {
    /// Returns the zoomed pane if zoom is active, the tab has multiple panes, and the leaf exists.
    pub(crate) fn zoomed_pane(&self) -> Option<Entity<TermView>> {
        let zid = self.zoomed?;
        let leaves = self.layout.leaves();
        if leaves.len() <= 1 {
            return None;
        }
        leaves.into_iter().find(|p| p.entity_id() == zid)
    }

    /// Focus `pane` in this tab; clears zoom if another pane was zoomed so the target is visible.
    pub(crate) fn set_focused(&mut self, pane: Entity<TermView>) {
        if let Some(zid) = self.zoomed {
            if zid != pane.entity_id() {
                self.zoomed = None;
            }
        }
        self.focused = pane;
    }
}

pub(crate) enum Overlay {
    None,
    Palette(Entity<Palette>),
    Host(Entity<HostDialog>),
    Audit,
    Db(Entity<db_dialog::DbDialog>),
    Asset(Entity<kv_ui::AssetDialog>),
}

/// Right-hand cards that toggle from the menu / shortcuts; each opens independently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SideDock {
    Ai,
    Snippets,
    History,
}

pub(crate) struct Root {
    rt: Arc<tokio::runtime::Runtime>,
    default_target: Option<SshTarget>,
    tabs: Vec<Tab>,
    active: usize,
    themes: Vec<Arc<Theme>>,
    schemes: Vec<Arc<Scheme>>,
    histories: HashMap<String, Arc<Mutex<History>>>,
    manifests: Arc<Vec<Manifest>>,
    prompts: ssh::Prompts,
    auth_pending: Vec<ssh::AuthPrompt>,
    auth_input: Option<Entity<InputState>>,
    auth_save: bool,
    hk_pending: Vec<HostKeyPrompt>,
    approvals: Vec<ssh_term_proto::policy_server::Approval>,
    /// 'deny and tell the agent why' input (shown after clicking that button)
    deny_reason: Option<Entity<InputState>>,
    pub(crate) policy_port: Option<u16>,
    overlay: Overlay,
    /// Settings tab, kept alive while other tabs are shown. `None` means the tab is closed;
    /// `Some(false)` means it exists but another tab is in front; `Some(true)` means it is the
    /// active tab. Switching away must not drop it — only its own close button does.
    settings: Option<(Entity<SettingsView>, bool)>,
    host_search: Entity<InputState>,
    lang_seen: u8,
    bg_seen: Option<gpui::WindowBackgroundAppearance>,
    ui_size_seen: f32,
    /// Sidebar context / "+" menu and its dialogs (PRD 5.23).
    sb_menu: Option<sidebar::SbMenu>,
    /// Last open menus, kept for one exit fade after they close (motion::EXIT_MS).
    menu_last: (
        Option<sidebar::SbMenu>,
        Option<(usize, gpui::Point<gpui::Pixels>)>,
    ),
    menu_ghost: Option<(
        Option<sidebar::SbMenu>,
        Option<(usize, gpui::Point<gpui::Pixels>)>,
        u64,
    )>,
    menu_ghost_seq: u64,
    /// When the sidebar menu opened, so the opening click does not immediately dismiss it.
    sb_menu_at: std::time::Instant,
    sb_modal: Option<sidebar::SbModal>,
    /// Finder tag filter (colors) from the sidebar Tags section.
    tag_filter: Vec<String>,
    /// live sidebar width (px); saved to sidebar.width when a resize drag ends
    sb_width: f32,
    /// 右侧栏卡片：主机工具、AI、常用命令、历史命令、Agent 历史会话、目录；由 `sidebar.dock_multi` 决定可否同时展开（默认可以）。
    dock_snip: bool,
    dock_hist: bool,
    /// Agent 模块右侧「历史会话」卡片。
    dock_agent_hist: bool,
    dock_agent_changes: bool,
    agent_changes: agent_changes_dock::ChangesDockState,
    /// Agent 模块中间内容区是否已由用户显式点选/打开某个会话（按上下文 `context_peer` 隔离：`None` = 本地，`Some(peer_id)` = 对应远端设备）。
    /// 启动或首次进入某上下文的 Agent 模块时默认不在集合中，不自动唤醒懒恢复历史会话；切走再切回时保留切走前的界面状态。
    agent_session_open_contexts: HashSet<Option<String>>,
    /// 当前右侧栏状态所属的模块（切换模块时自动按模块恢复对应卡片）。
    dock_tool_loaded: Option<activity::Tool>,
    /// 目录卡片：浏览当前选中终端的工作目录。
    dock_dir: bool,
    /// Database MCP card.
    dock_mcp: bool,
    mcp: mcp_view::McpState,
    dir_view: Option<Entity<dir_view::DirView>>,
    /// 用户在目录卡片里点选的终端；打开时写成活动标签，之后不跟着焦点跑。
    dir_pick: Option<u64>,
    dir_feed: std::rc::Rc<std::cell::RefCell<dir_view::DirFeed>>,
    /// AI assistant card open in the right column (independent of the library card).
    dock_ai: bool,
    /// Host status card open in the right column.
    dock_host: Option<Entity<host_tools_view::HostToolsView>>,
    /// Right-column cards collapsed to their title row.
    dock_min: HashSet<&'static str>,
    /// 右侧栏已打开卡片的打开顺序（最后一个最近打开），单卡片模式据此保留最近一张，并随配置保存。
    dock_order: Vec<&'static str>,
    /// 纯净模式下临时隐藏右侧卡片（不改动各模块已打开卡片配置，退出纯净模式立即恢复）。
    clean_docks_hidden: bool,
    /// 进入纯净模式前底部工具面板是否打开；退出纯净模式时还原。
    clean_prev_bottom: Option<bool>,
    /// 左侧主机列表中已折叠的分区（只存内存）
    sb_fold: HashSet<&'static str>,
    /// Share of the right column given to the top card when two or more are expanded.
    dock_split: f32,
    /// Right-column width reveal. While closing, the cards stay mounted until it ends.
    dock_reveal: Option<motion::Reveal>,
    /// Cards that were open when the column started closing (a card opened meanwhile cancels the close).
    dock_close_ids: Vec<&'static str>,
    /// Width of the content area measured while no panel animates, and the width it is frozen at while one does.
    center_w: std::rc::Rc<std::cell::Cell<f32>>,
    freeze_w: Option<f32>,
    /// Column had cards on the previous render (to start the slide-in once).
    dock_shown: bool,
    /// 右侧卡片展开 / 折叠 / 新开的高度补间：卡片 → (是否展开方向, 起始时刻)。补间期间卡片按进度占高，内容保持满高不重排。
    dock_tween: HashMap<&'static str, (bool, std::time::Instant)>,
    /// 上一次渲染时右侧栏已有的卡片，用来发现「新打开」的卡片并播放展开补间。
    dock_seen: HashSet<&'static str>,
    /// 右侧栏内容区高度（上一帧量得），补间时据此固定卡片内容高度。
    dock_col_h: std::rc::Rc<std::cell::Cell<f32>>,
    /// Bottom panel slide: (showing, seq).
    bottom_anim: Option<(bool, u64)>,
    lib_search: Entity<InputState>,
    hist_search: Entity<InputState>,
    lib_group: String,
    lib_hist_all: bool,
    lib_editor: Option<library::LibEditor>,
    lib_vars: Option<library::LibVars>,
    lib_confirm: Option<library::LibConfirm>,
    lib_notice: String,
    /// 常用命令成功提示的序号。新提示或报错会加一，过期的计时不再清掉当前内容。
    lib_notice_seq: u64,
    /// 常用命令 / 历史行的「更多」菜单：目标行与弹出位置。
    lib_menu: Option<(library::LibMenu, gpui::Point<gpui::Pixels>)>,
    /// live AI dock width (px); saved to sidebar.ai_width when a resize drag ends
    ai_width: f32,
    /// tab right-click menu (tab index, position)
    tab_menu: Option<(usize, gpui::Point<gpui::Pixels>)>,
    tab_menu_at: std::time::Instant,
    /// “+”新建菜单：锚点、打开/关闭时间、菜单内折叠的分组、键盘选中项、搜索框
    new_menu: Option<gpui::Point<gpui::Pixels>>,
    new_menu_at: std::time::Instant,
    new_menu_closed: std::time::Instant,
    new_menu_collapsed: Vec<String>,
    new_menu_sel: usize,
    new_menu_search: Entity<InputState>,
    tab_scroll: gpui::ScrollHandle,
    /// Prevents repeated mid-frame swaps from coalesced drag moves before the next render updates bounds.
    tab_reorder_pending: bool,
    tab_order_save_seq: u64,
    /// inline tab rename (tab index, input)
    tab_rename: Option<(usize, Entity<InputState>)>,
    /// recently closed tabs, newest last
    closed_tabs: Vec<(ssh_term_proto::session_store::NodeSave, Option<String>)>,
    /// OS id per SSH target label from a one-shot probe (sidebar badge).
    host_os: Arc<Mutex<HashMap<String, String>>>,
    os_probing: HashSet<String>,
    sidebar_visible: bool,
    /// Active module of the left activity strip.
    tool: activity::Tool,
    bottom_open: bool,
    bottom_tab: activity::Bottom,
    bottom_h: f32,
    /// Execution log shown in the bottom tool window (database statements, …).
    exec_log: activity::ExecLog,
    dbp: db_ui::DbPanel,
    kvp: kv_tree::KvPanel,
    toolsp: tools_ui::ToolsPanel,
    brew: Option<Entity<brew_ui::BrewHub>>,
    brewp: brew_ui::BrewPanel,
    /// 生成类工具的会话级历史（按工具 id；不写盘，关闭标签后仍保留）。
    tool_hist:
        HashMap<String, std::rc::Rc<std::cell::RefCell<ssh_term_proto::tools::history::History>>>,
    extm: Option<Entity<ext_ui::ExtManager>>,
    /// Sidebar panel width reveal. While closing, the panel stays mounted until it ends.
    sb_reveal: Option<motion::Reveal>,
    /// Active tab last seen by `sync_workspace`, and the last active tab of each module.
    ws_seen: Option<gpui::EntityId>,
    ws_last: HashMap<(Option<String>, &'static str), gpui::EntityId>,
    audit: Arc<AuditLog>,
    pub(crate) audit_verify: Option<Result<usize, (usize, String)>>,
    pub(crate) audit_filter: ssh_term_proto::audit::Filter,
    settings_dirty: Vec<String>,
    toasts: Vec<ToastEntry>,
    toast_seq: u64,
    pub(crate) agent_hub: agent_ui::AgentHub,
    pub(crate) pane_waiters: Vec<pane_api::PaneWaiter>,
    pub(crate) port_view: Option<Entity<port_view::PortView>>,
    /// Active ephemeral SSH `-L` tunnels backing external RDP launches through jump hosts.
    rdp_tunnels: Vec<Arc<ssh_term_proto::forward::Running>>,
    pub(crate) chat_view: Option<Entity<chat_view::ChatView>>,
    quit_confirm: bool,
    /// Generic confirmation / picker modal (broadcast prod warning, snapshots, recordings, quick start).
    modal: Option<Modal>,
    quit_ok: bool,
    /// Detached SFTP windows (PRD 5.21).
    /// Split divider being dragged (drawn thicker).
    drag_div: Option<(usize, Vec<bool>)>,
    /// Active target computer (`Local` or entered remote P2P device).
    pub(crate) active_context: remote_ctx::TargetContext,
    pub(crate) remote_state: remote_hub::RemoteHubState,
    pub(crate) remote_rt: Option<Arc<remote_ctx::RemoteRuntime>>,
    _subs: Vec<gpui::Subscription>,
}

fn env_target(known_hosts: &std::path::Path) -> Option<SshTarget> {
    std::env::var("SSH_HOST").ok()?;
    let e = HostEntry {
        name: "env".into(),
        host: std::env::var("SSH_HOST").unwrap_or_else(|_| "127.0.0.1".into()),
        port: std::env::var("SSH_PORT").ok().and_then(|p| p.parse().ok()),
        user: std::env::var("SSH_USER").ok(),
        identity_file: std::env::var("SSH_KEY").ok(),
        source: "env",
        ..Default::default()
    };
    let s = config::get();
    Some(hosts::resolve(
        &e,
        known_hosts,
        &s.all_hosts(),
        &s.ssh_opts(),
    ))
}

/// Record the user's acknowledgement of the first-send AI notice (persisted, audited).
pub(crate) fn ai_consent_ack() {
    let _ = config::update(|s| s.ai.first_send_ack = true);
    let _ = audit_log().append("ai.consent", "user", "first-send notice acknowledged");
}

/// Post one desktop notification. Failures stay on stderr; a missing daemon must not surface in the UI.
fn show_desktop_notification(body: &str) {
    // mac-notification-sys 0.6 runs `get id of application "use_default"` unless
    // set_application has already run. On macOS 26 that AppleScript opens the
    // Choose Application dialog ("Where is use_default?"). Pin the bundle once,
    // on this same thread, before show().
    #[cfg(target_os = "macos")]
    pin_macos_notification_bundle();
    if let Err(e) = notify_rust::Notification::new()
        .appname("ShellAX")
        .summary("ShellAX")
        .body(body)
        .show()
    {
        eprintln!("notification: {e}");
    }
}

/// `set_application` sticks on the first call (success or failure). Do it once.
#[cfg(target_os = "macos")]
fn pin_macos_notification_bundle() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let id = macos_notification_bundle_id();
        if let Err(e) = notify_rust::set_application(&id) {
            eprintln!("notification: set_application {id}: {e}");
        }
    });
}

/// This .app's Info.plist when the binary lives in `Contents/MacOS`, otherwise the id
/// `tools/package_mac.sh` writes. Launch Services must already know the id.
#[cfg(target_os = "macos")]
fn macos_notification_bundle_id() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|exe| {
            exe.parent()
                .and_then(|macos| macos.parent())
                .map(|contents| contents.join("Info.plist"))
        })
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| bundle_id_from_plist(&text))
        .unwrap_or_else(|| "com.daxiangme.shellax".to_string())
}

/// `<key>CFBundleIdentifier</key>` followed by `<string>…</string>`.
#[cfg(any(target_os = "macos", test))]
fn bundle_id_from_plist(text: &str) -> Option<String> {
    let key = "<key>CFBundleIdentifier</key>";
    let rest = text.get(text.find(key)? + key.len()..)?;
    let open = "<string>";
    let start = rest.find(open)? + open.len();
    let end = rest.get(start..)?.find("</string>")? + start;
    let id = rest[start..end].trim();
    if id.is_empty() || id.contains('<') {
        None
    } else {
        Some(id.to_string())
    }
}

#[cfg(test)]
mod notify_bundle_tests {
    use super::bundle_id_from_plist;

    #[test]
    fn reads_bundle_id_after_the_key() {
        let xml = r#"<key>CFBundleName</key><string>ShellAX</string>
            <key>CFBundleIdentifier</key>
            <string>com.daxiangme.shellax</string>"#;
        assert_eq!(
            bundle_id_from_plist(xml).as_deref(),
            Some("com.daxiangme.shellax")
        );
        assert_eq!(bundle_id_from_plist("<plist></plist>"), None);
        assert_eq!(
            bundle_id_from_plist("<key>CFBundleIdentifier</key><string>  </string>"),
            None
        );
    }
}

impl Root {
    fn log(&self, kind: &str, detail: impl AsRef<str>) {
        let _ = self.audit.append(kind, "user", detail.as_ref());
    }

    /// Show / hide the sidebar by animating its width. The terminal grid is resized once, after
    /// the animation, not on every frame. A click in the middle reverses from the current width.
    pub(crate) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        let want_open = match &self.sb_reveal {
            Some(r) => !r.expanding(),
            None => !self.sidebar_visible,
        };
        self.set_sidebar_visible(want_open, cx);
    }

    /// Animate and persist the left sidebar to the target `want_open` state.
    pub(crate) fn set_sidebar_visible(&mut self, want_open: bool, cx: &mut Context<Self>) {
        let cur_open = match &self.sb_reveal {
            Some(r) => r.expanding(),
            None => self.sidebar_visible,
        };
        let _ = config::update(|s| s.sidebar.panel_hidden = !want_open);
        if cur_open == want_open {
            cx.notify();
            return;
        }
        if motion::reduced() {
            self.sidebar_visible = want_open;
            self.sb_reveal = None;
            cx.notify();
            return;
        }
        if let Some(r) = self.sb_reveal.as_mut() {
            r.reverse();
        } else if want_open {
            self.sb_reveal = Some(motion::Reveal::opening());
            self.sidebar_visible = true;
        } else {
            self.sb_reveal = Some(motion::Reveal::closing());
        }
        let (token, dur) = {
            let r = self.sb_reveal.as_ref().unwrap();
            (r.t0, r.remaining_ms())
        };
        motion::hold(dur + 20);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(motion::ms(dur + 30)).await;
            let _ = this.update(cx, |r, cx| {
                if r.sb_reveal.as_ref().is_some_and(|a| a.t0 == token) {
                    let open = r.sb_reveal.as_ref().is_some_and(|a| a.expanding());
                    r.sb_reveal = None;
                    r.sidebar_visible = open;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Enter or exit Clean Mode, snapshotting pre-clean layout state on entry and restoring
    /// left sidebar, right dock cards, and bottom panel cleanly on exit.
    pub(crate) fn apply_clean_mode(&mut self, enable: bool, cx: &mut Context<Self>) {
        let sb_open_now = match &self.sb_reveal {
            Some(r) => r.expanding(),
            None => self.sidebar_visible,
        };
        if enable {
            self.report(
                config::update(|s| {
                    s.appearance.clean_mode = true;
                    if s.sidebar.clean_prev_sidebar.is_none() {
                        s.sidebar.clean_prev_sidebar = Some(sb_open_now);
                    }
                }),
                cx,
            );
            self.clean_docks_hidden = true;
            if self.clean_prev_bottom.is_none() {
                self.clean_prev_bottom = Some(self.bottom_open);
            }
            if self.bottom_open {
                self.bottom_open = false;
                self.bottom_anim = None;
            }
            if sb_open_now {
                self.set_sidebar_visible(false, cx);
            }
        } else {
            let prev_sb = config::get().sidebar.clean_prev_sidebar;
            let prev_bottom_cfg = config::get().sidebar.bottom_open;
            self.report(
                config::update(|s| {
                    s.appearance.clean_mode = false;
                    s.sidebar.clean_prev_sidebar = None;
                }),
                cx,
            );
            self.clean_docks_hidden = false;
            let want_bottom = self.clean_prev_bottom.take().unwrap_or(prev_bottom_cfg);
            if want_bottom && !self.bottom_open {
                self.bottom_open = true;
                self.bottom_anim = None;
            }
            if let Some(want_sb) = prev_sb {
                self.set_sidebar_visible(want_sb, cx);
            }
        }
        cx.notify();
    }

    fn default_toast_dur(kind: ToastKind) -> std::time::Duration {
        match kind {
            ToastKind::Loading => std::time::Duration::from_secs(600),
            ToastKind::Error => std::time::Duration::from_secs(7),
            ToastKind::Warn => std::time::Duration::from_secs(6),
            ToastKind::Info | ToastKind::Success => std::time::Duration::from_millis(4500),
        }
    }

    pub(crate) fn toast(&mut self, msg: String, cx: &mut Context<Self>) {
        self.toast_with(ToastKind::Info, msg, Self::default_toast_dur(ToastKind::Info), cx);
    }

    pub(crate) fn toast_kind(
        &mut self,
        kind: ToastKind,
        msg: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let dur = Self::default_toast_dur(kind);
        self.toast_with(kind, msg.into(), dur, cx);
    }

    pub(crate) fn toast_after(
        &mut self,
        msg: String,
        dur: std::time::Duration,
        cx: &mut Context<Self>,
    ) {
        self.toast_with(ToastKind::Info, msg, dur, cx);
    }

    /// Upsert a keyed floating Toast (e.g. `"conn-test"`), updating an active test card in-place
    /// and starting its auto-dismiss countdown once `kind != ToastKind::Loading`.
    pub(crate) fn toast_upsert(
        &mut self,
        key: &str,
        kind: ToastKind,
        msg: impl Into<String>,
        steps: Vec<ToastStep>,
        cx: &mut Context<Self>,
    ) {
        let msg = msg.into();
        let dur = Self::default_toast_dur(kind);
        if let Some(t) = self
            .toasts
            .iter_mut()
            .find(|t| t.key.as_deref() == Some(key) && !t.closing)
        {
            t.kind = kind;
            t.msg = msg;
            t.steps = steps;
            t.dismiss_gen = t.dismiss_gen.wrapping_add(1);
            let (seq, dgen) = (t.seq, t.dismiss_gen);
            cx.notify();
            if kind != ToastKind::Loading {
                self.schedule_toast_dismiss(seq, dgen, dur, cx);
            }
            return;
        }
        self.toast_seq += 1;
        let seq = self.toast_seq;
        if self.toasts.len() >= 3 {
            if let Some(pos) = self
                .toasts
                .iter()
                .position(|t| t.kind != ToastKind::Error && t.kind != ToastKind::Loading)
            {
                self.toasts.remove(pos);
            } else {
                self.toasts.remove(0);
            }
        }
        self.toasts.push(ToastEntry {
            seq,
            key: Some(key.to_string()),
            kind,
            msg,
            steps,
            closing: false,
            paused: false,
            dismiss_gen: 1,
        });
        cx.notify();
        if kind != ToastKind::Loading {
            self.schedule_toast_dismiss(seq, 1, dur, cx);
        }
    }

    fn toast_with(
        &mut self,
        kind: ToastKind,
        msg: String,
        dur: std::time::Duration,
        cx: &mut Context<Self>,
    ) {
        self.toast_seq += 1;
        let seq = self.toast_seq;
        if self.toasts.len() >= 3 {
            if let Some(pos) = self
                .toasts
                .iter()
                .position(|t| t.kind != ToastKind::Error && t.kind != ToastKind::Loading)
            {
                self.toasts.remove(pos);
            } else {
                self.toasts.remove(0);
            }
        }
        self.toasts.push(ToastEntry {
            seq,
            key: None,
            kind,
            msg,
            steps: Vec::new(),
            closing: false,
            paused: false,
            dismiss_gen: 1,
        });
        cx.notify();
        if kind != ToastKind::Loading {
            self.schedule_toast_dismiss(seq, 1, dur, cx);
        }
    }

    fn schedule_toast_dismiss(
        &self,
        seq: u64,
        dgen: u64,
        dur: std::time::Duration,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let mut remaining = dur;
            let step = std::time::Duration::from_millis(200);
            while !remaining.is_zero() {
                cx.background_executor().timer(step.min(remaining)).await;
                let state = this
                    .update(cx, |r, _| {
                        r.toasts
                            .iter()
                            .find(|t| t.seq == seq && t.dismiss_gen == dgen)
                            .map(|t| t.paused)
                    })
                    .ok()
                    .flatten();
                match state {
                    None => return,
                    Some(true) => {}
                    Some(false) => remaining = remaining.saturating_sub(step),
                }
            }
            let reduced = motion::reduced();
            let matched = this
                .update(cx, |r, cx| {
                    if reduced {
                        let before = r.toasts.len();
                        r.toasts.retain(|t| !(t.seq == seq && t.dismiss_gen == dgen));
                        if r.toasts.len() != before {
                            cx.notify();
                        }
                        false
                    } else if let Some(t) = r
                        .toasts
                        .iter_mut()
                        .find(|t| t.seq == seq && t.dismiss_gen == dgen)
                    {
                        t.closing = true;
                        cx.notify();
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if !matched {
                return;
            }
            cx.background_executor()
                .timer(motion::ms(motion::TOAST_EXIT_MS))
                .await;
            let _ = this.update(cx, |r, cx| {
                r.toasts.retain(|t| !(t.seq == seq && t.dismiss_gen == dgen));
                cx.notify();
            });
        })
        .detach();
    }

    fn dismiss_toast(&mut self, seq: u64, cx: &mut Context<Self>) {
        self.toasts.retain(|t| t.seq != seq);
        cx.notify();
    }

    fn history_for(&mut self, key: &str) -> Arc<Mutex<History>> {
        if !config::get().suggest.local_history {
            return Arc::new(Mutex::new(History::new()));
        }
        self.histories
            .entry(key.to_string())
            .or_insert_with(|| {
                Arc::new(Mutex::new(History::open(
                    ssh_term_proto::suggest::history_path(&data_dir(), key),
                )))
            })
            .clone()
    }

    /// 右侧栏卡片是否已打开。
    pub(crate) fn dock_open_flag(&self, id: &str) -> bool {
        match id {
            "agent-hist-dock" => self.dock_agent_hist,
            "agent-changes-dock" => self.dock_agent_changes,
            "ai-dock" => self.dock_ai,
            "host-dock" => self.dock_host.is_some(),
            "snip-dock" => self.dock_snip,
            "hist-dock" => self.dock_hist,
            "dir-dock" => self.dock_dir,
            "mcp-dock" => self.dock_mcp,
            _ => false,
        }
    }

    /// 不带动画地关闭一张右侧栏卡片（只清状态，不移焦点）。
    fn close_dock_now(&mut self, id: &str) {
        match id {
            "agent-hist-dock" => self.dock_agent_hist = false,
            "agent-changes-dock" => self.dock_agent_changes = false,
            "ai-dock" => {
                self.dock_ai = false;
                chat_view::set_dock_open(false);
            }
            "host-dock" => self.dock_host = None,
            "snip-dock" => self.dock_snip = false,
            "hist-dock" => self.dock_hist = false,
            "dir-dock" => {
                self.dock_dir = false;
                self.dir_view = None;
            }
            "mcp-dock" => self.dock_mcp = false,
            _ => {}
        }
        self.dock_order.retain(|x| *x != id);
    }

    /// 右侧栏打开卡片的唯一登记入口（切换、主机工具、AI、「保存为常用命令」都经此）：
    /// 在调用方置好自己的打开标志后调用；记录打开顺序、展开该卡片，单卡片模式下关掉其余卡片，并保存到配置。
    pub(crate) fn open_dock_exclusive(&mut self, id: &'static str) {
        self.clean_docks_hidden = false;
        self.dock_min.remove(id);
        self.dock_order.retain(|x| *x != id);
        self.dock_order.push(id);
        if !config::get().sidebar.dock_multi {
            for other in panels::DOCK_IDS {
                if other != id && self.dock_open_flag(other) {
                    self.close_dock_now(other);
                }
            }
        }
        self.save_docks();
    }

    /// 切换到单卡片模式时只留最近打开的一张。
    fn collapse_docks_to_latest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(keep) = self
            .dock_order
            .iter()
            .rev()
            .copied()
            .find(|id| self.dock_open_flag(id))
        else {
            return;
        };
        for other in panels::DOCK_IDS {
            if other != keep && self.dock_open_flag(other) {
                self.close_dock_now(other);
            }
        }
        self.save_docks();
        self.focus_active(window, cx);
        cx.notify();
    }

    /// 把当前模块的右侧栏已打开卡片、折叠状态保存到配置（按模块隔离记忆）。
    pub(crate) fn save_docks(&mut self) {
        let tool_id = self.tool.id().to_string();
        let open: Vec<String> = self.dock_order.iter().map(|s| s.to_string()).collect();
        let mut min: Vec<String> = self
            .dock_min
            .iter()
            .filter(|id| self.dock_order.contains(id))
            .map(|s| s.to_string())
            .collect();
        min.sort();
        let sb = &config::get().sidebar;
        let same_map = sb.dock_open_by_tool.get(&tool_id) == Some(&open)
            && sb.dock_min_by_tool.get(&tool_id).cloned().unwrap_or_default() == min;
        let same_legacy = tool_id != "hosts" || (sb.dock_open == open && sb.dock_min == min);
        if !same_map || !same_legacy {
            let _ = config::update(|s| {
                s.sidebar.dock_open_by_tool.insert(tool_id.clone(), open.clone());
                if min.is_empty() {
                    s.sidebar.dock_min_by_tool.remove(&tool_id);
                } else {
                    s.sidebar.dock_min_by_tool.insert(tool_id.clone(), min.clone());
                }
                if tool_id == "hosts" {
                    s.sidebar.dock_open = open;
                    s.sidebar.dock_min = min;
                }
            });
        }
    }

    /// 拖动结束后保存两张卡片的分割比例。
    pub(crate) fn save_dock_split(&mut self) {
        let r = (self.dock_split * 1000.).round() / 1000.;
        if (config::get().sidebar.dock_split - r).abs() >= 0.002 {
            let _ = config::update(|s| s.sidebar.dock_split = r);
        }
    }

    /// 右侧栏卡片的开关；单卡片模式下打开新卡片会替换当前卡片。
    fn toggle_dock(&mut self, which: SideDock, window: &mut Window, cx: &mut Context<Self>) {
        if which == SideDock::Ai {
            if self.dock_ai {
                self.close_dock("ai-dock", window, cx);
            } else {
                self.open_chat(window, cx);
            }
            return;
        }
        if which == SideDock::History && self.tool == activity::Tool::Agents {
            self.toggle_agent_history_dock(window, cx);
            return;
        }
        let (flag, id) = if which == SideDock::Snippets {
            (self.dock_snip, "snip-dock")
        } else {
            (self.dock_hist, "hist-dock")
        };
        if flag {
            self.close_dock(id, window, cx);
            return;
        }
        if which == SideDock::Snippets {
            self.dock_snip = true
        } else {
            self.dock_hist = true
        }
        self.open_dock_exclusive(id);
        cx.notify();
    }
    pub(crate) fn toggle_agent_history_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dock_agent_hist {
            self.close_dock("agent-hist-dock", window, cx);
            return;
        }
        self.ensure_agent_hub_started(cx);
        self.dock_agent_hist = true;
        self.open_dock_exclusive("agent-hist-dock");
        cx.notify();
    }
    pub(crate) fn close_dock(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.dock_order.retain(|x| *x != id);
        self.save_docks();
        // closing the last card shrinks the whole column first, then removes it
        let left = panels::DOCK_IDS
            .iter()
            .any(|other| *other != id && self.dock_open_flag(other));
        if !left && !motion::reduced() {
            if let Some(r) = self.dock_reveal.as_mut() {
                if !r.expanding() {
                    return;
                }
                r.reverse();
            } else {
                self.dock_reveal = Some(motion::Reveal::closing());
            }
            self.dock_close_ids = self.dock_sets_present();
            let (token, dur) = {
                let r = self.dock_reveal.as_ref().unwrap();
                (r.t0, r.remaining_ms())
            };
            motion::hold(dur + 20);
            cx.notify();
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(motion::ms(dur + 30)).await;
                let _ = this.update_in(cx, |r, w, cx| {
                    if r.dock_reveal
                        .as_ref()
                        .is_some_and(|a| a.t0 == token && !a.expanding())
                    {
                        r.dock_reveal = None;
                        r.dock_shown = false;
                        r.dock_close_ids.clear();
                        r.dock_agent_hist = false;
                        r.dock_agent_changes = false;
                        r.dock_ai = false;
                        chat_view::set_dock_open(false);
                        r.dock_host = None;
                        r.dock_snip = false;
                        r.dock_hist = false;
                        r.dock_dir = false;
                        r.dock_mcp = false;
                        r.dir_view = None;
                        r.focus_active(w, cx);
                        cx.notify();
                    }
                });
            })
            .detach();
            return;
        }
        self.close_dock_now(id);
        self.focus_active(window, cx);
        cx.notify();
    }
    /// 创建并打开主机工具卡片（目标取当前焦点的 SSH 窗格，没有则为本机）。
    fn open_host_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tg = self
            .focused_pane(window, cx)
            .and_then(|p| match &p.read(cx).spec {
                Spec::Ssh(t) => Some(t.clone()),
                _ => None,
            })
            .or_else(|| self.active_context.remote().map(|rc| rc.ssh_target()));
        let (rt, pr) = (self.rt.handle().clone(), self.prompts.clone());
        let v = cx.new(|cx| host_tools_view::HostToolsView::new(tg, rt, pr, cx));
        self._subs.push(cx.subscribe_in(
            &v,
            window,
            |this, _, ev: &host_tools_view::HostToolsEvent, w, cx| match ev {
                host_tools_view::HostToolsEvent::Close => this.close_dock("host-dock", w, cx),
                host_tools_view::HostToolsEvent::OpenExtensionsSettings => {
                    this.close_dock("host-dock", w, cx);
                    this.open_settings(Cat::Extensions, w, cx);
                }
            },
        ));
        self.dock_host = Some(v);
        self.open_dock_exclusive("host-dock");
        cx.notify();
    }
    pub(crate) fn refresh_host_dock_for_context(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dock_host.is_none() {
            return;
        }
        let tg = self
            .focused_pane(window, cx)
            .and_then(|p| match &p.read(cx).spec {
                Spec::Ssh(t) => Some(t.clone()),
                _ => None,
            })
            .or_else(|| self.active_context.remote().map(|rc| rc.ssh_target()));
        let (rt, pr) = (self.rt.handle().clone(), self.prompts.clone());
        let v = cx.new(|cx| host_tools_view::HostToolsView::new(tg, rt, pr, cx));
        self._subs.push(cx.subscribe_in(
            &v,
            window,
            |this, _, ev: &host_tools_view::HostToolsEvent, w, cx| match ev {
                host_tools_view::HostToolsEvent::Close => this.close_dock("host-dock", w, cx),
                host_tools_view::HostToolsEvent::OpenExtensionsSettings => {
                    this.close_dock("host-dock", w, cx);
                    this.open_settings(Cat::Extensions, w, cx);
                }
            },
        ));
        self.dock_host = Some(v);
    }
    /// 为指定主机打开主机工具卡片（支持 WinRM / SSH 远程主机运维）。
    pub(crate) fn open_host_tools_for(
        &mut self,
        host_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((entry, tg)) = self
            .host_targets()
            .into_iter()
            .find(|(h, _)| h.name == host_name)
        else {
            self.toast(tf("sb.cannot_resolve", &[("name", &host_name)]), cx);
            return;
        };
        let (rt, pr) = (self.rt.handle().clone(), self.prompts.clone());
        let v = cx.new(|cx| {
            host_tools_view::HostToolsView::new_for_entry(Some(tg), Some(entry), rt, pr, cx)
        });
        self._subs.push(cx.subscribe_in(
            &v,
            window,
            |this, _, ev: &host_tools_view::HostToolsEvent, w, cx| match ev {
                host_tools_view::HostToolsEvent::Close => this.close_dock("host-dock", w, cx),
                host_tools_view::HostToolsEvent::OpenExtensionsSettings => {
                    this.close_dock("host-dock", w, cx);
                    this.open_settings(Cat::Extensions, w, cx);
                }
            },
        ));
        self.dock_host = Some(v);
        self.open_dock_exclusive("host-dock");
        cx.notify();
    }
    fn toggle_host_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dock_host.is_some() {
            self.close_dock("host-dock", window, cx);
            return;
        }
        self.open_host_dock(window, cx);
    }
    /// The shell pane whose directory card uses `key` (the tab's first leaf id).
    fn pane_for_dir(&self, key: u64, cx: &App) -> Option<Entity<TermView>> {
        for tab in &self.tabs {
            let leaves = tab.layout.leaves();
            if leaves.first().is_none_or(|p| p.entity_id().as_u64() != key) {
                continue;
            }
            let shells: Vec<_> = leaves
                .iter()
                .filter(|p| !p.read(cx).embedded())
                .cloned()
                .collect();
            if shells.is_empty() {
                return None;
            }
            if !tab.focused.read(cx).embedded() {
                return Some(tab.focused.clone());
            }
            return Some(shells[0].clone());
        }
        None
    }
    /// 活动标签里第一个窗格的 id；这个标签没有普通终端时返回 None。
    fn active_dir_key(&self, cx: &App) -> Option<u64> {
        let tab = self.tabs.get(self.active)?;
        let leaves = tab.layout.leaves();
        if !leaves.iter().any(|p| !p.read(cx).embedded()) {
            return None;
        }
        Some(leaves[0].entity_id().as_u64())
    }
    /// 目录卡片这一帧该看哪个终端。嵌入式窗格（SFTP / 数据库等）不进列表。
    pub(crate) fn dir_feed_now(&self, cx: &App) -> dir_view::DirFeed {
        let mut snaps = Vec::new();
        for tab in &self.tabs {
            if !self.tab_in_active_context(tab) {
                continue;
            }
            let leaves = tab.layout.leaves();
            if leaves.is_empty() {
                continue;
            }
            let shells: Vec<_> = leaves
                .iter()
                .filter(|p| !p.read(cx).embedded())
                .cloned()
                .collect();
            if shells.is_empty() {
                continue;
            }
            let key = leaves[0].entity_id().as_u64();
            let pane = if !tab.focused.read(cx).embedded() {
                tab.focused.clone()
            } else {
                shells[0].clone()
            };
            let v = pane.read(cx);
            let remote = matches!(v.spec, Spec::Ssh(_));
            let ssh = match &v.spec {
                Spec::Ssh(t) => Some(t.clone()),
                _ => None,
            };
            let cwd = v
                .shell_cwd()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    if let Some(rc) = self.active_context.remote() {
                        rc.capabilities.as_ref().and_then(|c| c.home_dir.clone())
                    } else if !remote {
                        Some(dir_view::local_home())
                    } else {
                        None
                    }
                });
            let label = tab
                .name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| v.shown_title().to_string());
            snaps.push(dir_view::DirSnap {
                key,
                label,
                remote,
                ssh,
                cwd,
            });
        }
        if snaps.is_empty() {
            if let Some(rc) = self.active_context.remote() {
                let cwd = rc
                    .capabilities
                    .as_ref()
                    .and_then(|c| c.home_dir.clone())
                    .or_else(|| Some("/".into()));
                snaps.push(dir_view::DirSnap {
                    key: 1,
                    label: rc.alias.clone(),
                    remote: true,
                    ssh: Some(rc.ssh_target()),
                    cwd,
                });
            }
        }
        dir_view::build_feed(&snaps, self.dir_pick, self.active_dir_key(cx))
    }
    fn open_dir_dock_silent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dir_pick = self.active_dir_key(cx);
        *self.dir_feed.borrow_mut() = self.dir_feed_now(cx);
        let (rt, pr, feed) = (
            self.rt.handle().clone(),
            self.prompts.clone(),
            self.dir_feed.clone(),
        );
        let v = cx.new(|cx| dir_view::DirView::new(rt, pr, feed, window, cx));
        self._subs.push(
            cx.subscribe_in(
                &v,
                window,
                |this, _, ev: &dir_view::DirEvent, _, cx| match ev {
                    dir_view::DirEvent::Pick(k) => {
                        this.dir_pick = Some(*k);
                        cx.notify();
                    }
                    dir_view::DirEvent::Cd { key, path } => {
                        if let Some(pane) = this.pane_for_dir(*key, cx) {
                            let path = path.clone();
                            pane.update(cx, |v, cx| v.cd_to(&path, cx));
                        }
                    }
                },
            ),
        );
        self.dir_view = Some(v);
        self.dock_dir = true;
    }
    fn open_dir_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_dir_dock_silent(window, cx);
        self.open_dock_exclusive("dir-dock");
        cx.notify();
    }
    fn toggle_dir_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dock_dir {
            self.close_dock("dir-dock", window, cx);
            return;
        }
        self.open_dir_dock(window, cx);
    }
    /// 启动时按当前模块配置恢复右侧栏卡片（单卡片模式只恢复最后一张），不播放滑入动画。
    fn restore_docks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_docks_for_tool(window, cx);
    }

    /// 切换模块或首次加载时，按当前模块的记忆状态同步右侧栏卡片（不串卡片、不播放误动画）。
    pub(crate) fn sync_docks_for_tool(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tool = self.tool;
        self.dock_tool_loaded = Some(tool);
        self.dock_reveal = None;
        self.dock_close_ids.clear();
        self.dock_tween.clear();
        for id in panels::DOCK_IDS {
            self.close_dock_now(id);
        }
        self.dock_min.clear();

        let sb = config::get().sidebar.clone();
        let (saved_open, saved_min) = sb.docks_for(tool.id(), tool.profile().default_dock);
        let mut ids: Vec<&'static str> = panels::DOCK_IDS
            .into_iter()
            .filter(|id| saved_open.iter().any(|x| x == id))
            .collect();
        ids.sort_by_key(|id| saved_open.iter().position(|x| x == id));
        if !sb.dock_multi && ids.len() > 1 {
            ids = vec![*ids.last().unwrap()];
        }
        for &id in &ids {
            match id {
                "agent-hist-dock" => {
                    self.ensure_agent_hub_started(cx);
                    self.dock_agent_hist = true;
                }
                "agent-changes-dock" => {
                    self.dock_agent_changes = true;
                }
                "host-dock" => {
                    let tg = self
                        .focused_pane(window, cx)
                        .and_then(|p| match &p.read(cx).spec {
                            Spec::Ssh(t) => Some(t.clone()),
                            _ => None,
                        })
                        .or_else(|| self.active_context.remote().map(|rc| rc.ssh_target()));
                    let (rt, pr) = (self.rt.handle().clone(), self.prompts.clone());
                    let v = cx.new(|cx| host_tools_view::HostToolsView::new(tg, rt, pr, cx));
                    self._subs.push(cx.subscribe_in(
                        &v,
                        window,
                        |this, _, ev: &host_tools_view::HostToolsEvent, w, cx| match ev {
                            host_tools_view::HostToolsEvent::Close => {
                                this.close_dock("host-dock", w, cx)
                            }
                            host_tools_view::HostToolsEvent::OpenExtensionsSettings => {
                                this.close_dock("host-dock", w, cx);
                                this.open_settings(Cat::Extensions, w, cx);
                            }
                        },
                    ));
                    self.dock_host = Some(v);
                }
                "ai-dock" => {
                    let v = self.ensure_chat(window, cx);
                    v.update(cx, |c, _| c.docked = true);
                    self.dock_ai = true;
                    chat_view::set_dock_open(true);
                }
                "snip-dock" => self.dock_snip = true,
                "hist-dock" => self.dock_hist = true,
                "dir-dock" => {
                    self.open_dir_dock_silent(window, cx);
                }
                "mcp-dock" => {
                    self.dock_mcp = true;
                    self.mcp_sync_token();
                }
                _ => {}
            }
            self.dock_order.push(id);
        }
        for &id in &ids {
            if saved_min.iter().any(|x| x == id) {
                self.dock_min.insert(id);
            }
        }
        self.dock_shown = !ids.is_empty();
        self.dock_seen = ids.iter().copied().collect();
    }
    fn open_pane(
        &mut self,
        spec: Spec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TermView> {
        self.open_pane_with(spec, PaneInit::default(), window, cx)
    }
    fn open_pane_with(
        &mut self,
        spec: Spec,
        pi: PaneInit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TermView> {
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut pi = pi;
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut reattached_daemon = false;
        // reattaching to a still-running daemon shell: the agent is alive, nothing to resume
        #[cfg(unix)]
        if config::get().session.local_daemon {
            if let Some(id) = &pi.daemon_id {
                if ssh_term_proto::daemon::list(&ssh_term_proto::daemon::socket_path(&data_dir()))
                    .is_ok_and(|l| l.iter().any(|i| &i.id == id && i.alive))
                {
                    reattached_daemon = true;
                    pi.resume = None;
                }
            }
        }
        let v = self.open_pane_inner(spec, &pi, window, cx);
        self._subs.push(cx.subscribe_in(
            &v,
            window,
            |this, pane, ev: &termview::TermEvent, w, cx| {
                match ev {
                    termview::TermEvent::Focused => {
                        for tab in &mut this.tabs {
                            if tab
                                .layout
                                .leaves()
                                .iter()
                                .any(|p| p.entity_id() == pane.entity_id())
                            {
                                if tab.focused.entity_id() != pane.entity_id() {
                                    tab.set_focused(pane.clone());
                                }
                                cx.notify();
                                break;
                            }
                        }
                        return;
                    }
                    termview::TermEvent::AgentRefresh => {
                        this.sync_live_agent_sessions(cx);
                        this.refresh_active_pane_sessions(cx);
                        this.maybe_auto_refresh_agent_history(false, cx);
                        this.refresh_focused_pane_tasks(false, cx);
                        cx.notify();
                        return;
                    }
                    termview::TermEvent::AgentContextChange => {
                        this.sync_live_agent_sessions(cx);
                        this.refresh_active_pane_sessions(cx);
                        this.maybe_auto_refresh_agent_history(true, cx);
                        cx.notify();
                        return;
                    }
                    termview::TermEvent::Agent(name, st) => {
                        this.sync_live_agent_sessions(cx);
                        if matches!(
                            st,
                            AgentState::Working
                                | AgentState::Done
                                | AgentState::Idle
                                | AgentState::Blocked
                        ) {
                            this.refresh_active_pane_sessions(cx);
                            this.maybe_auto_refresh_agent_history(true, cx);
                        }
                        this.check_pane_waiters(cx);
                        cx.notify();
                        if !config::get().agents.notify_state {
                            return;
                        }
                        // blocked is already covered by approval / agent_blocked; announce done/idle and blocked
                        let key = match st {
                            AgentState::Blocked => "main.notify_agent_blocked",
                            AgentState::Done => "main.notify_agent_done",
                            AgentState::Idle => "main.notify_agent_idle",
                            _ => return,
                        };
                        if this.pane_visible_focused(pane, w, cx) {
                            return;
                        }
                        this.notify_kind(
                            &tf(key, &[("agent", name)]),
                            *st == AgentState::Blocked,
                            cx,
                        );
                        return;
                    }
                    termview::TermEvent::LongDone(cmd, secs, code) => {
                        if this.pane_visible_focused(pane, w, cx) && w.is_window_active() {
                            return;
                        }
                        let short: String = cmd.chars().take(60).collect();
                        this.notify_kind(
                            &tf(
                                "main.notify_long_done",
                                &[
                                    ("cmd", &short),
                                    ("secs", &secs.to_string()),
                                    ("code", &code.to_string()),
                                ],
                            ),
                            false,
                            cx,
                        );
                        return;
                    }
                    termview::TermEvent::Audit(kind, detail) => {
                        this.log(kind, detail);
                        return;
                    }
                    termview::TermEvent::Keyword(title, line) => {
                        let line = ssh_term_proto::ai::redact(line).0;
                        this.log("notify.keyword", format!("rule={title:?} line={line:?}"));
                        this.notify_kind(&format!("{title}: {line}"), false, cx);
                        this.toast(format!("🔔 {title}: {line}"), cx);
                        return;
                    }
                    termview::TermEvent::CtxEditor(path) => {
                        let target = match &pane.read(cx).spec {
                            Spec::Ssh(t) => t.clone(),
                            Spec::Local => return,
                        };
                        this.open_sftp_tab(Some(target), None, Some(path.clone()), w, cx);
                        return;
                    }
                    termview::TermEvent::CtxCdTab(dir) => {
                        let spec = pane.read(cx).spec.clone();
                        this.new_tab(spec, w, cx);
                        if let Some(p) = this.tabs.get(this.active).map(|t| t.focused.clone()) {
                            Self::insert_when_ready(
                                p,
                                format!("cd -- {}", ssh_term_proto::ctxmenu::quote_path(dir)),
                                cx,
                            );
                        }
                        return;
                    }
                    termview::TermEvent::CtxOpenTool(id, text) => {
                        let (id, text) = (id.clone(), text.clone());
                        this.tool = activity::Tool::Tools;
                        this.open_tool(&id, Some(text), w, cx);
                        return;
                    }
                    termview::TermEvent::CtxAiExplain(text) => {
                        this.log(
                            "ai.explain_selection",
                            format!("chars={}", text.chars().count()),
                        );
                        let chat = this.open_chat(w, cx);
                        let text = text.clone();
                        chat.update(cx, |c, cx| c.explain_text(text, cx));
                        return;
                    }
                    termview::TermEvent::CtxUseAi => {
                        let chat = this.open_chat(w, cx);
                        let src = pane.downgrade();
                        chat.update(cx, |c, cx| {
                            c.use_terminal(src);
                            cx.notify();
                        });
                        this.toast(t("cm.ai_context_set").to_string(), cx);
                        return;
                    }
                    termview::TermEvent::Copied => {
                        this.toast_after(
                            t("term.copied").to_string(),
                            std::time::Duration::from_secs(2),
                            cx,
                        );
                        return;
                    }
                    termview::TermEvent::Toast(msg) => {
                        this.toast(msg.clone(), cx);
                        return;
                    }
                    termview::TermEvent::RetryConnect => {
                        let spec = match &pane.read(cx).spec {
                            Spec::Ssh(t) => this.refresh_ssh_spec(t),
                            other => other.clone(),
                        };
                        this.reconnect_pane_with_spec(pane, spec, w, cx);
                        return;
                    }
                    termview::TermEvent::EditHost => {
                        if let Spec::Ssh(t) = &pane.read(cx).spec {
                            let lbl = t.label();
                            let all = this.host_targets();
                            let name = all
                                .iter()
                                .find(|(_, x)| x.label() == lbl)
                                .or_else(|| {
                                    all.iter()
                                        .find(|(_, x)| x.host == t.host && x.port == t.port)
                                })
                                .map(|(h, _)| h.clone());
                            this.open_host_dialog_for_pane(
                                name,
                                None,
                                Some(pane.downgrade()),
                                w,
                                cx,
                            );
                        }
                        return;
                    }
                    termview::TermEvent::Explain => {}
                    termview::TermEvent::RefreshDb(k) => {
                        this.db_refresh(k, cx);
                    }
                    termview::TermEvent::OpenPromptSettings => {
                        this.open_settings(Cat::Terminal, w, cx);
                        return;
                    }
                    termview::TermEvent::UploadDrop {
                        target,
                        dest_dir,
                        paths,
                    } => {
                        this.upload_dropped_files(target.clone(), dest_dir.clone(), paths.clone(), cx);
                        return;
                    }
                }
                let fc = pane.update(cx, |p, cx| {
                    let f = p.failure_context();
                    p.failed = None;
                    cx.notify();
                    f
                });
                if let Some((cmd, code, out, host)) = fc {
                    this.log("ai.explain", format!("{cmd:?} exit={code}"));
                    let chat = this.open_chat(w, cx);
                    chat.update(cx, |c, cx| c.explain(cmd, code, out, host, cx));
                }
            },
        ));
        let parsed_legacy = pi
            .resume
            .as_deref()
            .and_then(ssh_term_proto::agent_resume::parse_resume_command);
        let saved_agent = pi.agent_session.clone();
        v.update(cx, |v, _| {
            v.resume_offer = pi.resume.clone();
            v.reattached_daemon = reattached_daemon;
            if v.daemon_id.is_none() {
                v.daemon_id = pi.daemon_id.clone();
            }
            let aid = saved_agent
                .as_ref()
                .and_then(|s| s.agent_id.clone())
                .or_else(|| parsed_legacy.as_ref().map(|(a, _)| a.clone()));
            let sid = saved_agent
                .as_ref()
                .and_then(|s| s.session_id.clone())
                .or_else(|| {
                    parsed_legacy
                        .as_ref()
                        .and_then(|(_, r)| r.as_ref().map(|x| x.value.clone()))
                });
            let tp = saved_agent
                .as_ref()
                .and_then(|s| s.transcript_path.clone());
            if let Some(sid) = sid.filter(|s| !s.trim().is_empty()) {
                v.agent_session_id = Some(sid);
            }
            if let Some(tp) = tp.filter(|s| !s.trim().is_empty()) {
                v.agent_transcript_path = Some(tp);
            }
            if let Some(ref sa) = saved_agent {
                v.auto_title = sa.auto_title;
            }
            if let Some(aid) = aid.filter(|s| !s.trim().is_empty()) {
                let norm = agent::normalize_id(&aid);
                v.last_agent = Some(agent::display_name(&norm).to_string());
                if reattached_daemon {
                    v.set_launched_agent(&norm);
                }
            }
        });
        v
    }
    fn open_pane_inner(
        &mut self,
        spec: Spec,
        pi: &PaneInit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TermView> {
        let init = pi
            .init_size
            .filter(|s| s.cols >= 10 && s.rows >= 3)
            .unwrap_or(Size { cols: 80, rows: 24 });
        let h = self.history_for(&spec.history_key());
        let m = self.manifests.clone();
        let pid = pi
            .pane_id
            .clone()
            .unwrap_or_else(ssh_term_proto::session_store::uuid_like);
        match spec {
            Spec::Local => {
                let shell = config::get().terminal.shell.clone();
                let title = tf("main.local_title", &[("shell", &shell_display_name())]);
                // Missing directory (deleted since quit, or a bare folder name from a title): default home.
                let spawn_at = pi
                    .cwd
                    .as_deref()
                    .and_then(ssh_term_proto::session_store::restore_local_dir_fs);
                let extra_env: Vec<(String, String)> = if pi.agent_workbench {
                    let existing = std::env::var("OPENCODE_CLI_CONFIG_CONTENT").ok();
                    vec![(
                        "OPENCODE_CLI_CONFIG_CONTENT".into(),
                        agent::opencode_cli_config_disable_tabs(existing.as_deref()),
                    )]
                } else {
                    Vec::new()
                };
                #[cfg(unix)]
                if config::get().session.local_daemon {
                    let id = pi
                        .daemon_id
                        .clone()
                        .unwrap_or_else(ssh_term_proto::session_store::uuid_like);
                    let sock = ssh_term_proto::daemon::socket_path(&data_dir());
                    let exe = std::env::current_exe()
                        .ok()
                        .and_then(|e| {
                            e.parent().map(|d| {
                                d.join(format!("shellax-cli{}", std::env::consts::EXE_SUFFIX))
                            })
                        })
                        .unwrap_or_else(|| "shellax-cli".into());
                    match ssh_term_proto::daemon::ensure(&sock, &exe).and_then(|_| {
                        ssh_term_proto::daemon::attach_with_pane_env(
                            &sock,
                            &id,
                            init,
                            &shell,
                            spawn_at.as_deref().unwrap_or(""),
                            Some(pid.as_str()),
                            &extra_env,
                        )
                    }) {
                        Ok(sess) => {
                            let title = format!("{title} · {}", t("main.daemon_tag"));
                            let v = cx.new(|cx| {
                                TermView::new(&title, Spec::Local, Ok(sess), h, m, window, cx)
                            });
                            v.update(cx, |v, _| {
                                v.daemon_id = Some(id);
                                v.pane_id = pid;
                                v.initial_cwd = spawn_at.clone().or_else(|| pi.cwd.clone());
                            });
                            return v;
                        }
                        Err(e) => {
                            self.toast(tf("main.daemon_failed", &[("e", &format!("{e:#}"))]), cx)
                        }
                    }
                }
                let sess = local::spawn_local_with_pane_env(
                    init,
                    (!shell.is_empty()).then_some(shell.as_str()),
                    spawn_at.as_deref().map(std::path::Path::new),
                    Some(pid.as_str()),
                    &extra_env,
                );
                let v = cx.new(|cx| TermView::new(&title, Spec::Local, sess, h, m, window, cx));
                v.update(cx, |v, _| {
                    v.pane_id = pid;
                    v.initial_cwd = spawn_at.clone().or_else(|| pi.cwd.clone());
                });
                v
            }
            Spec::Ssh(mut t) => {
                if config::get().session.persistent == "tmux" && t.tmux.is_none() {
                    t.tmux = Some(ssh_term_proto::session_store::new_session_name());
                }
                t.pane_id = Some(pid.clone());
                // tab title: the saved host's name (alias), not user@host:port
                let lbl = t.label();
                let all_ht = self.host_targets();
                let matched_entry = all_ht
                    .iter()
                    .find(|(_, x)| x.label() == lbl)
                    .or_else(|| {
                        all_ht
                            .iter()
                            .find(|(_, x)| x.host == t.host && x.port == t.port)
                    })
                    .map(|(h, _)| h.clone());
                if let Some(entry) = matched_entry
                    .as_ref()
                    .filter(|h| h.credential_id.as_deref().is_some_and(|s| !s.trim().is_empty()))
                {
                    let tpls = ssh_term_proto::credentials::load_templates();
                    ssh_term_proto::credentials::apply_credentials_to_target(
                        entry,
                        &mut t,
                        &tpls,
                        ssh::SECRETS.get(),
                    );
                }
                let shown = matched_entry
                    .map(|h| h.name)
                    .unwrap_or_else(|| t.host.clone());
                let title = match &t.tmux {
                    Some(n) => format!("{shown} · tmux:{n}"),
                    None => shown,
                };
                self.log(
                    "ssh.connect",
                    format!("{} (known_hosts: {})", t.label(), t.known_hosts.display()),
                );
                let s = ssh::spawn_ssh(self.rt.handle(), t.clone(), init, self.prompts.clone());
                let pv = self.port_view(window, cx);
                pv.update(cx, |v, cx| v.auto_start(&t, cx));
                let v = cx.new(|cx| TermView::new(&title, Spec::Ssh(t), Ok(s), h, m, window, cx));
                v.update(cx, |v, _| v.pane_id = pid);
                v
            }
        }
    }
    /// Proxy was requested and Settings has no usable address. Toast, and optionally open the proxy page.
    /// Returns true when the caller should not open the connection.
    fn block_proxy(
        &mut self,
        spec: &Spec,
        open_settings: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Spec::Ssh(t) = spec else { return false };
        let Some(msg) = t.proxy_block_message() else {
            return false;
        };
        self.toast(msg, cx);
        if open_settings {
            self.open_settings(Cat::Proxy, window, cx);
        }
        true
    }
    fn new_tab(&mut self, spec: Spec, window: &mut Window, cx: &mut Context<Self>) {
        let spec = match spec {
            Spec::Local => {
                if let Some(rc) = self.active_context.remote() {
                    Spec::Ssh(rc.ssh_target())
                } else {
                    Spec::Local
                }
            }
            other => other,
        };
        if self.block_proxy(&spec, true, window, cx) {
            return;
        }
        let pane = self.open_pane(spec, window, cx);
        let fh = pane.read(cx).focus.clone();
        self.tabs.push(Tab {
            layout: Node::Leaf(pane.clone()),
            focused: pane,
            name: None,
            task: None,
            zoomed: None,
            context_peer: self.active_context.peer_id().map(String::from),
        });
        self.active = self.tabs.len() - 1;
        // A new terminal tab comes to the front, but the settings tab stays open behind it.
        self.leave_settings();
        self.overlay = Overlay::None;
        window.focus(&fh, cx);
        cx.notify();
    }
    fn focused_pane(&self, window: &Window, cx: &App) -> Option<Entity<TermView>> {
        let tab = self.tabs.get(self.active)?;
        tab.layout
            .leaves()
            .into_iter()
            .find(|p| p.read(cx).focus.is_focused(window))
            .or_else(|| Some(tab.focused.clone()))
    }
    /// SSH target of the focused tab, else of any SSH tab, else the env default target.
    pub(crate) fn ssh_target_for_tools(&self, cx: &App) -> Option<SshTarget> {
        if let Some(rc) = self.active_context.remote() {
            return Some(rc.ssh_target());
        }
        let of = |v: &Entity<TermView>| match &v.read(cx).spec {
            Spec::Ssh(t) => Some(t.clone()),
            _ => None,
        };
        self.tabs
            .get(self.active)
            .and_then(|t| of(&t.focused))
            .or_else(|| {
                self.tabs
                    .iter()
                    .flat_map(|t| t.layout.leaves())
                    .find_map(|v| of(&v))
            })
            .or_else(|| self.default_target.clone())
    }
    fn ensure_chat(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<chat_view::ChatView> {
        match &self.chat_view {
            Some(v) => v.clone(),
            None => {
                let backend = self.mcp.backend.clone();
                let v = cx.new(|cx| chat_view::ChatView::new(backend, window, cx));
                self._subs.push(cx.subscribe_in(
                    &v,
                    window,
                    |this, _, ev: &chat_view::ChatEvent, w, cx| match ev {
                        chat_view::ChatEvent::Close => this.close_dock("ai-dock", w, cx),
                        chat_view::ChatEvent::Insert(cmd) => {
                            // AI output is only inserted, never executed (the user runs it)
                            match this.ai_target(cx) {
                                ai_ctx::Target::Db(d) => {
                                    if let Some(d) = d.upgrade() {
                                        let cmd = cmd.clone();
                                        d.update(cx, |v, cx| v.insert_text(&cmd, w, cx));
                                    }
                                }
                                ai_ctx::Target::Redis(k) => {
                                    if let Some(k) = k.upgrade() {
                                        let cmd = cmd.clone();
                                        k.update(cx, |v, cx| v.insert_console(&cmd, false, w, cx));
                                    }
                                }
                                ai_ctx::Target::Docker(_) | ai_ctx::Target::Other => {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        cmd.clone(),
                                    ));
                                    this.toast(t("aictx.copied").to_string(), cx);
                                }
                                ai_ctx::Target::Terminal => {
                                    if let Some(p) =
                                        this.tabs.get(this.active).map(|t| t.focused.clone())
                                    {
                                        let cmd = cmd.clone();
                                        p.update(cx, |t, cx| t.ai_insert_text(cmd, cx));
                                    }
                                }
                            }
                            this.log("ai.chat.insert", cmd);
                        }
                    },
                ));
                self.chat_view = Some(v.clone());
                v
            }
        }
    }

    pub(crate) fn open_chat(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<chat_view::ChatView> {
        let src = self.focused_pane(window, cx).map(|p| p.downgrade());
        let v = self.ensure_chat(window, cx);
        v.update(cx, |c, cx| {
            c.docked = true;
            if src.is_some() {
                c.source = src;
            }
            c.focus(window, cx);
        });
        self.dock_ai = true;
        chat_view::set_dock_open(true);
        self.open_dock_exclusive("ai-dock");
        cx.notify();
        v
    }
    pub(crate) fn port_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<port_view::PortView> {
        if let Some(v) = &self.port_view {
            return v.clone();
        }
        let (rt, pr) = (self.rt.handle().clone(), self.prompts.clone());
        let v = cx.new(|cx| port_view::PortView::new(rt, pr, window, cx));
        self._subs.push(cx.subscribe_in(
            &v,
            window,
            |this, _, ev: &port_view::PortToast, _w, cx| {
                let port_view::PortToast::Toast(kind, msg) = ev;
                this.toast_kind(*kind, msg.clone(), cx);
            },
        ));
        self.port_view = Some(v.clone());
        v
    }
    /// Open an ssh:// or sftp:// link: a configured host when one matches (keeps its auth,
    /// jump host and production flag), else an ad-hoc target. Host keys are verified as usual.
    pub(crate) fn open_local_dir(&mut self, dir: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_context.is_remote() {
            self.switch_context(crate::remote_ctx::TargetContext::Local, window, cx);
        }
        self.tool = activity::Tool::Hosts;
        let _ = config::update(|s| s.sidebar.tool = activity::Tool::Hosts.id().into());
        let pane = self.open_pane_with(
            Spec::Local,
            PaneInit {
                cwd: Some(dir.to_string()),
                ..Default::default()
            },
            window,
            cx,
        );
        let fh = pane.read(cx).focus.clone();
        self.tabs.push(Tab {
            layout: Node::Leaf(pane.clone()),
            focused: pane,
            name: None,
            task: None,
            zoomed: None,
            context_peer: None,
        });
        self.active = self.tabs.len() - 1;
        self.leave_settings();
        self.overlay = Overlay::None;
        window.focus(&fh, cx);
        cx.notify();
    }

    pub(crate) fn open_link(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let l = match ssh_term_proto::link::parse(url) {
            Ok(l) => l,
            Err(e) => return self.toast(e, cx),
        };
        if l.dropped_password {
            self.toast(t("main.link_password_dropped").to_string(), cx);
        }
        let s = config::get();
        let all = s.all_hosts();
        let found = all
            .iter()
            .find(|e| {
                (e.name == l.host || e.host == l.host)
                    && l.user.as_ref().is_none_or(|u| e.user.as_ref() == Some(u))
                    && l.port.is_none_or(|p| e.port.unwrap_or(22) == p)
            })
            .cloned();
        let entry = found.unwrap_or_else(|| HostEntry {
            name: format!(
                "{}{}{}",
                l.user.as_ref().map(|u| format!("{u}@")).unwrap_or_default(),
                l.host,
                l.port.map(|p| format!(":{p}")).unwrap_or_default()
            ),
            host: l.host.clone(),
            port: l.port,
            user: l.user.clone(),
            source: "link",
            ..Default::default()
        });
        let target = hosts::resolve(&entry, &s.known_hosts_path(), &all, &s.ssh_opts());
        self.log(
            "link.open",
            format!(
                "kind={:?} host={} user={} configured={}",
                l.kind,
                target.host,
                target.user,
                entry.source != "link"
            ),
        );
        match l.kind {
            ssh_term_proto::link::Kind::Ssh => self.new_tab(Spec::Ssh(target), window, cx),
            ssh_term_proto::link::Kind::Sftp => {
                self.open_sftp_tab(Some(target), l.path.clone(), None, window, cx);
            }
            ssh_term_proto::link::Kind::ShellaxRemote => {
                self.tool = activity::Tool::Remote;
                self.import_shellax_uri(url, window, cx);
            }
        }
        cx.notify();
    }
    fn on_sftp_event(
        &mut self,
        v: &Entity<sftp_view::SftpView>,
        ev: &sftp_view::SftpEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            sftp_view::SftpEvent::Pane(act) => self.sftp_pane_act(v, *act, w, cx),
            sftp_view::SftpEvent::Retitle => {
                let title: SharedString = v.read(cx).title().into();
                for tab in &self.tabs {
                    for p in tab.layout.leaves() {
                        if p.read(cx).sftp.as_ref() == Some(v) {
                            p.update(cx, |p, cx| {
                                p.title = title.clone();
                                cx.notify()
                            });
                        }
                    }
                }
                self.save_layout(cx);
                cx.notify();
            }
            sftp_view::SftpEvent::Insert { target, command } => {
                let target = target.clone();
                let pane = self.pane_for(target, w, cx);
                Self::insert_when_ready(pane, command.clone(), cx);
            }
            sftp_view::SftpEvent::CdTab { target, dir } => {
                let spec = match target {
                    Some(t) => Spec::Ssh(t.clone()),
                    None => Spec::Local,
                };
                self.new_tab(spec, w, cx);
                if let Some(p) = self.tabs.get(self.active).map(|t| t.focused.clone()) {
                    Self::insert_when_ready(
                        p,
                        format!("cd -- {}", ssh_term_proto::ctxmenu::quote_path(dir)),
                        cx,
                    );
                }
            }
        }
    }
    /// Split or close the terminal pane that is showing this SFTP view.
    fn sftp_pane_act(
        &mut self,
        v: &Entity<sftp_view::SftpView>,
        act: sftp_view::DirAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let found = self.tabs.iter().enumerate().find_map(|(ti, t)| {
            t.layout
                .leaves()
                .into_iter()
                .find(|p| p.read(cx).sftp.as_ref() == Some(v))
                .map(|p| (ti, p))
        });
        let Some((ti, p)) = found else { return };
        self.active = ti;
        self.leave_settings();
        self.tabs[ti].set_focused(p.clone());
        let fh = p.read(cx).focus.clone();
        window.focus(&fh, cx);
        match act {
            sftp_view::DirAction::Right => self.split(Some(Dir::Vertical), window, cx),
            sftp_view::DirAction::Down => self.split(Some(Dir::Horizontal), window, cx),
            sftp_view::DirAction::Close => self.close_pane(window, cx),
        }
    }
    /// The session for a host (PRD 5.20): focused pane if it matches, else any pane on that host
    /// (its tab is activated), else a new tab.
    fn pane_for(
        &mut self,
        target: Option<SshTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TermView> {
        let want = |v: &TermView| {
            !v.embedded()
                && match (&v.spec, &target) {
                    (Spec::Local, None) => true,
                    (Spec::Ssh(t), Some(r)) => t.pool_key() == r.pool_key(),
                    _ => false,
                }
        };
        if let Some(tab) = self.tabs.get(self.active) {
            if want(tab.focused.read(cx)) {
                let p = tab.focused.clone();
                let fh = p.read(cx).focus.clone();
                window.focus(&fh, cx);
                return p;
            }
        }
        let found = self.tabs.iter().enumerate().find_map(|(ti, tab)| {
            tab.layout
                .leaves()
                .into_iter()
                .find(|p| want(p.read(cx)))
                .map(|p| (ti, p))
        });
        if let Some((ti, p)) = found {
            self.active = ti;
            self.leave_settings();
            self.tabs[ti].set_focused(p.clone());
            let fh = p.read(cx).focus.clone();
            window.focus(&fh, cx);
            cx.notify();
            return p;
        }
        self.new_tab(
            match target {
                Some(t) => Spec::Ssh(t),
                None => Spec::Local,
            },
            window,
            cx,
        );
        self.tabs[self.active].focused.clone()
    }
    /// Insert a command (no Enter) once the pane's shell is up.
    fn insert_when_ready(pane: Entity<TermView>, cmd: String, cx: &mut Context<Self>) {
        cx.spawn(async move |_, cx| {
            let mut waited = false;
            for _ in 0..150 {
                let ready = pane.update(cx, |v, _| {
                    v.session
                        .as_ref()
                        .is_some_and(|s| s.connected.load(std::sync::atomic::Ordering::Relaxed))
                });
                if ready {
                    if waited {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(600))
                            .await;
                    }
                    pane.update(cx, |v, cx| v.insert_command(&cmd, cx));
                    return;
                }
                waited = true;
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
            }
        })
        .detach();
    }
    /// Traffic lights for the main window; close goes through the normal quit confirmation.
    fn lights(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let me = cx.entity().downgrade();
        chrome::traffic_lights("lights", window, move |w, cx| {
            let _ = me.update(cx, |r, cx| {
                if r.should_close(w, cx) {
                    w.remove_window();
                    cx.quit();
                }
            });
        })
    }
    // ---- SFTP tabs
    fn new_sftp_view(
        &mut self,
        t: Option<SshTarget>,
        remote: Option<String>,
        local: Option<String>,
        panes: Vec<ssh_term_proto::session_store::SftpSide>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<sftp_view::SftpView> {
        let (rt, pr) = (self.rt.handle().clone(), self.prompts.clone());
        let v = cx.new(|cx| {
            let mut v = sftp_view::SftpView::new_deferred(t, rt, pr, window, cx);
            v.set_initial_dir(remote);
            if let Some(l) = &local {
                v.set_local_dir(l);
            }
            if !panes.is_empty() {
                v.restore(&panes, cx);
            }
            v.start(cx);
            v
        });
        self._subs
            .push(cx.subscribe_in(&v, window, Self::on_sftp_event));
        v
    }
    /// Wrap an SFTP view in a layout leaf (tab / split).
    fn sftp_pane(
        &mut self,
        v: Entity<sftp_view::SftpView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TermView> {
        let key = match v.read(cx).target() {
            Some(t) => Spec::Ssh(t),
            None => Spec::Local,
        }
        .history_key();
        let (h, m) = (self.history_for(&key), self.manifests.clone());
        cx.new(|cx| TermView::new_sftp(v, h, m, window, cx))
    }
    /// After restore: an SFTP leaf saved with follow=on follows the first terminal in its tab.
    fn relink_follow(&self, layout: &Node<Entity<TermView>>, cx: &mut Context<Self>) {
        let leaves = layout.leaves();
        let Some(term) = leaves.iter().find(|p| !p.read(cx).embedded()).cloned() else {
            return;
        };
        let local = matches!(term.read(cx).spec, Spec::Local);
        for p in &leaves {
            if let Some(sv) = p.read(cx).sftp.clone() {
                let on = sv.read(cx).follow.on;
                sv.update(cx, |v, cx| {
                    v.set_follow_source(Some((term.downgrade(), local)), on, cx)
                });
            }
        }
    }
    /// Open SFTP as its own tab for `target` (default: focused / any SSH host). `dir` is the
    /// remote directory to open first, `edit` a remote file to open in the built-in editor.
    fn open_sftp_tab(
        &mut self,
        target: Option<SshTarget>,
        dir: Option<String>,
        edit: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // no host: both panes show the remote host list
        let mut t = target.or_else(|| self.ssh_target_for_tools(cx));
        if let Some(tg) = t.as_mut() {
            let lbl = tg.label();
            let matched = self
                .host_targets()
                .into_iter()
                .find(|(_, x)| x.label() == lbl)
                .or_else(|| {
                    self.host_targets()
                        .into_iter()
                        .find(|(_, x)| x.host == tg.host && x.port == tg.port)
                })
                .map(|(h, _)| h);
            if let Some(entry) = matched
                .as_ref()
                .filter(|h| h.credential_id.as_deref().is_some_and(|s| !s.trim().is_empty()))
            {
                let tpls = ssh_term_proto::credentials::load_templates();
                ssh_term_proto::credentials::apply_credentials_to_target(
                    entry,
                    tg,
                    &tpls,
                    ssh::SECRETS.get(),
                );
            }
        }
        if let Some(t) = &t {
            if self.block_proxy(&Spec::Ssh(t.clone()), true, window, cx) {
                return;
            }
        }
        self.log(
            "sftp.open",
            format!(
                "host={}",
                t.as_ref().map(|t| t.label()).unwrap_or_else(|| "-".into())
            ),
        );
        let v = self.new_sftp_view(t, dir, None, vec![], window, cx);
        if let Some(p) = edit {
            v.update(cx, |v, cx| v.edit_path(p, cx));
        }
        let pane = self.sftp_pane(v, window, cx);
        let fh = pane.read(cx).focus.clone();
        self.tabs.push(Tab {
            layout: Node::Leaf(pane.clone()),
            focused: pane,
            name: None,
            task: None,
            zoomed: None,
            context_peer: self.active_context.peer_id().map(String::from),
        });
        self.active = self.tabs.len() - 1;
        self.leave_settings();
        self.overlay = Overlay::None;
        window.focus(&fh, cx);
        cx.notify();
    }
    fn split(&mut self, dir: Option<Dir>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.focused_pane(window, cx) else {
            return self.new_tab(Spec::Local, window, cx);
        };
        let (spec, sz, ws, cwd) = {
            let v = target.read(cx);
            (
                v.spec.clone(),
                v.session.as_ref().map(|s| s.size()),
                v.ws,
                v.shell_cwd(),
            )
        };
        if self.block_proxy(&spec, true, window, cx) {
            return;
        }
        let dir = dir
            .or_else(|| sz.and_then(|s| auto_direction(s.rows, s.cols)))
            .unwrap_or(Dir::Vertical);
        let pane = self.open_pane_with(
            spec,
            PaneInit {
                cwd,
                agent_workbench: ws == Some(activity::Tool::Agents),
                ..Default::default()
            },
            window,
            cx,
        );
        if let Some(ws) = ws {
            pane.update(cx, |p, _| p.ws = Some(ws));
        }
        let fh = pane.read(cx).focus.clone();
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.layout.split(&target, pane.clone(), dir);
            tab.zoomed = None;
            tab.focused = pane;
        }
        window.focus(&fh, cx);
        cx.notify();
    }
    /// Agent quick launch: split the focused pane (same host) and start the configured agent in it.
    pub(crate) fn launch_agent(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(q) = config::get()
            .agents
            .quick_launch
            .get(idx)
            .cloned()
            .filter(|q| !q.command.trim().is_empty())
        else {
            return self.toast(t("ui.launch_agent_none").to_string(), cx);
        };
        self.split(None, window, cx);
        let Some(pane) = self.tabs.get(self.active).map(|t| t.focused.clone()) else {
            return;
        };
        let host = pane.read(cx).audit_host();
        self.log(
            "agent.launch",
            format!("name={:?} command={:?} host={host}", q.name, q.command),
        );
        let cmd = q.command.trim().replace(['\r', '\n'], " ");
        cx.spawn(async move |_, cx| {
            for _ in 0..100 {
                let ready = pane.update(cx, |v, _| v.session.clone());
                if let Some(s) = ready {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(400))
                        .await;
                    s.write(format!("{cmd}\r").into_bytes());
                    return;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
            }
        })
        .detach();
    }

    // ---- broadcast input (P2)
    fn toggle_broadcast(&mut self, confirmed: bool, cx: &mut Context<Self>) {
        use ssh_term_proto::broadcast::{start, Start, Target};
        if termview::broadcast_count() > 0 && !confirmed {
            termview::set_broadcast(&[]);
            self.log("broadcast.stop", "user");
            self.toast(t("bc.stopped").into(), cx);
            self.refresh_all(cx);
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let panes: Vec<_> = tab
            .layout
            .leaves()
            .into_iter()
            .filter_map(|v| {
                let r = v.read(cx);
                r.session
                    .clone()
                    .map(|s| (s, r.spec.clone(), r.audit_host()))
            })
            .collect();
        let targets: Vec<Target> = panes
            .iter()
            .enumerate()
            .map(|(i, (_, sp, h))| Target {
                id: i as u64,
                label: h.clone(),
                production: matches!(sp, Spec::Ssh(t) if t.production),
            })
            .collect();
        match start(&targets, confirmed) {
            Start::TooFew => self.toast(t("bc.too_few").into(), cx),
            Start::NeedConfirm(prod) => {
                self.log("broadcast.confirm", format!("prod={prod:?}"));
                self.modal = Some(Modal::Broadcast(prod));
            }
            Start::Ok(ids) => {
                let members: Vec<_> = ids.iter().map(|&i| panes[i as usize].0.clone()).collect();
                termview::set_broadcast(&members);
                self.log(
                    "broadcast.start",
                    format!(
                        "panes={} hosts={:?} prod_confirmed={confirmed}",
                        members.len(),
                        targets.iter().map(|t| &t.label).collect::<Vec<_>>()
                    ),
                );
                self.modal = None;
                self.refresh_all(cx);
            }
        }
        cx.notify();
    }
    // ---- asciicast recording (P2)
    fn recordings_dir() -> std::path::PathBuf {
        let d = config::get().recording.dir.clone();
        if d.trim().is_empty() {
            data_dir().join("recordings")
        } else {
            ssh_term_proto::hosts::expand_tilde(&d)
        }
    }
    fn toggle_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.focused_pane(window, cx) else {
            return;
        };
        let (sess, host) = {
            let v = p.read(cx);
            (v.session.clone(), v.audit_host())
        };
        let Some(s) = sess else { return };
        if s.stop_recording() {
            self.log("record.stop", format!("host={host}"));
            self.toast(t("rec.stopped").into(), cx);
        } else {
            let safe: String = host
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let path = Self::recordings_dir().join(format!(
                "{}-{safe}.cast",
                chrono::Local::now().format("%Y%m%d-%H%M%S")
            ));
            let redact = config::get().recording.redact;
            match s.start_recording(&path, &host, redact) {
                Ok(()) => {
                    self.log(
                        "record.start",
                        format!("host={host} file={} redact={redact}", path.display()),
                    );
                    self.toast(tf("rec.started", &[("f", &path.display())]), cx);
                }
                Err(e) => self.toast(format!("{e}"), cx),
            }
        }
        p.update(cx, |_, cx| cx.notify());
    }
    fn list_recordings() -> Vec<std::path::PathBuf> {
        let mut v: Vec<_> = std::fs::read_dir(Self::recordings_dir())
            .map(|d| {
                d.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|e| e == "cast"))
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v.reverse();
        v.truncate(12);
        v
    }
    /// Replay in a new tab via `shellax-cli play` (real terminal timing, idle capped at 2s).
    fn play_recording(
        &mut self,
        path: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.modal = None;
        let bin = std::env::current_exe()
            .ok()
            .and_then(|e| {
                e.parent()
                    .map(|d| d.join(format!("shellax-cli{}", std::env::consts::EXE_SUFFIX)))
            })
            .filter(|p| p.exists())
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "shellax-cli".into());
        self.new_tab(Spec::Local, window, cx);
        let Some(pane) = self.tabs.get(self.active).map(|t| t.focused.clone()) else {
            return;
        };
        self.log("record.play", format!("file={}", path.display()));
        let cmd = format!(
            "clear; '{bin}' play '{}'",
            path.display().to_string().replace('\'', "")
        );
        cx.spawn(async move |_, cx| {
            for _ in 0..100 {
                if let Some(s) = pane.update(cx, |v, _| v.session.clone()) {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(400))
                        .await;
                    s.write(format!("{cmd}\r").into_bytes());
                    return;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
            }
        })
        .detach();
    }
    // ---- layout snapshots (P2)
    fn snapshots_path() -> std::path::PathBuf {
        data_dir().join("layout-snapshots.json")
    }
    fn push_snapshot(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        let l = self.snapshot(cx);
        if l.tabs.is_empty() {
            return false;
        }
        let Ok(v) = serde_json::to_value(&l) else {
            return false;
        };
        let mut st = ssh_term_proto::snapshot::Store::load(&Self::snapshots_path());
        let mut l2 = v.clone();
        l2["saved_at"] = serde_json::Value::Null;
        let pushed = st
            .snaps
            .first()
            .map(|f| {
                let mut a = f.layout.clone();
                a["saved_at"] = serde_json::Value::Null;
                a != l2
            })
            .unwrap_or(true)
            && st.push(
                ssh_term_proto::snapshot::Snap {
                    at: chrono::Local::now().timestamp(),
                    name: format!(
                        "{name} · {} tabs / {} panes",
                        l.tabs.len(),
                        self.tabs
                            .iter()
                            .map(|t| t.layout.leaves().len())
                            .sum::<usize>()
                    ),
                    layout: v,
                },
                10,
            );
        if pushed {
            let _ = st.save(&Self::snapshots_path());
            self.log("layout.snapshot", format!("name={name}"));
        }
        pushed
    }
    fn rollback_to(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let st = ssh_term_proto::snapshot::Store::load(&Self::snapshots_path());
        let Some(snap) = st.snaps.get(idx).cloned() else {
            return;
        };
        let Ok(l) =
            serde_json::from_value::<ssh_term_proto::session_store::LayoutSave>(snap.layout)
        else {
            return self.toast("snapshot unreadable".into(), cx);
        };
        self.push_snapshot("before-rollback", cx);
        termview::set_broadcast(&[]);
        for v in self
            .tabs
            .iter()
            .flat_map(|t| t.layout.leaves())
            .collect::<Vec<_>>()
        {
            if v.read(cx).daemon_id.is_none() {
                self.end_pane(&v, window, cx);
            }
        }
        self.tabs.clear();
        self.restore_from(l, false, window, cx);
        self.log("layout.rollback", format!("to={:?}", snap.name));
        self.modal = None;
    }
    // ---- quick start: directory + preset layout
    fn quick_start(
        &mut self,
        dir: String,
        preset: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.modal = None;
        let pi = || PaneInit {
            cwd: Some(dir.clone()),
            ..Default::default()
        };
        let leaf = |r: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            Node::Leaf(r.open_pane_with(Spec::Local, pi(), window, cx))
        };
        let sp = |dir, a, b| Node::Split {
            dir,
            ratio: 0.5,
            a: Box::new(a),
            b: Box::new(b),
        };
        let layout = match preset {
            "cols2" | "agent" => {
                let a = leaf(self, window, cx);
                let b = leaf(self, window, cx);
                sp(Dir::Vertical, a, b)
            }
            "main3" => {
                let a = leaf(self, window, cx);
                let b = leaf(self, window, cx);
                let c2 = leaf(self, window, cx);
                sp(Dir::Vertical, a, sp(Dir::Horizontal, b, c2))
            }
            "grid4" => {
                let a = leaf(self, window, cx);
                let b = leaf(self, window, cx);
                let c2 = leaf(self, window, cx);
                let d = leaf(self, window, cx);
                sp(
                    Dir::Horizontal,
                    sp(Dir::Vertical, a, b),
                    sp(Dir::Vertical, c2, d),
                )
            }
            _ => leaf(self, window, cx),
        };
        let focused = layout.leaves()[0].clone();
        self.tabs.push(Tab {
            layout,
            focused,
            name: None,
            task: None,
            zoomed: None,
            context_peer: self.active_context.peer_id().map(String::from),
        });
        self.active = self.tabs.len() - 1;
        self.leave_settings();
        self.log("quickstart.open", format!("dir={dir:?} preset={preset}"));
        if preset == "agent" {
            // left: configured Agent 1; right: shell following the newest *.log in dir (or logs/)
            let panes = self.tabs[self.active].layout.leaves();
            let agent_cmd = config::get()
                .agents
                .quick_launch
                .first()
                .map(|q| q.command.trim().replace(['\r', '\n'], " "))
                .filter(|c| !c.is_empty());
            let tail = newest_log(std::path::Path::new(&dir)).map(|p| {
                format!(
                    "tail -F -n 100 '{}'",
                    p.display().to_string().replace('\'', "'\\''")
                )
            });
            self.log(
                "agent.launch",
                format!("quickstart command={agent_cmd:?} tail={tail:?}"),
            );
            for (pane, cmd) in [(panes[0].clone(), agent_cmd), (panes[1].clone(), tail)] {
                let Some(cmd) = cmd else { continue };
                cx.spawn(async move |_, cx| {
                    for _ in 0..100 {
                        if let Some(s) = pane.update(cx, |v, _| v.session.clone()) {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(400))
                                .await;
                            s.write(format!("{cmd}\r").into_bytes());
                            return;
                        }
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(100))
                            .await;
                    }
                })
                .detach();
            }
        }
        self.focus_active(window, cx);
        cx.notify();
    }
    fn render_modal(&mut self, m: Modal, cx: &mut Context<Self>) -> impl IntoElement {
        let th = theme::cur();
        let note = |s: String| {
            div()
                .text_size(px(ui::fs_small()))
                .text_color(c(th.subtext))
                .child(s)
        };
        let row = |id: SharedString, main: String, sub: String| {
            div()
                .id(id)
                .px_3()
                .py_2()
                .rounded(px(ui::R_MD))
                .cursor_pointer()
                .bg(theme::sub_bg())
                .border_1()
                .border_color(theme::divider())
                .hover(|d| d.bg(theme::menu_sel_bg()))
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(ui::fs_body()))
                        .text_color(c(th.text))
                        .child(main),
                )
                .child(
                    div()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.overlay1))
                        .child(sub),
                )
        };
        let cancel = ui::button("modal-cancel", t("ui.cancel"), 0).on_click(cx.listener(
            |this, _, w, cx| {
                this.modal = None;
                this.focus_active(w, cx);
                cx.notify();
            },
        ));
        let mut body = ui::dialog_body("root-modal-body");
        let hdr: (IconName, gpui::Hsla, String);
        let mut foot = ui::dialog_footer(None, vec![]);
        match m {
            Modal::Broadcast(prod) => {
                hdr = (
                    IconName::TriangleAlert,
                    c(cur().warning),
                    t("bc.prod_title").into(),
                );
                body = body.child(note(tf("bc.prod_body", &[("hosts", &prod.join(", "))])));
                foot = foot
                    .child(cancel)
                    .child(
                        ui::button("bc-ok", t("bc.prod_ok"), 2).on_click(cx.listener(
                            |this, _, w, cx| {
                                this.toggle_broadcast(true, cx);
                                this.focus_active(w, cx);
                            },
                        )),
                    );
            }
            Modal::Snapshots => {
                let st = ssh_term_proto::snapshot::Store::load(&Self::snapshots_path());
                hdr = (IconName::RotateCcw, c(cur().accent), t("snap.title").into());
                body = body.child(note(t("snap.body").into()));
                if st.snaps.is_empty() {
                    body = body.child(note(t("snap.none").into()));
                }
                for (i, sn) in st.snaps.iter().enumerate() {
                    let when = chrono::DateTime::from_timestamp(sn.at, 0)
                        .map(|d| {
                            d.with_timezone(&chrono::Local)
                                .format("%m-%d %H:%M:%S")
                                .to_string()
                        })
                        .unwrap_or_default();
                    body = body.child(
                        row(format!("snap-{i}").into(), sn.name.clone(), when).on_click(
                            cx.listener(move |this, _, w, cx| {
                                this.rollback_to(i, w, cx);
                                cx.notify();
                            }),
                        ),
                    );
                }
                foot = foot
                    .child(
                        ui::button("snap-save", t("snap.action"), 1).on_click(cx.listener(
                            |this, _, _w, cx| {
                                if this.push_snapshot("manual", cx) {
                                    this.toast(t("snap.saved").into(), cx);
                                }
                                cx.notify();
                            },
                        )),
                    )
                    .child(cancel);
            }
            Modal::Recordings => {
                hdr = (IconName::Play, c(cur().accent), t("rec.play_action").into());
                body = body.child(note(tf(
                    "rec.dir",
                    &[("d", &Self::recordings_dir().display())],
                )));
                let list = Self::list_recordings();
                if list.is_empty() {
                    body = body.child(note(t("rec.none").into()));
                }
                for (i, p) in list.into_iter().enumerate() {
                    let sz = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                    let name = p
                        .file_name()
                        .map(|f| f.to_string_lossy().to_string())
                        .unwrap_or_default();
                    body =
                        body.child(
                            row(
                                format!("rec-{i}").into(),
                                name,
                                format!("{} KB", sz.div_ceil(1024)),
                            )
                            .on_click(cx.listener(
                                move |this, _, w, cx| this.play_recording(p.clone(), w, cx),
                            )),
                        );
                }
                foot = foot.child(cancel);
            }
            Modal::QuickStart { dir } => {
                hdr = (IconName::FolderOpen, c(cur().accent), t("qs.action").into());
                let mut dirs: Vec<String> = vec![dir.clone()];
                let home = std::env::var("HOME").unwrap_or_default();
                for d in std::iter::once(home).chain(self.recent_dirs(cx)) {
                    if !d.is_empty() && !dirs.contains(&d) {
                        dirs.push(d);
                    }
                }
                let mut dl = div().flex().flex_wrap().gap_1();
                for (i, d) in dirs.into_iter().take(8).enumerate() {
                    let sel = d == dir;
                    dl = dl.child(
                        ui::chip(SharedString::from(format!("qs-dir-{i}")), d.clone(), sel)
                            .on_click(cx.listener(move |this, _, _w, cx| {
                                this.modal = Some(Modal::QuickStart { dir: d.clone() });
                                cx.notify();
                            })),
                    );
                }
                dl = dl.child(
                    ui::chip("qs-browse", t("qs.browse"), false).on_click(cx.listener(
                        |_this, _, _w, cx| {
                            let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                                files: false,
                                directories: true,
                                multiple: false,
                                prompt: None,
                            });
                            cx.spawn(async move |this, cx| {
                                if let Ok(Ok(Some(p))) = rx.await {
                                    if let Some(d) = p.first() {
                                        let d = d.display().to_string();
                                        let _ = this.update(cx, |this, cx| {
                                            this.modal = Some(Modal::QuickStart { dir: d });
                                            cx.notify();
                                        });
                                    }
                                }
                            })
                            .detach();
                        },
                    )),
                );
                body = body
                    .child(note(t("qs.dir").into()))
                    .child(dl)
                    .child(note(t("qs.layout").into()));
                let mut pl = div().flex().flex_wrap().gap_2();
                for (id, key) in [
                    ("single", "qs.single"),
                    ("cols2", "qs.cols2"),
                    ("main3", "qs.main3"),
                    ("grid4", "qs.grid4"),
                    ("agent", "qs.agent"),
                ] {
                    let d = dir.clone();
                    pl = pl.child(
                        ui::button(SharedString::from(format!("qs-{id}")), t(key), 1).on_click(
                            cx.listener(move |this, _, w, cx| {
                                this.quick_start(d.clone(), id, w, cx)
                            }),
                        ),
                    );
                }
                body = body.child(pl);
                foot = foot.child(cancel);
            }
        }
        ui::modal(
            ui::card(560.)
                .child(ui::dialog_header(Some(hdr.0), hdr.1, hdr.2, None, None))
                .child(body)
                .child(foot),
        )
    }
    /// Recent local working directories (open panes and layout snapshots).
    fn recent_dirs(&self, cx: &App) -> Vec<String> {
        let mut v: Vec<String> = self
            .tabs
            .iter()
            .flat_map(|t| t.layout.leaves())
            .filter_map(|p| p.read(cx).shell_cwd())
            .collect();
        let st = ssh_term_proto::snapshot::Store::load(&Self::snapshots_path());
        let re = regex::Regex::new(r#""cwd":"([^"]+)""#).unwrap();
        for sn in st.snaps {
            let s = sn.layout.to_string();
            for m in re.captures_iter(&s) {
                v.push(m[1].to_string());
            }
        }
        let mut seen = HashSet::new();
        v.retain(|d| seen.insert(d.clone()));
        v
    }
    pub(crate) fn toggle_pane_zoom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.focused_pane(window, cx);
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        if tab.layout.leaves().len() <= 1 {
            tab.zoomed = None;
            return;
        }
        let target = focused.unwrap_or_else(|| tab.focused.clone());
        let focused_id = target.entity_id();
        tab.focused = target;
        if tab.zoomed == Some(focused_id) {
            tab.zoomed = None;
        } else {
            tab.zoomed = Some(focused_id);
        }
        self.focus_active(window, cx);
        cx.notify();
    }
    fn close_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.active_in_ws(cx) {
            return;
        }
        let Some(target) = self.focused_pane(window, cx) else {
            return;
        };
        self.end_pane(&target, window, cx);
        let closed_idx = self.active;
        let closed_mod = self.tabs.get(closed_idx).map(|t| Self::tab_module(t, cx));
        let Some(tab) = self.tabs.get_mut(closed_idx) else {
            return;
        };
        if !tab.layout.remove(&target) {
            self.tabs.remove(closed_idx);
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
            if let Some(m) = closed_mod {
                self.after_close(m, closed_idx, cx);
            }
        } else {
            if tab.zoomed == Some(target.entity_id()) || tab.layout.leaves().len() <= 1 {
                tab.zoomed = None;
            }
            let next = tab.layout.leaves()[0].clone();
            tab.set_focused(next);
        }
        if self.active_in_ws(cx) {
            self.focus_active(window, cx);
        } else {
            window.blur(cx);
        }
        cx.notify();
    }
    /// Move tab `src` into the active tab as a split at `edge` of `target`.
    fn drop_tab(
        &mut self,
        src: usize,
        target: Entity<TermView>,
        edge: Edge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if src == self.active || src >= self.tabs.len() {
            return;
        }
        let moved = self.tabs.remove(src);
        if src < self.active {
            self.active -= 1;
        }
        let (dir, before) = match edge {
            Edge::Left => (Dir::Vertical, true),
            Edge::Right => (Dir::Vertical, false),
            Edge::Top => (Dir::Horizontal, true),
            Edge::Bottom => (Dir::Horizontal, false),
        };
        let focus = moved.focused.clone();
        if let Some(tab) = self.tabs.get_mut(self.active) {
            if tab.layout.insert_at(&target, moved.layout, dir, before) {
                tab.zoomed = None;
                tab.focused = focus;
            }
        }
        self.log("layout.tab_drop", format!("edge={edge:?}"));
        self.focus_active(window, cx);
        cx.notify();
    }

    fn drop_tab_by_key(
        &mut self,
        key: gpui::EntityId,
        target: Entity<TermView>,
        edge: Edge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(src) = self
            .tabs
            .iter()
            .position(|t| t.layout.leaves()[0].entity_id() == key)
        {
            self.drop_tab(src, target, edge, window, cx);
        }
    }

    fn schedule_tab_order_save(&mut self, cx: &mut Context<Self>) {
        self.tab_order_save_seq = self.tab_order_save_seq.wrapping_add(1);
        let seq = self.tab_order_save_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.tab_order_save_seq == seq {
                    this.save_layout(cx);
                }
            });
        })
        .detach();
    }

    fn reorder_tab_by_key(
        &mut self,
        key: gpui::EntityId,
        dst: usize,
        persist: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(src) = self
            .tabs
            .iter()
            .position(|t| t.layout.leaves()[0].entity_id() == key)
        else {
            return false;
        };
        let changed = reorder_tabs_and_active(&mut self.tabs, &mut self.active, src, dst);
        if changed {
            self.tab_reorder_pending = true;
            if persist {
                self.tab_order_save_seq = self.tab_order_save_seq.wrapping_add(1);
                self.save_layout(cx);
                self.log("tab.reorder", format!("from={src} to={dst}"));
            } else {
                self.schedule_tab_order_save(cx);
            }
            cx.notify();
        } else if persist {
            self.tab_order_save_seq = self.tab_order_save_seq.wrapping_add(1);
            self.save_layout(cx);
        }
        changed
    }
    /// Probe the OS of connected SSH panes once per target (read-only `uname`), for the sidebar badge.
    fn probe_os(&mut self, cx: &mut Context<Self>) {
        let todo: Vec<SshTarget> = self
            .tabs
            .iter()
            .flat_map(|t| t.layout.leaves())
            .filter_map(|p| {
                let v = p.read(cx);
                match &v.spec {
                    Spec::Ssh(t)
                        if v.session
                            .as_ref()
                            .is_some_and(|s| s.connected.load(Ordering::Acquire)) =>
                    {
                        Some(t.clone())
                    }
                    _ => None,
                }
            })
            .collect();
        for tg in todo {
            // Cache per host entry (user@host:port plus its jump chain), not per bare address.
            let label = tg.pool_key();
            if !self.os_probing.insert(label.clone()) {
                continue;
            }
            self.log(
                "hosts.os_probe",
                format!("host={label} command={:?}", ssh_term_proto::outline::PROBE),
            );
            let (map, p) = (self.host_os.clone(), self.prompts.clone());
            let ent = cx.entity().downgrade();
            let (tx, rx) = flume::bounded::<()>(1);
            self.rt.spawn(async move {
                let r = async {
                    let (c, _) = ssh::connect_shared(&tg, &p).await?;
                    c.exec(
                        ssh_term_proto::outline::PROBE,
                        std::time::Duration::from_secs(10),
                    )
                    .await
                }
                .await;
                if let Ok((_, o)) = r {
                    if let Some(os) =
                        ssh_term_proto::outline::os_from_probe(&String::from_utf8_lossy(&o))
                    {
                        map.lock().unwrap().insert(label, os);
                    }
                }
                let _ = tx.send(());
            });
            cx.spawn(async move |_, cx| {
                let _ = rx.recv_async().await;
                let _ = ent.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
    }
    /// A pane is closed by the user: stop its backend (a daemon pane is killed in the daemon too;
    /// embedded RDP disconnects & evicts GPU textures; embedded BatchOps cancels active tasks).
    fn end_pane(&self, v: &Entity<TermView>, window: &mut Window, cx: &mut Context<Self>) {
        let (daemon_id, session, embed) = {
            let view = v.read(cx);
            (
                #[cfg(unix)]
                view.daemon_id.clone(),
                #[cfg(not(unix))]
                Option::<String>::None,
                view.session.clone(),
                view.embed.clone(),
            )
        };
        #[cfg(unix)]
        if let Some(id) = &daemon_id {
            let _ =
                ssh_term_proto::daemon::kill(&ssh_term_proto::daemon::socket_path(&data_dir()), id);
        }
        #[cfg(not(unix))]
        let _ = daemon_id;
        if let Some(s) = &session {
            s.close();
        }
        match embed {
            Some(termview::Embed::Rdp(rdp)) => {
                rdp.update(cx, |r, cx| r.teardown_with_window(window, cx));
            }
            Some(termview::Embed::BatchOps(batch)) => {
                batch.update(cx, |b, cx| b.cancel_if_running(cx));
            }
            _ => {}
        }
    }

    // ---- layout persistence (PRD 3.6)
    /// Saved form of one tab's split tree (layout file, duplicate, reopen, move to window).
    /// Returns `None` for non-persisted embedded views (Tool / Brew / Port / BatchOps) so they
    /// are dropped on save instead of turning into phantom local terminals.
    pub(crate) fn save_node(
        n: &Node<Entity<TermView>>,
        cx: &App,
    ) -> Option<ssh_term_proto::session_store::NodeSave> {
        let mut ids = Vec::new();
        Self::save_node_with_ids(n, cx, &mut ids)
    }
    pub(crate) fn save_node_with_ids(
        n: &Node<Entity<TermView>>,
        cx: &App,
        ids: &mut Vec<String>,
    ) -> Option<ssh_term_proto::session_store::NodeSave> {
        use ssh_term_proto::session_store::{resume_command, NodeSave, PaneSave};
        match n {
            Node::Leaf(v) => {
                let v = v.read(cx);
                if let Some(sv) = &v.sftp {
                    ids.push(v.pane_id.clone());
                    return Some(NodeSave::Leaf {
                        pane: sv.read(cx).save(),
                    });
                }
                if let Some(dv) = &v.db {
                    ids.push(v.pane_id.clone());
                    return Some(NodeSave::Leaf {
                        pane: dv.read(cx).save(cx),
                    });
                }
                if let Some(e) = &v.embed {
                    let pane = e.save(cx)?;
                    ids.push(v.pane_id.clone());
                    return Some(NodeSave::Leaf { pane });
                }
                let resume = v
                    .resume_command_for_snapshot()
                    .or_else(|| {
                        v.agent_label()
                            .map(|a| a.0)
                            .or(v.last_agent.clone())
                            .and_then(|a| resume_command(&a))
                            .map(str::to_string)
                    })
                    .or(v.resume_offer.clone());
                let agent_session = v.saved_agent_session();
                // Same directory the path bar shows (OSC 7 / OSC 9;9, then the process probe, then the
                // prompt). The process probe alone is the spawn directory on Windows, and it can be
                // the foreground program's directory, so a restored tab would keep the folder name
                // in the title and open somewhere else.
                let cwd = v.shell_cwd().or_else(|| v.initial_cwd.clone()).unwrap_or_default();
                let pane = match &v.spec {
                    Spec::Local => PaneSave::Local {
                        cwd,
                        daemon_id: v.daemon_id.clone(),
                        resume,
                        agent_session,
                    },
                    Spec::Ssh(t) => PaneSave::Ssh {
                        target: t.clone(),
                        cwd,
                        resume,
                        agent_session,
                    },
                };
                ids.push(v.pane_id.clone());
                Some(NodeSave::Leaf { pane })
            }
            Node::Split { dir, ratio, a, b } => {
                let sa = Self::save_node_with_ids(a, cx, ids);
                let sb = Self::save_node_with_ids(b, cx, ids);
                collapse_split_save(*dir == Dir::Vertical, *ratio, sa, sb)
            }
        }
    }
    fn snapshot(&self, cx: &App) -> ssh_term_proto::session_store::LayoutSave {
        let mut tabs = Vec::with_capacity(self.tabs.len());
        let mut names: Vec<Option<String>> = Vec::with_capacity(self.tabs.len());
        let mut tasks: Vec<Option<ssh_term_proto::session_store::TaskMeta>> =
            Vec::with_capacity(self.tabs.len());
        let mut agent_tabs: Vec<bool> = Vec::with_capacity(self.tabs.len());
        let mut pane_ids: Vec<Vec<String>> = Vec::with_capacity(self.tabs.len());
        let mut index_map: Vec<Option<usize>> = Vec::with_capacity(self.tabs.len());
        for t in &self.tabs {
            if t.context_peer.is_some() {
                index_map.push(None);
                continue;
            }
            let is_agent_tab = Self::tab_module(t, cx) == activity::Tool::Agents;
            if is_agent_tab {
                let has_worktree = t
                    .task
                    .as_ref()
                    .and_then(|tk| tk.worktree.as_ref())
                    .is_some();
                let has_live_daemon = t.layout.leaves().iter().any(|p| {
                    let v = p.read(cx);
                    v.daemon_id.is_some()
                        && v.session
                            .as_ref()
                            .is_some_and(|s| !s.exited.load(Ordering::Acquire))
                });
                if !should_persist_agent_tab(has_worktree, has_live_daemon) {
                    index_map.push(None);
                    continue;
                }
            }
            let mut ids = Vec::new();
            if let Some(node) = Self::save_node_with_ids(&t.layout, cx, &mut ids) {
                let new_idx = tabs.len();
                index_map.push(Some(new_idx));
                tabs.push(node);
                names.push(t.name.clone());
                tasks.push(t.task.clone());
                agent_tabs.push(is_agent_tab);
                pane_ids.push(ids);
            } else {
                index_map.push(None);
            }
        }
        let mut active_by_module = HashMap::new();
        for ((peer, mod_id), &key) in &self.ws_last {
            if peer.is_some() {
                continue;
            }
            if let Some(orig_idx) = self.tabs.iter().position(|t| Self::tab_key(t) == key) {
                if let Some(new_idx) = index_map.get(orig_idx).copied().flatten() {
                    active_by_module.insert((*mod_id).to_string(), new_idx);
                }
            }
        }
        if self.active_context.peer_id().is_none() && self.active_in_ws(cx) {
            if let Some(new_idx) = index_map.get(self.active).copied().flatten() {
                active_by_module.insert(self.tool.workspace().id().to_string(), new_idx);
            }
        }
        ssh_term_proto::session_store::LayoutSave {
            version: 1,
            saved_at: chrono::Local::now().to_rfc3339(),
            active: remap_saved_active(&index_map, self.active),
            tabs,
            names: if names.iter().any(|n| n.is_some()) {
                names
            } else {
                vec![]
            },
            tasks: if tasks.iter().any(|t| t.is_some()) {
                tasks
            } else {
                vec![]
            },
            agent_tabs: if agent_tabs.iter().any(|&b| b) {
                agent_tabs
            } else {
                vec![]
            },
            pane_ids,
            active_by_module,
        }
    }
    pub(crate) fn save_layout(&self, cx: &App) {
        let l = self.snapshot(cx);
        if l.tabs.is_empty() {
            return;
        }
        if let Err(e) = ssh_term_proto::session_store::save(&layout_file(), &l) {
            eprintln!("layout save: {e:#}");
        }
        if let Ok(v) = serde_json::to_value(&l) {
            let mut st = ssh_term_proto::snapshot::Store::load(&Self::snapshots_path());
            let same = st.snaps.first().is_some_and(|f| {
                let (mut a, mut b) = (f.layout.clone(), v.clone());
                a["saved_at"] = serde_json::Value::Null;
                b["saved_at"] = serde_json::Value::Null;
                a == b
            });
            if !same
                && st.push(
                    ssh_term_proto::snapshot::Snap {
                        at: chrono::Local::now().timestamp(),
                        name: format!("auto · {} tabs", l.tabs.len()),
                        layout: v,
                    },
                    10,
                )
            {
                let _ = st.save(&Self::snapshots_path());
            }
        }
    }
    /// Rebuild tabs from layout.json. Shells start fresh in the saved cwd; nothing is re-run.
    fn restore_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(l) = ssh_term_proto::session_store::load(&layout_file()) else {
            return false;
        };
        if l.tabs.is_empty() {
            return false;
        }
        self.restore_from(l, !secondary(), window, cx)
    }
    pub(crate) fn build_node(
        &mut self,
        n: &ssh_term_proto::session_store::NodeSave,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Node<Entity<TermView>> {
        let mut empty = [].iter();
        self.build_node_with_ids(n, &mut empty, false, window, cx)
    }
    fn build_node_with_ids(
        &mut self,
        n: &ssh_term_proto::session_store::NodeSave,
        ids: &mut std::slice::Iter<'_, String>,
        agent_workbench: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Node<Entity<TermView>> {
        use ssh_term_proto::session_store::{NodeSave, PaneSave};
        let r = self;
        match n {
            NodeSave::Leaf { pane } => {
                let next_pid = ids.next().cloned().filter(|s| !s.is_empty());
                Node::Leaf(match pane.clone() {
                PaneSave::Local {
                    cwd,
                    daemon_id,
                    resume,
                    agent_session,
                } => r.open_pane_with(
                    Spec::Local,
                    PaneInit {
                        cwd: (!cwd.is_empty()).then_some(cwd),
                        daemon_id,
                        resume,
                        pane_id: next_pid,
                        agent_session,
                        agent_workbench,
                        ..Default::default()
                    },
                    window,
                    cx,
                ),
                PaneSave::Ssh {
                    target,
                    resume,
                    cwd,
                    agent_session,
                } => {
                    let v = r.open_pane_with(
                        Spec::Ssh(target),
                        PaneInit {
                            resume,
                            pane_id: next_pid,
                            agent_session,
                            ..Default::default()
                        },
                        window,
                        cx,
                    );
                    // Directory only. The previous program stays on the resume button and is not sent.
                    if let Some(cmd) = ssh_term_proto::session_store::remote_cd_command(&cwd) {
                        v.update(cx, |v, cx| v.queue_cd(cmd, cx));
                    }
                    v
                }
                PaneSave::Sftp {
                    target,
                    local_dir,
                    remote_dir,
                    follow,
                    panes,
                } => {
                    let target = (!target.host.is_empty()).then_some(target);
                    let v = r.new_sftp_view(
                        target,
                        (!remote_dir.is_empty()).then_some(remote_dir),
                        (!local_dir.is_empty()).then_some(local_dir),
                        panes,
                        window,
                        cx,
                    );
                    v.update(cx, |v, _| {
                        v.follow.set(follow);
                    });
                    r.sftp_pane(v, window, cx)
                }
                PaneSave::Db {
                    conn,
                    database,
                    schema,
                    table,
                    sql,
                    editor_h,
                } => {
                    let p = r.db_pane(
                        crate::db_view::Target {
                            conn,
                            database,
                            schema,
                            table,
                        },
                        sql,
                        window,
                        cx,
                    );
                    if let (Some(h), Some(v)) = (editor_h, p.read(cx).db.clone()) {
                        v.update(cx, |v, _| v.set_editor_h(h));
                    }
                    p
                }
                PaneSave::Redis { conn, key } => r.redis_pane(&conn, key, window, cx),
                PaneSave::Docker { endpoint } => r.docker_pane(&endpoint, window, cx),
                PaneSave::DockerLogs {
                    endpoint,
                    container,
                    name,
                } => r.docker_logs_pane(&endpoint, container, name, window, cx),
                PaneSave::Mongo {
                    conn,
                    database,
                    collection,
                    filter,
                    sort,
                } => r.mongo_pane(&conn, (database, collection, filter, sort), window, cx),
                PaneSave::Rdp { host } => r.rdp_pane(&host, window, cx),
            })
            }
            NodeSave::Split {
                vertical,
                ratio,
                a,
                b,
            } => Node::Split {
                dir: if *vertical {
                    Dir::Vertical
                } else {
                    Dir::Horizontal
                },
                ratio: *ratio,
                a: Box::new(r.build_node_with_ids(a, ids, agent_workbench, window, cx)),
                b: Box::new(r.build_node_with_ids(b, ids, agent_workbench, window, cx)),
            },
        }
    }
    fn restore_from(
        &mut self,
        l: ssh_term_proto::session_store::LayoutSave,
        prune_idle_agent_tabs: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if l.tabs.is_empty() {
            return false;
        }
        let has_agent_tabs = l.agent_tabs.iter().any(|&b| b)
            || l.tasks.iter().any(|t| t.is_some());
        #[cfg(unix)]
        let alive_daemons: std::collections::HashSet<String> = if prune_idle_agent_tabs
            && has_agent_tabs
            && config::get().session.local_daemon
        {
            ssh_term_proto::daemon::list(&ssh_term_proto::daemon::socket_path(&data_dir()))
                .unwrap_or_default()
                .into_iter()
                .filter(|i| i.alive)
                .map(|i| i.id)
                .collect()
        } else {
            std::collections::HashSet::new()
        };
        #[cfg(not(unix))]
        let alive_daemons: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut agent_hub_started = false;
        let base = self.tabs.len();
        let mut index_map: Vec<Option<usize>> = Vec::with_capacity(l.tabs.len());
        for (i, n) in l.tabs.iter().enumerate() {
            let task = l.tasks.get(i).cloned().flatten();
            let is_agent_tab = l.agent_tabs.get(i) == Some(&true) || task.is_some();
            if is_agent_tab && prune_idle_agent_tabs {
                let has_worktree = task.as_ref().and_then(|t| t.worktree.as_ref()).is_some();
                let has_live_daemon = node_has_alive_daemon(n, &alive_daemons);
                if !should_restore_saved_agent_tab(false, has_worktree, has_live_daemon) {
                    index_map.push(None);
                    continue;
                }
            }
            if is_agent_tab && !agent_hub_started {
                self.ensure_agent_hub_started(cx);
                agent_hub_started = true;
            }
            let saved_ids = l.pane_ids.get(i).map(Vec::as_slice).unwrap_or(&[]);
            let mut id_iter = saved_ids.iter();
            let layout = self.build_node_with_ids(n, &mut id_iter, is_agent_tab, window, cx);
            if is_agent_tab {
                let task_agent = task
                    .as_ref()
                    .map(|t| agent::normalize_id(&t.agent))
                    .filter(|s| !s.is_empty());
                for leaf in layout.leaves() {
                    let cached_tp = leaf
                        .read(cx)
                        .agent_session_id
                        .as_deref()
                        .and_then(|sid| {
                            self.agent_hub
                                .sessions
                                .iter()
                                .find(|m| m.id == sid)
                                .map(|m| m.path.display().to_string())
                        });
                    leaf.update(cx, |v, _| {
                        if v.ws.is_none() && !v.embedded() {
                            v.ws = Some(activity::Tool::Agents);
                        }
                        if v.agent_transcript_path.is_none() {
                            v.agent_transcript_path = cached_tp;
                        }
                        if matches!(v.spec, Spec::Local) && !v.reattached_daemon && !v.embedded() {
                            let aid = v.resolved_agent_id().or_else(|| task_agent.clone());
                            if let (Some(aid), Some(sid)) = (aid, v.agent_session_id.clone()) {
                                if let Some(cmd) =
                                    ssh_term_proto::agent_resume::build_validated_resume_line(
                                        &aid, &sid,
                                    )
                                {
                                    v.pending_agent_resume = Some(termview::PendingAgentResume {
                                        agent_id: aid.clone(),
                                        session_id: sid,
                                        transcript_path: v.agent_transcript_path.clone(),
                                        cmd,
                                    });
                                    v.last_agent = Some(agent::display_name(&aid).to_string());
                                    v.resume_offer = None;
                                }
                            }
                        }
                    });
                }
            }
            self.relink_follow(&layout, cx);
            let focused = layout.leaves()[0].clone();
            let new_idx = self.tabs.len() - base;
            index_map.push(Some(new_idx));
            self.tabs.push(Tab {
                layout,
                focused,
                name: l.names.get(i).cloned().flatten(),
                task,
                zoomed: None,
                context_peer: None,
            });
        }
        if self.tabs.len() == base {
            return false;
        }
        for (mod_id, idx) in &l.active_by_module {
            let ws_id = activity::Tool::from_id(mod_id).workspace().id();
            if let Some(new_idx) = index_map.get(*idx).copied().flatten() {
                if let Some(tab) = self.tabs.get(base + new_idx) {
                    self.ws_last.insert((None, ws_id), Self::tab_key(tab));
                }
            }
        }
        let remapped_active = remap_saved_active(&index_map, l.active);
        self.active = (base + remapped_active).min(self.tabs.len() - 1);
        if !self.active_in_ws(cx) {
            let ws = self.tool.workspace();
            if let Some(i) = self.pick_ws_tab(ws, cx) {
                self.active = i;
            }
        }
        self.leave_settings();
        self.log(
            "layout.restore",
            format!("{} tabs from {}", self.tabs.len(), l.saved_at),
        );
        self.toast(t("main.layout_restored").into(), cx);
        if self.active_in_ws(cx) {
            self.focus_active(window, cx);
        }
        self.wake_active_agent_tab_if_needed(cx);
        true
    }
    fn quit_summary(&self, cx: &App) -> QuitSummary {
        let mut active_panes = 0usize;
        let mut live_non_daemon = 0usize;
        let mut daemon_panes = 0usize;
        let mut counts: Vec<(activity::Tool, usize)> = Vec::new();
        for v in self.tabs.iter().flat_map(|t| t.layout.leaves()) {
            let v = v.read(cx);
            if v.embedded() {
                continue;
            }
            let alive = v
                .session
                .as_ref()
                .is_some_and(|s| !s.exited.load(Ordering::Acquire));
            if !alive {
                continue;
            }
            active_panes += 1;
            if v.daemon_id.is_some() {
                daemon_panes += 1;
            } else {
                live_non_daemon += 1;
            }
            let module = workspace::pane_module(v, cx);
            if let Some((_, c)) = counts.iter_mut().find(|(m, _)| *m == module) {
                *c += 1;
            } else {
                counts.push((module, 1));
            }
        }
        // Stable display order: Hosts, Agents, Docker, then any other module.
        counts.sort_by_key(|(m, _)| match m {
            activity::Tool::Hosts => 0,
            activity::Tool::Agents => 1,
            activity::Tool::Docker => 2,
            _ => 3,
        });
        QuitSummary {
            active_panes,
            live_non_daemon,
            daemon_panes,
            running_agents: self.running_agents(cx),
            by_module: counts,
        }
    }
    fn should_close(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> bool {
        self.save_layout(cx);
        if self.quit_ok {
            return true;
        }
        let summary = self.quit_summary(cx);
        if config::get().session.confirm_close
            && (summary.running_agents > 0 || summary.live_non_daemon > 0)
        {
            self.quit_confirm = true;
            cx.notify();
            return false;
        }
        self.log("app.quit", "window closed");
        true
    }
    /// 退出并更新：启动安装或替换流程后退出；无法自动安装时显示安装包并提示。
    /// “发现新版本”通知卡片：关闭、稍后、下载更新 / 退出并更新、查看更新说明。下载进度就地显示。
    fn update_offer_el(
        &mut self,
        m: ssh_term_proto::update::Manifest,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        use ssh_term_proto::updater::Phase;
        let th = theme::cur();
        let notes_url = format!(
            "https://github.com/{}/releases/tag/v{}",
            ssh_term_proto::update::REPO,
            m.version.trim_start_matches('v')
        );
        let ready = update_ui::ready_for(&m.version);
        let phase = update_ui::phase();
        let mut status: Option<(String, bool)> = None;
        let mut downloading = false;
        match &phase {
            Phase::Downloading { version, progress } if *version == m.version => {
                downloading = true;
                let done = progress.done.load(Ordering::Relaxed);
                let total = progress.total.load(Ordering::Relaxed);
                let p = if total > 0 {
                    format!("{}%", done * 100 / total)
                } else {
                    "…".into()
                };
                status = Some((
                    tf(
                        "update.downloading",
                        &[("v", &m.version), ("p", &p), ("s", &update_ui::human(done))],
                    ),
                    false,
                ));
            }
            Phase::Failed { version, error } if *version == m.version => {
                status = Some((update_ui::friendly(error), true))
            }
            _ => {}
        }
        let mut actions = div()
            .flex()
            .items_center()
            .gap_2()
            .justify_end()
            .child(
                div()
                    .id("upd-notes")
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.accent))
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .child(t("update.view_notes"))
                    .on_click(move |_, _w, cx| cx.open_url(&notes_url)),
            )
            .child(div().flex_1());
        if downloading {
            actions = actions.child(ui::button("upd-offer-cancel", t("ui.cancel"), 0).on_click(
                cx.listener(|_, _, _w, cx| {
                    update_ui::cancel();
                    cx.notify();
                }),
            ));
        } else {
            actions = actions.child(
                ui::button("upd-offer-later", t("update.later"), 0).on_click(cx.listener(
                    |_, _, _w, cx| {
                        update_ui::dismiss_offer(true);
                        cx.notify();
                    },
                )),
            );
            if let Some(rec) = ready {
                actions = actions.child(
                    ui::button("upd-offer-quit", t("update.quit_and_update"), 1).on_click(
                        cx.listener(move |this, _, w, cx| {
                            update_ui::dismiss_offer(false);
                            this.apply_update(&rec, w, cx);
                        }),
                    ),
                );
            } else if ssh_term_proto::updater::downloadable(&m) {
                let mm = m.clone();
                let label = if status.as_ref().is_some_and(|s| s.1) {
                    t("update.retry")
                } else {
                    t("update.download")
                };
                actions = actions.child(ui::button("upd-offer-dl", label, 1).on_click(
                    cx.listener(move |_, _, _w, cx| {
                        update_ui::start(mm.clone(), true);
                        cx.notify();
                    }),
                ));
            } else {
                let url = if m.url.is_empty() {
                    format!(
                        "https://github.com/{}/releases/latest",
                        ssh_term_proto::update::REPO
                    )
                } else {
                    m.url.clone()
                };
                actions = actions.child(
                    ui::button("upd-offer-open", t("settings.update_download"), 1)
                        .on_click(move |_, _w, cx| cx.open_url(&url)),
                );
            }
        }
        ui::corner_card(window, 40., 16.)
            .id("upd-offer")
            .w(px(ui::corner_w(window, 16.)))
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon(IconName::Download, ui::IC_MD, c(th.accent)))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(th.text))
                            .child(tf("main.update_available", &[("v", &m.version)])),
                    )
                    .child(
                        div()
                            .id("upd-offer-min")
                            .p_1()
                            .rounded(px(ui::R_MD))
                            .cursor_pointer()
                            .hover(|s| s.bg(c(th.surface0)))
                            .tooltip(ui::tip(t("update.minimize")))
                            .child(icon(IconName::ChevronDown, ui::IC_SM, c(th.overlay1)))
                            .on_click(cx.listener(|_, _, _w, cx| {
                                update_ui::minimize_offer();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("upd-offer-x")
                            .p_1()
                            .rounded(px(ui::R_MD))
                            .cursor_pointer()
                            .hover(|s| s.bg(c(th.surface0)))
                            .child(icon(IconName::X, ui::IC_SM, c(th.overlay1)))
                            .on_click(cx.listener(|_, _, _w, cx| {
                                update_ui::dismiss_offer(true);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(tf(
                        "update.offer_body",
                        &[("cur", &ssh_term_proto::update::CURRENT), ("v", &m.version)],
                    )),
            )
            .children(status.map(|(msg, err)| {
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(if err { th.error } else { th.overlay1 }))
                    .child(msg)
            }))
            .child(actions)
    }

    /// 更新浮层收起后，在状态栏显示进度。点一下再展开。
    fn update_status_chip(&mut self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !update_ui::offer_minimized() || update_ui::prompt().is_some() {
            return None;
        }
        let m = update_ui::offered()?;
        use ssh_term_proto::updater::Phase;
        let th = theme::cur();
        let failed = matches!(update_ui::phase(), Phase::Failed { ref version, .. } if version == &m.version);
        let label = match update_ui::phase() {
            Phase::Downloading { version, progress } if version == m.version => {
                let done = progress.done.load(Ordering::Relaxed);
                let total = progress.total.load(Ordering::Relaxed);
                let p = if total > 0 {
                    format!("{}%", done * 100 / total)
                } else {
                    "…".into()
                };
                tf("update.minimized", &[("v", &m.version), ("p", &p)])
            }
            Phase::Failed { version, .. } if version == m.version => {
                t("update.minimized_fail").into()
            }
            _ => tf("main.update_available", &[("v", &m.version)]),
        };
        let col = if failed { c(th.error) } else { c(th.accent) };
        Some(
            div()
                .id("upd-status")
                .px_2()
                .h(px(22.))
                .rounded(px(ui::R_MD))
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .hover(|s| s.bg(crate::theme::hover_bg()))
                .text_color(col)
                .on_click(cx.listener(|_, _, _w, cx| {
                    update_ui::expand_offer();
                    cx.notify();
                }))
                .child(icon(IconName::Download, ui::IC_XS, col))
                .child(label)
                .into_any_element(),
        )
    }

    pub(crate) fn apply_update(
        &mut self,
        rec: &ssh_term_proto::updater::Record,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ssh_term_proto::updater::apply(rec, &data_dir()) {
            Ok(ssh_term_proto::updater::Apply::QuitNow) => {
                self.log("update.apply", &rec.version);
                self.quit_ok = true;
                self.save_layout(cx);
                for v in self.tabs.iter().flat_map(|t| t.layout.leaves()) {
                    if let Some(s) = &v.read(cx).session {
                        if v.read(cx).daemon_id.is_none() {
                            s.close();
                        }
                    }
                }
                w.remove_window();
                cx.quit();
            }
            Ok(ssh_term_proto::updater::Apply::Revealed(why)) => self.toast_after(
                tf("update.revealed", &[("why", &t(why))]),
                std::time::Duration::from_secs(8),
                cx,
            ),
            Err(e) => self.toast_after(
                tf("update.apply_failed", &[("e", &format!("{e:#}"))]),
                std::time::Duration::from_secs(8),
                cx,
            ),
        }
    }
    fn running_agents(&self, cx: &App) -> usize {
        self.tabs
            .iter()
            .flat_map(|t| t.layout.leaves())
            .filter(|v| v.read(cx).agent_label().is_some())
            .count()
    }

    pub(crate) fn focus_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tool.workspace() == activity::Tool::Agents && !self.agent_session_open() {
            return;
        }
        if let Some(tab) = self.tabs.get(self.active) {
            let view = tab.focused.read(cx);
            let fh = match &view.embed {
                Some(termview::Embed::Rdp(rdp)) => rdp.read(cx).focus_handle(),
                _ => view.focus.clone(),
            };
            window.focus(&fh, cx);
        }
    }

    // ---- theme
    fn theme_index(&self, window: &Window) -> usize {
        let s = config::get();
        let by_name = |n: &str| {
            self.themes
                .iter()
                .position(|t| t.name.eq_ignore_ascii_case(n))
        };
        if s.appearance.theme == "system" {
            let dark = matches!(
                window.appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            );
            let want = if dark {
                &s.appearance.dark_theme
            } else {
                &s.appearance.light_theme
            };
            by_name(want)
                .or_else(|| {
                    self.themes.iter().position(|t| {
                        t.appearance
                            == if dark {
                                Appearance::Dark
                            } else {
                                Appearance::Light
                            }
                    })
                })
                .unwrap_or(0)
        } else {
            by_name(&s.appearance.theme).unwrap_or(0)
        }
    }
    /// Terminal colors follow the active UI theme. Switching Daylight / Midnight / Catppuccin
    /// switches the palette with it; there is no separate scheme selection.
    fn resolve_scheme(&self, _window: &Window, ui: &Theme) -> Arc<Scheme> {
        Arc::new(ui.to_scheme())
    }
    fn apply_theme(&self, window: &Window, cx: &mut App) {
        let mut th = self.themes[self.theme_index(window)].clone();
        // macOS themes: accent follows the system accent color (default macOS blue)
        if theme::is_macos_theme(&th) {
            if let Some(a) = theme::system_accent(th.appearance == Appearance::Dark) {
                let mut t = (*th).clone();
                t.accent = a;
                th = Arc::new(t);
            }
        }
        let sc = self.resolve_scheme(window, &th);
        theme::set_current(th.clone());
        theme::set_scheme(sc);
        sync_component_theme(&th, cx);
        let explicit_dark = (config::get().appearance.theme != "system")
            .then_some(th.appearance == Appearance::Dark);
        chrome::sync_window_appearance(explicit_dark);
    }
    fn cycle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cur_idx = self
            .themes
            .iter()
            .position(|t| t.name == cur().name)
            .unwrap_or(0);
        let next = self.themes[(cur_idx + 1) % self.themes.len()].name.clone();
        self.report(config::update(|s| s.appearance.theme = next), cx);
        self.apply_theme(window, cx);
        self.refresh_all(cx);
    }
    fn refresh_all(&self, cx: &mut Context<Self>) {
        cx.refresh_windows();
        cx.notify();
    }
    fn report(&mut self, err: Option<String>, cx: &mut Context<Self>) {
        if let Some(e) = err {
            self.toast_kind(ToastKind::Error, e, cx);
        }
    }

    fn set_mode(&mut self, m: Mode, cx: &mut Context<Self>) {
        let old = config::get().permissions.mode;
        if old == m {
            return;
        }
        if let Some(mp) = ssh_term_proto::managed::get() {
            if !mp.mode_allowed(m) {
                self.log(
                    "permission.mode",
                    format!("{} refused by organization policy", m.label()),
                );
                return self.toast(tf("main.org_mode_refused", &[("m", &m.label())]), cx);
            }
        }
        let err = config::update(|s| s.permissions.mode = m);
        self.log(
            "permission.mode",
            format!("{} → {}", old.label(), m.label()),
        );
        self.report(err, cx);
        self.toast(
            tf(
                "main.mode_toast",
                &[("mode", &m.label()), ("desc", &m.desc())],
            ),
            cx,
        );
    }

    /// Desktop notification (notify.desktop + notify.agent_blocked). Best effort: without a
    /// notification daemon the call fails silently (logged to stderr).
    pub(crate) fn notify_desktop(&self, body: &str, cx: &mut Context<Self>) {
        self.notify_kind(body, true, cx)
    }

    /// The pane is on screen in the active tab, focused, and the window is active: no need to notify.
    fn pane_visible_focused(
        &self,
        pane: &Entity<TermView>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        w.is_window_active() && pane.read(cx).focus.is_focused(w)
    }

    /// `blocked` = an agent needs the user (gated by notify.agent_blocked); otherwise a general event.
    pub(crate) fn notify_kind(&self, body: &str, blocked: bool, _cx: &mut Context<Self>) {
        let n = &config::get().notify;
        if n.sound {
            termview::play_sound();
        }
        if !n.desktop || (blocked && !n.agent_blocked) {
            return;
        }
        self.log("notify", body);
        let body = body.to_string();
        std::thread::spawn(move || show_desktop_notification(&body));
    }

    fn answer_approval(
        &mut self,
        ans: ssh_term_proto::policy_server::Answer,
        cx: &mut Context<Self>,
    ) {
        if !self.approvals.is_empty() {
            let a = self.approvals.remove(0);
            if a.reply.send(ans).is_err() {
                // the caller is gone and the request was already denied: a late answer executes nothing
                self.log(
                    "hook.approval",
                    format!("id={} late-answer-ignored (approval withdrawn)", a.id),
                );
                self.toast(t("main.approval_late").into(), cx);
            }
        }
        self.deny_reason = None;
        cx.notify();
    }

    fn answer_auth(&mut self, submit: bool, cx: &mut Context<Self>) {
        if self.auth_pending.is_empty() {
            return;
        }
        let p = self.auth_pending.remove(0);
        let val = self
            .auth_input
            .as_ref()
            .map(|i| i.read(cx).value().to_string())
            .unwrap_or_default();
        let what = match &p.kind {
            ssh::AuthKind::Password => "ssh.auth.password",
            ssh::AuthKind::Passphrase(_) => "ssh.auth.passphrase",
            ssh::AuthKind::Interactive { .. } => "ssh.auth.kbd",
        };
        // the secret itself is never logged
        self.log(
            what,
            format!(
                "{} {} save={}",
                p.label,
                if submit { "submitted" } else { "cancelled" },
                self.auth_save && submit
            ),
        );
        let interactive = matches!(p.kind, ssh::AuthKind::Interactive { .. });
        // keyboard-interactive answers may legitimately be empty and are never saved
        let ok = submit && (interactive || !val.is_empty());
        let _ = p.reply.send(if ok {
            Some((val, self.auth_save && !interactive))
        } else {
            None
        });
        self.auth_input = None;
        cx.notify();
    }

    fn answer_hostkey(&mut self, d: HostKeyDecision, cx: &mut Context<Self>) {
        if !self.hk_pending.is_empty() {
            let p = self.hk_pending.remove(0);
            let what = match d {
                HostKeyDecision::AcceptAndSave => "hostkey.accept_save",
                HostKeyDecision::AcceptOnce => "hostkey.accept_once",
                HostKeyDecision::Reject => "hostkey.reject",
            };
            self.log(
                what,
                format!("{}:{} {} {}", p.host, p.port, p.algorithm, p.fingerprint),
            );
            let _ = p.reply.send(d);
        }
        cx.notify();
    }

    // ---- overlays
    /// The settings tab is in front. A real modal (palette, host dialog, …) covers it.
    fn settings_active(&self) -> bool {
        self.settings.as_ref().is_some_and(|(_, on)| *on) && matches!(self.overlay, Overlay::None)
    }
    /// Another tab comes to the front. The settings tab stays open, it just stops being the one shown.
    pub(crate) fn leave_settings(&mut self) {
        if let Some((_, on)) = &mut self.settings {
            *on = false;
        }
    }
    /// Close the settings tab itself (its close button or Done), and log the changes made while it lived.
    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_none() {
            return;
        }
        if let Some((v, _)) = &self.settings {
            v.update(cx, |s, cx| s.flush_pending_sliders(cx));
        }
        if !self.settings_dirty.is_empty() {
            let mut paths = std::mem::take(&mut self.settings_dirty);
            paths.sort();
            paths.dedup();
            self.log("settings.change", paths.join(", "));
        }
        self.settings = None;
        self.focus_active(window, cx);
        cx.notify();
    }
    pub(crate) fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = Overlay::None;
        // Clean up any in-flight loading toast from a cancelled connection dialog
        self.toasts
            .retain(|t| !(t.key.as_deref() == Some("conn-test") && t.kind == ToastKind::Loading));
        if !self.settings_active() {
            self.focus_active(window, cx);
        }
        cx.notify();
    }
    fn upload_dropped_files(
        &mut self,
        target: SshTarget,
        dest_dir: String,
        paths: Vec<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let host_label = target.host.clone();
        let host_key = target.pool_key();
        let count = paths.len();
        self.toast_kind(
            ToastKind::Info,
            tf("term.drop_uploading", &[("n", &count), ("dir", &dest_dir)]),
            cx,
        );
        let rt = self.rt.handle().clone();
        let prompts = self.prompts.clone();
        let (tx, rx) = flume::bounded(1);
        rt.spawn(async move {
            let res: anyhow::Result<(String, usize)> = async move {
                use ssh_term_proto::sftp::{self, Queue, Side, WhenExists};
                let (conn, _) = ssh::connect_shared(&target, &prompts).await?;
                let s = conn.sftp().await?;
                let home = s.canonicalize(".".to_string()).await.unwrap_or_else(|_| "/".into());
                let resolved_dir = if dest_dir.is_empty() || dest_dir == "~" {
                    home
                } else if let Some(rest) = dest_dir.strip_prefix("~/") {
                    sftp::join(&home, rest)
                } else {
                    dest_dir
                };
                let q = Queue::default();
                let mut total_files = 0usize;
                for p in &paths {
                    let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                        continue;
                    };
                    if name.is_empty() {
                        continue;
                    }
                    let final_name = sftp::resolve_name(
                        Some(&s),
                        Side::Remote,
                        &resolved_dir,
                        &name,
                        WhenExists::KeepBoth,
                    )
                    .await
                    .unwrap_or(name);
                    let remote = sftp::join(&resolved_dir, &final_name);
                    total_files += q.push_upload_tree(&s, p, &remote).await?;
                }
                q.drain(&s).await;
                if let Some(err) = q.failure_summary() {
                    anyhow::bail!(err);
                }
                Ok((resolved_dir, total_files))
            }
            .await;
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let Ok(r) = rx.recv_async().await else { return };
            let _ = this.update(cx, |root, cx| {
                match r {
                    Ok((dir, files)) => {
                        let _ = crate::audit_log().append(
                            "sftp.drop_upload",
                            "user",
                            &format!("host={host_label} dir={dir:?} items={count} files={files}"),
                        );
                        root.toast_kind(
                            ToastKind::Success,
                            tf("term.drop_uploaded", &[("n", &files.max(count)), ("dir", &dir)]),
                            cx,
                        );
                        if let Some(dv) = &root.dir_view {
                            dv.update(cx, |d, cx| d.refresh_if_remote(&host_key, cx));
                        }
                    }
                    Err(e) => {
                        root.toast_kind(
                            ToastKind::Error,
                            tf("term.drop_upload_fail", &[("e", &format!("{e:#}"))]),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn install_agent_cli_in_terminal(
        &mut self,
        agent_id: String,
        label: String,
        command: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_context.is_remote() {
            self.switch_context(crate::remote_ctx::TargetContext::Local, window, cx);
        }
        self.tool = activity::Tool::Hosts;
        let _ = config::update(|s| s.sidebar.tool = activity::Tool::Hosts.id().into());
        let pane = self.open_pane(Spec::Local, window, cx);
        let fh = pane.read(cx).focus.clone();
        self.tabs.push(Tab {
            layout: Node::Leaf(pane.clone()),
            focused: pane.clone(),
            name: Some(tf("ag.install_tab_title", &[("name", &label)])),
            task: None,
            zoomed: None,
            context_peer: None,
        });
        self.active = self.tabs.len() - 1;
        self.leave_settings();
        self.overlay = Overlay::None;
        window.focus(&fh, cx);
        cx.notify();

        crate::pane_api::send_when_shell_ready(pane.clone(), command, cx);

        let pane_weak = pane.downgrade();
        let target_norm = (!agent_id.is_empty()).then(|| agent::normalize_id(&agent_id));
        cx.spawn(async move |this, cx| {
            for _ in 0..60 {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(3))
                    .await;
                let exited = pane_weak
                    .read_with(cx, |v, _| {
                        v.session
                            .as_ref()
                            .is_some_and(|s| s.exited.load(Ordering::Acquire))
                    })
                    .unwrap_or(true);
                let found = cx
                    .background_executor()
                    .spawn(async move { agent::refresh_installed_agent_clis() })
                    .await;
                let detected = target_norm.as_ref().is_some_and(|norm| {
                    found
                        .iter()
                        .any(|(fid, _, _)| agent::normalize_id(fid) == *norm)
                });
                let alive = this
                    .update(cx, |r, cx| {
                        if let Some((sv, _)) = &r.settings {
                            sv.update(cx, |s, cx| {
                                s.refresh_agent_install_env();
                                cx.notify();
                            });
                        }
                        if detected {
                            r.agent_hub.invalidate_sessions();
                            r.toast_kind(
                                ToastKind::Success,
                                tf("ag.install_detected", &[("name", &label)]),
                                cx,
                            );
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive || detected || exited {
                    break;
                }
            }
        })
        .detach();
    }

    pub(crate) fn open_settings(&mut self, cat: Cat, window: &mut Window, cx: &mut Context<Self>) {
        // Already a tab: bring it to the front and switch category, keeping search and edits.
        if let Some((v, on)) = &mut self.settings {
            *on = true;
            let v = v.clone();
            v.update(cx, |s, cx| s.select_category(cat, window, cx));
            cx.notify();
            return;
        }
        let names = self
            .themes
            .iter()
            .map(|t| (t.name.clone(), t.appearance == Appearance::Dark))
            .collect();
        let schemes = self
            .schemes
            .iter()
            .map(|s| (s.name.clone(), s.appearance == Appearance::Dark))
            .collect();
        let extm = self.ext_manager(cx);
        let v = cx.new(|cx| {
            let mut v = SettingsView::new(cat, names, schemes, window, cx);
            v.set_ext(extm, cx);
            v
        });
        self._subs.push(
            cx.subscribe_in(
                &v,
                window,
                |this, _, ev: &SettingsEvent, window, cx| match ev {
                    SettingsEvent::Close => this.close_settings(window, cx),
                    SettingsEvent::ApplyUpdate(rec) => this.apply_update(rec, window, cx),
                    SettingsEvent::InstallAgentCli { id, label, command } => {
                        this.install_agent_cli_in_terminal(
                            id.clone(),
                            label.clone(),
                            command.clone(),
                            window,
                            cx,
                        );
                    }
                    SettingsEvent::Toast { key, kind, msg } => match key {
                        Some(k) => this.toast_upsert(k, *kind, msg.clone(), vec![], cx),
                        None => this.toast_kind(*kind, msg.clone(), cx),
                    },
                    SettingsEvent::OpenAudit => {
                        this.leave_settings();
                        this.overlay = Overlay::Audit;
                    }
                    SettingsEvent::ThemesChanged => {
                        this.themes = theme::load_all();
                        this.schemes = theme::load_schemes(&this.themes);
                        this.apply_theme(window, cx);
                        cx.notify();
                    }
                    SettingsEvent::Preview(path) => {
                        if path == "appearance.ui_font_size" {
                            this.apply_theme(window, cx);
                            this.refresh_all(cx);
                        } else {
                            this.refresh_all(cx);
                        }
                    }
                    SettingsEvent::Changed(path) => {
                        this.settings_dirty.push(path.clone());
                        if path == "appearance.clean_mode" {
                            let on = config::get().appearance.clean_mode;
                            this.apply_clean_mode(on, cx);
                        }
                        if path == "sidebar.dock_multi" && !config::get().sidebar.dock_multi {
                            this.collapse_docks_to_latest(window, cx);
                        }
                        if matches!(
                            path.as_str(),
                            "sidebar.profile" | "sidebar.disabled_modules" | "import" | "sync"
                        ) {
                            this.ensure_active_tool_enabled(window, cx);
                        }
                        if path == "suggest.clear_history" {
                            for h in this.histories.values() {
                                h.lock().unwrap().clear();
                            }
                        }
                        this.apply_theme(window, cx);
                        this.refresh_all(cx);
                    }
                },
            ),
        );
        v.update(cx, |s, cx| s.focus_search(window, cx));
        self.settings = Some((v, true));
        cx.notify();
    }
    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.overlay, Overlay::Palette(_)) {
            return self.close_overlay(window, cx);
        }
        let hosts = self
            .host_targets()
            .into_iter()
            .map(|(e, t)| {
                let detail = match e.effective_default_connect() {
                    "rdp" => format!("RDP · {}:{}", e.host, e.effective_rdp_port()),
                    "winrm" => {
                        let scheme = if e.winrm_tls.unwrap_or(false) {
                            "WinRM HTTPS"
                        } else {
                            "WinRM"
                        };
                        format!("{scheme} · {}:{}", e.host, e.effective_winrm_port())
                    }
                    _ => t.label(),
                };
                (e.name.clone(), detail)
            })
            .collect();
        let p = cx.new(|cx| Palette::new(hosts, window, cx));
        self._subs.push(
            cx.subscribe_in(
                &p,
                window,
                |this, _, ev: &PaletteEvent, window, cx| match ev {
                    PaletteEvent::Close => this.close_overlay(window, cx),
                    PaletteEvent::Run(Item::Act(a)) => {
                        this.close_overlay(window, cx);
                        this.run(*a, window, cx);
                    }
                    PaletteEvent::Run(Item::Host(i, name, _)) => {
                        let targets = this.host_targets();
                        let picked = targets
                            .iter()
                            .find(|(e, _)| e.name == *name)
                            .or_else(|| targets.get(*i))
                            .cloned();
                        this.close_overlay(window, cx);
                        if let Some((entry, t)) = picked {
                            match entry.effective_default_connect() {
                                "rdp" => this.open_rdp_tab(&entry.name, window, cx),
                                "winrm" => this.open_host_tools_for(&entry.name, window, cx),
                                _ => this.new_tab(Spec::Ssh(t), window, cx),
                            }
                        }
                    }
                },
            ),
        );
        self.overlay = Overlay::Palette(p);
        cx.notify();
    }
    /// Look up the latest saved `SshTarget` for a host that may have just been edited.
    fn refresh_ssh_spec(&self, old: &SshTarget) -> Spec {
        let lbl = old.label();
        let all = self.host_targets();
        let fresh = all
            .iter()
            .find(|(_, x)| x.label() == lbl)
            .or_else(|| {
                all.iter()
                    .find(|(_, x)| x.host == old.host && x.port == old.port)
            })
            .map(|(_, x)| x.clone())
            .unwrap_or_else(|| old.clone());
        Spec::Ssh(fresh)
    }

    /// Replace an existing (typically failed) pane in place with a fresh connection using `spec`.
    fn reconnect_pane_with_spec(
        &mut self,
        pane: &Entity<TermView>,
        spec: Spec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.block_proxy(&spec, false, window, cx) {
            return;
        }
        let Some(ti) = self
            .tabs
            .iter()
            .position(|t| t.layout.leaves().iter().any(|x| x == pane))
        else {
            return;
        };
        let np = self.open_pane(spec, window, cx);
        let tab = &mut self.tabs[ti];
        if tab.layout.replace(pane, np.clone()) {
            if tab.focused == *pane {
                tab.focused = np.clone();
            }
            if tab.zoomed == Some(pane.entity_id()) {
                tab.zoomed = Some(np.entity_id());
            }
        }
        self.end_pane(pane, window, cx);
        let fh = np.read(cx).focus.clone();
        window.focus(&fh, cx);
        cx.notify();
    }

    fn open_host_dialog(
        &mut self,
        existing: Option<HostEntry>,
        group: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_host_dialog_for_pane(existing, group, None, window, cx);
    }

    fn open_host_dialog_for_pane(
        &mut self,
        existing: Option<HostEntry>,
        group: Option<String>,
        reconnect_pane: Option<gpui::WeakEntity<TermView>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (prompts, rt) = (self.prompts.clone(), self.rt.handle().clone());
        let d = cx.new(|cx| HostDialog::new(existing, group, prompts, rt, window, cx));
        self._subs.push(cx.subscribe_in(
            &d,
            window,
            move |this, _, ev: &HostEvent, window, cx| match ev {
                HostEvent::Saved(n) => {
                    this.log("host.save", n);
                    this.toast(tf("main.host_saved", &[("n", &n)]), cx);
                    this.close_overlay(window, cx);
                    if let Some(pane) = reconnect_pane.as_ref().and_then(|w| w.upgrade()) {
                        let all = this.host_targets();
                        let fresh = all
                            .iter()
                            .find(|(h, _)| h.name == *n)
                            .map(|(_, t)| Spec::Ssh(t.clone()))
                            .unwrap_or_else(|| match &pane.read(cx).spec {
                                Spec::Ssh(t) => this.refresh_ssh_spec(t),
                                other => other.clone(),
                            });
                        this.reconnect_pane_with_spec(&pane, fresh, window, cx);
                    }
                }
                HostEvent::Deleted(n) => {
                    this.log("host.delete", n);
                    this.toast(tf("main.host_deleted", &[("n", &n)]), cx);
                    this.close_overlay(window, cx);
                }
                HostEvent::Close => this.close_overlay(window, cx),
                HostEvent::OpenProxySettings => this.open_settings(Cat::Proxy, window, cx),
                HostEvent::OpenCredentialSettings => {
                    this.open_settings(Cat::Credentials, window, cx)
                }
                HostEvent::OpenExtensionsSettings => {
                    this.close_overlay(window, cx);
                    this.open_settings(Cat::Extensions, window, cx);
                }
                HostEvent::Toast {
                    key,
                    kind,
                    msg,
                    steps,
                } => match key {
                    Some(k) => this.toast_upsert(k, *kind, msg.clone(), steps.clone(), cx),
                    None => this.toast_kind(*kind, msg.clone(), cx),
                },
            },
        ));
        self.overlay = Overlay::Host(d);
        cx.notify();
    }

    /// Stop and remove any RDP jump-host tunnels whose listener stopped or SSH connection closed.
    fn prune_dead_rdp_tunnels(&mut self) {
        let mut dead = Vec::new();
        self.rdp_tunnels.retain(|r| {
            if r.is_conn_alive() {
                true
            } else {
                dead.push(r.clone());
                false
            }
        });
        if !dead.is_empty() {
            let rt = self.rt.handle().clone();
            rt.spawn(async move {
                for r in dead {
                    r.stop().await;
                }
            });
        }
    }

    /// Creates an embedded RDP pane for `host_name` (or a `GoneView` placeholder if deleted).
    pub(crate) fn rdp_pane(
        &mut self,
        host_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TermView> {
        let s = config::get();
        let Some(entry) = s.all_hosts().into_iter().find(|h| h.name == host_name) else {
            return self.gone_pane(
                format!("RDP · {host_name}"),
                Some(ssh_term_proto::session_store::PaneSave::Rdp {
                    host: host_name.to_string(),
                }),
                window,
                cx,
            );
        };
        let rt = self.rt.handle().clone();
        let prompts = self.prompts.clone();
        let view = cx.new(|cx| rdp_view::RdpView::new(entry, rt, prompts, cx));
        self._subs.push(cx.subscribe_in(
            &view,
            window,
            |this, _, ev: &rdp_view::RdpEvent, w, cx| match ev {
                rdp_view::RdpEvent::OpenExtensionSettings => {
                    this.open_settings(Cat::Extensions, w, cx);
                }
                rdp_view::RdpEvent::LaunchExternal(name) => {
                    this.launch_rdp_host(name, cx);
                }
                rdp_view::RdpEvent::Toast(kind, msg) => {
                    this.toast_kind(*kind, msg.clone(), cx);
                }
            },
        ));
        self.embed_pane(termview::Embed::Rdp(view), window, cx)
    }

    /// Opens (or activates) an embedded RDP tab for the named host.
    pub(crate) fn open_rdp_tab(
        &mut self,
        host_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(i) = self.tabs.iter().position(|t| {
            matches!(
                &t.layout.leaves()[0].read(cx).embed,
                Some(termview::Embed::Rdp(v)) if v.read(cx).host_name == host_name
            )
        }) {
            self.active = i;
            self.tool = activity::Tool::Hosts;
            self.leave_settings();
            self.overlay = Overlay::None;
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        let pane = self.rdp_pane(host_name, window, cx);
        self.tool = activity::Tool::Hosts;
        self.push_pane(pane, window, cx);
    }

    /// Opens (or activates) the Multi-Host Batch Execution & Fleet Health-Check workbench tab.
    pub(crate) fn open_batch_ops_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.tabs.iter().position(|t| {
            matches!(
                &t.layout.leaves()[0].read(cx).embed,
                Some(termview::Embed::BatchOps(_))
            )
        }) {
            self.active = i;
            self.tool = activity::Tool::Hosts;
            self.leave_settings();
            self.overlay = Overlay::None;
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        let rt = self.rt.handle().clone();
        let prompts = self.prompts.clone();
        let view = cx.new(|cx| batch_view::BatchView::new(rt, prompts, window, cx));
        self._subs.push(cx.subscribe(
            &view,
            |this, _, ev: &batch_view::BatchEvent, cx| match ev {
                batch_view::BatchEvent::Toast(kind, msg) => {
                    this.toast_kind(*kind, msg.clone(), cx);
                }
            },
        ));
        let pane = self.embed_pane(termview::Embed::BatchOps(view), window, cx);
        self.tool = activity::Tool::Hosts;
        self.push_pane(pane, window, cx);
    }

    /// Launch an external RDP client for the named host, opening an ephemeral SSH `-L` tunnel
    /// through the host's jump host / bastion first when configured.
    pub(crate) fn launch_rdp_host(&mut self, name: &str, cx: &mut Context<Self>) {
        use ssh_term_proto::forward::State as FwdState;
        use ssh_term_proto::rdp_launch::{self, RdpTarget};

        let s = config::get();
        let all = s.all_hosts();
        let Some(entry) = all.iter().find(|h| h.name == name).cloned() else {
            return;
        };
        if rdp_launch::detect_client().is_none() {
            self.toast_kind(ToastKind::Error, t("rdp.no_client"), cx);
            return;
        }
        let mut rdp_target = RdpTarget::from_host(&entry);
        if entry
            .credential_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
        {
            let tpls = ssh_term_proto::credentials::load_templates();
            let resolved = ssh_term_proto::credentials::resolve_host_credentials(
                &entry,
                &tpls,
                ssh::SECRETS.get(),
            );
            if rdp_target.username.is_none() {
                if let Some(u) = resolved.username {
                    rdp_target = rdp_target.with_username(u);
                }
            }
            if rdp_target.domain.is_none() {
                if let Some(d) = resolved.domain {
                    rdp_target = rdp_target.with_domain(d);
                }
            }
        }
        let ssh_target = hosts::resolve(&entry, &s.known_hosts_path(), &all, &s.ssh_opts());
        let host_name = entry.name.clone();

        if let Some(jump_target) = ssh_target.jump.as_deref().cloned() {
            self.prune_dead_rdp_tunnels();
            let jump_label = jump_target.label();
            let dest_host = rdp_target.host.trim().to_string();
            let dest_port = rdp_target.effective_port();
            if let Some(existing_port) = self.rdp_tunnels.iter().find_map(|r| {
                if r.is_conn_alive()
                    && r.spec.host == jump_label
                    && r.spec.dest_host == dest_host
                    && r.spec.dest_port == dest_port
                {
                    if let FwdState::Running { port } = r.state() {
                        return Some(port);
                    }
                }
                None
            }) {
                let tunneled = rdp_target.with_tunnel_port(existing_port);
                let endpoint = tunneled.effective_endpoint();
                let task = cx
                    .background_executor()
                    .spawn(async move { rdp_launch::launch(&tunneled) });
                cx.spawn(async move |this, cx| {
                    let res = task.await;
                    let _ = this.update(cx, |this, cx| match res {
                        Ok(cmd) => {
                            this.log(
                                "rdp.launch",
                                format!(
                                    "host={host_name} tunnel={endpoint} client={}",
                                    cmd.client.display_name()
                                ),
                            );
                            this.toast_kind(
                                ToastKind::Success,
                                tf(
                                    "rdp.launched_tunnel",
                                    &[
                                        ("client", &cmd.client.display_name()),
                                        ("endpoint", &endpoint),
                                    ],
                                ),
                                cx,
                            );
                        }
                        Err(e) => this.toast_kind(
                            ToastKind::Error,
                            tf("rdp.launch_failed", &[("e", &format!("{e:#}"))]),
                            cx,
                        ),
                    });
                })
                .detach();
                return;
            }

            self.toast_kind(
                ToastKind::Info,
                tf("rdp.tunneling", &[("host", &host_name), ("jump", &jump_label)]),
                cx,
            );
            let rt = self.rt.handle().clone();
            let prompts = self.prompts.clone();
            let (tx, rx) = flume::bounded(1);
            rt.spawn(async move {
                let res: anyhow::Result<(
                    Arc<ssh_term_proto::forward::Running>,
                    rdp_launch::LaunchCommand,
                    RdpTarget,
                )> = async move {
                    let (conn, _) = ssh::connect_shared(&jump_target, &prompts).await?;
                    let (running, tunneled) = rdp_launch::start_tunnel(conn, &rdp_target).await?;
                    let cmd = match rdp_launch::launch(&tunneled) {
                        Ok(cmd) => cmd,
                        Err(e) => {
                            running.stop().await;
                            return Err(e);
                        }
                    };
                    Ok((running, cmd, tunneled))
                }
                .await;
                let _ = tx.send(res);
            });
            cx.spawn(async move |this, cx| {
                let Ok(res) = rx.recv_async().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| match res {
                    Ok((running, cmd, tunneled)) => {
                        this.prune_dead_rdp_tunnels();
                        this.rdp_tunnels.push(running);
                        let endpoint = tunneled.effective_endpoint();
                        this.log(
                            "rdp.launch",
                            format!(
                                "host={host_name} tunnel={endpoint} client={}",
                                cmd.client.display_name()
                            ),
                        );
                        this.toast_kind(
                            ToastKind::Success,
                            tf(
                                "rdp.launched_tunnel",
                                &[
                                    ("client", &cmd.client.display_name()),
                                    ("endpoint", &endpoint),
                                ],
                            ),
                            cx,
                        );
                    }
                    Err(e) => this.toast_kind(
                        ToastKind::Error,
                        tf("rdp.launch_failed", &[("e", &format!("{e:#}"))]),
                        cx,
                    ),
                });
            })
            .detach();
            return;
        }

        let endpoint = rdp_target.effective_endpoint();
        let task = cx
            .background_executor()
            .spawn(async move { rdp_launch::launch(&rdp_target) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(cmd) => {
                    this.log(
                        "rdp.launch",
                        format!(
                            "host={host_name} endpoint={endpoint} client={}",
                            cmd.client.display_name()
                        ),
                    );
                    this.toast_kind(
                        ToastKind::Success,
                        tf(
                            "rdp.launched",
                            &[
                                ("client", &cmd.client.display_name()),
                                ("endpoint", &endpoint),
                            ],
                        ),
                        cx,
                    );
                }
                Err(e) => this.toast_kind(
                    ToastKind::Error,
                    tf("rdp.launch_failed", &[("e", &format!("{e:#}"))]),
                    cx,
                ),
            });
        })
        .detach();
    }

    fn run(&mut self, a: Action, window: &mut Window, cx: &mut Context<Self>) {
        if !a.shown() {
            return;
        }
        // a module showing its empty state has no tab of its own: tab / pane actions must not
        // reach the hidden tab of another module
        if matches!(
            a,
            Action::SplitAuto
                | Action::SplitRight
                | Action::SplitDown
                | Action::TogglePaneZoom
                | Action::ClearScrollback
                | Action::JumpPrevCommand
                | Action::JumpNextCommand
                | Action::CopyLastOutput
                | Action::QuickSelect
                | Action::ClosePane
                | Action::ToggleBroadcast
                | Action::ToggleRecording
                | Action::ClearHistory
                | Action::LaunchAgent1
                | Action::LaunchAgent2
                | Action::LaunchAgent3
        ) && !self.settings_active()
            && !self.active_in_ws(cx)
        {
            return;
        }
        match a {
            Action::CommandPalette => self.open_palette(window, cx),
            Action::OpenSettings => self.open_settings(Cat::General, window, cx),
            Action::NewLocalTab => self.new_tab(Spec::Local, window, cx),
            Action::NewHost => self.open_host_dialog(None, None, window, cx),
            Action::SplitAuto => self.split(None, window, cx),
            Action::SplitRight => self.split(Some(Dir::Vertical), window, cx),
            Action::SplitDown => self.split(Some(Dir::Horizontal), window, cx),
            Action::TogglePaneZoom => {
                if !self.settings_active() {
                    self.toggle_pane_zoom(window, cx);
                }
            }
            Action::ClearScrollback => {
                if !self.settings_active() {
                    if let Some(v) = self.focused_pane(window, cx) {
                        v.update(cx, |v, cx| v.clear_scrollback(cx));
                    }
                    self.focus_active(window, cx);
                }
            }
            Action::JumpPrevCommand => {
                if !self.settings_active() {
                    if let Some(v) = self.focused_pane(window, cx) {
                        v.update(cx, |v, cx| v.jump_command(true, cx));
                    }
                }
            }
            Action::JumpNextCommand => {
                if !self.settings_active() {
                    if let Some(v) = self.focused_pane(window, cx) {
                        v.update(cx, |v, cx| v.jump_command(false, cx));
                    }
                }
            }
            Action::CopyLastOutput => {
                if !self.settings_active() {
                    if let Some(v) = self.focused_pane(window, cx) {
                        v.update(cx, |v, cx| v.copy_last_output(cx));
                    }
                }
            }
            Action::QuickSelect => {
                if !self.settings_active() {
                    if let Some(v) = self.focused_pane(window, cx) {
                        v.update(cx, |v, cx| v.toggle_quick_select(cx));
                    }
                    self.focus_active(window, cx);
                }
            }
            Action::ClosePane => {
                if self.settings_active() {
                    self.close_settings(window, cx);
                } else {
                    self.close_pane(window, cx);
                }
            }
            Action::NextTab | Action::PrevTab => {
                // cycles inside the current module's tabs
                if self.settings_active() {
                    self.leave_settings();
                }
                self.cycle_ws_tab(a == Action::NextTab, cx);
                self.focus_active(window, cx);
            }
            Action::CycleTheme => self.cycle_theme(window, cx),
            Action::ThemeSystem => {
                self.report(config::update(|s| s.appearance.theme = "system".into()), cx);
                self.apply_theme(window, cx);
                self.refresh_all(cx);
            }
            Action::CyclePermissionMode => {
                let mut m = config::get().permissions.mode.next();
                if let Some(o) = ssh_term_proto::managed::get() {
                    for _ in 0..3 {
                        if o.mode_allowed(m) {
                            break;
                        }
                        m = m.next();
                    }
                }
                self.set_mode(m, cx);
            }
            Action::ModeAsk => self.set_mode(Mode::Ask, cx),
            Action::ModePlan => self.set_mode(Mode::Plan, cx),
            Action::ModeAuto => self.set_mode(Mode::Auto, cx),
            Action::OpenSftp => self.open_sftp_tab(None, None, None, window, cx),
            Action::OpenHostTools => self.toggle_host_dock(window, cx),
            Action::BatchOps => self.open_batch_ops_tab(window, cx),
            Action::OpenPortForward => {
                let tg = self.ssh_target_for_tools(cx);
                self.open_ports_tab(tg, window, cx);
            }
            Action::OpenAi => self.toggle_dock(SideDock::Ai, window, cx),
            Action::OpenSnippets => self.toggle_dock(SideDock::Snippets, window, cx),
            Action::OpenHistory => self.toggle_dock(SideDock::History, window, cx),
            Action::OpenDirectory => self.toggle_dir_dock(window, cx),
            Action::OpenMcp => self.toggle_mcp_dock(window, cx),
            Action::LaunchAgent1 => self.launch_agent(0, window, cx),
            Action::LaunchAgent2 => self.launch_agent(1, window, cx),
            Action::LaunchAgent3 => self.launch_agent(2, window, cx),
            Action::ToggleBroadcast => self.toggle_broadcast(false, cx),
            Action::ToggleRecording => self.toggle_recording(window, cx),
            Action::PlayRecording => self.modal = Some(Modal::Recordings),
            Action::SnapshotLayout => {
                if self.push_snapshot("manual", cx) {
                    self.toast(t("snap.saved").into(), cx);
                }
            }
            Action::RollbackLayout => self.modal = Some(Modal::Snapshots),
            Action::QuickStart => {
                let dir = self
                    .focused_pane(window, cx)
                    .and_then(|p| p.read(cx).shell_cwd())
                    .unwrap_or_else(dir_view::local_home);
                self.modal = Some(Modal::QuickStart { dir });
            }
            Action::AiCommand => {
                if let Some(v) = self.focused_pane(window, cx) {
                    v.update(cx, |v, cx| v.ai_from_line(cx));
                }
                self.focus_active(window, cx);
            }
            Action::OpenAudit => {
                self.audit_verify = None;
                self.overlay = Overlay::Audit;
            }
            Action::ToolHosts
            | Action::ToolSftp
            | Action::ToolDatabase
            | Action::ToolRedis
            | Action::ToolDocker
            | Action::ToolPorts
            | Action::ToolTools
            | Action::ToolBrew
            | Action::ToolAgents
            | Action::ToolRemote => {
                if let Some(t) =
                    activity::Tool::from_action_for_context(a, &self.active_context)
                {
                    self.select_tool(t, window, cx);
                }
            }
            Action::AgentNextAttention => self.jump_attention(true, window, cx),
            Action::AgentPrevAttention => self.jump_attention(false, window, cx),
            Action::AgentSelect1 => self.select_running_agent_slot(0, window, cx),
            Action::AgentSelect2 => self.select_running_agent_slot(1, window, cx),
            Action::AgentSelect3 => self.select_running_agent_slot(2, window, cx),
            Action::AgentSelect4 => self.select_running_agent_slot(3, window, cx),
            Action::AgentSelect5 => self.select_running_agent_slot(4, window, cx),
            Action::AgentSelect6 => self.select_running_agent_slot(5, window, cx),
            Action::AgentSelect7 => self.select_running_agent_slot(6, window, cx),
            Action::AgentSelect8 => self.select_running_agent_slot(7, window, cx),
            Action::AgentSelect9 => self.select_running_agent_slot(8, window, cx),
            Action::ToggleAgentChanges => self.toggle_agent_changes_dock(window, cx),
            Action::NewAgentTask => self.open_new_task_dialog(window, cx),
            Action::ToggleBottomPanel => self.toggle_bottom(None, cx),
            Action::NewDbConnection => self.open_db_dialog(None, window, cx),
            Action::OpenAbout => self.open_settings(Cat::About, window, cx),
            Action::ClearHistory => {
                for h in self.histories.values() {
                    h.lock().unwrap().clear();
                }
                let dir = data_dir().join("history");
                if let Ok(d) = std::fs::read_dir(&dir) {
                    for e in d.flatten() {
                        let _ = std::fs::write(e.path(), "");
                    }
                }
                self.toast(t("ui.command_suggestion_history_cleared").into(), cx);
            }
            Action::ToggleSidebar => self.toggle_sidebar(cx),
            Action::ToggleCleanMode => {
                let next = !config::get().appearance.clean_mode;
                self.apply_clean_mode(next, cx);
            }
            Action::ToggleRightRail => {
                self.report(
                    config::update(|s| s.sidebar.right_rail_hidden = !s.sidebar.right_rail_hidden),
                    cx,
                );
            }
            Action::ToggleStatusbar => {
                self.report(
                    config::update(|s| s.terminal.show_statusbar = !s.terminal.show_statusbar),
                    cx,
                );
            }
            Action::ToggleCwdBar => {
                self.report(
                    config::update(|s| s.terminal.show_cwd = !s.terminal.show_cwd),
                    cx,
                );
            }
            Action::SettingsPermissions => self.open_settings(Cat::Permissions, window, cx),
            Action::SettingsAppearance => self.open_settings(Cat::Appearance, window, cx),
            Action::SettingsTerminal => self.open_settings(Cat::Terminal, window, cx),
            Action::SettingsSsh => self.open_settings(Cat::Ssh, window, cx),
            Action::SettingsKeys => self.open_settings(Cat::Keys, window, cx),
            // ⌘Q / 菜单「退出」：走和关闭窗口同一条确认路径（有运行中的 Agent 时先问一句）。
            Action::Quit => {
                if self.should_close(window, cx) {
                    self.log("app.quit", "quit command");
                    window.remove_window();
                    cx.quit();
                }
            }
        }
        cx.notify();
    }

    fn host_targets(&self) -> Vec<(HostEntry, SshTarget)> {
        config::resolved_hosts().as_ref().clone()
    }
}

pub(crate) fn sync_component_theme(th: &Theme, cx: &mut App) {
    use gpui_component::{Theme as CTheme, ThemeMode};
    CTheme::change(
        if th.appearance == Appearance::Dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        None,
        cx,
    );
    let th = th.clone();
    CTheme::update(cx, move |t| {
        t.colors.background = theme::input_bg();
        t.colors.foreground = c(th.text);
        t.colors.border = theme::divider();
        t.colors.input = theme::divider();
        t.colors.ring = c(th.accent).opacity(0.68);
        t.colors.caret = c(th.accent);
        t.colors.primary = c(th.accent);
        t.colors.primary_foreground = theme::on_accent();
        t.colors.muted_foreground = c(th.overlay1).opacity(0.78);
        t.colors.accent = c(th.surface0);
        t.colors.accent_foreground = c(th.text);
        t.colors.selection = c(th.accent).opacity(0.3);
        t.colors.switch = c(th.surface2);
        t.colors.switch_thumb = gpui::white();
        t.tokens.slider_bar = c(th.accent).into();
        t.tokens.slider_thumb = gpui::white().into();
        t.colors.popover = theme::overlay_card_bg(1.0);
        t.colors.popover_foreground = c(th.text);
        theme::set_ui_size(config::get().appearance.ui_font_size);
        t.font_size = px(config::get().appearance.ui_font_size.clamp(10., 20.));
        t.font_family = theme::ui_font();
        t.radius = px(6.);
        t.focus_ring = false;
        t.shadow = false;
    });
    cx.refresh_windows();
}

impl Root {
    /// Current directory of the focused terminal, as a clickable path, plus the host readout at the
    /// right. Sits in the card's bottom corner band so the rounded edge stays covered.
    /// Local panes always get the bar: when the shell's directory is unknown (no OSC 7 / 9;9 yet and
    /// no process probe) the path area shows the home directory instead of hiding the whole bar.
    fn cwd_bar(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        // 路径和主机负载只属于「主机 / 终端」。其它模块有自己的位置信息，不借用这条栏。
        if self.tool != activity::Tool::Hosts || !self.active_in_ws(cx) {
            return None;
        }
        let pane = self.focused_pane(window, cx);
        if pane.as_ref().is_some_and(|p| p.read(cx).embedded()) {
            return None;
        }
        if !config::get().cwd_bar_visible() {
            return None;
        }
        let local = pane
            .as_ref()
            .is_some_and(|p| matches!(p.read(cx).spec, termview::Spec::Local));
        let cwd = pane
            .as_ref()
            .and_then(|p| p.read(cx).shell_cwd())
            .filter(|p| !p.is_empty())
            .or_else(|| {
                local.then(|| {
                    std::env::var("HOME")
                        .or_else(|_| std::env::var("USERPROFILE"))
                        .unwrap_or_else(|_| "~".into())
                })
            });
        let crumbs = cwd.as_deref().map(termview::cwd_crumbs).unwrap_or_default();
        let stats = pane.as_ref().and_then(|p| {
            let spec = p.read(cx).spec.clone();
            self.host_stats_el(&spec, cx)
        });
        if crumbs.is_empty() && stats.is_none() {
            return None;
        }
        let mut row = div()
            .id("cwd-bar")
            .h(px(26.))
            .flex_shrink_0()
            .px_3()
            .flex()
            .items_center()
            .gap(px(ui::SP_2))
            // 与终端内容之间一条极细分隔线，底色略深一层且保持半透一致
            .bg(theme::bar_bg())
            .border_t_1()
            .border_color(crate::theme::divider())
            .rounded_bl(px(card_layout::CARD_RADIUS - 1.))
            .rounded_br(px(card_layout::CARD_RADIUS - 1.));
        // 每一段用共用的 ui::crumb / ui::crumb_sep（与 SFTP 路径栏同一套）：固定高度、图标与文字同行居中，
        // 文字按真实字体度量上提，避免 GPUI 行盒把字形压低（见 ui::text_lift）。根目录只画磁盘图标，不再显示「/」。
        let mut crumb_row = div()
            .id("cwd-crumbs")
            .h_full()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .overflow_x_scroll();
        let last = crumbs.len().saturating_sub(1);
        for (i, (label, path)) in crumbs.into_iter().enumerate() {
            if i > 0 {
                crumb_row = crumb_row.child(ui::crumb_sep());
            }
            let pane = pane.clone();
            let (lead, text) = if i == 0 {
                (
                    IconName::HardDrive,
                    (label != "/").then(|| SharedString::from(label)),
                )
            } else {
                (IconName::Folder, Some(SharedString::from(label)))
            };
            crumb_row = crumb_row.child(
                ui::crumb(("cwd", i), Some(lead), text, i == last)
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        let Some(pane) = pane.clone() else { return };
                        let path = path.clone();
                        pane.update(cx, |v, cx| v.cd_to(&path, cx));
                    }),
            );
        }
        row = row
            .child(crumb_row)
            .children(stats)
            .child(
                div()
                    .id("cwd-hide")
                    .size(px(18.))
                    .rounded(px(ui::R_SM))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .opacity(0.55)
                    .hover(|d| d.opacity(1.0).bg(theme::hover_bg()))
                    .tooltip(crate::ui::tip(t("ui.hide_bar")))
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _w, cx| {
                        this.report(config::update(|s| s.terminal.show_cwd = false), cx);
                        cx.notify();
                    }))
                    .child(icon(IconName::X, ui::IC_XS, c(cur().overlay0))),
            );
        Some(row.into_any_element())
    }

    fn render_node(
        &self,
        tab: usize,
        node: &Node<Entity<TermView>>,
        path: Vec<bool>,
        th: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            Node::Leaf(p) => {
                let pg = SharedString::from(format!("pane-g-{}", p.entity_id()));
                let embedded = p.read(cx).embedded();
                let pane_count = self
                    .tabs
                    .get(tab)
                    .map(|t| t.layout.leaves().len())
                    .unwrap_or(0);
                let is_zoomed = self
                    .tabs
                    .get(tab)
                    .and_then(|t| t.zoomed_pane())
                    .is_some_and(|zp| zp.entity_id() == p.entity_id());
                let is_agent_tab = self
                    .tabs
                    .get(tab)
                    .is_some_and(|t| Self::tab_module(t, cx) == activity::Tool::Agents);
                let is_focused_pane = self
                    .tabs
                    .get(tab)
                    .is_some_and(|t| t.focused.entity_id() == p.entity_id());
                let show_split_hdr = !embedded && is_agent_tab && pane_count > 1;

                let mut body = div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .overflow_hidden()
                    .child(p.clone());

                // new split pane: brief fade-in overlay (no size animation, so the PTY is resized only once)
                if !motion::reduced() && pane_count > 1 {
                    body = body.child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .bg(c(th.bg))
                            .with_animation(
                                ("pane-in", p.entity_id().as_u64() as usize),
                                gpui::Animation::new(motion::ms(motion::APPEAR_MS))
                                    .with_easing(gpui::ease_out_quint()),
                                |d, t| d.opacity(1. - t),
                            ),
                    );
                }
                if !cx.has_active_drag() {
                    if !embedded && pane_count > 1 {
                        if is_focused_pane {
                            body = body.child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size_full()
                                    .rounded(px(ui::R_SM))
                                    .border_1()
                                    .border_color(c(th.accent).opacity(0.32)),
                            );
                        } else if config::get().terminal.dim_unfocused_pane {
                            let veil_alpha = if th.appearance == theme::Appearance::Dark {
                                0.16
                            } else {
                                0.10
                            };
                            body = body.child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size_full()
                                    .rounded(px(ui::R_SM))
                                    .bg(c(th.crust).opacity(veil_alpha)),
                            );
                        }
                    }
                    // For non-agent tabs (or zoomed restore button), keep hover pane actions;
                    // Agent split tabs render a clean non-overlapping slim header bar above instead.
                    let show_actions =
                        !embedded && !show_split_hdr && config::get().pane_actions_visible();
                    if show_actions || (is_zoomed && !show_split_hdr) {
                        let has_agent_binding = {
                            let v = p.read(cx);
                            v.resolved_agent_id().is_some() || v.agent_session_id.is_some()
                        };
                        let header_kind =
                            tabs_ui::pane_header_kind(is_agent_tab, has_agent_binding, pane_count);
                        body = body.child(self.pane_header(
                            p,
                            pg.clone(),
                            pane_count,
                            is_zoomed,
                            show_actions,
                            header_kind,
                            cx,
                        ));
                    }
                }

                let mut d = div()
                    .relative()
                    .group(pg)
                    .flex_1()
                    .size_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden();

                if show_split_hdr {
                    let (is_ag, hdr_icon, hdr_label) = {
                        let v = p.read(cx);
                        let is_ag = agent_ui::is_agent_pane_view(v);
                        if is_ag {
                            let aid = v.agent_id().or_else(|| v.resolved_agent_id());
                            let ic = aid
                                .as_deref()
                                .map(|a| file_icon::agent_color_icon(a, ui::IC_XS))
                                .unwrap_or_else(|| {
                                    ui::icon_svg("shellax/agent.svg", ui::IC_XS, c(th.accent))
                                        .into_any_element()
                                });
                            let lbl = aid
                                .as_deref()
                                .map(|a| agent::display_name(a).to_string())
                                .unwrap_or_else(|| t("tool.agents").to_string());
                            (true, ic, lbl)
                        } else {
                            let cwd = v
                                .shell_cwd()
                                .or_else(|| v.initial_cwd.clone())
                                .map(|s| agent_ui::abbreviate_home(&s))
                                .unwrap_or_else(|| v.title.to_string());
                            (
                                false,
                                icon(IconName::Terminal, ui::IC_XS, c(th.overlay1))
                                    .into_any_element(),
                                cwd,
                            )
                        }
                    };
                    let p_focus = p.clone();
                    let p_close = p.clone();
                    let p_split_v = p.clone();
                    let p_zoom = p.clone();
                    let mut hdr = div()
                        .id((
                            SharedString::from(format!("ag-ph-{}", p.entity_id())),
                            0usize,
                        ))
                        .h(px(22.))
                        .flex_shrink_0()
                        .px(px(ui::SP_2))
                        .bg(theme::sub_bg())
                        .border_b_1()
                        .border_color(theme::divider())
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.focus_pane_anywhere(&p_focus, w, cx);
                        }))
                        .child(hdr_icon)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .font_family(if is_ag {
                                    theme::ui_font()
                                } else {
                                    ui::mono_family()
                                })
                                .text_size(px(ui::fs_caption()))
                                .font_weight(if is_focused_pane {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_focused_pane {
                                    c(th.text)
                                } else {
                                    c(th.subtext)
                                })
                                .child(hdr_label),
                        );
                    if !is_ag {
                        hdr = hdr
                            .child(
                                ui::icon_button(
                                    (
                                        SharedString::from(format!("ag-ph-sp-{}", p.entity_id())),
                                        1usize,
                                    ),
                                    IconName::Columns2,
                                    ui::IconBtn::Sm,
                                    t("ui.split_left_right"),
                                )
                                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation()
                                })
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    cx.stop_propagation();
                                    this.focus_pane_anywhere(&p_split_v, w, cx);
                                    this.split(Some(Dir::Vertical), w, cx);
                                    cx.notify();
                                })),
                            )
                            .child(
                                ui::icon_button(
                                    (
                                        SharedString::from(format!("ag-ph-zm-{}", p.entity_id())),
                                        2usize,
                                    ),
                                    if is_zoomed {
                                        IconName::Minimize2
                                    } else {
                                        IconName::Maximize2
                                    },
                                    ui::IconBtn::Sm,
                                    if is_zoomed {
                                        t("ui.restore_pane_zoom")
                                    } else {
                                        t("ui.toggle_pane_zoom")
                                    },
                                )
                                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation()
                                })
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    cx.stop_propagation();
                                    this.focus_pane_anywhere(&p_zoom, w, cx);
                                    this.toggle_pane_zoom(w, cx);
                                })),
                            )
                            .child(
                                ui::icon_button_state(
                                    (
                                        SharedString::from(format!("ag-ph-x-{}", p.entity_id())),
                                        3usize,
                                    ),
                                    IconName::X,
                                    ui::IconBtn::Sm,
                                    t("ui.close_pane"),
                                    false,
                                    true,
                                )
                                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation()
                                })
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    cx.stop_propagation();
                                    this.close_pane_entity(&p_close, w, cx);
                                })),
                            );
                    }
                    d = d.child(hdr);
                }

                d = d.child(body);
                if cx.has_active_drag() && self.tabs.len() > 1 {
                    // drop zones for a dragged tab: left/right quarter, top/bottom half of the middle (PRD US-03)
                    for (i, edge) in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom]
                        .into_iter()
                        .enumerate()
                    {
                        let z = div()
                            .id(SharedString::from(format!(
                                "dz-{tab}-{}-{i}",
                                p.entity_id()
                            )))
                            .absolute();
                        let z = match edge {
                            Edge::Left => z.top_0().left_0().h_full().w(gpui::relative(0.25)),
                            Edge::Right => z.top_0().right_0().h_full().w(gpui::relative(0.25)),
                            Edge::Top => z
                                .top_0()
                                .left(gpui::relative(0.25))
                                .w(gpui::relative(0.5))
                                .h(gpui::relative(0.5)),
                            Edge::Bottom => z
                                .bottom_0()
                                .left(gpui::relative(0.25))
                                .w(gpui::relative(0.5))
                                .h(gpui::relative(0.5)),
                        };
                        let target = p.clone();
                        d = d.child(
                            z.drag_over::<TabDrag>(|st, _, _, _| {
                                st.bg(c(cur().accent).opacity(0.28))
                            })
                            .on_drop(cx.listener(
                                move |this, dd: &TabDrag, w, cx| {
                                    this.drop_tab_by_key(dd.key, target.clone(), edge, w, cx)
                                },
                            )),
                        );
                    }
                }
                d.into_any_element()
            }
            Node::Split { dir, ratio, a, b } => {
                let vertical = *dir == Dir::Vertical;
                let id = SharedString::from(format!(
                    "split-{tab}-{}",
                    path.iter()
                        .map(|b| if *b { '1' } else { '0' })
                        .collect::<String>()
                ));
                let d = div()
                    .id(id.clone())
                    .flex_1()
                    .size_full()
                    .flex()
                    .overflow_hidden();
                let d = if vertical { d.flex_row() } else { d.flex_col() };
                let (pa, pb) = {
                    let mut x = path.clone();
                    x.push(false);
                    let mut y = path.clone();
                    y.push(true);
                    (x, y)
                };
                let first = div()
                    .flex()
                    .overflow_hidden()
                    .flex_shrink_0()
                    .child(self.render_node(tab, a, pa, th, cx));
                let first = if vertical {
                    first.h_full().w(gpui::relative(*ratio))
                } else {
                    first.w_full().h(gpui::relative(*ratio))
                };
                let second = div()
                    .flex_1()
                    .flex()
                    .overflow_hidden()
                    .child(self.render_node(tab, b, pb, th, cx));
                let drag = DividerDrag {
                    tab,
                    path: path.clone(),
                };
                // 1px hairline; 5px hit area; thickens (3px accent) on hover / while dragging
                let dg = SharedString::from(format!("{id}-dg"));
                let dragging = cx.has_active_drag()
                    && self
                        .drag_div
                        .as_ref()
                        .is_some_and(|(t, p)| *t == tab && *p == path);
                let line = div()
                    .bg(if dragging {
                        c(th.accent)
                    } else {
                        theme::divider()
                    })
                    .group_hover(dg.clone(), |s| s.bg(c(cur().accent).opacity(0.75)));
                let line = if vertical {
                    line.h_full()
                        .w(px(if dragging { 3. } else { 1. }))
                        .group_hover(dg.clone(), |s| s.w(px(3.)))
                } else {
                    line.w_full()
                        .h(px(if dragging { 3. } else { 1. }))
                        .group_hover(dg.clone(), |s| s.h(px(3.)))
                };
                let divider = div()
                    .id(SharedString::from(format!("{id}-div")))
                    .group(dg)
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(!theme::glass_enabled(), |d| d.bg(c(theme::scheme().bg)))
                    .child(line)
                    .on_drag(drag, |d: &DividerDrag, _, _, cx| cx.new(|_| d.clone()));
                let divider = if vertical {
                    divider.w(px(5.)).h_full().cursor_col_resize()
                } else {
                    divider.h(px(5.)).w_full().cursor_row_resize()
                };
                let me_path = path.clone();
                d.on_drag_move(cx.listener(
                    move |this, ev: &gpui::DragMoveEvent<DividerDrag>, _w, cx| {
                        let dd = ev.drag(cx).clone();
                        if dd.path != me_path || dd.tab != tab {
                            return;
                        }
                        let b = ev.bounds;
                        let r = if vertical {
                            (ev.event.position.x - b.left()) / b.size.width
                        } else {
                            (ev.event.position.y - b.top()) / b.size.height
                        };
                        this.drag_div = Some((tab, dd.path.clone()));
                        if let Some(t) = this.tabs.get_mut(tab) {
                            if t.layout.set_ratio(&dd.path, r) {
                                cx.notify();
                            }
                        }
                    },
                ))
                .child(first)
                .child(divider)
                .child(second)
                .into_any_element()
            }
        }
    }
}

pub(crate) fn state_color(st: AgentState, th: &Theme) -> Hsla {
    match st {
        AgentState::Working => c(th.warning),
        AgentState::Blocked => c(th.error),
        AgentState::Done => c(th.success),
        AgentState::Idle => c(th.success),
        AgentState::Unknown => c(th.overlay1),
    }
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_workspace(cx);
        if self.dock_tool_loaded != Some(self.tool) {
            self.sync_docks_for_tool(window, cx);
        }
        ui::prime_text_lift(window, ui::fs_small());
        // live language switch: refresh placeholders of long-lived inputs
        let lang = ssh_term_proto::i18n::current() as u8;
        if self.lang_seen != lang {
            self.lang_seen = lang;
            let bg = cx
                .background_executor()
                .spawn(async move { ssh_term_proto::ext::reload() });
            cx.spawn(async move |this, cx| {
                bg.await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
            self.host_search.update(cx, |s, cx| {
                s.set_placeholder(t("ui.search_hosts"), window, cx)
            });
            // the native menu is built from these strings; rebuild it in the new language.
            // Deferred: set_menus talks to AppKit, so keep it out of the paint pass.
            cx.defer(|cx| app_menu::refresh(cx));
        }
        let th = cur();
        let s = config::get();
        if !cx.has_active_drag() {
            self.drag_div = None;
            self.save_sb_width();
            self.save_ai_width();
            self.save_bottom_h();
            self.save_dock_split();
        }
        self.probe_os(cx);
        // appearance.opacity: macOS uses Blurred (NSVisualEffectView frosted glass) when toggled on
        let op = theme::window_opacity();
        let want = if op >= 0.999 {
            gpui::WindowBackgroundAppearance::Opaque
        } else if cfg!(target_os = "macos") {
            gpui::WindowBackgroundAppearance::Blurred
        } else {
            gpui::WindowBackgroundAppearance::Transparent
        };
        if self.bg_seen != Some(want) {
            self.bg_seen = Some(want);
            window.set_background_appearance(want);
        }
        let ui = s.appearance.ui_font_size.clamp(10., 20.);
        if self.ui_size_seen != ui {
            self.ui_size_seen = ui;
            theme::set_ui_size(ui);
            gpui_component::Theme::global_mut(cx).font_size = px(ui);
            cx.refresh_windows();
        }
        // Settings is a tab of its own. It stays in the tab strip while other tabs are in front,
        // and only its close button (or Done) drops it.
        let settings_tab = self.settings.clone();
        let settings_on = self.settings_active();

        // 标签栏即标题栏：没有单独的标题行。标签间隙、“+”右侧空白是窗口拖动区。
        let mac = chrome::style() == chrome::Style::Mac;
        let me = cx.entity().downgrade();
        let win_ctl = chrome::window_controls("winctl", window, move |w, cx| {
            let _ = me.update(cx, |r, cx| {
                if r.should_close(w, cx) {
                    w.remove_window();
                    cx.quit();
                }
            });
        });

        // Modern lifted pill tabs: clean elevated fill + subtle 1px hairline border.
        // Never draw a dark drop shadow behind translucent dark pills (GPUI paints shadows behind
        // the full interior, which makes translucent pills look dark and sunken).
        let dark_ui = th.appearance == theme::Appearance::Dark;
        let glass_on = theme::glass_enabled();
        let pill_bg = if dark_ui {
            if glass_on {
                gpui::white().opacity(0.11)
            } else {
                theme::elevated_surface()
            }
        } else if glass_on {
            gpui::white().opacity(0.84)
        } else {
            gpui::white()
        };
        let pill_border = if dark_ui {
            gpui::white().opacity(if glass_on { 0.11 } else { 0.09 })
        } else {
            gpui::black().opacity(0.085)
        };
        let pill_shadow: Option<Vec<gpui::BoxShadow>> = (!dark_ui && !glass_on).then(|| {
            vec![gpui::BoxShadow {
                color: gpui::black().opacity(0.045),
                offset: gpui::point(px(0.), px(1.)),
                blur_radius: px(2.),
                spread_radius: px(0.),
                inset: false,
            }]
        });
        let hover_bg = theme::hover_bg();
        // Hairline separator between inactive tabs (must stay non-draggable for window move).
        let gap = |sep: bool| {
            div()
                .w(px(6.))
                .h(px(26.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .when(sep, |d| {
                    d.child(div().w(px(1.)).h(px(12.)).bg(theme::divider()))
                })
        };
        // 标签行没有自己的底色，直接落在窗口外层背景上
        let mut row = chrome::drag_region(div().id("tabbar"))
            .h(px(chrome::TAB_H))
            .flex_shrink_0()
            .flex()
            .items_center()
            .overflow_hidden();
        let show_left_col = !settings_on;
        let hide_left_strip = s.left_strip_auto_hide();
        let in_agent_mode = !settings_on && self.tool == activity::Tool::Agents;
        // In Agent workbench mode, hide the redundant terminal global statusbar and nearly-empty
        // right icon strip: Agent actions (Companion Terminal / Changes / History) live directly in
        // the title bar and Agent footer so the conversation canvas breathes cleanly edge-to-edge.
        let show_right_rail = !settings_on && !in_agent_mode && !s.right_rail_hidden();
        let show_statusbar = !settings_on && !in_agent_mode && s.statusbar_visible();
        let show_bottom = !settings_on && self.bottom_open;
        // 侧栏收起后标签栏左移贴近红黄绿按钮：仅在左侧活动栏仍保留时扣除其宽度，否则留出完整红绿灯宽度；
        // 打开设置时左侧工作区壳层整体隐藏，顶栏同样让出完整红绿灯宽度。
        let collapsed_pad = if !show_left_col || hide_left_strip {
            chrome::LIGHTS_W
        } else {
            (chrome::LIGHTS_W - activity::STRIP_W - CARD_GAP).max(4.)
        };
        let sb_open = self.sidebar_visible && self.tool != activity::Tool::Remote;
        let remote_in_logo = show_left_col && sb_open && self.active_context.is_remote();
        row = if mac && !chrome::NATIVE_LIGHTS && (!show_left_col || !sb_open) {
            row.child(self.lights(window, cx))
        } else if mac && chrome::NATIVE_LIGHTS {
            let p_sb = if show_left_col && sb_open {
                self.sb_reveal
                    .as_ref()
                    .map_or(1., |r| r.progress())
                    .clamp(0., 1.)
            } else {
                0.
            };
            row.pl(px(2. + (collapsed_pad - 2.) * (1. - p_sb)))
        } else if !show_left_col || (hide_left_strip && !sb_open) {
            row.pl(px(card_layout::EDGE_GAP))
        } else {
            row.pl(px(4.))
        };
        self.tab_reorder_pending = false;
        let mut tabbar = div()
            .id("tab-scroll")
            .h_full()
            .min_w_0()
            .flex_shrink(1.)
            .flex()
            .items_center()
            .overflow_x_scroll()
            .track_scroll(&self.tab_scroll)
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_drop(cx.listener(|this, _dd: &TabDrag, _, cx| {
                this.tab_reorder_pending = false;
                this.tab_order_save_seq = this.tab_order_save_seq.wrapping_add(1);
                this.save_layout(cx);
                cx.notify();
            }));
        row = row
            .child(
                ui::icon_button(
                    "sb-collapse",
                    IconName::PanelLeft,
                    ui::IconBtn::Lg,
                    t("ui.show_hide_sidebar"),
                )
                .mr(px(4.))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, _w, cx| {
                    this.toggle_sidebar(cx);
                    cx.notify();
                })),
            )
            .when(!remote_in_logo, |d| {
                d.children(self.render_remote_context_pill(window, cx))
            });
        // base titles first, so identical ones can get a " (2)", " (3)" suffix
        let base_titles: Vec<SharedString> = self
            .tabs
            .iter()
            .map(|t| {
                let panes = t.layout.leaves();
                if let Some(auto) = self.resolve_auto_tab_title(t, cx) {
                    if panes.len() > 1 {
                        return format!("{auto} +{}", panes.len() - 1).into();
                    }
                    return auto.into();
                }
                match &t.name {
                    Some(n) => n.clone().into(),
                    None => {
                        let first = if Self::tab_module(t, cx) == activity::Tool::Agents {
                            let primary = Self::primary_agent_pane(t, cx);
                            let fv = primary.read(cx);
                            fv.agent_label()
                                .map(|(n, _)| SharedString::from(n))
                                .or_else(|| {
                                    fv.pending_agent_resume
                                        .as_ref()
                                        .map(|p| SharedString::from(agent::display_name(&p.agent_id)))
                                })
                                .unwrap_or_else(|| pane_label(panes[0].read(cx), cx))
                        } else {
                            pane_label(panes[0].read(cx), cx)
                        };
                        if panes.len() > 1 {
                            format!("{first} +{}", panes.len() - 1).into()
                        } else {
                            first
                        }
                    }
                }
            })
            .collect();
        let ws_mod = self.tool.workspace();
        let is_agent_ws = ws_mod == activity::Tool::Agents;
        let mut shown = 0usize;
        for (i, t) in self.tabs.iter().enumerate() {
            if Self::tab_module(t, cx) != ws_mod || !self.tab_in_active_context(t) {
                continue;
            }
            shown += 1;
            let active = i == self.active && !settings_on && self.active_in_ws(cx);
            let renaming_this = self.tab_rename.as_ref().is_some_and(|(j, _)| *j == i);
            let panes = t.layout.leaves();
            let tab_key = panes[0].entity_id();
            let tab_key_id = tab_key.as_u64() as usize;
            let nth = base_titles[..i]
                .iter()
                .enumerate()
                .filter(|&(j, x)| {
                    Self::tab_module(&self.tabs[j], cx) == ws_mod
                        && self.tab_in_active_context(&self.tabs[j])
                        && *x == base_titles[i]
                })
                .count();
            let title: SharedString = if nth > 0 {
                format!("{} ({})", base_titles[i], nth + 1).into()
            } else {
                base_titles[i].clone()
            };
            let tab_proj = is_agent_ws.then(|| self.agent_tab_project(t, cx)).flatten();
            let has_proj = tab_proj.is_some();
            let tab_w = if has_proj { AGENT_TAB_W } else { TAB_W };
            let tab_min_w = if has_proj { AGENT_TAB_MIN_W } else { TAB_MIN_W };
            let tab_att = attention::tab_attention_state(t, cx);
            let att_note = match tab_att {
                Some(AgentState::Blocked) => {
                    Some(ssh_term_proto::i18n::t("ag.needs_input").to_string())
                }
                Some(AgentState::Done) => {
                    Some(ssh_term_proto::i18n::t("ag.done_unread").to_string())
                }
                _ => None,
            };
            let ssh_tip: Option<String> = match &panes[0].read(cx).spec {
                Spec::Ssh(st) => Some(st.label()),
                _ => None,
            };
            enum TabTip {
                Standard(String),
                FullPath(String),
            }
            let tip: Option<TabTip> = match (&tab_proj, ssh_tip, att_note) {
                (Some((_, full_dir)), Some(ssh), Some(att)) => {
                    Some(TabTip::FullPath(format!("{att} · {ssh}\n{full_dir}")))
                }
                (Some((_, full_dir)), Some(ssh), None) => {
                    Some(TabTip::FullPath(format!("{ssh}\n{full_dir}")))
                }
                (Some((_, full_dir)), None, Some(att)) => {
                    Some(TabTip::FullPath(format!("{att}\n{full_dir}")))
                }
                (Some((_, full_dir)), None, None) => Some(TabTip::FullPath(full_dir.clone())),
                (None, Some(ssh), Some(att)) => Some(TabTip::Standard(format!("{att} · {ssh}"))),
                (None, Some(ssh), None) => Some(TabTip::Standard(ssh)),
                (None, None, Some(att)) => Some(TabTip::Standard(att)),
                (None, None, None) => None,
            };
            // hairline separator only between two inactive tabs
            if shown > 1 {
                tabbar = tabbar.child(gap(!active && (settings_on || i != self.active + 1)));
            }
            let tg = SharedString::from(format!("tab-g-{tab_key_id}"));
            let mut tabel = div()
                .id(("tab", tab_key_id))
                .relative()
                .group(tg.clone())
                .h(px(26.))
                .min_w(px(tab_min_w))
                .max_w(px(tab_w))
                .when(renaming_this, |d| d.w(px(tab_w)))
                .flex_shrink(1.)
                .pl(px(9.))
                .pr(px(5.))
                .rounded(px(ui::R_MD))
                .border_1()
                .border_color(if active {
                    pill_border
                } else {
                    gpui::transparent_black()
                })
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .when(active, |d| {
                    d.bg(pill_bg)
                        .when_some(pill_shadow.clone(), |d, sh| d.shadow(sh))
                })
                .when(!renaming_this, |d| {
                    d.when_some(tip, |d, tip| match tip {
                        TabTip::FullPath(p) => d.tooltip(crate::ui::tip_full(p)),
                        TabTip::Standard(s) => d.tooltip(crate::ui::tip(s)),
                    })
                })
                .when(!active, |d| {
                    d.hover(move |s| s.bg(hover_bg).text_color(c(cur().text)))
                })
                .on_click(cx.listener({
                    let title = title.to_string();
                    move |this, ev: &gpui::ClickEvent, w, cx| {
                        if this
                            .tabs
                            .get(i)
                            .is_some_and(|t| Self::tab_module(t, cx) == activity::Tool::Agents)
                        {
                            this.set_agent_session_open(true);
                        }
                        this.active = i;
                        // Switching to a terminal tab only puts it in front; the settings tab stays open.
                        this.leave_settings();
                        if ev.click_count() >= 2 {
                            this.start_rename(i, title.clone(), w, cx);
                        } else {
                            this.focus_active(w, cx);
                        }
                        cx.notify();
                    }
                }))
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.tab_menu_at = std::time::Instant::now();
                        this.tab_menu = Some((i, ev.position));
                        cx.notify();
                    }),
                )
                .on_mouse_down(gpui::MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(
                    gpui::MouseButton::Middle,
                    cx.listener(move |this, _, w, cx| {
                        cx.stop_propagation();
                        this.close_tab(i, w, cx);
                    }),
                )
                .child({
                    // small status/kind icon: attention status takes precedence over terminal / ssh / sftp
                    let (ic, col) = match tab_att {
                        Some(AgentState::Blocked) => (IconName::CircleAlert, c(th.error)),
                        Some(AgentState::Done) => (IconName::CircleCheck, c(th.success)),
                        _ => {
                            let v = panes[0].read(cx);
                            let ic = if matches!(v.embed, Some(termview::Embed::Kv(_))) {
                                IconName::Database
                            } else if matches!(v.embed, Some(termview::Embed::Tool(_))) {
                                IconName::PencilRuler
                            } else if matches!(v.embed, Some(termview::Embed::Brew(_))) {
                                IconName::Beer
                            } else if matches!(v.embed, Some(termview::Embed::Port(_))) {
                                IconName::ArrowLeftRight
                            } else if matches!(v.embed, Some(termview::Embed::Rdp(_))) {
                                IconName::Monitor
                            } else if matches!(v.embed, Some(termview::Embed::BatchOps(_))) {
                                IconName::ListChecks
                            } else if v.embed.is_some() {
                                IconName::Container
                            } else if v.db.is_some() {
                                IconName::Database
                            } else if v.sftp.is_some() {
                                IconName::FolderSync
                            } else if matches!(v.spec, Spec::Ssh(_)) {
                                IconName::Server
                            } else {
                                IconName::SquareTerminal
                            };
                            let col = if active { c(th.accent) } else { c(th.subtext) };
                            (ic, col)
                        }
                    };
                    icon(ic, ui::IC_SM, col)
                })
                .when(!renaming_this, |d| {
                    d.when_some(tab_proj.as_ref(), |d, (short_proj, _)| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .max_w(px((ui::fs_caption() * 5.8).round()))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(ui::R_SM))
                                .bg(if active {
                                    c(th.accent).opacity(0.16)
                                } else {
                                    c(th.text).opacity(0.07)
                                })
                                .text_color(if active {
                                    c(th.accent)
                                } else {
                                    c(th.subtext)
                                })
                                .text_size(px(ui::fs_caption()))
                                .font_weight(FontWeight::MEDIUM)
                                .child(short_proj.clone()),
                        )
                    })
                })
                .child(
                    div()
                        .min_w_0()
                        .when(renaming_this, |d| d.flex_1())
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(ui::fs_body()))
                        .text_color(if active || tab_att.is_some() {
                            c(th.text)
                        } else {
                            c(th.subtext)
                        })
                        .when(active || tab_att.is_some(), |d| d.font_weight(FontWeight::MEDIUM))
                        .child(match &self.tab_rename {
                            Some((j, inp)) if *j == i => gpui_component::Sizable::with_size(
                                gpui_component::input::Input::new(inp).appearance(false),
                                gpui_component::Size::XSmall,
                            )
                            .into_any_element(),
                            _ => title.clone().into_any_element(),
                        }),
                );
            let drag = TabDrag {
                key: tab_key,
                title: title.clone(),
            };
            if !renaming_this {
                tabel = tabel.on_drag(drag, |d: &TabDrag, _, _, cx| cx.new(|_| d.clone()));
            }
            tabel = tabel
                .on_drag_move::<TabDrag>(cx.listener(move |this, ev: &gpui::DragMoveEvent<TabDrag>, _, cx| {
                    let drag_key = ev.drag(cx).key;
                    if drag_key == tab_key || this.tab_reorder_pending {
                        return;
                    }
                    let pos = ev.event.position;
                    if pos.x < ev.bounds.left()
                        || pos.x > ev.bounds.right()
                        || pos.y > ev.bounds.bottom() + px(6.)
                    {
                        return;
                    }
                    let Some(src) = this
                        .tabs
                        .iter()
                        .position(|t| t.layout.leaves()[0].entity_id() == drag_key)
                    else {
                        return;
                    };
                    let Some(dst) = this
                        .tabs
                        .iter()
                        .position(|t| t.layout.leaves()[0].entity_id() == tab_key)
                    else {
                        return;
                    };
                    let center_x = ev.bounds.left() + ev.bounds.size.width * 0.5;
                    if (src < dst && pos.x >= center_x) || (src > dst && pos.x <= center_x) {
                        this.reorder_tab_by_key(drag_key, dst, false, cx);
                    }
                }))
                .on_drop(cx.listener(move |this, dd: &TabDrag, _, cx| {
                    this.tab_reorder_pending = false;
                    if let Some(dst) = this
                        .tabs
                        .iter()
                        .position(|t| t.layout.leaves()[0].entity_id() == tab_key)
                    {
                        this.reorder_tab_by_key(dd.key, dst, true, cx);
                    }
                }));
            // trailing slot: attention / SSH status dot at rest, close × on hover or when active
            let (_, scol) = panes[0].read(cx).status(&th);
            let att_dot_col = match tab_att {
                Some(AgentState::Blocked) => Some(c(th.error)),
                Some(AgentState::Done) => Some(c(th.success)),
                _ => None,
            };
            let dot_col = att_dot_col.or_else(|| {
                (!panes[0].read(cx).embedded()
                    && scol != c(th.success)
                    && matches!(panes[0].read(cx).spec, Spec::Ssh(_)))
                .then_some(scol)
            });
            tabel = tabel.child(
                div()
                    .relative()
                    .size(px(18.))
                    .flex_shrink_0()
                    .when(!active, |d| {
                        d.when_some(dot_col, |d, dcol| {
                            d.child(
                                div()
                                    .absolute()
                                    .top(px(6.))
                                    .left(px(6.))
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(dcol)
                                    .group_hover(tg.clone(), |s| s.invisible()),
                            )
                        })
                    })
                    .child(
                        div()
                            .id(("close", tab_key_id))
                            .absolute()
                            .top_0()
                            .left_0()
                            .size(px(18.))
                            .rounded(px(ui::R_SM))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(!active, |d| {
                                d.invisible().group_hover(tg.clone(), |s| s.visible())
                            })
                            .hover(|s| s.bg(theme::hover_bg()))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                cx.stop_propagation();
                                this.close_tab(i, w, cx);
                            }))
                            .child(icon(IconName::X, ui::IC_XS, c(th.overlay1))),
                    ),
            );
            // tab appear: fade + grow from a narrow pill (keyed by the first pane, so reorders don't replay it)
            let tabel: AnyElement = if motion::reduced() {
                tabel.into_any_element()
            } else {
                tabel
                    .with_animation(
                        ("tab-in", panes[0].entity_id().as_u64() as usize),
                        gpui::Animation::new(motion::ms(motion::APPEAR_MS))
                            .with_easing(gpui::ease_out_quint()),
                        move |d, t| d.opacity(t).min_w(px(tab_min_w * t)),
                    )
                    .into_any_element()
            };
            // 选中态只切换底色，不包额外的动画外层：外层会改变元素路径，使“出现”动画对新旧两个选中标签重播而闪烁。
            tabbar = tabbar.child(tabel);
        }
        // Settings tab (not a session): it sits after the terminals and borrows the tab look, but
        // stays out of `tabs`, so layout restore, broadcast and SSH actions never see it. It lives
        // until its own close button, exactly like a terminal tab.
        if settings_tab.is_some() {
            let tg = SharedString::from("settings-tab-g");
            if !self.tabs.is_empty() {
                tabbar = tabbar.child(gap(!settings_on && self.active + 1 != self.tabs.len()));
            }
            tabbar = tabbar.child(
                div()
                    .id("settings-tab")
                    .group(tg.clone())
                    .h(px(26.))
                    .min_w(px(TAB_MIN_W))
                    .max_w(px(TAB_W))
                    .flex_shrink(1.)
                    .pl(px(9.))
                    .pr(px(5.))
                    .rounded(px(ui::R_MD))
                    .border_1()
                    .border_color(if settings_on {
                        pill_border
                    } else {
                        gpui::transparent_black()
                    })
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(settings_on, |d| {
                        d.bg(pill_bg)
                            .when_some(pill_shadow.clone(), |d, sh| d.shadow(sh))
                    })
                    .when(!settings_on, |d| {
                        d.hover(move |s| s.bg(hover_bg).text_color(c(cur().text)))
                    })
                    .on_click(cx.listener(|this, _, w, cx| this.open_settings(Cat::General, w, cx)))
                    .child(icon(
                        IconName::Settings,
                        ui::IC_SM,
                        if settings_on {
                            c(th.accent)
                        } else {
                            c(th.subtext)
                        },
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(ui::fs_body()))
                            .text_color(if settings_on {
                                c(th.text)
                            } else {
                                c(th.subtext)
                            })
                            .when(settings_on, |d| d.font_weight(FontWeight::MEDIUM))
                            .child(t("ui.settings")),
                    )
                    .child(
                        div()
                            .id("settings-tab-close")
                            .size(px(18.))
                            .rounded(px(ui::R_SM))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(!settings_on, |d| {
                                d.invisible().group_hover(tg, |s| s.visible())
                            })
                            .hover(|s| s.bg(theme::hover_bg()))
                            .on_click(cx.listener(|this, _, w, cx| {
                                cx.stop_propagation();
                                this.close_settings(w, cx);
                            }))
                            .child(icon(IconName::X, ui::IC_XS, c(th.overlay1))),
                    ),
            );
        }
        let hide_tabs = !settings_on && self.nav_tabs_hidden();

        if hide_tabs {
            // Navigator-style modules (Agent, Homebrew, Tools, Ports): hide duplicate top tabs
            // while the left navigator sidebar is open; show a clean context breadcrumb + centered
            // Command Center pill instead. Collapsing the left sidebar automatically restores tabs.
            let active_tab = self
                .active_in_ws(cx)
                .then(|| self.tabs.get(self.active))
                .flatten();
            let mut crumb = div()
                .ml(px(6.))
                .min_w_0()
                .max_w(px(420.))
                .flex()
                .items_center()
                .gap(px(6.));
            if is_agent_ws {
                let agent_ic: AnyElement = active_tab
                    .and_then(|t| {
                        let primary = Self::primary_agent_pane(t, cx);
                        let fv = primary.read(cx);
                        fv.agent_id().or_else(|| fv.resolved_agent_id())
                    })
                    .map(|aid| file_icon::agent_color_icon(&aid, ui::IC_SM))
                    .unwrap_or_else(|| {
                        ui::icon_svg("shellax/agent.svg", ui::IC_SM, c(th.accent))
                            .into_any_element()
                    });
                crumb = crumb.child(agent_ic);
                if let Some(tab) = active_tab {
                    if let Some((proj_lbl, full_dir)) = self.agent_tab_project(tab, cx) {
                        crumb = crumb
                            .child(
                                div()
                                    .id("title-ag-proj")
                                    .flex_shrink_0()
                                    .max_w(px(140.))
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .text_size(px(ui::fs_body()))
                                    .text_color(c(th.subtext))
                                    .tooltip(ui::tip(full_dir))
                                    .child(proj_lbl),
                            )
                            .child(icon(IconName::ChevronRight, ui::IC_XS, c(th.overlay0)));
                    }
                    let title_text = base_titles
                        .get(self.active)
                        .cloned()
                        .unwrap_or_else(|| SharedString::from(t("tool.agents")));
                    crumb = crumb.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(th.text))
                            .child(title_text),
                    );
                    if let Some(st) = tab.focused.read(cx).agent_label().map(|(_, s)| s) {
                        let dot: Option<AnyElement> = match st {
                            agent::AgentState::Working => Some(ui::spinning_icon(
                                "title-ag-spin",
                                IconName::LoaderCircle,
                                ui::IC_XS,
                                c(th.accent),
                            )),
                            agent::AgentState::Blocked => Some(
                                div()
                                    .size(px(6.))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(c(th.error))
                                    .into_any_element(),
                            ),
                            agent::AgentState::Done => Some(
                                div()
                                    .size(px(6.))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(c(th.success))
                                    .into_any_element(),
                            ),
                            _ => None,
                        };
                        crumb = crumb.children(dot);
                    }
                } else {
                    crumb = crumb.child(
                        div()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(th.text))
                            .child(t("tool.agents")),
                    );
                }
            } else {
                let mod_ic: AnyElement = match self.tool {
                    activity::Tool::Tools => {
                        ui::icon_svg("shellax/db/toolbox.svg", ui::IC_SM, c(th.subtext))
                            .into_any_element()
                    }
                    other => icon(other.icon(), ui::IC_SM, c(th.subtext)).into_any_element(),
                };
                crumb = crumb.child(mod_ic).child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(ui::fs_body()))
                        .text_color(if active_tab.is_some() {
                            c(th.subtext)
                        } else {
                            c(th.text)
                        })
                        .when(active_tab.is_none(), |d| d.font_weight(FontWeight::MEDIUM))
                        .child(self.tool.label()),
                );
                if let Some(title_text) = active_tab
                    .and_then(|_| base_titles.get(self.active))
                    .filter(|s| s.as_ref() != self.tool.label())
                {
                    crumb = crumb
                        .child(icon(IconName::ChevronRight, ui::IC_XS, c(th.overlay0)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_size(px(ui::fs_body()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(th.text))
                                .child(title_text.clone()),
                        );
                }
            }
            if active_tab.is_some() {
                let close_idx = self.active;
                let close_tip = if is_agent_ws {
                    t("ag.close_session")
                } else {
                    t("tab.close")
                };
                crumb = crumb.child(
                    ui::icon_button(
                        "title-crumb-close",
                        IconName::X,
                        ui::IconBtn::Sm,
                        close_tip,
                    )
                    .ml(px(2.))
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, w, cx| {
                        cx.stop_propagation();
                        this.close_tab(close_idx, w, cx);
                    })),
                );
            }

            row = row.child(crumb).child(
                chrome::drag_spacer("title-spacer")
                    .min_w(px(chrome::MIN_DRAG_W))
                    .flex_shrink_0()
                    .flex_grow(1.),
            );
        } else {
            // Overflowing tabs: show clickable hidden-tab count pills on left/right edges when
            // `tab_scroll` overflows instead of forcing users to hunt with a horizontal scrollbar.
            let max_x = f32::from(self.tab_scroll.max_offset().x);
            let off_x = (-f32::from(self.tab_scroll.offset().x)).max(0.0);
            let total_tabs = shown + usize::from(settings_tab.is_some());
            let avg_tab_w = (if is_agent_ws { AGENT_TAB_MIN_W } else { TAB_MIN_W }).max(84.0);
            let left_hidden = if max_x > 4.0 && off_x > 8.0 {
                ((off_x / avg_tab_w).round() as usize).clamp(1, total_tabs.saturating_sub(1).max(1))
            } else {
                0
            };
            let rem_right = (max_x - off_x).max(0.0);
            let right_hidden = if max_x > 4.0 && rem_right > 8.0 {
                ((rem_right / avg_tab_w).round() as usize)
                    .clamp(1, total_tabs.saturating_sub(1).max(1))
            } else {
                0
            };
            let make_overflow_pill = |id: &'static str, left: bool, n: usize| {
                let step = (avg_tab_w * 2.0).max(180.0);
                let pill = div()
                    .id(id)
                    .h(px(22.))
                    .px(px(6.))
                    .mx(px(2.))
                    .flex_shrink_0()
                    .rounded(px(ui::R_SM))
                    .bg(theme::hover_bg())
                    .border_1()
                    .border_color(theme::divider())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::selected_bg()))
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .text_size(px(ui::fs_caption()))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c(th.subtext))
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        let cur_off = (-f32::from(this.tab_scroll.offset().x)).max(0.0);
                        let max_off = f32::from(this.tab_scroll.max_offset().x).max(0.0);
                        let next = if left {
                            (cur_off - step).max(0.0)
                        } else {
                            (cur_off + step).min(max_off)
                        };
                        this.tab_scroll.set_offset(gpui::point(px(-next), px(0.)));
                        cx.notify();
                    }));
                if left {
                    pill.child(icon(IconName::ChevronLeft, ui::IC_XS, c(th.overlay1)))
                        .child(n.to_string())
                } else {
                    pill.child(n.to_string())
                        .child(icon(IconName::ChevronRight, ui::IC_XS, c(th.overlay1)))
                }
            };
            // "+" then the empty title-bar area (window drag / double-click maximize / Windows snap),
            // then the window's own min / max / close buttons (Windows/Linux style, PRD 5.23)
            row = row
                .when(left_hidden > 0, |d| {
                    d.child(make_overflow_pill("tab-ov-left", true, left_hidden))
                })
                .child(tabbar)
                .when(right_hidden > 0, |d| {
                    d.child(make_overflow_pill("tab-ov-right", false, right_hidden))
                })
                .child(
                    ui::icon_button("new-tab", IconName::Plus, ui::IconBtn::Lg, t("ui.new_tab"))
                        .ml(px(2.))
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, ev: &gpui::ClickEvent, w, cx| {
                            // 菜单刚被“点击外部”关闭（就是这次点击）时不再重新打开，实现开关切换
                            if this.new_menu.is_some()
                                || this.new_menu_closed.elapsed()
                                    < std::time::Duration::from_millis(250)
                            {
                                this.new_menu = None;
                                cx.notify();
                                return;
                            }
                            // other modules: "+" opens that module's own kind of tab
                            if this.new_module_tab(w, cx) {
                                return;
                            }
                            let p = ev.position();
                            this.open_new_menu(gpui::point(p.x - px(14.), p.y + px(18.)), w, cx);
                        })),
                )
                .child(
                    chrome::drag_spacer("title-spacer")
                        .min_w(px(chrome::MIN_DRAG_W))
                        .flex_shrink_0()
                        .flex_grow(1.),
                );
        }
        if in_agent_mode {
            let active_ag_tab = self
                .active_in_ws(cx)
                .then(|| self.tabs.get(self.active))
                .flatten()
                .filter(|t| Self::tab_module(t, cx) == activity::Tool::Agents);
            if let Some(tab) = active_ag_tab {
                let leaves = tab.layout.leaves();
                let primary = Self::primary_agent_pane(tab, cx);
                let companion_pane = leaves
                    .iter()
                    .find(|p| !agent_ui::is_agent_pane_view(p.read(cx)))
                    .cloned();
                let has_companion = companion_pane.is_some();
                row = row.child(
                    ui::icon_button_state(
                        "title-ag-term",
                        IconName::Terminal,
                        ui::IconBtn::Lg,
                        t("ag.open_terminal_here_tip"),
                        has_companion,
                        false,
                    )
                    .mr(px(2.))
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, w, cx| {
                        cx.stop_propagation();
                        if let Some(ref comp) = companion_pane {
                            this.focus_pane_anywhere(comp, w, cx);
                        } else {
                            this.open_agent_companion_terminal(&primary, w, cx);
                        }
                    })),
                );
            }
            let changes_on = self.dock_agent_changes;
            row = row.child(
                ui::icon_button_state(
                    "title-ag-changes",
                    IconName::FolderGit,
                    ui::IconBtn::Lg,
                    crate::sidebar::action_tip(
                        t("ag.changes_dock_tip"),
                        &Action::ToggleAgentChanges.binding(),
                    ),
                    changes_on,
                    false,
                )
                .mr(px(2.))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, w, cx| {
                    cx.stop_propagation();
                    this.toggle_agent_changes_dock(w, cx);
                })),
            );
            let hist_on = self.dock_agent_hist;
            row = row.child(
                ui::icon_button_state(
                    "title-ag-hist",
                    IconName::Clock,
                    ui::IconBtn::Lg,
                    t("ag.history_dock_tip"),
                    hist_on,
                    false,
                )
                .mr(px(2.))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, w, cx| {
                    cx.stop_propagation();
                    this.toggle_agent_history_dock(w, cx);
                })),
            );
        }
        row = row.child(
            ui::icon_button(
                "title-palette",
                IconName::Command,
                ui::IconBtn::Lg,
                crate::sidebar::action_tip(
                    t("ui.command_palette"),
                    &Action::CommandPalette.binding(),
                ),
            )
            .mr(px(2.))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, w, cx| this.run(Action::CommandPalette, w, cx))),
        );
        let clean_on = s.appearance.clean_mode;
        row = row.child(
            ui::icon_button_state(
                "title-clean",
                if clean_on { IconName::Eye } else { IconName::EyeOff },
                ui::IconBtn::Lg,
                crate::sidebar::action_tip(t("ui.clean_mode"), &Action::ToggleCleanMode.binding()),
                clean_on,
                false,
            )
            .mr(px(2.))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, w, cx| this.run(Action::ToggleCleanMode, w, cx))),
        );
        let gear_on = self.settings_active();
        row = row.child(
            ui::icon_button_state(
                "title-settings",
                IconName::Settings,
                ui::IconBtn::Lg,
                crate::sidebar::action_tip(t("ui.settings"), &Action::OpenSettings.binding()),
                gear_on,
                false,
            )
            .mr(px(4.))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, w, cx| {
                if this.settings_active() {
                    this.leave_settings();
                    this.focus_active(w, cx);
                    cx.notify();
                } else {
                    this.run(Action::OpenSettings, w, cx);
                }
            })),
        );
        row = match win_ctl {
            Some(wc) => row.child(wc),
            None => row.pr(px(8.)),
        };

        let workspace = if settings_on {
            settings_tab.unwrap().0.into_any_element()
        } else if self.tool == activity::Tool::Remote {
            self.render_remote_hub(window, cx)
        } else if self.active_in_ws(cx) {
            let tab = &self.tabs[self.active];
            if let Some(zp) = tab.zoomed_pane() {
                self.render_node(self.active, &Node::Leaf(zp), vec![], &th, cx)
            } else {
                self.render_node(self.active, &tab.layout, vec![], &th, cx)
            }
        } else {
            self.ws_empty(cx)
        };
        let cwd_bar = if settings_on || self.tool == activity::Tool::Remote {
            None
        } else if self.tool == activity::Tool::Agents {
            (!s.appearance.clean_mode && self.active_in_ws(cx)).then(|| self.agent_center_bar(cx))
        } else {
            self.cwd_bar(window, cx)
        };
        // 所有模块共用同一张内容卡片（本身无内边距）：模块内容区自带 card_layout::CARD_PAD 间距（也让圆角露出卡片背景），
        // 路径栏在内容区之外，左右贴满卡片边缘
        // 面板动画期间内容区按动画开始时的宽度冻结，只裁切不重排；动画结束再一次性按新宽度布局（终端同步改一次尺寸）
        let animating = self.sb_reveal.is_some() || self.dock_reveal.is_some();
        if !animating {
            self.freeze_w = None;
        } else if self.freeze_w.is_none() && self.center_w.get() > 1. {
            self.freeze_w = Some(self.center_w.get());
        }
        let measure = {
            let w = self.center_w.clone();
            gpui::canvas(
                move |b, _, _| w.set(f32::from(b.size.width)),
                |_, _, _, _| {},
            )
            .absolute()
            .size_full()
        };
        let frozen = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .when_some(self.freeze_w, |d, w| d.w(px(w)).flex_shrink_0())
            .child(workspace);
        let center = card_layout::content_card("center")
            .when(settings_on, |d| d.bg(theme::settings_card_bg()))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .when(!settings_on, |d| {
                        d.p(px(card_layout::CARD_PAD))
                            .when(cwd_bar.is_some(), |d| d.pb_0())
                    })
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .child(measure)
                            .child(frozen),
                    ),
            )
            .children(cwd_bar);

        // 当前模块没有自己的标签时，不要把藏在后面的终端主机名、尺寸和历史带出来。
        let session = (!settings_on && self.active_in_ws(cx))
            .then(|| self.focused_pane(window, cx))
            .flatten();
        let (status, scolor, dims, title, hist) = match session {
            Some(p) => {
                let v = p.read(cx);
                let (st, col) = v.status(&th);
                if let Some(e) = &v.embed {
                    (
                        st,
                        col,
                        String::new(),
                        SharedString::from(e.crumbs(cx)),
                        String::new(),
                    )
                } else if let Some(dbv) = &v.db {
                    // database pane: connection › database › schema › table instead of terminal info
                    // the pane's own status (rows loaded, time, server version) lives here, not in a footer strip
                    let d = dbv.read(cx);
                    (
                        st,
                        col,
                        d.status_line(),
                        SharedString::from(d.crumbs()),
                        String::new(),
                    )
                } else if self.tool == activity::Tool::Hosts && !v.embedded() {
                    let d = v
                        .session
                        .as_ref()
                        .map(|s| {
                            let z = s.size();
                            format!("{}×{}", z.cols, z.rows)
                        })
                        .unwrap_or_default();
                    let n = v.history.lock().unwrap().len();
                    (
                        st,
                        col,
                        d,
                        shown_title(v),
                        tf("main.history_n", &[("n", &n)]),
                    )
                } else {
                    (
                        st,
                        col,
                        String::new(),
                        SharedString::from(""),
                        String::new(),
                    )
                }
            }
            None => (
                "—",
                c(th.overlay0),
                String::new(),
                SharedString::from(""),
                String::new(),
            ),
        };
        let theme_label = if s.appearance.theme == "system" {
            tf(
                "main.theme_system",
                &[("name", &theme::display_name(&th.name))],
            )
        } else {
            theme::display_name(&th.name)
        };
        let sb_btn = |id: &'static str| {
            div()
                .id(id)
                .px(px(6.))
                .h(px(card_layout::STATUS_BTN_H))
                .rounded(px(ui::R_SM))
                .flex()
                .items_center()
                .gap(px(4.))
                .cursor_pointer()
                .hover(|s| s.bg(crate::theme::hover_bg()).text_color(c(cur().text)))
        };
        let sb_dot = || {
            div()
                .size(px(2.5))
                .rounded_full()
                .bg(c(th.overlay0).opacity(0.45))
                .flex_shrink_0()
        };
        // 状态栏：极简静默底栏，自身上下各含 EDGE_GAP (4px) 对称留白（与顶部标签栏对称）
        let remote_sb_ctx = self.active_context.remote().cloned();
        let statusbar = show_statusbar.then(|| {
            let (sb_ic, sb_ic_col, sb_lbl, sb_tip) = if let Some(rc) = &remote_sb_ctx {
                (
                    IconName::Globe,
                    c(th.accent),
                    tf("remote.status_term_btn", &[("alias", &rc.alias)]),
                    tf(
                        "remote.status_term_tip",
                        &[("alias", &rc.alias), ("os", &rc.os)],
                    ),
                )
            } else {
                (
                    IconName::SquareTerminal,
                    c(th.overlay1),
                    t("ui.local_terminal").to_string(),
                    t("ui.local_terminal").to_string(),
                )
            };
            div()
                .id("statusbar")
                .group("statusbar")
                .h(px(card_layout::STATUS_H))
                .pl_3()
                .pr_2()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_size(px(ui::fs_caption()))
                .text_color(theme::muted_text())
                .child(
                    sb_btn("sb-local")
                        .tooltip(crate::ui::tip(sb_tip))
                        .on_click(cx.listener(|this, _, w, cx| this.new_tab(Spec::Local, w, cx)))
                        .child(icon(sb_ic, ui::IC_XS, sb_ic_col))
                        .child(sb_lbl),
                )
                .when_some(remote_sb_ctx, |d, rc| {
                    let path_lbl = if rc.path_kind == "direct" {
                        t("remote.path_direct")
                    } else {
                        t("remote.path_relay")
                    };
                    let rtt_lbl = rc
                        .rtt_ms
                        .map(|ms| format!(" {ms}ms"))
                        .unwrap_or_default();
                    d.child(sb_dot()).child(
                        div()
                            .text_color(c(th.accent))
                            .child(format!("{path_lbl}{rtt_lbl}")),
                    )
                })
                .child(sb_dot())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(div().size(px(6.)).rounded_full().bg(scolor))
                        .child(status),
                )
                .when(!title.is_empty(), |d| {
                    d.child(sb_dot()).child(
                        div()
                            .min_w_0()
                            .max_w(px(360.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(c(th.subtext))
                            .child(title),
                    )
                })
                .child(div().flex_1())
                .children(self.update_status_chip(cx))
                .when(!hist.is_empty(), |d| d.child(hist).child(sb_dot()))
                .when(!dims.is_empty(), |d| {
                    d.child(div().font_family(ui::mono_family()).child(dims))
                        .child(sb_dot())
                })
                .child(div().font_family(ui::mono_family()).child("UTF-8"))
                .child(sb_dot())
                .child(
                    sb_btn("theme-btn")
                        .on_click(cx.listener(|this, _, w, cx| this.cycle_theme(w, cx)))
                        .child(icon(IconName::Palette, ui::IC_XS, c(th.overlay1)))
                        .child(theme_label),
                )
                .child(
                    sb_btn("sb-hide")
                        .ml(px(-4.))
                        .px(px(3.))
                        .invisible()
                        .group_hover("statusbar", |s| s.visible())
                        .tooltip(crate::ui::tip(t("ui.hide_bar")))
                        .on_click(cx.listener(|this, _, _w, cx| {
                            this.report(config::update(|s| s.terminal.show_statusbar = false), cx);
                            cx.notify();
                        }))
                        .child(icon(IconName::X, ui::IC_XS, c(th.overlay0))),
                )
        });

        // 顶层：活动图标栏 + 工具窗口（全高）| 右列 [标签栏 / 内容 / 底部工具窗口]
        let mut content = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_row()
            .items_stretch()
            .gap(px(CARD_GAP));
        if self.sb_reveal.is_some() {
            window.request_animation_frame();
        }
        if show_left_col {
            let strip = self.activity_strip(cx).into_any_element();
            // 宽度跟着进度从 0（隐藏图标栏时）或 STRIP_W 收到面板全宽，内容保持全宽被裁切（不淡入淡出），旁边的内容区一起让位。
            // 展开状态与动画中图标栏结构完全一致，收起且开启隐藏图标栏时连同 36px 活动栏一起让出空间。
            // 「ShellAX」只放在面板上方，随面板一起被裁掉。
            let open = self.sidebar_visible && self.tool != activity::Tool::Remote;
            let p = if open {
                self.sb_reveal
                    .as_ref()
                    .map(|r| r.progress())
                    .unwrap_or(1.)
                    .clamp(0., 1.)
            } else {
                0.
            };
            let w = self.sb_width;
            let left_w = if hide_left_strip {
                (activity::STRIP_W + w) * p
            } else {
                activity::STRIP_W + w * p
            };
            if left_w > 0.5 || !hide_left_strip {
                let remote_logo = open
                    .then(|| self.render_remote_logo_switcher(window, cx))
                    .flatten();
                let has_remote_logo = remote_logo.is_some();
                let head_inner = if mac {
                    // macOS 原生风格：红黄绿按钮旁保持干净留白（Linear / Zed 风格，不堆叠冗余应用名）；远程态在旁渲染轻量化远程切换器
                    let lights = if open {
                        self.lights(window, cx)
                    } else {
                        div()
                            .w(px(chrome::LIGHTS_W))
                            .flex_shrink_0()
                            .into_any_element()
                    };
                    div()
                        .h_full()
                        .w(px(activity::STRIP_W + w))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .child(lights)
                        .when_some(remote_logo, |d, el| d.child(el))
                } else if let Some(el) = remote_logo {
                    div()
                        .h_full()
                        .w(px(activity::STRIP_W + w))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .child(div().w(px(activity::STRIP_W)).h_full().flex_shrink_0())
                        .child(el)
                } else {
                    let name = div()
                        .text_size(px(ui::fs_body()))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c(th.text))
                        .whitespace_nowrap()
                        .child("ShellAX");
                    let title = div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .pl(px(12.))
                        .child(crate::file_icon::brand_icon(ui::IC_MD))
                        .child(name);
                    div()
                        .h_full()
                        .w(px(activity::STRIP_W + w))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .child(div().w(px(activity::STRIP_W)).h_full().flex_shrink_0())
                        .child(title)
                }
                .when(!has_remote_logo, |d| {
                    d.child(chrome::drag_spacer("sb-drag"))
                });
                let head = chrome::drag_region(div().id("sb-chrome"))
                    .h(px(chrome::TAB_H))
                    .w_full()
                    .flex_shrink_0()
                    .overflow_hidden()
                    .window_control_area(gpui::WindowControlArea::Drag)
                    .child(head_inner);
                let mut body_row = div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .flex()
                    .flex_row()
                    .child(strip);
                if open {
                    let sb = self.tool_panel(window, cx);
                    body_row = body_row.child(
                        div()
                            .h_full()
                            .w(px(w))
                            .flex_shrink_0()
                            .flex()
                            .flex_col()
                            .when(!show_statusbar, |d| d.pb(px(card_layout::EDGE_GAP)))
                            .child(sb),
                    );
                }
                content = content.child(
                    div()
                        .h_full()
                        .w(px(left_w))
                        .min_w(px(0.))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .child(head)
                        .child(body_row),
                );
            } else {
                content = content.pl(px(card_layout::EDGE_GAP));
            }
        } else {
            let _ = crate::attention::summary_and_sync_badge(self, cx);
            content = content.pl(px(card_layout::EDGE_GAP));
        }
        // 右侧栏自己带左侧间隙，并让间隙跟着栏宽一起收掉，避免收起结束时缝突然消失
        let mut work = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_row()
            .child(center);
        if !settings_on {
            if !self.clean_docks_hidden {
                if let Some(col) = self.dock_column(window, cx) {
                    work = work.child(col);
                }
            } else {
                self.dock_shown = false;
            }
        }
        let work_pb = if show_bottom {
            card_layout::CARD_GAP
        } else if !show_statusbar {
            card_layout::EDGE_GAP
        } else {
            0.
        };
        let work_row = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_row()
            .items_stretch()
            .when(work_pb > 0., |d| d.pb(px(work_pb)))
            .when(!show_right_rail, |d| d.pr(px(card_layout::EDGE_GAP)))
            .child(work)
            .when(show_right_rail, |d| d.child(self.tool_rail(cx)));
        let mut right = div()
            .id("right-col")
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(row)
            .child(work_row);
        if show_bottom {
            right = right
                .on_drag_move(cx.listener(
                    |this, ev: &gpui::DragMoveEvent<activity::BottomResize>, _w, cx| {
                        let h = (f32::from(ev.bounds.bottom() - ev.event.position.y)
                            - (CARD_GAP + 2.))
                            .clamp(120., 600.);
                        if (h - this.bottom_h).abs() >= 1.0 {
                            this.bottom_h = h;
                            cx.notify();
                        }
                    },
                ))
                .child({
                    let panel = div()
                        .w_full()
                        .pr(px(if show_right_rail {
                            crate::activity::STRIP_W
                        } else {
                            card_layout::EDGE_GAP
                        }))
                        .when(!show_statusbar, |d| d.pb(px(card_layout::EDGE_GAP)))
                        .child(self.bottom_panel(cx));
                    match self.bottom_anim {
                        Some((show, seq)) => motion::slide(
                            div().w_full().flex_shrink_0(),
                            ("bottom-anim", seq as usize),
                            panel.into_any_element(),
                            self.bottom_h + 40.,
                            motion::Edge::Bottom,
                            show,
                        ),
                        None => panel.into_any_element(),
                    }
                });
        }
        let body = content.child(right);
        let mut root = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme::chrome_bg())
            .font_family(theme::ui_font())
            .text_size(px(s.appearance.ui_font_size.clamp(10., 20.)))
            .text_color(c(th.text))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, w, cx| {
                let k = &ev.keystroke;
                let bare_tab = k.key == "tab"
                    && !k.modifiers.control
                    && !k.modifiers.alt
                    && !k.modifiers.platform;
                if bare_tab
                    && matches!(this.overlay, Overlay::None)
                    && this.sb_modal.is_none()
                    && this.agent_hub.new_task.is_none()
                {
                    if let Some(rdp) = this.tabs.get(this.active).and_then(|t| {
                        t.layout.leaves().into_iter().find_map(|p| {
                            if let Some(termview::Embed::Rdp(r)) = &p.read(cx).embed {
                                if r.read(cx).focus_handle().is_focused(w)
                                    || p.read(cx).focus.is_focused(w)
                                {
                                    return Some(r.clone());
                                }
                            }
                            None
                        })
                    }) {
                        rdp.update(cx, |v, cx| v.handle_key_down(ev, w, cx));
                        w.prevent_default();
                        cx.stop_propagation();
                        return;
                    }
                    if let Some(p) = this.tabs.get(this.active).and_then(|t| {
                        t.layout
                            .leaves()
                            .into_iter()
                            .find(|p| p.read(cx).focus.is_focused(w) && !p.read(cx).embedded())
                    }) {
                        p.update(cx, |v, cx| v.on_key(ev, w, cx));
                        w.prevent_default();
                        cx.stop_propagation();
                        return;
                    }
                }
                if this.agent_hub.new_task.is_some()
                    && k.key == "enter"
                    && !k.modifiers.alt
                    && !k.modifiers.shift
                    && ((cfg!(target_os = "macos")
                        && k.modifiers.platform
                        && !k.modifiers.control)
                        || (!cfg!(target_os = "macos")
                            && k.modifiers.control
                            && !k.modifiers.platform))
                {
                    this.submit_new_task(w, cx);
                    w.prevent_default();
                    cx.stop_propagation();
                    return;
                }
                if db_view::is_db_find_shortcut(k)
                    && matches!(this.overlay, Overlay::None)
                    && !this.settings_active()
                    && this.sb_modal.is_none()
                    && this.modal.is_none()
                    && this.active_in_ws(cx)
                {
                    if let Some(db) = this
                        .tabs
                        .get(this.active)
                        .and_then(|t| t.focused.read(cx).db.clone())
                    {
                        if db.update(cx, |v, cx| v.handle_find_shortcut(w, cx)) {
                            w.prevent_default();
                            cx.stop_propagation();
                            return;
                        }
                    }
                }
                if ev.keystroke.key == "escape" {
                    let closed_agent_menu = std::mem::take(&mut this.agent_hub.agent_menu);
                    if this.agent_hub.ctx_popover.take().is_some()
                        || this.agent_hub.quota_popover.take().is_some()
                        || this.agent_hub.model_popover.take().is_some()
                        || this.agent_hub.git_popover.take().is_some()
                        || this.agent_hub.tasks_popover.take().is_some()
                        || this.agent_hub.menu.take().is_some()
                        || closed_agent_menu
                        || this.agent_hub.finish_task.take().is_some()
                        || this.agent_hub.delete_confirm.as_ref().is_some_and(|d| !d.running)
                            && this.agent_hub.delete_confirm.take().is_some()
                        || this.agent_hub.new_task.take().is_some()
                        || this.tab_menu.take().is_some()
                        || this.new_menu.take().is_some()
                        || std::mem::take(&mut this.remote_state.context_menu_open)
                        || this.sb_menu.take().is_some()
                        || this.lib_menu.take().is_some()
                        || this.dbp.menu.take().is_some()
                        || this.toolsp.menu.take().is_some()
                        || this.dbp.new_db.take().is_some()
                        || this.sb_modal.take().is_some()
                        || this.modal.take().is_some()
                    {
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if this.dbp.transfer.as_ref().is_some_and(|j| !j.running) {
                        this.dbp.transfer = None;
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if this.quit_confirm {
                        this.quit_confirm = false;
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if let Overlay::Host(dlg) = &this.overlay {
                        if dlg.update(cx, |d, cx| d.dismiss_open_menu(cx)) {
                            cx.stop_propagation();
                            return;
                        }
                    }
                    if !matches!(this.overlay, Overlay::None | Overlay::Palette(_)) {
                        this.close_overlay(w, cx);
                        cx.stop_propagation();
                        return;
                    }
                }
                let ks = actions::keystroke_str(&ev.keystroke);
                if let Some(a) = actions::find(&ks) {
                    this.run(a, w, cx);
                    cx.stop_propagation();
                }
            }))
            // Native menu bar (macOS) dispatches GPUI actions; they land here and run the very same
            // commands as the keyboard and the palette. stop_propagation keeps a handled action from
            // also reaching the key listeners below.
            .on_action(cx.listener(|this, _: &app_menu::QuitApp, w, cx| {
                this.run(Action::Quit, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::OpenSettings, w, cx| {
                this.run(Action::OpenSettings, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::OpenAbout, w, cx| {
                this.run(Action::OpenAbout, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::NewTerminalTab, w, cx| {
                this.run(Action::NewLocalTab, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::NewHostDialog, w, cx| {
                this.run(Action::NewHost, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::SplitRightPane, w, cx| {
                this.run(Action::SplitRight, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::SplitDownPane, w, cx| {
                this.run(Action::SplitDown, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::ClosePane, w, cx| {
                this.run(Action::ClosePane, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::OpenSftp, w, cx| {
                this.run(Action::OpenSftp, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::ToggleSidebar, w, cx| {
                this.run(Action::ToggleSidebar, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::CycleTheme, w, cx| {
                this.run(Action::CycleTheme, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::OpenPalette, w, cx| {
                this.run(Action::CommandPalette, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::OpenAiPanel, w, cx| {
                this.run(Action::OpenAi, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::OpenSnippets, w, cx| {
                this.run(Action::OpenSnippets, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::OpenHistory, w, cx| {
                this.run(Action::OpenHistory, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::OpenDirectory, w, cx| {
                this.run(Action::OpenDirectory, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::OpenMcp, w, cx| {
                this.run(Action::OpenMcp, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::OpenAuditLog, w, cx| {
                this.run(Action::OpenAudit, w, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|_, _: &app_menu::MinimizeWindow, w, cx| {
                w.minimize_window();
                cx.stop_propagation();
            }))
            // 编辑菜单只作用于终端；焦点在设置或对话框的输入框时不抢它们的复制粘贴。
            .on_action(cx.listener(|this, _: &app_menu::CopySelection, w, cx| {
                if matches!(this.overlay, Overlay::None) {
                    if let Some(p) = this.focused_pane(w, cx) {
                        p.update(cx, |v, cx| {
                            let _ = v.copy(cx);
                        });
                    }
                }
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &app_menu::PasteClipboard, w, cx| {
                if matches!(this.overlay, Overlay::None) {
                    if let Some(p) = this.focused_pane(w, cx) {
                        p.update(cx, |v, cx| v.paste(cx));
                    }
                }
                cx.stop_propagation();
            }));
        let modal_active = !matches!(self.overlay, Overlay::None)
            || !self.hk_pending.is_empty()
            || !self.auth_pending.is_empty()
            || !self.approvals.is_empty()
            || !self.mcp.confirms.is_empty()
            || self.quit_confirm
            || update_ui::prompt().is_some()
            || self.modal.is_some()
            || self.dbp.new_db.is_some()
            || self.dbp.transfer.is_some()
            || self.sb_modal.is_some()
            || self.agent_hub.new_task.is_some()
            || self.agent_hub.finish_task.is_some()
            || self.agent_hub.delete_confirm.is_some();
        root = root
            .child(body.when(modal_active, |d| d.opacity(0.28)))
            .when_some(statusbar, |d, sb| {
                d.child(sb.when(modal_active, |d| d.opacity(0.28)))
            });
        if let Some(e) = chrome::resize_edges(window) {
            root = root.child(e);
        }

        // menu exit fade: a menu that just closed is drawn once more, fading out
        {
            let closed_sb = if self.sb_menu.is_none() {
                self.menu_last.0.take()
            } else {
                None
            };
            let closed_tab = if self.tab_menu.is_none() {
                self.menu_last.1.take()
            } else {
                None
            };
            if (closed_sb.is_some() || closed_tab.is_some()) && !motion::reduced() {
                self.menu_ghost_seq += 1;
                let seq = self.menu_ghost_seq;
                self.menu_ghost = Some((closed_sb, closed_tab, seq));
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(motion::ms(motion::EXIT_MS))
                        .await;
                    let _ = this.update(cx, |r, cx| {
                        if r.menu_ghost.as_ref().is_some_and(|g| g.2 == seq) {
                            r.menu_ghost = None;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            if self.sb_menu.is_some() {
                self.menu_last.0 = self.sb_menu.clone();
            }
            if self.tab_menu.is_some() {
                self.menu_last.1 = self.tab_menu;
            }
        }
        let host_menu = self.sb_menu.clone().map(|m| self.sb_menu_el(m, true, cx));
        let overlay: Option<AnyElement> = match &self.overlay {
            Overlay::None => None,
            Overlay::Palette(p) => Some(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .child(p.clone())
                    .into_any_element(),
            ),
            Overlay::Host(d) => Some(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .child(d.clone())
                    .into_any_element(),
            ),
            Overlay::Db(d) => Some(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .child(d.clone())
                    .into_any_element(),
            ),
            Overlay::Asset(d) => Some(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .child(d.clone())
                    .into_any_element(),
            ),
            Overlay::Audit => Some(self.audit_panel(cx)),
        };
        if let Some(o) = overlay {
            root = root.child(o);
        }
        if let Some(m) = host_menu {
            root = root.child(m);
        }

        // host key confirmation (first connection / TOFU)
        if let Some(p) = self.hk_pending.first() {
            root = root.child(ui::modal(
                ui::card(560.)
                    .child(ui::dialog_header(
                        Some(IconName::ShieldCheck),
                        c(cur().warning),
                        t("ui.first_connection_verify_host_key"),
                        None,
                        None,
                    ))
                    .child(
                        ui::dialog_body("hk-modal-body")
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .text_color(c(th.subtext))
                                    .child(tf(
                                        "main.not_in_kh",
                                        &[
                                            ("host", &p.host),
                                            ("port", &p.port),
                                            ("path", &s.known_hosts_path().display()),
                                        ],
                                    )),
                            )
                            .child(
                                div()
                                    .p_3()
                                    .rounded(px(ui::R_MD))
                                    .bg(theme::sub_bg())
                                    .border_1()
                                    .border_color(theme::divider())
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .text_size(px(ui::fs_body()))
                                    .text_color(c(th.text))
                                    .child(tf("main.algorithm", &[("a", &p.algorithm)]))
                                    .child(
                                        div()
                                            .font_family(SharedString::from(s.font.family.clone()))
                                            .child(tf(
                                                "main.fingerprint",
                                                &[("fp", &p.fingerprint)],
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(t("ui.verify_the_fingerprint_through_another")),
                            ),
                    )
                    .child(
                        ui::dialog_footer(None, vec![])
                            .child(
                                ui::button("hk-reject", t("ui.deny"), 0).on_click(cx.listener(
                                    |this, _, _w, cx| {
                                        this.answer_hostkey(HostKeyDecision::Reject, cx)
                                    },
                                )),
                            )
                            .child(ui::button("hk-once", t("ui.this_time_only"), 0).on_click(
                                cx.listener(|this, _, _w, cx| {
                                    this.answer_hostkey(HostKeyDecision::AcceptOnce, cx)
                                }),
                            ))
                            .child(ui::button("hk-save", t("ui.accept_and_save"), 1).on_click(
                                cx.listener(|this, _, _w, cx| {
                                    this.answer_hostkey(HostKeyDecision::AcceptAndSave, cx)
                                }),
                            )),
                    ),
            ));
        }
        // password / passphrase prompt
        if self.hk_pending.is_empty() && !self.auth_pending.is_empty() {
            if self.auth_input.is_none() {
                let masked = !matches!(
                    self.auth_pending[0].kind,
                    ssh::AuthKind::Interactive { echo: true, .. }
                );
                let inp = cx.new(|cx| {
                    InputState::new(window, cx)
                        .masked(masked)
                        .placeholder(t("ui.auth_placeholder"))
                });
                inp.update(cx, |i, cx| i.focus(window, cx));
                self.auth_input = Some(inp);
            }
            let p = &self.auth_pending[0];
            let (title, detail) = match &p.kind {
                ssh::AuthKind::Password => (
                    t("ui.auth_password_title"),
                    tf("main.auth_password_for", &[("target", &p.label)]),
                ),
                ssh::AuthKind::Passphrase(path) => (
                    t("ui.auth_passphrase_title"),
                    tf("main.auth_passphrase_for", &[("key", &path.display())]),
                ),
                ssh::AuthKind::Interactive {
                    instructions,
                    prompt,
                    ..
                } => {
                    let mut d = tf(
                        "main.auth_kbd_for",
                        &[("target", &p.label), ("prompt", prompt)],
                    );
                    if !instructions.is_empty() {
                        d = format!("{instructions}\n{d}");
                    }
                    (t("ui.auth_kbd_title"), d)
                }
            };
            let can_save = !matches!(p.kind, ssh::AuthKind::Interactive { .. });
            let inp = self.auth_input.clone().unwrap();
            root = root.child(ui::modal(
                ui::card(480.)
                    .child(ui::dialog_header(
                        Some(IconName::KeyRound),
                        c(cur().accent),
                        title,
                        None,
                        None,
                    ))
                    .child(
                        ui::dialog_body("auth-modal-body")
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .text_color(c(th.subtext))
                                    .child(detail),
                            )
                            .child(ui::text_field(&inp, false))
                            .when(can_save, |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            gpui_component::switch::Switch::new("auth-save")
                                                .checked(self.auth_save)
                                                .on_click(cx.listener(|this, v: &bool, _w, cx| {
                                                    this.auth_save = *v;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(ui::fs_small()))
                                                .text_color(c(th.subtext))
                                                .child(t("ui.auth_save")),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(t("ui.auth_note")),
                            ),
                    )
                    .child(
                        ui::dialog_footer(None, vec![])
                            .child(ui::button("au-cancel", t("ui.cancel"), 0).on_click(
                                cx.listener(|this, _, _w, cx| this.answer_auth(false, cx)),
                            ))
                            .child(ui::button("au-ok", t("ui.connect"), 1).on_click(
                                cx.listener(|this, _, _w, cx| this.answer_auth(true, cx)),
                            )),
                    ),
            ));
        }
        // approval card for agent hook requests
        if self.hk_pending.is_empty() {
            if let Some(a) = self.approvals.first() {
                let left = a
                    .deadline
                    .saturating_duration_since(std::time::Instant::now())
                    .as_secs();
                root = root.child(ui::modal(
                    ui::card(600.)
                        .child(
                            ui::dialog_header(
                                Some(IconName::TriangleAlert),
                                c(cur().warning),
                                t("ui.approval_title"),
                                None,
                                None,
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(tf(
                                        "main.approval_left",
                                        &[("n", &left), ("q", &self.approvals.len())],
                                    )),
                            ),
                        )
                        .child(
                            ui::dialog_body("approval-modal-body")
                                .child(
                                    div()
                                        .text_size(px(ui::fs_body()))
                                        .text_color(c(th.subtext))
                                        .child(tf(
                                            "main.approval_who",
                                            &[
                                                ("agent", &a.principal),
                                                ("host", &a.host),
                                                ("tool", &a.req.tool),
                                                ("risk", &a.risk.label()),
                                            ],
                                        )),
                                )
                                .child(
                                    div()
                                        .p_3()
                                        .rounded(px(ui::R_MD))
                                        .bg(theme::sub_bg())
                                        .border_1()
                                        .border_color(theme::divider())
                                        .text_size(px(ui::fs_body()))
                                        .text_color(c(th.text))
                                        .font_family(SharedString::from(s.font.family.clone()))
                                        .child(a.req.command.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .text_color(c(th.overlay1))
                                        .child(tf(
                                            "main.approval_why",
                                            &[("why", &a.reason), ("cwd", &a.req.cwd)],
                                        )),
                                )
                                .when_some(self.deny_reason.clone(), |d, inp| {
                                    d.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div().flex_1().child(ui::text_field(&inp, false)),
                                            )
                                            .child(
                                                ui::button(
                                                    "ap-deny-send",
                                                    t("ui.deny_send_reason"),
                                                    2,
                                                )
                                                .on_click(cx.listener(|this, _, _w, cx| {
                                                    let why = this
                                                        .deny_reason
                                                        .as_ref()
                                                        .map(|i| i.read(cx).value().to_string())
                                                        .unwrap_or_default();
                                                    this.answer_approval(
                                                        ssh_term_proto::policy_server::Answer::Deny(
                                                            why,
                                                        ),
                                                        cx,
                                                    );
                                                })),
                                            ),
                                    )
                                }),
                        )
                        .child(
                            ui::dialog_footer(None, vec![])
                                .child(ui::button("ap-deny", t("ui.deny"), 0).on_click(
                                    cx.listener(|this, _, _w, cx| {
                                        this.answer_approval(
                                            ssh_term_proto::policy_server::Answer::Deny(
                                                String::new(),
                                            ),
                                            cx,
                                        )
                                    }),
                                ))
                                .child(
                                    ui::button("ap-deny-why", t("ui.deny_with_reason"), 0)
                                        .on_click(cx.listener(|this, _, w, cx| {
                                            let inp = cx.new(|cx| {
                                                InputState::new(w, cx)
                                                    .placeholder(t("ui.deny_reason_placeholder"))
                                            });
                                            inp.update(cx, |i, cx| i.focus(w, cx));
                                            this.deny_reason = Some(inp);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    ui::button(
                                        "ap-session",
                                        tf(
                                            "ui.allow_session_prefix",
                                            &[(
                                                "p",
                                                &ssh_term_proto::policy_server::command_prefix(
                                                    &a.req.command,
                                                ),
                                            )],
                                        ),
                                        0,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _w, cx| {
                                            this.answer_approval(
                                                ssh_term_proto::policy_server::Answer::Session,
                                                cx,
                                            )
                                        },
                                    )),
                                )
                                .child(ui::button("ap-allow", t("ui.allow_once"), 1).on_click(
                                    cx.listener(|this, _, _w, cx| {
                                        this.answer_approval(
                                            ssh_term_proto::policy_server::Answer::Once,
                                            cx,
                                        )
                                    }),
                                )),
                        ),
                ));
            }
        }
        if self.hk_pending.is_empty() && self.auth_pending.is_empty() && self.approvals.is_empty() {
            if let Some(el) = self.mcp_confirm_el(cx) {
                root = root.child(el);
            }
        }
        if let Some(el) = self.render_remote_overlays(window, cx) {
            root = root.child(el);
        }
        if self.quit_confirm {
            let summary = self.quit_summary(cx);
            let breakdown = (!summary.by_module.is_empty()).then(|| {
                summary
                    .by_module
                    .iter()
                    .map(|(m, n)| format!("{} {n}", m.label()))
                    .collect::<Vec<_>>()
                    .join(" · ")
            });
            root = root.child(ui::modal(
                ui::card(520.)
                    .child(ui::dialog_header(
                        Some(IconName::TriangleAlert),
                        c(cur().warning),
                        t("main.quit_title"),
                        None,
                        None,
                    ))
                    .child(
                        ui::dialog_body("quit-modal-body")
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .text_color(c(th.subtext))
                                    .child(tf(
                                        "main.quit_body",
                                        &[
                                            ("p", &summary.active_panes),
                                            ("a", &summary.running_agents),
                                            ("d", &summary.daemon_panes),
                                        ],
                                    )),
                            )
                            .when_some(breakdown, |el, detail| {
                                el.child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .text_color(c(th.text))
                                        .child(tf("main.quit_breakdown", &[("detail", &detail)])),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(t("main.quit_note")),
                            ),
                    )
                    .child(
                        ui::dialog_footer(None, vec![])
                            .child(ui::button("quit-cancel", t("ui.cancel"), 0).on_click(
                                cx.listener(|this, _, _w, cx| {
                                    this.quit_confirm = false;
                                    cx.notify();
                                }),
                            ))
                            .child(ui::button("quit-ok", t("main.quit_ok"), 2).on_click(
                                cx.listener(|this, _, w, cx| {
                                    this.quit_ok = true;
                                    this.save_layout(cx);
                                    this.log("app.quit", "confirmed");
                                    for v in this.tabs.iter().flat_map(|t| t.layout.leaves()) {
                                        if let Some(s) = &v.read(cx).session {
                                            if v.read(cx).daemon_id.is_none() {
                                                s.close();
                                            }
                                        }
                                    }
                                    w.remove_window();
                                    cx.quit();
                                }),
                            )),
                    ),
            ));
        }
        if let Some(rec) = update_ui::prompt() {
            root = root.child(ui::modal(
                ui::card(440.)
                    .child(ui::dialog_header(
                        Some(IconName::Download),
                        c(cur().accent),
                        tf("update.ready_title", &[("v", &rec.version)]),
                        None,
                        None,
                    ))
                    .child(
                        ui::dialog_body("upd-modal-body")
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .text_color(c(th.subtext))
                                    .child(t("update.ready_body")),
                            ),
                    )
                    .child(
                        ui::dialog_footer(None, vec![])
                            .child(ui::button("upd-later", t("update.later"), 0).on_click(
                                cx.listener(|_, _, _w, cx| {
                                    update_ui::dismiss_prompt();
                                    cx.notify();
                                }),
                            ))
                            .child(
                                ui::button("upd-quit", t("update.quit_and_update"), 1).on_click(
                                    cx.listener(move |this, _, w, cx| {
                                        update_ui::dismiss_prompt();
                                        this.apply_update(&rec, w, cx);
                                    }),
                                ),
                            ),
                    ),
            ));
        }
        if let Some(m) = self.modal.clone() {
            root = root.child(self.render_modal(m, cx));
        }
        if self.dbp.new_db.is_some() {
            root = root.child(self.db_create_dialog(cx));
        }
        if self.dbp.transfer.is_some() {
            root = root.child(self.db_transfer_dialog(cx));
        }
        if let Some(m) = self.sb_modal.clone() {
            root = root.child(self.sb_modal_el(m, cx));
        }
        if let Some((i, pos)) = self.tab_menu {
            root = root.child(self.tab_menu_el(i, pos, true, cx));
        }
        if let Some(pos) = self.new_menu {
            root = root.child(self.new_menu_el(pos, cx));
        }
        if let Some(el) = self.render_remote_context_popover(cx) {
            root = root.child(el);
        }
        if let Some((gs, gt, seq)) = self.menu_ghost.clone() {
            if self.sb_menu.is_none() {
                if let Some(m) = gs {
                    let el = self.sb_menu_el(m, false, cx);
                    root = root.child(chrome::pop_out(
                        ("menu-out-sb", seq as usize),
                        div().absolute().top_0().left_0().size_full().child(el),
                    ));
                }
            }
            if self.tab_menu.is_none() {
                if let Some((i, pos)) = gt {
                    if i < self.tabs.len() {
                        let el = self.tab_menu_el(i, pos, false, cx);
                        root = root.child(chrome::pop_out(
                            ("menu-out-tab", seq as usize),
                            div().absolute().top_0().left_0().size_full().child(el),
                        ));
                    }
                }
            }
        }
        for el in self.render_agent_overlays(cx) {
            root = root.child(el);
        }
        if let Some(el) = self.render_tools_menu(cx) {
            root = root.child(el);
        }
        if let (Some(m), None) = (update_ui::offered(), update_ui::prompt()) {
            if !update_ui::offer_minimized() {
                root = root.child(self.update_offer_el(m, window, cx));
            }
        }
        if !self.toasts.is_empty() {
            let ww = f32::from(window.viewport_size().width);
            let max_w = 480.0_f32.min((ww - 32.0).max(200.0));
            let min_w = max_w.min(340.);
            let entries: Vec<(u64, ToastKind, String, Vec<ToastStep>, bool)> = self
                .toasts
                .iter()
                .map(|t| (t.seq, t.kind, t.msg.clone(), t.steps.clone(), t.closing))
                .collect();
            let mut stack = div()
                .absolute()
                .top(px(44.))
                .left_0()
                .right_0()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(ui::SP_2));
            for (seq, kind, msg, steps, closing) in entries {
                let col = match kind {
                    ToastKind::Loading => c(th.accent),
                    ToastKind::Info => c(th.info),
                    ToastKind::Success => c(th.success),
                    ToastKind::Warn => c(th.warning),
                    ToastKind::Error => c(th.error),
                };
                let status_icon: AnyElement = match kind {
                    ToastKind::Loading => ui::spinning_icon(
                        ("toast-spin", seq as usize),
                        IconName::LoaderCircle,
                        ui::IC_SM,
                        col,
                    ),
                    ToastKind::Info => icon(IconName::Info, ui::IC_SM, col).into_any_element(),
                    ToastKind::Success => {
                        icon(IconName::CircleCheck, ui::IC_SM, col).into_any_element()
                    }
                    ToastKind::Warn => {
                        icon(IconName::TriangleAlert, ui::IC_SM, col).into_any_element()
                    }
                    ToastKind::Error => {
                        icon(IconName::CircleAlert, ui::IC_SM, col).into_any_element()
                    }
                };
                let mut content_col = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(if steps.is_empty() { 0. } else { 6. }))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .font_weight(if steps.is_empty() {
                                FontWeight::NORMAL
                            } else {
                                FontWeight::SEMIBOLD
                            })
                            .whitespace_normal()
                            .child(ui::mid_ellipsis_tokens(&msg)),
                    );
                if !steps.is_empty() {
                    let mut step_box = div()
                        .w_full()
                        .pt(px(6.))
                        .border_t_1()
                        .border_color(theme::divider())
                        .flex()
                        .flex_col()
                        .gap(px(4.));
                    for (si, st) in steps.iter().enumerate() {
                        let (s_ic, s_col): (AnyElement, gpui::Hsla) = match (st.started, st.ok) {
                            (false, _) => (
                                icon(IconName::Circle, ui::IC_XS, c(th.overlay0))
                                    .into_any_element(),
                                c(th.overlay0),
                            ),
                            (true, None) => (
                                ui::spinning_icon(
                                    ("toast-step-spin", seq as usize * 8 + si),
                                    IconName::LoaderCircle,
                                    ui::IC_XS,
                                    c(th.accent),
                                ),
                                c(th.text),
                            ),
                            (true, Some(true)) => (
                                icon(IconName::CircleCheck, ui::IC_XS, c(th.success))
                                    .into_any_element(),
                                c(th.text),
                            ),
                            (true, Some(false)) => (
                                icon(IconName::CircleX, ui::IC_XS, c(th.error)).into_any_element(),
                                c(th.error),
                            ),
                        };
                        step_box = step_box.child(
                            div()
                                .flex()
                                .items_start()
                                .gap(px(6.))
                                .text_size(px(ui::fs_small()))
                                .child(
                                    div()
                                        .pt(px(2.))
                                        .flex_shrink_0()
                                        .child(s_ic),
                                )
                                .child(
                                    div()
                                        .w(px(96.))
                                        .flex_shrink_0()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(s_col)
                                        .child(st.label.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .whitespace_normal()
                                        .text_color(if st.ok == Some(false) {
                                            c(th.error)
                                        } else {
                                            c(th.subtext)
                                        })
                                        .child(st.detail.clone()),
                                )
                                .when_some(st.ms, |d, ms| {
                                    d.child(
                                        div()
                                            .flex_shrink_0()
                                            .font_family(ui::mono_family())
                                            .text_size(px(ui::fs_caption()))
                                            .text_color(c(th.overlay0))
                                            .child(format!("{ms} ms")),
                                    )
                                }),
                        );
                    }
                    content_col = content_col.child(step_box);
                }

                let card = div()
                    .id(("toast-card", seq as usize))
                    .occlude()
                    .min_w(px(min_w))
                    .max_w(px(max_w))
                    .rounded(px(ui::R_LG))
                    .border_1()
                    .border_color(col.opacity(0.38))
                    .bg(theme::overlay_card_bg(1.0))
                    .shadow(chrome::soft_shadow(true))
                    .pl(px(12.))
                    .pr(px(8.))
                    .py(px(10.))
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .text_size(px(ui::fs_body()))
                    .text_color(c(th.text))
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_hover(cx.listener(move |this, hovered: &bool, _, _| {
                        if let Some(t) = this.toasts.iter_mut().find(|t| t.seq == seq) {
                            t.paused = *hovered;
                        }
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(3.))
                            .h(px(18.))
                            .rounded_full()
                            .bg(col),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .h(px(18.))
                            .flex()
                            .items_center()
                            .child(status_icon),
                    )
                    .child(content_col)
                    .child(
                        ui::icon_button(
                            ("toast-x", seq as usize),
                            IconName::X,
                            ui::IconBtn::Sm,
                            t("toast.close"),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.dismiss_toast(seq, cx);
                        })),
                    );
                let el = if motion::reduced() {
                    card.into_any_element()
                } else if closing {
                    card.with_animation(
                        ("toast-out", seq as usize),
                        gpui::Animation::new(motion::ms(motion::TOAST_EXIT_MS))
                            .with_easing(gpui::ease_in_out),
                        |d, t| d.opacity(1. - t),
                    )
                    .into_any_element()
                } else {
                    card.with_animation(
                        ("toast-in", seq as usize),
                        gpui::Animation::new(motion::ms(motion::TOAST_ENTER_MS))
                            .with_easing(gpui::ease_out_quint()),
                        |d, t| d.opacity(t),
                    )
                    .into_any_element()
                };
                stack = stack.child(el);
            }
            root = root.child(stack);
        }
        root
    }
}

/// 标签宽度：按内容自适应在 TAB_MIN_W 与 TAB_W 之间伸展，放不下时先压缩再横向滚动。
/// 终端卡片与外层之间的间距。
const CARD_GAP: f32 = card_layout::CARD_GAP;
const TAB_W: f32 = 196.;
const TAB_MIN_W: f32 = 84.;
const AGENT_TAB_W: f32 = 224.;
const AGENT_TAB_MIN_W: f32 = 112.;

fn main() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    ssh_term_proto::platform::init_env();
    let (links, open_dir) = match ssh_term_proto::launch::resolve_launch_action_from_env() {
        ssh_term_proto::launch::LaunchAction::RegisterPath(dir) => {
            if let Err(e) = ssh_term_proto::platform::register_user_path(dir.as_deref()) {
                eprintln!("register-path: {e:#}");
            }
            return;
        }
        ssh_term_proto::launch::LaunchAction::UnregisterPath(dir) => {
            if let Err(e) = ssh_term_proto::platform::unregister_user_path(dir.as_deref()) {
                eprintln!("unregister-path: {e:#}");
            }
            return;
        }
        ssh_term_proto::launch::LaunchAction::Run { links, open_dir } => (links, open_dir),
    };
    ssh_term_proto::platform::init_log_file(&data_dir());
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write;
        let _ = std::io::stderr().flush();
        prev_hook(info);
        let _ = std::io::stderr().flush();
    }));
    // RUST_LOG (e.g. dm_rust=trace) → stderr, which on Windows is the log file above
    if let Ok(f) = tracing_subscriber::EnvFilter::try_from_default_env() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(f)
            .with_writer(std::io::stderr)
            .with_ansi(cfg!(not(windows)))
            .try_init();
    }
    // organization policy first: read-only, highest priority (PRD 6.5)
    let _ = ssh_term_proto::managed::load();
    let (settings, load_err) = config::Settings::load();
    if let Some(e) = &load_err {
        eprintln!("{e}");
    }
    config::install(settings);
    // ssh:// / sftp:// links (and -url) or local directory launch: hand them to a running instance if there is one
    if !links.is_empty() || open_dir.is_some() {
        if let Some(ep) =
            ssh_term_proto::policy_server::read_endpoint(&data_dir()).filter(|e| e.host.is_empty())
        {
            let mut payloads: Vec<String> = links
                .iter()
                .map(|u| serde_json::json!({"url": u}).to_string())
                .collect();
            if let Some(ref d) = open_dir {
                payloads.push(serde_json::json!({"dir": d}).to_string());
            }
            let ok = payloads.iter().all(|body| {
                matches!(
                    ssh_term_proto::policy_server::post(
                        &ep.url,
                        "/v1/open",
                        &ep.token,
                        None,
                        body,
                        std::time::Duration::from_secs(5)
                    ),
                    Ok((200, _, _))
                )
            });
            if ok {
                eprintln!("opened in the running ShellAX");
                return;
            }
        }
    }
    if std::env::var("PERF_LOG").is_ok() {
        std::thread::spawn(|| {
            use termview::{CURSOR_PAINTS, GRID_PAINTS, ROWS_BUILT};
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let (g, r, c) = (
                    GRID_PAINTS.swap(0, Ordering::Relaxed),
                    ROWS_BUILT.swap(0, Ordering::Relaxed),
                    CURSOR_PAINTS.swap(0, Ordering::Relaxed),
                );
                if g + r + c > 0 {
                    eprintln!("[perf] grid_paints/s={g} rows_built/s={r} cursor_paints/s={c}");
                }
            }
        });
    }
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .build()
            .unwrap(),
    );
    let themes = theme::load_all();
    let schemes = theme::load_schemes(&themes);
    let default_target = if std::env::var("NO_SSH").is_ok() {
        None
    } else {
        env_target(&config::get().known_hosts_path())
    };
    gpui_platform::application().with_assets(file_icon::Assets).run(move |cx: &mut App| {
        gpui_component::init(cx);
        // macOS menu bar (no-op elsewhere): app / file / edit / view / window / help, with ⌘Q.
        app_menu::install(cx);
        // bundled icon font (Nerd Fonts symbols, MIT): prompts with powerline / devicon glyphs render
        // even when no Nerd Font is installed (e.g. stock Windows). Used through font.fallbacks.
        if let Err(e) = cx.text_system().add_fonts(vec![std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/SymbolsNerdFontMono-Regular.ttf").as_slice())]) { eprintln!("nerd font: {e:#}"); }
        // Decided before the font probe below: that probe writes config.toml, which would otherwise
        // look like an existing profile and skip setup on the very first launch.
        let show_setup = setup_view::needed();
        let installed = cx.text_system().all_font_names();
        theme::set_ui_font(theme::pick_ui_font(&installed));
        let fc = config::get().font.clone();
        let has = |f: &str| installed.iter().any(|i| i.eq_ignore_ascii_case(f));
        let usable = |f: &str| has(f) && monospace_ok(cx, f, fc.size);
        let is_stock_default = cfg!(target_os = "windows") && fc.family == "Cascadia Mono";
        let mut chosen: Option<(String, Option<f32>)> = None;
        if is_stock_default || !usable(&fc.family) {
            // Prefer the font the user's other terminal uses, but only when it is installed here and
            // actually monospaced. An uninstalled family used to be persisted as-is, after which GPUI
            // substituted a proportional UI font for the whole grid (the "乱码" on a fresh machine).
            if let Some(det) = ssh_term_proto::platform::detect_system_terminal_font(&installed) {
                if usable(&det.family) {
                    eprintln!("detected system terminal font: {:?} from {}", det.family, det.source);
                    chosen = Some((det.family, det.size));
                }
            }
            if chosen.is_none() {
                chosen = theme::pick_mono_family(&fc.fallbacks, &installed).filter(|f| usable(f)).map(|f| (f, None));
            }
        } else if let Some(det) = ssh_term_proto::platform::detect_system_terminal_font(&installed) {
            if usable(&det.family) && !fc.fallbacks.iter().any(|fb| fb.eq_ignore_ascii_case(&det.family)) {
                let mut s = (*config::get()).clone();
                s.font.fallbacks.insert(0, det.family);
                config::install(s.clone());
                let _ = s.save();
            }
        }
        match chosen {
            Some((family, size)) => {
                let size = size.filter(|sz| (8.0..=32.0).contains(sz));
                if family != fc.family || size.is_some_and(|sz| (sz - fc.size).abs() > 0.01) {
                    eprintln!("terminal font {:?} is missing or not monospaced; using {family:?}", fc.family);
                    let mut s = (*config::get()).clone();
                    s.font.family = family;
                    if let Some(sz) = size { s.font.size = sz; }
                    config::install(s.clone());
                    let _ = s.save();
                }
            }
            None if !usable(&fc.family) => eprintln!("terminal font {:?} is missing or not monospaced, and no installed monospace fallback was found", fc.family),
            None => {}
        }
        // First launch: the setup window is the only window until it closes, so the main window
        // never flashes behind it. Closing setup (finished, skipped, or the window button) continues.
        if show_setup {
            open_setup(themes.clone(), installed.clone(), cx, rt, themes, schemes, default_target, links, open_dir, load_err);
            return;
        }
        open_main(cx, rt, themes, schemes, default_target, links, open_dir, load_err);
    });
}

fn open_main(
    cx: &mut App,
    rt: Arc<tokio::runtime::Runtime>,
    themes: Vec<Arc<Theme>>,
    schemes: Vec<Arc<Scheme>>,
    default_target: Option<SshTarget>,
    links: Vec<String>,
    open_dir: Option<String>,
    load_err: Option<String>,
) {
    let bounds = Bounds::centered(None, size(px(1440.), px(860.)), cx);
    cx.open_window(
        chrome::window_options(bounds, Some("ShellAX".into())),
        move |window, cx| {
            // no transparent shadow inset around client-drawn windows (no compositor alpha on X11)
            if !chrome::NATIVE_LIGHTS {
                window.set_client_inset(px(0.));
            }
            let view = cx.new(|cx| {
                let (hk_tx, hk_rx) = flume::unbounded::<HostKeyPrompt>();
                let (au_tx, au_rx) = flume::unbounded::<ssh::AuthPrompt>();
                let _ = ssh::SECRETS.set(secret_store());
                migrate_key_field_passwords();
                let host_search =
                    cx.new(|cx| InputState::new(window, cx).placeholder(t("ui.search_hosts")));
                let new_menu_search =
                    cx.new(|cx| InputState::new(window, cx).placeholder(t("newmenu.search")));
                let lib_search =
                    cx.new(|cx| InputState::new(window, cx).placeholder(t("lib.search")));
                let hist_search =
                    cx.new(|cx| InputState::new(window, cx).placeholder(t("lib.search")));
                let audit = audit_log();
                let prompts = ssh::Prompts {
                    hostkey: hk_tx,
                    auth: au_tx,
                };
                let (mcp_tx, mcp_rx) = flume::unbounded();
                let mcp_backend = Arc::new(mcp_backend::McpBackend::new(
                    rt.clone(),
                    prompts.clone(),
                    mcp_tx,
                    audit.clone(),
                ));
                let mcp = mcp_view::McpState::new(mcp_backend, window, cx);
                let (remote_ev_tx, remote_ev_rx) = flume::unbounded();
                let remote_rt = remote_ctx::RemoteRuntime::new(rt.handle().clone(), remote_ev_tx);
                let remote_state = remote_hub::RemoteHubState::new(window, cx);
                let remote_cfg = config::get().remote.clone();
                if remote_cfg.enabled || remote_cfg.host_enabled {
                    remote_rt.sync_from_config(&remote_cfg);
                }
                let mut root = Root {
                    rt,
                    default_target,
                    tabs: vec![],
                    active: 0,
                    themes,
                    schemes,
                    histories: HashMap::new(),
                    manifests: Arc::new(agent::load_manifests(&data_dir())),
                    prompts,
                    auth_pending: vec![],
                    auth_input: None,
                    auth_save: false,
                    hk_pending: vec![],
                    approvals: vec![],
                    deny_reason: None,
                    policy_port: None,
                    overlay: Overlay::None,
                    settings: None,
                    drag_div: None,
                    port_view: None,
                    rdp_tunnels: vec![],
                    quit_confirm: false,
                    modal: None,
                    quit_ok: false,
                    chat_view: None,
                    host_search: host_search.clone(),
                    lang_seen: ssh_term_proto::i18n::current() as u8,
                    bg_seen: None,
                    ui_size_seen: 0.,
                    sb_menu: None,
                    menu_last: (None, None),
                    menu_ghost: None,
                    menu_ghost_seq: 0,
                    sb_menu_at: std::time::Instant::now(),
                    sb_modal: None,
                    tag_filter: vec![],
                    tab_menu: None,
                    tab_menu_at: std::time::Instant::now(),
                    new_menu: None,
                    new_menu_at: std::time::Instant::now(),
                    new_menu_closed: std::time::Instant::now(),
                    new_menu_collapsed: config::get().sidebar.collapsed.clone(),
                    new_menu_sel: 0,
                    new_menu_search: new_menu_search.clone(),
                    tab_scroll: gpui::ScrollHandle::new(),
                    tab_reorder_pending: false,
                    tab_order_save_seq: 0,
                    tab_rename: None,
                    closed_tabs: vec![],
                    sb_width: config::get().sidebar.width.clamp(180.0, 480.0),
                    dock_snip: false,
                    dock_hist: false,
                    dock_agent_hist: false,
                    dock_agent_changes: false,
                    agent_changes: agent_changes_dock::ChangesDockState::default(),
                    agent_session_open_contexts: HashSet::new(),
                    dock_tool_loaded: None,
                    dock_dir: false,
                    dock_mcp: false,
                    mcp,
                    dir_view: None,
                    dir_pick: None,
                    dir_feed: std::rc::Rc::new(std::cell::RefCell::new(
                        dir_view::DirFeed::default(),
                    )),
                    dock_ai: false,
                    dock_host: None,
                    dock_min: HashSet::new(),
                    dock_order: vec![],
                    clean_docks_hidden: config::get().appearance.clean_mode,
                    clean_prev_bottom: None,
                    sb_fold: HashSet::new(),
                    dock_split: config::get().sidebar.dock_split.clamp(0.15, 0.85),
                    dock_reveal: None,
                    dock_close_ids: vec![],
                    center_w: Default::default(),
                    freeze_w: None,
                    dock_shown: false,
                    dock_tween: HashMap::new(),
                    dock_seen: HashSet::new(),
                    dock_col_h: Default::default(),
                    bottom_anim: None,
                    lib_search: lib_search.clone(),
                    hist_search: hist_search.clone(),
                    lib_group: String::new(),
                    lib_hist_all: false,
                    lib_editor: None,
                    lib_vars: None,
                    lib_confirm: None,
                    lib_notice: String::new(),
                    lib_notice_seq: 0,
                    lib_menu: None,
                    ai_width: {
                        let w = config::get().sidebar.ai_width;
                        if (280.0..=560.0).contains(&w) {
                            w
                        } else {
                            config::AI_DOCK_W
                        }
                    },
                    host_os: Default::default(),
                    os_probing: HashSet::new(),
                    sidebar_visible: !config::get().sidebar.collapsed_panel(),
                    sb_reveal: None,
                    ws_seen: None,
                    ws_last: HashMap::new(),
                    tool: activity::Tool::from_id(&config::get().sidebar.tool),
                    bottom_open: !config::get().appearance.clean_mode
                        && config::get().sidebar.bottom_open,
                    bottom_tab: activity::Bottom::from_id(&config::get().sidebar.bottom_tab),
                    bottom_h: config::get().sidebar.bottom_height.clamp(120., 600.),
                    exec_log: Default::default(),
                    dbp: Default::default(),
                    kvp: Default::default(),
                    toolsp: Default::default(),
                    brew: None,
                    brewp: Default::default(),
                    tool_hist: HashMap::new(),
                    extm: None,
                    audit,
                    audit_verify: None,
                    audit_filter: Default::default(),
                    settings_dirty: vec![],
                    toasts: vec![],
                    toast_seq: 0,
                    agent_hub: Default::default(),
                    pane_waiters: vec![],
                    active_context: remote_ctx::TargetContext::Local,
                    remote_state,
                    remote_rt: Some(remote_rt),
                    _subs: vec![],
                };
                cx.spawn_in(window, async move |this, cx| {
                    while let Ok(ev) = remote_ev_rx.recv_async().await {
                        if this
                            .update_in(cx, |r, w, cx| r.handle_remote_event(ev, w, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                crate::ctxmenu_view::init(root.rt.handle().clone(), root.prompts.clone());
                root.apply_theme(window, cx);
                root.restore_docks(window, cx);
                root._subs.push(
                    cx.observe_window_appearance(window, |this: &mut Root, w, cx| {
                        this.apply_theme(w, cx);
                        this.refresh_all(cx);
                    }),
                );
                root._subs.push(cx.subscribe_in(
                    &new_menu_search,
                    window,
                    |this: &mut Root, _, ev: &InputEvent, _, cx| {
                        if matches!(ev, InputEvent::Change) {
                            this.new_menu_sel = 0;
                            cx.notify()
                        }
                    },
                ));
                root._subs.push(cx.subscribe_in(
                    &host_search,
                    window,
                    |_, _, ev: &InputEvent, _, cx| {
                        if matches!(ev, InputEvent::Change) {
                            cx.notify()
                        }
                    },
                ));
                root._subs.push(cx.subscribe_in(
                    &hist_search,
                    window,
                    |_, _, ev: &InputEvent, _, cx| {
                        if matches!(ev, InputEvent::Change) {
                            cx.notify()
                        }
                    },
                ));
                root._subs.push(cx.subscribe_in(
                    &lib_search,
                    window,
                    |_, _, ev: &InputEvent, _, cx| {
                        if matches!(ev, InputEvent::Change) {
                            cx.notify()
                        }
                    },
                ));
                let port_in = root.mcp.port_in.clone();
                root._subs.push(cx.subscribe_in(
                    &port_in,
                    window,
                    |this: &mut Root, _, ev: &InputEvent, _, cx| match ev {
                        InputEvent::PressEnter { .. } => this.mcp_commit_port(true, cx),
                        InputEvent::Blur => this.mcp_commit_port(false, cx),
                        _ => {}
                    },
                ));
                cx.spawn(async move |this, cx| {
                    while let Ok(p) = au_rx.recv_async().await {
                        if this
                            .update(cx, |r, cx| {
                                r.auth_pending.push(p);
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                cx.spawn(async move |this, cx| {
                    while let Ok(p) = hk_rx.recv_async().await {
                        if this
                            .update(cx, |r, cx| {
                                r.hk_pending.push(p);
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                // audit retention (audit.retention_days)
                match root.audit.prune(
                    ssh_term_proto::managed::get()
                        .and_then(|m| m.retention_floor())
                        .map_or(config::get().audit.retention_days, |f| {
                            config::get().audit.retention_days.max(f)
                        }),
                ) {
                    Ok(0) => {}
                    Ok(n) => eprintln!("audit: pruned {n} records"),
                    Err(e) => eprintln!("audit prune: {e}"),
                }
                // 应用内更新：读下载记录并清理旧安装包；下载进度变化时刷新主窗口和设置页
                if !secondary() {
                    update_ui::init();
                    // 上次更新没成功（助手脚本记在 update.log 里）：启动后说明原因
                    if let Some(why) = ssh_term_proto::updater::take_failure(&data_dir()) {
                        cx.spawn(async move |this, cx| {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(1500))
                                .await;
                            let _ = this.update(cx, |r, cx| {
                                r.toast_after(
                                    tf("update.last_failed", &[("why", &why)]),
                                    std::time::Duration::from_secs(12),
                                    cx,
                                )
                            });
                        })
                        .detach();
                    }
                    cx.spawn(async move |this, cx| {
                        let mut seen = u64::MAX;
                        loop {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(300))
                                .await;
                            let g = update_ui::GEN.load(Ordering::Relaxed);
                            if g == seen && !update_ui::downloading() {
                                continue;
                            }
                            seen = g;
                            if this
                                .update(cx, |r, cx| {
                                    if let Some((v, _)) = &r.settings {
                                        v.update(cx, |_, cx| cx.notify());
                                    }
                                    cx.notify();
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    })
                    .detach();
                }
                // update check (general.check_updates); quiet on network errors
                if !secondary()
                    && config::get().general.check_updates
                    && std::env::var_os("SHELLAX_NO_UPDATE_CHECK").is_none()
                {
                    let g = config::get().general.clone();
                    cx.spawn(async move |this, cx| {
                        let r = cx
                            .background_executor()
                            .spawn(async move { g.check_update() })
                            .await;
                        update_ui::mark_checked();
                        match r {
                            Ok(Some(m)) => {
                                let _ = this.update(cx, |r, cx| {
                                    r.log("update.available", &m.version);
                                    if config::get().general.auto_download
                                        && ssh_term_proto::updater::downloadable(&m)
                                        && update_ui::ready_for(&m.version).is_none()
                                    {
                                        update_ui::start(m.clone(), true);
                                    } else {
                                        update_ui::offer(m.clone());
                                    }
                                    cx.notify();
                                });
                            }
                            Ok(None) => {}
                            Err(e) => eprintln!("update check: {e:#}"),
                        }
                    })
                    .detach();
                }
                // optional startup E2EE sync (sync.auto_sync_on_start); non-blocking background task
                {
                    let sync_cfg = config::get();
                    let sync_kind = sync_cfg.sync.kind.trim().to_ascii_lowercase();
                    if !secondary()
                        && sync_cfg.sync.auto_sync_on_start
                        && !sync_kind.is_empty()
                        && sync_kind != "off"
                        && std::env::var_os("SHELLAX_NO_AUTO_SYNC").is_none()
                    {
                        cx.spawn(async move |this, cx| {
                            let res = cx
                                .background_executor()
                                .spawn(async move {
                                    migration::sync_now(
                                        &sync_cfg,
                                        None,
                                        config::ConflictPolicy::MergeKeepLocal,
                                    )
                                })
                                .await;
                            let _ = this.update(cx, |r, cx| match res {
                                Ok(report) => {
                                    if report.pulled {
                                        r.refresh_all(cx);
                                        r.toast_kind(
                                            ToastKind::Success,
                                            tf(
                                                "mig.auto_sync_pulled_toast",
                                                &[
                                                    ("add", &report.hosts_added),
                                                    ("upd", &report.hosts_updated),
                                                ],
                                            ),
                                            cx,
                                        );
                                    }
                                }
                                Err(e) => {
                                    r.toast_kind(
                                        ToastKind::Error,
                                        tf(
                                            "mig.auto_sync_err_toast",
                                            &[("e", &format!("{e:#}"))],
                                        ),
                                        cx,
                                    );
                                }
                            });
                        })
                        .detach();
                    }
                }
                // local policy service for external agents' hooks
                let (ap_tx, ap_rx) = flume::unbounded::<ssh_term_proto::policy_server::Approval>();
                let ctx: ssh_term_proto::policy_server::CtxFn =
                    Arc::new(|| config::get().policy_ctx());
                let bind = format!("127.0.0.1:{}", config::get().agents.policy_port);
                // US-10: agents run commands / transfer files on configured hosts through the App's pool
                let targets: ssh_term_proto::broker::TargetsFn = Arc::new(|| {
                    let s = config::get();
                    let kh = s.known_hosts_path();
                    let all = s.all_hosts();
                    let o = s.ssh_opts();
                    all.iter()
                        .map(|h| (h.name.clone(), hosts::resolve(h, &kh, &all, &o)))
                        .collect()
                });
                let ops: Arc<dyn ssh_term_proto::broker::Ops> =
                    Arc::new(ssh_term_proto::broker::SshOps {
                        rt: root.rt.handle().clone(),
                        targets,
                        prompts: root.prompts.clone(),
                    });
                // a moved-tab window shares the main window's policy service (hooks read its endpoint file)
                if secondary() {
                    root.log(
                        "policy.server",
                        "secondary window: using the main window's policy service",
                    );
                } else {
                    match ssh_term_proto::policy_server::start_with_ops(
                        &bind,
                        None,
                        ctx,
                        Some(ap_tx),
                        root.audit.clone(),
                        Some(ssh_term_proto::policy_server::endpoint_path(&data_dir())),
                        Some(ops),
                    ) {
                        Ok(srv) => {
                            root.policy_port = Some(srv.port);
                            *ssh::POLICY_ENDPOINT.lock().unwrap() =
                                Some((srv.port, srv.token.clone()));
                            root.log(
                                "policy.server",
                                format!("listening on 127.0.0.1:{}", srv.port),
                            );
                        }
                        Err(e) => root.toast(tf("main.policy_server_failed", &[("e", &e)]), cx),
                    }
                }
                if !secondary() && config::get().db_mcp.enabled {
                    root.mcp_listen(cx);
                }
                if !secondary() {
                    let (ptx, prx) = flume::unbounded::<ssh_term_proto::policy_server::PaneCmd>();
                    let _ = ssh_term_proto::policy_server::PANE_TX.set(ptx);
                    cx.spawn_in(window, async move |this, cx| {
                        while let Ok(cmd) = prx.recv_async().await {
                            if this
                                .update_in(cx, |r, w, cx| r.handle_pane_cmd(cmd, w, cx))
                                .is_err()
                            {
                                break;
                            }
                        }
                    })
                    .detach();
                }
                if !secondary()
                    && config::get().agents.manifest_update
                    && std::env::var_os("SHELLAX_NO_UPDATE_CHECK").is_none()
                {
                    let cat_url = config::get().agents.manifest_catalog_url.clone();
                    let dir = data_dir();
                    cx.spawn(async move |this, cx| {
                        let res = cx
                            .background_executor()
                            .spawn(async move {
                                agent::refresh_remote_manifests(
                                    &dir,
                                    (!cat_url.is_empty()).then_some(cat_url.as_str()),
                                )
                            })
                            .await;
                        if let Ok(updated) = res {
                            if updated > 0 {
                                let _ = this.update(cx, |r, _| {
                                    r.manifests = Arc::new(agent::load_manifests(&data_dir()));
                                });
                            }
                        }
                    })
                    .detach();
                }
                // links & directories: from this launch's command line and from later launches (/v1/open)
                let (otx, orx) = flume::unbounded::<ssh_term_proto::policy_server::OpenTarget>();
                let _ = ssh_term_proto::policy_server::OPEN_TX.set(otx.clone());
                for u in &links {
                    let _ = otx.send(ssh_term_proto::policy_server::OpenTarget::Link(u.clone()));
                }
                cx.spawn_in(window, async move |this, cx| {
                    while let Ok(target) = orx.recv_async().await {
                        if this
                            .update_in(cx, |r, w, cx| {
                                w.activate_window();
                                match target {
                                    ssh_term_proto::policy_server::OpenTarget::Link(u) => {
                                        r.open_link(&u, w, cx);
                                    }
                                    ssh_term_proto::policy_server::OpenTarget::Dir(d) => {
                                        r.open_local_dir(&d, w, cx);
                                    }
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                cx.spawn(async move |this, cx| {
                    while let Ok(a) = ap_rx.recv_async().await {
                        if this
                            .update(cx, |r, cx| {
                                r.approvals.push(a);
                                r.notify_desktop(t("ui.approval_title"), cx);
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                cx.spawn(async move |this, cx| {
                    while let Ok(ask) = mcp_rx.recv_async().await {
                        if this
                            .update(cx, |r, cx| {
                                r.mcp.confirms.push(ask);
                                r.notify_desktop(t("mcp.confirm_title"), cx);
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                cx.spawn(async move |this, cx| loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    if this
                        .update(cx, |r, cx| {
                            let now = std::time::Instant::now();
                            // SHELLAX_TEST_SLOW_WITHDRAW: test hook that keeps a withdrawn card on screen so a late "allow" can be clicked
                            let slow = std::env::var_os("SHELLAX_TEST_SLOW_WITHDRAW").is_some();
                            let approvals = !r.approvals.is_empty();
                            if approvals {
                                r.approvals.retain(|a| {
                                    a.deadline > now && (slow || !a.reply.is_disconnected())
                                });
                            }
                            let mcp = !r.mcp.confirms.is_empty();
                            if mcp {
                                r.mcp
                                    .confirms
                                    .retain(|a| a.deadline > now && !a.reply.is_disconnected());
                            }
                            if approvals || mcp {
                                cx.notify();
                            }
                            r.check_pane_waiters(cx);
                        })
                        .is_err()
                    {
                        break;
                    }
                })
                .detach();
                // host metrics for the path bar: sample the focused pane's host while the window is active
                cx.spawn_in(window, async move |this, cx| loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    if this
                        .update_in(cx, |r, w, cx| r.host_stats_tick(w, cx))
                        .is_err()
                    {
                        break;
                    }
                })
                .detach();
                // Check for pending extensions written by Windows Base NSIS installer on first run
                // (single source of truth; loads live installed list together so bundled packs are skipped).
                if !secondary() {
                    let pending_task = cx.background_executor().spawn(async move {
                        let ids = ssh_term_proto::ext::take_pending_extensions();
                        if ids.is_empty() {
                            return None;
                        }
                        let installed = ssh_term_proto::ext::list_installed();
                        Some((ids, installed))
                    });
                    cx.spawn(async move |this, cx| {
                        let Some((ids, installed)) = pending_task.await else {
                            return;
                        };
                        let _ = this.update(cx, |r, cx| {
                            let extm = r.ext_manager(cx);
                            extm.update(cx, |m, cx| {
                                m.enqueue_pending_with_installed(ids, installed, cx)
                            });
                        });
                    })
                    .detach();
                }
                // system tray: running-agent count + show / new terminal / quit (Linux SNI)
                #[cfg(target_os = "linux")]
                if !secondary()
                    && config::get().general.tray
                    && std::env::var("SHELLAX_NO_TRAY").is_err()
                {
                    let (ttx, trx) = flume::unbounded::<ssh_term_proto::tray::TrayCmd>();
                    let zh = matches!(
                        ssh_term_proto::i18n::current(),
                        ssh_term_proto::i18n::Lang::ZhCn
                    );
                    let trt = root.rt.handle().clone();
                    let (htx, hrx) = flume::bounded(1);
                    root.rt.spawn(async move {
                        let _ = htx.send(
                            ssh_term_proto::tray::spawn(ssh_term_proto::tray::AppTray {
                                agents: 0,
                                waiting: 0,
                                zh,
                                remote_host_on: config::get().remote.host_enabled,
                                remote_guests: 0,
                                remote_locked: config::get().remote.host_locked,
                                tx: ttx,
                            })
                            .await,
                        );
                    });
                    cx.spawn_in(window, async move |this, cx| {
                        let handle = match hrx.recv_async().await {
                            Ok(Ok(h)) => {
                                let _ = this.update(cx, |r, _| {
                                    r.log("tray", "StatusNotifierItem registered")
                                });
                                Some(h)
                            }
                            Ok(Err(e)) => {
                                let _ = this.update(cx, |r, _| r.log("tray", format!("{e:#}")));
                                None
                            }
                            Err(_) => None,
                        };
                        let Some(handle) = handle else { return };
                        let mut last = (usize::MAX, usize::MAX);
                        loop {
                            while let Ok(cmd) = trx.try_recv() {
                                let _ = this.update_in(cx, |r, w, cx| match cmd {
                                    ssh_term_proto::tray::TrayCmd::Show => w.activate_window(),
                                    ssh_term_proto::tray::TrayCmd::NewLocal => {
                                        w.activate_window();
                                        r.new_tab(Spec::Local, w, cx);
                                    }
                                    ssh_term_proto::tray::TrayCmd::ToggleRemoteHost => {
                                        r.toggle_remote_host_from_tray(cx);
                                    }
                                    ssh_term_proto::tray::TrayCmd::LockRemoteHost => {
                                        r.lock_remote_host_from_tray(cx);
                                    }
                                    ssh_term_proto::tray::TrayCmd::Quit => {
                                        r.log("tray", "quit");
                                        if r.should_close(w, cx) {
                                            w.remove_window();
                                            cx.quit();
                                        } else {
                                            w.activate_window();
                                        }
                                    }
                                });
                            }
                            let Ok(now) = this.update(cx, |r, cx| {
                                let leaves: Vec<_> =
                                    r.tabs.iter().flat_map(|t| t.layout.leaves()).collect();
                                let labels: Vec<_> = leaves
                                    .iter()
                                    .filter_map(|v| v.read(cx).agent_label())
                                    .collect();
                                (
                                    labels.len(),
                                    labels
                                        .iter()
                                        .filter(|(_, st)| *st == agent::AgentState::Blocked)
                                        .count(),
                                )
                            }) else {
                                break;
                            };
                            if now != last {
                                last = now;
                                let h = handle.clone();
                                trt.spawn(async move {
                                    h.update(move |t| {
                                        t.agents = now.0;
                                        t.waiting = now.1;
                                    })
                                    .await;
                                });
                            }
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(500))
                                .await;
                        }
                    })
                    .detach();
                }
                if let Some(m) = ssh_term_proto::managed::get() {
                    match &m.error {
                        Some(e) => {
                            root.log(
                                "policy.managed",
                                format!("path={} error={e:?} fail-closed", m.path.display()),
                            );
                            root.toast(tf("main.org_policy_error", &[("e", e)]), cx);
                        }
                        None => root.log(
                            "policy.managed",
                            format!(
                                "path={} hard_deny={} modes={:?} hosts={} retention_floor={:?}",
                                m.path.display(),
                                m.hard_deny.len(),
                                m.mode.allowed,
                                m.hosts.len(),
                                m.audit.retention_days
                            ),
                        ),
                    }
                }
                if let Some(e) = load_err.clone() {
                    root.toast(e, cx);
                }
                let st = config::get();
                let want_restore = secondary()
                    || ((st.general.startup == "restore"
                        || (st.session.restore_layout && st.general.startup != "blank"))
                        && std::env::var("SHELLAX_NO_RESTORE").is_err());
                let restored = want_restore && root.restore_layout(window, cx);
                // keep layout.json fresh (crash-safe) and save on close
                cx.spawn(async move |this, cx| loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(5))
                        .await;
                    if this.update(cx, |r, cx| r.save_layout(cx)).is_err() {
                        break;
                    }
                })
                .detach();
                let me = cx.entity().downgrade();
                window.on_window_should_close(cx, move |w, cx| {
                    me.update(cx, |r, cx| r.should_close(w, cx)).unwrap_or(true)
                });
                if let Some(dir) = open_dir {
                    if restored {
                        root.open_local_dir(&dir, window, cx);
                    } else {
                        root.tool = activity::Tool::Hosts;
                        let _ = config::update(|s| s.sidebar.tool = activity::Tool::Hosts.id().into());
                        let l = root.open_pane_with(
                            Spec::Local,
                            PaneInit {
                                cwd: Some(dir),
                                ..Default::default()
                            },
                            window,
                            cx,
                        );
                        let fh = l.read(cx).focus.clone();
                        root.tabs.push(Tab {
                            layout: Node::Leaf(l.clone()),
                            focused: l,
                            name: None,
                            task: None,
                            zoomed: None,
                            context_peer: None,
                        });
                        root.active = root.tabs.len() - 1;
                        window.focus(&fh, cx);
                    }
                } else if !restored && config::get().general.startup != "blank" {
                    let l = root.open_pane(Spec::Local, window, cx);
                    let mut layout = Node::Leaf(l.clone());
                    if let Some(t) = root.default_target.clone() {
                        if !root.block_proxy(&Spec::Ssh(t.clone()), false, window, cx) {
                            let r = root.open_pane(Spec::Ssh(t), window, cx);
                            layout.split(&l, r, Dir::Vertical);
                        }
                    }
                    let fh = l.read(cx).focus.clone();
                    root.tabs.push(Tab {
                        layout,
                        focused: l,
                        name: None,
                        task: None,
                        zoomed: None,
                        context_peer: None,
                    });
                    window.focus(&fh, cx);
                }
                let weak = cx.entity().downgrade();
                root._subs
                    .push(cx.intercept_keystrokes(move |ev, window, cx| {
                        let k = &ev.keystroke;
                        if k.key != "tab"
                            || k.modifiers.control
                            || k.modifiers.alt
                            || k.modifiers.platform
                        {
                            return;
                        }
                        let Some(ent) = weak.upgrade() else {
                            return;
                        };
                        let _ = ent.update(cx, |this, cx| {
                            if !matches!(this.overlay, Overlay::None) || this.sb_modal.is_some() {
                                return;
                            }
                            let focused = this.tabs.get(this.active).is_some_and(|t| {
                                t.layout.leaves().into_iter().any(|p| {
                                    p.read(cx).focus.is_focused(window) && !p.read(cx).embedded()
                                })
                            });
                            if !focused {
                                return;
                            }
                            // Only suppress GPUI keybinding-level Tab focus cycling here;
                            // GPUI's finish_dispatch_key_event still runs Capture phase once,
                            // where Root::capture_key_down forwards Tab to TermView::on_key.
                            window.prevent_default();
                            cx.stop_propagation();
                        });
                    }));
                root
            });
            cx.new(|cx| gpui_component::Root::new(view, window, cx))
        },
    )
    .unwrap();
    cx.activate(true);
}

/// First-run window. It is the only window until it closes, and the choices only reach config.toml
/// when the user finishes, so closing or skipping leaves the defaults.
fn open_setup(
    setup_themes: Vec<Arc<Theme>>,
    installed_fonts: Vec<String>,
    cx: &mut App,
    rt: Arc<tokio::runtime::Runtime>,
    themes: Vec<Arc<Theme>>,
    schemes: Vec<Arc<Scheme>>,
    default_target: Option<SshTarget>,
    links: Vec<String>,
    open_dir: Option<String>,
    load_err: Option<String>,
) {
    let bounds = Bounds::centered(None, size(px(760.), px(600.)), cx);
    if cx
        .open_window(
            chrome::window_options(bounds, Some("ShellAX".into())),
            |window, cx| {
                if !chrome::NATIVE_LIGHTS {
                    window.set_client_inset(px(0.));
                }
                let font_search = cx.new(|cx| gpui_component::input::InputState::new(window, cx));
                let view = cx.new(|cx| {
                    let setup = setup_view::SetupView::new(
                        setup_themes,
                        &installed_fonts,
                        font_search,
                        window,
                        cx,
                    );
                    // Paint with the suggested language before the first frame, so a Chinese Windows
                    // does not flash the English page and then switch.
                    ssh_term_proto::i18n::set_language(setup.language());
                    setup
                });
                // Taken exactly once. Both finishing and the title-bar close come through here: finishing
                // emits the event below, and the close button raises the same callback. remove_window alone
                // does not, which is why the app used to vanish instead of opening the main window.
                let pending = std::rc::Rc::new(std::cell::RefCell::new(Some((
                    rt,
                    themes,
                    schemes,
                    default_target,
                    links,
                    open_dir,
                    load_err,
                ))));
                let continue_to_main = move |completed: bool, w: &mut Window, cx: &mut App| {
                    if let Some((rt, themes, schemes, default_target, links, open_dir, load_err)) =
                        pending.borrow_mut().take()
                    {
                        // Reaching the main window at all counts as having seen setup, including the
                        // title-bar close, which never goes through the Skip button.
                        setup_view::mark_seen();
                        // Setup previews its theme in memory. Apply it once more against the window that is
                        // about to open, so "follow the system" resolves here instead of only when the row
                        // was clicked during setup.
                        if let Some(th) = setup_view::committed_theme(completed, &themes, cx) {
                            crate::theme::set_current(th.clone());
                            crate::theme::set_scheme(std::sync::Arc::new(th.to_scheme()));
                            crate::sync_component_theme(&th, cx);
                        }
                        open_main(cx, rt, themes, schemes, default_target, links, open_dir, load_err);
                    }
                    w.remove_window();
                };
                let on_done = continue_to_main.clone();
                window
                    .subscribe(&view, cx, move |_, ev: &setup_view::SetupEvent, w, cx| {
                        let setup_view::SetupEvent::Done(completed) = ev;
                        on_done(*completed, w, cx);
                    })
                    .detach();
                window.on_window_should_close(cx, move |w, cx| {
                    continue_to_main(false, w, cx);
                    false
                });
                cx.new(|cx| gpui_component::Root::new(view, window, cx))
            },
        )
        .is_err()
    {
        return;
    }
}

fn shown_title(v: &TermView) -> SharedString {
    v.shown_title()
}

/// Tab label. Embedded pages report their own current title, so a Homebrew tab
/// follows the package or list on screen.
fn pane_label(v: &TermView, cx: &gpui::App) -> SharedString {
    v.embed
        .as_ref()
        .map(|e| e.title(cx).into())
        .unwrap_or_else(|| v.shown_title())
}

/// Name of the local shell actually started (PRD 5.23 fix: was always "bash" on Windows).
pub(crate) fn shell_display_name() -> String {
    let s = config::get().terminal.shell.clone();
    let p = if s.is_empty() {
        ssh_term_proto::local::default_shell_path()
    } else {
        s
    };
    let base = p.rsplit(['/', '\\']).next().unwrap_or(&p).to_string();
    base.strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".EXE"))
        .unwrap_or(&base)
        .to_string()
}

/// Reorder `tabs` by moving `src` to `dst`, keeping `active` pointing at the same tab.
fn reorder_tabs_and_active<T>(tabs: &mut Vec<T>, active: &mut usize, src: usize, dst: usize) -> bool {
    if src == dst || src >= tabs.len() || dst >= tabs.len() {
        return false;
    }
    let moved = tabs.remove(src);
    tabs.insert(dst, moved);
    if *active == src {
        *active = dst;
    } else if src < *active && *active <= dst {
        *active -= 1;
    } else if dst <= *active && *active < src {
        *active += 1;
    }
    true
}

struct QuitSummary {
    active_panes: usize,
    live_non_daemon: usize,
    daemon_panes: usize,
    running_agents: usize,
    by_module: Vec<(activity::Tool, usize)>,
}

fn collapse_split_save(
    vertical: bool,
    ratio: f32,
    a: Option<ssh_term_proto::session_store::NodeSave>,
    b: Option<ssh_term_proto::session_store::NodeSave>,
) -> Option<ssh_term_proto::session_store::NodeSave> {
    match (a, b) {
        (Some(a), Some(b)) => Some(ssh_term_proto::session_store::NodeSave::Split {
            vertical,
            ratio,
            a: Box::new(a),
            b: Box::new(b),
        }),
        (Some(only), None) | (None, Some(only)) => Some(only),
        (None, None) => None,
    }
}

fn should_persist_agent_tab(has_worktree: bool, has_live_daemon: bool) -> bool {
    has_worktree || has_live_daemon
}

fn should_restore_saved_agent_tab(
    secondary_window: bool,
    has_worktree: bool,
    has_live_daemon: bool,
) -> bool {
    secondary_window || has_worktree || has_live_daemon
}

fn node_has_alive_daemon(
    node: &ssh_term_proto::session_store::NodeSave,
    alive_daemons: &std::collections::HashSet<String>,
) -> bool {
    if alive_daemons.is_empty() {
        return false;
    }
    match node {
        ssh_term_proto::session_store::NodeSave::Leaf {
            pane:
                ssh_term_proto::session_store::PaneSave::Local {
                    daemon_id: Some(id),
                    ..
                },
        } => alive_daemons.contains(id),
        ssh_term_proto::session_store::NodeSave::Leaf { .. } => false,
        ssh_term_proto::session_store::NodeSave::Split { a, b, .. } => {
            node_has_alive_daemon(a, alive_daemons) || node_has_alive_daemon(b, alive_daemons)
        }
    }
}

fn remap_saved_active(index_map: &[Option<usize>], active: usize) -> usize {
    index_map
        .get(active)
        .copied()
        .flatten()
        .or_else(|| {
            index_map
                .get(..active.min(index_map.len()))
                .and_then(|s| s.iter().rev().flatten().copied().next())
        })
        .or_else(|| index_map.iter().flatten().copied().next())
        .unwrap_or(0)
}

#[cfg(test)]
mod tab_reorder_tests {
    use super::{
        collapse_split_save, node_has_alive_daemon, remap_saved_active, reorder_tabs_and_active,
        should_persist_agent_tab, should_restore_saved_agent_tab,
    };
    use ssh_term_proto::session_store::{NodeSave, PaneSave};
    use std::collections::HashSet;

    #[test]
    fn move_right_and_left_updates_active_tab_index() {
        let mut tabs = vec!["a", "b", "c", "d"];
        let mut active = 0;
        assert!(reorder_tabs_and_active(&mut tabs, &mut active, 0, 2));
        assert_eq!(tabs, vec!["b", "c", "a", "d"]);
        assert_eq!(active, 2);

        // Moving a different tab past active shifts active back accordingly.
        assert!(reorder_tabs_and_active(&mut tabs, &mut active, 3, 1));
        assert_eq!(tabs, vec!["b", "d", "c", "a"]);
        assert_eq!(active, 3);

        // Moving active tab leftward keeps it active.
        assert!(reorder_tabs_and_active(&mut tabs, &mut active, 3, 0));
        assert_eq!(tabs, vec!["a", "b", "d", "c"]);
        assert_eq!(active, 0);

        // Moving a right tab across an active tab > 0 shifts active right.
        active = 1;
        assert!(reorder_tabs_and_active(&mut tabs, &mut active, 2, 0));
        assert_eq!(tabs, vec!["d", "a", "b", "c"]);
        assert_eq!(active, 2);
    }

    #[test]
    fn noop_when_same_or_out_of_bounds() {
        let mut tabs = vec!["a", "b"];
        let mut active = 1;
        assert!(!reorder_tabs_and_active(&mut tabs, &mut active, 1, 1));
        assert!(!reorder_tabs_and_active(&mut tabs, &mut active, 2, 0));
        assert!(!reorder_tabs_and_active(&mut tabs, &mut active, 0, 2));
        assert_eq!(tabs, vec!["a", "b"]);
        assert_eq!(active, 1);
    }

    #[test]
    fn collapse_split_drops_non_persisted_children() {
        let leaf = NodeSave::Leaf {
            pane: PaneSave::Local {
                cwd: "/tmp".into(),
                daemon_id: None,
                resume: None,
                agent_session: None,
            },
        };
        assert!(collapse_split_save(true, 0.5, None, None).is_none());
        assert!(matches!(
            collapse_split_save(true, 0.5, Some(leaf.clone()), None),
            Some(NodeSave::Leaf { .. })
        ));
        assert!(matches!(
            collapse_split_save(false, 0.5, None, Some(leaf.clone())),
            Some(NodeSave::Leaf { .. })
        ));
        assert!(matches!(
            collapse_split_save(true, 0.5, Some(leaf.clone()), Some(leaf)),
            Some(NodeSave::Split { vertical: true, .. })
        ));
    }

    #[test]
    fn remap_saved_active_handles_dropped_tabs() {
        // Tabs 0 (saved -> 0), 1 (dropped), 2 (saved -> 1), 3 (dropped)
        let map = vec![Some(0), None, Some(1), None];
        assert_eq!(remap_saved_active(&map, 0), 0);
        assert_eq!(remap_saved_active(&map, 1), 0);
        assert_eq!(remap_saved_active(&map, 2), 1);
        assert_eq!(remap_saved_active(&map, 3), 1);
        assert_eq!(remap_saved_active(&[None, Some(0)], 0), 0);
        assert_eq!(remap_saved_active(&[None, None], 1), 0);
    }

    #[test]
    fn agent_tab_persistence_only_keeps_worktree_or_live_daemon() {
        assert!(!should_persist_agent_tab(false, false));
        assert!(should_persist_agent_tab(true, false));
        assert!(should_persist_agent_tab(false, true));

        assert!(!should_restore_saved_agent_tab(false, false, false));
        assert!(should_restore_saved_agent_tab(true, false, false));
        assert!(should_restore_saved_agent_tab(false, true, false));
        assert!(should_restore_saved_agent_tab(false, false, true));
    }

    #[test]
    fn node_has_alive_daemon_checks_leaves_and_splits() {
        let alive: HashSet<String> = ["d-alive".to_string()].into_iter().collect();
        let dead_leaf = NodeSave::Leaf {
            pane: PaneSave::Local {
                cwd: "/tmp".into(),
                daemon_id: Some("d-dead".into()),
                resume: None,
                agent_session: None,
            },
        };
        let alive_leaf = NodeSave::Leaf {
            pane: PaneSave::Local {
                cwd: "/tmp".into(),
                daemon_id: Some("d-alive".into()),
                resume: None,
                agent_session: None,
            },
        };
        let split = NodeSave::Split {
            vertical: true,
            ratio: 0.5,
            a: Box::new(dead_leaf.clone()),
            b: Box::new(alive_leaf.clone()),
        };

        assert!(!node_has_alive_daemon(&dead_leaf, &alive));
        assert!(node_has_alive_daemon(&alive_leaf, &alive));
        assert!(node_has_alive_daemon(&split, &alive));
        assert!(!node_has_alive_daemon(&split, &HashSet::new()));
    }
}
