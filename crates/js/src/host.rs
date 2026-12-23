//! The host side of the DOM bindings: the operations `prelude.js` calls.
//!
//! Scripts never hold Rust objects. A node is its arena index (a number),
//! and every DOM operation is one call of `__luma_host(op, ...args)` that
//! lands in [`DomHost::call`]. Each operation checks its arguments, so
//! nothing a script passes can panic or corrupt the tree: a bad call is an
//! `Err`, which the engine throws as an exception.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use luma_dom::{Attribute, Document, NodeData, NodeId};
use luma_loader::Url;

use crate::net::{Credentials, Fetch, FetchResponse, Mode};
use crate::view::View;
use crate::{Host, Value};

/// `localStorage`, by origin: kept for the life of the process, in
/// insertion order.
type Storage = Vec<(String, String)>;

fn local_storage() -> &'static Mutex<HashMap<String, Storage>> {
    static STORE: OnceLock<Mutex<HashMap<String, Storage>>> = OnceLock::new();
    STORE.get_or_init(Mutex::default)
}

/// A finished request: its id and outcome.
type Fetched = (u32, Result<FetchResponse, String>);

/// The most requests one page runs at once; more wait their turn.
const MAX_PENDING_FETCHES: usize = 64;

/// The most data one origin may keep in a storage area, in bytes.
const MAX_STORAGE_BYTES: usize = 5 * 1024 * 1024;

/// How severe a console message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// `console.log`, `console.info`, `console.debug`.
    Log,
    /// `console.warn`.
    Warn,
    /// `console.error`, and uncaught exceptions.
    Error,
}

/// Something a script wrote to the console.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleMessage {
    /// How severe it is.
    pub level: Level,
    /// The formatted text.
    pub text: String,
}

/// The name of the element that stands in for a `DocumentFragment`. It is
/// never inserted into the tree.
const FRAGMENT: &str = "#document-fragment";

/// The element that holds a shadow tree: see [`luma_dom::SHADOW_ROOT`].
/// To scripts it is a separate tree: the operations here that walk or
/// search the tree skip shadow roots, and a shadow root has no parent.
use luma_dom::SHADOW_ROOT;

/// What scripts can reach: the document (while a script runs) and the
/// page's environment.
pub(crate) struct DomHost {
    /// The page's document, lent by the runtime around each evaluation.
    pub doc: Document,
    /// The document's URL.
    pub url: String,
    /// The viewport size in CSS pixels.
    pub viewport: (f32, f32),
    /// Whether a script changed the document since this was last cleared.
    pub changed: bool,
    /// When every change since `changed` was cleared was to `style`
    /// attributes: those elements, each with its attribute as it was
    /// before the first change. `None` once anything else changed.
    pub style_changes: Option<Vec<(NodeId, Option<String>)>>,
    /// Console output not yet collected.
    pub messages: Vec<ConsoleMessage>,
    /// Where a script asked to navigate (`location.href = ...`).
    pub navigation: Option<String>,
    /// Counts changes to the document, so layouts can be cached.
    pub version: u64,
    /// How the page looks, for media, style and geometry queries.
    pub view: View,
    /// Elements a script scrolled (`scrollLeft = ...`), with where to,
    /// for the page to carry out.
    pub element_scrolls: Vec<(NodeId, f32, f32)>,
    /// Whether a script moved the viewport (`scrollTo`).
    pub scrolled: bool,
    /// Whether a script changed the document's URL (`history.pushState`).
    pub url_changed: bool,
    /// The `<script>` element being run, for `document.currentScript`.
    pub current_script: Option<NodeId>,
    /// Whether any shadow root was ever attached.
    has_shadow: bool,
    /// Whether the document has been looked at for shadow roots declared
    /// in its markup.
    looked_for_shadow: bool,
    /// Script elements that have run (or begun to); each runs once.
    pub started_scripts: std::collections::HashSet<NodeId>,
    /// `sessionStorage`.
    session: Storage,
    /// Import map entries: specifier (or prefix ending in `/`) to URL.
    import_map: Vec<(String, String)>,
    /// Module sources fetched ahead of time, by URL.
    pub module_cache: HashMap<String, String>,
    /// Finished requests, to their channel.
    fetched: (Sender<Fetched>, Receiver<Fetched>),
    /// How many requests are in flight.
    pub pending_fetches: usize,
    /// How many requests are running (the rest of `pending_fetches` are
    /// queued).
    running_fetches: usize,
    /// Requests waiting to start.
    queued: std::collections::VecDeque<(u32, Fetch)>,
    /// Results the script hasn't collected yet.
    results: HashMap<u32, Result<FetchResponse, String>>,
    next_fetch: u32,
}

impl DomHost {
    pub fn new(url: &str, viewport: (f32, f32)) -> Self {
        DomHost {
            doc: Document::new(),
            url: url.to_owned(),
            viewport,
            changed: false,
            style_changes: Some(Vec::new()),
            messages: Vec::new(),
            navigation: None,
            version: 0,
            view: View::new(luma_style::Viewport {
                width: viewport.0,
                height: viewport.1,
            }),
            element_scrolls: Vec::new(),
            scrolled: false,
            url_changed: false,
            current_script: None,
            has_shadow: false,
            looked_for_shadow: false,
            started_scripts: std::collections::HashSet::new(),
            session: Storage::new(),
            import_map: Vec::new(),
            module_cache: HashMap::new(),
            fetched: mpsc::channel(),
            pending_fetches: 0,
            running_fetches: 0,
            queued: std::collections::VecDeque::new(),
            results: HashMap::new(),
            next_fetch: 1,
        }
    }

    /// Take the page's document, for a script to run on.
    pub fn take_document(&mut self, doc: &mut Document) {
        self.doc = std::mem::take(doc);
        if !std::mem::replace(&mut self.looked_for_shadow, true) {
            self.has_shadow = self
                .doc
                .descendants(self.doc.root())
                .any(|n| self.doc.element(n).is_some_and(|e| e.name == SHADOW_ROOT));
        }
    }

    /// Something at `id` changed. Only what is in the document shows, so
    /// changes to detached trees (which scripts build before attaching
    /// them) cost no restyle or layout.
    fn touch(&mut self, id: NodeId) {
        if self.in_document(id) {
            self.touch_document();
        }
    }

    /// The document changed.
    fn touch_document(&mut self) {
        self.changed = true;
        self.version += 1;
        self.style_changes = None;
        self.view.style_changes = None;
    }

    /// `id`'s `style` attribute changed from `old`.
    fn touch_style(&mut self, id: NodeId, old: Option<String>) {
        if !self.in_document(id) {
            return;
        }
        self.changed = true;
        self.version += 1;
        for changes in [&mut self.style_changes, &mut self.view.style_changes] {
            if let Some(list) = changes
                && !list.iter().any(|(n, _)| *n == id)
            {
                // The fast path can't help with many at once.
                if list.len() < 256 {
                    list.push((id, old.clone()));
                } else {
                    *changes = None;
                }
            }
        }
    }

    /// Whether `id` is in the document's tree (shadow trees included).
    fn in_document(&self, id: NodeId) -> bool {
        let root = self.doc.root();
        id == root || self.doc.ancestors(id).last() == Some(root)
    }

    /// Collect finished requests, waiting up to `wait` for the first if
    /// any are in flight. Returns their ids, for the script to pick up.
    /// Start queued requests while fewer than [`MAX_PENDING_FETCHES`]
    /// are running.
    fn start_queued(&mut self) {
        while self.running_fetches < MAX_PENDING_FETCHES
            && let Some((id, fetch)) = self.queued.pop_front()
        {
            let done = self.fetched.0.clone();
            let failed = done.clone();
            let spawned = std::thread::Builder::new()
                .name("luma-js-fetch".to_owned())
                .spawn(move || {
                    // The page may be gone by the time this finishes.
                    let _ = done.send((id, fetch.run()));
                });
            if spawned.is_err() {
                // Reported like a network error.
                let _ = failed.send((id, Err("cannot start a request".to_owned())));
            }
            self.running_fetches += 1;
        }
    }

