//! Right-dock "Git Changes & Diff" reviewer for the Agent workbench (`agent-changes-dock`).
//!
//! Automatically follows the active Agent conversation's repository / worktree directory
//! (via `primary_agent_pane`, so focusing a companion terminal keeps tracking the conversation's
//! repo), renders modified / added / deleted / untracked files with +/- line stats and inline
//! unified diff preview, and adaptively throttles background git scans on large repos or while
//! the window is unfocused.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, AnyElement, App, ClipboardItem, Context, FontWeight, SharedString, Window,
};
use ssh_term_proto::i18n::{t, tf};
use ssh_term_proto::worktree::{self, FileChangeEntry, FileChangeKind, RepoChangesSnapshot};

use crate::activity::Tool;
use crate::theme::{c, cur};
use crate::ui::{self, IconName};
use crate::{Root, ToastKind};

#[derive(Default)]
pub(crate) struct ChangesDockState {
    pub(crate) target_dir: Option<PathBuf>,
    pub(crate) snapshot: Option<RepoChangesSnapshot>,
    pub(crate) not_a_repo: bool,
    pub(crate) loading: bool,
    pub(crate) fetching: bool,
    pub(crate) last_scan_at: Option<Instant>,
    pub(crate) last_scan_ms: u64,
    pub(crate) selected_path: Option<String>,
    pub(crate) diff_path: Option<String>,
    pub(crate) diff_text: String,
    pub(crate) diff_loading: bool,
    pub(crate) confirm_discard: Option<String>,
    pub(crate) poll_running: bool,
}

/// Adaptive polling interval based on the previous `git status` duration so large repositories
/// never spin CPU in the background.
pub(crate) fn adaptive_poll_interval(last_scan_ms: u64) -> Duration {
    if last_scan_ms >= 400 {
        Duration::from_secs(15)
    } else if last_scan_ms >= 150 {
        Duration::from_secs(6)
    } else {
        Duration::from_millis(2500)
    }
}

fn split_dir_and_file(rel_path: &str) -> (&str, &str) {
    match rel_path.rsplit_once('/') {
        Some((dir, file)) => (dir, file),
        None => ("", rel_path),
    }
}

impl Root {
    /// Resolve the active Agent conversation's working directory (worktree -> shell cwd ->
    /// bound session cwd -> initial cwd) for the Changes dock.
    pub(crate) fn active_changes_target_dir(&self, cx: &App) -> Option<PathBuf> {
        let tab = self.tabs.get(self.active)?;
        let primary = if Self::tab_module(tab, cx) == Tool::Agents {
            Self::primary_agent_pane(tab, cx)
        } else {
            tab.focused.clone()
        };
        let v = primary.read(cx);
        let bound_cwd = v
            .agent_session_id
            .as_deref()
            .and_then(|sid| self.find_session_meta(sid))
            .and_then(|m| m.cwd);
        let dir = tab
            .task
            .as_ref()
            .and_then(|tk| tk.worktree.clone().or_else(|| Some(tk.repo.clone())))
            .or_else(|| v.shell_cwd().map(PathBuf::from))
            .or_else(|| bound_cwd.map(PathBuf::from))
            .or_else(|| v.initial_cwd.clone().map(PathBuf::from))?;
        dir.is_dir().then_some(dir)
    }

    pub(crate) fn toggle_agent_changes_dock(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dock_agent_changes {
            self.close_dock("agent-changes-dock", window, cx);
            return;
        }
        self.dock_agent_changes = true;
        self.open_dock_exclusive("agent-changes-dock");
        self.refresh_agent_changes(true, cx);
        self.ensure_agent_changes_poller(window, cx);
        cx.notify();
    }

