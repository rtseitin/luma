//! What scripts can ask about how the page looks: media queries,
//! computed styles, and box geometry ([CSSOM View][cssom-view]).
//!
//! [cssom-view]: https://drafts.csswg.org/cssom-view/
//!
//! Answering means styling and laying out the document as the script has
//! left it, so a [`View`] keeps what that takes (stylesheets, fonts,
//! images, the viewport) and a layout of the last document version it was
//! asked about. A script that reads geometry in a loop without changing
//! the document pays for one layout, not one per read.
//!
//! Simplifications: transforms don't move the boxes scripts see, and
//! elements don't scroll (only the viewport does).

use std::fmt::Debug;
use std::sync::Arc;
use std::time::{Duration, Instant};

use luma_css::Stylesheet;
use luma_dom::{Document, NodeId};
use luma_layout::{ImageMap, LayoutBox, LayoutTree};
use luma_style::{ColorScheme, ComputedStyle, MediaEnvironment, StyleMap, Viewport};
use luma_text::FontContext;

/// A rectangle in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// The page's presentation, as scripts query it.
pub(crate) struct View {
    sheets: Vec<Stylesheet>,
    fonts: Arc<FontContext>,
    images: ImageMap,
    pub viewport: Viewport,
    pub color_scheme: ColorScheme,
    /// The viewport's scroll position.
    pub scroll: (f32, f32),
    /// How far scrolled elements' contents are scrolled. Layouts made
    /// here have these applied, as the page's own have.
    pub element_scroll: std::collections::HashMap<NodeId, (f32, f32)>,
    /// The layout of document version `.0`.
    layout: Option<(u64, StyleMap, LayoutTree)>,
    /// The elements whose `style` attributes are all that changed since
    /// `layout`, with those attributes then; `None` if more changed.
    pub style_changes: Option<Vec<(NodeId, Option<String>)>>,
    /// Query container sizes from the last layout, so the next starts
    /// from them.
    containers: luma_style::ContainerSizes,
    /// What styling can reuse from the last layout made here.
    styling: luma_style::StyleCache,
    /// How long the current script task has spent in layouts it forced.
    spent: Duration,
}

/// How long one script task (a script, a timer, an event) may spend in
/// layouts it forces by reading geometry after changing the document.
///
/// Layout here is not incremental: each one styles and lays out the whole
/// page. A script that alternates writes and reads in a loop would
/// otherwise cost one full layout per iteration (seconds, on big pages).
/// Past this budget, reads in the same task answer from the task's last
/// layout, which may be slightly out of date; the next task starts fresh.
pub(crate) const LAYOUT_BUDGET: Duration = Duration::from_millis(100);

impl View {
    pub fn new(viewport: Viewport) -> Self {
        View {
            sheets: Vec::new(),
            fonts: Arc::new(FontContext::new()),
            images: ImageMap::new(),
            viewport,
            color_scheme: ColorScheme::Light,
            scroll: (0.0, 0.0),
            element_scroll: std::collections::HashMap::new(),
            layout: None,
            style_changes: None,
            containers: luma_style::ContainerSizes::new(),
            styling: luma_style::StyleCache::default(),
            spent: Duration::ZERO,
        }
    }

    /// Replace what layout is computed from.
    pub fn set_resources(
        &mut self,
        sheets: Vec<Stylesheet>,
        fonts: Arc<FontContext>,
        images: ImageMap,
    ) {
        self.sheets = sheets;
        self.fonts = fonts;
        self.images = images;
        self.styling = luma_style::StyleCache::default();
        self.layout = None;
    }

    /// Take a layout of the document at `version` that the page computed
    /// for itself, so scripts asking about it don't compute another.
    pub fn adopt(&mut self, version: u64, styles: StyleMap, tree: LayoutTree) {
        self.layout = Some((version, styles, tree));
        self.style_changes = Some(Vec::new());
    }

    /// Bring the cached layout to `version` if only inline styles that
    /// don't affect layout changed. Returns whether it could.
    fn patch(&mut self, doc: &Document, version: u64) -> bool {
        let (Some((at, styles, tree)), Some(changes)) = (&mut self.layout, &self.style_changes)
        else {
            return false;
        };
        for (node, old) in changes {
            match styles.restyle_inline(doc, *node, old.as_deref(), self.viewport) {
                Some(Some(c)) => {
                    tree.replace_style(doc, c.node, c.pseudo, &c.old, &c.new);
                }
                Some(None) => {}
                None => return false,
            }
        }
        *at = version;
        self.style_changes = Some(Vec::new());
        true
    }

