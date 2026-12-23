//! Discovery, loading, and decoding of images: `<img>` sources and inline
//! `<svg>` elements.
//!
//! Every `<img>` with a non-empty `src` is resolved against the document's
//! URL and loaded with [`luma_loader`]; each distinct URL is fetched and
//! decoded once, however many elements use it. Raster formats and SVG
//! files are both supported. Images load before layout, like
//! stylesheets, [`PARALLEL_FETCHES`] at a time: a slow image host delays
//! the first frame. Failures are
//! reported as warnings and the element shows its `alt` text instead; they
//! are never fatal.
//!
//! Each outermost inline `<svg>` is built with [`luma_svg::from_element`],
//! styled by the page's stylesheets and given its parent's `color` for
//! `currentColor`.

use std::collections::HashMap;
use std::sync::Arc;

use luma_css::Stylesheet;
use luma_dom::Document;
use luma_image::ImageData;
use luma_layout::ImageMap;
use luma_loader::Url;
use luma_style::StyleMap;

/// Decoded `background-image` URLs, keyed by the URL as written in the
/// CSS. URLs resolve against the document's URL (not the stylesheet's, a
/// simplification).
pub type Backgrounds = HashMap<String, Arc<ImageData>>;

/// The images of a document, and what happened while loading them.
pub struct LoadedImages {
    /// The image for each `<img>` that loaded and each inline `<svg>` that
    /// could be built.
    pub images: ImageMap,
    /// Every `background-image: url()` that loaded.
    pub backgrounds: Backgrounds,
    /// Each distinct image URL that loaded, with a description of its size,
    /// in document order.
    pub loaded: Vec<(Url, String)>,
    /// A human-readable warning for each image that failed.
    pub warnings: Vec<String>,
}

