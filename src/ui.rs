//! Small shared widgets drawn with plain GPUI divs + Lucide icons (gpui-kit-assets, ISC).
use gpui::{
    div, prelude::*, px, svg, AnyElement, Div, ElementId, FontWeight, Hsla, SharedString, Stateful,
};
pub use gpui_kit_assets::IconName;

use crate::theme::{c, cur, divider, hover_bg, menu_sel_bg, selected_bg};

// ---- design tokens (界面规范 §3) ----
/// 字号：由「设置 › 外观 › 界面字号」B 推导（默认 13），业务视图只调用这些函数。
/// 徽标 / kbd / 计数等极短标注。
pub fn fs_caption() -> f32 {
    crate::theme::ui_size() - 2.
}
/// 次要信息、状态栏、分区标题、chip / 紧凑按钮、表头。
pub fn fs_small() -> f32 {
    crate::theme::ui_size() - 1.
}
/// 正文：列表主文本、标签页标题、菜单、按钮、输入框、面板与卡片标题。
pub fn fs_body() -> f32 {
    crate::theme::ui_size()
}
/// 弹窗标题。
pub fn fs_title() -> f32 {
    crate::theme::ui_size() + 2.
}
/// 设置页面大标题。
pub fn fs_page() -> f32 {
    crate::theme::ui_size() + 7.
}
/// 列表 / 表格里的命令、SQL、路径、哈希（等宽字体）。
pub fn fs_mono() -> f32 {
    crate::theme::ui_size() - 1.
}
/// 代码块、审批卡片里的命令、日志正文。
pub fn fs_mono_block() -> f32 {
    crate::theme::ui_size()
}
/// 行高：字号的 1.4 倍取整，列表行内文本显式设置，避免默认行高撑高行。
pub fn lh(fs: f32) -> f32 {
    (fs * 1.4).round()
}
/// 等宽场景统一使用终端字体。
pub fn mono_family() -> SharedString {
    SharedString::from(crate::config::get().font.family.clone())
}

/// 成功提示停留这么久后收起。更新的提示会换掉序号，旧计时不再清它。
pub const FLASH_SECS: u64 = 2;

/// `token_of` 仍等于 `token` 时调用 `clear`。用来收起「已复制」这类确认，又不擦掉后来的报错。
pub fn flash_after<V: 'static>(
    cx: &mut gpui::Context<V>,
    token: u64,
    token_of: impl Fn(&V) -> u64 + 'static,
    clear: impl Fn(&mut V) + 'static,
) {
    cx.spawn(async move |this, cx| {
        cx.background_executor()
            .timer(std::time::Duration::from_secs(FLASH_SECS))
            .await;
        let _ = this.update(cx, |v, cx| {
            if token_of(v) == token {
                clear(v);
                cx.notify();
            }
        });
    })
    .detach();
}

/// 间距（4px 网格）。
pub const SP_1: f32 = 4.;
pub const SP_2: f32 = 8.;
pub const SP_3: f32 = 12.;
pub const SP_4: f32 = 16.;
pub const SP_5: f32 = 20.;
pub const SP_6: f32 = 24.;
/// 列表外侧留白：行的悬停底色距岛边 6px。
pub const LIST_INSET: f32 = 6.;
/// 行内左右内边距。
pub const ROW_PX: f32 = 8.;
/// 面板内容（标题、说明文字）左右内边距 = LIST_INSET + ROW_PX，保证标题、搜索图标、行文本左对齐。
pub const PANEL_PX: f32 = 14.;
/// 树每级缩进。
pub const INDENT: f32 = 16.;
/// 输入框左右内边距。
pub const INPUT_PX: f32 = 8.;

/// Corner radius scale: tag/kbd, button/input/row, sub-card, island/popover/dialog, chat bubble.
/// 悬浮提示最大宽度；超出换行。
pub const TIP_MAX_W: f32 = 360.;
/// 锚定弹层（菜单、下拉、悬浮卡片）最大宽度。
pub const POPOVER_MAX_W: f32 = 480.;
/// 角落提示卡片（toast、更新提示）最大宽度。
pub const TOAST_MAX_W: f32 = 400.;
/// 浮层与窗口边缘的最小距离。
pub const EDGE_MARGIN: f32 = 8.;
/// 提示里单段无空格文本超过此长度时做中间省略。
const TIP_TOKEN_MAX: usize = 56;

pub const R_SM: f32 = 4.;
pub const R_MD: f32 = 6.;
pub const R_SUB: f32 = 8.;
pub const R_LG: f32 = 10.;
pub const R_XL: f32 = 12.;
pub const R_MODAL: f32 = 16.;
/// Control height scale: compact (chip, segmented), default (button, input, menu item), large (palette input, dialog CTA).
pub const H_COMPACT: f32 = 24.;
pub const H_DEFAULT: f32 = 28.;
pub const H_LARGE: f32 = 32.;
/// 列表分区标题行 / 岛标题行 / 内容岛工具栏 / 表头行 / 弹窗头部。
pub const SECTION_H: f32 = 24.;
pub const PANEL_HEAD_H: f32 = 36.;
pub const TOOLBAR_H: f32 = 36.;
pub const TABLE_HEAD_H: f32 = 28.;
pub const DIALOG_HEAD_H: f32 = 48.;
/// 单行列表 / 树行高：随字号增长，默认 28。
pub fn row_h() -> f32 {
    (crate::theme::ui_size() + 15.).max(28.)
}
/// 双行列表行高：两行文本加 6px 内边距，按 4px 网格向下取整（默认 40）。
pub fn row2_h() -> f32 {
    let b = crate::theme::ui_size();
    ((lh(b) + lh(b - 1.) + 6.) / 4.).floor() * 4.
}

/// 图标：展开箭头与行内操作 / 标题行与工具栏 / 列表实体与菜单 / 活动栏 / 空状态插图。
pub const IC_XS: f32 = 12.;
pub const IC_SM: f32 = 14.;
pub const IC_MD: f32 = 16.;
pub const IC_LG: f32 = 18.;
pub const IC_XL: f32 = 28.;
/// 实体图标角上的小徽标（生产环境盾牌）。
pub const IC_BADGE: f32 = 9.;

/// 统一的单行输入框：高 28（`large` 时 32）、圆角 6、左右内边距 8、正文字号。
/// 聚焦时只把边框换成强调色（主题关闭了外扩的聚焦环），不会被父元素裁切。
pub fn text_field(
    state: &gpui::Entity<gpui_component::input::InputState>,
    large: bool,
) -> gpui_component::input::Input {
    gpui_component::input::Input::new(state)
        .w_full()
        .h(px(if large { H_LARGE } else { H_DEFAULT }))
        .rounded(px(R_SUB))
        .px(px(INPUT_PX))
        .text_size(px(fs_body()))
}

/// 统一的搜索框：在 `text_field` 基础上加放大镜图标和清除按钮。
pub fn search_field(
    state: &gpui::Entity<gpui_component::input::InputState>,
    large: bool,
) -> gpui_component::input::Input {
    text_field(state, large)
        .prefix(icon(IconName::Search, IC_SM, c(cur().overlay1)))
        .cleanable(true)
}

/// 面板顶部放搜索框的一行：左右留白与列表行的悬停底色对齐，不被压缩。
pub fn field_row() -> Div {
    div().w_full().flex_shrink_0().px(px(LIST_INSET))
}

/// 进度环直径：与行内小图标同档，放得进 28px 高的状态条。
pub const RING: f32 = 14.;

const RING_TRACK_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 14 14" fill="none"><circle cx="7" cy="7" r="6" stroke="black" stroke-width="2"/></svg>"#;

fn ring_arc_svg_bytes(pct: usize) -> &'static [u8] {
    static ARCS: std::sync::OnceLock<Box<[Vec<u8>; 101]>> = std::sync::OnceLock::new();
    let table = ARCS.get_or_init(|| {
        let vecs: Vec<Vec<u8>> = (0..=100)
            .map(|p| {
                if p == 0 {
                    Vec::new()
                } else if p >= 100 {
                    RING_TRACK_SVG.to_vec()
                } else {
                    let a = (p as f32 / 100.0) * std::f32::consts::TAU;
                    let ex = 7.0 + 6.0 * a.sin();
                    let ey = 7.0 - 6.0 * a.cos();
                    let large = if p > 50 { 1 } else { 0 };
                    format!(
                        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 14 14" fill="none"><path d="M7 1A6 6 0 {large} 1 {ex:.3} {ey:.3}" stroke="black" stroke-width="2" stroke-linecap="butt"/></svg>"#
                    )
                    .into_bytes()
                }
            })
            .collect();
        vecs.into_boxed_slice().try_into().unwrap()
    });
    &table[pct.min(100)]
}

