//! Turning a [`LayoutTree`] into a flat list of things to draw.

use luma_layout::{BoxKind, LayoutBox, LayoutBoxId, LayoutTree, Rect, TextFragment};
use luma_style::{BorderStyle, Color, Edges};
use luma_text::{FontContext, FontId, ShapedRun};

/// One drawing operation, in document coordinates (CSS pixels, y down,
/// relative to the top-left of the document rather than the viewport).
#[derive(Debug, Clone, PartialEq)]
pub enum DisplayItem {
    /// A filled rectangle: a background, or the canvas.
    Rect {
        /// The area to fill.
        rect: Rect,
        /// The fill colour.
        color: Color,
    },
    /// The four borders of a box.
    Border {
        /// The border box: the outer edge of the borders.
        rect: Rect,
        /// Border width per side, in pixels.
        widths: Edges<f32>,
        /// Border colour per side.
        colors: Edges<Color>,
        /// Border style per side.
        styles: Edges<BorderStyle>,
    },
    /// A run of shaped glyphs.
    Text {
        /// Pen position of the first glyph: left edge, on the baseline.
        origin: (f32, f32),
        /// The glyphs, positioned relative to `origin`.
        run: ShapedRun,
        /// The face the run was shaped with.
        font: FontId,
        /// Font size in pixels.
        size: f32,
        /// Text colour.
        color: Color,
    },
    /// A straight line, used for text decorations.
    Line {
        /// Start point, on the line's centre.
        from: (f32, f32),
        /// End point, on the line's centre.
        to: (f32, f32),
        /// Line thickness in pixels.
        width: f32,
        /// Line colour.
        color: Color,
    },
}

/// Build the display list for `tree`, in painting order.
///
/// `fonts` must be the context the tree was laid out with; it supplies the
/// metrics that position text decorations.
///
/// The order follows [CSS 2.1 Appendix E][appe] for normal flow: the canvas
/// background first, then for each box in tree order its background, its
/// borders, its text, and then its children.
///
/// [appe]: https://www.w3.org/TR/CSS21/zindex.html
pub fn build_display_list(tree: &LayoutTree, fonts: &FontContext) -> Vec<DisplayItem> {
    let mut out = Vec::new();
    if tree.is_empty() {
        return out;
    }
    let root = tree.root();
    let canvas = canvas_background(tree);
    let viewport = tree.viewport();
    push_rect(
        &mut out,
        Rect::new(0.0, 0.0, viewport.width, tree.document_height()),
        canvas.color,
    );

    let mut builder = Builder {
        tree,
        fonts,
        out,
        skip_background: canvas.source,
    };
    builder.visit(root, &Decorations::default());
    builder.out
}

/// The colour that fills the whole canvas, and the box it was taken from
/// (which then does not paint its own background again).
struct Canvas {
    color: Color,
    source: Option<LayoutBoxId>,
}

/// CSS 2.1 §14.2: the root element's background covers the canvas. If it
/// is transparent, the `<body>` element's background is used instead.
///
/// The body is taken to be the root box's first block child that came
/// from an element; the HTML parser always puts `<body>` there, after the
/// `display: none` `<head>`.
fn canvas_background(tree: &LayoutTree) -> Canvas {
    let root_id = tree.root();
    let root = tree.get(root_id);
    if root.style.background_color.a != 0 {
        return Canvas {
            color: root.style.background_color,
            source: Some(root_id),
        };
    }
    let body = root.children.iter().copied().find(|&id| {
        let b = tree.get(id);
        b.node.is_some() && matches!(b.kind, BoxKind::Block)
    });
    match body {
        Some(id) if tree.get(id).style.background_color.a != 0 => Canvas {
            color: tree.get(id).style.background_color,
            source: Some(id),
        },
        _ => Canvas {
            color: Color::TRANSPARENT,
            source: None,
        },
    }
}

/// The text decorations in effect, with the colour of the box that
/// introduced each one.
///
/// `text-decoration-line` is not inherited, but a decorating box draws
/// its decorations across all the text inside it (CSS Text Decoration 3
/// §2.1), so the walk carries them down.
#[derive(Debug, Clone, Copy, Default)]
struct Decorations {
    underline: Option<Color>,
    overline: Option<Color>,
    line_through: Option<Color>,
}

impl Decorations {
    fn add(mut self, b: &LayoutBox) -> Self {
        let td = b.style.text_decoration;
        let color = b.style.color;
        if td.underline {
            self.underline = Some(color);
        }
        if td.overline {
            self.overline = Some(color);
        }
        if td.line_through {
            self.line_through = Some(color);
        }
        self
    }
}

struct Builder<'a> {
    tree: &'a LayoutTree,
    fonts: &'a FontContext,
    out: Vec<DisplayItem>,
    skip_background: Option<LayoutBoxId>,
}

