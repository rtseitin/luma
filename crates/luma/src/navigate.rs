//! Navigation for the window: loading a page by URL, turning what the user
//! types in the address bar into a URL, and the back/forward history.
//!
//! [`load`] does everything that involves I/O (the document, its linked
//! stylesheets, and its images) and nothing that needs the window, so the
//! window can run it on a worker thread and stay responsive while a slow
//! server answers. Style and layout happen afterwards, on the UI thread,
//! when the [`Loaded`] result becomes a [`Page`](crate::page::Page).

use std::path::Path;

use luma_css::Stylesheet;
use luma_dom::Document;
use luma_layout::ImageMap;
use luma_loader::Url;
use luma_style::MediaEnvironment;

use crate::start_page::{START_URL, start_page};
use crate::{error_page, images, scripts, stylesheets};

/// A fetched document with its resources, ready to be styled and laid out.
pub struct Loaded {
    /// The document's final URL, after redirects.
    pub url: Url,
    /// The parsed document (an error page if loading failed).
    pub doc: Document,
    /// Linked stylesheets, in document order.
    pub sheets: Vec<Stylesheet>,
    /// Decoded `<img>` images and inline `<svg>` drawings.
    pub images: ImageMap,
    /// Decoded background images.
    pub backgrounds: images::Backgrounds,
    /// Fonts from `@font-face` rules.
    pub web_fonts: Vec<luma_text::WebFont>,
    /// The document's scripts, fetched but not yet run.
    pub scripts: scripts::PageScripts,
    /// Whether this is an error page, because the document didn't load.
    pub failed: bool,
}

/// Load `url` with its stylesheets and images, for a page shown in `env`.
/// Never fails: a document that can't be loaded becomes an error page.
/// Problems are reported on stderr, as for the command line; `verbose` adds
/// the resources that loaded.
///
/// `about:start` is the built-in start page and `about:blank` an empty
/// document; other `about:` URLs are unsupported, like any unknown scheme.
pub fn load(url: &Url, env: &MediaEnvironment, verbose: bool) -> Loaded {
    load_request(&luma_loader::Request::get(url.clone()), env, verbose)
}

/// [`load`] for any request: a `GET`, or a form's `POST`. An error
/// response that has an HTML body (a failed sign-in, a "not found" page)
/// is shown as the site sent it.
pub fn load_request(
    request: &luma_loader::Request,
    env: &MediaEnvironment,
    verbose: bool,
) -> Loaded {
    let url = &request.url;
    let built_in = match url.as_str() {
        START_URL => Some(start_page()),
        "about:blank" => Some(String::new()),
        _ => None,
    };
    if let Some(html) = built_in {
        return Loaded {
            url: url.clone(),
            doc: luma_html::parse(&html),
            sheets: Vec::new(),
            images: ImageMap::new(),
            backgrounds: images::Backgrounds::new(),
            web_fonts: Vec::new(),
            scripts: scripts::PageScripts::default(),
            failed: false,
        };
    }
    let fetched = luma_loader::fetch(request).and_then(|(resource, status)| {
        let html = resource
            .content_type
            .as_deref()
            .is_some_and(|t| t.contains("html"));
        if (200..300).contains(&status) || (html && !resource.bytes.is_empty()) {
            Ok(resource)
        } else {
            Err(luma_loader::LoadError::Http { status })
        }
    });
    let failed = fetched.is_err();
    let resource = fetched.unwrap_or_else(|e| {
        eprintln!("luma: error: {url}: {e}");
        error_page::error_page(url, &e)
    });
    let mut doc = luma_html::parse_with_errors(&resource.text(), scripts::enabled()).0;
    scripts::drop_noscript_styles(&mut doc);
    luma_dom::attach_declared_shadow_roots(&mut doc);
    if verbose {
        eprintln!(
            "luma: loaded {} ({} bytes)",
            resource.url,
            resource.bytes.len()
        );
    }

    let resources = load_resources(&doc, &resource.url, env, true);
    // Scripts are only fetched here. They run when the page is made, on
    // the thread that owns it.
    let (scripts, warnings) = scripts::collect(&doc, &document_base(&doc, &resource.url));
    if verbose {
        for warning in resources.warnings.iter().chain(&warnings) {
            eprintln!("luma: warning: {warning}");
        }
        for loaded in &resources.loaded {
            eprintln!("luma: loaded {loaded}");
        }
        for script in &scripts.scripts {
            eprintln!("luma: loaded script {}", script.name);
        }
    }

    Loaded {
        url: resource.url,
        doc,
        sheets: resources.sheets,
        images: resources.images,
        backgrounds: resources.backgrounds,
        web_fonts: resources.web_fonts,
        scripts,
        failed,
    }
}

