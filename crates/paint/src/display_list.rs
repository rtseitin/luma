//! Turning a [`LayoutTree`] into a flat list of things to draw.

use std::sync::Arc;

use luma_image::ImageData;
use luma_layout::{BoxKind, LayoutBox, LayoutBoxId, LayoutTree, Rect, TextFragment};
use luma_style::{
    BackgroundClip, BackgroundImage, BackgroundSize, BorderStyle, ClipPath, Color, ColorStop,
    ComputedStyle, Corners, Edges, Filter, GradientDirection, LengthPct, RadialExtent, Repeat,
    ShapeRadius,
};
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
    /// `backdrop-filter: blur()`: blur what has been painted so far inside
    /// `rect` (its rounded corners `radii`), with Gaussian `sigma` pixels.
    BackdropBlur {
        /// The element's border box.
        rect: Rect,
        /// Its corner radii.
        radii: Radii,
        /// The blur's standard deviation, in CSS pixels.
        sigma: f32,
    },
    /// A filled rectangle with rounded corners.
    RoundedRect {
        /// The area to fill.
        rect: Rect,
        /// Corner radii.
        radii: Radii,
        /// The fill colour.
        color: Color,
    },
    /// A `box-shadow`, painted with its box's background (outer shadows
    /// before it, inset ones after).
    BoxShadow {
        /// The box's border box (outer) or padding box (inset).
        rect: Rect,
        /// The corner radii of `rect`.
        radii: Radii,
        /// Offset.
        offset: (f32, f32),
        /// Blur radius.
        blur: f32,
        /// Spread distance.
        spread: f32,
        /// Colour.
        color: Color,
        /// `inset`
        inset: bool,
    },
    /// A gradient background layer, tiled.
    Gradient {
        /// The first tile; the gradient fills each tile.
        tile: Rect,
        /// Whether tiles repeat horizontally and vertically.
        repeat: (bool, bool),
        /// The area tiles are clipped to.
        clip: Rect,
        /// Corner radii of the clip area.
        radii: Radii,
        /// The gradient, in the first tile's coordinates.
        gradient: Gradient,
    },
    /// An image background layer, tiled.
    BackgroundImage {
        /// The image.
        image: Arc<ImageData>,
        /// The first tile.
        tile: Rect,
        /// Whether tiles repeat horizontally and vertically.
        repeat: (bool, bool),
        /// The area tiles are clipped to.
        clip: Rect,
        /// Corner radii of the clip area.
        radii: Radii,
    },
    /// The four borders of a box (or an outline).
    Border {
        /// The border box: the outer edge of the borders.
        rect: Rect,
        /// Corner radii of the outer edge.
        radii: Radii,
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
    /// A decoded image (pixels or SVG), scaled to fill `rect`.
    Image {
        /// Where to draw the image: the replaced box's content box.
        rect: Rect,
        /// The image.
        image: Arc<ImageData>,
    },
    /// Start of the items of a `position: fixed` box. They are in
    /// document coordinates of an unscrolled page, so a scrolled view
    /// paints them without the scroll offset until the matching
    /// [`DisplayItem::PopFixed`]. Pairs nest.
    PushFixed,
    /// End of a fixed box's items.
    PopFixed,
    /// Start of a group painted offscreen and composited with `opacity`
    /// at the matching [`DisplayItem::PopLayer`]. `bounds` covers
    /// everything in the group. Pairs nest.
    PushLayer {
        /// The area the group can paint, in document coordinates.
        bounds: Rect,
        /// Opacity to composite with, in `0..=1`.
        opacity: f32,
        /// `filter`, applied to the group before its opacity.
        filter: Arc<Vec<Filter<f32, Color>>>,
    },
    /// End of a layer.
    PopLayer,
    /// Start of a group painted untransformed and then drawn through
    /// `matrix` (CSS `transform`) at the matching
    /// [`DisplayItem::PopTransform`]. `bounds` covers everything in the
    /// group before transforming. Pairs nest.
    PushTransform {
        /// The area the group can paint, in document coordinates.
        bounds: Rect,
        /// `[a, b, c, d, e, f]` in document coordinates: `(x, y)` maps to
        /// `(a·x + c·y + e, b·x + d·y + f)`.
        matrix: [f32; 6],
    },
    /// End of a transformed group.
    PopTransform,
    /// Start of a group whose alpha is multiplied by a mask
    /// (`mask-image`). The group's items follow, then
    /// [`DisplayItem::MaskImage`], then the items that draw the mask (its
    /// alpha is what counts), then [`DisplayItem::PopMask`].
    PushMask {
        /// The area the group and its mask can paint.
        bounds: Rect,
    },
    /// The group's content ends and its mask's drawing begins.
    MaskImage,
    /// End of a masked group.
    PopMask,
    /// Clip what follows, up to the matching [`DisplayItem::PopClip`], to
    /// a shape. Clips nest: their intersection applies.
    PushClip {
        /// The shape to clip to.
        clip: Clip,
    },
    /// End of a clip.
    PopClip,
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

/// Horizontal and vertical radius of each corner, in pixels.
pub type Radii = Corners<(f32, f32)>;

/// Whether every corner is square.
pub fn is_square(r: &Radii) -> bool {
    [r.top_left, r.top_right, r.bottom_right, r.bottom_left]
        .iter()
        .all(|&(h, v)| h <= 0.0 || v <= 0.0)
}

/// A gradient in document coordinates. Stop positions are distances in
/// pixels along the gradient line (linear) or ray (radial).
#[derive(Debug, Clone, PartialEq)]
pub enum Gradient {
    /// Along the line from `start` to `end`.
    Linear {
        /// Where position 0 is.
        start: (f32, f32),
        /// The direction's end; positions are measured from `start` toward
        /// it, in pixels.
        end: (f32, f32),
        /// `(position, colour)`, ascending.
        stops: Vec<(f32, Color)>,
        /// `repeating-linear-gradient`
        repeating: bool,
    },
    /// Ellipses around `center`; positions are along the horizontal ray.
    Radial {
        /// The centre.
        center: (f32, f32),
        /// The ending shape's radii (the `100%` position).
        radii: (f32, f32),
        /// `(position, colour)`, ascending.
        stops: Vec<(f32, Color)>,
        /// `repeating-radial-gradient`
        repeating: bool,
    },
}

/// A clip shape, in document coordinates.
#[derive(Debug, Clone, PartialEq)]
pub enum Clip {
    /// A rectangle.
    Rect(Rect),
    /// A rectangle with rounded corners.
    RoundedRect(Rect, Radii),
    /// An ellipse (a circle when the radii are equal).
    Ellipse {
        /// The centre.
        center: (f32, f32),
        /// Horizontal and vertical radii.
        radii: (f32, f32),
    },
    /// A polygon, filled with the non-zero rule.
    Polygon(Vec<(f32, f32)>),
}

/// Build the display list for `tree`, in painting order.
///
/// `fonts` must be the context the tree was laid out with; it supplies the
/// metrics that position text decorations.
///
/// The order follows [CSS 2.1 Appendix E][appe]: the canvas background
/// first, then the root stacking context. Within a stacking context:
///
/// 1. the context box's own background, borders and content;
/// 2. child contexts with negative `z-index`, lowest first;
/// 3. the in-flow, non-positioned descendants in tree order, each box's
///    background, borders and text before its children (blocks and inline
///    content are not separated into two passes, a simplification);
/// 4. positioned descendants with `z-index: auto` or `0`, in tree order;
///    `auto` ones paint like contexts but leave their positioned
///    descendants to the enclosing context;
/// 5. child contexts with positive `z-index`, lowest first.
///
/// A stacking context is formed by the root, by a positioned box (or a
/// flex item) with an integer `z-index`, and by `fixed` and `sticky`
/// boxes. Sorts are stable.
///
/// [appe]: https://www.w3.org/TR/CSS21/zindex.html
pub fn build_display_list(tree: &LayoutTree, fonts: &FontContext) -> Vec<DisplayItem> {
    build(tree, fonts, &|_| None).out
}

/// [`build_display_list`] with background images: `images` maps a
/// `url()` as written in the CSS to its decoded image (layers whose image
/// is missing are skipped).
pub fn build_display_list_with_images(
    tree: &LayoutTree,
    fonts: &FontContext,
    images: &dyn Fn(&str) -> Option<Arc<ImageData>>,
) -> Vec<DisplayItem> {
    build(tree, fonts, images).out
}

/// A box in painting order, as [`paint_order`] lists them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaintedBox {
    /// The box.
    pub id: LayoutBoxId,
    /// Whether it is inside a `position: fixed` box, so it stays put when
    /// the page scrolls.
    pub fixed: bool,
    /// For a box inside transformed boxes: the inverse of their combined
    /// transformation, mapping a document point to the box's own
    /// (untransformed) coordinates.
    pub to_local: Option<luma_style::Affine>,
}

