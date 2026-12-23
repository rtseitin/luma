//! A page's scripts: finding and fetching them, and starting the
//! [`luma_js::Runtime`] that runs them ([HTML §4.12.1][script]).
//!
//! [script]: https://html.spec.whatwg.org/multipage/scripting.html#the-script-element
//!
//! Like stylesheets, scripts are fetched with the document
//! ([`collect`], which does the I/O and can run on a worker thread) and
//! run later, on the thread that owns the page ([`start`]).
//!
//! Scripts run once the whole document is parsed: the parser doesn't
//! pause for them, so there is no `document.write`. Classic scripts,
//! modules and import maps are run; data blocks
//! (`type=application/json`, ...) are skipped.

use std::sync::atomic::{AtomicBool, Ordering};

use std::collections::HashMap;
use std::sync::Arc;

use luma_css::Stylesheet;
use luma_dom::{Document, NodeId};
use luma_layout::ImageMap;
use luma_loader::Url;
use luma_style::Viewport;
use luma_text::FontContext;

/// Whether scripting was turned off at run time.
static DISABLED: AtomicBool = AtomicBool::new(false);

/// Turn scripting off for the rest of the process (`--no-script`, or an
/// engine that can't start).
pub fn disable() {
    DISABLED.store(true, Ordering::Relaxed);
}

/// Whether pages run their scripts: the build has an engine and
/// `--no-script` wasn't given.
pub fn enabled() -> bool {
    luma_js::ENGINE.is_some() && !DISABLED.load(Ordering::Relaxed)
}

/// What kind of script a `<script>` element holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A classic script.
    Classic,
    /// A module (`type=module`), run with the modules it imports.
    Module,
    /// An import map (`type=importmap`): JSON that says where bare module
    /// specifiers point.
    ImportMap,
}

/// One script to run.
#[derive(Debug, Clone)]
pub struct Script {
    /// Its source text. `None` for an external module, which the runtime
    /// fetches along with what it imports.
    pub source: Option<String>,
    /// Its URL, or (for an inline classic script) a description of where
    /// in the document it is.
    pub name: String,
    /// Its `<script>` element.
    pub element: NodeId,
    /// What it is.
    pub kind: Kind,
}

/// What a document wants run.
#[derive(Debug, Clone, Default)]
pub struct PageScripts {
    /// Its `<script>` elements' sources, in the order they run.
    pub scripts: Vec<Script>,
    /// Whether any element has an event handler attribute (`onclick`),
    /// which needs a runtime even without a `<script>`.
    pub handlers: bool,
    /// Sources of the modules the page's module scripts import
    /// statically, by URL, fetched ahead so running them doesn't wait.
    pub modules: HashMap<String, String>,
}

impl PageScripts {
    /// Whether the page needs no script runtime at all.
    pub fn is_empty(&self) -> bool {
        self.scripts.is_empty() && !self.handlers
    }
}

/// What layout is computed from, for scripts that ask how the page looks.
pub struct Resources {
    /// The page's stylesheets, as given to style.
    pub sheets: Vec<Stylesheet>,
    /// Its fonts.
    pub fonts: Arc<FontContext>,
    /// Its decoded images.
    pub images: ImageMap,
    /// Light or dark.
    pub color_scheme: luma_style::ColorScheme,
}

/// Whether a `<script type>` names JavaScript to run as a classic script.
fn is_classic(ty: Option<&str>) -> bool {
    let ty = ty.unwrap_or("").trim().to_ascii_lowercase();
    // The essence, without parameters such as `;charset=utf-8`.
    let essence = ty.split(';').next().unwrap_or("").trim();
    matches!(
        essence,
        "" | "text/javascript"
            | "application/javascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "application/ecmascript"
            | "text/jscript"
            | "text/livescript"
            | "javascript"
    )
}

