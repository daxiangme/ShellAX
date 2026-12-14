//! Per-module workspaces: every left-strip module (terminal, SFTP, database, Redis, Docker)
//! owns its own set of tabs. The tab row and the main area show only the current module's
//! tabs; a module without tabs shows its own empty state. The last active tab of each module
//! is remembered, and opening a tab from anywhere brings its module to the front.
use gpui::{div, prelude::*, px, AnyElement, App, Context, EntityId, SharedString, Window};
use ssh_term_proto::i18n::t;

use crate::actions::Action;
use crate::activity::Tool;
use crate::termview::{Embed, TermView};
use crate::theme::{c, cur};
use crate::ui::{self, icon, IconName};
use crate::{config, Root, Tab};

impl Tool {
    /// The workspace a module shows.
    pub fn workspace(self) -> Tool {
        self
    }
}

/// Module a pane belongs to, from what it hosts (an explicit `ws` wins, e.g. a container shell).
pub(crate) fn pane_module(v: &TermView, cx: &App) -> Tool {
    if let Some(w) = v.ws {
        return w;
    }
    if v.sftp.is_some() {
        return Tool::Sftp;
    }
    if v.db.is_some() {
        return Tool::Database;
    }
    match &v.embed {
        Some(Embed::Kv(_)) => Tool::Redis,
        Some(Embed::Dock(_) | Embed::Log(_)) => Tool::Docker,
        Some(Embed::Mongo(_)) => Tool::Database,
        Some(Embed::Gone(g)) => g.read(cx).module,
        Some(Embed::Tool(_)) => Tool::Tools,
        Some(Embed::Brew(_)) => Tool::Brew,
        Some(Embed::Port(_)) => Tool::Ports,
        Some(Embed::Rdp(_) | Embed::BatchOps(_)) => Tool::Hosts,
        None => Tool::Hosts,
    }
}

impl Root {
    pub(crate) fn tab_module(tab: &Tab, cx: &App) -> Tool {
        pane_module(tab.layout.leaves()[0].read(cx), cx)
    }
    pub(crate) fn tab_key(tab: &Tab) -> EntityId {
        tab.layout.leaves()[0].entity_id()
    }
    /// Indexes of the current module's tabs inside the active target context, in order.
    pub(crate) fn ws_tabs(&self, cx: &App) -> Vec<usize> {
        let ws = self.tool.workspace();
        let peer = self.active_context.peer_id();
        (0..self.tabs.len())
            .filter(|&i| {
                Self::tab_module(&self.tabs[i], cx) == ws
                    && self.tabs[i].context_peer.as_deref() == peer
            })
            .collect()
    }
    pub(crate) fn active_peer_key(&self) -> Option<String> {
        self.active_context.peer_id().map(String::from)
    }
    pub(crate) fn agent_session_open(&self) -> bool {
        self.agent_session_open_contexts.contains(&self.active_peer_key())
    }
    pub(crate) fn set_agent_session_open(&mut self, open: bool) {
        let key = self.active_peer_key();
        self.set_agent_session_open_for(key, open);
    }
    pub(crate) fn set_agent_session_open_for(&mut self, peer: Option<String>, open: bool) {
        if open {
            self.agent_session_open_contexts.insert(peer);
        } else {
            self.agent_session_open_contexts.remove(&peer);
        }
    }
    pub(crate) fn ws_last_get(&self, ws_id: &'static str) -> Option<EntityId> {
        self.ws_last.get(&(self.active_peer_key(), ws_id)).copied()
    }
    pub(crate) fn ws_last_set(&mut self, ws_id: &'static str, key: EntityId) {
        self.ws_last.insert((self.active_peer_key(), ws_id), key);
    }
    /// Pick the tab index to show for `ws` in the active context, respecting `ws_last`,
    /// `agent_session_open`, and skipping dormant lazy-restored Agent tabs.
    pub(crate) fn pick_ws_tab(&self, ws: Tool, cx: &App) -> Option<usize> {
        let peer = self.active_context.peer_id();
        let candidates: Vec<(usize, EntityId, bool)> = (0..self.tabs.len())
            .filter(|&i| {
                Self::tab_module(&self.tabs[i], cx) == ws
                    && self.tabs[i].context_peer.as_deref() == peer
            })
            .map(|i| {
                let pending =
                    ws == Tool::Agents && Self::tab_has_pending_agent_resume(&self.tabs[i], cx);
                (i, Self::tab_key(&self.tabs[i]), pending)
            })
            .collect();
        select_module_tab(
            ws == Tool::Agents,
            self.agent_session_open(),
            &candidates,
            self.ws_last_get(ws.id()),
        )
    }
    /// Is the active tab one of the current module's (false = module empty state is shown)?
    pub(crate) fn active_in_ws(&self, cx: &App) -> bool {
        let ws = self.tool.workspace();
        if ws == Tool::Agents && !self.agent_session_open() {
            return false;
        }
        let peer = self.active_context.peer_id();
        self.tabs.get(self.active).is_some_and(|t| {
            Self::tab_module(t, cx) == ws && t.context_peer.as_deref() == peer
        })
    }