/// What a document shows besides its own markup.
pub struct Resources {
    /// Linked stylesheets, in document order.
    pub sheets: Vec<Stylesheet>,
    /// Decoded `<img>` images and inline `<svg>` drawings.
    pub images: ImageMap,
    /// Decoded background images.
    pub backgrounds: images::Backgrounds,
    /// Fonts from `@font-face` rules.
    pub web_fonts: Vec<luma_text::WebFont>,
    /// What didn't load, for people to read.
    pub warnings: Vec<String>,
    /// What did.
    pub loaded: Vec<String>,
}

/// Load the stylesheets and fonts of `doc`, which is at `url`, and with
/// `with_images` its images, as it is shown in `env`. This is the I/O of a
/// page besides the document itself; it runs again when scripts change what
/// the document refers to.
pub fn load_resources(
    doc: &Document,
    url: &Url,
    env: &MediaEnvironment,
    with_images: bool,
) -> Resources {
    let base = document_base(doc, url);
    let (linked, mut warnings) = stylesheets::load_linked_stylesheets(doc, &base);
    let mut loaded: Vec<String> = linked
        .iter()
        .map(|s| format!("stylesheet {} ({} CSS parse errors)", s.url, s.error_count))
        .collect();
    let mut sheets: Vec<Stylesheet> = linked.into_iter().map(|s| s.sheet).collect();
    let (imports, more) = stylesheets::style_element_imports(doc, &base);
    sheets.extend(imports);
    warnings.extend(more);

    let shown = page_sheets(doc, sheets.clone(), env.color_scheme);
    let mut all_sheets = shown.clone();
    all_sheets.extend(images::document_sheets(doc));
    let page_text = doc.text_content(doc.root());
    let web_fonts = stylesheets::load_web_fonts(&all_sheets, &base, &page_text, &mut warnings);
    if !web_fonts.is_empty() {
        loaded.push(format!("{} web fonts", web_fonts.len()));
    }
    let (images, backgrounds) = if with_images {
        // Inline SVGs take their parent's colour, and boxes their
        // backgrounds, from the styles.
        let styles = luma_style::style_document_in(doc, &shown, env);
        let image_env = crate::srcset::ImageEnv {
            viewport_width: env.viewport.width,
            scale: 1.0,
        };
        let found = images::load_images(doc, &base, &all_sheets, &styles, image_env, env);
        warnings.extend(found.warnings);
        loaded.extend(
            found
                .loaded
                .iter()
                .map(|(url, size)| format!("image {url} ({size})")),
        );
        (found.images, found.backgrounds)
    } else {
        (ImageMap::new(), images::Backgrounds::new())
    };
    Resources {
        sheets,
        images,
        backgrounds,
        web_fonts,
        warnings,
        loaded,
    }
}

/// All the stylesheets `doc` is styled with, besides its own `<style>`
/// elements: the colour scheme's defaults first, then the linked `sheets`,
/// then what hides `<noscript>`.
pub fn page_sheets(
    doc: &Document,
    mut sheets: Vec<Stylesheet>,
    scheme: luma_style::ColorScheme,
) -> Vec<Stylesheet> {
    sheets.insert(0, crate::page::scheme_defaults(doc, scheme));
    sheets.extend(scripts::noscript_sheet());
    sheets
}

/// What the address bar shows for `url`: the URL, except that the start
/// page leaves the bar empty for typing.
pub fn display_address(url: &Url) -> &str {
    if url.as_str() == START_URL {
        ""
    } else {
        url.as_str()
    }
}