/// 紧凑进度环：使用 GPU Sprite Atlas 缓存的矢量单色遮罩绘制，避免 `paint_path` 在 Windows wgpu/DX12
/// 下打断主渲染通道并触发全屏 4x-MSAA 中间纹理清空与解析。
pub fn ring(frac: f32, color: Hsla) -> impl IntoElement {
    let frac = if frac.is_finite() {
        frac.clamp(0., 1.)
    } else {
        0.
    };
    let pct = if frac > 0.004 {
        ((frac * 100.0).round() as usize).clamp(1, 100)
    } else {
        0
    };
    let track = c(cur().text).opacity(0.18);
    div()
        .relative()
        .size(px(RING))
        .flex_shrink_0()
        .child(
            svg()
                .data(RING_TRACK_SVG)
                .size(px(RING))
                .flex_shrink_0()
                .text_color(track),
        )
        .when(pct > 0, |d| {
            d.child(
                div().absolute().top_0().left_0().size(px(RING)).child(
                    svg()
                        .data(ring_arc_svg_bytes(pct))
                        .size(px(RING))
                        .flex_shrink_0()
                        .text_color(color),
                ),
            )
        })
}

/// 紧凑水平微进度条：用于 26px 底部状态栏与会话列表行，纯 div 绘制，与弹窗分段条视觉统一。
pub fn micro_bar(frac: f32, width: f32, height: f32, color: Hsla) -> impl IntoElement {
    let frac = if frac.is_finite() {
        frac.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let fill_w = if frac > 0.004 {
        (width * frac).max(2.0).min(width)
    } else {
        0.0
    };
    let track = c(cur().text).opacity(0.14);
    div()
        .w(px(width))
        .h(px(height))
        .flex_shrink_0()
        .rounded_full()
        .bg(track)
        .overflow_hidden()
        .when(fill_w > 0.0, |d| {
            d.child(div().h_full().w(px(fill_w)).rounded_full().bg(color))
        })
}

/// 按 Lucide 文件名（如 `qr-code`）找内置图标；找不到返回 `None`。
pub fn icon_by_name(name: &str) -> Option<IconName> {
    let path = format!("icons/{name}.svg");
    IconName::ALL
        .iter()
        .copied()
        .find(|i| i.path().as_ref() == path)
}

/// 工具图标：声明的名字找不到时退回通用图标。
pub fn tool_icon(sp: &ssh_term_proto::tools::ToolSpec) -> IconName {
    icon_by_name(sp.icon_name())
        .or_else(|| icon_by_name(ssh_term_proto::tools::ICON_FALLBACK))
        .unwrap_or(IconName::PencilRuler)
}

pub fn icon(name: IconName, size: f32, color: Hsla) -> impl IntoElement {
    svg()
        .path(name.path())
        .size(px(size))
        .flex_shrink_0()
        .text_color(color)
}

/// Continuously rotating icon (static when `reduce_motion` is active).
pub fn spinning_icon(
    id: impl Into<ElementId>,
    name: IconName,
    size: f32,
    color: Hsla,
) -> gpui::AnyElement {
    let el = svg()
        .path(name.path())
        .size(px(size))
        .flex_shrink_0()
        .text_color(color);
    if crate::motion::reduced() {
        el.into_any_element()
    } else {
        use gpui::AnimationExt as _;
        el.with_animation(
            id,
            gpui::Animation::new(std::time::Duration::from_millis(900))
                .repeat()
                .with_max_fps(30.0),
            |s, delta| s.with_transformation(gpui::Transformation::rotate(gpui::percentage(delta))),
        )
        .into_any_element()
    }
}

pub fn icon_svg(path: impl Into<SharedString>, size: f32, color: Hsla) -> impl IntoElement {
    svg()
        .path(path.into())
        .size(px(size))
        .flex_shrink_0()
        .text_color(color)
}

/// 图标按钮档位：Sm 行内操作 / Md 岛标题行与工具栏 / Lg 标题栏 / Strip 活动栏与右工具条。
#[derive(Clone, Copy, PartialEq)]
pub enum IconBtn {
    Sm,
    Md,
    Lg,
    Strip,
}

/// 统一图标按钮：默认透明、图标 overlay1，悬停淡底 + 图标 text；必须带 tooltip。
pub fn icon_button(
    id: impl Into<ElementId>,
    ic: IconName,
    size: IconBtn,
    tip: impl Into<SharedString>,
) -> Stateful<Div> {
    icon_button_state(id, ic, size, tip, false, false)
}

/// 图标按钮的完整形态：`active` 为激活态（淡强调底 + 强调色图标），`danger` 为危险操作（悬停变红）。
pub fn icon_button_state(
    id: impl Into<ElementId>,
    ic: IconName,
    size: IconBtn,
    tip: impl Into<SharedString>,
    active: bool,
    danger: bool,
) -> Stateful<Div> {
    icon_button_svg(id, ic.path(), size, tip, active, danger)
}

/// 同 `icon_button_state`，图标换成自带的 SVG 资源路径（数据库引擎、工具箱等品牌图标）。
pub fn icon_button_svg(
    id: impl Into<ElementId>,
    path: impl Into<SharedString>,
    size: IconBtn,
    tip: impl Into<SharedString>,
    active: bool,
    danger: bool,
) -> Stateful<Div> {
    let th = cur();
    let id: ElementId = id.into();
    let group = SharedString::from(format!("ib-{id}"));
    let (boxed, glyph, radius) = match size {
        IconBtn::Sm => (20., IC_XS, R_SM),
        IconBtn::Md => (24., IC_SM, R_MD),
        IconBtn::Lg => (28., IC_MD, R_MD),
        IconBtn::Strip => (30., IC_LG, R_MD),
    };
    let tip: SharedString = tip.into();
    let (rest, hot) = if active {
        (c(th.accent), c(th.accent))
    } else if danger {
        (c(th.overlay1), c(th.error))
    } else if matches!(size, IconBtn::Strip | IconBtn::Lg) {
        // 最左/最右工具条与顶部标题栏直接叠在磨砂液态玻璃背景上，用高对比正文墨色 72% 透明度确保未选中图标始终清晰锐利
        (c(th.text).opacity(0.72), c(th.text))
    } else {
        (c(th.subtext), c(th.text))
    };
    div()
        .id(id)
        .group(group.clone())
        .size(px(boxed))
        .flex_shrink_0()
        .rounded(px(radius))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .when(active, |d| d.bg(selected_bg()))
        .when(!active, |d| {
            d.hover(move |s| {
                s.bg(if danger {
                    crate::theme::danger_bg()
                } else {
                    hover_bg()
                })
            })
            .active(|s| s.bg(selected_bg()))
        })
        // 提示为空时不挂 tooltip（仅用于菜单展开期间避免遮住第一项）
        .when(!tip.is_empty(), |d| d.tooltip(crate::ui::tip(tip.clone())))
        .child(
            svg()
                .path(path)
                .size(px(glyph))
                .flex_shrink_0()
                .text_color(rest)
                .group_hover(group, move |s| s.text_color(hot)),
        )
}

/// 弹窗 / 浮层右上角的关闭按钮。
pub fn dialog_close(
    id: impl Into<ElementId>,
    on: impl Fn(&mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    icon_button(
        id,
        IconName::X,
        IconBtn::Lg,
        ssh_term_proto::i18n::t("ui.close"),
    )
    .on_click(move |_, w, cx| on(w, cx))
    .into_any_element()
}

/// 面板 / 岛的标题行：高 36，标题半粗，可选图标与副标题，右侧为 `IconBtn::Md` 操作。
pub fn panel_header(
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
    ic: Option<IconName>,
    actions: Vec<AnyElement>,
) -> Div {
    let th = cur();
    let lead = ic
        .map(|i| icon(i, IC_SM, c(th.overlay1)).into_any_element())
        .into_iter()
        .chain([div()
            .min_w_0()
            .whitespace_nowrap()
            .overflow_hidden()
            .text_ellipsis()
            .text_size(px(fs_body()))
            .line_height(px(lh(fs_body())))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(c(th.text))
            .child(title.into())
            .into_any_element()])
        .chain(subtitle.map(|s| {
            div()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .text_size(px(fs_small()))
                .text_color(c(th.subtext))
                .child(format!("· {s}"))
                .into_any_element()
        }))
        .collect();
    panel_header_with(lead, actions)
}

/// 标题行的通用形态：左侧放任意前导元素（标题、页签 chip），右侧为 `IconBtn::Md` 操作。
pub fn panel_header_with(lead: Vec<AnyElement>, actions: Vec<AnyElement>) -> Div {
    div()
        .w_full()
        .h(px(PANEL_HEAD_H))
        .flex_shrink_0()
        .pl(px(PANEL_PX))
        .pr(px(PANEL_PX - 4.))
        .flex()
        .items_center()
        .gap(px(6.))
        .children(lead)
        .child(div().flex_1())
        .child(div().flex().items_center().gap(px(2.)).children(actions))
}

/// 列表分区标题行：可选展开箭头与计数；返回 Stateful 以便调用方挂点击 / 拖放。
pub fn section_header(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    count: Option<usize>,
    collapsed: Option<bool>,
) -> Stateful<Div> {
    let th = cur();
    div()
        .id(id)
        .h(px(SECTION_H))
        .flex_shrink_0()
        .mx(px(LIST_INSET))
        .px(px(ROW_PX))
        .flex()
        .items_center()
        .gap(px(4.))
        .rounded(px(R_MD))
        .when(collapsed.is_some(), |d| {
            d.cursor_pointer().hover(|s| s.bg(hover_bg()))
        })
        .children(collapsed.map(|c0| {
            icon(
                if c0 {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                },
                IC_XS,
                c(th.overlay1),
            )
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .text_size(px(fs_small()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c(th.subtext))
                .child(label.into()),
        )
        .children(count.map(|n| {
            div()
                .px(px(5.))
                .h(px(16.))
                .rounded_full()
                .bg(hover_bg())
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(fs_caption()))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c(th.subtext))
                .child(n.to_string())
        }))
}

/// 列表 / 树的一行：悬停微淡底、选中平静中性层（无框套框噪音）；`depth` 为树层级，双行行用 `.min_h(row2_h())` 覆盖高度。
pub fn list_row(id: impl Into<ElementId>, depth: usize, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .min_h(px(row_h()))
        .mx(px(LIST_INSET))
        .pl(px(ROW_PX + INDENT * depth as f32))
        .pr(px(4.))
        .rounded(px(R_MD))
        .flex()
        .items_center()
        .gap(px(6.))
        .cursor_pointer()
        .when(selected, |d| d.bg(selected_bg()))
        .when(!selected, |d| {
            d.hover(|s| s.bg(hover_bg()))
                .active(|s| s.bg(selected_bg()))
        })
}

/// 行内单行省略文本：主文本。
pub fn row_title(text: impl Into<SharedString>) -> Div {
    div()
        .min_w_0()
        .whitespace_nowrap()
        .overflow_hidden()
        .text_ellipsis()
        .text_size(px(fs_body()))
        .line_height(px(lh(fs_body())))
        .text_color(c(cur().text))
        .child(text.into())
}

/// 行内单行省略文本：次要信息。
pub fn row_meta(text: impl Into<SharedString>) -> Div {
    div()
        .min_w_0()
        .whitespace_nowrap()
        .overflow_hidden()
        .text_ellipsis()
        .text_size(px(fs_small()))
        .line_height(px(lh(fs_small())))
        .text_color(c(cur().subtext))
        .child(text.into())
}

/// 行尾操作容器：默认隐藏，悬停所在 group 时显示（选中行由调用方再调 `.visible()`），内部放 `IconBtn::Sm`。
pub fn row_actions(group: impl Into<SharedString>) -> Div {
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(2.))
        .invisible()
        .group_hover(group, |s| s.visible())
}

/// Standard button. `kind`: 0 = secondary, 1 = primary, 2 = danger, 3 = ghost, 4 = tinted accent.
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, kind: u8) -> Stateful<Div> {
    button_base(id, label, kind, H_DEFAULT, SP_3, fs_body(), true)
}

/// Same as `button`, but not clickable: no pointer, no press feedback.
pub fn button_disabled(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: u8,
) -> Stateful<Div> {
    button_base(id, label, kind, H_DEFAULT, SP_3, fs_body(), false)
}

/// 紧凑按钮：高 24、左右内边距 8、次要字号；用于行内与表格内操作。
pub fn button_sm(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: u8,
) -> Stateful<Div> {
    button_base(id, label, kind, H_COMPACT, SP_2, fs_small(), true)
}

/// 禁用态紧凑按钮。
pub fn button_sm_disabled(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: u8,
) -> Stateful<Div> {
    button_base(id, label, kind, H_COMPACT, SP_2, fs_small(), false)
}

/// 统一下拉触发按钮：高 28、圆角 6、统一控件边框与悬停态、右置展开/收起箭头。
pub fn select_trigger(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    open: bool,
    placeholder: bool,
) -> Stateful<Div> {
    let th = cur();
    div()
        .id(id)
        .w_full()
        .h(px(H_DEFAULT))
        .px(px(INPUT_PX))
        .rounded(px(R_MD))
        .bg(c(th.surface0))
        .border_1()
        .border_color(if open {
            c(th.accent)
        } else {
            crate::theme::control_border()
        })
        .flex()
        .items_center()
        .justify_between()
        .gap(px(SP_2))
        .cursor_pointer()
        .hover(|s| s.bg(hover_bg()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .text_size(px(fs_body()))
                .text_color(if placeholder {
                    c(th.overlay1)
                } else {
                    c(th.text)
                })
                .child(label.into()),
        )
        .child(icon(
            if open {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            },
            IC_XS,
            c(th.overlay1),
        ))
}

fn button_base(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: u8,
    h: f32,
    pad: f32,
    fs: f32,
    enabled: bool,
) -> Stateful<Div> {
    let th = cur();
    let (bg, fg, border) = match kind {
        1 => (
            c(th.accent),
            crate::theme::on_accent(),
            gpui::white().opacity(if th.appearance == crate::theme::Appearance::Dark {
                0.14
            } else {
                0.0
            }),
        ),
        2 => (
            c(th.error).opacity(0.12),
            c(th.error),
            c(th.error).opacity(0.28),
        ),
        3 => (
            gpui::transparent_black(),
            c(th.subtext),
            gpui::transparent_black(),
        ),
        4 => (
            crate::theme::accent_bg(),
            c(th.accent),
            crate::theme::active_border(),
        ),
        _ => (
            crate::theme::elevated_surface(),
            c(th.text),
            crate::theme::control_border(),
        ),
    };
    let mut btn = div()
        .id(id)
        .h(px(h))
        .px(px(pad))
        .rounded(px(R_SUB))
        .flex()
        .items_center()
        .justify_center()
        .gap_1()
        .bg(bg)
        .text_color(fg)
        .border_1()
        .border_color(border)
        .when(kind == 1, |d| d.shadow(crate::theme::control_shadow()))
        .text_size(px(fs))
        .font_weight(FontWeight::MEDIUM)
        .child(label.into());
    if enabled {
        btn = btn
            .cursor_pointer()
            .hover(move |s| match kind {
                1 => s.opacity(0.92),
                2 => s
                    .bg(c(cur().error).opacity(0.19))
                    .border_color(c(cur().error).opacity(0.45)),
                3 => s.bg(hover_bg()).text_color(c(cur().text)),
                4 => s
                    .bg(c(cur().accent).opacity(0.22))
                    .border_color(c(cur().accent).opacity(0.50)),
                _ => s
                    .bg(hover_bg())
                    .border_color(crate::theme::control_border()),
            })
            .active(move |s| match kind {
                1 => s.opacity(0.82),
                2 => s.bg(c(cur().error).opacity(0.26)),
                3 => s.bg(selected_bg()),
                4 => s.bg(c(cur().accent).opacity(0.28)),
                _ => s.bg(selected_bg()),
            });
    } else {
        btn = btn.opacity(0.42).cursor_default();
    }
    btn
}

/// 筛选 chip：高 24 的极简胶囊；未选淡底 + 1px 发丝线，选中淡强调底 + 强调色文字。
pub fn chip(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    let th = cur();
    div()
        .id(id)
        .h(px(H_COMPACT))
        .px(px(9.))
        .rounded_full()
        .border_1()
        .border_color(if on {
            crate::theme::active_border()
        } else {
            divider()
        })
        .flex()
        .items_center()
        .flex_shrink_0()
        .whitespace_nowrap()
        .cursor_pointer()
        .text_size(px(fs_small()))
        .bg(if on {
            crate::theme::accent_bg()
        } else {
            crate::theme::sub_bg()
        })
        .text_color(if on { c(th.accent) } else { c(th.subtext) })
        .when(on, |d| d.font_weight(FontWeight::MEDIUM))
        .hover(move |s| {
            s.bg(if on {
                c(cur().accent).opacity(0.18)
            } else {
                hover_bg()
            })
            .text_color(if on { c(cur().accent) } else { c(cur().text) })
        })
        .child(label.into())
}

/// Segmented choice control. Returns the row; each option gets an id `(base, index)`.
pub fn segmented(
    base: &'static str,
    options: &[(String, String)],
    selected: &str,
    on: impl Fn(String, &mut gpui::Window, &mut gpui::App) + 'static + Clone,
) -> impl IntoElement {
    segmented_with(base, options, selected, false, false, on)
}

/// Segmented choice control that supports a disabled (non-interactive) state.
pub fn segmented_disabled(
    base: &'static str,
    options: &[(String, String)],
    selected: &str,
    disabled: bool,
    on: impl Fn(String, &mut gpui::Window, &mut gpui::App) + 'static + Clone,
) -> impl IntoElement {
    segmented_with(base, options, selected, false, disabled, on)
}

/// 占满容器宽度的分段控件：各选项等分、文字居中（卡片内的二选一筛选）。
pub fn segmented_fill(
    base: &'static str,
    options: &[(String, String)],
    selected: &str,
    on: impl Fn(String, &mut gpui::Window, &mut gpui::App) + 'static + Clone,
) -> impl IntoElement {
    segmented_with(base, options, selected, true, false, on)
}

fn segmented_with(
    base: &'static str,
    options: &[(String, String)],
    selected: &str,
    fill: bool,
    disabled: bool,
    on: impl Fn(String, &mut gpui::Window, &mut gpui::App) + 'static + Clone,
) -> impl IntoElement {
    let th = cur();
    let mut row = div()
        .when(fill, |d| d.w_full())
        .when(!fill, |d| d.max_w_full().flex_wrap())
        .when(disabled, |d| d.opacity(0.55))
        .flex()
        .items_center()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(R_MD))
        .bg(crate::theme::sub_bg())
        .border_1()
        .border_color(divider());
    for (i, (val, label)) in options.iter().enumerate() {
        let active = val == selected;
        let v = val.clone();
        let on = on.clone();
        row = row.child(
            div()
                .id((base, i))
                .h(px(H_COMPACT))
                .px(px(10.))
                .rounded(px(R_SM))
                .border_1()
                .border_color(if active {
                    crate::theme::control_border()
                } else {
                    gpui::transparent_black()
                })
                .flex()
                .items_center()
                .whitespace_nowrap()
                .when(!disabled, |d| d.cursor_pointer())
                .when(disabled, |d| d.cursor_default())
                .text_size(px(fs_small()))
                .when(fill, |d| d.flex_1().justify_center())
                .when(active, |d| {
                    d.bg(crate::theme::elevated_surface())
                        .shadow(crate::theme::control_shadow())
                        .font_weight(FontWeight::MEDIUM)
                })
                .text_color(if active { c(th.text) } else { c(th.subtext) })
                .when(!disabled, |d| {
                    d.hover(|s| s.text_color(c(cur().text)))
                        .on_click(move |_, w, cx| on(v.clone(), w, cx))
                })
                .child(label.clone()),
        );
    }
    row
}

/// Grid of selectable cards for multi-item option lists (e.g. UI themes & terminal color schemes).
/// Spans the available row width and wraps cleanly into 2–3 symmetrical columns without truncating names.
/// `swatch(value)` may return (bg, surface, text, accent) to draw a small theme thumbnail.
pub fn choice_grid(
    base: &'static str,
    options: &[(String, String)],
    selected: &str,
    swatch: impl Fn(&str) -> Option<[u32; 4]>,
    on: impl Fn(String, &mut gpui::Window, &mut gpui::App) + 'static + Clone,
) -> impl IntoElement {
    let th = cur();
    let mut grid = div()
        .w_full()
        .flex()
        .flex_wrap()
        .gap(px(8.));
    for (i, (val, label)) in options.iter().enumerate() {
        let active = val == selected;
        let v = val.clone();
        let on = on.clone();
        // 36×24 thumbnail: window bg, a sidebar strip, a text line and an accent dot
        // ("system" gets a crisp split Light/Dark thumbnail so all grid cards align identically)
        let thumb = if let Some([bg, surf, text, acc]) = swatch(val) {
            Some(
                div()
                    .w(px(36.))
                    .h(px(24.))
                    .flex_shrink_0()
                    .rounded(px(R_SM))
                    .overflow_hidden()
                    .border_1()
                    .border_color(divider())
                    .bg(c(bg))
                    .flex()
                    .child(div().w(px(10.)).h_full().bg(c(surf)))
                    .child(
                        div()
                            .flex_1()
                            .p(px(3.))
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(div().h(px(2.)).w(px(15.)).rounded_full().bg(c(text).opacity(0.8)))
                            .child(div().size(px(5.)).rounded_full().bg(c(acc))),
                    ),
            )
        } else if val == "system" {
            Some(
                div()
                    .w(px(36.))
                    .h(px(24.))
                    .flex_shrink_0()
                    .rounded(px(R_SM))
                    .overflow_hidden()
                    .border_1()
                    .border_color(divider())
                    .flex()
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .bg(c(0xffffff))
                            .p(px(3.))
                            .flex()
                            .flex_col()
                            .justify_between()
                            .child(div().h(px(2.)).w(px(10.)).rounded_full().bg(c(0x16181d).opacity(0.75)))
                            .child(div().size(px(4.5)).rounded_full().bg(c(0x007aff))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .bg(c(0x1a1c20))
                            .p(px(3.))
                            .flex()
                            .flex_col()
                            .justify_between()
                            .child(div().h(px(2.)).w(px(10.)).rounded_full().bg(c(0xf2f4f7).opacity(0.8)))
                            .child(div().size(px(4.5)).rounded_full().bg(c(0x0a84ff))),
                    ),
            )
        } else {
            None
        };
        grid = grid.child(
            div()
                .id((base, i))
                .flex_basis(px(200.))
                .flex_grow(1.)
                .min_w(px(180.))
                .h(px(40.))
                .px(px(10.))
                .rounded(px(R_MD))
                .flex()
                .items_center()
                .gap(px(8.))
                .cursor_pointer()
                .border_1()
                .border_color(if active { c(th.accent) } else { divider() })
                .bg(if active {
                    selected_bg()
                } else {
                    gpui::transparent_black()
                })
                .hover(|s| s.bg(hover_bg()))
                .active(|s| s.bg(selected_bg()))
                .on_click(move |_, w, cx| on(v.clone(), w, cx))
                .children(thumb)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_size(px(fs_small()))
                        .text_color(if active { c(th.text) } else { c(th.subtext) })
                        .when(active, |d| d.font_weight(FontWeight::MEDIUM))
                        .child(label.clone()),
                )
                .when(active, |d| {
                    d.child(icon(IconName::Check, IC_SM, c(th.accent)))
                }),
        );
    }
    grid
}

