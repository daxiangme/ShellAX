//! One terminal pane: input handling, selection/clipboard, mouse reporting, scrollback,
//! autosuggestion and agent detection. Painting is split into two child entities so that
//! a cursor blink repaints only the cursor layer while the grid is replayed from GPUI's
//! view cache (`Entity::cached`).
use gpui::AnimationExt as _;
use ssh_term_proto::i18n::{t, tf};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::TermMode;
use gpui::{
    canvas, div, fill, point, prelude::*, px, size, Bounds, ClipboardItem, Context, Entity,
    ExternalPaths, FocusHandle, Font, FontWeight, Hsla, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, ScrollDelta, ScrollWheelEvent, ShapedLine, SharedString,
    StrikethroughStyle, StyleRefinement, Subscription, TextAlign, TextRun, UnderlineStyle, Window,
};
use gpui_component::input::{InputEvent, InputState};
use ssh_term_proto::agent::{self, AgentState, DetectionInput, Manifest};
use ssh_term_proto::boxdraw;
use ssh_term_proto::policy::{self, Effect, Risk};
use ssh_term_proto::ssh::SshTarget;
use ssh_term_proto::suggest::{
    cwd_matches, DirFile, History, InputTracker, Key, MatchSource, SnippetCandidate, SuggestCtx,
    SuggestOptions,
};
use ssh_term_proto::term::{
    CommandMark, HintItem, PathHit, SearchMatch, SearchOpts, Session, Size,
};

use crate::theme::{c, cur, scheme, term_color, Scheme, Theme};
use crate::ui;
use crate::{config, font_size, line_h};

const SCROLLBAR_W: f32 = 8.0;

/// Horizontal breathing padding for terminal content: wider than vertical `pad` (Herdr/Ghostty
/// rhythm) so text never feels cramped against the sheet edges, while scaling with user setting.
fn term_pad_x(pad_y: f32) -> f32 {
    if pad_y <= 0.5 {
        0.0
    } else {
        (pad_y * 1.75).round().max(14.0).min(48.0)
    }
}

/// Pixels the scrollbar takes from the cell grid.
///
/// The bar is painted in the rightmost `SCROLLBAR_W` px. Right padding already
/// covers that strip when it is at least that wide, so those columns stay in
/// the grid. With thinner padding, only the uncovered part is reserved, and
/// only while a bar is drawn (the active grid has scrollback; the alternate
/// screen's grid does not).
fn scrollbar_reserve(pad: f32, history: usize) -> f32 {
    if history == 0 {
        0.0
    } else {
        (SCROLLBAR_W - pad).max(0.0)
    }
}

// ---------------------------------------------------------------- perf counters (PERF_LOG=1)
pub static GRID_PAINTS: AtomicU64 = AtomicU64::new(0);
pub static ROWS_BUILT: AtomicU64 = AtomicU64::new(0);
pub static CURSOR_PAINTS: AtomicU64 = AtomicU64::new(0);

/// Terminal font: primary family + fallback chain, ligatures off (calt/liga/dlig = 0).
pub fn mono_font(bold: bool, italic: bool) -> Font {
    let st = config::get();
    let fc = &st.font;
    let mut f = gpui::font(SharedString::from(fc.family.clone()));
    if !fc.ligatures {
        f.features = gpui::FontFeatures(Arc::new(vec![
            ("calt".into(), 0),
            ("liga".into(), 0),
            ("dlig".into(), 0),
        ]));
    }
    f.fallbacks = Some(gpui::FontFallbacks(Arc::new(fc.fallbacks.clone())));
    f.weight = if bold {
        FontWeight::BOLD
    } else {
        match fc.weight.as_str() {
            "light" => FontWeight::LIGHT,
            "medium" => FontWeight::MEDIUM,
            _ => FontWeight::NORMAL,
        }
    };
    if italic {
        f.style = gpui::FontStyle::Italic;
    }
    f
}

#[derive(Clone, PartialEq)]
struct Style {
    fg: Hsla,
    bold: bool,
    italic: bool,
    underline: Option<UnderlineStyle>,
    strike: bool,
}

fn text_run(len: usize, s: &Style) -> TextRun {
    TextRun {
        len,
        font: mono_font(s.bold, s.italic),
        color: s.fg,
        background_color: None,
        underline: s.underline,
        strikethrough: s.strike.then(|| StrikethroughStyle {
            thickness: px(1.),
            color: Some(s.fg),
        }),
    }
}
fn plain_run(len: usize, fg: Hsla) -> TextRun {
    text_run(
        len,
        &Style {
            fg,
            bold: false,
            italic: false,
            underline: None,
            strike: false,
        },
    )
}

/// What a pane connects to (used to open more panes of the same kind).
#[derive(Clone)]
#[allow(clippy::large_enum_variant)] // one per pane
pub enum Spec {
    Local,
    Ssh(SshTarget),
}
impl Spec {
    pub fn history_key(&self) -> String {
        match self {
            Spec::Local => "local".into(),
            Spec::Ssh(t) => t.label(),
        }
    }
}

type RowCache = (Option<CacheKey>, Vec<Option<RowPaint>>);

/// Buffer coordinate: grid line (negative = scrollback) and column.
type BPoint = (i32, usize);

/// State shared by the pane and its two paint layers.
#[derive(Default)]
pub struct PaintState {
    /// Debounces / freezes PTY resizes during animations and drags.
    pub gate: crate::motion::SizeGate,
    pub cell_w: f32,
    pub pad: f32,
    pub origin: gpui::Point<Pixels>,
    pub bounds: Bounds<Pixels>,
    pub focused: bool,
    pub blink_on: bool,
    pub suggestion: Option<String>,
    /// IME composition text (pre-edit), drawn at the cursor and underlined until committed.
    pub preedit: Option<String>,
    pub sel: Option<(BPoint, BPoint)>,
    /// rectangular (Alt+drag) selection
    pub sel_block: bool,
    pub hover_link: Option<(i32, usize, usize)>,
    /// Full-buffer terminal search matches and active match index for grid & scrollbar painting.
    pub search_matches: Vec<SearchMatch>,
    pub search_cur: Option<usize>,
}

// ---------------------------------------------------------------- grid layer (cached)
struct RowPaint {
    bgs: Vec<(usize, usize, Hsla)>,
    text: Option<ShapedLine>,
    wide: Vec<(usize, ShapedLine)>,
    boxes: Vec<(usize, char, Hsla)>,
}

#[derive(PartialEq, Clone)]
struct CacheKey {
    cols: usize,
    rows: usize,
    theme: SharedString,
    cw: u32,
    gen: u64,
    offset: usize,
    sel: Option<(BPoint, BPoint)>,
    block: bool,
    hover: Option<(i32, usize, usize)>,
}

pub struct GridLayer {
    session: Option<Arc<Session>>,
    st: Rc<RefCell<PaintState>>,
    cache: Rc<RefCell<RowCache>>,
    /// Decoded inline images by placement id.
    images: Rc<RefCell<std::collections::HashMap<u64, Option<Arc<gpui::RenderImage>>>>>,
}

/// Inline image → gpui frame (BGRA).
fn render_image(img: &ssh_term_proto::graphics::Image) -> Option<Arc<gpui::RenderImage>> {
    use ssh_term_proto::graphics::Pixels as P;
    let mut rgba = match &img.pixels {
        P::Rgba { w, h, data } => image::RgbaImage::from_raw(*w, *h, data.clone())?,
        P::Png(b) => image::load_from_memory_with_format(b, image::ImageFormat::Png)
            .ok()?
            .to_rgba8(),
    };
    for p in rgba.pixels_mut() {
        p.0.swap(0, 2);
    }
    Some(Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
        rgba,
    )])))
}

/// One char per column (wide-char spacers become spaces) so string offsets equal columns.
fn row_chars(
    g: &alacritty_terminal::grid::Grid<alacritty_terminal::term::cell::Cell>,
    line: i32,
) -> String {
    let r = &g[Line(line)];
    (0..g.columns())
        .map(|c| {
            let cell = &r[Column(c)];
            if cell.c == '\0'
                || cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                ' '
            } else {
                cell.c
            }
        })
        .collect()
}

fn in_sel(sel: Option<(BPoint, BPoint)>, block: bool, p: BPoint) -> bool {
    ssh_term_proto::term::in_selection(sel, p, block)
}

impl Render for GridLayer {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session.clone();
        let st = self.st.clone();
        let st2 = self.st.clone();
        let cache = self.cache.clone();
        let images = self.images.clone();
        let th = cur();
        let sc = scheme();
        canvas(
            move |bounds, window, _cx| {
                let ts = window.text_system();
                let fid = ts.resolve_font(&mono_font(false, false));
                let cw = ts
                    .advance(fid, px(font_size()), 'M')
                    .map(|a| f32::from(a.width))
                    .unwrap_or(8.0);
                let mh = f32::from(ts.ascent(fid, px(font_size())))
                    + f32::from(ts.descent(fid, px(font_size()))).abs();
                if mh.is_finite() && mh > 0.0 {
                    crate::FONT_METRIC_H.store(mh.to_bits(), Ordering::Relaxed);
                }
                let pad = crate::term_pad();
                let pad_x = term_pad_x(pad);
                // Drop the term lock before resize(); that path locks the term again.
                let history = session
                    .as_ref()
                    .map(|s| s.term.lock().unwrap().grid().history_size())
                    .unwrap_or(0);
                let reserve = scrollbar_reserve(pad_x, history);
                let mut s = st.borrow_mut();
                s.cell_w = cw;
                s.pad = pad;
                s.bounds = bounds;
                s.origin = bounds.origin + point(px(pad_x), px(pad));
                let cols = ((f32::from(bounds.size.width) - 2.0 * pad_x - reserve) / cw)
                    .floor()
                    .max(10.0) as usize;
                let rows = ((f32::from(bounds.size.height) - 2.0 * pad) / line_h())
                    .floor()
                    .max(3.0) as usize;
                if let Some(sess) = &session {
                    // one resize after animations / drags settle, not one per frame
                    let cur = sess.size();
                    if let Some((c2, r2)) = s.gate.poll(
                        (cols, rows),
                        (cur.cols, cur.rows),
                        crate::motion::layout_busy(),
                        std::time::Instant::now(),
                    ) {
                        sess.resize(Size { cols: c2, rows: r2 });
                    }
                    if s.gate.waiting() {
                        window.request_animation_frame();
                    }
                    *sess.cell_px.lock().unwrap() =
                        (cw * window.scale_factor(), line_h() * window.scale_factor());
                }
                session
            },
            move |bounds, session, window, cx| {
                GRID_PAINTS.fetch_add(1, Ordering::Relaxed);
                let lh = line_h();
                // 仅在独立使用（非标准半透卡片）或有需要时才画背景；默认底色由外层 content_card 的 theme::card_bg()
                // 统一绘制一次，避免三层 alpha 叠涂把半透背景变成实心。
                let _ = bounds;
                let Some(s) = session else { return };
                let st = st2.borrow();
                let (cw, origin, sel, block, hover, search_matches, search_cur) = (
                    st.cell_w,
                    st.origin,
                    st.sel,
                    st.sel_block,
                    st.hover_link,
                    st.search_matches.clone(),
                    st.search_cur,
                );
                drop(st);
                let mut term = s.term.lock().unwrap();
                let (ncols, nrows, offset, history, in_alt) = {
                    let g = term.grid();
                    (
                        g.columns(),
                        g.screen_lines(),
                        g.display_offset(),
                        g.history_size(),
                        term.mode().contains(TermMode::ALT_SCREEN),
                    )
                };
                let key = CacheKey {
                    cols: ncols,
                    rows: nrows,
                    theme: format!("{}+{}", th.name, sc.name).into(),
                    cw: cw.to_bits(),
                    gen: config::generation(),
                    offset,
                    sel,
                    block,
                    hover,
                };
                let mut cache = cache.borrow_mut();
                let full = cache.0.as_ref() != Some(&key) || offset != 0;
                let mut dirty = vec![full; nrows];
                if !full {
                    match term.damage() {
                        alacritty_terminal::term::TermDamage::Full => {
                            dirty.iter_mut().for_each(|d| *d = true)
                        }
                        alacritty_terminal::term::TermDamage::Partial(it) => {
                            for d in it {
                                if d.line < nrows {
                                    dirty[d.line] = true;
                                }
                            }
                        }
                    }
                }
                term.reset_damage();
                if full {
                    cache.0 = Some(key);
                    cache.1.clear();
                }
                cache.1.resize_with(nrows, || None);
                let g = term.grid();
                for (l, &d) in dirty.iter().enumerate().take(nrows) {
                    if d || cache.1[l].is_none() {
                        let line = l as i32 - offset as i32;
                        cache.1[l] = Some(build_row(
                            g, line, ncols, &th, &sc, sel, block, hover, cw, window,
                        ));
                        ROWS_BUILT.fetch_add(1, Ordering::Relaxed);
                    }
                }
                drop(term);
                for (l, row) in cache.1.iter().enumerate() {
                    let Some(row) = row else { continue };
                    let y = origin.y + px(l as f32 * lh);
                    for &(a, b, col) in &row.bgs {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(origin.x + px(a as f32 * cw), y),
                                size(px((b - a) as f32 * cw), px(lh)),
                            ),
                            col,
                        ));
                    }
                    if !search_matches.is_empty() {
                        let line = l as i32 - offset as i32;
                        let mut mi = search_matches.partition_point(|m| m.start.0 < line);
                        while mi < search_matches.len() && search_matches[mi].start.0 == line {
                            let m = search_matches[mi];
                            let col_start = m.start.1.min(ncols);
                            let col_end = (m.end.1 + 1).min(ncols);
                            if col_end > col_start {
                                let hl_col = if search_cur == Some(mi) {
                                    c(th.warning).opacity(0.62)
                                } else {
                                    c(th.warning).opacity(0.26)
                                };
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(origin.x + px(col_start as f32 * cw), y),
                                        size(px((col_end - col_start) as f32 * cw), px(lh)),
                                    ),
                                    hl_col,
                                ));
                            }
                            mi += 1;
                        }
                    }
                    if let Some(t) = &row.text {
                        let _ = t.paint(
                            point(origin.x, y),
                            px(lh),
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }
                    for (col, t) in &row.wide {
                        let w = f32::from(t.width).min(2.0 * cw);
                        let _ = t.paint(
                            point(origin.x + px(*col as f32 * cw + (2.0 * cw - w) / 2.0), y),
                            px(lh),
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }
                    for &(col, ch, color) in &row.boxes {
                        paint_box(
                            window,
                            ch,
                            origin.x + px(col as f32 * cw),
                            origin.x + px((col + 1) as f32 * cw),
                            y,
                            lh,
                            color,
                        );
                    }
                }
                // OSC 133 command status dots in the left padding gutter for completed prompts (normal screen only).
                let gutter_margin = f32::from(origin.x - bounds.origin.x);
                let dot_sz = 4.0f32;
                if !in_alt && gutter_margin >= dot_sz {
                    let vis_top_abs = history.saturating_sub(offset);
                    let vis_end_abs = vis_top_abs.saturating_add(nrows);
                    let dots: Vec<(usize, bool)> = {
                        let marks = s.cmd_marks.lock().unwrap();
                        marks
                            .iter()
                            .filter_map(|m| {
                                let code = m.exit_code?;
                                if m.prompt_abs_line >= vis_top_abs
                                    && m.prompt_abs_line < vis_end_abs
                                {
                                    Some((m.prompt_abs_line - vis_top_abs, code == 0))
                                } else {
                                    None
                                }
                            })
                            .collect()
                    };
                    if !dots.is_empty() {
                        let dot_x = bounds.origin.x + px((gutter_margin - dot_sz) * 0.5);
                        for (row_idx, ok) in dots {
                            let dot_y = origin.y + px(row_idx as f32 * lh + (lh - dot_sz) * 0.5);
                            let dot_col = if ok { c(th.success) } else { c(th.error) }.opacity(0.85);
                            window.paint_quad(
                                fill(
                                    Bounds::new(
                                        point(dot_x, dot_y),
                                        size(px(dot_sz), px(dot_sz)),
                                    ),
                                    dot_col,
                                )
                                .corner_radii(px(dot_sz * 0.5)),
                            );
                        }
                    }
                }
                // Inline Sixel/Kitty images at their anchored rows (natural pixel size).
                let placed = s.images.lock().unwrap().clone();
                if !placed.is_empty() {
                    let hist_now = s.term.lock().unwrap().grid().history_size() as i64;
                    let mut cache = images.borrow_mut();
                    let sf = window.scale_factor();
                    for p in &placed {
                        let line = p.row - hist_now + offset as i64;
                        if line + p.rows as i64 <= 0 || line >= nrows as i64 {
                            continue;
                        }
                        let Some(ri) = cache
                            .entry(p.id)
                            .or_insert_with(|| render_image(&p.image))
                            .clone()
                        else {
                            continue;
                        };
                        let (w, h) = p.image.size();
                        let ib = Bounds::new(
                            point(
                                origin.x + px(p.col as f32 * cw),
                                origin.y + px(line as f32 * lh),
                            ),
                            size(px(w as f32 / sf), px(h as f32 / sf)),
                        );
                        let _ =
                            window.paint_image(bounds, ib, gpui::Corners::default(), ri, 0, false);
                    }
                }
                // scrollbar (only when there is scrollback)
                if history > 0 {
                    let track_h = (f32::from(bounds.size.height) - 8.0).max(1.0);
                    let total = (history + nrows).max(1) as f32;
                    let thumb_h = (nrows as f32 / total * track_h).max(24.0);
                    let top = (history - offset) as f32 / history as f32 * (track_h - thumb_h);
                    let x = bounds.origin.x + bounds.size.width - px(SCROLLBAR_W);
                    // subtle search match ticks on the scrollbar track
                    if !search_matches.is_empty() {
                        let cur_line = search_cur
                            .and_then(|i| search_matches.get(i))
                            .map(|m| m.start.0);
                        let mut last_line = None;
                        for m in &search_matches {
                            if last_line == Some(m.start.0) {
                                continue;
                            }
                            last_line = Some(m.start.0);
                            let abs_line = (m.start.0 + history as i32).max(0) as f32;
                            let frac = (abs_line / total).clamp(0.0, 1.0);
                            let ty = bounds.origin.y + px(4.0 + frac * (track_h - 2.0).max(0.0));
                            let is_cur = cur_line == Some(m.start.0);
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(x + px(1.), ty),
                                    size(px(SCROLLBAR_W - 3.), px(2.)),
                                ),
                                c(th.warning).opacity(if is_cur { 0.95 } else { 0.55 }),
                            ));
                        }
                    }
                    let alpha = if offset > 0 { 0.75 } else { 0.35 };
                    window.paint_quad(
                        fill(
                            Bounds::new(
                                point(x + px(1.), bounds.origin.y + px(4. + top)),
                                size(px(SCROLLBAR_W - 3.), px(thumb_h)),
                            ),
                            c(th.overlay1).opacity(alpha),
                        )
                        .corner_radii(px(3.)),
                    );
                }
            },
        )
        .size_full()
    }
}

fn paint_box(
    window: &mut Window,
    ch: char,
    x: Pixels,
    x_next: Pixels,
    y: Pixels,
    lh: f32,
    color: Hsla,
) {
    // snap the cell to whole pixels; width from the next cell's edge so neighbours tile without gaps
    let (x0, x1, y) = (
        f32::from(x).round(),
        f32::from(x_next).round(),
        f32::from(y).round(),
    );
    let Some(prims) = boxdraw::prims(ch, x1 - x0, lh) else {
        return;
    };
    for (rx, ry, w, h, a) in boxdraw::to_rects(&prims, lh) {
        window.paint_quad(fill(
            Bounds::new(point(px(x0 + rx), px(y + ry)), size(px(w), px(h))),
            color.opacity(a),
        ));
    }
}

thread_local! {
    static HL_RULES: RefCell<(u64, Rc<Vec<ssh_term_proto::highlight::Rule>>)> = RefCell::new((u64::MAX, Rc::new(vec![])));
}
/// Compiled keyword-highlight rules for the current settings generation.
fn hl_rules() -> Rc<Vec<ssh_term_proto::highlight::Rule>> {
    let gen = config::generation();
    HL_RULES.with(|h| {
        let mut h = h.borrow_mut();
        if h.0 != gen {
            let cfg = config::get();
            let rules = if cfg.terminal.keyword_highlight {
                ssh_term_proto::highlight::compile(
                    cfg.terminal
                        .highlights
                        .iter()
                        .map(|r| (r.pattern.as_str(), r.color.as_str(), r.bold)),
                )
                .0
            } else {
                vec![]
            };
            *h = (gen, Rc::new(rules));
        }
        h.1.clone()
    })
}
type HlCell = Option<(ssh_term_proto::highlight::Color, bool)>;
/// Per-column highlight (colour, bold) for a grid row; wide-char spacers are skipped so CJK
/// keywords match.
fn row_highlights(
    row: &alacritty_terminal::grid::Row<alacritty_terminal::term::cell::Cell>,
    ncols: usize,
) -> Vec<HlCell> {
    let rules = hl_rules();
    if rules.is_empty() {
        return vec![];
    }
    let (mut chars, mut cols) = (Vec::with_capacity(ncols), Vec::with_capacity(ncols));
    for col in 0..ncols {
        let cell = &row[Column(col)];
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        chars.push(if cell.c == '\0' { ' ' } else { cell.c });
        cols.push(col);
    }
    let mut out: Vec<HlCell> = vec![None; ncols];
    for (a, b, ri) in ssh_term_proto::highlight::spans(&rules, &chars) {
        let (c0, c1) = (cols[a], if b < cols.len() { cols[b] } else { ncols });
        for o in &mut out[c0..c1] {
            *o = Some((rules[ri].color, rules[ri].bold));
        }
    }
    out
}
fn hl_color(th: &Theme, col: ssh_term_proto::highlight::Color) -> Hsla {
    use ssh_term_proto::highlight::Color as H;
    c(match col {
        H::Error => th.error,
        H::Warning => th.warning,
        H::Success => th.success,
        H::Info => th.info,
        H::Accent => th.accent,
        H::Rgb(v) => v,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_row(
    g: &alacritty_terminal::grid::Grid<alacritty_terminal::term::cell::Cell>,
    line: i32,
    ncols: usize,
    th: &Theme,
    sc: &Scheme,
    sel: Option<(BPoint, BPoint)>,
    block: bool,
    hover: Option<(i32, usize, usize)>,
    cw: f32,
    window: &mut Window,
) -> RowPaint {
    let row = &g[Line(line)];
    let base = c(sc.bg);
    let mut text = String::new();
    let mut runs: Vec<TextRun> = Vec::new();
    let mut last_style: Option<Style> = None;
    let mut wide_raw: Vec<(usize, String, Style)> = Vec::new();
    let mut boxes = Vec::new();
    let mut bgs = Vec::new();
    let mut bg_start = 0usize;
    let mut bg_cur: Option<Hsla> = None;
    let hl = row_highlights(row, ncols);
    let mut push = |text: &mut String, runs: &mut Vec<TextRun>, ch: char, st: &Style| {
        let len = ch.len_utf8();
        text.push(ch);
        if last_style.as_ref() == Some(st) {
            runs.last_mut().unwrap().len += len;
        } else {
            runs.push(text_run(len, st));
            last_style = Some(st.clone());
        }
    };
    for col in 0..=ncols {
        let mut bg = base;
        if col < ncols {
            let cell = &row[Column(col)];
            let mut fg = term_color(sc, cell.fg, true);
            bg = term_color(sc, cell.bg, false);
            if cell.flags.contains(Flags::DIM) {
                fg = fg.opacity(0.65);
            }
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if in_sel(sel, block, (line, col)) {
                bg = c(sc.selection);
                if let Some(sf) = sc.selection_fg {
                    fg = c(sf);
                }
            }
            let link = cell.hyperlink().is_some();
            let hovered = hover.is_some_and(|(l, a, b)| l == line && col >= a && col < b);
            let ucolor = cell
                .underline_color()
                .map(|u| term_color(sc, u, true))
                .unwrap_or(fg);
            let underline = if cell.flags.intersects(Flags::ALL_UNDERLINES) || hovered {
                Some(UnderlineStyle {
                    thickness: px(if cell.flags.contains(Flags::DOUBLE_UNDERLINE) {
                        2.
                    } else {
                        1.
                    }),
                    color: Some(ucolor),
                    wavy: cell.flags.contains(Flags::UNDERCURL),
                })
            } else if link {
                Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(ucolor.opacity(0.7)),
                    wavy: false,
                })
            } else {
                None
            };
            let mut hl_bold = false;
            if let Some((color, b)) = hl.get(col).cloned().flatten() {
                if !in_sel(sel, block, (line, col)) && !cell.flags.contains(Flags::INVERSE) {
                    fg = hl_color(th, color);
                    hl_bold = b;
                }
            }
            let st = Style {
                fg,
                bold: hl_bold || cell.flags.contains(Flags::BOLD),
                italic: cell.flags.contains(Flags::ITALIC),
                underline,
                strike: cell.flags.contains(Flags::STRIKEOUT),
            };
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            } else if cell.flags.contains(Flags::WIDE_CHAR) {
                let mut gs = String::new();
                gs.push(cell.c);
                if let Some(z) = cell.zerowidth() {
                    gs.extend(z.iter());
                }
                wide_raw.push((col, gs, st.clone()));
                push(&mut text, &mut runs, ' ', &st);
                push(&mut text, &mut runs, ' ', &st);
            } else if boxdraw::is_custom(cell.c)
                && boxdraw::prims(cell.c, cw, 16.0).is_some()
                && !cell.flags.contains(Flags::HIDDEN)
            {
                boxes.push((col, cell.c, fg));
                push(&mut text, &mut runs, ' ', &st);
            } else {
                let ch = if cell.flags.contains(Flags::HIDDEN) || cell.c == '\0' {
                    ' '
                } else {
                    cell.c
                };
                push(&mut text, &mut runs, ch, &st);
            }
        }
        let bg_opt = (bg != base && col < ncols).then_some(bg);
        if col == ncols || bg_opt != bg_cur {
            if let Some(b) = bg_cur {
                bgs.push((bg_start, col, b));
            }
            bg_cur = bg_opt;
            bg_start = col;
        }
    }
    let has_deco = runs
        .iter()
        .any(|r| r.underline.is_some() || r.strikethrough.is_some());
    let shaped = (!text.trim_end().is_empty() || has_deco).then(|| {
        window
            .text_system()
            .shape_line(text.into(), px(font_size()), &runs, Some(px(cw)))
    });
    let wide = wide_raw
        .into_iter()
        .map(|(col, gs, st)| {
            (
                col,
                window.text_system().shape_line(
                    gs.clone().into(),
                    px(font_size()),
                    &[text_run(gs.len(), &st)],
                    None,
                ),
            )
        })
        .collect();
    RowPaint {
        bgs,
        text: shaped,
        wide,
        boxes,
    }
}

// ---------------------------------------------------------------- cursor + suggestion layer
/// Display width in terminal cells (`0`, `1`, or `2`) for inline ghost text and IME preedit.
fn char_cell_width(ch: char) -> usize {
    let cp = ch as u32;
    if ch.is_control()
        || matches!(
            cp,
            0x0300..=0x036F
                | 0x1AB0..=0x1AFF
                | 0x1DC0..=0x1DFF
                | 0x200B..=0x200F
                | 0x202A..=0x202E
                | 0x2060..=0x206F
                | 0x20D0..=0x20FF
                | 0xFE00..=0xFE0F
                | 0xFE20..=0xFE2F
                | 0xE0100..=0xE01EF
        )
    {
        return 0;
    }
    if matches!(
        cp,
        0x1100..=0x115F
            | 0x231A..=0x231B
            | 0x2329..=0x232A
            | 0x23E9..=0x23F3
            | 0x23F8..=0x23FA
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0xA4CF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7FF
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F004
            | 0x1F0CF
            | 0x1F18E
            | 0x1F191..=0x1F19A
            | 0x1F200..=0x1F2FF
            | 0x1F300..=0x1F64F
            | 0x1F680..=0x1F6FF
            | 0x1F900..=0x1F9FF
            | 0x1FA70..=0x1FAFF
            | 0x20000..=0x3FFFD
    ) {
        return 2;
    }
    1
}

#[derive(Debug, PartialEq, Eq)]
struct SuggestionRow {
    row: usize,
    start_col: usize,
    narrow_text: String,
    wide: Vec<(usize, String)>,
}

/// Lay out inline ghost suggestion text across terminal grid rows, separating 2-cell wide glyphs
/// into `wide` (painted individually without `force_width = cw`) and keeping 1-cell narrow glyphs
/// in `narrow_text` with two placeholder spaces per wide cell.
fn layout_suggestion(
    sug: &str,
    start_col: usize,
    start_row: usize,
    ncols: usize,
    nrows: usize,
) -> Vec<SuggestionRow> {
    if ncols == 0 || nrows == 0 || start_row >= nrows {
        return Vec::new();
    }
    let mut rows = Vec::new();
    let mut row = start_row;
    let mut col = start_col;
    let mut chunk_start = start_col;
    let mut narrow_text = String::new();
    let mut wide: Vec<(usize, String)> = Vec::new();
    let mut last_was_wide = false;

    for ch in sug.chars() {
        if ch == '\n' || ch == '\r' {
            break;
        }
        let w = char_cell_width(ch);
        if w == 0 {
            if last_was_wide {
                if let Some((_, gs)) = wide.last_mut() {
                    gs.push(ch);
                }
            } else if !narrow_text.is_empty() {
                narrow_text.push(ch);
            }
            continue;
        }
        if w == 2 && ncols < 2 {
            break;
        }
        if col + w > ncols {
            if !narrow_text.is_empty() || !wide.is_empty() {
                rows.push(SuggestionRow {
                    row,
                    start_col: chunk_start,
                    narrow_text: std::mem::take(&mut narrow_text),
                    wide: std::mem::take(&mut wide),
                });
            }
            row += 1;
            col = 0;
            chunk_start = 0;
            if row >= nrows {
                break;
            }
        }
        if w == 2 {
            wide.push((col, ch.to_string()));
            narrow_text.push_str("  ");
            col += 2;
            last_was_wide = true;
        } else {
            narrow_text.push(ch);
            col += 1;
            last_was_wide = false;
        }
    }
    if row < nrows && (!narrow_text.is_empty() || !wide.is_empty()) {
        rows.push(SuggestionRow {
            row,
            start_col: chunk_start,
            narrow_text,
            wide,
        });
    }
    rows
}

pub struct CursorLayer {
    session: Option<Arc<Session>>,
    st: Rc<RefCell<PaintState>>,
}

impl Render for CursorLayer {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session.clone();
        let st = self.st.clone();
        let th = cur();
        let sc = scheme();
        canvas(
            |_, _, _| {},
            move |_bounds, _, window, cx| {
                CURSOR_PAINTS.fetch_add(1, Ordering::Relaxed);
                let Some(s) = session else { return };
                let st = st.borrow();
                let (cw, origin, lh) = (st.cell_w, st.origin, line_h());
                let t = s.term.lock().unwrap();
                let g = t.grid();
                if g.display_offset() != 0 {
                    return;
                }
                let cursor = g.cursor.point;
                let (ncols, nrows) = (g.columns(), g.screen_lines());
                // IME pre-edit: normal text colour, underlined, over the cursor cell(s)
                if let Some(pe) = st.preedit.as_ref().filter(|p| !p.is_empty()) {
                    let x = origin.x + px(cursor.column.0 as f32 * cw);
                    let y = origin.y + px(cursor.line.0.max(0) as f32 * lh);
                    let cells: usize = pe.chars().map(char_cell_width).sum();
                    window.paint_quad(fill(
                        Bounds::new(point(x, y), size(px(cells as f32 * cw), px(lh))),
                        c(sc.bg),
                    ));
                    let sh = window.text_system().shape_line(
                        pe.clone().into(),
                        px(font_size()),
                        &[plain_run(pe.len(), c(sc.fg))],
                        None,
                    );
                    let _ = sh.paint(point(x, y), px(lh), TextAlign::Left, None, window, cx);
                    window.paint_quad(fill(
                        Bounds::new(
                            point(x, y + px(lh - 2.)),
                            size(px(cells as f32 * cw), px(1.5)),
                        ),
                        c(th.accent),
                    ));
                    return;
                }
                // suggestion: grey text from the cursor, wrapping onto following rows
                if let Some(sug) = &st.suggestion {
                    for sr in layout_suggestion(
                        sug,
                        cursor.column.0,
                        cursor.line.0.max(0) as usize,
                        ncols,
                        nrows,
                    ) {
                        let y = origin.y + px(sr.row as f32 * lh);
                        if !sr.narrow_text.trim().is_empty() {
                            let sh = window.text_system().shape_line(
                                sr.narrow_text.clone().into(),
                                px(font_size()),
                                &[plain_run(sr.narrow_text.len(), c(sc.suggestion))],
                                Some(px(cw)),
                            );
                            let _ = sh.paint(
                                point(origin.x + px(sr.start_col as f32 * cw), y),
                                px(lh),
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            );
                        }
                        for (wcol, gs) in sr.wide {
                            let sh = window.text_system().shape_line(
                                gs.clone().into(),
                                px(font_size()),
                                &[plain_run(gs.len(), c(sc.suggestion))],
                                None,
                            );
                            let gw = f32::from(sh.width).min(2.0 * cw);
                            let _ = sh.paint(
                                point(
                                    origin.x + px(wcol as f32 * cw + (2.0 * cw - gw) / 2.0),
                                    y,
                                ),
                                px(lh),
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            );
                        }
                    }
                }
                if !t.mode().contains(TermMode::SHOW_CURSOR) || cursor.line.0 < 0 {
                    return;
                }
                let x = origin.x + px(cursor.column.0 as f32 * cw);
                let y = origin.y + px(cursor.line.0 as f32 * lh);
                let cell = &g[cursor.line][cursor.column];
                let sug_first = (cell.c == ' ' || cell.c == '\0')
                    .then(|| st.suggestion.as_ref().and_then(|s| s.chars().next()))
                    .flatten();
                let cursor_is_wide = cell.flags.contains(Flags::WIDE_CHAR)
                    || sug_first.is_some_and(|ch| char_cell_width(ch) == 2);
                let w = if cursor_is_wide { 2.0 * cw } else { cw };
                let b = Bounds::new(point(x, y + px(1.)), size(px(w), px(lh - 2.)));
                let style = config::get().terminal.cursor_style.clone();
                if st.focused && style != "block" {
                    if st.blink_on {
                        let bar = if style == "bar" {
                            Bounds::new(b.origin, size(px(2.), b.size.height))
                        } else {
                            Bounds::new(point(x, y + px(lh - 3.)), size(px(w), px(2.)))
                        };
                        window.paint_quad(fill(bar, c(sc.cursor)));
                    }
                } else if st.focused {
                    if st.blink_on {
                        window.paint_quad(fill(b, c(sc.cursor)));
                        let ch = if cell.c != ' ' && cell.c != '\0' {
                            Some(cell.c)
                        } else {
                            sug_first
                        };
                        if let Some(ch) = ch {
                            let sh = window.text_system().shape_line(
                                ch.to_string().into(),
                                px(font_size()),
                                &[plain_run(ch.len_utf8(), c(sc.cursor_text))],
                                if cursor_is_wide { None } else { Some(px(cw)) },
                            );
                            let gx = if cursor_is_wide {
                                let gw = f32::from(sh.width).min(2.0 * cw);
                                x + px((2.0 * cw - gw) / 2.0)
                            } else {
                                x
                            };
                            let _ =
                                sh.paint(point(gx, y), px(lh), TextAlign::Left, None, window, cx);
                        }
                    }
                } else {
                    window.paint_quad(gpui::outline(b, c(th.overlay1), gpui::BorderStyle::Solid));
                }
            },
        )
        .size_full()
    }
}

