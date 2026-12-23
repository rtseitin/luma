//! The property table: which longhands exist, how each parses, and how
//! shorthands expand.

use std::sync::Arc;

use luma_css::{
    ColorValue, ComponentValue, Declaration, Length, LengthPercentage, MathExpr, Token,
};

use crate::computed::{
    AlignContent, AlignItems, BorderStyle, BoxSizing, ContentSize, Display, FlexDirection,
    FlexWrap, FontStyle, JustifyContent, Overflow, Position, TextAlign, TextDecoration,
    TextOverflow, Visibility, WhiteSpace,
};

/// Every longhand property the engine understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Longhand {
    /// `display`
    Display,
    /// `width`
    Width,
    /// `height`
    Height,
    /// `min-width`
    MinWidth,
    /// `min-height`
    MinHeight,
    /// `max-width`
    MaxWidth,
    /// `max-height`
    MaxHeight,
    /// `margin-top`
    MarginTop,
    /// `margin-right`
    MarginRight,
    /// `margin-bottom`
    MarginBottom,
    /// `margin-left`
    MarginLeft,
    /// `padding-top`
    PaddingTop,
    /// `padding-right`
    PaddingRight,
    /// `padding-bottom`
    PaddingBottom,
    /// `padding-left`
    PaddingLeft,
    /// `border-top-width`
    BorderTopWidth,
    /// `border-right-width`
    BorderRightWidth,
    /// `border-bottom-width`
    BorderBottomWidth,
    /// `border-left-width`
    BorderLeftWidth,
    /// `border-top-style`
    BorderTopStyle,
    /// `border-right-style`
    BorderRightStyle,
    /// `border-bottom-style`
    BorderBottomStyle,
    /// `border-left-style`
    BorderLeftStyle,
    /// `border-top-color`
    BorderTopColor,
    /// `border-right-color`
    BorderRightColor,
    /// `border-bottom-color`
    BorderBottomColor,
    /// `border-left-color`
    BorderLeftColor,
    /// `color`
    Color,
    /// `background-color`
    BackgroundColor,
    /// `font-size`
    FontSize,
    /// `font-family`
    FontFamily,
    /// `font-weight`
    FontWeight,
    /// `font-style`
    FontStyle,
    /// `line-height`
    LineHeight,
    /// `text-align`
    TextAlign,
    /// `white-space`
    WhiteSpace,
    /// `text-decoration-line`
    TextDecorationLine,
    /// `flex-direction`
    FlexDirection,
    /// `flex-wrap`
    FlexWrap,
    /// `justify-content`
    JustifyContent,
    /// `align-items`
    AlignItems,
    /// `align-self`
    AlignSelf,
    /// `align-content`
    AlignContent,
    /// `flex-grow`
    FlexGrow,
    /// `flex-shrink`
    FlexShrink,
    /// `flex-basis`
    FlexBasis,
    /// `order`
    Order,
    /// `row-gap`
    RowGap,
    /// `column-gap`
    ColumnGap,
    /// `box-sizing`
    BoxSizing,
    /// `position`
    Position,
    /// `top`
    Top,
    /// `right`
    Right,
    /// `bottom`
    Bottom,
    /// `left`
    Left,
    /// `z-index`
    ZIndex,
    /// `visibility`
    Visibility,
    /// `opacity`
    Opacity,
    /// `overflow-x`
    OverflowX,
    /// `overflow-y`
    OverflowY,
    /// `clip-path`
    ClipPath,
    /// `clip`
    Clip,
    /// `text-overflow`
    TextOverflow,
    /// `content`
    Content,
    /// `counter-reset`
    CounterReset,
    /// `counter-increment`
    CounterIncrement,
    /// `counter-set`
    CounterSet,
    /// `grid-template-columns`
    GridTemplateColumns,
    /// `grid-template-rows`
    GridTemplateRows,
    /// `grid-template-areas`
    GridTemplateAreas,
    /// `grid-auto-columns`
    GridAutoColumns,
    /// `grid-auto-rows`
    GridAutoRows,
    /// `grid-auto-flow`
    GridAutoFlow,
    /// `grid-row-start`
    GridRowStart,
    /// `grid-row-end`
    GridRowEnd,
    /// `grid-column-start`
    GridColumnStart,
    /// `grid-column-end`
    GridColumnEnd,
    /// `justify-items`
    JustifyItems,
    /// `justify-self`
    JustifySelf,
    /// `border-top-left-radius`
    BorderTopLeftRadius,
    /// `border-top-right-radius`
    BorderTopRightRadius,
    /// `border-bottom-right-radius`
    BorderBottomRightRadius,
    /// `border-bottom-left-radius`
    BorderBottomLeftRadius,
    /// `box-shadow`
    BoxShadow,
    /// `background-image`
    BackgroundImage,
    /// `background-repeat`
    BackgroundRepeat,
    /// `background-position`
    BackgroundPosition,
    /// `background-size`
    BackgroundSize,
    /// `background-clip`
    BackgroundClip,
    /// `vertical-align`
    VerticalAlign,
    /// `text-transform`
    TextTransform,
    /// `letter-spacing`
    LetterSpacing,
    /// `word-spacing`
    WordSpacing,
    /// `overflow-wrap`
    OverflowWrap,
    /// `word-break`
    WordBreak,
    /// `outline-width`
    OutlineWidth,
    /// `outline-style`
    OutlineStyle,
    /// `outline-color`
    OutlineColor,
    /// `outline-offset`
    OutlineOffset,
    /// `cursor`
    Cursor,
    /// `list-style-type`
    ListStyleType,
    /// `float`
    Float,
    /// `clear`
    Clear,
    /// `border-collapse`
    BorderCollapse,
    /// `border-spacing`
    BorderSpacing,
    /// `caption-side`
    CaptionSide,
    /// `table-layout`
    TableLayout,
    /// `transform`
    Transform,
    /// `transform-origin`
    TransformOrigin,
    /// `translate`
    Translate,
    /// `rotate`
    Rotate,
    /// `scale`
    Scale,
    /// `animation-name`
    AnimationName,
    /// `animation-duration`
    AnimationDuration,
    /// `animation-timing-function`
    AnimationTimingFunction,
    /// `animation-delay`
    AnimationDelay,
    /// `animation-iteration-count`
    AnimationIterationCount,
    /// `animation-direction`
    AnimationDirection,
    /// `animation-fill-mode`
    AnimationFillMode,
    /// `animation-play-state`
    AnimationPlayState,
    /// `transition-property`
    TransitionProperty,
    /// `transition-duration`
    TransitionDuration,
    /// `transition-timing-function`
    TransitionTimingFunction,
    /// `transition-delay`
    TransitionDelay,
    /// `container-type`
    ContainerType,
    /// `container-name`
    ContainerName,
    /// `mask-image`
    MaskImage,
    /// `mask-repeat`
    MaskRepeat,
    /// `mask-position`
    MaskPosition,
    /// `mask-size`
    MaskSize,
    /// `appearance`
    Appearance,
    /// `-webkit-text-fill-color`
    TextFillColor,
    /// `font-feature-settings`
    FontFeatureSettings,
    /// `text-underline-offset`
    TextUnderlineOffset,
    /// `backdrop-filter` (its `blur()`)
    BackdropFilter,
    /// `filter`
    Filter,
    /// `text-wrap-style`
    TextWrapStyle,
    /// `text-indent`
    TextIndent,
    /// `scroll-snap-type`
    ScrollSnapType,
    /// `scroll-snap-align`
    ScrollSnapAlign,
    /// `scroll-padding-top`
    ScrollPaddingTop,
    /// `scroll-padding-right`
    ScrollPaddingRight,
    /// `scroll-padding-bottom`
    ScrollPaddingBottom,
    /// `scroll-padding-left`
    ScrollPaddingLeft,
}

impl Longhand {
    /// Number of longhands.
    pub const COUNT: usize = 144;

    /// Dense index for table lookups.
    pub fn index(self) -> usize {
        self as usize
    }

    /// Whether the property inherits by default.
    pub fn is_inherited(self) -> bool {
        matches!(
            self,
            Longhand::Color
                | Longhand::TextFillColor
                | Longhand::FontFeatureSettings
                | Longhand::TextUnderlineOffset
                | Longhand::FontSize
                | Longhand::FontFamily
                | Longhand::FontWeight
                | Longhand::FontStyle
                | Longhand::LineHeight
                | Longhand::TextAlign
                | Longhand::WhiteSpace
                | Longhand::Visibility
                | Longhand::TextTransform
                | Longhand::LetterSpacing
                | Longhand::WordSpacing
                | Longhand::OverflowWrap
                | Longhand::WordBreak
                | Longhand::TextWrapStyle
                | Longhand::TextIndent
                | Longhand::Cursor
                | Longhand::ListStyleType
                | Longhand::BorderCollapse
                | Longhand::BorderSpacing
                | Longhand::CaptionSide
        )
    }

    /// The longhand a CSS property name (lowercase) names.
    pub(crate) fn from_css_name(name: &str) -> Option<Self> {
        Self::from_name(name)
    }

    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "display" => Self::Display,
            "width" => Self::Width,
            "height" => Self::Height,
            "min-width" => Self::MinWidth,
            "min-height" => Self::MinHeight,
            "max-width" => Self::MaxWidth,
            "max-height" => Self::MaxHeight,
            "margin-top" => Self::MarginTop,
            "margin-right" => Self::MarginRight,
            "margin-bottom" => Self::MarginBottom,
            "margin-left" => Self::MarginLeft,
            "padding-top" => Self::PaddingTop,
            "padding-right" => Self::PaddingRight,
            "padding-bottom" => Self::PaddingBottom,
            "padding-left" => Self::PaddingLeft,
            "border-top-width" => Self::BorderTopWidth,
            "border-right-width" => Self::BorderRightWidth,
            "border-bottom-width" => Self::BorderBottomWidth,
            "border-left-width" => Self::BorderLeftWidth,
            "border-top-style" => Self::BorderTopStyle,
            "border-right-style" => Self::BorderRightStyle,
            "border-bottom-style" => Self::BorderBottomStyle,
            "border-left-style" => Self::BorderLeftStyle,
            "border-top-color" => Self::BorderTopColor,
            "border-right-color" => Self::BorderRightColor,
            "border-bottom-color" => Self::BorderBottomColor,
            "border-left-color" => Self::BorderLeftColor,
            "color" => Self::Color,
            "background-color" => Self::BackgroundColor,
            "font-size" => Self::FontSize,
            "font-family" => Self::FontFamily,
            "font-weight" => Self::FontWeight,
            "font-style" => Self::FontStyle,
            "line-height" => Self::LineHeight,
            "text-align" => Self::TextAlign,
            "white-space" => Self::WhiteSpace,
            "text-decoration-line" => Self::TextDecorationLine,
            "flex-direction" => Self::FlexDirection,
            "flex-wrap" => Self::FlexWrap,
            "justify-content" => Self::JustifyContent,
            "align-items" => Self::AlignItems,
            "align-self" => Self::AlignSelf,
            "align-content" => Self::AlignContent,
            "flex-grow" => Self::FlexGrow,
            "flex-shrink" => Self::FlexShrink,
            "flex-basis" => Self::FlexBasis,
            "order" => Self::Order,
            "row-gap" | "grid-row-gap" => Self::RowGap,
            "column-gap" | "grid-column-gap" => Self::ColumnGap,
            "box-sizing" => Self::BoxSizing,
            "position" => Self::Position,
            "top" => Self::Top,
            "right" => Self::Right,
            "bottom" => Self::Bottom,
            "left" => Self::Left,
            "z-index" => Self::ZIndex,
            "visibility" => Self::Visibility,
            "opacity" => Self::Opacity,
            "overflow-x" => Self::OverflowX,
            "overflow-y" => Self::OverflowY,
            "clip-path" | "-webkit-clip-path" => Self::ClipPath,
            "clip" => Self::Clip,
            "text-overflow" => Self::TextOverflow,
            "content" => Self::Content,
            "counter-reset" => Self::CounterReset,
            "counter-increment" => Self::CounterIncrement,
            "counter-set" => Self::CounterSet,
            "grid-template-columns" => Self::GridTemplateColumns,
            "grid-template-rows" => Self::GridTemplateRows,
            "grid-template-areas" => Self::GridTemplateAreas,
            "grid-auto-columns" => Self::GridAutoColumns,
            "grid-auto-rows" => Self::GridAutoRows,
            "grid-auto-flow" => Self::GridAutoFlow,
            "grid-row-start" => Self::GridRowStart,
            "grid-row-end" => Self::GridRowEnd,
            "grid-column-start" => Self::GridColumnStart,
            "grid-column-end" => Self::GridColumnEnd,
            "justify-items" => Self::JustifyItems,
            "justify-self" => Self::JustifySelf,
            "border-top-left-radius" => Self::BorderTopLeftRadius,
            "border-top-right-radius" => Self::BorderTopRightRadius,
            "border-bottom-right-radius" => Self::BorderBottomRightRadius,
            "border-bottom-left-radius" => Self::BorderBottomLeftRadius,
            "box-shadow" => Self::BoxShadow,
            "background-image" => Self::BackgroundImage,
            "background-repeat" => Self::BackgroundRepeat,
            "background-position" => Self::BackgroundPosition,
            "background-size" => Self::BackgroundSize,
            "background-clip" => Self::BackgroundClip,
            "vertical-align" => Self::VerticalAlign,
            "text-transform" => Self::TextTransform,
            "letter-spacing" => Self::LetterSpacing,
            "word-spacing" => Self::WordSpacing,
            "overflow-wrap" | "word-wrap" => Self::OverflowWrap,
            "word-break" => Self::WordBreak,
            "outline-width" => Self::OutlineWidth,
            "outline-style" => Self::OutlineStyle,
            "outline-color" => Self::OutlineColor,
            "outline-offset" => Self::OutlineOffset,
            "cursor" => Self::Cursor,
            "list-style-type" => Self::ListStyleType,
            "float" => Self::Float,
            "clear" => Self::Clear,
            "border-collapse" => Self::BorderCollapse,
            "border-spacing" => Self::BorderSpacing,
            "caption-side" => Self::CaptionSide,
            "table-layout" => Self::TableLayout,
            "scroll-snap-type" => Self::ScrollSnapType,
            "scroll-snap-align" => Self::ScrollSnapAlign,
            "scroll-padding-top" => Self::ScrollPaddingTop,
            "scroll-padding-right" => Self::ScrollPaddingRight,
            "scroll-padding-bottom" => Self::ScrollPaddingBottom,
            "scroll-padding-left" => Self::ScrollPaddingLeft,
            "transform" => Self::Transform,
            "transform-origin" => Self::TransformOrigin,
            "translate" => Self::Translate,
            "rotate" => Self::Rotate,
            "scale" => Self::Scale,
            "animation-name" => Self::AnimationName,
            "animation-duration" => Self::AnimationDuration,
            "animation-timing-function" => Self::AnimationTimingFunction,
            "animation-delay" => Self::AnimationDelay,
            "animation-iteration-count" => Self::AnimationIterationCount,
            "animation-direction" => Self::AnimationDirection,
            "animation-fill-mode" => Self::AnimationFillMode,
            "animation-play-state" => Self::AnimationPlayState,
            "transition-property" => Self::TransitionProperty,
            "transition-duration" => Self::TransitionDuration,
            "transition-timing-function" => Self::TransitionTimingFunction,
            "transition-delay" => Self::TransitionDelay,
            "container-type" => Self::ContainerType,
            "container-name" => Self::ContainerName,
            "mask-image" => Self::MaskImage,
            "mask-repeat" => Self::MaskRepeat,
            "mask-position" => Self::MaskPosition,
            "mask-size" => Self::MaskSize,
            "appearance" => Self::Appearance,
            "text-fill-color" => Self::TextFillColor,
            "font-feature-settings" => Self::FontFeatureSettings,
            "text-underline-offset" => Self::TextUnderlineOffset,
            "backdrop-filter" => Self::BackdropFilter,
            "filter" => Self::Filter,
            "text-wrap-style" => Self::TextWrapStyle,
            "text-indent" => Self::TextIndent,
            _ => return None,
        })
    }
}