/// Small pill tag.
pub fn tag(label: impl Into<SharedString>, color: Hsla) -> impl IntoElement {
    div()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(R_SM))
        .bg(color.opacity(0.16))
        .text_color(color)
        .text_size(px(fs_caption()))
        .font_weight(FontWeight::MEDIUM)
        .child(label.into())
}

/// Keyboard shortcut chip (Linear/Raycast keycap style), e.g. "cmd-shift-p" -> ⌘ ⇧ P.
pub fn kbd(binding: &str) -> AnyElement {
    let th = cur();
    let mac = cfg!(target_os = "macos");
    let mut row = div().flex().items_center().gap(px(3.));
    for part in binding.split('-').filter(|p| !p.is_empty()) {
        let label = match part {
            "ctrl" => if mac { "⌃" } else { "Ctrl" }.to_string(),
            "shift" => if mac { "⇧" } else { "Shift" }.to_string(),
            "alt" => if mac { "⌥" } else { "Alt" }.to_string(),
            "cmd" | "super" => "⌘".into(),
            "comma" | "," => ",".into(),
            "tab" => if mac { "⇥" } else { "Tab" }.to_string(),
            "enter" | "return" => "↵".into(),
            "escape" | "esc" => "Esc".into(),
            "up" => "↑".into(),
            "down" => "↓".into(),
            "left" => "←".into(),
            "right" => "→".into(),
            p => p.to_uppercase(),
        };
        row = row.child(
            div()
                .min_w(px(17.))
                .px(px(4.))
                .h(px(17.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(R_SM))
                .bg(crate::theme::sub_bg())
                .border_1()
                .border_color(divider())
                .text_size(px(fs_caption()))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c(th.subtext))
                .child(label),
        );
    }
    row.into_any_element()
}

