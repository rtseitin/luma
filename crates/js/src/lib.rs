//! JavaScript for Luma: page scripts, the DOM they see, and the engine
//! that runs them.
//!
//! # Shape
//!
//! ```text
//!   page scripts
//!        │ run in
//!   ┌────▼─────────────────────────────┐
//!   │ Engine (V8, or Luma's own)       │  src/engine/: eval + one host function
//!   │   prelude.js: document, Element, │  the DOM API, in JavaScript
//!   │   events, timers, console        │
//!   └────┬─────────────────────────────┘
//!        │ __luma_host(op, ...args)
//!   ┌────▼─────────────────────────────┐
//!   │ DomHost                          │  src/host.rs: checked operations on
//!   │   luma_dom::Document             │  the document arena,
//!   │   View                           │  src/view.rs: style and layout queries,
//!   │   Fetch                          │  src/net.rs: requests, same-origin policy
//!   └──────────────────────────────────┘
//! ```
//!
//! The engine is a build-time choice (see `src/engine/mod.rs` and
//! [`ENGINE`]). It is kept small on purpose: an [`Engine`] evaluates
//! source text and exposes a single host function taking and returning
//! plain [`Value`]s. The whole DOM API ([DOM Standard][dom], the parts of
//! [HTML][html] scripts lean on) is written once, in JavaScript, on top of
//! that function, so it is the same under every engine.
//!
//! [`Runtime`] is what a page uses: it runs the page's scripts against its
//! [`Document`], delivers events, and runs timers.
//!
//! # Tolerance
//!
//! A script can fail; a page can't. Syntax errors, uncaught exceptions and
//! runaway loops end that script (or that callback) and are reported as
//! console messages; everything else carries on. Host operations validate
//! every argument, so no script can panic the engine or corrupt the tree.
//!
//! [dom]: https://dom.spec.whatwg.org/
//! [html]: https://html.spec.whatwg.org/multipage/webappapis.html

mod engine;
mod host;
mod net;
mod view;

use std::fmt;

use luma_dom::{Document, NodeId};

pub use host::{ConsoleMessage, Level};
pub use view::computed_value;

use engine::Selected;
use host::DomHost;

/// A value that crosses between a script and the host.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// A boolean.
    Bool(bool),
    /// A number.
    Number(f64),
    /// A string.
    String(String),
    /// An array of values.
    List(Vec<Value>),
}

/// A script that did not run to completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptError {
    /// What went wrong, e.g. `Uncaught ReferenceError: x is not defined`.
    pub message: String,
    /// The script it happened in (a URL, or a description).
    pub script: String,
    /// The line it happened on, from 1, if known.
    pub line: Option<usize>,
}

impl ScriptError {
    /// An error of the engine itself rather than of a script.
    pub fn engine(message: &str) -> Self {
        ScriptError {
            message: message.to_owned(),
            script: String::new(),
            line: None,
        }
    }
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.script.as_str(), self.line) {
            ("", _) => write!(f, "{}", self.message),
            (script, Some(line)) => write!(f, "{script}:{line}: {}", self.message),
            (script, None) => write!(f, "{script}: {}", self.message),
        }
    }
}

impl std::error::Error for ScriptError {}

/// What an engine's scripts can call: the embedder's side of
/// `__luma_host(op, ...args)`.
pub trait Host: 'static {
    /// Perform operation `op`. An `Err` becomes an exception in the
    /// calling script.
    fn call(&mut self, op: &str, args: &[Value]) -> Result<Value, String>;
}

/// A JavaScript engine, as much of one as Luma needs.
///
/// Implementations live in `src/engine/`; `engine/luma.rs` describes the
/// contract in full.
pub trait Engine<H: Host>: Sized {
    /// The engine's name, or `None` for the absence of one.
    const NAME: Option<&'static str>;

    /// Create an engine with one global scope, in which the function
    /// `__luma_host(op, ...args)` calls `host`.
    fn new(host: H) -> Result<Self, ScriptError>;

    /// Run `source` as a classic script named `name` and return its
    /// completion value.
    fn eval(&mut self, source: &str, name: &str) -> Result<Value, ScriptError>;

    /// Run `source` as a module at `url`, with the modules it imports.
    /// The engine resolves each import specifier with the host operation
    /// `module_resolve(specifier, referrer_url)` and fetches each module
    /// with `module_source(url)` (or several at once with
    /// `module_sources(url, ...)`, which returns a list). `source` is
    /// `None` for a module to fetch.
    fn eval_module(&mut self, source: Option<&str>, url: &str) -> Result<(), ScriptError> {
        let _ = source;
        Err(ScriptError {
            message: "modules are not supported by this engine".to_owned(),
            script: url.to_owned(),
            line: None,
        })
    }

    /// The host given to [`Engine::new`].
    fn host(&mut self) -> &mut H;
}

/// The name of the engine this build runs scripts with (`"v8"` or
/// `"luma"`), or `None` if it was built without one.
pub const ENGINE: Option<&str> = <Selected<DomHost> as Engine<DomHost>>::NAME;

/// One page's script environment: a global scope with the DOM in it.
///
/// The runtime doesn't own the document. Each method that runs script
/// borrows it for the duration, so the page stays its owner.
///
/// A thread can have one runtime at a time: drop a page's runtime before
/// making the next page's. [`Runtime::new`] fails otherwise (see
/// `src/engine/v8.rs` for why).
pub struct Runtime {
    engine: Selected<DomHost>,
}

impl Runtime {
    /// A fresh global scope for the document at `url`, shown in a
    /// `viewport` of `(width, height)` CSS pixels. Fails if the build has
    /// no engine or the engine can't start.
    pub fn new(url: &str, viewport: (f32, f32)) -> Result<Self, ScriptError> {
        Self::with_engine(Selected::new(DomHost::new(url, viewport))?)
    }

    fn with_engine(mut engine: Selected<DomHost>) -> Result<Self, ScriptError> {
        engine.eval(include_str!("prelude.js"), "luma:prelude")?;
        Ok(Runtime { engine })
    }

