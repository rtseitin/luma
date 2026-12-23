//! Drawing a scene with `tiny_skia`.

use std::collections::HashMap;

use tiny_skia::{
    FillRule as SkiaFillRule, FilterQuality, GradientStop, LinearGradient, Mask, Paint,
    PathBuilder, Pattern, Pixmap, PixmapMut, PixmapPaint, Point, RadialGradient, Rect, Shader,
    SpreadMode, Transform,
};

use crate::scene::{
    ClipPath, CompositeOp, Filter, FilterInput, Group, Node, PaintSpec, PrimitiveKind, Region,
};
use crate::style::FillRule;

/// Draw `group` into `pixmap` with the device transform `ts`, clipped by
/// `mask` if given.
pub(crate) fn render_group(
    group: &Group,
    pixmap: &mut PixmapMut<'_>,
    ts: Transform,
    mask: Option<&Mask>,
) {
    let ts = ts.pre_concat(group.transform);
    let (w, h) = (pixmap.width(), pixmap.height());

    // Combine this group's clip with the inherited one.
    let own_mask = match &group.clip {
        Some(clip) => match clip_mask(clip, bbox(&group.children, Transform::identity()), ts, w, h)
        {
            Some(mut m) => {
                if let Some(parent) = mask {
                    intersect(&mut m, parent);
                }
                Some(m)
            }
            // A degenerate bounding box with bbox units clips everything.
            None => return,
        },
        None => None,
    };
    let mask = own_mask.as_ref().or(mask);

    if group.opacity >= 1.0 && group.effects.is_none() {
        draw_children(&group.children, pixmap, ts, mask);
        return;
    }
    if group.opacity <= 0.0 {
        return;
    }
    // Children are drawn into a layer and composited once, so overlaps
    // inside the group don't double up the transparency, and so filters
    // and masks see the whole group.
    let Some(mut layer) = Pixmap::new(w, h) else {
        return;
    };
    draw_children(&group.children, &mut layer.as_mut(), ts, None);
    let mut combined: Option<Mask> = None;
    if let Some(effects) = &group.effects {
        let b = bbox(&group.children, Transform::identity());
        if let Some(f) = &effects.filter {
            match apply_filter(f, layer, ts, b) {
                Some(l) => layer = l,
                None => return,
            }
        }
        if let Some(m) = &effects.mask {
            let Some(mut mm) = mask_of(m, ts, b, w, h) else {
                return;
            };
            if let Some(parent) = mask {
                intersect(&mut mm, parent);
            }
            combined = Some(mm);
        }
    }
    let paint = PixmapPaint {
        opacity: group.opacity,
        ..PixmapPaint::default()
    };
    pixmap.draw_pixmap(
        0,
        0,
        layer.as_ref(),
        &paint,
        Transform::identity(),
        combined.as_ref().or(mask),
    );
}

/// A region in user space: `objectBoundingBox` fractions resolved
/// against `bbox`. `None` when that is missing or empty.
fn region_rect(region: &Region, bbox: Option<Rect>) -> Option<Rect> {
    let (x, y, w, h) = region.rect;
    if region.bbox_units {
        let b = bbox.filter(|b| b.width() > 0.0 && b.height() > 0.0)?;
        Rect::from_xywh(
            b.left() + x * b.width(),
            b.top() + y * b.height(),
            w * b.width(),
            h * b.height(),
        )
    } else {
        Rect::from_xywh(x, y, w, h)
    }
}

/// The coverage a `<mask>` gives: its content's luminance times alpha,
/// inside the mask region. `None` hides everything.
fn mask_of(
    m: &crate::scene::Mask,
    ts: Transform,
    bbox: Option<Rect>,
    w: u32,
    h: u32,
) -> Option<Mask> {
    let region = region_rect(&m.region, bbox)?;
    let mut content_ts = ts;
    if m.content_bbox_units {
        let b = bbox.filter(|b| b.width() > 0.0 && b.height() > 0.0)?;
        content_ts = ts.pre_concat(Transform::from_row(
            b.width(),
            0.0,
            0.0,
            b.height(),
            b.left(),
            b.top(),
        ));
    }
    let mut region_mask = Mask::new(w, h)?;
    mask_fill_safe(
        &mut region_mask,
        &PathBuilder::from_rect(region),
        SkiaFillRule::Winding,
        ts,
    );
    let mut pix = Pixmap::new(w, h)?;
    render_group(
        &m.content,
        &mut pix.as_mut(),
        content_ts,
        Some(&region_mask),
    );
    let mut out = Mask::new(w, h)?;
    for (d, p) in out.data_mut().iter_mut().zip(pix.pixels()) {
        // Premultiplied channels: luminance already times alpha.
        let lum = 0.2125 * f32::from(p.red())
            + 0.7154 * f32::from(p.green())
            + 0.0721 * f32::from(p.blue());
        *d = lum.round().clamp(0.0, 255.0) as u8;
    }
    Some(out)
}

