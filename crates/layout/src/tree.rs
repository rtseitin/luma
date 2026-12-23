//! The layout tree: an arena of positioned boxes.

use std::fmt::Write as _;
use std::ops::Index;
use std::sync::Arc;

use luma_dom::{Document, NodeId};
use luma_image::ImageData;
use luma_style::{ComputedStyle, Edges, PseudoElement, Viewport};
use luma_text::{FontId, ShapedRun};

use crate::geometry::{Rect, sanitize};

/// Handle to a box in a [`LayoutTree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LayoutBoxId(pub(crate) u32);

impl LayoutBoxId {
    /// Position of the box in the tree's arena.
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// One line's worth of text from a single text node, shaped.
#[derive(Debug, Clone, PartialEq)]
pub struct TextFragment {
    /// The characters on this line, after whitespace processing.
    pub text: String,
    /// The glyphs for `text`. Its `advance` equals the box's content
    /// width; spaces on justified lines have widened advances.
    pub run: ShapedRun,
    /// The face the text was shaped with. The size is the style's
    /// `font_size`.
    pub font: FontId,
    /// Absolute y coordinate of the baseline the glyphs sit on.
    pub baseline: f32,
}

/// What a [`LayoutBox`] is.
#[derive(Debug, Clone, PartialEq)]
pub enum BoxKind {
    /// A block-level block container.
    Block,
    /// A block container generated to hold inline content that sits next
    /// to block-level siblings (CSS 2.1 §9.2.1.1).
    AnonymousBlock,
    /// One line's fragment of an inline box (`<span>`, `<a>`, ...). An
    /// inline that spans several lines produces one `Inline` box per line;
    /// only the first carries left edges and only the last right edges.
    Inline,
    /// An inline-level block container (`display: inline-block`).
    InlineBlock,
    /// A block-level flex container (`display: flex`). Its children are
    /// its flex items, in `order`.
    Flex,
    /// An inline-level flex container (`display: inline-flex`), placed in
    /// its line like an inline-block.
    InlineFlex,
    /// A block-level grid container (`display: grid`). Its children are
    /// its grid items, in `order`.
    Grid,
    /// An inline-level grid container (`display: inline-grid`).
    InlineGrid,
    /// One line's worth of a text node.
    Text(TextFragment),
    /// A line box: holds the fragments of one line of inline content.
    LineBox,
    /// A list item's marker (`• `, `3. `), positioned outside the content
    /// box, aligned with the first line.
    ListMarker(TextFragment),
    /// A replaced image (`<img>`). The content box is where the picture is
    /// drawn, scaled from its intrinsic size.
    Image(Arc<ImageData>),
    /// The box around a table and its captions (CSS 2.1 §17.4), which
    /// takes the table's place in the flow: it has the table's margins and
    /// positioning, and the table element's node. Block-level, or placed
    /// in its line like an inline-block for `inline-table`.
    TableWrapper,
}

impl BoxKind {
    /// Short name used by [`LayoutTree::dump`].
    pub fn name(&self) -> &'static str {
        match self {
            BoxKind::Block => "Block",
            BoxKind::AnonymousBlock => "AnonymousBlock",
            BoxKind::Inline => "Inline",
            BoxKind::InlineBlock => "InlineBlock",
            BoxKind::Flex => "Flex",
            BoxKind::InlineFlex => "InlineFlex",
            BoxKind::Grid => "Grid",
            BoxKind::InlineGrid => "InlineGrid",
            BoxKind::TableWrapper => "TableWrapper",
            BoxKind::Text(_) => "Text",
            BoxKind::LineBox => "Line",
            BoxKind::ListMarker(_) => "Marker",
            BoxKind::Image(_) => "Image",
        }
    }
}

