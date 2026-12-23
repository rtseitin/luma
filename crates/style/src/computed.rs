//! Computed style: the fully resolved value of every supported property.
//!
//! Relative lengths (em, rem, vw, ...) are resolved to pixels here.
//! Percentages are kept, because what they are relative to (the containing
//! block) is only known during layout.

use std::sync::Arc;

pub use luma_css::Color;

pub use crate::content::{Content, CounterStyle};
use crate::custom::CustomProperties;
pub use crate::grid::{
    GridArea, GridAreas, GridAutoFlow, GridLine, RepeatCount, TrackBreadth, TrackEntry, TrackList,
    TrackSize,
};
use crate::visual::{
    BackgroundClip, BackgroundImage, BackgroundSize, Corners, Cursor, Radius, Repeat, Shadow,
    TextTransform, VerticalAlign, WordBreak,
};

/// Four values, one per side.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Edges<T> {
    /// Top.
    pub top: T,
    /// Right.
    pub right: T,
    /// Bottom.
    pub bottom: T,
    /// Left.
    pub left: T,
}

impl<T: Copy> Edges<T> {
    /// The same value on every side.
    pub fn all(v: T) -> Self {
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }
}

/// A linear combination of pixels and a percentage: `px + percent%`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Linear {
    /// Pixels.
    pub px: f32,
    /// Percentage of the containing block (`50.0` for `50%`).
    pub percent: f32,
}

impl Linear {
    /// Resolve against a containing-block size.
    pub fn resolve(self, container: f32) -> f32 {
        self.px + container * self.percent / 100.0
    }
}

/// A resolved length or a percentage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LengthPct {
    /// Pixels.
    Px(f32),
    /// Percentage of the containing block (`50.0` for `50%`).
    Percent(f32),
    /// A `calc()` mixing pixels and a percentage: `px + percent%`.
    Calc {
        /// Pixels.
        px: f32,
        /// Percentage.
        percent: f32,
    },
    /// `min()` of two values, at least one with a percentage.
    Min(Linear, Linear),
    /// `max()` of two values, at least one with a percentage.
    Max(Linear, Linear),
    /// `clamp(lo, a, b)` with a percentage somewhere: `max(lo, min(a, b))`.
    Clamp(Linear, Linear, Linear),
}

impl LengthPct {
    /// Zero pixels.
    pub const ZERO: LengthPct = LengthPct::Px(0.0);

    /// Resolve against a containing-block size.
    pub fn resolve(self, container: f32) -> f32 {
        match self {
            LengthPct::Px(px) => px,
            LengthPct::Percent(p) => container * p / 100.0,
            LengthPct::Calc { px, percent } => Linear { px, percent }.resolve(container),
            LengthPct::Min(a, b) => a.resolve(container).min(b.resolve(container)),
            LengthPct::Max(a, b) => a.resolve(container).max(b.resolve(container)),
            LengthPct::Clamp(lo, a, b) => lo
                .resolve(container)
                .max(a.resolve(container).min(b.resolve(container))),
        }
    }

    /// The value in pixels if it has no percentage part.
    pub fn px_only(self) -> Option<f32> {
        match self {
            LengthPct::Px(px) => Some(px),
            _ => None,
        }
    }

    /// Whether the value depends on the containing block.
    pub fn has_percent(self) -> bool {
        self.px_only().is_none()
    }

    /// Build from a linear form, using the simplest variant.
    pub fn from_linear(l: Linear) -> Self {
        match l {
            Linear { px, percent: 0.0 } => LengthPct::Px(px),
            Linear { px: 0.0, percent } => LengthPct::Percent(percent),
            Linear { px, percent } => LengthPct::Calc { px, percent },
        }
    }
}

/// `width`, `height`, `min-*`, and margins.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Size {
    /// `auto`
    Auto,
    /// A length or percentage.
    Length(LengthPct),
}

/// An intrinsic `width` keyword.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentSize {
    /// `min-content`
    MinContent,
    /// `max-content`
    MaxContent,
    /// `fit-content`
    FitContent,
}

/// `max-width` and `max-height`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MaxSize {
    /// `none`
    None,
    /// A length or percentage.
    Length(LengthPct),
}