const MARGINS: [Longhand; 4] = [
    Longhand::MarginTop,
    Longhand::MarginRight,
    Longhand::MarginBottom,
    Longhand::MarginLeft,
];
const PADDINGS: [Longhand; 4] = [
    Longhand::PaddingTop,
    Longhand::PaddingRight,
    Longhand::PaddingBottom,
    Longhand::PaddingLeft,
];
const SCROLL_PADDINGS: [Longhand; 4] = [
    Longhand::ScrollPaddingTop,
    Longhand::ScrollPaddingRight,
    Longhand::ScrollPaddingBottom,
    Longhand::ScrollPaddingLeft,
];
const BORDER_WIDTHS: [Longhand; 4] = [
    Longhand::BorderTopWidth,
    Longhand::BorderRightWidth,
    Longhand::BorderBottomWidth,
    Longhand::BorderLeftWidth,
];
const BORDER_STYLES: [Longhand; 4] = [
    Longhand::BorderTopStyle,
    Longhand::BorderRightStyle,
    Longhand::BorderBottomStyle,
    Longhand::BorderLeftStyle,
];
const INSETS: [Longhand; 4] = [
    Longhand::Top,
    Longhand::Right,
    Longhand::Bottom,
    Longhand::Left,
];
const FONT: [Longhand; 5] = [
    Longhand::FontStyle,
    Longhand::FontWeight,
    Longhand::FontSize,
    Longhand::LineHeight,
    Longhand::FontFamily,
];
const BORDER_COLORS: [Longhand; 4] = [
    Longhand::BorderTopColor,
    Longhand::BorderRightColor,
    Longhand::BorderBottomColor,
    Longhand::BorderLeftColor,
];

/// `width`-like specified value.
#[derive(Debug, Clone, PartialEq)]
pub enum SpecSize {
    /// `auto`
    Auto,
    /// A length or percentage.
    Length(LengthPercentage),
    /// `min-content`, `max-content`, or `fit-content` (computes to `auto`
    /// plus [`ComputedStyle::width_content`](crate::ComputedStyle)).
    Content(ContentSize),
}

/// `max-width`-like specified value.
#[derive(Debug, Clone, PartialEq)]
pub enum SpecMaxSize {
    /// `none`
    None,
    /// A length or percentage.
    Length(LengthPercentage),
}

/// Specified `flex-basis`.
#[derive(Debug, Clone, PartialEq)]
pub enum SpecFlexBasis {
    /// `auto`
    Auto,
    /// `content`
    Content,
    /// A non-negative length or percentage.
    Length(LengthPercentage),
}

/// Specified `font-size`.
#[derive(Debug, Clone, PartialEq)]
pub enum FontSizeSpec {
    /// A length (em/% relative to the parent's font size).
    Length(LengthPercentage),
    /// An absolute-size keyword, already mapped to pixels.
    Absolute(f32),
    /// `smaller`
    Smaller,
    /// `larger`
    Larger,
}

/// Specified `font-weight`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontWeightSpec {
    /// A number or `normal`/`bold`.
    Absolute(u16),
    /// `bolder`
    Bolder,
    /// `lighter`
    Lighter,
}

/// Specified `line-height`.
#[derive(Debug, Clone, PartialEq)]
pub enum LineHeightSpec {
    /// `normal`
    Normal,
    /// A unitless number.
    Number(f32),
    /// A length or percentage (of the element's font size).
    Length(LengthPercentage),
}

/// A specified value for some longhand, before computation.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `inherit`
    Inherit,
    /// `initial`
    Initial,
    /// `unset`
    Unset,
    /// For `display`.
    Display(Display),
    /// For `width`, `height`, `min-*`, `margin-*`.
    Size(SpecSize),
    /// For `max-*`.
    MaxSize(SpecMaxSize),
    /// For `padding-*`.
    LengthPct(LengthPercentage),
    /// For `border-*-width`: a length (possibly `calc()`), never a
    /// percentage.
    Length(LengthPercentage),
    /// For `color`, `background-color`, `border-*-color`.
    Color(ColorValue),
    /// For `border-*-style`.
    BorderStyle(BorderStyle),
    /// For `font-size`.
    FontSize(FontSizeSpec),
    /// For `font-family`.
    FontFamily(Vec<String>),
    /// For `font-weight`.
    FontWeight(FontWeightSpec),
    /// For `font-style`.
    FontStyle(FontStyle),
    /// For `line-height`.
    LineHeight(LineHeightSpec),
    /// For `text-align`.
    TextAlign(TextAlign),
    /// For `white-space`.
    WhiteSpace(WhiteSpace),
    /// For `text-decoration-line`.
    TextDecoration(TextDecoration),
    /// For `flex-direction`.
    FlexDirection(FlexDirection),
    /// For `flex-wrap`.
    FlexWrap(FlexWrap),
    /// For `justify-content`.
    JustifyContent(JustifyContent),
    /// For `align-items`.
    AlignItems(AlignItems),
    /// For `align-self`; `None` is `auto`.
    AlignSelf(Option<AlignItems>),
    /// For `align-content`.
    AlignContent(AlignContent),
    /// For `flex-grow` and `flex-shrink`: a non-negative number.
    Number(f32),
    /// For `flex-basis`.
    FlexBasis(SpecFlexBasis),
    /// For `order`.
    Integer(i32),
    /// For `box-sizing`.
    BoxSizing(BoxSizing),
    /// For `position`.
    Position(Position),
    /// For `z-index`; `None` is `auto`.
    ZIndex(Option<i32>),
    /// For `visibility`.
    Visibility(Visibility),
    /// For `opacity`: a number (`50%` is `0.5`), clamped when computed.
    Opacity(f32),
    /// For `overflow-x` and `overflow-y`.
    Overflow(Overflow),
    /// For `clip-path`.
    ClipPath(SpecClipPath),
    /// For `clip`; `None` is `auto`.
    Clip(Option<SpecClipRect>),
    /// For `text-overflow`.
    TextOverflow(TextOverflow),
    /// For `content`.
    Content(crate::content::Content),
    /// For `counter-reset`, `counter-increment` and `counter-set`.
    Counters(Vec<(String, i32)>),
    /// For `grid-template-columns` and `-rows`.
    TrackList(Arc<crate::grid::TrackList<LengthPercentage>>),
    /// For `grid-template-areas`.
    GridAreas(Option<Arc<crate::grid::GridAreas>>),
    /// For `grid-auto-columns` and `-rows`.
    AutoTracks(Arc<Vec<crate::grid::TrackSize<LengthPercentage>>>),
    /// For `grid-auto-flow`.
    AutoFlow(crate::grid::GridAutoFlow),
    /// For `grid-row-start` and the other placement lines.
    GridLine(crate::grid::GridLine),
    /// For `justify-items`.
    JustifyItems(AlignItems),
    /// For `justify-self`; `None` is `auto`.
    JustifySelf(Option<AlignItems>),
    /// For the `border-*-radius` longhands.
    Radius(crate::visual::Radius<LengthPercentage>),
    /// For `box-shadow`.
    BoxShadow(Arc<Vec<crate::visual::Shadow<Length, ColorValue>>>),
    /// `filter`
    Filter(Arc<Vec<crate::visual::Filter<Length, ColorValue>>>),
    /// For `background-image`.
    BackgroundImages(Arc<Vec<crate::visual::BackgroundImage<LengthPercentage, ColorValue>>>),
    /// For `background-repeat`.
    BackgroundRepeats(Arc<Vec<(crate::visual::Repeat, crate::visual::Repeat)>>),
    /// For `background-position`.
    BackgroundPositions(Arc<Vec<(LengthPercentage, LengthPercentage)>>),
    /// For `background-size`.
    BackgroundSizes(Arc<Vec<crate::visual::BackgroundSize<LengthPercentage>>>),
    /// For `background-clip`.
    BackgroundClips(Arc<Vec<crate::visual::BackgroundClip>>),
    /// For `vertical-align` keywords.
    VerticalAlign(crate::visual::VerticalAlign),
    /// For `vertical-align: <length-percentage>` (percentages of the line
    /// height).
    VerticalAlignLength(LengthPercentage),
    /// For `text-transform`.
    TextTransform(crate::visual::TextTransform),
    /// For `letter-spacing` and `word-spacing`; `None` is `normal`.
    Spacing(Option<Length>),
    /// For `font-feature-settings`: OpenType tags and values (`normal`
    /// is empty).
    FontFeatures(Arc<Vec<([u8; 4], u32)>>),
    /// For `overflow-wrap` (`anywhere`/`break-word`) and `word-break`
    /// (`break-all`).
    Flag(bool),
    /// For `cursor`.
    Cursor(crate::visual::Cursor),
    /// For `list-style-type`.
    ListStyleType(crate::content::CounterStyle),
    /// For `float`.
    Float(crate::computed::Float),
    /// For `clear`.
    Clear(crate::computed::Clear),
    /// For `border-collapse`.
    BorderCollapse(crate::computed::BorderCollapse),
    /// For `border-spacing`: horizontal and vertical.
    Spacing2(LengthPercentage, LengthPercentage),
    /// For `caption-side`.
    CaptionSide(crate::computed::CaptionSide),
    /// For `table-layout`.
    TableLayout(crate::computed::TableLayout),
    /// `scroll-snap-type`.
    ScrollSnapType(crate::computed::ScrollSnapType),
    /// `scroll-snap-align`.
    ScrollSnapAlign(crate::computed::ScrollSnapAlign),
    /// For `transform`.
    Transform(Arc<Vec<crate::transform::TransformFn<LengthPercentage>>>),
    /// For `transform-origin`.
    Origin(LengthPercentage, LengthPercentage),
    /// For `translate`, `rotate` and `scale`: one function, or `none`.
    TransformPart(Option<crate::transform::TransformFn<LengthPercentage>>),
    /// For `animation-name` and `transition-property`; `None` is `none`.
    Names(Arc<Vec<Option<Arc<str>>>>),
    /// For durations and delays, in seconds.
    Times(Arc<Vec<f32>>),
    /// For timing functions.
    Easings(Arc<Vec<crate::animation::Easing>>),
    /// For `animation-iteration-count`.
    Counts(Arc<Vec<f32>>),
    /// For `animation-direction`.
    Directions(Arc<Vec<crate::animation::AnimationDirection>>),
    /// For `animation-fill-mode`.
    FillModes(Arc<Vec<crate::animation::FillMode>>),
    /// For `animation-play-state`: whether paused.
    PlayStates(Arc<Vec<bool>>),
    /// For `container-type`.
    ContainerType(crate::computed::ContainerType),
    /// For `container-name`: the names (empty for `none`).
    Idents(Arc<Vec<String>>),
    /// A longhand value containing `var()`, parsed after substitution at
    /// computed-value time.
    Unparsed(Arc<[ComponentValue]>),
    /// One longhand of a shorthand whose value contains `var()`. The
    /// shorthand is expanded after substitution.
    PendingShorthand(Arc<PendingShorthand>),
}

/// A shorthand declaration waiting for `var()` substitution.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingShorthand {
    /// The shorthand's name, such as `margin`.
    pub name: String,
    /// Its value, `var()` calls included.
    pub value: Arc<[ComponentValue]>,
}

/// A `circle()`/`ellipse()` radius as specified.
#[derive(Debug, Clone, PartialEq)]
pub enum SpecRadius {
    /// A length or percentage.
    Length(LengthPercentage),
    /// `closest-side`
    ClosestSide,
    /// `farthest-side`
    FarthestSide,
}

/// `clip-path` as specified: a basic shape or `none`. `url()` and
/// `path()` references are accepted and treated as `none`.
#[derive(Debug, Clone, PartialEq)]
pub enum SpecClipPath {
    /// `none`
    None,
    /// `inset()` (and `rect()`, converted): top, right, bottom, left.
    Inset([LengthPercentage; 4]),
    /// `inset()` with `round` corner radii (top-left, top-right,
    /// bottom-right, bottom-left).
    InsetRound([LengthPercentage; 4], [LengthPercentage; 4]),
    /// `circle()`
    Circle {
        /// The radius.
        radius: SpecRadius,
        /// The centre.
        center: (LengthPercentage, LengthPercentage),
    },
    /// `ellipse()`
    Ellipse {
        /// The radii.
        radii: (SpecRadius, SpecRadius),
        /// The centre.
        center: (LengthPercentage, LengthPercentage),
    },
    /// `polygon()`
    Polygon(Vec<(LengthPercentage, LengthPercentage)>),
}

/// `clip: rect(top, right, bottom, left)`; `None` sides are `auto`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpecClipRect {
    /// Top, right, bottom, left.
    pub sides: [Option<Length>; 4],
}

/// A longhand with its specified value.
#[derive(Debug, Clone, PartialEq)]
pub struct PropertyDeclaration {
    /// The property.
    pub longhand: Longhand,
    /// Its value.
    pub value: Value,
}

/// Turn a parsed declaration into longhand declarations, expanding
/// shorthands. Returns an empty vector for unknown properties or invalid
/// values, which is how CSS ignores them.
///
/// Custom properties (`--name`) are not longhands and give an empty
/// vector; the cascade handles them separately. A value containing
/// `var()` gives [`Value::Unparsed`] or [`Value::PendingShorthand`]
/// longhands, resolved per element.
pub fn parse_declaration(decl: &Declaration) -> Vec<PropertyDeclaration> {
    let v = &decl.value;
    if v.is_empty() || decl.name.starts_with("--") {
        return Vec::new();
    }
    // A logical property that is one physical property in horizontal,
    // left-to-right text is parsed as that property.
    // `-webkit-` (and `-moz-`) prefixed spellings of properties Luma has.
    for prefix in ["-webkit-", "-moz-"] {
        if let Some(plain) = decl.name.strip_prefix(prefix)
            && (Longhand::from_name(plain).is_some()
                || shorthand_longhands(plain).is_some()
                || logical_alias(plain).is_some())
        {
            let mut d = decl.clone();
            d.name = plain.to_owned();
            return parse_declaration(&d);
        }
    }
    if let Some(physical) = logical_alias(&decl.name) {
        let mut d = decl.clone();
        d.name = physical.to_owned();
        return parse_declaration(&d);
    }

    if crate::custom::contains_var(v) {
        if let Some(longhand) = Longhand::from_name(&decl.name) {
            return vec![PropertyDeclaration {
                longhand,
                value: Value::Unparsed(v.as_slice().into()),
            }];
        }
        let Some(longhands) = shorthand_longhands(&decl.name) else {
            return Vec::new();
        };
        let pending = Arc::new(PendingShorthand {
            name: decl.name.clone(),
            value: v.as_slice().into(),
        });
        return longhands
            .iter()
            .map(|&longhand| PropertyDeclaration {
                longhand,
                value: Value::PendingShorthand(pending.clone()),
            })
            .collect();
    }

    parse_declaration_value(&decl.name, v)
}

/// Parse a longhand from a value with `var()` already substituted and
/// top-level whitespace removed. `None` if the value is invalid.
pub(crate) fn parse_substituted_longhand(lh: Longhand, v: &[ComponentValue]) -> Option<Value> {
    if v.is_empty() {
        return None;
    }
    parse_longhand(lh, v)
}