fn draw_children(
    children: &[Node],
    pixmap: &mut PixmapMut<'_>,
    ts: Transform,
    mask: Option<&Mask>,
) {
    for child in children {
        match child {
            Node::Group(g) => render_group(g, pixmap, ts, mask),
            Node::Path(p) => {
                if let Some(fill) = &p.fill {
                    let tile = pattern_tile(&fill.paint, ts);
                    if let Some(shader) = shader(&fill.paint, tile.as_ref()) {
                        let paint = Paint {
                            shader,
                            anti_alias: true,
                            ..Paint::default()
                        };
                        fill_safe(pixmap, &p.path, paint, skia_rule(fill.rule), ts, mask);
                    }
                }
                if let Some(stroke) = &p.stroke {
                    let tile = pattern_tile(&stroke.paint, ts);
                    if let Some(shader) = shader(&stroke.paint, tile.as_ref()) {
                        let paint = Paint {
                            shader,
                            anti_alias: true,
                            ..Paint::default()
                        };
                        // Stroke in user space, then fill the outline.
                        let res = tiny_skia::PathStroker::compute_resolution_scale(&ts);
                        let dashed = match &stroke.stroke.dash {
                            Some(d) => p.path.dash(d, res),
                            None => Some(p.path.clone()),
                        };
                        if let Some(outline) =
                            dashed.and_then(|path| path.stroke(&stroke.stroke, res))
                        {
                            fill_safe(pixmap, &outline, paint, SkiaFillRule::Winding, ts, mask);
                        }
                    }
                }
            }
            Node::Image(img) => {
                let (pw, ph) = (img.pixmap.width() as f32, img.pixmap.height() as f32);
                let Some(area) = intersection(img.viewport, img.dest) else {
                    continue;
                };
                let shader = Pattern::new(
                    (*img.pixmap).as_ref(),
                    SpreadMode::Pad,
                    if img.pixelated {
                        FilterQuality::Nearest
                    } else {
                        FilterQuality::Bilinear
                    },
                    1.0,
                    Transform::from_row(
                        img.dest.width() / pw,
                        0.0,
                        0.0,
                        img.dest.height() / ph,
                        img.dest.left(),
                        img.dest.top(),
                    ),
                );
                let paint = Paint {
                    shader,
                    anti_alias: true,
                    ..Paint::default()
                };
                fill_safe(
                    pixmap,
                    &PathBuilder::from_rect(area),
                    paint,
                    SkiaFillRule::Winding,
                    ts,
                    mask,
                );
            }
        }
    }
}

/// Device coordinates beyond this are clamped: `tiny_skia` can't
/// rasterise paths that reach astronomically far.
const DEVICE_LIMIT: f32 = 1.0e6;

/// `path` in device space (`ts` applied), with coordinates clamped to
/// [`DEVICE_LIMIT`]. Only geometry far offscreen changes.
fn device_path(path: &tiny_skia::Path, ts: Transform) -> Option<tiny_skia::Path> {
    let p = path.clone().transform(ts)?;
    let b = p.bounds();
    let inside = |v: f32| (-DEVICE_LIMIT..=DEVICE_LIMIT).contains(&v);
    if inside(b.left()) && inside(b.right()) && inside(b.top()) && inside(b.bottom()) {
        return Some(p);
    }
    let c = |pt: Point| {
        (
            pt.x.clamp(-DEVICE_LIMIT, DEVICE_LIMIT),
            pt.y.clamp(-DEVICE_LIMIT, DEVICE_LIMIT),
        )
    };
    let mut pb = PathBuilder::new();
    for seg in p.segments() {
        match seg {
            tiny_skia::PathSegment::MoveTo(a) => {
                let a = c(a);
                pb.move_to(a.0, a.1);
            }
            tiny_skia::PathSegment::LineTo(a) => {
                let a = c(a);
                pb.line_to(a.0, a.1);
            }
            tiny_skia::PathSegment::QuadTo(a, b) => {
                let (a, b) = (c(a), c(b));
                pb.quad_to(a.0, a.1, b.0, b.1);
            }
            tiny_skia::PathSegment::CubicTo(a, b, d) => {
                let (a, b, d) = (c(a), c(b), c(d));
                pb.cubic_to(a.0, a.1, b.0, b.1, d.0, d.1);
            }
            tiny_skia::PathSegment::Close => pb.close(),
        }
    }
    pb.finish()
}

