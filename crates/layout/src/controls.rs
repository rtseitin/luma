//! Form controls: boxes for `<input>`, `<select>` and `<textarea>`.
//!
//! Browsers draw these with platform widgets. Here each is an ordinary
//! block container (inline-level unless its `display` says otherwise)
//! whose appearance comes from the UA stylesheet and the page's CSS, with
//! its text added as a child:
//!
//! - Text fields show their `value` (bullets for passwords), or else
//!   their `placeholder` in grey. Without a `width` they are `size`
//!   characters wide (20 by default). The text is one unwrapped line,
//!   clipped, and centred vertically; the caret of a focused field sits
//!   after it.
//! - Buttons (`submit`, `reset`, `button`, `file`, `image`) show their
//!   label.
//! - Checkboxes and radio buttons show a check mark or a dot when
//!   `checked`.
//! - A `<select>` shows its selected option and an arrow; its options
//!   are not drawn.
//! - A `<textarea>` shows its text, wrapped, in a box of `cols` by `rows`
//!   characters unless sized by CSS.
//!
//! The values come from the DOM's attributes, which the browser updates
//! as the user types and clicks.

use std::sync::Arc;

use luma_dom::{Document, Element, NodeId};
use luma_style::{
    BorderStyle, BoxSizing, Color, ComputedStyle, Display, Edges, LengthPct, Overflow, Size,
    TransformFn, WhiteSpace,
};

use crate::box_tree::{BoxIdx, BoxTree, Kind, anonymous_style, is_block_display};

/// What kind of control an element is, for drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// A single-line text field (`text`, `password`, `email`, ...).
    Text,
    /// A push button.
    Button,
    /// A checkbox.
    Checkbox,
    /// A radio button.
    Radio,
    /// A drop-down list.
    Select,
    /// A multi-line text field.
    TextArea,
    /// `type=hidden`: never drawn.
    Hidden,
    /// Controls drawn as an empty box (`range`, `color`).
    Other,
}

/// Classify a form control element.
pub fn control_kind(el: &Element) -> Option<Control> {
    Some(match el.name.as_str() {
        "select" => Control::Select,
        "textarea" => Control::TextArea,
        "input" => match el
            .attr("type")
            .unwrap_or("text")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "hidden" => Control::Hidden,
            "checkbox" => Control::Checkbox,
            "radio" => Control::Radio,
            "submit" | "reset" | "button" | "file" | "image" => Control::Button,
            "range" | "color" => Control::Other,
            _ => Control::Text,
        },
        _ => return None,
    })
}

/// The text of the option a `<select>` shows: the first `selected`
/// option, else the first option.
pub fn selected_option(doc: &Document, select: NodeId) -> Option<NodeId> {
    let options: Vec<NodeId> = doc
        .descendants(select)
        .filter(|&n| doc.element(n).is_some_and(|e| e.name == "option"))
        .collect();
    options
        .iter()
        .copied()
        .find(|&o| doc.element(o).is_some_and(|e| e.has_attr("selected")))
        .or_else(|| options.first().copied())
}

fn px(v: f32) -> Size {
    Size::Length(LengthPct::Px(v))
}