/// Every box in the order [`build_display_list`] paints it, bottom-most
/// first. Hit testing walks it backwards to find the topmost box.
pub fn paint_order(tree: &LayoutTree, fonts: &FontContext) -> Vec<PaintedBox> {
    build(tree, fonts, &|_| None).order
}

fn build<'a>(
    tree: &'a LayoutTree,
    fonts: &'a FontContext,
    images: &'a dyn Fn(&str) -> Option<Arc<ImageData>>,
) -> Builder<'a> {
    let mut builder = Builder {
        tree,
        fonts,
        images,
        out: Vec::new(),
        order: Vec::new(),
        fixed_depth: 0,
        transform_depth: 0,
        transforms: Vec::new(),
        skip_background: None,
    };
    if tree.is_empty() {
        return builder;
    }
    let root = tree.root();
    let canvas = canvas_background(tree);
    push_rect(
        &mut builder.out,
        Rect::new(0.0, 0.0, tree.document_width(), tree.document_height()),
        canvas.color,
    );
    builder.skip_background = canvas.source;
    builder.context(root, &[]);
    builder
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
        b.node.is_some()
            && b.pseudo.is_none()
            && matches!(b.kind, BoxKind::Block | BoxKind::Flex | BoxKind::Grid)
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
    /// Decoded `background-image` URLs, as written in the CSS.
    images: &'a dyn Fn(&str) -> Option<Arc<ImageData>>,
    out: Vec<DisplayItem>,
    order: Vec<PaintedBox>,
    /// How many fixed boxes are open around the current one.
    fixed_depth: u32,
    /// How many transformed boxes are open around the current one.
    transform_depth: u32,
    /// The combined transformations of the open transformed boxes.
    transforms: Vec<luma_style::Affine>,
    skip_background: Option<LayoutBoxId>,
}

/// Whether a box was generated by an element (not text, a marker, a line
/// box, or an anonymous box). Text shares its element's style, so only
/// element boxes take part in positioning and stacking.
fn is_element_box(b: &LayoutBox) -> bool {
    b.node.is_some()
        && !matches!(
            b.kind,
            BoxKind::Text(_) | BoxKind::ListMarker(_) | BoxKind::LineBox
        )
}

fn is_positioned(b: &LayoutBox) -> bool {
    is_element_box(b) && b.style.position.is_positioned()
}

/// Whether `b`, a child of a box of kind `parent`, forms a stacking
/// context: a positioned box or a flex item with an integer `z-index`;
/// any `fixed` or `sticky` box (CSS Positioned Layout 3 §3.1), so that
/// everything inside a fixed box stays with it when the page scrolls; and
/// a box with `opacity` below 1, a `clip-path`, or a transform.
fn forms_context(b: &LayoutBox, parent: &BoxKind) -> bool {
    use luma_style::Position;
    if !is_element_box(b) {
        return false;
    }
    let flex_item = matches!(
        parent,
        BoxKind::Flex | BoxKind::InlineFlex | BoxKind::Grid | BoxKind::InlineGrid
    );
    let z = b.style.z_index.is_some() && (flex_item || b.style.position.is_positioned());
    z || matches!(b.style.position, Position::Fixed | Position::Sticky)
        || b.style.opacity < 1.0
        || !b.style.filter.is_empty()
        || b.style.clip_path != ClipPath::None
        || b.style.has_transform()
        || !b.style.mask_image.is_empty()
}

/// A clip that applies to descendants, with whether a positioned box lies
/// between the clipping box (inclusive) and the current one, so that an
/// absolutely positioned descendant's containing block is inside it.
#[derive(Debug, Clone)]
struct ClipEntry {
    clip: Clip,
    contains_positioned: bool,
}

/// The ancestor clips that apply to box `b`: a fixed box escapes them
/// all (its containing block is the viewport); an absolutely positioned
/// box escapes those whose box doesn't contain its containing block.
fn clips_for(chain: &[ClipEntry], b: &LayoutBox) -> Vec<Clip> {
    use luma_style::Position;
    match b.style.position {
        Position::Fixed if is_element_box(b) => Vec::new(),
        Position::Absolute if is_element_box(b) => chain
            .iter()
            .filter(|e| e.contains_positioned)
            .map(|e| e.clip.clone())
            .collect(),
        _ => chain.iter().map(|e| e.clip.clone()).collect(),
    }
}

/// The `overflow` clip of `b`'s descendants: its padding box, along the
/// axes that clip.
fn overflow_clip(b: &LayoutBox) -> Option<Clip> {
    if !is_element_box(b) || !b.style.clips_overflow() {
        return None;
    }
    const FAR: f32 = 1.0e6;
    let p = b.padding_rect();
    let (x, width) = if b.style.overflow_x.clips() {
        (p.x, p.width)
    } else {
        (-FAR, 2.0 * FAR)
    };
    let (y, height) = if b.style.overflow_y.clips() {
        (p.y, p.height)
    } else {
        (-FAR, 2.0 * FAR)
    };
    Some(Clip::Rect(Rect::new(x, y, width, height)))
}

/// The clips of `b` itself and its descendants: `clip-path`, and the
/// legacy `clip` of an absolutely positioned box.
fn own_clips(b: &LayoutBox) -> Vec<Clip> {
    let mut out = Vec::new();
    if !is_element_box(b) {
        return out;
    }
    let r = b.border_rect();
    if b.style.position.is_out_of_flow()
        && let Some(c) = b.style.clip
    {
        let left = c.left.unwrap_or(0.0);
        let top = c.top.unwrap_or(0.0);
        let right = c.right.unwrap_or(r.width);
        let bottom = c.bottom.unwrap_or(r.height);
        out.push(Clip::Rect(Rect::new(
            r.x + left,
            r.y + top,
            (right - left).max(0.0),
            (bottom - top).max(0.0),
        )));
    }
    if let Some(c) = shape_clip(&b.style.clip_path, r) {
        out.push(c);
    }
    out
}