/// `display`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Display {
    /// `block`
    Block,
    /// `inline`
    Inline,
    /// `inline-block`
    InlineBlock,
    /// `list-item`
    ListItem,
    /// `flex`
    Flex,
    /// `inline-flex`
    InlineFlex,
    /// `grid`
    Grid,
    /// `inline-grid`
    InlineGrid,
    /// `flow-root`: a block that establishes a block formatting context.
    FlowRoot,
    /// `table`
    Table,
    /// `inline-table`
    InlineTable,
    /// `table-row-group`
    TableRowGroup,
    /// `table-header-group`
    TableHeaderGroup,
    /// `table-footer-group`
    TableFooterGroup,
    /// `table-row`
    TableRow,
    /// `table-column-group`
    TableColumnGroup,
    /// `table-column`
    TableColumn,
    /// `table-cell`
    TableCell,
    /// `table-caption`
    TableCaption,
    /// `contents`: the element generates no box; its children (and
    /// pseudo-elements) are laid out as its parent's.
    Contents,
    /// `none`
    None,
}

impl Display {
    /// Whether this is one of the internal table displays (rows, cells,
    /// columns and their groups) or `table-caption`.
    pub fn is_table_internal(self) -> bool {
        matches!(
            self,
            Display::TableRowGroup
                | Display::TableHeaderGroup
                | Display::TableFooterGroup
                | Display::TableRow
                | Display::TableColumnGroup
                | Display::TableColumn
                | Display::TableCell
                | Display::TableCaption
        )
    }

    /// The blockified value (CSS Display 3 §2.7): inline-level displays
    /// become their block-level equivalents and internal table displays
    /// become `block`.
    pub fn blockified(self) -> Display {
        match self {
            Display::Inline | Display::InlineBlock => Display::Block,
            Display::InlineFlex => Display::Flex,
            Display::InlineGrid => Display::Grid,
            Display::InlineTable => Display::Table,
            d if d.is_table_internal() => Display::Block,
            d => d,
        }
    }
}

/// `border-collapse`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderCollapse {
    /// `separate`
    Separate,
    /// `collapse`
    Collapse,
}

/// `caption-side`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionSide {
    /// `top`
    Top,
    /// `bottom`
    Bottom,
}

/// `container-type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerType {
    /// `normal`: not a size container.
    Normal,
    /// `size`: queries can ask about both axes.
    Size,
    /// `inline-size`: queries can ask about the width.
    InlineSize,
}

/// `scroll-snap-type`: which axes of a scroll container snap, and how
/// firmly (CSS Scroll Snap 1 §5.1). Writing is horizontal: `inline` is
/// `x` and `block` is `y`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScrollSnapType {
    /// Snaps horizontally.
    pub x: bool,
    /// Snaps vertically.
    pub y: bool,
    /// `mandatory`: always rests at a snap position; otherwise
    /// `proximity`: only when near one.
    pub mandatory: bool,
}

/// One axis of `scroll-snap-align`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SnapAlign {
    /// `none`
    #[default]
    None,
    /// `start`
    Start,
    /// `end`
    End,
    /// `center`
    Center,
}

/// `scroll-snap-align`: where a box snaps in its scroll container
/// (CSS Scroll Snap 1 §6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScrollSnapAlign {
    /// Vertically.
    pub block: SnapAlign,
    /// Horizontally.
    pub inline: SnapAlign,
}

/// `table-layout`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableLayout {
    /// `auto`
    Auto,
    /// `fixed`
    Fixed,
}

/// `flex-direction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexDirection {
    /// `row`
    Row,
    /// `row-reverse`
    RowReverse,
    /// `column`
    Column,
    /// `column-reverse`
    ColumnReverse,
}

impl FlexDirection {
    /// Whether the main axis is horizontal.
    pub fn is_row(self) -> bool {
        matches!(self, FlexDirection::Row | FlexDirection::RowReverse)
    }

    /// Whether items are placed from the main-end edge.
    pub fn is_reverse(self) -> bool {
        matches!(
            self,
            FlexDirection::RowReverse | FlexDirection::ColumnReverse
        )
    }
}

/// `flex-wrap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexWrap {
    /// `nowrap`
    Nowrap,
    /// `wrap`
    Wrap,
    /// `wrap-reverse`
    WrapReverse,
}

/// `flex-basis`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FlexBasis {
    /// `auto`: use the main size property.
    Auto,
    /// `content`: size from the item's content.
    Content,
    /// A length or percentage of the container's inner main size.
    Length(LengthPct),
}

