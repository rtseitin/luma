//! Image decoding for Luma: bytes in, drawable images out.
//!
//! [`decode`] recognises SVG (via [`luma_svg`], kept as vectors) and PNG,
//! JPEG, GIF, WebP, AVIF, BMP, and ICO by their [signatures][sniff]
//! (falling back to the declared MIME type, since servers often send the
//! wrong one). Raster formats are decoded with the [`image`] crate (AVIF
//! with [`imgalifier_avif`]) into an [`Image`] of premultiplied RGBA, ready
//! to be drawn without further conversion.
//!
//! Nothing here knows about the DOM, layout, or loading.
//!
//! [sniff]: https://mimesniff.spec.whatwg.org/#matching-an-image-type-pattern
//!
//! # Simplifications
//!
//! - Other formats (TIFF, JPEG XL, ...) fail with
//!   [`DecodeError::Unsupported`]. SVG supports the subset described in
//!   [`luma_svg`].
//! - Animated GIF and WebP decode to their first frame; animated AVIF to
//!   its primary image. HDR AVIF is tone-mapped to SDR.
//! - Colour profiles (ICC) are ignored: pixels are taken to be sRGB.
//! - JPEG EXIF orientation is ignored, so some camera photos appear
//!   rotated.
//! - Images with more than [`MAX_PIXELS`] pixels are refused, after reading
//!   only their header, to defend against decompression bombs.

use std::fmt;
use std::io::Cursor;
use std::sync::Arc;

use image::{ImageFormat, ImageReader, Limits};
pub use luma_svg::{IntrinsicSize, Svg};

/// A decoded image of either kind.
#[derive(Debug, Clone)]
pub enum ImageData {
    /// Pixels.
    Raster(Image),
    /// Vectors, drawn at whatever size they are needed.
    Vector(Arc<Svg>),
    /// An image chosen from a `srcset` at a pixel density other than 1:
    /// its natural size is the inner image's divided by `density`.
    Dense {
        /// The image.
        image: Arc<ImageData>,
        /// Image pixels per CSS pixel; finite and positive.
        density: f32,
    },
}

/// Raster images compare by pixels; SVGs by identity (the same parsed
/// document), since comparing vector scenes structurally means little.
impl PartialEq for ImageData {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (ImageData::Raster(a), ImageData::Raster(b)) => a == b,
            (ImageData::Vector(a), ImageData::Vector(b)) => Arc::ptr_eq(a, b),
            (
                ImageData::Dense {
                    image: a,
                    density: x,
                },
                ImageData::Dense {
                    image: b,
                    density: y,
                },
            ) => x == y && a == b,
            _ => false,
        }
    }
}

impl ImageData {
    /// The pixels or drawing to paint: through any density wrapper.
    pub fn content(&self) -> &ImageData {
        match self {
            ImageData::Dense { image, .. } => image.content(),
            other => other,
        }
    }

    /// Wrap `image` at `density` (1 or an invalid density: unchanged).
    pub fn with_density(image: Arc<ImageData>, density: f32) -> Arc<ImageData> {
        if density == 1.0 || !density.is_finite() || density <= 0.0 {
            image
        } else {
            Arc::new(ImageData::Dense { image, density })
        }
    }

    /// The natural size. Raster images always know both dimensions; SVGs
    /// may know a size, only a ratio, or nothing.
    pub fn intrinsic(&self) -> IntrinsicSize {
        match self {
            ImageData::Dense { image, density } => {
                let i = image.intrinsic();
                IntrinsicSize {
                    width: i.width.map(|w| w / density),
                    height: i.height.map(|h| h / density),
                    ratio: i.ratio,
                }
            }
            ImageData::Raster(i) => IntrinsicSize {
                width: Some(i.width as f32),
                height: Some(i.height as f32),
                ratio: Some(i.width as f32 / i.height as f32),
            },
            ImageData::Vector(svg) => svg.intrinsic(),
        }
    }
}

/// The most pixels an image may have. Bigger images fail with
/// [`DecodeError::TooLarge`] before their pixels are allocated.
pub const MAX_PIXELS: u64 = 64 * 1024 * 1024;