/// Load every `<img>` in `doc` (its source chosen from `srcset`, `sizes`
/// and `<picture>` for `env`, resolved against `base`) and build
/// every inline `<svg>`. `sheets` are all of the page's stylesheets, linked
/// and inline, in cascade order, for `media`; `styles` gives inline SVGs
/// their colour.
pub fn load_images(
    doc: &Document,
    base: &Url,
    sheets: &[Stylesheet],
    styles: &StyleMap,
    env: crate::srcset::ImageEnv,
    media: &luma_style::MediaEnvironment,
) -> LoadedImages {
    let mut out = LoadedImages {
        images: ImageMap::new(),
        backgrounds: Backgrounds::new(),
        loaded: Vec::new(),
        warnings: Vec::new(),
    };
    // The page's style rules that matter to SVG, prepared once.
    let svg_rules = luma_svg::style::Rules::for_page(sheets, Some(media));
    let rule_vars = svg_rules.referenced_vars();
    // First find every image the page needs, then fetch them all at once.
    let mut img_targets = Vec::new();
    for id in doc.descendants(doc.root()) {
        let Some(el) = doc.element(id) else { continue };
        let parent = doc.get(id).parent();
        if el.name == "svg" {
            let nested = parent
                .and_then(|p| doc.element(p))
                .is_some_and(|p| p.name == "svg");
            if nested {
                continue;
            }
            let color = parent
                .and_then(|p| styles.get(p))
                .map_or(luma_style::Color::BLACK, |s| s.color);
            // Percentages inside resolve against the CSS box when the
            // element itself gives no size.
            let px = |s: luma_style::Size| match s {
                luma_style::Size::Length(luma_style::LengthPct::Px(v)) if v > 0.0 => Some(v),
                _ => None,
            };
            let box_size = styles
                .get(id)
                .and_then(|s| Some((px(s.width)?, px(s.height)?)));
            // `var()`s in the SVG's styles take the page's custom properties
            // where the SVG sits.
            let mut names = rule_vars.clone();
            for n in std::iter::once(id).chain(doc.descendants(id)) {
                if let Some(e) = doc.element(n) {
                    for a in &e.attrs {
                        luma_svg::style::collect_var_names(&a.value, &mut names);
                    }
                }
            }
            let custom = styles.get(id).map(|s| s.custom.clone());
            let vars: std::collections::HashMap<String, String> = names
                .into_iter()
                .filter_map(|name| {
                    let tokens = custom.as_ref()?.get(&name)?;
                    // Custom property values keep their own whitespace.
                    let mut text = String::new();
                    for t in tokens.iter() {
                        t.to_css(&mut text);
                    }
                    Some((name, text.trim().to_owned()))
                })
                .collect();
            let with_vars;
            let rules = if vars.is_empty() {
                &svg_rules
            } else {
                let mut r = svg_rules.clone();
                r.set_vars(vars);
                with_vars = r;
                &with_vars
            };
            match luma_svg::from_element_in_box(doc, id, rules, color, box_size) {
                Ok(svg) => {
                    out.images
                        .insert(id, Arc::new(ImageData::Vector(Arc::new(svg))));
                }
                Err(e) => out
                    .warnings
                    .push(format!("could not render inline <svg>: {e}")),
            }
            continue;
        }
        let source = match el.name.as_str() {
            "img" => crate::srcset::select_source(doc, id, env),
            // A video is drawn as its poster frame.
            "video" => el
                .attr("poster")
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(|p| (p.to_owned(), 1.0)),
            _ => continue,
        };
        let Some((src, density)) = source else {
            continue;
        };
        // An empty or fragment-only `src` names the page itself: nothing
        // to fetch.
        if src.trim().is_empty() || src.trim().starts_with('#') {
            continue;
        }
        let Some(url) = luma_loader::resolve(base, &src) else {
            out.warnings.push(format!("invalid image URL `{src}`"));
            continue;
        };
        img_targets.push((id, url, density));
    }
    // Background images of rendered elements and pseudo-elements.
    let mut bg_targets: Vec<(String, Url)> = Vec::new();
    for id in doc.descendants(doc.root()) {
        let pseudos = [
            luma_style::PseudoElement::Before,
            luma_style::PseudoElement::After,
        ];
        let all = std::iter::once(styles.get(id))
            .chain(pseudos.iter().map(|&pe| styles.pseudo(id, pe)))
            .flatten();
        for style in all {
            if style.display == luma_style::Display::None {
                continue;
            }
            for image in style.background_image.iter().chain(style.mask_image.iter()) {
                let luma_style::BackgroundImage::Url(raw) = image else {
                    continue;
                };
                // `url(#id)` refers to an element of the page (an SVG mask or
                // pattern), not something to fetch.
                if raw.trim().is_empty()
                    || raw.trim().starts_with('#')
                    || bg_targets.iter().any(|(r, _)| r == raw)
                {
                    continue;
                }
                if let Some(url) = luma_loader::resolve(base, raw) {
                    bg_targets.push((raw.clone(), url));
                }
            }
        }
    }

    // Each distinct URL once, in document order.
    let mut urls: Vec<Url> = Vec::new();
    for url in img_targets
        .iter()
        .map(|t| &t.1)
        .chain(bg_targets.iter().map(|t| &t.1))
    {
        if !urls.contains(url) {
            urls.push(url.clone());
        }
    }
    let results = fetch_all(&urls, base);
    let mut by_url: HashMap<Url, Option<Arc<ImageData>>> = HashMap::new();
    for (url, result) in urls.into_iter().zip(results) {
        let image = match result {
            Ok(image) => {
                out.loaded.push((url.clone(), describe(&image)));
                Some(image)
            }
            Err(warning) => {
                out.warnings.push(warning);
                None
            }
        };
        by_url.insert(url, image);
    }
    for (id, url, density) in img_targets {
        if let Some(Some(image)) = by_url.get(&url) {
            out.images
                .insert(id, ImageData::with_density(image.clone(), density));
        }
    }
    for (raw, url) in bg_targets {
        if let Some(Some(image)) = by_url.get(&url) {
            out.backgrounds.insert(raw, image.clone());
        }
    }
    out
}

/// How many resources load at once.
pub const PARALLEL_FETCHES: usize = 8;

/// Run `f` on every item, [`PARALLEL_FETCHES`] at a time, keeping the
/// results in order.
pub fn parallel_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    if items.len() <= 1 {
        return items.iter().map(&f).collect();
    }
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<R>>> = Mutex::new((0..items.len()).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..PARALLEL_FETCHES.min(items.len()) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let r = f(item);
                    if let Ok(mut all) = results.lock() {
                        all[i] = Some(r);
                    }
                }
            });
        }
    });
    results
        .into_inner()
        .unwrap_or_default()
        .into_iter()
        .map(|r| r.expect("every item was processed"))
        .collect()
}

