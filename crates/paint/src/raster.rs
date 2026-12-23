//! Drawing a display list into an RGBA bitmap with tiny-skia.

use std::fs::File;
use std::io::{self, BufReader, BufWriter};
use std::path::Path;
use std::sync::Arc;

use luma_image::{Image, ImageData};
use luma_layout::Rect;
use luma_style::{BorderStyle, Color, Edges, Filter};
use luma_text::{FontContext, FontId, ShapedRun};
use tiny_skia::{
    FillRule, FilterQuality, Mask, Paint, Path as SkPath, PathBuilder, Pixmap, PixmapPaint,
    PixmapRef, Transform,
};

use crate::display_list::{Clip, DisplayItem, Gradient, Radii, is_square};

/// The largest canvas side, in pixels. Bigger requests are clamped.
pub const MAX_DIMENSION: u32 = 16_384;

/// A rendered image: straight (not premultiplied) RGBA, 8 bits per channel,
/// rows top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Canvas {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height * 4` bytes, row-major RGBA.
    pub pixels: Vec<u8>,
}

impl Canvas {
    /// The RGBA value of the pixel at `(x, y)`, or `None` outside the canvas.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = (y as usize * self.width as usize + x as usize) * 4;
        self.pixels.get(i..i + 4)?.try_into().ok()
    }

    /// Encode the canvas as a PNG file.
    pub fn encode_png(&self) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().map_err(io::Error::other)?;
            writer
                .write_image_data(&self.pixels)
                .map_err(io::Error::other)?;
        }
        Ok(bytes)
    }

    /// Write the canvas to `path` as a PNG file.
    pub fn write_png(&self, path: &Path) -> io::Result<()> {
        let bytes = self.encode_png()?;
        let mut file = BufWriter::new(File::create(path)?);
        io::Write::write_all(&mut file, &bytes)?;
        io::Write::flush(&mut file)
    }

    /// Read an 8-bit RGBA PNG, as written by [`Canvas::write_png`].
    ///
    /// Other PNG formats are rejected with [`io::ErrorKind::InvalidData`].
    pub fn read_png(path: &Path) -> io::Result<Canvas> {
        let decoder = png::Decoder::new(BufReader::new(File::open(path)?));
        let mut reader = decoder.read_info().map_err(io::Error::other)?;
        let mut pixels = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut pixels).map_err(io::Error::other)?;
        if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "expected 8-bit RGBA, got {:?} {:?}",
                    info.color_type, info.bit_depth
                ),
            ));
        }
        pixels.truncate(info.buffer_size());
        Ok(Canvas {
            width: info.width,
            height: info.height,
            pixels,
        })
    }
}

/// Paint `list` into a new `width` × `height` canvas.
///
/// The canvas starts opaque white, as browsers show a page with no
/// background. `scroll_y` is how far the document is scrolled: document
/// coordinate `y` lands on canvas row `y - scroll_y`. Items wholly outside
/// the canvas cost little; everything is clipped to it.
///
/// Sizes are clamped to `1..=`[`MAX_DIMENSION`].
pub fn paint(
    list: &[DisplayItem],
    fonts: &FontContext,
    width: u32,
    height: u32,
    scroll_y: f32,
) -> Canvas {
    paint_scaled(list, fonts, width, height, (0.0, scroll_y), 1.0)
}

/// Like [`paint`], but at `scale` device pixels per CSS pixel, for HiDPI
/// displays, and scrolled in both directions.
///
/// `width` and `height` are in device pixels. `scroll` is `(x, y)` in CSS
/// pixels: document point `(x, y)` lands at `(x - scroll.0, y - scroll.1)`
/// before scaling; non-finite offsets are treated as 0. Geometry is scaled before snapping to whole device pixels, and
/// glyphs are rasterised at the scaled font size, so text stays sharp
/// instead of being an enlarged bitmap. Non-finite or non-positive scales
/// are treated as 1.
pub fn paint_scaled(
    list: &[DisplayItem],
    fonts: &FontContext,
    width: u32,
    height: u32,
    scroll: (f32, f32),
    scale: f32,
) -> Canvas {
    paint_pass(list, fonts, width, height, scroll, scale, PaintPass::All)
}

/// Which part of a display list [`paint_pass`] draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaintPass {
    /// Everything, on white: [`paint_scaled`].
    All,
    /// Everything except `position: fixed` content, on white: what moves
    /// when the page scrolls, so it can be cached and reused.
    Scrolling,
    /// Only `position: fixed` content, on transparent pixels, to draw
    /// over the [`PaintPass::Scrolling`] part. Correct only when
    /// [`fixed_paints_last`] holds.
    Fixed,
}

/// Whether nothing outside `position: fixed` groups paints after the
/// first of them, so that drawing the fixed content over the rest keeps
/// the paint order.
pub fn fixed_paints_last(list: &[DisplayItem]) -> bool {
    let mut depth = 0u32;
    let mut seen = false;
    for item in list {
        match item {
            DisplayItem::PushFixed => depth += 1,
            DisplayItem::PopFixed => depth = depth.saturating_sub(1),
            DisplayItem::PushLayer { .. }
            | DisplayItem::PopLayer
            | DisplayItem::PushClip { .. }
            | DisplayItem::PopClip
            | DisplayItem::PushTransform { .. }
            | DisplayItem::PopTransform
            | DisplayItem::PushMask { .. }
            | DisplayItem::MaskImage
            | DisplayItem::PopMask => {}
            // Fixed groups that draw nothing don't count.
            _ if depth > 0 => seen = true,
            _ if seen => return false,
            _ => {}
        }
    }
    true
}

/// For each item that opens a clip, layer or transform: whether its
/// group matters to `position: fixed` content: it contains some, or it
/// is inside some (a rounded clip on a box in a fixed overlay).
fn groups_with_fixed(list: &[DisplayItem]) -> Vec<bool> {
    let mut out = vec![false; list.len()];
    let mut open: Vec<usize> = Vec::new();
    let mut fixed_depth = 0u32;
    for (i, item) in list.iter().enumerate() {
        match item {
            DisplayItem::PushLayer { .. }
            | DisplayItem::PushClip { .. }
            | DisplayItem::PushTransform { .. }
            | DisplayItem::PushMask { .. } => {
                out[i] = fixed_depth > 0;
                open.push(i);
            }
            DisplayItem::PopLayer
            | DisplayItem::PopClip
            | DisplayItem::PopTransform
            | DisplayItem::PopMask => {
                open.pop();
            }
            DisplayItem::PushFixed => {
                fixed_depth += 1;
                for &o in &open {
                    out[o] = true;
                }
            }
            DisplayItem::PopFixed => fixed_depth = fixed_depth.saturating_sub(1),
            _ => {}
        }
    }
    out
}

/// [`paint_scaled`] for one [`PaintPass`].
pub fn paint_pass(
    list: &[DisplayItem],
    fonts: &FontContext,
    width: u32,
    height: u32,
    scroll: (f32, f32),
    scale: f32,
    pass: PaintPass,
) -> Canvas {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale.min(64.0)
    } else {
        1.0
    };
    let width = width.clamp(1, MAX_DIMENSION);
    let height = height.clamp(1, MAX_DIMENSION);
    let mut pixmap = Pixmap::new(width, height).expect("size is clamped to a valid range");
    if pass != PaintPass::Fixed {
        pixmap.fill(tiny_skia::Color::WHITE);
    }
    // In the fixed pass, groups without fixed content are skipped whole.
    let with_fixed = if pass == PaintPass::Fixed {
        groups_with_fixed(list)
    } else {
        Vec::new()
    };
    let mut skipped: Vec<bool> = Vec::new();
    let mut skip_depth = 0u32;
    let mut fixed_depth = 0u32;

    let offset = |v: f32| if v.is_finite() { -v } else { 0.0 };
    let mut painter = Painter {
        pixmap,
        origin: (0, 0),
        layers: Vec::new(),
        dx: offset(scroll.0),
        dy: offset(scroll.1),
        scale,
    };
    let mut scrolled = Vec::new();
    for (index, item) in list.iter().enumerate() {
        let structural = matches!(
            item,
            DisplayItem::PushLayer { .. }
                | DisplayItem::PushClip { .. }
                | DisplayItem::PushTransform { .. }
                | DisplayItem::PopLayer
                | DisplayItem::PopClip
                | DisplayItem::PopTransform
                | DisplayItem::PushMask { .. }
                | DisplayItem::MaskImage
                | DisplayItem::PopMask
                | DisplayItem::PushFixed
                | DisplayItem::PopFixed
        );
        if pass == PaintPass::Fixed {
            match item {
                DisplayItem::MaskImage if skip_depth > 0 => continue,
                DisplayItem::PushLayer { .. }
                | DisplayItem::PushClip { .. }
                | DisplayItem::PushTransform { .. }
                | DisplayItem::PushMask { .. } => {
                    let skip = skip_depth > 0 || !with_fixed[index];
                    skipped.push(skip);
                    if skip {
                        skip_depth += 1;
                        continue;
                    }
                }
                DisplayItem::PopLayer
                | DisplayItem::PopClip
                | DisplayItem::PopTransform
                | DisplayItem::PopMask
                    if skipped.pop().unwrap_or(false) =>
                {
                    skip_depth = skip_depth.saturating_sub(1);
                    continue;
                }
                _ => {}
            }
        }
        match item {
            DisplayItem::PushFixed => fixed_depth += 1,
            DisplayItem::PopFixed => fixed_depth = fixed_depth.saturating_sub(1),
            _ => {}
        }
        if !structural {
            let draw = match pass {
                PaintPass::All => true,
                PaintPass::Scrolling => fixed_depth == 0,
                PaintPass::Fixed => fixed_depth > 0 && skip_depth == 0,
            };
            if !draw {
                continue;
            }
        }
        match item {
            DisplayItem::PushFixed => {
                scrolled.push((painter.dx, painter.dy));
                (painter.dx, painter.dy) = (0.0, 0.0);
            }
            DisplayItem::PopFixed => {
                if let Some((dx, dy)) = scrolled.pop() {
                    (painter.dx, painter.dy) = (dx, dy);
                }
            }
            DisplayItem::PushLayer {
                bounds,
                opacity,
                filter,
            } => {
                let e = painter.snap(*bounds);
                let opacity = opacity.clamp(0.0, 1.0);
                let kind = if filter.is_empty() {
                    LayerKind::Opacity(opacity)
                } else {
                    LayerKind::Filter(filter.clone(), opacity)
                };
                painter.push_layer(e, kind);
            }
            DisplayItem::PushClip { clip } => painter.push_clip(clip),
            DisplayItem::PushTransform { bounds, matrix } => {
                painter.push_transform(*bounds, matrix);
            }
            DisplayItem::PushMask { bounds } => {
                let e = painter.snap(*bounds);
                painter.push_layer(e, LayerKind::Opacity(1.0));
            }
            DisplayItem::MaskImage => {
                // A second layer over the same pixels, for the mask.
                let (w, h) = (
                    painter.pixmap.width() as f32,
                    painter.pixmap.height() as f32,
                );
                painter.push_layer(
                    Edges4 {
                        left: 0.0,
                        top: 0.0,
                        right: w,
                        bottom: h,
                    },
                    LayerKind::Discard,
                );
            }
            DisplayItem::PopMask => painter.pop_mask(),
            DisplayItem::PopLayer | DisplayItem::PopClip | DisplayItem::PopTransform => {
                painter.pop_layer();
            }
            DisplayItem::Rect { rect, color } => painter.rect(*rect, *color),
            DisplayItem::Border {
                rect,
                radii,
                widths,
                colors,
                styles,
            } => {
                if is_square(radii) {
                    painter.border(*rect, widths, colors, styles);
                } else {
                    painter.rounded_border(*rect, radii, widths, colors, styles);
                }
            }
            DisplayItem::RoundedRect { rect, radii, color } => {
                painter.rounded_rect(*rect, radii, *color);
            }
            // Fixed content is painted on its own: what it blurs is in the
            // scrolling content (see `apply_fixed_backdrops`).
            DisplayItem::BackdropBlur { .. } if pass == PaintPass::Fixed => {}
            DisplayItem::BackdropBlur { rect, radii, sigma } => {
                painter.backdrop_blur(*rect, radii, *sigma);
            }
            DisplayItem::BoxShadow {
                rect,
                radii,
                offset,
                blur,
                spread,
                color,
                inset,
            } => painter.box_shadow(*rect, radii, *offset, *blur, *spread, *color, *inset),
            DisplayItem::Gradient {
                tile,
                repeat,
                clip,
                radii,
                gradient,
            } => painter.tiles(*tile, *repeat, *clip, radii, |p, t| {
                p.gradient(t, gradient, *tile)
            }),
            DisplayItem::BackgroundImage {
                image,
                tile,
                repeat,
                clip,
                radii,
            } => painter.tiles(*tile, *repeat, *clip, radii, |p, t| p.image(t, image)),
            DisplayItem::Text {
                origin,
                run,
                font,
                size,
                color,
            } => painter.text(fonts, *origin, run, *font, *size, *color),
            DisplayItem::Image { rect, image } => painter.image(*rect, image),
            DisplayItem::Line {
                from,
                to,
                width,
                color,
            } => painter.line(*from, *to, *width, *color),
        }
    }

    while !painter.layers.is_empty() {
        painter.pop_layer();
    }
    // Opaque pixels (nearly all of them) need no demultiplying.
    let mut pixels = painter.pixmap.data().to_vec();
    for px in pixels.chunks_exact_mut(4) {
        let a = px[3];
        if a != 255 && a != 0 {
            let c = tiny_skia::PremultipliedColorU8::from_rgba(px[0], px[1], px[2], a)
                .map(|p| p.demultiply())
                .unwrap_or(tiny_skia::ColorU8::from_rgba(0, 0, 0, 0));
            px.copy_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
        }
    }
    Canvas {
        width,
        height,
        pixels,
    }
}

