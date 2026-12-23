//! Positioned layout: CSS 2.1 [§9.3][scheme], [§10.3.7][w] and
//! [§10.6.4][h], and [CSS Positioned Layout 3][pos3].
//!
//! [scheme]: https://www.w3.org/TR/CSS21/visuren.html#choose-position
//! [w]: https://www.w3.org/TR/CSS21/visudet.html#abs-non-replaced-width
//! [h]: https://www.w3.org/TR/CSS21/visudet.html#abs-non-replaced-height
//! [pos3]: https://www.w3.org/TR/css-position-3/
//!
//! - `relative` boxes are laid out in flow and then shifted, with their
//!   subtree, while coordinates are made absolute ([`absolutize`]).
//!   `sticky` boxes are positioned but never shifted: sticking needs
//!   scrolling.
//! - `absolute` and `fixed` boxes are left out of flow by the box tree,
//!   which leaves a placeholder recording their static position. Once the
//!   whole flow is laid out and absolute, [`Ctx::layout_positioned`] sizes
//!   and places each one against its containing block: the padding box of
//!   the nearest positioned ancestor (its first fragment, for an inline),
//!   or the viewport for `fixed` boxes and when there is none. A
//!   positioned box can contain further positioned boxes; they are laid
//!   out after it, in the same pass.

use std::collections::HashMap;

use luma_dom::{Document, NodeId};
use luma_style::{ComputedStyle, Edges, Position, Size};

use crate::block::{BlockHeight, Ctx};
use crate::box_tree::{BoxIdx, Kind};
use crate::geometry::{
    Rect, border_edges, box_sizing_edges, clamp_min_max, content_size, resolve_edges, resolve_max,
    resolve_size, sanitize,
};
use crate::replaced::replaced_size;
use crate::tree::{BoxKind, LayoutBox, LayoutBoxId};

/// Whether a box's content box is the containing block of its in-flow
/// children (so it is what their percentage insets refer to).
fn is_block_container(kind: &BoxKind) -> bool {
    matches!(
        kind,
        BoxKind::Block
            | BoxKind::AnonymousBlock
            | BoxKind::InlineBlock
            | BoxKind::Flex
            | BoxKind::InlineFlex
            | BoxKind::Grid
            | BoxKind::InlineGrid
            | BoxKind::TableWrapper
    )
}

/// The containing block a relative offset refers to: a rectangle, and
/// whether its height is definite (otherwise percentage `top` and
/// `bottom` are `auto`).
#[derive(Debug, Clone, Copy)]
struct OffsetBasis {
    rect: Rect,
    definite_height: bool,
}

/// `position: relative`'s shift (§9.4.3): `left` wins over `right` and
/// `top` over `bottom`; `auto` on both sides is no shift.
fn relative_offset(style: &ComputedStyle, cb: OffsetBasis) -> (f32, f32) {
    if style.position != Position::Relative {
        return (0.0, 0.0);
    }
    let resolve = |s: Size, basis: Option<f32>| match s {
        Size::Auto => None,
        Size::Length(l) if l.has_percent() && basis.is_none() => None,
        Size::Length(l) => Some(sanitize(l.resolve(basis.unwrap_or(0.0)))),
    };
    let width = Some(cb.rect.width);
    let height = cb.definite_height.then_some(cb.rect.height);
    let i = &style.inset;
    let dx = resolve(i.left, width)
        .or_else(|| resolve(i.right, width).map(|r| -r))
        .unwrap_or(0.0);
    let dy = resolve(i.top, height)
        .or_else(|| resolve(i.bottom, height).map(|b| -b))
        .unwrap_or(0.0);
    (dx, dy)
}

