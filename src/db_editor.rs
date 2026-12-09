//! SQL editor helpers: token highlighting from the crate's own SQL lexer, and completion of
//! keywords, tables and columns from the connection's schema (columns load on demand).
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    div, prelude::*, px, AnyElement, App, AvailableSpace, Bounds, Context, Element, ElementId,
    FontStyle, FontWeight, GlobalElementId, HighlightStyle, InspectorElementId, IntoElement,
    LayoutId, Pixels, Point, ScrollHandle, SharedString, Size, Style, StyledText, WeakEntity,
    Window,
};
use gpui_component::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter, Rope,
};
use ssh_term_proto::db::{complete, lex, live::Live};

use crate::theme::{c, cur};
use crate::ui;

#[derive(Default)]
pub struct SqlHighlighter {
    toks: Vec<(Range<usize>, lex::Tok)>,
}

fn tok_style(t: lex::Tok) -> HighlightStyle {
    let th = cur();
    let color = |x: u32| HighlightStyle {
        color: Some(c(x)),
        ..Default::default()
    };
    match t {
        lex::Tok::Keyword => HighlightStyle {
            color: Some(c(th.ansi[13])),
            font_weight: Some(gpui::FontWeight::SEMIBOLD),
            ..Default::default()
        },
        lex::Tok::String => color(th.ansi[2]),
        lex::Tok::Number => color(th.ansi[3]),
        lex::Tok::Quoted => color(th.ansi[6]),
        lex::Tok::Comment => HighlightStyle {
            color: Some(c(th.overlay0)),
            font_style: Some(FontStyle::Italic),
            ..Default::default()
        },
        lex::Tok::Operator => color(th.subtext),
        _ => HighlightStyle::default(),
    }
}

impl InputHighlighter for SqlHighlighter {
    fn language(&self) -> SharedString {
        "sql".into()
    }
    fn update(
        &mut self,
        _edit: Option<InputEdit>,
        text: &Rope,
        _folding: bool,
        _w: &mut Window,
        _cx: &mut Context<EditorState>,
    ) {
        self.toks = lex::tokens(&text.to_string());
    }
    fn styles(
        &self,
        range: &Range<usize>,
        _resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let mut out: Vec<(Range<usize>, HighlightStyle)> = vec![];
        let mut at = range.start;
        let first = self.toks.partition_point(|(r, _)| r.end <= range.start);
        for (r, t) in &self.toks[first..] {
            if r.start >= range.end {
                break;
            }
            let (s, e) = (r.start.max(at), r.end.min(range.end));
            if s > at {
                out.push((at..s, HighlightStyle::default()));
            }
            if e > s {
                out.push((s..e, tok_style(*t)));
                at = e;
            }
        }
        if at < range.end {
            out.push((at..range.end, HighlightStyle::default()));
        }
        out
    }
    fn fold_ranges(&self, _text: &Rope) -> Vec<FoldRange> {
        vec![]
    }
}

pub fn install_highlighter(ed: &mut EditorState, cx: &mut Context<EditorState>) {
    ed.set_highlighter_factory(
        Rc::new(|lang: &str| {
            (lang == "sql")
                .then(|| Box::new(SqlHighlighter::default()) as Box<dyn InputHighlighter>)
        }),
        cx,
    );
}

/// What completion needs to know about the editor's connection; updated by the view.
#[derive(Default)]
pub struct CompCtx {
    pub live: Option<Arc<Live>>,
    pub rt: Option<tokio::runtime::Handle>,
    pub database: String,
    pub schema: Option<String>,
    pub cache: complete::Schema,
    /// Tables whose columns were requested (loaded or failed), so each is asked once.
    pub asked: std::collections::HashSet<String>,
}

pub type SharedComp = Rc<RefCell<CompCtx>>;

/// WHERE 输入框的补全：当前表的列名（带类型说明）与常用条件关键字。
pub type SharedCols = Rc<RefCell<Vec<(String, String)>>>;

const WHERE_KW: &[&str] = &[
    "AND", "OR", "NOT", "LIKE", "IN", "IS NULL", "IS NOT NULL", "BETWEEN", "ORDER BY", "LIMIT",
];

pub fn is_sql_trigger_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '.'
}

pub fn is_where_trigger_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

pub fn sql_items(text: &str, offset: usize, cache: &complete::Schema) -> (String, Vec<complete::Item>) {
    let offset = complete::clamp_char_boundary(text, offset);
    let (prefix, _) = complete::word_at(text, offset);
    let lower = !prefix.is_empty() && prefix.chars().all(|c| !c.is_ascii_uppercase());
    let items = complete::suggest(text, offset, cache)
        .into_iter()
        .map(|mut item| {
            if item.kind == complete::Kind::Keyword && lower {
                item.label = item.label.to_lowercase();
            }
            item
        })
        .collect();
    (prefix, items)
}