/// Find the scripts of `doc` and fetch the external classic ones
/// (relative to `base`), in parallel. Returns the scripts in the order
/// they run, and warnings for the ones that didn't load. Nothing is
/// collected when scripting is off.
///
/// Scripts that block parsing come first, in document order, then the
/// deferred ones (`defer`, `async`, modules), in document order. Data
/// blocks (`type=application/json`, ...) are skipped, and so are
/// `nomodule` scripts, which are fallbacks for browsers without modules.
pub fn collect(doc: &Document, base: &Url) -> (PageScripts, Vec<String>) {
    let mut warnings = Vec::new();
    if !enabled() {
        return (PageScripts::default(), warnings);
    }
    /// A script element's source: inline text, or a URL to fetch.
    enum Source {
        Inline(String, usize),
        External(Url),
        /// An external module: fetched by the runtime.
        Module(Url),
    }
    struct Found {
        source: Source,
        element: NodeId,
        kind: Kind,
        deferred: bool,
    }
    let mut found = Vec::new();
    let mut handlers = false;
    let mut inline = 0;
    for id in doc.descendants(doc.root()) {
        let Some(element) = doc.element(id) else {
            continue;
        };
        handlers |= element
            .attrs
            .iter()
            .any(|a| a.name.len() > 2 && a.name.starts_with("on"));
        if element.name != "script" {
            continue;
        }
        let ty = element.attr("type").map(|t| t.trim().to_ascii_lowercase());
        let kind = match ty.as_deref() {
            Some("module") => Kind::Module,
            Some("importmap") => Kind::ImportMap,
            ty if is_classic(ty) => Kind::Classic,
            _ => continue,
        };
        if kind == Kind::Classic && element.has_attr("nomodule") {
            continue;
        }
        let src = element.attr("src").filter(|_| kind != Kind::ImportMap);
        let deferred = kind == Kind::Module
            || (src.is_some() && (element.has_attr("defer") || element.has_attr("async")));
        let source = match src {
            Some(src) => match luma_loader::resolve(base, src.trim()) {
                Some(url) if kind == Kind::Module => Source::Module(url),
                Some(url) => Source::External(url),
                None => {
                    warnings.push(format!("script: cannot resolve `{src}`"));
                    continue;
                }
            },
            None => {
                inline += 1;
                let source = doc.text_content(id);
                if source.trim().is_empty() {
                    continue;
                }
                Source::Inline(source, inline)
            }
        };
        found.push(Found {
            source,
            element: id,
            kind,
            deferred,
        });
    }
    // Stable: document order within each group.
    found.sort_by_key(|f| f.deferred);
    let sources = crate::images::parallel_map(&found, |script| {
        let (source, name) = match &script.source {
            Source::Inline(source, _) if script.kind == Kind::Module => {
                (Some(source.clone()), base.to_string())
            }
            Source::Inline(source, n) => {
                (Some(source.clone()), format!("{base} (inline script {n})"))
            }
            Source::Module(url) => (None, url.to_string()),
            Source::External(url) => match luma_loader::load_for(url, base) {
                Ok(resource) => (Some(resource.text().into_owned()), resource.url.to_string()),
                Err(e) => return Err(format!("script {url}: {e}")),
            },
        };
        Ok(Script {
            source,
            name,
            element: script.element,
            kind: script.kind,
        })
    });
    let mut scripts = Vec::new();
    for source in sources {
        match source {
            Ok(script) => scripts.push(script),
            Err(warning) => warnings.push(warning),
        }
    }
    let modules = fetch_module_graph(&scripts, base);
    (
        PageScripts {
            scripts,
            handlers,
            modules,
        },
        warnings,
    )
}

