//! Resolving a styled SVG DOM into a scene: groups and paths.
//!
//! Shapes become `tiny_skia` paths here and paints become solid colours or
//! gradients, so rendering never looks at the DOM. References (`use`,
//! gradients, `clip-path`) are same-document `#id`s only; cycles are
//! detected and the total number of nodes is capped.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use luma_dom::{Document, NodeId};
use tiny_skia::{Path, PathBuilder, Rect, Transform};

use crate::geometry::{
    AspectRatio, Axis, Length, ViewBox, parse_aspect_ratio, parse_length, parse_transform,
    parse_view_box, view_box_transform,
};
use crate::number::Scanner;
use crate::path::parse_path;
use crate::style::{Color, ColorRef, FillRule, LineCap, LineJoin, Paint, Rules, SvgStyle, compute};

mod features;

/// The most scene nodes one SVG may produce. Exceeding it (typically through
/// exponential `<use>` fan-out) fails with `TooComplex`.
pub const MAX_NODES: usize = 100_000;

/// `use` and gradient reference chains longer than this are treated as
/// cycles.
const MAX_CHAIN: usize = 32;

/// A node of the scene.
#[derive(Debug, Clone)]
pub enum Node {
    /// A group: its children drawn with a transform, opacity, and clip.
    Group(Group),
    /// A filled and/or stroked path (boxed: much larger than a group).
    Path(Box<PathNode>),
    /// A raster image.
    Image(Box<ImageNode>),
}

/// A group of nodes.
#[derive(Debug, Clone)]
pub struct Group {
    /// Applied to the children.
    pub transform: Transform,
    /// Group opacity (composited once, as a layer).
    pub opacity: f32,
    /// Clipping, in the group's coordinates.
    pub clip: Option<Arc<ClipPath>>,
    /// A mask and filter, in the group's coordinates.
    pub effects: Option<Arc<Effects>>,
    /// Children in paint order.
    pub children: Vec<Node>,
}

/// The mask and filter of a group.
#[derive(Debug, Clone, Default)]
pub struct Effects {
    /// `mask`
    pub mask: Option<Mask>,
    /// `filter`
    pub filter: Option<Filter>,
}

/// A region `(x, y, width, height)`: in user units, or fractions of the
/// bounding box of what it applies to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Region {
    /// The rectangle.
    pub rect: (f32, f32, f32, f32),
    /// Whether `rect` is in `objectBoundingBox` units.
    pub bbox_units: bool,
}

/// A `<mask>`: its content's luminance times alpha scales what is drawn.
#[derive(Debug, Clone)]
pub struct Mask {
    /// The mask region; nothing outside it shows.
    pub region: Region,
    /// The content.
    pub content: Group,
    /// `maskContentUnits="objectBoundingBox"`.
    pub content_bbox_units: bool,
}

/// A `<filter>`: primitives run in order on the group's rendering.
#[derive(Debug, Clone)]
pub struct Filter {
    /// The filter region; results are clipped to it.
    pub region: Region,
    /// The primitives.
    pub primitives: Vec<Primitive>,
}

/// An input of a filter primitive.
#[derive(Debug, Clone, PartialEq)]
pub enum FilterInput {
    /// The previous primitive's result (or the source for the first).
    Previous,
    /// `SourceGraphic`
    SourceGraphic,
    /// `SourceAlpha`
    SourceAlpha,
    /// A named `result`.
    Named(String),
}

/// One filter primitive, with its inputs and result name.
#[derive(Debug, Clone)]
pub struct Primitive {
    /// What it does.
    pub kind: PrimitiveKind,
    /// `in`
    pub input: FilterInput,
    /// `in2` (for `feComposite` and `feBlend`).
    pub input2: FilterInput,
    /// `result`
    pub result: Option<String>,
}

/// The supported filter primitives. Lengths are in user units.
#[derive(Debug, Clone)]
pub enum PrimitiveKind {
    /// `feGaussianBlur stdDeviation`
    Blur(f32, f32),
    /// `feOffset dx dy`
    Offset(f32, f32),
    /// `feFlood flood-color flood-opacity`
    Flood(Color),
    /// `feMerge`: its `feMergeNode`s' inputs, bottom first.
    Merge(Vec<FilterInput>),
    /// `feComposite operator` (`arithmetic` acts as `over`).
    Composite(CompositeOp),
    /// `feDropShadow dx dy stdDeviation flood-color`
    DropShadow {
        /// Offset.
        dx: f32,
        /// Offset.
        dy: f32,
        /// Blur.
        std: (f32, f32),
        /// Shadow colour.
        color: Color,
    },
    /// `feColorMatrix`: a 4×5 matrix on unpremultiplied RGBA in 0–1.
    ColorMatrix([f32; 20]),
}

/// `feComposite` operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompositeOp {
    /// `over`
    Over,
    /// `in`
    In,
    /// `out`
    Out,
    /// `atop`
    Atop,
    /// `xor`
    Xor,
}

/// A raster image placed in user space.
#[derive(Debug, Clone)]
pub struct ImageNode {
    /// The decoded pixels (premultiplied).
    pub pixmap: Arc<tiny_skia::Pixmap>,
    /// Where the whole image is drawn, in user units.
    pub dest: Rect,
    /// The image element's viewport, which clips it.
    pub viewport: Rect,
    /// Scale with nearest-neighbour sampling.
    pub pixelated: bool,
}

/// A path with its paints, in its parent's coordinates.
#[derive(Debug, Clone)]
pub struct PathNode {
    /// The geometry.
    pub path: Path,
    /// The fill, if any.
    pub fill: Option<FillSpec>,
    /// The stroke, if any.
    pub stroke: Option<StrokeSpec>,
}

/// A paint ready to use: colour or gradient, with opacity applied.
#[derive(Debug, Clone)]
pub enum PaintSpec {
    /// A solid colour.
    Solid(Color),
    /// A linear gradient.
    Linear {
        /// Start point.
        start: (f32, f32),
        /// End point.
        end: (f32, f32),
        /// Shared gradient properties.
        common: Gradient,
    },
    /// A radial gradient.
    Radial {
        /// Focal point.
        focal: (f32, f32),
        /// Focal radius (`fr`).
        focal_radius: f32,
        /// Centre.
        center: (f32, f32),
        /// Radius.
        radius: f32,
        /// Shared gradient properties.
        common: Gradient,
    },
    /// A `<pattern>`: `tile` repeated every `rect` (in pattern space),
    /// mapped into user space by `transform`.
    Pattern {
        /// The tile's content, in pattern space.
        tile: Arc<Group>,
        /// The tile rectangle `(x, y, width, height)`.
        rect: (f32, f32, f32, f32),
        /// Pattern space to the path's user space.
        transform: Transform,
        /// Opacity applied to the tile.
        opacity: f32,
    },
}

