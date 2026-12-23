//! A loaded page: the document plus everything derived from it for one
//! viewport, and how far it is scrolled.

use std::collections::HashMap;
use std::sync::Arc;

use luma_css::Stylesheet;
use luma_dom::{Document, NodeId};
use luma_layout::{ImageMap, LayoutTree};
use luma_loader::Url;
use luma_paint::{Canvas, DisplayItem};
use luma_style::{StyleMap, Viewport};
use luma_text::FontContext;

/// How far one wheel notch or arrow key scrolls, in CSS pixels.
pub const LINE_HEIGHT: f32 = 40.0;

/// The share of the viewport one Page Up / Page Down scrolls, leaving a
/// little of the previous screen visible for context.
pub const PAGE_FRACTION: f32 = 0.875;

/// How long after the user's last scroll of an element it snaps.
const SNAP_AFTER: std::time::Duration = std::time::Duration::from_millis(150);

/// A request to scroll.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Scroll {
    /// By whole lines, `(right, down)`.
    Lines(f32, f32),
    /// By CSS pixels, `(right, down)`.
    Pixels(f32, f32),
    /// Down by viewport heights; negative is up.
    Pages(f32),
    /// To the top of the document.
    Top,
    /// To the bottom of the document.
    Bottom,
}

/// A document with its styles, layout, and display list for the current
/// viewport.
pub struct Page {
    url: Url,
    doc: Document,
    sheets: Vec<Stylesheet>,
    images: ImageMap,
    fonts: Arc<FontContext>,
    viewport: Viewport,
    styles: StyleMap,
    tree: LayoutTree,
    list: Vec<DisplayItem>,
    /// Decoded background images.
    backgrounds: crate::images::Backgrounds,
    /// Light or dark, for `prefers-color-scheme`.
    color_scheme: luma_style::ColorScheme,
    /// Hovered, active and focused elements.
    state: luma_style::ElementState,
    /// Boxes in paint order, for hit testing.
    order: Vec<luma_paint::PaintedBox>,
    scroll_x: f32,
    scroll_y: f32,
    /// A smooth scroll in progress.
    smooth: Option<SmoothScroll>,
    /// The document timeline, for animations and transitions.
    timeline: luma_style::Timeline,
    /// When the timeline started.
    started: std::time::Instant,
    /// A fixed timeline time instead of the clock (tests).
    #[cfg(test)]
    clock: Option<f32>,
    /// Whether the last tick took the fast path (tests).
    #[cfg(test)]
    fast_ticks: usize,
    /// How many full restyles there have been (tests).
    #[cfg(test)]
    restyles: usize,
    /// How many times inline style changes were patched in (tests).
    #[cfg(test)]
    inline_patches: usize,
    /// Query container sizes from the last layout.
    containers: luma_style::ContainerSizes,
    /// What restyling can reuse; starts over when `sheets` change.
    styling: luma_style::StyleCache,
    /// Rendered strips of the page, reused while scrolling.
    tiles: std::cell::RefCell<Tiles>,
    /// The painted `position: fixed` layer, by (width, height, scale
    /// bits), with the rows it covers.
    #[allow(clippy::type_complexity)]
    fixed_layer:
        std::cell::RefCell<Option<((u32, u32, u32), Canvas, Option<std::ops::Range<usize>>)>>,
    /// The page's script environment, if it has scripts.
    script: Option<luma_js::Runtime>,
    /// When the next script timer is due, in milliseconds on the
    /// timeline.
    next_timer: Option<f64>,
    /// Whether console output is printed (`--verbose`).
    console: bool,
    /// Whether scripts have requests in flight.
    io_pending: bool,
    /// The scroll position scripts were last told of.
    notified_scroll: (f32, f32),
    /// Whether a script changed the URL since the browser last asked.
    url_changed: bool,
    /// Whether scripts changed the document in answer to scrolling, and
    /// the restyle is waiting for the next frame: scroll events can come
    /// several to a frame, and one restyle serves them all.
    restyle_pending: bool,
    /// The element the user last scrolled, and when: it snaps (CSS
    /// Scroll Snap) once they stop.
    user_scrolled: Option<(NodeId, std::time::Instant)>,
    /// How far each scrolled element's contents are scrolled, `(x, y)`.
    /// Layout knows nothing of it: the offsets are applied to the box
    /// tree after every layout.
    element_scroll: HashMap<NodeId, (f32, f32)>,
    /// What the document referred to (stylesheets, images) when its
    /// resources were last loaded, as a hash: see [`resource_signature`].
    resources_for: u64,
    /// A reload of the document's resources in progress, after scripts
    /// changed what it refers to.
    reloading: Option<std::sync::mpsc::Receiver<crate::navigate::Resources>>,
}

/// The default styles of a colour scheme: nothing for light; for dark, if
/// the page says it supports it, what browsers use for a dark page.
pub(crate) fn scheme_defaults(doc: &Document, scheme: luma_style::ColorScheme) -> Stylesheet {
    let supports_dark = doc.descendants(doc.root()).any(|n| {
        doc.element(n).is_some_and(|e| {
            e.name == "meta"
                && e.attr("name")
                    .is_some_and(|v| v.eq_ignore_ascii_case("color-scheme"))
                && e.attr("content").is_some_and(|c| {
                    c.to_ascii_lowercase()
                        .split_whitespace()
                        .any(|w| w == "dark")
                })
        })
    });
    let css = if scheme == luma_style::ColorScheme::Dark && supports_dark {
        // `:where()` keeps these as weak as the UA sheet's rules: any
        // rule of the page wins.
        ":where(:root) { color: #fff; background-color: #121212 } \
         :where(:link) { color: #9e9eff } \
         :where(input, textarea, select) { color: #fff; background-color: #3b3b3b; border-color: #858585 } \
         :where(button, input[type=submit i], input[type=button i], input[type=reset i]) \
         { color: #fff; background-color: #6b6b6b }"
    } else {
        ""
    };
    // In the first layer, which loses to every other author rule, even
    // layered ones.
    luma_css::parse_stylesheet(&format!("@layer luma-defaults {{ {css} }}"))
}

/// How tall one cached strip of the page is, in CSS pixels.
const TILE_HEIGHT: f32 = 256.0;

/// The strip cache holds at most this many bytes of pixels (and at least
/// a screenful of strips).
const TILE_BUDGET: usize = 192 << 20;

/// How long a smooth scroll (keys, wheel notches) takes, in seconds.
const SMOOTH_SCROLL_SECONDS: f32 = 0.15;

/// A scroll animating from one position to another.
#[derive(Debug, Clone, Copy, PartialEq)]
struct SmoothScroll {
    from: (f32, f32),
    to: (f32, f32),
    start: f32,
}

/// At most this many separate areas of one strip are repainted after an
/// animation step; more are merged.
const MAX_DIRTY_PER_STRIP: usize = 6;

/// Strips wider than this many device pixels aren't made to cover the
/// whole document width; they cover the viewport at one scroll position.
const MAX_STRIP_WIDTH: u32 = 8192;

/// Strips of the page's scrolling content rendered at one width, scale
/// and left edge, by index from the top.
#[derive(Default)]
struct Tiles {
    /// `(strip width in device pixels, scale bits, left edge bits)`.
    key: (u32, u32, u32),
    strips: HashMap<i64, Canvas>,
    /// Indices in order of last use, oldest first.
    used: Vec<i64>,
    /// Parts of cached strips (document coordinates) to paint again
    /// before they are used: what animations changed.
    dirty: HashMap<i64, Vec<luma_layout::Rect>>,
}

impl Page {
    /// Style and lay out `doc`, loaded from `url`, for `viewport`.
    /// `sheets` are the linked stylesheets, as passed to
    /// [`luma_style::style_document`], and `images` the decoded `<img>`
    /// images.
    pub fn new(
        url: Url,
        doc: Document,
        sheets: Vec<Stylesheet>,
        images: ImageMap,
        fonts: Arc<FontContext>,
        viewport: Viewport,
    ) -> Self {
        Self::new_in(
            url,
            doc,
            sheets,
            images,
            fonts,
            viewport,
            luma_style::ColorScheme::Light,
        )
    }

    /// [`Page::new`] for a light or dark `color_scheme`, which
    /// `prefers-color-scheme` media queries see. A page that declares
    /// support for dark mode (`<meta name="color-scheme">` naming `dark`)
    /// also gets dark defaults: a dark canvas, light text, and lighter
    /// links.
    pub fn new_in(
        url: Url,
        doc: Document,
        sheets: Vec<Stylesheet>,
        images: ImageMap,
        fonts: Arc<FontContext>,
        viewport: Viewport,
        color_scheme: luma_style::ColorScheme,
    ) -> Self {
        Self::scripted(
            url,
            doc,
            sheets,
            images,
            fonts,
            viewport,
            color_scheme,
            &crate::scripts::PageScripts::default(),
            false,
        )
    }

    /// [`Page::new_in`] for a document with `scripts`, which run before
    /// the first layout. `console` prints what they log on stderr.
    #[allow(clippy::too_many_arguments)]
    pub fn scripted(
        url: Url,
        mut doc: Document,
        mut sheets: Vec<Stylesheet>,
        images: ImageMap,
        fonts: Arc<FontContext>,
        viewport: Viewport,
        color_scheme: luma_style::ColorScheme,
        scripts: &crate::scripts::PageScripts,
        console: bool,
    ) -> Self {
        // The first sheet is reserved for the scheme's defaults.
        sheets.insert(0, scheme_defaults(&doc, color_scheme));
        sheets.extend(crate::scripts::noscript_sheet());
        // What the caller loaded resources for: the document as parsed.
        let parsed_signature = (!scripts.is_empty()).then(|| resource_signature(&doc));
        let mut script = crate::scripts::start(
            &mut doc,
            &url,
            viewport,
            scripts,
            crate::scripts::Resources {
                sheets: sheets.clone(),
                fonts: fonts.clone(),
                images: images.clone(),
                color_scheme,
            },
        );
        // Timers due at once (`setTimeout(f, 0)`) run before the first
        // frame.
        let next_timer = script.as_mut().and_then(|s| {
            let next = s.run_timers(&mut doc, 0.0);
            s.take_changed();
            crate::scripts::flush_console(s, console);
            next
        });
        let io_pending = script.as_mut().is_some_and(|s| s.has_pending_io());
        let script_scroll = script.as_mut().and_then(|s| s.take_scroll());
        let script_element_scrolls = script
            .as_mut()
            .map(|s| s.take_element_scrolls())
            .unwrap_or_default();
        let mut url = url;
        if let Some(changed) = script.as_mut().and_then(|s| s.take_url_change())
            && let Ok(changed) = Url::parse(&changed)
        {
            url = changed;
        }
        let mut timeline = luma_style::Timeline::new();
        let mut containers = luma_style::ContainerSizes::new();
        let mut styling = luma_style::StyleCache::default();
        // An `autofocus` control starts with the focus.
        let state = luma_style::ElementState {
            focus: doc.descendants(doc.root()).find(|&n| {
                doc.element(n).is_some_and(|e| e.has_attr("autofocus"))
                    && crate::forms::control(&doc, n).is_some()
            }),
            ..luma_style::ElementState::default()
        };
        let (styles, tree) = luma_layout::style_and_layout_from(
            &doc,
            &sheets,
            &luma_style::MediaEnvironment {
                state,
                color_scheme,
                ..luma_style::MediaEnvironment::new(viewport)
            },
            &mut timeline,
            &fonts,
            &images,
            &mut containers,
            &mut styling,
        );
        let list = luma_paint::build_display_list(&tree, &fonts);
        let order = luma_paint::paint_order(&tree, &fonts);
        Page {
            url,
            doc,
            sheets,
            images,
            fonts,
            viewport,
            styles,
            tree,
            list,
            backgrounds: crate::images::Backgrounds::new(),
            color_scheme,
            state,
            order,
            scroll_x: 0.0,
            scroll_y: 0.0,
            smooth: None,
            timeline,
            started: std::time::Instant::now(),
            #[cfg(test)]
            clock: None,
            #[cfg(test)]
            fast_ticks: 0,
            #[cfg(test)]
            restyles: 0,
            #[cfg(test)]
            inline_patches: 0,
            containers,
            styling,
            tiles: std::cell::RefCell::new(Tiles::default()),
            fixed_layer: std::cell::RefCell::new(None),
            script,
            next_timer,
            console,
            io_pending,
            notified_scroll: (0.0, 0.0),
            url_changed: false,
            restyle_pending: false,
            user_scrolled: None,
            element_scroll: HashMap::new(),
            resources_for: 0,
            reloading: None,
        }
        .scrolled_by_script(script_scroll)
        .with_resources_as_parsed(&parsed_signature)
        .with_elements_scrolled(script_element_scrolls)
    }

    /// Carry out the element scrolls scripts asked for while loading.
    fn with_elements_scrolled(mut self, scrolls: Vec<(NodeId, f32, f32)>) -> Self {
        for (node, x, y) in scrolls {
            self.scroll_element_to(node, x, y);
            // What it came to, after clamping.
            let at = self.element_scroll.get(&node).copied().unwrap_or_default();
            if let Some(script) = self.script.as_mut() {
                script.set_element_scroll(node, at);
            }
        }
        self
    }

    /// Note what the document referred to before its scripts ran (which
    /// is what was loaded for it), and load again if they changed that.
    fn with_resources_as_parsed(mut self, parsed: &Option<u64>) -> Self {
        self.share_layout();
        if let Some(parsed) = *parsed {
            self.resources_for = parsed;
            self.reload_resources_if_changed();
        }
        self
    }

    /// Load the document's resources again, on another thread, if scripts
    /// have changed what it refers to (added an image, a stylesheet).
    /// The page shows them when they arrive.
    fn reload_resources_if_changed(&mut self) {
        // Local pages in tests have nothing to fetch; real pages do.
        if self.script.is_none() || self.reloading.is_some() {
            return;
        }
        let signature = resource_signature(&self.doc);
        if signature == self.resources_for {
            return;
        }
        self.resources_for = signature;
        let (done, reloading) = std::sync::mpsc::channel();
        let doc = self.doc.clone();
        let url = self.url.clone();
        let spawned = std::thread::Builder::new()
            .name("luma-resources".to_owned())
            .spawn(move || {
                // The page may be gone by the time this finishes.
                let _ = done.send(crate::navigate::load_resources(&doc, &url, false));
            });
        if spawned.is_ok() {
            self.reloading = Some(reloading);
        }
    }