/// Fetch the modules that `scripts`' module scripts import statically,
/// and what those import, level by level and in parallel. Imports are
/// found by scanning ([`luma_js::static_imports`]), so this is a head
/// start, not the last word: the runtime fetches whatever is missing.
/// Bare specifiers (which need the page's import map) are left to it.
fn fetch_module_graph(scripts: &[Script], base: &Url) -> HashMap<String, String> {
    /// A bound on the modules fetched ahead for one page.
    const MAX_MODULES: usize = 512;
    let mut sources: HashMap<String, String> = HashMap::new();
    let targets_of = |source: &str, from: &Url| -> Vec<Url> {
        luma_js::static_imports(source)
            .iter()
            .filter(|s| {
                s.starts_with("./")
                    || s.starts_with("../")
                    || s.starts_with('/')
                    || s.contains("://")
            })
            .filter_map(|s| from.join(s).ok())
            .filter(|u| matches!(u.scheme(), "http" | "https" | "file"))
            .collect()
    };
    let mut wanted: Vec<Url> = Vec::new();
    for script in scripts.iter().filter(|s| s.kind == Kind::Module) {
        match &script.source {
            Some(source) => wanted.extend(targets_of(source, base)),
            None => wanted.extend(Url::parse(&script.name)),
        }
    }
    while !wanted.is_empty() && sources.len() < MAX_MODULES {
        wanted.sort();
        wanted.dedup();
        wanted.retain(|u| !sources.contains_key(u.as_str()));
        wanted.truncate(MAX_MODULES - sources.len());
        let fetched = crate::images::parallel_map(&wanted, |url| {
            luma_loader::load_for(url, base)
                .ok()
                .map(|r| r.text().into_owned())
        });
        let mut next = Vec::new();
        for (url, text) in wanted.iter().zip(fetched) {
            // A module that didn't load is the runtime's to report.
            let Some(text) = text else {
                continue;
            };
            next.extend(targets_of(&text, url));
            sources.insert(url.to_string(), text);
        }
        wanted = next;
    }
    sources
}

/// Run `page`'s scripts against `doc` and fire its load events. Returns
/// the runtime, for the page's events and timers, or `None` if the page
/// has no script or the engine can't start (which is reported).
pub fn start(
    doc: &mut Document,
    url: &Url,
    viewport: Viewport,
    page: &PageScripts,
    resources: Resources,
) -> Option<luma_js::Runtime> {
    if page.is_empty() || !enabled() {
        return None;
    }
    let mut runtime = match luma_js::Runtime::new(url.as_str(), (viewport.width, viewport.height)) {
        Ok(runtime) => runtime,
        Err(e) => {
            // Say so once, and show pages as without script (`<noscript>`
            // included) from here on.
            eprintln!("luma: warning: scripts not run: {e}");
            disable();
            return None;
        }
    };
    runtime.preload_modules(page.modules.clone());
    runtime.set_color_scheme(resources.color_scheme);
    runtime.set_resources(resources.sheets, resources.fonts, resources.images);
    // A script the page runs doesn't run again if a script moves it.
    for script in &page.scripts {
        runtime.mark_script_started(script.element);
    }
    for script in &page.scripts {
        match (script.kind, &script.source) {
            (Kind::ImportMap, Some(json)) => runtime.add_import_map(doc, json),
            (Kind::Module, source) => runtime.run_module(doc, source.as_deref(), &script.name),
            (Kind::Classic, Some(source)) => {
                runtime.run_script_element(doc, script.element, source, &script.name);
            }
            _ => {}
        }
    }
    runtime.finish_loading(doc);
    Some(runtime)
}

/// Run timers on a virtual clock up to `seconds` after the page started,
/// for renders and dumps (`--time`): each timer runs at the moment it is
/// due, without waiting. Requests the scripts make are waited for (in real
/// time, up to [`IO_BUDGET`] in all), since what they fetch is usually
/// what the page shows.
pub fn run_timers_until(runtime: &mut luma_js::Runtime, doc: &mut Document, seconds: f32) {
    /// A bound on rounds, for pages whose timers keep rescheduling.
    const MAX_ROUNDS: usize = 10_000;
    let limit = f64::from(seconds) * 1000.0;
    let started = std::time::Instant::now();
    let mut now = 0.0;
    for _ in 0..MAX_ROUNDS {
        let next = runtime.run_timers(doc, now);
        if runtime.has_pending_io() && started.elapsed() < IO_BUDGET {
            runtime.deliver_io(doc, Some(std::time::Duration::from_millis(250)));
            continue;
        }
        match next {
            Some(next) if next <= limit => now = next.max(now),
            _ => break,
        }
    }
}

/// How long a render waits for scripts' requests.
pub const IO_BUDGET: std::time::Duration = std::time::Duration::from_secs(15);

/// Print what scripts wrote to the console since the last call, on stderr
/// if `show`; otherwise discard it.
pub fn flush_console(runtime: &mut luma_js::Runtime, show: bool) {
    for message in runtime.take_messages() {
        if show {
            let label = match message.level {
                luma_js::Level::Log => "console",
                luma_js::Level::Warn => "console warning",
                luma_js::Level::Error => "console error",
            };
            eprintln!("luma: {label}: {}", message.text);
        }
    }
}

