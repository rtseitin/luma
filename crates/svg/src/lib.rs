//! SVG for Luma: a renderer for a defined subset of [SVG 2][svg2], built on
//! `tiny-skia` and Luma's own DOM and CSS crates.
//!
//! [`parse`] reads an SVG file with a small XML parser ([`xml`]);
//! [`from_element`] takes an inline `<svg>` already in an HTML document.
//! Both resolve the styled document into a scene of groups and paths
//! ([`scene`]), which [`Svg::render`] draws as vectors at any size and
//! device scale.
//!
//! [svg2]: https://www.w3.org/TR/SVG2/
//!
//! # Supported
//!
//! - Structure: `svg` (outer and nested, clipped to its viewport unless
//!   `overflow` is `visible` or `auto`), `g`, `a`, `defs`, `symbol`, `use`
//!   (same-document references only; a `use` of an `svg` or `symbol` sizes
//!   its viewport).
//! - Shapes: `rect` (with `rx`/`ry`), `circle`, `ellipse`, `line`,
//!   `polyline`, `polygon`, and `path` with full path-data syntax
//!   including arcs ([`path`]).
//! - `transform` (as an attribute or a CSS property), `viewBox`,
//!   `preserveAspectRatio`, lengths with units ([`geometry`]).
//! - Painting: fill and stroke with colours, `currentColor` (inherited as a
//!   keyword), linear and radial gradients (`href` inheritance, both unit
//!   systems, spread methods, fallback colours), stroke caps, joins, miter
//!   limits, and dashes; `opacity` as a composited layer; `clip-path` with
//!   `clipPath`, including `clip-path` on the clip path and its children.
//! - Styling ([`style`]): presentation attributes, `<style>` elements,
//!   `style` attributes, and for inline SVG the page's own stylesheets.
//! - Text: `text`, `tspan` and `a` with `x`/`y`/`dx`/`dy` (the first value
//!   of each list), fonts, `text-anchor` per chunk, and whitespace
//!   collapsing; glyphs come from Luma's bundled fonts as outlines, so
//!   fills, strokes, gradients and patterns all apply.
//! - `image` with `data:` URLs (PNG, JPEG, GIF, WebP, SVG), placed per
//!   `preserveAspectRatio`, with `image-rendering: pixelated`.
//! - `pattern` (units, `viewBox`, `patternTransform`, `href`), `marker`
//!   (`orient` including `auto-start-reverse`, `markerUnits`, `viewBox`,
//!   clipped unless `overflow` is visible), `mask` (luminance, both unit
//!   systems), and `filter` with `feGaussianBlur`, `feOffset`, `feFlood`,
//!   `feMerge`, `feComposite` (not `arithmetic`), `feDropShadow` and
//!   `feColorMatrix`; other primitives pass their input through.
//! - SMIL animation frozen at time 0 (see `smil`): `animate`, `set`,
//!   `animateColor` and `animateTransform` that begin at or before 0.
//!
//! # Not supported
//!
//! These draw nothing and never cause an error: `textPath`, per-character
//! position lists, `foreignObject`, external images, `animateMotion`, and
//! scripts. `switch` is treated as a group. Filters work in sRGB (not
//! `linearRGB`), on the whole group's layer. `@media` inside
//! stylesheets is ignored, `em`/`ex` units use a fixed 16 px font size, and
//! `transform` on the outermost `svg` is ignored.
//!
//! Deliberate differences from other renderers: entities defined in a
//! DOCTYPE are never expanded (see Safety), so files relying on them fail
//! to parse; and a root element written with a namespace prefix
//! (`<svg:svg>`) is not recognised. `tests/reference/README.md` records how
//! the renderer compares with resvg's reference images.
//!
//! # Safety
//!
//! Nothing outside the document is ever loaded: references are `#id` only.
//! The XML parser expands no custom entities, nesting is capped at
//! [`xml::MAX_DEPTH`], reference cycles are broken, and a scene may hold at
//! most [`scene::MAX_NODES`] nodes, so a hostile file can't loop or
//! explode.

use luma_css::Stylesheet;
use luma_dom::{Document, NodeId};
use tiny_skia::{Pixmap, PixmapMut, PixmapPaint, Rect, Transform};

pub mod geometry;
mod number;
pub mod path;
mod render;
pub mod scene;
mod smil;
pub mod style;
pub mod xml;

pub use style::Color;

use crate::geometry::{ViewBox, view_box_transform};
use crate::scene::{Group, SceneError, Viewport};
use crate::style::Rules;

/// The largest offscreen area, in device pixels, one SVG is drawn into.
/// Bigger visible areas are skipped rather than allocated.
pub const MAX_PIXELS: u64 = 64 * 1024 * 1024;

