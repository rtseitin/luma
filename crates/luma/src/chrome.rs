//! The browser chrome: a toolbar with back, forward, and reload buttons and
//! an address field, drawn above the page.
//!
//! The toolbar is itself a small HTML document rendered by Luma: a flex row
//! of buttons with inline SVG icons and a box for the address. The address
//! text is a second document painted separately into that box's rectangle,
//! which clips it and lets a long URL scroll sideways to keep the caret in
//! view without spilling over the buttons. Both are re-rendered only when
//! the markup that describes them changes.
//!
//! [`UrlField`] is the editing model of the address field and knows nothing
//! about rendering.

use std::ops::Range;
use std::sync::Arc;

use luma_dom::Document;
use luma_layout::{LayoutTree, Rect};
use luma_loader::Url;
use luma_paint::{Canvas, DisplayItem};
use luma_style::{FontStyle, Viewport};
use luma_text::FontContext;

/// Height of the toolbar, in CSS pixels.
pub const TOOLBAR_HEIGHT: f32 = 40.0;

/// Font size of the address text, in CSS pixels.
const FIELD_FONT_SIZE: f32 = 14.0;

/// Horizontal padding inside the address field, in CSS pixels.
const FIELD_PADDING: f32 = 8.0;

/// What the address field shows when it is empty and not being edited.
const PLACEHOLDER: &str = "Enter a path or URL";

/// The text of the address field, with a caret, a selection, and undo.
///
/// Positions are byte offsets into the text, always on character
/// boundaries. The selection runs between the caret and the *anchor*; when
/// they are equal nothing is selected.
///
/// Every edit can be undone and redone. Consecutive typed characters are
/// one undo step, as are consecutive deletions; moving the caret, replacing
/// or deleting a selection, pasting, and cutting each start a new step.
/// The history covers one visit to the field: losing focus or having the
/// text replaced (by navigation) clears it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UrlField {
    text: String,
    caret: usize,
    anchor: usize,
    focused: bool,
    /// States to return to on undo, oldest first.
    undo: Vec<Snapshot>,
    /// States undone, to return to on redo, most recently undone last.
    redo: Vec<Snapshot>,
    /// The kind of the last edit, while further edits of the same kind
    /// still join its undo step.
    group: Option<EditKind>,
}

/// The field's state before an edit.
#[derive(Debug, Clone, PartialEq)]
struct Snapshot {
    text: String,
    caret: usize,
    anchor: usize,
}

/// How an edit groups with its neighbours for undo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditKind {
    /// Typing characters: consecutive ones form one step.
    Typing,
    /// Backspace or Delete of single characters: likewise.
    Deleting,
    /// Anything else (paste, cut, replacing a selection): a step of its own.
    Other,
}

impl UrlField {
    /// The current text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether the field has keyboard focus.
    pub fn is_focused(&self) -> bool {
        self.focused
    }

    /// The caret position.
    #[cfg(test)]
    pub fn caret(&self) -> usize {
        self.caret
    }

    /// The selected text (empty when nothing is selected).
    pub fn selected_text(&self) -> &str {
        &self.text[self.selection()]
    }

    /// The selected range (empty when nothing is selected).
    pub fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    /// Replace the text, putting the caret at the end. This is not an
    /// edit: the undo history is cleared.
    pub fn set_text(&mut self, text: &str) {
        self.text = sanitize(text);
        self.caret = self.text.len();
        self.anchor = self.caret;
        self.clear_history();
    }

    /// Give the field focus with all of its text selected, as clicking an
    /// unfocused address bar or pressing Cmd/Ctrl+L does.
    pub fn focus(&mut self) {
        self.focused = true;
        self.select_all();
    }

    /// Take focus away, collapsing the selection and forgetting the undo
    /// history.
    pub fn blur(&mut self) {
        self.focused = false;
        self.anchor = self.caret;
        self.clear_history();
    }