/// 内容岛 / 面板顶部工具栏：高 36、底部发丝线、无底色。
pub fn toolbar() -> Div {
    div()
        .w_full()
        .h(px(TOOLBAR_H))
        .flex_shrink_0()
        .px(px(SP_2))
        .gap(px(SP_1))
        .flex()
        .items_center()
        .border_b_1()
        .border_color(divider())
}

/// 表头行：高 28、次要字号半粗、微弱底色、底部发丝线。
pub fn table_header() -> Div {
    div()
        .w_full()
        .h(px(TABLE_HEAD_H))
        .flex_shrink_0()
        .flex()
        .items_center()
        .text_size(px(fs_small()))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c(cur().subtext))
        .bg(crate::theme::sub_bg())
        .border_b_1()
        .border_color(divider())
}

/// 空状态：垂直居中的微抬升图标徽章 + 清晰标题 + 说明 + 按钮；`horizontal` 为真时按钮横排（宽区域），否则纵向全宽（窄面板）。
pub fn empty_state(
    ic: IconName,
    title: impl Into<SharedString>,
    desc: Option<SharedString>,
    actions: Vec<AnyElement>,
    horizontal: bool,
) -> Div {
    let th = cur();
    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .px(px(PANEL_PX))
        .py(px(SP_6))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(SP_2))
        .child(
            div()
                .size(px(42.))
                .rounded(px(R_LG))
                .bg(crate::theme::sub_bg())
                .border_1()
                .border_color(divider())
                .flex()
                .items_center()
                .justify_center()
                .mb(px(SP_1))
                .child(icon(ic, IC_LG + 2., c(th.overlay1))),
        )
        .child(
            div()
                .text_size(px(fs_body() + 1.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c(th.text))
                .text_center()
                .child(title.into()),
        )
        .children(desc.map(|d| {
            div()
                .max_w(px(300.))
                .text_size(px(fs_small()))
                .line_height(px(lh(fs_small()) + 2.))
                .text_color(c(th.subtext))
                .text_center()
                .child(d)
        }))
        .when(!actions.is_empty(), |d| {
            d.child(
                div()
                    .mt(px(SP_2))
                    .flex()
                    .gap(px(SP_2))
                    .when(horizontal, |r| r.items_center())
                    .when(!horizontal, |r| r.flex_col().w_full().max_w(px(260.)))
                    .children(actions),
            )
        })
}