/// A box with resolved geometry.
///
/// All rectangles are in absolute CSS pixels relative to the top-left of
/// the document (not the viewport; scrolling is the caller's business).
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutBox {
    /// What kind of box this is.
    pub kind: BoxKind,
    /// The DOM node that generated the box; `None` for anonymous boxes
    /// (anonymous blocks, line boxes, markers). A `::before` or `::after`
    /// box (and its text) has its originating element's node.
    pub node: Option<NodeId>,
    /// Which pseudo-element generated the box, if any.
    pub pseudo: Option<PseudoElement>,
    /// The computed style the box was laid out with. Anonymous boxes get a
    /// style inherited from their parent.
    pub style: Arc<ComputedStyle>,
    /// The content box.
    pub content: Rect,
    /// Resolved padding, in pixels.
    pub padding: Edges<f32>,
    /// Resolved border widths, in pixels.
    pub border: Edges<f32>,
    /// Resolved margins, in pixels. For blocks these are the used values
    /// before collapsing; the collapsed result is reflected in positions.
    pub margin: Edges<f32>,
    /// Child boxes in tree (paint) order.
    pub children: Vec<LayoutBoxId>,
}

impl LayoutBox {
    /// Content box plus padding.
    pub fn padding_rect(&self) -> Rect {
        self.content.outset(&self.padding)
    }

    /// Padding box plus borders.
    pub fn border_rect(&self) -> Rect {
        self.padding_rect().outset(&self.border)
    }

    /// Border box plus margins.
    pub fn margin_rect(&self) -> Rect {
        self.border_rect().outset(&self.margin)
    }

    /// The text of a `Text` or `ListMarker` box.
    pub fn text(&self) -> Option<&TextFragment> {
        match &self.kind {
            BoxKind::Text(t) | BoxKind::ListMarker(t) => Some(t),
            _ => None,
        }
    }
}

/// The result of layout: positioned boxes in an arena.
#[derive(Debug, Clone)]
pub struct LayoutTree {
    pub(crate) boxes: Vec<LayoutBox>,
    pub(crate) root: LayoutBoxId,
    pub(crate) viewport: Viewport,
    pub(crate) document_height: f32,
    pub(crate) document_width: f32,
}

impl LayoutTree {
    /// The root block (the `<html>` element's box).
    pub fn root(&self) -> LayoutBoxId {
        self.root
    }

    /// Borrow a box. Also available as `tree[id]`.
    pub fn get(&self, id: LayoutBoxId) -> &LayoutBox {
        &self.boxes[id.index()]
    }

    /// Number of boxes.
    pub fn len(&self) -> usize {
        self.boxes.len()
    }

    /// Whether there are no boxes (never, after [`crate::layout`]).
    pub fn is_empty(&self) -> bool {
        self.boxes.is_empty()
    }

    /// The viewport the tree was laid out for.
    pub fn viewport(&self) -> Viewport {
        self.viewport
    }

    /// Height of the whole document: the bottom of the lowest margin box,
    /// or the viewport height if the content is shorter. This is the
    /// scrollable height.
    pub fn document_height(&self) -> f32 {
        self.document_height
    }

    /// Width of the whole document: the right edge of the right-most
    /// border box, or the viewport width if the content is narrower. This
    /// is the scrollable width.
    pub fn document_width(&self) -> f32 {
        self.document_width
    }

    /// Every box with its id, in arena order (parents before children).
    pub fn iter(&self) -> impl Iterator<Item = (LayoutBoxId, &LayoutBox)> {
        self.boxes
            .iter()
            .enumerate()
            .map(|(i, b)| (LayoutBoxId(i as u32), b))
    }

    /// Ids of `id` and all of its descendants in tree (paint) order.
    pub fn pre_order(&self, id: LayoutBoxId) -> Vec<LayoutBoxId> {
        let mut out = Vec::new();
        let mut stack = vec![id];
        while let Some(id) = stack.pop() {
            out.push(id);
            stack.extend(self.get(id).children.iter().rev());
        }
        out
    }

    /// The scroll container box of element `node`, if it has one: its
    /// principal box, when `overflow` makes it scrollable.
    pub fn scroll_container(&self, node: NodeId) -> Option<LayoutBoxId> {
        self.boxes_for(node).into_iter().find(|&id| {
            let b = self.get(id);
            b.pseudo.is_none() && b.style.is_scroll_container()
        })
    }

