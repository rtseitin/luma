//! Style resolution for Luma: selector matching, the cascade, and computed
//! values.
//!
//! [`style_document`] takes a parsed [`Document`](luma_dom::Document) and
//! produces a [`StyleMap`] holding a [`ComputedStyle`] for every element
//! (and, for convenience, every text node, which shares its parent's
//! style). Layout reads from the map by [`NodeId`](luma_dom::NodeId); this
//! crate never modifies the DOM.
//!
//! The process per element follows [CSS Cascading and Inheritance Level
//! 4][cascade]:
//!
//! 1. Collect declarations from every rule whose selector matches, from
//!    the built-in user-agent stylesheet and from author stylesheets
//!    (`<style>` elements and `style` attributes), plus the presentational
//!    hints of HTML attributes such as `<img width>`, which rank below all
//!    author rules.
//! 2. Sort by origin and importance, then specificity, then source order.
//! 3. Take the last value for each property as the cascaded value.
//! 4. Fill in missing properties by inheritance or initial value, resolve
//!    `inherit`/`initial`/`unset`, and compute: relative lengths become
//!    pixels, `currentcolor` becomes a color, keywords become numbers.
//!
//! [cascade]: https://www.w3.org/TR/css-cascade-4/
//! [flexbox]: https://www.w3.org/TR/css-flexbox-1/#property-index
//! [gap]: https://www.w3.org/TR/css-align-3/#gaps
//! [vars]: https://www.w3.org/TR/css-variables-1/
//! [layers]: https://www.w3.org/TR/css-cascade-5/#layering
//! [lists]: https://www.w3.org/TR/css-lists-3/#auto-numbering
//! [grid]: https://www.w3.org/TR/css-grid-1/
//! [bg]: https://www.w3.org/TR/css-backgrounds-3/
//! [img]: https://www.w3.org/TR/css-images-3/
//!
//! # Scope
//!
//! The property set is what block layout and text rendering need:
//! `display`, box sizes and `min`/`max`, margins, padding, borders,
//! `color`, `background-color`, the `font-*` longhands, `line-height`,
//! `text-align`, `white-space`, and `text-decoration-line`, plus their
//! shorthands; and for flex layout ([CSS Flexbox 1][flexbox] and the gaps
//! of [CSS Box Alignment 3][gap]) `flex-direction`, `flex-wrap`,
//! `flex-grow`, `flex-shrink`, `flex-basis`, `order`, `justify-content`,
//! `align-items`, `align-self`, `align-content`, `row-gap`, and
//! `column-gap`, with the `flex`, `flex-flow`, and `gap` shorthands.
//! Visual properties ([CSS Backgrounds 3][bg], [CSS Images 3][img]):
//! `border-radius`, `box-shadow`, `background-image` (URLs and gradients)
//! with `-repeat`, `-position`, `-size`, `-clip` and the full
//! `background` shorthand, `outline`, `vertical-align`,
//! `text-transform`, `letter-spacing`, `word-spacing`, `overflow-wrap`,
//! `word-break`, `cursor`, and `list-style-type` (`list-style` sets only
//! the type).
//!
//! Grid layout ([CSS Grid 1][grid]) adds the `grid-template-*`,
//! `grid-auto-*`, placement and `justify-items`/`justify-self`
//! properties with the `grid-row`, `grid-column`, `grid-area`,
//! `grid-template`, `grid` (template forms) and `place-*` shorthands.
//! Unknown properties and invalid values are ignored, as CSS requires.
//!
//! Custom properties and `var()` follow [CSS Custom Properties 1][vars]:
//! custom properties cascade and inherit like any other property, their
//! `var()` references are resolved per element with cycle detection, and
//! a declaration containing `var()` is parsed only after substitution. A
//! value that is invalid after substitution behaves as `unset`. Each
//! substitution is capped at [`MAX_SUBSTITUTION_LEN`] component values
//! and [`MAX_SUBSTITUTION_DEPTH`] levels. `@property`, `env()` and
//! `attr()` are not supported.
//!
//! Math functions (`calc()`, `min()`, `max()`, `clamp()`) compute to
//! pixels plus a percentage ([`LengthPct::Calc`]), `min()`/`max()` of two
//! such forms ([`LengthPct::Min`], [`LengthPct::Max`]), or a clamp of
//! three ([`LengthPct::Clamp`]), since a percentage is only resolved in
//! layout. Forms that need more than that (three distinct mixed
//! arguments to `min()`, a `min()` of a `max()`) are invalid at
//! computed-value time. Computed lengths are clamped to ±10⁷px
//! and NaN becomes 0. `box-sizing` and the `font` shorthand (system font
//! keywords map to the initial font at 13px; `font-variant` and
//! `font-stretch` are accepted and ignored) are supported.
//!
//! `:hover`, `:active`, `:focus`, `:focus-visible` and `:focus-within`
//! match per the [`ElementState`] in the [`MediaEnvironment`];
//! [`StyleMap::depends_on_state`] tells callers whether a state change
//! needs a restyle at all.
//!
//! At-rules: `@media` is evaluated against a [`MediaEnvironment`]
//! (viewport, `prefers-color-scheme`, device scale; Luma reports a fine
//! hover-capable pointer and no motion or contrast preference). `@supports`
//! is true for declarations [`parse_declaration`] accepts. `@layer`
//! orders rules per [CSS Cascade 5 §6.4][layers]: unlayered normal
//! declarations beat every layer, and `!important` reverses layer order.
//! `@container` queries need layout results during style, so their rules
//! never apply. A `media` attribute on `<style>` works like `@media`.
//!
//! `::before` and `::after` get their own computed style
//! ([`StyleMap::pseudo`]), inheriting from their element, when a rule
//! matches them. Their `content` is resolved in document order into the
//! text they generate ([`StyleMap::pseudo_content`]): strings, `attr()`,
//! quotes, and `counter()`/`counters()` with `counter-reset`,
//! `counter-increment` and `counter-set` ([CSS Lists 3][lists] scoping).
//! Other pseudo-elements (`::first-line`, `::first-letter`) are not
//! generated, and their rules never apply to the originating element. `<link rel=stylesheet>` is not loaded here; pass externally
//! fetched sheets through [`style_document`]'s `extra` argument.

mod animate;
mod animation;
mod cascade;
mod computed;
mod content;
mod custom;
mod grid;
mod hints;
mod matching;
mod properties;
mod transform;
mod visual;

pub use animation::{AnimationDirection, AnimationStyle, Easing, FillMode, StepPosition, Timeline};
pub use cascade::{
    ColorScheme, ContainerSizes, FontRatios, MediaEnvironment, StateKinds, StyleCache, StyleChange,
    StyleMap, Viewport, font_ratio_key, media_matches, media_matches_in, restyled, style_document,
    style_document_at, style_document_cached, style_document_in, style_document_with, supports,
    with_font_ratios,
};
pub use computed::{
    AlignContent, AlignItems, BorderCollapse, BorderStyle, BoxSizing, CaptionSide, Clear, ClipPath,
    ClipRect, Color, ComputedStyle, ContainerType, Content, ContentSize, DEFAULT_FONT_SIZE,
    Display, Edges, FlexBasis, FlexDirection, FlexWrap, Float, FontStyle, GridArea, GridAreas,
    GridAutoFlow, GridLine, JustifyContent, LengthPct, LineHeight, Linear, MaxSize, Overflow,
    Position, RepeatCount, ScrollSnapAlign, ScrollSnapType, ShapeRadius, Size, SnapAlign,
    TableLayout, TextAlign, TextDecoration, TextOverflow, TrackBreadth, TrackEntry, TrackList,
    TrackSize, Visibility, WhiteSpace,
};
pub use content::{ContentItem, CounterStyle};
pub use custom::{CustomProperties, MAX_SUBSTITUTION_DEPTH, MAX_SUBSTITUTION_LEN, Tokens};
pub use luma_css::PseudoElement;
pub use matching::{ElementState, matches_selector, matches_selector_in};
pub use properties::{Longhand, PendingShorthand, PropertyDeclaration, Value, parse_declaration};
pub use transform::{Affine, TransformFn};
pub use visual::{
    BackgroundClip, BackgroundImage, BackgroundSize, ColorStop, Corners, Cursor, Filter,
    GradientDirection, RadialExtent, Radius, Repeat, Shadow, TextTransform, VerticalAlign,
    WordBreak,
};

