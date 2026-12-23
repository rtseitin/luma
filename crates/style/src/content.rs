//! Generated content: the `content` property, counters, and quotes, per
//! [CSS Generated Content 3][gc] and [CSS Lists 3 §4][counters].
//!
//! [gc]: https://www.w3.org/TR/css-content-3/
//! [counters]: https://www.w3.org/TR/css-lists-3/#auto-numbering
//!
//! `content` keeps its items until the style pass, which knows the
//! element (for `attr()`), the counters in scope and the quote depth, and
//! turns them into the text of a `::before` or `::after` box.
//!
//! Simplifications: `url()` images are dropped, and quotes are a fixed
//! `“ ” ‘ ’` set.

use luma_css::{ComponentValue, Token};
use luma_dom::{Document, NodeId};

/// How a counter is formatted (a subset of `<counter-style>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CounterStyle {
    /// `decimal`
    Decimal,
    /// `decimal-leading-zero`
    DecimalLeadingZero,
    /// `lower-roman`
    LowerRoman,
    /// `upper-roman`
    UpperRoman,
    /// `lower-alpha`, `lower-latin`
    LowerAlpha,
    /// `upper-alpha`, `upper-latin`
    UpperAlpha,
    /// `lower-greek`
    LowerGreek,
    /// `disc`
    Disc,
    /// `circle`
    Circle,
    /// `square`
    Square,
    /// `none`
    None,
}

impl CounterStyle {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Some(match name.to_ascii_lowercase().as_str() {
            "decimal" => Self::Decimal,
            "decimal-leading-zero" => Self::DecimalLeadingZero,
            "lower-roman" => Self::LowerRoman,
            "upper-roman" => Self::UpperRoman,
            "lower-alpha" | "lower-latin" => Self::LowerAlpha,
            "upper-alpha" | "upper-latin" => Self::UpperAlpha,
            "lower-greek" => Self::LowerGreek,
            "disc" => Self::Disc,
            "circle" => Self::Circle,
            "square" => Self::Square,
            "none" => Self::None,
            _ => return None,
        })
    }

    /// Format `n`. Styles with a limited range fall back to decimal
    /// outside it.
    pub fn format(self, n: i32) -> String {
        let alphabetic = |n: i32, letters: &[char]| -> Option<String> {
            if n < 1 {
                return None;
            }
            let mut n = n as u32;
            let base = letters.len() as u32;
            let mut out = Vec::new();
            while n > 0 {
                n -= 1;
                out.push(letters[(n % base) as usize]);
                n /= base;
            }
            Some(out.into_iter().rev().collect())
        };
        let roman = |n: i32| -> Option<String> {
            if !(1..4000).contains(&n) {
                return None;
            }
            let table = [
                (1000, "m"),
                (900, "cm"),
                (500, "d"),
                (400, "cd"),
                (100, "c"),
                (90, "xc"),
                (50, "l"),
                (40, "xl"),
                (10, "x"),
                (9, "ix"),
                (5, "v"),
                (4, "iv"),
                (1, "i"),
            ];
            let mut n = n;
            let mut out = String::new();
            for (v, s) in table {
                while n >= v {
                    out.push_str(s);
                    n -= v;
                }
            }
            Some(out)
        };
        let latin: Vec<char> = ('a'..='z').collect();
        let greek: Vec<char> = "αβγδεζηθικλμνξοπρστυφχψω".chars().collect();
        let formatted = match self {
            Self::Decimal => None,
            Self::DecimalLeadingZero => Some(if (0..10).contains(&n) {
                format!("0{n}")
            } else {
                n.to_string()
            }),
            Self::LowerRoman => roman(n),
            Self::UpperRoman => roman(n).map(|s| s.to_ascii_uppercase()),
            Self::LowerAlpha => alphabetic(n, &latin),
            Self::UpperAlpha => alphabetic(n, &latin).map(|s| s.to_ascii_uppercase()),
            Self::LowerGreek => alphabetic(n, &greek),
            Self::Disc => Some("\u{2022}".to_owned()),
            Self::Circle => Some("\u{25E6}".to_owned()),
            Self::Square => Some("\u{25AA}".to_owned()),
            Self::None => Some(String::new()),
        };
        formatted.unwrap_or_else(|| n.to_string())
    }
}

/// One item of a `content` list.
#[derive(Debug, Clone, PartialEq)]
pub enum ContentItem {
    /// A string.
    Str(String),
    /// `attr(name)`: the originating element's attribute, or nothing.
    Attr(String),
    /// `open-quote`
    OpenQuote,
    /// `close-quote`
    CloseQuote,
    /// `no-open-quote`
    NoOpenQuote,
    /// `no-close-quote`
    NoCloseQuote,
    /// `counter(name, style)`
    Counter(String, CounterStyle),
    /// `counters(name, separator, style)`
    Counters(String, String, CounterStyle),
}

