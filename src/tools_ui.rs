//! 工具模块的左侧面板（搜索、收藏、最近使用、分类）与标签页打开逻辑。
use std::collections::HashSet;
use std::sync::Arc;

use gpui::{div, prelude::*, px, AnyElement, Context, Entity, FontWeight, SharedString, Window};
use gpui_component::input::{InputEvent, InputState};
use ssh_term_proto::i18n::{self, t, tf, Lang};
use ssh_term_proto::tools::{self, ToolSpec};

use crate::ext_ui::{ExtEvent, ExtManager};
use crate::termview::Embed;
use crate::theme::{c, cur};
use crate::tools_view::{ToolEvent, ToolView};
use crate::ui::{self, IconName};
use crate::{config, Root};

const RECENT_MAX: usize = 8;

fn tr(en: &'static str, zh: &'static str) -> &'static str {
    match i18n::current() {
        Lang::ZhCn => zh,
        Lang::En => en,
    }
}

#[derive(Default)]
pub struct ToolsPanel {
    search: Option<Entity<InputState>>,
    collapsed: HashSet<String>,
    cat_filter: Option<String>,
    manage: bool,
    pub(crate) menu: Option<(String, gpui::Point<gpui::Pixels>)>,
    ext_rev: u64,
    cache_rev: u64,
    cache_lang: Option<Lang>,
    cached_tools: Arc<Vec<ToolSpec>>,
    cached_placeholders: Arc<Vec<ToolSpec>>,
}

impl ToolsPanel {
    fn invalidate(&mut self) {
        self.ext_rev = self.ext_rev.wrapping_add(1);
    }

    fn ensure_catalog(&mut self) {
        let lang = i18n::current();
        if self.cache_lang == Some(lang)
            && self.cache_rev == self.ext_rev
            && !self.cached_tools.is_empty()
        {
            return;
        }
        self.cached_tools = Arc::new(all_tools());
        self.cached_placeholders = Arc::new(ssh_term_proto::ext::placeholders(
            &ssh_term_proto::ext::installed(),
        ));
        self.cache_lang = Some(lang);
        self.cache_rev = self.ext_rev;
    }
}

/// 内置工具加上已安装扩展包里的工具。
pub fn all_tools() -> Vec<ToolSpec> {
    let mut v = tools::builtin();
    v.extend(ssh_term_proto::ext::installed_tools());
    v
}

/// 某个工具当前可用的描述（内置或已安装的扩展包）。
pub fn spec_of(id: &str) -> Option<ToolSpec> {
    all_tools().into_iter().find(|s| s.id == id)
}