/// 通用定高虚拟化列表（封装 `gpui::uniform_list` + 滚动句柄），适用于数千条会话历史、命令面板或目录项。
pub fn virtual_list<R: IntoElement>(
    id: impl Into<ElementId>,
    item_count: usize,
    handle: &gpui::UniformListScrollHandle,
    render: impl 'static + Fn(std::ops::Range<usize>, &mut gpui::Window, &mut gpui::App) -> Vec<R>,
) -> gpui::UniformList {
    gpui::uniform_list(id, item_count, render)
        .flex_1()
        .min_h_0()
        .w_full()
        .track_scroll(handle)
}

/// 骨架占位行：首次扫描或异步加载时带柔和呼吸占位，避免突兀纯文字切换。
#[allow(dead_code)]
pub fn skeleton_rows(n: usize) -> Div {
    use gpui::AnimationExt as _;
    let mut col = div().flex().flex_col().gap(px(SP_1)).py(px(SP_2));
    for i in 0..n {
        let w = match i % 3 {
            0 => 0.72,
            1 => 0.56,
            _ => 0.64,
        };
        let row = div()
            .h(px(row_h()))
            .mx(px(LIST_INSET))
            .px(px(ROW_PX))
            .rounded(px(R_MD))
            .flex()
            .items_center()
            .gap(px(SP_2))
            .child(div().size(px(IC_MD)).rounded(px(R_SM)).bg(hover_bg()))
            .child(
                div()
                    .h(px(10.))
                    .w(gpui::relative(w))
                    .rounded(px(R_SM))
                    .bg(hover_bg()),
            );
        if crate::motion::reduced() {
            col = col.child(row);
        } else {
            col = col.child(row.with_animation(
                ("skel-row", i),
                gpui::Animation::new(crate::motion::ms(crate::motion::BREATHE_MS))
                    .repeat()
                    .with_max_fps(30.0)
                    .with_easing(gpui::pulsating_between(0.45, 0.95)),
                |d, t| d.opacity(t),
            ));
        }
    }
    col
}

/// 行内提示条的类别。
#[derive(Clone, Copy, PartialEq)]
pub enum Notice {
    Info,
    Warn,
    Error,
}

/// 行内提示条：淡底色块 + 语义细边框 + 语义图标与文字，用于提示、警告与错误。
pub fn notice(kind: Notice, text: impl Into<SharedString>) -> Div {
    let th = cur();
    let (ic, col) = match kind {
        Notice::Info => (IconName::Info, c(th.info)),
        Notice::Warn => (IconName::TriangleAlert, c(th.warning)),
        Notice::Error => (IconName::CircleAlert, c(th.error)),
    };
    div()
        .mx(px(LIST_INSET))
        .px(px(ROW_PX))
        .py(px(6.))
        .rounded(px(R_MD))
        .bg(col.opacity(0.09))
        .border_1()
        .border_color(col.opacity(0.24))
        .flex()
        .items_center()
        .gap(px(6.))
        .text_color(col)
        .text_size(px(fs_small()))
        .child(icon(ic, IC_XS, col))
        .child(div().flex_1().min_w_0().child(text.into()))
}

/// 次要说明文字：`fs_small` + `subtext`。
pub fn small(s: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(fs_small()))
        .text_color(c(cur().subtext))
        .child(s.into())
}

/// 等宽文字（命令、SQL、键值）：`mono_family` + `fs_mono` + `text`。
pub fn mono(s: impl Into<SharedString>) -> Div {
    div()
        .font_family(mono_family())
        .text_size(px(fs_mono()))
        .text_color(c(cur().text))
        .child(s.into())
}

