//! The Luma browser engine entry point.
//!
//! `luma <path-or-url>` loads a document, loads its linked stylesheets,
//! runs the parse, style, layout, and paint stages, and prints the
//! requested dumps or writes the rendered page as a PNG (`-o`). Run
//! `luma --help` for the flags.
//!
//! Problems with the document's content never make the run fail: HTML and
//! CSS errors are recovered from, and stylesheets that fail to load are
//! reported on stderr and skipped. Only failing to load the document itself
//! exits with a non-zero status.

mod cli;
mod dump;
mod stylesheets;

use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;

use clap::Parser;
use luma_css::Stylesheet;
use luma_dom::Document;
use luma_layout::LayoutTree;
use luma_text::FontContext;

use crate::cli::Cli;

/// Where the rendered PNG goes, if anywhere.
enum Render<'a> {
    None,
    Stdout,
    File(&'a Path),
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let dumping = cli.dump_dom || cli.dump_style || cli.dump_text || cli.dump_layout;
    let render = match cli.output.as_deref() {
        Some(p) if p == Path::new("-") => Render::Stdout,
        Some(p) => Render::File(p),
        None if !dumping && !io::stdout().is_terminal() => Render::Stdout,
        None => Render::None,
    };
    if matches!(render, Render::Stdout) && dumping {
        eprintln!("luma: error: `-o -` cannot be combined with --dump-* flags");
        return ExitCode::from(2);
    }

    let url = luma_loader::url_from_cli_arg(&cli.input);
    let resource = match luma_loader::load(&url) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("luma: error: {}: {e}", cli.input);
            return ExitCode::FAILURE;
        }
    };

    let (doc, html_errors) = luma_html::parse_with_errors(&resource.text());
    if cli.verbose {
        eprintln!(
            "luma: loaded {} ({} bytes, {} HTML parse errors)",
            resource.url,
            resource.bytes.len(),
            html_errors.len()
        );
        let style_errors = inline_style_error_count(&doc);
        if style_errors > 0 {
            eprintln!("luma: {style_errors} CSS parse errors in <style> elements");
        }
    }

    let (linked, warnings) = stylesheets::load_linked_stylesheets(&doc, &resource.url);
    for warning in warnings {
        eprintln!("luma: warning: {warning}");
    }
    if cli.verbose {
        for sheet in &linked {
            eprintln!(
                "luma: loaded stylesheet {} ({} CSS parse errors)",
                sheet.url, sheet.error_count
            );
        }
    }
    let extra: Vec<Stylesheet> = linked.into_iter().map(|s| s.sheet).collect();
    let styles = luma_style::style_document(&doc, &extra, cli.viewport);

    let rendering = !matches!(render, Render::None);
    let fonts = (cli.dump_text || cli.dump_layout || rendering).then(|| {
        if cli.system_fonts {
            FontContext::with_system_fonts()
        } else {
            FontContext::new()
        }
    });

    let tree: Option<LayoutTree> = (cli.dump_layout || rendering).then(|| {
        let fonts = fonts.as_ref().expect("fonts created for layout");
        luma_layout::layout(&doc, &styles, fonts, cli.viewport)
    });

    let mut out = Vec::new();
    if cli.dump_dom || (!dumping && !rendering) {
        out.extend_from_slice(doc.dump().as_bytes());
    }
    if cli.dump_style {
        out.extend_from_slice(dump::style_dump(&doc, &styles).as_bytes());
    }
    if cli.dump_layout {
        let tree = tree.as_ref().expect("layout run for --dump-layout");
        out.extend_from_slice(tree.dump(Some(&doc)).as_bytes());
    }
    if cli.dump_text {
        let fonts = fonts.as_ref().expect("fonts created for --dump-text");
        out.extend_from_slice(dump::text_dump(&doc, &styles, fonts).as_bytes());
    }
    if rendering {
        let fonts = fonts.as_ref().expect("fonts created for rendering");
        let tree = tree.as_ref().expect("layout run for rendering");
        let canvas = render_page(tree, fonts, cli.viewport);
        let written = match render {
            Render::File(path) => canvas
                .write_png(path)
                .map_err(|e| (path.display().to_string(), e)),
            _ => canvas
                .encode_png()
                .map(|png| out.extend_from_slice(&png))
                .map_err(|e| ("standard output".to_owned(), e)),
        };
        if let Err((target, e)) = written {
            eprintln!("luma: error: writing {target}: {e}");
            return ExitCode::FAILURE;
        }
    }
    match io::stdout().lock().write_all(&out) {
        Ok(()) => ExitCode::SUCCESS,
        // `luma page.html | head` closing the pipe early is not a failure.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("luma: error: writing output: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Paint the top of the page, at the viewport size rounded up to whole
/// pixels.
fn render_page(
    tree: &LayoutTree,
    fonts: &FontContext,
    viewport: luma_style::Viewport,
) -> luma_paint::Canvas {
    let list = luma_paint::build_display_list(tree, fonts);
    let width = viewport.width.ceil() as u32;
    let height = viewport.height.ceil() as u32;
    luma_paint::paint(&list, fonts, width, height, 0.0)
}

/// CSS errors in the document's `<style>` elements. `luma-style` parses
/// these itself and discards the errors, so this re-parses them.
fn inline_style_error_count(doc: &Document) -> usize {
    doc.descendants(doc.root())
        .filter(|&id| doc.element(id).is_some_and(|e| e.name == "style"))
        .map(|id| {
            luma_css::parse_stylesheet_with_errors(&doc.text_content(id))
                .1
                .len()
        })
        .sum()
}
