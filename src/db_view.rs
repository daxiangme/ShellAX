//! Database tab content (v0.2 PRD §6.4/§6.5): a table browser with server-side paging,
//! filtering, sorting and staged editing (plus structure and DDL views), or a SQL editor with
//! completion, highlighting, history and result tabs. Lives inside a layout leaf
//! (`TermView.db`) so tabs, splits and layout restore work as for terminals.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, App, Context, Entity, FontWeight, Hsla, ScrollHandle, SharedString,
    WeakEntity, Window,
};
use gpui_component::date_picker::{DatePicker, DatePickerEvent, DatePickerState, DateTime};
use gpui_component::time_field::{TimeField, TimeFieldEvent, TimeFieldState, TimePrecision};
use gpui_component::highlighter::{Diagnostic, DiagnosticSeverity};
use gpui_component::input::{
    Editor, EditorState, Enter, Escape, IndentInline, InputEvent, InputState, MoveDown, MoveUp,
    RopeExt,
};
use gpui_component::table::{Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState};
use ssh_term_proto::db::{
    self, alter, complete, dialect, edit, export, history, live::Live, split, CancelSlot,
    ColumnInfo, ResultSet, RunOpts,
};
use ssh_term_proto::i18n::{t, tf};
use ssh_term_proto::session_store::PaneSave;

use crate::activity::{log_push, ExecLog};
use crate::theme::{c, cur};
use crate::ui::{self, icon, IconName};

/// Rows/columns behind a grid. `owner` pages and sorts through the view.
pub struct Grid {
    cols: Vec<ColumnInfo>,
    widths: Vec<f32>,
    rows: Vec<Vec<Option<String>>>,
    more: bool,
    busy: bool,
    server_sort: bool,
    sort: Option<(usize, bool)>,
    owner: WeakEntity<DbView>,
    /// Staged edits of loaded rows: (row, column) -> new value.
    edits: HashMap<(usize, usize), Option<String>>,
    /// Loaded rows marked for deletion.
    deleted: BTreeSet<usize>,
    /// Multi-select Delete Mode active in this table grid.
    delete_mode: bool,
    /// Loaded rows checked in Delete Mode.
    del_selected: BTreeSet<usize>,
    /// New rows (shown after the loaded ones): column -> value for the cells the user set.
    added: Vec<HashMap<usize, Option<String>>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    Plain,
    Edited,
    Added,
    Default,
    Deleted,
}

impl Grid {
    fn new(owner: WeakEntity<DbView>, server_sort: bool) -> Self {
        Self {
            cols: vec![],
            widths: vec![],
            rows: vec![],
            more: false,
            busy: false,
            server_sort,
            sort: None,
            owner,
            edits: HashMap::new(),
            deleted: BTreeSet::new(),
            delete_mode: false,
            del_selected: BTreeSet::new(),
            added: vec![],
        }
    }
    /// Value shown at (row, col) with its staging state.
    fn shown(&self, row: usize, col: usize) -> (Option<String>, Mark) {
        let n = self.rows.len();
        if row >= n {
            return match self.added.get(row - n).and_then(|m| m.get(&col)) {
                Some(v) => (v.clone(), Mark::Added),
                None => (None, Mark::Default),
            };
        }
        let orig = self
            .rows
            .get(row)
            .and_then(|r| r.get(col))
            .cloned()
            .flatten();
        if self.deleted.contains(&row) {
            return (orig, Mark::Deleted);
        }
        match self.edits.get(&(row, col)) {
            Some(v) => (v.clone(), Mark::Edited),
            None => (orig, Mark::Plain),
        }
    }
    fn pending(&self) -> usize {
        self.edits
            .keys()
            .map(|k| k.0)
            .collect::<BTreeSet<_>>()
            .len()
            + self.deleted.len()
            + self.added.len()
    }
    fn clear_staged(&mut self) {
        self.edits.clear();
        self.deleted.clear();
        self.del_selected.clear();
        self.added.clear();
    }
    fn set(&mut self, cols: Vec<ColumnInfo>, rows: Vec<Vec<Option<String>>>) {
        self.widths = col_widths(&cols, &rows);
        self.cols = cols;
        self.rows = rows;
    }
}

/// Width per column from the header and the first rows: ~7px per char, 72..360.
/// 日期/时间列类型 → (格式, 是否含时间)；TIME 类型无日期，不适用。
fn date_kind(ty: &str) -> Option<(&'static str, bool)> {
    if ty.contains("timestamp") || ty.contains("datetime") {
        Some(("%Y-%m-%d %H:%M:%S", true))
    } else if ty.starts_with("date") {
        Some(("%Y-%m-%d", false))
    } else {
        None
    }
}

fn col_widths(cols: &[ColumnInfo], rows: &[Vec<Option<String>>]) -> Vec<f32> {
    cols.iter()
        .enumerate()
        .map(|(i, col)| {
            let data = rows
                .iter()
                .take(100)
                .map(|r| {
                    r.get(i)
                        .and_then(|v| v.as_deref())
                        .map_or(4, |s| s.chars().take(60).count())
                })
                .max()
                .unwrap_or(0);
            let chars = data.max(col.name.chars().count() + 2);
            (chars as f32 * 7.0 + 24.0).clamp(72.0, 360.0)
        })
        .collect()
}

/// One-line cell text: NULL marker, newlines/tabs flattened, long values cut.
fn cell_display(v: Option<&str>) -> String {
    match v {
        None => "NULL".into(),
        Some(s) => {
            let mut o: String = s
                .chars()
                .take(500)
                .map(|ch| {
                    if ch == '\n' || ch == '\r' || ch == '\t' {
                        ' '
                    } else {
                        ch
                    }
                })
                .collect();
            if s.chars().count() > 500 {
                o.push('…');
            }
            o
        }
    }
}

