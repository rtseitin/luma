//! Flex layout: the [CSS Flexible Box Layout Level 1 §9][algo] algorithm.
//!
//! [algo]: https://www.w3.org/TR/css-flexbox-1/#layout-algorithm
//!
//! [`Ctx::layout_flex`] lays out the items of one flex container into its
//! content box. The steps, each a separate function below:
//!
//! 1. Resolve each item's margins, edges, and flex base size and
//!    hypothetical main size (§9.2), with the automatic minimum size of
//!    §4.5 for `min-width`/`min-height: auto`.
//! 2. Collect items into flex lines (§9.3).
//! 3. Resolve flexible lengths per line (§9.7).
//! 4. Determine hypothetical cross sizes by laying each item out at its
//!    used main size, then line cross sizes, `align-content: stretch`, and
//!    `align-self: stretch` (§9.4).
//! 5. Main-axis alignment: `auto` margins, then `justify-content` (§9.5).
//! 6. Cross-axis alignment: `auto` margins, `align-self`, and
//!    `align-content` (§9.6).
//!
//! Items are laid out more than once (to measure their content, at their
//! used main size, and stretched), so measuring layouts go through
//! [`Ctx::measure_block_at`], which caches them and discards their boxes.
//!
//! Simplifications: horizontal writing mode, content-box sizing, and no
//! `overflow` (so the automatic minimum size always applies). Baseline
//! alignment uses first baselines and only applies to rows; it acts like
//! `flex-start` under `wrap-reverse`. A percentage `flex-basis` against an
//! indefinite container size is `content`. Out of scope: `visibility:
//! collapse`, fragmentation, absolutely positioned items, and last-baseline
//! alignment.

use std::ops::Range;

use luma_style::{
    AlignContent, AlignItems, ComputedStyle, FlexBasis, FlexWrap, JustifyContent, LengthPct, Size,
};

use crate::block::{BlockHeight, ContentOut, Ctx, MarginSet};
use crate::box_tree::{BoxIdx, Kind};
use crate::geometry::{
    MAX_LENGTH, border_edges, box_sizing_edges, clamp_min_max, content_size, resolve_edges,
    resolve_lp, resolve_max, resolve_size, resolve_size_indefinite, sanitize,
};
use crate::tree::LayoutBoxId;

/// Floating-point slack when deciding whether an item still fits on a
/// line, so that e.g. three `33.333%` items share one.
const FIT_EPSILON: f32 = 1e-3;

/// The sizing state of one item during §9.7, all in content-box terms
/// along the main axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Flexible {
    /// The flex base size.
    pub(crate) base: f32,
    /// The base size clamped by `min` and `max`.
    pub(crate) hypothetical: f32,
    /// Minimum main size (the automatic minimum for `auto`).
    pub(crate) min: f32,
    /// Maximum main size; infinite for `none`.
    pub(crate) max: f32,
    /// `flex-grow`
    pub(crate) grow: f32,
    /// `flex-shrink`
    pub(crate) shrink: f32,
    /// Main-axis margins (`auto` as zero), borders, and padding.
    pub(crate) outer_extra: f32,
    /// The target, and finally the used, main size.
    pub(crate) target: f32,
    frozen: bool,
}

impl Flexible {
    /// An item with no min/max constraint beyond `[0, ∞)` and no edges.
    #[cfg(test)]
    fn new(base: f32, grow: f32, shrink: f32) -> Self {
        Self::constrained(base, grow, shrink, 0.0, f32::INFINITY, 0.0)
    }

    pub(crate) fn constrained(
        base: f32,
        grow: f32,
        shrink: f32,
        min: f32,
        max: f32,
        outer_extra: f32,
    ) -> Self {
        let hypothetical = clamp_min_max(base, Some(min), Some(max));
        Self {
            base,
            hypothetical,
            min,
            max,
            grow,
            shrink,
            outer_extra,
            target: hypothetical,
            frozen: false,
        }
    }
}

/// Step 2 (§9.3): break items, given their hypothetical outer main sizes,
/// into lines no longer than `limit`. Without `wrap` everything is one
/// line. An item that alone exceeds the limit gets a line of its own.
pub(crate) fn collect_lines(outer: &[f32], limit: f32, gap: f32, wrap: bool) -> Vec<Range<usize>> {
    if outer.is_empty() {
        return Vec::new();
    }
    if !wrap {
        return std::iter::once(0..outer.len()).collect();
    }
    let mut lines = Vec::new();
    let mut start = 0;
    let mut used = 0.0f32;
    for (i, &size) in outer.iter().enumerate() {
        if i == start {
            used = size;
        } else if used + gap + size > limit + FIT_EPSILON {
            lines.push(start..i);
            start = i;
            used = size;
        } else {
            used += gap + size;
        }
    }
    lines.push(start..outer.len());
    lines
}

/// Step 3 (§9.7): resolve the flexible lengths of one line's items so
/// their outer sizes plus `gap`s fill `inner_main`, as far as their flex
/// factors and min/max constraints allow. Sets each item's `target`.
pub(crate) fn resolve_flexible_lengths(items: &mut [Flexible], inner_main: f32, gap: f32) {
    let n = items.len();
    if n == 0 {
        return;
    }
    let gaps = gap * (n - 1) as f32;
    let hypothetical_sum: f32 = items
        .iter()
        .map(|i| i.hypothetical + i.outer_extra)
        .sum::<f32>()
        + gaps;
    // 1. Grow if the items fit, shrink otherwise.
    let growing = hypothetical_sum < inner_main;
    let factor = |i: &Flexible| {
        let f = if growing { i.grow } else { i.shrink };
        f.clamp(0.0, MAX_LENGTH)
    };

    // 2. Inflexible items are frozen at their hypothetical size.
    for item in items.iter_mut() {
        item.target = item.hypothetical;
        item.frozen = factor(item) == 0.0
            || (growing && item.base > item.hypothetical)
            || (!growing && item.base < item.hypothetical);
    }

    // 3. Free space: frozen items count at their target, the rest at their
    // base size.
    let free_space = |items: &[Flexible]| {
        inner_main
            - gaps
            - items
                .iter()
                .map(|i| i.outer_extra + if i.frozen { i.target } else { i.base })
                .sum::<f32>()
    };
    let initial_free = free_space(items);

    // 4. Each pass freezes at least one item, so n passes always suffice.
    for _ in 0..n {
        if items.iter().all(|i| i.frozen) {
            break;
        }
        // b. Remaining free space, limited when the factors sum below 1.
        let mut remaining = free_space(items);
        let factor_sum: f32 = items.iter().filter(|i| !i.frozen).map(factor).sum();
        if factor_sum < 1.0 {
            let scaled = initial_free * factor_sum;
            if scaled.abs() < remaining.abs() {
                remaining = scaled;
            }
        }

        // c. Distribute it in proportion to the flex factors (shrinking
        // scales them by the base size, so big items give up more).
        if remaining != 0.0 {
            if growing {
                for item in items.iter_mut().filter(|i| !i.frozen) {
                    item.target = item.base + remaining * factor(item) / factor_sum;
                }
            } else {
                let scaled_sum: f32 = items
                    .iter()
                    .filter(|i| !i.frozen)
                    .map(|i| factor(i) * i.base)
                    .sum();
                for item in items.iter_mut().filter(|i| !i.frozen) {
                    item.target = if scaled_sum > 0.0 {
                        item.base - remaining.abs() * factor(item) * item.base / scaled_sum
                    } else {
                        item.base
                    };
                }
            }
        } else {
            for item in items.iter_mut().filter(|i| !i.frozen) {
                item.target = item.base;
            }
        }

        // d. Clamp to min/max and total the adjustments.
        let mut total = 0.0f32;
        let mut violations = vec![0.0f32; n];
        for (item, v) in items.iter_mut().zip(&mut violations) {
            if item.frozen {
                continue;
            }
            let target = sanitize(item.target);
            let clamped = clamp_min_max(target, Some(item.min), Some(item.max));
            *v = clamped - target;
            item.target = clamped;
            total += *v;
        }

        // e. Freeze everything if nothing was clamped; otherwise freeze the
        // items clamped in the direction of the total adjustment.
        for (item, &v) in items.iter_mut().zip(&violations) {
            if item.frozen {
                continue;
            }
            item.frozen = total == 0.0 || (total > 0.0 && v > 0.0) || (total < 0.0 && v < 0.0);
        }
    }
}

