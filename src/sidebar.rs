//! Sidebar host manager (PRD 5.23): pinned local terminal, user-managed tree of groups and
//! connections (drag to reorder / move, collapse persisted), Finder color tags with a tag
//! filter section, "+" menu, right-click menus, ~/.ssh/config import, rename / delete dialogs.
use gpui::AnimationExt as _;
use gpui::{div, prelude::*, px, AnyElement, Context, Entity, FontWeight, SharedString, Window};
use gpui_component::input::InputState;
use ssh_term_proto::hosts::HostEntry;
use ssh_term_proto::hosttree::{self, Row};
use ssh_term_proto::i18n::{t, tf};
use ssh_term_proto::iconset;
use std::sync::atomic::Ordering;

use crate::actions::Action;
use crate::card_layout;
use crate::termview::Spec;
use crate::theme::{c, cur};
use crate::ui::{self, icon, IconName};
use crate::{chrome, config, HostDrag, Root};

pub(crate) fn action_tip(label: &str, binding: &str) -> String {
    if binding.is_empty() {
        return label.to_string();
    }
    let keys = binding
        .split('-')
        .map(|p| {
            if p.len() == 1 {
                p.to_uppercase()
            } else {
                let mut c = p.chars();
                c.next()
                    .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                    .unwrap_or_default()
            }
        })
        .collect::<Vec<_>>()
        .join("+");
    format!("{label}  ({keys})")
}

/// Hover text for a sidebar row whose title or detail is single-line ellipsized.
/// Same shape as the SSH host row: the title, then the full detail when it adds information.
fn row_tip(title: &str, detail: &str) -> String {
    if detail.is_empty() || detail == title {
        title.to_string()
    } else {
        format!("{title}\n{detail}")
    }
}

/// Command that enters `path`. Supports local Windows PowerShell, remote Windows (`cmd` /
/// `powershell` or Windows drive paths `C:\...`, `/C:/...`), and POSIX shells.
/// Returns `None` if `path` is empty or contains unsafe control characters (`\r`, `\n`, `\0`, etc.).
fn cd_command(path: &str, shell: Option<&str>) -> Option<String> {
    if path.trim().is_empty() || path.chars().any(|c| c.is_control()) {
        return None;
    }
    ssh_term_proto::session_store::remote_cd_command_for_shell(path, shell)
}
use ssh_term_proto::layout::Dir;

/// What a sidebar context menu is about.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SbTarget {
    Host(String),
    Group(String),
    Local,
    Place(usize),
    Empty,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SbSub {
    Main,
    Move,
}
#[derive(Clone)]
pub(crate) struct SbMenu {
    pub target: SbTarget,
    pub pos: gpui::Point<gpui::Pixels>,
    pub sub: SbSub,
}

#[derive(Clone)]
pub(crate) enum PromptKind {
    NewGroup(String),
    RenameHost(String),
    RenameGroup(String),
    SavePlace {
        path: String,
        host: String,
        group: String,
    },
    PlacePath {
        host: String,
        group: String,
    },
    RenamePlace(usize),
}
/// 「更换图标」作用的实体：主机名 / 分组路径 / 位置序号。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum IconTarget {
    Host(String),
    Group(String),
    Place(usize),
}
/// 图标选择器里被点的那一栏。
#[derive(Clone, Copy, Debug, PartialEq)]
enum IconField {
    Color,
    Glyph,
}

#[derive(Clone)]
pub(crate) enum SbModal {
    /// 右键「更换图标」：色板 + 图标网格 + 恢复默认；每次点选立即写入配置，预览与侧栏同步更新。
    ChangeIcon(IconTarget),
    /// `icon`：带「图标」栏的对话框（新建 / 重命名分组、重命名主机 / 位置、保存位置）暂存的 (icon, icon_color)，保存时一并写入；其余为 `None`。
    Prompt {
        kind: PromptKind,
        input: Entity<InputState>,
        icon: Option<(Option<String>, Option<String>)>,
    },
    DeleteHost(String),
    DeleteGroup(String),
    Import {
        cands: Vec<HostEntry>,
        checked: Vec<bool>,
        group: Entity<InputState>,
    },
    /// Double-click on a sidebar entry: open another tab? (+ "don't ask again")
    #[allow(dead_code)]
    NewTab {
        spec: Spec,
        label: String,
        dont_ask: bool,
    },
}

/// Dragging a group row.
/// Drag payload of the sidebar's right-edge resize handle.
#[derive(Clone)]
pub(crate) struct SbResize;
impl Render for SbResize {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Drag payload of the AI dock's left-edge resize handle.
#[derive(Clone)]
pub(crate) struct AiResize;
impl Render for AiResize {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[derive(Clone)]
pub(crate) struct GroupDrag {
    pub path: String,
}
impl Render for GroupDrag {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let th = cur();
        div()
            .px_3()
            .py_1()
            .rounded(px(ui::R_MD))
            .bg(c(th.base))
            .border_1()
            .border_color(c(th.accent))
            .flex()
            .items_center()
            .gap_1()
            .child(icon(IconName::Folder, ui::IC_XS, c(th.accent)))
            .text_size(px(ui::fs_body()))
            .text_color(c(th.text))
            .child(hosttree::leaf_of(&self.path).to_string())
    }
}

/// 目标在配置里的 (icon, icon_color) 两个槽位；分组没有条目时先补一条。
fn icon_slot<'a>(
    s: &'a mut config::Settings,
    t: &IconTarget,
) -> Option<(&'a mut Option<String>, &'a mut Option<String>)> {
    match t {
        IconTarget::Host(n) => s
            .hosts
            .iter_mut()
            .find(|h| &h.name == n)
            .map(|h| (&mut h.icon, &mut h.icon_color)),
        IconTarget::Group(p) => {
            if !s.groups.iter().any(|g| &g.path == p) {
                s.groups.push(hosttree::GroupEntry {
                    path: p.clone(),
                    ..Default::default()
                });
            }
            s.groups
                .iter_mut()
                .find(|g| &g.path == p)
                .map(|g| (&mut g.icon, &mut g.icon_color))
        }
        IconTarget::Place(i) => s
            .places
            .get_mut(*i)
            .map(|p| (&mut p.icon, &mut p.icon_color)),
    }
}
/// 颜色 id → 存储值（主机默认无色；文件夹默认蓝；未知 id 丢弃）。
fn store_color(t: &IconTarget, id: &str) -> Option<String> {
    iconset::store(
        id,
        if matches!(t, IconTarget::Host(_)) {
            ""
        } else {
            iconset::COLORS[0]
        },
        iconset::is_color,
    )
}
/// 图标 / 字形 id → 存储值（默认与未知 id 存成 `None`）。
fn store_glyph(t: &IconTarget, id: &str) -> Option<String> {
    if matches!(t, IconTarget::Host(_)) {
        iconset::store(id, iconset::HOST_ICONS[0], iconset::is_host_icon)
    } else {
        iconset::store(id, iconset::FOLDER_GLYPHS[0], iconset::is_folder_glyph)
    }
}
/// 编辑对话框保存时一并写入暂存的 (icon, icon_color)；`None` 表示该对话框没有图标栏，不改动。
fn apply_icon(
    s: &mut config::Settings,
    t: &IconTarget,
    v: &Option<(Option<String>, Option<String>)>,
) {
    let Some((icon, color)) = v else { return };
    if let Some((i, c)) = icon_slot(s, t) {
        *i = icon.clone();
        *c = color.clone();
    }
}

