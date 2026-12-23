//! Intrinsic widths: the min-content and max-content widths of a box
//! ([CSS Sizing 3 §4][sizing]), used for shrink-to-fit sizing of
//! inline-blocks ([CSS 2.1 §10.3.9][stf]).
//!
//! [sizing]: https://www.w3.org/TR/css-sizing-3/#intrinsic-sizes
//! [stf]: https://www.w3.org/TR/CSS21/visudet.html#inlineblock-width
//!
//! Max-content is the width with no soft wraps at all (the longest line
//! between forced breaks); min-content is the width of the widest
//! unbreakable chunk. Percentages have nothing definite to resolve against
//! here and count as zero.

use luma_style::{FlexWrap, LengthPct, MaxSize, Size};

use crate::block::Ctx;
use crate::box_tree::{BoxIdx, Kind};
use crate::geometry::{box_sizing_edges, clamp_min_max, content_size, sanitize};
use crate::inline::{ItemKind, flatten, inline_edges};

fn px_only(s: Size) -> Option<f32> {
    match s {
        Size::Length(LengthPct::Px(px)) => Some(sanitize(px).max(0.0)),
        _ => None,
    }
}

fn px_only_max(s: MaxSize) -> Option<f32> {
    match s {
        MaxSize::Length(LengthPct::Px(px)) => Some(sanitize(px).max(0.0)),
        _ => None,
    }
}