/// The longhands a shorthand sets, in the order `parse_declaration`
/// emits them.
pub(crate) fn shorthand_longhands(name: &str) -> Option<&'static [Longhand]> {
    use Longhand as L;
    const BORDER: [Longhand; 12] = [
        L::BorderTopWidth,
        L::BorderTopStyle,
        L::BorderTopColor,
        L::BorderRightWidth,
        L::BorderRightStyle,
        L::BorderRightColor,
        L::BorderBottomWidth,
        L::BorderBottomStyle,
        L::BorderBottomColor,
        L::BorderLeftWidth,
        L::BorderLeftStyle,
        L::BorderLeftColor,
    ];
    Some(match name {
        "margin" => &MARGINS,
        "padding" => &PADDINGS,
        "border-width" => &BORDER_WIDTHS,
        "border-style" => &BORDER_STYLES,
        "border-color" => &BORDER_COLORS,
        "border" => &BORDER,
        "border-top" => &BORDER[0..3],
        "border-right" => &BORDER[3..6],
        "border-bottom" => &BORDER[6..9],
        "border-left" => &BORDER[9..12],
        "background" => &[
            L::BackgroundColor,
            L::BackgroundImage,
            L::BackgroundRepeat,
            L::BackgroundPosition,
            L::BackgroundSize,
            L::BackgroundClip,
        ],
        "border-radius" => &[
            L::BorderTopLeftRadius,
            L::BorderTopRightRadius,
            L::BorderBottomRightRadius,
            L::BorderBottomLeftRadius,
        ],
        "outline" => &[L::OutlineWidth, L::OutlineStyle, L::OutlineColor],
        "list-style" => &[L::ListStyleType],
        "text-decoration" => &[L::TextDecorationLine],
        "flex" => &[L::FlexGrow, L::FlexShrink, L::FlexBasis],
        "flex-flow" => &[L::FlexDirection, L::FlexWrap],
        "text-wrap" => &[L::TextWrapStyle, L::WhiteSpace],
        "gap" | "grid-gap" => &[L::RowGap, L::ColumnGap],
        "font" => &FONT,
        "inset" => &INSETS,
        "grid-row" => &[L::GridRowStart, L::GridRowEnd],
        "grid-column" => &[L::GridColumnStart, L::GridColumnEnd],
        "grid-area" => &[
            L::GridRowStart,
            L::GridColumnStart,
            L::GridRowEnd,
            L::GridColumnEnd,
        ],
        "grid-template" => &[
            L::GridTemplateRows,
            L::GridTemplateColumns,
            L::GridTemplateAreas,
        ],
        "grid" => &[
            L::GridTemplateRows,
            L::GridTemplateColumns,
            L::GridTemplateAreas,
            L::GridAutoRows,
            L::GridAutoColumns,
            L::GridAutoFlow,
        ],
        "place-items" => &[L::AlignItems, L::JustifyItems],
        "place-self" => &[L::AlignSelf, L::JustifySelf],
        "place-content" => &[L::AlignContent, L::JustifyContent],
        "overflow" => &[L::OverflowX, L::OverflowY],
        "scroll-padding" => &SCROLL_PADDINGS,
        "scroll-padding-inline" => &[L::ScrollPaddingLeft, L::ScrollPaddingRight],
        "scroll-padding-block" => &[L::ScrollPaddingTop, L::ScrollPaddingBottom],
        "padding-inline" => &[L::PaddingLeft, L::PaddingRight],
        "padding-block" => &[L::PaddingTop, L::PaddingBottom],
        "margin-inline" => &[L::MarginLeft, L::MarginRight],
        "margin-block" => &[L::MarginTop, L::MarginBottom],
        "inset-inline" => &[L::Left, L::Right],
        "inset-block" => &[L::Top, L::Bottom],
        "border-inline-width" => &[L::BorderLeftWidth, L::BorderRightWidth],
        "border-block-width" => &[L::BorderTopWidth, L::BorderBottomWidth],
        "border-inline-style" => &[L::BorderLeftStyle, L::BorderRightStyle],
        "border-block-style" => &[L::BorderTopStyle, L::BorderBottomStyle],
        "border-inline-color" => &[L::BorderLeftColor, L::BorderRightColor],
        "border-block-color" => &[L::BorderTopColor, L::BorderBottomColor],
        "border-inline" => &[
            L::BorderLeftWidth,
            L::BorderLeftStyle,
            L::BorderLeftColor,
            L::BorderRightWidth,
            L::BorderRightStyle,
            L::BorderRightColor,
        ],
        "border-block" => &[
            L::BorderTopWidth,
            L::BorderTopStyle,
            L::BorderTopColor,
            L::BorderBottomWidth,
            L::BorderBottomStyle,
            L::BorderBottomColor,
        ],
        "animation" => &[
            L::AnimationName,
            L::AnimationDuration,
            L::AnimationTimingFunction,
            L::AnimationDelay,
            L::AnimationIterationCount,
            L::AnimationDirection,
            L::AnimationFillMode,
            L::AnimationPlayState,
        ],
        "container" => &[L::ContainerName, L::ContainerType],
        "mask" => &[L::MaskImage, L::MaskRepeat, L::MaskPosition, L::MaskSize],
        "transition" => &[
            L::TransitionProperty,
            L::TransitionDuration,
            L::TransitionTimingFunction,
            L::TransitionDelay,
        ],
        _ => return None,
    })
}

/// Parse a declaration's value (no `var()`) into longhands.
pub(crate) fn parse_declaration_value(
    name: &str,
    v: &[ComponentValue],
) -> Vec<PropertyDeclaration> {
    if v.is_empty() {
        return Vec::new();
    }
    if let Some(lh) = Longhand::from_name(name) {
        return parse_longhand(lh, v)
            .map(|value| {
                vec![PropertyDeclaration {
                    longhand: lh,
                    value,
                }]
            })
            .unwrap_or_default();
    }

    match name {
        "margin" => expand_box(v, MARGINS, |cv| parse_size(cv).map(Value::Size)),
        "padding" => expand_box(v, PADDINGS, |cv| {
            LengthPercentage::parse(cv).map(Value::LengthPct)
        }),
        "border-width" => expand_box(v, BORDER_WIDTHS, |cv| {
            parse_border_width(cv).map(Value::Length)
        }),
        "border-style" => expand_box(v, BORDER_STYLES, |cv| {
            parse_border_style(cv).map(Value::BorderStyle)
        }),
        "border-color" => expand_box(v, BORDER_COLORS, |cv| {
            luma_css::Color::parse(cv).map(Value::Color)
        }),
        "border" => expand_border(v, &[0, 1, 2, 3]),
        "border-top" => expand_border(v, &[0]),
        "border-right" => expand_border(v, &[1]),
        "border-bottom" => expand_border(v, &[2]),
        "border-left" => expand_border(v, &[3]),
        "background" => expand_background(v),
        "border-radius" => expand_border_radius(v),
        "outline" => expand_outline(v),
        "list-style" => expand_list_style(v),
        "text-decoration" => expand_text_decoration(v),
        "flex" => expand_flex(v),
        "flex-flow" => expand_flex_flow(v),
        // shortcut: `text-wrap: wrap` leaves `white-space: nowrap` as it is,
        // until wrapping and collapsing are properties of their own
        "text-wrap" | "text-wrap-mode" => match v {
            [cv] if ident(cv).as_deref() == Some("nowrap") => {
                parse_declaration_value("white-space", v)
            }
            [cv] if ident(cv).as_deref() == Some("wrap") => Vec::new(),
            _ => parse_declaration_value("text-wrap-style", v),
        },
        "gap" | "grid-gap" => expand_gap(v),
        "font" => expand_font(v),
        "inset" => expand_box(v, INSETS, |cv| parse_size(cv).map(Value::Size)),
        "grid-row" => expand_grid_lines(v, &[Longhand::GridRowStart, Longhand::GridRowEnd]),
        "grid-column" => {
            expand_grid_lines(v, &[Longhand::GridColumnStart, Longhand::GridColumnEnd])
        }
        "grid-area" => expand_grid_lines(
            v,
            &[
                Longhand::GridRowStart,
                Longhand::GridColumnStart,
                Longhand::GridRowEnd,
                Longhand::GridColumnEnd,
            ],
        ),
        "grid-template" => expand_grid_template(v, false),
        "grid" => expand_grid_template(v, true),
        "place-items" => expand_place(v, Longhand::AlignItems, Longhand::JustifyItems),
        "place-self" => expand_place(v, Longhand::AlignSelf, Longhand::JustifySelf),
        "place-content" => expand_place(v, Longhand::AlignContent, Longhand::JustifyContent),
        "overflow" => expand_overflow(v),
        "animation" => match css_wide(v) {
            Some(w) => shorthand_longhands("animation")
                .unwrap_or(&[])
                .iter()
                .map(|&longhand| PropertyDeclaration {
                    longhand,
                    value: w.clone(),
                })
                .collect(),
            None => crate::animation::expand_animation(v),
        },
        "container" => expand_container(v),
        // A mask layer has the syntax of a background layer.
        "mask" => expand_background(v)
            .into_iter()
            .filter_map(|d| {
                let longhand = match d.longhand {
                    Longhand::BackgroundImage => Longhand::MaskImage,
                    Longhand::BackgroundRepeat => Longhand::MaskRepeat,
                    Longhand::BackgroundPosition => Longhand::MaskPosition,
                    Longhand::BackgroundSize => Longhand::MaskSize,
                    _ => return None,
                };
                Some(PropertyDeclaration {
                    longhand,
                    value: d.value,
                })
            })
            .collect(),
        // `auto` (the initial value) is zero here.
        "scroll-padding" => expand_box(v, SCROLL_PADDINGS, |cv| {
            if ident(cv).as_deref() == Some("auto") {
                return Some(Value::LengthPct(LengthPercentage::Length(
                    luma_css::Length {
                        value: 0.0,
                        unit: luma_css::LengthUnit::Px,
                    },
                )));
            }
            LengthPercentage::parse(cv).map(Value::LengthPct)
        }),
        "scroll-padding-inline" => expand_pair(v, "scroll-padding-left", "scroll-padding-right"),
        "scroll-padding-block" => expand_pair(v, "scroll-padding-top", "scroll-padding-bottom"),
        "padding-inline" => expand_pair(v, "padding-left", "padding-right"),
        "padding-block" => expand_pair(v, "padding-top", "padding-bottom"),
        "margin-inline" => expand_pair(v, "margin-left", "margin-right"),
        "margin-block" => expand_pair(v, "margin-top", "margin-bottom"),
        "inset-inline" => expand_pair(v, "left", "right"),
        "inset-block" => expand_pair(v, "top", "bottom"),
        "border-inline-width" => expand_pair(v, "border-left-width", "border-right-width"),
        "border-block-width" => expand_pair(v, "border-top-width", "border-bottom-width"),
        "border-inline-style" => expand_pair(v, "border-left-style", "border-right-style"),
        "border-block-style" => expand_pair(v, "border-top-style", "border-bottom-style"),
        "border-inline-color" => expand_pair(v, "border-left-color", "border-right-color"),
        "border-block-color" => expand_pair(v, "border-top-color", "border-bottom-color"),
        "border-inline" => [
            parse_declaration_value("border-left", v),
            parse_declaration_value("border-right", v),
        ]
        .concat(),
        "border-block" => [
            parse_declaration_value("border-top", v),
            parse_declaration_value("border-bottom", v),
        ]
        .concat(),
        "transition" => match css_wide(v) {
            Some(w) => shorthand_longhands("transition")
                .unwrap_or(&[])
                .iter()
                .map(|&longhand| PropertyDeclaration {
                    longhand,
                    value: w.clone(),
                })
                .collect(),
            None => crate::animation::expand_transition(v),
        },
        _ => Vec::new(),
    }
}

fn parse_container_type(v: &[ComponentValue]) -> Option<crate::computed::ContainerType> {
    use crate::computed::ContainerType as T;
    let [cv] = v else {
        return None;
    };
    Some(match ident(cv)?.as_str() {
        "normal" => T::Normal,
        "size" => T::Size,
        "inline-size" => T::InlineSize,
        _ => return None,
    })
}

fn parse_container_names(v: &[ComponentValue]) -> Option<Vec<String>> {
    let names: Vec<String> = v
        .iter()
        .map(|cv| match cv {
            ComponentValue::Token(Token::Ident(n)) => Some(n.clone()),
            _ => None,
        })
        .collect::<Option<_>>()?;
    match names.as_slice() {
        [] => None,
        [n] if n.eq_ignore_ascii_case("none") => Some(Vec::new()),
        _ if names.iter().any(|n| {
            matches!(
                n.to_ascii_lowercase().as_str(),
                "none" | "and" | "or" | "not" | "initial" | "inherit" | "unset" | "default"
            )
        }) =>
        {
            None
        }
        _ => Some(names),
    }
}

/// `container: <name>+ [/ <type>]?` or `none`.
fn expand_container(v: &[ComponentValue]) -> Vec<PropertyDeclaration> {
    let (names, ty) = match css_wide(v) {
        Some(w) => (Some(w.clone()), Some(w)),
        None => {
            let slash = v
                .iter()
                .position(|cv| matches!(cv, ComponentValue::Token(Token::Delim('/'))));
            let (n, t) = match slash {
                Some(i) => (&v[..i], Some(&v[i + 1..])),
                None => (v, None),
            };
            let names = parse_container_names(n).map(|n| Value::Idents(Arc::new(n)));
            let ty = match t {
                Some(t) => parse_container_type(t).map(Value::ContainerType),
                None => Some(Value::ContainerType(crate::computed::ContainerType::Normal)),
            };
            (names, ty)
        }
    };
    let (Some(names), Some(ty)) = (names, ty) else {
        return Vec::new();
    };
    vec![
        PropertyDeclaration {
            longhand: Longhand::ContainerName,
            value: names,
        },
        PropertyDeclaration {
            longhand: Longhand::ContainerType,
            value: ty,
        },
    ]
}

/// The physical property a logical one means in horizontal,
/// left-to-right text (CSS Logical Properties 1), for those that map to
/// exactly one.
fn logical_alias(name: &str) -> Option<&'static str> {
    Some(match name {
        "inline-size" => "width",
        "block-size" => "height",
        "min-inline-size" => "min-width",
        "min-block-size" => "min-height",
        "max-inline-size" => "max-width",
        "max-block-size" => "max-height",
        "margin-inline-start" => "margin-left",
        "margin-inline-end" => "margin-right",
        "margin-block-start" => "margin-top",
        "margin-block-end" => "margin-bottom",
        "padding-inline-start" => "padding-left",
        "scroll-padding-inline-start" => "scroll-padding-left",
        "scroll-padding-inline-end" => "scroll-padding-right",
        "scroll-padding-block-start" => "scroll-padding-top",
        "scroll-padding-block-end" => "scroll-padding-bottom",
        "padding-inline-end" => "padding-right",
        "padding-block-start" => "padding-top",
        "padding-block-end" => "padding-bottom",
        "inset-inline-start" => "left",
        "inset-inline-end" => "right",
        "inset-block-start" => "top",
        "inset-block-end" => "bottom",
        "border-inline-start" => "border-left",
        "border-inline-end" => "border-right",
        "border-block-start" => "border-top",
        "border-block-end" => "border-bottom",
        "border-inline-start-width" => "border-left-width",
        "border-inline-end-width" => "border-right-width",
        "border-block-start-width" => "border-top-width",
        "border-block-end-width" => "border-bottom-width",
        "border-inline-start-style" => "border-left-style",
        "border-inline-end-style" => "border-right-style",
        "border-block-start-style" => "border-top-style",
        "border-block-end-style" => "border-bottom-style",
        "border-inline-start-color" => "border-left-color",
        "border-inline-end-color" => "border-right-color",
        "border-block-start-color" => "border-top-color",
        "border-block-end-color" => "border-bottom-color",
        "border-start-start-radius" => "border-top-left-radius",
        "border-start-end-radius" => "border-top-right-radius",
        "border-end-start-radius" => "border-bottom-left-radius",
        "border-end-end-radius" => "border-bottom-right-radius",
        _ => return None,
    })
}

/// A logical pair shorthand (`padding-inline: 1px 2px`): one value for
/// both sides, or the start then the end.
fn expand_pair(v: &[ComponentValue], start: &str, end: &str) -> Vec<PropertyDeclaration> {
    if let Some(w) = css_wide(v) {
        return [start, end]
            .iter()
            .filter_map(|n| Longhand::from_name(n))
            .map(|longhand| PropertyDeclaration {
                longhand,
                value: w.clone(),
            })
            .collect();
    }
    let parts: Vec<&ComponentValue> = v.iter().filter(|cv| !cv.is_whitespace()).collect();
    let (a, b) = match parts.as_slice() {
        [a] => (*a, *a),
        [a, b] => (*a, *b),
        _ => return Vec::new(),
    };
    let first = parse_declaration_value(start, std::slice::from_ref(a));
    let second = parse_declaration_value(end, std::slice::from_ref(b));
    if first.is_empty() || second.is_empty() {
        return Vec::new();
    }
    [first, second].concat()
}

fn css_wide(v: &[ComponentValue]) -> Option<Value> {
    if v.len() != 1 {
        return None;
    }
    match v[0].as_ident()?.to_ascii_lowercase().as_str() {
        "inherit" => Some(Value::Inherit),
        "initial" => Some(Value::Initial),
        "unset" => Some(Value::Unset),
        _ => None,
    }
}

fn single(v: &[ComponentValue]) -> Option<&ComponentValue> {
    (v.len() == 1).then(|| &v[0])
}

fn ident(cv: &ComponentValue) -> Option<String> {
    cv.as_ident().map(str::to_ascii_lowercase)
}

