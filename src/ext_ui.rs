//! 扩展管理：基于 Extensions v2 目录列出已安装与可用的扩展包（WASM 与 Sidecar），
//! 支持远程下载（带进度与取消）、离线本地包导入、更新与卸载。
//! 同一个实体同时嵌在工具面板与设置页「模块与扩展」里。
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use gpui::{div, prelude::*, px, Context, Entity, EventEmitter, FontWeight, SharedString, Window};
use gpui_component::input::{InputEvent, InputState};
use ssh_term_proto::ext::{
    self, CatalogEntry, ExtCatalog, ExtDataSource, ExtKind, ExtSource, InstalledExt,
};
use ssh_term_proto::i18n::{t, tf};
use ssh_term_proto::updater::Progress;

use crate::config;
use crate::theme::{c, cur};
use crate::ui::{self, icon, IconName};

pub enum ExtEvent {
    Changed,
    Toast(crate::ToastKind, String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum JobPhase {
    #[default]
    Downloading,
    Importing,
    Uninstalling,
}

#[derive(Default)]
struct Job {
    prog: Arc<Progress>,
    phase: JobPhase,
    err: Option<String>,
}

pub struct ExtManager {
    catalog: ExtCatalog,
    installed: Vec<InstalledExt>,
    fetched: bool,
    loading: bool,
    refresh_seq: u64,
    catalog_err: Option<String>,
    jobs: HashMap<String, Job>,
    running: Vec<String>,
    pending: Vec<String>,
    ticking: bool,
    custom_url_input: Option<Entity<InputState>>,
    last_synced_ext_url: String,
    source_dropdown: bool,
    source_anchor: Rc<Cell<Option<gpui::Bounds<gpui::Pixels>>>>,
    source_at: Option<gpui::Point<gpui::Pixels>>,
    _subs: Vec<gpui::Subscription>,
}

impl EventEmitter<ExtEvent> for ExtManager {}

pub(crate) fn human_size(n: u64) -> String {
    if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1u64 << 20) as f64)
    } else {
        format!("{} KB", n.div_ceil(1024))
    }
}

pub(crate) fn entry_display_name(entry: &CatalogEntry) -> String {
    let translated = ext::pack_name(&entry.id);
    if translated != entry.id {
        translated
    } else {
        entry.display_name()
    }
}

pub(crate) fn entry_description(entry: &CatalogEntry) -> String {
    let key = format!("ext.{}_desc", entry.id);
    let tr = t(&key);
    if tr != key {
        tr.to_string()
    } else {
        entry.description.clone()
    }
}

