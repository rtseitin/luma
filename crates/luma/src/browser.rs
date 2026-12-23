//! The browser: one page, its history, and the toolbar above it, driven by
//! input events.
//!
//! Nothing here knows about the windowing system, so the behaviour can be
//! tested directly. The window turns its events into calls on [`Browser`]
//! and acts on the returned [`Outcome`]s: redrawing, starting a load on a
//! worker thread, or quitting. A finished load comes back through
//! [`Browser::finish_load`], tagged with the generation of the request that
//! started it, so stale and cancelled loads are ignored.
//!
//! Navigation commits when the new page has loaded, not when it starts:
//! until then the old page stays visible and scrollable, and Stop returns
//! to it. Going back and forward reloads the page (there is no page cache)
//! and restores its scroll position. Moving between fragments of the same
//! document only scrolls.

use std::sync::Arc;

use luma_loader::Url;
use luma_paint::Canvas;
use luma_style::Viewport;
use luma_text::FontContext;

use crate::chrome::{Button, Hit, TOOLBAR_HEIGHT, Toolbar};
use crate::navigate::{History, Loaded, display_address, parse_address};
use crate::page::{Page, Scroll};

/// A keyboard input, independent of the windowing system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A key that produces text (`"a"`, `"L"`, `"/"`).
    Char(String),
    /// Space.
    Space,
    /// Enter or Return.
    Enter,
    /// Escape.
    Escape,
    /// Tab.
    Tab,
    /// Backspace.
    Backspace,
    /// Forward delete.
    Delete,
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Home.
    Home,
    /// End.
    End,
    /// Page Up.
    PageUp,
    /// Page Down.
    PageDown,
    /// F5 (reload).
    F5,
    /// F6 (focus the address bar).
    F6,
}

/// Modifier keys held during an input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    /// Shift.
    pub shift: bool,
    /// The platform's command key: Cmd on macOS, Ctrl elsewhere.
    pub cmd: bool,
    /// Alt (Option on macOS).
    pub alt: bool,
}

/// A request to load `url` on a worker thread and pass the result to
/// [`Browser::finish_load`] with `generation`.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadRequest {
    /// What to load.
    pub url: Url,
    /// For a form's `POST`: the content type and body.
    pub body: Option<(String, Vec<u8>)>,
    /// The page the navigation started from.
    pub referrer: Option<Url>,
    /// Identifies the navigation, so stale results are ignored.
    pub generation: u64,
}

/// What the window should do after an event.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    /// Repaint.
    pub redraw: bool,
    /// Start loading a page.
    pub load: Option<LoadRequest>,
    /// Close the window.
    pub quit: bool,
    /// Put this text on the system clipboard.
    pub copy: Option<String>,
    /// Read the system clipboard and pass its text to [`Browser::paste`].
    pub paste: bool,
}

impl Outcome {
    fn redraw() -> Self {
        Self {
            redraw: true,
            ..Self::default()
        }
    }

    fn redraw_if(changed: bool) -> Self {
        Self {
            redraw: changed,
            ..Self::default()
        }
    }
}

/// Which mouse pointer to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pointer {
    /// The arrow.
    Default,
    /// A hand, over links.
    Link,
    /// An I-beam, over the address field and text.
    Text,
    /// `cursor: move`
    Move,
    /// `cursor: not-allowed`
    NotAllowed,
    /// `cursor: wait`
    Wait,
    /// `cursor: help`
    Help,
    /// `cursor: crosshair`
    Crosshair,
    /// `cursor: grab`
    Grab,
}

/// How a pending load will change the history when it commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A new page: pushed after the current entry.
    New,
    /// Back or forward to the entry at this index.
    Traverse(usize),
    /// The current entry again.
    Reload,
}

struct Pending {
    generation: u64,
    kind: Kind,
    url: Url,
}

/// A page, its history, and the toolbar.
pub struct Browser {
    page: Page,
    history: History,
    toolbar: Toolbar,
    fonts: Arc<FontContext>,
    /// The window's size in CSS pixels, toolbar included.
    window: Viewport,
    pending: Option<Pending>,
    generation: u64,
    /// The system's light or dark appearance, which pages follow.
    color_scheme: luma_style::ColorScheme,
    /// Whether pages' console output is printed.
    verbose: bool,
}

impl Browser {
    /// A browser showing `page` in a window of `window` CSS pixels. On the
    /// start page the address bar starts focused, ready for typing.
    pub fn new(mut page: Page, fonts: Arc<FontContext>, window: Viewport) -> Self {
        page.set_viewport(page_viewport(window));
        let history = History::new(page.url().clone());
        let mut toolbar = Toolbar::new(fonts.clone(), page.url());
        if display_address(page.url()).is_empty() {
            toolbar.field.focus();
        }
        Self {
            page,
            history,
            toolbar,
            fonts,
            window,
            pending: None,
            generation: 0,
            color_scheme: luma_style::ColorScheme::Light,
            verbose: false,
        }
    }