/// Convert the parent-relative coordinates of `root` and its subtree to
/// absolute ones, applying relative offsets on the way. `root`'s own
/// content rectangle is relative to `origin`; `cb` is its containing
/// block, for percentage offsets.
pub(crate) fn absolutize(
    boxes: &mut [LayoutBox],
    root: LayoutBoxId,
    origin: (f32, f32),
    cb: Rect,
    cb_definite_height: bool,
) {
    let basis = OffsetBasis {
        rect: cb,
        definite_height: cb_definite_height,
    };
    let mut stack = vec![(root, origin.0, origin.1, basis)];
    while let Some((id, dx, dy, cb)) = stack.pop() {
        let b = &mut boxes[id.index()];
        // Text fragments share their element's style, but only element
        // boxes are shifted (once, with their subtree).
        let element = b.node.is_some() && b.text().is_none() && b.kind != BoxKind::LineBox;
        let (ox, oy) = if element {
            relative_offset(&b.style, cb)
        } else {
            (0.0, 0.0)
        };
        b.content.x = sanitize(b.content.x + dx + ox);
        b.content.y = sanitize(b.content.y + dy + oy);
        if let BoxKind::Text(t) | BoxKind::ListMarker(t) = &mut b.kind {
            t.baseline = sanitize(t.baseline + dy + oy);
        }
        let child_cb = if is_block_container(&b.kind) {
            OffsetBasis {
                rect: b.content,
                definite_height: !matches!(b.style.height, Size::Auto),
            }
        } else {
            cb
        };
        let (cx, cy) = (b.content.x, b.content.y);
        stack.extend(b.children.iter().map(|&c| (c, cx, cy, child_cb)));
    }
}

/// One axis of an absolutely positioned box: the start and end insets,
/// the size, and the margins, with `None` for `auto`.
struct Axis {
    start: Option<f32>,
    end: Option<f32>,
    margin_start: Option<f32>,
    margin_end: Option<f32>,
    /// Padding plus border on this axis.
    edges: f32,
    /// The containing block's size on this axis.
    cb: f32,
    /// The static position, relative to the containing block's start.
    static_start: f32,
}

/// The solved axis: offset of the margin box from the containing block's
/// start, the content size, and the used margins.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Solved {
    start: f32,
    size: f32,
    margin_start: f32,
    margin_end: f32,
}

impl Axis {
    /// §10.3.7 (and its vertical twin §10.6.4) for a known `size`, or for
    /// an `auto` size given `fit`, which maps the available space to the
    /// size (shrink-to-fit horizontally, the content height vertically).
    fn solve(&self, size: Option<f32>, fit: &mut dyn FnMut(f32) -> f32) -> Solved {
        let (cb, edges) = (self.cb, self.edges);
        let used = |m: Option<f32>| m.unwrap_or(0.0);
        match (self.start, size, self.end) {
            (None, None, None) => {
                let (ms, me) = (used(self.margin_start), used(self.margin_end));
                let start = self.static_start;
                let size = fit((cb - start - ms - me - edges).max(0.0));
                Solved {
                    start,
                    size,
                    margin_start: ms,
                    margin_end: me,
                }
            }
            (Some(start), Some(size), Some(end)) => {
                let free = cb - start - end - size - edges;
                let (ms, me) = match (self.margin_start, self.margin_end) {
                    // Centre (see `solve_ltr` for the horizontal rule when
                    // there is no room).
                    (None, None) => (free / 2.0, free / 2.0),
                    (None, Some(me)) => (free - me, me),
                    (Some(ms), None) => (ms, free - ms),
                    // Over-constrained: the end inset is ignored.
                    (Some(ms), Some(me)) => (ms, me),
                };
                Solved {
                    start,
                    size,
                    margin_start: ms,
                    margin_end: me,
                }
            }
            (start, size, end) => {
                let (ms, me) = (used(self.margin_start), used(self.margin_end));
                let outer = |size: f32| ms + edges + size + me;
                let (start, size) = match (start, size, end) {
                    (None, None, Some(end)) => {
                        let size = fit((cb - end - ms - me - edges).max(0.0));
                        (cb - end - outer(size), size)
                    }
                    (None, Some(size), None) => (self.static_start, size),
                    (Some(start), None, None) => {
                        (start, fit((cb - start - ms - me - edges).max(0.0)))
                    }
                    (None, Some(size), Some(end)) => (cb - end - outer(size), size),
                    (Some(start), None, Some(end)) => {
                        (start, (cb - start - end - ms - me - edges).max(0.0))
                    }
                    (Some(start), Some(size), None) => (start, size),
                    _ => unreachable!("the other cases are handled above"),
                };
                Solved {
                    start,
                    size,
                    margin_start: ms,
                    margin_end: me,
                }
            }
        }
    }
}