    pub(crate) fn tab_in_active_context(&self, tab: &Tab) -> bool {
        tab.context_peer.as_deref() == self.active_context.peer_id()
    }

    /// Switches the entire ShellAX workbench between `TargetContext::Local` and `TargetContext::Remote`.
    pub(crate) fn switch_context(
        &mut self,
        next: crate::remote_ctx::TargetContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_context.is_remote() && !next.is_remote() {
            self.log("remote.return_local", "");
        }
        self.active_context = next;
        self.ws_seen = None;
        self.dir_pick = None;
        self.remote_state.context_menu_open = false;
        self.remote_state.context_menu_closed_at = None;
        self.remote_state.collapsed_groups.clear();
        if !self.tool.is_enabled_for_context(&self.active_context)
            || self.tool == Tool::Remote
        {
            self.tool = Tool::Hosts;
            let _ = config::update(|s| s.sidebar.tool = Tool::Hosts.id().into());
        }
        let ws = self.tool.workspace();
        if let Some(i) = self.pick_ws_tab(ws, cx) {
            self.active = i;
            self.ws_seen = Some(Self::tab_key(&self.tabs[i]));
            self.focus_active(window, cx);
        } else {
            if ws == Tool::Agents {
                self.set_agent_session_open(false);
            }
            self.ws_seen = self.tabs.get(self.active).map(Self::tab_key);
            window.blur(cx);
        }
        *self.dir_feed.borrow_mut() = self.dir_feed_now(cx);
        self.refresh_host_dock_for_context(window, cx);
        cx.notify();
    }