/// Stops, spread, and the gradient's own transform.
#[derive(Debug, Clone)]
pub struct Gradient {
    /// `(offset, colour)` pairs, offsets non-decreasing in 0–1.
    pub stops: Vec<(f32, Color)>,
    /// `spreadMethod`.
    pub spread: tiny_skia::SpreadMode,
    /// Maps gradient coordinates to the path's coordinates (includes the
    /// bounding-box mapping for `objectBoundingBox` units).
    pub transform: Transform,
}

/// A fill.
#[derive(Debug, Clone)]
pub struct FillSpec {
    /// What to paint.
    pub paint: PaintSpec,
    /// `fill-rule`.
    pub rule: FillRule,
}

/// A stroke.
#[derive(Debug, Clone)]
pub struct StrokeSpec {
    /// What to paint.
    pub paint: PaintSpec,
    /// Width, caps, joins, and dashes.
    pub stroke: tiny_skia::Stroke,
}

/// A clip path: the union of its shapes, optionally clipped itself.
#[derive(Debug, Clone)]
pub struct ClipPath {
    /// `clipPathUnits="objectBoundingBox"`.
    pub bbox_units: bool,
    /// The clip path element's own `transform`.
    pub transform: Transform,
    /// The shapes whose union is the clip region.
    pub shapes: Vec<ClipShape>,
    /// A `clip-path` on the `clipPath` element itself, intersected with
    /// the region, in the same coordinates as the referencing element.
    pub clip: Option<Arc<ClipPath>>,
}

/// One shape of a clip path.
#[derive(Debug, Clone)]
pub struct ClipShape {
    /// The geometry.
    pub path: Path,
    /// The shape's transform, relative to the clip path.
    pub transform: Transform,
    /// `clip-rule`.
    pub rule: FillRule,
    /// A `clip-path` on the shape, in the shape's coordinates.
    pub clip: Option<Arc<ClipPath>>,
}

impl ClipPath {
    /// A clip to the rectangle `(x, y, w, h)`, for viewport overflow.
    fn rect(x: f32, y: f32, w: f32, h: f32) -> Option<Arc<ClipPath>> {
        let path = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h)?);
        Some(Arc::new(ClipPath {
            bbox_units: false,
            transform: Transform::identity(),
            shapes: vec![ClipShape {
                path,
                transform: Transform::identity(),
                rule: FillRule::NonZero,
                clip: None,
            }],
            clip: None,
        }))
    }
}

/// Why a scene could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneError {
    /// More than [`MAX_NODES`] nodes, or nested deeper than
    /// [`crate::xml::MAX_DEPTH`].
    TooComplex,
}

/// The root viewport: how the SVG's coordinates map onto its box.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Viewport {
    pub(crate) view_box: Option<ViewBox>,
    pub(crate) aspect: AspectRatio,
    /// Root `width`/`height` in px when given as absolute lengths.
    pub(crate) width: Option<f32>,
    pub(crate) height: Option<f32>,
}

/// What a `clip-path` reference resolves to.
enum ClipRef {
    /// No clipping: no reference, a missing target, or a reference cycle
    /// (which is ignored).
    None,
    /// Clip to this.
    Clip(Arc<ClipPath>),
    /// An empty clip path: nothing remains.
    Everything,
}

/// The state of a `clipPath` element being resolved.
#[derive(Clone)]
enum ClipState {
    Valid(Arc<ClipPath>),
    Empty,
}

/// What resolving a paint server produced.
pub(crate) enum ServerPaint {
    Paint(PaintSpec),
    /// Valid but paints nothing.
    Nothing,
    /// Unusable (no stops, degenerate bounding box, not a gradient): use
    /// the fallback.
    Invalid,
}

/// Build the scene for the `<svg>` element `root` of `doc`.
pub(crate) fn build(
    doc: &Document,
    root: NodeId,
    rules: &Rules,
    host_color: Color,
    box_size: Option<(f32, f32)>,
) -> Result<(Group, Viewport), SceneError> {
    let el = doc.element(root).expect("root is an element");
    let px = |name: &str| match el.attr(name).and_then(parse_length) {
        Some(Length::Px(v)) if v >= 0.0 => Some(v),
        _ => None,
    };
    let viewport = Viewport {
        view_box: el.attr("viewBox").and_then(parse_view_box),
        aspect: el
            .attr("preserveAspectRatio")
            .map(parse_aspect_ratio)
            .unwrap_or_default(),
        width: px("width"),
        height: px("height"),
    };
    // Percentages resolve against the viewBox, or the declared size, or
    // the default 300×150 object size.
    let size = match (viewport.view_box, viewport.width, viewport.height) {
        (Some(vb), _, _) => (vb.width, vb.height),
        (None, w, h) => {
            let (bw, bh) = box_size.unwrap_or((300.0, 150.0));
            (w.unwrap_or(bw), h.unwrap_or(bh))
        }
    };

    let mut ids = HashMap::new();
    for id in std::iter::once(root).chain(doc.descendants(root)) {
        if let Some(name) = doc
            .element(id)
            .and_then(|e| e.attr("id"))
            .filter(|n| !n.is_empty())
        {
            ids.entry(name.to_owned()).or_insert(id);
        }
    }
    // Inline `<svg>`s in HTML often `<use>` symbols from a sprite sheet
    // elsewhere in the document: resolve references that miss here
    // against the whole document.
    let missing = std::iter::once(root)
        .chain(doc.descendants(root))
        .any(|id| {
            doc.element(id).is_some_and(|e| {
                e.attr("href")
                    .or_else(|| e.attr("xlink:href"))
                    .and_then(|h| h.trim().strip_prefix('#'))
                    .is_some_and(|t| !ids.contains_key(t))
            })
        });
    if missing {
        for id in doc.descendants(doc.root()) {
            if let Some(name) = doc
                .element(id)
                .and_then(|e| e.attr("id"))
                .filter(|n| !n.is_empty())
            {
                ids.entry(name.to_owned()).or_insert(id);
            }
        }
    }
    let mut b = Builder {
        doc,
        rules,
        root,
        host_color,
        ids,
        nodes: 0,
        depth: 0,
        use_stack: Vec::new(),
        clip_cache: HashMap::new(),
        clip_in_progress: HashSet::new(),
        reference_stack: Vec::new(),
    };
    let style = compute(doc, root, rules, &SvgStyle::initial(host_color));
    let empty = Group {
        effects: None,
        transform: Transform::identity(),
        opacity: 1.0,
        clip: None,
        children: Vec::new(),
    };
    if style.display_none {
        return Ok((empty, viewport));
    }
    let clip = match b.resolve_clip(style.clip_path.as_deref(), size)? {
        ClipRef::None => None,
        ClipRef::Clip(c) => Some(c),
        ClipRef::Everything => return Ok((empty, viewport)),
    };
    let children = b.children(root, &style, size)?;
    let effects = b.effects(&style, size)?;
    let group = Group {
        effects,
        transform: Transform::identity(),
        opacity: style.opacity,
        clip,
        children,
    };
    Ok((group, viewport))
}