impl ExtManager {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let catalog = ext::cached_catalog();
        let fetched = catalog.published_at.is_some()
            || catalog
                .extensions
                .iter()
                .any(|e| e.is_downloadable(ext::current_target_triple()));
        let mut me = ExtManager {
            catalog,
            installed: Vec::new(),
            fetched,
            loading: false,
            refresh_seq: 0,
            catalog_err: None,
            jobs: HashMap::new(),
            running: vec![],
            pending: vec![],
            ticking: false,
            custom_url_input: None,
            last_synced_ext_url: config::get().general.ext_url.clone(),
            source_dropdown: false,
            source_anchor: Rc::new(Cell::new(None)),
            source_at: None,
            _subs: Vec::new(),
        };
        me.refresh_installed_async(cx);
        me
    }

    /// Enqueues pending extension IDs (written by Windows Base NSIS installer) using an
    /// already-loaded `installed` snapshot so already-installed/bundled packs are skipped.
    pub fn enqueue_pending_with_installed(
        &mut self,
        ids: Vec<String>,
        installed: Vec<InstalledExt>,
        cx: &mut Context<Self>,
    ) {
        self.installed = installed;
        let mut to_install: Vec<String> = Vec::new();
        for id in ids {
            let trimmed = id.trim();
            if trimmed.is_empty() || to_install.iter().any(|x| x == trimmed) {
                continue;
            }
            if !self.installed.iter().any(|i| i.id == trimmed) {
                to_install.push(trimmed.to_string());
            }
        }
        if to_install.is_empty() {
            return;
        }
        let names: Vec<String> = to_install
            .iter()
            .map(|id| {
                self.catalog
                    .find(id)
                    .map(entry_display_name)
                    .unwrap_or_else(|| ext::pack_name(id))
            })
            .collect();
        cx.emit(ExtEvent::Toast(
            crate::ToastKind::Info,
            tf("ext.pending_toast", &[("list", &names.join(", "))]),
        ));
        for id in to_install {
            self.install(&id, cx);
        }
    }

    /// Switches the active extension data source (`GitHub` / `Gitee` / `Custom`), persists it
    /// to config, and immediately triggers an asynchronous catalog refresh.
    pub fn set_source(&mut self, src: ExtDataSource, cx: &mut Context<Self>) {
        if let Some(e) = config::update(|s| s.general.ext_source = src) {
            cx.emit(ExtEvent::Toast(crate::ToastKind::Error, e));
            return;
        }
        self.refresh_force(cx);
    }

    /// Saves a custom catalog URL, switches to `ExtDataSource::Custom`, and refreshes the catalog.
    pub fn apply_custom_url(&mut self, url: String, cx: &mut Context<Self>) {
        let trimmed = url.trim().to_string();
        if let Some(e) = config::update(|s| {
            s.general.ext_source = ExtDataSource::Custom;
            s.general.ext_url = trimmed.clone();
        }) {
            cx.emit(ExtEvent::Toast(crate::ToastKind::Error, e));
            return;
        }
        self.last_synced_ext_url = trimmed;
        self.refresh_force(cx);
    }

    /// Re-scan installed extensions on the background executor and update the cached slice.
    pub fn refresh_installed_async(&mut self, cx: &mut Context<Self>) {
        let task = cx.background_executor().spawn(async move { ext::list_installed() });
        cx.spawn(async move |this, cx| {
            let list = task.await;
            let _ = this.update(cx, |m, cx| {
                m.installed = list;
                cx.notify();
            });
        })
        .detach();
    }

    pub fn catalog(&self) -> &ExtCatalog {
        &self.catalog
    }

    pub fn installed_list(&self) -> &[InstalledExt] {
        &self.installed
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    pub fn catalog_err(&self) -> Option<&str> {
        self.catalog_err.as_deref()
    }

    pub fn busy(&self, id: &str) -> bool {
        self.running.iter().any(|x| x == id) || self.pending.iter().any(|x| x == id)
    }

    pub fn importing(&self, id: &str) -> bool {
        self.running.iter().any(|x| x == id)
            && self
                .jobs
                .get(id)
                .is_some_and(|j| j.phase == JobPhase::Importing)
    }

    pub fn uninstalling(&self, id: &str) -> bool {
        self.running.iter().any(|x| x == id)
            && self
                .jobs
                .get(id)
                .is_some_and(|j| j.phase == JobPhase::Uninstalling)
    }

    pub fn job_error(&self, id: &str) -> Option<&str> {
        self.jobs.get(id).and_then(|j| j.err.as_deref())
    }

    /// 下载进度（0..=1），没有在下载时为 None。
    pub fn progress(&self, id: &str) -> Option<f32> {
        if !self.busy(id) || self.importing(id) || self.uninstalling(id) {
            return None;
        }
        let p = &self.jobs.get(id)?.prog;
        let (d, tot) = (
            p.done.load(Ordering::Relaxed),
            p.total.load(Ordering::Relaxed),
        );
        Some(if tot == 0 {
            0.
        } else {
            (d as f32 / tot as f32).min(1.)
        })
    }

    pub fn progress_bytes(&self, id: &str) -> Option<(u64, u64)> {
        if !self.busy(id) || self.importing(id) || self.uninstalling(id) {
            return None;
        }
        let p = &self.jobs.get(id)?.prog;
        Some((
            p.done.load(Ordering::Relaxed),
            p.total.load(Ordering::Relaxed),
        ))
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.refresh_force(cx);
    }

    /// Immediately fetches the catalog from the active [`ExtDataSource`], superseding any
    /// previous in-flight catalog request.
    pub fn refresh_force(&mut self, cx: &mut Context<Self>) {
        self.refresh_seq = self.refresh_seq.wrapping_add(1);
        let seq = self.refresh_seq;
        self.loading = true;
        self.catalog_err = None;
        cx.notify();
        let g = config::get().general.clone();
        let source = g.ext_source;
        let custom_url = g.custom_ext_url();
        let task = cx.background_executor().spawn(async move {
            let res = ext::fetch_catalog_for_source(source, custom_url.as_deref());
            let installed = ext::list_installed();
            (res, installed)
        });
        cx.spawn(async move |this, cx| {
            let (r, installed) = task.await;
            let _ = this.update(cx, |m, cx| {
                if m.refresh_seq != seq {
                    return;
                }
                m.loading = false;
                m.installed = installed;
                match r {
                    Ok(cat) => {
                        m.catalog = cat;
                        m.fetched = true;
                        for id in std::mem::take(&mut m.pending) {
                            m.start_by_id(&id, cx);
                        }
                    }
                    Err(e) => {
                        m.catalog_err = Some(e.clone());
                        for id in std::mem::take(&mut m.pending) {
                            m.jobs.insert(
                                id,
                                Job {
                                    err: Some(e.clone()),
                                    ..Default::default()
                                },
                            );
                        }
                    }
                }
                cx.emit(ExtEvent::Changed);
                cx.notify();
            });
        })
        .detach();
    }

    /// 按 id 安装或更新。本地目录缺少下载地址时先刷新远程目录。
    pub fn install(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.busy(id) {
            return;
        }
        let target = ext::current_target_triple();
        if let Some(entry) = self.catalog.find(id).cloned() {
            if entry.is_downloadable(target) && !self.loading {
                self.install_entry(entry, cx);
                return;
            }
        }
        self.pending.push(id.to_string());
        self.jobs.insert(id.to_string(), Job::default());
        self.refresh(cx);
        cx.notify();
    }

    fn start_by_id(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(entry) = self.catalog.find(id).cloned() else {
            self.jobs.insert(
                id.to_string(),
                Job {
                    err: Some(t("ext.err_not_in_index").to_string()),
                    ..Default::default()
                },
            );
            return;
        };
        if !entry.is_downloadable(ext::current_target_triple()) {
            self.jobs.insert(
                id.to_string(),
                Job {
                    err: Some(t("ext.err_not_downloadable").to_string()),
                    ..Default::default()
                },
            );
            return;
        }
        self.install_entry(entry, cx);
    }

    /// 下载并安装指定的 v2 目录条目。
    pub fn install_entry(&mut self, entry: CatalogEntry, cx: &mut Context<Self>) {
        let id = entry.id.clone();
        if self.busy(&id) {
            return;
        }
        if !entry.is_downloadable(ext::current_target_triple()) {
            self.jobs.insert(
                id,
                Job {
                    err: Some(t("ext.err_not_downloadable").to_string()),
                    ..Default::default()
                },
            );
            cx.notify();
            return;
        }
        let prog = Arc::new(Progress::default());
        self.jobs.insert(
            id.clone(),
            Job {
                prog: prog.clone(),
                phase: JobPhase::Downloading,
                err: None,
            },
        );
        self.running.push(id.clone());
        let display_name = entry_display_name(&entry);
        let source = config::get().general.ext_source;
        let task = cx.background_executor().spawn(async move {
            // `install_remote_for_source` tries the preferred source + mirrors and calls `ext::reload()` internally.
            let res = ext::install_remote_for_source(&entry, source, &prog);
            let installed = ext::list_installed();
            (res, installed)
        });
        cx.spawn(async move |this, cx| {
            let (r, installed) = task.await;
            let _ = this.update(cx, |m, cx| {
                m.running.retain(|x| *x != id);
                m.installed = installed;
                match r {
                    Ok(_) => {
                        m.jobs.remove(&id);
                        cx.emit(ExtEvent::Toast(
                            crate::ToastKind::Success,
                            tf("ext.installed_toast", &[("name", &display_name)]),
                        ));
                    }
                    Err(e) => {
                        let cancelled = e == "cancelled";
                        let msg = if cancelled {
                            t("ext.cancelled").to_string()
                        } else {
                            e
                        };
                        if let Some(j) = m.jobs.get_mut(&id) {
                            j.err = Some(msg.clone());
                        }
                        if !cancelled {
                            cx.emit(ExtEvent::Toast(
                                crate::ToastKind::Error,
                                tf(
                                    "ext.install_failed_toast",
                                    &[("name", &display_name), ("e", &msg)],
                                ),
                            ));
                        }
                    }
                }
                cx.emit(ExtEvent::Changed);
                cx.notify();
            });
        })
        .detach();
        self.tick(cx);
    }

    /// 打开文件选择器，从本地离线导入 `.wasm` / `.zip` / 原生扩展二进制。
    pub fn import_local(&mut self, id: String, kind: ExtKind, cx: &mut Context<Self>) {
        if self.busy(&id) {
            return;
        }
        let display_name = self
            .catalog
            .find(&id)
            .map(entry_display_name)
            .unwrap_or_else(|| ext::pack_name(&id));
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            // Re-check `busy(&id)` after the async file picker returns to prevent racing with
            // another install/import/uninstall started while the dialog was open.
            let acquired = this
                .update(cx, |m, cx| {
                    if m.busy(&id) {
                        return false;
                    }
                    m.jobs.insert(
                        id.clone(),
                        Job {
                            prog: Arc::new(Progress::default()),
                            phase: JobPhase::Importing,
                            err: None,
                        },
                    );
                    m.running.push(id.clone());
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !acquired {
                return;
            }
            let id_bg = id.clone();
            let (res, installed) = cx
                .background_executor()
                .spawn(async move {
                    // `install_local_package` calls `ext::reload()` internally on success.
                    let out = ext::install_local_package(&id_bg, kind, &path);
                    let list = ext::list_installed();
                    (out, list)
                })
                .await;
            let _ = this.update(cx, |m, cx| {
                m.running.retain(|x| *x != id);
                m.installed = installed;
                match res {
                    Ok(_) => {
                        m.jobs.remove(&id);
                        cx.emit(ExtEvent::Toast(
                            crate::ToastKind::Success,
                            tf("ext.imported_toast", &[("name", &display_name)]),
                        ));
                    }
                    Err(e) => {
                        m.jobs.insert(
                            id.clone(),
                            Job {
                                prog: Arc::new(Progress::default()),
                                phase: JobPhase::Importing,
                                err: Some(e.clone()),
                            },
                        );
                        cx.emit(ExtEvent::Toast(
                            crate::ToastKind::Error,
                            tf("ext.import_failed_toast", &[("e", &e)]),
                        ));
                    }
                }
                cx.emit(ExtEvent::Changed);
                cx.notify();
            });
        })
        .detach();
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        if self.ticking {
            return;
        }
        self.ticking = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let go = this
                .update(cx, |m, cx| {
                    cx.notify();
                    let more = !m.running.is_empty();
                    if !more {
                        m.ticking = false;
                    }
                    more
                })
                .unwrap_or(false);
            if !go {
                break;
            }
        })
        .detach();
    }

    pub fn cancel(&mut self, id: &str) {
        if let Some(j) = self.jobs.get(id) {
            j.prog.cancel.store(true, Ordering::Relaxed);
        }
        self.pending.retain(|x| x != id);
    }

    pub fn uninstall(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.busy(id) {
            return;
        }
        let id = id.to_string();
        let display_name = self
            .catalog
            .find(&id)
            .map(entry_display_name)
            .unwrap_or_else(|| ext::pack_name(&id));
        self.jobs.insert(
            id.clone(),
            Job {
                prog: Arc::new(Progress::default()),
                phase: JobPhase::Uninstalling,
                err: None,
            },
        );
        self.running.push(id.clone());
        cx.notify();
        let id_bg = id.clone();
        let task = cx.background_executor().spawn(async move {
            // `uninstall_extension` calls `ext::reload()` internally on success.
            let res = ext::uninstall_extension(&id_bg);
            let list = ext::list_installed();
            (res, list)
        });
        cx.spawn(async move |this, cx| {
            let (res, installed) = task.await;
            let _ = this.update(cx, |m, cx| {
                m.running.retain(|x| *x != id);
                m.installed = installed;
                match res {
                    Ok(()) => {
                        m.jobs.remove(&id);
                        cx.emit(ExtEvent::Toast(
                            crate::ToastKind::Success,
                            tf("ext.uninstalled_toast", &[("name", &display_name)]),
                        ));
                    }
                    Err(e) => {
                        m.jobs.insert(
                            id.clone(),
                            Job {
                                prog: Arc::new(Progress::default()),
                                phase: JobPhase::Uninstalling,
                                err: Some(e.clone()),
                            },
                        );
                        cx.emit(ExtEvent::Toast(crate::ToastKind::Error, e));
                    }
                }
                cx.emit(ExtEvent::Changed);
                cx.notify();
            });
        })
        .detach();
    }

    fn compact_row(
        &self,
        entry: &CatalogEntry,
        inst: Option<&InstalledExt>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let th = cur();
        let id = entry.id.clone();
        let target = ext::current_target_triple();
        let downloadable = entry.is_downloadable(target);
        let prog = self.progress(&id);
        let importing = self.importing(&id);
        let uninstalling = self.uninstalling(&id);
        let err = self.job_error(&id).map(str::to_string);
        let has_update = inst.is_some_and(|ins| {
            downloadable && ssh_term_proto::update::is_newer(&entry.version, &ins.version)
        });
        let status = if importing {
            t("ext.importing").to_string()
        } else if uninstalling {
            t("ext.uninstalling").to_string()
        } else if let Some((d, tot)) = self.progress_bytes(&id) {
            if tot > 0 {
                format!(
                    "{} · {} / {}",
                    t("ext.downloading"),
                    human_size(d),
                    human_size(tot)
                )
            } else {
                t("ext.preparing").to_string()
            }
        } else if let Some(ins) = inst {
            if ins.source == ExtSource::Bundled {
                format!("{} · {}", t("ext.source_bundled"), ins.version)
            } else if has_update {
                tf("ext.update_to", &[("v", &ins.version), ("n", &entry.version)])
            } else {
                tf("ext.installed_v", &[("v", &ins.version)])
            }
        } else if downloadable {
            let sz = entry.effective_size(target);
            if sz > 0 {
                format!(
                    "{} · {}",
                    tf("ext.available_v", &[("v", &entry.version)]),
                    human_size(sz)
                )
            } else {
                tf("ext.available_v", &[("v", &entry.version)])
            }
        } else {
            t("ext.not_installed").to_string()
        };

        let mut actions = div().flex().items_center().gap_1();
        let key = |s: &str| SharedString::from(format!("ext-{s}-{id}"));
        if prog.is_some() {
            let i = id.clone();
            actions = actions.child(ui::button_sm(key("cancel"), t("ui.cancel"), 0).on_click(
                cx.listener(move |m, _, _w, cx| {
                    m.cancel(&i);
                    cx.notify();
                }),
            ));
        } else if !importing && !uninstalling {
            match inst {
                None => {
                    if downloadable {
                        let e_cl = entry.clone();
                        actions = actions.child(
                            ui::button_sm(key("get"), t("ext.download"), 1)
                                .on_click(cx.listener(move |m, _, _w, cx| {
                                    m.install_entry(e_cl.clone(), cx);
                                })),
                        );
                    }
                    let id_imp = id.clone();
                    let kind = entry.kind;
                    actions = actions.child(
                        ui::button_sm(key("imp"), t("ext.import_local"), 0).on_click(cx.listener(
                            move |m, _, _w, cx| m.import_local(id_imp.clone(), kind, cx),
                        )),
                    );
                }
                Some(ins) => {
                    if has_update {
                        let e_cl = entry.clone();
                        actions = actions.child(
                            ui::button_sm(key("upd"), t("ext.update"), 1)
                                .on_click(cx.listener(move |m, _, _w, cx| {
                                    m.install_entry(e_cl.clone(), cx);
                                })),
                        );
                    }
                    if ins.source != ExtSource::Bundled {
                        let i = id.clone();
                        actions = actions.child(
                            ui::button_sm(key("rm"), t("ext.uninstall"), 3)
                                .on_click(cx.listener(move |m, _, _w, cx| m.uninstall(&i, cx))),
                        );
                    }
                }
            }
        }

        let tools: Vec<String> = ext::KNOWN
            .iter()
            .find(|k| k.0 == id)
            .map(|k| {
                k.2.iter()
                    .map(|x| t(&format!("tools.{x}")).to_string())
                    .collect()
            })
            .unwrap_or_else(|| {
                ext::installed()
                    .into_iter()
                    .find(|i| i.manifest.id == id)
                    .map(|i| i.manifest.tools.into_iter().map(|t| t.name).collect())
                    .unwrap_or_default()
            });

        div()
            .id(key("row"))
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_1()
            .border_b_1()
            .border_color(crate::theme::divider())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon(
                        match (entry.kind, inst.is_some()) {
                            (ExtKind::Sidecar, _) => IconName::Cpu,
                            (ExtKind::Wasm, true) => IconName::Package,
                            (ExtKind::Wasm, false) => IconName::CloudDownload,
                        },
                        ui::IC_MD,
                        c(if inst.is_some() {
                            th.accent
                        } else {
                            th.overlay1
                        }),
                    ))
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
                                    .gap_1()
                                    .child(
                                        ui::row_title(entry_display_name(entry))
                                            .font_weight(FontWeight::MEDIUM),
                                    )
                                    .when(entry.kind == ExtKind::Sidecar, |d| {
                                        d.child(ui::tag(t("ext.kind_sidecar"), c(th.accent)))
                                    }),
                            )
                            .child(ui::row_meta(status)),
                    )
                    .child(actions),
            )
            .when(!tools.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.subtext))
                        .child(tools.join(" · ")),
                )
            })
            .when_some(prog, |d, p| {
                d.child(
                    div()
                        .h(px(4.))
                        .w_full()
                        .rounded_full()
                        .bg(crate::theme::hover_bg())
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(c(th.accent))
                                .w(gpui::relative(p.max(0.02))),
                        ),
                )
            })
            .when_some(err, |d, e| {
                d.child(
                    div()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.error))
                        .child(e),
                )
            })
            .into_any_element()
    }
}

