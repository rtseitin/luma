//! Rendering snapshot tests.
//!
//! Each `tests/fixtures/*.html` is laid out and painted at a fixed 400×300
//! viewport with the bundled fonts, and compared to the sibling `*.png`.
//! Two images match when at least 99.9% of pixels differ by at most 2 in
//! every channel.
//!
//! On a mismatch the actual image and a diff (differing pixels in red over
//! a faded copy of the expected image) are written to `target/snapshots/`.
//!
//! `UPDATE_SNAPSHOTS=1 cargo test -p luma-paint --test snapshots` rewrites
//! the expected images.

use std::fs;
use std::path::{Path, PathBuf};

use luma_paint::{Canvas, build_display_list, paint};
use luma_style::{Viewport, style_document};
use luma_text::FontContext;

const WIDTH: u32 = 400;
const HEIGHT: u32 = 300;
const CHANNEL_TOLERANCE: u8 = 2;
const MIN_MATCHING: f64 = 0.999;

fn render(html: &str, fonts: &FontContext) -> Canvas {
    let viewport = Viewport {
        width: WIDTH as f32,
        height: HEIGHT as f32,
    };
    let doc = luma_html::parse(html);
    let styles = style_document(&doc, &[], viewport);
    let tree = luma_layout::layout(&doc, &styles, fonts, viewport);
    let list = build_display_list(&tree, fonts);
    paint(&list, fonts, WIDTH, HEIGHT, 0.0)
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
        let html = fs::read_to_string(html_path).unwrap();
        let actual = render(&html, &fonts);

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