/// Fill `path` drawn with `ts`, safely (see [`device_path`]). The
/// shader is in the path's coordinates.
fn fill_safe(
    pixmap: &mut PixmapMut<'_>,
    path: &tiny_skia::Path,
    mut paint: Paint<'_>,
    rule: SkiaFillRule,
    ts: Transform,
    mask: Option<&Mask>,
) {
    if !ts.is_finite() {
        return;
    }
    let Some(dp) = device_path(path, ts) else {
        return;
    };
    paint.shader.transform(ts);
    pixmap.fill_path(&dp, &paint, rule, Transform::identity(), mask);
}

/// Add `path` drawn with `ts` to `mask`, safely.
fn mask_fill_safe(mask: &mut Mask, path: &tiny_skia::Path, rule: SkiaFillRule, ts: Transform) {
    if !ts.is_finite() {
        return;
    }
    if let Some(dp) = device_path(path, ts) {
        mask.fill_path(&dp, rule, true, Transform::identity());
    }
}

fn skia_rule(rule: FillRule) -> SkiaFillRule {
    match rule {
        FillRule::NonZero => SkiaFillRule::Winding,
        FillRule::EvenOdd => SkiaFillRule::EvenOdd,
    }
}

fn skia_color(c: crate::style::Color) -> tiny_skia::Color {
    tiny_skia::Color::from_rgba8(c.r, c.g, c.b, c.a)
}

fn intersection(a: Rect, b: Rect) -> Option<Rect> {
    Rect::from_ltrb(
        a.left().max(b.left()),
        a.top().max(b.top()),
        a.right().min(b.right()),
        a.bottom().min(b.bottom()),
    )
}

/// A pattern's tile rendered at the device resolution of `ts`, with the
/// scale it was rendered at.
fn pattern_tile(paint: &PaintSpec, ts: Transform) -> Option<(Pixmap, f32, f32)> {
    let PaintSpec::Pattern {
        tile,
        rect,
        transform,
        ..
    } = paint
    else {
        return None;
    };
    let full = ts.pre_concat(*transform);
    let scale = (full.sx * full.sy - full.kx * full.ky).abs().sqrt();
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let (w, h) = (rect.2, rect.3);
    let pw = (w * scale).ceil().clamp(1.0, 2048.0);
    let ph = (h * scale).ceil().clamp(1.0, 2048.0);
    let mut pix = Pixmap::new(pw as u32, ph as u32)?;
    let (fx, fy) = (pw / w, ph / h);
    render_group(
        tile,
        &mut pix.as_mut(),
        Transform::from_row(fx, 0.0, 0.0, fy, -rect.0 * fx, -rect.1 * fy),
        None,
    );
    Some((pix, fx, fy))
}

fn shader<'a>(paint: &PaintSpec, tile: Option<&'a (Pixmap, f32, f32)>) -> Option<Shader<'a>> {
    match paint {
        PaintSpec::Pattern {
            rect,
            transform,
            opacity,
            ..
        } => {
            let (pix, fx, fy) = tile?;
            Some(Pattern::new(
                pix.as_ref(),
                SpreadMode::Repeat,
                FilterQuality::Bicubic,
                *opacity,
                transform
                    .pre_concat(Transform::from_translate(rect.0, rect.1))
                    .pre_concat(Transform::from_scale(1.0 / fx, 1.0 / fy)),
            ))
        }
        PaintSpec::Solid(c) => Some(Shader::SolidColor(skia_color(*c))),
        PaintSpec::Linear { start, end, common } => LinearGradient::new(
            Point::from_xy(start.0, start.1),
            Point::from_xy(end.0, end.1),
            stops(&common.stops),
            common.spread,
            common.transform,
        ),
        PaintSpec::Radial {
            focal,
            focal_radius,
            center,
            radius,
            common,
        } => RadialGradient::new(
            Point::from_xy(focal.0, focal.1),
            *focal_radius,
            Point::from_xy(center.0, center.1),
            *radius,
            stops(&common.stops),
            common.spread,
            common.transform,
        ),
    }
}

