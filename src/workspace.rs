//! Per-module workspaces: every left-strip module (terminal, SFTP, database, Redis, Docker)
//! owns its own set of tabs. The tab row and the main area show only the current module's
//! tabs; a module without tabs shows its own empty state. The last active tab of each module
//! is remembered, and opening a tab from anywhere brings its module to the front.
use gpui::{div, prelude::*, px, AnyElement, App, Context, EntityId, SharedString, Window};
use ssh_term_proto::i18n::{t, tf};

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
    /// Is the active tab one of the current module's (false = module empty state is shown)?
    pub(crate) fn active_in_ws(&self, cx: &App) -> bool {
        let ws = self.tool.workspace();
        if ws == Tool::Agents && !self.agent_session_open {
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
        self.agent_session_open = false;
        self.dir_pick = None;
        if !self.tool.is_enabled_for_os(self.active_context.is_macos())
            || self.tool == Tool::Remote
        {
            self.tool = Tool::Hosts;
            let _ = config::update(|s| s.sidebar.tool = Tool::Hosts.id().into());
        }
        let ws = self.tool.workspace();
        let mine = self.ws_tabs(cx);
        let last = self.ws_last.get(ws.id()).copied();
        if let Some(i) = mine
            .iter()
            .copied()
            .find(|&i| Some(Self::tab_key(&self.tabs[i])) == last)
            .or(mine.last().copied())
        {
            self.active = i;
            self.ws_seen = Some(Self::tab_key(&self.tabs[i]));
            self.focus_active(window, cx);
        } else {
            self.ws_seen = self.tabs.get(self.active).map(Self::tab_key);
        }
        if let Some(pv) = &self.port_view {
            let ctx_peer = self.active_context.peer_id().map(String::from);
            let ctx_tg = self.active_context.remote().map(|rc| rc.ssh_target());
            pv.update(cx, |v, cx| v.set_context_target(ctx_peer, ctx_tg, cx));
        }
        *self.dir_feed.borrow_mut() = self.dir_feed_now(cx);
        self.refresh_host_dock_for_context(window, cx);
        cx.notify();
    }

    /// Called every frame: when code made another tab active (opened a DB tab from the tree, a
    /// container shell, a restored layout …) its module comes to the front.
    pub(crate) fn sync_workspace(&mut self, cx: &mut Context<Self>) {
        if !self.tool.is_enabled_for_os(self.active_context.is_macos()) {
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
                if m != ws && !(ws == Tool::Agents && !self.agent_session_open) {
                    let mine = self.ws_tabs(cx);
                    let last = self.ws_last.get(ws.id()).copied();
                    let pick = mine
                        .iter()
                        .copied()
                        .find(|&i| Some(Self::tab_key(&self.tabs[i])) == last)
                        .or(mine.last().copied());
                    if let Some(i) = pick {
                        self.active = i;
                        key = Self::tab_key(&self.tabs[i]);
                        m = Self::tab_module(&self.tabs[i], cx);
                        self.ws_seen = Some(key);
                    }
                }
            }
            Some(k) if k != key => {
                self.ws_seen = Some(key);
                if m != self.tool.workspace()
                    && m.is_enabled_for_os(self.active_context.is_macos())
                {
                    self.tool = m;
                    let _ = config::update(|s| s.sidebar.tool = m.id().into());
                }
            }
            _ => {}
        }
        if self.active_in_ws(cx) {
            self.ws_last.insert(m.id(), key);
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
        if self.tool.is_enabled_for_os(self.active_context.is_macos()) {
            return;
        }
        self.tool = Tool::Hosts;
        let _ = config::update(|s| s.sidebar.tool = "hosts".into());
        if self.settings_active() {
            let mine = self.ws_tabs(cx);
            let last = self.ws_last.get("hosts").copied();
            if let Some(i) = mine
                .iter()
                .copied()
                .find(|&i| Some(Self::tab_key(&self.tabs[i])) == last)
                .or(mine.last().copied())
            {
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
            return;
        }
        if ws == Tool::Agents && !self.agent_session_open {
            // Keep Agent on its landing view until the user explicitly clicks a session.
            self.ws_seen = self.tabs.get(self.active).map(Self::tab_key);
            window.blur(cx);
            cx.notify();
            return;
        }
        let mine = self.ws_tabs(cx);
        let last = self.ws_last.get(ws.id()).copied();
        let pick = mine
            .iter()
            .copied()
            .find(|&i| Some(Self::tab_key(&self.tabs[i])) == last)
            .or(mine.last().copied());
        if let Some(i) = pick {
            self.active = i;
            self.ws_seen = Some(Self::tab_key(&self.tabs[i]));
            self.leave_settings();
            self.focus_active(window, cx);
        } else {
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
                self.agent_session_open = false;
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
            self.agent_session_open = true;
        }
        self.active = mine[next];
    }

    /// Main area when the current module has no open tabs.
    pub(crate) fn ws_empty(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let tool = self.tool.workspace();
        if tool == Tool::Agents {
            if let Some(rc) = self.active_context.remote().cloned() {
                return self.remote_agents_empty(rc, cx);
            }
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
        let (title, hint) = if let Some(rc) = self.active_context.remote() {
            match tool {
                Tool::Hosts => (t("remote.empty_hosts_title"), rc.alias.as_str()),
                Tool::Sftp => (t("remote.empty_sftp_title"), rc.alias.as_str()),
                Tool::Ports => (t("tool.ports"), rc.alias.as_str()),
                Tool::Docker => (t("ws.docker_title"), rc.alias.as_str()),
                Tool::Database => (t("ws.db_title"), t("ws.db_hint")),
                Tool::Redis => (t("ws.redis_title"), t("ws.redis_hint")),
                Tool::Tools => (t("ws.tools_title"), t("ws.tools_hint")),
                Tool::Brew => (t("ws.brew_title"), t("ws.brew_hint")),
                _ => (t("ui.no_open_terminals"), ""),
            }
        } else {
            match tool {
                Tool::Sftp => (t("ws.sftp_title"), t("ws.sftp_hint")),
                Tool::Database => (t("ws.db_title"), t("ws.db_hint")),
                Tool::Redis => (t("ws.redis_title"), t("ws.redis_hint")),
                Tool::Docker => (t("ws.docker_title"), t("ws.docker_hint")),
                Tool::Tools => (t("ws.tools_title"), t("ws.tools_hint")),
                Tool::Brew => (t("ws.brew_title"), t("ws.brew_hint")),
                Tool::Ports => (t("tool.ports"), t("tool.ports_desc")),
                _ => (t("ui.no_open_terminals"), ""),
            }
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
                if let Some(rc) = self.active_context.remote().cloned() {
                    let mut dirs: Vec<(String, String)> = Vec::new();
                    if let Some(home) = rc
                        .capabilities
                        .as_ref()
                        .and_then(|c| c.home_dir.as_ref())
                        .filter(|s| !s.trim().is_empty())
                    {
                        dirs.push((t("remote.home_dir").to_string(), home.clone()));
                    }
                    if let Some(caps) = &rc.capabilities {
                        for d in &caps.allowed_dirs {
                            if !d.trim().is_empty() && !dirs.iter().any(|(_, p)| p == d) {
                                dirs.push((d.clone(), d.clone()));
                            }
                        }
                    }
                    for p in &rc.workspace.places {
                        if p.host.is_empty() && !p.path.trim().is_empty() {
                            dirs.push((p.name.clone(), p.path.clone()));
                        }
                    }
                    for (i, (label, path)) in dirs.into_iter().take(10).enumerate() {
                        let rc_c = rc.clone();
                        let path_c = path.clone();
                        list = list.child(
                            ui::list_row(("ws-rsftp", i), 0, false)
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
                                        .child(icon(IconName::FolderOpen, ui::IC_SM, c(th.accent))),
                                )
                                .child(ui::row_title(label).flex_1())
                                .child(ui::row_meta(path).flex_shrink_0())
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.open_sftp_tab(
                                        Some(rc_c.ssh_target()),
                                        Some(path_c.clone()),
                                        None,
                                        w,
                                        cx,
                                    );
                                })),
                        );
                    }
                    let rc_btn = rc.clone();
                    buttons = buttons.child(
                        ui::button(
                            "ws-sftp-remote-open",
                            tf("remote.sftp_open_device", &[("alias", &rc.alias)]),
                            1,
                        )
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.open_sftp_tab(Some(rc_btn.ssh_target()), None, None, w, cx);
                        })),
                    );
                } else {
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
            }
            Tool::Database => {
                if let Some(rc) = self.active_context.remote().cloned() {
                    for (i, d) in rc.workspace.db.iter().take(12).enumerate() {
                        let rc_c = rc.clone();
                        let d_c = d.clone();
                        list = list.child(
                            ui::list_row(("ws-rdb", i), 0, false)
                                .mx_0()
                                .w_full()
                                .h(px(ui::H_LARGE + 6.))
                                .pl(px(ui::SP_2 + 2.))
                                .pr(px(ui::SP_2))
                                .rounded(px(ui::R_MD))
                                .gap(px(10.))
                                .child(icon(IconName::Database, ui::IC_SM, c(th.accent)))
                                .child(ui::row_title(d.name.clone()).flex_1())
                                .child(ui::row_meta(d.kind.clone()).flex_shrink_0())
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.open_remote_db_query(&rc_c, &d_c, w, cx);
                                })),
                        );
                    }
                    if rc.workspace.db.is_empty() {
                        buttons = buttons.child(ui::small(t("remote.db_empty")));
                    }
                } else {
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
            }
            Tool::Redis => {
                if let Some(rc) = self.active_context.remote().cloned() {
                    for (i, r) in rc.workspace.redis.iter().take(12).enumerate() {
                        let rc_c = rc.clone();
                        let r_c = r.clone();
                        list = list.child(
                            ui::list_row(("ws-rkv", i), 0, false)
                                .mx_0()
                                .w_full()
                                .h(px(ui::H_LARGE + 6.))
                                .pl(px(ui::SP_2 + 2.))
                                .pr(px(ui::SP_2))
                                .rounded(px(ui::R_MD))
                                .gap(px(10.))
                                .child(icon(IconName::Layers, ui::IC_SM, c(th.accent)))
                                .child(ui::row_title(r.name.clone()).flex_1())
                                .child(
                                    ui::row_meta(format!("{}:{}", r.host, r.port)).flex_shrink_0(),
                                )
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.open_remote_redis_tab(&rc_c, &r_c, w, cx);
                                })),
                        );
                    }
                    if rc.workspace.redis.is_empty() {
                        buttons = buttons.child(ui::small(t("remote.redis_empty")));
                    }
                } else {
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
            }
            Tool::Docker => {
                if let Some(rc) = self.active_context.remote().cloned() {
                    let has_dock = rc.capabilities.as_ref().is_some_and(|c| c.has_docker);
                    if has_dock {
                        let rc_c = rc.clone();
                        let dname = tf("remote.docker_local_name", &[("alias", &rc.alias)]);
                        let dname_c = dname.clone();
                        buttons = buttons.child(
                            ui::button("ws-rdock-open", dname, 1).on_click(cx.listener(
                                move |this, _, w, cx| {
                                    this.open_remote_docker_tab(
                                        &rc_c,
                                        dname_c.clone(),
                                        "/var/run/docker.sock".into(),
                                        w,
                                        cx,
                                    );
                                },
                            )),
                        );
                    }
                    for (i, d) in rc
                        .workspace
                        .docker
                        .iter()
                        .filter(|d| d.ssh_host.is_empty())
                        .take(10)
                        .enumerate()
                    {
                        let rc_c = rc.clone();
                        let dname = d.name.clone();
                        let sock = d.socket.clone();
                        list = list.child(
                            ui::list_row(("ws-rdock", i), 0, false)
                                .mx_0()
                                .w_full()
                                .h(px(ui::H_LARGE + 6.))
                                .pl(px(ui::SP_2 + 2.))
                                .pr(px(ui::SP_2))
                                .rounded(px(ui::R_MD))
                                .gap(px(10.))
                                .child(icon(IconName::Container, ui::IC_SM, c(th.accent)))
                                .child(ui::row_title(d.name.clone()).flex_1())
                                .child(ui::row_meta(d.socket.clone()).flex_shrink_0())
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.open_remote_docker_tab(
                                        &rc_c,
                                        dname.clone(),
                                        sock.clone(),
                                        w,
                                        cx,
                                    );
                                })),
                        );
                    }
                    if !has_dock && rc.workspace.docker.iter().all(|d| !d.ssh_host.is_empty()) {
                        buttons = buttons.child(ui::small(t("remote.docker_unavailable")));
                    }
                } else {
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

    fn remote_agents_empty(
        &mut self,
        rc: crate::remote_ctx::RemoteSessionCtx,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let clis = rc
            .capabilities
            .as_ref()
            .map(|c| c.installed_agents.clone())
            .unwrap_or_default();
        let peer_hex = rc.peer_id.clone();
        let sessions = rc.running_agents.clone();
        let history = rc.history_sessions.clone();
        let approvals = rc.pending_approvals.clone();

        div()
            .id("remote-agents-scroll")
            .flex_1()
            .size_full()
            .overflow_y_scroll()
            .child(
                div()
                    .w_full()
                    .max_w(px(760.))
                    .mx_auto()
                    .px(px(ui::SP_6))
                    .py(px(ui::SP_5))
                    .flex()
                    .flex_col()
                    .gap(px(ui::SP_4))
                    .when(!approvals.is_empty(), |d| {
                        d.child(
                            div()
                                .rounded(px(ui::R_LG))
                                .bg(c(th.warning).opacity(0.08))
                                .border_1()
                                .border_color(c(th.warning).opacity(0.35))
                                .p(px(ui::SP_3))
                                .flex()
                                .flex_col()
                                .gap(px(ui::SP_2))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(ui::SP_2))
                                        .child(icon(IconName::ShieldAlert, ui::IC_SM, c(th.warning)))
                                        .child(
                                            div()
                                                .text_size(px(ui::fs_body()))
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .child(t("remote.pending_approvals_title")),
                                        ),
                                )
                                .children(approvals.into_iter().enumerate().map(|(i, ap)| {
                                    let p_once = rc.peer_id.clone();
                                    let p_sess = rc.peer_id.clone();
                                    let p_deny = rc.peer_id.clone();
                                    let aid = ap.approval_id;
                                    div()
                                        .id(("remote-ap-row", i))
                                        .rounded(px(ui::R_MD))
                                        .bg(c(th.base))
                                        .border_1()
                                        .border_color(crate::theme::divider())
                                        .p(px(ui::SP_2))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(ui::SP_3))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .flex()
                                                .flex_col()
                                                .gap(px(2.))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(ui::SP_2))
                                                        .child(ui::tag(ap.principal, c(th.accent)))
                                                        .child(ui::tag(ap.risk, c(th.warning)))
                                                        .child(ui::small(ap.reason)),
                                                )
                                                .child(
                                                    div()
                                                        .font_family(ui::mono_family())
                                                        .text_size(px(ui::fs_mono()))
                                                        .text_color(c(th.text))
                                                        .child(ap.command),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(ui::SP_1))
                                                .child(
                                                    ui::button_sm(
                                                        ("ap-deny", i),
                                                        t("remote.ap_deny"),
                                                        2,
                                                    )
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(rt) = &this.remote_rt {
                                                            rt.resolve_remote_approval(
                                                                p_deny.clone(),
                                                                aid,
                                                                shellax_p2p_proto::rpc::ApprovalDecisionWire::Deny {
                                                                    reason: "denied by remote operator".into(),
                                                                },
                                                            );
                                                        }
                                                        cx.notify();
                                                    })),
                                                )
                                                .child(
                                                    ui::button_sm(
                                                        ("ap-once", i),
                                                        t("remote.ap_once"),
                                                        0,
                                                    )
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(rt) = &this.remote_rt {
                                                            rt.resolve_remote_approval(
                                                                p_once.clone(),
                                                                aid,
                                                                shellax_p2p_proto::rpc::ApprovalDecisionWire::Once,
                                                            );
                                                        }
                                                        cx.notify();
                                                    })),
                                                )
                                                .child(
                                                    ui::button_sm(
                                                        ("ap-sess", i),
                                                        t("remote.ap_session"),
                                                        1,
                                                    )
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Some(rt) = &this.remote_rt {
                                                            rt.resolve_remote_approval(
                                                                p_sess.clone(),
                                                                aid,
                                                                shellax_p2p_proto::rpc::ApprovalDecisionWire::Session,
                                                            );
                                                        }
                                                        cx.notify();
                                                    })),
                                                ),
                                        )
                                })),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(ui::fs_title()))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(c(th.text))
                                            .child(tf(
                                                "remote.agents_ws_title",
                                                &[("alias", &rc.alias)],
                                            )),
                                    )
                                    .child(ui::small(tf(
                                        "remote.agents_ws_sub",
                                        &[("os", &rc.os), ("id", &rc.short_id)],
                                    ))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(ui::SP_2))
                                    .child(
                                        ui::button_sm("remote-ag-refresh", t("remote.refresh_ping"), 0)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(rt) = &this.remote_rt {
                                                    rt.refresh_remote_context(peer_hex.clone());
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        ui::button_sm(
                                            "remote-ag-shell",
                                            t("remote.open_remote_terminal"),
                                            1,
                                        )
                                        .on_click(cx.listener(|this, _, w, cx| {
                                            this.new_tab(crate::termview::Spec::Local, w, cx);
                                        })),
                                    ),
                            ),
                    )
                    .when(!clis.is_empty(), |d| {
                        d.child(
                            div()
                                .rounded(px(ui::R_LG))
                                .bg(crate::theme::sub_bg())
                                .border_1()
                                .border_color(crate::theme::divider())
                                .p(px(ui::SP_3))
                                .flex()
                                .flex_col()
                                .gap(px(ui::SP_2))
                                .child(ui::small(t("remote.quick_launch_agent")))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap(px(ui::SP_2))
                                        .children(clis.into_iter().enumerate().map(|(i, cli)| {
                                            let p_hex = rc.peer_id.clone();
                                            let cli_c = cli.clone();
                                            ui::button_sm(
                                                ("remote-launch-cli", i),
                                                format!("+ {cli}"),
                                                4,
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(rt) = &this.remote_rt {
                                                    rt.launch_remote_agent(
                                                        p_hex.clone(),
                                                        Some(cli_c.clone()),
                                                        None,
                                                    );
                                                }
                                                cx.notify();
                                            }))
                                        })),
                                ),
                        )
                    })
                    .child(if sessions.is_empty() && history.is_empty() {
                        ui::empty_state(
                            IconName::Bot,
                            t("remote.no_running_agents").to_string(),
                            Some(t("remote.no_running_agents_hint").into()),
                            vec![],
                            true,
                        )
                        .into_any_element()
                    } else if sessions.is_empty() {
                        div().into_any_element()
                    } else {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(ui::SP_2))
                            .children(sessions.into_iter().enumerate().map(|(i, sess)| {
                                let rc_c = rc.clone();
                                let sid = sess.session_id.clone();
                                div()
                                    .id(("remote-sess-row", i))
                                    .rounded(px(ui::R_SUB))
                                    .bg(crate::theme::sub_bg())
                                    .border_1()
                                    .border_color(crate::theme::divider())
                                    .px(px(ui::SP_3))
                                    .py(px(ui::SP_2))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(ui::SP_3))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(ui::SP_2))
                                                    .child(ui::row_title(sess.title.clone()))
                                                    .when_some(sess.agent_kind.clone(), |d, k| {
                                                        d.child(ui::tag(k, c(th.accent)))
                                                    })
                                                    .child(ui::tag(
                                                        if sess.alive {
                                                            t("remote.sess_alive")
                                                        } else {
                                                            t("remote.sess_exited")
                                                        },
                                                        if sess.alive {
                                                            c(th.success)
                                                        } else {
                                                            c(th.overlay1)
                                                        },
                                                    )),
                                            )
                                            .child(ui::small(sess.cwd.clone())),
                                    )
                                    .child(
                                        ui::button_sm(
                                            ("remote-attach", i),
                                            t("remote.take_over"),
                                            1,
                                        )
                                        .on_click(cx.listener(move |this, _, w, cx| {
                                            let tg = rc_c.ssh_target_for_session(Some(sid.clone()));
                                            this.select_tool(Tool::Hosts, w, cx);
                                            this.new_tab(crate::termview::Spec::Ssh(tg), w, cx);
                                        })),
                                    )
                            }))
                            .into_any_element()
                    })
                    .when(!history.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(ui::SP_2))
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(c(th.subtext))
                                        .child(t("remote.history_title")),
                                )
                                .children(history.into_iter().take(20).enumerate().map(
                                    |(i, h)| {
                                        let p_hex = rc.peer_id.clone();
                                        let ag = h.agent_id.clone();
                                        let sid = h.session_id.clone();
                                        let cwd = (!h.cwd.is_empty()).then(|| h.cwd.clone());
                                        div()
                                            .id(("remote-hist-row", i))
                                            .rounded(px(ui::R_SUB))
                                            .bg(crate::theme::sub_bg())
                                            .border_1()
                                            .border_color(crate::theme::divider())
                                            .px(px(ui::SP_3))
                                            .py(px(ui::SP_2))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(ui::SP_3))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .flex_1()
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(2.))
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(ui::SP_2))
                                                            .child(ui::tag(ag.clone(), c(th.accent)))
                                                            .when_some(h.model.clone(), |d, m| {
                                                                d.child(ui::tag(m, c(th.overlay1)))
                                                            })
                                                            .child(ui::row_title(h.title.clone())),
                                                    )
                                                    .when(!h.cwd.is_empty(), |d| {
                                                        d.child(ui::small(h.cwd.clone()))
                                                    }),
                                            )
                                            .child(
                                                ui::button_sm(
                                                    ("remote-resume-hist", i),
                                                    t("remote.resume_session"),
                                                    0,
                                                )
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some(rt) = &this.remote_rt {
                                                        rt.resume_remote_session(
                                                            p_hex.clone(),
                                                            ag.clone(),
                                                            sid.clone(),
                                                            cwd.clone(),
                                                        );
                                                    }
                                                    cx.notify();
                                                })),
                                            )
                                    },
                                )),
                        )
                    }),
            )
            .into_any_element()
    }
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
    use super::select_after_close_agent_tab;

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