#[cfg(test)]
mod tests {
    use super::*;
    use luma_dom::{Document, NodeId};

    #[test]
    fn closed_dialogs_and_popovers_are_hidden() {
        let s = Styled::new("<dialog id=a>a</dialog><dialog id=b open>b</dialog><p popover id=c>c");
        let shown = ["a", "b", "c"].map(|id| s.style(id).display != Display::None);
        assert_eq!(shown, [false, true, false]);
    }

    #[test]
    fn filters_compute_to_color_rows() {
        let s = Styled::new(
            "<p id=a style='filter: grayscale(1) blur(2px)'><p id=b style='filter: nope()'>",
        );
        let Filter::Color(rows) = s.style("a").filter[0] else {
            panic!("grayscale() is a color filter");
        };
        assert!(
            rows.iter().all(|r| (r[2] - 0.072).abs() < 1.0e-5),
            "{rows:?}"
        );
        assert_eq!(s.style("a").filter[1], Filter::Blur(2.0));
        assert!(s.style("b").filter.is_empty());
    }

    #[test]
    fn parts_are_styled_from_outside_their_shadow_tree() {
        let html = "<style>.x::part(label) { width: 3px } .y::part(label) { width: 4px }</style>\
            <x-a class=x><template shadowrootmode=open><style>b { width: 1px }</style>\
            <b id=a part='icon label'></b><b id=b></b></template></x-a><b id=c part=label></b>";
        let s = Styled::new(html);
        let widths = ["a", "b", "c"].map(|id| s.style(id).width);
        let px = |v| Size::Length(LengthPct::Px(v));
        assert_eq!(widths, [px(3.0), px(1.0), Size::Auto]);
    }

    #[test]
    fn linked_sheets_cascade_where_their_links_are() {
        let doc = luma_html::parse(
            "<style>p { color: red; top: 1px }</style><link><style>p { top: 3px }</style><p>",
        );
        let find = |name: &str| {
            doc.descendants(doc.root())
                .find(|&n| doc.element(n).is_some_and(|e| e.name == name))
                .unwrap()
        };
        let mut linked = luma_css::parse_stylesheet("p { color: blue; top: 2px }");
        linked.owner = Some(find("link").index());
        let map = style_document(&doc, &[linked], Viewport::default());
        let style = map.get(find("p")).unwrap();
        assert_eq!(style.color, Color::rgb(0, 0, 255));
        assert_eq!(style.inset.top, Size::Length(LengthPct::Px(3.0)));
    }

    #[test]
    fn a_reused_cache_changes_no_style() {
        let mut doc = luma_html::parse(
            "<style>@container (min-width: 50px) { b { width: 1cqw } }
             :root { --c: red; font-size: 10px } .on { --c: blue; font-size: 20px }
             section { container-type: inline-size } li { color: var(--c); width: 2em; height: 1ch }
             li::before { content: 'x'; color: var(--c) }</style>
             <section id=a><ul id=u style='margin: 1px'><li>1<li>2<b>3</b></ul></section><p hidden>",
        );
        let find = |doc: &Document, name: &str| {
            doc.descendants(doc.root())
                .find(|&n| doc.element(n).is_some_and(|e| e.attr("id") == Some(name)))
                .unwrap()
        };
        let (a, u) = (find(&doc, "a"), find(&doc, "u"));
        let mut cache = StyleCache::default();
        let steps: [(NodeId, &str, &str, f32); 6] = [
            (a, "class", "", 800.0),
            (a, "class", "on", 800.0),
            (u, "style", "margin: 1px; color: green", 800.0),
            (u, "style", "font-size: 30px", 300.0),
            (a, "class", "", 300.0),
            (a, "class", "on", 800.0),
        ];
        for (node, name, value, width) in steps {
            doc.element_mut(node).unwrap().set_attr(name, value);
            let env = MediaEnvironment::new(Viewport {
                width,
                height: 600.0,
            });
            let mut sizes = ContainerSizes::new();
            sizes.insert(a, (width, 100.0));
            let pass = |cache: &mut StyleCache| {
                let timeline = &mut Timeline::new();
                style_document_cached(&doc, &[], &env, timeline, &sizes, cache)
            };
            let reused = pass(&mut cache);
            let fresh = pass(&mut StyleCache::default());
            assert_eq!(reused.uses_font_units(), fresh.uses_font_units());
            for id in doc.descendants(doc.root()) {
                assert_eq!(reused.get(id), fresh.get(id), "{name}={value}");
                let before = PseudoElement::Before;
                assert_eq!(reused.pseudo(id, before), fresh.pseudo(id, before));
            }
        }
    }

    struct Styled {
        doc: Document,
        map: StyleMap,
    }

    impl Styled {
        fn new(html: &str) -> Self {
            Self::with_viewport(html, Viewport::default())
        }

        fn with_viewport(html: &str, viewport: Viewport) -> Self {
            Self::with_env(html, &MediaEnvironment::new(viewport))
        }

        fn with_env(html: &str, env: &MediaEnvironment) -> Self {
            let mut doc = luma_html::parse(html);
            luma_dom::attach_declared_shadow_roots(&mut doc);
            let map = style_document_in(&doc, &[], env);
            Self { doc, map }
        }

        fn id(&self, id: &str) -> NodeId {
            self.doc
                .descendants(self.doc.root())
                .find(|&n| self.doc.element(n).is_some_and(|e| e.id() == Some(id)))
                .unwrap_or_else(|| panic!("no element #{id}"))
        }

        fn style(&self, id: &str) -> &ComputedStyle {
            self.map.get(self.id(id)).expect("styled")
        }

        fn tag(&self, name: &str) -> &ComputedStyle {
            let n = self
                .doc
                .descendants(self.doc.root())
                .find(|&n| self.doc.element(n).is_some_and(|e| e.name == name))
                .unwrap_or_else(|| panic!("no <{name}>"));
            self.map.get(n).expect("styled")
        }
    }

    fn px(v: f32) -> Size {
        Size::Length(LengthPct::Px(v))
    }

    impl Size {
        fn resolve_for_test(self, container: f32) -> f32 {
            match self {
                Size::Length(l) => l.resolve(container),
                Size::Auto => f32::NAN,
            }
        }
    }

    #[test]
    fn user_agent_defaults() {
        let s = Styled::new(
            "<p>a <b>b</b> <span>c</span></p><ul><li>x</li></ul><h1>t</h1><a href=x>l</a>",
        );
        assert_eq!(s.tag("html").display, Display::Block);
        assert_eq!(s.tag("head").display, Display::None);
        assert_eq!(s.tag("body").margin, Edges::all(px(8.0)));
        assert_eq!(s.tag("p").display, Display::Block);
        assert_eq!(s.tag("p").margin.top, px(16.0), "1em at 16px");
        assert_eq!(s.tag("span").display, Display::Inline);
        assert_eq!(s.tag("b").font_weight, 700, "bolder from 400");
        assert_eq!(s.tag("li").display, Display::ListItem);
        assert_eq!(s.tag("ul").padding.left, LengthPct::Px(40.0));
        assert_eq!(s.tag("h1").font_size, 32.0);
        assert_eq!(s.tag("h1").margin.top, px(32.0 * 0.67));
        assert_eq!(s.tag("a").color, Color::rgb(0, 0, 0xEE));
        assert!(s.tag("a").text_decoration.underline);
        assert_eq!(s.tag("body").font_size, DEFAULT_FONT_SIZE);
        assert_eq!(s.tag("body").color, Color::BLACK);
    }

    #[test]
    fn specificity_and_order() {
        let s = Styled::new(
            "<style>
                #a { color: red }
                .c { color: green }
                p { color: blue }
                p { color: purple }
                .c.d { color: orange }
            </style>
            <p id=a class='c d'>1</p>
            <p id=b class='c d'>2</p>
            <p id=e class=c>3</p>
            <p id=f>4</p>",
        );
        assert_eq!(s.style("a").color, Color::rgb(255, 0, 0), "id wins");
        assert_eq!(
            s.style("b").color,
            Color::rgb(255, 165, 0),
            "two classes beat one"
        );
        assert_eq!(
            s.style("e").color,
            Color::rgb(0, 128, 0),
            "class beats type"
        );
        assert_eq!(
            s.style("f").color,
            Color::rgb(128, 0, 128),
            "later rule wins"
        );
    }

