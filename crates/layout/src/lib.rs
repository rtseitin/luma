//! Layout for Luma: from a styled DOM to boxes with absolute rectangles.
//!
//! [`layout`] takes a [`Document`], its [`StyleMap`], and a [`FontContext`]
//! and produces a [`LayoutTree`]: an arena of [`LayoutBox`]es, each with a
//! content rectangle in CSS pixels plus resolved padding, border, and
//! margin widths. Paint reads the tree in order; nothing here touches the
//! DOM or the styles.
//!
//! The implementation follows the normal-flow parts of [CSS 2.1][css21]:
//!
//! 1. **Box generation** ([§9.2][boxgen]): elements become block, inline,
//!    or inline-block boxes by `display`; mixed block and inline children
//!    get anonymous block wrappers; whitespace is collapsed per
//!    `white-space` ([CSS Text 3 §4][ws]).
//! 2. **Block layout** ([§10.3.3][width], [§10.6.3][height]): the width
//!    constraint equation with `auto` margins and widths, `min`/`max`
//!    clamping ([§10.4][minmax]), and vertical margin collapsing between
//!    siblings and through parents' edges ([§8.3.1][collapse]).
//! 3. **Inline layout** ([§9.4.2][ifc], [§10.8][lineheight]): text is
//!    shaped with the selected font, broken greedily into line boxes at
//!    collapsible spaces and forced breaks, aligned on a shared baseline,
//!    and shifted per `text-align`. Inline boxes that span lines produce
//!    one fragment per line. Inline-blocks are sized shrink-to-fit
//!    ([§10.3.9][stf]) and aligned by their last line's baseline.
//! 4. **Flex layout** ([CSS Flexbox 1 §9][flex]): `flex` and `inline-flex`
//!    containers resolve their items' flexible lengths, wrap them into
//!    lines, and align them along both axes with `justify-content`,
//!    `align-items`/`align-self`, `align-content`, `auto` margins, and
//!    gaps. See the `flex` module for the steps and their simplifications.
//! 5. **Grid layout** ([CSS Grid 1][grid]): `grid` and `inline-grid`
//!    containers expand their track lists, place items (explicit lines,
//!    areas, auto-placement), size tracks, and align items in their areas.
//!    See the `grid` module.
//! 6. **Floats** ([§9.5][floats]): floated boxes are placed in their
//!    block formatting context, line boxes beside them shortened, and
//!    `clear` adds clearance. See the `floats` module.
//! 7. **Table layout** ([§17][tables]): anonymous table objects complete
//!    the structure, cells are placed on a grid, columns are sized by the
//!    automatic or fixed algorithm, and rows by their cells; both border
//!    models are supported. See the `table` and `table_boxes` modules.
//! 8. **Positioning** ([§9.3][pos], [§10.3.7][abs], [CSS Position 3][pos3]):
//!    `relative` boxes are shifted after layout; `absolute` and `fixed`
//!    boxes are laid out last, against the padding box of their nearest
//!    positioned ancestor or the viewport, from their static position
//!    where an inset is `auto`. See the `positioned` module.
//!
//! [css21]: https://www.w3.org/TR/CSS21/
//! [boxgen]: https://www.w3.org/TR/CSS21/visuren.html#box-gen
//! [ws]: https://www.w3.org/TR/css-text-3/#white-space-processing
//! [width]: https://www.w3.org/TR/CSS21/visudet.html#blockwidth
//! [height]: https://www.w3.org/TR/CSS21/visudet.html#normal-block
//! [minmax]: https://www.w3.org/TR/CSS21/visudet.html#min-max-widths
//! [collapse]: https://www.w3.org/TR/CSS21/box.html#collapsing-margins
//! [ifc]: https://www.w3.org/TR/CSS21/visuren.html#inline-formatting
//! [lineheight]: https://www.w3.org/TR/CSS21/visudet.html#line-height
//! [stf]: https://www.w3.org/TR/CSS21/visudet.html#inlineblock-width
//! [flex]: https://www.w3.org/TR/css-flexbox-1/#layout-algorithm
//! [grid]: https://www.w3.org/TR/css-grid-1/
//! [pos]: https://www.w3.org/TR/CSS21/visuren.html#choose-position
//! [abs]: https://www.w3.org/TR/CSS21/visudet.html#abs-non-replaced-width
//! [pos3]: https://www.w3.org/TR/css-position-3/
//! [floats]: https://www.w3.org/TR/CSS21/visuren.html#floats
//! [tables]: https://www.w3.org/TR/CSS21/tables.html
//!
//! # Simplifications
//!
//! - Tables: see the `table` module for what is simplified.
//! - Floats ([§9.5][floats]): a float met in the middle of a line goes
//!   below that line even when it would fit on it, and a formatting
//!   context root beside floats takes the free width at its top edge.
//! - Scroll containers (`overflow` other than `visible` and `clip`)
//!   establish a block formatting context and have a zero automatic
//!   minimum size as flex items; nothing scrolls inside them, and clipped
//!   overflow doesn't extend the document. `<body>`'s overflow belongs to
//!   the viewport when the root's is `visible`. `text-overflow: ellipsis`
//!   shortens overflowing lines of a clipping block at a glyph boundary.
//! - `sticky` boxes are positioned (a containing block, a stacking
//!   context) but never stick: that needs scrolling. An inline containing
//!   block uses its first fragment's padding box. The static position of
//!   an out-of-flow flex child is the container's content-box start
//!   corner. `fixed` boxes are placed in the unscrolled viewport; paint
//!   keeps them there.
//! - Left-to-right, horizontal writing mode only; `text-align: start` is
//!   `left` and `end` is `right`.
//! - `vertical-align` supports every keyword and lengths, measured
//!   against the parent inline box's font; `top` and `bottom` align atoms
//!   (inline-blocks, images) with the line box's edges, the tallest first,
//!   but act like `text-top`/`text-bottom` on inline boxes. Inline boxes'
//!   vertical margins are ignored and their padding and borders don't
//!   affect line height, as the spec says.
//! - `text-transform` applies per text node (each starts a word for
//!   `capitalize`); `letter-spacing` and `word-spacing` widen glyph
//!   advances; `word-break: break-all` breaks between any letters and
//!   `overflow-wrap: anywhere | break-word` only inside words wider than
//!   the line (and not in min-content sizing).
//! - An inline box containing a block-level box is laid out as a block
//!   instead of being split around it.
//! - Line breaking happens only at collapsible spaces, after `pre-wrap`
//!   spaces, around inline-blocks, and at forced breaks: no hyphenation,
//!   no `word-break`, no break opportunities inside CJK text.
//! - Images are the only replaced elements with content: an `<img>` with
//!   a decoded image is sized from its intrinsic dimensions (§10.3.2,
//!   §10.6.2, and the §10.4 min/max table) and sits on the baseline by its
//!   bottom margin edge. Form controls have no intrinsic size and lay out
//!   as empty inline-blocks.
//! - Documents nested deeper than 256 boxes are flattened at that depth.
//!
//! Every input, however malformed, produces a tree: lengths are clamped to
//! a finite range and no box ever has a negative size.

mod block;
mod box_tree;
mod controls;
mod flex;
mod floats;
mod geometry;
mod grid;
mod inline;
mod intrinsic;
mod positioned;
mod replaced;
mod table;
mod table_boxes;
mod tree;

use std::collections::HashMap;
use std::sync::Arc;

use luma_dom::{Document, NodeId};
use luma_image::ImageData;
use luma_style::{StyleMap, Viewport};
use luma_text::FontContext;

pub use controls::{Control, control_kind, selected_option};
pub use geometry::Rect;
pub use tree::{BoxKind, LayoutBox, LayoutBoxId, LayoutTree, TextFragment, transformed_bounds};

/// Decoded images for `<img>` and outermost `<svg>` elements, by element.
/// An `<img>` missing from the map is treated as broken and shows its
/// `alt` text; an `<svg>` missing from it generates nothing.
pub type ImageMap = HashMap<NodeId, Arc<ImageData>>;

use crate::block::Ctx;
use crate::box_tree::BoxTree;
use crate::geometry::sanitize;

/// At most this many restyles follow the first one when container query
/// results change the containers' sizes.
pub const MAX_CONTAINER_PASSES: usize = 3;

/// The content-box sizes of the query containers in `tree` (elements
/// whose style has a `container-type`), for
/// [`luma_style::style_document_with`].
pub fn container_sizes(tree: &LayoutTree) -> luma_style::ContainerSizes {
    let mut sizes = luma_style::ContainerSizes::new();
    for (_, b) in tree.iter() {
        if let Some(node) = b.node
            && b.pseudo.is_none()
            && b.text().is_none()
            && b.style.container_type != luma_style::ContainerType::Normal
            && sizes.get(node).is_none()
        {
            // Queries can't ask for the height unless the container has size
            // containment, so a change in it is no reason to restyle.
            let measures_height = b.style.container_type == luma_style::ContainerType::Size;
            let height = if measures_height {
                b.content.height
            } else {
                0.0
            };
            sizes.insert(node, (b.content.width, height));
        }
    }
    sizes
}

/// Style and lay out `doc` at the moment of `timeline`, resolving
/// container queries: when the document has query containers, measure
/// them, restyle with their sizes, and lay out again, until the sizes
/// stop changing or after [`MAX_CONTAINER_PASSES`] restyles.
#[allow(clippy::too_many_arguments)]
pub fn style_and_layout(
    doc: &Document,
    sheets: &[luma_css::Stylesheet],
    env: &luma_style::MediaEnvironment,
    timeline: &mut luma_style::Timeline,
    fonts: &FontContext,
    images: &ImageMap,
) -> (StyleMap, LayoutTree) {
    let mut sizes = luma_style::ContainerSizes::new();
    let mut cache = luma_style::StyleCache::default();
    style_and_layout_from(
        doc, sheets, env, timeline, fonts, images, &mut sizes, &mut cache,
    )
}