    /// Record that `node`'s contents are scrolled to `offset`. A cached
    /// layout made here has them elsewhere, so it is dropped; one adopted
    /// from the page afterwards has them in place.
    pub fn set_element_scroll(&mut self, node: NodeId, offset: (f32, f32)) {
        let old = self.element_scroll.get(&node).copied().unwrap_or_default();
        if old == offset {
            return;
        }
        if offset == (0.0, 0.0) {
            self.element_scroll.remove(&node);
        } else {
            self.element_scroll.insert(node, offset);
        }
        self.layout = None;
    }

    /// A new script task begins: it may force layouts afresh.
    pub fn begin_task(&mut self) {
        self.spent = Duration::ZERO;
    }

    /// Forget the cached layout (the viewport or colour scheme changed).
    pub fn invalidate(&mut self) {
        self.layout = None;
    }

    fn environment(&self) -> MediaEnvironment {
        MediaEnvironment {
            color_scheme: self.color_scheme,
            ..MediaEnvironment::new(self.viewport)
        }
    }

    /// Whether the media query list `query` matches (`matchMedia`).
    pub fn media_matches(&self, query: &str) -> bool {
        let env = self.environment();
        let queries = luma_css::parse_media_query_list(query);
        // An empty list matches, like an empty `media` attribute.
        queries.is_empty()
            || queries
                .iter()
                .any(|q| luma_style::media_matches_in(q, &env))
    }

    /// The layout of `doc`, which is at `version`.
    fn layout(&mut self, doc: &Document, version: u64) -> (&StyleMap, &LayoutTree) {
        let stale = self.layout.as_ref().is_none_or(|(v, _, _)| *v != version);
        // Over budget, the task's last layout has to do (see
        // `LAYOUT_BUDGET`).
        if stale
            && (self.layout.is_none() || self.spent < LAYOUT_BUDGET)
            && !self.patch(doc, version)
        {
            let started = Instant::now();
            let mut timeline = luma_style::Timeline::new();
            let (styles, tree) = luma_layout::style_and_layout_from(
                doc,
                &self.sheets,
                &self.environment(),
                &mut timeline,
                &self.fonts,
                &self.images,
                &mut self.containers,
                &mut self.styling,
            );
            let mut tree = tree;
            if !self.element_scroll.is_empty() {
                let offsets: Vec<_> = self.element_scroll.iter().map(|(&n, &o)| (n, o)).collect();
                tree.scroll_elements(doc, &offsets);
            }
            self.adopt(version, styles, tree);
            self.spent += started.elapsed();
        }
        let (_, styles, tree) = self.layout.as_ref().expect("just computed");
        (styles, tree)
    }

    /// The size of the whole document.
    pub fn document_size(&mut self, doc: &Document, version: u64) -> (f32, f32) {
        let viewport = self.viewport;
        let (_, tree) = self.layout(doc, version);
        (
            tree.document_width().max(viewport.width),
            tree.document_height().max(viewport.height),
        )
    }

    /// Scroll the viewport to `(x, y)`, clamped to the document.
    pub fn scroll_to(&mut self, doc: &Document, version: u64, x: f32, y: f32) {
        let (width, height) = self.document_size(doc, version);
        let clamp = |v: f32, max: f32| {
            if v.is_finite() {
                v.clamp(0.0, max.max(0.0))
            } else {
                0.0
            }
        };
        self.scroll = (
            clamp(x, width - self.viewport.width),
            clamp(y, height - self.viewport.height),
        );
    }

    /// The border boxes of `node`'s boxes, in document coordinates.
    fn boxes(tree: &LayoutTree, node: NodeId) -> impl Iterator<Item = &LayoutBox> {
        tree.boxes_for(node)
            .into_iter()
            .map(|id| tree.get(id))
            .filter(|b| b.pseudo.is_none())
    }

    fn union(boxes: impl Iterator<Item = Rect>) -> Option<Rect> {
        boxes.reduce(|a, b| {
            let x = a.x.min(b.x);
            let y = a.y.min(b.y);
            Rect {
                x,
                y,
                width: (a.x + a.width).max(b.x + b.width) - x,
                height: (a.y + a.height).max(b.y + b.height) - y,
            }
        })
    }