/// Parse a `transform` property value. CSS syntax allows units (`10px`,
/// `45deg`) that the SVG attribute syntax doesn't, so they are dropped.
fn transform_value(style: &SvgStyle) -> Transform {
    match &style.transform {
        Some(t) => parse_transform(&t.replace("deg", "").replace("px", "")),
        None => Transform::identity(),
    }
}

struct Builder<'a> {
    doc: &'a Document,
    rules: &'a Rules,
    root: NodeId,
    host_color: Color,
    ids: HashMap<String, NodeId>,
    nodes: usize,
    /// How many elements deep the walk is, `use` expansions included.
    depth: usize,
    /// `use` targets currently being expanded, for cycle detection.
    use_stack: Vec<NodeId>,
    clip_cache: HashMap<NodeId, ClipState>,
    clip_in_progress: HashSet<NodeId>,
    /// Masks, markers, patterns and filters being built, for cycle
    /// detection.
    reference_stack: Vec<NodeId>,
}

impl Builder<'_> {
    fn count(&mut self) -> Result<(), SceneError> {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            Err(SceneError::TooComplex)
        } else {
            Ok(())
        }
    }

    fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        self.doc.element(id)?.attr(name)
    }

    fn name(&self, id: NodeId) -> &str {
        self.doc.element(id).map_or("", |e| e.name.as_str())
    }

    fn len(&self, id: NodeId, name: &str, size: (f32, f32), axis: Axis, default: f32) -> f32 {
        self.attr(id, name)
            .and_then(parse_length)
            .map_or(default, |l| l.resolve(size, axis))
    }

    /// `#id` from `href` or `xlink:href`.
    fn href(&self, id: NodeId) -> Option<NodeId> {
        let href = self
            .attr(id, "href")
            .or_else(|| self.attr(id, "xlink:href"))?;
        let target = href.trim().strip_prefix('#')?;
        self.ids.get(target).copied()
    }

    /// The computed style of `id` from its real ancestors, for elements
    /// reached by reference (gradient stops, clip paths) rather than by
    /// walking the tree.
    fn style_of(&self, id: NodeId) -> SvgStyle {
        let mut chain = vec![id];
        if id != self.root {
            for a in self.doc.ancestors(id) {
                chain.push(a);
                if a == self.root {
                    break;
                }
            }
        }
        let mut style = SvgStyle::initial(self.host_color);
        for &n in chain.iter().rev() {
            if self.doc.element(n).is_some() {
                style = compute(self.doc, n, self.rules, &style);
            }
        }
        style
    }

    fn children(
        &mut self,
        parent: NodeId,
        style: &SvgStyle,
        size: (f32, f32),
    ) -> Result<Vec<Node>, SceneError> {
        let mut out = Vec::new();
        let kids: Vec<NodeId> = self.doc.children(parent).collect();
        for child in kids {
            if self.doc.element(child).is_some()
                && let Some(node) = self.element(child, style, size)?
            {
                out.push(node);
            }
        }
        Ok(out)
    }

    /// The scene node for one element, or `None` if it draws nothing.
    /// Nesting is limited, since a page's inline drawings (unlike files,
    /// which the XML parser checks) can be any depth.
    fn element(
        &mut self,
        id: NodeId,
        parent_style: &SvgStyle,
        size: (f32, f32),
    ) -> Result<Option<Node>, SceneError> {
        if self.depth >= crate::xml::MAX_DEPTH {
            return Err(SceneError::TooComplex);
        }
        self.depth += 1;
        let node = self.element_node(id, parent_style, size);
        self.depth -= 1;
        node
    }

    fn element_node(
        &mut self,
        id: NodeId,
        parent_style: &SvgStyle,
        size: (f32, f32),
    ) -> Result<Option<Node>, SceneError> {
        let name = self.name(id).to_owned();
        if !matches!(
            name.as_str(),
            "g" | "a"
                | "switch"
                | "svg"
                | "use"
                | "rect"
                | "circle"
                | "ellipse"
                | "line"
                | "polyline"
                | "polygon"
                | "path"
                | "text"
                | "image"
        ) {
            return Ok(None); // Never rendered directly.
        }
        self.count()?;
        let style = compute(self.doc, id, self.rules, parent_style);
        if style.display_none {
            return Ok(None);
        }
        let transform = transform_value(&style);
        let clip = match self.resolve_clip(style.clip_path.as_deref(), size)? {
            ClipRef::None => None,
            ClipRef::Clip(c) => Some(c),
            ClipRef::Everything => return Ok(None),
        };
        let effects = self.effects(&style, size)?;
        let group = |children: Vec<Node>, transform: Transform| {
            Node::Group(Group {
                effects: effects.clone(),
                transform,
                opacity: style.opacity,
                clip: clip.clone(),
                children,
            })
        };

        let node = match name.as_str() {
            "g" | "a" | "switch" => Some(group(self.children(id, &style, size)?, transform)),
            "svg" => self
                .svg_viewport(id, &style, size, None)?
                .map(|n| group(vec![n], transform)),
            "use" => self
                .use_element(id, &style, size)?
                .map(|n| group(vec![n], transform)),
            "text" => {
                if style.hidden {
                    return Ok(None);
                }
                self.text(id, &style, size)?
                    .map(|n| group(vec![n], transform))
            }
            "image" => {
                if style.hidden {
                    return Ok(None);
                }
                self.image(id, &style, size)
                    .map(|n| group(vec![n], transform))
            }
            _ => {
                if style.hidden {
                    return Ok(None);
                }
                let Some(path) = self.shape(id, &name, size) else {
                    return Ok(None);
                };
                let fill = self.fill(&style, &path, size);
                let stroke = self.stroke(&style, &path, size);
                let markers = if matches!(name.as_str(), "path" | "line" | "polyline" | "polygon") {
                    self.markers(&style, &path, size)?
                } else {
                    Vec::new()
                };
                if fill.is_none() && stroke.is_none() && markers.is_empty() {
                    return Ok(None);
                }
                let mut nodes = Vec::new();
                if fill.is_some() || stroke.is_some() {
                    nodes.push(Node::Path(Box::new(PathNode { path, fill, stroke })));
                }
                nodes.extend(markers);
                if nodes.len() == 1
                    && transform.is_identity()
                    && style.opacity >= 1.0
                    && clip.is_none()
                    && effects.is_none()
                {
                    nodes.pop()
                } else {
                    Some(group(nodes, transform))
                }
            }
        };
        Ok(node)
    }

    /// A viewport: `content`'s children mapped into the rectangle
    /// `(x, y, w, h)` through `view_box`, clipped to it unless `overflow`
    /// is `visible` or `auto`.
    #[allow(clippy::too_many_arguments)]
    fn viewport(
        &mut self,
        content: NodeId,
        style: &SvgStyle,
        rect: (f32, f32, f32, f32),
        view_box: Option<ViewBox>,
        aspect: AspectRatio,
        overflow_visible: bool,
        opacity: f32,
    ) -> Result<Node, SceneError> {
        let (x, y, w, h) = rect;
        let (inner, inner_size) = match view_box {
            Some(vb) => (view_box_transform(vb, aspect, rect), (vb.width, vb.height)),
            None => (Transform::from_translate(x, y), (w, h)),
        };
        let children = self.children(content, style, inner_size)?;
        Ok(Node::Group(Group {
            effects: None,
            transform: Transform::identity(),
            opacity,
            clip: if overflow_visible {
                None
            } else {
                ClipPath::rect(x, y, w, h)
            },
            children: vec![Node::Group(Group {
                effects: None,
                transform: inner,
                opacity: 1.0,
                clip: None,
                children,
            })],
        }))
    }

    fn overflow_visible(&self, id: NodeId) -> bool {
        matches!(self.attr(id, "overflow"), Some("visible" | "auto"))
    }

    fn view_box_of(&self, id: NodeId) -> (Option<ViewBox>, AspectRatio) {
        (
            self.attr(id, "viewBox").and_then(parse_view_box),
            self.attr(id, "preserveAspectRatio")
                .map(parse_aspect_ratio)
                .unwrap_or_default(),
        )
    }

    /// A nested `<svg>`. `use_size` overrides its `width`/`height` when it
    /// is the target of a `<use>` that sets them.
    fn svg_viewport(
        &mut self,
        id: NodeId,
        style: &SvgStyle,
        size: (f32, f32),
        use_size: Option<(Option<f32>, Option<f32>)>,
    ) -> Result<Option<Node>, SceneError> {
        let (use_w, use_h) = use_size.unwrap_or((None, None));
        let x = self.len(id, "x", size, Axis::X, 0.0);
        let y = self.len(id, "y", size, Axis::Y, 0.0);
        let w = use_w.unwrap_or_else(|| self.len(id, "width", size, Axis::X, size.0));
        let h = use_h.unwrap_or_else(|| self.len(id, "height", size, Axis::Y, size.1));
        if w <= 0.0 || h <= 0.0 {
            return Ok(None);
        }
        let (vb, ar) = self.view_box_of(id);
        let overflow = self.overflow_visible(id);
        self.viewport(id, style, (x, y, w, h), vb, ar, overflow, 1.0)
            .map(Some)
    }

    /// `<use>`: its target, translated by `x`/`y`, styled as a child of the
    /// `use` element.
    fn use_element(
        &mut self,
        id: NodeId,
        style: &SvgStyle,
        size: (f32, f32),
    ) -> Result<Option<Node>, SceneError> {
        let Some(target) = self.href(id) else {
            return Ok(None);
        };
        if self.use_stack.contains(&target)
            || self.use_stack.len() >= MAX_CHAIN
            || self.doc.ancestors(id).any(|a| a == target)
        {
            return Ok(None); // A reference cycle.
        }
        let x = self.len(id, "x", size, Axis::X, 0.0);
        let y = self.len(id, "y", size, Axis::Y, 0.0);
        let opt_len = |name: &str, axis: Axis| {
            self.attr(id, name)
                .and_then(parse_length)
                .map(|l| l.resolve(size, axis))
        };
        let (use_w, use_h) = (opt_len("width", Axis::X), opt_len("height", Axis::Y));
        self.use_stack.push(target);
        let result = match self.name(target) {
            "symbol" => {
                // A symbol is a viewport sized by the use element (100%
                // by default).
                let w = use_w.unwrap_or(size.0);
                let h = use_h.unwrap_or(size.1);
                if w <= 0.0 || h <= 0.0 {
                    Ok(None)
                } else {
                    self.count()?;
                    let sym_style = compute(self.doc, target, self.rules, style);
                    let (vb, ar) = self.view_box_of(target);
                    let overflow = self.overflow_visible(target);
                    let opacity = sym_style.opacity;
                    self.viewport(
                        target,
                        &sym_style,
                        (0.0, 0.0, w, h),
                        vb,
                        ar,
                        overflow,
                        opacity,
                    )
                    .map(Some)
                }
            }
            "svg" => {
                self.count()?;
                let svg_style = compute(self.doc, target, self.rules, style);
                if svg_style.display_none {
                    Ok(None)
                } else {
                    self.svg_viewport(target, &svg_style, size, Some((use_w, use_h)))
                }
            }
            _ => self.element(target, style, size),
        };
        self.use_stack.pop();
        Ok(result?.map(|n| {
            Node::Group(Group {
                effects: None,
                transform: Transform::from_translate(x, y),
                opacity: 1.0,
                clip: None,
                children: vec![n],
            })
        }))
    }

    /// The geometry of a basic shape or path, in user units.
    fn shape(&self, id: NodeId, name: &str, size: (f32, f32)) -> Option<Path> {
        let l = |n: &str, axis: Axis| self.len(id, n, size, axis, 0.0);
        match name {
            "path" => parse_path(self.attr(id, "d")?),
            "rect" => {
                let (x, y, w, h) = (
                    l("x", Axis::X),
                    l("y", Axis::Y),
                    l("width", Axis::X),
                    l("height", Axis::Y),
                );
                if w <= 0.0 || h <= 0.0 {
                    return None;
                }
                let rx = self
                    .attr(id, "rx")
                    .and_then(parse_length)
                    .map(|v| v.resolve(size, Axis::X));
                let ry = self
                    .attr(id, "ry")
                    .and_then(parse_length)
                    .map(|v| v.resolve(size, Axis::Y));
                // A missing (or negative) radius takes the other's value.
                let valid = |v: Option<f32>| v.filter(|v| *v >= 0.0);
                let (rx, ry) = match (valid(rx), valid(ry)) {
                    (Some(a), Some(b)) => (a, b),
                    (Some(a), None) => (a, a),
                    (None, Some(b)) => (b, b),
                    (None, None) => (0.0, 0.0),
                };
                rounded_rect(x, y, w, h, rx.min(w / 2.0), ry.min(h / 2.0))
            }
            "circle" => {
                let r = l("r", Axis::Other);
                if r <= 0.0 {
                    return None;
                }
                PathBuilder::from_circle(l("cx", Axis::X), l("cy", Axis::Y), r)
            }
            "ellipse" => {
                let rx = self
                    .attr(id, "rx")
                    .and_then(parse_length)
                    .map(|v| v.resolve(size, Axis::X));
                let ry = self
                    .attr(id, "ry")
                    .and_then(parse_length)
                    .map(|v| v.resolve(size, Axis::Y));
                // Missing or negative radii are `auto`: the other one.
                let (rx, ry) = match (rx.filter(|v| *v >= 0.0), ry.filter(|v| *v >= 0.0)) {
                    (Some(a), Some(b)) => (a, b),
                    (Some(a), None) => (a, a),
                    (None, Some(b)) => (b, b),
                    (None, None) => return None,
                };
                if rx <= 0.0 || ry <= 0.0 {
                    return None;
                }
                let (cx, cy) = (l("cx", Axis::X), l("cy", Axis::Y));
                PathBuilder::from_oval(Rect::from_ltrb(cx - rx, cy - ry, cx + rx, cy + ry)?)
            }
            "line" => {
                let mut pb = PathBuilder::new();
                pb.move_to(l("x1", Axis::X), l("y1", Axis::Y));
                pb.line_to(l("x2", Axis::X), l("y2", Axis::Y));
                pb.finish()
            }
            "polyline" | "polygon" => {
                let pts = points(self.attr(id, "points")?);
                if pts.len() < 2 {
                    return None;
                }
                let mut pb = PathBuilder::new();
                pb.move_to(pts[0].0, pts[0].1);
                for p in &pts[1..] {
                    pb.line_to(p.0, p.1);
                }
                if name == "polygon" {
                    pb.close();
                }
                pb.finish()
            }
            _ => None,
        }
    }

    fn fill(&mut self, style: &SvgStyle, path: &Path, size: (f32, f32)) -> Option<FillSpec> {
        let paint = self.paint(&style.fill, style.fill_opacity, style.color, path, size)?;
        Some(FillSpec {
            paint,
            rule: style.fill_rule,
        })
    }

    fn stroke(&mut self, style: &SvgStyle, path: &Path, size: (f32, f32)) -> Option<StrokeSpec> {
        let width = style.stroke_width.resolve(size, Axis::Other);
        if width <= 0.0 || !width.is_finite() {
            return None;
        }
        let paint = self.paint(&style.stroke, style.stroke_opacity, style.color, path, size)?;
        let dash = style.dasharray.as_ref().and_then(|d| {
            let lengths: Vec<f32> = d.iter().map(|l| l.resolve(size, Axis::Other)).collect();
            tiny_skia::StrokeDash::new(lengths, style.dashoffset.resolve(size, Axis::Other))
        });
        let stroke = tiny_skia::Stroke {
            width,
            miter_limit: style.miterlimit,
            line_cap: match style.linecap {
                LineCap::Butt => tiny_skia::LineCap::Butt,
                LineCap::Round => tiny_skia::LineCap::Round,
                LineCap::Square => tiny_skia::LineCap::Square,
            },
            line_join: match style.linejoin {
                LineJoin::Miter => tiny_skia::LineJoin::Miter,
                LineJoin::Round => tiny_skia::LineJoin::Round,
                LineJoin::Bevel => tiny_skia::LineJoin::Bevel,
            },
            dash,
        };
        Some(StrokeSpec { paint, stroke })
    }

    /// Resolve a paint for `path`, with `opacity` applied and
    /// `currentColor` meaning `current`. `None` paints nothing.
    fn paint(
        &mut self,
        paint: &Paint,
        opacity: f32,
        current: Color,
        path: &Path,
        size: (f32, f32),
    ) -> Option<PaintSpec> {
        let solid = |c: ColorRef| {
            let c = c.resolve(current);
            let a = (f32::from(c.a) * opacity).round() as u8;
            (a > 0).then_some(PaintSpec::Solid(Color { a, ..c }))
        };
        match paint {
            Paint::None => None,
            Paint::Solid(c) => solid(*c),
            Paint::Server { id, fallback } => {
                let server = id.as_ref().and_then(|id| self.ids.get(id)).copied();
                let result = match server {
                    Some(s) if self.name(s) == "pattern" => self.pattern(s, opacity, path, size),
                    Some(s) => self.gradient(s, opacity, path, size),
                    None => ServerPaint::Invalid,
                };
                match result {
                    ServerPaint::Paint(p) => Some(p),
                    ServerPaint::Nothing => None,
                    ServerPaint::Invalid => fallback.and_then(solid),
                }
            }
        }
    }

    /// A gradient paint server. Common attributes (`gradientUnits`,
    /// `gradientTransform`, `spreadMethod`) and stops are inherited through
    /// `href` from any gradient; geometry only from gradients of the same
    /// kind.
    fn gradient(
        &mut self,
        server: NodeId,
        opacity: f32,
        path: &Path,
        size: (f32, f32),
    ) -> ServerPaint {
        let kind = self.name(server).to_owned();
        if kind != "linearGradient" && kind != "radialGradient" {
            return ServerPaint::Invalid;
        }
        // The chain of referenced gradients, nearest first.
        let mut chain = vec![server];
        let mut seen = HashSet::from([server]);
        while let Some(&last) = chain.last() {
            let Some(next) = self.href(last) else { break };
            if !matches!(self.name(next), "linearGradient" | "radialGradient")
                || !seen.insert(next)
                || chain.len() >= MAX_CHAIN
            {
                break;
            }
            chain.push(next);
        }
        let common_attr = |name: &str| chain.iter().find_map(|&g| self.attr(g, name));
        let geo_attr = |name: &str| {
            chain
                .iter()
                .filter(|&&g| self.name(g) == kind)
                .find_map(|&g| self.attr(g, name))
        };

        // Stops come from the first gradient in the chain that has any.
        let has_stops = |g: NodeId| {
            self.doc
                .children(g)
                .any(|c| self.doc.element(c).is_some_and(|e| e.name == "stop"))
        };
        let Some(stops_owner) = chain.iter().copied().find(|&g| has_stops(g)) else {
            return ServerPaint::Invalid;
        };
        let mut stops = Vec::new();
        let mut last = 0.0f32;
        for c in self.doc.children(stops_owner).collect::<Vec<_>>() {
            if self.name(c) != "stop" {
                continue;
            }
            let offset = self
                .attr(c, "offset")
                .and_then(parse_offset)
                .unwrap_or(0.0)
                .max(last);
            last = offset;
            let s = self.style_of(c);
            let mut color = s.stop_color.resolve(s.color);
            color.a = (f32::from(color.a) * s.stop_opacity * opacity).round() as u8;
            stops.push((offset, color));
        }
        if let [(_, c)] = stops.as_slice() {
            return solid_or_nothing(*c);
        }

        let bbox_units = common_attr("gradientUnits") != Some("userSpaceOnUse");
        let mut gradient_transform =
            common_attr("gradientTransform").map_or(Transform::identity(), parse_transform);
        // A singular transform is ignored (as in resvg's reference
        // images). `invert` alone doesn't catch an all-zero scale.
        let t = gradient_transform;
        let det = t.sx * t.sy - t.kx * t.ky;
        if !det.is_normal() || t.invert().is_none_or(|i| !i.is_finite()) {
            gradient_transform = Transform::identity();
        }
        let units = if bbox_units {
            let b = path.bounds();
            if b.width() <= 0.0 || b.height() <= 0.0 {
                return ServerPaint::Invalid; // objectBoundingBox on a degenerate shape.
            }
            Transform::from_row(b.width(), 0.0, 0.0, b.height(), b.left(), b.top())
        } else {
            Transform::identity()
        };
        // Coordinates are fractions of 1 in bbox units, else user lengths.
        let coord = |name: &str, axis: Axis, default: Length| {
            let l = geo_attr(name).and_then(parse_length).unwrap_or(default);
            if bbox_units {
                match l {
                    Length::Px(v) => v,
                    Length::Percent(p) => p / 100.0,
                }
            } else {
                l.resolve(size, axis)
            }
        };
        let spread = match common_attr("spreadMethod") {
            Some("reflect") => tiny_skia::SpreadMode::Reflect,
            Some("repeat") => tiny_skia::SpreadMode::Repeat,
            _ => tiny_skia::SpreadMode::Pad,
        };
        let common = Gradient {
            stops,
            spread,
            transform: units.pre_concat(gradient_transform),
        };
        let pct = Length::Percent;
        if kind == "linearGradient" {
            let start = (
                coord("x1", Axis::X, pct(0.0)),
                coord("y1", Axis::Y, pct(0.0)),
            );
            let end = (
                coord("x2", Axis::X, pct(100.0)),
                coord("y2", Axis::Y, pct(0.0)),
            );
            ServerPaint::Paint(PaintSpec::Linear { start, end, common })
        } else {
            let center = (
                coord("cx", Axis::X, pct(50.0)),
                coord("cy", Axis::Y, pct(50.0)),
            );
            let radius = coord("r", Axis::Other, pct(50.0));
            if radius <= 0.0 {
                // A zero radius paints with the last stop's colour.
                return match common.stops.last() {
                    Some(&(_, c)) => solid_or_nothing(c),
                    None => ServerPaint::Nothing,
                };
            }
            let fx = geo_attr("fx").map_or(center.0, |_| coord("fx", Axis::X, pct(50.0)));
            let fy = geo_attr("fy").map_or(center.1, |_| coord("fy", Axis::Y, pct(50.0)));
            let focal_radius = coord("fr", Axis::Other, pct(0.0)).max(0.0);
            ServerPaint::Paint(PaintSpec::Radial {
                focal: (fx, fy),
                focal_radius,
                center,
                radius,
                common,
            })
        }
    }

    /// Resolve a `clip-path` value (an element id).
    fn resolve_clip(&mut self, id: Option<&str>, size: (f32, f32)) -> Result<ClipRef, SceneError> {
        let Some(node) = id.and_then(|id| self.ids.get(id)).copied() else {
            return Ok(ClipRef::None);
        };
        if self.name(node) != "clipPath" {
            return Ok(ClipRef::None);
        }
        Ok(match self.clip_path(node, size)? {
            Some(ClipState::Valid(c)) => ClipRef::Clip(c),
            Some(ClipState::Empty) => ClipRef::Everything,
            None => ClipRef::None, // A cycle: the reference is ignored.
        })
    }

    /// Resolve a `clipPath` element, cached. `None` while it is already
    /// being resolved (a reference cycle).
    fn clip_path(&mut self, id: NodeId, size: (f32, f32)) -> Result<Option<ClipState>, SceneError> {
        if let Some(c) = self.clip_cache.get(&id) {
            return Ok(Some(c.clone()));
        }
        if !self.clip_in_progress.insert(id) {
            return Ok(None);
        }
        let result = self.clip_path_uncached(id, size);
        self.clip_in_progress.remove(&id);
        let state = result?;
        self.clip_cache.insert(id, state.clone());
        Ok(Some(state))
    }

    fn clip_path_uncached(
        &mut self,
        id: NodeId,
        size: (f32, f32),
    ) -> Result<ClipState, SceneError> {
        let style = self.style_of(id);
        let own_clip = match self.resolve_clip(style.clip_path.as_deref(), size)? {
            ClipRef::None => None,
            ClipRef::Clip(c) => Some(c),
            ClipRef::Everything => return Ok(ClipState::Empty),
        };
        let mut shapes = Vec::new();
        for child in self.doc.children(id).collect::<Vec<_>>() {
            if self.doc.element(child).is_none() {
                continue;
            }
            self.count()?;
            let s = compute(self.doc, child, self.rules, &style);
            if s.display_none || s.hidden {
                continue;
            }
            let clip = match self.resolve_clip(s.clip_path.as_deref(), size)? {
                ClipRef::None => None,
                ClipRef::Clip(c) => Some(c),
                ClipRef::Everything => continue,
            };
            let t = transform_value(&s);
            let (target, t) = if self.name(child) == "use" {
                let Some(target) = self.href(child) else {
                    continue;
                };
                let x = self.len(child, "x", size, Axis::X, 0.0);
                let y = self.len(child, "y", size, Axis::Y, 0.0);
                let inner = transform_value(&compute(self.doc, target, self.rules, &s));
                (
                    target,
                    t.pre_concat(Transform::from_translate(x, y))
                        .pre_concat(inner),
                )
            } else {
                (child, t)
            };
            let target_name = self.name(target).to_owned();
            if let Some(path) = self.shape(target, &target_name, size) {
                shapes.push(ClipShape {
                    path,
                    transform: t,
                    rule: s.clip_rule,
                    clip,
                });
            }
        }
        if shapes.is_empty() {
            return Ok(ClipState::Empty);
        }
        Ok(ClipState::Valid(Arc::new(ClipPath {
            bbox_units: self.attr(id, "clipPathUnits") == Some("objectBoundingBox"),
            transform: transform_value(&style),
            shapes,
            clip: own_clip,
        })))
    }
}