/// Snapped, finite pixel edges of a rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Edges4 {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Edges4 {
    fn inset(self, by: Edges<f32>) -> Edges4 {
        let mut left = (self.left + by.left).round();
        let mut right = (self.right - by.right).round();
        let mut top = (self.top + by.top).round();
        let mut bottom = (self.bottom - by.bottom).round();
        // Borders wider than the box meet in the middle instead of crossing.
        if left > right {
            let mid = ((left + right) / 2.0).round();
            (left, right) = (mid, mid);
        }
        if top > bottom {
            let mid = ((top + bottom) / 2.0).round();
            (top, bottom) = (mid, mid);
        }
        Edges4 {
            left,
            top,
            right,
            bottom,
        }
    }
}

/// Which border.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

const SIDES: [Side; 4] = [Side::Top, Side::Right, Side::Bottom, Side::Left];

fn side<T: Copy>(e: &Edges<T>, s: Side) -> T {
    match s {
        Side::Top => e.top,
        Side::Right => e.right,
        Side::Bottom => e.bottom,
        Side::Left => e.left,
    }
}

/// Coordinates are limited to this magnitude before reaching tiny-skia,
/// far outside any canvas but small enough to stay exact.
const COORD_LIMIT: f32 = 1.0e6;

fn finite(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(-COORD_LIMIT, COORD_LIMIT)
    } else {
        0.0
    }
}

fn paint_for(color: Color, anti_alias: bool) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(color.r, color.g, color.b, color.a);
    paint.anti_alias = anti_alias;
    paint
}

/// Scale the colour's channels by `factor`, keeping alpha.
fn shade(c: Color, factor: f32) -> Color {
    let f = |v: u8| (f32::from(v) * factor).round().clamp(0.0, 255.0) as u8;
    Color::rgba(f(c.r), f(c.g), f(c.b), c.a)
}

/// The darker colour of the 3D border styles.
fn dark(c: Color) -> Color {
    shade(c, 2.0 / 3.0)
}

/// How a layer is composited onto the one below when it is popped.
enum LayerKind {
    /// With this opacity.
    Opacity(f32),
    /// Filtered, then with this opacity.
    Filter(Arc<Vec<Filter<f32, Color>>>, f32),
    /// Through this mask, in the parent's coordinates (`None`: the layer's
    /// rectangle is the clip).
    Clip(Option<SkPath>),
    /// Drawn through this transform from layer pixels to the parent's.
    Transform(Transform),
    /// Not at all: the layer was empty.
    Discard,
}

/// A target suspended while a layer above it is painted.
struct Suspended {
    /// `None` for a clip that needed no layer: the target stays current.
    pixmap: Option<Pixmap>,
    origin: (i32, i32),
    /// How the layer that replaced this target composites onto it.
    kind: LayerKind,
    /// Where that layer sits, in this target's pixels.
    at: (i32, i32),
}

struct Painter {
    /// The current target: the canvas or the innermost layer.
    pixmap: Pixmap,
    /// The target's top-left corner, in canvas pixels.
    origin: (i32, i32),
    layers: Vec<Suspended>,
    /// Added to document x coordinates: minus the horizontal scroll offset.
    dx: f32,
    /// Added to document y coordinates: minus the vertical scroll offset.
    dy: f32,
    /// Device pixels per CSS pixel.
    scale: f32,
}

impl Painter {
    /// A document x coordinate in the target's device pixels, after
    /// scrolling.
    fn dev_x(&self, x: f32) -> f32 {
        finite(finite(x + self.dx) * self.scale) - self.origin.0 as f32
    }

    /// A document y coordinate in the target's device pixels, after
    /// scrolling.
    fn dev_y(&self, y: f32) -> f32 {
        finite(finite(y + self.dy) * self.scale) - self.origin.1 as f32
    }

    /// Start painting into a new layer covering `e` (in target pixels),
    /// clamped to the current target so a huge box never allocates a huge
    /// pixmap.
    fn push_layer(&mut self, e: Edges4, kind: LayerKind) {
        let (w, h) = (self.pixmap.width() as f32, self.pixmap.height() as f32);
        let left = e.left.clamp(0.0, w);
        let top = e.top.clamp(0.0, h);
        let right = e.right.clamp(left, w);
        let bottom = e.bottom.clamp(top, h);
        let (lw, lh) = ((right - left) as u32, (bottom - top) as u32);
        let (layer, kind) = match Pixmap::new(lw, lh) {
            Some(p) => (p, kind),
            // Empty: paint into a scrap pixel and drop it.
            None => (
                Pixmap::new(1, 1).expect("1x1 is a valid size"),
                LayerKind::Discard,
            ),
        };
        let at = (left as i32, top as i32);
        let parent = std::mem::replace(&mut self.pixmap, layer);
        self.layers.push(Suspended {
            pixmap: Some(parent),
            origin: self.origin,
            kind,
            at,
        });
        self.origin = (self.origin.0 + at.0, self.origin.1 + at.1);
    }

    /// Finish a masked group: multiply the content layer by the alpha of
    /// the mask layer above it, then composite the content.
    fn pop_mask(&mut self) {
        let Some(top) = self.layers.pop() else {
            return;
        };
        if let Some(content) = top.pixmap {
            let mask = std::mem::replace(&mut self.pixmap, content);
            self.origin = top.origin;
            if mask.width() == self.pixmap.width() && mask.height() == self.pixmap.height() {
                for (px, m) in self
                    .pixmap
                    .data_mut()
                    .chunks_exact_mut(4)
                    .zip(mask.data().chunks_exact(4))
                {
                    let a = u32::from(m[3]);
                    if a == 255 {
                        continue;
                    }
                    for c in px.iter_mut() {
                        *c = div255(u32::from(*c) * a) as u8;
                    }
                }
            }
        }
        self.pop_layer();
    }

    /// Finish the innermost layer and composite it onto its parent.
    fn pop_layer(&mut self) {
        let Some(parent) = self.layers.pop() else {
            return;
        };
        let Some(parent_pixmap) = parent.pixmap else {
            return;
        };
        let mut layer = std::mem::replace(&mut self.pixmap, parent_pixmap);
        self.origin = parent.origin;
        let (opacity, path) = match parent.kind {
            LayerKind::Discard => return,
            LayerKind::Opacity(o) => (o, None),
            LayerKind::Filter(filters, o) => {
                for f in filters.iter() {
                    apply_filter(&mut layer, f, self.scale);
                }
                (o, None)
            }
            LayerKind::Clip(path) => (1.0, path),
            LayerKind::Transform(t) => {
                // A whole-pixel translation is a plain copy.
                if t.is_translate() && t.tx.fract() == 0.0 && t.ty.fract() == 0.0 {
                    composite_over(&mut self.pixmap, &layer, (t.tx as i32, t.ty as i32), 1.0);
                    return;
                }
                let paint = PixmapPaint {
                    quality: FilterQuality::Bilinear,
                    ..PixmapPaint::default()
                };
                self.pixmap
                    .draw_pixmap(0, 0, layer.as_ref(), &paint, t, None);
                return;
            }
        };
        if path.is_none() {
            composite_over(&mut self.pixmap, &layer, parent.at, opacity);
            return;
        }
        let mask = path.and_then(|path| {
            let mut mask = Mask::new(self.pixmap.width(), self.pixmap.height())?;
            mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
            Some(mask)
        });
        let paint = PixmapPaint {
            opacity,
            quality: FilterQuality::Nearest,
            ..PixmapPaint::default()
        };
        self.pixmap.draw_pixmap(
            parent.at.0,
            parent.at.1,
            layer.as_ref(),
            &paint,
            Transform::identity(),
            mask.as_ref(),
        );
    }

    /// Blur the pixels already painted under `rect` (rounded by `radii`)
    /// with a Gaussian of `sigma` CSS pixels, sampling around it.
    fn backdrop_blur(&mut self, rect: Rect, radii: &Radii, sigma: f32) {
        let e = self.snap(rect);
        let sigma = self.dev_len(sigma);
        if sigma < 0.5 || e.right <= e.left || e.bottom <= e.top {
            return;
        }
        let path = if is_square(radii) {
            None
        } else {
            self.rounded_path(e, radii)
        };
        let (w, h) = (self.pixmap.width(), self.pixmap.height());
        blur_area(self.pixmap.data_mut(), w, h, e, path.as_ref(), sigma);
    }

    /// A rounded rectangle path over snapped edges `e` (device pixels),
    /// with `radii` in CSS pixels.
    fn rounded_path(&self, e: Edges4, radii: &Radii) -> Option<SkPath> {
        let (w, h) = (e.right - e.left, e.bottom - e.top);
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let r = |(rh, rv): (f32, f32)| {
            (
                self.dev_len(rh)
                    .clamp(0.0, w / 2.0_f32.max(0.0) * 2.0)
                    .min(w),
                self.dev_len(rv).min(h),
            )
        };
        let (tl, tr, br, bl) = (
            r(radii.top_left),
            r(radii.top_right),
            r(radii.bottom_right),
            r(radii.bottom_left),
        );
        // Cubic Bézier circle approximation.
        const K: f32 = 0.552_284_8;
        let mut pb = PathBuilder::new();
        pb.move_to(e.left + tl.0, e.top);
        pb.line_to(e.right - tr.0, e.top);
        pb.cubic_to(
            e.right - tr.0 + tr.0 * K,
            e.top,
            e.right,
            e.top + tr.1 - tr.1 * K,
            e.right,
            e.top + tr.1,
        );
        pb.line_to(e.right, e.bottom - br.1);
        pb.cubic_to(
            e.right,
            e.bottom - br.1 + br.1 * K,
            e.right - br.0 + br.0 * K,
            e.bottom,
            e.right - br.0,
            e.bottom,
        );
        pb.line_to(e.left + bl.0, e.bottom);
        pb.cubic_to(
            e.left + bl.0 - bl.0 * K,
            e.bottom,
            e.left,
            e.bottom - bl.1 + bl.1 * K,
            e.left,
            e.bottom - bl.1,
        );
        pb.line_to(e.left, e.top + tl.1);
        pb.cubic_to(
            e.left,
            e.top + tl.1 - tl.1 * K,
            e.left + tl.0 - tl.0 * K,
            e.top,
            e.left + tl.0,
            e.top,
        );
        pb.close();
        pb.finish()
    }