impl Ctx<'_> {
    /// Lay out every out-of-flow box recorded in `self.placeholders`,
    /// including those found inside other out-of-flow boxes, and put each
    /// in its placeholder's place in the tree. Coordinates in the arena
    /// must already be absolute.
    pub(crate) fn layout_positioned(&mut self, doc: &Document, viewport: Rect) {
        let mut first_box: HashMap<NodeId, LayoutBoxId> = HashMap::new();
        let mut scanned = 0;
        let mut i = 0;
        while i < self.placeholders.len() {
            for (k, b) in self.boxes[scanned..].iter().enumerate() {
                if let Some(n) = b.node.filter(|_| b.pseudo.is_none()) {
                    first_box
                        .entry(n)
                        .or_insert(LayoutBoxId((scanned + k) as u32));
                }
            }
            scanned = self.boxes.len();

            let ph = self.placeholders[i];
            i += 1;
            let target = ph.target;
            let node = self.bt.get(target);
            let at = self.boxes[ph.id.index()].content;
            // A pseudo-element's box is inside its element's. A fixed
            // box's containing block is the viewport unless a transformed
            // ancestor takes its place.
            let fixed = node.style.position == Position::Fixed;
            let cb = node
                .node
                .and_then(|n| {
                    containing_block(
                        doc,
                        n,
                        node.pseudo.is_some(),
                        fixed,
                        &first_box,
                        &self.boxes,
                    )
                })
                .unwrap_or(viewport);
            let id = self.layout_absolute(target, cb, at, ph.align);
            let siblings = &mut self.boxes[ph.parent.index()].children;
            match siblings.iter().position(|&c| c == ph.id) {
                Some(pos) => siblings[pos] = id,
                None => siblings.push(id),
            }
        }
    }

    /// Size and place out-of-flow box `bx` in containing block `cb` (a
    /// padding box). Its static position is `area`'s start corner, or,
    /// with an `align` other than zero, that far into `area`'s free space
    /// (see [`crate::block::Placeholder::align`]). Returns its layout box,
    /// whose subtree is absolute.
    fn layout_absolute(
        &mut self,
        bx: BoxIdx,
        cb: Rect,
        area: Rect,
        align: (f32, f32),
    ) -> LayoutBoxId {
        let at = (area.x, area.y);
        let node = self.bt.get(bx);
        let style = node.style.clone();
        let padding = resolve_edges(&style.padding, cb.width);
        let border = border_edges(&style.border_width);
        let (sizing_w, sizing_h) = box_sizing_edges(&style, cb.width);
        let inset = |s: Size, basis: f32| resolve_size(s, basis);
        let margin = |s: Size| resolve_size(s, cb.width);

        let horizontal = Axis {
            start: inset(style.inset.left, cb.width),
            end: inset(style.inset.right, cb.width),
            margin_start: margin(style.margin.left),
            margin_end: margin(style.margin.right),
            edges: padding.left + padding.right + border.left + border.right,
            cb: cb.width,
            static_start: at.0 - cb.x,
        };
        let vertical = Axis {
            start: inset(style.inset.top, cb.height),
            end: inset(style.inset.bottom, cb.height),
            margin_start: margin(style.margin.top),
            margin_end: margin(style.margin.bottom),
            edges: padding.top + padding.bottom + border.top + border.bottom,
            cb: cb.height,
            static_start: at.1 - cb.y,
        };

        // Replaced boxes have a used size before any of this (§10.3.8).
        let replaced = match &node.kind {
            Kind::Image(image) | Kind::BlockImage(image) => Some(replaced_size(
                &style,
                image.intrinsic(),
                Some(cb.width),
                Some(cb.height),
            )),
            _ => None,
        };

        // Width: solve, clamp by min/max-width, and solve again if needed.
        let min_w = content_size(resolve_size(style.min_width, cb.width), sizing_w)
            .unwrap_or(0.0)
            .max(0.0);
        let max_w = content_size(resolve_max(style.max_width, Some(cb.width)), sizing_w);
        let specified_w = match replaced {
            Some((w, _)) => Some(w),
            None => content_size(resolve_size(style.width, cb.width), sizing_w).or_else(|| {
                let keyword = style.width_content?;
                let around = [
                    horizontal.start,
                    horizontal.end,
                    horizontal.margin_start,
                    horizontal.margin_end,
                ];
                let around: f32 = around.into_iter().flatten().sum();
                let room = (cb.width - around - horizontal.edges).max(0.0);
                let (min_c, max_c) = self.intrinsic_widths(bx);
                Some(crate::block::keyword_width(keyword, min_c, max_c, room))
            }),
        };
        let (min_c, max_c) = if specified_w.is_none() {
            self.intrinsic_widths(bx)
        } else {
            (0.0, 0.0)
        };
        let mut shrink_to_fit = |available: f32| min_c.max(available).min(max_c);
        let mut h = horizontal.solve_ltr(specified_w, &mut shrink_to_fit);
        if replaced.is_none() {
            let clamped = clamp_min_max(h.size, Some(min_w), max_w);
            if clamped != h.size {
                h = horizontal.solve_ltr(Some(clamped), &mut shrink_to_fit);
            }
        }
        let width = sanitize(h.size).max(0.0);

        // Height: definite when given, or stretched between both insets;
        // otherwise from the content, laid out at the used width.
        let specified_h = match replaced {
            Some((_, rh)) => Some(rh),
            None => content_size(
                crate::geometry::resolve_size_indefinite(style.height, Some(cb.height)),
                sizing_h,
            ),
        };
        let min_h = content_size(
            crate::geometry::resolve_size_indefinite(style.min_height, Some(cb.height)),
            sizing_h,
        )
        .unwrap_or(0.0)
        .max(0.0);
        let max_h = content_size(resolve_max(style.max_height, Some(cb.height)), sizing_h);
        let stretched = match (specified_h, vertical.start, vertical.end) {
            (None, Some(top), Some(bottom)) => {
                let m = |v: Option<f32>| v.unwrap_or(0.0);
                Some(
                    (cb.height
                        - top
                        - bottom
                        - m(vertical.margin_start)
                        - m(vertical.margin_end)
                        - vertical.edges)
                        .max(0.0),
                )
            }
            _ => None,
        };
        let block_height = match specified_h.or(stretched) {
            Some(hh) if replaced.is_none() => {
                BlockHeight::Definite(clamp_min_max(hh, Some(min_h), max_h))
            }
            Some(hh) => BlockHeight::Definite(hh),
            None => BlockHeight::Auto,
        };
        let out = self.layout_block_at(bx, width, block_height, cb.width, Some(cb.height));
        let height = out.height;
        let v = vertical.solve(Some(height), &mut |_| height);

        // Aligning the static position needs the box's outer size.
        let shift = |axis: &Axis, solved: &Solved, size: f32, room: f32, fraction: f32| {
            if fraction == 0.0 || axis.start.is_some() || axis.end.is_some() {
                return 0.0;
            }
            let outer = size + axis.edges + solved.margin_start + solved.margin_end;
            sanitize(fraction * (room - outer))
        };
        let shift_x = shift(&horizontal, &h, width, area.width, align.0);
        let shift_y = shift(&vertical, &v, height, area.height, align.1);

        let b = self.get_mut(out.id);
        b.margin = Edges {
            top: sanitize(v.margin_start),
            right: sanitize(h.margin_end),
            bottom: sanitize(v.margin_end),
            left: sanitize(h.margin_start),
        };
        b.content.x =
            sanitize(cb.x + h.start + h.margin_start + border.left + padding.left + shift_x);
        b.content.y =
            sanitize(cb.y + v.start + v.margin_start + border.top + padding.top + shift_y);
        b.content.width = width;
        // The subtree is still relative to this box; the box itself is
        // already absolute and never shifted (it is not `relative`).
        let content = b.content;
        let definite = !matches!(b.style.height, Size::Auto);
        let children = b.children.clone();
        for c in children {
            absolutize(
                &mut self.boxes,
                c,
                (content.x, content.y),
                content,
                definite,
            );
        }
        out.id
    }
}