/// The `content` property.
#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    /// `normal`: no generated box for `::before`/`::after`.
    Normal,
    /// `none`: likewise.
    None,
    /// A list of items (possibly empty text, `""`, which still makes a
    /// box).
    Items(Vec<ContentItem>),
}

/// Parse `content`. A `/ alt text` part is accepted and ignored, and so
/// are `url()` images.
pub(crate) fn parse_content(v: &[ComponentValue]) -> Option<Content> {
    let v = match v
        .iter()
        .position(|cv| matches!(cv, ComponentValue::Token(Token::Delim('/'))))
    {
        Some(i) => &v[..i],
        None => v,
    };
    if let [cv] = v
        && let Some(kw) = cv.as_ident()
    {
        match kw.to_ascii_lowercase().as_str() {
            "normal" => return Some(Content::Normal),
            "none" => return Some(Content::None),
            _ => {}
        }
    }
    if v.is_empty() {
        return None;
    }
    let mut items = Vec::new();
    for cv in v {
        let item = match cv {
            ComponentValue::Token(Token::Str(s)) => ContentItem::Str(s.clone()),
            ComponentValue::Token(Token::Url(_)) => continue,
            ComponentValue::Token(Token::Ident(kw)) => match kw.to_ascii_lowercase().as_str() {
                "open-quote" => ContentItem::OpenQuote,
                "close-quote" => ContentItem::CloseQuote,
                "no-open-quote" => ContentItem::NoOpenQuote,
                "no-close-quote" => ContentItem::NoCloseQuote,
                _ => return None,
            },
            ComponentValue::Function { name, args } => {
                let groups: Vec<Vec<&ComponentValue>> = args
                    .split(|a| matches!(a, ComponentValue::Token(Token::Comma)))
                    .map(|g| g.iter().filter(|a| !a.is_whitespace()).collect())
                    .collect();
                let ident_of = |g: &Vec<&ComponentValue>| match g.as_slice() {
                    [cv] => cv.as_ident().map(str::to_owned),
                    _ => None,
                };
                let style_of = |g: Option<&Vec<&ComponentValue>>| match g {
                    None => Some(CounterStyle::Decimal),
                    Some(g) => CounterStyle::from_name(&ident_of(g)?),
                };
                match name.to_ascii_lowercase().as_str() {
                    "attr" => ContentItem::Attr(ident_of(groups.first()?)?.to_ascii_lowercase()),
                    "counter" if (1..=2).contains(&groups.len()) => {
                        ContentItem::Counter(ident_of(&groups[0])?, style_of(groups.get(1))?)
                    }
                    "counters" if (2..=3).contains(&groups.len()) => {
                        let separator = match groups[1].as_slice() {
                            [ComponentValue::Token(Token::Str(s))] => s.clone(),
                            _ => return None,
                        };
                        ContentItem::Counters(
                            ident_of(&groups[0])?,
                            separator,
                            style_of(groups.get(2))?,
                        )
                    }
                    "url" | "image" | "image-set" | "linear-gradient" => continue,
                    _ => return None,
                }
            }
            _ => return None,
        };
        items.push(item);
    }
    Some(Content::Items(items))
}