    #[test]
    fn important_and_style_attribute() {
        let s = Styled::new(
            "<style>
                #a { color: red !important }
                #a { color: green }
                #b { color: red }
                #c { color: red !important }
            </style>
            <p id=a style='color: blue'>1</p>
            <p id=b style='color: blue'>2</p>
            <p id=c style='color: blue'>3</p>
            <p id=d style='color: blue !important; color: green'>4</p>",
        );
        assert_eq!(
            s.style("a").color,
            Color::rgb(255, 0, 0),
            "!important beats style attr"
        );
        assert_eq!(
            s.style("b").color,
            Color::rgb(0, 0, 255),
            "style attr beats id"
        );
        assert_eq!(s.style("c").color, Color::rgb(255, 0, 0));
        assert_eq!(
            s.style("d").color,
            Color::rgb(0, 0, 255),
            "!important in style attr"
        );
    }

    #[test]
    fn inheritance() {
        let s = Styled::new(
            "<div id=a style='color: red; margin: 10px; font-family: Foo; text-align: center'>
                <span id=b>x<i id=c>y</i></span>
                <p id=d style='margin: inherit; color: unset; text-align: initial'>z</p>
            </div>",
        );
        assert_eq!(s.style("b").color, Color::rgb(255, 0, 0));
        assert_eq!(s.style("c").color, Color::rgb(255, 0, 0));
        assert_eq!(s.style("c").font_family, ["Foo"]);
        assert_eq!(s.style("c").text_align, TextAlign::Center);
        assert_eq!(
            s.style("b").margin,
            Edges::all(px(0.0)),
            "margin does not inherit"
        );
        assert_eq!(
            s.style("d").margin,
            Edges::all(px(10.0)),
            "explicit inherit"
        );
        assert_eq!(
            s.style("d").color,
            Color::rgb(255, 0, 0),
            "unset on inherited = inherit"
        );
        assert_eq!(s.style("d").text_align, TextAlign::Start, "initial");
        assert_eq!(s.style("c").font_style, FontStyle::Italic);
    }

    #[test]
    fn relative_lengths() {
        let s = Styled::with_viewport(
            "<html style='font-size: 10px'>
             <div id=a style='font-size: 20px; padding: 1em; width: 50vw'>
                <p id=b style='font-size: 2em; margin: 1em; height: 2rem; line-height: 1.5'>
                  <span id=c style='font-size: 150%; line-height: 200%'>x</span>
                </p>
                <p id=d style='font-size: smaller'>y</p>
             </div>",
            Viewport {
                width: 800.0,
                height: 600.0,
            },
        );
        let a = s.style("a");
        assert_eq!(
            a.padding,
            Edges::all(LengthPct::Px(20.0)),
            "em uses own font size"
        );
        assert_eq!(a.width, px(400.0));
        let b = s.style("b");
        assert_eq!(b.font_size, 40.0, "em on font-size uses parent's");
        assert_eq!(b.margin, Edges::all(px(40.0)));
        assert_eq!(b.height, px(20.0), "rem uses root font size");
        assert_eq!(b.line_height, LineHeight::Number(1.5));
        assert_eq!(b.line_height_px(), 60.0);
        let c = s.style("c");
        assert_eq!(c.font_size, 60.0);
        assert_eq!(c.line_height, LineHeight::Px(120.0), "% of own font size");
        assert_eq!(s.style("d").font_size, 20.0 / 1.2);
    }

    #[test]
    fn borders_and_currentcolor() {
        let s = Styled::new(
            "<div id=a style='color: red; border: 2px solid'>
                <p id=b style='border-width: 5px'>no style, so zero</p>
                <p id=c style='border: 1px dashed blue; border-left-color: currentcolor'>x</p>
                <p id=d style='border: 4px solid; border-bottom-style: none'>y</p>
             </div>",
        );
        let a = s.style("a");
        assert_eq!(a.border_width, Edges::all(2.0));
        assert_eq!(a.border_color, Edges::all(Color::rgb(255, 0, 0)));
        assert_eq!(s.style("b").border_width, Edges::all(0.0));
        let c = s.style("c");
        assert_eq!(c.border_color.top, Color::rgb(0, 0, 255));
        assert_eq!(c.border_color.left, Color::rgb(255, 0, 0));
        let d = s.style("d");
        assert_eq!(d.border_width.top, 4.0);
        assert_eq!(d.border_width.bottom, 0.0);
        assert_eq!(d.border_style.bottom, BorderStyle::None);
    }

    #[test]
    fn media_queries() {
        let html = "<style>
            p { color: black }
            @media (min-width: 500px) { p { color: red } }
            @media print { p { color: green } }
            @media screen and (max-width: 400px), (min-height: 2000px) { p { color: blue } }
            @media not screen { p { color: purple } }
            @media (hover: none) { p { color: yellow } }
        </style><p id=a>x</p>";
        let wide = Styled::with_viewport(
            html,
            Viewport {
                width: 800.0,
                height: 600.0,
            },
        );
        assert_eq!(wide.style("a").color, Color::rgb(255, 0, 0));
        let narrow = Styled::with_viewport(
            html,
            Viewport {
                width: 300.0,
                height: 600.0,
            },
        );
        assert_eq!(narrow.style("a").color, Color::rgb(0, 0, 255));
    }

    #[test]
    fn text_nodes_share_parent_style() {
        let s = Styled::new("<p id=a style='color: red'>text</p>");
        let p = s.id("a");
        let text = s.doc.children(p).next().unwrap();
        assert!(s.doc[text].is_text());
        assert_eq!(s.map.get(text).unwrap().color, Color::rgb(255, 0, 0));
        assert!(s.map.get(s.doc.root()).is_none());
    }