impl BoxTree {
    /// The box of form control `el` (node `id`), not yet attached.
    pub(crate) fn push_control(
        &mut self,
        doc: &Document,
        id: NodeId,
        el: &Element,
        style: Arc<ComputedStyle>,
        focused: bool,
    ) -> BoxIdx {
        let kind = if is_block_display(style.display) {
            Kind::Block
        } else {
            Kind::InlineBlock
        };
        let control = control_kind(el).unwrap_or(Control::Other);
        let mut s = (*style).clone();
        // Controls are block containers whatever `display` says inside.
        if !matches!(s.display, Display::Block | Display::InlineBlock) {
            s.display = if kind == Kind::Block {
                Display::Block
            } else {
                Display::InlineBlock
            };
        }
        let em = s.font_size;
        let edges_h = |s: &ComputedStyle| match s.box_sizing {
            BoxSizing::BorderBox => {
                let p = |l: LengthPct| match l {
                    LengthPct::Px(v) => v,
                    _ => 0.0,
                };
                p(s.padding.left) + p(s.padding.right) + s.border_width.left + s.border_width.right
            }
            BoxSizing::ContentBox => 0.0,
        };
        let mut text: Option<(String, bool)> = None; // (text, is placeholder)
        let mut caret = false;
        let mut arrow = false;
        let mut center = false;
        let mut mark: Option<ComputedStyle> = None;
        match control {
            Control::Text => {
                let value = el.attr("value").unwrap_or("");
                let password = el
                    .attr("type")
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("password"));
                text = Some(if !value.is_empty() {
                    let shown = if password {
                        "\u{2022}".repeat(value.chars().count())
                    } else {
                        value.replace(['\n', '\r'], " ")
                    };
                    (shown, false)
                } else if let Some(p) = el.attr("placeholder").filter(|p| !p.is_empty() && !focused)
                {
                    (p.replace(['\n', '\r'], " "), true)
                } else {
                    // Keeps a line box, and so the field's height.
                    ("\u{200B}".to_owned(), false)
                });
                if s.width == Size::Auto {
                    let size = el
                        .attr("size")
                        .and_then(|v| v.trim().parse::<f32>().ok())
                        .filter(|v| *v >= 1.0)
                        .unwrap_or(20.0)
                        .min(1000.0);
                    s.width = px(size * em * 0.553 + edges_h(&s));
                }
                s.white_space = WhiteSpace::Pre;
                s.overflow_x = Overflow::Hidden;
                s.overflow_y = Overflow::Hidden;
                caret = focused;
                center = true;
            }
            Control::Button => {
                let ty = el.attr("type").unwrap_or("").trim().to_ascii_lowercase();
                let label = match (el.attr("value"), ty.as_str()) {
                    (_, "file") => "Choose File".to_owned(),
                    (_, "image") => el.attr("alt").unwrap_or("Submit").to_owned(),
                    (Some(v), _) => v.to_owned(),
                    (None, "submit") => "Submit".to_owned(),
                    (None, "reset") => "Reset".to_owned(),
                    (None, _) => String::new(),
                };
                text = Some(if label.is_empty() {
                    ("\u{200B}".to_owned(), false)
                } else {
                    (label, false)
                });
                s.white_space = WhiteSpace::Pre;
                center = true;
            }
            Control::Checkbox | Control::Radio => {
                if el.has_attr("checked") && !s.appearance_none {
                    let mut m = anonymous_style(&s);
                    if control == Control::Radio {
                        // A dot in the middle.
                        m.width = px(7.0);
                        m.height = px(7.0);
                        m.margin = Edges::all(px(2.0));
                        m.background_color = Color::rgb(0, 117, 255);
                        let half = luma_style::Radius {
                            h: LengthPct::Percent(50.0),
                            v: LengthPct::Percent(50.0),
                        };
                        m.border_radius = luma_style::Corners::all(half);
                    } else {
                        // A check mark: two borders of a small box, turned.
                        m.width = px(3.0);
                        m.height = px(6.0);
                        m.margin = Edges {
                            top: px(0.5),
                            right: px(0.0),
                            bottom: px(0.0),
                            left: px(3.0),
                        };
                        m.border_width = Edges {
                            top: 0.0,
                            right: 2.0,
                            bottom: 2.0,
                            left: 0.0,
                        };
                        m.border_style = Edges::all(BorderStyle::Solid);
                        m.border_color = Edges::all(Color::rgb(255, 255, 255));
                        m.transform =
                            Arc::new(vec![TransformFn::Rotate(std::f32::consts::FRAC_PI_4)]);
                    }
                    mark = Some(m);
                }
            }
            Control::Select => {
                let label = selected_option(doc, id)
                    .map(|o| {
                        doc.element(o)
                            .and_then(|e| e.attr("label"))
                            .map(str::to_owned)
                            .unwrap_or_else(|| doc.text_content(o))
                    })
                    .unwrap_or_default();
                let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
                text = Some((
                    if label.is_empty() {
                        "\u{200B}".to_owned()
                    } else {
                        label
                    },
                    false,
                ));
                arrow = !s.appearance_none;
                s.white_space = WhiteSpace::Pre;
                s.overflow_x = Overflow::Hidden;
                s.overflow_y = Overflow::Hidden;
                center = true;
            }
            Control::TextArea => {
                let content = doc.text_content(id);
                let content = content.strip_prefix('\n').unwrap_or(&content);
                text = Some(if !content.is_empty() {
                    (content.to_owned(), false)
                } else if let Some(p) = el.attr("placeholder").filter(|p| !p.is_empty() && !focused)
                {
                    (p.to_owned(), true)
                } else {
                    ("\u{200B}".to_owned(), false)
                });
                let number = |name: &str, default: f32| {
                    el.attr(name)
                        .and_then(|v| v.trim().parse::<f32>().ok())
                        .filter(|v| *v >= 1.0)
                        .unwrap_or(default)
                        .min(1000.0)
                };
                if s.width == Size::Auto {
                    s.width = px(number("cols", 20.0) * em * 0.6 + edges_h(&s));
                }
                if s.height == Size::Auto {
                    s.height = px(number("rows", 2.0) * em * 1.2);
                }
                if matches!(s.white_space, WhiteSpace::Normal | WhiteSpace::Nowrap) {
                    s.white_space = WhiteSpace::PreWrap;
                }
                s.overflow_x = Overflow::Hidden;
                s.overflow_y = Overflow::Hidden;
                caret = focused;
            }
            Control::Hidden => {}
            Control::Other => {
                if s.width == Size::Auto {
                    s.width = px(
                        if el
                            .attr("type")
                            .is_some_and(|t| t.eq_ignore_ascii_case("color"))
                        {
                            44.0
                        } else {
                            129.0
                        },
                    );
                }
                if s.height == Size::Auto {
                    s.height = px(16.0);
                }
            }
        }
        let s = Arc::new(s);
        let idx = self.push(kind, Some(id), s.clone());
        self.nodes[idx].center = center;
        if let Some((text, placeholder)) = text {
            let text_style = if placeholder {
                Arc::new(ComputedStyle {
                    color: Color::rgb(117, 117, 117),
                    ..(*s).clone()
                })
            } else {
                s.clone()
            };
            let t = self.push(Kind::Text(text), Some(id), text_style);
            self.nodes[idx].children.push(t);
        }
        if caret {
            let mut c = anonymous_style(&s);
            c.display = Display::InlineBlock;
            c.width = px(1.0);
            c.height = px((em * 1.0).round().max(1.0));
            c.background_color = s.color;
            let c = self.push(Kind::InlineBlock, None, Arc::new(c));
            self.nodes[idx].children.push(c);
        }
        if arrow {
            // A small downward triangle after the label.
            let mut a = anonymous_style(&s);
            a.display = Display::InlineBlock;
            a.width = px(0.0);
            a.height = px(0.0);
            a.margin.left = px(6.0);
            a.border_width = Edges {
                top: 5.0,
                right: 4.0,
                bottom: 0.0,
                left: 4.0,
            };
            a.border_style = Edges::all(BorderStyle::Solid);
            a.border_color = Edges {
                top: s.color,
                right: Color::TRANSPARENT,
                bottom: Color::TRANSPARENT,
                left: Color::TRANSPARENT,
            };
            a.vertical_align = luma_style::VerticalAlign::Middle;
            let a = self.push(Kind::InlineBlock, None, Arc::new(a));
            self.nodes[idx].children.push(a);
        }
        if let Some(m) = mark {
            let m = self.push(Kind::Block, None, Arc::new(m));
            self.nodes[idx].children.push(m);
        }
        idx
    }
}