/// Compact view embedded in the left Tools sidebar (`tools_ui.rs`).
impl Render for ExtManager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let th = cur();
        let g = config::get().general.clone();
        let source = g.ext_source;
        let resolved_url = g.effective_ext_catalog_url();

        if self.custom_url_input.is_none() {
            let init_url = g.ext_url.clone();
            self.last_synced_ext_url = init_url.clone();
            let inp = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(ext::GITHUB_CATALOG_URL)
                    .default_value(init_url)
            });
            self._subs.push(cx.subscribe_in(
                &inp,
                window,
                |this, st, ev: &InputEvent, _w, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. }) {
                        let url = st.read(cx).value().to_string();
                        this.apply_custom_url(url, cx);
                    }
                },
            ));
            self.custom_url_input = Some(inp);
        }
        let custom_inp = self.custom_url_input.clone().unwrap();
        if g.ext_url != self.last_synced_ext_url {
            self.last_synced_ext_url = g.ext_url.clone();
            let synced = g.ext_url.clone();
            custom_inp.update(cx, |s, cx| s.set_value(synced, window, cx));
        }

        let source_opts = [
            (ExtDataSource::Github, t("ext.source_github"), "github.com"),
            (ExtDataSource::Gitee, t("ext.source_gitee"), "gitee.com"),
            (ExtDataSource::Custom, t("ext.source_custom"), "URL"),
        ];
        let cur_source_label = source_opts
            .iter()
            .find(|(s, _, _)| *s == source)
            .map(|(_, l, _)| *l)
            .unwrap_or_else(|| t("ext.source_github"));
        let src_open = self.source_dropdown;
        let src_record = self.source_anchor.clone();
        let src_btn = div()
            .id("ext-src-select")
            .w_full()
            .h(px(ui::H_DEFAULT))
            .px(px(10.))
            .rounded(px(ui::R_MD))
            .cursor_pointer()
            .bg(c(th.surface0))
            .border_1()
            .border_color(if src_open {
                c(th.accent)
            } else {
                crate::theme::divider()
            })
            .hover(|s| s.bg(crate::theme::hover_bg()))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.))
            .on_click(cx.listener(|m, ev: &gpui::ClickEvent, _, cx| {
                m.source_at = Some(ev.position());
                m.source_dropdown = !m.source_dropdown;
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .child(icon(IconName::Globe, ui::IC_XS, c(th.accent)))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ui::fs_small()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(th.text))
                            .child(cur_source_label),
                    ),
            )
            .child(icon(
                if src_open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                },
                ui::IC_XS,
                c(th.overlay1),
            ));
        let mut source_select = div().relative().w_full().child(
            div()
                .w_full()
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(b) = bounds.first().copied() {
                        src_record.set(Some(b));
                    }
                })
                .child(src_btn),
        );
        if src_open {
            let b = self.source_anchor.get().unwrap_or_else(|| {
                let p = self
                    .source_at
                    .unwrap_or_else(|| gpui::point(px(80.), px(120.)));
                gpui::Bounds::new(p, gpui::size(px(220.), px(ui::H_DEFAULT)))
            });
            let menu_w = f32::from(b.size.width).max(200.);
            let mut pop = ui::popover()
                .id("ext-src-menu")
                .occlude()
                .w(px(menu_w))
                .p(px(5.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .on_mouse_down_out(cx.listener(|m, _, _, cx| {
                    m.source_dropdown = false;
                    cx.notify();
                }));
            for (idx, (src_val, lbl, hint)) in source_opts.iter().enumerate() {
                let active = *src_val == source;
                let next = *src_val;
                pop = pop.child(
                    div()
                        .id(("ext-src-opt", idx))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(ui::R_SM))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .when(active, |d| d.bg(crate::theme::selected_bg()))
                        .when(!active, |d| d.hover(|s| s.bg(crate::theme::hover_bg())))
                        .on_click(cx.listener(move |m, _, _, cx| {
                            m.source_dropdown = false;
                            if config::get().general.ext_source != next {
                                m.set_source(next, cx);
                            } else {
                                cx.notify();
                            }
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .min_w_0()
                                .child(if active {
                                    icon(IconName::Check, ui::IC_XS, c(th.accent))
                                } else {
                                    icon(IconName::Globe, ui::IC_XS, c(th.overlay1))
                                })
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .font_weight(if active {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if active {
                                            c(th.accent)
                                        } else {
                                            c(th.text)
                                        })
                                        .child(*lbl),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .font_family(ui::mono_family())
                                .text_color(c(th.overlay1))
                                .child(*hint),
                        ),
                );
            }
            source_select = source_select.child(
                gpui::deferred(
                    gpui::anchored()
                        .anchor(gpui::Anchor::TopLeft)
                        .position(gpui::point(b.left(), b.bottom() + px(4.)))
                        .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                        .child(pop),
                )
                .with_priority(4),
            );
        }

        let source_card = crate::card_layout::sub_card()
            .p_2()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(ui::fs_small()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(th.text))
                            .child(icon(IconName::Globe, ui::IC_SM, c(th.accent)))
                            .child(t("ext.data_source")),
                    )
                    .child(
                        ui::button_sm(
                            "ext-refresh",
                            if self.loading {
                                t("ext.checking")
                            } else {
                                t("ext.check")
                            },
                            0,
                        )
                        .on_click(cx.listener(|m, _, _w, cx| m.refresh_force(cx))),
                    ),
            )
            .child(source_select)
            .child(
                div()
                    .text_size(px(ui::fs_caption()))
                    .font_family(ui::mono_family())
                    .text_color(c(th.overlay1))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(resolved_url),
            )
            .when(source == ExtDataSource::Custom, |d| {
                let inp_cl = custom_inp.clone();
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(div().flex_1().min_w_0().child(ui::text_field(&custom_inp, false)))
                        .child(
                            ui::button_sm("ext-src-apply", t("ext.apply_url"), 1).on_click(
                                cx.listener(move |m, _, _w, cx| {
                                    let url = inp_cl.read(cx).value().to_string();
                                    m.apply_custom_url(url, cx);
                                }),
                            ),
                        ),
                )
            });

        let installed_count = self.installed.len();
        let mut entries: Vec<CatalogEntry> = self.catalog.extensions.clone();
        for ins in &self.installed {
            if !entries.iter().any(|e| e.id == ins.id) {
                entries.push(CatalogEntry {
                    id: ins.id.clone(),
                    name: ins.id.clone(),
                    kind: ins.kind,
                    category: ins.category,
                    version: ins.version.clone(),
                    protocol_api: ins.protocol_api,
                    size: ins.size,
                    ..Default::default()
                });
            }
        }
        let mut list = crate::card_layout::sub_card().flex().flex_col();
        for entry in &entries {
            let ins = self.installed.iter().find(|i| i.id == entry.id);
            list = list.child(self.compact_row(entry, ins, cx));
        }
        let note = if self.loading {
            Some((t("ext.checking").to_string(), th.subtext))
        } else if let Some(e) = &self.catalog_err {
            Some((tf("ext.index_failed", &[("e", e)]), th.error))
        } else if !self.fetched {
            Some((t("ext.index_hint").to_string(), th.subtext))
        } else {
            None
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(source_card)
            .child(
                div()
                    .px_1()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(tf(
                        "ext.summary",
                        &[
                            ("n", &installed_count),
                            ("dir", &ext::extensions_dir().display()),
                        ],
                    )),
            )
            .when_some(note, |d, (s, col)| {
                d.child(
                    div()
                        .px_1()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(col))
                        .child(s),
                )
            })
            .child(list)
    }
}
