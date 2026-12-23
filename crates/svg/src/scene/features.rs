//! Scene building for text, images, markers, patterns, masks and filters.

use std::sync::{Arc, OnceLock};

use luma_dom::{NodeData, NodeId};
use tiny_skia::{Path, PathBuilder, PathSegment, Rect, Transform};

use super::{
    Builder, ClipPath, CompositeOp, Effects, Filter, FilterInput, Group, ImageNode, Mask, Node,
    PaintSpec, PathNode, Primitive, PrimitiveKind, Region, SceneError, ServerPaint,
};
use crate::geometry::{Axis, Length, parse_length, parse_transform, view_box_transform};
use crate::number::Scanner;
use crate::style::{Color, SvgStyle, TextAnchor, compute, parse_color};

/// The fonts SVG text is drawn with: Luma's bundled faces.
fn fonts() -> &'static luma_text::FontContext {
    static FONTS: OnceLock<luma_text::FontContext> = OnceLock::new();
    FONTS.get_or_init(luma_text::FontContext::new)
}

/// The numbers of a list attribute (`x="1 2 3"`, `stdDeviation="2 3"`).
fn numbers(s: &str) -> Vec<f32> {
    let mut sc = Scanner::new(s);
    let mut out = Vec::new();
    sc.skip_wsp();
    while let Some(n) = sc.number() {
        out.push(n);
        sc.skip_comma_wsp();
    }
    out
}

/// A run of text in one style, with where it starts.
struct Piece {
    text: String,
    style: SvgStyle,
    /// An absolute position for its first character: starts a new chunk.
    x: Option<f32>,
    y: Option<f32>,
    dx: f32,
    dy: f32,
}

