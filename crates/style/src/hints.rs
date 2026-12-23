//! Presentational hints: HTML attributes that act as CSS declarations.
//!
//! The [HTML rendering section][rendering] maps some attributes to CSS
//! properties. Such hints take part in the cascade as author-level
//! declarations that every author rule overrides ([CSS Cascade 4
//! §6.4.4][hints]).
//!
//! Implemented: `width` and `height` on `<img>`, which "map to the
//! dimension properties" ([HTML §15.4.3][dims]), and on `<svg>`, where
//! they are SVG geometry properties whose values are CSS lengths
//! ([SVG 2 §8.4][svgsize]); and the table attributes of [HTML
//! §15.3.8][tables]: `width`/`height` on tables, cells and columns,
//! `bgcolor`, `align`, `valign`, `nowrap`, `cellspacing`, `cellpadding`
//! and `border`.
//!
//! [rendering]: https://html.spec.whatwg.org/multipage/rendering.html
//! [hints]: https://www.w3.org/TR/css-cascade-4/#preshint
//! [dims]: https://html.spec.whatwg.org/multipage/rendering.html#maps-to-the-dimension-property
//! [svgsize]: https://www.w3.org/TR/SVG2/geometry.html#Sizing
//! [tables]: https://html.spec.whatwg.org/multipage/rendering.html#tables-2

use luma_dom::{Document, Element, NodeId};

use crate::properties::{PropertyDeclaration, parse_declaration};

/// The declarations the attributes of element `el` (node `id` of `doc`)
/// imply, in no particular order.
pub(crate) fn presentational_hints(
    doc: &Document,
    id: NodeId,
    el: &Element,
) -> Vec<PropertyDeclaration> {
    let mut css = String::new();
    let mut push = |property: &str, value: Option<String>| {
        if let Some(value) = value {
            css.push_str(&format!("{property}: {value};"));
        }
    };
    let name = el.name.as_str();
    match name {
        "img" | "video" | "table" | "col" | "colgroup" | "td" | "th" => {
            for property in ["width", "height"] {
                push(property, el.attr(property).and_then(nonzero_dimension));
            }
        }
        "svg" => {
            for property in ["width", "height"] {
                push(property, el.attr(property).and_then(svg_length));
            }
        }
        "tr" => push("height", el.attr("height").and_then(nonzero_dimension)),
        _ => {}
    }
    if matches!(
        name,
        "body" | "table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th"
    ) {
        push(
            "background-color",
            el.attr("bgcolor").and_then(legacy_color),
        );
    }
    if matches!(name, "thead" | "tbody" | "tfoot" | "tr" | "td" | "th") {
        push(
            "text-align",
            el.attr("align").and_then(|a| {
                let a = a.trim().to_ascii_lowercase();
                matches!(a.as_str(), "left" | "right" | "center" | "justify").then_some(a)
            }),
        );
        push(
            "vertical-align",
            el.attr("valign").and_then(|a| {
                let a = a.trim().to_ascii_lowercase();
                matches!(a.as_str(), "top" | "middle" | "bottom" | "baseline").then_some(a)
            }),
        );
    }
    if name == "table" {
        push(
            "border-spacing",
            el.attr("cellspacing").and_then(non_negative_px),
        );
        if let Some(border) = el.attr("border").map(table_border) {
            push("border-width", Some(format!("{border}px")));
            push("border-style", Some("outset".into()));
        }
        match el
            .attr("align")
            .map(|a| a.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("center") => {
                push("margin-left", Some("auto".into()));
                push("margin-right", Some("auto".into()));
            }
            Some(side @ ("left" | "right")) => push("float", Some(side.to_owned())),
            _ => {}
        }
    }
    if matches!(name, "td" | "th") {
        if el.attr("nowrap").is_some() {
            push("white-space", Some("nowrap".into()));
        }
        if let Some(table) = owning_table(doc, id) {
            push(
                "padding",
                table.attr("cellpadding").and_then(non_negative_px),
            );
            if table
                .attr("border")
                .map(table_border)
                .is_some_and(|b| b > 0)
            {
                push("border", Some("1px inset".into()));
            }
        }
    }
    if css.is_empty() {
        return Vec::new();
    }
    luma_css::parse_declaration_list(&css)
        .iter()
        .flat_map(parse_declaration)
        .collect()
}

/// The `<table>` a cell belongs to: its nearest table ancestor.
fn owning_table(doc: &Document, id: NodeId) -> Option<&Element> {
    let mut node = doc.get(id).parent();
    while let Some(n) = node {
        if let Some(el) = doc.element(n)
            && el.name == "table"
        {
            return Some(el);
        }
        node = doc.get(n).parent();
    }
    None
}

/// A table's `border` attribute in pixels: a non-negative integer, with
/// an empty or unparsable value meaning 1.
fn table_border(input: &str) -> u32 {
    let s = input.trim_start();
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return 1;
    }
    s[..digits].parse().unwrap_or(1).min(10_000)
}

/// [The rules for parsing non-negative integers][int], as a `px` length.
///
/// [int]: https://html.spec.whatwg.org/multipage/common-microsyntaxes.html#rules-for-parsing-non-negative-integers
fn non_negative_px(input: &str) -> Option<String> {
    let s = input.trim_start();
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    let n: u32 = s[..digits].parse().ok()?;
    Some(format!("{}px", n.min(100_000)))
}

/// A dimension value other than zero (`width`/`height` on tables and
/// cells ignore zero).
fn nonzero_dimension(input: &str) -> Option<String> {
    parse_dimension(input).filter(|d| !matches!(d.as_str(), "0px" | "0%"))
}