// ---------------------------------------------------------------- history dropdown
/// Rows kept in the dropdown (about 10 visible, the rest scroll).
const HIST_POP_MAX: usize = 50;
const HIST_POP_VISIBLE: usize = 10;
const HIST_POP_ROW: f32 = 26.;
/// Wait this long after the input changes before opening (avoids flashing while typing fast).
const HIST_POP_DELAY_MS: u64 = 120;

/// `sel`: None until the user picks a row with Up/Down (Enter then runs the typed line as is).
struct HistPop {
    input: String,
    items: Vec<ssh_term_proto::suggest::Match>,
    sel: Option<usize>,
    scroll: gpui::ScrollHandle,
}

/// What a key does while the history dropdown is open.
#[derive(Debug, PartialEq, Eq)]
enum PopKey {
    Select(usize),
    Accept(usize),
    Delete(usize),
    Close,
    CloseAndPass,
    Pass,
}

fn is_deletable_source(src: MatchSource) -> bool {
    matches!(
        src,
        MatchSource::DirHistory | MatchSource::ProjectHistory | MatchSource::GlobalHistory
    )
}

/// Key handling for the dropdown: nothing is selected when it opens; Up/Down select, Enter/Tab
/// fill the selected row; Shift+Delete/Shift+Backspace remove the selected row; Enter with
/// nothing selected closes it and runs the typed line; Esc closes.
fn pop_key(sel: Option<usize>, n: usize, key: &str, shift: bool) -> PopKey {
    if n == 0 {
        return PopKey::Pass;
    }
    if shift {
        return match (key, sel) {
            ("delete" | "backspace", Some(i)) => PopKey::Delete(i.min(n - 1)),
            _ => PopKey::Pass,
        };
    }
    match (key, sel) {
        ("down", None) => PopKey::Select(0),
        ("down", Some(i)) => PopKey::Select((i + 1) % n),
        ("up", None) => PopKey::Select(n - 1),
        ("up", Some(i)) => PopKey::Select((i + n - 1) % n),
        ("enter" | "tab", Some(i)) => PopKey::Accept(i.min(n - 1)),
        ("enter" | "tab", None) => PopKey::CloseAndPass,
        ("escape", _) => PopKey::Close,
        _ => PopKey::Pass,
    }
}

/// Char ranges → byte ranges of `s`.
fn char_to_byte_ranges(s: &str, hl: &[(usize, usize)]) -> Vec<std::ops::Range<usize>> {
    let idx: Vec<usize> = s
        .char_indices()
        .map(|(b, _)| b)
        .chain(std::iter::once(s.len()))
        .collect();
    hl.iter()
        .filter(|(a, b)| a < b && *b < idx.len())
        .map(|(a, b)| idx[*a]..idx[*b])
        .collect()
}

// ---------------------------------------------------------------- pane
/// Validated local Agent conversation queued to auto-resume when its restored tab becomes visible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingAgentResume {
    pub agent_id: String,
    pub session_id: String,
    pub transcript_path: Option<String>,
    pub cmd: String,
}

struct DirCmdCache {
    cwd: String,
    files: Vec<DirFile>,
    fetched_at: Instant,
    in_flight: bool,
}

struct PendingHistCmd {
    cmd: String,
    cwd: Option<String>,
    started_at: Instant,
    start_abs_line: usize,
    seq: u64,
}

pub struct TermView {
    /// SFTP browser hosted in this layout leaf (PRD 5.21 tab/split mode); no shell session then.
    pub sftp: Option<Entity<crate::sftp_view::SftpView>>,
    /// Database tab (table browser / SQL editor) instead of a shell.
    pub db: Option<Entity<crate::db_view::DbView>>,
    /// Redis / container / log view hosted instead of a shell.
    pub embed: Option<Embed>,
    /// Module workspace this pane belongs to when its content does not say (container shell).
    pub ws: Option<crate::activity::Tool>,
    pub title: SharedString,
    pub spec: Spec,
    pub session: Option<Arc<Session>>,
    pub error: Option<String>,
    pub focus: FocusHandle,
    st: Rc<RefCell<PaintState>>,
    grid: Entity<GridLayer>,
    cursor: Entity<CursorLayer>,
    selecting: bool,
    sel_mode: SelMode,
    sel_anchor: Option<(BPoint, BPoint)>,
    scroll_drag: bool,
    pub history: Arc<Mutex<History>>,
    tracker: InputTracker,
    last_activity: Instant,
    /// Pane creation time (connecting card appears after motion::PROGRESS_DELAY_MS).
    born: Instant,
    progress_tick: bool,
    blink_running: bool,
    software_gpu: Option<bool>,
    last_mouse_cell: Option<(usize, usize)>,
    mouse_down_btn: Option<u8>,
    // agent detection
    pub pane_id: String,
    pub parent_pane_id: Option<String>,
    pub agent_unread: bool,
    pub agent_state_since: Instant,
    pub hook_state: Option<(String, AgentState, Instant)>,
    pub agent_session_id: Option<String>,
    pub agent_transcript_path: Option<String>,
    /// Session IDs explicitly cleared in this pane (`/clear`, `/new`, `/reset`) so
    /// live sync never re-binds to the stale pre-clear session while old scrollback remains.
    pub agent_cleared_sids: HashSet<String>,
    /// Unix timestamp (seconds) when this pane last cleared its agent session.
    pub agent_cleared_at: i64,
    pub launched_agent_id: Option<String>,
    launched_agent_seen_live: bool,
    pub auto_title: bool,
    pub agent_started_unix: i64,
    pub last_screen_model: Option<String>,
    pub last_screen_account: Option<String>,
    screen_account_probed: bool,
    last_agent_sig: Option<(String, AgentState, String, Option<String>, Option<String>)>,
    manifests: Arc<Vec<Manifest>>,
    last_command: Option<String>,
    pub agent: Option<(usize, AgentState)>,
    /// When the current agent first appeared in this pane. Cleared when it exits.
    agent_started: Option<Instant>,
    agent_seen: Instant,
    last_detect: Instant,
    detect_scheduled: bool,
    pub pending_paste: Option<String>,
    /// `cd` line to send once the shell is connected (saved directory).
    pending_cd: Option<String>,
    /// Directory requested when this pane was opened (fallback before shell cwd probes arrive).
    pub initial_cwd: Option<String>,
    pub ai: Option<AiCard>,
    /// Local pane held by the keep-alive daemon (id there).
    pub daemon_id: Option<String>,
    /// True when this pane reattached to an already-running daemon PTY on startup.
    pub reattached_daemon: bool,
    /// After a layout restore: agent resume command offered as a button (never auto-run).
    pub resume_offer: Option<String>,
    /// Restored local Agent conversation waiting to auto-resume when its tab is activated.
    pub pending_agent_resume: Option<PendingAgentResume>,
    /// OSC 52 write waiting for the user (terminal.osc52_write = ask)
    pub clip_ask: Option<String>,
    /// AI input held back for a pane running an external agent (write_to_pty = ask):
    /// (text, press Enter, approved_by, capture channel).
    pty_ask: Option<(String, bool, String, Option<flume::Sender<StepOutput>>)>,
    pty_write_ok: bool,
    /// terminal search (Cmd+F / Ctrl+Shift+F): real InputState, options, matches
    pub search: Option<SearchBar>,
    /// Quick-select keyboard hints overlay (Ctrl+Shift+H).
    quick_select: Option<QuickSelect>,
    /// New terminal output arrived while scrolled up (`display_offset > 0`).
    unread_while_scrolled: bool,
    /// Last command failed (OSC 133;D non-zero): (command, exit code) → "Explain" button.
    pub failed: Option<(String, i32)>,
    exit_seen: u64,
    ai_inline_seq: u64,
    /// History dropdown under the cursor while typing at the prompt.
    hist_pop: Option<HistPop>,
    hist_pop_seq: u64,
    dir_cache: Option<DirCmdCache>,
    snippet_cache: Vec<SnippetCandidate>,
    snippets_fetched_at: Option<Instant>,
    snippets_loading: bool,
    pending_hist: Option<PendingHistCmd>,
    pending_hist_seq: u64,
    last_ok_cmd: Option<String>,
    osc133_seen: bool,
    /// Enter already written to the PTY in this key handler.
    enter_sent: bool,
    /// Input the dropdown was closed for (Esc / accepted); it reopens once the input changes.
    hist_pop_dismissed: Option<String>,
    /// AI inline completion for an input prefix: (prefix, suffix shown as grey text).
    ai_inline: Option<(String, String)>,
    /// Last agent seen in this pane (kept for the layout snapshot after it exits).
    pub last_agent: Option<String>,
    bell_until: Option<Instant>,
    /// command submitted at the prompt and when (for notify.long_command_secs)
    cmd_started: Option<(Instant, String)>,
    /// AI plan step being captured: (absolute start line, command, where to send the result).
    ai_capture: Option<(usize, String, flume::Sender<StepOutput>)>,
    /// Right-click context menu (PRD 5.20).
    pub ctx_menu: Option<crate::ctxmenu_view::MenuState>,
    /// Derived full / relative paths for the active right-click selection or file target.
    ctx_sel_paths: Option<ssh_term_proto::ctxmenu::SelectionPaths>,
    /// Command inserted from the context menu and not yet submitted / cleared.
    pub ctx_pending: Option<String>,
    /// Context-menu command waiting for confirmation on Enter: (command, risk · reason).
    pub ctx_confirm: Option<(String, String)>,
    /// Context-menu command refused by the permission engine (shown until dismissed).
    pub ctx_denied: Option<String>,
    /// System files dropped onto a remote SSH terminal pane waiting for upload vs insert choice.
    pub pending_drop: Option<PendingDrop>,
    /// One-time suggestion banner shown on local shells when no prompt theme is configured.
    prompt_banner: bool,
    _subs: Vec<Subscription>,
}

#[derive(Clone)]
pub struct PendingDrop {
    pub target: SshTarget,
    pub dest_dir: String,
    pub paths: Vec<std::path::PathBuf>,
}

/// Natural-language → command card (built-in AI). Accepting inserts text only; executing goes
/// through the permission engine and is audited.
#[derive(Clone)]
pub enum AiCard {
    Loading {
        request: String,
    },
    Ready {
        request: String,
        command: String,
        explanation: String,
        redactions: usize,
        provider: String,
    },
    Confirm {
        command: String,
        reason: String,
    },
    Denied {
        command: String,
        reason: String,
    },
    Error {
        request: String,
        message: String,
    },
    /// First AI request ever: what will be sent, and to whom (PRD: notice before first send).
    Consent {
        request: String,
    },
}

/// Snapshot of what the input line looks like right now.
struct LineState {
    before_cursor: String,
    at_eol: bool,
    prompt_col: Option<usize>,
    alt_screen: bool,
    abs_cursor_line: usize,
}

pub struct SearchBar {
    pub input: Entity<InputState>,
    pub opts: SearchOpts,
    pub matches: Vec<SearchMatch>,
    pub cur_idx: Option<usize>,
    pub regex_err: Option<String>,
    _sub: Subscription,
}

struct QuickSelect {
    hints: Vec<HintItem>,
    typed: String,
}

/// Result of one executed AI plan step (already redacted / withheld per policy).
#[derive(Clone, Debug, PartialEq)]
pub struct StepOutput {
    pub cmd: String,
    pub exit: Option<i32>,
    pub output: String,
    pub withheld: bool,
}

pub enum TermEvent {
    Keyword(String, String),
    Explain,
    Focused,
    Agent(String, AgentState),
    AgentRefresh,
    /// User submitted a context-mutating slash command (`/clear`, `/new`, `/reset`, `/compact`)
    /// inside an active coding-agent pane.
    AgentContextChange,
    LongDone(String, u64, i32),
    Audit(&'static str, String),
    CtxEditor(String),
    CtxCdTab(String),
    CtxAiExplain(String),
    CtxOpenTool(String, String),
    CtxUseAi,
    Copied,
    Toast(String),
    RetryConnect,
    EditHost,
    RefreshDb(String),
    OpenPromptSettings,
    UploadDrop {
        target: SshTarget,
        dest_dir: String,
        paths: Vec<std::path::PathBuf>,
    },
}

/// IME support (PRD 3.3: IME must work for agents too). Committed text goes to the PTY like typing;
/// composition text is only drawn (never sent) until the IME commits it.
impl TermView {
    /// Pane title in the current UI language (follows a language switch without reopening).
    /// A layout leaf that hosts an SFTP view instead of a shell (tab / split mode, PRD 5.21).
    pub fn new_sftp(
        v: Entity<crate::sftp_view::SftpView>,
        history: Arc<Mutex<History>>,
        manifests: Arc<Vec<Manifest>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = v.read(cx).title();
        let spec = match v.read(cx).target() {
            Some(t) => Spec::Ssh(t),
            None => Spec::Local,
        };
        let mut me = Self::new(
            &title,
            spec,
            Err(anyhow::anyhow!("sftp")),
            history,
            manifests,
            window,
            cx,
        );
        me.error = None;
        me.sftp = Some(v);
        me
    }
    /// A leaf that hosts a database view instead of a shell.
    pub fn new_db(
        v: Entity<crate::db_view::DbView>,
        history: Arc<Mutex<History>>,
        manifests: Arc<Vec<Manifest>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = v.read(cx).title.clone();
        let mut me = Self::new(
            &title,
            Spec::Local,
            Err(anyhow::anyhow!("db")),
            history,
            manifests,
            window,
            cx,
        );
        me.error = None;
        me._subs.push(cx.observe(&v, |me: &mut Self, v, cx| {
            let t = v.read(cx).title.clone();
            if me.title.as_ref() != t.as_str() {
                me.title = t.into();
            }
            cx.notify();
        }));
        me._subs
            .push(cx.subscribe(&v, |_, _, ev: &crate::db_view::DbEvent, cx| match ev {
                crate::db_view::DbEvent::Refresh(k) => {
                    cx.emit(TermEvent::RefreshDb(k.clone()));
                }
                crate::db_view::DbEvent::Toast(msg) => {
                    cx.emit(TermEvent::Toast(msg.clone()));
                }
                crate::db_view::DbEvent::OpenQuery(_, _) => {}
            }));
        me.db = Some(v);
        me
    }
    /// Hosts an SFTP or database view rather than a shell.
    /// A leaf hosting a Redis, container or log view.
    pub fn new_embed(
        e: Embed,
        history: Arc<Mutex<History>>,
        manifests: Arc<Vec<Manifest>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = e.title(cx);
        let mut me = Self::new(
            &title,
            Spec::Local,
            Err(anyhow::anyhow!("embed")),
            history,
            manifests,
            window,
            cx,
        );
        me.error = None;
        me.embed = Some(e);
        me
    }
    pub fn embedded(&self) -> bool {
        self.sftp.is_some() || self.db.is_some() || self.embed.is_some()
    }
    pub fn shown_title(&self) -> SharedString {
        if self.embedded() {
            return self.title.clone();
        }
        match (&self.spec, self.title.rsplit_once(" · ")) {
            (Spec::Local, Some((_, sh))) => tf("main.local_title", &[("shell", &sh)]).into(),
            _ => self.title.clone(),
        }
    }
}

impl gpui::EntityInputHandler for TermView {
    fn text_for_range(
        &mut self,
        _r: std::ops::Range<usize>,
        _a: &mut Option<std::ops::Range<usize>>,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        None
    }
    fn selected_text_range(
        &mut self,
        _i: bool,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<gpui::UTF16Selection> {
        let n = self
            .st
            .borrow()
            .preedit
            .as_ref()
            .map(|p| p.encode_utf16().count())
            .unwrap_or(0);
        Some(gpui::UTF16Selection {
            range: n..n,
            reversed: false,
        })
    }
    fn marked_text_range(
        &self,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        self.st
            .borrow()
            .preedit
            .as_ref()
            .filter(|p| !p.is_empty())
            .map(|p| 0..p.encode_utf16().count())
    }
    fn unmark_text(&mut self, _w: &mut Window, cx: &mut Context<Self>) {
        self.st.borrow_mut().preedit = None;
        self.cursor.update(cx, |_, cx| cx.notify());
    }
    fn replace_text_in_range(
        &mut self,
        _r: Option<std::ops::Range<usize>>,
        text: &str,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.st.borrow_mut().preedit = None;
        if let Some(s) = self.session.clone() {
            if !text.is_empty() {
                self.tracker.key(Key::Text(text));
                fanout(&s, text.as_bytes().to_vec());
                self.scroll_to_bottom(cx);
            }
        }
        self.cursor.update(cx, |_, cx| cx.notify());
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _r: Option<std::ops::Range<usize>>,
        text: &str,
        _sel: Option<std::ops::Range<usize>>,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.st.borrow_mut().preedit = (!text.is_empty()).then(|| text.to_string());
        self.cursor.update(cx, |_, cx| cx.notify());
    }
    fn bounds_for_range(
        &mut self,
        _r: std::ops::Range<usize>,
        _eb: Bounds<Pixels>,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // candidate window goes just below the cursor cell
        let s = self.session.as_ref()?;
        let cur = s.term.lock().unwrap().grid().cursor.point;
        let st = self.st.borrow();
        Some(Bounds::new(
            point(
                st.origin.x + px(cur.column.0 as f32 * st.cell_w),
                st.origin.y + px(cur.line.0.max(0) as f32 * line_h()),
            ),
            size(px(st.cell_w), px(line_h())),
        ))
    }
    fn character_index_for_point(
        &mut self,
        _p: gpui::Point<Pixels>,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
impl gpui::EventEmitter<TermEvent> for TermView {}

impl TermView {
    pub fn new(
        title: &str,
        spec: Spec,
        session: anyhow::Result<Arc<Session>>,
        history: Arc<Mutex<History>>,
        manifests: Arc<Vec<Manifest>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (session, error) = match session {
            Ok(s) => (Some(s), None),
            Err(e) => (None, Some(format!("{e:#}"))),
        };
        let st = Rc::new(RefCell::new(PaintState {
            cell_w: 8.0,
            pad: crate::term_pad(),
            blink_on: true,
            ..Default::default()
        }));
        let grid = cx.new(|_| GridLayer {
            session: session.clone(),
            st: st.clone(),
            cache: Default::default(),
            images: Default::default(),
        });
        let cursor = cx.new(|_| CursorLayer {
            session: session.clone(),
            st: st.clone(),
        });
        if let Some(s) = session.clone() {
            let rules: Vec<(String, String)> = config::get()
                .notify
                .keywords
                .iter()
                .filter(|k| !k.pattern.is_empty())
                .map(|k| (k.pattern.clone(), k.title.clone()))
                .collect();
            if !rules.is_empty() {
                *s.notifier.lock().unwrap() =
                    Some(ssh_term_proto::notify_rules::Notifier::new(rules));
            }
        }
        if let Some(s) = session.clone() {
            // event-driven: wake only when the parser has new content; coalesce to <= ~120 Hz
            cx.spawn(async move |this, cx| {
                let min_gap = Duration::from_millis(8);
                let mut last = Instant::now() - min_gap;
                while s.wake.recv_async().await.is_ok() {
                    let el = last.elapsed();
                    if el < min_gap {
                        cx.background_executor().timer(min_gap - el).await;
                    }
                    while s.wake.try_recv().is_ok() {}
                    last = Instant::now();
                    if this.update(cx, |v, cx| v.on_output(cx)).is_err() {
                        return;
                    }
                }
                let _ = this.update(cx, |v, cx| v.on_output(cx));
            })
            .detach();
        }
        let focus = cx.focus_handle();
        let subs = vec![
            cx.on_focus(&focus, window, |v, w, cx| {
                v.st.borrow_mut().focused = true;
                if v.agent_unread || matches!(v.agent, Some((_, AgentState::Done))) {
                    v.agent_unread = false;
                    if let Some((i, AgentState::Done)) = v.agent {
                        v.agent = Some((i, AgentState::Idle));
                    }
                    if matches!(v.hook_state, Some((_, AgentState::Done, _))) {
                        v.hook_state = None;
                    }
                }
                v.kick_blink(w, cx);
                cx.emit(TermEvent::Focused);
                cx.notify();
            }),
            cx.on_blur(&focus, window, |v, _w, cx| {
                v.st.borrow_mut().focused = false;
                v.st.borrow_mut().blink_on = true;
                v.cursor.update(cx, |_, cx| cx.notify());
                cx.notify();
            }),
        ];
        let prompt_banner = matches!(spec, Spec::Local) && session.is_some() && {
            let cfg = config::get();
            cfg.terminal.prompt_style == "system"
                && !cfg.terminal.prompt_recommend_dismissed
                && {
                    let det = ssh_term_proto::prompt::detect_default_shell(&cfg.terminal.shell);
                    det.detected.is_none()
                        && det.capability
                            != ssh_term_proto::prompt::PromptCapability::Unsupported
                }
        };
        Self {
            title: title.to_string().into(),
            spec,
            session,
            error,
            focus,
            st,
            grid,
            cursor,
            selecting: false,
            sel_mode: SelMode::Char,
            sel_anchor: None,
            scroll_drag: false,
            history,
            tracker: InputTracker::new(),
            born: Instant::now(),
            progress_tick: false,
            last_activity: Instant::now(),
            blink_running: false,
            software_gpu: std::env::var("SHELLAX_FORCE_BLINK").ok().map(|_| false),
            last_mouse_cell: None,
            mouse_down_btn: None,
            pane_id: ssh_term_proto::session_store::uuid_like(),
            parent_pane_id: None,
            agent_unread: false,
            agent_state_since: Instant::now(),
            hook_state: None,
            agent_session_id: None,
            agent_transcript_path: None,
            agent_cleared_sids: HashSet::new(),
            agent_cleared_at: 0,
            launched_agent_id: None,
            launched_agent_seen_live: false,
            auto_title: false,
            agent_started_unix: 0,
            last_screen_model: None,
            last_screen_account: None,
            screen_account_probed: false,
            last_agent_sig: None,
            manifests,
            last_command: None,
            agent: None,
            agent_started: None,
            agent_seen: Instant::now(),
            last_detect: Instant::now() - Duration::from_secs(5),
            detect_scheduled: false,
            pending_paste: None,
            pending_cd: None,
            initial_cwd: None,
            ai: None,
            daemon_id: None,
            reattached_daemon: false,
            resume_offer: None,
            pending_agent_resume: None,
            clip_ask: None,
            pty_ask: None,
            pty_write_ok: false,
            search: None,
            quick_select: None,
            unread_while_scrolled: false,
            last_agent: None,
            failed: None,
            exit_seen: 0,
            ai_inline_seq: 0,
            hist_pop: None,
            hist_pop_seq: 0,
            dir_cache: None,
            snippet_cache: Vec::new(),
            snippets_fetched_at: None,
            snippets_loading: false,
            pending_hist: None,
            pending_hist_seq: 0,
            last_ok_cmd: None,
            osc133_seen: false,
            enter_sent: false,
            hist_pop_dismissed: None,
            ai_inline: None,
            bell_until: None,
            cmd_started: None,
            ai_capture: None,
            ctx_menu: None,
            ctx_sel_paths: None,
            ctx_pending: None,
            ctx_confirm: None,
            ctx_denied: None,
            pending_drop: None,
            sftp: None,
            db: None,
            embed: None,
            ws: None,
            prompt_banner,
            _subs: subs,
        }
    }

    pub fn status(&self, th: &Theme) -> (&'static str, Hsla) {
        match &self.session {
            Some(s) if s.conn_error.lock().unwrap().is_some() => {
                (t("ui.connection_failed"), c(th.error))
            }
            Some(s) if s.exited.load(Ordering::Acquire) => (t("ui.disconnected"), c(th.overlay0)),
            Some(s) if s.connected.load(Ordering::Acquire) => (t("ui.connected"), c(th.success)),
            Some(_) => (t("ui.connecting"), c(th.warning)),
            None if self.sftp.is_some() => ("SFTP", c(th.accent)),
            None if self.db.is_some() => ("DB", c(th.accent)),
            None if self.embed.is_some() => (self.embed.as_ref().unwrap().badge(), c(th.accent)),
            None => (t("ui.connection_failed"), c(th.error)),
        }
    }

    /// OSC 52 from a program. Only SSH panes honor it (`ssh.osc52_write` / `ssh.osc52_read`).
    /// A local pane ignores these sequences, so a program cannot replace a ⌘C / Ctrl+C copy.
    /// Writes default to ask. Over 1 MiB is still copied when allowed, and the UI says so.
    fn handle_osc52(&mut self, s: &Arc<Session>, cx: &mut Context<Self>) {
        let stores: Vec<String> = std::mem::take(&mut *s.shared.clip_store.lock().unwrap());
        let loads: Vec<ssh_term_proto::term::ClipFormatter> =
            std::mem::take(&mut *s.shared.clip_load.lock().unwrap());
        if !matches!(self.spec, Spec::Ssh(_)) {
            return;
        }
        let cfg = config::get();
        for text in stores {
            use ssh_term_proto::term::{osc52_write_decision, ClipDecision};
            match osc52_write_decision(&cfg.ssh.osc52_write, text.len()) {
                ClipDecision::Allow => self.commit_clip_write(text, cx),
                ClipDecision::Ask => {
                    self.clip_ask = Some(text);
                    cx.notify();
                }
                ClipDecision::Deny => cx.emit(TermEvent::Audit(
                    "osc52.write",
                    format!("denied {} bytes", text.len()),
                )),
            }
        }
        for f in loads {
            if cfg.ssh.osc52_read {
                let text = cx
                    .read_from_clipboard()
                    .and_then(|i| i.text())
                    .unwrap_or_default();
                cx.emit(TermEvent::Audit(
                    "osc52.read",
                    format!("allowed {} bytes", text.len()),
                ));
                s.write(f(&text).into_bytes());
            } else {
                cx.emit(TermEvent::Audit("osc52.read", "denied".into()));
            }
        }
    }

    fn commit_clip_write(&self, text: String, cx: &mut Context<Self>) {
        let n = text.len();
        cx.emit(TermEvent::Audit(
            "osc52.write",
            format!("allowed {n} bytes"),
        ));
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        if ssh_term_proto::term::osc52_is_large(n) {
            cx.emit(TermEvent::Toast(t("term.osc52_large").to_string()));
        }
    }

    /// Open (or focus) the terminal search bar backed by a real GPUI `InputState` (paste + IME).
    pub fn open_search(
        &mut self,
        initial: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hist_pop = None;
        self.quick_select = None;
        if let Some(bar) = &self.search {
            let input = bar.input.clone();
            if let Some(q) = initial {
                input.update(cx, |s, cx| {
                    s.set_value(q, window, cx);
                    s.focus(window, cx);
                    s.select_all(window, cx);
                });
                self.run_search(cx);
            } else {
                input.update(cx, |s, cx| {
                    s.focus(window, cx);
                    s.select_all(window, cx);
                });
            }
            cx.notify();
            return;
        }
        let input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder(t("term.search_placeholder"));
            if let Some(q) = &initial {
                s.set_value(q.clone(), window, cx);
            }
            s
        });
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _w, cx| match ev {
            InputEvent::Change => this.run_search(cx),
            InputEvent::PressEnter { shift, .. } => this.search_step(!*shift, cx),
            _ => {}
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        self.search = Some(SearchBar {
            input,
            opts: SearchOpts::default(),
            matches: Vec::new(),
            cur_idx: None,
            regex_err: None,
            _sub: sub,
        });
        if initial.as_deref().is_some_and(|q| !q.is_empty()) {
            self.run_search(cx);
        } else {
            cx.notify();
        }
    }

    /// Close the terminal search bar, clear match highlights, and restore focus to the terminal.
    pub fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search = None;
        {
            let mut st = self.st.borrow_mut();
            st.search_matches.clear();
            st.search_cur = None;
        }
        window.focus(&self.focus, cx);
        self.repaint_grid(cx);
        cx.notify();
    }

    fn toggle_search_opt(&mut self, which: u8, cx: &mut Context<Self>) {
        let Some(bar) = self.search.as_mut() else {
            return;
        };
        match which {
            0 => bar.opts.case_sensitive = !bar.opts.case_sensitive,
            1 => bar.opts.regex = !bar.opts.regex,
            2 => bar.opts.whole_word = !bar.opts.whole_word,
            _ => return,
        }
        self.run_search(cx);
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else {
            return;
        };
        let Some((query, opts)) = self
            .search
            .as_ref()
            .map(|b| (b.input.read(cx).value().to_string(), b.opts))
        else {
            return;
        };
        if query.is_empty() {
            if let Some(bar) = self.search.as_mut() {
                bar.matches.clear();
                bar.cur_idx = None;
                bar.regex_err = None;
            }
            {
                let mut st = self.st.borrow_mut();
                st.search_matches.clear();
                st.search_cur = None;
            }
            self.repaint_grid(cx);
            cx.notify();
            return;
        }
        let mut t = s.term.lock().unwrap();
        let res = ssh_term_proto::term::search_all(&*t, &query, opts, 5000);
        match res {
            Ok(matches) => {
                let g = t.grid();
                let vp_bottom = (g.screen_lines() as i32 - 1) - g.display_offset() as i32;
                let cur_idx = pick_initial_search_match(&matches, vp_bottom);
                if let Some(idx) = cur_idx {
                    scroll_grid_to_line(&mut t, matches[idx].start.0);
                }
                let at_bottom = t.grid().display_offset() == 0;
                drop(t);
                if at_bottom {
                    self.unread_while_scrolled = false;
                }
                {
                    let mut st = self.st.borrow_mut();
                    st.search_matches = matches.clone();
                    st.search_cur = cur_idx;
                }
                if let Some(bar) = self.search.as_mut() {
                    bar.matches = matches;
                    bar.cur_idx = cur_idx;
                    bar.regex_err = None;
                }
            }
            Err(err) => {
                drop(t);
                {
                    let mut st = self.st.borrow_mut();
                    st.search_matches.clear();
                    st.search_cur = None;
                }
                if let Some(bar) = self.search.as_mut() {
                    bar.matches.clear();
                    bar.cur_idx = None;
                    bar.regex_err = Some(err);
                }
            }
        }
        self.repaint_grid(cx);
        cx.notify();
    }

    pub fn search_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else {
            return;
        };
        let need_run = self
            .search
            .as_ref()
            .is_some_and(|b| b.matches.is_empty() && b.regex_err.is_none());
        if need_run {
            self.run_search(cx);
            return;
        }
        let Some(bar) = self.search.as_mut() else {
            return;
        };
        let n = bar.matches.len();
        if n == 0 {
            return;
        }
        let next_idx = if forward {
            bar.cur_idx.map(|i| (i + 1) % n).unwrap_or(0)
        } else {
            bar.cur_idx.map(|i| (i + n - 1) % n).unwrap_or(n - 1)
        };
        bar.cur_idx = Some(next_idx);
        let m = bar.matches[next_idx];
        {
            let mut t = s.term.lock().unwrap();
            scroll_grid_to_line(&mut t, m.start.0);
            if t.grid().display_offset() == 0 {
                self.unread_while_scrolled = false;
            }
        }
        self.st.borrow_mut().search_cur = Some(next_idx);
        self.repaint_grid(cx);
        cx.notify();
    }

    /// Jump viewport to the nearest earlier (`prev == true`) or later (`prev == false`) OSC 133 command prompt.
    pub fn jump_command(&mut self, prev: bool, cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else {
            return;
        };
        if self.in_alt_screen() {
            return;
        }
        let marks: Vec<CommandMark> = s.cmd_marks.lock().unwrap().iter().cloned().collect();
        let mut t = s.term.lock().unwrap();
        let g = t.grid();
        let history = g.history_size();
        let cur_offset = g.display_offset();
        let Some(target_offset) = compute_jump_command_target(&marks, history, cur_offset, prev)
        else {
            return;
        };
        if target_offset != cur_offset {
            t.scroll_display(Scroll::Delta(target_offset as i32 - cur_offset as i32));
        }
        let now_offset = t.grid().display_offset();
        drop(t);
        self.quick_select = None;
        if now_offset == 0 {
            self.unread_while_scrolled = false;
        }
        self.repaint_grid(cx);
        cx.notify();
    }

    /// Copy the most recent OSC 133 command's output lines to the clipboard.
    pub fn copy_last_output(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else {
            return;
        };
        let marks: Vec<CommandMark> = s.cmd_marks.lock().unwrap().iter().cloned().collect();
        let text = {
            let t = s.term.lock().unwrap();
            let g = t.grid();
            let history = g.history_size();
            let cur_abs = (history as i64 + g.cursor.point.line.0 as i64).max(0) as usize;
            marks.iter().rev().find_map(|m| {
                if m.output_start_abs_line.is_none() && m.end_abs_line.is_none() {
                    return None;
                }
                let start = m
                    .output_start_abs_line
                    .unwrap_or_else(|| m.prompt_abs_line.saturating_add(1));
                let end = m.end_abs_line.unwrap_or(cur_abs);
                let out = extract_abs_lines(g, start, end);
                (!out.is_empty()).then_some(out)
            })
        };
        match text {
            Some(out) => {
                cx.write_to_clipboard(ClipboardItem::new_string(out));
                cx.emit(TermEvent::Toast(t("term.copied_output").to_string()));
            }
            None => {
                cx.emit(TermEvent::Toast(t("term.no_cmd_output").to_string()));
            }
        }
    }

    /// Clear scrollback history, visible viewport, search highlights, and redraw prompt cleanly.
    pub fn clear_scrollback(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else {
            return;
        };
        let alt = self.in_alt_screen();
        s.clear_scrollback();
        {
            let mut st = self.st.borrow_mut();
            st.sel = None;
            st.search_matches.clear();
            st.search_cur = None;
        }
        if let Some(bar) = self.search.as_mut() {
            bar.matches.clear();
            bar.cur_idx = None;
        }
        self.pending_hist = None;
        self.failed = None;
        self.unread_while_scrolled = false;
        self.quick_select = None;
        if !alt {
            // `Session::clear_scrollback` clears the visible screen too; Ctrl+L immediately redraws the prompt.
            s.write(vec![0x0c]);
        }
        self.repaint_grid(cx);
        cx.notify();
    }

    /// Toggle keyboard-driven Quick Select hints for visible URLs, IPs, UUIDs, paths, and hashes.
    pub fn toggle_quick_select(&mut self, cx: &mut Context<Self>) {
        if self.quick_select.take().is_some() {
            cx.notify();
            return;
        }
        let Some(s) = &self.session else {
            return;
        };
        let visible_lines: Vec<String> = {
            let t = s.term.lock().unwrap();
            let g = t.grid();
            let off = g.display_offset() as i32;
            (0..g.screen_lines())
                .map(|r| row_chars(g, r as i32 - off))
                .collect()
        };
        let hints = ssh_term_proto::term::extract_hints(&visible_lines);
        if hints.is_empty() {
            cx.emit(TermEvent::Toast(t("term.quick_select_empty").to_string()));
            return;
        }
        self.search = None;
        {
            let mut st = self.st.borrow_mut();
            st.search_matches.clear();
            st.search_cur = None;
        }
        self.hist_pop = None;
        self.ctx_menu = None;
        self.quick_select = Some(QuickSelect {
            hints,
            typed: String::new(),
        });
        self.repaint_grid(cx);
        cx.notify();
    }

    fn quick_select_pick(&mut self, text: String, paste: bool, cx: &mut Context<Self>) {
        self.quick_select = None;
        if paste {
            self.paste_text(text, cx);
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            let preview = truncate_caption(&text, 48);
            cx.emit(TermEvent::Toast(tf(
                "term.quick_select_copied",
                &[("text", &preview)],
            )));
        }
        cx.notify();
    }

    fn quick_select_key(&mut self, k: &gpui::Keystroke, cx: &mut Context<Self>) {
        if k.modifiers.control || k.modifiers.alt || k.modifiers.platform {
            return;
        }
        let Some(qs) = self.quick_select.as_mut() else {
            return;
        };
        match step_quick_select_input(&qs.hints, &mut qs.typed, k.key.as_str()) {
            QuickSelectStep::Cancel => {
                self.quick_select = None;
                cx.notify();
            }
            QuickSelectStep::Picked(text) => {
                self.quick_select_pick(text, k.modifiers.shift, cx);
            }
            QuickSelectStep::Updated => {
                cx.notify();
            }
            QuickSelectStep::Ignored => {}
        }
    }