    /// How far the contents of scroll container `id` can be scrolled,
    /// `(right, down)`, from where they are now: the part of its
    /// scrollable overflow past the right and bottom edges of its padding
    /// box. Content inside a nested box that clips counts as that box,
    /// and `position: fixed` content doesn't scroll at all.
    pub fn scroll_range(&self, id: LayoutBoxId) -> (f32, f32) {
        let own = self.get(id).padding_rect();
        let (mut right, mut bottom) = (own.right(), own.bottom());
        let mut stack: Vec<LayoutBoxId> = self.get(id).children.clone();
        while let Some(child) = stack.pop() {
            let b = self.get(child);
            if b.style.position == luma_style::Position::Fixed {
                continue;
            }
            let rect = b.border_rect();
            if rect.width > 0.0 || rect.height > 0.0 {
                right = right.max(rect.right());
                bottom = bottom.max(rect.bottom());
            }
            if !(b.node.is_some() && b.pseudo.is_none() && b.style.clips_overflow()) {
                stack.extend(b.children.iter().copied());
            }
        }
        (
            sanitize(right - own.right()).max(0.0),
            sanitize(bottom - own.bottom()).max(0.0),
        )
    }

    /// Scroll the contents of scroll container `id` by `(dx, dy)`: move
    /// everything inside it left and up by that much. The caller keeps
    /// the offsets within [`LayoutTree::scroll_range`]. What is scrolled
    /// out of the box is clipped when painted, as overflow already is.
    pub fn scroll_contents(&mut self, id: LayoutBoxId, dx: f32, dy: f32) {
        if !(dx.is_finite() && dy.is_finite()) || (dx == 0.0 && dy == 0.0) {
            return;
        }
        let mut stack: Vec<LayoutBoxId> = self.get(id).children.clone();
        while let Some(child) = stack.pop() {
            let b = &mut self.boxes[child.index()];
            if b.style.position == luma_style::Position::Fixed {
                continue;
            }
            b.content.x -= dx;
            b.content.y -= dy;
            if let BoxKind::Text(text) | BoxKind::ListMarker(text) = &mut b.kind {
                text.baseline -= dy;
            }
            stack.extend(b.children.iter().copied());
        }
    }

    /// Where scroll container `id`, whose contents are scrolled to `at`,
    /// should rest under CSS Scroll Snap (CSS Scroll Snap 1 §5, §6): the
    /// nearest snap position on each axis its `scroll-snap-type` snaps.
    /// With `proximity`, only a position within a third of the snapport
    /// counts. `None` when it doesn't snap or has no snap positions.
    pub fn snap_target(&self, id: LayoutBoxId, at: (f32, f32)) -> Option<(f32, f32)> {
        use luma_style::SnapAlign;
        let container = self.get(id);
        let snap = container.style.scroll_snap_type;
        if !snap.x && !snap.y {
            return None;
        }
        let pad = container.padding_rect();
        let sp = &container.style.scroll_padding;
        // The snapport, in unscrolled coordinates.
        let left = pad.x + sp.left.resolve(pad.width);
        let right = pad.right() - sp.right.resolve(pad.width);
        let top = pad.y + sp.top.resolve(pad.height);
        let bottom = pad.bottom() - sp.bottom.resolve(pad.height);
        let (more_x, more_y) = self.scroll_range(id);
        let (max_x, max_y) = (at.0 + more_x, at.1 + more_y);
        let position = |align: SnapAlign, start: f32, end: f32, port: (f32, f32)| match align {
            SnapAlign::None => None,
            SnapAlign::Start => Some(start - port.0),
            SnapAlign::End => Some(end - port.1),
            SnapAlign::Center => Some((start + end) / 2.0 - (port.0 + port.1) / 2.0),
        };
        let (mut best_x, mut best_y): (Option<f32>, Option<f32>) = (None, None);
        let closer = |best: &mut Option<f32>, candidate: f32, current: f32, max: f32| {
            let candidate = candidate.clamp(0.0, max.max(0.0));
            if best.is_none_or(|b| (candidate - current).abs() < (b - current).abs()) {
                *best = Some(candidate);
            }
        };
        let mut stack: Vec<LayoutBoxId> = container.children.clone();
        while let Some(child) = stack.pop() {
            let b = self.get(child);
            if b.node.is_some() && b.pseudo.is_none() {
                let align = b.style.scroll_snap_align;
                // Boxes are where scrolling put them; snap positions are
                // in the contents' own coordinates.
                let r = b.border_rect();
                let (x0, x1) = (r.x + at.0, r.right() + at.0);
                let (y0, y1) = (r.y + at.1, r.bottom() + at.1);
                if snap.x
                    && let Some(p) = position(align.inline, x0, x1, (left, right))
                {
                    closer(&mut best_x, p, at.0, max_x);
                }
                if snap.y
                    && let Some(p) = position(align.block, y0, y1, (top, bottom))
                {
                    closer(&mut best_y, p, at.1, max_y);
                }
                // Snap areas of nested scroll containers are theirs.
                if b.style.is_scroll_container() {
                    continue;
                }
            }
            stack.extend(b.children.iter().copied());
        }
        let near = |best: Option<f32>, current: f32, port: f32| {
            best.filter(|&b| snap.mandatory || (b - current).abs() <= port / 3.0)
        };
        let x = near(best_x, at.0, right - left);
        let y = near(best_y, at.1, bottom - top);
        (x.is_some() || y.is_some()).then(|| (x.unwrap_or(at.0), y.unwrap_or(at.1)))
    }