    /// Evaluate with `doc` lent to the host.
    fn eval(&mut self, doc: &mut Document, source: &str, name: &str) -> Option<Value> {
        self.engine.host().view.begin_task();
        self.engine.host().take_document(doc);
        let result = self.engine.eval(source, name);
        let host = self.engine.host();
        *doc = std::mem::take(&mut host.doc);
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                host.messages.push(ConsoleMessage {
                    level: Level::Error,
                    text: error.to_string(),
                });
                None
            }
        }
    }

    /// Run a page script. `name` is its URL or a description, for error
    /// messages. A script that fails is reported to the console.
    pub fn run_script(&mut self, doc: &mut Document, source: &str, name: &str) {
        self.eval(doc, source, name);
    }

    /// [`Runtime::run_script`] for the `<script>` element `element`,
    /// which is `document.currentScript` while it runs.
    pub fn run_script_element(
        &mut self,
        doc: &mut Document,
        element: NodeId,
        source: &str,
        name: &str,
    ) {
        let host = self.engine.host();
        host.started_scripts.insert(element);
        host.current_script = Some(element);
        self.eval(doc, source, name);
        self.engine.host().current_script = None;
    }

    /// Run a module script and the modules it imports, which are fetched
    /// as needed. `source` is the text of an inline module at `url` (the
    /// document's URL); `None` fetches the module from `url`.
    pub fn run_module(&mut self, doc: &mut Document, source: Option<&str>, url: &str) {
        self.engine.host().view.begin_task();
        self.engine.host().take_document(doc);
        let result = self.engine.eval_module(source, url);
        let host = self.engine.host();
        *doc = std::mem::take(&mut host.doc);
        if let Err(error) = result {
            host.messages.push(ConsoleMessage {
                level: Level::Error,
                text: error.to_string(),
            });
        }
    }

    /// Give the runtime module sources that were fetched ahead of time
    /// (by URL), so running the modules doesn't wait for the network.
    pub fn preload_modules(&mut self, sources: std::collections::HashMap<String, String>) {
        self.engine.host().module_cache.extend(sources);
    }

    /// Note that `element` is a `<script>` the page has dealt with (run,
    /// or skipped), so it doesn't run if a script moves it.
    pub fn mark_script_started(&mut self, element: NodeId) {
        self.engine.host().started_scripts.insert(element);
    }

    /// Register a `<script type=importmap>`'s JSON text.
    pub fn add_import_map(&mut self, doc: &mut Document, json: &str) {
        let call = format!("__luma.importMap({})", quote(json));
        self.eval(doc, &call, "luma:importmap");
    }

    /// Give scripts' style and geometry queries what layout is computed
    /// from: the page's stylesheets, fonts and decoded images.
    pub fn set_resources(
        &mut self,
        sheets: Vec<luma_css::Stylesheet>,
        fonts: std::sync::Arc<luma_text::FontContext>,
        images: luma_layout::ImageMap,
    ) {
        self.engine.host().view.set_resources(sheets, fonts, images);
    }

    /// Give scripts the page's own layout of the document as it is now
    /// (the styles and boxes it just computed to draw), so that geometry
    /// and style queries, and the intersection and resize observers, are
    /// answered from it rather than from a second layout.
    pub fn adopt_layout(&mut self, styles: luma_style::StyleMap, tree: luma_layout::LayoutTree) {
        let host = self.engine.host();
        host.view.adopt(host.version, styles, tree);
    }

    /// The colour scheme `prefers-color-scheme` queries see.
    pub fn set_color_scheme(&mut self, scheme: luma_style::ColorScheme) {
        let view = &mut self.engine.host().view;
        view.color_scheme = scheme;
        view.invalidate();
    }

    /// The viewport was resized: update `innerWidth` and friends, and fire
    /// `resize` and media query change events.
    pub fn resize(&mut self, doc: &mut Document, viewport: (f32, f32)) {
        self.set_viewport(viewport);
        self.eval(doc, "__luma.resized()", "luma:resize");
    }

    /// The user scrolled the viewport to `position`: update `scrollY` and
    /// friends, and fire `scroll`.
    pub fn scrolled(&mut self, doc: &mut Document, position: (f32, f32)) {
        let host = self.engine.host();
        if host.view.scroll == position {
            return;
        }
        host.view.scroll = position;
        self.eval(doc, "__luma.scrolled()", "luma:scroll");
    }

    /// Where a script scrolled the viewport to (`scrollTo`) since the
    /// last call, if it did.
    pub fn take_scroll(&mut self) -> Option<(f32, f32)> {
        let host = self.engine.host();
        std::mem::take(&mut host.scrolled).then_some(host.view.scroll)
    }

    /// The elements scripts scrolled (`scrollLeft = ...`) since the last
    /// call, with the offsets they asked for.
    pub fn take_element_scrolls(&mut self) -> Vec<(NodeId, f32, f32)> {
        std::mem::take(&mut self.engine.host().element_scrolls)
    }

    /// Tell scripts how far `element`'s contents are scrolled, without an
    /// event (after the page carried out a scroll they asked for).
    pub fn set_element_scroll(&mut self, element: NodeId, offset: (f32, f32)) {
        self.engine.host().view.set_element_scroll(element, offset);
    }

    /// How far scripts have scrolled elements' contents, for a caller
    /// that lays the page out itself (a render) to apply.
    pub fn element_scroll_offsets(&mut self) -> Vec<(NodeId, (f32, f32))> {
        self.engine
            .host()
            .view
            .element_scroll
            .iter()
            .map(|(&node, &offset)| (node, offset))
            .collect()
    }

    /// The user scrolled `element`'s contents to `offset`: update its
    /// `scrollLeft` and `scrollTop`, and fire `scroll` on it.
    pub fn element_scrolled(&mut self, doc: &mut Document, element: NodeId, offset: (f32, f32)) {
        self.set_element_scroll(element, offset);
        let call = format!("__luma.elementScrolled({})", element.index());
        self.eval(doc, &call, "luma:scroll");
    }

    /// The document's new URL, if a script changed it
    /// (`history.pushState`) since the last call.
    pub fn take_url_change(&mut self) -> Option<String> {
        let host = self.engine.host();
        std::mem::take(&mut host.url_changed).then(|| host.url.clone())
    }

    /// Deliver a key event of `kind` (`keydown`, `keyup`) for `key` (a
    /// [`KeyboardEvent.key`][key] value) to `target`. Returns `false` if
    /// a listener cancelled it.
    ///
    /// [key]: https://w3c.github.io/uievents-key/
    pub fn key_event(&mut self, doc: &mut Document, target: NodeId, kind: &str, key: &str) -> bool {
        let call = format!(
            "__luma.key({}, {}, {})",
            target.index(),
            quote(kind),
            quote(key)
        );
        !matches!(
            self.eval(doc, &call, "luma:event"),
            Some(Value::Bool(false))
        )
    }

    /// Whether requests made by scripts are still in flight.
    pub fn has_pending_io(&mut self) -> bool {
        self.engine.host().pending_fetches > 0
    }

    /// Hand finished requests to the scripts waiting for them. With
    /// `wait`, block up to that long for one to finish if any is in
    /// flight. Returns whether any was delivered.
    pub fn deliver_io(&mut self, doc: &mut Document, wait: Option<std::time::Duration>) -> bool {
        let finished = self.engine.host().finished_fetches(wait);
        for id in &finished {
            self.eval(doc, &format!("__luma.io({id})"), "luma:io");
        }
        !finished.is_empty()
    }

    /// The document is parsed and its scripts have run: fire
    /// `DOMContentLoaded` and `load`.
    pub fn finish_loading(&mut self, doc: &mut Document) {
        self.eval(doc, "__luma.finish()", "luma:load");
    }

    /// Deliver a user event of `kind` (`click`, `input`, `change`,
    /// `submit`) to `target`. `at` is the pointer's viewport position.
    /// Returns `false` if a listener cancelled the event's default action.
    pub fn dispatch_event(
        &mut self,
        doc: &mut Document,
        target: NodeId,
        kind: &str,
        at: (f32, f32),
    ) -> bool {
        // `kind` comes from the browser, but quote it all the same.
        let kind: String = kind.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        let call = format!(
            "__luma.dispatch({}, '{kind}', {}, {})",
            target.index(),
            finite(at.0),
            finite(at.1)
        );
        !matches!(
            self.eval(doc, &call, "luma:event"),
            Some(Value::Bool(false))
        )
    }

    /// Run the timers (`setTimeout`, `setInterval`,
    /// `requestAnimationFrame`) due `now` milliseconds after the page
    /// started. Returns when the next one is due, if any is pending.
    pub fn run_timers(&mut self, doc: &mut Document, now: f64) -> Option<f64> {
        self.deliver_io(doc, None);
        let call = format!(
            "__luma.runTimers({})",
            if now.is_finite() { now } else { 0.0 }
        );
        match self.eval(doc, &call, "luma:timers") {
            Some(Value::Number(next)) if next >= 0.0 => Some(next),
            _ => None,
        }
    }

    /// Whether scripts changed the document since the last call.
    pub fn take_changed(&mut self) -> bool {
        self.take_changes().is_some()
    }

    /// What scripts changed in the document since the last call: `None`
    /// for nothing; otherwise, if only `style` attributes changed, those
    /// elements with each one's attribute as it was before (so the caller
    /// can restyle just them), or an empty list for any other change.
    pub fn take_changes(&mut self) -> Option<Vec<(NodeId, Option<String>)>> {
        let host = self.engine.host();
        let changed = std::mem::take(&mut host.changed);
        let styles = host.style_changes.replace(Vec::new());
        changed.then(|| styles.unwrap_or_default())
    }

    /// Console output (and uncaught errors) since the last call.
    pub fn take_messages(&mut self) -> Vec<ConsoleMessage> {
        std::mem::take(&mut self.engine.host().messages)
    }

    /// The URL a script asked to navigate to (`location.href = ...`)
    /// since the last call, resolved against the document's.
    pub fn take_navigation(&mut self) -> Option<String> {
        self.engine.host().navigation.take()
    }

    /// Tell scripts the viewport's new size (`innerWidth`, `innerHeight`)
    /// without firing events.
    pub fn set_viewport(&mut self, viewport: (f32, f32)) {
        let host = self.engine.host();
        host.viewport = viewport;
        host.view.viewport = luma_style::Viewport {
            width: viewport.0,
            height: viewport.1,
        };
        host.view.invalidate();
    }
}