    /// Select the whole text.
    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
        self.group = None;
    }

    /// Put the caret at `pos` (snapped to a character boundary) with
    /// nothing selected.
    pub fn set_caret(&mut self, pos: usize) {
        let mut pos = pos.min(self.text.len());
        while !self.text.is_char_boundary(pos) {
            pos -= 1;
        }
        self.caret = pos;
        self.anchor = pos;
        self.group = None;
    }

    /// Type `s`, replacing the selection. Control characters (including
    /// line breaks) are dropped: an address is one line.
    pub fn insert(&mut self, s: &str) {
        let kind = if self.selection().is_empty() {
            EditKind::Typing
        } else {
            EditKind::Other
        };
        self.replace_selection(s, kind);
    }

    /// Paste `s` over the selection, as one undo step of its own.
    pub fn paste(&mut self, s: &str) {
        self.replace_selection(s, EditKind::Other);
    }

    /// Remove and return the selected text, as one undo step.
    pub fn cut(&mut self) -> String {
        let text = self.selected_text().to_owned();
        if !text.is_empty() {
            self.replace_selection("", EditKind::Other);
        }
        text
    }

    /// Delete the selection, or the character before the caret.
    pub fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        if self.caret == 0 {
            return;
        }
        self.begin_edit(EditKind::Deleting);
        let prev = self.prev_boundary(self.caret);
        self.text.replace_range(prev..self.caret, "");
        self.caret = prev;
        self.anchor = prev;
    }

    /// Delete the selection, or the character after the caret.
    pub fn delete(&mut self) {
        if self.delete_selection() {
            return;
        }
        if self.caret == self.text.len() {
            return;
        }
        self.begin_edit(EditKind::Deleting);
        let next = self.next_boundary(self.caret);
        self.text.replace_range(self.caret..next, "");
    }

    /// Undo the last edit step. Returns whether there was one.
    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo.pop() else {
            return false;
        };
        let current = self.snapshot();
        self.redo.push(current);
        self.restore(previous);
        true
    }

    /// Redo the last undone step. Returns whether there was one.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        let current = self.snapshot();
        self.undo.push(current);
        self.restore(next);
        true
    }

    /// Record the state before an edit of `kind`, unless the edit joins
    /// the step already open. Any new edit discards what was undone.
    fn begin_edit(&mut self, kind: EditKind) {
        let joins = kind != EditKind::Other && self.group == Some(kind);
        if !joins {
            let snapshot = self.snapshot();
            self.undo.push(snapshot);
        }
        self.redo.clear();
        self.group = (kind != EditKind::Other).then_some(kind);
    }

    fn replace_selection(&mut self, s: &str, kind: EditKind) {
        let s = sanitize(s);
        let sel = self.selection();
        if s.is_empty() && sel.is_empty() {
            return;
        }
        self.begin_edit(kind);
        self.text.replace_range(sel.clone(), &s);
        self.caret = sel.start + s.len();
        self.anchor = self.caret;
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            text: self.text.clone(),
            caret: self.caret,
            anchor: self.anchor,
        }
    }

    fn restore(&mut self, s: Snapshot) {
        self.text = s.text;
        self.caret = s.caret;
        self.anchor = s.anchor;
        self.group = None;
    }

    fn clear_history(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.group = None;
    }

    /// Move the caret one character left. Without `extend`, a selection
    /// collapses to its start instead.
    pub fn left(&mut self, extend: bool) {
        let sel = self.selection();
        if !extend && !sel.is_empty() {
            self.set_caret(sel.start);
        } else {
            self.move_to(self.prev_boundary(self.caret), extend);
        }
    }

    /// Move the caret one character right. Without `extend`, a selection
    /// collapses to its end instead.
    pub fn right(&mut self, extend: bool) {
        let sel = self.selection();
        if !extend && !sel.is_empty() {
            self.set_caret(sel.end);
        } else {
            self.move_to(self.next_boundary(self.caret), extend);
        }
    }

    /// Move the caret to the start, extending the selection if `extend`.
    pub fn home(&mut self, extend: bool) {
        self.move_to(0, extend);
    }

    /// Move the caret to the end, extending the selection if `extend`.
    pub fn end(&mut self, extend: bool) {
        self.move_to(self.text.len(), extend);
    }

    fn move_to(&mut self, pos: usize, extend: bool) {
        self.caret = pos;
        if !extend {
            self.anchor = pos;
        }
        self.group = None;
    }

    /// Delete the selection as an undo step of its own, if there is one.
    fn delete_selection(&mut self) -> bool {
        if self.selection().is_empty() {
            return false;
        }
        self.replace_selection("", EditKind::Other);
        true
    }

    fn prev_boundary(&self, pos: usize) -> usize {
        self.text[..pos]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next_boundary(&self, pos: usize) -> usize {
        self.text[pos..]
            .chars()
            .next()
            .map_or(pos, |c| pos + c.len_utf8())
    }
}