impl TableDelegate for Grid {
    fn columns_count(&self, _: &App) -> usize {
        self.cols.len() + usize::from(self.delete_mode)
    }
    fn rows_count(&self, _: &App) -> usize {
        self.rows.len() + self.added.len()
    }
    fn column(&self, i: usize, _: &App) -> Column {
        if self.delete_mode && i == 0 {
            return Column::new(SharedString::from("del-sel"), SharedString::from("✓"))
                .width(px(38.))
                .resizable(false);
        }
        let di = i - usize::from(self.delete_mode);
        let ci = &self.cols[di];
        let mut col = Column::new(
            SharedString::from(format!("c{di}")),
            SharedString::from(ci.name.clone()),
        )
        .width(px(self.widths.get(di).copied().unwrap_or(120.)))
        .resizable(true)
        .sortable();
        if let Some((s, desc)) = self.sort {
            if s == di {
                col = if desc {
                    col.descending()
                } else {
                    col.ascending()
                };
            }
        }
        col
    }
    fn perform_sort(
        &mut self,
        col: usize,
        sort: ColumnSort,
        _w: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        if self.delete_mode && col == 0 {
            return;
        }
        let data_col = col - usize::from(self.delete_mode);
        let prev = self.sort;
        self.sort = match sort {
            ColumnSort::Ascending => Some((data_col, false)),
            ColumnSort::Descending => Some((data_col, true)),
            ColumnSort::Default => None,
        };
        if self.server_sort {
            let o = self.owner.clone();
            cx.spawn(async move |_, cx| {
                let _ = o.update(cx, |v, cx| v.sort_changed(prev, cx));
            })
            .detach();
        } else {
            // ad-hoc result: sort what is loaded, NULLs first, numbers numerically
            let key =
                |v: &Option<String>| v.as_deref().map(|s| (s.parse::<f64>().ok(), s.to_string()));
            match self.sort {
                Some((i, desc)) => self.rows.sort_by(|a, b| {
                    let o = key(&a[i])
                        .partial_cmp(&key(&b[i]))
                        .unwrap_or(std::cmp::Ordering::Equal);
                    if desc {
                        o.reverse()
                    } else {
                        o
                    }
                }),
                None => {}
            }
        }
    }
    fn render_td(
        &mut self,
        row: usize,
        col: usize,
        _w: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let th = cur();
        if self.delete_mode && col == 0 {
            let checked = row < self.rows.len() && self.del_selected.contains(&row);
            return div()
                .w_full()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(checked, |d| d.bg(c(th.error).opacity(0.12)))
                .when(row < self.rows.len(), |d| {
                    d.child(
                        div()
                            .size(px(14.))
                            .rounded(px(ui::R_SM))
                            .border_1()
                            .border_color(if checked {
                                c(th.error)
                            } else {
                                crate::theme::control_border()
                            })
                            .bg(if checked {
                                c(th.error)
                            } else {
                                gpui::transparent_black()
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(checked, |b| b.child(icon(IconName::Check, 10., gpui::white()))),
                    )
                })
                .into_any_element();
        }
        let data_col = col - usize::from(self.delete_mode);
        let del_checked = self.delete_mode && row < self.rows.len() && self.del_selected.contains(&row);
        let (v, mark) = self.shown(row, data_col);
        let text = if mark == Mark::Default {
            t("db.default_value").to_string()
        } else {
            cell_display(v.as_deref())
        };
        div()
            .w_full()
            .h_full()
            .flex()
            .items_center()
            .whitespace_nowrap()
            .overflow_hidden()
            .text_ellipsis()
            .font_family(ui::mono_family())
            .text_size(px(ui::fs_mono()))
            .when(self.delete_mode, |d| d.cursor_pointer())
            .when(v.is_none(), |d| d.italic().text_color(c(th.overlay0)))
            .when(mark == Mark::Edited, |d| d.bg(c(th.warning).opacity(0.22)))
            .when(mark == Mark::Added || mark == Mark::Default, |d| {
                d.bg(c(th.success).opacity(0.14))
            })
            .when(mark == Mark::Deleted, |d| {
                d.line_through()
                    .text_color(c(th.error))
                    .bg(c(th.error).opacity(0.10))
            })
            .when(del_checked && mark != Mark::Deleted, |d| {
                d.bg(c(th.error).opacity(0.12)).text_color(c(th.error))
            })
            .child(text)
            .into_any_element()
    }
    fn cell_text(&self, row: usize, col: usize, _: &App) -> String {
        if self.delete_mode && col == 0 {
            return if row < self.rows.len() && self.del_selected.contains(&row) {
                "✓".into()
            } else {
                String::new()
            };
        }
        let data_col = col - usize::from(self.delete_mode);
        self.shown(row, data_col)
            .0
            .unwrap_or_else(|| "NULL".into())
    }
    fn render_empty(
        &mut self,
        _w: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(ui::fs_small()))
            .text_color(c(cur().overlay0))
            .child(if self.busy {
                t("db.loading")
            } else {
                t("db.no_rows")
            })
    }
    fn loading(&self, _: &App) -> bool {
        self.busy && self.rows.is_empty()
    }
    fn has_more(&self, _: &App) -> bool {
        self.more && !self.busy
    }
    fn load_more(&mut self, _w: &mut Window, cx: &mut Context<TableState<Self>>) {
        self.busy = true;
        let o = self.owner.clone();
        cx.spawn(async move |_, cx| {
            let _ = o.update(cx, |v, cx| v.load_page(false, cx));
        })
        .detach();
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Sub {
    Data,
    Structure,
    Ddl,
}

#[derive(Clone, Copy, PartialEq)]
enum Pop {
    Export,
    History,
    Saved,
}

/// What to do once staged edits may be dropped.
#[derive(Clone, Copy)]
enum Next {
    Reload,
    Where,
    /// sort already changed; the previous one is restored on cancel
    Sort(Option<(usize, bool)>),
}

/// What to do after confirming exit from Delete Mode with unsaved selections/condition.
#[derive(Clone, Copy)]
enum DeleteExitNext {
    StayData,
    SwitchSub(Sub),
    Next(Next),
}

/// Something waiting for the user's OK.
enum Ask {
    /// Staged edits would be lost.
    Discard(Next),
    /// Structure change statements.
    Alter(Vec<String>),
    /// User SQL with a dangerous / production write; `stmt` is the one shown.
    Run {
        sql: String,
        stmt: String,
        base_offset: usize,
    },
    /// Staged grid changes.
    Commit(Vec<String>),
    /// Rows from a file.
    Import {
        stmts: Vec<String>,
        rows: usize,
        file: String,
    },
    /// Delete Mode execution confirmation (batch multi-select or conditional WHERE delete).
    DeleteConfirm {
        stmts: Vec<String>,
        affected: Option<u64>,
        by_condition: bool,
    },
    /// Leaving Delete Mode while rows are checked or a condition is typed without executing.
    ExitDelete {
        selected: usize,
        has_cond: bool,
        after: DeleteExitNext,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResultLoc {
    /// 1-based statement index within the executed batch.
    stmt_no: usize,
    /// Total statements in the executed batch.
    stmt_total: usize,
    /// Byte range of the statement's SQL body (skipping leading comments) in the editor snapshot.
    byte_range: std::ops::Range<usize>,
    /// Byte range of the first SQL code line (used for editor error underline / diagnostic).
    diag_range: std::ops::Range<usize>,
    /// 1-based `(start_line, end_line)` in the editor snapshot.
    line_range: (usize, usize),
}

fn build_exec_plan(editor_text: &str, sql: &str, base_offset: usize) -> Vec<(String, ResultLoc)> {
    let stmts = split::split(sql);
    let total = stmts.len();
    let matches_editor =
        editor_text.get(base_offset..base_offset.saturating_add(sql.len())) == Some(sql);
    stmts
        .into_iter()
        .enumerate()
        .map(|(i, st)| {
            let code_rel = split::first_code_offset(&st.text);
            let (src, rel_base) = if matches_editor {
                (editor_text, base_offset)
            } else {
                (sql, 0)
            };
            let code_start = (rel_base + st.start + code_rel).min(src.len());
            let code_end = (rel_base + st.end).clamp(code_start, src.len());
            let line_range = split::line_span(src, code_start, code_end);
            let diag_range = split::first_line_range(src, code_start, code_end);
            let loc = ResultLoc {
                stmt_no: i + 1,
                stmt_total: total,
                byte_range: code_start..code_end,
                diag_range,
                line_range,
            };
            (st.text, loc)
        })
        .collect()
}

fn align_result_locs(sets: &[ResultSet], plan: &[(String, ResultLoc)]) -> Vec<Option<ResultLoc>> {
    if sets.len() == plan.len() && sets.iter().zip(plan).all(|(r, (s, _))| r.sql == *s) {
        return plan.iter().map(|(_, loc)| Some(loc.clone())).collect();
    }
    let mut out = Vec::with_capacity(sets.len());
    let mut pi = 0usize;
    for (idx, rs) in sets.iter().enumerate() {
        if pi < plan.len() && rs.sql == plan[pi].0 {
            out.push(Some(plan[pi].1.clone()));
            let same_next_set = sets.get(idx + 1).is_some_and(|n| n.sql == plan[pi].0);
            let same_next_plan = plan.get(pi + 1).is_some_and(|n| n.0 == plan[pi].0);
            if !same_next_set || same_next_plan {
                pi += 1;
            }
        } else {
            out.push(None);
        }
    }
    out
}

#[derive(Clone)]
pub struct EditorResize;
impl Render for EditorResize {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Default editor share of the query area's height (editor above, a shorter results pane below).
pub const EDITOR_RATIO: f32 = 0.72;
/// Smallest height either card may be dragged to.
const SPLIT_MIN_PX: f32 = 60.;

/// Editor share for a drag at `y` px from the top of an area `total` px high.
pub fn split_ratio(y: f32, total: f32) -> f32 {
    if total <= 2. * SPLIT_MIN_PX {
        return EDITOR_RATIO;
    }
    (y.clamp(SPLIT_MIN_PX, total - SPLIT_MIN_PX) / total).clamp(0.05, 0.95)
}

/// Structure designer rows. `orig` is the server's definition (None = new).
struct DCol {
    orig: Option<alter::ColDef>,
    name: Entity<InputState>,
    ty: Entity<InputState>,
    default: Entity<InputState>,
    comment: Entity<InputState>,
    nullable: bool,
    dropped: bool,
}
struct DIdx {
    orig: Option<alter::IndexDef>,
    name: Entity<InputState>,
    cols: Entity<InputState>,
    unique: bool,
    dropped: bool,
}
struct DFk {
    orig: Option<alter::FkDef>,
    name: Entity<InputState>,
    cols: Entity<InputState>,
    ref_table: Entity<InputState>,
    ref_cols: Entity<InputState>,
    on_delete: Entity<InputState>,
    on_update: Entity<InputState>,
    dropped: bool,
}
#[derive(Default)]
struct Design {
    cols: Vec<DCol>,
    idx: Vec<DIdx>,
    fks: Vec<DFk>,
}

type DesignSrc = (Vec<ColumnInfo>, Vec<alter::IndexDef>, Vec<alter::FkDef>);

fn input(window: &mut Window, cx: &mut App, v: &str, ph: &str) -> Entity<InputState> {
    let (v, ph) = (v.to_string(), ph.to_string());
    cx.new(|cx| InputState::new(window, cx).placeholder(ph).default_value(v))
}
fn val(i: &Entity<InputState>, cx: &App) -> String {
    i.read(cx).value().trim().to_string()
}

/// What a pane shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub conn: String,
    pub database: String,
    pub schema: Option<String>,
    pub table: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CompTarget {
    Sql = 0,
    Where = 1,
    DelWhere = 2,
}

struct CompMenu {
    target: CompTarget,
    prefix: String,
    items: Vec<complete::Item>,
    sel: usize,
    cursor: usize,
    text_len: usize,
}

pub struct DbView {
    pub target: Target,
    pub title: String,
    conn_name: String,
    read_only: bool,
    production: bool,
    live: Option<Arc<Live>>,
    conn_err: Option<String>,
    rt: tokio::runtime::Handle,
    log: ExecLog,
    grid: Entity<TableState<Grid>>,
    // table mode
    where_in: Entity<EditorState>,
    /// WHERE 补全用的列名（名称, 类型）。
    where_cols: crate::db_editor::SharedCols,
    applied_where: String,
    total: Option<u64>,
    sub: Sub,
    /// Columns with key info (table mode), for editing and the structure view.
    table_cols: Option<Result<Vec<ColumnInfo>, String>>,
    /// In-page search & highlight for the Structure view / Designer (Cmd+F / Ctrl+F).
    struct_search_open: bool,
    struct_search_in: Entity<InputState>,
    struct_search_cur: usize,
    struct_search_filter: bool,
    struct_scroll: ScrollHandle,
    /// Recently copied column `(row_index, col_name)` in the Structure view for brief check feedback.
    struct_copied: Option<(usize, String)>,
    struct_copy_seq: u64,
    design_scroll: ScrollHandle,
    ddl: Option<Result<String, String>>,
    ddl_ed: Entity<EditorState>,
    /// DDL text waiting to be put into `ddl_ed` (needs a window, so done at render).
    pending_ddl: Option<String>,
    /// Table mode Delete Mode state (multi-select rows + conditional DELETE preview).
    delete_mode: bool,
    del_where_in: Entity<EditorState>,
    del_note: Option<String>,
    del_counting: bool,
    cell_in: Entity<InputState>,
    sel: Option<(usize, usize)>,
    edit_note: Option<String>,
    done_note: Option<String>,
    /// 新增行弹窗：(列序号, 输入框)。
    add_form: Option<Vec<(usize, Entity<InputState>)>>,
    /// 新增行弹窗中日期/时间列的选择器；选择后回写对应输入框。
    add_pickers: HashMap<usize, (Entity<DatePickerState>, gpui::Subscription)>,
    /// 纯 TIME 列的时间选择器。
    add_times: HashMap<usize, (Entity<TimeFieldState>, gpui::Subscription)>,
    // query mode
    editor: Entity<EditorState>,
    editor_h: f32,
    /// 用户手动拖过分割条后为 true；此时查询完成不再自动改回 50%。
    editor_h_manual: bool,
    /// 平滑过渡分割比例的动画标识（用于取消被新动画或手动拖拽打断的旧动画）。
    editor_anim: Option<Instant>,
    comp: crate::db_editor::SharedComp,
    comp_menu: Option<CompMenu>,
    comp_scroll: ScrollHandle,
    comp_inserting: bool,
    comp_lens: [usize; 3],
    comp_gen: u64,
    _comp_task: Option<gpui::Task<()>>,
    hist: history::Store,
    hist_in: Entity<InputState>,
    save_in: Entity<InputState>,
    results: Vec<ResultSet>,
    result_locs: Vec<Option<ResultLoc>>,
    result_ix: usize,
    locs_stale: bool,
    edit_seq: u64,
    pop: Option<Pop>,
    /// Popover just closed by a click outside: a click on its own button then must not reopen it.
    pop_closed: Option<(Pop, Instant)>,
    /// SQL loaded from a file, put into the editor at render (needs a window).
    pending_sql: Option<String>,
    design: Option<Design>,
    design_src: Option<DesignSrc>,
    design_err: Option<String>,
    ask: Option<Ask>,
    status: String,
    status_seq: u64,
    error: Option<String>,
    busy: bool,
    /// Bumped per request; late answers of an older request are dropped.
    gen: u64,
    /// The running query's cancel handle (query mode).
    slot: Option<Arc<CancelSlot>>,
    /// Background work that holds the driver. Aborted before a reconnect so the old session is released.
    inflight: Vec<tokio::task::AbortHandle>,
    _subs: Vec<gpui::Subscription>,
    /// Saved query file this editor belongs to (Ctrl+S writes it).
    pub saved_file: Option<std::path::PathBuf>,
    /// Open the structure designer once the columns have loaded.
    pending_design: bool,
    /// New MySQL table: the designer builds CREATE TABLE instead of ALTER.
    creating: bool,
    create_name: Option<Entity<InputState>>,
    /// Table name to adopt, and the tree group to refresh, after CREATE succeeds.
    pending_table: Option<String>,
    refresh_key: Option<String>,
}

/// Ask the connection tree to reload a node or group.
#[derive(Clone)]
pub enum DbEvent {
    Refresh(String),
    OpenQuery(Target, String),
    Toast(String),
}
impl gpui::EventEmitter<DbEvent> for DbView {}

/// What the tree asked for when it opened a table tab.
#[derive(Clone, Copy, PartialEq)]
pub enum Intent {
    Design,
    Export,
}

impl DbView {
    pub fn new(
        target: Target,
        sql: String,
        rt: tokio::runtime::Handle,
        log: ExecLog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let me = cx.entity().downgrade();
        let table_mode = target.table.is_some();
        let grid = cx.new(|cx| {
            TableState::new(Grid::new(me.clone(), table_mode), window, cx)
                .col_movable(false)
                .cell_selectable(table_mode)
        });
        let where_cols: crate::db_editor::SharedCols = Default::default();
        let where_in = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .soft_wrap(false)
                .searchable(false)
                .submit_on_enter(true)
                .placeholder(t("db.where_placeholder"))
        });
        let comp: crate::db_editor::SharedComp = Default::default();
        let sql_len = sql.len();
        let editor = cx.new(|cx| {
            let mut e = EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .placeholder(t("db.sql_placeholder"))
                .default_value(sql);
            crate::db_editor::install_highlighter(&mut e, cx);
            e
        });
        let ddl_ed = cx.new(|cx| {
            let mut e = EditorState::new(window, cx)
                .language("sql")
                .line_number(true);
            crate::db_editor::install_highlighter(&mut e, cx);
            e
        });
        let cell_in = cx.new(|cx| InputState::new(window, cx).placeholder("NULL"));
        let del_where_in = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .soft_wrap(false)
                .searchable(false)
                .submit_on_enter(true)
                .placeholder(t("db.del_cond_ph"))
        });
        let hist_in = cx.new(|cx| InputState::new(window, cx).placeholder(t("db.history_search")));
        let save_in = cx.new(|cx| InputState::new(window, cx).placeholder(t("db.saved_name")));
        let struct_search_in =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("db.struct_search_ph")));
        let mut subs = vec![];
        // 编辑、滚动后重画，让每条语句的运行图标跟上行位置。
        subs.push(cx.observe(&editor, |this, ed, cx| {
            this.check_comp_cursor(CompTarget::Sql, ed, cx);
            cx.notify();
        }));
        subs.push(cx.subscribe_in(
            &editor,
            window,
            |this: &mut Self, _, ev: &InputEvent, w, cx| match ev {
                InputEvent::Change => {
                    this.edit_seq = this.edit_seq.wrapping_add(1);
                    if !this.result_locs.is_empty() {
                        this.locs_stale = true;
                    }
                    this.on_comp_change(CompTarget::Sql, false, w, cx);
                }
                InputEvent::Blur => {
                    if this
                        .comp_menu
                        .as_ref()
                        .is_some_and(|m| m.target == CompTarget::Sql)
                    {
                        this.close_comp(cx);
                    }
                }
                _ => {}
            },
        ));
        subs.push(cx.subscribe_in(
            &struct_search_in,
            window,
            |this: &mut Self, _, ev: &InputEvent, _w, cx| match ev {
                InputEvent::Change => {
                    this.struct_search_cur = 0;
                    this.scroll_to_active_struct_match(cx);
                    cx.notify();
                }
                InputEvent::PressEnter { shift, .. } => {
                    this.step_struct_match(if *shift { -1 } else { 1 }, cx);
                }
                _ => {}
            },
        ));
        subs.push(cx.observe(&where_in, |this, ed, cx| {
            this.check_comp_cursor(CompTarget::Where, ed, cx);
        }));
        subs.push(cx.subscribe_in(
            &where_in,
            window,
            |this: &mut Self, _, ev: &InputEvent, w, cx| match ev {
                InputEvent::PressEnter { .. } => this.guarded(Next::Where, cx),
                InputEvent::Change => {
                    this.on_comp_change(CompTarget::Where, false, w, cx);
                    cx.notify();
                }
                InputEvent::Blur => {
                    if this
                        .comp_menu
                        .as_ref()
                        .is_some_and(|m| m.target == CompTarget::Where)
                    {
                        this.close_comp(cx);
                    }
                    cx.notify();
                }
                InputEvent::Focus => cx.notify(),
            },
        ));
        subs.push(cx.subscribe_in(
            &cell_in,
            window,
            |this: &mut Self, st, ev: &InputEvent, _w, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    let v = st.read(cx).value().to_string();
                    this.stage(Some(v), cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &save_in,
            window,
            |this: &mut Self, _, ev: &InputEvent, w, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.save_query(w, cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &hist_in,
            window,
            |_this: &mut Self, _, ev: &InputEvent, _w, cx| {
                if let InputEvent::Change = ev {
                    cx.notify();
                }
            },
        ));
        subs.push(cx.observe(&del_where_in, |this, ed, cx| {
            this.check_comp_cursor(CompTarget::DelWhere, ed, cx);
        }));
        subs.push(cx.subscribe_in(
            &del_where_in,
            window,
            |this: &mut Self, _, ev: &InputEvent, w, cx| match ev {
                InputEvent::PressEnter { .. } => this.prepare_conditional_delete(cx),
                InputEvent::Change => {
                    this.on_comp_change(CompTarget::DelWhere, false, w, cx);
                    cx.notify();
                }
                InputEvent::Blur => {
                    if this
                        .comp_menu
                        .as_ref()
                        .is_some_and(|m| m.target == CompTarget::DelWhere)
                    {
                        this.close_comp(cx);
                    }
                    cx.notify();
                }
                InputEvent::Focus => cx.notify(),
            },
        ));
        subs.push(cx.subscribe_in(
            &grid,
            window,
            |this: &mut Self, _, ev: &TableEvent, w, cx| match ev {
                TableEvent::SelectCell(r, col) => this.select_cell(*r, *col, w, cx),
                TableEvent::DoubleClickedCell(r, col) => {
                    if this.delete_mode {
                        return;
                    }
                    this.select_cell(*r, *col, w, cx);
                    this.cell_in.update(cx, |s, cx| s.focus(w, cx));
                }
                _ => {}
            },
        ));
        let (conn_name, read_only, production) = conn_meta(&target.conn);
        let mut me = Self {
            title: String::new(),
            target,
            conn_name,
            read_only,
            production,
            live: None,
            conn_err: None,
            rt,
            log,
            grid,
            where_in,
            where_cols,
            applied_where: String::new(),
            total: None,
            sub: Sub::Data,
            table_cols: None,
            struct_search_open: false,
            struct_search_in,
            struct_search_cur: 0,
            struct_search_filter: false,
            struct_scroll: ScrollHandle::new(),
            struct_copied: None,
            struct_copy_seq: 0,
            design_scroll: ScrollHandle::new(),
            ddl: None,
            ddl_ed,
            pending_ddl: None,
            delete_mode: false,
            del_where_in,
            del_note: None,
            del_counting: false,
            cell_in,
            sel: None,
            edit_note: None,
            done_note: None,
            add_form: None,
            add_pickers: HashMap::new(),
            add_times: HashMap::new(),
            editor,
            editor_h: EDITOR_RATIO,
            editor_h_manual: false,
            editor_anim: None,
            comp,
            comp_menu: None,
            comp_scroll: ScrollHandle::new(),
            comp_inserting: false,
            comp_lens: [sql_len, 0, 0],
            comp_gen: 0,
            _comp_task: None,
            hist: history::Store::load(),
            hist_in,
            save_in,
            results: vec![],
            result_locs: vec![],
            result_ix: 0,
            locs_stale: false,
            edit_seq: 0,
            pop: None,
            pop_closed: None,
            pending_sql: None,
            design: None,
            design_src: None,
            design_err: None,
            ask: None,
            saved_file: None,
            pending_design: false,
            creating: false,
            create_name: None,
            pending_table: None,
            refresh_key: None,
            status: String::new(),
            status_seq: 0,
            error: None,
            busy: false,
            gen: 0,
            slot: None,
            inflight: vec![],
            _subs: subs,
        };
        me.title = me.make_title();
        me
    }

    fn make_title(&self) -> String {
        match &self.target.table {
            Some(tb) => tb.clone(),
            None => format!(
                "{} · {}",
                t("db.query"),
                if self.target.database.is_empty() {
                    self.conn_name.clone()
                } else {
                    self.target.database.clone()
                }
            ),
        }
    }
    pub fn table_mode(&self) -> bool {
        self.target.table.is_some()
    }

    /// Breadcrumb for the status bar: connection › database › schema › table.
    pub fn crumbs(&self) -> String {
        let mut v = vec![self.conn_name.clone()];
        if !self.target.database.is_empty() {
            v.push(self.target.database.clone());
        }
        if let Some(s) = &self.target.schema {
            v.push(s.clone());
        }
        if let Some(tb) = &self.target.table {
            v.push(tb.clone());
        }
        v.join(" › ")
    }

    pub fn save(&self, cx: &App) -> PaneSave {
        let sql = if self.table_mode() {
            String::new()
        } else {
            self.editor.read(cx).value().to_string()
        };
        PaneSave::Db {
            conn: self.target.conn.clone(),
            database: self.target.database.clone(),
            schema: self.target.schema.clone(),
            table: self.target.table.clone(),
            sql,
            editor_h: (!self.table_mode() && (self.editor_h - EDITOR_RATIO).abs() >= 0.01)
                .then_some(self.editor_h),
        }
    }
    /// Restore the saved editor share (a ratio; older pixel values are ignored → default).
    pub fn set_editor_h(&mut self, r: f32) {
        self.editor_h = if r > 0. && r < 1. {
            r.clamp(0.05, 0.95)
        } else {
            EDITOR_RATIO
        };
        self.editor_h_manual = (self.editor_h - EDITOR_RATIO).abs() >= 0.01
            && (self.editor_h - 0.5).abs() >= 0.01;
    }

    /// 平滑动画调整编辑器与结果区的高度比例；减少动效开启或差值极小时直接到位。
    fn animate_editor_h(&mut self, to: f32, cx: &mut Context<Self>) {
        let to = to.clamp(0.05, 0.95);
        if (self.editor_h - to).abs() < 0.002 || crate::motion::reduced() {
            self.editor_h = to;
            self.editor_anim = None;
            cx.notify();
            return;
        }
        let from = self.editor_h;
        let t0 = Instant::now();
        self.editor_anim = Some(t0);
        let dur = crate::motion::ms(crate::motion::REVEAL_CLOSE_MS);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let done = this
                    .update(cx, |v, cx| {
                        if v.editor_anim != Some(t0) {
                            return true;
                        }
                        let p = (t0.elapsed().as_secs_f32() / dur.as_secs_f32()).clamp(0., 1.);
                        let e = crate::motion::ease_in_out(p);
                        v.editor_h = from + (to - from) * e;
                        if p >= 1. {
                            v.editor_h = to;
                            v.editor_anim = None;
                        }
                        cx.notify();
                        p >= 1.
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
        })
        .detach();
    }
    fn reset_completion(&mut self, cx: &mut Context<Self>) {
        self.close_comp(cx);
        {
            let mut cc = self.comp.borrow_mut();
            cc.asked.clear();
            cc.cache = Default::default();
        }
        self.load_tables(cx);
    }

    fn comp_editor(&self, target: CompTarget) -> &Entity<EditorState> {
        match target {
            CompTarget::Sql => &self.editor,
            CompTarget::Where => &self.where_in,
            CompTarget::DelWhere => &self.del_where_in,
        }
    }

    fn close_comp(&mut self, cx: &mut Context<Self>) {
        self.comp_gen = self.comp_gen.wrapping_add(1);
        self._comp_task = None;
        if self.comp_menu.take().is_some() {
            cx.notify();
        }
    }

    fn check_comp_cursor(
        &mut self,
        target: CompTarget,
        ed: Entity<EditorState>,
        cx: &mut Context<Self>,
    ) {
        if self.comp_inserting {
            return;
        }
        let Some(m) = self.comp_menu.as_ref().filter(|m| m.target == target) else {
            return;
        };
        let st = ed.read(cx);
        if st.value().len() == m.text_len
            && (st.cursor() != m.cursor || !st.selected_range().is_empty())
        {
            self.close_comp(cx);
        }
    }

    fn on_comp_change(
        &mut self,
        target: CompTarget,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.comp_inserting {
            return;
        }
        let (focused, text, sel_range) = {
            let st = self.comp_editor(target).read(cx);
            (
                st.has_selection_focus(window, cx),
                st.value().to_string(),
                st.selected_range(),
            )
        };
        let ix = target as usize;
        let prev_len = self.comp_lens[ix];
        self.comp_lens[ix] = text.len();
        if !focused || !sel_range.is_empty() {
            self.close_comp(cx);
            return;
        }
        let was_open = self.comp_menu.as_ref().is_some_and(|m| m.target == target);
        let offset = complete::clamp_char_boundary(&text, sel_range.end);
        if !force {
            if text.len() < prev_len {
                if !was_open {
                    return;
                }
            } else {
                let last = text[..offset].chars().next_back();
                let trigger = match target {
                    CompTarget::Sql => last.is_some_and(crate::db_editor::is_sql_trigger_char),
                    CompTarget::Where | CompTarget::DelWhere => {
                        last.is_some_and(crate::db_editor::is_where_trigger_char)
                    }
                };
                if !trigger {
                    self.close_comp(cx);
                    return;
                }
            }
        }

        match target {
            CompTarget::Sql => {
                let (prefix, items) =
                    crate::db_editor::sql_items(&text, offset, &self.comp.borrow().cache);
                let (want, live, rt, db, schema) =
                    crate::db_editor::sql_missing_tables(&text, offset, &self.comp);
                if items.is_empty() {
                    self.comp_menu = None;
                    cx.notify();
                } else {
                    self.comp_menu = Some(CompMenu {
                        target,
                        prefix,
                        items,
                        sel: 0,
                        cursor: offset,
                        text_len: text.len(),
                    });
                    self.comp_scroll.scroll_to_item(0);
                    cx.notify();
                }
                if let (Some(live), Some(rt), false) = (live, rt, want.is_empty()) {
                    self.comp_gen = self.comp_gen.wrapping_add(1);
                    let gen = self.comp_gen;
                    let shared = self.comp.clone();
                    let expected_len = text.len();
                    let expected_cursor = offset;
                    self._comp_task = Some(cx.spawn(async move |this, cx| {
                        let h = rt.spawn(async move {
                            let mut out = vec![];
                            for t in want {
                                if let Ok(cols) =
                                    live.driver.columns(&db, schema.as_deref(), &t).await
                                {
                                    out.push((t, cols));
                                }
                            }
                            out
                        });
                        if let Ok(got) = h.await {
                            let mut s = shared.borrow_mut();
                            for (t, cols) in got {
                                s.cache.columns.insert(
                                    t.to_lowercase(),
                                    cols.into_iter().map(|c| c.name).collect(),
                                );
                            }
                        }
                        let _ = this.update(cx, |v, cx| {
                            if v.comp_gen != gen {
                                return;
                            }
                            let st = v.editor.read(cx);
                            if st.value().len() != expected_len
                                || st.cursor() != expected_cursor
                                || !st.selected_range().is_empty()
                            {
                                return;
                            }
                            let cur_text = st.value().to_string();
                            let cur_off = complete::clamp_char_boundary(&cur_text, st.cursor());
                            let (prefix, items) = crate::db_editor::sql_items(
                                &cur_text,
                                cur_off,
                                &v.comp.borrow().cache,
                            );
                            if items.is_empty() {
                                v.comp_menu = None;
                            } else {
                                v.comp_menu = Some(CompMenu {
                                    target: CompTarget::Sql,
                                    prefix,
                                    items,
                                    sel: 0,
                                    cursor: cur_off,
                                    text_len: cur_text.len(),
                                });
                                v.comp_scroll.scroll_to_item(0);
                            }
                            cx.notify();
                        });
                    }));
                }
            }
            CompTarget::Where | CompTarget::DelWhere => {
                let (prefix, items) =
                    crate::db_editor::where_items(&text, offset, &self.where_cols.borrow());
                if (!force && prefix.is_empty()) || items.is_empty() {
                    self.close_comp(cx);
                    return;
                }
                self.comp_menu = Some(CompMenu {
                    target,
                    prefix,
                    items,
                    sel: 0,
                    cursor: offset,
                    text_len: text.len(),
                });
                self.comp_scroll.scroll_to_item(0);
                cx.notify();
            }
        }
    }

    fn move_comp(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(menu) = self.comp_menu.as_mut() else {
            return;
        };
        if menu.items.is_empty() {
            return;
        }
        menu.sel = step_match_index(menu.sel, menu.items.len(), delta);
        self.comp_scroll.scroll_to_item(menu.sel);
        cx.notify();
    }

    fn accept_comp(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.comp_menu.take() else {
            return false;
        };
        self.comp_gen = self.comp_gen.wrapping_add(1);
        self._comp_task = None;
        let Some(picked) = menu.items.get(menu.sel) else {
            cx.notify();
            return false;
        };
        let ed = self.comp_editor(menu.target).clone();
        let (text, cursor) = {
            let st = ed.read(cx);
            (st.value().to_string(), st.cursor())
        };
        let range = complete::replace_range(&text, cursor);
        let item = lsp_types::CompletionItem {
            label: picked.label.clone(),
            ..Default::default()
        };
        self.comp_inserting = true;
        ed.update(cx, |e, cx| e.insert_completion(&item, range, window, cx));
        self.comp_inserting = false;
        self.comp_lens[menu.target as usize] = ed.read(cx).value().len();
        cx.notify();
        true
    }

    fn bind_comp_keys(d: gpui::Div, target: CompTarget, cx: &mut Context<Self>) -> gpui::Div {
        d.capture_action(cx.listener(move |v, _: &MoveUp, _w, cx| {
            if v.comp_menu.as_ref().is_some_and(|m| m.target == target) {
                v.move_comp(-1, cx);
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(move |v, _: &MoveDown, _w, cx| {
            if v.comp_menu.as_ref().is_some_and(|m| m.target == target) {
                v.move_comp(1, cx);
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(move |v, a: &Enter, w, cx| {
            if !a.secondary
                && !a.shift
                && v.comp_menu.as_ref().is_some_and(|m| m.target == target)
                && v.accept_comp(w, cx)
            {
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(move |v, _: &IndentInline, w, cx| {
            if v.comp_menu.as_ref().is_some_and(|m| m.target == target) && v.accept_comp(w, cx) {
                cx.stop_propagation();
            }
        }))
        .capture_action(cx.listener(move |v, _: &Escape, _w, cx| {
            if v.comp_menu.as_ref().is_some_and(|m| m.target == target) {
                v.close_comp(cx);
                cx.stop_propagation();
            }
        }))
        .capture_key_down(cx.listener(move |v, e: &gpui::KeyDownEvent, w, cx| {
            let k = &e.keystroke;
            if k.key == "space"
                && k.modifiers.control
                && !k.modifiers.alt
                && !k.modifiers.platform
                && !k.modifiers.shift
            {
                v.on_comp_change(target, true, w, cx);
                w.prevent_default();
                cx.stop_propagation();
            }
        }))
    }

    fn comp_popup_el(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let menu = self.comp_menu.as_ref()?;
        if menu.items.is_empty() {
            return None;
        }
        let ed = self.comp_editor(menu.target).downgrade();
        let items = menu.items.clone();
        let prefix = menu.prefix.clone();
        let sel = menu.sel;
        let scroll = self.comp_scroll.clone();
        let font_size = match menu.target {
            CompTarget::Sql => crate::font_size().clamp(13.5, 18.).max(ui::fs_body()),
            CompTarget::Where | CompTarget::DelWhere => ui::fs_body().max(13.),
        };
        let view = cx.entity().downgrade();
        Some(
            gpui::deferred(crate::db_editor::CaretPopup::new(ed, move |max_w, _w, _cx| {
                let v_pick = view.clone();
                let v_dismiss = view.clone();
                crate::db_editor::render_comp_menu(
                    &items,
                    &prefix,
                    sel,
                    &scroll,
                    font_size,
                    max_w,
                    move |ix, window, cx| {
                        let _ = v_pick.update(cx, |v, cx| {
                            if let Some(m) = v.comp_menu.as_mut() {
                                if ix < m.items.len() {
                                    m.sel = ix;
                                }
                            }
                            v.accept_comp(window, cx);
                        });
                    },
                    move |_window, cx| {
                        let _ = v_dismiss.update(cx, |v, cx| {
                            v.close_comp(cx);
                        });
                    },
                )
            }))
            .with_priority(3)
            .into_any_element(),
        )
    }

    fn spawn_live<T: Send + 'static>(
        &mut self,
        fut: impl std::future::Future<Output = T> + Send + 'static,
    ) -> tokio::task::JoinHandle<T> {
        let h = self.rt.spawn(fut);
        self.inflight.retain(|a| !a.is_finished());
        self.inflight.push(h.abort_handle());
        h
    }

    /// Drop this tab's hold on the driver and stop its queries, so a new connection can be opened.
    pub fn quiet(&mut self, cx: &mut Context<Self>) {
        self.gen = self.gen.wrapping_add(1);
        for h in self.inflight.drain(..) {
            h.abort();
        }
        self.live = None;
        self.busy = false;
        self.slot = None;
        self.grid.update(cx, |s, cx| {
            s.delegate_mut().busy = false;
            s.refresh(cx);
        });
    }

    /// Connection ready (or failed). Table mode loads the first page right away.
    pub fn set_live(&mut self, live: Result<Arc<Live>, String>, cx: &mut Context<Self>) {
        let (n, ro, prod) = conn_meta(&self.target.conn);
        (self.conn_name, self.read_only, self.production) = (n, ro, prod);
        match live {
            Ok(l) => {
                self.quiet(cx);
                self.live = Some(l.clone());
                self.conn_err = None;
                {
                    let mut cc = self.comp.borrow_mut();
                    cc.live = Some(l.clone());
                    cc.rt = Some(self.rt.clone());
                    cc.database = self.target.database.clone();
                    cc.schema = self.target.schema.clone();
                    cc.asked.clear();
                    cc.cache = Default::default();
                }
                if self.creating {
                    // the table does not exist yet; stay in the designer
                } else if self.table_mode() {
                    self.table_cols = None;
                    self.ddl = None;
                    self.load_meta(cx);
                    self.load_page(true, cx);
                } else {
                    self.load_tables(cx);
                }
            }
            Err(e) => {
                self.quiet(cx);
                self.conn_err = Some(e);
            }
        }
        cx.notify();
    }

    // ---- table mode
    fn apply_where(&mut self, cx: &mut Context<Self>) {
        self.applied_where = self.where_in.read(cx).value().trim().to_string();
        self.load_page(true, cx);
    }
    fn sort_changed(&mut self, prev: Option<(usize, bool)>, cx: &mut Context<Self>) {
        self.guarded(Next::Sort(prev), cx);
    }
    fn pending(&self, cx: &App) -> usize {
        if self.table_mode() {
            self.grid.read(cx).delegate().pending()
        } else {
            0
        }
    }
    /// Reload / re-filter, asking first when staged edits or Delete Mode selections would be lost.
    fn guarded(&mut self, next: Next, cx: &mut Context<Self>) {
        if self.delete_mode && self.has_unsaved_delete_state(cx) {
            self.request_exit_delete_mode(DeleteExitNext::Next(next), cx);
            return;
        }
        if self.pending(cx) > 0 {
            self.ask = Some(Ask::Discard(next));
            cx.notify();
            return;
        }
        self.run_next(next, cx);
    }
    fn run_next(&mut self, next: Next, cx: &mut Context<Self>) {
        match next {
            Next::Reload | Next::Sort(_) => self.load_page(true, cx),
            Next::Where => self.apply_where(cx),
        }
    }
    /// The discard question was declined: undo a sort change already shown in the grid.
    fn keep_staged(&mut self, next: Next, cx: &mut Context<Self>) {
        if let Next::Sort(prev) = next {
            self.grid.update(cx, |s, cx| {
                s.delegate_mut().sort = prev;
                s.refresh(cx);
            });
        }
    }

    /// Load the first page (`reset`) or the next one.
    pub fn load_page(&mut self, reset: bool, cx: &mut Context<Self>) {
        let (Some(live), Some(table)) = (self.live.clone(), self.target.table.clone()) else {
            return;
        };
        if self.busy && !reset {
            return;
        }
        self.gen += 1;
        let gen = self.gen;
        let (offset, order) = self.grid.update(cx, |s, cx| {
            let d = s.delegate_mut();
            d.busy = true;
            if reset {
                d.rows.clear();
                d.more = false;
                d.clear_staged();
            }
            let order = d
                .sort
                .and_then(|(i, desc)| d.cols.get(i).map(|c| (c.name.clone(), desc)));
            let n = d.rows.len();
            cx.notify();
            (n, order)
        });
        if reset {
            self.total = None;
            self.sel = None;
            self.edit_note = None;
            self.grid.update(cx, |s, cx| s.scroll_to_row(0, cx));
        }
        self.busy = true;
        self.error = None;
        let (db, schema, where_) = (
            self.target.database.clone(),
            self.target.schema.clone(),
            self.applied_where.clone(),
        );
        let started = Instant::now();
        let h = self.spawn_live(async move {
            live.driver
                .page(
                    &db,
                    schema.as_deref(),
                    &table,
                    &where_,
                    order.as_ref().map(|(c, d)| (c.as_str(), *d)),
                    offset,
                )
                .await
        });
        cx.spawn(async move |this, cx| {
            let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.gen != gen {
                    return;
                }
                v.busy = false;
                let ms = started.elapsed().as_millis();
                match r {
                    Ok((rs, total)) => {
                        if let Some(n) = total {
                            v.total = Some(n);
                        }
                        let got = rs.rows.len();
                        v.grid.update(cx, |s, cx| {
                            let d = s.delegate_mut();
                            if offset == 0 {
                                d.set(rs.columns, rs.rows);
                            } else {
                                d.rows.extend(rs.rows);
                            }
                            d.more = got >= db::PAGE;
                            d.busy = false;
                            s.refresh(cx);
                        });
                        let loaded = v.grid.read(cx).delegate().rows.len();
                        let done = v.done_note.take();
                        v.status = match v.total {
                            Some(n) => tf(
                                "db.loaded_of",
                                &[("n", &loaded), ("total", &n), ("ms", &ms)],
                            ),
                            None => tf("db.loaded", &[("n", &loaded), ("ms", &ms)]),
                        };
                        if let Some(d) = done {
                            v.status = format!("{d} · {}", v.status);
                        }
                    }
                    Err(e) => {
                        v.grid.update(cx, |s, cx| {
                            s.delegate_mut().busy = false;
                            s.delegate_mut().more = false;
                            s.refresh(cx);
                        });
                        v.error = Some(format!("{e:#}"));
                        log_push(
                            &v.log,
                            &v.conn_name,
                            &format!("SELECT … {}", v.target.table.clone().unwrap_or_default()),
                            false,
                            format!("{e:#}"),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    // ---- query mode
    /// The SQL to run and its byte offset in the editor: the selection, else the statement under the cursor (`all` = whole text).
    fn pick_sql(&self, all: bool, cx: &App) -> (String, usize) {
        let ed = self.editor.read(cx);
        let text = ed.value().to_string();
        let sel = ed.selected_range();
        if !all && sel.start < sel.end {
            if let Some(s) = text.get(sel.clone()) {
                return (s.to_string(), sel.start);
            }
        }
        if all {
            return (text, 0);
        }
        split::at_cursor(&text, ed.cursor())
            .map(|s| (s.text, s.start))
            .unwrap_or((text, 0))
    }

    pub fn run_sql(&mut self, all: bool, cx: &mut Context<Self>) {
        self.close_comp(cx);
        let (sql, base_offset) = self.pick_sql(all, cx);
        if sql.trim().is_empty() {
            return;
        }
        self.run_text(sql, base_offset, cx);
    }

    /// 运行给定文本（可含多条语句），按只读 / 生产 / 危险语句规则确认。
    fn run_text(&mut self, sql: String, base_offset: usize, cx: &mut Context<Self>) {
        let stmts = split::split(&sql);
        let danger = stmts
            .iter()
            .find(|s| split::classify(&s.text) == split::Class::Dangerous);
        let write = stmts
            .iter()
            .find(|s| split::classify(&s.text) != split::Class::Read);
        let ask = match (danger, write) {
            (Some(s), _) => Some(s.text.clone()),
            (None, Some(s)) if self.production => Some(s.text.clone()),
            _ => None,
        };
        if let (Some(stmt), false) = (ask, self.read_only) {
            self.ask = Some(Ask::Run {
                sql,
                stmt,
                base_offset,
            });
            cx.notify();
            return;
        }
        self.execute(sql, base_offset, cx);
    }

    /// 每条语句首行左侧的「运行」图标：点击只运行这一条。
    fn run_marks(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let ed = self.editor.read(cx);
        let bounds = ed.input_bounds();
        let height = f32::from(bounds.size.height);
        if height <= 0. {
            return vec![];
        }
        let text = ed.value().to_string();
        let origin = bounds.origin;
        let lh = f32::from(ed.line_height().unwrap_or(px(20.)));
        let sz = 14.0_f32;
        let th = cur();
        let mut out = vec![];
        for (n, st) in split::split(&text).into_iter().enumerate() {
            let lead = st.text.len() - st.text.trim_start().len();
            let at = (st.start + lead).min(text.len());
            let Some(b) = ed.range_to_bounds(&(at..at)) else { continue };
            let y = f32::from(b.top() - origin.y) + (lh - sz) / 2.;
            if y < 0. || y + sz > height {
                continue;
            }
            let sql = st.text.clone();
            let base_offset = st.start;
            out.push(
                div()
                    .id(SharedString::from(format!("dbv-run-{n}")))
                    .absolute()
                    .left(px(4.))
                    .top(px(y))
                    .size(px(sz))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(3.))
                    .cursor_pointer()
                    .hover(|d| d.bg(c(th.accent).opacity(0.25)))
                    .tooltip(ui::tip(t("db.run_stmt")))
                    .on_click(cx.listener(move |v, _, _w, cx| {
                        cx.stop_propagation();
                        v.run_text(sql.clone(), base_offset, cx);
                    }))
                    .child(icon(IconName::Play, 10., c(th.accent)))
                    .into_any_element(),
            );
        }
        out
    }

    fn clear_editor_diagnostics(&mut self, cx: &mut Context<Self>) {
        self.editor.update(cx, |ed, cx| {
            if let Some(set) = ed.diagnostics_mut() {
                if !set.is_empty() {
                    set.clear();
                    cx.notify();
                }
            }
        });
    }

    fn apply_error_diagnostics(&mut self, cx: &mut Context<Self>) {
        if self.locs_stale {
            return;
        }
        let items: Vec<(std::ops::Range<usize>, String)> = self
            .results
            .iter()
            .zip(self.result_locs.iter())
            .filter_map(|(rs, loc)| {
                let msg = rs.error.as_ref()?.clone();
                let loc = loc.as_ref()?;
                Some((loc.diag_range.clone(), msg))
            })
            .collect();
        if items.is_empty() {
            return;
        }
        self.editor.update(cx, |ed, cx| {
            let rope = ed.text().clone();
            if let Some(set) = ed.diagnostics_mut() {
                set.reset(&rope);
                for (range, msg) in items {
                    let s = rope.offset_to_position(range.start.min(rope.len()));
                    let e = rope.offset_to_position(range.end.min(rope.len()));
                    set.push(
                        Diagnostic::new(s..e, msg).with_severity(DiagnosticSeverity::Error),
                    );
                }
            }
            cx.notify();
        });
    }

    fn locate_result_sql(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.locs_stale {
            return;
        }
        let Some(loc) = self.result_locs.get(ix).and_then(|x| x.as_ref()) else {
            return;
        };
        let offset = loc.byte_range.start;
        self.editor.update(cx, |ed, cx| {
            let clamped = offset.min(ed.text().len());
            let pos = ed.text().offset_to_position(clamped);
            ed.set_cursor_position(pos, window, cx);
            cx.notify();
        });
    }

    fn execute(&mut self, sql: String, base_offset: usize, cx: &mut Context<Self>) {
        let Some(live) = self.live.clone() else {
            self.error = Some(
                self.conn_err
                    .clone()
                    .unwrap_or_else(|| t("db.not_connected").into()),
            );
            cx.notify();
            return;
        };
        self.ask = None;
        self.gen += 1;
        let gen = self.gen;
        let edit_seq = self.edit_seq;
        let editor_snapshot = self.editor.read(cx).value().to_string();
        let plan = build_exec_plan(&editor_snapshot, &sql, base_offset);
        self.clear_editor_diagnostics(cx);
        self.busy = true;
        self.error = None;
        self.status = t("db.running").into();
        let (db, ro) = (self.target.database.clone(), self.read_only);
        let started = Instant::now();
        let s2 = sql.clone();
        let slot = Arc::new(CancelSlot::default());
        self.slot = Some(slot.clone());
        let opts = RunOpts {
            schema: self.target.schema.clone(),
            transaction: false,
            cancel: Some(slot),
        };
        let h = self.spawn_live(async move { live.driver.execute_with(&db, &s2, ro, &opts).await });
        cx.spawn(async move |this, cx| {
            let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.gen != gen {
                    return;
                }
                v.busy = false;
                v.slot = None;
                let ms = started.elapsed().as_millis();
                match r {
                    Ok(sets) => {
                        for rs in &sets {
                            let detail = match (&rs.error, rs.returns_rows) {
                                (Some(e), _) => e.clone(),
                                (None, true) => tf(
                                    "db.rows_ms",
                                    &[("n", &rs.rows.len()), ("ms", &rs.elapsed.as_millis())],
                                ),
                                (None, false) => tf(
                                    "db.affected_ms",
                                    &[("n", &rs.affected), ("ms", &rs.elapsed.as_millis())],
                                ),
                            };
                            log_push(
                                &v.log,
                                &v.conn_name,
                                &one_line(&rs.sql),
                                rs.error.is_none(),
                                detail,
                            );
                        }
                        if sets
                            .iter()
                            .any(|r| r.error.is_none() && split::is_ddl(&r.sql))
                        {
                            v.reset_completion(cx);
                        }
                        let failed = sets.iter().find_map(|r| r.error.clone());
                        v.record(&sql, failed.is_none(), ms as u64);
                        v.status = tf("db.done_n", &[("n", &sets.len()), ("ms", &ms)]);
                        v.error = failed;
                        // first failing set, else the last one that returned rows, else the last
                        v.result_ix = sets
                            .iter()
                            .position(|r| r.error.is_some())
                            .or_else(|| sets.iter().rposition(|r| r.returns_rows))
                            .unwrap_or(sets.len().saturating_sub(1));
                        // 查询出数据且未手动锁定比例时，平滑过渡到 50:50 高度方便查看结果。
                        if !v.editor_h_manual
                            && v.editor_h > 0.5
                            && sets.iter().any(|r| r.returns_rows && !r.rows.is_empty())
                        {
                            v.animate_editor_h(0.5, cx);
                        }
                        v.result_locs = align_result_locs(&sets, &plan);
                        v.locs_stale = v.edit_seq != edit_seq;
                        v.results = sets;
                        v.apply_error_diagnostics(cx);
                        v.show_result(cx);
                    }
                    Err(e) => {
                        v.record(&sql, false, ms as u64);
                        log_push(
                            &v.log,
                            &v.conn_name,
                            &one_line(&sql),
                            false,
                            format!("{e:#}"),
                        );
                        v.error = Some(format!("{e:#}"));
                        v.status.clear();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn show_result(&mut self, cx: &mut Context<Self>) {
        let rs = self
            .results
            .get(self.result_ix)
            .cloned()
            .unwrap_or_default();
        self.grid.update(cx, |s, cx| {
            let d = s.delegate_mut();
            d.sort = None;
            d.more = false;
            d.busy = false;
            d.set(rs.columns, rs.rows);
            s.refresh(cx);
        });
    }

    /// Stop the running query on the server; the request then ends with a cancelled error.
    /// When nothing could be stopped (no session yet, or the cancel failed) the UI just stops
    /// waiting.
    fn cancel(&mut self, cx: &mut Context<Self>) {
        if let (Some(slot), Some(live)) = (self.slot.clone(), self.live.clone()) {
            self.status = t("db.cancelling").into();
            let db = self.target.database.clone();
            let gen = self.gen;
            let h = self.spawn_live(async move { live.driver.cancel(&db, &slot).await });
            cx.spawn(async move |this, cx| {
                let ok = matches!(h.await, Ok(Ok(true)));
                if !ok {
                    let _ = this.update(cx, |v, cx| {
                        if v.gen == gen && v.busy {
                            v.drop_wait(cx)
                        }
                    });
                }
            })
            .detach();
            cx.notify();
            return;
        }
        self.drop_wait(cx);
    }

    fn drop_wait(&mut self, cx: &mut Context<Self>) {
        self.slot = None;
        self.gen += 1;
        self.busy = false;
        self.status = t("db.cancelled").into();
        self.grid.update(cx, |s, cx| {
            s.delegate_mut().busy = false;
            s.refresh(cx);
        });
        cx.notify();
    }

    // ---- table metadata
    fn load_meta(&mut self, cx: &mut Context<Self>) {
        let (Some(live), Some(table)) = (self.live.clone(), self.target.table.clone()) else {
            return;
        };
        let (db, schema) = (self.target.database.clone(), self.target.schema.clone());
        let h = self
            .spawn_live(async move { live.driver.columns(&db, schema.as_deref(), &table).await });
        cx.spawn(async move |this, cx| {
            let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                v.table_cols = Some(r.map_err(|e| format!("{e:#}")));
                if std::mem::take(&mut v.pending_design) {
                    v.start_design(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_ddl(&mut self, cx: &mut Context<Self>) {
        let (Some(live), Some(table)) = (self.live.clone(), self.target.table.clone()) else {
            return;
        };
        let (db, schema) = (self.target.database.clone(), self.target.schema.clone());
        self.ddl = Some(Ok(String::new()));
        let h =
            self.spawn_live(async move { live.driver.ddl(&db, schema.as_deref(), &table).await });
        cx.spawn(async move |this, cx| {
            let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if let Ok(s) = &r {
                    v.pending_ddl = Some(s.clone());
                }
                v.ddl = Some(r.map_err(|e| format!("{e:#}")));
                cx.notify();
            });
        })
        .detach();
    }

    /// Table names for completion (query mode).
    fn load_tables(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self.live.clone() else {
            return;
        };
        let (db, schema) = (self.target.database.clone(), self.target.schema.clone());
        let h = self.spawn_live(async move { live.driver.tables(&db, schema.as_deref()).await });
        let comp = self.comp.clone();
        cx.spawn(async move |_, _cx| {
            if let Ok(Ok(v)) = h.await {
                comp.borrow_mut().cache.tables = v.into_iter().map(|t| t.name).collect();
            }
        })
        .detach();
    }

    fn set_sub(&mut self, sub: Sub, cx: &mut Context<Self>) {
        if self.creating {
            self.sub = Sub::Structure;
            cx.notify();
            return;
        }
        if sub != Sub::Data && self.delete_mode {
            if self.has_unsaved_delete_state(cx) {
                self.request_exit_delete_mode(DeleteExitNext::SwitchSub(sub), cx);
                return;
            }
            self.exit_delete_mode_now(cx);
        }
        self.sub = sub;
        if sub != Sub::Structure {
            self.struct_search_open = false;
        }
        if sub == Sub::Ddl && self.ddl.as_ref().is_none_or(|d| d.is_err()) {
            self.load_ddl(cx);
        }
        if sub == Sub::Structure && self.table_cols.as_ref().is_none_or(|d| d.is_err()) {
            self.load_meta(cx);
        }
        cx.notify();
    }

    // ---- Delete Mode (multi-select rows + conditional WHERE DELETE with confirmation)
    fn del_selected_count(&self, cx: &App) -> usize {
        self.grid.read(cx).delegate().del_selected.len()
    }

    fn del_has_condition(&self, cx: &App) -> bool {
        !self.del_where_in.read(cx).value().trim().is_empty()
    }

    fn has_unsaved_delete_state(&self, cx: &App) -> bool {
        self.del_selected_count(cx) > 0 || self.del_has_condition(cx)
    }

    fn enter_delete_mode(&mut self, cx: &mut Context<Self>) {
        if self.read_only || !self.table_mode() {
            return;
        }
        self.delete_mode = true;
        self.del_note = None;
        self.sel = None;
        self.grid.update(cx, |s, cx| {
            let d = s.delegate_mut();
            d.delete_mode = true;
            d.del_selected.clear();
            s.refresh(cx);
        });
        cx.notify();
    }

    fn exit_delete_mode_now(&mut self, cx: &mut Context<Self>) {
        self.delete_mode = false;
        self.del_note = None;
        self.del_counting = false;
        self.grid.update(cx, |s, cx| {
            let d = s.delegate_mut();
            d.delete_mode = false;
            d.del_selected.clear();
            s.refresh(cx);
        });
        cx.notify();
    }

    fn request_exit_delete_mode(&mut self, after: DeleteExitNext, cx: &mut Context<Self>) {
        if !self.delete_mode {
            return;
        }
        let selected = self.del_selected_count(cx);
        let has_cond = self.del_has_condition(cx);
        if selected > 0 || has_cond {
            self.ask = Some(Ask::ExitDelete {
                selected,
                has_cond,
                after,
            });
            cx.notify();
            return;
        }
        self.exit_delete_mode_now(cx);
        self.finish_delete_exit_next(after, cx);
    }

    fn finish_delete_exit_next(&mut self, after: DeleteExitNext, cx: &mut Context<Self>) {
        match after {
            DeleteExitNext::StayData => {}
            DeleteExitNext::SwitchSub(sub) => self.set_sub(sub, cx),
            DeleteExitNext::Next(next) => self.guarded(next, cx),
        }
    }

    fn del_select_all(&mut self, cx: &mut Context<Self>) {
        if let Some(why) = self.edit_block(cx) {
            self.del_note = Some(if why == t("db.edit_no_pk") {
                t("db.del_select_no_pk").to_string()
            } else {
                why
            });
            cx.notify();
            return;
        }
        self.del_note = None;
        self.grid.update(cx, |s, cx| {
            let d = s.delegate_mut();
            let n = d.rows.len();
            d.del_selected = (0..n).collect();
            s.refresh(cx);
        });
        cx.notify();
    }

    fn del_invert_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(why) = self.edit_block(cx) {
            self.del_note = Some(if why == t("db.edit_no_pk") {
                t("db.del_select_no_pk").to_string()
            } else {
                why
            });
            cx.notify();
            return;
        }
        self.del_note = None;
        self.grid.update(cx, |s, cx| {
            let d = s.delegate_mut();
            let n = d.rows.len();
            let next: BTreeSet<usize> = (0..n).filter(|r| !d.del_selected.contains(r)).collect();
            d.del_selected = next;
            s.refresh(cx);
        });
        cx.notify();
    }

    fn del_clear_selection(&mut self, cx: &mut Context<Self>) {
        self.del_note = None;
        self.grid.update(cx, |s, cx| {
            s.delegate_mut().del_selected.clear();
            s.refresh(cx);
        });
        cx.notify();
    }

    fn prepare_selected_delete(&mut self, cx: &mut Context<Self>) {
        if let Some(why) = self.edit_block(cx) {
            self.del_note = Some(if why == t("db.edit_no_pk") {
                t("db.del_select_no_pk").to_string()
            } else {
                why
            });
            cx.notify();
            return;
        }
        let Some(live) = self.live.as_ref() else {
            self.del_note = Some(t("db.not_connected").into());
            cx.notify();
            return;
        };
        let Some(cols) = self.table_cols.as_ref().and_then(|c| c.as_ref().ok()) else {
            self.del_note = Some(t("db.loading").into());
            cx.notify();
            return;
        };
        let Some(pk) = self.pk_idx(cols, cx) else {
            self.del_note = Some(t("db.del_select_no_pk").into());
            cx.notify();
            return;
        };
        let d = self.grid.read(cx).delegate();
        let selected: Vec<usize> = d
            .del_selected
            .iter()
            .copied()
            .filter(|&r| r < d.rows.len())
            .collect();
        if selected.is_empty() {
            return;
        }
        let f = live.driver.family();
        let q = dialect::qualified(
            f,
            &self.target.database,
            self.target.schema.as_deref(),
            self.target.table.as_deref().unwrap_or_default(),
        );
        let stmts = edit::batch_delete_sql(f, &q, &d.cols, &pk, &d.rows, &selected);
        if stmts.is_empty() {
            return;
        }
        self.del_note = None;
        self.ask = Some(Ask::DeleteConfirm {
            stmts,
            affected: Some(selected.len() as u64),
            by_condition: false,
        });
        cx.notify();
    }

    fn prepare_conditional_delete(&mut self, cx: &mut Context<Self>) {
        if self.read_only {
            self.del_note = Some(t("db.edit_read_only").into());
            cx.notify();
            return;
        }
        let Some(live) = self.live.clone() else {
            self.del_note = Some(t("db.not_connected").into());
            cx.notify();
            return;
        };
        let raw = self.del_where_in.read(cx).value().to_string();
        let f = live.driver.family();
        let q = dialect::qualified(
            f,
            &self.target.database,
            self.target.schema.as_deref(),
            self.target.table.as_deref().unwrap_or_default(),
        );
        let (delete_sql, count_sql) = match edit::conditional_delete_sql(&q, &raw) {
            Ok(pair) => pair,
            Err(key) => {
                self.del_note = Some(t(key).into());
                cx.notify();
                return;
            }
        };
        self.del_note = None;
        self.del_counting = true;
        self.status = t("db.del_counting").into();
        let db = self.target.database.clone();
        let h = self.spawn_live(async move { live.driver.execute(&db, &count_sql, true).await });
        cx.spawn(async move |this, cx| {
            let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                v.del_counting = false;
                v.status.clear();
                match r {
                    Ok(sets) => {
                        if let Some(err) = sets.iter().find_map(|rs| rs.error.clone()) {
                            v.del_note = Some(tf("db.del_count_failed", &[("e", &err)]));
                        } else {
                            let cnt = sets
                                .first()
                                .and_then(|rs| rs.rows.first())
                                .and_then(|row| row.first())
                                .and_then(|cell| cell.as_deref())
                                .and_then(|s| s.trim().parse::<u64>().ok());
                            v.ask = Some(Ask::DeleteConfirm {
                                stmts: vec![delete_sql],
                                affected: cnt,
                                by_condition: true,
                            });
                        }
                    }
                    Err(e) => {
                        v.del_note =
                            Some(tf("db.del_count_failed", &[("e", &format!("{e:#}"))]));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Open and focus the Structure field search bar (Cmd+F on macOS, Ctrl+F on Windows/Linux).
    /// Returns `true` when handled (active view is Table Structure / Designer).
    pub fn handle_find_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !((self.table_mode() || self.creating) && self.sub == Sub::Structure) {
            return false;
        }
        self.struct_search_open = true;
        self.struct_search_in
            .update(cx, |s, cx| s.focus(window, cx));
        self.scroll_to_active_struct_match(cx);
        cx.notify();
        true
    }

    /// Close the Structure field search bar if currently open.
    pub fn close_struct_search(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.struct_search_open {
            return false;
        }
        self.struct_search_open = false;
        cx.notify();
        true
    }

    fn struct_search_query(&self, cx: &App) -> String {
        if !self.struct_search_open {
            return String::new();
        }
        self.struct_search_in.read(cx).value().trim().to_string()
    }

    fn struct_matches(&self, cx: &App) -> Vec<usize> {
        let q = self.struct_search_query(cx);
        if q.is_empty() {
            return Vec::new();
        }
        if let Some(d) = &self.design {
            let owned: Vec<(String, String, String, String)> = d
                .cols
                .iter()
                .map(|col| {
                    let ty = col
                        .orig
                        .as_ref()
                        .filter(|o| o.generated())
                        .map(|o| o.type_name.clone())
                        .unwrap_or_else(|| col.ty.read(cx).value().to_string());
                    (
                        col.name.read(cx).value().to_string(),
                        ty,
                        col.default.read(cx).value().to_string(),
                        col.comment.read(cx).value().to_string(),
                    )
                })
                .collect();
            let refs: Vec<(&str, &str, &str, &str)> = owned
                .iter()
                .map(|(a, b, c, d)| (a.as_str(), b.as_str(), c.as_str(), d.as_str()))
                .collect();
            return structure_match_indices(&refs, &q);
        }
        if let Some(Ok(cols)) = &self.table_cols {
            let refs: Vec<(&str, &str, &str, &str)> = cols
                .iter()
                .map(|col| {
                    (
                        col.name.as_str(),
                        col.type_name.as_str(),
                        col.default.as_deref().unwrap_or(""),
                        col.comment.as_str(),
                    )
                })
                .collect();
            return structure_match_indices(&refs, &q);
        }
        Vec::new()
    }

    fn step_struct_match(&mut self, delta: isize, cx: &mut Context<Self>) {
        let matches = self.struct_matches(cx);
        if matches.is_empty() {
            return;
        }
        self.struct_search_cur = step_match_index(self.struct_search_cur, matches.len(), delta);
        self.scroll_to_active_struct_match(cx);
        cx.notify();
    }

    fn scroll_to_active_struct_match(&self, cx: &App) {
        let matches = self.struct_matches(cx);
        if matches.is_empty() {
            return;
        }
        let cur_ix = self.struct_search_cur.min(matches.len() - 1);
        let row_ix = matches[cur_ix];
        if self.design.is_some() {
            let mut prefix = 1usize; // "Columns" section header
            if self.design_err.is_some() {
                prefix += 1;
            }
            if self.create_name.is_some() {
                prefix += 1;
            }
            if self
                .live
                .as_ref()
                .map(|l| l.driver.family())
                .unwrap_or(ssh_term_proto::assets::Family::Sqlite)
                == ssh_term_proto::assets::Family::Sqlite
            {
                prefix += 1;
            }
            let item = prefix + if self.struct_search_filter { cur_ix } else { row_ix };
            self.design_scroll.scroll_to_item(item);
        } else {
            // Child 0 is the sticky table header row.
            let item = 1 + if self.struct_search_filter { cur_ix } else { row_ix };
            self.struct_scroll.scroll_to_item(item);
        }
    }

    // ---- staged editing
    /// Why the grid cannot be edited, if it cannot.
    fn edit_block(&self, cx: &App) -> Option<String> {
        if self.read_only {
            return Some(t("db.edit_read_only").into());
        }
        let cols = match &self.table_cols {
            None => return Some(t("db.loading").into()),
            Some(Err(e)) => return Some(e.clone()),
            Some(Ok(c)) => c,
        };
        if self.pk_idx(cols, cx).is_none() {
            return Some(t("db.edit_no_pk").into());
        }
        None
    }

    /// Grid column indexes of the primary key (matched by name).
    fn pk_idx(&self, cols: &[ColumnInfo], cx: &App) -> Option<Vec<usize>> {
        let g = &self.grid.read(cx).delegate().cols;
        let names: Vec<&str> = cols
            .iter()
            .filter(|c| c.primary)
            .map(|c| c.name.as_str())
            .collect();
        if names.is_empty() {
            return None;
        }
        names
            .iter()
            .map(|n| g.iter().position(|c| &c.name == n))
            .collect()
    }

    fn select_cell(&mut self, r: usize, col: usize, w: &mut Window, cx: &mut Context<Self>) {
        if !self.table_mode() {
            return;
        }
        if self.delete_mode {
            if let Some(why) = self.edit_block(cx) {
                self.del_note = Some(if why == t("db.edit_no_pk") {
                    t("db.del_select_no_pk").to_string()
                } else {
                    why
                });
                cx.notify();
                return;
            }
            self.del_note = None;
            self.grid.update(cx, |s, cx| {
                let d = s.delegate_mut();
                if r < d.rows.len() {
                    if !d.del_selected.remove(&r) {
                        d.del_selected.insert(r);
                    }
                    s.refresh(cx);
                }
            });
            cx.notify();
            return;
        }
        self.sel = Some((r, col));
        let v = self.grid.read(cx).delegate().shown(r, col).0;
        self.cell_in
            .update(cx, |s, cx| s.set_value(v.unwrap_or_default(), w, cx));
        cx.notify();
    }

    fn stage(&mut self, v: Option<String>, cx: &mut Context<Self>) {
        if let Some(why) = self.edit_block(cx) {
            self.edit_note = Some(why);
            cx.notify();
            return;
        }
        let Some((r, col)) = self.sel else { return };
        let name = self
            .grid
            .read(cx)
            .delegate()
            .cols
            .get(col)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        let ty = self
            .table_cols
            .as_ref()
            .and_then(|c| c.as_ref().ok())
            .and_then(|c| c.iter().find(|x| x.name == name))
            .map(|c| c.type_name.clone())
            .unwrap_or_default();
        if !edit::editable_type(&ty) {
            self.edit_note = Some(t("db.edit_binary").into());
            cx.notify();
            return;
        }
        self.edit_note = None;
        self.grid.update(cx, |s, cx| {
            let d = s.delegate_mut();
            let n = d.rows.len();
            if r >= n {
                if let Some(m) = d.added.get_mut(r - n) {
                    m.insert(col, v);
                }
            } else if !d.deleted.contains(&r) {
                let orig = d.rows.get(r).and_then(|x| x.get(col)).cloned().flatten();
                if orig == v {
                    d.edits.remove(&(r, col));
                } else {
                    d.edits.insert((r, col), v);
                }
            }
            s.refresh(cx);
        });
        cx.notify();
    }

    /// 打开「新增行」弹窗：每列一个输入框，留空 = 用默认值。
    fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(why) = self.edit_block(cx) {
            self.edit_note = Some(why);
            cx.notify();
            return;
        }
        let n = self.grid.read(cx).delegate().cols.len();
        let ph = t("db.default_value").to_string();
        let form: Vec<_> = (0..n).map(|i| (i, input(window, cx, "", &ph))).collect();
        if let Some((_, first)) = form.first() {
            first.update(cx, |s, cx| s.focus(window, cx));
        }
        self.add_pickers.clear();
        self.add_times.clear();
        let now = chrono::Local::now().naive_local();
        for (i, inp) in &form {
            let Some(name) = self.grid.read(cx).delegate().cols.get(*i).map(|c| c.name.clone())
            else {
                continue;
            };
            let ty = self
                .table_cols
                .as_ref()
                .and_then(|c| c.as_ref().ok())
                .and_then(|c| c.iter().find(|x| x.name == name))
                .map(|c| c.type_name.to_lowercase())
                .unwrap_or_default();
            if ty.starts_with("time") && !ty.contains("stamp") {
                let st = cx.new(|cx| {
                    let mut s = TimeFieldState::new(window, cx).precision(TimePrecision::Second);
                    s.set_time(now.time(), window, cx);
                    s
                });
                let inp = inp.clone();
                let sub = cx.subscribe_in(&st, window, move |_, _, ev: &TimeFieldEvent, w, cx| {
                    let TimeFieldEvent::Change(t) = ev;
                    let v = t.format("%H:%M:%S").to_string();
                    inp.update(cx, |s, cx| s.set_value(v, w, cx));
                });
                self.add_times.insert(*i, (st, sub));
                continue;
            }
            let Some((fmt, with_time)) = date_kind(&ty) else { continue };
            let st = cx.new(|cx| {
                let s = DatePickerState::new(window, cx)
                    .date_format(fmt)
                    .default_time(now.time());
                if with_time {
                    s.time_precision(TimePrecision::Second)
                } else {
                    s
                }
            });
            let inp = inp.clone();
            let sub = cx.subscribe_in(&st, window, move |_, _, ev: &DatePickerEvent, w, cx| {
                let DatePickerEvent::Change(DateTime::Single(Some(dt))) = ev else { return };
                let v = dt.format(fmt).to_string();
                inp.update(cx, |s, cx| s.set_value(v, w, cx));
            });
            self.add_pickers.insert(*i, (st, sub));
        }
        self.add_form = Some(form);
        cx.notify();
    }

    /// 弹窗确认：把填写的值作为新行暂存；`commit` 时随即提交。
    fn finish_add_row(&mut self, commit: bool, cx: &mut Context<Self>) {
        let Some(form) = self.add_form.take() else {
            return;
        };
        let mut row = HashMap::new();
        for (i, inp) in &form {
            let v = inp.read(cx).value().to_string();
            if !v.is_empty() {
                row.insert(*i, Some(v));
            }
        }
        let r = self.grid.update(cx, |s, cx| {
            let d = s.delegate_mut();
            d.added.push(row);
            let r = d.rows.len() + d.added.len() - 1;
            s.refresh(cx);
            r
        });
        self.grid.update(cx, |s, cx| {
            s.scroll_to_row(r, cx);
            s.set_selected_cell(r, 0, cx);
        });
        self.sel = Some((r, 0));
        if commit {
            self.commit(cx);
        }
        cx.notify();
    }

    fn add_el(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let form = self.add_form.as_ref()?;
        let th = cur();
        let d = self.grid.read(cx).delegate();
        let mut body = ui::dialog_body("dbv-add-body").flex().flex_col().gap_2();
        for (i, inp) in form {
            let Some(col) = d.cols.get(*i) else { continue };
            let info = self
                .table_cols
                .as_ref()
                .and_then(|c| c.as_ref().ok())
                .and_then(|c| c.iter().find(|x| x.name == col.name));
            let mut hint = info.map(|c| c.type_name.clone()).unwrap_or_default();
            if let Some(c) = info {
                if c.primary {
                    hint.push_str(" · PK");
                }
                if c.nullable == Some(false) {
                    hint.push_str(" · NOT NULL");
                }
                if !c.extra.is_empty() {
                    hint.push_str(&format!(" · {}", c.extra));
                }
            }
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(150.))
                            .flex_shrink_0()
                            .min_w_0()
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .text_size(px(ui::fs_body()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c(th.text))
                                    .child(col.name.clone()),
                            )
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay1))
                                    .child(hint),
                            ),
                    )
                    .child(div().flex_1().min_w_0().child(ui::text_field(inp, false)))
                    .children(self.add_times.get(i).map(|(st, _)| {
                        div().w(px(190.)).flex_shrink_0().child(TimeField::new(st))
                    }))
                    .children(self.add_pickers.get(i).map(|(st, _)| {
                        div().w(px(190.)).flex_shrink_0().child(DatePicker::new(st).cleanable(false))
                    })),
            );
        }
        Some(ui::modal(
            ui::card(560.)
                .child(ui::dialog_header(
                    Some(IconName::Plus),
                    c(th.accent),
                    t("db.add_row"),
                    Some(t("db.add_row_hint").into()),
                    None,
                ))
                .child(body)
                .child(ui::dialog_footer(
                    None,
                    vec![
                        ui::button("dbv-add-no", t("ui.cancel"), 0)
                            .on_click(cx.listener(|v, _, _w, cx| {
                                v.add_form = None;
                                cx.notify();
                            }))
                            .into_any_element(),
                        ui::button("dbv-add-stage", t("db.add_stage"), 0)
                            .on_click(cx.listener(|v, _, _w, cx| v.finish_add_row(false, cx)))
                            .into_any_element(),
                        ui::button("dbv-add-commit", t("db.add_commit"), 1)
                            .on_click(cx.listener(|v, _, _w, cx| v.finish_add_row(true, cx)))
                            .into_any_element(),
                    ],
                )),
        ))
    }

    /// Mark the selected row deleted (a new row is just dropped); again to unmark.
    fn delete_row(&mut self, cx: &mut Context<Self>) {
        if let Some(why) = self.edit_block(cx) {
            self.edit_note = Some(why);
            cx.notify();
            return;
        }
        let Some((r, _)) = self.sel else { return };
        self.grid.update(cx, |s, cx| {
            let d = s.delegate_mut();
            let n = d.rows.len();
            if r >= n {
                if r - n < d.added.len() {
                    d.added.remove(r - n);
                }
            } else if !d.deleted.remove(&r) {
                d.deleted.insert(r);
                d.edits.retain(|k, _| k.0 != r);
            }
            s.refresh(cx);
        });
        cx.notify();
    }

    fn rollback(&mut self, cx: &mut Context<Self>) {
        self.grid.update(cx, |s, cx| {
            s.delegate_mut().clear_staged();
            s.refresh(cx);
        });
        self.edit_note = None;
        cx.notify();
    }

    /// Staged changes as statements, in delete → update → insert order.
    fn staged_sql(&self, cx: &App) -> Result<Vec<String>, String> {
        let live = self
            .live
            .as_ref()
            .ok_or_else(|| t("db.not_connected").to_string())?;
        let cols = self
            .table_cols
            .as_ref()
            .and_then(|c| c.as_ref().ok())
            .ok_or_else(|| t("db.loading").to_string())?;
        let pk = self
            .pk_idx(cols, cx)
            .ok_or_else(|| t("db.edit_no_pk").to_string())?;
        let f = live.driver.family();
        let q = dialect::qualified(
            f,
            &self.target.database,
            self.target.schema.as_deref(),
            self.target.table.as_deref().unwrap_or_default(),
        );
        let d = self.grid.read(cx).delegate();
        let key = |r: usize| edit::key_of(&d.cols, &pk, &d.rows[r]);
        let mut out = vec![];
        let sql = |c: &edit::Change| edit::to_sql_typed(f, &q, cols, c);
        for &r in &d.deleted {
            out.push(sql(&edit::Change::Delete { key: key(r) }));
        }
        let mut by_row: BTreeMap<usize, Vec<(usize, Option<String>)>> = BTreeMap::new();
        for ((r, col), v) in &d.edits {
            by_row.entry(*r).or_default().push((*col, v.clone()));
        }
        for (r, mut set) in by_row {
            if d.deleted.contains(&r) {
                continue;
            }
            set.sort_by_key(|x| x.0);
            let set = set
                .into_iter()
                .map(|(col, v)| (d.cols[col].name.clone(), v))
                .collect();
            out.push(sql(&edit::Change::Update { key: key(r), set }));
        }
        for m in &d.added {
            let mut values: Vec<(usize, Option<String>)> =
                m.iter().map(|(k, v)| (*k, v.clone())).collect();
            values.sort_by_key(|x| x.0);
            out.push(sql(&edit::Change::Insert {
                values: values
                    .into_iter()
                    .map(|(col, v)| (d.cols[col].name.clone(), v))
                    .collect(),
            }));
        }
        Ok(out)
    }

    fn commit(&mut self, cx: &mut Context<Self>) {
        match self.staged_sql(cx) {
            Err(e) => {
                self.edit_note = Some(e);
                cx.notify();
            }
            Ok(v) if v.is_empty() => {}
            Ok(v) if self.production || !self.grid.read(cx).delegate().deleted.is_empty() => {
                self.ask = Some(Ask::Commit(v));
                cx.notify();
            }
            Ok(v) => self.apply(v, cx),
        }
    }

    /// Run statements in one transaction, then reload the table.
    fn apply(&mut self, stmts: Vec<String>, cx: &mut Context<Self>) {
        let Some(live) = self.live.clone() else {
            return;
        };
        self.ask = None;
        self.busy = true;
        self.edit_note = None;
        self.status = t("db.committing").into();
        let (db, schema) = (self.target.database.clone(), self.target.schema.clone());
        let n = stmts.len();
        let summary = one_line(&stmts.join("; "));
        let started = Instant::now();
        let h =
            self.spawn_live(async move { live.driver.apply(&db, schema.as_deref(), stmts).await });
        cx.spawn(async move |this, cx| {
            let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                let ms = started.elapsed().as_millis();
                match r {
                    Ok(rows) => {
                        log_push(
                            &v.log,
                            &v.conn_name,
                            &summary,
                            true,
                            tf("db.affected_ms", &[("n", &rows), ("ms", &ms)]),
                        );
                        v.grid.update(cx, |s, _| s.delegate_mut().clear_staged());
                        v.load_page(true, cx);
                        v.done_note = Some(tf("db.committed", &[("n", &n), ("rows", &rows)]));
                        v.status = v.done_note.clone().unwrap_or_default();
                    }
                    Err(e) => {
                        log_push(&v.log, &v.conn_name, &summary, false, format!("{e:#}"));
                        v.edit_note = Some(tf("db.commit_failed", &[("e", &format!("{e:#}"))]));
                        v.status.clear();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    // ---- export / import
    fn copy_markdown(&mut self, cx: &mut Context<Self>) {
        self.pop = None;
        let (cols, rows) = {
            let d = self.grid.read(cx).delegate();
            (d.cols.clone(), d.rows.clone())
        };
        if cols.is_empty() {
            self.status = t("db.export_empty").into();
            cx.notify();
            return;
        }
        let md = export::to_markdown(&cols, &rows);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(md));
        self.flash_status(t("db.copied").into(), cx);
    }

    fn export(&mut self, fmt: export::Format, cx: &mut Context<Self>) {
        self.pop = None;
        let f = self
            .live
            .as_ref()
            .map(|l| l.driver.family())
            .unwrap_or(ssh_term_proto::assets::Family::Sqlite);
        let (cols, rows) = {
            let d = self.grid.read(cx).delegate();
            (d.cols.clone(), d.rows.clone())
        };
        if let (Some(table), Some(live)) = (self.target.table.clone(), self.live.clone()) {
            return self.export_table(live, table, fmt, cx);
        }
        if cols.is_empty() {
            self.status = t("db.export_empty").into();
            cx.notify();
            return;
        }
        let base = self.target.table.clone().unwrap_or_else(|| "result".into());
        let q = match &self.target.table {
            Some(tb) => {
                dialect::qualified(f, &self.target.database, self.target.schema.as_deref(), tb)
            }
            None => dialect::quote_ident(f, "result"),
        };
        let text = export::export(fmt, f, &q, &cols, &rows);
        let n = rows.len();
        let dir = home_dir();
        let rx = cx.prompt_for_new_path(&dir, Some(&format!("{base}.{}", fmt.ext())));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let r = std::fs::write(&path, text);
            let _ = this.update(cx, |v, cx| {
                v.status = match r {
                    Ok(()) => tf("db.exported", &[("n", &n), ("path", &path.display())]),
                    Err(e) => tf("db.export_failed", &[("e", &e)]),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Whole table (current filter and sort) streamed to a file; stoppable.
    fn export_table(
        &mut self,
        live: Arc<Live>,
        table: String,
        fmt: export::Format,
        cx: &mut Context<Self>,
    ) {
        let rx = cx.prompt_for_new_path(&home_dir(), Some(&format!("{table}.{}", fmt.ext())));
        let (db, schema, where_) = (
            self.target.database.clone(),
            self.target.schema.clone(),
            self.applied_where.clone(),
        );
        let order = {
            let d = self.grid.read(cx).delegate();
            d.sort
                .and_then(|(i, desc)| d.cols.get(i).map(|c| (c.name.clone(), desc)))
        };
        let rt = self.rt.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let slot = Arc::new(CancelSlot::default());
            let Ok(gen) = this.update(cx, |v, cx| {
                v.gen += 1;
                v.busy = true;
                v.slot = Some(slot.clone());
                v.status = t("db.exporting").into();
                cx.notify();
                v.gen
            }) else {
                return;
            };
            let p2 = path.clone();
            let started = Instant::now();
            let h = rt.spawn(async move {
                live.driver
                    .export_table(
                        &db,
                        schema.as_deref(),
                        &table,
                        &where_,
                        order.as_ref().map(|(c, d)| (c.as_str(), *d)),
                        fmt,
                        &p2,
                        Some(slot),
                    )
                    .await
            });
            let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.gen != gen {
                    return;
                }
                v.busy = false;
                v.slot = None;
                v.status = match r {
                    Ok(n) => tf(
                        "db.exported_ms",
                        &[
                            ("n", &n),
                            ("path", &path.display()),
                            ("ms", &started.elapsed().as_millis()),
                        ],
                    ),
                    Err(e) => tf("db.export_failed", &[("e", &format!("{e:#}"))]),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn import(&mut self, cx: &mut Context<Self>) {
        self.pop = None;
        if let Some(why) = if self.read_only {
            Some(t("db.edit_read_only").to_string())
        } else {
            None
        } {
            self.edit_note = Some(why);
            cx.notify();
            return;
        }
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
            let _ = this.update(cx, |v, cx| {
                v.import_file(&path, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn import_file(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        let fail =
            |v: &mut Self, e: String| v.edit_note = Some(tf("db.import_failed", &[("e", &e)]));
        let (Some(live), Some(table)) = (self.live.clone(), self.target.table.clone()) else {
            return;
        };
        let text = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => return fail(self, e.to_string()),
        };
        let file = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let f = live.driver.family();
        let q = dialect::qualified(
            f,
            &self.target.database,
            self.target.schema.as_deref(),
            &table,
        );
        let parsed = match export::Format::from_path(path) {
            Some(export::Format::Csv) => export::parse_csv(&text),
            Some(export::Format::Json) => export::parse_json(&text),
            Some(export::Format::Sql) => {
                let stmts: Vec<String> = split::split(&text).into_iter().map(|s| s.text).collect();
                let n = stmts.len();
                self.ask = Some(Ask::Import {
                    stmts,
                    rows: n,
                    file,
                });
                return;
            }
            None => return fail(self, t("db.import_format").into()),
        };
        let (header, rows) = match parsed {
            Ok(x) => x,
            Err(e) => return fail(self, format!("{e:#}")),
        };
        // file columns map onto the table's (case-insensitive); values typed by column
        let cols: Vec<ColumnInfo> = match &self.table_cols {
            Some(Ok(c)) => c.clone(),
            _ => self.grid.read(cx).delegate().cols.clone(),
        };
        let n = rows.len();
        let stmts = match export::import_statements(f, &q, &cols, &header, &rows, 200) {
            Ok(s) => s,
            Err(e) => return fail(self, format!("{e:#}")),
        };
        self.ask = Some(Ask::Import {
            stmts,
            rows: n,
            file,
        });
    }

    fn open_sql(&mut self, cx: &mut Context<Self>) {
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
            let r = std::fs::read(&path).map(|b| String::from_utf8_lossy(&b).into_owned());
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(s) => {
                        v.pending_sql = Some(s);
                        v.status = path.display().to_string();
                    }
                    Err(e) => v.error = Some(tf("db.open_failed", &[("e", &e)])),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Tree context-menu request on a table tab.
    pub fn intent(&mut self, i: Intent, cx: &mut Context<Self>) {
        match i {
            Intent::Design => {
                self.sub = Sub::Structure;
                if matches!(self.table_cols, Some(Ok(_))) {
                    self.start_design(cx);
                } else {
                    self.pending_design = true;
                }
            }
            Intent::Export => self.pop = Some(Pop::Export),
        }
        cx.notify();
    }

    /// Write the editor back to its saved query file.
    fn save_file(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(p) = self.saved_file.clone() else {
            return false;
        };
        let text = self.editor.read(cx).value().to_string();
        match std::fs::write(&p, text) {
            Ok(()) => self.flash_status(
                tf(
                    "dbt.saved_file",
                    &[(
                        "name",
                        &p.file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default(),
                    )],
                ),
                cx,
            ),
            Err(e) => {
                self.status_seq = self.status_seq.wrapping_add(1);
                self.status = tf("db.export_failed", &[("e", &e)]);
            }
        }
        cx.notify();
        true
    }

    /// Empty designer for a table that does not exist yet. `group` is refreshed after CREATE.
    pub fn begin_create(&mut self, group: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            self.design_err = Some(t("db.edit_read_only").into());
            self.sub = Sub::Structure;
            cx.notify();
            return;
        }
        self.creating = true;
        self.refresh_key = Some(group);
        self.sub = Sub::Structure;
        self.table_cols = Some(Ok(vec![]));
        self.title = t("dbt.new_table").into();
        self.create_name = Some(input(window, cx, "", &t("db.ph_table")));
        self.design_err = None;
        self.design_src = Some((vec![], vec![], vec![]));
        cx.notify();
    }

    // ---- structure designer
    fn start_design(&mut self, cx: &mut Context<Self>) {
        let (Some(live), Some(table), Some(Ok(cols))) = (
            self.live.clone(),
            self.target.table.clone(),
            self.table_cols.clone(),
        ) else {
            return;
        };
        if self.read_only {
            self.design_err = Some(t("db.edit_read_only").into());
            cx.notify();
            return;
        }
        let (db, schema) = (self.target.database.clone(), self.target.schema.clone());
        self.design_err = None;
        let h = self.spawn_live(async move {
            let ix = live.driver.indexes(&db, schema.as_deref(), &table).await?;
            let fk = live
                .driver
                .foreign_keys(&db, schema.as_deref(), &table)
                .await?;
            anyhow::Ok((ix, fk))
        });
        cx.spawn(async move |this, cx| {
            let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok((ix, fk)) => v.design_src = Some((cols, ix, fk)),
                    Err(e) => v.design_err = Some(format!("{e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn build_design(
        &mut self,
        (cols, ix, fks): DesignSrc,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let f = self
            .live
            .as_ref()
            .map(|l| l.driver.family())
            .unwrap_or(ssh_term_proto::assets::Family::Sqlite);
        let mut d = Design::default();
        for c in &cols {
            let def = alter::ColDef::from_info(f, c);
            d.cols.push(self.dcol(Some(def), window, cx));
        }
        for i in ix
            .into_iter()
            .filter(|i| !i.constraint || !i.name.is_empty())
        {
            d.idx.push(Self::didx(Some(i), window, cx));
        }
        for k in fks {
            d.fks.push(Self::dfk(Some(k), window, cx));
        }
        self.design = Some(d);
    }
    fn dcol(&self, def: Option<alter::ColDef>, window: &mut Window, cx: &mut App) -> DCol {
        let e = def.clone().unwrap_or_default();
        DCol {
            name: input(window, cx, &e.name, &t("db.ph_name")),
            ty: input(window, cx, &e.type_name, &t("db.ph_type")),
            default: input(
                window,
                cx,
                e.default.as_deref().unwrap_or(""),
                &t("db.ph_default"),
            ),
            comment: input(window, cx, &e.comment, &t("db.ph_comment")),
            nullable: def.as_ref().is_none_or(|d| d.nullable),
            dropped: false,
            orig: def,
        }
    }
    fn didx(def: Option<alter::IndexDef>, window: &mut Window, cx: &mut App) -> DIdx {
        let e = def.clone().unwrap_or_default();
        DIdx {
            name: input(window, cx, &e.name, &t("db.ph_name")),
            cols: input(window, cx, &e.columns.join(", "), &t("db.ph_columns")),
            unique: e.unique,
            dropped: false,
            orig: def,
        }
    }
    fn dfk(def: Option<alter::FkDef>, window: &mut Window, cx: &mut App) -> DFk {
        let e = def.clone().unwrap_or_default();
        DFk {
            name: input(window, cx, &e.name, &t("db.ph_name")),
            cols: input(window, cx, &e.columns.join(", "), &t("db.ph_columns")),
            ref_table: input(window, cx, &e.ref_table, &t("db.ph_ref_table")),
            ref_cols: input(window, cx, &e.ref_columns.join(", "), &t("db.ph_ref_cols")),
            on_delete: input(window, cx, &e.on_delete, &t("db.ph_on_delete")),
            on_update: input(window, cx, &e.on_update, &t("db.ph_on_update")),
            dropped: false,
            orig: def,
        }
    }

    /// Edits in the designer as ALTER operations.
    fn design_ops(&self, cx: &App) -> Result<Vec<alter::Op>, String> {
        use alter::Op;
        let Some(d) = &self.design else {
            return Ok(vec![]);
        };
        let mut ops = vec![];
        for c in &d.cols {
            let def = alter::ColDef {
                name: val(&c.name, cx),
                type_name: val(&c.ty, cx),
                nullable: c.nullable,
                default: Some(val(&c.default, cx)).filter(|s| !s.is_empty()),
                comment: val(&c.comment, cx),
                extra: c.orig.as_ref().map(|o| o.extra.clone()).unwrap_or_default(),
            };
            match (&c.orig, c.dropped) {
                (None, true) => {}
                (None, false) => ops.push(Op::AddColumn(def)),
                (Some(o), true) => ops.push(Op::DropColumn(o.name.clone())),
                (Some(o), false) if *o != def => ops.push(Op::ModifyColumn {
                    old: o.clone(),
                    new: def,
                }),
                _ => {}
            }
        }
        for i in &d.idx {
            let def = alter::IndexDef {
                name: val(&i.name, cx),
                columns: alter::parse_names(&val(&i.cols, cx)),
                unique: i.unique,
                constraint: i.orig.as_ref().is_some_and(|o| o.constraint),
            };
            let changed = i.orig.as_ref().is_some_and(|o| {
                o.name != def.name || o.columns != def.columns || o.unique != def.unique
            });
            if let Some(o) = &i.orig {
                if i.dropped || changed {
                    ops.push(Op::DropIndex(o.clone()));
                }
            }
            if !i.dropped && (i.orig.is_none() || changed) {
                ops.push(Op::AddIndex(def));
            }
        }
        for k in &d.fks {
            let up = |i: &Entity<InputState>| val(i, cx).to_ascii_uppercase();
            let (od, ou) = (up(&k.on_delete), up(&k.on_update));
            for a in [&od, &ou] {
                if !a.is_empty() && !alter::FK_ACTIONS.contains(&a.as_str()) {
                    return Err(tf("db.alter_err_fk_action", &[("a", a)]));
                }
            }
            let def = alter::FkDef {
                name: val(&k.name, cx),
                columns: alter::parse_names(&val(&k.cols, cx)),
                ref_table: val(&k.ref_table, cx),
                ref_columns: alter::parse_names(&val(&k.ref_cols, cx)),
                on_delete: od,
                on_update: ou,
            };
            let changed = k.orig.as_ref().is_some_and(|o| *o != def);
            if let Some(o) = &k.orig {
                if k.dropped || changed {
                    ops.push(Op::DropFk(o.name.clone()));
                }
            }
            if !k.dropped && (k.orig.is_none() || changed) {
                ops.push(Op::AddFk(def));
            }
        }
        Ok(ops)
    }

    fn preview_design(&mut self, cx: &mut Context<Self>) {
        let Some(live) = &self.live else { return };
        let f = live.driver.family();
        let name = if self.creating {
            let n = self
                .create_name
                .as_ref()
                .map(|i| val(i, cx))
                .unwrap_or_default();
            if n.is_empty() {
                self.design_err = Some(t("db.create_need_name").into());
                cx.notify();
                return;
            }
            n
        } else {
            self.target.table.clone().unwrap_or_default()
        };
        let q = dialect::qualified(
            f,
            &self.target.database,
            self.target.schema.as_deref(),
            &name,
        );
        let r = if self.creating {
            self.pending_table = Some(name);
            self.design_ops(cx).and_then(|ops| {
                alter::create_table(f, &q, &ops)
                    .map(|s| vec![s])
                    .map_err(|e| format!("{e:#}"))
            })
        } else {
            self.design_ops(cx).and_then(|ops| {
                if ops.is_empty() {
                    Err(t("db.alter_none").to_string())
                } else {
                    alter::statements(f, &q, self.target.schema.as_deref(), &ops)
                        .map_err(|e| format!("{e:#}"))
                }
            })
        };
        match r {
            Ok(stmts) => {
                self.design_err = None;
                self.ask = Some(Ask::Alter(stmts));
            }
            Err(e) => {
                self.pending_table = None;
                self.design_err = Some(e);
            }
        }
        cx.notify();
    }

    fn apply_alter(&mut self, stmts: Vec<String>, cx: &mut Context<Self>) {
        let Some(live) = self.live.clone() else {
            return;
        };
        self.ask = None;
        self.busy = true;
        self.status = t("db.altering").into();
        let (db, schema) = (self.target.database.clone(), self.target.schema.clone());
        let n = stmts.len();
        let summary = one_line(&stmts.join("; "));
        let h =
            self.spawn_live(async move { live.driver.apply(&db, schema.as_deref(), stmts).await });
        cx.spawn(async move |this, cx| {
            let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                match r {
                    Ok(_) => {
                        log_push(&v.log, &v.conn_name, &summary, true, String::new());
                        v.status = tf("db.altered", &[("n", &n)]);
                        v.design = None;
                        v.table_cols = None;
                        v.ddl = None;
                        if let Some(name) = v.pending_table.take() {
                            v.creating = false;
                            v.create_name = None;
                            v.target.table = Some(name);
                            v.title = v.make_title();
                            if let Some(k) = v.refresh_key.clone() {
                                cx.emit(DbEvent::Refresh(k));
                            }
                        }
                        v.load_meta(cx);
                        v.reset_completion(cx);
                        v.load_page(true, cx);
                    }
                    Err(e) => {
                        log_push(&v.log, &v.conn_name, &summary, false, format!("{e:#}"));
                        v.design_err = Some(tf("db.alter_failed", &[("e", &format!("{e:#}"))]));
                        v.status.clear();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    // ---- history / saved queries
    fn record(&mut self, sql: &str, ok: bool, ms: u64) {
        let mut s = history::Store::load();
        s.record(history::Entry {
            sql: sql.trim().to_string(),
            conn: self.target.conn.clone(),
            database: self.target.database.clone(),
            at: chrono::Utc::now().timestamp(),
            ok,
            ms,
        });
        let _ = s.save();
        self.hist = s;
    }

    /// 成功确认。两秒后从状态栏收起；之后写入的状态会换掉序号。
    fn flash_status(&mut self, msg: String, cx: &mut Context<Self>) {
        self.status_seq = self.status_seq.wrapping_add(1);
        let seq = self.status_seq;
        self.status = msg.clone();
        ui::flash_after(
            cx,
            seq,
            |v| v.status_seq,
            move |v| {
                if v.status == msg {
                    v.status.clear();
                }
            },
        );
        cx.notify();
    }

    fn copy_struct_col_name(&mut self, row: usize, name: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(name.clone()));
        self.struct_copy_seq = self.struct_copy_seq.wrapping_add(1);
        let seq = self.struct_copy_seq;
        self.struct_copied = Some((row, name.clone()));
        ui::flash_after(
            cx,
            seq,
            |v| v.struct_copy_seq,
            |v| {
                v.struct_copied = None;
            },
        );
        cx.emit(DbEvent::Toast(tf("db.struct_copied_col", &[("col", &name)])));
        cx.notify();
    }

    fn save_query(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let name = self.save_in.read(cx).value().trim().to_string();
        let sql = self.editor.read(cx).value().to_string();
        if name.is_empty() || sql.trim().is_empty() {
            return;
        }
        let mut s = history::Store::load();
        s.save_query(history::Saved {
            name,
            sql,
            conn: self.target.conn.clone(),
        });
        let _ = s.save();
        self.hist = s;
        self.save_in.update(cx, |s, cx| s.set_value("", w, cx));
        self.flash_status(t("db.saved_ok").into(), cx);
    }

    fn delete_saved(&mut self, name: &str, cx: &mut Context<Self>) {
        let mut s = history::Store::load();
        s.remove_saved(name);
        let _ = s.save();
        self.hist = s;
        cx.notify();
    }

    fn load_sql(&mut self, sql: String, w: &mut Window, cx: &mut Context<Self>) {
        self.pop = None;
        self.close_comp(cx);
        self.comp_lens[CompTarget::Sql as usize] = sql.len();
        self.editor.update(cx, |s, cx| {
            s.set_value(sql, w, cx);
            s.focus(w, cx);
        });
        cx.notify();
    }

    fn toggle_pop(&mut self, p: Pop, cx: &mut Context<Self>) {
        // the mouse-down that closed it (outside the card) is this very click on its button
        if self.pop.is_none()
            && self
                .pop_closed
                .is_some_and(|(q, at)| q == p && at.elapsed() < Duration::from_millis(300))
        {
            self.pop_closed = None;
            return;
        }
        self.pop = if self.pop == Some(p) { None } else { Some(p) };
        if self.pop.is_some() {
            self.hist = history::Store::load();
        }
        cx.notify();
    }

    // ---- render
    fn toolbar_btn(
        id: &'static str,
        ic: IconName,
        label: Option<String>,
        tip: &'static str,
    ) -> gpui::Stateful<gpui::Div> {
        let th = cur();
        let _ = tip;
        div()
            .id(id)
            .h(px(ui::H_COMPACT))
            .px_2()
            .rounded(px(ui::R_MD))
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .flex_shrink_0()
            .text_size(px(ui::fs_small()))
            .text_color(c(th.subtext))
            .hover(|d| d.bg(crate::theme::hover_bg()))
            .active(|d| d.bg(crate::theme::hover_bg()))
            .child(icon(ic, ui::IC_SM, c(th.subtext)))
            .children(label)
    }

    fn header(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let th = cur();
        let mut row = ui::toolbar();
        let mut filter_row: Option<gpui::Div> = None;
        row = row.child(
            div()
                .px_1()
                .flex()
                .items_center()
                .gap_1()
                .max_w(px(300.))
                .min_w_0()
                .child(icon(
                    if self.table_mode() {
                        IconName::Table
                    } else {
                        IconName::Database
                    },
                    ui::IC_SM,
                    c(th.accent),
                ))
                .child(
                    div()
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.subtext))
                        .child(self.crumbs()),
                ),
        );
        if self.read_only {
            row = row.child(ui::tag(t("db.read_only"), c(th.warning)));
        }
        if self.production {
            row = row.child(ui::tag(t("tag.production"), c(th.error)));
        }
        row = row.child(div().w(px(8.)));
        if self.table_mode() || self.creating {
            let me = cx.entity().downgrade();
            let subs = [
                ("data".to_string(), t("db.sub_data").to_string()),
                ("structure".to_string(), t("db.sub_structure").to_string()),
                ("ddl".to_string(), "DDL".to_string()),
            ];
            let cur_sub = match self.sub {
                Sub::Data => "data",
                Sub::Structure => "structure",
                Sub::Ddl => "ddl",
            };
            row = row.when(!self.creating, |row| {
                row.child(div().flex_shrink_0().child(ui::segmented(
                    "dbv-sub",
                    &subs,
                    cur_sub,
                    move |v, _w, cx| {
                        let sub = match v.as_str() {
                            "structure" => Sub::Structure,
                            "ddl" => Sub::Ddl,
                            _ => Sub::Data,
                        };
                        let _ = me.update(cx, |this, cx| this.set_sub(sub, cx));
                    },
                )))
            });
            row = row.child(div().w(px(6.)));
            if self.sub == Sub::Data {
                let can_edit = self.edit_block(cx).is_none();
                row = row
                    .child(
                        Self::toolbar_btn("dbv-refresh", IconName::RefreshCw, None, "")
                            .on_click(cx.listener(|v, _, _w, cx| v.guarded(Next::Reload, cx))),
                    )
                    .when(can_edit, |row| {
                        row.child(
                            Self::toolbar_btn(
                                "dbv-add-row-top",
                                IconName::Plus,
                                Some(t("db.add_row").into()),
                                "",
                            )
                            .on_click(cx.listener(|v, _, w, cx| v.add_row(w, cx))),
                        )
                    })
                    .when(!self.read_only, |row| {
                        let dm = self.delete_mode;
                        row.child(
                            Self::toolbar_btn(
                                "dbv-del-mode-top",
                                IconName::Trash,
                                Some(t("db.del_mode").into()),
                                "",
                            )
                            .when(dm, |d| {
                                d.bg(c(th.error).opacity(0.14)).text_color(c(th.error))
                            })
                            .tooltip(ui::tip(t("db.del_mode_tip")))
                            .on_click(cx.listener(|v, _, _w, cx| {
                                if v.delete_mode {
                                    v.request_exit_delete_mode(DeleteExitNext::StayData, cx);
                                } else {
                                    v.enter_delete_mode(cx);
                                }
                            })),
                        )
                    })
                    .child(div().flex_1());
                let mut f = ui::toolbar().child(
                    div()
                        .px_1()
                        .text_size(px(ui::fs_small()))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c(th.overlay1))
                        .child("WHERE"),
                );
                if let Some(Ok(cols)) = &self.table_cols {
                    *self.where_cols.borrow_mut() = cols
                        .iter()
                        .map(|c| (c.name.clone(), c.type_name.clone()))
                        .collect();
                }
                // `Editor` unconditionally applies Size::Medium paddings (top=8, left=6) and a 6px
                // code-editor gutter margin even with line_number/folding off; wrap it to match `text_field`.
                let where_focused = self.where_in.read(cx).has_selection_focus(window, cx);
                let where_fs = ui::fs_body();
                let where_lh = ui::lh(where_fs);
                let where_pad_top = ((ui::H_DEFAULT - 2. - where_lh) * 0.5).floor();
                let where_cth = gpui_component::Theme::global(cx);
                let where_border = if where_focused {
                    where_cth.ring
                } else {
                    where_cth.input
                };
                let where_bg = where_cth.input_background();
                f = f
                    .child(
                        Self::bind_comp_keys(
                            div()
                                .flex_1()
                                .min_w(px(160.))
                                .h(px(ui::H_DEFAULT))
                                .rounded(px(ui::R_MD))
                                .bg(where_bg)
                                .border_1()
                                .border_color(where_border),
                            CompTarget::Where,
                            cx,
                        )
                        .child(
                            div().size_full().overflow_hidden().child(
                                Editor::new(&self.where_in)
                                    .appearance(false)
                                    .w_full()
                                    .mt(px(where_pad_top - 8.))
                                    .ml(px(ui::INPUT_PX - 12.))
                                    .font_family(ui::mono_family())
                                    .text_size(px(where_fs))
                                    .line_height(px(where_lh)),
                            ),
                        ),
                    )
                    .child(
                        ui::button("dbv-apply", t("db.apply"), 1)
                            .on_click(cx.listener(|v, _, _w, cx| v.guarded(Next::Where, cx))),
                    );
                if !self.applied_where.is_empty() || !self.where_in.read(cx).value().is_empty() {
                    f = f.child(ui::button("dbv-clear", t("db.clear_filter"), 3).on_click(
                        cx.listener(|v, _, window, cx| {
                            v.close_comp(cx);
                            v.comp_lens[CompTarget::Where as usize] = 0;
                            v.where_in.update(cx, |s, cx| s.set_value("", window, cx));
                            v.guarded(Next::Where, cx);
                        }),
                    ));
                }
                filter_row = Some(f);
                row = row
                    .child(
                        Self::toolbar_btn(
                            "dbv-to-sql",
                            IconName::SquareTerminal,
                            Some(t("ux.db_open_sql_tab").into()),
                            "",
                        )
                        .on_click(cx.listener(|v, _, _w, cx| {
                            let Some(tb) = v.target.table.clone() else {
                                return;
                            };
                            let fam = v
                                .live
                                .as_ref()
                                .map(|l| l.driver.family())
                                .unwrap_or(ssh_term_proto::assets::Family::Mysql);
                            let q = dialect::qualified(
                                fam,
                                &v.target.database,
                                v.target.schema.as_deref(),
                                &tb,
                            );
                            let mut sql = format!("SELECT * FROM {q}");
                            if !v.applied_where.trim().is_empty() {
                                sql.push_str(&format!(" WHERE {}", v.applied_where.trim()));
                            }
                            sql.push_str(" LIMIT 100;");
                            let mut tg = v.target.clone();
                            tg.table = None;
                            cx.emit(DbEvent::OpenQuery(tg, sql));
                        })),
                    )
                    .child(
                        Self::toolbar_btn(
                            "dbv-export",
                            IconName::ArrowDownToLine,
                            Some(t("db.export").into()),
                            "",
                        )
                        .on_click(cx.listener(|v, _, _w, cx| v.toggle_pop(Pop::Export, cx))),
                    )
                    .child(
                        Self::toolbar_btn(
                            "dbv-import",
                            IconName::ArrowUpFromLine,
                            Some(t("db.import").into()),
                            "",
                        )
                        .on_click(cx.listener(|v, _, _w, cx| v.import(cx))),
                    );
                if self.busy && self.slot.is_some() {
                    row = row.child(
                        Self::toolbar_btn(
                            "dbv-tstop",
                            IconName::Square,
                            Some(t("db.stop").into()),
                            "",
                        )
                        .on_click(cx.listener(|v, _, _w, cx| v.cancel(cx))),
                    );
                }
            } else {
                let find_hint = if cfg!(target_os = "macos") {
                    format!("{} (⌘F)", t("db.struct_search_btn"))
                } else {
                    format!("{} (Ctrl+F)", t("db.struct_search_btn"))
                };
                row = row
                    .child(div().flex_1())
                    .when(self.sub == Sub::Structure, |row| {
                        let open = self.struct_search_open;
                        row.child(
                            Self::toolbar_btn("dbv-struct-search-btn", IconName::Search, None, "")
                                .when(open, |d| {
                                    d.bg(crate::theme::selected_bg()).text_color(c(th.accent))
                                })
                                .tooltip(ui::tip(find_hint.clone()))
                                .on_click(cx.listener(|v, _, w, cx| {
                                    if v.struct_search_open {
                                        v.close_struct_search(cx);
                                    } else {
                                        v.handle_find_shortcut(w, cx);
                                    }
                                })),
                        )
                    })
                    .when(!self.creating, |row| {
                    row.child(
                        Self::toolbar_btn("dbv-meta-refresh", IconName::RefreshCw, None, "")
                            .on_click(cx.listener(|v, _, _w, cx| {
                                if v.sub == Sub::Ddl {
                                    v.load_ddl(cx)
                                } else {
                                    v.table_cols = None;
                                    v.load_meta(cx)
                                }
                                cx.notify();
                            })),
                    )
                });
                if self.sub == Sub::Structure && !self.read_only {
                    row = row.child(if self.design.is_some() {
                        div()
                            .flex()
                            .gap_1()
                            .child(ui::button("dbv-design-cancel", t("ui.cancel"), 0).on_click(
                                cx.listener(|v, _, _w, cx| {
                                    if v.creating {
                                        v.design_err = None;
                                        v.design_src = Some((vec![], vec![], vec![]));
                                    } else {
                                        v.design = None;
                                        v.design_err = None;
                                    }
                                    cx.notify();
                                }),
                            ))
                            .child(
                                ui::button("dbv-design-apply", t("db.preview_apply"), 1)
                                    .on_click(cx.listener(|v, _, _w, cx| v.preview_design(cx))),
                            )
                            .into_any_element()
                    } else {
                        Self::toolbar_btn(
                            "dbv-design",
                            IconName::Settings2,
                            Some(t("db.design").into()),
                            "",
                        )
                        .on_click(cx.listener(|v, _, _w, cx| v.start_design(cx)))
                        .into_any_element()
                    });
                }
                if self.sub == Sub::Ddl {
                    row = row.child(
                        Self::toolbar_btn(
                            "dbv-ddl-copy",
                            IconName::Copy,
                            Some(t("db.copy").into()),
                            "",
                        )
                        .on_click(cx.listener(|v, _, _w, cx| {
                            if let Some(Ok(s)) = &v.ddl {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(s.clone()));
                                v.flash_status(t("db.copied").into(), cx);
                            }
                        })),
                    );
                }
            }
        } else {
            row = row
                .child(if self.busy {
                    Self::toolbar_btn("dbv-stop", IconName::Square, Some(t("db.stop").into()), "")
                        .bg(c(th.error).opacity(0.12))
                        .text_color(c(th.error))
                        .on_click(cx.listener(|v, _, _w, cx| v.cancel(cx)))
                } else {
                    Self::toolbar_btn("dbv-run", IconName::Play, Some(t("db.run").into()), "")
                        .bg(crate::theme::accent_bg())
                        .border_1()
                        .border_color(crate::theme::active_border())
                        .text_color(c(th.accent))
                        .font_weight(FontWeight::MEDIUM)
                        .on_click(cx.listener(|v, _, _w, cx| v.run_sql(false, cx)))
                })
                .child(
                    Self::toolbar_btn(
                        "dbv-run-all",
                        IconName::ListVideo,
                        Some(t("db.run_all").into()),
                        "",
                    )
                    .on_click(cx.listener(|v, _, _w, cx| v.run_sql(true, cx))),
                )
                .child(
                    Self::toolbar_btn(
                        "dbv-fmt-sql",
                        IconName::Sparkles,
                        Some(t("ux.db_format_sql").into()),
                        "",
                    )
                    .on_click(cx.listener(|v, _, window, cx| {
                        let raw = v.editor.read(cx).value().to_string();
                        if !raw.trim().is_empty() {
                            let formatted = ssh_term_proto::tools::dev::sql(&raw, false, true);
                            v.editor.update(cx, |ed, cx| ed.set_value(formatted, window, cx));
                        }
                    })),
                )
                .child(
                    Self::toolbar_btn(
                        "dbv-open",
                        IconName::FolderOpen,
                        Some(t("db.open_sql").into()),
                        "",
                    )
                    .on_click(cx.listener(|v, _, _w, cx| v.open_sql(cx))),
                )
                .child(
                    Self::toolbar_btn(
                        "dbv-history",
                        IconName::Clock,
                        Some(t("db.history").into()),
                        "",
                    )
                    .on_click(cx.listener(|v, _, _w, cx| v.toggle_pop(Pop::History, cx))),
                )
                .child(
                    Self::toolbar_btn(
                        "dbv-saved",
                        IconName::Bookmark,
                        Some(t("db.saved").into()),
                        "",
                    )
                    .on_click(cx.listener(|v, _, _w, cx| v.toggle_pop(Pop::Saved, cx))),
                )
                .child(
                    Self::toolbar_btn(
                        "dbv-export",
                        IconName::ArrowDownToLine,
                        Some(t("db.export").into()),
                        "",
                    )
                    .on_click(cx.listener(|v, _, _w, cx| v.toggle_pop(Pop::Export, cx))),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.overlay0))
                        .whitespace_nowrap()
                        .child(t("db.run_hint")),
                );
        }
        match filter_row {
            Some(f) => div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .child(row)
                .child(f)
                .into_any_element(),
            None => row.into_any_element(),
        }
    }

    /// Delete Mode bar: multi-select batch delete controls + conditional WHERE DELETE preview.
    fn delete_bar(&self, window: &Window, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if !self.delete_mode {
            return None;
        }
        let th = cur();
        let sel_n = self.del_selected_count(cx);
        let has_pk = self.edit_block(cx).is_none();
        let has_applied_where = !self.applied_where.trim().is_empty();
        let counting = self.del_counting;

        let cond_focused = self.del_where_in.read(cx).has_selection_focus(window, cx);
        let cond_fs = ui::fs_body();
        let cond_lh = ui::lh(cond_fs);
        let cond_pad_top = ((ui::H_DEFAULT - 2. - cond_lh) * 0.5).floor();
        let cond_cth = gpui_component::Theme::global(cx);
        let cond_border = if cond_focused {
            c(th.error)
        } else {
            cond_cth.input
        };
        let cond_bg = cond_cth.input_background();

        let row1 = div()
            .px_3()
            .py(px(6.))
            .flex()
            .items_center()
            .gap(px(ui::SP_2))
            .child(ui::tag(t("db.del_mode"), c(th.error)))
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if sel_n > 0 { c(th.error) } else { c(th.subtext) })
                    .child(tf("db.del_selected_n", &[("n", &sel_n)])),
            )
            .when(has_pk, |d| {
                d.child(
                    ui::button("dbv-del-all", t("db.del_select_all"), 0)
                        .on_click(cx.listener(|v, _, _w, cx| v.del_select_all(cx))),
                )
                .child(
                    ui::button("dbv-del-inv", t("db.del_invert"), 0)
                        .on_click(cx.listener(|v, _, _w, cx| v.del_invert_selection(cx))),
                )
                .when(sel_n > 0, |d| {
                    d.child(
                        ui::button("dbv-del-clr", t("db.del_clear"), 0)
                            .on_click(cx.listener(|v, _, _w, cx| v.del_clear_selection(cx))),
                    )
                    .child(
                        ui::button("dbv-del-go", tf("db.del_exec_selected", &[("n", &sel_n)]), 2)
                            .on_click(cx.listener(|v, _, _w, cx| v.prepare_selected_delete(cx))),
                    )
                })
            })
            .when(!has_pk, |d| {
                d.child(
                    div()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.overlay1))
                        .child(t("db.del_select_no_pk")),
                )
            })
            .child(div().flex_1())
            .child(
                ui::button("dbv-del-exit", t("db.del_exit"), 0).on_click(cx.listener(
                    |v, _, _w, cx| v.request_exit_delete_mode(DeleteExitNext::StayData, cx),
                )),
            );

        let row2 = div()
            .px_3()
            .pb(px(6.))
            .flex()
            .items_center()
            .gap(px(ui::SP_2))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(ui::fs_small()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c(th.error))
                    .child(t("db.del_cond_label")),
            )
            .child(
                Self::bind_comp_keys(
                    div()
                        .flex_1()
                        .min_w(px(180.))
                        .h(px(ui::H_DEFAULT))
                        .rounded(px(ui::R_MD))
                        .bg(cond_bg)
                        .border_1()
                        .border_color(cond_border),
                    CompTarget::DelWhere,
                    cx,
                )
                .child(
                    div().size_full().overflow_hidden().child(
                        Editor::new(&self.del_where_in)
                            .appearance(false)
                            .w_full()
                            .mt(px(cond_pad_top - 8.))
                            .h(px(ui::H_DEFAULT + 12.))
                            .font_family(ui::mono_family())
                            .text_size(px(cond_fs)),
                    ),
                ),
            )
            .when(has_applied_where, |d| {
                d.child(
                    ui::button("dbv-del-use-where", t("db.del_use_filter"), 0).on_click(
                        cx.listener(|v, _, w, cx| {
                            let cur_w = v.applied_where.clone();
                            v.close_comp(cx);
                            v.comp_lens[CompTarget::DelWhere as usize] = cur_w.len();
                            v.del_where_in.update(cx, |e, cx| {
                                e.set_value(cur_w, w, cx);
                                e.focus(w, cx);
                            });
                            v.del_note = None;
                            cx.notify();
                        }),
                    ),
                )
            })
            .child(
                ui::button(
                    "dbv-del-preview",
                    if counting {
                        t("db.del_counting")
                    } else {
                        t("db.del_preview_btn")
                    },
                    2,
                )
                .on_click(cx.listener(|v, _, _w, cx| {
                    if !v.del_counting {
                        v.prepare_conditional_delete(cx);
                    }
                })),
            );

        let note = self.del_note.clone().map(|n| {
            ui::notice(ui::Notice::Error, n)
                .flex_shrink_0()
                .mx_3()
                .mb(px(6.))
        });
        Some(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .bg(c(th.error).opacity(0.05))
                .border_b_1()
                .border_color(c(th.error).opacity(0.28))
                .child(row1)
                .child(row2)
                .children(note),
        )
    }

    /// Cell editor and staging actions under the table toolbar (appears on demand when a cell is selected or edits are staged).
    fn edit_bar(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if self.delete_mode {
            return None;
        }
        let th = cur();
        let block = self.edit_block(cx);
        let pending = self.grid.read(cx).delegate().pending();
        if self.sel.is_none() && pending == 0 && self.edit_note.is_none() {
            return None;
        }
        let col_name = self.sel.and_then(|(_, col)| {
            self.grid
                .read(cx)
                .delegate()
                .cols
                .get(col)
                .map(|c| c.name.clone())
        });
        let mut row = ui::toolbar();
        row = row.child(
            div()
                .min_w(px(60.))
                .max_w(px(180.))
                .px_1()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .text_size(px(ui::fs_small()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c(th.overlay1))
                .child(col_name.unwrap_or_else(|| t("db.select_cell").to_string())),
        );
        if block.is_none() {
            row = row
                .child(
                    div()
                        .flex_1()
                        .min_w(px(120.))
                        .child(ui::text_field(&self.cell_in, false)),
                )
                .child(
                    ui::button("dbv-cell-set", t("db.cell_set"), 0).on_click(cx.listener(
                        |v, _, _w, cx| {
                            let s = v.cell_in.read(cx).value().to_string();
                            v.stage(Some(s), cx);
                        },
                    )),
                )
                .child(
                    ui::button("dbv-cell-null", "NULL", 3)
                        .on_click(cx.listener(|v, _, _w, cx| v.stage(None, cx))),
                )
                .child(div().w(px(6.)))
                .child(
                    Self::toolbar_btn(
                        "dbv-add-row",
                        IconName::Plus,
                        Some(t("db.add_row").into()),
                        "",
                    )
                    .on_click(cx.listener(|v, _, w, cx| v.add_row(w, cx))),
                )
                .child(
                    Self::toolbar_btn(
                        "dbv-del-row",
                        IconName::Minus,
                        Some(t("db.delete_row").into()),
                        "",
                    )
                    .on_click(cx.listener(|v, _, _w, cx| v.delete_row(cx))),
                );
        } else {
            row = row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.overlay0))
                    .child(block.unwrap_or_default()),
            );
        }
        if pending > 0 {
            row = row
                .child(
                    ui::button("dbv-rollback", t("db.rollback"), 0)
                        .on_click(cx.listener(|v, _, _w, cx| v.rollback(cx))),
                )
                .child(
                    ui::button("dbv-commit", tf("db.commit_n", &[("n", &pending)]), 1)
                        .on_click(cx.listener(|v, _, _w, cx| v.commit(cx))),
                );
        }
        let note = self.edit_note.clone().map(|n| {
            ui::notice(ui::Notice::Error, n)
                .flex_shrink_0()
                .my(px(ui::SP_1))
        });
        Some(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .child(row)
                .children(note),
        )
    }

    fn table_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let th = cur();
        let (rows_len, has_more, sort_info, sel_val) = {
            let d = self.grid.read(cx).delegate();
            let sort_info = d.sort.and_then(|(col, desc)| {
                d.cols
                    .get(col)
                    .map(|c| (c.name.clone(), if desc { "DESC" } else { "ASC" }))
            });
            let sel_val = self
                .sel
                .and_then(|(r, c)| d.shown(r, c).0);
            (d.rows.len(), d.more, sort_info, sel_val)
        };
        let summary = if !self.status.is_empty() {
            self.status.clone()
        } else {
            tf("db.loaded", &[("n", &rows_len), ("ms", &0)])
        };
        div()
            .h(px(ui::H_COMPACT + 6.))
            .px(px(ui::SP_3))
            .flex_shrink_0()
            .border_t_1()
            .border_color(crate::theme::divider())
            .flex()
            .items_center()
            .gap(px(ui::SP_2))
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(summary),
            )
            .when_some(sort_info, |d, (col, dir)| {
                d.child(
                    ui::chip(
                        "dbv-clear-sort",
                        format!("{} ×", tf("ux.db_sort_by", &[("col", &col), ("dir", &dir)])),
                        true,
                    )
                    .on_click(cx.listener(|v, _, _w, cx| {
                        v.grid.update(cx, |s, cx| {
                            s.delegate_mut().sort = None;
                            s.refresh(cx);
                        });
                        v.guarded(Next::Reload, cx);
                    })),
                )
            })
            .child(div().flex_1())
            .when_some(sel_val, |d, val_s| {
                d.child(
                    Self::toolbar_btn(
                        "dbv-copy-cell",
                        IconName::Copy,
                        Some(t("ux.db_copy_cell").into()),
                        "",
                    )
                    .on_click(cx.listener(move |v, _, _w, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(val_s.clone()));
                        v.flash_status(t("db.copied").into(), cx);
                    })),
                )
            })
            .when(has_more, |d| {
                d.child(
                    ui::button_sm(
                        "dbv-load-more",
                        if self.busy {
                            t("db.loading")
                        } else {
                            t("ux.db_load_more")
                        },
                        0,
                    )
                    .on_click(cx.listener(|v, _, _w, cx| {
                        if !v.busy {
                            v.load_page(false, cx);
                        }
                    })),
                )
            })
    }

    fn structure_search_bar(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !self.struct_search_open {
            return None;
        }
        let th = cur();
        let q = self.struct_search_query(cx);
        let matches = self.struct_matches(cx);
        let count_text = if q.is_empty() {
            String::new()
        } else if matches.is_empty() {
            "0 / 0".to_string()
        } else {
            let cur_ix = self.struct_search_cur.min(matches.len() - 1) + 1;
            format!("{cur_ix} / {}", matches.len())
        };
        let no_hit = !q.is_empty() && matches.is_empty();
        let filter_on = self.struct_search_filter;

        Some(
            div()
                .id("dbv-struct-searchbar")
                .px_3()
                .py(px(6.))
                .flex()
                .items_center()
                .gap(px(ui::SP_2))
                .bg(crate::theme::sub_bg())
                .border_b_1()
                .border_color(crate::theme::divider())
                .child(icon(IconName::Search, ui::IC_SM, c(th.overlay1)))
                .child(
                    div()
                        .w(px(240.))
                        .flex_shrink_0()
                        .child(ui::text_field(&self.struct_search_in, false)),
                )
                .when(!count_text.is_empty(), |d| {
                    d.child(
                        div()
                            .min_w(px(44.))
                            .font_family(ui::mono_family())
                            .text_size(px(ui::fs_small()))
                            .text_color(if no_hit { c(th.error) } else { c(th.subtext) })
                            .child(count_text),
                    )
                })
                .child(
                    ui::icon_button(
                        "dbv-ss-prev",
                        IconName::ChevronUp,
                        ui::IconBtn::Sm,
                        t("db.struct_search_prev"),
                    )
                    .on_click(cx.listener(|v, _, _, cx| v.step_struct_match(-1, cx))),
                )
                .child(
                    ui::icon_button(
                        "dbv-ss-next",
                        IconName::ChevronDown,
                        ui::IconBtn::Sm,
                        t("db.struct_search_next"),
                    )
                    .on_click(cx.listener(|v, _, _, cx| v.step_struct_match(1, cx))),
                )
                .child(
                    div()
                        .id("dbv-ss-filter")
                        .h(px(24.))
                        .px(px(8.))
                        .rounded(px(ui::R_MD))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .cursor_pointer()
                        .bg(if filter_on {
                            crate::theme::selected_bg()
                        } else {
                            gpui::transparent_black()
                        })
                        .border_1()
                        .border_color(if filter_on {
                            crate::theme::active_border()
                        } else {
                            crate::theme::divider()
                        })
                        .text_size(px(ui::fs_caption()))
                        .text_color(if filter_on {
                            c(th.accent)
                        } else {
                            c(th.subtext)
                        })
                        .when(filter_on, |d| d.font_weight(FontWeight::MEDIUM))
                        .hover(move |s| {
                            s.bg(if filter_on {
                                crate::theme::selected_bg()
                            } else {
                                crate::theme::hover_bg()
                            })
                            .text_color(if filter_on {
                                c(cur().accent)
                            } else {
                                c(cur().text)
                            })
                        })
                        .child(t("db.struct_search_filter"))
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.struct_search_filter = !v.struct_search_filter;
                            v.scroll_to_active_struct_match(cx);
                            cx.notify();
                        })),
                )
                .child(div().flex_1())
                .child(
                    ui::icon_button(
                        "dbv-ss-close",
                        IconName::X,
                        ui::IconBtn::Sm,
                        t("ui.close"),
                    )
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.close_struct_search(cx);
                    })),
                )
                .into_any_element(),
        )
    }

    fn structure_el(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let th = cur();
        let cols = match &self.table_cols {
            None => {
                return div()
                    .flex_1()
                    .p_3()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.overlay1))
                    .child(t("db.loading"))
                    .into_any_element()
            }
            Some(Err(e)) => {
                return ui::notice(ui::Notice::Error, e.clone())
                    .m(px(ui::SP_3))
                    .into_any_element()
            }
            Some(Ok(c)) => c,
        };
        let query = self.struct_search_query(cx);
        let matches = self.struct_matches(cx);
        let match_set: std::collections::HashSet<usize> = matches.iter().copied().collect();
        let active_row = (!matches.is_empty())
            .then(|| matches[self.struct_search_cur.min(matches.len() - 1)]);
        let filter_only = !query.is_empty() && self.struct_search_filter;

        let widths = [36., 200., 200., 60., 50., 180.];
        let cell = |w: f32, s: String, color: Hsla, highlight: bool, is_active: bool| {
            let mut d = div()
                .w(px(w))
                .flex_shrink_0()
                .px_2()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .font_family(ui::mono_family())
                .text_size(px(ui::fs_mono()))
                .text_color(color);
            if highlight && !query.is_empty() {
                d = d.child(highlighted_runs_el(&s, &query, color, is_active));
            } else {
                d = d.child(s);
            }
            d
        };
        let hcell = |w: f32, s: String| div().w(px(w)).flex_shrink_0().px_2().child(s);
        let mut list = div()
            .id("dbv-structure")
            .track_scroll(&self.struct_scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col();
        let head = [
            t("db.col_index"),
            t("db.col_name"),
            t("db.col_type"),
            t("db.col_nullable"),
            t("db.col_pk"),
            t("db.col_default"),
        ];
        let mut hr = ui::table_header();
        for (i, h) in head.iter().enumerate() {
            hr = hr.child(hcell(widths[i], h.to_string()));
        }
        hr = hr.child(div().flex_1().px_2().child(t("db.col_comment")));
        list = list.child(hr);
        let mut shown = 0usize;
        for (i, col) in cols.iter().enumerate() {
            let is_match = match_set.contains(&i);
            if filter_only && !is_match {
                continue;
            }
            shown += 1;
            let is_active = active_row == Some(i);
            let row_bg = if is_active {
                Some(crate::theme::selected_bg())
            } else if is_match {
                Some(c(th.warning).opacity(0.08))
            } else {
                None
            };
            let row_gid: SharedString = format!("dbv-srow-{i}").into();
            let copied = self
                .struct_copied
                .as_ref()
                .is_some_and(|(ri, nm)| *ri == i && nm == &col.name);
            let name_color = if is_active { c(th.accent) } else { c(th.text) };
            let mut name_text = div()
                .min_w_0()
                .flex_shrink(1.)
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .font_family(ui::mono_family())
                .text_size(px(ui::fs_mono()))
                .text_color(name_color);
            if !query.is_empty() {
                name_text =
                    name_text.child(highlighted_runs_el(&col.name, &query, name_color, is_active));
            } else {
                name_text = name_text.child(col.name.clone());
            }
            let copy_name = col.name.clone();
            let name_cell = div()
                .w(px(widths[1]))
                .flex_shrink_0()
                .px_2()
                .flex()
                .items_center()
                .gap_1()
                .child(name_text)
                .child(
                    ui::row_actions(row_gid.clone())
                        .when(copied, |d| d.visible())
                        .child(
                            ui::icon_button_state(
                                ("dbv-struct-cp", i),
                                if copied {
                                    IconName::Check
                                } else {
                                    IconName::Copy
                                },
                                ui::IconBtn::Sm,
                                if copied {
                                    t("db.copied")
                                } else {
                                    t("db.struct_copy_col")
                                },
                                copied,
                                false,
                            )
                            .on_click(cx.listener(move |v, _, _w, cx| {
                                cx.stop_propagation();
                                v.copy_struct_col_name(i, copy_name.clone(), cx);
                            })),
                        ),
                );
            list = list.child(
                div()
                    .group(row_gid)
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(crate::theme::divider())
                    .when_some(row_bg, |d, bg| d.bg(bg))
                    .when(!is_active, |d| {
                        d.hover(|s| s.bg(crate::theme::hover_bg()))
                    })
                    .child(cell(
                        widths[0],
                        (i + 1).to_string(),
                        if is_active { c(th.accent) } else { c(th.overlay0) },
                        false,
                        is_active,
                    ))
                    .child(name_cell)
                    .child(cell(
                        widths[2],
                        col.type_name.clone(),
                        c(th.ansi[6]),
                        true,
                        is_active,
                    ))
                    .child(cell(
                        widths[3],
                        match col.nullable {
                            Some(true) => "YES".into(),
                            Some(false) => "NO".into(),
                            None => String::new(),
                        },
                        c(th.subtext),
                        false,
                        is_active,
                    ))
                    .child(cell(
                        widths[4],
                        if col.primary {
                            "PK".into()
                        } else {
                            String::new()
                        },
                        c(th.warning),
                        false,
                        is_active,
                    ))
                    .child(cell(
                        widths[5],
                        col.default.clone().unwrap_or_default(),
                        c(th.subtext),
                        true,
                        is_active,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.overlay1))
                            .child(if !query.is_empty() {
                                highlighted_runs_el(
                                    &col.comment,
                                    &query,
                                    c(th.overlay1),
                                    is_active,
                                )
                            } else {
                                div().child(col.comment.clone()).into_any_element()
                            }),
                    ),
            );
        }
        if filter_only && shown == 0 {
            list = list.child(
                div()
                    .p_4()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.overlay1))
                    .child(t("db.struct_search_empty")),
            );
        }
        list.into_any_element()
    }

    fn design_el(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let th = cur();
        let Some(d) = &self.design else {
            return div().into_any_element();
        };
        let f = self
            .live
            .as_ref()
            .map(|l| l.driver.family())
            .unwrap_or(ssh_term_proto::assets::Family::Sqlite);
        let field = |i: &Entity<InputState>, w: f32| {
            div()
                .w(px(w))
                .flex_shrink_0()
                .child(ui::text_field(i, false))
        };
        let flex_field = |i: &Entity<InputState>| {
            div()
                .flex_1()
                .min_w(px(80.))
                .child(ui::text_field(i, false))
        };
        let check = |id: (&'static str, usize), on: bool, label: String| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_1()
                .px_1()
                .flex_shrink_0()
                .cursor_pointer()
                .text_size(px(ui::fs_small()))
                .text_color(c(th.subtext))
                .child(
                    div()
                        .size(px(14.))
                        .rounded(px(ui::R_SM))
                        .border_1()
                        .border_color(c(th.surface2))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(on, |d| {
                            d.bg(c(th.accent)).child(icon(
                                IconName::Check,
                                ui::IC_XS,
                                gpui::white(),
                            ))
                        }),
                )
                .child(label)
        };
        let drop_btn = |id: (&'static str, usize), dropped: bool| {
            div()
                .id(id)
                .px_2()
                .h(px(24.))
                .flex()
                .items_center()
                .rounded(px(ui::R_MD))
                .cursor_pointer()
                .flex_shrink_0()
                .text_size(px(ui::fs_small()))
                .text_color(if dropped { c(th.accent) } else { c(th.error) })
                .hover(|d| d.bg(crate::theme::hover_bg()))
                .child(if dropped {
                    t("db.undo_drop")
                } else {
                    t("db.drop")
                })
        };
        let section = |title: String| {
            div()
                .pt_3()
                .pb_1()
                .text_size(px(ui::fs_small()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c(th.overlay1))
                .child(title)
        };
        let row = |dropped: bool, new: bool| {
            div()
                .py_1()
                .flex()
                .items_center()
                .gap_1()
                .when(dropped, |d| d.opacity(0.45))
                .when(new, |d| d.bg(c(th.success).opacity(0.08)))
        };
        let mut list = div()
            .id("dbv-design")
            .track_scroll(&self.design_scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_3()
            .pb_3()
            .flex()
            .flex_col()
            .text_size(px(ui::fs_body()));
        if let Some(e) = &self.design_err {
            list = list.child(ui::notice(ui::Notice::Error, e.clone()).mt(px(ui::SP_2)));
        }
        if let Some(name) = &self.create_name {
            list = list.child(
                div()
                    .pt_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(72.))
                            .flex_shrink_0()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.subtext))
                            .child(t("db.ph_table")),
                    )
                    .child(div().w(px(240.)).child(ui::text_field(name, false))),
            );
        }
        if f == ssh_term_proto::assets::Family::Sqlite {
            list = list.child(
                div()
                    .pt_2()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.overlay0))
                    .child(t("db.design_sqlite_note")),
            );
        }
        let d_query = self.struct_search_query(cx);
        let d_matches = self.struct_matches(cx);
        let d_match_set: std::collections::HashSet<usize> = d_matches.iter().copied().collect();
        let d_active_row = (!d_matches.is_empty())
            .then(|| d_matches[self.struct_search_cur.min(d_matches.len() - 1)]);
        let d_filter_only = !d_query.is_empty() && self.struct_search_filter;

        list = list.child(section(t("db.design_cols").into()));
        for (i, col) in d.cols.iter().enumerate() {
            let is_match = d_match_set.contains(&i);
            if d_filter_only && !is_match {
                continue;
            }
            let is_active = d_active_row == Some(i);
            let locked = col.orig.as_ref().is_some_and(|o| o.generated());
            let mut r = row(col.dropped, col.orig.is_none())
                .when(is_active, |d| {
                    d.rounded(px(ui::R_MD))
                        .px_1()
                        .bg(crate::theme::selected_bg())
                })
                .when(!is_active && is_match, |d| {
                    d.rounded(px(ui::R_MD))
                        .px_1()
                        .bg(c(th.warning).opacity(0.10))
                })
                .child(field(&col.name, 150.));
            r = if locked {
                r.child(
                    div().w(px(150.)).px_2().text_color(c(th.overlay1)).child(
                        col.orig
                            .as_ref()
                            .map(|o| o.type_name.clone())
                            .unwrap_or_default(),
                    ),
                )
            } else {
                r.child(field(&col.ty, 150.))
            };
            r = r
                .child(
                    check(("dbv-dn", i), col.nullable, t("db.nullable").into()).on_click(
                        cx.listener(move |v, _, _w, cx| {
                            if let Some(c) = v.design.as_mut().and_then(|d| d.cols.get_mut(i)) {
                                c.nullable = !c.nullable;
                            }
                            cx.notify();
                        }),
                    ),
                )
                .child(field(&col.default, 150.))
                .child(flex_field(&col.comment))
                .child(drop_btn(("dbv-dd", i), col.dropped).on_click(cx.listener(
                    move |v, _, _w, cx| {
                        if let Some(d) = v.design.as_mut() {
                            if d.cols[i].orig.is_none() {
                                d.cols.remove(i);
                            } else {
                                d.cols[i].dropped = !d.cols[i].dropped;
                            }
                        }
                        cx.notify();
                    },
                )));
            list = list.child(r);
        }
        list = list.child(div().pt_1().child(
            ui::button("dbv-add-col", t("db.add_col"), 0).on_click(cx.listener(|v, _, w, cx| {
                let c = v.dcol(None, w, cx);
                if let Some(d) = v.design.as_mut() {
                    d.cols.push(c);
                }
                cx.notify();
            })),
        ));
        list = list.child(section(t("db.design_indexes").into()));
        for (i, ix) in d.idx.iter().enumerate() {
            list = list.child(
                row(ix.dropped, ix.orig.is_none())
                    .child(field(&ix.name, 180.))
                    .child(flex_field(&ix.cols))
                    .child(
                        check(("dbv-iu", i), ix.unique, t("db.unique").into()).on_click(
                            cx.listener(move |v, _, _w, cx| {
                                if let Some(x) = v.design.as_mut().and_then(|d| d.idx.get_mut(i)) {
                                    x.unique = !x.unique;
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(drop_btn(("dbv-id", i), ix.dropped).on_click(cx.listener(
                        move |v, _, _w, cx| {
                            if let Some(d) = v.design.as_mut() {
                                if d.idx[i].orig.is_none() {
                                    d.idx.remove(i);
                                } else {
                                    d.idx[i].dropped = !d.idx[i].dropped;
                                }
                            }
                            cx.notify();
                        },
                    ))),
            );
        }
        list = list.child(div().pt_1().child(
            ui::button("dbv-add-idx", t("db.add_index"), 0).on_click(cx.listener(|v, _, w, cx| {
                let x = Self::didx(None, w, cx);
                if let Some(d) = v.design.as_mut() {
                    d.idx.push(x);
                }
                cx.notify();
            })),
        ));
        list = list.child(section(t("db.design_fks").into()));
        for (i, k) in d.fks.iter().enumerate() {
            list = list.child(
                row(k.dropped, k.orig.is_none())
                    .child(field(&k.name, 140.))
                    .child(field(&k.cols, 130.))
                    .child(div().text_color(c(th.overlay0)).child("→"))
                    .child(field(&k.ref_table, 140.))
                    .child(field(&k.ref_cols, 120.))
                    .child(flex_field(&k.on_delete))
                    .child(flex_field(&k.on_update))
                    .child(drop_btn(("dbv-fd", i), k.dropped).on_click(cx.listener(
                        move |v, _, _w, cx| {
                            if let Some(d) = v.design.as_mut() {
                                if d.fks[i].orig.is_none() {
                                    d.fks.remove(i);
                                } else {
                                    d.fks[i].dropped = !d.fks[i].dropped;
                                }
                            }
                            cx.notify();
                        },
                    ))),
            );
        }
        list = list.child(div().pt_1().child(
            ui::button("dbv-add-fk", t("db.add_fk"), 0).on_click(cx.listener(|v, _, w, cx| {
                let x = Self::dfk(None, w, cx);
                if let Some(d) = v.design.as_mut() {
                    d.fks.push(x);
                }
                cx.notify();
            })),
        ));
        list = list.child(
            div()
                .pt_2()
                .text_size(px(ui::fs_small()))
                .text_color(c(th.overlay0))
                .child(tf(
                    "db.design_hint",
                    &[("actions", &alter::FK_ACTIONS.join(" / "))],
                )),
        );
        list.into_any_element()
    }

    fn ddl_el(&self) -> gpui::AnyElement {
        let th = cur();
        match &self.ddl {
            Some(Err(e)) => ui::notice(ui::Notice::Error, e.clone())
                .m(px(ui::SP_3))
                .into_any_element(),
            Some(Ok(s)) if s.is_empty() => div()
                .flex_1()
                .p_3()
                .text_size(px(ui::fs_small()))
                .text_color(c(th.overlay1))
                .child(t("db.loading"))
                .into_any_element(),
            _ => div()
                .flex_1()
                .min_h_0()
                .child(Editor::new(&self.ddl_ed).h_full().bordered(false))
                .into_any_element(),
        }
    }

    fn pop_el(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let p = self.pop?;
        let th = cur();
        let mut card = ui::popover()
            .absolute()
            .top(px(38.))
            .right(px(8.))
            .occlude()
            .p_1()
            .flex()
            .flex_col()
            .gap_1()
            .on_mouse_down_out(cx.listener(|v, _, _w, cx| {
                v.pop_closed = v.pop.take().map(|p| (p, Instant::now()));
                cx.notify();
            }));
        match p {
            Pop::Export => {
                for (i, (fmt, label)) in [
                    (export::Format::Csv, "CSV"),
                    (export::Format::Json, "JSON"),
                    (export::Format::Sql, "SQL INSERT"),
                ]
                .into_iter()
                .enumerate()
                {
                    card = card.child(
                        ui::menu_item(("dbv-exp", i), None, label, true, false)
                            .on_click(cx.listener(move |v, _, _w, cx| v.export(fmt, cx))),
                    );
                }
                card = card.child(
                    ui::menu_item("dbv-exp-md", Some(IconName::Copy), t("db.copy_markdown"), !self.grid.read(cx).delegate().cols.is_empty(), false)
                        .on_click(cx.listener(|v, _, _w, cx| v.copy_markdown(cx))),
                );
                card = card.child(
                    div()
                        .px_2()
                        .pb_1()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.overlay0))
                        .child(if self.table_mode() {
                            t("db.export_note_table")
                        } else {
                            t("db.export_note")
                        }),
                );
            }
            Pop::History => {
                card = card
                    .w(px(480.))
                    .max_h(px(420.))
                    .child(div().p_1().child(ui::search_field(&self.hist_in, false)));
                let q = self.hist_in.read(cx).value().to_lowercase();
                let mut list = div()
                    .id("dbv-hist")
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .max_h(px(360.));
                let mut n = 0;
                for (i, e) in self
                    .hist
                    .history
                    .iter()
                    .filter(|e| {
                        e.conn == self.target.conn
                            && (q.is_empty() || e.sql.to_lowercase().contains(&q))
                    })
                    .take(200)
                    .enumerate()
                {
                    n += 1;
                    let sql = e.sql.clone();
                    let when = chrono::DateTime::from_timestamp(e.at, 0)
                        .map(|d| {
                            d.with_timezone(&chrono::Local)
                                .format("%m-%d %H:%M")
                                .to_string()
                        })
                        .unwrap_or_default();
                    list = list.child(
                        div()
                            .id(("dbv-h", i))
                            .px_2()
                            .py_1()
                            .rounded(px(ui::R_MD))
                            .cursor_pointer()
                            .hover(|d| d.bg(crate::theme::menu_sel_bg()))
                            .on_click(
                                cx.listener(move |v, _, w, cx| v.load_sql(sql.clone(), w, cx)),
                            )
                            .child(
                                div()
                                    .font_family(ui::mono_family())
                                    .text_size(px(ui::fs_mono()))
                                    .text_color(if e.ok { c(th.text) } else { c(th.error) })
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(one_line(&e.sql)),
                            )
                            .child(
                                div()
                                    .text_size(px(ui::fs_caption()))
                                    .text_color(c(th.overlay0))
                                    .child(format!(
                                        "{when} · {} ms{}",
                                        e.ms,
                                        if e.database.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" · {}", e.database)
                                        }
                                    )),
                            ),
                    );
                }
                if n == 0 {
                    list = list.child(
                        div()
                            .p_3()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.overlay0))
                            .child(t("db.history_empty")),
                    );
                }
                card = card.child(list);
            }
            Pop::Saved => {
                card = card.w(px(480.)).max_h(px(420.)).child(
                    div()
                        .p_1()
                        .flex()
                        .gap_1()
                        .child(div().flex_1().child(ui::text_field(&self.save_in, false)))
                        .child(
                            ui::button("dbv-save-q", t("db.save_current"), 1)
                                .on_click(cx.listener(|v, _, w, cx| v.save_query(w, cx))),
                        ),
                );
                let mut list = div()
                    .id("dbv-saved-list")
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .max_h(px(360.));
                for (i, sq) in self.hist.saved.iter().enumerate() {
                    let (sql, name) = (sq.sql.clone(), sq.name.clone());
                    list = list.child(
                        div()
                            .id(("dbv-s", i))
                            .px_2()
                            .py_1()
                            .rounded(px(ui::R_MD))
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .hover(|d| d.bg(crate::theme::menu_sel_bg()))
                            .on_click(
                                cx.listener(move |v, _, w, cx| v.load_sql(sql.clone(), w, cx)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(px(ui::fs_body()))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(c(th.text))
                                            .child(sq.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .font_family(ui::mono_family())
                                            .text_size(px(ui::fs_small()))
                                            .text_color(c(th.overlay1))
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .child(one_line(&sq.sql)),
                                    ),
                            )
                            .child(
                                div()
                                    .id(("dbv-s-del", i))
                                    .px_1()
                                    .rounded(px(ui::R_SM))
                                    .text_size(px(ui::fs_small()))
                                    .text_color(c(th.overlay0))
                                    .hover(|d| d.text_color(c(cur().error)))
                                    .on_click(cx.listener(move |v, _, _w, cx| {
                                        cx.stop_propagation();
                                        v.delete_saved(&name, cx);
                                    }))
                                    .child("×"),
                            ),
                    );
                }
                if self.hist.saved.is_empty() {
                    list = list.child(
                        div()
                            .p_3()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.overlay0))
                            .child(t("db.saved_empty")),
                    );
                }
                card = card.child(list);
            }
        }
        Some(card)
    }

    /// Status for the window status bar: rows loaded / elapsed, server version, tunnel host.
    pub fn status_line(&self) -> String {
        let mut parts: Vec<String> = vec![];
        if self.busy {
            parts.push("…".into());
        }
        if !self.status.is_empty() {
            parts.push(self.status.to_string());
        }
        if let Some(l) = &self.live {
            if !l.version.is_empty() {
                parts.push(l.version.chars().take(40).collect());
            }
            if let Some(via) = &l.via {
                parts.push(tf("db.via_host", &[("host", via)]).to_string());
            }
        }
        parts.join(" · ")
    }

    fn result_tabs(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if self.results.is_empty() {
            return None;
        }
        let th = cur();
        let mut row = div()
            .h(px(28.))
            .px_2()
            .flex()
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .border_b_1()
            .border_color(crate::theme::divider())
            .id("dbv-rtabs")
            .overflow_x_scroll();
        for (i, rs) in self.results.iter().enumerate() {
            let active = i == self.result_ix;
            let loc = (!self.locs_stale)
                .then(|| self.result_locs.get(i).and_then(|x| x.as_ref()))
                .flatten();
            let label = match (&rs.error, rs.returns_rows) {
                (Some(_), _) => match loc {
                    Some(l) => tf(
                        "db.result_err_line",
                        &[("n", &(i + 1)), ("line", &l.line_range.0)],
                    ),
                    None => tf("db.result_err", &[("n", &(i + 1))]),
                },
                (None, true) => tf(
                    "db.result_rows",
                    &[("n", &(i + 1)), ("rows", &rs.rows.len())],
                ),
                (None, false) => tf(
                    "db.result_affected",
                    &[("n", &(i + 1)), ("rows", &rs.affected)],
                ),
            };
            let err_tip = rs.error.is_some().then(|| {
                let code = &rs.sql[split::first_code_offset(&rs.sql)..];
                let preview = one_line(if code.is_empty() { &rs.sql } else { code });
                match (loc, preview.is_empty()) {
                    (Some(l), false) => format!("L{} · {preview}", l.line_range.0),
                    (Some(l), true) => format!("L{}", l.line_range.0),
                    (None, false) => preview,
                    (None, true) => rs.error.clone().unwrap_or_default(),
                }
            });
            row = row.child(
                div()
                    .id(("dbv-rt", i))
                    .h(px(22.))
                    .px_2()
                    .rounded(px(ui::R_MD))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(ui::fs_small()))
                    .flex_shrink_0()
                    .bg(if active {
                        crate::theme::selected_bg()
                    } else {
                        gpui::transparent_black()
                    })
                    .text_color(if rs.error.is_some() {
                        c(th.error)
                    } else if active {
                        c(th.text)
                    } else {
                        c(th.overlay1)
                    })
                    .hover(|d| d.bg(crate::theme::hover_bg()))
                    .when_some(err_tip, |d, tip| d.tooltip(ui::tip(tip)))
                    .on_click(cx.listener(move |v, _, _w, cx| {
                        v.result_ix = i;
                        v.show_result(cx);
                        cx.notify();
                    }))
                    .child(label),
            );
        }
        let has_table = self
            .results
            .get(self.result_ix)
            .is_some_and(|rs| rs.error.is_none() && rs.returns_rows && !rs.columns.is_empty());
        row = row.child(div().flex_1());
        if has_table {
            row = row.child(
                div()
                    .id("dbv-copy-md")
                    .h(px(22.))
                    .px_2()
                    .rounded(px(ui::R_MD))
                    .flex()
                    .items_center()
                    .gap_1()
                    .cursor_pointer()
                    .text_size(px(ui::fs_small()))
                    .flex_shrink_0()
                    .text_color(c(th.overlay1))
                    .hover(|d| d.bg(crate::theme::hover_bg()))
                    .on_click(cx.listener(|v, _, _w, cx| v.copy_markdown(cx)))
                    .child(icon(IconName::Copy, ui::IC_XS, c(th.overlay1)))
                    .child(t("db.copy_markdown")),
            );
        }
        row = row.child(
            div()
                .id("dbv-rclear")
                .h(px(22.))
                .px_2()
                .rounded(px(ui::R_MD))
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .text_size(px(ui::fs_small()))
                .flex_shrink_0()
                .text_color(c(th.overlay1))
                .hover(|d| d.bg(crate::theme::hover_bg()))
                .on_click(cx.listener(|v, _, _w, cx| {
                    v.results.clear();
                    v.result_locs.clear();
                    v.locs_stale = false;
                    v.result_ix = 0;
                    v.error = None;
                    v.clear_editor_diagnostics(cx);
                    v.show_result(cx);
                    if !v.editor_h_manual {
                        v.animate_editor_h(EDITOR_RATIO, cx);
                    }
                    cx.notify();
                }))
                .child(icon(IconName::Delete, ui::IC_XS, c(th.overlay1)))
                .child(t("db.clear_results")),
        );
        Some(row)
    }

    fn result_body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let th = cur();
        let msg = |s: String, err: bool| {
            div()
                .flex_1()
                .p_3()
                .text_size(px(ui::fs_small()))
                .text_color(if err { c(th.error) } else { c(th.subtext) })
                .child(s)
                .into_any_element()
        };
        if let Some(e) = &self.conn_err {
            return msg(e.clone(), true);
        }
        match self.results.get(self.result_ix) {
            Some(rs) if rs.error.is_some() => {
                let err_text = rs.error.clone().unwrap_or_default();
                let ix = self.result_ix;
                let loc = (!self.locs_stale)
                    .then(|| self.result_locs.get(ix).and_then(|x| x.as_ref()))
                    .flatten()
                    .cloned();
                let sql_text = rs.sql.clone();
                let has_sql = !sql_text.trim().is_empty();
                let stmt_no = loc.as_ref().map(|l| l.stmt_no).unwrap_or(ix + 1);
                let where_label = if has_sql || loc.is_some() {
                    Some(match loc.as_ref() {
                        Some(l) if l.line_range.0 == l.line_range.1 => tf(
                            "db.err_stmt_at_line",
                            &[("n", &stmt_no), ("line", &l.line_range.0)],
                        ),
                        Some(l) => tf(
                            "db.err_stmt_at_lines",
                            &[
                                ("n", &stmt_no),
                                ("start", &l.line_range.0),
                                ("end", &l.line_range.1),
                            ],
                        ),
                        None => tf("db.err_stmt_only", &[("n", &stmt_no)]),
                    })
                } else {
                    None
                };
                let sql_for_copy = sql_text.clone();
                div()
                    .id("dbv-err-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when(where_label.is_some() || has_sql || loc.is_some(), |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .flex_wrap()
                                .child(icon(IconName::CircleAlert, ui::IC_SM, c(th.error)))
                                .when_some(where_label, |d, lbl| {
                                    d.child(
                                        div()
                                            .text_size(px(ui::fs_small()))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(c(th.text))
                                            .child(lbl),
                                    )
                                })
                                .child(div().flex_1())
                                .when_some(loc, |d, _| {
                                    d.child(
                                        div()
                                            .id("dbv-err-locate")
                                            .h(px(22.))
                                            .px_2()
                                            .rounded(px(ui::R_MD))
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .cursor_pointer()
                                            .text_size(px(ui::fs_small()))
                                            .text_color(c(th.accent))
                                            .bg(c(th.accent).opacity(0.12))
                                            .hover(|d| d.bg(c(th.accent).opacity(0.20)))
                                            .on_click(cx.listener(move |v, _, window, cx| {
                                                v.locate_result_sql(ix, window, cx);
                                            }))
                                            .child(icon(
                                                IconName::ChevronUp,
                                                ui::IC_XS,
                                                c(th.accent),
                                            ))
                                            .child(t("db.locate_sql")),
                                    )
                                })
                                .when(has_sql, |d| {
                                    d.child(
                                        div()
                                            .id("dbv-err-copy-sql")
                                            .h(px(22.))
                                            .px_2()
                                            .rounded(px(ui::R_MD))
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .cursor_pointer()
                                            .text_size(px(ui::fs_small()))
                                            .text_color(c(th.overlay1))
                                            .hover(|d| d.bg(crate::theme::hover_bg()))
                                            .on_click(cx.listener(move |v, _, _w, cx| {
                                                cx.write_to_clipboard(
                                                    gpui::ClipboardItem::new_string(
                                                        sql_for_copy.clone(),
                                                    ),
                                                );
                                                v.flash_status(t("db.copied").into(), cx);
                                            }))
                                            .child(icon(IconName::Copy, ui::IC_XS, c(th.overlay1)))
                                            .child(t("db.copy_sql")),
                                    )
                                }),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.error))
                            .whitespace_normal()
                            .child(err_text),
                    )
                    .when(has_sql, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .text_color(c(th.overlay1))
                                        .child(t("db.err_sql_label")),
                                )
                                .child(
                                    div()
                                        .id("dbv-err-sql")
                                        .w_full()
                                        .max_h(px(220.))
                                        .overflow_y_scroll()
                                        .p_2()
                                        .rounded(px(ui::R_MD))
                                        .bg(crate::theme::sub_bg())
                                        .border_1()
                                        .border_color(crate::theme::divider())
                                        .font_family(ui::mono_family())
                                        .text_size(px(ui::fs_mono()))
                                        .text_color(c(th.text))
                                        .whitespace_normal()
                                        .child(sql_text),
                                ),
                        )
                    })
                    .into_any_element()
            }
            Some(rs) if !rs.returns_rows => msg(
                tf(
                    "db.affected_ms",
                    &[("n", &rs.affected), ("ms", &rs.elapsed.as_millis())],
                ),
                false,
            ),
            Some(rs) => {
                let note = rs.truncated.then(|| {
                    div()
                        .px_3()
                        .py_1()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.warning))
                        .child(tf("db.truncated", &[("n", &db::MAX_ROWS)]))
                });
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .children(note)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .child(DataTable::new(&self.grid).stripe(true).bordered(false)),
                    )
                    .into_any_element()
            }
            None => match &self.error {
                Some(e) => msg(e.clone(), true),
                None => msg(t("db.query_hint").into(), false),
            },
        }
    }

    fn dismiss_ask(&mut self, cx: &mut Context<Self>) {
        match self.ask.take() {
            Some(Ask::Discard(next)) => self.keep_staged(next, cx),
            Some(Ask::ExitDelete {
                after: DeleteExitNext::Next(next),
                ..
            }) => self.keep_staged(next, cx),
            _ => {}
        }
        cx.notify();
    }

    fn confirm_el(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let ask = self.ask.as_ref()?;
        let th = cur();
        let (msg, preview, ok_label) = match ask {
            Ask::Discard(_) => (
                tf("db.confirm_discard", &[("n", &self.pending(cx))]),
                String::new(),
                t("db.discard").to_string(),
            ),
            Ask::Alter(v) => {
                let mysql = self
                    .live
                    .as_ref()
                    .is_some_and(|l| l.driver.family() == ssh_term_proto::assets::Family::Mysql);
                let mut m = tf("db.confirm_alter", &[("n", &v.len())]);
                if mysql {
                    m.push('\n');
                    m.push_str(&t("db.alter_mysql_note"));
                }
                (m, v.join(";\n") + ";", t("db.apply").to_string())
            }
            Ask::Run { stmt, .. } => (
                (if self.production {
                    t("db.confirm_prod")
                } else {
                    t("db.confirm_danger")
                })
                .to_string(),
                stmt.clone(),
                t("db.confirm_run").to_string(),
            ),
            Ask::Commit(v) => (
                if self.grid.read(cx).delegate().deleted.is_empty() {
                    tf("db.confirm_commit", &[("n", &v.len())])
                } else {
                    tf(
                        "db.confirm_commit_del",
                        &[("n", &v.len()), ("d", &self.grid.read(cx).delegate().deleted.len())],
                    )
                },
                v.join(";\n"),
                t("db.commit").to_string(),
            ),
            Ask::Import { stmts, rows, file } => (
                tf(
                    "db.confirm_import",
                    &[
                        ("n", rows),
                        ("file", file),
                        ("table", &self.target.table.clone().unwrap_or_default()),
                    ],
                ),
                stmts.first().cloned().unwrap_or_default(),
                t("db.import").to_string(),
            ),
            Ask::DeleteConfirm {
                stmts,
                affected,
                by_condition,
            } => {
                let mut m = if *by_condition {
                    match affected {
                        Some(0) => t("db.del_confirm_cond_zero").to_string(),
                        Some(n) => tf("db.del_confirm_cond", &[("n", n)]),
                        None => t("db.del_confirm_cond_unknown").to_string(),
                    }
                } else {
                    tf(
                        "db.del_confirm_selected",
                        &[
                            ("n", &affected.unwrap_or(stmts.len() as u64)),
                            ("s", &stmts.len()),
                        ],
                    )
                };
                if self.production {
                    m = format!("{}{m}", t("db.del_confirm_prod_prefix"));
                }
                (m, stmts.join(";\n") + ";", t("db.del_confirm_exec").to_string())
            }
            Ask::ExitDelete {
                selected, has_cond, ..
            } => {
                let m = match (*selected > 0, *has_cond) {
                    (true, true) => tf("db.del_exit_confirm_both", &[("n", selected)]),
                    (true, false) => tf("db.del_exit_confirm_sel", &[("n", selected)]),
                    _ => t("db.del_exit_confirm_cond").to_string(),
                };
                (m, String::new(), t("db.del_exit_ok").to_string())
            }
        };
        let preview: String = preview
            .chars()
            .take(if matches!(ask, Ask::Alter(_)) {
                20000
            } else {
                1200
            })
            .collect();
        let show_pre = !preview.is_empty();
        Some(ui::modal(
            ui::card(520.)
                .child(ui::dialog_header(
                    Some(IconName::TriangleAlert),
                    c(cur().warning),
                    t("db.confirm_title"),
                    None,
                    None,
                ))
                .child(
                    ui::dialog_body("dbv-cf-body")
                        .child(
                            div()
                                .text_size(px(ui::fs_body()))
                                .text_color(c(th.subtext))
                                .child(msg),
                        )
                        .when(show_pre, |d| {
                            d.child(
                                div()
                                    .id("dbv-cf-pre")
                                    .max_h(px(320.))
                                    .overflow_y_scroll()
                                    .p_2()
                                    .rounded(px(ui::R_MD))
                                    .bg(crate::theme::sub_bg())
                                    .font_family(ui::mono_family())
                                    .text_size(px(ui::fs_mono()))
                                    .text_color(c(th.text))
                                    .whitespace_normal()
                                    .child(preview),
                            )
                        }),
                )
                .child(ui::dialog_footer(
                    None,
                    vec![
                        ui::button("dbv-cf-no", t("ui.cancel"), 0)
                            .on_click(cx.listener(|v, _, _w, cx| v.dismiss_ask(cx)))
                            .into_any_element(),
                        ui::button("dbv-cf-yes", ok_label, 2)
                            .on_click(cx.listener(|v, _, w, cx| match v.ask.take() {
                                Some(Ask::Run {
                                    sql, base_offset, ..
                                }) => v.execute(sql, base_offset, cx),
                                Some(Ask::Commit(stmts)) | Some(Ask::Import { stmts, .. }) => {
                                    v.apply(stmts, cx)
                                }
                                Some(Ask::DeleteConfirm {
                                    stmts,
                                    by_condition,
                                    ..
                                }) => {
                                    if by_condition {
                                        v.close_comp(cx);
                                        v.comp_lens[CompTarget::DelWhere as usize] = 0;
                                        v.del_where_in.update(cx, |e, cx| e.set_value("", w, cx));
                                    }
                                    v.apply(stmts, cx);
                                }
                                Some(Ask::Alter(stmts)) => v.apply_alter(stmts, cx),
                                Some(Ask::Discard(next)) => {
                                    v.grid.update(cx, |s, _| s.delegate_mut().clear_staged());
                                    v.run_next(next, cx);
                                }
                                Some(Ask::ExitDelete { after, .. }) => {
                                    v.close_comp(cx);
                                    v.comp_lens[CompTarget::DelWhere as usize] = 0;
                                    v.del_where_in.update(cx, |e, cx| e.set_value("", w, cx));
                                    v.exit_delete_mode_now(cx);
                                    v.finish_delete_exit_next(after, cx);
                                }
                                None => {}
                            }))
                            .into_any_element(),
                    ],
                )),
        ))
    }
}