    pub fn finished_fetches(&mut self, wait: Option<Duration>) -> Vec<u32> {
        let mut ids = Vec::new();
        if let Some(wait) = wait
            && self.pending_fetches > 0
            && let Ok((id, result)) = self.fetched.1.recv_timeout(wait)
        {
            self.results.insert(id, result);
            ids.push(id);
        }
        while let Ok((id, result)) = self.fetched.1.try_recv() {
            self.results.insert(id, result);
            ids.push(id);
        }
        self.pending_fetches = self.pending_fetches.saturating_sub(ids.len());
        self.running_fetches = self.running_fetches.saturating_sub(ids.len());
        self.start_queued();
        ids
    }

    /// Start `fetch`, or let it wait its turn past the limit, as in
    /// browsers. Returns its id.
    fn enqueue(&mut self, fetch: Fetch) -> Value {
        let id = self.next_fetch;
        self.next_fetch += 1;
        self.queued.push_back((id, fetch));
        self.pending_fetches += 1;
        self.start_queued();
        Value::Number(f64::from(id))
    }

    fn page_url(&self) -> Result<Url, String> {
        Url::parse(&self.url).map_err(|e| format!("{}: {e}", self.url))
    }

    /// The request a `fetch`-like op describes:
    /// `(method, url, [name, value, ...], body | null, mode, credentials)`.
    fn fetch_from(&self, args: &[Value]) -> Result<Fetch, String> {
        let page = self.page_url()?;
        let url = page
            .join(string(args, 1)?)
            .map_err(|e| format!("TypeError: invalid URL: {e}"))?;
        let mut headers = Vec::new();
        if let Some(Value::List(flat)) = args.get(2) {
            for pair in flat.chunks(2) {
                if let [Value::String(name), Value::String(value)] = pair {
                    headers.push((name.clone(), value.clone()));
                }
            }
        }
        Ok(Fetch {
            method: string(args, 0)?.to_owned(),
            url,
            headers,
            body: match args.get(3) {
                Some(Value::String(body)) => Some(body.clone().into_bytes()),
                _ => None,
            },
            mode: match args.get(4) {
                Some(Value::String(m)) if m == "no-cors" => Mode::NoCors,
                Some(Value::String(m)) if m == "same-origin" => Mode::SameOrigin,
                _ => Mode::Cors,
            },
            credentials: match args.get(5) {
                Some(Value::String(c)) if c == "omit" => Credentials::Omit,
                Some(Value::String(c)) if c == "include" => Credentials::Include,
                _ => Credentials::SameOrigin,
            },
            page,
        })
    }

    /// The origin's storage area: `local` or this page's session.
    fn with_storage<R>(&mut self, local: bool, f: impl FnOnce(&mut Storage) -> R) -> R {
        if !local {
            return f(&mut self.session);
        }
        let origin = Url::parse(&self.url)
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_default();
        let mut stores = local_storage().lock().unwrap_or_else(|e| e.into_inner());
        f(stores.entry(origin).or_default())
    }

    /// Resolve a module specifier against the module (or script) that
    /// imports it, through the import map.
    fn resolve_module(&self, specifier: &str, referrer: &str) -> Result<String, String> {
        let base = Url::parse(referrer).or_else(|_| Url::parse(&self.url));
        for (key, target) in &self.import_map {
            if key == specifier {
                return Ok(target.clone());
            }
            if key.ends_with('/')
                && let Some(rest) = specifier.strip_prefix(key.as_str())
            {
                return Ok(format!("{target}{rest}"));
            }
        }
        let relative = specifier.starts_with('/')
            || specifier.starts_with("./")
            || specifier.starts_with("../");
        match Url::parse(specifier) {
            Ok(url) => Ok(url.to_string()),
            Err(_) if relative => base
                .and_then(|b| b.join(specifier))
                .map(String::from)
                .map_err(|e| format!("TypeError: cannot resolve module '{specifier}': {e}")),
            Err(_) => Err(format!(
                "TypeError: cannot resolve module specifier '{specifier}' \
                 (bare specifiers need an import map)"
            )),
        }
    }

    fn node(&self, args: &[Value], i: usize) -> Result<NodeId, String> {
        match args.get(i) {
            Some(Value::Number(n)) if n.fract() == 0.0 && *n >= 0.0 => self
                .doc
                .node_id(*n as usize)
                .ok_or_else(|| "no such node".to_owned()),
            _ => Err("expected a node".to_owned()),
        }
    }

    fn optional_node(&self, args: &[Value], i: usize) -> Result<Option<NodeId>, String> {
        match args.get(i) {
            None | Some(Value::Null | Value::Undefined) => Ok(None),
            Some(_) => self.node(args, i).map(Some),
        }
    }

