//! Rendering snapshot tests.
//!
//! Each `tests/fixtures/*.html` is laid out and painted at a fixed 400×300
//! viewport with the bundled fonts, and compared to the sibling `*.png`.
//! Two images match when at least 99.9% of pixels differ by at most 2 in
//! every channel. `<img src>` is resolved against the fixture's own
//! `file://` URL, so fixtures can use the images in `tests/fixtures/images`.
//! Inline `<svg>` elements are built the way the `luma` binary builds them.
//! A fixture named `*@2x.html` is painted at device scale 2 (an 800×600
//! canvas), to check HiDPI rendering.
//!
//! On a mismatch the actual image and a diff (differing pixels in red over
//! a faded copy of the expected image) are written to `target/snapshots/`.
//!
//! `UPDATE_SNAPSHOTS=1 cargo test -p luma-paint --test snapshots` rewrites
//! the expected images.

use std::fs;
use std::path::{Path, PathBuf};

use luma_paint::Canvas;
use luma_style::{Viewport, style_document};
use luma_text::FontContext;

const WIDTH: u32 = 400;
const HEIGHT: u32 = 300;
const CHANNEL_TOLERANCE: u8 = 2;
const MIN_MATCHING: f64 = 0.999;

/// Load and decode every `<img src>` in `doc` relative to `base`, and build
/// every outermost inline `<svg>`; images that fail are left out.
fn load_images(
    doc: &luma_dom::Document,
    base: &luma_loader::Url,
    styles: &luma_style::StyleMap,
) -> luma_layout::ImageMap {
    let mut images = luma_layout::ImageMap::new();
    let sheets: Vec<_> = doc
        .descendants(doc.root())
        .filter(|&n| doc.element(n).is_some_and(|e| e.name == "style"))
        .map(|n| luma_css::parse_stylesheet(&doc.text_content(n)))
        .collect();
    for id in doc.descendants(doc.root()) {
        let parent = doc.get(id).parent();
        let outer_svg = doc.element(id).is_some_and(|e| e.name == "svg")
            && parent
                .and_then(|p| doc.element(p))
                .is_none_or(|p| p.name != "svg");
        if outer_svg {
            let color = parent
                .and_then(|p| styles.get(p))
                .map_or(luma_style::Color::BLACK, |s| s.color);
            if let Ok(svg) = luma_svg::from_element(doc, id, &sheets, color) {
                images.insert(
                    id,
                    std::sync::Arc::new(luma_image::ImageData::Vector(std::sync::Arc::new(svg))),
                );
            }
            continue;
        }
        let Some(src) = doc
            .element(id)
            .filter(|e| e.name == "img")
            .and_then(|e| e.attr("src"))
        else {
            continue;
        };
        let decoded = luma_loader::resolve(base, src)
            .and_then(|url| luma_loader::load(&url).ok())
            .and_then(|r| luma_image::decode(&r.bytes, r.content_type.as_deref()).ok());
        if let Some(image) = decoded {
            images.insert(id, std::sync::Arc::new(image));
        }
    }
    images
}

/// Decode every `background-image: url()` in the styles, keyed by the URL
/// as written and resolved against `base`.
fn load_backgrounds(
    doc: &luma_dom::Document,
    base: &luma_loader::Url,
    styles: &luma_style::StyleMap,
) -> std::collections::HashMap<String, std::sync::Arc<luma_image::ImageData>> {
    let mut out = std::collections::HashMap::new();
    for id in doc.descendants(doc.root()) {
        let Some(style) = styles.get(id) else {
            continue;
        };
        for image in style.background_image.iter() {
            if let luma_style::BackgroundImage::Url(url) = image
                && !out.contains_key(url)
                && let Some(decoded) = luma_loader::resolve(base, url)
                    .and_then(|u| luma_loader::load(&u).ok())
                    .and_then(|r| luma_image::decode(&r.bytes, r.content_type.as_deref()).ok())
            {
                out.insert(url.clone(), std::sync::Arc::new(decoded));
            }
        }
    }
    out
}