    fn rounded_rect(&mut self, rect: Rect, radii: &Radii, color: Color) {
        if color.a == 0 {
            return;
        }
        let e = self.snap(rect);
        if let Some(path) = self.rounded_path(e, radii) {
            self.pixmap.fill_path(
                &path,
                &paint_for(color, true),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
    }

    /// Borders with rounded corners: the ring between the outer rounded
    /// edge and the inner one, each side in its colour (split along the
    /// lines from outer to inner corners). Styles other than solid are
    /// drawn solid, a simplification.
    fn rounded_border(
        &mut self,
        rect: Rect,
        radii: &Radii,
        widths: &Edges<f32>,
        colors: &Edges<Color>,
        styles: &Edges<BorderStyle>,
    ) {
        let outer = self.snap(rect);
        let w = Edges {
            top: self.dev_len(widths.top).max(0.0).round(),
            right: self.dev_len(widths.right).max(0.0).round(),
            bottom: self.dev_len(widths.bottom).max(0.0).round(),
            left: self.dev_len(widths.left).max(0.0).round(),
        };
        let inner = Edges4 {
            left: outer.left + w.left,
            top: outer.top + w.top,
            right: (outer.right - w.right).max(outer.left + w.left),
            bottom: (outer.bottom - w.bottom).max(outer.top + w.top),
        };
        // Inner radii in CSS pixels: the outer ones less the widths.
        let s = self.scale;
        let shrink =
            |(h, v): (f32, f32), x: f32, y: f32| ((h - x / s).max(0.0), (v - y / s).max(0.0));
        let inner_radii = Radii {
            top_left: shrink(radii.top_left, w.left, w.top),
            top_right: shrink(radii.top_right, w.right, w.top),
            bottom_right: shrink(radii.bottom_right, w.right, w.bottom),
            bottom_left: shrink(radii.bottom_left, w.left, w.bottom),
        };
        let Some(outer_path) = self.rounded_path(outer, radii) else {
            return;
        };
        let inner_path = self.rounded_path(inner, &inner_radii);
        let mut pb = PathBuilder::new();
        pb.push_path(&outer_path);
        if let Some(p) = &inner_path {
            pb.push_path(p);
        }
        let Some(ring) = pb.finish() else {
            return;
        };
        let visible = |side: Side| {
            !matches!(
                self::side(styles, side),
                BorderStyle::None | BorderStyle::Hidden
            ) && self::side(&w, side) > 0.0
        };
        let same = SIDES
            .iter()
            .all(|&sd| self::side(colors, sd) == colors.top && visible(sd) == visible(Side::Top));
        if same {
            if visible(Side::Top) && colors.top.a != 0 {
                self.pixmap.fill_path(
                    &ring,
                    &paint_for(colors.top, true),
                    FillRule::EvenOdd,
                    Transform::identity(),
                    None,
                );
            }
            return;
        }
        // Each side: the ring within the trapezoid from its outer corners
        // to the inner ones.
        let (cx, cy) = (
            (outer.left + outer.right) / 2.0,
            (outer.top + outer.bottom) / 2.0,
        );
        for sd in SIDES {
            let color = self::side(colors, sd);
            if !visible(sd) || color.a == 0 {
                continue;
            }
            let quad = match sd {
                Side::Top => [
                    (outer.left, outer.top),
                    (outer.right, outer.top),
                    (inner.right, inner.top),
                    (cx, cy),
                    (inner.left, inner.top),
                ],
                Side::Right => [
                    (outer.right, outer.top),
                    (outer.right, outer.bottom),
                    (inner.right, inner.bottom),
                    (cx, cy),
                    (inner.right, inner.top),
                ],
                Side::Bottom => [
                    (outer.right, outer.bottom),
                    (outer.left, outer.bottom),
                    (inner.left, inner.bottom),
                    (cx, cy),
                    (inner.right, inner.bottom),
                ],
                Side::Left => [
                    (outer.left, outer.bottom),
                    (outer.left, outer.top),
                    (inner.left, inner.top),
                    (cx, cy),
                    (inner.left, inner.bottom),
                ],
            };
            let mut qb = PathBuilder::new();
            qb.move_to(quad[0].0, quad[0].1);
            for &(x, y) in &quad[1..] {
                qb.line_to(x, y);
            }
            qb.close();
            let (Some(q), Some(mut mask)) = (
                qb.finish(),
                Mask::new(self.pixmap.width(), self.pixmap.height()),
            ) else {
                continue;
            };
            mask.fill_path(&q, FillRule::Winding, false, Transform::identity());
            self.pixmap.fill_path(
                &ring,
                &paint_for(color, true),
                FillRule::EvenOdd,
                Transform::identity(),
                Some(&mask),
            );
        }
    }

    /// A `box-shadow`. Outer shadows: the box's shape offset and spread,
    /// blurred, and cut away inside the box. Inset ones: the padding box
    /// minus that shape. The blur is three box-blur passes over an alpha
    /// mask (about a Gaussian with σ = blur / 2), capped for safety.
    #[allow(clippy::too_many_arguments)]
    fn box_shadow(
        &mut self,
        rect: Rect,
        radii: &Radii,
        offset: (f32, f32),
        blur: f32,
        spread: f32,
        color: Color,
        inset: bool,
    ) {
        if color.a == 0 || rect.is_empty() {
            return;
        }
        let blur_px = self.dev_len(blur).clamp(0.0, 200.0);
        let sigma = blur_px / 2.0;
        let pad = (blur_px + 2.0).ceil();
        let grow = |(h, v): (f32, f32), by: f32| {
            if h > 0.0 && v > 0.0 {
                ((h + by).max(0.0), (v + by).max(0.0))
            } else {
                (0.0, 0.0)
            }
        };
        let spread = if inset { -spread } else { spread };
        let shape_rect = Rect::new(
            rect.x + offset.0 - spread,
            rect.y + offset.1 - spread,
            (rect.width + 2.0 * spread).max(0.0),
            (rect.height + 2.0 * spread).max(0.0),
        );
        let shape_radii = Radii {
            top_left: grow(radii.top_left, spread),
            top_right: grow(radii.top_right, spread),
            bottom_right: grow(radii.bottom_right, spread),
            bottom_left: grow(radii.bottom_left, spread),
        };
        let shape = self.snap(shape_rect);
        let boxe = self.snap(rect);
        // The mask covers the shape plus the blur (outer) or the box (inset).
        let area = if inset {
            boxe
        } else {
            Edges4 {
                left: shape.left - pad,
                top: shape.top - pad,
                right: shape.right + pad,
                bottom: shape.bottom + pad,
            }
        };
        let (pw, ph) = (self.pixmap.width() as f32, self.pixmap.height() as f32);
        let left = area.left.max(-pad).floor();
        let top = area.top.max(-pad).floor();
        let right = area.right.min(pw + pad).ceil();
        let bottom = area.bottom.min(ph + pad).ceil();
        let (w, h) = (right - left, bottom - top);
        if w <= 0.0 || h <= 0.0 || w * h > 16.0e6 {
            return;
        }
        let (w, h) = (w as u32, h as u32);
        let shift = Transform::from_translate(-left, -top);
        let fill = |r: Edges4, rr: &Radii, painter: &Self| -> Option<Mask> {
            let mut m = Mask::new(w, h)?;
            if let Some(p) = painter.rounded_path(r, rr) {
                m.fill_path(&p, FillRule::Winding, true, shift);
            } else if r.right > r.left && r.bottom > r.top {
                let p = PathBuilder::from_rect(tiny_skia::Rect::from_ltrb(
                    r.left, r.top, r.right, r.bottom,
                )?);
                m.fill_path(&p, FillRule::Winding, true, shift);
            }
            Some(m)
        };
        let Some(shape_mask) = fill(shape, &shape_radii, self) else {
            return;
        };
        let mut coverage = shape_mask.data().to_vec();
        if sigma > 0.5 {
            box_blur(&mut coverage, w as usize, h as usize, sigma, false);
        }
        let Some(box_mask) = fill(boxe, radii, self) else {
            return;
        };
        for (c, b) in coverage.iter_mut().zip(box_mask.data()) {
            let (cv, bv) = (u32::from(*c), u32::from(*b));
            *c = if inset {
                div255(bv * (255 - cv)) as u8
            } else {
                div255(cv * (255 - bv)) as u8
            };
        }
        self.blend_mask(left as i32, top as i32, w, h, &coverage, color);
    }

    /// Draw `paint_tile` for each tile of size `tile` (repeated per
    /// `repeat`) that meets `clip`, inside the (rounded) clip.
    fn tiles(
        &mut self,
        tile: Rect,
        repeat: (bool, bool),
        clip: Rect,
        radii: &Radii,
        mut paint_tile: impl FnMut(&mut Self, Rect),
    ) {
        if tile.width <= 0.0 || tile.height <= 0.0 || clip.is_empty() {
            return;
        }
        let rounded = !is_square(radii);
        let clip_item = if rounded {
            Clip::RoundedRect(clip, *radii)
        } else {
            Clip::Rect(clip)
        };
        self.push_clip(&clip_item);
        // Only tiles on the canvas matter: intersect the clip with it.
        let (pw, ph) = (self.pixmap.width() as f32, self.pixmap.height() as f32);
        let doc_x = |p: &Self, dev: f32| (dev + p.origin.0 as f32) / p.scale - p.dx;
        let doc_y = |p: &Self, dev: f32| (dev + p.origin.1 as f32) / p.scale - p.dy;
        let lo_x = clip.x.max(doc_x(self, 0.0));
        let hi_x = clip.right().min(doc_x(self, pw));
        let lo_y = clip.y.max(doc_y(self, 0.0));
        let hi_y = clip.bottom().min(doc_y(self, ph));
        if !(lo_x < hi_x && lo_y < hi_y) {
            self.pop_layer();
            return;
        }
        // Tiles are at least a device pixel, and at most MAX_TILES are
        // drawn: more would be enlarged to fit (an approximation).
        const MAX_TILES: f32 = 4096.0;
        let min = 1.0 / self.scale;
        let mut tile = Rect::new(tile.x, tile.y, tile.width.max(min), tile.height.max(min));
        let count = |t: &Rect| {
            let nx = if repeat.0 {
                ((hi_x - lo_x) / t.width).ceil() + 1.0
            } else {
                1.0
            };
            let ny = if repeat.1 {
                ((hi_y - lo_y) / t.height).ceil() + 1.0
            } else {
                1.0
            };
            nx * ny
        };
        let n = count(&tile);
        if n > MAX_TILES {
            let f = (n / MAX_TILES).sqrt();
            tile.width *= if repeat.0 { f } else { 1.0 };
            tile.height *= if repeat.1 { f } else { 1.0 };
        }
        // Tile indices as (first, count): counted with integers, since an
        // index far from zero can't be stepped by 1.0 in `f32`.
        let range = |start: f32, size: f32, lo: f32, hi: f32, rep: bool| -> (f64, u32) {
            if !rep {
                return (0.0, 1);
            }
            let (start, size) = (f64::from(start), f64::from(size));
            let first = ((f64::from(lo) - start) / size).floor();
            let last = ((f64::from(hi) - start) / size).ceil();
            if !first.is_finite() || !last.is_finite() || last < first {
                return (0.0, 0);
            }
            (
                first,
                (last - first).clamp(0.0, f64::from(MAX_TILES)) as u32,
            )
        };
        let (x0, nx) = range(tile.x, tile.width, lo_x, hi_x, repeat.0);
        let (y0, ny) = range(tile.y, tile.height, lo_y, hi_y, repeat.1);
        for j in 0..ny {
            let y = f64::from(tile.y) + (y0 + f64::from(j)) * f64::from(tile.height);
            for i in 0..nx {
                let x = f64::from(tile.x) + (x0 + f64::from(i)) * f64::from(tile.width);
                paint_tile(self, Rect::new(x as f32, y as f32, tile.width, tile.height));
            }
        }
        self.pop_layer();
    }

    /// Fill `rect` with `gradient`, laid out for the tile at `origin` and
    /// moved to `rect`.
    fn gradient(&mut self, rect: Rect, gradient: &Gradient, origin: Rect) {
        let (dx, dy) = (rect.x - origin.x, rect.y - origin.y);
        let e = self.snap(rect);
        let Some(area) = tiny_skia::Rect::from_ltrb(e.left, e.top, e.right, e.bottom) else {
            return;
        };
        let point = |p: &Self, (x, y): (f32, f32)| {
            tiny_skia::Point::from_xy(p.dev_x(x + dx), p.dev_y(y + dy))
        };
        let color = |c: Color| tiny_skia::Color::from_rgba8(c.r, c.g, c.b, c.a);
        // Normalise stop positions to the span from the first to the last.
        let normalise =
            |stops: &[(f32, Color)]| -> Option<(f32, f32, Vec<tiny_skia::GradientStop>)> {
                let first = stops.first()?.0;
                let last = stops.last()?.0;
                let span = last - first;
                if !(span.is_finite()) {
                    return None;
                }
                let span = span.max(1e-3);
                Some((
                    first,
                    span,
                    stops
                        .iter()
                        .map(|&(p, c)| {
                            tiny_skia::GradientStop::new(
                                ((p - first) / span).clamp(0.0, 1.0),
                                color(c),
                            )
                        })
                        .collect(),
                ))
            };
        let shader = match gradient {
            Gradient::Linear {
                start,
                end,
                stops,
                repeating,
            } => {
                let Some((first, span, sk)) = normalise(stops) else {
                    return;
                };
                let (vx, vy) = (end.0 - start.0, end.1 - start.1);
                let len = (vx * vx + vy * vy).sqrt().max(1e-3);
                let (ux, uy) = (vx / len, vy / len);
                let a = (start.0 + ux * first, start.1 + uy * first);
                let b = (a.0 + ux * span, a.1 + uy * span);
                let mode = if *repeating {
                    tiny_skia::SpreadMode::Repeat
                } else {
                    tiny_skia::SpreadMode::Pad
                };
                tiny_skia::LinearGradient::new(
                    point(self, a),
                    point(self, b),
                    sk,
                    mode,
                    Transform::identity(),
                )
            }
            Gradient::Radial {
                center,
                radii,
                stops,
                repeating,
            } => {
                let Some((first, span, sk)) = normalise(stops) else {
                    return;
                };
                let c = point(self, *center);
                let r0 = self.dev_len(first.max(0.0));
                let r1 = self.dev_len((first + span).max(1e-3));
                let mode = if *repeating {
                    tiny_skia::SpreadMode::Repeat
                } else {
                    tiny_skia::SpreadMode::Pad
                };
                // Ellipses: a circle scaled vertically about the centre.
                let sy = if radii.0 > 0.0 {
                    radii.1 / radii.0
                } else {
                    1.0
                };
                let transform = Transform::from_translate(c.x, c.y)
                    .pre_scale(1.0, sy)
                    .pre_translate(-c.x, -c.y);
                tiny_skia::RadialGradient::new(c, r0, c, r1, sk, mode, transform)
            }
        };
        let Some(shader) = shader else {
            return;
        };
        let paint = Paint {
            shader,
            anti_alias: false,
            ..Paint::default()
        };
        self.pixmap
            .fill_rect(area, &paint, Transform::identity(), None);
    }

    /// Start clipping to `clip`: a layer over its bounding box, composited
    /// through the shape's mask (rectangles need none).
    fn push_clip(&mut self, clip: &Clip) {
        match clip {
            Clip::Rect(r) => {
                let e = self.snap(*r);
                // A clip around the whole target clips nothing: no layer.
                let (w, h) = (self.pixmap.width() as f32, self.pixmap.height() as f32);
                if e.left <= 0.0 && e.top <= 0.0 && e.right >= w && e.bottom >= h {
                    self.layers.push(Suspended {
                        pixmap: None,
                        origin: self.origin,
                        kind: LayerKind::Discard,
                        at: (0, 0),
                    });
                    return;
                }
                self.push_layer(e, LayerKind::Clip(None));
            }
            Clip::RoundedRect(r, radii) => {
                let e = self.snap(*r);
                let path = self.rounded_path(e, radii);
                self.push_shape(e, path);
            }
            Clip::Ellipse { center, radii } => {
                let (cx, cy) = (self.dev_x(center.0), self.dev_y(center.1));
                let (rx, ry) = (self.dev_len(radii.0), self.dev_len(radii.1));
                let bounds = Edges4 {
                    left: (cx - rx).floor(),
                    top: (cy - ry).floor(),
                    right: (cx + rx).ceil(),
                    bottom: (cy + ry).ceil(),
                };
                let path = tiny_skia::Rect::from_ltrb(cx - rx, cy - ry, cx + rx, cy + ry)
                    .and_then(PathBuilder::from_oval);
                self.push_shape(bounds, path);
            }
            Clip::Polygon(points) => {
                let pts: Vec<(f32, f32)> = points
                    .iter()
                    .map(|&(x, y)| (self.dev_x(x), self.dev_y(y)))
                    .collect();
                let fold = |f: fn(f32, f32) -> f32, init: f32, i: usize| {
                    pts.iter()
                        .map(|p| if i == 0 { p.0 } else { p.1 })
                        .fold(init, f)
                };
                let bounds = Edges4 {
                    left: fold(f32::min, f32::INFINITY, 0).floor(),
                    top: fold(f32::min, f32::INFINITY, 1).floor(),
                    right: fold(f32::max, f32::NEG_INFINITY, 0).ceil(),
                    bottom: fold(f32::max, f32::NEG_INFINITY, 1).ceil(),
                };
                let mut pb = PathBuilder::new();
                if let Some(&(x, y)) = pts.first() {
                    pb.move_to(x, y);
                    for &(x, y) in &pts[1..] {
                        pb.line_to(x, y);
                    }
                    pb.close();
                }
                self.push_shape(bounds, pb.finish());
            }
        }
    }

    /// A layer clipped to `path` (in target pixels); no path clips
    /// everything.
    fn push_shape(&mut self, bounds: Edges4, path: Option<SkPath>) {
        let finite_bounds = [bounds.left, bounds.top, bounds.right, bounds.bottom]
            .iter()
            .all(|v| v.is_finite());
        match path {
            Some(path) if finite_bounds => self.push_layer(bounds, LayerKind::Clip(Some(path))),
            _ => self.push_layer(
                Edges4 {
                    left: 0.0,
                    top: 0.0,
                    right: 0.0,
                    bottom: 0.0,
                },
                LayerKind::Discard,
            ),
        }
    }

    /// Start painting the untransformed content of a group with paint
    /// area `bounds` into a layer that is drawn through `matrix` (in
    /// document coordinates) when popped. Only the part of the layer that
    /// can land on the current target is allocated.
    fn push_transform(&mut self, bounds: Rect, matrix: &[f32; 6]) {
        // Document coordinates to target pixels, and back.
        let s = self.scale;
        let to_dev = Transform::from_row(
            s,
            0.0,
            0.0,
            s,
            self.dx * s - self.origin.0 as f32,
            self.dy * s - self.origin.1 as f32,
        );
        let [a, b, c, d, e, f] = *matrix;
        let m = Transform::from_row(a, b, c, d, e, f);
        let full = to_dev
            .invert()
            .map(|from_dev| from_dev.post_concat(m).post_concat(to_dev));
        let discard = |p: &mut Self| {
            p.push_layer(
                Edges4 {
                    left: 0.0,
                    top: 0.0,
                    right: 0.0,
                    bottom: 0.0,
                },
                LayerKind::Discard,
            );
        };
        let Some(mut full) = full.filter(|t| t.is_finite()) else {
            return discard(self);
        };
        let Some(back) = full.invert() else {
            return discard(self);
        };
        // A pure translation lands on whole pixels, staying sharp.
        if full.is_translate() {
            full.tx = full.tx.round();
            full.ty = full.ty.round();
        }
        // The target's corners, mapped back into untransformed pixels.
        let (w, h) = (self.pixmap.width() as f32, self.pixmap.height() as f32);
        let mut corners = [
            tiny_skia::Point::from_xy(0.0, 0.0),
            tiny_skia::Point::from_xy(w, 0.0),
            tiny_skia::Point::from_xy(0.0, h),
            tiny_skia::Point::from_xy(w, h),
        ];
        back.map_points(&mut corners);
        let fold = |f: fn(f32, f32) -> f32, init: f32, get: fn(&tiny_skia::Point) -> f32| {
            corners.iter().map(get).fold(init, f)
        };
        let e = self.snap(bounds);
        let left = e.left.max(fold(f32::min, f32::INFINITY, |p| p.x).floor());
        let top = e.top.max(fold(f32::min, f32::INFINITY, |p| p.y).floor());
        let right = e
            .right
            .min(fold(f32::max, f32::NEG_INFINITY, |p| p.x).ceil());
        let bottom = e
            .bottom
            .min(fold(f32::max, f32::NEG_INFINITY, |p| p.y).ceil());
        let max = MAX_DIMENSION as f32 / 2.0;
        let (lw, lh) = (
            (right - left).clamp(0.0, max),
            (bottom - top).clamp(0.0, max),
        );
        if !(left.is_finite() && top.is_finite()) || lw < 1.0 || lh < 1.0 {
            return discard(self);
        }
        let Some(layer) = Pixmap::new(lw as u32, lh as u32) else {
            return discard(self);
        };
        let at = (left as i32, top as i32);
        let kind = LayerKind::Transform(full.pre_translate(at.0 as f32, at.1 as f32));
        let parent = std::mem::replace(&mut self.pixmap, layer);
        self.layers.push(Suspended {
            pixmap: Some(parent),
            origin: self.origin,
            kind,
            at,
        });
        self.origin = (self.origin.0 + at.0, self.origin.1 + at.1);
    }

    /// A CSS length in device pixels.
    fn dev_len(&self, v: f32) -> f32 {
        finite(finite(v) * self.scale)
    }

    /// The rectangle's edges on the canvas, rounded to whole pixels so that
    /// adjacent boxes meet without seams.
    fn snap(&self, r: Rect) -> Edges4 {
        let left = self.dev_x(r.x).round();
        let top = self.dev_y(r.y).round();
        Edges4 {
            left,
            top,
            right: self.dev_x(r.x + r.width).round().max(left),
            bottom: self.dev_y(r.y + r.height).round().max(top),
        }
    }

    fn fill_edges(&mut self, e: Edges4, color: Color) {
        if color.a == 0 {
            return;
        }
        if let Some(r) = tiny_skia::Rect::from_ltrb(e.left, e.top, e.right, e.bottom) {
            self.pixmap
                .fill_rect(r, &paint_for(color, false), Transform::identity(), None);
        }
    }

    fn fill_polygon(&mut self, points: &[(f32, f32)], color: Color, anti_alias: bool) {
        if color.a == 0 || points.len() < 3 {
            return;
        }
        let mut pb = PathBuilder::new();
        pb.move_to(points[0].0, points[0].1);
        for p in &points[1..] {
            pb.line_to(p.0, p.1);
        }
        pb.close();
        if let Some(path) = pb.finish() {
            self.pixmap.fill_path(
                &path,
                &paint_for(color, anti_alias),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
    }

    fn rect(&mut self, rect: Rect, color: Color) {
        let e = self.snap(rect);
        self.fill_edges(e, color);
    }

    fn border(
        &mut self,
        rect: Rect,
        widths: &Edges<f32>,
        colors: &Edges<Color>,
        styles: &Edges<BorderStyle>,
    ) {
        let outer = self.snap(rect);
        let w = Edges {
            top: self.dev_len(widths.top).max(0.0),
            right: self.dev_len(widths.right).max(0.0),
            bottom: self.dev_len(widths.bottom).max(0.0),
            left: self.dev_len(widths.left).max(0.0),
        };
        for s in SIDES {
            let width = side(&w, s);
            let color = side(colors, s);
            if width <= 0.0 || color.a == 0 {
                continue;
            }
            // For the 3D styles, the top and left sides are the "upper" ones.
            let upper = matches!(s, Side::Top | Side::Left);
            match side(styles, s) {
                BorderStyle::None | BorderStyle::Hidden => {}
                BorderStyle::Solid => self.band(outer, &w, s, 0.0, 1.0, color),
                BorderStyle::Double if width < 3.0 => self.band(outer, &w, s, 0.0, 1.0, color),
                BorderStyle::Double => {
                    self.band(outer, &w, s, 0.0, 1.0 / 3.0, color);
                    self.band(outer, &w, s, 2.0 / 3.0, 1.0, color);
                }
                BorderStyle::Inset => {
                    let c = if upper { dark(color) } else { color };
                    self.band(outer, &w, s, 0.0, 1.0, c);
                }
                BorderStyle::Outset => {
                    let c = if upper { color } else { dark(color) };
                    self.band(outer, &w, s, 0.0, 1.0, c);
                }
                style @ (BorderStyle::Groove | BorderStyle::Ridge) => {
                    // Groove: the outer half looks inset, the inner outset.
                    let outer_dark = upper == (style == BorderStyle::Groove);
                    let (a, b) = if outer_dark {
                        (dark(color), color)
                    } else {
                        (color, dark(color))
                    };
                    self.band(outer, &w, s, 0.0, 0.5, a);
                    self.band(outer, &w, s, 0.5, 1.0, b);
                }
                style @ (BorderStyle::Dashed | BorderStyle::Dotted) => {
                    self.broken_side(outer, &w, s, style == BorderStyle::Dotted, color);
                }
            }
        }
    }

    /// Fill side `s` of the ring between `outer` inset by `from` × the
    /// border widths and `outer` inset by `to` × the widths. With `from = 0`
    /// and `to = 1` that is the whole border; the trapezoid shape gives
    /// mitred corners where sides of different colours meet.
    fn band(
        &mut self,
        outer: Edges4,
        widths: &Edges<f32>,
        s: Side,
        from: f32,
        to: f32,
        color: Color,
    ) {
        let scaled = |f: f32| Edges {
            top: widths.top * f,
            right: widths.right * f,
            bottom: widths.bottom * f,
            left: widths.left * f,
        };
        let o = outer.inset(scaled(from));
        let i = outer.inset(scaled(to));
        let points = match s {
            Side::Top => [
                (o.left, o.top),
                (o.right, o.top),
                (i.right, i.top),
                (i.left, i.top),
            ],
            Side::Right => [
                (o.right, o.top),
                (o.right, o.bottom),
                (i.right, i.bottom),
                (i.right, i.top),
            ],
            Side::Bottom => [
                (o.right, o.bottom),
                (o.left, o.bottom),
                (i.left, i.bottom),
                (i.right, i.bottom),
            ],
            Side::Left => [
                (o.left, o.bottom),
                (o.left, o.top),
                (i.left, i.top),
                (i.left, i.bottom),
            ],
        };
        // Aliased fill: shared diagonal edges between same-coloured sides
        // would otherwise show a faint seam.
        self.fill_polygon(&points, color, false);
    }

    /// A dashed or dotted side. Top and bottom run the full width of the
    /// box; left and right fill the space between them. Dashes are spaced
    /// so that both ends of a side start and finish with a dash.
    fn broken_side(
        &mut self,
        outer: Edges4,
        widths: &Edges<f32>,
        s: Side,
        dotted: bool,
        color: Color,
    ) {
        let inner = outer.inset(*widths);
        // The side's strip: along-axis extent and across-axis extent.
        let (along, across, horizontal) = match s {
            Side::Top => ((outer.left, outer.right), (outer.top, inner.top), true),
            Side::Bottom => (
                (outer.left, outer.right),
                (inner.bottom, outer.bottom),
                true,
            ),
            Side::Left => ((inner.top, inner.bottom), (outer.left, inner.left), false),
            Side::Right => ((inner.top, inner.bottom), (inner.right, outer.right), false),
        };
        let length = along.1 - along.0;
        let thickness = across.1 - across.0;
        if length <= 0.0 || thickness <= 0.0 {
            return;
        }
        // Nominal dash length: one width for dots, three for dashes, with
        // gaps of the same length.
        let nominal = if dotted { thickness } else { thickness * 3.0 };
        let max_dashes = 4096.0;
        let dashes = ((length / nominal + 1.0) / 2.0)
            .round()
            .clamp(1.0, max_dashes);
        let step = length / (2.0 * dashes - 1.0);
        for k in 0..dashes as u32 {
            let a = along.0 + step * 2.0 * k as f32;
            let b = a + step;
            if dotted {
                let r = thickness.min(step) / 2.0;
                let c_along = (a + b) / 2.0;
                let c_across = (across.0 + across.1) / 2.0;
                let (cx, cy) = if horizontal {
                    (c_along, c_across)
                } else {
                    (c_across, c_along)
                };
                if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
                    self.pixmap.fill_path(
                        &path,
                        &paint_for(color, true),
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                }
            } else {
                let (a, b) = (a.round(), b.round());
                let e = if horizontal {
                    Edges4 {
                        left: a,
                        right: b,
                        top: across.0,
                        bottom: across.1,
                    }
                } else {
                    Edges4 {
                        left: across.0,
                        right: across.1,
                        top: a,
                        bottom: b,
                    }
                };
                self.fill_edges(e, color);
            }
        }
    }

    /// Draw `image` over `rect`, snapped to whole device pixels. SVGs are
    /// drawn as vectors at the device size, so they stay sharp at any
    /// scale.
    fn image(&mut self, rect: Rect, image: &ImageData) {
        let e = self.snap(rect);
        let (w, h) = (e.right - e.left, e.bottom - e.top);
        let (pw, ph) = (self.pixmap.width() as f32, self.pixmap.height() as f32);
        if w <= 0.0 || h <= 0.0 || e.right <= 0.0 || e.bottom <= 0.0 || e.left >= pw || e.top >= ph
        {
            return;
        }
        match image.content() {
            ImageData::Dense { .. } => unreachable!("`content` unwraps densities"),
            ImageData::Raster(img) => self.raster_image(e, w, h, img),
            ImageData::Vector(svg) => {
                if let Some(dest) = tiny_skia::Rect::from_ltrb(e.left, e.top, e.right, e.bottom) {
                    svg.render(&mut self.pixmap.as_mut(), dest, self.scale);
                }
            }
        }
    }

    /// Stretch pixels over the snapped rect. Unscaled images are copied
    /// exactly; scaled ones are filtered bilinearly (without mipmaps, so
    /// strong downscaling can alias).
    fn raster_image(&mut self, e: Edges4, w: f32, h: f32, image: &Image) {
        let Some(src) = PixmapRef::from_bytes(&image.pixels, image.width, image.height) else {
            return;
        };
        let sx = w / image.width as f32;
        let sy = h / image.height as f32;
        let quality = if sx == 1.0 && sy == 1.0 {
            FilterQuality::Nearest
        } else {
            FilterQuality::Bilinear
        };
        let paint = PixmapPaint {
            quality,
            ..PixmapPaint::default()
        };
        let transform = Transform::from_row(sx, 0.0, 0.0, sy, e.left, e.top);
        self.pixmap.draw_pixmap(0, 0, src, &paint, transform, None);
    }

    fn line(&mut self, from: (f32, f32), to: (f32, f32), width: f32, color: Color) {
        let width = self.dev_len(width).max(1.0);
        let (x0, y0) = (self.dev_x(from.0), self.dev_y(from.1));
        let (x1, y1) = (self.dev_x(to.0), self.dev_y(to.1));
        if y0 == y1 {
            // Horizontal lines (all text decorations) are snapped to whole
            // pixels so they stay crisp.
            let thickness = width.round().max(1.0);
            let top = (y0 - thickness / 2.0).round();
            self.fill_edges(
                Edges4 {
                    left: x0.min(x1).round(),
                    right: x0.max(x1).round(),
                    top,
                    bottom: top + thickness,
                },
                color,
            );
            return;
        }
        let mut pb = PathBuilder::new();
        pb.move_to(x0, y0);
        pb.line_to(x1, y1);
        if let Some(path) = pb.finish() {
            let stroke = tiny_skia::Stroke {
                width,
                ..Default::default()
            };
            self.pixmap.stroke_path(
                &path,
                &paint_for(color, true),
                &stroke,
                Transform::identity(),
                None,
            );
        }
    }

    /// Composite each glyph's coverage mask in `color`. Glyphs are placed at
    /// whole-pixel positions: the baseline is snapped, and each glyph's
    /// origin is rounded horizontally.
    fn text(
        &mut self,
        fonts: &FontContext,
        origin: (f32, f32),
        run: &ShapedRun,
        font: FontId,
        size: f32,
        color: Color,
    ) {
        if color.a == 0 {
            return;
        }
        let baseline = self.dev_y(origin.1).round();
        let size = self.dev_len(size);
        let height = self.pixmap.height() as f32;
        // Skip runs that are certainly off the canvas (generously, since
        // glyphs can extend well beyond the font size).
        let reach = size.abs() * 2.0 + 2.0;
        if baseline + reach < 0.0 || baseline - reach > height {
            return;
        }
        let mut pen = self.dev_x(origin.0);
        for g in &run.glyphs {
            let x = finite(pen + self.dev_len(g.x_offset)).round() as i32;
            let y = finite(baseline - self.dev_len(g.y_offset)).round() as i32;
            pen = finite(pen + self.dev_len(g.advance));
            let raster = fonts.rasterize(g.fallback.unwrap_or(font), size, g.id);
            if raster.width == 0 || raster.height == 0 {
                continue;
            }
            let (gx, gy) = (x.saturating_add(raster.left), y.saturating_sub(raster.top));
            match &raster.color {
                // Color glyphs (emoji) keep their colors; the text color's
                // alpha still applies.
                Some(rgba) => self.blend_rgba(gx, gy, raster.width, raster.height, rgba, color.a),
                None => {
                    self.blend_mask(gx, gy, raster.width, raster.height, &raster.coverage, color)
                }
            }
        }
    }

    /// Source-over blend premultiplied RGBA `image` (`w` × `h`), scaled by
    /// `alpha`, into the pixmap with its top-left corner at `(x0, y0)`.
    fn blend_rgba(&mut self, x0: i32, y0: i32, w: u32, h: u32, image: &[u8], alpha: u8) {
        let pw = self.pixmap.width() as i32;
        let ph = self.pixmap.height() as i32;
        let data = self.pixmap.data_mut();
        let ga = u32::from(alpha);
        for my in 0..h as i32 {
            let py = y0.saturating_add(my);
            if py < 0 || py >= ph {
                continue;
            }
            for mx in 0..w as i32 {
                let px = x0.saturating_add(mx);
                if px < 0 || px >= pw {
                    continue;
                }
                let s = (my as u32 * w + mx as u32) as usize * 4;
                let Some(src) = image.get(s..s + 4) else {
                    continue;
                };
                let src = [
                    div255(u32::from(src[0]) * ga),
                    div255(u32::from(src[1]) * ga),
                    div255(u32::from(src[2]) * ga),
                    div255(u32::from(src[3]) * ga),
                ];
                if src[3] == 0 {
                    continue;
                }
                let i = ((py * pw + px) * 4) as usize;
                let inv = 255 - src[3];
                for (d, s) in data[i..i + 4].iter_mut().zip(src) {
                    *d = (s + div255(u32::from(*d) * inv)).min(255) as u8;
                }
            }
        }
    }

    /// Source-over blend `color`, with each pixel's alpha scaled by the
    /// coverage mask, into the premultiplied pixmap.
    fn blend_mask(&mut self, x0: i32, y0: i32, w: u32, h: u32, coverage: &[u8], color: Color) {
        let pw = self.pixmap.width() as i32;
        let ph = self.pixmap.height() as i32;
        let data = self.pixmap.data_mut();
        let ca = u32::from(color.a);
        for my in 0..h as i32 {
            let py = y0.saturating_add(my);
            if py < 0 || py >= ph {
                continue;
            }
            for mx in 0..w as i32 {
                let px = x0.saturating_add(mx);
                if px < 0 || px >= pw {
                    continue;
                }
                let cov = u32::from(coverage[(my as u32 * w + mx as u32) as usize]);
                // Source alpha, 0..=255.
                let sa = div255(cov * ca);
                if sa == 0 {
                    continue;
                }
                let i = ((py * pw + px) * 4) as usize;
                let inv = 255 - sa;
                let src = [
                    div255(u32::from(color.r) * sa),
                    div255(u32::from(color.g) * sa),
                    div255(u32::from(color.b) * sa),
                    sa,
                ];
                for (d, s) in data[i..i + 4].iter_mut().zip(src) {
                    *d = (s + div255(u32::from(*d) * inv)).min(255) as u8;
                }
            }
        }
    }
}

/// Approximate a Gaussian blur of an alpha mask with three box blurs
/// Draw `src` over `dst` with its top-left corner at `at`, scaled by
/// `opacity`: premultiplied source-over in 8-bit integer arithmetic,
/// skipping transparent pixels. Much cheaper than a general pipeline for
/// compositing clip and opacity layers.
fn composite_over(dst: &mut Pixmap, src: &Pixmap, at: (i32, i32), opacity: f32) {
    let op = opacity.clamp(0.0, 1.0);
    if op <= 0.0 {
        return;
    }
    let opaque = op >= 1.0;
    let (dw, dh) = (dst.width() as i32, dst.height() as i32);
    let (sw, sh) = (src.width() as i32, src.height() as i32);
    let x0 = at.0.max(0);
    let y0 = at.1.max(0);
    let x1 = (at.0 + sw).min(dw);
    let y1 = (at.1 + sh).min(dh);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let src_data = src.data();
    let dst_data = dst.data_mut();
    for y in y0..y1 {
        let s_row = ((y - at.1) * sw + (x0 - at.0)) as usize * 4;
        let d_row = (y * dw + x0) as usize * 4;
        let n = (x1 - x0) as usize * 4;
        let s = &src_data[s_row..s_row + n];
        let d = &mut dst_data[d_row..d_row + n];
        let mut i = 0;
        while i < n {
            let a = s[i + 3];
            // Runs of transparent pixels are skipped and runs of opaque
            // ones copied whole.
            if a == 0 || (a == 255 && opaque) {
                let mut j = i + 4;
                while j < n && s[j + 3] == a {
                    j += 4;
                }
                if a == 255 {
                    d[i..j].copy_from_slice(&s[i..j]);
                }
                i = j;
                continue;
            }
            let inv = 1.0 - f32::from(a) / 255.0 * op;
            for c in i..i + 4 {
                let v = f32::from(s[c]) * op + f32::from(d[c]) * inv;
                d[c] = v.round().min(255.0) as u8;
            }
            i += 4;
        }
    }
}

/// Blur the premultiplied RGBA pixels of `data` (`pw` × `ph`) inside
/// `e` (device pixels; only inside `path`, when given) with a Gaussian of
/// `sigma` device pixels, sampling around it. Large blurs work on a
/// downsampled copy, which looks the same and costs a fraction.
fn blur_area(data: &mut [u8], pw: u32, ph: u32, e: Edges4, path: Option<&SkPath>, sigma: f32) {
    let (pw, ph) = (i64::from(pw), i64::from(ph));
    let pad = (sigma * 3.0).ceil() as i64;
    let x0 = (e.left.floor() as i64 - pad).clamp(0, pw);
    let y0 = (e.top.floor() as i64 - pad).clamp(0, ph);
    let x1 = (e.right.ceil() as i64 + pad).clamp(0, pw);
    let y1 = (e.bottom.ceil() as i64 + pad).clamp(0, ph);
    let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
    if w == 0 || h == 0 || (w as u64) * (h as u64) > 16 * 1024 * 1024 {
        return;
    }
    // Every `step` pixels (in each direction) become one.
    let step = ((sigma / 3.0).floor() as usize).clamp(1, 8);
    let (sw, sh) = (w.div_ceil(step), h.div_ceil(step));
    let stride = pw as usize * 4;
    let mut planes = vec![vec![0u8; sw * sh]; 4];
    for sy in 0..sh {
        for sx in 0..sw {
            let mut sum = [0u32; 4];
            let mut n = 0u32;
            for y in sy * step..((sy + 1) * step).min(h) {
                let row = (y0 as usize + y) * stride + x0 as usize * 4;
                for x in sx * step..((sx + 1) * step).min(w) {
                    for (c, s) in sum.iter_mut().enumerate() {
                        *s += u32::from(data[row + x * 4 + c]);
                    }
                    n += 1;
                }
            }
            for (c, plane) in planes.iter_mut().enumerate() {
                plane[sy * sw + sx] = ((sum[c] + n / 2) / n.max(1)) as u8;
            }
        }
    }
    for plane in &mut planes {
        // What lies past the edge of the canvas is taken to continue it,
        // as browsers do, rather than to be transparent black, which
        // would darken the edges.
        box_blur(plane, sw, sh, sigma / step as f32, true);
    }
    // Coverage of the (rounded) area, in region coordinates.
    let Some(mut mask) = Mask::new(w as u32, h as u32) else {
        return;
    };
    let shift = Transform::from_translate(-x0 as f32, -y0 as f32);
    match path {
        Some(p) => mask.fill_path(p, FillRule::Winding, true, shift),
        None => {
            if let Some(r) = tiny_skia::Rect::from_ltrb(e.left, e.top, e.right, e.bottom) {
                mask.fill_path(&PathBuilder::from_rect(r), FillRule::Winding, true, shift);
            }
        }
    }
    let cover = mask.data();
    // Bilinear upsampling of the small blurred planes.
    let sample = |plane: &[u8], fx: f32, fy: f32| -> u32 {
        let fx = (fx - 0.5).clamp(0.0, (sw - 1) as f32);
        let fy = (fy - 0.5).clamp(0.0, (sh - 1) as f32);
        let (ix, iy) = (fx as usize, fy as usize);
        let (ix1, iy1) = ((ix + 1).min(sw - 1), (iy + 1).min(sh - 1));
        let (tx, ty) = (fx - ix as f32, fy - iy as f32);
        let p = |x: usize, y: usize| f32::from(plane[y * sw + x]);
        let top = p(ix, iy) * (1.0 - tx) + p(ix1, iy) * tx;
        let bottom = p(ix, iy1) * (1.0 - tx) + p(ix1, iy1) * tx;
        (top * (1.0 - ty) + bottom * ty).round() as u32
    };
    for y in 0..h {
        let row = (y0 as usize + y) * stride + x0 as usize * 4;
        let fy = (y as f32 + 0.5) / step as f32;
        for x in 0..w {
            let a = u32::from(cover[y * w + x]);
            if a == 0 {
                continue;
            }
            let fx = (x as f32 + 0.5) / step as f32;
            for (c, plane) in planes.iter().enumerate() {
                let d = &mut data[row + x * 4 + c];
                let blurred = if step == 1 {
                    u32::from(plane[y * sw + x])
                } else {
                    sample(plane, fx, fy)
                };
                *d = div255(blurred * a + u32::from(*d) * (255 - a)) as u8;
            }
        }
    }
}

/// Apply the `backdrop-filter` blurs of `position: fixed` content to
/// `canvas`, a frame of the page's scrolling content painted at `scale`:
/// [`PaintPass::Fixed`] paints that content on its own and skips them, as
/// what they blur is underneath.
pub fn apply_fixed_backdrops(list: &[DisplayItem], canvas: &mut Canvas, scale: f32) {
    let mut depth = 0u32;
    for item in list {
        match item {
            DisplayItem::PushFixed => depth += 1,
            DisplayItem::PopFixed => depth = depth.saturating_sub(1),
            DisplayItem::BackdropBlur { rect, sigma, .. } if depth > 0 => {
                let s = |v: f32| (v * scale).round();
                let e = Edges4 {
                    left: s(rect.x),
                    top: s(rect.y),
                    right: s(rect.right()),
                    bottom: s(rect.bottom()),
                };
                let (w, h) = (canvas.width, canvas.height);
                blur_area(&mut canvas.pixels, w, h, e, None, sigma * scale);
            }
            _ => {}
        }
    }
}

/// (each horizontal then vertical). With `extend`, pixels past the edges
/// repeat the edge; otherwise they are zero (a shadow fades out there).
fn box_blur(data: &mut [u8], w: usize, h: usize, sigma: f32, extend: bool) {
    // Box width for three passes (W3C filter effects).
    let d = ((sigma * 3.0 * (2.0 * std::f32::consts::PI).sqrt() / 4.0) + 0.5).floor() as usize;
    let r = (d / 2).max(1);
    let mut tmp = vec![0u8; data.len()];
    for _ in 0..3 {
        blur_pass(data, &mut tmp, w, h, r, true, extend);
        blur_pass(&tmp, data, w, h, r, false, extend);
    }
}

/// One box blur of radius `r` along rows (`horizontal`) or columns; see
/// [`box_blur`] for `extend`.
fn blur_pass(
    src: &[u8],
    dst: &mut [u8],
    w: usize,
    h: usize,
    r: usize,
    horizontal: bool,
    extend: bool,
) {
    let (lines, len) = if horizontal { (h, w) } else { (w, h) };
    let at = |line: usize, i: usize| {
        if horizontal {
            line * w + i
        } else {
            i * w + line
        }
    };
    let window = (2 * r + 1) as u32;
    if len == 0 {
        return;
    }
    for line in 0..lines {
        // The value at index `i`, which may be past either end.
        let value = |i: isize| -> u32 {
            if (0..len as isize).contains(&i) {
                u32::from(src[at(line, i as usize)])
            } else if extend {
                u32::from(src[at(line, i.clamp(0, len as isize - 1) as usize)])
            } else {
                0
            }
        };
        let r = r as isize;
        let mut sum: u32 = (-r..=r).map(value).sum();
        for i in 0..len as isize {
            dst[at(line, i as usize)] = ((sum + window / 2) / window) as u8;
            sum += value(i + r + 1);
            sum -= value(i - r);
        }
    }
}

/// Apply one `filter` function to a layer painted at `scale`.
// shortcut: blurs and shadows are cut at the edge of what is being painted,
// until layers are painted with a margin around it
fn apply_filter(layer: &mut Pixmap, filter: &Filter<f32, Color>, scale: f32) {
    let (w, h) = (layer.width() as usize, layer.height() as usize);
    let blur = |plane: &mut [u8], sigma: f32| {
        if sigma > 0.0 && sigma.is_finite() {
            box_blur(plane, w, h, sigma, false);
        }
    };
    match filter {
        Filter::Color(rows) => {
            for px in layer.data_mut().chunks_exact_mut(4) {
                let a = f32::from(px[3]);
                if a == 0.0 {
                    continue;
                }
                let [r, g, b] = [px[0], px[1], px[2]].map(|c| f32::from(c) / a);
                for (c, row) in px.iter_mut().zip(rows) {
                    let v = r * row[0] + g * row[1] + b * row[2] + row[3];
                    *c = (v.clamp(0.0, 1.0) * a).round() as u8;
                }
            }
        }
        Filter::Opacity(o) => {
            for c in layer.data_mut() {
                *c = (f32::from(*c) * o).round() as u8;
            }
        }
        Filter::Blur(sigma) => {
            for channel in 0..4 {
                let mut plane: Vec<u8> =
                    layer.data()[channel..].iter().step_by(4).copied().collect();
                blur(&mut plane, sigma * scale);
                for (px, v) in layer.data_mut().chunks_exact_mut(4).zip(plane) {
                    px[channel] = v;
                }
            }
        }
        Filter::DropShadow(s) => {
            let (dx, dy) = ((s.x * scale).round() as i64, (s.y * scale).round() as i64);
            let mut shadow = vec![0u8; w * h];
            let source = |v: usize, d: i64, len: usize| {
                usize::try_from(v as i64 - d).ok().filter(|v| *v < len)
            };
            for y in 0..h {
                let Some(sy) = source(y, dy, h) else { continue };
                for x in 0..w {
                    if let Some(sx) = source(x, dx, w) {
                        shadow[y * w + x] = layer.data()[(sy * w + sx) * 4 + 3];
                    }
                }
            }
            blur(&mut shadow, s.blur / 2.0 * scale);
            let color = [s.color.r, s.color.g, s.color.b, 255];
            for (px, a) in layer.data_mut().chunks_exact_mut(4).zip(shadow) {
                let a = div255(u32::from(a) * u32::from(s.color.a));
                let under = div255(a * (255 - u32::from(px[3])));
                for (c, of) in px.iter_mut().zip(color) {
                    *c = (u32::from(*c) + div255(under * u32::from(of))).min(255) as u8;
                }
            }
        }
    }
}

/// `v / 255`, rounded, for `v` up to `255 * 255`.
fn div255(v: u32) -> u32 {
    (v + 128 + ((v + 128) >> 8)) >> 8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display_list::Clip;

    const RED: Color = Color::rgb(255, 0, 0);
    const BLUE: Color = Color::rgb(0, 0, 255);
    const WHITE: [u8; 4] = [255, 255, 255, 255];

    fn draw(items: &[DisplayItem], w: u32, h: u32) -> Canvas {
        paint(items, &FontContext::new(), w, h, 0.0)
    }

    fn rgba(c: Color) -> [u8; 4] {
        [c.r, c.g, c.b, c.a]
    }

    #[test]
    fn backdrop_blurs_extend_the_edges_and_shadows_fade() {
        let mut flat = vec![200u8; 10 * 10];
        box_blur(&mut flat, 10, 10, 4.0, true);
        assert!(
            flat.iter().all(|&v| v == 200),
            "an even backdrop stays even"
        );
        let mut faded = vec![200u8; 10 * 10];
        box_blur(&mut faded, 10, 10, 4.0, false);
        assert!(faded[0] < faded[55], "a shadow fades at its edges");
    }

    #[test]
    fn div255_rounds() {
        for v in 0..=255u32 * 255 {
            assert_eq!(div255(v), (v as f32 / 255.0).round() as u32, "{v}");
        }
    }

    #[test]
    fn blank_canvas_is_white() {
        let c = draw(&[], 3, 2);
        assert_eq!(c.pixels.len(), 3 * 2 * 4);
        assert!(c.pixels.chunks(4).all(|p| p == WHITE));
    }

    #[test]
    fn rects_snap_to_whole_pixels() {
        let c = draw(
            &[DisplayItem::Rect {
                rect: Rect::new(1.4, 1.6, 2.2, 1.0),
                color: RED,
            }],
            6,
            4,
        );
        // Left 1.4 → 1, right 3.6 → 4, top 1.6 → 2, bottom 2.6 → 3.
        for y in 0..4 {
            for x in 0..6 {
                let inside = (1..4).contains(&x) && y == 2;
                let expected = if inside { rgba(RED) } else { WHITE };
                assert_eq!(c.pixel(x, y), Some(expected), "({x},{y})");
            }
        }
    }

    #[test]
    fn translucent_colours_blend_and_output_is_not_premultiplied() {
        let c = draw(
            &[DisplayItem::Rect {
                rect: Rect::new(0.0, 0.0, 1.0, 1.0),
                color: Color::rgba(0, 0, 0, 128),
            }],
            1,
            1,
        );
        let [r, g, b, a] = c.pixel(0, 0).unwrap();
        assert_eq!(a, 255);
        assert!((126..=128).contains(&r) && r == g && g == b, "{r}");
    }

    #[test]
    fn scrolling_moves_content_up() {
        let items = [DisplayItem::Rect {
            rect: Rect::new(0.0, 10.0, 1.0, 1.0),
            color: RED,
        }];
        let c = paint(&items, &FontContext::new(), 1, 4, 8.0);
        assert_eq!(c.pixel(0, 2), Some(rgba(RED)));
        assert_eq!(c.pixel(0, 1), Some(WHITE));
    }

    fn border(style: BorderStyle, width: f32, color: Color) -> DisplayItem {
        DisplayItem::Border {
            rect: Rect::new(0.0, 0.0, 30.0, 30.0),
            radii: Radii::default(),
            widths: Edges::all(width),
            colors: Edges::all(color),
            styles: Edges::all(style),
        }
    }

    #[test]
    fn solid_border_is_a_ring() {
        let c = draw(&[border(BorderStyle::Solid, 3.0, RED)], 30, 30);
        for (x, y) in [(0, 0), (29, 29), (2, 15), (15, 27), (0, 29), (29, 0)] {
            assert_eq!(c.pixel(x, y), Some(rgba(RED)), "({x},{y})");
        }
        for (x, y) in [(3, 3), (15, 15), (26, 26)] {
            assert_eq!(c.pixel(x, y), Some(WHITE), "({x},{y})");
        }
    }

    #[test]
    fn border_corners_are_mitred() {
        let c = draw(
            &[DisplayItem::Border {
                radii: Radii::default(),
                rect: Rect::new(0.0, 0.0, 20.0, 20.0),
                widths: Edges::all(10.0),
                colors: Edges {
                    top: RED,
                    right: BLUE,
                    bottom: BLUE,
                    left: BLUE,
                },
                styles: Edges::all(BorderStyle::Solid),
            }],
            20,
            20,
        );
        // Above the top-left diagonal is the top side; below, the left.
        assert_eq!(c.pixel(6, 1), Some(rgba(RED)));
        assert_eq!(c.pixel(1, 6), Some(rgba(BLUE)));
    }

    #[test]
    fn double_border_has_a_gap() {
        let c = draw(&[border(BorderStyle::Double, 9.0, RED)], 30, 30);
        assert_eq!(c.pixel(15, 1), Some(rgba(RED)));
        assert_eq!(c.pixel(15, 4), Some(WHITE));
        assert_eq!(c.pixel(15, 7), Some(rgba(RED)));
    }

    #[test]
    fn dashed_border_has_gaps_and_dashed_ends() {
        let c = draw(&[border(BorderStyle::Dashed, 2.0, RED)], 30, 30);
        let top: Vec<_> = (0..30).map(|x| c.pixel(x, 0) == Some(rgba(RED))).collect();
        assert!(top[0] && top[29], "{top:?}");
        assert!(top.iter().any(|&on| !on), "{top:?}");
    }

    #[test]
    fn dotted_border_has_gaps() {
        let c = draw(&[border(BorderStyle::Dotted, 4.0, RED)], 30, 30);
        let painted = (0..30).filter(|&x| c.pixel(x, 2) != Some(WHITE)).count();
        assert!(painted > 5 && painted < 25, "{painted}");
    }

    #[test]
    fn inset_and_outset_shade_opposite_sides() {
        let inset = draw(&[border(BorderStyle::Inset, 3.0, RED)], 30, 30);
        let outset = draw(&[border(BorderStyle::Outset, 3.0, RED)], 30, 30);
        let darker = rgba(dark(RED));
        assert_eq!(inset.pixel(15, 1), Some(darker));
        assert_eq!(inset.pixel(15, 28), Some(rgba(RED)));
        assert_eq!(outset.pixel(15, 1), Some(rgba(RED)));
        assert_eq!(outset.pixel(15, 28), Some(darker));
    }

    #[test]
    fn groove_and_ridge_have_two_tones() {
        let groove = draw(&[border(BorderStyle::Groove, 4.0, RED)], 30, 30);
        let ridge = draw(&[border(BorderStyle::Ridge, 4.0, RED)], 30, 30);
        let darker = rgba(dark(RED));
        assert_eq!(groove.pixel(15, 0), Some(darker));
        assert_eq!(groove.pixel(15, 3), Some(rgba(RED)));
        assert_eq!(ridge.pixel(15, 0), Some(rgba(RED)));
        assert_eq!(ridge.pixel(15, 3), Some(darker));
    }

    #[test]
    fn hidden_and_none_borders_paint_nothing() {
        for style in [BorderStyle::None, BorderStyle::Hidden] {
            let c = draw(&[border(style, 3.0, RED)], 30, 30);
            assert!(c.pixels.chunks(4).all(|p| p == WHITE), "{style:?}");
        }
    }

    #[test]
    fn borders_wider_than_the_box_do_not_panic() {
        let c = draw(&[border(BorderStyle::Solid, 100.0, RED)], 30, 30);
        assert_eq!(c.pixel(15, 15), Some(rgba(RED)));
        for style in [
            BorderStyle::Dashed,
            BorderStyle::Dotted,
            BorderStyle::Double,
        ] {
            draw(&[border(style, 1.0e9, RED)], 30, 30);
        }
    }

    #[test]
    fn decoration_lines_are_crisp() {
        let c = draw(
            &[DisplayItem::Line {
                from: (2.0, 5.0),
                to: (8.0, 5.0),
                width: 1.0,
                color: BLUE,
            }],
            10,
            10,
        );
        let painted: Vec<_> = (0..10)
            .filter(|&y| c.pixel(5, y) == Some(rgba(BLUE)))
            .collect();
        assert_eq!(painted.len(), 1);
        assert_eq!(c.pixel(1, painted[0]), Some(WHITE));
        assert_eq!(c.pixel(8, painted[0]), Some(WHITE));
    }

    #[test]
    fn text_draws_glyphs_in_its_colour() {
        let fonts = FontContext::new();
        let font = fonts.select(&["sans-serif".into()], 400, luma_text::FontStyle::Normal);
        let run = fonts.shape(font, 20.0, "H");
        let c = paint(
            &[DisplayItem::Text {
                origin: (2.0, 20.0),
                run,
                font,
                size: 20.0,
                color: BLUE,
            }],
            &fonts,
            20,
            24,
            0.0,
        );
        // The left stem of the H is fully covered somewhere on the canvas.
        assert!(c.pixels.chunks(4).any(|p| p == rgba(BLUE)));
        // Nothing is drawn below the baseline.
        assert!((21..24).all(|y| (0..20).all(|x| c.pixel(x, y) == Some(WHITE))));
    }

    #[test]
    fn scaling_multiplies_geometry() {
        let items = [DisplayItem::Rect {
            rect: Rect::new(1.0, 2.0, 3.0, 1.0),
            color: RED,
        }];
        let c = paint_scaled(&items, &FontContext::new(), 10, 10, (0.0, 1.0), 2.0);
        // x 1..4 → 2..8; y (2 - 1)..(3 - 1) → 2..4.
        for y in 0..10 {
            for x in 0..10 {
                let inside = (2..8).contains(&x) && (2..4).contains(&y);
                let expected = if inside { rgba(RED) } else { WHITE };
                assert_eq!(c.pixel(x, y), Some(expected), "({x},{y})");
            }
        }
    }

    #[test]
    fn scaled_text_is_rasterised_larger() {
        let fonts = FontContext::new();
        let font = fonts.select(&["sans-serif".into()], 400, luma_text::FontStyle::Normal);
        let items = [DisplayItem::Text {
            origin: (2.0, 20.0),
            run: fonts.shape(font, 16.0, "H"),
            font,
            size: 16.0,
            color: BLUE,
        }];
        let ink_rows = |c: &Canvas| {
            (0..c.height)
                .filter(|&y| (0..c.width).any(|x| c.pixel(x, y) != Some(WHITE)))
                .count()
        };
        let one = paint_scaled(&items, &fonts, 40, 50, (0.0, 0.0), 1.0);
        let two = paint_scaled(&items, &fonts, 80, 100, (0.0, 0.0), 2.0);
        let (a, b) = (ink_rows(&one), ink_rows(&two));
        assert!(
            a > 5 && (2 * a).abs_diff(b) <= 2,
            "{a} rows at 1x, {b} at 2x"
        );
    }

    #[test]
    fn bad_scales_fall_back_to_one() {
        let items = [DisplayItem::Rect {
            rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            color: RED,
        }];
        let fonts = FontContext::new();
        let one = paint(&items, &fonts, 4, 4, 0.0);
        for bad in [0.0, -2.0, f32::NAN, f32::INFINITY] {
            assert_eq!(
                paint_scaled(&items, &fonts, 4, 4, (0.0, 0.0), bad),
                one,
                "{bad}"
            );
        }
        let nan_scroll = paint_scaled(&items, &fonts, 4, 4, (f32::NAN, f32::INFINITY), 1.0);
        assert_eq!(nan_scroll, one);
    }

    fn red_square(rect: Rect) -> DisplayItem {
        DisplayItem::Rect { rect, color: RED }
    }

    #[test]
    fn transformed_groups_are_drawn_through_their_matrix() {
        // Moved right by 4: pixels 4..6 are red, 0..2 untouched.
        let items = [
            DisplayItem::PushTransform {
                bounds: Rect::new(0.0, 0.0, 2.0, 2.0),
                matrix: [1.0, 0.0, 0.0, 1.0, 4.0, 0.0],
            },
            red_square(Rect::new(0.0, 0.0, 2.0, 2.0)),
            DisplayItem::PopTransform,
        ];
        let c = draw(&items, 8, 2);
        assert_eq!(c.pixel(0, 0), Some([255, 255, 255, 255]));
        assert_eq!(c.pixel(4, 1), Some([255, 0, 0, 255]));
        assert_eq!(c.pixel(5, 0), Some([255, 0, 0, 255]));
        // Doubled about the origin: a 2px square covers 4px.
        let items = [
            DisplayItem::PushTransform {
                bounds: Rect::new(0.0, 0.0, 2.0, 2.0),
                matrix: [2.0, 0.0, 0.0, 2.0, 0.0, 0.0],
            },
            red_square(Rect::new(0.0, 0.0, 2.0, 2.0)),
            DisplayItem::PopTransform,
        ];
        let c = draw(&items, 8, 8);
        assert_eq!(c.pixel(3, 3).map(|p| p[1] < 64), Some(true));
        assert_eq!(c.pixel(6, 6), Some([255, 255, 255, 255]));
        // Singular and absurd matrices paint nothing and don't panic.
        for matrix in [
            [0.0; 6],
            [f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0],
            [1e30, 0.0, 0.0, 1e30, 0.0, 0.0],
        ] {
            let items = [
                DisplayItem::PushTransform {
                    bounds: Rect::new(0.0, 0.0, 2.0, 2.0),
                    matrix,
                },
                red_square(Rect::new(0.0, 0.0, 2.0, 2.0)),
                DisplayItem::PopTransform,
            ];
            draw(&items, 4, 4);
        }
    }

    #[test]
    fn filters_change_colors_and_cast_shadows() {
        use luma_style::Shadow;
        let red = Color::rgb(255, 0, 0);
        let run = |filter| {
            let mut p = Pixmap::new(5, 1).unwrap();
            p.data_mut()[4..8].copy_from_slice(&[255, 0, 0, 255]);
            apply_filter(&mut p, &filter, 1.0);
            let px = |x: usize| <[u8; 4]>::try_from(&p.data()[x * 4..x * 4 + 4]).unwrap();
            [px(0), px(1), px(3)]
        };
        let none = [0; 4];
        let invert = [
            [-1.0, 0.0, 0.0, 1.0],
            [0.0, -1.0, 0.0, 1.0],
            [0.0, 0.0, -1.0, 1.0],
        ];
        assert_eq!(run(Filter::Color(invert)), [none, [0, 255, 255, 255], none]);
        assert_eq!(run(Filter::Opacity(0.5))[1], [128, 0, 0, 128]);
        let shadow = Filter::DropShadow(Shadow {
            inset: false,
            x: 2.0,
            y: 0.0,
            blur: 0.0,
            spread: 0.0,
            color: Color::rgba(0, 0, 255, 128),
        });
        let red = [red.r, red.g, red.b, 255];
        assert_eq!(run(shadow), [none, red, [0, 0, 128, 128]]);
    }

    #[test]
    fn opacity_layers_composite_once() {
        let items = [
            DisplayItem::PushLayer {
                bounds: Rect::new(0.0, 0.0, 4.0, 4.0),
                opacity: 0.5,
                filter: Arc::default(),
            },
            red_square(Rect::new(0.0, 0.0, 4.0, 4.0)),
            // Overlapping content inside the layer doesn't double up.
            red_square(Rect::new(0.0, 0.0, 2.0, 2.0)),
            DisplayItem::PopLayer,
        ];
        let c = draw(&items, 4, 4);
        assert_eq!(c.pixel(0, 0), c.pixel(3, 3));
        assert_eq!(c.pixel(0, 0), Some([255, 128, 128, 255]));
    }

    #[test]
    fn rect_clips_nest() {
        let items = [
            DisplayItem::PushClip {
                clip: Clip::Rect(Rect::new(1.0, 1.0, 6.0, 6.0)),
            },
            DisplayItem::PushClip {
                clip: Clip::Rect(Rect::new(3.0, 0.0, 10.0, 10.0)),
            },
            red_square(Rect::new(0.0, 0.0, 8.0, 8.0)),
            DisplayItem::PopClip,
            DisplayItem::PopClip,
        ];
        let c = draw(&items, 8, 8);
        assert_eq!(c.pixel(2, 2), Some(WHITE), "outside the inner clip");
        assert_eq!(c.pixel(3, 1), Some(rgba(RED)));
        assert_eq!(c.pixel(6, 6), Some(rgba(RED)));
        assert_eq!(c.pixel(7, 7), Some(WHITE), "outside the outer clip");
    }

    #[test]
    fn shape_clips_and_empty_clips() {
        let circle = [
            DisplayItem::PushClip {
                clip: Clip::Ellipse {
                    center: (5.0, 5.0),
                    radii: (4.0, 4.0),
                },
            },
            red_square(Rect::new(0.0, 0.0, 10.0, 10.0)),
            DisplayItem::PopClip,
        ];
        let c = draw(&circle, 10, 10);
        assert_eq!(c.pixel(5, 5), Some(rgba(RED)));
        assert_eq!(c.pixel(0, 0), Some(WHITE), "corner outside the circle");
        let empty = [
            DisplayItem::PushClip {
                clip: Clip::Rect(Rect::new(2.0, 2.0, 0.0, 0.0)),
            },
            red_square(Rect::new(0.0, 0.0, 10.0, 10.0)),
            DisplayItem::PopClip,
            DisplayItem::PushClip {
                clip: Clip::Polygon(vec![(0.0, 0.0), (5.0, 5.0), (10.0, 10.0)]),
            },
            red_square(Rect::new(0.0, 0.0, 10.0, 10.0)),
            DisplayItem::PopClip,
        ];
        let c = draw(&empty, 10, 10);
        assert!(c.pixels.chunks(4).all(|p| p == WHITE), "nothing shows");
    }

    #[test]
    fn huge_layers_are_clamped_and_unbalanced_pops_are_ignored() {
        let items = [
            DisplayItem::PopLayer,
            DisplayItem::PushLayer {
                bounds: Rect::new(-1.0e9, -1.0e9, 3.0e9, 3.0e9),
                opacity: f32::NAN,
                filter: Arc::default(),
            },
            red_square(Rect::new(0.0, 0.0, 2.0, 2.0)),
        ];
        // Never popped: still composited at the end.
        let c = draw(&items, 4, 4);
        assert_eq!(c.pixel(0, 0).map(|p| p[3]), Some(255));
    }

    #[test]
    fn layers_work_at_device_scale() {
        let items = [
            DisplayItem::PushClip {
                clip: Clip::Rect(Rect::new(1.0, 1.0, 2.0, 2.0)),
            },
            red_square(Rect::new(0.0, 0.0, 4.0, 4.0)),
            DisplayItem::PopClip,
        ];
        let c = paint_scaled(&items, &FontContext::new(), 8, 8, (0.0, 0.0), 2.0);
        assert_eq!(c.pixel(1, 1), Some(WHITE));
        assert_eq!(c.pixel(2, 2), Some(rgba(RED)));
        assert_eq!(c.pixel(5, 5), Some(rgba(RED)));
        assert_eq!(c.pixel(6, 6), Some(WHITE));
    }

    #[test]
    fn far_away_tiny_tiles_finish_quickly() {
        // Tile indices near -1e9 used to be stepped in f32, which never
        // advanced.
        let items = [DisplayItem::Gradient {
            tile: Rect::new(1.0e9, 1.0e9, 1.0e-30, 1.0e-30),
            repeat: (true, true),
            clip: Rect::new(-1.0e9, -1.0e9, 3.0e9, 3.0e9),
            radii: Radii::default(),
            gradient: Gradient::Linear {
                start: (0.0, 0.0),
                end: (0.0, 1.0),
                stops: vec![(0.0, RED), (1.0, BLUE)],
                repeating: false,
            },
        }];
        let start = std::time::Instant::now();
        let _ = draw(&items, 64, 64);
        assert!(start.elapsed().as_secs() < 5);
    }

    #[test]
    fn fixed_items_ignore_scrolling() {
        let fonts = FontContext::new();
        let red = Color::rgb(255, 0, 0);
        let blue = Color::rgb(0, 0, 255);
        let items = [
            DisplayItem::Rect {
                rect: Rect::new(0.0, 0.0, 4.0, 2.0),
                color: red,
            },
            DisplayItem::PushFixed,
            DisplayItem::Rect {
                rect: Rect::new(0.0, 2.0, 4.0, 2.0),
                color: blue,
            },
            DisplayItem::PopFixed,
            DisplayItem::PopFixed,
        ];
        let canvas = paint(&items, &fonts, 4, 4, 2.0);
        assert_eq!(
            canvas.pixel(0, 2),
            Some([0, 0, 255, 255]),
            "fixed: unscrolled"
        );
        assert_eq!(
            canvas.pixel(0, 0),
            Some([255, 255, 255, 255]),
            "red scrolled away"
        );
    }

    #[test]
    fn horizontal_scrolling_moves_content_left() {
        let items = [DisplayItem::Rect {
            rect: Rect::new(10.0, 0.0, 1.0, 1.0),
            color: RED,
        }];
        let c = paint_scaled(&items, &FontContext::new(), 4, 1, (8.0, 0.0), 1.0);
        assert_eq!(c.pixel(2, 0), Some(rgba(RED)));
        assert_eq!(c.pixel(1, 0), Some(WHITE));
        // Scrolling scales with the device scale factor.
        let c = paint_scaled(&items, &FontContext::new(), 8, 2, (8.0, 0.0), 2.0);
        assert_eq!(c.pixel(4, 0), Some(rgba(RED)));
        assert_eq!(c.pixel(3, 0), Some(WHITE));
    }

    fn image(width: u32, height: u32, pixels: &[[u8; 4]]) -> std::sync::Arc<ImageData> {
        std::sync::Arc::new(ImageData::Raster(Image {
            width,
            height,
            pixels: pixels.concat(),
        }))
    }

    #[test]
    fn svg_images_draw_as_sharp_vectors() {
        let svg = luma_image::decode(
            b"<svg viewBox='0 0 4 4'><rect x='1' y='1' width='2' height='2' fill='blue'/></svg>",
            None,
        )
        .unwrap();
        let items = [DisplayItem::Image {
            rect: Rect::new(2.0, 2.0, 4.0, 4.0),
            image: std::sync::Arc::new(svg),
        }];
        // At scale 3 the rect covers device pixels 9..15 exactly: no blur.
        let c = paint_scaled(&items, &FontContext::new(), 24, 24, (0.0, 0.0), 3.0);
        assert_eq!(c.pixel(9, 9), Some(rgba(BLUE)));
        assert_eq!(c.pixel(14, 14), Some(rgba(BLUE)));
        assert_eq!(c.pixel(8, 12), Some(WHITE));
        assert_eq!(c.pixel(15, 12), Some(WHITE));
    }

    #[test]
    fn unscaled_images_are_copied_exactly() {
        let img = image(2, 1, &[[255, 0, 0, 255], [0, 0, 255, 255]]);
        let c = draw(
            &[DisplayItem::Image {
                rect: Rect::new(1.0, 1.0, 2.0, 1.0),
                image: img,
            }],
            4,
            3,
        );
        assert_eq!(c.pixel(1, 1), Some(rgba(RED)));
        assert_eq!(c.pixel(2, 1), Some(rgba(BLUE)));
        assert_eq!(c.pixel(0, 1), Some(WHITE));
        assert_eq!(c.pixel(3, 1), Some(WHITE));
        assert_eq!(c.pixel(1, 0), Some(WHITE));
    }

    #[test]
    fn images_scale_to_their_rect() {
        let img = image(2, 1, &[[255, 0, 0, 255], [0, 0, 255, 255]]);
        let c = draw(
            &[DisplayItem::Image {
                rect: Rect::new(0.0, 0.0, 8.0, 4.0),
                image: img,
            }],
            10,
            5,
        );
        // Outer columns keep the source colours; the middle blends.
        assert_eq!(c.pixel(0, 2), Some(rgba(RED)));
        assert_eq!(c.pixel(7, 2), Some(rgba(BLUE)));
        let [r, _, b, _] = c.pixel(4, 2).unwrap();
        assert!(r > 0 && b > 0, "bilinear blend in the middle");
        assert_eq!(c.pixel(8, 2), Some(WHITE));
        assert_eq!(c.pixel(3, 4), Some(WHITE));
    }

    #[test]
    fn translucent_images_blend_with_what_is_below() {
        // 50% red, premultiplied.
        let img = image(1, 1, &[[128, 0, 0, 128]]);
        let c = draw(
            &[DisplayItem::Image {
                rect: Rect::new(0.0, 0.0, 1.0, 1.0),
                image: img,
            }],
            1,
            1,
        );
        let [r, g, b, a] = c.pixel(0, 0).unwrap();
        assert_eq!((r, a), (255, 255));
        assert!((126..=128).contains(&g) && g == b, "{g} {b}");
    }

    #[test]
    fn images_follow_scroll_and_scale() {
        let img = image(1, 1, &[[0, 0, 255, 255]]);
        let items = [DisplayItem::Image {
            rect: Rect::new(2.0, 10.0, 1.0, 1.0),
            image: img,
        }];
        let c = paint_scaled(&items, &FontContext::new(), 8, 4, (1.0, 9.0), 2.0);
        // (2 - 1) * 2 = 2, (10 - 9) * 2 = 2, 2x2 device pixels.
        for (x, y) in [(2, 2), (3, 2), (2, 3), (3, 3)] {
            assert_eq!(c.pixel(x, y), Some(rgba(BLUE)), "({x},{y})");
        }
        assert_eq!(c.pixel(1, 2), Some(WHITE));
        assert_eq!(c.pixel(4, 2), Some(WHITE));
    }

    #[test]
    fn offscreen_and_empty_images_are_skipped() {
        let img = image(1, 1, &[[0, 0, 255, 255]]);
        let items = [
            DisplayItem::Image {
                rect: Rect::new(-50.0, 0.0, 10.0, 10.0),
                image: img.clone(),
            },
            DisplayItem::Image {
                rect: Rect::new(0.0, 0.0, 0.0, 10.0),
                image: img.clone(),
            },
            DisplayItem::Image {
                rect: Rect::new(f32::NAN, 0.0, 1.0e30, 1.0),
                image: img,
            },
        ];
        let c = draw(&items, 4, 4);
        assert!(c.pixels.chunks(4).all(|p| p == WHITE));
    }

    #[test]
    fn png_round_trips() {
        let dir = std::env::temp_dir().join(format!("luma-paint-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rt.png");
        let c = draw(
            &[DisplayItem::Rect {
                rect: Rect::new(1.0, 0.0, 1.0, 1.0),
                color: Color::rgba(10, 20, 30, 255),
            }],
            3,
            2,
        );
        c.write_png(&path).unwrap();
        assert_eq!(Canvas::read_png(&path).unwrap(), c);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn absurd_input_does_not_panic() {
        let items = [
            DisplayItem::Rect {
                rect: Rect::new(f32::NAN, f32::INFINITY, f32::MAX, -5.0),
                color: RED,
            },
            DisplayItem::Line {
                from: (f32::NAN, 0.0),
                to: (1.0e30, 3.0),
                width: f32::INFINITY,
                color: RED,
            },
        ];
        paint(&items, &FontContext::new(), 0, u32::MAX, f32::NAN);
    }
}
