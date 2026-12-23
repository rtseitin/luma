//! Glyph rasterisation: outlines to anti-aliased coverage masks.

use tiny_skia::{FillRule, Mask, PathBuilder, Transform};

use crate::context::{CACHE_LIMIT, FontContext, FontId, lock, sanitize_size, scale};

/// Glyph images larger than this many pixels are not rendered.
const MAX_PIXELS: u64 = 16 * 1024 * 1024;

/// A rendered glyph: an 8-bit coverage mask and where to put it.
///
/// To draw the glyph with its origin (pen position on the baseline) at
/// `(x, y)` in a y-down canvas, put the mask's top-left pixel at
/// `(x + left, y - top)`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RasterGlyph {
    /// Mask width in pixels. Zero for glyphs with no outline, like spaces.
    pub width: u32,
    /// Mask height in pixels.
    pub height: u32,
    /// Offset of the mask's left edge from the glyph origin, rightwards.
    pub left: i32,
    /// Offset of the mask's top edge above the baseline, upwards.
    pub top: i32,
    /// Row-major coverage, `width * height` bytes; 0 is empty, 255 fully
    /// covered.
    pub coverage: Vec<u8>,
    /// For color bitmap glyphs (emoji): row-major premultiplied RGBA,
    /// `width * height * 4` bytes, drawn as is instead of filling the
    /// coverage with the text color. `coverage` is then its alpha.
    pub color: Option<Vec<u8>>,
}

impl FontContext {
    /// Render glyph `glyph` of `font` at `size_px`. Results are cached.
    ///
    /// Glyphs without an outline use the font's color bitmap for them
    /// (emoji), if it has one; otherwise (spaces, invalid ids) the mask is
    /// empty.
    pub fn rasterize(&self, font: FontId, size_px: f32, glyph: u16) -> RasterGlyph {
        let size = sanitize_size(size_px);
        let key = (font, size.to_bits(), glyph);
        if let Some(r) = lock(&self.raster_cache).get(&key) {
            return r.clone();
        }

        let raster = self
            .with_face_at(font, size, |face| rasterize_with(&face, size, glyph))
            .unwrap_or_default();

        let mut cache = lock(&self.raster_cache);
        if cache.len() >= CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(key, raster.clone());
        raster
    }
}

impl FontContext {
    /// The outline of glyph `glyph` of `font` at `size_px`, in pixels,
    /// y down, with the pen at the origin on the baseline. `None` for
    /// glyphs without an outline.
    pub fn glyph_path(&self, font: FontId, size_px: f32, glyph: u16) -> Option<tiny_skia::Path> {
        let size = sanitize_size(size_px);
        if size == 0.0 {
            return None;
        }
        self.with_face_at(font, size, |face| {
            let mut outline = Outline {
                path: PathBuilder::new(),
                scale: scale(&face, size),
            };
            face.outline_glyph(ttf_parser::GlyphId(glyph), &mut outline)?;
            outline.path.finish()
        })
    }
}

fn rasterize_with(face: &ttf_parser::Face<'_>, size: f32, glyph: u16) -> Option<RasterGlyph> {
    if size == 0.0 {
        return None;
    }
    // Color fonts (emoji) may also carry placeholder outlines: their
    // bitmaps come first.
    let tables = face.tables();
    if (tables.sbix.is_some() || tables.cbdt.is_some())
        && let Some(bitmap) = bitmap_glyph(face, size, glyph)
    {
        return Some(bitmap);
    }
    let mut outline = Outline {
        path: PathBuilder::new(),
        scale: scale(face, size),
    };
    let path = face
        .outline_glyph(ttf_parser::GlyphId(glyph), &mut outline)
        .and_then(|_| outline.path.finish());
    let Some(path) = path else {
        return bitmap_glyph(face, size, glyph);
    };

    let bounds = path.bounds();
    let left = bounds.left().floor();
    let top = bounds.top().floor();
    let width = (bounds.right().ceil() - left) as u32;
    let height = (bounds.bottom().ceil() - top) as u32;
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return None;
    }
    let mut mask = Mask::new(width, height)?;
    mask.fill_path(
        &path,
        FillRule::Winding,
        true,
        Transform::from_translate(-left, -top),
    );
    Some(RasterGlyph {
        width,
        height,
        left: left as i32,
        top: -top as i32,
        coverage: mask.data().to_vec(),
        color: None,
    })
}

/// A color bitmap glyph (`sbix` or `CBDT` PNG strike), scaled from the
/// nearest strike to `size`.
fn bitmap_glyph(face: &ttf_parser::Face<'_>, size: f32, glyph: u16) -> Option<RasterGlyph> {
    let ppem = size.ceil().clamp(1.0, f32::from(u16::MAX)) as u16;
    let image = face.glyph_raster_image(ttf_parser::GlyphId(glyph), ppem)?;
    if image.format != ttf_parser::RasterImageFormat::PNG || image.pixels_per_em == 0 {
        return None;
    }
    let (w, h, rgba) = decode_png(image.data)?;
    let mut src =
        tiny_skia::Pixmap::from_vec(premultiply(rgba), tiny_skia::IntSize::from_wh(w, h)?)?;
    let s = size / f32::from(image.pixels_per_em);
    let width = (w as f32 * s).round().max(1.0) as u32;
    let height = (h as f32 * s).round().max(1.0) as u32;
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return None;
    }
    let mut out = tiny_skia::Pixmap::new(width, height)?;
    out.draw_pixmap(
        0,
        0,
        src.as_mut().as_ref(),
        &tiny_skia::PixmapPaint {
            quality: tiny_skia::FilterQuality::Bilinear,
            ..Default::default()
        },
        Transform::from_scale(width as f32 / w as f32, height as f32 / h as f32),
        None,
    );
    let color = out.take();
    Some(RasterGlyph {
        width,
        height,
        left: (f32::from(image.x) * s).round() as i32,
        // The image's bottom-left corner is at (x, y), y up.
        top: ((f32::from(image.y) + h as f32) * s).round() as i32,
        coverage: color.chunks_exact(4).map(|p| p[3]).collect(),
        color: Some(color),
    })
}