    /// Print what pages' scripts log to the console on stderr
    /// (`--verbose`).
    pub fn verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }

    /// The page being shown.
    #[cfg(test)]
    pub fn page(&self) -> &Page {
        &self.page
    }

    /// Whether a page is loading.
    #[cfg(test)]
    pub fn is_loading(&self) -> bool {
        self.pending.is_some()
    }

    /// The window title: the page's `<title>`, or its URL.
    pub fn title(&self) -> String {
        let name = self
            .page
            .title()
            .unwrap_or_else(|| self.page.url().to_string());
        format!("{name} - Luma")
    }

    /// What a page loaded now would be shown in.
    pub fn environment(&self) -> luma_style::MediaEnvironment {
        luma_style::MediaEnvironment {
            color_scheme: self.color_scheme,
            ..luma_style::MediaEnvironment::new(page_viewport(self.window))
        }
    }

    /// The window was resized to `window` CSS pixels.
    pub fn set_window_size(&mut self, window: Viewport) {
        self.window = window;
        self.page.set_viewport(page_viewport(window));
    }

    /// Scroll the page: pixel deltas (trackpads) directly, lines, pages
    /// and the ends (keys, wheel notches) smoothly over a few frames.
    /// Returns whether to redraw.
    pub fn scroll(&mut self, by: Scroll) -> bool {
        match by {
            Scroll::Pixels(..) => self.page.scroll(by),
            _ => self.page.scroll_smoothly(by),
        }
    }

    /// Scroll with the pointer at `at` (window coordinates, if it is over
    /// the window): the scrollable element under it, or else the page.
    pub fn scroll_at(&mut self, at: Option<(f32, f32)>, by: Scroll) -> bool {
        match at {
            Some((x, y)) if y >= TOOLBAR_HEIGHT => self.page.scroll_at(x, y - TOOLBAR_HEIGHT, by),
            _ => self.scroll(by),
        }
    }

    /// Go to `url`. Within the same document, only scroll to the fragment.
    pub fn navigate(&mut self, url: Url) -> Outcome {
        if let Some(fragment) = url.fragment()
            && same_document(&url, self.page.url())
        {
            self.cancel_pending();
            self.history.save_scroll(self.page.scroll_position());
            self.history.push(url.clone());
            self.page.scroll_to_fragment(fragment);
            self.show_address(&url);
            return Outcome::redraw();
        }
        self.start(url, Kind::New)
    }

    /// Go back one page, if there is one.
    pub fn back(&mut self) -> Outcome {
        match self.history.index().checked_sub(1) {
            Some(i) => self.traverse(i),
            None => Outcome::default(),
        }
    }

    /// Go forward one page, if there is one.
    pub fn forward(&mut self) -> Outcome {
        if self.history.can_go_forward() {
            self.traverse(self.history.index() + 1)
        } else {
            Outcome::default()
        }
    }

    /// Load the current page again.
    pub fn reload(&mut self) -> Outcome {
        let url = self.history.current().url.clone();
        self.start(url, Kind::Reload)
    }

    /// Abandon the page that is loading, if any.
    pub fn stop(&mut self) -> Outcome {
        if self.pending.is_none() {
            return Outcome::default();
        }
        self.cancel_pending();
        let url = self.page.url().clone();
        self.show_address(&url);
        Outcome::redraw()
    }

    /// A load started by `generation` finished. Results of loads that were
    /// stopped or superseded are dropped.
    pub fn finish_load(&mut self, generation: u64, loaded: Loaded) -> Outcome {
        let Some(pending) = self.pending.take_if(|p| p.generation == generation) else {
            return Outcome::default();
        };
        let old_scroll = self.page.scroll_position();
        self.history.save_scroll(old_scroll);
        // A page with web fonts gets its own copy of the font context.
        let fonts = if loaded.web_fonts.is_empty() {
            self.fonts.clone()
        } else {
            Arc::new(self.fonts.with_web_fonts(&loaded.web_fonts))
        };
        // The old page's scripts end before the new page's start.
        self.page.stop_scripts();
        self.page = Page::scripted(
            loaded.url,
            loaded.doc,
            loaded.sheets,
            loaded.images,
            fonts,
            page_viewport(self.window),
            self.color_scheme,
            &loaded.scripts,
            self.verbose,
        )
        .with_backgrounds(loaded.backgrounds);
        let url = self.page.url().clone();
        match pending.kind {
            Kind::New => {
                self.history.push(url.clone());
                if let Some(fragment) = url.fragment() {
                    self.page.scroll_to_fragment(fragment);
                }
            }
            Kind::Traverse(index) => {
                self.history.go_to(index, url.clone());
                let (x, y) = self.history.current().scroll;
                self.page.scroll_to(x, y);
            }
            Kind::Reload => {
                self.history.replace_url(url.clone());
                self.page.scroll_to(old_scroll.0, old_scroll.1);
            }
        }
        self.toolbar.loading = false;
        if !self.toolbar.field.is_focused() {
            self.toolbar.field.set_text(display_address(&url));
        }
        self.sync_buttons();
        Outcome::redraw()
    }

    /// A primary-button click at `(x, y)` CSS pixels in the window.
    pub fn click(&mut self, x: f32, y: f32) -> Outcome {
        if y < TOOLBAR_HEIGHT {
            return match self.toolbar.hit_test(self.window.width, x, y) {
                Some(Hit::Button(Button::Back)) => self.back(),
                Some(Hit::Button(Button::Forward)) => self.forward(),
                Some(Hit::Button(Button::Reload)) => self.reload(),
                Some(Hit::Button(Button::Stop)) => self.stop(),
                Some(Hit::Field(pos)) => {
                    if self.toolbar.field.is_focused() {
                        self.toolbar.field.set_caret(pos);
                    } else {
                        self.toolbar.field.focus();
                    }
                    Outcome::redraw()
                }
                None => Outcome::default(),
            };
        }
        let mut out = Outcome::redraw_if(self.toolbar.field.is_focused());
        self.blur_address();
        out.redraw |= self.page.press(x, y - TOOLBAR_HEIGHT);
        // Scripts see the click first, and can prevent what it would do.
        let (changed, allowed) = self.page.click_event(x, y - TOOLBAR_HEIGHT);
        out.redraw |= changed;
        if allowed {
            let (changed, submit) = self.page.activate(x, y - TOOLBAR_HEIGHT);
            out.redraw |= changed;
            if let Some(request) = submit {
                out = self.start_request(request, Kind::New);
                out.redraw = true;
            } else if let Some(url) = self.page.link_at(x, y - TOOLBAR_HEIGHT) {
                out = self.navigate(url);
                out.redraw = true;
            }
        }
        self.script_navigation(out)
    }

    /// The pointer moved to `(x, y)` CSS pixels in the window. Returns the
    /// pointer to show and whether the toolbar needs repainting (a button
    /// highlight changed).
    pub fn pointer_moved(&mut self, x: f32, y: f32) -> (Pointer, bool) {
        let (pointer, hover) = if y < TOOLBAR_HEIGHT {
            match self.toolbar.hit_test(self.window.width, x, y) {
                Some(Hit::Button(b)) => (Pointer::Default, Some(b)),
                Some(Hit::Field(_)) => (Pointer::Text, None),
                None => (Pointer::Default, None),
            }
        } else {
            use luma_style::Cursor as C;
            let pointer = match self.page.cursor_at(x, y - TOOLBAR_HEIGHT) {
                C::Pointer => Pointer::Link,
                C::Text => Pointer::Text,
                C::Move => Pointer::Move,
                C::NotAllowed => Pointer::NotAllowed,
                C::Wait => Pointer::Wait,
                C::Help => Pointer::Help,
                C::Crosshair => Pointer::Crosshair,
                C::Grab => Pointer::Grab,
                C::Auto | C::Default | C::None => Pointer::Default,
            };
            (pointer, None)
        };
        let in_page = (y >= TOOLBAR_HEIGHT).then_some((x, y - TOOLBAR_HEIGHT));
        let restyled = self.page.set_hover(in_page);
        let changed = self.toolbar.hover != hover || restyled;
        self.toolbar.hover = hover;
        (pointer, changed)
    }

    /// The pointer left the window.
    pub fn pointer_left(&mut self) -> bool {
        let restyled = self.page.set_hover(None);
        self.toolbar.hover.take().is_some() || restyled
    }

    /// Follow the system's light or dark appearance. Returns whether to
    /// redraw.
    pub fn set_color_scheme(&mut self, scheme: luma_style::ColorScheme) -> bool {
        self.color_scheme = scheme;
        self.page.set_color_scheme(scheme)
    }

    /// The primary button was released. Returns whether to redraw.
    pub fn release(&mut self) -> bool {
        self.page.release()
    }

    /// Whether the page's animations or transitions want more frames.
    pub fn is_animating(&self) -> bool {
        self.page.is_animating()
    }

    /// Run the page's due script timers and advance its animations to
    /// now.
    pub fn tick(&mut self) -> Outcome {
        let out = Outcome::redraw_if(self.page.tick());
        self.script_navigation(out)
    }

    /// `out`, unless a script asked to go somewhere and nothing else is
    /// loading already: then, that navigation.
    fn script_navigation(&mut self, mut out: Outcome) -> Outcome {
        // `history.pushState`: the address changes without a load.
        if self.page.take_url_changed() {
            let url = self.page.url().clone();
            self.history.replace_url(url.clone());
            if !self.toolbar.field.is_focused() {
                self.toolbar.field.set_text(display_address(&url));
            }
            out.redraw = true;
        }
        match self.page.take_navigation() {
            Some(url) if out.load.is_none() => {
                let mut out = self.navigate(url);
                out.redraw = true;
                out
            }
            _ => out,
        }
    }

    /// A key press.
    pub fn key(&mut self, input: &Input, mods: Mods) -> Outcome {
        let letter = |c: &str| matches!(input, Input::Char(s) if s.eq_ignore_ascii_case(c));
        if (mods.cmd && letter("l")) || *input == Input::F6 {
            self.toolbar.field.focus();
            return Outcome::redraw();
        }
        if (mods.cmd && letter("[")) || (mods.alt && *input == Input::Left) {
            return self.back();
        }
        if (mods.cmd && letter("]")) || (mods.alt && *input == Input::Right) {
            return self.forward();
        }
        if (mods.cmd && letter("r")) || *input == Input::F5 {
            return self.reload();
        }
        if mods.cmd && (letter("q") || letter("w")) {
            return Outcome {
                quit: true,
                ..Outcome::default()
            };
        }
        if self.toolbar.field.is_focused() {
            return self.address_key(input, mods);
        }
        // A focused form control gets the keys first.
        if !mods.cmd && !mods.alt {
            let (handled, submit) = self.page.key(input, mods.shift);
            if let Some(request) = submit {
                return self.start_request(request, Kind::New);
            }
            if handled {
                return self.script_navigation(Outcome::redraw());
            }
        } else if mods.cmd && letter("v") && self.page.has_text_focus() {
            return Outcome {
                paste: true,
                ..Outcome::default()
            };
        }
        let by = match input {
            Input::Escape if self.pending.is_some() => return self.stop(),
            Input::Escape => {
                return Outcome {
                    quit: true,
                    ..Outcome::default()
                };
            }
            Input::Down => Scroll::Lines(0.0, 1.0),
            Input::Up => Scroll::Lines(0.0, -1.0),
            Input::Right => Scroll::Lines(1.0, 0.0),
            Input::Left => Scroll::Lines(-1.0, 0.0),
            Input::PageDown => Scroll::Pages(1.0),
            Input::PageUp => Scroll::Pages(-1.0),
            Input::Space if mods.shift => Scroll::Pages(-1.0),
            Input::Space => Scroll::Pages(1.0),
            Input::Home => Scroll::Top,
            Input::End => Scroll::Bottom,
            _ => return Outcome::default(),
        };
        Outcome::redraw_if(self.scroll(by))
    }

    fn address_key(&mut self, input: &Input, mods: Mods) -> Outcome {
        let field = &mut self.toolbar.field;
        let extend = mods.shift;
        match input {
            Input::Enter => {
                let Some(url) = parse_address(field.text()) else {
                    return Outcome::default();
                };
                field.blur();
                return self.navigate(url);
            }
            Input::Escape | Input::Tab => {
                self.blur_address();
            }
            // Cmd+Left/Right are Home/End on macOS keyboards.
            Input::Left if mods.cmd => field.home(extend),
            Input::Right if mods.cmd => field.end(extend),
            Input::Left => field.left(extend),
            Input::Right => field.right(extend),
            Input::Home | Input::Up => field.home(extend),
            Input::End | Input::Down => field.end(extend),
            Input::Backspace => field.backspace(),
            Input::Delete => field.delete(),
            Input::Char(c) if mods.cmd && c.eq_ignore_ascii_case("a") => field.select_all(),
            Input::Char(c) if mods.cmd && c.eq_ignore_ascii_case("z") => {
                let changed = if mods.shift {
                    field.redo()
                } else {
                    field.undo()
                };
                return Outcome::redraw_if(changed);
            }
            // Ctrl+Y is redo on Windows and Linux; Cmd+Y means something
            // else on macOS.
            Input::Char(c)
                if mods.cmd && c.eq_ignore_ascii_case("y") && !cfg!(target_os = "macos") =>
            {
                return Outcome::redraw_if(field.redo());
            }
            Input::Char(c)
                if mods.cmd && (c.eq_ignore_ascii_case("c") || c.eq_ignore_ascii_case("x")) =>
            {
                let cut = c.eq_ignore_ascii_case("x");
                let text = if cut {
                    field.cut()
                } else {
                    field.selected_text().to_owned()
                };
                if text.is_empty() {
                    return Outcome::default();
                }
                return Outcome {
                    redraw: cut,
                    copy: Some(text),
                    ..Outcome::default()
                };
            }
            Input::Char(c) if mods.cmd && c.eq_ignore_ascii_case("v") => {
                return Outcome {
                    paste: true,
                    ..Outcome::default()
                };
            }
            Input::Char(_) if mods.cmd => return Outcome::default(),
            Input::Char(c) => field.insert(c),
            Input::Space => field.insert(" "),
            _ => return Outcome::default(),
        }
        Outcome::redraw()
    }

    /// Text from the clipboard, after a [`Outcome::paste`] request: typed
    /// into the address bar if it still has focus. Line breaks are dropped,
    /// so a URL copied across lines pastes whole.
    pub fn paste(&mut self, text: &str) -> Outcome {
        if !self.toolbar.field.is_focused() {
            return Outcome::redraw_if(self.page.insert_text(text));
        }
        let joined: String = text.lines().map(str::trim).collect();
        self.toolbar.field.paste(&joined);
        Outcome::redraw()
    }

    /// Paint the whole window: the toolbar above the page. `width` and
    /// `height` are in device pixels.
    pub fn paint(&mut self, width: u32, height: u32, scale: f32) -> Canvas {
        let mut frame = Canvas {
            width,
            height,
            pixels: vec![255; width as usize * height as usize * 4],
        };
        let bar = self.toolbar.paint(width, scale);
        let bar_rows = bar.height.min(height);
        copy_rows(&mut frame, &bar, 0, bar_rows);
        let page_rows = height - bar_rows;
        if page_rows > 0 {
            let page = self.page.paint(width, page_rows, scale);
            copy_rows(&mut frame, &page, bar_rows, page_rows);
        }
        frame
    }

    fn start(&mut self, url: Url, kind: Kind) -> Outcome {
        self.start_request(luma_loader::Request::get(url), kind)
    }

    fn start_request(&mut self, request: luma_loader::Request, kind: Kind) -> Outcome {
        let luma_loader::Request {
            url,
            body,
            referrer,
        } = request;
        // A new page starts with fresh copies of its resources.
        luma_loader::cache::clear();
        self.generation += 1;
        self.pending = Some(Pending {
            generation: self.generation,
            kind,
            url: url.clone(),
        });
        self.toolbar.loading = true;
        self.toolbar.field.blur();
        self.toolbar.field.set_text(url.as_str());
        Outcome {
            redraw: true,
            load: Some(LoadRequest {
                url,
                body,
                referrer,
                generation: self.generation,
            }),
            ..Outcome::default()
        }
    }

    fn traverse(&mut self, index: usize) -> Outcome {
        let Some(entry) = self.history.get(index).cloned() else {
            return Outcome::default();
        };
        if !same_document(&entry.url, self.page.url()) {
            return self.start(entry.url, Kind::Traverse(index));
        }
        self.cancel_pending();
        self.history.save_scroll(self.page.scroll_position());
        self.history.go_to(index, entry.url.clone());
        self.page.scroll_to(entry.scroll.0, entry.scroll.1);
        self.show_address(&entry.url);
        Outcome::redraw()
    }

    fn cancel_pending(&mut self) {
        // Bumping the generation makes the abandoned load's result stale.
        self.generation += 1;
        self.pending = None;
        self.toolbar.loading = false;
    }

    /// Show `url` in an unfocused address bar and update the buttons.
    fn show_address(&mut self, url: &Url) {
        self.toolbar.field.blur();
        self.toolbar.field.set_text(display_address(url));
        self.sync_buttons();
    }

    /// Leave the address bar, discarding unsubmitted edits: it shows the
    /// address being loaded, or else the current page's.
    fn blur_address(&mut self) {
        if self.toolbar.field.is_focused() {
            let url = match &self.pending {
                Some(p) => p.url.clone(),
                None => self.history.current().url.clone(),
            };
            self.toolbar.field.blur();
            self.toolbar.field.set_text(display_address(&url));
        }
    }

    fn sync_buttons(&mut self) {
        self.toolbar.can_go_back = self.history.can_go_back();
        self.toolbar.can_go_forward = self.history.can_go_forward();
    }
}