/// A parsed, styled SVG, ready to draw at any size.
#[derive(Debug, Clone)]
pub struct Svg {
    root: Group,
    viewport: Viewport,
}

/// The natural dimensions of an SVG, in CSS pixels. Any may be unknown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IntrinsicSize {
    /// From an absolute `width` on the root.
    pub width: Option<f32>,
    /// From an absolute `height` on the root.
    pub height: Option<f32>,
    /// Width ÷ height, from the two above or else from `viewBox`.
    pub ratio: Option<f32>,
}

/// Why an SVG could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SvgError {
    /// The file is not well-formed XML.
    Xml(xml::XmlError),
    /// The root element is not `svg`.
    NotSvg,
    /// The document expands to more than [`scene::MAX_NODES`] nodes.
    TooComplex,
}

impl std::fmt::Display for SvgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SvgError::Xml(e) => write!(f, "XML error at byte {}: {}", e.offset, e.message),
            SvgError::NotSvg => f.write_str("root element is not <svg>"),
            SvgError::TooComplex => f.write_str("SVG is too complex"),
        }
    }
}

impl std::error::Error for SvgError {}

impl From<SceneError> for SvgError {
    fn from(e: SceneError) -> Self {
        match e {
            SceneError::TooComplex => SvgError::TooComplex,
        }
    }
}

/// Whether a resource is SVG: declared as `image/svg+xml`, or its first
/// element (after a BOM, whitespace, XML declaration, comments, and
/// DOCTYPE) is `<svg`.
pub fn is_svg(bytes: &[u8], content_type: Option<&str>) -> bool {
    if content_type.is_some_and(|t| t.eq_ignore_ascii_case("image/svg+xml")) {
        return true;
    }
    let mut s = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    loop {
        s = s.trim_ascii_start();
        let skip_past = |s: &[u8], end: &[u8]| {
            s.windows(end.len())
                .position(|w| w == end)
                .map(|i| i + end.len())
        };
        if s.starts_with(b"<?") {
            let Some(n) = skip_past(s, b"?>") else {
                return false;
            };
            s = &s[n..];
        } else if s.starts_with(b"<!--") {
            let Some(n) = skip_past(s, b"-->") else {
                return false;
            };
            s = &s[n..];
        } else if s.starts_with(b"<!DOCTYPE") || s.starts_with(b"<!doctype") {
            let Some(n) = skip_past(s, b">") else {
                return false;
            };
            s = &s[n..];
        } else {
            return s.starts_with(b"<svg")
                && matches!(s.get(4), Some(b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'/'));
        }
    }
}

/// Parse an SVG file. Its own `<style>` elements are the only stylesheets.
pub fn parse(bytes: &[u8]) -> Result<Svg, SvgError> {
    let text = String::from_utf8_lossy(bytes);
    let mut doc = xml::parse_xml(&text).map_err(SvgError::Xml)?;
    let root = doc
        .children(doc.root())
        .find(|&n| doc.element(n).is_some())
        .ok_or(SvgError::NotSvg)?;
    if doc.element(root).is_none_or(|e| e.name != "svg") {
        return Err(SvgError::NotSvg);
    }
    if smil::has_animations(&doc, root) {
        smil::apply(&mut doc, root);
    }
    let rules = Rules::new(&own_style_sheets(&doc, doc.root()));
    let (root, viewport) = scene::build(&doc, root, &rules, Color::BLACK, None)?;
    Ok(Svg { root, viewport })
}

/// An inline `<svg>` element of an HTML document. `sheets` are the page's
/// stylesheets (they apply before the SVG's own `<style>` elements) and
/// `color` is the host element's computed `color`, for `currentColor`.
pub fn from_element(
    doc: &Document,
    svg: NodeId,
    sheets: &[Stylesheet],
    color: Color,
) -> Result<Svg, SvgError> {
    from_element_with_rules(doc, svg, &Rules::new(sheets), color)
}

/// [`from_element`] with the page's stylesheets already reduced to
/// [`Rules`], so that a page with many inline SVGs prepares them once.
pub fn from_element_with_rules(
    doc: &Document,
    svg: NodeId,
    page: &Rules,
    color: Color,
) -> Result<Svg, SvgError> {
    from_element_in_box(doc, svg, page, color, None)
}

/// [`from_element_with_rules`] for an `<svg>` whose CSS box size is known
/// (`box_size`, in CSS pixels). Without a `viewBox` or `width` and `height`
/// attributes, percentages inside it resolve against that size rather than
/// the default 300×150.
pub fn from_element_in_box(
    doc: &Document,
    svg: NodeId,
    page: &Rules,
    color: Color,
    box_size: Option<(f32, f32)>,
) -> Result<Svg, SvgError> {
    if doc.element(svg).is_none_or(|e| e.name != "svg") {
        return Err(SvgError::NotSvg);
    }
    let mut rules = page.clone();
    rules.extend(&own_style_sheets(doc, svg));
    let (root, viewport) = if smil::has_animations(doc, svg) {
        // Animations change attributes: apply them to a copy.
        let mut copy = doc.clone();
        smil::apply(&mut copy, svg);
        scene::build(&copy, svg, &rules, color, box_size)?
    } else {
        scene::build(doc, svg, &rules, color, box_size)?
    };
    Ok(Svg { root, viewport })
}

