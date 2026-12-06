//! Multi-Host Batch Execution & Fleet Health-Check Workbench (`Embed::BatchOps`).
//!
//! Lets operators select multiple SSH/WinRM hosts (filtered by search, group, or OS),
//! pick a built-in read-only operational preset or custom command, inspect pre-flight
//! policy risk (`batch_ops::assess_batch_risk`), run concurrently with live streaming
//! progress and cancellation, retry failed hosts, filter outputs, and export reports to
//! Markdown or CSV.

use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    div, prelude::*, px, AnyElement, ClipboardItem, Context, Entity, EventEmitter, FontWeight,
    SharedString, Subscription, Window,
};
use gpui_component::input::{InputEvent, InputState};
use ssh_term_proto::batch_ops::{
    self, BatchHostResult, BatchHostStatus, BatchPreset, BatchReport, BatchRiskAssessment,
    BatchRunOptions, BatchTarget, BatchUpdate,
};
use ssh_term_proto::credentials;
use ssh_term_proto::ext;
use ssh_term_proto::hosts::{HostEntry, HostOs};
use ssh_term_proto::i18n::{t, tf};
use ssh_term_proto::ssh;

use crate::config;
use crate::theme::{c, cur, hover_bg, selected_bg, sub_bg};
use crate::ui::{self, icon, IconName};

pub enum BatchEvent {
    Toast(crate::ToastKind, String),
}

impl EventEmitter<BatchEvent> for BatchView {}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OsFilter {
    All,
    Linux,
    Windows,
}

#[derive(Clone)]
struct LiveRow {
    target: BatchTarget,
    status: BatchHostStatus,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    duration_ms: u64,
    error: Option<String>,
}

impl LiveRow {
    fn pending(target: BatchTarget) -> Self {
        Self {
            target,
            status: BatchHostStatus::Pending,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: 0,
            error: None,
        }
    }

    fn apply_result(&mut self, res: BatchHostResult) {
        self.status = res.status;
        self.exit_code = res.exit_code;
        self.stdout = res.stdout;
        self.stderr = res.stderr;
        self.duration_ms = res.duration_ms;
        self.error = res.error;
    }
}

pub struct BatchView {
    rt: tokio::runtime::Handle,
    prompts: ssh::Prompts,
    host_search: Entity<InputState>,
    cmd_input: Entity<InputState>,
    output_filter: Entity<InputState>,
    os_filter: OsFilter,
    group_filter: Option<String>,
    selected_hosts: HashSet<String>,
    preset: BatchPreset,
    use_winrm: bool,
    winops_ready: bool,
    pending_risk: Option<(BatchRiskAssessment, Vec<BatchTarget>, String)>,
    blocked_risk: Option<BatchRiskAssessment>,
    running: bool,
    cancel: Option<Arc<AtomicBool>>,
    rows: Vec<LiveRow>,
    expanded: HashSet<usize>,
    last_report: Option<BatchReport>,
    _subs: Vec<Subscription>,
}

