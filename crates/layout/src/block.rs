//! Block layout: CSS 2.1 [§10.3.3][w] (widths and margins of block boxes),
//! [§10.6.3][h] (`auto` heights), [§10.4][minmax] (`min`/`max` clamping),
//! and [§8.3.1][mc] (margin collapsing).
//!
//! [w]: https://www.w3.org/TR/CSS21/visudet.html#blockwidth
//! [h]: https://www.w3.org/TR/CSS21/visudet.html#normal-block
//! [minmax]: https://www.w3.org/TR/CSS21/visudet.html#min-max-widths
//! [mc]: https://www.w3.org/TR/CSS21/box.html#collapsing-margins
//!
//! Coordinates produced here are relative to the parent's content origin;
//! [`LayoutTree::absolutize`](crate::LayoutTree) fixes them up at the end.
//! Working relatively is what makes margin collapsing simple: a child is
//! laid out first and positioned afterwards, once its collapsed top margin
//! is known.

use std::collections::HashMap;
use std::sync::Arc;

use luma_style::{ComputedStyle, Edges, Size};
use luma_text::FontContext;

use crate::box_tree::{BoxIdx, BoxTree, Kind};
use crate::geometry::{
    Rect, border_edges, box_sizing_edges, clamp_min_max, content_size, resolve_edges, resolve_max,
    resolve_size, resolve_size_indefinite, sanitize,
};
use crate::inline::{self, InlineMetrics};
use crate::replaced::replaced_size;
use crate::tree::{BoxKind, LayoutBox, LayoutBoxId, TextFragment};

/// Layout state: the box tree being laid out and the arena being built.
pub(crate) struct Ctx<'a> {
    pub(crate) bt: &'a BoxTree,
    pub(crate) fonts: &'a FontContext,
    pub(crate) boxes: Vec<LayoutBox>,
    /// Memoised `(min-content, max-content)` widths per box tree node.
    pub(crate) intrinsic: Vec<Option<(f32, f32)>>,
    /// Font and vertical metrics per style, keyed by the `Arc` pointer
    /// (styles live as long as the box tree, so pointers are stable).
    metrics: HashMap<usize, InlineMetrics>,
    /// Memoised [`Ctx::measure_block_at`] results. Flex layout measures
    /// each item several times; without this, nested flex containers
    /// would take time exponential in their depth.
    measured: HashMap<MeasureKey, Measured>,
    /// Placeholders of out-of-flow boxes, in creation order: the
    /// placeholder's layout box, the box it is a child of, and the
    /// out-of-flow box tree node.
    pub(crate) placeholders: Vec<Placeholder>,
    /// The floats of each block formatting context being laid out,
    /// innermost last.
    pub(crate) float_contexts: Vec<crate::floats::FloatContext>,
    /// Where the current containing block's content box is, in the
    /// innermost formatting context's coordinates.
    pub(crate) float_origin: (f32, f32),
    /// The estimated top of the next block child's border box in its
    /// parent's content box, set by block flow before laying it out.
    pub(crate) child_y_hint: f32,
    /// The parent tracks of subgrids, per subgrid box, set by their
    /// parent grid before it measures or lays them out.
    pub(crate) subgrid_tracks: HashMap<BoxIdx, crate::grid::SubgridTracks>,
    /// Set by block flow for the next block it lays out: its parent has
    /// `text-align: -webkit-center`.
    pub(crate) center_blocks: bool,
    /// What the percentage heights of replaced flex and grid items
    /// resolve against: their container's definite content height.
    pub(crate) percent_heights: HashMap<BoxIdx, f32>,
    /// Memoised table structures, per table grid box.
    pub(crate) table_models: HashMap<BoxIdx, Arc<crate::table::TableModel>>,
}

/// A recorded static position; see [`Ctx::placeholders`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Placeholder {
    pub(crate) id: LayoutBoxId,
    pub(crate) parent: LayoutBoxId,
    pub(crate) target: BoxIdx,
    /// Where in the placeholder's area (its box's content rect) the box
    /// goes when its static position is used, per axis: 0 at the start,
    /// 0.5 centred, 1 at the end. A flex container's out-of-flow
    /// children are aligned like a sole item (CSS Flexbox 1 §4.1); every
    /// other static position is a start corner, with an empty area.
    pub(crate) align: (f32, f32),
}

/// A box laid out at a given size: `(box, width, height, containing
/// block width, containing block height)`, as `f32` bits with `u32::MAX`
/// for "not definite".
type MeasureKey = (BoxIdx, [u32; 4]);

/// The results of a measuring layout that the flex algorithm uses.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Measured {
    /// Content-box height.
    pub(crate) height: f32,
    /// First baseline, relative to the border-box top.
    pub(crate) first_baseline: Option<f32>,
}

/// The content height a parent imposes on a block in
/// [`Ctx::layout_block_at`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum BlockHeight {
    /// This definite height.
    Definite(f32),
    /// The box's own `height` if definite, else its content's, clamped by
    /// `min-height`/`max-height`.
    Auto,
    /// The content's height, ignoring the box's `height`, `min-height`, and
    /// `max-height` (a flex item's content size).
    Content,
}

impl BlockHeight {
    fn key(self) -> u32 {
        match self {
            BlockHeight::Definite(h) => h.to_bits(),
            BlockHeight::Auto => u32::MAX,
            BlockHeight::Content => u32::MAX - 1,
        }
    }
}

/// A block-level box laid out at a size chosen by its parent.
pub(crate) struct SizedOut {
    pub(crate) id: LayoutBoxId,
    /// Content-box height.
    pub(crate) height: f32,
    /// First baseline, relative to the border-box top.
    pub(crate) first_baseline: Option<f32>,
}