fn home_dir() -> std::path::PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(Into::into)
        .unwrap_or_else(|| ".".into())
}

fn one_line(sql: &str) -> String {
    let s: String = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > 160 {
        format!("{}…", s.chars().take(160).collect::<String>())
    } else {
        s
    }
}

/// Name, read-only flag and production flag of a saved connection.
pub fn conn_meta(id: &str) -> (String, bool, bool) {
    let s = crate::config::get();
    match s.db.iter().find(|d| d.id == id) {
        Some(d) => (
            d.name.clone(),
            d.read_only,
            ssh_term_proto::assets::db_is_production(d, &s.groups, &s.tags.production),
        ),
        None => (t("db.missing_conn").into(), true, false),
    }
}

impl DbView {
    pub fn ai_label(&self) -> String {
        format!("{} · {}", self.conn_name, self.target.database)
    }
    /// Assistant context: schema of the current database (truncated); `deep` adds EXPLAIN of the
    /// editor's SQL, indexes of the tables it names and slow-query statistics. Read-only.
    pub fn ai_context(
        &self,
        deep: bool,
        cx: &gpui::App,
    ) -> Option<tokio::task::JoinHandle<String>> {
        let live = self.live.clone()?;
        let (db, schema) = (self.target.database.clone(), self.target.schema.clone());
        let sql = if self.table_mode() {
            self.target
                .table
                .clone()
                .map(|t| format!("SELECT * FROM {t}"))
                .unwrap_or_default()
        } else {
            self.editor.read(cx).value().to_string()
        };
        let head = format!(
            "Engine: {:?} {}\nConnection: {} (database {db}{}){}{}\n",
            live.driver.kind(),
            live.version,
            self.conn_name,
            schema
                .as_ref()
                .map(|s| format!(", schema {s}"))
                .unwrap_or_default(),
            if self.production { ", PRODUCTION" } else { "" },
            if self.read_only { ", read-only" } else { "" }
        );
        Some(self.rt.spawn(async move {
            use ssh_term_proto::assets::Family;
            let mut out = head;
            let tables = live.driver.tables(&db, schema.as_deref()).await.unwrap_or_default();
            out.push_str(&format!("Tables ({}):\n", tables.len()));
            let mut schema_txt = String::new();
            for (i, tb) in tables.iter().enumerate() {
                if i < 40 {
                    let cols = live.driver.columns(&db, schema.as_deref(), &tb.name).await.unwrap_or_default();
                    let cs: Vec<String> = cols.iter().map(|c| format!("{} {}{}", c.name, c.type_name, if c.primary { " PK" } else { "" })).collect();
                    schema_txt.push_str(&format!("{}({})\n", tb.name, cs.join(", ")));
                } else { schema_txt.push_str(&format!("{}\n", tb.name)); }
                if schema_txt.len() > 12_000 { break; }
            }
            out.push_str(&crate::ai_ctx::cap(schema_txt, 12_000));
            if deep {
                let sql = sql.trim().trim_end_matches(';').to_string();
                let fam = live.driver.family();
                if !sql.is_empty() {
                    out.push_str(&format!("\nCurrent SQL:\n{sql}\n"));
                    let explain = match fam { Family::Sqlite => Some(format!("EXPLAIN QUERY PLAN {sql}")), Family::Mysql | Family::Postgres | Family::Clickhouse | Family::Duckdb | Family::Dameng => Some(format!("EXPLAIN {sql}")), _ => None };
                    if let Some(e) = explain {
                        match live.driver.execute(&db, &e, true).await { Ok(rs) => { for r in rs.iter().filter(|r| r.returns_rows) { out.push_str(&format!("EXPLAIN:\n{}\n", crate::ai_ctx::table_text(r, 60))); } } Err(err) => out.push_str(&format!("EXPLAIN failed: {err:#}\n")) }
                    }
                    let low = sql.to_lowercase();
                    for tb in tables.iter().filter(|t| low.contains(&t.name.to_lowercase())).take(6) {
                        if let Ok(ix) = live.driver.indexes(&db, schema.as_deref(), &tb.name).await {
                            let l: Vec<String> = ix.iter().map(|i| format!("{}{}({})", i.name, if i.unique { " UNIQUE" } else { "" }, i.columns.join(", "))).collect();
                            out.push_str(&format!("Indexes of {}: {}\n", tb.name, if l.is_empty() { "none".into() } else { l.join("; ") }));
                        }
                    }
                }
                let slow = match fam {
                    Family::Mysql => Some("SELECT DIGEST_TEXT, COUNT_STAR, ROUND(AVG_TIMER_WAIT/1000000000, 2) AS avg_ms, SUM_ROWS_EXAMINED FROM performance_schema.events_statements_summary_by_digest WHERE DIGEST_TEXT IS NOT NULL ORDER BY SUM_TIMER_WAIT DESC LIMIT 10"),
                    Family::Postgres => Some("SELECT query, calls, round(mean_exec_time::numeric, 2) AS mean_ms, rows FROM pg_stat_statements ORDER BY total_exec_time DESC LIMIT 10"),
                    _ => None,
                };
                if let Some(q) = slow {
                    match live.driver.execute(&db, q, true).await {
                        Ok(rs) => { for r in rs.iter().filter(|r| r.returns_rows) { out.push_str(&format!("Slow queries:\n{}\n", crate::ai_ctx::cap(crate::ai_ctx::table_text(r, 10), 4000))); } }
                        Err(e) => out.push_str(&format!("Slow-query statistics unavailable: {}\n", format!("{e:#}").lines().next().unwrap_or_default())),
                    }
                }
            }
            out
        }))
    }