    fn repaint_grid(&self, cx: &mut Context<Self>) {
        self.grid.update(cx, |_, cx| cx.notify());
        self.cursor.update(cx, |_, cx| cx.notify());
    }

    /// Called (coalesced) when the backend produced output.
    fn on_output(&mut self, cx: &mut Context<Self>) {
        self.try_flush_cd();
        if let Some(s) = &self.session {
            if let Some(seed) = s.history_seed.lock().unwrap().take() {
                if config::get().suggest.remote_history {
                    self.history.lock().unwrap().extend_from_bash_history(&seed);
                }
            }
            if s.exited.load(Ordering::Acquire) || s.conn_error.lock().unwrap().is_some() {
                cx.notify();
            }
            let fired: Vec<_> = std::mem::take(&mut *s.notices.lock().unwrap());
            for (title, line) in fired {
                cx.emit(TermEvent::Keyword(title, line));
            }
        }
        if let Some(s) = self.session.clone() {
            self.handle_osc52(&s, cx);
        }
        if let Some(s) = &self.session {
            let rang = s.shared.bell.swap(false, Ordering::AcqRel);
            if rang && config::get().terminal.bell == "sound" {
                play_sound();
            }
            if rang && config::get().terminal.bell == "visual" {
                self.bell_until = Some(Instant::now() + Duration::from_millis(180));
                cx.notify();
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(200))
                        .await;
                    let _ = this.update(cx, |v, cx| {
                        v.bell_until = None;
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        if let Some(s) = &self.session {
            let seq = s.exit_seq.load(Ordering::Relaxed);
            if seq != self.exit_seen {
                self.exit_seen = seq;
                self.osc133_seen = true;
                let code = *s.last_exit.lock().unwrap();
                if let Some(p) = self.pending_hist.take() {
                    let elapsed_ms = p.started_at.elapsed().as_millis() as u64;
                    let keep = match code {
                        Some(c) if config::get().suggest.ignore_failed => {
                            ssh_term_proto::suggest::should_record_exit(&p.cmd, c, elapsed_ms)
                        }
                        _ => true,
                    };
                    if keep {
                        if self.history.lock().unwrap().add_with_prev(
                            &p.cmd,
                            p.cwd.as_deref(),
                            self.last_ok_cmd.as_deref(),
                        ) {
                            self.last_ok_cmd = Some(p.cmd);
                        }
                    } else if let Some(c) = code {
                        self.history
                            .lock()
                            .unwrap()
                            .penalize_or_evict_failed(&p.cmd, c);
                    }
                }
                if let Some((t0, cmd)) = self.cmd_started.take() {
                    let secs = t0.elapsed().as_secs();
                    let lim = config::get().notify.long_command_secs;
                    if lim > 0 && secs >= lim && self.agent.is_none() {
                        cx.emit(TermEvent::LongDone(cmd, secs, code.unwrap_or(0)));
                    }
                }
                if let Some((start, cmd, tx)) = self.ai_capture.take() {
                    let _ = tx.send(self.step_output(start, cmd, code));
                }
                let was = self.failed.is_some();
                self.failed = match (code, &self.last_command) {
                    (Some(c), Some(cmd)) if c != 0 && self.agent.is_none() => {
                        Some((cmd.clone(), c))
                    }
                    _ => None,
                };
                if was || self.failed.is_some() {
                    cx.notify();
                }
                self.maybe_refresh_dir_cache(true, cx);
            }
        }
        if self.offset() > 0 {
            if !self.unread_while_scrolled {
                self.unread_while_scrolled = true;
                cx.notify();
            }
        } else if self.unread_while_scrolled {
            self.unread_while_scrolled = false;
            cx.notify();
        }
        self.last_activity = Instant::now();
        self.st.borrow_mut().blink_on = true;
        if let Some(ls) = self.line_state() {
            if ls.prompt_col.is_some() {
                self.osc133_seen = true;
            }
            if !ls.alt_screen && ls.prompt_col.is_none() {
                self.tracker.observe_screen(&ls.before_cursor);
            }
            if !ls.alt_screen && self.agent.is_none() {
                self.maybe_refresh_dir_cache(false, cx);
            }
        }
        let sug = self.compute_suggestion();
        if sug.is_none() {
            self.schedule_ai_suggestion(cx);
        }
        self.st.borrow_mut().suggestion = sug.or_else(|| self.ai_suggestion());
        self.refresh_hist_pop(cx);
        self.repaint_grid(cx);
        self.schedule_detect(cx);
        // connection state changes show in the header
        if self.status(&cur()).0 != t("ui.connected") {
            cx.notify();
        }
    }

    // ---------------- blink: only while focused, window active and recently used; repaints the cursor layer only
    fn kick_blink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.last_activity = Instant::now();
        self.st.borrow_mut().blink_on = true;
        if self.blink_running || !config::get().terminal.cursor_blink {
            return;
        }
        // On a software rasterizer (llvmpipe/lavapipe) every blink is a full-window CPU redraw
        // (~110 ms per frame at 1920x1200, ~23% CPU while blinking): keep the cursor steady there.
        if *self
            .software_gpu
            .get_or_insert_with(|| window.gpu_specs().is_some_and(|g| g.is_software_emulated))
        {
            return;
        }
        self.blink_running = true;
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(530))
                .await;
            let keep = this.update_in(cx, |v, window, cx| {
                let idle = v.last_activity.elapsed() > Duration::from_secs(10);
                let focused = v.st.borrow().focused && window.is_window_active();
                if idle || !focused {
                    v.st.borrow_mut().blink_on = true;
                    v.blink_running = false;
                    v.cursor.update(cx, |_, cx| cx.notify());
                    return false;
                }
                let on = !v.st.borrow().blink_on;
                v.st.borrow_mut().blink_on = on;
                v.cursor.update(cx, |_, cx| cx.notify());
                true
            });
            if !matches!(keep, Ok(true)) {
                break;
            }
        })
        .detach();
    }

    // ---------------- agent detection (manifests), throttled to ~2/s while output flows
    fn schedule_detect(&mut self, cx: &mut Context<Self>) {
        if self.last_detect.elapsed() >= Duration::from_millis(400) {
            self.detect_agent(cx);
        }
        if !self.detect_scheduled {
            self.detect_scheduled = true;
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let _ = this.update(cx, |v, cx| {
                    v.detect_scheduled = false;
                    v.detect_agent(cx);
                });
            })
            .detach();
        }
    }

    /// Record the intended agent identity when launching/resuming a pane so its icon and label
    /// match immediately before process detection finishes (and stay stable on Windows ConPTY).
    pub fn set_launched_agent(&mut self, agent_id: &str) {
        let norm = agent::normalize_id(agent_id);
        if norm.is_empty() {
            return;
        }
        self.launched_agent_id = Some(norm.clone());
        self.launched_agent_seen_live = false;
        if let Some(idx) = self
            .manifests
            .iter()
            .position(|m| m.id == norm || m.aliases.iter().any(|a| a == &norm))
        {
            if self.agent.is_none() {
                self.agent = Some((idx, AgentState::Unknown));
            }
            if self.agent_started.is_none() {
                self.agent_started = Some(Instant::now());
            }
            if self.agent_started_unix == 0 {
                self.agent_started_unix = now_unix_secs();
            }
            self.last_agent = Some(agent::display_name(&self.manifests[idx].id).to_string());
        }
    }

    fn detect_agent(&mut self, cx: &mut Context<Self>) {
        self.last_detect = Instant::now();
        let Some(s) = &self.session else { return };
        let fg = s.foreground_process();
        let title = s.title();
        let progress = s.shared.progress.lock().unwrap().clone();
        let screen = s.screen_text();
        let board = agent::parse_claude_agents(&screen);
        let launched_idx = self.launched_agent_id.as_deref().and_then(|aid| {
            self.manifests
                .iter()
                .position(|m| m.id == aid || m.aliases.iter().any(|a| a == aid))
        });
        let is_shell = fg
            .as_deref()
            .is_some_and(|p| matches!(p, "bash" | "zsh" | "sh" | "fish" | "dash"))
            && board.is_none();
        let mut fg_match: Option<usize> = None;
        let idx = if is_shell {
            let boot_expired = self
                .agent_started
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(15));
            if launched_idx.is_none() || self.launched_agent_seen_live || boot_expired {
                self.launched_agent_id = None;
                self.launched_agent_seen_live = false;
                None
            } else {
                launched_idx
            }
        } else {
            // local: fg process is authoritative; ssh/windows: last submitted command / title / launched hint
            let cmd = if fg.is_some() {
                None
            } else {
                self.last_command.as_deref()
            };
            fg_match = fg
                .as_deref()
                .and_then(|p| agent::identify(&self.manifests, Some(p), None, ""));
            if let (Some(fgi), Some(li)) = (fg_match, launched_idx) {
                if fgi != li {
                    self.launched_agent_id = Some(self.manifests[fgi].id.clone());
                }
            }
            agent::identify(&self.manifests, fg.as_deref(), cmd, &title)
                .or_else(|| {
                    board
                        .as_ref()
                        .and_then(|_| self.manifests.iter().position(|m| m.id == "claude"))
                })
                .or(launched_idx)
                .filter(|i| config::get().agents.is_detect_enabled(&self.manifests[*i].id))
        };
        let hook_override = self.hook_state.as_ref().and_then(|(hid, hst, at)| {
            if at.elapsed() < Duration::from_secs(10) {
                let hi = self.manifests.iter().position(|m| m.id == *hid)?;
                Some((hi, *hst))
            } else {
                None
            }
        });
        let new = hook_override.or_else(|| {
            idx.map(|i| {
                if let Some(board) = &board {
                    return (i, board.state);
                }
                let d = self.manifests[i].detect(DetectionInput {
                    screen: &screen,
                    osc_title: &title,
                    osc_progress: &progress,
                });
                let prev = self.agent.filter(|(p, _)| *p == i).map(|(_, st)| st);
                let state = if d.skip_state_update || d.state == AgentState::Unknown {
                    prev.unwrap_or(AgentState::Unknown)
                } else {
                    d.state
                };
                (i, state)
            })
        });
        let new = match new {
            Some((i, st)) if st != AgentState::Unknown => {
                self.agent_seen = Instant::now();
                self.launched_agent_seen_live = true;
                let prev_st = self.agent.filter(|(p, _)| *p == i).map(|(_, s)| s);
                let focused = self.st.borrow().focused;
                let final_st = match st {
                    AgentState::Working | AgentState::Blocked => {
                        self.agent_unread = false;
                        st
                    }
                    AgentState::Done => {
                        if !focused {
                            self.agent_unread = true;
                            AgentState::Done
                        } else {
                            AgentState::Idle
                        }
                    }
                    AgentState::Idle => {
                        if prev_st == Some(AgentState::Working) && !focused {
                            self.agent_unread = true;
                            AgentState::Done
                        } else if self.agent_unread && !focused {
                            AgentState::Done
                        } else {
                            self.agent_unread = false;
                            AgentState::Idle
                        }
                    }
                    other => other,
                };
                Some((i, final_st))
            }
            Some((i, st)) => {
                let persistent = fg_match == Some(i) || (!is_shell && launched_idx == Some(i));
                if fg_match == Some(i) {
                    self.launched_agent_seen_live = true;
                }
                if persistent || self.agent_seen.elapsed() < Duration::from_secs(10) {
                    Some((i, st))
                } else {
                    self.agent_unread = false;
                    None
                }
            }
            None => {
                self.agent_unread = false;
                None
            }
        };
        match (self.agent, new) {
            (Some((pi, ps)), Some((ni, ns))) => {
                if pi != ni {
                    self.agent_state_since = Instant::now();
                    self.agent_started_unix = now_unix_secs();
                    self.agent_session_id = None;
                    self.agent_transcript_path = None;
                    self.agent_cleared_sids.clear();
                    self.agent_cleared_at = 0;
                    self.last_screen_model = None;
                    self.last_screen_account = None;
                    self.screen_account_probed = false;
                    self.last_agent_sig = None;
                    if ns != AgentState::Unknown {
                        cx.emit(TermEvent::Agent(
                            agent::display_name(&self.manifests[ni].id).to_string(),
                            ns,
                        ));
                    }
                } else if ps != ns {
                    self.agent_state_since = Instant::now();
                    if ns != AgentState::Unknown {
                        cx.emit(TermEvent::Agent(
                            agent::display_name(&self.manifests[ni].id).to_string(),
                            ns,
                        ));
                    }
                }
            }
            (None, Some((ni, ns))) => {
                self.agent_state_since = Instant::now();
                if self.agent_started_unix == 0 {
                    self.agent_started_unix = now_unix_secs();
                }
                if ns != AgentState::Unknown {
                    cx.emit(TermEvent::Agent(
                        agent::display_name(&self.manifests[ni].id).to_string(),
                        ns,
                    ));
                }
            }
            (Some(_), None) => {
                self.agent_started_unix = 0;
                self.agent_cleared_sids.clear();
                self.agent_cleared_at = 0;
                self.last_screen_model = None;
                self.last_screen_account = None;
                self.screen_account_probed = false;
                self.last_agent_sig = None;
            }
            (None, None) => {}
        }
        let new_sig = new.map(|(ni, ns)| {
            let screen = self.session.as_ref().map(|s| s.screen_text());
            let osc = self.session.as_ref().map(|s| s.title()).unwrap_or_default();
            let cwd_name = self.shell_cwd().and_then(|d| {
                std::path::Path::new(&d)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
            });
            let title = extract_meaningful_caption(&osc, cwd_name.as_deref(), screen.as_deref())
                .unwrap_or_default();
            let ctx_lbl = screen
                .as_deref()
                .and_then(agent::context_usage_info)
                .map(|(_, l)| l);
            let screen_model = screen.as_deref().and_then(agent::screen_model_name);
            if let Some(ref m) = screen_model {
                self.last_screen_model = Some(m.clone());
            }
            if self.last_screen_account.is_none() && self.manifests[ni].id == "agy" {
                if let Some(acct) = screen
                    .as_deref()
                    .and_then(|s| agent::screen_account_email(s, "agy"))
                {
                    self.last_screen_account = Some(acct);
                } else if !self.screen_account_probed {
                    self.screen_account_probed = true;
                    if let Some(rec) = self.session.as_ref().map(|s| s.recent_text(60)) {
                        if let Some(acct) = agent::screen_account_email(&rec, "agy") {
                            self.last_screen_account = Some(acct);
                        }
                    }
                }
            }
            let model_sig = screen_model.or_else(|| self.last_screen_model.clone());
            (self.manifests[ni].id.clone(), ns, title, ctx_lbl, model_sig)
        });
        if new_sig != self.last_agent_sig {
            self.last_agent_sig = new_sig;
            cx.emit(TermEvent::AgentRefresh);
            if new == self.agent {
                cx.notify();
            }
        }
        let prev_idx = self.agent.map(|(i, _)| i);
        if new != self.agent {
            self.agent = new;
            match new {
                Some((i, _)) if prev_idx != Some(i) => self.agent_started = Some(Instant::now()),
                None => self.agent_started = None,
                _ => {}
            }
            if let Some((i, _)) = new {
                self.last_agent = Some(agent::display_name(&self.manifests[i].id).to_string());
            }
            cx.notify();
        }
    }

    /// Short name for the sidebar: meaningful prompt/title, else detected agent, else first command.
    pub fn agent_caption(&self) -> String {
        if let Some(m) = self.meaningful_agent_caption() {
            return m;
        }
        if let Some((n, _)) = self.agent_label() {
            return n;
        }
        if let Some(cmd) = &self.last_command {
            let one = cmd.lines().next().unwrap_or("").trim();
            if !one.is_empty() && !Self::shellish_title(one) {
                return Self::clip_caption(one);
            }
        }
        String::new()
    }

    pub fn agent_label(&self) -> Option<(String, AgentState)> {
        self.agent
            .map(|(i, st)| (agent::display_name(&self.manifests[i].id).to_string(), st))
    }

    pub fn agent_id(&self) -> Option<String> {
        self.agent.map(|(i, _)| self.manifests[i].id.clone())
    }

    /// Apply session identity and lifecycle state reported directly by an agent hook.
    /// Drop the active session binding on `/clear`/`/new`/`/reset` and remember the cleared
    /// session ID + timestamp so live sync never re-binds to pre-clear history.
    fn mark_agent_cleared(&mut self) {
        if let Some(sid) = self.agent_session_id.take() {
            self.agent_cleared_sids.insert(sid);
        }
        self.agent_transcript_path = None;
        self.last_screen_model = None;
        self.last_screen_account = None;
        self.screen_account_probed = false;
        let now = now_unix_secs();
        self.agent_started_unix = now;
        self.agent_cleared_at = now;
    }

    pub fn apply_hook_report(
        &mut self,
        agent_id: &str,
        session_id: Option<String>,
        transcript_path: Option<String>,
        state: Option<AgentState>,
        cx: &mut Context<Self>,
    ) {
        if let Some(sid) = session_id.filter(|s| !s.is_empty()) {
            if self.agent_session_id.as_deref() != Some(sid.as_str()) {
                self.last_screen_model = None;
                self.last_screen_account = None;
                self.screen_account_probed = false;
            }
            self.agent_cleared_sids.remove(&sid);
            self.agent_cleared_at = 0;
            self.agent_session_id = Some(sid);
        }
        if let Some(tp) = transcript_path.filter(|s| !s.is_empty()) {
            self.agent_transcript_path = Some(tp);
        }
        if let Some(st) = state {
            let focused = self.st.borrow().focused;
            let eff = match st {
                AgentState::Done if focused => {
                    self.agent_unread = false;
                    AgentState::Idle
                }
                AgentState::Done => {
                    self.agent_unread = true;
                    AgentState::Done
                }
                other => {
                    self.agent_unread = false;
                    other
                }
            };
            self.hook_state = Some((agent_id.to_string(), eff, Instant::now()));
            if let Some(idx) = self.manifests.iter().position(|m| m.id == agent_id) {
                let prev = self.agent.map(|(_, s)| s);
                self.agent = Some((idx, eff));
                self.agent_seen = Instant::now();
                if self.agent_started.is_none() {
                    self.agent_started = Some(Instant::now());
                }
                self.last_agent = Some(agent::display_name(&self.manifests[idx].id).to_string());
                if prev != Some(eff) {
                    self.agent_state_since = Instant::now();
                    cx.emit(TermEvent::Agent(
                        agent::display_name(&self.manifests[idx].id).to_string(),
                        eff,
                    ));
                }
            }
        }
        cx.notify();
    }

    fn last_agent_id(&self) -> Option<String> {
        let last = self.last_agent.as_deref()?.trim().to_ascii_lowercase();
        if last.is_empty() {
            return None;
        }
        self.manifests
            .iter()
            .find(|m| {
                agent::display_name(&m.id).to_ascii_lowercase() == last
                    || m.id == last
                    || m.aliases.iter().any(|a| a.eq_ignore_ascii_case(&last))
            })
            .map(|m| agent::normalize_id(&m.id))
            .or_else(|| Some(agent::normalize_id(&last)))
    }

    /// Best known normalized agent id across live detection, launch intent, pending lazy resume,
    /// and last seen agent.
    pub fn resolved_agent_id(&self) -> Option<String> {
        self.agent_id()
            .or_else(|| self.launched_agent_id.clone())
            .or_else(|| self.pending_agent_resume.as_ref().map(|p| p.agent_id.clone()))
            .or_else(|| self.last_agent_id())
            .map(|a| agent::normalize_id(&a))
            .filter(|a| !a.is_empty())
    }

    /// Structured Agent session snapshot persisted in `layout.json` so restarts preserve bindings,
    /// titles, context rings, and validated conversation resume commands.
    pub fn saved_agent_session(&self) -> Option<ssh_term_proto::session_store::SavedAgentSession> {
        let agent_id = self.resolved_agent_id();
        let session_id = self
            .agent_session_id
            .clone()
            .or_else(|| self.pending_agent_resume.as_ref().map(|p| p.session_id.clone()))
            .filter(|s| !s.trim().is_empty());
        let transcript_path = self
            .agent_transcript_path
            .clone()
            .or_else(|| {
                self.pending_agent_resume
                    .as_ref()
                    .and_then(|p| p.transcript_path.clone())
            })
            .filter(|s| !s.trim().is_empty());
        if agent_id.is_none() && session_id.is_none() && transcript_path.is_none() {
            return None;
        }
        Some(ssh_term_proto::session_store::SavedAgentSession {
            agent_id,
            session_id,
            transcript_path,
            auto_title: self.auto_title,
        })
    }

    /// Resume command saved into layout snapshots: prefers exact session ID (`agent_resume::plan`),
    /// falling back to generic `--continue` / `resume --last`.
    pub fn resume_command_for_snapshot(&self) -> Option<String> {
        if let Some(pending) = &self.pending_agent_resume {
            return Some(pending.cmd.clone());
        }
        let aid = self.resolved_agent_id()?;
        if let Some(sid) = self.agent_session_id.as_deref() {
            if let Some(cmd) = ssh_term_proto::agent_resume::build_validated_resume_line(&aid, sid) {
                return Some(cmd);
            }
        }
        ssh_term_proto::agent_resume::fallback_continue_command(&aid)
            .or_else(|| ssh_term_proto::session_store::resume_command(&aid))
            .map(str::to_string)
    }

/// Detect whether the user submitted a context- or model-mutating slash command (`/clear`,
/// `/new`, `/reset`, `/compact`, `/model`) at an agent prompt line.
fn detect_agent_context_slash_cmd(
    before_cursor: &str,
    tracked: Option<&str>,
) -> Option<&'static str> {
    let classify = |raw: &str| -> Option<&'static str> {
        let stripped = raw
            .trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, '❯' | '›' | '>' | '»' | '│' | '┃' | '▎' | '▍')
            })
            .trim();
        let first = stripped.split_whitespace().next()?;
        match first.to_ascii_lowercase().as_str() {
            "/clear" | "/new" | "/reset" => Some("clear"),
            "/compact" => Some("compact"),
            "/model" => Some("model"),
            _ => None,
        }
    };
    tracked.and_then(classify).or_else(|| classify(before_cursor))
}

fn shellish_title(s: &str) -> bool {
    let s = s.trim().trim_matches(|c: char| c == '"' || c == '\'');
    let base = s.rsplit(['/', '\\']).next().unwrap_or(s);
    let base = base.split_whitespace().next().unwrap_or(base);
    matches!(
        base.to_ascii_lowercase().as_str(),
        "bash" | "zsh" | "sh" | "fish" | "dash" | "pwsh" | "powershell" | "cmd" | "cmd.exe"
            | "powershell.exe" | "pwsh.exe"
    )
}