/// [`style_and_layout`] starting from the container sizes of a previous
/// layout of the same document, which are updated. When they still hold
/// (the usual case when restyling for hover or animation), one style and
/// layout pass is enough.
#[allow(clippy::too_many_arguments)]
pub fn style_and_layout_from(
    doc: &Document,
    sheets: &[luma_css::Stylesheet],
    env: &luma_style::MediaEnvironment,
    timeline: &mut luma_style::Timeline,
    fonts: &FontContext,
    images: &ImageMap,
    sizes: &mut luma_style::ContainerSizes,
    cache: &mut luma_style::StyleCache,
) -> (StyleMap, LayoutTree) {
    thread_local! {
        /// The ratios last measured, tried first: they rarely change.
        static KNOWN: std::cell::RefCell<std::sync::Arc<luma_style::FontRatios>> =
            std::cell::RefCell::default();
    }
    let start = timeline.clone();
    let known = KNOWN.with_borrow(std::sync::Arc::clone);
    let styles = luma_style::with_font_ratios(known.clone(), || {
        luma_style::style_document_cached(doc, sheets, env, timeline, sizes, cache)
    });
    if !styles.uses_font_units() {
        return layout_styled(
            doc, sheets, env, timeline, fonts, images, sizes, cache, styles, start,
        );
    }
    // `ex` and `ch` need the metrics of the fonts in use: measure them,
    // then style again with them.
    let mut ratios = luma_style::FontRatios::new();
    for family in styles.font_families() {
        let font = fonts.select(&family, 400, luma_style::FontStyle::Normal);
        let size = 100.0;
        let x_height = fonts.metrics(font, size).x_height / size;
        let zero = fonts.shape(font, size, "0").advance / size;
        let ok = |v: f32| v.is_finite() && v > 0.0;
        ratios.insert(
            luma_style::font_ratio_key(&family),
            (
                if ok(x_height) { x_height } else { 0.5 },
                if ok(zero) { zero } else { 0.5 },
            ),
        );
    }
    if ratios.iter().all(|(k, v)| known.get(k) == Some(v)) {
        return luma_style::with_font_ratios(known, || {
            layout_styled(
                doc, sheets, env, timeline, fonts, images, sizes, cache, styles, start,
            )
        });
    }
    let ratios = std::sync::Arc::new(ratios);
    KNOWN.set(ratios.clone());
    luma_style::with_font_ratios(ratios, || {
        *timeline = start.clone();
        let styles = luma_style::style_document_cached(doc, sheets, env, timeline, sizes, cache);
        layout_styled(
            doc, sheets, env, timeline, fonts, images, sizes, cache, styles, start,
        )
    })
}

/// [`style_and_layout_from`] once the first styles are known: lay out,
/// and restyle for container queries as needed.
#[allow(clippy::too_many_arguments)]
fn layout_styled(
    doc: &Document,
    sheets: &[luma_css::Stylesheet],
    env: &luma_style::MediaEnvironment,
    timeline: &mut luma_style::Timeline,
    fonts: &FontContext,
    images: &ImageMap,
    sizes: &mut luma_style::ContainerSizes,
    cache: &mut luma_style::StyleCache,
    mut styles: StyleMap,
    start: luma_style::Timeline,
) -> (StyleMap, LayoutTree) {
    let mut tree = layout_with_images(doc, &styles, fonts, images, env.viewport);
    for _ in 0..MAX_CONTAINER_PASSES {
        if !styles.has_containers() {
            break;
        }
        let next = container_sizes(&tree);
        if next == *sizes {
            break;
        }
        *sizes = next;
        // Each pass styles the same moment from the same history.
        *timeline = start.clone();
        styles = luma_style::style_document_cached(doc, sheets, env, timeline, sizes, cache);
        tree = layout_with_images(doc, &styles, fonts, images, env.viewport);
    }
    (styles, tree)
}

/// Lay out `doc` for a viewport of the given size.
///
/// `styles` must come from [`luma_style::style_document`] for the same
/// document. The root box's containing block is the viewport; its height
/// follows its content, and [`LayoutTree::document_height`] reports the
/// larger of the content and viewport heights.
///
/// Every `<img>` is treated as broken; use [`layout_with_images`] to supply
/// decoded images.
pub fn layout(
    doc: &Document,
    styles: &StyleMap,
    fonts: &FontContext,
    viewport: Viewport,
) -> LayoutTree {
    layout_with_images(doc, styles, fonts, &ImageMap::new(), viewport)
}