/// The specifiers of the modules `source` (a module's text) imports
/// statically: `import ... from "x"`, `import "x"`, `export ... from "x"`.
///
/// This is a scan, not a parse, for fetching a module graph before an
/// engine sees it: it can miss an import or report text that only looks
/// like one (in a string, say). Either is harmless: the engine fetches
/// what is missing and ignores what it doesn't ask for. Dynamic
/// `import()` is left out on purpose, since it may never run.
pub fn static_imports(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut found: Vec<String> = Vec::new();
    for keyword in ["from", "import"] {
        let mut at = 0;
        while let Some(offset) = source[at..].find(keyword) {
            let start = at + offset;
            at = start + keyword.len();
            // A whole word.
            let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
            if start > 0 && (is_word(bytes[start - 1]) || bytes[start - 1] == b'.') {
                continue;
            }
            let mut i = at;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let Some(&quote) = bytes.get(i).filter(|b| matches!(b, b'"' | b'\'')) else {
                continue;
            };
            let rest = &source[i + 1..];
            let Some(end) = rest.find(quote as char) else {
                continue;
            };
            let specifier = &rest[..end];
            if specifier.is_empty()
                || specifier.len() > 512
                || specifier.contains(['\n', '\\', ' '])
                || found.iter().any(|f| f == specifier)
            {
                continue;
            }
            found.push(specifier.to_owned());
        }
    }
    found
}

/// `text` as a JavaScript string literal.
fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn finite(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

impl fmt::Debug for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Runtime").field("engine", &ENGINE).finish()
    }
}

// These tests are the engine conformance suite: they use only `Runtime`,
// so they run against whichever engine the build selects. With
// `luma-engine` they are ignored until that engine exists; run them with
// `-- --ignored` to see how far it has come.
#[cfg(all(test, any(feature = "v8", feature = "luma-engine")))]
mod tests {
    use super::*;

    struct Page {
        doc: Document,
        js: Runtime,
    }

    fn page(html: &str) -> Page {
        Page {
            doc: luma_html::parse(html),
            js: Runtime::new("https://example.com/dir/page.html", (800.0, 600.0)).unwrap(),
        }
    }

    impl Page {
        fn run(&mut self, source: &str) -> &mut Self {
            self.js.run_script(&mut self.doc, source, "test.js");
            self
        }

        /// Console output so far, one message per line.
        fn console(&mut self) -> String {
            let lines: Vec<String> = self
                .js
                .take_messages()
                .into_iter()
                .map(|m| match m.level {
                    Level::Log => m.text,
                    Level::Warn => format!("warn: {}", m.text),
                    Level::Error => format!("error: {}", m.text),
                })
                .collect();
            lines.join("\n")
        }

        /// Run `source` and return what it logged.
        fn log(&mut self, source: &str) -> String {
            self.run(source).console()
        }

        fn find(&self, selector: &str) -> NodeId {
            let selectors = luma_css::parse_selector_list(selector).unwrap();
            self.doc
                .descendants(self.doc.root())
                .find(|&n| {
                    self.doc.get(n).is_element()
                        && selectors
                            .iter()
                            .any(|s| luma_style::matches_selector(&self.doc, n, s))
                })
                .unwrap()
        }