/// A `clip-path` basic shape resolved against border box `r`.
fn shape_clip(path: &ClipPath, r: Rect) -> Option<Clip> {
    let x = |l: LengthPct| r.x + l.resolve(r.width);
    let y = |l: LengthPct| r.y + l.resolve(r.height);
    let side_distances = |cx: f32, cy: f32| {
        [
            (cx - r.x).abs(),
            (r.right() - cx).abs(),
            (cy - r.y).abs(),
            (r.bottom() - cy).abs(),
        ]
    };
    Some(match path {
        ClipPath::None => return None,
        ClipPath::InsetRound(e, radii) => {
            let left = e.left.resolve(r.width);
            let right = e.right.resolve(r.width);
            let top = e.top.resolve(r.height);
            let bottom = e.bottom.resolve(r.height);
            let rect = Rect::new(
                r.x + left,
                r.y + top,
                (r.width - left - right).max(0.0),
                (r.height - top - bottom).max(0.0),
            );
            // Horizontal radii are of the width, vertical of the height;
            // radii larger than the rectangle allows shrink together.
            let h = radii.map(|l| l.resolve(rect.width).max(0.0));
            let v = radii.map(|l| l.resolve(rect.height).max(0.0));
            let sums = [h[0] + h[1], h[2] + h[3], v[0] + v[3], v[1] + v[2]];
            let limits = [rect.width, rect.width, rect.height, rect.height];
            let f = sums
                .iter()
                .zip(limits)
                .filter(|(s, _)| **s > 0.0)
                .map(|(s, l)| l / s)
                .fold(1.0f32, f32::min);
            let c = |i: usize| (h[i] * f, v[i] * f);
            let radii = Radii {
                top_left: c(0),
                top_right: c(1),
                bottom_right: c(2),
                bottom_left: c(3),
            };
            if is_square(&radii) {
                Clip::Rect(rect)
            } else {
                Clip::RoundedRect(rect, radii)
            }
        }
        ClipPath::Inset(e) => {
            let left = e.left.resolve(r.width);
            let right = e.right.resolve(r.width);
            let top = e.top.resolve(r.height);
            let bottom = e.bottom.resolve(r.height);
            Clip::Rect(Rect::new(
                r.x + left,
                r.y + top,
                (r.width - left - right).max(0.0),
                (r.height - top - bottom).max(0.0),
            ))
        }
        ClipPath::Circle { radius, center } => {
            let (cx, cy) = (x(center.0), y(center.1));
            let d = side_distances(cx, cy);
            let radius = match radius {
                ShapeRadius::ClosestSide => d.into_iter().fold(f32::INFINITY, f32::min),
                ShapeRadius::FarthestSide => d.into_iter().fold(0.0, f32::max),
                ShapeRadius::Length(l) => {
                    l.resolve((r.width.powi(2) + r.height.powi(2)).sqrt() / 2f32.sqrt())
                }
            };
            Clip::Ellipse {
                center: (cx, cy),
                radii: (radius.max(0.0), radius.max(0.0)),
            }
        }
        ClipPath::Ellipse { radii, center } => {
            let (cx, cy) = (x(center.0), y(center.1));
            let d = side_distances(cx, cy);
            let rx = match radii.0 {
                ShapeRadius::ClosestSide => d[0].min(d[1]),
                ShapeRadius::FarthestSide => d[0].max(d[1]),
                ShapeRadius::Length(l) => l.resolve(r.width),
            };
            let ry = match radii.1 {
                ShapeRadius::ClosestSide => d[2].min(d[3]),
                ShapeRadius::FarthestSide => d[2].max(d[3]),
                ShapeRadius::Length(l) => l.resolve(r.height),
            };
            Clip::Ellipse {
                center: (cx, cy),
                radii: (rx.max(0.0), ry.max(0.0)),
            }
        }
        ClipPath::Polygon(points) => {
            Clip::Polygon(points.iter().map(|&(px, py)| (x(px), y(py))).collect())
        }
    })
}

/// What a stacking context paints after its in-flow content, collected
/// from its descendants, each with the ancestor clips that apply to it.
#[derive(Default)]
struct Layers {
    negative: Vec<(i32, LayoutBoxId, Vec<Clip>)>,
    /// Positioned boxes with `z-index: auto` (`false`) or contexts with
    /// `z-index: 0` (`true`), in tree order.
    zero: Vec<(LayoutBoxId, bool, Vec<Clip>)>,
    positive: Vec<(i32, LayoutBoxId, Vec<Clip>)>,
}