fn solid_or_nothing(c: Color) -> ServerPaint {
    if c.a > 0 {
        ServerPaint::Paint(PaintSpec::Solid(c))
    } else {
        ServerPaint::Nothing
    }
}

/// A `points` list; a trailing odd coordinate is dropped.
fn points(s: &str) -> Vec<(f32, f32)> {
    let mut sc = Scanner::new(s);
    let mut nums = Vec::new();
    sc.skip_wsp();
    while let Some(v) = sc.number() {
        nums.push(v);
        sc.skip_comma_wsp();
    }
    nums.chunks_exact(2).map(|c| (c[0], c[1])).collect()
}

/// A gradient stop offset: a number or percentage, clamped to 0–1.
fn parse_offset(s: &str) -> Option<f32> {
    let s = s.trim();
    let v = match s.strip_suffix('%') {
        Some(p) => p.trim().parse::<f32>().ok()? / 100.0,
        None => s.parse::<f32>().ok()?,
    };
    v.is_finite().then(|| v.clamp(0.0, 1.0))
}

/// A rectangle with elliptical corners of radii `rx`, `ry`.
fn rounded_rect(x: f32, y: f32, w: f32, h: f32, rx: f32, ry: f32) -> Option<Path> {
    if rx <= 0.0 || ry <= 0.0 {
        return Some(PathBuilder::from_rect(Rect::from_xywh(x, y, w, h)?));
    }
    // Cubic approximation of a quarter ellipse.
    const K: f32 = 0.552_284_8;
    let (kx, ky) = (rx * K, ry * K);
    let (r, b) = (x + w, y + h);
    let mut pb = PathBuilder::new();
    pb.move_to(x + rx, y);
    pb.line_to(r - rx, y);
    pb.cubic_to(r - rx + kx, y, r, y + ry - ky, r, y + ry);
    pb.line_to(r, b - ry);
    pb.cubic_to(r, b - ry + ky, r - rx + kx, b, r - rx, b);
    pb.line_to(x + rx, b);
    pb.cubic_to(x + rx - kx, b, x, b - ry + ky, x, b - ry);
    pb.line_to(x, y + ry);
    pb.cubic_to(x, y + ry - ky, x + rx - kx, y, x + rx, y);
    pb.close();
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(src: &str) -> Result<Group, SceneError> {
        let doc = crate::xml::parse_xml(src).unwrap();
        let root = doc
            .children(doc.root())
            .find(|&n| doc.element(n).is_some())
            .unwrap();
        let sheets: Vec<_> = doc
            .descendants(doc.root())
            .filter(|&n| doc.element(n).is_some_and(|e| e.name == "style"))
            .map(|n| luma_css::parse_stylesheet(&doc.text_content(n)))
            .collect();
        build(&doc, root, &Rules::new(&sheets), Color::BLACK, None).map(|(g, _)| g)
    }

    fn paths(g: &Group) -> Vec<&PathNode> {
        let mut out = Vec::new();
        for c in &g.children {
            match c {
                Node::Path(p) => out.push(p.as_ref()),
                Node::Group(g) => out.extend(paths(g)),
                Node::Image(_) => {}
            }
        }
        out
    }

    fn count(g: &Group) -> usize {
        paths(g).len()
    }

    fn bounds(p: &PathNode) -> (f32, f32, f32, f32) {
        let b = p.path.bounds();
        let r = |v: f32| (v * 1000.0).round() / 1000.0;
        (r(b.left()), r(b.top()), r(b.right()), r(b.bottom()))
    }

    #[test]
    fn shapes_become_paths() {
        let g = scene(
            "<svg xmlns='http://www.w3.org/2000/svg'>\
             <rect x='1' y='2' width='3' height='4'/>\
             <circle cx='10' cy='10' r='5'/>\
             <ellipse cx='10' cy='10' rx='5' ry='2'/>\
             <line x1='0' y1='0' x2='5' y2='5' stroke='red'/>\
             <polyline points='0,0 5,0 5,5'/>\
             <polygon points='0 0 5 0 5 5 7'/>\
             <path d='M0 0 L1 1'/></svg>",
        )
        .unwrap();
        let p = paths(&g);
        assert_eq!(p.len(), 7);
        assert_eq!(bounds(p[0]), (1.0, 2.0, 4.0, 6.0));
        assert_eq!(bounds(p[1]), (5.0, 5.0, 15.0, 15.0));
        assert_eq!(bounds(p[2]), (5.0, 8.0, 15.0, 12.0));
    }

    #[test]
    fn invisible_and_invalid_shapes_are_dropped() {
        let g = scene(
            "<svg><rect width='0' height='5'/><circle r='-1'/><rect width='5' height='5' fill='none'/>\
             <rect width='5' height='5' display='none'/><rect width='5' height='5' visibility='hidden'/>\
             <g display='none'><rect width='5' height='5'/></g><polyline points='1'/>\
             <text visibility='hidden'>hidden</text><rect width='5' height='5' fill='url(#missing)'/></svg>",
        )
        .unwrap();
        assert_eq!(count(&g), 0);
    }

    #[test]
    fn text_becomes_glyph_outlines() {
        let g = scene(
            "<svg><text x='10' y='20' font-size='20'>Hi <tspan fill='red'>there</tspan></text>\
             <text x='100' y='20' text-anchor='end'>  end  </text></svg>",
        )
        .unwrap();
        let p = paths(&g);
        assert_eq!(p.len(), 3, "one path per styled run");
        let (l, _, r, b) = bounds(p[0]);
        assert!(l >= 10.0 && r > 20.0 && b <= 25.0, "{l} {r} {b}");
        // Anchored at its end: it ends left of x=100 (the group shifts it).
        assert!(matches!(
            &p[1].fill.as_ref().unwrap().paint,
            PaintSpec::Solid(c) if c.r == 255 && c.g == 0
        ));
    }

    #[test]
    fn markers_patterns_masks_and_filters_resolve() {
        let g = scene(
            "<svg><defs>\
             <marker id='m' markerWidth='4' markerHeight='4' refX='2' refY='2'><circle cx='2' cy='2' r='2'/></marker>\
             <pattern id='p' width='4' height='4' patternUnits='userSpaceOnUse'><rect width='2' height='2'/></pattern>\
             <mask id='k'><rect width='5' height='5' fill='white'/></mask>\
             <filter id='f'><feGaussianBlur stdDeviation='2'/><feOffset dx='1'/><feBogus/></filter>\
             </defs>\
             <polyline points='0,0 10,0 10,10' stroke='black' marker-start='url(#m)' marker-mid='url(#m)' marker-end='url(#m)'/>\
             <rect width='10' height='10' fill='url(#p)' mask='url(#k)' filter='url(#f)'/></svg>",
        )
        .unwrap();
        // The polyline and its three markers' circles, and the rect.
        assert_eq!(count(&g), 5);
        let effects: Vec<_> = g
            .children
            .iter()
            .filter_map(|c| match c {
                Node::Group(g) => g.effects.clone(),
                _ => None,
            })
            .collect();
        assert_eq!(effects.len(), 1);
        assert!(effects[0].mask.is_some());
        assert_eq!(effects[0].filter.as_ref().unwrap().primitives.len(), 3);
        assert!(paths(&g).iter().any(|p| matches!(
            p.fill.as_ref().map(|f| &f.paint),
            Some(PaintSpec::Pattern { .. })
        )));
    }

    #[test]
    fn self_referencing_markers_and_patterns_stop() {
        let g = scene(
            "<svg><marker id='m'><path d='M0 0L1 1' stroke='black' marker-end='url(#m)'/></marker>\
             <pattern id='p' width='1' height='1'><rect width='1' height='1' fill='url(#p)'/></pattern>\
             <path d='M0 0L5 5' stroke='black' marker-end='url(#m)'/><rect width='5' height='5' fill='url(#p)'/></svg>",
        );
        assert!(g.is_ok());
    }

    #[test]
    fn rect_radii_default_and_clamp() {
        let g = scene("<svg><rect width='10' height='4' rx='3'/></svg>").unwrap();
        // ry defaults to rx, clamped to half the height: still a closed rect.
        assert_eq!(bounds(paths(&g)[0]), (0.0, 0.0, 10.0, 4.0));
    }

    #[test]
    fn use_and_symbol_expand() {
        let g = scene(
            "<svg><defs><rect id='r' width='2' height='2'/>\
             <symbol id='s' viewBox='0 0 1 1'><rect width='1' height='1'/></symbol></defs>\
             <use href='#r' x='10'/><use xlink:href='#r' y='5'/>\
             <use href='#s' width='4' height='4'/><use href='#nope'/></svg>",
        )
        .unwrap();
        assert_eq!(count(&g), 3, "defs alone draw nothing");
    }

    #[test]
    fn use_cycles_are_broken() {
        let g = scene(
            "<svg><g id='a'><use href='#b'/></g><g id='b'><use href='#a'/></g>\
             <use id='self' href='#self'/></svg>",
        )
        .unwrap();
        assert_eq!(count(&g), 0);
    }

    #[test]
    fn deep_inline_drawings_are_refused() {
        let html = format!("<svg>{}<rect width=1 height=1>", "<g>".repeat(20_000));
        let doc = luma_html::parse(&html);
        let svg = doc
            .descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.name == "svg"))
            .unwrap();
        let built = build(&doc, svg, &Rules::new(&[]), Color::BLACK, None);
        assert_eq!(built.err(), Some(SceneError::TooComplex));
    }

    #[test]
    fn use_bombs_hit_the_node_cap() {
        let mut src = String::from("<svg><defs><rect id='l0' width='1' height='1'/>");
        for i in 1..12 {
            let p = i - 1;
            src.push_str(&format!(
                "<g id='l{i}'>{}</g>",
                (0..10)
                    .map(|_| format!("<use href='#l{p}'/>"))
                    .collect::<String>()
            ));
        }
        src.push_str("</defs><use href='#l11'/></svg>");
        assert_eq!(scene(&src).unwrap_err(), SceneError::TooComplex);
    }

    #[test]
    fn gradients_resolve_with_inheritance_and_fallbacks() {
        let g = scene(
            "<svg><defs>\
             <linearGradient id='base'><stop offset='0' stop-color='red'/><stop offset='100%' stop-color='blue'/></linearGradient>\
             <linearGradient id='child' href='#base' x2='0' y2='1'/>\
             <linearGradient id='one'><stop stop-color='lime'/></linearGradient>\
             <linearGradient id='none'/>\
             <radialGradient id='rad' href='#base' r='0'/>\
             </defs>\
             <rect width='10' height='10' fill='url(#child)'/>\
             <rect width='10' height='10' fill='url(#one)'/>\
             <rect width='10' height='10' fill='url(#none) red'/>\
             <rect width='10' height='10' fill='url(#rad)'/>\
             <line x2='10' stroke='url(#base)' fill='url(#base)'/></svg>",
        )
        .unwrap();
        // Drawn: the inherited gradient, the one-stop gradient (solid), the
        // fallback colour for a gradient with no stops (unusable servers fall
        // back, as resvg's reference images show), and the zero-radius
        // radial (solid last stop). Not drawn: the line, whose zero-height
        // bounding box makes bbox-unit gradients unusable and which has no
        // fallback.
        let p = paths(&g);
        assert_eq!(p.len(), 4);
        match &p[0].fill.as_ref().unwrap().paint {
            PaintSpec::Linear { start, end, common } => {
                assert_eq!((*start, *end), ((0.0, 0.0), (0.0, 1.0)));
                assert_eq!(common.stops.len(), 2, "stops inherited through href");
            }
            other => panic!("{other:?}"),
        }
        let solid = |i: usize| match p[i].fill.as_ref().unwrap().paint {
            PaintSpec::Solid(c) => c,
            ref other => panic!("{other:?}"),
        };
        assert_eq!(solid(1), Color::rgb(0, 255, 0));
        assert_eq!(solid(2), Color::rgb(255, 0, 0));
        assert_eq!(solid(3), Color::rgb(0, 0, 255));
    }

    #[test]
    fn clip_paths_resolve() {
        let g = scene(
            "<svg><clipPath id='c'><circle r='5'/></clipPath><clipPath id='empty'/>\
             <rect width='10' height='10' clip-path='url(#c)'/>\
             <rect width='10' height='10' clip-path='url(#empty)'/>\
             <rect width='10' height='10' clip-path='url(#nope)'/></svg>",
        )
        .unwrap();
        let groups: Vec<_> = g
            .children
            .iter()
            .filter_map(|n| match n {
                Node::Group(g) => Some(g),
                _ => None,
            })
            .collect();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].clip.as_ref().unwrap().shapes.len(), 1);
        assert_eq!(
            count(&g),
            2,
            "empty clip removes the shape; a missing one is ignored"
        );
    }

    #[test]
    fn points_and_offsets() {
        assert_eq!(points("0,0 1 2,3"), vec![(0.0, 0.0), (1.0, 2.0)]);
        assert_eq!(parse_offset("50%"), Some(0.5));
        assert_eq!(parse_offset("2"), Some(1.0));
        assert_eq!(parse_offset("x"), None);
    }
}