    /// The name attribute `name` has on element `id`, as the DOM's
    /// attribute methods match it: an existing attribute whatever its
    /// case; otherwise lowercase on HTML elements, and as written on SVG
    /// ones, whose names are case-sensitive (`viewBox`, `attributeName`).
    fn attr_name(&self, id: NodeId, name: &str) -> String {
        let Some(element) = self.doc.element(id) else {
            return name.to_ascii_lowercase();
        };
        if let Some(existing) = element
            .attrs
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(name))
        {
            return existing.name.clone();
        }
        let in_svg = std::iter::once(id)
            .chain(self.doc.ancestors(id))
            .filter_map(|n| self.doc.element(n))
            .map(|e| e.name.as_str())
            .take_while(|&n| n != "foreignobject" && n != "foreignObject")
            .any(|n| n == "svg");
        if in_svg {
            name.to_owned()
        } else {
            name.to_ascii_lowercase()
        }
    }

    fn is_fragment(&self, id: NodeId) -> bool {
        self.doc.element(id).is_some_and(|e| e.name == FRAGMENT)
    }

    /// Whether `id` is a shadow root. Always `false` in documents
    /// without any, cheaply.
    fn is_shadow(&self, id: NodeId) -> bool {
        self.has_shadow && self.doc.element(id).is_some_and(|e| e.name == SHADOW_ROOT)
    }

    /// The shadow root of `host`, if it has one.
    fn shadow_root(&self, host: NodeId) -> Option<NodeId> {
        self.doc
            .get(host)
            .first_child()
            .filter(|&c| self.is_shadow(c))
    }

    /// The nearest sibling of `id` in direction `next` that scripts see,
    /// starting with `id` itself.
    fn visible(&self, mut id: Option<NodeId>, next: bool) -> Option<NodeId> {
        while let Some(node) = id
            && self.is_shadow(node)
        {
            let node = self.doc.get(node);
            id = if next {
                node.next_sibling()
            } else {
                node.prev_sibling()
            };
        }
        id
    }

    /// Whether `id` (a descendant of `scope`) is in a shadow tree that
    /// `scope` is outside of.
    fn hidden_from(&self, id: NodeId, scope: NodeId) -> bool {
        self.has_shadow
            && std::iter::once(id)
                .chain(self.doc.ancestors(id))
                .take_while(|&a| a != scope)
                .any(|a| self.is_shadow(a))
    }

    /// The text of `id` as `textContent` gives it: without shadow trees.
    fn text(&self, id: NodeId) -> String {
        if !self.has_shadow {
            return self.doc.text_content(id);
        }
        let mut out = String::new();
        if let Some(text) = self.doc.get(id).as_text() {
            out.push_str(text);
        }
        for node in self.doc.descendants(id) {
            if let Some(text) = self.doc.get(node).as_text()
                && !self.hidden_from(node, id)
            {
                out.push_str(text);
            }
        }
        out
    }

    /// Unlink every child of `parent` (but not its shadow root).
    fn clear(&mut self, parent: NodeId) {
        let children: Vec<NodeId> = self
            .doc
            .children(parent)
            .filter(|&c| !self.is_shadow(c))
            .collect();
        for child in children {
            self.doc.detach(child);
        }
    }

    fn insert(
        &mut self,
        parent: NodeId,
        child: NodeId,
        before: Option<NodeId>,
    ) -> Result<(), String> {
        let doc = &self.doc;
        let parent_ok = match &doc.get(parent).data {
            NodeData::Element(_) => true,
            // A document has only element (and doctype, comment) children.
            NodeData::Document => !doc.get(child).is_text(),
            _ => false,
        };
        let child_ok = !matches!(doc.get(child).data, NodeData::Document)
            && !self.is_fragment(child)
            && !self.is_shadow(child);
        if !parent_ok || !child_ok {
            return Err("HierarchyRequestError: the node can't be inserted there".to_owned());
        }
        if child == parent || doc.ancestors(parent).any(|a| a == child) {
            return Err("HierarchyRequestError: the new child contains the parent".to_owned());
        }
        match before {
            Some(before) if doc.get(before).parent() != Some(parent) => {
                return Err(
                    "NotFoundError: the reference node is not a child of this node".to_owned(),
                );
            }
            Some(before) => self.doc.insert_before(parent, child, before),
            None => self.doc.append_child(parent, child),
        }
        Ok(())
    }

    fn set_text(&mut self, id: NodeId, text: &str) {
        match &mut self.doc.get_mut(id).data {
            NodeData::Text(data) | NodeData::Comment(data) => *data = text.to_owned(),
            NodeData::Element(_) => {
                self.clear(id);
                if !text.is_empty() {
                    let node = self.doc.create_text(text);
                    self.doc.append_child(id, node);
                }
            }
            NodeData::Document | NodeData::Doctype { .. } => {}
        }
    }

    /// Create the nodes of a [`snapshot`], detached, and return the first.
    fn build(&mut self, snapshot: Vec<(usize, NodeData)>) -> NodeId {
        let mut ids: Vec<NodeId> = Vec::with_capacity(snapshot.len());
        for (i, (parent, data)) in snapshot.into_iter().enumerate() {
            let id = match data {
                NodeData::Element(e) => self.doc.create_element(&e.name, e.attrs),
                NodeData::Text(t) => self.doc.create_text(&t),
                NodeData::Comment(t) => self.doc.create_comment(&t),
                NodeData::Doctype { name } => self.doc.create_doctype(&name),
                // Never copied: a document is no one's child.
                NodeData::Document => self.doc.create_comment(""),
            };
            if i > 0 {
                self.doc.append_child(ids[parent], id);
            }
            ids.push(id);
        }
        ids[0]
    }

    /// Replace the children of `id` with the nodes `html` parses to, as
    /// `innerHTML` does.
    fn set_inner_html(&mut self, id: NodeId, html: &str) {
        self.clear(id);
        // The content of these elements is text, not markup
        // ([HTML §13.2.6.5][raw]): a `<` in a script is not a tag.
        //
        // [raw]: https://html.spec.whatwg.org/multipage/parsing.html#parsing-html-fragments
        let raw = self.doc.element(id).is_some_and(|e| {
            matches!(
                e.name.as_str(),
                "script"
                    | "style"
                    | "textarea"
                    | "title"
                    | "xmp"
                    | "iframe"
                    | "noembed"
                    | "noframes"
            )
        });
        if raw {
            if !html.is_empty() {
                let text = self.doc.create_text(html);
                self.doc.append_child(id, text);
            }
            return;
        }
        // The parser has no fragment mode, so parse a whole document with
        // the markup where it would be in one. Table parts are only kept
        // inside a table, so those get one around them.
        let context = self.doc.element(id).map_or("", |e| e.name.as_str());
        // A template takes any part, so there the first tag decides.
        let context = match (context, first_tag(html).as_str()) {
            ("template", "tr") => "tbody",
            ("template", "td" | "th") => "tr",
            ("template", "tbody" | "thead" | "tfoot" | "caption" | "colgroup") => "table",
            _ => context,
        };
        let (prefix, container) = match context {
            "table" => ("<table>", "table"),
            "thead" | "tbody" | "tfoot" => ("<table><tbody>", "tbody"),
            "tr" => ("<table><tbody><tr>", "tr"),
            "html" => ("", ""),
            _ => ("<body>", "body"),
        };
        let parsed = luma_html::parse(&format!("<!doctype html>{prefix}{html}"));
        let find = |name: &str| {
            parsed
                .descendants(parsed.root())
                .find(|&n| parsed.element(n).is_some_and(|e| e.name == name))
        };
        let sources: Vec<NodeId> = if container.is_empty() {
            find("head").into_iter().chain(find("body")).collect()
        } else {
            find(container).into_iter().collect()
        };
        for source in sources {
            let children: Vec<NodeId> = parsed.children(source).collect();
            for child in children {
                let copy = self.build(snapshot(&parsed, child, true));
                self.doc.append_child(id, copy);
            }
        }
    }

    /// Parse a selector list for a query from `scope`, standing in for
    /// the pseudo-classes the selector engine doesn't have: `:scope` (the
    /// element the query starts from, marked for the duration with the
    /// attribute this returns) and `:target`.
    fn selectors_for(
        &mut self,
        scope: NodeId,
        selector: &str,
    ) -> Result<(Vec<luma_css::Selector>, bool), String> {
        const MARK: &str = "data-luma-scope";
        let mut text = selector.to_owned();
        let mut marked = false;
        if text.contains(":scope") {
            if let Some(element) = self.doc.element_mut(scope) {
                element.set_attr(MARK, "");
                marked = true;
                text = text.replace(":scope", "[data-luma-scope]");
            } else {
                text = text.replace(":scope", ":root");
            }
        }
        if text.contains(":target") {
            let fragment = Url::parse(&self.url)
                .ok()
                .and_then(|u| u.fragment().map(str::to_owned))
                .filter(|f| {
                    !f.is_empty()
                        && f.chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                });
            text = match fragment {
                Some(id) => text.replace(":target", &format!("[id=\"{id}\"]")),
                None => text.replace(":target", ":not(*)"),
            };
        }
        match luma_css::parse_selector_list(&text) {
            Some(selectors) => Ok((selectors, marked)),
            None => {
                if marked && let Some(element) = self.doc.element_mut(scope) {
                    element.remove_attr(MARK);
                }
                Err(format!("SyntaxError: '{selector}' is not a valid selector"))
            }
        }
    }

    /// The elements under `scope` matching `selector`: all of them or the
    /// first. Shadow trees `scope` is outside of are searched only if
    /// `deep`.
    fn query(
        &mut self,
        scope: NodeId,
        selector: &str,
        all: bool,
        deep: bool,
    ) -> Result<Value, String> {
        let (selectors, marked) = self.selectors_for(scope, selector)?;
        let mut matches = self.doc.descendants(scope).filter(|&n| {
            self.doc.get(n).is_element()
                && !self.is_shadow(n)
                && (deep || !self.hidden_from(n, scope))
                && selectors
                    .iter()
                    .any(|s| luma_style::matches_selector(&self.doc, n, s))
        });
        let found = if all {
            Value::List(matches.map(node_value).collect())
        } else {
            matches.next().map_or(Value::Null, node_value)
        };
        if marked && let Some(element) = self.doc.element_mut(scope) {
            element.remove_attr("data-luma-scope");
        }
        Ok(found)
    }

    fn resolve(&self, reference: &str) -> String {
        // The empty reference is the document itself, fragment included.
        if reference.is_empty() {
            return self.url.clone();
        }
        url::Url::parse(&self.url)
            .and_then(|base| base.join(reference))
            .map_or_else(|_| reference.to_owned(), String::from)
    }
}

/// The data of `id` and (if `deep`) its descendants in document order,
/// each with the position in the list of its parent. Never empty.
fn snapshot(doc: &Document, id: NodeId, deep: bool) -> Vec<(usize, NodeData)> {
    let mut out = vec![(0, doc.get(id).data.clone())];
    if deep {
        // Iterative, so deep trees can't overflow the stack.
        let mut stack = vec![(id, 0)];
        while let Some((node, position)) = stack.pop() {
            let from = stack.len();
            for child in doc.children(node) {
                if doc.element(child).is_some_and(|e| e.name == SHADOW_ROOT) {
                    continue;
                }
                stack.push((child, out.len()));
                out.push((position, doc.get(child).data.clone()));
            }
            stack[from..].reverse();
        }
    }
    out
}