    /// Called every frame: when code made another tab active (opened a DB tab from the tree, a
    /// container shell, a restored layout …) its module comes to the front.
    pub(crate) fn sync_workspace(&mut self, cx: &mut Context<Self>) {
        if !self.tool.is_enabled_for_context(&self.active_context) {
            self.tool = Tool::Hosts;
            let _ = config::update(|s| s.sidebar.tool = "hosts".into());
            self.ws_seen = None;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let (mut key, mut m) = (Self::tab_key(tab), Self::tab_module(tab, cx));
        match self.ws_seen {
            None => {
                // first frame after start / restore: show the remembered module's own tab
                // (except Agent, which stays on its landing view until the user clicks a session).
                self.ws_seen = Some(key);
                let ws = self.tool.workspace();
                if m != ws {
                    if let Some(i) = self.pick_ws_tab(ws, cx) {
                        self.active = i;
                        key = Self::tab_key(&self.tabs[i]);
                        m = Self::tab_module(&self.tabs[i], cx);
                        self.ws_seen = Some(key);
                    }
                }
            }
            Some(k) if k != key => {
                self.ws_seen = Some(key);
                if m != self.tool.workspace() && m.is_enabled_for_context(&self.active_context) {
                    self.tool = m;
                    let _ = config::update(|s| s.sidebar.tool = m.id().into());
                }
            }
            _ => {}
        }
        if self.active_in_ws(cx) {
            self.ws_last_set(m.id(), key);
        }
        self.wake_active_agent_tab_if_needed(cx);
    }

    /// If the currently active module was disabled in Settings, safely switch back to `Tool::Hosts`
    /// without kicking the user out of the Settings tab if Settings is open.
    pub(crate) fn ensure_active_tool_enabled(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tool.is_enabled_for_context(&self.active_context) {
            return;
        }
        self.tool = Tool::Hosts;
        let _ = config::update(|s| s.sidebar.tool = "hosts".into());
        if self.settings_active() {
            if let Some(i) = self.pick_ws_tab(Tool::Hosts, cx) {
                self.active = i;
            }
            self.ws_seen = self.tabs.get(self.active).map(Self::tab_key);
            cx.notify();
        } else {
            self.show_module(window, cx);
        }
    }

    /// The module changed: show its last active tab (or its empty state).
    pub(crate) fn show_module(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws = self.tool.workspace();
        if self.active_in_ws(cx) {
            self.ws_seen = self.tabs.get(self.active).map(Self::tab_key);
            self.leave_settings();
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        if ws == Tool::Agents && !self.agent_session_open() {
            // Keep Agent on its landing view until the user explicitly clicks a session.
            self.ws_seen = self.tabs.get(self.active).map(Self::tab_key);
            window.blur(cx);
            cx.notify();
            return;
        }
        if let Some(i) = self.pick_ws_tab(ws, cx) {
            self.active = i;
            self.ws_seen = Some(Self::tab_key(&self.tabs[i]));
            self.leave_settings();
            self.focus_active(window, cx);
        } else {
            if ws == Tool::Agents {
                self.set_agent_session_open(false);
            }
            // keep the hidden tab active but do not let it pull its module back
            self.ws_seen = self.tabs.get(self.active).map(Self::tab_key);
            window.blur(cx);
        }
        cx.notify();
    }

    /// Whether the current module hides its top tab strip behind the single-session breadcrumb.
    pub(crate) fn nav_tabs_hidden(&self) -> bool {
        let sidebar_open =
            self.sidebar_visible && self.sb_reveal.as_ref().is_none_or(|r| r.expanding());
        !config::get().sidebar.show_nav_tabs
            && sidebar_open
            && self.tool.profile().tabs == crate::activity::TabMode::HiddenWhenSidebarOpen
    }
    /// True when every pane in `tab` is still waiting on lazy Agent resume and has not been woken.
    fn tab_has_pending_agent_resume(tab: &Tab, cx: &App) -> bool {
        let leaves = tab.layout.leaves();
        !leaves.is_empty()
            && leaves
                .iter()
                .all(|p| p.read(cx).pending_agent_resume.is_some())
    }
    /// After tab `closed_module`'s tab went away: stay inside that module when it has tabs left.
    /// In Agent breadcrumb mode (tab strip hidden), closing the active session returns directly to
    /// the welcome page instead of stepping through hidden background tabs; when Agent tabs are
    /// visible, skip un-woken lazy-restore tabs so closing never auto-resumes dormant sessions.
    pub(crate) fn after_close(&mut self, closed_module: Tool, near: usize, cx: &App) {
        let peer = self.active_context.peer_id();
        if closed_module == Tool::Agents {
            let live_same: Vec<usize> = (0..self.tabs.len())
                .filter(|&i| {
                    Self::tab_module(&self.tabs[i], cx) == Tool::Agents
                        && self.tabs[i].context_peer.as_deref() == peer
                        && !Self::tab_has_pending_agent_resume(&self.tabs[i], cx)
                })
                .collect();
            if let Some(i) = select_after_close_agent_tab(
                self.tool.workspace() == Tool::Agents,
                self.nav_tabs_hidden(),
                &live_same,
                near,
            ) {
                self.active = i;
            } else {
                self.set_agent_session_open(false);
            }
            self.ws_seen = self.tabs.get(self.active).map(Self::tab_key);
            return;
        }
        let same: Vec<usize> = (0..self.tabs.len())
            .filter(|&i| {
                Self::tab_module(&self.tabs[i], cx) == closed_module
                    && self.tabs[i].context_peer.as_deref() == peer
            })
            .collect();
        if let Some(&i) = same.iter().rev().find(|&&i| i < near).or(same.first()) {
            self.active = i;
        }
        self.ws_seen = self.tabs.get(self.active).map(Self::tab_key);
    }

    /// "+" in the tab row outside the terminal module; false = terminal (use the new-tab menu).
    pub(crate) fn new_module_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.tool.workspace() {
            Tool::Sftp => self.open_sftp_tab(None, None, None, window, cx),
            Tool::Database => self.db_new_query(None, window, cx),
            Tool::Redis => self.open_asset_dialog(crate::kv_ui::AssetKind::Redis, None, window, cx),
            Tool::Docker => {
                self.open_asset_dialog(crate::kv_ui::AssetKind::Docker, None, window, cx)
            }
            Tool::Tools => {
                if !self.sidebar_visible {
                    self.toggle_sidebar(cx);
                }
            }
            Tool::Brew => self.open_brew_install(window, cx),
            Tool::Ports => self.open_ports_tab(None, window, cx),
            Tool::Agents => self.open_new_task_dialog(window, cx),
            _ => return false,
        }
        true
    }

    /// Drop one shortcut from the empty state. A tool is also removed from the recent list.
    fn dismiss_empty(&mut self, key: String, cx: &mut Context<Self>) {
        self.dismiss_empty_many(vec![key], false, cx);
    }

    /// Drop the shortcuts currently shown. `wipe_recent` clears the whole tool recent list.
    fn dismiss_empty_many(&mut self, keys: Vec<String>, wipe_recent: bool, cx: &mut Context<Self>) {
        let _ = config::update(|s| {
            if wipe_recent {
                s.sidebar.tools_recent.clear();
            }
            for key in &keys {
                if let Some(id) = key.strip_prefix("tool:") {
                    let was_recent = s.sidebar.tools_recent.iter().any(|x| x == id);
                    s.sidebar.tools_recent.retain(|x| x != id);
                    // A favorite or starter item stays unless added to `empty_hide`.
                    if (!was_recent || s.sidebar.tools_fav.iter().any(|x| x == id))
                        && !s.sidebar.empty_hide.iter().any(|k| k == key)
                    {
                        s.sidebar.empty_hide.push(key.clone());
                    }
                    continue;
                }
                if !s.sidebar.empty_hide.iter().any(|k| k == key) {
                    s.sidebar.empty_hide.push(key.clone());
                }
            }
        });
        cx.notify();
    }

    /// Next / previous tab inside the current module.
    pub(crate) fn cycle_ws_tab(&mut self, forward: bool, cx: &App) {
        let mine = self.ws_tabs(cx);
        if mine.is_empty() {
            return;
        }
        let pos = self
            .active_in_ws(cx)
            .then(|| mine.iter().position(|&i| i == self.active))
            .flatten();
        let n = mine.len();
        let next = match pos {
            Some(p) => {
                if forward {
                    (p + 1) % n
                } else {
                    (p + n - 1) % n
                }
            }
            None => {
                if forward {
                    0
                } else {
                    n - 1
                }
            }
        };
        if self.tool.workspace() == Tool::Agents {
            self.set_agent_session_open(true);
        }
        self.active = mine[next];
    }

    /// Main area when the current module has no open tabs.
    pub(crate) fn ws_empty(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let tool = self.tool.workspace();
        if tool == Tool::Agents {
            return self.agents_ws_empty(cx);
        }
        let s = config::get();
        let hidden = s.sidebar.empty_hide.clone();
        let shown = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let row = |id: SharedString,
                   ic: IconName,
                   main: String,
                   sub: String,
                   hide: String,
                   cx: &mut Context<Self>| {
            shown.borrow_mut().push(hide.clone());
            let hide2 = hide.clone();
            let grp = SharedString::from(format!("ws-row-{id}"));
            ui::list_row(id, 0, false)
                .group(grp.clone())
                .mx_0()
                .w_full()
                .h(px(ui::H_LARGE + 6.))
                .pl(px(ui::SP_2 + 2.))
                .pr(px(ui::SP_2))
                .rounded(px(ui::R_MD))
                .gap(px(10.))
                .child(
                    div()
                        .size(px(22.))
                        .flex_shrink_0()
                        .rounded(px(ui::R_SM))
                        .bg(crate::theme::sub_bg())
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(ic, ui::IC_SM, c(th.overlay1))),
                )
                .child(ui::row_title(main).flex_1())
                .child(ui::row_meta(sub).flex_shrink_0())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .invisible()
                        .group_hover(grp, |s| s.visible())
                        .child(ui::kbd("enter"))
                        .child(
                            ui::icon_button(
                                SharedString::from(format!("ws-x-{hide}")),
                                IconName::X,
                                ui::IconBtn::Sm,
                                t("ws.dismiss"),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.dismiss_empty(hide2.clone(), cx);
                            })),
                        ),
                )
        };
        let (title, hint) = match tool {
            Tool::Hosts => {
                if let Some(rc) = self.active_context.remote() {
                    (t("remote.empty_hosts_title"), rc.alias.as_str())
                } else {
                    (t("ui.no_open_terminals"), "")
                }
            }
            Tool::Sftp => (t("ws.sftp_title"), t("ws.sftp_hint")),
            Tool::Database => (t("ws.db_title"), t("ws.db_hint")),
            Tool::Redis => (t("ws.redis_title"), t("ws.redis_hint")),
            Tool::Docker => (t("ws.docker_title"), t("ws.docker_hint")),
            Tool::Tools => (t("ws.tools_title"), t("ws.tools_hint")),
            Tool::Brew => (t("ws.brew_title"), t("ws.brew_hint")),
            Tool::Ports => (t("tool.ports"), t("tool.ports_desc")),
            _ => (t("ui.no_open_terminals"), ""),
        };
        let mut list = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .p(px(ui::SP_1))
            .max_h(px(320.))
            .id("ws-list")
            .overflow_y_scroll();
        let mut buttons = div().flex().gap_2();
        match tool {
            Tool::Sftp => {
                for (i, h) in s
                    .hosts
                    .iter()
                    .filter(|h| !hidden.iter().any(|k| k == &format!("sftp:{}", h.name)))
                    .take(12)
                    .enumerate()
                {
                    let name = h.name.clone();
                    let hide = format!("sftp:{name}");
                    list = list.child(
                        row(
                            format!("ws-h-{i}").into(),
                            IconName::Server,
                            h.name.clone(),
                            h.host.clone(),
                            hide,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, w, cx| {
                            let tg = this.target_for(&name);
                            this.open_sftp_tab(tg, None, None, w, cx);
                        })),
                    );
                }
                buttons = buttons.child(ui::button("ws-sftp-new", t("ws.sftp_open"), 1).on_click(
                    cx.listener(|this, _, w, cx| this.open_sftp_tab(None, None, None, w, cx)),
                ));
            }
            Tool::Database => {
                for (i, d) in
                    s.db.iter()
                        .filter(|d| !hidden.iter().any(|k| k == &format!("db:{}", d.id)))
                        .take(12)
                        .enumerate()
                {
                    let id = d.id.clone();
                    let hide = format!("db:{id}");
                    list = list.child(
                        row(
                            format!("ws-d-{i}").into(),
                            IconName::Database,
                            d.name.clone(),
                            d.kind.ui_name().to_string(),
                            hide,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.db_new_query(Some(id.clone()), w, cx)
                        })),
                    );
                }
                buttons =
                    buttons.child(ui::button("ws-db-new", t("db.new_connection"), 1).on_click(
                        cx.listener(|this, _, w, cx| this.run(Action::NewDbConnection, w, cx)),
                    ));
            }
            Tool::Redis => {
                for (i, r) in s
                    .redis
                    .iter()
                    .filter(|r| !hidden.iter().any(|k| k == &format!("redis:{}", r.id)))
                    .take(12)
                    .enumerate()
                {
                    let id = r.id.clone();
                    let hide = format!("redis:{id}");
                    list = list.child(
                        row(
                            format!("ws-r-{i}").into(),
                            IconName::Layers,
                            r.name.clone(),
                            String::new(),
                            hide,
                            cx,
                        )
                        .on_click(
                            cx.listener(move |this, _, w, cx| this.open_redis_tab(&id, w, cx)),
                        ),
                    );
                }
                buttons = buttons.child(ui::button("ws-redis-new", t("ws.redis_new"), 1).on_click(
                    cx.listener(|this, _, w, cx| {
                        this.open_asset_dialog(crate::kv_ui::AssetKind::Redis, None, w, cx)
                    }),
                ));
            }
            Tool::Docker => {
                for (i, e) in s
                    .docker
                    .iter()
                    .filter(|e| !hidden.iter().any(|k| k == &format!("docker:{}", e.id)))
                    .take(12)
                    .enumerate()
                {
                    let id = e.id.clone();
                    let hide = format!("docker:{id}");
                    list = list.child(
                        row(
                            format!("ws-k-{i}").into(),
                            IconName::Container,
                            e.name.clone(),
                            String::new(),
                            hide,
                            cx,
                        )
                        .on_click(
                            cx.listener(move |this, _, w, cx| this.open_docker_tab(&id, w, cx)),
                        ),
                    );
                }
                buttons =
                    buttons.child(ui::button("ws-docker-new", t("ws.docker_new"), 1).on_click(
                        cx.listener(|this, _, w, cx| {
                            this.open_asset_dialog(crate::kv_ui::AssetKind::Docker, None, w, cx)
                        }),
                    ));
            }
            Tool::Brew => {
                buttons = buttons.child(
                    ui::button("ws-brew-open", t("ws.brew_open"), 1)
                        .on_click(cx.listener(|this, _, w, cx| this.open_brew(w, cx))),
                );
            }
            Tool::Ports => {
                buttons = buttons.child(
                    ui::button("ws-ports-open", t("ux.pf_open_ws"), 1)
                        .on_click(cx.listener(|this, _, w, cx| this.open_ports_tab(None, w, cx))),
                );
            }
            Tool::Tools => {
                let all = crate::tools_ui::all_tools();
                let mut ids: Vec<String> = s
                    .sidebar
                    .tools_fav
                    .iter()
                    .chain(&s.sidebar.tools_recent)
                    .cloned()
                    .collect();
                ids.dedup();
                ids.retain(|id| !hidden.iter().any(|k| k == &format!("tool:{id}")));
                if ids.is_empty() {
                    for def_id in [
                        "json",
                        "timestamp",
                        "base64",
                        "regex",
                        "cron",
                        "password",
                        "uuid",
                        "color",
                        "url",
                        "sha",
                    ] {
                        if !hidden.iter().any(|k| k == &format!("tool:{def_id}")) {
                            ids.push(def_id.to_string());
                        }
                    }
                }
                let mut seen = std::collections::HashSet::new();
                for (i, sp) in ids
                    .iter()
                    .filter(|x| seen.insert((*x).clone()))
                    .filter_map(|x| all.iter().find(|s| &s.id == x))
                    .take(10)
                    .enumerate()
                {
                    let id = sp.id.clone();
                    let hide = format!("tool:{id}");
                    list = list.child(
                        row(
                            format!("ws-t-{i}").into(),
                            IconName::PencilRuler,
                            sp.name.clone(),
                            ssh_term_proto::tools::cat_label(&sp.cat),
                            hide,
                            cx,
                        )
                        .on_click(
                            cx.listener(move |this, _, w, cx| this.open_tool(&id, None, w, cx)),
                        ),
                    );
                }
            }
            _ => {
                let open_label = if self.active_context.is_remote() {
                    t("remote.open_remote_terminal")
                } else {
                    t("ui.open_local_terminal")
                };
                buttons = buttons
                    .child(
                        ui::button("empty-local", open_label, 1).on_click(
                            cx.listener(|this, _, w, cx| {
                                this.new_tab(crate::termview::Spec::Local, w, cx)
                            }),
                        ),
                    )
                    .child(
                        ui::button("empty-palette", t("ui.command_palette"), 0)
                            .on_click(cx.listener(|this, _, w, cx| this.open_palette(w, cx))),
                    )
                    .when(!self.closed_tabs.is_empty(), |d| {
                        d.child(
                            ui::button("empty-reopen", t("tab.reopen"), 0)
                                .on_click(cx.listener(|this, _, w, cx| this.reopen_closed(w, cx))),
                        )
                    });
            }
        }
        let shown = shown.borrow().clone();
        if !shown.is_empty() {
            let keys = shown.clone();
            let wipe_recent = tool == Tool::Tools;
            buttons = buttons.child(ui::button("ws-clear", t("ws.clear"), 0).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.dismiss_empty_many(keys.clone(), wipe_recent, cx)
                }),
            ));
        }
        let has_recent = !shown.is_empty();
        // 图标 / 标题 / 说明走 empty_state；最近项列表以 Raycast 风格卡片容器排在其下方
        let pal_bind = Action::CommandPalette.binding();
        let new_bind = Action::NewLocalTab.binding();
        div()
            .flex_1()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(ui::SP_4))
            .child(
                ui::empty_state(
                    if tool == Tool::Hosts {
                        IconName::SquareTerminal
                    } else {
                        tool.icon()
                    },
                    title.to_string(),
                    (!hint.is_empty()).then(|| hint.to_string().into()),
                    vec![],
                    true,
                )
                .flex_none()
                .py_0(),
            )
            .when(has_recent, |d| {
                d.child(
                    div()
                        .w(px(460.))
                        .max_w(gpui::relative(0.9))
                        .rounded(px(ui::R_LG))
                        .bg(crate::theme::sub_bg())
                        .border_1()
                        .border_color(crate::theme::divider())
                        .overflow_hidden()
                        .child(list),
                )
            })
            .child(buttons)
            .child(
                div()
                    .mt(px(ui::SP_1))
                    .flex()
                    .items_center()
                    .gap(px(ui::SP_4))
                    .text_size(px(ui::fs_caption()))
                    .text_color(c(th.overlay1))
                    .when(!pal_bind.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(ui::kbd(&pal_bind))
                                .child(t("ui.command_palette")),
                        )
                    })
                    .when(!new_bind.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(ui::kbd(&new_bind))
                                .child(t("ui.new_tab")),
                        )
                    }),
            )
            .into_any_element()
    }
}