/// Stylesheets from `<style>` elements under `root`, in document order.
/// A `type` other than `text/css` (or empty) means the element isn't CSS.
fn own_style_sheets(doc: &Document, root: NodeId) -> Vec<Stylesheet> {
    doc.descendants(root)
        .filter(|&n| {
            doc.element(n).is_some_and(|e| {
                e.name == "style"
                    && e.attr("type").is_none_or(|t| {
                        t.trim().is_empty() || t.trim().eq_ignore_ascii_case("text/css")
                    })
            })
        })
        .map(|n| luma_css::parse_stylesheet(&doc.text_content(n)))
        .collect()
}

impl Svg {
    /// The natural size and aspect ratio.
    pub fn intrinsic(&self) -> IntrinsicSize {
        let v = &self.viewport;
        let ratio = match (v.width, v.height, v.view_box) {
            (Some(w), Some(h), _) if w > 0.0 && h > 0.0 => Some(w / h),
            (_, _, Some(vb)) => Some(vb.width / vb.height),
            _ => None,
        };
        IntrinsicSize {
            width: v.width,
            height: v.height,
            ratio,
        }
    }

    /// Draw onto `target` so the SVG's viewport fills `dest`, a rectangle
    /// in `target`'s device pixels. `scale` is device pixels per CSS pixel,
    /// used when the SVG has neither a `viewBox` nor a size to scale by.
    /// Drawing is clipped to `dest`.
    pub fn render(&self, target: &mut PixmapMut<'_>, dest: Rect, scale: f32) {
        // Only the visible part of `dest` gets an offscreen buffer.
        let left = dest.left().max(0.0).floor();
        let top = dest.top().max(0.0).floor();
        let right = dest.right().min(target.width() as f32).ceil();
        let bottom = dest.bottom().min(target.height() as f32).ceil();
        if right <= left || bottom <= top {
            return;
        }
        let (w, h) = ((right - left) as u32, (bottom - top) as u32);
        if u64::from(w) * u64::from(h) > MAX_PIXELS {
            return;
        }
        let Some(mut layer) = Pixmap::new(w, h) else {
            return;
        };
        let to_layer =
            Transform::from_translate(-left, -top).pre_concat(self.user_to_device(dest, scale));
        // Clip to `dest` itself, which may not be pixel-aligned.
        let mut clip = tiny_skia::Mask::new(w, h);
        if let Some(m) = &mut clip {
            m.fill_path(
                &tiny_skia::PathBuilder::from_rect(dest),
                tiny_skia::FillRule::Winding,
                true,
                Transform::from_translate(-left, -top),
            );
        }
        render::render_group(&self.root, &mut layer.as_mut(), to_layer, clip.as_ref());
        target.draw_pixmap(
            left as i32,
            top as i32,
            layer.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
    }

    /// Render to a new transparent pixmap of `width` × `height` pixels,
    /// scaling the whole SVG to fit it.
    pub fn render_to_pixmap(&self, width: u32, height: u32) -> Option<Pixmap> {
        let mut pixmap = Pixmap::new(width, height)?;
        let dest = Rect::from_xywh(0.0, 0.0, width as f32, height as f32)?;
        let intrinsic = self.intrinsic();
        let scale = intrinsic
            .width
            .filter(|w| *w > 0.0)
            .map_or(1.0, |w| width as f32 / w);
        self.render(&mut pixmap.as_mut(), dest, scale);
        Some(pixmap)
    }

    /// Maps SVG user units onto `dest`. Without a `viewBox`, one is
    /// synthesised from the intrinsic size (as browsers do for SVG
    /// images); without that either, one user unit is one CSS pixel.
    fn user_to_device(&self, dest: Rect, scale: f32) -> Transform {
        let v = &self.viewport;
        let view_box = v.view_box.or(match (v.width, v.height) {
            (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some(ViewBox {
                x: 0.0,
                y: 0.0,
                width: w,
                height: h,
            }),
            _ => None,
        });
        match view_box {
            Some(vb) => view_box_transform(
                vb,
                v.aspect,
                (dest.left(), dest.top(), dest.width(), dest.height()),
            ),
            None => {
                let s = if scale.is_finite() && scale > 0.0 {
                    scale
                } else {
                    1.0
                };
                Transform::from_row(s, 0.0, 0.0, s, dest.left(), dest.top())
            }
        }
    }
}