fn node_value(id: NodeId) -> Value {
    Value::Number(id.index() as f64)
}

fn optional(id: Option<NodeId>) -> Value {
    id.map_or(Value::Null, node_value)
}

fn string(args: &[Value], i: usize) -> Result<&str, String> {
    match args.get(i) {
        Some(Value::String(s)) => Ok(s),
        _ => Err("expected a string".to_owned()),
    }
}

fn number(args: &[Value], i: usize) -> Result<f64, String> {
    match args.get(i) {
        Some(Value::Number(n)) if n.is_finite() => Ok(*n),
        _ => Err("expected a number".to_owned()),
    }
}

fn numbers(values: &[f32]) -> Value {
    Value::List(
        values
            .iter()
            .map(|v| Value::Number(f64::from(*v)))
            .collect(),
    )
}

/// A URL as the fields of a `URL` object.
fn url_fields(u: &Url) -> Value {
    let hostname = u.host_str().unwrap_or("").to_owned();
    let port = u.port().map_or_else(String::new, |p| p.to_string());
    let host = if port.is_empty() {
        hostname.clone()
    } else {
        format!("{hostname}:{port}")
    };
    let prefixed = |prefix: &str, part: Option<&str>| match part {
        Some(p) if !p.is_empty() => format!("{prefix}{p}"),
        _ => String::new(),
    };
    Value::List(
        [
            u.to_string(),
            format!("{}:", u.scheme()),
            u.username().to_owned(),
            u.password().unwrap_or("").to_owned(),
            host,
            hostname,
            port,
            u.path().to_owned(),
            prefixed("?", u.query()),
            prefixed("#", u.fragment()),
            u.origin().ascii_serialization(),
        ]
        .into_iter()
        .map(Value::String)
        .collect(),
    )
}

/// A finished request as the script sees it:
/// `[status, url, [name, value, ...], text, bytes | null]`, or the error
/// message. `bytes` is the body as one character per byte, present only
/// when the body isn't valid UTF-8 (so binary data survives).
fn response_value(result: Result<FetchResponse, String>) -> Value {
    match result {
        Ok(response) => {
            let headers = response
                .headers
                .into_iter()
                .flat_map(|(n, v)| [Value::String(n), Value::String(v)])
                .collect();
            let (text, binary) = match String::from_utf8(response.bytes) {
                Ok(text) => (text, Value::Null),
                Err(e) => {
                    let bytes = e.into_bytes();
                    (
                        String::from_utf8_lossy(&bytes).into_owned(),
                        Value::String(bytes.iter().map(|&b| char::from(b)).collect()),
                    )
                }
            };
            Value::List(vec![
                Value::Number(f64::from(response.status)),
                Value::String(response.url),
                Value::List(headers),
                Value::String(text),
                binary,
            ])
        }
        Err(message) => Value::String(message),
    }
}

/// `count` bytes from the operating system's random source.
fn random_bytes(count: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = vec![0; count];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .ok()
        .map(|()| bytes)
}

fn truthy(args: &[Value], i: usize) -> bool {
    matches!(args.get(i), Some(Value::Bool(true)))
}