    /// Scroll the contents of each element in `offsets` to its offset,
    /// in a tree fresh from layout (where nothing is scrolled). Offsets
    /// are clamped to what the element has; the ones that came to
    /// something are returned. Elements that aren't scroll containers
    /// are skipped.
    pub fn scroll_elements(
        &mut self,
        doc: &Document,
        offsets: &[(NodeId, (f32, f32))],
    ) -> Vec<(NodeId, (f32, f32))> {
        // Outer scrollers first, so an inner one's range isn't measured
        // against boxes that have yet to move with their container.
        let mut ordered: Vec<(usize, NodeId, (f32, f32))> = offsets
            .iter()
            .map(|&(node, offset)| (doc.ancestors(node).count(), node, offset))
            .collect();
        ordered.sort_by_key(|&(depth, node, _)| (depth, node.index()));
        let mut applied = Vec::new();
        for (_, node, (x, y)) in ordered {
            let Some(id) = self.scroll_container(node) else {
                continue;
            };
            let (max_x, max_y) = self.scroll_range(id);
            let clamp = |v: f32, max: f32| {
                if v.is_finite() {
                    v.clamp(0.0, max)
                } else {
                    0.0
                }
            };
            let (x, y) = (clamp(x, max_x), clamp(y, max_y));
            if (x, y) != (0.0, 0.0) {
                self.scroll_contents(id, x, y);
                applied.push((node, (x, y)));
            }
        }
        applied
    }