impl Builder<'_> {
    /// Paint the stacking context rooted at `id`, inside ancestor `clips`.
    fn context(&mut self, id: LayoutBoxId, clips: &[Clip]) {
        let b = self.tree.get(id);
        // Fully transparent: nothing of it shows (or can be hit).
        if is_element_box(b) && b.style.opacity <= 0.0 {
            return;
        }
        let r = b.border_rect();
        let matrix = if is_element_box(b) {
            b.style.transform_matrix((r.x, r.y, r.width, r.height))
        } else {
            None
        };
        // A transform that flattens the box to nothing hides it.
        if matrix.is_some_and(|m| m.invert().is_none()) {
            return;
        }
        let fixed = self.enter(id);
        self.push_clips(clips);
        if let Some(m) = matrix {
            self.out.push(DisplayItem::PushTransform {
                bounds: self.subtree_bounds(id),
                matrix: m.m,
            });
            self.transform_depth += 1;
            let outer = self
                .transforms
                .last()
                .copied()
                .unwrap_or(luma_style::Affine::IDENTITY);
            self.transforms.push(outer.then_apply(&m));
        }
        let masked = is_element_box(b) && !b.style.mask_image.is_empty();
        if masked {
            self.out.push(DisplayItem::PushMask {
                bounds: self.subtree_bounds(id),
            });
        }
        let opacity = b.style.opacity;
        let filter = &b.style.filter;
        let layered = is_element_box(b) && (opacity < 1.0 || !filter.is_empty());
        if layered {
            // Blurs and shadows spread past what they are made of.
            let spread = filter.iter().fold(0.0, |sum, f| match f {
                Filter::Blur(sigma) => sum + sigma * 3.0,
                Filter::DropShadow(s) => sum + s.x.abs().max(s.y.abs()) + s.blur * 1.5,
                Filter::Color(_) | Filter::Opacity(_) => sum,
            });
            let spread = Edges::all(spread.min(1.0e4));
            self.out.push(DisplayItem::PushLayer {
                bounds: self.subtree_bounds(id).outset(&spread),
                opacity,
                filter: filter.clone(),
            });
        }
        let own = own_clips(b);
        self.push_clips(&own);

        let mut decorations = Decorations::default();
        self.paint_box(id, &mut decorations);
        let mut layers = Layers::default();
        let mut chain = Vec::new();
        if let Some(clip) = self.needed_overflow_clip(id) {
            chain.push(ClipEntry {
                clip,
                contains_positioned: is_positioned(b) || b.style.has_transform(),
            });
        }
        self.collect(id, &mut chain, &mut layers);
        layers.negative.sort_by_key(|(z, ..)| *z);
        layers.positive.sort_by_key(|(z, ..)| *z);
        for (_, c, clips) in &layers.negative {
            self.context(*c, clips);
        }
        self.flow_inside(id, &decorations);
        for (c, is_context, clips) in &layers.zero {
            if *is_context {
                self.context(*c, clips);
            } else {
                self.pseudo_context(*c, clips);
            }
        }
        for (_, c, clips) in &layers.positive {
            self.context(*c, clips);
        }
        self.push_outline(b);

        self.pop_clips(own.len());
        if layered {
            self.out.push(DisplayItem::PopLayer);
        }
        if masked {
            self.out.push(DisplayItem::MaskImage);
            // The mask is drawn like a background layer of the border box.
            let mut as_background = (*b.style).clone();
            as_background.background_image = Arc::new(b.style.mask_image[..1].to_vec());
            as_background.background_repeat = b.style.mask_repeat.clone();
            as_background.background_position = b.style.mask_position.clone();
            as_background.background_size = if b.style.mask_size.is_empty() {
                Arc::new(vec![BackgroundSize::Explicit(None, None)])
            } else {
                b.style.mask_size.clone()
            };
            let square = Corners::all((0.0, 0.0));
            self.push_background_layer(b, &as_background, 0, b.border_rect(), square);
            self.out.push(DisplayItem::PopMask);
        }
        if matrix.is_some() {
            self.out.push(DisplayItem::PopTransform);
            self.transform_depth -= 1;
            self.transforms.pop();
        }
        self.pop_clips(clips.len());
        self.leave(fixed);
    }

    /// A positioned box with `z-index: auto`: painted like a context, but
    /// its positioned descendants belong to the enclosing one.
    fn pseudo_context(&mut self, id: LayoutBoxId, clips: &[Clip]) {
        let fixed = self.enter(id);
        self.push_clips(clips);
        let own = own_clips(self.tree.get(id));
        self.push_clips(&own);
        let mut decorations = Decorations::default();
        self.paint_box(id, &mut decorations);
        self.flow_inside(id, &decorations);
        self.push_outline(self.tree.get(id));
        self.pop_clips(own.len());
        self.pop_clips(clips.len());
        self.leave(fixed);
    }

    fn push_clips(&mut self, clips: &[Clip]) {
        for clip in clips {
            self.out.push(DisplayItem::PushClip { clip: clip.clone() });
        }
    }

    fn pop_clips(&mut self, n: usize) {
        for _ in 0..n {
            self.out.push(DisplayItem::PopClip);
        }
    }

    /// `id`'s overflow clip, unless nothing inside could paint outside it:
    /// clips cost an offscreen layer each when painting.
    fn needed_overflow_clip(&self, id: LayoutBoxId) -> Option<Clip> {
        let b = self.tree.get(id);
        let clip = overflow_clip(b)?;
        let Clip::Rect(r) = &clip else {
            return Some(clip);
        };
        let mut inside = true;
        for &c in &b.children {
            // Transforms paint outside their boxes.
            if self
                .tree
                .pre_order(c)
                .iter()
                .any(|&d| self.tree.get(d).style.has_transform())
            {
                return Some(clip);
            }
            let s = self.subtree_bounds(c);
            if s.width > 0.0
                && s.height > 0.0
                && (s.x < r.x || s.y < r.y || s.right() > r.right() || s.bottom() > r.bottom())
            {
                inside = false;
                break;
            }
        }
        (!inside).then_some(clip)
    }

    /// The area `id`'s subtree can paint: the union of its border boxes,
    /// grown by their outlines and outer shadows.
    fn subtree_bounds(&self, id: LayoutBoxId) -> Rect {
        let mut bounds: Option<Rect> = None;
        for d in self.tree.pre_order(id) {
            let b = self.tree.get(d);
            let mut grow = 0.0f32;
            if b.style.outline_width > 0.0 {
                grow = grow.max(b.style.outline_width + b.style.outline_offset.max(0.0));
            }
            for s in b.style.box_shadow.iter().filter(|s| !s.inset) {
                grow = grow.max(s.x.abs().max(s.y.abs()) + s.blur * 2.0 + s.spread);
            }
            let grow = if grow.is_finite() {
                grow.min(1.0e4)
            } else {
                0.0
            };
            let r = b.border_rect().outset(&Edges::all(grow));
            bounds = Some(match bounds {
                None => r,
                Some(b) => {
                    let x = b.x.min(r.x);
                    let y = b.y.min(r.y);
                    Rect::new(
                        x,
                        y,
                        b.right().max(r.right()) - x,
                        b.bottom().max(r.bottom()) - y,
                    )
                }
            });
        }
        bounds.unwrap_or_default()
    }

    fn enter(&mut self, id: LayoutBoxId) -> bool {
        let b = self.tree.get(id);
        // Inside a transform, a fixed box is held by the transformed box.
        let fixed = is_element_box(b)
            && b.style.position == luma_style::Position::Fixed
            && self.transform_depth == 0;
        if fixed {
            self.out.push(DisplayItem::PushFixed);
            self.fixed_depth += 1;
        }
        fixed
    }

    fn leave(&mut self, fixed: bool) {
        if fixed {
            self.out.push(DisplayItem::PopFixed);
            self.fixed_depth -= 1;
        }
    }

    /// Gather the stacking layers among the descendants of `id`, not
    /// looking inside nested contexts. `chain` holds the clips of the
    /// boxes between the context root and `id`'s children.
    fn collect(&self, id: LayoutBoxId, chain: &mut Vec<ClipEntry>, layers: &mut Layers) {
        let parent = self.tree.get(id);
        for &c in &parent.children {
            let b = self.tree.get(c);
            if forms_context(b, &parent.kind) {
                let clips = clips_for(chain, b);
                match b.style.z_index.unwrap_or(0) {
                    z if z < 0 => layers.negative.push((z, c, clips)),
                    0 => layers.zero.push((c, true, clips)),
                    z => layers.positive.push((z, c, clips)),
                }
                continue;
            }
            let positioned = is_positioned(b);
            if positioned {
                layers.zero.push((c, false, clips_for(chain, b)));
            }
            // Descend with this box's clips added; a positioned box can
            // contain absolutely positioned descendants, so every clip
            // above it now contains their containing blocks.
            let saved = chain.len();
            let saved_flags: Vec<bool> = chain.iter().map(|e| e.contains_positioned).collect();
            if positioned {
                for e in chain.iter_mut() {
                    e.contains_positioned = true;
                }
                for clip in own_clips(b) {
                    chain.push(ClipEntry {
                        clip,
                        contains_positioned: true,
                    });
                }
            }
            if let Some(clip) = self.needed_overflow_clip(c) {
                chain.push(ClipEntry {
                    clip,
                    contains_positioned: positioned,
                });
            }
            self.collect(c, chain, layers);
            chain.truncate(saved);
            for (e, f) in chain.iter_mut().zip(saved_flags) {
                e.contains_positioned = f;
            }
        }
    }

    /// Paint the in-flow descendants of `id` inside its overflow clip.
    fn flow_inside(&mut self, id: LayoutBoxId, decorations: &Decorations) {
        let clip = self.needed_overflow_clip(id);
        if let Some(clip) = &clip {
            self.out.push(DisplayItem::PushClip { clip: clip.clone() });
        }
        self.flow(id, decorations);
        if clip.is_some() {
            self.out.push(DisplayItem::PopClip);
        }
    }

    /// Paint the in-flow, non-positioned descendants of `id` in tree
    /// order.
    fn flow(&mut self, id: LayoutBoxId, inherited: &Decorations) {
        let parent = self.tree.get(id);
        for &c in &parent.children {
            let b = self.tree.get(c);
            if is_positioned(b) || forms_context(b, &parent.kind) {
                continue;
            }
            let mut decorations = *inherited;
            self.paint_box(c, &mut decorations);
            self.flow_inside(c, &decorations);
            self.push_outline(self.tree.get(c));
        }
    }

    /// Paint one box's own background, borders, text or image, updating
    /// the decorations its descendants inherit. Hidden boxes paint
    /// nothing (their children may still be visible).
    fn paint_box(&mut self, id: LayoutBoxId, decorations: &mut Decorations) {
        let b = self.tree.get(id);
        if !b.style.visibility.is_visible() {
            return;
        }
        self.order.push(PaintedBox {
            id,
            fixed: self.fixed_depth > 0,
            // A singular combination can't be hit (nothing is painted).
            to_local: self.transforms.last().map(|m| {
                m.invert()
                    .unwrap_or(luma_style::Affine::new([0.0, 0.0, 0.0, 0.0, -1e30, -1e30]))
            }),
        });
        match &b.kind {
            BoxKind::Block
            | BoxKind::Flex
            | BoxKind::Grid
            | BoxKind::Inline
            | BoxKind::InlineBlock
            | BoxKind::InlineFlex
            | BoxKind::InlineGrid
                if b.node.is_some() =>
            {
                // Decorations are not propagated into atomic inlines.
                if matches!(
                    b.kind,
                    BoxKind::InlineBlock | BoxKind::InlineFlex | BoxKind::InlineGrid
                ) {
                    *decorations = Decorations::default();
                }
                *decorations = decorations.add(b);
                self.push_box_decorations(id, b);
            }
            BoxKind::Image(image) => {
                self.push_box_decorations(id, b);
                if !b.content.is_empty() {
                    // The picture follows the rounded content edge.
                    let radii = inner_radii(&box_radii(b), &edges_sum(b.border, b.padding));
                    let rounded = !is_square(&radii);
                    if rounded {
                        self.out.push(DisplayItem::PushClip {
                            clip: Clip::RoundedRect(b.content, radii),
                        });
                    }
                    self.out.push(DisplayItem::Image {
                        rect: b.content,
                        image: image.clone(),
                    });
                    if rounded {
                        self.out.push(DisplayItem::PopClip);
                    }
                }
            }
            BoxKind::Text(t) => {
                self.push_text(b, t);
                self.push_decorations(b, t, decorations);
            }
            BoxKind::ListMarker(t) => self.push_text(b, t),
            // Anonymous blocks, line boxes, and anything without an element
            // carry an inherited style but paint nothing of their own.
            _ => {}
        }
    }

    /// A box's shadows, background colour and layers, and border, in
    /// that order (CSS Backgrounds 3 §2.3).
    fn push_box_decorations(&mut self, id: LayoutBoxId, b: &LayoutBox) {
        let style = &b.style;
        let border_box = b.border_rect();
        let radii = box_radii(b);
        let padding_radii = inner_radii(&radii, &b.border);
        // The backdrop is blurred before anything of the box is painted.
        if style.backdrop_blur > 0.0 && !border_box.is_empty() {
            self.out.push(DisplayItem::BackdropBlur {
                rect: border_box,
                radii,
                sigma: style.backdrop_blur,
            });
        }
        let shadows = &style.box_shadow;
        for s in shadows.iter().rev().filter(|s| !s.inset) {
            if s.color.a != 0 {
                self.out.push(DisplayItem::BoxShadow {
                    rect: border_box,
                    radii,
                    offset: (s.x, s.y),
                    blur: s.blur,
                    spread: s.spread,
                    color: s.color,
                    inset: false,
                });
            }
        }
        // `background-clip: text` draws the background through a mask of
        // the element's glyphs (geometry as for the border box).
        let text_clip = style.background_clip.contains(&BackgroundClip::Text);
        if text_clip {
            self.out.push(DisplayItem::PushMask { bounds: border_box });
        }
        // The colour is clipped like the last layer.
        let clip_of = |c: BackgroundClip| -> (Rect, Radii) {
            match c {
                BackgroundClip::BorderBox | BackgroundClip::Text => (border_box, radii),
                BackgroundClip::PaddingBox => (b.padding_rect(), padding_radii),
                BackgroundClip::ContentBox => (
                    b.content,
                    inner_radii(&radii, &edges_sum(b.border, b.padding)),
                ),
            }
        };
        let layer_count = style.background_image.len();
        let clip_at = |i: usize| {
            let clips = &style.background_clip;
            clips
                .get(i % clips.len().max(1))
                .copied()
                .unwrap_or(BackgroundClip::BorderBox)
        };
        if self.skip_background != Some(id) && style.background_color.a != 0 {
            let (rect, r) = clip_of(clip_at(layer_count.saturating_sub(1)));
            if is_square(&r) {
                push_rect(&mut self.out, rect, style.background_color);
            } else if !rect.is_empty() {
                self.out.push(DisplayItem::RoundedRect {
                    rect,
                    radii: r,
                    color: style.background_color,
                });
            }
        }
        for i in (0..layer_count).rev() {
            let (clip, clip_radii) = clip_of(clip_at(i));
            self.push_background_layer(b, style, i, clip, clip_radii);
        }
        if text_clip {
            self.out.push(DisplayItem::MaskImage);
            self.push_text_mask(id);
            self.out.push(DisplayItem::PopMask);
        }
        for s in shadows.iter().rev().filter(|s| s.inset) {
            if s.color.a != 0 {
                self.out.push(DisplayItem::BoxShadow {
                    rect: b.padding_rect(),
                    radii: padding_radii,
                    offset: (s.x, s.y),
                    blur: s.blur,
                    spread: s.spread,
                    color: s.color,
                    inset: true,
                });
            }
        }
        self.push_border(b);
    }

    /// Background layer `i`: sized and positioned in the padding box,
    /// tiled per `background-repeat`, clipped to `clip`.
    fn push_background_layer(
        &mut self,
        b: &LayoutBox,
        style: &ComputedStyle,
        i: usize,
        clip: Rect,
        clip_radii: Radii,
    ) {
        let area = b.padding_rect();
        let cycle = |n: usize| i % n.max(1);
        let size = style
            .background_size
            .get(cycle(style.background_size.len()))
            .copied()
            .unwrap_or(BackgroundSize::Explicit(None, None));
        let repeat = style
            .background_repeat
            .get(cycle(style.background_repeat.len()))
            .copied()
            .unwrap_or((Repeat::Repeat, Repeat::Repeat));
        let position = style
            .background_position
            .get(cycle(style.background_position.len()))
            .copied()
            .unwrap_or((LengthPct::Percent(0.0), LengthPct::Percent(0.0)));
        let repeat = (repeat.0 == Repeat::Repeat, repeat.1 == Repeat::Repeat);
        let image = &style.background_image[i];
        // The image's natural size, if it has one.
        let (natural, img) = match image {
            BackgroundImage::Url(url) => match (self.images)(url) {
                Some(img) => {
                    let n = img.intrinsic();
                    ((n.width, n.height, n.ratio), Some(img))
                }
                None => return,
            },
            BackgroundImage::None => return,
            _ => ((None, None, None), None),
        };
        let (w, h) = tile_size(size, area, natural);
        if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
            return;
        }
        let x = area.x + position.0.resolve(area.width - w);
        let y = area.y + position.1.resolve(area.height - h);
        let tile = Rect::new(x, y, w, h);
        match (image, img) {
            (_, Some(image)) => self.out.push(DisplayItem::BackgroundImage {
                image,
                tile,
                repeat,
                clip,
                radii: clip_radii,
            }),
            (BackgroundImage::Linear { .. } | BackgroundImage::Radial { .. }, None) => {
                if let Some(gradient) = gradient_in(image, tile) {
                    self.out.push(DisplayItem::Gradient {
                        tile,
                        repeat,
                        clip,
                        radii: clip_radii,
                        gradient,
                    });
                }
            }
            _ => {}
        }
    }

    /// The outline of `b`, outside its border box.
    fn push_outline(&mut self, b: &LayoutBox) {
        let s = &b.style;
        if !is_element_box(b) || s.outline_width <= 0.0 || !s.visibility.is_visible() {
            return;
        }
        let grow = s.outline_width + s.outline_offset;
        let rect = b.border_rect().outset(&Edges::all(grow));
        if rect.is_empty() {
            return;
        }
        let r = box_radii(b);
        let grown = |(h, v): (f32, f32)| {
            if h > 0.0 && v > 0.0 {
                ((h + grow).max(0.0), (v + grow).max(0.0))
            } else {
                (0.0, 0.0)
            }
        };
        self.out.push(DisplayItem::Border {
            rect,
            radii: Corners {
                top_left: grown(r.top_left),
                top_right: grown(r.top_right),
                bottom_right: grown(r.bottom_right),
                bottom_left: grown(r.bottom_left),
            },
            widths: Edges::all(s.outline_width),
            colors: Edges::all(s.outline_color),
            styles: Edges::all(s.outline_style),
        });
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
                radii: box_radii(b),
                widths,
                colors,
                styles,
            });
        }
    }

    /// The glyphs of every text fragment inside `id`, opaque, for a
    /// `background-clip: text` mask.
    fn push_text_mask(&mut self, id: LayoutBoxId) {
        for d in self.tree.pre_order(id) {
            let b = self.tree.get(d);
            if let BoxKind::Text(t) = &b.kind
                && b.style.visibility.is_visible()
                && !t.run.glyphs.is_empty()
            {
                self.out.push(DisplayItem::Text {
                    origin: (b.content.x, t.baseline),
                    run: t.run.clone(),
                    font: t.font,
                    size: b.style.font_size,
                    color: Color::BLACK,
                });
            }
        }
    }

    fn push_text(&mut self, b: &LayoutBox, t: &TextFragment) {
        // `-webkit-text-fill-color` paints the glyphs instead of `color`.
        let color = b.style.text_fill_color.unwrap_or(b.style.color);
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
        // `underline_offset` is the distance down to the line's top edge;
        // `text-underline-offset` measures from the baseline instead.
        let offset = b.style.text_underline_offset.unwrap_or(m.underline_offset);
        line(t.baseline + offset + thickness / 2.0, d.underline);
        line(t.baseline - m.ascent + thickness / 2.0, d.overline);
        line(t.baseline - m.x_height / 2.0, d.line_through);
    }
}