/// Load and decode every image in `urls` concurrently. Errors are
/// warnings, ready to report.
fn fetch_all(urls: &[Url], page: &Url) -> Vec<Result<Arc<ImageData>, String>> {
    parallel_map(urls, |url| fetch(url, page))
}

/// The stylesheets of the document's own `<style>` elements, in order.
pub fn document_sheets(doc: &Document) -> Vec<Stylesheet> {
    doc.descendants(doc.root())
        .filter(|&n| doc.element(n).is_some_and(|e| e.name == "style"))
        .map(|n| luma_css::parse_stylesheet(&doc.text_content(n)))
        .collect()
}

/// `120x60`, or for an SVG without a full size, `SVG, ratio 2` / `SVG`.
fn describe(image: &ImageData) -> String {
    let i = image.intrinsic();
    let kind = match image.content() {
        ImageData::Vector(_) => "SVG ",
        _ => "",
    };
    match (i.width, i.height, i.ratio) {
        (Some(w), Some(h), _) => format!("{kind}{w}x{h}"),
        (_, _, Some(r)) => format!("{kind}ratio {r}"),
        _ => kind.trim_end().to_owned(),
    }
}

fn fetch(url: &Url, page: &Url) -> Result<Arc<ImageData>, String> {
    let resource =
        luma_loader::load_for(url, page).map_err(|e| format!("could not load image {url}: {e}"))?;
    luma_image::decode(&resource.bytes, resource.content_type.as_deref())
        .map(Arc::new)
        .map_err(|e| format!("could not decode image {url}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(doc: &Document) -> LoadedImages {
        let styles = luma_style::style_document(doc, &[], luma_style::Viewport::default());
        load_images(
            doc,
            &examples(),
            &document_sheets(doc),
            &styles,
            Default::default(),
            &luma_style::MediaEnvironment::new(Default::default()),
        )
    }

    fn examples() -> Url {
        luma_loader::url_from_cli_arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/x.html"))
    }

    #[test]
    fn loads_each_url_once_and_maps_every_element() {
        let doc = luma_html::parse(
            "<img src=images/dot.png><img src='images/dot.png'><img src=images/checker.png>",
        );
        let out = load(&doc);
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
        assert_eq!(out.images.len(), 3);
        assert_eq!(out.loaded.len(), 2, "dot.png fetched once");
        assert_eq!(out.loaded[0].1, "48x48");
        assert_eq!(out.loaded[1].1, "16x16");
    }

    #[test]
    fn failures_are_warnings() {
        let doc = luma_html::parse(
            "<img src=images/missing.png><img src=hello.html><img src=''><img alt=nothing>\
             <img src='http://[::1'>",
        );
        let out = load(&doc);
        assert!(out.images.is_empty());
        assert_eq!(out.warnings.len(), 3, "{:?}", out.warnings);
        // Invalid URLs are reported while finding images, failures after
        // fetching them all.
        let has = |s: &str| out.warnings.iter().any(|w| w.contains(s));
        assert!(has("could not load image") && has("missing.png"));
        assert!(has("could not decode image"));
        assert!(has("invalid image URL"));
    }

    #[test]
    fn svg_files_and_inline_svgs_load() {
        let doc = luma_html::parse(
            "<style>p { color: rgb(1, 2, 3) }</style>\
             <img src=images/icon.svg>\
             <p><svg id=a viewBox='0 0 1 1'><svg id=nested/></svg></p><svg><bogus</svg>",
        );
        let out = load(&doc);
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
        assert_eq!(out.loaded.len(), 1);
        assert_eq!(out.loaded[0].1, "SVG 24x24");
        // The <img>, and both outermost inline <svg>s; not the nested one.
        assert_eq!(out.images.len(), 3);
        assert!(
            out.images
                .values()
                .filter(|i| matches!(i.content(), ImageData::Vector(_)))
                .count()
                == 3
        );
    }
}