impl Root {
    pub(crate) fn tools_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let search = match &self.toolsp.search {
            Some(s) => s.clone(),
            None => {
                let s = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(t("tools.ui_search"))
                        .clean_on_escape()
                });
                self._subs
                    .push(cx.subscribe_in(&s, window, |this, st, ev: &InputEvent, w, cx| {
                        match ev {
                            InputEvent::Change => cx.notify(),
                            InputEvent::PressEnter { .. } => {
                                let q = st.read(cx).value().to_string();
                                this.toolsp.ensure_catalog();
                                let active_cat = this.toolsp.cat_filter.clone();
                                let hit = this
                                    .toolsp
                                    .cached_tools
                                    .iter()
                                    .find(|sp| {
                                        active_cat.as_deref().is_none_or(|cat| sp.cat == cat)
                                            && tools::matches(sp, &q)
                                    })
                                    .map(|sp| sp.id.clone());
                                if let Some(id) = hit {
                                    this.open_tool(&id, None, w, cx);
                                }
                            }
                            _ => {}
                        }
                    }));
                self.toolsp.search = Some(s.clone());
                s
            }
        };
        self.toolsp.ensure_catalog();
        let all = self.toolsp.cached_tools.clone();
        let placeholders = self.toolsp.cached_placeholders.clone();
        let q = search.read(cx).value().to_string();
        let _extm = self.ext_manager(cx);
        if self.toolsp.manage {
            let th = cur();
            let back = ui::icon_button(
                "tools-ext-back",
                IconName::ChevronLeft,
                ui::IconBtn::Md,
                t("ext.back_to_tools"),
            )
            .on_click(cx.listener(|this, _, _w, cx| {
                this.toolsp.manage = false;
                cx.notify();
            }));
            let installed_packs: HashSet<String> = all
                .iter()
                .filter(|s| !s.pack.is_empty())
                .map(|s| s.pack.clone())
                .collect();
            let mut pack_list = div()
                .id("tools-ext")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(ui::LIST_INSET))
                .pb(px(ui::SP_2))
                .flex()
                .flex_col()
                .gap(px(ui::SP_1));
            for &(pack_id, _, tool_ids) in ssh_term_proto::ext::KNOWN {
                let installed = installed_packs.contains(pack_id);
                let m = self.extm.as_ref().map(|e| e.read(cx));
                let prog = m.and_then(|m| m.progress(pack_id));
                let busy = m.is_some_and(|m| m.busy(pack_id));
                let name = ssh_term_proto::ext::pack_name(pack_id);
                let pack_s = pack_id.to_string();
                let status_el: AnyElement = if installed {
                    ui::tag(
                        tr("Installed", "已安装"),
                        c(th.success),
                    )
                    .into_any_element()
                } else {
                    let lbl = match prog {
                        Some(p) => format!("{:.0}%", p * 100.),
                        None if busy => t("ext.preparing").to_string(),
                        None => t("ext.download").to_string(),
                    };
                    ui::button_sm(SharedString::from(format!("te-dl-{pack_id}")), lbl, 4)
                        .on_click(cx.listener(move |this, _, _w, cx| {
                            if let Some(e) = this.extm.clone() {
                                e.update(cx, |m, cx| m.install(&pack_s, cx));
                            }
                        }))
                        .into_any_element()
                };
                pack_list = pack_list.child(
                    div()
                        .id(SharedString::from(format!("te-pack-{pack_id}")))
                        .px(px(ui::ROW_PX))
                        .py(px(6.))
                        .rounded(px(ui::R_MD))
                        .border_1()
                        .border_color(crate::theme::divider())
                        .flex()
                        .items_center()
                        .gap(px(ui::SP_2))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(ui::row_title(name))
                                .child(ui::row_meta(format!(
                                    "{} {}",
                                    tool_ids.len(),
                                    tr("tools", "个工具")
                                ))),
                        )
                        .child(status_el),
                );
            }
            return div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(ui::panel_header(
                    t("ext.title"),
                    None,
                    None,
                    vec![back.into_any_element()],
                ))
                .child(
                    div()
                        .px(px(ui::LIST_INSET))
                        .pb(px(ui::SP_2))
                        .flex_shrink_0()
                        .child(
                            ui::button(
                                "tools-ext-open-settings",
                                tr("Manage All Extensions", "管理全部扩展"),
                                1,
                            )
                            .w_full()
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.toolsp.manage = false;
                                this.open_settings(crate::settings_view::Cat::Extensions, w, cx);
                            })),
                        ),
                )
                .child(pack_list)
                .into_any_element();
        }
        let s = config::get();
        let favs = s.sidebar.tools_fav.clone();
        let recent = s.sidebar.tools_recent.clone();
        let open_ids: HashSet<String> = self
            .tabs
            .iter()
            .flat_map(|tab| tab.layout.leaves())
            .filter_map(|leaf| match &leaf.read(cx).embed {
                Some(Embed::Tool(v)) => Some(v.read(cx).spec.id.clone()),
                _ => None,
            })
            .collect();
        let active_id: Option<String> = if self.settings_active() {
            None
        } else {
            self.tabs
                .get(self.active)
                .and_then(|tab| match &tab.focused.read(cx).embed {
                    Some(Embed::Tool(v)) => Some(v.read(cx).spec.id.clone()),
                    _ => None,
                })
        };
        let row = |this: &mut Self,
                   key: String,
                   sp: &ToolSpec,
                   fav: bool,
                   cx: &mut Context<Self>|
         -> AnyElement {
            let th = cur();
            let id = sp.id.clone();
            let id2 = sp.id.clone();
            let id_rm = sp.id.clone();
            let is_active = active_id.as_deref() == Some(sp.id.as_str());
            let is_open = open_ids.contains(&sp.id);
            let _ = this;
            let gid = SharedString::from(format!("tr-{key}"));
            ui::list_row(SharedString::from(key), 0, is_active)
                .group(gid.clone())
                .tooltip(crate::ui::tip(sp.desc.clone()))
                .on_click(cx.listener(move |this, _, w, cx| this.open_tool(&id, None, w, cx)))
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |this, ev: &gpui::MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        this.toolsp.menu = Some((id_rm.clone(), ev.position));
                        cx.notify();
                    }),
                )
                .child(ui::icon(
                    ui::tool_icon(sp),
                    ui::IC_MD,
                    c(if is_active {
                        th.accent
                    } else if is_open {
                        th.text
                    } else {
                        th.overlay1
                    }),
                ))
                .child(ui::row_title(sp.name.clone()).when(is_active, |d| {
                    d.font_weight(FontWeight::MEDIUM).text_color(c(th.accent))
                }))
                .child(div().flex_1())
                .when(is_open && !is_active, |d| {
                    d.child(
                        div()
                            .size(px(5.))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(c(th.accent).opacity(0.65)),
                    )
                })
                .child(
                    ui::row_actions(gid)
                        .when(fav || is_active, |d| d.visible())
                        .child(
                            ui::icon_button_state(
                                SharedString::from(format!("fav-{}", sp.id)),
                                if fav {
                                    IconName::Star
                                } else {
                                    IconName::StarOff
                                },
                                ui::IconBtn::Sm,
                                if fav {
                                    t("tools.ui_fav_remove")
                                } else {
                                    t("tools.ui_fav_add")
                                },
                                fav,
                                false,
                            )
                            .on_click(cx.listener(
                                move |this, _, _w, cx| {
                                    cx.stop_propagation();
                                    this.toggle_tool_fav(&id2, cx);
                                },
                            )),
                        ),
                )
                .into_any_element()
        };
        let ghost =
            |this: &Self, key: String, sp: &ToolSpec, cx: &mut Context<Self>| -> AnyElement {
                let pack = sp.pack.clone();
                let m = this.extm.as_ref().map(|e| e.read(cx));
                let prog = m.and_then(|m| m.progress(&pack));
                let busy = m.is_some_and(|m| m.busy(&pack));
                let tip = tf(
                    "ext.needs_pack",
                    &[("p", &ssh_term_proto::ext::pack_name(&pack))],
                );
                let label = match prog {
                    Some(p) => format!("{:.0}%", p * 100.),
                    None if busy => t("ext.preparing").to_string(),
                    None => t("ext.download").to_string(),
                };
                // 未安装的扩展工具：只读行，文字用提示色，右侧是下载按钮
                div()
                    .id(SharedString::from(key))
                    .min_h(px(ui::row_h()))
                    .mx(px(ui::LIST_INSET))
                    .pl(px(ui::ROW_PX))
                    .pr(px(4.))
                    .rounded(px(ui::R_MD))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .tooltip(crate::ui::tip(tip.clone()))
                    .child(ui::icon(ui::tool_icon(sp), ui::IC_MD, c(cur().overlay1)))
                    .child(ui::row_title(sp.name.clone()).text_color(c(cur().overlay1)))
                    .child(div().flex_1())
                    .child(
                        ui::button_sm(
                            SharedString::from(format!("dl-{}-{}", sp.pack, sp.id)),
                            label,
                            3,
                        )
                        .on_click(cx.listener(move |this, _, _w, cx| {
                            cx.stop_propagation();
                            if let Some(e) = this.extm.clone() {
                                e.update(cx, |m, cx| m.install(&pack, cx));
                            }
                        })),
                    )
                    .into_any_element()
            };
        let head = |label: String,
                    key: String,
                    count: Option<usize>,
                    collapsed: bool,
                    cx: &mut Context<Self>| {
            let k = key.clone();
            ui::section_header(
                SharedString::from(format!("th-{key}")),
                label,
                count,
                Some(collapsed),
            )
            .mt(px(ui::SP_1))
            .on_click(cx.listener(move |this, _, _w, cx| {
                if !this.toolsp.collapsed.remove(&k) {
                    this.toolsp.collapsed.insert(k.clone());
                }
                cx.notify();
            }))
        };
        let mut list = div()
            .id("tools-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .pb(px(ui::SP_2));
        let active_cat = self.toolsp.cat_filter.clone();
        if !q.trim().is_empty() {
            let hits: Vec<&ToolSpec> = all
                .iter()
                .filter(|s| {
                    active_cat.as_deref().is_none_or(|c| s.cat == c) && tools::matches(s, &q)
                })
                .collect();
            let ghost_hits: Vec<&ToolSpec> = placeholders
                .iter()
                .filter(|s| {
                    active_cat.as_deref().is_none_or(|c| s.cat == c) && tools::matches(s, &q)
                })
                .collect();
            if hits.is_empty() && ghost_hits.is_empty() {
                list = list.child(ui::empty_state(
                    IconName::Search,
                    t("tools.ui_no_match"),
                    None,
                    vec![],
                    false,
                ));
            }
            for sp in hits {
                let f = favs.contains(&sp.id);
                list = list.child(row(self, format!("q-{}", sp.id), sp, f, cx));
            }
            for sp in ghost_hits {
                list = list.child(ghost(self, format!("qg-{}", sp.id), sp, cx));
            }
        } else {
            if active_cat.is_none() {
                let sections: [(&str, Vec<String>); 2] = [
                    ("fav", favs.clone()),
                    (
                        "recent",
                        recent
                            .iter()
                            .filter(|r| !favs.contains(r))
                            .cloned()
                            .collect(),
                    ),
                ];
                for (key, ids) in sections {
                    let items: Vec<&ToolSpec> = ids
                        .iter()
                        .filter_map(|i| all.iter().find(|s| &s.id == i))
                        .collect();
                    if items.is_empty() {
                        continue;
                    }
                    let collapsed = self.toolsp.collapsed.contains(key);
                    list = list.child(head(
                        if key == "fav" {
                            t("tools.ui_fav")
                        } else {
                            t("tools.ui_recent")
                        }
                        .to_string(),
                        key.to_string(),
                        Some(items.len()),
                        collapsed,
                        cx,
                    ));
                    if !collapsed {
                        for sp in items {
                            let f = favs.contains(&sp.id);
                            list = list.child(row(self, format!("{key}-{}", sp.id), sp, f, cx));
                        }
                    }
                }
            }
            for (cat, _) in tools::CATEGORIES {
                if active_cat.as_deref().is_some_and(|c| c != *cat) {
                    continue;
                }
                let items: Vec<&ToolSpec> = all.iter().filter(|s| s.cat == *cat).collect();
                let ghosts: Vec<&ToolSpec> =
                    placeholders.iter().filter(|s| s.cat == *cat).collect();
                if items.is_empty() && ghosts.is_empty() {
                    continue;
                }
                let collapsed = active_cat.is_none() && self.toolsp.collapsed.contains(*cat);
                list = list.child(head(
                    tools::cat_label(cat).to_string(),
                    cat.to_string(),
                    Some(items.len() + ghosts.len()),
                    collapsed,
                    cx,
                ));
                if !collapsed {
                    for sp in items {
                        let f = favs.contains(&sp.id);
                        list = list.child(row(self, format!("c-{}", sp.id), sp, f, cx));
                    }
                    for sp in ghosts {
                        list = list.child(ghost(self, format!("cg-{}", sp.id), sp, cx));
                    }
                }
            }
        }
        let mut chips = div()
            .id("tools-cat-chips")
            .px(px(ui::LIST_INSET))
            .pb(px(ui::SP_2))
            .flex_shrink_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(ui::SP_1))
            .child(
                ui::chip("tc-all", t("ux.cat_all").to_string(), active_cat.is_none())
                    .h(px(22.))
                    .px(px(7.))
                    .on_click(cx.listener(|this, _, _w, cx| {
                        this.toolsp.cat_filter = None;
                        cx.notify();
                    })),
            );
        for &(cat, _) in tools::CATEGORIES {
            let has_any =
                all.iter().any(|s| s.cat == cat) || placeholders.iter().any(|s| s.cat == cat);
            if !has_any {
                continue;
            }
            let c_id = cat.to_string();
            let on = active_cat.as_deref() == Some(cat);
            chips = chips.child(
                ui::chip(
                    SharedString::from(format!("tc-{cat}")),
                    tools::cat_label(cat),
                    on,
                )
                .h(px(22.))
                .px(px(7.))
                .on_click(cx.listener(move |this, _, _w, cx| {
                    this.toolsp.cat_filter = if this.toolsp.cat_filter.as_deref() == Some(c_id.as_str())
                    {
                        None
                    } else {
                        Some(c_id.clone())
                    };
                    cx.notify();
                })),
            );
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(ui::panel_header(
                t("tool.tools"),
                None,
                None,
                vec![
                    ui::icon_button(
                        "tools-collapse-all",
                        IconName::ChevronsDownUp,
                        ui::IconBtn::Md,
                        t("ux.collapse_all"),
                    )
                    .on_click(cx.listener(|this, _, _w, cx| {
                        let cats: Vec<String> =
                            tools::CATEGORIES.iter().map(|(c, _)| (*c).into()).collect();
                        if cats.iter().all(|c| this.toolsp.collapsed.contains(c)) {
                            this.toolsp.collapsed.clear();
                        } else {
                            this.toolsp.collapsed.extend(cats);
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
                    ui::icon_button(
                        "tools-ext-open",
                        IconName::Puzzle,
                        ui::IconBtn::Md,
                        t("ext.title"),
                    )
                    .on_click(cx.listener(|this, _, _w, cx| {
                        this.toolsp.manage = true;
                        cx.notify();
                    }))
                    .into_any_element(),
                ],
            ))
            .child(
                ui::field_row()
                    .pb(px(ui::SP_2))
                    .child(ui::search_field(&search, false)),
            )
            .child(chips)
            .child(list)
            .into_any_element()
    }

    /// 扩展管理实体（工具面板与设置页共用）。
    pub(crate) fn ext_manager(&mut self, cx: &mut Context<Self>) -> Entity<ExtManager> {
        if let Some(e) = &self.extm {
            return e.clone();
        }
        let e = cx.new(ExtManager::new);
        self._subs.push(cx.subscribe(&e, |this, _, ev: &ExtEvent, cx| match ev {
            ExtEvent::Changed => {
                this.toolsp.invalidate();
                cx.notify();
            }
            ExtEvent::Toast(kind, msg) => this.toast_kind(*kind, msg.clone(), cx),
        }));
        self.extm = Some(e.clone());
        e
    }

    fn toggle_tool_fav(&mut self, id: &str, cx: &mut Context<Self>) {
        let id = id.to_string();
        let _ = config::update(|s| {
            let f = &mut s.sidebar.tools_fav;
            if let Some(i) = f.iter().position(|x| *x == id) {
                f.remove(i);
            } else {
                f.push(id.clone());
            }
        });
        cx.notify();
    }

    /// 打开（或切换到）某个工具的标签页；`preset` 放进第一个输入框。
    pub(crate) fn open_tool(
        &mut self,
        id: &str,
        preset: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = config::update(|s| {
            let r = &mut s.sidebar.tools_recent;
            r.retain(|x| x != id);
            r.insert(0, id.to_string());
            r.truncate(RECENT_MAX);
        });
        let existing = self.tabs.iter().enumerate().find_map(|(i, tab)| {
            tab.layout.leaves().into_iter().find_map(|leaf| {
                matches!(&leaf.read(cx).embed, Some(Embed::Tool(v)) if v.read(cx).spec.id == id)
                    .then_some((i, leaf))
            })
        });
        if let Some((i, leaf)) = existing {
            self.active = i;
            self.tabs[i].set_focused(leaf.clone());
            self.leave_settings();
            if let (Some(p), Some(Embed::Tool(v))) = (preset, leaf.read(cx).embed.clone()) {
                v.update(cx, |v, cx| v.preset(p, window, cx));
            }
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        self.toolsp.ensure_catalog();
        let spec = self
            .toolsp
            .cached_tools
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .or_else(|| spec_of(id));
        let Some(spec) = spec else { return };
        let rt = self.rt.handle().clone();
        let hist = self.tool_hist.entry(id.to_string()).or_default().clone();
        let initial_body_w = {
            let cw = self.center_w.get();
            if cw > 1.0 {
                (cw - 2.0 * crate::card_layout::CARD_PAD).max(0.0)
            } else {
                (f32::from(window.viewport_size().width) - 320.0).max(0.0)
            }
        };
        let v = cx.new(|cx| ToolView::new(spec, rt, hist, initial_body_w, window, cx));
        self._subs.push(cx.subscribe_in(
            &v,
            window,
            |this: &mut Self, _, ev: &ToolEvent, w, cx| match ev {
                ToolEvent::SendToTerminal(s) => this.send_to_terminal(s.clone(), w, cx),
            },
        ));
        if let Some(p) = preset {
            v.update(cx, |v, cx| v.preset(p, window, cx));
        }
        let pane = self.embed_pane(Embed::Tool(v), window, cx);
        self.push_pane(pane, window, cx);
    }

    /// 关闭所有匹配该工具 ID 的已打开窗格/标签页。
    pub(crate) fn close_tool(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let targets: Vec<Entity<crate::termview::TermView>> = self
            .tabs
            .iter()
            .flat_map(|tab| tab.layout.leaves())
            .filter(|leaf| {
                matches!(&leaf.read(cx).embed, Some(Embed::Tool(v)) if v.read(cx).spec.id == id)
            })
            .collect();
        for leaf in targets {
            self.close_pane_entity(&leaf, window, cx);
        }
    }

    /// 关闭除 `keep_id` 以外的所有已打开工具窗格/标签页。
    pub(crate) fn close_other_tools(
        &mut self,
        keep_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets: Vec<Entity<crate::termview::TermView>> = self
            .tabs
            .iter()
            .flat_map(|tab| tab.layout.leaves())
            .filter(|leaf| match &leaf.read(cx).embed {
                Some(Embed::Tool(v)) => keep_id.is_none_or(|k| v.read(cx).spec.id != k),
                _ => false,
            })
            .collect();
        for leaf in targets {
            self.close_pane_entity(&leaf, window, cx);
        }
    }

    /// 工具栏行右键上下文菜单（打开、收藏、关闭/关闭其他/关闭全部）。
    pub(crate) fn render_tools_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (tool_id, pos) = self.toolsp.menu.clone()?;
        let s = config::get();
        let is_fav = s.sidebar.tools_fav.iter().any(|x| x == &tool_id);
        let open_ids: HashSet<String> = self
            .tabs
            .iter()
            .flat_map(|tab| tab.layout.leaves())
            .filter_map(|leaf| match &leaf.read(cx).embed {
                Some(Embed::Tool(v)) => Some(v.read(cx).spec.id.clone()),
                _ => None,
            })
            .collect();
        let is_open = open_ids.contains(&tool_id);
        let open_count = open_ids.len();
        let has_others = open_ids.iter().any(|x| x != &tool_id);

        let id_open = tool_id.clone();
        let id_fav = tool_id.clone();
        let id_close = tool_id.clone();
        let id_others = tool_id.clone();

        let mut menu = ui::popover()
            .id("tools-ctx-menu")
            .occlude()
            .min_w(px(164.))
            .p(px(5.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                ui::menu_item(
                    "tm-open",
                    Some(IconName::Play),
                    if is_open {
                        t("tools.ui_focus")
                    } else {
                        t("tools.ui_open")
                    },
                    true,
                    false,
                )
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.toolsp.menu = None;
                    this.open_tool(&id_open, None, w, cx);
                })),
            )
            .child(
                ui::menu_item(
                    "tm-fav",
                    Some(if is_fav {
                        IconName::StarOff
                    } else {
                        IconName::Star
                    }),
                    if is_fav {
                        t("tools.ui_fav_remove")
                    } else {
                        t("tools.ui_fav_add")
                    },
                    true,
                    false,
                )
                .on_click(cx.listener(move |this, _, _w, cx| {
                    this.toolsp.menu = None;
                    this.toggle_tool_fav(&id_fav, cx);
                })),
            );

        if is_open || has_others {
            menu = menu.child(ui::menu_sep());
        }
        if is_open {
            menu = menu.child(
                ui::menu_item("tm-close", Some(IconName::X), t("tab.close"), true, false)
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.toolsp.menu = None;
                        this.close_tool(&id_close, w, cx);
                    })),
            );
        }
        if has_others {
            menu = menu.child(
                ui::menu_item(
                    "tm-close-others",
                    Some(IconName::X),
                    t("tab.close_others"),
                    true,
                    false,
                )
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.toolsp.menu = None;
                    this.close_other_tools(Some(&id_others), w, cx);
                })),
            );
        }
        if open_count > 1 {
            menu = menu.child(
                ui::menu_item(
                    "tm-close-all",
                    Some(IconName::Trash),
                    t("tools.ui_close_all"),
                    true,
                    true,
                )
                .on_click(cx.listener(|this, _, w, cx| {
                    this.toolsp.menu = None;
                    this.close_other_tools(None, w, cx);
                })),
            );
        }

        Some(
            div()
                .id("tools-menu-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.toolsp.menu = None;
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        this.toolsp.menu = None;
                        cx.notify();
                    }),
                )
                .child(
                    gpui::deferred(
                        gpui::anchored()
                            .anchor(gpui::Anchor::TopLeft)
                            .position(pos)
                            .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                            .child(crate::chrome::pop_in("tools-menu-anim", menu)),
                    )
                    .with_priority(4),
                )
                .into_any_element(),
        )
    }

    /// 把文本填入最近使用的终端输入行（不回车执行；多行合并为一行）。
    pub(crate) fn send_to_terminal(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let line = text
            .trim()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if line.is_empty() {
            return;
        }
        let last = self.ws_last.get("hosts").copied();
        let is_term = |p: &Entity<crate::termview::TermView>, cx: &gpui::App| {
            let v = p.read(cx);
            !v.embedded() && v.session.is_some()
        };
        let mut pick = None;
        for (i, tab) in self.tabs.iter().enumerate() {
            for p in tab.layout.leaves() {
                if !is_term(&p, cx) {
                    continue;
                }
                if Some(tab.layout.leaves()[0].entity_id()) == last || pick.is_none() {
                    pick = Some((i, p.clone()));
                }
            }
        }
        let Some((i, pane)) = pick else {
            self.toast(t("tools.ui_no_terminal").to_string(), cx);
            return;
        };
        pane.update(cx, |v, cx| {
            v.insert_text(&line);
            cx.notify();
        });
        self.active = i;
        self.leave_settings();
        self.focus_active(window, cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_has_a_bundled_icon() {
        let mut ids: Vec<String> = tools::builtin().into_iter().map(|s| s.id).collect();
        for (_, _, ts) in ssh_term_proto::ext::KNOWN {
            ids.extend(ts.iter().map(|t| t.to_string()));
        }
        for id in ids {
            let n = tools::icon_of(&id);
            assert!(!n.is_empty(), "工具 {id} 没有图标");
            assert!(
                ui::icon_by_name(n).is_some(),
                "工具 {id} 的图标 {n} 不在内置图标里"
            );
        }
        assert!(ui::icon_by_name(tools::ICON_FALLBACK).is_some());
    }
}