impl BatchView {
    pub fn new(
        rt: tokio::runtime::Handle,
        prompts: ssh::Prompts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let host_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("batch.search_hosts")));
        let cmd_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("batch.cmd_placeholder")));
        let output_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("batch.filter_output")));

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(
            &host_search,
            window,
            |_, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &output_filter,
            window,
            |_, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &cmd_input,
            window,
            |this, _, ev: &InputEvent, _, cx| match ev {
                InputEvent::Change => {
                    this.pending_risk = None;
                    this.blocked_risk = None;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    if !this.running {
                        this.try_start_selected(cx);
                    }
                }
                _ => {}
            },
        ));

        let me = Self {
            rt,
            prompts,
            host_search,
            cmd_input,
            output_filter,
            os_filter: OsFilter::All,
            group_filter: None,
            selected_hosts: HashSet::new(),
            preset: BatchPreset::LinuxHealthCheck,
            use_winrm: false,
            winops_ready: false,
            pending_risk: None,
            blocked_risk: None,
            running: false,
            cancel: None,
            rows: Vec::new(),
            expanded: HashSet::new(),
            last_report: None,
            _subs: subs,
        };
        let probe = cx
            .background_executor()
            .spawn(async move { ext::resolve_winops_binary().is_some() });
        cx.spawn(async move |this, cx| {
            let ready = probe.await;
            let _ = this.update(cx, |v, cx| {
                if v.winops_ready != ready {
                    v.winops_ready = ready;
                    cx.notify();
                }
            });
        })
        .detach();
        me
    }

    /// Cancels any active batch run (invoked when the tab/pane is closed).
    pub fn cancel_if_running(&mut self, cx: &mut Context<Self>) {
        if let Some(c) = self.cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
        if self.running {
            self.running = false;
            cx.notify();
        }
    }

    pub fn title(&self) -> String {
        t("batch.title").to_string()
    }

    pub fn crumbs(&self) -> String {
        t("batch.title").to_string()
    }

    fn all_hosts_enriched() -> Vec<HostEntry> {
        let cfg = config::get();
        let mut all = cfg.all_hosts();
        for h in &mut all {
            let group = h.group.as_deref().unwrap_or("");
            if !h.production {
                h.production = ssh_term_proto::assets::is_production(
                    &h.tags,
                    group,
                    &cfg.groups,
                    &cfg.tags.production,
                );
            }
        }
        all
    }

    fn filtered_hosts(&self, all: &[HostEntry], cx: &Context<Self>) -> Vec<HostEntry> {
        let q = self.host_search.read(cx).value().trim().to_ascii_lowercase();
        all.iter()
            .filter(|h| {
                let os = h.effective_os();
                let os_ok = match self.os_filter {
                    OsFilter::All => true,
                    OsFilter::Linux => !os.is_windows(),
                    OsFilter::Windows => os.is_windows() || h.winrm_port.is_some() || h.rdp_port.is_some(),
                };
                if !os_ok {
                    return false;
                }
                if let Some(grp) = &self.group_filter {
                    if h.group.as_deref() != Some(grp.as_str()) {
                        return false;
                    }
                }
                if q.is_empty() {
                    return true;
                }
                h.name.to_ascii_lowercase().contains(&q)
                    || h.host.to_ascii_lowercase().contains(&q)
                    || h.group
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&q)
            })
            .cloned()
            .collect()
    }

    fn preset_label(preset: BatchPreset) -> &'static str {
        match preset {
            BatchPreset::CustomCommand => t("batch.preset_custom"),
            BatchPreset::LinuxHealthCheck => t("batch.preset_linux_health"),
            BatchPreset::WindowsHealthCheck => t("batch.preset_win_health"),
            BatchPreset::DiskUsage => t("batch.preset_disk"),
            BatchPreset::ServiceStatus => t("batch.preset_services"),
            BatchPreset::UptimeAndLoad => t("batch.preset_uptime"),
        }
    }

    fn try_start_selected(&mut self, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let all = Self::all_hosts_enriched();
        let targets: Vec<BatchTarget> = all
            .into_iter()
            .filter(|h| self.selected_hosts.contains(&h.name))
            .map(BatchTarget::from_entry)
            .collect();
        self.try_start_targets(targets, false, cx);
    }

    fn try_start_targets(
        &mut self,
        targets: Vec<BatchTarget>,
        confirmed: bool,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty() {
            cx.emit(BatchEvent::Toast(
                crate::ToastKind::Warn,
                t("batch.select_host_first").to_string(),
            ));
            return;
        }
        let cmd = self.cmd_input.read(cx).value().trim().to_string();
        if self.preset == BatchPreset::CustomCommand && cmd.is_empty() {
            cx.emit(BatchEvent::Toast(
                crate::ToastKind::Warn,
                t("batch.enter_command").to_string(),
            ));
            return;
        }

        let risk = batch_ops::assess_batch_risk(self.preset, &cmd, &targets);
        if risk.blocked {
            self.pending_risk = None;
            self.blocked_risk = Some(risk);
            cx.notify();
            return;
        }
        self.blocked_risk = None;
        if risk.requires_confirmation && !confirmed {
            self.pending_risk = Some((risk, targets, cmd));
            cx.notify();
            return;
        }
        self.pending_risk = None;
        self.launch_run(targets, cmd, cx);
    }

    fn launch_run(&mut self, targets: Vec<BatchTarget>, cmd: String, cx: &mut Context<Self>) {
        self.running = true;
        self.last_report = None;
        self.expanded.clear();
        self.rows = targets.iter().cloned().map(LiveRow::pending).collect();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(cancel.clone());

        let cfg = config::get();
        let preset = self.preset;
        let use_winrm = self.use_winrm;
        let known_hosts = cfg.known_hosts_path();
        let all_hosts = cfg.all_hosts();
        let ssh_opts = cfg.ssh_opts();
        let prompts = self.prompts.clone();
        let rt = self.rt.clone();
        let (tx, rx) = flume::unbounded::<BatchUpdate>();

        cx.notify();

        let bg_prep = cx
            .background_executor()
            .spawn(async move { credentials::load_templates() });

        cx.spawn(async move |this, cx| {
            let creds = bg_prep.await;
            let opts = BatchRunOptions {
                preset,
                command: cmd,
                max_concurrency: batch_ops::DEFAULT_MAX_CONCURRENCY,
                per_host_timeout: Duration::from_secs(batch_ops::DEFAULT_PER_HOST_TIMEOUT_SECS),
                known_hosts,
                all_hosts,
                ssh_opts,
                credentials: creds,
                use_winrm_when_configured: use_winrm,
            };
            rt.spawn(async move {
                let _ = batch_ops::run_batch_ssh(targets, opts, prompts, cancel, Some(tx)).await;
            });

            while let Ok(upd) = rx.recv_async().await {
                let keep = this
                    .update(cx, |view, cx| {
                        match upd {
                            BatchUpdate::HostStarted { index, .. } => {
                                if let Some(row) = view.rows.get_mut(index) {
                                    row.status = BatchHostStatus::Running;
                                }
                            }
                            BatchUpdate::HostFinished { index, result } => {
                                let failed = result.status == BatchHostStatus::Failed;
                                if let Some(row) = view.rows.get_mut(index) {
                                    row.apply_result(result);
                                }
                                if failed {
                                    view.expanded.insert(index);
                                }
                            }
                            BatchUpdate::Completed(report) => {
                                let ok = report.ok_count();
                                let fail = report.failed_count();
                                let skip = report.skipped_count();
                                view.running = false;
                                view.cancel = None;
                                view.last_report = Some(report);
                                cx.emit(BatchEvent::Toast(
                                    if fail > 0 {
                                        crate::ToastKind::Warn
                                    } else {
                                        crate::ToastKind::Success
                                    },
                                    tf(
                                        "batch.done_toast",
                                        &[("ok", &ok), ("fail", &fail), ("skip", &skip)],
                                    ),
                                ));
                            }
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !keep {
                    break;
                }
            }
            let _ = this.update(cx, |view, cx| {
                if view.running {
                    view.running = false;
                    view.cancel = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn stop_run(&mut self, cx: &mut Context<Self>) {
        if let Some(c) = &self.cancel {
            c.store(true, Ordering::Relaxed);
        }
        cx.emit(BatchEvent::Toast(
            crate::ToastKind::Info,
            t("batch.stopping").to_string(),
        ));
        cx.notify();
    }

    fn retry_failed(&mut self, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let Some(report) = &self.last_report else {
            return;
        };
        let failed = batch_ops::failed_targets(report);
        if failed.is_empty() {
            return;
        }
        let targets: Vec<BatchTarget> = failed.into_iter().map(BatchTarget::from_entry).collect();
        self.try_start_targets(targets, false, cx);
    }

    fn export_markdown(&self, cx: &mut Context<Self>) {
        let Some(report) = &self.last_report else {
            return;
        };
        let md = batch_ops::export_results_markdown(report);
        cx.write_to_clipboard(ClipboardItem::new_string(md));
        cx.emit(BatchEvent::Toast(
            crate::ToastKind::Success,
            t("batch.exported_md").to_string(),
        ));
    }

    fn export_csv(&self, cx: &mut Context<Self>) {
        let Some(report) = &self.last_report else {
            return;
        };
        let csv = batch_ops::export_results_csv(report);
        cx.write_to_clipboard(ClipboardItem::new_string(csv));
        cx.emit(BatchEvent::Toast(
            crate::ToastKind::Success,
            t("batch.exported_csv").to_string(),
        ));
    }
}

impl Drop for BatchView {
    fn drop(&mut self) {
        if let Some(c) = &self.cancel {
            c.store(true, Ordering::Relaxed);
        }
    }
}

impl Render for BatchView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let th = cur();
        let mono = ui::mono_family();
        let all_hosts = Self::all_hosts_enriched();
        let visible_hosts = self.filtered_hosts(&all_hosts, cx);
        let groups: Vec<String> = all_hosts
            .iter()
            .filter_map(|h| h.group.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        // Compact pill helper (selected state uses selected_bg + accent, NO 2px edge bar).
        let pill = |id: SharedString, label: String, active: bool| {
            div()
                .id(id)
                .h(px(ui::H_COMPACT))
                .px(px(8.))
                .rounded(px(ui::R_MD))
                .border_1()
                .border_color(if active {
                    c(th.accent).opacity(0.45)
                } else {
                    crate::theme::divider()
                })
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(ui::fs_small()))
                .text_color(if active { c(th.accent) } else { c(th.subtext) })
                .when(active, |d| {
                    d.bg(selected_bg()).font_weight(FontWeight::MEDIUM)
                })
                .when(!active, |d| d.hover(|d| d.bg(hover_bg())))
                .child(label)
        };

        // ---- Left Pane: Selectable Host Checklist ----
        let vis_names: Vec<String> = visible_hosts.iter().map(|h| h.name.clone()).collect();
        let os_bar = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .flex_wrap()
            .child(
                pill(
                    "batch-os-all".into(),
                    t("batch.filter_all").to_string(),
                    self.os_filter == OsFilter::All,
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    v.os_filter = OsFilter::All;
                    cx.notify();
                })),
            )
            .child(
                pill(
                    "batch-os-linux".into(),
                    "Linux".into(),
                    self.os_filter == OsFilter::Linux,
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    v.os_filter = OsFilter::Linux;
                    cx.notify();
                })),
            )
            .child(
                pill(
                    "batch-os-win".into(),
                    "Windows".into(),
                    self.os_filter == OsFilter::Windows,
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    v.os_filter = OsFilter::Windows;
                    cx.notify();
                })),
            );

        let mut host_list = div()
            .id("batch-host-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(6.))
            .pb(px(8.));

        if visible_hosts.is_empty() {
            host_list = host_list.child(
                div()
                    .p_4()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.overlay1))
                    .child(t("batch.no_hosts")),
            );
        } else {
            for (i, h) in visible_hosts.iter().enumerate() {
                let checked = self.selected_hosts.contains(&h.name);
                let name_cl = h.name.clone();
                let os_lbl = match h.effective_os() {
                    HostOs::Windows => "Win",
                    HostOs::Macos => "macOS",
                    HostOs::Linux => "Linux",
                    HostOs::Auto => {
                        if h.winrm_port.is_some() || h.rdp_port.is_some() {
                            "Win"
                        } else {
                            "SSH"
                        }
                    }
                };
                host_list = host_list.child(
                    div()
                        .id(("batch-host-row", i))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(ui::R_MD))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .when(checked, |d| d.bg(selected_bg()))
                        .when(!checked, |d| d.hover(|d| d.bg(hover_bg())))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if v.selected_hosts.contains(&name_cl) {
                                v.selected_hosts.remove(&name_cl);
                            } else {
                                v.selected_hosts.insert(name_cl.clone());
                            }
                            v.pending_risk = None;
                            v.blocked_risk = None;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .size(px(16.))
                                .flex_shrink_0()
                                .rounded(px(4.))
                                .border_1()
                                .border_color(if checked {
                                    c(th.accent)
                                } else {
                                    crate::theme::divider()
                                })
                                .bg(if checked {
                                    c(th.accent)
                                } else {
                                    gpui::transparent_black()
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(checked, |d| {
                                    d.child(icon(
                                        IconName::Check,
                                        ui::IC_XS,
                                        crate::theme::on_accent(),
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(px(ui::fs_body()))
                                                .font_weight(if checked {
                                                    FontWeight::MEDIUM
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(if checked {
                                                    c(th.accent)
                                                } else {
                                                    c(th.text)
                                                })
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .whitespace_nowrap()
                                                .child(h.name.clone()),
                                        )
                                        .when(h.production, |d| {
                                            d.child(icon(
                                                IconName::ShieldAlert,
                                                ui::IC_XS,
                                                c(th.warning),
                                            ))
                                        })
                                        .child(ui::tag(os_lbl, c(th.overlay1))),
                                )
                                .child(
                                    div()
                                        .text_size(px(ui::fs_caption()))
                                        .font_family(mono.clone())
                                        .text_color(c(th.overlay1))
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .child(h.host.clone()),
                                ),
                        ),
                );
            }
        }

        let left_panel = div()
            .w(px(270.))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(crate::theme::divider())
            .child(
                div()
                    .p(px(10.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(crate::theme::divider())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c(th.text))
                                    .child(tf(
                                        "batch.selected_count",
                                        &[("n", &self.selected_hosts.len())],
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(
                                        ui::button_sm("batch-sel-all", t("batch.select_all"), 0)
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                for n in &vis_names {
                                                    v.selected_hosts.insert(n.clone());
                                                }
                                                v.pending_risk = None;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        ui::button_sm("batch-sel-clr", t("batch.clear_sel"), 3)
                                            .on_click(cx.listener(|v, _, _, cx| {
                                                v.selected_hosts.clear();
                                                v.pending_risk = None;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(ui::search_field(&self.host_search, false))
                    .child(os_bar)
                    .when(!groups.is_empty(), |d| {
                        let mut row = div().flex().items_center().gap(px(4.)).flex_wrap();
                        row = row.child(
                            pill(
                                "batch-grp-all".into(),
                                t("batch.all_groups").to_string(),
                                self.group_filter.is_none(),
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.group_filter = None;
                                cx.notify();
                            })),
                        );
                        for (gi, grp) in groups.iter().enumerate() {
                            let active = self.group_filter.as_deref() == Some(grp.as_str());
                            let g_cl = grp.clone();
                            row = row.child(
                                pill(SharedString::from(format!("batch-grp-{gi}")), grp.clone(), active)
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.group_filter = Some(g_cl.clone());
                                        cx.notify();
                                    })),
                            );
                        }
                        d.child(row)
                    }),
            )
            .child(host_list);

        // ---- Right Pane: Presets, Command, Risk Banner, Progress & Results ----
        let mut preset_row = div().flex().items_center().gap(px(6.)).flex_wrap();
        for &p in &BatchPreset::ALL {
            let active = self.preset == p;
            preset_row = preset_row.child(
                pill(
                    SharedString::from(format!("batch-preset-{}", p.id())),
                    Self::preset_label(p).to_string(),
                    active,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.preset = p;
                    v.pending_risk = None;
                    v.blocked_risk = None;
                    cx.notify();
                })),
            );
        }

        let has_winrm_selected = all_hosts
            .iter()
            .any(|h| self.selected_hosts.contains(&h.name) && h.winrm_port.is_some());
        let winops_ready = self.winops_ready;
        let failed_n = self
            .last_report
            .as_ref()
            .map(|r| r.failed_count())
            .unwrap_or(0);
        let has_report = self.last_report.is_some();

        let controls = crate::card_layout::sub_card()
            .p_3()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(preset_row)
                    .when(has_winrm_selected && winops_ready, |d| {
                        d.child(
                            pill(
                                "batch-winrm-tog".into(),
                                t("batch.use_winrm").to_string(),
                                self.use_winrm,
                            )
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.use_winrm = !v.use_winrm;
                                cx.notify();
                            })),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(self.preset == BatchPreset::CustomCommand, |d| {
                        d.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(ui::text_field(&self.cmd_input, false)),
                        )
                    })
                    .when(self.preset != BatchPreset::CustomCommand, |d| {
                        let preview_cmd = self
                            .preset
                            .command_for_os(HostOs::Linux, "")
                            .or_else(|| self.preset.command_for_os(HostOs::Windows, ""))
                            .unwrap_or_default();
                        let preview_tip = preview_cmd.clone();
                        d.child(
                            div()
                                .id("batch-preset-preview")
                                .flex_1()
                                .min_w_0()
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(px(ui::R_MD))
                                .bg(sub_bg())
                                .border_1()
                                .border_color(crate::theme::divider())
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .when(!preview_tip.is_empty(), |d| {
                                    d.tooltip(ui::tip(preview_tip))
                                })
                                .child(
                                    div()
                                        .text_size(px(ui::fs_caption()))
                                        .text_color(c(th.subtext))
                                        .child(tf(
                                            "batch.preset_readonly_hint",
                                            &[("name", &Self::preset_label(self.preset))],
                                        )),
                                )
                                .when(!preview_cmd.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .min_w_0()
                                            .font_family(mono.clone())
                                            .text_size(px(ui::fs_caption()))
                                            .text_color(c(th.text))
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(preview_cmd),
                                    )
                                }),
                        )
                    })
                    .child(if self.running {
                        ui::button_sm("batch-stop", t("batch.stop"), 2)
                            .on_click(cx.listener(|v, _, _, cx| v.stop_run(cx)))
                    } else {
                        ui::button_sm("batch-run", t("batch.run"), 1)
                            .on_click(cx.listener(|v, _, _, cx| v.try_start_selected(cx)))
                    })
                    .when(!self.running && failed_n > 0, |d| {
                        d.child(
                            ui::button_sm("batch-retry", t("batch.retry_failed"), 0)
                                .on_click(cx.listener(|v, _, _, cx| v.retry_failed(cx))),
                        )
                    })
                    .when(has_report, |d| {
                        d.child(
                            ui::button_sm("batch-exp-md", t("batch.export_md"), 0)
                                .on_click(cx.listener(|v, _, _, cx| v.export_markdown(cx))),
                        )
                        .child(
                            ui::button_sm("batch-exp-csv", t("batch.export_csv"), 0)
                                .on_click(cx.listener(|v, _, _, cx| v.export_csv(cx))),
                        )
                    }),
            );

        // Risk banners
        let blocked_banner = self.blocked_risk.clone().map(|risk| {
            div()
                .p_3()
                .rounded(px(ui::R_SUB))
                .bg(c(th.error).opacity(0.12))
                .border_1()
                .border_color(c(th.error).opacity(0.55))
                .flex()
                .items_center()
                .gap_2()
                .child(icon(IconName::ShieldAlert, ui::IC_MD, c(th.error)))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(ui::fs_body()))
                        .text_color(c(th.error))
                        .whitespace_normal()
                        .child(tf("batch.risk_blocked", &[("reason", &risk.reason)])),
                )
        });

        let confirm_banner = self.pending_risk.clone().map(|(risk, targets, cmd)| {
            div()
                .p_3()
                .rounded(px(ui::R_SUB))
                .bg(c(th.warning).opacity(0.12))
                .border_1()
                .border_color(c(th.warning).opacity(0.6))
                .flex()
                .items_center()
                .gap_3()
                .child(icon(IconName::TriangleAlert, ui::IC_MD, c(th.warning)))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(ui::fs_body()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(th.text))
                                .child(t("batch.risk_confirm_title")),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.subtext))
                                .whitespace_normal()
                                .child(risk.reason),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(ui::button("batch-risk-cancel", t("ui.cancel"), 0).on_click(
                            cx.listener(|v, _, _, cx| {
                                v.pending_risk = None;
                                cx.notify();
                            }),
                        ))
                        .child(
                            ui::button("batch-risk-ok", t("batch.confirm_run"), 2).on_click(
                                cx.listener(move |v, _, _, cx| {
                                    if v.running {
                                        return;
                                    }
                                    v.pending_risk = None;
                                    v.launch_run(targets.clone(), cmd.clone(), cx);
                                }),
                            ),
                        ),
                )
        });

        // Progress bar + keyword filter
        let total = self.rows.len();
        let ok_c = self
            .rows
            .iter()
            .filter(|r| r.status == BatchHostStatus::Ok)
            .count();
        let fail_c = self
            .rows
            .iter()
            .filter(|r| r.status == BatchHostStatus::Failed)
            .count();
        let skip_c = self
            .rows
            .iter()
            .filter(|r| r.status == BatchHostStatus::Skipped)
            .count();
        let done_c = ok_c + fail_c + skip_c;
        let frac = if total > 0 {
            (done_c as f32 / total as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };

        let all_expanded = total > 0 && self.expanded.len() >= total;
        let progress_strip = (total > 0).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(th.text))
                                .child(format!("{done_c} / {total}")),
                        )
                        .child(ui::tag(format!("OK {ok_c}"), c(th.success)))
                        .when(fail_c > 0, |d| {
                            d.child(ui::tag(
                                format!("{} {fail_c}", t("batch.status_failed")),
                                c(th.error),
                            ))
                        })
                        .when(skip_c > 0, |d| {
                            d.child(ui::tag(
                                format!("{} {skip_c}", t("batch.status_skipped")),
                                c(th.overlay1),
                            ))
                        })
                        .child(div().flex_1())
                        .child(
                            ui::button_sm(
                                "batch-toggle-all",
                                if all_expanded {
                                    t("batch.collapse_all")
                                } else {
                                    t("batch.expand_all")
                                },
                                3,
                            )
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if all_expanded {
                                    v.expanded.clear();
                                } else {
                                    v.expanded = (0..v.rows.len()).collect();
                                }
                                cx.notify();
                            })),
                        )
                        .child(
                            div()
                                .w(px(200.))
                                .child(ui::search_field(&self.output_filter, false)),
                        ),
                )
                .child(
                    div()
                        .h(px(5.))
                        .w_full()
                        .rounded_full()
                        .bg(hover_bg())
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(if fail_c > 0 { c(th.warning) } else { c(th.accent) })
                                .w(gpui::relative(frac)),
                        ),
                )
        });

        // Results list
        let out_q = self
            .output_filter
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let mut results_list = div()
            .id("batch-results")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pb(px(12.));

        if self.rows.is_empty() {
            results_list = results_list.child(ui::empty_state(
                IconName::ListChecks,
                t("batch.empty_hint"),
                None,
                vec![],
                true,
            ));
        } else {
            let mut shown_rows = 0usize;
            for (i, row) in self.rows.iter().enumerate() {
                if !out_q.is_empty() {
                    let hay_match = row.target.host_name.to_ascii_lowercase().contains(&out_q)
                        || row.target.host_addr.to_ascii_lowercase().contains(&out_q)
                        || row.stdout.to_ascii_lowercase().contains(&out_q)
                        || row.stderr.to_ascii_lowercase().contains(&out_q)
                        || row
                            .error
                            .as_deref()
                            .unwrap_or("")
                            .to_ascii_lowercase()
                            .contains(&out_q);
                    if !hay_match {
                        continue;
                    }
                }
                shown_rows += 1;
                let is_exp = self.expanded.contains(&i);
                let (st_lbl, st_col, st_ic) = match row.status {
                    BatchHostStatus::Pending => {
                        (t("batch.status_pending"), c(th.overlay1), IconName::Clock)
                    }
                    BatchHostStatus::Running => (
                        t("batch.status_running"),
                        c(th.accent),
                        IconName::LoaderCircle,
                    ),
                    BatchHostStatus::Ok => {
                        (t("batch.status_ok"), c(th.success), IconName::CircleCheck)
                    }
                    BatchHostStatus::Failed => {
                        (t("batch.status_failed"), c(th.error), IconName::CircleAlert)
                    }
                    BatchHostStatus::Skipped => {
                        (t("batch.status_skipped"), c(th.overlay1), IconName::Minus)
                    }
                };
                let copy_text = {
                    let mut s = String::new();
                    if !row.stdout.is_empty() {
                        s.push_str(&row.stdout);
                    }
                    if !row.stderr.is_empty() {
                        if !s.is_empty() {
                            s.push_str("\n--- stderr ---\n");
                        }
                        s.push_str(&row.stderr);
                    }
                    if let Some(e) = &row.error {
                        if s.is_empty() {
                            s.push_str(e);
                        }
                    }
                    s
                };
                let st_icon_el: AnyElement = if row.status == BatchHostStatus::Running {
                    ui::spinning_icon(("batch-sp", i), st_ic, ui::IC_SM, st_col).into_any_element()
                } else {
                    icon(st_ic, ui::IC_SM, st_col).into_any_element()
                };
                let has_body = !row.stdout.is_empty()
                    || !row.stderr.is_empty()
                    || row.error.is_some();

                let mut card = crate::card_layout::sub_card()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id(("batch-res-hdr", i))
                            .px_3()
                            .py(px(8.))
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .hover(|d| d.bg(hover_bg()))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if v.expanded.contains(&i) {
                                    v.expanded.remove(&i);
                                } else {
                                    v.expanded.insert(i);
                                }
                                cx.notify();
                            }))
                            .child(icon(
                                if is_exp {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                },
                                ui::IC_XS,
                                c(th.overlay1),
                            ))
                            .child(st_icon_el)
                            .child(
                                div()
                                    .min_w_0()
                                    .max_w(px(220.))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c(th.text))
                                    .child(row.target.host_name.clone()),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_size(px(ui::fs_caption()))
                                    .font_family(mono.clone())
                                    .text_color(c(th.overlay1))
                                    .child(row.target.host_addr.clone()),
                            )
                            .child(ui::tag(st_lbl, st_col))
                            .when_some(row.exit_code, |d, code| {
                                d.child(ui::tag(
                                    format!("exit {code}"),
                                    if code == 0 { c(th.success) } else { c(th.error) },
                                ))
                            })
                            .when(row.duration_ms > 0, |d| {
                                d.child(
                                    div()
                                        .text_size(px(ui::fs_caption()))
                                        .font_family(mono.clone())
                                        .text_color(c(th.overlay1))
                                        .child(format!("{}ms", row.duration_ms)),
                                )
                            })
                            .child(div().flex_1())
                            .when(!copy_text.is_empty(), |d| {
                                d.child(
                                    ui::button_sm(("batch-cp", i), t("batch.copy"), 3)
                                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            cx.stop_propagation();
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_text.clone(),
                                            ));
                                            cx.emit(BatchEvent::Toast(
                                                crate::ToastKind::Success,
                                                t("batch.copied").to_string(),
                                            ));
                                        })),
                                )
                            }),
                    );

                if is_exp {
                    let mut body = div()
                        .px_3()
                        .pb_3()
                        .pt_2()
                        .border_t_1()
                        .border_color(crate::theme::divider())
                        .flex()
                        .flex_col()
                        .gap_2();
                    if let Some(err) = &row.error {
                        body = body.child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.error))
                                .whitespace_normal()
                                .child(err.clone()),
                        );
                    }
                    if !row.stdout.is_empty() {
                        body = body.child(
                            div()
                                .id(("batch-stdout", i))
                                .max_h(px(280.))
                                .overflow_y_scroll()
                                .p_2()
                                .rounded(px(ui::R_SM))
                                .bg(sub_bg())
                                .font_family(mono.clone())
                                .text_size(px(ui::fs_mono()))
                                .text_color(c(th.text))
                                .whitespace_normal()
                                .child(row.stdout.clone()),
                        );
                    }
                    if !row.stderr.is_empty() {
                        body = body.child(
                            div()
                                .id(("batch-stderr", i))
                                .max_h(px(280.))
                                .overflow_y_scroll()
                                .p_2()
                                .rounded(px(ui::R_SM))
                                .bg(c(th.error).opacity(0.08))
                                .font_family(mono.clone())
                                .text_size(px(ui::fs_mono()))
                                .text_color(c(th.error))
                                .whitespace_normal()
                                .child(row.stderr.clone()),
                        );
                    }
                    if !has_body {
                        body = body.child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.overlay1))
                                .child(t("batch.no_output")),
                        );
                    }
                    card = card.child(body);
                }

                results_list = results_list.child(card);
            }
            if shown_rows == 0 {
                results_list = results_list.child(ui::empty_state(
                    IconName::Search,
                    t("batch.no_filter_match"),
                    None,
                    vec![],
                    true,
                ));
            }
        }

        let right_panel = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .p_3()
            .flex()
            .flex_col()
            .gap_3()
            .child(controls)
            .children(blocked_banner)
            .children(confirm_banner)
            .children(progress_strip)
            .child(results_list);

        div()
            .size_full()
            .min_h_0()
            .flex()
            .child(left_panel)
            .child(right_panel)
    }
}