/// `justify-content`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JustifyContent {
    /// `normal` (`flex-start` in flex layout)
    Normal,
    /// `flex-start`
    FlexStart,
    /// `flex-end`
    FlexEnd,
    /// `start`: the writing mode's start, which is not the flex start in
    /// reversed directions.
    Start,
    /// `end`
    End,
    /// `left`
    Left,
    /// `right`
    Right,
    /// `center`
    Center,
    /// `space-between`
    SpaceBetween,
    /// `space-around`
    SpaceAround,
    /// `space-evenly`
    SpaceEvenly,
}

/// `align-items`, and `align-self` other than `auto`. `start`/`self-start`
/// compute to `flex-start` and `end`/`self-end` to `flex-end` (they differ
/// only under `wrap-reverse`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignItems {
    /// `normal` (`stretch` in flex layout)
    Normal,
    /// `stretch`
    Stretch,
    /// `flex-start`
    FlexStart,
    /// `flex-end`
    FlexEnd,
    /// `center`
    Center,
    /// `baseline` (first baseline)
    Baseline,
}

/// `align-content`. `start`/`end` compute to `flex-start`/`flex-end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignContent {
    /// `normal` (`stretch` in flex layout)
    Normal,
    /// `stretch`
    Stretch,
    /// `flex-start`
    FlexStart,
    /// `flex-end`
    FlexEnd,
    /// `center`
    Center,
    /// `space-between`
    SpaceBetween,
    /// `space-around`
    SpaceAround,
    /// `space-evenly`
    SpaceEvenly,
}

/// `float`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Float {
    /// `none`
    None,
    /// `left` (and `inline-start`)
    Left,
    /// `right` (and `inline-end`)
    Right,
}

/// `clear`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clear {
    /// `none`
    None,
    /// `left`
    Left,
    /// `right`
    Right,
    /// `both`
    Both,
}

/// `visibility`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    /// `visible`
    Visible,
    /// `hidden`: laid out, but not painted or hit.
    Hidden,
    /// `collapse`, treated as `hidden`.
    Collapse,
}

impl Visibility {
    /// Whether the box paints itself.
    pub fn is_visible(self) -> bool {
        self == Visibility::Visible
    }
}

/// `overflow-x` and `overflow-y`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    /// `visible`
    Visible,
    /// `hidden`: clipped, and a scroll container.
    Hidden,
    /// `clip`: clipped, but not a scroll container.
    Clip,
    /// `scroll`
    Scroll,
    /// `auto`
    Auto,
}

impl Overflow {
    /// Whether content is clipped to the padding box.
    pub fn clips(self) -> bool {
        self != Overflow::Visible
    }

    /// Whether the box is a scroll container (everything but `visible`
    /// and `clip`).
    pub fn is_scroll_container(self) -> bool {
        !matches!(self, Overflow::Visible | Overflow::Clip)
    }
}

/// `text-overflow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextOverflow {
    /// `clip`
    Clip,
    /// `ellipsis`: an overflowing line ends with `…`.
    Ellipsis,
}

/// A radius in `circle()` or `ellipse()`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ShapeRadius {
    /// A length or percentage. For `circle()`, percentages are of the
    /// reference box's normalized diagonal, `sqrt(w² + h²) / sqrt(2)`.
    Length(LengthPct),
    /// `closest-side`
    ClosestSide,
    /// `farthest-side`
    FarthestSide,
}

/// A basic shape for `clip-path`, relative to the border box.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipPath {
    /// `none`
    None,
    /// `inset()`, and `rect()` converted to insets: offsets inward from
    /// each edge (percentages of the box's width or height).
    Inset(Edges<LengthPct>),
    /// `inset(... round <radius>)`: insets, then each corner's radius
    /// (top-left, top-right, bottom-right, bottom-left; percentages of
    /// the clip rectangle's width).
    InsetRound(Edges<LengthPct>, [LengthPct; 4]),
    /// `circle(r at x y)`
    Circle {
        /// The radius.
        radius: ShapeRadius,
        /// The centre, from the box's top-left corner.
        center: (LengthPct, LengthPct),
    },
    /// `ellipse(rx ry at x y)`
    Ellipse {
        /// The horizontal and vertical radii.
        radii: (ShapeRadius, ShapeRadius),
        /// The centre, from the box's top-left corner.
        center: (LengthPct, LengthPct),
    },
    /// `polygon(x y, ...)`, from the box's top-left corner.
    Polygon(Vec<(LengthPct, LengthPct)>),
}