/// The used corner radii of `b`'s border box: percentages resolved, and
/// all scaled down together when adjacent radii would overlap (CSS
/// Backgrounds 3 §5.5).
fn box_radii(b: &LayoutBox) -> Radii {
    let r = b.border_rect();
    let br = &b.style.border_radius;
    let corner = |c: luma_style::Radius<LengthPct>| {
        let h = c.h.resolve(r.width).max(0.0);
        let v = c.v.resolve(r.height).max(0.0);
        if h > 0.0 && v > 0.0 {
            (h, v)
        } else {
            (0.0, 0.0)
        }
    };
    let mut radii = Corners {
        top_left: corner(br.top_left),
        top_right: corner(br.top_right),
        bottom_right: corner(br.bottom_right),
        bottom_left: corner(br.bottom_left),
    };
    let ratio = |side: f32, a: f32, b: f32| if a + b > side { side / (a + b) } else { 1.0 };
    let f = ratio(r.width, radii.top_left.0, radii.top_right.0)
        .min(ratio(r.width, radii.bottom_left.0, radii.bottom_right.0))
        .min(ratio(r.height, radii.top_left.1, radii.bottom_left.1))
        .min(ratio(r.height, radii.top_right.1, radii.bottom_right.1));
    if f < 1.0 && f.is_finite() {
        for c in [
            &mut radii.top_left,
            &mut radii.top_right,
            &mut radii.bottom_right,
            &mut radii.bottom_left,
        ] {
            *c = (c.0 * f, c.1 * f);
        }
    }
    radii
}