fn stops(stops: &[(f32, crate::style::Color)]) -> Vec<GradientStop> {
    stops
        .iter()
        .map(|&(offset, c)| GradientStop::new(offset, skia_color(c)))
        .collect()
}

/// The union of the children's bounds in the coordinates `t` maps to.
fn bbox(children: &[Node], t: Transform) -> Option<Rect> {
    let mut out: Option<Rect> = None;
    for child in children {
        let b = match child {
            Node::Path(p) => p.path.clone().transform(t).map(|p| p.bounds()),
            Node::Group(g) => bbox(&g.children, t.pre_concat(g.transform)),
            Node::Image(i) => intersection(i.viewport, i.dest)
                .map(PathBuilder::from_rect)
                .and_then(|p| p.transform(t))
                .map(|p| p.bounds()),
        };
        if let Some(b) = b {
            out = Some(match out {
                Some(o) => Rect::from_ltrb(
                    o.left().min(b.left()),
                    o.top().min(b.top()),
                    o.right().max(b.right()),
                    o.bottom().max(b.bottom()),
                )
                .unwrap_or(o),
                None => b,
            });
        }
    }
    out
}

/// Rasterise a clip path into a coverage mask. `None` when the result is
/// certainly empty: `objectBoundingBox` units with an empty bounding box.
fn clip_mask(clip: &ClipPath, bbox: Option<Rect>, ts: Transform, w: u32, h: u32) -> Option<Mask> {
    let mut mask = Mask::new(w, h)?;
    let mut base = ts.pre_concat(clip.transform);
    if clip.bbox_units {
        let b = bbox.filter(|b| b.width() > 0.0 && b.height() > 0.0)?;
        base = base.pre_concat(Transform::from_row(
            b.width(),
            0.0,
            0.0,
            b.height(),
            b.left(),
            b.top(),
        ));
    }
    for shape in &clip.shapes {
        let t = base.pre_concat(shape.transform);
        match &shape.clip {
            None => mask_fill_safe(&mut mask, &shape.path, skia_rule(shape.rule), t),
            Some(inner) => {
                // A clipped shape: its own coverage, cut by its clip (in the
                // shape's coordinates), then added to the region.
                let mut part = Mask::new(w, h)?;
                mask_fill_safe(&mut part, &shape.path, skia_rule(shape.rule), t);
                let Some(cut) = clip_mask(inner, Some(shape.path.bounds()), t, w, h) else {
                    continue;
                };
                intersect(&mut part, &cut);
                union(&mut mask, &part);
            }
        }
    }
    if let Some(own) = &clip.clip {
        // `clip-path` on the clipPath element: same coordinates as the
        // element being clipped.
        let cut = clip_mask(own, bbox, ts, w, h)?;
        intersect(&mut mask, &cut);
    }
    Some(mask)
}

/// Add `other`'s coverage to `mask` (the larger of the two per pixel).
fn union(mask: &mut Mask, other: &Mask) {
    for (a, b) in mask.data_mut().iter_mut().zip(other.data()) {
        *a = (*a).max(*b);
    }
}

/// Multiply `mask` by `other`, pixel by pixel.
fn intersect(mask: &mut Mask, other: &Mask) {
    for (a, b) in mask.data_mut().iter_mut().zip(other.data()) {
        *a = ((u16::from(*a) * u16::from(*b) + 127) / 255) as u8;
    }
}

// ----- filters ----------------------------------------------------------------