/// The URL for what the user typed into the address bar, or `None` if it
/// doesn't look like an address (there is no search engine to send it to).
///
/// - Anything with `://`, and `about:`/`data:`/`file:` URLs, is taken as is.
/// - `/abs/path`, `./rel`, `../rel`, `~/path`, and any existing path are
///   files; relative paths resolve against the current directory.
/// - `localhost[:port][/…]` gets `http://`.
/// - Anything else without spaces that contains a dot (`example.com`,
///   `example.com/a?b`) gets `https://`.
pub fn parse_address(input: &str) -> Option<Url> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    let lower = input.to_ascii_lowercase();
    if lower.contains("://")
        || ["about:", "data:", "file:"]
            .iter()
            .any(|p| lower.starts_with(p))
    {
        return Url::parse(input).ok();
    }
    if let Some(rest) = input.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return Some(luma_loader::url_from_cli_arg(
            &Path::new(&home).join(rest).to_string_lossy(),
        ));
    }
    let looks_like_path = input.starts_with('/')
        || input.starts_with("./")
        || input.starts_with("../")
        || Path::new(input).exists();
    if looks_like_path {
        return Some(luma_loader::url_from_cli_arg(input));
    }
    if input.contains(char::is_whitespace) {
        return None;
    }
    let host_end = input.find(['/', '?', '#']).unwrap_or(input.len());
    let host = &input[..host_end];
    let bare_host = host.split(':').next().unwrap_or(host);
    if bare_host.eq_ignore_ascii_case("localhost") {
        return Url::parse(&format!("http://{input}")).ok();
    }
    if bare_host.contains('.') && !bare_host.starts_with('.') && !bare_host.ends_with('.') {
        return Url::parse(&format!("https://{input}")).ok();
    }
    None
}

/// One page in the history, and where it was scrolled when the user left.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// The page's URL.
    pub url: Url,
    /// Scroll position `(x, y)` to restore on returning.
    pub scroll: (f32, f32),
}

/// The session history of the window: a list of visited pages and the
/// position of the current one. Visiting a new page drops everything after
/// the current entry, as in every browser.
#[derive(Debug, Clone)]
pub struct History {
    entries: Vec<Entry>,
    index: usize,
}

impl History {
    /// A history holding only `url`.
    pub fn new(url: Url) -> Self {
        Self {
            entries: vec![Entry {
                url,
                scroll: (0.0, 0.0),
            }],
            index: 0,
        }
    }

    /// The current entry.
    pub fn current(&self) -> &Entry {
        &self.entries[self.index]
    }

    /// The index of the current entry.
    pub fn index(&self) -> usize {
        self.index
    }

    /// The entry at `index`, if there is one.
    pub fn get(&self, index: usize) -> Option<&Entry> {
        self.entries.get(index)
    }

    /// Whether there is a page to go back to.
    pub fn can_go_back(&self) -> bool {
        self.index > 0
    }

    /// Whether there is a page to go forward to.
    pub fn can_go_forward(&self) -> bool {
        self.index + 1 < self.entries.len()
    }

    /// Remember the current page's scroll position.
    pub fn save_scroll(&mut self, scroll: (f32, f32)) {
        self.entries[self.index].scroll = scroll;
    }

    /// Make `url` the current page, after the current one, discarding the
    /// forward entries.
    pub fn push(&mut self, url: Url) {
        self.entries.truncate(self.index + 1);
        self.entries.push(Entry {
            url,
            scroll: (0.0, 0.0),
        });
        self.index += 1;
    }

    /// Make the entry at `index` current (for back and forward), updating
    /// its URL to `url`, which differs from the stored one after a
    /// redirect. Out-of-range indices are ignored.
    pub fn go_to(&mut self, index: usize, url: Url) {
        if let Some(entry) = self.entries.get_mut(index) {
            entry.url = url;
            self.index = index;
        }
    }

    /// Replace the current entry's URL (a reload that redirected).
    pub fn replace_url(&mut self, url: Url) {
        self.entries[self.index].url = url;
    }
}