/// A decoded image.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    /// Width in pixels; never zero.
    pub width: u32,
    /// Height in pixels; never zero.
    pub height: u32,
    /// `width * height * 4` bytes of row-major RGBA, 8 bits per channel,
    /// with colour channels premultiplied by alpha.
    pub pixels: Vec<u8>,
}

impl Image {
    /// The premultiplied RGBA value at `(x, y)`, or `None` outside the image.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = (y as usize * self.width as usize + x as usize) * 4;
        self.pixels.get(i..i + 4)?.try_into().ok()
    }
}

/// Pixels are left out: they would swamp test failure messages and dumps.
impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

/// Why an image could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// Not a format Luma decodes. Holds a description of what it was.
    Unsupported(String),
    /// A supported format, but the data is corrupt or truncated. Holds the
    /// decoder's message.
    Invalid(String),
    /// An SVG that couldn't be used.
    Svg(luma_svg::SvgError),
    /// More than [`MAX_PIXELS`] pixels.
    TooLarge {
        /// Width from the image header.
        width: u32,
        /// Height from the image header.
        height: u32,
    },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::Unsupported(what) => write!(f, "unsupported image format: {what}"),
            DecodeError::Invalid(msg) => write!(f, "invalid image: {msg}"),
            DecodeError::Svg(e) => write!(f, "invalid SVG: {e}"),
            DecodeError::TooLarge { width, height } => {
                write!(f, "image too large: {width}x{height}")
            }
        }
    }
}

impl std::error::Error for DecodeError {}

/// Decode `bytes`, raster or SVG. `content_type` is the MIME type the
/// server declared, if any.
pub fn decode(bytes: &[u8], content_type: Option<&str>) -> Result<ImageData, DecodeError> {
    // A raster signature wins over a wrong `image/svg+xml` declaration.
    if image::guess_format(bytes).is_err() && luma_svg::is_svg(bytes, content_type) {
        return luma_svg::parse(bytes)
            .map(|svg| ImageData::Vector(Arc::new(svg)))
            .map_err(DecodeError::Svg);
    }
    decode_raster(bytes, content_type).map(ImageData::Raster)
}

/// Decode a raster image. `content_type` is only consulted when the bytes
/// don't match a known signature.
pub fn decode_raster(bytes: &[u8], content_type: Option<&str>) -> Result<Image, DecodeError> {
    let format = image::guess_format(bytes)
        .ok()
        .or_else(|| content_type.and_then(ImageFormat::from_mime_type))
        .ok_or_else(|| {
            DecodeError::Unsupported(match content_type {
                Some(t) => t.to_owned(),
                None => "unrecognised data".to_owned(),
            })
        })?;
    if format == ImageFormat::Avif {
        return decode_avif(bytes);
    }
    if !format.reading_enabled() {
        return Err(DecodeError::Unsupported(format!("{format:?}")));
    }

    let invalid = |e: image::ImageError| DecodeError::Invalid(e.to_string());
    let (width, height) = ImageReader::with_format(Cursor::new(bytes), format)
        .into_dimensions()
        .map_err(invalid)?;
    if width == 0 || height == 0 {
        return Err(DecodeError::Invalid(format!("{width}x{height} image")));
    }
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(DecodeError::TooLarge { width, height });
    }

    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    // Room for the decoded image plus a conversion buffer.
    limits.max_alloc = Some(MAX_PIXELS * 4 * 2);
    reader.limits(limits);
    let decoded = match reader.decode() {
        Ok(d) => d,
        // A GIF with no colour table at all (a common 1×1 placeholder) has
        // nothing to show: browsers draw it transparent.
        Err(e) if format == ImageFormat::Gif && e.to_string().contains("color table") => {
            return Ok(Image {
                width,
                height,
                pixels: vec![0; width as usize * height as usize * 4],
            });
        }
        Err(e) => return Err(invalid(e)),
    };
    let mut rgba = decoded.into_rgba8();
    premultiply(&mut rgba);
    Ok(Image {
        width: rgba.width(),
        height: rgba.height(),
        pixels: rgba.into_raw(),
    })
}