/// Run filter `f` on `source` (the group drawn with `ts`). `None` when
/// the filter region is empty: nothing is drawn.
fn apply_filter(f: &Filter, source: Pixmap, ts: Transform, bbox: Option<Rect>) -> Option<Pixmap> {
    let (w, h) = (source.width(), source.height());
    let region = region_rect(&f.region, bbox)?;
    let mut region_mask = Mask::new(w, h)?;
    mask_fill_safe(
        &mut region_mask,
        &PathBuilder::from_rect(region),
        SkiaFillRule::Winding,
        ts,
    );
    // User lengths to device pixels along each axis.
    let sx = (ts.sx * ts.sx + ts.ky * ts.ky).sqrt();
    let sy = (ts.kx * ts.kx + ts.sy * ts.sy).sqrt();
    let to_device = |dx: f32, dy: f32| (dx * ts.sx + dy * ts.kx, dx * ts.ky + dy * ts.sy);
    let mut results: HashMap<String, Pixmap> = HashMap::new();
    let mut previous = source.clone();
    for p in &f.primitives {
        let get = |input: &FilterInput, previous: &Pixmap| -> Pixmap {
            match input {
                FilterInput::Previous => previous.clone(),
                FilterInput::SourceGraphic => source.clone(),
                FilterInput::SourceAlpha => alpha_only(&source),
                FilterInput::Named(n) => {
                    results.get(n).cloned().unwrap_or_else(|| previous.clone())
                }
            }
        };
        let input = get(&p.input, &previous);
        let mut out = match &p.kind {
            PrimitiveKind::Blur(bx, by) => blur(input, bx * sx, by * sy),
            PrimitiveKind::Offset(dx, dy) => {
                let (dx, dy) = to_device(*dx, *dy);
                offset(&input, dx, dy)
            }
            PrimitiveKind::Flood(c) => {
                let mut pix = Pixmap::new(w, h)?;
                pix.fill(tiny_skia::Color::from_rgba8(c.r, c.g, c.b, c.a));
                pix
            }
            PrimitiveKind::Merge(inputs) => {
                let mut pix = Pixmap::new(w, h)?;
                for i in inputs {
                    let layer = get(i, &previous);
                    pix.draw_pixmap(
                        0,
                        0,
                        layer.as_ref(),
                        &PixmapPaint::default(),
                        Transform::identity(),
                        None,
                    );
                }
                pix
            }
            PrimitiveKind::Composite(op) => composite(&input, &get(&p.input2, &previous), *op),
            PrimitiveKind::DropShadow { dx, dy, std, color } => {
                let mut shadow = alpha_only(&input);
                tint(&mut shadow, *color);
                let shadow = blur(shadow, std.0 * sx, std.1 * sy);
                let (dx, dy) = to_device(*dx, *dy);
                let mut out = offset(&shadow, dx, dy);
                out.draw_pixmap(
                    0,
                    0,
                    input.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    None,
                );
                out
            }
            PrimitiveKind::ColorMatrix(m) => {
                let mut out = input;
                color_matrix(&mut out, m);
                out
            }
        };
        // Results are clipped to the filter region.
        let mut clipped = Pixmap::new(w, h)?;
        clipped.draw_pixmap(
            0,
            0,
            out.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            Some(&region_mask),
        );
        out = clipped;
        if let Some(name) = &p.result {
            results.insert(name.clone(), out.clone());
        }
        previous = out;
    }
    Some(previous)
}

/// Black with the source's alpha.
fn alpha_only(source: &Pixmap) -> Pixmap {
    let mut out = source.clone();
    for px in out.data_mut().chunks_exact_mut(4) {
        px[0] = 0;
        px[1] = 0;
        px[2] = 0;
    }
    out
}

/// Colour an alpha-only pixmap with `c` (premultiplied).
fn tint(pix: &mut Pixmap, c: crate::style::Color) {
    for px in pix.data_mut().chunks_exact_mut(4) {
        let a = u32::from(px[3]) * u32::from(c.a) / 255;
        px[0] = (u32::from(c.r) * a / 255) as u8;
        px[1] = (u32::from(c.g) * a / 255) as u8;
        px[2] = (u32::from(c.b) * a / 255) as u8;
        px[3] = a as u8;
    }
}

/// Shift by `(dx, dy)` device pixels.
fn offset(input: &Pixmap, dx: f32, dy: f32) -> Pixmap {
    let mut out = Pixmap::new(input.width(), input.height()).unwrap_or_else(|| input.clone());
    out.draw_pixmap(
        0,
        0,
        input.as_ref(),
        &PixmapPaint {
            quality: FilterQuality::Bilinear,
            ..PixmapPaint::default()
        },
        Transform::from_translate(dx, dy),
        None,
    );
    out
}