    /// The bounding border box of `node` in document coordinates, or
    /// `None` if it has no box (`display: none`, or not in the document).
    pub fn border_box(&mut self, doc: &Document, version: u64, node: NodeId) -> Option<Rect> {
        let (_, tree) = self.layout(doc, version);
        Self::union(Self::boxes(tree, node).map(|b| {
            let r = b.border_rect();
            Rect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
            }
        }))
    }

    /// The bounding padding box of `node` in document coordinates.
    pub fn padding_box(&mut self, doc: &Document, version: u64, node: NodeId) -> Option<Rect> {
        let (_, tree) = self.layout(doc, version);
        Self::union(Self::boxes(tree, node).map(|b| {
            let r = b.padding_rect();
            Rect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
            }
        }))
    }

    /// How far `node`'s contents reach past its padding box, `(right,
    /// down)`: how much further a scroll container can scroll, and for
    /// any element what `scrollWidth` and `scrollHeight` add to its size.
    pub fn scroll_range(&mut self, doc: &Document, version: u64, node: NodeId) -> (f32, f32) {
        let (_, tree) = self.layout(doc, version);
        tree.scroll_container(node)
            .or_else(|| {
                tree.boxes_for(node)
                    .into_iter()
                    .find(|&id| tree.get(id).pseudo.is_none())
            })
            .map_or((0.0, 0.0), |id| tree.scroll_range(id))
    }

    /// Whether `node` is a scroll container.
    pub fn is_scroller(&mut self, doc: &Document, version: u64, node: NodeId) -> bool {
        let (_, tree) = self.layout(doc, version);
        tree.scroll_container(node).is_some()
    }

    /// The element at document point `(x, y)`: the innermost visible box
    /// there that belongs to an element (`elementFromPoint`). Painting
    /// order (`z-index`, positioning) is not considered.
    pub fn element_at(&mut self, doc: &Document, version: u64, x: f32, y: f32) -> Option<NodeId> {
        let (_, tree) = self.layout(doc, version);
        let mut found = None;
        // Arena order puts children after their parents.
        for (_, b) in tree.iter() {
            let r = b.border_rect();
            let inside = x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height;
            if inside
                && b.style.visibility.is_visible()
                && b.pseudo.is_none()
                && let Some(node) = b.node
            {
                let element = if doc.get(node).is_element() {
                    Some(node)
                } else {
                    doc.get(node).parent()
                };
                found = element.or(found);
            }
        }
        found
    }

    /// The element `offsetLeft` and `offsetTop` are measured from: the
    /// nearest positioned ancestor, or `<body>`.
    pub fn offset_parent(&mut self, doc: &Document, version: u64, node: NodeId) -> Option<NodeId> {
        let (styles, tree) = self.layout(doc, version);
        if tree.boxes_for(node).is_empty() {
            return None;
        }
        let is_body = |n: NodeId| doc.element(n).is_some_and(|e| e.name == "body");
        if is_body(node) {
            return None;
        }
        doc.ancestors(node).find(|&a| {
            is_body(a)
                || styles
                    .get(a)
                    .is_some_and(|s| doc.get(a).is_element() && s.position.is_positioned())
        })
    }

    /// The computed value of `property` on `node`, as CSS text
    /// (`getComputedStyle`). Empty for properties that aren't reported.
    pub fn computed(
        &mut self,
        doc: &Document,
        version: u64,
        node: NodeId,
        property: &str,
    ) -> String {
        let (styles, tree) = self.layout(doc, version);
        let Some(style) = styles.get(node) else {
            return String::new();
        };
        let first = Self::boxes(tree, node).next();
        computed_value(style, first, property)
    }
}

fn px(v: f32) -> String {
    format!("{}px", number(v))
}

/// A number as CSS writes it: no trailing zeros, at most a few decimals.
fn number(v: f32) -> String {
    let rounded = (f64::from(v) * 1000.0).round() / 1000.0;
    if rounded == rounded.trunc() {
        format!("{rounded:.0}")
    } else {
        format!("{rounded}")
    }
}

fn color(c: luma_css::Color) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        format!(
            "rgba({}, {}, {}, {})",
            c.r,
            c.g,
            c.b,
            number(f32::from(c.a) / 255.0)
        )
    }
}