/// A set of adjoining vertical margins, collapsed per §8.3.1: the result
/// is the largest positive margin plus the most negative one.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct MarginSet {
    pos: f32,
    neg: f32,
}

impl MarginSet {
    pub(crate) fn from(m: f32) -> Self {
        let mut s = Self::default();
        s.add(m);
        s
    }

    pub(crate) fn add(&mut self, m: f32) {
        if m >= 0.0 {
            self.pos = self.pos.max(m);
        } else {
            self.neg = self.neg.min(m);
        }
    }

    pub(crate) fn union(&mut self, other: MarginSet) {
        self.pos = self.pos.max(other.pos);
        self.neg = self.neg.min(other.neg);
    }

    pub(crate) fn collapsed(self) -> f32 {
        self.pos + self.neg
    }
}

/// What a parent needs to know after laying out a block child.
pub(crate) struct BlockOut {
    pub(crate) id: LayoutBoxId,
    /// Height of the border box.
    pub(crate) border_box_height: f32,
    /// The box's top margin together with any child margins that collapsed
    /// through its top edge.
    pub(crate) top: MarginSet,
    /// Likewise for the bottom edge.
    pub(crate) bottom: MarginSet,
    /// An empty block whose top and bottom margins collapse with each
    /// other (§8.3.1 "may be adjoining").
    pub(crate) self_collapsing: bool,
    /// Baselines of the first and last line boxes inside, relative to the
    /// border-box top.
    pub(crate) first_baseline: Option<f32>,
    pub(crate) last_baseline: Option<f32>,
}

/// Result of laying out a box's children into its content box.
pub(crate) struct ContentOut {
    /// Content height, excluding margins that collapsed through the
    /// container's edges.
    pub(crate) height: f32,
    /// Child margins that collapsed through the top edge.
    pub(crate) top_through: MarginSet,
    /// Child margins that collapsed through the bottom edge.
    pub(crate) bottom_through: MarginSet,
    /// No line boxes and no non-self-collapsing children.
    pub(crate) empty: bool,
    /// Relative to the content-box top.
    pub(crate) first_baseline: Option<f32>,
    pub(crate) last_baseline: Option<f32>,
}

/// An inline-block laid out as an atomic inline.
pub(crate) struct AtomOut {
    pub(crate) id: LayoutBoxId,
    pub(crate) margin_width: f32,
    pub(crate) margin_height: f32,
    /// Baseline relative to the margin-box top, if the box has line boxes.
    pub(crate) baseline: Option<f32>,
}

/// Horizontal geometry from §10.3.3.
struct Horizontal {
    padding: Edges<f32>,
    border: Edges<f32>,
    margin_left: f32,
    margin_right: f32,
    width: f32,
}

/// Vertical sizing inputs.
struct Vertical {
    margin_top: f32,
    margin_bottom: f32,
    /// `height` if definite.
    specified: Option<f32>,
    min: f32,
    max: Option<f32>,
}

impl<'a> Ctx<'a> {
    pub(crate) fn new(bt: &'a BoxTree, fonts: &'a FontContext) -> Self {
        Self {
            bt,
            fonts,
            boxes: Vec::with_capacity(bt.nodes.len() * 2),
            intrinsic: vec![None; bt.nodes.len()],
            metrics: HashMap::new(),
            measured: HashMap::new(),
            placeholders: Vec::new(),
            float_contexts: vec![crate::floats::FloatContext::default()],
            float_origin: (0.0, 0.0),
            child_y_hint: 0.0,
            table_models: HashMap::new(),
            percent_heights: HashMap::new(),
            center_blocks: false,
            subgrid_tracks: HashMap::new(),
        }
    }

    /// Record the static position of out-of-flow box `target`: a
    /// zero-size box at `(x, y)` in `parent`'s content coordinates.
    pub(crate) fn push_placeholder(&mut self, parent: LayoutBoxId, target: BoxIdx, x: f32, y: f32) {
        let style = self.bt.get(target).style.clone();
        let id = self.push(LayoutBox {
            kind: BoxKind::AnonymousBlock,
            node: None,
            pseudo: None,
            style: Arc::new(crate::box_tree::anonymous_style(&style)),
            content: Rect::new(sanitize(x), sanitize(y), 0.0, 0.0),
            padding: Edges::all(0.0),
            border: Edges::all(0.0),
            margin: Edges::all(0.0),
            children: Vec::new(),
        });
        self.get_mut(parent).children.push(id);
        self.placeholders.push(Placeholder {
            id,
            parent,
            target,
            align: (0.0, 0.0),
        });
    }

    /// [`Ctx::push_placeholder`] for a static position aligned within
    /// `area` (relative to `parent`'s content box) by `align`; see
    /// [`Placeholder::align`].
    pub(crate) fn push_aligned_placeholder(
        &mut self,
        parent: LayoutBoxId,
        target: BoxIdx,
        area: Rect,
        align: (f32, f32),
    ) {
        self.push_placeholder(parent, target, area.x, area.y);
        let ph = self.placeholders.last_mut().expect("just pushed");
        ph.align = align;
        let id = ph.id;
        let b = self.get_mut(id);
        b.content.width = sanitize(area.width).max(0.0);
        b.content.height = sanitize(area.height).max(0.0);
    }

    /// Font and inline metrics for a style, cached.
    pub(crate) fn metrics_for(&mut self, style: &Arc<ComputedStyle>) -> InlineMetrics {
        let key = Arc::as_ptr(style) as usize;
        if let Some(m) = self.metrics.get(&key) {
            return *m;
        }
        let m = inline::inline_metrics(self.fonts, style);
        self.metrics.insert(key, m);
        m
    }

