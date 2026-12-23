//! Command-line arguments.

use std::path::PathBuf;

use clap::Parser;
use luma_style::{ColorScheme, Viewport};

/// Load an HTML document and run it through the Luma pipeline.
///
/// `-o PATH` renders the page to a PNG file. With no `-o` and no `--dump-*`
/// flag, the page opens in a window when standard output is a terminal, and
/// is rendered as a PNG to standard output when it is not. With no input at
/// all, the window opens on a start page.
#[derive(Debug, Parser)]
#[command(name = "luma", version)]
pub struct Cli {
    /// Path or URL of the document to load. Optional when opening a window,
    /// which then starts on a page with an empty address bar.
    pub input: Option<String>,

    /// Print the DOM tree in html5lib test format.
    #[arg(long)]
    pub dump_dom: bool,

    /// Print the computed style of every element, one line each.
    #[arg(long)]
    pub dump_style: bool,

    /// Print the selected font and measured width of every visible text node.
    #[arg(long)]
    pub dump_text: bool,

    /// Print the layout tree: one indented line per box with its rectangle.
    #[arg(long)]
    pub dump_layout: bool,

    /// Render the page at the viewport size and write it as a PNG to PATH,
    /// or to standard output if PATH is `-`.
    #[arg(short, long, value_name = "PATH")]
    pub output: Option<PathBuf>,

    /// Never open a window. With no `-o` or `--dump-*` flag, print the DOM
    /// tree to a terminal, or a PNG to anything else.
    #[arg(long)]
    pub headless: bool,

    /// Use installed system fonts as well as the bundled ones. The window
    /// always uses them.
    #[arg(long)]
    pub system_fonts: bool,

    /// Viewport size in CSS pixels, used for media queries and `vw`/`vh`.
    #[arg(long, value_name = "WxH", default_value = "1024x768", value_parser = parse_viewport)]
    pub viewport: Viewport,

    /// The colour scheme `prefers-color-scheme` media queries see: `light`
    /// or `dark`. Applies to rendering and dumps; the window is always
    /// light.
    #[arg(long, value_name = "SCHEME", default_value = "light", value_parser = parse_color_scheme)]
    pub color_scheme: ColorScheme,

    /// The moment of the document's timeline that renders and dumps show,
    /// in seconds: CSS animations and transitions are drawn as they are
    /// then. The window runs them in real time instead.
    #[arg(long, value_name = "SECONDS", default_value = "0", value_parser = parse_time)]
    pub time: f32,

    /// With `-o`: render the viewport scrolled this many CSS pixels down
    /// the page (clamped to the document) instead of its top.
    #[arg(long, value_name = "PIXELS", default_value = "0", value_parser = parse_scroll)]
    pub scroll_y: f32,

    /// Don't run the page's scripts.
    #[arg(long)]
    pub no_script: bool,

    /// Answer HTTP requests from the archive in DIR, recorded by the
    /// compatibility harness (`compat/`), and never from the network.
    #[arg(long, value_name = "DIR")]
    pub replay: Option<PathBuf>,

    /// Write every element's box and computed style, and how long each
    /// stage took, as JSON to PATH (for the compatibility harness).
    #[arg(long, value_name = "PATH")]
    pub dump_compat: Option<PathBuf>,

    /// Report loaded resources and parse error counts on stderr.
    #[arg(short, long)]
    pub verbose: bool,
}

/// Parse a non-negative number of seconds.
pub fn parse_time(s: &str) -> Result<f32, String> {
    s.trim()
        .parse::<f32>()
        .ok()
        .filter(|t| t.is_finite() && *t >= 0.0)
        .ok_or_else(|| format!("expected a number of seconds, got `{s}`"))
}

/// Parse a scroll offset: a finite, non-negative number of pixels.
pub fn parse_scroll(s: &str) -> Result<f32, String> {
    s.trim()
        .parse::<f32>()
        .ok()
        .filter(|t| t.is_finite() && *t >= 0.0)
        .ok_or_else(|| format!("expected a number of pixels, got `{s}`"))
}

/// Parse `WIDTHxHEIGHT`, e.g. `800x600`.
pub fn parse_viewport(s: &str) -> Result<Viewport, String> {
    let err = || format!("expected WIDTHxHEIGHT with positive numbers, e.g. 1024x768, got `{s}`");
    let (w, h) = s.split_once(['x', 'X']).ok_or_else(err)?;
    let dimension = |v: &str| {
        v.trim()
            .parse::<f32>()
            .ok()
            .filter(|n| n.is_finite() && *n > 0.0)
            .ok_or_else(err)
    };
    Ok(Viewport {
        width: dimension(w)?,
        height: dimension(h)?,
    })
}

/// Parse `light` or `dark`.
pub fn parse_color_scheme(s: &str) -> Result<ColorScheme, String> {
    match s.to_ascii_lowercase().as_str() {
        "light" => Ok(ColorScheme::Light),
        "dark" => Ok(ColorScheme::Dark),
        _ => Err(format!("expected `light` or `dark`, got `{s}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_parses() {
        assert_eq!(
            parse_viewport("800x600"),
            Ok(Viewport {
                width: 800.0,
                height: 600.0
            })
        );
        assert_eq!(parse_viewport("320X480.5").map(|v| v.height), Ok(480.5));
    }

    #[test]
    fn viewport_rejects_garbage() {
        for bad in [
            "", "800", "x600", "800x", "0x600", "-1x2", "axb", "infx1", "NaNx1",
        ] {
            assert!(parse_viewport(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn default_viewport_matches_style_default() {
        let cli = Cli::parse_from(["luma", "page.html"]);
        assert_eq!(cli.viewport, Viewport::default());
        assert!(!cli.dump_dom && !cli.dump_style && !cli.dump_text && !cli.dump_layout);
        assert!(!cli.verbose);
        assert!(!cli.system_fonts);
        assert!(cli.output.is_none());
        assert_eq!(cli.color_scheme, ColorScheme::Light);
        let cli = Cli::parse_from(["luma", "--color-scheme", "DARK", "page.html"]);
        assert_eq!(cli.color_scheme, ColorScheme::Dark);
        assert!(Cli::try_parse_from(["luma", "--color-scheme", "blue", "x"]).is_err());
        assert!(!cli.headless);
        assert_eq!(cli.time, 0.0);
        let cli = Cli::parse_from(["luma", "--time", "1.5", "page.html"]);
        assert_eq!(cli.time, 1.5);
        assert!(Cli::try_parse_from(["luma", "--time", "-1", "x"]).is_err());
    }

    #[test]
    fn output_takes_a_path() {
        let cli = Cli::parse_from(["luma", "page.html", "-o", "out.png"]);
        assert_eq!(cli.output, Some(PathBuf::from("out.png")));
        let cli = Cli::parse_from(["luma", "page.html", "--output", "-"]);
        assert_eq!(cli.output, Some(PathBuf::from("-")));
    }
}
