//! Connection tree of the database tool window: connections and databases / schemas are
//! opened and closed explicitly (nothing connects on its own), an open database shows its
//! object groups per engine (lazy, counted, filterable), plus saved queries and a backup entry.
use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    anchored, deferred, div, prelude::*, px, AnyElement, ClickEvent, Context, MouseButton,
    MouseDownEvent, Pixels, Point, SharedString, Window,
};
use gpui_component::input::{InputEvent, InputState};
use ssh_term_proto::assets::{DbConn, DbKind, Family};
use ssh_term_proto::db::{
    alter, dialect,
    objtree::{self, Group},
    saved,
};
use ssh_term_proto::i18n::{t, tf};

use crate::db_ui::{key_parts, EncodingPick, Kids, LiveState, NewDatabase, SEP};
use crate::db_view::{Intent, Target};
use crate::theme::{c, cur};
use crate::ui::{self, icon, IconName};
use crate::Root;

/// Separates a node key from an object-group id.
const GSEP: char = '\u{1e}';
/// 树每级缩进（行左内边距 + 层级 × INDENT）。
fn indent(depth: usize) -> Pixels {
    px(ui::ROW_PX + depth as f32 * ui::INDENT)
}

/// 树的一行：共用列表行（悬停淡底、选中淡强调底），正文字号与行高取 token。
pub fn row(id: SharedString, depth: usize, selected: bool) -> gpui::Stateful<gpui::Div> {
    ui::list_row(id, depth, selected)
        .flex_shrink_0()
        .text_size(px(ui::fs_body()))
        .line_height(px(ui::lh(ui::fs_body())))
}
/// 展开箭头槽位：固定 INDENT 宽，叶子行用空槽位对齐。
pub fn chev(open: bool, show: bool) -> gpui::Div {
    div().w(px(ui::INDENT)).flex_shrink_0().when(show, |d| {
        d.child(icon(
            if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            },
            ui::IC_XS,
            c(cur().overlay1),
        ))
    })
}
fn label(s: impl Into<SharedString>, col: gpui::Hsla) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .whitespace_nowrap()
        .overflow_hidden()
        .text_ellipsis()
        .text_color(col)
        .child(s.into())
}

/// 搜索命中的字节区间。大小写不敏感；个别字符折叠后长度会变，那时整段都算命中。
fn match_ranges(text: &str, q: &str) -> Vec<std::ops::Range<usize>> {
    let q: String = q.trim().chars().flat_map(|c| c.to_lowercase()).collect();
    if q.is_empty() {
        return vec![];
    }
    let lower = text.to_lowercase();
    if !lower.contains(&q) {
        return vec![];
    }
    if lower.len() != text.len() {
        return vec![0..text.len()];
    }
    let (lb, qb) = (lower.as_bytes(), q.as_bytes());
    let mut out = vec![];
    let mut i = 0;
    while i + qb.len() <= lb.len() {
        if text.is_char_boundary(i)
            && text.is_char_boundary(i + qb.len())
            && &lb[i..i + qb.len()] == qb
        {
            out.push(i..i + qb.len());
            i += qb.len();
            continue;
        }
        i += 1;
        while i < text.len() && !text.is_char_boundary(i) {
            i += 1;
        }
    }
    out
}

/// 行标题：查询非空时把命中的片段用强调色底标出来。
fn hl_label(text: &str, q: &str, col: gpui::Hsla) -> gpui::Div {
    let ranges = match_ranges(text, q);
    let d = div()
        .flex_1()
        .min_w_0()
        .whitespace_nowrap()
        .overflow_hidden()
        .text_ellipsis()
        .text_size(px(ui::fs_body()))
        .line_height(px(ui::lh(ui::fs_body())))
        .text_color(col);
    if ranges.is_empty() {
        return d.child(text.to_string());
    }
    let hl: Vec<(std::ops::Range<usize>, gpui::HighlightStyle)> = ranges
        .into_iter()
        .map(|r| {
            (
                r,
                gpui::HighlightStyle {
                    color: Some(c(cur().base)),
                    background_color: Some(c(cur().accent)),
                    font_weight: Some(gpui::FontWeight::SEMIBOLD),
                    ..Default::default()
                },
            )
        })
        .collect();
    d.child(gpui::StyledText::new(SharedString::from(text.to_string())).with_highlights(hl))
}

/// 侧栏搜索能对上的已打开表：当前标签里的表，以及树里已经加载出来的表。
struct TableHit {
    name: String,
    gk: String,
}
/// 树中的说明行（加载中、无对象等）：次要字号 + 次文本色。
fn note_row(s: &str, depth: usize) -> gpui::Div {
    div()
        .min_h(px(ui::H_COMPACT))
        .pl(indent(depth) + px(ui::INDENT))
        .flex()
        .items_center()
        .text_size(px(ui::fs_small()))
        .text_color(c(cur().subtext))
        .child(s.to_string())
}
fn err_row(s: &str, depth: usize) -> gpui::Div {
    div()
        .pl(indent(depth) + px(ui::INDENT))
        .pr_2()
        .py_1()
        .text_size(px(ui::fs_small()))
        .text_color(c(cur().error))
        .child(s.chars().take(300).collect::<String>())
}

pub fn group_key(node: &str, g: Group) -> String {
    format!("{node}{GSEP}{}", g.id())
}
/// (node key, group) of a group key.
pub fn split_group(k: &str) -> Option<(&str, Group)> {
    let (n, g) = k.split_once(GSEP)?;
    Some((n, Group::from_id(g)?))
}

pub fn group_icon(g: Group) -> IconName {
    match g {
        Group::Tables | Group::Collections => IconName::Table,
        Group::Views => IconName::Eye,
        Group::MatViews => IconName::Layers,
        Group::Functions => IconName::SquareFunction,
        Group::Procedures => IconName::Workflow,
        Group::Events => IconName::CalendarClock,
        Group::Triggers => IconName::Zap,
        Group::Sequences => IconName::ListOrdered,
        Group::Synonyms => IconName::Link,
        Group::Dictionaries => IconName::BookOpen,
        Group::GridFs => IconName::Boxes,
        Group::Indexes => IconName::KeyRound,
        Group::Queries => IconName::FileCode,
        Group::Backups => IconName::Archive,
    }
}

/// Saved-query directory for a node key (connection / database / schema).
pub fn saved_dir(node: &str) -> PathBuf {
    let (id, db, schema) = key_parts(node);
    let scope: Vec<&str> = db.iter().chain(schema.iter()).map(String::as_str).collect();
    saved::dir(&saved::root(), &id, &scope)
}

impl Root {
    fn db_kind(id: &str) -> Option<DbKind> {
        Self::db_conn(id).map(|c| c.kind)
    }

    /// A schema node: an explicit schema key, or the first level of an engine whose root is 模式.
    fn db_schema_node(key: &str) -> bool {
        let (id, db, schema) = key_parts(key);
        schema.is_some() || (db.is_some() && Self::db_kind(&id).is_some_and(|k| k.schema_root()))
    }

    /// Does `node` (a database or schema key) carry object groups directly?
    fn holds_groups(node: &str) -> bool {
        let (id, db, schema) = key_parts(node);
        let Some(k) = Self::db_kind(&id) else {
            return false;
        };
        db.is_some() && (schema.is_some() || !k.has_schemas())
    }

