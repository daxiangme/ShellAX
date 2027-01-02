//! Agent Workbench (`Tool::Agents`): dedicated left-panel session history browser, attention
//! queue, running-agent overview, task + git worktree launcher (with multi-agent fan-out),
//! safe worktree teardown, and Agent-mode status bar.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    div, prelude::*, px, AnyElement, App, ClipboardItem, Context, Div, ElementId, Entity,
    FontWeight, Hsla, KeyDownEvent, Point, Pixels, ScrollHandle, SharedString, Stateful, WeakEntity,
    Window,
};
use gpui_component::input::{InputEvent, InputState, Textarea, TextareaState};
use gpui_component::switch::Switch;
use gpui_component::{Disableable, Sizable};
use ssh_term_proto::agent::{self, AgentState};
use ssh_term_proto::agent_history::{
    self, AccountSource, AgentAccountInfo, AgentEffortInfo, BillingMode, ContextBreakdown,
    ContextCategoryKind, LocalUsageSummary, QuotaWindow, SessionMeta, SubscriptionQuota,
};
use ssh_term_proto::agent_resume::{self, AgentSessionRef};
use ssh_term_proto::hooks;
use ssh_term_proto::i18n::{t, tf};
use ssh_term_proto::layout::{Dir, Node};
use ssh_term_proto::policy_server::Answer;
use ssh_term_proto::session_store::{TaskMeta, TaskState};
use ssh_term_proto::worktree;

use crate::activity::{self, Tool};
use crate::attention::{self, AttentionKind};
use crate::config;
use crate::pane_api::send_when_shell_ready;
use crate::settings_view::Cat;
use crate::termview::{Spec, TermView};
use crate::theme::{c, cur};
use crate::ui::{self, icon, IconName};
use crate::{data_dir, PaneInit, Root, Tab, ToastKind};

#[derive(Clone)]
pub(crate) enum AgentMenuTarget {
    History(SessionMeta),
    Running {
        pane: Entity<TermView>,
        tab: usize,
        has_worktree: bool,
        session_id: Option<String>,
    },
    Project {
        name: String,
        cwd: String,
        collapsed: bool,
    },
}

pub(crate) struct NewTaskDialog {
    pub repo_input: Entity<InputState>,
    pub name_input: Entity<InputState>,
    pub base_input: Entity<InputState>,
    pub prompt_input: Entity<TextareaState>,
    pub cached_repo_dir: String,
    pub is_git_repo: bool,
    pub git_branch: Option<String>,
    pub use_worktree: bool,
    pub companion_shell: bool,
    pub multi_select: bool,
    pub more_agents_open: bool,
    pub selected_agents: Vec<String>,
    pub available_agents: Vec<(String, String, String)>, // (id, label, command)
    pub error: Option<String>,
    pub _subs: Vec<gpui::Subscription>,
}

#[derive(Clone)]
pub(crate) struct FinishTaskDialog {
    pub tab_idx: usize,
    pub task: TaskMeta,
    pub dirty: bool,
    pub diff_stat: String,
    pub force: bool,
    pub error: Option<String>,
}

#[derive(Clone)]
pub(crate) struct DeleteSessionsDialog {
    pub conversation_count: usize,
    pub display_titles: Vec<String>,
    pub targets: Vec<SessionMeta>,
    pub agent_counts: Vec<(String, usize)>,
    pub running: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectCheckState {
    Unchecked,
    Partial,
    Checked,
}

pub(crate) fn render_select_checkbox(
    id: impl Into<ElementId>,
    state: SelectCheckState,
    disabled: bool,
    tooltip: Option<&'static str>,
) -> Stateful<Div> {
    let th = cur();
    let active = state != SelectCheckState::Unchecked && !disabled;
    let box_el = div()
        .id(id)
        .flex_shrink_0()
        .size(px(14.))
        .rounded(px(ui::R_SM))
        .border_1()
        .border_color(if disabled {
            crate::theme::divider()
        } else if active {
            c(th.accent)
        } else {
            c(th.overlay0)
        })
        .bg(if disabled {
            crate::theme::sub_bg()
        } else if active {
            c(th.accent)
        } else {
            gpui::transparent_black()
        })
        .when(disabled, |d| d.opacity(0.45))
        .when(!disabled, |d| d.cursor_pointer())
        .flex()
        .items_center()
        .justify_center()
        .when(active, |d| {
            let ic = if state == SelectCheckState::Partial {
                IconName::Minus
            } else {
                IconName::Check
            };
            d.child(icon(ic, 10., crate::theme::on_accent()))
        });
    if let Some(tip) = tooltip {
        box_el.tooltip(ui::tip(tip))
    } else {
        box_el
    }
}

#[derive(Clone)]
pub(crate) struct ContextPopover {
    pub pos: Point<Pixels>,
    pub anchor_bottom: bool,
    pub agent: String,
    pub session_id: Option<String>,
    pub path: Option<PathBuf>,
    pub title: String,
    pub fallback_used: Option<u64>,
    pub fallback_window: Option<u64>,
    pub fallback_frac: f32,
    pub fallback_label: String,
    pub loading: bool,
    pub breakdown: Option<ContextBreakdown>,
}

#[derive(Clone)]
pub(crate) struct QuotaPopover {
    pub pos: Point<Pixels>,
    pub agent: String,
    pub model: Option<String>,
    pub model_raw: Option<String>,
    pub account: Option<AgentAccountInfo>,
    pub effort: Option<AgentEffortInfo>,
    pub effort_loading: bool,
    pub quota: Option<SubscriptionQuota>,
    pub resets_hint: Option<String>,
    pub local_usage: Option<LocalUsageSummary>,
    pub loading: bool,
}

#[derive(Clone)]
pub(crate) struct ModelPopover {
    pub pos: Point<Pixels>,
    pub agent: String,
    pub billing: BillingMode,
    pub state: Option<AgentState>,
    pub model_short: String,
    pub model_raw: Option<String>,
    pub effort: Option<AgentEffortInfo>,
    pub effort_loading: bool,
    pub window_tokens: Option<u64>,
    pub working_secs: Option<u64>,
    pub speed_tps: Option<f32>,
    pub last_output_tokens: Option<u64>,
    pub last_turn_ms: Option<u64>,
}

fn format_tps(tps: f32) -> String {
    if tps >= 10.0 {
        format!("{tps:.0} tok/s")
    } else {
        format!("{tps:.1} tok/s")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ModelBarDisplay {
    primary: String,
    secondary: Option<String>,
    speed_only_icon: bool,
}

fn format_model_bar_parts(
    mode: config::AgentModelBarMode,
    model_short: Option<&str>,
    focus_label: &str,
    speed_tps: Option<f32>,
    working_secs: Option<u64>,
) -> ModelBarDisplay {
    let model_text = model_short
        .filter(|s| !s.is_empty())
        .unwrap_or(focus_label)
        .to_string();
    let speed_text = speed_tps.map(format_tps);
    let wait_text = working_secs.map(format_wait);
    match mode {
        config::AgentModelBarMode::Model => ModelBarDisplay {
            primary: model_text,
            secondary: None,
            speed_only_icon: false,
        },
        config::AgentModelBarMode::Speed => {
            if let Some(sp) = speed_text {
                ModelBarDisplay {
                    primary: sp,
                    secondary: None,
                    speed_only_icon: true,
                }
            } else if let Some(w) = wait_text {
                ModelBarDisplay {
                    primary: w,
                    secondary: None,
                    speed_only_icon: false,
                }
            } else {
                ModelBarDisplay {
                    primary: model_text,
                    secondary: None,
                    speed_only_icon: false,
                }
            }
        }
        config::AgentModelBarMode::Both => ModelBarDisplay {
            primary: model_text,
            secondary: speed_text.or(wait_text),
            speed_only_icon: false,
        },
    }
}

/// Split a trailing parenthesized reasoning-effort tag from a formatted model name,
/// e.g. `"Gemini 4 Hydrogen (High)"` -> `("Gemini 4 Hydrogen", Some("High"))`.
/// Non-effort parentheticals (such as `"Orchestrator (Neon)"`) are kept intact.
fn split_model_effort(s: &str) -> (&str, Option<&str>) {
    let trimmed = s.trim();
    if let Some(open) = trimmed.rfind(" (") {
        if let Some(tag) = trimmed[open + 2..].strip_suffix(')') {
            let is_effort = matches!(
                tag.to_ascii_lowercase().as_str(),
                "low" | "med" | "medium" | "high" | "xhigh" | "max" | "fast" | "thinking"
            );
            if is_effort && open > 0 {
                return (&trimmed[..open], Some(tag));
            }
        }
    }
    (trimmed, None)
}

#[derive(Clone)]
pub(crate) struct GitLogPopover {
    pub pos: Point<Pixels>,
    pub dir: PathBuf,
    pub branch_label: String,
    pub loading: bool,
    pub snapshot: Option<worktree::GitLogSnapshot>,
}

#[derive(Clone, Debug)]
pub(crate) struct PaneTaskSnapshot {
    pub shell_pid: u32,
    pub tasks: Vec<ssh_term_proto::proc_info::ChildTaskProc>,
    pub updated_at: std::time::Instant,
}

#[derive(Clone)]
pub(crate) struct TasksPopover {
    pub pos: Point<Pixels>,
    pub pane_id: String,
    pub agent_label: String,
    pub agent_working: bool,
    pub tasks: Vec<ssh_term_proto::proc_info::ChildTaskProc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum SessionGroupStatus {
    NeedsAttention,
    Running,
    Done,
    Idle,
    Archived,
}

impl SessionGroupStatus {
    const ALL: [Self; 5] = [
        Self::NeedsAttention,
        Self::Running,
        Self::Done,
        Self::Idle,
        Self::Archived,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::NeedsAttention => t("ag.sec_attention"),
            Self::Running => t("ag.sec_running"),
            Self::Done => t("ag.sec_done"),
            Self::Idle => t("ag.sec_idle"),
            Self::Archived => t("ag.sec_archived"),
        }
    }
}

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct ArchiveState {
    #[serde(default)]
    pub archived: HashSet<String>,
    #[serde(default)]
    pub unarchived: HashSet<String>,
}

pub(crate) struct AgentHub {
    pub sessions: Vec<SessionMeta>,
    pub scanning: bool,
    pub started: bool,
    pub search: Option<Entity<InputState>>,
    pub filter: String,
    pub agent_menu: bool,
    pub agent_menu_pos: Option<Point<Pixels>>,
    pub collapsed_projects: HashSet<String>,
    pub collapsed_proj_groups: HashSet<(String, SessionGroupStatus)>,
    pub expanded_archived_projects: HashSet<String>,
    pub group_limits: HashMap<(String, SessionGroupStatus), usize>,
    /// Per-project visible conversation limit in the unified Projects tree (`Show N More`).
    pub project_limits: HashMap<String, usize>,
    /// Whether the inline search box under the Projects header is expanded.
    pub search_open: bool,
    pub archive: ArchiveState,
    pub kbd_active: bool,
    pub scroll: ScrollHandle,
    #[allow(dead_code)]
    pub(crate) list_view: Option<Entity<AgentListView>>,
    pub(crate) cached_list: Option<Arc<AgentListSnapshot>>,
    pub(crate) sessions_rev: u64,
    pub(crate) layout_rev: u64,
    pub(crate) reset_scroll_pending: bool,
    pub selected_session_idx: usize,
    pub menu: Option<(AgentMenuTarget, Point<Pixels>)>,
    pub new_task: Option<NewTaskDialog>,
    pub finish_task: Option<FinishTaskDialog>,
    pub ctx_popover: Option<ContextPopover>,
    pub quota_popover: Option<QuotaPopover>,
    pub model_popover: Option<ModelPopover>,
    pub git_popover: Option<GitLogPopover>,
    pub tasks_popover: Option<TasksPopover>,
    pub pane_tasks: HashMap<String, PaneTaskSnapshot>,
    pub pane_tasks_fetching: HashSet<String>,
    pub pane_tasks_poll_running: bool,
    pub local_usage: HashMap<String, LocalUsageSummary>,
    pub local_usage_at: HashMap<String, std::time::Instant>,
    pub live_quota: HashMap<String, SubscriptionQuota>,
    pub live_quota_at: HashMap<String, std::time::Instant>,
    pub live_quota_fetching: HashSet<String>,
    pub live_account: HashMap<String, AgentAccountInfo>,
    pub live_account_at: HashMap<String, std::time::Instant>,
    pub live_account_fetching: HashSet<String>,
    pub effort_caps: HashMap<String, AgentEffortInfo>,
    pub effort_fetching: HashSet<String>,
    pub effort_pending: Option<(String, String, std::time::Instant)>,
    pub last_auto_scan: Option<std::time::Instant>,
    pub follow_up_scan_scheduled: bool,
    pub active_file_stamps: HashMap<PathBuf, (i64, u64)>,
    pub last_remote_refresh: Option<std::time::Instant>,
    pub opencode_db_stamp: Option<(i64, u64)>,
    /// Right-dock "Session History" state (search, project scope, filters, inline preview, scroll).
    pub hist_search: Option<Entity<InputState>>,
    pub hist_scope_all: bool,
    pub hist_include_archived: bool,
    pub hist_agent_filter: String,
    pub hist_expanded_sid: Option<String>,
    pub hist_earlier_expanded: bool,
    pub hist_scroll: ScrollHandle,
    pub hist_selected_idx: usize,
    pub hist_kbd_active: bool,
    /// Multi-select batch mode shared across Agent left sidebar and right history dock.
    pub select_mode: bool,
    pub selected_keys: HashSet<String>,
    pub last_selected_key: Option<String>,
    pub delete_confirm: Option<DeleteSessionsDialog>,
    /// Floating Peek preview overlay for a background live Agent pane (does not switch tabs).
    pub peek_pane: Option<Entity<TermView>>,
    pub peek_input: Option<Entity<InputState>>,
}

impl AgentHub {
    pub(crate) fn invalidate_sessions(&mut self) {
        self.sessions_rev = self.sessions_rev.wrapping_add(1);
    }

    pub(crate) fn invalidate_layout(&mut self) {
        self.layout_rev = self.layout_rev.wrapping_add(1);
    }

    pub(crate) fn scroll_to_top_reset(&mut self) {
        self.reset_scroll_pending = true;
        self.scroll.set_offset(gpui::point(px(0.), px(0.)));
    }

    pub(crate) fn is_group_collapsed(&self, proj_key: &str, status: SessionGroupStatus) -> bool {
        if status == SessionGroupStatus::Archived {
            !self.expanded_archived_projects.contains(proj_key)
        } else {
            self.collapsed_proj_groups
                .contains(&(proj_key.to_string(), status))
        }
    }

    pub(crate) fn toggle_group_collapsed(&mut self, proj_key: &str, status: SessionGroupStatus) {
        if status == SessionGroupStatus::Archived {
            if !self.expanded_archived_projects.remove(proj_key) {
                self.expanded_archived_projects.insert(proj_key.to_string());
            }
        } else {
            let k = (proj_key.to_string(), status);
            if !self.collapsed_proj_groups.remove(&k) {
                self.collapsed_proj_groups.insert(k);
            }
        }
        self.invalidate_layout();
    }
}

impl Default for AgentHub {
    fn default() -> Self {
        Self {
            sessions: Vec::new(),
            scanning: false,
            started: false,
            search: None,
            filter: "all".into(),
            agent_menu: false,
            agent_menu_pos: None,
            collapsed_projects: HashSet::new(),
            collapsed_proj_groups: HashSet::new(),
            expanded_archived_projects: HashSet::new(),
            group_limits: HashMap::new(),
            project_limits: HashMap::new(),
            search_open: false,
            archive: ArchiveState::default(),
            kbd_active: false,
            scroll: ScrollHandle::new(),
            list_view: None,
            cached_list: None,
            sessions_rev: 0,
            layout_rev: 0,
            reset_scroll_pending: false,
            selected_session_idx: 0,
            menu: None,
            new_task: None,
            finish_task: None,
            ctx_popover: None,
            quota_popover: None,
            model_popover: None,
            git_popover: None,
            tasks_popover: None,
            pane_tasks: HashMap::new(),
            pane_tasks_fetching: HashSet::new(),
            pane_tasks_poll_running: false,
            local_usage: HashMap::new(),
            local_usage_at: HashMap::new(),
            live_quota: HashMap::new(),
            live_quota_at: HashMap::new(),
            live_quota_fetching: HashSet::new(),
            live_account: HashMap::new(),
            live_account_at: HashMap::new(),
            live_account_fetching: HashSet::new(),
            effort_caps: HashMap::new(),
            effort_fetching: HashSet::new(),
            effort_pending: None,
            last_auto_scan: None,
            follow_up_scan_scheduled: false,
            active_file_stamps: HashMap::new(),
            last_remote_refresh: None,
            opencode_db_stamp: None,
            hist_search: None,
            hist_scope_all: false,
            hist_include_archived: false,
            hist_agent_filter: "all".into(),
            hist_expanded_sid: None,
            hist_earlier_expanded: false,
            hist_scroll: ScrollHandle::new(),
            hist_selected_idx: 0,
            hist_kbd_active: false,
            select_mode: false,
            selected_keys: HashSet::new(),
            last_selected_key: None,
            delete_confirm: None,
            peek_pane: None,
            peek_input: None,
        }
    }
}

fn cache_file_path() -> PathBuf {
    data_dir().join("agent-history.json")
}

fn archive_file_path() -> PathBuf {
    data_dir().join("agent-archived.json")
}

pub(crate) fn archive_key(agent_id: &str, session_id: &str) -> String {
    format!("{agent_id}:{session_id}")
}

fn load_archive_state() -> ArchiveState {
    std::fs::read(archive_file_path())
        .ok()
        .and_then(|b| serde_json::from_slice::<ArchiveState>(&b).ok())
        .unwrap_or_default()
}

fn save_archive_state(state: &ArchiveState) {
    let path = archive_file_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(state) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(tmp, path);
        }
    }
}

fn cached_home_dir() -> Option<&'static str> {
    static HOME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        let raw = if cfg!(windows) {
            std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME"))
        } else {
            std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"))
        }
        .ok()?;
        let trimmed = raw.trim_end_matches(['/', '\\']).to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    })
    .as_deref()
}

fn dir_exists_cached(path: &str) -> bool {
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;

    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, bool)>>> = OnceLock::new();
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock() {
        if let Some((at, ok)) = g.get(trimmed) {
            if at.elapsed() < Duration::from_secs(15) {
                return *ok;
            }
        }
    }
    let ok = Path::new(trimmed).is_dir();
    if let Ok(mut g) = cache.lock() {
        if g.len() > 512 {
            g.clear();
        }
        g.insert(trimmed.to_string(), (Instant::now(), ok));
    }
    ok
}

fn abbreviate_home_in(path: &str, home: Option<&str>, windows: bool) -> String {
    if let Some(h) = home {
        if path == h {
            return "~".into();
        }
        if let Some(rest) = path.strip_prefix(h) {
            if rest.starts_with('/') || rest.starts_with('\\') {
                return format!("~{rest}");
            }
        }
        if windows {
            let norm_h = h.replace('\\', "/");
            let norm_p = path.replace('\\', "/");
            if norm_p.eq_ignore_ascii_case(&norm_h) {
                return "~".into();
            }
            if norm_p
                .get(..norm_h.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(&norm_h))
                && norm_p.as_bytes().get(norm_h.len()) == Some(&b'/')
            {
                if let Some(rest) = path.get(h.len()..) {
                    return format!("~{rest}");
                }
            }
        }
    }
    path.to_string()
}

pub(crate) fn abbreviate_home(path: &str) -> String {
    abbreviate_home_in(path, cached_home_dir(), cfg!(windows))
}

pub(crate) fn agent_badge_color(agent_id: &str) -> Hsla {
    match agent_id.to_ascii_lowercase().as_str() {
        "claude" => c(0xe07850),
        "codex" => c(0x10a37f),
        "antigravity" | "agy" => c(0x4285f4),
        "gemini" => c(0x8b5cf6),
        "grok" => c(0xfb923c),
        "opencode" => c(0x818cf8),
        _ => c(cur().overlay1),
    }
}

fn truncate_tab_title(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Truncate a label by visual width units (ASCII = 1, non-ASCII = 2) so compact tab project
/// badges show only a few characters without cramping the session title.
fn compact_display_units(name: &str, max_units: usize, keep_units: usize) -> String {
    let char_w = |ch: char| if ch.is_ascii() { 1 } else { 2 };
    let total: usize = name.chars().map(char_w).sum();
    if total <= max_units {
        return name.to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in name.chars() {
        let w = char_w(ch);
        if used + w > keep_units {
            break;
        }
        out.push(ch);
        used += w;
    }
    if out.is_empty() {
        if let Some(ch) = name.chars().next() {
            out.push(ch);
        }
    }
    out.push('…');
    out
}

pub(crate) fn compact_project_label(dir: &str) -> String {
    let trimmed = dir.trim();
    if abbreviate_home(trimmed) == "~" && !Path::new(trimmed).join(".git").exists() {
        return "~".into();
    }
    let name = agent_history::resolve_project_name_for_dir(trimmed);
    compact_display_units(&name, 8, 6)
}

/// Unified context usage resolved across transcript accounting (primary) and bottom-footer
/// terminal scraping (fallback when no transcript exists yet or over remote SSH).
#[derive(Debug, Clone, PartialEq)]
struct ResolvedContext {
    frac: f32,
    short_label: String,
    bar_label: String,
    tooltip: String,
    used_tokens: Option<u64>,
    window_tokens: Option<u64>,
}

fn resolve_context(
    meta: Option<&SessionMeta>,
    screen: Option<&agent::ScreenContextUsage>,
) -> Option<ResolvedContext> {
    if let Some(m) = meta {
        if let Some(d) = m.context_detail() {
            return Some(ResolvedContext {
                frac: d.frac,
                short_label: d.short_label,
                bar_label: d.bar_label,
                tooltip: d.tooltip,
                used_tokens: Some(d.used),
                window_tokens: Some(d.window),
            });
        }
        // If the transcript explicitly recorded a `/compact` or `/clear` boundary without a
        // subsequent turn yet, do NOT resurrect stale numbers from terminal scrollback.
        if m.ctx_reset {
            return None;
        }
    }
    screen.map(|s| ResolvedContext {
        frac: s.frac,
        short_label: s.short_label.clone(),
        bar_label: s.bar_label.clone(),
        tooltip: format!("ctx {}", s.bar_label),
        used_tokens: s.used_tokens,
        window_tokens: s.window_tokens,
    })
}

/// Compute non-overflowing pixel widths for each segment inside a fixed `bar_w` capsule.
fn segmented_bar_widths(tokens: &[u64], window: u64, bar_w: f32, gap: f32) -> Vec<f32> {
    let n = tokens.len();
    if n == 0 || window == 0 || bar_w <= 0.0 {
        return Vec::new();
    }
    let gap_total = gap * (n.saturating_sub(1) as f32);
    let avail = (bar_w - gap_total).max(0.0);
    let sum_tok: u64 = tokens.iter().sum();
    let total_fill = ((sum_tok as f64 / window as f64).clamp(0.0, 1.0) as f32) * avail;
    if total_fill <= 0.0 {
        return vec![0.0; n];
    }
    let mut widths: Vec<f32> = tokens
        .iter()
        .map(|&t| {
            if t == 0 {
                0.0
            } else {
                ((t as f64 / window as f64) as f32 * avail).max(3.0)
            }
        })
        .collect();
    let cur_sum: f32 = widths.iter().sum();
    if cur_sum > total_fill && cur_sum > 0.0 {
        // Trim excess proportionally from segments larger than the 3px floor so the total fill
        // stays faithful while keeping tiny categories visible.
        let excess = cur_sum - total_fill;
        let slack: f32 = widths.iter().map(|&w| (w - 3.0).max(0.0)).sum();
        if slack > 0.0 {
            for w in &mut widths {
                let s = (*w - 3.0).max(0.0);
                if s > 0.0 {
                    let take = (excess * (s / slack)).min(s);
                    *w -= take;
                }
            }
        } else {
            let scale = total_fill / cur_sum;
            for w in &mut widths {
                *w *= scale;
            }
        }
    }
    let final_sum: f32 = widths.iter().sum();
    if final_sum > avail && final_sum > 0.0 {
        let scale = avail / final_sum;
        for w in &mut widths {
            *w *= scale;
        }
    }
    widths
}

pub(crate) fn render_ctx_bar(ctx_frac: Option<f32>, ctx_label: &str, in_bar: bool) -> AnyElement {
    let th = cur();
    let raw = ctx_frac.unwrap_or(0.0);
    let frac = if !raw.is_finite() || raw <= 0.0 {
        0.0
    } else {
        raw.clamp(0.04, 1.0)
    };
    let tone = if frac >= 0.85 {
        c(th.error)
    } else if frac >= 0.65 {
        c(th.warning)
    } else if frac == 0.0 {
        c(th.overlay1)
    } else {
        c(th.accent)
    };
    let short_lbl = if in_bar {
        ctx_label.to_string()
    } else {
        ctx_label.strip_suffix(" tok").unwrap_or(ctx_label).to_string()
    };
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(if in_bar { ui::SP_1 + 1. } else { 4. }))
        .when(in_bar, |d| {
            d.child(
                div()
                    .text_size(px(ui::fs_caption()))
                    .text_color(c(th.overlay1))
                    .child("ctx"),
            )
        })
        .child(ui::micro_bar(
            frac,
            if in_bar { 32. } else { 22. },
            4.,
            tone,
        ))
        .child(
            div()
                .text_size(px(ui::fs_caption()))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if in_bar && frac < 0.65 {
                    c(th.subtext)
                } else {
                    tone
                })
                .child(short_lbl),
        )
        .into_any_element()
}

fn model_brief_description(raw: Option<&str>, provider: &str) -> Option<String> {
    let m = raw?.trim().to_ascii_lowercase();
    if m.is_empty() {
        return None;
    }
    let zh = t("ag.model_provider") == "服务商";
    let effort_note = if m.contains("xhigh") {
        if zh { "（极高思考深度）" } else { " (extra-high reasoning)" }
    } else if m.contains("high") {
        if zh { "（高思考深度）" } else { " (high reasoning)" }
    } else if m.contains("medium") || m.contains("(med)") {
        if zh { "（均衡思考深度）" } else { " (medium reasoning)" }
    } else if m.contains("low") {
        if zh { "（低延迟快速响应）" } else { " (low-latency fast mode)" }
    } else {
        ""
    };
    let core = if m.contains("gemini-4-neon") || m.contains("gemini 4 neon") {
        if zh {
            "Google Gemini 4 Neon 旗舰推理与代码模型，适合复杂架构分析与多步任务"
        } else {
            "Google Gemini 4 Neon flagship reasoning & coding model for complex tasks"
        }
    } else if m.contains("gemini-4-carbon") || m.contains("gemini 4 carbon") {
        if zh {
            "Google Gemini 4 Carbon 均衡型代码与通用模型"
        } else {
            "Google Gemini 4 Carbon balanced coding & general model"
        }
    } else if m.contains("gemini-4-argon") || m.contains("gemini 4 argon") {
        if zh {
            "Google Gemini 4 Argon 高效代码模型"
        } else {
            "Google Gemini 4 Argon efficient coding model"
        }
    } else if m.contains("gemini-4-hydrogen") || m.contains("gemini 4 hydrogen") {
        if zh {
            "Google Gemini 4 Hydrogen 轻量高速模型"
        } else {
            "Google Gemini 4 Hydrogen fast lightweight model"
        }
    } else if m.contains("orchestrator") {
        if zh {
            "多步骤任务编排与代理协作模型"
        } else {
            "Multi-step orchestration & agent coordination model"
        }
    } else if m.contains("flash") {
        if zh {
            "Google Gemini Flash 极速低延迟模型，适合高频轻量任务"
        } else {
            "Google Gemini Flash ultra-fast model for lightweight tasks"
        }
    } else if m.contains("opus") {
        if zh {
            "Anthropic Claude Opus 深度推理与复杂软件工程旗舰模型"
        } else {
            "Anthropic Claude Opus flagship model for deep reasoning & software engineering"
        }
    } else if m.contains("sonnet") {
        if zh {
            "Anthropic Claude Sonnet 均衡高速代码与日常开发主力模型"
        } else {
            "Anthropic Claude Sonnet balanced high-speed model for daily engineering"
        }
    } else if m.contains("haiku") {
        if zh {
            "Anthropic Claude Haiku 极速轻量模型"
        } else {
            "Anthropic Claude Haiku ultra-fast lightweight model"
        }
    } else if m.contains("codex") || m.contains("gpt-5") || m.contains("gpt-4") {
        if zh {
            "OpenAI 代码生成与通用推理模型"
        } else {
            "OpenAI coding & general reasoning model"
        }
    } else {
        return Some(if zh {
            format!("当前通过 {provider} 运行的模型会话")
        } else {
            format!("Active model session running via {provider}")
        });
    };
    Some(format!("{core}{effort_note}"))
}

fn default_model_for_agent(aid: &str) -> Option<String> {
    match aid {
        "agy" => agent_history::load_antigravity_settings_model(),
        "claude" => agent_history::load_claude_settings_model(),
        "codex" => agent_history::load_codex_config_model(),
        _ => None,
    }
}

/// Resolve the active model for a live agent pane.
///
/// Prefers the model currently displayed by the live terminal screen (footer / `/model` output)
/// so switching models via `/model` reflects immediately before the next transcript turn lands.
/// When a narrow terminal truncates the effort suffix (e.g. `Gemini 4 Hydrogen · hi`), enriches
/// it from the agent's settings or bound transcript metadata when the base model matches.
fn maybe_inject_agy_settings(agent_id: &str, cmd: String) -> String {
    if agent::normalize_id(agent_id) != "agy" {
        return cmd;
    }
    let Some(cli) = hooks::shellax_cli_binary_path() else {
        return cmd;
    };
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    if home.as_os_str().is_empty() {
        return cmd;
    }
    let Some(settings_path) =
        hooks::ensure_agy_session_settings_file(&data_dir(), &home, &cli)
    else {
        return cmd;
    };
    agent::inject_agy_session_settings(&cmd, &settings_path)
}

fn format_effort_short_label(level: &str) -> String {
    match level {
        "low" => "Low".into(),
        "medium" => "Med".into(),
        "high" => "High".into(),
        "xhigh" => "XHigh".into(),
        "max" => "Max".into(),
        other => other.to_string(),
    }
}

fn agy_screen_in_vim_non_insert(screen_txt: &str) -> bool {
    screen_txt
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(4)
        .any(|line| {
            line.split_whitespace().any(|tok| {
                let clean = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric());
                matches!(clean, "NORMAL" | "VISUAL")
            })
        })
}

fn resolve_live_model(
    bound_meta: Option<&SessionMeta>,
    screen_model: Option<&str>,
    cached_screen_model: Option<&str>,
    default_model: Option<&str>,
) -> Option<String> {
    let bound_model = bound_meta.and_then(|m| m.model.as_deref());
    if let Some(live) = screen_model.or(cached_screen_model) {
        if !agent::model_has_effort(live) {
            if let Some(dm) = default_model {
                if agent::same_model_base(live, dm) && agent::model_has_effort(dm) {
                    return Some(dm.to_string());
                }
            }
            if let Some(bm) = bound_model {
                if agent::same_model_base(live, bm) && agent::model_has_effort(bm) {
                    return Some(bm.to_string());
                }
            }
        }
        return Some(live.to_string());
    }
    bound_model
        .map(str::to_string)
        .or_else(|| default_model.map(str::to_string))
}

fn resolve_pane_model_raw(
    aid: Option<&str>,
    bound_meta: Option<&SessionMeta>,
    v: &TermView,
    screen_txt: &str,
) -> Option<String> {
    let screen_model = (!screen_txt.is_empty())
        .then(|| agent::screen_model_name(screen_txt))
        .flatten();
    let default_model = aid.and_then(default_model_for_agent);
    resolve_live_model(
        bound_meta,
        screen_model.as_deref(),
        v.last_screen_model.as_deref(),
        default_model.as_deref(),
    )
}

fn quota_left_tone(left_pct: u8) -> Hsla {
    let th = cur();
    if left_pct <= 5 {
        c(th.error)
    } else if left_pct <= 20 {
        c(th.warning)
    } else {
        c(th.success)
    }
}

fn format_reset_countdown(resets_at: i64, now_secs: i64) -> Option<String> {
    let diff = resets_at.saturating_sub(now_secs);
    if diff <= 0 {
        return None;
    }
    let hours = diff / 3600;
    let mins = (diff % 3600) / 60;
    let s = if hours >= 24 {
        let days = hours / 24;
        let rem_h = hours % 24;
        if rem_h > 0 {
            format!("{days}d {rem_h}h")
        } else {
            format!("{days}d")
        }
    } else if hours > 0 {
        if mins > 0 {
            format!("{hours}h {mins}m")
        } else {
            format!("{hours}h")
        }
    } else {
        format!("{}m", mins.max(1))
    };
    Some(tf("ag.quota_reset_in", &[("t", &s)]))
}

fn working_pulse_dot(id: impl Into<gpui::ElementId>, color: Hsla) -> AnyElement {
    use gpui::AnimationExt as _;
    let core = div().size(px(6.)).rounded_full().bg(color);
    let ring: AnyElement = if crate::motion::reduced() {
        div().into_any_element()
    } else {
        div()
            .rounded_full()
            .border_1()
            .border_color(color)
            .with_animation(
                id,
                gpui::Animation::new(crate::motion::ms(crate::motion::BREATHE_MS))
                    .repeat()
                    .with_max_fps(30.0),
                |d, t| {
                    let sz = 6. + 6. * t;
                    d.size(px(sz)).opacity(0.72 * (1. - t))
                },
            )
            .into_any_element()
    };
    div()
        .relative()
        .size(px(12.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(ring)
        .child(div().absolute().child(core))
        .into_any_element()
}

fn working_elapsed_label(secs: Option<u64>) -> Option<String> {
    secs.map(format_wait)
}

fn project_has_hidden_running(
    collapsed: bool,
    has_running: bool,
    hidden_states: impl IntoIterator<Item = Option<AgentState>>,
) -> bool {
    (collapsed && has_running)
        || (!collapsed
            && hidden_states
                .into_iter()
                .any(|st| st == Some(AgentState::Working)))
}

/// Deterministic soft accent color for a sidebar project mark (Herdr Space marks style).
fn project_mark_color(name: &str, dark: bool) -> Hsla {
    // 8 balanced hues (blue, cyan, emerald, amber, coral, violet, rose, teal)
    const DARK_PALETTE: [u32; 8] = [
        0x5e9eff, 0x38bdf8, 0x34d399, 0xfbbf24, 0xfb923c, 0xa78bfa, 0xf472b6, 0x2dd4bf,
    ];
    const LIGHT_PALETTE: [u32; 8] = [
        0x2563eb, 0x0284c7, 0x059669, 0xd97706, 0xea580c, 0x7c3aed, 0xdb2777, 0x0d9488,
    ];
    let mut hash: u32 = 2166136261;
    for b in name.to_ascii_lowercase().bytes() {
        hash ^= b as u32;
        hash = hash.wrapping_mul(16777619);
    }
    let idx = (hash as usize) % DARK_PALETTE.len();
    let hex = if dark {
        DARK_PALETTE[idx]
    } else {
        LIGHT_PALETTE[idx]
    };
    c(hex)
}

/// True when `s` looks like a raw UUID (e.g. `27d154c7-5e6d-4c58-a...`) with no human title.
fn looks_like_raw_uuid(s: &str) -> bool {
    let t = s.trim();
    if t.len() < 16 {
        return false;
    }
    let mut hex = 0usize;
    let mut dashes = 0usize;
    for ch in t.chars() {
        if ch.is_ascii_hexdigit() {
            hex += 1;
        } else if ch == '-' {
            dashes += 1;
        } else {
            return false;
        }
    }
    dashes >= 2 && hex >= 12
}

/// Format a conversation title cleanly, replacing bare UUID fallbacks with a readable label.
fn friendly_conv_title(raw: &str, agent_id: Option<&str>) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || looks_like_raw_uuid(trimmed) {
        if let Some(aid) = agent_id {
            return format!("{} · {}", agent::display_name(aid), t("ag.untitled_session"));
        }
        return t("ag.untitled_session").to_string();
    }
    trimmed.to_string()
}

/// Render a project visual anchor in the Agent sidebar: color dot, monogram letter, or folder.
fn render_project_mark(name: &str, mode: &str, has_live: bool, th: &crate::theme::Theme) -> AnyElement {
    let dark = th.appearance == crate::theme::Appearance::Dark;
    match mode {
        "folder" => icon(
            IconName::Folder,
            ui::IC_SM,
            if has_live { c(th.accent) } else { c(th.overlay0) },
        )
        .into_any_element(),
        "letter" => {
            let col = project_mark_color(name, dark);
            let ch = name
                .chars()
                .find(|c| !c.is_whitespace())
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "P".into());
            div()
                .size(px(16.))
                .flex_shrink_0()
                .rounded(px(ui::R_SM))
                .bg(col.opacity(if has_live { 0.22 } else { 0.14 }))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(ui::fs_caption()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(col)
                .child(ch)
                .into_any_element()
        }
        _ => {
            // Default: Herdr-style subtle color dot
            let col = project_mark_color(name, dark);
            div()
                .size(px(14.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .size(px(if has_live { 7. } else { 6. }))
                        .rounded_full()
                        .bg(if has_live { col } else { col.opacity(0.68) }),
                )
                .into_any_element()
        }
    }
}

/// True when a `TermView` belongs to an Agent session rather than a companion plain shell.
pub(crate) fn is_agent_pane_view(v: &TermView) -> bool {
    v.agent_label().is_some()
        || v.resolved_agent_id().is_some()
        || v.agent_session_id.is_some()
}

fn working_status_pill(
    id: impl Into<gpui::ElementId>,
    elapsed_secs: Option<u64>,
    color: Hsla,
) -> AnyElement {
    let mut pill = div()
        .h(px(18.))
        .px(px(5.))
        .rounded_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(4.))
        .bg(color.opacity(0.14))
        .border_1()
        .border_color(color.opacity(0.28))
        .child(ui::spinning_icon(
            id,
            IconName::LoaderCircle,
            ui::IC_XS,
            color,
        ));
    if let Some(label) = working_elapsed_label(elapsed_secs) {
        pill = pill.child(
            div()
                .text_size(px(ui::fs_caption()))
                .line_height(px(ui::lh(ui::fs_caption())))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color)
                .whitespace_nowrap()
                .child(label),
        );
    }
    pill.into_any_element()
}

fn blocked_question_icon(id: impl Into<gpui::ElementId>, color: Hsla) -> AnyElement {
    use gpui::AnimationExt as _;
    let badge = div()
        .size(px(15.))
        .rounded_full()
        .bg(color.opacity(0.18))
        .border_1()
        .border_color(color.opacity(0.45))
        .flex()
        .items_center()
        .justify_center()
        .child(ui::icon_svg("shellax/agents/question.svg", 11., color));
    let ring: AnyElement = if crate::motion::reduced() {
        div().into_any_element()
    } else {
        div()
            .rounded_full()
            .border_1()
            .border_color(color)
            .with_animation(
                id,
                gpui::Animation::new(crate::motion::ms(crate::motion::BREATHE_MS))
                    .repeat()
                    .with_max_fps(24.0),
                |d, t| {
                    let sz = 11. + 7. * t;
                    d.size(px(sz)).opacity(0.68 * (1. - t))
                },
            )
            .into_any_element()
    };
    div()
        .relative()
        .size(px(16.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(ring)
        .child(div().absolute().child(badge))
        .into_any_element()
}

fn done_unread_dot(color: Hsla) -> AnyElement {
    div()
        .size(px(12.))
        .flex_shrink_0()
        .rounded_full()
        .bg(color.opacity(0.20))
        .flex()
        .items_center()
        .justify_center()
        .child(div().size(px(6.)).rounded_full().bg(color))
        .into_any_element()
}

pub(crate) fn agent_mark_tile(agent_id: &str) -> AnyElement {
    let col = agent_badge_color(agent_id);
    div()
        .size(px(24.))
        .flex_shrink_0()
        .rounded(px(ui::R_MD))
        .bg(col.opacity(0.11))
        .border_1()
        .border_color(col.opacity(0.20))
        .flex()
        .items_center()
        .justify_center()
        .child(crate::file_icon::agent_color_icon(agent_id, ui::IC_SM))
        .into_any_element()
}

fn state_icon_and_color(st: AgentState) -> (IconName, Hsla) {
    let th = cur();
    match st {
        AgentState::Blocked => (IconName::CircleAlert, c(th.error)),
        AgentState::Done => (IconName::CircleCheck, c(th.success)),
        AgentState::Working => (IconName::LoaderCircle, c(th.accent)),
        AgentState::Idle => (IconName::Circle, c(th.overlay1)),
        AgentState::Unknown => (IconName::Circle, c(th.overlay0)),
    }
}

fn format_wait(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else {
        format!("{}h", secs / 3600)
    }
}

fn apply_agent_chip_click(selected: &mut Vec<String>, id: &str, multi_select: bool) {
    if !multi_select {
        selected.clear();
        selected.push(id.to_string());
        return;
    }
    if let Some(pos) = selected.iter().position(|x| x == id) {
        if selected.len() > 1 {
            selected.remove(pos);
        }
    } else {
        selected.push(id.to_string());
    }
}

fn set_agent_multi_select(
    selected: &mut Vec<String>,
    multi_select: &mut bool,
    next_multi: bool,
) {
    *multi_select = next_multi;
    if !next_multi && selected.len() > 1 {
        selected.truncate(1);
    }
}

fn inspect_repo_git_state(dir: &str) -> (bool, Option<String>) {
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return (false, None);
    }
    let path = Path::new(trimmed);
    if !path.is_dir() {
        return (false, None);
    }
    let is_git = worktree::fast_git_toplevel(path).is_some();
    let branch = if is_git {
        worktree::fast_git_branch(path)
    } else {
        None
    };
    (is_git, branch)
}

fn worktree_branch_preview(raw_name: &str, fan_out: bool) -> Option<String> {
    let trimmed = raw_name.trim();
    if !trimmed.chars().any(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let base = worktree::branch_for_task(trimmed, 0);
    Some(if fan_out {
        format!("{base}-*")
    } else {
        base
    })
}

fn new_task_footer_summary(
    selected: &[String],
    choices: &[(String, String, String)],
    effective_wt: bool,
    effective_companion: bool,
) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(3);
    if selected.len() > 1 {
        parts.push(tf(
            "ag.task_summary_fanout",
            &[("n", &selected.len().to_string())],
        ));
    } else if let Some(first) = selected.first() {
        let label = choices
            .iter()
            .find(|(id, _, _)| id == first)
            .map(|(_, l, _)| l.clone())
            .unwrap_or_else(|| agent::display_name(first).to_string());
        parts.push(label);
    }
    parts.push(
        if effective_wt {
            t("ag.task_summary_wt")
        } else {
            t("ag.task_summary_here")
        }
        .to_string(),
    );
    if effective_companion {
        parts.push(t("ag.task_summary_comp").to_string());
    }
    parts.join(" · ")
}

const DEFAULT_PRIMARY_AGENT_LIMIT: usize = 4;

fn available_agent_choices(force_refresh: bool) -> Vec<(String, String, String)> {
    let installed = if force_refresh {
        agent::refresh_installed_agent_clis()
    } else {
        agent::installed_agent_clis()
    };
    let cfg = config::get();
    let known_cmds: HashSet<&str> = agent::KNOWN_AGENT_CLIS
        .iter()
        .map(|(_, _, cmd)| *cmd)
        .collect();
    let pinned_lower: HashSet<String> = cfg
        .agents
        .pinned_clis
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let mut out: Vec<(String, String, String)> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut seen_cmds: HashSet<String> = HashSet::new();
    for (id, label, cmd) in &installed {
        if seen_ids.insert(id.to_string()) && seen_cmds.insert(cmd.to_string()) {
            out.push(((*id).into(), (*label).into(), (*cmd).into()));
        }
    }
    let has_any_installed = !out.is_empty();
    for ql in &cfg.agents.quick_launch {
        let cmd = ql.command.trim();
        if cmd.is_empty() {
            continue;
        }
        let first = cmd.split_whitespace().next().unwrap_or(cmd);
        let id = agent::normalize_id(first);
        // When real CLIs are detected, skip uninstalled built-in defaults from `quick_launch`
        // (such as default `grok`) unless explicitly pinned; always keep custom user commands.
        let is_builtin_default = known_cmds.contains(first);
        if has_any_installed && is_builtin_default && !pinned_lower.contains(&id) {
            continue;
        }
        if seen_ids.insert(id.clone()) && seen_cmds.insert(first.to_string()) {
            let label = if ql.name.trim().is_empty() {
                first.to_string()
            } else {
                ql.name.trim().to_string()
            };
            out.push((id, label, cmd.to_string()));
        }
    }
    if out.is_empty() {
        out.push(("claude".into(), "Claude Code".into(), "claude".into()));
        out.push(("codex".into(), "Codex".into(), "codex".into()));
    }
    out
}

/// Partition available agent CLIs into:
/// - `primary`: pinned favorites (or first `DEFAULT_PRIMARY_AGENT_LIMIT` by default), plus any
///   currently selected overflow CLI so the user always sees their active choice inline.
/// - `more`: remaining non-pinned / overflow CLIs tucked into the "More" selector.
fn partition_agent_choices(
    choices: &[(String, String, String)],
    pinned_clis: &[String],
    selected: &[String],
) -> (Vec<(String, String, String)>, Vec<(String, String, String)>) {
    let mut primary: Vec<(String, String, String)> = Vec::new();
    let mut primary_ids: HashSet<String> = HashSet::new();

    if !pinned_clis.is_empty() {
        for pin in pinned_clis {
            if let Some(c) = choices.iter().find(|(id, _, _)| id.eq_ignore_ascii_case(pin)) {
                if primary_ids.insert(c.0.clone()) {
                    primary.push(c.clone());
                }
            }
        }
    }
    if primary.is_empty() {
        for c in choices.iter().take(DEFAULT_PRIMARY_AGENT_LIMIT) {
            if primary_ids.insert(c.0.clone()) {
                primary.push(c.clone());
            }
        }
    }

    let more: Vec<(String, String, String)> = choices
        .iter()
        .filter(|(id, _, _)| !primary_ids.contains(id))
        .cloned()
        .collect();

    // Temporarily surface any selected CLI from `more` in the primary chip row so it's visible at a glance.
    for c in &more {
        if selected.iter().any(|s| s == &c.0) && primary_ids.insert(c.0.clone()) {
            primary.push(c.clone());
        }
    }

    (primary, more)
}

fn configured_worktrees_root() -> PathBuf {
    let raw = config::get().agents.worktree_root.trim().to_string();
    if raw.is_empty() {
        worktree::default_worktrees_root()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(rest)
    } else {
        PathBuf::from(raw)
    }
}

fn remember_recent_project(dir: &str) {
    let d = dir.trim();
    if d.is_empty() {
        return;
    }
    let _ = config::update(|s| {
        s.agents.recent_projects.retain(|x| x != d);
        s.agents.recent_projects.insert(0, d.to_string());
        s.agents.recent_projects.truncate(12);
    });
}

fn norm_match_cwd(p: &str) -> String {
    let t = p.trim().trim_end_matches(['/', '\\']);
    if cfg!(windows) {
        t.replace('/', "\\").to_ascii_lowercase()
    } else {
        t.to_string()
    }
}

fn compact_match_lower(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn cwd_matches(pane_cwd: Option<&str>, cand_ws: Option<&str>) -> bool {
    match (pane_cwd, cand_ws) {
        (Some(pc), Some(cw)) => pc == cw,
        _ => true,
    }
}

fn session_match_hints(m: &SessionMeta) -> Vec<String> {
    let mut hints = Vec::new();
    for cand in [
        m.title.as_deref(),
        m.first_prompt.as_deref(),
        m.last_prompt.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        let c = cand.trim();
        if !c.is_empty() && !hints.iter().any(|x| x == c) {
            hints.push(c.to_string());
        }
    }
    hints
}

#[derive(Clone, Debug)]
struct MatchCand {
    agent_id: String,
    cid: String,
    workspace: Option<String>,
    first_ts: i64,
    last_ts: i64,
    ctx_reset: bool,
    has_title: bool,
    is_child: bool,
    hints: Vec<String>,
}

struct BoundPaneSnapshot {
    agent_id: String,
    cwd: Option<String>,
    cur_sid: String,
    cur_updated: i64,
    cur_hints: Vec<String>,
    cleared_sids: HashSet<String>,
    screen_compact: String,
    osc_clean: String,
}

struct UnboundPaneSnapshot {
    agent_id: String,
    cwd: Option<String>,
    started_unix: i64,
    cleared_sids: HashSet<String>,
    cleared_at: i64,
    screen_compact: String,
    osc_clean: String,
}

fn clean_non_generic_osc_title(osc_title: &str, cwd: Option<&str>) -> String {
    let cwd_name = cwd
        .and_then(|d| Path::new(d).file_name())
        .and_then(|n| n.to_str());
    let cleaned = crate::termview::clean_osc_agent_title(osc_title);
    if crate::termview::is_generic_title(&cleaned, cwd_name) {
        String::new()
    } else {
        compact_match_lower(&cleaned)
    }
}

fn score_content_match(
    osc_clean: &str,
    screen_compact: &str,
    hints: &[String],
    recent: bool,
) -> i32 {
    let min_osc = if recent { 2 } else { 4 };
    let min_prompt = if recent { 3 } else { 8 };
    let osc_hit = !osc_clean.is_empty()
        && osc_clean.chars().count() >= min_osc
        && hints.iter().any(|h| {
            let hc = compact_match_lower(h);
            hc.chars().count() >= min_osc
                && if recent {
                    hc == osc_clean || hc.contains(osc_clean) || osc_clean.contains(&hc)
                } else {
                    hc == osc_clean || hc.starts_with(osc_clean) || osc_clean.starts_with(&hc)
                }
        });
    if osc_hit {
        return 2000 + osc_clean.chars().count() as i32;
    }
    let prompt_hit = hints
        .iter()
        .filter_map(|h| {
            let hc = compact_match_lower(h);
            let n = hc.chars().count();
            if n < min_prompt {
                return None;
            }
            if screen_compact.contains(&hc) {
                Some(n as i32)
            } else if n > 24 {
                let head: String = hc.chars().take(24).collect();
                screen_compact.contains(&head).then_some(24)
            } else {
                None
            }
        })
        .max();
    prompt_hit.map_or(0, |len| 1000 + len)
}

fn unbound_pane_rejects_cand(up: &UnboundPaneSnapshot, cand: &MatchCand) -> bool {
    up.cleared_sids.contains(&cand.cid)
        || (up.cleared_at > 0 && cand.last_ts < up.cleared_at.saturating_sub(2))
}

fn screen_shows_clear_context(screen_compact: &str) -> bool {
    screen_compact.contains("/clear") || screen_compact.contains("context usage")
}

/// Detect `/clear` or in-pane session switches (`/new`, `/sessions`) for panes that are already
/// bound to a session (needed when an agent switches sessions without hooks or `continued-in`).
fn plan_bound_clear_handoffs(
    panes: &[BoundPaneSnapshot],
    cands: &[MatchCand],
    bound_sids: &mut HashSet<String>,
) -> Vec<(usize, String, bool)> {
    let mut handoffs = Vec::new();
    let cur_scores: Vec<i32> = panes
        .iter()
        .map(|bp| score_content_match(&bp.osc_clean, &bp.screen_compact, &bp.cur_hints, false))
        .collect();
    let cur_osc_scores: Vec<i32> = panes
        .iter()
        .map(|bp| score_content_match(&bp.osc_clean, "", &bp.cur_hints, false))
        .collect();

    for (idx, bp) in panes.iter().enumerate() {
        let is_opencode = bp.agent_id == "opencode";
        // For OpenCode, an explicit OSC title switch (`OC | <new title>`) can happen while stale
        // prompt text from the previous session is briefly still in scrollback, so allow OSC-only
        // handoff even when `cur_scores[idx] > 0` as long as `cur_osc_scores[idx] == 0`.
        let require_osc_switch = is_opencode && cur_scores[idx] > 0 && !bp.osc_clean.is_empty() && cur_osc_scores[idx] == 0;
        if cur_scores[idx] > 0 && !require_osc_switch {
            continue;
        }
        let eligible = |cand: &&MatchCand| {
            let base_ok = cand.agent_id == bp.agent_id
                && !bound_sids.contains(&cand.cid)
                && cand.cid != bp.cur_sid
                && cwd_matches(bp.cwd.as_deref(), cand.workspace.as_deref());
            if !base_ok {
                return false;
            }
            if is_opencode {
                // OpenCode allows switching freely to any existing or new session in the same pane.
                true
            } else {
                !cand.is_child
                    && !bp.cleared_sids.contains(&cand.cid)
                    && (cand.first_ts >= bp.cur_updated.saturating_sub(2)
                        || (cand.ctx_reset && cand.last_ts > bp.cur_updated))
            }
        };

        let mut best_content: Option<(i32, i64, String, bool)> = None;
        for cand in cands.iter().filter(eligible) {
            let score = score_content_match(&bp.osc_clean, &bp.screen_compact, &cand.hints, !is_opencode);
            let min_score = if require_osc_switch || cand.is_child {
                2000
            } else {
                1000
            };
            if score >= min_score
                && best_content
                    .as_ref()
                    .is_none_or(|(bs, bt, _, _)| (score, cand.last_ts) > (*bs, *bt))
            {
                best_content = Some((score, cand.last_ts, cand.cid.clone(), cand.has_title));
            }
        }
        let chosen = if let Some((_, _, cid, has_title)) = best_content {
            Some((cid, !has_title))
        } else if !require_osc_switch && screen_shows_clear_context(&bp.screen_compact) {
            // Immediately after `/clear` + `/context`, before user prompt #1 produces hints,
            // allow handoff only if both the stale-screen clear pane and newly-reset disk
            // candidate are unique within `(agent_id, cwd)`.
            let clear_panes_in_scope = panes
                .iter()
                .enumerate()
                .filter(|(j, other)| {
                    other.agent_id == bp.agent_id
                        && other.cwd == bp.cwd
                        && cur_scores[*j] == 0
                        && screen_shows_clear_context(&other.screen_compact)
                })
                .count();
            let reset_cands: Vec<&MatchCand> = cands
                .iter()
                .filter(eligible)
                .filter(|c| !c.is_child && c.ctx_reset && c.last_ts > bp.cur_updated)
                .collect();
            if clear_panes_in_scope == 1 && reset_cands.len() == 1 {
                Some((reset_cands[0].cid.clone(), !reset_cands[0].has_title))
            } else {
                None
            }
        } else {
            None
        };

        if let Some((new_sid, needs_scan)) = chosen {
            bound_sids.insert(new_sid.clone());
            handoffs.push((idx, new_sid, needs_scan));
        }
    }
    handoffs
}

fn plan_unbound_bindings(
    panes: &[UnboundPaneSnapshot],
    cands: &[MatchCand],
    bound_sids: &HashSet<String>,
    now_secs: i64,
) -> Vec<(usize, String, bool)> {
    let mut group_counts: HashMap<(String, Option<String>), usize> = HashMap::new();
    for up in panes {
        *group_counts
            .entry((up.agent_id.clone(), up.cwd.clone()))
            .or_insert(0) += 1;
    }

    let mut used: HashSet<(String, String)> = HashSet::new();
    let mut out = Vec::new();
    for (idx, up) in panes.iter().enumerate() {
        let ref_ts = if up.started_unix > 0 {
            up.started_unix
        } else {
            now_secs
        };
        let same_group = group_counts
            .get(&(up.agent_id.clone(), up.cwd.clone()))
            .copied()
            .unwrap_or(1);
        let mut matching_cands = 0usize;
        for cand in cands {
            if cand.agent_id != up.agent_id
                || bound_sids.contains(&cand.cid)
                || used.contains(&(cand.agent_id.clone(), cand.cid.clone()))
                || unbound_pane_rejects_cand(up, cand)
                || cand.last_ts < ref_ts.saturating_sub(15)
                || !cwd_matches(up.cwd.as_deref(), cand.workspace.as_deref())
            {
                continue;
            }
            if !cand.is_child
                && cand.first_ts >= ref_ts.saturating_sub(25)
                && (!cand.hints.is_empty() || cand.ctx_reset)
            {
                matching_cands += 1;
            }
        }

        let mut best: Option<(i32, i64, String, bool)> = None;
        for cand in cands {
            if cand.agent_id != up.agent_id
                || bound_sids.contains(&cand.cid)
                || used.contains(&(cand.agent_id.clone(), cand.cid.clone()))
                || unbound_pane_rejects_cand(up, cand)
                || !cwd_matches(up.cwd.as_deref(), cand.workspace.as_deref())
            {
                continue;
            }
            let recent = cand.last_ts >= ref_ts.saturating_sub(15);
            let content_score =
                score_content_match(&up.osc_clean, &up.screen_compact, &cand.hints, recent);
            let score = if cand.is_child {
                // Only bind an unbound pane to a child/subagent session on explicit OSC title match.
                if content_score >= 2000 {
                    content_score
                } else {
                    0
                }
            } else if content_score > 0 {
                content_score
            } else if recent
                && cand.first_ts >= ref_ts.saturating_sub(25)
                && same_group == 1
                && matching_cands == 1
                && (!cand.hints.is_empty() || cand.ctx_reset)
            {
                100
            } else {
                0
            };
            if score > 0
                && best
                    .as_ref()
                    .is_none_or(|(bs, bt, _, _)| (score, cand.last_ts) > (*bs, *bt))
            {
                best = Some((score, cand.last_ts, cand.cid.clone(), cand.has_title));
            }
        }
        if let Some((_, _, cid, has_title)) = best {
            used.insert((up.agent_id.clone(), cid.clone()));
            out.push((idx, cid, !has_title));
        }
    }
    out
}

impl Root {
    pub(crate) fn ensure_agent_hub_started(&mut self, cx: &mut Context<Self>) {
        if self.agent_hub.started {
            return;
        }
        self.agent_hub.started = true;
        self.agent_hub.archive = load_archive_state();
        // Fast <10ms synchronous load from cache for instant first paint.
        self.agent_hub.sessions = agent_history::load_cached(&cache_file_path());
        self.agent_hub.invalidate_sessions();
        // Avoid calling `cx.notify()` synchronously if started from inside `render()`.
        self.start_agent_history_scan(false, cx);

        // Periodic background refresh (every 15s while open) + manifest auto-update.
        cx.spawn(async move |this, cx| {
            // Optional manifest update 25s after launch.
            cx.background_executor()
                .timer(Duration::from_secs(25))
                .await;
            if config::get().agents.manifest_update {
                let dd = data_dir();
                let url = config::get().agents.manifest_catalog_url.clone();
                let updated = cx
                    .background_executor()
                    .spawn(async move {
                        let custom = (!url.trim().is_empty()).then_some(url.as_str());
                        agent::refresh_remote_manifests(&dd, custom).ok()
                    })
                    .await;
                if updated.unwrap_or(0) > 0 {
                    let fresh = Arc::new(agent::load_manifests(&data_dir()));
                    let _ = this.update(cx, |r, cx| {
                        r.manifests = fresh;
                        cx.notify();
                    });
                }
            }
            let mut tick: u32 = 0;
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(1))
                    .await;
                tick = tick.wrapping_add(1);
                let active = this
                    .update(cx, |r, cx| {
                        if r.tool == Tool::Agents {
                            let pop_open = r.agent_hub.model_popover.is_some();
                            let has_working = r.tabs.iter().any(|t| {
                                Root::tab_module(t, cx) == Tool::Agents
                                    && t.layout.leaves().iter().any(|p| {
                                        p.read(cx)
                                            .agent
                                            .is_some_and(|(_, st)| st == AgentState::Working)
                                    })
                            });
                            // Stat & re-parse active panes every 1s while working or inspecting
                            // the model popover, and every 3s while idle.
                            if has_working || pop_open || tick.is_multiple_of(3) {
                                r.refresh_active_pane_sessions(cx);
                            }
                            if has_working || pop_open {
                                cx.notify();
                            }
                            if !r.agent_hub.scanning {
                                let has_active_turn = has_working
                                    || r.tabs.iter().any(|t| {
                                        Root::tab_module(t, cx) == Tool::Agents
                                            && t.layout.leaves().iter().any(|p| {
                                                let v = p.read(cx);
                                                v.agent.is_some() && v.agent_session_id.is_none()
                                            })
                                    });
                                if (has_active_turn && tick.is_multiple_of(3))
                                    || tick.is_multiple_of(15)
                                {
                                    r.refresh_agent_history(cx);
                                }
                            }
                        }
                    })
                    .is_ok();
                if !active {
                    break;
                }
            }
        })
        .detach();
    }

    pub(crate) fn refresh_agent_history(&mut self, cx: &mut Context<Self>) {
        self.start_agent_history_scan(true, cx);
    }

    fn start_agent_history_scan(&mut self, notify_now: bool, cx: &mut Context<Self>) {
        if self.agent_hub.scanning {
            return;
        }
        self.agent_hub.scanning = true;
        if notify_now {
            cx.notify();
        }
        let cache = cache_file_path();
        cx.spawn(async move |this, cx| {
            let list = cx
                .background_executor()
                .spawn(async move {
                    let providers = agent_history::default_providers();
                    agent_history::scan_all(&cache, &providers)
                })
                .await;
            let _ = this.update(cx, |r, cx| {
                let changed = r.agent_hub.sessions != list;
                let was_empty = r.agent_hub.sessions.is_empty();
                if changed {
                    r.agent_hub.sessions = list;
                    r.agent_hub.invalidate_sessions();
                }
                r.agent_hub.scanning = false;
                r.agent_hub.last_auto_scan = Some(std::time::Instant::now());
                let bound = r.sync_live_agent_sessions(cx);
                if changed || was_empty || bound {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Lightweight single-file refresh for active live agent panes: stats each bound pane's
    /// transcript file and re-parses ONLY the files whose `(mtime, size)` actually changed,
    /// keeping live context rings and the bottom `ctx` readout accurate within 1-3s.
    /// In P2P remote mode, triggers a throttled remote context refresh so remote agent context
    /// and titles stay live as well.
    pub(crate) fn refresh_active_pane_sessions(&mut self, cx: &mut Context<Self>) {
        if let Some(rc) = self.active_context.remote() {
            let peer_id = rc.peer_id.clone();
            let has_remote_agent = self.tabs.iter().any(|tab| {
                tab.context_peer.as_deref() == Some(peer_id.as_str())
                    && tab.layout.leaves().iter().any(|p| {
                        let v = p.read(cx);
                        v.ws == Some(Tool::Agents) || v.resolved_agent_id().is_some()
                    })
            });
            if has_remote_agent {
                let due = self
                    .agent_hub
                    .last_remote_refresh
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(3));
                if due {
                    self.agent_hub.last_remote_refresh = Some(std::time::Instant::now());
                    if let Some(rt) = &self.remote_rt {
                        rt.refresh_remote_context(peer_id);
                    }
                }
            }
            return;
        }

        let mut jobs: Vec<(String, PathBuf, (i64, u64), Option<SessionMeta>)> = Vec::new();
        let mut seen_paths: HashSet<PathBuf> = HashSet::new();
        let mut has_opencode_pane = false;

        for tab in &self.tabs {
            if tab.context_peer.is_some() {
                continue;
            }
            for pane in tab.layout.leaves() {
                let v = pane.read(cx);
                let Some(raw_aid) = v.agent_id().or_else(|| v.resolved_agent_id()) else {
                    continue;
                };
                let aid = agent::normalize_id(&raw_aid);
                if aid == "opencode" {
                    has_opencode_pane = true;
                    continue;
                }
                let existing = v
                    .agent_session_id
                    .as_deref()
                    .and_then(|sid| self.agent_hub.sessions.iter().find(|m| m.id == sid))
                    .cloned();
                let path_opt = v
                    .agent_transcript_path
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .or_else(|| existing.as_ref().map(|m| m.path.clone()));
                let Some(path) = path_opt else {
                    continue;
                };
                if !seen_paths.insert(path.clone()) {
                    continue;
                }
                let Some(stamp) = agent_history::file_stamp(&path) else {
                    continue;
                };
                if self.agent_hub.active_file_stamps.get(&path) == Some(&stamp) {
                    continue;
                }
                self.agent_hub.active_file_stamps.insert(path.clone(), stamp);
                jobs.push((aid, path, stamp, existing));
            }
        }
        if self.agent_hub.active_file_stamps.len() > 256 {
            self.agent_hub.active_file_stamps.clear();
        }

        let mut refresh_opencode_db = false;
        if has_opencode_pane {
            if let Some(db) = agent_history::opencode_db_path() {
                if let Some(stamp) = agent_history::file_stamp(&db) {
                    if self.agent_hub.opencode_db_stamp != Some(stamp) {
                        self.agent_hub.opencode_db_stamp = Some(stamp);
                        refresh_opencode_db = true;
                    }
                }
            }
        }

        self.maybe_refresh_local_usage(cx);
        if jobs.is_empty() && !refresh_opencode_db {
            return;
        }
        cx.spawn(async move |this, cx| {
            let (updated, oc_sessions): (Vec<SessionMeta>, Option<Vec<SessionMeta>>) = cx
                .background_executor()
                .spawn(async move {
                    let mut upd: Vec<SessionMeta> = jobs
                        .into_iter()
                        .filter_map(|(aid, path, _stamp, existing)| {
                            agent_history::refresh_single_session(&aid, &path, existing.as_ref())
                        })
                        .collect();
                    let oc = if refresh_opencode_db {
                        use agent_history::HistoryProvider as _;
                        let mut list = agent_history::OpenCodeProvider::default().extra_sessions();
                        for m in &mut list {
                            if let Some(cwd) = m.cwd.as_deref() {
                                m.project = agent_history::resolve_project_name_for_dir(cwd);
                            }
                        }
                        Some(list)
                    } else {
                        None
                    };
                    upd.shrink_to_fit();
                    (upd, oc)
                })
                .await;
            if updated.is_empty() && oc_sessions.is_none() {
                return;
            }
            let _ = this.update(cx, |r, cx| {
                let mut changed = false;
                if let Some(oc_list) = oc_sessions {
                    let existing_oc: Vec<SessionMeta> = r
                        .agent_hub
                        .sessions
                        .iter()
                        .filter(|s| s.agent == "opencode")
                        .cloned()
                        .collect();
                    if existing_oc != oc_list {
                        r.agent_hub.sessions.retain(|s| s.agent != "opencode");
                        r.agent_hub.sessions.extend(oc_list);
                        changed = true;
                    }
                }
                for m in updated {
                    if let Some(slot) = r
                        .agent_hub
                        .sessions
                        .iter_mut()
                        .find(|s| s.agent == m.agent && s.id == m.id)
                    {
                        if *slot != m {
                            *slot = m;
                            changed = true;
                        }
                    } else {
                        r.agent_hub.sessions.push(m);
                        changed = true;
                    }
                }
                if changed {
                    r.agent_hub
                        .sessions
                        .sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
                    r.agent_hub.invalidate_sessions();
                    r.sync_live_agent_sessions(cx);
                    r.refresh_open_context_popover(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn refresh_open_context_popover(&mut self, cx: &mut Context<Self>) {
        let Some(ref pop) = self.agent_hub.ctx_popover else {
            return;
        };
        let agent = pop.agent.clone();
        let sid = pop.session_id.clone();
        if let Some(rc) = self.active_context.remote() {
            if let (Some(rt), Some(session_id)) = (&self.remote_rt, sid) {
                rt.fetch_context_breakdown(rc.peer_id.clone(), agent, session_id);
            }
            return;
        }
        let Some(path) = pop.path.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let sid_bg = sid.clone();
            let bd = cx
                .background_executor()
                .spawn(async move {
                    agent_history::analyze_context_breakdown_for_session(
                        &agent,
                        &path,
                        sid_bg.as_deref(),
                    )
                })
                .await;
            let _ = this.update(cx, |r, cx| {
                if let Some(ref mut cur_pop) = r.agent_hub.ctx_popover {
                    if cur_pop.session_id == sid {
                        cur_pop.breakdown = bd;
                        cur_pop.loading = false;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn open_context_popover(
        &mut self,
        pos: Point<Pixels>,
        anchor_bottom: bool,
        agent: String,
        session_id: Option<String>,
        path: Option<PathBuf>,
        title: String,
        fallback_used: Option<u64>,
        fallback_window: Option<u64>,
        fallback_frac: f32,
        fallback_label: String,
        cx: &mut Context<Self>,
    ) {
        self.agent_hub.menu = None;
        self.agent_hub.agent_menu = false;
        self.agent_hub.quota_popover = None;
        self.agent_hub.model_popover = None;
        self.agent_hub.git_popover = None;
        self.agent_hub.tasks_popover = None;
        let remote_peer = self.active_context.peer_id().map(str::to_string);
        let has_source = if remote_peer.is_some() {
            session_id.is_some() && self.remote_rt.is_some()
        } else {
            path.is_some()
        };
        self.agent_hub.ctx_popover = Some(ContextPopover {
            pos,
            anchor_bottom,
            agent: agent.clone(),
            session_id: session_id.clone(),
            path: path.clone(),
            title,
            fallback_used,
            fallback_window,
            fallback_frac,
            fallback_label,
            loading: has_source,
            breakdown: None,
        });
        cx.notify();
        if let Some(peer_id) = remote_peer {
            if let (Some(rt), Some(sid)) = (&self.remote_rt, session_id) {
                rt.fetch_context_breakdown(peer_id, agent, sid);
            }
            return;
        }
        if let Some(p) = path {
            cx.spawn(async move |this, cx| {
                let sid_bg = session_id.clone();
                let bd = cx
                    .background_executor()
                    .spawn(async move {
                        agent_history::analyze_context_breakdown_for_session(
                            &agent,
                            &p,
                            sid_bg.as_deref(),
                        )
                    })
                    .await;
                let _ = this.update(cx, |r, cx| {
                    if let Some(ref mut cur_pop) = r.agent_hub.ctx_popover {
                        if cur_pop.session_id == session_id {
                            cur_pop.breakdown = bd;
                            cur_pop.loading = false;
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        }
    }

    fn toggle_context_popover_from_bar(
        &mut self,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let pane = Self::primary_agent_pane(tab, cx);
        let v = pane.read(cx);
        let sid = v.agent_session_id.clone();
        let bound_meta = sid.as_deref().and_then(|id| self.find_session_meta(id));
        let agent = bound_meta
            .as_ref()
            .map(|m| m.agent.clone())
            .or_else(|| v.resolved_agent_id().map(|a| agent::normalize_id(&a)))
            .unwrap_or_else(|| "claude".into());
        let path = v
            .agent_transcript_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| bound_meta.as_ref().map(|m| m.path.clone()));
        if let Some(ref existing) = self.agent_hub.ctx_popover {
            if existing.anchor_bottom && existing.session_id == sid && existing.path == path {
                self.agent_hub.ctx_popover = None;
                cx.notify();
                return;
            }
        }
        let screen_ctx = v
            .session
            .as_ref()
            .and_then(|s| agent::screen_context_usage(&s.screen_text()));
        let rc = resolve_context(bound_meta.as_ref(), screen_ctx.as_ref());
        let title = bound_meta
            .as_ref()
            .map(|m| m.display_title().to_string())
            .or_else(|| self.resolve_pane_auto_title(v, true))
            .unwrap_or_else(|| agent::display_name(&agent).to_string());
        let (fu, fw, ff, fl) = match rc {
            Some(r) => (r.used_tokens, r.window_tokens, r.frac, r.bar_label),
            None => (None, None, 0.0, "0%".into()),
        };
        self.open_context_popover(
            gpui::point(pos.x, pos.y - px(12.)),
            true,
            agent,
            sid,
            path,
            title,
            fu,
            fw,
            ff,
            fl,
            cx,
        );
    }

    fn maybe_refresh_local_usage(&mut self, cx: &mut Context<Self>) {
        if self.active_context.is_remote() {
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let pane = Self::primary_agent_pane(tab, cx);
        let v = pane.read(cx);
        let Some(raw_aid) = v.resolved_agent_id() else {
            return;
        };
        let aid = agent::normalize_id(&raw_aid);
        if !matches!(aid.as_str(), "agy" | "claude" | "codex" | "opencode") {
            return;
        }
        let billing = agent_history::detect_billing_mode(&aid);
        if billing == BillingMode::Api {
            return;
        }
        if aid == "agy" {
            self.maybe_refresh_live_quota(false, cx);
        }
        if let Some(at) = self.agent_hub.local_usage_at.get(&aid) {
            if at.elapsed() < Duration::from_secs(30) {
                return;
            }
        }
        self.agent_hub
            .local_usage_at
            .insert(aid.clone(), std::time::Instant::now());
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        cx.spawn(async move |this, cx| {
            let aid_bg = aid.clone();
            let sum = cx
                .background_executor()
                .spawn(async move { agent_history::summarize_recent_usage(&aid_bg, now_secs) })
                .await;
            let _ = this.update(cx, |r, cx| {
                let changed = match sum {
                    Some(s) => {
                        let same = r.agent_hub.local_usage.get(&aid) == Some(&s);
                        if !same {
                            r.agent_hub.local_usage.insert(aid.clone(), s.clone());
                        }
                        if let Some(ref mut qp) = r.agent_hub.quota_popover {
                            if qp.agent == aid {
                                qp.local_usage = Some(s);
                                qp.loading = false;
                            }
                        }
                        !same
                    }
                    None => {
                        if let Some(ref mut qp) = r.agent_hub.quota_popover {
                            if qp.agent == aid {
                                qp.loading = false;
                            }
                        }
                        false
                    }
                };
                if changed || r.agent_hub.quota_popover.is_some() {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn maybe_refresh_live_quota(&mut self, force: bool, cx: &mut Context<Self>) {
        let aid = "agy".to_string();
        if self.agent_hub.live_quota_fetching.contains(&aid) {
            return;
        }
        if !force {
            if let Some(at) = self.agent_hub.live_quota_at.get(&aid) {
                if at.elapsed() < Duration::from_secs(120) {
                    return;
                }
            }
        }
        let active_model = self.tabs.get(self.active).and_then(|tab| {
            let pane = Self::primary_agent_pane(tab, cx);
            let v = pane.read(cx);
            let bound_meta = v
                .agent_session_id
                .as_deref()
                .and_then(|sid| self.agent_hub.sessions.iter().find(|m| m.id == sid));
            let screen_txt = v
                .session
                .as_ref()
                .map(|s| s.screen_text())
                .unwrap_or_default();
            resolve_pane_model_raw(Some(&aid), bound_meta, v, &screen_txt)
        });
        self.agent_hub.live_quota_fetching.insert(aid.clone());
        self.agent_hub
            .live_quota_at
            .insert(aid.clone(), std::time::Instant::now());
        if let Some(ref mut qp) = self.agent_hub.quota_popover {
            if qp.agent == aid && qp.quota.is_none() {
                qp.loading = true;
            }
        }
        cx.spawn(async move |this, cx| {
            let fetched = cx
                .background_executor()
                .spawn(async move { agent_history::fetch_antigravity_quota(active_model.as_deref()) })
                .await;
            let _ = this.update(cx, |r, cx| {
                r.agent_hub.live_quota_fetching.remove(&aid);
                if let Some(q) = fetched {
                    r.agent_hub.live_quota.insert(aid.clone(), q.clone());
                    if let Some(ref mut qp) = r.agent_hub.quota_popover {
                        if qp.agent == aid {
                            qp.quota = Some(agent_history::select_antigravity_quota_for_model(
                                &q,
                                qp.model.as_deref(),
                            ));
                            qp.loading = false;
                        }
                    }
                    cx.notify();
                } else if let Some(ref mut qp) = r.agent_hub.quota_popover {
                    if qp.agent == aid {
                        qp.loading = false;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn effort_cache_key(aid: &str, model_raw: Option<&str>) -> Option<String> {
        let m = model_raw.map(str::trim).filter(|s| !s.is_empty())?;
        let base = agent::model_base_key(m);
        let key = if base.is_empty() {
            m.to_ascii_lowercase()
        } else {
            base
        };
        Some(format!("{aid}:{key}"))
    }

    fn resolve_account_sync(
        &self,
        aid: &str,
        v: &TermView,
        bound_meta: Option<&SessionMeta>,
    ) -> Option<AgentAccountInfo> {
        match aid {
            "agy" => agent_history::load_antigravity_account(&data_dir()).or_else(|| {
                v.last_screen_account.as_ref().map(|lbl| AgentAccountInfo {
                    label: lbl.clone(),
                    plan_tier: None,
                    source: AccountSource::Screen,
                })
            }),
            "claude" => agent_history::load_claude_account_from_config()
                .or_else(|| self.agent_hub.live_account.get("claude").cloned()),
            "codex" => {
                let mut acct = self.agent_hub.live_account.get("codex").cloned();
                let plan = bound_meta
                    .and_then(|m| m.quota.as_ref())
                    .and_then(|q| q.plan.clone());
                if let Some(ref mut a) = acct {
                    if a.plan_tier.is_none() {
                        a.plan_tier = plan;
                    }
                } else if let Some(p) = plan {
                    acct = Some(AgentAccountInfo {
                        label: "ChatGPT".into(),
                        plan_tier: Some(p),
                        source: AccountSource::Config,
                    });
                }
                acct
            }
            _ => None,
        }
    }

    fn maybe_refresh_account(&mut self, aid: &str, force: bool, cx: &mut Context<Self>) {
        if aid != "claude" && aid != "codex" {
            return;
        }
        if aid == "claude" && agent_history::load_claude_account_from_config().is_some() && !force {
            return;
        }
        if self.agent_hub.live_account_fetching.contains(aid) {
            return;
        }
        if !force {
            if let Some(at) = self.agent_hub.live_account_at.get(aid) {
                if at.elapsed() < Duration::from_secs(300) {
                    return;
                }
            }
        }
        let aid_owned = aid.to_string();
        self.agent_hub.live_account_fetching.insert(aid_owned.clone());
        self.agent_hub
            .live_account_at
            .insert(aid_owned.clone(), std::time::Instant::now());
        cx.spawn(async move |this, cx| {
            let aid_bg = aid_owned.clone();
            let fetched = cx
                .background_executor()
                .spawn(async move {
                    match aid_bg.as_str() {
                        "claude" => agent_history::fetch_claude_account_cli(),
                        "codex" => agent_history::fetch_codex_account_cli(),
                        _ => None,
                    }
                })
                .await;
            let _ = this.update(cx, |r, cx| {
                r.agent_hub.live_account_fetching.remove(&aid_owned);
                if let Some(acct) = fetched {
                    r.agent_hub.live_account.insert(aid_owned.clone(), acct.clone());
                    if let Some(ref mut qp) = r.agent_hub.quota_popover {
                        if qp.agent == aid_owned {
                            qp.account = Some(acct);
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn active_pending_effort(&self, aid: &str) -> Option<String> {
        self.agent_hub
            .effort_pending
            .as_ref()
            .filter(|(a, _, at)| a == aid && at.elapsed() < Duration::from_secs(3))
            .map(|(_, lvl, _)| lvl.clone())
    }

    fn resolve_effort_info(
        &self,
        aid: &str,
        model_raw: Option<&str>,
    ) -> Option<AgentEffortInfo> {
        let pending = self.active_pending_effort(aid);
        match aid {
            "agy" => {
                let is_orchestrator = model_raw
                    .is_some_and(|m| m.to_ascii_lowercase().contains("orchestrator"));
                if is_orchestrator {
                    return Some(AgentEffortInfo {
                        adjustable: false,
                        current: None,
                        available: Vec::new(),
                        readonly_reason: None,
                    });
                }
                let key = Self::effort_cache_key(aid, model_raw)?;
                let mut info = self.agent_hub.effort_caps.get(&key)?.clone();
                if info.adjustable {
                    let tel_eff = agent_history::load_agy_telemetry_cache(&data_dir()).and_then(
                        |tel| {
                            let tel_model = tel.model_display.as_deref().or(tel.model_id.as_deref());
                            let same = match (model_raw, tel_model) {
                                (Some(m), Some(tm)) => agent::same_model_base(m, tm),
                                _ => true,
                            };
                            same.then_some(tel.effort).flatten()
                        },
                    );
                    let resolved_cur = pending
                        .or(tel_eff)
                        .or_else(|| model_raw.and_then(agent_history::extract_effort_from_model))
                        .or(info.current);
                    info.current = resolved_cur;
                }
                Some(info)
            }
            "claude" => {
                let mut info = agent_history::infer_claude_effort_info(
                    model_raw,
                    agent_history::load_claude_settings_effort().as_deref(),
                );
                if info.adjustable {
                    if let Some(p) = pending {
                        info.current = Some(p);
                    }
                }
                Some(info)
            }
            "codex" => Some(agent_history::infer_codex_effort_info(
                model_raw,
                agent_history::load_codex_config_effort().as_deref(),
            )),
            _ => None,
        }
    }

    fn maybe_refresh_effort(
        &mut self,
        aid: &str,
        model_raw: Option<String>,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        if aid != "agy" {
            return;
        }
        let Some(key) = Self::effort_cache_key(aid, model_raw.as_deref()) else {
            return;
        };
        if !force && self.agent_hub.effort_caps.contains_key(&key) {
            return;
        }
        if model_raw
            .as_deref()
            .is_some_and(|m| m.to_ascii_lowercase().contains("orchestrator"))
        {
            return;
        }
        if self.agent_hub.effort_fetching.contains(&key) {
            return;
        }
        self.agent_hub.effort_fetching.insert(key.clone());
        if let Some(ref mut qp) = self.agent_hub.quota_popover {
            if qp.agent == aid && qp.effort.is_none() {
                qp.effort_loading = true;
            }
        }
        if let Some(ref mut mp) = self.agent_hub.model_popover {
            if mp.agent == aid && mp.effort.is_none() {
                mp.effort_loading = true;
            }
        }
        cx.spawn(async move |this, cx| {
            let m_bg = model_raw.clone();
            let fetched = cx
                .background_executor()
                .spawn(async move { agent_history::fetch_antigravity_effort(m_bg.as_deref()) })
                .await;
            let _ = this.update(cx, |r, cx| {
                r.agent_hub.effort_fetching.remove(&key);
                if let Some(info) = fetched {
                    r.agent_hub.effort_caps.insert(key.clone(), info.clone());
                }
                if let Some(m) = r
                    .agent_hub
                    .quota_popover
                    .as_ref()
                    .filter(|qp| qp.agent == "agy")
                    .map(|qp| qp.model_raw.clone())
                {
                    let eff = r.resolve_effort_info("agy", m.as_deref());
                    if let Some(ref mut qp) = r.agent_hub.quota_popover {
                        qp.effort = eff;
                        qp.effort_loading = false;
                    }
                }
                if let Some(m) = r
                    .agent_hub
                    .model_popover
                    .as_ref()
                    .filter(|mp| mp.agent == "agy")
                    .map(|mp| mp.model_raw.clone())
                {
                    let eff = r.resolve_effort_info("agy", m.as_deref());
                    if let Some(ref mut mp) = r.agent_hub.model_popover {
                        mp.effort = eff;
                        mp.effort_loading = false;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn effort_switch_block_reason(&self, aid: &str, cx: &App) -> Option<&'static str> {
        if aid != "agy" && aid != "claude" {
            return Some("ag.effort_codex_readonly");
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return Some("ag.effort_need_idle");
        };
        let pane = Self::primary_agent_pane(tab, cx);
        let v = pane.read(cx);
        let pane_aid = v
            .resolved_agent_id()
            .map(|a| agent::normalize_id(&a));
        if pane_aid.as_deref() != Some(aid) {
            return Some("ag.effort_need_idle");
        }
        let state = v.agent_label().map(|(_, st)| st);
        if state != Some(AgentState::Idle) {
            return Some("ag.effort_need_idle");
        }
        let Some(ref sess) = v.session else {
            return Some("ag.effort_need_idle");
        };
        if !sess.is_agent_prompt_empty() {
            return Some("ag.effort_need_empty_input");
        }
        if aid == "agy"
            && agent_history::load_antigravity_editor_mode().as_deref() == Some("vim")
            && agy_screen_in_vim_non_insert(&sess.screen_text())
        {
            return Some("ag.effort_need_insert_mode");
        }
        None
    }

    fn sync_open_popovers_after_effort(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let pane = Self::primary_agent_pane(tab, cx);
        let screen_txt = pane
            .read(cx)
            .session
            .as_ref()
            .map(|s| s.screen_text())
            .unwrap_or_default();
        if let Some(screen_m) = agent::screen_model_name(&screen_txt) {
            pane.update(cx, |v, _| {
                v.last_screen_model = Some(screen_m);
            });
        }
        let v = pane.read(cx);
        let sid = v.agent_session_id.clone();
        let bound_meta = sid
            .as_deref()
            .and_then(|id| self.agent_hub.sessions.iter().find(|m| m.id == id))
            .cloned();
        let aid = bound_meta
            .as_ref()
            .map(|m| m.agent.clone())
            .or_else(|| v.resolved_agent_id().map(|a| agent::normalize_id(&a)))
            .unwrap_or_else(|| "agy".into());
        let model_raw = resolve_pane_model_raw(Some(&aid), bound_meta.as_ref(), v, &screen_txt);
        let model = model_raw.as_deref().map(agent_history::format_model_short);
        let effort = self.resolve_effort_info(&aid, model_raw.as_deref());
        if let Some(ref mut qp) = self.agent_hub.quota_popover {
            if qp.agent == aid {
                qp.model = model;
                qp.model_raw = model_raw.clone();
                qp.effort = effort.clone();
            }
        }
        if let Some(ref mut mp) = self.agent_hub.model_popover {
            if mp.agent == aid {
                mp.model_raw = model_raw;
                mp.effort = effort;
            }
        }
        cx.notify();
    }

    fn switch_active_agent_effort(&mut self, aid: &str, level: &str, cx: &mut Context<Self>) {
        let Some(norm_lvl) = agent_history::normalize_effort_level(level) else {
            return;
        };
        if let Some(reason_key) = self.effort_switch_block_reason(aid, cx) {
            self.toast_kind(ToastKind::Warn, t(reason_key), cx);
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        {
            let pane = Self::primary_agent_pane(tab, cx);
            let v = pane.read(cx);
            let Some(ref sess) = v.session else {
                return;
            };
            sess.write(format!("/effort {norm_lvl}\r").into_bytes());
        }
        self.agent_hub.effort_pending =
            Some((aid.to_string(), norm_lvl.clone(), std::time::Instant::now()));
        if let Some(ref mut qp) = self.agent_hub.quota_popover {
            if qp.agent == aid {
                if let Some(ref mut eff) = qp.effort {
                    eff.current = Some(norm_lvl.clone());
                }
            }
        }
        if let Some(ref mut mp) = self.agent_hub.model_popover {
            if mp.agent == aid {
                if let Some(ref mut eff) = mp.effort {
                    eff.current = Some(norm_lvl.clone());
                }
            }
        }
        cx.notify();

        let aid_owned = aid.to_string();
        cx.spawn(async move |this, cx| {
            for delay_ms in [250_u64, 650_u64] {
                cx.background_executor()
                    .timer(Duration::from_millis(delay_ms))
                    .await;
                let keep_going = this
                    .update(cx, |r, cx| {
                        r.sync_open_popovers_after_effort(cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
            let _ = this.update(cx, |r, cx| {
                if r.agent_hub
                    .effort_pending
                    .as_ref()
                    .is_some_and(|(a, _, _)| a == &aid_owned)
                {
                    r.agent_hub.effort_pending = None;
                    r.sync_open_popovers_after_effort(cx);
                }
            });
        })
        .detach();
    }

    fn toggle_quota_popover_from_bar(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if self.agent_hub.quota_popover.is_some() {
            self.agent_hub.quota_popover = None;
            cx.notify();
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let pane = Self::primary_agent_pane(tab, cx);
        let v = pane.read(cx);
        let sid = v.agent_session_id.clone();
        let bound_meta = sid
            .as_deref()
            .and_then(|id| self.agent_hub.sessions.iter().find(|m| m.id == id))
            .cloned();
        let aid = bound_meta
            .as_ref()
            .map(|m| m.agent.clone())
            .or_else(|| v.resolved_agent_id().map(|a| agent::normalize_id(&a)))
            .unwrap_or_else(|| "agy".into());
        let screen_txt = v
            .session
            .as_ref()
            .map(|s| s.screen_text())
            .unwrap_or_default();
        let model_raw = resolve_pane_model_raw(Some(&aid), bound_meta.as_ref(), v, &screen_txt);
        let model = model_raw
            .as_deref()
            .map(agent_history::format_model_short);
        let screen_q = agent::screen_quota_usage(&screen_txt);
        let (quota, resets_hint) = if let Some(q) = bound_meta.as_ref().and_then(|m| m.quota.clone())
        {
            (Some(q), None)
        } else if let Some(lq) = self.agent_hub.live_quota.get(&aid) {
            (
                Some(agent_history::select_antigravity_quota_for_model(
                    lq,
                    model_raw.as_deref(),
                )),
                None,
            )
        } else if let Some(sq) = screen_q {
            (
                Some(SubscriptionQuota {
                    plan: None,
                    primary: QuotaWindow {
                        label: sq.label,
                        used_pct: sq.used_pct,
                        resets_at: None,
                    },
                    secondary: None,
                    groups: Vec::new(),
                    updated_at: 0,
                }),
                sq.resets_hint,
            )
        } else {
            (None, None)
        };
        let cached_local = self.agent_hub.local_usage.get(&aid).cloned();
        let need_fetch = matches!(aid.as_str(), "agy" | "claude" | "codex");
        let account = self.resolve_account_sync(&aid, v, bound_meta.as_ref());
        let effort = self.resolve_effort_info(&aid, model_raw.as_deref());
        let effort_loading = aid == "agy" && effort.is_none() && model_raw.is_some();

        self.agent_hub.menu = None;
        self.agent_hub.agent_menu = false;
        self.agent_hub.ctx_popover = None;
        self.agent_hub.model_popover = None;
        self.agent_hub.git_popover = None;
        self.agent_hub.tasks_popover = None;
        self.agent_hub.quota_popover = Some(QuotaPopover {
            pos: gpui::point(pos.x, pos.y - px(12.)),
            agent: aid.clone(),
            model,
            model_raw: model_raw.clone(),
            account,
            effort,
            effort_loading,
            quota: quota.clone(),
            resets_hint,
            local_usage: cached_local.clone(),
            loading: (aid == "agy" && quota.is_none()) || (need_fetch && cached_local.is_none()),
        });
        cx.notify();

        if aid == "agy" {
            self.maybe_refresh_live_quota(quota.is_none(), cx);
            self.maybe_refresh_effort(&aid, model_raw, false, cx);
        } else {
            self.maybe_refresh_account(&aid, false, cx);
        }
        if need_fetch {
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            cx.spawn(async move |this, cx| {
                let aid_bg = aid.clone();
                let sum = cx
                    .background_executor()
                    .spawn(async move { agent_history::summarize_recent_usage(&aid_bg, now_secs) })
                    .await;
                let _ = this.update(cx, |r, cx| {
                    if let Some(ref s) = sum {
                        r.agent_hub.local_usage.insert(aid.clone(), s.clone());
                        r.agent_hub
                            .local_usage_at
                            .insert(aid.clone(), std::time::Instant::now());
                    }
                    if let Some(ref mut qp) = r.agent_hub.quota_popover {
                        if qp.agent == aid {
                            qp.local_usage = sum;
                            qp.loading = false;
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        }
    }

    fn build_model_popover(&self, pos: Point<Pixels>, cx: &App) -> Option<ModelPopover> {
        let tab = self.tabs.get(self.active)?;
        let pane = Self::primary_agent_pane(tab, cx);
        let v = pane.read(cx);
        let ag_lbl = v.agent_label();
        let state = ag_lbl.as_ref().map(|(_, st)| *st);
        let working = state == Some(AgentState::Working);
        let bound_meta = v
            .agent_session_id
            .as_deref()
            .and_then(|sid| self.find_session_meta(sid));
        let aid = bound_meta
            .as_ref()
            .map(|m| m.agent.clone())
            .or_else(|| v.resolved_agent_id().map(|a| agent::normalize_id(&a)))
            .unwrap_or_else(|| "agy".into());
        let screen_txt = v
            .session
            .as_ref()
            .map(|s| s.screen_text())
            .unwrap_or_default();
        let screen_ctx = (!screen_txt.is_empty())
            .then(|| agent::screen_context_usage(&screen_txt))
            .flatten();
        let ctx_info = resolve_context(bound_meta.as_ref(), screen_ctx.as_ref());
        let model_raw = resolve_pane_model_raw(Some(&aid), bound_meta.as_ref(), v, &screen_txt);
        let billing = if bound_meta.as_ref().and_then(|m| m.quota.as_ref()).is_some() {
            BillingMode::Subscription
        } else {
            agent_history::detect_billing_mode(&aid)
        };
        let model_short = model_raw
            .as_deref()
            .map(agent_history::format_model_short)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| agent::display_name(&aid).to_string());

        let effort = self.resolve_effort_info(&aid, model_raw.as_deref());
        let effort_loading = aid == "agy" && effort.is_none() && model_raw.is_some();

        Some(ModelPopover {
            pos,
            agent: aid,
            billing,
            state,
            model_short,
            model_raw,
            effort,
            effort_loading,
            window_tokens: ctx_info.and_then(|c| c.window_tokens),
            working_secs: working.then(|| v.agent_state_since.elapsed().as_secs()),
            speed_tps: bound_meta.as_ref().and_then(|m| m.speed_tps()),
            last_output_tokens: bound_meta.as_ref().and_then(|m| m.last_output_tokens),
            last_turn_ms: bound_meta.as_ref().and_then(|m| m.last_turn_ms),
        })
    }

    fn toggle_model_popover_from_bar(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if self.agent_hub.model_popover.is_some() {
            self.agent_hub.model_popover = None;
            cx.notify();
            return;
        }
        let Some(pop) = self.build_model_popover(gpui::point(pos.x, pos.y - px(12.)), cx) else {
            return;
        };
        let aid_pop = pop.agent.clone();
        let model_raw_pop = pop.model_raw.clone();

        self.agent_hub.menu = None;
        self.agent_hub.agent_menu = false;
        self.agent_hub.ctx_popover = None;
        self.agent_hub.quota_popover = None;
        self.agent_hub.git_popover = None;
        self.agent_hub.tasks_popover = None;
        self.agent_hub.model_popover = Some(pop);
        cx.notify();

        if aid_pop == "agy" {
            self.maybe_refresh_effort(&aid_pop, model_raw_pop, false, cx);
        }
    }

    fn toggle_git_popover_from_bar(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if self.agent_hub.git_popover.is_some() {
            self.agent_hub.git_popover = None;
            cx.notify();
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let pane = Self::primary_agent_pane(tab, cx);
        let v = pane.read(cx);
        let bound_meta = v
            .agent_session_id
            .as_deref()
            .and_then(|sid| self.agent_hub.sessions.iter().find(|m| m.id == sid));
        let dir = tab
            .task
            .as_ref()
            .and_then(|t| t.worktree.clone())
            .or_else(|| v.shell_cwd().map(PathBuf::from))
            .or_else(|| bound_meta.and_then(|m| m.cwd.as_deref()).map(PathBuf::from));
        let Some(dir) = dir.filter(|p| p.is_dir()) else {
            return;
        };
        let branch_label = tab
            .task
            .as_ref()
            .and_then(|t| t.branch.clone())
            .or_else(|| worktree::fast_git_branch(&dir))
            .unwrap_or_else(|| "HEAD".into());

        self.agent_hub.menu = None;
        self.agent_hub.agent_menu = false;
        self.agent_hub.ctx_popover = None;
        self.agent_hub.quota_popover = None;
        self.agent_hub.model_popover = None;
        self.agent_hub.tasks_popover = None;
        self.agent_hub.git_popover = Some(GitLogPopover {
            pos: gpui::point(pos.x, pos.y - px(12.)),
            dir: dir.clone(),
            branch_label,
            loading: true,
            snapshot: None,
        });
        cx.notify();
        self.load_git_popover_commits(dir, cx);
    }

    pub(crate) fn refresh_focused_pane_tasks(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let pane = Self::primary_agent_pane(tab, cx);
        let v = pane.read(cx);
        let pane_id = v.pane_id.clone();
        let shell_pid = v
            .session
            .as_ref()
            .filter(|s| !s.exited.load(std::sync::atomic::Ordering::Acquire))
            .and_then(|s| s.shell_pid());
        let Some(shell_pid) = shell_pid else {
            self.agent_hub.pane_tasks.remove(&pane_id);
            if let Some(ref mut tp) = self.agent_hub.tasks_popover {
                if tp.pane_id == pane_id {
                    tp.tasks.clear();
                }
            }
            return;
        };
        let aid = v.resolved_agent_id().map(|a| agent::normalize_id(&a));
        let sid_opt = v.agent_session_id.clone();
        let bound_meta = sid_opt
            .as_deref()
            .and_then(|sid| self.agent_hub.sessions.iter().find(|m| m.id == sid));
        let is_jsonl = |p: &Path| p.extension().and_then(|e| e.to_str()) == Some("jsonl");
        let transcript_path = v
            .agent_transcript_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .filter(|p| is_jsonl(p) && p.is_file())
            .or_else(|| {
                bound_meta
                    .map(|m| m.path.clone())
                    .filter(|p| is_jsonl(p) && p.is_file())
            })
            .or_else(|| {
                if aid.as_deref() == Some("agy") {
                    sid_opt
                        .as_deref()
                        .and_then(agent_history::agy_transcript_path_for_session)
                } else {
                    None
                }
            });
        let pane_cwd = v
            .shell_cwd()
            .or_else(|| bound_meta.and_then(|m| m.cwd.clone()));
        if self.agent_hub.pane_tasks_fetching.contains(&pane_id) {
            return;
        }
        let min_gap = if self.agent_hub.tasks_popover.is_some() {
            Duration::from_millis(800)
        } else {
            Duration::from_millis(1500)
        };
        if !force {
            if let Some(snap) = self.agent_hub.pane_tasks.get(&pane_id) {
                if snap.shell_pid == shell_pid && snap.updated_at.elapsed() < min_gap {
                    return;
                }
            }
        }
        self.agent_hub.pane_tasks_fetching.insert(pane_id.clone());
        cx.spawn(async move |this, cx| {
            let aid_bg = aid.clone();
            let tasks = cx
                .background_executor()
                .spawn(async move {
                    let mut tasks = ssh_term_proto::proc_info::list_shell_tasks(
                        shell_pid,
                        aid_bg.as_deref(),
                    );
                    if aid_bg.as_deref() == Some("agy") {
                        let resolved_tp = transcript_path.or_else(|| {
                            ssh_term_proto::proc_info::agy_conversation_arg_for_shell(shell_pid)
                                .as_deref()
                                .and_then(agent_history::agy_transcript_path_for_session)
                        });
                        if let Some(ref tp) = resolved_tp {
                            let agy_tasks = agent_history::parse_agy_background_tasks(tp);
                            let active_hints: Vec<ssh_term_proto::proc_info::DetachedTaskHint> =
                                agy_tasks
                                    .into_iter()
                                    .filter(|t| {
                                        t.running
                                            && (t.pid_hint.is_some() || t.started_secs.is_some())
                                    })
                                    .map(|t| ssh_term_proto::proc_info::DetachedTaskHint {
                                        command: t.command,
                                        cwd: pane_cwd.clone(),
                                        started_secs: t.started_secs,
                                        pid_hint: t.pid_hint,
                                    })
                                    .collect();
                            if !active_hints.is_empty() {
                                let existing_pids: Vec<u32> = tasks
                                    .iter()
                                    .flat_map(|t| {
                                        std::iter::once(t.pid)
                                            .chain(t.subtree_pids.iter().copied())
                                    })
                                    .collect();
                                let matched =
                                    ssh_term_proto::proc_info::match_detached_agent_tasks(
                                        &active_hints,
                                        &existing_pids,
                                    );
                                for (hi, mut proc_task) in matched {
                                    if !active_hints[hi].command.is_empty() {
                                        proc_task.command = active_hints[hi].command.clone();
                                    }
                                    tasks.push(proc_task);
                                }
                                tasks.sort_by_key(|t| {
                                    (t.started_secs.unwrap_or(u64::MAX), t.pid)
                                });
                            }
                        }
                    }
                    tasks
                })
                .await;
            let _ = this.update(cx, |r, cx| {
                r.agent_hub.pane_tasks_fetching.remove(&pane_id);
                let changed = r
                    .agent_hub
                    .pane_tasks
                    .get(&pane_id)
                    .is_none_or(|prev| prev.shell_pid != shell_pid || prev.tasks != tasks);
                r.agent_hub.pane_tasks.insert(
                    pane_id.clone(),
                    PaneTaskSnapshot {
                        shell_pid,
                        tasks: tasks.clone(),
                        updated_at: std::time::Instant::now(),
                    },
                );
                let mut pop_changed = false;
                if let Some(ref mut tp) = r.agent_hub.tasks_popover {
                    if tp.pane_id == pane_id {
                        if tp.tasks != tasks {
                            tp.tasks = tasks;
                            pop_changed = true;
                        }
                    }
                }
                if changed || pop_changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn ensure_pane_tasks_poller(&mut self, cx: &mut Context<Self>) {
        if self.agent_hub.pane_tasks_poll_running || self.tool != crate::activity::Tool::Agents {
            return;
        }
        let has_local = self
            .tabs
            .get(self.active)
            .map(|t| Self::primary_agent_pane(t, cx))
            .and_then(|p| p.read(cx).session.as_ref().and_then(|s| s.shell_pid()))
            .is_some();
        if !has_local {
            return;
        }
        self.agent_hub.pane_tasks_poll_running = true;
        cx.spawn(async move |this, cx| {
            loop {
                let delay = this
                    .update(cx, |r, _| {
                        if r.tool != crate::activity::Tool::Agents {
                            None
                        } else if r.agent_hub.tasks_popover.is_some() {
                            Some(Duration::from_millis(1000))
                        } else {
                            Some(Duration::from_millis(2000))
                        }
                    })
                    .ok()
                    .flatten();
                let Some(delay) = delay else {
                    let _ = this.update(cx, |r, _| {
                        r.agent_hub.pane_tasks_poll_running = false;
                    });
                    return;
                };
                cx.background_executor().timer(delay).await;
                let keep_going = this
                    .update(cx, |r, cx| {
                        if r.tool != crate::activity::Tool::Agents {
                            r.agent_hub.pane_tasks_poll_running = false;
                            return false;
                        }
                        let has_local = r
                            .tabs
                            .get(r.active)
                            .map(|t| Self::primary_agent_pane(t, cx))
                            .is_some_and(|p| {
                                p.read(cx).session.as_ref().is_some_and(|s| {
                                    !s.exited.load(std::sync::atomic::Ordering::Acquire)
                                        && s.shell_pid().is_some()
                                })
                            });
                        if !has_local {
                            r.agent_hub.pane_tasks_poll_running = false;
                            return false;
                        }
                        r.refresh_focused_pane_tasks(false, cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }
            }
        })
        .detach();
    }

    fn toggle_tasks_popover_from_bar(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if self.agent_hub.tasks_popover.is_some() {
            self.agent_hub.tasks_popover = None;
            cx.notify();
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let pane = Self::primary_agent_pane(tab, cx);
        let v = pane.read(cx);
        let pane_id = v.pane_id.clone();
        let Some(_shell_pid) = v
            .session
            .as_ref()
            .filter(|s| !s.exited.load(std::sync::atomic::Ordering::Acquire))
            .and_then(|s| s.shell_pid())
        else {
            return;
        };
        let (agent_label, agent_working) = v
            .agent_label()
            .map(|(n, st)| (n, st == AgentState::Working))
            .unwrap_or_else(|| (String::new(), false));
        let tasks = self
            .agent_hub
            .pane_tasks
            .get(&pane_id)
            .map(|s| s.tasks.clone())
            .unwrap_or_default();

        self.agent_hub.menu = None;
        self.agent_hub.agent_menu = false;
        self.agent_hub.ctx_popover = None;
        self.agent_hub.quota_popover = None;
        self.agent_hub.model_popover = None;
        self.agent_hub.git_popover = None;
        self.agent_hub.tasks_popover = Some(TasksPopover {
            pos: gpui::point(pos.x, pos.y - px(12.)),
            pane_id,
            agent_label,
            agent_working,
            tasks,
        });
        cx.notify();
        self.refresh_focused_pane_tasks(true, cx);
    }

    fn terminate_pane_task(
        &mut self,
        pane_id: String,
        pid: u32,
        name: String,
        subtree_pids: Vec<u32>,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let ok = cx
                .background_executor()
                .spawn(async move { ssh_term_proto::proc_info::terminate_task_pids(&subtree_pids, force) })
                .await;
            let _ = this.update(cx, |r, cx| {
                let pid_s = pid.to_string();
                if ok {
                    let key = if force {
                        "ag.task_killed"
                    } else {
                        "ag.task_stopped"
                    };
                    r.toast_kind(
                        ToastKind::Success,
                        tf(key, &[("name", &name), ("pid", &pid_s)]),
                        cx,
                    );
                } else {
                    r.toast_kind(
                        ToastKind::Warn,
                        tf("ag.task_stop_fail", &[("name", &name), ("pid", &pid_s)]),
                        cx,
                    );
                }
                if let Some(snap) = r.agent_hub.pane_tasks.get_mut(&pane_id) {
                    snap.tasks.retain(|t| t.pid != pid);
                }
                if let Some(ref mut tp) = r.agent_hub.tasks_popover {
                    if tp.pane_id == pane_id {
                        tp.tasks.retain(|t| t.pid != pid);
                    }
                }
                cx.notify();
            });
            cx.background_executor()
                .timer(Duration::from_millis(180))
                .await;
            let _ = this.update(cx, |r, cx| {
                r.refresh_focused_pane_tasks(true, cx);
            });
        })
        .detach();
    }

    fn interrupt_pane_by_id(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            for leaf in tab.layout.leaves() {
                let v = leaf.read(cx);
                if v.pane_id == pane_id {
                    if let Some(ref s) = v.session {
                        s.write(vec![0x03]);
                    }
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(220))
                            .await;
                        let _ = this.update(cx, |r, cx| {
                            r.refresh_focused_pane_tasks(true, cx);
                        });
                    })
                    .detach();
                    return;
                }
            }
        }
    }

    fn load_git_popover_commits(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let dir_bg = dir.clone();
        cx.spawn(async move |this, cx| {
            let snap = cx
                .background_executor()
                .spawn(async move { worktree::git_recent_commits(&dir_bg, 20) })
                .await;
            let _ = this.update(cx, |r, cx| {
                if let Some(ref mut gp) = r.agent_hub.git_popover {
                    if gp.dir == dir {
                        if let Some(ref s) = snap {
                            gp.branch_label = s.branch.clone();
                        }
                        gp.snapshot = snap;
                        gp.loading = false;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn open_context_popover_for_meta(
        &mut self,
        meta: &SessionMeta,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let d = meta.context_detail();
        let (fu, fw, ff, fl) = match d {
            Some(det) => (
                Some(det.used),
                Some(det.window),
                det.frac,
                det.bar_label,
            ),
            None => (meta.ctx_used, meta.ctx_window, 0.0, "0%".into()),
        };
        self.open_context_popover(
            pos,
            false,
            meta.agent.clone(),
            Some(meta.id.clone()),
            Some(meta.path.clone()),
            meta.display_title().to_string(),
            fu,
            fw,
            ff,
            fl,
            cx,
        );
    }

    fn open_context_popover_for_running_pane(
        &mut self,
        pane: &Entity<TermView>,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let v = pane.read(cx);
        let sid = v.agent_session_id.clone();
        let bound_meta = sid.as_deref().and_then(|id| self.find_session_meta(id));
        if let Some(ref meta) = bound_meta {
            self.open_context_popover_for_meta(meta, pos, cx);
            return;
        }
        let agent = v
            .resolved_agent_id()
            .map(|a| agent::normalize_id(&a))
            .unwrap_or_else(|| "claude".into());
        let path = v
            .agent_transcript_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let screen_ctx = v
            .session
            .as_ref()
            .and_then(|s| agent::screen_context_usage(&s.screen_text()));
        let rc = resolve_context(None, screen_ctx.as_ref());
        let title = self
            .resolve_pane_auto_title(v, true)
            .unwrap_or_else(|| agent::display_name(&agent).to_string());
        let (fu, fw, ff, fl) = match rc {
            Some(r) => (r.used_tokens, r.window_tokens, r.frac, r.bar_label),
            None => (None, None, 0.0, "0%".into()),
        };
        self.open_context_popover(pos, false, agent, sid, path, title, fu, fw, ff, fl, cx);
    }

    /// Resolve a pane's auto-generated title from its bound history summary or visible prompt.
    fn resolve_pane_auto_title(&self, v: &TermView, allow_auto: bool) -> Option<String> {
        if !allow_auto {
            return None;
        }
        if !(v.agent.is_some() || v.agent_session_id.is_some() || v.ws == Some(Tool::Agents)) {
            return None;
        }
        if let Some(sid) = v.agent_session_id.as_deref() {
            if let Some(meta) = self.find_session_meta(sid) {
                if meta.title.is_some()
                    || meta.first_prompt.is_some()
                    || meta.last_prompt.is_some()
                {
                    return Some(truncate_tab_title(meta.display_title(), 36));
                }
            }
        }
        v.meaningful_agent_caption()
    }

    /// Resolve an automatic tab title when the tab name was left unset or auto-generated.
    pub(crate) fn resolve_auto_tab_title(&self, tab: &Tab, cx: &App) -> Option<String> {
        let primary = Self::primary_agent_pane(tab, cx);
        let v = primary.read(cx);
        let allow_auto = tab.name.is_none() || v.auto_title;
        if let Some(t) = self.resolve_pane_auto_title(v, allow_auto) {
            return Some(t);
        }
        if tab.name.is_none() {
            for leaf in tab.layout.leaves() {
                if leaf.entity_id() == primary.entity_id() {
                    continue;
                }
                let lv = leaf.read(cx);
                if let Some(t) = self.resolve_pane_auto_title(lv, true) {
                    return Some(t);
                }
            }
        }
        None
    }

    /// Resolve `(short_label, full_project_dir)` for an Agent tab prefix badge and hover tooltip.
    pub(crate) fn agent_tab_project(&self, tab: &Tab, cx: &App) -> Option<(String, String)> {
        let panes = tab.layout.leaves();
        let bound_cwd = |v: &TermView| -> Option<String> {
            let sid = v.agent_session_id.as_deref()?;
            self.agent_hub
                .sessions
                .iter()
                .find(|m| m.id == sid)
                .and_then(|m| m.cwd.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let pane_cwd_of = |v: &TermView| -> Option<String> {
            v.shell_cwd()
                .or_else(|| bound_cwd(v))
                .or_else(|| v.initial_cwd.clone())
        };

        let task_repo = tab
            .task
            .as_ref()
            .map(|tk| tk.repo.display().to_string())
            .filter(|s| !s.trim().is_empty());
        let has_wt = tab
            .task
            .as_ref()
            .and_then(|tk| tk.worktree.as_ref())
            .is_some();

        let primary = Self::primary_agent_pane(tab, cx);
        let pane_cwd = pane_cwd_of(primary.read(cx))
            .or_else(|| panes.iter().find_map(|p| pane_cwd_of(p.read(cx))));

        let raw_dir = if has_wt {
            task_repo.or(pane_cwd)
        } else {
            pane_cwd.or(task_repo)
        }?;

        let dir = raw_dir.trim();
        if dir.is_empty() {
            return None;
        }
        Some((compact_project_label(dir), dir.to_string()))
    }

    /// Trigger a throttled background scan on agent state changes and schedule one follow-up
    /// scan so delayed AI summary titles / newly created JSONL logs appear automatically.
    pub(crate) fn maybe_auto_refresh_agent_history(
        &mut self,
        urgent: bool,
        cx: &mut Context<Self>,
    ) {
        let now = std::time::Instant::now();
        let min_gap = if urgent {
            Duration::from_secs(2)
        } else {
            Duration::from_secs(6)
        };
        let can_scan_now = !self.agent_hub.scanning
            && self
                .agent_hub
                .last_auto_scan
                .is_none_or(|t| now.duration_since(t) >= min_gap);
        if can_scan_now {
            self.agent_hub.last_auto_scan = Some(now);
            self.refresh_agent_history(cx);
        }

        if urgent && !self.agent_hub.follow_up_scan_scheduled {
            let needs_summary = self.tabs.iter().any(|t| {
                t.layout.leaves().iter().any(|p| {
                    let v = p.read(cx);
                    let is_auto = t.name.is_none() || v.auto_title;
                    if v.agent.is_none() {
                        return false;
                    }
                    if matches!(v.agent, Some((_, AgentState::Working))) {
                        return true;
                    }
                    if !is_auto {
                        return false;
                    }
                    match v.agent_session_id.as_deref() {
                        Some(sid) => !self
                            .agent_hub
                            .sessions
                            .iter()
                            .any(|m| m.id == sid && m.title.is_some()),
                        None => true,
                    }
                })
            });
            if needs_summary {
                self.agent_hub.follow_up_scan_scheduled = true;
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(1400))
                        .await;
                    let _ = this.update(cx, |r, cx| {
                        r.agent_hub.follow_up_scan_scheduled = false;
                        let bound = r.sync_live_agent_sessions(cx);
                        if !r.agent_hub.scanning {
                            r.agent_hub.last_auto_scan = Some(std::time::Instant::now());
                            r.refresh_agent_history(cx);
                        } else if bound {
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
    }

    /// Bind unbound live agent panes (`claude`, `codex`, `agy`, etc.) to their active
    /// history session ID so live panes merge with disk history and titles stay in sync.
    /// Returns `true` if any pane received a new session ID binding.
    pub(crate) fn sync_live_agent_sessions(&mut self, cx: &mut Context<Self>) -> bool {
        let active_peer = self.active_context.peer_id().map(str::to_string);
        let is_remote = active_peer.is_some();
        let all_sessions = self.effective_agent_sessions_all();

        let mut bound_sids: HashSet<String> = HashSet::new();
        let mut bound_panes: Vec<BoundPaneSnapshot> = Vec::new();
        let mut bound_entities: Vec<Entity<TermView>> = Vec::new();
        let mut unbound: Vec<UnboundPaneSnapshot> = Vec::new();
        let mut unbound_entities: Vec<Entity<TermView>> = Vec::new();
        let mut rebound_count = 0usize;

        for tab in &self.tabs {
            if tab.context_peer != active_peer {
                continue;
            }
            let task_repo = tab
                .task
                .as_ref()
                .map(|t| norm_match_cwd(&t.repo.to_string_lossy()))
                .filter(|s| !s.is_empty());
            for pane in tab.layout.leaves() {
                let (
                    cur_sid,
                    cur_tp,
                    raw_aid,
                    shell_cwd,
                    initial_cwd,
                    started_unix,
                    cleared_sids,
                    cleared_at,
                    screen_compact,
                    osc_raw,
                ) = {
                    let v = pane.read(cx);
                    let screen_compact = v
                        .session
                        .as_ref()
                        .map(|s| compact_match_lower(&s.screen_text()))
                        .unwrap_or_default();
                    let osc_raw = v.session.as_ref().map(|s| s.title()).unwrap_or_default();
                    (
                        v.agent_session_id.clone(),
                        v.agent_transcript_path.clone(),
                        v.agent_id().or_else(|| v.resolved_agent_id()),
                        v.shell_cwd(),
                        v.initial_cwd.clone(),
                        v.agent_started_unix,
                        v.agent_cleared_sids.clone(),
                        v.agent_cleared_at,
                        screen_compact,
                        osc_raw,
                    )
                };
                let cwd = shell_cwd
                    .or(initial_cwd)
                    .or_else(|| task_repo.clone())
                    .map(|d| norm_match_cwd(&d))
                    .filter(|s| !s.is_empty());
                let osc_clean = clean_non_generic_osc_title(&osc_raw, cwd.as_deref());

                if let Some(sid) = cur_sid {
                    // Follow any `continued-in` handoff chain so a pane automatically tracks the
                    // successor session after context continuation.
                    let mut final_sid = sid.clone();
                    for _ in 0..8 {
                        let next = all_sessions
                            .iter()
                            .find(|m| m.id == final_sid)
                            .and_then(|m| m.continued_in.clone());
                        match next {
                            Some(ns) if ns != final_sid => final_sid = ns,
                            _ => break,
                        }
                    }
                    let matched_meta = all_sessions.iter().find(|m| m.id == final_sid);
                    let matched_path = matched_meta.map(|m| m.path.display().to_string());
                    let followed_chain = final_sid != sid;
                    let upgrade_tp = !is_remote
                        && matched_path.as_deref().is_some_and(|mp| {
                            cur_tp.is_none()
                                || (mp.ends_with(".jsonl")
                                    && !cur_tp.as_deref().is_some_and(|cp| cp.ends_with(".jsonl")))
                        });
                    if followed_chain || upgrade_tp {
                        let new_sid = final_sid.clone();
                        let new_tp = matched_path;
                        pane.update(cx, |v, _| {
                            v.agent_session_id = Some(new_sid);
                            if !is_remote {
                                if let Some(tp) = new_tp {
                                    v.agent_transcript_path = Some(tp);
                                }
                            }
                            if followed_chain {
                                v.last_screen_model = None;
                                v.last_screen_account = None;
                            }
                        });
                        if followed_chain {
                            rebound_count += 1;
                        }
                    }
                    bound_sids.insert(final_sid.clone());
                    if !followed_chain {
                        if let Some(aid) = raw_aid.map(|a| agent::normalize_id(&a)) {
                            let (cur_updated, cur_hints) = matched_meta
                                .map(|m| (m.updated, session_match_hints(m)))
                                .unwrap_or((started_unix, Vec::new()));
                            bound_panes.push(BoundPaneSnapshot {
                                agent_id: aid,
                                cwd,
                                cur_sid: final_sid,
                                cur_updated,
                                cur_hints,
                                cleared_sids,
                                screen_compact,
                                osc_clean,
                            });
                            bound_entities.push(pane.clone());
                        }
                    }
                    continue;
                }
                if let Some(raw_aid) = raw_aid {
                    let agent_id = agent::normalize_id(&raw_aid);
                    unbound.push(UnboundPaneSnapshot {
                        agent_id,
                        cwd,
                        started_unix,
                        cleared_sids,
                        cleared_at,
                        screen_compact,
                        osc_clean,
                    });
                    unbound_entities.push(pane.clone());
                }
            }
        }
        if unbound.is_empty() && bound_panes.is_empty() {
            if rebound_count > 0 {
                cx.notify();
                return true;
            }
            return false;
        }

        let now_secs = agent_history::now_unix_secs();
        let min_pane_start = unbound
            .iter()
            .filter_map(|u| (u.started_unix > 0).then_some(u.started_unix))
            .min()
            .unwrap_or(now_secs)
            .saturating_sub(30);
        let content_match_scopes: Vec<(&str, Option<&str>)> = unbound
            .iter()
            .filter(|u| !u.osc_clean.is_empty() || !u.screen_compact.is_empty())
            .map(|u| (u.agent_id.as_str(), u.cwd.as_deref()))
            .chain(
                bound_panes
                    .iter()
                    .filter(|b| !b.osc_clean.is_empty() || !b.screen_compact.is_empty())
                    .map(|b| (b.agent_id.as_str(), b.cwd.as_deref())),
            )
            .collect();

        let mut by_key: HashMap<(String, String), MatchCand> = HashMap::new();
        for m in &all_sessions {
            if bound_sids.contains(&m.id) {
                continue;
            }
            let aid = agent::normalize_id(&m.agent);
            let ws = m
                .cwd
                .as_deref()
                .map(norm_match_cwd)
                .filter(|s| !s.is_empty());
            let recent_unbound = !unbound.is_empty() && m.updated >= min_pane_start;
            let recent_handoff = bound_panes.iter().any(|bp| {
                bp.agent_id == aid
                    && cwd_matches(bp.cwd.as_deref(), ws.as_deref())
                    && (aid == "opencode"
                        || (m.updated > bp.cur_updated
                            && (m.started >= bp.cur_updated.saturating_sub(2) || m.ctx_reset)))
            });
            let recent = recent_unbound || recent_handoff;
            let scope_match = !recent
                && content_match_scopes.iter().any(|(ua, uc)| {
                    *ua == aid
                        && match (*uc, ws.as_deref()) {
                            (Some(pc), Some(cw)) => pc == cw,
                            _ => true,
                        }
                });
            if !recent && !scope_match {
                continue;
            }
            let hints = session_match_hints(m);
            if !recent && hints.is_empty() {
                continue;
            }
            by_key.insert(
                (aid.clone(), m.id.clone()),
                MatchCand {
                    agent_id: aid,
                    cid: m.id.clone(),
                    workspace: ws,
                    first_ts: m.started,
                    last_ts: m.updated,
                    ctx_reset: m.ctx_reset,
                    has_title: m.title.is_some(),
                    is_child: m.parent_id.is_some(),
                    hints,
                },
            );
        }

        if !is_remote && unbound.iter().any(|u| u.agent_id == "agy") {
            for (cid, display, workspace, ts) in agent_history::lookup_antigravity_history_tail() {
                if bound_sids.contains(&cid) {
                    continue;
                }
                let norm_ws = workspace
                    .as_deref()
                    .map(norm_match_cwd)
                    .filter(|s| !s.is_empty());
                let entry = by_key
                    .entry(("agy".to_string(), cid.clone()))
                    .or_insert_with(|| MatchCand {
                        agent_id: "agy".to_string(),
                        cid,
                        workspace: norm_ws.clone(),
                        first_ts: ts,
                        last_ts: ts,
                        ctx_reset: false,
                        has_title: false,
                        is_child: false,
                        hints: Vec::new(),
                    });
                entry.first_ts = entry.first_ts.min(ts);
                entry.last_ts = entry.last_ts.max(ts);
                if entry.workspace.is_none() {
                    entry.workspace = norm_ws;
                }
                let p = display.trim();
                if !p.is_empty() && !p.starts_with('/') && !entry.hints.iter().any(|x| x == p) {
                    entry.hints.push(p.to_string());
                }
            }
        }

        let mut cands: Vec<MatchCand> = by_key.into_values().collect();
        if cands.is_empty() {
            if rebound_count > 0 {
                cx.notify();
                return true;
            }
            return false;
        }
        cands.sort_by_key(|c| std::cmp::Reverse(c.last_ts));

        let mut need_scan = false;
        for (idx, new_sid, needs_title_scan) in
            plan_bound_clear_handoffs(&bound_panes, &cands, &mut bound_sids)
        {
            let is_opencode = bound_panes[idx].agent_id == "opencode";
            let old_sid = bound_panes[idx].cur_sid.clone();
            let matched_path = (!is_remote).then(|| {
                all_sessions
                    .iter()
                    .find(|m| m.id == new_sid)
                    .map(|m| m.path.display().to_string())
            })
            .flatten();
            bound_entities[idx].update(cx, |v, _| {
                // Keep OpenCode switching bidirectional (`/sessions`, `/new`, child views):
                // do not permanently blacklist the previous session ID.
                if !is_opencode {
                    v.agent_cleared_sids.insert(old_sid);
                }
                v.agent_session_id = Some(new_sid);
                v.auto_title = true;
                v.last_screen_model = None;
                v.last_screen_account = None;
                if let Some(tp) = matched_path {
                    v.agent_transcript_path = Some(tp);
                }
            });
            rebound_count += 1;
            need_scan |= needs_title_scan;
        }

        let bindings = plan_unbound_bindings(&unbound, &cands, &bound_sids, now_secs);
        let bound_count = bindings.len();
        for (idx, cid, needs_title_scan) in bindings {
            let matched_path = (!is_remote)
                .then(|| {
                    all_sessions
                        .iter()
                        .find(|m| m.id == cid)
                        .map(|m| m.path.display().to_string())
                })
                .flatten();
            unbound_entities[idx].update(cx, |v, _| {
                v.agent_session_id = Some(cid);
                if let Some(tp) = matched_path {
                    v.agent_transcript_path = Some(tp);
                }
            });
            need_scan |= needs_title_scan;
        }
        if bound_count > 0 || rebound_count > 0 {
            if need_scan && !is_remote {
                self.maybe_auto_refresh_agent_history(true, cx);
            }
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Wake any restored local Agent panes in `tab_idx` that were queued for lazy auto-resume.
    pub(crate) fn wake_pending_agent_resumes_in_tab(
        &mut self,
        tab_idx: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self.tabs.get(tab_idx) else {
            return false;
        };
        let leaves = tab.layout.leaves();
        let mut woke = false;
        for pane in leaves {
            let pending = pane.update(cx, |v, _| v.pending_agent_resume.take());
            let Some(pending) = pending else {
                continue;
            };
            let transcript = pending.transcript_path.clone().or_else(|| {
                self.agent_hub
                    .sessions
                    .iter()
                    .find(|m| m.id == pending.session_id)
                    .map(|m| m.path.display().to_string())
            });
            pane.update(cx, |v, _| {
                v.agent_session_id = Some(pending.session_id.clone());
                v.last_screen_model = None;
                v.last_screen_account = None;
                if let Some(tp) = transcript {
                    v.agent_transcript_path = Some(tp);
                }
                v.agent_started_unix = agent_history::now_unix_secs();
                v.set_launched_agent(&pending.agent_id);
                v.resume_offer = None;
            });
            send_when_shell_ready(pane, pending.cmd, cx);
            woke = true;
        }
        if woke {
            self.agent_hub.invalidate_sessions();
            cx.notify();
        }
        woke
    }

    /// Wake the currently active Agent tab if it contains any restored panes awaiting lazy resume.
    pub(crate) fn wake_active_agent_tab_if_needed(&mut self, cx: &mut Context<Self>) {
        if self.settings_active()
            || self.tool.workspace() != Tool::Agents
            || !self.active_in_ws(cx)
        {
            return;
        }
        let has_pending = self.tabs.get(self.active).is_some_and(|t| {
            t.layout
                .leaves()
                .iter()
                .any(|p| p.read(cx).pending_agent_resume.is_some())
        });
        if has_pending {
            self.wake_pending_agent_resumes_in_tab(self.active, cx);
        }
    }

    /// Resume a historical coding session (or jump to its live pane if already open).
    pub(crate) fn resume_history_session(
        &mut self,
        meta: &SessionMeta,
        in_new_worktree: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // De-duplicate: if an open pane already owns this session ID, jump straight to it
        // (waking lazy-restored panes or re-launching exited shells in place).
        if !in_new_worktree {
            let existing = self
                .tabs
                .iter()
                .filter(|t| self.tab_in_active_context(t))
                .flat_map(|t| t.layout.leaves())
                .find(|p| {
                    let v = p.read(cx);
                    v.agent_session_id
                        .as_deref()
                        .is_some_and(|sid| sid == meta.id)
                        || matches!(
                            &v.spec,
                            Spec::Ssh(tg) if tg.p2p_session_id.as_deref() == Some(meta.id.as_str())
                        )
                });
            if let Some(pane) = existing {
                let had_pending = pane.read(cx).pending_agent_resume.is_some();
                self.focus_pane_anywhere(&pane, window, cx);
                if had_pending {
                    if pane.read(cx).pending_agent_resume.is_some() {
                        self.wake_pending_agent_resumes_in_tab(self.active, cx);
                    }
                } else {
                    let needs_relaunch = {
                        let v = pane.read(cx);
                        v.agent.is_none()
                            && v.ws == Some(Tool::Agents)
                            && matches!(v.spec, Spec::Local)
                    };
                    if needs_relaunch {
                        if let Some(cmd_line) =
                            agent_resume::build_validated_resume_line(&meta.agent, &meta.id)
                                .map(|c| maybe_inject_agy_settings(&meta.agent, c))
                        {
                            let tp = meta.path.display().to_string();
                            let agent_name = meta.agent.clone();
                            pane.update(cx, |v, _| {
                                v.agent_transcript_path = Some(tp);
                                v.agent_started_unix = agent_history::now_unix_secs();
                                v.set_launched_agent(&agent_name);
                                v.resume_offer = None;
                            });
                            send_when_shell_ready(pane, cmd_line, cx);
                            cx.notify();
                        }
                    }
                }
                return;
            }
        }

        if let Some(rc) = self.active_context.remote().cloned() {
            if let Some(live) = rc
                .running_agents
                .iter()
                .find(|r| {
                    r.alive
                        && (r.session_id == meta.id
                            || r.orig_session_id.as_deref() == Some(meta.id.as_str()))
                })
                .cloned()
            {
                self.open_remote_agent_session_tab(
                    &rc,
                    &live,
                    Some(meta.id.clone()),
                    meta.title.clone().or_else(|| meta.first_prompt.clone()),
                    meta.cwd.clone(),
                    meta.branch.clone(),
                    window,
                    cx,
                );
                return;
            }
            let (cols, rows) = self.preferred_terminal_size(window, cx);
            if let Some(rt) = &self.remote_rt {
                rt.resume_remote_session(
                    rc.peer_id.clone(),
                    meta.agent.clone(),
                    meta.id.clone(),
                    meta.cwd.clone(),
                    meta.title.clone().or_else(|| meta.first_prompt.clone()),
                    meta.branch.clone(),
                    cols,
                    rows,
                );
            }
            return;
        }

        let Some(sref) = AgentSessionRef::id(meta.id.clone()) else {
            return;
        };
        let Some(plan) = agent_resume::plan(&meta.agent, &sref) else {
            return;
        };
        let Some(cmd_line) = agent_resume::shell_line(&plan.argv)
            .map(|c| maybe_inject_agy_settings(&meta.agent, c))
        else {
            return;
        };

        let orig_dir = meta.cwd.as_deref().map(PathBuf::from);
        let (spawn_dir, mut task_meta) = if in_new_worktree {
            if let Some(repo) = orig_dir
                .as_deref()
                .filter(|p| p.is_dir())
                .and_then(worktree::git_toplevel)
            {
                let short: String = meta.id.chars().take(8).collect();
                let branch = format!("agent/resume-{}", worktree::branch_to_path_slug(&short));
                let repo_name = repo
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "repo".into());
                let wt_path =
                    worktree::default_checkout_path(&configured_worktrees_root(), &repo_name, &branch);
                let base = worktree::git_current_branch(&repo).unwrap_or_else(|| "HEAD".into());
                match worktree::create_worktree(&repo, &wt_path, &branch, &base, false) {
                    Ok(()) => {
                        activity::log_push(
                            &self.exec_log,
                            "worktree",
                            &format!("git worktree add {} ({branch})", wt_path.display()),
                            true,
                            String::new(),
                        );
                        (
                            Some(wt_path.display().to_string()),
                            Some(TaskMeta {
                                id: ssh_term_proto::session_store::uuid_like(),
                                name: meta.display_title().chars().take(32).collect(),
                                repo,
                                worktree: Some(wt_path),
                                branch: Some(branch),
                                base: Some(base),
                                agent: meta.agent.clone(),
                                created: agent_history::now_unix_secs(),
                                state: TaskState::Active,
                            }),
                        )
                    }
                    Err(e) => {
                        self.toast_kind(
                            ToastKind::Error,
                            tf("ag.task_wt_failed", &[("e", &e)]),
                            cx,
                        );
                        return;
                    }
                }
            } else {
                (meta.cwd.clone(), None)
            }
        } else {
            match &orig_dir {
                Some(d) if d.is_dir() => (Some(d.display().to_string()), None),
                Some(_) => {
                    self.toast_kind(ToastKind::Warn, t("ag.cwd_missing"), cx);
                    (None, None)
                }
                None => (None, None),
            }
        };

        if let Some(ref d) = spawn_dir {
            remember_recent_project(d);
        }

        let pane = self.open_pane_with(
            Spec::Local,
            PaneInit {
                cwd: spawn_dir.clone(),
                agent_workbench: true,
                ..Default::default()
            },
            window,
            cx,
        );
        let sid = meta.id.clone();
        let tp = meta.path.display().to_string();
        let auto_t = meta.title.is_none();
        let agent_name = meta.agent.clone();
        pane.update(cx, |v, _| {
            v.ws = Some(Tool::Agents);
            v.agent_session_id = Some(sid);
            v.agent_transcript_path = Some(tp);
            v.auto_title = auto_t;
            v.agent_started_unix = agent_history::now_unix_secs();
            v.set_launched_agent(&agent_name);
        });
        let tab_title: String = meta.display_title().chars().take(28).collect();
        if task_meta.is_none() {
            if let Some(ref d) = spawn_dir {
                task_meta = Some(TaskMeta {
                    id: ssh_term_proto::session_store::uuid_like(),
                    name: tab_title.clone(),
                    repo: PathBuf::from(d),
                    worktree: None,
                    branch: meta.branch.clone(),
                    base: None,
                    agent: meta.agent.clone(),
                    created: agent_history::now_unix_secs(),
                    state: TaskState::Active,
                });
            }
        }
        let fh = pane.read(cx).focus.clone();
        self.tool = Tool::Agents;
        self.set_agent_session_open(true);
        let _ = config::update(|s| s.sidebar.tool = Tool::Agents.id().into());
        self.tabs.push(Tab {
            layout: Node::Leaf(pane.clone()),
            focused: pane.clone(),
            name: (!tab_title.is_empty()).then_some(tab_title),
            task: task_meta,
            zoomed: None,
            context_peer: self.active_context.peer_id().map(String::from),
        });
        self.active = self.tabs.len() - 1;
        self.leave_settings();
        self.overlay = crate::Overlay::None;
        window.focus(&fh, cx);
        send_when_shell_ready(pane, cmd_line, cx);
        cx.notify();
    }

    /// Resume a historical coding session in a side-by-side split beside the active Agent pane.
    /// Falls back to a new tab (or jumping to the existing live pane) if no Agent tab is focused.
    pub(crate) fn resume_history_session_split(
        &mut self,
        meta: &SessionMeta,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let already_open = self
            .tabs
            .iter()
            .filter(|t| self.tab_in_active_context(t))
            .flat_map(|t| t.layout.leaves())
            .any(|p| {
                p.read(cx)
                    .agent_session_id
                    .as_deref()
                    .is_some_and(|sid| sid == meta.id)
            });
        let active_agent_target = self
            .active_in_ws(cx)
            .then(|| {
                self.tabs
                    .get(self.active)
                    .filter(|t| Self::tab_module(t, cx) == Tool::Agents)
                    .map(|t| t.focused.clone())
            })
            .flatten();
        let (false, Some(target)) = (already_open, active_agent_target) else {
            self.resume_history_session(meta, false, window, cx);
            return;
        };

        let Some(sref) = AgentSessionRef::id(meta.id.clone()) else {
            return;
        };
        let Some(plan) = agent_resume::plan(&meta.agent, &sref) else {
            return;
        };
        let Some(cmd_line) = agent_resume::shell_line(&plan.argv)
            .map(|c| maybe_inject_agy_settings(&meta.agent, c))
        else {
            return;
        };

        let spawn_dir = match meta.cwd.as_deref().map(PathBuf::from) {
            Some(d) if d.is_dir() => Some(d.display().to_string()),
            Some(_) => {
                self.toast_kind(ToastKind::Warn, t("ag.cwd_missing"), cx);
                None
            }
            None => None,
        };
        if let Some(ref d) = spawn_dir {
            remember_recent_project(d);
        }

        let pane = self.open_pane_with(
            Spec::Local,
            PaneInit {
                cwd: spawn_dir,
                agent_workbench: true,
                ..Default::default()
            },
            window,
            cx,
        );
        let sid = meta.id.clone();
        let tp = meta.path.display().to_string();
        let auto_t = meta.title.is_none();
        let agent_name = meta.agent.clone();
        pane.update(cx, |v, _| {
            v.ws = Some(Tool::Agents);
            v.agent_session_id = Some(sid);
            v.agent_transcript_path = Some(tp);
            v.auto_title = auto_t;
            v.agent_started_unix = agent_history::now_unix_secs();
            v.set_launched_agent(&agent_name);
        });
        let fh = pane.read(cx).focus.clone();
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.layout.split(&target, pane.clone(), Dir::Vertical);
            tab.zoomed = None;
            tab.focused = pane.clone();
        }
        self.leave_settings();
        self.overlay = crate::Overlay::None;
        window.focus(&fh, cx);
        send_when_shell_ready(pane, cmd_line, cx);
        cx.notify();
    }

    /// Quick-launch a single coding agent in a new Agent tab.
    pub(crate) fn quick_launch_agent_in_dir(
        &mut self,
        agent_id: &str,
        cmd: &str,
        dir: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = dir.or_else(|| self.default_agent_project_dir(cx));
        if let Some(rc) = self.active_context.remote().cloned() {
            let (cols, rows) = self.preferred_terminal_size(window, cx);
            if let Some(rt) = &self.remote_rt {
                rt.launch_remote_agent(
                    rc.peer_id,
                    Some(agent_id.to_string()),
                    dir,
                    None,
                    cols,
                    rows,
                );
            }
            cx.notify();
            return;
        }
        if let Some(ref d) = dir {
            remember_recent_project(d);
        }
        let (launch_cmd, pre_sid) = agent::prepare_fresh_launch(agent_id, cmd);
        let launch_cmd = maybe_inject_agy_settings(agent_id, launch_cmd);
        let pane = self.open_pane_with(
            Spec::Local,
            PaneInit {
                cwd: dir.clone(),
                agent_workbench: true,
                ..Default::default()
            },
            window,
            cx,
        );
        pane.update(cx, |v, _| {
            v.ws = Some(Tool::Agents);
            v.auto_title = true;
            v.agent_started_unix = agent_history::now_unix_secs();
            v.set_launched_agent(agent_id);
            if let Some(sid) = pre_sid {
                v.agent_session_id = Some(sid);
            }
        });
        let fh = pane.read(cx).focus.clone();
        self.tool = Tool::Agents;
        self.set_agent_session_open(true);
        let _ = config::update(|s| s.sidebar.tool = Tool::Agents.id().into());
        self.tabs.push(Tab {
            layout: Node::Leaf(pane.clone()),
            focused: pane.clone(),
            name: None,
            task: None,
            zoomed: None,
            context_peer: self.active_context.peer_id().map(String::from),
        });
        self.active = self.tabs.len() - 1;
        self.leave_settings();
        self.overlay = crate::Overlay::None;
        window.focus(&fh, cx);
        send_when_shell_ready(pane, launch_cmd, cx);
        cx.notify();
    }

    fn default_agent_project_dir(&self, cx: &App) -> Option<String> {
        if let Some(rc) = self.active_context.remote() {
            if let Some(tab) = self.tabs.get(self.active).filter(|t| self.tab_in_active_context(t)) {
                let v = tab.focused.read(cx);
                if let Some(cwd) = v.shell_cwd().or_else(|| v.initial_cwd.clone()) {
                    if !cwd.trim().is_empty() {
                        return Some(cwd);
                    }
                }
            }
            if let Some(cwd) = rc
                .history_sessions
                .iter()
                .map(|h| h.cwd.trim())
                .find(|s| !s.is_empty())
            {
                return Some(cwd.to_string());
            }
            if let Some(home) = rc
                .capabilities
                .as_ref()
                .and_then(|c| c.home_dir.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(home.to_string());
            }
            if let Some(allowed) = rc
                .capabilities
                .as_ref()
                .and_then(|c| c.allowed_dirs.first())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                return Some(allowed.to_string());
            }
            return None;
        }
        if let Some(tab) = self.tabs.get(self.active) {
            if let Some(cwd) = tab.focused.read(cx).shell_cwd() {
                if dir_exists_cached(&cwd) {
                    if let Some(top) = worktree::fast_git_toplevel(Path::new(&cwd)) {
                        return Some(top.display().to_string());
                    }
                    return Some(cwd);
                }
            }
        }
        if let Some(recent) = config::get()
            .agents
            .recent_projects
            .iter()
            .find(|p| dir_exists_cached(p))
        {
            return Some(recent.clone());
        }
        if let Some(s) = self
            .agent_hub
            .sessions
            .iter()
            .find_map(|m| m.cwd.as_ref().filter(|c| dir_exists_cached(c)))
        {
            return Some(s.clone());
        }
        cached_home_dir().map(str::to_string)
    }

    /// Open the "New Agent Task" modal (worktree isolation + optional multi-agent fan-out).
    pub(crate) fn open_new_task_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_task_dialog_in(None, window, cx);
    }

    pub(crate) fn open_new_task_dialog_in(
        &mut self,
        dir_override: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_agent_hub_started(cx);
        let is_remote = self.active_context.is_remote();
        let init_dir = dir_override
            .filter(|d| !d.trim().is_empty() && (is_remote || Path::new(d).is_dir()))
            .or_else(|| self.default_agent_project_dir(cx))
            .unwrap_or_default();
        let choices = self.effective_agent_choices(true);
        let pinned_clis = config::get().agents.pinned_clis.clone();
        let (primary_init, _) = partition_agent_choices(&choices, &pinned_clis, &[]);
        let first_agent = primary_init
            .first()
            .or_else(|| choices.first())
            .map(|(id, _, _)| vec![id.clone()])
            .unwrap_or_default();

        let (is_git_repo, git_branch) = if is_remote {
            (false, None)
        } else {
            inspect_repo_git_state(&init_dir)
        };
        let init_dir_cached = init_dir.trim().to_string();

        let repo_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx);
            st.set_value(init_dir, window, cx);
            st
        });
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder(t("ag.task_name_ph")));
        let base_input = cx.new(|cx| InputState::new(window, cx).placeholder(t("ag.task_base_ph")));
        let prompt_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t("ag.task_prompt_ph"))
                .auto_grow(2, 5)
        });
        prompt_input.update(cx, |i, cx| i.focus(window, cx));

        let subs = vec![
            cx.subscribe_in(&repo_input, window, |this, inp, ev: &InputEvent, w, cx| {
                match ev {
                    InputEvent::PressEnter { .. } => this.submit_new_task(w, cx),
                    InputEvent::Change => {
                        let cur_dir = inp.read(cx).value().trim().to_string();
                        let remote_mode = this.active_context.is_remote();
                        if let Some(d) = this.agent_hub.new_task.as_mut() {
                            if d.cached_repo_dir != cur_dir {
                                let (is_git, branch) = if remote_mode {
                                    (false, None)
                                } else {
                                    inspect_repo_git_state(&cur_dir)
                                };
                                d.cached_repo_dir = cur_dir;
                                d.is_git_repo = is_git;
                                d.git_branch = branch;
                            }
                        }
                        cx.notify();
                    }
                    _ => {}
                }
            }),
            cx.subscribe_in(&name_input, window, |this, _, ev: &InputEvent, w, cx| {
                match ev {
                    InputEvent::PressEnter { .. } => this.submit_new_task(w, cx),
                    InputEvent::Change => {
                        if this
                            .agent_hub
                            .new_task
                            .as_ref()
                            .is_some_and(|d| d.use_worktree && d.is_git_repo)
                        {
                            cx.notify();
                        }
                    }
                    _ => {}
                }
            }),
            cx.subscribe_in(&base_input, window, |this, _, ev: &InputEvent, w, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.submit_new_task(w, cx);
                }
            }),
        ];

        self.agent_hub.new_task = Some(NewTaskDialog {
            repo_input,
            name_input,
            base_input,
            prompt_input,
            cached_repo_dir: init_dir_cached,
            is_git_repo,
            git_branch,
            use_worktree: false,
            companion_shell: false,
            multi_select: false,
            more_agents_open: false,
            selected_agents: first_agent,
            available_agents: choices,
            error: None,
            _subs: subs,
        });
        cx.notify();
    }

    pub(crate) fn submit_new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dlg) = self.agent_hub.new_task.as_ref() else {
            return;
        };
        let raw_dir = dlg.repo_input.read(cx).value().trim().to_string();
        let raw_name = dlg.name_input.read(cx).value().trim().to_string();
        let raw_base = dlg.base_input.read(cx).value().trim().to_string();
        let raw_prompt = dlg.prompt_input.read(cx).value().trim().to_string();
        let use_wt = dlg.use_worktree;
        let companion = dlg.companion_shell;
        let selected = dlg.selected_agents.clone();
        let choices = dlg.available_agents.clone();

        if let Some(rc) = self.active_context.remote().cloned() {
            if selected.is_empty() {
                self.toast_kind(ToastKind::Error, t("ag.task_err_agent"), cx);
                return;
            }
            let dir_opt = (!raw_dir.is_empty())
                .then_some(raw_dir)
                .or_else(|| self.default_agent_project_dir(cx));
            let title_opt = (!raw_name.is_empty()).then_some(raw_name);
            let (cols, rows) = self.preferred_terminal_size(window, cx);
            if let Some(rt) = &self.remote_rt {
                for aid in &selected {
                    rt.launch_remote_agent(
                        rc.peer_id.clone(),
                        Some(aid.clone()),
                        dir_opt.clone(),
                        title_opt.clone(),
                        cols,
                        rows,
                    );
                }
            }
            self.agent_hub.new_task = None;
            cx.notify();
            return;
        }

        let dir_path = PathBuf::from(&raw_dir);
        if raw_dir.is_empty() || !dir_path.is_dir() {
            self.toast_kind(ToastKind::Error, t("ag.task_err_dir"), cx);
            return;
        }
        if selected.is_empty() {
            self.toast_kind(ToastKind::Error, t("ag.task_err_agent"), cx);
            return;
        }

        remember_recent_project(&raw_dir);
        let seed = agent_history::now_unix_secs() as u64;
        let repo_top = worktree::git_toplevel(&dir_path);
        let base_branch = if !raw_base.is_empty() {
            raw_base
        } else {
            repo_top
                .as_deref()
                .and_then(worktree::git_current_branch)
                .unwrap_or_else(|| "HEAD".into())
        };
        let is_auto_name = raw_name.is_empty();
        let will_create_wt = use_wt && repo_top.is_some();
        let base_branch_name = worktree::branch_for_task(&raw_name, seed);
        let display_task_name = if !is_auto_name {
            raw_name.clone()
        } else if will_create_wt {
            base_branch_name
                .strip_prefix("agent/")
                .unwrap_or(&base_branch_name)
                .to_string()
        } else {
            selected
                .iter()
                .map(|id| agent::display_name(id))
                .collect::<Vec<_>>()
                .join(" + ")
        };

        let fan_out = selected.len() > 1;
        let mut created_panes: Vec<Entity<TermView>> = Vec::new();
        let mut first_wt: Option<PathBuf> = None;
        let mut first_branch: Option<String> = None;

        for aid in &selected {
            let raw_cmd = choices
                .iter()
                .find(|(id, _, _)| id == aid)
                .map(|(_, _, c)| c.clone())
                .unwrap_or_else(|| agent::default_cli_command(aid).to_string());
            let (cmd, pre_sid) = agent::prepare_fresh_launch(aid, &raw_cmd);
            let cmd = maybe_inject_agy_settings(aid, cmd);

            let (pane_cwd, wt_opt, br_opt) = if use_wt {
                if let Some(ref repo) = repo_top {
                    let branch = if fan_out {
                        format!("{base_branch_name}-{aid}")
                    } else {
                        base_branch_name.clone()
                    };
                    let repo_name = repo
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "repo".into());
                    let wt_path = worktree::default_checkout_path(
                        &configured_worktrees_root(),
                        &repo_name,
                        &branch,
                    );
                    if let Err(e) =
                        worktree::create_worktree(repo, &wt_path, &branch, &base_branch, false)
                    {
                        if let Some(d) = self.agent_hub.new_task.as_mut() {
                            d.error = Some(tf("ag.task_wt_failed", &[("e", &e)]));
                        }
                        cx.notify();
                        return;
                    }
                    activity::log_push(
                        &self.exec_log,
                        "worktree",
                        &format!("git worktree add {} ({branch})", wt_path.display()),
                        true,
                        String::new(),
                    );
                    let s = wt_path.display().to_string();
                    (s, Some(wt_path), Some(branch))
                } else {
                    (raw_dir.clone(), None, None)
                }
            } else {
                (raw_dir.clone(), None, None)
            };

            if first_wt.is_none() {
                first_wt = wt_opt;
                first_branch = br_opt;
            }

            let pane = self.open_pane_with(
                Spec::Local,
                PaneInit {
                    cwd: Some(pane_cwd),
                    agent_workbench: true,
                    ..Default::default()
                },
                window,
                cx,
            );
            pane.update(cx, |v, _| {
                v.ws = Some(Tool::Agents);
                v.auto_title = is_auto_name;
                v.agent_started_unix = seed as i64;
                v.set_launched_agent(aid);
                if let Some(sid) = pre_sid.clone() {
                    v.agent_session_id = Some(sid);
                }
            });
            send_when_shell_ready(pane.clone(), cmd, cx);
            if !raw_prompt.is_empty() {
                let pid = pane.read(cx).pane_id.clone();
                let prompt_copy = raw_prompt.clone();
                let (rtx, _rrx) = flume::bounded(1);
                // Reuse the 30s agent-idle readiness sender via PaneCmd::AgentPrompt after boot delay.
                let pane_clone = pane.clone();
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(800))
                        .await;
                    let _ = this.update_in(cx, |r, w, cx| {
                        r.handle_pane_cmd(
                            ssh_term_proto::policy_server::PaneCmd::AgentPrompt {
                                pane_id: pid,
                                prompt: prompt_copy,
                                reply: rtx,
                            },
                            w,
                            cx,
                        );
                    });
                })
                .detach();
                let _ = pane_clone;
            }
            created_panes.push(pane);
        }

        let Some(first_pane) = created_panes.first().cloned() else {
            return;
        };
        let mut layout = Node::Leaf(first_pane.clone());
        for extra in created_panes.iter().skip(1) {
            let leaves = layout.leaves();
            let last = leaves.last().unwrap().clone();
            layout.split(&last, extra.clone(), Dir::Vertical);
        }
        if companion && !fan_out {
            let comp_cwd = first_wt
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| raw_dir.clone());
            let comp = self.open_pane_with(
                Spec::Local,
                PaneInit {
                    cwd: Some(comp_cwd),
                    agent_workbench: true,
                    ..Default::default()
                },
                window,
                cx,
            );
            comp.update(cx, |v, _| v.ws = Some(Tool::Agents));
            layout.split(&first_pane, comp, Dir::Vertical);
        }

        let task_meta = TaskMeta {
            id: ssh_term_proto::session_store::uuid_like(),
            name: display_task_name.clone(),
            repo: repo_top.unwrap_or(dir_path),
            worktree: first_wt,
            branch: first_branch,
            base: Some(base_branch),
            agent: selected.join("+"),
            created: agent_history::now_unix_secs(),
            state: TaskState::Active,
        };
        let fh = first_pane.read(cx).focus.clone();
        self.agent_hub.new_task = None;
        self.tool = Tool::Agents;
        self.set_agent_session_open(true);
        let _ = config::update(|s| s.sidebar.tool = Tool::Agents.id().into());
        self.tabs.push(Tab {
            layout,
            focused: first_pane,
            name: (!is_auto_name).then_some(raw_name),
            task: Some(task_meta),
            zoomed: None,
            context_peer: self.active_context.peer_id().map(String::from),
        });
        self.active = self.tabs.len() - 1;
        self.leave_settings();
        self.overlay = crate::Overlay::None;
        window.focus(&fh, cx);
        cx.notify();
    }

    pub(crate) fn open_finish_task_dialog(&mut self, tab_idx: usize, cx: &mut Context<Self>) {
        let Some(task) = self.tabs.get(tab_idx).and_then(|t| t.task.clone()) else {
            return;
        };
        let (dirty, diff_stat) = if let Some(ref wt) = task.worktree {
            let d = worktree::checkout_has_dirty_files(wt, false).unwrap_or(false);
            let stat = worktree::git_diff_stat(wt, task.base.as_deref());
            (d, stat)
        } else {
            (false, String::new())
        };
        self.agent_hub.finish_task = Some(FinishTaskDialog {
            tab_idx,
            task,
            dirty,
            diff_stat,
            force: false,
            error: None,
        });
        cx.notify();
    }

    fn execute_finish_task(
        &mut self,
        remove_wt: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dlg) = self.agent_hub.finish_task.clone() else {
            return;
        };
        // Pre-flight check BEFORE closing any panes so locked / main / dirty worktrees fail
        // cleanly without disrupting active terminals.
        if remove_wt {
            if let Some(ref wt) = dlg.task.worktree {
                if let Err(e) =
                    worktree::preflight_remove_worktree(&dlg.task.repo, wt, dlg.force, false)
                {
                    self.toast_kind(ToastKind::Error, e, cx);
                    return;
                }
            }
        }
        self.agent_hub.finish_task = None;
        // Close the task tab first so any agent / companion shell holding the worktree directory
        // or files exits before `git worktree remove` deletes the checkout.
        if dlg.tab_idx < self.tabs.len() {
            self.close_tab(dlg.tab_idx, window, cx);
        }
        if remove_wt {
            if let Some(ref wt) = dlg.task.worktree {
                match worktree::remove_worktree(&dlg.task.repo, wt, dlg.force, false) {
                    Ok(()) => {
                        let p = wt.display().to_string();
                        activity::log_push(
                            &self.exec_log,
                            "worktree",
                            &format!("git worktree remove {p}"),
                            true,
                            String::new(),
                        );
                        self.toast_kind(
                            ToastKind::Success,
                            tf("ag.finish_removed", &[("p", &p)]),
                            cx,
                        );
                    }
                    Err(e) => {
                        self.toast_kind(ToastKind::Error, e, cx);
                    }
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn effective_agent_sessions_all(&self) -> Vec<SessionMeta> {
        if let Some(rc) = self.active_context.remote() {
            rc.history_as_session_metas()
        } else {
            self.agent_hub.sessions.clone()
        }
    }

    pub(crate) fn effective_agent_sessions(&self) -> Vec<SessionMeta> {
        self.effective_agent_sessions_all()
            .into_iter()
            .filter(|m| m.parent_id.is_none())
            .collect()
    }

    pub(crate) fn find_session_meta(&self, sid: &str) -> Option<SessionMeta> {
        if let Some(rc) = self.active_context.remote() {
            rc.history_as_session_metas()
                .into_iter()
                .find(|m| m.id == sid)
        } else {
            self.agent_hub
                .sessions
                .iter()
                .find(|m| m.id == sid)
                .cloned()
        }
    }

    fn effective_agent_choices(&self, force_refresh: bool) -> Vec<(String, String, String)> {
        if let Some(rc) = self.active_context.remote() {
            let ids = rc
                .capabilities
                .as_ref()
                .map(|c| c.installed_agents.clone())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| vec!["claude".into(), "codex".into(), "gemini".into()]);
            return ids
                .into_iter()
                .map(|id| {
                    let name = agent::display_name(&id).to_string();
                    let cmd = agent::default_cli_command(&id).to_string();
                    (id, name, cmd)
                })
                .collect();
        }
        available_agent_choices(force_refresh)
    }

    fn recent_project_dirs(&self) -> Vec<(String, String)> {
        if let Some(rc) = self.active_context.remote() {
            let mut out: Vec<(String, String)> = Vec::new();
            let mut seen = HashSet::new();
            let mut push = |name: String, raw: &str| {
                let trimmed = raw.trim();
                if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
                    return;
                }
                let n = if name.trim().is_empty() {
                    trimmed
                        .trim_end_matches(['/', '\\'])
                        .rsplit(['/', '\\'])
                        .next()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(trimmed)
                        .to_string()
                } else {
                    name
                };
                out.push((n, trimmed.to_string()));
            };
            for h in &rc.history_sessions {
                push(h.project.clone(), &h.cwd);
            }
            if let Some(home) = rc
                .capabilities
                .as_ref()
                .and_then(|c| c.home_dir.as_deref())
            {
                push(String::new(), home);
            }
            if let Some(dirs) = rc.capabilities.as_ref().map(|c| &c.allowed_dirs) {
                for d in dirs {
                    push(String::new(), d);
                }
            }
            out.truncate(6);
            return out;
        }
        let mut out: Vec<(String, String)> = Vec::new();
        let mut seen = HashSet::new();
        let mut push = |p: &str| {
            let trimmed = p.trim();
            if trimmed.is_empty() || !Path::new(trimmed).is_dir() {
                return;
            }
            if !seen.insert(trimmed.to_string()) {
                return;
            }
            let name = Path::new(trimmed)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| trimmed.to_string());
            out.push((name, trimmed.to_string()));
        };
        let recent = config::get().agents.recent_projects.clone();
        for p in &recent {
            push(p);
        }
        for m in &self.agent_hub.sessions {
            if let Some(c) = m.cwd.as_deref() {
                push(c);
            }
        }
        out.truncate(6);
        out
    }

    pub(crate) fn is_meta_archived(&self, meta: &SessionMeta) -> bool {
        let key = archive_key(&meta.agent, &meta.id);
        if self.agent_hub.archive.unarchived.contains(&key) {
            return false;
        }
        if self.agent_hub.archive.archived.contains(&key) {
            return true;
        }
        meta.agent == "codex"
            && meta
                .path
                .components()
                .any(|c| c.as_os_str() == "archived_sessions")
    }

    pub(crate) fn toggle_archive_session(&mut self, meta: &SessionMeta, cx: &mut Context<Self>) {
        let key = archive_key(&meta.agent, &meta.id);
        let currently = self.is_meta_archived(meta);
        if currently {
            self.agent_hub.archive.archived.remove(&key);
            self.agent_hub.archive.unarchived.insert(key);
        } else {
            self.agent_hub.archive.unarchived.remove(&key);
            self.agent_hub.archive.archived.insert(key);
        }
        self.agent_hub.invalidate_layout();
        save_archive_state(&self.agent_hub.archive);
        let title_short: String = meta.display_title().chars().take(28).collect();
        if !currently {
            if self
                .agent_hub
                .is_group_collapsed(&meta.project, SessionGroupStatus::Archived)
            {
                self.toast_kind(
                    ToastKind::Info,
                    tf("ag.archived_done", &[("name", &title_short)]),
                    cx,
                );
            }
        } else {
            self.toast_kind(
                ToastKind::Info,
                tf("ag.unarchived_done", &[("name", &title_short)]),
                cx,
            );
        }
        cx.notify();
    }

    pub(crate) fn collect_open_session_ids(&self, cx: &App) -> HashSet<String> {
        let mut open_sids: HashSet<String> = HashSet::new();
        for tab in &self.tabs {
            if Self::tab_module(tab, cx) == Tool::Agents {
                for pane in tab.layout.leaves() {
                    if let Some(ref sid) = pane.read(cx).agent_session_id {
                        open_sids.insert(sid.clone());
                    }
                }
            }
        }
        open_sids
    }

    pub(crate) fn enter_agent_select_mode(
        &mut self,
        initial_key: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.agent_hub.select_mode = true;
        self.agent_hub.menu = None;
        self.agent_hub.agent_menu = false;
        if let Some(k) = initial_key {
            self.agent_hub.selected_keys.insert(k.clone());
            self.agent_hub.last_selected_key = Some(k);
        }
        cx.notify();
    }

    pub(crate) fn exit_agent_select_mode(&mut self, cx: &mut Context<Self>) {
        self.agent_hub.select_mode = false;
        self.agent_hub.selected_keys.clear();
        self.agent_hub.last_selected_key = None;
        cx.notify();
    }

    pub(crate) fn toggle_select_agent_key(
        &mut self,
        key: String,
        shift: bool,
        ordered_visible_keys: &[String],
        cx: &mut Context<Self>,
    ) {
        if shift {
            if let Some(anchor) = self.agent_hub.last_selected_key.as_deref() {
                if let (Some(a), Some(b)) = (
                    ordered_visible_keys.iter().position(|k| k == anchor),
                    ordered_visible_keys.iter().position(|k| k == &key),
                ) {
                    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                    for k in &ordered_visible_keys[lo..=hi] {
                        self.agent_hub.selected_keys.insert(k.clone());
                    }
                    self.agent_hub.last_selected_key = Some(key);
                    cx.notify();
                    return;
                }
            }
        }
        if !self.agent_hub.selected_keys.remove(&key) {
            self.agent_hub.selected_keys.insert(key.clone());
        }
        self.agent_hub.last_selected_key = Some(key);
        cx.notify();
    }

    pub(crate) fn toggle_select_agent_group(
        &mut self,
        group_keys: &[String],
        cx: &mut Context<Self>,
    ) {
        if group_keys.is_empty() {
            return;
        }
        let all_selected = group_keys
            .iter()
            .all(|k| self.agent_hub.selected_keys.contains(k));
        if all_selected {
            for k in group_keys {
                self.agent_hub.selected_keys.remove(k);
            }
        } else {
            for k in group_keys {
                self.agent_hub.selected_keys.insert(k.clone());
            }
        }
        cx.notify();
    }

    pub(crate) fn archive_selected_sessions(&mut self, cx: &mut Context<Self>) {
        if self.agent_hub.selected_keys.is_empty() {
            return;
        }
        let open_sids = self.collect_open_session_ids(cx);
        let collapsed =
            crate::agent_history_dock::collapse_continuation_chains(&self.agent_hub.sessions);
        let mut by_key: HashMap<String, crate::agent_history_dock::CollapsedSession> =
            HashMap::new();
        for cs in collapsed {
            by_key.insert(archive_key(&cs.meta.agent, &cs.meta.id), cs);
        }
        let direct: HashMap<String, SessionMeta> = self
            .agent_hub
            .sessions
            .iter()
            .map(|m| (archive_key(&m.agent, &m.id), m.clone()))
            .collect();

        let keys: Vec<String> = self.agent_hub.selected_keys.iter().cloned().collect();
        let mut archived_convs = 0usize;
        for key in keys {
            if let Some(cs) = by_key.get(&key) {
                if open_sids.contains(&cs.meta.id)
                    || cs.chain_members.iter().any(|m| open_sids.contains(&m.id))
                {
                    continue;
                }
                archived_convs += 1;
                if cs.chain_members.is_empty() {
                    let k = archive_key(&cs.meta.agent, &cs.meta.id);
                    self.agent_hub.archive.unarchived.remove(&k);
                    self.agent_hub.archive.archived.insert(k);
                } else {
                    for m in &cs.chain_members {
                        let k = archive_key(&m.agent, &m.id);
                        self.agent_hub.archive.unarchived.remove(&k);
                        self.agent_hub.archive.archived.insert(k);
                    }
                }
            } else if let Some(m) = direct.get(&key) {
                if open_sids.contains(&m.id) {
                    continue;
                }
                archived_convs += 1;
                let k = archive_key(&m.agent, &m.id);
                self.agent_hub.archive.unarchived.remove(&k);
                self.agent_hub.archive.archived.insert(k);
            }
        }
        if archived_convs > 0 {
            save_archive_state(&self.agent_hub.archive);
            self.agent_hub.selected_keys.clear();
            self.agent_hub.last_selected_key = None;
            self.agent_hub.select_mode = false;
            self.agent_hub.invalidate_layout();
            self.toast_kind(
                ToastKind::Info,
                tf("ag.batch_archived_done", &[("n", &archived_convs)]),
                cx,
            );
            cx.notify();
        }
    }

    pub(crate) fn open_delete_sessions_dialog(
        &mut self,
        keys: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if keys.is_empty() {
            return;
        }
        let open_sids = self.collect_open_session_ids(cx);
        let single_request = keys.len() == 1;
        let collapsed =
            crate::agent_history_dock::collapse_continuation_chains(&self.agent_hub.sessions);
        let mut by_key: HashMap<String, crate::agent_history_dock::CollapsedSession> =
            HashMap::new();
        for cs in collapsed {
            by_key.insert(archive_key(&cs.meta.agent, &cs.meta.id), cs);
        }
        let direct: HashMap<String, SessionMeta> = self
            .agent_hub
            .sessions
            .iter()
            .map(|m| (archive_key(&m.agent, &m.id), m.clone()))
            .collect();

        let mut seen_input: HashSet<String> = HashSet::new();
        let mut seen_targets: HashSet<(String, String)> = HashSet::new();
        let mut conversation_count = 0usize;
        let mut display_titles: Vec<String> = Vec::new();
        let mut targets: Vec<SessionMeta> = Vec::new();
        let mut agent_map: HashMap<String, usize> = HashMap::new();
        let mut skipped_live = false;

        for key in keys {
            if !seen_input.insert(key.clone()) {
                continue;
            }
            if let Some(cs) = by_key.get(&key) {
                if open_sids.contains(&cs.meta.id)
                    || cs.chain_members.iter().any(|m| open_sids.contains(&m.id))
                {
                    skipped_live = true;
                    continue;
                }
                conversation_count += 1;
                display_titles.push(cs.meta.display_title().to_string());
                *agent_map.entry(cs.meta.agent.clone()).or_insert(0) += 1;
                if cs.chain_members.is_empty() {
                    if seen_targets.insert((cs.meta.agent.clone(), cs.meta.id.clone())) {
                        targets.push(cs.meta.clone());
                    }
                } else {
                    for m in &cs.chain_members {
                        if seen_targets.insert((m.agent.clone(), m.id.clone())) {
                            targets.push(m.clone());
                        }
                    }
                }
            } else if let Some(m) = direct.get(&key) {
                if open_sids.contains(&m.id) {
                    skipped_live = true;
                    continue;
                }
                conversation_count += 1;
                display_titles.push(m.display_title().to_string());
                *agent_map.entry(m.agent.clone()).or_insert(0) += 1;
                if seen_targets.insert((m.agent.clone(), m.id.clone())) {
                    targets.push(m.clone());
                }
            }
        }

        if targets.is_empty() {
            self.agent_hub.menu = None;
            self.agent_hub.agent_menu = false;
            if single_request && skipped_live {
                self.toast_kind(ToastKind::Info, t("ag.del_running_disabled"), cx);
            } else {
                cx.notify();
            }
            return;
        }

        let mut agent_counts: Vec<(String, usize)> = agent_map.into_iter().collect();
        agent_counts.sort_by(|(a_id, a_n), (b_id, b_n)| {
            b_n.cmp(a_n)
                .then_with(|| agent::display_name(a_id).cmp(agent::display_name(b_id)))
        });

        self.agent_hub.menu = None;
        self.agent_hub.agent_menu = false;
        self.agent_hub.delete_confirm = Some(DeleteSessionsDialog {
            conversation_count,
            display_titles,
            targets,
            agent_counts,
            running: false,
        });
        cx.notify();
    }

    fn execute_delete_sessions(&mut self, cx: &mut Context<Self>) {
        let Some(dlg) = self.agent_hub.delete_confirm.as_mut() else {
            return;
        };
        if dlg.running {
            return;
        }
        dlg.running = true;
        let targets = dlg.targets.clone();
        let conv_count = dlg.conversation_count;
        let cache_path = cache_file_path();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let report = cx
                .background_executor()
                .spawn(async move {
                    let providers = agent_history::default_providers();
                    agent_history::delete_sessions(&cache_path, &providers, &targets)
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                this.agent_hub.delete_confirm = None;
                let deleted_set: HashSet<(String, String)> =
                    report.deleted.iter().cloned().collect();
                if !deleted_set.is_empty() {
                    this.agent_hub
                        .sessions
                        .retain(|m| !deleted_set.contains(&(m.agent.clone(), m.id.clone())));
                    let mut archive_dirty = false;
                    for (ag, id) in &report.deleted {
                        let k = archive_key(ag, id);
                        this.agent_hub.selected_keys.remove(&k);
                        if this.agent_hub.archive.archived.remove(&k) {
                            archive_dirty = true;
                        }
                        if this.agent_hub.archive.unarchived.remove(&k) {
                            archive_dirty = true;
                        }
                        if this.agent_hub.hist_expanded_sid.as_deref() == Some(id.as_str()) {
                            this.agent_hub.hist_expanded_sid = None;
                        }
                    }
                    if archive_dirty {
                        save_archive_state(&this.agent_hub.archive);
                    }
                    this.agent_hub.invalidate_sessions();
                    this.agent_hub.invalidate_layout();
                }

                if this.agent_hub.selected_keys.is_empty() && report.failed.is_empty() {
                    this.agent_hub.select_mode = false;
                    this.agent_hub.last_selected_key = None;
                }

                let ok_n = if report.failed.is_empty() {
                    conv_count
                } else {
                    report.deleted.len()
                };
                if report.failed.is_empty() {
                    this.toast_kind(
                        ToastKind::Success,
                        tf("ag.deleted_done", &[("n", &ok_n)]),
                        cx,
                    );
                } else if report.deleted.is_empty() {
                    let err = report
                        .failed
                        .first()
                        .map(|(_, _, e)| e.as_str())
                        .unwrap_or("unknown");
                    this.toast_kind(
                        ToastKind::Error,
                        tf("ag.delete_failed", &[("e", &err)]),
                        cx,
                    );
                } else {
                    let fail_n = report.failed.len();
                    let err = report
                        .failed
                        .first()
                        .map(|(_, _, e)| e.as_str())
                        .unwrap_or("unknown");
                    this.toast_kind(
                        ToastKind::Warn,
                        tf(
                            "ag.deleted_partial",
                            &[("ok", &ok_n), ("fail", &fail_n), ("err", &err)],
                        ),
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn render_agent_batch_footer(
        &self,
        id_prefix: &'static str,
        visible_keys: Vec<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let sel_count = self.agent_hub.selected_keys.len();
        let all_sel_visible = !visible_keys.is_empty()
            && visible_keys
                .iter()
                .all(|k| self.agent_hub.selected_keys.contains(k));
        let keys_for_all = visible_keys;
        let selected_vec: Vec<String> = self.agent_hub.selected_keys.iter().cloned().collect();

        div()
            .flex_shrink_0()
            .px(px(ui::PANEL_PX))
            .py(px(ui::SP_2))
            .border_t_1()
            .border_color(crate::theme::divider())
            .bg(crate::theme::sub_bg())
            .flex()
            .flex_col()
            .gap(px(ui::SP_1 + 2.))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(ui::SP_2))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(px(ui::fs_small()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if sel_count > 0 {
                                c(th.text)
                            } else {
                                c(th.subtext)
                            })
                            .child(tf("ag.batch_selected_n", &[("n", &sel_count)])),
                    )
                    .when(!keys_for_all.is_empty() && !all_sel_visible, |d| {
                        d.child(
                            div()
                                .id((id_prefix, 1usize))
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.accent))
                                .cursor_pointer()
                                .hover(|s| s.underline())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    for k in &keys_for_all {
                                        this.agent_hub.selected_keys.insert(k.clone());
                                    }
                                    cx.notify();
                                }))
                                .child(t("ag.batch_select_all")),
                        )
                    })
                    .when(sel_count > 0, |d| {
                        d.child(
                            div()
                                .id((id_prefix, 2usize))
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.subtext))
                                .cursor_pointer()
                                .hover(|s| s.text_color(c(cur().text)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.agent_hub.selected_keys.clear();
                                    this.agent_hub.last_selected_key = None;
                                    cx.notify();
                                }))
                                .child(t("ag.batch_clear")),
                        )
                    })
                    .child(
                        ui::icon_button(
                            (id_prefix, 3usize),
                            IconName::X,
                            ui::IconBtn::Sm,
                            t("ag.batch_exit"),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.exit_agent_select_mode(cx))),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(ui::SP_2))
                    .child(if sel_count == 0 {
                        ui::button_sm_disabled((id_prefix, 4usize), t("ag.batch_archive"), 0)
                            .flex_1()
                    } else {
                        ui::button_sm((id_prefix, 4usize), t("ag.batch_archive"), 0)
                            .flex_1()
                            .on_click(
                                cx.listener(|this, _, _, cx| this.archive_selected_sessions(cx)),
                            )
                    })
                    .child(if sel_count == 0 {
                        ui::button_sm_disabled(
                            (id_prefix, 5usize),
                            tf("ag.batch_delete", &[("n", &sel_count)]),
                            2,
                        )
                        .flex_1()
                    } else {
                        ui::button_sm(
                            (id_prefix, 5usize),
                            tf("ag.batch_delete", &[("n", &sel_count)]),
                            2,
                        )
                        .flex_1()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_delete_sessions_dialog(selected_vec.clone(), cx);
                        }))
                    }),
            )
            .into_any_element()
    }

    fn pick_project_directory(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(picked) = paths.into_iter().next() else {
                return;
            };
            let dir = picked.display().to_string();
            let _ = this.update(cx, |this, cx| {
                remember_recent_project(&dir);
                let name = agent_history::resolve_project_name_for_dir(&dir);
                this.agent_hub.collapsed_projects.remove(&name);
                this.agent_hub.agent_menu = false;
                this.agent_hub.menu = None;
                this.agent_hub.selected_session_idx = 0;
                this.agent_hub.kbd_active = false;
                this.agent_hub.invalidate_layout();
                this.agent_hub.scroll_to_top_reset();
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_directory_for_new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(picked) = paths.into_iter().next() else {
                return;
            };
            let dir = picked.display().to_string();
            let _ = this.update_in(cx, |this, window, cx| {
                remember_recent_project(&dir);
                if let Some(d) = this.agent_hub.new_task.as_mut() {
                    let ri = d.repo_input.clone();
                    let (is_git, branch) = inspect_repo_git_state(&dir);
                    d.cached_repo_dir = dir.trim().to_string();
                    d.is_git_repo = is_git;
                    d.git_branch = branch;
                    if !is_git {
                        d.use_worktree = false;
                    }
                    ri.update(cx, |inp, cx| inp.set_value(dir, window, cx));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Collect `(total_count, [(agent_id, count)])` across disk history and unbound live panes.
    #[allow(dead_code)]
    fn agent_filter_summary(&self, cx: &App) -> (usize, Vec<(String, usize)>) {
        if let Some(ref snap) = self.agent_hub.cached_list {
            return (snap.filter_total, snap.filter_counts.clone());
        }
        let running = self.collect_running_agent_rows(cx);
        self.agent_filter_summary_from(&running)
    }

    #[allow(dead_code)]
    fn agent_filter_summary_from(&self, running: &[RunningRow]) -> (usize, Vec<(String, usize)>) {
        let sessions = self.effective_agent_sessions();
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut total = sessions.len();
        let known_sids: HashSet<&str> = sessions.iter().map(|m| m.id.as_str()).collect();
        for m in &sessions {
            *counts.entry(m.agent.clone()).or_insert(0) += 1;
        }
        for row in running {
            if row
                .session_id
                .as_deref()
                .is_some_and(|sid| known_sids.contains(sid))
            {
                continue;
            }
            if let Some(ref aid) = row.agent_id {
                *counts.entry(aid.clone()).or_insert(0) += 1;
                total += 1;
            }
        }
        if self.agent_hub.filter != "all" {
            counts.entry(self.agent_hub.filter.clone()).or_insert(0);
        }
        let mut out: Vec<(String, usize)> = counts.into_iter().collect();
        out.sort_by(|(a_id, a_n), (b_id, b_n)| {
            b_n.cmp(a_n)
                .then_with(|| agent::display_name(a_id).cmp(agent::display_name(b_id)))
        });
        (total, out)
    }

    #[allow(dead_code)]
    fn status_group_from_state(st: AgentState) -> SessionGroupStatus {
        match st {
            AgentState::Blocked => SessionGroupStatus::NeedsAttention,
            AgentState::Working => SessionGroupStatus::Running,
            AgentState::Done => SessionGroupStatus::Done,
            AgentState::Idle | AgentState::Unknown => SessionGroupStatus::Idle,
        }
    }

    fn state_urgency(st: AgentState) -> u8 {
        match st {
            AgentState::Blocked => 4,
            AgentState::Working => 3,
            AgentState::Done => 2,
            AgentState::Idle => 1,
            AgentState::Unknown => 0,
        }
    }

    fn is_worktree_path(dir: &str) -> bool {
        dir.contains("/.shellax/worktrees/") || dir.contains("\\.shellax\\worktrees\\")
    }

    fn prefer_primary_cwd(slot: &mut String, cand: Option<&str>) {
        let Some(c) = cand.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        if slot.is_empty() || (Self::is_worktree_path(slot) && !Self::is_worktree_path(c)) {
            *slot = c.to_string();
        }
    }

    #[allow(dead_code)]
    fn build_project_buckets_from(
        &self,
        running: &[RunningRow],
        query: &str,
        now_secs: i64,
        cx: &App,
    ) -> Vec<ProjectBucket> {
        struct Accum {
            name: String,
            cwd: String,
            total_count: usize,
            has_attention: bool,
            has_running: bool,
            most_recent: i64,
            buckets: HashMap<SessionGroupStatus, Vec<GroupedItem>>,
        }

        let mut pane_by_sid: HashMap<String, LivePaneInfo> = HashMap::new();
        for row in running {
            if let Some(ref sid) = row.session_id {
                let entry = pane_by_sid.entry(sid.clone()).or_insert_with(|| LivePaneInfo {
                    state: row.state,
                    selected: row.selected,
                    ctx_frac: row.ctx_frac,
                    ctx_label: row.ctx_label.clone(),
                    live_title: (!row.title.is_empty()).then(|| row.title.clone()),
                });
                if Self::state_urgency(row.state) > Self::state_urgency(entry.state) {
                    entry.state = row.state;
                }
                if row.selected {
                    entry.selected = true;
                }
                if entry.ctx_label.is_none() && row.ctx_label.is_some() {
                    entry.ctx_frac = row.ctx_frac;
                    entry.ctx_label = row.ctx_label.clone();
                }
                if entry.live_title.is_none() && !row.title.is_empty() {
                    entry.live_title = Some(row.title.clone());
                }
            }
        }

        let all_known_sids: HashSet<&str> = self
            .agent_hub
            .sessions
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        let filter = self.agent_hub.filter.as_str();

        let mut by_proj: HashMap<String, Accum> = HashMap::new();

        for row in running {
            let sid_known = row
                .session_id
                .as_deref()
                .is_some_and(|sid| all_known_sids.contains(sid));
            if sid_known {
                continue;
            }
            if filter != "all" && row.agent_id.as_deref() != Some(filter) {
                continue;
            }
            if !query.is_empty() {
                let hit = row.title.to_lowercase().contains(query)
                    || row.sub.to_lowercase().contains(query)
                    || row
                        .cwd
                        .as_deref()
                        .is_some_and(|c| c.to_lowercase().contains(query));
                if !hit {
                    continue;
                }
            }
            let proj_name = row
                .project_name
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Local".into());
            let entry = by_proj.entry(proj_name.clone()).or_insert_with(|| Accum {
                name: proj_name,
                cwd: String::new(),
                total_count: 0,
                has_attention: false,
                has_running: false,
                most_recent: now_secs,
                buckets: HashMap::new(),
            });
            Self::prefer_primary_cwd(&mut entry.cwd, row.cwd.as_deref());
            let status = Self::status_group_from_state(row.state);
            match status {
                SessionGroupStatus::NeedsAttention => entry.has_attention = true,
                SessionGroupStatus::Running => entry.has_running = true,
                _ => {}
            }
            entry.most_recent = entry.most_recent.max(now_secs);
            entry.total_count += 1;
            entry
                .buckets
                .entry(status)
                .or_default()
                .push(GroupedItem::LiveOnly(row.clone()));
        }

        let focused_sid: Option<String> = self
            .active_in_ws(cx)
            .then(|| {
                self.tabs
                    .get(self.active)
                    .filter(|t| Self::tab_module(t, cx) == Tool::Agents)
                    .and_then(|t| Self::primary_agent_pane(t, cx).read(cx).agent_session_id.clone())
            })
            .flatten();

        for meta in self
            .agent_hub
            .sessions
            .iter()
            .filter(|m| (filter == "all" || m.agent == filter) && m.matches_query(query))
        {
            let proj_name = if meta.project.trim().is_empty() {
                "Local".to_string()
            } else {
                meta.project.clone()
            };
            let entry = by_proj.entry(proj_name.clone()).or_insert_with(|| Accum {
                name: proj_name,
                cwd: String::new(),
                total_count: 0,
                has_attention: false,
                has_running: false,
                most_recent: 0,
                buckets: HashMap::new(),
            });
            Self::prefer_primary_cwd(&mut entry.cwd, meta.cwd.as_deref());

            let archived = self.is_meta_archived(meta);
            let live = pane_by_sid.get(&meta.id);
            let active_open = focused_sid.as_deref() == Some(meta.id.as_str())
                || live.is_some_and(|l| l.selected);
            let live_state = live.map(|l| l.state);
            let status = if archived {
                SessionGroupStatus::Archived
            } else if let Some(st) = live_state {
                Self::status_group_from_state(st)
            } else {
                SessionGroupStatus::Idle
            };
            match status {
                SessionGroupStatus::NeedsAttention => entry.has_attention = true,
                SessionGroupStatus::Running => entry.has_running = true,
                _ => {}
            }
            entry.most_recent = entry.most_recent.max(meta.updated);
            entry.total_count += 1;
            entry.buckets.entry(status).or_default().push(GroupedItem::Session {
                meta: meta.clone(),
                live_state,
                active_open,
                archived,
                ctx_frac: live.and_then(|l| l.ctx_frac),
                ctx_label: live.and_then(|l| l.ctx_label.clone()),
                live_title: live.and_then(|l| l.live_title.clone()),
            });
        }

        if filter == "all" && query.is_empty() {
            for dir in &config::get().agents.recent_projects {
                let trimmed = dir.trim();
                if trimmed.is_empty() || !dir_exists_cached(trimmed) {
                    continue;
                }
                let proj_name = agent_history::resolve_project_name_for_dir(trimmed);
                let entry = by_proj.entry(proj_name.clone()).or_insert_with(|| Accum {
                    name: proj_name,
                    cwd: trimmed.to_string(),
                    total_count: 0,
                    has_attention: false,
                    has_running: false,
                    most_recent: 0,
                    buckets: HashMap::new(),
                });
                Self::prefer_primary_cwd(&mut entry.cwd, Some(trimmed));
            }
        }

        let mut out: Vec<ProjectBucket> = by_proj
            .into_iter()
            .map(|(key, mut acc)| {
                let groups = SessionGroupStatus::ALL
                    .into_iter()
                    .filter_map(|st| {
                        let mut items = acc.buckets.remove(&st)?;
                        if items.is_empty() {
                            return None;
                        }
                        sort_grouped_items(&mut items);
                        Some((st, items))
                    })
                    .collect();
                ProjectBucket {
                    key,
                    name: acc.name,
                    cwd: acc.cwd,
                    total_count: acc.total_count,
                    has_attention: acc.has_attention,
                    has_running: acc.has_running,
                    most_recent: acc.most_recent,
                    groups,
                }
            })
            .collect();

        sort_project_buckets(&mut out);
        out
    }

    fn search_query_lower(&self, cx: &App) -> String {
        self.agent_hub
            .search
            .as_ref()
            .map(|s| s.read(cx).value().trim().to_lowercase())
            .unwrap_or_default()
    }

    #[allow(dead_code)]
    fn ensure_agent_list_snapshot(&mut self, cx: &App) -> Arc<AgentListSnapshot> {
        let running = self.collect_running_agent_rows(cx);
        let query = self.search_query_lower(cx);
        let focused_sid: Option<String> = self
            .active_in_ws(cx)
            .then(|| {
                self.tabs
                    .get(self.active)
                    .filter(|t| Self::tab_module(t, cx) == Tool::Agents)
                    .and_then(|t| Self::primary_agent_pane(t, cx).read(cx).agent_session_id.clone())
            })
            .flatten();
        let now_secs = agent_history::now_unix_secs();
        let live_sig: Vec<LiveRowSig> = running
            .iter()
            .map(|r| LiveRowSig {
                pane_id: r.pane.entity_id(),
                agent_id: r.agent_id.clone(),
                state: r.state,
                selected: r.selected,
                session_id: r.session_id.clone(),
                title: r.title.clone(),
                ctx_label: r.ctx_label.clone(),
                ctx_permille: r.ctx_frac.map(|f| (f * 1000.0) as i32),
                cwd: r.cwd.clone(),
            })
            .collect();
        let key = AgentListCacheKey {
            sessions_rev: self.agent_hub.sessions_rev,
            layout_rev: self.agent_hub.layout_rev,
            query: query.clone(),
            filter: self.agent_hub.filter.clone(),
            focused_sid,
            time_minute: now_secs / 60,
            recent_projects: config::get().agents.recent_projects.clone(),
            live: live_sig,
        };

        if let Some(ref existing) = self.agent_hub.cached_list {
            if existing.key == key {
                return existing.clone();
            }
        }

        let (filter_total, filter_counts) = self.agent_filter_summary_from(&running);
        let running_active_count = running
            .iter()
            .filter(|r| matches!(r.state, AgentState::Working | AgentState::Blocked))
            .count();
        let archived_total = self
            .agent_hub
            .sessions
            .iter()
            .filter(|m| self.is_meta_archived(m))
            .count();
        let active_total = self.agent_hub.sessions.len().saturating_sub(archived_total);

        let project_buckets = self.build_project_buckets_from(&running, &query, now_secs, cx);
        let mut projects: Vec<ProjectHeaderMeta> = Vec::with_capacity(project_buckets.len());
        let mut rows: Vec<AgentFlatRow> = Vec::new();
        let mut row_tops: Vec<f32> = Vec::new();
        let mut row_ends: Vec<f32> = Vec::new();
        let mut cur_y: f32 = 0.0;
        let mut nav_row_indices: Vec<usize> = Vec::new();
        let mut nav_sessions: Vec<SessionMeta> = Vec::new();
        let mut nav_cursor: usize = 0;
        let mut run_idx: usize = 0;

        fn push_row(
            rows: &mut Vec<AgentFlatRow>,
            row_tops: &mut Vec<f32>,
            row_ends: &mut Vec<f32>,
            cur_y: &mut f32,
            row: AgentFlatRow,
            h: f32,
        ) {
            row_tops.push(*cur_y);
            *cur_y += h;
            row_ends.push(*cur_y);
            rows.push(row);
        }

        for (p_idx, proj) in project_buckets.into_iter().enumerate() {
            let proj_collapsed = self.agent_hub.collapsed_projects.contains(&proj.key);
            let hdr_top_y = cur_y;
            let card_top_y = if p_idx == 0 {
                hdr_top_y
            } else {
                hdr_top_y + ui::SP_2
            };
            let short_cwd = if proj.cwd.is_empty() {
                SharedString::from("")
            } else {
                SharedString::from(abbreviate_home(&proj.cwd))
            };
            let toggle_tip = {
                let action = if proj_collapsed {
                    t("ag.expand_sessions")
                } else {
                    t("ag.collapse_sessions")
                };
                SharedString::from(if !short_cwd.is_empty() {
                    format!("{short_cwd}\n{action}")
                } else {
                    action.to_string()
                })
            };
            let hdr_meta = ProjectHeaderMeta {
                key: proj.key.clone(),
                name: SharedString::from(proj.name),
                cwd: proj.cwd.clone(),
                short_cwd,
                toggle_tip,
                total_count: proj.total_count,
                has_attention: proj.has_attention,
                has_running: proj.has_running,
                collapsed: proj_collapsed,
                hdr_top_y,
                card_top_y,
            };
            projects.push(hdr_meta);
            let hdr_h = if p_idx == 0 {
                ROW_H_PROJ_FIRST
            } else {
                ROW_H_PROJ_NEXT
            };
            push_row(
                &mut rows,
                &mut row_tops,
                &mut row_ends,
                &mut cur_y,
                AgentFlatRow::ProjectHeader { proj_idx: p_idx },
                hdr_h,
            );

            if proj_collapsed {
                continue;
            }

            if proj.groups.is_empty() {
                let launch_dir = (!proj.cwd.is_empty()).then_some(proj.cwd);
                push_row(
                    &mut rows,
                    &mut row_tops,
                    &mut row_ends,
                    &mut cur_y,
                    AgentFlatRow::EmptyProject {
                        proj_idx: p_idx,
                        cwd: launch_dir,
                    },
                    ROW_H_EMPTY_PROJ,
                );
                continue;
            }

            for (status, items) in proj.groups {
                let count = items.len();
                let grp_collapsed = self.agent_hub.is_group_collapsed(&proj.key, status);
                push_row(
                    &mut rows,
                    &mut row_tops,
                    &mut row_ends,
                    &mut cur_y,
                    AgentFlatRow::StatusHeader {
                        proj_idx: p_idx,
                        proj_key: proj.key.clone(),
                        status,
                        count: SharedString::from(count.to_string()),
                        collapsed: grp_collapsed,
                    },
                    ROW_H_STATUS_HDR,
                );

                if grp_collapsed {
                    continue;
                }

                let limit = self
                    .agent_hub
                    .group_limits
                    .get(&(proj.key.clone(), status))
                    .copied()
                    .unwrap_or(80);
                let visible_count = items.len().min(limit);
                let remaining = items.len().saturating_sub(visible_count);

                for item in items.into_iter().take(limit) {
                    match item {
                        GroupedItem::LiveOnly(row) => {
                            push_row(
                                &mut rows,
                                &mut row_tops,
                                &mut row_ends,
                                &mut cur_y,
                                AgentFlatRow::Running { run_idx, row },
                                ROW_H_SESSION,
                            );
                            run_idx += 1;
                        }
                        GroupedItem::Session {
                            meta,
                            live_state,
                            active_open,
                            archived,
                            ctx_frac,
                            ctx_label,
                            live_title,
                        } => {
                            let row_ix = rows.len();
                            nav_row_indices.push(row_ix);
                            nav_sessions.push(meta.clone());
                            let prepared = prepare_session_row(
                                nav_cursor,
                                meta,
                                live_state,
                                active_open,
                                archived,
                                ctx_frac,
                                ctx_label,
                                live_title,
                                now_secs,
                            );
                            push_row(
                                &mut rows,
                                &mut row_tops,
                                &mut row_ends,
                                &mut cur_y,
                                AgentFlatRow::Session(prepared),
                                ROW_H_SESSION,
                            );
                            nav_cursor += 1;
                        }
                    }
                }

                if remaining > 0 {
                    push_row(
                        &mut rows,
                        &mut row_tops,
                        &mut row_ends,
                        &mut cur_y,
                        AgentFlatRow::LoadMore {
                            proj_idx: p_idx,
                            proj_key: proj.key.clone(),
                            status,
                            remaining,
                        },
                        ROW_H_LOAD_MORE,
                    );
                }
            }
        }

        let content_height = cur_y;
        let total_height = content_height + ui::SP_2;

        let snap = Arc::new(AgentListSnapshot {
            key,
            filter_total,
            filter_counts,
            running_active_count,
            archived_total,
            active_total,
            projects,
            rows,
            row_tops,
            row_ends,
            content_height,
            total_height,
            nav_row_indices,
            nav_sessions,
        });

        let reset_scroll = std::mem::take(&mut self.agent_hub.reset_scroll_pending);
        self.agent_hub.cached_list = Some(snap.clone());
        if reset_scroll {
            self.agent_hub.scroll.set_offset(gpui::point(px(0.), px(0.)));
        }

        snap
    }

    #[allow(dead_code)]
    fn visible_nav_sessions(&mut self, cx: &App) -> Vec<SessionMeta> {
        self.ensure_agent_list_snapshot(cx).nav_sessions.clone()
    }

    /// Count live Agent panes by agent id for the left sidebar filter dropdown.
    #[allow(dead_code)]
    fn live_agent_filter_summary(&self, running: &[RunningRow]) -> (usize, Vec<(String, usize)>) {
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut total = 0usize;
        for row in running {
            total += 1;
            if let Some(ref aid) = row.agent_id {
                *counts.entry(aid.clone()).or_insert(0) += 1;
            }
        }
        if self.agent_hub.filter != "all" {
            counts.entry(self.agent_hub.filter.clone()).or_insert(0);
        }
        let mut out: Vec<(String, usize)> = counts.into_iter().collect();
        out.sort_by(|(a_id, a_n), (b_id, b_n)| {
            b_n.cmp(a_n)
                .then_with(|| agent::display_name(a_id).cmp(agent::display_name(b_id)))
        });
        (total, out)
    }

    /// Left tool window when `self.tool == Tool::Agents`: unified Projects → Conversations tree
    /// merging live panes and historical sessions with compact single-line rows, colorful brand
    /// icons, per-project `Show N More` pagination, and hover project actions.
    pub(crate) fn agents_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const DEFAULT_LIVE_PROJECT_VISIBLE: usize = 5;
        const DEFAULT_HISTORY_PROJECT_VISIBLE: usize = 2;
        self.ensure_agent_hub_started(cx);
        let th = cur();
        let remote_ctx = self.active_context.remote().cloned();
        let is_remote = remote_ctx.is_some();
        let effective_sessions = self.effective_agent_sessions();
        let has_sessions = !effective_sessions.is_empty();

        #[derive(Clone)]
        enum NavTarget {
            Live(Entity<TermView>),
            History(SessionMeta),
        }

        struct UnifiedConvItem {
            key: String,
            title: String,
            agent_id: Option<String>,
            live_pane: Option<Entity<TermView>>,
            live_tab: Option<usize>,
            live_state: Option<AgentState>,
            working_secs: Option<u64>,
            companion_terminals: usize,
            has_worktree: bool,
            selected: bool,
            meta: Option<SessionMeta>,
            updated: i64,
            age: String,
            tip_text: String,
            nav: NavTarget,
        }

        struct UnifiedProject {
            name: String,
            cwd: String,
            has_attention: bool,
            has_running: bool,
            has_live: bool,
            first_live_tab: usize,
            most_recent: i64,
            items: Vec<UnifiedConvItem>,
        }

        if self.agent_hub.search.is_none() {
            let inp = cx.new(|cx| InputState::new(window, cx).placeholder(t("ag.search")));
            self._subs.push(cx.subscribe_in(
                &inp,
                window,
                |this, _, ev: &InputEvent, w, cx| match ev {
                    InputEvent::Change => {
                        this.agent_hub.selected_session_idx = 0;
                        this.agent_hub.kbd_active = false;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        let query = this.search_query_lower(cx);
                        let filter = this.agent_hub.filter.clone();
                        let live = this.collect_running_agent_rows(cx);
                        if let Some(row) = live.iter().find(|r| live_row_matches(r, &filter, &query))
                        {
                            this.focus_pane_anywhere(&row.pane, w, cx);
                            return;
                        }
                        if let Some(meta) = this
                            .effective_agent_sessions()
                            .into_iter()
                            .find(|m| {
                                !this.is_meta_archived(m)
                                    && (filter == "all" || m.agent == filter)
                                    && m.matches_query(&query)
                            })
                        {
                            this.resume_history_session(&meta, false, w, cx);
                        }
                    }
                    _ => {}
                },
            ));
            self.agent_hub.search = Some(inp);
        }
        let search_inp = self.agent_hub.search.clone().unwrap();
        let query = self.search_query_lower(cx);
        let cur_filter = self.agent_hub.filter.clone();
        let filter_active = cur_filter != "all";
        let search_visible = self.agent_hub.search_open || !query.is_empty();

        // 1. Top "New Task" pill bar (sleek, low-noise entry at top of sidebar)
        let new_conv_bar = div()
            .flex_shrink_0()
            .px(px(ui::SP_2))
            .pt(px(ui::SP_2))
            .pb(px(ui::SP_1 + 2.))
            .child(
                div()
                    .id("ag-new-task")
                    .w_full()
                    .h(px(30.))
                    .px(px(ui::SP_2 + 2.))
                    .rounded(px(ui::R_MD))
                    .bg(crate::theme::sub_bg())
                    .border_1()
                    .border_color(crate::theme::divider())
                    .cursor_pointer()
                    .hover(|s| s.bg(crate::theme::hover_bg()))
                    .tooltip(ui::tip(crate::sidebar::action_tip(
                        t("ag.new_task"),
                        &crate::actions::Action::NewAgentTask.binding(),
                    )))
                    .flex()
                    .items_center()
                    .gap(px(ui::SP_2))
                    .on_click(cx.listener(|this, _, w, cx| this.open_new_task_dialog(w, cx)))
                    .child(icon(IconName::Plus, ui::IC_XS, c(th.overlay1)))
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
                            .child(t("ag.new_task")),
                    ),
            );

        // 2. Minimal "Projects" section header + lightweight right action icons
        let mut proj_hdr_left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(ui::SP_1 + 2.))
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c(th.overlay0))
                    .child(t("ag.projects")),
            );
        if filter_active {
            proj_hdr_left = proj_hdr_left.child(
                div()
                    .id("ag-filter-clear")
                    .h(px(18.))
                    .px(px(6.))
                    .rounded(px(ui::R_SM))
                    .bg(crate::theme::accent_bg())
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .tooltip(ui::tip(t("ag.filter_all")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.agent_hub.filter = "all".into();
                        this.agent_hub.selected_session_idx = 0;
                        cx.notify();
                    }))
                    .child(crate::file_icon::agent_color_icon(&cur_filter, 11.))
                    .child(
                        div()
                            .text_size(px(ui::fs_caption()))
                            .text_color(c(th.accent))
                            .child(agent::display_name(&cur_filter).to_string()),
                    )
                    .child(icon(IconName::X, 10., c(th.accent))),
            );
        }

        let select_mode = !is_remote && self.agent_hub.select_mode;
        let search_inp_focus = search_inp.clone();
        let proj_header = div()
            .flex_shrink_0()
            .h(px(28.))
            .px(px(ui::SP_2 + 2.))
            .flex()
            .items_center()
            .gap(px(2.))
            .child(proj_hdr_left)
            .child(
                ui::icon_button(
                    "ag-toggle-search",
                    IconName::Search,
                    ui::IconBtn::Sm,
                    t("ag.toggle_search"),
                )
                .when(search_visible, |d| {
                    d.bg(crate::theme::selected_bg()).text_color(c(th.accent))
                })
                .on_click(cx.listener(move |this, _, w, cx| {
                    if this.agent_hub.search_open {
                        this.agent_hub.search_open = false;
                        search_inp_focus.update(cx, |inp, cx| inp.set_value("", w, cx));
                    } else {
                        this.agent_hub.search_open = true;
                        search_inp_focus.update(cx, |inp, cx| inp.focus(w, cx));
                    }
                    cx.notify();
                })),
            )
            .when_some(remote_ctx.as_ref().map(|r| r.peer_id.clone()), |d, peer_id| {
                d.child(
                    ui::icon_button(
                        "ag-remote-refresh",
                        IconName::RefreshCw,
                        ui::IconBtn::Sm,
                        t("remote.refresh_data"),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(rt) = &this.remote_rt {
                            rt.refresh_remote_context(peer_id.clone());
                        }
                        cx.notify();
                    })),
                )
            })
            .when(!is_remote, |d| {
                d.child(
                    ui::icon_button(
                        "ag-pick-dir",
                        IconName::FolderPlus,
                        ui::IconBtn::Sm,
                        t("ag.add_project"),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.pick_project_directory(cx))),
                )
            })
            .child(
                ui::icon_button(
                    "ag-filter-btn",
                    IconName::SlidersHorizontal,
                    ui::IconBtn::Sm,
                    t("ag.filter_agent"),
                )
                .when(filter_active, |d| {
                    d.bg(crate::theme::accent_bg()).text_color(c(th.accent))
                })
                .on_click(cx.listener(|this, ev: &gpui::ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.agent_hub.menu = None;
                    this.agent_hub.agent_menu = !this.agent_hub.agent_menu;
                    this.agent_hub.agent_menu_pos = Some(ev.position());
                    cx.notify();
                })),
            )
            .when(!is_remote, |d| {
                d.child(
                    ui::icon_button(
                        "ag-batch-toggle",
                        IconName::ListChecks,
                        ui::IconBtn::Sm,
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
                    })),
                )
                .child(
                    ui::icon_button(
                        "ag-settings",
                        IconName::Settings,
                        ui::IconBtn::Sm,
                        t("ag.settings"),
                    )
                    .on_click(cx.listener(|this, _, w, cx| this.open_settings(Cat::Agents, w, cx))),
                )
            });

        // 3. Urgent policy approvals & background Blocked interaction banners (pinned above projects)
        let focused_pane_id = self
            .active_in_ws(cx)
            .then(|| {
                self.tabs
                    .get(self.active)
                    .filter(|t| Self::tab_module(t, cx) == Tool::Agents)
                    .map(|t| Self::primary_agent_pane(t, cx).entity_id())
            })
            .flatten();
        let att_items = attention::collect(self, cx);
        let att_count = att_items.len();
        let mut urgent_approvals = Vec::new();
        let mut bg_blocked = Vec::new();
        for item in att_items {
            match item.kind {
                AttentionKind::Approval(_) => urgent_approvals.push(item),
                AttentionKind::Blocked => {
                    let is_focused = item
                        .pane
                        .as_ref()
                        .is_some_and(|p| Some(p.entity_id()) == focused_pane_id);
                    if !is_focused {
                        bg_blocked.push(item);
                    }
                }
                AttentionKind::DoneUnread => {}
            }
        }
        let mut approval_banner = div().flex_shrink_0().flex().flex_col().gap(px(ui::SP_1));
        if !urgent_approvals.is_empty() || !bg_blocked.is_empty() {
            approval_banner = approval_banner.pb(px(ui::SP_1));
            for (idx, item) in urgent_approvals.into_iter().take(4).enumerate() {
                approval_banner = approval_banner.child(self.render_attention_row(idx, item, cx));
            }
            for (idx, item) in bg_blocked.into_iter().take(2).enumerate() {
                if let Some(pane) = item.pane.clone() {
                    let tip = format!("{} · {}", item.subtitle, item.title);
                    approval_banner = approval_banner.child(
                        div()
                            .id(("ag-bg-blk", idx))
                            .mx(px(ui::SP_2))
                            .h(px(28.))
                            .px(px(ui::SP_2))
                            .rounded(px(ui::R_MD))
                            .bg(c(th.warning).opacity(0.10))
                            .border_1()
                            .border_color(c(th.warning).opacity(0.28))
                            .cursor_pointer()
                            .hover(|s| s.bg(c(cur().warning).opacity(0.16)))
                            .tooltip(ui::tip(tip))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.focus_pane_anywhere(&pane, w, cx);
                            }))
                            .child(blocked_question_icon(("ag-blk-ban", idx), c(th.warning)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .text_size(px(ui::fs_small()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c(th.text))
                                    .child(item.title),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(ui::fs_caption()))
                                    .text_color(c(th.warning))
                                    .child(t("ag.view")),
                            ),
                    );
                }
            }
        }

        if let Some(ref rc) = remote_ctx {
            for (i, ap) in rc.pending_approvals.iter().enumerate() {
                let p_deny = rc.peer_id.clone();
                let p_once = rc.peer_id.clone();
                let aid = ap.approval_id;
                approval_banner = approval_banner.child(
                    div()
                        .id(("ag-remote-ap", i))
                        .mx(px(ui::SP_2))
                        .mb(px(ui::SP_1))
                        .p(px(ui::SP_2))
                        .rounded(px(ui::R_MD))
                        .bg(c(th.warning).opacity(0.10))
                        .border_1()
                        .border_color(c(th.warning).opacity(0.30))
                        .flex()
                        .flex_col()
                        .gap(px(ui::SP_1))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(ui::SP_1))
                                .child(icon(IconName::ShieldAlert, ui::IC_XS, c(th.warning)))
                                .child(ui::tag(ap.principal.clone(), c(th.accent)))
                                .child(ui::tag(ap.risk.clone(), c(th.warning))),
                        )
                        .child(
                            div()
                                .font_family(ui::mono_family())
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.text))
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(ap.command.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap(px(ui::SP_1))
                                .child(
                                    ui::button_sm(("ag-rap-deny", i), t("remote.ap_deny"), 2)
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
                                    ui::button_sm(("ag-rap-once", i), t("remote.ap_once"), 1)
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
                                ),
                        ),
                );
            }
        }

        // 4. Build unified Projects → Conversations tree (live panes + collapsed history)
        let all_running = self.collect_running_agent_rows(cx);
        let running_active_count = all_running
            .iter()
            .filter(|r| matches!(r.state, AgentState::Working | AgentState::Blocked))
            .count();

        let focused_sid: Option<String> = self
            .active_in_ws(cx)
            .then(|| {
                self.tabs
                    .get(self.active)
                    .filter(|t| Self::tab_module(t, cx) == Tool::Agents)
                    .and_then(|t| Self::primary_agent_pane(t, cx).read(cx).agent_session_id.clone())
            })
            .flatten();

        let now_secs = agent_history::now_unix_secs();

        // Map live rows by bound session_id so bound panes merge cleanly with their history row.
        let mut live_by_sid: HashMap<String, RunningRow> = HashMap::new();
        let mut unbound_live: Vec<RunningRow> = Vec::new();
        for r in &all_running {
            if let Some(ref sid) = r.session_id {
                live_by_sid
                    .entry(sid.clone())
                    .and_modify(|existing| {
                        if Self::state_urgency(r.state) > Self::state_urgency(existing.state)
                            || r.selected
                        {
                            *existing = r.clone();
                        }
                    })
                    .or_insert_with(|| r.clone());
            } else {
                unbound_live.push(r.clone());
            }
        }

        let collapsed_hist =
            crate::agent_history_dock::collapse_continuation_chains(&effective_sessions);
        let mut by_proj: HashMap<String, UnifiedProject> = HashMap::new();

        for cs in collapsed_hist {
            let meta = cs.meta;
            let live = live_by_sid.remove(&meta.id);
            if live.is_none() && self.is_meta_archived(&meta) {
                continue;
            }
            if filter_active && meta.agent != cur_filter {
                continue;
            }
            if !query.is_empty() {
                let hist_hit = meta.matches_query(&query);
                let live_hit = live
                    .as_ref()
                    .is_some_and(|r| live_row_matches(r, &cur_filter, &query));
                if !hist_hit && !live_hit {
                    continue;
                }
            }

            let proj_name = if !meta.project.trim().is_empty() {
                meta.project.clone()
            } else if let Some(pn) = live
                .as_ref()
                .and_then(|r| r.project_name.clone())
                .filter(|s| !s.is_empty())
            {
                pn
            } else {
                "Local".into()
            };

            let entry = by_proj
                .entry(proj_name.clone())
                .or_insert_with(|| UnifiedProject {
                    name: proj_name,
                    cwd: String::new(),
                    has_attention: false,
                    has_running: false,
                    has_live: false,
                    first_live_tab: usize::MAX,
                    most_recent: 0,
                    items: Vec::new(),
                });
            Self::prefer_primary_cwd(
                &mut entry.cwd,
                live.as_ref()
                    .and_then(|r| r.cwd.as_deref())
                    .or(meta.cwd.as_deref()),
            );

            let raw_title = if meta.title.is_some() || meta.first_prompt.is_some() {
                meta.display_title().to_string()
            } else if let Some(lt) = live.as_ref().map(|r| r.title.as_str()).filter(|s| !s.is_empty()) {
                lt.to_string()
            } else {
                meta.display_title().to_string()
            };
            let title = friendly_conv_title(&raw_title, Some(&meta.agent));

            let age = agent_history::relative_time_short(meta.updated, now_secs);
            let cwd_short = meta
                .cwd
                .as_deref()
                .map(abbreviate_home)
                .unwrap_or_else(|| "-".into());
            let mut tip_parts = vec![agent::display_name(&meta.agent).to_string()];
            if let Some(ref b) = meta.branch.as_deref().filter(|s| !s.is_empty()) {
                tip_parts.push((*b).to_string());
            }
            if let Some(ref r) = live {
                tip_parts.push(r.state.label().to_string());
            }
            if cs.chain_len > 1 {
                tip_parts.push(tf("ag.chain_n", &[("n", &cs.chain_len)]));
            }
            tip_parts.push(age.clone());
            let tip_text = format!("{title}\n{cwd_short}  ·  {}", tip_parts.join(" · "));

            let (
                live_pane,
                live_tab,
                live_state,
                working_secs,
                companion_terminals,
                has_worktree,
                selected,
                nav,
            ) = if let Some(r) = live {
                if matches!(r.state, AgentState::Blocked) {
                    entry.has_attention = true;
                }
                if matches!(r.state, AgentState::Working) {
                    entry.has_running = true;
                }
                entry.has_live = true;
                entry.first_live_tab = entry.first_live_tab.min(r.tab);
                let sel = r.selected || focused_sid.as_deref() == Some(meta.id.as_str());
                let p = r.pane.clone();
                (
                    Some(r.pane),
                    Some(r.tab),
                    Some(r.state),
                    r.working_secs,
                    r.companion_terminals,
                    r.has_worktree,
                    sel,
                    NavTarget::Live(p),
                )
            } else {
                let sel = focused_sid.as_deref() == Some(meta.id.as_str());
                (
                    None,
                    None,
                    None,
                    None,
                    0,
                    false,
                    sel,
                    NavTarget::History(meta.clone()),
                )
            };

            let updated = meta.updated;
            entry.most_recent = entry.most_recent.max(updated);
            entry.items.push(UnifiedConvItem {
                key: meta.id.clone(),
                title,
                agent_id: Some(meta.agent.clone()),
                live_pane,
                live_tab,
                live_state,
                working_secs,
                companion_terminals,
                has_worktree,
                selected,
                meta: Some(meta),
                updated,
                age,
                tip_text,
                nav,
            });
        }

        // Add any remaining live panes (unbound or not present in collapsed_hist)
        for r in unbound_live.into_iter().chain(live_by_sid.into_values()) {
            if !live_row_matches(&r, &cur_filter, &query) {
                continue;
            }
            let proj_name = r
                .project_name
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Local".into());
            let entry = by_proj
                .entry(proj_name.clone())
                .or_insert_with(|| UnifiedProject {
                    name: proj_name,
                    cwd: String::new(),
                    has_attention: false,
                    has_running: false,
                    has_live: false,
                    first_live_tab: usize::MAX,
                    most_recent: now_secs,
                    items: Vec::new(),
                });
            Self::prefer_primary_cwd(&mut entry.cwd, r.cwd.as_deref());
            if r.state == AgentState::Blocked {
                entry.has_attention = true;
            }
            if r.state == AgentState::Working {
                entry.has_running = true;
            }
            entry.has_live = true;
            entry.first_live_tab = entry.first_live_tab.min(r.tab);
            entry.most_recent = entry.most_recent.max(now_secs);
            let sub_text = format!("{} · {}", r.state.label(), r.sub);
            let tip_text = format!("{}\n{}", r.title, sub_text);
            let pane_nav = r.pane.clone();
            let key = r
                .session_id
                .clone()
                .unwrap_or_else(|| format!("pane-{:?}", r.pane.entity_id()));
            entry.items.push(UnifiedConvItem {
                key,
                title: r.title,
                agent_id: r.agent_id,
                live_pane: Some(r.pane),
                live_tab: Some(r.tab),
                live_state: Some(r.state),
                working_secs: r.working_secs,
                companion_terminals: r.companion_terminals,
                has_worktree: r.has_worktree,
                selected: r.selected,
                meta: None,
                updated: now_secs.saturating_sub(r.tab as i64),
                age: String::new(),
                tip_text,
                nav: NavTarget::Live(pane_nav),
            });
        }

        // Include configured recent projects (even if they currently have 0 conversations)
        if !filter_active {
            for dir in &config::get().agents.recent_projects {
                let trimmed = dir.trim();
                if trimmed.is_empty() || !dir_exists_cached(trimmed) {
                    continue;
                }
                let name = agent_history::resolve_project_name_for_dir(trimmed);
                if !query.is_empty()
                    && !name.to_lowercase().contains(&query)
                    && !trimmed.to_lowercase().contains(&query)
                {
                    continue;
                }
                let entry = by_proj.entry(name.clone()).or_insert_with(|| UnifiedProject {
                    name,
                    cwd: trimmed.to_string(),
                    has_attention: false,
                    has_running: false,
                    has_live: false,
                    first_live_tab: usize::MAX,
                    most_recent: 0,
                    items: Vec::new(),
                });
                Self::prefer_primary_cwd(&mut entry.cwd, Some(trimmed));
            }
        }

        let mut projects: Vec<UnifiedProject> = by_proj.into_values().collect();
        for p in &mut projects {
            // Keep open live panes strictly in stable tab/pane creation order so running a
            // command (`Idle <-> Working <-> Done`) or binding a fresh pane to a transcript UUID
            // never bounces rows around. Historical sessions follow in reverse chronological order.
            p.items.sort_by(|a, b| match (&a.live_pane, &b.live_pane) {
                (Some(pa), Some(pb)) => a
                    .live_tab
                    .unwrap_or(usize::MAX)
                    .cmp(&b.live_tab.unwrap_or(usize::MAX))
                    .then_with(|| pa.entity_id().cmp(&pb.entity_id())),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => b.updated.cmp(&a.updated).then_with(|| a.key.cmp(&b.key)),
            });
        }
        // Stable ordering: live projects stay in tab creation order (never jumping on Working/Idle
        // state transitions or selection); history-only projects follow by most recent activity.
        projects.sort_by(|a, b| {
            b.has_live
                .cmp(&a.has_live)
                .then_with(|| a.first_live_tab.cmp(&b.first_live_tab))
                .then_with(|| b.most_recent.cmp(&a.most_recent))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        // Build navigable conversation list matching visible rows (+ ordered selectable keys)
        let mut nav_targets: Vec<NavTarget> = Vec::new();
        let mut ordered_visible_keys: Vec<String> = Vec::new();
        for p in &projects {
            if self.agent_hub.collapsed_projects.contains(&p.name) {
                continue;
            }
            let default_limit = if p.has_live {
                DEFAULT_LIVE_PROJECT_VISIBLE
            } else {
                DEFAULT_HISTORY_PROJECT_VISIBLE
            };
            let limit = if query.is_empty() {
                self.agent_hub
                    .project_limits
                    .get(&p.name)
                    .copied()
                    .unwrap_or(default_limit)
            } else {
                p.items.len()
            };
            for item in p.items.iter().take(limit) {
                nav_targets.push(item.nav.clone());
                if item.live_pane.is_none() {
                    if let Some(ref m) = item.meta {
                        ordered_visible_keys.push(archive_key(&m.agent, &m.id));
                    }
                }
            }
        }
        let ordered_visible_keys = Arc::new(ordered_visible_keys);
        let nav_total = nav_targets.len();
        if self.agent_hub.selected_session_idx >= nav_total.max(1) {
            self.agent_hub.selected_session_idx = nav_total.saturating_sub(1);
        }

        let kbd_active = self.agent_hub.kbd_active;
        let sel_idx = self.agent_hub.selected_session_idx;
        let mut scroll_col = div()
            .id("ag-live-scroll")
            .track_scroll(&self.agent_hub.scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .pb(px(ui::SP_2));

        let project_mark_mode = config::get().agents.project_mark.clone();
        if self.agent_hub.scanning && !is_remote && projects.is_empty() {
            scroll_col = scroll_col.child(ui::skeleton_rows(6));
        } else if projects.is_empty() {
            let empty_msg = if all_running.is_empty() && !has_sessions {
                t("ag.no_live_sessions")
            } else {
                t("ag.empty_match")
            };
            let mut empty_acts = vec![
                ui::button_sm("ag-empty-new", t("ag.new_task"), 4)
                    .on_click(cx.listener(|this, _, w, cx| this.open_new_task_dialog(w, cx)))
                    .into_any_element(),
            ];
            if !is_remote {
                empty_acts.push(
                    ui::button_sm("ag-empty-dir", t("ag.add_project"), 0)
                        .on_click(cx.listener(|this, _, _, cx| this.pick_project_directory(cx)))
                        .into_any_element(),
                );
            }
            scroll_col = scroll_col.child(
                div().py(px(ui::SP_4)).child(ui::empty_state(
                    IconName::Folder,
                    empty_msg,
                    None,
                    empty_acts,
                    true,
                )),
            );
        } else {
            let mut nav_cursor = 0usize;
            for (p_idx, proj) in projects.into_iter().enumerate() {
                let collapsed = self.agent_hub.collapsed_projects.contains(&proj.name);
                let proj_gid = SharedString::from(format!("ag-proj-g-{p_idx}"));
                let short_cwd = if proj.cwd.is_empty() {
                    String::new()
                } else {
                    abbreviate_home(&proj.cwd)
                };
                let proj_tip = if short_cwd.is_empty() {
                    proj.name.clone()
                } else {
                    format!("{}\n{}", proj.name, short_cwd)
                };
                let total_items = proj.items.len();
                let default_limit = if proj.has_live {
                    DEFAULT_LIVE_PROJECT_VISIBLE
                } else {
                    DEFAULT_HISTORY_PROJECT_VISIBLE
                };
                let limit = if query.is_empty() {
                    self.agent_hub
                        .project_limits
                        .get(&proj.name)
                        .copied()
                        .unwrap_or(default_limit)
                } else {
                    total_items
                };
                let hidden_attention = (collapsed && proj.has_attention)
                    || (!collapsed
                        && proj
                            .items
                            .iter()
                            .skip(limit)
                            .any(|it| it.live_state == Some(AgentState::Blocked)));
                let hidden_running = project_has_hidden_running(
                    collapsed,
                    proj.has_running,
                    proj.items.iter().skip(limit).map(|it| it.live_state),
                );
                let name_toggle = proj.name.clone();
                let name_menu = proj.name.clone();
                let cwd_menu = proj.cwd.clone();
                let name_rc = proj.name.clone();
                let cwd_rc = proj.cwd.clone();
                let launch_dir = (!proj.cwd.is_empty()).then(|| proj.cwd.clone());
                let proj_selectable_keys: Vec<String> = proj
                    .items
                    .iter()
                    .take(limit)
                    .filter(|it| it.live_pane.is_none())
                    .filter_map(|it| it.meta.as_ref().map(|m| archive_key(&m.agent, &m.id)))
                    .collect();
                let proj_sel_count = proj_selectable_keys
                    .iter()
                    .filter(|k| self.agent_hub.selected_keys.contains(*k))
                    .count();
                let proj_chk_state = if proj_sel_count == 0 {
                    SelectCheckState::Unchecked
                } else if proj_sel_count == proj_selectable_keys.len() {
                    SelectCheckState::Checked
                } else {
                    SelectCheckState::Partial
                };
                let proj_keys_click = proj_selectable_keys.clone();

                let proj_row = div()
                    .id(("ag-proj-row", p_idx))
                    .group(proj_gid.clone())
                    .flex_shrink_0()
                    .h(px(32.))
                    .mx(px(ui::SP_1 + 2.))
                    .when(p_idx > 0, |d| d.mt(px(10.)))
                    .px(px(ui::SP_2))
                    .rounded(px(ui::R_MD))
                    .cursor_pointer()
                    .hover(|s| s.bg(crate::theme::hover_bg()))
                    .tooltip(ui::tip(proj_tip))
                    .flex()
                    .items_center()
                    .gap(px(ui::SP_2))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.agent_hub.agent_menu = false;
                        this.agent_hub.menu = None;
                        if !this.agent_hub.collapsed_projects.remove(&name_toggle) {
                            this.agent_hub
                                .collapsed_projects
                                .insert(name_toggle.clone());
                        }
                        this.agent_hub.invalidate_layout();
                        cx.notify();
                    }))
                    .on_mouse_down(
                        gpui::MouseButton::Right,
                        cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.agent_hub.agent_menu = false;
                            this.agent_hub.menu = Some((
                                AgentMenuTarget::Project {
                                    name: name_rc.clone(),
                                    cwd: cwd_rc.clone(),
                                    collapsed,
                                },
                                ev.position,
                            ));
                            cx.notify();
                        }),
                    )
                    .when(select_mode && !proj_selectable_keys.is_empty(), |d| {
                        d.child(
                            render_select_checkbox(
                                ("ag-proj-chk", p_idx),
                                proj_chk_state,
                                false,
                                Some(t("ag.batch_select_group")),
                            )
                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_select_agent_group(&proj_keys_click, cx);
                            })),
                        )
                    })
                    .child(render_project_mark(
                        &proj.name,
                        &project_mark_mode,
                        proj.has_live,
                        &th,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if proj.has_live {
                                c(th.text)
                            } else {
                                c(th.subtext)
                            })
                            .child(proj.name.clone()),
                    )
                    .when(hidden_attention, |d| {
                        d.child(blocked_question_icon(("ag-pq", p_idx), c(th.warning)))
                    })
                    .when(!hidden_attention && hidden_running, |d| {
                        d.child(ui::spinning_icon(
                            ("ag-pdot", p_idx),
                            IconName::LoaderCircle,
                            ui::IC_XS,
                            c(th.accent),
                        ))
                    })
                    .child(
                        ui::row_actions(proj_gid)
                            .child(
                                ui::icon_button(
                                    ("ag-proj-more-btn", p_idx),
                                    IconName::Ellipsis,
                                    ui::IconBtn::Sm,
                                    t("ag.project_more"),
                                )
                                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(
                                    move |this, ev: &gpui::ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.agent_hub.agent_menu = false;
                                        this.agent_hub.menu = Some((
                                            AgentMenuTarget::Project {
                                                name: name_menu.clone(),
                                                cwd: cwd_menu.clone(),
                                                collapsed,
                                            },
                                            ev.position(),
                                        ));
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                ui::icon_button(
                                    ("ag-proj-add-btn", p_idx),
                                    IconName::Plus,
                                    ui::IconBtn::Sm,
                                    t("ag.start_in_project"),
                                )
                                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    cx.stop_propagation();
                                    this.open_new_task_dialog_in(launch_dir.clone(), w, cx);
                                })),
                            ),
                    );
                scroll_col = scroll_col.child(proj_row);

                if collapsed {
                    continue;
                }

                for item in proj.items.into_iter().take(limit) {
                    let row_idx = nav_cursor;
                    nav_cursor += 1;
                    let is_kbd = kbd_active && row_idx == sel_idx;

                    let lead_icon: AnyElement = match item.agent_id.as_deref() {
                        Some(aid) => crate::file_icon::agent_color_icon(aid, 14.),
                        None => icon(IconName::Terminal, 13., c(th.overlay1)).into_any_element(),
                    };

                    let right_slot: AnyElement = match item.live_state {
                        Some(AgentState::Working) => working_status_pill(
                            ("ag-wd", row_idx),
                            item.working_secs,
                            c(th.accent),
                        ),
                        Some(AgentState::Blocked) => {
                            blocked_question_icon(("ag-bq", row_idx), c(th.warning))
                        }
                        Some(AgentState::Done) => done_unread_dot(c(th.success)),
                        Some(_) if item.companion_terminals > 0 => div()
                            .h(px(18.))
                            .px(px(5.))
                            .rounded_full()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(3.))
                            .bg(c(th.text).opacity(0.07))
                            .border_1()
                            .border_color(crate::theme::divider())
                            .child(icon(IconName::Terminal, ui::IC_XS, c(th.overlay1)))
                            .child(
                                div()
                                    .text_size(px(ui::fs_caption()))
                                    .line_height(px(ui::lh(ui::fs_caption())))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c(th.subtext))
                                    .whitespace_nowrap()
                                    .child(format!("+{}", item.companion_terminals)),
                            )
                            .into_any_element(),
                        Some(_) => {
                            icon(IconName::Terminal, 13., c(th.overlay1)).into_any_element()
                        }
                        None => div()
                            .flex_shrink_0()
                            .text_size(px(ui::fs_caption()))
                            .text_color(c(th.overlay0).opacity(0.75))
                            .child(item.age)
                            .into_any_element(),
                    };

                    let nav_click = item.nav.clone();
                    let rc_live = item.live_pane.clone().map(|p| {
                        (
                            p,
                            item.live_tab.unwrap_or(0),
                            item.has_worktree,
                            item.meta.as_ref().map(|m| m.id.clone()),
                        )
                    });
                    let rc_meta = item.meta.clone();
                    let is_live = item.live_pane.is_some();
                    let is_working = item.live_state == Some(AgentState::Working);
                    let is_blocked = item.live_state == Some(AgentState::Blocked);
                    let is_active_emphasis = item.selected
                        || is_working
                        || is_blocked
                        || item.live_state == Some(AgentState::Done);
                    let row_sel_key = (!is_live)
                        .then(|| item.meta.as_ref().map(|m| archive_key(&m.agent, &m.id)))
                        .flatten();
                    let is_checked = select_mode
                        && row_sel_key
                            .as_ref()
                            .is_some_and(|k| self.agent_hub.selected_keys.contains(k));
                    let row_highlight = if select_mode { is_checked } else { item.selected };
                    let row_sel_key_click = row_sel_key.clone();
                    let ordered_keys_click = ordered_visible_keys.clone();
                    let row_disabled_in_select = is_live || row_sel_key.is_none();

                    let row_gid = SharedString::from(format!("ag-conv-g-{row_idx}"));
                    let peek_pane_opt = (!select_mode && !item.selected)
                        .then(|| item.live_pane.clone())
                        .flatten();

                    let conv_row = div()
                        .id(("ag-conv-row", row_idx))
                        .group(row_gid.clone())
                        .relative()
                        .flex_shrink_0()
                        .h(px(30.))
                        .mx(px(ui::SP_1 + 2.))
                        .pl(px(if select_mode { 16. } else { 22. }))
                        .pr(px(ui::SP_2))
                        .rounded(px(ui::R_MD))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .when(select_mode && row_disabled_in_select, |d| d.opacity(0.55))
                        .when(row_highlight, |d| d.bg(crate::theme::selected_bg()))
                        .when(!select_mode && !row_highlight && is_blocked, |d| {
                            d.bg(c(th.warning).opacity(0.09))
                                .hover(|s| s.bg(c(cur().warning).opacity(0.14)))
                        })
                        .when(!select_mode && !row_highlight && is_working, |d| {
                            d.bg(c(th.accent).opacity(0.07))
                                .hover(|s| s.bg(c(cur().accent).opacity(0.12)))
                        })
                        .when(
                            !row_highlight
                                && (select_mode || (!is_blocked && !is_working))
                                && is_kbd,
                            |d| d.bg(crate::theme::hover_bg()),
                        )
                        .when(
                            !row_highlight
                                && (select_mode || (!is_blocked && !is_working))
                                && !is_kbd,
                            |d| d.hover(|s| s.bg(crate::theme::hover_bg())),
                        )
                        .tooltip(ui::tip(if select_mode && row_disabled_in_select {
                            t("ag.del_running_disabled").to_string()
                        } else {
                            item.tip_text
                        }))
                        .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, w, cx| {
                            this.agent_hub.selected_session_idx = row_idx;
                            this.agent_hub.kbd_active = false;
                            if select_mode {
                                if let Some(ref k) = row_sel_key_click {
                                    this.toggle_select_agent_key(
                                        k.clone(),
                                        ev.modifiers().shift,
                                        &ordered_keys_click,
                                        cx,
                                    );
                                } else {
                                    this.toast_kind(
                                        ToastKind::Info,
                                        t("ag.del_running_disabled"),
                                        cx,
                                    );
                                }
                                return;
                            }
                            match &nav_click {
                                NavTarget::Live(p) if ev.modifiers().alt => {
                                    this.open_agent_peek(p.clone(), w, cx);
                                }
                                NavTarget::Live(p) => this.focus_pane_anywhere(p, w, cx),
                                NavTarget::History(m) => {
                                    this.resume_history_session(m, false, w, cx)
                                }
                            }
                        }))
                        .on_mouse_down(
                            gpui::MouseButton::Right,
                            cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.agent_hub.agent_menu = false;
                                if let Some((pane, tab, has_worktree, session_id)) =
                                    rc_live.clone()
                                {
                                    this.agent_hub.menu = Some((
                                        AgentMenuTarget::Running {
                                            pane,
                                            tab,
                                            has_worktree,
                                            session_id,
                                        },
                                        ev.position,
                                    ));
                                    cx.notify();
                                } else if let Some(m) = rc_meta.clone() {
                                    this.agent_hub.menu =
                                        Some((AgentMenuTarget::History(m), ev.position));
                                    cx.notify();
                                }
                            }),
                        )
                        .when(select_mode, |d| {
                            let st = if is_checked {
                                SelectCheckState::Checked
                            } else {
                                SelectCheckState::Unchecked
                            };
                            d.child(render_select_checkbox(
                                ("ag-conv-chk", row_idx),
                                st,
                                row_disabled_in_select,
                                None,
                            ))
                        })
                        .child(lead_icon)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_size(px(ui::fs_body()))
                                .font_weight(if is_active_emphasis {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_active_emphasis {
                                    c(th.text)
                                } else {
                                    c(th.subtext)
                                })
                                .child(item.title),
                        )
                        .when_some(peek_pane_opt, |d, pp| {
                            d.child(
                                ui::row_actions(row_gid).child(
                                    ui::icon_button(
                                        ("ag-conv-peek", row_idx),
                                        IconName::Eye,
                                        ui::IconBtn::Sm,
                                        t("ag.peek_tip"),
                                    )
                                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        cx.stop_propagation();
                                        this.open_agent_peek(pp.clone(), w, cx);
                                    })),
                                ),
                            )
                        })
                        .child(right_slot);
                    scroll_col = scroll_col.child(conv_row);
                }

                if total_items > limit {
                    let rem = total_items - limit;
                    let proj_more_key = proj.name.clone();
                    let next_limit = if rem <= 20 { total_items } else { limit + 16 };
                    scroll_col = scroll_col.child(
                        div()
                            .id(("ag-proj-show-more", p_idx))
                            .flex_shrink_0()
                            .h(px(26.))
                            .mx(px(ui::SP_1 + 2.))
                            .pl(px(22.))
                            .pr(px(ui::SP_2))
                            .rounded(px(ui::R_MD))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.overlay0))
                            .hover(|s| s.text_color(c(cur().text)).bg(crate::theme::hover_bg()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.agent_hub
                                    .project_limits
                                    .insert(proj_more_key.clone(), next_limit);
                                cx.notify();
                            }))
                            .child(tf("ag.show_n_more", &[("n", &rem)])),
                    );
                }
            }
        }

        // 5. Footer summary bar + clickable right-dock History Archive trigger
        let live_total = all_running.len();
        let hist_total = effective_sessions.len();
        let footer_text = if att_count > 0 || running_active_count > 0 {
            tf(
                "ag.summary",
                &[
                    ("w", &att_count),
                    ("r", &running_active_count),
                    ("h", &live_total),
                ],
            )
        } else {
            tf("ag.active_summary", &[("n", &live_total)])
        };
        let hist_open = self.dock_agent_hist;
        let hist_btn = div()
            .id("ag-footer-hist")
            .h(px(20.))
            .px(px(6.))
            .rounded(px(ui::R_SM))
            .flex_shrink_0()
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(4.))
            .when(hist_open, |d| {
                d.bg(crate::theme::accent_bg())
                    .text_color(c(th.accent))
                    .font_weight(FontWeight::MEDIUM)
            })
            .when(!hist_open, |d| {
                d.text_color(c(th.subtext))
                    .hover(|s| s.bg(crate::theme::hover_bg()).text_color(c(cur().text)))
            })
            .tooltip(ui::tip(t("ag.history_dock_tip")))
            .on_click(cx.listener(|this, _, w, cx| this.toggle_agent_history_dock(w, cx)))
            .child(icon(
                IconName::Clock,
                ui::IC_XS,
                if hist_open {
                    c(th.accent)
                } else {
                    c(th.overlay1)
                },
            ))
            .child(
                div()
                    .text_size(px(ui::fs_caption()))
                    .child(tf("ag.history_footer", &[("n", &hist_total)])),
            );

        let footer = if select_mode {
            self.render_agent_batch_footer(
                "ag-sb-batch",
                ordered_visible_keys.as_ref().clone(),
                cx,
            )
        } else {
            div()
                .h(px(ui::H_COMPACT + 6.))
                .flex_shrink_0()
                .px(px(ui::PANEL_PX))
                .border_t_1()
                .border_color(crate::theme::divider())
                .flex()
                .items_center()
                .gap(px(ui::SP_2))
                .child(if att_count > 0 {
                    div()
                        .size(px(6.))
                        .rounded_full()
                        .bg(c(th.warning))
                        .into_any_element()
                } else if running_active_count > 0 {
                    working_pulse_dot("ag-footer-run", c(th.accent))
                } else {
                    div()
                        .size(px(6.))
                        .rounded_full()
                        .bg(c(th.overlay0))
                        .into_any_element()
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_size(px(ui::fs_caption()))
                        .text_color(c(th.subtext))
                        .child(footer_text),
                )
                .child(hist_btn)
                .into_any_element()
        };

        let search_inp_esc = search_inp.clone();
        div()
            .id("agents-left-panel")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .capture_key_down(cx.listener(move |this, ev: &KeyDownEvent, w, cx| {
                if ev.keystroke.key == "escape" && this.agent_hub.search_open {
                    this.agent_hub.search_open = false;
                    search_inp_esc.update(cx, |inp, cx| inp.set_value("", w, cx));
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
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
                        this.agent_hub.kbd_active = true;
                        this.agent_hub.selected_session_idx =
                            (this.agent_hub.selected_session_idx + 1) % nav_total;
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "up" => {
                        this.agent_hub.kbd_active = true;
                        this.agent_hub.selected_session_idx =
                            (this.agent_hub.selected_session_idx + nav_total - 1) % nav_total;
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "enter" if this.agent_hub.kbd_active => {
                        if let Some(target) = nav_targets.get(this.agent_hub.selected_session_idx) {
                            this.agent_hub.kbd_active = false;
                            match target {
                                NavTarget::Live(p) => this.focus_pane_anywhere(p, w, cx),
                                NavTarget::History(m) => {
                                    this.resume_history_session(m, false, w, cx)
                                }
                            }
                            cx.stop_propagation();
                        }
                    }
                    _ => {}
                }
            }))
            .child(new_conv_bar)
            .child(proj_header)
            .when(search_visible, |d| {
                d.child(
                    ui::field_row()
                        .pb(px(ui::SP_1 + 2.))
                        .child(ui::search_field(&search_inp, false)),
                )
            })
            .child(approval_banner)
            .child(scroll_col)
            .child(footer)
            .into_any_element()
    }

fn render_project_header_card_el(
    root: &Entity<Root>,
    id_prefix: &'static str,
    p_idx: usize,
    meta: &ProjectHeaderMeta,
    is_sticky: bool,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let _ = cx;
    let th = cur();
    let has_short = !meta.short_cwd.is_empty();
    let launch_dir = (!meta.cwd.is_empty()).then(|| meta.cwd.clone());
    let toggle_key = meta.key.clone();
    let hdr_top_y = meta.hdr_top_y;

    let card = div()
        .id((id_prefix, p_idx))
        .w_full()
        .flex_shrink_0()
        .pl(px(ui::SP_2))
        .pr(px(ui::SP_1))
        .h(px(30.))
        .rounded(px(ui::R_MD))
        .bg(crate::theme::sub_bg())
        .flex()
        .items_center()
        .gap(px(ui::SP_1))
        .cursor_pointer()
        .hover(|s| s.bg(crate::theme::hover_bg()))
        .tooltip(ui::tip(meta.toggle_tip.clone()))
        .on_click(window.listener_for(root, move |this, _, _, cx| {
            cx.stop_propagation();
            this.agent_hub.agent_menu = false;
            this.agent_hub.menu = None;
            if !this.agent_hub.collapsed_projects.remove(&toggle_key) {
                this.agent_hub
                    .collapsed_projects
                    .insert(toggle_key.clone());
                if is_sticky {
                    this.agent_hub
                        .scroll
                        .set_offset(gpui::point(px(0.), px(-hdr_top_y)));
                }
            }
            this.agent_hub.invalidate_layout();
            cx.notify();
        }))
        .child(icon(
            if meta.collapsed {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            },
            ui::IC_XS,
            c(th.overlay1),
        ))
        .child(icon(IconName::FolderGit, ui::IC_SM, c(th.accent)))
        .child(
            div()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .text_size(px(ui::fs_small()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c(th.text))
                .child(meta.name.clone()),
        )
        .when(has_short, |d| {
            d.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_size(px(ui::fs_caption()))
                    .text_color(c(th.overlay0))
                    .child(meta.short_cwd.clone()),
            )
        })
        .when(!has_short, |d| d.child(div().flex_1()))
        .when(meta.collapsed && (meta.has_running || meta.has_attention), |d| {
            let dot_col = if meta.has_attention {
                c(th.error)
            } else {
                c(th.accent)
            };
            d.child(working_pulse_dot(("ag-proj-dot", p_idx), dot_col))
        })
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(ui::fs_caption()))
                .text_color(c(th.overlay0))
                .child(meta.total_count.to_string()),
        )
        .child(
            ui::icon_button(
                (
                    if is_sticky {
                        "ag-proj-new-sticky"
                    } else {
                        "ag-proj-new"
                    },
                    p_idx,
                ),
                IconName::Plus,
                ui::IconBtn::Sm,
                t("ag.start_in_project"),
            )
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(window.listener_for(root, move |this, _, w, cx| {
                cx.stop_propagation();
                this.open_new_task_dialog_in(launch_dir.clone(), w, cx);
            })),
        );

    div()
        .w_full()
        .flex_shrink_0()
        .px(px(ui::LIST_INSET))
        .when(!is_sticky && p_idx == 0, |d| {
            d.h(px(ROW_H_PROJ_FIRST)).pb(px(2.))
        })
        .when(!is_sticky && p_idx > 0, |d| {
            d.h(px(ROW_H_PROJ_NEXT)).pt(px(ui::SP_2)).pb(px(2.))
        })
        .child(card)
        .into_any_element()
}

fn render_status_group_header_el(
    root: &Entity<Root>,
    proj_idx: usize,
    proj_key: String,
    status: SessionGroupStatus,
    count: SharedString,
    collapsed: bool,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let _ = cx;
    let th = cur();
    let badge: AnyElement = match status {
        SessionGroupStatus::NeedsAttention => {
            icon(IconName::CircleAlert, ui::IC_XS, c(th.error)).into_any_element()
        }
        SessionGroupStatus::Running => {
            working_pulse_dot(("ag-grp-run-dot", proj_idx), c(th.accent))
        }
        SessionGroupStatus::Done => {
            icon(IconName::CircleCheck, ui::IC_XS, c(th.success)).into_any_element()
        }
        SessionGroupStatus::Idle => div()
            .size(px(6.))
            .flex_shrink_0()
            .rounded_full()
            .bg(c(th.overlay0))
            .into_any_element(),
        SessionGroupStatus::Archived => {
            icon(IconName::Archive, ui::IC_XS, c(th.overlay0)).into_any_element()
        }
    };

    div()
        .w_full()
        .h(px(ROW_H_STATUS_HDR))
        .flex_shrink_0()
        .px(px(ui::LIST_INSET))
        .pb(px(2.))
        .child(
            div()
                .id(("ag-grp-hdr", proj_idx * 16 + status as usize))
                .w_full()
                .h(px(ui::SECTION_H))
                .flex_shrink_0()
                .px(px(ui::ROW_PX))
                .rounded(px(ui::R_MD))
                .cursor_pointer()
                .hover(|s| s.bg(crate::theme::hover_bg()))
                .flex()
                .items_center()
                .gap(px(ui::SP_1))
                .on_click(window.listener_for(root, move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.agent_hub.toggle_group_collapsed(&proj_key, status);
                    cx.notify();
                }))
                .child(icon(
                    if collapsed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    },
                    ui::IC_XS,
                    c(th.overlay1),
                ))
                .child(badge)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_size(px(ui::fs_small()))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c(th.subtext))
                        .child(status.label()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(ui::fs_caption()))
                        .text_color(c(th.overlay0))
                        .child(count),
                ),
        )
        .into_any_element()
}

fn render_grouped_session_row_el(
    root: &Entity<Root>,
    row: &PreparedSessionRow,
    kbd_sel: bool,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let _ = cx;
    let th = cur();
    let live = row.live_state.is_some();
    let nav_idx = row.nav_idx;
    let active_open = row.active_open;
    let archived = row.archived;
    let meta_click = row.meta.clone();
    let meta_wt = row.meta.clone();
    let meta_arch = row.meta.clone();
    let meta_ctx = row.meta.clone();
    let meta_ring = row.meta.clone();

    let status_badge: Option<AnyElement> = row.live_state.map(|st| match st {
        AgentState::Working => ui::spinning_icon(
            row.spin_id.clone(),
            IconName::LoaderCircle,
            ui::IC_XS,
            c(th.accent),
        ),
        AgentState::Blocked => div()
            .size(px(6.))
            .flex_shrink_0()
            .rounded_full()
            .bg(c(th.error))
            .into_any_element(),
        AgentState::Done | AgentState::Idle | AgentState::Unknown => div()
            .size(px(6.))
            .flex_shrink_0()
            .rounded_full()
            .bg(c(th.success))
            .into_any_element(),
    });

    let card = div()
        .id(row.row_id.clone())
        .relative()
        .group(row.row_gid.clone())
        .w_full()
        .h_full()
        .px(px(ui::SP_2))
        .rounded(px(ui::R_MD))
        .flex()
        .items_center()
        .gap(px(ui::SP_2))
        .cursor_pointer()
        .when(archived && !active_open, |d| d.opacity(0.74))
        .when(active_open, |d| d.bg(crate::theme::selected_bg()))
        .when(
            !active_open && row.live_state == Some(AgentState::Blocked),
            |d| {
                d.bg(c(th.error).opacity(0.07))
                    .hover(|s| s.bg(c(cur().error).opacity(0.11)))
            },
        )
        .when(
            !active_open && row.live_state != Some(AgentState::Blocked) && kbd_sel,
            |d| d.bg(crate::theme::hover_bg()),
        )
        .when(
            !active_open && row.live_state != Some(AgentState::Blocked) && !kbd_sel,
            |d| d.hover(|s| s.bg(crate::theme::hover_bg())),
        )
        .tooltip(ui::tip(row.tip_text.clone()))
        .on_click(window.listener_for(root, move |this, _, w, cx| {
            this.agent_hub.selected_session_idx = nav_idx;
            this.agent_hub.kbd_active = false;
            this.resume_history_session(&meta_click, false, w, cx);
        }))
        .on_mouse_down(
            gpui::MouseButton::Right,
            window.listener_for(root, move |this, ev: &gpui::MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.agent_hub.menu = Some((
                    AgentMenuTarget::History(meta_ctx.clone()),
                    ev.position,
                ));
                cx.notify();
            }),
        )
        .child(agent_mark_tile(&row.meta.agent))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(0.))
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
                                .font_weight(if active_open || live {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(c(th.text))
                                .child(row.title.clone()),
                        )
                        .children(status_badge)
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.overlay0))
                                .child(row.age.clone()),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(ui::SP_1))
                        .child(icon(IconName::GitBranch, ui::IC_XS, c(th.overlay0)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.overlay1))
                                .child(row.sub_line.clone()),
                        )
                        .child(
                            ui::row_actions(row.row_gid.clone())
                                .child(
                                    ui::icon_button(
                                        row.arch_id.clone(),
                                        if archived {
                                            IconName::RotateCcw
                                        } else {
                                            IconName::Archive
                                        },
                                        ui::IconBtn::Sm,
                                        if archived {
                                            t("ag.unarchive")
                                        } else {
                                            t("ag.archive")
                                        },
                                    )
                                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(window.listener_for(root, move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_archive_session(&meta_arch, cx);
                                    })),
                                )
                                .child(
                                    ui::icon_button(
                                        row.wt_id.clone(),
                                        IconName::FolderGit,
                                        ui::IconBtn::Sm,
                                        t("ag.resume_worktree"),
                                    )
                                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(window.listener_for(root, move |this, _, w, cx| {
                                        cx.stop_propagation();
                                        this.resume_history_session(&meta_wt, true, w, cx);
                                    })),
                                ),
                        )
                        .when_some(row.eff_ctx_label.as_ref(), |d, lbl| {
                            let mr = meta_ring.clone();
                            let frac = row.eff_ctx_frac;
                            d.child(
                                div()
                                    .id(("ag-s-ctx", nav_idx))
                                    .px(px(2.))
                                    .py(px(1.))
                                    .rounded(px(ui::R_SM))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(crate::theme::hover_bg()))
                                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(window.listener_for(
                                        root,
                                        move |this, ev: &gpui::ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.open_context_popover_for_meta(
                                                &mr,
                                                ev.position(),
                                                cx,
                                            );
                                        },
                                    ))
                                    .child(render_ctx_bar(frac, lbl.as_ref(), false)),
                            )
                        }),
                ),
        );

    div()
        .w_full()
        .h(px(ROW_H_SESSION))
        .flex_shrink_0()
        .px(px(ui::LIST_INSET))
        .py(px(1.))
        .child(card)
        .into_any_element()
}

    fn render_attention_row(
        &mut self,
        idx: usize,
        item: crate::attention::AttentionItem,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let row_h = 46.0_f32;
        match item.kind {
            AttentionKind::Approval(ap_id) => {
                div()
                    .w_full()
                    .px(px(ui::LIST_INSET))
                    .child(
                        ui::list_row(("ag-att-ap", idx), 0, false)
                            .mx_0()
                            .w_full()
                            .h(px(row_h))
                            .min_h(px(row_h))
                            .child(icon(IconName::ShieldAlert, ui::IC_MD, c(th.error)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .justify_center()
                                    .child(ui::row_title(item.title))
                                    .child(ui::row_meta(format!("{} · {}", item.agent, item.subtitle))),
                            )
                            .child(
                                ui::button_sm(("ag-ap-ok", idx), t("ag.allow"), 1).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.answer_approval_by_id(ap_id, Answer::Once, cx);
                                    },
                                )),
                            )
                            .child(
                                ui::button_sm(("ag-ap-no", idx), t("ag.deny"), 2).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.answer_approval_by_id(ap_id, Answer::Deny(String::new()), cx);
                                    },
                                )),
                            ),
                    )
                    .into_any_element()
            }
            AttentionKind::Blocked | AttentionKind::DoneUnread => {
                let (ic, col) = if matches!(item.kind, AttentionKind::Blocked) {
                    (IconName::CircleAlert, c(th.error))
                } else {
                    (IconName::CircleCheck, c(th.success))
                };
                let pane = item.pane.clone();
                let wait = format_wait(item.wait_secs);
                div()
                    .w_full()
                    .px(px(ui::LIST_INSET))
                    .child(
                        ui::list_row(("ag-att-p", idx), 0, false)
                            .mx_0()
                            .w_full()
                            .h(px(row_h))
                            .min_h(px(row_h))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                if let Some(ref p) = pane {
                                    this.focus_pane_anywhere(p, w, cx);
                                }
                            }))
                            .child(icon(ic, ui::IC_MD, col))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .justify_center()
                                    .child(ui::row_title(item.title))
                                    .child(ui::row_meta(format!(
                                        "{} · {} · {wait}",
                                        item.agent, item.subtitle
                                    ))),
                            ),
                    )
                    .into_any_element()
            }
        }
    }

    pub(crate) fn answer_approval_by_id(
        &mut self,
        id: u64,
        ans: Answer,
        cx: &mut Context<Self>,
    ) {
        if let Some(pos) = self.approvals.iter().position(|a| a.id == id) {
            let ap = self.approvals.remove(pos);
            let _ = ap.reply.send(ans);
            self.deny_reason = None;
            cx.notify();
        }
    }

    /// Focus the Nth (`0`-indexed) running Agent conversation in the active workspace context.
    pub(crate) fn select_running_agent_slot(
        &mut self,
        slot: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.collect_running_agent_rows(cx);
        let Some(row) = rows.get(slot) else {
            return;
        };
        let pane = row.pane.clone();
        self.focus_pane_anywhere(&pane, window, cx);
    }

    /// Return the primary Agent pane in a tab: `tab.focused` when it is itself an Agent pane,
    /// otherwise the first Agent leaf pane in the tab (e.g., when a companion terminal is focused).
    pub(crate) fn primary_agent_pane(tab: &Tab, cx: &App) -> Entity<TermView> {
        if is_agent_pane_view(tab.focused.read(cx)) {
            return tab.focused.clone();
        }
        tab.layout
            .leaves()
            .into_iter()
            .find(|p| is_agent_pane_view(p.read(cx)))
            .unwrap_or_else(|| tab.focused.clone())
    }

    pub(crate) fn collect_running_agent_rows(&self, cx: &App) -> Vec<RunningRow> {
        let mut out = Vec::new();
        let active_pane = self
            .active_in_ws(cx)
            .then(|| self.tabs.get(self.active).map(|t| t.focused.entity_id()))
            .flatten();
        for (ti, tab) in self.tabs.iter().enumerate() {
            if !self.tab_in_active_context(tab) {
                continue;
            }
            let has_wt = tab.task.as_ref().and_then(|t| t.worktree.as_ref()).is_some();
            let branch = tab.task.as_ref().and_then(|t| t.branch.clone());
            let task_repo = tab
                .task
                .as_ref()
                .map(|t| t.repo.display().to_string())
                .filter(|s| !s.is_empty());
            let leaves = tab.layout.leaves();
            let tab_has_agent_pane = leaves.iter().any(|p| is_agent_pane_view(p.read(cx)));
            let primary_pane_id =
                tab_has_agent_pane.then(|| Self::primary_agent_pane(tab, cx).entity_id());
            let active_in_this_tab =
                active_pane.is_some_and(|ap| leaves.iter().any(|p| p.entity_id() == ap));
            let companion_count = if tab_has_agent_pane {
                leaves
                    .iter()
                    .filter(|p| !is_agent_pane_view(p.read(cx)))
                    .count()
            } else {
                0
            };
            for pane in leaves {
                let v = pane.read(cx);
                let pane_cwd = v
                    .shell_cwd()
                    .or_else(|| task_repo.clone())
                    .or_else(|| v.initial_cwd.clone());
                let project_name = pane_cwd
                    .as_deref()
                    .map(agent_history::resolve_project_name_for_dir);
                let resolved_live = v.agent_label().or_else(|| {
                    let aid = v
                        .pending_agent_resume
                        .as_ref()
                        .map(|p| p.agent_id.clone())
                        .or_else(|| {
                            (v.ws == Some(Tool::Agents) || v.agent_session_id.is_some())
                                .then(|| v.resolved_agent_id())
                                .flatten()
                        })?;
                    Some((agent::display_name(&aid).to_string(), AgentState::Idle))
                });
                let Some((agent_name, st)) = resolved_live else {
                    // Companion terminals split beside an Agent conversation belong to that
                    // conversation tab rather than spawning a separate "本地 · zsh" sidebar row.
                    if tab_has_agent_pane || v.ws != Some(Tool::Agents) {
                        continue;
                    }
                    let title = tab
                        .name
                        .clone()
                        .unwrap_or_else(|| v.title.to_string());
                    out.push(RunningRow {
                        pane: pane.clone(),
                        tab: ti,
                        agent: "shell".into(),
                        agent_id: None,
                        state: AgentState::Idle,
                        title,
                        sub: branch
                            .clone()
                            .or_else(|| pane_cwd.clone())
                            .unwrap_or_default(),
                        selected: Some(pane.entity_id()) == active_pane,
                        has_worktree: has_wt,
                        session_id: v.agent_session_id.clone(),
                        cwd: pane_cwd,
                        project_name,
                        ctx_frac: None,
                        ctx_label: None,
                        working_secs: None,
                        companion_terminals: 0,
                    });
                    continue;
                };
                let is_primary_in_tab = Some(pane.entity_id()) == primary_pane_id;
                let selected =
                    Some(pane.entity_id()) == active_pane || (active_in_this_tab && is_primary_in_tab);
                let title = self
                    .resolve_pane_auto_title(v, tab.name.is_none() || v.auto_title)
                    .unwrap_or_else(|| {
                        tab.name
                            .clone()
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| {
                                let cap = v.agent_caption();
                                if cap.is_empty() {
                                    agent_name.clone()
                                } else {
                                    cap
                                }
                            })
                    });
                let bound_meta = v
                    .agent_session_id
                    .as_deref()
                    .and_then(|sid| self.find_session_meta(sid));
                let screen_ctx = v
                    .session
                    .as_ref()
                    .and_then(|s| agent::screen_context_usage(&s.screen_text()));
                let resolved_ctx = resolve_context(bound_meta.as_ref(), screen_ctx.as_ref());
                let ctx_frac = resolved_ctx.as_ref().map(|c| c.frac);
                let ctx_label = resolved_ctx.map(|c| c.short_label);
                let cwd_proj = pane_cwd
                    .as_deref()
                    .and_then(|c| {
                        c.trim_end_matches(['/', '\\'])
                            .rsplit(['/', '\\'])
                            .next()
                            .map(str::to_string)
                    })
                    .unwrap_or_default();
                let mut sub_parts = vec![agent_name.clone()];
                if let Some(ref b) = branch {
                    sub_parts.push(b.clone());
                } else if !cwd_proj.is_empty() {
                    sub_parts.push(cwd_proj);
                }
                out.push(RunningRow {
                    pane: pane.clone(),
                    tab: ti,
                    agent: agent_name,
                    agent_id: v.agent_id().or_else(|| v.resolved_agent_id()),
                    state: st,
                    title,
                    sub: sub_parts.join(" · "),
                    selected,
                    has_worktree: has_wt,
                    session_id: v.agent_session_id.clone(),
                    cwd: pane_cwd,
                    project_name,
                    ctx_frac,
                    ctx_label,
                    working_secs: (st == AgentState::Working)
                        .then(|| v.agent_state_since.elapsed().as_secs()),
                    companion_terminals: if is_primary_in_tab {
                        companion_count
                    } else {
                        0
                    },
                });
            }
        }
        out
    }

fn render_running_row_el(
    root: &Entity<Root>,
    idx: usize,
    row: RunningRow,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let _ = cx;
    let th = cur();
    let (_, col) = state_icon_and_color(row.state);
    let tone = match row.state {
        AgentState::Blocked => c(th.error),
        AgentState::Working => c(th.accent),
        AgentState::Done | AgentState::Idle => c(th.success),
        AgentState::Unknown => c(th.overlay1),
    };
    let pane_click = row.pane.clone();
    let pane_ctx = row.pane.clone();
    let pane_ring = row.pane.clone();
    let tab_idx = row.tab;
    let has_wt = row.has_worktree;
    let sid = row.session_id.clone();
    let pane_close = row.pane.clone();
    let gid = SharedString::from(format!("ag-rrg-{idx}"));

    let left_tile = if let Some(ref aid) = row.agent_id {
        agent_mark_tile(aid)
    } else {
        div()
            .size(px(26.))
            .flex_shrink_0()
            .rounded(px(ui::R_MD))
            .bg(col.opacity(0.13))
            .border_1()
            .border_color(col.opacity(0.24))
            .flex()
            .items_center()
            .justify_center()
            .child(icon(IconName::Terminal, ui::IC_SM, col))
            .into_any_element()
    };

    let is_working = row.state == AgentState::Working;
    let status_badge: AnyElement = if is_working {
        ui::spinning_icon(
            ("ag-rspin", idx),
            IconName::LoaderCircle,
            ui::IC_XS,
            tone,
        )
    } else {
        div()
            .size(px(6.))
            .flex_shrink_0()
            .rounded_full()
            .bg(tone)
            .into_any_element()
    };

    let sub_text = format!("{} · {}", row.state.label(), row.sub);
    let ctx_tip = row
        .ctx_label
        .as_deref()
        .map(|l| format!("  ·  ctx {l}"))
        .unwrap_or_default();
    let tip_text = format!("{}\n{}{}", row.title, sub_text, ctx_tip);

    let card = div()
        .id(("ag-run", idx))
        .relative()
        .group(gid.clone())
        .w_full()
        .h_full()
        .px(px(ui::SP_2))
        .rounded(px(ui::R_MD))
        .flex()
        .items_center()
        .gap(px(ui::SP_2))
        .cursor_pointer()
        .when(row.selected, |d| d.bg(crate::theme::selected_bg()))
        .when(!row.selected && row.state == AgentState::Blocked, |d| {
            d.bg(c(th.error).opacity(0.07))
                .hover(|s| s.bg(c(cur().error).opacity(0.11)))
        })
        .when(!row.selected && row.state != AgentState::Blocked, |d| {
            d.hover(|s| s.bg(crate::theme::hover_bg()))
        })
        .tooltip(ui::tip(tip_text))
        .on_click(window.listener_for(root, move |this, _, w, cx| {
            this.focus_pane_anywhere(&pane_click, w, cx);
        }))
        .on_mouse_down(
            gpui::MouseButton::Right,
            window.listener_for(root, move |this, ev: &gpui::MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.agent_hub.menu = Some((
                    AgentMenuTarget::Running {
                        pane: pane_ctx.clone(),
                        tab: tab_idx,
                        has_worktree: has_wt,
                        session_id: sid.clone(),
                    },
                    ev.position,
                ));
                cx.notify();
            }),
        )
        .child(left_tile)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(0.))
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
                                .font_weight(if row.selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(c(th.text))
                                .child(row.title),
                        )
                        .child(status_badge),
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
                                .child(sub_text),
                        )
                        .child(
                            ui::row_actions(gid).child(
                                ui::icon_button(
                                    ("ag-r-x", idx),
                                    IconName::X,
                                    ui::IconBtn::Sm,
                                    t("ag.close_pane"),
                                )
                                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(window.listener_for(root, move |this, _, w, cx| {
                                    cx.stop_propagation();
                                    this.close_pane_entity(&pane_close, w, cx);
                                })),
                            ),
                        )
                        .when_some(row.ctx_label.as_ref(), |d, lbl| {
                            let pr = pane_ring.clone();
                            let frac = row.ctx_frac;
                            d.child(
                                div()
                                    .id(("ag-r-ctx", idx))
                                    .px(px(2.))
                                    .py(px(1.))
                                    .rounded(px(ui::R_SM))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(crate::theme::hover_bg()))
                                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(window.listener_for(
                                        root,
                                        move |this, ev: &gpui::ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.open_context_popover_for_running_pane(
                                                &pr,
                                                ev.position(),
                                                cx,
                                            );
                                        },
                                    ))
                                    .child(render_ctx_bar(frac, lbl, false)),
                            )
                        }),
                ),
        );

    div()
        .w_full()
        .h(px(ROW_H_SESSION))
        .flex_shrink_0()
        .px(px(ui::LIST_INSET))
        .py(px(1.))
        .child(card)
        .into_any_element()
}

    /// Empty state in the center area when `Tool::Agents` has no open tabs.
    pub(crate) fn agents_ws_empty(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_agent_hub_started(cx);
        let th = cur();
        let is_remote = self.active_context.is_remote();
        let target_dir = self.default_agent_project_dir(cx);
        let target_short = target_dir
            .as_deref()
            .map(abbreviate_home)
            .unwrap_or_else(|| "~".into());

        let choices = self.effective_agent_choices(false);
        let pinned_clis = config::get().agents.pinned_clis.clone();
        let (primary_choices, _) = partition_agent_choices(&choices, &pinned_clis, &[]);
        let mut launch_btns = div().flex().flex_wrap().items_center().gap(px(ui::SP_2));
        launch_btns = launch_btns.child(
            ui::button("ag-empty-task", t("ag.new_task"), 1)
                .gap(px(ui::SP_1))
                .on_click(cx.listener({
                    let td = target_dir.clone();
                    move |this, _, w, cx| this.open_new_task_dialog_in(td.clone(), w, cx)
                })),
        );
        for (i, (id, label, cmd)) in primary_choices.into_iter().take(4).enumerate() {
            let td = target_dir.clone();
            launch_btns = launch_btns.child(
                ui::button(
                    ("ag-empty-launch", i),
                    tf("ag.quick_start", &[("name", &label)]),
                    0,
                )
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.quick_launch_agent_in_dir(&id, &cmd, td.clone(), w, cx);
                })),
            );
        }

        let no_local_clis = !is_remote && agent::installed_agent_clis().is_empty();

        let launch_card = div()
            .w_full()
            .p(px(ui::SP_4))
            .rounded(px(ui::R_LG))
            .bg(crate::theme::sub_bg())
            .border_1()
            .border_color(crate::theme::divider())
            .flex()
            .flex_col()
            .gap(px(ui::SP_3))
            .when(no_local_clis, |d| {
                d.child(
                    div()
                        .w_full()
                        .px(px(ui::SP_3))
                        .py(px(ui::SP_2))
                        .rounded(px(ui::R_MD))
                        .bg(c(th.warning).opacity(0.10))
                        .border_1()
                        .border_color(c(th.warning).opacity(0.28))
                        .flex()
                        .items_center()
                        .gap(px(ui::SP_2))
                        .child(icon(IconName::Download, ui::IC_SM, c(th.warning)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.text))
                                .child(t("ag.no_cli_installed_hint")),
                        )
                        .child(
                            ui::button_sm("ag-empty-install-cli", t("ag.install_cli_cta"), 1)
                                .gap_1()
                                .child(icon(IconName::Download, ui::IC_XS, c(th.base)))
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.open_settings(Cat::Agents, w, cx);
                                })),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(ui::SP_2))
                    .child(icon(IconName::FolderGit, ui::IC_SM, c(th.accent)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(px(ui::fs_small()))
                            .font_family(ui::mono_family())
                            .text_color(c(th.subtext))
                            .child(target_short),
                    )
                    .when(!is_remote, |d| {
                        d.child(
                            ui::button_sm("ag-empty-browse", t("ag.browse_dir"), 0)
                                .gap(px(ui::SP_1))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.pick_project_directory(cx);
                                })),
                        )
                    }),
            )
            .child(launch_btns);

        let now_secs = agent_history::now_unix_secs();
        let query = self.search_query_lower(cx);
        let filter = self.agent_hub.filter.as_str();
        let sessions = self.effective_agent_sessions();
        let recents: Vec<SessionMeta> = sessions
            .into_iter()
            .filter(|m| {
                (filter == "all" || m.agent == filter)
                    && m.matches_query(&query)
                    && (is_remote || !self.is_meta_archived(m))
            })
            .take(6)
            .collect();
        let has_recents = !recents.is_empty();
        let mut recent_col = div().flex().flex_col().gap(px(ui::SP_1)).w_full();
        for (i, meta) in recents.into_iter().enumerate() {
            let age = agent_history::relative_time_short(meta.updated, now_secs);
            let m2 = meta.clone();
            let m_wt = meta.clone();
            let sub = match meta.branch.as_deref().filter(|s| !s.is_empty()) {
                Some(b) => format!(
                    "{} · {} · {} · {age}",
                    meta.project,
                    b,
                    tf("ag.msgs", &[("n", &meta.messages)])
                ),
                None => format!(
                    "{} · {} · {age}",
                    meta.project,
                    tf("ag.msgs", &[("n", &meta.messages)])
                ),
            };
            let gid = SharedString::from(format!("ag-er-{i}"));
            recent_col = recent_col.child(
                div()
                    .id(("ag-empty-rec", i))
                    .group(gid.clone())
                    .w_full()
                    .min_h(px(48.))
                    .px(px(ui::SP_3))
                    .py(px(ui::SP_2))
                    .rounded(px(ui::R_SUB))
                    .bg(crate::theme::sub_bg())
                    .border_1()
                    .border_color(crate::theme::divider())
                    .hover(|s| s.bg(crate::theme::hover_bg()))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(ui::SP_2))
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.resume_history_session(&m2, false, w, cx);
                    }))
                    .child(agent_mark_tile(&meta.agent))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(ui::row_title(meta.display_title().to_string()))
                            .child(ui::row_meta(sub)),
                    )
                    .when(!is_remote, |d| {
                        d.child(
                            ui::row_actions(gid).child(
                                ui::icon_button(
                                    ("ag-empty-wt", i),
                                    IconName::FolderGit,
                                    ui::IconBtn::Sm,
                                    t("ag.resume_worktree"),
                                )
                                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    cx.stop_propagation();
                                    this.resume_history_session(&m_wt, true, w, cx);
                                })),
                            ),
                        )
                    }),
            );
        }

        let mut inner = div()
            .w_full()
            .max_w(px(640.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(ui::SP_4))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(ui::SP_2))
                    .child(
                        div()
                            .size(px(44.))
                            .rounded(px(ui::R_LG))
                            .bg(crate::theme::accent_bg())
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(ui::icon_svg("shellax/agent.svg", ui::IC_LG + 4., c(th.accent))),
                    )
                    .child(
                        div()
                            .text_size(px(ui::fs_title()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(th.text))
                            .child(t("ws.agents_title")),
                    )
                    .child(
                        div()
                            .max_w(px(460.))
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.overlay1))
                            .text_center()
                            .child(t("ws.agents_hint")),
                    ),
            )
            .child(launch_card);

        if has_recents {
            inner = inner.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(ui::SP_2))
                    .child(
                        div()
                            .px(px(ui::SP_1))
                            .text_size(px(ui::fs_small()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(th.subtext))
                            .child(t("ag.recent_sessions")),
                    )
                    .child(recent_col),
            );
        }

        div()
            .id("ag-ws-empty")
            .flex_1()
            .size_full()
            .overflow_y_scroll()
            .px(px(ui::SP_6))
            .py(px(ui::SP_6))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(inner)
            .into_any_element()
    }

    /// Context menu & task modals hosted over the window for the Agent workbench.
    pub(crate) fn render_agent_overlays(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if self.agent_hub.agent_menu {
            if let Some(pos) = self.agent_hub.agent_menu_pos {
                out.push(self.render_agent_filter_popover(pos, cx));
            }
        }
        if let Some((target, pos)) = self.agent_hub.menu.clone() {
            out.push(self.render_agent_context_menu(target, pos, cx));
        }
        if self.agent_hub.new_task.is_some() {
            out.push(self.render_new_task_modal(cx));
        }
        if self.agent_hub.finish_task.is_some() {
            out.push(self.render_finish_task_modal(cx));
        }
        if self.agent_hub.delete_confirm.is_some() {
            out.push(self.render_delete_sessions_modal(cx));
        }
        if self.agent_hub.ctx_popover.is_some() {
            out.push(self.render_context_popover(cx));
        }
        if self.agent_hub.quota_popover.is_some() {
            out.push(self.render_quota_popover(cx));
        }
        if self.agent_hub.model_popover.is_some() {
            out.push(self.render_model_popover(cx));
        }
        if self.agent_hub.git_popover.is_some() {
            out.push(self.render_git_popover(cx));
        }
        if self.agent_hub.tasks_popover.is_some() {
            out.push(self.render_tasks_popover(cx));
        }
        if self.agent_hub.peek_pane.is_some() {
            out.push(self.render_agent_peek_modal(cx));
        }
        out
    }

    pub(crate) fn open_agent_peek(
        &mut self,
        pane: Entity<TermView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_hub.menu = None;
        self.agent_hub.agent_menu = false;
        self.agent_hub.peek_pane = Some(pane);
        if self.agent_hub.peek_input.is_none() {
            let inp = cx.new(|cx| InputState::new(window, cx).placeholder(t("ag.peek_reply_ph")));
            self._subs.push(cx.subscribe_in(
                &inp,
                window,
                |this, inp, ev: &InputEvent, w, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. }) {
                        let txt = inp.read(cx).value().to_string();
                        let trimmed = txt.trim();
                        if !trimmed.is_empty() {
                            if let Some(p) = this.agent_hub.peek_pane.clone() {
                                if let Some(sess) = p.read(cx).session.clone() {
                                    let bracketed = p.read(cx).bracketed_paste_enabled();
                                    let payload = if trimmed.contains(['\n', '\r']) && bracketed {
                                        crate::termview::paste_bytes(trimmed, true)
                                    } else {
                                        trimmed.as_bytes().to_vec()
                                    };
                                    sess.write(payload);
                                    sess.write(b"\r".to_vec());
                                    this.toast_kind(ToastKind::Success, t("ag.peek_sent"), cx);
                                }
                            }
                            inp.update(cx, |s, cx| s.set_value("", w, cx));
                            cx.notify();
                        }
                    }
                },
            ));
            self.agent_hub.peek_input = Some(inp);
        }
        if let Some(inp) = self.agent_hub.peek_input.clone() {
            inp.update(cx, |s, cx| {
                s.set_value("", window, cx);
                s.focus(window, cx);
            });
        }
        cx.notify();
    }

    fn render_agent_peek_modal(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let Some(pane) = self.agent_hub.peek_pane.clone() else {
            return div().into_any_element();
        };
        let (title, agent_id, state, screen_lines) = {
            let v = pane.read(cx);
            let aid = v.agent_id().or_else(|| v.resolved_agent_id());
            let state = v.agent_label().map(|(_, st)| st);
            let raw_t = self
                .resolve_pane_auto_title(v, true)
                .unwrap_or_else(|| v.title.to_string());
            let title = friendly_conv_title(&raw_t, aid.as_deref());
            let raw_screen = v
                .session
                .as_ref()
                .map(|s| s.recent_text(42))
                .unwrap_or_default();
            let lines: Vec<String> = raw_screen
                .lines()
                .rev()
                .skip_while(|l| l.trim().is_empty())
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(str::to_string)
                .collect();
            (title, aid, state, lines)
        };

        let lead_ic: AnyElement = match agent_id.as_deref() {
            Some(aid) => crate::file_icon::agent_color_icon(aid, ui::IC_MD),
            None => icon(IconName::Terminal, ui::IC_MD, c(th.accent)).into_any_element(),
        };
        let state_badge: Option<AnyElement> = state.map(|st| {
            let (_, col) = state_icon_and_color(st);
            div()
                .h(px(18.))
                .px(px(6.))
                .rounded_full()
                .bg(col.opacity(0.14))
                .flex()
                .items_center()
                .text_size(px(ui::fs_caption()))
                .font_weight(FontWeight::MEDIUM)
                .text_color(col)
                .child(st.label())
                .into_any_element()
        });

        let pane_keep = pane.clone();
        let pane_send = pane.clone();
        let peek_inp = self.agent_hub.peek_input.clone();

        let mut screen_box = div()
            .id("ag-peek-screen")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .overflow_x_scroll()
            .p(px(ui::SP_3))
            .bg(c(th.base))
            .font_family(ui::mono_family())
            .text_size(px(ui::fs_small()))
            .line_height(px(ui::lh(ui::fs_small()) + 2.))
            .text_color(c(th.text))
            .flex()
            .flex_col();

        if screen_lines.is_empty() {
            screen_box = screen_box.child(
                div()
                    .text_color(c(th.overlay0))
                    .child(t("ag.peek_empty")),
            );
        } else {
            for line in screen_lines {
                screen_box = screen_box.child(
                    div()
                        .whitespace_nowrap()
                        .child(if line.is_empty() { " ".to_string() } else { line }),
                );
            }
        }

        let card = ui::card(680.)
            .h(px(460.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    this.agent_hub.peek_pane = None;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .h(px(40.))
                    .flex_shrink_0()
                    .px(px(ui::SP_3))
                    .bg(crate::theme::panel_bg())
                    .border_b_1()
                    .border_color(crate::theme::divider())
                    .flex()
                    .items_center()
                    .gap(px(ui::SP_2))
                    .child(lead_ic)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(th.text))
                            .child(title),
                    )
                    .children(state_badge)
                    .child(
                        ui::button_sm("ag-peek-keep", t("ag.peek_keep"), 1).on_click(
                            cx.listener(move |this, _, w, cx| {
                                this.agent_hub.peek_pane = None;
                                this.focus_pane_anywhere(&pane_keep, w, cx);
                            }),
                        ),
                    )
                    .child(
                        ui::icon_button(
                            "ag-peek-close",
                            IconName::X,
                            ui::IconBtn::Sm,
                            t("ui.close"),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.agent_hub.peek_pane = None;
                            cx.notify();
                        })),
                    ),
            )
            .child(screen_box)
            .when_some(peek_inp, |d, inp| {
                let inp_send = inp.clone();
                d.child(
                    div()
                        .flex_shrink_0()
                        .px(px(ui::SP_3))
                        .py(px(ui::SP_2))
                        .bg(crate::theme::panel_bg())
                        .border_t_1()
                        .border_color(crate::theme::divider())
                        .flex()
                        .items_center()
                        .gap(px(ui::SP_2))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .px(px(ui::SP_2))
                                .py(px(3.))
                                .rounded(px(ui::R_MD))
                                .bg(crate::theme::input_bg())
                                .border_1()
                                .border_color(crate::theme::input_border())
                                .child(
                                    gpui_component::Sizable::with_size(
                                        gpui_component::input::Input::new(&inp).appearance(false),
                                        gpui_component::Size::Small,
                                    ),
                                ),
                        )
                        .child(
                            ui::button_sm("ag-peek-send", t("ui.send"), 4).on_click(
                                cx.listener(move |this, _, w, cx| {
                                    let txt = inp_send.read(cx).value().to_string();
                                    let trimmed = txt.trim();
                                    if trimmed.is_empty() {
                                        return;
                                    }
                                    if let Some(sess) = pane_send.read(cx).session.clone() {
                                        let bracketed = pane_send.read(cx).bracketed_paste_enabled();
                                        let payload = if trimmed.contains(['\n', '\r']) && bracketed {
                                            crate::termview::paste_bytes(trimmed, true)
                                        } else {
                                            trimmed.as_bytes().to_vec()
                                        };
                                        sess.write(payload);
                                        sess.write(b"\r".to_vec());
                                        this.toast_kind(ToastKind::Success, t("ag.peek_sent"), cx);
                                    }
                                    inp_send.update(cx, |s, cx| s.set_value("", w, cx));
                                    cx.notify();
                                }),
                            ),
                        ),
                )
            });

        div()
            .id("ag-peek-backdrop")
            .absolute()
            .inset_0()
            .bg(gpui::black().opacity(0.36))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.agent_hub.peek_pane = None;
                    cx.notify();
                }),
            )
            .child(card)
            .into_any_element()
    }

    fn render_tasks_popover(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let pop = self.agent_hub.tasks_popover.clone().unwrap();
        let ui_scale = (crate::theme::ui_size() / 13.0).clamp(1.0, 1.35);
        let card_w = (376.0 * ui_scale).min(ui::POPOVER_MAX_W);
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let pane_id_int = pop.pane_id.clone();
        let can_interrupt = pop.agent_working || !pop.tasks.is_empty();

        let body_el: AnyElement = if pop.tasks.is_empty() {
            div()
                .py(px(12.))
                .text_size(px(ui::fs_small()))
                .text_color(c(th.overlay1))
                .child(t("ag.tasks_empty"))
                .into_any_element()
        } else {
            let mut list = div()
                .id("ag-tasks-pop-list")
                .w_full()
                .max_h(px(280.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(6.));
            for (idx, task) in pop.tasks.iter().enumerate() {
                let elapsed = task
                    .started_secs
                    .filter(|&st| now_secs >= st)
                    .map(|st| format_wait(now_secs - st));
                let pid_label = format!("PID {}", task.pid);
                let show_cmd = !task.command.is_empty() && task.command != task.name;
                let pid = task.pid;
                let name_stop = task.name.clone();
                let pids_stop = task.subtree_pids.clone();
                let pane_stop = pop.pane_id.clone();
                let name_kill = task.name.clone();
                let pids_kill = task.subtree_pids.clone();
                let pane_kill = pop.pane_id.clone();
                let cmd_tip = task.command.clone();

                list = list.child(
                    div()
                        .id(("ag-task-row", idx))
                        .w_full()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(ui::R_MD))
                        .bg(crate::theme::sub_bg())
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
                                .gap(px(3.))
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .whitespace_nowrap()
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .text_size(px(ui::fs_small()))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(c(th.text))
                                                .child(task.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(5.))
                                                .py(px(1.))
                                                .rounded(px(ui::R_SM))
                                                .bg(crate::theme::hover_bg())
                                                .text_size(px(ui::fs_caption()))
                                                .font_family(ui::mono_family())
                                                .text_color(c(th.overlay1))
                                                .child(pid_label),
                                        )
                                        .when_some(elapsed, |d, el| {
                                            d.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(3.))
                                                    .text_size(px(ui::fs_caption()))
                                                    .text_color(c(th.overlay0))
                                                    .child(icon(
                                                        IconName::Clock,
                                                        ui::IC_XS,
                                                        c(th.overlay0),
                                                    ))
                                                    .child(el),
                                            )
                                        }),
                                )
                                .when(show_cmd, |d| {
                                    d.child(
                                        div()
                                            .id(("ag-task-cmd", idx))
                                            .w_full()
                                            .min_w_0()
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .text_size(px(ui::fs_caption()))
                                            .font_family(ui::mono_family())
                                            .text_color(c(th.overlay1))
                                            .tooltip(ui::tip(cmd_tip))
                                            .child(task.command.clone()),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(ui::SP_1))
                                .child(
                                    ui::icon_button_state(
                                        ("ag-task-stop", idx),
                                        IconName::Square,
                                        ui::IconBtn::Sm,
                                        t("ag.task_stop"),
                                        false,
                                        true,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.terminate_pane_task(
                                            pane_stop.clone(),
                                            pid,
                                            name_stop.clone(),
                                            pids_stop.clone(),
                                            false,
                                            cx,
                                        );
                                    })),
                                )
                                .child(
                                    ui::icon_button_state(
                                        ("ag-task-kill", idx),
                                        IconName::Zap,
                                        ui::IconBtn::Sm,
                                        t("ag.task_kill"),
                                        false,
                                        true,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.terminate_pane_task(
                                            pane_kill.clone(),
                                            pid,
                                            name_kill.clone(),
                                            pids_kill.clone(),
                                            true,
                                            cx,
                                        );
                                    })),
                                ),
                        ),
                );
            }
            list.into_any_element()
        };

        let count_str = pop.tasks.len().to_string();

        let card = div()
            .id("ag-tasks-pop-card")
            .w(px(card_w))
            .overflow_hidden()
            .occlude()
            .p(px(14.))
            .rounded(px(ui::R_LG))
            .bg(crate::theme::overlay_card_bg(1.0))
            .border_1()
            .border_color(crate::theme::overlay_border())
            .shadow(crate::chrome::soft_shadow(true))
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(ui::SP_2))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(
                                div()
                                    .max_w_full()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(ui::SP_2))
                                    .child(icon(IconName::Workflow, ui::IC_SM, c(th.accent)))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .text_size(px(ui::fs_body()))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(c(th.text))
                                            .child(t("ag.tasks_title")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(ui::R_SM))
                                    .bg(crate::theme::sub_bg())
                                    .border_1()
                                    .border_color(crate::theme::divider())
                                    .text_size(px(ui::fs_caption()))
                                    .text_color(c(th.overlay1))
                                    .child(count_str),
                            )
                            .when(!pop.agent_label.is_empty(), |d| {
                                d.child(
                                    div()
                                        .max_w_full()
                                        .min_w_0()
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .text_size(px(ui::fs_caption()))
                                        .text_color(c(th.overlay0))
                                        .child(pop.agent_label.clone()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(ui::SP_1))
                            .when(can_interrupt, |d| {
                                d.child(
                                    ui::icon_button_state(
                                        "ag-tasks-pop-int",
                                        IconName::CircleStop,
                                        ui::IconBtn::Sm,
                                        t("ag.tasks_interrupt"),
                                        false,
                                        true,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.interrupt_pane_by_id(&pane_id_int, cx);
                                        },
                                    )),
                                )
                            })
                            .child(
                                ui::icon_button(
                                    "ag-tasks-pop-ref",
                                    IconName::RefreshCw,
                                    ui::IconBtn::Sm,
                                    t("ag.tasks_refresh"),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.refresh_focused_pane_tasks(true, cx);
                                })),
                            )
                            .child(
                                ui::icon_button(
                                    "ag-tasks-pop-x",
                                    IconName::X,
                                    ui::IconBtn::Sm,
                                    t("ui.cancel"),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.agent_hub.tasks_popover = None;
                                    cx.notify();
                                })),
                            ),
                    ),
            )
            .child(body_el);

        div()
            .id("ag-tasks-pop-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.agent_hub.tasks_popover = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.agent_hub.tasks_popover = None;
                    cx.notify();
                }),
            )
            .child(
                gpui::deferred(
                    gpui::anchored()
                        .anchor(gpui::Anchor::BottomRight)
                        .position(pop.pos)
                        .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                        .child(crate::chrome::pop_in("ag-tasks-pop-anim", card)),
                )
                .with_priority(4),
            )
            .into_any_element()
    }

    fn render_git_popover(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let pop = self.agent_hub.git_popover.clone().unwrap();
        let card_w = 396.0_f32;
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let dir_ref = pop.dir.clone();

        let status_badge = pop.snapshot.as_ref().map(|s| {
            if s.dirty_count > 0 {
                let txt = tf("ag.git_dirty_n", &[("n", &s.dirty_count)]);
                div()
                    .px(px(5.))
                    .py(px(1.))
                    .rounded(px(ui::R_SM))
                    .bg(c(th.warning).opacity(0.15))
                    .text_size(px(ui::fs_caption()))
                    .text_color(c(th.warning))
                    .child(txt)
                    .into_any_element()
            } else {
                div()
                    .px(px(5.))
                    .py(px(1.))
                    .rounded(px(ui::R_SM))
                    .bg(c(th.success).opacity(0.13))
                    .text_size(px(ui::fs_caption()))
                    .text_color(c(th.success))
                    .child(t("ag.git_clean"))
                    .into_any_element()
            }
        });

        let commits_el: AnyElement = if pop.loading && pop.snapshot.is_none() {
            div()
                .py(px(12.))
                .text_size(px(ui::fs_small()))
                .text_color(c(th.overlay1))
                .child(t("ui.loading"))
                .into_any_element()
        } else if let Some(ref snap) = pop.snapshot {
            if snap.commits.is_empty() {
                div()
                    .py(px(12.))
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.overlay1))
                    .child(t("ag.git_empty"))
                    .into_any_element()
            } else {
                let mut list = div()
                    .id("ag-git-pop-list")
                    .w_full()
                    .max_h(px(290.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(2.));
                for (i, cm) in snap.commits.iter().enumerate() {
                    let age = if cm.timestamp > 0 {
                        agent_history::relative_time_short(cm.timestamp, now_secs)
                    } else {
                        String::new()
                    };
                    let copy_hash = cm.short_hash.clone();
                    let tip = format!("{} · {}\n{}", cm.full_hash, cm.author, cm.subject);
                    let mut sub_parts = vec![cm.author.clone()];
                    if !cm.refs.is_empty() {
                        sub_parts.push(cm.refs.clone());
                    }
                    let sub_line = sub_parts.join(" · ");
                    list = list.child(
                        div()
                            .id(("ag-git-cm", i))
                            .w_full()
                            .px(px(6.))
                            .py(px(5.))
                            .rounded(px(ui::R_SM))
                            .cursor_pointer()
                            .hover(|s| s.bg(crate::theme::hover_bg()))
                            .tooltip(ui::tip(tip))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_hash.clone()));
                                this.toast(tf("ag.git_copied", &[("h", &copy_hash)]), cx);
                            }))
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(ui::fs_caption()))
                                            .font_family(ui::mono_family())
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(c(th.accent))
                                            .child(cm.short_hash.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .text_size(px(ui::fs_small()))
                                            .text_color(c(th.text))
                                            .child(cm.subject.clone()),
                                    )
                                    .when(!age.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(ui::fs_caption()))
                                                .text_color(c(th.overlay0))
                                                .child(age),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .text_size(px(ui::fs_caption()))
                                    .text_color(c(th.overlay1))
                                    .child(sub_line),
                            ),
                    );
                }
                list.into_any_element()
            }
        } else {
            div()
                .py(px(12.))
                .text_size(px(ui::fs_small()))
                .text_color(c(th.overlay1))
                .child(t("ag.git_empty"))
                .into_any_element()
        };

        let card = div()
            .id("ag-git-pop-card")
            .w(px(card_w))
            .occlude()
            .p(px(14.))
            .rounded(px(ui::R_LG))
            .bg(crate::theme::overlay_card_bg(1.0))
            .border_1()
            .border_color(crate::theme::overlay_border())
            .shadow(crate::chrome::soft_shadow(true))
            .flex()
            .flex_col()
            .gap(px(8.))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(ui::SP_2))
                    .child(icon(IconName::GitBranch, ui::IC_SM, c(th.accent)))
                    .child(
                        div()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(th.text))
                            .child(pop.branch_label.clone()),
                    )
                    .children(status_badge)
                    .child(div().flex_1())
                    .child(
                        ui::icon_button(
                            "ag-git-pop-ref",
                            IconName::RefreshCw,
                            ui::IconBtn::Sm,
                            t("ag.git_refresh"),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(ref mut gp) = this.agent_hub.git_popover {
                                gp.loading = true;
                            }
                            cx.notify();
                            this.load_git_popover_commits(dir_ref.clone(), cx);
                        })),
                    )
                    .child(
                        ui::icon_button(
                            "ag-git-pop-x",
                            IconName::X,
                            ui::IconBtn::Sm,
                            t("ui.cancel"),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.agent_hub.git_popover = None;
                            cx.notify();
                        })),
                    ),
            )
            .child(commits_el);

        div()
            .id("ag-git-pop-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.agent_hub.git_popover = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.agent_hub.git_popover = None;
                    cx.notify();
                }),
            )
            .child(
                gpui::deferred(
                    gpui::anchored()
                        .anchor(gpui::Anchor::BottomLeft)
                        .position(pop.pos)
                        .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                        .child(crate::chrome::pop_in("ag-git-pop-anim", card)),
                )
                .with_priority(4),
            )
            .into_any_element()
    }

    fn render_model_popover(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let saved = self.agent_hub.model_popover.clone().unwrap();
        let pop = self.build_model_popover(saved.pos, cx).unwrap_or(saved);
        let card_w = 304.0_f32;
        let provider_name = agent::display_name(&pop.agent).to_string();
        let provider_col = agent_badge_color(&pop.agent);

        let desc = model_brief_description(pop.model_raw.as_deref(), &provider_name);

        let speed_val = pop
            .speed_tps
            .map(format_tps)
            .unwrap_or_else(|| t("ag.model_speed_na").to_string());
        let speed_sub = match (pop.last_output_tokens, pop.last_turn_ms) {
            (Some(out), Some(ms)) => {
                let sec_s = format!("{:.1}", ms as f64 / 1000.0);
                let out_s = agent::format_tokens_precise(out);
                Some(tf("ag.speed_tip", &[("out", &out_s), ("sec", &sec_s)]))
            }
            _ => None,
        };
        let turn_time: Option<(String, bool)> = if let Some(secs) = pop.working_secs {
            let wt = format_wait(secs);
            Some((tf("ag.turn_running", &[("t", &wt)]), true))
        } else {
            pop.last_turn_ms
                .map(|ms| (format!("{:.1}s", ms as f64 / 1000.0), false))
        };

        let bar_mode = config::get().agents.model_bar_mode;
        let bar_opts = vec![
            ("model".to_string(), t("ag.model_bar_model").to_string()),
            ("speed".to_string(), t("ag.model_bar_speed").to_string()),
            ("both".to_string(), t("ag.model_bar_both").to_string()),
        ];
        let root_weak = cx.entity().downgrade();

        let kv_row = |label: &'static str, val: AnyElement| -> AnyElement {
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(ui::SP_2))
                .child(
                    div()
                        .text_size(px(ui::fs_caption()))
                        .text_color(c(th.overlay1))
                        .child(label),
                )
                .child(val)
                .into_any_element()
        };

        let glyph: AnyElement = crate::file_icon::agent_color_icon(&pop.agent, ui::IC_SM);

        let effort_row = {
            let eff_block = self.effort_switch_block_reason(&pop.agent, cx);
            self.render_effort_row(
                "ag-model-effort",
                &pop.agent,
                pop.effort.as_ref(),
                pop.effort_loading,
                eff_block,
                cx,
            )
        };

        let card = div()
            .id("ag-model-pop-card")
            .w(px(card_w))
            .occlude()
            .p(px(14.))
            .rounded(px(ui::R_LG))
            .bg(crate::theme::overlay_card_bg(1.0))
            .border_1()
            .border_color(crate::theme::overlay_border())
            .shadow(crate::chrome::soft_shadow(true))
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(ui::SP_2))
                    .child(glyph)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(px(ui::fs_body()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(th.text))
                            .child(pop.model_short.clone()),
                    )
                    .when_some(pop.state, |d, st| {
                        let (_, st_col) = state_icon_and_color(st);
                        d.child(
                            div()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(ui::R_SM))
                                .bg(st_col.opacity(0.14))
                                .text_size(px(ui::fs_caption()))
                                .text_color(st_col)
                                .child(st.label()),
                        )
                    })
                    .child(
                        ui::icon_button(
                            "ag-model-pop-x",
                            IconName::X,
                            ui::IconBtn::Sm,
                            t("ui.cancel"),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.agent_hub.model_popover = None;
                            cx.notify();
                        })),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(kv_row(
                        t("ag.model_provider"),
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(div().size(px(6.)).rounded_full().bg(provider_col))
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c(th.text))
                                    .child(provider_name),
                            )
                            .into_any_element(),
                    ))
                    .when(pop.billing != BillingMode::Unknown, |d| {
                        let (lbl, col) = match pop.billing {
                            BillingMode::Subscription => (t("ag.billing_sub"), c(th.accent)),
                            BillingMode::Api => (t("ag.billing_api"), c(th.overlay1)),
                            BillingMode::Unknown => ("", c(th.overlay1)),
                        };
                        d.child(kv_row(
                            t("ag.model_billing"),
                            div()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(px(ui::R_SM))
                                .bg(col.opacity(0.14))
                                .text_size(px(ui::fs_caption()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(col)
                                .child(lbl)
                                .into_any_element(),
                        ))
                    })
                    .when_some(pop.model_raw.clone(), |d, raw| {
                        d.child(kv_row(
                            t("ag.model_id"),
                            div()
                                .text_size(px(ui::fs_caption()))
                                .font_family(ui::mono_family())
                                .text_color(c(th.subtext))
                                .child(raw)
                                .into_any_element(),
                        ))
                    })
                    .when_some(pop.window_tokens, |d, win| {
                        d.child(kv_row(
                            t("ag.model_window"),
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.subtext))
                                .child(format!("{} tokens", agent::format_tokens(win)))
                                .into_any_element(),
                        ))
                    })
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(kv_row(
                                t("ag.model_speed"),
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(icon(
                                        IconName::Zap,
                                        ui::IC_XS,
                                        if pop.speed_tps.is_some() {
                                            c(th.accent)
                                        } else {
                                            c(th.overlay0)
                                        },
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(ui::fs_small()))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if pop.speed_tps.is_some() {
                                                c(th.text)
                                            } else {
                                                c(th.overlay1)
                                            })
                                            .child(speed_val),
                                    )
                                    .into_any_element(),
                            ))
                            .when_some(speed_sub, |d, sub| {
                                d.child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .justify_end()
                                        .text_size(px(ui::fs_caption()))
                                        .text_color(c(th.overlay0))
                                        .child(sub),
                                )
                            }),
                    )
                    .when_some(turn_time, |d, (val, is_running)| {
                        d.child(kv_row(
                            t("ag.model_turn_time"),
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .child(icon(
                                    IconName::Clock,
                                    ui::IC_XS,
                                    if is_running {
                                        c(th.accent)
                                    } else {
                                        c(th.overlay1)
                                    },
                                ))
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .when(is_running, |el| el.font_weight(FontWeight::MEDIUM))
                                        .text_color(if is_running {
                                            c(th.text)
                                        } else {
                                            c(th.subtext)
                                        })
                                        .child(val),
                                )
                                .into_any_element(),
                        ))
                    }),
            )
            .when_some(effort_row, |d, row| {
                d.child(
                    div()
                        .w_full()
                        .pt(px(8.))
                        .border_t_1()
                        .border_color(crate::theme::divider())
                        .child(row),
                )
            })
            .child(
                div()
                    .w_full()
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(crate::theme::divider())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(ui::SP_2))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(ui::fs_caption()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(th.overlay1))
                            .child(t("ag.model_bar_display")),
                    )
                    .child(div().flex_shrink_0().child(ui::segmented(
                        "ag-model-bar-mode",
                        &bar_opts,
                        bar_mode.as_str(),
                        move |val, _w, cx| {
                            let mode = config::AgentModelBarMode::from_str_lossy(&val);
                            let _ = config::update(|s| s.agents.model_bar_mode = mode);
                            let _ = root_weak.update(cx, |_, cx| cx.notify());
                        },
                    ))),
            )
            .when_some(desc, |d, txt| {
                d.child(
                    div()
                        .w_full()
                        .pt(px(8.))
                        .border_t_1()
                        .border_color(crate::theme::divider())
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(th.overlay1))
                                .child(t("ag.model_desc_title")),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.subtext))
                                .child(txt),
                        ),
                )
            });

        div()
            .id("ag-model-pop-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.agent_hub.model_popover = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.agent_hub.model_popover = None;
                    cx.notify();
                }),
            )
            .child(
                gpui::deferred(
                    gpui::anchored()
                        .anchor(gpui::Anchor::BottomRight)
                        .position(pop.pos)
                        .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                        .child(crate::chrome::pop_in("ag-model-pop-anim", card)),
                )
                .with_priority(4),
            )
            .into_any_element()
    }

    fn render_effort_row(
        &self,
        base_id: &'static str,
        aid: &str,
        effort: Option<&AgentEffortInfo>,
        loading: bool,
        block_reason: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let th = cur();
        let right: AnyElement = if let Some(info) = effort {
            if info.adjustable && !info.available.is_empty() {
                let opts: Vec<(String, String)> = info
                    .available
                    .iter()
                    .map(|lvl| (lvl.clone(), format_effort_short_label(lvl)))
                    .collect();
                let selected = info.current.as_deref().unwrap_or("");
                let root_weak = cx.entity().downgrade();
                let aid_owned = aid.to_string();
                let disabled = block_reason.is_some();
                let seg = ui::segmented_disabled(
                    base_id,
                    &opts,
                    selected,
                    disabled,
                    move |val, _w, cx| {
                        let aid_click = aid_owned.clone();
                        let _ = root_weak.update(cx, |this, cx| {
                            this.switch_active_agent_effort(&aid_click, &val, cx);
                        });
                    },
                );
                let mut wrap = div().id((base_id, 999usize)).flex_shrink_0().child(seg);
                if let Some(reason_key) = block_reason {
                    wrap = wrap.tooltip(ui::tip(t(reason_key)));
                }
                wrap.into_any_element()
            } else {
                let txt = if info.readonly_reason.as_deref() == Some("codex_tui") {
                    match info.current.as_deref() {
                        Some(cur_lvl) => format!(
                            "{} · {}",
                            format_effort_short_label(cur_lvl),
                            t("ag.effort_codex_readonly")
                        ),
                        None => t("ag.effort_codex_readonly").to_string(),
                    }
                } else {
                    t("ag.effort_not_adjustable").to_string()
                };
                div()
                    .flex_shrink_0()
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(ui::R_SM))
                    .bg(crate::theme::sub_bg())
                    .border_1()
                    .border_color(crate::theme::divider())
                    .text_size(px(ui::fs_caption()))
                    .text_color(c(th.overlay1))
                    .child(txt)
                    .into_any_element()
            }
        } else if loading {
            div()
                .text_size(px(ui::fs_caption()))
                .text_color(c(th.overlay0))
                .child(t("ui.loading"))
                .into_any_element()
        } else {
            return None;
        };

        Some(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(ui::SP_2))
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_size(px(ui::fs_caption()))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c(th.overlay1))
                        .child(icon(IconName::SlidersHorizontal, ui::IC_XS, c(th.overlay0)))
                        .child(t("ag.effort_label")),
                )
                .child(right)
                .into_any_element(),
        )
    }

    fn render_quota_popover(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let mut pop = self.agent_hub.quota_popover.clone().unwrap();
        if let Some(tab) = self.tabs.get(self.active) {
            let pane = Self::primary_agent_pane(tab, cx);
            let v = pane.read(cx);
            let sid = v.agent_session_id.clone();
            let bound_meta = sid
                .as_deref()
                .and_then(|id| self.agent_hub.sessions.iter().find(|m| m.id == id));
            let pane_aid = bound_meta
                .map(|m| m.agent.as_str())
                .or_else(|| v.resolved_agent_id().map(|_| ""))
                .and_then(|s| if s.is_empty() { None } else { Some(s) });
            let resolved_aid = pane_aid
                .map(agent::normalize_id)
                .or_else(|| v.resolved_agent_id().map(|a| agent::normalize_id(&a)));
            if resolved_aid.as_deref() == Some(pop.agent.as_str()) {
                let screen_txt = v
                    .session
                    .as_ref()
                    .map(|s| s.screen_text())
                    .unwrap_or_default();
                let model_raw =
                    resolve_pane_model_raw(Some(&pop.agent), bound_meta, v, &screen_txt);
                if model_raw.is_some() {
                    pop.model = model_raw.as_deref().map(agent_history::format_model_short);
                    pop.model_raw = model_raw;
                }
                if let Some(acct) = self.resolve_account_sync(&pop.agent, v, bound_meta) {
                    pop.account = Some(acct);
                }
                if let Some(eff) = self.resolve_effort_info(&pop.agent, pop.model_raw.as_deref()) {
                    pop.effort = Some(eff);
                    pop.effort_loading = false;
                }
            }
        }
        let ui_scale = (crate::theme::ui_size() / 13.0).clamp(1.0, 1.35);
        let card_w = (360.0 * ui_scale).min(ui::POPOVER_MAX_W);
        let bar_w = card_w - 28.0;
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let show_agy_setup = pop.agent == "agy"
            && pop.account.is_none()
            && !home.as_os_str().is_empty()
            && !hooks::agy_telemetry_installed(&home);
        let eff_block = self.effort_switch_block_reason(&pop.agent, cx);
        let effort_row = self.render_effort_row(
            "ag-quota-effort",
            &pop.agent,
            pop.effort.as_ref(),
            pop.effort_loading,
            eff_block,
            cx,
        );

        let badge_lbl = match pop.quota.as_ref().and_then(|q| q.plan.as_deref()) {
            Some(plan) => format!("{} · {plan}", agent::display_name(&pop.agent)),
            None => agent::display_name(&pop.agent).to_string(),
        };

        let render_window_row = |w: &QuotaWindow, hint: Option<&str>| -> AnyElement {
            let left_pct = 100u8.saturating_sub(w.used_pct.min(100));
            let tone = quota_left_tone(left_pct);
            let reset_txt = w
                .resets_at
                .and_then(|ts| format_reset_countdown(ts, now_secs))
                .or_else(|| hint.map(str::to_string));
            let win_title = match w.label.as_str() {
                "5h" => "5h limit".to_string(),
                "7d" => "Weekly limit".to_string(),
                other => other.to_string(),
            };
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_baseline()
                        .justify_between()
                        .gap(px(ui::SP_2))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .flex_wrap()
                                .gap(px(ui::SP_1 + 2.))
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(c(th.text))
                                        .child(win_title),
                                )
                                .when_some(reset_txt, |d, rt| {
                                    d.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(3.))
                                            .text_size(px(ui::fs_caption()))
                                            .text_color(c(th.overlay1))
                                            .child(icon(IconName::Clock, ui::IC_XS, c(th.overlay0)))
                                            .child(rt),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_size(px(ui::fs_small()))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(tone)
                                .child(tf("ag.quota_left", &[("p", &left_pct)])),
                        ),
                )
                .child(ui::micro_bar((left_pct as f32) / 100.0, bar_w, 5., tone))
                .into_any_element()
        };

        let mut quota_rows: Vec<AnyElement> = Vec::new();
        if let Some(ref q) = pop.quota {
            if !q.groups.is_empty() {
                for (gi, grp) in q.groups.iter().enumerate() {
                    let mut grp_col = div()
                        .w_full()
                        .when(gi > 0, |d| {
                            d.pt(px(6.)).border_t_1().border_color(crate::theme::divider())
                        })
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c(th.subtext))
                                .child(grp.name.clone()),
                        );
                    for w in &grp.windows {
                        grp_col = grp_col.child(render_window_row(w, None));
                    }
                    quota_rows.push(grp_col.into_any_element());
                }
            } else {
                quota_rows.push(render_window_row(&q.primary, pop.resets_hint.as_deref()));
                if let Some(ref sec) = q.secondary {
                    quota_rows.push(render_window_row(sec, None));
                }
            }
        }

        let render_local_row = |title: &'static str, w: &agent_history::LocalUsageWindow| -> AnyElement {
            let total_s = agent::format_tokens_precise(w.total_tokens());
            let in_s = agent::format_tokens(w.input_tokens);
            let cache_s = agent::format_tokens(w.cache_read_tokens);
            let out_s = agent::format_tokens(w.output_tokens);
            let detail = tf(
                "ag.quota_tok_detail",
                &[
                    ("in", &in_s),
                    ("cache", &cache_s),
                    ("out", &out_s),
                    ("n", &w.turns),
                ],
            );
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_baseline()
                        .justify_between()
                        .gap(px(ui::SP_2))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(ui::fs_small()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(th.text))
                                .child(title),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_size(px(ui::fs_small()))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c(th.accent))
                                .child(format!("{total_s} tok")),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(ui::fs_caption()))
                        .text_color(c(th.overlay1))
                        .child(detail),
                )
                .into_any_element()
        };

        let card = div()
            .id("ag-quota-pop-card")
            .w(px(card_w))
            .overflow_hidden()
            .occlude()
            .p(px(14.))
            .rounded(px(ui::R_LG))
            .bg(crate::theme::overlay_card_bg(1.0))
            .border_1()
            .border_color(crate::theme::overlay_border())
            .shadow(crate::chrome::soft_shadow(true))
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_start()
                            .justify_between()
                            .gap(px(ui::SP_2))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .max_w_full()
                                            .min_w_0()
                                            .flex()
                                            .items_center()
                                            .gap(px(ui::SP_2))
                                            .child(icon(IconName::Gauge, ui::IC_SM, c(th.accent)))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .whitespace_nowrap()
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .text_size(px(ui::fs_body()))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(c(th.text))
                                                    .child(t("ag.quota_title")),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .max_w_full()
                                            .min_w_0()
                                            .px(px(5.))
                                            .py(px(1.))
                                            .rounded(px(ui::R_SM))
                                            .bg(crate::theme::sub_bg())
                                            .border_1()
                                            .border_color(crate::theme::divider())
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .text_size(px(ui::fs_caption()))
                                            .text_color(c(th.overlay1))
                                            .child(badge_lbl),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(ui::SP_1))
                                    .when(pop.agent == "agy", |d| {
                                        d.child(
                                            ui::icon_button(
                                                "ag-quota-pop-ref",
                                                IconName::RefreshCw,
                                                ui::IconBtn::Sm,
                                                t("ag.quota_refresh"),
                                            )
                                            .on_click(cx.listener({
                                                let ref_aid = pop.agent.clone();
                                                let ref_model = pop.model_raw.clone();
                                                move |this, _, _, cx| {
                                                    this.maybe_refresh_live_quota(true, cx);
                                                    this.maybe_refresh_effort(
                                                        &ref_aid,
                                                        ref_model.clone(),
                                                        true,
                                                        cx,
                                                    );
                                                }
                                            })),
                                        )
                                    })
                                    .child(
                                        ui::icon_button(
                                            "ag-quota-pop-x",
                                            IconName::X,
                                            ui::IconBtn::Sm,
                                            t("ui.cancel"),
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.agent_hub.quota_popover = None;
                                            cx.notify();
                                        })),
                                    ),
                            ),
                    )
                    .when_some(pop.account.clone(), |d, acct| {
                        d.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .child(icon(IconName::KeyRound, ui::IC_XS, c(th.overlay0)))
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .text_size(px(ui::fs_caption()))
                                        .text_color(c(th.subtext))
                                        .child(acct.label),
                                )
                                .when_some(acct.plan_tier, |el, tier| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(5.))
                                            .py(px(1.))
                                            .rounded(px(ui::R_SM))
                                            .bg(c(th.accent).opacity(0.14))
                                            .text_size(px(ui::fs_caption()))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(c(th.accent))
                                            .child(tier),
                                    )
                                }),
                        )
                    })
                    .when(show_agy_setup, |d| {
                        let h_setup = home.clone();
                        d.child(
                            div()
                                .id("ag-quota-agy-setup")
                                .w_full()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .cursor_pointer()
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.accent))
                                .hover(|s| s.text_color(c(th.text)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let cli = hooks::shellax_cli_binary_path()
                                        .unwrap_or_else(|| "shellax-cli".into());
                                    match hooks::install_agy_telemetry(&h_setup, &cli, false, false) {
                                        Ok(_) => {
                                            this.toast_kind(
                                                ToastKind::Success,
                                                t("ag.account_setup_done"),
                                                cx,
                                            );
                                        }
                                        Err(e) => {
                                            this.toast_kind(
                                                ToastKind::Error,
                                                tf("ag.account_setup_failed", &[("e", &e)]),
                                                cx,
                                            );
                                        }
                                    }
                                    cx.notify();
                                }))
                                .child(icon(IconName::KeyRound, ui::IC_XS, c(th.accent)))
                                .child(t("ag.account_setup_hint")),
                        )
                    })
                    .when_some(pop.model.clone(), |d, m| {
                        d.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.overlay1))
                                .child(tf("ag.model_tip", &[("m", &m)])),
                        )
                    })
                    .when_some(effort_row, |d, row| {
                        d.child(div().w_full().pt(px(4.)).child(row))
                    }),
            )
            .when(!quota_rows.is_empty(), |d| {
                d.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .children(quota_rows),
                )
            })
            .when_some(pop.local_usage.as_ref(), |d, sum| {
                d.child(
                    div()
                        .w_full()
                        .when(pop.quota.is_some(), |el| {
                            el.pt(px(8.)).border_t_1().border_color(crate::theme::divider())
                        })
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(render_local_row(t("ag.quota_local_5h"), &sum.win_5h))
                        .child(render_local_row(t("ag.quota_local_24h"), &sum.win_24h)),
                )
            })
            .when(pop.quota.is_none() && pop.local_usage.is_none(), |d| {
                d.child(
                    div()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.overlay1))
                        .child(if pop.loading {
                            t("ui.loading")
                        } else {
                            t("ag.quota_empty")
                        }),
                )
            })
            .when(pop.quota.is_none(), |d| {
                d.child(
                    div()
                        .w_full()
                        .pt(px(6.))
                        .border_t_1()
                        .border_color(crate::theme::divider())
                        .text_size(px(ui::fs_caption()))
                        .text_color(c(th.overlay0))
                        .child(t("ag.quota_no_pct_note")),
                )
            });

        div()
            .id("ag-quota-pop-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.agent_hub.quota_popover = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.agent_hub.quota_popover = None;
                    cx.notify();
                }),
            )
            .child(
                gpui::deferred(
                    gpui::anchored()
                        .anchor(gpui::Anchor::BottomRight)
                        .position(pop.pos)
                        .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                        .child(crate::chrome::pop_in("ag-quota-pop-anim", card)),
                )
                .with_priority(4),
            )
            .into_any_element()
    }

    fn render_context_popover(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let pop = self.agent_hub.ctx_popover.clone().unwrap();
        let dark = th.appearance == crate::theme::Appearance::Dark;
        let cat_color = |kind: ContextCategoryKind| -> Hsla {
            match kind {
                ContextCategoryKind::SystemPrompt => c(th.overlay1),
                ContextCategoryKind::ToolDefinitions => gpui::hsla(
                    264. / 360.,
                    0.66,
                    if dark { 0.64 } else { 0.52 },
                    1.0,
                ),
                ContextCategoryKind::Rules => c(th.success),
                ContextCategoryKind::Skills => c(th.warning),
                ContextCategoryKind::McpTools => gpui::hsla(
                    330. / 360.,
                    0.72,
                    if dark { 0.58 } else { 0.48 },
                    1.0,
                ),
                ContextCategoryKind::Subagents => c(th.info),
                ContextCategoryKind::Conversation => gpui::hsla(
                    14. / 360.,
                    0.82,
                    if dark { 0.56 } else { 0.48 },
                    1.0,
                ),
                ContextCategoryKind::Other => c(th.subtext),
            }
        };
        let cat_label = |kind: ContextCategoryKind| -> &'static str {
            match kind {
                ContextCategoryKind::SystemPrompt => t("ag.ctx_system_prompt"),
                ContextCategoryKind::ToolDefinitions => t("ag.ctx_tool_defs"),
                ContextCategoryKind::Rules => t("ag.ctx_rules"),
                ContextCategoryKind::Skills => t("ag.ctx_skills"),
                ContextCategoryKind::McpTools => t("ag.ctx_mcp_tools"),
                ContextCategoryKind::Subagents => t("ag.ctx_subagents"),
                ContextCategoryKind::Conversation => t("ag.ctx_conversation"),
                ContextCategoryKind::Other => t("ag.ctx_other"),
            }
        };

        let (used_opt, win_opt, model_opt, is_est, cleared, compacted_only, categories, auto_buf) =
            match pop.breakdown.as_ref() {
                Some(bd) => (
                    Some(bd.used_tokens),
                    Some(bd.window_tokens),
                    bd.model.clone(),
                    bd.is_estimated,
                    bd.cleared,
                    bd.compacted_summary_only,
                    bd.categories.clone(),
                    bd.autocompact_buffer,
                ),
                None => (
                    pop.fallback_used,
                    pop.fallback_window,
                    None,
                    false,
                    false,
                    false,
                    Vec::new(),
                    None,
                ),
            };

        let ratio = match (used_opt, win_opt) {
            (Some(u), Some(w)) if w > 0 => (u as f64 / w as f64).clamp(0.0, 1.0) as f32,
            _ => pop.fallback_frac.clamp(0.0, 1.0),
        };
        let pct = (ratio * 100.0).round().min(100.0) as u32;
        let pct_tone = if pct >= 85 {
            c(th.error)
        } else if pct >= 65 {
            c(th.warning)
        } else {
            c(th.text)
        };

        let total_right = match (used_opt, win_opt) {
            (Some(u), Some(w)) if w > 0 => {
                let prefix = if is_est && u > 0 { "~" } else { "" };
                format!(
                    "{prefix}{} / {} {}",
                    agent::format_tokens_precise(u),
                    agent::format_tokens(w),
                    t("ag.ctx_tokens")
                )
            }
            _ => pop.fallback_label.clone(),
        };

        let card_w = 344.0_f32;
        let inner_w = card_w - 28.0; // px(14.) * 2
        let gap_w = 1.5_f32;

        // Build segmented progress bar items: either detailed categories or single active fill.
        let mut bar_segs: Vec<(Hsla, f32, String)> = Vec::new();
        if !categories.is_empty() {
            let win = win_opt.unwrap_or(1_000_000).max(1);
            let toks: Vec<u64> = categories.iter().map(|c| c.tokens).collect();
            let widths = segmented_bar_widths(&toks, win, inner_w, gap_w);
            for (cat, w) in categories.iter().zip(widths.into_iter()) {
                if w > 0.0 {
                    let lbl = cat_label(cat.kind);
                    let p_pct = (cat.tokens as f64 / win as f64) * 100.0;
                    let tip = format!(
                        "{lbl}: {} ({p_pct:.1}%)",
                        agent::format_tokens_precise(cat.tokens)
                    );
                    bar_segs.push((cat_color(cat.kind), w, tip));
                }
            }
        } else if ratio > 0.0 {
            let w = (inner_w * ratio).clamp(4.0, inner_w);
            bar_segs.push((c(th.accent), w, total_right.clone()));
        }

        let mut bar = div()
            .w(px(inner_w))
            .h(px(8.))
            .rounded_full()
            .bg(c(th.text).opacity(0.11))
            .overflow_hidden()
            .flex()
            .items_center()
            .gap(px(gap_w));
        for (i, (col, w, tip)) in bar_segs.into_iter().enumerate() {
            bar = bar.child(
                div()
                    .id(("ag-ctx-seg", i))
                    .h_full()
                    .w(px(w))
                    .flex_shrink_0()
                    .bg(col)
                    .tooltip(ui::tip(tip)),
            );
        }

        let mut rows_col = div().w_full().flex().flex_col().gap(px(6.));
        if !categories.is_empty() {
            let win = win_opt.unwrap_or(1_000_000).max(1);
            for (i, cat) in categories.iter().enumerate() {
                let col = cat_color(cat.kind);
                let name = cat_label(cat.kind);
                let val_str = agent::format_tokens_precise(cat.tokens);
                let p_pct = (cat.tokens as f64 / win as f64) * 100.0;
                let tip = format!("{name}: {} tokens ({p_pct:.1}%)", cat.tokens);
                rows_col = rows_col.child(
                    div()
                        .id(("ag-ctx-row", i))
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(ui::SP_2))
                        .tooltip(ui::tip(tip))
                        .child(
                            div()
                                .size(px(10.))
                                .flex_shrink_0()
                                .rounded(px(ui::R_SM))
                                .bg(col),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_baseline()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(ui::fs_small()))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(c(th.text))
                                        .child(name),
                                )
                                .when_some(cat.detail.as_ref(), |d, det| {
                                    d.child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .text_size(px(ui::fs_caption()))
                                            .text_color(c(th.overlay1))
                                            .child(det.clone()),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(ui::fs_small()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(th.subtext))
                                .child(val_str),
                        ),
                );
            }
        } else if cleared || used_opt == Some(0) {
            rows_col = rows_col.child(
                div()
                    .py_1()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.overlay1))
                    .child(t("ag.ctx_empty")),
            );
        } else if let Some(u) = used_opt.filter(|&u| u > 0) {
            rows_col = rows_col.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(ui::SP_2))
                    .child(
                        div()
                            .size(px(10.))
                            .flex_shrink_0()
                            .rounded(px(ui::R_SM))
                            .bg(c(th.accent)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(ui::fs_small()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(th.text))
                            .child(t("ag.ctx_active")),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(ui::fs_small()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c(th.subtext))
                            .child(agent::format_tokens_precise(u)),
                    ),
            );
        }

        let mut footer_notes = Vec::new();
        if let (Some(u), Some(w)) = (used_opt, win_opt) {
            let free = w.saturating_sub(u).saturating_sub(auto_buf.unwrap_or(0));
            if free > 0 && w > 0 {
                footer_notes.push(format!(
                    "{}: {}",
                    t("ag.ctx_free"),
                    agent::format_tokens_precise(free)
                ));
            }
        }
        if let Some(buf) = auto_buf {
            footer_notes.push(format!(
                "{}: {}",
                t("ag.ctx_buffer"),
                agent::format_tokens_precise(buf)
            ));
        }
        let sub_note = if pop.loading {
            None
        } else if pop.breakdown.is_none() && !cleared && pop.path.is_none() {
            Some(t("ag.ctx_screen_note").to_string())
        } else if compacted_only {
            Some(t("ag.ctx_compacted").to_string())
        } else if is_est && !categories.is_empty() {
            Some(t("ag.ctx_est_note").to_string())
        } else {
            None
        };

        let card = div()
            .id("ag-ctx-pop-card")
            .w(px(card_w))
            .occlude()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .rounded(px(ui::R_LG))
            .bg(crate::theme::overlay_card_bg(1.0))
            .border_1()
            .border_color(crate::theme::overlay_border())
            .shadow(crate::chrome::soft_shadow(true))
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(px(10.))
            // Header row
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(ui::SP_2))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c(th.text))
                                    .child(t("ag.ctx_title")),
                            )
                            .when_some(model_opt, |d, m| {
                                d.child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(ui::R_SM))
                                        .bg(crate::theme::sub_bg())
                                        .border_1()
                                        .border_color(crate::theme::divider())
                                        .text_size(px(ui::fs_caption()))
                                        .text_color(c(th.overlay1))
                                        .child(m),
                                )
                            })
                            .child(div().flex_1())
                            .child(
                                ui::icon_button(
                                    "ag-ctx-pop-x",
                                    IconName::X,
                                    ui::IconBtn::Sm,
                                    t("ui.cancel"),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.agent_hub.ctx_popover = None;
                                    cx.notify();
                                })),
                            ),
                    )
                    .when(!pop.title.is_empty(), |d| {
                        d.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.overlay1))
                                .child(pop.title.clone()),
                        )
                    }),
            )
            // Summary row: "27% Full"  +  "~273.0K / 1M Tokens"
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .gap(px(ui::SP_2))
                    .child(
                        div()
                            .text_size(px(ui::fs_page() - 2.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pct_tone)
                            .child(tf("ag.ctx_full", &[("p", &pct)])),
                    )
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.subtext))
                            .child(total_right),
                    ),
            )
            // Segmented bar
            .child(bar)
            // Category rows
            .child(rows_col)
            // Optional footer
            .when(!footer_notes.is_empty() || sub_note.is_some(), |d| {
                d.child(
                    div()
                        .w_full()
                        .pt(px(6.))
                        .border_t_1()
                        .border_color(crate::theme::divider())
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .when(!footer_notes.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_size(px(ui::fs_caption()))
                                    .text_color(c(th.subtext))
                                    .child(footer_notes.join("  ·  ")),
                            )
                        })
                        .when_some(sub_note, |d, sn| {
                            d.child(
                                div()
                                    .text_size(px(ui::fs_caption()))
                                    .text_color(c(th.overlay0))
                                    .child(sn),
                            )
                        }),
                )
            });

        let anchor = if pop.anchor_bottom {
            gpui::Anchor::BottomRight
        } else {
            gpui::Anchor::TopLeft
        };
        div()
            .id("ag-ctx-pop-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.agent_hub.ctx_popover = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.agent_hub.ctx_popover = None;
                    cx.notify();
                }),
            )
            .child(
                gpui::deferred(
                    gpui::anchored()
                        .anchor(anchor)
                        .position(pop.pos)
                        .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                        .child(crate::chrome::pop_in("ag-ctx-pop-anim", card)),
                )
                .with_priority(4),
            )
            .into_any_element()
    }

    fn render_agent_filter_popover(
        &mut self,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let th = cur();
        let live = self.collect_running_agent_rows(cx);
        let (total, counts) = self.agent_filter_summary_from(&live);
        let cur_sel = self.agent_hub.filter.clone();

        let mut list = div()
            .id("ag-af-scroll")
            .max_h(px(320.))
            .overflow_y_scroll()
            .flex()
            .flex_col();
        list = list.child(
            ui::menu_item(
                "ag-af-all",
                Some(if cur_sel == "all" {
                    IconName::Check
                } else {
                    IconName::Layers
                }),
                t("ag.filter_all"),
                true,
                false,
            )
            .when(cur_sel == "all", |d| d.font_weight(FontWeight::SEMIBOLD))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(ui::fs_caption()))
                    .text_color(c(th.overlay0))
                    .child(total.to_string()),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.agent_hub.filter = "all".into();
                this.agent_hub.agent_menu = false;
                this.agent_hub.selected_session_idx = 0;
                this.agent_hub.kbd_active = false;
                this.agent_hub.invalidate_layout();
                this.agent_hub.scroll_to_top_reset();
                cx.notify();
            })),
        );
        if !counts.is_empty() {
            list = list.child(ui::menu_sep());
            for (idx, (agent_id, count)) in counts.into_iter().enumerate() {
                let active = cur_sel == agent_id;
                let id_clone = agent_id.clone();
                let mut item = ui::menu_item(
                    ("ag-af-item", idx),
                    if active { Some(IconName::Check) } else { None },
                    agent::display_name(&agent_id).to_string(),
                    true,
                    false,
                )
                .when(active, |d| d.font_weight(FontWeight::SEMIBOLD))
                .child(crate::file_icon::agent_color_icon(&agent_id, ui::IC_SM))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(ui::fs_caption()))
                        .text_color(c(th.overlay0))
                        .child(count.to_string()),
                );
                item = item.on_click(cx.listener(move |this, _, _, cx| {
                    this.agent_hub.filter = id_clone.clone();
                    this.agent_hub.agent_menu = false;
                    this.agent_hub.selected_session_idx = 0;
                    this.agent_hub.kbd_active = false;
                    this.agent_hub.invalidate_layout();
                    this.agent_hub.scroll_to_top_reset();
                    cx.notify();
                }));
                list = list.child(item);
            }
        }

        let menu = ui::popover()
            .id("ag-af-menu")
            .occlude()
            .w(px(230.))
            .p(px(ui::SP_1))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(list);

        div()
            .id("ag-af-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.agent_hub.agent_menu = false;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.agent_hub.agent_menu = false;
                    cx.notify();
                }),
            )
            .child(
                gpui::deferred(
                    gpui::anchored()
                        .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                        .position(pos)
                        .child(crate::chrome::pop_in("ag-af-pop", menu)),
                )
                .with_priority(4),
            )
            .into_any_element()
    }

    fn render_agent_context_menu(
        &mut self,
        target: AgentMenuTarget,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_remote = self.active_context.is_remote();
        let mut menu = ui::popover()
            .id("ag-ctx-menu")
            .occlude()
            .w(px(230.))
            .p(px(ui::SP_1))
            .flex()
            .flex_col()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation());
        match target {
            AgentMenuTarget::History(meta) => {
                let is_archived = !is_remote && self.is_meta_archived(&meta);
                let (m1, m2, m3, m4, m5, m6, m7, m8, m9) = (
                    meta.clone(),
                    meta.clone(),
                    meta.clone(),
                    meta.clone(),
                    meta.clone(),
                    meta.clone(),
                    meta.clone(),
                    meta.clone(),
                    meta.clone(),
                );
                menu = menu
                    .child(
                        ui::menu_item("ag-m-res", Some(IconName::Play), t("ag.resume"), true, false)
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.agent_hub.menu = None;
                                this.resume_history_session(&m1, false, w, cx);
                            })),
                    )
                    .when(!is_remote, |d| {
                        d.child(
                            ui::menu_item(
                                "ag-m-wt",
                                Some(IconName::FolderGit),
                                t("ag.resume_worktree"),
                                true,
                                false,
                            )
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.agent_hub.menu = None;
                                this.resume_history_session(&m2, true, w, cx);
                            })),
                        )
                        .child(
                            ui::menu_item(
                                "ag-m-ctx",
                                Some(IconName::Gauge),
                                t("ag.ctx_view"),
                                true,
                                false,
                            )
                            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                                this.agent_hub.menu = None;
                                this.open_context_popover_for_meta(&m7, ev.position(), cx);
                            })),
                        )
                        .child(
                            ui::menu_item(
                                "ag-m-arch",
                                Some(if is_archived {
                                    IconName::RotateCcw
                                } else {
                                    IconName::Archive
                                }),
                                if is_archived {
                                    t("ag.unarchive")
                                } else {
                                    t("ag.archive")
                                },
                                true,
                                false,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.agent_hub.menu = None;
                                this.toggle_archive_session(&m6, cx);
                            })),
                        )
                    })
                    .child(ui::menu_sep())
                    .child(
                        ui::menu_item("ag-m-cid", Some(IconName::Copy), t("ag.copy_id"), true, false)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.agent_hub.menu = None;
                                cx.write_to_clipboard(ClipboardItem::new_string(m3.id.clone()));
                                this.toast_kind(ToastKind::Success, t("ag.copied_id"), cx);
                            })),
                    )
                    .when(m4.cwd.is_some(), |d| {
                        d.child(
                            ui::menu_item(
                                "ag-m-dir",
                                Some(IconName::SquareTerminal),
                                t("ag.open_dir"),
                                true,
                                false,
                            )
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.agent_hub.menu = None;
                                let spec = this
                                    .active_context
                                    .remote()
                                    .map(|rc| Spec::Ssh(rc.ssh_target()))
                                    .unwrap_or(Spec::Local);
                                let pane = this.open_pane_with(
                                    spec,
                                    PaneInit {
                                        cwd: m4.cwd.clone(),
                                        ..Default::default()
                                    },
                                    w,
                                    cx,
                                );
                                if this.active_context.is_remote() {
                                    if let Some(dir) = m4.cwd.as_deref() {
                                        let sh = this
                                            .active_context
                                            .remote()
                                            .and_then(|rc| rc.capabilities.as_ref())
                                            .and_then(|c| c.default_shell.as_deref());
                                        if let Some(cmd) = crate::sidebar::cd_command(dir, sh) {
                                            pane.update(cx, |v, cx| v.queue_cd(cmd, cx));
                                        }
                                    }
                                }
                                this.tool = Tool::Hosts;
                                let fh = pane.read(cx).focus.clone();
                                this.tabs.push(Tab {
                                    layout: Node::Leaf(pane.clone()),
                                    focused: pane,
                                    name: None,
                                    task: None,
                                    zoomed: None,
                                    context_peer: this.active_context.peer_id().map(String::from),
                                });
                                this.active = this.tabs.len() - 1;
                                w.focus(&fh, cx);
                                cx.notify();
                            })),
                        )
                    })
                    .when(!is_remote, |d| {
                        d.child(
                            ui::menu_item(
                                "ag-m-rev",
                                Some(IconName::FolderOpen),
                                t("ag.reveal_file"),
                                true,
                                false,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.agent_hub.menu = None;
                                reveal_in_file_manager(&m5.path);
                                cx.notify();
                            })),
                        )
                        .child(
                            ui::menu_item(
                                "ag-m-batch",
                                Some(IconName::ListChecks),
                                t("ag.batch_select"),
                                true,
                                false,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.enter_agent_select_mode(
                                    Some(archive_key(&m8.agent, &m8.id)),
                                    cx,
                                );
                            })),
                        )
                        .child(ui::menu_sep())
                        .child(
                            ui::menu_item(
                                "ag-m-del",
                                Some(IconName::Trash),
                                t("ag.delete_session"),
                                true,
                                true,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.agent_hub.menu = None;
                                this.open_delete_sessions_dialog(
                                    vec![archive_key(&m9.agent, &m9.id)],
                                    cx,
                                );
                            })),
                        )
                    });
            }
            AgentMenuTarget::Running {
                pane,
                tab,
                has_worktree,
                session_id,
            } => {
                let (p1, p2, p3) = (pane.clone(), pane.clone(), pane.clone());
                menu = menu
                    .child(
                        ui::menu_item(
                            "ag-m-int",
                            Some(IconName::CircleStop),
                            t("ag.interrupt"),
                            true,
                            false,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.agent_hub.menu = None;
                            if let Some(s) = p1.read(cx).session.clone() {
                                s.write(b"\x1b".to_vec());
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        ui::menu_item(
                            "ag-m-rctx",
                            Some(IconName::Gauge),
                            t("ag.ctx_view"),
                            true,
                            false,
                        )
                        .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                            this.agent_hub.menu = None;
                            this.open_context_popover_for_running_pane(&p3, ev.position(), cx);
                        })),
                    )
                    .when_some(session_id, |d, sid| {
                        d.child(
                            ui::menu_item(
                                "ag-m-rcid",
                                Some(IconName::Copy),
                                t("ag.copy_id"),
                                true,
                                false,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.agent_hub.menu = None;
                                cx.write_to_clipboard(ClipboardItem::new_string(sid.clone()));
                                this.toast_kind(ToastKind::Success, t("ag.copied_id"), cx);
                            })),
                        )
                    })
                    .when(has_worktree, |d| {
                        d.child(
                            ui::menu_item(
                                "ag-m-fin",
                                Some(IconName::CheckCheck),
                                t("ag.finish_task"),
                                true,
                                false,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.agent_hub.menu = None;
                                this.open_finish_task_dialog(tab, cx);
                            })),
                        )
                    })
                    .child(ui::menu_sep())
                    .child(
                        ui::menu_item(
                            "ag-m-cls",
                            Some(IconName::Trash),
                            t("ag.close_pane"),
                            true,
                            true,
                        )
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.agent_hub.menu = None;
                            this.close_pane_entity(&p2, w, cx);
                        })),
                    );
            }
            AgentMenuTarget::Project {
                name,
                cwd,
                collapsed,
            } => {
                let has_dir = !cwd.trim().is_empty();
                let dir_new = has_dir.then(|| cwd.clone());
                let dir_term = cwd.clone();
                let dir_rev = cwd.clone();
                let dir_rem = cwd.clone();
                let name_tog = name.clone();
                let in_recent = has_dir
                    && config::get()
                        .agents
                        .recent_projects
                        .iter()
                        .any(|d| d.trim() == cwd.trim());
                menu = menu
                    .child(
                        ui::menu_item(
                            "ag-mp-new",
                            Some(IconName::Plus),
                            t("ag.start_in_project"),
                            true,
                            false,
                        )
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.agent_hub.menu = None;
                            this.open_new_task_dialog_in(dir_new.clone(), w, cx);
                        })),
                    )
                    .when(has_dir, |d| {
                        d.child(
                            ui::menu_item(
                                "ag-mp-term",
                                Some(IconName::SquareTerminal),
                                t("ag.open_dir"),
                                true,
                                false,
                            )
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.agent_hub.menu = None;
                                let spec = this
                                    .active_context
                                    .remote()
                                    .map(|rc| Spec::Ssh(rc.ssh_target()))
                                    .unwrap_or(Spec::Local);
                                let pane = this.open_pane_with(
                                    spec,
                                    PaneInit {
                                        cwd: Some(dir_term.clone()),
                                        ..Default::default()
                                    },
                                    w,
                                    cx,
                                );
                                if let Some(sh) = this
                                    .active_context
                                    .remote()
                                    .and_then(|rc| rc.capabilities.as_ref())
                                    .and_then(|c| c.default_shell.as_deref())
                                {
                                    if let Some(cmd) = crate::sidebar::cd_command(&dir_term, Some(sh))
                                    {
                                        pane.update(cx, |v, cx| v.queue_cd(cmd, cx));
                                    }
                                } else if this.active_context.is_remote() {
                                    if let Some(cmd) = crate::sidebar::cd_command(&dir_term, None) {
                                        pane.update(cx, |v, cx| v.queue_cd(cmd, cx));
                                    }
                                }
                                this.tool = Tool::Hosts;
                                let fh = pane.read(cx).focus.clone();
                                this.tabs.push(Tab {
                                    layout: Node::Leaf(pane.clone()),
                                    focused: pane,
                                    name: None,
                                    task: None,
                                    zoomed: None,
                                    context_peer: this.active_context.peer_id().map(String::from),
                                });
                                this.active = this.tabs.len() - 1;
                                w.focus(&fh, cx);
                                cx.notify();
                            })),
                        )
                        .when(!is_remote, |d| {
                            d.child(
                                ui::menu_item(
                                    "ag-mp-rev",
                                    Some(IconName::FolderOpen),
                                    t("ag.reveal_file"),
                                    true,
                                    false,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.agent_hub.menu = None;
                                    reveal_in_file_manager(Path::new(&dir_rev));
                                    cx.notify();
                                })),
                            )
                        })
                    })
                    .child(ui::menu_sep())
                    .child(
                        ui::menu_item(
                            "ag-mp-tog",
                            Some(if collapsed {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            }),
                            if collapsed {
                                t("ag.expand_sessions")
                            } else {
                                t("ag.collapse_sessions")
                            },
                            true,
                            false,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.agent_hub.menu = None;
                            if !this.agent_hub.collapsed_projects.remove(&name_tog) {
                                this.agent_hub.collapsed_projects.insert(name_tog.clone());
                            }
                            this.agent_hub.invalidate_layout();
                            cx.notify();
                        })),
                    )
                    .when(in_recent, |d| {
                        d.child(
                            ui::menu_item(
                                "ag-mp-rem",
                                Some(IconName::Trash),
                                t("ag.remove_recent_proj"),
                                true,
                                true,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.agent_hub.menu = None;
                                let target_dir = dir_rem.trim().to_string();
                                let _ = config::update(|s| {
                                    s.agents
                                        .recent_projects
                                        .retain(|p| p.trim() != target_dir);
                                });
                                this.agent_hub.invalidate_layout();
                                cx.notify();
                            })),
                        )
                    });
            }
        }

        div()
            .id("ag-ctx-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.agent_hub.menu = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.agent_hub.menu = None;
                    cx.notify();
                }),
            )
            .child(
                gpui::deferred(
                    gpui::anchored()
                        .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                        .position(pos)
                        .child(crate::chrome::pop_in("ag-ctx-pop", menu)),
                )
                .with_priority(4),
            )
            .into_any_element()
    }

    fn render_new_task_modal(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let is_remote = self.active_context.is_remote();
        let cur_repo_val = self
            .agent_hub
            .new_task
            .as_ref()
            .unwrap()
            .repo_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if let Some(d) = self.agent_hub.new_task.as_mut() {
            if d.cached_repo_dir != cur_repo_val {
                let (is_git, branch) = if is_remote {
                    (false, None)
                } else {
                    inspect_repo_git_state(&cur_repo_val)
                };
                d.cached_repo_dir = cur_repo_val.clone();
                d.is_git_repo = is_git;
                d.git_branch = branch;
            }
        }

        let dlg = self.agent_hub.new_task.as_ref().unwrap();
        let repo_inp = dlg.repo_input.clone();
        let name_inp = dlg.name_input.clone();
        let base_inp = dlg.base_input.clone();
        let prompt_inp = dlg.prompt_input.clone();
        let is_git_repo = dlg.is_git_repo;
        let git_branch = dlg.git_branch.clone();
        let use_wt = dlg.use_worktree;
        let effective_wt = use_wt && is_git_repo;
        let companion = dlg.companion_shell;
        let multi_select = dlg.multi_select;
        let selected = dlg.selected_agents.clone();
        let choices = dlg.available_agents.clone();
        let err = dlg.error.clone();
        let fan_out = selected.len() > 1;
        let companion_allowed = !fan_out;
        let effective_companion = companion && companion_allowed;
        let cur_name_val = name_inp.read(cx).value().trim().to_string();

        let field_label = |s: &'static str| {
            div()
                .text_size(px(ui::fs_small()))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c(th.subtext))
                .child(s)
        };

        let single_input = |state: &Entity<InputState>| {
            gpui::Styled::h(ui::text_field(state, false), px(ui::H_DEFAULT))
        };

        // Recent project quick-picks: lighter visual weight + folder icon so they stay clearly
        // subordinate to the primary Agent selector below.
        let recent_dirs = self.recent_project_dirs();
        let has_recent = !recent_dirs.is_empty();
        let mut recent_row = div().flex().flex_wrap().items_center().gap(px(6.));
        for (ri, (rname, rpath)) in recent_dirs.into_iter().take(4).enumerate() {
            let active = cur_repo_val == rpath;
            let ri_inp = repo_inp.clone();
            let rp_c = rpath.clone();
            recent_row = recent_row.child(
                div()
                    .id(("ag-nt-proj", ri))
                    .h(px(22.))
                    .px(px(9.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .text_size(px(ui::fs_small()))
                    .bg(if active {
                        crate::theme::selected_bg()
                    } else {
                        crate::theme::sub_bg()
                    })
                    .text_color(if active { c(th.accent) } else { c(th.subtext) })
                    .when(active, |d| d.font_weight(FontWeight::MEDIUM))
                    .hover(move |s| {
                        s.bg(if active {
                            crate::theme::selected_bg()
                        } else {
                            crate::theme::hover_bg()
                        })
                        .text_color(if active {
                            c(cur().accent)
                        } else {
                            c(cur().text)
                        })
                    })
                    .tooltip(ui::tip(abbreviate_home(&rpath)))
                    .child(icon(
                        IconName::Folder,
                        11.,
                        if active { c(th.accent) } else { c(th.overlay1) },
                    ))
                    .child(rname)
                    .on_click(cx.listener(move |this, _, w, cx| {
                        let rp2 = rp_c.clone();
                        ri_inp.update(cx, |inp, cx| inp.set_value(rp2, w, cx));
                        if let Some(d) = this.agent_hub.new_task.as_mut() {
                            let (is_git, branch) = inspect_repo_git_state(&rp_c);
                            d.cached_repo_dir = rp_c.trim().to_string();
                            d.is_git_repo = is_git;
                            d.git_branch = branch;
                            if !is_git {
                                d.use_worktree = false;
                            }
                        }
                        cx.notify();
                    })),
            );
        }

        // Primary Agent selector cards (pinned/favorite CLIs) + "More" picker for the rest.
        let pinned_clis = config::get().agents.pinned_clis.clone();
        let more_open = dlg.more_agents_open;
        let (primary_choices, more_choices) =
            partition_agent_choices(&choices, &pinned_clis, &selected);
        let more_selected_count = more_choices
            .iter()
            .filter(|(id, _, _)| selected.iter().any(|s| s == id))
            .count();

        let mut agent_chips = div().flex().flex_wrap().items_center().gap(px(ui::SP_2));
        for (i, (id, label, _)) in primary_choices.iter().enumerate() {
            let on = selected.iter().any(|x| x == id);
            let id_c = id.clone();
            agent_chips = agent_chips.child(
                div()
                    .id(("ag-nt-ag", i))
                    .h(px(34.))
                    .px(px(11.))
                    .rounded(px(ui::R_SUB))
                    .border_1()
                    .border_color(if on {
                        crate::theme::active_border()
                    } else {
                        gpui::transparent_black()
                    })
                    .bg(if on {
                        crate::theme::accent_bg()
                    } else {
                        crate::theme::sub_bg()
                    })
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .text_size(px(ui::fs_body()))
                    .text_color(if on { c(th.text) } else { c(th.subtext) })
                    .when(on, |d| d.font_weight(FontWeight::MEDIUM))
                    .hover(move |s| {
                        let cur_th = cur();
                        s.bg(if on {
                            c(cur_th.accent).opacity(0.18)
                        } else {
                            crate::theme::hover_bg()
                        })
                        .border_color(if on {
                            crate::theme::active_border()
                        } else {
                            crate::theme::control_border()
                        })
                        .text_color(c(cur_th.text))
                    })
                    .child(crate::file_icon::agent_color_icon(id, 15.))
                    .child(label.clone())
                    .when(multi_select, |d| {
                        d.child(
                            div()
                                .size(px(14.))
                                .rounded(px(ui::R_SM))
                                .border_1()
                                .border_color(if on {
                                    c(th.accent)
                                } else {
                                    crate::theme::control_border()
                                })
                                .bg(if on {
                                    c(th.accent)
                                } else {
                                    gpui::transparent_black()
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(on, |b| {
                                    b.child(icon(IconName::Check, 10., crate::theme::on_accent()))
                                }),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.agent_hub.new_task.as_mut() {
                            apply_agent_chip_click(&mut d.selected_agents, &id_c, d.multi_select);
                        }
                        cx.notify();
                    })),
            );
        }
        if !more_choices.is_empty() {
            let more_label = tf(
                "ag.task_more_clis",
                &[("n", &more_choices.len().to_string())],
            );
            let more_active = more_open || more_selected_count > 0;
            agent_chips = agent_chips.child(
                div()
                    .id("ag-nt-more-btn")
                    .h(px(34.))
                    .px(px(10.))
                    .rounded(px(ui::R_SUB))
                    .border_1()
                    .border_color(if more_active {
                        crate::theme::active_border()
                    } else {
                        gpui::transparent_black()
                    })
                    .bg(if more_open {
                        crate::theme::selected_bg()
                    } else {
                        crate::theme::sub_bg()
                    })
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .text_size(px(ui::fs_small()))
                    .text_color(if more_active {
                        c(th.accent)
                    } else {
                        c(th.subtext)
                    })
                    .hover(|s| {
                        s.bg(crate::theme::hover_bg())
                            .border_color(crate::theme::control_border())
                            .text_color(c(cur().text))
                    })
                    .child(more_label)
                    .child(icon(
                        if more_open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        },
                        12.,
                        if more_active {
                            c(th.accent)
                        } else {
                            c(th.overlay1)
                        },
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(d) = this.agent_hub.new_task.as_mut() {
                            d.more_agents_open = !d.more_agents_open;
                        }
                        cx.notify();
                    })),
            );
        }

        let more_panel: Option<AnyElement> = (more_open && !more_choices.is_empty()).then(|| {
            let mut list = div()
                .id("ag-nt-more-list")
                .max_h(px(184.))
                .overflow_y_scroll()
                .flex()
                .flex_col();
            for (mi, (id, label, cmd)) in more_choices.iter().enumerate() {
                let on = selected.iter().any(|x| x == id);
                let id_c = id.clone();
                list = list.child(
                    div()
                        .id(("ag-nt-more-item", mi))
                        .px(px(10.))
                        .py(px(7.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .when(mi > 0, |d| {
                            d.border_t_1().border_color(crate::theme::divider())
                        })
                        .bg(if on {
                            crate::theme::selected_bg()
                        } else {
                            gpui::transparent_black()
                        })
                        .hover(move |s| {
                            s.bg(if on {
                                crate::theme::selected_bg()
                            } else {
                                crate::theme::hover_bg()
                            })
                        })
                        .child(crate::file_icon::agent_color_icon(id, 15.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(ui::fs_body()))
                                        .text_color(if on { c(th.accent) } else { c(th.text) })
                                        .when(on, |d| d.font_weight(FontWeight::MEDIUM))
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(label.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(ui::fs_caption()))
                                        .font_family(ui::mono_family())
                                        .text_color(c(th.overlay1))
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(cmd.clone()),
                                ),
                        )
                        .when(on, |d| d.child(icon(IconName::Check, 13., c(th.accent))))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.agent_hub.new_task.as_mut() {
                                apply_agent_chip_click(
                                    &mut d.selected_agents,
                                    &id_c,
                                    d.multi_select,
                                );
                                if !d.multi_select {
                                    d.more_agents_open = false;
                                }
                            }
                            cx.notify();
                        })),
                );
            }
            div()
                .mt(px(4.))
                .rounded(px(ui::R_SUB))
                .bg(crate::theme::sub_bg())
                .border_1()
                .border_color(crate::theme::divider())
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(list)
                .child(
                    div()
                        .id("ag-nt-manage-pinned")
                        .px(px(10.))
                        .py(px(6.))
                        .border_t_1()
                        .border_color(crate::theme::divider())
                        .flex()
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .hover(|s| s.bg(crate::theme::hover_bg()))
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.accent))
                                .child(t("ag.manage_pinned_clis")),
                        )
                        .child(icon(IconName::Settings, 12., c(th.accent)))
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.agent_hub.new_task = None;
                            this.open_settings(Cat::Agents, w, cx);
                        })),
                )
                .into_any_element()
        });

        let wt_subtitle: String = if !is_git_repo {
            t("ag.task_worktree_not_git").to_string()
        } else if effective_wt {
            if let Some(preview) = worktree_branch_preview(&cur_name_val, fan_out) {
                tf("ag.task_worktree_preview", &[("b", &preview)])
            } else {
                t("ag.task_worktree_desc").to_string()
            }
        } else {
            t("ag.task_worktree_desc").to_string()
        };

        let companion_subtitle = if companion_allowed {
            t("ag.task_companion_desc")
        } else {
            t("ag.task_companion_fanout")
        };

        let browse_btn = div()
            .id("ag-nt-browse")
            .h(px(ui::H_DEFAULT))
            .px(px(ui::SP_3))
            .rounded(px(ui::R_SUB))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .flex_shrink_0()
            .whitespace_nowrap()
            .bg(crate::theme::sub_bg())
            .border_1()
            .border_color(crate::theme::divider())
            .text_size(px(ui::fs_body()))
            .font_weight(FontWeight::MEDIUM)
            .text_color(c(th.text))
            .cursor_pointer()
            .hover(|s| {
                s.bg(crate::theme::hover_bg())
                    .border_color(crate::theme::control_border())
            })
            .child(icon(IconName::FolderOpen, ui::IC_SM, c(th.subtext)))
            .child(t("ag.browse_dir"))
            .on_click(cx.listener(|this, _, w, cx| {
                this.pick_directory_for_new_task(w, cx);
            }));

        let options_card = div()
            .rounded(px(ui::R_LG))
            .bg(crate::theme::sub_bg())
            .border_1()
            .border_color(crate::theme::divider())
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .when(!is_git_repo, |d| d.opacity(0.62))
                    .child(
                        div()
                            .px(px(ui::SP_3))
                            .py(px(10.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(ui::SP_3))
                            .child(
                                div()
                                    .id("ag-nt-wt-label")
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .when(is_git_repo, |d| {
                                        d.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(d) = this.agent_hub.new_task.as_mut() {
                                                if d.is_git_repo {
                                                    d.use_worktree = !d.use_worktree;
                                                }
                                            }
                                            cx.notify();
                                        }))
                                    })
                                    .child(
                                        div()
                                            .text_size(px(ui::fs_body()))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if is_git_repo {
                                                c(th.text)
                                            } else {
                                                c(th.subtext)
                                            })
                                            .child(t("ag.task_worktree")),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(ui::fs_small()))
                                            .text_color(if effective_wt {
                                                c(th.subtext)
                                            } else {
                                                c(th.overlay0)
                                            })
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(wt_subtitle),
                                    ),
                            )
                            .child(
                                Switch::new("ag-nt-wt")
                                    .small()
                                    .checked(effective_wt)
                                    .disabled(!is_git_repo)
                                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                                        if let Some(d) = this.agent_hub.new_task.as_mut() {
                                            if d.is_git_repo {
                                                d.use_worktree = *on;
                                            }
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when(effective_wt, |d| {
                        d.child(
                            div()
                                .px(px(ui::SP_3))
                                .pb(px(10.))
                                .pt(px(2.))
                                .flex()
                                .items_center()
                                .gap(px(ui::SP_3))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(ui::fs_small()))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(c(th.subtext))
                                        .child(t("ag.task_base")),
                                )
                                .child(div().flex_1().min_w_0().child(single_input(&base_inp))),
                        )
                    }),
            )
            .child(div().h(px(1.)).w_full().bg(crate::theme::divider()))
            .child(
                div()
                    .px(px(ui::SP_3))
                    .py(px(10.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(ui::SP_3))
                    .when(!companion_allowed, |d| d.opacity(0.62))
                    .child(
                        div()
                            .id("ag-nt-comp-label")
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .when(companion_allowed, |d| {
                                d.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(d) = this.agent_hub.new_task.as_mut() {
                                        if d.selected_agents.len() <= 1 {
                                            d.companion_shell = !d.companion_shell;
                                        }
                                    }
                                    cx.notify();
                                }))
                            })
                            .child(
                                div()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if companion_allowed {
                                        c(th.text)
                                    } else {
                                        c(th.subtext)
                                    })
                                    .child(t("ag.task_companion")),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay0))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(companion_subtitle),
                            ),
                    )
                    .child(
                        Switch::new("ag-nt-comp")
                            .small()
                            .checked(effective_companion)
                            .disabled(!companion_allowed)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                if let Some(d) = this.agent_hub.new_task.as_mut() {
                                    if d.selected_agents.len() <= 1 {
                                        d.companion_shell = *on;
                                    }
                                }
                                cx.notify();
                            })),
                    ),
            );

        let submit_binding = if cfg!(target_os = "macos") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        };
        let footer_summary =
            new_task_footer_summary(&selected, &choices, effective_wt, effective_companion);
        let footer_left = div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .items_center()
            .gap(px(ui::SP_2))
            .child(div().flex_shrink_0().child(ui::kbd(submit_binding)))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(footer_summary),
            )
            .into_any_element();

        let create_label: SharedString = if fan_out {
            tf(
                "ag.task_create_multi",
                &[("n", &selected.len().to_string())],
            )
            .into()
        } else {
            t("ag.task_create").into()
        };

        let close_btn = ui::icon_button("ag-nt-x", IconName::X, ui::IconBtn::Md, t("ui.cancel"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.agent_hub.new_task = None;
                cx.notify();
            }))
            .into_any_element();

        ui::modal(
            ui::card(540.)
                .child(ui::dialog_header(
                    Some(IconName::Workflow),
                    c(th.accent),
                    t("ag.task_title"),
                    None,
                    Some(close_btn),
                ))
                .child(
                    div()
                        .id("ag-nt-form")
                        .p(px(ui::SP_5))
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(ui::SP_4))
                        // 1. Project directory + Git branch badge + recent shortcuts
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(ui::SP_2))
                                        .child(field_label(t("ag.task_repo")))
                                        .when_some(git_branch.filter(|_| is_git_repo), |d, br| {
                                            d.child(
                                                div()
                                                    .h(px(20.))
                                                    .max_w(px(190.))
                                                    .px(px(7.))
                                                    .rounded_full()
                                                    .bg(crate::theme::sub_bg())
                                                    .border_1()
                                                    .border_color(crate::theme::divider())
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.))
                                                    .child(icon(
                                                        IconName::GitBranch,
                                                        11.,
                                                        c(th.overlay1),
                                                    ))
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .text_ellipsis()
                                                            .whitespace_nowrap()
                                                            .text_size(px(ui::fs_caption()))
                                                            .text_color(c(th.subtext))
                                                            .child(br),
                                                    ),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(ui::SP_2))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .child(single_input(&repo_inp)),
                                        )
                                        .child(browse_btn),
                                )
                                .when(has_recent, |d| d.child(recent_row)),
                        )
                        // 2. Agent selector (visual focus with brand icons)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(ui::SP_2))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.))
                                                .child(field_label(t("ag.task_agents")))
                                                .when(multi_select && selected.len() > 1, |d| {
                                                    d.child(
                                                        div()
                                                            .h(px(18.))
                                                            .px(px(6.))
                                                            .rounded_full()
                                                            .bg(crate::theme::accent_bg())
                                                            .text_size(px(ui::fs_caption()))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(c(th.accent))
                                                            .flex()
                                                            .items_center()
                                                            .child(selected.len().to_string()),
                                                    )
                                                })
                                                .child(
                                                    ui::icon_button(
                                                        "ag-nt-rescan",
                                                        IconName::RefreshCw,
                                                        ui::IconBtn::Sm,
                                                        t("ag.rescan_clis_tip"),
                                                    )
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        let fresh = available_agent_choices(true);
                                                        let n = fresh.len();
                                                        if let Some(d) =
                                                            this.agent_hub.new_task.as_mut()
                                                        {
                                                            d.available_agents = fresh;
                                                            d.selected_agents.retain(|s| {
                                                                d.available_agents
                                                                    .iter()
                                                                    .any(|(id, _, _)| id == s)
                                                            });
                                                            if d.selected_agents.is_empty() {
                                                                if let Some((id, _, _)) =
                                                                    d.available_agents.first()
                                                                {
                                                                    d.selected_agents
                                                                        .push(id.clone());
                                                                }
                                                            }
                                                        }
                                                        this.toast(
                                                            tf(
                                                                "ag.rescan_done",
                                                                &[("n", &n.to_string())],
                                                            )
                                                            .into(),
                                                            cx,
                                                        );
                                                        cx.notify();
                                                    })),
                                                )
                                                .child(
                                                    ui::icon_button(
                                                        "ag-nt-cfg-clis",
                                                        IconName::Settings,
                                                        ui::IconBtn::Sm,
                                                        t("ag.manage_pinned_clis"),
                                                    )
                                                    .on_click(cx.listener(|this, _, w, cx| {
                                                        this.agent_hub.new_task = None;
                                                        this.open_settings(Cat::Agents, w, cx);
                                                    })),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id("ag-nt-multi-wrap")
                                                .flex()
                                                .items_center()
                                                .gap(px(ui::SP_2))
                                                .tooltip(ui::tip(t("ag.task_agents_multi_tip")))
                                                .child(
                                                    div()
                                                        .text_size(px(ui::fs_small()))
                                                        .text_color(c(th.subtext))
                                                        .child(t("ag.task_agents_multi")),
                                                )
                                                .child(
                                                    Switch::new("ag-nt-multi")
                                                        .small()
                                                        .checked(multi_select)
                                                        .on_click(cx.listener(
                                                            |this, on: &bool, _, cx| {
                                                                if let Some(d) =
                                                                    this.agent_hub.new_task.as_mut()
                                                                {
                                                                    set_agent_multi_select(
                                                                        &mut d.selected_agents,
                                                                        &mut d.multi_select,
                                                                        *on,
                                                                    );
                                                                }
                                                                cx.notify();
                                                            },
                                                        )),
                                                ),
                                        ),
                                )
                                .child(agent_chips)
                                .children(more_panel),
                        )
                        // 3. Multiline opening prompt (auto-grow 2..5 lines)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(field_label(t("ag.task_prompt")))
                                .child(
                                    Textarea::new(&prompt_inp)
                                        .w_full()
                                        .rounded(px(ui::R_SUB))
                                        .text_size(px(ui::fs_body())),
                                ),
                        )
                        // 4. Optional task name
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(field_label(t("ag.task_name")))
                                .child(single_input(&name_inp)),
                        )
                        // 5. Launch options grouped card (Git Worktree + Companion Shell)
                        .child(options_card)
                        .when_some(err, |d, e| d.child(ui::notice(ui::Notice::Error, e))),
                )
                .child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .px(px(ui::SP_5))
                        .py(px(ui::SP_3))
                        .bg(crate::theme::sub_bg())
                        .flex()
                        .items_center()
                        .gap(px(ui::SP_2))
                        .border_t_1()
                        .border_color(crate::theme::divider())
                        .child(footer_left)
                        .child(
                            ui::button("ag-nt-cancel", t("ui.cancel"), 3)
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.agent_hub.new_task = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            ui::button("ag-nt-ok", create_label, 1)
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .on_click(
                                    cx.listener(|this, _, w, cx| this.submit_new_task(w, cx)),
                                ),
                        ),
                ),
        )
        .into_any_element()
    }

    fn render_finish_task_modal(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let dlg = self.agent_hub.finish_task.clone().unwrap();
        let wt_str = dlg
            .task
            .worktree
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let br_str = dlg.task.branch.clone().unwrap_or_else(|| "-".into());
        let wt_for_diff = dlg.task.worktree.clone();

        let close_btn = ui::icon_button("ag-ft-x", IconName::X, ui::IconBtn::Md, t("ui.cancel"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.agent_hub.finish_task = None;
                cx.notify();
            }))
            .into_any_element();

        ui::modal(
            ui::card(520.)
                .child(ui::dialog_header(
                    Some(IconName::CheckCheck),
                    c(th.accent),
                    format!("{} · {}", t("ag.finish_title"), dlg.task.name),
                    None,
                    Some(close_btn),
                ))
                .child(
                    div()
                        .id("ag-ft-form")
                        .p(px(ui::SP_5))
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(ui::SP_3))
                        .child(ui::small(tf("ag.finish_branch", &[("b", &br_str)])))
                        .when(!wt_str.is_empty(), |d| {
                            d.child(ui::mono(tf("ag.finish_wt", &[("p", &wt_str)])))
                        })
                        .child(if dlg.dirty {
                            ui::notice(ui::Notice::Warn, t("ag.finish_dirty"))
                        } else {
                            ui::notice(ui::Notice::Info, t("ag.finish_clean"))
                        })
                        .when(!dlg.diff_stat.is_empty(), |d| {
                            d.child(
                                div()
                                    .p(px(ui::SP_2))
                                    .rounded(px(ui::R_MD))
                                    .bg(crate::theme::sub_bg())
                                    .max_h(px(120.))
                                    .id("ag-ft-diffstat")
                                    .overflow_y_scroll()
                                    .child(ui::mono(dlg.diff_stat.clone())),
                            )
                        })
                        .when(dlg.dirty, |d| {
                            d.child(
                                div()
                                    .id("ag-ft-force")
                                    .flex()
                                    .items_center()
                                    .gap(px(ui::SP_2))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(f) = this.agent_hub.finish_task.as_mut() {
                                            f.force = !f.force;
                                        }
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .size(px(16.))
                                            .rounded(px(ui::R_SM))
                                            .border_1()
                                            .border_color(if dlg.force {
                                                c(th.error)
                                            } else {
                                                crate::theme::divider()
                                            })
                                            .bg(if dlg.force {
                                                c(th.error)
                                            } else {
                                                gpui::transparent_black()
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .when(dlg.force, |el| {
                                                el.child(icon(
                                                    IconName::Check,
                                                    ui::IC_XS,
                                                    c(th.base),
                                                ))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(ui::fs_small()))
                                            .text_color(c(th.error))
                                            .child(t("ag.finish_force")),
                                    ),
                            )
                        })
                        .when_some(dlg.error, |d, e| d.child(ui::notice(ui::Notice::Error, e))),
                )
                .child(
                    ui::dialog_footer(
                        wt_for_diff.map(|wt| {
                            ui::button("ag-ft-diff", t("ag.finish_diff"), 0)
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.agent_hub.finish_task = None;
                                    let pane = this.open_pane_with(
                                        Spec::Local,
                                        PaneInit {
                                            cwd: Some(wt.display().to_string()),
                                            agent_workbench: true,
                                            ..Default::default()
                                        },
                                        w,
                                        cx,
                                    );
                                    pane.update(cx, |v, _| v.ws = Some(Tool::Agents));
                                    if let Some(tab) = this.tabs.get_mut(dlg.tab_idx) {
                                        let anchor = tab.focused.clone();
                                        tab.layout.split(&anchor, pane.clone(), Dir::Vertical);
                                        tab.zoomed = None;
                                        tab.focused = pane.clone();
                                    }
                                    send_when_shell_ready(pane, "git diff".into(), cx);
                                    cx.notify();
                                }))
                                .into_any_element()
                        }),
                        vec![],
                    )
                    .child(
                        ui::button("ag-ft-keep", t("ag.finish_close_only"), 0).on_click(
                            cx.listener(|this, _, w, cx| this.execute_finish_task(false, w, cx)),
                        ),
                    )
                    .child(if dlg.dirty && !dlg.force {
                        ui::button_disabled("ag-ft-rm", t("ag.finish_remove_wt"), 2)
                    } else {
                        ui::button("ag-ft-rm", t("ag.finish_remove_wt"), 2).on_click(
                            cx.listener(|this, _, w, cx| this.execute_finish_task(true, w, cx)),
                        )
                    }),
                ),
        )
        .into_any_element()
    }

    fn render_delete_sessions_modal(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        let dlg = self.agent_hub.delete_confirm.clone().unwrap();
        let running = dlg.running;
        let conv_n = dlg.conversation_count;
        let total_segs = dlg.targets.len();

        let close_btn = ui::icon_button("ag-del-x", IconName::X, ui::IconBtn::Md, t("ui.cancel"))
            .when(!running, |d| {
                d.on_click(cx.listener(|this, _, _, cx| {
                    this.agent_hub.delete_confirm = None;
                    cx.notify();
                }))
            })
            .into_any_element();

        let confirm_text = if conv_n <= 1 {
            t("ag.delete_confirm_single").to_string()
        } else {
            tf("ag.delete_confirm_multi", &[("n", &conv_n)])
        };

        let mut form = div()
            .id("ag-del-form")
            .p(px(ui::SP_5))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(ui::SP_3))
            .child(ui::notice(ui::Notice::Warn, confirm_text));

        if total_segs > conv_n {
            form = form.child(ui::notice(
                ui::Notice::Info,
                tf("ag.delete_chain_note", &[("m", &total_segs)]),
            ));
        }

        if !dlg.agent_counts.is_empty() {
            let mut badges = div().flex().flex_wrap().items_center().gap(px(ui::SP_1 + 2.));
            for (aid, cnt) in &dlg.agent_counts {
                badges = badges.child(
                    div()
                        .h(px(22.))
                        .px(px(ui::SP_2))
                        .rounded(px(ui::R_SM))
                        .bg(crate::theme::sub_bg())
                        .border_1()
                        .border_color(crate::theme::divider())
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(crate::file_icon::agent_color_icon(aid, 12.))
                        .child(
                            div()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.text))
                                .child(format!("{} · {}", agent::display_name(aid), cnt)),
                        ),
                );
            }
            form = form.child(badges);
        }

        if !dlg.display_titles.is_empty() {
            let preview_limit = 5usize;
            let mut list = div()
                .p(px(ui::SP_2 + 2.))
                .rounded(px(ui::R_MD))
                .bg(crate::theme::sub_bg())
                .border_1()
                .border_color(crate::theme::divider())
                .flex()
                .flex_col()
                .gap(px(4.));
            for title in dlg.display_titles.iter().take(preview_limit) {
                list = list.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.text))
                        .child(format!("• {title}")),
                );
            }
            if dlg.display_titles.len() > preview_limit {
                let rem = dlg.display_titles.len() - preview_limit;
                list = list.child(
                    div()
                        .text_size(px(ui::fs_caption()))
                        .text_color(c(th.subtext))
                        .child(tf("ag.delete_more_n", &[("n", &rem)])),
                );
            }
            form = form.child(list);
        }

        ui::modal(
            ui::card(460.)
                .child(ui::dialog_header(
                    Some(IconName::Trash),
                    c(th.error),
                    t("ag.delete_title"),
                    None,
                    Some(close_btn),
                ))
                .child(form)
                .child(
                    ui::dialog_footer(None, vec![])
                        .child(if running {
                            ui::button_disabled("ag-del-cancel", t("ui.cancel"), 0)
                        } else {
                            ui::button("ag-del-cancel", t("ui.cancel"), 0).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.agent_hub.delete_confirm = None;
                                    cx.notify();
                                }),
                            )
                        })
                        .child(if running {
                            ui::button_disabled("ag-del-confirm", t("ag.deleting"), 2)
                        } else {
                            ui::button("ag-del-confirm", t("ag.delete_exec"), 2).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.execute_delete_sessions(cx);
                                }),
                            )
                        }),
                ),
        )
        .into_any_element()
    }

    /// Lightweight count of agent/workbench panes for center footer (avoids screen text extraction).
    fn count_running_agent_panes(&self, cx: &App) -> usize {
        let mut count = 0usize;
        for tab in &self.tabs {
            let leaves = tab.layout.leaves();
            let tab_has_agent = leaves.iter().any(|p| is_agent_pane_view(p.read(cx)));
            for pane in leaves {
                let v = pane.read(cx);
                if is_agent_pane_view(v) || (!tab_has_agent && v.ws == Some(Tool::Agents)) {
                    count += 1;
                }
            }
        }
        count
    }

    /// Bottom bar inside the center editor card when `self.tool == Tool::Agents`.
    pub(crate) fn agent_center_bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let th = cur();
        self.refresh_focused_pane_tasks(false, cx);
        self.ensure_pane_tasks_poller(cx);
        let (att_count, att_urgent) = attention::summary_and_sync_badge(self, cx);
        let run_count = self.count_running_agent_panes(cx);

        struct BarTelemetry {
            agent_id: Option<String>,
            focus_label: String,
            focus_working: bool,
            cwd_raw: String,
            cwd_short: String,
            branch_label: String,
            ctx_info: Option<ResolvedContext>,
            model_short: Option<String>,
            quota_pct: Option<(String, u8, String)>, // (window_label, left_pct, tooltip)
            local_5h_label: Option<String>,
            speed_tps: Option<f32>,
            working_secs: Option<u64>,
            task_count: usize,
            has_wt_tab: bool,
            active_tab_idx: usize,
        }

        let bar = self
            .tabs
            .get(self.active)
            .filter(|t| Self::tab_module(t, cx) == Tool::Agents)
            .map(|tab| {
                let primary_pane = Self::primary_agent_pane(tab, cx);
                let v = primary_pane.read(cx);
                let pane_id = v.pane_id.clone();
                let cwd_raw = v
                    .shell_cwd()
                    .or_else(|| {
                        tab.task
                            .as_ref()
                            .map(|t| t.repo.display().to_string())
                            .filter(|s| !s.is_empty())
                    })
                    .or_else(|| v.initial_cwd.clone())
                    .unwrap_or_default();
                let cwd_short = if cwd_raw.is_empty() {
                    String::new()
                } else {
                    abbreviate_home(&cwd_raw)
                };
                let task_count = self
                    .agent_hub
                    .pane_tasks
                    .get(&pane_id)
                    .map(|s| s.tasks.len())
                    .unwrap_or(0);
                let ag_lbl = v.agent_label();
                let focus_state = ag_lbl.as_ref().map(|(_, st)| *st);
                let working = focus_state == Some(AgentState::Working);
                let ag = ag_lbl
                    .map(|(n, st)| format!("{n} · {}", st.label()))
                    .unwrap_or_default();
                let br = tab
                    .task
                    .as_ref()
                    .and_then(|tk| {
                        let b = tk.branch.as_deref()?;
                        Some(if tk.worktree.is_some() {
                            format!("{b} [worktree]")
                        } else {
                            b.to_string()
                        })
                    })
                    .or_else(|| {
                        v.shell_cwd()
                            .as_deref()
                            .map(Path::new)
                            .and_then(worktree::fast_git_branch)
                    })
                    .unwrap_or_default();
                let bound_meta = v
                    .agent_session_id
                    .as_deref()
                    .and_then(|sid| self.find_session_meta(sid));
                let aid = bound_meta
                    .as_ref()
                    .map(|m| m.agent.clone())
                    .or_else(|| v.resolved_agent_id().map(|a| agent::normalize_id(&a)));
                let screen_txt = v
                    .session
                    .as_ref()
                    .map(|s| s.screen_text())
                    .unwrap_or_default();
                let screen_ctx = (!screen_txt.is_empty())
                    .then(|| agent::screen_context_usage(&screen_txt))
                    .flatten();
                let ctx_info = resolve_context(bound_meta.as_ref(), screen_ctx.as_ref());

                let model_raw =
                    resolve_pane_model_raw(aid.as_deref(), bound_meta.as_ref(), v, &screen_txt);
                let model_short = model_raw
                    .as_deref()
                    .map(agent_history::format_model_short)
                    .filter(|s| !s.is_empty());

                let billing = if bound_meta.as_ref().and_then(|m| m.quota.as_ref()).is_some() {
                    BillingMode::Subscription
                } else {
                    aid.as_deref()
                        .map(agent_history::detect_billing_mode)
                        .unwrap_or(BillingMode::Unknown)
                };

                let now_secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let resolved_quota = if billing == BillingMode::Api {
                    None
                } else {
                    bound_meta
                        .as_ref()
                        .and_then(|m| m.quota.clone())
                        .or_else(|| {
                            aid.as_deref()
                                .and_then(|a| self.agent_hub.live_quota.get(a))
                                .map(|lq| {
                                    agent_history::select_antigravity_quota_for_model(
                                        lq,
                                        model_raw.as_deref(),
                                    )
                                })
                        })
                };

                let quota_pct = if billing == BillingMode::Api {
                    None
                } else if let Some(q) = resolved_quota {
                    let left_pct = 100u8.saturating_sub(q.primary.used_pct.min(100));
                    let mut tip_parts = vec![format!(
                        "{} {}",
                        q.primary.label,
                        tf("ag.quota_left", &[("p", &left_pct)])
                    )];
                    if let Some(rt) = q
                        .primary
                        .resets_at
                        .and_then(|ts| format_reset_countdown(ts, now_secs))
                    {
                        tip_parts.push(rt);
                    }
                    if let Some(ref sec) = q.secondary {
                        let sec_left = 100u8.saturating_sub(sec.used_pct.min(100));
                        tip_parts.push(format!(
                            "{} {}",
                            sec.label,
                            tf("ag.quota_left", &[("p", &sec_left)])
                        ));
                    }
                    tip_parts.push(t("ag.quota_view").to_string());
                    Some((q.primary.label, left_pct, tip_parts.join(" · ")))
                } else if let Some(sq) = (!screen_txt.is_empty())
                    .then(|| agent::screen_quota_usage(&screen_txt))
                    .flatten()
                {
                    let left_pct = 100u8.saturating_sub(sq.used_pct.min(100));
                    let tip = format!(
                        "{} {} · {}",
                        sq.label,
                        tf("ag.quota_left", &[("p", &left_pct)]),
                        t("ag.quota_view")
                    );
                    Some((sq.label, left_pct, tip))
                } else {
                    None
                };

                let local_5h_label = if billing == BillingMode::Subscription && quota_pct.is_none()
                {
                    aid.as_deref()
                        .and_then(|a| self.agent_hub.local_usage.get(a))
                        .filter(|u| u.win_5h.total_tokens() > 0)
                        .map(|u| format!("5h {}", agent::format_tokens(u.win_5h.total_tokens())))
                } else {
                    None
                };

                let speed_tps = bound_meta.as_ref().and_then(|m| m.speed_tps());
                let working_secs = working.then(|| v.agent_state_since.elapsed().as_secs());

                let wt = tab.task.as_ref().and_then(|t| t.worktree.as_ref()).is_some();
                BarTelemetry {
                    agent_id: aid,
                    focus_label: ag,
                    focus_working: working,
                    cwd_raw,
                    cwd_short,
                    branch_label: br,
                    ctx_info,
                    model_short,
                    quota_pct,
                    local_5h_label,
                    speed_tps,
                    working_secs,
                    task_count,
                    has_wt_tab: wt,
                    active_tab_idx: self.active,
                }
            })
            .unwrap_or(BarTelemetry {
                agent_id: None,
                focus_label: String::new(),
                focus_working: false,
                cwd_raw: String::new(),
                cwd_short: String::new(),
                branch_label: String::new(),
                ctx_info: None,
                model_short: None,
                quota_pct: None,
                local_5h_label: None,
                speed_tps: None,
                working_secs: None,
                task_count: 0,
                has_wt_tab: false,
                active_tab_idx: 0,
            });

        let center_w = self.center_w.get();
        let compact_bar = center_w > 1.0 && center_w < 600.0;
        let ultra_narrow_bar = center_w > 1.0 && center_w < 480.0;
        let has_quota_item =
            !ultra_narrow_bar && (bar.quota_pct.is_some() || bar.local_5h_label.is_some());
        let has_model_pill = bar.model_short.is_some() || !bar.focus_label.is_empty();
        let has_tasks_pill = bar.task_count > 0;
        let active_tab_idx = bar.active_tab_idx;
        let git_open = self.agent_hub.git_popover.is_some();
        let ctx_open = self.agent_hub.ctx_popover.is_some();
        let quota_open = self.agent_hub.quota_popover.is_some();
        let model_open = self.agent_hub.model_popover.is_some();
        let tasks_open = self.agent_hub.tasks_popover.is_some();
        let has_left_workspace = !bar.cwd_short.is_empty() || !bar.branch_label.is_empty();

        let left_group = div()
            .min_w_0()
            .flex_1()
            .flex()
            .items_center()
            .gap(px(ui::SP_1))
            .overflow_hidden()
            .when(att_count > 0, |d| {
                d.child(
                    div()
                        .id("ag-bar-summary")
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(ui::SP_1))
                        .cursor_pointer()
                        .px(px(ui::SP_1 + 2.))
                        .py(px(1.))
                        .rounded(px(ui::R_SM))
                        .bg(if att_urgent {
                            c(th.error).opacity(0.12)
                        } else {
                            c(th.success).opacity(0.12)
                        })
                        .hover(|s| s.bg(crate::theme::hover_bg()))
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.jump_attention(true, w, cx);
                        }))
                        .child(
                            div()
                                .size(px(6.))
                                .rounded_full()
                                .bg(if att_urgent {
                                    c(th.error)
                                } else {
                                    c(th.success)
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .text_color(if att_urgent {
                                    c(th.error)
                                } else {
                                    c(th.success)
                                })
                                .font_weight(FontWeight::MEDIUM)
                                .child(tf(
                                    "ag.summary",
                                    &[
                                        ("w", &att_count),
                                        ("r", &run_count),
                                        ("h", &self.collect_running_agent_rows(cx).len()),
                                    ],
                                )),
                        ),
                )
            })
            .when(!bar.cwd_short.is_empty(), |d| {
                let copy_path = if bar.cwd_raw.is_empty() {
                    bar.cwd_short.clone()
                } else {
                    bar.cwd_raw.clone()
                };
                let tip = format!("{copy_path} · {}", t("cm.copy_path"));
                d.child(
                    div()
                        .id("ag-bar-cwd")
                        .min_w_0()
                        .max_w(px(280.))
                        .cursor_pointer()
                        .px(px(ui::SP_1 + 1.))
                        .py(px(2.))
                        .rounded(px(ui::R_SM))
                        .hover(|s| s.bg(crate::theme::hover_bg()))
                        .tooltip(ui::tip(tip))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_path.clone()));
                            this.toast(t("dir.copied_path").to_string(), cx);
                        }))
                        .flex()
                        .items_center()
                        .gap(px(ui::SP_1))
                        .child(
                            div()
                                .flex_shrink_0()
                                .child(icon(IconName::Folder, ui::IC_XS, c(th.overlay1))),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .font_family(ui::mono_family())
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.subtext))
                                .child(bar.cwd_short.clone()),
                        ),
                )
            })
            .when(!bar.branch_label.is_empty(), |d| {
                let git_tip = format!("{} · {}", bar.branch_label, t("ag.git_view"));
                let changes_open = self.dock_agent_changes;
                let changes_n = self
                    .agent_changes
                    .snapshot
                    .as_ref()
                    .map(|s| s.entries.len())
                    .unwrap_or(0);
                let changes_label = if changes_n > 0 {
                    format!("{} {changes_n}", t("ag.changes_short"))
                } else {
                    t("ag.changes_short").to_string()
                };
                d.child(
                    div()
                        .id("ag-bar-git")
                        .min_w_0()
                        .max_w(px(160.))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .px(px(ui::SP_1 + 1.))
                        .py(px(2.))
                        .rounded(px(ui::R_SM))
                        .when(git_open, |el| el.bg(crate::theme::selected_bg()))
                        .when(!git_open, |el| el.hover(|s| s.bg(crate::theme::hover_bg())))
                        .tooltip(ui::tip(git_tip))
                        .on_click(cx.listener(|this, ev: &gpui::ClickEvent, _, cx| {
                            this.toggle_git_popover_from_bar(ev.position(), cx);
                        }))
                        .flex()
                        .items_center()
                        .gap(px(ui::SP_1))
                        .child(
                            div().flex_shrink_0().child(icon(
                                IconName::GitBranch,
                                ui::IC_XS,
                                if git_open {
                                    c(th.accent)
                                } else {
                                    c(th.overlay1)
                                },
                            )),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .font_family(ui::mono_family())
                                .text_size(px(ui::fs_caption()))
                                .text_color(if git_open { c(th.text) } else { c(th.subtext) })
                                .child(bar.branch_label.clone()),
                        ),
                )
                .child(
                    div()
                        .id("ag-bar-changes")
                        .flex_shrink_0()
                        .cursor_pointer()
                        .px(px(ui::SP_1 + 2.))
                        .py(px(2.))
                        .rounded(px(ui::R_SM))
                        .when(changes_open, |el| el.bg(crate::theme::selected_bg()))
                        .when(!changes_open, |el| {
                            el.hover(|s| s.bg(crate::theme::hover_bg()))
                        })
                        .tooltip(ui::tip(t("ag.changes_dock_tip")))
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.toggle_agent_changes_dock(w, cx);
                        }))
                        .flex()
                        .items_center()
                        .gap(px(ui::SP_1))
                        .child(icon(
                            IconName::FolderGit,
                            ui::IC_XS,
                            if changes_open {
                                c(th.accent)
                            } else {
                                c(th.overlay1)
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .font_weight(if changes_open || changes_n > 0 {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if changes_open {
                                    c(th.text)
                                } else {
                                    c(th.subtext)
                                })
                                .child(changes_label),
                        ),
                )
            })
            .when(att_count == 0 && !has_left_workspace, |d| {
                d.child(
                    div()
                        .id("ag-bar-active-summary")
                        .flex()
                        .items_center()
                        .gap(px(ui::SP_1))
                        .text_size(px(ui::fs_caption()))
                        .child(ui::icon_svg("shellax/agent.svg", ui::IC_XS, c(th.overlay1)))
                        .child(tf(
                            "ag.active_summary",
                            &[("n", &self.collect_running_agent_rows(cx).len())],
                        )),
                )
            });

        let right_group = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(ui::SP_1 + 2.))
            .when_some(bar.ctx_info.as_ref(), |d, rc| {
                let tip = format!("{} · {}", rc.tooltip, t("ag.ctx_view"));
                d.child(
                    div()
                        .id("ag-bar-ctx")
                        .cursor_pointer()
                        .px(px(ui::SP_1 + 2.))
                        .py(px(2.))
                        .rounded(px(ui::R_SM))
                        .when(ctx_open, |el| el.bg(crate::theme::selected_bg()))
                        .when(!ctx_open, |el| el.hover(|s| s.bg(crate::theme::hover_bg())))
                        .tooltip(ui::tip(tip))
                        .on_click(cx.listener(|this, ev: &gpui::ClickEvent, _, cx| {
                            this.toggle_context_popover_from_bar(ev.position(), cx);
                        }))
                        .child(render_ctx_bar(Some(rc.frac), &rc.short_label, true)),
                )
            })
            .when(has_quota_item, |d| {
                let (tip, inner): (String, AnyElement) = if let Some((lbl, left_pct, tip)) =
                    bar.quota_pct.as_ref()
                {
                    let tone = quota_left_tone(*left_pct);
                    let warn = *left_pct <= 20;
                    let el = div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(ui::SP_1))
                        .child(icon(
                            IconName::Gauge,
                            ui::IC_XS,
                            if warn {
                                tone
                            } else if quota_open {
                                c(th.accent)
                            } else {
                                c(th.overlay1)
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(th.overlay1))
                                .child(lbl.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if warn { tone } else { c(th.subtext) })
                                .child(format!("{left_pct}%")),
                        )
                        .into_any_element();
                    (tip.clone(), el)
                } else {
                    let lbl = bar.local_5h_label.clone().unwrap_or_default();
                    let tip = t("ag.quota_view").to_string();
                    let el = div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(ui::SP_1))
                        .child(icon(
                            IconName::Gauge,
                            ui::IC_XS,
                            if quota_open {
                                c(th.accent)
                            } else {
                                c(th.overlay1)
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(th.subtext))
                                .child(lbl),
                        )
                        .into_any_element();
                    (tip, el)
                };
                d.child(
                    div()
                        .id("ag-bar-quota")
                        .cursor_pointer()
                        .px(px(ui::SP_1 + 2.))
                        .py(px(2.))
                        .rounded(px(ui::R_SM))
                        .when(quota_open, |el| el.bg(crate::theme::selected_bg()))
                        .when(!quota_open, |el| el.hover(|s| s.bg(crate::theme::hover_bg())))
                        .tooltip(ui::tip(tip))
                        .on_click(cx.listener(|this, ev: &gpui::ClickEvent, _, cx| {
                            this.toggle_quota_popover_from_bar(ev.position(), cx);
                        }))
                        .child(inner),
                )
            })
            .when(has_model_pill, |d| {
                let bar_mode = config::get().agents.model_bar_mode;
                let bar_disp = format_model_bar_parts(
                    bar_mode,
                    bar.model_short.as_deref(),
                    &bar.focus_label,
                    bar.speed_tps,
                    bar.working_secs,
                );
                let (primary_name, primary_effort) = split_model_effort(&bar_disp.primary);
                let primary_name = primary_name.to_string();
                let primary_effort = primary_effort.map(str::to_string);
                let secondary = if compact_bar {
                    None
                } else {
                    bar_disp.secondary
                };

                let mut tip_parts: Vec<String> = Vec::new();
                if !bar.focus_label.is_empty() {
                    tip_parts.push(bar.focus_label.clone());
                }
                if let Some(ref m) = bar.model_short {
                    tip_parts.push(m.clone());
                }
                if let Some(tps) = bar.speed_tps {
                    tip_parts.push(format_tps(tps));
                }
                if let Some(secs) = bar.working_secs {
                    let wt = format_wait(secs);
                    tip_parts.push(tf("ag.turn_running", &[("t", &wt)]));
                }
                tip_parts.push(t("ag.model_view").to_string());
                let tip = tip_parts.join(" · ");

                let lead_icon: AnyElement = if bar.focus_working {
                    ui::spinning_icon(
                        "ag-bar-spin",
                        IconName::LoaderCircle,
                        ui::IC_XS,
                        c(th.accent),
                    )
                    .into_any_element()
                } else if let Some(aid) = bar.agent_id.as_deref() {
                    crate::file_icon::agent_color_icon(aid, ui::IC_XS)
                } else {
                    icon(IconName::Cpu, ui::IC_XS, c(th.overlay1)).into_any_element()
                };

                d.child(
                    div()
                        .id("ag-bar-model")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(ui::SP_1 + 2.))
                        .py(px(2.))
                        .rounded(px(ui::R_SM))
                        .when(model_open, |el| el.bg(crate::theme::selected_bg()))
                        .when(!model_open, |el| el.hover(|s| s.bg(crate::theme::hover_bg())))
                        .tooltip(ui::tip(tip))
                        .on_click(cx.listener(|this, ev: &gpui::ClickEvent, _, cx| {
                            this.toggle_model_popover_from_bar(ev.position(), cx);
                        }))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(lead_icon)
                        .when(bar_disp.speed_only_icon, |el| {
                            el.child(icon(IconName::Zap, ui::IC_XS, c(th.accent)))
                        })
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(th.text))
                                .child(primary_name),
                        )
                        .when_some(primary_effort, |el, eff| {
                            el.child(
                                div()
                                    .text_size(px(ui::fs_caption()))
                                    .text_color(c(th.overlay1))
                                    .child(eff),
                            )
                        })
                        .when_some(secondary, |el, sec| {
                            el.child(
                                div()
                                    .text_size(px(ui::fs_caption()))
                                    .text_color(c(th.overlay1))
                                    .child("·"),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_caption()))
                                    .text_color(c(th.subtext))
                                    .child(sec),
                            )
                        }),
                )
            })
            .when(has_tasks_pill, |d| {
                d.child(
                    div()
                        .id("ag-bar-tasks")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(ui::SP_1 + 2.))
                        .py(px(2.))
                        .rounded(px(ui::R_SM))
                        .when(tasks_open, |el| el.bg(crate::theme::selected_bg()))
                        .when(!tasks_open, |el| el.hover(|s| s.bg(crate::theme::hover_bg())))
                        .tooltip(ui::tip(t("ag.tasks_view")))
                        .on_click(cx.listener(|this, ev: &gpui::ClickEvent, _, cx| {
                            this.toggle_tasks_popover_from_bar(ev.position(), cx);
                        }))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(icon(IconName::Workflow, ui::IC_XS, c(th.accent)))
                        .child(
                            div()
                                .text_size(px(ui::fs_caption()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c(th.text))
                                .child(tf("ag.tasks_badge", &[("n", &bar.task_count)])),
                        ),
                )
            })
            .when(bar.has_wt_tab, |d| {
                d.child(
                    ui::button_sm("ag-bar-finish", t("ag.finish_short"), 0)
                        .h(px(20.))
                        .px(px(6.))
                        .text_size(px(ui::fs_caption()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_finish_task_dialog(active_tab_idx, cx);
                        })),
                )
            });

        div()
            .id("ag-center-bar")
            .h(px(26.))
            .w_full()
            .flex_shrink_0()
            .overflow_hidden()
            .px(px(ui::SP_3))
            .bg(crate::theme::bar_bg())
            .border_t_1()
            .border_color(crate::theme::divider())
            .rounded_bl(px(crate::card_layout::CARD_RADIUS - 1.))
            .rounded_br(px(crate::card_layout::CARD_RADIUS - 1.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(ui::SP_3))
            .text_size(px(ui::fs_caption()))
            .text_color(c(th.subtext))
            .child(left_group)
            .child(right_group)
            .into_any_element()
    }
}

const ROW_H_PROJ_FIRST: f32 = 32.0;
const ROW_H_PROJ_NEXT: f32 = 30.0 + ui::SP_2 + 2.0;
const ROW_H_EMPTY_PROJ: f32 = ui::H_DEFAULT + 2.0;
const ROW_H_STATUS_HDR: f32 = ui::SECTION_H + 2.0;
const ROW_H_SESSION: f32 = 42.0;
const ROW_H_LOAD_MORE: f32 = ui::SECTION_H + 2.0;
const VIRTUAL_OVERSCAN_PX: f32 = 220.0;

/// Compute `(start_ix, end_ix, top_pad_px, bottom_pad_px)` via binary search over prefix heights.
fn visible_virtual_range(
    row_tops: &[f32],
    row_ends: &[f32],
    content_height: f32,
    scroll_y: f32,
    viewport_h: f32,
) -> (usize, usize, f32, f32) {
    let n = row_tops.len();
    if n == 0 {
        return (0, 0, 0.0, 0.0);
    }
    let win_top = (scroll_y - VIRTUAL_OVERSCAN_PX).max(0.0);
    let win_bot = scroll_y + viewport_h + VIRTUAL_OVERSCAN_PX;
    let start_ix = row_ends.partition_point(|&end_y| end_y <= win_top).min(n);
    let end_ix = row_tops
        .partition_point(|&top_y| top_y < win_bot)
        .max(start_ix)
        .min(n);
    let top_pad = if start_ix < n {
        row_tops[start_ix]
    } else {
        content_height
    };
    let rendered_end = if end_ix > start_ix {
        row_ends[end_ix - 1]
    } else {
        top_pad
    };
    let bottom_pad = (content_height - rendered_end).max(0.0);
    (start_ix, end_ix, top_pad, bottom_pad)
}

#[allow(dead_code)]
fn reveal_virtual_row(scroll: &ScrollHandle, snap: &AgentListSnapshot, list_ix: usize) {
    let Some(&row_top) = snap.row_tops.get(list_ix) else {
        return;
    };
    let Some(&row_bot) = snap.row_ends.get(list_ix) else {
        return;
    };
    let vp_h = f32::from(scroll.bounds().size.height);
    if vp_h <= 1.0 {
        return;
    }
    let cur_y = (-f32::from(scroll.offset().y)).max(0.0);
    let sticky_pad = if row_top > 34.0 { 34.0 } else { 0.0 };
    if row_top < cur_y + sticky_pad {
        scroll.set_offset(gpui::point(px(0.), px(-(row_top - sticky_pad).max(0.0))));
    } else if row_bot > cur_y + vp_h {
        let max_scroll = (snap.total_height - vp_h).max(0.0);
        scroll.set_offset(gpui::point(
            px(0.),
            px(-(row_bot - vp_h).clamp(0.0, max_scroll)),
        ));
    }
}

#[allow(dead_code, clippy::too_many_arguments)]
fn prepare_session_row(
    nav_idx: usize,
    meta: SessionMeta,
    live_state: Option<AgentState>,
    active_open: bool,
    archived: bool,
    ctx_frac: Option<f32>,
    ctx_label: Option<String>,
    live_title: Option<String>,
    now_secs: i64,
) -> PreparedSessionRow {
    let age = SharedString::from(agent_history::relative_time_short(meta.updated, now_secs));
    let title_str = if meta.title.is_some() || meta.first_prompt.is_some() {
        meta.display_title().to_string()
    } else if let Some(lt) = live_title.filter(|s| !s.is_empty()) {
        lt
    } else {
        meta.display_title().to_string()
    };

    let mut sub_parts = Vec::with_capacity(3);
    if let Some(st) = live_state {
        sub_parts.push(st.label().to_string());
    }
    if let Some(b) = meta.branch.as_deref().filter(|s| !s.is_empty()) {
        sub_parts.push(b.to_string());
    }
    if meta.messages > 0 {
        sub_parts.push(tf("ag.msgs", &[("n", &meta.messages)]));
    } else {
        sub_parts.push(agent::display_name(&meta.agent).to_string());
    }
    let sub_str = sub_parts.join(" · ");

    let (eff_ctx_frac, eff_ctx_label_str, eff_ctx_tip_str) =
        if let Some(d) = meta.context_detail() {
            (Some(d.frac), Some(d.short_label), Some(d.tooltip))
        } else if meta.ctx_reset {
            (None, None, None)
        } else if let Some(lbl) = ctx_label {
            let tip = format!("ctx {lbl}");
            (ctx_frac, Some(lbl), Some(tip))
        } else {
            (None, None, None)
        };

    let cwd_short = meta
        .cwd
        .as_deref()
        .map(abbreviate_home)
        .unwrap_or_else(|| "-".into());
    let short_id: String = meta.id.chars().take(12).collect();
    let ctx_tip = eff_ctx_tip_str
        .as_deref()
        .map(|l| format!("  ·  {l}"))
        .unwrap_or_default();
    let tip_text = SharedString::from(format!(
        "{title_str}\n{cwd_short}  ·  {sub_str}{ctx_tip}  ·  {age}  ({short_id}…)"
    ));
    let row_gid = SharedString::from(format!("ag-hrg-{}-{}", meta.agent, meta.id));
    let row_id = SharedString::from(format!("ag-hs-{}-{}", meta.agent, meta.id));
    let wt_id = SharedString::from(format!("ag-h-wt-{}-{}", meta.agent, meta.id));
    let arch_id = SharedString::from(format!("ag-h-ar-{}-{}", meta.agent, meta.id));
    let spin_id = SharedString::from(format!("ag-hspin-{}-{}", meta.agent, meta.id));

    PreparedSessionRow {
        nav_idx,
        meta,
        live_state,
        active_open,
        archived,
        eff_ctx_frac,
        eff_ctx_label: eff_ctx_label_str.map(SharedString::from),
        title: SharedString::from(title_str),
        sub_line: SharedString::from(sub_str),
        age,
        tip_text,
        row_id,
        row_gid,
        wt_id,
        arch_id,
        spin_id,
    }
}

pub(crate) struct AgentListView {
    pub root: WeakEntity<Root>,
    pub scroll: ScrollHandle,
    pub snap: Option<Arc<AgentListSnapshot>>,
    pub sel_idx: usize,
    pub kbd_active: bool,
}

impl gpui::Render for AgentListView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(root_ent) = self.root.upgrade() else {
            return div().size_full();
        };
        let Some(ref snap) = self.snap else {
            return div().size_full();
        };
        let vp = self.scroll.bounds();
        let vp_h = f32::from(vp.size.height);
        let eff_vp_h = if vp_h > 1.0 { vp_h } else { 900.0 };
        let max_scroll = (snap.total_height - eff_vp_h).max(0.0);
        let scroll_y = (-f32::from(self.scroll.offset().y)).clamp(0.0, max_scroll);

        let (start_ix, end_ix, top_pad, bottom_pad) = visible_virtual_range(
            &snap.row_tops,
            &snap.row_ends,
            snap.content_height,
            scroll_y,
            eff_vp_h,
        );

        let mut scroll_col = div()
            .id("ag-virtual-scroll")
            .track_scroll(&self.scroll)
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col();

        if top_pad > 0.0 {
            scroll_col = scroll_col.child(div().w_full().h(px(top_pad)).flex_shrink_0());
        }

        let sel_idx = self.sel_idx;
        let kbd_active = self.kbd_active;
        let app: &App = cx;

        for ix in start_ix..end_ix {
            let el: AnyElement = match &snap.rows[ix] {
                AgentFlatRow::ProjectHeader { proj_idx } => {
                    let meta = &snap.projects[*proj_idx];
                    Root::render_project_header_card_el(
                        &root_ent,
                        "ag-proj-hdr",
                        *proj_idx,
                        meta,
                        false,
                        window,
                        app,
                    )
                }
                AgentFlatRow::EmptyProject { proj_idx, cwd } => {
                    let ld = cwd.clone();
                    div()
                        .w_full()
                        .h(px(ROW_H_EMPTY_PROJ))
                        .flex_shrink_0()
                        .px(px(ui::LIST_INSET))
                        .pb(px(2.))
                        .child(
                            div()
                                .id(("ag-proj-empty", *proj_idx))
                                .w_full()
                                .h(px(ui::H_DEFAULT))
                                .px(px(ui::ROW_PX))
                                .rounded(px(ui::R_MD))
                                .cursor_pointer()
                                .hover(|s| s.bg(crate::theme::hover_bg()))
                                .flex()
                                .items_center()
                                .gap(px(ui::SP_1))
                                .on_click(window.listener_for(&root_ent, move |this, _, w, cx| {
                                    this.open_new_task_dialog_in(ld.clone(), w, cx);
                                }))
                                .child(icon(IconName::Plus, ui::IC_XS, c(cur().overlay1)))
                                .child(ui::row_meta(t("ag.start_in_project"))),
                        )
                        .into_any_element()
                }
                AgentFlatRow::StatusHeader {
                    proj_idx,
                    proj_key,
                    status,
                    count,
                    collapsed,
                } => Root::render_status_group_header_el(
                    &root_ent,
                    *proj_idx,
                    proj_key.clone(),
                    *status,
                    count.clone(),
                    *collapsed,
                    window,
                    app,
                ),
                AgentFlatRow::Running { run_idx, row } => {
                    Root::render_running_row_el(&root_ent, *run_idx, row.clone(), window, app)
                }
                AgentFlatRow::Session(prepared) => {
                    let kbd_sel =
                        kbd_active && prepared.nav_idx == sel_idx && !prepared.active_open;
                    Root::render_grouped_session_row_el(&root_ent, prepared, kbd_sel, window, app)
                }
                AgentFlatRow::LoadMore {
                    proj_idx,
                    proj_key,
                    status,
                    remaining,
                } => {
                    let pkey = proj_key.clone();
                    let st = *status;
                    div()
                        .w_full()
                        .h(px(ROW_H_LOAD_MORE))
                        .flex_shrink_0()
                        .px(px(ui::LIST_INSET))
                        .pb(px(2.))
                        .child(
                            div()
                                .id(("ag-grp-more", *proj_idx * 16 + *status as usize))
                                .w_full()
                                .h(px(ui::SECTION_H))
                                .px(px(ui::ROW_PX))
                                .rounded(px(ui::R_MD))
                                .cursor_pointer()
                                .hover(|s| s.bg(crate::theme::hover_bg()))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(ui::fs_caption()))
                                .text_color(c(cur().accent))
                                .child(tf("ag.load_more", &[("n", remaining)]))
                                .on_click(window.listener_for(&root_ent, move |this, _, _, cx| {
                                    let entry = this
                                        .agent_hub
                                        .group_limits
                                        .entry((pkey.clone(), st))
                                        .or_insert(80);
                                    *entry += 80;
                                    this.agent_hub.invalidate_layout();
                                    cx.notify();
                                })),
                        )
                        .into_any_element()
                }
            };
            scroll_col = scroll_col.child(el);
        }

        scroll_col = scroll_col.child(
            div()
                .w_full()
                .h(px(bottom_pad + ui::SP_2))
                .flex_shrink_0(),
        );

        let sticky_hdr: Option<AnyElement> =
            if vp_h > 1.0 && scroll_y > 0.5 && !snap.projects.is_empty() {
                let next_idx = snap
                    .projects
                    .partition_point(|p| p.card_top_y <= scroll_y + 0.5);
                if next_idx > 0 {
                    let pos = next_idx - 1;
                    let meta = &snap.projects[pos];
                    if meta.collapsed {
                        None
                    } else {
                        let push_y = snap
                            .projects
                            .get(pos + 1)
                            .map(|nxt| nxt.card_top_y - scroll_y)
                            .filter(|&nry| nry > 0.0 && nry < 34.0)
                            .map(|nry| nry - 34.0)
                            .unwrap_or(0.0);
                        Some(
                            div()
                                .id("ag-proj-sticky-wrap")
                                .absolute()
                                .top(px(push_y))
                                .left_0()
                                .right_0()
                                .flex()
                                .flex_col()
                                .bg(crate::theme::solid_panel_bg())
                                .pb(px(3.))
                                .occlude()
                                .child(Root::render_project_header_card_el(
                                    &root_ent,
                                    "ag-proj-sticky",
                                    pos,
                                    meta,
                                    true,
                                    window,
                                    app,
                                ))
                                .into_any_element(),
                        )
                    }
                } else {
                    None
                }
            } else {
                None
            };

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .size_full()
            .overflow_hidden()
            .child(scroll_col)
            .children(sticky_hdr)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LiveRowSig {
    pane_id: gpui::EntityId,
    agent_id: Option<String>,
    state: AgentState,
    selected: bool,
    session_id: Option<String>,
    title: String,
    ctx_label: Option<String>,
    ctx_permille: Option<i32>,
    cwd: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AgentListCacheKey {
    sessions_rev: u64,
    layout_rev: u64,
    query: String,
    filter: String,
    focused_sid: Option<String>,
    time_minute: i64,
    recent_projects: Vec<String>,
    live: Vec<LiveRowSig>,
}

pub(crate) struct PreparedSessionRow {
    nav_idx: usize,
    meta: SessionMeta,
    live_state: Option<AgentState>,
    active_open: bool,
    archived: bool,
    eff_ctx_frac: Option<f32>,
    eff_ctx_label: Option<SharedString>,
    title: SharedString,
    sub_line: SharedString,
    age: SharedString,
    tip_text: SharedString,
    row_id: SharedString,
    row_gid: SharedString,
    wt_id: SharedString,
    arch_id: SharedString,
    spin_id: SharedString,
}

#[allow(dead_code)]
pub(crate) enum AgentFlatRow {
    ProjectHeader {
        proj_idx: usize,
    },
    EmptyProject {
        proj_idx: usize,
        cwd: Option<String>,
    },
    StatusHeader {
        proj_idx: usize,
        proj_key: String,
        status: SessionGroupStatus,
        count: SharedString,
        collapsed: bool,
    },
    Running {
        run_idx: usize,
        row: RunningRow,
    },
    Session(PreparedSessionRow),
    LoadMore {
        proj_idx: usize,
        proj_key: String,
        status: SessionGroupStatus,
        remaining: usize,
    },
}

#[allow(dead_code)]
pub(crate) struct AgentListSnapshot {
    key: AgentListCacheKey,
    filter_total: usize,
    filter_counts: Vec<(String, usize)>,
    running_active_count: usize,
    archived_total: usize,
    active_total: usize,
    projects: Vec<ProjectHeaderMeta>,
    rows: Vec<AgentFlatRow>,
    row_tops: Vec<f32>,
    row_ends: Vec<f32>,
    content_height: f32,
    total_height: f32,
    nav_row_indices: Vec<usize>,
    nav_sessions: Vec<SessionMeta>,
}

pub(crate) struct ProjectHeaderMeta {
    key: String,
    name: SharedString,
    cwd: String,
    short_cwd: SharedString,
    toggle_tip: SharedString,
    total_count: usize,
    has_attention: bool,
    has_running: bool,
    collapsed: bool,
    hdr_top_y: f32,
    card_top_y: f32,
}

#[allow(dead_code)]
struct ProjectBucket {
    key: String,
    name: String,
    cwd: String,
    total_count: usize,
    has_attention: bool,
    has_running: bool,
    most_recent: i64,
    groups: Vec<(SessionGroupStatus, Vec<GroupedItem>)>,
}

/// Keep within-group order stable across conversation switches: never promote by `active_open`/`selected`.
#[allow(dead_code)]
fn sort_grouped_items(items: &mut [GroupedItem]) {
    items.sort_by(|a, b| match (a, b) {
        (GroupedItem::LiveOnly(ra), GroupedItem::LiveOnly(rb)) => ra
            .tab
            .cmp(&rb.tab)
            .then_with(|| ra.pane.entity_id().cmp(&rb.pane.entity_id())),
        (GroupedItem::LiveOnly(_), _) => std::cmp::Ordering::Less,
        (_, GroupedItem::LiveOnly(_)) => std::cmp::Ordering::Greater,
        (GroupedItem::Session { meta: ma, .. }, GroupedItem::Session { meta: mb, .. }) => {
            mb.updated.cmp(&ma.updated).then_with(|| ma.id.cmp(&mb.id))
        }
    });
}

/// Only urgent/active projects (`has_attention` / `has_running`) float above `most_recent`;
/// opening or switching to an idle session keeps the project order unchanged.
#[allow(dead_code)]
fn sort_project_buckets(buckets: &mut [ProjectBucket]) {
    buckets.sort_by(|a, b| {
        b.has_attention
            .cmp(&a.has_attention)
            .then_with(|| b.has_running.cmp(&a.has_running))
            .then_with(|| b.most_recent.cmp(&a.most_recent))
            .then_with(|| a.name.cmp(&b.name))
    });
}

#[allow(dead_code)]
struct LivePaneInfo {
    state: AgentState,
    selected: bool,
    ctx_frac: Option<f32>,
    ctx_label: Option<String>,
    live_title: Option<String>,
}

#[allow(dead_code)]
enum GroupedItem {
    Session {
        meta: SessionMeta,
        live_state: Option<AgentState>,
        active_open: bool,
        archived: bool,
        ctx_frac: Option<f32>,
        ctx_label: Option<String>,
        live_title: Option<String>,
    },
    LiveOnly(RunningRow),
}

#[derive(Clone)]
pub(crate) struct RunningRow {
    pub(crate) pane: Entity<TermView>,
    pub(crate) tab: usize,
    #[allow(dead_code)]
    pub(crate) agent: String,
    pub(crate) agent_id: Option<String>,
    pub(crate) state: AgentState,
    pub(crate) title: String,
    pub(crate) sub: String,
    pub(crate) selected: bool,
    pub(crate) has_worktree: bool,
    pub(crate) session_id: Option<String>,
    pub(crate) cwd: Option<String>,
    pub(crate) project_name: Option<String>,
    pub(crate) ctx_frac: Option<f32>,
    pub(crate) ctx_label: Option<String>,
    pub(crate) working_secs: Option<u64>,
    pub(crate) companion_terminals: usize,
}

/// Match a live Agent pane row against the sidebar agent filter and lowercased search query.
fn live_row_matches(row: &RunningRow, filter: &str, query: &str) -> bool {
    if filter != "all" && row.agent_id.as_deref() != Some(filter) {
        return false;
    }
    if query.is_empty() {
        return true;
    }
    row.title.to_lowercase().contains(query)
        || row.sub.to_lowercase().contains(query)
        || row
            .project_name
            .as_deref()
            .is_some_and(|p| p.to_lowercase().contains(query))
        || row
            .cwd
            .as_deref()
            .is_some_and(|c| c.to_lowercase().contains(query))
}

impl Root {
    #[allow(dead_code)]
    fn _live_anchor() {}
}

pub(crate) fn reveal_in_file_manager(path: &Path) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer.exe")
            .arg(format!("/select,{}", path.display()))
            .spawn();
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(parent) = path.parent() {
            let _ = std::process::Command::new("xdg-open").arg(parent).spawn();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_hub_revs_and_group_collapse() {
        let mut hub = AgentHub::default();
        assert_eq!(hub.sessions_rev, 0);
        assert_eq!(hub.layout_rev, 0);

        hub.invalidate_sessions();
        assert_eq!(hub.sessions_rev, 1);

        // Regular groups default to expanded, Archived defaults to collapsed.
        assert!(!hub.is_group_collapsed("proj", SessionGroupStatus::Idle));
        assert!(hub.is_group_collapsed("proj", SessionGroupStatus::Archived));

        hub.toggle_group_collapsed("proj", SessionGroupStatus::Idle);
        assert!(hub.is_group_collapsed("proj", SessionGroupStatus::Idle));
        assert_eq!(hub.layout_rev, 1);

        hub.toggle_group_collapsed("proj", SessionGroupStatus::Archived);
        assert!(!hub.is_group_collapsed("proj", SessionGroupStatus::Archived));
        assert_eq!(hub.layout_rev, 2);

        hub.scroll_to_top_reset();
        assert!(hub.reset_scroll_pending);
    }

    #[test]
    fn switching_active_session_keeps_group_and_project_order_stable() {
        assert_eq!(
            Root::status_group_from_state(AgentState::Idle),
            SessionGroupStatus::Idle
        );
        assert_eq!(
            Root::status_group_from_state(AgentState::Unknown),
            SessionGroupStatus::Idle
        );

        let make_meta = |id: &str, updated: i64| SessionMeta {
            agent: "claude".into(),
            id: id.into(),
            path: PathBuf::from(format!("/tmp/{id}.jsonl")),
            cwd: Some("/repo".into()),
            project: "repo".into(),
            branch: None,
            title: None,
            first_prompt: None,
            last_prompt: None,
            started: 1,
            updated,
            messages: 2,
            ctx_used: None,
            ctx_window: None,
            ctx_reset: false,
            continued_in: None,
            model: None,
            last_speed_tps_x10: None,
            last_output_tokens: None,
            last_turn_ms: None,
            quota: None,
            parent_id: None,
        };

        let mut items = vec![
            GroupedItem::Session {
                meta: make_meta("older", 100),
                live_state: Some(AgentState::Idle),
                active_open: true,
                archived: false,
                ctx_frac: None,
                ctx_label: None,
                live_title: None,
            },
            GroupedItem::Session {
                meta: make_meta("newer", 200),
                live_state: None,
                active_open: false,
                archived: false,
                ctx_frac: None,
                ctx_label: None,
                live_title: None,
            },
        ];
        sort_grouped_items(&mut items);
        let ids: Vec<&str> = items
            .iter()
            .map(|it| match it {
                GroupedItem::Session { meta, .. } => meta.id.as_str(),
                GroupedItem::LiveOnly(_) => unreachable!(),
            })
            .collect();
        assert_eq!(ids, vec!["newer", "older"]);

        let mut buckets = vec![
            ProjectBucket {
                key: "idle-older".into(),
                name: "a-older".into(),
                cwd: "/a".into(),
                total_count: 1,
                has_attention: false,
                has_running: false,
                most_recent: 100,
                groups: vec![],
            },
            ProjectBucket {
                key: "idle-newer".into(),
                name: "b-newer".into(),
                cwd: "/b".into(),
                total_count: 1,
                has_attention: false,
                has_running: false,
                most_recent: 200,
                groups: vec![],
            },
            ProjectBucket {
                key: "running-oldest".into(),
                name: "c-running".into(),
                cwd: "/c".into(),
                total_count: 1,
                has_attention: false,
                has_running: true,
                most_recent: 50,
                groups: vec![],
            },
        ];
        sort_project_buckets(&mut buckets);
        let keys: Vec<&str> = buckets.iter().map(|b| b.key.as_str()).collect();
        assert_eq!(keys, vec!["running-oldest", "idle-newer", "idle-older"]);
    }

    #[test]
    fn abbreviate_home_handles_unicode_windows_paths_without_panicking() {
        // Multi-byte home prefix vs another multi-byte user path whose byte boundary splits a char
        assert_eq!(
            abbreviate_home_in(r"C:\Users\张三\proj", Some(r"C:\Users\李四五"), true),
            r"C:\Users\张三\proj"
        );
        assert_eq!(
            abbreviate_home_in(r"c:\users\张三\proj", Some(r"C:\Users\张三"), true),
            r"~\proj"
        );
        assert_eq!(
            abbreviate_home_in(r"C:\Users\张三", Some(r"c:\users\张三"), true),
            "~"
        );
    }

    #[test]
    fn visible_virtual_range_preserves_exact_total_height() {
        let mut tops = Vec::new();
        let mut ends = Vec::new();
        let mut cur = 0.0f32;
        for i in 0..500 {
            let h = match i {
                0 => ROW_H_PROJ_FIRST,
                1 | 251 => ROW_H_STATUS_HDR,
                250 => ROW_H_PROJ_NEXT,
                _ => ROW_H_SESSION,
            };
            tops.push(cur);
            cur += h;
            ends.push(cur);
        }
        let total = cur;
        for scroll_y in [0.0, 48.0, 950.0, 6400.0, 18000.0, total] {
            let (s, e, top_pad, bot_pad) =
                visible_virtual_range(&tops, &ends, total, scroll_y, 640.0);
            assert!(s <= e && e <= 500);
            let slice_h: f32 = (s..e).map(|ix| ends[ix] - tops[ix]).sum();
            assert!((top_pad + slice_h + bot_pad - total).abs() < 0.01);
            assert!(e - s <= 28, "rendered slice must stay small, got {}", e - s);
        }
    }

    #[test]
    fn resolve_context_prefers_transcript_and_honors_compact_or_clear_reset() {
        let base_meta = SessionMeta {
            agent: "claude".into(),
            id: "s1".into(),
            path: PathBuf::from("/tmp/s1.jsonl"),
            cwd: Some("/repo".into()),
            project: "repo".into(),
            branch: None,
            title: None,
            first_prompt: None,
            last_prompt: None,
            started: 1,
            updated: 2,
            messages: 4,
            ctx_used: Some(700_000),
            ctx_window: Some(1_000_000),
            ctx_reset: false,
            continued_in: None,
            model: None,
            last_speed_tps_x10: None,
            last_output_tokens: None,
            last_turn_ms: None,
            quota: None,
            parent_id: None,
        };
        let noisy_screen = agent::ScreenContextUsage {
            frac: 0.15,
            short_label: "15%".into(),
            bar_label: "15%".into(),
            used_tokens: None,
            window_tokens: None,
        };

        // 1. Transcript always takes priority over screen scraping.
        let r = resolve_context(Some(&base_meta), Some(&noisy_screen)).expect("resolved");
        assert_eq!(r.short_label, "70%");
        assert_eq!(r.bar_label, "70% · 700k/1M");

        // 2. Right after `/compact` (`ctx_used = None, ctx_reset = true`), stale screen text is suppressed.
        let mut compacted = base_meta.clone();
        compacted.ctx_used = None;
        compacted.ctx_reset = true;
        assert_eq!(resolve_context(Some(&compacted), Some(&noisy_screen)), None);

        // 3. Right after `/clear` (`ctx_used = Some(0), ctx_reset = true`), displays `0%`.
        let mut cleared = base_meta.clone();
        cleared.ctx_used = Some(0);
        cleared.ctx_reset = true;
        let rc = resolve_context(Some(&cleared), Some(&noisy_screen)).expect("cleared");
        assert_eq!(rc.frac, 0.0);
        assert_eq!(rc.short_label, "0%");
        assert_eq!(rc.bar_label, "0%");

        // 4. Without transcript (e.g. remote SSH), falls back to strict screen footer.
        let rs = resolve_context(None, Some(&noisy_screen)).expect("screen fallback");
        assert_eq!(rs.short_label, "15%");
        assert_eq!(rs.bar_label, "15%");

        // 5. Segmented bar widths stay within total bar width even with multiple tiny segments.
        let segs = vec![2_000, 4_400, 6_100, 4_800, 7_900, 1_500, 473_300];
        let widths = segmented_bar_widths(&segs, 500_000, 312.0, 1.5);
        assert_eq!(widths.len(), segs.len());
        let sum_w: f32 = widths.iter().sum();
        assert!(sum_w + 1.5 * 6.0 <= 312.1, "bar must not overflow: {sum_w}");
        assert!(widths.iter().all(|&w| w >= 2.5), "tiny segments stay visible: {widths:?}");
    }

    #[test]
    fn compact_project_label_keeps_short_names_and_truncates_long_ones() {
        assert_eq!(compact_display_units("ShellAX", 8, 6), "ShellAX");
        assert_eq!(compact_display_units("frontend", 8, 6), "frontend");
        assert_eq!(compact_display_units("测试工程", 8, 6), "测试工程");
        assert_eq!(compact_display_units("VibeCoding", 8, 6), "VibeCo…");
        assert_eq!(compact_display_units("企业智能运维平台", 8, 6), "企业智…");
        assert_eq!(
            compact_project_label("/tmp/some-nonexistent-repo-name"),
            "some-n…"
        );
    }

    #[test]
    fn clear_session_matching_prevents_old_rebind_and_handles_new_clear_handoff() {
        let old_sid = "62db860d".to_string();
        let new_sid = "da05ed3a".to_string();
        let other_bound_sid = "other-bound".to_string();

        let old_cand = MatchCand {
            agent_id: "claude".into(),
            cid: old_sid.clone(),
            workspace: Some("/repo".into()),
            first_ts: 900,
            last_ts: 950,
            ctx_reset: false,
            has_title: true,
            is_child: false,
            hints: vec!["old prompt text on scrollback".into()],
        };
        let empty_new_clear_cand = MatchCand {
            agent_id: "claude".into(),
            cid: new_sid.clone(),
            workspace: Some("/repo".into()),
            first_ts: 1000,
            last_ts: 1005,
            ctx_reset: true,
            has_title: false,
            is_child: false,
            hints: Vec::new(),
        };

        // 1. Cleared unbound pane rejects `cleared_sids` and pre-clear `last_ts` even when
        // old prompts or OSC title remain visible on screen.
        let mut cleared_set = HashSet::new();
        cleared_set.insert(old_sid.clone());
        let unbound_pane = UnboundPaneSnapshot {
            agent_id: "claude".into(),
            cwd: Some("/repo".into()),
            started_unix: 1000,
            cleared_sids: cleared_set.clone(),
            cleared_at: 1000,
            screen_compact: "old prompt text on scrollback /clear".into(),
            osc_clean: "old prompt text on scrollback".into(),
        };
        let res_only_old = plan_unbound_bindings(
            &[unbound_pane],
            std::slice::from_ref(&old_cand),
            &HashSet::new(),
            1005,
        );
        assert!(
            res_only_old.is_empty(),
            "cleared pane must never rebind to pre-clear session: {res_only_old:?}"
        );

        // 2. Newly-cleared session (`ctx_reset = true`) with empty hints binds immediately.
        let unbound_pane2 = UnboundPaneSnapshot {
            agent_id: "claude".into(),
            cwd: Some("/repo".into()),
            started_unix: 1000,
            cleared_sids: cleared_set,
            cleared_at: 1000,
            screen_compact: "/clear context usage 25.5k/1m".into(),
            osc_clean: String::new(),
        };
        let res_new_clear = plan_unbound_bindings(
            &[unbound_pane2],
            &[old_cand.clone(), empty_new_clear_cand.clone()],
            &HashSet::new(),
            1006,
        );
        assert_eq!(res_new_clear.len(), 1);
        assert_eq!(res_new_clear[0].0, 0);
        assert_eq!(res_new_clear[0].1, new_sid);

        // 3. Already-bound pane without `continued-in` rebinds to newer post-clear session when
        // new prompts appear on its screen, while leaving a second healthy pane untouched and
        // never stealing a session already bound to another pane.
        let prompt_new_cand = MatchCand {
            agent_id: "claude".into(),
            cid: new_sid.clone(),
            workspace: Some("/repo".into()),
            first_ts: 1000,
            last_ts: 1020,
            ctx_reset: false,
            has_title: true,
            is_child: false,
            hints: vec!["这里需要调整一些 人机验证的弹窗".into()],
        };
        let already_other_cand = MatchCand {
            agent_id: "claude".into(),
            cid: other_bound_sid.clone(),
            workspace: Some("/repo".into()),
            first_ts: 1001,
            last_ts: 1025,
            ctx_reset: false,
            has_title: true,
            is_child: false,
            hints: vec!["unrelated active pane task".into()],
        };
        let bound_panes = vec![
            BoundPaneSnapshot {
                agent_id: "claude".into(),
                cwd: Some("/repo".into()),
                cur_sid: old_sid.clone(),
                cur_updated: 950,
                cur_hints: old_cand.hints.clone(),
                cleared_sids: HashSet::new(),
                screen_compact: "/clear context usage [image #4] 这里需要调整一些 人机验证的弹窗".into(),
                osc_clean: String::new(),
            },
            BoundPaneSnapshot {
                agent_id: "claude".into(),
                cwd: Some("/repo".into()),
                cur_sid: other_bound_sid.clone(),
                cur_updated: 1025,
                cur_hints: vec!["unrelated active pane task".into()],
                cleared_sids: HashSet::new(),
                screen_compact: "unrelated active pane task".into(),
                osc_clean: String::new(),
            },
        ];
        let mut bound_sids: HashSet<String> = [old_sid.clone(), other_bound_sid.clone()]
            .into_iter()
            .collect();
        let handoffs = plan_bound_clear_handoffs(
            &bound_panes,
            &[prompt_new_cand, already_other_cand],
            &mut bound_sids,
        );
        assert_eq!(handoffs, vec![(0, new_sid.clone(), false)]);
        assert!(bound_sids.contains(&new_sid));

        // 4. Unique `/clear` + `Context Usage` bound handoff even before turn-1 prompt exists.
        let bound_pre_turn = vec![BoundPaneSnapshot {
            agent_id: "claude".into(),
            cwd: Some("/repo".into()),
            cur_sid: old_sid.clone(),
            cur_updated: 950,
            cur_hints: old_cand.hints.clone(),
            cleared_sids: HashSet::new(),
            screen_compact: "/clear /context context usage 25.5k/1m".into(),
            osc_clean: String::new(),
        }];
        let mut bound_sids2: HashSet<String> = [old_sid].into_iter().collect();
        let pre_handoffs =
            plan_bound_clear_handoffs(&bound_pre_turn, &[empty_new_clear_cand], &mut bound_sids2);
        assert_eq!(pre_handoffs, vec![(0, new_sid, true)]);
    }

    #[test]
    fn resolve_live_model_prefers_screen_switch_over_stale_transcript_and_enriches_effort() {
        let mut meta = SessionMeta {
            agent: "agy".into(),
            id: "s1".into(),
            path: PathBuf::from("/tmp/s1.jsonl"),
            cwd: Some("/repo".into()),
            project: "repo".into(),
            branch: None,
            title: None,
            first_prompt: None,
            last_prompt: None,
            started: 1,
            updated: 2,
            messages: 4,
            ctx_used: Some(268_000),
            ctx_window: Some(1_000_000),
            ctx_reset: false,
            continued_in: None,
            model: Some("gemini-4-neon-high".into()),
            last_speed_tps_x10: None,
            last_output_tokens: None,
            last_turn_ms: None,
            quota: None,
            parent_id: None,
        };

        // 1. Live screen switched to `Gemini 4 Hydrogen` (narrow footer `· hi`) while transcript
        // still records `gemini-4-neon-high`; settings has full `Gemini 4 Hydrogen (High)`.
        assert_eq!(
            resolve_live_model(
                Some(&meta),
                Some("Gemini 4 Hydrogen"),
                None,
                Some("Gemini 4 Hydrogen (High)"),
            )
            .as_deref(),
            Some("Gemini 4 Hydrogen (High)")
        );

        // 2. Permission dialog hides footer (`screen_model = None`), cached live model keeps switch.
        assert_eq!(
            resolve_live_model(
                Some(&meta),
                None,
                Some("Gemini 4 Hydrogen (High)"),
                Some("Gemini 4 Hydrogen (High)"),
            )
            .as_deref(),
            Some("Gemini 4 Hydrogen (High)")
        );

        // 3. Another pane still showing `Gemini 4 Neon` is NOT overwritten by global settings.
        assert_eq!(
            resolve_live_model(
                Some(&meta),
                Some("Gemini 4 Neon"),
                None,
                Some("Gemini 4 Hydrogen (High)"),
            )
            .as_deref(),
            Some("gemini-4-neon-high")
        );

        // 4. Without live screen or cached screen model, falls back to transcript then default.
        assert_eq!(
            resolve_live_model(Some(&meta), None, None, Some("Gemini 4 Hydrogen (High)"))
                .as_deref(),
            Some("gemini-4-neon-high")
        );
        meta.model = None;
        assert_eq!(
            resolve_live_model(Some(&meta), None, None, Some("Gemini 4 Hydrogen (High)"))
                .as_deref(),
            Some("Gemini 4 Hydrogen (High)")
        );
    }

    #[test]
    fn model_bar_display_modes_cover_all_combinations() {
        use config::AgentModelBarMode as Mode;

        assert_eq!(format_tps(54.2), "54 tok/s");
        assert_eq!(format_tps(9.46), "9.5 tok/s");

        // Model-only mode always shows model name and hides secondary speed/elapsed.
        assert_eq!(
            format_model_bar_parts(Mode::Model, Some("Gemini 4 Neon (High)"), "Antigravity", Some(54.2), Some(5)),
            ModelBarDisplay {
                primary: "Gemini 4 Neon (High)".into(),
                secondary: None,
                speed_only_icon: false,
            }
        );

        // Speed-only mode shows speed when available, else working elapsed, else falls back to model.
        assert_eq!(
            format_model_bar_parts(Mode::Speed, Some("Gemini 4 Neon (High)"), "Antigravity", Some(54.2), Some(5)),
            ModelBarDisplay {
                primary: "54 tok/s".into(),
                secondary: None,
                speed_only_icon: true,
            }
        );
        assert_eq!(
            format_model_bar_parts(Mode::Speed, Some("Gemini 4 Neon (High)"), "Antigravity", None, Some(5)),
            ModelBarDisplay {
                primary: "5s".into(),
                secondary: None,
                speed_only_icon: false,
            }
        );
        assert_eq!(
            format_model_bar_parts(Mode::Speed, Some("Gemini 4 Neon (High)"), "Antigravity", None, None),
            ModelBarDisplay {
                primary: "Gemini 4 Neon (High)".into(),
                secondary: None,
                speed_only_icon: false,
            }
        );

        // Both mode shows model + speed (or elapsed when working without prior speed).
        assert_eq!(
            format_model_bar_parts(Mode::Both, Some("Gemini 4 Neon (High)"), "Antigravity", Some(54.2), Some(5)),
            ModelBarDisplay {
                primary: "Gemini 4 Neon (High)".into(),
                secondary: Some("54 tok/s".into()),
                speed_only_icon: false,
            }
        );
        assert_eq!(
            format_model_bar_parts(Mode::Both, Some("Gemini 4 Neon (High)"), "Antigravity", None, Some(5)),
            ModelBarDisplay {
                primary: "Gemini 4 Neon (High)".into(),
                secondary: Some("5s".into()),
                speed_only_icon: false,
            }
        );
        assert_eq!(
            format_model_bar_parts(Mode::Both, Some("Gemini 4 Neon (High)"), "Antigravity", None, None),
            ModelBarDisplay {
                primary: "Gemini 4 Neon (High)".into(),
                secondary: None,
                speed_only_icon: false,
            }
        );
    }

    #[test]
    fn split_model_effort_separates_effort_tags_and_preserves_other_parens() {
        assert_eq!(
            split_model_effort("Gemini 4 Hydrogen (High)"),
            ("Gemini 4 Hydrogen", Some("High"))
        );
        assert_eq!(
            split_model_effort("Gemini 4 Neon (XHigh)"),
            ("Gemini 4 Neon", Some("XHigh"))
        );
        assert_eq!(
            split_model_effort("Opus 4.6 (Med)"),
            ("Opus 4.6", Some("Med"))
        );
        assert_eq!(
            split_model_effort("Orchestrator (Neon)"),
            ("Orchestrator (Neon)", None)
        );
        assert_eq!(
            split_model_effort("GPT-5.3 Codex"),
            ("GPT-5.3 Codex", None)
        );
        assert_eq!(split_model_effort("54 tok/s"), ("54 tok/s", None));
        assert_eq!(split_model_effort("(High)"), ("(High)", None));
    }

    #[test]
    fn new_task_agent_selection_defaults_to_single_and_toggles_multi_select() {
        let mut selected = vec!["claude".to_string()];
        let mut multi = false;

        // Single-select switches directly and keeps the active choice if clicked again.
        apply_agent_chip_click(&mut selected, "codex", multi);
        assert_eq!(selected, vec!["codex"]);
        apply_agent_chip_click(&mut selected, "codex", multi);
        assert_eq!(selected, vec!["codex"]);

        // Enabling multi-select preserves the current choice and allows adding/removing.
        set_agent_multi_select(&mut selected, &mut multi, true);
        assert!(multi);
        assert_eq!(selected, vec!["codex"]);

        apply_agent_chip_click(&mut selected, "grok", multi);
        assert_eq!(selected, vec!["codex", "grok"]);
        apply_agent_chip_click(&mut selected, "claude", multi);
        assert_eq!(selected, vec!["codex", "grok", "claude"]);

        // Removing one leaves remaining choices, but cannot clear the last item.
        apply_agent_chip_click(&mut selected, "grok", multi);
        assert_eq!(selected, vec!["codex", "claude"]);

        // Turning off multi-select truncates back to a single primary selection.
        set_agent_multi_select(&mut selected, &mut multi, false);
        assert!(!multi);
        assert_eq!(selected, vec!["codex"]);
    }

    #[test]
    fn new_task_worktree_preview_and_footer_summary() {
        assert_eq!(worktree_branch_preview("", false), None);
        assert_eq!(worktree_branch_preview("   ", false), None);
        assert_eq!(worktree_branch_preview("修复登录", false), None);
        assert_eq!(
            worktree_branch_preview("fix-sftp-resume", false),
            Some("agent/fix-sftp-resume".into())
        );
        assert_eq!(
            worktree_branch_preview("fix-sftp-resume", true),
            Some("agent/fix-sftp-resume-*".into())
        );

        let choices = vec![
            ("claude".into(), "Claude Code".into(), "claude".into()),
            ("codex".into(), "Codex".into(), "codex".into()),
        ];
        let single_here = new_task_footer_summary(&["claude".into()], &choices, false, false);
        assert!(single_here.starts_with("Claude Code · "));
        let single_comp = new_task_footer_summary(&["claude".into()], &choices, true, true);
        assert_eq!(single_comp.matches(" · ").count(), 2);
        let fanout = new_task_footer_summary(
            &["claude".into(), "codex".into()],
            &choices,
            true,
            false,
        );
        assert!(fanout.contains('2'));
        assert_eq!(fanout.matches(" · ").count(), 1);
    }

    #[test]
    fn partition_agent_choices_splits_pinned_and_overflow() {
        let mk = |id: &str| (id.to_string(), id.to_uppercase(), id.to_string());
        let all = vec![
            mk("claude"),
            mk("codex"),
            mk("opencode"),
            mk("gemini"),
            mk("qwen"),
            mk("antigravity"),
        ];

        // No explicit pins: first 4 are primary, remaining 2 go to "More".
        let (pri, more) = partition_agent_choices(&all, &[], &["claude".into()]);
        assert_eq!(pri.len(), 4);
        assert_eq!(more.len(), 2);
        assert_eq!(more[0].0, "qwen");
        assert_eq!(more[1].0, "antigravity");

        // Selecting an overflow CLI temporarily surfaces it in primary while keeping it in `more`.
        let (pri2, more2) = partition_agent_choices(&all, &[], &["antigravity".into()]);
        assert_eq!(pri2.len(), 5);
        assert_eq!(pri2.last().unwrap().0, "antigravity");
        assert_eq!(more2.len(), 2);

        // Explicit pins determine primary order strictly; everything else goes to `more`.
        let pins = vec!["antigravity".into(), "claude".into()];
        let (pri3, more3) = partition_agent_choices(&all, &pins, &["antigravity".into()]);
        assert_eq!(
            pri3.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
            vec!["antigravity", "claude"]
        );
        assert_eq!(more3.len(), 4);

        // If none of the pinned CLIs are installed/available, fall back to default first 4.
        let (pri4, more4) = partition_agent_choices(&all, &["missing".into()], &[]);
        assert_eq!(pri4.len(), 4);
        assert_eq!(more4.len(), 2);
    }

    #[test]
    fn opencode_osc_title_cleaning_and_bidirectional_multi_session_switching() {
        assert_eq!(
            crate::termview::clean_osc_agent_title("OC | 账户额度查询"),
            "账户额度查询"
        );
        assert_eq!(
            crate::termview::clean_osc_agent_title("OpenCode — 重启当前服务"),
            "重启当前服务"
        );
        assert!(crate::termview::is_generic_title("OC", None));
        assert!(crate::termview::is_generic_title("opencode", None));
        assert!(crate::termview::is_generic_title("New session - 2026-12-10", None));
        assert!(!crate::termview::is_generic_title("账户额度查询", None));

        let sess_a = MatchCand {
            agent_id: "opencode".into(),
            cid: "ses_a".into(),
            workspace: Some("/repo".into()),
            first_ts: 1000,
            last_ts: 1100,
            ctx_reset: false,
            has_title: true,
            is_child: false,
            hints: vec!["账户额度查询".into(), "这个有多少额度？".into()],
        };
        let sess_b_older = MatchCand {
            agent_id: "opencode".into(),
            cid: "ses_b".into(),
            workspace: Some("/repo".into()),
            first_ts: 500,
            last_ts: 600,
            ctx_reset: false,
            has_title: true,
            is_child: false,
            hints: vec!["重启当前服务".into(), "停止当前服务重新启动".into()],
        };
        let subagent_child = MatchCand {
            agent_id: "opencode".into(),
            cid: "ses_child".into(),
            workspace: Some("/repo".into()),
            first_ts: 1105,
            last_ts: 1110,
            ctx_reset: false,
            has_title: true,
            is_child: true,
            hints: vec!["Explore codebase".into()],
        };

        // 1. Unbound OpenCode pane must NOT bind to a child/subagent session without OSC match.
        let unbound = UnboundPaneSnapshot {
            agent_id: "opencode".into(),
            cwd: Some("/repo".into()),
            started_unix: 1100,
            cleared_sids: HashSet::new(),
            cleared_at: 0,
            screen_compact: "welcome to opencode".into(),
            osc_clean: String::new(),
        };
        let res_child_only = plan_unbound_bindings(
            &[unbound],
            std::slice::from_ref(&subagent_child),
            &HashSet::new(),
            1112,
        );
        assert!(res_child_only.is_empty());

        // 2. Switching from newer `ses_a` to older `ses_b` inside the same OpenCode pane succeeds
        //    via OSC title (`OC | 重启当前服务`), even when stale text from `ses_a` lingers in scrollback.
        let bp_switch_to_b = vec![BoundPaneSnapshot {
            agent_id: "opencode".into(),
            cwd: Some("/repo".into()),
            cur_sid: "ses_a".into(),
            cur_updated: 1100,
            cur_hints: sess_a.hints.clone(),
            cleared_sids: HashSet::new(),
            screen_compact: "账户额度查询 重启当前服务".into(),
            osc_clean: compact_match_lower("重启当前服务"),
        }];
        let mut bound = ["ses_a".to_string()].into_iter().collect::<HashSet<_>>();
        let handoffs = plan_bound_clear_handoffs(
            &bp_switch_to_b,
            &[sess_b_older.clone(), subagent_child.clone()],
            &mut bound,
        );
        assert_eq!(handoffs, vec![(0, "ses_b".to_string(), false)]);

        // 3. Switching BACK from `ses_b` to `ses_a` works bidirectionally.
        let bp_switch_back = vec![BoundPaneSnapshot {
            agent_id: "opencode".into(),
            cwd: Some("/repo".into()),
            cur_sid: "ses_b".into(),
            cur_updated: 600,
            cur_hints: sess_b_older.hints.clone(),
            cleared_sids: HashSet::new(),
            screen_compact: "这个有多少额度？".into(),
            osc_clean: compact_match_lower("账户额度查询"),
        }];
        let mut bound2 = ["ses_b".to_string()].into_iter().collect::<HashSet<_>>();
        let handoffs_back = plan_bound_clear_handoffs(
            &bp_switch_back,
            &[sess_a, subagent_child],
            &mut bound2,
        );
        assert_eq!(handoffs_back, vec![(0, "ses_a".to_string(), false)]);
    }

    #[test]
    fn working_elapsed_label_formats_seconds_and_minutes() {
        assert_eq!(working_elapsed_label(None), None);
        assert_eq!(working_elapsed_label(Some(0)), Some("0s".to_string()));
        assert_eq!(working_elapsed_label(Some(45)), Some("45s".to_string()));
        assert_eq!(working_elapsed_label(Some(125)), Some("2m".to_string()));
    }

    #[test]
    fn project_has_hidden_running_detects_collapsed_and_truncated_rows() {
        assert!(project_has_hidden_running(true, true, []));
        assert!(!project_has_hidden_running(true, false, []));
        assert!(project_has_hidden_running(
            false,
            true,
            [Some(AgentState::Idle), Some(AgentState::Working)]
        ));
        assert!(!project_has_hidden_running(
            false,
            true,
            [Some(AgentState::Idle), Some(AgentState::Done), None]
        ));
    }

    #[test]
    fn fresh_agy_pane_ignores_workspace_fallback_osc_title_and_stale_substrings() {
        assert_eq!(
            clean_non_generic_osc_title("Antigravity · DXAiFlow", Some("/Users/dev/DXAiFlow")),
            ""
        );
        assert_eq!(
            clean_non_generic_osc_title("Antigravity · Real Task Title", Some("/Users/dev/DXAiFlow")),
            "real task title"
        );

        let old_proj_named_cand = MatchCand {
            agent_id: "agy".into(),
            cid: "d5ddb896".into(),
            workspace: Some("/Users/dev/DXAiFlow".into()),
            first_ts: 1000,
            last_ts: 1100,
            ctx_reset: false,
            has_title: true,
            is_child: false,
            hints: vec!["DXAiFlow 自动审批与个人偏好增强任务规划".into()],
        };
        let old_mid_substring_cand = MatchCand {
            agent_id: "agy".into(),
            cid: "other-old".into(),
            workspace: Some("/Users/dev/DXAiFlow".into()),
            first_ts: 1000,
            last_ts: 1100,
            ctx_reset: false,
            has_title: true,
            is_child: false,
            hints: vec!["排查审批流中出现的异常问题".into()],
        };
        let fresh_pane = UnboundPaneSnapshot {
            agent_id: "agy".into(),
            cwd: Some("/Users/dev/DXAiFlow".into()),
            started_unix: 2000,
            cleared_sids: HashSet::new(),
            cleared_at: 0,
            screen_compact: "antigravity cli 1.5.32 orchestrator".into(),
            osc_clean: clean_non_generic_osc_title(
                "Antigravity · DXAiFlow",
                Some("/Users/dev/DXAiFlow"),
            ),
        };
        let bound = plan_unbound_bindings(
            &[fresh_pane],
            &[old_proj_named_cand, old_mid_substring_cand.clone()],
            &HashSet::new(),
            2005,
        );
        assert!(
            bound.is_empty(),
            "fresh agy pane must not falsely bind to an old session via folder OSC title: {bound:?}"
        );

        assert_eq!(
            score_content_match("审批流中", "", &old_mid_substring_cand.hints, false),
            0
        );
        assert!(
            score_content_match("排查审批流中出现的异常", "", &old_mid_substring_cand.hints, false)
                >= 2000
        );
    }

    #[test]
    fn uuid_title_detection_and_deterministic_project_marks() {
        assert!(looks_like_raw_uuid("27d154c7-5e6d-4c58-a123-456789abcdef"));
        assert!(looks_like_raw_uuid("39105625-57db-4f33-b"));
        assert!(!looks_like_raw_uuid("Implement Doc Nova stable IDs"));
        assert!(!looks_like_raw_uuid("fix-123"));

        assert!(friendly_conv_title("27d154c7-5e6d-4c58-a123-456789abcdef", Some("agy"))
            .contains("Antigravity"));
        assert_eq!(
            friendly_conv_title("Implement Doc Nova", Some("agy")),
            "Implement Doc Nova"
        );

        assert_eq!(
            project_mark_color("doc-nova", true),
            project_mark_color("DOC-NOVA", true)
        );
    }
}