    /// Take in reloaded resources, if they have arrived. Returns whether
    /// the page changed.
    fn finish_reload(&mut self) -> bool {
        let Some(reloading) = &self.reloading else {
            return false;
        };
        let resources = match reloading.try_recv() {
            Ok(resources) => resources,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.reloading = None;
                return false;
            }
        };
        self.reloading = None;
        let mut sheets = resources.sheets;
        sheets.insert(0, scheme_defaults(&self.doc, self.color_scheme));
        sheets.extend(crate::scripts::noscript_sheet());
        self.sheets = sheets;
        self.styling = luma_style::StyleCache::default();
        self.images = resources.images;
        self.backgrounds = resources.backgrounds;
        if !resources.web_fonts.is_empty() {
            self.fonts = Arc::new(self.fonts.with_web_fonts(&resources.web_fonts));
        }
        if let Some(script) = self.script.as_mut() {
            script.set_resources(self.sheets.clone(), self.fonts.clone(), self.images.clone());
        }
        self.restyle();
        // The document may have moved on while this was loading.
        self.reload_resources_if_changed();
        true
    }

    /// Apply a scroll position a script asked for while loading.
    fn scrolled_by_script(mut self, to: Option<(f32, f32)>) -> Self {
        if let Some((x, y)) = to {
            self.scroll_x = x.clamp(0.0, self.max_scroll_x());
            self.scroll_y = y.clamp(0.0, self.max_scroll_y());
            self.notified_scroll = (self.scroll_x, self.scroll_y);
        }
        self
    }

    /// Tell scripts where the user has scrolled to (a `scroll` event), if
    /// they haven't heard.
    fn notify_scroll(&mut self) -> bool {
        let at = (self.scroll_x, self.scroll_y);
        if at == self.notified_scroll {
            return false;
        }
        self.notified_scroll = at;
        let Some(script) = self.script.as_mut() else {
            return false;
        };
        script.scrolled(&mut self.doc, at);
        self.after_script_run(true)
    }

    /// Whether a script changed the page's URL (`history.pushState`)
    /// since the last call.
    pub fn take_url_changed(&mut self) -> bool {
        std::mem::take(&mut self.url_changed)
    }

    /// End the page's scripts: no more events or timers reach them. A
    /// page being replaced must do this before its successor is made,
    /// since a thread has one script runtime at a time.
    pub fn stop_scripts(&mut self) {
        self.script = None;
        self.next_timer = None;
    }

    /// The timeline's time in milliseconds, as script timers count it.
    fn now_ms(&self) -> f64 {
        f64::from(self.now()) * 1000.0
    }

    /// After script ran: print its console output, note when its next
    /// timer is due (running any that already are), and restyle if it
    /// changed the document. Returns whether it did.
    fn after_script(&mut self) -> bool {
        self.after_script_run(false)
    }

    /// [`Page::after_script`]; with `defer`, a restyle the script made
    /// necessary waits for the next frame ([`Page::tick`]).
    fn after_script_run(&mut self, defer: bool) -> bool {
        let now = self.now_ms();
        let Some(script) = self.script.as_mut() else {
            return false;
        };
        self.next_timer = script.run_timers(&mut self.doc, now);
        self.io_pending = script.has_pending_io();
        crate::scripts::flush_console(script, self.console);
        let changes = script.take_changes();
        let mut changed = changes.is_some();
        let scroll = script.take_scroll();
        if let Some(url) = script.take_url_change()
            && let Ok(url) = Url::parse(&url)
        {
            self.url = url;
            self.url_changed = true;
        }
        let element_scrolls = script.take_element_scrolls();
        // Only inline paint styles changed (a scroll-driven animation's
        // frame): patch those elements' styles, without restyling.
        let patched = !self.restyle_pending
            && changes
                .as_ref()
                .is_some_and(|list| !list.is_empty() && self.patch_inline_styles(list));
        if patched {
            // Done.
        } else if changed && defer {
            self.restyle_pending = true;
        } else if changed {
            // Script may have removed the focused element's box; the
            // state itself stays valid, since nodes are never freed.
            self.restyle();
        }
        for (node, x, y) in element_scrolls {
            if self.scroll_element_to(node, x, y) {
                changed = true;
            }
            // What it came to, after clamping.
            let at = self.element_scroll.get(&node).copied().unwrap_or_default();
            if let Some(script) = self.script.as_mut() {
                script.set_element_scroll(node, at);
            }
        }
        if let Some((x, y)) = scroll {
            self.smooth = None;
            let before = (self.scroll_x, self.scroll_y);
            self.scroll_x = x.clamp(0.0, self.max_scroll_x());
            self.scroll_y = y.clamp(0.0, self.max_scroll_y());
            // The script knows where it scrolled to.
            self.notified_scroll = (self.scroll_x, self.scroll_y);
            changed |= before != self.notified_scroll;
        }
        if changed && !self.restyle_pending {
            changed |= self.snap_scrolled();
        }
        if changed {
            self.reload_resources_if_changed();
        }
        changed
    }

    /// Snap scroll container `node` to where CSS Scroll Snap says it
    /// rests, telling scripts (a `scroll` event) if it moved. Returns
    /// whether it did.
    fn snap(&mut self, node: NodeId) -> bool {
        let Some(id) = self.scroller(node) else {
            return false;
        };
        let at = self.element_scroll.get(&node).copied().unwrap_or_default();
        let Some((x, y)) = self.tree.snap_target(id, at) else {
            return false;
        };
        if (x - at.0).abs() < 0.5 && (y - at.1).abs() < 0.5 {
            return false;
        }
        if !self.scroll_element_to(node, x, y) {
            return false;
        }
        if let Some(script) = self.script.as_mut() {
            let now = self.element_scroll.get(&node).copied().unwrap_or_default();
            script.element_scrolled(&mut self.doc, node, now);
            // Whatever the `scroll` listeners change is restyled on the
            // next frame.
            let changed = script.take_changes().is_some();
            self.restyle_pending |= changed;
        }
        true
    }

    /// [`Page::snap`] every scrolled element, after scripts or a restyle
    /// may have moved them or changed how they snap (CSS Scroll Snap 1
    /// §5.1: containers re-snap after layout changes). An element a user
    /// is in the middle of scrolling is left until they stop.
    fn snap_scrolled(&mut self) -> bool {
        let busy = self.user_scrolled.map(|(n, _)| n);
        let nodes: Vec<NodeId> = self
            .element_scroll
            .keys()
            .copied()
            .filter(|&n| Some(n) != busy)
            .collect();
        let mut moved = false;
        for node in nodes {
            moved |= self.snap(node);
        }
        moved
    }

    /// Restyle just the elements whose `style` attributes scripts changed
    /// (with their attributes before), and repaint what they cover, if
    /// [`luma_style::StyleMap::restyle_inline`] can. Returns `false` when
    /// a full restyle is needed instead.
    fn patch_inline_styles(&mut self, list: &[(NodeId, Option<String>)]) -> bool {
        let mut changes = Vec::new();
        for (node, old) in list {
            match self
                .styles
                .restyle_inline(&self.doc, *node, old.as_deref(), self.viewport)
            {
                Some(change) => changes.extend(change),
                None => return false,
            }
        }
        if changes.is_empty() {
            return true;
        }
        let mut dirty: Vec<luma_layout::Rect> = Vec::new();
        for c in &changes {
            dirty.extend(
                self.tree
                    .replace_style(&self.doc, c.node, c.pseudo, &c.old, &c.new),
            );
        }
        // The fixed layer is kept unless something in it changed.
        let in_fixed = changes.iter().any(|c| {
            std::iter::once(c.node)
                .chain(self.doc.ancestors(c.node))
                .filter_map(|n| self.styles.get(n))
                .any(|s| s.position == luma_style::Position::Fixed)
        });
        let fixed = self.fixed_layer.get_mut().take();
        self.rebuild_list_keeping_tiles();
        if !in_fixed {
            *self.fixed_layer.get_mut() = fixed;
        }
        self.order = luma_paint::paint_order(&self.tree, &self.fonts);
        self.invalidate_tiles(&dirty);
        self.share_layout();
        #[cfg(test)]
        {
            self.inline_patches += 1;
        }
        true
    }

    /// Deliver a user event to the page's scripts. Returns whether its
    /// default action should go ahead (always, without script).
    fn script_event(&mut self, target: NodeId, kind: &str, at: (f32, f32)) -> bool {
        let Some(script) = self.script.as_mut() else {
            return true;
        };
        let allowed = script.dispatch_event(&mut self.doc, target, kind, at);
        self.after_script();
        allowed
    }

    /// A click at viewport point `(x, y)`, as scripts see it: a `click`
    /// event on the element there. Returns whether the page changed and
    /// whether the click's default action (following a link, toggling a
    /// control) should go ahead, which a listener can prevent.
    pub fn click_event(&mut self, x: f32, y: f32) -> (bool, bool) {
        let Some(target) = self.element_at(x, y) else {
            return (false, true);
        };
        let Some(script) = self.script.as_mut() else {
            return (false, true);
        };
        let allowed = script.dispatch_event(&mut self.doc, target, "click", (x, y));
        (self.after_script(), allowed)
    }

    /// Where a script asked to go (`location.href = ...`) since the last
    /// call. `javascript:` URLs are ignored.
    pub fn take_navigation(&mut self) -> Option<Url> {
        let target = self.script.as_mut()?.take_navigation()?;
        Url::parse(&target)
            .ok()
            .filter(|url| url.scheme() != "javascript")
    }

    /// Run the script timers that are due. Returns whether the page
    /// changed.
    fn run_timers(&mut self) -> bool {
        let scrolled = self.notify_scroll();
        if !self.io_pending && self.next_timer.is_none_or(|at| at > self.now_ms()) {
            return scrolled;
        }
        self.after_script() || scrolled
    }

    /// Whether an animation or transition is running, so the page wants
    /// another frame.
    pub fn is_animating(&self) -> bool {
        self.timeline.is_animating()
            || self.smooth.is_some()
            || self.next_timer.is_some()
            || self.io_pending
            || self.restyle_pending
            || self.user_scrolled.is_some()
            || self.reloading.is_some()
    }

    /// Run due script timers and advance animations and transitions to
    /// now. Returns whether anything moved (and so a redraw is needed).
    pub fn tick(&mut self) -> bool {
        let reloaded = self.finish_reload();
        let scripted = self.run_timers();
        // What scripts changed in answer to scrolling since the last
        // frame.
        let restyled = std::mem::take(&mut self.restyle_pending);
        if restyled {
            self.restyle();
            self.snap_scrolled();
        }
        // The user stopped scrolling an element: it comes to rest at a
        // snap position.
        let mut snapped = false;
        if let Some((node, at)) = self.user_scrolled
            && at.elapsed() >= SNAP_AFTER
        {
            self.user_scrolled = None;
            snapped = self.snap(node);
        }
        let scripted = scripted || restyled || snapped;
        let animated = self.tick_animations();
        reloaded || scripted || animated
    }

    fn tick_animations(&mut self) -> bool {
        let scrolled = self.advance_smooth_scroll();
        if !self.timeline.is_animating() {
            return scrolled;
        }
        // Fast path: when only paint-affecting properties move, recompute
        // just the animated elements, keep the layout, and repaint only
        // what they cover.
        if self.styles.has_animated_elements() {
            self.timeline.time = self.now();
            if let Some(changes) = self.styles.advance(&self.doc, &mut self.timeline) {
                if changes.is_empty() {
                    return false;
                }
                let mut dirty: Vec<luma_layout::Rect> = Vec::new();
                for c in &changes {
                    dirty.extend(
                        self.tree
                            .replace_style(&self.doc, c.node, c.pseudo, &c.old, &c.new),
                    );
                }
                // The fixed layer is kept unless something in it moved.
                let in_fixed = changes.iter().any(|c| {
                    std::iter::once(c.node)
                        .chain(self.doc.ancestors(c.node))
                        .filter_map(|n| self.styles.get(n))
                        .any(|s| s.position == luma_style::Position::Fixed)
                });
                let fixed = self.fixed_layer.get_mut().take();
                self.rebuild_list_keeping_tiles();
                if !in_fixed {
                    *self.fixed_layer.get_mut() = fixed;
                }
                self.order = luma_paint::paint_order(&self.tree, &self.fonts);
                self.invalidate_tiles(&dirty);
                #[cfg(test)]
                {
                    self.fast_ticks += 1;
                }
                return true;
            }
        }
        self.restyle();
        true
    }

    /// Move a smooth scroll on to now (ease-out). Returns whether the
    /// position changed.
    fn advance_smooth_scroll(&mut self) -> bool {
        let Some(s) = self.smooth else {
            return false;
        };
        let t = ((self.now() - s.start) / SMOOTH_SCROLL_SECONDS).clamp(0.0, 1.0);
        // Ease-out cubic: fast start, gentle stop.
        let e = 1.0 - (1.0 - t).powi(3);
        let before = (self.scroll_x, self.scroll_y);
        self.scroll_x = (s.from.0 + (s.to.0 - s.from.0) * e).clamp(0.0, self.max_scroll_x());
        self.scroll_y = (s.from.1 + (s.to.1 - s.from.1) * e).clamp(0.0, self.max_scroll_y());
        if t >= 1.0 {
            self.smooth = None;
        }
        (self.scroll_x, self.scroll_y) != before
    }

    /// Like [`Page::scroll`], but animated (for keys and wheel notches):
    /// returns whether a scroll started. Further requests while one runs
    /// continue from its destination.
    pub fn scroll_smoothly(&mut self, by: Scroll) -> bool {
        let here = (self.scroll_x, self.scroll_y);
        let (x, y) = self.smooth.map_or(here, |s| s.to);
        let Some(to) = self.scroll_target((x, y), by) else {
            return false;
        };
        if to == here {
            self.smooth = None;
            return false;
        }
        self.smooth = Some(SmoothScroll {
            from: here,
            to,
            start: self.now(),
        });
        true
    }

    /// Where `by` takes a scroll from `(x, y)`, clamped; `None` for
    /// non-finite requests.
    fn scroll_target(&self, (x, y): (f32, f32), by: Scroll) -> Option<(f32, f32)> {
        let (tx, ty) = match by {
            Scroll::Lines(dx, dy) => (x + dx * LINE_HEIGHT, y + dy * LINE_HEIGHT),
            Scroll::Pixels(dx, dy) => (x + dx, y + dy),
            Scroll::Pages(n) => (x, y + n * self.viewport.height * PAGE_FRACTION),
            Scroll::Top => (x, 0.0),
            Scroll::Bottom => (x, self.max_scroll_y()),
        };
        (tx.is_finite() && ty.is_finite()).then(|| {
            (
                tx.clamp(0.0, self.max_scroll_x()),
                ty.clamp(0.0, self.max_scroll_y()),
            )
        })
    }

    /// Seconds on the document timeline.
    fn now(&self) -> f32 {
        #[cfg(test)]
        if let Some(t) = self.clock {
            return t;
        }
        self.started.elapsed().as_secs_f32()
    }

    /// Mark what `areas` (document coordinates) cover in the cached
    /// strips for repainting.
    fn invalidate_tiles(&mut self, areas: &[luma_layout::Rect]) {
        let tiles = self.tiles.get_mut();
        let keys: Vec<i64> = tiles.strips.keys().copied().collect();
        for k in keys {
            let (top, bottom) = (k as f32 * TILE_HEIGHT, (k + 1) as f32 * TILE_HEIGHT);
            for r in areas.iter().filter(|r| r.y < bottom && r.bottom() > top) {
                let y0 = r.y.max(top);
                let y1 = r.bottom().min(bottom);
                let clipped = luma_layout::Rect::new(r.x, y0, r.width, y1 - y0);
                let list = tiles.dirty.entry(k).or_default();
                // Overlapping areas are painted once; past a handful, they
                // merge into the smallest growth.
                let union = |a: &luma_layout::Rect, b: &luma_layout::Rect| {
                    let x = a.x.min(b.x);
                    let y = a.y.min(b.y);
                    luma_layout::Rect::new(
                        x,
                        y,
                        a.right().max(b.right()) - x,
                        a.bottom().max(b.bottom()) - y,
                    )
                };
                let overlaps = |a: &luma_layout::Rect, b: &luma_layout::Rect| {
                    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
                };
                if let Some(o) = list.iter_mut().find(|o| overlaps(o, &clipped)) {
                    *o = union(o, &clipped);
                } else if list.len() < MAX_DIRTY_PER_STRIP {
                    list.push(clipped);
                } else {
                    let area = |r: &luma_layout::Rect| r.width * r.height;
                    let best = (0..list.len())
                        .min_by(|&a, &b| {
                            let ga = area(&union(&list[a], &clipped)) - area(&list[a]);
                            let gb = area(&union(&list[b], &clipped)) - area(&list[b]);
                            ga.total_cmp(&gb)
                        })
                        .unwrap_or(0);
                    list[best] = union(&list[best], &clipped);
                }
            }
        }
    }

    /// The address the page was loaded from (after redirects).
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// How far the page is scrolled, `(x, y)` in CSS pixels.
    pub fn scroll_position(&self) -> (f32, f32) {
        (self.scroll_x, self.scroll_y)
    }

    /// Scroll to `(x, y)`, clamped to the document. Returns whether the
    /// position changed.
    pub fn scroll_to(&mut self, x: f32, y: f32) -> bool {
        let (x0, y0) = (self.scroll_x, self.scroll_y);
        self.scroll(Scroll::Pixels(x - x0, y - y0))
    }

    /// Scroll to the element a URL fragment names: the element whose `id`
    /// is `fragment`, or else an `<a name=fragment>`. An empty fragment and
    /// `top` scroll to the top (HTML §7.4.6.3). Returns whether a target
    /// was found.
    pub fn scroll_to_fragment(&mut self, fragment: &str) -> bool {
        let decoded = percent_decode(fragment);
        if decoded.is_empty() || decoded.eq_ignore_ascii_case("top") {
            self.scroll_to(self.scroll_x, 0.0);
            return true;
        }
        let doc = &self.doc;
        let target = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.id() == Some(&decoded)))
            .or_else(|| {
                doc.descendants(doc.root()).find(|&id| {
                    doc.element(id)
                        .is_some_and(|e| e.name == "a" && e.attr("name") == Some(&decoded))
                })
            });
        // An element with no box (display: none) can't be scrolled to; use
        // the first box of a descendant if it has one.
        let y = target.and_then(|t| {
            std::iter::once(t)
                .chain(doc.descendants(t))
                .find_map(|n| self.tree.boxes_for(n).first().copied())
                .map(|b| self.tree[b].border_rect().y)
        });
        match y {
            Some(y) => {
                self.scroll_to(self.scroll_x, y);
                true
            }
            None => false,
        }
    }

    /// The topmost box under viewport point `(x, y)` that came from the
    /// document. Later boxes paint over earlier ones, so the last hit in
    /// paint order is on top; fixed boxes don't scroll.
    fn hit(&self, x: f32, y: f32) -> Option<&luma_layout::LayoutBox> {
        self.order.iter().rev().find_map(|p| {
            let b = &self.tree[p.id];
            let (dx, dy) = if p.fixed {
                (x, y)
            } else {
                (x + self.scroll_x, y + self.scroll_y)
            };
            let (dx, dy) = p.to_local.map_or((dx, dy), |m| m.apply((dx, dy)));
            let r = b.border_rect();
            (b.node.is_some() && dx >= r.x && dx < r.right() && dy >= r.y && dy < r.bottom())
                .then_some(b)
        })
    }

    /// The element at viewport point `(x, y)`: the topmost box's element
    /// (a text box's parent element).
    fn element_at(&self, x: f32, y: f32) -> Option<NodeId> {
        let node = self.hit(x, y)?.node?;
        if self.doc.element(node).is_some() {
            Some(node)
        } else {
            self.doc.get(node).parent()
        }
    }

    /// Update one interaction state target; restyle if any element whose
    /// state changes could change a style. Returns whether to redraw.
    fn set_state(&mut self, update: impl FnOnce(&mut luma_style::ElementState)) -> bool {
        let old = self.state;
        update(&mut self.state);
        if old == self.state {
            return false;
        }
        let chain = |n: Option<NodeId>| -> Vec<NodeId> {
            n.into_iter()
                .flat_map(|n| std::iter::once(n).chain(self.doc.ancestors(n)))
                .collect()
        };
        use luma_style::StateKinds;
        let mut changed = Vec::new();
        for (a, b, kind) in [
            (old.hover, self.state.hover, StateKinds::HOVER),
            (old.active, self.state.active, StateKinds::ACTIVE),
            (old.focus, self.state.focus, StateKinds::FOCUS),
        ] {
            if a == b {
                continue;
            }
            let (ca, cb) = (chain(a), chain(b));
            changed.extend(ca.iter().filter(|n| !cb.contains(n)).map(|&n| (n, kind)));
            changed.extend(cb.iter().filter(|n| !ca.contains(n)).map(|&n| (n, kind)));
        }
        let matters = changed
            .iter()
            .any(|&(n, kind)| self.styles.depends_on_state(&self.doc, n, kind));
        if matters {
            self.restyle();
        }
        matters
    }

    /// The pointer is at viewport point `(x, y)` (`None`: outside the
    /// page). Returns whether the page needs redrawing (`:hover` changed
    /// a style).
    pub fn set_hover(&mut self, at: Option<(f32, f32)>) -> bool {
        let target = at.and_then(|(x, y)| self.element_at(x, y));
        self.set_state(|s| s.hover = target)
    }

    /// The primary button went down at `(x, y)`: the element there becomes
    /// active, and its nearest focusable ancestor (link, form control,
    /// `tabindex`) focused. Returns whether to redraw.
    pub fn press(&mut self, x: f32, y: f32) -> bool {
        let target = self.element_at(x, y);
        let focusable = target.and_then(|t| {
            std::iter::once(t).chain(self.doc.ancestors(t)).find(|&n| {
                self.doc.element(n).is_some_and(|e| {
                    e.has_attr("tabindex")
                        || matches!(
                            e.name.as_str(),
                            "button" | "input" | "select" | "textarea" | "summary"
                        )
                        || (e.name == "a" && e.has_attr("href"))
                })
            })
        });
        self.set_state(|s| {
            s.active = target;
            s.focus = focusable;
        })
    }

    /// A click at viewport point `(x, y)` on a form control (or its
    /// label): toggle a checkbox or radio button, step a `<select>` to
    /// its next option, or submit the form of a submit button. Returns
    /// whether the page changed and, for a submission, the request to
    /// navigate to.
    pub fn activate(&mut self, x: f32, y: f32) -> (bool, Option<luma_loader::Request>) {
        use crate::forms;
        use luma_layout::Control;
        let Some(target) = self.element_at(x, y) else {
            return (false, None);
        };
        let chain: Vec<NodeId> = std::iter::once(target)
            .chain(self.doc.ancestors(target))
            .collect();
        let is = |n: NodeId, name: &str| self.doc.element(n).is_some_and(|e| e.name == name);
        // The control clicked, directly or through its label.
        let direct = chain.iter().copied().find(|&n| {
            forms::control(&self.doc, n).is_some() || forms::is_submit_button(&self.doc, n)
        });
        let labeled = || {
            chain
                .iter()
                .copied()
                .find(|&n| is(n, "label"))
                .and_then(|l| forms::labeled_control(&self.doc, l))
        };
        let Some(control) = direct.or_else(labeled) else {
            // A `<summary>` opens and closes its `<details>`.
            let details = chain
                .iter()
                .copied()
                .find(|&n| is(n, "summary"))
                .and_then(|s| self.doc.get(s).parent().filter(|&p| is(p, "details")));
            if let Some(details) = details
                && let Some(el) = self.doc.element_mut(details)
            {
                if el.has_attr("open") {
                    el.remove_attr("open");
                } else {
                    el.set_attr("open", "");
                }
                self.restyle();
                return (true, None);
            }
            return (false, None);
        };
        if forms::is_submit_button(&self.doc, control) {
            let form = forms::form_of(&self.doc, control);
            // A `submit` listener can keep the form from being sent.
            if let Some(form) = form
                && !self.script_event(form, "submit", (x, y))
            {
                return (true, None);
            }
            let request =
                form.and_then(|f| forms::submission(&self.doc, &self.base(), f, Some(control)));
            return (false, request);
        }
        let changed = match forms::control(&self.doc, control) {
            Some(Control::Checkbox | Control::Radio) => forms::toggle(&mut self.doc, control),
            Some(Control::Select) => forms::step_select(&mut self.doc, control, 1),
            Some(Control::Text | Control::TextArea) if direct.is_none() => {
                // A label focuses its field.
                self.state.focus = Some(control);
                true
            }
            _ => false,
        };
        if changed {
            self.restyle();
            // Focusing a field through its label changes no value.
            let field = matches!(
                forms::control(&self.doc, control),
                Some(Control::Text | Control::TextArea)
            );
            if !field {
                self.script_event(control, "change", (x, y));
            }
        }
        (changed, None)
    }

    /// Whether a text field or textarea has the focus, so typing goes to
    /// it.
    pub fn has_text_focus(&self) -> bool {
        self.state
            .focus
            .is_some_and(|f| crate::forms::is_text_entry(&self.doc, f))
    }

    /// Type `text` at the end of the focused text field. Returns whether
    /// anything changed.
    pub fn insert_text(&mut self, text: &str) -> bool {
        use crate::forms;
        let Some(field) = self
            .state
            .focus
            .filter(|&f| forms::is_text_entry(&self.doc, f))
        else {
            return false;
        };
        let multiline = forms::control(&self.doc, field) == Some(luma_layout::Control::TextArea);
        let mut value = forms::text_of(&self.doc, field);
        let room = forms::max_length(&self.doc, field).saturating_sub(value.chars().count());
        let added: String = text
            .chars()
            .filter(|c| !c.is_control() || (multiline && *c == '\n'))
            .take(room)
            .collect();
        if added.is_empty() {
            return false;
        }
        value.push_str(&added);
        forms::set_text(&mut self.doc, field, &value);
        self.restyle();
        self.script_event(field, "input", (0.0, 0.0));
        true
    }

    /// A key press for the focused form control. Returns whether the key
    /// was used and, when it submits a form, the request to navigate to.
    ///
    /// In a text field: characters are typed, Backspace deletes the last
    /// one, Enter submits the form (or adds a line in a textarea), Tab
    /// moves to the next control and Escape leaves the field. On a
    /// checkbox or radio button, Space toggles; on a `<select>`, the up
    /// and down arrows change the option; on a focused button, Enter and
    /// Space press it.
    pub fn key(
        &mut self,
        input: &crate::browser::Input,
        shift: bool,
    ) -> (bool, Option<luma_loader::Request>) {
        let focus = self.state.focus;
        // Scripts see the key first, on the focused element or else the
        // body, and can prevent what it would do.
        if self.script.is_some()
            && let Some(key) = key_name(input)
        {
            let target = focus.or_else(|| {
                self.doc
                    .descendants(self.doc.root())
                    .find(|&n| self.doc.element(n).is_some_and(|e| e.name == "body"))
            });
            if let Some(target) = target
                && let Some(script) = self.script.as_mut()
            {
                let allowed = script.key_event(&mut self.doc, target, "keydown", key);
                script.key_event(&mut self.doc, target, "keyup", key);
                let changed = self.after_script();
                if !allowed {
                    return (changed, None);
                }
            }
        }
        let (used, request) = self.key_default(input, shift);
        // A `submit` listener can keep the form from being sent.
        if request.is_some()
            && let Some(form) = focus.and_then(|f| crate::forms::form_of(&self.doc, f))
            && !self.script_event(form, "submit", (0.0, 0.0))
        {
            return (true, None);
        }
        (used, request)
    }

    fn key_default(
        &mut self,
        input: &crate::browser::Input,
        shift: bool,
    ) -> (bool, Option<luma_loader::Request>) {
        use crate::browser::Input;
        use crate::forms;
        use luma_layout::Control;
        let Some(focus) = self.state.focus else {
            return (false, None);
        };
        let control = forms::control(&self.doc, focus);
        let button = forms::is_submit_button(&self.doc, focus);
        if control.is_none() && !button {
            return (false, None);
        }
        let submit = |page: &Self, submitter: Option<NodeId>| {
            forms::form_of(&page.doc, focus).and_then(|f| {
                let submitter = submitter.or_else(|| forms::default_button(&page.doc, f));
                forms::submission(&page.doc, &page.base(), f, submitter)
            })
        };
        if *input == Input::Tab {
            self.focus_next(!shift);
            return (true, None);
        }
        if *input == Input::Escape {
            self.set_state(|s| s.focus = None);
            self.restyle();
            return (true, None);
        }
        if button {
            return match input {
                Input::Enter | Input::Space => (true, submit(self, Some(focus))),
                _ => (false, None),
            };
        }
        match control {
            Some(Control::Text | Control::TextArea) if forms::is_text_entry(&self.doc, focus) => {
                let textarea = control == Some(Control::TextArea);
                match input {
                    Input::Char(c) => {
                        self.insert_text(c);
                        (true, None)
                    }
                    Input::Space => {
                        self.insert_text(" ");
                        (true, None)
                    }
                    Input::Enter if textarea => {
                        self.insert_text("\n");
                        (true, None)
                    }
                    Input::Enter => (true, submit(self, None)),
                    Input::Backspace | Input::Delete => {
                        let mut value = forms::text_of(&self.doc, focus);
                        if value.pop().is_some() {
                            forms::set_text(&mut self.doc, focus, &value);
                            self.restyle();
                            self.script_event(focus, "input", (0.0, 0.0));
                        }
                        (true, None)
                    }
                    // Caret movement isn't supported; the keys do nothing
                    // rather than scroll the page while typing.
                    Input::Left | Input::Right | Input::Home | Input::End => (true, None),
                    _ => (false, None),
                }
            }
            Some(Control::Checkbox | Control::Radio) if *input == Input::Space => {
                if forms::toggle(&mut self.doc, focus) {
                    self.restyle();
                }
                (true, None)
            }
            Some(Control::Checkbox | Control::Radio) if *input == Input::Enter => {
                (true, submit(self, None))
            }
            Some(Control::Select) => {
                let by = match input {
                    Input::Down | Input::Right => 1,
                    Input::Up | Input::Left => -1,
                    _ => return (false, None),
                };
                if forms::step_select(&mut self.doc, focus, by) {
                    self.restyle();
                }
                (true, None)
            }
            _ => (false, None),
        }
    }

    /// Move the focus to the next (or previous) form control or link in
    /// document order.
    fn focus_next(&mut self, forward: bool) {
        let doc = &self.doc;
        let focusable: Vec<NodeId> = doc
            .descendants(doc.root())
            .filter(|&n| {
                let Some(e) = doc.element(n) else {
                    return false;
                };
                let control = crate::forms::control(doc, n)
                    .is_some_and(|c| c != luma_layout::Control::Hidden)
                    || (e.name == "button" && !e.has_attr("disabled"));
                (control || (e.name == "a" && e.has_attr("href")))
                    && !self.tree.boxes_for(n).is_empty()
            })
            .collect();
        if focusable.is_empty() {
            return;
        }
        let current = self
            .state
            .focus
            .and_then(|f| focusable.iter().position(|&n| n == f));
        let next = match (current, forward) {
            (Some(i), true) => (i + 1) % focusable.len(),
            (Some(i), false) => (i + focusable.len() - 1) % focusable.len(),
            (None, true) => 0,
            (None, false) => focusable.len() - 1,
        };
        self.state.focus = Some(focusable[next]);
        self.restyle();
    }

    /// The primary button went up. Returns whether to redraw.
    pub fn release(&mut self) -> bool {
        self.set_state(|s| s.active = None)
    }

    /// The `cursor` at viewport point `(x, y)`: the topmost box's, with
    /// `auto` resolved to a hand over links, an I-beam over text, and the
    /// arrow elsewhere.
    pub fn cursor_at(&self, x: f32, y: f32) -> luma_style::Cursor {
        use luma_style::Cursor;
        let Some(b) = self.hit(x, y) else {
            return Cursor::Default;
        };
        match b.style.cursor {
            Cursor::Auto if self.link_at(x, y).is_some() => Cursor::Pointer,
            Cursor::Auto if b.text().is_some() => Cursor::Text,
            Cursor::Auto => Cursor::Default,
            c => c,
        }
    }

    /// The link under viewport point `(x, y)` (CSS pixels, relative to the
    /// page's top-left corner), resolved against the page's URL: the
    /// `href` of the nearest `<a>` around the topmost box there. Links to
    /// `javascript:` are ignored: script in a URL is not run.
    pub fn link_at(&self, x: f32, y: f32) -> Option<Url> {
        let node = self.hit(x, y)?.node?;
        let href = std::iter::once(node)
            .chain(self.doc.ancestors(node))
            .filter_map(|n| self.doc.element(n))
            .find(|e| e.name == "a" && e.has_attr("href"))?
            .attr("href")?;
        let url = luma_loader::resolve(&self.base(), href.trim())?;
        (url.scheme() != "javascript").then_some(url)
    }

    /// What the page's relative URLs resolve against (`<base href>`).
    fn base(&self) -> Url {
        crate::navigate::document_base(&self.doc, &self.url)
    }

    /// The furthest the page can scroll right: the document width minus
    /// the viewport width, or 0 if it fits. Content that sticks out by
    /// less than a pixel (rounding in fractional layouts) doesn't make a
    /// page scroll sideways.
    pub fn max_scroll_x(&self) -> f32 {
        let over = self.tree.document_width() - self.viewport.width;
        if over < 1.0 { 0.0 } else { over }
    }

    /// The furthest the page can scroll down: the document height minus
    /// the viewport height, or 0 if it fits.
    pub fn max_scroll_y(&self) -> f32 {
        (self.tree.document_height() - self.viewport.height).max(0.0)
    }

    /// Use `backgrounds` for `background-image` URLs.
    pub fn with_backgrounds(mut self, backgrounds: crate::images::Backgrounds) -> Self {
        self.backgrounds = backgrounds;
        self.rebuild_list();
        self
    }

    fn rebuild_list(&mut self) {
        self.tiles.get_mut().strips.clear();
        self.tiles.get_mut().used.clear();
        self.tiles.get_mut().dirty.clear();
        self.rebuild_list_keeping_tiles();
    }

    /// Rebuild the display list but keep the cached strips (the caller
    /// invalidates the ones that changed).
    fn rebuild_list_keeping_tiles(&mut self) {
        *self.fixed_layer.get_mut() = None;
        let backgrounds = &self.backgrounds;
        self.list = luma_paint::build_display_list_with_images(&self.tree, &self.fonts, &|url| {
            backgrounds.get(url).cloned()
        });
    }

    /// Switch between light and dark. Returns whether anything changed.
    pub fn set_color_scheme(&mut self, scheme: luma_style::ColorScheme) -> bool {
        if scheme == self.color_scheme {
            return false;
        }
        self.color_scheme = scheme;
        self.sheets[0] = scheme_defaults(&self.doc, scheme);
        self.styling = luma_style::StyleCache::default();
        self.restyle();
        if let Some(script) = self.script.as_mut() {
            script.set_color_scheme(scheme);
            // `prefers-color-scheme` listeners hear of it like a resize.
            script.resize(&mut self.doc, (self.viewport.width, self.viewport.height));
            self.after_script();
        }
        true
    }

    /// Re-run style, layout, and display list building for a new viewport.
    /// Style is redone too because media queries and `vw`/`vh` depend on
    /// the viewport. Does nothing if the size is unchanged.
    pub fn set_viewport(&mut self, viewport: Viewport) {
        if viewport == self.viewport {
            return;
        }
        self.viewport = viewport;
        self.restyle();
        if let Some(script) = self.script.as_mut() {
            script.resize(&mut self.doc, (viewport.width, viewport.height));
            self.after_script();
        }
    }

    /// Re-run style, layout and display list building (after the viewport
    /// or the interaction state changed).
    fn restyle(&mut self) {
        #[cfg(test)]
        {
            self.restyles += 1;
        }
        self.restyle_pending = false;
        let viewport = self.viewport;
        let env = luma_style::MediaEnvironment {
            state: self.state,
            color_scheme: self.color_scheme,
            ..luma_style::MediaEnvironment::new(viewport)
        };
        self.timeline.time = self.now();
        (self.styles, self.tree) = luma_layout::style_and_layout_from(
            &self.doc,
            &self.sheets,
            &env,
            &mut self.timeline,
            &self.fonts,
            &self.images,
            &mut self.containers,
            &mut self.styling,
        );
        self.apply_element_scroll();
        self.rebuild_list();
        self.order = luma_paint::paint_order(&self.tree, &self.fonts);
        self.scroll_x = self.scroll_x.clamp(0.0, self.max_scroll_x());
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll_y());
        self.share_layout();
    }

    /// The scroll container box of `node` that the user can scroll: not
    /// the root or body (whose overflow is the viewport's), and
    /// `overflow: auto` or `scroll` on at least one axis.
    fn scroller(&self, node: NodeId) -> Option<luma_layout::LayoutBoxId> {
        let element = self.doc.element(node)?;
        if matches!(element.name.as_str(), "html" | "body") {
            return None;
        }
        self.tree.scroll_container(node)
    }

    /// Move the contents of scrolled elements to their offsets, after a
    /// layout (which puts them at zero). Offsets are clamped to what the
    /// new layout allows, and elements that no longer scroll forget
    /// theirs.
    fn apply_element_scroll(&mut self) {
        if self.element_scroll.is_empty() {
            return;
        }
        let offsets: Vec<(NodeId, (f32, f32))> = self
            .element_scroll
            .iter()
            .filter(|(node, _)| self.scroller(**node).is_some())
            .map(|(&node, &offset)| (node, offset))
            .collect();
        self.element_scroll = self
            .tree
            .scroll_elements(&self.doc, &offsets)
            .into_iter()
            .collect();
    }

    /// How far `node`'s contents are scrolled, `(x, y)`.
    #[cfg(test)]
    pub fn element_scroll(&self, node: NodeId) -> (f32, f32) {
        self.element_scroll.get(&node).copied().unwrap_or_default()
    }

    /// Scroll element `node`'s contents to `(x, y)`, clamped to what it
    /// has. Returns whether they moved.
    fn scroll_element_to(&mut self, node: NodeId, x: f32, y: f32) -> bool {
        let Some(id) = self.scroller(node) else {
            return false;
        };
        let (old_x, old_y) = self.element_scroll.get(&node).copied().unwrap_or_default();
        // The range from here, plus how far it has come already.
        let (more_x, more_y) = self.tree.scroll_range(id);
        let x = if x.is_finite() {
            x.clamp(0.0, old_x + more_x)
        } else {
            old_x
        };
        let y = if y.is_finite() {
            y.clamp(0.0, old_y + more_y)
        } else {
            old_y
        };
        if (x, y) == (old_x, old_y) {
            return false;
        }
        self.tree.scroll_contents(id, x - old_x, y - old_y);
        if (x, y) == (0.0, 0.0) {
            self.element_scroll.remove(&node);
        } else {
            self.element_scroll.insert(node, (x, y));
        }
        // Scripts learn the offset before they are given the layout that
        // has it.
        if let Some(script) = self.script.as_mut() {
            script.set_element_scroll(node, (x, y));
        }
        // Only what the scroller covers needs painting again.
        let area = self.tree[id].border_rect();
        self.rebuild_list_keeping_tiles();
        self.invalidate_tiles(&[area]);
        self.order = luma_paint::paint_order(&self.tree, &self.fonts);
        self.share_layout();
        true
    }

    /// Scroll by `by` at viewport point `(x, y)`: the innermost scrollable
    /// element there that has somewhere to go in that direction, or else
    /// the page. Returns whether anything moved.
    pub fn scroll_at(&mut self, x: f32, y: f32, by: Scroll) -> bool {
        let (dx, dy) = match by {
            Scroll::Lines(dx, dy) => (dx * LINE_HEIGHT, dy * LINE_HEIGHT),
            Scroll::Pixels(dx, dy) => (dx, dy),
            // Keys and the like scroll the page.
            _ => return self.scroll(by),
        };
        if !(dx.is_finite() && dy.is_finite()) {
            return false;
        }
        let chain: Vec<NodeId> = self
            .element_at(x, y)
            .map(|target| {
                std::iter::once(target)
                    .chain(self.doc.ancestors(target))
                    .collect()
            })
            .unwrap_or_default();
        for node in chain {
            let Some(id) = self.scroller(node) else {
                continue;
            };
            let style = &self.tree[id].style;
            let user_x = style.overflow_x.is_scroll_container()
                && style.overflow_x != luma_style::Overflow::Hidden;
            let user_y = style.overflow_y.is_scroll_container()
                && style.overflow_y != luma_style::Overflow::Hidden;
            let (old_x, old_y) = self.element_scroll.get(&node).copied().unwrap_or_default();
            let (more_x, more_y) = self.tree.scroll_range(id);
            // Where it would go, and whether that is anywhere.
            let to_x = if user_x {
                (old_x + dx).clamp(0.0, old_x + more_x)
            } else {
                old_x
            };
            let to_y = if user_y {
                (old_y + dy).clamp(0.0, old_y + more_y)
            } else {
                old_y
            };
            if (to_x, to_y) == (old_x, old_y) {
                continue;
            }
            if self.scroll_element_to(node, to_x, to_y) {
                self.user_scrolled = Some((node, std::time::Instant::now()));
                if let Some(script) = self.script.as_mut() {
                    script.element_scrolled(&mut self.doc, node, (to_x, to_y));
                    self.after_script_run(true);
                }
                return true;
            }
        }
        match by {
            Scroll::Pixels(..) => self.scroll(by),
            _ => self.scroll_smoothly(by),
        }
    }

    /// Give scripts this layout to answer their questions from.
    fn share_layout(&mut self) {
        if let Some(script) = self.script.as_mut() {
            script.adopt_layout(self.styles.clone(), self.tree.clone());
        }
    }

    /// Scroll, clamped to the document. Returns whether the position
    /// changed, i.e. whether a redraw is needed. Non-finite requests are
    /// ignored.
    pub fn scroll(&mut self, by: Scroll) -> bool {
        // Direct scrolling (a trackpad) takes over from a smooth one.
        self.smooth = None;
        let (x, y) = (self.scroll_x, self.scroll_y);
        let Some((tx, ty)) = self.scroll_target((x, y), by) else {
            return false;
        };
        self.scroll_x = tx;
        self.scroll_y = ty;
        let moved = (self.scroll_x, self.scroll_y) != (x, y);
        if moved {
            self.notify_scroll();
        }
        moved
    }

    /// Paint the visible part of the page into a `width` × `height`
    /// device-pixel canvas at `scale` device pixels per CSS pixel.
    ///
    /// The page's scrolling content is rendered in strips that are kept,
    /// so that a scrolled frame mostly copies pixels; `position: fixed`
    /// content is drawn over them each time. When fixed content doesn't
    /// paint last (so drawing it on top would be wrong), or the scale
    /// doesn't put strips on whole device pixels, everything is painted.
    pub fn paint(&self, width: u32, height: u32, scale: f32) -> Canvas {
        let scroll = (self.scroll_x, self.scroll_y);
        let strip_px = TILE_HEIGHT * scale;
        let cacheable = scale.is_finite()
            && scale > 0.0
            && strip_px.fract() == 0.0
            && strip_px <= 4096.0
            && luma_paint::fixed_paints_last(&self.list);
        if !cacheable {
            return luma_paint::paint_scaled(&self.list, &self.fonts, width, height, scroll, scale);
        }
        let strip_px = strip_px as u32;
        let mut out = Canvas {
            width,
            height,
            pixels: vec![255; width as usize * height as usize * 4],
        };
        let mut tiles = self.tiles.borrow_mut();
        // Strips span the whole document width when they can, so that
        // scrolling sideways only copies pixels too.
        let doc_px = (self.tree.document_width() * scale).ceil();
        let (strip_width, origin_x) = if doc_px >= width as f32 && doc_px <= MAX_STRIP_WIDTH as f32
        {
            (doc_px as u32, 0.0)
        } else {
            (width, self.scroll_x)
        };
        let max_tiles = (TILE_BUDGET / (strip_width as usize * strip_px as usize * 4).max(1))
            .max(height as usize / strip_px as usize + 2);
        let key = (strip_width, scale.to_bits(), origin_x.to_bits());
        if tiles.key != key {
            *tiles = Tiles {
                key,
                ..Tiles::default()
            };
        }
        let first = (self.scroll_y / TILE_HEIGHT).floor() as i64;
        let last = ((self.scroll_y + height as f32 / scale) / TILE_HEIGHT).floor() as i64;
        let row_bytes = width as usize * 4;
        let strip_row_bytes = strip_width as usize * 4;
        // Where the viewport's left edge falls in the strips, and how many
        // of its columns they cover.
        let left = (((self.scroll_x - origin_x) * scale).round().max(0.0) as usize)
            .min(strip_width as usize);
        let copy = (strip_width as usize - left).min(width as usize) * 4;
        for k in first..=last {
            // Repaint the part of a cached strip animations changed; all
            // of it when that is most of it.
            let patches = tiles.dirty.remove(&k).unwrap_or_default();
            let strip_area = u64::from(strip_width) * u64::from(strip_px);
            let mut patched = 0u64;
            for d in patches {
                if !tiles.strips.contains_key(&k) {
                    break;
                }
                let x0 = (((d.x - origin_x) * scale).floor().max(0.0) as u32).min(strip_width);
                let x1 = (((d.right() - origin_x) * scale).ceil().max(0.0) as u32).min(strip_width);
                let strip_top = k as f32 * TILE_HEIGHT;
                let y0 = (((d.y - strip_top) * scale).floor().max(0.0) as u32).min(strip_px);
                let y1 = (((d.bottom() - strip_top) * scale).ceil().max(0.0) as u32).min(strip_px);
                let (w, h) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
                patched += u64::from(w) * u64::from(h);
                if patched * 5 > strip_area * 3 {
                    tiles.strips.remove(&k);
                } else if w > 0 && h > 0 {
                    let patch = luma_paint::paint_pass(
                        &self.list,
                        &self.fonts,
                        w,
                        h,
                        (origin_x + x0 as f32 / scale, strip_top + y0 as f32 / scale),
                        scale,
                        luma_paint::PaintPass::Scrolling,
                    );
                    if let Some(strip) = tiles.strips.get_mut(&k) {
                        let srow = strip_width as usize * 4;
                        let prow = w as usize * 4;
                        for row in 0..h as usize {
                            let dst = (y0 as usize + row) * srow + x0 as usize * 4;
                            strip.pixels[dst..dst + prow]
                                .copy_from_slice(&patch.pixels[row * prow..(row + 1) * prow]);
                        }
                    }
                }
            }
            if let std::collections::hash_map::Entry::Vacant(slot) = tiles.strips.entry(k) {
                slot.insert(luma_paint::paint_pass(
                    &self.list,
                    &self.fonts,
                    strip_width,
                    strip_px,
                    (origin_x, k as f32 * TILE_HEIGHT),
                    scale,
                    luma_paint::PaintPass::Scrolling,
                ));
                if tiles.strips.len() > max_tiles {
                    let oldest = tiles.used.remove(0);
                    tiles.strips.remove(&oldest);
                }
            }
            tiles.used.retain(|&u| u != k);
            tiles.used.push(k);
            let strip = &tiles.strips[&k];
            // The strip's first row, in output rows.
            let top = ((k as f32 * TILE_HEIGHT - self.scroll_y) * scale).round() as i64;
            for row in 0..strip_px as i64 {
                let y = top + row;
                if y < 0 || y >= height as i64 {
                    continue;
                }
                let src = row as usize * strip_row_bytes + left * 4;
                let dst = y as usize * row_bytes;
                out.pixels[dst..dst + copy].copy_from_slice(&strip.pixels[src..src + copy]);
            }
        }
        drop(tiles);
        if self
            .list
            .iter()
            .any(|i| matches!(i, DisplayItem::PushFixed))
        {
            // Fixed content doesn't move with scrolling: its layer is
            // painted once and kept, with the rows it covers.
            let mut fixed_cache = self.fixed_layer.borrow_mut();
            let key = (width, height, scale.to_bits());
            if fixed_cache.as_ref().is_none_or(|(k, ..)| *k != key) {
                let layer = luma_paint::paint_pass(
                    &self.list,
                    &self.fonts,
                    width,
                    height,
                    scroll,
                    scale,
                    luma_paint::PaintPass::Fixed,
                );
                let row_bytes = width as usize * 4;
                let covered = |y: &usize| {
                    layer.pixels[y * row_bytes..(y + 1) * row_bytes]
                        .chunks_exact(4)
                        .any(|p| p[3] != 0)
                };
                let rows = (0..height as usize).find(|y| covered(y)).map(|first| {
                    let last = (0..height as usize)
                        .rev()
                        .find(|y| covered(y))
                        .unwrap_or(first);
                    first..last + 1
                });
                *fixed_cache = Some((key, layer, rows));
            }
            let Some((_, fixed, rows)) = fixed_cache.as_ref() else {
                unreachable!("filled above")
            };
            // What fixed content blurs is the scrolling content under it.
            luma_paint::apply_fixed_backdrops(&self.list, &mut out, scale);
            if let Some(rows) = rows {
                let row_bytes = width as usize * 4;
                let span = rows.start * row_bytes..rows.end * row_bytes;
                for (d, s) in out.pixels[span.clone()]
                    .chunks_exact_mut(4)
                    .zip(fixed.pixels[span].chunks_exact(4))
                {
                    let a = u32::from(s[3]);
                    if a == 0 {
                        continue;
                    }
                    for c in 0..3 {
                        d[c] =
                            ((u32::from(s[c]) * a + u32::from(d[c]) * (255 - a) + 127) / 255) as u8;
                    }
                }
            }
        }
        out
    }

    /// The text of the document's first `<title>` element with whitespace
    /// collapsed, or `None` if there is none or it is blank.
    pub fn title(&self) -> Option<String> {
        let id = self
            .doc
            .descendants(self.doc.root())
            .find(|&id| self.doc.element(id).is_some_and(|e| e.name == "title"))?;
        let text = self
            .doc
            .text_content(id)
            .split_ascii_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        (!text.is_empty()).then_some(text)
    }
}