impl Root {
    fn show_sb_menu(&mut self, menu: SbMenu) {
        self.sb_menu_at = std::time::Instant::now();
        self.sb_menu = Some(menu);
    }
    fn sb_save(
        &mut self,
        what: &str,
        detail: String,
        f: impl FnOnce(&mut config::Settings),
        cx: &mut Context<Self>,
    ) {
        let r = config::update(|s| {
            f(s);
            hosttree::ensure_groups(&s.hosts, &mut s.groups);
        });
        if let Some(e) = r {
            self.toast(e, cx);
        }
        self.log(what, detail);
        cx.notify();
    }
    /// Resolved SSH target of a config host.
    pub(crate) fn target_for(&self, name: &str) -> Option<ssh_term_proto::ssh::SshTarget> {
        self.host_targets()
            .into_iter()
            .find(|(h, _)| h.name == name)
            .map(|(_, t)| t)
    }
    /// 目标当前保存的 (字形 / 图标 id, 颜色 id)。
    fn icon_of(target: &IconTarget) -> (Option<String>, Option<String>) {
        let s = config::get();
        match target {
            IconTarget::Host(n) => s
                .hosts
                .iter()
                .find(|h| &h.name == n)
                .map(|h| (h.icon.clone(), h.icon_color.clone())),
            IconTarget::Group(p) => s
                .groups
                .iter()
                .find(|g| &g.path == p)
                .map(|g| (g.icon.clone(), g.icon_color.clone())),
            IconTarget::Place(i) => s
                .places
                .get(*i)
                .map(|p| (p.icon.clone(), p.icon_color.clone())),
        }
        .unwrap_or_default()
    }
    /// 改写目标的图标字段：`field` 为 `None` 表示两项一起恢复默认；默认值与未知 id 存成 `None`。
    fn set_icon(
        &mut self,
        target: &IconTarget,
        field: Option<(IconField, String)>,
        cx: &mut Context<Self>,
    ) {
        let t = target.clone();
        let detail = format!("target={target:?} field={field:?}");
        self.sb_save(
            "sidebar.icon",
            detail,
            move |s| {
                let (mut icon, mut color) = (None, None);
                let (i, c) = icon_slot(s, &t).unwrap_or((&mut icon, &mut color));
                match field {
                    None => {
                        *i = None;
                        *c = None;
                    }
                    Some((IconField::Color, id)) => *c = store_color(&t, &id),
                    Some((IconField::Glyph, id)) => *i = store_glyph(&t, &id),
                }
            },
            cx,
        );
    }
    fn toggle_collapsed(&mut self, path: &str, cx: &mut Context<Self>) {
        let p = path.to_string();
        let r = config::update(|s| {
            if let Some(i) = s.sidebar.collapsed.iter().position(|c| *c == p) {
                s.sidebar.collapsed.remove(i);
            } else {
                s.sidebar.collapsed.push(p);
            }
        });
        if let Some(e) = r {
            self.toast(e, cx);
        }
        cx.notify();
    }
    /// New terminal for `spec` split off the focused pane (opens a tab if there is none).
    pub(crate) fn split_with(
        &mut self,
        spec: Spec,
        dir: Dir,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.block_proxy(&spec, true, window, cx) {
            return;
        }
        let Some(target) = self.focused_pane(window, cx) else {
            return self.new_tab(spec, window, cx);
        };
        let pane = self.open_pane(spec, window, cx);
        let fh = pane.read(cx).focus.clone();
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.layout.split(&target, pane.clone(), dir);
            tab.zoomed = None;
            tab.focused = pane;
        }
        window.focus(&fh, cx);
        cx.notify();
    }
    fn place_host(&self, spec: &Spec) -> String {
        match spec {
            Spec::Local => String::new(),
            Spec::Ssh(t) => {
                let all = self.host_targets();
                all.iter()
                    .find(|(_, x)| x.host == t.host && x.user == t.user && x.port == t.port)
                    .or_else(|| {
                        all.iter()
                            .find(|(_, x)| x.host == t.host && x.port == t.port)
                    })
                    .map(|(h, _)| h.name.clone())
                    .unwrap_or_else(|| t.label())
            }
        }
    }
    fn menu_group(&self, target: &SbTarget) -> String {
        let s = config::get();
        match target {
            SbTarget::Group(p) => p.clone(),
            SbTarget::Host(n) => s
                .hosts
                .iter()
                .find(|h| &h.name == n)
                .and_then(|h| h.group.clone())
                .unwrap_or_default(),
            SbTarget::Place(i) => s
                .places
                .get(*i)
                .map(|p| p.group.clone())
                .unwrap_or_default(),
            _ => String::new(),
        }
    }
    fn add_place(&mut self, group: String, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt(
            PromptKind::PlacePath {
                host: String::new(),
                group,
            },
            String::new(),
            window,
            cx,
        );
    }
    fn save_current_place(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self
            .tabs
            .get(self.active)
            .and_then(|t| {
                t.layout
                    .leaves()
                    .into_iter()
                    .find(|p| p.read(cx).focus.is_focused(window))
            })
            .or_else(|| self.focused_pane(window, cx))
        else {
            self.toast(t("place.need_terminal").into(), cx);
            return;
        };
        let view = pane.read(cx);
        if view.embedded() {
            self.toast(t("place.need_terminal").into(), cx);
            return;
        }
        let host = self.place_host(&view.spec);
        let group = if host.is_empty() {
            String::new()
        } else {
            config::get()
                .hosts
                .iter()
                .find(|h| h.name == host)
                .and_then(|h| h.group.clone())
                .unwrap_or_default()
        };
        match view.shell_cwd().filter(|p| !p.is_empty()) {
            Some(path) => {
                let name = path.rsplit(['/', '\\']).next().unwrap_or(&path).to_string();
                self.prompt(
                    PromptKind::SavePlace { path, host, group },
                    name,
                    window,
                    cx,
                );
            }
            None => self.prompt(
                PromptKind::PlacePath { host, group },
                String::new(),
                window,
                cx,
            ),
        }
    }
    fn open_place(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = config::get().places.get(index).cloned() else {
            return;
        };
        let spec = if place.host.is_empty() {
            Spec::Local
        } else if let Some(t) = self.target_for(&place.host) {
            Spec::Ssh(t)
        } else if self
            .default_target
            .as_ref()
            .is_some_and(|t| t.label() == place.host)
        {
            Spec::Ssh(self.default_target.clone().unwrap())
        } else {
            self.toast(tf("place.missing_host", &[("name", &place.host)]), cx);
            return;
        };
        let shell_hint: Option<String> = match &spec {
            Spec::Local => cfg!(windows).then(|| "powershell".to_string()),
            Spec::Ssh(t) => {
                if let Some(sh) = t.shell.as_deref().filter(|s| !s.is_empty() && *s != "auto") {
                    Some(sh.to_string())
                } else if t.is_windows()
                    || self
                        .host_os
                        .lock()
                        .unwrap()
                        .get(&t.pool_key())
                        .is_some_and(|os| os == "windows")
                {
                    Some("cmd".to_string())
                } else {
                    None
                }
            }
        };
        let pane = self.open_pane(spec, window, cx);
        if let Some(cmd) = cd_command(&place.path, shell_hint.as_deref()) {
            pane.update(cx, |v, cx| v.queue_cd(cmd, cx));
        }
        let fh = pane.read(cx).focus.clone();
        self.tabs.push(crate::Tab {
            layout: ssh_term_proto::layout::Node::Leaf(pane.clone()),
            focused: pane,
            name: Some(place.name),
            task: None,
            zoomed: None,
            context_peer: self.active_context.peer_id().map(String::from),
        });
        self.active = self.tabs.len() - 1;
        self.leave_settings();
        self.overlay = crate::Overlay::None;
        window.focus(&fh, cx);
        cx.notify();
    }
    fn prompt(
        &mut self,
        kind: PromptKind,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
        input.update(cx, |s, cx| s.focus(window, cx));
        let icon = match &kind {
            PromptKind::NewGroup(_) | PromptKind::SavePlace { .. } => Some((None, None)),
            PromptKind::RenameHost(n) => Some(Self::icon_of(&IconTarget::Host(n.clone()))),
            PromptKind::RenameGroup(p) => Some(Self::icon_of(&IconTarget::Group(p.clone()))),
            PromptKind::RenamePlace(i) => Some(Self::icon_of(&IconTarget::Place(*i))),
            PromptKind::PlacePath { .. } => None,
        };
        self.sb_modal = Some(SbModal::Prompt { kind, input, icon });
        cx.notify();
    }
    fn prompt_ok(
        &mut self,
        kind: PromptKind,
        val: String,
        icon: Option<(Option<String>, Option<String>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let val = val.trim().to_string();
        if val.is_empty() {
            return;
        }
        match kind {
            PromptKind::NewGroup(parent) => {
                let mut made = String::new();
                self.sb_save(
                    "hosts.group_new",
                    format!("parent={parent:?} name={val:?}"),
                    |s| {
                        made = hosttree::add_group(&mut s.groups, &parent, &val);
                        apply_icon(s, &IconTarget::Group(made.clone()), &icon);
                    },
                    cx,
                );
                // make sure the new group is visible
                if !parent.is_empty() && config::get().sidebar.collapsed.contains(&parent) {
                    self.toggle_collapsed(&parent, cx);
                }
            }
            PromptKind::RenameHost(old) => {
                if config::get()
                    .hosts
                    .iter()
                    .any(|h| h.name == val && h.name != old)
                {
                    return self.toast(tf("host.exists", &[("name", &val)]), cx);
                }
                self.sb_save(
                    "hosts.rename",
                    format!("from={old:?} to={val:?}"),
                    |s| {
                        hosttree::rename_host(&mut s.hosts, &old, &val);
                        apply_icon(s, &IconTarget::Host(val.clone()), &icon);
                    },
                    cx,
                );
            }
            PromptKind::RenameGroup(old) => {
                let mut ok = true;
                self.sb_save(
                    "hosts.group_rename",
                    format!("from={old:?} to={val:?}"),
                    |s| {
                        let (h, g) = (&mut s.hosts, &mut s.groups);
                        match hosttree::rename_group(h, g, &old, &val) {
                            Some(new) => {
                                for c in s.sidebar.collapsed.iter_mut() {
                                    if hosttree::under(c, &old) {
                                        *c = format!("{new}{}", &c[old.len()..]);
                                    }
                                }
                                apply_icon(s, &IconTarget::Group(new), &icon);
                            }
                            None => ok = false,
                        }
                    },
                    cx,
                );
                if !ok {
                    self.toast(tf("sb.group_exists", &[("name", &val)]), cx);
                }
            }
            PromptKind::PlacePath { host, group } => {
                let name = val.rsplit(['/', '\\']).next().unwrap_or(&val).to_string();
                self.prompt(
                    PromptKind::SavePlace {
                        path: val,
                        host,
                        group,
                    },
                    name,
                    window,
                    cx,
                );
                return;
            }
            PromptKind::SavePlace { path, host, group } => {
                self.sb_save(
                    "places.save",
                    format!("name={val:?} path={path:?} host={host:?} group={group:?}"),
                    |s| {
                        s.places.push(config::Place {
                            name: val.clone(),
                            path,
                            host,
                            group,
                            ..Default::default()
                        });
                        let i = s.places.len() - 1;
                        apply_icon(s, &IconTarget::Place(i), &icon);
                    },
                    cx,
                );
            }
            PromptKind::RenamePlace(i) => {
                self.sb_save(
                    "places.rename",
                    format!("i={i} name={val:?}"),
                    |s| {
                        if let Some(p) = s.places.get_mut(i) {
                            p.name = val.clone();
                        }
                        apply_icon(s, &IconTarget::Place(i), &icon);
                    },
                    cx,
                );
            }
        }
        self.sb_modal = None;
    }
    fn connect_all(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let s = config::get();
        let names: Vec<String> = hosttree::hosts_under(&s.hosts, path)
            .into_iter()
            .map(|i| s.hosts[i].name.clone())
            .collect();
        self.log(
            "hosts.connect_all",
            format!("group={path:?} n={}", names.len()),
        );
        for n in names {
            if let Some(t) = self.target_for(&n) {
                self.new_tab(Spec::Ssh(t), window, cx);
            }
        }
    }
    pub(crate) fn open_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = config::get();
        let cands = hosttree::importable(&s.hosts, &s.ssh_config_hosts());
        let checked = vec![true; cands.len()];
        let group = cx.new(|cx| InputState::new(window, cx).placeholder(t("sb.import_group_ph")));
        self.sb_modal = Some(SbModal::Import {
            cands,
            checked,
            group,
        });
        cx.notify();
    }

    // ------------------------------------------------------------------ rows
    /// 填充实体图标（`glyph`）+ 右上角连接状态点（灰空闲 / 绿已连接 / 琥珀呼吸连接中 / 红失败），生产环境另在右下加盾牌。
    fn entity_icon(
        glyph: AnyElement,
        st: u8,
        anim_id: usize,
        shield: Option<gpui::Hsla>,
    ) -> gpui::Div {
        let th = cur();
        // 状态点描边用卡片底色，与岛融为一体
        let dot = div()
            .absolute()
            .top(px(-2.))
            .right(px(-2.))
            .size(px(7.))
            .rounded_full()
            .border_1()
            .border_color(crate::theme::solid_card_bg())
            .bg(match st {
                2 => c(th.success),
                1 => c(th.warning),
                3 => c(th.error),
                _ => c(th.overlay0),
            });
        let dot = if st == 1 && !crate::motion::reduced() {
            dot.with_animation(
                ("host-dot", anim_id),
                gpui::Animation::new(crate::motion::ms(crate::motion::BREATHE_MS))
                    .repeat()
                    .with_max_fps(30.)
                    .with_easing(|t| (t * std::f32::consts::PI).sin()),
                |d, t| d.opacity(0.35 + 0.65 * t),
            )
            .into_any_element()
        } else {
            dot.into_any_element()
        };
        div()
            .relative()
            .size(px(ui::IC_MD))
            .flex_shrink_0()
            .child(glyph)
            .child(dot)
            .children(shield.map(|col| {
                div().absolute().bottom(px(-3.)).right(px(-4.)).child(icon(
                    IconName::ShieldAlert,
                    ui::IC_BADGE,
                    col,
                ))
            }))
    }

    fn sb_host_row(
        &self,
        idx: usize,
        h: &HostEntry,
        depth: usize,
        ctx: &RowCtx,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = config::get();
        let target = ctx
            .targets
            .iter()
            .find(|(e, _)| e.name == h.name)
            .map(|(_, t)| t.clone());
        let label = target
            .as_ref()
            .map(|t| t.label())
            .unwrap_or_else(|| h.host.clone());
        let st = ctx
            .open
            .iter()
            .filter(|(l, _)| *l == label)
            .map(|(_, s)| *s)
            .max_by_key(|s| match s {
                2 => 3,
                1 => 2,
                3 => 1,
                _ => 0,
            })
            .unwrap_or(0);
        let sel = ctx.selected.as_deref() == Some(label.as_str());
        let prod = s.host_is_production(h);
        let os = target
            .as_ref()
            .and_then(|t| ctx.host_os.get(&t.pool_key()).cloned())
            .or_else(|| h.os.and_then(|o| o.badge_id()).map(str::to_string));
        let is_win = h.is_windows()
            || h.rdp_port.is_some()
            || h.winrm_port.is_some()
            || os.as_deref() == Some("windows");
        let default_conn = h.effective_default_connect();
        let detail = match default_conn {
            "rdp" => {
                let p = h
                    .rdp_port
                    .unwrap_or(ssh_term_proto::rdp_launch::DEFAULT_RDP_PORT);
                format!("RDP · {}:{p}", h.host)
            }
            "winrm" => {
                let tls = h.winrm_tls.unwrap_or(false);
                let p = h.winrm_port.unwrap_or(if tls { 5986 } else { 5985 });
                let scheme = if tls { "WinRM HTTPS" } else { "WinRM" };
                format!("{scheme} · {}:{p}", h.host)
            }
            _ => match os {
                Some(o) => format!("{label} · {}", ssh_term_proto::outline::badge(&o).1),
                None => label.clone(),
            },
        };
        let proto_badge: Option<(&'static str, u32)> = match default_conn {
            "rdp" => Some(("RDP", cur().accent)),
            "winrm" => Some(("WinRM", cur().info)),
            _ => None,
        };
        let gid = SharedString::from(format!("hr-g-{idx}"));
        let name = h.name.clone();
        // 比同级分组多一级缩进（对齐分组的展开箭头槽位）
        let mut row = ui::list_row(("host", idx), depth + 1, sel)
            .min_h(px(ui::row2_h()))
            .group(gid.clone())
            // 一个信号一件事：单色服务器图标，右上角连接状态点，生产环境右下盾牌；标签最多 3 个色点（+N）
            .child(Self::entity_icon(
                crate::file_icon::host_icon(ui::IC_MD, h.icon.as_deref(), h.icon_color.as_deref()),
                st,
                idx,
                prod.then(|| c(s.tags.rgb(&s.tags.production))),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                ui::row_title(h.name.clone())
                                    .when(sel, |d| d.font_weight(FontWeight::MEDIUM)),
                            )
                            .when_some(proto_badge, |d, (tag_txt, col)| {
                                d.child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(4.))
                                        .py(px(1.))
                                        .rounded(px(ui::R_SM))
                                        .bg(c(col).opacity(0.14))
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(c(col))
                                        .child(tag_txt),
                                )
                            })
                            .children(h.tags.iter().take(3).map(|t| {
                                div()
                                    .size(px(6.))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(c(s.tags.rgb(t)))
                            }))
                            .when(h.tags.len() > 3, |d| {
                                d.child(
                                    div()
                                        .text_size(px(ui::fs_caption()))
                                        .text_color(c(cur().subtext))
                                        .child(format!("+{}", h.tags.len() - 3)),
                                )
                            }),
                    )
                    .child(ui::row_meta(detail.clone())),
            );
        // full name + protocol/address on hover (names are often truncated)
        row = row.tooltip(ui::tip(row_tip(&h.name, &detail)));
        {
            let n = name.clone();
            let dc = default_conn;
            row = row.on_click(cx.listener(move |this, ev: &gpui::ClickEvent, w, cx| match dc {
                "rdp" => this.open_rdp_tab(&n, w, cx),
                "winrm" => this.open_host_tools_for(&n, w, cx),
                _ => match this.target_for(&n) {
                    Some(t) => {
                        this.sb_activate(Spec::Ssh(t), n.clone(), ev.click_count() >= 2, w, cx)
                    }
                    None => this.toast(tf("sb.cannot_resolve", &[("name", &n)]), cx),
                },
            }));
        }
        let n = name.clone();
        row = row.on_mouse_down(
            gpui::MouseButton::Right,
            cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.show_sb_menu(SbMenu {
                    target: SbTarget::Host(n.clone()),
                    pos: ev.position,
                    sub: SbSub::Main,
                });
                cx.notify();
            }),
        );
        // drag to reorder / move; dropping another host here places it before this one
        let d = HostDrag { name: name.clone() };
        row = row.on_drag(d, |d: &HostDrag, _, _, cx| cx.new(|_| d.clone()));
        let (before, grp) = (name.clone(), h.group.clone().unwrap_or_default());
        row = row
            .drag_over::<HostDrag>(|st, _, _, _| st.border_t_2().border_color(c(cur().accent)))
            .on_drop(cx.listener(move |this, d: &HostDrag, _w, cx| {
                if d.name == before {
                    return;
                }
                let (n, g, b) = (d.name.clone(), grp.clone(), before.clone());
                this.sb_save(
                    "hosts.move",
                    format!("host={n} group={g:?} before={b:?}"),
                    |s| {
                        hosttree::move_host(&mut s.hosts, &n, &g, Some(&b));
                    },
                    cx,
                );
            }));
        let edit = h.clone();
        let rdp_name = name.clone();
        row = row.child(
            ui::row_actions(gid)
                .when(sel, |d| d.visible())
                .when(is_win, |d| {
                    d.child(
                        ui::icon_button(
                            ("host-rdp", idx),
                            IconName::Monitor,
                            ui::IconBtn::Sm,
                            t("sb.open_rdp"),
                        )
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, w, cx| {
                            cx.stop_propagation();
                            this.open_rdp_tab(&rdp_name, w, cx);
                        })),
                    )
                })
                .child(
                    ui::icon_button(
                        ("host-edit", idx),
                        IconName::Pencil,
                        ui::IconBtn::Sm,
                        t("menu.edit"),
                    )
                    .on_click(cx.listener(move |this, _, w, cx| {
                        cx.stop_propagation();
                        this.open_host_dialog(Some(edit.clone()), None, w, cx);
                    })),
                ),
        );
        row.into_any_element()
    }

    fn place_row(
        &self,
        idx: usize,
        p: &config::Place,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sub = if p.host.is_empty() {
            p.path.clone()
        } else {
            format!("{} · {}", p.host, p.path)
        };
        // full name + path on hover (the path line is usually truncated)
        ui::list_row(("place", idx), depth + 1, false)
            .min_h(px(ui::row2_h()))
            .tooltip(ui::tip(row_tip(&p.name, &sub)))
            .on_click(cx.listener(move |this, _, w, cx| this.open_place(idx, w, cx)))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.show_sb_menu(SbMenu {
                        target: SbTarget::Place(idx),
                        pos: ev.position,
                        sub: SbSub::Main,
                    });
                    cx.notify();
                }),
            )
            .child(crate::file_icon::folder_icon_styled(
                ui::IC_MD,
                false,
                p.icon_color.as_deref(),
                p.icon.as_deref(),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(ui::row_title(p.name.clone()))
                    .child(ui::row_meta(sub)),
            )
            .into_any_element()
    }

    fn sb_group_row(
        &self,
        path: &str,
        name: &str,
        depth: usize,
        count: usize,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let s = config::get();
        let entry = s.groups.iter().find(|g| g.path == path);
        let tags = entry.map(|g| g.tags.clone()).unwrap_or_default();
        let (g_icon, g_color) = entry
            .map(|g| (g.icon.clone(), g.icon_color.clone()))
            .unwrap_or_default();
        let (p1, p2, p3, p4) = (
            path.to_string(),
            path.to_string(),
            path.to_string(),
            path.to_string(),
        );
        // leaf is shown; a long leaf or a nested path is the rest of the full group path
        ui::list_row(SharedString::from(format!("grp-{path}")), depth, false)
            .tooltip(ui::tip(row_tip(name, path)))
            .on_click(cx.listener(move |this, _, _w, cx| this.toggle_collapsed(&p1, cx)))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.show_sb_menu(SbMenu {
                        target: SbTarget::Group(p2.clone()),
                        pos: ev.position,
                        sub: SbSub::Main,
                    });
                    cx.notify();
                }),
            )
            .on_drag(
                GroupDrag {
                    path: path.to_string(),
                },
                |d: &GroupDrag, _, _, cx| cx.new(|_| d.clone()),
            )
            .drag_over::<HostDrag>(|st, _, _, _| st.bg(c(cur().accent).opacity(0.22)))
            .drag_over::<GroupDrag>(|st, _, _, _| st.bg(c(cur().accent).opacity(0.22)))
            .on_drop(cx.listener(move |this, d: &HostDrag, _w, cx| {
                let (n, g) = (d.name.clone(), p3.clone());
                this.sb_save(
                    "hosts.move",
                    format!("host={n} group={g:?}"),
                    |s| {
                        hosttree::move_host(&mut s.hosts, &n, &g, None);
                    },
                    cx,
                );
            }))
            .on_drop(cx.listener(move |this, d: &GroupDrag, _w, cx| {
                let (from, to) = (d.path.clone(), p4.clone());
                if hosttree::under(&to, &from) {
                    return;
                }
                this.sb_save(
                    "hosts.group_move",
                    format!("group={from:?} into={to:?}"),
                    |s| {
                        hosttree::move_group(&mut s.hosts, &mut s.groups, &from, &to, None);
                    },
                    cx,
                );
            }))
            .child(
                div()
                    .w(px(ui::INDENT))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .child(icon(
                        if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        },
                        ui::IC_XS,
                        c(th.overlay1),
                    )),
            )
            .child(crate::file_icon::folder_icon_styled(
                ui::IC_MD,
                !collapsed,
                g_color.as_deref(),
                g_icon.as_deref(),
            ))
            .child(ui::row_title(name.to_string()).font_weight(FontWeight::MEDIUM))
            .children(ui::tag_dot(tags.first()))
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(ui::fs_caption()))
                    .text_color(c(th.overlay1))
                    .child(count.to_string()),
            )
            .into_any_element()
    }

    // --------------------------------------------------------------- sidebar
    pub(crate) fn sidebar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(rc) = self.active_context.remote().cloned() {
            return self.render_remote_sidebar(rc, window, cx);
        }
        let th = cur();
        let s = config::get();
        let selected = self
            .tabs
            .get(self.active)
            .filter(|t| self.tab_in_active_context(t))
            .map(|t| match &t.focused.read(cx).spec {
                Spec::Local => "local".to_string(),
                Spec::Ssh(t) => t.label(),
            });
        let open: Vec<(String, u8)> = self
            .tabs
            .iter()
            .filter(|t| self.tab_in_active_context(t))
            .flat_map(|t| t.layout.leaves())
            .map(|p| {
                let v = p.read(cx);
                // 0 idle/closed, 1 connecting, 2 connected, 3 failed
                let st = match &v.session {
                    Some(s) if s.conn_error.lock().unwrap().is_some() => 3u8,
                    Some(s) if s.exited.load(Ordering::Acquire) => 0,
                    Some(s) if s.connected.load(Ordering::Acquire) => 2,
                    Some(_) => 1,
                    None if !v.embedded() && v.error.is_some() => 3,
                    None => 0,
                };
                (
                    match &v.spec {
                        Spec::Local => "local".to_string(),
                        Spec::Ssh(t) => t.label(),
                    },
                    st,
                )
            })
            .collect();
        let ctx = RowCtx {
            targets: self.host_targets(),
            open,
            selected,
            host_os: self.host_os.lock().unwrap().clone(),
        };
        let qtext = self.host_search.read(cx).value().to_string();
        let mut q = hosttree::parse_query(&qtext, &s.tags.all());
        for t in &self.tag_filter {
            if !q.tags.contains(t) {
                q.tags.push(t.clone());
            }
        }
        let searching = !q.words.is_empty() || !q.tags.is_empty();

        // ---- 标题行：模块名 + 右侧「+」（点击弹出添加菜单）；搜索框独占一行
        // 菜单展开期间不挂提示，避免遮住第一项
        let plus = ui::icon_button(
            "new-host",
            IconName::Plus,
            ui::IconBtn::Md,
            if self.sb_menu.is_none() {
                t("sb.add")
            } else {
                ""
            },
        )
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|this, ev: &gpui::ClickEvent, _w, cx| {
            let p = ev.position();
            this.show_sb_menu(SbMenu {
                target: SbTarget::Empty,
                pos: gpui::point(p.x, p.y + px(14.)),
                sub: SbSub::Main,
            });
            cx.notify();
        }));
        let mut header_actions: Vec<AnyElement> = Vec::new();
        if self.tool == crate::activity::Tool::Hosts {
            let batch_btn = ui::icon_button(
                "sb-batch-ops",
                IconName::ListChecks,
                ui::IconBtn::Md,
                t("batch.title"),
            )
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, w, cx| {
                this.open_batch_ops_tab(w, cx);
            }));
            header_actions.push(batch_btn.into_any_element());
        }
        header_actions.push(plus.into_any_element());
        let mut col = card_layout::island("sidebar-hosts").flex_1().min_h_0();
        col = col
            .child(ui::panel_header(
                self.tool.label(),
                None,
                None,
                header_actions,
            ))
            .child(
                ui::field_row()
                    .pb(px(ui::SP_2))
                    .child(ui::search_field(&self.host_search, false)),
            );

        // ---- list
        let mut list = div()
            .id("host-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .pb(px(ui::SP_2))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|this, ev: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.show_sb_menu(SbMenu {
                        target: SbTarget::Empty,
                        pos: ev.position,
                        sub: SbSub::Main,
                    });
                    cx.notify();
                }),
            );
        // SFTP module: remote hosts only (no local terminal, no local folders)
        let remote_only = self.tool == crate::activity::Tool::Sftp;
        // pinned: local terminal (+ $SSH_HOST target in dev setups)
        if !remote_only {
            list = list.child(ui::section_header("sec-local", t("sb.local"), None, None));
            let sh = crate::shell_display_name();
            let local_sel = ctx.selected.as_deref() == Some("local");
            let local_on = ctx.open.iter().any(|(l, on)| l == "local" && *on == 2);
            list = list.child(
                ui::list_row("host-local", 0, local_sel)
                    .min_h(px(ui::row2_h()))
                    .tooltip(ui::tip(row_tip(t("ui.local_terminal"), &sh)))
                    .on_click(cx.listener(|this, ev: &gpui::ClickEvent, w, cx| {
                        this.sb_activate(
                            Spec::Local,
                            t("ui.local_terminal").to_string(),
                            ev.click_count() >= 2,
                            w,
                            cx,
                        )
                    }))
                    .on_mouse_down(
                        gpui::MouseButton::Right,
                        cx.listener(|this, ev: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.show_sb_menu(SbMenu {
                                target: SbTarget::Local,
                                pos: ev.position,
                                sub: SbSub::Main,
                            });
                            cx.notify();
                        }),
                    )
                    .child(Self::entity_icon(
                        crate::file_icon::local_icon(ui::IC_MD),
                        if local_on { 2 } else { 0 },
                        usize::MAX,
                        None,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                ui::row_title(t("ui.local_terminal"))
                                    .when(local_sel, |d| d.font_weight(FontWeight::MEDIUM)),
                            )
                            .child(ui::row_meta(sh)),
                    ),
            );
        }
        if let Some(dt) = self.default_target.clone() {
            let l = dt.label();
            let on = ctx.open.iter().any(|(x, o)| *x == l && *o == 2);
            let env_tip = row_tip(&l, t("ui.ssh_host_environment_variable"));
            list =
                list.child(
                    ui::list_row("host-env", 0, false)
                        .min_h(px(ui::row2_h()))
                        .tooltip(ui::tip(env_tip))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.new_tab(Spec::Ssh(dt.clone()), w, cx)
                        }))
                        .child(Self::entity_icon(
                            crate::file_icon::server_icon(ui::IC_MD),
                            if on { 2 } else { 0 },
                            usize::MAX - 1,
                            None,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .overflow_hidden()
                                .child(ui::row_title(l))
                                .child(ui::row_meta(t("ui.ssh_host_environment_variable"))),
                        ),
                );
        }

        // 「连接」分区可折叠（只存内存）；拖到标题上移到顶层，逻辑不变
        let conn_fold = self.sb_fold.contains("sec-conn");
        let mut conn_head = ui::section_header(
            "sec-conn",
            t("sb.connections"),
            Some(s.hosts.len()),
            Some(conn_fold),
        )
        .mt(px(ui::SP_2))
        .on_click(cx.listener(|this, _, _w, cx| {
            if !this.sb_fold.remove("sec-conn") {
                this.sb_fold.insert("sec-conn");
            }
            cx.notify();
        }));
        // dropping on the section header moves to the top level
        conn_head = conn_head
            .drag_over::<HostDrag>(|st, _, _, _| st.bg(c(cur().accent).opacity(0.22)))
            .drag_over::<GroupDrag>(|st, _, _, _| st.bg(c(cur().accent).opacity(0.22)))
            .on_drop(cx.listener(|this, d: &HostDrag, _w, cx| {
                let n = d.name.clone();
                this.sb_save(
                    "hosts.move",
                    format!("host={n} group=\"\""),
                    |s| {
                        hosttree::move_host(&mut s.hosts, &n, "", None);
                    },
                    cx,
                );
            }))
            .on_drop(cx.listener(|this, d: &GroupDrag, _w, cx| {
                let p = d.path.clone();
                this.sb_save(
                    "hosts.group_move",
                    format!("group={p:?} into=\"\""),
                    |s| {
                        hosttree::move_group(&mut s.hosts, &mut s.groups, &p, "", None);
                    },
                    cx,
                );
            }));
        list = list.child(conn_head);
        let places = if remote_only {
            vec![]
        } else {
            s.places.clone()
        };
        let rows = hosttree::rows(&s.hosts, &s.groups, &s.sidebar.collapsed, &q);
        if conn_fold {
            // 折叠：不渲染连接列表
        } else if s.hosts.is_empty() && s.groups.is_empty() {
            list = list.child(ui::empty_state(
                IconName::Server,
                t("sb.empty_title"),
                Some(t("sb.empty_desc").into()),
                vec![
                    ui::button("sb-empty-new", t("sb.new_connection"), 1)
                        .w_full()
                        .on_click(
                            cx.listener(|this, _, w, cx| this.open_host_dialog(None, None, w, cx)),
                        )
                        .into_any_element(),
                    ui::button("sb-empty-import", t("sb.import"), 0)
                        .w_full()
                        .on_click(cx.listener(|this, _, w, cx| this.open_import(w, cx)))
                        .into_any_element(),
                ],
                false,
            ));
        } else if rows.is_empty() {
            list = list.child(ui::empty_state(
                IconName::Search,
                t("ui.no_matching_hosts"),
                None,
                vec![],
                false,
            ));
        }
        if !conn_fold {
            for (i, p) in places
                .iter()
                .enumerate()
                .filter(|(_, p)| p.group.is_empty())
            {
                list = list.child(self.place_row(i, p, 0, cx));
            }
            for r in rows {
                match r {
                    Row::Group {
                        path,
                        name,
                        depth,
                        count,
                        collapsed,
                    } => {
                        let extra = places.iter().filter(|p| p.group == path).count();
                        list = list.child(self.sb_group_row(
                            &path,
                            &name,
                            depth,
                            count + extra,
                            collapsed,
                            cx,
                        ));
                        if !collapsed {
                            for (i, p) in places.iter().enumerate().filter(|(_, p)| p.group == path)
                            {
                                list = list.child(self.place_row(i, p, depth + 1, cx));
                            }
                        }
                    }
                    Row::Host { index, depth } => {
                        let h = s.hosts[index].clone();
                        list = list.child(self.sb_host_row(index, &h, depth, &ctx, cx));
                    }
                }
            }
        }

        // "Tags" section: only tags in use (with counts); click to filter. Definitions live in Settings.
        let used: Vec<(String, String, usize)> = s
            .tags
            .all()
            .into_iter()
            .map(|(id, name)| {
                let n = s.hosts.iter().filter(|h| h.tags.contains(&id)).count()
                    + s.groups.iter().filter(|g| g.tags.contains(&id)).count();
                (id, name, n)
            })
            .filter(|(_, _, n)| *n > 0)
            .collect();
        let tags_fold = self.sb_fold.contains("sec-tags");
        if !used.is_empty() {
            list = list.child(
                ui::section_header("sec-tags", t("tag.tags"), None, Some(tags_fold))
                    .mt(px(ui::SP_2))
                    .on_click(cx.listener(|this, _, _w, cx| {
                        if !this.sb_fold.remove("sec-tags") {
                            this.sb_fold.insert("sec-tags");
                        }
                        cx.notify();
                    })),
            );
        }
        for (i, (color, name, n)) in used.into_iter().enumerate().filter(|_| !tags_fold) {
            let on = self.tag_filter.contains(&color);
            let cc = color.clone();
            let is_prod = color == s.tags.production;
            list = list.child(
                ui::list_row(("tagf", i), 0, on)
                    .tooltip(ui::tip(name.clone()))
                    .on_click(cx.listener(move |this, _, _w, cx| {
                        if let Some(p) = this.tag_filter.iter().position(|t| *t == cc) {
                            this.tag_filter.remove(p);
                        } else {
                            this.tag_filter.push(cc.clone());
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .size(px(8.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(c(s.tags.rgb(&color))),
                    )
                    .child(ui::row_title(name))
                    .when(is_prod, |d| {
                        d.child(icon(IconName::ShieldAlert, ui::IC_XS, c(th.overlay1)))
                    })
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(ui::fs_caption()))
                            .text_color(c(th.overlay1))
                            .child(n.to_string()),
                    ),
            );
        }
        let _ = searching;
        let _ = remote_only;
        let width_handle = self.sb_resize_handle(cx);
        let host = col.child(list);
        div()
            .id("sidebar-shell")
            .relative()
            .w(px(self.sb_width))
            .h_full()
            .flex()
            .flex_col()
            .on_drag_move(
                cx.listener(|this, ev: &gpui::DragMoveEvent<SbResize>, _w, cx| {
                    let w = (f32::from(ev.event.position.x - ev.bounds.left()) + 2.0)
                        .clamp(180.0, 480.0);
                    if (w - this.sb_width).abs() >= 1.0 {
                        this.sb_width = w;
                        cx.notify();
                    }
                }),
            )
            .child(host)
            .child(width_handle)
            .into_any_element()
    }

    fn render_remote_sidebar(
        &mut self,
        rc: crate::remote_ctx::RemoteSessionCtx,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let q = self
            .host_search
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let peer_refresh = rc.peer_id.clone();
        let rc_add = rc.clone();
        let is_sftp = self.tool == crate::activity::Tool::Sftp;
        let is_win = rc.os.eq_ignore_ascii_case("windows");

        let header_actions: Vec<AnyElement> = vec![
            ui::icon_button(
                "remote-sb-refresh",
                IconName::RefreshCw,
                ui::IconBtn::Md,
                t("remote.refresh_data"),
            )
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(rt) = &this.remote_rt {
                    rt.refresh_remote_context(peer_refresh.clone());
                }
                cx.notify();
            }))
            .into_any_element(),
            ui::icon_button(
                "remote-sb-add",
                IconName::Plus,
                ui::IconBtn::Md,
                if is_sftp {
                    t("remote.sftp_open_device_short")
                } else {
                    t("remote.open_remote_terminal")
                },
            )
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, w, cx| {
                if is_sftp {
                    this.open_sftp_tab(Some(rc_add.ssh_target()), None, None, w, cx);
                } else {
                    this.new_tab(Spec::Ssh(rc_add.ssh_target()), w, cx);
                }
            }))
            .into_any_element(),
        ];

        let mut col = card_layout::island("sidebar-hosts").flex_1().min_h_0();
        col = col
            .child(ui::panel_header(
                self.tool.label(),
                None,
                None,
                header_actions,
            ))
            .child(
                ui::field_row()
                    .pb(px(ui::SP_2))
                    .child(ui::search_field(&self.host_search, false)),
            );

        let mut list = div()
            .id("remote-host-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .pb(px(ui::SP_2));

        if is_sftp {
            list = list.child(ui::section_header(
                "sec-remote-sftp",
                rc.alias.clone(),
                None,
                None,
            ));
            let rc_main = rc.clone();
            list = list.child(
                ui::list_row("rsftp-root", 0, false)
                    .min_h(px(ui::row2_h()))
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.open_sftp_tab(Some(rc_main.ssh_target()), None, None, w, cx);
                    }))
                    .child(Self::entity_icon(
                        crate::file_icon::server_icon(ui::IC_MD),
                        2,
                        usize::MAX,
                        None,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(ui::row_title(tf(
                                "remote.sftp_open_device",
                                &[("alias", &rc.alias)],
                            )))
                            .child(ui::row_meta(format!("{} · {}", rc.os, rc.short_id))),
                    ),
            );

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
            dirs.retain(|(label, path)| {
                q.is_empty()
                    || label.to_ascii_lowercase().contains(&q)
                    || path.to_ascii_lowercase().contains(&q)
            });
            if !dirs.is_empty() {
                list = list.child(
                    ui::section_header(
                        "sec-remote-sftp-dirs",
                        t("remote.places_section"),
                        Some(dirs.len()),
                        None,
                    )
                    .mt(px(ui::SP_2)),
                );
                for (i, (label, path)) in dirs.into_iter().enumerate() {
                    let rc_c = rc.clone();
                    let path_c = path.clone();
                    list = list.child(
                        ui::list_row(("rsftp-dir", i), 0, false)
                            .min_h(px(ui::row2_h()))
                            .tooltip(ui::tip(row_tip(&label, &path)))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.open_sftp_tab(
                                    Some(rc_c.ssh_target()),
                                    Some(path_c.clone()),
                                    None,
                                    w,
                                    cx,
                                );
                            }))
                            .child(icon(IconName::FolderOpen, ui::IC_SM, c(th.accent)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .overflow_hidden()
                                    .child(ui::row_title(label))
                                    .child(ui::row_meta(path)),
                            ),
                    );
                }
            }
        } else {
            // Section 1: Remote device terminal + available shells
            let def_shell = rc
                .capabilities
                .as_ref()
                .and_then(|c| c.default_shell.as_deref())
                .unwrap_or(rc.os.as_str())
                .to_string();
            let main_active = self
                .tabs
                .get(self.active)
                .filter(|t| self.tab_in_active_context(t))
                .is_some_and(|t| match &t.focused.read(cx).spec {
                    Spec::Ssh(tg) => tg.p2p.is_some() && tg.p2p_session_id.is_none(),
                    _ => false,
                });
            let rc_term = rc.clone();
            list = list
                .child(ui::section_header(
                    "sec-remote-dev",
                    rc.alias.clone(),
                    None,
                    None,
                ))
                .child(
                    ui::list_row("rhost-main", 0, main_active)
                        .min_h(px(ui::row2_h()))
                        .tooltip(ui::tip(row_tip(
                            &tf("remote.device_terminal", &[("alias", &rc.alias)]),
                            &def_shell,
                        )))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.new_tab(Spec::Ssh(rc_term.ssh_target()), w, cx);
                        }))
                        .child(Self::entity_icon(
                            crate::file_icon::server_icon(ui::IC_MD),
                            2,
                            usize::MAX,
                            None,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .overflow_hidden()
                                .child(
                                    ui::row_title(tf(
                                        "remote.device_terminal",
                                        &[("alias", &rc.alias)],
                                    ))
                                    .when(main_active, |d| d.font_weight(FontWeight::MEDIUM)),
                                )
                                .child(ui::row_meta(format!("{def_shell} · {}", rc.short_id))),
                        ),
                );

            let shells: Vec<String> = rc
                .capabilities
                .as_ref()
                .map(|c| c.shells.clone())
                .unwrap_or_default()
                .into_iter()
                .filter(|sh| q.is_empty() || sh.to_ascii_lowercase().contains(&q))
                .collect();
            if shells.len() > 1 {
                list = list.child(
                    ui::section_header(
                        "sec-remote-shells",
                        t("remote.shells_section"),
                        Some(shells.len()),
                        None,
                    )
                    .mt(px(ui::SP_2)),
                );
                for (i, sh) in shells.into_iter().enumerate() {
                    let rc_sh = rc.clone();
                    let sh_c = sh.clone();
                    list = list.child(
                        ui::list_row(("rhost-sh", i), 0, false)
                            .min_h(px(ui::row_h()))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.new_tab(
                                    Spec::Ssh(rc_sh.ssh_target_for_shell(Some(sh_c.clone()))),
                                    w,
                                    cx,
                                );
                            }))
                            .child(icon(IconName::Terminal, ui::IC_SM, c(th.overlay1)))
                            .child(ui::row_title(sh).flex_1()),
                    );
                }
            }

            // Section 2: Alive remote managed sessions
            let alive_sessions: Vec<_> = rc
                .running_agents
                .iter()
                .filter(|s| {
                    s.alive
                        && (q.is_empty()
                            || s.title.to_ascii_lowercase().contains(&q)
                            || s.agent_kind
                                .as_deref()
                                .is_some_and(|k| k.to_ascii_lowercase().contains(&q))
                            || s.cwd.to_ascii_lowercase().contains(&q))
                })
                .cloned()
                .collect();
            if !alive_sessions.is_empty() {
                list = list.child(
                    ui::section_header(
                        "sec-remote-sessions",
                        t("remote.active_sessions_section"),
                        Some(alive_sessions.len()),
                        None,
                    )
                    .mt(px(ui::SP_2)),
                );
                for (i, sess) in alive_sessions.into_iter().enumerate() {
                    let rc_s = rc.clone();
                    let sid = sess.session_id.clone();
                    let sub = if !sess.cwd.trim().is_empty() {
                        sess.cwd.clone()
                    } else {
                        sess.agent_kind
                            .clone()
                            .unwrap_or_else(|| t("remote.sess_alive").to_string())
                    };
                    list = list.child(
                        ui::list_row(("rhost-sess", i), 0, false)
                            .min_h(px(ui::row2_h()))
                            .tooltip(ui::tip(row_tip(&sess.title, &sub)))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                let existing = this
                                    .tabs
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, t)| this.tab_in_active_context(t))
                                    .find_map(|(ti, t)| {
                                        t.layout.leaves().into_iter().find(|p| {
                                            matches!(
                                                &p.read(cx).spec,
                                                Spec::Ssh(tg)
                                                    if tg.p2p_session_id.as_deref()
                                                        == Some(sid.as_str())
                                            )
                                        }).map(|p| (ti, p))
                                    });
                                if let Some((ti, p)) = existing {
                                    this.active = ti;
                                    this.tabs[ti].set_focused(p.clone());
                                    this.leave_settings();
                                    let fh = p.read(cx).focus.clone();
                                    w.focus(&fh, cx);
                                    cx.notify();
                                } else {
                                    this.new_tab(
                                        Spec::Ssh(rc_s.ssh_target_for_session(Some(sid.clone()))),
                                        w,
                                        cx,
                                    );
                                }
                            }))
                            .child(icon(IconName::SquareTerminal, ui::IC_SM, c(th.success)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .overflow_hidden()
                                    .child(ui::row_title(sess.title))
                                    .child(ui::row_meta(sub)),
                            ),
                    );
                }
            }

            // Section 3: Remote saved places
            let places: Vec<_> = rc
                .workspace
                .places
                .iter()
                .filter(|p| {
                    p.host.is_empty()
                        && (q.is_empty()
                            || p.name.to_ascii_lowercase().contains(&q)
                            || p.path.to_ascii_lowercase().contains(&q))
                })
                .cloned()
                .collect();
            if !places.is_empty() {
                list = list.child(
                    ui::section_header(
                        "sec-remote-places",
                        t("remote.places_section"),
                        Some(places.len()),
                        None,
                    )
                    .mt(px(ui::SP_2)),
                );
                for (i, p) in places.into_iter().enumerate() {
                    let rc_p = rc.clone();
                    let path = p.path.clone();
                    list = list.child(
                        ui::list_row(("rhost-place", i), 0, false)
                            .min_h(px(ui::row2_h()))
                            .tooltip(ui::tip(row_tip(&p.name, &path)))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                let shell_hint = if is_win { Some("powershell") } else { None };
                                this.new_tab(Spec::Ssh(rc_p.ssh_target()), w, cx);
                                if let Some(cmd) = cd_command(&path, shell_hint) {
                                    if let Some(tab) = this.tabs.get(this.active) {
                                        tab.focused.update(cx, |v, cx| v.queue_cd(cmd, cx));
                                    }
                                }
                            }))
                            .child(icon(IconName::Folder, ui::IC_SM, c(th.accent)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .overflow_hidden()
                                    .child(ui::row_title(p.name))
                                    .child(ui::row_meta(p.path)),
                            ),
                    );
                }
            }

            // Section 4: Sanitized SSH hosts configured on the remote computer
            let hosts: Vec<_> = rc
                .workspace
                .hosts
                .iter()
                .filter(|h| {
                    q.is_empty()
                        || h.name.to_ascii_lowercase().contains(&q)
                        || h.host.to_ascii_lowercase().contains(&q)
                        || h.user.to_ascii_lowercase().contains(&q)
                })
                .cloned()
                .collect();
            list = list.child(
                ui::section_header(
                    "sec-remote-hosts",
                    t("remote.remote_hosts_section"),
                    Some(hosts.len()),
                    None,
                )
                .mt(px(ui::SP_2)),
            );
            if hosts.is_empty() {
                list = list.child(
                    div()
                        .px(px(ui::PANEL_PX))
                        .py(px(ui::SP_2))
                        .child(ui::small(t("remote.remote_hosts_empty"))),
                );
            } else {
                for (i, h) in hosts.into_iter().enumerate() {
                    let rc_h = rc.clone();
                    let detail = if h.user.is_empty() {
                        format!("{}:{}", h.host, h.port)
                    } else {
                        format!("{}@{}:{}", h.user, h.host, h.port)
                    };
                    let host_ok = !h.host.trim().is_empty()
                        && !h.host.chars().any(|c| c.is_control() || c.is_whitespace())
                        && !h.user.chars().any(|c| c.is_control() || c.is_whitespace());
                    let cmd_opt = host_ok.then(|| {
                        let dest = if h.user.is_empty() {
                            h.host.clone()
                        } else {
                            format!("{}@{}", h.user, h.host)
                        };
                        if h.port == 22 || h.port == 0 {
                            format!("ssh {dest}\n")
                        } else {
                            format!("ssh -p {} {dest}\n", h.port)
                        }
                    });
                    list = list.child(
                        ui::list_row(("rhost-h", i), 0, false)
                            .min_h(px(ui::row2_h()))
                            .tooltip(ui::tip(row_tip(&h.name, &detail)))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.new_tab(Spec::Ssh(rc_h.ssh_target()), w, cx);
                                if let Some(cmd) = cmd_opt.clone() {
                                    if let Some(tab) = this.tabs.get(this.active) {
                                        tab.focused.update(cx, |v, cx| v.queue_cd(cmd, cx));
                                    }
                                }
                            }))
                            .child(Self::entity_icon(
                                crate::file_icon::server_icon(ui::IC_MD),
                                0,
                                i,
                                None,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .overflow_hidden()
                                    .child(ui::row_title(h.name))
                                    .child(ui::row_meta(detail)),
                            ),
                    );
                }
            }
        }

        let host = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(col.child(list));
        let width_handle = self.sb_resize_handle(cx);
        div()
            .relative()
            .w(px(self.sb_width))
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .on_drag_move(
                cx.listener(|this, ev: &gpui::DragMoveEvent<SbResize>, _w, cx| {
                    let w = (f32::from(ev.event.position.x - ev.bounds.left()) + 2.0)
                        .clamp(180.0, 480.0);
                    if (w - this.sb_width).abs() >= 1.0 {
                        this.sb_width = w;
                        cx.notify();
                    }
                }),
            )
            .child(host)
            .child(width_handle)
            .into_any_element()
    }

    /// Left tool-window frame: fixed width; the resize handle (`sb_resize_handle`) must be appended as the last child.
    pub(crate) fn sb_frame(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        card_layout::island("sidebar")
            .relative()
            .w(px(self.sb_width))
            .flex_shrink_0()
            .h_full()
            .on_drag_move(
                cx.listener(|this, ev: &gpui::DragMoveEvent<SbResize>, _w, cx| {
                    let w = (f32::from(ev.event.position.x - ev.bounds.left()) + 2.0)
                        .clamp(180.0, 480.0);
                    if (w - this.sb_width).abs() >= 1.0 {
                        this.sb_width = w;
                        cx.notify();
                    }
                }),
            )
    }

    /// 左工具岛右边缘的拖拽手柄（双击恢复默认宽度）：放在岛内部右侧 6px（岛带 `overflow_hidden`，放在外侧间隙会被裁掉而点不到），
    /// 并且必须作为岛的最后一个子元素追加，才会画在内容之上、不被内容盖住。
    pub(crate) fn sb_resize_handle(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        div()
            .id("sb-resize")
            .absolute()
            .top_0()
            .right_0()
            .w(px(6.))
            .h_full()
            .cursor_col_resize()
            .hover(|d| d.bg(c(cur().accent).opacity(0.35)))
            .on_drag(SbResize, |d: &SbResize, _, _, cx| cx.new(|_| d.clone()))
            .on_click(cx.listener(|this, ev: &gpui::ClickEvent, _w, cx| {
                if ev.click_count() >= 2 {
                    this.sb_width = config::SIDEBAR_W;
                    this.save_sb_width();
                    cx.notify();
                }
            }))
    }

    /// Session tools sit beside the workspace, scoped per module by `Tool::profile()`.
    pub(crate) fn tool_rail(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let profile = self.tool.profile();
        let n_agents = self
            .tabs
            .iter()
            .filter(|t| self.tab_in_active_context(t))
            .flat_map(|t| t.layout.leaves())
            .filter(|p| p.read(cx).agent.is_some())
            .count();
        // 面板收起或关掉之后，服务仍在监听时用圆点提醒，避免看起来像没开。
        let mcp_live =
            self.mcp.server.is_some() && !(self.dock_mcp && !self.dock_min.contains("mcp-dock"));
        // same size, spacing and active style as the left activity strip
        let mut rail = div()
            .id("tool-rail")
            .w(px(crate::activity::STRIP_W))
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(4.))
            .pb(px(8.))
            .gap(px(4.));
        for (i, card) in profile.rail.iter().copied().enumerate() {
            let a = card.action();
            let tip = action_tip(card.label(), &a.binding());
            let active = self.dock_open_flag(card.dock_id());
            let badge = (card == crate::activity::DockCard::Ai && n_agents > 0)
                || (card == crate::activity::DockCard::Mcp && mcp_live);
            let btn = self
                .strip_btn(("rail", i), card.icon(), tip, active, badge)
                .on_click(cx.listener(move |this, _, w, cx| this.run(a, w, cx)));
            rail = rail.child(btn);
        }
        rail = rail.child(div().flex_1()).child(
            div()
                .w(px(16.))
                .h(px(1.))
                .flex_shrink_0()
                .my(px(4.))
                .bg(crate::theme::divider()),
        );
        let busy = self.transfers_active(cx);
        if profile.show_transfers || busy {
            rail = rail.child(
                self.strip_btn(
                    "rail-transfers",
                    IconName::ArrowDownUp,
                    action_tip(t("tool.transfers"), &Action::ToggleBottomPanel.binding()),
                    self.bottom_open && self.bottom_tab == crate::activity::Bottom::Transfers,
                    busy,
                )
                .on_click(cx.listener(|this, _, _w, cx| {
                    this.toggle_bottom(Some(crate::activity::Bottom::Transfers), cx)
                })),
            );
        }
        rail = rail.child(
            self.strip_btn(
                "rail-audit",
                IconName::ScrollText,
                action_tip(t("ui.audit_log"), &Action::OpenAudit.binding()),
                false,
                false,
            )
            .on_click(cx.listener(|this, _, w, cx| this.run(Action::OpenAudit, w, cx))),
        );
        if profile.show_save_place {
            rail = rail.child(
                self.strip_btn(
                    "rail-save",
                    IconName::FolderPlus,
                    t("place.save").to_string(),
                    false,
                    false,
                )
                .on_click(cx.listener(|this, _, w, cx| this.save_current_place(w, cx))),
            );
        }
        rail = rail.child(
            self.strip_btn(
                "rail-hide",
                IconName::ChevronRight,
                action_tip(t("ui.toggle_right_rail"), &Action::ToggleRightRail.binding()),
                false,
                false,
            )
            .on_click(cx.listener(|this, _, w, cx| this.run(Action::ToggleRightRail, w, cx))),
        );
        rail
    }

    // ------------------------------------------------------------ context menu
    /// `enter` 为真时播放出现动画。关闭后的淡出副本必须传假，否则会从透明和位移再出现一次，看起来闪一下。
    pub(crate) fn sb_menu_el(&self, m: SbMenu, enter: bool, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let s = config::get();
        let close = |this: &mut Root| this.sb_menu = None;
        let mut list = ui::popover()
            .id("sb-menu")
            .occlude()
            .min_w(px(240.))
            .max_h(px(560.))
            .overflow_y_scroll()
            .p(px(5.))
            .flex()
            .flex_col()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                if this.sb_menu_at.elapsed() < std::time::Duration::from_millis(250) {
                    return;
                }
                this.sb_menu = None;
                cx.notify();
            }));
        let mut n = 0usize;
        let mut id = || {
            n += 1;
            ("sbm", n)
        };
        macro_rules! item {
            ($ic:expr, $label:expr, $f:expr) => {{
                let f = $f;
                ui::menu_item(id(), $ic, $label, true, false).on_click(cx.listener(
                    move |this, _, w, cx| {
                        close(this);
                        f(this, w, cx);
                        cx.notify();
                    },
                ))
            }};
        }
        macro_rules! danger {
            ($ic:expr, $label:expr, $f:expr) => {{
                let f = $f;
                ui::menu_item(id(), $ic, $label, true, true).on_click(cx.listener(
                    move |this, _, w, cx| {
                        close(this);
                        f(this, w, cx);
                        cx.notify();
                    },
                ))
            }};
        }
        match (&m.target, m.sub) {
            (SbTarget::Host(name), SbSub::Move) => {
                list = list.child(ui::menu_label(t("sb.move_to")));
                let cur_g = s
                    .hosts
                    .iter()
                    .find(|h| h.name == *name)
                    .and_then(|h| h.group.clone())
                    .unwrap_or_default();
                let mut dests: Vec<(String, String)> =
                    vec![(String::new(), t("sb.top_level").to_string())];
                for g in &s.groups {
                    dests.push((
                        g.path.clone(),
                        format!(
                            "{}{}",
                            "    ".repeat(g.path.matches('/').count()),
                            hosttree::leaf_of(&g.path)
                        ),
                    ));
                }
                for (path, label) in dests {
                    let (n2, p2) = (name.clone(), path.clone());
                    let here = path == cur_g;
                    list = list.child(
                        ui::menu_item(
                            id(),
                            Some(if path.is_empty() {
                                IconName::Layers
                            } else {
                                IconName::Folder
                            }),
                            label,
                            !here,
                            false,
                        )
                        .when(!here, |d| {
                            d.on_click(cx.listener(move |this, _, _w, cx| {
                                close(this);
                                let (n, g) = (n2.clone(), p2.clone());
                                this.sb_save(
                                    "hosts.move",
                                    format!("host={n} group={g:?}"),
                                    |s| {
                                        hosttree::move_host(&mut s.hosts, &n, &g, None);
                                    },
                                    cx,
                                );
                            }))
                        }),
                    );
                }
            }
            (SbTarget::Host(name), _) => {
                let tg = self.target_for(name);
                let h = s.hosts.iter().find(|h| h.name == *name).cloned();
                let show_rdp = h
                    .as_ref()
                    .is_some_and(|e| {
                        e.is_windows() || e.rdp_port.is_some() || e.winrm_port.is_some()
                    })
                    || tg.as_ref().is_some_and(|t| {
                        t.is_windows()
                            || self
                                .host_os
                                .lock()
                                .unwrap()
                                .get(&t.pool_key())
                                .is_some_and(|os| os == "windows")
                    });
                let (a, b, c2, d) = (tg.clone(), tg.clone(), tg.clone(), tg.clone());
                list = list
                    .child(item!(
                        Some(IconName::Plug),
                        t("sb.connect"),
                        move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| if let Some(
                            t,
                        ) =
                            a.clone()
                        {
                            this.new_tab(Spec::Ssh(t), w, cx)
                        }
                    ))
                    .child(item!(
                        Some(IconName::Columns2),
                        t("sb.open_split_right"),
                        move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| if let Some(
                            t,
                        ) =
                            b.clone()
                        {
                            this.split_with(Spec::Ssh(t), Dir::Vertical, w, cx)
                        }
                    ))
                    .child(item!(
                        Some(IconName::Rows2),
                        t("sb.open_split_down"),
                        move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| if let Some(
                            t,
                        ) =
                            c2.clone()
                        {
                            this.split_with(Spec::Ssh(t), Dir::Horizontal, w, cx)
                        }
                    ))
                    .child(item!(
                        Some(IconName::FolderSync),
                        t("sb.open_sftp"),
                        move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| if let Some(
                            t,
                        ) =
                            d.clone()
                        {
                            this.open_sftp_tab(Some(t), None, None, w, cx)
                        }
                    ));
                if show_rdp {
                    let rdp_tab_name = name.clone();
                    let rdp_ext_name = name.clone();
                    let winrm_tools_name = name.clone();
                    list = list
                        .child(item!(
                            Some(IconName::Monitor),
                            t("sb.open_rdp"),
                            move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| {
                                this.open_rdp_tab(&rdp_tab_name, w, cx);
                            }
                        ))
                        .child(item!(
                            Some(IconName::Cpu),
                            t("sb.open_winrm_tools"),
                            move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| {
                                this.open_host_tools_for(&winrm_tools_name, w, cx);
                            }
                        ))
                        .child(item!(
                            Some(IconName::ExternalLink),
                            t("sb.open_rdp_external"),
                            move |this: &mut Root, _w: &mut Window, cx: &mut Context<Root>| {
                                this.launch_rdp_host(&rdp_ext_name, cx);
                            }
                        ));
                }
                list = list.child(ui::menu_sep());
                let (e, r, du, mv, del) = (
                    h.clone(),
                    name.clone(),
                    name.clone(),
                    name.clone(),
                    name.clone(),
                );
                list = list
                    .child(item!(
                        Some(IconName::Pencil),
                        t("sb.edit"),
                        move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| this
                            .open_host_dialog(e.clone(), None, w, cx)
                    ))
                    .child(item!(
                        Some(IconName::TextCursorInput),
                        t("sb.rename"),
                        move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| this.prompt(
                            PromptKind::RenameHost(r.clone()),
                            r.clone(),
                            w,
                            cx
                        )
                    ))
                    .child(item!(Some(IconName::Palette), t("sb.change_icon"), {
                        let n = name.clone();
                        move |this: &mut Root, _w: &mut Window, _cx: &mut Context<Root>| {
                            this.sb_modal = Some(SbModal::ChangeIcon(IconTarget::Host(n.clone())))
                        }
                    }))
                    .child(item!(
                        Some(IconName::CopyPlus),
                        t("sb.duplicate"),
                        move |this: &mut Root, _w: &mut Window, cx: &mut Context<Root>| {
                            let n = du.clone();
                            this.sb_save(
                                "hosts.duplicate",
                                format!("host={n}"),
                                |s| {
                                    hosttree::duplicate_host(&mut s.hosts, &n);
                                },
                                cx,
                            );
                        }
                    ))
                    .child(
                        ui::menu_item(
                            id(),
                            Some(IconName::FolderInput),
                            t("sb.move_to"),
                            true,
                            false,
                        )
                        .child(div().flex_1())
                        .child(icon(IconName::ChevronRight, ui::IC_XS, c(th.overlay1)))
                        .on_click(cx.listener(
                            move |this, ev: &gpui::ClickEvent, _w, cx| {
                                this.show_sb_menu(SbMenu {
                                    target: SbTarget::Host(mv.clone()),
                                    pos: ev.position(),
                                    sub: SbSub::Move,
                                });
                                cx.notify();
                            },
                        )),
                    );
                if let Some(h) = h {
                    let hn = h.name.clone();
                    list = list.child(
                        div()
                            .px(px(10.))
                            .py(px(6.))
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(t("tag.tags")),
                            )
                            .child(ui::tag_picker("sbm-tags", &h.tags, &s.tags.all(), {
                                let me = cx.entity().downgrade();
                                move |color, _w, cx| {
                                    let n = hn.clone();
                                    let _ = me.update(cx, |this, cx| {
                                        this.sb_save(
                                            "hosts.tag",
                                            format!("host={n} tag={color}"),
                                            |s| {
                                                if let Some(h) =
                                                    s.hosts.iter_mut().find(|h| h.name == n)
                                                {
                                                    hosttree::toggle(&mut h.tags, &color);
                                                }
                                            },
                                            cx,
                                        )
                                    });
                                }
                            })),
                    );
                }
                list = list.child(ui::menu_sep()).child(danger!(
                    Some(IconName::Trash),
                    t("sb.delete"),
                    move |this: &mut Root, _w: &mut Window, _cx: &mut Context<Root>| this
                        .sb_modal =
                        Some(SbModal::DeleteHost(del.clone()))
                ));
            }
            (SbTarget::Group(path), _) => {
                let (p1, p2, p3, p4, p5, p6) = (
                    path.clone(),
                    path.clone(),
                    path.clone(),
                    path.clone(),
                    path.clone(),
                    path.clone(),
                );
                list = list
                    .child(item!(
                        Some(IconName::Plug),
                        t("sb.connect_all"),
                        move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| this
                            .connect_all(&p1, w, cx)
                    ))
                    .child(ui::menu_sep())
                    .child(item!(
                        Some(IconName::SquarePlus),
                        t("sb.new_connection_here"),
                        move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| this
                            .open_host_dialog(None, Some(p2.clone()), w, cx)
                    ))
                    .child(item!(
                        Some(IconName::FolderPlus),
                        t("sb.new_subgroup"),
                        move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| this.prompt(
                            PromptKind::NewGroup(p3.clone()),
                            String::new(),
                            w,
                            cx
                        )
                    ))
                    .child(item!(
                        Some(IconName::TextCursorInput),
                        t("sb.rename"),
                        move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| this.prompt(
                            PromptKind::RenameGroup(p4.clone()),
                            hosttree::leaf_of(&p4).to_string(),
                            w,
                            cx
                        )
                    ))
                    .child(item!(Some(IconName::Palette), t("sb.change_icon"), {
                        let p = path.clone();
                        move |this: &mut Root, _w: &mut Window, _cx: &mut Context<Root>| {
                            this.sb_modal = Some(SbModal::ChangeIcon(IconTarget::Group(p.clone())))
                        }
                    }));
                let tags = s
                    .groups
                    .iter()
                    .find(|g| g.path == *path)
                    .map(|g| g.tags.clone())
                    .unwrap_or_default();
                list = list
                    .child(
                        div()
                            .px(px(10.))
                            .py(px(6.))
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(t("tag.tags")),
                            )
                            .child(ui::tag_picker("sbm-gtags", &tags, &s.tags.all(), {
                                let me = cx.entity().downgrade();
                                move |color, _w, cx| {
                                    let p = p5.clone();
                                    let _ = me.update(cx, |this, cx| {
                                        this.sb_save(
                                            "hosts.group_tag",
                                            format!("group={p:?} tag={color}"),
                                            |s| {
                                                if let Some(g) =
                                                    s.groups.iter_mut().find(|g| g.path == p)
                                                {
                                                    hosttree::toggle(&mut g.tags, &color);
                                                }
                                            },
                                            cx,
                                        )
                                    });
                                }
                            })),
                    )
                    .child(ui::menu_sep())
                    .child(danger!(
                        Some(IconName::Trash),
                        t("sb.delete_group"),
                        move |this: &mut Root, _w: &mut Window, _cx: &mut Context<Root>| this
                            .sb_modal =
                            Some(SbModal::DeleteGroup(p6.clone()))
                    ));
            }
            (SbTarget::Local, _) => {
                list = list
                    .child(item!(
                        Some(IconName::SquareTerminal),
                        t("hostmenu.new_tab"),
                        |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| this.new_tab(
                            Spec::Local,
                            w,
                            cx
                        )
                    ))
                    .child(item!(
                        Some(IconName::Columns2),
                        t("sb.open_split_right"),
                        |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| this.split_with(
                            Spec::Local,
                            Dir::Vertical,
                            w,
                            cx
                        )
                    ))
                    .child(item!(
                        Some(IconName::Rows2),
                        t("sb.open_split_down"),
                        |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| this.split_with(
                            Spec::Local,
                            Dir::Horizontal,
                            w,
                            cx
                        )
                    ));
            }
            (SbTarget::Place(i), SbSub::Move) => {
                list = list.child(ui::menu_label(t("sb.move_to")));
                let cur_g = s
                    .places
                    .get(*i)
                    .map(|p| p.group.clone())
                    .unwrap_or_default();
                let mut dests: Vec<(String, String)> =
                    vec![(String::new(), t("sb.top_level").to_string())];
                for g in &s.groups {
                    dests.push((
                        g.path.clone(),
                        format!(
                            "{}{}",
                            "    ".repeat(g.path.matches('/').count()),
                            hosttree::leaf_of(&g.path)
                        ),
                    ));
                }
                for (path, label) in dests {
                    let (i2, p2) = (*i, path.clone());
                    let here = path == cur_g;
                    list = list.child(
                        ui::menu_item(
                            id(),
                            Some(if path.is_empty() {
                                IconName::Layers
                            } else {
                                IconName::Folder
                            }),
                            label,
                            !here,
                            false,
                        )
                        .when(!here, |d| {
                            d.on_click(cx.listener(move |this, _, _w, cx| {
                                close(this);
                                let (idx, g) = (i2, p2.clone());
                                this.sb_save(
                                    "places.move",
                                    format!("i={idx} group={g:?}"),
                                    |s| {
                                        if let Some(p) = s.places.get_mut(idx) {
                                            p.group = g;
                                        }
                                    },
                                    cx,
                                );
                            }))
                        }),
                    );
                }
            }
            (SbTarget::Place(i), _) => {
                let (i1, i2, mv) = (*i, *i, *i);
                let name = s.places.get(*i).map(|p| p.name.clone()).unwrap_or_default();
                list = list
                    .child(item!(
                        Some(IconName::TextCursorInput),
                        t("sb.rename"),
                        move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| this.prompt(
                            PromptKind::RenamePlace(i1),
                            name.clone(),
                            w,
                            cx
                        )
                    ))
                    .child(item!(
                        Some(IconName::Palette),
                        t("sb.change_icon"),
                        move |this: &mut Root, _w: &mut Window, _cx: &mut Context<Root>| this
                            .sb_modal =
                            Some(SbModal::ChangeIcon(IconTarget::Place(i1)))
                    ))
                    .child(danger!(
                        Some(IconName::Trash),
                        t("place.delete"),
                        move |this: &mut Root, _w: &mut Window, cx: &mut Context<Root>| {
                            this.sb_save(
                                "places.delete",
                                format!("i={i2}"),
                                |s| {
                                    if i2 < s.places.len() {
                                        s.places.remove(i2);
                                    }
                                },
                                cx,
                            );
                        }
                    ))
                    .child(
                        ui::menu_item(
                            id(),
                            Some(IconName::FolderInput),
                            t("sb.move_to"),
                            true,
                            false,
                        )
                        .child(div().flex_1())
                        .child(icon(IconName::ChevronRight, ui::IC_XS, c(th.overlay1)))
                        .on_click(cx.listener(
                            move |this, ev: &gpui::ClickEvent, _w, cx| {
                                this.show_sb_menu(SbMenu {
                                    target: SbTarget::Place(mv),
                                    pos: ev.position(),
                                    sub: SbSub::Move,
                                });
                                cx.notify();
                            },
                        )),
                    );
            }
            (SbTarget::Empty, _) => {
                list = list.child(item!(
                    Some(IconName::Import),
                    t("sb.import"),
                    |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| this
                        .open_import(w, cx)
                ));
            }
        }
        if !matches!(
            (&m.target, m.sub),
            (SbTarget::Host(_), SbSub::Move) | (SbTarget::Place(_), SbSub::Move)
        ) {
            let group = self.menu_group(&m.target);
            let (g1, g2, g3) = (group.clone(), group.clone(), group);
            if !matches!(m.target, SbTarget::Empty) {
                list = list.child(ui::menu_sep());
            }
            list = list
                .child(item!(
                    Some(IconName::FolderPlus),
                    t("sb.new_group"),
                    move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| this.prompt(
                        PromptKind::NewGroup(g1.clone()),
                        String::new(),
                        w,
                        cx
                    )
                ))
                .child(item!(
                    Some(IconName::SquarePlus),
                    t("sb.new_connection"),
                    move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| this
                        .open_host_dialog(None, (!g2.is_empty()).then(|| g2.clone()), w, cx)
                ))
                .child(item!(
                    Some(IconName::FolderPlus),
                    t("place.add"),
                    move |this: &mut Root, w: &mut Window, cx: &mut Context<Root>| this.add_place(
                        g3.clone(),
                        w,
                        cx
                    )
                ));
        }
        let popup = if enter {
            chrome::pop_in("sb-menu-pop", list)
        } else {
            list.into_any_element()
        };
        gpui::deferred(
            gpui::anchored()
                .position(m.pos)
                .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                .child(popup),
        )
        .with_priority(3)
        .into_any_element()
    }

    // ------------------------------------------------------------------ modals
    pub(crate) fn sb_modal_el(&mut self, m: SbModal, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let note = |s: String| {
            div()
                .text_size(px(ui::fs_body()))
                .text_color(c(th.subtext))
                .child(s)
        };
        let cancel =
            ui::button("sbm-cancel", t("ui.cancel"), 0).on_click(cx.listener(|this, _, w, cx| {
                this.sb_modal = None;
                this.focus_active(w, cx);
                cx.notify();
            }));
        let mut body = ui::dialog_body("sb-modal-body");
        let hdr: (IconName, gpui::Hsla, String);
        let mut foot = ui::dialog_footer(None, vec![]);
        match m {
            SbModal::ChangeIcon(target) => {
                let (icon_id, color_id) = Self::icon_of(&target);
                let kind = if matches!(target, IconTarget::Host(_)) {
                    ui::IconKind::Host
                } else {
                    ui::IconKind::Folder
                };
                let entity_name = match &target {
                    IconTarget::Host(n) => n.clone(),
                    IconTarget::Group(p) => hosttree::leaf_of(p).to_string(),
                    IconTarget::Place(i) => config::get()
                        .places
                        .get(*i)
                        .map(|p| p.name.clone())
                        .unwrap_or_default(),
                };
                let me = cx.entity().downgrade();
                let on_color = {
                    let (me, tg) = (me.clone(), target.clone());
                    move |id: String, _w: &mut Window, cx: &mut gpui::App| {
                        let _ = me.update(cx, |this, cx| {
                            this.set_icon(&tg, Some((IconField::Color, id)), cx)
                        });
                    }
                };
                let on_glyph = {
                    let (me, tg) = (me.clone(), target.clone());
                    move |id: String, _w: &mut Window, cx: &mut gpui::App| {
                        let _ = me.update(cx, |this, cx| {
                            this.set_icon(&tg, Some((IconField::Glyph, id)), cx)
                        });
                    }
                };
                hdr = (
                    IconName::Palette,
                    c(cur().accent),
                    t("icon.title").to_string(),
                );
                body = body.child(ui::icon_picker(
                    kind,
                    icon_id.as_deref(),
                    color_id.as_deref(),
                    Some(entity_name),
                    None,
                    on_color,
                    on_glyph,
                ));
                let reset = ui::button("sbm-icon-reset", t("icon.reset"), 0).on_click({
                    let tg = target.clone();
                    cx.listener(move |this, _, _w, cx| this.set_icon(&tg, None, cx))
                });
                foot = ui::dialog_footer(
                    Some(reset.into_any_element()),
                    vec![ui::button("sbm-icon-done", t("ui.done"), 1)
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.sb_modal = None;
                            this.focus_active(w, cx);
                            cx.notify();
                        }))
                        .into_any_element()],
                );
            }
            SbModal::Prompt { kind, input, icon } => {
                let head = match &kind {
                    PromptKind::NewGroup(p) if p.is_empty() => t("sb.new_group").to_string(),
                    PromptKind::NewGroup(p) => {
                        tf("sb.new_subgroup_in", &[("g", &hosttree::leaf_of(p))])
                    }
                    PromptKind::RenameHost(_)
                    | PromptKind::RenameGroup(_)
                    | PromptKind::RenamePlace(_) => t("sb.rename").to_string(),
                    PromptKind::SavePlace { .. } => t("place.name_title").to_string(),
                    PromptKind::PlacePath { .. } => t("place.path_title").to_string(),
                };
                let (ic1, ic2) = (icon.clone(), icon.clone());
                let host_kind = matches!(kind, PromptKind::RenameHost(_));
                let (k1, i1, k2, i2) = (kind.clone(), input.clone(), kind, input.clone());
                hdr = (IconName::TextCursorInput, c(cur().accent), head);
                body = body.child(
                    div()
                        .on_key_down(cx.listener(move |this, ev: &gpui::KeyDownEvent, w, cx| {
                            if ev.keystroke.key == "enter" {
                                let v = i1.read(cx).value().to_string();
                                this.prompt_ok(k1.clone(), v, ic1.clone(), w, cx);
                                cx.notify();
                            }
                        }))
                        .child(ui::text_field(&input, false)),
                );
                if let Some((ic, col)) = icon {
                    // 「图标」栏：暂存在对话框里，点「保存」时与名称一起写入
                    let me = cx.entity().downgrade();
                    let tg = if host_kind {
                        IconTarget::Host(String::new())
                    } else {
                        IconTarget::Place(0)
                    };
                    let on_color = {
                        let (me, tg) = (me.clone(), tg.clone());
                        move |id: String, _w: &mut Window, cx: &mut gpui::App| {
                            let _ = me.update(cx, |this, cx| {
                                if let Some(SbModal::Prompt { icon: Some(v), .. }) =
                                    this.sb_modal.as_mut()
                                {
                                    v.1 = store_color(&tg, &id);
                                }
                                cx.notify();
                            });
                        }
                    };
                    let on_glyph = {
                        let (me, tg) = (me.clone(), tg.clone());
                        move |id: String, _w: &mut Window, cx: &mut gpui::App| {
                            let _ = me.update(cx, |this, cx| {
                                if let Some(SbModal::Prompt { icon: Some(v), .. }) =
                                    this.sb_modal.as_mut()
                                {
                                    v.0 = store_glyph(&tg, &id);
                                }
                                cx.notify();
                            });
                        }
                    };
                    let reset = ui::button("sbm-icon-reset", t("icon.reset"), 0).on_click(
                        cx.listener(|this, _, _w, cx| {
                            if let Some(SbModal::Prompt { icon: Some(v), .. }) =
                                this.sb_modal.as_mut()
                            {
                                *v = (None, None);
                            }
                            cx.notify();
                        }),
                    );
                    body = body
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c(th.subtext))
                                .child(t("icon.field")),
                        )
                        .child(ui::icon_picker(
                            if host_kind {
                                ui::IconKind::Host
                            } else {
                                ui::IconKind::Folder
                            },
                            ic.as_deref(),
                            col.as_deref(),
                            None,
                            Some(reset.into_any_element()),
                            on_color,
                            on_glyph,
                        ));
                }
                foot = foot
                    .child(cancel)
                    .child(ui::button("sbm-ok", t("ui.save"), 1).on_click(cx.listener(
                        move |this, _, w, cx| {
                            let v = i2.read(cx).value().to_string();
                            this.prompt_ok(k2.clone(), v, ic2.clone(), w, cx);
                            cx.notify();
                        },
                    )));
            }
            SbModal::NewTab {
                spec,
                label,
                dont_ask,
            } => {
                let sp = spec.clone();
                hdr = (
                    IconName::Plus,
                    c(cur().accent),
                    tf("sb.confirm_new_tab", &[("name", &label)]),
                );
                body = body.child(
                    div()
                        .id("sbm-dontask")
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _w, cx| {
                            if let Some(SbModal::NewTab { dont_ask, .. }) = this.sb_modal.as_mut() {
                                *dont_ask = !*dont_ask;
                            }
                            cx.notify();
                        }))
                        .child(
                            div()
                                .size(px(16.))
                                .rounded(px(ui::R_SM))
                                .border_1()
                                .border_color(c(th.surface2))
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(dont_ask, |d| {
                                    d.bg(c(th.accent)).child(icon(
                                        IconName::Check,
                                        ui::IC_XS,
                                        c(th.base),
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_body()))
                                .text_color(c(th.text))
                                .child(t("sb.dont_ask_again")),
                        ),
                );
                foot = foot.child(cancel).child(
                    ui::button("sbm-open", t("sb.open_new_tab"), 1).on_click(cx.listener(
                        move |this, _, w, cx| {
                            if dont_ask {
                                let _ = config::update(|s| s.session.confirm_new_tab = false);
                            }
                            this.sb_modal = None;
                            this.new_tab(sp.clone(), w, cx);
                        },
                    )),
                );
            }
            SbModal::DeleteHost(name) => {
                hdr = (
                    IconName::Trash,
                    c(cur().error),
                    tf("sb.delete_host_title", &[("name", &name)]),
                );
                body = body.child(note(t("sb.delete_host_body").into()));
                foot = foot
                    .child(cancel)
                    .child(
                        ui::button("sbm-del", t("ui.delete"), 2).on_click(cx.listener(
                            move |this, _, _w, cx| {
                                let n = name.clone();
                                this.sb_save(
                                    "host.delete",
                                    n.clone(),
                                    |s| s.hosts.retain(|h| h.name != n),
                                    cx,
                                );
                                this.sb_modal = None;
                            },
                        )),
                    );
            }
            SbModal::DeleteGroup(path) => {
                let s = config::get();
                let n_hosts = hosttree::hosts_under(&s.hosts, &path).len();
                let n_groups = s
                    .groups
                    .iter()
                    .filter(|g| hosttree::under(&g.path, &path) && g.path != path)
                    .count();
                let (p1, p2) = (path.clone(), path.clone());
                hdr = (
                    IconName::Trash,
                    c(cur().error),
                    tf(
                        "sb.delete_group_title",
                        &[("name", &hosttree::leaf_of(&path))],
                    ),
                );
                body = body.child(note(tf(
                    "sb.delete_group_body",
                    &[("h", &n_hosts), ("g", &n_groups)],
                )));
                foot =
                    foot.child(cancel)
                        .child(ui::button("sbm-keep", t("sb.delete_keep"), 1).on_click(
                            cx.listener(move |this, _, _w, cx| {
                                let p = p1.clone();
                                this.sb_save(
                                    "hosts.group_delete",
                                    format!("group={p:?} keep_children=true"),
                                    |s| {
                                        hosttree::delete_group(
                                            &mut s.hosts,
                                            &mut s.groups,
                                            &p,
                                            true,
                                        );
                                        s.sidebar.collapsed.retain(|c| *c != p);
                                    },
                                    cx,
                                );
                                this.sb_modal = None;
                            }),
                        ))
                        .when(n_hosts + n_groups > 0, |d| {
                            d.child(ui::button("sbm-all", t("sb.delete_all"), 2).on_click(
                                cx.listener(move |this, _, _w, cx| {
                                    let p = p2.clone();
                                    this.sb_save(
                                        "hosts.group_delete",
                                        format!("group={p:?} keep_children=false"),
                                        |s| {
                                            hosttree::delete_group(
                                                &mut s.hosts,
                                                &mut s.groups,
                                                &p,
                                                false,
                                            );
                                            s.sidebar.collapsed.retain(|c| !hosttree::under(c, &p));
                                        },
                                        cx,
                                    );
                                    this.sb_modal = None;
                                }),
                            ))
                        });
            }
            SbModal::Import {
                cands,
                checked,
                group,
            } => {
                hdr = (
                    IconName::Import,
                    c(cur().accent),
                    t("sb.import").to_string(),
                );
                body = body.child(note(tf(
                    "sb.import_body",
                    &[("path", &config::get().ssh.ssh_config)],
                )));
                if cands.is_empty() {
                    body = body.child(note(t("sb.import_none").into()));
                }
                let mut lst = div()
                    .id("imp-list")
                    .max_h(px(300.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1();
                for (i, h) in cands.iter().enumerate() {
                    let on = checked[i];
                    lst = lst.child(
                        div()
                            .id(("imp", i))
                            .px_2()
                            .py(px(5.))
                            .rounded(px(ui::R_MD))
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .hover(|d| d.bg(crate::theme::hover_bg()))
                            .on_click(cx.listener(move |this, _, _w, cx| {
                                if let Some(SbModal::Import { checked, .. }) = &mut this.sb_modal {
                                    checked[i] = !checked[i];
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .size(px(14.))
                                    .rounded(px(ui::R_SM))
                                    .border_1()
                                    .border_color(c(th.overlay0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(on, |d| {
                                        d.bg(c(th.accent)).border_color(c(th.accent)).child(icon(
                                            IconName::Check,
                                            ui::IC_XS,
                                            gpui::white(),
                                        ))
                                    }),
                            )
                            .child(icon(IconName::Server, ui::IC_SM, c(th.accent)))
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .text_color(c(th.text))
                                    .child(h.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay0))
                                    .child(format!(
                                        "{}{}{}",
                                        h.user
                                            .as_ref()
                                            .map(|u| format!("{u}@"))
                                            .unwrap_or_default(),
                                        h.host,
                                        h.port.map(|p| format!(":{p}")).unwrap_or_default()
                                    )),
                            ),
                    );
                }
                let n = checked.iter().filter(|c| **c).count();
                let g2 = group.clone();
                body = body.child(lst).child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(ui::fs_body()))
                                .text_color(c(th.subtext))
                                .child(t("ui.group")),
                        )
                        .child(div().flex_1().child(ui::text_field(&group, false))),
                );
                foot = foot.child(cancel).child(
                    ui::button("sbm-import", tf("sb.import_n", &[("n", &n)]), 1).on_click(
                        cx.listener(move |this, _, _w, cx| {
                            let Some(SbModal::Import { cands, checked, .. }) =
                                this.sb_modal.clone()
                            else {
                                return;
                            };
                            let chosen: Vec<HostEntry> = cands
                                .iter()
                                .zip(&checked)
                                .filter(|(_, c)| **c)
                                .map(|(h, _)| h.clone())
                                .collect();
                            let g = g2.read(cx).value().to_string();
                            let mut added = 0;
                            this.sb_save(
                                "hosts.import",
                                format!("n={} group={g:?}", chosen.len()),
                                |s| {
                                    added = hosttree::import(&mut s.hosts, &chosen, &g);
                                },
                                cx,
                            );
                            this.toast(tf("sb.imported", &[("n", &added)]), cx);
                            this.sb_modal = None;
                        }),
                    ),
                );
            }
        }
        ui::modal(
            ui::card(480.)
                .child(ui::dialog_header(Some(hdr.0), hdr.1, hdr.2, None, None))
                .child(body)
                .child(foot),
        )
        .into_any_element()
    }
}