fn clip_caption(s: &str) -> String {
    let mut n = 0;
    let mut end = s.len();
    for (i, _) in s.char_indices() {
        n += 1;
        if n > 32 {
            end = i;
            break;
        }
    }
    if end < s.len() {
        format!("{}…", &s[..end])
    } else {
        s.to_string()
    }
}

    // ---------------- input line / suggestions
    fn line_state(&self) -> Option<LineState> {
        let s = self.session.as_ref()?;
        let t = s.term.lock().unwrap();
        let g = t.grid();
        let cur = g.cursor.point;
        let ncols = g.columns();
        let mut first = cur.line.0;
        while first > g.topmost_line().0
            && g[Line(first - 1)][Column(ncols - 1)]
                .flags
                .contains(Flags::WRAPLINE)
        {
            first -= 1;
        }
        let mark = *s.prompt_mark.lock().unwrap();
        let mut before = String::new();
        let mut prompt_col = None;
        for l in first..=cur.line.0 {
            let row = &g[Line(l)];
            let end = if l == cur.line.0 {
                cur.column.0.min(ncols)
            } else {
                ncols
            };
            for col in 0..end {
                if mark == Some((l, col)) {
                    prompt_col = Some(before.chars().count());
                }
                let cell = &row[Column(col)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                before.push(if cell.c == '\0' { ' ' } else { cell.c });
            }
            if l == cur.line.0 && mark == Some((l, end)) {
                prompt_col = Some(before.chars().count());
            }
        }
        let row = &g[cur.line];
        let at_eol = (cur.column.0..ncols).all(|col| {
            let ch = row[Column(col)].c;
            ch == ' ' || ch == '\0'
        });
        let abs_cursor_line = (cur.line.0 - g.topmost_line().0).max(0) as usize;
        Some(LineState {
            before_cursor: before,
            at_eol,
            prompt_col,
            alt_screen: t.mode().contains(TermMode::ALT_SCREEN),
            abs_cursor_line,
        })
    }

    fn current_input(&self) -> Option<String> {
        let ls = self.line_state()?;
        if ls.alt_screen || !ls.at_eol {
            return None;
        }
        Some(
            self.tracker
                .current_input(&ls.before_cursor, ls.prompt_col)?
                .0,
        )
    }
    /// AI grey-text suggestion for the current input, if one has arrived for exactly this prefix.
    fn ai_suggestion(&self) -> Option<String> {
        let (p, s) = self.ai_inline.as_ref()?;
        (self.current_input()?.as_str() == p.as_str()).then(|| s.clone())
    }
    /// Debounced AI completion request (suggest.ai): only when history has nothing, never for
    /// lines containing secrets, never in the alternate screen or while an agent runs.
    fn schedule_ai_suggestion(&mut self, cx: &mut Context<Self>) {
        let cfg = config::get();
        if !(cfg.ai.enabled && cfg.suggest.enabled && cfg.suggest.ai) || self.agent.is_some() {
            return;
        }
        let Some(input) = self.current_input() else {
            return;
        };
        if input.trim().len() < 3 || self.ai_inline.as_ref().is_some_and(|(p, _)| *p == input) {
            return;
        }
        if ssh_term_proto::ai::redact(&input).1 > 0 || ssh_term_proto::suggest::is_sensitive(&input)
        {
            return;
        }
        self.ai_inline_seq += 1;
        let seq = self.ai_inline_seq;
        let Some(mut provider) = cfg.ai.default_provider().cloned() else {
            return;
        };
        provider.model = provider.command_model().to_string();
        provider.max_tokens = provider.max_tokens.min(64);
        let key = crate::secret_store()
            .get(&provider.secret_name())
            .map(|x| x.0)
            .unwrap_or_default();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(600))
                .await;
            let Ok(still) = this.update(cx, |v, _| {
                v.ai_inline_seq == seq && v.current_input().as_deref() == Some(input.as_str())
            }) else {
                return;
            };
            if !still {
                return;
            }
            let inp2 = input.clone();
            let r = cx
                .background_executor()
                .spawn(async move {
                    ssh_term_proto::ai::chat(
                        &provider,
                        &key,
                        ssh_term_proto::ai::COMPLETE_SYSTEM_PROMPT,
                        &format!("Partial command: {inp2}"),
                        None,
                    )
                    .ok()
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.ai_inline_seq != seq {
                    return;
                }
                if let Some(suf) =
                    r.and_then(|r| ssh_term_proto::ai::completion_suffix(&input, &r.text))
                {
                    v.ai_inline = Some((input.clone(), suf));
                    v.st.borrow_mut().suggestion = v.ai_suggestion();
                    v.repaint_grid(cx);
                }
            });
        })
        .detach();
    }
    /// Input the history dropdown may show for: setting on, at a normal prompt (no alternate
    /// screen, no agent CLI, typed text echoed — so not a password prompt), cursor at line end.
    fn hist_pop_input(&self) -> Option<String> {
        let cfg = config::get();
        if !(cfg.suggest.enabled && cfg.suggest.popup)
            || self.agent.is_some()
            || self.search.is_some()
        {
            return None;
        }
        self.current_input().filter(|i| !i.trim().is_empty())
    }
    fn suggest_home(&self) -> Option<String> {
        match self.spec {
            Spec::Local => std::env::var("HOME")
                .or_else(|_| std::env::var("USERPROFILE"))
                .ok(),
            Spec::Ssh(_) => None,
        }
    }
    fn cached_dir_files(&self, cwd: Option<&str>, home: Option<&str>) -> &[DirFile] {
        self.dir_cache
            .as_ref()
            .filter(|c| cwd_matches(Some(&c.cwd), cwd, home))
            .map(|c| c.files.as_slice())
            .unwrap_or(&[])
    }
    fn has_shell_integration(&self) -> bool {
        if self.osc133_seen {
            return true;
        }
        self.session.as_ref().is_some_and(|s| {
            s.exit_seq.load(Ordering::Relaxed) > 0 || s.prompt_mark.lock().unwrap().is_some()
        })
    }
    fn in_alt_screen(&self) -> bool {
        self.mode().contains(TermMode::ALT_SCREEN)
    }
    fn read_lines_between(&self, start_abs: usize, end_abs: usize) -> Vec<String> {
        let Some(s) = &self.session else {
            return vec![];
        };
        let t = s.term.lock().unwrap();
        let g = t.grid();
        let ncols = g.columns();
        if ncols == 0 {
            return vec![];
        }
        let top = g.topmost_line().0;
        let total = (g.bottommost_line().0 - top + 1).max(0) as usize;
        let end = end_abs.min(total);
        let from = start_abs.min(end).max(end.saturating_sub(24));
        if from >= end {
            return vec![];
        }
        let mut out = Vec::new();
        let mut cur = String::new();
        for idx in from..end {
            let row = &g[Line(top + idx as i32)];
            for col in 0..ncols {
                let cell = &row[Column(col)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                cur.push(if cell.c == '\0' { ' ' } else { cell.c });
            }
            if !row[Column(ncols - 1)].flags.contains(Flags::WRAPLINE) {
                out.push(cur.trim_end().to_string());
                cur.clear();
            }
        }
        if !cur.is_empty() {
            out.push(cur.trim_end().to_string());
        }
        out
    }
    fn commit_pending_by_output(&mut self, p: PendingHistCmd) {
        let end_abs = self.abs_cursor_line();
        let lines = if end_abs > p.start_abs_line.saturating_add(1) {
            self.read_lines_between(p.start_abs_line.saturating_add(1), end_abs)
        } else {
            let recent = self.read_lines_between(end_abs.saturating_sub(24), end_abs);
            extract_output_after_cmd(&recent, &p.cmd)
        };
        if ssh_term_proto::suggest::output_looks_failed(&lines) {
            self.history
                .lock()
                .unwrap()
                .penalize_or_evict_failed(&p.cmd, 127);
        } else if self.history.lock().unwrap().add_with_prev(
            &p.cmd,
            p.cwd.as_deref(),
            self.last_ok_cmd.as_deref(),
        ) {
            self.last_ok_cmd = Some(p.cmd);
        }
    }
    fn schedule_pending_hist_settle(&self, seq: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            for _ in 0..3 {
                cx.background_executor()
                    .timer(Duration::from_millis(750))
                    .await;
                let Ok(done) = this.update(cx, |v, _| {
                    if v.pending_hist.as_ref().is_none_or(|p| p.seq != seq)
                        || v.has_shell_integration()
                    {
                        return true;
                    }
                    if v.in_alt_screen() {
                        return false;
                    }
                    if v.last_activity.elapsed() >= Duration::from_millis(400) {
                        if let Some(p) = v.pending_hist.take() {
                            v.commit_pending_by_output(p);
                        }
                        return true;
                    }
                    false
                }) else {
                    return;
                };
                if done {
                    return;
                }
            }
        })
        .detach();
    }
    fn maybe_refresh_snippets(&mut self, cx: &mut Context<Self>) {
        let cfg = config::get();
        if !cfg.suggest.enabled || !cfg.suggest.include_snippets || self.snippets_loading {
            return;
        }
        if self
            .snippets_fetched_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs(15))
        {
            return;
        }
        self.snippets_loading = true;
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async {
                    ssh_term_proto::snippets::load()
                        .into_iter()
                        .filter_map(|sn| {
                            let body = sn.body.trim();
                            if body.is_empty() || body.contains('\n') || body.contains('\r') {
                                return None;
                            }
                            Some(SnippetCandidate {
                                cmd: body.to_string(),
                                name: sn.name,
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.snippets_loading = false;
                v.snippets_fetched_at = Some(Instant::now());
                let changed = v.snippet_cache != loaded;
                v.snippet_cache = loaded;
                if changed {
                    if let Some(input) = v.hist_pop.as_ref().map(|p| p.input.clone()) {
                        let items = v.hist_pop_items(&input);
                        if items.is_empty() {
                            v.hist_pop = None;
                        } else if let Some(p) = v.hist_pop.as_mut() {
                            let max_idx = items.len().saturating_sub(1);
                            p.items = items;
                            p.sel = p.sel.map(|i| i.min(max_idx));
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
    fn maybe_refresh_dir_cache(&mut self, force: bool, cx: &mut Context<Self>) {
        self.maybe_refresh_snippets(cx);
        let cfg = config::get();
        if !cfg.suggest.enabled || (!cfg.suggest.dir_files && !cfg.suggest.dir_aware) {
            return;
        }
        let Some(cwd) = self.shell_cwd() else {
            return;
        };
        let home = self.suggest_home();
        if let Some(c) = &self.dir_cache {
            if cwd_matches(Some(&c.cwd), Some(&cwd), home.as_deref()) {
                if c.in_flight {
                    return;
                }
                let ttl = if force {
                    Duration::from_millis(600)
                } else {
                    Duration::from_secs(5)
                };
                if c.fetched_at.elapsed() < ttl {
                    return;
                }
            }
        }
        let keep_files = self
            .dir_cache
            .as_ref()
            .filter(|c| cwd_matches(Some(&c.cwd), Some(&cwd), home.as_deref()))
            .map(|c| c.files.clone())
            .unwrap_or_default();
        self.dir_cache = Some(DirCmdCache {
            cwd: cwd.clone(),
            files: keep_files,
            fetched_at: Instant::now(),
            in_flight: true,
        });
        let spec = self.spec.clone();
        let cwd_req = cwd.clone();
        cx.spawn(async move |this, cx| {
            let files = cx
                .background_executor()
                .spawn(async move {
                    match spec {
                        Spec::Local => list_local_dir_files(&cwd_req),
                        Spec::Ssh(target) => list_remote_dir_files(&target, &cwd_req),
                    }
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                let h = v.suggest_home();
                if let Some(c) = v.dir_cache.as_mut() {
                    if cwd_matches(Some(&c.cwd), Some(&cwd), h.as_deref()) {
                        c.in_flight = false;
                        c.fetched_at = Instant::now();
                        if let Some(files) = files {
                            c.files = files;
                        }
                        if v.hist_pop.is_some() {
                            v.refresh_hist_pop(cx);
                        }
                        let sug = v.compute_suggestion();
                        if v.st.borrow().suggestion != sug {
                            v.st.borrow_mut().suggestion = sug.or_else(|| v.ai_suggestion());
                            v.repaint_grid(cx);
                        }
                    }
                }
            });
        })
        .detach();
    }
    fn hist_pop_items(&self, input: &str) -> Vec<ssh_term_proto::suggest::Match> {
        let cfg = config::get();
        let cwd = self.shell_cwd();
        let home = self.suggest_home();
        let files = self.cached_dir_files(cwd.as_deref(), home.as_deref());
        let opts = SuggestOptions {
            base: SuggestCtx {
                cwd: cwd.as_deref(),
                home: home.as_deref(),
                dir_files: files,
                dir_aware: cfg.suggest.dir_aware,
                include_dir_files: cfg.suggest.dir_files,
            },
            prev_cmd: self.last_ok_cmd.as_deref(),
            snippets: &self.snippet_cache,
            include_snippets: cfg.suggest.include_snippets,
            now_ts: None,
        };
        self.history
            .lock()
            .unwrap()
            .matches_rich(input, &opts, HIST_POP_MAX)
    }
    /// Keep the dropdown in step with the prompt line. While open it updates at once (no
    /// flicker); opening waits briefly so fast typing does not flash it.
    fn refresh_hist_pop(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.hist_pop_input() else {
            self.hist_pop_dismissed = None;
            if self.hist_pop.take().is_some() {
                cx.notify();
            }
            return;
        };
        self.maybe_refresh_snippets(cx);
        if self.hist_pop.as_ref().is_some_and(|p| p.input == input) {
            return;
        }
        if self.hist_pop_dismissed.as_deref() == Some(input.as_str()) {
            if self.hist_pop.take().is_some() {
                cx.notify();
            }
            return;
        }
        self.hist_pop_dismissed = None;
        if self.hist_pop.is_some() {
            let items = self.hist_pop_items(&input);
            if items.is_empty() {
                self.hist_pop = None;
            } else if let Some(p) = self.hist_pop.as_mut() {
                p.input = input;
                p.items = items;
                p.sel = None;
                p.scroll.scroll_to_item(0);
            }
            cx.notify();
            return;
        }
        self.hist_pop_seq += 1;
        let seq = self.hist_pop_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(HIST_POP_DELAY_MS))
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.hist_pop_seq != seq || v.hist_pop.is_some() {
                    return;
                }
                let Some(now) = v.hist_pop_input() else {
                    return;
                };
                if now != input || v.hist_pop_dismissed.as_deref() == Some(now.as_str()) {
                    return;
                }
                let items = v.hist_pop_items(&now);
                if items.is_empty() {
                    return;
                }
                v.hist_pop = Some(HistPop {
                    input: now,
                    items,
                    sel: None,
                    scroll: gpui::ScrollHandle::new(),
                });
                cx.notify();
            });
        })
        .detach();
    }
    /// Replace the prompt line with history entry `i` (never presses Enter).
    fn hist_pop_accept(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(p) = self.hist_pop.take() else {
            return;
        };
        let Some(m) = p.items.get(i) else { return };
        let Some(s) = self.session.clone() else {
            return;
        };
        let cmd = m.cmd.replace(['\r', '\n'], " ");
        let mut bytes = vec![self.kill_line_byte()];
        bytes.extend_from_slice(cmd.as_bytes());
        s.write(bytes);
        self.tracker.key(Key::KillLine);
        self.tracker.key(Key::Text(&cmd));
        self.ai_inline = None;
        self.st.borrow_mut().suggestion = None;
        self.hist_pop_dismissed = Some(cmd);
        self.scroll_to_bottom(cx);
        cx.notify();
    }
    /// Remove one history entry from the dropdown and refresh candidates + ghost suggestion.
    fn hist_pop_delete(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some((input, cmd, prev_sel)) = self.hist_pop.as_ref().and_then(|p| {
            let item = p.items.get(i)?;
            if !is_deletable_source(item.source) {
                return None;
            }
            Some((p.input.clone(), item.cmd.clone(), p.sel))
        }) else {
            return;
        };
        self.history.lock().unwrap().remove(&cmd);
        let items = self.hist_pop_items(&input);
        if items.is_empty() {
            self.hist_pop = None;
        } else if let Some(p) = self.hist_pop.as_mut() {
            let max_idx = items.len().saturating_sub(1);
            p.items = items;
            p.sel = prev_sel.map(|s| s.min(max_idx));
        }
        let sug = self.compute_suggestion();
        self.st.borrow_mut().suggestion = sug.or_else(|| self.ai_suggestion());
        self.repaint_grid(cx);
        cx.notify();
    }
    /// Keys while the dropdown is open. Returns true when consumed.
    fn hist_pop_key(&mut self, key: &str, shift: bool, cx: &mut Context<Self>) -> bool {
        let Some(p) = self.hist_pop.as_mut() else {
            return false;
        };
        match pop_key(p.sel, p.items.len(), key, shift) {
            PopKey::Select(i) => {
                p.sel = Some(i);
                p.scroll.scroll_to_item(i);
                cx.notify();
                true
            }
            PopKey::Accept(i) => {
                self.hist_pop_accept(i, cx);
                true
            }
            PopKey::Delete(i) => {
                self.hist_pop_delete(i, cx);
                true
            }
            PopKey::Close => {
                self.hist_pop_dismissed = Some(p.input.clone());
                self.hist_pop = None;
                cx.notify();
                true
            }
            // close, then let the key reach the shell (runs the typed line or shell completion)
            PopKey::CloseAndPass => {
                if let Some(p) = self.hist_pop.take() {
                    if key == "tab" {
                        self.hist_pop_dismissed = Some(p.input);
                    }
                }
                cx.notify();
                false
            }
            PopKey::Pass => false,
        }
    }
    fn hist_pop_el(&self, window: &Window, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let p = self.hist_pop.as_ref()?;
        let s = self.session.as_ref()?;
        let (col, line) = {
            let t = s.term.lock().unwrap();
            let g = t.grid();
            if g.display_offset() != 0 {
                return None;
            }
            (g.cursor.point.column.0, g.cursor.point.line.0.max(0))
        };
        let (cw, origin, lh) = {
            let st = self.st.borrow();
            (st.cell_w, st.origin, line_h())
        };
        let th = cur();
        let rows = p.items.len().min(HIST_POP_VISIBLE);
        let h = rows as f32 * HIST_POP_ROW + 10.;
        let x = origin.x + px(col as f32 * cw);
        let below = origin.y + px((line + 1) as f32 * lh + 2.);
        let flip = below + px(h) > window.viewport_size().height - px(8.);
        let (anchor, pos) = if flip {
            (
                gpui::Anchor::BottomLeft,
                point(x, origin.y + px(line as f32 * lh - 2.)),
            )
        } else {
            (gpui::Anchor::TopLeft, point(x, below))
        };
        let mono = SharedString::from(config::get().font.family.clone());
        let badge = |label: SharedString, fg: Hsla, bg: Hsla| {
            div()
                .flex_shrink_0()
                .px(px(5.))
                .h(px(16.))
                .rounded(px(ui::R_SM))
                .bg(bg)
                .flex()
                .items_center()
                .text_size(px(ui::fs_caption()))
                .line_height(px(ui::lh(ui::fs_caption())))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .child(label)
        };
        let mut list = div()
            .id("hist-pop-list")
            .track_scroll(&p.scroll)
            .max_h(px(rows as f32 * HIST_POP_ROW))
            .overflow_y_scroll()
            .flex()
            .flex_col();
        for (i, m) in p.items.iter().enumerate() {
            let selected = p.sel == Some(i);
            let row_group = SharedString::from(format!("hist-pop-row-{i}"));
            let hl: Vec<(std::ops::Range<usize>, gpui::HighlightStyle)> =
                char_to_byte_ranges(&m.cmd, &m.hl)
                    .into_iter()
                    .map(|r| {
                        (
                            r,
                            gpui::HighlightStyle {
                                color: Some(c(th.accent)),
                                font_weight: Some(FontWeight::BOLD),
                                ..Default::default()
                            },
                        )
                    })
                    .collect();
            let text = gpui::StyledText::new(SharedString::from(m.cmd.clone())).with_highlights(hl);
            let (ic, ic_col) = match m.source {
                MatchSource::DirHistory => (crate::ui::IconName::Folder, c(th.accent)),
                MatchSource::ProjectHistory => (crate::ui::IconName::FolderTree, c(th.info)),
                MatchSource::Snippet => (crate::ui::IconName::Bookmark, c(th.success)),
                MatchSource::DirFile => (crate::ui::IconName::FileCode, c(th.overlay1)),
                MatchSource::GlobalHistory => (crate::ui::IconName::Clock, c(th.overlay1)),
            };
            let meta_el = match m.source {
                MatchSource::Snippet => m
                    .meta
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|name| {
                        div()
                            .max_w(px(120.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(ui::fs_caption()))
                            .text_color(c(th.overlay1))
                            .child(SharedString::from(name.to_string()))
                    }),
                MatchSource::DirHistory | MatchSource::ProjectHistory => m
                    .meta
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|freq| {
                        div()
                            .flex_shrink_0()
                            .text_size(px(ui::fs_caption()))
                            .text_color(c(th.overlay1))
                            .child(SharedString::from(freq.to_string()))
                    }),
                _ => None,
            };
            let pill_el = match m.source {
                MatchSource::DirHistory => Some(badge(
                    t("suggest.src_dir").into(),
                    c(th.accent),
                    crate::theme::accent_bg(),
                )),
                MatchSource::ProjectHistory => Some(badge(
                    t("suggest.src_project").into(),
                    c(th.info),
                    c(th.info).opacity(0.14),
                )),
                MatchSource::Snippet => Some(badge(
                    t("suggest.src_snippet").into(),
                    c(th.success),
                    c(th.success).opacity(0.14),
                )),
                MatchSource::DirFile => Some(badge(
                    t("suggest.src_file").into(),
                    c(th.subtext),
                    crate::theme::hover_bg(),
                )),
                MatchSource::GlobalHistory => m
                    .meta
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|freq| {
                        badge(
                            SharedString::from(freq.to_string()),
                            c(th.subtext),
                            crate::theme::hover_bg(),
                        )
                    }),
            };
            let del_el = is_deletable_source(m.source).then(|| {
                ui::row_actions(row_group.clone())
                    .when(selected, |d| d.visible())
                    .child(
                        ui::icon_button_state(
                            ("hist-pop-del", i),
                            crate::ui::IconName::X,
                            ui::IconBtn::Sm,
                            t("suggest.delete_item"),
                            false,
                            true,
                        )
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |v, _, _, cx| {
                            cx.stop_propagation();
                            v.hist_pop_delete(i, cx);
                        })),
                    )
            });
            list = list.child(
                div()
                    .id(("hist-pop", i))
                    .group(row_group)
                    .h(px(HIST_POP_ROW))
                    .flex_shrink_0()
                    .px_2()
                    .mx_1()
                    .rounded(px(ui::R_MD))
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .text_color(c(th.text))
                    .when(selected, |d| d.bg(crate::theme::selected_bg()))
                    .when(!selected, |d| {
                        d.hover(|d| d.bg(crate::theme::hover_bg()))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _, _, cx| {
                            cx.stop_propagation();
                            v.hist_pop_accept(i, cx);
                        }),
                    )
                    .child(crate::ui::icon(ic, ui::IC_SM, ic_col))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .font_family(mono.clone())
                            .text_size(px(ui::fs_body()))
                            .child(text),
                    )
                    .children(meta_el)
                    .children(pill_el)
                    .children(del_el),
            );
        }
        let pop = ui::popover()
            .occlude()
            .min_w(px(260.))
            .max_w(px(640.))
            .py_1()
            .on_mouse_down_out(cx.listener(|v, _, _, cx| {
                if let Some(p) = v.hist_pop.take() {
                    v.hist_pop_dismissed = Some(p.input);
                    cx.notify();
                }
            }))
            .child(list);
        Some(
            gpui::deferred(
                gpui::anchored()
                    .anchor(anchor)
                    .position(pos)
                    .snap_to_window_with_margin(px(ui::EDGE_MARGIN))
                    .child(pop),
            )
            .with_priority(5)
            .into_any_element(),
        )
    }

    fn compute_suggestion(&self) -> Option<String> {
        let cfg = config::get();
        if !cfg.suggest.enabled {
            return None;
        }
        let ls = self.line_state()?;
        if ls.alt_screen || !ls.at_eol {
            return None;
        }
        let (input, _) = self
            .tracker
            .current_input(&ls.before_cursor, ls.prompt_col)?;
        let cwd = self.shell_cwd();
        let home = self.suggest_home();
        let files = self.cached_dir_files(cwd.as_deref(), home.as_deref());
        let opts = SuggestOptions {
            base: SuggestCtx {
                cwd: cwd.as_deref(),
                home: home.as_deref(),
                dir_files: files,
                dir_aware: cfg.suggest.dir_aware,
                include_dir_files: cfg.suggest.dir_files,
            },
            prev_cmd: self.last_ok_cmd.as_deref(),
            snippets: &self.snippet_cache,
            include_snippets: cfg.suggest.include_snippets,
            now_ts: None,
        };
        self.history.lock().unwrap().suggest_rich(&input, &opts)
    }

    fn mode(&self) -> TermMode {
        self.session
            .as_ref()
            .map(|s| *s.term.lock().unwrap().mode())
            .unwrap_or(TermMode::empty())
    }

    pub(crate) fn bracketed_paste_enabled(&self) -> bool {
        self.mode().contains(TermMode::BRACKETED_PASTE)
    }

    fn scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = &self.session {
            let mut t = s.term.lock().unwrap();
            if t.grid().display_offset() != 0 {
                t.scroll_display(Scroll::Bottom);
                drop(t);
                self.unread_while_scrolled = false;
                self.repaint_grid(cx);
                cx.notify();
                return;
            }
        }
        if self.unread_while_scrolled {
            self.unread_while_scrolled = false;
            cx.notify();
        }
    }

    // ---------------- clipboard
    pub fn selection_text(&self) -> Option<String> {
        let (a, b) = self.st.borrow().sel?;
        let block = self.st.borrow().sel_block;
        let (s, e) = if block {
            ((a.0.min(b.0), a.1.min(b.1)), (a.0.max(b.0), a.1.max(b.1)))
        } else if a <= b {
            (a, b)
        } else {
            (b, a)
        };
        let sess = self.session.as_ref()?;
        let t = sess.term.lock().unwrap();
        let g = t.grid();
        let ncols = g.columns();
        let mut out = String::new();
        for l in s.0..=e.0 {
            if l < g.topmost_line().0 || l > g.bottommost_line().0 {
                continue;
            }
            let row = &g[Line(l)];
            let c0 = if block || l == s.0 { s.1 } else { 0 };
            let c1 = if block || l == e.0 {
                e.1.min(ncols - 1)
            } else {
                ncols - 1
            };
            let mut line = String::new();
            for col in c0..=c1 {
                let cell = &row[Column(col)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                line.push(if cell.c == '\0' { ' ' } else { cell.c });
                if let Some(z) = cell.zerowidth() {
                    line.extend(z.iter());
                }
            }
            let wrapped = row[Column(ncols - 1)].flags.contains(Flags::WRAPLINE);
            if block {
                out.push_str(line.trim_end());
                if l != e.0 {
                    out.push('\n');
                }
                continue;
            }
            if wrapped && l != e.0 {
                out.push_str(&line);
            } else {
                out.push_str(line.trim_end());
                if l != e.0 {
                    out.push('\n');
                }
            }
        }
        Some(out)
    }

    /// Copy the selection. Returns false when there is nothing to copy, and does not notify then.
    pub fn copy(&self, cx: &mut Context<Self>) -> bool {
        let Some(t) = self.selection_text().filter(|t| !t.is_empty()) else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(t));
        cx.emit(TermEvent::Copied);
        true
    }

    /// 剪贴板文本；若复制的是文件/文件夹，则返回其完整路径（多个以空格分隔并按目标 shell 加引号）。
    fn clipboard_paste_text(&self, cx: &mut Context<Self>) -> Option<String> {
        if let Some(paths) = ssh_term_proto::clipfiles::read() {
            let win_shell = cfg!(windows) && matches!(self.spec, Spec::Local);
            return Some(ssh_term_proto::clipfiles::format(&paths, win_shell));
        }
        cx.read_from_clipboard().and_then(|i| i.text())
    }

    fn handle_external_drop(&mut self, ps: &ExternalPaths, cx: &mut Context<Self>) {
        if self.embedded() || self.session.is_none() || ps.paths().is_empty() {
            return;
        }
        match &self.spec {
            Spec::Local => {
                let text = ssh_term_proto::clipfiles::format(ps.paths(), cfg!(windows));
                if !text.is_empty() {
                    self.paste_text(text, cx);
                }
            }
            Spec::Ssh(target) => {
                let dest_dir = self.shell_cwd().unwrap_or_else(|| "~".into());
                self.pending_drop = Some(PendingDrop {
                    target: target.clone(),
                    dest_dir,
                    paths: ps.paths().to_vec(),
                });
                cx.notify();
            }
        }
    }

    pub fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self.clipboard_paste_text(cx) else {
            return;
        };
        // multi-line paste outside bracketed-paste mode would execute each line: confirm first
        if config::get().terminal.paste_confirm
            && text.trim_end().contains('\n')
            && !self.mode().contains(TermMode::BRACKETED_PASTE)
        {
            self.pending_paste = Some(text);
            cx.notify();
            return;
        }
        self.paste_text(text, cx);
    }

    fn anchor_tracker(&mut self) {
        if let Some(ls) = self.line_state() {
            if !ls.alt_screen && ls.prompt_col.is_none() {
                self.tracker.anchor_prompt_hint(&ls.before_cursor);
            }
        }
    }

    pub fn paste_text(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else {
            return;
        };
        let pasted_slash = if self.agent.is_some() && (text.ends_with('\n') || text.ends_with('\r')) {
            Self::detect_agent_context_slash_cmd(text.trim_end_matches(['\r', '\n']), None)
        } else {
            None
        };
        let bytes = paste_bytes(&text, self.mode().contains(TermMode::BRACKETED_PASTE));
        self.anchor_tracker();
        self.tracker.key(Key::Other); // pasted text can't be tracked reliably
        self.scroll_to_bottom(cx);
        fanout(&s, bytes);
        if let Some(slash) = pasted_slash {
            if slash == "clear" {
                self.mark_agent_cleared();
            }
            cx.emit(TermEvent::AgentContextChange);
        }
    }

    // ---------------- keyboard
    pub(crate) fn on_key(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.focus.is_focused(window) {
            return;
        }
        let k = &ev.keystroke;
        let m = &k.modifiers;
        let bare_tab = k.key == "tab" && !m.control && !m.alt && !m.platform;
        let Some(s) = self.session.clone() else {
            if bare_tab {
                cx.stop_propagation();
            }
            return;
        };
        self.kick_blink(window, cx);
        if self.quick_select.is_some() {
            self.quick_select_key(k, cx);
            cx.stop_propagation();
            return;
        }
        if self.ai.is_some() && !m.control && !m.alt && !m.platform {
            match k.key.as_str() {
                "escape" => {
                    self.ai_cancel(cx);
                    cx.stop_propagation();
                    return;
                }
                "tab" | "right" if matches!(self.ai, Some(AiCard::Ready { .. })) => {
                    self.ai_insert(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        if self.ctx_menu.is_some() && k.key == "escape" {
            self.ctx_menu = None;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if self.ctx_confirm.is_some() && k.key == "escape" {
            self.ctx_confirm = None;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if self.search.is_some() && k.key == "escape" {
            self.close_search(window, cx);
            cx.stop_propagation();
            return;
        }
        // macOS Cmd+F opens terminal search; Cmd+K clears screen & scrollback
        if cfg!(target_os = "macos") && m.platform && !m.control && !m.alt && !m.shift {
            match k.key.to_ascii_lowercase().as_str() {
                "f" => {
                    self.open_search(None, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "k" => {
                    self.clear_scrollback(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        // app shortcuts
        if m.control && m.shift && !m.alt {
            match k.key.to_ascii_lowercase().as_str() {
                "f" => {
                    self.open_search(None, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "c" => {
                    self.copy(cx);
                    cx.stop_propagation();
                    return;
                }
                "v" => {
                    self.paste(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        // ⌘C on macOS, Ctrl+C on Windows/Linux, only while text is selected.
        // A bare Ctrl+C with no selection still falls through and interrupts the program.
        let has_sel = self.st.borrow().sel.is_some();
        if should_copy_selection(
            cfg!(target_os = "macos"),
            &k.key,
            m.control,
            m.platform,
            m.shift,
            m.alt,
            has_sel,
        ) && self.copy(cx)
        {
            cx.stop_propagation();
            return;
        }
        // ⌘A on macOS selects all text in the terminal buffer (like Terminal.app / Ghostty).
        if cfg!(target_os = "macos")
            && m.platform
            && !m.control
            && !m.alt
            && !m.shift
            && k.key == "a"
        {
            self.select_all_terminal(cx);
            cx.stop_propagation();
            return;
        }
        // ⌘V on macOS, Ctrl+V on Windows/Linux. Ctrl+Shift+V is handled above.
        if should_paste(
            cfg!(target_os = "macos"),
            &k.key,
            m.control,
            m.platform,
            m.shift,
            m.alt,
        ) {
            self.paste(cx);
            cx.stop_propagation();
            return;
        }
        if m.shift && !m.control && k.key == "insert" {
            self.paste(cx);
            cx.stop_propagation();
            return;
        }
        if m.shift
            && !m.control
            && (k.key == "pageup" || k.key == "pagedown")
            && !self.mode().contains(TermMode::ALT_SCREEN)
        {
            let rows = s.size().rows as i32 - 1;
            let (was_scrolled, now_scrolled) = {
                let mut t = s.term.lock().unwrap();
                let before = t.grid().display_offset() > 0;
                t.scroll_display(Scroll::Delta(if k.key == "pageup" { rows } else { -rows }));
                (before, t.grid().display_offset() > 0)
            };
            if !now_scrolled {
                self.unread_while_scrolled = false;
            }
            self.repaint_grid(cx);
            if was_scrolled != now_scrolled {
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        let plain = !m.control && !m.alt && !m.platform && !m.shift;
        if !m.control
            && !m.alt
            && !m.platform
            && self.hist_pop.is_some()
            && self.hist_pop_key(k.key.as_str(), m.shift, cx)
        {
            cx.stop_propagation();
            return;
        }
        let accept = config::get().suggest.accept.clone();
        let key_ok = match accept.as_str() {
            "right" => k.key == "right",
            "tab" => k.key == "tab",
            _ => k.key == "right" || k.key == "tab",
        };
        if plain && key_ok {
            if let Some(sug) = self.compute_suggestion().or_else(|| self.ai_suggestion()) {
                self.ai_inline = None;
                s.write(sug.clone().into_bytes());
                self.tracker.key(Key::Text(&sug));
                self.st.borrow_mut().suggestion = None;
                self.scroll_to_bottom(cx);
                cx.stop_propagation();
                return;
            }
        }
        let app_cursor = self.mode().contains(TermMode::APP_CURSOR);
        let Some(bytes) = key_to_bytes(k, app_cursor) else {
            if bare_tab {
                cx.stop_propagation();
            }
            return;
        };
        match k.key.as_str() {
            "enter" if plain && self.nl_request().is_some() => {
                let req = self.nl_request().unwrap_or_default();
                // clear the typed "# ..." line instead of submitting it (it would be a shell comment anyway)
                s.write(vec![self.kill_line_byte()]);
                self.tracker.key(Key::KillLine);
                self.ai_request(req, cx);
                cx.stop_propagation();
                return;
            }
            "enter" if self.ctx_pending.is_some() => {
                // a command inserted from the context menu: the permission engine decides on Enter
                let cmd = self
                    .line_state()
                    .and_then(|ls| {
                        self.tracker
                            .submitted_input(&ls.before_cursor, ls.prompt_col)
                    })
                    .or_else(|| self.ctx_pending.clone())
                    .unwrap_or_default();
                if self.ctx_gate(cmd, cx) {
                    self.ctx_submit(cx);
                }
                cx.stop_propagation();
                return;
            }
            "enter" => {
                // send Enter to the shell first; history / audit bookkeeping (file appends) must not
                // sit between the key press and the shell seeing it
                let ls = self.line_state();
                fanout(&s, bytes.clone());
                self.enter_sent = true;
                if let Some(ls) = ls {
                    if ls.prompt_col.is_some() {
                        self.osc133_seen = true;
                    }
                    if !ls.alt_screen {
                        if let Some(cmd) = self
                            .tracker
                            .submitted_input(&ls.before_cursor, ls.prompt_col)
                            .filter(|c| !c.trim().is_empty())
                        {
                            let cwd = self.shell_cwd();
                            let ignore_failed = config::get().suggest.ignore_failed;
                            if self.agent.is_none() && ignore_failed {
                                if let Some(prev_pending) = self.pending_hist.take() {
                                    self.commit_pending_by_output(prev_pending);
                                }
                                self.pending_hist_seq += 1;
                                let seq = self.pending_hist_seq;
                                self.pending_hist = Some(PendingHistCmd {
                                    cmd: cmd.clone(),
                                    cwd,
                                    started_at: Instant::now(),
                                    start_abs_line: ls.abs_cursor_line,
                                    seq,
                                });
                                if !self.has_shell_integration() {
                                    self.schedule_pending_hist_settle(seq, cx);
                                }
                            } else if !ignore_failed {
                                if let Some(prev_pending) = self.pending_hist.take() {
                                    if self.history.lock().unwrap().add_with_prev(
                                        &prev_pending.cmd,
                                        prev_pending.cwd.as_deref(),
                                        self.last_ok_cmd.as_deref(),
                                    ) {
                                        self.last_ok_cmd = Some(prev_pending.cmd);
                                    }
                                }
                                let recorded = self.history.lock().unwrap().add_with_prev(
                                    &cmd,
                                    cwd.as_deref(),
                                    self.last_ok_cmd.as_deref(),
                                );
                                if recorded && self.agent.is_none() {
                                    self.last_ok_cmd = Some(cmd.clone());
                                }
                            }
                            // remember the command word for agent identification over SSH (not while an agent runs)
                            if config::get().audit.log_commands {
                                let _ = crate::audit_log().append(
                                    "command",
                                    "user",
                                    &ssh_term_proto::ai::redact(&cmd).0,
                                );
                            }
                            if self.agent.is_none() {
                                self.cmd_started = Some((Instant::now(), cmd.clone()));
                                self.last_command = Some(cmd);
                            } else if let Some(slash) =
                                Self::detect_agent_context_slash_cmd(&ls.before_cursor, Some(&cmd))
                            {
                                if slash == "clear" {
                                    // `/clear` / `/new` / `/reset` starts a fresh agent session on disk;
                                    // drop the old binding so live sync attaches to the new session ID.
                                    self.mark_agent_cleared();
                                }
                                cx.emit(TermEvent::AgentContextChange);
                            }
                        } else if self.agent.is_some() {
                            if let Some(slash) =
                                Self::detect_agent_context_slash_cmd(&ls.before_cursor, None)
                            {
                                if slash == "clear" {
                                    self.mark_agent_cleared();
                                }
                                cx.emit(TermEvent::AgentContextChange);
                            }
                        } else if !self.has_shell_integration() || ls.prompt_col.is_some() {
                            if let Some(prev_pending) = self.pending_hist.take() {
                                if config::get().suggest.ignore_failed {
                                    self.commit_pending_by_output(prev_pending);
                                } else if self.history.lock().unwrap().add_with_prev(
                                    &prev_pending.cmd,
                                    prev_pending.cwd.as_deref(),
                                    self.last_ok_cmd.as_deref(),
                                ) {
                                    self.last_ok_cmd = Some(prev_pending.cmd);
                                }
                            }
                        }
                    } else if self.agent.is_some() {
                        if let Some(slash) =
                            Self::detect_agent_context_slash_cmd(&ls.before_cursor, None)
                        {
                            if slash == "clear" {
                                self.mark_agent_cleared();
                            }
                            cx.emit(TermEvent::AgentContextChange);
                        }
                    }
                }
                self.tracker.key(Key::Enter);
                if let Some(c) = self.dir_cache.as_mut() {
                    c.fetched_at = Instant::now() - Duration::from_secs(10);
                }
            }
            "backspace" => {
                self.tracker.key(Key::Backspace);
            }
            _ if m.control && k.key == "c" => {
                if !self.has_shell_integration() {
                    if let Some(p) = &self.pending_hist {
                        if p.started_at.elapsed() < Duration::from_secs(2) {
                            self.pending_hist = None;
                        } else {
                            let seq = p.seq;
                            self.schedule_pending_hist_settle(seq, cx);
                        }
                    }
                }
                self.tracker.key(Key::Interrupt);
                self.ctx_pending = None;
                self.ctx_confirm = None;
            }
            _ if m.control && k.key == "u" => {
                self.tracker.key(Key::KillLine);
                self.ctx_pending = None;
            }
            _ => {
                let printable = !m.control
                    && !m.alt
                    && !m.platform
                    && bytes.first().is_some_and(|b| *b >= 0x20 && *b != 0x7f);
                if printable {
                    self.tracker
                        .key(Key::Text(std::str::from_utf8(&bytes).unwrap_or("")));
                } else {
                    self.anchor_tracker();
                    self.tracker.key(Key::Other);
                }
            }
        }
        if self.st.borrow().sel.is_some() {
            self.st.borrow_mut().sel = None;
            self.grid.update(cx, |_, cx| cx.notify());
        }
        self.scroll_to_bottom(cx);
        if !std::mem::take(&mut self.enter_sent) {
            fanout(&s, bytes);
        }
        cx.stop_propagation();
    }

    // ---------------- built-in AI: natural language -> command
    /// "# list big files" typed at the prompt (prefix configurable), when AI is enabled.
    fn nl_request(&self) -> Option<String> {
        let cfg = config::get();
        if !cfg.ai.enabled || cfg.ai.nl_prefix.is_empty() {
            return None;
        }
        let ls = self.line_state()?;
        if ls.alt_screen {
            return None;
        }
        let (input, _) = self
            .tracker
            .current_input(&ls.before_cursor, ls.prompt_col)?;
        let rest = input
            .trim_start()
            .strip_prefix(cfg.ai.nl_prefix.as_str())?
            .trim();
        (!rest.is_empty()).then(|| rest.to_string())
    }
    /// Shortcut entry: use the current input line (prefix optional) as the request.
    pub fn ai_from_line(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else {
            return;
        };
        let req = self.nl_request().or_else(|| {
            let ls = self.line_state()?;
            let (input, _) = self
                .tracker
                .current_input(&ls.before_cursor, ls.prompt_col)?;
            let t = input.trim().to_string();
            (!t.is_empty()).then_some(t)
        });
        match req {
            Some(r) => {
                s.write(vec![self.kill_line_byte()]);
                self.tracker.key(Key::KillLine);
                self.ai_request(r, cx);
            }
            None => {
                self.ai = Some(AiCard::Error {
                    request: String::new(),
                    message: tf("ai.nl_hint", &[("prefix", &config::get().ai.nl_prefix)]),
                });
                cx.notify();
            }
        }
    }
    /// Logical screen lines (soft-wrapped rows joined, so a wrapped secret is redacted as a whole).
    fn screen_lines(&self) -> Vec<String> {
        let Some(s) = &self.session else {
            return vec![];
        };
        let t = s.term.lock().unwrap();
        let g = t.grid();
        let ncols = g.columns();
        let mut out = vec![];
        let mut cur = String::new();
        for l in g.topmost_line().0..=g.bottommost_line().0 {
            let row = &g[Line(l)];
            for c in 0..ncols {
                let cell = &row[Column(c)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                cur.push(if cell.c == '\0' { ' ' } else { cell.c });
            }
            if !row[Column(ncols - 1)].flags.contains(Flags::WRAPLINE) {
                out.push(cur.trim_end().to_string());
                cur.clear();
            }
        }
        if !cur.is_empty() {
            out.push(cur.trim_end().to_string());
        }
        out
    }
    /// Names this pane's host is known by (config name, address, user@host:port) for per-host AI rules.
    pub fn ai_host_names(&self) -> Vec<String> {
        match &self.spec {
            Spec::Local => vec!["local".into()],
            Spec::Ssh(t) => {
                let mut v = vec![t.host.clone(), t.label()];
                v.extend(
                    config::get()
                        .all_hosts()
                        .into_iter()
                        .filter(|e| e.host == t.host && e.port.unwrap_or(22) == t.port)
                        .map(|e| e.name),
                );
                v
            }
        }
    }
    /// The host is listed in ai.no_output_hosts (independent of ai.send_output).
    pub fn output_blocked_for_host(&self) -> bool {
        let mut a = config::get().ai.clone();
        a.send_output = true;
        let names = self.ai_host_names();
        !a.output_allowed(&names.iter().map(String::as_str).collect::<Vec<_>>())
    }
    /// ai.send_output and the host is not in ai.no_output_hosts.
    pub fn ai_output_allowed(&self) -> bool {
        let names = self.ai_host_names();
        config::get()
            .ai
            .output_allowed(&names.iter().map(String::as_str).collect::<Vec<_>>())
    }
    /// One-paragraph notice of what an AI request from this pane sends.
    pub fn ai_consent_text(&self) -> String {
        let cfg = config::get();
        let p = cfg
            .ai
            .default_provider()
            .map(|p| format!("{} ({})", p.name, p.base_url))
            .unwrap_or_default();
        tf(
            "ai.consent_body",
            &[
                ("provider", &p),
                ("scope", &cfg.ai.context),
                (
                    "output",
                    &if self.ai_output_allowed() {
                        t("ai.consent_output_yes")
                    } else {
                        t("ai.consent_output_no")
                    },
                ),
                (
                    "redact",
                    &if cfg.ai.redact {
                        t("ai.consent_redact_on")
                    } else {
                        t("ai.consent_redact_off")
                    },
                ),
            ],
        )
    }
    /// Redacted terminal context per the AI settings: (text, redactions, host label).
    /// Absolute line index (scrollback + screen) of the cursor, matching `screen_lines()` indices.
    fn abs_cursor_line(&self) -> usize {
        let Some(s) = &self.session else { return 0 };
        let t = s.term.lock().unwrap();
        let g = t.grid();
        (g.cursor.point.line.0 - g.topmost_line().0).max(0) as usize
    }
    /// Output of an AI plan step for feeding back to the model: lines after the command line up
    /// to the new prompt (last 200), redacted; withheld for no-output hosts / ai.send_output off.
    fn step_output(&self, start: usize, cmd: String, code: Option<i32>) -> StepOutput {
        let allowed = self.ai_output_allowed();
        let output = if !allowed {
            String::new()
        } else {
            let lines = self.screen_lines();
            let end = self.abs_cursor_line().min(lines.len());
            let from = (start + 1).min(end);
            let body: Vec<&str> = lines[from..end].iter().map(String::as_str).collect();
            let body = &body[body.len().saturating_sub(200)..];
            ssh_term_proto::ai::redact(body.join("\n").trim_end()).0
        };
        StepOutput {
            cmd: ssh_term_proto::ai::redact(&cmd).0,
            exit: code,
            output,
            withheld: !allowed,
        }
    }
    /// Run an approved AI plan step and report its exit code and output when the shell signals
    /// completion (OSC 133;D).
    pub(crate) fn ai_run_capture(
        &mut self,
        command: String,
        approved_by: &str,
        tx: flume::Sender<StepOutput>,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_none() {
            let _ = tx.send(StepOutput {
                cmd: command,
                exit: None,
                output: String::new(),
                withheld: true,
            });
            return;
        }
        let tx = match self.pty_gate(&command, true, approved_by, Some(tx), cx) {
            Ok(Some(tx)) => tx,
            Ok(None) => return,
            Err(None) => return, // held for the write_to_pty card
            Err(Some(tx)) => {
                let _ = tx.send(StepOutput {
                    cmd: command,
                    exit: None,
                    output: "[not typed: write_to_pty = deny]".into(),
                    withheld: true,
                });
                return;
            }
        };
        let start = self.abs_cursor_line();
        self.ai_capture = Some((start, command.clone(), tx));
        self.ai_run_now(command, approved_by, cx);
    }
    pub fn ai_context(&self) -> (String, usize, String) {
        let cfg = config::get();
        let screen = self.screen_lines();
        let sel = self.selection_text();
        let inp = ssh_term_proto::ai::ContextInput {
            selection: sel.as_deref(),
            last_command: self.last_command.as_deref(),
            screen: &screen,
        };
        let opts = ssh_term_proto::ai::ContextOpts {
            scope: ssh_term_proto::ai::Scope::from_id(&cfg.ai.context),
            lines: cfg.ai.context_lines as usize,
            send_output: self.ai_output_allowed(),
            redact: cfg.ai.redact,
        };
        let (t, n) = ssh_term_proto::ai::build_context(&inp, &opts);
        (
            t,
            n,
            match &self.spec {
                Spec::Local => "local".to_string(),
                Spec::Ssh(t) => t.label(),
            },
        )
    }
    /// What the chat composer will actually attach. Screen scope sends the recent terminal
    /// text even when `ai.send_output` is off. Hosts in `no_output_hosts` still get only the
    /// last command. The `#` command card keeps using `ai_context`.
    pub fn chat_context(&self) -> (String, usize, String, &'static str) {
        let cfg = config::get();
        let host = match &self.spec {
            Spec::Local => "local".to_string(),
            Spec::Ssh(t) => t.label(),
        };
        let scope = ssh_term_proto::ai::Scope::from_id(&cfg.ai.context);
        let blocked = self.output_blocked_for_host();
        let screen = self.screen_lines();
        let sel = self.selection_text();
        let inp = ssh_term_proto::ai::ContextInput {
            selection: sel.as_deref(),
            last_command: self.last_command.as_deref(),
            screen: &screen,
        };
        let lines = cfg.ai.context_lines as usize;
        let redact = cfg.ai.redact;
        let pack = |scope, send_output| {
            let opts = ssh_term_proto::ai::ContextOpts {
                scope,
                lines,
                send_output,
                redact,
            };
            ssh_term_proto::ai::build_context(&inp, &opts)
        };
        if matches!(scope, ssh_term_proto::ai::Scope::Screen) && !blocked {
            let (t, n) = pack(ssh_term_proto::ai::Scope::Screen, true);
            if !t.trim().is_empty() {
                return (t, n, host, "screen");
            }
        }
        if matches!(scope, ssh_term_proto::ai::Scope::Selection)
            && !blocked
            && self.ai_output_allowed()
        {
            let (t, n) = pack(ssh_term_proto::ai::Scope::Selection, true);
            if !t.trim().is_empty() {
                return (t, n, host, "selection");
            }
        }
        if matches!(scope, ssh_term_proto::ai::Scope::None) {
            return (String::new(), 0, host, "none");
        }
        let (t, n) = pack(ssh_term_proto::ai::Scope::Command, false);
        if t.trim().is_empty() {
            (String::new(), 0, host, "none")
        } else {
            (t, n, host, "command")
        }
    }
    /// For "explain failure": command, exit code, redacted output tail (200 lines, always redacted).
    pub fn failure_context(&self) -> Option<(String, i32, String, String)> {
        let (cmd, code) = self.failed.clone()?;
        let lines = self.screen_lines();
        let tail: Vec<&str> = lines
            .iter()
            .rev()
            .skip_while(|l| l.trim().is_empty())
            .take(200)
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        // hosts in ai.no_output_hosts never send output, not even for "explain failure"
        let (out, _) = if !self.output_blocked_for_host() {
            ssh_term_proto::ai::redact(&tail.join("\n"))
        } else {
            (t("ai.output_withheld").to_string(), 0)
        };
        let (cmd, _) = ssh_term_proto::ai::redact(&cmd);
        Some((
            cmd,
            code,
            out,
            match &self.spec {
                Spec::Local => "local".to_string(),
                Spec::Ssh(t) => t.label(),
            },
        ))
    }
    pub fn ai_request(&mut self, request: String, cx: &mut Context<Self>) {
        let cfg = config::get();
        if !cfg.ai.enabled {
            self.ai = Some(AiCard::Error {
                request,
                message: t("ai.disabled").into(),
            });
            cx.notify();
            return;
        }
        let Some(mut provider) = cfg.ai.default_provider().cloned() else {
            self.ai = Some(AiCard::Error {
                request,
                message: t("ai.no_provider").into(),
            });
            cx.notify();
            return;
        };
        if !cfg.ai.first_send_ack {
            self.ai = Some(AiCard::Consent { request });
            cx.notify();
            return;
        }
        let key = crate::secret_store()
            .get(&provider.secret_name())
            .map(|x| x.0)
            .unwrap_or_default();
        provider.model = provider.command_model().to_string(); // fast model for command generation if set
                                                               // `#` requests still honour send_output. Chat uses chat_context and can send the screen anyway.
        let (ctx_text, mut n_red, _host) = self.ai_context();
        let (req_sent, n2) = if cfg.ai.redact {
            ssh_term_proto::ai::redact(&request)
        } else {
            (request.clone(), 0)
        };
        n_red += n2;
        let shell = match &self.spec {
            Spec::Local => {
                let s = crate::config::get().terminal.shell.clone();
                if s.is_empty() {
                    ssh_term_proto::local::default_shell_path()
                } else {
                    s
                }
            }
            Spec::Ssh(_) => "remote POSIX shell".into(),
        };
        let host = match &self.spec {
            Spec::Local => "local".to_string(),
            Spec::Ssh(t) => t.label(),
        };
        let user = ssh_term_proto::ai::build_user_prompt(&req_sent, &shell, &host, &ctx_text);
        let _ = crate::audit_log().append(
            "ai.request",
            "user",
            &format!(
                "provider={} model={} request={:?} context_scope={} context_chars={} redactions={}",
                provider.name,
                provider.model,
                req_sent,
                cfg.ai.context,
                ctx_text.chars().count(),
                n_red
            ),
        );
        self.ai = Some(AiCard::Loading {
            request: request.clone(),
        });
        cx.notify();
        let pname = provider.name.clone();
        let task = cx.background_executor().spawn(async move {
            ssh_term_proto::ai::chat(
                &provider,
                &key,
                ssh_term_proto::ai::SYSTEM_PROMPT,
                &user,
                None,
            )
            .map_err(|e| format!("{e:#}"))
        });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |v, cx| {
                if !matches!(v.ai, Some(AiCard::Loading { .. })) {
                    return;
                } // cancelled
                v.ai = Some(match r {
                    Ok(reply) => {
                        let (command, explanation) =
                            ssh_term_proto::ai::extract_command(&reply.text);
                        let _ = crate::audit_log().append(
                            "ai.response",
                            "ai",
                            &format!(
                                "command={command:?} latency_ms={}",
                                reply.latency.as_millis()
                            ),
                        );
                        if command.is_empty() {
                            AiCard::Error {
                                request,
                                message: t("ai.empty_reply").into(),
                            }
                        } else {
                            AiCard::Ready {
                                request,
                                command,
                                explanation,
                                redactions: n_red,
                                provider: pname,
                            }
                        }
                    }
                    Err(e) => AiCard::Error {
                        request,
                        message: e,
                    },
                });
                cx.notify();
            });
        })
        .detach();
    }
    fn ai_cancel(&mut self, cx: &mut Context<Self>) {
        self.ai = None;
        cx.notify();
    }
    /// Insert the suggested command at the prompt. Never sends Enter.
    pub fn ai_insert(&mut self, cx: &mut Context<Self>) {
        let Some(AiCard::Ready { command, .. }) = self.ai.clone() else {
            return;
        };
        if self.pty_gate(&command, false, "user", None, cx).is_err() {
            return;
        }
        self.insert_now(command, cx);
    }
    /// Insert text from the chat panel (never presses Enter), through the write_to_pty gate.
    pub(crate) fn ai_insert_text(&mut self, text: String, cx: &mut Context<Self>) {
        if self.pty_gate(&text, false, "user", None, cx).is_err() {
            return;
        }
        self.insert_now(text, cx);
    }
    fn insert_now(&mut self, command: String, cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else {
            return;
        };
        let one_line = command.replace(['\r', '\n'], " ");
        s.write(one_line.clone().into_bytes());
        self.tracker.key(Key::Text(&one_line));
        let _ = crate::audit_log().append("ai.insert", "user", &format!("command={one_line:?}"));
        self.ai = None;
        cx.notify();
    }
    /// Permission-engine verdict for an AI-proposed command in this pane (mode, rules, production host).
    pub fn ai_policy(&self, command: &str) -> (Effect, Risk, String) {
        let cfg = config::get();
        let max = match cfg.permissions.max_auto_risk.as_str() {
            "R0" => Risk::R0,
            "R2" => Risk::R2,
            _ => Risk::R1,
        };
        let prod =
            cfg.permissions.prod_confirm && matches!(&self.spec, Spec::Ssh(t) if t.production);
        let (eff, reason) = policy::decide_host(
            cfg.permissions.mode,
            max,
            &cfg.permissions.rules,
            "ai",
            "exec",
            command,
            cfg.permissions.dangerous_confirm,
            prod,
            &self.audit_host(),
        );
        (eff, policy::classify(command), reason)
    }
    /// Host name used in audit records ("local" for local panes), matching SHELLAX_HOST.
    /// Byte that clears the half-typed input line. Local PowerShell/cmd on Windows (PSReadLine)
    /// ignores Ctrl+U and echoes it as `^U`, so use Esc (RevertLine) there; POSIX shells get Ctrl+U.
    fn kill_line_byte(&self) -> u8 {
        if cfg!(windows) && matches!(self.spec, Spec::Local) {
            0x1b
        } else {
            0x15
        }
    }
    pub fn audit_host(&self) -> String {
        match &self.spec {
            Spec::Local => "local".into(),
            Spec::Ssh(t) => t.host.clone(),
        }
    }
    /// Execute: the permission engine decides (mode + rules); every outcome is audited.
    pub fn ai_execute(&mut self, cx: &mut Context<Self>) {
        let Some(AiCard::Ready { command, .. }) = self.ai.clone() else {
            return;
        };
        let cfg = config::get();
        let max = match cfg.permissions.max_auto_risk.as_str() {
            "R0" => Risk::R0,
            "R2" => Risk::R2,
            _ => Risk::R1,
        };
        let prod =
            cfg.permissions.prod_confirm && matches!(&self.spec, Spec::Ssh(t) if t.production);
        let (eff, reason) = policy::decide_host(
            cfg.permissions.mode,
            max,
            &cfg.permissions.rules,
            "ai",
            "exec",
            &command,
            cfg.permissions.dangerous_confirm,
            prod,
            &self.audit_host(),
        );
        let risk = policy::classify(&command);
        let _ = crate::audit_log().append(
            "ai.exec.decision",
            "policy",
            &format!(
                "mode={} host={} risk={} effect={:?} command={command:?} reason={reason:?}",
                cfg.permissions.mode.label(),
                self.audit_host(),
                risk.label(),
                eff
            ),
        );
        match eff {
            Effect::Allow => self.ai_run(command, "policy", cx),
            Effect::Ask => {
                self.ai = Some(AiCard::Confirm { command, reason });
                cx.notify();
            }
            Effect::Deny => {
                self.ai = Some(AiCard::Denied { command, reason });
                cx.notify();
            }
        }
    }
    fn ai_confirm(&mut self, cx: &mut Context<Self>) {
        let Some(AiCard::Confirm { command, .. }) = self.ai.clone() else {
            return;
        };
        self.ai_run(command, "user", cx);
    }
    /// write_to_pty gate for AI input into this pane. Returns true when the write may proceed now;
    /// otherwise the input is held for the card (ask) or dropped (deny), audited either way.
    fn pty_gate(
        &mut self,
        text: &str,
        enter: bool,
        by: &str,
        tx: Option<flume::Sender<StepOutput>>,
        cx: &mut Context<Self>,
    ) -> Result<Option<flume::Sender<StepOutput>>, Option<flume::Sender<StepOutput>>> {
        let agent = self
            .agent
            .map(|(i, _)| agent::display_name(&self.manifests[i].id).to_string());
        let mut mode = config::get().agents.write_to_pty.clone();
        if let Some(m) = ssh_term_proto::managed::get() {
            mode = m.cap_pty_write(&mode);
        }
        match policy::write_to_pty(&mode, agent.is_some(), self.pty_write_ok) {
            Effect::Allow => {
                if let Some(a) = &agent {
                    let _ = crate::audit_log().append(
                        "write_to_pty",
                        by,
                        &format!(
                            "allow mode={mode} agent={a} host={} chars={}",
                            self.audit_host(),
                            text.chars().count()
                        ),
                    );
                }
                Ok(tx)
            }
            Effect::Ask => {
                let _ = crate::audit_log().append(
                    "write_to_pty",
                    "policy",
                    &format!(
                        "ask mode={mode} agent={} host={} chars={}",
                        agent.unwrap_or_default(),
                        self.audit_host(),
                        text.chars().count()
                    ),
                );
                self.pty_ask = Some((text.to_string(), enter, by.to_string(), tx));
                self.ai = None;
                cx.notify();
                Err(None)
            }
            Effect::Deny => {
                let _ = crate::audit_log().append(
                    "write_to_pty",
                    "policy",
                    &format!(
                        "deny mode={mode} agent={} host={}",
                        agent.unwrap_or_default(),
                        self.audit_host()
                    ),
                );
                self.ai = None;
                cx.notify();
                Err(tx)
            }
        }
    }
    fn pty_answer(&mut self, allow: bool, cx: &mut Context<Self>) {
        let Some((text, enter, by, tx)) = self.pty_ask.take() else {
            return;
        };
        let _ = crate::audit_log().append(
            "write_to_pty",
            "user",
            &format!(
                "{} host={} chars={}",
                if allow { "approved" } else { "rejected" },
                self.audit_host(),
                text.chars().count()
            ),
        );
        if !allow {
            if let Some(tx) = tx {
                let _ = tx.send(StepOutput {
                    cmd: text,
                    exit: None,
                    output: "[not typed: user rejected writing into the agent pane]".into(),
                    withheld: true,
                });
            }
            cx.notify();
            return;
        }
        self.pty_write_ok = true;
        if enter {
            if let Some(tx) = tx {
                let start = self.abs_cursor_line();
                self.ai_capture = Some((start, text.clone(), tx));
            }
            self.ai_run_now(text, &by, cx);
        } else {
            self.insert_now(text, cx);
        }
    }
    pub(crate) fn ai_run(&mut self, command: String, approved_by: &str, cx: &mut Context<Self>) {
        if self
            .pty_gate(&command, true, approved_by, None, cx)
            .is_err()
        {
            return;
        }
        self.ai_run_now(command, approved_by, cx);
    }
    fn ai_run_now(&mut self, command: String, approved_by: &str, cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else {
            return;
        };
        let one_line = command.replace(['\r', '\n'], " ");
        let _ = crate::audit_log().append(
            "ai.exec",
            approved_by,
            &format!("host={} command={one_line:?}", self.audit_host()),
        );
        self.tracker.key(Key::Text(&one_line));
        self.last_command = Some(one_line.clone());
        s.write(format!("{one_line}\r").into_bytes());
        self.tracker.key(Key::Enter);
        self.ai = None;
        self.scroll_to_bottom(cx);
        cx.notify();
    }

    fn ai_card(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let card = self.ai.clone()?;
        let th = cur();
        let (border, title, body, buttons): (Hsla, String, gpui::Div, gpui::Div) = match card {
            AiCard::Loading { request } => (
                c(th.accent),
                tf("ai.card_loading", &[("req", &request)]),
                div(),
                div().flex().gap_2().child(
                    ui::button_sm("ai-cancel", t("ui.cancel"), 0)
                        .on_click(cx.listener(|v, _, _w, cx| v.ai_cancel(cx))),
                ),
            ),
            AiCard::Ready {
                request,
                command,
                explanation,
                redactions,
                provider,
            } => (
                c(th.accent),
                tf(
                    "ai.card_ready",
                    &[("req", &request), ("provider", &provider)],
                ),
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded(px(ui::R_MD))
                            .bg(crate::theme::sub_bg())
                            .font_family(ui::mono_family())
                            .text_size(px(ui::fs_mono_block()))
                            .text_color(c(th.text))
                            .child(command),
                    )
                    .when(!explanation.is_empty(), |d| {
                        d.child(div().text_color(c(th.overlay1)).child(explanation))
                    })
                    .child(
                        div()
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.overlay0))
                            .child(tf(
                                "ai.card_meta",
                                &[
                                    ("n", &redactions),
                                    ("mode", &config::get().permissions.mode.label()),
                                ],
                            )),
                    ),
                div()
                    .flex()
                    .gap_2()
                    .child(
                        ui::button_sm("ai-cancel", t("ai.btn_cancel"), 0)
                            .on_click(cx.listener(|v, _, _w, cx| v.ai_cancel(cx))),
                    )
                    .child(
                        ui::button_sm("ai-exec", t("ai.btn_exec"), 0)
                            .on_click(cx.listener(|v, _, _w, cx| v.ai_execute(cx))),
                    )
                    .child(
                        ui::button_sm("ai-insert", t("ai.btn_insert"), 1)
                            .on_click(cx.listener(|v, _, _w, cx| v.ai_insert(cx))),
                    ),
            ),
            AiCard::Confirm {
                command, reason, ..
            } => (
                c(th.warning),
                t("ai.card_confirm").to_string(),
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded(px(ui::R_MD))
                            .bg(crate::theme::sub_bg())
                            .font_family(ui::mono_family())
                            .text_size(px(ui::fs_mono_block()))
                            .text_color(c(th.text))
                            .child(command),
                    )
                    .child(div().text_color(c(th.warning)).child(reason)),
                div()
                    .flex()
                    .gap_2()
                    .child(
                        ui::button_sm("ai-cancel", t("ui.cancel"), 0).on_click(cx.listener(
                            |v, _, _w, cx| {
                                let _ = crate::audit_log().append(
                                    "ai.exec.rejected",
                                    "user",
                                    &format!("host={}", v.audit_host()),
                                );
                                v.ai_cancel(cx)
                            },
                        )),
                    )
                    .child(
                        ui::button_sm("ai-confirm", t("ai.btn_confirm"), 2)
                            .on_click(cx.listener(|v, _, _w, cx| v.ai_confirm(cx))),
                    ),
            ),
            AiCard::Denied { command, reason } => (
                c(th.error),
                t("ai.card_denied").to_string(),
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded(px(ui::R_MD))
                            .bg(crate::theme::sub_bg())
                            .font_family(ui::mono_family())
                            .text_size(px(ui::fs_mono_block()))
                            .text_color(c(th.text))
                            .child(command),
                    )
                    .child(div().text_color(c(th.error)).child(reason)),
                div().flex().gap_2().child(
                    ui::button_sm("ai-cancel", t("ai.btn_close"), 0)
                        .on_click(cx.listener(|v, _, _w, cx| v.ai_cancel(cx))),
                ),
            ),
            AiCard::Error { request, message } => (
                c(th.error),
                if request.is_empty() {
                    t("ai.card_hint").to_string()
                } else {
                    tf("ai.card_error", &[("req", &request)])
                },
                div().text_color(c(th.error)).child(message),
                div().flex().gap_2().child(
                    ui::button_sm("ai-cancel", t("ai.btn_close"), 0)
                        .on_click(cx.listener(|v, _, _w, cx| v.ai_cancel(cx))),
                ),
            ),
            AiCard::Consent { request } => (
                c(th.warning),
                t("ai.consent_title").to_string(),
                div()
                    .text_color(c(th.subtext))
                    .child(self.ai_consent_text()),
                div()
                    .flex()
                    .gap_2()
                    .child(
                        ui::button_sm("ai-cancel", t("ui.cancel"), 0)
                            .on_click(cx.listener(|v, _, _w, cx| v.ai_cancel(cx))),
                    )
                    .child(ui::button_sm("ai-consent", t("ai.consent_ok"), 1).on_click(
                        cx.listener(move |v, _, _w, cx| {
                            crate::ai_consent_ack();
                            v.ai_request(request.clone(), cx)
                        }),
                    )),
            ),
        };
        Some(
            div()
                .id("ai-card")
                .occlude()
                .absolute()
                .bottom(px(12.))
                .left(px(12.))
                .right(px(12.))
                .p_3()
                .rounded(px(ui::R_LG))
                .bg(crate::theme::overlay_card_bg(1.0))
                .border_1()
                .border_color(crate::theme::overlay_border())
                .shadow(crate::chrome::soft_shadow(true))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .flex()
                .flex_col()
                .gap_2()
                .text_size(px(ui::fs_small()))
                .text_color(c(th.text))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(crate::ui::icon(
                            crate::ui::IconName::Sparkles,
                            ui::IC_SM,
                            border,
                        ))
                        .child(
                            div()
                                .text_size(px(ui::fs_title()))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        ),
                )
                .child(body)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.overlay0))
                                .child(t("ai.card_keys")),
                        )
                        .child(buttons.flex_shrink_0()),
                )
                .into_any_element(),
        )
    }

    // ---------------- mouse
    fn cell_at(&self, p: gpui::Point<Pixels>) -> (usize, usize) {
        let st = self.st.borrow();
        let x = (f32::from(p.x - st.origin.x) / st.cell_w).max(0.0) as usize;
        let y = (f32::from(p.y - st.origin.y) / line_h()).max(0.0) as usize;
        let sz = self
            .session
            .as_ref()
            .map(|s| s.size())
            .unwrap_or(Size { cols: 80, rows: 24 });
        (
            y.min(sz.rows.saturating_sub(1)),
            x.min(sz.cols.saturating_sub(1)),
        )
    }
    fn offset(&self) -> usize {
        self.session
            .as_ref()
            .map(|s| s.term.lock().unwrap().grid().display_offset())
            .unwrap_or(0)
    }
    fn to_buf(&self, (row, col): (usize, usize)) -> BPoint {
        (row as i32 - self.offset() as i32, col)
    }

    /// Whether mouse events go to the application (vim/htop) rather than local selection.
    fn mouse_reporting(&self, shift: bool) -> bool {
        !shift
            && config::get().terminal.mouse_reporting
            && self.mode().intersects(TermMode::MOUSE_MODE)
    }

    fn report_mouse(
        &mut self,
        button: u8,
        pressed: bool,
        cell: (usize, usize),
        mods: &gpui::Modifiers,
    ) {
        let Some(s) = &self.session else { return };
        let mode = self.mode();
        let mut b = button;
        if mods.shift {
            b += 4;
        }
        if mods.alt {
            b += 8;
        }
        if mods.control {
            b += 16;
        }
        s.write(encode_mouse(
            b,
            pressed,
            cell.0,
            cell.1,
            mode.contains(TermMode::SGR_MOUSE),
        ));
    }

    fn in_scrollbar(&self, p: gpui::Point<Pixels>) -> bool {
        let hist = self
            .session
            .as_ref()
            .map(|s| s.term.lock().unwrap().grid().history_size())
            .unwrap_or(0);
        if hist == 0 {
            return false;
        }
        let b = self.st.borrow().bounds;
        // The track is the rightmost SCROLLBAR_W px. A wider slop would land on the last cell
        // now that the gutter is no longer kept empty.
        p.x >= b.origin.x + b.size.width - px(SCROLLBAR_W) && p.x <= b.origin.x + b.size.width
    }

    fn scrollbar_jump(&mut self, p: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        let Some(s) = &self.session else { return };
        let b = self.st.borrow().bounds;
        let frac = (f32::from(p.y - b.origin.y) / f32::from(b.size.height)).clamp(0.0, 1.0);
        let (was_scrolled, now_scrolled) = {
            let mut t = s.term.lock().unwrap();
            let hist = t.grid().history_size();
            let target = ((1.0 - frac) * hist as f32).round() as i32;
            let cur_off = t.grid().display_offset() as i32;
            let before = cur_off > 0;
            t.scroll_display(Scroll::Delta(target - cur_off));
            (before, t.grid().display_offset() > 0)
        };
        self.quick_select = None;
        if !now_scrolled {
            self.unread_while_scrolled = false;
        }
        self.repaint_grid(cx);
        if was_scrolled != now_scrolled {
            cx.notify();
        }
    }

    fn on_mouse_down(
        &mut self,
        btn: MouseButton,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        self.kick_blink(window, cx);
        if self.quick_select.take().is_some() {
            cx.notify();
        }
        if btn == MouseButton::Left
            && self.in_scrollbar(ev.position)
            && !self.mode().contains(TermMode::ALT_SCREEN)
        {
            self.scroll_drag = true;
            self.scrollbar_jump(ev.position, cx);
            return;
        }
        let cell = self.cell_at(ev.position);
        if self.mouse_reporting(ev.modifiers.shift) {
            let code = match btn {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
                _ => return,
            };
            self.mouse_down_btn = Some(code);
            self.last_mouse_cell = Some(cell);
            self.report_mouse(code, true, cell, &ev.modifiers);
            return;
        }
        match btn {
            MouseButton::Left => {
                // Ctrl/Cmd+click opens OSC 8 hyperlinks, plain-text URLs, or file paths
                if ev.modifiers.control || ev.modifiers.platform {
                    if let Some(uri) = self.link_at(cell) {
                        cx.open_url(&uri);
                        return;
                    }
                    if let Some(hit) = self.path_hit_at(cell) {
                        self.open_path_hit(hit, cx);
                        return;
                    }
                }
                let p = self.to_buf(cell);
                // Shift+click extends an existing selection instead of clearing it.
                if ev.modifiers.shift && ev.click_count == 1 {
                    let extended = {
                        let mut st = self.st.borrow_mut();
                        if let Some((a, _)) = st.sel {
                            st.sel = Some((a, p));
                            true
                        } else {
                            false
                        }
                    };
                    if extended {
                        self.sel_mode = SelMode::Char;
                        self.selecting = true;
                        self.grid.update(cx, |_, cx| cx.notify());
                        return;
                    }
                }
                let block_mod = if config::get().terminal.block_select == "ctrl" {
                    ev.modifiers.control
                } else {
                    ev.modifiers.alt
                };
                let (mode, span) = if ev.click_count >= 3 {
                    (SelMode::Line, self.line_bounds_at(p))
                } else if ev.click_count == 2 {
                    (SelMode::Word, self.word_bounds_at(p))
                } else {
                    (SelMode::Char, (p, p))
                };
                {
                    let mut st = self.st.borrow_mut();
                    st.sel_block = block_mod && mode == SelMode::Char;
                    st.sel = Some(span);
                }
                self.sel_mode = mode;
                self.sel_anchor = Some(span);
                self.selecting = true;
                self.grid.update(cx, |_, cx| cx.notify());
            }
            MouseButton::Middle => self.paste(cx),
            MouseButton::Right => {
                if should_right_click_paste(config::get().terminal.right_click_paste, &ev.modifiers)
                {
                    self.paste(cx);
                } else {
                    self.open_ctx_menu(ev.position, cell, cx);
                }
            }
            _ => {}
        }
    }

    // ---------------- right-click context menu (PRD 5.20)
    fn ssh_target(&self) -> Option<SshTarget> {
        match &self.spec {
            Spec::Ssh(t) => Some(t.clone()),
            Spec::Local => None,
        }
    }
    fn ctx_place(&self) -> ssh_term_proto::ctxmenu::Place {
        ssh_term_proto::ctxmenu::Place::Terminal {
            remote: matches!(self.spec, Spec::Ssh(_)),
        }
    }
    /// Run `cmd` (no newline) once the shell is connected. Retries until then.
    pub fn queue_cd(&mut self, cmd: String, cx: &mut Context<Self>) {
        self.pending_cd = Some(cmd);
        cx.spawn(async move |this, cx| {
            for _ in 0..24 {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let done = this.update(cx, |v, _| v.try_flush_cd()).unwrap_or(true);
                if done {
                    return;
                }
            }
        })
        .detach();
    }
    /// true when there is nothing left to send.
    fn try_flush_cd(&mut self) -> bool {
        if self.pending_cd.is_none() {
            return true;
        }
        let Some(s) = self.session.clone() else {
            return true;
        };
        if !s.connected.load(Ordering::Acquire) || s.exited.load(Ordering::Acquire) {
            return s.exited.load(Ordering::Acquire);
        }
        if let Some(cmd) = self.pending_cd.take() {
            s.write(format!("{cmd}\r").into_bytes());
        }
        true
    }
    /// Shell cwd for the path bar and for layout save. OSC 7 / OSC 9;9 (the shell's report)
    /// wins over the process probe. A bare folder name, the kind a window title carries, is
    /// not treated as a directory.
    pub fn shell_cwd(&self) -> Option<String> {
        let s = self.session.as_ref()?;
        let osc = s.osc7_cwd.lock().unwrap().clone();
        let from_osc = ssh_term_proto::session_store::pick_saved_cwd(osc.as_deref(), None, None);
        if !from_osc.is_empty() {
            return Some(from_osc);
        }
        let process = s.cwd_probe.lock().unwrap().as_ref().and_then(|f| f());
        let from_proc =
            ssh_term_proto::session_store::pick_saved_cwd(None, process.as_deref(), None);
        if !from_proc.is_empty() {
            return Some(from_proc);
        }
        let prompt = {
            let t = s.term.lock().unwrap();
            let g = t.grid();
            ssh_term_proto::ctxmenu::prompt_cwd(&row_chars(g, g.cursor.point.line.0))
        };
        let c = ssh_term_proto::session_store::pick_saved_cwd(None, None, prompt.as_deref());
        (!c.is_empty()).then_some(c)
    }
    /// Enter `path` in this shell. Clears a half-typed line first.
    pub fn cd_to(&mut self, path: &str, cx: &mut Context<Self>) {
        let cmd = cd_command_for(path);
        let Some(s) = self.session.clone() else {
            return;
        };
        if !s.connected.load(Ordering::Acquire) || s.exited.load(Ordering::Acquire) {
            self.queue_cd(cmd, cx);
            return;
        }
        let mut bytes = ssh_term_proto::ctxmenu::insert_bytes(&cmd);
        bytes[0] = self.kill_line_byte();
        bytes.push(b'\r');
        s.write(bytes);
        self.tracker.key(Key::KillLine);
        self.tracker.key(Key::Text(&cmd));
        self.tracker.key(Key::Enter);
        self.last_command = Some(cmd.clone());
        let _ = crate::audit_log().append("cwd.cd", "user", &cmd);
        self.scroll_to_bottom(cx);
        cx.notify();
    }
    /// Text of a screen row with wide-char spacers removed, and the char index of `col`.
    fn line_at(&self, (row, col): (usize, usize)) -> Option<(String, usize)> {
        let s = self.session.as_ref()?;
        let t = s.term.lock().unwrap();
        let g = t.grid();
        let line = row as i32 - g.display_offset() as i32;
        let r = &g[Line(line)];
        let (mut text, mut idx) = (String::new(), 0);
        let mut n = 0;
        for c in 0..g.columns() {
            let cell = &r[Column(c)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                if c == col {
                    idx = n.max(1) - 1;
                }
                continue;
            }
            if c == col {
                idx = n;
            }
            text.push(if cell.c == '\0' { ' ' } else { cell.c });
            n += 1;
        }
        Some((text, idx))
    }
    /// Logical line bounds (following `Flags::WRAPLINE` backward and forward) for triple-click.
    fn line_bounds_at(&self, p: BPoint) -> (BPoint, BPoint) {
        let Some(s) = &self.session else {
            return ((p.0, 0), (p.0, usize::MAX >> 1));
        };
        let t = s.term.lock().unwrap();
        let g = t.grid();
        let (start_l, end_l) = logical_line_range(g, p.0);
        ((start_l, 0), (end_l, usize::MAX >> 1))
    }
    /// Semantic word / filename bounds across soft-wrapped lines for double-click selection.
    fn word_bounds_at(&self, p: BPoint) -> (BPoint, BPoint) {
        let Some(s) = &self.session else {
            return (p, p);
        };
        let custom_seps = config::get().terminal.word_separators.clone();
        let t = s.term.lock().unwrap();
        let g = t.grid();
        let ncols = g.columns();
        if ncols == 0 {
            return (p, p);
        }
        let (start_l, end_l) = logical_line_range(g, p.0);
        let mut flat: Vec<(BPoint, BPoint, char)> = Vec::new();
        let mut target_idx: Option<usize> = None;
        for l in start_l..=end_l {
            let row = &g[Line(l)];
            for c in 0..ncols {
                let cell = &row[Column(c)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    if l == p.0 && c == p.1 && !flat.is_empty() {
                        target_idx = Some(flat.len() - 1);
                    }
                    continue;
                }
                let end_col = if cell.flags.contains(Flags::WIDE_CHAR) && c + 1 < ncols {
                    c + 1
                } else {
                    c
                };
                if l == p.0 && c == p.1 {
                    target_idx = Some(flat.len());
                }
                let ch = if cell.c == '\0' { ' ' } else { cell.c };
                flat.push(((l, c), (l, end_col), ch));
            }
        }
        let Some(idx) = target_idx else {
            return (p, p);
        };
        let chars: Vec<char> = flat.iter().map(|(_, _, ch)| *ch).collect();
        let (s_idx, e_idx) = semantic_word_span(&chars, idx, &custom_seps);
        (flat[s_idx].0, flat[e_idx].1)
    }

    pub fn open_ctx_menu(
        &mut self,
        pos: gpui::Point<Pixels>,
        cell: (usize, usize),
        cx: &mut Context<Self>,
    ) {
        use ssh_term_proto::ctxmenu::{
            detect_at, is_windows_path, looks_like_ls_line, relative_to_cwd, resolve,
            resolve_selection_paths, FileObj, Found, SelectionPaths, Target,
        };
        self.ctx_sel_paths = None;
        let sel = self.selection_text().filter(|s| !s.trim().is_empty());
        let is_local = matches!(self.spec, Spec::Local);
        let cwd = self.shell_cwd();
        let home = is_local
            .then(|| {
                std::env::var("USERPROFILE")
                    .ok()
                    .or_else(|| std::env::var("HOME").ok())
            })
            .flatten();
        let line_info = self.line_at(cell);
        let mut note = None;
        let target = if let Some(sel) = sel {
            let detected_path = line_info
                .as_ref()
                .and_then(|(line, ci)| detect_at(line, *ci))
                .and_then(|d| match d.found {
                    Found::Path { path, .. } => Some(path),
                    _ => None,
                });
            let on_ls_line = line_info
                .as_ref()
                .is_some_and(|(line, _)| looks_like_ls_line(line));
            self.ctx_sel_paths = resolve_selection_paths(
                &sel,
                detected_path.as_deref(),
                cwd.as_deref(),
                home.as_deref(),
                on_ls_line,
                |p| is_local && std::path::Path::new(p).exists(),
            );
            Target::Selection(sel)
        } else {
            let mut blank = || {
                let paste = self
                    .clipboard_paste_text(cx)
                    .filter(|t| !t.trim().is_empty());
                if paste.is_none() {
                    note = Some(t("cm.clipboard_empty").to_string());
                }
                Target::Blank { paste }
            };
            match line_info {
                None => blank(),
                Some((line, ci)) => match detect_at(&line, ci).map(|d| d.found) {
                    Some(Found::Url(u)) => Target::Url(u),
                    Some(Found::HostPort { host, port }) => Target::HostPort { host, port },
                    Some(Found::Path { path, .. }) => {
                        let (p, ok) = resolve(&path, cwd.as_deref(), home.as_deref());
                        if !ok {
                            note = Some(t("cm.cwd_unknown").to_string());
                        }
                        let is_dir = path.ends_with('/') || path.ends_with('\\');
                        let p = if p.len() > 3 || (!is_windows_path(&p) && p.len() > 1) {
                            p.trim_end_matches(['/', '\\']).to_string()
                        } else {
                            p
                        };
                        if ok {
                            if let Some(rel) = relative_to_cwd(&p, cwd.as_deref()) {
                                if rel != p {
                                    self.ctx_sel_paths = Some(SelectionPaths {
                                        full: None,
                                        relative: Some(rel),
                                    });
                                }
                            }
                        }
                        Target::Files(vec![FileObj {
                            path: p,
                            is_dir,
                            mode: 0,
                        }])
                    }
                    None => blank(),
                },
            }
        };
        let key = crate::ctxmenu_view::host_key(self.ssh_target().as_ref());
        let mut menu = crate::ctxmenu_view::build(
            target,
            self.ctx_place(),
            &self.audit_host(),
            key,
            pos,
            note,
        );
        self.append_term_ctx_items(&mut menu);
        self.ctx_menu = Some(menu);
        if let Some(rx) = crate::ctxmenu_view::ensure_probe(self.ssh_target()) {
            cx.spawn(async move |this, cx| {
                let _ = rx.recv_async().await;
                let _ = this.update(cx, |v, cx| {
                    if let Some(m) = &v.ctx_menu {
                        let (pl, h) = (v.ctx_place(), v.audit_host());
                        let mut rebuilt = m.rebuilt(pl, &h);
                        v.append_term_ctx_items(&mut rebuilt);
                        v.ctx_menu = Some(rebuilt);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }
    fn append_term_ctx_items(&self, m: &mut crate::ctxmenu_view::MenuState) {
        if let Some(sp) = &self.ctx_sel_paths {
            let anchor = m
                .menu
                .items
                .iter()
                .position(|i| i.id == "copy" || i.id == "copy_path");
            if let Some(pos) = anchor {
                let group = m.menu.items[pos].group;
                let mut insert_at = pos + 1;
                if let Some(full) = &sp.full {
                    m.menu.items.insert(
                        insert_at,
                        ssh_term_proto::ctxmenu::MenuItem {
                            id: "copy_full_path".into(),
                            label: t("cm.copy_full_path").into(),
                            act: ssh_term_proto::ctxmenu::Act::Copy(full.clone()),
                            missing: vec![],
                            hint: None,
                            unknown: false,
                            custom: false,
                            group,
                        },
                    );
                    insert_at += 1;
                }
                if let Some(rel) = &sp.relative {
                    m.menu.items.insert(
                        insert_at,
                        ssh_term_proto::ctxmenu::MenuItem {
                            id: "copy_rel_path".into(),
                            label: t("cm.copy_rel_path").into(),
                            act: ssh_term_proto::ctxmenu::Act::Copy(rel.clone()),
                            missing: vec![],
                            hint: None,
                            unknown: false,
                            custom: false,
                            group,
                        },
                    );
                }
            }
        }
        let has_cmd_marks = self
            .session
            .as_ref()
            .is_some_and(|s| !s.cmd_marks.lock().unwrap().is_empty());
        if has_cmd_marks {
            let group = m
                .menu
                .items
                .last()
                .map(|i| i.group.saturating_add(1))
                .unwrap_or(0);
            m.menu.items.push(ssh_term_proto::ctxmenu::MenuItem {
                id: "copy_last_output".into(),
                label: t("ui.copy_last_output").into(),
                act: ssh_term_proto::ctxmenu::Act::Copy(String::new()),
                missing: vec![],
                hint: None,
                unknown: false,
                custom: false,
                group,
            });
        }
        if crate::chat_view::dock_open() {
            let group = m
                .menu
                .items
                .last()
                .map(|i| i.group.saturating_add(1))
                .unwrap_or(0);
            m.menu.items.push(ssh_term_proto::ctxmenu::MenuItem {
                id: "ai_context".into(),
                label: t("cm.use_ai_context").into(),
                act: ssh_term_proto::ctxmenu::Act::UseAiContext,
                missing: vec![],
                hint: None,
                unknown: false,
                custom: false,
                group,
            });
        }
    }
    fn ctx_pick(&mut self, i: usize, w: &mut Window, cx: &mut Context<Self>) {
        use ssh_term_proto::ctxmenu::Act;
        let Some(m) = self.ctx_menu.take() else {
            return;
        };
        let Some(item) = m.menu.items.get(i).cloned() else {
            return;
        };
        cx.emit(TermEvent::Audit(
            "ctxmenu.pick",
            format!(
                "host={} item={} custom={}",
                self.audit_host(),
                item.id,
                item.custom
            ),
        ));
        if item.id == "copy_last_output" {
            self.copy_last_output(cx);
            cx.notify();
            return;
        }
        match item.act {
            Act::Insert(cmd) => self.insert_command(&cmd, cx),
            Act::Copy(text) => {
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    cx.emit(TermEvent::Copied);
                }
            }
            Act::OpenEditor(p) => cx.emit(TermEvent::CtxEditor(p)),
            Act::CdNewTab(d) => cx.emit(TermEvent::CtxCdTab(d)),
            Act::OpenUrl(u) => cx.open_url(&u),
            Act::Search(q) => {
                self.open_search(Some(q.replace('\n', " ")), w, cx);
            }
            Act::AiExplain(text) => cx.emit(TermEvent::CtxAiExplain(text)),
            Act::OpenTool(id, text) => cx.emit(TermEvent::CtxOpenTool(id, text)),
            Act::PasteInput(text) => self.insert_text(&text),
            Act::UseAiContext => cx.emit(TermEvent::CtxUseAi),
            Act::Download(_)
            | Act::Upload(_)
            | Act::SftpView(_)
            | Act::SftpDelete(_)
            | Act::SftpRename(_)
            | Act::SftpChmod(_)
            | Act::SftpCopy(_)
            | Act::SftpCut(_) => {}
        }
        cx.notify();
    }
    /// Type text into the input line as one line, without Enter.
    pub fn insert_text(&mut self, text: &str) {
        if let Some(s) = self.session.clone() {
            let one = text.replace(['\r', '\n'], " ");
            s.write(one.clone().into_bytes());
            self.tracker.key(Key::Text(&one));
        }
    }
    fn ctx_close(&mut self, cx: &mut Context<Self>) {
        if self.ctx_menu.take().is_some() {
            cx.notify();
        }
    }
    pub fn ready(&self) -> bool {
        self.session.is_some()
    }
    /// Multi-line insert is only safe when the shell will not execute the pasted newlines.
    pub fn can_paste_block(&self) -> bool {
        self.ready() && self.mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// Permission verdict for a saved script. Any deny stops the whole script; any ask waits for the panel.
    pub fn gate_script(&self, lines: &[String]) -> ScriptGate {
        let cfg = config::get();
        let max = match cfg.permissions.max_auto_risk.as_str() {
            "R0" => Risk::R0,
            "R2" => Risk::R2,
            _ => Risk::R1,
        };
        let prod =
            cfg.permissions.prod_confirm && matches!(&self.spec, Spec::Ssh(t) if t.production);
        let mut asks = vec![];
        for line in lines {
            let (eff, why) = policy::decide_host(
                cfg.permissions.mode,
                max,
                &cfg.permissions.rules,
                "user:snippet",
                "exec",
                line,
                cfg.permissions.dangerous_confirm,
                prod,
                &self.audit_host(),
            );
            let risk = policy::classify(line);
            let _ = crate::audit_log().append(
                "snippet.decision",
                "policy",
                &format!(
                    "host={} risk={} effect={eff:?} command={:?} reason={why:?}",
                    self.audit_host(),
                    risk.label(),
                    ssh_term_proto::ai::redact(line).0
                ),
            );
            match eff {
                Effect::Deny => {
                    return ScriptGate::Deny {
                        line: line.clone(),
                        why,
                    }
                }
                Effect::Ask => asks.push(format!("{line} — {why}")),
                Effect::Allow => {}
            }
        }
        if asks.is_empty() {
            ScriptGate::Allow
        } else {
            ScriptGate::Ask(asks)
        }
    }

    /// Clear the prompt, then send each line with Enter. Caller has already passed the permission gate.
    pub fn run_script_lines(&mut self, lines: &[String], cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else {
            return;
        };
        let mut bytes = vec![self.kill_line_byte()];
        let cwd = self.shell_cwd();
        for line in lines {
            let one = line.replace(['\r', '\n'], " ");
            bytes.extend(one.as_bytes());
            bytes.push(b'\r');
            self.history.lock().unwrap().add_in(&one, cwd.as_deref());
            if config::get().audit.log_commands {
                let _ = crate::audit_log().append(
                    "command",
                    "user",
                    &ssh_term_proto::ai::redact(&one).0,
                );
            }
            let _ = crate::audit_log().append(
                "snippet.exec",
                "user",
                &format!(
                    "host={} command={:?}",
                    self.audit_host(),
                    ssh_term_proto::ai::redact(&one).0
                ),
            );
            self.tracker.key(Key::KillLine);
            self.tracker.key(Key::Text(&one));
            self.tracker.key(Key::Enter);
            if self.agent.is_none() {
                self.cmd_started = Some((Instant::now(), one.clone()));
                self.last_command = Some(one);
            }
        }
        s.write(bytes);
        self.scroll_to_bottom(cx);
        cx.notify();
    }

    /// Insert a multi-line body without executing it. False when bracketed paste is off or there is no session.
    pub fn insert_block(&mut self, body: &str, cx: &mut Context<Self>) -> bool {
        if !self.can_paste_block() {
            return false;
        }
        let Some(s) = self.session.clone() else {
            return false;
        };
        let mut bytes = vec![self.kill_line_byte()];
        bytes.extend(paste_bytes(body, true));
        s.write(bytes);
        self.tracker.key(Key::KillLine);
        self.tracker.key(Key::Other);
        cx.emit(TermEvent::Audit(
            "snippet.insert",
            format!("host={} chars={}", self.audit_host(), body.chars().count()),
        ));
        self.scroll_to_bottom(cx);
        cx.notify();
        true
    }

    /// Put a command on the input line without running it (Ctrl+U clears what was typed first).
    pub fn insert_command(&mut self, cmd: &str, cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else {
            return;
        };
        let one = cmd.replace(['\r', '\n'], " ");
        {
            let mut b = ssh_term_proto::ctxmenu::insert_bytes(&one);
            b[0] = self.kill_line_byte();
            s.write(b);
        }
        self.tracker.key(Key::KillLine);
        self.tracker.key(Key::Text(&one));
        self.ctx_pending = Some(one.clone());
        self.ctx_denied = None;
        cx.emit(TermEvent::Audit(
            "ctxmenu.insert",
            format!(
                "host={} command={:?}",
                self.audit_host(),
                ssh_term_proto::ai::redact(&one).0
            ),
        ));
        self.scroll_to_bottom(cx);
        cx.notify();
    }
    /// Permission engine for a context-menu command on Enter. true = submit now.
    fn ctx_gate(&mut self, cmd: String, cx: &mut Context<Self>) -> bool {
        let cfg = config::get();
        let max = match cfg.permissions.max_auto_risk.as_str() {
            "R0" => Risk::R0,
            "R2" => Risk::R2,
            _ => Risk::R1,
        };
        let prod =
            cfg.permissions.prod_confirm && matches!(&self.spec, Spec::Ssh(t) if t.production);
        let (eff, why) = policy::decide_host(
            cfg.permissions.mode,
            max,
            &cfg.permissions.rules,
            "user:ctxmenu",
            "exec",
            &cmd,
            cfg.permissions.dangerous_confirm,
            prod,
            &self.audit_host(),
        );
        let risk = policy::classify(&cmd);
        cx.emit(TermEvent::Audit(
            "ctxmenu.decision",
            format!(
                "host={} risk={} effect={eff:?} command={:?} reason={why:?}",
                self.audit_host(),
                risk.label(),
                ssh_term_proto::ai::redact(&cmd).0
            ),
        ));
        match eff {
            Effect::Allow => true,
            Effect::Ask => {
                self.ctx_confirm = Some((cmd, format!("{} · {why}", risk.label())));
                cx.notify();
                false
            }
            Effect::Deny => {
                self.ctx_denied = Some(tf("cm.denied", &[("cmd", &cmd), ("why", &why)]));
                cx.notify();
                false
            }
        }
    }
    /// Press Enter for the pending context-menu command (normal history / audit bookkeeping).
    fn ctx_submit(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else {
            return;
        };
        let cmd = self
            .line_state()
            .and_then(|ls| {
                self.tracker
                    .submitted_input(&ls.before_cursor, ls.prompt_col)
            })
            .or_else(|| self.ctx_pending.clone())
            .unwrap_or_default();
        if !cmd.is_empty() {
            let cwd = self.shell_cwd();
            self.history
                .lock()
                .unwrap()
                .add_in(&cmd, cwd.as_deref());
            if config::get().audit.log_commands {
                let _ = crate::audit_log().append(
                    "command",
                    "user",
                    &ssh_term_proto::ai::redact(&cmd).0,
                );
            }
            if self.agent.is_none() {
                self.cmd_started = Some((Instant::now(), cmd.clone()));
                self.last_command = Some(cmd.clone());
            }
        }
        cx.emit(TermEvent::Audit(
            "ctxmenu.exec",
            format!(
                "host={} command={:?}",
                self.audit_host(),
                ssh_term_proto::ai::redact(&cmd).0
            ),
        ));
        self.tracker.key(Key::Enter);
        self.ctx_pending = None;
        self.ctx_confirm = None;
        self.scroll_to_bottom(cx);
        fanout(&s, b"\r".to_vec());
        cx.notify();
    }

    /// Select the entire terminal buffer (scrollback + visible screen).
    pub fn select_all_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else {
            return;
        };
        let (top, bottom, last_col) = {
            let t = s.term.lock().unwrap();
            let g = t.grid();
            (
                g.topmost_line().0,
                g.bottommost_line().0,
                g.columns().saturating_sub(1),
            )
        };
        {
            let mut st = self.st.borrow_mut();
            st.sel_block = false;
            st.sel = Some(((top, 0), (bottom, last_col)));
        }
        self.sel_mode = SelMode::Char;
        self.sel_anchor = Some(((top, 0), (bottom, last_col)));
        if config::get().terminal.copy_on_select {
            self.copy(cx);
        }
        self.grid.update(cx, |_, cx| cx.notify());
    }

    fn link_at(&self, (row, col): (usize, usize)) -> Option<String> {
        let s = self.session.as_ref()?;
        let t = s.term.lock().unwrap();
        let g = t.grid();
        let line = row as i32 - g.display_offset() as i32;
        if let Some(h) = g[Line(line)][Column(col)].hyperlink() {
            return Some(h.uri().to_string());
        }
        ssh_term_proto::term::url_at(&row_chars(g, line), col).map(|(_, _, u)| u)
    }

    fn path_hit_at(&self, (row, col): (usize, usize)) -> Option<PathHit> {
        let s = self.session.as_ref()?;
        let t = s.term.lock().unwrap();
        let g = t.grid();
        let line = row as i32 - g.display_offset() as i32;
        if line < g.topmost_line().0 || line > g.bottommost_line().0 {
            return None;
        }
        ssh_term_proto::term::path_at(&row_chars(g, line), col)
    }

    fn open_path_hit(&mut self, hit: PathHit, cx: &mut Context<Self>) {
        match &self.spec {
            Spec::Ssh(_) => {
                let text = hit.path;
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                let preview = truncate_caption(&text, 48);
                cx.emit(TermEvent::Toast(tf(
                    "term.quick_select_copied",
                    &[("text", &preview)],
                )));
            }
            Spec::Local => {
                let cwd = self.shell_cwd().or_else(|| self.initial_cwd.clone());
                let raw_path = hit.path;
                let resolved = resolve_local_path(&raw_path, cwd.as_deref());
                cx.spawn(async move |this, cx| {
                    let opened = cx
                        .background_executor()
                        .spawn(async move {
                            if !resolved.exists() {
                                return None;
                            }
                            if open_path_in_os(&resolved) {
                                Some(resolved.to_string_lossy().into_owned())
                            } else {
                                None
                            }
                        })
                        .await;
                    let _ = this.update(cx, |_, cx| match opened {
                        Some(p) => {
                            let preview = truncate_caption(&p, 64);
                            cx.emit(TermEvent::Toast(tf("term.path_opened", &[("path", &preview)])));
                        }
                        None => {
                            cx.write_to_clipboard(ClipboardItem::new_string(raw_path.clone()));
                            let preview = truncate_caption(&raw_path, 48);
                            cx.emit(TermEvent::Toast(tf(
                                "term.quick_select_copied",
                                &[("text", &preview)],
                            )));
                        }
                    });
                })
                .detach();
            }
        }
    }

    fn link_span(&self, (row, col): (usize, usize)) -> Option<(i32, usize, usize)> {
        let s = self.session.as_ref()?;
        let t = s.term.lock().unwrap();
        let g = t.grid();
        let line = row as i32 - g.display_offset() as i32;
        if line < g.topmost_line().0 || line > g.bottommost_line().0 {
            return None;
        }
        let r = &g[Line(line)];
        let Some(h) = r[Column(col)].hyperlink() else {
            let chars = row_chars(g, line);
            if let Some((a, b, _)) = ssh_term_proto::term::url_at(&chars, col) {
                return Some((line, a, b));
            }
            return ssh_term_proto::term::path_at(&chars, col)
                .map(|hit| (line, hit.start, hit.end));
        };
        let same = |c: usize| r[Column(c)].hyperlink().is_some_and(|x| x == h);
        let mut a = col;
        while a > 0 && same(a - 1) {
            a -= 1;
        }
        let mut b = col + 1;
        while b < g.columns() && same(b) {
            b += 1;
        }
        Some((line, a, b))
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _w: &mut Window, cx: &mut Context<Self>) {
        if self.scroll_drag && ev.pressed_button == Some(MouseButton::Left) {
            self.scrollbar_jump(ev.position, cx);
            return;
        }
        let cell = self.cell_at(ev.position);
        if self.mouse_reporting(ev.modifiers.shift) {
            let mode = self.mode();
            let report = match (self.mouse_down_btn, ev.pressed_button) {
                (Some(_), Some(_)) => {
                    mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION)
                }
                _ => mode.contains(TermMode::MOUSE_MOTION),
            };
            if report && self.last_mouse_cell != Some(cell) {
                self.last_mouse_cell = Some(cell);
                let b = self
                    .mouse_down_btn
                    .filter(|_| ev.pressed_button.is_some())
                    .unwrap_or(3)
                    + 32;
                self.report_mouse(b, true, cell, &ev.modifiers);
            }
            return;
        }
        if self.selecting && ev.pressed_button == Some(MouseButton::Left) {
            let p = self.to_buf(cell);
            let next = match self.sel_mode {
                SelMode::Char => None,
                SelMode::Word => {
                    let cur = self.word_bounds_at(p);
                    self.sel_anchor
                        .map(|(a0, a1)| (a0.min(cur.0), a1.max(cur.1)))
                        .or(Some(cur))
                }
                SelMode::Line => {
                    let cur = self.line_bounds_at(p);
                    self.sel_anchor
                        .map(|(a0, a1)| (a0.min(cur.0), a1.max(cur.1)))
                        .or(Some(cur))
                }
            };
            let changed = {
                let mut st = self.st.borrow_mut();
                match (next, st.sel) {
                    (Some(span), prev) if prev != Some(span) => {
                        st.sel = Some(span);
                        true
                    }
                    (None, Some((a, b))) if b != p => {
                        st.sel = Some((a, p));
                        true
                    }
                    _ => false,
                }
            };
            if changed {
                self.grid.update(cx, |_, cx| cx.notify());
            }
            return;
        }
        // hover underline for links while Ctrl is held
        let hover = if ev.modifiers.control || ev.modifiers.platform {
            self.link_span(cell)
        } else {
            None
        };
        if hover != self.st.borrow().hover_link {
            self.st.borrow_mut().hover_link = hover;
            self.grid.update(cx, |_, cx| cx.notify());
        }
    }

    fn on_mouse_up(
        &mut self,
        btn: MouseButton,
        ev: &MouseUpEvent,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.scroll_drag = false;
        if self.mouse_reporting(ev.modifiers.shift) && self.mouse_down_btn.is_some() {
            let cell = self.cell_at(ev.position);
            let code = match btn {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
                _ => 0,
            };
            self.report_mouse(code, false, cell, &ev.modifiers);
            self.mouse_down_btn = None;
            return;
        }
        if btn == MouseButton::Left {
            self.selecting = false;
            let empty = self.sel_mode == SelMode::Char
                && matches!(self.st.borrow().sel, Some((a, b)) if a == b);
            if empty {
                self.st.borrow_mut().sel = None;
                self.grid.update(cx, |_, cx| cx.notify());
            } else if self.st.borrow().sel.is_some() {
                // X11 convention: selecting also fills the primary selection
                #[cfg(target_os = "linux")]
                if let Some(t) = self.selection_text() {
                    cx.write_to_primary(ClipboardItem::new_string(t));
                }
                if config::get().terminal.copy_on_select {
                    self.copy(cx);
                }
            }
        }
    }

    fn on_scroll(&mut self, ev: &ScrollWheelEvent, _w: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.session.clone() else {
            return;
        };
        let lines = match ev.delta {
            ScrollDelta::Lines(p) => p.y * 3.0,
            ScrollDelta::Pixels(p) => f32::from(p.y) / line_h(),
        };
        let n = lines.round() as i32;
        if n == 0 {
            return;
        }
        let mode = self.mode();
        match scroll_wheel_action(
            mode,
            ev.modifiers.shift,
            config::get().terminal.mouse_reporting,
            n,
        ) {
            ScrollWheelAction::MouseReport { button, count } => {
                let cell = self.cell_at(ev.position);
                for _ in 0..count {
                    self.report_mouse(button, true, cell, &ev.modifiers);
                }
            }
            ScrollWheelAction::AlternateScroll { seq, count } => {
                s.write(seq.repeat(count));
            }
            ScrollWheelAction::ScrollDisplay(delta) => {
                let (was_scrolled, now_scrolled) = {
                    let mut t = s.term.lock().unwrap();
                    let before = t.grid().display_offset() > 0;
                    t.scroll_display(Scroll::Delta(delta));
                    (before, t.grid().display_offset() > 0)
                };
                let qs_closed = self.quick_select.take().is_some();
                if !now_scrolled {
                    self.unread_while_scrolled = false;
                }
                self.repaint_grid(cx);
                if was_scrolled != now_scrolled || qs_closed {
                    cx.notify();
                }
            }
        }
        cx.stop_propagation();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollWheelAction {
    MouseReport { button: u8, count: usize },
    AlternateScroll { seq: &'static [u8], count: usize },
    ScrollDisplay(i32),
}

/// Whether a terminal right-click should paste directly instead of opening the context menu.
/// Holding Alt/Option, Ctrl, or Cmd/Win always falls back to the context menu so menu actions
/// remain accessible even when right-click paste is enabled.
fn should_right_click_paste(right_click_paste: bool, mods: &gpui::Modifiers) -> bool {
    right_click_paste && !(mods.alt || mods.control || mods.platform)
}

fn scroll_wheel_action(
    mode: TermMode,
    shift: bool,
    mouse_reporting_enabled: bool,
    delta_lines: i32,
) -> ScrollWheelAction {
    let count = delta_lines.unsigned_abs() as usize;
    if mode.intersects(TermMode::MOUSE_MODE) {
        if !shift && mouse_reporting_enabled {
            ScrollWheelAction::MouseReport {
                button: if delta_lines > 0 { 64 } else { 65 },
                count,
            }
        } else {
            ScrollWheelAction::ScrollDisplay(delta_lines)
        }
    } else if mode.contains(TermMode::ALT_SCREEN)
        && mode.contains(TermMode::ALTERNATE_SCROLL)
        && !shift
        && mouse_reporting_enabled
    {
        let seq: &'static [u8] = match (delta_lines > 0, mode.contains(TermMode::APP_CURSOR)) {
            (true, true) => b"\x1bOA",
            (true, false) => b"\x1b[A",
            (false, true) => b"\x1bOB",
            (false, false) => b"\x1b[B",
        };
        ScrollWheelAction::AlternateScroll { seq, count }
    } else {
        ScrollWheelAction::ScrollDisplay(delta_lines)
    }
}

/// Result of judging every line of a saved script before anything is written to the terminal.
pub enum ScriptGate {
    Allow,
    Ask(Vec<String>),
    Deny { line: String, why: String },
}

/// Bytes to send for a paste. Bracketed paste wraps the text and strips any embedded
/// ESC so pasted content can't terminate the bracket early; otherwise newlines become CR.
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    // 统一换行为 \r，并去除除 Tab/换行外的控制字符（C0、DEL、C1、ESC），避免粘贴时被终端程序解释成乱码或按键序列
    let norm: String = text
        .replace("\r\n", "\r")
        .replace('\n', "\r")
        .chars()
        .filter(|&c| c == '\t' || c == '\r' || !(c.is_control()))
        .filter(|&c| !matches!(c, '\u{feff}' | '\u{fffd}'))
        .collect();
    if bracketed {
        format!("\x1b[200~{norm}\x1b[201~").into_bytes()
    } else {
        norm.into_bytes()
    }
}

/// xterm mouse encoding. `button`: 0/1/2 = L/M/R, 3 = release (X10), 64/65 = wheel, +32 = motion,
/// modifiers already added. Rows/cols are 0-based screen cells.
fn is_windows_path(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// `(label, path)` from the root down to `path`, so a breadcrumb can cd to any prefix.
pub(crate) fn cwd_crumbs(path: &str) -> Vec<(String, String)> {
    let path = path.trim();
    if path.is_empty() {
        return vec![];
    }
    if is_windows_path(path) {
        let parts: Vec<&str> = path
            .trim_end_matches(['\\', '/'])
            .split(['\\', '/'])
            .filter(|s| !s.is_empty())
            .collect();
        let mut acc = String::new();
        let mut out = Vec::with_capacity(parts.len());
        for (i, part) in parts.into_iter().enumerate() {
            if i == 0 {
                acc = format!("{part}\\");
            } else {
                if !acc.ends_with('\\') {
                    acc.push('\\');
                }
                acc.push_str(part);
            }
            out.push((part.to_string(), acc.clone()));
        }
        return out;
    }
    let abs = path.starts_with('/');
    let parts: Vec<&str> = path
        .trim_end_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let mut out = Vec::new();
    let mut acc = String::new();
    if abs {
        out.push(("/".into(), "/".into()));
        acc = "/".into();
    }
    for part in parts {
        acc = if acc == "/" {
            format!("/{part}")
        } else if acc.is_empty() {
            part.to_string()
        } else {
            format!("{acc}/{part}")
        };
        out.push((part.to_string(), acc.clone()));
    }
    out
}

fn cd_command_for(path: &str) -> String {
    if is_windows_path(path) {
        format!("Set-Location -LiteralPath '{}'", path.replace('\'', "''"))
    } else {
        format!("cd -- {}", ssh_term_proto::ctxmenu::quote_path(path))
    }
}

pub fn encode_mouse(button: u8, pressed: bool, row: usize, col: usize, sgr: bool) -> Vec<u8> {
    if sgr {
        format!(
            "\x1b[<{};{};{}{}",
            button,
            col + 1,
            row + 1,
            if pressed { 'M' } else { 'm' }
        )
        .into_bytes()
    } else {
        let b = if pressed { button } else { 3 + (button & !3) };
        let enc = |v: usize| (32 + 1 + v).min(255) as u8;
        vec![0x1b, b'[', b'M', 32 + b, enc(col), enc(row)]
    }
}

/// True when this key copies the terminal selection instead of going to the shell.
/// macOS uses ⌘C. Windows and Linux use Ctrl+C. Every OS also accepts Ctrl+Shift+C.
/// A selection is required, so Ctrl+C with nothing selected still interrupts the program.
pub fn should_copy_selection(
    macos: bool,
    key: &str,
    control: bool,
    platform: bool,
    shift: bool,
    alt: bool,
    has_selection: bool,
) -> bool {
    if !has_selection || alt || !key.eq_ignore_ascii_case("c") {
        return false;
    }
    if control && shift && !platform {
        return true;
    }
    if macos && platform && !control && !shift {
        return true;
    }
    if !macos && control && !platform && !shift {
        return true;
    }
    false
}

/// True when this key pastes the clipboard into the terminal.
/// macOS uses ⌘V. Windows and Linux use Ctrl+V. Every OS also accepts Ctrl+Shift+V.
pub fn should_paste(
    macos: bool,
    key: &str,
    control: bool,
    platform: bool,
    shift: bool,
    alt: bool,
) -> bool {
    if alt || !key.eq_ignore_ascii_case("v") {
        return false;
    }
    if control && shift && !platform {
        return true;
    }
    if macos && platform && !control && !shift {
        return true;
    }
    if !macos && control && !platform && !shift {
        return true;
    }
    false
}

pub fn key_to_bytes(k: &gpui::Keystroke, app_cursor: bool) -> Option<Vec<u8>> {
    let m = &k.modifiers;
    let arrow = |ch: char| {
        Some(
            if app_cursor {
                format!("\x1bO{ch}")
            } else {
                format!("\x1b[{ch}")
            }
            .into_bytes(),
        )
    };
    match k.key.as_str() {
        "enter" => return Some(b"\r".to_vec()),
        "backspace" => return Some(vec![0x7f]),
        "tab" => {
            return Some(if m.shift {
                b"\x1b[Z".to_vec()
            } else {
                b"\t".to_vec()
            })
        }
        "escape" => return Some(vec![0x1b]),
        "up" => return arrow('A'),
        "down" => return arrow('B'),
        "right" => return arrow('C'),
        "left" => return arrow('D'),
        // Home/End follow DECCKM like the arrows: vim (smkx, khome=\EOH) expects SS3 form.
        "home" => return arrow('H'),
        "end" => return arrow('F'),
        "pageup" => return Some(b"\x1b[5~".to_vec()),
        "pagedown" => return Some(b"\x1b[6~".to_vec()),
        "delete" => return Some(b"\x1b[3~".to_vec()),
        "insert" => return Some(b"\x1b[2~".to_vec()),
        f if f.len() >= 2 && f.starts_with('f') && f[1..].parse::<u8>().is_ok() => {
            let n: u8 = f[1..].parse().unwrap();
            let s = match n {
                1 => "\x1bOP",
                2 => "\x1bOQ",
                3 => "\x1bOR",
                4 => "\x1bOS",
                5 => "\x1b[15~",
                6 => "\x1b[17~",
                7 => "\x1b[18~",
                8 => "\x1b[19~",
                9 => "\x1b[20~",
                10 => "\x1b[21~",
                11 => "\x1b[23~",
                12 => "\x1b[24~",
                _ => return None,
            };
            return Some(s.as_bytes().to_vec());
        }
        _ => {}
    }
    if m.control && k.key.len() == 1 {
        let b = k.key.as_bytes()[0].to_ascii_lowercase();
        if b.is_ascii_lowercase() {
            return Some(vec![b - b'a' + 1]);
        }
        return match b {
            b'[' => Some(vec![0x1b]),
            b'\\' => Some(vec![0x1c]),
            b']' => Some(vec![0x1d]),
            b' ' | b'@' => Some(vec![0]),
            _ => None,
        };
    }
    if m.control && k.key == "space" {
        return Some(vec![0]);
    }
    if m.platform {
        return None;
    }
    let text = k
        .key_char
        .clone()
        .or_else(|| (k.key == "space").then(|| " ".to_string()))?;
    let mut out = Vec::new();
    if m.alt {
        out.push(0x1b);
    }
    out.extend_from_slice(text.as_bytes());
    Some(out)
}

// ---------------- broadcast input (P2): one keystroke stream to every pane in the group
static BROADCAST: std::sync::Mutex<Vec<std::sync::Weak<Session>>> =
    std::sync::Mutex::new(Vec::new());
/// Replace the broadcast group (empty = off).
pub fn set_broadcast(members: &[Arc<Session>]) {
    *BROADCAST.lock().unwrap() = members.iter().map(Arc::downgrade).collect();
}
pub fn broadcast_count() -> usize {
    BROADCAST
        .lock()
        .unwrap()
        .iter()
        .filter(|w| w.strong_count() > 0)
        .count()
}
pub fn in_broadcast(s: &Arc<Session>) -> bool {
    BROADCAST
        .lock()
        .unwrap()
        .iter()
        .any(|w| std::ptr::eq(w.as_ptr(), Arc::as_ptr(s)))
}
/// Write user input: to every live member when `s` is broadcasting, else to `s` only.
fn fanout(s: &Arc<Session>, bytes: Vec<u8>) {
    if bytes.contains(&b'\r') {
        if let Some(n) = s.notifier.lock().unwrap().as_mut() {
            n.skip = 1;
        }
    }
    let members: Vec<Arc<Session>> = {
        let g = BROADCAST.lock().unwrap();
        if !g.iter().any(|w| std::ptr::eq(w.as_ptr(), Arc::as_ptr(s))) {
            drop(g);
            return s.write(bytes);
        }
        g.iter().filter_map(|w| w.upgrade()).collect()
    };
    for m in members {
        if !m.exited.load(Ordering::Acquire) {
            m.write(bytes.clone());
        }
    }
}

impl Render for TermView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let th = cur();
        if let Some(e) = &self.embed {
            return div()
                .track_focus(&self.focus)
                .flex_1()
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(e.view())
                .into_any_element();
        }
        if let Some(v) = self.db.clone() {
            let db_key = v.clone();
            return div()
                .track_focus(&self.focus)
                .capture_key_down(cx.listener(move |_, ev: &KeyDownEvent, w, cx| {
                    if crate::db_view::is_db_find_shortcut(&ev.keystroke)
                        && db_key.update(cx, |db, cx| db.handle_find_shortcut(w, cx))
                    {
                        w.prevent_default();
                        cx.stop_propagation();
                    } else if ev.keystroke.key == "escape"
                        && db_key.update(cx, |db, cx| db.close_struct_search(cx))
                    {
                        cx.stop_propagation();
                    }
                }))
                .flex_1()
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(v)
                .into_any_element();
        }
        if let Some(v) = self.sftp.clone() {
            return div()
                .track_focus(&self.focus)
                .flex_1()
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(v)
                .into_any_element();
        }
        let mut body = div()
            .flex_1()
            .size_full()
            .relative()
            .child(
                self.grid
                    .clone()
                    .cached(StyleRefinement::default().size_full()),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .child(self.cursor.clone()),
            );
        if let Some(sess) = &self.session {
            let rec = sess.is_recording();
            let bc = in_broadcast(sess);
            if bc {
                body = body.child(
                    div()
                        .absolute()
                        .bottom(px(6.))
                        .left(px(8.))
                        .right(px(8.))
                        .h(px(24.))
                        .px_3()
                        .rounded(px(ui::R_MD))
                        .flex()
                        .items_center()
                        .text_size(px(ui::fs_body()))
                        .font_weight(FontWeight::SEMIBOLD)
                        .bg(c(th.error).opacity(0.92))
                        .text_color(crate::theme::on_color(th.error))
                        .child(tf("bc.banner", &[("n", &broadcast_count())])),
                );
                body = body.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .border_2()
                        .border_color(c(th.error)),
                );
            }
            if rec {
                body = body.child(
                    div()
                        .absolute()
                        .top(px(4.))
                        .right(px(16.))
                        .px_2()
                        .py(px(1.))
                        .rounded(px(ui::R_MD))
                        .bg(c(th.error).opacity(0.12))
                        .border_1()
                        .border_color(c(th.error))
                        .text_size(px(ui::fs_small()))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c(th.error))
                        .child(t("rec.indicator")),
                );
            }
        }
        let connecting = matches!(self.spec, Spec::Ssh(_))
            && !self.embedded()
            && self.session.as_ref().is_some_and(|s| {
                !s.connected.load(Ordering::Acquire)
                    && !s.exited.load(Ordering::Acquire)
                    && s.conn_error.lock().unwrap().is_none()
            });
        if connecting {
            let delay = Duration::from_millis(crate::motion::PROGRESS_DELAY_MS);
            if self.born.elapsed() >= delay {
                let host = match &self.spec {
                    Spec::Ssh(t) => t.label(),
                    _ => String::new(),
                };
                let bar = div().h(px(2.)).w(px(96.)).rounded_full().bg(c(th.accent));
                let bar: gpui::AnyElement = if crate::motion::reduced() {
                    bar.into_any_element()
                } else {
                    bar.with_animation(
                        "conn-progress",
                        gpui::Animation::new(Duration::from_millis(1200))
                            .repeat()
                            .with_max_fps(30.)
                            .with_easing(gpui::ease_in_out),
                        |d, t| d.ml(px(t * 264.)),
                    )
                    .into_any_element()
                };
                body = body.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .w(px(360.))
                                .p_4()
                                .rounded(px(ui::R_LG))
                                .bg(crate::theme::overlay_card_bg(1.0))
                                .border_1()
                                .border_color(crate::theme::overlay_border())
                                .shadow(crate::chrome::soft_shadow(true))
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(ui::fs_title()))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(c(th.text))
                                        .child(format!("{}…", t("ui.connecting"))),
                                )
                                .child(
                                    div()
                                        .text_size(px(ui::fs_small()))
                                        .text_color(c(th.subtext))
                                        .child(host),
                                )
                                .child(
                                    div()
                                        .mt_1()
                                        .h(px(2.))
                                        .w_full()
                                        .rounded_full()
                                        .bg(c(th.surface1))
                                        .overflow_hidden()
                                        .child(bar),
                                ),
                        ),
                );
            } else if !self.progress_tick {
                self.progress_tick = true;
                let wait = delay.saturating_sub(self.born.elapsed());
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = this.update(cx, |v, cx| {
                        v.progress_tick = false;
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        let fail = self.error.clone().or_else(|| {
            self.session
                .as_ref()
                .and_then(|s| s.conn_error.lock().unwrap().clone())
        });
        if let (Some(e), false) = (fail, self.embedded()) {
            let is_ssh = matches!(self.spec, Spec::Ssh(_));
            let mut actions = div().flex().items_center().gap_2().mt(px(12.)).child(
                crate::ui::button("conn-retry", t("term.retry"), 1)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(TermEvent::RetryConnect))),
            );
            if is_ssh {
                actions = actions.child(
                    crate::ui::button("conn-edit", t("term.edit_host"), 0)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(TermEvent::EditHost))),
                );
            }
            body = body.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(crate::theme::modal_scrim_bg())
                    .child(
                        div()
                            .w(px(420.))
                            .max_w(gpui::relative(0.9))
                            .p_4()
                            .rounded(px(ui::R_LG))
                            .bg(crate::theme::overlay_card_bg(1.0))
                            .border_1()
                            .border_color(crate::theme::overlay_border())
                            .shadow(crate::chrome::soft_shadow(true))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_size(px(ui::fs_title()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c(th.text))
                                    .child(div().size(px(8.)).rounded_full().bg(c(th.error)))
                                    .child(t("ui.connection_failed")),
                            )
                            .child(
                                div()
                                    .mt(px(8.))
                                    .text_size(px(ui::fs_small()))
                                    .line_height(px(18.))
                                    .text_color(c(th.subtext))
                                    .child(e),
                            )
                            .child(actions),
                    ),
            );
        }
        if let Some(drop) = self.pending_drop.clone() {
            let names: Vec<String> = drop
                .paths
                .iter()
                .take(3)
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect();
            let mut summary = names.join(", ");
            if drop.paths.len() > 3 {
                summary.push_str(&format!(" … (+{})", drop.paths.len() - 3));
            }
            body = body.child(
                div()
                    .absolute()
                    .bottom(px(12.))
                    .left(px(12.))
                    .right(px(12.))
                    .p_3()
                    .rounded(px(ui::R_LG))
                    .bg(crate::theme::overlay_card_bg(1.0))
                    .border_1()
                    .border_color(crate::theme::overlay_border())
                    .shadow(crate::chrome::soft_shadow(true))
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.text))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(crate::ui::icon(
                        crate::ui::IconName::Upload,
                        ui::IC_SM,
                        c(th.accent),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(tf(
                                        "term.drop_upload_ask",
                                        &[("n", &drop.paths.len()), ("dir", &drop.dest_dir)],
                                    )),
                            )
                            .when(!summary.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_color(c(th.overlay1))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(summary),
                                )
                            }),
                    )
                    .child(ui::button_sm("drop-cancel", t("ui.cancel"), 0).on_click(
                        cx.listener(|v, _, _w, cx| {
                            v.pending_drop = None;
                            cx.notify();
                        }),
                    ))
                    .child(ui::button_sm("drop-insert", t("term.drop_insert"), 0).on_click(
                        cx.listener(|v, _, _w, cx| {
                            if let Some(d) = v.pending_drop.take() {
                                let txt = ssh_term_proto::clipfiles::format(&d.paths, false);
                                if !txt.is_empty() {
                                    v.paste_text(txt, cx);
                                }
                            }
                            cx.notify();
                        }),
                    ))
                    .child(ui::button_sm("drop-upload", t("term.drop_upload"), 1).on_click(
                        cx.listener(|v, _, _w, cx| {
                            if let Some(d) = v.pending_drop.take() {
                                cx.emit(TermEvent::UploadDrop {
                                    target: d.target,
                                    dest_dir: d.dest_dir,
                                    paths: d.paths,
                                });
                            }
                            cx.notify();
                        }),
                    )),
            );
        }
        if let Some(text) = &self.pending_paste {
            let lines = text.trim_end().lines().count();
            let preview: String = text.lines().next().unwrap_or("").chars().take(60).collect();
            body =
                body.child(
                    div()
                        .absolute()
                        .bottom(px(12.))
                        .left(px(12.))
                        .right(px(12.))
                        .p_3()
                        .rounded(px(ui::R_LG))
                        .bg(crate::theme::overlay_card_bg(1.0))
                        .border_1()
                        .border_color(crate::theme::overlay_border())
                        .shadow(crate::chrome::soft_shadow(true))
                        .flex()
                        .items_center()
                        .gap_3()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.text))
                        .child(crate::ui::icon(
                            crate::ui::IconName::TriangleAlert,
                            ui::IC_SM,
                            c(th.warning),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(tf("term.paste_confirm", &[("lines", &lines)])),
                                )
                                .child(
                                    div()
                                        .text_color(c(th.overlay1))
                                        .child(format!("{preview} …")),
                                ),
                        )
                        .child(ui::button_sm("paste-cancel", t("ui.cancel"), 0).on_click(
                            cx.listener(|v, _, _w, cx| {
                                v.pending_paste = None;
                                cx.notify();
                            }),
                        ))
                        .child(
                            ui::button_sm("paste-ok", t("ui.paste"), 1).on_click(cx.listener(
                                |v, _, _w, cx| {
                                    if let Some(t) = v.pending_paste.take() {
                                        v.paste_text(t, cx);
                                    }
                                    cx.notify();
                                },
                            )),
                        ),
                );
        }
        {
            // IME: register this pane as the text input handler while it has focus
            let (focus, me) = (self.focus.clone(), cx.entity());
            body = body.child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        window.handle_input(
                            &focus,
                            gpui::ElementInputHandler::new(bounds, me.clone()),
                            cx,
                        );
                    },
                )
                .absolute()
                .size_full(),
            );
        }
        if let Some(card) = self.ai_card(cx) {
            body = body.child(card);
        }
        if let Some(cmd) = self.resume_offer.clone().filter(|_| {
            self.pending_agent_resume.is_none()
                && self.agent.is_none()
                && (config::get().session.prompt_resume_agent
                    || self.ws == Some(crate::activity::Tool::Agents))
        }) {
            body = body.child(
                div()
                    .absolute()
                    .bottom(px(12.))
                    .left(px(12.))
                    .right(px(12.))
                    .px_3()
                    .py_2()
                    .rounded(px(ui::R_LG))
                    .bg(crate::theme::overlay_card_bg(0.95))
                    .border_1()
                    .border_color(crate::theme::active_border())
                    .shadow(crate::chrome::soft_shadow(true))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.text))
                    .child(tf("term.restored_resume", &[("cmd", &cmd)]))
                    .child(
                        ui::button_sm("resume-run", t("term.resume_agent"), 1).on_click(
                            cx.listener(|v, _, _w, cx| {
                                if let (Some(cmd), Some(s)) =
                                    (v.resume_offer.take(), v.session.clone())
                                {
                                    if let Some((aid, sref)) =
                                        ssh_term_proto::agent_resume::parse_resume_command(&cmd)
                                    {
                                        v.set_launched_agent(&aid);
                                        v.agent_started_unix = now_unix_secs();
                                        if let Some(r) = sref {
                                            if v.agent_session_id.is_none() {
                                                v.agent_session_id = Some(r.value);
                                            }
                                        }
                                    }
                                    if s.is_shell_prompt_ready() {
                                        s.write(format!("{cmd}\r").into_bytes());
                                    } else {
                                        cx.spawn(async move |_, cx| {
                                            let start = Instant::now();
                                            while !s.is_shell_prompt_ready()
                                                && start.elapsed() < Duration::from_millis(2200)
                                            {
                                                cx.background_executor()
                                                    .timer(Duration::from_millis(60))
                                                    .await;
                                            }
                                            s.write(format!("{cmd}\r").into_bytes());
                                        })
                                        .detach();
                                    }
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        ui::button_sm("resume-dismiss", t("term.dismiss"), 0).on_click(
                            cx.listener(|v, _, _w, cx| {
                                v.resume_offer = None;
                                cx.notify();
                            }),
                        ),
                    ),
            );
        }
        if let Some(bar) = &self.search {
            let query = bar.input.read(cx).value().to_string();
            let has_err = bar.regex_err.is_some();
            let opts = bar.opts;
            let count_text: Option<(String, bool)> = if has_err {
                Some((t("term.search_invalid_regex").to_string(), true))
            } else if query.is_empty() {
                None
            } else if bar.matches.is_empty() {
                Some((t("term.search_no_results").to_string(), true))
            } else {
                let cur_n = bar.cur_idx.map(|i| i + 1).unwrap_or(0);
                Some((format!("{cur_n} / {}", bar.matches.len()), false))
            };
            let opt_pill = |id: &'static str,
                            label: &'static str,
                            tip: &'static str,
                            active: bool,
                            which: u8,
                            cx: &mut Context<Self>| {
                div()
                    .id(id)
                    .h(px(22.))
                    .px(px(5.))
                    .flex_shrink_0()
                    .rounded(px(ui::R_SM))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .font_family(ui::mono_family())
                    .text_size(px(ui::fs_caption()))
                    .when(active, |d| {
                        d.bg(crate::theme::selected_bg())
                            .text_color(c(th.accent))
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!active, |d| {
                        d.text_color(c(th.subtext))
                            .hover(|s| s.bg(crate::theme::hover_bg()).text_color(c(th.text)))
                    })
                    .tooltip(ui::tip(t(tip)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |v, _, _w, cx| {
                        cx.stop_propagation();
                        v.toggle_search_opt(which, cx);
                    }))
                    .child(label)
            };
            let pill_case = opt_pill(
                "search-opt-case",
                "Aa",
                "term.search_case",
                opts.case_sensitive,
                0,
                cx,
            );
            let pill_regex = opt_pill(
                "search-opt-regex",
                ".*",
                "term.search_regex",
                opts.regex,
                1,
                cx,
            );
            let pill_word = opt_pill(
                "search-opt-word",
                "W",
                "term.search_word",
                opts.whole_word,
                2,
                cx,
            );
            let input_el = ui::text_field(&bar.input, false);
            body = body.child(
                div()
                    .id("search-bar")
                    .occlude()
                    .absolute()
                    .top(px(8.))
                    .right(px(14.))
                    .w(px(440.))
                    .max_w(gpui::relative(0.95))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(px(ui::R_LG))
                    .bg(crate::theme::overlay_card_bg(1.0))
                    .border_1()
                    .border_color(crate::theme::overlay_border())
                    .shadow(crate::chrome::soft_shadow(true))
                    .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                    .on_key_down(|_, _, cx| cx.stop_propagation())
                    .capture_key_down(cx.listener(|v, ev: &KeyDownEvent, w, cx| {
                        let k = &ev.keystroke;
                        if k.key == "escape" {
                            v.close_search(w, cx);
                            cx.stop_propagation();
                        } else if ((k.modifiers.control
                            && k.modifiers.shift
                            && !k.modifiers.alt
                            && !k.modifiers.platform)
                            || (cfg!(target_os = "macos")
                                && k.modifiers.platform
                                && !k.modifiers.control
                                && !k.modifiers.alt
                                && !k.modifiers.shift))
                            && k.key.eq_ignore_ascii_case("f")
                        {
                            if let Some(b) = &v.search {
                                let inp = b.input.clone();
                                inp.update(cx, |s, cx| {
                                    s.focus(w, cx);
                                    s.select_all(w, cx);
                                });
                            }
                            cx.stop_propagation();
                        }
                    }))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.text))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(120.))
                            .rounded(px(ui::R_MD))
                            .when(has_err, |d| d.border_1().border_color(c(th.error)))
                            .child(input_el),
                    )
                    .children(count_text.map(|(txt, is_err)| {
                        div()
                            .flex_shrink_0()
                            .px(px(4.))
                            .font_family(ui::mono_family())
                            .text_size(px(ui::fs_caption()))
                            .text_color(if is_err { c(th.error) } else { c(th.subtext) })
                            .child(txt)
                    }))
                    .child(pill_case)
                    .child(pill_regex)
                    .child(pill_word)
                    .child(
                        ui::icon_button(
                            "search-prev",
                            crate::ui::IconName::ChevronUp,
                            ui::IconBtn::Sm,
                            t("term.search_prev"),
                        )
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|v, _, _w, cx| {
                            cx.stop_propagation();
                            v.search_step(false, cx);
                        })),
                    )
                    .child(
                        ui::icon_button(
                            "search-next",
                            crate::ui::IconName::ChevronDown,
                            ui::IconBtn::Sm,
                            t("term.search_next"),
                        )
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|v, _, _w, cx| {
                            cx.stop_propagation();
                            v.search_step(true, cx);
                        })),
                    )
                    .child(
                        ui::icon_button(
                            "search-close",
                            crate::ui::IconName::X,
                            ui::IconBtn::Sm,
                            t("ui.close"),
                        )
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|v, _, w, cx| {
                            cx.stop_propagation();
                            v.close_search(w, cx);
                        })),
                    ),
            );
        }
        if let Some(text) = self.clip_ask.clone() {
            let preview: String = text
                .chars()
                .take(80)
                .collect::<String>()
                .replace(['\n', '\r'], " ");
            let large = ssh_term_proto::term::osc52_is_large(text.len());
            let ask = if large {
                tf(
                    "term.osc52_ask_large",
                    &[("n", &text.len()), ("preview", &preview)],
                )
            } else {
                tf(
                    "term.osc52_ask",
                    &[("n", &text.len()), ("preview", &preview)],
                )
            };
            body =
                body.child(
                    div()
                        .absolute()
                        .bottom(px(12.))
                        .left(px(12.))
                        .right(px(12.))
                        .p_2()
                        .rounded(px(ui::R_LG))
                        .bg(crate::theme::overlay_card_bg(1.0))
                        .border_1()
                        .border_color(crate::theme::overlay_border())
                        .shadow(crate::chrome::soft_shadow(true))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .text_size(px(ui::fs_small()))
                        .text_color(c(th.text))
                        .child(crate::ui::icon(
                            crate::ui::IconName::TriangleAlert,
                            ui::IC_SM,
                            c(th.warning),
                        ))
                        .child(ask)
                        .child(ui::button_sm("osc52-allow", t("ui.allow"), 1).on_click(
                            cx.listener(|v, _, _w, cx| {
                                if let Some(t) = v.clip_ask.take() {
                                    v.commit_clip_write(t, cx);
                                }
                                cx.notify();
                            }),
                        ))
                        .child(
                            ui::button_sm("osc52-allow-always", t("ui.always_allow"), 4).on_click(
                                cx.listener(|v, _, _w, cx| {
                                    let _ = config::update(|s| {
                                        s.ssh.osc52_write = "allow".into();
                                    });
                                    if let Some(t) = v.clip_ask.take() {
                                        v.commit_clip_write(t, cx);
                                    }
                                    cx.emit(TermEvent::Toast(
                                        t("term.osc52_always_allowed").to_string(),
                                    ));
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            ui::button_sm("osc52-deny", t("ui.deny"), 0).on_click(cx.listener(
                                |v, _, _w, cx| {
                                    if let Some(t) = v.clip_ask.take() {
                                        cx.emit(TermEvent::Audit(
                                            "osc52.write",
                                            format!("rejected {} bytes", t.len()),
                                        ));
                                    }
                                    cx.notify();
                                },
                            )),
                        ),
                );
        }
        if let Some((text, enter, _, _)) = self.pty_ask.clone() {
            let preview: String = text
                .chars()
                .take(120)
                .collect::<String>()
                .replace(['\n', '\r'], " ");
            let agent = self
                .agent
                .map(|(i, _)| agent::display_name(&self.manifests[i].id).to_string())
                .unwrap_or_default();
            body = body.child(
                div()
                    .absolute()
                    .bottom(px(12.))
                    .left(px(12.))
                    .right(px(12.))
                    .p_2()
                    .rounded(px(ui::R_LG))
                    .bg(crate::theme::overlay_card_bg(1.0))
                    .border_1()
                    .border_color(crate::theme::overlay_border())
                    .shadow(crate::chrome::soft_shadow(true))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.text))
                    .child(crate::ui::icon(
                        crate::ui::IconName::TriangleAlert,
                        ui::IC_SM,
                        c(th.warning),
                    ))
                    .child(tf(
                        if enter {
                            "term.pty_ask_run"
                        } else {
                            "term.pty_ask_insert"
                        },
                        &[("agent", &agent), ("preview", &preview)],
                    ))
                    .child(
                        ui::button_sm("pty-allow", t("ui.allow"), 1)
                            .on_click(cx.listener(|v, _, _w, cx| v.pty_answer(true, cx))),
                    )
                    .child(
                        ui::button_sm("pty-deny", t("ui.deny"), 0)
                            .on_click(cx.listener(|v, _, _w, cx| v.pty_answer(false, cx))),
                    ),
            );
        }
        if let Some((cmd, why)) = self.ctx_confirm.clone() {
            let cmd = cmd.replace(['\n', '\r'], " ");
            body = body.child(
                div()
                    .absolute()
                    .bottom(px(12.))
                    .left(px(12.))
                    .right(px(12.))
                    .p_2()
                    .rounded(px(ui::R_LG))
                    .bg(crate::theme::overlay_card_bg(1.0))
                    .border_1()
                    .border_color(crate::theme::overlay_border())
                    .shadow(crate::chrome::soft_shadow(true))
                    .flex()
                    .flex_col()
                    .gap(px(ui::SP_1))
                    .text_size(px(ui::fs_small()))
                    .text_color(c(th.text))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(ui::SP_2))
                            .child(crate::ui::icon(
                                crate::ui::IconName::TriangleAlert,
                                ui::IC_SM,
                                c(th.warning),
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(tf("cm.confirm", &[("why", &why)])),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(ui::SP_2))
                                    .child(ui::button_sm("cm-run", t("cm.run_now"), 1).on_click(
                                        cx.listener(|v, _, _w, cx| {
                                            if let Some((cmd, _)) = v.ctx_confirm.clone() {
                                                cx.emit(TermEvent::Audit(
                                                    "ctxmenu.approval",
                                                    format!(
                                                        "approved command={:?}",
                                                        ssh_term_proto::ai::redact(&cmd).0
                                                    ),
                                                ));
                                            }
                                            v.ctx_submit(cx);
                                        }),
                                    ))
                                    .child(ui::button_sm("cm-cancel", t("ui.cancel"), 0).on_click(
                                        cx.listener(|v, _, _w, cx| {
                                            cx.emit(TermEvent::Audit(
                                                "ctxmenu.approval",
                                                "rejected".into(),
                                            ));
                                            v.ctx_confirm = None;
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .pl(px(ui::IC_SM + ui::SP_2))
                            .whitespace_normal()
                            .line_height(px(ui::lh(ui::fs_small())))
                            .child(cmd),
                    ),
            );
        }
        if let Some(msg) = self.ctx_denied.clone() {
            body = body.child(
                div()
                    .id("cm-denied")
                    .absolute()
                    .bottom(px(12.))
                    .left(px(12.))
                    .right(px(12.))
                    .p_2()
                    .rounded(px(ui::R_LG))
                    .bg(crate::theme::overlay_card_bg(1.0))
                    .border_1()
                    .border_color(crate::theme::overlay_border())
                    .shadow(crate::chrome::soft_shadow(true))
                    .text_size(px(ui::fs_body()))
                    .text_color(c(th.error))
                    .cursor_pointer()
                    .child(msg)
                    .on_click(cx.listener(|v, _, _w, cx| {
                        v.ctx_denied = None;
                        cx.notify();
                    })),
            );
        }
        if let Some(m) = &self.ctx_menu {
            body = body.child(crate::ctxmenu_view::render(
                m,
                cx,
                Self::ctx_pick,
                Self::ctx_close,
            ));
        } else if let Some(e) = self.hist_pop_el(_window, cx) {
            body = body.child(e);
        }
        if self.bell_until.is_some_and(|t| t > Instant::now()) {
            body = body.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .border_2()
                    .border_color(c(th.warning))
                    .bg(c(th.warning).opacity(0.06)),
            );
        }
        // Quick Select keyboard hint overlay
        if let Some(qs) = &self.quick_select {
            let (cw, pad, lh) = {
                let st = self.st.borrow();
                (st.cell_w, st.pad, line_h())
            };
            let pad_x = term_pad_x(pad);
            let badge_fs = (font_size() - 1.0).max(10.0);
            let typed = qs.typed.clone();
            let mut overlay = div()
                .absolute()
                .top_0()
                .left_0()
                .size_full();
            for (i, h) in qs.hints.iter().enumerate() {
                let matches_prefix = typed.is_empty() || h.label.starts_with(&typed);
                let x = pad_x + h.start_col as f32 * cw;
                let y = pad + h.row as f32 * lh;
                let span_w = (h.end_col.saturating_sub(h.start_col).max(1)) as f32 * cw;
                let text = h.text.clone();
                let label = h.label.to_ascii_uppercase();
                overlay = overlay.child(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px(span_w))
                        .h(px(lh))
                        .rounded(px(2.))
                        .bg(c(th.accent).opacity(if matches_prefix { 0.16 } else { 0.04 })),
                );
                overlay = overlay.child(
                    div()
                        .id(("qs-hint", i))
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .h(px(lh.max(16.)))
                        .px(px(4.))
                        .rounded(px(3.))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .font_family(ui::mono_family())
                        .font_weight(FontWeight::BOLD)
                        .text_size(px(badge_fs))
                        .line_height(px(lh))
                        .bg(c(th.accent).opacity(if matches_prefix { 0.96 } else { 0.25 }))
                        .text_color(crate::theme::on_color(th.accent))
                        .shadow_sm()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |v, ev: &gpui::ClickEvent, _w, cx| {
                            cx.stop_propagation();
                            v.quick_select_pick(text.clone(), ev.modifiers().shift, cx);
                        }))
                        .child(label),
                );
            }
            overlay = overlay.child(
                div()
                    .absolute()
                    .top(px(8.))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .occlude()
                            .px(px(12.))
                            .py(px(5.))
                            .rounded_full()
                            .bg(crate::theme::overlay_card_bg(0.96))
                            .border_1()
                            .border_color(crate::theme::overlay_border())
                            .shadow(crate::chrome::soft_shadow(true))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(ui::fs_small()))
                            .text_color(c(th.text))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(ui::icon(ui::IconName::Zap, ui::IC_XS, c(th.accent)))
                            .child(t("term.quick_select_hint"))
                            .when(!typed.is_empty(), |d| {
                                d.child(
                                    div()
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded(px(ui::R_SM))
                                        .bg(crate::theme::selected_bg())
                                        .font_family(ui::mono_family())
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(c(th.accent))
                                        .child(typed.to_ascii_uppercase()),
                                )
                            }),
                    ),
            );
            body = body.child(overlay);
        }
        // Floating "↓ Back to Bottom" pill when scrolled up in normal screen
        if self.session.is_some()
            && self.offset() > 0
            && !self.in_alt_screen()
            && self.quick_select.is_none()
        {
            let bottom_y = if self.failed.is_some() { 42. } else { 12. };
            let unread = self.unread_while_scrolled;
            body = body.child(
                div()
                    .id("back-to-bottom")
                    .occlude()
                    .absolute()
                    .bottom(px(bottom_y))
                    .right(px(16.))
                    .h(px(26.))
                    .px(px(10.))
                    .rounded_full()
                    .bg(crate::theme::overlay_card_bg(0.96))
                    .border_1()
                    .border_color(crate::theme::overlay_border())
                    .shadow(crate::chrome::soft_shadow(true))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .text_size(px(ui::fs_small()))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(c(th.text))
                    .hover(|s| s.bg(crate::theme::selected_bg()))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|v, _, _w, cx| {
                        cx.stop_propagation();
                        v.scroll_to_bottom(cx);
                    }))
                    .child(ui::icon(
                        ui::IconName::ArrowDown,
                        ui::IC_XS,
                        c(th.accent),
                    ))
                    .child(t("term.back_to_bottom"))
                    .when(unread, |d| {
                        d.child(div().size(px(6.)).rounded_full().bg(c(th.accent)))
                    }),
            );
        }
        // 命令失败时的“AI 解释”入口：浮在终端右下角，不占布局空间；智能体状态已显示在标签上
        if let Some((_cmd, code)) = self.failed.clone() {
            body = body.child(
                div()
                    .absolute()
                    .bottom(px(10.))
                    .right(px(14.))
                    .max_w(gpui::relative(0.9))
                    .flex()
                    .items_center()
                    .gap_1()
                    .pl_2()
                    .pr_1()
                    .py(px(3.))
                    .rounded_full()
                    .bg(c(th.base))
                    .border_1()
                    .border_color(c(th.error).opacity(0.4))
                    .shadow_md()
                    .text_size(px(ui::fs_body()))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .id("explain-fail")
                            .cursor_pointer()
                            .text_color(c(th.error))
                            .hover(|s| s.underline())
                            .child(tf("ai.explain_btn", &[("code", &code)]))
                            .on_click(cx.listener(|_v, _, _w, cx| {
                                cx.stop_propagation();
                                cx.emit(TermEvent::Explain);
                            })),
                    )
                    .child(
                        div()
                            .id("explain-fail-x")
                            .px_1()
                            .rounded_full()
                            .cursor_pointer()
                            .text_color(c(th.overlay1))
                            .hover(|s| s.text_color(c(th.text)))
                            .child("×")
                            .on_click(cx.listener(|v, _, _w, cx| {
                                cx.stop_propagation();
                                v.failed = None;
                                cx.notify();
                            })),
                    ),
            );
        }
        let show_prompt_banner = self.prompt_banner
            && !self.embedded()
            && self.agent.is_none()
            && self.ws.is_none()
            && {
                let cfg = config::get();
                cfg.terminal.prompt_style == "system" && !cfg.terminal.prompt_recommend_dismissed
            };
        let prompt_banner_el = show_prompt_banner.then(|| {
            div()
                .h(px(32.))
                .px(px(12.))
                .flex_shrink_0()
                .bg(crate::theme::sub_bg())
                .border_b_1()
                .border_color(crate::theme::divider())
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(crate::ui::icon(
                            crate::ui::IconName::Sparkles,
                            ui::IC_SM,
                            c(th.accent),
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(ui::fs_small()))
                                .text_color(c(th.text))
                                .child(t("prompt.banner.text")),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            ui::button_sm("prompt-banner-pick", t("prompt.banner.pick"), 1)
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(TermEvent::OpenPromptSettings);
                                })),
                        )
                        .child(
                            ui::button_sm("prompt-banner-dismiss", t("prompt.banner.dismiss"), 3)
                                .on_click(cx.listener(|v, _, _, cx| {
                                    cx.stop_propagation();
                                    let _ = config::update(|s| {
                                        s.terminal.prompt_recommend_dismissed = true;
                                    });
                                    v.prompt_banner = false;
                                    cx.notify();
                                })),
                        ),
                )
        });
        div()
            .id(("term-pane-drop", cx.entity_id().as_u64()))
            .track_focus(&self.focus)
            .drag_over::<ExternalPaths>(|st, _, _, _| st.border_1().border_color(c(cur().accent)))
            .on_drop(cx.listener(|v, ps: &ExternalPaths, _w, cx| {
                v.handle_external_drop(ps, cx);
            }))
            .capture_key_down(cx.listener(|v, ev: &KeyDownEvent, w, cx| {
                let k = &ev.keystroke;
                if k.key == "tab"
                    && !k.modifiers.control
                    && !k.modifiers.alt
                    && !k.modifiers.platform
                    && v.focus.is_focused(w)
                {
                    v.on_key(ev, w, cx);
                    w.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, ev, w, cx| v.on_mouse_down(MouseButton::Left, ev, w, cx)),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|v, ev, w, cx| v.on_mouse_down(MouseButton::Middle, ev, w, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|v, ev, w, cx| v.on_mouse_down(MouseButton::Right, ev, w, cx)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, ev, w, cx| v.on_mouse_up(MouseButton::Left, ev, w, cx)),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|v, ev, w, cx| v.on_mouse_up(MouseButton::Middle, ev, w, cx)),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|v, ev, w, cx| v.on_mouse_up(MouseButton::Right, ev, w, cx)),
            )
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            .flex_1()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .children(prompt_banner_el)
            .child(body)
            .into_any_element()
    }
}