fn edges_sum(a: Edges<f32>, b: Edges<f32>) -> Edges<f32> {
    Edges {
        top: a.top + b.top,
        right: a.right + b.right,
        bottom: a.bottom + b.bottom,
        left: a.left + b.left,
    }
}

/// Radii of an edge `inset` inside one with `r` (CSS Backgrounds 3
/// §5.2): each radius shrinks by the adjacent widths.
fn inner_radii(r: &Radii, inset: &Edges<f32>) -> Radii {
    let shrink = |(h, v): (f32, f32), x: f32, y: f32| {
        let (h, v) = ((h - x).max(0.0), (v - y).max(0.0));
        if h > 0.0 && v > 0.0 {
            (h, v)
        } else {
            (0.0, 0.0)
        }
    };
    Corners {
        top_left: shrink(r.top_left, inset.left, inset.top),
        top_right: shrink(r.top_right, inset.right, inset.top),
        bottom_right: shrink(r.bottom_right, inset.right, inset.bottom),
        bottom_left: shrink(r.bottom_left, inset.left, inset.bottom),
    }
}

/// CSS Backgrounds 3 §3.9: a layer's tile size in `area`, from
/// `background-size` and the image's natural `(width, height, ratio)`
/// (all `None` for gradients, which fill the area).
fn tile_size(
    size: BackgroundSize<LengthPct>,
    area: Rect,
    natural: (Option<f32>, Option<f32>, Option<f32>),
) -> (f32, f32) {
    let (nw, nh, ratio) = natural;
    let ratio = ratio
        .or_else(|| Some(nw? / nh?))
        .filter(|r| r.is_finite() && *r > 0.0);
    match size {
        BackgroundSize::Cover | BackgroundSize::Contain => match ratio {
            Some(r) => {
                let by_width = (area.width, area.width / r);
                let by_height = (area.height * r, area.height);
                let cover = size == BackgroundSize::Cover;
                if (by_width.1 >= area.height) == cover {
                    by_width
                } else {
                    by_height
                }
            }
            None => (area.width, area.height),
        },
        BackgroundSize::Explicit(w, h) => {
            let w = w.map(|l| l.resolve(area.width).max(0.0));
            let h = h.map(|l| l.resolve(area.height).max(0.0));
            match (w, h) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => (w, ratio.map_or(nh.unwrap_or(area.height), |r| w / r)),
                (None, Some(h)) => (ratio.map_or(nw.unwrap_or(area.width), |r| h * r), h),
                (None, None) => match (nw, nh, ratio) {
                    (Some(w), Some(h), _) => (w, h),
                    (Some(w), None, Some(r)) => (w, w / r),
                    (None, Some(h), Some(r)) => (h * r, h),
                    (None, None, Some(r)) => {
                        // Contain-like within the area.
                        tile_size(BackgroundSize::Contain, area, (None, None, Some(r)))
                    }
                    _ => (area.width, area.height),
                },
            }
        }
    }
}