        fn body(&self) -> String {
            let mut host = DomHost::new("about:blank", (0.0, 0.0));
            host.doc = self.doc.clone();
            let body = self.find("body");
            match host.call(
                "html",
                &[Value::Number(body.index() as f64), Value::Bool(false)],
            ) {
                Ok(Value::String(html)) => html,
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn static_imports_are_found_by_scanning() {
        let source = "import a from './a.js';import{b as c}from\"../b.mjs\";\n\
                      import './side.js'; export * from '/abs.js';\n\
                      const lazy = () => import('./lazy.js');\n\
                      transform.from('x'); import a2 from './a.js';";
        assert_eq!(
            static_imports(source),
            ["./a.js", "../b.mjs", "/abs.js", "./side.js"]
        );
        assert!(static_imports("let x = 1;").is_empty());
    }

    #[test]
    fn the_build_names_its_engine() {
        let expected = if cfg!(feature = "luma-engine") {
            "luma"
        } else {
            "v8"
        };
        assert_eq!(ENGINE, Some(expected));
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn a_page_out_of_memory_stops_and_the_next_one_runs() {
        let mut p = page("<p>x");
        let out = p.log("var a = []; while (true) a.push(new Array(1e5).fill(1.1));");
        assert!(out.contains("ran out of memory"), "{out}");
        assert_eq!(p.log("console.log('again')"), "");
        drop(p);
        assert_eq!(page("<p>x").log("console.log('next')"), "next");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn scripts_read_the_document() {
        let mut p = page("<title> A  page </title><div id=a class='x y'><p>one<p>two</div>");
        assert_eq!(
            p.log(
                "var a = document.getElementById('a');
                 console.log(document.title, a.tagName, a.className, a.children.length);
                 console.log(a.firstElementChild.textContent, a.lastChild.nodeName);
                 console.log(document.querySelectorAll('p').length,
                             document.querySelector('.y > p + p').textContent);
                 console.log(a.parentNode === document.body, a === document.querySelector('#a'));
                 console.log(document.documentElement.tagName, document.body.isConnected,
                             document.createElement('i').isConnected);
                 console.log(a instanceof HTMLElement, a instanceof Node, document.nodeType);"
            ),
            "A page DIV x y 2\none P\n2 two\ntrue true\nHTML true false\ntrue true 9"
        );
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn scripts_change_the_document() {
        let mut p = page("<ul id=list><li>a</li></ul>");
        assert!(!p.js.take_changed());
        p.run(
            "var list = document.getElementById('list');
             var li = document.createElement('li');
             li.textContent = 'b <';
             li.setAttribute('data-n', 2);
             list.appendChild(li);
             list.insertBefore(document.createElement('hr'), list.firstChild);
             list.firstElementChild.nextElementSibling.remove();
             list.append('tail', document.createComment('c'));
             list.classList.add('on', 'big');
             list.classList.toggle('big');
             list.style.backgroundColor = 'red';
             list.style.setProperty('margin-top', '2px');
             list.style.display = '';",
        );
        assert_eq!(p.console(), "");
        assert!(p.js.take_changed());
        assert!(!p.js.take_changed());
        assert_eq!(
            p.body(),
            "<ul id=\"list\" class=\"on\" style=\"background-color: red; margin-top: 2px\">\
             <hr><li data-n=\"2\">b &lt;</li>tail<!--c--></ul>"
        );
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn inner_html_parses_and_serialises() {
        let mut p = page("<div id=a></div>");
        assert_eq!(
            p.log(
                "var a = document.getElementById('a');
                 a.innerHTML = '<p class=x>hi <b>there</b></p><input value=1>';
                 console.log(a.innerHTML);
                 console.log(a.querySelector('b').outerHTML, a.lastChild.value);
                 a.firstChild.insertAdjacentHTML('afterend', '<i>mid</i>');
                 var copy = a.cloneNode(true);
                 copy.querySelector('i').textContent = 'copy';
                 console.log(a.children.length, a.children[1].textContent, copy.children[1].textContent);"
            ),
            "<p class=\"x\">hi <b>there</b></p><input value=\"1\">\n<b>there</b> 1\n3 mid copy"
        );
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn fragments_move_their_children() {
        let mut p = page("<div id=a></div>");
        p.run(
            "var f = document.createDocumentFragment();
             f.appendChild(document.createElement('b'));
             f.append('x');
             document.getElementById('a').appendChild(f);
             console.log(f.nodeType, f.childNodes.length);",
        );
        assert_eq!(p.console(), "11 0");
        assert_eq!(p.body(), "<div id=\"a\"><b></b>x</div>");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn ids_are_globals_and_objects_name_their_class() {
        let mut p = page("<div id=box></div>");
        p.run("console.log(box.id, window.box === box, typeof nothing, 'box' in window);");
        p.run(
            "var box = 1; console.log(box, window instanceof Window);
             console.log([window, document.body, location, new Event('x'), {}, [], new Date()]
               .map(function (v) { return Object.prototype.toString.call(v).slice(8, -1); }).join());",
        );
        assert_eq!(
            p.console(),
            "box true undefined true\n1 true\n\
             Window,HTMLBodyElement,Location,Event,Object,Array,Date"
        );
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn templates_keep_comments_and_table_parts() {
        let mut p = page("");
        p.run(
            "var t = document.createElement('template');
             t.innerHTML = '<!----> <!----> <p>x</p>';
             console.log(t.content.childNodes.length, t.content.firstChild.nextElementSibling.localName);
             t.innerHTML = '<!--a--><tr><td>1</td></tr>';
             console.log(t.innerHTML);
             t.innerHTML = '<td>2</td>';
             console.log(t.innerHTML);",
        );
        assert_eq!(p.console(), "5 p\n<!--a--><tr><td>1</td></tr>\n<td>2</td>");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn properties_belong_to_the_elements_that_have_them() {
        let mut p = page("<div id=a onclick=\"window.hit = event.type\"></div>");
        p.run(
            "customElements.define('x-y', class extends HTMLElement {});
             var x = document.createElement('x-y'), kept = { k: 1 };
             x.content = kept;
             var a = document.getElementById('a');
             a.click();
             console.log(x.content === kept, 'value' in a, 'value' in document.createElement('input'),
               'oninput' in a, 'onfocusin' in window, typeof a.onclick, window.hit, a.attributes.id.value);
             var s = document.createElement('select');
             s.add(new Option('one', '1'));
             console.log(s.innerHTML);",
        );
        assert_eq!(
            p.console(),
            "true false true true false function click a\n<option value=\"1\">one</option>"
        );
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn streams_deliver_chunks_in_order() {
        let mut p = page("");
        p.run(
            "var c, s = new ReadableStream({ start: function (x) { c = x; x.enqueue(1); } });
             var b = s.tee(), seen = [];
             async function drain(s) { for await (var v of s) seen.push(v); seen.push('end'); }
             Promise.all(b.map(drain)).then(function () { console.log(seen.join()); });
             c.enqueue(2);
             c.close();
             new Response('hi').body.getReader().read()
               .then(function (r) { console.log(r.value.length, r.done); });",
        );
        assert_eq!(p.console(), "2 false\n1,1,2,2,end,end");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn errors_are_reported_and_later_scripts_still_run() {
        let mut p = page("<p>");
        p.run("var n = 1;\nmissing();");
        p.run("this is not javascript");
        p.run("document.body.appendChild(document.body)");
        p.run("document.querySelector('p >')");
        p.run("n += 1; console.log('still here', n)");
        let console = p.console();
        let lines: Vec<&str> = console.lines().collect();
        assert_eq!(lines.len(), 5, "{console}");
        assert_eq!(
            lines[0],
            "error: test.js:2: Uncaught ReferenceError: missing is not defined (at test.js:2:1)"
        );
        assert!(lines[1].contains("SyntaxError"), "{console}");
        assert!(lines[2].contains("HierarchyRequestError"), "{console}");
        assert!(lines[3].contains("not a valid selector"), "{console}");
        assert_eq!(lines[4], "still here 2");
        assert_eq!(p.body(), "<p></p>");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn events_capture_bubble_and_cancel() {
        let mut p = page(
            "<div id=outer><a id=link href='/x' onclick='console.log(\"attr\", event.type)'>go</a></div>",
        );
        p.run(
            "var outer = document.getElementById('outer'), link = document.getElementById('link');
             outer.addEventListener('click', function (e) { console.log('capture', e.eventPhase); }, true);
             outer.addEventListener('click', function (e) {
               console.log('bubble', e.target.id, this.id, e.clientX);
             });
             link.addEventListener('click', function (e) { console.log('target'); throw new Error('boom'); });
             link.addEventListener('click', function (e) { e.preventDefault(); }, { once: true });
             window.addEventListener('click', function (e) { console.log('window'); });",
        );
        let link = p.find("#link");
        assert!(!p.js.dispatch_event(&mut p.doc, link, "click", (7.0, 9.0)));
        let console = p.console();
        let lines: Vec<&str> = console.lines().collect();
        assert_eq!(lines[0], "capture 1");
        assert_eq!(lines[1], "attr click");
        assert_eq!(lines[2], "target");
        assert!(
            lines[3].starts_with("error: Uncaught Error: boom"),
            "{console}"
        );
        assert_eq!(&lines[lines.len() - 2..], ["bubble link outer 7", "window"]);
        // The `once` listener is gone, so the second click goes through.
        assert!(p.js.dispatch_event(&mut p.doc, link, "click", (0.0, 0.0)));
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn loading_fires_its_events_in_order() {
        let mut p = page("<p>");
        p.run(
            "console.log(document.readyState);
             document.addEventListener('DOMContentLoaded', function () {
               console.log('dom', document.readyState);
             });
             window.onload = function () { console.log('load', document.readyState); };",
        );
        p.js.finish_loading(&mut p.doc);
        assert_eq!(p.console(), "loading\ndom interactive\nload complete");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn timers_run_when_they_are_due() {
        let mut p = page("<p id=p>");
        p.run(
            "setTimeout(function (a, b) { console.log('late', a, b, performance.now()); }, 50, 1, 2);
             setTimeout(function () { console.log('soon'); document.getElementById('p').textContent = 'x'; }, 0);
             var n = 0, id = setInterval(function () {
               console.log('tick', ++n);
               if (n === 2) clearInterval(id);
             }, 20);
             clearTimeout(setTimeout(function () { console.log('never'); }, 10));
             requestAnimationFrame(function (t) { console.log('frame', t); });",
        );
        assert_eq!(p.console(), "");
        let mut now = 0.0;
        let mut log = Vec::new();
        while let Some(next) = p.js.run_timers(&mut p.doc, now) {
            log.push(format!("@{now}: {}", p.console().replace('\n', ", ")));
            now = next;
        }
        log.push(format!("@{now}: {}", p.console().replace('\n', ", ")));
        assert_eq!(
            log,
            [
                "@0: soon",
                "@16: frame 16",
                "@20: tick 1",
                "@40: tick 2",
                "@50: late 1 2 50"
            ]
        );
        assert!(p.js.take_changed());
        assert_eq!(p.body(), "<p id=\"p\">x</p>");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn promises_settle_after_the_script() {
        let mut p = page("<script id=s></script>");
        // A rejection nothing handles is reported; a handled one is not.
        let console = p.log(
            "Promise.reject(new Error('nobody listens'));
             Promise.reject(new Error('caught')).catch(function () {});
             var s = document.getElementById('s');
             s.innerHTML = 'for (var i = 0; i < 2; i++) { if (i > 0) console.log(i); }';
             console.log(s.text.length, s.childNodes.length, s.firstChild.nodeType);",
        );
        let lines: Vec<&str> = console.lines().collect();
        assert_eq!(lines[0], "58 1 3", "{console}");
        assert!(
            lines[1].starts_with("error: Uncaught (in promise) Error: nobody listens"),
            "{console}"
        );
        assert!(!console.contains("caught)"), "{console}");
        assert_eq!(
            p.log(
                "Promise.resolve(1).then(function (v) { console.log('then', v); });
                 queueMicrotask(function () { console.log('micro'); });
                 console.log('sync');"
            ),
            "sync\nthen 1\nmicro"
        );
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn the_window_knows_its_page() {
        let mut p = page("<a id=a href='../up.html'>");
        assert_eq!(
            p.log(
                "console.log(location.href, location.pathname, location.origin);
                 console.log(innerWidth, innerHeight, window === self, typeof navigator.userAgent);
                 console.log(document.getElementById('a').href);"
            ),
            "https://example.com/dir/page.html /dir/page.html https://example.com\n\
             800 600 true string\nhttps://example.com/up.html"
        );
        p.js.set_viewport((320.0, 200.0));
        assert_eq!(p.log("console.log(innerWidth)"), "320");
        assert_eq!(p.js.take_navigation(), None);
        p.run("location.href = 'next.html?a=1'");
        assert_eq!(
            p.js.take_navigation().as_deref(),
            Some("https://example.com/dir/next.html?a=1")
        );
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn form_values_live_in_the_markup() {
        let mut p = page(
            "<input id=i value=a><textarea id=t>b</textarea>\
             <select id=s><option>x<option value=why selected>y</select><input id=c type=checkbox>",
        );
        assert_eq!(
            p.log(
                "var i = document.getElementById('i'), t = document.getElementById('t'),
                     s = document.getElementById('s'), c = document.getElementById('c');
                 console.log(i.value, t.value, s.value, c.checked);
                 i.value = 'A'; t.value = 'B'; s.value = 'x'; c.checked = true;
                 console.log(i.value, t.value, s.value, c.checked);"
            ),
            "a b why false\nA B x true"
        );
        assert_eq!(
            p.body(),
            "<input id=\"i\" value=\"A\"><textarea id=\"t\">B</textarea>\
             <select id=\"s\"><option selected=\"\">x</option><option value=\"why\">y</option></select>\
             <input id=\"c\" type=\"checkbox\" checked=\"\">"
        );
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn the_console_formats_values() {
        let mut p = page("<p id=x class=y>");
        assert_eq!(
            p.log(
                "console.log('s', 1.5, true, null, undefined, [1, 'a'], { k: 'v' });
                 console.warn(document.getElementById('x'), document.body.firstChild.firstChild);
                 console.error(function f() {});
                 alert('hi');"
            ),
            "s 1.5 true null undefined [1,\"a\"] {\"k\":\"v\"}\n\
             warn: <p id=\"x\" class=\"y\"> null\nerror: function f()\nalert: hi"
        );
    }

    #[test]
    #[cfg(not(feature = "luma-engine"))]
    fn one_runtime_per_thread_and_any_drop_order() {
        let first = Runtime::new("about:blank", (1.0, 1.0)).unwrap();
        // A second one is refused rather than left to break V8's
        // drop-order rule.
        let error = Runtime::new("about:blank", (1.0, 1.0)).unwrap_err();
        assert!(error.to_string().contains("still alive"), "{error}");
        drop(first);
        let mut p = page("<p>");
        assert_eq!(p.log("console.log('next page')"), "next page");
    }

    /// Run timers (and deliver finished requests) until nothing is left,
    /// waiting for requests in flight.
    fn settle(p: &mut Page) {
        let mut now = 0.0;
        for _ in 0..200 {
            if p.js.has_pending_io() {
                p.js.deliver_io(&mut p.doc, Some(std::time::Duration::from_secs(5)));
            }
            match p.js.run_timers(&mut p.doc, now) {
                Some(next) => now = next.max(now),
                None if !p.js.has_pending_io() => break,
                None => {}
            }
        }
    }

    /// A directory of files for a test, and the URL of a page in it.
    fn site(name: &str, files: &[(&str, &str)]) -> String {
        let dir = std::env::temp_dir().join(format!("luma-js-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (file, text) in files {
            std::fs::write(dir.join(file), text).unwrap();
        }
        url::Url::from_file_path(dir.join("page.html"))
            .unwrap()
            .to_string()
    }

    fn page_at(url: &str, html: &str) -> Page {
        Page {
            doc: luma_html::parse(html),
            js: Runtime::new(url, (800.0, 600.0)).unwrap(),
        }
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn media_queries_and_geometry_follow_layout() {
        let mut p = page(
            "<body style='margin:0'><div id=a style='width:120px;height:40px;padding:10px;\
             margin-left:30px;color:red'>x</div><div style='height:2000px'></div>",
        );
        assert_eq!(
            p.log(
                "var a = document.getElementById('a'), r = a.getBoundingClientRect();
                 console.log(r.left, r.top, r.width, r.height, r.right, r.bottom);
                 console.log(a.offsetWidth, a.offsetHeight, a.clientWidth, a.offsetLeft, a.offsetParent.tagName);
                 var cs = getComputedStyle(a);
                 console.log(cs.color, cs.paddingLeft, cs.getPropertyValue('width'), cs.display);
                 console.log(matchMedia('(min-width: 700px)').matches, matchMedia('(max-width: 700px)').matches);
                 console.log(document.documentElement.clientWidth, document.documentElement.scrollHeight, screen.width);
                 a.style.width = '200px';
                 console.log(a.offsetWidth, getComputedStyle(a).width);
                 console.log(document.elementFromPoint(50, 20).id, document.elementFromPoint(5, 5).tagName,
                             document.elementFromPoint(-1, 5), document.createElement('video').textTracks.length);
                 a.style.display = 'none';
                 console.log(a.offsetWidth, a.getBoundingClientRect().width, a.offsetParent);"
            ),
            "30 0 140 60 170 60\n140 60 140 30 BODY\nrgb(255, 0, 0) 10px 120px block\n\
             true false\n800 2060 800\n220 200px\na BODY null 0\n0 0 null"
        );
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn scrolling_by_script_fires_scroll_once_per_frame() {
        let mut p = page(
            "<body style='margin:0'><div id=s style='width:100px;height:50px;overflow:auto'>\
             <div style='width:500px;height:20px'></div></div><div style='height:3000px'></div>",
        );
        p.run(
            "var s = document.getElementById('s');
             s.addEventListener('scroll', function () { console.log('element', s.scrollLeft); });
             document.addEventListener('scroll', function () { console.log('document', scrollY); });
             s.scrollLeft = 10; s.scrollLeft = 20; s.scrollBy(5, 0);
             scrollTo(0, 100); scrollTo(0, 120);
             s.scrollLeft = s.scrollLeft;
             console.log('sync');",
        );
        assert_eq!(p.console(), "sync");
        p.js.run_timers(&mut p.doc, 16.0);
        assert_eq!(p.console(), "element 25\ndocument 120");
        // Nothing moved: nothing fires.
        p.run("s.scrollLeft = 25; scrollTo(0, 120);");
        p.js.run_timers(&mut p.doc, 40.0);
        assert_eq!(p.console(), "");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn scrolling_and_resizing_reach_scripts() {
        let mut p = page("<body style='margin:0'><div style='height:3000px'></div>");
        p.run(
            "var mq = matchMedia('(max-width: 500px)');
             mq.addEventListener('change', function (e) { console.log('media', e.matches); });
             addEventListener('resize', function () { console.log('resize', innerWidth); });
             addEventListener('scroll', function () { console.log('scroll', scrollY, pageYOffset); });
             scrollTo(0, 100000);
             console.log(scrollY, document.documentElement.scrollTop);",
        );
        assert_eq!(p.console(), "2400 2400");
        assert_eq!(p.js.take_scroll(), Some((0.0, 2400.0)));
        assert_eq!(p.js.take_scroll(), None);
        p.js.scrolled(&mut p.doc, (0.0, 50.0));
        assert_eq!(p.console(), "scroll 50 50");
        p.js.resize(&mut p.doc, (400.0, 600.0));
        assert_eq!(p.console(), "resize 400\nmedia true");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn storage_urls_and_history() {
        let mut p = page("");
        assert_eq!(
            p.log(
                "localStorage.setItem('a', 1); sessionStorage.b = 'two';
                 console.log(localStorage.getItem('a'), localStorage.a, sessionStorage.getItem('b'),
                             localStorage.getItem('nope'), localStorage.length, localStorage.key(0));
                 localStorage.removeItem('a');
                 console.log(localStorage.length);
                 var u = new URL('../x/y?a=1&b=two%20words#h', 'https://user@example.org:8080/dir/');
                 console.log(u.href, u.host, u.pathname, u.search, u.hash, u.origin);
                 u.searchParams.append('c', 'd&e'); u.hash = '';
                 console.log(u.toString(), u.searchParams.get('b'));
                 var q = new URLSearchParams({ k: 'v w', n: 1 });
                 q.set('k', 'z'); q.delete('n');
                 console.log(q.toString(), [...new URLSearchParams('a=1&a=2')].join('|'), URL.canParse('nope'));
                 history.pushState({ n: 1 }, '', '/other?p=1');
                 console.log(location.href, history.state.n, history.length);
                 try { history.pushState(null, '', 'https://evil.test/'); } catch (e) { console.log(e.message.slice(0, 13)); }
                 console.log(btoa('hi!'), atob('aGkh'), new TextDecoder().decode(new TextEncoder().encode('hé\u{1F600}')));
                 console.log(JSON.stringify(structuredClone({ a: [1, { b: 2 }] })), crypto.randomUUID().length);"
            ),
            "1 1 two null 1 a\n0\n\
             https://user@example.org:8080/x/y?a=1&b=two%20words#h example.org:8080 /x/y ?a=1&b=two%20words #h https://example.org:8080\n\
             https://user@example.org:8080/x/y?a=1&b=two+words&c=d%26e two words\n\
             k=z a,1|a,2 false\n\
             https://example.com/other?p=1 1 2\nSecurityError\n\
             aGkh hi! h\u{e9}\u{1F600}\n{\"a\":[1,{\"b\":2}]} 36"
        );
        assert_eq!(
            p.js.take_url_change().as_deref(),
            Some("https://example.com/other?p=1")
        );
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn fetch_reads_what_the_page_may_read() {
        let url = site("fetch", &[("secret.txt", "private")]);
        let mut p = page_at(&url, "");
        p.run(
            "fetch('data:application/json,{\"n\":7}').then(function (r) {
               console.log(r.ok, r.status, r.headers.get('content-type'));
               return r.json();
             }).then(function (j) { console.log('json', j.n); });
             fetch('secret.txt').then(
               function () { console.log('read a file'); },
               function (e) { console.log('refused', e.name); });
             var x = new XMLHttpRequest();
             x.open('GET', 'data:text/plain,hello');
             x.onload = function () { console.log('xhr', x.status, x.responseText, x.readyState); };
             x.send();
             var many = 0;
             for (var i = 0; i < 100; i++) {
               fetch('data:,' + i).then(function () { if (++many === 100) console.log('all', many); });
             }
             var c = new AbortController();
             fetch('data:,x', { signal: c.signal }).catch(function (e) { console.log(e.name); });
             c.abort();",
        );
        settle(&mut p);
        let console = p.console();
        for line in [
            "true 200 application/json",
            "json 7",
            "refused TypeError",
            "xhr 200 hello 4",
            "AbortError",
            "all 100",
        ] {
            assert!(console.lines().any(|l| l == line), "{line}: {console}");
        }
        assert!(!console.contains("read a file"), "{console}");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn modules_import_each_other() {
        let url = site(
            "modules",
            &[
                (
                    "main.js",
                    "import { twice } from './lib/math.js';\nimport name, * as all from './name.js';\nconsole.log(name, twice(21), Object.keys(all).join(), import.meta.url.split('/').pop());\nconst later = await import('./late.js');\nconsole.log(later.default);",
                ),
                (
                    "name.js",
                    "export default 'module';\nexport const extra = 1;",
                ),
                (
                    "late.js",
                    "import { twice } from './lib/math.js';\nexport default 'late ' + twice(2);",
                ),
                ("broken.js", "import './missing.js';"),
            ],
        );
        let dir = url::Url::parse(&url).unwrap().to_file_path().unwrap();
        let dir = dir.parent().unwrap();
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        std::fs::write(
            dir.join("lib/math.js"),
            "console.log('math runs once');\nexport function twice(n) { return n * 2; }",
        )
        .unwrap();
        let mut p = page_at(&url, "<p id=p>");
        let main = url.replace("page.html", "main.js");
        p.js.run_module(&mut p.doc, None, &main);
        settle(&mut p);
        assert_eq!(
            p.console(),
            "math runs once\nmodule 42 default,extra main.js\nlate 4"
        );
        // An inline module, with an import map for a bare specifier.
        p.js.add_import_map(&mut p.doc, r#"{"imports": {"math": "./lib/math.js"}}"#);
        p.js.run_module(
            &mut p.doc,
            Some("import { twice } from 'math'; document.getElementById('p').textContent = twice(4);"),
            &url,
        );
        assert_eq!(p.console(), "");
        assert_eq!(p.body(), "<p id=\"p\">8</p>");
        // Failures are reported, not fatal.
        p.js.run_module(&mut p.doc, None, &url.replace("page.html", "broken.js"));
        p.js.run_module(&mut p.doc, Some("import 'bare';"), &url);
        p.js.run_module(&mut p.doc, Some("throw new Error('in module');"), &url);
        let console = p.console();
        let lines: Vec<&str> = console.lines().collect();
        assert_eq!(lines.len(), 3, "{console}");
        assert!(lines[0].contains("missing.js"), "{console}");
        assert!(
            lines[1].contains("bare specifiers need an import map"),
            "{console}"
        );
        assert!(lines[2].contains("Uncaught Error: in module"), "{console}");
        assert_eq!(p.log("console.log('alive')"), "alive");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn inserted_scripts_run_once() {
        let url = site(
            "inserted",
            &[(
                "extra.js",
                "console.log('external', document.currentScript.id);",
            )],
        );
        let mut p = page_at(&url, "<div id=d></div><script id=parsed>1</script>");
        let parsed = p.find("#parsed");
        p.js.mark_script_started(parsed);
        p.run(
            "var s = document.createElement('script');
             s.textContent = \"console.log('inline', document.currentScript === s)\";
             document.body.appendChild(s);
             document.body.appendChild(s);
             document.body.appendChild(document.getElementById('parsed'));
             var e = document.createElement('script');
             e.id = 'ext'; e.src = 'extra.js';
             e.onload = function () { console.log('loaded'); };
             document.head.appendChild(e);
             document.getElementById('d').innerHTML = '<script>console.log(\"never\")</' + 'script>';
             console.log(document.currentScript);",
        );
        settle(&mut p);
        assert_eq!(p.console(), "inline true\nnull\nexternal ext\nloaded");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn observers_hear_of_changes() {
        let mut p = page(
            "<body style='margin:0'><div id=a style='height:50px'></div>\
             <div style='height:2000px'></div><div id=far style='height:50px'></div>",
        );
        p.run(
            "var a = document.getElementById('a');
             new MutationObserver(function (records) {
               console.log(records.map(function (r) {
                 return r.type + ':' + (r.attributeName || r.addedNodes.length + '+' + r.removedNodes.length);
               }).join(' '));
             }).observe(a, { childList: true, attributes: true, subtree: true });
             a.setAttribute('title', 't');
             a.appendChild(document.createElement('b')).className = 'c';
             a.textContent = '';
             new IntersectionObserver(function (entries) {
               entries.forEach(function (e) { console.log('io', e.target.id, e.isIntersecting); });
             }).observe(a);
             var far = new IntersectionObserver(function (entries) {
               entries.forEach(function (e) { console.log('io', e.target.id, e.isIntersecting); });
             });
             far.observe(document.getElementById('far'));
             new ResizeObserver(function (entries) {
               console.log('size', entries[0].contentRect.width, entries[0].contentRect.height);
             }).observe(a);",
        );
        assert_eq!(
            p.console(),
            "attributes:title childList:1+0 attributes:class childList:0+1"
        );
        p.js.run_timers(&mut p.doc, 0.0);
        assert_eq!(p.console(), "io a true\nio far false\nsize 800 50");
        p.js.run_timers(&mut p.doc, 16.0);
        assert_eq!(p.console(), "", "nothing changed");
        p.js.scrolled(&mut p.doc, (0.0, 1500.0));
        assert_eq!(p.console(), "io a false\nio far true");
        p.run("a.style.height = '80px'");
        p.js.run_timers(&mut p.doc, 32.0);
        assert_eq!(p.console(), "attributes:style\nsize 800 80");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn custom_elements_are_upgraded() {
        let mut p = page("<my-card title=one></my-card>");
        p.run(
            "class MyCard extends HTMLElement {
               static get observedAttributes() { return ['title']; }
               constructor() { super(); this.count = 0; console.log('made', this.tagName); }
               connectedCallback() { this.textContent = 'card ' + this.getAttribute('title'); console.log('connected'); }
               disconnectedCallback() { console.log('disconnected'); }
               attributeChangedCallback(name, old, value) { console.log(name, old, value); }
               hello() { return 'hello'; }
             }
             customElements.define('my-card', MyCard);
             var first = document.querySelector('my-card');
             console.log(first instanceof MyCard, first.hello(), customElements.get('my-card') === MyCard);
             var made = document.createElement('my-card');
             made.setAttribute('title', 'two');
             document.body.appendChild(made);
             document.body.insertAdjacentHTML('beforeend', '<my-card title=three></my-card>');
             made.remove();
             console.log(new MyCard() instanceof HTMLElement, document.body.lastChild.textContent);
             customElements.whenDefined('my-card').then(function () { console.log('defined'); });",
        );
        assert_eq!(
            p.console(),
            "made MY-CARD\ntitle null one\nconnected\ntrue hello true\nmade MY-CARD\n\
             title null two\nconnected\nmade MY-CARD\ntitle null three\nconnected\ndisconnected\n\
             made MY-CARD\ntrue card three\ndefined"
        );
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn clicks_keys_and_messages_are_events() {
        let mut p = page("<button id=b>go</button><template id=t><i>x</i></template>");
        p.run(
            "var b = document.getElementById('b'), seen = [];
             ['pointerdown', 'mousedown', 'mouseup', 'click', 'keydown'].forEach(function (type) {
               b.addEventListener(type, function (e) { seen.push(e.type + (e.key || '')); });
             });
             var channel = new MessageChannel();
             channel.port1.onmessage = function (e) { console.log('port', e.data.n); };
             channel.port2.postMessage({ n: 5 });
             addEventListener('error', function (e) { console.log('onerror', e.message); e.preventDefault(); });
             setTimeout(function () { throw new Error('late'); }, 0);
             var t = document.getElementById('t');
             console.log(b instanceof HTMLButtonElement, t.content.nodeType,
                         t.content.cloneNode(true).firstChild.tagName, document.activeElement.tagName);
             b.focus();
             console.log(document.activeElement.id, CSS.supports('display', 'grid'), CSS.supports('display: nope'));",
        );
        let b = p.find("#b");
        p.js.dispatch_event(&mut p.doc, b, "click", (1.0, 1.0));
        p.js.key_event(&mut p.doc, b, "keydown", "Enter");
        settle(&mut p);
        assert_eq!(
            p.log("console.log(seen.join())"),
            "true 11 I BODY\nb true false\nport 5\nonerror late\n\
             pointerdown,mousedown,mouseup,click,keydownEnter"
        );
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn smil_animations_started_by_script_end_on_their_last_value() {
        let mut p = page(
            "<svg><polyline id=line points='0 0 1 1'>\
             <animate id=go attributeName=points values='0 0 1 1; 5 5 6 6;\n 9 9 10 10' \
              dur=320ms begin=indefinite fill=freeze /></polyline></svg>",
        );
        p.run(
            "var go = document.getElementById('go');
             go.addEventListener('endEvent', function () { console.log('ended'); });
             console.log(go instanceof SVGAnimationElement, typeof go.beginElement);
             go.beginElement();",
        );
        assert_eq!(p.console(), "true function");
        p.js.run_timers(&mut p.doc, 0.0);
        p.js.run_timers(&mut p.doc, 100.0);
        assert_eq!(
            p.log("console.log(document.getElementById('line').getAttribute('points'))"),
            "0 0 1 1"
        );
        // SVG attribute names keep their case; HTML ones are lowercased.
        assert_eq!(
            p.log(
                "var line = document.getElementById('line');
                 line.setAttribute('pathLength', '3'); document.body.setAttribute('dataFoo', 1);
                 console.log(go.getAttribute('ATTRIBUTENAME'), line.getAttributeNames().join(),
                             document.body.getAttributeNames().join());"
            ),
            "points id,points,pathLength datafoo"
        );
        p.js.run_timers(&mut p.doc, 400.0);
        assert_eq!(
            p.log("console.log(document.getElementById('line').getAttribute('points'))"),
            "ended\n9 9 10 10"
        );
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn declared_shadow_roots_can_be_taken_over() {
        let mut p = page("<x-a id=a><template shadowrootmode=open><p>in</p></template>out</x-a>");
        luma_dom::attach_declared_shadow_roots(&mut p.doc);
        p.run(
            "var a = document.getElementById('a');
             console.log(a.shadowRoot.innerHTML, a.innerHTML);
             console.log(a.attachShadow({ mode: 'open' }) === a.shadowRoot, a.shadowRoot.innerHTML === '');
             try { a.attachShadow({ mode: 'open' }); } catch (e) { console.log('taken'); }",
        );
        assert_eq!(p.console(), "<p>in</p> out\ntrue true\ntaken");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn shadow_trees_are_separate_to_scripts() {
        let mut p = page("<div id=host><span id=light>light</span></div>");
        assert_eq!(
            p.log(
                "var host = document.getElementById('host');
                 var root = host.attachShadow({ mode: 'open' });
                 root.innerHTML = '<p id=inner>shadow <slot></slot></p>';
                 var inner = root.getElementById('inner');
                 console.log(host.shadowRoot === root, root.host === host, root instanceof ShadowRoot, root.nodeType);
                 console.log(host.childNodes.length, host.firstChild.id, host.textContent, host.innerHTML);
                 console.log(document.getElementById('inner'), document.querySelectorAll('p').length,
                             root.querySelectorAll('p').length, inner.isConnected, inner.getRootNode() === root);
                 inner.addEventListener('click', function () { console.log('inner'); });
                 host.addEventListener('click', function (e) { console.log('host', e.target.id); });
                 inner.click();
                 var sheet = new CSSStyleSheet();
                 sheet.replaceSync('p { color: red }');
                 root.adoptedStyleSheets = [sheet];
                 console.log(getComputedStyle(inner).color, root.childNodes.length);
                 host.textContent = 'replaced';
                 console.log(root.getElementById('inner') === inner, host.childNodes.length);
                 try { host.attachShadow({ mode: 'open' }); } catch (e) { console.log('once'); }
                 var style = document.head.appendChild(document.createElement('style'));
                 style.sheet.insertRule('#host { color: blue }', 0);
                 console.log(getComputedStyle(host).color, [...host.classList].length,
                             host.querySelector(':scope > span'), document.querySelectorAll(':scope > body').length,
                             host.matches(':target'), host.hasAttribute('data-luma-scope'));
                 console.log(document.querySelectorAll('div') instanceof NodeList, document.doctype,
                             new DOMParser().parseFromString('<p>a</p><p>b</p>', 'text/html').body.childNodes.length,
                             new DOMMatrix('matrix(2, 0, 0, 2, 5, 6)').translate(1, 1).e);
                 var none = new DOMMatrix('none'), keys = [];
                 for (var r = 1; r < 5; r++) for (var c = 1; c < 5; c++) keys.push(none['m' + r + c]);
                 console.log(keys.join(''), new DOMMatrix(' matrix3d(1,0,0,0,0,1,0,0,0,0,1,0,7,8,0,1) ').f,
                             (function () { try { new DOMMatrix('nonsense'); } catch (e) { return e.name; } })());"
            ),
            "true true true 11\n1 light light <span id=\"light\">light</span>\n\
             null 0 1 true true\ninner\nhost inner\nrgb(255, 0, 0) 2\ntrue 1\nonce\n\
             rgb(0, 0, 255) 0 null 1 false false\ntrue null 2 7\n\
             1000010000100001 8 SyntaxError"
        );
        // The shadow content is in the tree that is laid out.
        let host = p.find("#host");
        let first = p.doc.get(host).first_child().unwrap();
        assert_eq!(p.doc.element(first).unwrap().name, "luma-shadow-root");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn scripts_cannot_reach_the_host_directly() {
        let mut p = page("");
        assert_eq!(p.log("console.log(typeof __luma_host)"), "undefined");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn runaway_scripts_are_stopped() {
        let mut p = page("<p>");
        p.run("for (;;) {}");
        assert!(p.console().contains("script stopped"));
        // The page and the engine are still usable.
        assert_eq!(p.log("console.log(document.body.tagName)"), "BODY");
    }

    #[test]
    #[cfg_attr(
        feature = "luma-engine",
        ignore = "Luma's own engine is not implemented yet"
    )]
    fn deep_recursion_is_an_error_not_a_crash() {
        let mut p = page("");
        p.run("(function f() { f(); })()");
        assert!(p.console().contains("RangeError"));
        assert_eq!(p.log("console.log(1)"), "1");
    }
}

#[cfg(all(test, feature = "luma-engine"))]
mod stub_tests {
    use super::*;

    #[test]
    fn the_unfinished_engine_fails_cleanly() {
        let error = Runtime::new("about:blank", (1.0, 1.0)).unwrap_err();
        assert!(error.to_string().contains("not implemented"), "{error}");
    }
}

#[cfg(all(test, not(any(feature = "v8", feature = "luma-engine"))))]
mod no_engine_tests {
    use super::*;

    #[test]
    fn a_build_without_an_engine_says_so() {
        assert_eq!(ENGINE, None);
        assert!(Runtime::new("about:blank", (1.0, 1.0)).is_err());
    }
}