fn select_module_tab<K: Copy + PartialEq>(
    is_agents: bool,
    agent_session_open: bool,
    tabs: &[(usize, K, bool)],
    last_key: Option<K>,
) -> Option<usize> {
    if is_agents && !agent_session_open {
        return None;
    }
    let eligible = |pending: bool| !is_agents || !pending;
    if let Some(last) = last_key {
        if let Some(&(idx, _, _)) = tabs
            .iter()
            .find(|&&(_, key, pending)| eligible(pending) && key == last)
        {
            return Some(idx);
        }
    }
    tabs.iter()
        .rev()
        .find(|&&(_, _, pending)| eligible(pending))
        .map(|&(idx, _, _)| idx)
}

fn select_after_close_agent_tab(
    in_agents_ws: bool,
    nav_tabs_hidden: bool,
    remaining_live_agent_tabs: &[usize],
    near: usize,
) -> Option<usize> {
    if in_agents_ws && nav_tabs_hidden {
        return None;
    }
    remaining_live_agent_tabs
        .iter()
        .rev()
        .find(|&&i| i < near)
        .or(remaining_live_agent_tabs.first())
        .copied()
}

#[cfg(test)]
mod tests {
    use super::{select_after_close_agent_tab, select_module_tab};

    #[test]
    fn agents_stays_on_welcome_when_session_not_open() {
        let tabs = [(0, 100u64, false), (1, 101u64, true)];
        assert_eq!(select_module_tab(true, false, &tabs, Some(100)), None);
        assert_eq!(select_module_tab(true, false, &tabs, None), None);
    }