    /// Fetch databases of a connection or schemas of a database.
    pub(crate) fn db_load_kids(&mut self, key: &str, cx: &mut Context<Self>) {
        let (id, db, _) = key_parts(key);
        if let Some(m) = self.db_mongo(&id) {
            self.dbp.kids.insert(key.into(), Kids::Loading);
            let key = key.to_string();
            let h = self.rt.spawn(async move { m.databases().await });
            cx.spawn(async move |this, cx| {
                let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
                let _ = this.update(cx, |this, cx| {
                    this.dbp.kids.insert(
                        key,
                        match r {
                            Ok(v) => Kids::Ready(v),
                            Err(e) => Kids::Failed(format!("{e:#}")),
                        },
                    );
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
            return;
        }
        let Some(live) = self.db_ready(&id) else {
            return;
        };
        if matches!(self.dbp.kids.get(key), Some(Kids::Loading)) {
            return;
        }
        self.dbp.kids.insert(key.into(), Kids::Loading);
        let key = key.to_string();
        let h = self.rt.spawn(async move {
            let q = async move {
                match db {
                    None => live.driver.databases().await,
                    Some(db) => live.driver.schemas(&db).await,
                }
            };
            match tokio::time::timeout(Duration::from_secs(30), q).await {
                Ok(r) => r,
                Err(_) => Err(anyhow::anyhow!(t("db.catalog_timeout"))),
            }
        });
        cx.spawn(async move |this, cx| {
            let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.dbp.kids.insert(
                    key,
                    match r {
                        Ok(v) => Kids::Ready(v),
                        Err(e) => Kids::Failed(format!("{e:#}")),
                    },
                );
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Replace one group's members and the table remarks that belong to it.
    fn db_store_members(&mut self, gk: &str, names: Vec<String>, notes: Vec<(String, String)>) {
        let pre = format!("{gk}\u{1d}");
        self.dbp.notes.retain(|k, _| !k.starts_with(&pre));
        for (name, note) in notes {
            self.dbp.notes.insert(format!("{pre}{name}"), note);
        }
        self.dbp.members.insert(gk.into(), Kids::Ready(names));
    }

    /// Load the catalog members of one object group.
    fn db_load_group(&mut self, gk: &str, cx: &mut Context<Self>) {
        let Some((node, g)) = split_group(gk) else {
            return;
        };
        if !g.from_catalog() {
            return;
        }
        let (id, db, schema) = key_parts(node);
        if let Some(m) = self.db_mongo(&id) {
            let Some(db) = db else { return };
            self.dbp.members.insert(gk.into(), Kids::Loading);
            let gk = gk.to_string();
            let h = self
                .rt
                .spawn(async move { m.tree_group(&db, g.id()).await });
            cx.spawn(async move |this, cx| {
                let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
                let _ = this.update(cx, |this, cx| {
                    this.dbp.members.insert(
                        gk,
                        match r {
                            Ok(v) => Kids::Ready(v),
                            Err(e) => Kids::Failed(format!("{e:#}")),
                        },
                    );
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(live) = self.db_ready(&id) else {
            return;
        };
        let db = db.unwrap_or_default();
        let Some(sql) = objtree::list_sql(live.driver.family(), g, &db, schema.as_deref()) else {
            self.dbp.members.insert(gk.into(), Kids::Ready(vec![]));
            return;
        };
        self.dbp.members.insert(gk.into(), Kids::Loading);
        let gk = gk.to_string();
        let h = self.rt.spawn(async move {
            let rs = live.driver.execute(&db, &sql, true).await?;
            let rows = rs.first().map(|r| r.rows.clone()).unwrap_or_default();
            Ok::<_, anyhow::Error>(objtree::names_and_notes(&rows))
        });
        cx.spawn(async move |this, cx| {
            let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok((names, notes)) => this.db_store_members(&gk, names, notes),
                    Err(e) => {
                        this.dbp.members.insert(gk, Kids::Failed(format!("{e:#}")));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Open a connection (connects; the databases load when it is ready).
    pub(crate) fn db_open_conn(&mut self, id: &str, cx: &mut Context<Self>) {
        if matches!(self.dbp.live.get(id), Some(LiveState::Failed(_))) {
            self.dbp.live.remove(id);
        }
        self.dbp.open.insert(id.into());
        if self.db_up(id) {
            if !self.dbp.kids.contains_key(id) {
                self.db_load_kids(id, cx);
            }
        } else {
            self.db_connect_force(id, cx);
        }
        cx.notify();
    }

    /// Open a database / schema: marks it open, expands it and loads its schemas or object groups.
    pub(crate) fn db_open_node(&mut self, key: &str, cx: &mut Context<Self>) {
        self.dbp.opened.insert(key.into());
        self.dbp.open.insert(key.into());
        let (id, ..) = key_parts(key);
        let Some(k) = Self::db_kind(&id) else { return };
        if Self::holds_groups(key) {
            for g in objtree::groups(k) {
                let gk = group_key(key, *g);
                if !self.dbp.members.contains_key(&gk) {
                    self.db_load_group(&gk, cx);
                }
            }
        } else if !self.dbp.kids.contains_key(key) {
            self.db_load_kids(key, cx);
        }
        cx.notify();
    }

    /// Close a database / schema: drops everything loaded below it and collapses it.
    pub(crate) fn db_close_node(&mut self, key: &str, cx: &mut Context<Self>) {
        let pre = format!("{key}{SEP}");
        let gpre = format!("{key}{GSEP}");
        let under = |k: &str| k == key || k.starts_with(&pre) || k.starts_with(&gpre);
        self.dbp.opened.retain(|k| !under(k));
        self.dbp.open.retain(|k| !under(k));
        self.dbp.members.retain(|k, _| !under(k));
        self.dbp.notes.retain(|k, _| !under(k));
        self.dbp
            .kids
            .retain(|k, _| !(k.starts_with(&pre) || (k == key && key_parts(key).1.is_some())));
        cx.notify();
    }

    fn db_toggle_expand(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.dbp.open.remove(key) {
            self.dbp.open.insert(key.into());
            if split_group(key).is_some() {
                if !self.dbp.members.contains_key(key) {
                    self.db_load_group(key, cx);
                }
            } else if !matches!(self.dbp.kids.get(key), Some(Kids::Ready(_))) {
                self.db_load_kids(key, cx);
            }
        }
        cx.notify();
    }

    /// Refresh a node or group.
    pub(crate) fn db_refresh(&mut self, key: &str, cx: &mut Context<Self>) {
        if split_group(key).is_some() {
            self.dbp.members.remove(key);
            self.dbp.open.insert(key.into());
            self.db_load_group(key, cx);
            cx.notify();
            return;
        }
        let (id, db, _) = key_parts(key);
        if db.is_none() {
            if !self.db_up(&id) {
                self.db_open_conn(&id, cx);
                return;
            }
            self.dbp.kids.remove(key);
            self.db_load_kids(key, cx);
            return;
        }
        let was = self.dbp.opened.contains(key);
        self.db_close_node(key, cx);
        if was {
            self.db_open_node(key, cx);
        }
    }

    fn table_target(gk: &str, name: &str) -> Target {
        let (node, _) = split_group(gk).unwrap_or((gk, Group::Tables));
        let (id, db, schema) = key_parts(node);
        Target {
            conn: id,
            database: db.unwrap_or_default(),
            schema,
            table: Some(name.to_string()),
        }
    }

    fn db_open_object(
        &mut self,
        gk: &str,
        name: &str,
        intent: Option<Intent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((node, g)) = split_group(gk) {
            let (id, db, _) = key_parts(node);
            if Self::db_kind(&id) == Some(DbKind::Mongodb) {
                let coll = if g == Group::GridFs {
                    format!("{name}.files")
                } else {
                    name.to_string()
                };
                let p = self.mongo_pane(
                    &id,
                    (db.unwrap_or_default(), coll, String::new(), String::new()),
                    window,
                    cx,
                );
                self.push_pane(p, window, cx);
                return;
            }
        }
        let target = Self::table_target(gk, name);
        self.open_db_tab(target.clone(), String::new(), window, cx);
        if let Some(i) = intent {
            if let Some(v) = self
                .db_views(cx)
                .into_iter()
                .find(|v| v.read(cx).target == target)
            {
                v.update(cx, |v, cx| v.intent(i, cx));
            }
        }
    }

    /// Query tab pre-filled with a statement for an object (view definition, …).
    fn db_query_with(
        &mut self,
        node: &str,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (id, db, schema) = key_parts(node);
        self.open_db_tab(
            Target {
                conn: id,
                database: db.unwrap_or_default(),
                schema,
                table: None,
            },
            sql,
            window,
            cx,
        );
    }

    /// Reload open data tabs of this table after its contents changed.
    fn db_reload_table_views(&mut self, gk: &str, name: &str, cx: &mut Context<Self>) {
        let Some((node, _)) = split_group(gk) else {
            return;
        };
        let (id, db, schema) = key_parts(node);
        for v in self.db_views(cx) {
            v.update(cx, |v, cx| {
                let t = &v.target;
                if t.conn == id
                    && Some(&t.database) == db.as_ref()
                    && t.schema.as_deref().filter(|s| !s.is_empty())
                        == schema.as_deref().filter(|s| !s.is_empty())
                    && t.table.as_deref() == Some(name)
                {
                    v.load_page(true, cx);
                }
            });
        }
    }

    fn db_truncate(&mut self, gk: &str, name: &str, cx: &mut Context<Self>) {
        self.db_run_table_stmt(gk, name, false, cx);
    }

    fn db_drop_table(&mut self, gk: &str, name: &str, cx: &mut Context<Self>) {
        self.db_run_table_stmt(gk, name, true, cx);
    }

    fn db_run_table_stmt(&mut self, gk: &str, name: &str, drop: bool, cx: &mut Context<Self>) {
        let gk = gk.to_string();
        let Some((node, _)) = split_group(&gk) else {
            return;
        };
        let (id, db, schema) = key_parts(node);
        let (Some(live), Some(conn)) = (self.db_ready(&id), Self::db_conn(&id)) else {
            return;
        };
        let f = live.driver.family();
        let db = db.unwrap_or_default();
        let q = dialect::qualified(f, &db, schema.as_deref(), name);
        let sql = if drop {
            objtree::drop_sql(&q)
        } else {
            objtree::truncate_sql(f, &q)
        };
        let (log, cname, name) = (self.exec_log.clone(), conn.name.clone(), name.to_string());
        let h = self.rt.spawn(async move {
            live.driver
                .execute(&db, &sql, conn.read_only)
                .await
                .map(|_| sql)
        });
        cx.spawn(async move |this, cx| {
            let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |this, cx| match r {
                Ok(sql) => {
                    crate::activity::log_push(&log, &cname, &sql, true, String::new());
                    if drop {
                        this.toast(tf("dbt.dropped", &[("name", &name)]), cx);
                        this.db_refresh(&gk, cx);
                    } else {
                        this.toast(tf("dbt.truncated", &[("name", &name)]), cx);
                        this.db_reload_table_views(&gk, &name, cx);
                    }
                }
                Err(e) => this.toast(tf("dbt.failed", &[("e", &format!("{e:#}"))]), cx),
            });
        })
        .detach();
    }

    // ---- saved queries

    fn saved_ext(id: &str) -> &'static str {
        if Self::db_kind(id) == Some(DbKind::Mongodb) {
            "txt"
        } else {
            "sql"
        }
    }

    /// Open a saved query in a query tab (bound to its file for Ctrl+S).
    fn db_open_saved(
        &mut self,
        node: &str,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (id, db, schema) = key_parts(node);
        if Self::db_kind(&id) == Some(DbKind::Mongodb) {
            self.open_mongo_tab(&id, window, cx);
            return;
        }
        let dir = saved_dir(node);
        let text = saved::read(&dir, name).unwrap_or_default();
        let file = saved::path(&dir, name, "sql");
        let db = db
            .or_else(|| {
                Self::db_conn(&id)
                    .map(|c| c.database)
                    .filter(|d| !d.is_empty())
            })
            .unwrap_or_default();
        let target = Target {
            conn: id,
            database: db,
            schema,
            table: None,
        };
        self.open_db_tab(target, text, window, cx);
        if let Some(v) = self.db_views(cx).into_iter().last() {
            v.update(cx, |v, _| {
                v.saved_file = Some(file);
                v.title = name.to_string();
            });
        }
    }

    fn mysql_writable(id: &str) -> bool {
        Self::db_conn(id).is_some_and(|c| c.kind.family() == Family::Mysql && !c.read_only)
    }

    /// Open an empty table designer. CREATE TABLE runs when the user applies it.
    fn db_new_table(&mut self, node: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (id, db, schema) = key_parts(node);
        let target = Target {
            conn: id,
            database: db.unwrap_or_default(),
            schema,
            table: None,
        };
        let gk = group_key(node, Group::Tables);
        self.open_db_tab(target, String::new(), window, cx);
        if let Some(v) = self
            .tabs
            .get(self.active)
            .and_then(|t| t.focused.read(cx).db.clone())
        {
            v.update(cx, |v, cx| v.begin_create(gk, window, cx));
        }
    }

    fn db_new_database(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let version = self
            .db_ready(id)
            .map(|l| l.version.clone())
            .unwrap_or_default();
        let (charset, collation) = alter::default_database_encoding(&version);
        let st = cx.new(|cx| InputState::new(window, cx).placeholder(t("dbt.db_name")));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t("dbt.encoding_search")));
        self._subs.push(cx.subscribe_in(
            &st,
            window,
            |this, _, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.submit_new_database(cx);
                }
            },
        ));
        self._subs.push(cx.subscribe_in(
            &search,
            window,
            |this, _, ev: &InputEvent, _w, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.accept_encoding_search(cx);
                }
            },
        ));
        st.update(cx, |s, cx| s.focus(window, cx));
        let conn = id.to_string();
        self.dbp.new_db = Some(NewDatabase {
            conn: conn.clone(),
            version,
            name: st,
            search,
            charset: charset.to_string(),
            collation: collation.to_string(),
            charsets: Vec::new(),
            loading: true,
            dirty: false,
            pick: None,
            error: None,
        });
        cx.notify();
        self.load_charset_catalog(&conn, cx);
    }

    fn load_charset_catalog(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(live) = self.db_ready(id) else {
            self.finish_charset_load(id, Err(anyhow::anyhow!(t("db.not_connected"))), cx);
            return;
        };
        let id_owned = id.to_string();
        let h = self.rt.spawn(async move {
            live.driver
                .execute(
                    "",
                    "SELECT c.CHARACTER_SET_NAME, c.DEFAULT_COLLATE_NAME, k.COLLATION_NAME \
                     FROM information_schema.CHARACTER_SETS c \
                     JOIN information_schema.COLLATIONS k \
                       ON k.CHARACTER_SET_NAME = c.CHARACTER_SET_NAME \
                     ORDER BY c.CHARACTER_SET_NAME, k.COLLATION_NAME",
                    true,
                )
                .await
        });
        cx.spawn(async move |this, cx| {
            let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.finish_charset_load(&id_owned, r, cx);
            });
        })
        .detach();
    }

    fn finish_charset_load(
        &mut self,
        id: &str,
        r: anyhow::Result<Vec<ssh_term_proto::db::ResultSet>>,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.dbp.new_db.as_ref() else {
            return;
        };
        if form.conn != id {
            return;
        }
        let version = form.version.clone();
        let dirty = form.dirty;
        let (catalog, err) = match r {
            Ok(sets) => {
                let failed = sets.iter().find_map(|s| s.error.clone());
                let rows = sets
                    .first()
                    .map(|s| {
                        s.rows
                            .iter()
                            .map(|row| {
                                let cell = |i| row.get(i).cloned().flatten().unwrap_or_default();
                                (cell(0), cell(1), cell(2))
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let catalog = alter::charset_catalog(&rows);
                if let Some(e) = failed {
                    (alter::builtin_charsets(&version), Some(e))
                } else if catalog.is_empty() {
                    (
                        alter::builtin_charsets(&version),
                        Some(t("dbt.charset_rejected").into()),
                    )
                } else {
                    (catalog, None)
                }
            }
            Err(e) => (
                alter::builtin_charsets(&version),
                Some(format!("{e:#}")),
            ),
        };
        let Some(form) = self.dbp.new_db.as_mut() else {
            return;
        };
        if let Some(e) = err {
            form.error = Some(tf("dbt.charset_fallback", &[("e", &e)]));
        }
        let keep = dirty
            && catalog.iter().any(|c| {
                c.name == form.charset && c.collations.iter().any(|col| col == &form.collation)
            });
        if !keep {
            if let Some((charset, collation)) = alter::preferred_encoding(&catalog) {
                form.charset = charset;
                form.collation = collation;
            }
        }
        form.charsets = catalog;
        form.loading = false;
        cx.notify();
    }

    fn toggle_encoding_pick(
        &mut self,
        which: EncodingPick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.dbp.new_db.as_mut() else {
            return;
        };
        if form.loading {
            return;
        }
        form.pick = if form.pick == Some(which) {
            None
        } else {
            Some(which)
        };
        let open = form.pick == Some(which);
        let search = form.search.clone();
        if open {
            search.update(cx, |s, cx| {
                s.set_value("", window, cx);
                s.focus(window, cx);
            });
        }
        cx.notify();
    }

    fn accept_encoding_search(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.dbp.new_db.as_ref() else {
            return;
        };
        let Some(which) = form.pick else {
            return;
        };
        let q = form.search.read(cx).value().trim().to_lowercase();
        let options: Vec<String> = match which {
            EncodingPick::Charset => form.charsets.iter().map(|c| c.name.clone()).collect(),
            EncodingPick::Collation => form
                .charsets
                .iter()
                .find(|c| c.name == form.charset)
                .map(|c| c.collations.clone())
                .unwrap_or_default(),
        };
        let Some(hit) = options.into_iter().find(|name| {
            q.is_empty() || name.to_lowercase().contains(&q)
        }) else {
            return;
        };
        self.pick_encoding(which, hit, cx);
    }

    fn pick_encoding(&mut self, which: EncodingPick, value: String, cx: &mut Context<Self>) {
        let Some(form) = self.dbp.new_db.as_mut() else {
            return;
        };
        match which {
            EncodingPick::Charset => {
                let Some(cs) = form.charsets.iter().find(|c| c.name == value) else {
                    return;
                };
                let collation = if cs.collations.iter().any(|c| c == &cs.default_collation) {
                    cs.default_collation.clone()
                } else {
                    cs.collations.first().cloned().unwrap_or_default()
                };
                form.charset = cs.name.clone();
                form.collation = collation;
            }
            EncodingPick::Collation => {
                let ok = form.charsets.iter().any(|c| {
                    c.name == form.charset && c.collations.iter().any(|col| col == &value)
                });
                if !ok {
                    return;
                }
                form.collation = value;
            }
        }
        form.dirty = true;
        form.pick = None;
        form.error = None;
        cx.notify();
    }

    fn submit_new_database(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.dbp.new_db.as_ref() else {
            return;
        };
        let name = form.name.read(cx).value().trim().to_string();
        let (conn, charset, collation, loading, pair_ok) = (
            form.conn.clone(),
            form.charset.clone(),
            form.collation.clone(),
            form.loading,
            form.charsets.iter().any(|c| {
                c.name == form.charset && c.collations.iter().any(|col| col == &form.collation)
            }),
        );
        if loading {
            return;
        }
        if name.is_empty() {
            self.dbp.new_db.as_mut().unwrap().error = Some(t("dbt.name_required").into());
            cx.notify();
            return;
        }
        if !pair_ok {
            self.dbp.new_db.as_mut().unwrap().error = Some(t("dbt.charset_rejected").into());
            cx.notify();
            return;
        }
        let sql = match alter::create_database(&name, &charset, &collation) {
            Ok(sql) => sql,
            Err(e) => {
                self.dbp.new_db.as_mut().unwrap().error = Some(e.to_string());
                cx.notify();
                return;
            }
        };
        if self.db_ready(&conn).is_none() {
            self.dbp.new_db.as_mut().unwrap().error = Some(t("db.not_connected").into());
            cx.notify();
            return;
        }
        self.dbp.new_db = None;
        self.db_create_database(&conn, sql, cx);
    }

    /// Searchable charset or collation list. Options come from the server catalog.
    fn encoding_menu(
        &mut self,
        which: EncodingPick,
        caption: &str,
        value: String,
        options: Vec<String>,
        loading: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let th = cur();
        let open = self.dbp.new_db.as_ref().and_then(|f| f.pick) == Some(which);
        let q = self
            .dbp
            .new_db
            .as_ref()
            .map(|f| f.search.read(cx).value().trim().to_lowercase())
            .unwrap_or_default();
        let search = self.dbp.new_db.as_ref().map(|f| f.search.clone());
        let shown: Vec<String> = options
            .into_iter()
            .filter(|name| q.is_empty() || name.to_lowercase().contains(&q))
            .collect();
        let shown_text = if loading {
            t("db.loading").to_string()
        } else {
            value.clone()
        };
        let which_btn = which;
        let which_out = which;
        let field_id = match which {
            EncodingPick::Charset => "newdb-charset-field",
            EncodingPick::Collation => "newdb-collation-field",
        };
        let list_id = match which {
            EncodingPick::Charset => "newdb-charset-list",
            EncodingPick::Collation => "newdb-collation-list",
        };
        let mut field = div().id(field_id).relative().flex_1().min_w_0().child(
            div()
                .id(SharedString::from(format!("{field_id}-btn")))
                .w_full()
                .h(px(ui::H_DEFAULT))
                .px(px(ui::INPUT_PX))
                .rounded(px(ui::R_MD))
                .bg(c(th.surface0).opacity(0.85))
                .border_1()
                .border_color(if open { c(th.accent) } else { c(th.surface1) })
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .when(!loading, |d| d.cursor_pointer())
                .when(loading, |d| d.opacity(0.6))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.toggle_encoding_pick(which_btn, window, cx);
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .font_family(ui::mono_family())
                        .text_size(px(ui::fs_body()))
                        .text_color(c(th.text))
                        .child(shown_text),
                )
                .child(icon(
                    if open {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    },
                    ui::IC_XS,
                    c(th.overlay1),
                )),
        );
        if open {
            if let Some(search) = search {
                let mut list = div()
                    .id(list_id)
                    .w_full()
                    .max_h(px(180.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(2.));
                if shown.is_empty() {
                    list = list.child(
                        div()
                            .px_2()
                            .py_1()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.overlay1))
                            .child(t("dbt.no_match")),
                    );
                }
                for (i, name) in shown.iter().enumerate() {
                    let sel = name == &value;
                    let picked = name.clone();
                    let which_row = which;
                    list = list.child(
                        div()
                            .id((list_id, i))
                            .px_2()
                            .py(px(4.))
                            .rounded(px(ui::R_SM))
                            .cursor_pointer()
                            .font_family(ui::mono_family())
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.text))
                            .when(sel, |d| d.bg(crate::theme::selected_bg()))
                            .hover(|d| d.bg(crate::theme::hover_bg()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.pick_encoding(which_row, picked.clone(), cx);
                            }))
                            .child(name.clone()),
                    );
                }
                // Absolute and deferred: the list floats over the dialog instead of
                // growing the form. The card clips overflow, so this layer paints above it.
                let popover = ui::popover()
                    .id(SharedString::from(format!("{field_id}-pop")))
                    .occlude()
                    .absolute()
                    .top(px(ui::H_DEFAULT + 4.))
                    .left_0()
                    .right_0()
                    .w_full()
                    .p(px(ui::SP_2))
                    .flex()
                    .flex_col()
                    .gap(px(ui::SP_2))
                    .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                        let Some(form) = this.dbp.new_db.as_mut() else {
                            return;
                        };
                        if form.pick == Some(which_out) {
                            form.pick = None;
                            cx.notify();
                        }
                    }))
                    .child(ui::search_field(&search, false))
                    .child(list);
                field = field.child(deferred(popover).with_priority(3));
            }
        }
        div()
            .flex()
            .items_start()
            .gap_3()
            .child(
                div()
                    .w(px(72.))
                    .flex_shrink_0()
                    .pt(px(4.))
                    .text_size(px(ui::fs_body()))
                    .text_color(c(th.subtext))
                    .child(caption.to_string()),
            )
            .child(field)
    }

    /// Full-window dialog. The database tool sits in the narrow sidebar, so the
    /// form is painted from the root rather than inside that column.
    pub(crate) fn db_create_dialog(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(form) = self.dbp.new_db.clone() else {
            return div().into_any_element();
        };
        let th = cur();
        let subtitle = Self::db_conn(&form.conn).map(|c| SharedString::from(c.name));
        let label = |s: &str| {
            div()
                .w(px(72.))
                .flex_shrink_0()
                .pt(px(4.))
                .text_size(px(ui::fs_body()))
                .text_color(c(th.subtext))
                .child(s.to_string())
        };
        let charset = form.charset.clone();
        let collation = form.collation.clone();
        let loading = form.loading;
        let charset_opts: Vec<String> = form.charsets.iter().map(|c| c.name.clone()).collect();
        let collation_opts = form
            .charsets
            .iter()
            .find(|c| c.name == form.charset)
            .map(|c| c.collations.clone())
            .unwrap_or_default();
        let name = form.name.clone();
        let mut form_el = ui::dialog_body("newdb-form")
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(label(t("dbt.db_name")))
                    .child(div().flex_1().min_w_0().child(ui::text_field(&name, false))),
            )
            .child(self.encoding_menu(
                EncodingPick::Charset,
                t("dbt.charset"),
                charset,
                charset_opts,
                loading,
                cx,
            ))
            .child(self.encoding_menu(
                EncodingPick::Collation,
                t("dbt.collation"),
                collation,
                collation_opts,
                loading,
                cx,
            ));
        if let Some(e) = &form.error {
            form_el = form_el.child(
                div()
                    .text_size(px(ui::fs_body()))
                    .text_color(c(th.error))
                    .child(e.clone()),
            );
        }
        let me_close = cx.entity().downgrade();
        let close = ui::dialog_close("newdb-x", move |_w, cx| {
            let _ = me_close.update(cx, |this, cx| {
                this.dbp.new_db = None;
                cx.notify();
            });
        });
        ui::modal(
            ui::card(520.)
                .child(ui::dialog_header(
                    Some(IconName::Database),
                    c(th.accent),
                    t("dbt.new_database"),
                    subtitle,
                    Some(close),
                ))
                .child(form_el)
                .child(ui::dialog_footer(
                    None,
                    vec![
                        ui::button("newdb-cancel", t("ui.cancel"), 0)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dbp.new_db = None;
                                cx.notify();
                            }))
                            .into_any_element(),
                        ui::button("newdb-ok", t("dbt.create"), 1)
                            .when(loading, |b| b.opacity(0.5))
                            .on_click(cx.listener(|this, _, _, cx| this.submit_new_database(cx)))
                            .into_any_element(),
                    ],
                )),
        )
        .into_any_element()
    }

    fn db_create_database(&mut self, id: &str, sql: String, cx: &mut Context<Self>) {
        let (Some(live), Some(conn)) = (self.db_ready(id), Self::db_conn(id)) else {
            return;
        };
        let (log, cname, id) = (self.exec_log.clone(), conn.name.clone(), id.to_string());
        let h = self.rt.spawn(async move {
            live.driver
                .execute("", &sql, conn.read_only)
                .await
                .map(|_| sql)
        });
        cx.spawn(async move |this, cx| {
            let r = h.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |this, cx| match r {
                Ok(sql) => {
                    crate::activity::log_push(&log, &cname, &sql, true, String::new());
                    this.db_refresh(&id, cx);
                }
                Err(e) => this.toast(tf("dbt.failed", &[("e", &format!("{e:#}"))]), cx),
            });
        })
        .detach();
    }

    fn db_new_saved(&mut self, node: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (id, ..) = key_parts(node);
        let dir = saved_dir(node);
        let name = saved::free_name(&dir, &t("dbt.new_query_name"));
        if let Err(e) = saved::write(&dir, &name, Self::saved_ext(&id), "") {
            self.toast(tf("dbt.failed", &[("e", &format!("{e:#}"))]), cx);
            return;
        }
        self.dbp.open.insert(group_key(node, Group::Queries));
        self.db_open_saved(node, &name, window, cx);
    }

    fn db_saved_op(
        &mut self,
        node: &str,
        name: &str,
        op: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = saved_dir(node);
        let r = match op {
            "dup" => saved::duplicate(&dir, name).map(|_| ()),
            "del" => saved::delete(&dir, name),
            "rename" => {
                let st = cx.new(|cx| InputState::new(window, cx).default_value(name.to_string()));
                let gk = group_key(node, Group::Queries);
                self._subs.push(cx.subscribe_in(
                    &st,
                    window,
                    |this, st, ev: &InputEvent, _w, cx| match ev {
                        InputEvent::PressEnter { .. } | InputEvent::Blur => {
                            let Some((gk, Some(old), _)) = this.dbp.edit.take() else {
                                return;
                            };
                            let new = st.read(cx).value().trim().to_string();
                            if !new.is_empty() && new != old {
                                if let Some((node, _)) = split_group(&gk) {
                                    if let Err(e) = saved::rename(&saved_dir(node), &old, &new) {
                                        this.toast(
                                            tf("dbt.failed", &[("e", &format!("{e:#}"))]),
                                            cx,
                                        );
                                    }
                                }
                            }
                            cx.notify();
                        }
                        _ => {}
                    },
                ));
                st.update(cx, |s, cx| s.focus(window, cx));
                self.dbp.edit = Some((gk, Some(name.to_string()), st));
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(e) = r {
            self.toast(tf("dbt.failed", &[("e", &format!("{e:#}"))]), cx);
        }
        cx.notify();
    }

    fn db_filter_edit(&mut self, gk: &str, window: &mut Window, cx: &mut Context<Self>) {
        let cur_q = self.dbp.filters.get(gk).cloned().unwrap_or_default();
        let st = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("dbt.filter_ph"))
                .default_value(cur_q)
        });
        self._subs.push(
            cx.subscribe_in(&st, window, |this, st, ev: &InputEvent, _w, cx| {
                let Some((gk, None, _)) = this.dbp.edit.clone() else {
                    return;
                };
                match ev {
                    InputEvent::Change => {
                        let q = st.read(cx).value().to_string();
                        if q.trim().is_empty() {
                            this.dbp.filters.remove(&gk);
                        } else {
                            this.dbp.filters.insert(gk, q);
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } | InputEvent::Blur => {
                        this.dbp.edit = None;
                        cx.notify();
                    }
                    _ => {}
                }
            }),
        );
        st.update(cx, |s, cx| s.focus(window, cx));
        self.dbp.open.insert(gk.into());
        if !self.dbp.members.contains_key(gk) {
            self.db_load_group(gk, cx);
        }
        self.dbp.edit = Some((gk.to_string(), None, st));
        cx.notify();
    }

    // ---- rendering

    /// 连接名、地址、库名，或这个连接上已经打开 / 已经加载的表名，是否对上查询。
    pub(crate) fn db_search_hit(&self, d: &DbConn, q: &str, cx: &gpui::App) -> bool {
        let q = q.trim();
        if q.is_empty() {
            return true;
        }
        let ql = q.to_lowercase();
        d.name.to_lowercase().contains(&ql)
            || d.host.to_lowercase().contains(&ql)
            || d.database.to_lowercase().contains(&ql)
            || self.db_name_hit(&d.id, &ql)
            || !self.table_hits(&d.id, q, cx).is_empty()
    }

    /// 这个连接下已加载的库 / 模式名是否对上查询。
    fn db_name_hit(&self, conn_id: &str, ql: &str) -> bool {
        let under = format!("{conn_id}{SEP}");
        self.dbp.kids.iter().any(|(k, v)| {
            (k == conn_id || k.starts_with(&under))
                && matches!(v, Kids::Ready(v) if v.iter().any(|n| n.to_lowercase().contains(ql)))
        })
    }

    /// 搜索时：库 / 模式节点本身对上，或其下已加载的子节点、表对上，才保留。
    fn node_hit(&self, ck: &str, name: &str, q: &str) -> bool {
        let q = q.trim().to_lowercase();
        if q.is_empty() || name.to_lowercase().contains(&q) {
            return true;
        }
        let under = format!("{ck}{SEP}");
        let has = |v: &Vec<String>| v.iter().any(|n| n.to_lowercase().contains(&q));
        self.dbp
            .kids
            .iter()
            .any(|(k, v)| k.starts_with(&under) && matches!(v, Kids::Ready(v) if has(v)))
            || self.dbp.members.iter().any(|(gk, v)| {
                matches!(v, Kids::Ready(v) if has(v))
                    && split_group(gk).is_some_and(|(node, g)| {
                        matches!(g, Group::Tables | Group::Collections)
                            && (node == ck || node.starts_with(&under))
                    })
            })
    }

    fn table_hits(&self, conn_id: &str, q: &str, cx: &gpui::App) -> Vec<TableHit> {
        let q = q.trim().to_lowercase();
        if q.is_empty() {
            return vec![];
        }
        let mut hits = Vec::new();
        let push = |hits: &mut Vec<TableHit>, name: &str, gk: &str| {
            if name.to_lowercase().contains(&q)
                && !hits
                    .iter()
                    .any(|h| h.gk == gk && h.name.eq_ignore_ascii_case(name))
            {
                hits.push(TableHit {
                    name: name.to_string(),
                    gk: gk.to_string(),
                });
            }
        };
        for v in self.db_views(cx) {
            let v = v.read(cx);
            if v.target.conn != conn_id {
                continue;
            }
            let Some(tb) = &v.target.table else {
                continue;
            };
            let node = match &v.target.schema {
                Some(s) if !s.is_empty() => {
                    format!("{}{SEP}{}{SEP}{s}", v.target.conn, v.target.database)
                }
                _ => format!("{}{SEP}{}", v.target.conn, v.target.database),
            };
            push(&mut hits, tb, &group_key(&node, Group::Tables));
        }
        for (gk, kids) in &self.dbp.members {
            let Some((node, g)) = split_group(gk) else {
                continue;
            };
            if !matches!(g, Group::Tables | Group::Collections) || key_parts(node).0 != conn_id {
                continue;
            }
            let Kids::Ready(names) = kids else { continue };
            for n in names {
                push(&mut hits, n, gk);
            }
        }
        hits
    }

    /// 这张表此刻已经画在展开的树里，搜索结果就不再另起一行。
    fn table_row_visible(&self, gk: &str, name: &str) -> bool {
        let Some((node, g)) = split_group(gk) else {
            return false;
        };
        if !matches!(g, Group::Tables | Group::Collections) || !self.dbp.open.contains(gk) {
            return false;
        }
        let (id, db, schema) = key_parts(node);
        if !self.dbp.open.contains(&id) {
            return false;
        }
        if let Some(db) = &db {
            let dbk = format!("{id}{SEP}{db}");
            if !self.dbp.open.contains(&dbk) {
                return false;
            }
            if let Some(schema) = &schema {
                if !self.dbp.open.contains(&format!("{dbk}{SEP}{schema}")) {
                    return false;
                }
            }
        }
        let Some(Kids::Ready(v)) = self.dbp.members.get(gk) else {
            return false;
        };
        let filt = self.dbp.filters.get(gk).map(String::as_str).unwrap_or("");
        objtree::filter(v, filt)
            .iter()
            .any(|n| n.eq_ignore_ascii_case(name))
    }

    /// 连接行本身（含图标、状态与悬停操作）；`sfx` 区分吸顶副本与树内原行的元素 id。
    pub(crate) fn db_conn_header(
        &mut self,
        d: &DbConn,
        depth: usize,
        q: &str,
        sfx: &str,
        cx: &mut Context<Self>,
    ) -> (gpui::Stateful<gpui::Div>, u8, Option<String>, bool) {
        let th = cur();
        let id = d.id.clone();
        let (mark, fail) = match self.dbp.live.get(&id) {
            Some(LiveState::Ready(_) | LiveState::Doc(_)) => (2, None),
            Some(LiveState::Connecting) => (1, None),
            Some(LiveState::Failed(e)) => (3, Some(e.clone())),
            None => (0, None),
        };
        let ready = mark == 2;
        let ql = q.trim().to_lowercase();
        // 搜索命中库名时自动展开连接，直接露出匹配的库。
        let open = ready
            && (self.dbp.open.contains(&id) || (!ql.is_empty() && self.db_name_hit(&id, &ql)));
        // 连接往往是表标签先打开的。展开时如果还没拉过模式/库，这里补上，避免一直停在「加载中」。
        if open && !self.dbp.kids.contains_key(&id) {
            self.db_load_kids(&id, cx);
        }
        let dot = match mark {
            1 => Some(c(th.warning)),
            3 => Some(c(th.error)),
            _ => None,
        };
        let sel = self.dbp.selected.as_deref() == Some(id.as_str());
        let kind = d.kind;
        let glyph_col = if ready {
            crate::file_icon::db_tint(kind.id())
        } else {
            c(th.overlay0)
        };
        let (k, k2, k_ch, k_q, k_plug, k_ed) = (
            id.clone(),
            id.clone(),
            id.clone(),
            id.clone(),
            id.clone(),
            id.clone(),
        );
        let gid = SharedString::from(format!("dbc-g{sfx}:{id}"));
        let chev_btn = div()
            .id(SharedString::from(format!("dbc-ch{sfx}:{id}")))
            .w(px(ui::INDENT))
            .h_full()
            .flex()
            .items_center()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _w, cx| {
                cx.stop_propagation();
                this.dbp.selected = Some(k_ch.clone());
                if this.db_up(&k_ch) {
                    this.db_toggle_expand(&k_ch, cx);
                } else {
                    this.db_open_conn(&k_ch, cx);
                }
                cx.notify();
            }))
            .child(icon(
                if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                ui::IC_XS,
                c(cur().overlay1),
            ));
        let mut r = row(SharedString::from(format!("dbc{sfx}:{id}")), depth, sel)
            .group(gid.clone())
            .on_click(cx.listener(move |this, e: &ClickEvent, _w, cx| {
                this.dbp.selected = Some(k.clone());
                if this.db_up(&k) {
                    this.db_toggle_expand(&k, cx);
                } else if e.click_count() >= 2 {
                    this.db_open_conn(&k, cx);
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _w, cx| {
                    this.dbp.selected = Some(k2.clone());
                    this.dbp.arm = None;
                    this.dbp.menu = Some((k2.clone(), e.position));
                    cx.notify();
                }),
            )
            .child(chev_btn)
            .child(crate::file_icon::db_glyph(kind.id(), ui::IC_MD, glyph_col))
            .child(hl_label(
                &d.name,
                q,
                if ready { c(th.text) } else { c(th.subtext) },
            ))
            .child(
                div()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.subtext))
                    .child(kind.ui_name()),
            );
        if !d.ssh_via.is_empty() {
            r = r.child(icon(IconName::Waypoints, ui::IC_XS, c(th.overlay1)));
        }
        if d.read_only {
            r = r.child(icon(IconName::Lock, ui::IC_XS, c(th.warning)));
        }
        if let Some(col) = dot {
            r = r.child(div().size(px(7.)).rounded_full().bg(col));
        }
        r = r.child(
            ui::row_actions(gid)
                .child(
                    ui::icon_button(
                        SharedString::from(format!("dbc-act-q{sfx}:{id}")),
                        IconName::SquareTerminal,
                        ui::IconBtn::Sm,
                        t("db.new_query"),
                    )
                    .on_click(cx.listener(move |this, _, w, cx| {
                        cx.stop_propagation();
                        this.db_new_query(Some(k_q.clone()), w, cx);
                    })),
                )
                .child(
                    ui::icon_button(
                        SharedString::from(format!("dbc-act-p{sfx}:{id}")),
                        if ready {
                            IconName::Unplug
                        } else {
                            IconName::Plug
                        },
                        ui::IconBtn::Sm,
                        if ready {
                            t("dbt.close_conn")
                        } else {
                            t("dbt.open_conn")
                        },
                    )
                    .on_click(cx.listener(move |this, _, _w, cx| {
                        cx.stop_propagation();
                        if this.db_up(&k_plug) {
                            this.db_disconnect(&k_plug, cx);
                        } else {
                            this.db_open_conn(&k_plug, cx);
                        }
                    })),
                )
                .child(
                    ui::icon_button(
                        SharedString::from(format!("dbc-act-e{sfx}:{id}")),
                        IconName::Pencil,
                        ui::IconBtn::Sm,
                        t("db.edit"),
                    )
                    .on_click(cx.listener(move |this, _, w, cx| {
                        cx.stop_propagation();
                        this.open_db_dialog(Some(k_ed.clone()), w, cx);
                    })),
                ),
        );
        (r, mark, fail, open)
    }

    pub(crate) fn db_conn_rows(
        &mut self,
        mut list: gpui::Stateful<gpui::Div>,
        d: &DbConn,
        depth: usize,
        q: &str,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let id = d.id.clone();
        let (r, mark, fail, open) = self.db_conn_header(d, depth, q, "", cx);
        list = list.child(r);
        if let Some(e) = fail {
            if self.dbp.open.contains(&id) {
                list = list.child(err_row(&e, depth + 1));
            }
        } else if mark == 1 {
            list = list.child(note_row(&t("db.connecting"), depth + 1));
        } else if open {
            list = self.db_node_kids(list, &id, depth + 1, q, cx);
            list = self.db_group_rows(list, &id, Group::Queries, depth + 1, q, cx);
        }
        if !q.trim().is_empty() {
            let hits = self.table_hits(&id, q, cx);
            for hit in hits {
                if self.table_row_visible(&hit.gk, &hit.name) {
                    continue;
                }
                let th = cur();
                let mk = format!("dbh:{}\u{1d}{}", hit.gk, hit.name);
                let sel = self.dbp.selected.as_deref() == Some(mk.as_str());
                let (k1, k2, gk, name) = (mk.clone(), mk.clone(), hit.gk.clone(), hit.name.clone());
                list = list.child(
                    row(SharedString::from(format!("dbh:{mk}")), depth + 1, sel)
                        .on_click(cx.listener(move |this, e: &ClickEvent, w, cx| {
                            this.dbp.selected = Some(k1.clone());
                            if e.click_count() >= 2 {
                                this.db_open_object(&gk, &name, None, w, cx);
                            }
                            cx.notify();
                        }))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, e: &MouseDownEvent, _w, cx| {
                                this.dbp.selected = Some(k2.clone());
                                this.dbp.arm = None;
                                this.dbp.menu = Some((k2.clone(), e.position));
                                cx.notify();
                            }),
                        )
                        .child(chev(false, false))
                        .child(icon(IconName::Table, ui::IC_MD, c(th.accent)))
                        .child(hl_label(&hit.name, q, c(th.text))),
                );
            }
        }
        list
    }

    /// Databases of a connection, or schemas of a database.
    fn db_node_kids(
        &mut self,
        mut list: gpui::Stateful<gpui::Div>,
        key: &str,
        depth: usize,
        q: &str,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let th = cur();
        let names = match self.dbp.kids.get(key) {
            None | Some(Kids::Loading) => return list.child(note_row(&t("db.loading"), depth)),
            Some(Kids::Failed(e)) => return list.child(err_row(e, depth)),
            Some(Kids::Ready(v)) => v.clone(),
        };
        if names.is_empty() {
            return list.child(note_row(&t("db.no_objects"), depth));
        }
        let (pid, parent_db, _) = key_parts(key);
        let is_schema = parent_db.is_some() || Self::db_kind(&pid).is_some_and(|k| k.schema_root());
        for name in names {
            let ck = format!("{key}{SEP}{name}");
            if !q.trim().is_empty() && !self.node_hit(&ck, &name, q) {
                continue;
            }
            let opened = self.dbp.opened.contains(&ck);
            let open = opened && self.dbp.open.contains(&ck);
            let sel = self.dbp.selected.as_deref() == Some(ck.as_str());
            let ic = if is_schema {
                IconName::FolderTree
            } else {
                IconName::Database
            };
            let (k1, k2, k_ch, k_q, k_rf) = (
                ck.clone(),
                ck.clone(),
                ck.clone(),
                ck.clone(),
                ck.clone(),
            );
            let gid = SharedString::from(format!("dbn-g:{ck}"));
            let chev_btn = div()
                .id(SharedString::from(format!("dbn-ch:{ck}")))
                .w(px(ui::INDENT))
                .h_full()
                .flex()
                .items_center()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _w, cx| {
                    cx.stop_propagation();
                    this.dbp.selected = Some(k_ch.clone());
                    if this.dbp.opened.contains(&k_ch) {
                        this.db_toggle_expand(&k_ch, cx);
                    } else {
                        this.db_open_node(&k_ch, cx);
                    }
                    cx.notify();
                }))
                .child(icon(
                    if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    },
                    ui::IC_XS,
                    c(cur().overlay1),
                ));
            list = list.child(
                row(SharedString::from(format!("dbn:{ck}")), depth, sel)
                    .group(gid.clone())
                    .on_click(cx.listener(move |this, e: &ClickEvent, _w, cx| {
                        this.dbp.selected = Some(k1.clone());
                        if this.dbp.opened.contains(&k1) {
                            this.db_toggle_expand(&k1, cx);
                        } else if e.click_count() >= 2 {
                            this.db_open_node(&k1, cx);
                        }
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, e: &MouseDownEvent, _w, cx| {
                            this.dbp.selected = Some(k2.clone());
                            this.dbp.arm = None;
                            this.dbp.menu = Some((k2.clone(), e.position));
                            cx.notify();
                        }),
                    )
                    .child(chev_btn)
                    .child(icon(
                        ic,
                        ui::IC_MD,
                        if opened { c(th.accent) } else { c(th.overlay1) },
                    ))
                    .child(hl_label(
                        &name,
                        q,
                        if opened { c(th.text) } else { c(th.subtext) },
                    ))
                    .child(
                        ui::row_actions(gid)
                            .child(
                                ui::icon_button(
                                    SharedString::from(format!("dbn-q:{ck}")),
                                    IconName::SquareTerminal,
                                    ui::IconBtn::Sm,
                                    t("db.new_query"),
                                )
                                .on_click(cx.listener(
                                    move |this, _, w, cx| {
                                        cx.stop_propagation();
                                        this.db_new_query(Some(k_q.clone()), w, cx);
                                    },
                                )),
                            )
                            .when(opened, |d| {
                                d.child(
                                    ui::icon_button(
                                        SharedString::from(format!("dbn-rf:{ck}")),
                                        IconName::RefreshCw,
                                        ui::IconBtn::Sm,
                                        t("db.refresh"),
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _w, cx| {
                                            cx.stop_propagation();
                                            this.db_refresh(&k_rf, cx);
                                        },
                                    )),
                                )
                            }),
                    ),
            );
            if !open {
                continue;
            }
            if Self::holds_groups(&ck) {
                let kind = Self::db_kind(&key_parts(&ck).0).unwrap_or_default();
                for g in objtree::groups(kind) {
                    list = self.db_group_rows(list, &ck, *g, depth + 1, q, cx);
                }
            } else {
                list = self.db_node_kids(list, &ck, depth + 1, q, cx);
            }
        }
        list
    }

    fn db_group_rows(
        &mut self,
        mut list: gpui::Stateful<gpui::Div>,
        node: &str,
        g: Group,
        depth: usize,
        find: &str,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let th = cur();
        let gk = group_key(node, g);
        let open = self.dbp.open.contains(&gk);
        let names: Option<Result<Vec<String>, String>> = match g {
            Group::Queries => Some(Ok(saved::list(&saved_dir(node)))),
            Group::Backups => Some(Ok(vec![])),
            _ => match self.dbp.members.get(&gk) {
                Some(Kids::Ready(v)) => Some(Ok(v.clone())),
                Some(Kids::Failed(e)) => Some(Err(e.clone())),
                _ => None,
            },
        };
        let q = self.dbp.filters.get(&gk).cloned().unwrap_or_default();
        let finding = !find.trim().is_empty();
        if finding {
            let any = match &names {
                Some(Ok(v)) => !objtree::filter(v, find).is_empty(),
                _ => false,
            };
            if !any {
                return list;
            }
        }
        let count = match &names {
            Some(Ok(v)) if g != Group::Backups => {
                let n = objtree::filter(v, &q).len();
                if q.is_empty() {
                    n.to_string()
                } else {
                    format!("{n}/{}", v.len())
                }
            }
            _ => String::new(),
        };
        let sel = self.dbp.selected.as_deref() == Some(gk.as_str());
        let (k1, k2) = (gk.clone(), gk.clone());
        list = list.child(
            row(SharedString::from(format!("dbg2:{gk}")), depth, sel)
                .on_click(cx.listener(move |this, _, _w, cx| {
                    this.dbp.selected = Some(k1.clone());
                    this.db_toggle_expand(&k1, cx);
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, e: &MouseDownEvent, _w, cx| {
                        this.dbp.selected = Some(k2.clone());
                        this.dbp.arm = None;
                        this.dbp.menu = Some((k2.clone(), e.position));
                        cx.notify();
                    }),
                )
                .child(chev(open, true))
                .child(icon(group_icon(g), ui::IC_MD, c(th.overlay1)))
                .child(label(t(&g.label_key()), c(th.subtext)))
                .when(!q.is_empty(), |d| {
                    d.child(icon(IconName::Search, ui::IC_XS, c(th.accent)))
                })
                .child(
                    div()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.subtext))
                        .child(count),
                ),
        );
        if let Some((ek, None, st)) = self.dbp.edit.clone() {
            if ek == gk {
                list = list.child(
                    div()
                        .pl(indent(depth + 1))
                        .pr_2()
                        .py_1()
                        .child(ui::text_field(&st, false)),
                );
            }
        }
        if !open {
            return list;
        }
        if g == Group::Backups {
            return list.child(note_row(&t("dbt.backup_soon"), depth + 1));
        }
        let names = match names {
            None => return list.child(note_row(&t("db.loading"), depth + 1)),
            Some(Err(e)) => return list.child(err_row(&e, depth + 1)),
            Some(Ok(v)) => v,
        };
        let mut shown: Vec<String> = objtree::filter(&names, &q).into_iter().cloned().collect();
        if finding {
            shown.retain(|n| !objtree::filter(std::slice::from_ref(n), find).is_empty());
        }
        if shown.is_empty() {
            return list.child(note_row(
                &t(if g == Group::Queries {
                    "dbt.no_queries"
                } else {
                    "db.no_objects"
                }),
                depth + 1,
            ));
        }
        let renaming = match &self.dbp.edit {
            Some((ek, Some(old), st)) if *ek == gk => Some((old.clone(), st.clone())),
            _ => None,
        };
        for name in shown {
            if let Some((old, st)) = &renaming {
                if *old == name {
                    list = list.child(
                        div()
                            .pl(indent(depth + 1))
                            .pr_2()
                            .py_1()
                            .child(ui::text_field(st, false)),
                    );
                    continue;
                }
            }
            let mk = format!("{gk}\u{1d}{name}");
            let note = (g == Group::Tables)
                .then(|| self.dbp.notes.get(&mk).cloned())
                .flatten()
                .filter(|s| !s.is_empty());
            let sel = self.dbp.selected.as_deref() == Some(mk.as_str());
            let (k1, k2, gk1, n1, node1) = (
                mk.clone(),
                mk.clone(),
                gk.clone(),
                name.clone(),
                node.to_string(),
            );
            let (gk_open, n_open, node_open, gk_des, n_des) = (
                gk.clone(),
                name.clone(),
                node.to_string(),
                gk.clone(),
                name.clone(),
            );
            let gid = SharedString::from(format!("dbo-g:{mk}"));
            let can_open = g == Group::Queries
                || g.opens_data()
                || (matches!(g, Group::Collections | Group::GridFs)
                    && Self::db_kind(&key_parts(&gk).0) == Some(DbKind::Mongodb));
            list = list.child(
                row(SharedString::from(format!("dbo:{mk}")), depth + 1, sel)
                    .group(gid.clone())
                    .on_click(cx.listener(move |this, e: &ClickEvent, w, cx| {
                        this.dbp.selected = Some(k1.clone());
                        if e.click_count() >= 2 {
                            if g == Group::Queries {
                                this.db_open_saved(&node1, &n1, w, cx);
                            } else if g.opens_data()
                                || (matches!(g, Group::Collections | Group::GridFs)
                                    && Self::db_kind(&key_parts(&gk1).0) == Some(DbKind::Mongodb))
                            {
                                this.db_open_object(&gk1, &n1, None, w, cx);
                            }
                        }
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, e: &MouseDownEvent, _w, cx| {
                            this.dbp.selected = Some(k2.clone());
                            this.dbp.arm = None;
                            this.dbp.menu = Some((k2.clone(), e.position));
                            cx.notify();
                        }),
                    )
                    .child(chev(false, false))
                    .child(icon(
                        group_icon(g),
                        ui::IC_MD,
                        c(match g {
                            Group::Views | Group::MatViews => th.warning,
                            Group::Queries => th.info,
                            _ => th.accent,
                        }),
                    ))
                    .child(hl_label(&name, find, c(th.text)))
                    .when(can_open, |d| {
                        d.child(
                            ui::row_actions(gid)
                                .child(
                                    ui::icon_button(
                                        SharedString::from(format!("dbo-op:{mk}")),
                                        if g == Group::Queries {
                                            IconName::SquareTerminal
                                        } else {
                                            IconName::Table
                                        },
                                        ui::IconBtn::Sm,
                                        if g == Group::Queries {
                                            t("dbt.open")
                                        } else {
                                            t("dbt.open_data")
                                        },
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, w, cx| {
                                            cx.stop_propagation();
                                            if g == Group::Queries {
                                                this.db_open_saved(&node_open, &n_open, w, cx);
                                            } else {
                                                this.db_open_object(&gk_open, &n_open, None, w, cx);
                                            }
                                        },
                                    )),
                                )
                                .when(g == Group::Tables, |ra| {
                                    ra.child(
                                        ui::icon_button(
                                            SharedString::from(format!("dbo-ds:{mk}")),
                                            IconName::Settings2,
                                            ui::IconBtn::Sm,
                                            t("dbt.design"),
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, w, cx| {
                                                cx.stop_propagation();
                                                this.db_open_object(
                                                    &gk_des,
                                                    &n_des,
                                                    Some(Intent::Design),
                                                    w,
                                                    cx,
                                                );
                                            }),
                                        ),
                                    )
                                }),
                        )
                    })
                    .when_some(note, |d, n| d.tooltip(ui::tip(n))),
            );
        }
        list
    }

    /// Right-click menu for any tree key (connection, database / schema, group, member).
    pub(crate) fn db_menu_el(
        &mut self,
        key: String,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut m = ui::popover().w(px(210.)).py_1().flex().flex_col();
        let close = |this: &mut Root| {
            this.dbp.menu = None;
            this.dbp.arm = None;
        };
        macro_rules! item {
            ($id:expr, $ic:expr, $label:expr, $danger:expr, |$this:ident, $w:ident, $cx:ident| $body:expr) => {
                m = m.child(
                    ui::menu_item($id, Some($ic), $label, true, $danger).on_click(cx.listener(
                        move |$this, _, $w, $cx| {
                            close($this);
                            $body;
                            $cx.notify();
                        },
                    )),
                );
            };
        }
        if let Some((gk, name)) = key.split_once('\u{1d}') {
            // member of a group
            let Some((node, g)) = split_group(gk) else {
                return div().into_any_element();
            };
            let (gk, name, node) = (gk.to_string(), name.to_string(), node.to_string());
            match g {
                Group::Queries => {
                    {
                        let (n, nm) = (node.clone(), name.clone());
                        item!(
                            "dbm-qopen",
                            IconName::SquareTerminal,
                            t("dbt.open"),
                            false,
                            |this, w, cx| this.db_open_saved(&n, &nm, w, cx)
                        );
                    }
                    {
                        let (n, nm) = (node.clone(), name.clone());
                        item!(
                            "dbm-qren",
                            IconName::Pencil,
                            t("dbt.rename"),
                            false,
                            |this, w, cx| this.db_saved_op(&n, &nm, "rename", w, cx)
                        );
                    }
                    {
                        let (n, nm) = (node.clone(), name.clone());
                        item!(
                            "dbm-qdup",
                            IconName::Copy,
                            t("dbt.duplicate"),
                            false,
                            |this, w, cx| this.db_saved_op(&n, &nm, "dup", w, cx)
                        );
                    }
                    m = m.child(ui::menu_sep());
                    {
                        let (n, nm) = (node.clone(), name.clone());
                        item!(
                            "dbm-qdel",
                            IconName::Trash,
                            t("dbt.delete"),
                            true,
                            |this, w, cx| this.db_saved_op(&n, &nm, "del", w, cx)
                        );
                    }
                }
                Group::Collections | Group::GridFs => {
                    let (g2, nm) = (gk.clone(), name.clone());
                    item!(
                        "dbm-mopen",
                        IconName::Table,
                        t("dbt.open_data"),
                        false,
                        |this, w, cx| this.db_open_object(&g2, &nm, None, w, cx)
                    );
                }
                Group::Tables => {
                    {
                        let (g2, nm) = (gk.clone(), name.clone());
                        item!(
                            "dbm-topen",
                            IconName::Table,
                            t("dbt.open_data"),
                            false,
                            |this, w, cx| this.db_open_object(&g2, &nm, None, w, cx)
                        );
                    }
                    {
                        let (g2, nm) = (gk.clone(), name.clone());
                        item!(
                            "dbm-tdesign",
                            IconName::PencilRuler,
                            t("dbt.design"),
                            false,
                            |this, w, cx| this.db_open_object(
                                &g2,
                                &nm,
                                Some(Intent::Design),
                                w,
                                cx
                            )
                        );
                    }
                    {
                        let (g2, nm) = (gk.clone(), name.clone());
                        item!(
                            "dbm-texport",
                            IconName::Download,
                            t("dbt.export"),
                            false,
                            |this, w, cx| this.db_open_object(
                                &g2,
                                &nm,
                                Some(Intent::Export),
                                w,
                                cx
                            )
                        );
                    }
                    m = m.child(ui::menu_sep());
                    let drop_key = format!("{key}\u{1}drop");
                    let armed = self.dbp.arm.as_deref() == Some(key.as_str());
                    let (g2, nm, k2) = (gk.clone(), name.clone(), key.clone());
                    m = m.child(
                        ui::menu_item(
                            "dbm-ttrunc",
                            Some(IconName::Eraser),
                            if armed {
                                t("dbt.truncate_confirm")
                            } else {
                                t("dbt.truncate")
                            },
                            true,
                            true,
                        )
                        .on_click(cx.listener(move |this, _, _w, cx| {
                            if this.dbp.arm.as_deref() == Some(k2.as_str()) {
                                close(this);
                                this.db_truncate(&g2, &nm, cx);
                            } else {
                                this.dbp.arm = Some(k2.clone());
                            }
                            cx.notify();
                        })),
                    );
                    let armed_d = self.dbp.arm.as_deref() == Some(drop_key.as_str());
                    let (g3, nm3, k3) = (gk.clone(), name.clone(), drop_key.clone());
                    m = m.child(
                        ui::menu_item(
                            "dbm-tdrop",
                            Some(IconName::Trash),
                            if armed_d {
                                t("dbt.drop_confirm")
                            } else {
                                t("dbt.drop")
                            },
                            true,
                            true,
                        )
                        .on_click(cx.listener(move |this, _, _w, cx| {
                            if this.dbp.arm.as_deref() == Some(k3.as_str()) {
                                close(this);
                                this.db_drop_table(&g3, &nm3, cx);
                            } else {
                                this.dbp.arm = Some(k3.clone());
                            }
                            cx.notify();
                        })),
                    );
                }
                Group::Views if Self::db_kind(&key_parts(&node).0) == Some(DbKind::Mongodb) => {
                    let (g2, nm) = (gk.clone(), name.clone());
                    item!(
                        "dbm-mvopen",
                        IconName::Table,
                        t("dbt.open_data"),
                        false,
                        |this, w, cx| this.db_open_object(&g2, &nm, None, w, cx)
                    );
                }
                Group::Views | Group::MatViews => {
                    {
                        let (g2, nm) = (gk.clone(), name.clone());
                        item!(
                            "dbm-vopen",
                            IconName::Table,
                            t("dbt.open_data"),
                            false,
                            |this, w, cx| this.db_open_object(&g2, &nm, None, w, cx)
                        );
                    }
                    let (id, db, schema) = key_parts(&node);
                    let f = Self::db_kind(&id).map(|k| k.family());
                    if let Some(sql) = f.and_then(|f| {
                        objtree::view_definition_sql(
                            f,
                            db.as_deref().unwrap_or(""),
                            schema.as_deref(),
                            &name,
                        )
                    }) {
                        let n = node.clone();
                        item!(
                            "dbm-vdef",
                            IconName::FileCode,
                            t("dbt.view_def"),
                            false,
                            |this, w, cx| this.db_query_with(&n, sql.clone(), w, cx)
                        );
                    }
                }
                _ => {}
            }
            {
                let nm = name.clone();
                item!(
                    "dbm-copyname",
                    IconName::Copy,
                    t("dbt.copy_name"),
                    false,
                    |_this, _w, cx| cx
                        .write_to_clipboard(gpui::ClipboardItem::new_string(nm.clone()))
                );
            }
        } else if let Some((node, g)) = split_group(&key) {
            let node = node.to_string();
            let (id, ..) = key_parts(&node);
            if g == Group::Tables && Self::mysql_writable(&id) {
                let n = node.clone();
                item!(
                    "dbm-tnew",
                    IconName::Table,
                    t("dbt.new_table"),
                    false,
                    |this, w, cx| this.db_new_table(&n, w, cx)
                );
            }
            if g == Group::Queries {
                let n = node.clone();
                item!(
                    "dbm-qnew",
                    IconName::FilePlus,
                    t("dbt.new_saved"),
                    false,
                    |this, w, cx| this.db_new_saved(&n, w, cx)
                );
            }
            if g != Group::Backups {
                {
                    let k = key.clone();
                    item!(
                        "dbm-grefresh",
                        IconName::RefreshCw,
                        t("db.refresh"),
                        false,
                        |this, _w, cx| this.db_refresh(&k, cx)
                    );
                }
                {
                    let k = key.clone();
                    item!(
                        "dbm-gfilter",
                        IconName::Search,
                        t("dbt.filter"),
                        false,
                        |this, w, cx| this.db_filter_edit(&k, w, cx)
                    );
                }
                if self.dbp.filters.contains_key(&key) {
                    let k = key.clone();
                    item!(
                        "dbm-gclear",
                        IconName::X,
                        t("dbt.filter_clear"),
                        false,
                        |this, _w, cx| {
                            this.dbp.filters.remove(&k);
                        }
                    );
                }
            }
        } else {
            let (id, db, _) = key_parts(&key);
            if db.is_none() {
                let ready = self.db_up(&id);
                let busy = matches!(self.dbp.live.get(&id), Some(LiveState::Connecting));
                if ready || busy {
                    let i2 = id.clone();
                    item!(
                        "dbm-close",
                        IconName::Unplug,
                        t("dbt.close_conn"),
                        false,
                        |this, _w, cx| this.db_disconnect(&i2, cx)
                    );
                } else {
                    let i2 = id.clone();
                    item!(
                        "dbm-open",
                        IconName::Plug,
                        t("dbt.open_conn"),
                        false,
                        |this, _w, cx| this.db_open_conn(&i2, cx)
                    );
                }
            } else if self.dbp.opened.contains(&key) {
                let k = key.clone();
                item!(
                    "dbm-dclose",
                    IconName::FolderClosed,
                    t(if Self::db_schema_node(&key) {
                        "dbt.close_schema"
                    } else {
                        "dbt.close_db"
                    }),
                    false,
                    |this, _w, cx| this.db_close_node(&k, cx)
                );
            } else {
                let k = key.clone();
                item!(
                    "dbm-dopen",
                    IconName::FolderOpen,
                    t(if Self::db_schema_node(&key) {
                        "dbt.open_schema"
                    } else {
                        "dbt.open_db"
                    }),
                    false,
                    |this, _w, cx| this.db_open_node(&k, cx)
                );
            }
            m = m.child(ui::menu_sep());
            {
                let k = key.clone();
                item!(
                    "dbm-query",
                    IconName::SquareTerminal,
                    t("db.new_query"),
                    false,
                    |this, w, cx| this.db_new_query(Some(k.clone()), w, cx)
                );
            }
            {
                let k = key.clone();
                item!(
                    "dbm-qnew2",
                    IconName::FilePlus,
                    t("dbt.new_saved"),
                    false,
                    |this, w, cx| this.db_new_saved(&k, w, cx)
                );
            }
            if self.db_up(&id) {
                let k = key.clone();
                item!(
                    "dbm-refresh",
                    IconName::RefreshCw,
                    t("db.refresh"),
                    false,
                    |this, _w, cx| this.db_refresh(&k, cx)
                );
            }
            if db.is_some() && self.db_up(&id) && Self::holds_groups(&key) {
                let k = key.clone();
                item!(
                    "dbm-dump",
                    IconName::Download,
                    t("dbt.dump_sql"),
                    false,
                    |this, _w, cx| this.db_open_dump(&k, cx)
                );
                if Self::db_conn(&id).is_some_and(|c| !c.read_only) {
                    let k = key.clone();
                    item!(
                        "dbm-runsql",
                        IconName::Import,
                        t("dbt.run_sql"),
                        false,
                        |this, w, cx| this.db_open_import(&k, w, cx)
                    );
                }
            }
            if db.is_none() {
                if self.db_up(&id) && Self::mysql_writable(&id) {
                    let i2 = id.clone();
                    item!(
                        "dbm-newdb",
                        IconName::Database,
                        t("dbt.new_database"),
                        false,
                        |this, w, cx| this.db_new_database(&i2, w, cx)
                    );
                }
                let i2 = id.clone();
                item!(
                    "dbm-edit",
                    IconName::Pencil,
                    t("db.edit"),
                    false,
                    |this, w, cx| this.open_db_dialog(Some(i2.clone()), w, cx)
                );
            }
        }
        deferred(
            anchored()
                .position(pos)
                .snap_to_window_with_margin(gpui::px(crate::ui::EDGE_MARGIN))
                .child(
                    m.occlude()
                        .on_mouse_down_out(cx.listener(|this, _, _w, cx| {
                            this.dbp.menu = None;
                            this.dbp.arm = None;
                            cx.notify();
                        })),
                ),
        )
        .with_priority(2)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn group_keys_roundtrip() {
        let node = format!("c1{SEP}app{SEP}public");
        let gk = group_key(&node, Group::MatViews);
        assert_eq!(split_group(&gk), Some((node.as_str(), Group::MatViews)));
        assert_eq!(key_parts(&gk).0, "c1");
        assert!(split_group("c1").is_none());
    }
}
