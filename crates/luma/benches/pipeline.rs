//! Benchmarks for every pipeline stage.
//!
//! Each stage is measured on its own, with the earlier stages' output
//! prepared once up front:
//!
//! - `generated/*`: HTML parse, CSS parse, style, layout, display list, and
//!   rasterisation of a generated 5 000-row page.
//! - `example/<page>/*`: the same stages on each page in `examples/`.
//! - `image/*`: decoding each file in `examples/images/` and painting
//!   `images.html`.
//! - `svg/*`: rasterising the SVG files in `examples/images/`.
//! - `flex/*`: flex layout of `flex.html` and of a generated tree of nested
//!   flex containers.
//!
//! Run with `cargo bench -p luma`; add a filter to run a subset, e.g.
//! `cargo bench -p luma -- flex/`. Results are recorded in `BENCHMARKS.md`.

use std::fmt::Write as _;
use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use criterion::{Criterion, criterion_group, criterion_main};
use luma_css::Stylesheet;
use luma_dom::Document;
use luma_image::ImageData;
use luma_layout::{ImageMap, LayoutTree};
use luma_paint::DisplayItem;
use luma_style::{StyleMap, Viewport};
use luma_text::FontContext;

const VIEWPORT: Viewport = Viewport {
    width: 1024.0,
    height: 768.0,
};

fn examples_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("examples")
}

/// A page with every stage's output computed once, so each benchmark can
/// start from the stage before the one it measures.
struct Page {
    html: String,
    /// Linked and inline stylesheet sources, in cascade order.
    css: Vec<String>,
    doc: Document,
    /// Linked sheets only; `style_document` finds the `<style>` elements.
    linked: Vec<Stylesheet>,
    styles: StyleMap,
    images: ImageMap,
    tree: LayoutTree,
    list: Vec<DisplayItem>,
}

impl Page {
    /// Prepare `html`, loading linked stylesheets and images relative to
    /// `base` (a file in the directory the page refers to).
    fn new(html: String, base: &Path, fonts: &FontContext) -> Self {
        let doc = luma_html::parse(&html);
        let base_url = luma_loader::url_from_cli_arg(&base.to_string_lossy());

        let mut css = Vec::new();
        let mut linked = Vec::new();
        for id in doc.descendants(doc.root()) {
            let Some(el) = doc.element(id) else { continue };
            let is_sheet = el.name == "link"
                && el.attr("rel").is_some_and(|r| {
                    r.split_ascii_whitespace()
                        .any(|t| t.eq_ignore_ascii_case("stylesheet"))
                });
            if is_sheet
                && let Some(href) = el.attr("href")
                && let Some(url) = luma_loader::resolve(&base_url, href)
                && let Ok(res) = luma_loader::load(&url)
            {
                let text = String::from_utf8_lossy(&res.bytes).into_owned();
                linked.push(luma_css::parse_stylesheet(&text));
                css.push(text);
            }
        }
        let inline: Vec<Stylesheet> = doc
            .descendants(doc.root())
            .filter(|&n| doc.element(n).is_some_and(|e| e.name == "style"))
            .map(|n| {
                let text = doc.text_content(n);
                let sheet = luma_css::parse_stylesheet(&text);
                css.push(text);
                sheet
            })
            .collect();

        let styles = luma_style::style_document(&doc, &linked, VIEWPORT);
        let all_sheets: Vec<Stylesheet> = linked.iter().cloned().chain(inline).collect();
        let images = load_images(&doc, &base_url, &all_sheets, &styles);
        let tree = luma_layout::layout_with_images(&doc, &styles, fonts, &images, VIEWPORT);
        let list = luma_paint::build_display_list(&tree, fonts);
        Self {
            html,
            css,
            doc,
            linked,
            styles,
            images,
            tree,
            list,
        }
    }

    fn from_file(path: &Path, fonts: &FontContext) -> Self {
        let html = fs::read_to_string(path).expect("example page");
        Self::new(html, path, fonts)
    }