    /// Restyle the boxes of element `node` (or its `pseudo`-element), and
    /// of the text directly inside it, from `old` to `new`, for an
    /// animation step that changes only painting
    /// ([`luma_style::StyleMap::advance`]). Boxes with a derived copy of
    /// `old` (blockified, out of flow) get the changed properties copied
    /// in. Returns the area (in document coordinates) whose painting may
    /// have changed: what those boxes and their contents cover, under the
    /// old and the new transform, widened for shadows and outlines.
    pub fn replace_style(
        &mut self,
        doc: &Document,
        node: NodeId,
        pseudo: Option<PseudoElement>,
        old: &Arc<ComputedStyle>,
        new: &Arc<ComputedStyle>,
    ) -> Option<Rect> {
        let ids: Vec<LayoutBoxId> = self
            .iter()
            .filter(|(_, b)| {
                b.pseudo == pseudo
                    && b.node.is_some_and(|n| {
                        n == node
                            || (pseudo.is_none()
                                && doc[n].is_text()
                                && doc.get(n).parent() == Some(node))
                    })
            })
            .map(|(id, _)| id)
            .collect();
        if ids.is_empty() {
            return None;
        }
        // Each box's parent, to map through ancestors' transforms.
        let mut parent = vec![None; self.boxes.len()];
        for (pid, b) in self.iter() {
            for &c in &b.children {
                parent[c.0 as usize] = Some(pid);
            }
        }
        let through_ancestors = |mut r: Rect, id: LayoutBoxId| -> Rect {
            let mut at = parent[id.0 as usize];
            while let Some(p) = at {
                let b = self.get(p);
                let br = b.border_rect();
                if let Some(m) = b.style.transform_matrix((br.x, br.y, br.width, br.height)) {
                    r = transformed_bounds(r, &m);
                }
                at = parent[p.0 as usize];
            }
            r
        };
        let mut dirty: Option<Rect> = None;
        let mut add = |r: Rect| {
            dirty = Some(match dirty {
                Some(d) => {
                    let x = d.x.min(r.x);
                    let y = d.y.min(r.y);
                    Rect::new(
                        x,
                        y,
                        d.right().max(r.right()) - x,
                        d.bottom().max(r.bottom()) - y,
                    )
                }
                None => r,
            });
        };
        for &id in &ids {
            // Everything inside, untransformed.
            let mut area: Option<Rect> = None;
            for d in self.pre_order(id) {
                let r = self.get(d).border_rect();
                area = Some(match area {
                    Some(a) => {
                        let x = a.x.min(r.x);
                        let y = a.y.min(r.y);
                        Rect::new(
                            x,
                            y,
                            a.right().max(r.right()) - x,
                            a.bottom().max(r.bottom()) - y,
                        )
                    }
                    None => r,
                });
            }
            let Some(area) = area else { continue };
            let border = self.get(id).border_rect();
            for style in [old, new] {
                // Shadows, outlines and blur reach past the box.
                let spread = style
                    .box_shadow
                    .iter()
                    .map(|s| s.blur * 2.0 + s.spread.abs() + s.x.abs().max(s.y.abs()))
                    .fold(0.0f32, f32::max)
                    + style.outline_width
                    + style.outline_offset.abs()
                    + 2.0;
                let own =
                    match style.transform_matrix((border.x, border.y, border.width, border.height))
                    {
                        Some(m) => transformed_bounds(area, &m),
                        None => area,
                    };
                let r = through_ancestors(own, id);
                if r.x.is_finite() && r.y.is_finite() && r.width.is_finite() && r.height.is_finite()
                {
                    add(Rect::new(
                        r.x - spread,
                        r.y - spread,
                        r.width + 2.0 * spread,
                        r.height + 2.0 * spread,
                    ));
                }
            }
        }
        for &id in &ids {
            let b = &mut self.boxes[id.0 as usize];
            b.style = if Arc::ptr_eq(&b.style, old) {
                new.clone()
            } else {
                Arc::new(luma_style::restyled(&b.style, old, new))
            };
        }
        dirty
    }

    /// All boxes generated by DOM node `node` itself (not its
    /// pseudo-elements), in tree order. Blocks have exactly one; inlines
    /// and text nodes have one per line they occupy.
    pub fn boxes_for(&self, node: NodeId) -> Vec<LayoutBoxId> {
        self.pre_order(self.root)
            .into_iter()
            .filter(|&id| {
                let b = self.get(id);
                b.node == Some(node) && b.pseudo.is_none()
            })
            .collect()
    }