/// A `bgcolor` value as CSS: a colour keyword or `#rgb`/`#rrggbb`, with
/// the `#` optional for six hex digits as browsers allow. (The full
/// legacy colour parsing algorithm accepts more.)
fn legacy_color(input: &str) -> Option<String> {
    let v = input.trim();
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'#') {
        return None;
    }
    if v.len() == 6 && v.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(format!("#{v}"));
    }
    Some(v.to_owned())
}

/// [The rules for parsing dimension values][rules], returned as CSS: a
/// `px` length or a percentage. Leading whitespace is skipped and trailing
/// garbage ignored, so `" 120px"` is `120px` and `"50%x"` is `50%`.
///
/// [rules]: https://html.spec.whatwg.org/multipage/common-microsyntaxes.html#rules-for-parsing-dimension-values
fn parse_dimension(input: &str) -> Option<String> {
    let s = input.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let int_len = s.bytes().take_while(u8::is_ascii_digit).count();
    if int_len == 0 {
        return None;
    }
    let mut number = s[..int_len].trim_start_matches('0').to_owned();
    if number.is_empty() {
        number.push('0');
    }
    let mut rest = &s[int_len..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_len = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if frac_len > 0 {
            number.push('.');
            number.push_str(&after_dot[..frac_len]);
        }
        rest = &after_dot[frac_len..];
    }
    let unit = if rest.starts_with('%') { "%" } else { "px" };
    Some(format!("{number}{unit}"))
}

/// An SVG `width`/`height` value as CSS: a bare number means pixels;
/// anything else is passed on for the CSS parser to accept or reject.
/// Characters that could end the declaration are refused.
fn svg_length(input: &str) -> Option<String> {
    let v = input.trim();
    if v.is_empty() || v.contains([';', '{', '}', '!']) {
        return None;
    }
    match v.parse::<f32>() {
        Ok(n) if n.is_finite() => Some(format!("{n}px")),
        Ok(_) => None,
        Err(_) => Some(v.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimension_values() {
        let cases = [
            ("100", Some("100px")),
            ("  42", Some("42px")),
            ("120px", Some("120px")),
            ("50%", Some("50%")),
            ("12.5", Some("12.5px")),
            ("12.", Some("12px")),
            ("12.5%", Some("12.5%")),
            ("007", Some("7px")),
            ("0", Some("0px")),
            ("", None),
            ("auto", None),
            ("-5", None),
            (".5", None),
            ("x100", None),
        ];
        for (input, expected) in cases {
            assert_eq!(parse_dimension(input).as_deref(), expected, "{input:?}");
        }
    }

    #[test]
    fn svg_lengths() {
        assert_eq!(svg_length("24").as_deref(), Some("24px"));
        assert_eq!(svg_length(" 1.5 ").as_deref(), Some("1.5px"));
        assert_eq!(svg_length("2em").as_deref(), Some("2em"));
        assert_eq!(svg_length("50%").as_deref(), Some("50%"));
        assert_eq!(svg_length("1px; display: none"), None);
        assert_eq!(svg_length(""), None);
    }

    #[test]
    fn img_and_svg_get_dimension_hints() {
        let doc = luma_html::parse("<img width=10 height=20><div width=10></div>");
        let hints = |name: &str| {
            let id = doc
                .descendants(doc.root())
                .find(|&id| doc.element(id).is_some_and(|e| e.name == name))
                .unwrap();
            presentational_hints(&doc, id, doc.element(id).unwrap()).len()
        };
        assert_eq!(hints("img"), 2);
        assert_eq!(hints("div"), 0);
        let doc = luma_html::parse("<svg width=24 height='2em'></svg>");
        let svg = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.name == "svg"))
            .unwrap();
        assert_eq!(
            presentational_hints(&doc, svg, doc.element(svg).unwrap()).len(),
            2
        );
    }

    #[test]
    fn table_attributes() {
        let doc = luma_html::parse(
            "<table width=0 cellspacing=4 cellpadding='3x' border bgcolor=ffcc00 align=center>\
             <tr valign=top><td nowrap align=RIGHT width=50%>x</table>",
        );
        let find = |name: &str| {
            doc.descendants(doc.root())
                .find(|&id| doc.element(id).is_some_and(|e| e.name == name))
                .unwrap()
        };
        let names = |name: &str| {
            let id = find(name);
            let mut v: Vec<String> = presentational_hints(&doc, id, doc.element(id).unwrap())
                .iter()
                .map(|d| format!("{:?}", d.longhand))
                .collect();
            v.sort();
            v
        };
        let table = names("table");
        assert!(!table.contains(&"Width".to_owned()), "width=0 is ignored");
        for p in [
            "BorderSpacing",
            "BorderTopWidth",
            "BackgroundColor",
            "MarginLeft",
        ] {
            assert!(table.contains(&p.to_owned()), "{p} in {table:?}");
        }
        let td = names("td");
        for p in [
            "PaddingTop",
            "BorderTopStyle",
            "WhiteSpace",
            "TextAlign",
            "Width",
        ] {
            assert!(td.contains(&p.to_owned()), "{p} in {td:?}");
        }
        assert_eq!(names("tr"), ["VerticalAlign"]);
        assert_eq!(legacy_color("ffcc00").as_deref(), Some("#ffcc00"));
        assert_eq!(legacy_color("red; x"), None);
        assert_eq!(table_border(""), 1);
        assert_eq!(table_border("0"), 0);
    }
}
