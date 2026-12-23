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

    let Some(input) = cli.input.as_deref() else {
        if !windowed {
            eprintln!(
                "luma: error: a document path or URL is required unless opening a window \
                 (the window needs a terminal and no -o, --dump-*, or --headless)"
            );
            return ExitCode::from(2);
        }
        let fonts = Arc::new(FontContext::with_system_fonts());
        let start = navigate::load(&start_page::start_url(), cli.verbose);
        let page = page::Page::new(
            start.url,
            start.doc,
            start.sheets,
            start.images,
            fonts.clone(),
            cli.viewport,
        )
        .with_backgrounds(start.backgrounds);
        return run_window(page, fonts, &cli, false);
    };

    // Problems with a page's own resources (a missing stylesheet, an image
    // that doesn't decode) are reported for renders and dumps; in the
    // window they are the page's business, like a browser's console, and
    // only shown with --verbose.
    let quiet = windowed && !cli.verbose;
    let warn = |w: &str| {
        if !quiet {
            eprintln!("luma: warning: {w}");
        }
    };
    let mut timings = compat::Timings::start();
    let url = luma_loader::url_from_cli_arg(input);
    // In the window, a failed load shows an error page instead of exiting.
    let (resource, load_failed) = match luma_loader::load(&url) {
        Ok(r) => (r, false),
        Err(e) => {
            eprintln!("luma: error: {input}: {e}");
            if !windowed {
                return ExitCode::FAILURE;
            }
            (error_page::error_page(&url, &e), true)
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
    // added. (The window runs scripts when it makes the page.)
    // How far scripts scrolled elements' contents, to show in the render.
    let mut element_scroll = Vec::new();
    timings.done("load");
    if !windowed && !page_scripts.is_empty() {
        luma_loader::cache::enable();
        let (linked, _) = stylesheets::load_linked_stylesheets(&doc, &base);
        let mut sheets: Vec<Stylesheet> = linked.into_iter().map(|s| s.sheet).collect();
        sheets.extend(stylesheets::style_element_imports(&doc, &base).0);
        let web_fonts = {
            let mut all = sheets.clone();
            all.extend(images::document_sheets(&doc));
            let page_text = doc.text_content(doc.root());
            stylesheets::load_web_fonts(&all, &base, &page_text, &mut Vec::new())
        };
        let fonts = if cli.system_fonts {
            FontContext::with_system_fonts()
        } else {
            FontContext::new()
        };
        sheets.insert(0, page::scheme_defaults(&doc, cli.color_scheme));
        sheets.extend(scripts::noscript_sheet());
        // Images give elements their sizes, which scripts measure too.
        let images = {
            let mut all = sheets.clone();
            all.extend(images::document_sheets(&doc));
            let mut env = luma_style::MediaEnvironment::new(cli.viewport);
            env.color_scheme = cli.color_scheme;
            let styles = luma_style::style_document_in(&doc, &sheets, &env);
            let image_env = srcset::ImageEnv {
                viewport_width: cli.viewport.width,
                scale: 1.0,
            };
            images::load_images(&doc, &base, &all, &styles, image_env, &env).images
        };
        timings.done("load");
        let resources = scripts::Resources {
            sheets,
            fonts: Arc::new(fonts.with_web_fonts(&web_fonts)),
            images,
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
    let base = navigate::document_base(&doc, &resource.url);
    let (linked, warnings) = stylesheets::load_linked_stylesheets(&doc, &base);
    for warning in warnings {
        warn(&warning);
    }
    if cli.verbose {
        for sheet in &linked {
            eprintln!(
                "luma: loaded stylesheet {} ({} CSS parse errors)",
                sheet.url, sheet.error_count
            );
        }
    }
    let mut extra: Vec<Stylesheet> = linked.into_iter().map(|s| s.sheet).collect();
    let (imports, warnings) = stylesheets::style_element_imports(&doc, &base);
    extra.extend(imports);
    let mut font_warnings = warnings;
    let web_fonts = {
        let mut all = extra.clone();
        all.extend(images::document_sheets(&doc));
        let page_text = doc.text_content(doc.root());
        stylesheets::load_web_fonts(&all, &base, &page_text, &mut font_warnings)
    };
    for warning in font_warnings {
        warn(&warning);
    }
    if cli.verbose && !web_fonts.is_empty() {
        eprintln!("luma: loaded {} web fonts", web_fonts.len());
    }

    // Images matter only once there is layout; DOM and style dumps skip
    // fetching them.
    timings.done("load");
    let rendering = !matches!(render, Render::None);
    let laying_out = rendering || cli.dump_layout || cli.dump_compat.is_some();
    extra.insert(0, page::scheme_defaults(&doc, cli.color_scheme));
    extra.extend(scripts::noscript_sheet());
    let env = luma_style::MediaEnvironment {
        color_scheme: cli.color_scheme,
        ..luma_style::MediaEnvironment::new(cli.viewport)
    };
    let mut timeline = luma_style::Timeline::new();
    timeline.time = cli.time;
    let styles = luma_style::style_document_at(&doc, &extra, &env, &mut timeline);
    timings.done("style");
    let (image_map, backgrounds) = if windowed || laying_out {
        let mut sheets = extra.clone();
        sheets.extend(images::document_sheets(&doc));
        let loaded = images::load_images(
            &doc,
            &base,
            &sheets,
            &styles,
            srcset::ImageEnv {
                viewport_width: cli.viewport.width,
                scale: 1.0,
            },
            &env,
        );
        for warning in &loaded.warnings {
            warn(warning);
        }
        if cli.verbose {
            for (url, size) in &loaded.loaded {
                eprintln!("luma: loaded image {url} ({size})");
            }
        }
        (loaded.images, loaded.backgrounds)
    } else {
        (luma_layout::ImageMap::new(), images::Backgrounds::new())
    };

    if windowed {
        let fonts = Arc::new(FontContext::with_system_fonts().with_web_fonts(&web_fonts));
        let page = page::Page::scripted(
            resource.url.clone(),
            doc,
            extra,
            image_map,
            fonts.clone(),
            cli.viewport,
            luma_style::ColorScheme::Light,
            &page_scripts,
            cli.verbose,
        )
        .with_backgrounds(backgrounds);
        return run_window(page, fonts, &cli, load_failed);
    }
    let fonts = (cli.dump_text || laying_out).then(|| {
        let base = if cli.system_fonts {
            FontContext::with_system_fonts()
        } else {
            FontContext::new()
        };
        if web_fonts.is_empty() {
            base
        } else {
            base.with_web_fonts(&web_fonts)
        }
    });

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

/// Show `page` in a window until it is closed. The run fails if the window
/// can't be shown, or if the first document didn't load (`load_failed`).
fn run_window(page: page::Page, fonts: Arc<FontContext>, cli: &Cli, load_failed: bool) -> ExitCode {
    match window::run(page, fonts, cli.viewport, cli.verbose) {
        Ok(()) if load_failed => ExitCode::FAILURE,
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
