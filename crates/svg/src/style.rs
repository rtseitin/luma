//! SVG property values and their cascade.
//!
//! Supported properties: `fill`, `fill-opacity`, `fill-rule`, `stroke`,
//! `stroke-width`, `stroke-opacity`, `stroke-linecap`, `stroke-linejoin`,
//! `stroke-miterlimit`, `stroke-dasharray`, `stroke-dashoffset`,
//! `opacity`, `display`, `visibility`, `color`, `clip-path`, `clip-rule`,
//! `stop-color`, `stop-opacity`, and `transform` (which SVG 2 makes a
//! presentation attribute, so CSS can override it) ([SVG 2 property
//! index][props]). `currentColor` stays a keyword through inheritance and
//! is resolved against each element's own `color` where it is used.
//!
//! Cascade, lowest precedence first: presentation attributes; style rules
//! (the page's stylesheets for inline SVG, then the SVG's own `<style>`
//! elements) by specificity and source order; the `style` attribute; then
//! `!important` rules and `!important` in the `style` attribute. `@media`
//! blocks are skipped. Values are parsed with `luma-css`.
//!
//! [props]: https://www.w3.org/TR/SVG2/propidx.html

use std::sync::Arc;

use luma_css::{ColorValue, ComponentValue, MediaQuery, Rule, Selector, Specificity, Stylesheet};
use luma_dom::{Document, NodeId};
use luma_style::{MediaEnvironment, matches_selector, media_matches_in};

pub use luma_css::Color;

use crate::geometry::{Length, parse_length};

/// The properties this crate understands.
pub(crate) const PROPERTIES: &[&str] = &[
    "fill",
    "fill-opacity",
    "fill-rule",
    "stroke",
    "stroke-width",
    "stroke-opacity",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-dasharray",
    "stroke-dashoffset",
    "opacity",
    "display",
    "visibility",
    "color",
    "clip-path",
    "clip-rule",
    "stop-color",
    "stop-opacity",
    "transform",
    "font-size",
    "font-family",
    "font-weight",
    "font-style",
    "font",
    "text-anchor",
    "marker",
    "marker-start",
    "marker-mid",
    "marker-end",
    "mask",
    "filter",
    "image-rendering",
];

/// `text-anchor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAnchor {
    /// `start`
    Start,
    /// `middle`
    Middle,
    /// `end`
    End,
}

/// A colour that may be `currentColor`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ColorRef {
    /// A concrete colour.
    Color(Color),
    /// `currentColor`: the `color` property of the element using it.
    Current,
}

impl ColorRef {
    /// The concrete colour, given the using element's `color`.
    pub fn resolve(self, current: Color) -> Color {
        match self {
            ColorRef::Color(c) => c,
            ColorRef::Current => current,
        }
    }
}

/// A fill or stroke paint.
#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    /// Nothing is painted.
    None,
    /// A solid colour.
    Solid(ColorRef),
    /// A paint server (`url(#id)`), with what to use if it is missing or
    /// unusable.
    Server {
        /// The referenced element id, or `None` for a reference to another
        /// document, which is never loaded and so never resolves.
        id: Option<String>,
        /// The fallback: `None` means nothing is painted.
        fallback: Option<ColorRef>,
    },
}

/// `fill-rule` / `clip-rule`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillRule {
    /// `nonzero`
    NonZero,
    /// `evenodd`
    EvenOdd,
}

/// `stroke-linecap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineCap {
    /// `butt`
    Butt,
    /// `round`
    Round,
    /// `square`
    Square,
}

/// `stroke-linejoin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineJoin {
    /// `miter` (and `miter-clip`/`arcs`, approximated)
    Miter,
    /// `round`
    Round,
    /// `bevel`
    Bevel,
}