pub fn sql_missing_tables(
    text: &str,
    offset: usize,
    shared: &SharedComp,
) -> (
    Vec<String>,
    Option<Arc<Live>>,
    Option<tokio::runtime::Handle>,
    String,
    Option<String>,
) {
    let offset = complete::clamp_char_boundary(text, offset);
    let (_, qual) = complete::word_at(text, offset);
    let stmt = &text[lex::statement_at(text, offset)];
    let mut want: Vec<String> = complete::table_refs(stmt)
        .into_iter()
        .filter(|(t, a)| {
            qual.as_ref().is_none_or(|q| {
                a.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(q))
                    || t.eq_ignore_ascii_case(q)
            })
        })
        .map(|(t, _)| t)
        .collect();
    if let Some(q) = &qual {
        if want.is_empty() {
            want.push(q.clone());
        }
    }
    let mut s = shared.borrow_mut();
    want.retain(|t| {
        let k = t.to_lowercase();
        s.cache.tables.iter().any(|x| x.eq_ignore_ascii_case(t)) && s.asked.insert(k)
    });
    (
        want,
        s.live.clone(),
        s.rt.clone(),
        s.database.clone(),
        s.schema.clone(),
    )
}

pub fn where_items(
    text: &str,
    offset: usize,
    cols: &[(String, String)],
) -> (String, Vec<complete::Item>) {
    let range = complete::replace_range(text, offset);
    let raw = &text[range];
    let prefix = raw.to_lowercase();
    let lower = !prefix.is_empty() && !raw.chars().any(|c| c.is_ascii_uppercase());

    let mut prefix_cols = vec![];
    let mut sub_cols = vec![];
    for (name, ty) in cols {
        let low = name.to_lowercase();
        let item = complete::Item {
            label: name.clone(),
            kind: complete::Kind::Column,
            detail: ty.clone(),
        };
        if prefix.is_empty() || low.starts_with(&prefix) {
            prefix_cols.push(item);
        } else if low.contains(&prefix) {
            sub_cols.push(item);
        }
    }

    let mut items = prefix_cols;
    items.extend(sub_cols);
    if !prefix.is_empty() {
        for kw in WHERE_KW {
            if kw.to_lowercase().starts_with(&prefix) {
                items.push(complete::Item {
                    label: if lower {
                        kw.to_lowercase()
                    } else {
                        (*kw).to_string()
                    },
                    kind: complete::Kind::Keyword,
                    detail: String::new(),
                });
            }
        }
    }
    (raw.to_string(), items)
}

/// Caret-anchored floating popup positioned from the editor's current-frame prepaint geometry.
pub struct CaretPopup {
    editor: WeakEntity<EditorState>,
    build: Box<dyn Fn(Pixels, &mut Window, &mut App) -> AnyElement>,
    content: Option<AnyElement>,
}

impl CaretPopup {
    pub fn new(
        editor: WeakEntity<EditorState>,
        build: impl Fn(Pixels, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        Self {
            editor,
            build: Box::new(build),
            content: None,
        }
    }
}

impl Element for CaretPopup {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let layout_id = window.request_layout(Style::default(), [], cx);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        let Some(geometry) = editor.read(cx).prepaint_caret_geometry() else {
            return;
        };
        let viewport = window.viewport_size();
        let max_w = px((f32::from(viewport.width) - ui::EDGE_MARGIN * 2.).clamp(200., ui::POPOVER_MAX_W));
        let mut content = (self.build)(max_w, window, cx);
        let size = content.layout_as_root(
            Size {
                width: AvailableSpace::MaxContent,
                height: AvailableSpace::MaxContent,
            },
            window,
            cx,
        );

        let margin = px(ui::EDGE_MARGIN);
        let gap = px(4.);
        let caret_x = geometry.cursor_bounds().origin.x;
        let caret_top = geometry.cursor_bounds().origin.y + geometry.scroll_offset().y;
        let caret_bottom = caret_top + geometry.line_height();

        let max_x = (viewport.width - margin - size.width).max(margin);
        let x = (caret_x - gap).min(max_x).max(margin);

        let below_y = caret_bottom + gap;
        let above_y = caret_top - gap - size.height;
        let y = if below_y + size.height > viewport.height - margin && above_y >= margin {
            above_y
        } else {
            let max_y = (viewport.height - margin - size.height).max(margin);
            below_y.min(max_y).max(margin)
        };

        content.prepaint_at(Point::new(x.round(), y.round()), window, cx);
        self.content = Some(content);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(content) = self.content.as_mut() {
            content.paint(window, cx);
        }
    }
}