/// The legacy `clip: rect(top, right, bottom, left)` of an absolutely
/// positioned box, in pixels from its border box's top-left corner;
/// `None` sides are `auto` (the border box edge).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ClipRect {
    /// The top edge.
    pub top: Option<f32>,
    /// The right edge.
    pub right: Option<f32>,
    /// The bottom edge.
    pub bottom: Option<f32>,
    /// The left edge.
    pub left: Option<f32>,
}

/// `position`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    /// `static`
    Static,
    /// `relative`
    Relative,
    /// `absolute`
    Absolute,
    /// `fixed`
    Fixed,
    /// `sticky`, laid out as `relative` with no offset.
    Sticky,
}

impl Position {
    /// Whether the box is positioned (anything but `static`): it is a
    /// containing block for absolutely positioned descendants and
    /// `z-index` applies to it.
    pub fn is_positioned(self) -> bool {
        self != Position::Static
    }

    /// Whether the box is taken out of flow (`absolute` or `fixed`).
    pub fn is_out_of_flow(self) -> bool {
        matches!(self, Position::Absolute | Position::Fixed)
    }
}

/// `box-sizing`: which box `width`, `height` and their minimums and
/// maximums size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxSizing {
    /// `content-box`
    ContentBox,
    /// `border-box`: sizes include padding and border.
    BorderBox,
}

/// `border-*-style`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderStyle {
    /// `none`
    None,
    /// `hidden`
    Hidden,
    /// `solid`
    Solid,
    /// `dashed`
    Dashed,
    /// `dotted`
    Dotted,
    /// `double`
    Double,
    /// `groove`
    Groove,
    /// `ridge`
    Ridge,
    /// `inset`
    Inset,
    /// `outset`
    Outset,
}

/// `font-style`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontStyle {
    /// `normal`
    Normal,
    /// `italic`
    Italic,
    /// `oblique`
    Oblique,
}

/// `line-height`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LineHeight {
    /// `normal`; layout picks a font-appropriate value (~1.2).
    Normal,
    /// A unitless multiplier of the element's own font size. Kept as a
    /// number so descendants with different font sizes re-apply it.
    Number(f32),
    /// An absolute length.
    Px(f32),
}

/// `text-align`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    /// `left`
    Left,
    /// `right`
    Right,
    /// `center`
    Center,
    /// `justify`
    Justify,
    /// `start`
    Start,
    /// `end`
    End,
    /// `-webkit-center`: centres lines, and block-level children too
    /// (what `<center>` and `align=center` do).
    WebkitCenter,
}

/// `white-space`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhiteSpace {
    /// `normal`
    Normal,
    /// `pre`
    Pre,
    /// `nowrap`
    Nowrap,
    /// `pre-wrap`
    PreWrap,
    /// `pre-line`
    PreLine,
}

/// `text-decoration-line`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextDecoration {
    /// `underline`
    pub underline: bool,
    /// `overline`
    pub overline: bool,
    /// `line-through`
    pub line_through: bool,
}

/// Fully computed style for one element.
#[derive(Debug, Clone, PartialEq)]
pub struct ComputedStyle {
    /// `display`
    pub display: Display,

    /// `width`
    pub width: Size,
    /// An intrinsic `width` keyword; `width` is then `auto`.
    pub width_content: Option<ContentSize>,
    /// `height`
    pub height: Size,
    /// `min-width`
    pub min_width: Size,
    /// `min-height`
    pub min_height: Size,
    /// `max-width`
    pub max_width: MaxSize,
    /// `max-height`
    pub max_height: MaxSize,

    /// `margin-*`
    pub margin: Edges<Size>,
    /// `padding-*`
    pub padding: Edges<LengthPct>,
    /// `border-*-width`, in pixels. Zero when the side's style is `none`
    /// or `hidden`.
    pub border_width: Edges<f32>,
    /// `border-*-style`
    pub border_style: Edges<BorderStyle>,
    /// `border-*-color`, with `currentcolor` resolved.
    pub border_color: Edges<Color>,

    /// `color`
    pub color: Color,
    /// `background-color`
    pub background_color: Color,