/// `s` without control characters.
fn sanitize(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// A toolbar button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// Go back in the history.
    Back,
    /// Go forward in the history.
    Forward,
    /// Load the page again.
    Reload,
    /// Stop the page that is loading (shown instead of Reload meanwhile).
    Stop,
}

/// What is at a point of the toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// An enabled button.
    Button(Button),
    /// The address field, at this text position (the nearest caret
    /// position to the point).
    Field(usize),
}

/// The toolbar's laid-out document, for one markup and width.
struct Bar {
    html: String,
    width: f32,
    list: Vec<DisplayItem>,
    /// Border boxes of the enabled buttons.
    buttons: Vec<(Button, Rect)>,
    /// The address field's padding box: where its text is painted.
    field: Rect,
}

/// The address text's laid-out document.
struct FieldView {
    html: String,
    width: f32,
    list: Vec<DisplayItem>,
}

/// The toolbar: its state and its rendering.
pub struct Toolbar {
    /// The address field.
    pub field: UrlField,
    /// Whether the Back button is enabled.
    pub can_go_back: bool,
    /// Whether the Forward button is enabled.
    pub can_go_forward: bool,
    /// Whether a page is loading (Reload becomes Stop).
    pub loading: bool,
    /// The button under the pointer, highlighted.
    pub hover: Option<Button>,
    fonts: Arc<FontContext>,
    /// How far the address text is scrolled left, in CSS pixels.
    field_scroll: f32,
    bar: Option<Bar>,
    field_view: Option<FieldView>,
}

impl Toolbar {
    /// A toolbar showing `url`.
    pub fn new(fonts: Arc<FontContext>, url: &Url) -> Self {
        let mut field = UrlField::default();
        field.set_text(crate::navigate::display_address(url));
        Self {
            field,
            can_go_back: false,
            can_go_forward: false,
            loading: false,
            hover: None,
            fonts,
            field_scroll: 0.0,
            bar: None,
            field_view: None,
        }
    }

    /// Paint the toolbar `width` device pixels wide at `scale` device
    /// pixels per CSS pixel. The canvas is [`TOOLBAR_HEIGHT`] CSS pixels
    /// tall.
    pub fn paint(&mut self, width: u32, scale: f32) -> Canvas {
        let css_width = width as f32 / scale;
        let height = (TOOLBAR_HEIGHT * scale).round().max(1.0) as u32;
        let fonts = self.fonts.clone();
        let field = {
            let bar = self.bar(css_width);
            let canvas =
                luma_paint::paint_scaled(&bar.list, &fonts, width, height, (0.0, 0.0), scale);
            (canvas, bar.field)
        };
        let (mut canvas, field) = field;
        if field.width <= 0.0 || field.height <= 0.0 {
            return canvas;
        }

        self.update_field_scroll(field.width);
        let fx = (field.x * scale).round() as i64;
        let fy = (field.y * scale).round() as i64;
        let fw = (field.width * scale).round().max(1.0) as u32;
        let fh = (field.height * scale).round().max(1.0) as u32;
        let scroll = self.field_scroll;
        let view = self.field_view(field.width);
        let text = luma_paint::paint_scaled(&view.list, &fonts, fw, fh, (scroll, 0.0), scale);
        blit(&mut canvas, &text, fx, fy);

        if self.field.is_focused() && self.field.selection().is_empty() {
            let x = field.x + FIELD_PADDING + self.advance(&self.field.text[..self.field.caret])
                - self.field_scroll;
            let cx = (x * scale).round() as i64;
            let cw = scale.round().max(1.0) as i64;
            let top = ((field.y + 6.0) * scale).round() as i64;
            let bottom = ((field.bottom() - 6.0) * scale).round() as i64;
            fill(&mut canvas, cx, top, cw, bottom - top, [32, 33, 36]);
        }
        canvas
    }