/// Computed values of the supported properties for one element.
#[derive(Debug, Clone, PartialEq)]
pub struct SvgStyle {
    /// `fill`
    pub fill: Paint,
    /// `fill-opacity`, 0–1.
    pub fill_opacity: f32,
    /// `fill-rule`
    pub fill_rule: FillRule,
    /// `stroke`
    pub stroke: Paint,
    /// `stroke-width`
    pub stroke_width: Length,
    /// `stroke-opacity`, 0–1.
    pub stroke_opacity: f32,
    /// `stroke-linecap`
    pub linecap: LineCap,
    /// `stroke-linejoin`
    pub linejoin: LineJoin,
    /// `stroke-miterlimit`, at least 1.
    pub miterlimit: f32,
    /// `stroke-dasharray`, already doubled to an even length; `None` for
    /// solid strokes.
    pub dasharray: Option<Vec<Length>>,
    /// `stroke-dashoffset`
    pub dashoffset: Length,
    /// `opacity`, 0–1 (not inherited).
    pub opacity: f32,
    /// `display: none` (not inherited, but removes the whole subtree).
    pub display_none: bool,
    /// `visibility: hidden` or `collapse`.
    pub hidden: bool,
    /// `color`, for `currentColor`.
    pub color: Color,
    /// `clip-path: url(#id)` (not inherited).
    pub clip_path: Option<String>,
    /// `clip-rule`
    pub clip_rule: FillRule,
    /// `stop-color` (not inherited).
    pub stop_color: ColorRef,
    /// `stop-opacity`, 0–1 (not inherited).
    pub stop_opacity: f32,
    /// `transform`, as written (not inherited).
    pub transform: Option<String>,
    /// `font-size`, in user units.
    pub font_size: f32,
    /// `font-family`, in order of preference.
    pub font_family: Vec<String>,
    /// `font-weight`, 1–1000.
    pub font_weight: u16,
    /// `font-style: italic` or `oblique`.
    pub italic: bool,
    /// `text-anchor`
    pub text_anchor: TextAnchor,
    /// `marker-start`, `marker-mid` and `marker-end`: `#id`s.
    pub markers: [Option<String>; 3],
    /// `mask: url(#id)` (not inherited).
    pub mask: Option<String>,
    /// `filter: url(#id)` (not inherited).
    pub filter: Option<String>,
    /// `image-rendering: pixelated` (or `crisp-edges`, `optimizeSpeed`).
    pub pixelated: bool,
}

impl SvgStyle {
    /// Initial values, with `color` (for `currentColor`) set to `color`.
    pub fn initial(color: Color) -> Self {
        SvgStyle {
            fill: Paint::Solid(ColorRef::Color(Color::BLACK)),
            fill_opacity: 1.0,
            fill_rule: FillRule::NonZero,
            stroke: Paint::None,
            stroke_width: Length::Px(1.0),
            stroke_opacity: 1.0,
            linecap: LineCap::Butt,
            linejoin: LineJoin::Miter,
            miterlimit: 4.0,
            dasharray: None,
            dashoffset: Length::Px(0.0),
            opacity: 1.0,
            display_none: false,
            hidden: false,
            color,
            clip_path: None,
            clip_rule: FillRule::NonZero,
            stop_color: ColorRef::Color(Color::BLACK),
            stop_opacity: 1.0,
            transform: None,
            font_size: 16.0,
            font_family: vec!["serif".to_owned()],
            font_weight: 400,
            italic: false,
            text_anchor: TextAnchor::Start,
            markers: [None, None, None],
            mask: None,
            filter: None,
            pixelated: false,
        }
    }

    /// The style a child starts from: inherited properties copied, the rest
    /// initial.
    fn inherit(&self) -> Self {
        SvgStyle {
            opacity: 1.0,
            display_none: false,
            clip_path: None,
            stop_color: ColorRef::Color(Color::BLACK),
            stop_opacity: 1.0,
            transform: None,
            mask: None,
            filter: None,
            ..self.clone()
        }
    }
}

/// One rule's worth of declarations for supported properties.
#[derive(Clone)]
struct FlatRule {
    selectors: Vec<Selector>,
    /// The cascade layer, by first appearance; unlayered rules come last.
    layer: usize,
    order: u32,
    decls: Vec<(String, String, bool)>,
}

/// Style rules flattened for matching, in cascade order.
#[derive(Clone)]
pub struct Rules {
    /// Shared: a page's drawings differ only in `vars`.
    rules: Arc<Vec<FlatRule>>,
    /// Full names of the cascade layers, in order of appearance.
    layers: Vec<String>,
    /// Custom property values for `var()` in the cascaded values (from the
    /// host page's styles); empty when the SVG stands alone.
    vars: std::collections::HashMap<String, String>,
}

impl Rules {
    /// Rules from `sheets` (in order), keeping only declarations of
    /// supported properties. Rules with none are dropped up front, which
    /// keeps large page stylesheets cheap to match.
    /// `@media` rules are left out: see [`Rules::for_page`].
    pub fn new(sheets: &[Stylesheet]) -> Rules {
        Rules::for_page(sheets, None)
    }

    /// [`Rules::new`] with the `@media` rules that apply in `media`.
    // shortcut: `@container` rules are left out, until a drawing needs them
    pub fn for_page(sheets: &[Stylesheet], media: Option<&MediaEnvironment>) -> Rules {
        let mut rules = Rules {
            rules: Arc::default(),
            layers: Vec::new(),
            vars: std::collections::HashMap::new(),
        };
        for sheet in sheets {
            rules.add(&sheet.rules, "", media);
        }
        rules
    }

    /// Use `vars` (custom property name, with its `--`, to value) for
    /// `var()` references.
    pub fn set_vars(&mut self, vars: std::collections::HashMap<String, String>) {
        self.vars = vars;
    }

