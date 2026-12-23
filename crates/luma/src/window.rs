//! Showing pages in a window, with a toolbar for navigating between them.
//!
//! [winit] provides the window and its events and [softbuffer] presents
//! CPU-painted pixels, so no GPU is involved. The window lays pages out in
//! CSS pixels at `physical size / scale factor` and paints at the physical
//! size, so text is sharp on HiDPI displays. All browsing behaviour lives
//! in [`Browser`]; this module only translates events. Pages load on a
//! worker thread, which reports back through the event loop, so the window
//! keeps responding (scrolling, Stop, typing) while a server is slow.
//!
//! Controls:
//!
//! - Click a link to follow it. Back, Forward, and Reload (Stop while
//!   loading) are in the toolbar; also Cmd/Ctrl+`[` and `]`, Alt+Left/Right,
//!   the mouse's back and forward buttons, and Cmd/Ctrl+R or F5.
//! - Click the address bar, or press Cmd/Ctrl+L or F6, to type a path or
//!   URL; Enter goes there and Escape abandons the edit. Cmd/Ctrl+C, X,
//!   and V copy, cut, and paste through the system clipboard; Cmd/Ctrl+Z
//!   undoes and Shift+Cmd/Ctrl+Z (or Ctrl+Y off macOS) redoes.
//! - The mouse wheel or trackpad, arrow keys, Page Up/Down, Space
//!   (Shift+Space goes back), and Home/End scroll. Left/right arrows, a
//!   horizontal wheel or trackpad swipe, and Shift with a vertical-only
//!   wheel scroll sideways.
//! - Escape stops a load, or quits when nothing is loading; so do
//!   Cmd/Ctrl+Q and Cmd/Ctrl+W, and closing the window.

use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::Arc;