/// Parse `counter-reset`/`counter-set` (default value 0) or
/// `counter-increment` (default 1): `none` or `[<name> <integer>?]+`.
pub(crate) fn parse_counter_list(v: &[ComponentValue], default: i32) -> Option<Vec<(String, i32)>> {
    if let [cv] = v
        && cv
            .as_ident()
            .is_some_and(|s| s.eq_ignore_ascii_case("none"))
    {
        return Some(Vec::new());
    }
    let mut out: Vec<(String, i32)> = Vec::new();
    for cv in v {
        match cv {
            ComponentValue::Token(Token::Ident(name)) => {
                let lower = name.to_ascii_lowercase();
                if matches!(lower.as_str(), "none" | "inherit" | "initial" | "unset") {
                    return None;
                }
                out.push((name.clone(), default));
            }
            ComponentValue::Token(Token::Number {
                value,
                is_integer: true,
            }) => {
                let last = out.last_mut()?;
                last.1 = value.clamp(i32::MIN as f32, i32::MAX as f32) as i32;
            }
            _ => return None,
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Counters and quotes, carried through the document in tree order.
#[derive(Debug, Default)]
pub(crate) struct GeneratedState {
    /// Counter instances, innermost last: name, value, and the element
    /// whose children (and their descendants) see it.
    counters: Vec<(String, i32, Option<NodeId>)>,
    quote_depth: usize,
}

impl GeneratedState {
    /// Drop counters whose scope doesn't contain an element whose parent
    /// is `parent`.
    pub(crate) fn enter(&mut self, doc: &Document, parent: Option<NodeId>) {
        self.counters
            .retain(|&(_, _, scope)| match (scope, parent) {
                (None, _) => true,
                (Some(s), Some(p)) => s == p || doc.ancestors(p).any(|a| a == s),
                (Some(_), None) => false,
            });
    }

    /// Apply an element's (or pseudo-element's) counter properties. New
    /// counters are scoped to `scope`: the element's parent for the
    /// element, the element itself for its pseudo-elements.
    pub(crate) fn apply(
        &mut self,
        scope: Option<NodeId>,
        reset: &[(String, i32)],
        increment: &[(String, i32)],
        set: &[(String, i32)],
    ) {
        for (name, value) in reset {
            self.counters.push((name.clone(), *value, scope));
        }
        for (name, by) in increment {
            match self.innermost(name) {
                Some(i) => self.counters[i].1 = self.counters[i].1.saturating_add(*by),
                None => self.counters.push((name.clone(), *by, scope)),
            }
        }
        for (name, value) in set {
            match self.innermost(name) {
                Some(i) => self.counters[i].1 = *value,
                None => self.counters.push((name.clone(), *value, scope)),
            }
        }
    }

    fn innermost(&self, name: &str) -> Option<usize> {
        self.counters.iter().rposition(|(n, ..)| n == name)
    }

    /// The text of `items` for a pseudo-element of `element`.
    pub(crate) fn text(
        &mut self,
        items: &[ContentItem],
        doc: &Document,
        element: NodeId,
    ) -> String {
        let mut out = String::new();
        for item in items {
            match item {
                ContentItem::Str(s) => out.push_str(s),
                ContentItem::Attr(name) => {
                    if let Some(v) = doc.element(element).and_then(|e| e.attr(name)) {
                        out.push_str(v);
                    }
                }
                ContentItem::OpenQuote => {
                    out.push(if self.quote_depth == 0 {
                        '\u{201C}'
                    } else {
                        '\u{2018}'
                    });
                    self.quote_depth += 1;
                }
                ContentItem::CloseQuote => {
                    if self.quote_depth > 0 {
                        self.quote_depth -= 1;
                        out.push(if self.quote_depth == 0 {
                            '\u{201D}'
                        } else {
                            '\u{2019}'
                        });
                    }
                }
                ContentItem::NoOpenQuote => self.quote_depth += 1,
                ContentItem::NoCloseQuote => self.quote_depth = self.quote_depth.saturating_sub(1),
                ContentItem::Counter(name, style) => {
                    let value = self.innermost(name).map_or(0, |i| self.counters[i].1);
                    out.push_str(&style.format(value));
                }
                ContentItem::Counters(name, separator, style) => {
                    let values: Vec<String> = self
                        .counters
                        .iter()
                        .filter(|(n, ..)| n == name)
                        .map(|&(_, v, _)| style.format(v))
                        .collect();
                    if values.is_empty() {
                        out.push_str(&style.format(0));
                    } else {
                        out.push_str(&values.join(separator));
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content(src: &str) -> Option<Content> {
        let d = luma_css::parse_declaration_list(&format!("content: {src}"));
        parse_content(&d.first()?.value)
    }

    #[test]
    fn parses_items() {
        assert_eq!(content("normal"), Some(Content::Normal));
        assert_eq!(content("none"), Some(Content::None));
        assert_eq!(
            content("\"\""),
            Some(Content::Items(vec![ContentItem::Str(String::new())]))
        );
        assert_eq!(
            content("\"\\2014 \" attr(TITLE) open-quote counter(x, upper-roman)"),
            Some(Content::Items(vec![
                ContentItem::Str("\u{2014}".into()),
                ContentItem::Attr("title".into()),
                ContentItem::OpenQuote,
                ContentItem::Counter("x".into(), CounterStyle::UpperRoman),
            ]))
        );
        assert_eq!(
            content("counters(item, \".\") / \"alt\""),
            Some(Content::Items(vec![ContentItem::Counters(
                "item".into(),
                ".".into(),
                CounterStyle::Decimal
            )]))
        );
        assert_eq!(content("url(x.png)"), Some(Content::Items(vec![])));
        assert_eq!(content("bogus"), None);
        assert_eq!(content("counter(x, fancy)"), None);
    }

    #[test]
    fn counter_lists() {
        let parse = |src: &str, d| {
            let decls = luma_css::parse_declaration_list(&format!("x: {src}"));
            parse_counter_list(&decls[0].value, d)
        };
        assert_eq!(
            parse("a b 3", 1),
            Some(vec![("a".into(), 1), ("b".into(), 3)])
        );
        assert_eq!(parse("none", 0), Some(vec![]));
        assert_eq!(parse("3", 0), None);
        assert_eq!(parse("a 1.5", 0), None);
    }

    #[test]
    fn formats() {
        assert_eq!(CounterStyle::LowerRoman.format(1994), "mcmxciv");
        assert_eq!(CounterStyle::UpperAlpha.format(28), "AB");
        assert_eq!(
            CounterStyle::LowerAlpha.format(0),
            "0",
            "out of range: decimal"
        );
        assert_eq!(CounterStyle::DecimalLeadingZero.format(7), "07");
        assert_eq!(CounterStyle::LowerGreek.format(2), "β");
        assert_eq!(CounterStyle::Decimal.format(-3), "-3");
    }
}
