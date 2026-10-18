//! Drawing a display list into an RGBA bitmap with tiny-skia.

use std::fs::File;
use std::io::{self, BufReader, BufWriter};
use std::path::Path;

use luma_layout::Rect;
use luma_style::{BorderStyle, Color, Edges};
use luma_text::{FontContext, FontId, ShapedRun};
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Transform};

use crate::display_list::DisplayItem;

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
    let width = width.clamp(1, MAX_DIMENSION);
    let height = height.clamp(1, MAX_DIMENSION);
    let mut pixmap = Pixmap::new(width, height).expect("size is clamped to a valid range");
    pixmap.fill(tiny_skia::Color::WHITE);

    let scroll_y = if scroll_y.is_finite() { scroll_y } else { 0.0 };
    let mut painter = Painter {
        pixmap: &mut pixmap,
        dy: -scroll_y,
    };
    for item in list {
        match item {
            DisplayItem::Rect { rect, color } => painter.rect(*rect, *color),
            DisplayItem::Border {
                rect,
                widths,
                colors,
                styles,
            } => painter.border(*rect, widths, colors, styles),
            DisplayItem::Text {
                origin,
                run,
                font,
                size,
                color,
            } => painter.text(fonts, *origin, run, *font, *size, *color),
            DisplayItem::Line {
                from,
                to,
                width,
                color,
            } => painter.line(*from, *to, *width, *color),
        }
    }

    let pixels = pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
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

struct Painter<'a> {
    pixmap: &'a mut Pixmap,
    dy: f32,
}

impl Painter<'_> {
    /// The rectangle's edges on the canvas, rounded to whole pixels so that
    /// adjacent boxes meet without seams.
    fn snap(&self, r: Rect) -> Edges4 {
        let left = finite(r.x).round();
        let top = finite(r.y + self.dy).round();
        Edges4 {
            left,
            top,
            right: finite(r.x + r.width).round().max(left),
            bottom: finite(r.y + r.height + self.dy).round().max(top),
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
            top: finite(widths.top).max(0.0),
            right: finite(widths.right).max(0.0),
            bottom: finite(widths.bottom).max(0.0),
            left: finite(widths.left).max(0.0),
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

    fn line(&mut self, from: (f32, f32), to: (f32, f32), width: f32, color: Color) {
        let width = finite(width).max(1.0);
        let (x0, y0) = (finite(from.0), finite(from.1 + self.dy));
        let (x1, y1) = (finite(to.0), finite(to.1 + self.dy));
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
        let baseline = finite(origin.1 + self.dy).round();
        let height = self.pixmap.height() as f32;
        // Skip runs that are certainly off the canvas (generously, since
        // glyphs can extend well beyond the font size).
        let reach = finite(size).abs() * 2.0 + 2.0;
        if baseline + reach < 0.0 || baseline - reach > height {
            return;
        }
        let mut pen = finite(origin.0);
        for g in &run.glyphs {
            let x = (pen + g.x_offset).round() as i32;
            let y = (baseline - g.y_offset).round() as i32;
            pen += g.advance;
            let raster = fonts.rasterize(font, size, g.id);
            if raster.width == 0 || raster.height == 0 {
                continue;
            }
            self.blend_mask(
                x.saturating_add(raster.left),
                y.saturating_sub(raster.top),
                raster.width,
                raster.height,
                &raster.coverage,
                color,
            );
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

/// `v / 255`, rounded, for `v` up to `255 * 255`.
fn div255(v: u32) -> u32 {
    (v + 128 + ((v + 128) >> 8)) >> 8
}

#[cfg(test)]
mod tests {
    use super::*;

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