    fn generated(html: String, fonts: &FontContext) -> Self {
        Self::new(html, &examples_dir().join("generated.html"), fonts)
    }
}

/// Every `<img src>` and outermost inline `<svg>`, as the binary loads them.
fn load_images(
    doc: &Document,
    base: &luma_loader::Url,
    sheets: &[Stylesheet],
    styles: &StyleMap,
) -> ImageMap {
    let mut images = ImageMap::new();
    for id in doc.descendants(doc.root()) {
        let Some(el) = doc.element(id) else { continue };
        let parent = doc.get(id).parent();
        if el.name == "svg" {
            if parent
                .and_then(|p| doc.element(p))
                .is_some_and(|p| p.name == "svg")
            {
                continue;
            }
            let color = parent
                .and_then(|p| styles.get(p))
                .map_or(luma_style::Color::BLACK, |s| s.color);
            if let Ok(svg) = luma_svg::from_element(doc, id, sheets, color) {
                images.insert(id, Arc::new(ImageData::Vector(Arc::new(svg))));
            }
            continue;
        }
        let decoded = (el.name == "img")
            .then(|| el.attr("src"))
            .flatten()
            .and_then(|src| luma_loader::resolve(base, src))
            .and_then(|url| luma_loader::load(&url).ok())
            .and_then(|r| luma_image::decode(&r.bytes, r.content_type.as_deref()).ok());
        if let Some(image) = decoded {
            images.insert(id, Arc::new(image));
        }
    }
    images
}