    /// What is at `(x, y)` (CSS pixels) in a toolbar `width` CSS pixels
    /// wide. Disabled buttons are not hits.
    pub fn hit_test(&mut self, width: f32, x: f32, y: f32) -> Option<Hit> {
        let inside = |r: &Rect| x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
        let (button, field) = {
            let bar = self.bar(width);
            let button = bar.buttons.iter().find(|(_, r)| inside(r)).map(|&(b, _)| b);
            (button, bar.field)
        };
        if let Some(b) = button {
            return Some(Hit::Button(b));
        }
        inside(&field).then(|| Hit::Field(self.index_at(x - field.x)))
    }

    /// The caret position nearest to `x` CSS pixels from the field's
    /// left edge.
    fn index_at(&self, x: f32) -> usize {
        let target = x - FIELD_PADDING + self.field_scroll;
        let text = &self.field.text;
        let bounds: Vec<usize> = text
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(text.len()))
            .collect();
        // Advances grow with the prefix, so binary search for the first
        // boundary at or past the target, then pick the nearer neighbour.
        let (mut lo, mut hi) = (0, bounds.len() - 1);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.advance(&text[..bounds[mid]]) < target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo > 0 {
            let before = self.advance(&text[..bounds[lo - 1]]);
            let after = self.advance(&text[..bounds[lo]]);
            if target - before < after - target {
                return bounds[lo - 1];
            }
        }
        bounds[lo]
    }

    /// Width of `s` in the address field's font.
    fn advance(&self, s: &str) -> f32 {
        if s.is_empty() {
            return 0.0;
        }
        let font = self
            .fonts
            .select(&["sans-serif".to_owned()], 400, FontStyle::Normal);
        self.fonts.shape(font, FIELD_FONT_SIZE, s).advance
    }

    /// Scroll the address text so the caret stays visible, without leaving
    /// empty space after the end of the text.
    fn update_field_scroll(&mut self, field_width: f32) {
        if !self.field.is_focused() {
            self.field_scroll = 0.0;
            return;
        }
        let visible = (field_width - 2.0 * FIELD_PADDING).max(1.0);
        let caret = self.advance(&self.field.text[..self.field.caret]);
        let total = self.advance(&self.field.text);
        let mut scroll = self.field_scroll;
        if caret - scroll > visible {
            scroll = caret - visible;
        }
        if caret < scroll {
            scroll = caret;
        }
        scroll = scroll.min((total - visible).max(0.0)).max(0.0);
        self.field_scroll = scroll;
    }

    fn bar(&mut self, width: f32) -> &Bar {
        let html = self.bar_html();
        let stale = self
            .bar
            .as_ref()
            .is_none_or(|b| b.html != html || b.width != width);
        if stale {
            let enabled = self.enabled_buttons();
            self.bar = Some(render_bar(html, width, &self.fonts, &enabled));
        }
        self.bar.as_ref().expect("rendered above")
    }

    fn field_view(&mut self, width: f32) -> &FieldView {
        let html = self.field_html();
        let stale = self
            .field_view
            .as_ref()
            .is_none_or(|v| v.html != html || v.width != width);
        if stale {
            let viewport = Viewport {
                width,
                height: TOOLBAR_HEIGHT,
            };
            let (_, _, list) = render(&html, viewport, &self.fonts);
            self.field_view = Some(FieldView { html, width, list });
        }
        self.field_view.as_ref().expect("rendered above")
    }

    fn enabled_buttons(&self) -> Vec<Button> {
        let mut out = Vec::new();
        if self.can_go_back {
            out.push(Button::Back);
        }
        if self.can_go_forward {
            out.push(Button::Forward);
        }
        out.push(if self.loading {
            Button::Stop
        } else {
            Button::Reload
        });
        out
    }

    fn bar_html(&self) -> String {
        let button = |id: &str, enabled: bool, b: Button, icon: &str| {
            let mut class = String::from("btn");
            if !enabled {
                class.push_str(" off");
            } else if self.hover == Some(b) {
                class.push_str(" hover");
            }
            format!(
                "<div id={id} class='{class}'><svg width=16 height=16 viewBox='0 0 16 16' \
                 fill=none stroke=currentColor stroke-width=1.8 stroke-linecap=round \
                 stroke-linejoin=round>{icon}</svg></div>"
            )
        };
        let reload = if self.loading {
            button(
                "stop",
                true,
                Button::Stop,
                "<path d='M4 4L12 12M12 4L4 12'/>",
            )
        } else {
            button(
                "reload",
                true,
                Button::Reload,
                "<path d='M12.5 8A4.5 4.5 0 1 1 11.2 4.8'/><path d='M12 1.8V5H8.8'/>",
            )
        };
        format!(
            "<!DOCTYPE html><style>\
             body {{ margin: 0 }}\
             #bar {{ display: flex; align-items: center; gap: 2px; height: {bar_h}px;\
                     padding: 0 8px; background: #f1f3f4; border-bottom: 1px solid #d3d3d3 }}\
             .btn {{ display: flex; align-items: center; justify-content: center;\
                     width: 30px; height: 30px; color: #3c4043 }}\
             .off {{ color: #b8babd }}\
             .hover {{ background: #dadce0 }}\
             #field {{ flex: 1; min-width: 40px; height: 28px; margin-left: 6px;\
                       background: white; border: 1px solid {border} }}\
             </style><div id=bar>{back}{forward}{reload}<div id=field></div></div>",
            bar_h = TOOLBAR_HEIGHT - 1.0,
            border = if self.field.is_focused() {
                "#1a73e8"
            } else {
                "#c6c8cc"
            },
            back = button(
                "back",
                self.can_go_back,
                Button::Back,
                "<path d='M10 3L5 8L10 13'/>"
            ),
            forward = button(
                "forward",
                self.can_go_forward,
                Button::Forward,
                "<path d='M6 3L11 8L6 13'/>"
            ),
        )
    }

    fn field_html(&self) -> String {
        let text = &self.field.text;
        let body = if text.is_empty() && !self.field.is_focused() {
            format!("<span class=ph>{PLACEHOLDER}</span>")
        } else if self.field.is_focused() {
            let sel = self.field.selection();
            format!(
                "{}<span class=sel>{}</span>{}",
                escape(&text[..sel.start]),
                escape(&text[sel.clone()]),
                escape(&text[sel.end..])
            )
        } else {
            escape(text)
        };
        format!(
            "<!DOCTYPE html><style>\
             body {{ margin: 0; padding: 0 {FIELD_PADDING}px; font-family: sans-serif;\
                     font-size: {FIELD_FONT_SIZE}px; line-height: 28px; white-space: pre;\
                     color: #202124; background: white }}\
             .sel {{ background: #c2dbff }}\
             .ph {{ color: #80868b }}\
             </style><body>{body}"
        )
    }
}