impl Builder<'_> {
    /// `<text>`: its characters, shaped and turned into glyph outlines,
    /// one path per run of text in one style. Each chunk (a run starting
    /// at an absolute position) is aligned by `text-anchor`.
    pub(super) fn text(
        &mut self,
        id: NodeId,
        style: &SvgStyle,
        size: (f32, f32),
    ) -> Result<Option<Node>, SceneError> {
        let mut pieces = Vec::new();
        let mut pending_space = false;
        let mut at_start = true;
        self.collect_text(
            id,
            style,
            size,
            &mut pieces,
            &mut pending_space,
            &mut at_start,
            0,
        )?;

        let mut chunks: Vec<(TextAnchor, f32, Vec<Node>)> = Vec::new();
        let (mut pen_x, mut pen_y) = (0.0f32, 0.0f32);
        for piece in pieces {
            let new_chunk = piece.x.is_some() || piece.y.is_some() || chunks.is_empty();
            pen_x = piece.x.unwrap_or(pen_x) + piece.dx;
            pen_y = piece.y.unwrap_or(pen_y) + piece.dy;
            if new_chunk {
                chunks.push((piece.style.text_anchor, pen_x, Vec::new()));
            }
            let s = &piece.style;
            let font = fonts().select(
                &s.font_family,
                s.font_weight,
                if s.italic {
                    luma_style::FontStyle::Italic
                } else {
                    luma_style::FontStyle::Normal
                },
            );
            let run = fonts().shape(font, s.font_size, &piece.text);
            let mut pb = PathBuilder::new();
            let mut x = pen_x;
            for g in &run.glyphs {
                if let Some(glyph) = fonts().glyph_path(font, s.font_size, g.id)
                    && let Some(placed) = glyph.transform(Transform::from_translate(
                        x + g.x_offset,
                        pen_y - g.y_offset,
                    ))
                {
                    pb.push_path(&placed);
                }
                x += g.advance;
            }
            pen_x = x;
            if s.hidden {
                continue;
            }
            let Some(path) = pb.finish() else {
                continue;
            };
            self.count()?;
            let fill = self.fill(s, &path, size);
            let stroke = self.stroke(s, &path, size);
            if (fill.is_some() || stroke.is_some())
                && let Some(chunk) = chunks.last_mut()
            {
                chunk
                    .2
                    .push(Node::Path(Box::new(PathNode { path, fill, stroke })));
            }
        }
        // Chunk widths: from each chunk's start to the next one's (or the
        // pen's end).
        let mut nodes = Vec::new();
        let count = chunks.len();
        let ends: Vec<f32> = (0..count)
            .map(|i| chunks.get(i + 1).map_or(pen_x, |c| c.1.max(chunks[i].1)))
            .collect();
        for (i, (anchor, start, children)) in chunks.into_iter().enumerate() {
            let width = (ends[i] - start).max(0.0);
            let shift = match anchor {
                TextAnchor::Start => 0.0,
                TextAnchor::Middle => -width / 2.0,
                TextAnchor::End => -width,
            };
            if children.is_empty() {
                continue;
            }
            nodes.push(Node::Group(Group {
                effects: None,
                transform: Transform::from_translate(shift, 0.0),
                opacity: 1.0,
                clip: None,
                children,
            }));
        }
        Ok((!nodes.is_empty()).then(|| {
            Node::Group(Group {
                effects: None,
                transform: Transform::identity(),
                opacity: 1.0,
                clip: None,
                children: nodes,
            })
        }))
    }

    /// Gather the text of `id` (a `text`, `tspan` or `a`) into pieces,
    /// collapsing whitespace as `xml:space="default"` does.
    #[allow(clippy::too_many_arguments)]
    fn collect_text(
        &mut self,
        id: NodeId,
        style: &SvgStyle,
        size: (f32, f32),
        out: &mut Vec<Piece>,
        pending_space: &mut bool,
        at_start: &mut bool,
        depth: usize,
    ) -> Result<(), SceneError> {
        if depth > 32 {
            return Ok(());
        }
        let first = |name: &str, axis: Axis| {
            self.attr(id, name).and_then(|v| {
                let v = v.split([' ', ',']).find(|p| !p.is_empty())?;
                parse_length(v).map(|l| l.resolve(size, axis))
            })
        };
        let mut x = first("x", Axis::X);
        let mut y = first("y", Axis::Y);
        let mut dx = first("dx", Axis::X).unwrap_or(0.0);
        let mut dy = first("dy", Axis::Y).unwrap_or(0.0);
        for child in self.doc.children(id).collect::<Vec<_>>() {
            match &self.doc.get(child).data {
                NodeData::Text(t) => {
                    let mut text = String::new();
                    for c in t.chars() {
                        match c {
                            '\n' | '\r' => {}
                            c if c.is_whitespace() => *pending_space = true,
                            c => {
                                if *pending_space && !*at_start {
                                    text.push(' ');
                                }
                                *pending_space = false;
                                *at_start = false;
                                text.push(c);
                            }
                        }
                    }
                    if text.is_empty() {
                        continue;
                    }
                    out.push(Piece {
                        text,
                        style: style.clone(),
                        x: x.take(),
                        y: y.take(),
                        dx: std::mem::take(&mut dx),
                        dy: std::mem::take(&mut dy),
                    });
                }
                NodeData::Element(e) if matches!(e.name.as_str(), "tspan" | "a") => {
                    self.count()?;
                    let s = compute(self.doc, child, self.rules, style);
                    if s.display_none {
                        continue;
                    }
                    // A tspan's own position applies to its first character;
                    // a pending one of the parent goes to it too.
                    let before = out.len();
                    self.collect_text(child, &s, size, out, pending_space, at_start, depth + 1)?;
                    if let Some(p) = out.get_mut(before) {
                        if p.x.is_none() {
                            p.x = x.take();
                        }
                        if p.y.is_none() {
                            p.y = y.take();
                        }
                        p.dx += std::mem::take(&mut dx);
                        p.dy += std::mem::take(&mut dy);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// `<image>` with a `data:` URL: decoded and placed per
    /// `preserveAspectRatio`. Other URLs are never fetched.
    pub(super) fn image(&mut self, id: NodeId, style: &SvgStyle, size: (f32, f32)) -> Option<Node> {
        let href = self
            .attr(id, "href")
            .or_else(|| self.attr(id, "xlink:href"))?;
        let pixmap = Arc::new(decode_data_image(href)?);
        let (iw, ih) = (pixmap.width() as f32, pixmap.height() as f32);
        let x = self.len(id, "x", size, Axis::X, 0.0);
        let y = self.len(id, "y", size, Axis::Y, 0.0);
        let opt = |name: &str, axis: Axis| {
            self.attr(id, name)
                .and_then(parse_length)
                .map(|l| l.resolve(size, axis))
        };
        // `auto` sizes come from the image, keeping its ratio.
        let (w, h) = match (opt("width", Axis::X), opt("height", Axis::Y)) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, w * ih / iw),
            (None, Some(h)) => (h * iw / ih, h),
            (None, None) => (iw, ih),
        };
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let (_, aspect) = self.view_box_of(id);
        let vb = crate::geometry::ViewBox {
            x: 0.0,
            y: 0.0,
            width: iw,
            height: ih,
        };
        let t = view_box_transform(vb, aspect, (x, y, w, h));
        let dest = Rect::from_xywh(t.tx, t.ty, iw * t.sx, ih * t.sy)?;
        let viewport = Rect::from_xywh(x, y, w, h)?;
        Some(Node::Image(Box::new(ImageNode {
            pixmap,
            dest,
            viewport,
            pixelated: style.pixelated,
        })))
    }

    /// The marker instances for a shape whose geometry is `path`.
    pub(super) fn markers(
        &mut self,
        style: &SvgStyle,
        path: &Path,
        size: (f32, f32),
    ) -> Result<Vec<Node>, SceneError> {
        if style.markers.iter().all(Option::is_none) {
            return Ok(Vec::new());
        }
        let vertices = vertices(path);
        let n = vertices.len();
        let stroke_width = style.stroke_width.resolve(size, Axis::Other);
        let mut out = Vec::new();
        for (i, &(x, y, angle_in, angle_out)) in vertices.iter().enumerate() {
            let slot = if i == 0 {
                0
            } else if i + 1 == n {
                2
            } else {
                1
            };
            let Some(marker) = style.markers[slot]
                .as_ref()
                .and_then(|m| self.ids.get(m))
                .copied()
                .filter(|&m| self.name(m) == "marker")
            else {
                continue;
            };
            if self.reference_stack.contains(&marker) {
                continue;
            }
            let angle = match self.attr(marker, "orient").map(str::trim) {
                Some("auto") => bisect(angle_in, angle_out, i, n),
                Some("auto-start-reverse") => {
                    let a = bisect(angle_in, angle_out, i, n);
                    if i == 0 { a + 180.0 } else { a }
                }
                Some(a) => a
                    .trim_end_matches("deg")
                    .trim()
                    .parse::<f32>()
                    .unwrap_or(0.0),
                None => 0.0,
            };
            let mw = self.len(marker, "markerWidth", size, Axis::X, 3.0);
            let mh = self.len(marker, "markerHeight", size, Axis::Y, 3.0);
            if mw <= 0.0 || mh <= 0.0 {
                continue;
            }
            let scale = if self.attr(marker, "markerUnits") == Some("userSpaceOnUse") {
                1.0
            } else {
                stroke_width
            };
            let (vb, aspect) = self.view_box_of(marker);
            let inner = match vb {
                Some(vb) => view_box_transform(vb, aspect, (0.0, 0.0, mw, mh)),
                None => Transform::identity(),
            };
            let ref_x = self.len(marker, "refX", size, Axis::X, 0.0);
            let ref_y = self.len(marker, "refY", size, Axis::Y, 0.0);
            let mut r = tiny_skia::Point::from_xy(ref_x, ref_y);
            inner.map_point(&mut r);
            let r = (r.x, r.y);
            let placement = Transform::from_translate(x, y)
                .pre_concat(Transform::from_rotate(angle))
                .pre_concat(Transform::from_scale(scale, scale))
                .pre_concat(Transform::from_translate(-r.0, -r.1));
            self.count()?;
            self.reference_stack.push(marker);
            let marker_style = self.style_of(marker);
            let content_size = vb.map_or((mw, mh), |v| (v.width, v.height));
            let children = self.children(marker, &marker_style, content_size);
            self.reference_stack.pop();
            let children = children?;
            if children.is_empty() {
                continue;
            }
            let clip = if self.overflow_visible(marker) {
                None
            } else {
                // Markers clip to their viewport unless overflow is visible.
                ClipPath::rect(0.0, 0.0, mw, mh)
            };
            out.push(Node::Group(Group {
                effects: None,
                transform: placement,
                opacity: 1.0,
                clip,
                children: vec![Node::Group(Group {
                    effects: None,
                    transform: inner,
                    opacity: 1.0,
                    clip: None,
                    children,
                })],
            }));
        }
        Ok(out)
    }

    /// A `<pattern>` paint server.
    pub(super) fn pattern(
        &mut self,
        server: NodeId,
        opacity: f32,
        path: &Path,
        size: (f32, f32),
    ) -> ServerPaint {
        if self.reference_stack.contains(&server) {
            return ServerPaint::Invalid;
        }
        // Attributes and content may come from `href`ed patterns.
        let mut chain = vec![server];
        while let Some(&last) = chain.last() {
            match self.href(last) {
                Some(next)
                    if self.name(next) == "pattern"
                        && !chain.contains(&next)
                        && chain.len() < super::MAX_CHAIN =>
                {
                    chain.push(next)
                }
                _ => break,
            }
        }
        let attr = |name: &str| chain.iter().find_map(|&p| self.attr(p, name));
        let content_owner = chain
            .iter()
            .copied()
            .find(|&p| self.doc.children(p).any(|c| self.doc.element(c).is_some()));
        let Some(content_owner) = content_owner else {
            return ServerPaint::Nothing;
        };
        let bbox = path.bounds();
        let units_bbox = attr("patternUnits") != Some("userSpaceOnUse");
        let length = |name: &str, axis: Axis, b: f32, origin: f32| {
            let l = attr(name).and_then(parse_length).unwrap_or(Length::Px(0.0));
            if units_bbox {
                let f = match l {
                    Length::Px(v) => v,
                    Length::Percent(p) => p / 100.0,
                };
                origin + f * b
            } else {
                l.resolve(size, axis)
            }
        };
        let x = length("x", Axis::X, bbox.width(), bbox.left());
        let y = length("y", Axis::Y, bbox.height(), bbox.top());
        let w = length("width", Axis::X, bbox.width(), 0.0);
        let h = length("height", Axis::Y, bbox.height(), 0.0);
        if w <= 0.0 || h <= 0.0 || !w.is_finite() || !h.is_finite() {
            return ServerPaint::Nothing;
        }
        let view_box = attr("viewBox").and_then(crate::geometry::parse_view_box);
        let aspect = attr("preserveAspectRatio")
            .map(crate::geometry::parse_aspect_ratio)
            .unwrap_or_default();
        // Content coordinates within the tile (tile origin at 0,0).
        let content = match view_box {
            Some(vb) => view_box_transform(vb, aspect, (0.0, 0.0, w, h)),
            None if attr("patternContentUnits") == Some("objectBoundingBox") => {
                Transform::from_row(bbox.width(), 0.0, 0.0, bbox.height(), 0.0, 0.0)
            }
            // Content coordinates start at the tile's corner.
            None => Transform::identity(),
        };
        let pattern_transform =
            attr("patternTransform").map_or(Transform::identity(), parse_transform);
        self.reference_stack.push(server);
        let style = self.style_of(content_owner);
        let children = self.children(content_owner, &style, size);
        self.reference_stack.pop();
        let Ok(children) = children else {
            return ServerPaint::Invalid;
        };
        let tile = Group {
            effects: None,
            transform: content,
            opacity: 1.0,
            clip: None,
            children,
        };
        ServerPaint::Paint(PaintSpec::Pattern {
            tile: Arc::new(tile),
            rect: (0.0, 0.0, w, h),
            transform: pattern_transform.pre_concat(Transform::from_translate(x, y)),
            opacity,
        })
    }

    /// The mask and filter an element's style asks for.
    pub(super) fn effects(
        &mut self,
        style: &SvgStyle,
        size: (f32, f32),
    ) -> Result<Option<Arc<Effects>>, SceneError> {
        let lookup = |id: &Option<String>, kind: &str, b: &Self| {
            id.as_ref()
                .and_then(|i| b.ids.get(i))
                .copied()
                .filter(|&n| b.name(n) == kind && !b.reference_stack.contains(&n))
        };
        let mask_node = lookup(&style.mask, "mask", self);
        let filter_node = lookup(&style.filter, "filter", self);
        if mask_node.is_none() && filter_node.is_none() {
            return Ok(None);
        }
        let mut effects = Effects::default();
        if let Some(m) = mask_node {
            self.reference_stack.push(m);
            let mask_style = self.style_of(m);
            let children = self.children(m, &mask_style, size);
            self.reference_stack.pop();
            effects.mask = Some(Mask {
                region: self.region(m, "maskUnits", size),
                content: Group {
                    effects: None,
                    transform: Transform::identity(),
                    opacity: 1.0,
                    clip: None,
                    children: children?,
                },
                content_bbox_units: self.attr(m, "maskContentUnits") == Some("objectBoundingBox"),
            });
        }
        if let Some(f) = filter_node {
            effects.filter = Some(self.filter(f, size));
        }
        Ok(Some(Arc::new(effects)))
    }

    /// A mask or filter region (default `-10% -10% 120% 120%` of the
    /// bounding box).
    fn region(&self, id: NodeId, units_attr: &str, size: (f32, f32)) -> Region {
        let bbox_units = self.attr(id, units_attr) != Some("userSpaceOnUse");
        let get =
            |name: &str, axis: Axis, default: f32| match self.attr(id, name).and_then(parse_length)
            {
                Some(l) if bbox_units => match l {
                    Length::Px(v) => v,
                    Length::Percent(p) => p / 100.0,
                },
                Some(l) => l.resolve(size, axis),
                None if bbox_units => default,
                None => match axis {
                    Axis::X => size.0 * default,
                    _ => size.1 * default,
                },
            };
        Region {
            rect: (
                get("x", Axis::X, -0.1),
                get("y", Axis::Y, -0.1),
                get("width", Axis::X, 1.2),
                get("height", Axis::Y, 1.2),
            ),
            bbox_units,
        }
    }

    /// A `<filter>` and its supported primitives (others pass their
    /// input through).
    fn filter(&mut self, id: NodeId, size: (f32, f32)) -> Filter {
        let input = |b: &Self, n: NodeId, name: &str| match b.attr(n, name).map(str::trim) {
            None | Some("") => FilterInput::Previous,
            Some("SourceGraphic") => FilterInput::SourceGraphic,
            Some("SourceAlpha") => FilterInput::SourceAlpha,
            Some(other) => FilterInput::Named(other.to_owned()),
        };
        let pair = |b: &Self, n: NodeId, name: &str| {
            let v = b.attr(n, name).map(numbers).unwrap_or_default();
            match v.as_slice() {
                [a] => (*a, *a),
                [a, c, ..] => (*a, *c),
                [] => (0.0, 0.0),
            }
        };
        let num = |b: &Self, n: NodeId, name: &str, d: f32| {
            b.attr(n, name)
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(d)
        };
        let flood = |b: &Self, n: NodeId| {
            let s = b.style_of(n);
            let color = b
                .attr(n, "flood-color")
                .and_then(|c| parse_color(c, s.color))
                .unwrap_or(Color::BLACK);
            let opacity = num(b, n, "flood-opacity", 1.0).clamp(0.0, 1.0);
            Color {
                a: (f32::from(color.a) * opacity).round() as u8,
                ..color
            }
        };
        let mut primitives = Vec::new();
        for child in self.doc.children(id).collect::<Vec<_>>() {
            let name = self.name(child).to_owned();
            let kind = match name.as_str() {
                "feGaussianBlur" => {
                    let (sx, sy) = pair(self, child, "stdDeviation");
                    PrimitiveKind::Blur(sx.max(0.0), sy.max(0.0))
                }
                "feOffset" => {
                    PrimitiveKind::Offset(num(self, child, "dx", 0.0), num(self, child, "dy", 0.0))
                }
                "feFlood" => PrimitiveKind::Flood(flood(self, child)),
                "feMerge" => PrimitiveKind::Merge(
                    self.doc
                        .children(child)
                        .filter(|&c| self.name(c) == "feMergeNode")
                        .map(|c| input(self, c, "in"))
                        .collect(),
                ),
                "feComposite" => PrimitiveKind::Composite(match self.attr(child, "operator") {
                    Some("in") => CompositeOp::In,
                    Some("out") => CompositeOp::Out,
                    Some("atop") => CompositeOp::Atop,
                    Some("xor") => CompositeOp::Xor,
                    _ => CompositeOp::Over,
                }),
                "feDropShadow" => {
                    let (sx, sy) = match self.attr(child, "stdDeviation") {
                        Some(_) => pair(self, child, "stdDeviation"),
                        None => (2.0, 2.0),
                    };
                    PrimitiveKind::DropShadow {
                        dx: num(self, child, "dx", 2.0),
                        dy: num(self, child, "dy", 2.0),
                        std: (sx.max(0.0), sy.max(0.0)),
                        color: flood(self, child),
                    }
                }
                "feColorMatrix" => PrimitiveKind::ColorMatrix(color_matrix(
                    self.attr(child, "type").unwrap_or("matrix"),
                    self.attr(child, "values"),
                )),
                // Unsupported primitives pass their input through.
                n if n.starts_with("fe") => PrimitiveKind::Offset(0.0, 0.0),
                _ => continue,
            };
            primitives.push(Primitive {
                kind,
                input: input(self, child, "in"),
                input2: input(self, child, "in2"),
                result: self.attr(child, "result").map(str::to_owned),
            });
        }
        Filter {
            region: self.region(id, "filterUnits", size),
            primitives,
        }
    }
}

/// A `feColorMatrix` as a 4×5 matrix.
fn color_matrix(kind: &str, values: Option<&str>) -> [f32; 20] {
    let identity = [
        1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        1.0, 0.0,
    ];
    let v = values.map(numbers).unwrap_or_default();
    match kind {
        "matrix" if v.len() == 20 => v.try_into().unwrap_or(identity),
        "saturate" => {
            let s = v.first().copied().unwrap_or(1.0);
            [
                0.213 + 0.787 * s,
                0.715 - 0.715 * s,
                0.072 - 0.072 * s,
                0.0,
                0.0,
                0.213 - 0.213 * s,
                0.715 + 0.285 * s,
                0.072 - 0.072 * s,
                0.0,
                0.0,
                0.213 - 0.213 * s,
                0.715 - 0.715 * s,
                0.072 + 0.928 * s,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                1.0,
                0.0,
            ]
        }
        "hueRotate" => {
            let a = v.first().copied().unwrap_or(0.0).to_radians();
            let (s, c) = a.sin_cos();
            [
                0.213 + c * 0.787 - s * 0.213,
                0.715 - c * 0.715 - s * 0.715,
                0.072 - c * 0.072 + s * 0.928,
                0.0,
                0.0,
                0.213 - c * 0.213 + s * 0.143,
                0.715 + c * 0.285 + s * 0.140,
                0.072 - c * 0.072 - s * 0.283,
                0.0,
                0.0,
                0.213 - c * 0.213 - s * 0.787,
                0.715 - c * 0.715 + s * 0.715,
                0.072 + c * 0.928 + s * 0.072,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                1.0,
                0.0,
            ]
        }
        "luminanceToAlpha" => [
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.2125,
            0.7154, 0.0721, 0.0, 0.0,
        ],
        _ => identity,
    }
}

/// The marker angle at vertex `i` of `n`: the incoming direction at the
/// end, the outgoing at the start, their bisector between.
fn bisect(angle_in: Option<f32>, angle_out: Option<f32>, i: usize, n: usize) -> f32 {
    match (angle_in, angle_out) {
        (Some(a), Some(b)) if i > 0 && i + 1 < n => {
            let mut d = b - a;
            while d > 180.0 {
                d -= 360.0;
            }
            while d < -180.0 {
                d += 360.0;
            }
            a + d / 2.0
        }
        (Some(a), _) if i > 0 => a,
        (_, Some(b)) => b,
        (Some(a), None) => a,
        (None, None) => 0.0,
    }
}

/// The vertices of a path with the directions (degrees) of the segments
/// arriving at and leaving each.
fn vertices(path: &Path) -> Vec<(f32, f32, Option<f32>, Option<f32>)> {
    let mut out: Vec<(f32, f32, Option<f32>, Option<f32>)> = Vec::new();
    let mut start = (0.0f32, 0.0f32);
    let mut current = (0.0f32, 0.0f32);
    let dir = |from: (f32, f32), to: (f32, f32)| {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        (dx != 0.0 || dy != 0.0).then(|| dy.atan2(dx).to_degrees())
    };
    type Vertex = (f32, f32, Option<f32>, Option<f32>);
    let push_segment = |out: &mut Vec<Vertex>,
                        from: (f32, f32),
                        c1: (f32, f32),
                        c2: (f32, f32),
                        to: (f32, f32)| {
        let leave = dir(from, c1)
            .or_else(|| dir(from, c2))
            .or_else(|| dir(from, to));
        let arrive = dir(c2, to)
            .or_else(|| dir(c1, to))
            .or_else(|| dir(from, to));
        if let Some(last) = out.last_mut() {
            last.3 = leave;
        }
        out.push((to.0, to.1, arrive, None));
    };
    for seg in path.segments() {
        match seg {
            PathSegment::MoveTo(p) => {
                current = (p.x, p.y);
                start = current;
                out.push((p.x, p.y, None, None));
            }
            PathSegment::LineTo(p) => {
                let to = (p.x, p.y);
                push_segment(&mut out, current, to, to, to);
                current = to;
            }
            PathSegment::QuadTo(c, p) => {
                let to = (p.x, p.y);
                push_segment(&mut out, current, (c.x, c.y), (c.x, c.y), to);
                current = to;
            }
            PathSegment::CubicTo(c1, c2, p) => {
                let to = (p.x, p.y);
                push_segment(&mut out, current, (c1.x, c1.y), (c2.x, c2.y), to);
                current = to;
            }
            PathSegment::Close => {
                if current != start {
                    push_segment(&mut out, current, start, start, start);
                }
                current = start;
            }
        }
    }
    out
}

/// Decode a `data:` URL holding a PNG, JPEG, GIF, WebP or SVG image into
/// a premultiplied pixmap.
fn decode_data_image(href: &str) -> Option<tiny_skia::Pixmap> {
    let rest = href.trim().strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let bytes = if meta.to_ascii_lowercase().ends_with(";base64") {
        base64(payload)?
    } else {
        percent_decode(payload)
    };
    if crate::is_svg(&bytes, None) {
        let svg = crate::parse(&bytes).ok()?;
        let i = svg.intrinsic();
        let w = i.width.unwrap_or(300.0).clamp(1.0, 4096.0);
        let h = i.height.unwrap_or(150.0).clamp(1.0, 4096.0);
        return svg.render_to_pixmap(w as u32, h as u32);
    }
    let decoded = image::load_from_memory(&bytes).ok()?.to_rgba8();
    let (w, h) = decoded.dimensions();
    if u64::from(w) * u64::from(h) > crate::MAX_PIXELS {
        return None;
    }
    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
    for (dst, src) in pixmap.pixels_mut().iter_mut().zip(decoded.pixels()) {
        let [r, g, b, a] = src.0;
        *dst = tiny_skia::ColorU8::from_rgba(r, g, b, a).premultiply();
    }
    Some(pixmap)
}

fn base64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            c if c.is_ascii_whitespace() => continue,
            b'%' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
#[test]
fn percent_decoding_survives_any_text() {
    assert_eq!(percent_decode("%41%aé%"), "A%aé%".as_bytes());
}

/// `%XX` escapes to bytes; anything malformed is kept as is.
fn percent_decode(s: &str) -> Vec<u8> {
    let hex = |c: u8| (c as char).to_digit(16);
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    out
}