    pub(crate) fn refresh_agent_changes(&mut self, force: bool, cx: &mut Context<Self>) {
        if !self.dock_agent_changes {
            return;
        }
        let target = self.active_changes_target_dir(cx);
        let dir_changed = target != self.agent_changes.target_dir;
        if dir_changed {
            self.agent_changes.target_dir = target.clone();
            self.agent_changes.snapshot = None;
            self.agent_changes.not_a_repo = false;
            self.agent_changes.selected_path = None;
            self.agent_changes.diff_path = None;
            self.agent_changes.diff_text.clear();
            self.agent_changes.confirm_discard = None;
            self.agent_changes.last_scan_at = None;
        }
        let Some(dir) = target else {
            self.agent_changes.loading = false;
            self.agent_changes.not_a_repo = true;
            cx.notify();
            return;
        };
        if self.agent_changes.fetching {
            return;
        }
        if !force && !dir_changed {
            if let Some(at) = self.agent_changes.last_scan_at {
                if at.elapsed() < adaptive_poll_interval(self.agent_changes.last_scan_ms) {
                    return;
                }
            }
        }
        self.agent_changes.fetching = true;
        if self.agent_changes.snapshot.is_none() {
            self.agent_changes.loading = true;
        }
        let dir_bg = dir.clone();
        cx.spawn(async move |this, cx| {
            let snap = cx
                .background_executor()
                .spawn(async move { worktree::git_working_changes(&dir_bg) })
                .await;
            let _ = this.update(cx, |r, cx| {
                r.agent_changes.fetching = false;
                r.agent_changes.loading = false;
                r.agent_changes.last_scan_at = Some(Instant::now());
                if r.agent_changes.target_dir.as_ref() != Some(&dir) {
                    return;
                }
                match snap {
                    Some(s) => {
                        r.agent_changes.last_scan_ms = s.scan_ms;
                        r.agent_changes.not_a_repo = false;
                        // Keep selected file if still present; otherwise auto-select the first file.
                        let still_exists = r
                            .agent_changes
                            .selected_path
                            .as_deref()
                            .is_some_and(|sel| s.entries.iter().any(|e| e.path == sel));
                        if !still_exists {
                            r.agent_changes.selected_path =
                                s.entries.first().map(|e| e.path.clone());
                            r.agent_changes.diff_path = None;
                            r.agent_changes.diff_text.clear();
                            r.agent_changes.confirm_discard = None;
                        }
                        let sel_for_diff = r.agent_changes.selected_path.as_deref().and_then(|p| {
                            s.entries
                                .iter()
                                .find(|e| e.path == p)
                                .map(|e| (s.repo_root.clone(), e.path.clone(), e.kind))
                        });
                        r.agent_changes.snapshot = Some(s);
                        if let Some((root, rel, kind)) = sel_for_diff {
                            r.load_change_file_diff(root, rel, kind, cx);
                        }
                    }
                    None => {
                        r.agent_changes.snapshot = None;
                        r.agent_changes.not_a_repo = true;
                        r.agent_changes.selected_path = None;
                        r.agent_changes.diff_path = None;
                        r.agent_changes.diff_text.clear();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_change_file_diff(
        &mut self,
        repo_root: PathBuf,
        rel_path: String,
        kind: FileChangeKind,
        cx: &mut Context<Self>,
    ) {
        self.agent_changes.diff_loading = true;
        let path_check = rel_path.clone();
        cx.spawn(async move |this, cx| {
            let diff = cx
                .background_executor()
                .spawn(async move { worktree::git_file_diff(&repo_root, &rel_path, kind) })
                .await;
            let _ = this.update(cx, |r, cx| {
                if r.agent_changes.selected_path.as_deref() == Some(path_check.as_str()) {
                    r.agent_changes.diff_path = Some(path_check);
                    r.agent_changes.diff_text = diff;
                    r.agent_changes.diff_loading = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn discard_change_file(
        &mut self,
        repo_root: PathBuf,
        rel_path: String,
        kind: FileChangeKind,
        cx: &mut Context<Self>,
    ) {
        self.agent_changes.confirm_discard = None;
        let path_lbl = rel_path.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { worktree::git_discard_file(&repo_root, &rel_path, kind) })
                .await;
            let _ = this.update(cx, |r, cx| match res {
                Ok(()) => {
                    r.toast_kind(
                        ToastKind::Success,
                        tf("ag.changes_discarded", &[("f", &path_lbl)]),
                        cx,
                    );
                    r.refresh_agent_changes(true, cx);
                }
                Err(e) => {
                    r.toast_kind(ToastKind::Error, e, cx);
                }
            });
        })
        .detach();
    }

    fn ensure_agent_changes_poller(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_changes.poll_running {
            return;
        }
        self.agent_changes.poll_running = true;
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let wait = this
                    .update_in(cx, |r, w, _| {
                        if !r.dock_agent_changes {
                            r.agent_changes.poll_running = false;
                            return None;
                        }
                        if !w.is_window_active() {
                            return Some((Duration::from_secs(3), false));
                        }
                        Some((adaptive_poll_interval(r.agent_changes.last_scan_ms), true))
                    })
                    .ok()
                    .flatten();
                let Some((delay, active)) = wait else {
                    return;
                };
                cx.background_executor().timer(delay).await;
                let keep = this
                    .update_in(cx, |r, w, cx| {
                        if !r.dock_agent_changes {
                            r.agent_changes.poll_running = false;
                            return false;
                        }
                        if active && w.is_window_active() {
                            r.refresh_agent_changes(false, cx);
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    return;
                }
            }
        })
        .detach();
    }

    pub(crate) fn agent_changes_dock(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Auto-follow tab / repo changes on render (cheap comparison; spawns only when needed).
        let live_dir = self.active_changes_target_dir(cx);
        if live_dir != self.agent_changes.target_dir {
            self.refresh_agent_changes(true, cx);
        }
        self.ensure_agent_changes_poller(window, cx);

        let snap = self.agent_changes.snapshot.clone();
        let subtitle: Option<SharedString> = snap.as_ref().map(|s| {
            if s.entries.is_empty() {
                SharedString::from(format!("{} · {}", s.branch, t("ag.changes_clean_short")))
            } else {
                SharedString::from(format!(
                    "{} · {}  +{} -{}",
                    s.branch,
                    tf("ag.changes_count", &[("n", &s.entries.len())]),
                    s.total_added,
                    s.total_deleted
                ))
            }
        });

        let refresh_btn = ui::icon_button(
            "ag-chg-refresh",
            IconName::RotateCcw,
            ui::IconBtn::Sm,
            t("ag.changes_refresh"),
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.refresh_agent_changes(true, cx);
        }))
        .into_any_element();

        let body: AnyElement = if self.agent_changes.loading && snap.is_none() {
            div().py(px(ui::SP_2)).child(ui::skeleton_rows(5)).into_any_element()
        } else if self.agent_changes.not_a_repo {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .child(ui::empty_state(
                    IconName::FolderGit,
                    t("ag.changes_no_repo"),
                    None,
                    vec![],
                    true,
                ))
                .into_any_element()
        } else if let Some(s) = snap {
            if s.entries.is_empty() {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(ui::empty_state(
                        IconName::Check,
                        t("ag.changes_clean"),
                        None,
                        vec![],
                        true,
                    ))
                    .into_any_element()
            } else {
                self.render_changes_body(&s, cx)
            }
        } else {
            div().flex_1().into_any_element()
        };

        self.dock_frame(
            "agent-changes-dock",
            t("ag.changes_title").into(),
            subtitle,
            IconName::FolderGit,
            vec![refresh_btn],
            body,
            cx,
        )
    }

    fn render_changes_body(
        &mut self,
        snap: &RepoChangesSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let selected = self.agent_changes.selected_path.as_deref();
        let confirm_discard = self.agent_changes.confirm_discard.as_deref();

        let mut file_list = div()
            .id("ag-chg-files")
            .max_h(px(230.))
            .flex_shrink_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(1.))
            .py(px(ui::SP_1));

        for (idx, entry) in snap.entries.iter().enumerate() {
            file_list = file_list.child(self.render_change_file_row(
                idx,
                &snap.repo_root,
                entry,
                selected == Some(entry.path.as_str()),
                confirm_discard == Some(entry.path.as_str()),
                cx,
            ));
        }

        let diff_header_label = self
            .agent_changes
            .selected_path
            .clone()
            .unwrap_or_default();

        let mut diff_scroll = div()
            .id("ag-chg-diff")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .overflow_x_scroll()
            .px(px(ui::SP_2))
            .py(px(ui::SP_1))
            .font_family(ui::mono_family())
            .text_size(px(ui::fs_caption()))
            .line_height(px(ui::lh(ui::fs_caption()) + 2.))
            .flex()
            .flex_col();

        if self.agent_changes.diff_loading {
            diff_scroll = diff_scroll.child(
                div()
                    .py(px(ui::SP_2))
                    .text_color(c(th.overlay0))
                    .child(t("ag.changes_loading_diff")),
            );
        } else if self.agent_changes.diff_text.trim().is_empty() {
            diff_scroll = diff_scroll.child(
                div()
                    .py(px(ui::SP_2))
                    .text_color(c(th.overlay0))
                    .child(t("ag.changes_no_diff")),
            );
        } else {
            for line in self.agent_changes.diff_text.lines() {
                let (fg, bg) = if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff --git") || line.starts_with("index ") {
                    (c(th.overlay1), None)
                } else if line.starts_with("@@") {
                    (c(th.accent), Some(c(th.accent).opacity(0.10)))
                } else if line.starts_with('+') {
                    (c(th.success), Some(c(th.success).opacity(0.10)))
                } else if line.starts_with('-') {
                    (c(th.error), Some(c(th.error).opacity(0.10)))
                } else {
                    (c(th.subtext), None)
                };
                diff_scroll = diff_scroll.child(
                    div()
                        .w_full()
                        .px(px(4.))
                        .rounded(px(ui::R_SM))
                        .whitespace_nowrap()
                        .text_color(fg)
                        .when_some(bg, |d, b| d.bg(b))
                        .child(line.to_string()),
                );
            }
        }

        let diff_pane = div()
            .flex_1()
            .min_h_0()
            .border_t_1()
            .border_color(crate::theme::divider())
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(24.))
                    .flex_shrink_0()
                    .px(px(ui::SP_2))
                    .bg(crate::theme::sub_bg())
                    .border_b_1()
                    .border_color(crate::theme::divider())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(ui::SP_2))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .font_family(ui::mono_family())
                            .text_size(px(ui::fs_caption()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(th.text))
                            .child(diff_header_label),
                    ),
            )
            .child(diff_scroll);

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(file_list)
            .child(diff_pane)
            .into_any_element()
    }

    fn render_change_file_row(
        &self,
        idx: usize,
        repo_root: &Path,
        entry: &FileChangeEntry,
        is_selected: bool,
        is_confirm_discard: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let gid = SharedString::from(format!("ag-chg-g-{idx}"));
        let (dir_part, file_name) = split_dir_and_file(&entry.path);
        let badge_col = match entry.kind {
            FileChangeKind::Added | FileChangeKind::Untracked => c(th.success),
            FileChangeKind::Deleted | FileChangeKind::Conflicted => c(th.error),
            FileChangeKind::Renamed => c(th.info),
            FileChangeKind::Modified => c(th.warning),
        };
        let root_click = repo_root.to_path_buf();
        let rel_click = entry.path.clone();
        let kind_click = entry.kind;

        let full_copy = repo_root.join(&entry.path).display().to_string();
        let root_disc = repo_root.to_path_buf();
        let rel_disc = entry.path.clone();
        let kind_disc = entry.kind;

        div()
            .id(("ag-chg-row", idx))
            .group(gid.clone())
            .h(px(27.))
            .mx(px(ui::SP_1))
            .px(px(ui::SP_2))
            .rounded(px(ui::R_MD))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(6.))
            .when(is_selected, |d| d.bg(crate::theme::selected_bg()))
            .when(!is_selected, |d| d.hover(|s| s.bg(crate::theme::hover_bg())))
            .tooltip(ui::tip(entry.path.clone()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.agent_changes.selected_path = Some(rel_click.clone());
                this.agent_changes.confirm_discard = None;
                this.load_change_file_diff(root_click.clone(), rel_click.clone(), kind_click, cx);
                cx.notify();
            }))
            .child(
                div()
                    .w(px(14.))
                    .flex_shrink_0()
                    .text_size(px(ui::fs_caption()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(badge_col)
                    .child(entry.kind.short_code()),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(px(160.))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(px(ui::fs_small()))
                            .font_weight(if is_selected {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(c(th.text))
                            .child(file_name.to_string()),
                    )
                    .when(!dir_part.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.overlay0))
                                .child(dir_part.to_string()),
                        )
                    }),
            )
            .when(entry.added_lines > 0 || entry.deleted_lines > 0, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(3.))
                        .font_family(ui::mono_family())
                        .text_size(px(ui::fs_caption()))
                        .when(entry.added_lines > 0, |el| {
                            el.child(
                                div()
                                    .text_color(c(th.success))
                                    .child(format!("+{}", entry.added_lines)),
                            )
                        })
                        .when(entry.deleted_lines > 0, |el| {
                            el.child(
                                div()
                                    .text_color(c(th.error))
                                    .child(format!("-{}", entry.deleted_lines)),
                            )
                        }),
                )
            })
            .child(if is_confirm_discard {
                ui::button_sm(("ag-chg-disc-ok", idx), t("ag.changes_discard_confirm"), 2)
                    .h(px(20.))
                    .px(px(6.))
                    .text_size(px(ui::fs_caption()))
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.discard_change_file(root_disc.clone(), rel_disc.clone(), kind_disc, cx);
                    }))
                    .into_any_element()
            } else {
                ui::row_actions(gid)
                    .child(
                        ui::icon_button(
                            ("ag-chg-copy", idx),
                            IconName::Copy,
                            ui::IconBtn::Sm,
                            t("cm.copy_path"),
                        )
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            cx.write_to_clipboard(ClipboardItem::new_string(full_copy.clone()));
                            this.toast(t("dir.copied_path").to_string(), cx);
                        })),
                    )
                    .child(
                        ui::icon_button_state(
                            ("ag-chg-disc", idx),
                            IconName::Undo2,
                            ui::IconBtn::Sm,
                            t("ag.changes_discard"),
                            false,
                            true,
                        )
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.agent_changes.confirm_discard = Some(rel_disc.clone());
                            cx.notify();
                        })),
                    )
                    .into_any_element()
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_poll_backs_off_on_slow_repos() {
        assert_eq!(adaptive_poll_interval(30), Duration::from_millis(2500));
        assert_eq!(adaptive_poll_interval(200), Duration::from_secs(6));
        assert_eq!(adaptive_poll_interval(500), Duration::from_secs(15));
    }

    #[test]
    fn split_dir_and_file_handles_root_and_nested_paths() {
        assert_eq!(split_dir_and_file("Cargo.toml"), ("", "Cargo.toml"));
        assert_eq!(split_dir_and_file("src/ui/mod.rs"), ("src/ui", "mod.rs"));
    }
}