/// Decode a PNG to straight RGBA8.
fn decode_png(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(data);
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().ok()?;
    let (w, h) = (reader.info().width, reader.info().height);
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        return None;
    }
    let mut buf = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut buf).ok()?;
    let buf = &buf[..frame.buffer_size()];
    let rgba = match frame.color_type {
        png::ColorType::Rgba => buf.to_vec(),
        png::ColorType::GrayscaleAlpha => buf
            .chunks_exact(2)
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        _ => return None,
    };
    Some((w, h, rgba))
}

fn premultiply(mut rgba: Vec<u8>) -> Vec<u8> {
    for p in rgba.chunks_exact_mut(4) {
        let a = u16::from(p[3]);
        for c in &mut p[..3] {
            *c = ((u16::from(*c) * a + 127) / 255) as u8;
        }
    }
    rgba
}

/// Converts font-unit, y-up outlines to pixel, y-down paths.
struct Outline {
    path: PathBuilder,
    scale: f32,
}

impl ttf_parser::OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.path.move_to(x * self.scale, -y * self.scale);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to(x * self.scale, -y * self.scale);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let s = self.scale;
        self.path.quad_to(x1 * s, -y1 * s, x * s, -y * s);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let s = self.scale;
        self.path
            .cubic_to(x1 * s, -y1 * s, x2 * s, -y2 * s, x * s, -y * s);
    }

    fn close(&mut self) {
        self.path.close();
    }
}

#[cfg(test)]
mod tests {
    use crate::{FontContext, FontId, FontStyle};

    #[test]
    fn color_bitmaps_decode_to_premultiplied_rgba() {
        // A 2×1 PNG: opaque red, then half-transparent white.
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, 2, 1);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[255, 0, 0, 255, 255, 255, 255, 128])
                .unwrap();
        }
        let (w, h, rgba) = super::decode_png(&png).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(
            super::premultiply(rgba),
            [255, 0, 0, 255, 128, 128, 128, 128]
        );
        assert!(super::decode_png(b"not a png").is_none());
    }

    fn glyph_for(fonts: &FontContext, font: FontId, text: &str) -> u16 {
        fonts.shape(font, 32.0, text).glyphs[0].id
    }

    fn sans(fonts: &FontContext) -> FontId {
        fonts.select(&["sans-serif".to_owned()], 400, FontStyle::Normal)
    }

    #[test]
    fn capital_h_at_32px() {
        let fonts = FontContext::new();
        let f = sans(&fonts);
        let g = fonts.rasterize(f, 32.0, glyph_for(&fonts, f, "H"));
        assert!((20..=40).contains(&g.height), "{}x{}", g.width, g.height);
        assert!((10..=40).contains(&g.width), "{}x{}", g.width, g.height);
        assert_eq!(g.coverage.len(), (g.width * g.height) as usize);
        assert!(g.coverage.contains(&255), "solid stems");
        assert!(g.coverage.contains(&0), "gap between stems");
        // Sits on the baseline, starting just right of the origin.
        assert!((20..=26).contains(&g.top), "top {}", g.top);
        assert!((0..=5).contains(&g.left), "left {}", g.left);
    }

    #[test]
    fn descender_extends_below_baseline() {
        let fonts = FontContext::new();
        let f = sans(&fonts);
        let g = fonts.rasterize(f, 32.0, glyph_for(&fonts, f, "g"));
        assert!(g.height as i32 > g.top, "top {} height {}", g.top, g.height);
    }

    #[test]
    fn space_and_bad_glyphs_are_empty() {
        let fonts = FontContext::new();
        let f = sans(&fonts);
        let space = fonts.rasterize(f, 32.0, glyph_for(&fonts, f, " "));
        assert_eq!((space.width, space.height), (0, 0));
        assert!(space.coverage.is_empty());
        assert_eq!(fonts.rasterize(f, 32.0, u16::MAX), Default::default());
        assert_eq!(fonts.rasterize(f, 0.0, 43), Default::default());
        assert_eq!(fonts.rasterize(f, f32::NAN, 43), Default::default());
    }

    #[test]
    fn huge_sizes_do_not_allocate_unbounded_masks() {
        let fonts = FontContext::new();
        let f = sans(&fonts);
        let g = fonts.rasterize(f, 1e30, glyph_for(&fonts, f, "H"));
        assert!(u64::from(g.width) * u64::from(g.height) <= super::MAX_PIXELS);
    }

    #[test]
    fn rasterising_is_cached_and_identical() {
        let fonts = FontContext::new();
        let f = sans(&fonts);
        let id = glyph_for(&fonts, f, "a");
        assert_eq!(fonts.rasterize(f, 18.0, id), fonts.rasterize(f, 18.0, id));
    }
}