    pub(crate) fn push(&mut self, b: LayoutBox) -> LayoutBoxId {
        let id = LayoutBoxId(u32::try_from(self.boxes.len()).unwrap_or(u32::MAX));
        self.boxes.push(b);
        id
    }

    pub(crate) fn get_mut(&mut self, id: LayoutBoxId) -> &mut LayoutBox {
        &mut self.boxes[id.index()]
    }

    /// Lay out a block-level box whose containing block is `cb_width` wide
    /// and `cb_height` tall (if definite). The box's `content.y` is left at
    /// zero for the caller to set once margins are collapsed; `content.x`
    /// is final (relative to the parent's content origin).
    /// The used content width of a block whose `width` is `min-content`,
    /// `max-content`, or `fit-content`, clamped by its min and max widths.
    fn content_keyword_width(
        &mut self,
        bx: BoxIdx,
        style: &ComputedStyle,
        keyword: luma_style::ContentSize,
        cb_width: f32,
    ) -> f32 {
        let (min_c, max_c) = self.intrinsic_widths(bx);
        let padding = resolve_edges(&style.padding, cb_width);
        let border = border_edges(&style.border_width);
        let edges = padding.left + padding.right + border.left + border.right;
        let margins = resolve_size(style.margin.left, cb_width).unwrap_or(0.0)
            + resolve_size(style.margin.right, cb_width).unwrap_or(0.0);
        let available = (cb_width - margins - edges).max(0.0);
        let w = keyword_width(keyword, min_c, max_c, available);
        let (sizing, _) = box_sizing_edges(style, cb_width);
        let min_w = content_size(resolve_size(style.min_width, cb_width), sizing).unwrap_or(0.0);
        let max_w = content_size(resolve_max(style.max_width, Some(cb_width)), sizing);
        clamp_min_max(w, Some(min_w), max_w)
    }

    pub(crate) fn layout_block(
        &mut self,
        bx: BoxIdx,
        cb_width: f32,
        cb_height: Option<f32>,
        is_root: bool,
    ) -> BlockOut {
        let bt = self.bt;
        let node = bt.get(bx);
        let center = std::mem::take(&mut self.center_blocks);
        if let Kind::BlockImage(image) = &node.kind {
            return self.layout_block_image(bx, image.clone(), cb_width, cb_height);
        }
        let style = node.style.clone();
        // A table's width, or an intrinsic `width` keyword's, is known
        // before the margins are solved.
        let used_width = if matches!(node.kind, Kind::TableWrapper { .. }) {
            let margins = resolve_size(style.margin.left, cb_width).unwrap_or(0.0)
                + resolve_size(style.margin.right, cb_width).unwrap_or(0.0);
            Some(self.table_used_width(bx, cb_width, cb_width - margins))
        } else {
            style
                .width_content
                .map(|keyword| self.content_keyword_width(bx, &style, keyword, cb_width))
        };
        let mut h = block_horizontal(&style, cb_width, used_width);
        // A `-webkit-center` parent centres its narrower block children.
        if center {
            let specified = resolve_size(style.margin.right, cb_width).unwrap_or(0.0);
            let spare = h.margin_right - specified;
            if spare > 0.0 {
                h.margin_left += spare / 2.0;
                h.margin_right -= spare / 2.0;
            }
        }
        let v = vertical(&style, cb_width, cb_height);

        let has_items = node.kind.is_item_container();
        let kind = match node.kind {
            Kind::AnonymousBlock => BoxKind::AnonymousBlock,
            Kind::TableWrapper { .. } => BoxKind::TableWrapper,
            _ if node.kind.is_flex() => BoxKind::Flex,
            _ if node.kind.is_grid() => BoxKind::Grid,
            _ => BoxKind::Block,
        };
        let id = self.push(LayoutBox {
            kind,
            node: node.node,
            pseudo: node.pseudo,
            style: style.clone(),
            content: Rect::new(
                h.margin_left + h.border.left + h.padding.left,
                0.0,
                h.width,
                0.0,
            ),
            padding: h.padding,
            border: h.border,
            margin: Edges {
                top: v.margin_top,
                right: h.margin_right,
                bottom: v.margin_bottom,
                left: h.margin_left,
            },
            children: Vec::new(),
        });

        let child_cb_height = v.specified.map(|hh| clamp_min_max(hh, Some(v.min), v.max));
        // A flex container's margins never collapse with its items', and
        // a scroll container establishes a block formatting context.
        let independent = is_root || establishes_bfc(&node.kind, &style);
        let can_collapse_top = !independent && h.border.top == 0.0 && h.padding.top == 0.0;
        let can_collapse_bottom = !independent
            && h.border.bottom == 0.0
            && h.padding.bottom == 0.0
            && v.specified.is_none();

        // Floats: an independent box starts a formatting context; others
        // see their parent's, from their content box's estimated origin.
        let saved_origin = self.float_origin;
        let bfc = if independent {
            Some(self.enter_bfc())
        } else {
            self.float_origin = (
                self.float_origin.0 + h.margin_left + h.border.left + h.padding.left,
                self.float_origin.1 + self.child_y_hint + h.border.top + h.padding.top,
            );
            None
        };
        self.child_y_hint = 0.0;
        let mut content = if has_items {
            self.layout_items(bx, id, h.width, child_cb_height, v.min, v.max)
        } else {
            self.layout_children(
                bx,
                id,
                h.width,
                child_cb_height,
                can_collapse_top,
                can_collapse_bottom,
            )
        };
        if let Some(saved) = bfc
            && let Some(bottom) = self.leave_bfc(saved)
        {
            // §10.6.7: a formatting context root's auto height includes
            // its floats.
            content.height = content.height.max(bottom);
            content.empty = false;
        }
        self.float_origin = saved_origin;

        let height = clamp_min_max(v.specified.unwrap_or(content.height), Some(v.min), v.max);
        self.get_mut(id).content.height = height;
        self.center_content(bx, id, &mut content, height);

        if let Some(marker) = &node.marker {
            self.add_marker(id, &style, marker, content.first_baseline);
        }

        let mut top = MarginSet::from(v.margin_top);
        top.union(content.top_through);
        let mut bottom = MarginSet::from(v.margin_bottom);
        bottom.union(content.bottom_through);

        let no_edges = h.border.top == 0.0
            && h.border.bottom == 0.0
            && h.padding.top == 0.0
            && h.padding.bottom == 0.0;
        let self_collapsing = !is_root && content.empty && height == 0.0 && no_edges;

        let top_offset = h.border.top + h.padding.top;
        BlockOut {
            id,
            border_box_height: height
                + h.padding.top
                + h.padding.bottom
                + h.border.top
                + h.border.bottom,
            top,
            bottom,
            self_collapsing,
            first_baseline: content.first_baseline.map(|b| b + top_offset),
            last_baseline: content.last_baseline.map(|b| b + top_offset),
        }
    }