/// How free space is spread around and between a run of boxes (items on
/// a line, or lines in a container).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Distribution {
    Start,
    End,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// Steps 5 and 6: `(offset before the first box, extra space between
/// each pair)` for `n` boxes with `free` space left over, per CSS Box
/// Alignment's fallbacks: the `space-*` values act like `start`
/// (`space-between`) or `center` (the others) when there is no positive
/// space to spread, and `space-between` with one box is `start`.
pub(crate) fn distribute(free: f32, n: usize, d: Distribution) -> (f32, f32) {
    let n_f = n.max(1) as f32;
    match d {
        Distribution::Start => (0.0, 0.0),
        Distribution::End => (free, 0.0),
        Distribution::Center => (free / 2.0, 0.0),
        Distribution::SpaceBetween if free > 0.0 && n > 1 => (0.0, free / (n_f - 1.0)),
        Distribution::SpaceBetween => (0.0, 0.0),
        Distribution::SpaceAround if free > 0.0 => (free / n_f / 2.0, free / n_f),
        Distribution::SpaceEvenly if free > 0.0 => (free / (n_f + 1.0), free / (n_f + 1.0)),
        Distribution::SpaceAround | Distribution::SpaceEvenly => (free / 2.0, 0.0),
    }
}

/// `justify-content` as a distribution in flex-flow order (from
/// main-start). `start`/`end`/`left`/`right` name physical sides, which
/// are the flex end in reversed directions; `left`/`right` act like
/// `start` on a vertical main axis.
fn justify_distribution(j: JustifyContent, row: bool, reverse: bool) -> Distribution {
    let toward_start = |at_start: bool| {
        if at_start != reverse {
            Distribution::Start
        } else {
            Distribution::End
        }
    };
    match j {
        JustifyContent::Normal | JustifyContent::FlexStart => Distribution::Start,
        JustifyContent::FlexEnd => Distribution::End,
        JustifyContent::Start => toward_start(true),
        JustifyContent::End => toward_start(false),
        JustifyContent::Left => toward_start(true),
        JustifyContent::Right => toward_start(!row),
        JustifyContent::Center => Distribution::Center,
        JustifyContent::SpaceBetween => Distribution::SpaceBetween,
        JustifyContent::SpaceAround => Distribution::SpaceAround,
        JustifyContent::SpaceEvenly => Distribution::SpaceEvenly,
    }
}

/// `align-content` other than `stretch`, as a distribution.
fn align_content_distribution(a: AlignContent) -> Distribution {
    match a {
        AlignContent::Normal | AlignContent::Stretch | AlignContent::FlexStart => {
            Distribution::Start
        }
        AlignContent::FlexEnd => Distribution::End,
        AlignContent::Center => Distribution::Center,
        AlignContent::SpaceBetween => Distribution::SpaceBetween,
        AlignContent::SpaceAround => Distribution::SpaceAround,
        AlignContent::SpaceEvenly => Distribution::SpaceEvenly,
    }
}

/// Where an item's margin box sits within its line along the cross axis,
/// measured from the line's cross-start edge, and its used cross margins
/// `(start, end)`. `free` is the line's cross size minus the item's outer
/// cross size with `auto` margins as zero. `auto` margins absorb positive
/// free space first and disable `align-self`.
pub(crate) fn cross_offset(
    align: AlignItems,
    margins: (Option<f32>, Option<f32>),
    free: f32,
    baseline_shift: f32,
) -> (f32, (f32, f32)) {
    let f = free.max(0.0);
    match margins {
        (None, None) => (0.0, (f / 2.0, f / 2.0)),
        (None, Some(end)) => (0.0, (f, end)),
        (Some(start), None) => (0.0, (start, f)),
        (Some(start), Some(end)) => {
            let offset = match align {
                AlignItems::Normal | AlignItems::Stretch | AlignItems::FlexStart => 0.0,
                AlignItems::FlexEnd => free,
                AlignItems::Center => free / 2.0,
                AlignItems::Baseline => baseline_shift,
            };
            (offset, (start, end))
        }
    }
}

/// One flex item while its container is laid out. Margins and edges are
/// split by axis into `(left or top, right or bottom)` pairs.
struct Item {
    bx: BoxIdx,
    /// `align-self`, with `auto` resolved through the container's
    /// `align-items` and `normal` as `stretch`.
    align: AlignItems,
    /// Main-axis margins; `None` is `auto`.
    main_margin: (Option<f32>, Option<f32>),
    /// Cross-axis margins; `None` is `auto`.
    cross_margin: (Option<f32>, Option<f32>),
    /// Padding plus border along the main axis.
    main_edges: (f32, f32),
    /// Padding plus border along the cross axis.
    cross_edges: (f32, f32),
    flex: Flexible,
    /// The cross-size property, if definite (content box).
    cross_specified: Option<f32>,
    min_cross: f32,
    max_cross: Option<f32>,
    /// The hypothetical, then the used, content-box cross size.
    cross: f32,
    /// First baseline from the border-box top, for rows.
    baseline: Option<f32>,
}

impl Item {
    fn cross_margins_sum(&self) -> f32 {
        self.cross_margin.0.unwrap_or(0.0) + self.cross_margin.1.unwrap_or(0.0)
    }

    /// Outer cross size with `auto` margins as zero.
    fn outer_cross(&self) -> f32 {
        self.cross + self.cross_edges.0 + self.cross_edges.1 + self.cross_margins_sum()
    }

    /// §9.4 step 11: `align-self: stretch` applies to items with an `auto`
    /// cross size and no `auto` cross margins.
    fn stretches(&self) -> bool {
        self.align == AlignItems::Stretch
            && self.cross_specified.is_none()
            && self.cross_margin.0.is_some()
            && self.cross_margin.1.is_some()
    }

    /// Whether the item takes part in baseline alignment (rows only; the
    /// alignment was already turned into `flex-start` for columns).
    fn baseline_aligned(&self) -> bool {
        self.align == AlignItems::Baseline
            && self.cross_margin.0.is_some()
            && self.cross_margin.1.is_some()
    }

    /// The first baseline measured from the margin-box cross-start edge;
    /// items without one use their border-box bottom.
    fn outer_baseline(&self) -> f32 {
        let border_box = self.cross + self.cross_edges.0 + self.cross_edges.1;
        self.cross_margin.0.unwrap_or(0.0) + self.baseline.unwrap_or(border_box)
    }
}

/// The container-wide facts every step needs.
struct Container {
    row: bool,
    reverse: bool,
    wrap: bool,
    wrap_reverse: bool,
    /// Content-box width (always definite).
    width: f32,
    /// Content-box height, if definite.
    height: Option<f32>,
    main_gap: f32,
    cross_gap: f32,
}

/// Where an out-of-flow child of a flex container with `container` style
/// goes as the sole item: `(x, y)` fractions of the free space
/// (CSS Flexbox 1 §4.1, §8.2, §8.3). `space-between` packs at the start,
/// `space-around` and `space-evenly` centre; reversed axes flip.
fn static_alignment(container: &ComputedStyle, child: &ComputedStyle, c: &Container) -> (f32, f32) {
    use luma_style::{AlignItems, JustifyContent as J};
    let mut main = match container.justify_content {
        J::Center | J::SpaceAround | J::SpaceEvenly => 0.5,
        J::FlexEnd => 1.0,
        J::End | J::Right if c.row => 1.0,
        J::End => 1.0,
        _ => 0.0,
    };
    // `flex-start`/`flex-end` follow the main axis's direction; `start`,
    // `end`, `left` and `right` don't.
    let directional = matches!(
        container.justify_content,
        J::FlexStart | J::FlexEnd | J::Normal | J::SpaceBetween
    );
    if c.reverse && directional {
        main = 1.0 - main;
    }
    let mut cross = match child.align_self.unwrap_or(container.align_items) {
        AlignItems::Center => 0.5,
        AlignItems::FlexEnd => 1.0,
        _ => 0.0,
    };
    if c.wrap_reverse {
        cross = 1.0 - cross;
    }
    if c.row { (main, cross) } else { (cross, main) }
}