/// An enum variant as a CSS keyword: `InlineBlock` is `inline-block`.
fn keyword(value: &impl Debug) -> String {
    let name = format!("{value:?}");
    let mut out = String::with_capacity(name.len() + 2);
    for (i, c) in name.chars().enumerate() {
        if !c.is_ascii_alphanumeric() {
            break;
        }
        if c.is_ascii_uppercase() && i > 0 {
            out.push('-');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

fn length(v: luma_style::LengthPct) -> String {
    match v {
        luma_style::LengthPct::Px(v) => px(v),
        luma_style::LengthPct::Percent(p) => format!("{}%", number(p)),
        // `calc()` mixes and the like.
        other => px(other.resolve(0.0)),
    }
}

fn size(v: luma_style::Size) -> String {
    match v {
        luma_style::Size::Length(l) => length(l),
        other => keyword(&other),
    }
}

/// `property`'s computed value. Sizes and box edges are the used values
/// when the element has a box, as browsers report them.
pub fn computed_value(style: &ComputedStyle, layout: Option<&LayoutBox>, property: &str) -> String {
    use luma_style::LineHeight;
    if property.starts_with("--") {
        return style
            .custom
            .get(property)
            .map_or_else(String::new, |tokens| {
                let mut out = String::new();
                for value in tokens.iter() {
                    value.to_css(&mut out);
                }
                out.trim().to_owned()
            });
    }
    let edge = |used: Option<f32>, computed: String| used.map_or(computed, px);
    let side = |name: &str| match name {
        "top" => 0,
        "right" => 1,
        "bottom" => 2,
        _ => 3,
    };
    let pick = |e: &luma_style::Edges<f32>, i: usize| [e.top, e.right, e.bottom, e.left][i];
    match property {
        "display" => keyword(&style.display),
        "position" => keyword(&style.position),
        "visibility" => keyword(&style.visibility),
        "float" => keyword(&style.float),
        "clear" => keyword(&style.clear),
        "box-sizing" => keyword(&style.box_sizing),
        "overflow-x" => keyword(&style.overflow_x),
        "overflow-y" => keyword(&style.overflow_y),
        "overflow" => {
            let (x, y) = (keyword(&style.overflow_x), keyword(&style.overflow_y));
            if x == y { x } else { format!("{x} {y}") }
        }
        "opacity" => number(style.opacity),
        "z-index" => style
            .z_index
            .map_or_else(|| "auto".to_owned(), |z| z.to_string()),
        "color" => color(style.color),
        "background-color" => color(style.background_color),
        "font-size" => px(style.font_size),
        "font-weight" => style.font_weight.to_string(),
        "font-style" => keyword(&style.font_style),
        "font-family" => style.font_family.join(", "),
        "line-height" => match style.line_height {
            LineHeight::Normal => "normal".to_owned(),
            _ => px(style.line_height_px()),
        },
        "text-align" => keyword(&style.text_align),
        "white-space" => keyword(&style.white_space),
        "text-transform" => keyword(&style.text_transform),
        "letter-spacing" => px(style.letter_spacing),
        "cursor" => keyword(&style.cursor),
        "flex-direction" => keyword(&style.flex_direction),
        "flex-wrap" => keyword(&style.flex_wrap),
        "flex-grow" => number(style.flex_grow),
        "flex-shrink" => number(style.flex_shrink),
        "order" => style.order.to_string(),
        "justify-content" => keyword(&style.justify_content),
        "align-items" => keyword(&style.align_items),
        "row-gap" => length(style.row_gap),
        "column-gap" => length(style.column_gap),
        "transform" => {
            if style.has_transform() {
                let (w, h) = layout.map_or((0.0, 0.0), |b| {
                    let r = b.border_rect();
                    (r.width, r.height)
                });
                style.transform_matrix((0.0, 0.0, w, h)).map_or_else(
                    || "none".to_owned(),
                    |m| {
                        let parts: Vec<String> = m.m.iter().map(|v| number(*v)).collect();
                        format!("matrix({})", parts.join(", "))
                    },
                )
            } else {
                "none".to_owned()
            }
        }
        "width" => edge(layout.map(|b| b.content.width), size(style.width)),
        "height" => edge(layout.map(|b| b.content.height), size(style.height)),
        "min-width" => size(style.min_width),
        "min-height" => size(style.min_height),
        "max-width" => match style.max_width {
            luma_style::MaxSize::Length(l) => length(l),
            _ => "none".to_owned(),
        },
        "max-height" => match style.max_height {
            luma_style::MaxSize::Length(l) => length(l),
            _ => "none".to_owned(),
        },
        "top" | "right" | "bottom" | "left" => {
            let i = side(property);
            size(
                [
                    style.inset.top,
                    style.inset.right,
                    style.inset.bottom,
                    style.inset.left,
                ][i],
            )
        }
        _ => {
            let Some((group, rest)) = property.split_once('-') else {
                return String::new();
            };
            match (group, rest) {
                ("margin", "top" | "right" | "bottom" | "left") => {
                    let i = side(rest);
                    let m = &style.margin;
                    edge(
                        layout.map(|b| pick(&b.margin, i)),
                        size([m.top, m.right, m.bottom, m.left][i]),
                    )
                }
                ("padding", "top" | "right" | "bottom" | "left") => {
                    let i = side(rest);
                    let p = &style.padding;
                    edge(
                        layout.map(|b| pick(&b.padding, i)),
                        length([p.top, p.right, p.bottom, p.left][i]),
                    )
                }
                ("border", _) => {
                    let Some((edge_name, what)) = rest.split_once('-') else {
                        return String::new();
                    };
                    if !matches!(edge_name, "top" | "right" | "bottom" | "left") {
                        return String::new();
                    }
                    let i = side(edge_name);
                    match what {
                        "width" => px(pick(&style.border_width, i)),
                        "style" => {
                            let s = &style.border_style;
                            keyword(&[s.top, s.right, s.bottom, s.left][i])
                        }
                        "color" => {
                            let c = &style.border_color;
                            color([c.top, c.right, c.bottom, c.left][i])
                        }
                        _ => String::new(),
                    }
                }
                _ => String::new(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(html: &str) -> (Document, View) {
        let doc = luma_html::parse(html);
        let view = View::new(Viewport {
            width: 400.0,
            height: 300.0,
        });
        (doc, view)
    }

    fn find(doc: &Document, id: &str) -> NodeId {
        doc.descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some(id)))
            .unwrap()
    }

    #[test]
    fn media_queries_follow_the_viewport() {
        let (_, mut view) = view("");
        assert!(view.media_matches("(min-width: 300px)"));
        assert!(!view.media_matches("(min-width: 500px)"));
        assert!(view.media_matches("print, (max-width: 400px)"));
        assert!(!view.media_matches("(prefers-color-scheme: dark)"));
        view.color_scheme = ColorScheme::Dark;
        assert!(view.media_matches("(prefers-color-scheme: dark)"));
        assert!(view.media_matches(""));
    }

    #[test]
    fn boxes_are_measured() {
        let (doc, mut view) = view(
            "<body style='margin:0'><div id=a style='width:100px;height:50px;padding:5px;\
             border:1px solid red;margin:10px 20px;position:relative'>\
             <span id=b style='position:absolute;left:7px;top:9px'>x</span></div>\
             <div id=c style='display:none'></div><div style='height:1000px'></div>",
        );
        let a = find(&doc, "a");
        assert_eq!(
            view.border_box(&doc, 0, a),
            Some(Rect {
                x: 20.0,
                y: 10.0,
                width: 112.0,
                height: 62.0
            })
        );
        assert_eq!(view.padding_box(&doc, 0, a).map(|r| r.width), Some(110.0));
        assert_eq!(view.border_box(&doc, 0, find(&doc, "c")), None);
        assert_eq!(view.offset_parent(&doc, 0, find(&doc, "b")), Some(a));
        assert_eq!(view.document_size(&doc, 0), (400.0, 1082.0));
        view.scroll_to(&doc, 0, 50.0, 5000.0);
        assert_eq!(view.scroll, (0.0, 782.0));
    }

    #[test]
    fn computed_values_are_css_text() {
        let (doc, mut view) = view(
            "<body style='margin:0'><div id=a style='--gap: 4px 8px;display:inline-block;\
             width:50%;padding-left:1em;color:#f00;background:rgba(0,0,255,.5);\
             font-size:20px;border-top:2px dashed lime;opacity:.25;z-index:3;\
             position:relative;left:10%'>x</div>",
        );
        let a = find(&doc, "a");
        let mut get = |p: &str| view.computed(&doc, 0, a, p);
        assert_eq!(get("display"), "inline-block");
        assert_eq!(get("width"), "200px");
        assert_eq!(get("padding-left"), "20px");
        assert_eq!(get("color"), "rgb(255, 0, 0)");
        assert_eq!(get("background-color"), "rgba(0, 0, 255, 0.502)");
        assert_eq!(get("font-size"), "20px");
        assert_eq!(get("border-top-width"), "2px");
        assert_eq!(get("border-top-style"), "dashed");
        assert_eq!(get("opacity"), "0.25");
        assert_eq!(get("z-index"), "3");
        assert_eq!(get("left"), "10%");
        assert_eq!(get("--gap"), "4px 8px");
        assert_eq!(get("transform"), "none");
        assert_eq!(get("no-such-thing"), "");
    }
}