/// Decode `%XX` escapes as UTF-8, leaving invalid escapes as they are.
/// A hash of what `doc` refers to that has to be fetched or rendered
/// with its resources: its images, stylesheet links, `<style>` text and
/// inline `<svg>` drawings. When scripts change the document
/// without changing this, its resources don't need loading again.
fn resource_signature(doc: &Document) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for id in doc.descendants(doc.root()) {
        let Some(element) = doc.element(id) else {
            continue;
        };
        match element.name.as_str() {
            "img" | "source" | "link" | "image" | "use" | "video" | "input" => {
                id.index().hash(&mut hasher);
                for name in ["src", "srcset", "href", "rel", "media", "poster", "sizes"] {
                    element.attr(name).hash(&mut hasher);
                }
            }
            "style" => {
                id.index().hash(&mut hasher);
                doc.text_content(id).hash(&mut hasher);
            }
            "svg" => {
                // Inline drawings are rendered with the resources, so a
                // script that changes one (an icon's shape) needs them
                // rendered again.
                id.index().hash(&mut hasher);
                for part in doc.descendants(id) {
                    match &doc.get(part).data {
                        luma_dom::NodeData::Element(e) => {
                            e.name.hash(&mut hasher);
                            for a in &e.attrs {
                                a.name.hash(&mut hasher);
                                a.value.hash(&mut hasher);
                            }
                        }
                        luma_dom::NodeData::Text(t) => t.hash(&mut hasher),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        // Inline styles can name background images.
        if let Some(style) = element.attr("style")
            && style.contains("url(")
        {
            id.index().hash(&mut hasher);
            style.hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// The [`KeyboardEvent.key`][key] value of a key press.
///
/// [key]: https://w3c.github.io/uievents-key/
fn key_name(input: &crate::browser::Input) -> Option<&str> {
    use crate::browser::Input;
    Some(match input {
        Input::Char(c) => c.as_str(),
        Input::Space => " ",
        Input::Enter => "Enter",
        Input::Tab => "Tab",
        Input::Escape => "Escape",
        Input::Backspace => "Backspace",
        Input::Delete => "Delete",
        Input::Left => "ArrowLeft",
        Input::Right => "ArrowRight",
        Input::Up => "ArrowUp",
        Input::Down => "ArrowDown",
        Input::Home => "Home",
        Input::End => "End",
        _ => return None,
    })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(&h), Some(&l)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(h), Some(l)) = (hex(h), hex(l))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEWPORT: Viewport = Viewport {
        width: 200.0,
        height: 100.0,
    };

    fn page(html: &str) -> Page {
        Page::new(
            Url::parse("file:///base/index.html").unwrap(),
            luma_html::parse(html),
            Vec::new(),
            ImageMap::new(),
            Arc::new(FontContext::new()),
            VIEWPORT,
        )
    }

    /// A page whose inline scripts have run.
    #[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
    fn scripted(html: &str) -> Page {
        let url = Url::parse("file:///base/index.html").unwrap();
        let doc = luma_html::parse(html);
        let scripts = crate::scripts::collect(&doc, &url).0;
        Page::scripted(
            url,
            doc,
            Vec::new(),
            ImageMap::new(),
            Arc::new(FontContext::new()),
            VIEWPORT,
            luma_style::ColorScheme::Light,
            &scripts,
            false,
        )
    }

    #[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
    #[test]
    fn scripts_run_before_the_first_layout() {
        let p = scripted(
            "<body style='margin:0'><p id=p style='margin:0'>x</p>\
             <noscript><div style='height:900px'></div></noscript>\
             <script>document.getElementById('p').style.height = '300px';</script>",
        );
        // 300px of paragraph in a 100px viewport, and no `<noscript>`.
        assert_eq!(p.max_scroll_y(), 200.0);
    }

    #[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
    #[test]
    fn resources_added_by_scripts_are_loaded() {
        let dir = std::env::temp_dir().join(format!("luma-page-reload-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("late.css"), "p { height: 400px; margin: 0 }").unwrap();
        let url = Url::from_file_path(dir.join("index.html")).unwrap();
        let doc = luma_html::parse(
            "<body style='margin:0'><p>x</p><script>
               var link = document.createElement('link');
               link.rel = 'stylesheet';
               link.href = 'late.css';
               document.head.appendChild(link);
               addEventListener('scroll', function () { document.title = 'at ' + scrollY; });
               history.replaceState(null, '', '#moved');
             </script>",
        );
        let scripts = crate::scripts::collect(&doc, &url).0;
        let mut p = Page::scripted(
            url,
            doc,
            Vec::new(),
            ImageMap::new(),
            Arc::new(FontContext::new()),
            VIEWPORT,
            luma_style::ColorScheme::Light,
            &scripts,
            false,
        );
        assert_eq!(p.url().fragment(), Some("moved"));
        // The stylesheet arrives from another thread.
        let started = std::time::Instant::now();
        while p.reloading.is_some() && started.elapsed().as_secs() < 10 {
            p.tick();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(p.max_scroll_y(), 300.0);
        // Scripts hear of the user's scrolling, and can ask about layout.
        assert!(p.scroll(Scroll::Pixels(0.0, 120.0)));
        assert_eq!(p.title().as_deref(), Some("at 120"));
    }

    /// A page with a sideways scroller (300px of items in a 100px box)
    /// above a tall block, in a 200 x 100 viewport.
    const SCROLLER: &str = "<body style='margin:0'>\
        <div id=s style='width:100px;height:40px;overflow-x:auto;white-space:nowrap'>\
        <a href='one' style='display:inline-block;width:100px;height:20px'>1</a>\
        <a href='two' style='display:inline-block;width:100px;height:20px'>2</a>\
        <a href='three' style='display:inline-block;width:100px;height:20px'>3</a></div>\
        <div style='height:500px'></div>";

    fn node(p: &Page, id: &str) -> NodeId {
        p.doc
            .descendants(p.doc.root())
            .find(|&n| p.doc.element(n).is_some_and(|e| e.id() == Some(id)))
            .unwrap()
    }

    #[test]
    fn fixed_overlays_show_their_nested_layers_when_scrolled() {
        let mut p = page(
            "<body style='margin:0;height:3000px;background:#eee'>\
             <div style='position:fixed;inset:0;z-index:100;background:rgba(0,0,0,.4);\
                         backdrop-filter:blur(20px)'>\
             <div style='display:flex;width:100%;height:100%;align-items:center;justify-content:center'>\
             <div style='position:relative;z-index:1;width:100px;height:50px;background:white;\
                         clip-path:inset(0 round 8px)'></div></div></div>",
        );
        for y in [0.0, 1500.0] {
            p.scroll_to(0.0, y);
            let canvas = p.paint(200, 100, 1.0);
            assert_eq!(
                canvas.pixel(100, 50).map(|c| c[0]),
                Some(255),
                "panel at scroll {y}"
            );
        }
    }

    #[test]
    fn elements_with_overflow_scroll_sideways() {
        let mut p = page(SCROLLER);
        let s = node(&p, "s");
        let link = |p: &Page| p.link_at(10.0, 10.0).map(|u| u.path().to_owned());
        assert_eq!(link(&p).as_deref(), Some("/base/one"));
        // Over the scroller, a sideways scroll moves its contents, not
        // the page (which has nowhere to go sideways anyway).
        assert!(p.scroll_at(10.0, 10.0, Scroll::Pixels(120.0, 0.0)));
        assert_eq!(p.element_scroll(s), (120.0, 0.0));
        assert_eq!(p.scroll_position(), (0.0, 0.0));
        assert_eq!(link(&p).as_deref(), Some("/base/two"), "hits follow");
        // It stops at the end of its contents, then at the start.
        assert!(p.scroll_at(10.0, 10.0, Scroll::Pixels(500.0, 0.0)));
        let (end, _) = p.element_scroll(s);
        assert!((200.0..=215.0).contains(&end), "{end}");
        assert!(
            !p.scroll_at(10.0, 10.0, Scroll::Pixels(50.0, 0.0)),
            "at the end"
        );
        assert_eq!(link(&p).as_deref(), Some("/base/three"));
        assert!(p.scroll_at(10.0, 10.0, Scroll::Pixels(-1000.0, 0.0)));
        assert_eq!(p.element_scroll(s), (0.0, 0.0));
        // A vertical scroll over it goes to the page: the scroller has no
        // vertical overflow.
        assert!(p.scroll_at(10.0, 10.0, Scroll::Pixels(0.0, 30.0)));
        assert_eq!(p.scroll_position(), (0.0, 30.0));
        assert_eq!(p.element_scroll(s), (0.0, 0.0));
        // Away from the scroller, sideways scrolls do nothing here.
        assert!(!p.scroll_at(10.0, 60.0, Scroll::Pixels(50.0, 0.0)));
    }

    #[test]
    fn element_scroll_survives_relayout_and_paints_scrolled() {
        let mut p = page(SCROLLER);
        let s = node(&p, "s");
        let before = p.paint(200, 100, 1.0);
        assert!(p.scroll_at(10.0, 10.0, Scroll::Pixels(100.0, 0.0)));
        let after = p.paint(200, 100, 1.0);
        assert!(before.pixels != after.pixels, "the contents moved");
        // A resize lays the page out again; the offset is kept.
        p.set_viewport(Viewport {
            width: 180.0,
            height: 100.0,
        });
        assert_eq!(p.element_scroll(s), (100.0, 0.0));
        assert_eq!(
            p.link_at(10.0, 10.0)
                .map(|u| u.path().to_owned())
                .as_deref(),
            Some("/base/two")
        );
    }

    #[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
    #[test]
    fn scripts_scroll_elements_and_hear_the_user_do_it() {
        let mut p = scripted(&format!(
            "{SCROLLER}<script>
               var s = document.getElementById('s');
               s.addEventListener('scroll', function () {{ document.title = 'at ' + s.scrollLeft; }});
               document.title = [s.scrollLeft, s.scrollWidth >= 300, s.clientWidth].join();
               s.scrollLeft = 150;
               document.body.dataset.read = s.scrollLeft + ' ' + s.firstElementChild.getBoundingClientRect().left;
             </script>"
        ));
        let s = node(&p, "s");
        assert_eq!(p.title().as_deref(), Some("0,true,100"));
        // What the script set is what it reads and what is shown.
        let body = p
            .doc
            .descendants(p.doc.root())
            .find(|&n| p.doc.element(n).is_some_and(|e| e.name == "body"))
            .unwrap();
        assert_eq!(
            p.doc.element(body).unwrap().attr("data-read"),
            Some("150 -150")
        );
        assert_eq!(p.element_scroll(s), (150.0, 0.0));
        // The user's scrolling is a `scroll` event with the new offset.
        assert!(p.scroll_at(10.0, 10.0, Scroll::Pixels(-50.0, 0.0)));
        assert_eq!(p.title().as_deref(), Some("at 100"));
    }

    #[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
    #[test]
    fn shadow_trees_render_with_slots_and_scoped_styles() {
        let mut p = scripted(
            "<style>em { height: 99px !important } x-card { line-height: 20px !important }</style>\
             <body style='margin:0'><p id=outer style='margin:0;line-height:20px'>outer</p>\
             <x-card id=h><span slot=title id=t>T</span><b id=d>D</b><i slot=nowhere id=n>N</i></x-card>\
             <script>
               var h = document.getElementById('h'), r = h.attachShadow({ mode: 'open' });
               r.innerHTML = '<style>:host { display: block; line-height: 90px } b { height: 9px } ' +
                 'p { height: 50px; margin: 0 } ::slotted(b) { display: block; height: 30px }</style>' +
                 '<p id=first><slot name=title></slot></p><slot></slot>' +
                 '<slot name=missing><em id=fb style=\"display:block;height:7px\">fallback</em></slot>';
               var top = function (el) { return el.getBoundingClientRect().top; };
               document.title = [
                 document.getElementById('outer').offsetHeight, top(r.getElementById('first')),
                 Math.floor(top(document.getElementById('t'))), top(document.getElementById('d')),
                 top(r.getElementById('fb')), document.getElementById('n').offsetWidth,
                 h.offsetHeight
               ].join();
             </script>",
        );
        // The page's styles stay out of the card, but beat its own for the
        // host. The page's `<p>` keeps its own height; the card is its shadow
        // tree with the title in the first slot, the rest in the second,
        // the third slot's fallback, and nothing for the unassigned child.
        assert_eq!(p.title().as_deref(), Some("20,20,20,70,100,0,87"));
        let _ = p.tick();
    }

    #[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
    #[test]
    fn scroll_driven_style_changes_skip_the_restyle() {
        let mut p = scripted(
            "<body style='margin:0'><div id=a style='height:20px;transform:translateY(0px);opacity:1'>a</div>\
             <div style='height:2000px'></div><script>
               var a = document.getElementById('a');
               addEventListener('scroll', function () {
                 a.style.transform = 'translateY(' + scrollY / 2 + 'px)';
                 a.style.opacity = String(1 - scrollY / 1000);
                 if (scrollY > 500) a.style.height = '40px';
               });
             </script>",
        );
        let a = node(&p, "a");
        let restyles = p.restyles;
        let reference = |p: &Page| {
            // What a full restyle makes of the same document.
            let mut q = page("");
            q.doc = p.doc.clone();
            q.restyle();
            q.styles.get(a).cloned()
        };
        assert!(p.scroll(Scroll::Pixels(0.0, 100.0)));
        p.tick();
        assert_eq!(p.restyles, restyles, "patched, not restyled");
        assert_eq!(p.inline_patches, 1);
        assert_eq!(p.styles.get(a).map(|s| s.opacity), Some(0.9));
        assert_eq!(p.styles.get(a).cloned(), reference(&p));
        // Painting matches a page that restyled in full.
        let patched = p.paint(200, 100, 1.0);
        p.restyle();
        assert!(patched.pixels == p.paint(200, 100, 1.0).pixels);
        // A layout change still restyles.
        let restyles = p.restyles;
        assert!(p.scroll(Scroll::Pixels(0.0, 500.0)));
        p.tick();
        assert_eq!(p.restyles, restyles + 1);
        assert_eq!(p.styles.get(a).cloned(), reference(&p));
    }

    #[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
    #[test]
    fn scroll_containers_snap() {
        // Items 100px wide every 120px, snapping at 20px in; the last
        // one's end at the end.
        let mut p = scripted(
            "<body style='margin:0'><div id=s style='width:150px;height:40px;overflow-x:auto;\
             white-space:nowrap;scroll-snap-type:x mandatory;scroll-padding-left:20px;font-size:0'>\
             <i style='display:inline-block;width:100px;height:20px;margin-left:20px;scroll-snap-align:start'></i>\
             <i style='display:inline-block;width:100px;height:20px;margin-left:20px;scroll-snap-align:start'></i>\
             <i style='display:inline-block;width:100px;height:20px;margin-left:20px;scroll-snap-align:start end'></i>\
             </div><script>
               var s = document.getElementById('s'), seen = [];
               s.addEventListener('scroll', function () { seen.push(Math.round(s.scrollLeft)); });
             </script>",
        );
        let s = node(&p, "s");
        let run = |p: &mut Page, js: &str| {
            if let Some(script) = p.script.as_mut() {
                script.run_script(&mut p.doc, js, "test");
            }
            p.after_script();
        };
        // A script scroll comes to rest at the nearest snap position.
        run(&mut p, "s.scrollLeft = 100;");
        assert_eq!(p.element_scroll(s), (120.0, 0.0));
        // Snapping off (as during a scripted animation), then on again:
        // it re-snaps.
        run(
            &mut p,
            "s.style.scrollSnapType = 'none'; s.scrollLeft = 170;",
        );
        assert_eq!(p.element_scroll(s), (170.0, 0.0));
        run(&mut p, "s.style.scrollSnapType = 'x mandatory';");
        assert_eq!(
            p.element_scroll(s),
            (210.0, 0.0),
            "the end of the last item"
        );
        // The user's scroll snaps once they stop.
        assert!(p.scroll_at(10.0, 10.0, Scroll::Pixels(-160.0, 0.0)));
        assert_eq!(p.element_scroll(s), (50.0, 0.0), "not while scrolling");
        std::thread::sleep(SNAP_AFTER);
        assert!(p.tick());
        assert_eq!(p.element_scroll(s), (0.0, 0.0));
        // Scripts heard every move.
        p.clock = Some(1.0);
        p.tick();
        if let Some(script) = p.script.as_mut() {
            script.run_script(&mut p.doc, "document.title = seen.join();", "test");
        }
        // `scroll` events come a frame later, with the position then, so
        // only the resting positions are certain to have been seen.
        let seen = p.title().unwrap_or_default();
        let seen: Vec<&str> = seen.split(',').collect();
        for rest in ["120", "210", "0"] {
            assert!(seen.contains(&rest), "{seen:?}");
        }
        assert_eq!(seen.last(), Some(&"0"));
    }

    #[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
    #[test]
    fn script_timers_run_on_the_page_clock() {
        let mut p = scripted(
            "<body><script>
               setTimeout(function () { document.title = 'now'; }, 0);
               setTimeout(function () { document.title = 'later'; }, 500);
             </script>",
        );
        assert_eq!(p.title().as_deref(), Some("now"));
        assert!(p.is_animating(), "a timer is pending");
        p.clock = Some(0.1);
        assert!(!p.tick());
        p.clock = Some(0.6);
        assert!(p.tick());
        assert_eq!(p.title().as_deref(), Some("later"));
        assert!(!p.is_animating());
        assert!(!p.tick());
    }

    #[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
    #[test]
    fn scripts_see_typing_and_can_stop_a_submission() {
        let mut p = scripted(
            "<form id=f action='/search'><input id=q name=q autofocus></form>
             <script>
               var q = document.getElementById('q');
               q.addEventListener('input', function () { document.title = 'typed ' + q.value; });
               document.getElementById('f').addEventListener('submit', function (e) {
                 if (q.value !== 'ok') e.preventDefault();
               });
             </script>",
        );
        use crate::browser::Input;
        assert!(p.insert_text("no"));
        assert_eq!(p.title().as_deref(), Some("typed no"));
        assert_eq!(p.key(&Input::Enter, false), (true, None));
        p.key(&Input::Backspace, false);
        p.key(&Input::Backspace, false);
        p.insert_text("ok");
        let (_, request) = p.key(&Input::Enter, false);
        assert_eq!(
            request.map(|r| r.url.to_string()).as_deref(),
            Some("file:///search?q=ok")
        );
    }

    fn tall() -> Page {
        page("<body style='margin:0'><div style='height:1000px'></div>")
    }

    #[test]
    fn scrolling_is_clamped_to_the_document() {
        let mut p = tall();
        assert_eq!(p.max_scroll_y(), 900.0);
        assert!(!p.scroll(Scroll::Lines(0.0, -1.0)), "already at the top");
        assert!(p.scroll(Scroll::Lines(0.0, 2.0)));
        assert_eq!(p.scroll_position(), (0.0, 2.0 * LINE_HEIGHT));
        assert!(p.scroll(Scroll::Pixels(0.0, -30.0)));
        assert_eq!(p.scroll_position(), (0.0, 50.0));
        assert!(p.scroll(Scroll::Pages(1.0)));
        assert_eq!(p.scroll_position(), (0.0, 50.0 + 100.0 * PAGE_FRACTION));
        assert!(p.scroll(Scroll::Bottom));
        assert_eq!(p.scroll_position(), (0.0, 900.0));
        assert!(
            !p.scroll(Scroll::Pixels(0.0, 1.0e9)),
            "already at the bottom"
        );
        assert!(p.scroll(Scroll::Top));
        assert_eq!(p.scroll_position(), (0.0, 0.0));
        assert!(!p.scroll(Scroll::Pixels(0.0, f32::NAN)));
        assert!(!p.scroll(Scroll::Pixels(f32::INFINITY, 10.0)));
        assert_eq!(p.scroll_position(), (0.0, 0.0));
    }

    #[test]
    fn key_scrolls_animate_to_their_target() {
        let mut p = tall();
        p.clock = Some(10.0);
        assert!(p.scroll_smoothly(Scroll::Pages(1.0)));
        let target = 100.0 * PAGE_FRACTION;
        assert_eq!(p.scroll_position(), (0.0, 0.0), "starts where it was");
        assert!(p.is_animating());
        p.clock = Some(10.05);
        assert!(p.tick());
        let mid = p.scroll_position().1;
        assert!(mid > 0.0 && mid < target, "partway: {mid}");
        // A second press continues from the destination.
        assert!(p.scroll_smoothly(Scroll::Pages(1.0)));
        p.clock = Some(11.0);
        p.tick();
        assert_eq!(p.scroll_position(), (0.0, 2.0 * target));
        assert!(!p.is_animating(), "done");
        // A trackpad scroll takes over mid-way.
        assert!(p.scroll_smoothly(Scroll::Top));
        p.clock = Some(11.05);
        p.tick();
        assert!(p.scroll(Scroll::Pixels(0.0, 10.0)));
        assert!(!p.is_animating());
        assert!(!p.scroll_smoothly(Scroll::Lines(0.0, 0.0)), "nowhere to go");
    }

    #[test]
    fn narrow_pages_do_not_scroll_sideways() {
        let mut p = tall();
        assert_eq!(p.max_scroll_x(), 0.0);
        assert!(!p.scroll(Scroll::Lines(3.0, 0.0)));
        assert!(!p.scroll(Scroll::Pixels(50.0, 0.0)));
    }

    #[test]
    fn wide_pages_scroll_sideways_independently() {
        let mut p = page("<body style='margin:0'><div style='width:500px; height:300px'>");
        assert_eq!(p.max_scroll_x(), 300.0);
        assert_eq!(p.max_scroll_y(), 200.0);
        assert!(p.scroll(Scroll::Lines(1.0, 0.0)));
        assert_eq!(p.scroll_position(), (LINE_HEIGHT, 0.0));
        assert!(p.scroll(Scroll::Pixels(1.0e6, 15.0)));
        assert_eq!(p.scroll_position(), (300.0, 15.0));
        // Vertical jumps keep the horizontal position.
        assert!(p.scroll(Scroll::Bottom));
        assert_eq!(p.scroll_position(), (300.0, 200.0));
        assert!(p.scroll(Scroll::Pixels(-1.0e6, 0.0)));
        assert_eq!(p.scroll_position(), (0.0, 200.0));
    }

    #[test]
    fn body_overflow_applies_to_the_viewport() {
        // CSS Overflow 3 §3.3: the body's `overflow` goes to the viewport
        // when the root's is `visible`; the body itself doesn't clip.
        let p = page(
            "<style>html, body { height: 100%; margin: 0 } body { overflow-x: hidden }</style>\
             <div style='height:1000px'></div>\
             <div style='position:absolute; left:900px; top:0; width:100px; height:10px'></div>",
        );
        assert_eq!(p.max_scroll_x(), 0.0, "sideways overflow is hidden");
        assert_eq!(p.max_scroll_y(), 900.0, "the page still scrolls down");
        let p = page(
            "<style>html { overflow: hidden }</style><body style='margin:0'>\
             <div style='width:900px; height:1000px'></div>",
        );
        // Vertical scrolling stays possible: without script, nothing would
        // ever lift a loading-time `overflow: hidden`.
        assert_eq!((p.max_scroll_x(), p.max_scroll_y()), (0.0, 900.0));
        let p = page(
            "<style>html { overflow-x: clip }</style><body style='margin:0'>\
             <div style='width:900px; height:1000px'></div>",
        );
        assert_eq!((p.max_scroll_x(), p.max_scroll_y()), (0.0, 900.0));
    }

    #[test]
    fn clipped_overflow_does_not_widen_the_page() {
        let p = page(
            "<body style='margin:0'><div style='overflow:hidden; width:100px'>\
             <div style='width:5000px; height:10px'></div></div>\
             <div style='overflow-x:clip; width:100px'><div style='width:5000px; height:1000px'></div></div>",
        );
        assert_eq!(p.max_scroll_x(), 0.0);
        assert_eq!(p.max_scroll_y(), 910.0, "overflow-x: clip leaves y visible");
    }

    #[test]
    fn base_href_changes_what_links_resolve_against() {
        let p = page(
            "<head><base href='https://cdn.example/docs/'></head>\
             <body style='margin:0'><a href='guide.html' style='display:block; height:20px'>x</a>",
        );
        assert_eq!(
            p.link_at(5.0, 5.0).map(|u| u.to_string()).as_deref(),
            Some("https://cdn.example/docs/guide.html")
        );
        let doc = luma_html::parse("<base href='javascript:alert(1)'><p>");
        let url = Url::parse("https://a.example/x/y.html").unwrap();
        assert_eq!(
            crate::navigate::document_base(&doc, &url),
            url,
            "only http(s) and file"
        );
    }

    #[test]
    fn short_pages_do_not_scroll() {
        let mut p = page("<p>short");
        assert_eq!(p.max_scroll_y(), 0.0);
        assert!(!p.scroll(Scroll::Bottom));
        assert!(!p.scroll(Scroll::Pages(3.0)));
    }

    #[test]
    fn resizing_relayouts_and_reclamps_scroll() {
        let mut p = page("<body style='margin:0'><div style='width:500px; height:1000px'>");
        p.scroll(Scroll::Pixels(1.0e6, 1.0e6));
        assert_eq!(p.scroll_position(), (300.0, 900.0));
        p.set_viewport(Viewport {
            width: 450.0,
            height: 600.0,
        });
        assert_eq!((p.max_scroll_x(), p.max_scroll_y()), (50.0, 400.0));
        assert_eq!(p.scroll_position(), (50.0, 400.0));
    }

    #[test]
    fn resizing_reruns_media_queries() {
        let html = "<style>body { margin:0; background:red }\
                    @media (min-width: 300px) { body { background:blue } }</style>";
        let mut p = page(html);
        assert_eq!(p.paint(10, 10, 1.0).pixel(0, 0), Some([255, 0, 0, 255]));
        p.set_viewport(Viewport {
            width: 400.0,
            height: 100.0,
        });
        assert_eq!(p.paint(10, 10, 1.0).pixel(0, 0), Some([0, 0, 255, 255]));
    }

    #[test]
    fn painting_follows_the_scroll_position() {
        let mut p = page(
            "<body style='margin:0'><div style='height:150px; background:red'></div>\
             <div style='height:150px; background:blue'></div>",
        );
        assert_eq!(p.paint(10, 10, 1.0).pixel(0, 0), Some([255, 0, 0, 255]));
        p.scroll(Scroll::Pixels(0.0, 160.0));
        assert_eq!(p.paint(10, 10, 1.0).pixel(0, 0), Some([0, 0, 255, 255]));

        let mut wide = page(
            "<body style='margin:0; white-space:nowrap; font-size:0'>\
             <span style='display:inline-block; width:250px; height:10px; background:red'></span>\
             <span style='display:inline-block; width:250px; height:10px; background:blue'></span>",
        );
        assert_eq!(wide.paint(10, 10, 1.0).pixel(0, 0), Some([255, 0, 0, 255]));
        wide.scroll(Scroll::Pixels(260.0, 0.0));
        assert_eq!(wide.paint(10, 10, 1.0).pixel(0, 0), Some([0, 0, 255, 255]));
    }

    #[test]
    fn links_are_found_under_the_pointer() {
        let p = page(
            "<body style='margin:0; line-height:20px'>\
             <p style='margin:0'><a href='other.html#x'><b>bold link</b></a> plain</p>\
             <div style='height:20px'><a href='javascript:void(0)'>js</a></div>\
             <a href='https://example.com/' style='display:block; height:20px'></a>",
        );
        let link = p.link_at(2.0, 10.0).expect("inside the bold link text");
        assert_eq!(link.as_str(), "file:///base/other.html#x");
        assert_eq!(p.link_at(190.0, 10.0), None, "past the end of the line");
        assert_eq!(p.link_at(2.0, 30.0), None, "javascript: links");
        assert_eq!(
            p.link_at(150.0, 50.0).map(|u| u.to_string()).as_deref(),
            Some("https://example.com/"),
            "an empty block link"
        );
    }

    #[test]
    fn links_follow_the_scroll_position() {
        let mut p = page(
            "<body style='margin:0'><div style='height:300px'></div>\
             <a href='b.html' style='display:block; height:20px'></a>\
             <div style='height:300px'></div>",
        );
        assert_eq!(p.link_at(5.0, 5.0), None);
        p.scroll(Scroll::Pixels(0.0, 295.0));
        assert!(p.link_at(5.0, 10.0).is_some());
    }

    #[test]
    fn fragments_scroll_to_their_target() {
        let mut p = page(
            "<body style='margin:0'><div style='height:300px'></div>\
             <h2 id='café' style='margin:0; height:10px'>x</h2><div style='height:300px'></div>\
             <a name=named style='display:block'>n</a><div style='height:300px'></div>\
             <div id=hidden style='display:none'></div>",
        );
        assert!(p.scroll_to_fragment("caf%C3%A9"), "percent-decoded");
        assert_eq!(p.scroll_position().1, 300.0);
        assert!(p.scroll_to_fragment("named"));
        assert_eq!(p.scroll_position().1, 610.0);
        assert!(p.scroll_to_fragment("top"));
        assert_eq!(p.scroll_position().1, 0.0);
        assert!(!p.scroll_to_fragment("missing"));
        assert!(!p.scroll_to_fragment("hidden"), "no box to scroll to");
        assert_eq!(p.scroll_position().1, 0.0);
    }

    #[test]
    fn title_is_collapsed_text() {
        assert_eq!(
            page("<title>  Hello,\n   world </title>")
                .title()
                .as_deref(),
            Some("Hello, world")
        );
        assert_eq!(page("<title> </title>").title(), None);
        assert_eq!(page("<p>no title").title(), None);
    }

    #[test]
    fn hit_testing_follows_stacking_and_fixed_boxes() {
        let mut p = page(
            "<body style='margin:0'>\
             <a href=fixed style='position:fixed; top:0; left:0; width:50px; height:20px; display:block'></a>\
             <a href=low style='position:absolute; top:40px; left:0; width:50px; height:20px; \
              display:block; z-index:2'></a>\
             <a href=high style='position:absolute; top:40px; left:0; width:50px; height:20px; \
              display:block; z-index:1'></a>\
             <div style='height:1000px'></div>",
        );
        let at = |p: &Page, x, y| p.link_at(x, y).map(|u| u.path().to_owned());
        assert_eq!(
            at(&p, 5.0, 45.0).as_deref(),
            Some("/base/low"),
            "higher z-index wins"
        );
        p.scroll_to(0.0, 300.0);
        assert_eq!(
            at(&p, 5.0, 5.0).as_deref(),
            Some("/base/fixed"),
            "fixed ignores scroll"
        );
        assert_eq!(at(&p, 5.0, 45.0), None, "the absolute links scrolled away");
    }

    #[test]
    fn cursors_follow_the_topmost_box() {
        use luma_style::Cursor;
        let p = page(
            "<body style='margin:0; line-height:20px'><a href=x>link</a>\
             <div style='cursor:move; height:20px'></div><p style='margin:0'>words</p>\
             <div style='height:20px'></div>",
        );
        assert_eq!(p.cursor_at(2.0, 10.0), Cursor::Pointer);
        assert_eq!(p.cursor_at(2.0, 30.0), Cursor::Move);
        assert_eq!(p.cursor_at(2.0, 50.0), Cursor::Text);
        assert_eq!(p.cursor_at(150.0, 70.0), Cursor::Default);
    }

    #[test]
    fn hover_restyles_only_when_it_matters() {
        let mut p = page(
            "<style>a:hover { background: red }</style><body style='margin:0; line-height:20px'>\
             <a href=x style='display:block'>link</a><p style='margin:0'>text</p>",
        );
        let red = |p: &Page| {
            p.list
                .iter()
                .any(|i| matches!(i, DisplayItem::Rect { color, .. } if *color == luma_style::Color::rgb(255, 0, 0)))
        };
        assert!(!red(&p));
        assert!(p.set_hover(Some((5.0, 10.0))), "entering the link restyles");
        assert!(red(&p));
        assert!(
            !p.set_hover(Some((6.0, 11.0))),
            "same element: nothing to do"
        );
        assert!(p.set_hover(Some((5.0, 30.0))), "leaving it restyles");
        assert!(!red(&p));
        assert!(!p.set_hover(Some((6.0, 31.0))));
        // No :active or :focus rules: pressing changes no style.
        assert!(!p.press(5.0, 10.0));
        assert!(!p.release());
    }

    #[test]
    fn hit_testing_follows_transforms() {
        let p = page(
            "<body style='margin:0'><div id=t style='transform:translateX(100px) rotate(90deg); \
             transform-origin:0 0; width:50px; height:10px'></div>",
        );
        let id = |n: Option<NodeId>| {
            n.and_then(|n| p.doc.element(n))
                .and_then(|e| e.id())
                .map(str::to_owned)
        };
        // Rotated about its top-left corner, then moved right: it covers
        // x 90..100, y 0..50.
        assert_eq!(id(p.element_at(95.0, 40.0)).as_deref(), Some("t"));
        assert_ne!(id(p.element_at(20.0, 5.0)).as_deref(), Some("t"));
    }

    #[test]
    fn forms_take_clicks_and_keys_and_submit() {
        use crate::browser::Input;
        let mut p = page(
            "<body style='margin:0'><form action='/go' method=post>\
             <input name=q autofocus style='display:block; width:100px; height:20px; margin:0; padding:0; border:0'>\
             <label style='display:block; height:20px'><input type=checkbox name=c>keep</label>\
             <input type=submit value=Go style='display:block; width:50px; height:20px'></form>",
        );
        assert!(p.has_text_focus(), "autofocus");
        for c in ["h", "i", "!"] {
            assert_eq!(p.key(&Input::Char(c.into()), false), (true, None));
        }
        assert_eq!(p.key(&Input::Backspace, false), (true, None));
        // The field shows what was typed.
        assert!(
            p.tree.dump(Some(&p.doc)).contains("\"hi\""),
            "{}",
            p.tree.dump(Some(&p.doc))
        );
        // Clicking the label's text toggles the checkbox.
        p.press(60.0, 30.0);
        assert_eq!(p.activate(60.0, 30.0), (true, None));
        // The button submits.
        let (_, request) = p.activate(10.0, 50.0);
        let request = request.expect("a submission");
        assert_eq!(request.url.as_str(), "file:///go");
        assert_eq!(
            request
                .body
                .map(|(_, b)| String::from_utf8(b).unwrap())
                .as_deref(),
            Some("q=hi&c=on")
        );
        // Enter in the field submits too.
        p.press(10.0, 10.0);
        let (handled, request) = p.key(&Input::Enter, false);
        assert!(handled && request.is_some());
    }

    #[test]
    fn animation_frames_match_a_full_restyle() {
        let html = "<style>\
            body { margin: 0 }\
            @keyframes slide { to { transform: translateX(200px) rotate(30deg) } }\
            @keyframes fade { 50% { opacity: .2; background-color: #36c } }\
            @keyframes shimmer { to { background-position: 300px 0 } }\
            @keyframes ink { to { color: #e33 } }\
            .a { width: 80px; height: 40px; background: #fc0; animation: slide 2s linear infinite }\
            .b { position: absolute; top: 120px; left: 20px; width: 100px; height: 60px;\
                 background: #e33; animation: fade 1.5s ease-in-out infinite;\
                 box-shadow: 0 0 12px #000 }\
            .c { position: relative; height: 30px; margin-top: 160px }\
            .c::after { content: ''; position: absolute; inset: 0; animation: shimmer 1s linear infinite;\
                 background: linear-gradient(90deg, #eee, #999, #eee) 0 0 / 300px 100% }\
            a { font: 20px sans-serif; animation: ink 1s infinite alternate }\
            </style><div class=a></div><div class=b></div><div class=c></div><a>link text</a>";
        let mut p = page(html);
        p.clock = Some(0.0);
        p.restyle();
        assert!(p.is_animating() && p.styles.has_animated_elements());
        let _ = p.paint(400, 300, 1.0);
        for t in [0.1, 0.37, 0.8, 1.3] {
            p.clock = Some(t);
            assert!(p.tick());
            let fast = p.paint(400, 300, 1.0);
            let mut full = page(html);
            full.clock = Some(t);
            full.restyle();
            let reference = full.paint(400, 300, 1.0);
            let differing = fast
                .pixels
                .chunks_exact(4)
                .zip(reference.pixels.chunks_exact(4))
                .filter(|(a, b)| a.iter().zip(b.iter()).any(|(x, y)| x.abs_diff(*y) > 2))
                .count();
            assert_eq!(differing, 0, "at {t}s");
        }
        assert_eq!(p.fast_ticks, 4, "every frame took the fast path");
    }

    #[test]
    fn tiled_painting_matches_painting_everything() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../paint/tests/fixtures");
        let mut pages = 0;
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "html") {
                continue;
            }
            let html = std::fs::read_to_string(&path).unwrap()
                + "<div style='height:1500px; width:900px'></div>";
            let mut p = Page::new(
                Url::parse("file:///base/index.html").unwrap(),
                luma_html::parse(&html),
                Vec::new(),
                ImageMap::new(),
                Arc::new(FontContext::new()),
                Viewport {
                    width: 400.0,
                    height: 300.0,
                },
            );
            for (x, y, scale) in [
                (0.0, 0.0, 1.0),
                (0.0, 300.0, 2.0),
                (120.0, 300.0, 2.0),
                (250.0, 517.0, 1.0),
                (37.5, 517.5, 2.0),
            ] {
                p.scroll_to(x, y);
                let (w, h) = ((400.0 * scale) as u32, (300.0 * scale) as u32);
                let tiled = p.paint(w, h, scale);
                // Twice: the second time comes from the cache.
                let cached = p.paint(w, h, scale);
                assert_eq!(tiled, cached, "{path:?}");
                let full = luma_paint::paint_scaled(
                    &p.list,
                    &p.fonts,
                    w,
                    h,
                    (p.scroll_x, p.scroll_y),
                    scale,
                );
                let same = tiled
                    .pixels
                    .chunks_exact(4)
                    .zip(full.pixels.chunks_exact(4))
                    .filter(|(a, b)| a.iter().zip(b.iter()).all(|(x, y)| x.abs_diff(*y) <= 8))
                    .count();
                let total = (w * h) as usize;
                assert!(
                    same as f64 / total as f64 > 0.995,
                    "{path:?} at ({x}, {y}) ×{scale}: {same}/{total} pixels match"
                );
            }
            pages += 1;
        }
        assert!(pages > 20);
    }

    /// Not a test: walks real sign-in flows over the network.
    /// `cargo test -p luma live_form_flows -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_form_flows() {
        use crate::browser::Input;
        let viewport = Viewport {
            width: 1280.0,
            height: 800.0,
        };
        let open = |request: &luma_loader::Request| {
            let loaded = crate::navigate::load_request(request, false);
            Page::new(
                loaded.url,
                loaded.doc,
                loaded.sheets,
                loaded.images,
                Arc::new(FontContext::new()),
                viewport,
            )
        };
        let get = |u: &str| luma_loader::Request::get(Url::parse(u).unwrap());
        let text = |p: &Page| p.doc.text_content(p.doc.root());
        let field = |p: &Page, name: &str| {
            p.doc
                .descendants(p.doc.root())
                .find(|&n| {
                    p.doc
                        .element(n)
                        .is_some_and(|e| e.attr("name") == Some(name))
                })
                .unwrap()
        };

        // Cookies set on a redirect are sent on the next request.
        let p = open(&get("https://httpbin.org/cookies/set?luma=works"));
        eprintln!(
            "httpbin: {} -> {}",
            p.url(),
            text(&p).trim().replace(char::is_whitespace, "")
        );

        // Hacker News: type bad credentials and press Enter.
        let mut p = open(&get("https://news.ycombinator.com/login"));
        p.state.focus = Some(field(&p, "acct"));
        for c in "luma-test-user".chars() {
            p.key(&Input::Char(c.to_string()), false);
        }
        p.key(&Input::Tab, false);
        for c in "wrong-password".chars() {
            p.key(&Input::Char(c.to_string()), false);
        }
        let (_, request) = p.key(&Input::Enter, false);
        let request = request.expect("Enter submits");
        eprintln!(
            "hn: POST {} body {:?}",
            request.url,
            request
                .body
                .as_ref()
                .map(|b| String::from_utf8_lossy(&b.1).into_owned())
        );
        let p = open(&request);
        eprintln!(
            "hn: -> {} says {:?}",
            p.url(),
            text(&p)
                .split_whitespace()
                .take(6)
                .collect::<Vec<_>>()
                .join(" ")
        );

        // DuckDuckGo's HTML search: a GET form.
        let mut p = open(&get("https://html.duckduckgo.com/html/"));
        p.state.focus = Some(field(&p, "q"));
        p.insert_text("rust browser engine");
        let (_, request) = p.key(&Input::Enter, false);
        let request = request.expect("Enter submits");
        let p = open(&request);
        eprintln!(
            "ddg: {} -> {} links",
            request.url,
            p.doc
                .descendants(p.doc.root())
                .filter(|&n| p.doc.element(n).is_some_and(|e| e.name == "a"))
                .count()
        );
    }

    /// Not a test: times what scripts cost on real pages, as the window
    /// runs them: making the page, idle frames, and scroll frames.
    /// `cargo test --release -p luma script_frame_costs -- --ignored --nocapture`,
    /// with `LUMA_SITES="url url ..."` to measure other pages.
    #[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
    #[test]
    #[ignore]
    fn script_frame_costs() {
        use std::time::{Duration, Instant};
        let sites = std::env::var("LUMA_SITES").unwrap_or_else(|_| {
            "https://www.apple.com/ca/ https://github.com/rust-lang/rust".to_owned()
        });
        luma_loader::cache::enable();
        for u in sites.split_whitespace() {
            let url = Url::parse(u).unwrap();
            luma_loader::cache::clear();
            let t = Instant::now();
            let loaded = crate::navigate::load(&url, false);
            let fetched = t.elapsed();
            let viewport = Viewport {
                width: 1280.0,
                height: 800.0,
            };
            let fonts =
                Arc::new(FontContext::with_system_fonts().with_web_fonts(&loaded.web_fonts));
            let t = Instant::now();
            let mut p = Page::scripted(
                loaded.url,
                loaded.doc,
                loaded.sheets,
                loaded.images,
                fonts,
                viewport,
                luma_style::ColorScheme::Light,
                &loaded.scripts,
                false,
            )
            .with_backgrounds(loaded.backgrounds);
            eprintln!(
                "{u}: fetched in {fetched:?}, page made (scripts, layout) in {:?}, {} scripts",
                t.elapsed(),
                loaded.scripts.scripts.len()
            );
            let _ = p.paint(2560, 1600, 2.0);
            for round in 0..3 {
                let frames = 120u32;
                let (mut ticking, mut busy, mut worst) =
                    (Duration::ZERO, Duration::ZERO, Duration::ZERO);
                let mut redraws = 0;
                let before = p.restyles;
                for _ in 0..frames {
                    std::thread::sleep(Duration::from_millis(16));
                    let f = Instant::now();
                    let redraw = p.is_animating() && p.tick();
                    ticking += f.elapsed();
                    if redraw {
                        redraws += 1;
                        let _ = p.paint(2560, 1600, 2.0);
                    }
                    busy += f.elapsed();
                    worst = worst.max(f.elapsed());
                }
                eprintln!(
                    "{u}: idle round {round}: frame {:?} on average ({:?} ticking), {worst:?} at \
                     worst; {redraws}/{frames} frames redrawn, {} restyles, animating: {}",
                    busy / frames,
                    ticking / frames,
                    p.restyles - before,
                    p.is_animating()
                );
            }
            let frames = 60;
            for (name, dx, dy) in [("vertical", 0.0, 40.0), ("horizontal", 40.0, 0.0)] {
                let _ = p.paint(2560, 1600, 2.0);
                let before = p.restyles;
                let t = Instant::now();
                for i in 0..frames {
                    let sign = if i % 20 < 10 { 1.0 } else { -1.0 };
                    p.scroll(Scroll::Pixels(dx * sign, dy * sign));
                    p.tick();
                    let _ = p.paint(2560, 1600, 2.0);
                }
                eprintln!(
                    "{u}: {name} scroll frame at 2x: {:?} ({} restyles), scrolls {} x {}",
                    t.elapsed() / frames,
                    p.restyles - before,
                    p.max_scroll_x(),
                    p.max_scroll_y()
                );
            }
        }
    }

    /// Not a test: reports what scrolls sideways on real pages (elements
    /// with overflow, and how far the page itself goes), and tries it.
    /// `cargo test --release -p luma sideways_scrolling_on_sites -- --ignored --nocapture`
    #[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
    #[test]
    #[ignore]
    fn sideways_scrolling_on_sites() {
        use std::time::{Duration, Instant};
        let sites = std::env::var("LUMA_SITES")
            .unwrap_or_else(|_| "https://www.apple.com/ca/iphone/".to_owned());
        for u in sites.split_whitespace() {
            let url = Url::parse(u).unwrap();
            let loaded = crate::navigate::load(&url, false);
            let viewport = Viewport {
                width: 1280.0,
                height: 800.0,
            };
            let fonts =
                Arc::new(FontContext::with_system_fonts().with_web_fonts(&loaded.web_fonts));
            let mut p = Page::scripted(
                loaded.url,
                loaded.doc,
                loaded.sheets,
                loaded.images,
                fonts,
                viewport,
                luma_style::ColorScheme::Light,
                &loaded.scripts,
                false,
            );
            for _ in 0..60 {
                std::thread::sleep(Duration::from_millis(16));
                p.tick();
            }
            eprintln!(
                "{u}: page scrolls {} x {}",
                p.max_scroll_x(),
                p.max_scroll_y()
            );
            let scrollers: Vec<(NodeId, luma_layout::Rect, (f32, f32))> = p
                .doc
                .descendants(p.doc.root())
                .filter_map(|n| {
                    let id = p.scroller(n)?;
                    let range = p.tree.scroll_range(id);
                    let by_user = matches!(
                        p.tree[id].style.overflow_x,
                        luma_style::Overflow::Auto | luma_style::Overflow::Scroll
                    );
                    (by_user && range.0 > 1.0).then(|| (n, p.tree[id].border_rect(), range))
                })
                .collect();
            eprintln!("{u}: {} elements scroll sideways", scrollers.len());
            for (n, rect, range) in scrollers.iter().take(6) {
                let class = p
                    .doc
                    .element(*n)
                    .and_then(|e| e.attr("class"))
                    .unwrap_or("");
                let class: String = class.chars().take(40).collect();
                p.scroll_to(0.0, (rect.y - 100.0).max(0.0));
                let (_, sy) = p.scroll_position();
                let at = (rect.x + rect.width / 2.0, rect.y - sy + rect.height / 2.0);
                let moved = p.scroll_at(at.0, at.1, Scroll::Pixels(100.0, 0.0));
                p.tick();
                let _ = p.paint(2560, 1600, 2.0);
                // Steady state: small scrolls a display refresh apart, away
                // from the ends.
                let (restyles, patches) = (p.restyles, p.inline_patches);
                let (mut scrolling, mut painting) = (Duration::ZERO, Duration::ZERO);
                for i in 0..10 {
                    std::thread::sleep(Duration::from_millis(16));
                    let step = if i % 2 == 0 { 20.0 } else { -20.0 };
                    let f = Instant::now();
                    p.scroll_at(at.0, at.1, Scroll::Pixels(step, 0.0));
                    p.tick();
                    scrolling += f.elapsed();
                    let f = Instant::now();
                    let _ = p.paint(2560, 1600, 2.0);
                    painting += f.elapsed();
                }
                eprintln!(
                    "{u}:   .{class} {}x{} can go {:.0} right: moved {moved}; a frame takes \
                     {:?} scrolling + {:?} painting at 2x ({} restyles, {} patches in 10)",
                    rect.width,
                    rect.height,
                    range.0,
                    scrolling / 10,
                    painting / 10,
                    p.restyles - restyles,
                    p.inline_patches - patches
                );
            }
        }
    }

    /// Not a test: loads a real page, clicks what `LUMA_CLICK` selects
    /// (after scrolling it into view), runs a second of frames, and writes
    /// the viewport to `LUMA_PNG` (a path) with a report of `LUMA_REPORT`
    /// (a selector) on stderr. For checking interactive components:
    /// `LUMA_SITES=url LUMA_CLICK='#b' LUMA_REPORT='li' LUMA_PNG=/tmp/x.png
    /// cargo test --release -p luma click_on_site -- --ignored --nocapture`
    #[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
    #[test]
    #[ignore]
    fn click_on_site() {
        use std::time::Duration;
        let env = |k: &str| std::env::var(k).ok();
        let (Some(site), Some(click)) = (env("LUMA_SITES"), env("LUMA_CLICK")) else {
            eprintln!("set LUMA_SITES and LUMA_CLICK");
            return;
        };
        let url = Url::parse(site.split_whitespace().next().unwrap()).unwrap();
        // As in the window.
        luma_loader::cache::enable();
        let mut loaded = crate::navigate::load(&url, false);
        // A script to run before the page's own (to hook what they use).
        if let (Some(source), Some(first)) =
            (env("LUMA_PRELOAD"), loaded.scripts.scripts.first().cloned())
        {
            loaded.scripts.scripts.insert(
                0,
                crate::scripts::Script {
                    source: Some(source),
                    name: "LUMA_PRELOAD".to_owned(),
                    kind: crate::scripts::Kind::Classic,
                    ..first
                },
            );
        }
        let viewport = Viewport {
            width: 1338.0,
            height: 900.0,
        };
        let fonts = Arc::new(FontContext::with_system_fonts().with_web_fonts(&loaded.web_fonts));
        let mut p = Page::scripted(
            loaded.url,
            loaded.doc,
            loaded.sheets,
            loaded.images,
            fonts,
            viewport,
            luma_style::ColorScheme::Light,
            &loaded.scripts,
            true,
        )
        .with_backgrounds(loaded.backgrounds);
        let frames = |p: &mut Page, n: usize| {
            for _ in 0..n {
                std::thread::sleep(Duration::from_millis(16));
                p.tick();
            }
        };
        frames(&mut p, 60);
        let find = |p: &Page, selector: &str| -> Vec<NodeId> {
            let selectors = luma_css::parse_selector_list(selector).unwrap();
            p.doc
                .descendants(p.doc.root())
                .filter(|&n| {
                    p.doc.get(n).is_element()
                        && selectors
                            .iter()
                            .any(|s| luma_style::matches_selector(&p.doc, n, s))
                })
                .collect()
        };
        let report = |p: &Page, label: &str| {
            let Some(selector) = env("LUMA_REPORT") else {
                return;
            };
            eprintln!("--- {label}");
            for n in find(p, &selector) {
                let e = p.doc.element(n).unwrap();
                let rect = p
                    .tree
                    .boxes_for(n)
                    .first()
                    .map(|&b| p.tree[b].border_rect());
                let shown = p.styles.get(n).map(|s| {
                    format!(
                        "opacity {} {:?} {:?} bg {:?} {:?} z {:?} transform {} clip {:?}/{:?}",
                        s.opacity,
                        s.display,
                        s.visibility,
                        s.background_color,
                        s.position,
                        s.z_index,
                        s.has_transform(),
                        s.overflow_x,
                        s.clip_path
                    )
                });
                eprintln!(
                    "<{} class='{}' style='{}'{}> {:?} {:?}",
                    e.name,
                    e.attr("class").unwrap_or(""),
                    e.attr("style").unwrap_or(""),
                    e.attr("points")
                        .map_or_else(String::new, |v| format!(" points='{v}'")),
                    rect.map(|r| (r.x.round(), r.y.round(), r.width.round(), r.height.round())),
                    shown
                );
            }
        };
        let target = *find(&p, &click)
            .first()
            .expect("nothing matches LUMA_CLICK");
        let rect = p.tree[p.tree.boxes_for(target)[0]].border_rect();
        // Scroll it to the middle of the viewport in steps, as a reader
        // would, so scroll-driven entrance animations run.
        let goal = (rect.y - 450.0).max(0.0);
        for step in 1..=10 {
            p.scroll_to(0.0, goal * step as f32 / 10.0);
            frames(&mut p, 3);
        }
        frames(&mut p, 120);
        report(&p, "before the click");
        if let (Some(source), Some(script)) = (env("LUMA_EVAL"), p.script.as_mut()) {
            script.run_script(&mut p.doc, &source, "LUMA_EVAL");
            for m in script.take_messages() {
                eprintln!("eval: {}", m.text);
            }
        }
        // Where it is drawn: its box's centre, through any transforms.
        let box_id = p.tree.boxes_for(target)[0];
        let rect = p.tree[box_id].border_rect();
        let centre = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        let painted = p.order.iter().find(|o| o.id == box_id);
        let (cx, cy) = painted
            .and_then(|o| o.to_local)
            .and_then(|m| m.invert())
            .map_or(centre, |m| m.apply(centre));
        let fixed = painted.is_some_and(|o| o.fixed);
        let (sx, sy) = if fixed {
            (0.0, 0.0)
        } else {
            p.scroll_position()
        };
        let (x, y) = (cx - sx, cy - sy);
        let hit = p.element_at(x, y);
        eprintln!(
            "hit test at the click: {:?}",
            hit.and_then(|h| p.doc.element(h)).map(|e| format!(
                "<{} class='{}'>",
                e.name,
                e.attr("class").unwrap_or("")
            ))
        );
        let (changed, allowed) = p.click_event(x, y);
        if allowed {
            p.activate(x, y);
        }
        eprintln!("clicked at ({x}, {y}): changed {changed}, default allowed {allowed}");
        frames(&mut p, 60);
        let started = std::time::Instant::now();
        while p.reloading.is_some() && started.elapsed() < Duration::from_secs(20) {
            frames(&mut p, 1);
        }
        eprintln!("resources reloaded after {:?} more", started.elapsed());
        report(&p, "a second after");
        if let Some(source) = env("LUMA_EVAL_AFTER") {
            for wait in [0, 60, 120] {
                frames(&mut p, wait);
                if let Some(script) = p.script.as_mut() {
                    script.run_script(&mut p.doc, &source, "LUMA_EVAL_AFTER");
                    for m in script.take_messages() {
                        eprintln!("after +{wait} frames: {}", m.text);
                    }
                }
            }
        }
        if let Some(path) = env("LUMA_PNG") {
            p.paint(1338, 900, 1.0)
                .write_png(std::path::Path::new(&path))
                .unwrap();
        }
    }

    /// Not a test: times scroll frames and hover restyles on real pages.
    /// `cargo test --release -p luma scroll_frame_costs -- --ignored --nocapture`,
    /// with `LUMA_SITES="url url ..."` to measure other pages and
    /// `LUMA_RESTYLES=n` to restyle `n` more times (for profiling).
    #[test]
    #[ignore]
    fn scroll_frame_costs() {
        use std::time::Instant;
        let sites = std::env::var("LUMA_SITES").unwrap_or_else(|_| {
            "https://www.apple.com/ca/ https://github.com/rtseitin/luma".to_owned()
        });
        for u in sites.split_whitespace() {
            let url = Url::parse(u).unwrap();
            let loaded = crate::navigate::load(&url, false);
            let viewport = Viewport {
                width: 1280.0,
                height: 800.0,
            };
            let mut p = Page::new(
                loaded.url,
                loaded.doc,
                loaded.sheets,
                loaded.images,
                Arc::new(FontContext::with_system_fonts()),
                viewport,
            )
            .with_backgrounds(loaded.backgrounds);
            eprintln!("{u}: scrolls {} x {}", p.max_scroll_x(), p.max_scroll_y());
            if p.is_animating() {
                let _ = p.paint(2560, 1600, 2.0);
                let frames = 60u32;
                let mut busy = std::time::Duration::ZERO;
                let mut ticking = std::time::Duration::ZERO;
                let mut worst = std::time::Duration::ZERO;
                for _ in 0..frames {
                    std::thread::sleep(std::time::Duration::from_millis(16));
                    let f = Instant::now();
                    p.tick();
                    ticking += f.elapsed();
                    let _ = p.paint(2560, 1600, 2.0);
                    busy += f.elapsed();
                    worst = worst.max(f.elapsed());
                }
                eprintln!(
                    "{u}: animation frame at 2x: {:?} on average ({:?} ticking), {worst:?} at worst \
                     (fast path: {})",
                    busy / frames,
                    ticking / frames,
                    p.styles.has_animated_elements()
                );
            } else {
                eprintln!("{u}: no running animations");
            }
            let frames = 60;
            for (name, dx, dy) in [
                ("vertical", 0.0, 40.0),
                ("horizontal", 40.0, 0.0),
                ("diagonal", 3.0, 40.0),
            ] {
                let _ = p.paint(2560, 1600, 2.0);
                let t = Instant::now();
                for i in 0..frames {
                    let sign = if i % 20 < 10 { 1.0 } else { -1.0 };
                    p.scroll(Scroll::Pixels(dx * sign, dy * sign));
                    let _ = p.paint(2560, 1600, 2.0);
                }
                eprintln!("{u}: {name} scroll frame at 2x: {:?}", t.elapsed() / frames);
            }
            let t = Instant::now();
            let _ = luma_paint::paint_scaled(&p.list, &p.fonts, 2560, 1600, (0.0, p.scroll_y), 2.0);
            eprintln!("{u}: full repaint at 2x: {:?}", t.elapsed());
            let t = Instant::now();
            let mut restyles = 0;
            for i in 0..20 {
                if p.set_hover(Some((640.0, 20.0 * i as f32))) {
                    restyles += 1;
                }
            }
            eprintln!(
                "{u}: 20 hover moves: {:?} ({restyles} restyles)",
                t.elapsed()
            );
            // Where a restyle's time goes.
            let env = luma_style::MediaEnvironment {
                state: p.state,
                color_scheme: p.color_scheme,
                ..luma_style::MediaEnvironment::new(p.viewport)
            };
            for _ in 0..std::env::var("LUMA_RESTYLES")
                .ok()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0)
            {
                let _ = luma_style::style_document_with(
                    &p.doc,
                    &p.sheets,
                    &env,
                    &mut p.timeline.clone(),
                    &p.containers,
                );
            }
            let t = Instant::now();
            let styles = luma_style::style_document_with(
                &p.doc,
                &p.sheets,
                &env,
                &mut p.timeline.clone(),
                &p.containers,
            );
            let style_time = t.elapsed();
            let t = Instant::now();
            let tree =
                luma_layout::layout_with_images(&p.doc, &styles, &p.fonts, &p.images, p.viewport);
            let layout_time = t.elapsed();
            let t = Instant::now();
            let _ = luma_paint::build_display_list(&tree, &p.fonts);
            let list_time = t.elapsed();
            let t = Instant::now();
            let _ = luma_paint::paint_order(&tree, &p.fonts);
            eprintln!(
                "{u}: restyle: style {style_time:?}, layout {layout_time:?}, \
                 display list {list_time:?}, paint order {:?} ({} elements, containers: {})",
                t.elapsed(),
                p.doc.descendants(p.doc.root()).count(),
                styles.has_containers()
            );
        }
    }
}