fn render(html_path: &Path, fonts: &FontContext) -> Canvas {
    let viewport = Viewport {
        width: WIDTH as f32,
        height: HEIGHT as f32,
    };
    let html = fs::read_to_string(html_path).unwrap();
    let doc = luma_html::parse(&html);
    let base = luma_loader::url_from_cli_arg(&html_path.to_string_lossy());
    let styles = style_document(&doc, &[], viewport);
    let images = load_images(&doc, &base, &styles);
    let (styles, tree) = luma_layout::style_and_layout(
        &doc,
        &[],
        &luma_style::MediaEnvironment::new(viewport),
        &mut luma_style::Timeline::new(),
        fonts,
        &images,
    );
    let backgrounds = load_backgrounds(&doc, &base, &styles);
    let list = luma_paint::build_display_list_with_images(&tree, fonts, &|url| {
        backgrounds.get(url).cloned()
    });
    let scale = if html_path.to_string_lossy().ends_with("@2x.html") {
        2
    } else {
        1
    };
    luma_paint::paint_scaled(
        &list,
        fonts,
        WIDTH * scale,
        HEIGHT * scale,
        (0.0, 0.0),
        scale as f32,
    )
}

fn pixel_matches(a: &[u8], b: &[u8]) -> bool {
    a.iter()
        .zip(b)
        .all(|(x, y)| x.abs_diff(*y) <= CHANNEL_TOLERANCE)
}

/// Fraction of matching pixels, or `None` if the sizes differ.
fn similarity(actual: &Canvas, expected: &Canvas) -> Option<f64> {
    if (actual.width, actual.height) != (expected.width, expected.height) {
        return None;
    }
    let total = actual.pixels.len() / 4;
    let same = actual
        .pixels
        .chunks(4)
        .zip(expected.pixels.chunks(4))
        .filter(|(a, e)| pixel_matches(a, e))
        .count();
    Some(same as f64 / total.max(1) as f64)
}

fn diff_image(actual: &Canvas, expected: &Canvas) -> Canvas {
    let pixels = actual
        .pixels
        .chunks(4)
        .zip(expected.pixels.chunks(4))
        .flat_map(|(a, e)| {
            if pixel_matches(a, e) {
                let faded = |v: u8| 255 - (255 - v) / 4;
                [faded(e[0]), faded(e[1]), faded(e[2]), 255]
            } else {
                [255, 0, 0, 255]
            }
        })
        .collect();
    Canvas {
        width: actual.width,
        height: actual.height,
        pixels,
    }
}

fn output_dir() -> PathBuf {
    // CARGO_TARGET_TMPDIR is `target/tmp`; put snapshots beside it.
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    tmp.parent().unwrap_or(tmp).join("snapshots")
}

#[test]
fn rendering_snapshots() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let update = std::env::var_os("UPDATE_SNAPSHOTS").is_some();
    let fonts = FontContext::new();
    let mut paths: Vec<_> = fs::read_dir(&dir)
        .expect("fixtures directory")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "html"))
        .collect();
    paths.sort();

    let mut failures = Vec::new();
    for html_path in &paths {
        let name = html_path
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let actual = render(html_path, &fonts);

        let png_path = html_path.with_extension("png");
        if update {
            actual.write_png(&png_path).unwrap();
            continue;
        }
        let expected = Canvas::read_png(&png_path).unwrap_or_else(|e| {
            panic!(
                "{}: {e} — run UPDATE_SNAPSHOTS=1 cargo test -p luma-paint --test snapshots",
                png_path.display()
            )
        });
        let score = similarity(&actual, &expected);
        if score.is_some_and(|s| s >= MIN_MATCHING) {
            continue;
        }
        let out = output_dir();
        fs::create_dir_all(&out).unwrap();
        let actual_path = out.join(format!("{name}.actual.png"));
        actual.write_png(&actual_path).unwrap();
        let detail = match score {
            Some(s) => {
                let diff_path = out.join(format!("{name}.diff.png"));
                diff_image(&actual, &expected)
                    .write_png(&diff_path)
                    .unwrap();
                format!(
                    "{:.3}% of pixels match; diff at {}",
                    s * 100.0,
                    diff_path.display()
                )
            }
            None => format!(
                "size {}x{} differs from expected {}x{}",
                actual.width, actual.height, expected.width, expected.height
            ),
        };
        failures.push(format!(
            "{name}: {detail}; actual at {}",
            actual_path.display()
        ));
    }

    assert!(!paths.is_empty(), "no fixtures in {}", dir.display());
    assert!(
        failures.is_empty(),
        "{} of {} snapshots differ:\n{}",
        failures.len(),
        paths.len(),
        failures.join("\n")
    );
}