pub(crate) struct RowCtx {
    targets: Vec<(HostEntry, ssh_term_proto::ssh::SshTarget)>,
    open: Vec<(String, u8)>,
    selected: Option<String>,
    host_os: std::collections::HashMap<String, String>,
}

impl Root {
    /// Sidebar click (PRD 5.24): single click focuses the first tab already showing this target
    /// (opens one if none); double click opens another tab, after a confirmation unless disabled.
    pub(crate) fn sb_activate(
        &mut self,
        spec: Spec,
        label: String,
        double: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The first click of a double click already focused / opened the session; the second
        // click must not be treated as a request for another tab (that used to pop the
        // "open again?" dialog). Opening a second tab stays available from the context menu.
        if double {
            let _ = label;
            return;
        }
        // SFTP tool window: the same host tree, but a click opens the file browser
        if self.tool == crate::activity::Tool::Sftp {
            let target = match spec {
                Spec::Ssh(t) => Some(t),
                Spec::Local => None,
            };
            // the focused SFTP tab still choosing a host takes it right away; otherwise a new tab
            if let Some(t) = target.clone() {
                let sv = self
                    .tabs
                    .get(self.active)
                    .and_then(|tb| tb.focused.read(cx).sftp.clone());
                if let Some(sv) = sv {
                    if sv.update(cx, |v, cx| v.connect_free_pane(t, cx)) {
                        return;
                    }
                }
            }
            return self.open_sftp_tab(target, None, None, window, cx);
        }
        let same = |p: &Entity<crate::termview::TermView>, cx: &Context<Self>| {
            let v = p.read(cx);
            !v.embedded()
                && match (&v.spec, &spec) {
                    (Spec::Local, Spec::Local) => true,
                    (Spec::Ssh(a), Spec::Ssh(b)) => a.label() == b.label(),
                    _ => false,
                }
        };
        let hit = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| self.tab_in_active_context(t))
            .find_map(|(i, t)| {
                t.layout
                    .leaves()
                    .into_iter()
                    .find(|p| same(p, cx))
                    .map(|p| (i, p))
            });
        match hit {
            Some((i, p)) => {
                self.active = i;
                self.leave_settings();
                self.tabs[i].set_focused(p.clone());
                let fh = p.read(cx).focus.clone();
                window.focus(&fh, cx);
                cx.notify();
            }
            None => self.new_tab(spec, window, cx),
        }
    }
    /// Persist the sidebar width when it differs from the saved value.
    pub(crate) fn save_sb_width(&mut self) {
        let w = self.sb_width.round();
        if (config::get().sidebar.width - w).abs() >= 1.0 {
            let _ = config::update(|s| s.sidebar.width = w);
        }
    }
    /// Persist the AI dock width when it differs from the saved value.
    pub(crate) fn save_ai_width(&mut self) {
        let w = self.ai_width.round();
        if (config::get().sidebar.ai_width - w).abs() >= 1.0 {
            let _ = config::update(|s| s.sidebar.ai_width = w);
        }
    }
}