/// 弹窗头部：高 48，可选图标（颜色由 `ic_color` 指定：默认 `accent`，确认类 `warning`，删除类 `error`）、标题 + 副标题、右侧关闭按钮（`dialog_close`）。
pub fn dialog_header(
    ic: Option<IconName>,
    ic_color: gpui::Hsla,
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
    close: Option<AnyElement>,
) -> Div {
    let th = cur();
    div()
        .w_full()
        .h(px(DIALOG_HEAD_H))
        .flex_shrink_0()
        .px(px(SP_5))
        .flex()
        .items_center()
        .gap(px(SP_2))
        .border_b_1()
        .border_color(divider())
        .children(ic.map(|i| icon(i, IC_MD, ic_color)))
        .child(
            div()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .text_size(px(fs_title()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c(th.text))
                .child(title.into()),
        )
        .children(subtitle.map(|s| {
            div()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .text_size(px(fs_small()))
                .text_color(c(th.subtext))
                .child(s)
        }))
        .child(div().flex_1())
        .children(close)
}

/// 弹窗主体容器：视口受限时纵向收缩并滚动，保证底栏按钮始终完整可见。
pub fn dialog_body(id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
        .p(px(SP_5))
        .flex()
        .flex_col()
        .gap(px(SP_3))
}

/// 弹窗底栏：轻柔和托底色 + 顶部极浅发丝线；按钮右对齐，危险按钮（如有）靠左。
pub fn dialog_footer(danger: Option<AnyElement>, children: Vec<AnyElement>) -> Div {
    div()
        .w_full()
        .flex_shrink_0()
        .px(px(SP_5))
        .py(px(SP_3))
        .bg(crate::theme::sub_bg())
        .flex()
        .items_center()
        .gap(px(SP_2))
        .border_t_1()
        .border_color(divider())
        .children(danger)
        .child(div().flex_1())
        .children(children)
}

/// Modal backdrop + centered card.
pub fn modal(card: impl IntoElement + 'static) -> Div {
    // occlude: the backdrop swallows mouse/scroll events so the terminal below stays inert.
    // Clamp the viewport percentage on the direct flex child of the full-size backdrop; putting
    // relative(0.95/0.92) on `card` itself causes `pop_in`'s auto-sized wrapper to clamp `card`
    // against its own natural dimensions and clip the footer.
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .bg(crate::theme::modal_scrim_bg())
        .p(px(SP_4))
        .child(
            div()
                .max_w(gpui::relative(0.95))
                .max_h(gpui::relative(0.92))
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .child(crate::chrome::pop_in("modal-pop", card)),
        )
}

/// 弹出面（菜单、命令面板）：圆角 12、1px 锐利轮廓边框、柔和分层阴影。
pub fn popover() -> Div {
    div()
        .max_w(px(POPOVER_MAX_W))
        .rounded(px(R_XL))
        .bg(crate::theme::overlay_card_bg(1.0))
        .border_1()
        .border_color(crate::theme::overlay_border())
        .shadow(crate::chrome::soft_shadow(true))
}

/// 居中模态卡片：16px 同心大圆角、微高光外缘与多层悬浮阴影（Apple / Linear 弹窗规范）。
pub fn card(w: f32) -> Div {
    div()
        .w(px(w))
        .max_w_full()
        .max_h_full()
        .min_w_0()
        .min_h_0()
        .occlude()
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .rounded(px(R_MODAL))
        .bg(crate::theme::overlay_card_bg(1.0))
        .border_1()
        .border_color(crate::theme::overlay_border())
        .shadow(crate::chrome::modal_shadow())
        .flex()
        .flex_col()
        .overflow_hidden()
}

/// Finder tag dots (PRD 5.23), overlapping slightly like Finder's list view.
/// Single Finder-style tag dot (the first tag of a host / group), or nothing.
pub fn tag_dot(tag: Option<&String>) -> Option<AnyElement> {
    tag.map(|t| {
        div()
            .size(px(8.))
            .flex_shrink_0()
            .rounded_full()
            .bg(c(crate::config::get().tags.rgb(t)))
            .into_any_element()
    })
}

/// Row of the seven color tags; selected ones get a check. `names`: (color, display name).
pub fn tag_picker(
    base: &'static str,
    selected: &[String],
    names: &[(String, String)],
    on: impl Fn(String, &mut gpui::Window, &mut gpui::App) + 'static + Clone,
) -> AnyElement {
    let mut row = div().flex().flex_wrap().items_center().gap(px(6.));
    for (i, (color, name)) in names.iter().enumerate() {
        let on = on.clone();
        let col = color.clone();
        let sel = selected.iter().any(|t| t == color);
        let tip = name.clone();
        row = row.child(
            div()
                .id((base, i))
                .size(px(18.))
                .rounded_full()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .bg(c(crate::config::get().tags.rgb(color)))
                .border_2()
                .border_color(if sel {
                    c(cur().text).opacity(0.55)
                } else {
                    gpui::transparent_black()
                })
                .hover(|d| d.opacity(0.85))
                .tooltip(crate::ui::tip(tip.clone()))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, w, cx| on(col.clone(), w, cx))
                .when(sel, |d| {
                    d.child(icon(IconName::Check, IC_XS, gpui::white()))
                }),
        );
    }
    row.into_any_element()
}

/// 单选色板（更换图标等共用）：`colors` 为 (id, 颜色, 提示)，选中项描边加对勾；`selected` 为 `None` 时都不选中（默认态）。
pub fn swatch_row(
    base: &'static str,
    colors: &[(String, Hsla, String)],
    selected: Option<&str>,
    on: impl Fn(String, &mut gpui::Window, &mut gpui::App) + 'static + Clone,
) -> AnyElement {
    let mut row = div().flex().flex_wrap().items_center().gap(px(SP_2));
    for (i, (id, col, tip)) in colors.iter().enumerate() {
        let (on, idc, tip) = (on.clone(), id.clone(), tip.clone());
        let sel = selected == Some(id.as_str());
        row = row.child(
            div()
                .id((base, i))
                .size(px(SWATCH))
                .rounded_full()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .bg(*col)
                .border_2()
                .border_color(if sel {
                    c(cur().text).opacity(0.55)
                } else {
                    gpui::transparent_black()
                })
                .hover(|d| d.opacity(0.85))
                .tooltip(crate::ui::tip(tip.clone()))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, w, cx| on(idc.clone(), w, cx))
                .when(sel, |d| {
                    d.child(icon(IconName::Check, IC_XS, gpui::white()))
                }),
        );
    }
    row.into_any_element()
}

/// 色板圆点直径。
pub const SWATCH: f32 = 22.;
/// 图标网格单元边长。
pub const ICON_CELL: f32 = 40.;

/// 单选图标网格（更换图标等共用）：`cells` 为 (id, 图标元素, 提示)，每行 `cols` 个；选中项用 `selected_bg()` 加强调色描边。
pub fn icon_grid(
    base: &'static str,
    cells: Vec<(String, AnyElement, String)>,
    selected: Option<&str>,
    cols: usize,
    on: impl Fn(String, &mut gpui::Window, &mut gpui::App) + 'static + Clone,
) -> AnyElement {
    let mut grid = div().flex().flex_col().gap(px(SP_1));
    let mut it = cells.into_iter().enumerate().peekable();
    while it.peek().is_some() {
        let mut row = div().flex().gap(px(SP_1));
        for (i, (id, el, tip)) in it.by_ref().take(cols.max(1)) {
            let (on, idc) = (on.clone(), id.clone());
            let sel = selected == Some(id.as_str());
            row = row.child(
                div()
                    .id((base, i))
                    .size(px(ICON_CELL))
                    .flex_shrink_0()
                    .rounded(px(R_MD))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_1()
                    .border_color(if sel {
                        c(cur().accent)
                    } else {
                        gpui::transparent_black()
                    })
                    .when(sel, |d| d.bg(selected_bg()))
                    .when(!sel, |d| d.hover(|d| d.bg(hover_bg())))
                    .tooltip(crate::ui::tip(tip.clone()))
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, w, cx| on(idc.clone(), w, cx))
                    .child(el),
            );
        }
        grid = grid.child(row);
    }
    grid.into_any_element()
}

// ---- 文字与图标的垂直对齐 / 面包屑 ----
// 根因：GPUI 把字体「ascent + descent」整体居中放进 line_height 盒（baseline = (lh - asc - desc)/2 + asc）。
// Segoe UI / 微软雅黑 / PingFang 等字体 ascent 远大于 descent，盒子中心比小写字母的视觉中心（约 (cap_height + x_height)/4）
// 高出 0.1em 以上，所以文字与盒子居中的图标并排时整体偏低约 1～2px。这里按真实字体度量算出偏移，文字上提同样的量。
static TEXT_LIFT: std::sync::Mutex<Vec<(u32, String, f32)>> = std::sync::Mutex::new(Vec::new());