    /// Snippet insert from the snippets tool window: at the SQL editor's cursor.
    pub fn insert_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_string();
        self.close_comp(cx);
        self.comp_inserting = true;
        self.editor.update(cx, |e, cx| {
            e.insert(text, window, cx);
            e.focus(window, cx);
        });
        self.comp_inserting = false;
        self.comp_lens[CompTarget::Sql as usize] = self.editor.read(cx).value().len();
        cx.notify();
    }
}

impl Render for DbView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(s) = self.pending_ddl.take() {
            self.ddl_ed.update(cx, |e, cx| e.set_value(s, window, cx));
        }
        if let Some(s) = self.pending_sql.take() {
            self.close_comp(cx);
            self.edit_seq = self.edit_seq.wrapping_add(1);
            if !self.result_locs.is_empty() {
                self.locs_stale = true;
            }
            self.comp_lens[CompTarget::Sql as usize] = s.len();
            self.editor.update(cx, |e, cx| {
                e.set_value(s, window, cx);
                e.focus(window, cx);
            });
        }
        if let Some(src) = self.design_src.take() {
            self.build_design(src, window, cx);
        }
        let th = cur();
        let mut root = div()
            .id("db-view")
            .capture_key_down(cx.listener(|v, e: &gpui::KeyDownEvent, w, cx| {
                if is_db_find_shortcut(&e.keystroke) && v.handle_find_shortcut(w, cx) {
                    w.prevent_default();
                    cx.stop_propagation();
                    return;
                }
                if e.keystroke.key != "escape" {
                    return;
                }
                if v.ask.is_some() {
                    v.dismiss_ask(cx);
                    cx.stop_propagation();
                } else if v.comp_menu.is_some() {
                    v.close_comp(cx);
                    cx.stop_propagation();
                } else if v.pop.take().is_some() {
                    cx.notify();
                    cx.stop_propagation();
                } else if v.close_struct_search(cx) {
                    cx.stop_propagation();
                } else if v.delete_mode {
                    v.request_exit_delete_mode(DeleteExitNext::StayData, cx);
                    cx.stop_propagation();
                }
            }))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .text_color(c(th.text));
        root = root.child(self.header(window, cx));
        if self.table_mode() || self.creating {
            let body: gpui::AnyElement = match self.sub {
                Sub::Structure if self.design.is_some() => div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .children(self.structure_search_bar(cx))
                    .child(self.design_el(cx))
                    .into_any_element(),
                Sub::Structure => div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .children(self.structure_search_bar(cx))
                    .when_some(self.design_err.clone(), |d, e| {
                        d.child(ui::notice(ui::Notice::Error, e).mt(px(ui::SP_2)))
                    })
                    .child(self.structure_el(cx))
                    .into_any_element(),
                Sub::Ddl => self.ddl_el(),
                Sub::Data => match (&self.conn_err, &self.error) {
                    (Some(e), _) | (None, Some(e)) => ui::notice(ui::Notice::Error, e.clone())
                        .m(px(ui::SP_3))
                        .into_any_element(),
                    _ if self.live.is_none() => div()
                        .flex_1()
                        .p_3()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.overlay1))
                        .child(t("db.connecting"))
                        .into_any_element(),
                    _ => div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .children(self.delete_bar(window, cx))
                        .children(self.edit_bar(cx))
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .child(DataTable::new(&self.grid).stripe(true).bordered(false)),
                        )
                        .child(self.table_footer(cx))
                        .into_any_element(),
                },
            };
            root = root.child(body);
        } else {
            let h = self.editor_h;
            let card = |_d: gpui::Div| crate::card_layout::sub_card();
            let editor = Self::bind_comp_keys(
                card(div())
                    .flex_basis(px(0.))
                    .flex_grow(h)
                    .min_h(px(SPLIT_MIN_PX))
                    .flex_shrink_0()
                    .text_size(px(crate::font_size())),
                CompTarget::Sql,
                cx,
            )
            .capture_key_down(cx.listener(|v, e: &gpui::KeyDownEvent, _w, cx| {
                    let k = &e.keystroke;
                    if k.key == "enter" && (k.modifiers.control || k.modifiers.platform) {
                        v.run_sql(k.modifiers.shift, cx);
                        cx.stop_propagation();
                    }
                    if k.key == "s"
                        && (k.modifiers.control || k.modifiers.platform)
                        && !k.modifiers.shift
                        && v.save_file(cx)
                    {
                        cx.stop_propagation();
                    }
                }))
                .child(
                    div()
                        .relative()
                        .size_full()
                        .overflow_hidden()
                        .child(Editor::new(&self.editor).h_full().bordered(false))
                        .children(self.run_marks(cx)),
                );
            let handle = div()
                .id("dbv-split")
                .h(px(crate::card_layout::CARD_PAD))
                .w_full()
                .flex_shrink_0()
                .cursor_row_resize()
                .rounded(px(ui::R_SM))
                .flex()
                .items_center()
                .justify_center()
                .hover(|d| d.bg(c(cur().accent).opacity(0.28)))
                .child(
                    div()
                        .w(px(28.))
                        .h(px(2.))
                        .rounded_full()
                        .bg(crate::theme::divider()),
                )
                .on_drag(EditorResize, |d: &EditorResize, _, _, cx| {
                    cx.new(|_| d.clone())
                })
                .on_click(cx.listener(|v, ev: &gpui::ClickEvent, _w, cx| {
                    if ev.click_count() >= 2 {
                        v.editor_h_manual = false;
                        v.animate_editor_h(EDITOR_RATIO, cx);
                    }
                }));
            let body = div()
                .id("dbv-qbody")
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .pt(px(crate::card_layout::CARD_PAD))
                .on_drag_move(
                    cx.listener(|v, ev: &gpui::DragMoveEvent<EditorResize>, _w, cx| {
                        // area below the top padding, minus the 6px handle
                        let pad = crate::card_layout::CARD_PAD;
                        let total = f32::from(ev.bounds.size.height) - 2. * pad;
                        let r = split_ratio(
                            f32::from(ev.event.position.y - ev.bounds.top()) - pad,
                            total,
                        );
                        v.editor_anim = None;
                        v.editor_h_manual = true;
                        if (r - v.editor_h).abs() >= 0.002 {
                            v.editor_h = r;
                            cx.notify();
                        }
                    }),
                )
                .child(editor)
                .child(handle)
                .child(
                    card(div())
                        .flex_basis(px(0.))
                        .flex_grow(1. - h)
                        .min_h(px(SPLIT_MIN_PX))
                        .flex()
                        .flex_col()
                        .children(self.result_tabs(cx))
                        .child(self.result_body(cx)),
                );
            root = root.child(body);
        }
        root.children(self.pop_el(cx)).children(self.confirm_el(cx))
            .children(self.add_el(cx))
            .children(self.comp_popup_el(cx))
    }
}