#[cfg(test)]
mod row_tip_tests {
    use super::row_tip;

    #[test]
    fn full_text_for_truncated_rows() {
        assert_eq!(
            row_tip("timezone", "/Users/Enigma/WorkSpace/timezone"),
            "timezone\n/Users/Enigma/WorkSpace/timezone"
        );
        assert_eq!(
            row_tip("web", "root@web.example:22"),
            "web\nroot@web.example:22"
        );
        assert_eq!(
            row_tip("place", "host · /var/log"),
            "place\nhost · /var/log"
        );
        assert_eq!(row_tip("db", "prod/db"), "db\nprod/db");
        assert_eq!(row_tip("prod", "prod"), "prod");
        assert_eq!(row_tip("Local terminal", ""), "Local terminal");
    }
}

#[cfg(test)]
mod icon_tests {
    use super::*;
    #[test]
    fn dialog_icon_apply_covers_host_group_place() {
        let mut s = config::Settings::default();
        s.hosts.push(ssh_term_proto::hosts::HostEntry {
            name: "web".into(),
            host: "h".into(),
            ..Default::default()
        });
        s.places.push(config::Place {
            name: "p".into(),
            path: "/".into(),
            ..Default::default()
        });
        let v = Some((Some("router".to_string()), Some("green".to_string())));
        apply_icon(&mut s, &IconTarget::Host("web".into()), &v);
        apply_icon(
            &mut s,
            &IconTarget::Place(0),
            &Some((Some("star".into()), None)),
        );
        // 分组没有条目时由 apply_icon 补一条
        apply_icon(
            &mut s,
            &IconTarget::Group("prod".into()),
            &Some((Some("database".into()), Some("red".into()))),
        );
        assert_eq!(
            (s.hosts[0].icon.as_deref(), s.hosts[0].icon_color.as_deref()),
            (Some("router"), Some("green"))
        );
        assert_eq!(
            (
                s.places[0].icon.as_deref(),
                s.places[0].icon_color.as_deref()
            ),
            (Some("star"), None)
        );
        let g = s.groups.iter().find(|g| g.path == "prod").unwrap();
        assert_eq!(
            (g.icon.as_deref(), g.icon_color.as_deref()),
            (Some("database"), Some("red"))
        );
        // None = 对话框没有图标栏，不改动；(None, None) = 恢复默认
        apply_icon(&mut s, &IconTarget::Host("web".into()), &None);
        assert_eq!(s.hosts[0].icon.as_deref(), Some("router"));
        apply_icon(&mut s, &IconTarget::Host("web".into()), &Some((None, None)));
        assert_eq!(
            (s.hosts[0].icon.clone(), s.hosts[0].icon_color.clone()),
            (None, None)
        );
        // 默认值与未知 id 存成 None
        assert_eq!(store_color(&IconTarget::Group("x".into()), "blue"), None);
        assert_eq!(
            store_color(&IconTarget::Group("x".into()), "red").as_deref(),
            Some("red")
        );
        assert_eq!(store_glyph(&IconTarget::Host("x".into()), "server"), None);
        assert_eq!(store_glyph(&IconTarget::Host("x".into()), "apple"), None);
        assert_eq!(
            store_glyph(&IconTarget::Group("x".into()), "star").as_deref(),
            Some("star")
        );
    }
}