    /// Buttons and text fields taller than their content centre it
    /// vertically: move the children of `id` down and update `content`'s
    /// baselines.
    fn center_content(
        &mut self,
        bx: BoxIdx,
        id: LayoutBoxId,
        content: &mut ContentOut,
        height: f32,
    ) {
        if !self.bt.get(bx).center || height <= content.height {
            return;
        }
        let shift = sanitize((height - content.height) / 2.0);
        for c in self.boxes[id.index()].children.clone() {
            let b = self.get_mut(c);
            b.content.y += shift;
            if let BoxKind::Text(t) | BoxKind::ListMarker(t) = &mut b.kind {
                t.baseline += shift;
            }
        }
        content.first_baseline = content.first_baseline.map(|b| b + shift);
        content.last_baseline = content.last_baseline.map(|b| b + shift);
    }

    /// Lay out the items of flex or grid container `bx` (whose layout box
    /// is `id`) into a content box `width` wide.
    pub(crate) fn layout_items(
        &mut self,
        bx: BoxIdx,
        id: LayoutBoxId,
        width: f32,
        height: Option<f32>,
        min_height: f32,
        max_height: Option<f32>,
    ) -> ContentOut {
        if self.bt.get(bx).kind.is_grid() {
            self.layout_grid(bx, id, width, height, min_height, max_height)
        } else {
            self.layout_flex(bx, id, width, height, min_height, max_height)
        }
    }

    /// Lay out floated box `bx` shrink-to-fit in a containing block
    /// `cb_width` wide and place it no higher than `y_min` (in that
    /// block's content coordinates). Returns its layout box.
    pub(crate) fn layout_float(
        &mut self,
        bx: BoxIdx,
        cb_width: f32,
        cb_height: Option<f32>,
        y_min: f32,
    ) -> LayoutBoxId {
        let style = self.bt.get(bx).style.clone();
        let out = self.layout_inline_block(bx, cb_width, cb_height);
        let origin = self.float_origin;
        let (x, y) = self.floats_mut().place(
            style.float,
            out.margin_width,
            out.margin_height,
            origin.1 + y_min,
            (origin.0, origin.0 + cb_width),
            style.clear,
        );
        let b = self.get_mut(out.id);
        b.kind = match b.kind.clone() {
            BoxKind::InlineBlock => BoxKind::Block,
            BoxKind::InlineFlex => BoxKind::Flex,
            BoxKind::InlineGrid => BoxKind::Grid,
            other => other,
        };
        b.content.x = sanitize(x - origin.0 + b.margin.left + b.border.left + b.padding.left);
        b.content.y = sanitize(y - origin.1 + b.margin.top + b.border.top + b.padding.top);
        out.id
    }

    /// Lay out the children of block container `bx` (whose layout box is
    /// `id`) into a content box `width` wide.
    pub(crate) fn layout_children(
        &mut self,
        bx: BoxIdx,
        id: LayoutBoxId,
        width: f32,
        cb_height: Option<f32>,
        can_collapse_top: bool,
        can_collapse_bottom: bool,
    ) -> ContentOut {
        if matches!(self.bt.get(bx).kind, Kind::TableWrapper { .. }) {
            return self.layout_table_wrapper(bx, id, width, cb_height);
        }
        if self.bt.has_inline_content(bx) {
            let out = inline::layout_inline_content(self, bx, id, width, cb_height);
            return ContentOut {
                height: out.height,
                top_through: MarginSet::default(),
                bottom_through: MarginSet::default(),
                empty: out.line_count == 0,
                first_baseline: out.first_baseline,
                last_baseline: out.last_baseline,
            };
        }
        self.layout_block_flow(
            bx,
            id,
            width,
            cb_height,
            can_collapse_top,
            can_collapse_bottom,
        )
    }