    #[test]
    fn invalid_css_is_ignored_not_fatal() {
        let s = Styled::new(
            "<style>
                p { color: red; color: notacolor; margin: 1px 2px 3px 4px 5px; bogus: 1 }
                p { width: 10px; width: red }
                q { { nested junk ; } color: red }
                r { color: red
                p { height: 5px }
            </style>
            <p id=a style='color: ; background: blue; junk'>x</p>",
        );
        let a = s.style("a");
        assert_eq!(
            a.color,
            Color::rgb(255, 0, 0),
            "invalid later value does not override"
        );
        assert_eq!(
            a.margin,
            Edges::all(px(16.0)) /* from UA */
                .map_vertical_only()
        );
        assert_eq!(a.width, px(10.0));
        // `r { color: red` is never closed, so the `p { height }` rule is
        // swallowed by its block, exactly as the spec (and browsers) do.
        assert_eq!(a.height, Size::Auto, "unclosed block swallows what follows");
        assert_eq!(a.background_color, Color::rgb(0, 0, 255));
    }

    trait MapVerticalOnly {
        fn map_vertical_only(self) -> Self;
    }
    impl MapVerticalOnly for Edges<Size> {
        /// UA gives `p` 1em top/bottom and 0 left/right.
        fn map_vertical_only(self) -> Self {
            Edges {
                top: self.top,
                bottom: self.bottom,
                left: px(0.0),
                right: px(0.0),
            }
        }
    }

    #[test]
    fn display_none_and_hidden_attribute() {
        let s = Styled::new("<p id=a hidden>x</p><p id=b style='display: none'>y</p><p id=c>z</p>");
        assert_eq!(s.style("a").display, Display::None);
        assert_eq!(s.style("b").display, Display::None);
        assert_eq!(s.style("c").display, Display::Block);
    }

    #[test]
    fn extra_stylesheets_apply_before_document_sheets() {
        let doc = luma_html::parse("<style>p { color: blue }</style><p id=a>x</p>");
        let external = luma_css::parse_stylesheet("p { color: red; margin: 0 }");
        let map = style_document(&doc, &[external], Viewport::default());
        let p = doc
            .descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.name == "p"))
            .unwrap();
        let style = map.get(p).unwrap();
        assert_eq!(
            style.color,
            Color::rgb(0, 0, 255),
            "document sheet wins by order"
        );
        assert_eq!(
            style.margin,
            Edges::all(px(0.0)),
            "external sheet still applies"
        );
    }

    #[test]
    fn img_dimension_attributes_are_hints() {
        let s = Styled::new(
            "<img id=a width=120 height='50%'>\
             <img id=b width=120 style='width: 30px'>\
             <img id=c width=nope height=40>\
             <div id=d width=120></div>",
        );
        assert_eq!(s.style("a").width, Size::Length(LengthPct::Px(120.0)));
        assert_eq!(s.style("a").height, Size::Length(LengthPct::Percent(50.0)));
        assert_eq!(s.style("b").width, Size::Length(LengthPct::Px(30.0)));
        assert_eq!(s.style("c").width, Size::Auto, "unparseable is ignored");
        assert_eq!(s.style("c").height, Size::Length(LengthPct::Px(40.0)));
        assert_eq!(s.style("d").width, Size::Auto, "only img has the hint");
    }

    #[test]
    fn every_author_rule_beats_hints() {
        let s = Styled::new(
            "<style>* { width: 7px } #b { height: 9px }</style>\
             <img id=a width=120><img id=b height=40>",
        );
        assert_eq!(s.style("a").width, Size::Length(LengthPct::Px(7.0)));
        assert_eq!(s.style("b").height, Size::Length(LengthPct::Px(9.0)));
    }

    #[test]
    fn flex_properties_compute() {
        let s = Styled::new(
            "<style>
                #c { display: flex; flex-flow: column wrap; gap: 1em 10%;
                     justify-content: center; align-items: baseline; align-content: space-between }
                #a { flex: 1; order: -1; align-self: flex-end }
                #b { flex: 2 0 2em }
             </style>
             <div id=c><p id=a>a</p><p id=b>b</p><p id=d>d</p></div>",
        );
        let c = s.style("c");
        assert_eq!(c.display, Display::Flex);
        assert_eq!(c.flex_direction, FlexDirection::Column);
        assert_eq!(c.flex_wrap, FlexWrap::Wrap);
        assert_eq!(c.row_gap, LengthPct::Px(16.0));
        assert_eq!(c.column_gap, LengthPct::Percent(10.0));
        assert_eq!(c.justify_content, JustifyContent::Center);
        assert_eq!(c.align_items, AlignItems::Baseline);
        assert_eq!(c.align_content, AlignContent::SpaceBetween);

        let a = s.style("a");
        assert_eq!((a.flex_grow, a.flex_shrink), (1.0, 1.0));
        assert_eq!(a.flex_basis, FlexBasis::Length(LengthPct::Percent(0.0)));
        assert_eq!(a.order, -1);
        assert_eq!(a.align_self, Some(AlignItems::FlexEnd));
        let b = s.style("b");
        assert_eq!((b.flex_grow, b.flex_shrink), (2.0, 0.0));
        assert_eq!(
            b.flex_basis,
            FlexBasis::Length(LengthPct::Px(32.0)),
            "em resolved"
        );

        // Initial values, and none of them inherit.
        let d = s.style("d");
        assert_eq!(d.flex_direction, FlexDirection::Row);
        assert_eq!(d.align_items, AlignItems::Normal);
        assert_eq!(d.align_self, None);
        assert_eq!((d.flex_grow, d.flex_shrink), (0.0, 1.0));
        assert_eq!(d.flex_basis, FlexBasis::Auto);
        assert_eq!(d.order, 0);
        assert_eq!(d.row_gap, LengthPct::ZERO);
    }

    #[test]
    fn flex_none_and_auto_compute() {
        let s = Styled::new(
            "<div style='display:inline-flex'>\
             <i id=n style='flex:none'>a</i><i id=a style='flex:auto'>b</i>\
             <i id=i style='flex:2; flex:initial'>c</i></div>",
        );
        assert_eq!(s.tag("div").display, Display::InlineFlex);
        let n = s.style("n");
        assert_eq!(
            (n.flex_grow, n.flex_shrink, n.flex_basis),
            (0.0, 0.0, FlexBasis::Auto)
        );
        let a = s.style("a");
        assert_eq!(
            (a.flex_grow, a.flex_shrink, a.flex_basis),
            (1.0, 1.0, FlexBasis::Auto)
        );
        let i = s.style("i");
        assert_eq!(
            (i.flex_grow, i.flex_shrink, i.flex_basis),
            (0.0, 1.0, FlexBasis::Auto)
        );
    }

    #[test]
    fn pseudo_element_rules_do_not_style_the_originating_element() {
        let s = Styled::new(
            "<style>p::before { display: none; color: red } p::after, p { color: green }</style>\
             <p id=p>x</p>",
        );
        assert_eq!(s.style("p").display, Display::Block);
        assert_eq!(s.style("p").color, Color::rgb(0, 128, 0));
    }

    #[test]
    fn custom_properties_inherit_and_share() {
        let s = Styled::new(
            "<style>:root { --fg: red; --gap: 4px } #b { --gap: 8px }</style>\
             <div id=a><p id=b><span id=c>x</span></p></div>",
        );
        let html = s.tag("html");
        assert_eq!(html.custom.len(), 2);
        let a = s.style("a");
        assert!(std::sync::Arc::ptr_eq(&html.custom, &a.custom), "shared");
        assert!(std::sync::Arc::ptr_eq(
            &s.style("b").custom,
            &s.style("c").custom
        ));
        assert_eq!(s.style("c").custom.len(), 2);
        let gap = s.style("c").custom.get("--gap").expect("defined");
        assert_eq!(gap.len(), 1);
    }

    #[test]
    fn var_with_and_without_fallbacks() {
        let s = Styled::new(
            "<style>:root { --c: rgb(0, 0, 255); --w: 10px }\
             #a { color: var(--c); width: var(--w) }\
             #b { color: var(--missing, red); width: var(--missing, var(--w)) }\
             #c { width: calc-free; width: var(--w)px }</style>\
             <div id=a></div><div id=b></div><div id=c></div>",
        );
        assert_eq!(s.style("a").color, Color::rgb(0, 0, 255));
        assert_eq!(s.style("a").width, px(10.0));
        assert_eq!(s.style("b").color, Color::rgb(255, 0, 0));
        assert_eq!(s.style("b").width, px(10.0), "nested fallback");
        assert_eq!(s.style("c").width, Size::Auto, "`10px px` is invalid");
    }

    #[test]
    fn cycles_are_invalid_at_computed_value_time() {
        let s = Styled::new(
            "<style>:root { --a: var(--b); --b: var(--a); --c: var(--a, 3px) }\
             div { margin-top: 1px; margin-top: var(--a); margin-left: var(--c) }</style>\
             <div id=d></div>",
        );
        assert_eq!(s.style("d").margin.top, px(0.0), "unset, not 1px");
        assert_eq!(s.style("d").margin.left, px(3.0));
    }

    #[test]
    fn invalid_after_substitution_behaves_as_unset() {
        let s = Styled::new(
            "<style>:root { --bad: 12 apples }\
             body { color: green; margin: 5px }\
             p { color: red; color: var(--bad); margin: 7px; margin: var(--bad) }</style>\
             <body><p id=p>x</p></body>",
        );
        let p = s.style("p");
        assert_eq!(p.color, Color::rgb(0, 128, 0), "inherited from the parent");
        assert_eq!(p.margin, Edges::all(px(0.0)), "initial, not 7px");
    }

    #[test]
    fn var_in_shorthands() {
        let s = Styled::new(
            "<style>:root { --c: rgb(1, 2, 3); --m: 1px 2px; --s: dashed }\
             #a { border: 1px solid var(--c); margin: var(--m) }\
             #b { border: 2px var(--s); margin: var(--m) 9px }</style>\
             <div id=a></div><div id=b></div>",
        );
        let a = s.style("a");
        assert_eq!(a.border_color, Edges::all(Color::rgb(1, 2, 3)));
        assert_eq!(a.border_width, Edges::all(1.0));
        assert_eq!(a.border_style, Edges::all(BorderStyle::Solid));
        assert_eq!(
            (a.margin.top, a.margin.right, a.margin.bottom, a.margin.left),
            (px(1.0), px(2.0), px(1.0), px(2.0))
        );
        let b = s.style("b");
        assert_eq!(b.border_style.left, BorderStyle::Dashed);
        assert_eq!(b.border_width.left, 2.0);
        assert_eq!(b.margin.left, px(2.0), "three values: 1px 2px 9px");
        assert_eq!(b.margin.bottom, px(9.0));
    }

    #[test]
    fn important_custom_properties() {
        let s = Styled::new(
            "<style>#a { --x: 1px !important } #a { --x: 2px } div { width: var(--x) }</style>\
             <div id=a style='--x: 3px'></div><div id=b style='--x: 4px'></div>",
        );
        assert_eq!(s.style("a").width, px(1.0));
        assert_eq!(s.style("b").width, px(4.0));
    }

    #[test]
    fn custom_property_names_are_case_sensitive() {
        let s = Styled::new(
            "<style>:root { --W: 5px } #a { width: var(--w, 1px) } #b { width: var(--W) }</style>\
             <div id=a></div><div id=b></div>",
        );
        assert_eq!(s.style("a").width, px(1.0));
        assert_eq!(s.style("b").width, px(5.0));
    }

    #[test]
    fn substituted_values_compute_where_used() {
        let s = Styled::new(
            "<style>:root { --x: 2em; --cc: currentcolor; font-size: 10px }\
             #a { font-size: 20px; width: var(--x); color: blue; border: 1px solid var(--cc) }\
             #b { font-size: var(--x) }</style>\
             <div id=a></div><div id=b></div>",
        );
        let a = s.style("a");
        assert_eq!(a.width, px(40.0), "em of the using element");
        assert_eq!(a.border_color.top, Color::rgb(0, 0, 255));
        assert_eq!(
            s.style("b").font_size,
            20.0,
            "em of the parent for font-size"
        );
    }

    #[test]
    fn theme_attribute_selectors_match() {
        let s = Styled::new(
            "<html data-color-mode=light data-light-theme=light><style>\
             [data-color-mode=light][data-light-theme=light] { --bg: rgb(1, 1, 1) }\
             body { background-color: var(--bg) }</style><body></body></html>",
        );
        assert_eq!(s.tag("body").background_color, Color::rgb(1, 1, 1));
    }

    #[test]
    fn many_custom_properties_style_quickly() {
        let mut css = String::from(":root {");
        for i in 0..30_000 {
            css.push_str(&format!("--p{i}: {i}px;"));
        }
        css.push_str("} div { width: var(--p29999); --local: var(--p5) }");
        let mut html = format!("<style>{css}</style>");
        for _ in 0..5_000 {
            html.push_str("<div></div>");
        }
        let start = std::time::Instant::now();
        let s = Styled::new(&html);
        let elapsed = start.elapsed();
        assert_eq!(s.tag("div").width, px(29_999.0));
        // Generous so debug builds pass; release takes a fraction of this.
        assert!(elapsed.as_secs() < 20, "{elapsed:?}");
    }

    #[test]
    fn math_functions_compute() {
        let s = Styled::with_viewport(
            "<style>:root { --gap: 4px }\
             #a { font-size: 10px; width: calc(100% - 2em); height: calc(10vw + 1px);\
                  padding: calc(var(--gap) * 2) min(5px, 1em); margin: max(1px, 2px, 0.5em) }\
             #b { width: min(100%, 600px); max-width: max(50%, 100px); min-width: min(10px, 2em) }\
             #c { width: calc(1px / 0); height: calc(-1px / 0); min-width: calc(0px / 0) }\
             #d { width: calc(50% + min(10%, 20px)); height: min(10%, 20%, 30px, 40px) }\
             #e { width: clamp(10px, 50%, 100px); height: min(10% + 1px, 20% + 2px, 3px) }</style>\
             <div id=a></div><div id=b></div><div id=c></div><div id=d></div><div id=e></div>",
            Viewport {
                width: 1000.0,
                height: 500.0,
            },
        );
        let a = s.style("a");
        assert_eq!(
            a.width,
            Size::Length(LengthPct::Calc {
                px: -20.0,
                percent: 100.0
            })
        );
        assert_eq!(a.height, px(101.0));
        assert_eq!(a.padding.top, LengthPct::Px(8.0));
        assert_eq!(a.padding.left, LengthPct::Px(5.0));
        assert_eq!(a.margin.top, px(5.0));

        let b = s.style("b");
        let lin = |px, percent| Linear { px, percent };
        assert_eq!(
            b.width,
            Size::Length(LengthPct::Min(lin(600.0, 0.0), lin(0.0, 100.0)))
        );
        assert_eq!(
            b.max_width,
            MaxSize::Length(LengthPct::Max(lin(100.0, 0.0), lin(0.0, 50.0)))
        );
        assert_eq!(b.min_width, px(10.0));
        assert_eq!(b.width.resolve_for_test(400.0), 400.0);
        assert_eq!(b.width.resolve_for_test(1000.0), 600.0);

        let c = s.style("c");
        assert_eq!(c.width, px(1.0e7), "infinity is clamped");
        assert_eq!(c.height, px(-1.0e7));
        assert_eq!(c.min_width, px(0.0), "NaN is zero");

        let d = s.style("d");
        assert_eq!(
            d.width,
            Size::Length(LengthPct::Min(lin(20.0, 50.0), lin(0.0, 60.0))),
            "addition distributes over min()"
        );
        assert_eq!(
            d.height,
            Size::Length(LengthPct::Min(lin(30.0, 0.0), lin(0.0, 10.0))),
            "pure lengths and pure percentages collapse"
        );

        let e = s.style("e");
        assert!(
            matches!(e.width, Size::Length(LengthPct::Clamp(..))),
            "a percentage clamp(): {:?}",
            e.width
        );
        assert_eq!(e.width.resolve_for_test(10.0), 10.0, "at least the minimum");
        assert_eq!(e.width.resolve_for_test(100.0), 50.0);
        assert_eq!(
            e.width.resolve_for_test(1000.0),
            100.0,
            "at most the maximum"
        );
        assert_eq!(e.height, Size::Auto, "three mixed arguments: unset");

        // `max(lo, min(...))` is a clamp too, and so is a clamp plus a length.
        let f = Styled::new(
            "<style>#f { width: max(67px, min(7.15%, 90px)); height: calc(clamp(1px, 10%, 5px) + 2px) }             #g { width: calc(-1 * clamp(1px, 10%, 5px)) }</style><div id=f></div><div id=g></div>",
        );
        let f_style = f.style("f");
        assert!((f_style.width.resolve_for_test(1250.0) - 89.375).abs() < 0.001);
        // clamp(1px, 10%, 5px) + 2px, against 0, 40 and 100.
        assert_eq!(f_style.height.resolve_for_test(0.0), 3.0);
        assert_eq!(f_style.height.resolve_for_test(40.0), 6.0);
        assert_eq!(f_style.height.resolve_for_test(100.0), 7.0);
        assert_eq!(
            f.style("g").width,
            Size::Auto,
            "a negated clamp has no form: unset"
        );
    }

    #[test]
    fn scroll_snapping_properties_compute() {
        let s = Styled::new(
            "<style>#a { scroll-snap-type: x mandatory; scroll-padding: 10px 5% }\
             #b { scroll-snap-type: both; scroll-snap-align: start end;\
                  scroll-padding-inline-start: 7px; scroll-padding-block: auto 3px }\
             #c { scroll-snap-type: x sometimes; scroll-snap-align: middle }</style>\
             <div id=a></div><div id=b></div><div id=c></div>",
        );
        let a = s.style("a");
        assert_eq!(
            a.scroll_snap_type,
            ScrollSnapType {
                x: true,
                y: false,
                mandatory: true
            }
        );
        assert_eq!(a.scroll_padding.top, LengthPct::Px(10.0));
        assert_eq!(a.scroll_padding.left, LengthPct::Percent(5.0));
        let b = s.style("b");
        assert_eq!(
            b.scroll_snap_type,
            ScrollSnapType {
                x: true,
                y: true,
                mandatory: false
            }
        );
        assert_eq!(
            b.scroll_snap_align,
            ScrollSnapAlign {
                block: SnapAlign::Start,
                inline: SnapAlign::End
            }
        );
        assert_eq!(b.scroll_padding.left, LengthPct::Px(7.0));
        assert_eq!(b.scroll_padding.top, LengthPct::Px(0.0));
        assert_eq!(b.scroll_padding.bottom, LengthPct::Px(3.0));
        // Invalid values are dropped.
        let c = s.style("c");
        assert_eq!(c.scroll_snap_type, ScrollSnapType::default());
        assert_eq!(c.scroll_snap_align, ScrollSnapAlign::default());
    }

    #[test]
    fn calc_in_font_size_and_line_height() {
        let s = Styled::new(
            "<div style='font-size: 20px'>\
             <p id=p style='font-size: calc(50% + 2px); line-height: calc(1em + 4px)'>x</p></div>",
        );
        let p = s.style("p");
        assert_eq!(p.font_size, 12.0, "50% of the parent's 20px");
        assert_eq!(p.line_height, LineHeight::Px(16.0));
    }

    #[test]
    fn font_shorthand_computes_and_resets() {
        let s = Styled::new(
            "<style>body { line-height: 3; font-weight: 900 }\
             p { font: italic 20px/1.5 'DejaVu Serif', serif }\
             i { font: 10px monospace } b { font: menu }</style>\
             <body><p id=p>x</p><i id=i>y</i><b id=b>z</b></body>",
        );
        let p = s.style("p");
        assert_eq!(p.font_style, FontStyle::Italic);
        assert_eq!(p.font_weight, 400, "reset, not inherited 900");
        assert_eq!(p.font_size, 20.0);
        assert_eq!(p.line_height, LineHeight::Number(1.5));
        assert_eq!(p.font_family, ["DejaVu Serif", "serif"]);
        let i = s.style("i");
        assert_eq!(i.line_height, LineHeight::Normal, "reset, not inherited 3");
        assert_eq!(i.font_style, FontStyle::Normal);
        assert_eq!(s.style("b").font_size, 13.0);
    }

    #[test]
    fn box_sizing_computes_and_does_not_inherit() {
        let s = Styled::new(
            "<style>*, *::before { box-sizing: border-box } p { box-sizing: content-box }</style>\
             <div id=d><p id=p><span id=s>x</span></p></div>",
        );
        assert_eq!(s.style("d").box_sizing, BoxSizing::BorderBox);
        assert_eq!(s.style("p").box_sizing, BoxSizing::ContentBox);
        assert_eq!(s.style("s").box_sizing, BoxSizing::BorderBox);
    }

    #[test]
    fn supports_rules() {
        let s = Styled::new(
            "<style>\
             @supports (display: flex) { #a { width: 1px } }\
             @supports (display: bogus) { #b { width: 2px } }\
             @supports not (display: bogus) { #c { width: 3px } }\
             @supports (display: flex) and (width: calc(1px + 2px)) { #d { width: 4px } }\
             @supports (bogus-prop: 1) or (color: red) { #e { width: 5px } }\
             @supports selector(a:is(b)) { #f { width: 6px } }\
             @supports selector(a::bogus) { #g { width: 7px } }\
             @supports (--x: anything) { #h { width: 8px } }\
             @supports font-tech(color-colrv1) { #i { width: 9px } }\
             @supports (display: flex) { @media (min-width: 1px) { #j { width: 10px } } }\
             </style>\
             <p id=a><p id=b><p id=c><p id=d><p id=e><p id=f><p id=g><p id=h><p id=i><p id=j>",
        );
        for (id, w) in [
            ("a", Some(1.0)),
            ("b", None),
            ("c", Some(3.0)),
            ("d", Some(4.0)),
            ("e", Some(5.0)),
            ("f", Some(6.0)),
            ("g", None),
            ("h", Some(8.0)),
            ("i", None),
            ("j", Some(10.0)),
        ] {
            assert_eq!(s.style(id).width, w.map_or(Size::Auto, px), "#{id}");
        }
    }

    #[test]
    fn media_features() {
        let css = "<style>\
             @media (prefers-color-scheme: dark) { #a { width: 1px } }\
             @media (prefers-color-scheme: light) { #b { width: 2px } }\
             @media (prefers-reduced-motion: no-preference) and (hover: hover) { #c { width: 3px } }\
             @media (pointer: fine) and (any-hover) { #d { width: 4px } }\
             @media (orientation: landscape) { #e { width: 5px } }\
             @media (min-aspect-ratio: 16/9) { #f { width: 6px } }\
             @media (resolution >= 2dppx) { #g { width: 7px } }\
             @media (600px <= width < 1000px) { #h { width: 8px } }\
             @media (width > 1000px) or (height < 300px) { #i { width: 9px } }\
             @media not (unknown-feature) { #j { width: 10px } }\
             @media (prefers-reduced-motion) { #k { width: 11px } }\
             </style>\
             <p id=a><p id=b><p id=c><p id=d><p id=e><p id=f><p id=g><p id=h><p id=i><p id=j><p id=k>";
        let light = Styled::with_env(
            css,
            &MediaEnvironment::new(Viewport {
                width: 800.0,
                height: 400.0,
            }),
        );
        let width = |s: &Styled, id: &str| match s.style(id).width {
            Size::Length(LengthPct::Px(w)) => Some(w),
            _ => None,
        };
        let expected = [
            ("a", None),
            ("b", Some(2.0)),
            ("c", Some(3.0)),
            ("d", Some(4.0)),
            ("e", Some(5.0)),
            ("f", Some(6.0)),
            ("g", None),
            ("h", Some(8.0)),
            ("i", None),
            ("j", Some(10.0)),
            ("k", None),
        ];
        for (id, w) in expected {
            assert_eq!(width(&light, id), w, "#{id}");
        }
        let dark = Styled::with_env(
            css,
            &MediaEnvironment {
                viewport: Viewport {
                    width: 400.0,
                    height: 800.0,
                },
                color_scheme: ColorScheme::Dark,
                device_scale: 2.0,
                state: ElementState::default(),
            },
        );
        assert_eq!(width(&dark, "a"), Some(1.0));
        assert_eq!(width(&dark, "b"), None);
        assert_eq!(width(&dark, "e"), None, "portrait");
        assert_eq!(width(&dark, "f"), None);
        assert_eq!(width(&dark, "g"), Some(7.0));
        assert_eq!(width(&dark, "h"), None);
    }

    #[test]
    fn layer_order_for_normal_declarations() {
        let s = Styled::new(
            "<style>\
             @layer base, theme;\
             p { color: rgb(0, 0, 1) }\
             @layer theme { #x { color: rgb(0, 0, 2) } }\
             @layer base { #x#x#x { color: rgb(0, 0, 3) } }\
             @layer theme { #y { color: rgb(0, 0, 4) } }\
             @layer theme.inner { #y#y { color: rgb(0, 0, 5) } }\
             @layer { #z { color: rgb(0, 0, 6) } }\
             @layer { #z { color: rgb(0, 0, 7) } }\
             </style><p id=x>x</p><div id=y>y</div><div id=z>z</div>",
        );
        assert_eq!(
            s.style("x").color,
            Color::rgb(0, 0, 1),
            "unlayered beats every layer, whatever the specificity"
        );
        assert_eq!(
            s.style("y").color,
            Color::rgb(0, 0, 4),
            "a layer's own rules beat its sub-layers"
        );
        assert_eq!(
            s.style("z").color,
            Color::rgb(0, 0, 7),
            "later anonymous layer"
        );

        let s = Styled::new(
            "<style>@layer b { #x { color: rgb(0, 0, 1) } }\
             @layer a { #x { color: rgb(0, 0, 2) } }\
             @layer b { #x#x { color: rgb(0, 0, 3) } }</style><p id=x>x</p>",
        );
        assert_eq!(
            s.style("x").color,
            Color::rgb(0, 0, 2),
            "first appearance orders"
        );
    }

    #[test]
    fn layer_order_reverses_for_important() {
        let s = Styled::new(
            "<style>\
             @layer base, theme;\
             @layer base { p { color: rgb(0, 0, 1) !important } }\
             @layer theme { p { color: rgb(0, 0, 2) !important } }\
             p { color: rgb(0, 0, 3) !important }\
             @layer theme { div { color: rgb(0, 0, 4) !important } }\
             div { color: rgb(0, 0, 5) }\
             </style><p id=p style='color: rgb(0, 0, 9)'>x</p><div id=d>y</div>",
        );
        assert_eq!(
            s.style("p").color,
            Color::rgb(0, 0, 1),
            "earliest layer wins"
        );
        assert_eq!(s.style("d").color, Color::rgb(0, 0, 4));
    }

    #[test]
    fn container_rules_never_apply() {
        let s = Styled::new(
            "<style>@container (min-width: 0) { p { color: red } }</style><p id=p>x</p>",
        );
        assert_eq!(s.style("p").color, Color::BLACK);
    }

    #[test]
    fn visibility_inherits_and_children_can_override() {
        let s = Styled::new(
            "<div id=a style='visibility:hidden'><p id=b>x<span id=c style='visibility:visible'>y</span></p></div>",
        );
        assert_eq!(s.style("a").visibility, Visibility::Hidden);
        assert_eq!(s.style("b").visibility, Visibility::Hidden, "inherited");
        assert_eq!(s.style("c").visibility, Visibility::Visible);
    }

    #[test]
    fn opacity_and_overflow_compute() {
        let s = Styled::new(
            "<p id=a style='opacity:0.25'><p id=b style='opacity:150%'><p id=c style='opacity:-1'>\
             <p id=d style='overflow:hidden'><p id=e style='overflow:visible scroll'>\
             <p id=f style='overflow-x:clip; overflow-y:auto'><p id=g style='overflow:clip visible'>\
             <p id=h style='text-overflow:ellipsis; overflow:hidden'>",
        );
        assert_eq!(s.style("a").opacity, 0.25);
        assert_eq!(s.style("b").opacity, 1.0, "clamped");
        assert_eq!(s.style("c").opacity, 0.0);
        let d = s.style("d");
        assert_eq!(
            (d.overflow_x, d.overflow_y),
            (Overflow::Hidden, Overflow::Hidden)
        );
        let e = s.style("e");
        assert_eq!(
            (e.overflow_x, e.overflow_y),
            (Overflow::Auto, Overflow::Scroll),
            "visible beside scroll"
        );
        let f = s.style("f");
        assert_eq!(
            (f.overflow_x, f.overflow_y),
            (Overflow::Hidden, Overflow::Auto),
            "clip beside auto"
        );
        let g = s.style("g");
        assert_eq!(
            (g.overflow_x, g.overflow_y),
            (Overflow::Clip, Overflow::Visible),
            "neither scrolls"
        );
        assert!(!g.is_scroll_container() && g.clips_overflow());
        assert_eq!(s.style("h").text_overflow, TextOverflow::Ellipsis);
    }

    #[test]
    fn clip_path_shapes() {
        let s = Styled::new(
            "<style>p { font-size: 10px }</style>\
             <p id=a style='clip-path: inset(1px 2em)'><p id=b style='clip-path: circle(50% at left top)'>\
             <p id=c style='clip-path: ellipse(10px 20% at 30px)'><p id=d style='clip-path: polygon(0 0, 100% 0, 50% 100%)'>\
             <p id=e style='clip-path: rect(0 0 0 0)'><p id=f style='clip-path: url(#x)'>\
             <p id=g style='clip-path: circle() border-box'><p id=h style='clip-path: circle(-5px)'>",
        );
        let px = LengthPct::Px;
        let pct = LengthPct::Percent;
        assert_eq!(
            s.style("a").clip_path,
            ClipPath::Inset(Edges {
                top: px(1.0),
                right: px(20.0),
                bottom: px(1.0),
                left: px(20.0)
            })
        );
        assert_eq!(
            s.style("b").clip_path,
            ClipPath::Circle {
                radius: ShapeRadius::Length(pct(50.0)),
                center: (pct(0.0), pct(0.0))
            }
        );
        assert_eq!(
            s.style("c").clip_path,
            ClipPath::Ellipse {
                radii: (
                    ShapeRadius::Length(px(10.0)),
                    ShapeRadius::Length(pct(20.0))
                ),
                center: (px(30.0), pct(50.0)),
            }
        );
        assert!(matches!(&s.style("d").clip_path, ClipPath::Polygon(p) if p.len() == 3));
        let ClipPath::Inset(e) = s.style("e").clip_path.clone() else {
            panic!("rect() is an inset");
        };
        assert_eq!((e.top, e.left), (px(0.0), px(0.0)));
        assert_eq!(e.right.resolve(80.0), 80.0, "100% - 0: nothing left");
        assert_eq!(s.style("f").clip_path, ClipPath::None, "url() is ignored");
        assert!(matches!(
            s.style("g").clip_path,
            ClipPath::Circle {
                radius: ShapeRadius::ClosestSide,
                ..
            }
        ));
        assert_eq!(
            s.style("h").clip_path,
            ClipPath::None,
            "negative radius is invalid"
        );
    }

    #[test]
    fn legacy_clip_rect() {
        let s = Styled::new(
            "<p id=a style='position:absolute; clip: rect(0, 0, 0, 0)'>\
             <p id=b style='clip: rect(1em auto 2px 3px); font-size: 10px'><p id=c style='clip: auto'>",
        );
        assert_eq!(
            s.style("a").clip,
            Some(ClipRect {
                top: Some(0.0),
                right: Some(0.0),
                bottom: Some(0.0),
                left: Some(0.0)
            })
        );
        assert_eq!(
            s.style("b").clip,
            Some(ClipRect {
                top: Some(10.0),
                right: None,
                bottom: Some(2.0),
                left: Some(3.0)
            })
        );
        assert_eq!(s.style("c").clip, None);
    }

    #[test]
    fn grid_shorthands() {
        let s = Styled::new(
            "<div id=a style='grid-area: main'></div>\
             <div id=b style='grid-area: 1 / 2'></div>\
             <div id=c style='grid-area: 1 / 2 / 3'></div>\
             <div id=d style='grid-area: a / b / span 2 / -1'></div>\
             <div id=e style='grid-row: 2 / span 3; grid-column: side'></div>\
             <div id=f style='grid-area: 1 / 2 / 3 / 4 / 5'></div>",
        );
        let lines = |id: &str| {
            let st = s.style(id);
            (
                st.grid_row_start.clone(),
                st.grid_column_start.clone(),
                st.grid_row_end.clone(),
                st.grid_column_end.clone(),
            )
        };
        let name = |n: &str| GridLine::Name(n.into());
        let line = |n: i32| GridLine::Line(n, None);
        assert_eq!(
            lines("a"),
            (name("main"), name("main"), name("main"), name("main"))
        );
        assert_eq!(
            lines("b"),
            (line(1), line(2), GridLine::Auto, GridLine::Auto)
        );
        assert_eq!(lines("c"), (line(1), line(2), line(3), GridLine::Auto));
        assert_eq!(
            lines("d"),
            (name("a"), name("b"), GridLine::Span(2, None), line(-1))
        );
        let e = s.style("e");
        assert_eq!(
            (e.grid_row_start.clone(), e.grid_row_end.clone()),
            (line(2), GridLine::Span(3, None))
        );
        assert_eq!(e.grid_column_end, name("side"), "copied from the name");
        assert_eq!(lines("f").0, GridLine::Auto, "too many values: invalid");
    }

    #[test]
    fn grid_template_and_place() {
        let s = Styled::new(
            "<div id=g style=\"display:grid; grid-template: 'h h' 50px 'n m' / 100px 1fr; \
             place-items: center end; place-content: space-between\"></div>\
             <div id=h style='display:inline-grid; grid: 10px auto / repeat(3, 1fr); grid-auto-flow: column dense'></div>",
        );
        let g = s.style("g");
        assert_eq!(g.display, Display::Grid);
        assert_eq!(
            g.grid_template_areas.as_ref().map(|a| a.areas.len()),
            Some(3)
        );
        assert_eq!(g.align_items, AlignItems::Center);
        assert_eq!(g.justify_items, AlignItems::FlexEnd);
        assert_eq!(g.align_content, AlignContent::SpaceBetween);
        assert_eq!(g.justify_content, JustifyContent::SpaceBetween);
        let h = s.style("h");
        assert_eq!(h.display, Display::InlineGrid);
        assert_eq!(h.grid_template_columns.entries.len(), 1);
        assert_eq!(
            h.grid_auto_flow,
            GridAutoFlow {
                column: true,
                dense: true
            },
            "`grid` resets auto-flow, but the later declaration wins"
        );
    }

    #[test]
    fn visual_properties_compute() {
        let s = Styled::new(
            "<div id=a style='font-size:10px; color:rgb(1,2,3); border-radius:1em 50% / 2px; \
             box-shadow: 1em 2px 3px currentcolor, inset 0 0 0 1px red; \
             outline: 2px dashed; outline-offset: -1em; vertical-align: 50%; line-height: 20px; \
             letter-spacing: 0.1em; text-transform: uppercase; overflow-wrap: break-word; \
             cursor: url(x.cur) 1 1, pointer; list-style: square inside'>\
             <span id=b>x</span></div><div id=c style='outline-style: none; outline-width: 5px'></div>\
             <ul id=d style='list-style: outside none none'></ul>",
        );
        let a = s.style("a");
        assert_eq!(
            a.border_radius.top_left,
            Radius {
                h: LengthPct::Px(10.0),
                v: LengthPct::Px(2.0)
            }
        );
        assert_eq!(a.border_radius.top_right.h, LengthPct::Percent(50.0));
        assert_eq!(a.box_shadow.len(), 2);
        assert_eq!(
            (a.box_shadow[0].x, a.box_shadow[0].color),
            (10.0, Color::rgb(1, 2, 3))
        );
        assert!(a.box_shadow[1].inset);
        assert_eq!((a.outline_width, a.outline_offset), (2.0, -10.0));
        assert_eq!(a.outline_color, Color::rgb(1, 2, 3), "currentcolor");
        assert_eq!(a.vertical_align, VerticalAlign::Length(10.0));
        assert_eq!(a.cursor, Cursor::Pointer);
        let b = s.style("b");
        assert_eq!(b.letter_spacing, 1.0, "inherited as a length");
        assert_eq!(b.text_transform, TextTransform::Uppercase);
        assert_eq!(b.word_break(), WordBreak::OverflowAnywhere);
        assert_eq!(b.list_style_type, CounterStyle::Square);
        assert_eq!(b.vertical_align, VerticalAlign::Baseline, "not inherited");
        assert_eq!(s.style("c").outline_width, 0.0, "no style, no width");
        assert_eq!(
            s.style("d").list_style_type,
            CounterStyle::None,
            "type and image none"
        );
    }

    #[test]
    fn background_layers_compute() {
        let s = Styled::new(
            "<div id=a style='color:blue; background: url(a.png) no-repeat 10px 20% / 50% auto padding-box, \
             linear-gradient(currentcolor, red), #fff'></div>",
        );
        let a = s.style("a");
        assert_eq!(a.background_color, Color::WHITE);
        assert_eq!(a.background_image.len(), 2);
        assert_eq!(a.background_image[0], BackgroundImage::Url("a.png".into()));
        let BackgroundImage::Linear { stops, .. } = &a.background_image[1] else {
            panic!("gradient");
        };
        assert_eq!(
            stops[0].color,
            Color::rgb(0, 0, 255),
            "currentcolor resolved"
        );
        assert_eq!(a.background_repeat[0], (Repeat::NoRepeat, Repeat::NoRepeat));
        assert_eq!(
            a.background_position[0],
            (LengthPct::Px(10.0), LengthPct::Percent(20.0))
        );
        assert_eq!(
            a.background_size[0],
            BackgroundSize::Explicit(Some(LengthPct::Percent(50.0)), None)
        );
        assert_eq!(a.background_clip[0], BackgroundClip::PaddingBox);
    }

    #[test]
    fn interaction_state_pseudo_classes() {
        let html = "<style>a:hover { color: red } div:hover > p { color: blue } \
                    input:focus { color: green } form:focus-within { color: navy } \
                    a:active { font-weight: 900 }</style>\
                    <div id=d><p id=p>x <a id=a href=x>l</a></p></div><form id=f><input id=i></form>";
        let doc = luma_html::parse(html);
        let find = |id: &str| {
            doc.descendants(doc.root())
                .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some(id)))
                .unwrap()
        };
        let style = |state: ElementState| {
            let env = MediaEnvironment {
                state,
                ..MediaEnvironment::default()
            };
            style_document_in(&doc, &[], &env)
        };
        let plain = style(ElementState::default());
        assert_eq!(plain.get(find("a")).unwrap().color, Color::rgb(0, 0, 0xEE));
        let hovered = style(ElementState {
            hover: Some(find("a")),
            active: Some(find("a")),
            focus: Some(find("i")),
        });
        assert_eq!(hovered.get(find("a")).unwrap().color, Color::rgb(255, 0, 0));
        assert_eq!(
            hovered.get(find("p")).unwrap().color,
            Color::rgb(0, 0, 255),
            "ancestors hover too"
        );
        assert_eq!(hovered.get(find("a")).unwrap().font_weight, 900);
        assert_eq!(hovered.get(find("i")).unwrap().color, Color::rgb(0, 128, 0));
        assert_eq!(hovered.get(find("f")).unwrap().color, Color::rgb(0, 0, 128));
        // Which elements' state matters.
        assert!(plain.depends_on_state(&doc, find("a"), StateKinds::HOVER));
        assert!(plain.depends_on_state(&doc, find("a"), StateKinds::ACTIVE));
        assert!(!plain.depends_on_state(&doc, find("a"), StateKinds::FOCUS));
        assert!(plain.depends_on_state(&doc, find("d"), StateKinds::HOVER));
        assert!(!plain.depends_on_state(&doc, find("p"), StateKinds::HOVER));
    }

    fn find(doc: &luma_dom::Document, id: &str) -> luma_dom::NodeId {
        doc.descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some(id)))
            .unwrap()
    }

    #[test]
    fn keyframe_animations_at_a_time() {
        let doc = luma_html::parse(
            "<style>@keyframes fade { from { opacity: 0 } to { opacity: 1 } }\
             @keyframes grow { 50% { width: 100px; color: red } }\
             #a { animation: fade 2s linear }\
             #b { width: 50px; animation: grow 4s linear 1s both }\
             #c { animation: fade 1s linear forwards; opacity: .5 }\
             #d { animation: missing 1s }</style>\
             <div id=a></div><div id=b></div><div id=c></div><div id=d></div>",
        );
        let at = |t: f32| {
            let mut tl = Timeline::new();
            tl.time = t;
            let s = style_document_at(&doc, &[], &MediaEnvironment::default(), &mut tl);
            (s, tl.is_animating())
        };
        let (s, moving) = at(0.0);
        assert!(moving);
        assert_eq!(s.get(find(&doc, "a")).unwrap().opacity, 0.0);
        assert_eq!(
            s.get(find(&doc, "b")).unwrap().width,
            Size::Length(LengthPct::Px(50.0)),
            "backwards fill: the element's own value"
        );
        let (s, _) = at(1.0);
        assert_eq!(s.get(find(&doc, "a")).unwrap().opacity, 0.5);
        let (s, _) = at(2.0);
        let b = s.get(find(&doc, "b")).unwrap();
        assert_eq!(
            b.width,
            Size::Length(LengthPct::Px(75.0)),
            "halfway to the 50% keyframe"
        );
        let (s, _) = at(3.0);
        let b = s.get(find(&doc, "b")).unwrap();
        assert_eq!(b.width, Size::Length(LengthPct::Px(100.0)));
        assert_eq!(b.color, Color::rgb(255, 0, 0), "discrete at the keyframe");
        let (s, moving) = at(10.0);
        assert!(!moving, "everything finished");
        assert_eq!(
            s.get(find(&doc, "a")).unwrap().opacity,
            1.0,
            "no fill: own value"
        );
        assert_eq!(
            s.get(find(&doc, "c")).unwrap().opacity,
            1.0,
            "forwards fill"
        );
        assert_eq!(s.get(find(&doc, "d")).unwrap().opacity, 1.0);
    }

    #[test]
    fn transitions_start_when_values_change() {
        let doc = luma_html::parse(
            "<style>#t { opacity: 1; transition: opacity 1s linear }\
             #t:hover { opacity: 0 }</style><div id=t></div>",
        );
        let t = find(&doc, "t");
        let mut tl = Timeline::new();
        let mut env = MediaEnvironment::default();
        let s = style_document_at(&doc, &[], &env, &mut tl);
        assert_eq!(s.get(t).unwrap().opacity, 1.0);
        assert!(!tl.is_animating());
        env.state.hover = Some(t);
        tl.time = 10.0;
        let s = style_document_at(&doc, &[], &env, &mut tl);
        assert_eq!(s.get(t).unwrap().opacity, 1.0, "starts at the old value");
        assert!(tl.is_animating());
        tl.time = 10.5;
        let s = style_document_at(&doc, &[], &env, &mut tl);
        assert_eq!(s.get(t).unwrap().opacity, 0.5);
        // Unhover halfway: back from where it is.
        env.state.hover = None;
        let s = style_document_at(&doc, &[], &env, &mut tl);
        assert_eq!(s.get(t).unwrap().opacity, 0.5);
        tl.time = 11.0;
        let s = style_document_at(&doc, &[], &env, &mut tl);
        assert_eq!(s.get(t).unwrap().opacity, 0.75);
        tl.time = 12.0;
        let s = style_document_at(&doc, &[], &env, &mut tl);
        assert_eq!(s.get(t).unwrap().opacity, 1.0);
        assert!(!tl.is_animating());
    }
}