    /// The custom properties these rules' declarations refer to.
    pub fn referenced_vars(&self) -> Vec<String> {
        let mut out = Vec::new();
        for rule in self.rules.iter() {
            for (_, value, _) in &rule.decls {
                collect_var_names(value, &mut out);
            }
        }
        out
    }

    /// Add the rules of `sheets`, which come later in the cascade.
    pub fn extend(&mut self, sheets: &[Stylesheet]) {
        for sheet in sheets {
            self.add(&sheet.rules, "", None);
        }
    }

    /// The place of layer `name` in the cascade; unlayered is last.
    fn layer(&mut self, name: &str) -> usize {
        if name.is_empty() {
            return usize::MAX;
        }
        let known = self.layers.iter().position(|l| l == name);
        known.unwrap_or_else(|| {
            self.layers.push(name.to_owned());
            self.layers.len() - 1
        })
    }

    fn add(&mut self, rules: &[Rule], layer: &str, media: Option<&MediaEnvironment>) {
        let shown = |q: &MediaQuery| media.is_some_and(|env| media_matches_in(q, env));
        for rule in rules {
            let sr = match rule {
                Rule::Style(sr) => sr,
                Rule::Media(m) if m.queries.iter().any(shown) => {
                    self.add(&m.rules, layer, media);
                    continue;
                }
                Rule::Supports(s) if luma_style::supports(&s.condition) => {
                    self.add(&s.rules, layer, media);
                    continue;
                }
                Rule::Layer(l) => {
                    let name = match &l.name {
                        Some(name) => format!("{layer}.{}", name.join(".")),
                        None => format!("{layer}.({})", self.layers.len()),
                    };
                    self.layer(&name);
                    self.add(&l.rules, &name, media);
                    continue;
                }
                Rule::LayerStatement(names) => {
                    for name in names {
                        self.layer(&format!("{layer}.{}", name.join(".")));
                    }
                    continue;
                }
                _ => continue,
            };
            let decls: Vec<_> = sr
                .declarations
                .iter()
                .filter(|d| PROPERTIES.contains(&d.name.as_str()))
                .map(|d| (d.name.clone(), css_text(&d.value), d.important))
                .collect();
            if !decls.is_empty() {
                let layer = self.layer(layer);
                let order = self.rules.len() as u32;
                Arc::make_mut(&mut self.rules).push(FlatRule {
                    selectors: sr.selectors.clone(),
                    layer,
                    order,
                    decls,
                });
            }
        }
    }
}

/// Add the names of the custom properties `value` refers to with `var()`.
pub fn collect_var_names(value: &str, out: &mut Vec<String>) {
    let mut rest = value;
    while let Some(at) = rest.find("var(") {
        rest = &rest[at + 4..];
        let name: String = rest
            .trim_start()
            .chars()
            .take_while(|c| !matches!(c, ',' | ')') && !c.is_whitespace())
            .collect();
        if name.starts_with("--") && !out.contains(&name) {
            out.push(name);
        }
    }
}