/// Resolve stops along a line `length` long: missing positions are spread
/// evenly, and each is at least the previous one (CSS Images 3 §3.5.1).
fn resolve_stops(stops: &[ColorStop<LengthPct, Color>], length: f32) -> Vec<(f32, Color)> {
    let n = stops.len();
    let mut pos: Vec<Option<f32>> = stops
        .iter()
        .map(|s| s.position.map(|p| p.resolve(length)))
        .collect();
    if let Some(first) = pos.first_mut() {
        first.get_or_insert(0.0);
    }
    if let Some(last) = pos.last_mut() {
        last.get_or_insert(length);
    }
    let mut max = f32::NEG_INFINITY;
    for p in pos.iter_mut().flatten() {
        *p = p.max(max);
        max = *p;
    }
    let mut i = 0;
    while i < n {
        if pos[i].is_none() {
            let start = i - 1;
            let mut end = i;
            while pos[end].is_none() {
                end += 1;
            }
            let (a, b) = (pos[start].unwrap_or(0.0), pos[end].unwrap_or(length));
            let span = (end - start) as f32;
            for (k, p) in pos.iter_mut().enumerate().take(end).skip(i) {
                *p = Some(a + (b - a) * (k - start) as f32 / span);
            }
            i = end;
        }
        i += 1;
    }
    stops
        .iter()
        .zip(pos)
        .map(|(s, p)| (p.unwrap_or(0.0), s.color))
        .collect()
}