impl Builder<'_> {
    fn visit(&mut self, id: LayoutBoxId, inherited: &Decorations) {
        let b = self.tree.get(id);
        let mut decorations = *inherited;
        match &b.kind {
            BoxKind::Block | BoxKind::Inline | BoxKind::InlineBlock if b.node.is_some() => {
                // Decorations are not propagated into atomic inlines.
                if matches!(b.kind, BoxKind::InlineBlock) {
                    decorations = Decorations::default();
                }
                decorations = decorations.add(b);
                if self.skip_background != Some(id) {
                    push_rect(&mut self.out, b.border_rect(), b.style.background_color);
                }
                self.push_border(b);
            }
            BoxKind::Text(t) => {
                self.push_text(b, t);
                self.push_decorations(b, t, &decorations);
            }
            BoxKind::ListMarker(t) => self.push_text(b, t),
            // Anonymous blocks, line boxes, and anything without an element
            // carry an inherited style but paint nothing of their own.
            _ => {}
        }
        for &child in &b.children {
            self.visit(child, &decorations);
        }
    }

    fn push_border(&mut self, b: &LayoutBox) {
        let widths = b.border;
        let styles = b.style.border_style;
        let visible = |w: f32, s: BorderStyle| {
            w > 0.0 && w.is_finite() && !matches!(s, BorderStyle::None | BorderStyle::Hidden)
        };
        let colors = b.style.border_color;
        let any = [
            (widths.top, styles.top, colors.top),
            (widths.right, styles.right, colors.right),
            (widths.bottom, styles.bottom, colors.bottom),
            (widths.left, styles.left, colors.left),
        ]
        .iter()
        .any(|&(w, s, c)| visible(w, s) && c.a != 0);
        if any {
            self.out.push(DisplayItem::Border {
                rect: b.border_rect(),
                widths,
                colors,
                styles,
            });
        }
    }

    fn push_text(&mut self, b: &LayoutBox, t: &TextFragment) {
        let color = b.style.color;
        if color.a == 0 || t.run.glyphs.is_empty() {
            return;
        }
        self.out.push(DisplayItem::Text {
            origin: (b.content.x, t.baseline),
            run: t.run.clone(),
            font: t.font,
            size: b.style.font_size,
            color,
        });
    }

    /// Decorations are positioned with the text's own font metrics, which
    /// is a simplification: the spec uses the decorating box's font.
    fn push_decorations(&mut self, b: &LayoutBox, t: &TextFragment, d: &Decorations) {
        if d.underline.is_none() && d.overline.is_none() && d.line_through.is_none() {
            return;
        }
        let m = self.fonts.metrics(t.font, b.style.font_size);
        let thickness = m.underline_thickness.max(1.0);
        let x0 = b.content.x;
        let x1 = x0 + t.run.advance;
        if x1 <= x0 {
            return;
        }
        let mut line = |y: f32, color: Option<Color>| {
            if let Some(color) = color
                && color.a != 0
            {
                self.out.push(DisplayItem::Line {
                    from: (x0, y),
                    to: (x1, y),
                    width: thickness,
                    color,
                });
            }
        };
        // `underline_offset` is the distance down to the line's top edge.
        line(
            t.baseline + m.underline_offset + thickness / 2.0,
            d.underline,
        );
        line(t.baseline - m.ascent + thickness / 2.0, d.overline);
        line(t.baseline - m.x_height / 2.0, d.line_through);
    }
}