    /// `font-size`, in pixels.
    pub font_size: f32,
    /// `font-family`, in preference order.
    pub font_family: Vec<String>,
    /// `font-weight`, 1..=1000.
    pub font_weight: u16,
    /// `font-style`
    pub font_style: FontStyle,
    /// `line-height`
    pub line_height: LineHeight,

    /// `text-align`
    pub text_align: TextAlign,
    /// `white-space`
    pub white_space: WhiteSpace,
    /// `text-decoration-line`
    pub text_decoration: TextDecoration,

    /// `flex-direction`
    pub flex_direction: FlexDirection,
    /// `flex-wrap`
    pub flex_wrap: FlexWrap,
    /// `justify-content`
    pub justify_content: JustifyContent,
    /// `align-items`
    pub align_items: AlignItems,
    /// `align-self`; `None` is `auto` (use the parent's `align-items`).
    pub align_self: Option<AlignItems>,
    /// `align-content`
    pub align_content: AlignContent,
    /// `flex-grow`; finite and non-negative.
    pub flex_grow: f32,
    /// `flex-shrink`; finite and non-negative.
    pub flex_shrink: f32,
    /// `flex-basis`
    pub flex_basis: FlexBasis,
    /// `order`
    pub order: i32,
    /// `row-gap` (`normal` is zero).
    pub row_gap: LengthPct,
    /// `column-gap` (`normal` is zero).
    pub column_gap: LengthPct,
    /// `box-sizing`
    pub box_sizing: BoxSizing,
    /// `position`
    pub position: Position,
    /// `top`, `right`, `bottom`, `left`; `auto` allowed.
    pub inset: Edges<Size>,
    /// `z-index`; `None` is `auto`.
    pub z_index: Option<i32>,
    /// `visibility` (inherited).
    pub visibility: Visibility,
    /// `opacity`, in `0..=1`.
    pub opacity: f32,
    /// `overflow-x`
    pub overflow_x: Overflow,
    /// `overflow-y`
    pub overflow_y: Overflow,
    /// `clip-path`
    pub clip_path: ClipPath,
    /// `clip`; `None` is `auto`. Applies to absolutely positioned boxes.
    pub clip: Option<ClipRect>,
    /// `text-overflow`
    pub text_overflow: TextOverflow,
    /// `content`; only `::before` and `::after` use it.
    pub content: Content,
    /// `counter-reset`
    pub counter_reset: Vec<(String, i32)>,
    /// `counter-increment`
    pub counter_increment: Vec<(String, i32)>,
    /// `counter-set`
    pub counter_set: Vec<(String, i32)>,
    /// `grid-template-columns` (empty: `none`).
    pub grid_template_columns: Arc<TrackList<LengthPct>>,
    /// `grid-template-rows` (empty: `none`).
    pub grid_template_rows: Arc<TrackList<LengthPct>>,
    /// `grid-template-areas`
    pub grid_template_areas: Option<Arc<GridAreas>>,
    /// `grid-auto-columns`
    pub grid_auto_columns: Arc<Vec<TrackSize<LengthPct>>>,
    /// `grid-auto-rows`
    pub grid_auto_rows: Arc<Vec<TrackSize<LengthPct>>>,
    /// `grid-auto-flow`
    pub grid_auto_flow: GridAutoFlow,
    /// `grid-row-start`
    pub grid_row_start: GridLine,
    /// `grid-row-end`
    pub grid_row_end: GridLine,
    /// `grid-column-start`
    pub grid_column_start: GridLine,
    /// `grid-column-end`
    pub grid_column_end: GridLine,
    /// `justify-items` (`normal` stretches in grid layout).
    pub justify_items: AlignItems,
    /// `justify-self`; `None` is `auto` (use the container's
    /// `justify-items`).
    pub justify_self: Option<AlignItems>,
    /// `border-*-radius`
    pub border_radius: Corners<Radius<LengthPct>>,
    /// `box-shadow`, in pixels, in paint order (the first is on top).
    pub box_shadow: Arc<Vec<Shadow<f32, Color>>>,
    /// `background-image`, one per layer, the first on top.
    pub background_image: Arc<Vec<BackgroundImage<LengthPct, Color>>>,
    /// `background-repeat` per layer (cycled to match the images).
    pub background_repeat: Arc<Vec<(Repeat, Repeat)>>,
    /// `background-position` per layer.
    pub background_position: Arc<Vec<(LengthPct, LengthPct)>>,
    /// `background-size` per layer.
    pub background_size: Arc<Vec<BackgroundSize<LengthPct>>>,
    /// `background-clip` per layer; the last one's also clips the colour.
    pub background_clip: Arc<Vec<BackgroundClip>>,
    /// `vertical-align`
    pub vertical_align: VerticalAlign,
    /// `text-transform`
    pub text_transform: TextTransform,
    /// `letter-spacing`, in pixels (`normal` is 0).
    pub letter_spacing: f32,
    /// `word-spacing`, in pixels (`normal` is 0).
    pub word_spacing: f32,
    /// `overflow-wrap: anywhere | break-word`
    pub overflow_wrap_anywhere: bool,
    /// `word-break: break-all`
    pub word_break_all: bool,
    /// `text-wrap-style: balance`
    pub text_balance: bool,
    /// `text-indent`
    pub text_indent: LengthPct,
    /// `outline-width`, in pixels; 0 when the style is `none`.
    pub outline_width: f32,
    /// `outline-style`
    pub outline_style: BorderStyle,
    /// `outline-color`, `currentcolor` resolved.
    pub outline_color: Color,
    /// `outline-offset`, in pixels.
    pub outline_offset: f32,
    /// `cursor`
    pub cursor: Cursor,
    /// `list-style-type`
    pub list_style_type: CounterStyle,
    /// `float`; `none` for absolutely positioned boxes, which can't float.
    pub float: Float,
    /// `clear`
    pub clear: Clear,
    /// `border-collapse`
    pub border_collapse: BorderCollapse,
    /// `border-spacing` (horizontal, vertical), in pixels.
    pub border_spacing: (f32, f32),
    /// `caption-side`
    pub caption_side: CaptionSide,
    /// `table-layout`
    pub table_layout: TableLayout,
    /// `scroll-snap-type`.
    pub scroll_snap_type: ScrollSnapType,
    /// `scroll-snap-align`.
    pub scroll_snap_align: ScrollSnapAlign,
    /// `scroll-padding`: where in a scroll container its snap positions
    /// are measured from.
    pub scroll_padding: Edges<LengthPct>,
    /// `transform`: functions applied left to right (the last one acts
    /// on the box first). Empty for `none`.
    pub transform: Arc<Vec<crate::transform::TransformFn<LengthPct>>>,
    /// `transform-origin`, from the border box's top-left corner.
    pub transform_origin: (LengthPct, LengthPct),
    /// `translate`
    pub translate: Option<crate::transform::TransformFn<LengthPct>>,
    /// `rotate`
    pub rotate: Option<crate::transform::TransformFn<LengthPct>>,
    /// `scale`
    pub scale: Option<crate::transform::TransformFn<LengthPct>>,
    /// `mask-image` layers (only the first is used).
    pub mask_image: Arc<Vec<BackgroundImage<LengthPct, Color>>>,
    /// `mask-repeat` per layer.
    pub mask_repeat: Arc<Vec<(Repeat, Repeat)>>,
    /// `mask-position` per layer.
    pub mask_position: Arc<Vec<(LengthPct, LengthPct)>>,
    /// `mask-size` per layer.
    pub mask_size: Arc<Vec<BackgroundSize<LengthPct>>>,
    /// `appearance: none`: the control draws no built-in decoration (a
    /// select's arrow, a checkbox's mark).
    pub appearance_none: bool,
    /// `-webkit-text-fill-color`; `None` is `currentcolor` (the text is
    /// filled with `color`).
    pub text_fill_color: Option<Color>,
    /// `font-feature-settings`: OpenType feature tags and values.
    pub font_features: Arc<Vec<([u8; 4], u32)>>,
    /// `text-underline-offset` in pixels; `None` is `auto`.
    pub text_underline_offset: Option<f32>,
    /// `backdrop-filter: blur()` radius in pixels; 0 for none.
    pub backdrop_blur: f32,
    /// `filter`: empty for `none`.
    pub filter: Arc<Vec<crate::visual::Filter<f32, Color>>>,
    /// `container-type`
    pub container_type: ContainerType,
    /// `container-name`: empty for `none`.
    pub container_name: Arc<Vec<String>>,
    /// The `animation-*` and `transition-*` lists.
    pub animation: Arc<crate::animation::AnimationStyle>,