/// A gradient image laid out in `tile` (CSS Images 3 §3.1, §3.2).
fn gradient_in(image: &BackgroundImage<LengthPct, Color>, tile: Rect) -> Option<Gradient> {
    let (w, h) = (tile.width, tile.height);
    let center = (tile.x + w / 2.0, tile.y + h / 2.0);
    match image {
        BackgroundImage::Linear {
            direction,
            stops,
            repeating,
        } => {
            let angle = match *direction {
                GradientDirection::Angle(a) => a,
                GradientDirection::ToCorner(hs, vs) => {
                    f32::atan2(f32::from(hs) * h, -f32::from(vs) * w).to_degrees()
                }
            };
            let (sin, cos) = angle.to_radians().sin_cos();
            let length = (w * sin).abs() + (h * cos).abs();
            let dir = (sin, -cos);
            let start = (
                center.0 - dir.0 * length / 2.0,
                center.1 - dir.1 * length / 2.0,
            );
            let end = (
                center.0 + dir.0 * length / 2.0,
                center.1 + dir.1 * length / 2.0,
            );
            Some(Gradient::Linear {
                start,
                end,
                stops: resolve_stops(stops, length),
                repeating: *repeating,
            })
        }
        BackgroundImage::Radial {
            circle,
            extent,
            center: c,
            stops,
            repeating,
        } => {
            let cx = c.0.resolve(w);
            let cy = c.1.resolve(h);
            let (dx0, dx1, dy0, dy1) = (cx.abs(), (w - cx).abs(), cy.abs(), (h - cy).abs());
            let corners = [(dx0, dy0), (dx1, dy0), (dx0, dy1), (dx1, dy1)];
            let dist = |(x, y): (f32, f32)| (x * x + y * y).sqrt();
            let (rx, ry) = match (extent, circle) {
                (RadialExtent::Radii(a, b), _) => (a.resolve(w), b.resolve(h)),
                (RadialExtent::ClosestSide, true) => {
                    let r = dx0.min(dx1).min(dy0).min(dy1);
                    (r, r)
                }
                (RadialExtent::FarthestSide, true) => {
                    let r = dx0.max(dx1).max(dy0).max(dy1);
                    (r, r)
                }
                (RadialExtent::ClosestCorner, true) => {
                    let r = corners
                        .iter()
                        .map(|&c| dist(c))
                        .fold(f32::INFINITY, f32::min);
                    (r, r)
                }
                (RadialExtent::FarthestCorner, true) => {
                    let r = corners.iter().map(|&c| dist(c)).fold(0.0, f32::max);
                    (r, r)
                }
                (RadialExtent::ClosestSide, false) => (dx0.min(dx1), dy0.min(dy1)),
                (RadialExtent::FarthestSide, false) => (dx0.max(dx1), dy0.max(dy1)),
                (RadialExtent::ClosestCorner, false) => {
                    let s = std::f32::consts::SQRT_2;
                    (dx0.min(dx1) * s, dy0.min(dy1) * s)
                }
                (RadialExtent::FarthestCorner, false) => {
                    let s = std::f32::consts::SQRT_2;
                    (dx0.max(dx1) * s, dy0.max(dy1) * s)
                }
            };
            if !(rx > 0.0 && ry > 0.0) {
                return None;
            }
            Some(Gradient::Radial {
                center: (tile.x + cx, tile.y + cy),
                radii: (rx, ry),
                stops: resolve_stops(stops, rx),
                repeating: *repeating,
            })
        }
        _ => None,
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
    fn canvas_covers_horizontal_overflow() {
        let items =
            list("<html style='background:red'><body style='margin:0'><div style='width:500px'>");
        assert_eq!(
            rects(&items),
            vec![(Rect::new(0.0, 0.0, 500.0, 100.0), RED)]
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
                DisplayItem::Image { .. } => "image",
                DisplayItem::Line { .. } => "line",
                _ => "group",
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

    #[test]
    fn images_paint_after_their_background_and_border() {
        let fonts = FontContext::new();
        let doc = luma_html::parse(
            "<body style='margin:0'><img style='background:red; border:1px solid; padding:2px'>",
        );
        let img = doc
            .descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.name == "img"))
            .unwrap();
        let mut images = luma_layout::ImageMap::new();
        images.insert(
            img,
            Arc::new(ImageData::Raster(luma_image::Image {
                width: 4,
                height: 3,
                pixels: vec![255; 4 * 3 * 4],
            })),
        );
        let styles = style_document(&doc, &[], VIEWPORT);
        let tree = luma_layout::layout_with_images(&doc, &styles, &fonts, &images, VIEWPORT);
        let items = build_display_list(&tree, &fonts);
        let tail: Vec<_> = items
            .iter()
            .map(|i| match i {
                DisplayItem::Rect { .. } => "rect",
                DisplayItem::Border { .. } => "border",
                DisplayItem::Text { .. } => "text",
                DisplayItem::Image { .. } => "image",
                DisplayItem::Line { .. } => "line",
                _ => "group",
            })
            .collect();
        assert_eq!(tail, ["rect", "border", "image"]);
        let rect = items.iter().find_map(|i| match i {
            DisplayItem::Image { rect, .. } => Some(*rect),
            _ => None,
        });
        assert_eq!(
            rect.map(|r| (r.x, r.width, r.height)),
            Some((3.0, 4.0, 3.0))
        );
    }

    /// Background colours in paint order, as `r` channels (each test
    /// box's colour is `rgb(n, 0, 0)`).
    fn order(html: &str) -> Vec<u8> {
        rects(&list(html))
            .into_iter()
            .map(|(_, c)| c.r)
            .filter(|&r| r != 0 && r != 255)
            .collect()
    }

    #[test]
    fn z_index_orders_siblings() {
        let boxes = "<body style='margin:0'>\
            <div style='position:absolute; z-index:3; background:rgb(1,0,0); width:5px; height:5px'></div>\
            <div style='position:relative; background:rgb(2,0,0); height:5px'></div>\
            <div style='position:absolute; z-index:-1; background:rgb(3,0,0); width:5px; height:5px'></div>\
            <div style='background:rgb(4,0,0); height:5px'></div>\
            <div style='position:absolute; z-index:1; background:rgb(5,0,0); width:5px; height:5px'></div>\
            <div style='position:absolute; z-index:0; background:rgb(6,0,0); width:5px; height:5px'></div>\
            <div style='position:absolute; z-index:1; background:rgb(7,0,0); width:5px; height:5px'></div>";
        // Negative, in-flow, auto/0 in tree order, then positive (stable).
        assert_eq!(order(boxes), [3, 4, 2, 6, 5, 7, 1]);
    }

    #[test]
    fn nested_contexts_keep_their_children_together() {
        let html = "<body style='margin:0'>\
            <div style='position:relative; z-index:1; background:rgb(1,0,0); height:5px'>\
              <div style='position:relative; z-index:100; background:rgb(2,0,0); height:5px'></div></div>\
            <div style='position:relative; z-index:2; background:rgb(3,0,0); height:5px'></div>\
            <div style='position:relative; background:rgb(4,0,0); height:5px'>\
              <div style='position:relative; z-index:50; background:rgb(5,0,0); height:5px'></div>\
              <div style='position:relative; z-index:-5; background:rgb(6,0,0); height:5px'></div></div>";
        // The z-index:100 child can't escape its z-index:1 parent; the
        // auto-z parent's positioned children join the root context.
        assert_eq!(order(html), [6, 4, 1, 2, 3, 5]);
    }

    #[test]
    fn transforms_bracket_their_box_and_form_contexts() {
        let items = list(
            "<body style='margin:0'><div style='transform:translate(5px, 6px); \
             width:10px; height:10px; background:red'></div>\
             <div style='transform:scale(0); width:10px; height:10px; background:blue'></div>",
        );
        let push = items
            .iter()
            .position(|i| matches!(i, DisplayItem::PushTransform { matrix, .. } if matrix[4] == 5.0 && matrix[5] == 6.0))
            .expect("a transform");
        assert!(matches!(items[push + 1], DisplayItem::Rect { .. }));
        assert_eq!(items[push + 2], DisplayItem::PopTransform);
        // A singular transform hides its box.
        assert_eq!(
            items
                .iter()
                .filter(|i| matches!(i, DisplayItem::PushTransform { .. }))
                .count(),
            1
        );
        assert!(!items.iter().any(
            |i| matches!(i, DisplayItem::Rect { color, .. } if color.b == 255 && color.r == 0)
        ));
        // A transformed box paints above later non-positioned blocks, like
        // a positioned box.
        let html = "<body style='margin:0'>\
            <div style='transform:rotate(0deg); background:rgb(1,0,0); height:5px'></div>\
            <div style='margin-top:-5px; background:rgb(2,0,0); height:5px'></div>";
        assert_eq!(order(html), [2, 1]);
    }

    #[test]
    fn flex_items_with_z_index_stack_without_positioning() {
        let html = "<body style='margin:0'><div style='display:flex'>\
            <div style='z-index:2; background:rgb(1,0,0); width:5px; height:5px'></div>\
            <div style='z-index:1; background:rgb(2,0,0); width:5px; height:5px'></div>\
            <div style='background:rgb(3,0,0); width:5px; height:5px'></div></div>";
        assert_eq!(order(html), [3, 2, 1]);
    }

    #[test]
    fn fixed_boxes_are_bracketed() {
        let items = list(
            "<body style='margin:0'><div style='position:fixed; top:0; height:5px; \
             background:rgb(1,0,0)'><p style='position:relative'>x</p></div><p>y</p>",
        );
        let push = items.iter().position(|i| *i == DisplayItem::PushFixed);
        let pop = items.iter().position(|i| *i == DisplayItem::PopFixed);
        let (Some(push), Some(pop)) = (push, pop) else {
            panic!("no fixed markers: {items:?}");
        };
        assert!(push < pop);
        let fixed_texts = items[push..pop]
            .iter()
            .filter(|i| matches!(i, DisplayItem::Text { .. }))
            .count();
        assert_eq!(
            fixed_texts, 1,
            "the relative child stays inside the fixed box"
        );
    }

    #[test]
    fn hidden_boxes_paint_nothing_but_visible_children_do() {
        let html = "<body style='margin:0'><div style='visibility:hidden; background:rgb(1,0,0); height:5px'>\
            <div style='visibility:visible; background:rgb(2,0,0); height:5px'></div>\
            <div style='background:rgb(3,0,0); height:5px'></div></div>";
        assert_eq!(order(html), [2]);
    }

    #[test]
    fn opacity_makes_a_layer_and_zero_skips_the_subtree() {
        let items = list(
            "<body style='margin:0'><div style='opacity:0.5; background:rgb(1,0,0); height:5px'></div>\
             <div style='opacity:0; background:rgb(2,0,0); height:5px'>\
             <div style='position:relative; z-index:5; background:rgb(3,0,0); height:5px'></div></div>",
        );
        assert!(
            items
                .iter()
                .any(|i| matches!(i, DisplayItem::PushLayer { opacity, .. } if *opacity == 0.5))
        );
        assert!(
            !rects(&items).iter().any(|(_, c)| c.r == 2 || c.r == 3),
            "{items:?}"
        );
    }

    #[test]
    fn overflow_clips_descendants_but_not_the_box() {
        let items = list(
            "<body style='margin:0'><div style='overflow:hidden; width:50px; height:20px; \
             padding:5px; background:rgb(1,0,0)'><div style='height:100px; background:rgb(2,0,0)'></div></div>",
        );
        let own = items
            .iter()
            .position(|i| matches!(i, DisplayItem::Rect { color, .. } if color.r == 1));
        let clip = items
            .iter()
            .position(|i| matches!(i, DisplayItem::PushClip { clip: Clip::Rect(r) } if *r == Rect::new(0.0, 0.0, 60.0, 30.0)));
        let child = items
            .iter()
            .position(|i| matches!(i, DisplayItem::Rect { color, .. } if color.r == 2));
        assert!(own < clip && clip < child, "{items:?}");
    }

    #[test]
    fn absolute_descendants_escape_clips_below_their_containing_block() {
        let items = list(
            "<body style='margin:0'><div style='position:relative'>\
             <div style='overflow:hidden; height:10px'>\
             <div style='position:absolute; top:50px; height:5px; width:5px; background:rgb(1,0,0)'></div>\
             <div style='position:relative; height:5px; background:rgb(2,0,0)'></div></div></div>",
        );
        let idx = |r: u8| {
            items
                .iter()
                .position(|i| matches!(i, DisplayItem::Rect { color, .. } if color.r == r))
                .unwrap()
        };
        let clipped_at = |at: usize| {
            let pushes = items[..at]
                .iter()
                .filter(|i| matches!(i, DisplayItem::PushClip { .. }))
                .count();
            let pops = items[..at]
                .iter()
                .filter(|i| **i == DisplayItem::PopClip)
                .count();
            pushes > pops
        };
        assert!(
            !clipped_at(idx(1)),
            "absolute: its containing block is outside the clip"
        );
        assert!(clipped_at(idx(2)), "relative: clipped");
    }

    #[test]
    fn sr_only_pattern_paints_nothing() {
        let items = list(
            "<body style='margin:0'><h2 style='position:absolute; width:1px; height:1px; padding:0; \
             margin:-1px; overflow:hidden; clip:rect(0,0,0,0); white-space:nowrap; border:0'>Navigation Menu</h2>",
        );
        let raster = crate::raster::paint(&items, &FontContext::new(), 50, 20, 0.0);
        assert!(raster.pixels.chunks(4).all(|p| p == [255, 255, 255, 255]));
    }
}