/// Like [`layout`], with decoded images for `<img>` elements. Those in
/// `images` become [`BoxKind::Image`] boxes sized per CSS 2.1 §10.3.2 and
/// §10.6.2; the rest show their `alt` text.
pub fn layout_with_images(
    doc: &Document,
    styles: &StyleMap,
    fonts: &FontContext,
    images: &ImageMap,
    viewport: Viewport,
) -> LayoutTree {
    let vw = sanitize(viewport.width).max(0.0);
    let vh = sanitize(viewport.height).max(0.0);
    let viewport = Viewport {
        width: vw,
        height: vh,
    };

    let bt = BoxTree::build(doc, styles, images);
    // Vertical scrolling is always allowed: a page that starts out with
    // `overflow: hidden` usually expects script to lift it.
    let viewport_clips_x = bt.viewport_overflow.0.clips();
    let mut ctx = Ctx::new(&bt, fonts);
    let out = ctx.layout_block(bt.root, vw, Some(vh), true);
    {
        let root = ctx.get_mut(out.id);
        root.content.y = sanitize(out.top.collapsed() + root.border.top + root.padding.top);
    }
    let icb = Rect::new(0.0, 0.0, vw, vh);
    positioned::absolutize(&mut ctx.boxes, out.id, (0.0, 0.0), icb, true);
    ctx.layout_positioned(doc, icb);

    let mut tree = LayoutTree {
        boxes: ctx.boxes,
        root: out.id,
        viewport,
        document_height: vh,
        document_width: vw,
    };
    // Everything reachable counts, except fixed boxes, which stay in the
    // viewport however far the page scrolls (unless a transformed ancestor
    // holds them), and what boxes that clip their overflow hide, on each
    // axis they clip.
    struct Walk {
        id: LayoutBoxId,
        /// The combined transform of the box's transformed ancestors.
        transform: Option<luma_style::Affine>,
        /// How far right and down content can reach before an ancestor
        /// clips it.
        max_right: f32,
        max_bottom: f32,
    }
    let mut content_bottom = 0.0f32;
    let mut content_right = 0.0f32;
    // The right and bottom edges of `r` once transformed.
    let reach = |r: Rect, m: Option<&luma_style::Affine>| -> (f32, f32) {
        let Some(m) = m else {
            return (r.right(), r.bottom());
        };
        [
            (r.x, r.y),
            (r.right(), r.y),
            (r.x, r.bottom()),
            (r.right(), r.bottom()),
        ]
        .into_iter()
        .map(|p| m.apply(p))
        .fold(
            (f32::NEG_INFINITY, f32::NEG_INFINITY),
            |(x, y), (px, py)| (x.max(px), y.max(py)),
        )
    };
    let mut stack = vec![Walk {
        id: tree.root,
        transform: None,
        max_right: f32::INFINITY,
        max_bottom: f32::INFINITY,
    }];
    while let Some(w) = stack.pop() {
        let b = tree.get(w.id);
        let element = b.node.is_some() && b.text().is_none();
        if element && w.transform.is_none() && b.style.position == luma_style::Position::Fixed {
            continue;
        }
        let border = b.border_rect();
        let own = element
            .then(|| {
                b.style
                    .transform_matrix((border.x, border.y, border.width, border.height))
            })
            .flatten();
        let transform = match (w.transform, own) {
            (Some(outer), Some(own)) => Some(outer.then_apply(&own)),
            (outer, own) => outer.or(own),
        };
        // Border boxes for the right edge, not margin boxes: a block wider
        // than its container gets a negative used right margin, which
        // would hide exactly the overflow that needs to be reachable.
        let (right, border_bottom) = reach(border, transform.as_ref());
        let bottom = reach(b.margin_rect(), transform.as_ref()).1;
        content_bottom = content_bottom.max(bottom.min(w.max_bottom));
        content_right = content_right.max(right.min(w.max_right));
        let (mut max_right, mut max_bottom) = (w.max_right, w.max_bottom);
        if element {
            if b.style.overflow_x.clips() {
                max_right = max_right.min(right);
            }
            if b.style.overflow_y.clips() {
                max_bottom = max_bottom.min(border_bottom);
            }
        }
        // Nothing inside can reach further than what is already counted.
        if max_right <= content_right && max_bottom <= content_bottom {
            continue;
        }
        stack.extend(b.children.iter().map(|&c| Walk {
            id: c,
            transform,
            max_right,
            max_bottom,
        }));
    }
    tree.document_height = sanitize(content_bottom.max(vh));
    tree.document_width = if viewport_clips_x {
        vw
    } else {
        sanitize(content_right.max(vw))
    };
    tree
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_dom::NodeId;
    use luma_style::{FontStyle, style_document};

    /// A laid-out document with lookup helpers.
    pub(crate) struct Laid {
        pub(crate) doc: Document,
        pub(crate) tree: LayoutTree,
        pub(crate) fonts: FontContext,
    }

    impl Laid {
        pub(crate) fn new(html: &str) -> Self {
            Self::with_viewport(html, 1024.0, 768.0)
        }

        pub(crate) fn with_viewport(html: &str, w: f32, h: f32) -> Self {
            let doc = luma_html::parse(html);
            let viewport = Viewport {
                width: w,
                height: h,
            };
            let styles = style_document(&doc, &[], viewport);
            let fonts = FontContext::new();
            let tree = layout(&doc, &styles, &fonts, viewport);
            Self { doc, tree, fonts }
        }

        /// Lay out with a blank `w`×`h` image for each `(#id, w, h)`.
        pub(crate) fn with_images(html: &str, vw: f32, images: &[(&str, u32, u32)]) -> Self {
            let doc = luma_html::parse(html);
            let viewport = Viewport {
                width: vw,
                height: 600.0,
            };
            let mut map = ImageMap::new();
            for &(id, w, h) in images {
                let node = doc
                    .descendants(doc.root())
                    .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some(id)))
                    .unwrap_or_else(|| panic!("no element #{id}"));
                let image = luma_image::Image {
                    width: w,
                    height: h,
                    pixels: vec![0; (w * h * 4) as usize],
                };
                map.insert(node, Arc::new(ImageData::Raster(image)));
            }
            let styles = style_document(&doc, &[], viewport);
            let fonts = FontContext::new();
            let tree = layout_with_images(&doc, &styles, &fonts, &map, viewport);
            Self { doc, tree, fonts }
        }

        pub(crate) fn node(&self, id: &str) -> NodeId {
            self.doc
                .descendants(self.doc.root())
                .find(|&n| self.doc.element(n).is_some_and(|e| e.id() == Some(id)))
                .unwrap_or_else(|| panic!("no element #{id}"))
        }

        /// The single box of element `#id`.
        pub(crate) fn bx(&self, id: &str) -> &LayoutBox {
            let boxes = self.tree.boxes_for(self.node(id));
            assert_eq!(boxes.len(), 1, "#{id} has {} boxes", boxes.len());
            &self.tree[boxes[0]]
        }

        /// All fragments of element `#id`, in tree order.
        pub(crate) fn fragments(&self, id: &str) -> Vec<&LayoutBox> {
            self.tree
                .boxes_for(self.node(id))
                .into_iter()
                .map(|b| &self.tree[b])
                .collect()
        }

        pub(crate) fn tag(&self, name: &str) -> &LayoutBox {
            let n = self
                .doc
                .descendants(self.doc.root())
                .find(|&n| self.doc.element(n).is_some_and(|e| e.name == name))
                .unwrap_or_else(|| panic!("no <{name}>"));
            let boxes = self.tree.boxes_for(n);
            &self.tree[boxes[0]]
        }

        /// Text fragments beneath `#id`, in order: `(text, content rect)`.
        pub(crate) fn texts(&self, id: &str) -> Vec<(String, Rect)> {
            let root = self.tree.boxes_for(self.node(id))[0];
            self.tree
                .pre_order(root)
                .into_iter()
                .filter_map(|b| {
                    let b = &self.tree[b];
                    match &b.kind {
                        BoxKind::Text(t) => Some((t.text.clone(), b.content)),
                        _ => None,
                    }
                })
                .collect()
        }

        /// The line boxes that are direct children of `#id`'s box, in
        /// order (lines inside nested inline-blocks are not included).
        pub(crate) fn lines(&self, id: &str) -> Vec<&LayoutBox> {
            let root = self.tree.boxes_for(self.node(id))[0];
            self.tree[root]
                .children
                .iter()
                .map(|&b| &self.tree[b])
                .filter(|b| b.kind == BoxKind::LineBox)
                .collect()
        }

        pub(crate) fn dump(&self) -> String {
            self.tree.dump(Some(&self.doc))
        }

        /// Advance of one glyph of the bundled monospace font at `size`.
        pub(crate) fn mono_advance(&self, size: f32) -> f32 {
            let f = self
                .fonts
                .select(&["monospace".to_owned()], 400, FontStyle::Normal);
            self.fonts.shape(f, size, "x").advance
        }
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::new(x, y, w, h)
    }

    // ----- block layout (3b) ----------------------------------------------------

    #[test]
    fn root_and_body_defaults() {
        let l = Laid::new("<body></body>");
        let html = l.tag("html");
        // An empty body is self-collapsing: its 8px top and bottom margins
        // collapse into one 8px gap inside html (html, the root, never
        // collapses with it).
        assert_eq!(html.content, rect(0.0, 0.0, 1024.0, 8.0), "{}", l.dump());
        let body = l.tag("body");
        assert_eq!(body.margin, luma_style::Edges::all(8.0));
        assert_eq!(body.content, rect(8.0, 8.0, 1008.0, 0.0));
        assert_eq!(l.tree.document_height(), 768.0);

        // With content, body is 8px in on every side.
        let l = Laid::new("<body><div style='height:10px'></div></body>");
        assert_eq!(l.tag("body").content, rect(8.0, 8.0, 1008.0, 10.0));
        assert_eq!(l.tag("html").content.height, 26.0);
    }

    #[test]
    fn padding_border_margin_sums() {
        let l = Laid::new(
            "<body style='margin:0'>
               <div id=a style='margin:10px; border:2px solid; padding:5px'>
                 <div id=b style='height:20px'></div>
               </div>
             </body>",
        );
        let a = l.bx("a");
        assert_eq!(
            a.margin_rect(),
            rect(0.0, 0.0, 1024.0, 54.0),
            "{}",
            l.dump()
        );
        assert_eq!(a.border_rect(), rect(10.0, 10.0, 1004.0, 34.0));
        assert_eq!(a.padding_rect(), rect(12.0, 12.0, 1000.0, 30.0));
        assert_eq!(a.content, rect(17.0, 17.0, 990.0, 20.0));
        assert_eq!(l.bx("b").content, rect(17.0, 17.0, 990.0, 20.0));
        assert_eq!(l.tag("html").content.height, 54.0);
    }

    #[test]
    fn percent_width_and_padding_resolve_against_containing_width() {
        let l = Laid::new(
            "<body style='margin:0'>
               <div id=a style='width:50%; padding:10%; height:10px'></div>
             </body>",
        );
        let a = l.bx("a");
        assert_eq!(a.content.width, 512.0);
        assert_eq!(a.padding, luma_style::Edges::all(102.4));
        // Vertical padding percentages also use the width.
        assert_eq!(a.border_rect().height, 10.0 + 2.0 * 102.4);
    }

    #[test]
    fn auto_margins_centre_a_fixed_width() {
        let l = Laid::new(
            "<body style='margin:0'>
               <div id=a style='width:200px; margin:0 auto; height:10px'></div>
               <div id=b style='width:200px; margin-left:auto; height:10px'></div>
               <div id=c style='width:200px; margin-right:auto; margin-left:50px; height:10px'></div>
             </body>",
        );
        assert_eq!(l.bx("a").content.x, 412.0);
        assert_eq!(l.bx("a").margin.left, 412.0);
        assert_eq!(l.bx("b").content.x, 824.0);
        assert_eq!(l.bx("c").content.x, 50.0);
        assert_eq!(l.bx("c").margin.right, 774.0);
    }

    #[test]
    fn over_constrained_width_adjusts_right_margin() {
        let l = Laid::new(
            "<body style='margin:0'>
               <div id=a style='width:900px; margin:0 100px; height:10px'></div>
               <div id=b style='width:2000px; margin:0 auto; height:10px'></div>
             </body>",
        );
        assert_eq!(l.bx("a").content.x, 100.0);
        assert_eq!(l.bx("a").margin.right, 1024.0 - 900.0 - 100.0);
        // Too wide to centre: auto margins become 0, overflow to the right.
        assert_eq!(l.bx("b").content.x, 0.0);
        assert_eq!(l.bx("b").content.width, 2000.0);
        assert_eq!(l.bx("b").margin.right, -976.0);
    }

    #[test]
    fn min_and_max_width_clamp_and_recentre() {
        let l = Laid::new(
            "<body style='margin:0'>
               <div id=a style='width:90%; max-width:300px; margin:0 auto; height:10px'></div>
               <div id=b style='width:10px; min-width:500px; height:10px'></div>
               <div id=c style='max-width:100px; height:10px'></div>
               <div id=d style='min-width:200px; max-width:100px; height:10px'></div>
             </body>",
        );
        assert_eq!(l.bx("a").content.width, 300.0);
        assert_eq!(l.bx("a").content.x, 362.0, "re-centred after clamping");
        assert_eq!(l.bx("b").content.width, 500.0);
        assert_eq!(l.bx("c").content.width, 100.0, "auto width is clamped too");
        assert_eq!(l.bx("d").content.width, 200.0, "min wins over max");
    }

    #[test]
    fn heights_specified_percent_and_clamped() {
        let l = Laid::with_viewport(
            "<body style='margin:0'>
               <div id=a style='height:100px'>
                 <div id=b style='height:50%'></div>
                 <div id=c style='height:300px; max-height:20px'></div>
               </div>
               <div id=d><div id=e style='height:50%'></div></div>
               <div id=f style='min-height:40px'></div>
               <html-ignored></html-ignored>
             </body>",
            800.0,
            600.0,
        );
        assert_eq!(l.bx("a").content.height, 100.0, "fixed, children overflow");
        assert_eq!(l.bx("b").content.height, 50.0);
        assert_eq!(l.bx("c").content.height, 20.0);
        assert_eq!(l.bx("e").content.height, 0.0, "percent of auto is auto");
        assert_eq!(l.bx("d").content.height, 0.0);
        assert_eq!(l.bx("f").content.height, 40.0);
        // html's containing block is the viewport, so 100% works there.
        let l2 = Laid::with_viewport("<html style='height:100%'><body>", 800.0, 600.0);
        assert_eq!(l2.tag("html").content.height, 600.0);
    }

    #[test]
    fn sibling_margins_collapse() {
        let l = Laid::new(
            "<body style='margin:0'>
               <div id=a style='height:10px; margin-bottom:16px'></div>
               <div id=b style='height:10px; margin-top:16px; margin-bottom:20px'></div>
               <div id=c style='height:10px; margin-top:10px; margin-bottom:20px'></div>
               <div id=d style='height:10px; margin-top:-5px'></div>
               <div id=e style='height:10px; margin-top:-5px; margin-bottom:-10px'></div>
               <div id=f style='height:10px; margin-top:-20px'></div>
             </body>",
        );
        assert_eq!(l.bx("a").content.y, 0.0);
        assert_eq!(l.bx("b").content.y, 26.0, "16 + 16 -> 16");
        assert_eq!(l.bx("c").content.y, 56.0, "20 + 10 -> 20");
        assert_eq!(l.bx("d").content.y, 81.0, "20 + -5 -> 15");
        assert_eq!(l.bx("e").content.y, 86.0, "0 + -5 -> -5");
        assert_eq!(l.bx("f").content.y, 76.0, "-10 + -20 -> -20");
        assert_eq!(l.tag("body").content.height, 86.0, "{}", l.dump());
    }

    #[test]
    fn parent_and_first_child_margins_collapse_unless_separated() {
        let l = Laid::new(
            "<body style='margin:0'>
               <div id=a style='margin-top:10px'>
                 <div id=a1 style='margin-top:30px; height:10px'></div>
               </div>
               <div id=b style='margin-top:10px; padding-top:1px'>
                 <div id=b1 style='margin-top:30px; height:10px'></div>
               </div>
               <div id=c style='margin-bottom:10px'>
                 <div id=c1 style='margin-bottom:30px; height:10px'></div>
               </div>
               <div id=d style='height:10px'></div>
             </body>",
        );
        // a's 10 and a1's 30 collapse to 30 and move both; a1 is flush
        // with a's top.
        assert_eq!(l.bx("a").content.y, 30.0, "{}", l.dump());
        assert_eq!(l.bx("a1").content.y, 30.0);
        assert_eq!(l.bx("a").content.height, 10.0);
        // b has padding: its own margin is 10 (collapsing with a's bottom
        // 0 and a1's 0), and b1's 30 stays inside b.
        assert_eq!(l.bx("b").content.y, 40.0 + 10.0 + 1.0);
        assert_eq!(l.bx("b1").content.y, 51.0 + 30.0);
        assert_eq!(l.bx("b").content.height, 40.0);
        // c's bottom collapses with c1's: 30 between c and d, and c's
        // height excludes it.
        let c = l.bx("c");
        assert_eq!(c.content.height, 10.0);
        assert_eq!(l.bx("d").content.y, c.content.bottom() + 30.0);
    }

    #[test]
    fn root_margins_do_not_collapse_and_body_collapses_with_heading() {
        let l = Laid::new("<h1 id=h style='margin:20px 0; height:10px'>x</h1>");
        // body's 8px collapses with h1's 20px -> 20px; html (root) keeps
        // its (zero) margin separate.
        assert_eq!(l.tag("body").content.y, 20.0, "{}", l.dump());
        assert_eq!(l.bx("h").content.y, 20.0);
        assert_eq!(l.tag("body").content.height, 10.0);
        assert_eq!(l.tag("html").content.height, 50.0);
    }

    #[test]
    fn empty_blocks_self_collapse() {
        let l = Laid::new(
            "<body style='margin:0'>
               <div id=a style='margin:10px 0'></div>
               <div id=b style='margin:15px 0'></div>
               <div id=c style='height:10px'></div>
             </body>",
        );
        // a (10/10) and b (15/15) are empty: all four margins collapse to
        // one 15px gap, which also collapses through body's top edge.
        assert_eq!(l.bx("c").content.y, 15.0, "{}", l.dump());
        assert_eq!(l.tag("body").content.y, 15.0);
        assert_eq!(l.tag("body").content.height, 10.0);
    }

    #[test]
    fn document_height_covers_overflow() {
        let l = Laid::with_viewport(
            "<body style='margin:0'><div style='height:900px; margin-bottom:50px'></div></body>",
            800.0,
            600.0,
        );
        assert_eq!(l.tree.document_height(), 950.0);
        let short = Laid::with_viewport("<body style='margin:0'></body>", 800.0, 600.0);
        assert_eq!(short.tree.document_height(), 600.0);
    }

    #[test]
    fn document_width_covers_overflow() {
        let wide = Laid::with_viewport(
            "<body style='margin:0'><div style='width:1000px; border-right:5px solid'></div>",
            800.0,
            600.0,
        );
        assert_eq!(wide.tree.document_width(), 1005.0);
        let text = Laid::with_viewport(
            "<body style='margin:0; white-space:nowrap; font-family:monospace'>\
             aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            100.0,
            100.0,
        );
        let w = text.tree.document_width();
        assert!(w > 300.0, "a long unbreakable line overflows: {w}");
        let narrow = Laid::with_viewport("<p>fits</p>", 800.0, 600.0);
        assert_eq!(narrow.tree.document_width(), 800.0);
    }

    // ----- inline layout (3c) ---------------------------------------------------

    /// A monospace paragraph `chars` glyphs wide, with a 20px line height
    /// so vertical positions are exact.
    fn mono(l: &Laid, chars: f32) -> f32 {
        chars * l.mono_advance(16.0)
    }

    fn mono_page(content: &str, chars: f32) -> Laid {
        let adv = Laid::new("").mono_advance(16.0);
        Laid::new(&format!(
            "<body style='margin:0; font-family:monospace; font-size:16px; line-height:20px'>
               <p id=p style='margin:0; width:{}px'>{content}</p>
             </body>",
            chars * adv
        ))
    }

    #[test]
    fn greedy_wrapping_at_spaces() {
        let l = mono_page("aaaa bbbb cccc", 10.0);
        let texts = l.texts("p");
        assert_eq!(
            texts.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(),
            ["aaaa bbbb", "cccc"],
            "{}",
            l.dump()
        );
        assert_eq!(texts[0].1.width, mono(&l, 9.0));
        assert_eq!(texts[1].1.width, mono(&l, 4.0));
        let lines = l.lines("p");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].content, rect(0.0, 0.0, mono(&l, 10.0), 20.0));
        assert_eq!(lines[1].content, rect(0.0, 20.0, mono(&l, 10.0), 20.0));
        assert_eq!(l.bx("p").content.height, 40.0);
    }

    #[test]
    fn lines_break_after_hyphens_but_not_before_numbers() {
        let l = mono_page("aaa-bbbb x -5555", 6.0);
        let texts: Vec<String> = l.texts("p").into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts, ["aaa-", "bbbb x", "-5555"], "{}", l.dump());
        let l = mono_page("aaaa\u{200B}bbbb", 6.0);
        assert_eq!(l.lines("p").len(), 2, "zero-width space: {}", l.dump());
    }

    #[test]
    fn exact_fit_does_not_wrap() {
        let l = mono_page("aaaa bbbb", 9.0);
        assert_eq!(l.lines("p").len(), 1, "{}", l.dump());
    }

    #[test]
    fn long_word_overflows_on_its_own_line() {
        let l = mono_page("ab cdefghijklmnop qr", 10.0);
        let texts: Vec<String> = l.texts("p").into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts, ["ab", "cdefghijklmnop", "qr"], "{}", l.dump());
        assert_eq!(l.lines("p").len(), 3);
    }

    #[test]
    fn br_forces_breaks_and_empty_lines() {
        let l = mono_page("a<br>b<br><br>c<br>", 10.0);
        let lines = l.lines("p");
        assert_eq!(lines.len(), 4, "{}", l.dump());
        let texts = l.texts("p");
        assert_eq!(
            texts.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        // "c" is on the fourth line (y = 60); the empty third line still
        // takes a full line height.
        assert_eq!(lines[3].content.y, 60.0);
        assert!(texts[2].1.y >= 60.0 && texts[2].1.y < 80.0);
        assert_eq!(l.bx("p").content.height, 80.0);
    }

    #[test]
    fn white_space_pre_and_nowrap() {
        let l = mono_page(
            "<span id=pre style='white-space:pre'>a  b\n  c</span>",
            10.0,
        );
        let texts: Vec<String> = l.texts("p").into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts, ["a  b", "  c"], "{}", l.dump());
        assert_eq!(l.fragments("pre").len(), 2, "one inline fragment per line");

        let l = mono_page(
            "<span id=nw style='white-space:nowrap'>aaaa bbbb cccc</span>",
            10.0,
        );
        assert_eq!(l.lines("p").len(), 1, "{}", l.dump());
        assert_eq!(l.texts("p")[0].1.width, mono(&l, 14.0));

        let l = mono_page("<span style='white-space:pre-line'>a\n  b   c</span>", 10.0);
        let texts: Vec<String> = l.texts("p").into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts, ["a", "b c"]);
    }

    #[test]
    fn pre_wrap_keeps_spaces_and_wraps() {
        let l = mono_page(
            "<span style='white-space:pre-wrap'>aa   bb cccccccc</span>",
            10.0,
        );
        let texts: Vec<String> = l.texts("p").into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts, ["aa   bb ", "cccccccc"], "{}", l.dump());
    }

    #[test]
    fn text_align_shifts_lines() {
        let l = mono_page(
            "<span style='display:block; text-align:center'>aaaa bbbb cccc</span>",
            10.0,
        );
        let t = l.texts("p");
        assert_eq!(t[0].1.x, mono(&l, 0.5), "{}", l.dump());
        assert_eq!(t[1].1.x, mono(&l, 3.0));

        let l = mono_page(
            "<span style='display:block; text-align:right'>aaaa bbbb cccc</span>",
            10.0,
        );
        let t = l.texts("p");
        assert_eq!(t[0].1.x, mono(&l, 1.0));
        assert_eq!(t[1].1.x, mono(&l, 6.0));

        let l = mono_page(
            "<span style='display:block; text-align:justify'>aa bb cc dddddd ee</span>",
            10.0,
        );
        let t = l.texts("p");
        // "aa bb cc" is 8 wide with 2 gaps; 2px of slack per gap.
        assert_eq!(t[0].1.width, mono(&l, 10.0), "{}", l.dump());
        assert_eq!(t[1].1.width, mono(&l, 9.0), "last line is not justified");
    }

    #[test]
    fn baselines_and_line_height_with_mixed_sizes() {
        let l = Laid::new(
            "<body style='margin:0; font-family:monospace; font-size:16px; line-height:20px'>
               <p id=p style='margin:0'>small <span id=big style='font-size:32px; line-height:40px'>BIG</span> small</p>
             </body>",
        );
        let lines = l.lines("p");
        assert_eq!(lines.len(), 1, "{}", l.dump());
        let line = lines[0].content;
        let texts = l.texts("p");
        let (small, big) = (texts[0].1, texts[1].1);
        // All three fragments share one baseline, so the big text starts
        // higher and is taller.
        let baselines: Vec<f32> = l
            .tree
            .pre_order(l.tree.root())
            .into_iter()
            .filter_map(|id| l.tree[id].text().map(|t| t.baseline))
            .collect();
        assert_eq!(baselines.len(), 3);
        assert!(
            baselines.iter().all(|&b| b == baselines[0]),
            "{baselines:?}"
        );
        assert!(big.y < small.y);
        assert!(big.height > small.height);
        // The line is at least as tall as the big span's line-height and
        // taller than the small one's.
        assert!(line.height >= 40.0 && line.height < 60.0, "{}", line.height);
        assert_eq!(l.fragments("big").len(), 1);
        assert_eq!(l.fragments("big")[0].content.width, big.width);
    }

    #[test]
    fn inline_fragments_carry_edges_only_at_their_ends() {
        let adv = Laid::new("").mono_advance(16.0);
        let l = Laid::new(&format!(
            "<body style='margin:0; font-family:monospace; font-size:16px; line-height:20px'>
               <p id=p style='margin:0; width:{}px'>aa <span id=s style='padding:0 {adv}px; border:1px solid; margin:0 {adv}px'>bbbb cccc</span> dd</p>
             </body>",
            12.0 * adv
        ));
        let frags = l.fragments("s");
        assert_eq!(frags.len(), 2, "{}", l.dump());
        let (first, last) = (frags[0], frags[1]);
        assert_eq!(first.margin.left, adv);
        assert_eq!(first.padding.left, adv);
        assert_eq!(first.border.left, 1.0);
        assert_eq!(first.margin.right, 0.0);
        assert_eq!(first.padding.right, 0.0);
        assert_eq!(first.border.right, 0.0);
        assert_eq!(last.margin.left, 0.0);
        assert_eq!(last.padding.left, 0.0);
        assert_eq!(last.margin.right, adv);
        assert_eq!(last.padding.right, adv);
        assert_eq!(last.border.right, 1.0);
        // "aa " (3 chars) + margin (1) + border (1px) + padding (1).
        assert_eq!(first.content.x, 5.0 * adv + 1.0);
        assert_eq!(first.content.width, 4.0 * adv);
        assert_eq!(last.content.x, 0.0);
        assert_eq!(last.content.width, 4.0 * adv);
        let texts: Vec<String> = l.texts("p").into_iter().map(|(t, _)| t).collect();
        // Spaces after "aa" and before "dd" sit between in-flow content on
        // their lines, so they are not trimmed as line-edge spaces.
        assert_eq!(texts, ["aa ", "bbbb", "cccc", " dd"]);
    }

    #[test]
    fn inline_block_shrinks_to_fit_and_sits_on_baseline() {
        let adv = Laid::new("").mono_advance(16.0);
        let l = Laid::new(&format!(
            "<body style='margin:0; font-family:monospace; font-size:16px; line-height:20px'>
               <p id=p style='margin:0; width:{}px'>x <span id=ib style='display:inline-block; padding:2px'>ab cd</span> y
               <span id=wide style='display:inline-block'>aaaa bbbb cccc dddd eeee ffff</span></p>
             </body>",
            20.0 * adv
        ));
        let ib = l.bx("ib");
        assert_eq!(
            ib.content.width,
            5.0 * adv,
            "max-content fits: {}",
            l.dump()
        );
        assert_eq!(ib.content.height, 20.0);
        assert_eq!(ib.content.x, 2.0 * adv + 2.0);
        // Its single line's baseline aligns with the paragraph's.
        let texts = l.texts("p");
        let x_frag = &texts[0];
        let inner = texts.iter().find(|(t, _)| t == "ab cd").unwrap();
        assert_eq!(inner.1.y, x_frag.1.y);
        // Wider than the line: shrinks to the available width and wraps.
        let wide = l.bx("wide");
        assert!(wide.content.width <= 20.0 * adv);
        assert_eq!(l.lines("wide").len(), 2);
        // First line of p holds "x", ib, "y"; second holds the wide atom.
        assert_eq!(l.lines("p").len(), 2);
    }

    #[test]
    fn empty_inline_block_sits_on_its_bottom_edge() {
        let l = Laid::new(
            "<body style='margin:0; line-height:20px'>
               <p id=p style='margin:0'>x<span id=ib style='display:inline-block; width:10px; height:50px'></span></p>
             </body>",
        );
        let ib = l.bx("ib");
        let line = l.lines("p")[0];
        assert_eq!(ib.content.y, line.content.y, "{}", l.dump());
        // The 50px box pushes the baseline down; the line is taller than
        // the strut alone.
        assert!(line.content.height > 50.0);
        let text_y = l.texts("p")[0].1.y;
        assert!(text_y > 30.0, "text sits near the bottom: {text_y}");
    }

    #[test]
    fn list_markers_align_with_the_first_line() {
        let l = Laid::new(
            "<body style='margin:0; line-height:20px'>
               <ul style='margin:0'><li id=a>one</li><li id=b><p style='margin:0'>para</p></li></ul>
               <ol style='margin:0'><li id=c>three</li></ol>
             </body>",
        );
        let a = l.bx("a");
        let marker = &l.tree[a.children[0]];
        let BoxKind::ListMarker(m) = &marker.kind else {
            panic!("{}", l.dump());
        };
        assert_eq!(m.text, "\u{2022} ");
        assert_eq!(marker.content.right(), a.content.x);
        let first_text = l.texts("a")[0].1;
        assert_eq!(marker.content.y, first_text.y);
        // A list item whose first line is inside a child block still
        // aligns its marker with that line.
        let b = l.bx("b");
        let marker_b = &l.tree[b.children[0]];
        assert_eq!(marker_b.content.y, l.texts("b")[0].1.y);
        let c = l.bx("c");
        assert_eq!(l.tree[c.children[0]].text().unwrap().text, "1. ");
    }

    #[test]
    fn whitespace_only_blocks_have_no_lines() {
        let l = Laid::new("<body style='margin:0'><div id=a> \n </div><div id=b>x</div></body>");
        assert_eq!(l.bx("a").content.height, 0.0);
        assert!(l.lines("a").is_empty());
        assert_eq!(l.bx("b").content.y, 0.0);
    }

    #[test]
    fn cross_node_spaces_collapse() {
        let l = mono_page("a <b id=b> b </b> c", 20.0);
        let texts: Vec<String> = l.texts("p").into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts, ["a ", "b ", "c"], "{}", l.dump());
        assert_eq!(l.texts("p")[2].1.x, mono(&l, 4.0));
    }

    #[test]
    fn anonymous_blocks_lay_out_inline_runs() {
        let l = Laid::new(
            "<body style='margin:0; line-height:20px'>
               <div id=d>text<p id=p style='margin:0; height:30px'></p>more</div>
             </body>",
        );
        let d = l.bx("d");
        assert_eq!(d.children.len(), 3, "{}", l.dump());
        assert_eq!(l.tree[d.children[0]].kind, BoxKind::AnonymousBlock);
        assert_eq!(l.tree[d.children[0]].content.height, 20.0);
        assert_eq!(l.bx("p").content.y, 20.0);
        assert_eq!(l.tree[d.children[2]].content.y, 50.0);
        assert_eq!(d.content.height, 70.0);
    }

    #[test]
    fn dump_format() {
        let l =
            Laid::new("<body style='margin:0'><p id=x class='a b' style='margin:0'>Hi</p></body>");
        let dump = l.dump();
        assert!(
            dump.starts_with("Block <html> at (0,0) size 1024x"),
            "{dump}"
        );
        assert!(
            dump.contains("\n  Block <body> at (0,0) size 1024x"),
            "{dump}"
        );
        assert!(
            dump.contains("\n    Block <p#x.a.b> at (0,0) size 1024x"),
            "{dump}"
        );
        assert!(dump.contains("\n      Line at (0,0) size 1024x"), "{dump}");
        assert!(dump.contains("\n        Text \"Hi\" at (0,"), "{dump}");
        assert!(dump.contains(" baseline="), "{dump}");
        let plain = l.tree.dump(None);
        assert!(plain.starts_with("Block at (0,0)"), "{plain}");
    }

    #[test]
    fn degenerate_inputs_do_not_panic() {
        for html in [
            "",
            "<html>",
            "<div style='width:-5px; height:-5px; padding:-1px; margin:1e30px'>x</div>",
            "<div style='font-size:0'>zero</div>",
            "<div style='width:0'>a b c</div>",
            "<div style='line-height:0'>a<br>b</div>",
            "<span style='display:inline-block; width:50%'><div style='display:inline-block'>x</div></span>",
            "<p>\u{200B}\u{FEFF}\0</p>",
            "<pre>\t\ta\n\n\n</pre>",
            "<ul><li><li><ul><li></ul></ul>",
        ] {
            let l = Laid::new(html);
            for (_, b) in l.tree.iter() {
                let r = b.content;
                assert!(
                    r.x.is_finite()
                        && r.y.is_finite()
                        && r.width.is_finite()
                        && r.height.is_finite(),
                    "{html}: {r:?}"
                );
                assert!(r.width >= 0.0 && r.height >= 0.0, "{html}: {r:?}");
            }
            assert!(l.tree.document_height().is_finite());
            assert!(l.tree.document_width().is_finite());
        }
        // Deep nesting of every box kind must not overflow the stack.
        let deep = Laid::new(&"<div>".repeat(5000));
        assert!(deep.tree.len() > 1000);
        // Beyond the depth limit boxes are flattened, but the text is
        // still there.
        let deep_inline = Laid::new(&("<span>".repeat(3000) + "<i>x</i>"));
        let xs = deep_inline
            .tree
            .iter()
            .filter(|(_, b)| b.text().is_some_and(|t| t.text == "x"))
            .count();
        assert_eq!(xs, 1);
        let _ = Laid::new(&"<div style='display:inline-block'>".repeat(400));
        let _ = Laid::new(&"<ul><li>".repeat(400));
    }

    // ----- images ----------------------------------------------------------------

    fn image_rect(l: &Laid, id: &str) -> Rect {
        let b = l.bx(id);
        assert!(
            matches!(b.kind, BoxKind::Image(_)),
            "#{id} is {:?}",
            b.kind.name()
        );
        b.content
    }

    #[test]
    fn image_at_intrinsic_size_sits_on_the_baseline() {
        let l = Laid::with_images(
            "<body style='margin:0; line-height:20px'><p id=p style='margin:0'>a<img id=i>b",
            400.0,
            &[("i", 60, 40)],
        );
        let r = image_rect(&l, "i");
        assert_eq!((r.width, r.height), (60.0, 40.0));
        let texts = l.texts("p");
        assert_eq!(texts.len(), 2);
        let p_box = l.tree.boxes_for(l.node("p"))[0];
        let baseline = l
            .tree
            .pre_order(p_box)
            .into_iter()
            .find_map(|b| l.tree[b].text().map(|t| t.baseline))
            .unwrap();
        let line = l.lines("p")[0];
        assert!(
            line.content.height >= 40.0,
            "line grows: {:?}",
            line.content
        );
        assert_eq!(r.bottom(), baseline, "bottom edge on the baseline");
        // The image sits between the two letters.
        assert!(texts[0].1.right() <= r.x && r.right() <= texts[1].1.x);
    }

    #[test]
    fn width_attribute_alone_keeps_the_ratio() {
        let l = Laid::with_images("<img id=i width=30>", 400.0, &[("i", 60, 40)]);
        let r = image_rect(&l, "i");
        assert_eq!((r.width, r.height), (30.0, 20.0));
    }

    #[test]
    fn both_attributes_ignore_the_ratio() {
        let l = Laid::with_images("<img id=i width=30 height=30>", 400.0, &[("i", 60, 40)]);
        let r = image_rect(&l, "i");
        assert_eq!((r.width, r.height), (30.0, 30.0));
    }

    #[test]
    fn max_width_100_percent_shrinks_both_dimensions() {
        let l = Laid::with_images(
            "<div style='width:100px'><img id=i style='max-width:100%'></div>",
            400.0,
            &[("i", 200, 100)],
        );
        let r = image_rect(&l, "i");
        assert_eq!((r.width, r.height), (100.0, 50.0));
    }

    #[test]
    fn block_images_centre_with_auto_margins() {
        let l = Laid::with_images(
            "<body style='margin:0'><img id=i style='display:block; margin:10px auto'>\
             <p id=after style='margin:0'>x",
            400.0,
            &[("i", 60, 40)],
        );
        let r = image_rect(&l, "i");
        assert_eq!(r, rect(170.0, 10.0, 60.0, 40.0));
        // The following block starts below the image and its margin.
        assert_eq!(l.bx("after").content.y, 60.0);
    }

    #[test]
    fn padding_and_border_surround_the_image() {
        let l = Laid::with_images(
            "<body style='margin:0'><img id=i style='padding:3px; border:2px solid'>",
            400.0,
            &[("i", 10, 10)],
        );
        let b = l.bx("i");
        assert_eq!(b.content.x, 5.0);
        assert_eq!(b.border_rect().width, 20.0);
    }

    #[test]
    fn broken_images_show_alt_text() {
        let l = Laid::new("<p id=p>see <img id=i alt='a   red  dot'> here");
        let texts: Vec<String> = l.texts("p").into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts.concat(), "see a red dot here");
        assert!(
            !l.tree
                .iter()
                .any(|(_, b)| matches!(b.kind, BoxKind::Image(_))),
            "no image box"
        );
    }

    #[test]
    fn broken_images_without_alt_generate_nothing() {
        let l = Laid::new("<p id=p>a<img id=i>b<img id=j alt='  '>c");
        assert!(l.tree.boxes_for(l.node("i")).is_empty());
        assert!(l.tree.boxes_for(l.node("j")).is_empty());
        let texts: Vec<String> = l.texts("p").into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts.concat(), "abc");
    }

    #[test]
    fn hidden_images_generate_nothing() {
        let l = Laid::with_images("<img id=i style='display:none'>", 400.0, &[("i", 5, 5)]);
        assert!(l.tree.boxes_for(l.node("i")).is_empty());
    }

    #[test]
    fn shrink_to_fit_containers_wrap_their_images() {
        let l = Laid::with_images(
            "<span id=s style='display:inline-block'><img id=i></span>",
            400.0,
            &[("i", 75, 20)],
        );
        assert_eq!(l.bx("s").content.width, 75.0);
    }

    #[test]
    fn images_wrap_like_words() {
        let l = Laid::with_images(
            "<body style='margin:0'><div id=d style='width:100px'>\
             <img id=a> <img id=b> <img id=c></div>",
            400.0,
            &[("a", 40, 10), ("b", 40, 10), ("c", 40, 10)],
        );
        let (a, b, c) = (
            image_rect(&l, "a"),
            image_rect(&l, "b"),
            image_rect(&l, "c"),
        );
        assert_eq!(a.y, b.y, "first two share a line");
        assert!(c.y > a.y, "third wraps");
        assert_eq!(c.x, 0.0);
    }

    #[test]
    fn image_dump_shows_intrinsic_size() {
        let l = Laid::with_images("<img id=i width=30>", 400.0, &[("i", 60, 40)]);
        let dump = l.dump();
        assert!(dump.contains("Image <img#i> at ("), "{dump}");
        assert!(dump.contains(" size 30x20 intrinsic 60x40\n"), "{dump}");
    }

    /// Lay out `html`, giving each outermost `<svg>` the image its own
    /// markup describes (as the binary does for inline SVG).
    fn with_inline_svgs(html: &str, vw: f32) -> Laid {
        let doc = luma_html::parse(html);
        let viewport = Viewport {
            width: vw,
            height: 600.0,
        };
        let mut map = ImageMap::new();
        for id in doc.descendants(doc.root()) {
            let is_outer_svg = doc.element(id).is_some_and(|e| e.name == "svg")
                && doc
                    .get(id)
                    .parent()
                    .and_then(|p| doc.element(p))
                    .is_none_or(|p| p.name != "svg");
            if is_outer_svg {
                let el = doc.element(id).unwrap();
                let attrs: String = el
                    .attrs
                    .iter()
                    .map(|a| format!(" {}='{}'", a.name, a.value))
                    .collect();
                let src = format!("<svg{attrs}/>");
                if let Ok(image) = luma_image::decode(src.as_bytes(), Some("image/svg+xml")) {
                    map.insert(id, Arc::new(image));
                }
            }
        }
        let styles = style_document(&doc, &[], viewport);
        let fonts = FontContext::new();
        let tree = layout_with_images(&doc, &styles, &fonts, &map, viewport);
        Laid { doc, tree, fonts }
    }

    #[test]
    fn inline_svg_sizes_from_attributes_or_defaults() {
        let l = with_inline_svgs(
            "<body style='margin:0'><p style='margin:0'>a<svg id=a width=24 height=12></svg>\
             <svg id=b viewBox='0 0 40 10'></svg><svg id=c viewBox='0 0 40 10' width=80></svg>\
             <svg id=d style='width:10px; height:10px' width=99 height=99></svg></p>",
            1000.0,
        );
        let size = |id: &str| {
            let r = image_rect(&l, id);
            (r.width, r.height)
        };
        assert_eq!(size("a"), (24.0, 12.0));
        assert_eq!(
            size("b"),
            (1000.0, 250.0),
            "ratio only: the container's width (SVG 2 `auto` is 100%), as in Chrome"
        );
        assert_eq!(
            size("c"),
            (80.0, 20.0),
            "width attribute with the viewBox ratio"
        );
        assert_eq!(size("d"), (10.0, 10.0), "CSS beats the attributes");
    }

    #[test]
    fn inline_svg_content_never_makes_boxes() {
        let l = Laid::new("<p id=p>a<svg id=s><text>hidden</text><g><rect/></g></svg>b</p>");
        assert!(
            l.tree.boxes_for(l.node("s")).is_empty(),
            "no image supplied: nothing"
        );
        let texts: Vec<String> = l.texts("p").into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts.concat(), "ab");
    }

    // ----- overflow (Phase 15) ---------------------------------------------------

    #[test]
    fn scroll_containers_stop_margin_collapsing() {
        let l = Laid::new(
            "<body style='margin:0'>\
             <div id=a style='overflow:hidden'><div style='margin-top:20px; height:10px'></div></div>\
             <div id=b style='overflow:clip'><div style='margin-top:20px; height:10px'></div></div>",
        );
        assert_eq!(l.bx("a").content.y, 0.0, "{}", l.dump());
        assert_eq!(
            l.bx("a").content.height,
            30.0,
            "the child's margin stays inside"
        );
        // `clip` is not a scroll container: the margin collapses through.
        assert_eq!(l.bx("b").content.y, 50.0);
        assert_eq!(l.bx("b").content.height, 10.0);
    }

    #[test]
    fn clipped_overflow_does_not_extend_the_document() {
        let l = Laid::with_viewport(
            "<body style='margin:0'><div style='height:50px; overflow:hidden'>\
             <div style='height:5000px; width:3000px'></div></div>",
            800.0,
            600.0,
        );
        assert_eq!(l.tree.document_height(), 600.0);
        assert_eq!(l.tree.document_width(), 800.0);
    }

    #[test]
    fn an_inline_around_a_block_ignores_its_own_size() {
        // `<picture style=width:1440px>` (inline) around a block `<img>`:
        // the width never applied to the inline, so the block fills the
        // container as in browsers.
        let l = Laid::new(
            "<body style='margin:0; width:300px'><span id=s style='width:1440px; height:760px; \
             margin:20px 0'><div id=d style='height:10px'></div></span>",
        );
        assert_eq!(l.bx("d").content.width, 300.0, "{}", l.dump());
        assert_eq!(l.bx("d").content.y, 0.0, "no vertical margins");
    }

    #[test]
    fn nested_subgrids_use_the_outer_line_names_and_gaps() {
        let l = Laid::new(
            "<body style='margin:0'><div style='display:grid; width:300px; \
             grid-template-rows:[top] 20px [ctas-start inline] auto [stacked] auto [ctas-end]'>\
             <div style='display:grid; grid-template-rows:subgrid; grid-row:1 / -1'>\
             <div id=ctas style='display:grid; grid-template-rows:subgrid; grid-row:ctas; row-gap:10px'>\
             <div id=a style='grid-row:inline; height:15px'></div>\
             <div id=b style='grid-row:inline; height:15px'></div>\
             <div id=c style='grid-row:stacked; height:15px'></div></div></div></div>",
        );
        let (a, b, c) = (l.bx("a").content, l.bx("b").content, l.bx("c").content);
        assert_eq!(
            (a.y, b.y),
            (20.0, 20.0),
            "both on the named row: {}",
            l.dump()
        );
        assert!(b.x > a.x, "side by side in implicit columns");
        assert_eq!(c.y, 20.0 + 15.0 + 10.0, "the subgrid's own gap");
        assert_eq!(l.bx("ctas").content.height, 40.0);
    }

    #[test]
    fn ch_and_ex_use_the_font_metrics() {
        let doc = luma_html::parse(
            "<body style='margin:0; font:16px sans-serif'><div id=a style='width:10ch'></div>\
             <div id=b style='width:10ex'></div>",
        );
        let fonts = FontContext::new();
        let env = luma_style::MediaEnvironment::default();
        let (_, tree) = style_and_layout(
            &doc,
            &[],
            &env,
            &mut luma_style::Timeline::new(),
            &fonts,
            &ImageMap::new(),
        );
        let width = |id: &str| {
            let node = doc
                .descendants(doc.root())
                .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some(id)))
                .unwrap();
            tree.get(tree.boxes_for(node)[0]).content.width
        };
        let font = fonts.select(
            &["sans-serif".to_owned()],
            400,
            luma_style::FontStyle::Normal,
        );
        let zero = fonts.shape(font, 16.0, "0").advance;
        assert!((width("a") - 10.0 * zero).abs() < 0.01, "10ch is ten zeros");
        let x_height = fonts.metrics(font, 16.0).x_height;
        assert!(
            (width("b") - 10.0 * x_height).abs() < 0.01,
            "10ex is ten x-heights"
        );
        assert!((zero - 8.0).abs() > 0.1, "not the half-em fallback");
    }

    #[test]
    fn items_spanning_flexible_tracks_have_no_automatic_minimum() {
        // CSS Grid §6.6: a wide item spanning several `1fr` tracks doesn't
        // widen them (it overflows instead), unlike a single-track one.
        let l = Laid::new(
            "<body style='margin:0'><div style='display:grid; width:300px; \
             grid-template-columns:repeat(6, 1fr)'>\
             <div id=a style='grid-column:span 2'><div style='width:250px'></div></div>\
             <div id=b style='grid-column:span 2'></div><div id=c style='grid-column:span 2'></div></div>\
             <div style='display:grid; width:300px; grid-template-columns:1fr 1fr'>\
             <div id=d><div style='width:250px'></div></div><div id=e></div></div>",
        );
        let w = |id: &str| l.bx(id).content.width;
        assert_eq!(
            (w("a"), w("b"), w("c")),
            (100.0, 100.0, 100.0),
            "{}",
            l.dump()
        );
        assert_eq!(
            (w("d"), w("e")),
            (250.0, 50.0),
            "single-span items still count"
        );
    }

    #[test]
    fn percentage_widths_in_grid_items_are_of_their_area() {
        let l = Laid::new(
            "<body style='margin:0'><div style='display:grid; width:200px; \
             grid-template-columns:40px 1fr; gap:10px'><span></span>\
             <div id=t style='width:100%'>words words words words words words</div></div>",
        );
        let t = l.bx("t").content;
        assert_eq!((t.x, t.width), (50.0, 150.0), "{}", l.dump());
    }

    #[test]
    fn transforms_move_what_counts_as_overflow() {
        // Centred with `left: 50%; translateX(-50%)`: nothing overflows.
        let centred = Laid::with_viewport(
            "<body style='margin:0'><div style='position:absolute; left:50%; width:100%; \
             height:10px; transform:translateX(-50%)'></div>",
            800.0,
            600.0,
        );
        assert_eq!(centred.tree.document_width(), 800.0);
        let pushed = Laid::with_viewport(
            "<body style='margin:0'><div style='width:100px; height:10px; \
             transform:translate(1000px, 900px)'></div>",
            800.0,
            600.0,
        );
        assert_eq!(pushed.tree.document_width(), 1100.0);
        assert_eq!(pushed.tree.document_height(), 910.0);
    }

    #[test]
    fn body_overflow_belongs_to_the_viewport() {
        let l = Laid::with_viewport(
            "<body style='margin:0; overflow:hidden; height:10px'><div style='height:900px'></div>",
            800.0,
            600.0,
        );
        assert!(!l.tag("body").style.clips_overflow(), "propagated away");
        assert_eq!(l.tree.document_height(), 900.0);
    }

    #[test]
    fn scroll_container_flex_items_can_shrink_below_their_content() {
        let l = Laid::new(
            "<body style='margin:0'><div style='display:flex; width:100px'>\
             <div id=a style='overflow:hidden'><div style='width:300px; height:5px'></div></div>\
             <div id=b style='width:50px; flex-shrink:0'></div></div>",
        );
        assert_eq!(l.bx("a").content.width, 50.0, "{}", l.dump());
    }

    #[test]
    fn ellipsis_cuts_overflowing_lines() {
        let html = |overflow: &str| {
            format!(
                "<body style='margin:0'><div id=d style='width:100px; white-space:nowrap; \
                 text-overflow:ellipsis; overflow:{overflow}; font: 10px monospace'>\
                 abcdefghij <b>klmnopqrstuvwxyz</b></div>"
            )
        };
        let l = Laid::new(&html("hidden"));
        let texts: Vec<String> = l.texts("d").into_iter().map(|(t, _)| t).collect();
        let joined = texts.concat();
        assert!(joined.ends_with('\u{2026}'), "{joined:?}");
        let advance = l.mono_advance(10.0);
        let line_width: f32 = l.texts("d").iter().map(|(_, r)| r.width).sum();
        assert!(
            line_width <= 100.0 + 1e-3,
            "{line_width} with advance {advance}"
        );
        let fits = (100.0 / advance).floor() as usize;
        assert_eq!(joined.chars().count(), fits, "{joined:?}");
        // Without clipping, text-overflow does nothing.
        let l = Laid::new(&html("visible"));
        let joined: String = l.texts("d").into_iter().map(|(t, _)| t).collect();
        assert!(!joined.contains('\u{2026}'));
        // A line that fits is untouched.
        let l = Laid::new(
            "<div id=d style='width:500px; overflow:hidden; text-overflow:ellipsis'>short</div>",
        );
        assert_eq!(l.texts("d")[0].0, "short");
    }

    // ----- generated content (Phase 16) ----------------------------------------

    /// The text of every `::before`/`::after` text box, in tree order.
    fn generated(l: &Laid) -> Vec<String> {
        l.tree
            .pre_order(l.tree.root())
            .into_iter()
            .map(|id| &l.tree[id])
            .filter(|b| b.pseudo.is_some())
            .filter_map(|b| b.text().map(|t| t.text.clone()))
            .collect()
    }

    #[test]
    fn separators_between_siblings() {
        let l = Laid::new(
            "<style>a + a::before { content: '\\B7'; padding: 0 4px }</style>\
             <p id=p><a id=a1>one</a><a id=a2>two</a><a id=a3>three</a></p>",
        );
        assert_eq!(generated(&l), ["\u{b7}", "\u{b7}"]);
        let dump = l.dump();
        assert!(dump.contains("Inline <a#a2::before>"), "{dump}");
        assert_eq!(l.fragments("a1").len(), 1, "boxes_for skips pseudo boxes");
        let texts: String = l.texts("p").into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts, "one\u{b7}two\u{b7}three");
    }

    #[test]
    fn empty_content_still_makes_a_box() {
        let l = Laid::new(
            "<style>#c::after { content: ''; display: block; clear: both }\
             #d::before { content: ''; display: block; width: 20px; height: 10px; background: red }\
             #n::before { content: none; display: block; height: 10px }\
             #m::before { display: block; height: 10px }</style>\
             <div id=c></div><div id=d></div><div id=n></div><div id=m></div>",
        );
        let pseudo = |id: &str| -> Vec<&LayoutBox> {
            let b = l.bx(id);
            b.children
                .iter()
                .map(|&c| &l.tree[c])
                .filter(|c| c.pseudo.is_some())
                .collect()
        };
        assert_eq!(pseudo("c").len(), 1, "clearfix box");
        let d = pseudo("d");
        assert_eq!((d[0].content.width, d[0].content.height), (20.0, 10.0));
        assert_eq!(l.bx("d").content.height, 10.0);
        assert!(pseudo("n").is_empty(), "content: none");
        assert!(pseudo("m").is_empty(), "content: normal");
    }

    #[test]
    fn pseudo_elements_are_flex_items_and_respect_display_none() {
        let l = Laid::new(
            "<style>#f::before { content: 'A'; width: 30px } #f::after { content: 'B'; display: none }</style>\
             <div id=f style='display:flex'><div style='width:10px'>x</div></div>",
        );
        let f = l.bx("f");
        let first = &l.tree[f.children[0]];
        assert_eq!(first.pseudo, Some(luma_style::PseudoElement::Before));
        assert_eq!(first.kind, BoxKind::Block, "blockified");
        assert_eq!(first.content.width, 30.0);
        assert_eq!(f.children.len(), 2, "no ::after");
    }

    #[test]
    fn attr_counters_and_quotes() {
        let l = Laid::new(
            "<style>a[href]::after { content: ' (' attr(href) ')' }\
             ol { counter-reset: item } li { counter-increment: item; display: block }\
             li::before { content: counters(item, '.') '. ' }\
             q::before { content: open-quote } q::after { content: close-quote }</style>\
             <a href='/x'>link</a>\
             <ol><li>a</li><li>b<ol><li>c</li><li>d</li></ol></li><li>e</li></ol>\
             <q>out <q>in</q></q>",
        );
        assert_eq!(
            generated(&l),
            [
                " (/x)", "1. ", "2. ", "2.1. ", "2.2. ", "3. ", "\u{201c}", "\u{2018}", "\u{2019}",
                "\u{201d}"
            ]
        );
    }

    #[test]
    fn pseudo_styles_inherit_from_the_originating_element() {
        let l = Laid::new(
            "<style>body { font-size: 10px } #s { font-size: 20px; color: blue }\
             #s::before { content: 'x' }</style><body><span id=s>y</span>",
        );
        let b = l
            .tree
            .pre_order(l.tree.root())
            .into_iter()
            .map(|id| &l.tree[id])
            .find(|b| b.pseudo.is_some())
            .expect("a ::before box");
        assert_eq!(b.style.font_size, 20.0);
        assert_eq!(b.style.color, luma_style::Color::rgb(0, 0, 255));
    }

    #[test]
    fn positioned_pseudo_elements_use_their_element_as_containing_block() {
        let l = Laid::new(
            "<style>#r { position: relative; width: 100px; height: 50px; margin-left: 30px }\
             #r::after { content: ''; position: absolute; right: 0; bottom: 0; width: 10px; height: 10px }</style>\
             <body style='margin:0'><div id=r></div>",
        );
        let r = l.bx("r");
        let after = r
            .children
            .iter()
            .map(|&c| &l.tree[c])
            .find(|c| c.pseudo.is_some())
            .expect("the ::after box");
        assert_eq!(after.content, rect(120.0, 40.0, 10.0, 10.0), "{}", l.dump());
    }

    // ----- grid (Phase 17) -------------------------------------------------------

    #[test]
    fn long_word_sets_the_floor_of_an_fr_column() {
        let l = Laid::new(
            "<body style='margin:0'><div style='display:grid; width:200px; grid-template-columns:1fr 1fr; \
             font: 10px monospace'><div id=a>aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa</div><div id=b>b</div></div>",
        );
        let word = 30.0 * l.mono_advance(10.0);
        assert!(
            (l.bx("a").content.width - word).abs() < 0.01,
            "{}",
            l.dump()
        );
        assert!((l.bx("b").content.x - word).abs() < 0.01);
    }

    #[test]
    fn inline_grid_sits_in_a_line_and_shrinks_to_fit() {
        let l = Laid::new(
            "<body style='margin:0'><p style='margin:0'>before <span id=g style='display:inline-grid; \
             grid-template-columns:auto auto; column-gap:4px'><span style='width:10px;height:5px;display:block'></span>\
             <span style='width:20px;height:5px;display:block'></span></span> after</p>",
        );
        let g = l.bx("g");
        assert_eq!(g.kind, BoxKind::InlineGrid);
        assert_eq!(g.content.width, 34.0, "{}", l.dump());
        assert!(g.content.x > 0.0);
    }

    #[test]
    fn implicit_rows_and_auto_flow_column() {
        let l = Laid::new(
            "<body style='margin:0'><div style='display:grid; grid-auto-rows:25px; grid-template-columns:50px 50px'>\
             <div id=a></div><div id=b></div><div id=c></div></div>\
             <div style='display:grid; grid-auto-flow:column; grid-template-rows:10px 10px; grid-auto-columns:30px'>\
             <div id=d></div><div id=e></div><div id=f></div></div>",
        );
        assert_eq!((l.bx("c").content.x, l.bx("c").content.y), (0.0, 25.0));
        let (d, f) = (l.bx("d").content, l.bx("f").content);
        assert_eq!((f.x - d.x, f.y - d.y), (30.0, 0.0), "{}", l.dump());
    }

    #[test]
    fn intrinsic_width_keywords_shrink_blocks() {
        let l = Laid::new(
            "<body style='margin:0; width:500px'>\
             <div id=fit style='width:fit-content; margin:0 auto; padding:0 10px'>\
             <span style='display:inline-block; width:100px'></span></div>\
             <div id=max style='width:max-content'>\
             <span style='display:inline-block; width:80px'></span> \
             <span style='display:inline-block; width:80px'></span></div>\
             <div id=min style='width:-webkit-min-content'>\
             <span style='display:inline-block; width:80px'></span> \
             <span style='display:inline-block; width:60px'></span></div>\
             <div style='display:flex; flex-direction:column'>\
             <div id=col style='width:fit-content'><span style='display:inline-block; width:40px'></span></div></div>",
        );
        let fit = l.bx("fit");
        assert_eq!(fit.content.width, 100.0, "{}", l.dump());
        assert_eq!(fit.content.x, 200.0, "auto margins centre it");
        assert!(l.bx("max").content.width > 160.0);
        assert_eq!(l.bx("min").content.width, 80.0);
        assert_eq!(l.bx("col").content.width, 40.0, "not stretched");
    }

    // ----- inline polish (Phase 18) -------------------------------------------

    #[test]
    fn vertical_align_keywords_move_text_relative_to_the_baseline() {
        let l = Laid::new(
            "<body style='margin:0; font-size:20px'><p style='margin:0'>x\
             <span id=sub style='vertical-align:sub'>a</span>\
             <span id=sup style='vertical-align:super'>b</span>\
             <span id=mid style='vertical-align:middle; font-size:10px'>c</span>\
             <span id=tt style='vertical-align:text-top; font-size:10px'>d</span>\
             <span id=tb style='vertical-align:text-bottom; font-size:10px'>e</span>\
             <span id=base style='font-size:10px'>f</span></p>",
        );
        let baseline_of = |id: &str| {
            let b = l.tree.pre_order(l.tree.boxes_for(l.node(id))[0]);
            b.into_iter()
                .find_map(|i| l.tree[i].text().map(|t| t.baseline))
                .expect("text")
        };
        let plain = baseline_of("base");
        assert_eq!(baseline_of("sub") - plain, 4.0, "a fifth of 20px down");
        assert!((plain - baseline_of("sup") - 20.0 / 3.0).abs() < 1e-3);
        assert!(baseline_of("mid") < plain, "middle raises small text");
        assert!(baseline_of("tt") < baseline_of("mid"));
        assert!(baseline_of("tb") > plain);
    }

    #[test]
    fn text_transform_and_spacing() {
        let l = Laid::new(
            "<body style='margin:0; font: 10px monospace'><p id=u style='text-transform:uppercase'>abc</p>\
             <p id=c style='text-transform:capitalize'>hello world</p>\
             <p id=s style='letter-spacing:2px'>abc</p><p id=w style='word-spacing:10px'>a b</p>",
        );
        assert_eq!(l.texts("u")[0].0, "ABC");
        assert_eq!(l.texts("c")[0].0, "Hello World");
        let adv = l.mono_advance(10.0);
        assert!((l.texts("s")[0].1.width - (3.0 * adv + 6.0)).abs() < 1e-3);
        assert!((l.texts("w")[0].1.width - (3.0 * adv + 10.0)).abs() < 1e-3);
    }

    #[test]
    fn break_all_and_overflow_wrap() {
        let word = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let lines = |css: &str| {
            let l = Laid::new(&format!(
                "<body style='margin:0; font: 10px monospace'><div id=d style='width:100px; {css}'>{word}</div>"
            ));
            l.lines("d").len()
        };
        assert_eq!(lines(""), 1, "overflows");
        assert!(lines("word-break: break-all") > 2);
        assert!(lines("overflow-wrap: anywhere") > 2);
        assert_eq!(lines("overflow-wrap: anywhere; white-space: nowrap"), 1);
    }

    #[test]
    fn an_empty_clearing_box_moves_below_the_float() {
        let l = Laid::new(
            "<div id=w><p style='float:left; margin:0; height:30px'>f</p>\
             <div id=c style='clear:both'></div><div id=n style='height:5px'></div></div>",
        );
        let top = |id| l.bx(id).content.y - l.bx("w").content.y;
        assert_eq!((top("c"), top("n")), (30.0, 30.0), "{}", l.dump());
    }

    #[test]
    fn text_indent_moves_the_first_line() {
        let l = Laid::new(
            "<p id=p style='width:60px; text-indent:20px; font-size:10px'><i id=a>aaaa</i> <i id=b>bbbbbbb</i></p>\
             <span id=s style='display:inline-block; text-indent:-999px'><i id=c>label</i></span>",
        );
        let left = |id| l.bx(id).content.x - l.bx("p").content.x;
        assert_eq!((left("a"), left("b")), (20.0, 0.0), "{}", l.dump());
        assert_eq!((left("c"), l.bx("s").content.width), (-999.0, 0.0));
    }

    #[test]
    fn list_style_type_markers() {
        let l = Laid::new(
            "<ol><li>a</li><li>b</li></ol><ul style='list-style:none'><li>c</li></ul>\
             <ol style='list-style-type:upper-roman' start=3><li>d</li></ol><ul><li>e<ul><li>f</li></ul></li></ul>",
        );
        let markers: Vec<String> = l
            .tree
            .pre_order(l.tree.root())
            .into_iter()
            .filter_map(|i| match &l.tree[i].kind {
                BoxKind::ListMarker(t) => Some(t.text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(markers, ["1. ", "2. ", "III. ", "\u{2022} ", "\u{25e6} "]);
    }
}