impl Container {
    fn of(style: &ComputedStyle, width: f32, height: Option<f32>) -> Self {
        let row = style.flex_direction.is_row();
        let column_gap = resolve_lp(style.column_gap, width).max(0.0);
        // A percentage row gap against an indefinite height is zero.
        let row_gap = resolve_lp(style.row_gap, height.unwrap_or(0.0)).max(0.0);
        let (main_gap, cross_gap) = if row {
            (column_gap, row_gap)
        } else {
            (row_gap, column_gap)
        };
        Self {
            row,
            reverse: style.flex_direction.is_reverse(),
            wrap: style.flex_wrap != FlexWrap::Nowrap,
            wrap_reverse: style.flex_wrap == FlexWrap::WrapReverse,
            width,
            height,
            main_gap,
            cross_gap,
        }
    }

    /// The containing block size along the main axis, if definite.
    fn main_cb(&self) -> Option<f32> {
        if self.row {
            Some(self.width)
        } else {
            self.height
        }
    }

    /// The containing block size along the cross axis, if definite.
    fn cross_cb(&self) -> Option<f32> {
        if self.row {
            self.height
        } else {
            Some(self.width)
        }
    }
}

impl Ctx<'_> {
    /// Lay out the items of flex container `bx` (whose layout box is `id`)
    /// into a content box `width` wide and, if definite, `height` tall.
    /// `min_height`/`max_height` bound an `auto` height. Returns the
    /// content height the items need, with the container's first baseline
    /// (its first item's, or the shared baseline of its first line).
    pub(crate) fn layout_flex(
        &mut self,
        bx: BoxIdx,
        id: LayoutBoxId,
        width: f32,
        height: Option<f32>,
        min_height: f32,
        max_height: Option<f32>,
    ) -> ContentOut {
        let style = self.bt.get(bx).style.clone();
        self.note_percent_heights(bx, height);
        let c = Container::of(&style, width, height);
        // Out-of-flow children are not items; their static position is
        // where they would be as the container's sole item (CSS Flexbox 1
        // §4.1), placed once the container's size is known.
        let (placeholders, children): (Vec<BoxIdx>, Vec<BoxIdx>) = self
            .bt
            .get(bx)
            .children
            .iter()
            .partition(|&&c| self.bt.get(c).kind.is_placeholder());

        // Step 1: margins, edges, base and hypothetical main sizes.
        let mut items: Vec<Item> = children
            .iter()
            .map(|&child| self.flex_item(child, &style, &c))
            .collect();

        // Step 2: lines. A column with an indefinite height only wraps
        // at its `max-height`.
        let outer: Vec<f32> = items
            .iter()
            .map(|i| i.flex.hypothetical + i.flex.outer_extra)
            .collect();
        let main_limit = if c.row {
            width
        } else {
            height.or(max_height).unwrap_or(f32::INFINITY)
        };
        let lines = collect_lines(&outer, main_limit, c.main_gap, c.wrap);
        let inner_main = if c.row {
            width
        } else {
            height.unwrap_or_else(|| {
                let longest = lines
                    .iter()
                    .map(|l| {
                        outer[l.clone()].iter().sum::<f32>()
                            + c.main_gap * l.len().saturating_sub(1) as f32
                    })
                    .fold(0.0, f32::max);
                clamp_min_max(longest, Some(min_height), max_height)
            })
        };

        // Step 3: flexible lengths.
        for line in &lines {
            let mut flex: Vec<Flexible> = items[line.clone()].iter().map(|i| i.flex).collect();
            resolve_flexible_lengths(&mut flex, inner_main, c.main_gap);
            for (item, f) in items[line.clone()].iter_mut().zip(flex) {
                item.flex = f;
            }
        }

        // Step 4: cross sizes.
        for item in &mut items {
            self.hypothetical_cross(item, &c);
        }
        let mut line_cross: Vec<f32> = lines
            .iter()
            .map(|l| line_cross_size(&items[l.clone()], &c, min_height, max_height))
            .collect();
        let lines_sum = line_cross.iter().sum::<f32>()
            + c.cross_gap * line_cross.len().saturating_sub(1) as f32;
        let inner_cross = c
            .cross_cb()
            .unwrap_or_else(|| clamp_min_max(lines_sum, Some(min_height), max_height));
        let (mut line_pos, mut line_between) = (0.0, 0.0);
        if c.wrap && !lines.is_empty() {
            let free = inner_cross - lines_sum;
            match style.align_content {
                AlignContent::Normal | AlignContent::Stretch => {
                    if free > 0.0 {
                        let share = free / lines.len() as f32;
                        line_cross.iter_mut().for_each(|lc| *lc += share);
                    }
                }
                other => {
                    (line_pos, line_between) =
                        distribute(free, lines.len(), align_content_distribution(other));
                }
            }
        }
        for (line, &lc) in lines.iter().zip(&line_cross) {
            for item in &mut items[line.clone()] {
                if item.stretches() {
                    let edges = item.cross_edges.0 + item.cross_edges.1;
                    let stretched = lc - item.cross_margins_sum() - edges;
                    item.cross = clamp_min_max(stretched, Some(item.min_cross), item.max_cross);
                }
            }
        }

        // Steps 5 and 6: final layout and placement.
        let justify = justify_distribution(style.justify_content, c.row, c.reverse);
        let mut first_baseline = None;
        for (n, (line, &lc)) in lines.iter().zip(&line_cross).enumerate() {
            let cross_start = if c.wrap_reverse {
                inner_cross - line_pos - lc
            } else {
                line_pos
            };
            let baseline = self.place_line(
                &mut items[line.clone()],
                id,
                &c,
                inner_main,
                (cross_start, lc),
                justify,
            );
            if n == 0 {
                first_baseline = baseline;
            }
            line_pos += lc + c.cross_gap + line_between;
        }

        let content_height = if c.row { inner_cross } else { inner_main };
        let area = crate::Rect::new(0.0, 0.0, width, sanitize(content_height).max(0.0));
        for p in placeholders {
            if let Kind::Placeholder { target, .. } = self.bt.get(p).kind {
                let align = static_alignment(&style, &self.bt.get(target).style, &c);
                self.push_aligned_placeholder(id, target, area, align);
            }
        }
        ContentOut {
            height: sanitize(content_height).max(0.0),
            top_through: MarginSet::default(),
            bottom_through: MarginSet::default(),
            empty: items.is_empty(),
            first_baseline,
            last_baseline: first_baseline,
        }
    }

    /// Step 1 for one item: resolve its margins and edges, its flex base
    /// size (§9.2 step 3), its automatic minimum size (§4.5), and its
    /// hypothetical main size. For columns this also fixes the item's
    /// cross size (its width), since its content height depends on it.
    fn flex_item(&mut self, bx: BoxIdx, container: &ComputedStyle, c: &Container) -> Item {
        let s = self.bt.get(bx).style.clone();
        let padding = resolve_edges(&s.padding, c.width);
        let border = border_edges(&s.border_width);
        let margin = |v: Size| resolve_size(v, c.width);
        let (ml, mr, mt, mb) = (
            margin(s.margin.left),
            margin(s.margin.right),
            margin(s.margin.top),
            margin(s.margin.bottom),
        );
        let horizontal = (padding.left + border.left, padding.right + border.right);
        let vertical = (padding.top + border.top, padding.bottom + border.bottom);
        let (main_margin, cross_margin, main_edges, cross_edges) = if c.row {
            ((ml, mr), (mt, mb), horizontal, vertical)
        } else {
            ((mt, mb), (ml, mr), vertical, horizontal)
        };
        let mut align = match s.align_self.unwrap_or(container.align_items) {
            AlignItems::Normal => AlignItems::Stretch,
            a => a,
        };
        if align == AlignItems::Baseline && (!c.row || c.wrap_reverse) {
            align = AlignItems::FlexStart;
        }

        let (main_prop, cross_prop, min_main_prop, max_main_prop, min_cross_prop, max_cross_prop) =
            if c.row {
                (
                    s.width,
                    s.height,
                    s.min_width,
                    s.max_width,
                    s.min_height,
                    s.max_height,
                )
            } else {
                (
                    s.height,
                    s.width,
                    s.min_height,
                    s.max_height,
                    s.min_width,
                    s.max_width,
                )
            };
        let (sizing_w, sizing_h) = box_sizing_edges(&s, c.width);
        let (sizing_main, sizing_cross) = if c.row {
            (sizing_w, sizing_h)
        } else {
            (sizing_h, sizing_w)
        };
        let non_negative = |v: Option<f32>| v.map(|v| v.max(0.0));
        let main_of = |v: Option<f32>| non_negative(content_size(v, sizing_main));
        let cross_of = |v: Option<f32>| non_negative(content_size(v, sizing_cross));
        let specified_main = main_of(resolve_size_indefinite(main_prop, c.main_cb()));
        let max_main = content_size(resolve_max(max_main_prop, c.main_cb()), sizing_main);
        let cross_specified = cross_of(resolve_size_indefinite(cross_prop, c.cross_cb()));
        let min_cross =
            cross_of(resolve_size_indefinite(min_cross_prop, c.cross_cb())).unwrap_or(0.0);
        let max_cross = content_size(resolve_max(max_cross_prop, c.cross_cb()), sizing_cross);

        let mut item = Item {
            bx,
            align,
            main_margin,
            cross_margin,
            main_edges,
            cross_edges,
            flex: Flexible::constrained(0.0, 0.0, 0.0, 0.0, f32::INFINITY, 0.0),
            cross_specified,
            min_cross,
            max_cross,
            cross: 0.0,
            baseline: None,
        };

        // A column item's width is its cross size, and must be known before
        // its height can be measured: the specified width, the stretched
        // width of a single-line container, or else fit-content.
        if !c.row {
            let edges = cross_edges.0 + cross_edges.1;
            let available = (c.width - item.cross_margins_sum() - edges).max(0.0);
            if cross_specified.is_none()
                && let Some(keyword) = s.width_content
            {
                let (min_c, max_c) = self.intrinsic_widths(bx);
                let w = crate::block::keyword_width(keyword, min_c, max_c, available);
                item.cross_specified = Some(w);
            }
            let width = item.cross_specified.unwrap_or_else(|| {
                if item.stretches() && !c.wrap {
                    available
                } else {
                    let (min_c, max_c) = self.intrinsic_widths(bx);
                    min_c.max(available).min(max_c)
                }
            });
            item.cross = clamp_min_max(width, Some(min_cross), max_cross);
        }

        // The content size along the main axis, measured at most once.
        let mut content_main: Option<f32> = None;
        let mut measure_content = |ctx: &mut Self, item: &Item| -> f32 {
            *content_main.get_or_insert_with(|| {
                if c.row {
                    let kind = &ctx.bt.get(bx).kind;
                    if let Kind::Image(image) | Kind::BlockImage(image) = kind
                        && image.intrinsic().width.is_none()
                    {
                        // An image with only a ratio fills the container.
                        let (width, height) = (c.main_cb(), c.height);
                        return crate::replaced::replaced_size(
                            &s,
                            image.intrinsic(),
                            width,
                            height,
                        )
                        .0;
                    }
                    ctx.content_widths(bx).1
                } else {
                    ctx.measure_block_at(bx, item.cross, BlockHeight::Content, c.width, c.height)
                        .height
                }
            })
        };

        // Like the main size property, `flex-basis` sizes the box that
        // `box-sizing` names.
        let basis = match s.flex_basis {
            FlexBasis::Length(LengthPct::Px(px)) => main_of(Some(sanitize(px))),
            FlexBasis::Length(pct) => main_of(c.main_cb().map(|cb| resolve_lp(pct, cb))),
            FlexBasis::Auto => specified_main,
            FlexBasis::Content => None,
        };
        let base = match basis {
            Some(b) => b,
            None => measure_content(self, &item),
        };

        // §4.5: `min-*: auto` is the content size suggestion (min-content
        // for rows), capped by the maximum and by any specified size.
        let min_main = match min_main_prop {
            // A scroll container's automatic minimum size is zero.
            Size::Auto if s.is_scroll_container() => 0.0,
            Size::Auto => {
                let content = if c.row {
                    self.content_widths(bx).0
                } else {
                    measure_content(self, &item)
                };
                let content = max_main.map_or(content, |m| content.min(m));
                specified_main.map_or(content, |sz| sz.min(content))
            }
            l => main_of(resolve_size_indefinite(l, c.main_cb())).unwrap_or(0.0),
        };

        let margins = main_margin.0.unwrap_or(0.0) + main_margin.1.unwrap_or(0.0);
        item.flex = Flexible::constrained(
            sanitize(base),
            s.flex_grow,
            s.flex_shrink,
            sanitize(min_main).max(0.0),
            max_main.unwrap_or(f32::INFINITY),
            sanitize(margins + main_edges.0 + main_edges.1),
        );
        item
    }

    /// §9.4 steps 6–7: a row item's hypothetical cross size is its height
    /// when laid out at its used width. (Column items got theirs in
    /// [`Ctx::flex_item`].)
    fn hypothetical_cross(&mut self, item: &mut Item, c: &Container) {
        if !c.row {
            return;
        }
        let m = self.measure_block_at(
            item.bx,
            item.flex.target,
            BlockHeight::Auto,
            c.width,
            c.height,
        );
        item.cross = m.height;
        item.baseline = m.first_baseline;
    }

    /// Lay out one line's items at their final sizes and position them:
    /// main-axis `auto` margins and `justify-content`, then cross-axis
    /// `auto` margins and `align-self`. `cross` is the line's cross-start
    /// position and cross size. Returns the line's first baseline relative
    /// to the container's content-box top.
    fn place_line(
        &mut self,
        items: &mut [Item],
        container: LayoutBoxId,
        c: &Container,
        inner_main: f32,
        (line_start, line_cross): (f32, f32),
        justify: Distribution,
    ) -> Option<f32> {
        let n = items.len();
        let used: f32 = items
            .iter()
            .map(|i| i.flex.target + i.flex.outer_extra)
            .sum::<f32>()
            + c.main_gap * n.saturating_sub(1) as f32;
        let free = inner_main - used;
        let autos = items
            .iter()
            .map(|i| {
                usize::from(i.main_margin.0.is_none()) + usize::from(i.main_margin.1.is_none())
            })
            .sum::<usize>();
        // `auto` margins take all positive free space before
        // `justify-content` sees any.
        let auto_margin = if free > 0.0 && autos > 0 {
            free / autos as f32
        } else {
            0.0
        };
        let (lead, between) = if auto_margin > 0.0 {
            (0.0, 0.0)
        } else {
            distribute(free, n, justify)
        };

        let line_above = items
            .iter()
            .filter(|i| i.baseline_aligned())
            .map(Item::outer_baseline)
            .fold(None, |m: Option<f32>, b| Some(m.map_or(b, |m| m.max(b))));

        let mut first_baseline = None;
        let mut pos = lead;
        for (k, item) in items.iter_mut().enumerate() {
            let (w, h) = if c.row {
                let h = if item.stretches() {
                    BlockHeight::Definite(item.cross)
                } else {
                    BlockHeight::Auto
                };
                (item.flex.target, h)
            } else {
                (item.cross, BlockHeight::Definite(item.flex.target))
            };
            let out = self.layout_block_at(item.bx, w, h, c.width, c.height);
            if c.row {
                item.cross = out.height;
            }

            // Main axis.
            let m_lo = item.main_margin.0.unwrap_or(auto_margin);
            let m_hi = item.main_margin.1.unwrap_or(auto_margin);
            let outer_main = m_lo + m_hi + item.main_edges.0 + item.main_edges.1 + item.flex.target;
            let outer_start = if c.reverse {
                inner_main - pos - outer_main
            } else {
                pos
            };
            let main = outer_start + m_lo + item.main_edges.0;
            pos += outer_main + c.main_gap + between;

            // Cross axis.
            let free_cross = line_cross - item.outer_cross();
            let shift = line_above.map_or(0.0, |a| a - item.outer_baseline());
            let (offset, (c_lo, c_hi)) =
                cross_offset(item.align, item.cross_margin, free_cross, shift);
            let outer_cross = c_lo + c_hi + item.cross_edges.0 + item.cross_edges.1 + item.cross;
            let outer_start = if c.wrap_reverse {
                line_start + line_cross - offset - outer_cross
            } else {
                line_start + offset
            };
            let cross = outer_start + c_lo + item.cross_edges.0;

            let b = self.get_mut(out.id);
            let (x, y) = if c.row { (main, cross) } else { (cross, main) };
            b.content.x = sanitize(x);
            b.content.y = sanitize(y);
            if c.row {
                (b.margin.left, b.margin.right) = (m_lo, m_hi);
                (b.margin.top, b.margin.bottom) = (c_lo, c_hi);
            } else {
                (b.margin.top, b.margin.bottom) = (m_lo, m_hi);
                (b.margin.left, b.margin.right) = (c_lo, c_hi);
            }
            let border_top = b.content.y - b.padding.top - b.border.top;
            let border_height = b.border_rect().height;
            self.get_mut(container).children.push(out.id);

            // The line's baseline: the shared one if any item is
            // baseline-aligned, else the first item's (synthesised from its
            // border-box bottom if it has none).
            let provides = if line_above.is_some() {
                item.baseline_aligned()
            } else {
                k == 0
            };
            if provides && first_baseline.is_none() {
                first_baseline = Some(border_top + out.first_baseline.unwrap_or(border_height));
            }
        }
        first_baseline.map(sanitize)
    }
}