/// Parse, style, and lay out `html` at `viewport`; inline SVGs are built
/// as images.
fn render(
    html: &str,
    viewport: Viewport,
    fonts: &FontContext,
) -> (Document, LayoutTree, Vec<DisplayItem>) {
    let doc = luma_html::parse(html);
    let styles = luma_style::style_document(&doc, &[], viewport);
    let sheets = crate::images::document_sheets(&doc);
    let base = Url::parse("about:blank").expect("valid URL");
    let images = crate::images::load_images(
        &doc,
        &base,
        &sheets,
        &styles,
        Default::default(),
        &luma_style::MediaEnvironment::new(viewport),
    )
    .images;
    let tree = luma_layout::layout_with_images(&doc, &styles, fonts, &images, viewport);
    let list = luma_paint::build_display_list(&tree, fonts);
    (doc, tree, list)
}

fn render_bar(html: String, width: f32, fonts: &FontContext, enabled: &[Button]) -> Bar {
    let viewport = Viewport {
        width,
        height: TOOLBAR_HEIGHT,
    };
    let (doc, tree, list) = render(&html, viewport, fonts);
    let rect_of = |id: &str| {
        doc.descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some(id)))
            .and_then(|n| tree.boxes_for(n).first().copied())
            .map(|b| &tree[b])
    };
    let buttons = [
        ("back", Button::Back),
        ("forward", Button::Forward),
        ("reload", Button::Reload),
        ("stop", Button::Stop),
    ]
    .into_iter()
    .filter(|(_, b)| enabled.contains(b))
    .filter_map(|(id, b)| Some((b, rect_of(id)?.border_rect())))
    .collect();
    let field = rect_of("field").map_or(Rect::default(), |b| b.padding_rect());
    Bar {
        html,
        width,
        list,
        buttons,
        field,
    }
}