/// A long list page: `rows` rows of mixed inline content under a styled
/// header, with selectors of several kinds so matching is exercised.
fn rows_page(rows: usize) -> String {
    let mut html = String::from(
        "<!DOCTYPE html><html><head><style>
        body { margin: 0; font-family: sans-serif; font-size: 14px; line-height: 1.4 }
        header { padding: 16px; background: #2c3e50; color: white }
        .row { padding: 4px 8px; border-bottom: 1px solid #ddd }
        .row:nth-child(2n) { background: #f7f7f7 }
        .row > .id { display: inline-block; width: 60px; color: #888 }
        .row a { color: #2980b9; text-decoration: none }
        .row a:hover { text-decoration: underline }
        .tag { padding: 0 4px; border: 1px solid #ccc; font-size: 12px }
        ul.list li.row p.note { margin: 0; color: #555 }
        #main .row em { font-style: italic }
        </style></head><body>
        <header><h1>Generated page</h1></header><ul id=main class=list>",
    );
    for i in 0..rows {
        let _ = write!(
            html,
            "<li class=row><span class=id>{i}</span><a href='#r{i}'>Item number {i}</a> \
             <span class=tag>tag-{}</span> <em>emphasis</em> and some plain words to wrap\
             <p class=note>A note for row {i} with a <b>bold</b> word.</p></li>",
            i % 7
        );
    }
    html.push_str("</ul></body></html>");
    html
}

/// A tree of nested flex containers alternating between rows and columns,
/// `depth` levels deep with `fanout` children each, text in the leaves.
fn nested_flex_page(depth: usize, fanout: usize) -> String {
    fn node(out: &mut String, level: usize, depth: usize, fanout: usize) {
        if level == depth {
            out.push_str("<div class=leaf>leaf text</div>");
            return;
        }
        let dir = if level.is_multiple_of(2) {
            "row"
        } else {
            "column"
        };
        let _ = write!(out, "<div class='box {dir}'>");
        for _ in 0..fanout {
            node(out, level + 1, depth, fanout);
        }
        out.push_str("</div>");
    }
    let mut html = String::from(
        "<!DOCTYPE html><style>
        body { margin: 0; font-size: 12px }
        .box { display: flex; gap: 2px; padding: 2px; flex: 1 }
        .row { flex-direction: row; align-items: center }
        .column { flex-direction: column; justify-content: space-between }
        .leaf { flex: 1 1 40px; min-width: 0; border: 1px solid }
        </style><body>",
    );
    node(&mut html, 0, depth, fanout);
    html
}

fn bench_stages(c: &mut Criterion, prefix: &str, page: &Page, fonts: &FontContext) {
    c.bench_function(&format!("{prefix}/html_parse"), |b| {
        b.iter(|| luma_html::parse(black_box(&page.html)))
    });
    c.bench_function(&format!("{prefix}/css_parse"), |b| {
        b.iter(|| {
            for css in &page.css {
                black_box(luma_css::parse_stylesheet(black_box(css)));
            }
        })
    });
    c.bench_function(&format!("{prefix}/style"), |b| {
        b.iter(|| luma_style::style_document(black_box(&page.doc), &page.linked, VIEWPORT))
    });
    c.bench_function(&format!("{prefix}/layout"), |b| {
        b.iter(|| {
            luma_layout::layout_with_images(
                black_box(&page.doc),
                &page.styles,
                fonts,
                &page.images,
                VIEWPORT,
            )
        })
    });
    c.bench_function(&format!("{prefix}/display_list"), |b| {
        b.iter(|| luma_paint::build_display_list(black_box(&page.tree), fonts))
    });
    c.bench_function(&format!("{prefix}/raster"), |b| {
        b.iter(|| luma_paint::paint(black_box(&page.list), fonts, 1024, 768, 0.0))
    });
}

fn generated(c: &mut Criterion) {
    let fonts = FontContext::new();
    let page = Page::generated(rows_page(5000), &fonts);
    bench_stages(c, "generated", &page, &fonts);
}

fn examples(c: &mut Criterion) {
    let fonts = FontContext::new();
    let mut paths: Vec<PathBuf> = fs::read_dir(examples_dir())
        .expect("examples directory")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "html"))
        .collect();
    paths.sort();
    for path in paths {
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let page = Page::from_file(&path, &fonts);
        bench_stages(c, &format!("example/{name}"), &page, &fonts);
    }
}

fn images(c: &mut Criterion) {
    let dir = examples_dir().join("images");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("images directory")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x != "svg"))
        .collect();
    files.sort();
    for file in files {
        let bytes = fs::read(&file).unwrap();
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        c.bench_function(&format!("image/decode/{name}"), |b| {
            b.iter(|| luma_image::decode(black_box(&bytes), None).expect("decodes"))
        });
    }
    let fonts = FontContext::new();
    let page = Page::from_file(&examples_dir().join("images.html"), &fonts);
    assert!(!page.images.is_empty(), "images.html loaded no images");
    c.bench_function("image/paint_page", |b| {
        b.iter(|| {
            let list = luma_paint::build_display_list(black_box(&page.tree), &fonts);
            luma_paint::paint(&list, &fonts, 1024, 768, 0.0)
        })
    });
}

fn svg(c: &mut Criterion) {
    let dir = examples_dir().join("images");
    for name in ["logo.svg", "icon.svg"] {
        let bytes = fs::read(dir.join(name)).unwrap();
        c.bench_function(&format!("svg/parse/{name}"), |b| {
            b.iter(|| luma_svg::parse(black_box(&bytes)).expect("parses"))
        });
        let svg = luma_svg::parse(&bytes).unwrap();
        c.bench_function(&format!("svg/rasterise/{name}@512"), |b| {
            b.iter(|| black_box(&svg).render_to_pixmap(512, 512).expect("renders"))
        });
    }
}

fn flex(c: &mut Criterion) {
    let fonts = FontContext::new();
    let example = Page::from_file(&examples_dir().join("flex.html"), &fonts);
    // 4^6 = 4 096 leaves under 1 365 flex containers, 6 levels deep.
    let nested = Page::generated(nested_flex_page(6, 4), &fonts);
    for (name, page) in [("flex.html", &example), ("nested", &nested)] {
        c.bench_function(&format!("flex/layout/{name}"), |b| {
            b.iter(|| {
                luma_layout::layout_with_images(
                    black_box(&page.doc),
                    &page.styles,
                    &fonts,
                    &page.images,
                    VIEWPORT,
                )
            })
        });
    }
}

criterion_group!(benches, generated, examples, images, svg, flex);
criterion_main!(benches);