impl Ctx<'_> {
    /// Tell the replaced items of flex or grid container `bx` what their
    /// percentage heights are of: the container's content height, when it
    /// is definite (`height`, or else a pixel `height` in its style).
    /// Their widths then follow through their aspect ratios, in intrinsic
    /// sizing too.
    pub(crate) fn note_percent_heights(&mut self, bx: BoxIdx, height: Option<f32>) {
        let bt = self.bt;
        let style = &bt.get(bx).style;
        let height = height.or_else(|| {
            let (_, v) = box_sizing_edges(style, 0.0);
            content_size(px_only(style.height), v)
        });
        let Some(height) = height else {
            return;
        };
        for &c in &bt.get(bx).children {
            let child = bt.get(c);
            if matches!(child.kind, Kind::Image(_) | Kind::BlockImage(_))
                && matches!(child.style.height, Size::Length(l) if l.has_percent())
                && self.percent_heights.insert(c, height) != Some(height)
            {
                self.intrinsic[c] = None;
            }
        }
    }

    /// `(min-content, max-content)` widths of the content box of `bx`,
    /// memoised.
    pub(crate) fn intrinsic_widths(&mut self, bx: BoxIdx) -> (f32, f32) {
        if let Some(v) = self.intrinsic[bx] {
            return v;
        }
        let bt = self.bt;
        let style = bt.get(bx).style.clone();
        // A replaced image's contribution is its used size with nothing to
        // resolve percentages against; min/max are already applied.
        if let Kind::Image(image) | Kind::BlockImage(image) = &bt.get(bx).kind {
            let intrinsic = image.intrinsic();
            let basis = self.percent_heights.get(&bx).copied();
            let w = crate::replaced::replaced_size(&style, intrinsic, None, basis).0;
            // CSS Sizing 3 §5.2.2: a replaced element whose width or
            // max-width is a percentage can be compressed to nothing (or
            // its pixel min-width) when measuring min-content.
            let compressible = matches!(style.width, Size::Length(l) if l.has_percent())
                || matches!(style.max_width, MaxSize::Length(l) if l.has_percent());
            let min = if compressible {
                px_only(style.min_width).unwrap_or(0.0).min(w)
            } else {
                w
            };
            self.intrinsic[bx] = Some((min, w));
            return (min, w);
        }
        // Percentage padding counts as zero here.
        let (sizing, _) = box_sizing_edges(&style, 0.0);
        let (min, max) = match content_size(px_only(style.width), sizing) {
            Some(w) => (w, w),
            None => self.content_widths(bx),
        };
        let min_w = content_size(px_only(style.min_width), sizing);
        let max_w = content_size(px_only_max(style.max_width), sizing);
        let v = (
            sanitize(clamp_min_max(min, min_w, max_w)),
            sanitize(clamp_min_max(max, min_w, max_w)),
        );
        self.intrinsic[bx] = Some(v);
        v
    }

    /// `(min-content, max-content)` widths of what is inside `bx`,
    /// ignoring its own `width`, `min-width`, and `max-width`: the
    /// "content size" of CSS Flexbox 1 §4.5 and §9.2. An image's content is
    /// its natural width (or its default-sized width without one).
    pub(crate) fn content_widths(&mut self, bx: BoxIdx) -> (f32, f32) {
        let bt = self.bt;
        let node = bt.get(bx);
        if let Kind::Image(image) | Kind::BlockImage(image) = &node.kind {
            let intrinsic = image.intrinsic();
            // A definite height gives a width through the aspect ratio.
            let basis = self.percent_heights.get(&bx).copied();
            let definite_height = match node.style.height {
                Size::Length(LengthPct::Px(_)) => true,
                Size::Length(_) => basis.is_some(),
                Size::Auto => false,
            };
            if definite_height && intrinsic.ratio.is_some_and(|r| r.is_finite() && r > 0.0) {
                let s = luma_style::ComputedStyle {
                    height: node.style.height,
                    ..luma_style::ComputedStyle::initial()
                };
                let w = crate::replaced::replaced_size(&s, intrinsic, None, basis).0;
                return (w, w);
            }
            let w = intrinsic
                .width
                .map(|w| sanitize(w).max(0.0))
                .unwrap_or_else(|| {
                    crate::replaced::replaced_size(
                        &luma_style::ComputedStyle::initial(),
                        intrinsic,
                        None,
                        None,
                    )
                    .0
                });
            return (w, w);
        }
        if node.kind.is_flex() {
            self.note_percent_heights(bx, None);
            return self.flex_intrinsic(bx);
        }
        if node.kind.is_grid() {
            self.note_percent_heights(bx, None);
            return self.grid_intrinsic(bx);
        }
        if node.kind.is_placeholder() {
            return (0.0, 0.0);
        }
        if let Kind::TableWrapper { .. } = node.kind {
            let Some(table) = crate::table::table_of(self, bx) else {
                return (0.0, 0.0);
            };
            let (mut min, mut max) = self.table_intrinsic(table);
            for &c in &node.children {
                if bt.get(c).kind == Kind::TableCaption {
                    let (cmin, _) = self.intrinsic_widths(c);
                    let extra = self.horizontal_edges_px(c);
                    min = min.max(cmin + extra);
                    max = max.max(min);
                }
            }
            return (min, max);
        }
        if node.kind == Kind::Table {
            return self.table_intrinsic(bx);
        }
        if bt.has_inline_content(bx) {
            return self.inline_intrinsic(bx);
        }
        let mut min = 0.0f32;
        let mut max = 0.0f32;
        for &child in &node.children {
            if bt.get(child).kind.is_placeholder() {
                continue;
            }
            let (cmin, cmax) = self.intrinsic_widths(child);
            let extra = self.horizontal_edges_px(child);
            min = min.max(cmin + extra);
            max = max.max(cmax + extra);
        }
        (min, max)
    }

    /// Fixed horizontal margins, borders, and padding of `bx`; `auto` and
    /// percentages are zero.
    pub(crate) fn horizontal_edges_px(&self, bx: BoxIdx) -> f32 {
        let (p, b, ml, mr) = inline_edges(&self.bt.get(bx).style, None);
        p.left + p.right + b.left + b.right + ml + mr
    }

    /// CSS Flexbox 1 §9.9.1, simplified: a row's max-content width is the
    /// sum of its items' max-content contributions plus the gaps between
    /// them; its min-content width is the largest item's min-content
    /// contribution if it wraps and the sum if it doesn't. A column's are
    /// those of its widest item.
    fn flex_intrinsic(&mut self, bx: BoxIdx) -> (f32, f32) {
        let style = self.bt.get(bx).style.clone();
        let children: Vec<BoxIdx> = self
            .bt
            .get(bx)
            .children
            .iter()
            .copied()
            .filter(|&c| !self.bt.get(c).kind.is_placeholder())
            .collect();
        let mut sum = (0.0f32, 0.0f32);
        let mut largest = (0.0f32, 0.0f32);
        for &child in &children {
            let (cmin, cmax) = self.intrinsic_widths(child);
            let extra = self.horizontal_edges_px(child);
            sum = (sum.0 + cmin + extra, sum.1 + cmax + extra);
            largest = (largest.0.max(cmin + extra), largest.1.max(cmax + extra));
        }
        if !style.flex_direction.is_row() {
            return largest;
        }
        // Percentages of the size being computed count as zero.
        let gap = sanitize(style.column_gap.resolve(0.0)).max(0.0);
        let gaps = gap * children.len().saturating_sub(1) as f32;
        let min = if style.flex_wrap == FlexWrap::Nowrap {
            sum.0 + gaps
        } else {
            largest.0
        };
        (sanitize(min), sanitize(sum.1 + gaps))
    }

    fn inline_intrinsic(&mut self, bx: BoxIdx) -> (f32, f32) {
        let items = flatten(self, bx, None);
        let mut min = 0.0f32;
        let mut max = 0.0f32;
        // Running sums for the current unbreakable chunk and the current
        // line, each with the width of its trailing collapsible spaces
        // (which vanish at a break and so don't count).
        let mut chunk = self.bt.get(bx).style.text_indent.resolve(0.0);
        let mut chunk_trailing = 0.0f32;
        let mut line = chunk;
        let mut line_trailing = 0.0f32;
        for item in &items {
            if matches!(item.kind, ItemKind::Break) {
                min = min.max(chunk - chunk_trailing);
                max = max.max(line - line_trailing);
                chunk = 0.0;
                chunk_trailing = 0.0;
                line = 0.0;
                line_trailing = 0.0;
                continue;
            }
            if item.break_before {
                min = min.max(chunk - chunk_trailing);
                chunk = 0.0;
                chunk_trailing = 0.0;
            }
            let (wmin, wmax) = match item.kind {
                ItemKind::Atom(b) | ItemKind::Float(b) => {
                    let (a, z) = self.intrinsic_widths(b);
                    let extra = self.horizontal_edges_px(b);
                    (a + extra, z + extra)
                }
                _ => (item.width, item.width),
            };
            let collapsible = matches!(
                item.kind,
                ItemKind::Text {
                    collapsible: true,
                    ..
                }
            );
            if collapsible {
                chunk_trailing += wmin;
                line_trailing += wmax;
            } else if !matches!(item.kind, ItemKind::Open(_) | ItemKind::Close(_)) {
                chunk_trailing = 0.0;
                line_trailing = 0.0;
            }
            chunk += wmin;
            line += wmax;
        }
        min = min.max(chunk - chunk_trailing);
        max = max.max(line - line_trailing);
        (min.max(0.0), max.max(0.0))
    }
}