pub(crate) fn is_db_find_shortcut(k: &gpui::Keystroke) -> bool {
    k.key.eq_ignore_ascii_case("f")
        && !k.modifiers.alt
        && !k.modifiers.shift
        && ((cfg!(target_os = "macos") && k.modifiers.platform && !k.modifiers.control)
            || (!cfg!(target_os = "macos") && k.modifiers.control && !k.modifiers.platform))
}

/// Split `text` into `(segment, is_match)` runs using Unicode-safe case-insensitive matching.
fn split_highlight_runs(text: &str, query: &str) -> Vec<(String, bool)> {
    let q_chars: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if q_chars.is_empty() || text.is_empty() {
        return vec![(text.to_string(), false)];
    }
    let orig: Vec<char> = text.chars().collect();
    // Map each lowercase char back to its originating index in `orig`.
    let mut lower: Vec<char> = Vec::with_capacity(orig.len());
    let mut origin_ix: Vec<usize> = Vec::with_capacity(orig.len());
    for (i, &ch) in orig.iter().enumerate() {
        for lc in ch.to_lowercase() {
            lower.push(lc);
            origin_ix.push(i);
        }
    }
    let mut matched = vec![false; orig.len()];
    let qlen = q_chars.len();
    let mut pos = 0;
    while pos + qlen <= lower.len() {
        if lower[pos..pos + qlen] == q_chars[..] {
            let s = origin_ix[pos];
            let e = origin_ix[pos + qlen - 1];
            for flag in &mut matched[s..=e] {
                *flag = true;
            }
            pos += qlen;
        } else {
            pos += 1;
        }
    }
    let mut runs: Vec<(String, bool)> = Vec::new();
    for (ch, hit) in orig.into_iter().zip(matched) {
        if let Some((last_s, last_hit)) = runs.last_mut() {
            if *last_hit == hit {
                last_s.push(ch);
                continue;
            }
        }
        runs.push((ch.to_string(), hit));
    }
    runs
}