fn push_rect(out: &mut Vec<DisplayItem>, rect: Rect, color: Color) {
    if color.a != 0 && !rect.is_empty() {
        out.push(DisplayItem::Rect { rect, color });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_style::{Viewport, style_document};

    const VIEWPORT: Viewport = Viewport {
        width: 200.0,
        height: 100.0,
    };

    fn list(html: &str) -> Vec<DisplayItem> {
        let fonts = FontContext::new();
        let doc = luma_html::parse(html);
        let styles = style_document(&doc, &[], VIEWPORT);
        let tree = luma_layout::layout(&doc, &styles, &fonts, VIEWPORT);
        build_display_list(&tree, &fonts)
    }

    fn rects(items: &[DisplayItem]) -> Vec<(Rect, Color)> {
        items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Rect { rect, color } => Some((*rect, *color)),
                _ => None,
            })
            .collect()
    }

    const RED: Color = Color::rgb(255, 0, 0);
    const BLUE: Color = Color::rgb(0, 0, 255);

    #[test]
    fn empty_page_paints_nothing() {
        assert!(list("").is_empty());
    }

    #[test]
    fn root_background_fills_the_canvas() {
        let items = list("<html style='background:red'><body style='margin:0'>");
        assert_eq!(
            rects(&items),
            vec![(Rect::new(0.0, 0.0, 200.0, 100.0), RED)]
        );
    }

    #[test]
    fn body_background_propagates_when_root_is_transparent() {
        let items = list("<body style='background:blue; margin:10px; height:20px'>");
        // Only the canvas: the body does not paint its own background again.
        assert_eq!(
            rects(&items),
            vec![(Rect::new(0.0, 0.0, 200.0, 100.0), BLUE)]
        );
    }

    #[test]
    fn body_paints_its_own_background_when_root_has_one() {
        let items = list(
            "<html style='background:red'><body style='background:blue; margin:10px; height:20px'>",
        );
        assert_eq!(
            rects(&items),
            vec![
                (Rect::new(0.0, 0.0, 200.0, 100.0), RED),
                (Rect::new(10.0, 10.0, 180.0, 20.0), BLUE),
            ]
        );
    }

    #[test]
    fn background_covers_the_border_box_in_tree_order() {
        let items = list(
            "<body style='margin:0'>\
             <div style='background:red; padding:5px; border:2px solid; height:10px'>\
             <div style='background:blue; height:4px'></div></div>",
        );
        assert_eq!(
            rects(&items),
            vec![
                (Rect::new(0.0, 0.0, 200.0, 24.0), RED),
                (Rect::new(7.0, 7.0, 186.0, 4.0), BLUE),
            ]
        );
        // The border comes after the background it surrounds and before
        // the child.
        let kinds: Vec<_> = items
            .iter()
            .map(|i| match i {
                DisplayItem::Rect { .. } => "rect",
                DisplayItem::Border { .. } => "border",
                DisplayItem::Text { .. } => "text",
                DisplayItem::Line { .. } => "line",
            })
            .collect();
        assert_eq!(kinds, ["rect", "border", "rect"]);
    }

    #[test]
    fn invisible_borders_are_skipped() {
        let items = list(
            "<div style='border:3px none red'></div>\
             <div style='border:0 solid red'></div>\
             <div style='border:3px solid transparent'></div>",
        );
        assert!(
            !items
                .iter()
                .any(|i| matches!(i, DisplayItem::Border { .. }))
        );
    }

    #[test]
    fn text_is_drawn_at_its_baseline() {
        let fonts = FontContext::new();
        let doc = luma_html::parse("<body style='margin:0; color:red'>hi");
        let styles = style_document(&doc, &[], VIEWPORT);
        let tree = luma_layout::layout(&doc, &styles, &fonts, VIEWPORT);
        let items = build_display_list(&tree, &fonts);
        let (_, text_box) = tree
            .iter()
            .find(|(_, b)| matches!(b.kind, BoxKind::Text(_)))
            .unwrap();
        let frag = text_box.text().unwrap();
        let texts: Vec<_> = items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Text {
                    origin,
                    color,
                    size,
                    ..
                } => Some((*origin, *color, *size)),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec![((0.0, frag.baseline), RED, 16.0)]);
    }

    #[test]
    fn decorations_propagate_to_descendant_text() {
        let items = list(
            "<body style='margin:0'><p style='text-decoration:underline; color:red'>\
             a <span style='color:blue'>b</span></p>",
        );
        let lines: Vec<_> = items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Line { color, .. } => Some(*color),
                _ => None,
            })
            .collect();
        // Both text runs are underlined in the paragraph's colour.
        assert_eq!(lines, vec![RED, RED]);
    }

    #[test]
    fn underline_sits_below_and_line_through_above_the_baseline() {
        let items = list("<body style='margin:0'><u>a</u><s>b</s>");
        let mut baseline = None;
        let mut ys = Vec::new();
        for i in &items {
            match i {
                DisplayItem::Text { origin, .. } => baseline = Some(origin.1),
                DisplayItem::Line { from, to, .. } => {
                    assert_eq!(from.1, to.1);
                    assert!(to.0 > from.0);
                    ys.push(from.1 - baseline.unwrap());
                }
                _ => {}
            }
        }
        assert_eq!(ys.len(), 2);
        assert!(ys[0] > 0.0, "underline below baseline: {ys:?}");
        assert!(ys[1] < 0.0, "line-through above baseline: {ys:?}");
    }

    #[test]
    fn decorations_do_not_enter_inline_blocks() {
        let items = list("<u>a<span style='display:inline-block'>b</span></u>");
        let lines = items
            .iter()
            .filter(|i| matches!(i, DisplayItem::Line { .. }))
            .count();
        assert_eq!(lines, 1);
    }

    #[test]
    fn list_markers_are_text() {
        let items = list("<ul><li>x</ul>");
        let texts = items
            .iter()
            .filter(|i| matches!(i, DisplayItem::Text { .. }))
            .count();
        assert_eq!(texts, 2);
    }
}