impl Axis {
    /// Solve a horizontal axis: like [`Axis::solve`], with the LTR rule
    /// that an over-wide centred box overflows at the end.
    fn solve_ltr(&self, size: Option<f32>, fit: &mut dyn FnMut(f32) -> f32) -> Solved {
        let mut s = self.solve(size, fit);
        if let (Some(start), Some(end), None, None) =
            (self.start, self.end, self.margin_start, self.margin_end)
        {
            let free = self.cb - start - end - s.size - self.edges;
            if free < 0.0 {
                s.margin_start = 0.0;
                s.margin_end = free;
            }
        }
        s
    }
}

/// The padding box of the nearest ancestor of DOM node `node` (or `node`
/// itself, if `include_self`) with a layout box that is positioned or
/// transformed (only transformed, for a `fixed` box), if any.
fn containing_block(
    doc: &Document,
    node: NodeId,
    include_self: bool,
    fixed: bool,
    first_box: &HashMap<NodeId, LayoutBoxId>,
    boxes: &[LayoutBox],
) -> Option<Rect> {
    let own = include_self.then_some(node);
    own.into_iter().chain(doc.ancestors(node)).find_map(|a| {
        let b = &boxes[first_box.get(&a)?.index()];
        let contains = b.style.has_transform() || (!fixed && b.style.position.is_positioned());
        contains.then(|| b.padding_rect())
    })
}