/// Copy `src` into `dst` with its top-left corner at `(x, y)`, clipped.
fn blit(dst: &mut Canvas, src: &Canvas, x: i64, y: i64) {
    let (dw, dh) = (i64::from(dst.width), i64::from(dst.height));
    for sy in 0..i64::from(src.height) {
        let dy = y + sy;
        if !(0..dh).contains(&dy) {
            continue;
        }
        let x0 = x.max(0);
        let x1 = (x + i64::from(src.width)).min(dw);
        if x0 >= x1 {
            return;
        }
        let s = ((sy * i64::from(src.width) + (x0 - x)) * 4) as usize;
        let d = ((dy * dw + x0) * 4) as usize;
        let n = ((x1 - x0) * 4) as usize;
        dst.pixels[d..d + n].copy_from_slice(&src.pixels[s..s + n]);
    }
}

/// Fill a `w`×`h` rectangle at `(x, y)` in `canvas`, clipped.
fn fill(canvas: &mut Canvas, x: i64, y: i64, w: i64, h: i64, rgb: [u8; 3]) {
    let (cw, ch) = (i64::from(canvas.width), i64::from(canvas.height));
    for py in y.max(0)..(y + h).min(ch) {
        for px in x.max(0)..(x + w).min(cw) {
            let i = ((py * cw + px) * 4) as usize;
            canvas.pixels[i..i + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
    }
}

/// Escape text for inclusion in HTML.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(text: &str) -> UrlField {
        let mut f = UrlField::default();
        f.set_text(text);
        f
    }

    #[test]
    fn typing_replaces_the_selection() {
        let mut f = field("https://old/");
        assert_eq!(f.caret(), f.text().len());
        f.focus();
        assert_eq!(f.selection(), 0..12, "focusing selects everything");
        f.insert("ex");
        f.insert("ample.com");
        assert_eq!(f.text(), "example.com");
        assert!(f.selection().is_empty());
        f.insert("\n/a\tb\u{7}");
        assert_eq!(f.text(), "example.com/ab", "control characters dropped");
    }

    #[test]
    fn caret_movement_and_selection() {
        let mut f = field("abcd");
        f.left(false);
        f.left(true);
        f.left(true);
        assert_eq!(f.selection(), 1..3);
        f.right(false);
        assert_eq!(
            (f.caret(), f.selection()),
            (3, 3..3),
            "collapses to the end"
        );
        f.home(true);
        assert_eq!(f.selection(), 0..3);
        f.left(false);
        assert_eq!(f.caret(), 0, "collapses to the start");
        f.left(false);
        assert_eq!(f.caret(), 0, "stays at the start");
        f.end(false);
        f.right(false);
        assert_eq!(f.caret(), 4, "stays at the end");
    }

    #[test]
    fn deleting() {
        let mut f = field("héllo");
        f.backspace();
        f.backspace();
        f.backspace();
        f.backspace();
        assert_eq!(f.text(), "h", "multi-byte characters delete whole");
        f.backspace();
        f.backspace();
        assert_eq!(f.text(), "");
        let mut f = field("abc");
        f.home(false);
        f.delete();
        assert_eq!(f.text(), "bc");
        f.end(true);
        f.delete();
        assert_eq!(f.text(), "", "deletes the selection");
        f.delete();
        f.left(false);
        assert_eq!(f.caret(), 0);
    }

    #[test]
    fn typing_is_undone_a_run_at_a_time() {
        let mut f = field("");
        for c in ["e", "x", "a"] {
            f.insert(c);
        }
        f.left(false);
        f.insert("m");
        assert_eq!(f.text(), "exma");
        assert!(f.undo(), "the caret move started a new run");
        assert_eq!((f.text(), f.caret()), ("exa", 2));
        assert!(f.undo());
        assert_eq!(f.text(), "");
        assert!(!f.undo(), "nothing left");

        assert!(f.redo());
        assert!(f.redo());
        assert_eq!(f.text(), "exma");
        assert!(!f.redo());
    }

    #[test]
    fn deletions_group_and_selections_stand_alone() {
        let mut f = field("https://example.com/");
        f.backspace();
        f.backspace();
        f.backspace();
        assert_eq!(f.text(), "https://example.c");
        f.undo();
        assert_eq!(f.text(), "https://example.com/", "one step");

        f.focus();
        f.insert("n");
        f.insert("e");
        f.insert("w");
        assert_eq!(f.text(), "new");
        f.undo();
        assert_eq!(
            f.text(),
            "n",
            "the typing after the replacement is one step"
        );
        f.undo();
        assert_eq!(
            f.text(),
            "https://example.com/",
            "replacing the selection is another"
        );
        assert_eq!(f.selection(), 0..20, "and brings the selection back");

        f.backspace();
        f.backspace();
        assert_eq!(f.text(), "");
        f.undo();
        assert_eq!(
            f.text(),
            "https://example.com/",
            "deleting the selection is a step"
        );
        // Typing and deleting don't merge.
        f.end(false);
        f.insert("x");
        f.backspace();
        f.undo();
        assert_eq!(f.text(), "https://example.com/x");
    }

    #[test]
    fn paste_and_cut_are_steps_and_new_edits_drop_redo() {
        let mut f = field("ab");
        f.insert("c");
        f.paste("de");
        f.insert("f");
        f.undo();
        assert_eq!(f.text(), "abcde");
        f.undo();
        assert_eq!(f.text(), "abc", "the paste alone");
        f.select_all();
        assert_eq!(f.cut(), "abc");
        assert_eq!(f.cut(), "", "nothing selected");
        f.undo();
        assert_eq!(f.text(), "abc");

        f.redo();
        assert_eq!(f.text(), "");
        f.undo();
        f.insert("z");
        assert!(!f.redo(), "a new edit discards the redo history");
    }

    #[test]
    fn no_ops_are_not_steps_and_history_ends_with_the_visit() {
        let mut f = field("ab");
        f.home(false);
        f.backspace();
        f.end(false);
        f.delete();
        f.insert("\n");
        f.paste("");
        assert!(!f.undo(), "nothing changed");

        f.focus();
        f.insert("x");
        f.blur();
        assert!(!f.undo(), "blurring forgets");
        f.focus();
        f.insert("y");
        f.set_text("https://next/");
        assert!(!f.undo(), "navigation replaced the text");
    }

    #[test]
    fn carets_snap_to_character_boundaries() {
        let mut f = field("a€b");
        f.set_caret(2);
        assert_eq!(f.caret(), 1, "inside the euro sign");
        f.set_caret(99);
        assert_eq!(f.caret(), 5);
        f.focus();
        f.blur();
        assert!(!f.is_focused());
        assert!(f.selection().is_empty());
    }

    fn toolbar() -> Toolbar {
        Toolbar::new(
            Arc::new(FontContext::new()),
            &Url::parse("https://example.com/path").unwrap(),
        )
    }

    #[test]
    fn buttons_and_field_are_hit_tested() {
        let mut t = toolbar();
        let y = TOOLBAR_HEIGHT / 2.0;
        // Back and forward are disabled with no history.
        assert_eq!(t.hit_test(600.0, 20.0, y), None);
        t.can_go_back = true;
        assert_eq!(t.hit_test(600.0, 20.0, y), Some(Hit::Button(Button::Back)));
        assert_eq!(t.hit_test(600.0, 52.0, y), None, "forward is off");
        t.can_go_forward = true;
        assert_eq!(
            t.hit_test(600.0, 52.0, y),
            Some(Hit::Button(Button::Forward))
        );
        assert_eq!(
            t.hit_test(600.0, 84.0, y),
            Some(Hit::Button(Button::Reload))
        );
        t.loading = true;
        assert_eq!(t.hit_test(600.0, 84.0, y), Some(Hit::Button(Button::Stop)));
        // The field spans the rest of the bar; far right is the text's end.
        let len = t.field.text().len();
        assert_eq!(t.hit_test(600.0, 590.0, y), Some(Hit::Field(len)));
        assert_eq!(t.hit_test(600.0, 590.0, 2.0), None, "above the field");
        assert_eq!(t.hit_test(600.0, 112.0, y), Some(Hit::Field(0)));
    }

    #[test]
    fn clicks_in_the_text_land_between_the_nearest_characters() {
        let mut t = toolbar();
        let field = t.bar(600.0).field;
        let x_of =
            |t: &Toolbar, n: usize| field.x + FIELD_PADDING + t.advance(&t.field.text()[..n]);
        for n in [1, 5, 12] {
            let x = x_of(&t, n) + 0.4;
            assert_eq!(
                t.hit_test(600.0, x, TOOLBAR_HEIGHT / 2.0),
                Some(Hit::Field(n)),
                "just after character {n}"
            );
        }
    }

    fn pixel(c: &Canvas, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * c.width + x) * 4) as usize;
        [c.pixels[i], c.pixels[i + 1], c.pixels[i + 2]]
    }

    #[test]
    fn painting_shows_focus_and_caret() {
        let mut t = toolbar();
        let canvas = t.paint(600, 1.0);
        assert_eq!((canvas.width, canvas.height), (600, 40));
        let field = t.bar(600.0).field;
        let border_y = field.y as u32 + 10;
        let border_x = field.x as u32 - 1;
        assert_eq!(pixel(&canvas, border_x, border_y), [0xc6, 0xc8, 0xcc]);
        assert_eq!(
            pixel(&canvas, 2, 2),
            [0xf1, 0xf3, 0xf4],
            "toolbar background"
        );

        t.field.focus();
        t.field.end(false);
        let canvas = t.paint(600, 1.0);
        assert_eq!(pixel(&canvas, border_x, border_y), [0x1a, 0x73, 0xe8]);
        let caret_x = (field.x + FIELD_PADDING + t.advance(t.field.text())).round() as u32;
        assert_eq!(pixel(&canvas, caret_x, 20), [32, 33, 36], "caret");

        // HiDPI: twice the pixels.
        let canvas = t.paint(1200, 2.0);
        assert_eq!((canvas.width, canvas.height), (1200, 80));
    }

    #[test]
    fn long_addresses_scroll_to_keep_the_caret_visible() {
        let mut t = toolbar();
        t.field.set_text(&"x".repeat(300));
        t.field.focus();
        t.field.end(false);
        t.paint(300, 1.0);
        assert!(t.field_scroll > 0.0);
        let field = t.bar(300.0).field;
        // Clicking the right edge lands near the end, not near the start.
        let Some(Hit::Field(i)) = t.hit_test(300.0, field.right() - FIELD_PADDING, 20.0) else {
            panic!("field hit");
        };
        assert!(i > 250, "{i}");
        t.field.home(false);
        t.paint(300, 1.0);
        assert_eq!(t.field_scroll, 0.0);
        t.field.blur();
        t.paint(300, 1.0);
        assert_eq!(t.field_scroll, 0.0, "unfocused fields show the start");
    }

    #[test]
    fn markup_is_escaped() {
        let mut t = toolbar();
        t.field.set_text("<b>&amp;</b>");
        assert!(t.field_html().contains("&lt;b&gt;&amp;amp;&lt;/b&gt;"));
        t.field.set_text("");
        assert!(t.field_html().contains(PLACEHOLDER));
    }
}