/// 在渲染入口（拿得到 Window 的地方）为 `fs` 号字量一次文字下沉量并缓存；之后 `text_lift(fs)` 可在任何地方读取。
pub fn prime_text_lift(window: &gpui::Window, fs: f32) {
    let fam = crate::theme::ui_font();
    let key = fs.to_bits();
    if TEXT_LIFT
        .lock()
        .unwrap()
        .iter()
        .any(|(k, f, _)| *k == key && f.as_str() == fam.as_ref())
    {
        return;
    }
    let ts = window.text_system();
    let font = gpui::font(fam.clone());
    let fid = ts.resolve_font(&font);
    let size = px(fs);
    let run = gpui::TextRun {
        len: 2,
        font,
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = ts.layout_line("Hx", size, &[run], None);
    let (asc, desc) = (f32::from(line.ascent), f32::from(line.descent).abs());
    let (cap, xh) = (
        f32::from(ts.cap_height(fid, size)),
        f32::from(ts.x_height(fid, size)),
    );
    let ink_center = if cap > 0. && xh > 0. {
        (cap + xh) / 4.
    } else {
        fs * 0.3
    };
    let lift = (((asc - desc) / 2. - ink_center).max(0.) * 2.).round() / 2.;
    let lift = if lift.is_finite() {
        lift.min(fs * 0.3)
    } else {
        fs * 0.1
    };
    TEXT_LIFT.lock().unwrap().push((key, fam.to_string(), lift));
}

/// 字号 `fs` 的文字在 `line_height` 盒里相对盒子中心的视觉下沉量（px）；未量过时按 0.1em 估算。
pub fn text_lift(fs: f32) -> f32 {
    let fam = crate::theme::ui_font();
    let key = fs.to_bits();
    TEXT_LIFT
        .lock()
        .unwrap()
        .iter()
        .find(|(k, f, _)| *k == key && f.as_str() == fam.as_ref())
        .map(|e| e.2)
        .unwrap_or_else(|| (fs * 0.1 * 2.).round() / 2.)
}

/// 单行文字：行高显式给定并按真实字体度量上提，使字形视觉中心与同行居中的图标重合。
pub fn aligned_text(fs: f32, text: impl Into<SharedString>) -> Div {
    let line = px(lh(fs));
    div()
        .h(line)
        .flex_shrink_0()
        .whitespace_nowrap()
        .relative()
        .top(px(-text_lift(fs)))
        .text_size(px(fs))
        .line_height(line)
        .child(text.into())
}

/// 面包屑一段：固定高 `H_COMPACT`，可选前置图标（`IC_XS`）+ 可选文字，同一行居中；`here` = 当前（最后）一段。
/// 路径栏（终端底部）与 SFTP 路径栏共用。
pub fn crumb(
    id: impl Into<ElementId>,
    lead: Option<IconName>,
    label: Option<SharedString>,
    here: bool,
) -> Stateful<Div> {
    let th = cur();
    div()
        .id(id)
        .h(px(H_COMPACT))
        .px_1()
        .flex_shrink_0()
        .rounded(px(R_SM))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(SP_1))
        .cursor_pointer()
        .hover(|d| d.bg(hover_bg()))
        .children(lead.map(|ic| {
            div()
                .size(px(IC_XS))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(icon(ic, IC_XS, c(th.overlay1)))
        }))
        .children(label.map(|l| {
            aligned_text(fs_small(), l)
                .text_color(if here { c(th.text) } else { c(th.subtext) })
                .when(here, |d| d.font_weight(FontWeight::MEDIUM))
        }))
}

/// 面包屑分隔箭头：与 `crumb` 同高的居中盒，段与段之间不再另加间距。
pub fn crumb_sep() -> Div {
    div()
        .h(px(H_COMPACT))
        .w(px(IC_XS + 2.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(icon(IconName::ChevronRight, IC_XS, c(cur().overlay0)))
}

/// 图标选择器作用的对象类别：文件夹（分组 / 位置）或主机。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconKind {
    Folder,
    Host,
}

/// 完整图标选择器（右键「更换图标」与各编辑对话框共用）：预览（可带名称与右侧操作）+ 色板 + 图标网格。
/// `icon` / `color` 是当前保存值（`None` = 默认）；点选色板或图标时回调传入 id。
pub fn icon_picker(
    kind: IconKind,
    icon: Option<&str>,
    color: Option<&str>,
    name: Option<String>,
    action: Option<AnyElement>,
    on_color: impl Fn(String, &mut gpui::Window, &mut gpui::App) + 'static + Clone,
    on_glyph: impl Fn(String, &mut gpui::Window, &mut gpui::App) + 'static + Clone,
) -> Div {
    use ssh_term_proto::{i18n::t, iconset};
    let th = cur();
    let host = kind == IconKind::Host;
    let (icon_o, color_o) = (icon.map(str::to_string), color.map(str::to_string));
    let cur_icon = iconset::pick(
        &icon_o,
        if host {
            iconset::is_host_icon
        } else {
            iconset::is_folder_glyph
        },
    );
    let cur_color = iconset::pick(&color_o, iconset::is_color);
    let preview = if host {
        crate::file_icon::host_icon(IC_XL, cur_icon, cur_color)
    } else {
        crate::file_icon::folder_icon_styled(IC_XL, false, cur_color, cur_icon)
    };
    let swatches: Vec<(String, Hsla, String)> = iconset::COLORS
        .iter()
        .map(|id| {
            (
                id.to_string(),
                crate::theme::folder_tone(Some(id)).0 .0,
                t(&format!("icon.color.{id}")).to_string(),
            )
        })
        .collect();
    let cells: Vec<(String, AnyElement, String)> = if host {
        iconset::HOST_ICONS
            .iter()
            .map(|id| {
                (
                    id.to_string(),
                    crate::file_icon::host_icon(IC_XL, Some(id), cur_color),
                    t(&format!("icon.host.{id}")).to_string(),
                )
            })
            .collect()
    } else {
        iconset::FOLDER_GLYPHS
            .iter()
            .map(|id| {
                (
                    id.to_string(),
                    crate::file_icon::folder_icon_styled(IC_XL, false, cur_color, Some(id)),
                    t(&format!("icon.glyph.{id}")).to_string(),
                )
            })
            .collect()
    };
    let label = |k: &'static str| {
        div()
            .text_size(px(fs_small()))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(c(th.subtext))
            .child(t(k))
    };
    div()
        .flex()
        .flex_col()
        .gap(px(SP_3))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(SP_3))
                .child(
                    div()
                        .size(px(ICON_CELL + 8.))
                        .flex_shrink_0()
                        .rounded(px(R_MD))
                        .bg(crate::theme::sub_bg())
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(preview),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(fs_body()))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c(th.text))
                        .children(name),
                )
                .children(action),
        )
        .child(label(if host { "icon.accent" } else { "icon.color" }))
        .child(swatch_row(
            "icon-color",
            &swatches,
            if host {
                cur_color
            } else {
                Some(cur_color.unwrap_or(iconset::COLORS[0]))
            },
            on_color,
        ))
        .child(label("icon.icon"))
        .child(icon_grid(
            "icon-glyph",
            cells,
            Some(cur_icon.unwrap_or(if host {
                iconset::HOST_ICONS[0]
            } else {
                iconset::FOLDER_GLYPHS[0]
            })),
            6,
            on_glyph,
        ))
}

/// Multi-select tag chips (dot + name), wrapping onto more lines; selected chips are highlighted.
pub fn tag_chips(
    base: &'static str,
    selected: &[String],
    names: &[(String, String)],
    on: impl Fn(String, &mut gpui::Window, &mut gpui::App) + 'static + Clone,
) -> AnyElement {
    let th = cur();
    let mut row = div().w_full().flex().flex_wrap().gap(px(6.));
    for (i, (id, name)) in names.iter().enumerate() {
        let on = on.clone();
        let idc = id.clone();
        let sel = selected.iter().any(|t| t == id);
        let col = c(crate::config::get().tags.rgb(id));
        row = row.child(
            div()
                .id((base, i))
                .h(px(24.))
                .px(px(9.))
                .rounded_full()
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .border_1()
                .border_color(if sel { col } else { c(th.surface1) })
                .bg(if sel {
                    col.opacity(0.16)
                } else {
                    gpui::transparent_black()
                })
                .hover(|d| d.bg(hover_bg()))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, w, cx| on(idc.clone(), w, cx))
                .child(div().size(px(8.)).flex_shrink_0().rounded_full().bg(col))
                .child(
                    div()
                        .text_size(px(fs_small()))
                        .whitespace_nowrap()
                        .text_color(c(th.text))
                        .child(name.clone()),
                )
                .when(sel, |d| d.child(icon(IconName::Check, IC_XS, col))),
        );
    }
    row.into_any_element()
}

/// Menu row (context menus, popover menus): icon + label, 28px; hover = keyboard-highlight color, danger items red.
pub fn menu_item(
    id: impl Into<ElementId>,
    ic: Option<IconName>,
    label: impl Into<SharedString>,
    enabled: bool,
    danger: bool,
) -> Stateful<Div> {
    let th = cur();
    let id: ElementId = id.into();
    let group = SharedString::from(format!("mi-{id}"));
    let col = if !enabled {
        c(th.overlay0)
    } else if danger {
        c(th.error)
    } else {
        c(th.text)
    };
    // 28px row, 16px icon + 8px gap, body label; hover: menu_sel_bg + normal text and icon (danger: danger_bg + error)
    div()
        .id(id)
        .group(group.clone())
        .h(px(H_DEFAULT))
        .min_w(px(200.))
        .px(px(10.))
        .rounded(px(R_MD))
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(fs_body()))
        .text_color(col)
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(move |d| {
                    if danger {
                        d.bg(crate::theme::danger_bg())
                    } else {
                        d.bg(menu_sel_bg())
                    }
                })
                .active(|d| d.opacity(0.85))
        })
        .child(match ic {
            Some(i) => svg()
                .path(i.path())
                .size(px(IC_MD))
                .flex_shrink_0()
                .text_color(if danger { c(th.error) } else { c(th.overlay1) })
                .group_hover(group, move |s| {
                    s.text_color(if danger || !enabled {
                        col
                    } else {
                        c(cur().text)
                    })
                })
                .into_any_element(),
            None => div().w(px(IC_MD)).into_any_element(),
        })
        .child(div().flex_1().whitespace_nowrap().child(label.into()))
}