    /// Custom properties (`--name`), with `var()` already substituted.
    /// Inherited; shared with the parent when the element declares none.
    pub custom: Arc<CustomProperties>,
}

/// Default font size of the root element, in pixels.
pub const DEFAULT_FONT_SIZE: f32 = 16.0;

impl ComputedStyle {
    /// The initial value of every property. This is the style of the root
    /// element's (nonexistent) parent.
    pub fn initial() -> Self {
        Self {
            display: Display::Inline,
            width: Size::Auto,
            width_content: None,
            height: Size::Auto,
            min_width: Size::Auto,
            min_height: Size::Auto,
            max_width: MaxSize::None,
            max_height: MaxSize::None,
            margin: Edges::all(Size::Length(LengthPct::ZERO)),
            padding: Edges::all(LengthPct::ZERO),
            border_width: Edges::all(0.0),
            border_style: Edges::all(BorderStyle::None),
            border_color: Edges::all(Color::BLACK),
            color: Color::BLACK,
            background_color: Color::TRANSPARENT,
            font_size: DEFAULT_FONT_SIZE,
            font_family: vec!["serif".to_owned()],
            font_weight: 400,
            font_style: FontStyle::Normal,
            line_height: LineHeight::Normal,
            text_align: TextAlign::Start,
            white_space: WhiteSpace::Normal,
            text_decoration: TextDecoration::default(),
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::Nowrap,
            justify_content: JustifyContent::Normal,
            align_items: AlignItems::Normal,
            align_self: None,
            align_content: AlignContent::Normal,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: FlexBasis::Auto,
            order: 0,
            row_gap: LengthPct::ZERO,
            column_gap: LengthPct::ZERO,
            box_sizing: BoxSizing::ContentBox,
            position: Position::Static,
            inset: Edges::all(Size::Auto),
            z_index: None,
            visibility: Visibility::Visible,
            opacity: 1.0,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            clip_path: ClipPath::None,
            clip: None,
            text_overflow: TextOverflow::Clip,
            content: Content::Normal,
            counter_reset: Vec::new(),
            counter_increment: Vec::new(),
            counter_set: Vec::new(),
            grid_template_columns: Arc::default(),
            grid_template_rows: Arc::default(),
            grid_template_areas: None,
            grid_auto_columns: Arc::new(vec![TrackSize::Single(TrackBreadth::Auto)]),
            grid_auto_rows: Arc::new(vec![TrackSize::Single(TrackBreadth::Auto)]),
            grid_auto_flow: GridAutoFlow::default(),
            grid_row_start: GridLine::Auto,
            grid_row_end: GridLine::Auto,
            grid_column_start: GridLine::Auto,
            grid_column_end: GridLine::Auto,
            justify_items: AlignItems::Normal,
            justify_self: None,
            border_radius: Corners::all(Radius {
                h: LengthPct::ZERO,
                v: LengthPct::ZERO,
            }),
            box_shadow: Arc::default(),
            background_image: Arc::default(),
            background_repeat: Arc::new(vec![(Repeat::Repeat, Repeat::Repeat)]),
            background_position: Arc::new(vec![(LengthPct::Percent(0.0), LengthPct::Percent(0.0))]),
            background_size: Arc::new(vec![BackgroundSize::Explicit(None, None)]),
            background_clip: Arc::new(vec![BackgroundClip::BorderBox]),
            vertical_align: VerticalAlign::Baseline,
            text_transform: TextTransform::None,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            overflow_wrap_anywhere: false,
            word_break_all: false,
            text_balance: false,
            text_indent: LengthPct::Px(0.0),
            outline_width: 3.0,
            outline_style: BorderStyle::None,
            outline_color: Color::BLACK,
            outline_offset: 0.0,
            cursor: Cursor::Auto,
            list_style_type: CounterStyle::Disc,
            float: Float::None,
            clear: Clear::None,
            border_collapse: BorderCollapse::Separate,
            border_spacing: (0.0, 0.0),
            caption_side: CaptionSide::Top,
            table_layout: TableLayout::Auto,
            scroll_snap_type: ScrollSnapType::default(),
            scroll_snap_align: ScrollSnapAlign::default(),
            scroll_padding: Edges::all(LengthPct::ZERO),
            transform: Arc::new(Vec::new()),
            transform_origin: (LengthPct::Percent(50.0), LengthPct::Percent(50.0)),
            translate: None,
            rotate: None,
            scale: None,
            animation: Arc::new(crate::animation::AnimationStyle::default()),
            container_type: ContainerType::Normal,
            container_name: Arc::new(Vec::new()),
            mask_image: Arc::new(Vec::new()),
            mask_repeat: Arc::new(Vec::new()),
            mask_position: Arc::new(Vec::new()),
            mask_size: Arc::new(Vec::new()),
            appearance_none: false,
            text_fill_color: None,
            font_features: Arc::new(Vec::new()),
            text_underline_offset: None,
            backdrop_blur: 0.0,
            filter: Arc::default(),
            custom: CustomProperties::empty(),
        }
    }