/// The URL relative references in `doc` resolve against: the first
/// `<base href>`, resolved against the document's own `url`, or `url`
/// itself (HTML §2.4.1). Only `http(s)` bases, and `file` ones on local
/// pages, are honoured.
pub fn document_base(doc: &luma_dom::Document, url: &Url) -> Url {
    doc.descendants(doc.root())
        .filter_map(|id| doc.element(id))
        .find(|e| e.name == "base" && e.has_attr("href"))
        .and_then(|e| luma_loader::resolve(url, e.attr("href")?.trim()))
        .filter(|b| {
            matches!(b.scheme(), "http" | "https" | "file") && luma_loader::may_open(url, b)
        })
        .unwrap_or_else(|| url.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn parsed(input: &str) -> Option<String> {
        parse_address(input).map(|u| u.to_string())
    }

    #[test]
    fn addresses_with_schemes_are_kept() {
        assert_eq!(
            parsed("  https://example.com/a?b#c "),
            Some("https://example.com/a?b#c".into())
        );
        assert_eq!(
            parsed("HTTP://Example.COM"),
            Some("http://example.com/".into())
        );
        assert_eq!(
            parsed("file:///tmp/x.html"),
            Some("file:///tmp/x.html".into())
        );
        assert_eq!(parsed("about:blank"), Some("about:blank".into()));
        assert_eq!(parsed("https://"), None, "invalid URL");
    }

    #[test]
    fn bare_hosts_get_a_scheme() {
        assert_eq!(parsed("example.com"), Some("https://example.com/".into()));
        assert_eq!(
            parsed("en.wikipedia.org/wiki/Rust"),
            Some("https://en.wikipedia.org/wiki/Rust".into())
        );
        assert_eq!(
            parsed("localhost:8080/x"),
            Some("http://localhost:8080/x".into())
        );
        assert_eq!(parsed("LOCALHOST"), Some("http://localhost/".into()));
        assert_eq!(parsed("not a url"), None);
        assert_eq!(parsed("word"), None);
        assert_eq!(parsed(".hidden"), None);
        assert_eq!(parsed(""), None);
        assert_eq!(parsed("   "), None);
    }

    #[test]
    fn paths_become_file_urls() {
        assert_eq!(
            parsed("/tmp/page.html"),
            Some("file:///tmp/page.html".into())
        );
        let manifest = env!("CARGO_MANIFEST_DIR");
        let here = parsed(&format!("{manifest}/examples/hello.html")).unwrap();
        assert!(here.starts_with("file:///") && here.ends_with("/examples/hello.html"));
        if let Some(home) = std::env::var_os("HOME") {
            let home = url_from_home(&home.to_string_lossy());
            assert_eq!(parsed("~/x.html"), Some(format!("{home}/x.html")));
        }
    }

    fn url_from_home(home: &str) -> String {
        luma_loader::url_from_cli_arg(home)
            .to_string()
            .trim_end_matches('/')
            .to_owned()
    }

    #[test]
    fn history_push_back_forward() {
        let mut h = History::new(url("https://a/"));
        assert!(!h.can_go_back() && !h.can_go_forward());
        h.save_scroll((0.0, 50.0));
        h.push(url("https://b/"));
        h.push(url("https://c/"));
        assert_eq!(h.current().url.as_str(), "https://c/");
        assert!(h.can_go_back() && !h.can_go_forward());

        h.go_to(0, url("https://a/"));
        assert_eq!(h.current().scroll, (0.0, 50.0), "scroll is remembered");
        assert!(h.can_go_forward());
        // Visiting a page from the middle drops the forward entries.
        h.push(url("https://d/"));
        assert_eq!(h.index(), 1);
        assert!(!h.can_go_forward());
        assert_eq!(h.get(2), None);

        h.go_to(0, url("https://a2/"));
        assert_eq!(h.current().url.as_str(), "https://a2/", "redirected");
        h.go_to(9, url("https://z/"));
        assert_eq!(h.index(), 0, "out of range is ignored");
        h.replace_url(url("https://a3/"));
        assert_eq!(h.current().url.as_str(), "https://a3/");
    }

    #[test]
    fn built_in_pages() {
        let start = load(&url("about:start"), &Default::default(), false);
        assert!(
            start
                .doc
                .text_content(start.doc.root())
                .contains("address bar")
        );
        assert_eq!(display_address(&start.url), "");
        let blank = load(&url("about:blank"), &Default::default(), false);
        assert_eq!(blank.doc.text_content(blank.doc.root()).trim(), "");
        assert_eq!(display_address(&blank.url), "about:blank");
        let other = load(&url("about:nothing"), &Default::default(), false);
        assert!(
            other
                .doc
                .text_content(other.doc.root())
                .contains("can't open")
        );
    }

    #[test]
    fn loading_a_missing_file_gives_an_error_page() {
        let missing = luma_loader::url_from_cli_arg("/nonexistent/luma/page.html");
        let loaded = load(&missing, &Default::default(), false);
        assert_eq!(loaded.url, missing);
        assert!(
            loaded
                .doc
                .text_content(loaded.doc.root())
                .contains("not found")
        );
    }

    #[test]
    fn loading_an_example_brings_its_resources() {
        let path = format!("{}/examples/images.html", env!("CARGO_MANIFEST_DIR"));
        let loaded = load(
            &luma_loader::url_from_cli_arg(&path),
            &Default::default(),
            false,
        );
        assert!(!loaded.images.is_empty());
        let hello = format!("{}/examples/hello.html", env!("CARGO_MANIFEST_DIR"));
        let loaded = load(
            &luma_loader::url_from_cli_arg(&hello),
            &Default::default(),
            false,
        );
        assert_eq!(loaded.sheets.len(), 1, "hello.css");
    }
}
