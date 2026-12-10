//! Right-dock "Session History" archive for the Agent module (`agent-hist-dock`).
//!
//! Pairs with the left live-session navigator:
//! - Left = active working set (replaces top tabs).
//! - Right = searchable, time-bucketed session archive with current-project scope,
//!   continuation-chain collapsing, click-to-preview details, and one-click / split resume.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{Local, TimeZone};
use gpui::{
    div, prelude::*, px, AnyElement, App, ClipboardItem, Context, FontWeight, KeyDownEvent,
    SharedString, Window,
};
use gpui_component::input::{InputEvent, InputState};
use ssh_term_proto::agent;
use ssh_term_proto::agent_history::{self, SessionMeta};
use ssh_term_proto::i18n::{t, tf};

use crate::activity::Tool;
use crate::agent_ui::{
    abbreviate_home, agent_badge_color, agent_mark_tile, archive_key, render_ctx_bar,
    render_select_checkbox, reveal_in_file_manager, AgentMenuTarget, SelectCheckState,
};
use crate::theme::{c, cur};
use crate::ui::{self, icon, IconName};
use crate::{Root, ToastKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TimeBucket {
    Today,
    Yesterday,
    ThisWeek,
    Earlier,
}

impl TimeBucket {
    const ALL: [Self; 4] = [Self::Today, Self::Yesterday, Self::ThisWeek, Self::Earlier];

    fn label(self) -> &'static str {
        match self {
            Self::Today => t("ag.bucket_today"),
            Self::Yesterday => t("ag.bucket_yesterday"),
            Self::ThisWeek => t("ag.bucket_week"),
            Self::Earlier => t("ag.bucket_earlier"),
        }
    }
}

/// Start of today in local timezone as unix seconds.
fn local_today_start_secs(now_secs: i64) -> i64 {
    let dt = Local
        .timestamp_opt(now_secs, 0)
        .single()
        .unwrap_or_else(Local::now);
    let naive_midnight = dt
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("valid midnight");
    Local
        .from_local_datetime(&naive_midnight)
        .earliest()
        .map(|d| d.timestamp())
        .unwrap_or(now_secs - (now_secs.rem_euclid(86_400)))
}