#[cfg(test)]
mod tests {
    use crate::Rect;
    use crate::tests::Laid;

    fn laid(html: &str) -> Laid {
        Laid::with_viewport(html, 400.0, 300.0)
    }

    #[test]
    fn viewport_is_the_initial_containing_block() {
        let l = laid(
            "<body style='margin:10px'>\
             <div id=a style='position:absolute; right:0; bottom:0; width:30px; height:20px'></div>\
             <div id=f style='position:fixed; top:0; left:0; right:0; height:20px'></div>\
             <div id=c style='position:fixed; inset:0; margin:auto; width:100px; height:50px'></div>",
        );
        assert_eq!(
            l.bx("a").content,
            Rect::new(370.0, 280.0, 30.0, 20.0),
            "{}",
            l.dump()
        );
        assert_eq!(l.bx("f").content, Rect::new(0.0, 0.0, 400.0, 20.0));
        assert_eq!(l.bx("c").content, Rect::new(150.0, 125.0, 100.0, 50.0));
    }

    #[test]
    fn transformed_boxes_contain_absolute_and_fixed_descendants() {
        let l = laid(
            "<body style='margin:0'><div style='height:50px'></div>\
             <div style='transform:rotate(0deg); margin-left:20px; width:100px; height:100px'>\
             <div id=a style='position:absolute; left:5px; top:5px; width:10px; height:10px'></div>\
             <div id=f style='position:fixed; right:0; bottom:0; width:10px; height:10px'></div>\
             </div>",
        );
        assert_eq!(
            l.bx("a").content,
            Rect::new(25.0, 55.0, 10.0, 10.0),
            "{}",
            l.dump()
        );
        assert_eq!(l.bx("f").content, Rect::new(110.0, 140.0, 10.0, 10.0));
    }