/// A Gaussian blur approximated by three box blurs per axis (SVG 1.1
/// §15.17), with standard deviations in device pixels.
fn blur(mut pix: Pixmap, sx: f32, sy: f32) -> Pixmap {
    let (w, h) = (pix.width() as usize, pix.height() as usize);
    let size = |s: f32| -> usize {
        if !s.is_finite() || s < 0.5 {
            return 0;
        }
        let d = (s * 3.0 * (2.0 * std::f32::consts::PI).sqrt() / 4.0 + 0.5).floor();
        (d as usize).min(512) / 2
    };
    let (rx, ry) = (size(sx), size(sy));
    let data = pix.data_mut();
    let mut tmp = vec![0u8; data.len()];
    for _ in 0..3 {
        if rx > 0 {
            box_pass(data, &mut tmp, w, h, rx, true);
            data.copy_from_slice(&tmp);
        }
        if ry > 0 {
            box_pass(data, &mut tmp, w, h, ry, false);
            data.copy_from_slice(&tmp);
        }
    }
    pix
}

fn box_pass(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize, horizontal: bool) {
    let (lines, len) = if horizontal { (h, w) } else { (w, h) };
    let index = |line: usize, i: usize| {
        if horizontal {
            (line * w + i) * 4
        } else {
            (i * w + line) * 4
        }
    };
    let window = (2 * r + 1) as u32;
    for line in 0..lines {
        let mut sum = [0u32; 4];
        // The window around position 0, with zeros outside.
        for i in 0..=r.min(len.saturating_sub(1)) {
            let k = index(line, i);
            for c in 0..4 {
                sum[c] += u32::from(src[k + c]);
            }
        }
        for i in 0..len {
            let k = index(line, i);
            for c in 0..4 {
                dst[k + c] = ((sum[c] + window / 2) / window) as u8;
            }
            if i + r + 1 < len {
                let a = index(line, i + r + 1);
                for c in 0..4 {
                    sum[c] += u32::from(src[a + c]);
                }
            }
            if i >= r {
                let b = index(line, i - r);
                for c in 0..4 {
                    sum[c] -= u32::from(src[b + c]);
                }
            }
        }
    }
}

/// Porter–Duff compositing of `a` with `b` (premultiplied).
fn composite(a: &Pixmap, b: &Pixmap, op: CompositeOp) -> Pixmap {
    let mut out = a.clone();
    for ((o, pa), pb) in out
        .data_mut()
        .chunks_exact_mut(4)
        .zip(a.data().chunks_exact(4))
        .zip(b.data().chunks_exact(4))
    {
        let (aa, ab) = (f32::from(pa[3]) / 255.0, f32::from(pb[3]) / 255.0);
        let (fa, fb) = match op {
            CompositeOp::Over => (1.0, 1.0 - aa),
            CompositeOp::In => (ab, 0.0),
            CompositeOp::Out => (1.0 - ab, 0.0),
            CompositeOp::Atop => (ab, 1.0 - aa),
            CompositeOp::Xor => (1.0 - ab, 1.0 - aa),
        };
        for c in 0..4 {
            let v = f32::from(pa[c]) * fa + f32::from(pb[c]) * fb;
            o[c] = v.round().clamp(0.0, 255.0) as u8;
        }
        // Keep colour ≤ alpha.
        for c in 0..3 {
            o[c] = o[c].min(o[3]);
        }
    }
    out
}

/// Apply a 4×5 colour matrix on unpremultiplied values.
fn color_matrix(pix: &mut Pixmap, m: &[f32; 20]) {
    for px in pix.data_mut().chunks_exact_mut(4) {
        let a = f32::from(px[3]) / 255.0;
        let un = |v: u8| {
            if a > 0.0 {
                f32::from(v) / 255.0 / a
            } else {
                0.0
            }
        };
        let (r, g, b) = (un(px[0]), un(px[1]), un(px[2]));
        let row = |i: usize| {
            (m[i * 5] * r + m[i * 5 + 1] * g + m[i * 5 + 2] * b + m[i * 5 + 3] * a + m[i * 5 + 4])
                .clamp(0.0, 1.0)
        };
        let (nr, ng, nb, na) = (row(0), row(1), row(2), row(3));
        px[0] = (nr * na * 255.0).round() as u8;
        px[1] = (ng * na * 255.0).round() as u8;
        px[2] = (nb * na * 255.0).round() as u8;
        px[3] = (na * 255.0).round() as u8;
    }
}