/// Classify a session timestamp into Today / Yesterday / ThisWeek / Earlier relative to `today_start`.
pub(crate) fn time_bucket_for(updated_secs: i64, today_start: i64) -> TimeBucket {
    const DAY: i64 = 86_400;
    if updated_secs >= today_start {
        TimeBucket::Today
    } else if updated_secs >= today_start - DAY {
        TimeBucket::Yesterday
    } else if updated_secs >= today_start - 6 * DAY {
        TimeBucket::ThisWeek
    } else {
        TimeBucket::Earlier
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CollapsedSession {
    pub meta: SessionMeta,
    pub chain_len: usize,
    pub chain_members: Vec<SessionMeta>,
}

/// Collapse `continued_in` chains so multi-part continuations appear once under their latest segment
/// with `chain_len` indicating how many segments were folded together.
pub(crate) fn collapse_continuation_chains(sessions: &[SessionMeta]) -> Vec<CollapsedSession> {
    if sessions.is_empty() {
        return Vec::new();
    }
    let idx_by_id: HashMap<&str, usize> = sessions
        .iter()
        .enumerate()
        .map(|(i, m)| (m.id.as_str(), i))
        .collect();

    // Map each session index to the terminal successor index present in `sessions`.
    let mut root_of: Vec<usize> = Vec::with_capacity(sessions.len());
    let mut members_by_root: Vec<Vec<SessionMeta>> = vec![Vec::new(); sessions.len()];
    for i in 0..sessions.len() {
        let mut cur_i = i;
        let mut hops = 0usize;
        let mut seen: HashSet<usize> = HashSet::new();
        seen.insert(cur_i);
        while let Some(next_id) = sessions[cur_i].continued_in.as_deref() {
            let Some(&next_i) = idx_by_id.get(next_id) else {
                break;
            };
            if !seen.insert(next_i) || hops > 32 {
                break;
            }
            cur_i = next_i;
            hops += 1;
        }
        root_of.push(cur_i);
        members_by_root[cur_i].push(sessions[i].clone());
    }

    let mut out: Vec<CollapsedSession> = Vec::new();
    for (i, m) in sessions.iter().enumerate() {
        if root_of[i] == i {
            let members = std::mem::take(&mut members_by_root[i]);
            let chain_len = members.len().max(1);
            out.push(CollapsedSession {
                meta: m.clone(),
                chain_len,
                chain_members: members,
            });
        }
    }
    out.sort_by(|a, b| {
        b.meta
            .updated
            .cmp(&a.meta.updated)
            .then_with(|| a.meta.id.cmp(&b.meta.id))
    });
    out
}

fn truncate_snippet(text: &str, max_chars: usize) -> String {
    let single: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

impl Root {
    /// Resolve the active Agent session's project name for default "This Project" scoping.
    fn active_agent_project_name(&self, cx: &App) -> Option<String> {
        if !self.active_in_ws(cx) {
            return None;
        }
        let tab = self
            .tabs
            .get(self.active)
            .filter(|t| Self::tab_module(t, cx) == Tool::Agents)?;
        let v = tab.focused.read(cx);
        if let Some(sid) = v.agent_session_id.as_deref() {
            if let Some(m) = self.agent_hub.sessions.iter().find(|m| m.id == sid) {
                if !m.project.trim().is_empty() {
                    return Some(m.project.clone());
                }
            }
        }
        let dir = v
            .shell_cwd()
            .or_else(|| {
                tab.task
                    .as_ref()
                    .map(|t| t.repo.display().to_string())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| v.initial_cwd.clone())?;
        let name = agent_history::resolve_project_name_for_dir(&dir);
        (!name.trim().is_empty()).then_some(name)
    }

    /// Right-hand dock card: searchable, time-bucketed Agent Session History archive.
    pub(crate) fn agent_history_dock(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(rc) = self.active_context.remote().cloned() {
            return self.render_remote_agent_history_dock(rc, window, cx);
        }
        self.ensure_agent_hub_started(cx);
        let th = cur();

        if self.agent_hub.hist_search.is_none() {
            let inp = cx.new(|cx| InputState::new(window, cx).placeholder(t("ag.history_search")));
            self._subs.push(cx.subscribe_in(
                &inp,
                window,
                |this, _, ev: &InputEvent, _w, cx| match ev {
                    InputEvent::Change => {
                        this.agent_hub.hist_selected_idx = 0;
                        this.agent_hub.hist_kbd_active = false;
                        cx.notify();
                    }
                    _ => {}
                },
            ));
            self.agent_hub.hist_search = Some(inp);
        }
        let search_inp = self.agent_hub.hist_search.clone().unwrap();
        let query = search_inp.read(cx).value().trim().to_lowercase();

        // Detect which sessions are currently open in live Agent panes
        let live_rows = self.collect_running_agent_rows(cx);
        let open_sids: HashSet<String> = live_rows
            .iter()
            .filter_map(|r| r.session_id.clone())
            .collect();

        // Collapse continuation chains first so counts & rows reflect distinct conversations
        let collapsed_all = collapse_continuation_chains(&self.agent_hub.sessions);
        let current_proj = self.active_agent_project_name(cx);
        let effective_scope_all = self.agent_hub.hist_scope_all || current_proj.is_none();

        // Scope-filtered pool (used to calculate archived count and agent filter pills)
        let scoped: Vec<&CollapsedSession> = collapsed_all
            .iter()
            .filter(|cs| {
                if effective_scope_all {
                    true
                } else {
                    current_proj
                        .as_deref()
                        .is_none_or(|p| cs.meta.project.eq_ignore_ascii_case(p))
                }
            })
            .collect();

        let archived_in_scope = scoped
            .iter()
            .filter(|cs| self.is_meta_archived(&cs.meta))
            .count();

        let mut agent_counts: HashMap<String, usize> = HashMap::new();
        for cs in &scoped {
            if !self.agent_hub.hist_include_archived && self.is_meta_archived(&cs.meta) {
                continue;
            }
            *agent_counts.entry(cs.meta.agent.clone()).or_insert(0) += 1;
        }
        let mut agents_sorted: Vec<(String, usize)> = agent_counts.into_iter().collect();
        agents_sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let agent_filter = self.agent_hub.hist_agent_filter.clone();
        let include_archived = self.agent_hub.hist_include_archived;

        let filtered: Vec<CollapsedSession> = scoped
            .into_iter()
            .filter(|cs| {
                if !include_archived && self.is_meta_archived(&cs.meta) {
                    return false;
                }
                if agent_filter != "all" && cs.meta.agent != agent_filter {
                    return false;
                }
                if !query.is_empty() && !cs.meta.matches_query(&query) {
                    return false;
                }
                true
            })
            .cloned()
            .collect();

        let visible_total = filtered.len();
        let now_secs = agent_history::now_unix_secs();
        let today_start = local_today_start_secs(now_secs);

        // Partition into Today / Yesterday / ThisWeek / Earlier
        let mut buckets: HashMap<TimeBucket, Vec<CollapsedSession>> = HashMap::new();
        for item in filtered {
            let b = time_bucket_for(item.meta.updated, today_start);
            buckets.entry(b).or_default().push(item);
        }
        let has_newer_buckets = [TimeBucket::Today, TimeBucket::Yesterday, TimeBucket::ThisWeek]
            .iter()
            .any(|b| buckets.get(b).is_some_and(|v| !v.is_empty()));
        let earlier_collapsed =
            has_newer_buckets && query.is_empty() && !self.agent_hub.hist_earlier_expanded;
        let select_mode = self.agent_hub.select_mode;

        // Collect navigable items for keyboard Up/Down/Enter and ordered selectable keys
        let mut nav_metas: Vec<SessionMeta> = Vec::new();
        let mut ordered_visible_keys: Vec<String> = Vec::new();
        for b in TimeBucket::ALL {
            if b == TimeBucket::Earlier && earlier_collapsed {
                continue;
            }
            if let Some(items) = buckets.get(&b) {
                for cs in items {
                    nav_metas.push(cs.meta.clone());
                    let is_open = open_sids.contains(&cs.meta.id)
                        || cs.chain_members.iter().any(|m| open_sids.contains(&m.id));
                    if !is_open {
                        ordered_visible_keys.push(archive_key(&cs.meta.agent, &cs.meta.id));
                    }
                }
            }
        }
        let ordered_visible_keys = Arc::new(ordered_visible_keys);
        let nav_total = nav_metas.len();
        if self.agent_hub.hist_selected_idx >= nav_total.max(1) {
            self.agent_hub.hist_selected_idx = nav_total.saturating_sub(1);
        }

        // Controls: search + scope segmented toggle + archive chip + optional agent pills
        let mut controls = div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(ui::SP_2))
            .pb(px(ui::SP_2))
            .border_b_1()
            .border_color(crate::theme::divider())
            .child(ui::field_row().child(ui::search_field(&search_inp, false)));

        // Scope row: [This Project | All Projects] + [Archived (N)]
        let scope_options = vec![
            ("project".to_string(), t("ag.scope_project").to_string()),
            ("all".to_string(), t("ag.scope_all").to_string()),
        ];
        let cur_scope = if effective_scope_all { "all" } else { "project" };
        let root_weak_scope = cx.entity().downgrade();
        let mut scope_row = div()
            .px(px(ui::LIST_INSET))
            .flex()
            .items_center()
            .gap(px(ui::SP_1));
        if current_proj.is_some() {
            scope_row = scope_row.child(div().flex_1().min_w_0().child(ui::segmented_fill(
                "ag-hist-scope",
                &scope_options,
                cur_scope,
                move |val, _w, cx| {
                    let _ = root_weak_scope.update(cx, |this, cx| {
                        this.agent_hub.hist_scope_all = val == "all";
                        this.agent_hub.hist_selected_idx = 0;
                        cx.notify();
                    });
                },
            )));
        } else {
            scope_row = scope_row.child(
                div()
                    .flex_1()
                    .px(px(ui::ROW_PX))
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(t("ag.scope_all")),
            );
        }
        if archived_in_scope > 0 || include_archived {
            let arch_lbl = if archived_in_scope > 0 {
                format!("{} ({})", t("ag.include_archived"), archived_in_scope)
            } else {
                t("ag.include_archived").to_string()
            };
            scope_row = scope_row.child(
                ui::chip("ag-hist-arch-chip", arch_lbl, include_archived).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.agent_hub.hist_include_archived =
                            !this.agent_hub.hist_include_archived;
                        this.agent_hub.hist_selected_idx = 0;
                        cx.notify();
                    },
                )),
            );
        }
        controls = controls.child(scope_row);

        // Agent filter chips (only shown when >= 2 providers exist or a filter is active)
        if agents_sorted.len() >= 2 || agent_filter != "all" {
            let mut pills = div()
                .id("ag-hist-agents")
                .px(px(ui::LIST_INSET))
                .flex()
                .items_center()
                .gap(px(ui::SP_1))
                .overflow_x_scroll();
            pills = pills.child(
                ui::chip("ag-hist-ag-all", t("ag.filter_all"), agent_filter == "all").on_click(
                    cx.listener(|this, _, _, cx| {
                        this.agent_hub.hist_agent_filter = "all".into();
                        this.agent_hub.hist_selected_idx = 0;
                        cx.notify();
                    }),
                ),
            );
            for (idx, (aid, _cnt)) in agents_sorted.iter().enumerate() {
                let on = agent_filter == *aid;
                let aid_click = aid.clone();
                pills = pills.child(
                    ui::chip(("ag-hist-ag", idx), agent::display_name(aid), on).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.agent_hub.hist_agent_filter = aid_click.clone();
                            this.agent_hub.hist_selected_idx = 0;
                            cx.notify();
                        }),
                    ),
                );
            }
            controls = controls.child(pills);
        }

        // Scrollable time-bucketed session list
        let mut list = div()
            .id("ag-hist-dock-scroll")
            .track_scroll(&self.agent_hub.hist_scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .py(px(ui::SP_1));

        if self.agent_hub.scanning && self.agent_hub.sessions.is_empty() {
            list = list.child(ui::skeleton_rows(6));
        } else if visible_total == 0 {
            let msg = if self.agent_hub.sessions.is_empty() {
                t("ag.empty_history")
            } else {
                t("ag.empty_match")
            };
            let mut empty_acts = Vec::new();
            if !effective_scope_all && !self.agent_hub.sessions.is_empty() {
                empty_acts.push(
                    ui::button_sm("ag-hist-show-all", t("ag.scope_all"), 0)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.agent_hub.hist_scope_all = true;
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
            list = list.child(ui::empty_state(
                IconName::Clock,
                msg,
                None,
                empty_acts,
                true,
            ));
        } else {
            let expanded_sid = self.agent_hub.hist_expanded_sid.clone();
            let kbd_active = self.agent_hub.hist_kbd_active;
            let sel_idx = self.agent_hub.hist_selected_idx;
            let mut nav_cursor = 0usize;

            for b in TimeBucket::ALL {
                let Some(items) = buckets.remove(&b) else {
                    continue;
                };
                if items.is_empty() {
                    continue;
                }
                let is_earlier = b == TimeBucket::Earlier;
                let collapsed_opt = if is_earlier && has_newer_buckets && query.is_empty() {
                    Some(earlier_collapsed)
                } else {
                    None
                };
                let mut hdr = ui::section_header(
                    ("ag-hist-bkt", b as usize),
                    b.label(),
                    Some(items.len()),
                    collapsed_opt,
                )
                .mt(px(ui::SP_1));
                if collapsed_opt.is_some() {
                    hdr = hdr.on_click(cx.listener(|this, _, _, cx| {
                        this.agent_hub.hist_earlier_expanded =
                            !this.agent_hub.hist_earlier_expanded;
                        cx.notify();
                    }));
                }
                if select_mode && !(is_earlier && earlier_collapsed) {
                    let bucket_keys: Vec<String> = items
                        .iter()
                        .filter(|cs| {
                            !open_sids.contains(&cs.meta.id)
                                && !cs.chain_members.iter().any(|m| open_sids.contains(&m.id))
                        })
                        .map(|cs| archive_key(&cs.meta.agent, &cs.meta.id))
                        .collect();
                    if !bucket_keys.is_empty() {
                        let sel_cnt = bucket_keys
                            .iter()
                            .filter(|k| self.agent_hub.selected_keys.contains(*k))
                            .count();
                        let st = if sel_cnt == 0 {
                            SelectCheckState::Unchecked
                        } else if sel_cnt == bucket_keys.len() {
                            SelectCheckState::Checked
                        } else {
                            SelectCheckState::Partial
                        };
                        let keys_click = bucket_keys;
                        hdr = hdr.child(
                            render_select_checkbox(
                                ("ag-hist-bkt-chk", b as usize),
                                st,
                                false,
                                Some(t("ag.batch_select_group")),
                            )
                            .ml(px(ui::SP_1))
                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_select_agent_group(&keys_click, cx);
                            })),
                        );
                    }
                }
                list = list.child(hdr);

                if is_earlier && earlier_collapsed {
                    continue;
                }

                for cs in items {
                    let row_nav = nav_cursor;
                    nav_cursor += 1;
                    let is_open = open_sids.contains(&cs.meta.id)
                        || cs.chain_members.iter().any(|m| open_sids.contains(&m.id));
                    let is_archived = self.is_meta_archived(&cs.meta);
                    let is_expanded =
                        !select_mode && expanded_sid.as_deref() == Some(cs.meta.id.as_str());
                    let is_kbd = kbd_active && row_nav == sel_idx;
                    let row_key = archive_key(&cs.meta.agent, &cs.meta.id);
                    let is_checked = select_mode
                        && !is_open
                        && self.agent_hub.selected_keys.contains(&row_key);
                    list = list.child(self.render_history_dock_row(
                        row_nav,
                        cs,
                        is_open,
                        is_archived,
                        is_expanded,
                        is_kbd,
                        select_mode,
                        is_checked,
                        ordered_visible_keys.clone(),
                        effective_scope_all,
                        now_secs,
                        cx,
                    ));
                }
            }
        }

        let nav_metas_kbd = nav_metas;
        let body = div()
            .id("ag-hist-dock-body")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .capture_key_down(cx.listener(move |this, ev: &KeyDownEvent, w, cx| {
                if ev.keystroke.key == "escape" && this.agent_hub.select_mode {
                    this.exit_agent_select_mode(cx);
                    cx.stop_propagation();
                    return;
                }
                if nav_total == 0 {
                    return;
                }
                match ev.keystroke.key.as_str() {
                    "down" => {
                        this.agent_hub.hist_kbd_active = true;
                        this.agent_hub.hist_selected_idx =
                            (this.agent_hub.hist_selected_idx + 1) % nav_total;
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "up" => {
                        this.agent_hub.hist_kbd_active = true;
                        this.agent_hub.hist_selected_idx =
                            (this.agent_hub.hist_selected_idx + nav_total - 1) % nav_total;
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "enter" if this.agent_hub.hist_kbd_active => {
                        if let Some(meta) = nav_metas_kbd.get(this.agent_hub.hist_selected_idx) {
                            if ev.keystroke.modifiers.alt {
                                this.resume_history_session_split(meta, w, cx);
                            } else {
                                this.resume_history_session(meta, false, w, cx);
                            }
                            cx.stop_propagation();
                        }
                    }
                    _ => {}
                }
            }))
            .child(controls)
            .child(list)
            .when(select_mode, |d| {
                d.child(self.render_agent_batch_footer(
                    "ag-hd-batch",
                    ordered_visible_keys.as_ref().clone(),
                    cx,
                ))
            });

        let batch_btn = ui::icon_button(
            "ag-hist-batch",
            IconName::ListChecks,
            ui::IconBtn::Md,
            t("ag.batch_select_tip"),
        )
        .when(select_mode, |d| {
            d.bg(crate::theme::selected_bg()).text_color(c(th.accent))
        })
        .on_click(cx.listener(|this, _, _, cx| {
            if this.agent_hub.select_mode {
                this.exit_agent_select_mode(cx);
            } else {
                this.enter_agent_select_mode(None, cx);
            }
        }))
        .into_any_element();

        let refresh_btn = ui::icon_button(
            "ag-hist-refresh",
            IconName::RefreshCw,
            ui::IconBtn::Md,
            t("ag.refresh"),
        )
        .on_click(cx.listener(|this, _, _, cx| this.refresh_agent_history(cx)))
        .into_any_element();

        let sub = (visible_total > 0).then(|| SharedString::from(visible_total.to_string()));
        self.dock_frame(
            "agent-hist-dock",
            t("ag.history_dock_title").into(),
            sub,
            IconName::Clock,
            vec![batch_btn, refresh_btn],
            body,
            cx,
        )
    }

    fn render_remote_agent_history_dock(
        &mut self,
        rc: crate::remote_ctx::RemoteSessionCtx,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.agent_hub.hist_search.is_none() {
            let inp = cx.new(|cx| InputState::new(window, cx).placeholder(t("ag.history_search")));
            self._subs.push(cx.subscribe_in(
                &inp,
                window,
                |this, _, ev: &InputEvent, _w, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.agent_hub.hist_selected_idx = 0;
                        cx.notify();
                    }
                },
            ));
            self.agent_hub.hist_search = Some(inp);
        }
        let search_inp = self.agent_hub.hist_search.clone().unwrap();
        let query = search_inp.read(cx).value().trim().to_ascii_lowercase();
        let agent_filter = self.agent_hub.hist_agent_filter.clone();

        let mut agent_counts: HashMap<String, usize> = HashMap::new();
        for h in &rc.history_sessions {
            *agent_counts.entry(h.agent_id.clone()).or_insert(0) += 1;
        }
        let mut agents_sorted: Vec<(String, usize)> = agent_counts.into_iter().collect();
        agents_sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let filtered: Vec<_> = rc
            .history_sessions
            .iter()
            .filter(|h| {
                (agent_filter == "all" || h.agent_id == agent_filter)
                    && (query.is_empty()
                        || h.title.to_ascii_lowercase().contains(&query)
                        || h.agent_id.to_ascii_lowercase().contains(&query)
                        || h.cwd.to_ascii_lowercase().contains(&query))
            })
            .cloned()
            .collect();

        let visible_total = filtered.len();
        let now_secs = agent_history::now_unix_secs();

        let mut controls = div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(ui::SP_2))
            .pb(px(ui::SP_2))
            .border_b_1()
            .border_color(crate::theme::divider())
            .child(ui::field_row().child(ui::search_field(&search_inp, false)));

        if agents_sorted.len() > 1 || agent_filter != "all" {
            let mut pills = div()
                .px(px(ui::LIST_INSET))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(ui::SP_1))
                .child(
                    ui::chip("rag-hd-f-all", t("ag.filter_all"), agent_filter == "all").on_click(
                        cx.listener(|this, _, _, cx| {
                            this.agent_hub.hist_agent_filter = "all".into();
                            cx.notify();
                        }),
                    ),
                );
            for (aid, cnt) in &agents_sorted {
                let on = agent_filter == *aid;
                let aid_c = aid.clone();
                pills = pills.child(
                    ui::chip(
                        SharedString::from(format!("rag-hd-f-{aid}")),
                        format!("{} ({cnt})", agent::display_name(aid)),
                        on,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.agent_hub.hist_agent_filter = aid_c.clone();
                        cx.notify();
                    })),
                );
            }
            controls = controls.child(pills);
        }

        let mut list = div()
            .id("rag-hist-dock-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .py(px(ui::SP_1))
            .flex()
            .flex_col()
            .gap(px(2.));

        if filtered.is_empty() {
            list = list.child(ui::empty_state(
                IconName::Clock,
                t("remote.no_running_agents").to_string(),
                Some(tf("remote.agents_ws_sub", &[("os", &rc.os), ("id", &rc.short_id)]).into()),
                vec![],
                true,
            ));
        } else {
            for (idx, h) in filtered.into_iter().enumerate() {
                let p_hex = rc.peer_id.clone();
                let aid = h.agent_id.clone();
                let sid = h.session_id.clone();
                let cwd = (!h.cwd.is_empty()).then_some(h.cwd.clone());
                let age = agent_history::relative_time_short(h.updated_at_unix, now_secs);
                let title = if h.title.trim().is_empty() {
                    agent::display_name(&h.agent_id).to_string()
                } else {
                    h.title.clone()
                };
                let sub = if h.cwd.is_empty() {
                    agent::display_name(&h.agent_id).to_string()
                } else {
                    h.cwd.clone()
                };
                list = list.child(
                    ui::list_row(("rag-hd-row", idx), 0, false)
                        .min_h(px(ui::row2_h()))
                        .tooltip(ui::tip(format!("{title}\n{sub}")))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(rt) = &this.remote_rt {
                                rt.resume_remote_session(
                                    p_hex.clone(),
                                    aid.clone(),
                                    sid.clone(),
                                    cwd.clone(),
                                );
                            }
                            cx.notify();
                        }))
                        .child(crate::file_icon::agent_color_icon(&h.agent_id, ui::IC_SM))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .overflow_hidden()
                                .child(ui::row_title(title))
                                .child(ui::row_meta(sub)),
                        )
                        .child(ui::row_meta(age).flex_shrink_0()),
                );
            }
        }

        let body = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(controls)
            .child(list)
            .into_any_element();

        let peer_refresh = rc.peer_id.clone();
        let refresh_btn = ui::icon_button(
            "rag-hist-refresh",
            IconName::RefreshCw,
            ui::IconBtn::Md,
            t("remote.refresh_data"),
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            if let Some(rt) = &this.remote_rt {
                rt.refresh_remote_context(peer_refresh.clone());
            }
            cx.notify();
        }))
        .into_any_element();

        let sub = (visible_total > 0)
            .then(|| SharedString::from(format!("{} · {visible_total}", rc.alias)))
            .or_else(|| Some(SharedString::from(rc.alias)));
        self.dock_frame(
            "agent-hist-dock",
            t("ag.history_dock_title").into(),
            sub,
            IconName::Clock,
            vec![refresh_btn],
            body,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_history_dock_row(
        &self,
        idx: usize,
        cs: CollapsedSession,
        is_open: bool,
        is_archived: bool,
        is_expanded: bool,
        is_kbd: bool,
        select_mode: bool,
        is_checked: bool,
        ordered_keys: Arc<Vec<String>>,
        show_project: bool,
        now_secs: i64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let meta = cs.meta;
        let chain_len = cs.chain_len;
        let gid = SharedString::from(format!("ag-hd-rg-{idx}"));
        let title = meta.display_title().to_string();
        let age = agent_history::relative_time_short(meta.updated, now_secs);
        let ctx_detail = meta.context_detail();
        let ctx_frac = ctx_detail.as_ref().map(|d| d.frac);
        let ctx_label = ctx_detail.as_ref().map(|d| d.short_label.clone());

        let mut meta_parts: Vec<String> = Vec::new();
        if show_project && !meta.project.trim().is_empty() {
            meta_parts.push(meta.project.clone());
        }
        if let Some(ref br) = meta.branch {
            if !br.trim().is_empty() {
                meta_parts.push(br.clone());
            }
        }
        if meta.messages > 0 {
            meta_parts.push(tf("ag.msgs", &[("n", &meta.messages)]));
        }
        if meta_parts.is_empty() {
            meta_parts.push(agent::display_name(&meta.agent).to_string());
        }
        let sub_line = meta_parts.join(" · ");

        let sid_toggle = meta.id.clone();
        let row_key = archive_key(&meta.agent, &meta.id);
        let row_highlight = if select_mode { is_checked } else { is_expanded };
        let meta_dbl = meta.clone();
        let meta_ctx = meta.clone();
        let meta_play = meta.clone();
        let meta_split = meta.clone();
        let meta_arch = meta.clone();

        let main_row = div()
            .id(("ag-hd-row", idx))
            .group(gid.clone())
            .mx(px(ui::LIST_INSET))
            .px(px(ui::SP_2))
            .py(px(6.))
            .rounded(px(ui::R_MD))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(ui::SP_2))
            .when(select_mode && is_open, |d| d.opacity(0.55))
            .when(!select_mode && is_archived && !is_expanded, |d| d.opacity(0.68))
            .when(select_mode && is_open, |d| {
                d.tooltip(ui::tip(t("ag.del_running_disabled")))
            })
            .when(row_highlight, |d| d.bg(crate::theme::selected_bg()))
            .when(!row_highlight && is_kbd, |d| d.bg(crate::theme::hover_bg()))
            .when(!row_highlight && !is_kbd, |d| {
                d.hover(|s| s.bg(crate::theme::hover_bg()))
            })
            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, w, cx| {
                this.agent_hub.hist_selected_idx = idx;
                this.agent_hub.hist_kbd_active = false;
                if select_mode {
                    if is_open {
                        this.toast_kind(ToastKind::Info, t("ag.del_running_disabled"), cx);
                    } else {
                        this.toggle_select_agent_key(
                            row_key.clone(),
                            ev.modifiers().shift,
                            &ordered_keys,
                            cx,
                        );
                    }
                    return;
                }
                if ev.click_count() >= 2 {
                    if ev.modifiers().alt {
                        this.resume_history_session_split(&meta_dbl, w, cx);
                    } else {
                        this.resume_history_session(&meta_dbl, false, w, cx);
                    }
                    return;
                }
                if this.agent_hub.hist_expanded_sid.as_deref() == Some(sid_toggle.as_str()) {
                    this.agent_hub.hist_expanded_sid = None;
                } else {
                    this.agent_hub.hist_expanded_sid = Some(sid_toggle.clone());
                }
                cx.notify();
            }))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.agent_hub.menu =
                        Some((AgentMenuTarget::History(meta_ctx.clone()), ev.position));
                    cx.notify();
                }),
            )
            .when(select_mode, |d| {
                let st = if is_checked {
                    SelectCheckState::Checked
                } else {
                    SelectCheckState::Unchecked
                };
                d.child(render_select_checkbox(
                    ("ag-hd-chk", idx),
                    st,
                    is_open,
                    None,
                ))
            })
            .child(agent_mark_tile(&meta.agent))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(ui::SP_1))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .text_size(px(ui::fs_body()))
                                    .line_height(px(ui::lh(ui::fs_body())))
                                    .font_weight(if is_expanded || is_open {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(c(th.text))
                                    .child(title),
                            )
                            .when(is_open, |d| {
                                d.child(ui::tag(t("ag.open_badge"), c(th.success)))
                            })
                            .when(chain_len > 1, |d| {
                                d.child(ui::tag(
                                    tf("ag.chain_n", &[("n", &chain_len)]),
                                    agent_badge_color(&meta.agent),
                                ))
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(ui::fs_caption()))
                                    .text_color(c(th.overlay0))
                                    .child(age),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(ui::SP_1))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .text_size(px(ui::fs_caption()))
                                    .text_color(c(th.overlay1))
                                    .child(sub_line),
                            )
                            .when(!select_mode, |d| {
                                d.child(
                                    ui::row_actions(gid)
                                    .child(
                                        ui::icon_button(
                                            ("ag-hd-play", idx),
                                            if is_open {
                                                IconName::ExternalLink
                                            } else {
                                                IconName::Play
                                            },
                                            ui::IconBtn::Sm,
                                            if is_open {
                                                t("ag.jump_live")
                                            } else {
                                                t("ag.resume_now")
                                            },
                                        )
                                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |this, _, w, cx| {
                                            cx.stop_propagation();
                                            this.resume_history_session(&meta_play, false, w, cx);
                                        })),
                                    )
                                    .when(!is_open, |d| {
                                        d.child(
                                            ui::icon_button(
                                                ("ag-hd-split", idx),
                                                IconName::Columns2,
                                                ui::IconBtn::Sm,
                                                t("ag.resume_split"),
                                            )
                                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(move |this, _, w, cx| {
                                                cx.stop_propagation();
                                                this.resume_history_session_split(
                                                    &meta_split,
                                                    w,
                                                    cx,
                                                );
                                            })),
                                        )
                                    })
                                    .child(
                                        ui::icon_button(
                                            ("ag-hd-arch", idx),
                                            if is_archived {
                                                IconName::RotateCcw
                                            } else {
                                                IconName::Archive
                                            },
                                            ui::IconBtn::Sm,
                                            if is_archived {
                                                t("ag.unarchive")
                                            } else {
                                                t("ag.archive")
                                            },
                                        )
                                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.toggle_archive_session(&meta_arch, cx);
                                        })),
                                    ),
                                )
                            })
                            .when_some(ctx_label.as_ref(), |d, lbl| {
                                d.child(render_ctx_bar(ctx_frac, lbl, false))
                            }),
                    ),
            );

        if !is_expanded || select_mode {
            return main_row.into_any_element();
        }

        // Expanded inline preview card
        let meta_res = meta.clone();
        let meta_sp = meta.clone();
        let meta_wt = meta.clone();
        let meta_rev = meta.clone();
        let meta_ar2 = meta.clone();
        let meta_cp = meta.clone();
        let meta_del = meta.clone();
        let meta_ctx_pop = meta.clone();

        let mut preview = div()
            .mx(px(ui::LIST_INSET + 4.))
            .mt(px(2.))
            .mb(px(6.))
            .p(px(ui::SP_2))
            .rounded(px(ui::R_SUB))
            .bg(crate::theme::sub_bg())
            .border_1()
            .border_color(crate::theme::divider())
            .flex()
            .flex_col()
            .gap(px(6.));

        // Key-value metadata pills (directory, model, context)
        let mut info_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(ui::SP_2))
            .text_size(px(ui::fs_caption()))
            .text_color(c(th.subtext));
        if let Some(ref cwd) = meta.cwd {
            if !cwd.trim().is_empty() {
                info_row = info_row.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(3.))
                        .child(icon(IconName::Folder, ui::IC_XS, c(th.overlay1)))
                        .child(abbreviate_home(cwd)),
                );
            }
        }
        if let Some(ref model) = meta.model {
            let short = agent_history::format_model_short(model);
            if !short.is_empty() {
                info_row = info_row.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(3.))
                        .child(icon(IconName::Cpu, ui::IC_XS, c(th.overlay1)))
                        .child(short),
                );
            }
        }
        if let Some(ref cd) = ctx_detail {
            let lbl = cd.bar_label.clone();
            info_row = info_row.child(
                div()
                    .id(("ag-hd-prev-ctx", idx))
                    .px(px(4.))
                    .py(px(1.))
                    .rounded(px(ui::R_SM))
                    .cursor_pointer()
                    .hover(|s| s.bg(crate::theme::hover_bg()))
                    .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                        this.open_context_popover_for_meta(&meta_ctx_pop, ev.position(), cx);
                    }))
                    .child(format!("ctx {lbl}")),
            );
        }
        preview = preview.child(info_row);

        // Prompt previews (first prompt + distinct last prompt)
        let first_p = meta
            .first_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let last_p = meta
            .last_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && Some(*s) != first_p);

        if let Some(fp) = first_p {
            preview = preview.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(ui::fs_caption()))
                            .text_color(c(th.overlay1))
                            .child(t("ag.preview_first")),
                    )
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .line_height(px(ui::lh(ui::fs_small())))
                            .text_color(c(th.text))
                            .child(truncate_snippet(fp, 140)),
                    ),
            );
        }
        if let Some(lp) = last_p {
            preview = preview.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(ui::fs_caption()))
                            .text_color(c(th.overlay1))
                            .child(t("ag.preview_last")),
                    )
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .line_height(px(ui::lh(ui::fs_small())))
                            .text_color(c(th.subtext))
                            .child(truncate_snippet(lp, 140)),
                    ),
            );
        }

        // Action bar
        let mut actions = div()
            .pt(px(2.))
            .flex()
            .items_center()
            .gap(px(ui::SP_1))
            .child(
                ui::button_sm(
                    ("ag-hd-act-res", idx),
                    if is_open {
                        t("ag.jump_live")
                    } else {
                        t("ag.resume_now")
                    },
                    4,
                )
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.resume_history_session(&meta_res, false, w, cx);
                })),
            );
        if !is_open {
            actions = actions.child(
                ui::button_sm(("ag-hd-act-split", idx), t("ag.resume_split"), 0).on_click(
                    cx.listener(move |this, _, w, cx| {
                        this.resume_history_session_split(&meta_sp, w, cx);
                    }),
                ),
            );
        }
        actions = actions
            .child(div().flex_1())
            .child(
                ui::icon_button(
                    ("ag-hd-act-wt", idx),
                    IconName::FolderGit,
                    ui::IconBtn::Sm,
                    t("ag.resume_worktree"),
                )
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.resume_history_session(&meta_wt, true, w, cx);
                })),
            )
            .child(
                ui::icon_button(
                    ("ag-hd-act-rev", idx),
                    IconName::FolderOpen,
                    ui::IconBtn::Sm,
                    t("ag.reveal_file"),
                )
                .on_click(cx.listener(move |_, _, _, _| {
                    reveal_in_file_manager(&meta_rev.path);
                })),
            )
            .child(
                ui::icon_button(
                    ("ag-hd-act-copy", idx),
                    IconName::Copy,
                    ui::IconBtn::Sm,
                    t("ag.copy_id"),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(meta_cp.id.clone()));
                    this.toast_kind(ToastKind::Success, t("ag.copied_id"), cx);
                })),
            )
            .child(
                ui::icon_button(
                    ("ag-hd-act-arch", idx),
                    if is_archived {
                        IconName::RotateCcw
                    } else {
                        IconName::Archive
                    },
                    ui::IconBtn::Sm,
                    if is_archived {
                        t("ag.unarchive")
                    } else {
                        t("ag.archive")
                    },
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_archive_session(&meta_ar2, cx);
                })),
            )
            .when(!is_open, |d| {
                d.child(
                    ui::icon_button(
                        ("ag-hd-act-del", idx),
                        IconName::Trash,
                        ui::IconBtn::Sm,
                        t("ag.delete_session"),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_delete_sessions_dialog(
                            vec![archive_key(&meta_del.agent, &meta_del.id)],
                            cx,
                        );
                    })),
                )
            });

        preview = preview.child(actions);

        div()
            .flex()
            .flex_col()
            .child(main_row)
            .child(preview)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn mk(id: &str, updated: i64, continued_in: Option<&str>) -> SessionMeta {
        SessionMeta {
            agent: "claude".into(),
            id: id.into(),
            path: PathBuf::from(format!("/tmp/{id}.jsonl")),
            cwd: Some("/repo".into()),
            project: "repo".into(),
            branch: Some("main".into()),
            title: Some(format!("Session {id}")),
            first_prompt: Some("hello".into()),
            last_prompt: None,
            started: updated - 60,
            updated,
            messages: 4,
            ctx_used: None,
            ctx_window: None,
            ctx_reset: false,
            continued_in: continued_in.map(String::from),
            model: None,
            last_speed_tps_x10: None,
            last_output_tokens: None,
            last_turn_ms: None,
            quota: None,
        }
    }

    #[test]
    fn time_bucket_boundaries_classify_accurately() {
        let today = 1_700_000_000i64;
        assert_eq!(time_bucket_for(today + 120, today), TimeBucket::Today);
        assert_eq!(time_bucket_for(today, today), TimeBucket::Today);
        assert_eq!(time_bucket_for(today - 1, today), TimeBucket::Yesterday);
        assert_eq!(time_bucket_for(today - 86_400, today), TimeBucket::Yesterday);
        assert_eq!(time_bucket_for(today - 86_401, today), TimeBucket::ThisWeek);
        assert_eq!(
            time_bucket_for(today - 6 * 86_400, today),
            TimeBucket::ThisWeek
        );
        assert_eq!(
            time_bucket_for(today - 6 * 86_400 - 1, today),
            TimeBucket::Earlier
        );
    }

    #[test]
    fn continuation_chains_collapse_into_latest_head_without_cycles() {
        let sessions = vec![
            mk("s1", 100, Some("s2")),
            mk("s2", 200, Some("s3")),
            mk("s3", 300, None),
            mk("standalone", 250, None),
            // broken link whose target is absent stays standalone
            mk("orphan", 150, Some("missing")),
        ];
        let collapsed = collapse_continuation_chains(&sessions);
        let summary: Vec<(&str, usize)> = collapsed
            .iter()
            .map(|c| (c.meta.id.as_str(), c.chain_len))
            .collect();
        assert_eq!(
            summary,
            vec![("s3", 3), ("standalone", 1), ("orphan", 1)]
        );
        assert_eq!(collapsed[0].chain_members.len(), collapsed[0].chain_len);
        let s3_ids: Vec<&str> = collapsed[0]
            .chain_members
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(s3_ids, vec!["s1", "s2", "s3"]);
        assert_eq!(collapsed[1].chain_members.len(), 1);
        assert_eq!(collapsed[2].chain_members.len(), 1);
    }
}