    /// Stack block children vertically with margin collapsing.
    fn layout_block_flow(
        &mut self,
        bx: BoxIdx,
        id: LayoutBoxId,
        width: f32,
        cb_height: Option<f32>,
        can_collapse_top: bool,
        can_collapse_bottom: bool,
    ) -> ContentOut {
        let bt = self.bt;
        let mut cursor = 0.0f32;
        // Margins below the last placed child that have not been applied.
        let mut pending = MarginSet::default();
        // Still at the top edge: child margins collapse through it.
        let mut at_top = can_collapse_top;
        let mut top_through = MarginSet::default();
        let mut placed_any = false;
        let mut first_baseline = None;
        let mut last_baseline = None;

        for &child in &bt.get(bx).children {
            if let Kind::Placeholder { target, .. } = bt.get(child).kind {
                let y = if at_top {
                    0.0
                } else {
                    cursor + pending.collapsed()
                };
                self.push_placeholder(id, target, 0.0, y);
                continue;
            }
            if bt.is_float(child) {
                let y_min = if at_top {
                    0.0
                } else {
                    cursor + pending.collapsed()
                };
                let fid = self.layout_float(child, width, cb_height, y_min);
                self.get_mut(id).children.push(fid);
                continue;
            }
            let child_style = bt.get(child).style.clone();
            let margin_top = resolve_size(child_style.margin.top, width).unwrap_or(0.0);
            let hint = if at_top {
                0.0
            } else {
                let mut m = pending;
                m.add(margin_top);
                cursor + m.collapsed()
            };
            // §9.5.2 clearance: below the cleared floats.
            let cleared = self
                .floats()
                .clear_y(child_style.clear)
                .map(|c| c - self.float_origin.1)
                .filter(|&c| c > hint);
            // A formatting context root (or a replaced box) beside floats
            // takes the free band at its top (§9.5).
            let avoids = establishes_bfc(&bt.get(child).kind, &child_style);
            let (child_width, shift) = if avoids && !self.floats().floats.is_empty() {
                let top = self.float_origin.1 + cleared.unwrap_or(hint);
                let (l, r) =
                    self.floats()
                        .band(top, 1.0, self.float_origin.0, self.float_origin.0 + width);
                (r - l, l - self.float_origin.0)
            } else {
                (width, 0.0)
            };
            self.child_y_hint = cleared.unwrap_or(hint);
            self.center_blocks = bt.get(bx).style.text_align == luma_style::TextAlign::WebkitCenter;
            let out = self.layout_block(child, child_width, cb_height, false);
            if shift != 0.0 {
                self.get_mut(out.id).content.x += shift;
            }
            let child_top_offset = {
                let b = &self.boxes[out.id.index()];
                b.border.top + b.padding.top
            };
            self.get_mut(id).children.push(out.id);

            if out.self_collapsing && cleared.is_none() {
                let mut m = out.top;
                m.union(out.bottom);
                let y = if at_top {
                    top_through.union(m);
                    0.0
                } else {
                    pending.union(m);
                    cursor + pending.collapsed()
                };
                self.get_mut(out.id).content.y = sanitize(y + child_top_offset);
                continue;
            }

            let mut y = if at_top && cleared.is_some() {
                // Clearance keeps the child's margin from collapsing
                // through the parent's top.
                at_top = false;
                0.0
            } else if at_top {
                top_through.union(out.top);
                at_top = false;
                0.0
            } else {
                pending.union(out.top);
                cursor + pending.collapsed()
            };
            if let Some(c) = cleared {
                // Clearance separates the margins: nothing collapses
                // across it.
                y = y.max(c);
            }
            self.get_mut(out.id).content.y = sanitize(y + child_top_offset);
            cursor = sanitize(y + out.border_box_height);
            pending = out.bottom;
            placed_any = true;
            if first_baseline.is_none() {
                first_baseline = out.first_baseline.map(|b| y + b);
            }
            if let Some(b) = out.last_baseline {
                last_baseline = Some(y + b);
            }
        }

        let (height, bottom_through) = if !placed_any && at_top {
            // Everything collapsed through the top edge.
            (0.0, MarginSet::default())
        } else if can_collapse_bottom {
            (cursor, pending)
        } else {
            (cursor + pending.collapsed(), MarginSet::default())
        };

        ContentOut {
            height: sanitize(height).max(0.0),
            top_through,
            bottom_through,
            empty: !placed_any,
            first_baseline,
            last_baseline,
        }
    }