use luma_style::Viewport;
use luma_text::FontContext;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalSize};
use winit::event::{
    ElementState, KeyEvent, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{CursorIcon, Window, WindowId};

use crate::browser::{Browser, Input, Mods, Outcome, Pointer};
use crate::chrome::TOOLBAR_HEIGHT;
use crate::navigate::{self, Loaded};
use crate::page::{Page, Scroll};

/// Events sent to the event loop from worker threads.
enum UserEvent {
    /// A page finished loading for the navigation with this generation.
    Loaded(u64, Box<Loaded>),
}

/// Open a window showing `page` and run until it is closed. `size` is the
/// page's initial viewport in CSS (logical) pixels; the window is taller by
/// the toolbar. `verbose` reports what later navigations load.
pub fn run(
    page: Page,
    fonts: Arc<FontContext>,
    size: Viewport,
    verbose: bool,
) -> Result<(), String> {
    // Pages look at their resources again when scripts change them; the
    // cache keeps that from fetching each one twice.
    luma_loader::cache::enable();
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .map_err(|e| e.to_string())?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let window_size = Viewport {
        width: size.width,
        height: size.height + TOOLBAR_HEIGHT,
    };
    let mut app = App {
        browser: Browser::new(page, fonts, window_size).verbose(verbose),
        clipboard: None,
        clipboard_failed: false,
        proxy: event_loop.create_proxy(),
        verbose,
        size: window_size,
        window: None,
        modifiers: ModifiersState::empty(),
        cursor: None,
        hover_after_scroll: None,
        rail: Rail::default(),
        next_frame: None,
        pointer: Pointer::Default,
        title: String::new(),
        error: None,
    };
    event_loop.run_app(&mut app).map_err(|e| e.to_string())?;
    app.error.map_or(Ok(()), Err)
}

/// The window and its presentation surface, created once the event loop
/// is running.
struct WindowState {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    /// Kept alive alongside the surface: on some platforms it owns the
    /// display connection the surface draws through.
    _context: softbuffer::Context<Rc<Window>>,
}

/// The colour scheme pages see for a window theme (light if unknown).
fn scheme_of(theme: Option<winit::window::Theme>) -> luma_style::ColorScheme {
    match theme {
        Some(winit::window::Theme::Dark) => luma_style::ColorScheme::Dark,
        _ => luma_style::ColorScheme::Light,
    }
}

/// Trackpad scrolling "rails", as in other browsers: a gesture that
/// starts out mostly vertical (or horizontal) stays on that axis until
/// the next gesture, so a page that is a little wider than the window
/// doesn't drift sideways while being scrolled down.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
enum Rail {
    /// Not decided yet; the movement so far.
    Undecided(f32, f32),
    /// Locked to the vertical axis.
    Vertical,
    /// Locked to the horizontal axis.
    Horizontal,
    /// Diagonal from the start: both axes move.
    #[default]
    Free,
}

impl Rail {
    /// How far a gesture moves before its axis is decided.
    const DECIDE_AFTER: f32 = 6.0;

    /// Filter one pixel delta of a gesture in `phase`.
    fn apply(&mut self, phase: TouchPhase, dx: f32, dy: f32) -> (f32, f32) {
        if phase == TouchPhase::Started {
            *self = Rail::Undecided(0.0, 0.0);
        }
        match *self {
            Rail::Undecided(ax, ay) => {
                let (ax, ay) = (ax + dx.abs(), ay + dy.abs());
                *self = if ax + ay < Self::DECIDE_AFTER {
                    Rail::Undecided(ax, ay)
                } else if ay >= 2.0 * ax {
                    Rail::Vertical
                } else if ax >= 2.0 * ay {
                    Rail::Horizontal
                } else {
                    Rail::Free
                };
                // Until then, only the stronger axis moves.
                if dy.abs() >= dx.abs() {
                    (0.0, dy)
                } else {
                    (dx, 0.0)
                }
            }
            Rail::Vertical => (0.0, dy),
            Rail::Horizontal => (dx, 0.0),
            Rail::Free => (dx, dy),
        }
    }
}

/// How long scrolling must pause before hover is updated.
const HOVER_AFTER_SCROLL: std::time::Duration = std::time::Duration::from_millis(150);

struct App {
    browser: Browser,
    /// The system clipboard, opened on first use. `None` until then, or if
    /// it couldn't be opened (reported once).
    clipboard: Option<arboard::Clipboard>,
    clipboard_failed: bool,
    proxy: EventLoopProxy<UserEvent>,
    verbose: bool,
    /// Initial window size in CSS pixels.
    size: Viewport,
    window: Option<WindowState>,
    modifiers: ModifiersState,
    /// Last pointer position, in CSS pixels.
    cursor: Option<(f32, f32)>,
    /// When the page last scrolled under a still pointer: what it hovers
    /// is brought up to date once scrolling pauses.
    hover_after_scroll: Option<std::time::Instant>,
    /// The axis the current trackpad gesture is locked to.
    rail: Rail,
    /// When the next animation frame is due.
    next_frame: Option<std::time::Instant>,
    pointer: Pointer,
    title: String,
    /// Set when something fails inside the event loop, which then exits.
    error: Option<String>,
}

impl App {
    fn fail(&mut self, event_loop: &ActiveEventLoop, message: String) {
        self.error = Some(message);
        event_loop.exit();
    }

    fn scale(&self) -> f64 {
        self.window
            .as_ref()
            .map_or(1.0, |s| s.window.scale_factor())
    }

    /// Lay the page out for the window's current size.
    fn relayout(&mut self) {
        let Some(state) = &self.window else { return };
        let physical = state.window.inner_size();
        if physical.width == 0 || physical.height == 0 {
            return; // Minimised.
        }
        let logical: LogicalSize<f32> = physical.to_logical(state.window.scale_factor());
        self.browser.set_window_size(Viewport {
            width: logical.width,
            height: logical.height,
        });
    }

    fn redraw(&mut self) -> Result<(), String> {
        let Some(state) = &mut self.window else {
            return Ok(());
        };
        let PhysicalSize { width, height } = state.window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(width), NonZeroU32::new(height)) else {
            return Ok(());
        };
        state.surface.resize(w, h).map_err(|e| e.to_string())?;
        let scale = state.window.scale_factor() as f32;
        let canvas = self.browser.paint(width, height, scale);

        let mut buffer = state.surface.buffer_mut().map_err(|e| e.to_string())?;
        for (px, rgba) in buffer.iter_mut().zip(canvas.pixels.chunks_exact(4)) {
            *px = (u32::from(rgba[0]) << 16) | (u32::from(rgba[1]) << 8) | u32::from(rgba[2]);
        }
        state.window.pre_present_notify();
        buffer.present().map_err(|e| e.to_string())
    }

    fn request_redraw(&self) {
        if let Some(state) = &self.window {
            state.window.request_redraw();
        }
    }

    /// The system clipboard, opening it on first use.
    fn clipboard(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.clipboard.is_none() && !self.clipboard_failed {
            match arboard::Clipboard::new() {
                Ok(c) => self.clipboard = Some(c),
                Err(e) => {
                    eprintln!("luma: warning: the clipboard is unavailable: {e}");
                    self.clipboard_failed = true;
                }
            }
        }
        self.clipboard.as_mut()
    }

    /// Act on what the browser asked for.
    fn apply(&mut self, event_loop: &ActiveEventLoop, outcome: Outcome) {
        if outcome.quit {
            event_loop.exit();
            return;
        }
        if let Some(text) = outcome.copy
            && let Some(clipboard) = self.clipboard()
            && let Err(e) = clipboard.set_text(text)
        {
            eprintln!("luma: warning: copying to the clipboard: {e}");
        }
        if outcome.paste {
            // An empty or non-text clipboard pastes nothing.
            let text = self.clipboard().and_then(|c| c.get_text().ok());
            if let Some(text) = text {
                let pasted = self.browser.paste(&text);
                self.apply(event_loop, pasted);
            }
        }
        if let Some(request) = outcome.load {
            let proxy = self.proxy.clone();
            let verbose = self.verbose;
            let env = self.browser.environment();
            let spawned = std::thread::Builder::new()
                .name("luma-load".to_owned())
                .spawn(move || {
                    let loaded = navigate::load_request(
                        &luma_loader::Request {
                            url: request.url,
                            body: request.body,
                            referrer: request.referrer,
                        },
                        &env,
                        verbose,
                    );
                    // Fails only if the window has closed; nothing to do.
                    let _ =
                        proxy.send_event(UserEvent::Loaded(request.generation, Box::new(loaded)));
                });
            if let Err(e) = spawned {
                return self.fail(event_loop, format!("starting a page load: {e}"));
            }
        }
        if outcome.redraw {
            self.request_redraw();
            self.update_title();
            // The page under the pointer may have changed.
            if let Some((x, y)) = self.cursor {
                self.pointer_moved(x, y);
            }
        }
    }

    fn update_title(&mut self) {
        let title = self.browser.title();
        if title != self.title
            && let Some(state) = &self.window
        {
            state.window.set_title(&title);
            self.title = title;
        }
    }

    fn pointer_moved(&mut self, x: f32, y: f32) {
        self.cursor = Some((x, y));
        let (pointer, repaint) = self.browser.pointer_moved(x, y);
        if repaint {
            self.request_redraw();
        }
        if pointer != self.pointer
            && let Some(state) = &self.window
        {
            state.window.set_cursor(match pointer {
                Pointer::Default => CursorIcon::Default,
                Pointer::Link => CursorIcon::Pointer,
                Pointer::Text => CursorIcon::Text,
                Pointer::Move => CursorIcon::Move,
                Pointer::NotAllowed => CursorIcon::NotAllowed,
                Pointer::Wait => CursorIcon::Wait,
                Pointer::Help => CursorIcon::Help,
                Pointer::Crosshair => CursorIcon::Crosshair,
                Pointer::Grab => CursorIcon::Grab,
            });
            self.pointer = pointer;
        }
    }

    fn mods(&self) -> Mods {
        let m = self.modifiers;
        Mods {
            shift: m.shift_key(),
            cmd: if cfg!(target_os = "macos") {
                m.super_key()
            } else {
                m.control_key()
            },
            alt: m.alt_key(),
        }
    }

    fn key(&mut self, event_loop: &ActiveEventLoop, event: &KeyEvent) {
        if event.state != ElementState::Pressed {
            return;
        }
        let input = match &event.logical_key {
            Key::Character(c) => Input::Char(c.to_string()),
            Key::Named(named) => match named {
                NamedKey::Space => Input::Space,
                NamedKey::Enter => Input::Enter,
                NamedKey::Escape => Input::Escape,
                NamedKey::Tab => Input::Tab,
                NamedKey::Backspace => Input::Backspace,
                NamedKey::Delete => Input::Delete,
                NamedKey::ArrowLeft => Input::Left,
                NamedKey::ArrowRight => Input::Right,
                NamedKey::ArrowUp => Input::Up,
                NamedKey::ArrowDown => Input::Down,
                NamedKey::Home => Input::Home,
                NamedKey::End => Input::End,
                NamedKey::PageUp => Input::PageUp,
                NamedKey::PageDown => Input::PageDown,
                NamedKey::F5 => Input::F5,
                NamedKey::F6 => Input::F6,
                _ => return,
            },
            _ => return,
        };
        let outcome = self.browser.key(&input, self.mods());
        self.apply(event_loop, outcome);
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        self.title = self.browser.title();
        let attributes = Window::default_attributes()
            .with_title(self.title.clone())
            .with_inner_size(LogicalSize::new(self.size.width, self.size.height));
        let window = match event_loop.create_window(attributes) {
            Ok(w) => Rc::new(w),
            Err(e) => return self.fail(event_loop, format!("creating window: {e}")),
        };
        let surface = softbuffer::Context::new(window.clone()).and_then(|context| {
            softbuffer::Surface::new(&context, window.clone()).map(|surface| (context, surface))
        });
        let (context, surface) = match surface {
            Ok(s) => s,
            Err(e) => return self.fail(event_loop, format!("creating drawing surface: {e}")),
        };
        self.browser.set_color_scheme(scheme_of(window.theme()));
        self.window = Some(WindowState {
            window,
            surface,
            _context: context,
        });
        self.relayout();
        self.request_redraw();
    }

    /// Between batches of events: while animations run, advance them and
    /// come back for the next frame (about 60 a second).
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        use std::time::{Duration, Instant};
        let mut wake: Option<Instant> = None;
        if let Some(since) = self.hover_after_scroll {
            let due = since + HOVER_AFTER_SCROLL;
            if Instant::now() >= due {
                self.hover_after_scroll = None;
                if let Some((x, y)) = self.cursor {
                    self.pointer_moved(x, y);
                }
            } else {
                wake = Some(due);
            }
        }
        if self.browser.is_animating() {
            // Frames on a steady cadence at the display's refresh rate:
            // each is due one interval after the last was due (not after
            // it finished), so the work done doesn't stretch the rhythm.
            let interval = self
                .window
                .as_ref()
                .and_then(|w| w.window.current_monitor())
                .and_then(|m| m.refresh_rate_millihertz())
                .filter(|&mhz| mhz >= 30_000)
                .map_or(Duration::from_micros(16_667), |mhz| {
                    Duration::from_micros(1_000_000_000 / u64::from(mhz))
                });
            let now = Instant::now();
            let due = self.next_frame.unwrap_or(now);
            if now >= due {
                let outcome = self.browser.tick();
                self.apply(event_loop, outcome);
                let mut next = due + interval;
                if next <= now {
                    // Too far behind to catch up: start a new rhythm.
                    next = now + interval;
                }
                self.next_frame = Some(next);
            }
            let next = self.next_frame.unwrap_or(now + interval);
            wake = Some(wake.map_or(next, |w| w.min(next)));
        } else {
            self.next_frame = None;
        }
        event_loop.set_control_flow(match wake {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        });
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Loaded(generation, loaded) => {
                let outcome = self.browser.finish_load(generation, *loaded);
                self.apply(event_loop, outcome);
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::ThemeChanged(theme) => {
                if self.browser.set_color_scheme(scheme_of(Some(theme))) {
                    self.request_redraw();
                }
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.relayout();
                self.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                if let Err(e) = self.redraw() {
                    self.fail(event_loop, format!("drawing: {e}"));
                }
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::KeyboardInput { event, .. } => self.key(event_loop, &event),
            WindowEvent::CursorMoved { position, .. } => {
                let LogicalPosition { x, y } = position.to_logical::<f32>(self.scale());
                self.pointer_moved(x, y);
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor = None;
                if self.browser.pointer_left() {
                    self.request_redraw();
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button,
                ..
            } => {
                let outcome = match button {
                    MouseButton::Left => match self.cursor {
                        Some((x, y)) => self.browser.click(x, y),
                        None => return,
                    },
                    MouseButton::Back => self.browser.back(),
                    MouseButton::Forward => self.browser.forward(),
                    _ => return,
                };
                self.apply(event_loop, outcome);
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => {
                if self.browser.release() {
                    self.request_redraw();
                }
            }
            WindowEvent::MouseWheel { delta, phase, .. } => {
                // Positive deltas move the content right and down, i.e.
                // scroll left and up.
                let (x, y, lines) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (-x, -y, true),
                    MouseScrollDelta::PixelDelta(p) => {
                        let scale = self.scale();
                        let (x, y) = ((-p.x / scale) as f32, (-p.y / scale) as f32);
                        let (x, y) = self.rail.apply(phase, x, y);
                        (x, y, false)
                    }
                };
                // Shift turns a plain mouse wheel sideways. Some platforms
                // (macOS) already do this and deliver a horizontal delta,
                // which is left alone.
                let (x, y) = if self.modifiers.shift_key() && x == 0.0 {
                    (y, 0.0)
                } else {
                    (x, y)
                };
                let by = if lines {
                    Scroll::Lines(x, y)
                } else {
                    Scroll::Pixels(x, y)
                };
                if self.browser.scroll_at(self.cursor, by) {
                    self.request_redraw();
                    // Hover can restyle the whole page: wait until the
                    // scrolling pauses, as browsers do.
                    if self.cursor.is_some() {
                        self.hover_after_scroll = Some(std::time::Instant::now());
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trackpad_gestures_stay_on_their_axis() {
        let mut rail = Rail::default();
        assert_eq!(rail.apply(TouchPhase::Started, 1.0, 4.0), (0.0, 4.0));
        assert_eq!(rail.apply(TouchPhase::Moved, 1.0, 5.0), (0.0, 5.0));
        assert_eq!(rail, Rail::Vertical);
        // Sideways wobble later in the gesture, and its momentum, stay out.
        assert_eq!(rail.apply(TouchPhase::Moved, 3.0, 2.0), (0.0, 2.0));
        assert_eq!(rail.apply(TouchPhase::Ended, 2.0, 1.0), (0.0, 1.0));
        // A new, sideways gesture.
        rail.apply(TouchPhase::Started, -8.0, 1.0);
        assert_eq!(rail, Rail::Horizontal);
        assert_eq!(rail.apply(TouchPhase::Moved, -5.0, 2.0), (-5.0, 0.0));
        // A diagonal one moves both ways.
        rail.apply(TouchPhase::Started, 5.0, 6.0);
        assert_eq!(rail, Rail::Free);
        assert_eq!(rail.apply(TouchPhase::Moved, 2.0, 3.0), (2.0, 3.0));
    }
}