    /// An indented, one-line-per-box description, e.g.
    ///
    /// ```text
    /// Block <html> at (0,0) size 1024x768
    ///   Block <body> at (8,8) size 1008x37
    ///     Block <p#intro.note> at (8,8) size 1008x37
    ///       Line at (8,8) size 1008x18.4
    ///         Text "Hello" at (8,9.6) size 41.2x14.9 baseline=21.2
    /// ```
    ///
    /// Numbers are rounded to two decimals. Pass the document to label
    /// element boxes with their tag, id, and classes; without it only kinds
    /// are shown.
    pub fn dump(&self, doc: Option<&Document>) -> String {
        let mut out = String::new();
        let mut stack = vec![(self.root, 0usize)];
        while let Some((id, depth)) = stack.pop() {
            let b = self.get(id);
            out.push_str(&"  ".repeat(depth));
            out.push_str(b.kind.name());
            match &b.kind {
                BoxKind::Text(t) | BoxKind::ListMarker(t) => {
                    let _ = write!(out, " {:?}", t.text);
                }
                _ => {
                    if let Some(el) = doc.and_then(|d| b.node.and_then(|n| d.element(n))) {
                        out.push_str(" <");
                        out.push_str(&el.name);
                        if let Some(id) = el.id() {
                            let _ = write!(out, "#{id}");
                        }
                        for class in el.classes() {
                            let _ = write!(out, ".{class}");
                        }
                        match b.pseudo {
                            Some(PseudoElement::Before) => out.push_str("::before"),
                            Some(PseudoElement::After) => out.push_str("::after"),
                            _ => {}
                        }
                        out.push('>');
                    }
                }
            }
            let _ = write!(
                out,
                " at ({},{}) size {}x{}",
                num(b.content.x),
                num(b.content.y),
                num(b.content.width),
                num(b.content.height)
            );
            if let Some(t) = b.text() {
                let _ = write!(out, " baseline={}", num(t.baseline));
            }
            if let BoxKind::Image(image) = &b.kind {
                let i = image.intrinsic();
                let dim = |v: Option<f32>| v.map_or("?".to_owned(), num);
                let _ = write!(out, " intrinsic {}x{}", dim(i.width), dim(i.height));
                if (i.width.is_none() || i.height.is_none())
                    && let Some(r) = i.ratio
                {
                    let _ = write!(out, " ratio {}", num(r));
                }
            }
            out.push('\n');
            stack.extend(b.children.iter().rev().map(|&c| (c, depth + 1)));
        }
        out
    }
}

/// The bounding box of `r` mapped through `m`.
pub fn transformed_bounds(r: Rect, m: &luma_style::Affine) -> Rect {
    let corners = [
        (r.x, r.y),
        (r.right(), r.y),
        (r.x, r.bottom()),
        (r.right(), r.bottom()),
    ]
    .map(|p| m.apply(p));
    let x0 = corners.iter().map(|c| c.0).fold(f32::INFINITY, f32::min);
    let y0 = corners.iter().map(|c| c.1).fold(f32::INFINITY, f32::min);
    let x1 = corners
        .iter()
        .map(|c| c.0)
        .fold(f32::NEG_INFINITY, f32::max);
    let y1 = corners
        .iter()
        .map(|c| c.1)
        .fold(f32::NEG_INFINITY, f32::max);
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

impl Index<LayoutBoxId> for LayoutTree {
    type Output = LayoutBox;

    fn index(&self, id: LayoutBoxId) -> &LayoutBox {
        self.get(id)
    }
}

/// A number with at most two decimals and no trailing zeros.
pub(crate) fn num(v: f32) -> String {
    let s = format!("{v:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" {
        "0".to_owned()
    } else {
        s.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_formatting() {
        assert_eq!(num(16.0), "16");
        assert_eq!(num(13.333_333), "13.33");
        assert_eq!(num(0.5), "0.5");
        assert_eq!(num(-0.0), "0");
        assert_eq!(num(-2.25), "-2.25");
        assert_eq!(num(1e7), "10000000");
    }

    #[test]
    fn rects_nest() {
        let b = LayoutBox {
            kind: BoxKind::Block,
            node: None,
            pseudo: None,
            style: Arc::new(ComputedStyle::initial()),
            content: Rect::new(100.0, 100.0, 50.0, 20.0),
            padding: Edges::all(5.0),
            border: Edges::all(1.0),
            margin: Edges {
                top: 10.0,
                right: 0.0,
                bottom: 10.0,
                left: 0.0,
            },
            children: vec![],
        };
        assert_eq!(b.padding_rect(), Rect::new(95.0, 95.0, 60.0, 30.0));
        assert_eq!(b.border_rect(), Rect::new(94.0, 94.0, 62.0, 32.0));
        assert_eq!(b.margin_rect(), Rect::new(94.0, 84.0, 62.0, 52.0));
    }
}