/// Copy up to `rows` rows of `src` into `dst` starting at row `top`.
/// Canvases are clamped to a maximum size, so `src` may be narrower or
/// shorter than asked for; what's missing stays white.
fn copy_rows(dst: &mut Canvas, src: &Canvas, top: u32, rows: u32) {
    let w = src.width.min(dst.width) as usize * 4;
    for y in 0..rows.min(src.height) {
        let s = (y * src.width) as usize * 4;
        let d = ((top + y) * dst.width) as usize * 4;
        dst.pixels[d..d + w].copy_from_slice(&src.pixels[s..s + w]);
    }
}

/// The page's viewport in a window of `window` CSS pixels.
fn page_viewport(window: Viewport) -> Viewport {
    Viewport {
        width: window.width,
        height: (window.height - TOOLBAR_HEIGHT).max(0.0),
    }
}

/// Whether two URLs differ at most in their fragments.
fn same_document(a: &Url, b: &Url) -> bool {
    let strip = |u: &Url| {
        let mut u = u.clone();
        u.set_fragment(None);
        u
    };
    strip(a) == strip(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_layout::ImageMap;

    const WINDOW: Viewport = Viewport {
        width: 600.0,
        height: 340.0,
    };

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    /// A page at `address` with `body` as its markup.
    fn loaded(address: &str, body: &str) -> Loaded {
        let doc = luma_html::parse(&format!("<body style='margin:0; line-height:20px'>{body}"));
        let scripts = crate::scripts::collect(&doc, &url(address)).0;
        Loaded {
            url: url(address),
            doc,
            sheets: Vec::new(),
            images: ImageMap::new(),
            backgrounds: crate::images::Backgrounds::new(),
            web_fonts: Vec::new(),
            scripts,
            failed: false,
        }
    }

    fn browser() -> Browser {
        let fonts = Arc::new(FontContext::new());
        let first = loaded(
            "https://a.test/",
            "<a id=l href='/b' style='display:block; height:20px'>to b</a>\
             <div style='height:1000px'></div><h2 id=end style='margin:0'>end</h2>\
             <div style='height:1000px'></div>",
        );
        let page = Page::new(
            first.url,
            first.doc,
            first.sheets,
            first.images,
            fonts.clone(),
            WINDOW,
        );
        Browser::new(page, fonts, WINDOW)
    }

    /// Run `out`'s load synchronously with a canned page.
    fn complete(b: &mut Browser, out: Outcome, body: &str) -> Outcome {
        let req = out.load.expect("a load was requested");
        b.finish_load(req.generation, loaded(req.url.as_str(), body))
    }

    #[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
    #[test]
    fn scripts_handle_clicks_and_navigate() {
        let mut b = browser();
        let out = b.navigate(url("https://a.test/app"));
        complete(
            &mut b,
            out,
            "<a id=stay href='/b' style='display:block; height:20px'>stay</a>\
             <p id=go style='margin:0; height:20px' onclick=\"location.href = '/c?x=1'\">go</p>\
             <script>
               document.getElementById('stay').addEventListener('click', function (e) {
                 e.preventDefault();
                 document.title = 'clicked';
               });
             </script>",
        );
        // The listener cancels the link and changes the page.
        let out = b.click(10.0, TOOLBAR_HEIGHT + 10.0);
        assert!(out.redraw);
        assert_eq!(out.load, None);
        assert_eq!(b.page().title().as_deref(), Some("clicked"));
        // An `onclick` attribute sends the browser somewhere else.
        let out = b.click(10.0, TOOLBAR_HEIGHT + 30.0);
        assert_eq!(
            out.load.as_ref().map(|r| r.url.as_str()),
            Some("https://a.test/c?x=1")
        );
        // One scripted page replaces another, and its scripts run.
        complete(
            &mut b,
            out,
            "<script>document.title = 'second ' + location.pathname;</script>",
        );
        assert_eq!(b.page().title().as_deref(), Some("second /c"));
    }

    #[test]
    fn clicking_a_link_loads_it_and_back_returns() {
        let mut b = browser();
        b.scroll(Scroll::Pixels(0.0, 0.0));
        let out = b.click(10.0, TOOLBAR_HEIGHT + 10.0);
        assert_eq!(
            out.load.as_ref().map(|r| r.url.as_str()),
            Some("https://a.test/b")
        );
        assert!(b.is_loading());
        assert_eq!(
            b.page().url().as_str(),
            "https://a.test/",
            "not committed yet"
        );
        complete(&mut b, out, "<p>page b</p>");
        assert!(!b.is_loading());
        assert_eq!(b.page().url().as_str(), "https://a.test/b");
        assert_eq!(b.toolbar.field.text(), "https://a.test/b");
        assert!(b.toolbar.can_go_back && !b.toolbar.can_go_forward);

        let out = b.back();
        complete(&mut b, out, "<div style='height:2000px'>a again</div>");
        assert_eq!(b.page().url().as_str(), "https://a.test/");
        assert!(b.toolbar.can_go_forward);
        let out = b.forward();
        complete(&mut b, out, "<p>b again</p>");
        assert_eq!(b.page().url().as_str(), "https://a.test/b");
    }

    #[test]
    fn back_restores_the_scroll_position() {
        let mut b = browser();
        b.scroll(Scroll::Pixels(0.0, 300.0));
        let out = b.navigate(url("https://a.test/c"));
        complete(&mut b, out, "<p>c</p>");
        assert_eq!(b.page().scroll_position(), (0.0, 0.0));
        let out = b.back();
        complete(&mut b, out, "<div style='height:2000px'></div>");
        assert_eq!(b.page().scroll_position(), (0.0, 300.0));
    }

    #[test]
    fn fragments_in_the_same_document_only_scroll() {
        let mut b = browser();
        let out = b.navigate(url("https://a.test/#end"));
        assert_eq!(out.load, None);
        assert_eq!(b.page().scroll_position().1, 1020.0);
        assert!(b.toolbar.can_go_back);
        let out = b.back();
        assert_eq!(out.load, None, "same document");
        assert_eq!(b.page().scroll_position().1, 0.0);
        assert_eq!(b.toolbar.field.text(), "https://a.test/");
    }

    #[test]
    fn stale_and_stopped_loads_are_ignored() {
        let mut b = browser();
        let first = b.navigate(url("https://a.test/1"));
        let second = b.navigate(url("https://a.test/2"));
        assert_eq!(
            complete(&mut b, first, "one"),
            Outcome::default(),
            "superseded"
        );
        assert!(b.is_loading());
        complete(&mut b, second, "two");
        assert_eq!(b.page().url().as_str(), "https://a.test/2");

        let out = b.navigate(url("https://a.test/3"));
        assert!(b.stop().redraw);
        assert!(!b.is_loading());
        assert_eq!(
            b.toolbar.field.text(),
            "https://a.test/2",
            "address restored"
        );
        assert_eq!(complete(&mut b, out, "three"), Outcome::default());
        assert_eq!(b.page().url().as_str(), "https://a.test/2");
    }

    #[test]
    fn reload_keeps_history_and_scroll() {
        let mut b = browser();
        b.scroll(Scroll::Pixels(0.0, 100.0));
        let out = b.key(
            &Input::Char("r".into()),
            Mods {
                cmd: true,
                ..Mods::default()
            },
        );
        complete(&mut b, out, "<div style='height:2000px'></div>");
        assert_eq!(b.page().scroll_position().1, 100.0);
        assert!(!b.toolbar.can_go_back);
    }

    #[test]
    fn typing_an_address_navigates() {
        let mut b = browser();
        let cmd = Mods {
            cmd: true,
            ..Mods::default()
        };
        assert!(b.key(&Input::Char("l".into()), cmd).redraw);
        assert!(b.toolbar.field.is_focused());
        for c in ["e", "x", ".", "c", "o", "m"] {
            b.key(&Input::Char(c.into()), Mods::default());
        }
        // While editing, arrows and Space edit instead of scrolling.
        b.key(&Input::Left, Mods::default());
        b.key(&Input::Right, Mods::default());
        assert_eq!(b.toolbar.field.text(), "ex.com");
        let out = b.key(&Input::Enter, Mods::default());
        assert_eq!(
            out.load.map(|r| r.url.to_string()).as_deref(),
            Some("https://ex.com/")
        );
        assert!(!b.toolbar.field.is_focused());

        // Something that isn't an address does nothing.
        b.key(&Input::F6, Mods::default());
        b.key(&Input::Char("hello".into()), Mods::default());
        b.key(&Input::Space, Mods::default());
        b.key(&Input::Char("there".into()), Mods::default());
        assert_eq!(b.key(&Input::Enter, Mods::default()), Outcome::default());
        // Escape abandons the edit.
        b.key(&Input::Escape, Mods::default());
        assert!(!b.toolbar.field.is_focused());
        assert_eq!(
            b.toolbar.field.text(),
            "https://ex.com/",
            "still loading it"
        );
    }

    #[test]
    fn copy_cut_and_paste_in_the_address_bar() {
        let mut b = browser();
        let cmd = Mods {
            cmd: true,
            ..Mods::default()
        };
        let key = |b: &mut Browser, c: &str| b.key(&Input::Char(c.into()), cmd);
        assert_eq!(
            key(&mut b, "v"),
            Outcome::default(),
            "the page has no focus target"
        );
        assert_eq!(b.paste("ignored"), Outcome::default());

        key(&mut b, "l");
        let out = key(&mut b, "c");
        assert_eq!(out.copy.as_deref(), Some("https://a.test/"));
        assert!(!out.redraw);
        let out = key(&mut b, "x");
        assert_eq!(out.copy.as_deref(), Some("https://a.test/"));
        assert_eq!(b.toolbar.field.text(), "");
        assert_eq!(key(&mut b, "c"), Outcome::default(), "nothing selected");

        assert!(key(&mut b, "v").paste);
        assert!(b.paste("  https://example.com/\n  long/path\n").redraw);
        assert_eq!(b.toolbar.field.text(), "https://example.com/long/path");
        let out = b.key(&Input::Enter, Mods::default());
        assert_eq!(
            out.load.map(|r| r.url.to_string()).as_deref(),
            Some("https://example.com/long/path")
        );
    }

    #[test]
    fn undo_and_redo_keys_in_the_address_bar() {
        let mut b = browser();
        let cmd = Mods {
            cmd: true,
            ..Mods::default()
        };
        let cmd_shift = Mods { shift: true, ..cmd };
        let key = |b: &mut Browser, c: &str, m: Mods| b.key(&Input::Char(c.into()), m);
        assert_eq!(
            key(&mut b, "z", cmd),
            Outcome::default(),
            "the page has no undo"
        );

        b.key(&Input::F6, Mods::default());
        assert_eq!(
            key(&mut b, "z", cmd),
            Outcome::default(),
            "nothing to undo yet"
        );
        key(&mut b, "x", Mods::default());
        assert_eq!(b.toolbar.field.text(), "x");
        assert!(key(&mut b, "z", cmd).redraw);
        assert_eq!(b.toolbar.field.text(), "https://a.test/");
        // With Shift held the key reports an upper-case letter.
        assert!(key(&mut b, "Z", cmd_shift).redraw);
        assert_eq!(b.toolbar.field.text(), "x");
        key(&mut b, "z", cmd);
        let redone = key(&mut b, "y", cmd).redraw;
        assert_eq!(
            redone,
            !cfg!(target_os = "macos"),
            "Ctrl+Y redoes off macOS"
        );
        if redone {
            key(&mut b, "z", cmd);
        }
        assert_eq!(b.toolbar.field.text(), "https://a.test/");

        // Cut and paste are undoable.
        key(&mut b, "a", cmd);
        assert!(key(&mut b, "x", cmd).copy.is_some());
        assert_eq!(b.toolbar.field.text(), "");
        b.paste("https://pasted/");
        key(&mut b, "z", cmd);
        assert_eq!(b.toolbar.field.text(), "");
        key(&mut b, "z", cmd);
        assert_eq!(b.toolbar.field.text(), "https://a.test/");
    }

    #[test]
    fn the_start_page_starts_with_an_empty_focused_address_bar() {
        let fonts = Arc::new(FontContext::new());
        let start =
            crate::navigate::load(&crate::start_page::start_url(), &Default::default(), false);
        let page = Page::new(
            start.url,
            start.doc,
            start.sheets,
            start.images,
            fonts.clone(),
            WINDOW,
        );
        let mut b = Browser::new(page, fonts, WINDOW);
        assert!(b.toolbar.field.is_focused());
        assert_eq!(b.toolbar.field.text(), "");
        assert_eq!(b.title(), "New page - Luma");
        b.key(&Input::Char("x".into()), Mods::default());
        b.key(&Input::Escape, Mods::default());
        assert_eq!(b.toolbar.field.text(), "", "back to the empty address");
    }

    #[test]
    fn toolbar_clicks() {
        let mut b = browser();
        let mid = TOOLBAR_HEIGHT / 2.0;
        assert_eq!(b.click(20.0, mid), Outcome::default(), "back is disabled");
        let out = b.click(300.0, mid);
        assert!(out.redraw && b.toolbar.field.is_focused());
        assert_eq!(
            b.toolbar.field.selection().len(),
            b.toolbar.field.text().len()
        );
        // Clicking the page leaves the field.
        b.click(300.0, 200.0);
        assert!(!b.toolbar.field.is_focused());
        let out = b.click(84.0, mid);
        assert!(out.load.is_some(), "reload");
        assert!(b.click(84.0, mid).redraw, "the same button is now Stop");
        assert!(!b.is_loading());
    }

    #[test]
    fn pointer_shapes_and_hover() {
        let mut b = browser();
        assert_eq!(
            b.pointer_moved(10.0, TOOLBAR_HEIGHT + 10.0).0,
            Pointer::Link
        );
        assert_eq!(
            b.pointer_moved(10.0, TOOLBAR_HEIGHT + 100.0).0,
            Pointer::Default
        );
        assert_eq!(b.pointer_moved(300.0, 20.0).0, Pointer::Text);
        assert_eq!(
            b.pointer_moved(84.0, 20.0),
            (Pointer::Default, true),
            "hover reload"
        );
        assert_eq!(b.pointer_moved(85.0, 20.0), (Pointer::Default, false));
        assert!(b.pointer_left());
    }

    #[test]
    fn keys_scroll_the_page_and_escape_quits() {
        let mut b = browser();
        assert!(b.key(&Input::Down, Mods::default()).redraw);
        assert!(b.key(&Input::End, Mods::default()).redraw);
        assert!(b.key(&Input::Escape, Mods::default()).quit);
        let out = b.navigate(url("https://a.test/x"));
        assert!(out.load.is_some());
        let out = b.key(&Input::Escape, Mods::default());
        assert!(!out.quit && !b.is_loading(), "Escape stops a load first");
        assert!(
            b.key(
                &Input::Char("q".into()),
                Mods {
                    cmd: true,
                    ..Mods::default()
                }
            )
            .quit
        );
    }

    #[test]
    fn the_frame_stacks_toolbar_and_page() {
        let mut b = browser();
        let canvas = b.paint(600, 340, 1.0);
        assert_eq!((canvas.width, canvas.height), (600, 340));
        let px = |y: u32| {
            let i = ((y * 600 + 590) * 4) as usize;
            [canvas.pixels[i], canvas.pixels[i + 1], canvas.pixels[i + 2]]
        };
        assert_eq!(px(2), [0xf1, 0xf3, 0xf4], "toolbar");
        assert_eq!(px(300), [255, 255, 255], "page");
        // A window shorter than the toolbar still paints.
        let tiny = b.paint(100, 10, 1.0);
        assert_eq!(tiny.pixels.len(), 100 * 10 * 4);
    }
}