    /// A child's starting style: inherited properties copied from
    /// `parent`, everything else at its initial value.
    pub fn inherit_from(parent: &ComputedStyle) -> Self {
        Self {
            color: parent.color,
            font_size: parent.font_size,
            font_family: parent.font_family.clone(),
            font_weight: parent.font_weight,
            font_style: parent.font_style,
            line_height: parent.line_height,
            text_align: parent.text_align,
            white_space: parent.white_space,
            visibility: parent.visibility,
            text_transform: parent.text_transform,
            letter_spacing: parent.letter_spacing,
            word_spacing: parent.word_spacing,
            overflow_wrap_anywhere: parent.overflow_wrap_anywhere,
            word_break_all: parent.word_break_all,
            text_balance: parent.text_balance,
            text_indent: parent.text_indent,
            cursor: parent.cursor,
            list_style_type: parent.list_style_type,
            border_collapse: parent.border_collapse,
            border_spacing: parent.border_spacing,
            caption_side: parent.caption_side,
            text_fill_color: parent.text_fill_color,
            font_features: parent.font_features.clone(),
            text_underline_offset: parent.text_underline_offset,
            custom: parent.custom.clone(),
            ..Self::initial()
        }
    }

    /// Where lines may break inside words.
    pub fn word_break(&self) -> WordBreak {
        if self.word_break_all {
            WordBreak::BreakAll
        } else if self.overflow_wrap_anywhere {
            WordBreak::OverflowAnywhere
        } else {
            WordBreak::Normal
        }
    }

