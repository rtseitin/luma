//! Comparison with reference images from the resvg test suite.
//!
//! See `tests/reference/README.md` for where the files come from and why
//! the tolerance is what it is.

use std::fs;
use std::path::{Path, PathBuf};

/// Per-channel difference (premultiplied, 0–255) a pixel may have and still
/// match.
const CHANNEL_TOLERANCE: u8 = 24;
/// Share of pixels that must match.
const MIN_MATCHING: f64 = 0.99;

/// Decode a PNG of any colour type to premultiplied RGBA8.
fn read_png(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = fs::File::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf
            .chunks(3)
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => buf
            .chunks(2)
            .flat_map(|c| [c[0], c[0], c[0], c[1]])
            .collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => unreachable!("EXPAND converts palettes"),
    };
    let premultiplied = rgba
        .chunks(4)
        .flat_map(|c| {
            let a = u16::from(c[3]);
            let m = |v: u8| ((u16::from(v) * a + 127) / 255) as u8;
            [m(c[0]), m(c[1]), m(c[2]), c[3]]
        })
        .collect();
    (info.width, info.height, premultiplied)
}

fn svg_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            svg_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "svg") {
            out.push(path);
        }
    }
}

#[test]
fn matches_resvg_reference_images() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/reference");
    let mut files = Vec::new();
    svg_files(&dir, &mut files);
    files.sort();
    assert!(files.len() >= 60, "only {} reference files", files.len());

    let mut failures = Vec::new();
    for svg in &files {
        let name = svg.strip_prefix(&dir).unwrap().display().to_string();
        let (w, h, expected) = read_png(&svg.with_extension("png"));
        let bytes = fs::read(svg).unwrap();
        let rendered = match luma_svg::parse(&bytes) {
            Ok(s) => s.render_to_pixmap(w, h).expect("pixmap"),
            Err(e) => {
                failures.push(format!("{name}: {e}"));
                continue;
            }
        };
        let matching = rendered
            .data()
            .chunks(4)
            .zip(expected.chunks(4))
            .filter(|(a, b)| {
                a.iter()
                    .zip(b.iter())
                    .all(|(x, y)| x.abs_diff(*y) <= CHANNEL_TOLERANCE)
            })
            .count();
        let share = matching as f64 / f64::from(w * h);
        if share < MIN_MATCHING {
            failures.push(format!("{name}: {:.2}% of pixels match", share * 100.0));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} reference images differ:\n{}",
        failures.len(),
        files.len(),
        failures.join("\n")
    );
}