    /// Lay out block-level box `bx` (a flex item) with a content-box
    /// `width` chosen by its parent and a height per [`BlockHeight`].
    /// Percentages resolve against `cb_width` × `cb_height`.
    ///
    /// The box establishes an independent formatting context, so no margin
    /// collapses through its edges. `auto` margins are left at zero and
    /// the position at the origin: the caller sets both.
    pub(crate) fn layout_block_at(
        &mut self,
        bx: BoxIdx,
        width: f32,
        height: BlockHeight,
        cb_width: f32,
        cb_height: Option<f32>,
    ) -> SizedOut {
        let node = self.bt.get(bx);
        let style = node.style.clone();
        let padding = resolve_edges(&style.padding, cb_width);
        let border = border_edges(&style.border_width);
        let margin_of = |s: Size| resolve_size(s, cb_width).unwrap_or(0.0);
        let margin = Edges {
            top: margin_of(style.margin.top),
            right: margin_of(style.margin.right),
            bottom: margin_of(style.margin.bottom),
            left: margin_of(style.margin.left),
        };
        let width = sanitize(width).max(0.0);
        let mut v = vertical(&style, cb_width, cb_height);
        let height = match height {
            BlockHeight::Definite(h) => Some(sanitize(h).max(0.0)),
            BlockHeight::Auto => None,
            BlockHeight::Content => {
                v.specified = None;
                v.min = 0.0;
                v.max = None;
                None
            }
        };

        if let Kind::BlockImage(image) | Kind::Image(image) = &node.kind {
            let height = height.unwrap_or_else(|| {
                let intrinsic = image.intrinsic();
                let from_width = intrinsic
                    .ratio
                    .filter(|r| r.is_finite() && *r > 0.0)
                    .map(|r| width / r);
                let h = v.specified.or(from_width).unwrap_or_else(|| {
                    replaced_size(&style, intrinsic, Some(cb_width), cb_height).1
                });
                clamp_min_max(h, Some(v.min), v.max)
            });
            let id = self.push(LayoutBox {
                kind: BoxKind::Image(image.clone()),
                node: node.node,
                pseudo: node.pseudo,
                style,
                content: Rect::new(0.0, 0.0, width, sanitize(height)),
                padding,
                border,
                margin,
                children: Vec::new(),
            });
            return SizedOut {
                id,
                height,
                first_baseline: None,
            };
        }

        let has_items = node.kind.is_item_container();
        let kind = match node.kind {
            Kind::AnonymousBlock => BoxKind::AnonymousBlock,
            Kind::TableWrapper { .. } => BoxKind::TableWrapper,
            _ if node.kind.is_flex() => BoxKind::Flex,
            _ if node.kind.is_grid() => BoxKind::Grid,
            _ => BoxKind::Block,
        };
        let id = self.push(LayoutBox {
            kind,
            node: node.node,
            pseudo: node.pseudo,
            style: style.clone(),
            content: Rect::new(0.0, 0.0, width, 0.0),
            padding,
            border,
            margin,
            children: Vec::new(),
        });
        let inner_height =
            height.or_else(|| v.specified.map(|h| clamp_min_max(h, Some(v.min), v.max)));
        let bfc = self.enter_bfc();
        let mut content = if has_items {
            self.layout_items(bx, id, width, inner_height, v.min, v.max)
        } else {
            self.layout_children(bx, id, width, inner_height, false, false)
        };
        if let Some(bottom) = self.leave_bfc(bfc) {
            content.height = content.height.max(bottom);
        }
        let height = sanitize(
            inner_height.unwrap_or_else(|| clamp_min_max(content.height, Some(v.min), v.max)),
        );
        self.get_mut(id).content.height = height;
        self.center_content(bx, id, &mut content, height);
        if let Some(marker) = &node.marker {
            self.add_marker(id, &style, marker, content.first_baseline);
        }
        let top_offset = border.top + padding.top;
        SizedOut {
            id,
            height,
            first_baseline: content.first_baseline.map(|b| b + top_offset),
        }
    }

    /// [`Ctx::layout_block_at`] for measuring only: the boxes it creates are
    /// discarded, and the result is memoised per size and containing block.
    pub(crate) fn measure_block_at(
        &mut self,
        bx: BoxIdx,
        width: f32,
        height: BlockHeight,
        cb_width: f32,
        cb_height: Option<f32>,
    ) -> Measured {
        let bits = |v: Option<f32>| v.map_or(u32::MAX, f32::to_bits);
        let key = (
            bx,
            [
                width.to_bits(),
                height.key(),
                cb_width.to_bits(),
                bits(cb_height),
            ],
        );
        if let Some(m) = self.measured.get(&key) {
            return *m;
        }
        // Everything the layout pushes lands after `mark` and nothing
        // before it refers to those boxes, so truncating drops them all.
        let mark = self.boxes.len();
        let placeholders = self.placeholders.len();
        let out = self.layout_block_at(bx, width, height, cb_width, cb_height);
        self.boxes.truncate(mark);
        self.placeholders.truncate(placeholders);
        let m = Measured {
            height: out.height,
            first_baseline: out.first_baseline,
        };
        self.measured.insert(key, m);
        m
    }

    /// Lay out a block-level replaced image: its size from §10.3.4/§10.6.2,
    /// then the block width equation for its margins, so `margin: auto`
    /// centres it. It has no line boxes, so no baseline, and never collapses
    /// through itself.
    fn layout_block_image(
        &mut self,
        bx: BoxIdx,
        image: Arc<luma_image::ImageData>,
        cb_width: f32,
        cb_height: Option<f32>,
    ) -> BlockOut {
        let node = self.bt.get(bx);
        let style = node.style.clone();
        let intrinsic = image.intrinsic();
        let (width, height) = replaced_size(&style, intrinsic, Some(cb_width), cb_height);
        let h = block_horizontal(&style, cb_width, Some(width));
        let v = vertical(&style, cb_width, cb_height);
        let id = self.push(LayoutBox {
            kind: BoxKind::Image(image),
            node: node.node,
            pseudo: node.pseudo,
            style,
            content: Rect::new(
                h.margin_left + h.border.left + h.padding.left,
                0.0,
                width,
                height,
            ),
            padding: h.padding,
            border: h.border,
            margin: Edges {
                top: v.margin_top,
                right: h.margin_right,
                bottom: v.margin_bottom,
                left: h.margin_left,
            },
            children: Vec::new(),
        });
        BlockOut {
            id,
            border_box_height: sanitize(
                height + h.padding.top + h.padding.bottom + h.border.top + h.border.bottom,
            ),
            top: MarginSet::from(v.margin_top),
            bottom: MarginSet::from(v.margin_bottom),
            self_collapsing: false,
            first_baseline: None,
            last_baseline: None,
        }
    }

    /// Lay out an inline-level replaced image as an atomic inline. Its
    /// bottom margin edge sits on the baseline (no baseline of its own).
    fn layout_inline_image(
        &mut self,
        bx: BoxIdx,
        image: Arc<luma_image::ImageData>,
        cb_width: f32,
        cb_height: Option<f32>,
    ) -> AtomOut {
        let node = self.bt.get(bx);
        let style = node.style.clone();
        let intrinsic = image.intrinsic();
        let (width, height) = replaced_size(&style, intrinsic, Some(cb_width), cb_height);
        let padding = resolve_edges(&style.padding, cb_width);
        let border = border_edges(&style.border_width);
        let margin = Edges {
            top: resolve_size(style.margin.top, cb_width).unwrap_or(0.0),
            right: resolve_size(style.margin.right, cb_width).unwrap_or(0.0),
            bottom: resolve_size(style.margin.bottom, cb_width).unwrap_or(0.0),
            left: resolve_size(style.margin.left, cb_width).unwrap_or(0.0),
        };
        let id = self.push(LayoutBox {
            kind: BoxKind::Image(image),
            node: node.node,
            pseudo: node.pseudo,
            style,
            content: Rect::new(0.0, 0.0, width, height),
            padding,
            border,
            margin,
            children: Vec::new(),
        });
        AtomOut {
            id,
            margin_width: sanitize(
                margin.left
                    + border.left
                    + padding.left
                    + width
                    + padding.right
                    + border.right
                    + margin.right,
            ),
            margin_height: sanitize(
                margin.top
                    + border.top
                    + padding.top
                    + height
                    + padding.bottom
                    + border.bottom
                    + margin.bottom,
            ),
            baseline: None,
        }
    }