fn decode_avif(bytes: &[u8]) -> Result<Image, DecodeError> {
    let invalid = |e: imgalifier_avif::Error| DecodeError::Invalid(e.to_string());
    // The size first, from the container alone.
    let info = imgalifier_avif::avif_info(bytes).map_err(invalid)?;
    let (width, height) = (info.width, info.height);
    if width == 0 || height == 0 {
        return Err(DecodeError::Invalid(format!("{width}x{height} image")));
    }
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(DecodeError::TooLarge { width, height });
    }
    let decoded = imgalifier_avif::decode_avif(bytes).map_err(invalid)?;
    let mut rgba = image::RgbaImage::from_raw(decoded.width, decoded.height, decoded.data)
        .ok_or_else(|| DecodeError::Invalid("AVIF pixel data has the wrong size".to_owned()))?;
    premultiply(&mut rgba);
    Ok(Image {
        width: rgba.width(),
        height: rgba.height(),
        pixels: rgba.into_raw(),
    })
}

fn premultiply(rgba: &mut image::RgbaImage) {
    for px in rgba.pixels_mut() {
        let a = u16::from(px[3]);
        if a == 255 {
            continue;
        }
        for c in &mut px.0[..3] {
            *c = ((u16::from(*c) * a + 127) / 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A structurally complete PNG claiming the given size, with an empty
    /// image data chunk.
    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        let mut chunk = b"IHDR".to_vec();
        chunk.extend_from_slice(&ihdr);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(&chunk);
        out.extend_from_slice(&crc32(&chunk).to_be_bytes());
        for empty in [b"IDAT", b"IEND"] {
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(empty);
            out.extend_from_slice(&crc32(empty).to_be_bytes());
        }
        out
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn oversized_images_are_refused_from_the_header() {
        assert_eq!(
            decode_raster(&png_header(100_000, 100_000), None),
            Err(DecodeError::TooLarge {
                width: 100_000,
                height: 100_000
            })
        );
    }

    #[test]
    fn truncated_data_is_invalid() {
        assert!(matches!(
            decode_raster(&png_header(4, 4), None),
            Err(DecodeError::Invalid(_))
        ));
    }

    #[test]
    fn svg_is_recognised_by_content_or_type() {
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg' width='20' height='10'/>";
        for ct in [None, Some("image/svg+xml"), Some("text/plain")] {
            match decode(svg, ct) {
                Ok(ImageData::Vector(s)) => assert_eq!(s.intrinsic().ratio, Some(2.0)),
                other => panic!("{ct:?}: {other:?}"),
            }
        }
        assert!(matches!(
            decode(b"<svg>", Some("image/svg+xml")),
            Err(DecodeError::Svg(_))
        ));
        // A real raster signature wins over a wrong declared type.
        assert!(matches!(
            decode(&png_header(4, 4), Some("image/svg+xml")),
            Err(DecodeError::Invalid(_))
        ));
    }

    #[test]
    fn unknown_data_is_unsupported() {
        assert_eq!(
            decode_raster(b"hello", None),
            Err(DecodeError::Unsupported("unrecognised data".into()))
        );
        assert_eq!(
            decode_raster(b"", Some("text/html")),
            Err(DecodeError::Unsupported("text/html".into()))
        );
    }

    #[test]
    fn recognised_but_disabled_formats_are_unsupported() {
        // A TIFF signature: image recognises it but the codec is not built.
        assert!(matches!(
            decode_raster(b"II*\0\0\0\0\0\0\0\0\0\0\0", None),
            Err(DecodeError::Unsupported(_))
        ));
    }

    #[test]
    fn premultiplication_rounds() {
        let mut img =
            image::RgbaImage::from_raw(2, 1, vec![255, 128, 0, 128, 10, 20, 30, 0]).unwrap();
        premultiply(&mut img);
        assert_eq!(img.into_raw(), vec![128, 64, 0, 128, 0, 0, 0, 0]);
    }

    #[test]
    fn debug_omits_pixels() {
        let img = Image {
            width: 2,
            height: 1,
            pixels: vec![0; 8],
        };
        assert_eq!(format!("{img:?}"), "Image { width: 2, height: 1, .. }");
    }
}