    /// Whether the box is transformed (by `transform` or one of the
    /// individual transform properties).
    pub fn has_transform(&self) -> bool {
        !self.transform.is_empty()
            || self.translate.is_some()
            || self.rotate.is_some()
            || self.scale.is_some()
    }

    /// The transformation of a box whose border box is `rect` (`x`, `y`,
    /// width, height, in document coordinates), as a matrix in document
    /// coordinates (CSS Transforms 2 §6): about the origin, `translate`,
    /// `rotate`, `scale`, then `transform`. `None` if not transformed.
    pub fn transform_matrix(&self, rect: (f32, f32, f32, f32)) -> Option<crate::transform::Affine> {
        use crate::transform::Affine;
        if !self.has_transform() {
            return None;
        }
        let (x, y, w, h) = rect;
        let ox = x + self.transform_origin.0.resolve(w);
        let oy = y + self.transform_origin.1.resolve(h);
        let mut m = Affine::translate(ox, oy);
        for f in [&self.translate, &self.rotate, &self.scale]
            .into_iter()
            .flatten()
            .chain(self.transform.iter())
        {
            m = m.then_apply(&f.matrix(w, h));
        }
        Some(m.then_apply(&Affine::translate(-ox, -oy)))
    }

    /// Whether either overflow axis clips.
    pub fn clips_overflow(&self) -> bool {
        self.overflow_x.clips() || self.overflow_y.clips()
    }

    /// Whether the box is a scroll container on either axis.
    pub fn is_scroll_container(&self) -> bool {
        self.overflow_x.is_scroll_container() || self.overflow_y.is_scroll_container()
    }

    /// `line-height` resolved to pixels using this element's font size.
    /// `normal` uses a 1.2 multiplier.
    pub fn line_height_px(&self) -> f32 {
        match self.line_height {
            LineHeight::Normal => self.font_size * 1.2,
            LineHeight::Number(n) => self.font_size * n,
            LineHeight::Px(px) => px,
        }
    }
}