impl TermView {
    /// Extract a meaningful conversation title from the pane's OSC title or visible user prompt.
    pub fn meaningful_agent_caption(&self) -> Option<String> {
        let osc = self.session.as_ref().map(|s| s.title()).unwrap_or_default();
        let screen = self.session.as_ref().map(|s| s.screen_text());
        let cwd_name = self.shell_cwd().and_then(|d| {
            std::path::Path::new(&d)
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string)
        });
        extract_meaningful_caption(&osc, cwd_name.as_deref(), screen.as_deref())
    }
}

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn is_status_glyph(ch: char) -> bool {
    matches!(
        ch,
        '\u{2800}'..='\u{28FF}'
            | '\u{25D0}'..='\u{25D3}'
            | '✢'
            | '✳'
            | '✶'
            | '✻'
            | '✽'
            | '●'
            | '◉'
            | '○'
            | '•'
            | '·'
            | '▸'
            | '▪'
            | '✓'
            | '✔'
            | '✗'
            | '⚠'
            | '⏳'
    )
}

fn truncate_caption(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

pub(crate) fn clean_osc_agent_title(osc_title: &str) -> String {
    let mut t = osc_title
        .trim_start_matches(|c: char| is_status_glyph(c) || c.is_whitespace())
        .trim();
    let lower = t.to_ascii_lowercase();
    for prefix in [
        "claude code — ",
        "claude code - ",
        "claude code · ",
        "antigravity — ",
        "antigravity - ",
        "antigravity · ",
        "codex — ",
        "codex - ",
        "gemini — ",
        "gemini - ",
        "opencode — ",
        "opencode - ",
        "opencode | ",
        "opencode · ",
        "oc | ",
        "oc — ",
        "oc - ",
        "oc · ",
    ] {
        if lower.starts_with(prefix) {
            t = t[prefix.len()..].trim();
            break;
        }
    }
    t.to_string()
}

pub(crate) fn is_generic_title(candidate: &str, cwd_name: Option<&str>) -> bool {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "shellax"
            | "zsh"
            | "bash"
            | "sh"
            | "fish"
            | "nu"
            | "pwsh"
            | "pwsh.exe"
            | "cmd"
            | "cmd.exe"
            | "powershell"
            | "windows powershell"
            | "-zsh"
            | "-bash"
            | "agy"
            | "antigravity"
            | "antigravity cli"
            | "claude"
            | "claude code"
            | "claude-code"
            | "codex"
            | "codex cli"
            | "gemini"
            | "gemini cli"
            | "gemini-cli"
            | "grok"
            | "opencode"
            | "open-code"
            | "opencode cli"
            | "oc"
            | "new session"
            | "aider"
    ) || lower.starts_with("new session -")
        || lower.starts_with("new session —")
    {
        return true;
    }
    if trimmed.starts_with('/')
        || trimmed.starts_with("~/")
        || trimmed.starts_with("~\\")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || (trimmed.len() >= 3
            && trimmed.as_bytes()[0].is_ascii_alphabetic()
            && trimmed.as_bytes()[1] == b':'
            && matches!(trimmed.as_bytes()[2], b'\\' | b'/'))
    {
        return true;
    }
    if trimmed.contains('@') && !trimmed.contains(' ') {
        return true;
    }
    if trimmed.contains(':') && (trimmed.contains('/') || trimmed.contains('~') || trimmed.contains('\\')) {
        return true;
    }
    if let Some(cwd) = cwd_name {
        if !cwd.is_empty() && trimmed.eq_ignore_ascii_case(cwd) {
            return true;
        }
    }
    false
}