impl Host for DomHost {
    fn call(&mut self, op: &str, args: &[Value]) -> Result<Value, String> {
        Ok(match op {
            // ----- tree, read ----------------------------------------------
            "root" => node_value(self.doc.root()),
            "kind" => {
                let id = self.node(args, 0)?;
                Value::Number(match &self.doc.get(id).data {
                    NodeData::Element(_) if self.is_fragment(id) || self.is_shadow(id) => 11.0,
                    NodeData::Element(_) => 1.0,
                    NodeData::Text(_) => 3.0,
                    NodeData::Comment(_) => 8.0,
                    NodeData::Document => 9.0,
                    NodeData::Doctype { .. } => 10.0,
                })
            }
            "name" => {
                let id = self.node(args, 0)?;
                Value::String(match &self.doc.get(id).data {
                    NodeData::Element(_) if self.is_shadow(id) => "#shadow-root".to_owned(),
                    NodeData::Element(e) => e.name.clone(),
                    NodeData::Text(_) => "#text".to_owned(),
                    NodeData::Comment(_) => "#comment".to_owned(),
                    NodeData::Document => "#document".to_owned(),
                    NodeData::Doctype { name } => name.clone(),
                })
            }
            "parent" => {
                // A shadow root is the top of its tree.
                let id = self.node(args, 0)?;
                optional(self.doc.get(id).parent().filter(|_| !self.is_shadow(id)))
            }
            "first" => {
                let first = self.doc.get(self.node(args, 0)?).first_child();
                optional(self.visible(first, true))
            }
            "last" => {
                let last = self.doc.get(self.node(args, 0)?).last_child();
                optional(self.visible(last, false))
            }
            "next" => {
                let id = self.node(args, 0)?;
                let next = self.doc.get(id).next_sibling();
                optional(self.visible(next, true).filter(|_| !self.is_shadow(id)))
            }
            "prev" => {
                let id = self.node(args, 0)?;
                let prev = self.doc.get(id).prev_sibling();
                optional(self.visible(prev, false).filter(|_| !self.is_shadow(id)))
            }
            "children" => {
                let id = self.node(args, 0)?;
                Value::List(
                    self.doc
                        .children(id)
                        .filter(|&c| !self.is_shadow(c))
                        .map(node_value)
                        .collect(),
                )
            }
            "attach_shadow" => {
                let id = self.node(args, 0)?;
                if !self.doc.get(id).is_element() || self.is_fragment(id) {
                    return Err("NotSupportedError: only elements have shadow roots".to_owned());
                }
                self.has_shadow = true;
                if let Some(root) = self.shadow_root(id) {
                    let declared = self
                        .doc
                        .element_mut(root)
                        .is_some_and(|e| e.remove_attr(luma_dom::DECLARED).is_some());
                    if declared {
                        self.clear(root);
                        self.touch(id);
                        return Ok(node_value(root));
                    }
                    return Err(
                        "NotSupportedError: the element already has a shadow root".to_owned()
                    );
                }
                let root = self.doc.create_element(SHADOW_ROOT, Vec::new());
                match self.doc.get(id).first_child() {
                    Some(first) => self.doc.insert_before(id, root, first),
                    None => self.doc.append_child(id, root),
                }
                self.touch(id);
                node_value(root)
            }
            "shadow_root" => optional(self.shadow_root(self.node(args, 0)?)),
            "shadow_host" => {
                let id = self.node(args, 0)?;
                optional(self.doc.get(id).parent().filter(|_| self.is_shadow(id)))
            }
            "text" => {
                let id = self.node(args, 0)?;
                match &self.doc.get(id).data {
                    NodeData::Comment(text) => Value::String(text.clone()),
                    NodeData::Document | NodeData::Doctype { .. } => Value::Null,
                    _ => Value::String(self.text(id)),
                }
            }
            "html" => {
                let id = self.node(args, 0)?;
                let mut out = String::new();
                if truthy(args, 1) {
                    serialize(&self.doc, id, &mut out);
                } else {
                    serialize_children(&self.doc, id, &mut out);
                }
                Value::String(out)
            }
            "query" => {
                let scope = self.node(args, 0)?;
                self.query(scope, string(args, 1)?, truthy(args, 2), truthy(args, 3))?
            }
            "matches" => {
                let id = self.node(args, 0)?;
                let (selectors, marked) = self.selectors_for(id, string(args, 1)?)?;
                let matched = selectors
                    .iter()
                    .any(|s| luma_style::matches_selector(&self.doc, id, s));
                if marked && let Some(element) = self.doc.element_mut(id) {
                    element.remove_attr("data-luma-scope");
                }
                Value::Bool(matched)
            }
            "by_id" => {
                let wanted = string(args, 0)?;
                optional(self.doc.descendants(self.doc.root()).find(|&n| {
                    self.doc.element(n).is_some_and(|e| e.id() == Some(wanted))
                        && !self.hidden_from(n, self.doc.root())
                }))
            }

            // ----- tree, write ---------------------------------------------
            "create_element" => {
                let name = string(args, 0)?.to_ascii_lowercase();
                node_value(self.doc.create_element(&name, Vec::new()))
            }
            "create_fragment" => node_value(self.doc.create_element(FRAGMENT, Vec::new())),
            "create_text" => node_value(self.doc.create_text(string(args, 0)?)),
            "create_comment" => node_value(self.doc.create_comment(string(args, 0)?)),
            "insert" => {
                let parent = self.node(args, 0)?;
                let child = self.node(args, 1)?;
                let before = self.optional_node(args, 2)?;
                // Already there: nothing to do.
                let node = self.doc.get(child);
                if node.parent() == Some(parent) && node.next_sibling() == before {
                    return Ok(Value::Undefined);
                }
                let was_shown = self.in_document(child);
                self.insert(parent, child, before)?;
                if was_shown {
                    self.touch_document();
                } else {
                    self.touch(parent);
                }
                Value::Undefined
            }
            "remove" => {
                let id = self.node(args, 0)?;
                if self.is_shadow(id) {
                    return Ok(Value::Undefined);
                }
                if self.in_document(id) {
                    self.touch_document();
                }
                self.doc.detach(id);
                Value::Undefined
            }
            "set_text" => {
                let id = self.node(args, 0)?;
                let text = string(args, 1)?;
                // Writing what is already there changes nothing.
                let same = match &self.doc.get(id).data {
                    NodeData::Text(data) | NodeData::Comment(data) => data == text,
                    NodeData::Element(_) => {
                        let mut children = self.doc.children(id).filter(|&c| !self.is_shadow(c));
                        match (children.next(), children.next()) {
                            (None, _) => text.is_empty(),
                            (Some(only), None) => {
                                !text.is_empty() && self.doc.get(only).as_text() == Some(text)
                            }
                            _ => false,
                        }
                    }
                    _ => true,
                };
                if !same {
                    self.set_text(id, text);
                    self.touch(id);
                }
                Value::Undefined
            }
            "set_html" => {
                let id = self.node(args, 0)?;
                if !self.doc.get(id).is_element() {
                    return Err("expected an element".to_owned());
                }
                self.set_inner_html(id, string(args, 1)?);
                self.touch(id);
                Value::Undefined
            }
            "clone" => {
                let id = self.node(args, 0)?;
                if matches!(self.doc.get(id).data, NodeData::Document) {
                    return Err("NotSupportedError: a document can't be cloned".to_owned());
                }
                let copy = snapshot(&self.doc, id, truthy(args, 1));
                node_value(self.build(copy))
            }

            // ----- attributes ----------------------------------------------
            "attr" => {
                let id = self.node(args, 0)?;
                let name = self.attr_name(id, string(args, 1)?);
                self.doc
                    .element(id)
                    .and_then(|e| e.attr(&name))
                    .map_or(Value::Null, |v| Value::String(v.to_owned()))
            }
            "set_attr" => {
                let id = self.node(args, 0)?;
                let name = self.attr_name(id, string(args, 1)?);
                let value = string(args, 2)?;
                if name.is_empty()
                    || name.contains(|c: char| c.is_whitespace() || "/>=".contains(c))
                {
                    return Err(format!(
                        "InvalidCharacterError: '{name}' is not a valid attribute name"
                    ));
                }
                if let Some(element) = self.doc.element_mut(id)
                    && element.attr(&name) != Some(value)
                {
                    let old = element.attr("style").map(str::to_owned);
                    let is_style = name == "style";
                    element.set_attr(name, value);
                    if is_style {
                        self.touch_style(id, old);
                    } else {
                        self.touch(id);
                    }
                }
                Value::Undefined
            }
            "remove_attr" => {
                let id = self.node(args, 0)?;
                let name = self.attr_name(id, string(args, 1)?);
                if let Some(element) = self.doc.element_mut(id)
                    && element.remove_attr(&name).is_some()
                {
                    self.touch(id);
                }
                Value::Undefined
            }
            "attr_names" => {
                let id = self.node(args, 0)?;
                Value::List(self.doc.element(id).map_or_else(Vec::new, |e| {
                    e.attrs
                        .iter()
                        .map(|a| Value::String(a.name.clone()))
                        .collect()
                }))
            }
            "style" => {
                let id = self.node(args, 0)?;
                let property = string(args, 1)?;
                let style = self.doc.element(id).and_then(|e| e.attr("style"));
                Value::String(
                    declarations(style.unwrap_or(""))
                        .into_iter()
                        .rev()
                        .find(|(name, _)| name.eq_ignore_ascii_case(property))
                        .map_or_else(String::new, |(_, value)| value.to_owned()),
                )
            }
            "set_style" => {
                let id = self.node(args, 0)?;
                let property = string(args, 1)?;
                let value = string(args, 2)?.trim();
                let Some(element) = self.doc.element_mut(id) else {
                    return Ok(Value::Undefined);
                };
                let old = element.attr("style").unwrap_or("").to_owned();
                let mut kept: Vec<(&str, &str)> = declarations(&old)
                    .into_iter()
                    .filter(|(name, _)| !name.eq_ignore_ascii_case(property))
                    .collect();
                // A value that would end the declaration early is dropped.
                if !value.is_empty() && declarations(&format!("x:{value}")).len() == 1 {
                    kept.push((property, value));
                }
                let style = kept
                    .iter()
                    .map(|(name, value)| format!("{name}: {value}"))
                    .collect::<Vec<_>>()
                    .join("; ");
                if style != old {
                    let before = element.attr("style").map(str::to_owned);
                    element.set_attr("style", style);
                    self.touch_style(id, before);
                }
                Value::Undefined
            }

            // ----- environment ---------------------------------------------
            "log" => {
                let level = match string(args, 0)? {
                    "warn" => Level::Warn,
                    "error" => Level::Error,
                    _ => Level::Log,
                };
                self.messages.push(ConsoleMessage {
                    level,
                    text: string(args, 1)?.to_owned(),
                });
                Value::Undefined
            }
            "url" => Value::String(self.url.clone()),
            "resolve" => Value::String(self.resolve(string(args, 0)?)),
            "url_parts" => {
                // [protocol, host, hostname, port, pathname, search, hash, origin]
                let parts = match url::Url::parse(&self.resolve(string(args, 0)?)) {
                    Ok(u) => {
                        let hostname = u.host_str().unwrap_or("").to_owned();
                        let port = u.port().map_or_else(String::new, |p| p.to_string());
                        let host = if port.is_empty() {
                            hostname.clone()
                        } else {
                            format!("{hostname}:{port}")
                        };
                        let prefixed = |prefix: &str, part: Option<&str>| match part {
                            Some(p) if !p.is_empty() => format!("{prefix}{p}"),
                            _ => String::new(),
                        };
                        vec![
                            format!("{}:", u.scheme()),
                            host,
                            hostname,
                            port,
                            u.path().to_owned(),
                            prefixed("?", u.query()),
                            prefixed("#", u.fragment()),
                            u.origin().ascii_serialization(),
                        ]
                    }
                    Err(_) => vec![String::new(); 8],
                };
                Value::List(parts.into_iter().map(Value::String).collect())
            }
            "navigate" => {
                self.navigation = Some(self.resolve(string(args, 0)?));
                Value::Undefined
            }
            "viewport" => Value::List(vec![
                Value::Number(f64::from(self.viewport.0)),
                Value::Number(f64::from(self.viewport.1)),
            ]),
            // ----- presentation -------------------------------------------
            "media" => Value::Bool(self.view.media_matches(string(args, 0)?)),
            "rect" => {
                let id = self.node(args, 0)?;
                let (sx, sy) = self.view.scroll;
                match self.view.border_box(&self.doc, self.version, id) {
                    Some(r) => numbers(&[r.x - sx, r.y - sy, r.width, r.height]),
                    None => Value::Null,
                }
            }
            "box" => {
                // [offsetLeft, offsetTop, offsetWidth, offsetHeight,
                //  clientLeft, clientTop, clientWidth, clientHeight]
                let id = self.node(args, 0)?;
                let version = self.version;
                let Some(border) = self.view.border_box(&self.doc, version, id) else {
                    return Ok(Value::Null);
                };
                let padding = self
                    .view
                    .padding_box(&self.doc, version, id)
                    .unwrap_or(border);
                let origin = self
                    .view
                    .offset_parent(&self.doc, version, id)
                    .and_then(|p| self.view.padding_box(&self.doc, version, p))
                    .unwrap_or_default();
                numbers(&[
                    border.x - origin.x,
                    border.y - origin.y,
                    border.width,
                    border.height,
                    padding.x - border.x,
                    padding.y - border.y,
                    padding.width,
                    padding.height,
                ])
            }
            "element_at" => {
                // Viewport coordinates, as `elementFromPoint` takes them.
                let (x, y) = (number(args, 0)? as f32, number(args, 1)? as f32);
                let (sx, sy) = self.view.scroll;
                optional(
                    self.view
                        .element_at(&self.doc, self.version, x + sx, y + sy),
                )
            }
            "offset_parent" => {
                let id = self.node(args, 0)?;
                optional(self.view.offset_parent(&self.doc, self.version, id))
            }
            "computed" => {
                let id = self.node(args, 0)?;
                let property = string(args, 1)?.to_ascii_lowercase();
                let property = if property.starts_with("--") {
                    string(args, 1)?.to_owned()
                } else {
                    property
                };
                Value::String(self.view.computed(&self.doc, self.version, id, &property))
            }
            "doc_size" => {
                let (w, h) = self.view.document_size(&self.doc, self.version);
                numbers(&[w, h])
            }
            "scroll" => numbers(&[self.view.scroll.0, self.view.scroll.1]),
            "scroll_to" => {
                let (x, y) = (number(args, 0)?, number(args, 1)?);
                let before = self.view.scroll;
                self.view
                    .scroll_to(&self.doc, self.version, x as f32, y as f32);
                self.scrolled |= self.view.scroll != before;
                Value::Undefined
            }
            "el_scroll" => {
                // [scrollLeft, scrollTop, scrollWidth, scrollHeight]
                let id = self.node(args, 0)?;
                let (x, y) = self
                    .view
                    .element_scroll
                    .get(&id)
                    .copied()
                    .unwrap_or_default();
                let version = self.version;
                let size = self
                    .view
                    .padding_box(&self.doc, version, id)
                    .unwrap_or_default();
                let (more_x, more_y) = self.view.scroll_range(&self.doc, version, id);
                numbers(&[x, y, size.width + x + more_x, size.height + y + more_y])
            }
            "el_scroll_to" => {
                let id = self.node(args, 0)?;
                let (x, y) = (number(args, 1)? as f32, number(args, 2)? as f32);
                let (old_x, old_y) = self
                    .view
                    .element_scroll
                    .get(&id)
                    .copied()
                    .unwrap_or_default();
                // Only scroll containers scroll.
                if !self.view.is_scroller(&self.doc, self.version, id) {
                    return Ok(Value::Undefined);
                }
                let (more_x, more_y) = self.view.scroll_range(&self.doc, self.version, id);
                let to = (x.clamp(0.0, old_x + more_x), y.clamp(0.0, old_y + more_y));
                if to != (old_x, old_y) {
                    // The script reads back what it set; the page moves
                    // the boxes when the script is done.
                    self.view.set_element_scroll(id, to);
                    self.element_scrolls.push((id, to.0, to.1));
                }
                Value::Undefined
            }
            "dark" => Value::Bool(self.view.color_scheme == luma_style::ColorScheme::Dark),

            // ----- storage and cookies ------------------------------------
            "storage" => {
                // (local?, action, key?, value?)
                let local = truthy(args, 0);
                match string(args, 1)? {
                    "keys" => self.with_storage(local, |s| {
                        Value::List(s.iter().map(|(k, _)| Value::String(k.clone())).collect())
                    }),
                    "get" => {
                        let key = string(args, 2)?.to_owned();
                        self.with_storage(local, |s| {
                            s.iter()
                                .find(|(k, _)| *k == key)
                                .map_or(Value::Null, |(_, v)| Value::String(v.clone()))
                        })
                    }
                    "set" => {
                        let (key, value) =
                            (string(args, 2)?.to_owned(), string(args, 3)?.to_owned());
                        let stored = self.with_storage(local, |s| {
                            let used: usize = s
                                .iter()
                                .filter(|(k, _)| *k != key)
                                .map(|(k, v)| k.len() + v.len())
                                .sum();
                            if used + key.len() + value.len() > MAX_STORAGE_BYTES {
                                return false;
                            }
                            match s.iter_mut().find(|(k, _)| *k == key) {
                                Some(entry) => entry.1 = value,
                                None => s.push((key, value)),
                            }
                            true
                        });
                        if !stored {
                            return Err("QuotaExceededError: the storage is full".to_owned());
                        }
                        Value::Undefined
                    }
                    "remove" => {
                        let key = string(args, 2)?.to_owned();
                        self.with_storage(local, |s| s.retain(|(k, _)| *k != key));
                        Value::Undefined
                    }
                    "clear" => {
                        self.with_storage(local, Vec::clear);
                        Value::Undefined
                    }
                    other => return Err(format!("unknown storage action '{other}'")),
                }
            }
            "cookie" => Value::String(
                self.page_url()
                    .map(|u| luma_loader::cookies::for_script(&u))
                    .unwrap_or_default(),
            ),
            "set_cookie" => {
                if let Ok(url) = self.page_url()
                    && matches!(url.scheme(), "http" | "https")
                {
                    luma_loader::cookies::set_from_script(&url, string(args, 0)?);
                }
                Value::Undefined
            }
            "recorded" => match luma_loader::replay::recorded() {
                Some(time) => Value::String(time.to_owned()),
                None => Value::Undefined,
            },
            "random" => {
                // Bytes from the system, as numbers; null if there is no
                // source of them (then `crypto` reports failure).
                let count = number(args, 0)?.clamp(0.0, 65_536.0) as usize;
                match random_bytes(count) {
                    Some(bytes) => Value::List(
                        bytes
                            .into_iter()
                            .map(|b| Value::Number(f64::from(b)))
                            .collect(),
                    ),
                    None => Value::Null,
                }
            }

            // ----- URLs and history ---------------------------------------
            "url_parse" => {
                // [href, protocol, username, password, host, hostname,
                //  port, pathname, search, hash, origin], or null.
                let input = string(args, 0)?;
                let parsed = match args.get(1) {
                    Some(Value::String(base)) => Url::parse(base).and_then(|b| b.join(input)),
                    _ => Url::parse(input),
                };
                parsed.map_or(Value::Null, |u| url_fields(&u))
            }
            "url_set" => {
                // (href, part, value): the URL with one part replaced.
                let Ok(mut url) = Url::parse(string(args, 0)?) else {
                    return Ok(Value::Null);
                };
                let value = string(args, 2)?;
                // Setters that fail leave the URL as it was, as in browsers.
                match string(args, 1)? {
                    "protocol" => {
                        let _ = url.set_scheme(value.trim_end_matches(':'));
                    }
                    "username" => {
                        let _ = url.set_username(value);
                    }
                    "password" => {
                        let _ = url.set_password((!value.is_empty()).then_some(value));
                    }
                    "host" => {
                        let (host, port) = match value.rsplit_once(':') {
                            Some((h, p)) if p.bytes().all(|b| b.is_ascii_digit()) => (h, Some(p)),
                            _ => (value, None),
                        };
                        let _ = url.set_host(Some(host));
                        if let Some(port) = port {
                            let _ = url.set_port(port.parse().ok());
                        }
                    }
                    "hostname" => {
                        let _ = url.set_host(Some(value));
                    }
                    "port" => {
                        let _ = url.set_port(value.parse().ok());
                    }
                    "pathname" => url.set_path(value),
                    "search" => {
                        let query = value.trim_start_matches('?');
                        url.set_query((!query.is_empty()).then_some(query));
                    }
                    "hash" => {
                        let fragment = value.trim_start_matches('#');
                        url.set_fragment((!fragment.is_empty()).then_some(fragment));
                    }
                    _ => {}
                }
                url_fields(&url)
            }
            "history" => {
                // `pushState`/`replaceState`: the document's URL changes,
                // within its origin, without loading anything.
                let page = self.page_url()?;
                let target = page
                    .join(string(args, 0)?)
                    .map_err(|e| format!("SecurityError: invalid URL: {e}"))?;
                // Local files have no origin to share; the same file does.
                let same = if page.origin().is_tuple() {
                    target.origin() == page.origin()
                } else {
                    target.scheme() == page.scheme() && target.path() == page.path()
                };
                if !same {
                    return Err(format!(
                        "SecurityError: a history entry for '{target}' can't be created \
                         in a document at '{page}'"
                    ));
                }
                self.url = target.to_string();
                self.url_changed = true;
                Value::Undefined
            }

            // ----- network ------------------------------------------------
            "fetch" => {
                let fetch = self.fetch_from(args)?;
                self.enqueue(fetch)
            }
            // Its own operation, so that nothing a page passes to `fetch`
            // can ask for what only running a script may have.
            "fetch_script" => {
                let page = self.page_url()?;
                let fetch = Fetch {
                    method: "GET".to_owned(),
                    url: page.join(string(args, 0)?).map_err(|e| e.to_string())?,
                    headers: Vec::new(),
                    body: None,
                    mode: Mode::Script,
                    credentials: Credentials::SameOrigin,
                    page,
                };
                self.enqueue(fetch)
            }
            "fetch_sync" => response_value(self.fetch_from(args)?.run()),
            "fetch_result" => {
                let id = number(args, 0)? as u32;
                match self.results.remove(&id) {
                    Some(result) => response_value(result),
                    None => Value::Null,
                }
            }
            "import_map" => {
                let key = string(args, 0)?.to_owned();
                let target = self.resolve(string(args, 1)?);
                self.import_map.retain(|(k, _)| *k != key);
                self.import_map.push((key, target));
                // Longest keys first, so the most specific prefix wins.
                self.import_map
                    .sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));
                Value::Undefined
            }
            "module_resolve" => {
                Value::String(self.resolve_module(string(args, 0)?, string(args, 1)?)?)
            }
            "module_source" => {
                if let Some(source) = self.module_cache.get(string(args, 0)?) {
                    return Ok(Value::String(source.clone()));
                }
                let page = self.page_url()?;
                let url = Url::parse(string(args, 0)?).map_err(|e| e.to_string())?;
                let fetch = Fetch {
                    method: "GET".to_owned(),
                    url,
                    headers: Vec::new(),
                    body: None,
                    mode: Mode::Script,
                    credentials: Credentials::SameOrigin,
                    page,
                };
                let response = fetch.run()?;
                if !(200..300).contains(&response.status) {
                    return Err(format!("{}: HTTP {}", response.url, response.status));
                }
                Value::String(String::from_utf8_lossy(&response.bytes).into_owned())
            }
            "module_sources" => {
                // Several modules at once: one level of an import graph.
                let page = self.page_url()?;
                let mut fetches = Vec::new();
                // Sources already in hand, by position.
                let mut ready: Vec<Option<String>> = Vec::new();
                for arg in args {
                    let Value::String(url) = arg else {
                        return Err("expected a string".to_owned());
                    };
                    ready.push(self.module_cache.get(url).cloned());
                    if ready.last().is_some_and(Option::is_some) {
                        continue;
                    }
                    fetches.push(Fetch {
                        method: "GET".to_owned(),
                        url: Url::parse(url).map_err(|e| format!("{url}: {e}"))?,
                        headers: Vec::new(),
                        body: None,
                        mode: Mode::Script,
                        credentials: Credentials::SameOrigin,
                        page: page.clone(),
                    });
                }
                let results: Vec<Result<FetchResponse, String>> = std::thread::scope(|scope| {
                    let running: Vec<_> = fetches
                        .iter()
                        .map(|fetch| scope.spawn(move || fetch.run()))
                        .collect();
                    running
                        .into_iter()
                        .map(|r| {
                            r.join()
                                .unwrap_or_else(|_| Err("request failed".to_owned()))
                        })
                        .collect()
                });
                let mut results = results.into_iter();
                let mut sources = Vec::new();
                for source in ready {
                    let text = match source {
                        Some(text) => text,
                        None => {
                            let response = results
                                .next()
                                .unwrap_or_else(|| Err("request failed".to_owned()))?;
                            if !(200..300).contains(&response.status) {
                                return Err(format!("{}: HTTP {}", response.url, response.status));
                            }
                            String::from_utf8_lossy(&response.bytes).into_owned()
                        }
                    };
                    sources.push(Value::String(text));
                }
                Value::List(sources)
            }
            "current_script" => optional(self.current_script),
            "script_started" => {
                // Whether the script element already ran; it has now.
                let id = self.node(args, 0)?;
                Value::Bool(!self.started_scripts.insert(id))
            }
            "user_agent" => Value::String(luma_loader::http::USER_AGENT.to_owned()),
            "supports" => {
                // `CSS.supports`: style a one-element document with a rule
                // inside `@supports` and see whether it applied.
                let condition = string(args, 0)?;
                if condition.contains(['{', '}']) {
                    return Ok(Value::Bool(false));
                }
                let sheet = luma_css::parse_stylesheet(&format!(
                    "@supports {condition} {{ html {{ --luma-supported: 1 }} }}"
                ));
                let doc = luma_html::parse("");
                let styles =
                    luma_style::style_document(&doc, &[sheet], luma_style::Viewport::default());
                let html = doc
                    .descendants(doc.root())
                    .find(|&n| doc.get(n).is_element());
                Value::Bool(
                    html.and_then(|n| styles.get(n))
                        .is_some_and(|s| s.custom.get("--luma-supported").is_some()),
                )
            }
            _ => return Err(format!("unknown host operation '{op}'")),
        })
    }
}