    /// Lay out an inline-block (§10.3.9 shrink-to-fit width, §10.6.6
    /// height). Its position is set by inline layout afterwards; the box
    /// establishes a new block formatting context, so child margins never
    /// collapse through its edges.
    pub(crate) fn layout_inline_block(
        &mut self,
        bx: BoxIdx,
        cb_width: f32,
        cb_height: Option<f32>,
    ) -> AtomOut {
        let bt = self.bt;
        let node = bt.get(bx);
        if let Kind::Image(image) | Kind::BlockImage(image) = &node.kind {
            return self.layout_inline_image(bx, image.clone(), cb_width, cb_height);
        }
        let style = node.style.clone();
        let padding = resolve_edges(&style.padding, cb_width);
        let border = border_edges(&style.border_width);
        let margin = Edges {
            top: resolve_size(style.margin.top, cb_width).unwrap_or(0.0),
            right: resolve_size(style.margin.right, cb_width).unwrap_or(0.0),
            bottom: resolve_size(style.margin.bottom, cb_width).unwrap_or(0.0),
            left: resolve_size(style.margin.left, cb_width).unwrap_or(0.0),
        };
        let edges = padding.left + padding.right + border.left + border.right;
        let (sizing, _) = box_sizing_edges(&style, cb_width);
        let min_w = content_size(resolve_size(style.min_width, cb_width), sizing).unwrap_or(0.0);
        let max_w = content_size(resolve_max(style.max_width, Some(cb_width)), sizing);

        let width = match content_size(resolve_size(style.width, cb_width), sizing) {
            _ if matches!(node.kind, Kind::TableWrapper { .. }) => {
                let available = cb_width - margin.left - margin.right;
                self.table_used_width(bx, cb_width, available)
            }
            Some(w) => clamp_min_max(w, Some(min_w), max_w),
            None => {
                let (min_c, max_c) = self.intrinsic_widths(bx);
                let available = (cb_width - margin.left - margin.right - edges).max(0.0);
                clamp_min_max(min_c.max(available).min(max_c), Some(min_w), max_w)
            }
        };
        let v = vertical(&style, cb_width, cb_height);

        let has_items = node.kind.is_item_container();
        let id = self.push(LayoutBox {
            kind: if matches!(node.kind, Kind::TableWrapper { .. }) {
                BoxKind::TableWrapper
            } else if node.kind.is_flex() {
                BoxKind::InlineFlex
            } else if node.kind.is_grid() {
                BoxKind::InlineGrid
            } else {
                BoxKind::InlineBlock
            },
            node: node.node,
            pseudo: node.pseudo,
            style: style.clone(),
            content: Rect::new(0.0, 0.0, width, 0.0),
            padding,
            border,
            margin,
            children: Vec::new(),
        });

        let child_cb_height = v.specified.map(|hh| clamp_min_max(hh, Some(v.min), v.max));
        let bfc = self.enter_bfc();
        let mut content = if has_items {
            self.layout_items(bx, id, width, child_cb_height, v.min, v.max)
        } else {
            self.layout_children(bx, id, width, child_cb_height, false, false)
        };
        if let Some(bottom) = self.leave_bfc(bfc) {
            content.height = content.height.max(bottom);
        }
        let height = clamp_min_max(v.specified.unwrap_or(content.height), Some(v.min), v.max);
        self.get_mut(id).content.height = height;
        self.center_content(bx, id, &mut content, height);
        if let Some(marker) = &node.marker {
            self.add_marker(id, &style, marker, content.first_baseline);
        }

        let top_offset = margin.top + border.top + padding.top;
        AtomOut {
            id,
            margin_width: sanitize(margin.left + edges + width + margin.right),
            margin_height: sanitize(
                top_offset + height + padding.bottom + border.bottom + margin.bottom,
            ),
            // An inline-flex box aligns by its first baseline (CSS Flexbox 1
            // §8.5); an inline-block by its last line's.
            baseline: if has_items {
                content.first_baseline
            } else {
                content.last_baseline
            }
            .map(|b| b + top_offset),
        }
    }

    /// Add a list marker box outside the content box of `id`, aligned with
    /// the first line's baseline (or where the first line would be).
    fn add_marker(
        &mut self,
        id: LayoutBoxId,
        style: &Arc<ComputedStyle>,
        text: &str,
        first_baseline: Option<f32>,
    ) {
        let m = self.metrics_for(style);
        let run = self.fonts.shape(m.font, style.font_size, text);
        let baseline = first_baseline.unwrap_or(m.above);
        let marker = self.push(LayoutBox {
            kind: BoxKind::ListMarker(TextFragment {
                text: text.to_owned(),
                run: run.clone(),
                font: m.font,
                baseline,
            }),
            node: None,
            pseudo: None,
            style: style.clone(),
            content: Rect::new(
                -run.advance,
                baseline - m.ascent,
                run.advance,
                m.ascent + m.descent,
            ),
            padding: Edges::all(0.0),
            border: Edges::all(0.0),
            margin: Edges::all(0.0),
            children: Vec::new(),
        });
        self.get_mut(id).children.insert(0, marker);
    }
}