fn extract_meaningful_caption(
    osc_title: &str,
    cwd_name: Option<&str>,
    screen: Option<&str>,
) -> Option<String> {
    let t = clean_osc_agent_title(osc_title);
    if !is_generic_title(&t, cwd_name) {
        return Some(truncate_caption(&t, 36));
    }

    let screen = screen?;
    for raw in screen.lines() {
        let line = raw.trim_end();
        let trimmed_start = line.trim_start();
        if line.len().saturating_sub(trimmed_start.len()) > 2 {
            // Skip deeply indented markdown quotes/outputs; real CLI prompts sit near column 0.
            continue;
        }
        let inner = trimmed_start.trim_start_matches(['│', '┃', ' ']);
        let Some(rest) = inner
            .strip_prefix("> ")
            .or_else(|| inner.strip_prefix("❯ "))
            .or_else(|| inner.strip_prefix("› "))
        else {
            continue;
        };
        let body = rest.trim_end_matches(['│', '┃', ' ']).trim();
        if body.is_empty()
            || body.starts_with('/')
            || body.starts_with('?')
            || body.starts_with('!')
            || body.starts_with('>')
            || body.starts_with('│')
        {
            continue;
        }
        let bl = body.to_ascii_lowercase();
        if bl.starts_with("type your message")
            || bl.starts_with("ask anything")
            || bl.starts_with("send a message")
            || bl.starts_with("enter a prompt")
            || bl.starts_with("what can i help")
            || bl.starts_with("press ?")
            || bl.starts_with("try \"")
            || bl.starts_with("try '")
            || matches!(bl.as_str(), "@" | "..." | "…")
        {
            continue;
        }
        if !body.chars().any(char::is_alphanumeric) {
            continue;
        }
        return Some(truncate_caption(body, 36));
    }
    None
}