fn parse_longhand(lh: Longhand, v: &[ComponentValue]) -> Option<Value> {
    if let Some(w) = css_wide(v) {
        return Some(w);
    }
    use Longhand as L;
    match lh {
        L::Display => parse_display(single(v)?).map(Value::Display),
        L::Width | L::Height | L::MinWidth | L::MinHeight => {
            parse_size(single(v)?).map(Value::Size)
        }
        L::MaxWidth | L::MaxHeight => parse_max_size(single(v)?).map(Value::MaxSize),
        L::MarginTop | L::MarginRight | L::MarginBottom | L::MarginLeft => {
            parse_size(single(v)?).map(Value::Size)
        }
        L::PaddingTop | L::PaddingRight | L::PaddingBottom | L::PaddingLeft | L::TextIndent => {
            LengthPercentage::parse(single(v)?).map(Value::LengthPct)
        }
        L::ScrollPaddingTop
        | L::ScrollPaddingRight
        | L::ScrollPaddingBottom
        | L::ScrollPaddingLeft => {
            let cv = single(v)?;
            if ident(cv).as_deref() == Some("auto") {
                return Some(Value::LengthPct(LengthPercentage::Length(
                    luma_css::Length {
                        value: 0.0,
                        unit: luma_css::LengthUnit::Px,
                    },
                )));
            }
            LengthPercentage::parse(cv).map(Value::LengthPct)
        }
        L::BorderTopWidth | L::BorderRightWidth | L::BorderBottomWidth | L::BorderLeftWidth => {
            parse_border_width(single(v)?).map(Value::Length)
        }
        L::BorderTopStyle | L::BorderRightStyle | L::BorderBottomStyle | L::BorderLeftStyle => {
            parse_border_style(single(v)?).map(Value::BorderStyle)
        }
        L::BorderTopColor
        | L::BorderRightColor
        | L::BorderBottomColor
        | L::BorderLeftColor
        | L::Color
        | L::TextFillColor
        | L::BackgroundColor => luma_css::Color::parse(single(v)?).map(Value::Color),
        L::FontSize => parse_font_size(single(v)?).map(Value::FontSize),
        L::FontFamily => parse_font_family(v).map(Value::FontFamily),
        L::FontWeight => parse_font_weight(single(v)?).map(Value::FontWeight),
        L::FontStyle => parse_font_style(single(v)?).map(Value::FontStyle),
        L::LineHeight => parse_line_height(single(v)?).map(Value::LineHeight),
        L::TextAlign => parse_text_align(single(v)?).map(Value::TextAlign),
        L::WhiteSpace => parse_white_space(single(v)?).map(Value::WhiteSpace),
        L::TextDecorationLine => parse_text_decoration_line(v).map(Value::TextDecoration),
        L::FlexDirection => parse_flex_direction(single(v)?).map(Value::FlexDirection),
        L::FlexWrap => parse_flex_wrap(single(v)?).map(Value::FlexWrap),
        L::JustifyContent => parse_justify_content(v).map(Value::JustifyContent),
        L::AlignItems => parse_align_items(v).map(Value::AlignItems),
        L::AlignSelf => match single(v).and_then(ident).as_deref() {
            Some("auto") => Some(Value::AlignSelf(None)),
            _ => parse_align_items(v).map(|a| Value::AlignSelf(Some(a))),
        },
        L::AlignContent => parse_align_content(v).map(Value::AlignContent),
        L::FlexGrow | L::FlexShrink => parse_flex_factor(single(v)?).map(Value::Number),
        L::FlexBasis => parse_flex_basis(single(v)?).map(Value::FlexBasis),
        L::Order => parse_integer(single(v)?).map(Value::Integer),
        L::RowGap | L::ColumnGap => parse_gap(single(v)?).map(Value::LengthPct),
        L::Top | L::Right | L::Bottom | L::Left => parse_size(single(v)?).map(Value::Size),
        L::Position => Some(Value::Position(match ident(single(v)?)?.as_str() {
            "static" => Position::Static,
            "relative" => Position::Relative,
            "absolute" => Position::Absolute,
            "fixed" => Position::Fixed,
            "sticky" | "-webkit-sticky" => Position::Sticky,
            _ => return None,
        })),
        L::ZIndex => {
            let cv = single(v)?;
            if ident(cv).as_deref() == Some("auto") {
                Some(Value::ZIndex(None))
            } else {
                parse_integer(cv).map(|z| Value::ZIndex(Some(z)))
            }
        }
        L::Visibility => Some(Value::Visibility(match ident(single(v)?)?.as_str() {
            "visible" => Visibility::Visible,
            "hidden" => Visibility::Hidden,
            "collapse" => Visibility::Collapse,
            _ => return None,
        })),
        L::Opacity => {
            let cv = single(v)?;
            match cv {
                ComponentValue::Token(Token::Percentage(p)) => Some(Value::Opacity(p / 100.0)),
                _ => parse_number(cv).map(Value::Opacity),
            }
        }
        L::OverflowX | L::OverflowY => parse_overflow(single(v)?).map(Value::Overflow),
        L::ClipPath => parse_clip_path(v).map(Value::ClipPath),
        L::Clip => parse_clip_rect(single(v)?).map(Value::Clip),
        L::TextOverflow => Some(Value::TextOverflow(match ident(single(v)?)?.as_str() {
            "clip" => TextOverflow::Clip,
            "ellipsis" => TextOverflow::Ellipsis,
            _ => return None,
        })),
        L::GridTemplateColumns | L::GridTemplateRows => {
            crate::grid::parse_track_list(v).map(|t| Value::TrackList(Arc::new(t)))
        }
        L::GridTemplateAreas => {
            crate::grid::parse_areas(v).map(|a| Value::GridAreas(a.map(Arc::new)))
        }
        L::GridAutoColumns | L::GridAutoRows => {
            crate::grid::parse_auto_tracks(v).map(|t| Value::AutoTracks(Arc::new(t)))
        }
        L::GridAutoFlow => crate::grid::parse_auto_flow(v).map(Value::AutoFlow),
        L::GridRowStart | L::GridRowEnd | L::GridColumnStart | L::GridColumnEnd => {
            let refs: Vec<&ComponentValue> = v.iter().collect();
            crate::grid::parse_grid_line(&refs).map(Value::GridLine)
        }
        L::JustifyItems => parse_justify_items(v).map(Value::JustifyItems),
        L::JustifySelf => match single(v).and_then(ident).as_deref() {
            Some("auto") => Some(Value::JustifySelf(None)),
            _ => parse_justify_items(v).map(|a| Value::JustifySelf(Some(a))),
        },
        L::BorderTopLeftRadius
        | L::BorderTopRightRadius
        | L::BorderBottomRightRadius
        | L::BorderBottomLeftRadius => crate::visual::parse_radius(v).map(Value::Radius),
        L::BoxShadow => crate::visual::parse_box_shadow(v).map(|s| Value::BoxShadow(Arc::new(s))),
        L::Appearance => Some(Value::Flag(ident(single(v)?)?.as_str() == "none")),
        L::BackgroundImage | L::MaskImage => crate::visual::layers(v)
            .into_iter()
            .map(|l| match l {
                [cv] => crate::visual::parse_image(cv),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .map(|i| Value::BackgroundImages(Arc::new(i))),
        L::BackgroundRepeat | L::MaskRepeat => {
            per_layer(v, crate::visual::parse_repeat).map(|r| Value::BackgroundRepeats(Arc::new(r)))
        }
        L::BackgroundPosition | L::MaskPosition => per_layer(v, crate::visual::parse_position)
            .map(|r| Value::BackgroundPositions(Arc::new(r))),
        L::BackgroundSize | L::MaskSize => {
            per_layer(v, crate::visual::parse_size).map(|r| Value::BackgroundSizes(Arc::new(r)))
        }
        L::BackgroundClip => per_layer(v, |l| match l {
            [cv] => crate::visual::parse_clip(cv),
            _ => None,
        })
        .map(|r| Value::BackgroundClips(Arc::new(r))),
        L::VerticalAlign => {
            let cv = single(v)?;
            use crate::visual::VerticalAlign as VA;
            match ident(cv).as_deref() {
                Some(kw) => Some(Value::VerticalAlign(match kw {
                    "baseline" => VA::Baseline,
                    "sub" => VA::Sub,
                    "super" => VA::Super,
                    "text-top" => VA::TextTop,
                    "text-bottom" => VA::TextBottom,
                    "middle" => VA::Middle,
                    "top" => VA::Top,
                    "bottom" => VA::Bottom,
                    _ => return None,
                })),
                None => LengthPercentage::parse(cv).map(Value::VerticalAlignLength),
            }
        }
        L::TextTransform => {
            use crate::visual::TextTransform as T;
            Some(Value::TextTransform(match ident(single(v)?)?.as_str() {
                "none" => T::None,
                "uppercase" => T::Uppercase,
                "lowercase" => T::Lowercase,
                "capitalize" => T::Capitalize,
                _ => return None,
            }))
        }
        L::FontFeatureSettings => parse_font_features(v).map(|f| Value::FontFeatures(Arc::new(f))),
        L::TextUnderlineOffset => parse_size(single(v)?).map(Value::Size),
        L::BackdropFilter => parse_backdrop_blur(v).map(Value::Spacing),
        L::Filter => crate::visual::parse_filter(v).map(|f| Value::Filter(Arc::new(f))),
        L::LetterSpacing | L::WordSpacing => {
            let cv = single(v)?;
            if ident(cv).as_deref() == Some("normal") {
                Some(Value::Spacing(None))
            } else {
                Length::parse(cv).map(|l| Value::Spacing(Some(l)))
            }
        }
        L::OverflowWrap => match ident(single(v)?)?.as_str() {
            "normal" => Some(Value::Flag(false)),
            "anywhere" | "break-word" => Some(Value::Flag(true)),
            _ => None,
        },
        L::TextWrapStyle => match ident(single(v)?)?.as_str() {
            "balance" => Some(Value::Flag(true)),
            "auto" | "pretty" | "stable" => Some(Value::Flag(false)),
            _ => None,
        },
        L::WordBreak => match ident(single(v)?)?.as_str() {
            "normal" | "keep-all" | "break-word" | "auto-phrase" => Some(Value::Flag(false)),
            "break-all" => Some(Value::Flag(true)),
            _ => None,
        },
        L::OutlineWidth => parse_border_width(single(v)?).map(Value::Length),
        L::OutlineStyle => crate::visual::parse_outline_style(single(v)?).map(Value::BorderStyle),
        L::OutlineColor => {
            let cv = single(v)?;
            if ident(cv).as_deref() == Some("invert") {
                Some(Value::Color(ColorValue::CurrentColor))
            } else {
                luma_css::Color::parse(cv).map(Value::Color)
            }
        }
        L::OutlineOffset => LengthPercentage::parse_length(single(v)?).map(Value::Length),
        L::Cursor => crate::visual::parse_cursor(v).map(Value::Cursor),
        L::ListStyleType => {
            crate::visual::parse_list_style_type(single(v)?).map(Value::ListStyleType)
        }
        L::Float => {
            use crate::computed::Float as F;
            Some(Value::Float(match ident(single(v)?)?.as_str() {
                "none" => F::None,
                "left" | "inline-start" => F::Left,
                "right" | "inline-end" => F::Right,
                _ => return None,
            }))
        }
        L::Clear => {
            use crate::computed::Clear as C;
            Some(Value::Clear(match ident(single(v)?)?.as_str() {
                "none" => C::None,
                "left" | "inline-start" => C::Left,
                "right" | "inline-end" => C::Right,
                "both" => C::Both,
                _ => return None,
            }))
        }
        L::BorderCollapse => {
            use crate::computed::BorderCollapse as B;
            Some(Value::BorderCollapse(match ident(single(v)?)?.as_str() {
                "separate" => B::Separate,
                "collapse" => B::Collapse,
                _ => return None,
            }))
        }
        L::BorderSpacing => {
            let parts: Vec<&ComponentValue> = v
                .iter()
                .filter(|c| !matches!(c, ComponentValue::Token(luma_css::Token::Whitespace)))
                .collect();
            let len =
                |c: &ComponentValue| LengthPercentage::parse_length(c).filter(|l| !l.is_negative());
            match parts.as_slice() {
                [a] => {
                    let a = len(a)?;
                    Some(Value::Spacing2(a.clone(), a))
                }
                [a, b] => Some(Value::Spacing2(len(a)?, len(b)?)),
                _ => None,
            }
        }
        L::CaptionSide => {
            use crate::computed::CaptionSide as S;
            Some(Value::CaptionSide(match ident(single(v)?)?.as_str() {
                "top" => S::Top,
                "bottom" => S::Bottom,
                _ => return None,
            }))
        }
        L::AnimationName
        | L::AnimationDuration
        | L::AnimationTimingFunction
        | L::AnimationDelay
        | L::AnimationIterationCount
        | L::AnimationDirection
        | L::AnimationFillMode
        | L::AnimationPlayState
        | L::TransitionProperty
        | L::TransitionDuration
        | L::TransitionTimingFunction
        | L::TransitionDelay => crate::animation::parse_longhand(lh, v),
        L::ContainerType => parse_container_type(v).map(Value::ContainerType),
        L::ContainerName => parse_container_names(v).map(|n| Value::Idents(Arc::new(n))),
        L::Transform => crate::transform::parse_transform(v).map(|t| Value::Transform(Arc::new(t))),
        L::TransformOrigin => crate::transform::parse_origin(v).map(|(x, y)| Value::Origin(x, y)),
        L::Translate => crate::transform::parse_translate(v).map(Value::TransformPart),
        L::Rotate => crate::transform::parse_rotate(v).map(Value::TransformPart),
        L::Scale => crate::transform::parse_scale(v).map(Value::TransformPart),
        L::ScrollSnapType => {
            use crate::computed::ScrollSnapType as T;
            let words: Vec<String> = v
                .iter()
                .filter(|c| !c.is_whitespace())
                .map(|c| c.as_ident().map(str::to_ascii_lowercase))
                .collect::<Option<_>>()?;
            let (axis, strictness) = match &words[..] {
                [a] => (a.as_str(), "proximity"),
                [a, s] => (a.as_str(), s.as_str()),
                _ => return None,
            };
            let mandatory = match strictness {
                "mandatory" => true,
                "proximity" => false,
                _ => return None,
            };
            // Writing is horizontal, so inline is x and block is y.
            let (x, y) = match axis {
                "none" if words.len() == 1 => (false, false),
                "x" | "inline" => (true, false),
                "y" | "block" => (false, true),
                "both" => (true, true),
                _ => return None,
            };
            Some(Value::ScrollSnapType(T { x, y, mandatory }))
        }
        L::ScrollSnapAlign => {
            use crate::computed::SnapAlign as A;
            let align = |w: &str| {
                Some(match w {
                    "none" => A::None,
                    "start" => A::Start,
                    "end" => A::End,
                    "center" => A::Center,
                    _ => return None,
                })
            };
            let words: Vec<String> = v
                .iter()
                .filter(|c| !c.is_whitespace())
                .map(|c| c.as_ident().map(str::to_ascii_lowercase))
                .collect::<Option<_>>()?;
            let (block, inline) = match &words[..] {
                [a] => (align(a)?, align(a)?),
                [a, b] => (align(a)?, align(b)?),
                _ => return None,
            };
            Some(Value::ScrollSnapAlign(crate::computed::ScrollSnapAlign {
                block,
                inline,
            }))
        }
        L::TableLayout => {
            use crate::computed::TableLayout as T;
            Some(Value::TableLayout(match ident(single(v)?)?.as_str() {
                "auto" => T::Auto,
                "fixed" => T::Fixed,
                _ => return None,
            }))
        }
        L::Content => crate::content::parse_content(v).map(Value::Content),
        L::CounterReset | L::CounterSet => {
            crate::content::parse_counter_list(v, 0).map(Value::Counters)
        }
        L::CounterIncrement => crate::content::parse_counter_list(v, 1).map(Value::Counters),
        L::BoxSizing => match ident(single(v)?)?.as_str() {
            "content-box" => Some(Value::BoxSizing(BoxSizing::ContentBox)),
            "border-box" => Some(Value::BoxSizing(BoxSizing::BorderBox)),
            _ => None,
        },
    }
}

// ----- individual value grammars ---------------------------------------------

fn parse_display(cv: &ComponentValue) -> Option<Display> {
    Some(match ident(cv)?.as_str() {
        "block" => Display::Block,
        "inline" => Display::Inline,
        "inline-block" => Display::InlineBlock,
        "list-item" => Display::ListItem,
        "flex" => Display::Flex,
        "inline-flex" => Display::InlineFlex,
        "grid" => Display::Grid,
        "inline-grid" => Display::InlineGrid,
        "flow-root" => Display::FlowRoot,
        "table" => Display::Table,
        "inline-table" => Display::InlineTable,
        "table-row-group" => Display::TableRowGroup,
        "table-header-group" => Display::TableHeaderGroup,
        "table-footer-group" => Display::TableFooterGroup,
        "table-row" => Display::TableRow,
        "table-column-group" => Display::TableColumnGroup,
        "table-column" => Display::TableColumn,
        "table-cell" => Display::TableCell,
        "table-caption" => Display::TableCaption,
        "contents" => Display::Contents,
        "none" => Display::None,
        _ => return None,
    })
}

/// `backdrop-filter`: `none`, or a list of filter functions of which only
/// `blur(<length>)` is drawn (the others are accepted and ignored). The
/// blur radius, or `None` without one.
fn parse_backdrop_blur(v: &[ComponentValue]) -> Option<Option<Length>> {
    let items: Vec<&ComponentValue> = v.iter().filter(|c| !c.is_whitespace()).collect();
    if let [cv] = items.as_slice()
        && ident(cv).as_deref() == Some("none")
    {
        return Some(None);
    }
    let mut blur = None;
    for cv in items {
        let ComponentValue::Function { name, args } = cv else {
            return None;
        };
        if name.eq_ignore_ascii_case("blur") {
            let arg: Vec<&ComponentValue> = args.iter().filter(|c| !c.is_whitespace()).collect();
            blur = match arg.as_slice() {
                [] => None,
                [l] => Some(Length::parse(l)?),
                _ => return None,
            };
        }
    }
    Some(blur)
}

/// `font-feature-settings`: `normal`, or a comma-separated list of
/// `"tag" [<integer> | on | off]?` (CSS Fonts 4 §6.12).
fn parse_font_features(v: &[ComponentValue]) -> Option<Vec<([u8; 4], u32)>> {
    if let [cv] = v
        && ident(cv).as_deref() == Some("normal")
    {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for part in v.split(|cv| matches!(cv, ComponentValue::Token(Token::Comma))) {
        let part: Vec<&ComponentValue> = part.iter().filter(|c| !c.is_whitespace()).collect();
        let (tag, rest) = part.split_first()?;
        let ComponentValue::Token(Token::Str(tag)) = tag else {
            return None;
        };
        let bytes: [u8; 4] = tag.as_bytes().try_into().ok()?;
        if !bytes.iter().all(|b| (0x20..=0x7e).contains(b)) {
            return None;
        }
        let value = match rest {
            [] => 1,
            [cv] => match (ident(cv).as_deref(), cv) {
                (Some("on"), _) => 1,
                (Some("off"), _) => 0,
                (
                    _,
                    ComponentValue::Token(Token::Number {
                        value,
                        is_integer: true,
                    }),
                ) if *value >= 0.0 => *value as u32,
                _ => return None,
            },
            _ => return None,
        };
        out.push((bytes, value));
    }
    Some(out)
}

fn parse_size(cv: &ComponentValue) -> Option<SpecSize> {
    match ident(cv).as_deref() {
        Some("auto") => return Some(SpecSize::Auto),
        Some("min-content" | "-webkit-min-content" | "-moz-min-content") => {
            return Some(SpecSize::Content(ContentSize::MinContent));
        }
        Some("max-content" | "-webkit-max-content" | "-moz-max-content") => {
            return Some(SpecSize::Content(ContentSize::MaxContent));
        }
        Some("fit-content" | "-webkit-fit-content" | "-moz-fit-content") => {
            return Some(SpecSize::Content(ContentSize::FitContent));
        }
        _ => {}
    }
    LengthPercentage::parse(cv).map(SpecSize::Length)
}

fn parse_max_size(cv: &ComponentValue) -> Option<SpecMaxSize> {
    if ident(cv).as_deref() == Some("none") {
        return Some(SpecMaxSize::None);
    }
    LengthPercentage::parse(cv).map(SpecMaxSize::Length)
}

fn parse_border_width(cv: &ComponentValue) -> Option<LengthPercentage> {
    let px = |v| Some(LengthPercentage::Length(Length::px(v)));
    match ident(cv).as_deref() {
        Some("thin") => px(1.0),
        Some("medium") => px(3.0),
        Some("thick") => px(5.0),
        Some(_) => None,
        None => LengthPercentage::parse_length(cv).filter(|l| !l.is_negative()),
    }
}

/// A `<number>`, or a math function of number type evaluated now
/// (numbers need no context).
fn parse_number(cv: &ComponentValue) -> Option<f32> {
    match cv {
        ComponentValue::Token(Token::Number { value, .. }) => Some(*value),
        _ if MathExpr::is_math_function(cv) => MathExpr::parse(cv)?.eval_number(),
        _ => None,
    }
}

fn parse_border_style(cv: &ComponentValue) -> Option<BorderStyle> {
    Some(match ident(cv)?.as_str() {
        "none" => BorderStyle::None,
        "hidden" => BorderStyle::Hidden,
        "solid" => BorderStyle::Solid,
        "dashed" => BorderStyle::Dashed,
        "dotted" => BorderStyle::Dotted,
        "double" => BorderStyle::Double,
        "groove" => BorderStyle::Groove,
        "ridge" => BorderStyle::Ridge,
        "inset" => BorderStyle::Inset,
        "outset" => BorderStyle::Outset,
        _ => return None,
    })
}

fn parse_font_size(cv: &ComponentValue) -> Option<FontSizeSpec> {
    if let Some(kw) = ident(cv) {
        return Some(match kw.as_str() {
            "xx-small" => FontSizeSpec::Absolute(9.0),
            "x-small" => FontSizeSpec::Absolute(10.0),
            "small" => FontSizeSpec::Absolute(13.0),
            "medium" => FontSizeSpec::Absolute(16.0),
            "large" => FontSizeSpec::Absolute(18.0),
            "x-large" => FontSizeSpec::Absolute(24.0),
            "xx-large" => FontSizeSpec::Absolute(32.0),
            "xxx-large" => FontSizeSpec::Absolute(48.0),
            "smaller" => FontSizeSpec::Smaller,
            "larger" => FontSizeSpec::Larger,
            _ => return None,
        });
    }
    LengthPercentage::parse(cv).map(FontSizeSpec::Length)
}

fn parse_font_family(v: &[ComponentValue]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for part in v.split(|cv| matches!(cv, ComponentValue::Token(Token::Comma))) {
        match part {
            [ComponentValue::Token(Token::Str(s))] => out.push(s.clone()),
            [] => return None,
            idents => {
                // Unquoted family names are a sequence of identifiers.
                let words: Option<Vec<&str>> = idents.iter().map(|cv| cv.as_ident()).collect();
                let words = words?;
                let name = words.join(" ");
                // Generic families are lowercased so layout can recognize them.
                let lower = name.to_ascii_lowercase();
                out.push(
                    if matches!(
                        lower.as_str(),
                        "serif" | "sans-serif" | "monospace" | "cursive" | "fantasy" | "system-ui"
                    ) {
                        lower
                    } else {
                        name
                    },
                );
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

fn parse_font_weight(cv: &ComponentValue) -> Option<FontWeightSpec> {
    if let Some(n) = parse_number(cv) {
        // Math functions clamp into range; plain numbers must be in it.
        let n = if MathExpr::is_math_function(cv) {
            n.clamp(1.0, 1000.0)
        } else {
            n
        };
        return (1.0..=1000.0)
            .contains(&n)
            .then_some(FontWeightSpec::Absolute(n as u16));
    }
    Some(match ident(cv)?.as_str() {
        "normal" => FontWeightSpec::Absolute(400),
        "bold" => FontWeightSpec::Absolute(700),
        "bolder" => FontWeightSpec::Bolder,
        "lighter" => FontWeightSpec::Lighter,
        _ => return None,
    })
}

fn parse_font_style(cv: &ComponentValue) -> Option<FontStyle> {
    Some(match ident(cv)?.as_str() {
        "normal" => FontStyle::Normal,
        "italic" => FontStyle::Italic,
        "oblique" => FontStyle::Oblique,
        _ => return None,
    })
}

fn parse_line_height(cv: &ComponentValue) -> Option<LineHeightSpec> {
    if ident(cv).as_deref() == Some("normal") {
        return Some(LineHeightSpec::Normal);
    }
    if let Some(n) = parse_number(cv) {
        if MathExpr::is_math_function(cv) {
            return Some(LineHeightSpec::Number(n.max(0.0)));
        }
        return (n >= 0.0).then_some(LineHeightSpec::Number(n));
    }
    LengthPercentage::parse(cv)
        .filter(|l| !l.is_negative())
        .map(LineHeightSpec::Length)
}

fn parse_text_align(cv: &ComponentValue) -> Option<TextAlign> {
    Some(match ident(cv)?.as_str() {
        "left" => TextAlign::Left,
        "right" => TextAlign::Right,
        "center" => TextAlign::Center,
        "justify" => TextAlign::Justify,
        "start" => TextAlign::Start,
        "end" => TextAlign::End,
        "-webkit-center" | "-moz-center" => TextAlign::WebkitCenter,
        "-webkit-left" | "-moz-left" => TextAlign::Left,
        "-webkit-right" | "-moz-right" => TextAlign::Right,
        _ => return None,
    })
}

fn parse_white_space(cv: &ComponentValue) -> Option<WhiteSpace> {
    Some(match ident(cv)?.as_str() {
        "normal" => WhiteSpace::Normal,
        "pre" => WhiteSpace::Pre,
        "nowrap" => WhiteSpace::Nowrap,
        "pre-wrap" => WhiteSpace::PreWrap,
        "pre-line" => WhiteSpace::PreLine,
        _ => return None,
    })
}

fn parse_text_decoration_line(v: &[ComponentValue]) -> Option<TextDecoration> {
    if v.len() == 1 && ident(&v[0]).as_deref() == Some("none") {
        return Some(TextDecoration::default());
    }
    let mut td = TextDecoration::default();
    for cv in v {
        match ident(cv)?.as_str() {
            "underline" if !td.underline => td.underline = true,
            "overline" if !td.overline => td.overline = true,
            "line-through" if !td.line_through => td.line_through = true,
            _ => return None,
        }
    }
    Some(td)
}

fn parse_flex_direction(cv: &ComponentValue) -> Option<FlexDirection> {
    Some(match ident(cv)?.as_str() {
        "row" => FlexDirection::Row,
        "row-reverse" => FlexDirection::RowReverse,
        "column" => FlexDirection::Column,
        "column-reverse" => FlexDirection::ColumnReverse,
        _ => return None,
    })
}

fn parse_flex_wrap(cv: &ComponentValue) -> Option<FlexWrap> {
    Some(match ident(cv)?.as_str() {
        "nowrap" => FlexWrap::Nowrap,
        "wrap" => FlexWrap::Wrap,
        "wrap-reverse" => FlexWrap::WrapReverse,
        _ => return None,
    })
}

/// Alignment values may carry a `safe`/`unsafe` overflow keyword first
/// (CSS Box Alignment 3 §4.4); Luma accepts and ignores it. Returns the
/// single remaining keyword.
fn alignment_keyword(v: &[ComponentValue]) -> Option<String> {
    match v {
        [kw] => ident(kw),
        [overflow, kw] if matches!(ident(overflow).as_deref(), Some("safe" | "unsafe")) => {
            ident(kw)
        }
        // `first baseline` is `baseline`.
        [first, kw]
            if ident(first).as_deref() == Some("first")
                && ident(kw).as_deref() == Some("baseline") =>
        {
            Some("baseline".to_owned())
        }
        _ => None,
    }
}

fn parse_justify_content(v: &[ComponentValue]) -> Option<JustifyContent> {
    Some(match alignment_keyword(v)?.as_str() {
        "normal" | "stretch" => JustifyContent::Normal,
        "flex-start" => JustifyContent::FlexStart,
        "flex-end" => JustifyContent::FlexEnd,
        "start" => JustifyContent::Start,
        "end" => JustifyContent::End,
        "left" => JustifyContent::Left,
        "right" => JustifyContent::Right,
        "center" => JustifyContent::Center,
        "space-between" => JustifyContent::SpaceBetween,
        "space-around" => JustifyContent::SpaceAround,
        "space-evenly" => JustifyContent::SpaceEvenly,
        _ => return None,
    })
}

fn parse_align_items(v: &[ComponentValue]) -> Option<AlignItems> {
    Some(match alignment_keyword(v)?.as_str() {
        "normal" => AlignItems::Normal,
        "stretch" => AlignItems::Stretch,
        "flex-start" | "start" | "self-start" => AlignItems::FlexStart,
        "flex-end" | "end" | "self-end" => AlignItems::FlexEnd,
        "center" => AlignItems::Center,
        "baseline" => AlignItems::Baseline,
        _ => return None,
    })
}

/// A comma-separated list with one value per layer.
fn per_layer<T>(
    v: &[ComponentValue],
    parse: impl Fn(&[&ComponentValue]) -> Option<T>,
) -> Option<Vec<T>> {
    crate::visual::layers(v)
        .into_iter()
        .map(|l| {
            let items: Vec<&ComponentValue> = l.iter().collect();
            parse(&items)
        })
        .collect()
}

/// `justify-items`/`justify-self` values: like `align-items`, plus the
/// physical `left`/`right` (start and end in LTR); `legacy` is accepted.
fn parse_justify_items(v: &[ComponentValue]) -> Option<AlignItems> {
    let v: Vec<ComponentValue> = v
        .iter()
        .filter(|cv| ident(cv).as_deref() != Some("legacy"))
        .cloned()
        .collect();
    if v.is_empty() {
        return Some(AlignItems::Normal);
    }
    match alignment_keyword(&v).as_deref() {
        Some("left") => Some(AlignItems::FlexStart),
        Some("right") => Some(AlignItems::FlexEnd),
        _ => parse_align_items(&v),
    }
}

fn parse_align_content(v: &[ComponentValue]) -> Option<AlignContent> {
    Some(match alignment_keyword(v)?.as_str() {
        "normal" => AlignContent::Normal,
        "stretch" => AlignContent::Stretch,
        "flex-start" | "start" => AlignContent::FlexStart,
        "flex-end" | "end" => AlignContent::FlexEnd,
        "center" => AlignContent::Center,
        "space-between" => AlignContent::SpaceBetween,
        "space-around" => AlignContent::SpaceAround,
        "space-evenly" => AlignContent::SpaceEvenly,
        // `baseline` content alignment is out of scope; treat as start.
        "baseline" => AlignContent::FlexStart,
        _ => return None,
    })
}

/// A non-negative `<number>` (`flex-grow`, `flex-shrink`).
fn parse_flex_factor(cv: &ComponentValue) -> Option<f32> {
    let n = parse_number(cv)?;
    if MathExpr::is_math_function(cv) {
        // Out-of-range math results are clamped, not rejected.
        return Some(n.clamp(0.0, f32::MAX));
    }
    (n >= 0.0 && n.is_finite()).then_some(n)
}

fn parse_flex_basis(cv: &ComponentValue) -> Option<SpecFlexBasis> {
    match ident(cv).as_deref() {
        Some("auto") => return Some(SpecFlexBasis::Auto),
        Some("content") => return Some(SpecFlexBasis::Content),
        _ => {}
    }
    let lp = LengthPercentage::parse(cv).filter(|l| !l.is_negative())?;
    Some(SpecFlexBasis::Length(lp))
}

fn parse_integer(cv: &ComponentValue) -> Option<i32> {
    let to_i32 = |v: f32| v.clamp(i32::MIN as f32, i32::MAX as f32) as i32;
    match cv {
        ComponentValue::Token(Token::Number {
            value,
            is_integer: true,
        }) => Some(to_i32(*value)),
        // A math function in an integer context is rounded.
        _ if MathExpr::is_math_function(cv) => Some(to_i32(parse_number(cv)?.round())),
        _ => None,
    }
}

/// `row-gap`/`column-gap`: `normal` (zero in flex layout) or a
/// non-negative length-percentage.
fn parse_gap(cv: &ComponentValue) -> Option<LengthPercentage> {
    if ident(cv).as_deref() == Some("normal") {
        return Some(LengthPercentage::Length(Length::px(0.0)));
    }
    LengthPercentage::parse(cv).filter(|l| !l.is_negative())
}

fn parse_overflow(cv: &ComponentValue) -> Option<Overflow> {
    Some(match ident(cv)?.as_str() {
        "visible" => Overflow::Visible,
        "hidden" => Overflow::Hidden,
        "clip" => Overflow::Clip,
        "scroll" => Overflow::Scroll,
        "auto" | "overlay" => Overflow::Auto,
        _ => return None,
    })
}

/// The arguments of a function, split at commas, whitespace removed.
fn arg_groups(args: &[ComponentValue]) -> Vec<Vec<&ComponentValue>> {
    args.split(|cv| matches!(cv, ComponentValue::Token(Token::Comma)))
        .map(|part| part.iter().filter(|cv| !cv.is_whitespace()).collect())
        .collect()
}

fn percent(p: f32) -> LengthPercentage {
    LengthPercentage::Percentage(p)
}

/// A `<position>` of one or two values (`at` already consumed), as
/// offsets from the top-left corner.
fn parse_shape_position(v: &[&ComponentValue]) -> Option<(LengthPercentage, LengthPercentage)> {
    let keyword = |cv: &ComponentValue| -> Option<(Option<f32>, Option<f32>)> {
        Some(match ident(cv)?.as_str() {
            "left" => (Some(0.0), None),
            "right" => (Some(100.0), None),
            "top" => (None, Some(0.0)),
            "bottom" => (None, Some(100.0)),
            "center" => (None, None),
            _ => return None,
        })
    };
    match v {
        [] => Some((percent(50.0), percent(50.0))),
        [a] => match keyword(a) {
            Some((x, y)) => Some((percent(x.unwrap_or(50.0)), percent(y.unwrap_or(50.0)))),
            None => Some((LengthPercentage::parse(a)?, percent(50.0))),
        },
        [a, b] => {
            let axis = |cv: &ComponentValue, horizontal: bool| -> Option<LengthPercentage> {
                match keyword(cv) {
                    Some((x, y)) => {
                        let v = if horizontal { x } else { y };
                        // `center`, or a keyword for this axis.
                        match (v, x.is_none() && y.is_none()) {
                            (Some(p), _) => Some(percent(p)),
                            (None, true) => Some(percent(50.0)),
                            (None, false) => None,
                        }
                    }
                    None => LengthPercentage::parse(cv),
                }
            };
            // `top left` is allowed: try the vertical-first order too.
            axis(a, true)
                .zip(axis(b, false))
                .or_else(|| axis(b, true).zip(axis(a, false)))
        }
        _ => None,
    }
}

fn parse_radius(cv: &ComponentValue) -> Option<SpecRadius> {
    match ident(cv).as_deref() {
        Some("closest-side") => Some(SpecRadius::ClosestSide),
        Some("farthest-side") => Some(SpecRadius::FarthestSide),
        Some(_) => None,
        None => LengthPercentage::parse(cv)
            .filter(|l| !l.is_negative())
            .map(SpecRadius::Length),
    }
}

/// Split shape arguments at `at` into (before, after).
fn split_at_keyword<'v>(
    v: &'v [&'v ComponentValue],
) -> (&'v [&'v ComponentValue], Option<&'v [&'v ComponentValue]>) {
    match v.iter().position(|cv| ident(cv).as_deref() == Some("at")) {
        Some(i) => (&v[..i], Some(&v[i + 1..])),
        None => (v, None),
    }
}

/// `100% - edge`, for `rect()` edges measured from the far side.
fn from_far_edge(lp: LengthPercentage) -> LengthPercentage {
    let edge = match lp {
        LengthPercentage::Length(l) => MathExpr::Length(l),
        LengthPercentage::Percentage(p) => MathExpr::Percentage(p),
        LengthPercentage::Calc(e) => *e,
    };
    LengthPercentage::Calc(Box::new(MathExpr::Sum(vec![
        MathExpr::Percentage(100.0),
        MathExpr::Negate(Box::new(edge)),
    ])))
}

/// `clip-path` ([CSS Masking 1 §5][cp] with [CSS Shapes 1][shapes] basic
/// shapes). A `<geometry-box>` keyword is accepted and ignored: shapes
/// are always relative to the border box.
///
/// [cp]: https://www.w3.org/TR/css-masking-1/#the-clip-path
/// [shapes]: https://www.w3.org/TR/css-shapes-1/#basic-shape-functions
fn parse_clip_path(v: &[ComponentValue]) -> Option<SpecClipPath> {
    let is_box = |cv: &&ComponentValue| {
        matches!(
            ident(cv).as_deref(),
            Some(
                "border-box"
                    | "padding-box"
                    | "content-box"
                    | "margin-box"
                    | "fill-box"
                    | "stroke-box"
                    | "view-box"
            )
        )
    };
    let parts: Vec<&ComponentValue> = v.iter().filter(|cv| !is_box(cv)).collect();
    if parts.is_empty() {
        // A geometry box alone clips to that box: not modelled.
        return (!v.is_empty()).then_some(SpecClipPath::None);
    }
    let [shape] = parts.as_slice() else {
        return None;
    };
    if ident(shape).as_deref() == Some("none")
        || matches!(shape, ComponentValue::Token(Token::Url(_)))
    {
        return Some(SpecClipPath::None);
    }
    let ComponentValue::Function { name, args } = shape else {
        return None;
    };
    let groups = arg_groups(args);
    let single_group = || -> Option<&Vec<&ComponentValue>> {
        match groups.as_slice() {
            [g] => Some(g),
            _ => None,
        }
    };
    // `inset()` and `rect()` may end with `round <border-radius>`: one to
    // four corner radii (vertical radii after a `/` are dropped).
    let round_radii = |g: &[&ComponentValue]| -> Option<Option<[LengthPercentage; 4]>> {
        let Some(at) = g
            .iter()
            .position(|cv| ident(cv).as_deref() == Some("round"))
        else {
            return Some(None);
        };
        let vals: Vec<LengthPercentage> = g[at + 1..]
            .iter()
            .take_while(|cv| !matches!(cv, ComponentValue::Token(Token::Delim('/'))))
            .map(|cv| LengthPercentage::parse(cv))
            .collect::<Option<_>>()?;
        let r = match vals.as_slice() {
            [a] => [a, a, a, a],
            [a, b] => [a, b, a, b],
            [a, b, c] => [a, b, c, b],
            [a, b, c, d] => [a, b, c, d],
            _ => return None,
        }
        .map(Clone::clone);
        Some(Some(r))
    };
    let before_round = |g: &[&ComponentValue]| -> usize {
        g.iter()
            .position(|cv| ident(cv).as_deref() == Some("round"))
            .unwrap_or(g.len())
    };
    match name.to_ascii_lowercase().as_str() {
        "url" | "path" => Some(SpecClipPath::None),
        "inset" => {
            let g = single_group()?;
            let vals: Vec<LengthPercentage> = g[..before_round(g)]
                .iter()
                .map(|cv| LengthPercentage::parse(cv))
                .collect::<Option<_>>()?;
            let [t, r, b, l] = match vals.as_slice() {
                [a] => [a, a, a, a],
                [a, b] => [a, b, a, b],
                [a, b, c] => [a, b, c, b],
                [a, b, c, d] => [a, b, c, d],
                _ => return None,
            }
            .map(Clone::clone);
            Some(match round_radii(g)? {
                Some(radii) => SpecClipPath::InsetRound([t, r, b, l], radii),
                None => SpecClipPath::Inset([t, r, b, l]),
            })
        }
        // `rect(top right bottom left)`: edges measured from the top-left
        // corner, converted to insets.
        "rect" => {
            let g = single_group()?;
            let [t, r, b, l] = g[..before_round(g)] else {
                return None;
            };
            let edge = |cv: &ComponentValue, auto: f32| -> Option<LengthPercentage> {
                if ident(cv).as_deref() == Some("auto") {
                    return Some(percent(auto));
                }
                LengthPercentage::parse(cv)
            };
            Some(SpecClipPath::Inset([
                edge(t, 0.0)?,
                from_far_edge(edge(r, 100.0)?),
                from_far_edge(edge(b, 100.0)?),
                edge(l, 0.0)?,
            ]))
        }
        "circle" => {
            let g = single_group()?;
            let (before, after) = split_at_keyword(g);
            let radius = match before {
                [] => SpecRadius::ClosestSide,
                [r] => parse_radius(r)?,
                _ => return None,
            };
            let center = parse_shape_position(after.unwrap_or(&[]))?;
            Some(SpecClipPath::Circle { radius, center })
        }
        "ellipse" => {
            let g = single_group()?;
            let (before, after) = split_at_keyword(g);
            let radii = match before {
                [] => (SpecRadius::ClosestSide, SpecRadius::ClosestSide),
                [rx, ry] => (parse_radius(rx)?, parse_radius(ry)?),
                _ => return None,
            };
            let center = parse_shape_position(after.unwrap_or(&[]))?;
            Some(SpecClipPath::Ellipse { radii, center })
        }
        "polygon" => {
            let mut groups = groups.as_slice();
            if let Some(first) = groups.first()
                && let [kw] = first.as_slice()
                && matches!(ident(kw).as_deref(), Some("nonzero" | "evenodd"))
            {
                groups = &groups[1..];
            }
            let points: Vec<(LengthPercentage, LengthPercentage)> = groups
                .iter()
                .map(|g| match g.as_slice() {
                    [x, y] => Some((LengthPercentage::parse(x)?, LengthPercentage::parse(y)?)),
                    _ => None,
                })
                .collect::<Option<_>>()?;
            (points.len() >= 3).then_some(SpecClipPath::Polygon(points))
        }
        _ => None,
    }
}

/// The legacy `clip`: `auto` or `rect(t, r, b, l)` (commas optional) with
/// lengths or `auto`.
fn parse_clip_rect(cv: &ComponentValue) -> Option<Option<SpecClipRect>> {
    if ident(cv).as_deref() == Some("auto") {
        return Some(None);
    }
    let ComponentValue::Function { name, args } = cv else {
        return None;
    };
    if !name.eq_ignore_ascii_case("rect") {
        return None;
    }
    let vals: Vec<&ComponentValue> = args
        .iter()
        .filter(|cv| !cv.is_whitespace() && !matches!(cv, ComponentValue::Token(Token::Comma)))
        .collect();
    let [t, r, b, l] = vals.as_slice() else {
        return None;
    };
    let side = |cv: &ComponentValue| -> Option<Option<Length>> {
        if ident(cv).as_deref() == Some("auto") {
            return Some(None);
        }
        Length::parse(cv).map(Some)
    };
    Some(Some(SpecClipRect {
        sides: [side(t)?, side(r)?, side(b)?, side(l)?],
    }))
}

// ----- shorthands ------------------------------------------------------------

/// `grid-row`/`grid-column` (two lines) and `grid-area` (four): lines
/// separated by `/`. An omitted line copies the one it pairs with when
/// that is a name, and is `auto` otherwise (CSS Grid 1 §8.4).
fn expand_grid_lines(v: &[ComponentValue], longhands: &[Longhand]) -> Vec<PropertyDeclaration> {
    use crate::grid::{GridLine, parse_grid_line, split_slash};
    if let Some(w) = css_wide(v) {
        return longhands
            .iter()
            .map(|&longhand| PropertyDeclaration {
                longhand,
                value: w.clone(),
            })
            .collect();
    }
    let parts = split_slash(v);
    if parts.len() > longhands.len() {
        return Vec::new();
    }
    let Some(given): Option<Vec<GridLine>> = parts.iter().map(|p| parse_grid_line(p)).collect()
    else {
        return Vec::new();
    };
    let mut lines: Vec<GridLine> = Vec::with_capacity(longhands.len());
    for i in 0..longhands.len() {
        let line = given.get(i).cloned().unwrap_or_else(|| {
            // grid-area: column-start copies row-start; row-end copies
            // row-start; column-end copies column-start. The two-line
            // shorthands: the end copies the start.
            let pair = if longhands.len() == 4 {
                [0, 0, 0, 1][i]
            } else {
                0
            };
            match &lines[pair] {
                GridLine::Name(n) => GridLine::Name(n.clone()),
                _ => GridLine::Auto,
            }
        });
        lines.push(line);
    }
    longhands
        .iter()
        .zip(lines)
        .map(|(&longhand, line)| PropertyDeclaration {
            longhand,
            value: Value::GridLine(line),
        })
        .collect()
}

/// `grid-template`, and `grid` (`with_auto`, which also resets the
/// implicit-grid properties; its `auto-flow` forms are not supported).
fn expand_grid_template(v: &[ComponentValue], with_auto: bool) -> Vec<PropertyDeclaration> {
    use crate::grid::{GridAutoFlow, TrackBreadth, TrackSize};
    let mut out = Vec::new();
    let mut push = |longhand, value| out.push(PropertyDeclaration { longhand, value });
    if let Some(w) = css_wide(v) {
        push(Longhand::GridTemplateRows, w.clone());
        push(Longhand::GridTemplateColumns, w.clone());
        push(Longhand::GridTemplateAreas, w.clone());
        if with_auto {
            push(Longhand::GridAutoRows, w.clone());
            push(Longhand::GridAutoColumns, w.clone());
            push(Longhand::GridAutoFlow, w);
        }
        return out;
    }
    let Some((rows, columns, areas)) = crate::grid::parse_template(v) else {
        return Vec::new();
    };
    push(Longhand::GridTemplateRows, Value::TrackList(Arc::new(rows)));
    push(
        Longhand::GridTemplateColumns,
        Value::TrackList(Arc::new(columns)),
    );
    push(
        Longhand::GridTemplateAreas,
        Value::GridAreas(areas.map(Arc::new)),
    );
    if with_auto {
        let auto = Arc::new(vec![TrackSize::Single(TrackBreadth::Auto)]);
        push(Longhand::GridAutoRows, Value::AutoTracks(auto.clone()));
        push(Longhand::GridAutoColumns, Value::AutoTracks(auto));
        push(
            Longhand::GridAutoFlow,
            Value::AutoFlow(GridAutoFlow::default()),
        );
    }
    out
}

/// `place-*`: `<align> <justify>?`; one value sets both.
fn expand_place(
    v: &[ComponentValue],
    align: Longhand,
    justify: Longhand,
) -> Vec<PropertyDeclaration> {
    if let Some(w) = css_wide(v) {
        return vec![
            PropertyDeclaration {
                longhand: align,
                value: w.clone(),
            },
            PropertyDeclaration {
                longhand: justify,
                value: w,
            },
        ];
    }
    let (a, j) = match v {
        [a] => (a, a),
        [a, j] => (a, j),
        _ => return Vec::new(),
    };
    match (
        parse_longhand(align, std::slice::from_ref(a)),
        parse_longhand(justify, std::slice::from_ref(j)),
    ) {
        (Some(a), Some(j)) => vec![
            PropertyDeclaration {
                longhand: align,
                value: a,
            },
            PropertyDeclaration {
                longhand: justify,
                value: j,
            },
        ],
        _ => Vec::new(),
    }
}

/// `overflow`: `<overflow-x> <overflow-y>?`; one value sets both.
fn expand_overflow(v: &[ComponentValue]) -> Vec<PropertyDeclaration> {
    let (x, y) = match css_wide(v) {
        Some(w) => (w.clone(), w),
        None => match v {
            [a] => match parse_overflow(a) {
                Some(o) => (Value::Overflow(o), Value::Overflow(o)),
                None => return Vec::new(),
            },
            [a, b] => match (parse_overflow(a), parse_overflow(b)) {
                (Some(x), Some(y)) => (Value::Overflow(x), Value::Overflow(y)),
                _ => return Vec::new(),
            },
            _ => return Vec::new(),
        },
    };
    vec![
        PropertyDeclaration {
            longhand: Longhand::OverflowX,
            value: x,
        },
        PropertyDeclaration {
            longhand: Longhand::OverflowY,
            value: y,
        },
    ]
}

/// Expand a 1-4 value box shorthand (`margin`, `padding`, `border-width`,
/// ...) into top/right/bottom/left.
fn expand_box(
    v: &[ComponentValue],
    longhands: [Longhand; 4],
    parse: impl Fn(&ComponentValue) -> Option<Value>,
) -> Vec<PropertyDeclaration> {
    if let Some(w) = css_wide(v) {
        return longhands
            .iter()
            .map(|&lh| PropertyDeclaration {
                longhand: lh,
                value: w.clone(),
            })
            .collect();
    }
    if v.is_empty() || v.len() > 4 {
        return Vec::new();
    }
    let Some(vals): Option<Vec<Value>> = v.iter().map(&parse).collect() else {
        return Vec::new();
    };
    let (t, r, b, l) = match vals.as_slice() {
        [a] => (a, a, a, a),
        [a, b] => (a, b, a, b),
        [a, b, c] => (a, b, c, b),
        [a, b, c, d] => (a, b, c, d),
        _ => unreachable!(),
    };
    [t, r, b, l]
        .into_iter()
        .zip(longhands)
        .map(|(value, longhand)| PropertyDeclaration {
            longhand,
            value: value.clone(),
        })
        .collect()
}

/// `border` and `border-<side>`: any order of width, style, color, each
/// optional. Omitted parts reset to their initial values. `sides` are
/// indices into the TRBL arrays.
fn expand_border(v: &[ComponentValue], sides: &[usize]) -> Vec<PropertyDeclaration> {
    let emit = |width: Value, style: Value, color: Value| -> Vec<PropertyDeclaration> {
        let mut out = Vec::with_capacity(sides.len() * 3);
        for &s in sides {
            out.push(PropertyDeclaration {
                longhand: BORDER_WIDTHS[s],
                value: width.clone(),
            });
            out.push(PropertyDeclaration {
                longhand: BORDER_STYLES[s],
                value: style.clone(),
            });
            out.push(PropertyDeclaration {
                longhand: BORDER_COLORS[s],
                value: color.clone(),
            });
        }
        out
    };

    if let Some(w) = css_wide(v) {
        return emit(w.clone(), w.clone(), w);
    }
    if v.is_empty() || v.len() > 3 {
        return Vec::new();
    }

    let mut width = None;
    let mut style = None;
    let mut color = None;
    for cv in v {
        if width.is_none()
            && let Some(w) = parse_border_width(cv)
        {
            width = Some(w);
        } else if style.is_none()
            && let Some(s) = parse_border_style(cv)
        {
            style = Some(s);
        } else if color.is_none()
            && let Some(c) = luma_css::Color::parse(cv)
        {
            color = Some(c);
        } else {
            return Vec::new();
        }
    }
    emit(
        Value::Length(width.unwrap_or(LengthPercentage::Length(Length::px(3.0)))),
        Value::BorderStyle(style.unwrap_or(BorderStyle::None)),
        Value::Color(color.unwrap_or(ColorValue::CurrentColor)),
    )
}

/// `background`: every layer's image, position, size, repeat and clip
/// (`background-attachment` and `-origin` are accepted and ignored), and
/// the colour of the last layer.
fn expand_background(v: &[ComponentValue]) -> Vec<PropertyDeclaration> {
    let longhands = [
        Longhand::BackgroundColor,
        Longhand::BackgroundImage,
        Longhand::BackgroundRepeat,
        Longhand::BackgroundPosition,
        Longhand::BackgroundSize,
        Longhand::BackgroundClip,
    ];
    let values: Vec<Value> = match css_wide(v) {
        Some(w) => vec![w; 6],
        None => {
            let Some((layers, color)) = crate::visual::parse_background(v) else {
                return Vec::new();
            };
            vec![
                Value::Color(color.unwrap_or(ColorValue::Color(luma_css::Color::TRANSPARENT))),
                Value::BackgroundImages(Arc::new(layers.iter().map(|l| l.image.clone()).collect())),
                Value::BackgroundRepeats(Arc::new(layers.iter().map(|l| l.repeat).collect())),
                Value::BackgroundPositions(Arc::new(
                    layers.iter().map(|l| l.position.clone()).collect(),
                )),
                Value::BackgroundSizes(Arc::new(layers.iter().map(|l| l.size.clone()).collect())),
                Value::BackgroundClips(Arc::new(layers.iter().map(|l| l.clip).collect())),
            ]
        }
    };
    longhands
        .into_iter()
        .zip(values)
        .map(|(longhand, value)| PropertyDeclaration { longhand, value })
        .collect()
}

/// `border-radius`.
fn expand_border_radius(v: &[ComponentValue]) -> Vec<PropertyDeclaration> {
    let longhands = [
        Longhand::BorderTopLeftRadius,
        Longhand::BorderTopRightRadius,
        Longhand::BorderBottomRightRadius,
        Longhand::BorderBottomLeftRadius,
    ];
    let values: Vec<Value> = match css_wide(v) {
        Some(w) => vec![w; 4],
        None => match crate::visual::parse_border_radius(v) {
            Some(c) => vec![
                Value::Radius(c.top_left),
                Value::Radius(c.top_right),
                Value::Radius(c.bottom_right),
                Value::Radius(c.bottom_left),
            ],
            None => return Vec::new(),
        },
    };
    longhands
        .into_iter()
        .zip(values)
        .map(|(longhand, value)| PropertyDeclaration { longhand, value })
        .collect()
}

/// `outline`: width, style and colour in any order.
fn expand_outline(v: &[ComponentValue]) -> Vec<PropertyDeclaration> {
    let values: Vec<Value> = match css_wide(v) {
        Some(w) => vec![w; 3],
        None => {
            if v.is_empty() || v.len() > 3 {
                return Vec::new();
            }
            let (mut width, mut style, mut color) = (None, None, None);
            for cv in v {
                if width.is_none()
                    && let Some(w) = parse_border_width(cv)
                {
                    width = Some(w);
                } else if style.is_none()
                    && let Some(s) = crate::visual::parse_outline_style(cv)
                {
                    style = Some(s);
                } else if color.is_none()
                    && let Some(c) = luma_css::Color::parse(cv)
                {
                    color = Some(c);
                } else if color.is_none() && ident(cv).as_deref() == Some("invert") {
                    color = Some(ColorValue::CurrentColor);
                } else {
                    return Vec::new();
                }
            }
            vec![
                Value::Length(width.unwrap_or(LengthPercentage::Length(Length::px(3.0)))),
                Value::BorderStyle(style.unwrap_or(BorderStyle::None)),
                Value::Color(color.unwrap_or(ColorValue::CurrentColor)),
            ]
        }
    };
    [
        Longhand::OutlineWidth,
        Longhand::OutlineStyle,
        Longhand::OutlineColor,
    ]
    .into_iter()
    .zip(values)
    .map(|(longhand, value)| PropertyDeclaration { longhand, value })
    .collect()
}

/// `list-style`: only the type is modelled; position and image are
/// accepted and ignored. `none` sets the type to `none`.
fn expand_list_style(v: &[ComponentValue]) -> Vec<PropertyDeclaration> {
    let value = match css_wide(v) {
        Some(w) => w,
        None => {
            let mut ty = None;
            // `none` can be the type and the image both: `none none`.
            let mut image_none = false;
            for cv in v {
                if matches!(ident(cv).as_deref(), Some("inside" | "outside"))
                    || matches!(cv, ComponentValue::Token(Token::Url(_)))
                    || matches!(cv, ComponentValue::Function { .. })
                {
                    continue;
                }
                let is_none = ident(cv).as_deref() == Some("none");
                match crate::visual::parse_list_style_type(cv) {
                    Some(t) if ty.is_none() => ty = Some(t),
                    _ if is_none && !image_none => image_none = true,
                    _ => return Vec::new(),
                }
            }
            Value::ListStyleType(ty.unwrap_or(crate::content::CounterStyle::Disc))
        }
    };
    vec![PropertyDeclaration {
        longhand: Longhand::ListStyleType,
        value,
    }]
}

/// `text-decoration`: line keywords are kept; a color or style component
/// is accepted and ignored.
fn expand_text_decoration(v: &[ComponentValue]) -> Vec<PropertyDeclaration> {
    let value = match css_wide(v) {
        Some(w) => w,
        None => {
            let lines: Vec<ComponentValue> = v
                .iter()
                .filter(|cv| {
                    ident(cv).is_some_and(|i| {
                        matches!(
                            i.as_str(),
                            "none" | "underline" | "overline" | "line-through"
                        )
                    })
                })
                .cloned()
                .collect();
            if lines.is_empty() {
                Value::TextDecoration(TextDecoration::default())
            } else {
                match parse_text_decoration_line(&lines) {
                    Some(td) => Value::TextDecoration(td),
                    None => return Vec::new(),
                }
            }
        }
    };
    vec![PropertyDeclaration {
        longhand: Longhand::TextDecorationLine,
        value,
    }]
}

/// `flex` ([CSS Flexbox 1 §7.1][flex]): `none`, or
/// `[ <flex-grow> <flex-shrink>? || <flex-basis> ]`. An omitted grow is 1,
/// an omitted shrink is 1, and an omitted basis is `0%` (not the initial
/// `auto`), so `flex: 1` is `1 1 0%`. A unitless zero is a flex factor
/// unless two factors precede it.
///
/// [flex]: https://www.w3.org/TR/css-flexbox-1/#flex-property
fn expand_flex(v: &[ComponentValue]) -> Vec<PropertyDeclaration> {
    let emit = |grow: Value, shrink: Value, basis: Value| {
        vec![
            PropertyDeclaration {
                longhand: Longhand::FlexGrow,
                value: grow,
            },
            PropertyDeclaration {
                longhand: Longhand::FlexShrink,
                value: shrink,
            },
            PropertyDeclaration {
                longhand: Longhand::FlexBasis,
                value: basis,
            },
        ]
    };
    if let Some(w) = css_wide(v) {
        return emit(w.clone(), w.clone(), w);
    }
    if let [cv] = v
        && ident(cv).as_deref() == Some("none")
    {
        return emit(
            Value::Number(0.0),
            Value::Number(0.0),
            Value::FlexBasis(SpecFlexBasis::Auto),
        );
    }

    let mut factors: Vec<f32> = Vec::new();
    let mut basis = None;
    // Factors must be adjacent: once a basis follows them, no more.
    let mut factors_closed = false;
    for cv in v {
        let is_number = matches!(cv, ComponentValue::Token(Token::Number { .. }));
        let zero_is_basis = factors.len() == 2;
        if is_number && !(zero_is_basis && basis.is_none()) {
            let Some(f) = parse_flex_factor(cv) else {
                return Vec::new();
            };
            if factors_closed || factors.len() == 2 {
                return Vec::new();
            }
            factors.push(f);
        } else if basis.is_none()
            && let Some(b) = parse_flex_basis(cv)
        {
            basis = Some(b);
            factors_closed = !factors.is_empty();
        } else {
            return Vec::new();
        }
    }
    if factors.is_empty() && basis.is_none() {
        return Vec::new();
    }
    let zero_percent = SpecFlexBasis::Length(LengthPercentage::Percentage(0.0));
    emit(
        Value::Number(factors.first().copied().unwrap_or(1.0)),
        Value::Number(factors.get(1).copied().unwrap_or(1.0)),
        Value::FlexBasis(basis.unwrap_or(zero_percent)),
    )
}

/// `flex-flow`: `<flex-direction> || <flex-wrap>`.
fn expand_flex_flow(v: &[ComponentValue]) -> Vec<PropertyDeclaration> {
    let emit = |direction: Value, wrap: Value| {
        vec![
            PropertyDeclaration {
                longhand: Longhand::FlexDirection,
                value: direction,
            },
            PropertyDeclaration {
                longhand: Longhand::FlexWrap,
                value: wrap,
            },
        ]
    };
    if let Some(w) = css_wide(v) {
        return emit(w.clone(), w);
    }
    if v.is_empty() || v.len() > 2 {
        return Vec::new();
    }
    let mut direction = None;
    let mut wrap = None;
    for cv in v {
        if direction.is_none()
            && let Some(d) = parse_flex_direction(cv)
        {
            direction = Some(d);
        } else if wrap.is_none()
            && let Some(w) = parse_flex_wrap(cv)
        {
            wrap = Some(w);
        } else {
            return Vec::new();
        }
    }
    emit(
        Value::FlexDirection(direction.unwrap_or(FlexDirection::Row)),
        Value::FlexWrap(wrap.unwrap_or(FlexWrap::Nowrap)),
    )
}

/// `font` ([CSS Fonts 4 §2.8][font]):
/// `[ <style> || <weight> || small-caps || <stretch> ]? <size>
/// [ / <line-height> ]? <family>`, or a system font keyword. Every font
/// longhand not given is reset, `line-height` included. `font-variant`
/// and `font-stretch` are parsed and ignored. System fonts are the
/// initial font at 13px.
///
/// [font]: https://www.w3.org/TR/css-fonts-4/#font-prop
fn expand_font(v: &[ComponentValue]) -> Vec<PropertyDeclaration> {
    let emit = |values: [Value; 5]| -> Vec<PropertyDeclaration> {
        FONT.iter()
            .zip(values)
            .map(|(&longhand, value)| PropertyDeclaration { longhand, value })
            .collect()
    };
    if let Some(w) = css_wide(v) {
        return emit([w.clone(), w.clone(), w.clone(), w.clone(), w]);
    }
    if let [cv] = v
        && matches!(
            ident(cv).as_deref(),
            Some("caption" | "icon" | "menu" | "message-box" | "small-caption" | "status-bar")
        )
    {
        return emit([
            Value::Initial,
            Value::Initial,
            Value::FontSize(FontSizeSpec::Absolute(13.0)),
            Value::Initial,
            Value::Initial,
        ]);
    }

    parse_font(v).map(emit).unwrap_or_default()
}

/// The `font` longhand values, in `FONT` order.
fn parse_font(v: &[ComponentValue]) -> Option<[Value; 5]> {
    let mut style = None;
    let mut weight = None;
    let mut variant = false;
    let mut stretch = false;
    let mut i = 0;
    // Up to four optional components, each at most once; `normal` sets
    // whichever is still unset.
    let size = loop {
        let cv = v.get(i)?;
        match ident(cv).as_deref() {
            Some("normal") => {}
            Some("small-caps") if !variant => variant = true,
            Some(
                "ultra-condensed" | "extra-condensed" | "condensed" | "semi-condensed"
                | "semi-expanded" | "expanded" | "extra-expanded" | "ultra-expanded",
            ) if !stretch => stretch = true,
            _ => {
                if style.is_none()
                    && let Some(s) = parse_font_style(cv)
                {
                    style = Some(s);
                } else if weight.is_none()
                    && let Some(w) = parse_font_weight(cv)
                {
                    weight = Some(w);
                } else {
                    break parse_font_size(cv)?;
                }
            }
        }
        i += 1;
        if i > 4 {
            return None;
        }
    };
    i += 1;
    let mut line_height = LineHeightSpec::Normal;
    if matches!(v.get(i), Some(ComponentValue::Token(Token::Delim('/')))) {
        line_height = parse_line_height(v.get(i + 1)?)?;
        i += 2;
    }
    let family = parse_font_family(v.get(i..)?)?;
    Some([
        Value::FontStyle(style.unwrap_or(FontStyle::Normal)),
        Value::FontWeight(weight.unwrap_or(FontWeightSpec::Absolute(400))),
        Value::FontSize(size),
        Value::LineHeight(line_height),
        Value::FontFamily(family),
    ])
}

/// `gap`: `<row-gap> <column-gap>?`; one value sets both.
fn expand_gap(v: &[ComponentValue]) -> Vec<PropertyDeclaration> {
    let (row, column) = match css_wide(v) {
        Some(w) => (w.clone(), w),
        None => {
            let parsed: Option<Vec<LengthPercentage>> = v.iter().map(parse_gap).collect();
            match parsed.as_deref() {
                Some([g]) => (Value::LengthPct(g.clone()), Value::LengthPct(g.clone())),
                Some([r, c]) => (Value::LengthPct(r.clone()), Value::LengthPct(c.clone())),
                _ => return Vec::new(),
            }
        }
    };
    vec![
        PropertyDeclaration {
            longhand: Longhand::RowGap,
            value: row,
        },
        PropertyDeclaration {
            longhand: Longhand::ColumnGap,
            value: column,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_css::LengthUnit;

    fn parse(src: &str) -> Vec<PropertyDeclaration> {
        let decls = luma_css::parse_declaration_list(src);
        assert_eq!(decls.len(), 1, "{src:?}");
        parse_declaration(&decls[0])
    }

    fn lhs(src: &str) -> Vec<Longhand> {
        parse(src).into_iter().map(|d| d.longhand).collect()
    }

    #[test]
    fn longhand_count_matches_enum() {
        assert_eq!(Longhand::ScrollPaddingLeft.index() + 1, Longhand::COUNT);
    }

    #[test]
    fn unknown_or_invalid_is_empty() {
        assert!(parse("bogus: 1").is_empty());
        assert!(parse("display: bogus").is_empty());
        assert!(parse("width: red").is_empty());
        assert!(parse("width: 1px 2px").is_empty());
        assert!(parse("margin: 1px 2px 3px 4px 5px").is_empty());
        assert!(parse("margin: 1px bogus").is_empty());
        assert!(parse("border-width: -1px").is_empty());
        assert!(parse("font-weight: 0").is_empty());
    }

    #[test]
    fn css_wide_keywords() {
        assert_eq!(parse("color: inherit")[0].value, Value::Inherit);
        assert_eq!(parse("margin: INITIAL").len(), 4);
        assert!(
            parse("margin: initial")
                .iter()
                .all(|d| d.value == Value::Initial)
        );
        assert!(
            parse("border: unset")
                .iter()
                .all(|d| d.value == Value::Unset)
        );
        assert_eq!(parse("border: unset").len(), 12);
    }

    #[test]
    fn box_shorthand_expansion() {
        let px = |v: f32| Value::Size(SpecSize::Length(LengthPercentage::Length(Length::px(v))));
        let d = parse("margin: 1px");
        assert_eq!(
            d.iter().map(|d| d.value.clone()).collect::<Vec<_>>(),
            [px(1.0), px(1.0), px(1.0), px(1.0)]
        );
        let d = parse("margin: 1px 2px");
        assert_eq!(
            d.iter().map(|d| d.value.clone()).collect::<Vec<_>>(),
            [px(1.0), px(2.0), px(1.0), px(2.0)]
        );
        let d = parse("margin: 1px 2px 3px");
        assert_eq!(
            d.iter().map(|d| d.value.clone()).collect::<Vec<_>>(),
            [px(1.0), px(2.0), px(3.0), px(2.0)]
        );
        let d = parse("margin: 1px 2px 3px auto");
        assert_eq!(d[3].value, Value::Size(SpecSize::Auto));
        assert_eq!(lhs("margin: 0"), MARGINS);
        assert_eq!(lhs("padding: 0"), PADDINGS);
    }

    #[test]
    fn border_shorthand() {
        let d = parse("border: 2px dashed red");
        assert_eq!(d.len(), 12);
        assert_eq!(d[0].longhand, Longhand::BorderTopWidth);
        assert_eq!(
            d[0].value,
            Value::Length(LengthPercentage::Length(Length::px(2.0)))
        );
        assert_eq!(d[1].value, Value::BorderStyle(BorderStyle::Dashed));
        assert_eq!(
            d[2].value,
            Value::Color(ColorValue::Color(luma_css::Color::rgb(255, 0, 0)))
        );

        // Any order; omitted parts get initial values.
        let d = parse("border: solid");
        assert_eq!(
            d[0].value,
            Value::Length(LengthPercentage::Length(Length::px(3.0)))
        );
        assert_eq!(d[1].value, Value::BorderStyle(BorderStyle::Solid));
        assert_eq!(d[2].value, Value::Color(ColorValue::CurrentColor));

        let d = parse("border-left: red thin");
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].longhand, Longhand::BorderLeftWidth);
        assert_eq!(
            d[0].value,
            Value::Length(LengthPercentage::Length(Length::px(1.0)))
        );

        assert!(parse("border: 1px 2px").is_empty(), "two widths");
        assert!(parse("border: 1px solid red blue").is_empty(), "too many");
    }

    #[test]
    fn background_and_text_decoration() {
        let d = parse("background: url(x.png) no-repeat #fff");
        assert_eq!(d.len(), 6, "colour, image, repeat, position, size, clip");
        assert_eq!(
            d[1].value,
            Value::BackgroundImages(Arc::new(vec![crate::visual::BackgroundImage::Url(
                "x.png".into()
            )]))
        );
        assert_eq!(
            d[0].value,
            Value::Color(ColorValue::Color(luma_css::Color::WHITE))
        );
        let d = parse("background: url(x.png)");
        assert_eq!(
            d[0].value,
            Value::Color(ColorValue::Color(luma_css::Color::TRANSPARENT))
        );
        let d = parse("text-decoration: underline red wavy");
        assert_eq!(
            d[0].value,
            Value::TextDecoration(TextDecoration {
                underline: true,
                ..Default::default()
            })
        );
        let d = parse("text-decoration-line: underline line-through");
        assert!(matches!(
            d[0].value,
            Value::TextDecoration(TextDecoration {
                underline: true,
                line_through: true,
                overline: false
            })
        ));
        assert!(parse("text-decoration-line: underline underline").is_empty());
    }

    #[test]
    fn font_values() {
        assert_eq!(
            parse("font-family: 'Helvetica Neue', Arial Black, SANS-SERIF")[0].value,
            Value::FontFamily(vec![
                "Helvetica Neue".into(),
                "Arial Black".into(),
                "sans-serif".into()
            ])
        );
        assert!(parse("font-family: 'a',").is_empty());
        assert_eq!(
            parse("font-size: 1.5em")[0].value,
            Value::FontSize(FontSizeSpec::Length(LengthPercentage::Length(Length::new(
                1.5,
                LengthUnit::Em
            ))))
        );
        assert_eq!(
            parse("font-size: large")[0].value,
            Value::FontSize(FontSizeSpec::Absolute(18.0))
        );
        assert_eq!(
            parse("font-weight: bold")[0].value,
            Value::FontWeight(FontWeightSpec::Absolute(700))
        );
        assert_eq!(
            parse("font-weight: 350")[0].value,
            Value::FontWeight(FontWeightSpec::Absolute(350))
        );
        assert_eq!(
            parse("line-height: 1.5")[0].value,
            Value::LineHeight(LineHeightSpec::Number(1.5))
        );
    }

    /// `(grow, shrink, basis)` from a `flex` declaration.
    fn flex(src: &str) -> Option<(Value, Value, Value)> {
        let d = parse(src);
        if d.is_empty() {
            return None;
        }
        assert_eq!(
            d.iter().map(|d| d.longhand).collect::<Vec<_>>(),
            [
                Longhand::FlexGrow,
                Longhand::FlexShrink,
                Longhand::FlexBasis
            ]
        );
        Some((d[0].value.clone(), d[1].value.clone(), d[2].value.clone()))
    }

    fn basis_px(v: f32) -> Value {
        Value::FlexBasis(SpecFlexBasis::Length(LengthPercentage::Length(Length::px(
            v,
        ))))
    }

    fn basis_pct(v: f32) -> Value {
        Value::FlexBasis(SpecFlexBasis::Length(LengthPercentage::Percentage(v)))
    }

    #[test]
    fn flex_shorthand_forms() {
        let n = Value::Number;
        let auto = Value::FlexBasis(SpecFlexBasis::Auto);
        assert_eq!(flex("flex: 1"), Some((n(1.0), n(1.0), basis_pct(0.0))));
        assert_eq!(flex("flex: auto"), Some((n(1.0), n(1.0), auto.clone())));
        assert_eq!(flex("flex: none"), Some((n(0.0), n(0.0), auto.clone())));
        assert_eq!(
            flex("flex: initial"),
            Some((Value::Initial, Value::Initial, Value::Initial)),
            "the CSS-wide keyword; each longhand's initial value is 0 1 auto"
        );
        assert_eq!(
            flex("flex: 2 1 100px"),
            Some((n(2.0), n(1.0), basis_px(100.0)))
        );
        assert_eq!(flex("flex: 30%"), Some((n(1.0), n(1.0), basis_pct(30.0))));
        assert_eq!(flex("flex: 2 3"), Some((n(2.0), n(3.0), basis_pct(0.0))));
        assert_eq!(
            flex("flex: 3 10em"),
            Some((
                n(3.0),
                n(1.0),
                Value::FlexBasis(SpecFlexBasis::Length(LengthPercentage::Length(
                    Length::new(10.0, LengthUnit::Em)
                )))
            ))
        );
        assert_eq!(
            flex("flex: 100px 2"),
            Some((n(2.0), n(1.0), basis_px(100.0))),
            "basis first"
        );
        assert_eq!(
            flex("flex: content"),
            Some((n(1.0), n(1.0), Value::FlexBasis(SpecFlexBasis::Content)))
        );
        // A unitless zero is a factor unless two factors precede it.
        assert_eq!(flex("flex: 0"), Some((n(0.0), n(1.0), basis_pct(0.0))));
        assert_eq!(flex("flex: 1 0"), Some((n(1.0), n(0.0), basis_pct(0.0))));
        assert_eq!(flex("flex: 1 1 0"), Some((n(1.0), n(1.0), basis_px(0.0))));
        // Invalid forms are dropped whole.
        for bad in [
            "flex: -1",
            "flex: 1 2 3",
            "flex: 1 100px 2",
            "flex: 10px 20px",
            "flex: none 1",
            "flex: bogus",
            "flex: 1 -5px",
        ] {
            assert_eq!(flex(bad), None, "{bad}");
        }
    }

    #[test]
    fn flex_longhands() {
        assert_eq!(
            parse("flex-direction: column-reverse")[0].value,
            Value::FlexDirection(FlexDirection::ColumnReverse)
        );
        assert_eq!(
            parse("flex-wrap: wrap-reverse")[0].value,
            Value::FlexWrap(FlexWrap::WrapReverse)
        );
        assert_eq!(parse("flex-grow: 2.5")[0].value, Value::Number(2.5));
        assert!(parse("flex-grow: -1").is_empty());
        assert!(parse("flex-shrink: 1px").is_empty());
        assert_eq!(
            parse("flex-basis: content")[0].value,
            Value::FlexBasis(SpecFlexBasis::Content)
        );
        assert_eq!(parse("flex-basis: 25%")[0].value, basis_pct(25.0));
        assert!(parse("flex-basis: -10px").is_empty());
        assert_eq!(parse("order: -2")[0].value, Value::Integer(-2));
        assert!(parse("order: 1.5").is_empty());
        assert_eq!(
            parse("justify-content: space-evenly")[0].value,
            Value::JustifyContent(JustifyContent::SpaceEvenly)
        );
        assert_eq!(
            parse("justify-content: safe center")[0].value,
            Value::JustifyContent(JustifyContent::Center)
        );
        assert_eq!(
            parse("justify-content: right")[0].value,
            Value::JustifyContent(JustifyContent::Right)
        );
        assert!(parse("justify-content: baseline").is_empty());
        assert_eq!(
            parse("align-items: first baseline")[0].value,
            Value::AlignItems(AlignItems::Baseline)
        );
        assert_eq!(
            parse("align-items: self-end")[0].value,
            Value::AlignItems(AlignItems::FlexEnd)
        );
        assert_eq!(parse("align-self: auto")[0].value, Value::AlignSelf(None));
        assert_eq!(
            parse("align-self: center")[0].value,
            Value::AlignSelf(Some(AlignItems::Center))
        );
        assert_eq!(
            parse("align-content: space-around")[0].value,
            Value::AlignContent(AlignContent::SpaceAround)
        );
        assert_eq!(
            parse("row-gap: normal")[0].value,
            Value::LengthPct(LengthPercentage::Length(Length::px(0.0)))
        );
        assert!(parse("column-gap: -1px").is_empty());
    }

    #[test]
    fn flex_flow_and_gap_shorthands() {
        let d = parse("flex-flow: wrap column");
        assert_eq!(d[0].value, Value::FlexDirection(FlexDirection::Column));
        assert_eq!(d[1].value, Value::FlexWrap(FlexWrap::Wrap));
        let d = parse("flex-flow: row-reverse");
        assert_eq!(d[1].value, Value::FlexWrap(FlexWrap::Nowrap), "reset");
        assert!(parse("flex-flow: wrap wrap").is_empty());

        let px = |v: f32| Value::LengthPct(LengthPercentage::Length(Length::px(v)));
        let d = parse("gap: 10px");
        assert_eq!(lhs("gap: 1px"), [Longhand::RowGap, Longhand::ColumnGap]);
        assert_eq!(
            (d[0].value.clone(), d[1].value.clone()),
            (px(10.0), px(10.0))
        );
        let d = parse("gap: 10px 5%");
        assert_eq!(
            (d[0].value.clone(), d[1].value.clone()),
            (
                px(10.0),
                Value::LengthPct(LengthPercentage::Percentage(5.0))
            )
        );
        assert!(parse("gap: 1px 2px 3px").is_empty());
        assert_eq!(
            parse("display: inline-flex")[0].value,
            Value::Display(Display::InlineFlex)
        );
    }

    #[test]
    fn math_functions_in_grammars() {
        assert!(matches!(
            parse("width: calc(100% - 16px)")[0].value,
            Value::Size(SpecSize::Length(LengthPercentage::Calc(_)))
        ));
        assert!(matches!(
            parse("padding: min(10px, 5%) 0")[0].value,
            Value::LengthPct(LengthPercentage::Calc(_))
        ));
        assert!(parse("width: calc(1px + 1)").is_empty(), "type error");
        assert!(parse("width: calc(1px+1px)").is_empty(), "needs whitespace");
        assert!(parse("width: calc(2)").is_empty(), "number for a length");
        assert!(
            parse("border-width: calc(10%)").is_empty(),
            "no percentages"
        );
        assert_eq!(parse("flex-grow: calc(1 + 1)")[0].value, Value::Number(2.0));
        assert_eq!(
            parse("flex-grow: calc(0 - 5)")[0].value,
            Value::Number(0.0),
            "clamped"
        );
        assert_eq!(
            parse("order: calc(2 * 3.4)")[0].value,
            Value::Integer(7),
            "rounded"
        );
        assert_eq!(
            parse("font-weight: calc(400 + 300)")[0].value,
            Value::FontWeight(FontWeightSpec::Absolute(700))
        );
        assert_eq!(
            parse("line-height: calc(1.5 * 2)")[0].value,
            Value::LineHeight(LineHeightSpec::Number(3.0))
        );
        assert!(matches!(
            parse("line-height: calc(1em + 4px)")[0].value,
            Value::LineHeight(LineHeightSpec::Length(LengthPercentage::Calc(_)))
        ));
    }

    #[test]
    fn box_sizing() {
        assert_eq!(
            parse("box-sizing: border-box")[0].value,
            Value::BoxSizing(BoxSizing::BorderBox)
        );
        assert!(parse("box-sizing: padding-box").is_empty());
    }

    fn font(src: &str) -> Option<Vec<Value>> {
        let d = parse(src);
        if d.is_empty() {
            return None;
        }
        assert_eq!(d.iter().map(|d| d.longhand).collect::<Vec<_>>(), FONT);
        Some(d.into_iter().map(|d| d.value).collect())
    }

    #[test]
    fn font_shorthand() {
        let px = |v| FontSizeSpec::Length(LengthPercentage::Length(Length::px(v)));
        let f = font("font: italic bold 12px/30px Georgia, serif").unwrap();
        assert_eq!(f[0], Value::FontStyle(FontStyle::Italic));
        assert_eq!(f[1], Value::FontWeight(FontWeightSpec::Absolute(700)));
        assert_eq!(f[2], Value::FontSize(px(12.0)));
        assert_eq!(
            f[3],
            Value::LineHeight(LineHeightSpec::Length(LengthPercentage::Length(
                Length::px(30.0)
            )))
        );
        assert_eq!(
            f[4],
            Value::FontFamily(vec!["Georgia".into(), "serif".into()])
        );

        // Omitted parts are reset, line-height included.
        let f = font("font: 1.2em 'Fira Sans', sans-serif").unwrap();
        assert_eq!(f[0], Value::FontStyle(FontStyle::Normal));
        assert_eq!(f[1], Value::FontWeight(FontWeightSpec::Absolute(400)));
        assert_eq!(f[3], Value::LineHeight(LineHeightSpec::Normal));

        let f = font("font: normal small-caps 600 condensed 80%/1.4 monospace").unwrap();
        assert_eq!(f[1], Value::FontWeight(FontWeightSpec::Absolute(600)));
        assert_eq!(
            f[2],
            Value::FontSize(FontSizeSpec::Length(LengthPercentage::Percentage(80.0)))
        );
        assert_eq!(f[3], Value::LineHeight(LineHeightSpec::Number(1.4)));

        let f = font("font: menu").unwrap();
        assert_eq!(f[2], Value::FontSize(FontSizeSpec::Absolute(13.0)));
        assert_eq!(f[4], Value::Initial);
        assert_eq!(font("font: inherit").unwrap()[3], Value::Inherit);

        for bad in [
            "font: 12px",
            "font: bold serif",
            "font: 12px/ serif",
            "font: italic italic 12px serif",
            "font: normal normal normal normal normal 12px serif",
            "font: 12px serif,",
        ] {
            assert_eq!(font(bad), None, "{bad}");
        }
    }

    #[test]
    fn logical_properties_map_to_physical_ones() {
        let longhands = |css: &str| -> Vec<Longhand> {
            luma_css::parse_declaration_list(css)
                .iter()
                .flat_map(parse_declaration)
                .map(|d| d.longhand)
                .collect()
        };
        assert_eq!(
            longhands("padding-inline: 1px 2px; margin-block: auto"),
            [
                Longhand::PaddingLeft,
                Longhand::PaddingRight,
                Longhand::MarginTop,
                Longhand::MarginBottom
            ]
        );
        assert_eq!(longhands("inline-size: 5px"), [Longhand::Width]);
        assert_eq!(longhands("inset-inline-start: 0"), [Longhand::Left]);
        assert_eq!(longhands("padding-block: var(--x)").len(), 2);
        assert_eq!(longhands("border-inline: 1px solid red").len(), 6);
        assert_eq!(longhands("margin-inline: inherit").len(), 2);
        assert!(longhands("padding-inline: 1px 2px 3px").is_empty());
    }
}