    #[test]
    fn document_size_includes_absolute_but_not_fixed_boxes() {
        let l = laid(
            "<body style='margin:0'>\
             <div style='position:absolute; top:900px; left:600px; width:10px; height:10px'></div>\
             <div style='position:fixed; top:2000px; left:2000px; width:10px; height:10px'></div>",
        );
        assert_eq!(l.tree.document_height(), 910.0);
        assert_eq!(l.tree.document_width(), 610.0);
    }

    #[test]
    fn sr_only_pattern_is_a_one_pixel_box_out_of_flow() {
        let l = laid(
            "<body style='margin:0'><h2 id=h style='position:absolute; width:1px; height:1px; \
             padding:0; margin:-1px; overflow:hidden; border:0'>Navigation Menu</h2>\
             <p id=p style='margin:0'>after</p>",
        );
        let h = l.bx("h");
        assert_eq!((h.content.width, h.content.height), (1.0, 1.0));
        assert_eq!(l.bx("p").content.y, 0.0, "the heading takes no space");
    }

    #[test]
    fn sticky_is_positioned_but_not_shifted() {
        let l = laid(
            "<body style='margin:0'><div id=s style='position:sticky; top:50px; height:10px'>\
             <div id=a style='position:absolute; top:5px; left:5px; width:5px; height:5px'></div>\
             </div></body>",
        );
        assert_eq!(l.bx("s").content.y, 0.0);
        assert_eq!(
            l.bx("a").content,
            Rect::new(5.0, 5.0, 5.0, 5.0),
            "{}",
            l.dump()
        );
    }

    #[test]
    fn absolute_images_use_their_intrinsic_size() {
        let l = Laid::with_images(
            "<body style='margin:0'><div style='position:relative; height:100px'>\
             <img id=i style='position:absolute; right:10px; bottom:10px'>\
             <img id=j style='position:absolute; left:0; top:0; width:20px'></div>",
            400.0,
            &[("i", 40, 30), ("j", 40, 30)],
        );
        assert_eq!(
            l.bx("i").content,
            Rect::new(350.0, 60.0, 40.0, 30.0),
            "{}",
            l.dump()
        );
        assert_eq!(l.bx("j").content, Rect::new(0.0, 0.0, 20.0, 15.0));
    }

    #[test]
    fn relative_inline_shifts_its_fragments_and_text_once() {
        let l = laid(
            "<body style='margin:0'><p style='margin:0'>a <span id=s style='position:relative; \
             left:10px; top:5px'>b</span></p>",
        );
        let plain = laid("<body style='margin:0'><p style='margin:0'>a <span id=s>b</span></p>");
        let (moved, still) = (l.bx("s").content, plain.bx("s").content);
        assert_eq!((moved.x - still.x, moved.y - still.y), (10.0, 5.0));
        let (t, u) = (&l.texts("s")[0].1, &plain.texts("s")[0].1);
        assert_eq!(
            (t.x - u.x, t.y - u.y),
            (10.0, 5.0),
            "text moves with its span, once"
        );
    }

    #[test]
    fn out_of_flow_children_do_not_change_flow_or_intrinsic_sizes() {
        let l = laid(
            "<body style='margin:0'><div id=w style='display:inline-block'>\
             <div style='width:50px; height:10px'></div>\
             <div style='position:absolute; width:300px; height:10px'></div></div>\
             <div id=f style='display:flex; gap:10px'><div style='width:20px'></div>\
             <div style='position:absolute; width:100px'></div><div style='width:20px'></div></div>",
        );
        assert_eq!(l.bx("w").content.width, 50.0, "{}", l.dump());
        let f = l.bx("f");
        let kids: Vec<f32> = f.children.iter().map(|&c| l.tree[c].content.x).collect();
        assert_eq!(kids[..2], [0.0, 30.0], "no gap for the out-of-flow child");
    }
}