/// §10.3.3: resolve padding, borders, `width`, and horizontal margins of
/// a block-level box against its containing block width, then clamp the
/// width by `min-width`/`max-width` (§10.4) and redo the margins.
///
/// `used_width` overrides all of that with an already-final width, for
/// replaced elements (§10.3.4), leaving only the margins to solve.
/// The content width that `min-content`, `max-content`, or `fit-content`
/// picks given the box's intrinsic widths and the space available.
pub(crate) fn keyword_width(
    keyword: luma_style::ContentSize,
    min_c: f32,
    max_c: f32,
    available: f32,
) -> f32 {
    use luma_style::ContentSize;
    match keyword {
        ContentSize::MinContent => min_c,
        ContentSize::MaxContent => max_c,
        ContentSize::FitContent => min_c.max(available).min(max_c),
    }
}

fn block_horizontal(style: &ComputedStyle, cb_width: f32, used_width: Option<f32>) -> Horizontal {
    let padding = resolve_edges(&style.padding, cb_width);
    let border = border_edges(&style.border_width);
    let edges = padding.left + padding.right + border.left + border.right;
    let ml = resolve_size(style.margin.left, cb_width);
    let mr = resolve_size(style.margin.right, cb_width);
    let (sizing, _) = box_sizing_edges(style, cb_width);
    let min_w = content_size(resolve_size(style.min_width, cb_width), sizing).unwrap_or(0.0);
    let max_w = content_size(resolve_max(style.max_width, Some(cb_width)), sizing);

    let solve = |width: Option<f32>| -> (f32, f32, f32) {
        match width {
            None => {
                // Auto width absorbs everything; auto margins become 0.
                let ml = ml.unwrap_or(0.0);
                let mr = mr.unwrap_or(0.0);
                let w = (cb_width - ml - mr - edges).max(0.0);
                (ml, mr, w)
            }
            Some(w) => {
                let fixed = edges + w + ml.unwrap_or(0.0) + mr.unwrap_or(0.0);
                let (ml, mr) = if fixed > cb_width {
                    // Over-constrained: auto margins are 0 and the right
                    // margin takes the (negative) remainder.
                    let ml = ml.unwrap_or(0.0);
                    (ml, cb_width - edges - w - ml)
                } else {
                    match (ml, mr) {
                        (None, None) => {
                            let half = (cb_width - edges - w) / 2.0;
                            (half, half)
                        }
                        (None, Some(mr)) => (cb_width - edges - w - mr, mr),
                        (Some(ml), None) => (ml, cb_width - edges - w - ml),
                        (Some(ml), Some(_)) => (ml, cb_width - edges - w - ml),
                    }
                };
                (ml, mr, w)
            }
        }
    };

    let (margin_left, margin_right, width) = match used_width {
        Some(w) => solve(Some(w)),
        None => {
            let specified = content_size(resolve_size(style.width, cb_width), sizing);
            let (ml, mr, w) = solve(specified);
            let clamped = clamp_min_max(w, Some(min_w), max_w);
            if clamped == w {
                (ml, mr, w)
            } else {
                solve(Some(clamped))
            }
        }
    };
    Horizontal {
        padding,
        border,
        margin_left: sanitize(margin_left),
        margin_right: sanitize(margin_right),
        width: sanitize(width).max(0.0),
    }
}

/// Whether a block-level box establishes a block formatting context (or
/// is replaced), so that it must not overlap floats.
fn establishes_bfc(kind: &Kind, style: &ComputedStyle) -> bool {
    kind.is_item_container()
        || matches!(
            kind,
            Kind::BlockImage(_) | Kind::TableWrapper { .. } | Kind::TableCaption
        )
        || style.is_scroll_container()
        || style.display == luma_style::Display::FlowRoot
}

/// Vertical margins (percentages against the containing block *width*,
/// §8.3) and the height constraints (§10.5, §10.7).
fn vertical(style: &ComputedStyle, cb_width: f32, cb_height: Option<f32>) -> Vertical {
    let margin_of = |s: Size| resolve_size(s, cb_width).unwrap_or(0.0);
    let (_, sizing) = box_sizing_edges(style, cb_width);
    Vertical {
        margin_top: margin_of(style.margin.top),
        margin_bottom: margin_of(style.margin.bottom),
        specified: content_size(resolve_size_indefinite(style.height, cb_height), sizing)
            .map(|h| h.max(0.0)),
        min: content_size(resolve_size_indefinite(style.min_height, cb_height), sizing)
            .unwrap_or(0.0)
            .max(0.0),
        max: content_size(resolve_max(style.max_height, cb_height), sizing),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn margin_sets_collapse_per_spec() {
        let mut s = MarginSet::from(16.0);
        s.add(16.0);
        assert_eq!(s.collapsed(), 16.0);
        let mut s = MarginSet::from(20.0);
        s.add(10.0);
        assert_eq!(s.collapsed(), 20.0);
        let mut s = MarginSet::from(20.0);
        s.add(-5.0);
        assert_eq!(s.collapsed(), 15.0);
        let mut s = MarginSet::from(-5.0);
        s.add(-10.0);
        assert_eq!(s.collapsed(), -10.0);
        let mut s = MarginSet::from(8.0);
        s.union(MarginSet::from(21.0));
        s.union(MarginSet::from(-3.0));
        assert_eq!(s.collapsed(), 18.0);
        assert_eq!(MarginSet::default().collapsed(), 0.0);
    }
}