/// §9.4 step 8: a line's cross size is its largest outer hypothetical
/// cross size, or, for baseline-aligned items, the largest distance above
/// the shared baseline plus the largest below it. A single-line container
/// with a definite cross size uses that; one without clamps the line by
/// its own min/max cross size.
fn line_cross_size(items: &[Item], c: &Container, min_height: f32, max_height: Option<f32>) -> f32 {
    if !c.wrap
        && let Some(cross) = c.cross_cb()
    {
        return cross;
    }
    let mut largest = 0.0f32;
    let mut above = 0.0f32;
    let mut below = 0.0f32;
    for item in items {
        if item.baseline_aligned() {
            let b = item.outer_baseline();
            above = above.max(b);
            below = below.max(item.outer_cross() - b);
        } else {
            largest = largest.max(item.outer_cross());
        }
    }
    let size = largest.max(above + below);
    if c.wrap {
        size
    } else {
        // Only rows get here: a column's cross size (its width) is always
        // definite.
        clamp_min_max(size, Some(min_height), max_height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(items: &[Flexible]) -> Vec<f32> {
        items.iter().map(|i| i.target).collect()
    }

    #[test]
    fn lines_break_when_the_next_item_does_not_fit() {
        assert_eq!(
            collect_lines(&[40.0, 40.0, 40.0], 100.0, 0.0, true),
            [0..2, 2..3]
        );
        let one = |n: usize| std::iter::once(0..n).collect::<Vec<_>>();
        assert_eq!(
            collect_lines(&[40.0, 40.0, 40.0], 100.0, 0.0, false),
            one(3)
        );
        // The gap counts between items, not at the ends.
        assert_eq!(
            collect_lines(&[45.0, 45.0, 45.0], 100.0, 10.0, true),
            [0..2, 2..3]
        );
        assert_eq!(
            collect_lines(&[45.0, 45.0], 100.0, 11.0, true),
            [0..1, 1..2]
        );
        // An oversized item gets a line to itself.
        assert_eq!(
            collect_lines(&[10.0, 500.0, 10.0], 100.0, 0.0, true),
            [0..1, 1..2, 2..3]
        );
        // Rounding error does not push an exactly-fitting item down.
        let third = 100.0f32 / 3.0;
        assert_eq!(collect_lines(&[third; 3], 100.0, 0.0, true), one(3));
        assert!(collect_lines(&[], 100.0, 0.0, true).is_empty());
    }

    #[test]
    fn grow_with_unequal_factors() {
        let mut items = [Flexible::new(0.0, 1.0, 1.0), Flexible::new(0.0, 3.0, 1.0)];
        resolve_flexible_lengths(&mut items, 400.0, 0.0);
        assert_eq!(targets(&items), [100.0, 300.0]);
        // Base sizes are kept; only the free space is split.
        let mut items = [
            Flexible::new(50.0, 1.0, 1.0),
            Flexible::new(150.0, 1.0, 1.0),
        ];
        resolve_flexible_lengths(&mut items, 400.0, 0.0);
        assert_eq!(targets(&items), [150.0, 250.0]);
        // Inflexible items keep their size.
        let mut items = [Flexible::new(50.0, 0.0, 1.0), Flexible::new(50.0, 1.0, 1.0)];
        resolve_flexible_lengths(&mut items, 400.0, 20.0);
        assert_eq!(targets(&items), [50.0, 330.0], "the gap is not free space");
    }

    #[test]
    fn factors_below_one_take_a_fraction_of_the_space() {
        let mut items = [Flexible::new(0.0, 0.25, 1.0)];
        resolve_flexible_lengths(&mut items, 400.0, 0.0);
        assert_eq!(targets(&items), [100.0]);
    }

    #[test]
    fn shrink_is_weighted_by_base_size() {
        // 300 too much; scaled factors 100 and 500 give up 50 and 250.
        let mut items = [
            Flexible::new(100.0, 0.0, 1.0),
            Flexible::new(500.0, 0.0, 1.0),
        ];
        resolve_flexible_lengths(&mut items, 300.0, 0.0);
        assert_eq!(targets(&items), [50.0, 250.0]);
        // flex-shrink: 0 keeps an item at its base size.
        let mut items = [
            Flexible::new(200.0, 0.0, 0.0),
            Flexible::new(200.0, 0.0, 1.0),
        ];
        resolve_flexible_lengths(&mut items, 300.0, 0.0);
        assert_eq!(targets(&items), [200.0, 100.0]);
    }

    #[test]
    fn min_violation_freezes_and_redistributes() {
        // Equal shrink would give 100 each, but the first has min 150; it
        // freezes there and the other takes the rest of the deficit.
        let mut items = [
            Flexible::constrained(200.0, 0.0, 1.0, 150.0, f32::INFINITY, 0.0),
            Flexible::new(200.0, 0.0, 1.0),
        ];
        resolve_flexible_lengths(&mut items, 200.0, 0.0);
        assert_eq!(targets(&items), [150.0, 50.0]);
        // A max violation while growing.
        let mut items = [
            Flexible::constrained(0.0, 1.0, 1.0, 0.0, 50.0, 0.0),
            Flexible::new(0.0, 1.0, 1.0),
        ];
        resolve_flexible_lengths(&mut items, 300.0, 0.0);
        assert_eq!(targets(&items), [50.0, 250.0]);
    }

    #[test]
    fn extreme_values_stay_finite() {
        let mut items = [
            Flexible::new(1e9, 1e30, 1e30),
            Flexible::constrained(0.0, f32::MAX, 0.0, 1e9, f32::INFINITY, 1e7),
            Flexible::new(0.0, 0.0, 0.0),
        ];
        resolve_flexible_lengths(&mut items, 100.0, 1e7);
        for t in targets(&items) {
            assert!(t.is_finite() && t >= 0.0, "{t}");
        }
    }

    #[test]
    fn distribution_and_fallbacks() {
        use Distribution as D;
        assert_eq!(distribute(90.0, 3, D::Start), (0.0, 0.0));
        assert_eq!(distribute(90.0, 3, D::End), (90.0, 0.0));
        assert_eq!(distribute(90.0, 3, D::Center), (45.0, 0.0));
        assert_eq!(distribute(90.0, 3, D::SpaceBetween), (0.0, 45.0));
        assert_eq!(distribute(90.0, 3, D::SpaceAround), (15.0, 30.0));
        assert_eq!(distribute(80.0, 3, D::SpaceEvenly), (20.0, 20.0));
        assert_eq!(distribute(90.0, 1, D::SpaceBetween), (0.0, 0.0));
        assert_eq!(distribute(-20.0, 3, D::SpaceBetween), (0.0, 0.0));
        assert_eq!(distribute(-20.0, 3, D::SpaceAround), (-10.0, 0.0));
        assert_eq!(distribute(-20.0, 3, D::SpaceEvenly), (-10.0, 0.0));
    }

    #[test]
    fn justify_keywords_follow_the_direction() {
        use Distribution as D;
        use JustifyContent as J;
        assert_eq!(justify_distribution(J::FlexEnd, true, true), D::End);
        assert_eq!(justify_distribution(J::Start, true, false), D::Start);
        assert_eq!(
            justify_distribution(J::Start, true, true),
            D::End,
            "row-reverse: the left edge is the flex end"
        );
        assert_eq!(justify_distribution(J::End, true, true), D::Start);
        assert_eq!(justify_distribution(J::Left, true, false), D::Start);
        assert_eq!(justify_distribution(J::Right, true, false), D::End);
        assert_eq!(justify_distribution(J::Right, true, true), D::Start);
        assert_eq!(
            justify_distribution(J::Right, false, false),
            D::Start,
            "left/right are start in columns"
        );
    }

    #[test]
    fn cross_auto_margins_beat_align_self() {
        let (off, m) = cross_offset(AlignItems::FlexEnd, (None, None), 40.0, 0.0);
        assert_eq!((off, m), (0.0, (20.0, 20.0)));
        let (off, m) = cross_offset(AlignItems::Center, (None, Some(5.0)), 40.0, 0.0);
        assert_eq!((off, m), (0.0, (40.0, 5.0)));
        let (off, m) = cross_offset(AlignItems::Center, (Some(0.0), Some(0.0)), 40.0, 0.0);
        assert_eq!((off, m), (20.0, (0.0, 0.0)));
        let (off, _) = cross_offset(AlignItems::Baseline, (Some(0.0), Some(0.0)), 40.0, 7.0);
        assert_eq!(off, 7.0);
        let (_, m) = cross_offset(AlignItems::Center, (None, None), -10.0, 0.0);
        assert_eq!(m, (0.0, 0.0), "no negative auto margins");
    }
}

/// Whole-pipeline tests, one per behaviour: HTML in, rectangles out.
#[cfg(test)]
mod layout_tests {
    use crate::Rect;
    use crate::tests::Laid;

    /// `body` at a 400×300 viewport with no body margin.
    fn page(body: &str) -> Laid {
        Laid::with_viewport(
            &format!("<body style='margin:0; line-height:20px'>{body}"),
            400.0,
            300.0,
        )
    }

    fn rect(l: &Laid, id: &str) -> Rect {
        l.bx(id).content
    }

    fn xs(l: &Laid, ids: &[&str]) -> Vec<f32> {
        ids.iter().map(|id| round(rect(l, id).x)).collect()
    }

    fn ys(l: &Laid, ids: &[&str]) -> Vec<f32> {
        ids.iter().map(|id| round(rect(l, id).y)).collect()
    }

    fn widths(l: &Laid, ids: &[&str]) -> Vec<f32> {
        ids.iter().map(|id| round(rect(l, id).width)).collect()
    }

    fn round(v: f32) -> f32 {
        (v * 100.0).round() / 100.0
    }

    /// Three 50×20 items in a 400×100 row with extra container style.
    fn three(container: &str) -> Laid {
        page(&format!(
            "<div style='display:flex; height:100px; {container}'>\
             <div id=a style='width:50px; height:20px'></div>\
             <div id=b style='width:50px; height:20px'></div>\
             <div id=c style='width:50px; height:20px'></div></div>"
        ))
    }

    #[test]
    fn grow_with_unequal_factors() {
        let l = page(
            "<div style='display:flex'>\
             <div id=a style='flex-grow:1'></div><div id=b style='flex-grow:3'></div></div>\
             <div style='display:flex'>\
             <div id=c style='width:50px; flex-grow:1'></div>\
             <div id=d style='width:150px; flex-grow:1'></div></div>",
        );
        assert_eq!(widths(&l, &["a", "b"]), [100.0, 300.0], "{}", l.dump());
        assert_eq!(xs(&l, &["a", "b"]), [0.0, 100.0]);
        assert_eq!(
            widths(&l, &["c", "d"]),
            [150.0, 250.0],
            "free space is shared"
        );
    }

    #[test]
    fn shrink_is_weighted_by_base_size() {
        let l = page(
            "<div style='display:flex; width:300px'>\
             <div id=a style='width:100px'></div><div id=b style='width:500px'></div></div>\
             <div style='display:flex; width:300px'>\
             <div id=c style='width:200px; flex-shrink:0'></div>\
             <div id=d style='width:200px'></div></div>",
        );
        assert_eq!(widths(&l, &["a", "b"]), [50.0, 250.0], "{}", l.dump());
        assert_eq!(widths(&l, &["c", "d"]), [200.0, 100.0]);
    }

    #[test]
    fn min_width_violation_freezes_the_item() {
        let l = page(
            "<div style='display:flex; width:200px'>\
             <div id=a style='width:200px; min-width:150px'></div>\
             <div id=b style='width:200px'></div></div>",
        );
        assert_eq!(widths(&l, &["a", "b"]), [150.0, 50.0], "{}", l.dump());
    }

    #[test]
    fn automatic_minimum_keeps_a_long_word_inside_its_item() {
        let html = |min: &str| {
            format!(
                "<div style='display:flex; width:300px; font:16px monospace; font-family:monospace'>\
                 <div id=a style='flex:0 1 300px; {min}'>aaaaaaaaaaaaaaaaaaaa</div>\
                 <div id=b style='flex:0 1 300px'></div></div>"
            )
        };
        let l = page(&html(""));
        let word = 20.0 * l.mono_advance(16.0);
        let a = rect(&l, "a");
        assert_eq!(round(a.width), round(word), "{}", l.dump());
        assert_eq!(round(rect(&l, "b").width), round(300.0 - word));
        let text = l.texts("a")[0].1;
        assert!(text.right() <= a.right() + 0.01, "the word stays inside");
        // `min-width: 0` opts out: both shrink equally and the word
        // overflows.
        let l = page(&html("min-width:0"));
        assert_eq!(widths(&l, &["a", "b"]), [150.0, 150.0]);
    }

    #[test]
    fn every_justify_content_value() {
        let ids = ["a", "b", "c"];
        for (value, expected) in [
            ("normal", [0.0, 50.0, 100.0]),
            ("flex-start", [0.0, 50.0, 100.0]),
            ("start", [0.0, 50.0, 100.0]),
            ("left", [0.0, 50.0, 100.0]),
            ("flex-end", [250.0, 300.0, 350.0]),
            ("end", [250.0, 300.0, 350.0]),
            ("right", [250.0, 300.0, 350.0]),
            ("center", [125.0, 175.0, 225.0]),
            ("space-between", [0.0, 175.0, 350.0]),
            ("space-around", [41.67, 175.0, 308.33]),
            ("space-evenly", [62.5, 175.0, 287.5]),
        ] {
            let l = three(&format!("justify-content:{value}"));
            assert_eq!(xs(&l, &ids), expected, "{value}\n{}", l.dump());
        }
    }

    #[test]
    fn every_align_items_value() {
        for (value, y, height) in [
            ("flex-start", 0.0, 20.0),
            ("start", 0.0, 20.0),
            ("flex-end", 80.0, 20.0),
            ("end", 80.0, 20.0),
            ("center", 40.0, 20.0),
        ] {
            let l = three(&format!("align-items:{value}"));
            assert_eq!(rect(&l, "b").y, y, "{value}\n{}", l.dump());
            assert_eq!(rect(&l, "b").height, height, "{value}");
        }
        // stretch (and normal, the initial value) fills the line, but only
        // for items with an auto height.
        for value in ["stretch", "normal"] {
            let l = page(&format!(
                "<div style='display:flex; height:100px; align-items:{value}'>\
                 <div id=a style='padding:5px'></div><div id=b style='height:20px'></div></div>"
            ));
            assert_eq!(rect(&l, "a").height, 90.0, "{value}\n{}", l.dump());
            assert_eq!(rect(&l, "b").height, 20.0);
        }
        // baseline: text of different sizes shares one baseline; the line
        // grows to fit; an empty item aligns by its bottom edge.
        let l = page(
            "<div id=f style='display:flex; align-items:baseline'>\
             <div id=a style='font-size:16px'>small</div>\
             <div id=b style='font-size:32px; line-height:40px; padding-top:7px'>BIG</div>\
             <div id=c style='height:10px'></div></div>",
        );
        let baselines: Vec<f32> = ["a", "b"]
            .iter()
            .map(|id| {
                let root = l.tree.boxes_for(l.node(id))[0];
                let t = l
                    .tree
                    .pre_order(root)
                    .into_iter()
                    .find_map(|b| l.tree[b].text().map(|t| t.baseline))
                    .unwrap();
                round(t)
            })
            .collect();
        assert_eq!(baselines[0], baselines[1], "{}", l.dump());
        assert!(rect(&l, "a").y > rect(&l, "b").y);
        assert_eq!(round(rect(&l, "c").bottom()), baselines[0], "bottom edge");
        // 7px padding + the big text's ascent above the baseline, the
        // small text's descent below it: exactly the big item's height.
        assert!(rect(&l, "f").height >= 47.0, "{}", l.dump());
    }

    #[test]
    fn auto_margins_centre_and_push() {
        let l = page(
            "<div style='display:flex; height:100px'>\
             <div id=a style='margin:auto; width:50px; height:20px'></div></div>\
             <nav style='display:flex; justify-content:center'>\
             <div id=logo style='width:50px; height:10px'></div>\
             <div id=l1 style='margin-left:auto; width:50px; height:10px'></div>\
             <div id=l2 style='width:50px; height:10px'></div></nav>",
        );
        assert_eq!(
            rect(&l, "a"),
            Rect::new(175.0, 40.0, 50.0, 20.0),
            "{}",
            l.dump()
        );
        assert_eq!(l.bx("a").margin.left, 175.0, "used auto margins");
        assert_eq!(l.bx("a").margin.top, 40.0);
        // The auto margin takes the free space before justify-content.
        assert_eq!(xs(&l, &["logo", "l1", "l2"]), [0.0, 300.0, 350.0]);
    }

    #[test]
    fn wrap_into_lines_with_align_content() {
        let html = |ac: &str| {
            format!(
                "<div id=f style='display:flex; flex-wrap:wrap; width:100px; height:200px; {ac}'>\
                 <div id=a style='width:40px; height:20px'></div>\
                 <div id=b style='width:40px'></div>\
                 <div id=c style='width:40px; height:20px'></div>\
                 <div id=d style='width:40px; height:20px'></div></div>"
            )
        };
        let l = page(&html("align-content:flex-start"));
        assert_eq!(
            xs(&l, &["a", "b", "c", "d"]),
            [0.0, 40.0, 0.0, 40.0],
            "{}",
            l.dump()
        );
        assert_eq!(ys(&l, &["a", "c"]), [0.0, 20.0]);
        assert_eq!(rect(&l, "b").height, 20.0, "stretched to its line");
        // stretch (the default) shares the leftover 160px between lines.
        let l = page(&html(""));
        assert_eq!(ys(&l, &["a", "c"]), [0.0, 100.0], "{}", l.dump());
        assert_eq!(rect(&l, "b").height, 100.0);
        for (ac, expected) in [
            ("flex-end", [160.0, 180.0]),
            ("center", [80.0, 100.0]),
            ("space-between", [0.0, 180.0]),
            ("space-around", [40.0, 140.0]),
            ("space-evenly", [53.33, 126.67]),
        ] {
            let l = page(&html(&format!("align-content:{ac}")));
            assert_eq!(ys(&l, &["a", "c"]), expected, "{ac}\n{}", l.dump());
        }
        // wrap-reverse stacks lines from the bottom.
        let l = page(&html("flex-wrap:wrap-reverse; align-content:flex-start"));
        assert_eq!(ys(&l, &["a", "c"]), [180.0, 160.0], "{}", l.dump());
        // An auto height is the sum of the lines.
        let l = page(
            "<div id=f style='display:flex; flex-wrap:wrap; width:100px'>\
             <div style='width:60px; height:20px'></div><div style='width:60px; height:30px'></div></div>",
        );
        assert_eq!(rect(&l, "f").height, 50.0);
    }

    #[test]
    fn column_with_flex_grow_is_a_sticky_footer() {
        let l = page(
            "<div style='display:flex; flex-direction:column; height:300px'>\
             <header id=h style='height:50px'></header>\
             <main id=m style='flex-grow:1'>content</main>\
             <footer id=f style='height:30px'></footer></div>",
        );
        assert_eq!(rect(&l, "m").height, 220.0, "{}", l.dump());
        assert_eq!(rect(&l, "f").y, 270.0);
        assert_eq!(rect(&l, "m").width, 400.0, "stretched across");
        // The same with min-height on an auto-height container.
        let l = page(
            "<div id=c style='display:flex; flex-direction:column; min-height:100vh'>\
             <main id=m style='flex:1'>content</main>\
             <footer id=f style='height:30px'></footer></div>",
        );
        assert_eq!(rect(&l, "c").height, 300.0, "{}", l.dump());
        assert_eq!(rect(&l, "f").y, 270.0);
        // Content taller than the minimum grows the container instead.
        let l = page(
            "<div id=c style='display:flex; flex-direction:column; min-height:100px'>\
             <main id=m style='flex-grow:1; height:500px'></main></div>",
        );
        assert_eq!(rect(&l, "c").height, 500.0);
        // `flex: 1` means `flex-basis: 0%`, which against an indefinite
        // height sizes from the content and ignores `height`.
        let l = page(
            "<div id=c style='display:flex; flex-direction:column; min-height:100px'>\
             <main id=m style='flex:1; height:500px'></main></div>",
        );
        assert_eq!(rect(&l, "c").height, 100.0);
    }

    #[test]
    fn column_items_never_shrink_below_their_content() {
        let l = page(
            "<div style='display:flex; flex-direction:column; height:50px'>\
             <div id=a style='height:200px'>one<br>two<br>three</div></div>",
        );
        assert_eq!(rect(&l, "a").height, 60.0, "{}", l.dump());
    }

    #[test]
    fn order_reorders_layout_and_paint() {
        let l = page(
            "<div id=f style='display:flex'>\
             <div id=a style='width:10px; order:2'></div>\
             <div id=b style='width:10px'></div>\
             <div id=c style='width:10px; order:-1'></div></div>",
        );
        assert_eq!(xs(&l, &["c", "b", "a"]), [0.0, 10.0, 20.0], "{}", l.dump());
        let f = l.bx("f");
        let painted: Vec<_> = f.children.iter().map(|&c| l.tree[c].node).collect();
        assert_eq!(
            painted,
            [Some(l.node("c")), Some(l.node("b")), Some(l.node("a"))]
        );
    }

    #[test]
    fn gap_between_items_and_lines() {
        let l = page(
            "<div id=f style='display:flex; flex-wrap:wrap; width:100px; gap:10px 20px'>\
             <div id=a style='width:40px; height:20px'></div>\
             <div id=b style='width:40px; height:20px'></div>\
             <div id=c style='width:40px; height:20px'></div></div>",
        );
        assert_eq!(xs(&l, &["a", "b", "c"]), [0.0, 60.0, 0.0], "{}", l.dump());
        assert_eq!(ys(&l, &["a", "c"]), [0.0, 30.0]);
        assert_eq!(rect(&l, "f").height, 50.0);
        // Gaps are not free space for growing.
        let l = page(
            "<div style='display:flex; column-gap:10%'>\
             <div id=a style='flex:1'></div><div id=b style='flex:1'></div></div>",
        );
        assert_eq!(widths(&l, &["a", "b"]), [180.0, 180.0]);
        assert_eq!(xs(&l, &["b"]), [220.0]);
    }

    #[test]
    fn reversed_directions_place_from_the_end() {
        let l = three("flex-direction:row-reverse");
        assert_eq!(
            xs(&l, &["a", "b", "c"]),
            [350.0, 300.0, 250.0],
            "{}",
            l.dump()
        );
        let l = three("flex-direction:row-reverse; justify-content:flex-end");
        assert_eq!(xs(&l, &["a", "b", "c"]), [100.0, 50.0, 0.0]);
        let l = three("flex-direction:row-reverse; justify-content:start");
        assert_eq!(
            xs(&l, &["a", "b", "c"]),
            [100.0, 50.0, 0.0],
            "start is the left"
        );
        let l = three("flex-direction:column-reverse");
        assert_eq!(ys(&l, &["a", "b", "c"]), [80.0, 60.0, 40.0], "{}", l.dump());
        assert_eq!(xs(&l, &["a"]), [0.0]);
    }

    #[test]
    fn inline_flex_sits_on_a_line_of_text() {
        let l = page(
            "<p id=p style='margin:0; font-family:monospace'>x \
             <span id=s style='display:inline-flex; padding:0 2px'><b id=b1>A</b><i id=b2>B</i></span> y</p>",
        );
        let texts = l.texts("p");
        let baselines: Vec<f32> = l
            .tree
            .pre_order(l.tree.boxes_for(l.node("p"))[0])
            .into_iter()
            .filter_map(|b| l.tree[b].text().map(|t| round(t.baseline)))
            .collect();
        assert_eq!(baselines.len(), 4, "{}", l.dump());
        assert!(
            baselines.iter().all(|&b| b == baselines[0]),
            "{baselines:?}"
        );
        // `font-family: monospace` alone means 13px, as in browsers.
        let adv = l.mono_advance(13.0);
        let s = rect(&l, "s");
        assert_eq!(round(s.width), round(2.0 * adv), "shrink-to-fit");
        assert_eq!(round(s.x), round(2.0 * adv + 2.0));
        assert_eq!(l.lines("p").len(), 1);
        assert!(texts.last().unwrap().1.x >= s.right());
        assert_eq!(l.bx("s").kind, crate::BoxKind::InlineFlex);
    }

    #[test]
    fn flex_inside_flex() {
        let l = page(
            "<div style='display:flex'>\
             <div id=side style='width:100px'></div>\
             <div id=inner style='flex:1; display:flex; height:40px'>\
             <div id=x style='flex:1'></div><div id=y style='flex:3'></div></div></div>",
        );
        assert_eq!(
            rect(&l, "inner"),
            Rect::new(100.0, 0.0, 300.0, 40.0),
            "{}",
            l.dump()
        );
        assert_eq!(widths(&l, &["x", "y"]), [75.0, 225.0]);
        assert_eq!(xs(&l, &["x", "y"]), [100.0, 175.0]);
        assert_eq!(rect(&l, "x").height, 40.0, "stretched inside the inner row");
        assert_eq!(l.bx("inner").kind, crate::BoxKind::Flex);
    }

    #[test]
    fn deeply_nested_flex_is_fast() {
        let html = "<div style='display:flex; flex-direction:column'><div style='display:flex'>"
            .repeat(30)
            + "<div style='flex:1'>leaf</div>";
        let start = std::time::Instant::now();
        let l = page(&html);
        assert!(l.tree.len() > 60);
        assert!(
            start.elapsed().as_secs() < 5,
            "nested flex took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn percentages_inside_items() {
        let l = page(
            "<div style='display:flex; height:100px'>\
             <div id=a style='width:25%'><div id=inner style='height:50%'></div></div>\
             <div id=b style='flex-basis:50%; padding:0 10%'></div></div>",
        );
        assert_eq!(widths(&l, &["a", "b"]), [100.0, 200.0], "{}", l.dump());
        assert_eq!(l.bx("b").padding.left, 40.0);
        // The stretched item's height is definite, so 50% resolves.
        assert_eq!(rect(&l, "inner").height, 50.0);
    }

    #[test]
    fn margins_do_not_collapse_in_flex_layout() {
        let l = page(
            "<div id=f style='display:flex; flex-direction:column'>\
             <p id=a style='margin:10px 0; height:10px'></p>\
             <p id=b style='margin:10px 0; height:10px'></p></div>\
             <div id=g style='display:flex'><div id=c><p style='margin:15px 0'>x</p></div></div>",
        );
        assert_eq!(ys(&l, &["a", "b"]), [10.0, 40.0], "{}", l.dump());
        assert_eq!(rect(&l, "f").height, 60.0);
        // An item's children's margins stay inside it.
        assert_eq!(rect(&l, "c").height, 50.0);
    }

    #[test]
    fn images_are_block_items() {
        let l = Laid::with_images(
            "<body style='margin:0'><div style='display:flex; height:100px'>\
             <img id=s><img id=t style='align-self:flex-start'></div>",
            400.0,
            &[("s", 60, 40), ("t", 60, 40)],
        );
        assert_eq!(rect(&l, "s"), Rect::new(0.0, 0.0, 60.0, 100.0), "stretched");
        assert_eq!(rect(&l, "t"), Rect::new(60.0, 0.0, 60.0, 40.0));
    }

    #[test]
    fn hostile_values_stay_finite() {
        for css in [
            "flex:1e30 1e30 1e30px",
            "min-width:1e9px; flex:1",
            "flex:0 1e38 100px; max-width:-5px",
            "width:1e9px; margin:-1e9px auto",
            "order:2147483647; flex-basis:200%",
        ] {
            let l = page(&format!(
                "<div style='display:flex; flex-wrap:wrap; gap:1e9px'>\
                 <div style='{css}'>a b</div><div style='{css}; display:inline-flex'>c</div>\
                 <div style='display:flex; flex-direction:column-reverse; {css}'>d</div></div>"
            ));
            for (_, b) in l.tree.iter() {
                let r = b.content;
                assert!(
                    r.x.is_finite() && r.y.is_finite() && r.width >= 0.0 && r.height >= 0.0,
                    "{css}: {r:?}"
                );
            }
        }
    }
}

#[cfg(test)]
mod static_position_tests {
    use crate::tests::Laid;

    /// Where `#a` (absolutely positioned, no insets) lands in a 200×100
    /// flex container at (10, 10) with `style`.
    fn placed(style: &str, child: &str) -> (f32, f32) {
        let l = Laid::new(&format!(
            "<body style='margin:0'><div style='display:flex;position:relative;width:200px;\
             height:100px;margin:10px;{style}'><b style='width:30px;height:30px'></b>\
             <i id=a style='position:absolute;width:40px;height:20px;{child}'></i></div>"
        ));
        let r = l.bx("a").border_rect();
        (r.x, r.y)
    }

    #[test]
    fn out_of_flow_children_are_placed_like_a_sole_item() {
        // The start corner by default, whatever the in-flow items do.
        assert_eq!(placed("", ""), (10.0, 10.0));
        // Centred on both axes.
        assert_eq!(
            placed("justify-content:center;align-items:center", ""),
            (90.0, 50.0)
        );
        // At the ends, and `align-self` beats `align-items`.
        assert_eq!(
            placed(
                "justify-content:flex-end;align-items:center",
                "align-self:flex-end"
            ),
            (170.0, 90.0)
        );
        // A reversed row starts at the right; a column swaps the axes.
        assert_eq!(placed("flex-direction:row-reverse", ""), (170.0, 10.0));
        assert_eq!(
            placed("flex-direction:column;justify-content:center", ""),
            (10.0, 50.0)
        );
        // `space-between` packs at the start; `space-around` centres.
        assert_eq!(placed("justify-content:space-between", ""), (10.0, 10.0));
        assert_eq!(placed("justify-content:space-around", ""), (90.0, 10.0));
        // An inset on an axis replaces the static position there.
        assert_eq!(
            placed("justify-content:center;align-items:center", "left:0"),
            (10.0, 50.0)
        );
    }
}