/// With script, what `<noscript>` holds is text, not elements: take out
/// the ones that would act on the rest of the page.
pub fn drop_noscript_styles(doc: &mut Document) {
    if !enabled() {
        return;
    }
    let acting: Vec<NodeId> = doc
        .descendants(doc.root())
        .filter(|&n| {
            doc.element(n)
                .is_some_and(|e| matches!(e.name.as_str(), "style" | "link" | "meta" | "base"))
                && doc
                    .ancestors(n)
                    .any(|a| doc.element(a).is_some_and(|e| e.name == "noscript"))
        })
        .collect();
    for node in acting {
        doc.detach(node);
    }
}

/// With script, `<noscript>` content is not shown
/// ([HTML §4.12.2][noscript]). The parser keeps it as elements either
/// way, so this hides it; `None` when scripting is off.
///
/// [noscript]: https://html.spec.whatwg.org/multipage/scripting.html#the-noscript-element
pub fn noscript_sheet() -> Option<Stylesheet> {
    enabled().then(|| luma_css::parse_stylesheet("noscript { display: none !important }"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noscript_styles_do_not_apply_with_script() {
        let mut doc = luma_html::parse(
            "<noscript><style>body { display: none }</style><p>x</p></noscript><style>a {}</style>",
        );
        drop_noscript_styles(&mut doc);
        let count = |name: &str| {
            doc.descendants(doc.root())
                .filter(|&n| doc.element(n).is_some_and(|e| e.name == name))
                .count()
        };
        assert_eq!((count("style"), count("p")), (1, 1));
    }

    #[test]
    fn only_javascript_types_are_classic_scripts() {
        for ty in [
            None,
            Some(""),
            Some("text/javascript"),
            Some(" Text/JavaScript; charset=utf-8 "),
            Some("application/javascript"),
        ] {
            assert!(is_classic(ty), "{ty:?}");
        }
        for ty in [
            Some("module"),
            Some("application/json"),
            Some("application/ld+json"),
            Some("text/template"),
            Some("importmap"),
        ] {
            assert!(!is_classic(ty), "{ty:?}");
        }
    }

    #[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
    #[test]
    fn scripts_are_collected_in_document_order() {
        let doc = luma_html::parse(
            "<script>var a = 1;</script><script type='application/json'>{}</script>\
             <script type=module>import x from 'y'</script><script>  </script>\
             <p onclick='go()'><script>var b = 2;</script>",
        );
        let base = Url::parse("file:///dir/page.html").unwrap();
        let (page, warnings) = collect(&doc, &base);
        let sources: Vec<&str> = page
            .scripts
            .iter()
            .map(|s| s.source.as_deref().unwrap_or(""))
            .collect();
        // The module is deferred to after the classic scripts.
        assert_eq!(sources, ["var a = 1;", "var b = 2;", "import x from 'y'"]);
        assert_eq!(
            page.scripts[1].name,
            "file:///dir/page.html (inline script 4)"
        );
        assert_eq!(page.scripts[2].kind, Kind::Module);
        assert!(page.handlers);
        assert_eq!(warnings, Vec::<String>::new());
        assert!(collect(&luma_html::parse("<p>plain"), &base).0.is_empty());
    }

    #[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
    #[test]
    fn timers_run_on_a_virtual_clock() {
        let url = Url::parse("file:///page.html").unwrap();
        let mut doc = luma_html::parse(
            "<p id=p>0</p><script>var n = 0; setInterval(function () {
               document.getElementById('p').firstChild.data = ++n;
             }, 100);</script>",
        );
        let page = collect(&doc, &url).0;
        let resources = Resources {
            sheets: Vec::new(),
            fonts: Arc::new(FontContext::new()),
            images: ImageMap::new(),
            color_scheme: luma_style::ColorScheme::Light,
        };
        let mut runtime = start(&mut doc, &url, Viewport::default(), &page, resources).unwrap();
        run_timers_until(&mut runtime, &mut doc, 0.35);
        let p = doc
            .descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.name == "p"))
            .unwrap();
        assert_eq!(doc.text_content(p), "3");
    }
}