/// The `name: value` pairs of a `style` attribute, split at the semicolons
/// outside strings and brackets (so `url(data:a;b)` stays whole).
fn declarations(style: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut depth = 0u32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in style.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match (quote, c) {
            (_, '\\') => escaped = true,
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(' | '[' | '{') => depth += 1,
            (None, ')' | ']' | '}') => depth = depth.saturating_sub(1),
            (None, ';') if depth == 0 => {
                out.extend(declaration(&style[start..i]));
                start = i + 1;
            }
            _ => {}
        }
    }
    out.extend(declaration(&style[start..]));
    out
}

fn declaration(piece: &str) -> Option<(&str, &str)> {
    let (name, value) = piece.split_once(':')?;
    let (name, value) = (name.trim(), value.trim());
    (!name.is_empty() && !value.is_empty()).then_some((name, value))
}

/// Elements with no end tag ([HTML §13.1.2][void]).
///
/// [void]: https://html.spec.whatwg.org/multipage/syntax.html#void-elements
const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr",
];

/// Serialise the children of `id` as HTML ([HTML §13.3][serialise]).
///
/// [serialise]: https://html.spec.whatwg.org/multipage/parsing.html#serialising-html-fragments
fn serialize_children(doc: &Document, id: NodeId, out: &mut String) {
    enum Step {
        Open(NodeId),
        Close(NodeId),
    }
    // Iterative, so deep trees can't overflow the stack.
    let mut stack: Vec<Step> = doc.children(id).map(Step::Open).collect();
    stack.reverse();
    while let Some(step) = stack.pop() {
        match step {
            Step::Open(node) => match &doc.get(node).data {
                // Shadow trees are not part of their host's markup.
                NodeData::Element(element) if element.name == SHADOW_ROOT => {}
                NodeData::Element(element) => {
                    open_tag(element.name.as_str(), &element.attrs, out);
                    if VOID.contains(&element.name.as_str()) {
                        continue;
                    }
                    stack.push(Step::Close(node));
                    let from = stack.len();
                    stack.extend(doc.children(node).map(Step::Open));
                    stack[from..].reverse();
                }
                NodeData::Text(text) => {
                    let raw = doc
                        .get(node)
                        .parent()
                        .and_then(|p| doc.element(p))
                        .is_some_and(|e| matches!(e.name.as_str(), "script" | "style"));
                    if raw {
                        out.push_str(text);
                    } else {
                        escape(text, false, out);
                    }
                }
                NodeData::Comment(text) => {
                    out.push_str("<!--");
                    out.push_str(text);
                    out.push_str("-->");
                }
                NodeData::Doctype { name } => {
                    out.push_str("<!DOCTYPE ");
                    out.push_str(name);
                    out.push('>');
                }
                NodeData::Document => {}
            },
            Step::Close(node) => {
                if let Some(element) = doc.element(node) {
                    out.push_str("</");
                    out.push_str(&element.name);
                    out.push('>');
                }
            }
        }
    }
}

/// Serialise `id` itself, with its subtree.
fn serialize(doc: &Document, id: NodeId, out: &mut String) {
    match &doc.get(id).data {
        NodeData::Element(element) => {
            open_tag(&element.name, &element.attrs, out);
            if !VOID.contains(&element.name.as_str()) {
                serialize_children(doc, id, out);
                out.push_str("</");
                out.push_str(&element.name);
                out.push('>');
            }
        }
        NodeData::Text(text) => escape(text, false, out),
        _ => serialize_children(doc, id, out),
    }
}

fn open_tag(name: &str, attrs: &[Attribute], out: &mut String) {
    out.push('<');
    out.push_str(name);
    for attr in attrs {
        out.push(' ');
        out.push_str(&attr.name);
        out.push_str("=\"");
        escape(&attr.value, true, out);
        out.push('"');
    }
    out.push('>');
}

fn escape(text: &str, attribute: bool, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '"' if attribute => out.push_str("&quot;"),
            '<' if !attribute => out.push_str("&lt;"),
            '>' if !attribute => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
}

/// The name of the first tag in `html`, past whitespace and comments;
/// empty if something else comes first.
fn first_tag(html: &str) -> String {
    let mut rest = html.trim_start();
    while let Some(comment) = rest.strip_prefix("<!--") {
        rest = comment
            .split_once("-->")
            .map_or("", |(_, after)| after.trim_start());
    }
    rest.strip_prefix('<')
        .unwrap_or("")
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(html: &str) -> DomHost {
        let mut host = DomHost::new("https://example.com/a/b.html?q=1#top", (800.0, 600.0));
        host.doc = luma_html::parse(html);
        host
    }

    fn call(host: &mut DomHost, op: &str, args: &[Value]) -> Result<Value, String> {
        host.call(op, args)
    }

    fn s(text: &str) -> Value {
        Value::String(text.to_owned())
    }

    fn find(host: &mut DomHost, selector: &str) -> Value {
        let root = call(host, "root", &[]).unwrap();
        call(host, "query", &[root, s(selector), Value::Bool(false)]).unwrap()
    }

    #[test]
    fn style_attributes_split_outside_strings_and_brackets() {
        assert_eq!(
            declarations("color: red; background: url(data:a;b) ; content: 'x;y';;bad"),
            vec![
                ("color", "red"),
                ("background", "url(data:a;b)"),
                ("content", "'x;y'"),
            ]
        );
    }

    #[test]
    fn set_style_replaces_one_declaration() {
        let mut h = host("<p style='color: red; margin: 0'>x");
        let p = find(&mut h, "p");
        call(&mut h, "set_style", &[p.clone(), s("color"), s("blue")]).unwrap();
        call(&mut h, "set_style", &[p.clone(), s("margin"), s("")]).unwrap();
        // A value can't smuggle in a second declaration.
        call(
            &mut h,
            "set_style",
            &[p.clone(), s("width"), s("1px; height: 9px")],
        )
        .unwrap();
        assert_eq!(
            call(&mut h, "attr", &[p.clone(), s("style")]).unwrap(),
            s("color: blue")
        );
        assert_eq!(call(&mut h, "style", &[p, s("color")]).unwrap(), s("blue"));
    }

    #[test]
    fn html_round_trips() {
        let mut h = host("<div id=a><p class='x \"y\"'>1 &lt; 2 &amp; 3<br><!--c--></p></div>");
        let div = find(&mut h, "#a");
        let inner = call(&mut h, "html", &[div.clone(), Value::Bool(false)]).unwrap();
        assert_eq!(
            inner,
            s("<p class=\"x &quot;y&quot;\">1 &lt; 2 &amp; 3<br><!--c--></p>")
        );
        call(
            &mut h,
            "set_html",
            &[div.clone(), s("<b>new</b> text<style>p{}</style>")],
        )
        .unwrap();
        assert_eq!(
            call(&mut h, "html", &[div, Value::Bool(true)]).unwrap(),
            s("<div id=\"a\"><b>new</b> text<style>p{}</style></div>")
        );
    }

    #[test]
    fn table_parts_parse_in_their_context() {
        let mut h = host("<table><tbody id=b></tbody></table>");
        let body = find(&mut h, "#b");
        call(
            &mut h,
            "set_html",
            &[body.clone(), s("<tr><td>1</td></tr>")],
        )
        .unwrap();
        assert_eq!(
            call(&mut h, "html", &[body, Value::Bool(false)]).unwrap(),
            s("<tr><td>1</td></tr>")
        );
    }

    #[test]
    fn bad_insertions_are_errors_not_panics() {
        let mut h = host("<div id=a><p id=b></p></div><i id=c></i>");
        let (a, b, c) = (find(&mut h, "#a"), find(&mut h, "#b"), find(&mut h, "#c"));
        let insert = |h: &mut DomHost, args: &[Value]| call(h, "insert", args);
        // Into itself, into its own descendant, before a non-child.
        assert!(insert(&mut h, &[a.clone(), a.clone()]).is_err());
        assert!(insert(&mut h, &[b.clone(), a.clone()]).is_err());
        assert!(insert(&mut h, &[a.clone(), c.clone(), c.clone()]).is_err());
        // Not nodes at all.
        assert!(insert(&mut h, &[Value::Number(1e9), a.clone()]).is_err());
        assert!(insert(&mut h, &[s("x"), a.clone()]).is_err());
        assert!(insert(&mut h, &[Value::Number(-1.0), a.clone()]).is_err());
        assert!(insert(&mut h, &[Value::Number(1.5), a.clone()]).is_err());
        assert!(!h.changed);
        // A real move.
        insert(&mut h, &[a.clone(), c, b]).unwrap();
        assert!(h.changed);
        assert_eq!(
            call(&mut h, "html", &[a, Value::Bool(false)]).unwrap(),
            s("<i id=\"c\"></i><p id=\"b\"></p>")
        );
        assert!(call(&mut h, "nonsense", &[]).is_err());
    }

    #[test]
    fn clones_are_detached_copies() {
        let mut h = host("<ul id=a><li>1<li>2</ul>");
        let a = find(&mut h, "#a");
        let shallow = call(&mut h, "clone", &[a.clone(), Value::Bool(false)]).unwrap();
        let deep = call(&mut h, "clone", &[a, Value::Bool(true)]).unwrap();
        assert_eq!(
            call(&mut h, "parent", std::slice::from_ref(&deep)).unwrap(),
            Value::Null
        );
        assert_eq!(
            call(&mut h, "html", &[shallow, Value::Bool(true)]).unwrap(),
            s("<ul id=\"a\"></ul>")
        );
        assert_eq!(
            call(&mut h, "html", &[deep, Value::Bool(true)]).unwrap(),
            s("<ul id=\"a\"><li>1</li><li>2</li></ul>")
        );
    }

    #[test]
    fn urls_resolve_against_the_document() {
        let mut h = host("");
        assert_eq!(
            call(&mut h, "resolve", &[s("../c.png")]).unwrap(),
            s("https://example.com/c.png")
        );
        let Value::List(parts) = call(&mut h, "url_parts", &[s("")]).unwrap() else {
            panic!("a list");
        };
        assert_eq!(
            parts,
            [
                "https:",
                "example.com",
                "example.com",
                "",
                "/a/b.html",
                "?q=1",
                "#top",
                "https://example.com"
            ]
            .map(s)
        );
        call(&mut h, "navigate", &[s("/next")]).unwrap();
        assert_eq!(h.navigation.as_deref(), Some("https://example.com/next"));
    }
}