/// Indices of structure columns whose name, type, default, or comment contains `query` (case-insensitive).
fn structure_match_indices(rows: &[(&str, &str, &str, &str)], query: &str) -> Vec<usize> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let q_low = q.to_lowercase();
    rows.iter()
        .enumerate()
        .filter_map(|(i, (name, ty, def, comment))| {
            let hit = name.to_lowercase().contains(&q_low)
                || ty.to_lowercase().contains(&q_low)
                || def.to_lowercase().contains(&q_low)
                || comment.to_lowercase().contains(&q_low);
            hit.then_some(i)
        })
        .collect()
}

fn step_match_index(cur: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    let len_i = len as isize;
    let cur_i = (cur % len) as isize;
    (((cur_i + delta) % len_i + len_i) % len_i) as usize
}

fn highlighted_runs_el(text: &str, query: &str, base_color: Hsla, is_active: bool) -> gpui::AnyElement {
    let th = cur();
    let runs = split_highlight_runs(text, query);
    let mut row = div().flex().items_center().min_w_0();
    for (seg, hit) in runs {
        if hit {
            row = row.child(
                div()
                    .px(px(2.))
                    .rounded(px(3.))
                    .bg(c(th.warning).opacity(if is_active { 0.42 } else { 0.22 }))
                    .text_color(c(th.text))
                    .when(is_active, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .child(seg),
            );
        } else {
            row = row.child(div().text_color(base_color).child(seg));
        }
    }
    row.into_any_element()
}

#[cfg(test)]
mod split_tests {
    use super::*;
    #[test]
    fn split_ratio_rules() {
        assert_eq!(split_ratio(300., 600.), 0.5);
        assert_eq!(split_ratio(0., 600.), 0.1);
        assert_eq!(split_ratio(600., 600.), 0.9);
        assert_eq!(split_ratio(50., 100.), EDITOR_RATIO);
    }

    #[test]
    fn structure_search_matches_and_highlights_fields() {
        let rows = [
            ("id", "bigint", "", "主键"),
            ("created_at", "timestamp", "CURRENT_TIMESTAMP", "创建时间"),
            ("user_name", "varchar(64)", "", "用户名称"),
            ("updated_at", "timestamp", "", "更新时间"),
        ];
        assert_eq!(structure_match_indices(&rows, "AT"), vec![1, 3]);
        assert_eq!(structure_match_indices(&rows, "用户"), vec![2]);
        assert_eq!(structure_match_indices(&rows, "varchar"), vec![2]);
        assert_eq!(structure_match_indices(&rows, "current_"), vec![1]);
        assert!(structure_match_indices(&rows, "   ").is_empty());

        assert_eq!(
            split_highlight_runs("created_at", "AT"),
            vec![
                ("cre".into(), false),
                ("at".into(), true),
                ("ed_".into(), false),
                ("at".into(), true),
            ]
        );
        assert_eq!(
            split_highlight_runs("用户名称_ID", "名称"),
            vec![
                ("用户".into(), false),
                ("名称".into(), true),
                ("_ID".into(), false),
            ]
        );

        assert_eq!(step_match_index(0, 3, 1), 1);
        assert_eq!(step_match_index(2, 3, 1), 0);
        assert_eq!(step_match_index(0, 3, -1), 2);
    }

    #[test]
    fn exec_plan_and_alignment_track_lines_and_skip_leading_comments() {
        let editor = "SELECT 1;\nSELECT 2;\n\n-- 流程知会通知\nMERGE INTO t\nUSING DUAL\nON (1=1);\nSELECT 4;";
        // Run whole script
        let plan = build_exec_plan(editor, editor, 0);
        assert_eq!(plan.len(), 4);
        assert_eq!(plan[2].1.stmt_no, 3);
        assert_eq!(plan[2].1.stmt_total, 4);
        assert_eq!(plan[2].1.line_range, (5, 7));
        assert_eq!(&editor[plan[2].1.diag_range.clone()], "MERGE INTO t");

        // Stop on 3rd statement with error
        let sets = vec![
            ResultSet {
                sql: plan[0].0.clone(),
                ..Default::default()
            },
            ResultSet {
                sql: plan[1].0.clone(),
                ..Default::default()
            },
            ResultSet {
                sql: plan[2].0.clone(),
                error: Some("DM error -6169".into()),
                ..Default::default()
            },
        ];
        let locs = align_result_locs(&sets, &plan);
        assert_eq!(locs.len(), 3);
        assert_eq!(locs[2].as_ref().unwrap().line_range, (5, 7));

        // Selection offset run (only statement 3 & 4)
        let sel_start = editor.find("-- 流程知会通知").unwrap();
        let sel_sql = &editor[sel_start..];
        let sel_plan = build_exec_plan(editor, sel_sql, sel_start);
        assert_eq!(sel_plan.len(), 2);
        assert_eq!(sel_plan[0].1.stmt_no, 1);
        assert_eq!(sel_plan[0].1.line_range, (5, 7));
        assert_eq!(sel_plan[1].1.line_range, (8, 8));
    }
}