    #[test]
    fn agents_restores_last_active_live_session() {
        let tabs = [(0, 100u64, false), (2, 102u64, false), (3, 103u64, true)];
        assert_eq!(select_module_tab(true, true, &tabs, Some(100)), Some(0));
    }

    #[test]
    fn agents_skips_dormant_pending_resume_tabs_on_fallback() {
        let tabs_with_live = [(0, 100u64, false), (1, 101u64, true)];
        assert_eq!(
            select_module_tab(true, true, &tabs_with_live, Some(101)),
            Some(0)
        );
        assert_eq!(
            select_module_tab(true, true, &tabs_with_live, Some(999)),
            Some(0)
        );

        let only_pending = [(0, 100u64, true), (1, 101u64, true)];
        assert_eq!(select_module_tab(true, true, &only_pending, Some(100)), None);
        assert_eq!(select_module_tab(true, true, &only_pending, None), None);
    }

    #[test]
    fn non_agent_module_restores_last_or_latest_tab() {
        let tabs = [(0, 100u64, true), (1, 101u64, false)];
        assert_eq!(select_module_tab(false, false, &tabs, Some(100)), Some(0));
        assert_eq!(select_module_tab(false, false, &tabs, None), Some(1));
    }

    #[test]
    fn breadcrumb_mode_returns_to_welcome_even_with_background_agent_tabs() {
        assert_eq!(select_after_close_agent_tab(true, true, &[0, 2, 4], 3), None);
        assert_eq!(select_after_close_agent_tab(true, true, &[0], 1), None);
    }

    #[test]
    fn visible_tab_bar_selects_adjacent_live_agent_tab_or_welcome() {
        assert_eq!(
            select_after_close_agent_tab(true, false, &[0, 2, 4], 3),
            Some(2)
        );
        assert_eq!(
            select_after_close_agent_tab(true, false, &[2, 4], 1),
            Some(2)
        );
        assert_eq!(select_after_close_agent_tab(true, false, &[], 1), None);
    }
}
