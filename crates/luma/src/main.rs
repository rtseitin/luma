//! The Luma browser engine entry point.
//!
//! `luma [path-or-url]` loads a document, its linked stylesheets, and its
//! images, runs the parse, style, layout, and paint stages, and shows the page in
//! a browser window, prints the requested dumps, or writes the rendered page as a
//! PNG (`-o`). Run `luma --help` for the flags.
//!
//! Problems with the document's content never make the run fail: HTML and
//! CSS errors are recovered from, and stylesheets that fail to load are
//! reported on stderr and skipped. Only failing to load the document itself
//! exits with a non-zero status.

mod browser;
mod chrome;
mod cli;
mod compat;
mod dump;
mod error_page;
mod forms;
mod images;
mod navigate;
mod page;
mod scripts;
mod srcset;
mod start_page;
mod stylesheets;
mod window;

use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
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
    if cli.no_script {
        scripts::disable();
    }
    if let Some(dir) = &cli.replay
        && let Err(e) = luma_loader::replay::open(dir)
    {
        eprintln!("luma: error: replay archive {}: {e}", dir.display());
        return ExitCode::FAILURE;
    }
    let dumping = cli.dump_dom || cli.dump_style || cli.dump_text || cli.dump_layout;
    let interactive = io::stdout().is_terminal();
    let windowed = !cli.headless
        && cli.output.is_none()
        && cli.dump_compat.is_none()
        && !dumping
        && interactive;
    let render = match cli.output.as_deref() {
        Some(p) if p == Path::new("-") => Render::Stdout,
        Some(p) => Render::File(p),
        None if !dumping && cli.dump_compat.is_none() && !interactive => Render::Stdout,
        None => Render::None,
    };
    if matches!(render, Render::Stdout) && dumping {
        eprintln!("luma: error: `-o -` cannot be combined with --dump-* flags");
        return ExitCode::from(2);
    }

    if windowed {
        return open_window(&cli);
    }
    let Some(input) = cli.input.as_deref() else {
        eprintln!(
            "luma: error: a document path or URL is required unless opening a window \
             (the window needs a terminal and no -o, --dump-*, or --headless)"
        );
        return ExitCode::from(2);
    };
    let env = luma_style::MediaEnvironment {
        color_scheme: cli.color_scheme,
        ..luma_style::MediaEnvironment::new(cli.viewport)
    };
    let warn = |w: &str| eprintln!("luma: warning: {w}");
    let mut timings = compat::Timings::start();
    let url = luma_loader::url_from_cli_arg(input);
    let resource = match luma_loader::load(&url) {
        Ok(resource) => resource,
        Err(e) => {
            eprintln!("luma: error: {input}: {e}");
            return ExitCode::FAILURE;
        }
    };
    if cli.verbose
        && let Some(charset) = resource.unsupported_charset()
    {
        eprintln!(
            "luma: warning: {} declares charset `{charset}`; decoding as UTF-8 instead",
            resource.url
        );
    }

    timings.done("load");
    let (mut doc, html_errors) = luma_html::parse_with_errors(&resource.text(), scripts::enabled());
    timings.done("html");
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

    scripts::drop_noscript_styles(&mut doc);
    luma_dom::attach_declared_shadow_roots(&mut doc);
    let base = navigate::document_base(&doc, &resource.url);
    let (page_scripts, warnings) = scripts::collect(&doc, &base);
    for warning in warnings {
        warn(&warning);
    }
    if cli.verbose {
        for script in &page_scripts.scripts {
            eprintln!(
                "luma: loaded script {} ({} bytes)",
                script.name,
                script.source.as_ref().map_or(0, String::len)
            );
        }
    }
    // Renders and dumps show the document as its scripts leave it, with
    // the timers due by `--time` run. Scripts can ask how the page looks,
    // so its stylesheets and fonts are loaded first; they are loaded again
    // afterwards (from a cache), with the images, for what the scripts
    // added.
    // How far scripts scrolled elements' contents, to show in the render.
    let mut element_scroll = Vec::new();
    timings.done("load");
    if !page_scripts.is_empty() {
        luma_loader::cache::enable();
        // Images give elements their sizes, which scripts measure too.
        let found = navigate::load_resources(&doc, &resource.url, &env, true);
        timings.done("load");
        let resources = scripts::Resources {
            sheets: navigate::page_sheets(&doc, found.sheets, cli.color_scheme),
            fonts: Arc::new(font_context(&cli, &found.web_fonts)),
            images: found.images,
            color_scheme: cli.color_scheme,
        };
        if let Some(mut runtime) = scripts::start(
            &mut doc,
            &resource.url,
            cli.viewport,
            &page_scripts,
            resources,
        ) {
            scripts::run_timers_until(&mut runtime, &mut doc, cli.time);
            scripts::flush_console(&mut runtime, true);
            element_scroll = runtime.element_scroll_offsets();
        }
        timings.done("script");
    }
    // Images matter only once there is layout; DOM and style dumps skip
    // fetching them.
    let rendering = !matches!(render, Render::None);
    let laying_out = rendering || cli.dump_layout || cli.dump_compat.is_some();
    let found = navigate::load_resources(&doc, &resource.url, &env, laying_out);
    for warning in &found.warnings {
        warn(warning);
    }
    if cli.verbose {
        for loaded in &found.loaded {
            eprintln!("luma: loaded {loaded}");
        }
    }
    let extra = navigate::page_sheets(&doc, found.sheets, cli.color_scheme);
    let (image_map, backgrounds) = (found.images, found.backgrounds);
    let fonts = (cli.dump_text || laying_out).then(|| font_context(&cli, &found.web_fonts));

    timings.done("load");
    // Layout restyles for container queries; later steps use the final
    // styles.
    let (styles, tree): (_, Option<LayoutTree>) = if laying_out {
        let fonts = fonts.as_ref().expect("fonts created for layout");
        let mut timeline = luma_style::Timeline::new();
        timeline.time = cli.time;
        let (styles, mut tree) =
            luma_layout::style_and_layout(&doc, &extra, &env, &mut timeline, fonts, &image_map);
        tree.scroll_elements(&doc, &element_scroll);
        (styles, Some(tree))
    } else {
        let mut timeline = luma_style::Timeline::new();
        timeline.time = cli.time;
        let styles = luma_style::style_document_at(&doc, &extra, &env, &mut timeline);
        (styles, None)
    };

    timings.done("layout");

    let mut out = Vec::new();
    if cli.dump_dom || (!dumping && !rendering && cli.dump_compat.is_none()) {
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
        let canvas = render_page(tree, fonts, &backgrounds, cli.viewport, cli.scroll_y);
        timings.done("paint");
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
    if let Some(path) = &cli.dump_compat {
        let tree = tree.as_ref().expect("layout run for --dump-compat");
        if let Err(e) = std::fs::write(path, compat::dump(&doc, &styles, tree, &timings)) {
            eprintln!("luma: error: writing {}: {e}", path.display());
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

/// The fonts a render or dump uses: the bundled ones, the system's if asked
/// for, and the page's own.
fn font_context(cli: &Cli, web_fonts: &[luma_text::WebFont]) -> FontContext {
    let fonts = if cli.system_fonts {
        FontContext::with_system_fonts()
    } else {
        FontContext::new()
    };
    if web_fonts.is_empty() {
        fonts
    } else {
        fonts.with_web_fonts(web_fonts)
    }
}

/// Show the document (or the start page) in a window until it is closed. A
/// document that doesn't load shows an error page, and fails the run, as
/// does a window that can't be shown.
fn open_window(cli: &Cli) -> ExitCode {
    let url = cli
        .input
        .as_deref()
        .map_or_else(start_page::start_url, luma_loader::url_from_cli_arg);
    let env = luma_style::MediaEnvironment::new(cli.viewport);
    let loaded = navigate::load(&url, &env, cli.verbose);
    let fonts = Arc::new(FontContext::with_system_fonts());
    let page_fonts = if loaded.web_fonts.is_empty() {
        fonts.clone()
    } else {
        Arc::new(fonts.with_web_fonts(&loaded.web_fonts))
    };
    let page = page::Page::scripted(
        loaded.url,
        loaded.doc,
        loaded.sheets,
        loaded.images,
        page_fonts,
        cli.viewport,
        env.color_scheme,
        &loaded.scripts,
        cli.verbose,
    )
    .with_backgrounds(loaded.backgrounds);
    match window::run(page, fonts, cli.viewport, cli.verbose) {
        Ok(()) if loaded.failed => ExitCode::FAILURE,
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("luma: error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Paint the page scrolled `scroll_y` pixels down (clamped to the
/// document), at the viewport size rounded up to whole pixels.
fn render_page(
    tree: &LayoutTree,
    fonts: &FontContext,
    backgrounds: &images::Backgrounds,
    viewport: luma_style::Viewport,
    scroll_y: f32,
) -> luma_paint::Canvas {
    let list = luma_paint::build_display_list_with_images(tree, fonts, &|url| {
        backgrounds.get(url).cloned()
    });
    let width = viewport.width.ceil() as u32;
    let height = viewport.height.ceil() as u32;
    let max = (tree.document_height() - viewport.height).max(0.0);
    luma_paint::paint(&list, fonts, width, height, scroll_y.clamp(0.0, max))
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