impl IntoElement for CaretPopup {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

pub fn render_comp_menu(
    items: &[complete::Item],
    prefix: &str,
    sel: usize,
    scroll: &ScrollHandle,
    font_size: f32,
    max_w: Pixels,
    on_pick: impl Fn(usize, &mut Window, &mut App) + 'static,
    on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let th = cur();
    let on_pick = Rc::new(on_pick);
    let label_lh = ui::lh(font_size);
    let detail_fs = ui::fs_small();
    let detail_lh = ui::lh(detail_fs);

    let mut list = div()
        .id("db-comp-list")
        .max_h(px(280.))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .flex()
        .flex_col()
        .gap(px(2.));

    for (i, item) in items.iter().enumerate() {
        let (kind_tag, kind_col) = match item.kind {
            complete::Kind::Table => ("T", c(th.accent)),
            complete::Kind::Column => ("C", c(th.success)),
            complete::Kind::Keyword => ("K", c(th.ansi[13])),
        };
        let highlights: Vec<(Range<usize>, HighlightStyle)> =
            complete::match_range(&item.label, prefix)
                .into_iter()
                .map(|r| {
                    (
                        r,
                        HighlightStyle {
                            color: Some(c(th.accent)),
                            font_weight: Some(FontWeight::SEMIBOLD),
                            ..Default::default()
                        },
                    )
                })
                .collect();
        let on_pick = on_pick.clone();
        let row = div()
            .id(("db-comp-item", i))
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .py(px(4.))
            .rounded(px(ui::R_MD))
            .cursor_pointer()
            .whitespace_nowrap()
            .when(i == sel, |d| d.bg(crate::theme::selected_bg()))
            .when(i != sel, |d| d.hover(|d| d.bg(crate::theme::hover_bg())))
            .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                on_pick(i, window, cx);
                cx.stop_propagation();
            })
            .child(
                div()
                    .size(px(18.))
                    .flex_shrink_0()
                    .rounded(px(ui::R_SM))
                    .bg(kind_col.opacity(0.15))
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_family(ui::mono_family())
                    .text_size(px(ui::fs_caption()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(kind_col)
                    .child(kind_tag),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .font_family(ui::mono_family())
                    .text_size(px(font_size))
                    .line_height(px(label_lh))
                    .text_color(c(th.text))
                    .child(StyledText::new(item.label.clone()).with_highlights(highlights)),
            )
            .when(!item.detail.is_empty(), |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .pl(px(8.))
                        .text_size(px(detail_fs))
                        .line_height(px(detail_lh))
                        .text_color(c(th.subtext))
                        .child(item.detail.clone()),
                )
            });
        list = list.child(row);
    }

    ui::popover()
        .id("db-comp-menu")
        .occlude()
        .p(px(4.))
        .min_w(px(240.))
        .max_w(max_w)
        .on_mouse_down_out(move |_, window, cx| on_dismiss(window, cx))
        .child(list)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_items_formats_keywords_and_preserves_table_case() {
        let schema = complete::Schema {
            tables: vec!["T_REPORT_SEAL".into(), "T_REPORT_EVENT_OUTBOX".into()],
            ..Default::default()
        };
        let (prefix, items) = sql_items("se", 2, &schema);
        assert_eq!(prefix, "se");
        assert!(items
            .iter()
            .any(|i| i.kind == complete::Kind::Keyword && i.label == "select"));

        let (prefix_upper, items_upper) = sql_items("SE", 2, &schema);
        assert_eq!(prefix_upper, "SE");
        assert!(items_upper
            .iter()
            .any(|i| i.kind == complete::Kind::Keyword && i.label == "SELECT"));

        let q = "select * from T_REPORT_";
        let (prefix_tbl, items_tbl) = sql_items(q, q.len(), &schema);
        assert_eq!(prefix_tbl, "T_REPORT_");
        assert_eq!(items_tbl.len(), 2);
        assert_eq!(items_tbl[0].label, "T_REPORT_SEAL");
        assert_eq!(items_tbl[1].label, "T_REPORT_EVENT_OUTBOX");
    }

    #[test]
    fn where_items_orders_prefix_before_substring_and_keywords() {
        let cols = vec![
            ("created_at".into(), "timestamp".into()),
            ("user_id".into(), "bigint".into()),
            ("id".into(), "bigint".into()),
        ];
        let (prefix, items) = where_items("id", 2, &cols);
        assert_eq!(prefix, "id");
        assert_eq!(
            items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
            vec!["id", "user_id"]
        );

        let (prefix_kw, items_kw) = where_items("user_id = 1 an", 14, &cols);
        assert_eq!(prefix_kw, "an");
        assert_eq!(items_kw.len(), 1);
        assert_eq!(items_kw[0].kind, complete::Kind::Keyword);
        assert_eq!(items_kw[0].label, "and");
    }
}