pub fn menu_sep() -> Div {
    div().mx(px(8.)).my(px(4.)).h(px(1.)).bg(divider())
}

/// 菜单内的分组小标题：次要字号半粗、不大写。
pub fn menu_label(text: impl Into<SharedString>) -> Div {
    div()
        .h(px(H_COMPACT))
        .px(px(10.))
        .flex()
        .items_center()
        .text_size(px(fs_small()))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c(cur().subtext))
        .child(text.into())
}

/// 长路径、主机名等无空格片段做中间省略，避免撑破浮层。
pub fn mid_ellipsis_tokens(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            line.split(' ')
                .map(|w| {
                    let n = w.chars().count();
                    if n <= TIP_TOKEN_MAX {
                        return w.to_string();
                    }
                    let keep = (TIP_TOKEN_MAX - 1) / 2;
                    let head: String = w.chars().take(keep).collect();
                    let tail: String = w.chars().skip(n - keep).collect();
                    format!("{head}…{tail}")
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 统一悬浮提示：限宽 TIP_MAX_W、自动换行，长片段中间省略。业务代码一律用它，不直接用 Tooltip::new。
pub fn tip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView + 'static {
    let raw: SharedString = text.into();
    move |w, cx| {
        // Compute mid-ellipsis only when the tooltip actually opens instead of on every list row render.
        let text: SharedString = mid_ellipsis_tokens(&raw).into();
        gpui_component::tooltip::Tooltip::element(move |_, _| {
            div()
                .max_w(px(TIP_MAX_W))
                .min_w_0()
                .whitespace_normal()
                .child(text.clone())
        })
        .max_w(px(TIP_MAX_W + 2. * SP_3))
        .build(w, cx)
    }
}

/// Break a long path or string across `/`, `\`, or space boundaries without dropping characters.
pub fn wrap_path_for_tooltip(text: &str, max_cols: usize) -> String {
    text.split('\n')
        .map(|line| {
            if line.chars().count() <= max_cols || max_cols == 0 {
                return line.to_string();
            }
            let mut out = String::new();
            let mut cur = String::new();
            let mut cur_len = 0usize;
            for seg in line.split_inclusive(['/', '\\', ' ']) {
                let seg_len = seg.chars().count();
                if cur_len > 0 && cur_len + seg_len > max_cols {
                    out.push_str(cur.trim_end_matches(' '));
                    out.push('\n');
                    cur.clear();
                    cur_len = 0;
                }
                cur.push_str(seg);
                cur_len += seg_len;
            }
            out.push_str(&cur);
            out
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Full-text tooltip for paths: wraps cleanly at separators instead of mid-ellipsizing.
pub fn tip_full(
    text: impl Into<SharedString>,
) -> impl Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView + 'static {
    let raw: SharedString = text.into();
    move |w, cx| {
        let text: SharedString = wrap_path_for_tooltip(&raw, 48).into();
        gpui_component::tooltip::Tooltip::element(move |_, _| {
            div()
                .max_w(px(TIP_MAX_W))
                .min_w_0()
                .whitespace_normal()
                .child(text.clone())
        })
        .max_w(px(TIP_MAX_W + 2. * SP_3))
        .build(w, cx)
    }
}

/// 角落提示卡片宽度：min(TOAST_MAX_W, 窗口宽 - 2*EDGE_MARGIN - 右偏移)。
pub fn corner_w(window: &gpui::Window, right: f32) -> f32 {
    let ww = f32::from(window.viewport_size().width);
    TOAST_MAX_W.min((ww - 2. * EDGE_MARGIN - right).max(160.))
}

/// 右下角浮层卡片（toast、更新提示）的统一外壳：限宽、可换行、不越出窗口。
pub fn corner_card(window: &gpui::Window, bottom: f32, right: f32) -> Div {
    div()
        .absolute()
        .bottom(px(bottom))
        .right(px(right))
        .max_w(px(corner_w(window, right)))
        .min_w_0()
        .rounded(px(R_LG))
        .bg(crate::theme::overlay_card_bg(1.0))
        .border_1()
        .border_color(crate::theme::overlay_border())
        .shadow(crate::chrome::soft_shadow(true))
}

pub fn prompt_style_label(style: ssh_term_proto::prompt::PromptStyle) -> &'static str {
    use ssh_term_proto::prompt::PromptStyle;
    match style {
        PromptStyle::System => ssh_term_proto::i18n::t("prompt.style.system"),
        PromptStyle::Pure => ssh_term_proto::i18n::t("prompt.style.pure"),
        PromptStyle::Capsule => ssh_term_proto::i18n::t("prompt.style.capsule"),
        PromptStyle::DevOps => ssh_term_proto::i18n::t("prompt.style.devops"),
        PromptStyle::Classic => ssh_term_proto::i18n::t("prompt.style.classic"),
    }
}

pub fn prompt_style_desc(style: ssh_term_proto::prompt::PromptStyle) -> &'static str {
    use ssh_term_proto::prompt::PromptStyle;
    match style {
        PromptStyle::System => ssh_term_proto::i18n::t("prompt.style.system.d"),
        PromptStyle::Pure => ssh_term_proto::i18n::t("prompt.style.pure.d"),
        PromptStyle::Capsule => ssh_term_proto::i18n::t("prompt.style.capsule.d"),
        PromptStyle::DevOps => ssh_term_proto::i18n::t("prompt.style.devops.d"),
        PromptStyle::Classic => ssh_term_proto::i18n::t("prompt.style.classic.d"),
    }
}

/// Renders a live prompt preview using the active terminal palette (`scheme().ansi`) and font fallback chain.
pub fn prompt_preview_lines(
    style: ssh_term_proto::prompt::PromptStyle,
    shell: ssh_term_proto::prompt::ShellKind,
    font_family: &str,
    font_size: f32,
) -> Div {
    use ssh_term_proto::prompt::{preview_lines, AnsiColor};
    let sc = crate::theme::scheme();
    let mut f = gpui::font(SharedString::from(font_family.to_string()));
    f.fallbacks = Some(gpui::FontFallbacks(std::sync::Arc::new(
        crate::config::get().font.fallbacks.clone(),
    )));
    let mut out = div()
        .font(f)
        .text_size(px(font_size))
        .text_color(c(sc.fg))
        .flex()
        .flex_col()
        .gap(px(2.));
    for line in preview_lines(style, shell) {
        let mut row = div().flex().flex_wrap().items_center();
        for span in line {
            let fg = match span.fg {
                AnsiColor::DefaultFg => c(sc.fg),
                AnsiColor::Palette(idx) => c(sc.ansi[idx as usize]),
            };
            let mut seg = div()
                .text_color(fg)
                .when(span.bold, |d| d.font_weight(FontWeight::BOLD))
                .child(span.text);
            if let Some(bg_idx) = span.bg {
                seg = seg.bg(c(sc.ansi[bg_idx as usize]));
            }
            row = row.child(seg);
        }
        out = out.child(row);
    }
    out
}

#[cfg(test)]
mod tip_tests {
    use super::*;
    #[test]
    fn mid_ellipsis() {
        assert_eq!(mid_ellipsis_tokens("短 文本"), "短 文本");
        let long = "/very/long/".repeat(20);
        let r = mid_ellipsis_tokens(&format!("x {long}\ny"));
        assert!(r.contains('…') && r.starts_with("x /very") && r.ends_with("\ny"));
        assert!(r.lines().next().unwrap().chars().count() <= TIP_TOKEN_MAX + 2);
    }

    #[test]
    fn wrap_full_path_keeps_every_character() {
        let short = "/Users/afeng/workspace/VibeCoding/ShellAX";
        assert_eq!(wrap_path_for_tooltip(short, 48), short);
        let long = "/Users/afeng/workspace/enterprise-platform/microservices/payment-gateway-service";
        let wrapped = wrap_path_for_tooltip(long, 40);
        assert!(wrapped.contains('\n'));
        assert!(!wrapped.contains('…'));
        assert_eq!(wrapped.replace('\n', ""), long);
    }
}