/// `value` with each `var(--name[, fallback])` replaced from `vars`, or
/// `None` if one is undefined and has no fallback (the value is then
/// invalid). Nested `var()`s in values and fallbacks are replaced too, a
/// few levels deep.
fn substitute_vars(
    value: &str,
    vars: &std::collections::HashMap<String, String>,
    depth: usize,
) -> Option<String> {
    if !value.contains("var(") {
        return Some(value.to_owned());
    }
    if depth > 8 {
        return None;
    }
    let mut out = String::new();
    let mut rest = value;
    while let Some(at) = rest.find("var(") {
        out.push_str(&rest[..at]);
        let inner_start = at + 4;
        // The matching `)`.
        let mut level = 1;
        let mut end = None;
        for (i, c) in rest[inner_start..].char_indices() {
            match c {
                '(' => level += 1,
                ')' => {
                    level -= 1;
                    if level == 0 {
                        end = Some(inner_start + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = end?;
        let inner = &rest[inner_start..end];
        let (name, fallback) = match inner.find(',') {
            Some(c) => (inner[..c].trim(), Some(inner[c + 1..].trim())),
            None => (inner.trim(), None),
        };
        let replacement = match vars.get(name) {
            Some(v) => v.clone(),
            None => fallback?.to_owned(),
        };
        out.push_str(&substitute_vars(&replacement, vars, depth + 1)?);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// Serialise component values to text the string parsers accept.
fn css_text(values: &[ComponentValue]) -> String {
    let mut out = String::new();
    for (i, v) in values.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        v.to_css(&mut out);
    }
    out
}

/// The cascaded (specified) value of each supported property of `id`.
fn cascaded(doc: &Document, id: NodeId, rules: &Rules) -> Vec<(&'static str, String)> {
    // (precedence, specificity, order, property index, value)
    let mut matched: Vec<(u8, usize, Specificity, u32, usize, String)> = Vec::new();
    let Some(el) = doc.element(id) else {
        return Vec::new();
    };
    for attr in &el.attrs {
        if let Some(p) = PROPERTIES.iter().position(|&p| p == attr.name) {
            matched.push((0, 0, Specificity::default(), 0, p, attr.value.clone()));
        }
    }
    for rule in rules.rules.iter() {
        let Some(spec) = rule
            .selectors
            .iter()
            .filter(|s| matches_selector(doc, id, s))
            .map(|s| s.specificity)
            .max()
        else {
            continue;
        };
        for (name, value, important) in &rule.decls {
            if let Some(p) = PROPERTIES.iter().position(|&q| q == name) {
                matched.push((
                    if *important { 3 } else { 1 },
                    // Importance reverses the layers.
                    if *important {
                        usize::MAX - rule.layer
                    } else {
                        rule.layer
                    },
                    spec,
                    rule.order,
                    p,
                    value.clone(),
                ));
            }
        }
    }
    if let Some(style) = el.attr("style") {
        for (i, d) in luma_css::parse_declaration_list(style).iter().enumerate() {
            if let Some(p) = PROPERTIES.iter().position(|&q| q == d.name) {
                let prec = if d.important { 4 } else { 2 };
                matched.push((
                    prec,
                    0,
                    Specificity::default(),
                    i as u32,
                    p,
                    css_text(&d.value),
                ));
            }
        }
    }
    matched.sort_by_key(|m| (m.0, m.1, m.2, m.3));
    let mut out: Vec<(&'static str, String)> = Vec::new();
    for (_, _, _, _, p, value) in matched {
        // A value whose `var()` can't be resolved is invalid at
        // computed-value time: the property is unset.
        let Some(value) = substitute_vars(&value, &rules.vars, 0) else {
            continue;
        };
        let name = PROPERTIES[p];
        match out.iter_mut().find(|(n, _)| *n == name) {
            Some(slot) => slot.1 = value,
            None => out.push((name, value)),
        }
    }
    out
}

/// Compute the style of `id` given its parent's computed style.
pub fn compute(doc: &Document, id: NodeId, rules: &Rules, parent: &SvgStyle) -> SvgStyle {
    let mut s = parent.inherit();
    let specified = cascaded(doc, id, rules);
    // `color` first: `currentColor` in the other properties refers to it.
    if let Some((_, v)) = specified.iter().find(|(n, _)| *n == "color") {
        if is_inherit(v) {
            s.color = parent.color;
        } else if let Some(c) = parse_color(v, parent.color) {
            s.color = c;
        }
    }
    for (name, value) in &specified {
        let v = value.trim();
        if is_inherit(v) {
            inherit_one(&mut s, parent, name);
            continue;
        }
        match *name {
            "fill" => set(&mut s.fill, parse_paint(v)),
            "stroke" => set(&mut s.stroke, parse_paint(v)),
            "fill-opacity" => set(&mut s.fill_opacity, parse_opacity(v)),
            "stroke-opacity" => set(&mut s.stroke_opacity, parse_opacity(v)),
            "opacity" => set(&mut s.opacity, parse_opacity(v)),
            "stop-opacity" => set(&mut s.stop_opacity, parse_opacity(v)),
            "fill-rule" => set(&mut s.fill_rule, parse_rule(v)),
            "clip-rule" => set(&mut s.clip_rule, parse_rule(v)),
            // A negative width is an error that disables the stroke.
            "stroke-width" => set(
                &mut s.stroke_width,
                parse_length(v).map(|l| if non_negative(l) { l } else { Length::Px(0.0) }),
            ),
            "stroke-dashoffset" => set(&mut s.dashoffset, parse_length(v)),
            "stroke-miterlimit" => set(
                &mut s.miterlimit,
                v.parse::<f32>().ok().filter(|m| m.is_finite() && *m >= 1.0),
            ),
            "stroke-linecap" => set(
                &mut s.linecap,
                match v {
                    "butt" => Some(LineCap::Butt),
                    "round" => Some(LineCap::Round),
                    "square" => Some(LineCap::Square),
                    _ => None,
                },
            ),
            "stroke-linejoin" => set(
                &mut s.linejoin,
                match v {
                    "miter" | "miter-clip" | "arcs" => Some(LineJoin::Miter),
                    "round" => Some(LineJoin::Round),
                    "bevel" => Some(LineJoin::Bevel),
                    _ => None,
                },
            ),
            "stroke-dasharray" => {
                if let Some(d) = parse_dasharray(v) {
                    s.dasharray = d;
                }
            }
            "display" => s.display_none = v == "none",
            "visibility" => {
                s.hidden = match v {
                    "hidden" | "collapse" => true,
                    "visible" => false,
                    _ => s.hidden,
                }
            }
            "clip-path" => {
                s.clip_path = match v {
                    "none" => None,
                    _ => parse_url(v).and_then(|(id, _)| id),
                }
            }
            "stop-color" => set(&mut s.stop_color, parse_color_ref(v)),
            "transform" => s.transform = Some(v.to_owned()),
            "font-size" => set(&mut s.font_size, parse_font_size(v, parent.font_size)),
            "font-family" => set(&mut s.font_family, parse_family(v)),
            "font-weight" => set(&mut s.font_weight, parse_weight(v, parent.font_weight)),
            "font-style" => match v {
                "normal" => s.italic = false,
                "italic" | "oblique" => s.italic = true,
                _ => {}
            },
            "font" => {
                // `[style] [weight] size[/line-height] family`.
                let words: Vec<&str> = v.split_whitespace().collect();
                if let Some(i) = words.iter().position(|w| {
                    parse_font_size(w.split('/').next().unwrap_or(w), parent.font_size).is_some()
                }) {
                    for w in &words[..i] {
                        match *w {
                            "italic" | "oblique" => s.italic = true,
                            w => set(&mut s.font_weight, parse_weight(w, parent.font_weight)),
                        }
                    }
                    set(
                        &mut s.font_size,
                        parse_font_size(words[i].split('/').next().unwrap_or(""), parent.font_size),
                    );
                    set(&mut s.font_family, parse_family(&words[i + 1..].join(" ")));
                }
            }
            "text-anchor" => {
                s.text_anchor = match v {
                    "middle" => TextAnchor::Middle,
                    "end" => TextAnchor::End,
                    "start" => TextAnchor::Start,
                    _ => s.text_anchor,
                }
            }
            "marker" | "marker-start" | "marker-mid" | "marker-end" => {
                let value = match v {
                    "none" => None,
                    _ => parse_url(v).and_then(|(id, _)| id),
                };
                let slots: &[usize] = match *name {
                    "marker" => &[0, 1, 2],
                    "marker-start" => &[0],
                    "marker-mid" => &[1],
                    _ => &[2],
                };
                for &i in slots {
                    s.markers[i] = value.clone();
                }
            }
            "mask" => {
                s.mask = match v {
                    "none" => None,
                    _ => parse_url(v).and_then(|(id, _)| id),
                }
            }
            "image-rendering" => {
                s.pixelated = matches!(v, "pixelated" | "crisp-edges" | "optimizeSpeed")
            }
            "filter" => {
                s.filter = match v {
                    "none" => None,
                    _ => parse_url(v).and_then(|(id, _)| id),
                }
            }
            _ => {} // `color` was handled above.
        }
    }
    s
}

/// A `font-size`: a length (`em` and `%` of the parent's) or keyword.
fn parse_font_size(v: &str, parent: f32) -> Option<f32> {
    let v = v.trim();
    let keyword = match v {
        "xx-small" => Some(9.0),
        "x-small" => Some(10.0),
        "small" => Some(13.0),
        "medium" => Some(16.0),
        "large" => Some(18.0),
        "x-large" => Some(24.0),
        "xx-large" => Some(32.0),
        "smaller" => Some(parent / 1.2),
        "larger" => Some(parent * 1.2),
        _ => None,
    };
    if keyword.is_some() {
        return keyword;
    }
    let px = if let Some(n) = v.strip_suffix("em").filter(|n| !n.ends_with('r')) {
        n.trim().parse::<f32>().ok()? * parent
    } else if let Some(n) = v.strip_suffix('%') {
        n.trim().parse::<f32>().ok()? * parent / 100.0
    } else {
        match parse_length(v)? {
            Length::Px(px) => px,
            Length::Percent(p) => p * parent / 100.0,
        }
    };
    (px.is_finite() && px >= 0.0).then_some(px.min(10_000.0))
}

/// A `font-family` list.
fn parse_family(v: &str) -> Option<Vec<String>> {
    let families: Vec<String> = v
        .split(',')
        .map(|f| f.trim().trim_matches(|c| c == '"' || c == '\'').to_owned())
        .filter(|f| !f.is_empty())
        .collect();
    (!families.is_empty()).then_some(families)
}

/// A `font-weight`.
fn parse_weight(v: &str, parent: u16) -> Option<u16> {
    Some(match v.trim() {
        "normal" => 400,
        "bold" => 700,
        "bolder" => (parent + 300).min(900),
        "lighter" => parent.saturating_sub(300).max(100),
        n => n
            .parse::<f32>()
            .ok()
            .filter(|w| (1.0..=1000.0).contains(w))? as u16,
    })
}

fn set<T>(slot: &mut T, value: Option<T>) {
    if let Some(v) = value {
        *slot = v;
    }
}

fn is_inherit(v: &str) -> bool {
    v.trim().eq_ignore_ascii_case("inherit")
}

fn inherit_one(s: &mut SvgStyle, parent: &SvgStyle, name: &str) {
    match name {
        "opacity" => s.opacity = parent.opacity,
        "display" => s.display_none = parent.display_none,
        "clip-path" => s.clip_path = parent.clip_path.clone(),
        "stop-color" => s.stop_color = parent.stop_color,
        "stop-opacity" => s.stop_opacity = parent.stop_opacity,
        "transform" => s.transform = parent.transform.clone(),
        "mask" => s.mask = parent.mask.clone(),
        "filter" => s.filter = parent.filter.clone(),
        // The rest are inherited already.
        _ => {}
    }
}

fn non_negative(l: Length) -> bool {
    match l {
        Length::Px(v) | Length::Percent(v) => v >= 0.0,
    }
}

/// The first value of a CSS declaration made from `s`.
fn css_values(s: &str) -> Vec<ComponentValue> {
    luma_css::parse_declaration_list(&format!("v: {s}"))
        .into_iter()
        .next()
        .map(|d| d.value)
        .unwrap_or_default()
}

/// A colour, with `currentColor` resolving to `current`.
pub fn parse_color(s: &str, current: Color) -> Option<Color> {
    match css_values(s).as_slice() {
        [v] => match Color::parse(v)? {
            ColorValue::Color(c) => Some(c),
            ColorValue::CurrentColor => Some(current),
        },
        _ => None,
    }
}

/// `url(…)` (quoted or not) and whatever follows it. The id is `Some`
/// only for same-document `#id` references.
fn parse_url(s: &str) -> Option<(Option<String>, &str)> {
    let s = s.trim();
    let inner = s.strip_prefix("url(")?;
    let close = inner.find(')')?;
    let target = inner[..close]
        .trim()
        .trim_matches(|c| c == '"' || c == '\'');
    let id = target
        .strip_prefix('#')
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    Some((id, inner[close + 1..].trim()))
}

/// A colour or `currentColor`.
fn parse_color_ref(s: &str) -> Option<ColorRef> {
    if s.trim().eq_ignore_ascii_case("currentcolor") {
        return Some(ColorRef::Current);
    }
    parse_color(s, Color::BLACK).map(ColorRef::Color)
}

fn parse_paint(s: &str) -> Option<Paint> {
    if s.eq_ignore_ascii_case("none") {
        return Some(Paint::None);
    }
    if let Some((id, rest)) = parse_url(s) {
        let fallback = match rest {
            "" | "none" => None,
            c => Some(parse_color_ref(c)?),
        };
        return Some(Paint::Server { id, fallback });
    }
    parse_color_ref(s).map(Paint::Solid)
}

fn parse_opacity(s: &str) -> Option<f32> {
    let v = match s.strip_suffix('%') {
        Some(p) => p.trim().parse::<f32>().ok()? / 100.0,
        None => s.parse::<f32>().ok()?,
    };
    v.is_finite().then(|| v.clamp(0.0, 1.0))
}

fn parse_rule(s: &str) -> Option<FillRule> {
    match s {
        "nonzero" => Some(FillRule::NonZero),
        "evenodd" => Some(FillRule::EvenOdd),
        _ => None,
    }
}

/// `none` or a list of non-negative lengths; an odd list repeats once to
/// make it even, and an all-zero list is solid. `None` if invalid.
fn parse_dasharray(s: &str) -> Option<Option<Vec<Length>>> {
    if s == "none" {
        return Some(None);
    }
    let parts: Vec<Length> = s
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|p| !p.is_empty())
        .map(|p| parse_length(p).filter(|l| non_negative(*l)))
        .collect::<Option<_>>()?;
    if parts.is_empty() {
        return None;
    }
    let all_zero = parts
        .iter()
        .all(|l| matches!(l, Length::Px(v) | Length::Percent(v) if *v == 0.0));
    if all_zero {
        return Some(None);
    }
    let mut out = parts.clone();
    if out.len() % 2 == 1 {
        out.extend(parts);
    }
    Some(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Color = Color::rgb(255, 0, 0);
    const BLUE: Color = Color::rgb(0, 0, 255);

    /// Compute styles down the tree to the first element with `id`.
    fn style_of(doc: &Document, sheets: &[Stylesheet], id: &str, color: Color) -> SvgStyle {
        let rules = Rules::new(sheets);
        let target = doc
            .descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some(id)))
            .unwrap();
        let mut chain: Vec<NodeId> = doc
            .ancestors(target)
            .filter(|&a| doc.element(a).is_some())
            .collect();
        chain.reverse();
        chain.push(target);
        let mut style = SvgStyle::initial(color);
        for n in chain {
            style = compute(doc, n, &rules, &style);
        }
        style
    }

    fn xml(src: &str) -> Document {
        crate::xml::parse_xml(src).unwrap()
    }

    fn own_sheets(doc: &Document) -> Vec<Stylesheet> {
        doc.descendants(doc.root())
            .filter(|&n| doc.element(n).is_some_and(|e| e.name == "style"))
            .map(|n| luma_css::parse_stylesheet(&doc.text_content(n)))
            .collect()
    }

    #[test]
    fn initial_values() {
        let doc = xml("<svg id='s'/>");
        let s = style_of(&doc, &[], "s", BLUE);
        assert_eq!(s.fill, Paint::Solid(ColorRef::Color(Color::BLACK)));
        assert_eq!(s.stroke, Paint::None);
        assert_eq!(s.stroke_width, Length::Px(1.0));
        assert_eq!(s.color, BLUE);
    }

    #[test]
    fn cascade_order() {
        let doc = xml(
            "<svg><style>#a { fill: blue } rect { fill: green; stroke: red !important }</style>\
             <rect id='a' fill='yellow' stroke='blue' style='fill: red'/>\
             <rect id='b' fill='yellow'/>\
             <rect id='c' fill='yellow' style='stroke: green !important'/></svg>",
        );
        let sheets = own_sheets(&doc);
        // The style attribute beats rules, which beat the attribute.
        assert_eq!(
            style_of(&doc, &sheets, "a", RED).fill,
            Paint::Solid(ColorRef::Color(RED))
        );
        // A rule beats a presentation attribute.
        assert_eq!(
            style_of(&doc, &sheets, "b", RED).fill,
            Paint::Solid(ColorRef::Color(Color::rgb(0, 128, 0)))
        );
        // !important in a rule beats a normal style attribute value and
        // the attribute; !important in style beats !important in rules.
        assert_eq!(
            style_of(&doc, &sheets, "a", RED).stroke,
            Paint::Solid(ColorRef::Color(RED))
        );
        assert_eq!(
            style_of(&doc, &sheets, "c", RED).stroke,
            Paint::Solid(ColorRef::Color(Color::rgb(0, 128, 0)))
        );
    }

    #[test]
    fn inheritance_and_current_color() {
        let doc = xml(
            "<svg><g fill='currentColor' stroke='red' opacity='0.5' color='blue'>\
             <rect id='r'/><g color='red'><rect id='r2' fill='currentColor'/></g></g></svg>",
        );
        // `currentColor` inherits as a keyword and resolves against the
        // `color` of the element that uses it.
        let r = style_of(&doc, &[], "r", Color::BLACK);
        assert_eq!(r.fill, Paint::Solid(ColorRef::Current));
        assert_eq!(r.color, BLUE);
        assert_eq!(r.stroke, Paint::Solid(ColorRef::Color(RED)));
        assert_eq!(r.opacity, 1.0, "opacity does not inherit");
        let r2 = style_of(&doc, &[], "r2", Color::BLACK);
        assert_eq!(
            (r2.fill.clone(), r2.color),
            (Paint::Solid(ColorRef::Current), RED)
        );
        // The host colour reaches the root.
        let doc = xml("<svg><path id='p' fill='currentColor'/></svg>");
        assert_eq!(style_of(&doc, &[], "p", RED).color, RED);
    }

    #[test]
    fn page_stylesheets_style_inline_svg() {
        let doc = luma_html::parse("<p class=note><svg class=icon><path id=p d='M0 0'/></svg></p>");
        let sheet = luma_css::parse_stylesheet(
            "p { color: red } .note .icon path { fill: blue; stroke-width: 3 } div { fill: red }",
        );
        let s = style_of(&doc, &[sheet], "p", Color::BLACK);
        assert_eq!(s.fill, Paint::Solid(ColorRef::Color(BLUE)));
        assert_eq!(s.stroke_width, Length::Px(3.0));
    }

    #[test]
    fn paint_values() {
        assert_eq!(parse_paint("none"), Some(Paint::None));
        assert_eq!(
            parse_paint("#f00"),
            Some(Paint::Solid(ColorRef::Color(RED)))
        );
        assert_eq!(
            parse_paint("rgb(0, 0, 255)"),
            Some(Paint::Solid(ColorRef::Color(BLUE)))
        );
        assert_eq!(
            parse_paint("currentColor"),
            Some(Paint::Solid(ColorRef::Current))
        );
        assert_eq!(
            parse_paint("url(#g)"),
            Some(Paint::Server {
                id: Some("g".into()),
                fallback: None
            })
        );
        assert_eq!(
            parse_paint("url('#g') red"),
            Some(Paint::Server {
                id: Some("g".into()),
                fallback: Some(ColorRef::Color(RED))
            })
        );
        assert_eq!(parse_paint("bogus"), None);
        assert_eq!(
            parse_paint("url(other.svg#g)"),
            Some(Paint::Server {
                id: None,
                fallback: None
            }),
            "external references never resolve"
        );
    }

    #[test]
    fn invalid_values_are_ignored() {
        let doc = xml(
            "<svg fill='red' stroke-width='2'><rect id='r' fill='nope' stroke-width='-1' \
             opacity='x' stroke-linecap='wide'/></svg>",
        );
        let s = style_of(&doc, &[], "r", Color::BLACK);
        assert_eq!(s.fill, Paint::Solid(ColorRef::Color(RED)));
        assert_eq!(
            s.stroke_width,
            Length::Px(0.0),
            "negative widths disable the stroke"
        );
        assert_eq!(s.opacity, 1.0);
        assert_eq!(s.linecap, LineCap::Butt);
    }

    #[test]
    fn functional_colours() {
        assert_eq!(
            parse_color("rgba(0, 127, 0, 50%)", Color::BLACK),
            Some(Color::rgba(0, 127, 0, 128))
        );
    }

    #[test]
    fn opacity_and_dash_values() {
        assert_eq!(parse_opacity("0.5"), Some(0.5));
        assert_eq!(parse_opacity("50%"), Some(0.5));
        assert_eq!(parse_opacity("3"), Some(1.0));
        assert_eq!(parse_dasharray("none"), Some(None));
        assert_eq!(parse_dasharray("0 0"), Some(None));
        assert_eq!(
            parse_dasharray("5, 3 2"),
            Some(Some(vec![
                Length::Px(5.0),
                Length::Px(3.0),
                Length::Px(2.0),
                Length::Px(5.0),
                Length::Px(3.0),
                Length::Px(2.0)
            ]))
        );
        assert_eq!(parse_dasharray("5 -1"), None);
    }

    #[test]
    fn stop_properties() {
        let doc = xml("<svg><stop id='s' stop-color='red' stop-opacity='0.5'/></svg>");
        let s = style_of(&doc, &[], "s", Color::BLACK);
        assert_eq!((s.stop_color, s.stop_opacity), (ColorRef::Color(RED), 0.5));
    }

    #[test]
    fn transform_is_a_property() {
        let doc = xml("<svg><style>#b { transform: scale(2) }</style>\
             <rect id='a' transform='translate(1)'/><rect id='b' transform='translate(1)'/></svg>");
        let sheets = own_sheets(&doc);
        assert_eq!(
            style_of(&doc, &sheets, "a", RED).transform.as_deref(),
            Some("translate(1)")
        );
        assert_eq!(
            style_of(&doc, &sheets, "b", RED).transform.as_deref(),
            Some("scale(2)")
        );
    }

    #[test]
    fn negative_stroke_width_disables_the_stroke() {
        let doc = xml("<svg stroke-width='3'><rect id='r' stroke-width='-1'/></svg>");
        assert_eq!(style_of(&doc, &[], "r", RED).stroke_width, Length::Px(0.0));
    }
}

#[cfg(test)]
mod var_tests {
    use super::*;

    #[test]
    fn var_references_are_substituted() {
        let vars: std::collections::HashMap<String, String> = [
            ("--a".to_owned(), "red".to_owned()),
            ("--b".to_owned(), "var(--a)".to_owned()),
        ]
        .into_iter()
        .collect();
        let s = |v: &str| substitute_vars(v, &vars, 0);
        assert_eq!(s("var(--a)").as_deref(), Some("red"));
        assert_eq!(s("var(--b)").as_deref(), Some("red"), "nested");
        assert_eq!(s("var(--x, rgb(0, 1, 2))").as_deref(), Some("rgb(0, 1, 2)"));
        assert_eq!(s("var(--x)"), None, "undefined without a fallback");
        assert_eq!(s("1px var(--a)").as_deref(), Some("1px red"));
        let mut names = Vec::new();
        collect_var_names("stroke: var(--a); fill: var( --c , blue)", &mut names);
        assert_eq!(names, ["--a", "--c"]);
    }

    #[test]
    fn page_rules_cascade_by_layer_and_media() {
        let doc = luma_html::parse("<svg><path class=a /></svg>");
        let sheet = luma_css::parse_stylesheet(
            "@layer base, utilities;
             @layer utilities { .a { fill: red } @media (width >= 1px) { .a { stroke: lime } } }
             @layer base { svg path.a { fill: blue } }
             @media print { .a { fill: gray } }",
        );
        let env = MediaEnvironment::new(Default::default());
        let rules = Rules::for_page(&[sheet], Some(&env));
        let path = doc
            .descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.name == "path"))
            .unwrap();
        let mut found = cascaded(&doc, path, &rules);
        found.sort();
        let expected = [("fill", "red".to_owned()), ("stroke", "lime".to_owned())];
        assert_eq!(found, expected);
    }
}