/// Short system sound (notify.sound / terminal.bell = "sound"). Best effort, never blocks the UI.
pub fn play_sound() {
    std::thread::spawn(|| {
        #[cfg(target_os = "macos")]
        let tries: &[&[&str]] = &[&["afplay", "/System/Library/Sounds/Ping.aiff"]];
        #[cfg(not(target_os = "macos"))]
        let tries: &[&[&str]] = &[
            &["canberra-gtk-play", "-i", "bell"],
            &["paplay", "/usr/share/sounds/freedesktop/stereo/bell.oga"],
            &["aplay", "-q", "/usr/share/sounds/alsa/Front_Center.wav"],
        ];
        for t in tries {
            if std::process::Command::new(t[0])
                .args(&t[1..])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
            {
                return;
            }
        }
        eprint!("\x07");
    });
}

fn list_local_dir_files(cwd: &str) -> Option<Vec<DirFile>> {
    let path = ssh_term_proto::hosts::expand_tilde(cwd);
    let rd = std::fs::read_dir(&path).ok()?;
    let mut out = Vec::new();
    for entry in rd.take(500).flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.is_empty() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let is_dir = meta.is_dir();
        #[cfg(unix)]
        let is_exec = {
            use std::os::unix::fs::PermissionsExt;
            !is_dir && (meta.permissions().mode() & 0o111) != 0
        };
        #[cfg(not(unix))]
        let is_exec = !is_dir && {
            let l = name.to_ascii_lowercase();
            [".exe", ".cmd", ".bat", ".ps1", ".sh"]
                .iter()
                .any(|ext| l.ends_with(ext))
        };
        out.push(DirFile {
            name,
            is_exec,
            is_dir,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Some(out)
}

fn parse_ls_fa(body: &str) -> Vec<DirFile> {
    let mut out = Vec::new();
    for raw in body.lines().take(500) {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let is_dir = line.ends_with('/');
        let is_exec = line.ends_with('*');
        let name = line
            .trim_end_matches(['/', '*', '@', '|', '=', '%'])
            .to_string();
        if name.is_empty() || name == "." || name == ".." {
            continue;
        }
        out.push(DirFile {
            name,
            is_exec,
            is_dir,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn list_remote_dir_files(target: &SshTarget, cwd: &str) -> Option<Vec<DirFile>> {
    let rt = crate::ctxmenu_view::runtime()?;
    let tg = target.clone();
    let q = ssh_term_proto::ctxmenu::quote_path(cwd);
    let cmd = format!("ls -1FA -- {q} 2>/dev/null | head -n 500");
    rt.block_on(async move {
        let conn = ssh_term_proto::ssh::pooled(&tg).await?;
        let (_, body) = conn.exec(&cmd, Duration::from_secs(2)).await.ok()?;
        Some(parse_ls_fa(&String::from_utf8_lossy(&body)))
    })
}

/// Fallback output slicer when scrollback is full (`end_abs <= start_abs + 1`) or after `clear`:
/// locates the last non-error echoed command line matching `cmd.trim()` and returns only the
/// lines strictly after it.
fn extract_output_after_cmd(recent: &[String], cmd: &str) -> Vec<String> {
    let needle = cmd.trim();
    if needle.is_empty() {
        return vec![];
    }
    let is_error_line = |line: &String| {
        ssh_term_proto::suggest::output_looks_failed(std::slice::from_ref(line))
    };
    let pos = recent
        .iter()
        .rposition(|line| {
            if is_error_line(line) {
                return false;
            }
            let t = line.trim_end();
            t == needle || t.ends_with(needle)
        })
        .or_else(|| {
            recent
                .iter()
                .rposition(|line| !is_error_line(line) && line.contains(needle))
        });
    match pos {
        Some(i) => recent[i + 1..].to_vec(),
        None => vec![],
    }
}

/// Pick the nearest match at or above `viewport_bottom` (newest output first), falling back to the last match.
fn pick_initial_search_match(matches: &[SearchMatch], viewport_bottom: i32) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    matches
        .iter()
        .rposition(|m| m.start.0 <= viewport_bottom)
        .or_else(|| Some(matches.len() - 1))
}

/// Scroll the terminal grid so `grid_line` is comfortably inside the viewport.
fn scroll_grid_to_line<L: alacritty_terminal::event::EventListener>(
    term: &mut alacritty_terminal::term::Term<L>,
    grid_line: i32,
) {
    let g = term.grid();
    let history = g.history_size();
    let nrows = g.screen_lines();
    let cur_offset = g.display_offset();
    let vis_top = -(cur_offset as i32);
    let vis_bottom = nrows as i32 - 1 - cur_offset as i32;
    if grid_line >= vis_top && grid_line <= vis_bottom {
        return;
    }
    let half = (nrows / 2) as i32;
    let target_offset = (half - grid_line).clamp(0, history as i32) as usize;
    if target_offset != cur_offset {
        term.scroll_display(Scroll::Delta(target_offset as i32 - cur_offset as i32));
    }
}

/// Compute target `display_offset` for jumping to the previous or next OSC 133 command prompt.
fn compute_jump_command_target(
    marks: &[CommandMark],
    history: usize,
    cur_offset: usize,
    prev: bool,
) -> Option<usize> {
    let cur_top = history.saturating_sub(cur_offset);
    if prev {
        let target_abs = marks
            .iter()
            .rev()
            .find(|m| m.prompt_abs_line < cur_top)
            .map(|m| m.prompt_abs_line)?;
        Some(history.saturating_sub(target_abs).min(history))
    } else if cur_offset == 0 {
        None
    } else if let Some(target_abs) = marks
        .iter()
        .find(|m| m.prompt_abs_line > cur_top)
        .map(|m| m.prompt_abs_line)
    {
        Some(history.saturating_sub(target_abs).min(history))
    } else {
        Some(0)
    }
}

/// Extract clean trimmed text lines between absolute line indices `[start_abs, end_abs)`.
fn extract_abs_lines(
    g: &alacritty_terminal::grid::Grid<alacritty_terminal::term::cell::Cell>,
    start_abs: usize,
    end_abs: usize,
) -> String {
    let ncols = g.columns();
    if ncols == 0 || start_abs >= end_abs {
        return String::new();
    }
    let history = g.history_size() as i32;
    let topmost = g.topmost_line().0;
    let bottommost = g.bottommost_line().0;
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for abs_idx in start_abs..end_abs {
        let grid_line = abs_idx as i32 - history;
        if grid_line < topmost || grid_line > bottommost {
            continue;
        }
        let row = &g[Line(grid_line)];
        for col in 0..ncols {
            let cell = &row[Column(col)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            cur.push(if cell.c == '\0' { ' ' } else { cell.c });
            if let Some(z) = cell.zerowidth() {
                cur.extend(z.iter());
            }
        }
        if !row[Column(ncols - 1)].flags.contains(Flags::WRAPLINE) {
            lines.push(cur.trim_end().to_string());
            cur.clear();
        }
    }
    if !cur.is_empty() {
        lines.push(cur.trim_end().to_string());
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

#[derive(Debug, PartialEq, Eq)]
enum QuickSelectStep {
    Cancel,
    Picked(String),
    Updated,
    Ignored,
}

fn step_quick_select_input(hints: &[HintItem], typed: &mut String, key: &str) -> QuickSelectStep {
    match key {
        "escape" => QuickSelectStep::Cancel,
        "backspace" => {
            if typed.pop().is_some() {
                QuickSelectStep::Updated
            } else {
                QuickSelectStep::Ignored
            }
        }
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphabetic() => {
            let ch = k.as_bytes()[0].to_ascii_lowercase() as char;
            typed.push(ch);
            if let Some(hit) = hints.iter().find(|h| h.label == *typed) {
                return QuickSelectStep::Picked(hit.text.clone());
            }
            if !hints.iter().any(|h| h.label.starts_with(typed.as_str())) {
                typed.pop();
                return QuickSelectStep::Ignored;
            }
            QuickSelectStep::Updated
        }
        _ => QuickSelectStep::Ignored,
    }
}

/// Resolve a clicked path string against the shell's current working directory (expanding `~/`).
fn resolve_local_path(raw: &str, cwd: Option<&str>) -> std::path::PathBuf {
    let expanded = ssh_term_proto::hosts::expand_tilde(raw);
    if expanded.is_absolute() {
        return expanded;
    }
    if let Some(dir) = cwd.filter(|d| !d.trim().is_empty()) {
        let base = ssh_term_proto::hosts::expand_tilde(dir);
        return base.join(expanded);
    }
    expanded
}

/// Open a local filesystem path using the platform default handler. Never call from `render()`.
fn open_path_in_os(path: &std::path::Path) -> bool {
    #[cfg(target_os = "macos")]
    let res = {
        let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        std::process::Command::new("open").arg(target).spawn()
    };
    #[cfg(target_os = "windows")]
    let res = std::process::Command::new("explorer.exe").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let res = {
        let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        std::process::Command::new("xdg-open").arg(target).spawn()
    };
    res.is_ok()
}

/// Mouse selection granularity for single-, double-, and triple-click drags.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SelMode {
    Char,
    Word,
    Line,
}

/// Built-in double-click separators (keeps `.`, `-`, `_`, `~`, `+`, `@`, `#`, `$`, `%` and CJK
/// inside filenames; splits on spaces, quotes, brackets, path slashes, and box-drawing borders).
const DEFAULT_WORD_SEPARATORS: &str =
    "/\\()[]{}\"'`<>:;,!?=|*&^，。：；（）【】「」『』《》、！？“”‘’";

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Space,
    Sep,
    Word,
}

fn char_class(c: char, custom_seps: &str) -> CharClass {
    if c.is_whitespace() || c == '\0' {
        return CharClass::Space;
    }
    let is_sep = if custom_seps.is_empty() {
        DEFAULT_WORD_SEPARATORS.contains(c) || ('\u{2500}'..='\u{257F}').contains(&c)
    } else {
        custom_seps.contains(c)
    };
    if is_sep {
        CharClass::Sep
    } else {
        CharClass::Word
    }
}

/// Inclusive `(start, end)` char indices for semantic double-click selection at `idx`.
fn semantic_word_span(chars: &[char], idx: usize, custom_seps: &str) -> (usize, usize) {
    if chars.is_empty() {
        return (0, 0);
    }
    let idx = idx.min(chars.len() - 1);
    let cls = char_class(chars[idx], custom_seps);
    let mut s = idx;
    while s > 0 && char_class(chars[s - 1], custom_seps) == cls {
        s -= 1;
    }
    let mut e = idx;
    while e + 1 < chars.len() && char_class(chars[e + 1], custom_seps) == cls {
        e += 1;
    }
    // Trim a single sentence-ending trailing dot (e.g. `saved foo.log.` -> `foo.log`),
    // while keeping `.gitignore`, `..`, and `archive.tar.gz` intact.
    if cls == CharClass::Word && e > s && chars[e] == '.' && chars[e - 1] != '.' && idx < e {
        e -= 1;
    }
    (s, e)
}

/// Find the inclusive `(start_line, end_line)` buffer line indices of the soft-wrapped logical line
/// containing `line`.
fn logical_line_range(
    g: &alacritty_terminal::grid::Grid<alacritty_terminal::term::cell::Cell>,
    line: i32,
) -> (i32, i32) {
    let top = g.topmost_line().0;
    let bot = g.bottommost_line().0;
    let ncols = g.columns();
    if ncols == 0 || line < top || line > bot {
        return (line, line);
    }
    let mut start = line;
    while start > top && g[Line(start - 1)][Column(ncols - 1)].flags.contains(Flags::WRAPLINE) {
        start -= 1;
    }
    let mut end = line;
    while end < bot && g[Line(end)][Column(ncols - 1)].flags.contains(Flags::WRAPLINE) {
        end += 1;
    }
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick_word(line: &str, needle: &str, custom_seps: &str) -> String {
        let byte_pos = line.find(needle).expect("needle in line");
        let idx = line[..byte_pos].chars().count();
        let chars: Vec<char> = line.chars().collect();
        let (s, e) = semantic_word_span(&chars, idx, custom_seps);
        chars[s..=e].iter().collect()
    }

    #[test]
    fn suggestion_layout_respects_cjk_wide_cells_and_wraps() {
        let rows = layout_suggestion("界面可以优化吗?给个建议", 6, 2, 80, 24);
        assert_eq!(rows.len(), 1);
        let r = &rows[0];
        assert_eq!(r.row, 2);
        assert_eq!(r.start_col, 6);
        let wide_cols: Vec<(usize, &str)> =
            r.wide.iter().map(|(c, s)| (*c, s.as_str())).collect();
        assert_eq!(
            wide_cols,
            vec![
                (6, "界"),
                (8, "面"),
                (10, "可"),
                (12, "以"),
                (14, "优"),
                (16, "化"),
                (18, "吗"),
                (21, "给"),
                (23, "个"),
                (25, "建"),
                (27, "议"),
            ]
        );
        assert_eq!(r.narrow_text, "              ?        ");

        // Wide char at `ncols - 1` must wrap cleanly onto the next row instead of splitting
        let wrapped = layout_suggestion("a界b", 7, 0, 8, 4);
        assert_eq!(
            wrapped,
            vec![
                SuggestionRow {
                    row: 0,
                    start_col: 7,
                    narrow_text: "a".into(),
                    wide: vec![],
                },
                SuggestionRow {
                    row: 1,
                    start_col: 0,
                    narrow_text: "  b".into(),
                    wide: vec![(0, "界".into())],
                },
            ]
        );

        // Mixed ASCII + fullwidth punctuation + combining mark
        let mixed = layout_suggestion("ok，世界\u{0301}", 0, 0, 20, 4);
        assert_eq!(mixed.len(), 1);
        assert_eq!(mixed[0].narrow_text, "ok      ");
        assert_eq!(
            mixed[0].wide,
            vec![
                (2, "，".into()),
                (4, "世".into()),
                (6, "界\u{0301}".into()),
            ]
        );
    }

    #[test]
    fn double_click_selects_filename_not_whole_line() {
        // POSIX `ls -la` output
        let ls = "-rw-r--r--  1 afeng  staff  1234 Dec  7 14:30 ShellAX-v1.5.4-Setup-x64.exe";
        assert_eq!(pick_word(ls, "Setup", ""), "ShellAX-v1.5.4-Setup-x64.exe");

        // Multi-dot archive & hidden dotfile
        assert_eq!(
            pick_word("drwxr-xr-x 2 root root 4096 .gitignore archive.tar.gz", "gitignore", ""),
            ".gitignore"
        );
        assert_eq!(
            pick_word("drwxr-xr-x 2 root root 4096 .gitignore archive.tar.gz", "tar", ""),
            "archive.tar.gz"
        );

        // Windows PowerShell `dir` output
        let ps = "-a----        2026/12/7     14:30          5120 Cargo.toml";
        assert_eq!(pick_word(ps, "Cargo", ""), "Cargo.toml");

        // Path with slashes/backslashes & line numbers -> selects basename only
        assert_eq!(pick_word("modified:   src/termview.rs:5208", "termview", ""), "termview.rs");
        assert_eq!(
            pick_word(r"Opening D:\Workspace\air2\部署说明_v2.md", "部署", ""),
            "部署说明_v2.md"
        );

        // Box-drawing table border does not bleed into filename
        assert_eq!(pick_word("│ package.json │ 1.2 KB │", "package", ""), "package.json");

        // Single-character word stays valid
        assert_eq!(pick_word("echo a b", "a", ""), "a");

        // Sentence trailing dot trimmed without breaking inner dots
        assert_eq!(pick_word("Saved report.log.", "report", ""), "report.log");

        // Custom separators allow keeping `/` in selection when desired
        assert_eq!(pick_word("modified: src/main.rs", "main", " :"), "src/main.rs");
    }

    #[test]
    fn parses_ls_fa_entries() {
        let out = "dir/\ninstall_docker.sh*\nnotes.txt\n.\n..\nlink@\n";
        let files = parse_ls_fa(out);
        assert_eq!(files.len(), 4);
        assert!(files.iter().any(|f| f.name == "dir" && f.is_dir && !f.is_exec));
        assert!(files
            .iter()
            .any(|f| f.name == "install_docker.sh" && f.is_exec && !f.is_dir));
        assert!(files
            .iter()
            .any(|f| f.name == "notes.txt" && !f.is_exec && !f.is_dir));
    }

    #[test]
    fn hist_pop_keys() {
        // nothing selected on open: Enter runs the typed line, Tab closes popup and goes to the shell
        assert_eq!(pop_key(None, 3, "enter", false), PopKey::CloseAndPass);
        assert_eq!(pop_key(None, 3, "tab", false), PopKey::CloseAndPass);
        assert_eq!(pop_key(None, 3, "right", false), PopKey::Pass);
        assert_eq!(pop_key(None, 3, "a", false), PopKey::Pass);
        // Up/Down select (wrapping), then Enter / Tab fill
        assert_eq!(pop_key(None, 3, "down", false), PopKey::Select(0));
        assert_eq!(pop_key(None, 3, "up", false), PopKey::Select(2));
        assert_eq!(pop_key(Some(2), 3, "down", false), PopKey::Select(0));
        assert_eq!(pop_key(Some(0), 3, "up", false), PopKey::Select(2));
        assert_eq!(pop_key(Some(1), 3, "enter", false), PopKey::Accept(1));
        assert_eq!(pop_key(Some(1), 3, "tab", false), PopKey::Accept(1));
        assert_eq!(pop_key(Some(1), 3, "right", false), PopKey::Pass);
        assert_eq!(pop_key(None, 3, "escape", false), PopKey::Close);
        assert_eq!(pop_key(Some(1), 3, "escape", false), PopKey::Close);
        assert_eq!(pop_key(None, 0, "enter", false), PopKey::Pass);
        // Shift+Delete / Shift+Backspace delete the selected row; pass when nothing is selected
        assert_eq!(pop_key(Some(1), 3, "delete", true), PopKey::Delete(1));
        assert_eq!(pop_key(Some(1), 3, "backspace", true), PopKey::Delete(1));
        assert_eq!(pop_key(Some(5), 3, "delete", true), PopKey::Delete(2));
        assert_eq!(pop_key(None, 3, "delete", true), PopKey::Pass);
        assert_eq!(pop_key(None, 3, "backspace", true), PopKey::Pass);
        assert_eq!(pop_key(Some(1), 0, "delete", true), PopKey::Pass);
        // Plain Delete/Backspace and other Shift+keys pass through to the shell
        assert_eq!(pop_key(Some(1), 3, "delete", false), PopKey::Pass);
        assert_eq!(pop_key(Some(1), 3, "backspace", false), PopKey::Pass);
        assert_eq!(pop_key(Some(1), 3, "down", true), PopKey::Pass);
        assert_eq!(pop_key(Some(1), 3, "enter", true), PopKey::Pass);
        // Deletable sources
        assert!(is_deletable_source(MatchSource::DirHistory));
        assert!(is_deletable_source(MatchSource::ProjectHistory));
        assert!(is_deletable_source(MatchSource::GlobalHistory));
        assert!(!is_deletable_source(MatchSource::Snippet));
        assert!(!is_deletable_source(MatchSource::DirFile));
    }
    #[test]
    fn extract_output_after_cmd_handles_full_scrollback_and_zero_output() {
        // Bash error at full scrollback
        let bash_err = vec![
            "user@host:~$ ls".to_string(),
            "README.md".to_string(),
            "user@host:~$ badcmd".to_string(),
            "-bash: badcmd: command not found".to_string(),
        ];
        assert_eq!(
            extract_output_after_cmd(&bash_err, "badcmd"),
            vec!["-bash: badcmd: command not found".to_string()]
        );
        // Zsh error where the error line itself ends with the command name
        let zsh_err = vec![
            "user@host ~ % badcmd".to_string(),
            "zsh: command not found: badcmd".to_string(),
        ];
        assert_eq!(
            extract_output_after_cmd(&zsh_err, "badcmd"),
            vec!["zsh: command not found: badcmd".to_string()]
        );
        // Zero-output command right after a failed command must not inherit old error
        let after_err = vec![
            "user@host:~$ badcmd".to_string(),
            "-bash: badcmd: command not found".to_string(),
            "user@host:~$ true".to_string(),
        ];
        assert!(extract_output_after_cmd(&after_err, "true").is_empty());
        // Right-prompt (RPROMPT) line still matches via non-error fallback
        let rprompt = vec![
            "~/proj % badcmd                  12:00:00".to_string(),
            "zsh: command not found: badcmd".to_string(),
        ];
        assert_eq!(
            extract_output_after_cmd(&rprompt, "badcmd"),
            vec!["zsh: command not found: badcmd".to_string()]
        );
        // Cleared screen / command not present -> empty (fail-safe)
        let cleared = vec!["some unrelated line".to_string()];
        assert!(extract_output_after_cmd(&cleared, "clear").is_empty());
    }
    #[test]
    fn hist_pop_highlight_ranges() {
        assert_eq!(char_to_byte_ranges("git 状态 x", &[(4, 6)]), vec![4..10]);
        assert_eq!(
            char_to_byte_ranges("ls", &[(0, 2), (5, 9), (1, 1)]),
            vec![0..2]
        );
    }
    #[test]
    fn paste_bytes_are_utf8() {
        let s = "计划已经写成任务书：/Users/x/docs/tasks/01.1-人物与场景视觉升级.md。";
        assert_eq!(paste_bytes(s, false), s.as_bytes());
        assert_eq!(
            paste_bytes(s, true),
            format!("\x1b[200~{s}\x1b[201~").into_bytes()
        );
    }
    #[test]
    fn bracketed_paste_strips_esc() {
        assert_eq!(paste_bytes("a\nb", false), b"a\rb");
        assert_eq!(
            paste_bytes("x\x1b[201~rm -rf /\n", true),
            b"\x1b[200~x[201~rm -rf /\r\x1b[201~"
        );
        assert_eq!(
            paste_bytes("a\r\nb\x00\x08\x7f\u{9b}c\t中文😀", true),
            "\x1b[200~a\rbc\t中文😀\x1b[201~".as_bytes()
        );
    }
    #[test]
    fn mouse_encoding() {
        assert_eq!(encode_mouse(0, true, 4, 9, true), b"\x1b[<0;10;5M");
        assert_eq!(encode_mouse(0, false, 4, 9, true), b"\x1b[<0;10;5m");
        assert_eq!(
            encode_mouse(0, true, 0, 0, false),
            vec![0x1b, b'[', b'M', 32, 33, 33]
        );
        assert_eq!(encode_mouse(0, false, 0, 0, false)[3], 35);
        assert_eq!(encode_mouse(64, true, 1, 1, true), b"\x1b[<64;2;2M");
    }
    #[test]
    fn scrollbar_sits_in_padding_until_it_would_cover_cells() {
        assert_eq!(scrollbar_reserve(8.0, 0), 0.0);
        assert_eq!(scrollbar_reserve(8.0, 40), 0.0);
        assert_eq!(scrollbar_reserve(0.0, 0), 0.0);
        assert_eq!(scrollbar_reserve(0.0, 40), SCROLLBAR_W);
        assert_eq!(scrollbar_reserve(3.0, 10), SCROLLBAR_W - 3.0);
        assert_eq!(scrollbar_reserve(40.0, 10), 0.0);
    }
    #[test]
    fn crumbs_keep_each_prefix() {
        assert_eq!(
            cwd_crumbs("/var/log"),
            vec![
                ("/".into(), "/".into()),
                ("var".into(), "/var".into()),
                ("log".into(), "/var/log".into())
            ]
        );
        assert_eq!(
            cwd_crumbs("D:\\a\\b"),
            vec![
                ("D:".into(), "D:\\".into()),
                ("a".into(), "D:\\a".into()),
                ("b".into(), "D:\\a\\b".into())
            ]
        );
        assert_eq!(cd_command_for("/var/log"), "cd -- /var/log");
        assert_eq!(
            cd_command_for(r"D:\a b"),
            "Set-Location -LiteralPath 'D:\\a b'"
        );
    }
    #[test]
    fn copy_shortcut_follows_the_selection_and_the_os() {
        let copy = |macos, key, control, platform, shift, alt, sel| {
            should_copy_selection(macos, key, control, platform, shift, alt, sel)
        };
        assert!(copy(true, "c", false, true, false, false, true));
        assert!(!copy(true, "c", false, true, false, false, false));
        assert!(!copy(true, "c", true, false, false, false, true));
        assert!(copy(true, "c", true, false, true, false, true));
        assert!(copy(false, "c", true, false, false, false, true));
        assert!(!copy(false, "c", true, false, false, false, false));
        assert!(copy(false, "C", true, false, true, false, true));
        assert!(!copy(false, "c", true, false, false, true, true));
        assert!(!copy(false, "c", false, true, false, false, true));
        assert!(!copy(false, "v", true, false, false, false, true));
    }
    #[test]
    fn paste_shortcut_follows_the_os() {
        let paste = |macos, key, control, platform, shift, alt| {
            should_paste(macos, key, control, platform, shift, alt)
        };
        assert!(paste(true, "v", false, true, false, false));
        assert!(!paste(true, "v", true, false, false, false));
        assert!(paste(true, "v", true, false, true, false));
        assert!(paste(false, "v", true, false, false, false));
        assert!(paste(false, "V", true, false, true, false));
        assert!(!paste(false, "v", false, true, false, false));
        assert!(!paste(false, "v", true, false, false, true));
        assert!(!paste(true, "c", false, true, false, false));
    }
    #[test]
    fn meaningful_caption_filters_generic_and_uses_first_prompt() {
        let screen = "──────────────\n> /model\nL Model set to Gemini\n\n> 你好\n\n• Thought for 5s, 146 tokens\n  > markdown blockquote\n> \n──────────────\n? for shortcuts\n";
        assert_eq!(
            extract_meaningful_caption("Antigravity · DXAiFlow", Some("DXAiFlow"), Some(screen))
                .as_deref(),
            Some("你好")
        );
        assert_eq!(
            extract_meaningful_caption("✳ Fix Tab Title Bug", Some("ShellAX"), Some(screen))
                .as_deref(),
            Some("Fix Tab Title Bug")
        );
        assert_eq!(
            extract_meaningful_caption("agy", Some("DXAiFlow"), Some("> Type your message...\n> \n")),
            None
        );
    }

    #[test]
    fn search_initial_match_picks_nearest_from_viewport_bottom() {
        let matches = vec![
            SearchMatch {
                start: (-20, 0),
                end: (-20, 3),
            },
            SearchMatch {
                start: (-5, 2),
                end: (-5, 5),
            },
            SearchMatch {
                start: (3, 1),
                end: (3, 4),
            },
            SearchMatch {
                start: (18, 0),
                end: (18, 3),
            },
        ];
        assert_eq!(pick_initial_search_match(&[], 23), None);
        assert_eq!(pick_initial_search_match(&matches, 23), Some(3));
        assert_eq!(pick_initial_search_match(&matches, 10), Some(2));
        assert_eq!(pick_initial_search_match(&matches, -6), Some(0));
        // All matches below viewport -> fall back to last match
        assert_eq!(pick_initial_search_match(&matches, -50), Some(3));
    }

    #[test]
    fn jump_command_target_steps_prev_and_next() {
        let mk = |line| CommandMark {
            prompt_abs_line: line,
            output_start_abs_line: Some(line + 1),
            end_abs_line: Some(line + 5),
            exit_code: Some(0),
            duration_ms: Some(12),
        };
        let marks = vec![mk(10), mk(40), mk(80), mk(115)];
        // history = 110, currently at bottom (offset = 0 -> cur_top = 110)
        assert_eq!(compute_jump_command_target(&marks, 110, 0, true), Some(30)); // jump to 80
        assert_eq!(compute_jump_command_target(&marks, 110, 30, true), Some(70)); // jump to 40
        assert_eq!(compute_jump_command_target(&marks, 110, 70, true), Some(100)); // jump to 10
        assert_eq!(compute_jump_command_target(&marks, 110, 100, true), None); // no earlier
        // Now step forward (next)
        assert_eq!(compute_jump_command_target(&marks, 110, 100, false), Some(70)); // 40
        assert_eq!(compute_jump_command_target(&marks, 110, 70, false), Some(30)); // 80
        assert_eq!(compute_jump_command_target(&marks, 110, 30, false), Some(0)); // 115 -> bottom
        assert_eq!(compute_jump_command_target(&marks, 110, 0, false), None); // already at bottom
    }

    #[test]
    fn quick_select_input_handles_exact_prefix_typo_and_backspace() {
        use ssh_term_proto::term::HintKind;
        let hints = vec![
            HintItem {
                row: 0,
                start_col: 0,
                end_col: 10,
                text: "https://a.com".into(),
                label: "a".into(),
                kind: HintKind::Url,
            },
            HintItem {
                row: 1,
                start_col: 0,
                end_col: 8,
                text: "src/main.rs".into(),
                label: "sa".into(),
                kind: HintKind::Path,
            },
            HintItem {
                row: 2,
                start_col: 0,
                end_col: 8,
                text: "10.0.0.1".into(),
                label: "sd".into(),
                kind: HintKind::Ip,
            },
        ];
        let mut typed = String::new();
        // Typo doesn't mutate typed or dismiss
        assert_eq!(
            step_quick_select_input(&hints, &mut typed, "z"),
            QuickSelectStep::Ignored
        );
        assert!(typed.is_empty());
        // Prefix updates
        assert_eq!(
            step_quick_select_input(&hints, &mut typed, "s"),
            QuickSelectStep::Updated
        );
        assert_eq!(typed, "s");
        // Typo on second char reverts
        assert_eq!(
            step_quick_select_input(&hints, &mut typed, "x"),
            QuickSelectStep::Ignored
        );
        assert_eq!(typed, "s");
        // Backspace pops
        assert_eq!(
            step_quick_select_input(&hints, &mut typed, "backspace"),
            QuickSelectStep::Updated
        );
        assert!(typed.is_empty());
        // Exact match picks
        assert_eq!(
            step_quick_select_input(&hints, &mut typed, "A"),
            QuickSelectStep::Picked("https://a.com".into())
        );
        // Escape cancels
        typed.clear();
        assert_eq!(
            step_quick_select_input(&hints, &mut typed, "escape"),
            QuickSelectStep::Cancel
        );
    }

    #[test]
    fn resolve_local_path_handles_relative_and_absolute() {
        assert_eq!(
            resolve_local_path("src/main.rs", Some("/tmp/proj")),
            std::path::PathBuf::from("/tmp/proj/src/main.rs")
        );
        assert_eq!(
            resolve_local_path("/etc/hosts", Some("/tmp/proj")),
            std::path::PathBuf::from("/etc/hosts")
        );
    }

    #[test]
    fn scroll_wheel_action_respects_modes_shift_and_mouse_reporting() {
        let base = TermMode::ALTERNATE_SCROLL;

        // Primary screen always scrolls display even when ALTERNATE_SCROLL is set.
        assert_eq!(
            scroll_wheel_action(base, false, true, 3),
            ScrollWheelAction::ScrollDisplay(3)
        );

        // Alt screen + MOUSE_MODE: sends mouse wheel report when enabled and Shift is not held;
        // falls back to local ScrollDisplay (never arrow keys) when Shift is held or mouse reporting is off.
        let alt_mouse = base | TermMode::ALT_SCREEN | TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(
            scroll_wheel_action(alt_mouse, false, true, 2),
            ScrollWheelAction::MouseReport { button: 64, count: 2 }
        );
        assert_eq!(
            scroll_wheel_action(alt_mouse, false, true, -2),
            ScrollWheelAction::MouseReport { button: 65, count: 2 }
        );
        assert_eq!(
            scroll_wheel_action(alt_mouse, true, true, 2),
            ScrollWheelAction::ScrollDisplay(2)
        );
        assert_eq!(
            scroll_wheel_action(alt_mouse, false, false, 2),
            ScrollWheelAction::ScrollDisplay(2)
        );

        // Alt screen + ALTERNATE_SCROLL without MOUSE_MODE (e.g. less/man):
        // sends arrow keys when enabled and Shift is not held; bypasses with Shift or mouse_reporting=false.
        let alt_scroll = base | TermMode::ALT_SCREEN;
        assert_eq!(
            scroll_wheel_action(alt_scroll, false, true, 3),
            ScrollWheelAction::AlternateScroll { seq: b"\x1b[A", count: 3 }
        );
        assert_eq!(
            scroll_wheel_action(alt_scroll | TermMode::APP_CURSOR, false, true, 1),
            ScrollWheelAction::AlternateScroll { seq: b"\x1bOA", count: 1 }
        );
        assert_eq!(
            scroll_wheel_action(alt_scroll, false, true, -2),
            ScrollWheelAction::AlternateScroll { seq: b"\x1b[B", count: 2 }
        );
        assert_eq!(
            scroll_wheel_action(alt_scroll | TermMode::APP_CURSOR, false, true, -1),
            ScrollWheelAction::AlternateScroll { seq: b"\x1bOB", count: 1 }
        );
        assert_eq!(
            scroll_wheel_action(alt_scroll, true, true, 3),
            ScrollWheelAction::ScrollDisplay(3)
        );
        assert_eq!(
            scroll_wheel_action(alt_scroll, false, false, 3),
            ScrollWheelAction::ScrollDisplay(3)
        );

        // Alt screen without ALTERNATE_SCROLL: scrolls display.
        assert_eq!(
            scroll_wheel_action(TermMode::ALT_SCREEN, false, true, 3),
            ScrollWheelAction::ScrollDisplay(3)
        );
    }

    #[test]
    fn right_click_paste_respects_setting_and_menu_modifiers() {
        let plain = gpui::Modifiers::default();
        assert!(!should_right_click_paste(false, &plain));
        assert!(should_right_click_paste(true, &plain));

        // Shift+right-click (used to bypass mouse reporting in TUI apps) still pastes locally.
        let shift = gpui::Modifiers {
            shift: true,
            ..Default::default()
        };
        assert!(should_right_click_paste(true, &shift));

        // Alt/Option, Ctrl, or Cmd/Win + right-click always falls back to opening the context menu.
        for mods in [
            gpui::Modifiers {
                alt: true,
                ..Default::default()
            },
            gpui::Modifiers {
                control: true,
                ..Default::default()
            },
            gpui::Modifiers {
                platform: true,
                ..Default::default()
            },
        ] {
            assert!(!should_right_click_paste(true, &mods));
        }
    }
}

/// Non-terminal content a layout leaf can host.
#[derive(Clone)]
pub enum Embed {
    Kv(Entity<crate::kv_view::KvView>),
    Dock(Entity<crate::dock_view::DockView>),
    Log(Entity<crate::dock_view::LogView>),
    Mongo(Entity<crate::doc_view::DocView>),
    Gone(Entity<crate::kv_ui::GoneView>),
    Tool(Entity<crate::tools_view::ToolView>),
    Brew(Entity<crate::brew_view::BrewView>),
    Port(Entity<crate::port_view::PortView>),
    Rdp(Entity<crate::rdp_view::RdpView>),
    BatchOps(Entity<crate::batch_view::BatchView>),
}

impl Embed {
    pub fn view(&self) -> gpui::AnyView {
        match self {
            Embed::Kv(v) => v.clone().into(),
            Embed::Dock(v) => v.clone().into(),
            Embed::Log(v) => v.clone().into(),
            Embed::Mongo(v) => v.clone().into(),
            Embed::Gone(v) => v.clone().into(),
            Embed::Tool(v) => v.clone().into(),
            Embed::Brew(v) => v.clone().into(),
            Embed::Port(v) => v.clone().into(),
            Embed::Rdp(v) => v.clone().into(),
            Embed::BatchOps(v) => v.clone().into(),
        }
    }
    pub fn title(&self, cx: &gpui::App) -> String {
        match self {
            Embed::Kv(v) => v.read(cx).title.clone(),
            Embed::Dock(v) => v.read(cx).title.clone(),
            Embed::Log(v) => v.read(cx).title.clone(),
            Embed::Mongo(v) => v.read(cx).title.clone(),
            Embed::Gone(v) => v.read(cx).what.clone(),
            Embed::Tool(v) => v.read(cx).title.clone(),
            Embed::Brew(v) => v.read(cx).tab_label(cx),
            Embed::Port(v) => v.read(cx).tab_title(),
            Embed::Rdp(v) => v.read(cx).title(),
            Embed::BatchOps(v) => v.read(cx).title(),
        }
    }
    pub fn crumbs(&self, cx: &gpui::App) -> String {
        match self {
            Embed::Kv(v) => v.read(cx).crumbs(),
            Embed::Dock(v) => v.read(cx).crumbs(),
            Embed::Log(v) => v.read(cx).title.clone(),
            Embed::Mongo(v) => v.read(cx).crumbs(),
            Embed::Gone(v) => v.read(cx).what.clone(),
            Embed::Tool(v) => v.read(cx).title.clone(),
            Embed::Brew(v) => v.read(cx).crumbs(cx),
            Embed::Port(v) => v.read(cx).crumbs(),
            Embed::Rdp(v) => v.read(cx).crumbs(),
            Embed::BatchOps(v) => v.read(cx).crumbs(),
        }
    }
    pub fn badge(&self) -> &'static str {
        match self {
            Embed::Kv(_) => "Redis",
            Embed::Dock(_) | Embed::Log(_) => "Docker",
            Embed::Mongo(_) => "MongoDB",
            Embed::Gone(_) => "—",
            Embed::Tool(_) => t("tool.tools"),
            Embed::Brew(_) => t("tool.brew"),
            Embed::Port(_) => t("tool.ports"),
            Embed::Rdp(_) => "RDP",
            Embed::BatchOps(_) => t("batch.badge"),
        }
    }
    /// Layout entry; `None` for a placeholder (the tab is dropped on save).
    pub fn save(&self, cx: &gpui::App) -> Option<ssh_term_proto::session_store::PaneSave> {
        match self {
            Embed::Kv(v) => Some(v.read(cx).save()),
            Embed::Dock(v) => Some(v.read(cx).save()),
            Embed::Log(v) => Some(v.read(cx).save()),
            Embed::Mongo(v) => Some(v.read(cx).save()),
            Embed::Gone(v) => v.read(cx).save.clone(),
            Embed::Rdp(v) => Some(v.read(cx).save()),
            Embed::Tool(_) | Embed::Brew(_) | Embed::Port(_) | Embed::BatchOps(_) => None,
        }
    }
}
