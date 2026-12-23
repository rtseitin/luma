//! A small, non-validating [XML 1.0][xml] parser that builds a
//! [`Document`].
//!
//! It handles what SVG files contain: elements, attributes, text, CDATA
//! sections, comments, processing instructions (including the XML
//! declaration), the five predefined entities, and numeric character
//! references. A DOCTYPE is skipped without reading its internal subset,
//! so custom entities are never defined or expanded: entity-expansion
//! ("billion laughs") attacks have nothing to work with.
//!
//! Names keep their case and any prefix exactly as written (`xlink:href`);
//! namespaces are not resolved. XML is not error-tolerant, so the first
//! well-formedness error ends parsing.
//!
//! [xml]: https://www.w3.org/TR/xml/

use luma_dom::{Attribute, Document, NodeId};

/// Elements nested deeper than this are rejected.
pub const MAX_DEPTH: usize = 256;

/// A well-formedness error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlError {
    /// Byte offset in the input where the problem was found.
    pub offset: usize,
    /// What was wrong.
    pub message: &'static str,
}

/// Parse `source` into a document whose root node has the root element as
/// its only element child. Text outside the root element is dropped.
pub fn parse_xml(source: &str) -> Result<Document, XmlError> {
    let mut p = Parser {
        src: source,
        pos: 0,
        doc: Document::new(),
        open: Vec::new(),
        root_seen: false,
    };
    p.skip_bom();
    p.run()?;
    Ok(p.doc)
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    doc: Document,
    /// Open elements with their names.
    open: Vec<(NodeId, String)>,
    root_seen: bool,
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

/// Characters that end a name (a deliberately loose reading of the XML
/// `Name` production: anything that isn't markup or whitespace).
fn ends_name(c: char) -> bool {
    is_space(c) || matches!(c, '/' | '>' | '=' | '<' | '"' | '\'' | '&' | '?' | '!')
}

impl Parser<'_> {
    fn rest(&self) -> &str {
        &self.src[self.pos..]
    }

    fn err<T>(&self, message: &'static str) -> Result<T, XmlError> {
        Err(XmlError {
            offset: self.pos,
            message,
        })
    }

    fn skip_bom(&mut self) {
        if self.rest().starts_with('\u{FEFF}') {
            self.pos += '\u{FEFF}'.len_utf8();
        }
    }

    fn skip_space(&mut self) {
        let n = self.rest().len() - self.rest().trim_start_matches(is_space).len();
        self.pos += n;
    }

    /// Skip past the next occurrence of `end`. On failure the error points
    /// at `start`, where the unterminated construct began.
    fn skip_past(
        &mut self,
        end: &str,
        start: usize,
        message: &'static str,
    ) -> Result<(), XmlError> {
        match self.rest().find(end) {
            Some(i) => {
                self.pos += i + end.len();
                Ok(())
            }
            None => Err(XmlError {
                offset: start,
                message,
            }),
        }
    }

    fn run(&mut self) -> Result<(), XmlError> {
        while self.pos < self.src.len() {
            let rest = self.rest();
            let at = self.pos;
            if rest.starts_with("<!--") {
                self.pos += 4;
                self.skip_past("-->", at, "unterminated comment")?;
            } else if rest.starts_with("<?") {
                self.pos += 2;
                self.skip_past("?>", at, "unterminated processing instruction")?;
            } else if rest.starts_with("<![CDATA[") {
                if self.open.is_empty() {
                    return self.err("CDATA outside the root element");
                }
                let start = self.pos + 9;
                self.pos = start;
                self.skip_past("]]>", at, "unterminated CDATA section")?;
                let text = &self.src[start..self.pos - 3];
                self.append_text(text);
            } else if rest.starts_with("<!DOCTYPE") {
                self.skip_doctype()?;
            } else if rest.starts_with("</") {
                self.end_tag()?;
            } else if rest.starts_with('<') {
                self.start_tag()?;
            } else {
                self.text()?;
            }
        }
        if !self.open.is_empty() {
            return self.err("unclosed element");
        }
        if !self.root_seen {
            return self.err("no root element");
        }
        Ok(())
    }

    /// `<!DOCTYPE …>`, possibly with an internal subset in `[…]`, which is
    /// skipped unread (quoted strings inside it may contain `]` or `>`).
    fn skip_doctype(&mut self) -> Result<(), XmlError> {
        if self.root_seen {
            return self.err("DOCTYPE after the root element");
        }
        let mut in_subset = false;
        let mut quote: Option<char> = None;
        let start = self.pos;
        for (i, c) in self.src[start..].char_indices() {
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), _) => {}
                (None, '"' | '\'') => quote = Some(c),
                (None, '[') => in_subset = true,
                (None, ']') => in_subset = false,
                (None, '>') if !in_subset => {
                    self.pos = start + i + 1;
                    return Ok(());
                }
                _ => {}
            }
        }
        self.err("unterminated DOCTYPE")
    }

    fn name(&mut self) -> Result<String, XmlError> {
        let rest = self.rest();
        let len = rest.find(ends_name).unwrap_or(rest.len());
        if len == 0 {
            return self.err("expected a name");
        }
        let name = rest[..len].to_owned();
        if name.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.') {
            return self.err("invalid name");
        }
        self.pos += len;
        Ok(name)
    }

    fn start_tag(&mut self) -> Result<(), XmlError> {
        if self.open.is_empty() && self.root_seen {
            return self.err("content after the root element");
        }
        if self.open.len() >= MAX_DEPTH {
            return self.err("elements nested too deeply");
        }
        self.pos += 1; // <
        let name = self.name()?;
        let mut attrs: Vec<Attribute> = Vec::new();
        loop {
            let before = self.pos;
            self.skip_space();
            let rest = self.rest();
            if rest.starts_with("/>") {
                self.pos += 2;
                self.open_element(name, attrs);
                self.open.pop();
                return Ok(());
            }
            if rest.starts_with('>') {
                self.pos += 1;
                self.open_element(name, attrs);
                return Ok(());
            }
            if rest.is_empty() {
                return self.err("unterminated start tag");
            }
            if self.pos == before {
                return self.err("expected whitespace before attribute");
            }
            let attr_name = self.name()?;
            self.skip_space();
            if !self.rest().starts_with('=') {
                return self.err("expected `=` after attribute name");
            }
            self.pos += 1;
            self.skip_space();
            let value = self.attr_value()?;
            if attrs.iter().any(|a| a.name == attr_name) {
                return self.err("duplicate attribute");
            }
            attrs.push(Attribute::new(attr_name, value));
        }
    }

    fn open_element(&mut self, name: String, attrs: Vec<Attribute>) {
        let id = self.doc.create_element(&name, attrs);
        let parent = self.open.last().map_or(self.doc.root(), |(id, _)| *id);
        self.doc.append_child(parent, id);
        self.open.push((id, name));
        self.root_seen = true;
    }

    /// A quoted attribute value with references decoded and whitespace
    /// characters normalised to spaces (XML §3.3.3).
    fn attr_value(&mut self) -> Result<String, XmlError> {
        let Some(quote) = self
            .rest()
            .chars()
            .next()
            .filter(|c| matches!(c, '"' | '\''))
        else {
            return self.err("expected a quoted attribute value");
        };
        self.pos += 1;
        let Some(len) = self.rest().find(quote) else {
            return self.err("unterminated attribute value");
        };
        let raw_start = self.pos;
        let raw = &self.src[raw_start..raw_start + len];
        if let Some(i) = raw.find('<') {
            self.pos = raw_start + i;
            return self.err("`<` in attribute value");
        }
        let decoded = decode(raw, raw_start)?;
        self.pos = raw_start + len + 1;
        Ok(decoded.replace(['\t', '\n', '\r'], " "))
    }

    fn end_tag(&mut self) -> Result<(), XmlError> {
        let start = self.pos;
        self.pos += 2;
        let name = self.name()?;
        self.skip_space();
        if !self.rest().starts_with('>') {
            return self.err("expected `>` to end the end tag");
        }
        self.pos += 1;
        match self.open.pop() {
            Some((_, open)) if open == name => Ok(()),
            _ => Err(XmlError {
                offset: start,
                message: "mismatched end tag",
            }),
        }
    }

    fn text(&mut self) -> Result<(), XmlError> {
        let start = self.pos;
        let len = self.rest().find('<').unwrap_or(self.rest().len());
        let raw = &self.src[start..start + len];
        self.pos += len;
        if self.open.is_empty() {
            if raw.trim_matches(is_space).is_empty() {
                return Ok(());
            }
            return Err(XmlError {
                offset: start,
                message: "text outside the root element",
            });
        }
        let text = decode(raw, start)?;
        self.append_text(&text);
        Ok(())
    }

    fn append_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(&(parent, _)) = self.open.last() {
            self.doc.append_text(parent, text);
        }
    }
}

/// Decode entity and character references in `raw`, which starts at byte
/// `offset` of the input (for error positions).
fn decode(raw: &str, offset: usize) -> Result<String, XmlError> {
    if !raw.contains('&') {
        return Ok(raw.to_owned());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let at = offset + (raw.len() - rest.len()) + amp;
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            return Err(XmlError {
                offset: at,
                message: "unterminated reference",
            });
        };
        let name = &after[..semi];
        let c = match name {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => {
                let code = if let Some(hex) = name.strip_prefix("#x") {
                    u32::from_str_radix(hex, 16).ok()
                } else if let Some(dec) = name.strip_prefix('#') {
                    dec.parse::<u32>().ok()
                } else {
                    return Err(XmlError {
                        offset: at,
                        message: "unknown entity",
                    });
                };
                code.filter(|&c| c != 0).and_then(char::from_u32)
            }
        };
        let Some(c) = c else {
            return Err(XmlError {
                offset: at,
                message: "invalid character reference",
            });
        };
        out.push(c);
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(doc: &Document) -> NodeId {
        doc.children(doc.root())
            .find(|&id| doc.element(id).is_some())
            .unwrap()
    }

    fn err(src: &str) -> XmlError {
        parse_xml(src).expect_err(src)
    }

    #[test]
    fn elements_attributes_and_text() {
        let doc = parse_xml(
            "\u{FEFF}<?xml version='1.0'?>\n<!-- hi -->\n\
             <svg viewBox=\"0 0 10 10\" xlink:href='#a'><g><path d='M0 0'/></g>t</svg>\n",
        )
        .unwrap();
        let svg = root(&doc);
        let el = doc.element(svg).unwrap();
        assert_eq!(el.name, "svg");
        assert_eq!(el.attr("viewBox"), Some("0 0 10 10"));
        assert_eq!(el.attr("xlink:href"), Some("#a"));
        assert_eq!(doc.text_content(svg), "t");
        let names: Vec<_> = doc
            .descendants(svg)
            .filter_map(|id| doc.element(id).map(|e| e.name.clone()))
            .collect();
        assert_eq!(names, ["g", "path"]);
    }

    #[test]
    fn references_and_cdata_decode() {
        let doc = parse_xml(
            "<a t='&lt;&amp;&#65;&#x42;&quot;&apos;\n'>x&gt;y<![CDATA[<raw & stuff>]]></a>",
        )
        .unwrap();
        let a = root(&doc);
        assert_eq!(doc.element(a).unwrap().attr("t"), Some("<&AB\"' "));
        assert_eq!(doc.text_content(a), "x>y<raw & stuff>");
    }

    #[test]
    fn doctype_entities_are_never_expanded() {
        let lol = "<!DOCTYPE lolz [<!ENTITY lol \"lol\"><!ENTITY lol2 \"&lol;&lol;\">]>\
                   <lolz>&lol2;</lolz>";
        assert_eq!(err(lol).message, "unknown entity");
        // A DOCTYPE with `>` and `]` inside quotes is skipped intact.
        let doc = parse_xml("<!DOCTYPE svg [<!ENTITY a \"]>\">]><svg/>").unwrap();
        assert_eq!(doc.element(root(&doc)).unwrap().name, "svg");
    }

    #[test]
    fn well_formedness_errors_have_offsets() {
        let cases = [
            ("<a><b></a>", 6, "mismatched end tag"),
            ("<a>", 3, "unclosed element"),
            ("<a x=1/>", 5, "expected a quoted attribute value"),
            ("<a x='1' x='2'/>", 14, "duplicate attribute"),
            ("<a x='1'y='2'/>", 8, "expected whitespace before attribute"),
            ("<a x='<'/>", 6, "`<` in attribute value"),
            ("<a><!-- x</a>", 3, "unterminated comment"),
            ("<a>&nope;</a>", 3, "unknown entity"),
            ("<a>&#0;</a>", 3, "invalid character reference"),
            ("<a>&amp</a>", 3, "unterminated reference"),
            ("<a/><b/>", 4, "content after the root element"),
            ("<a/>junk", 4, "text outside the root element"),
            ("", 0, "no root element"),
            ("<1a/>", 1, "invalid name"),
        ];
        for (src, offset, message) in cases {
            assert_eq!(err(src), XmlError { offset, message }, "{src:?}");
        }
    }

    #[test]
    fn nesting_is_limited() {
        let deep = "<a>".repeat(MAX_DEPTH + 1) + &"</a>".repeat(MAX_DEPTH + 1);
        assert_eq!(err(&deep).message, "elements nested too deeply");
        let ok = "<a>".repeat(MAX_DEPTH) + &"</a>".repeat(MAX_DEPTH);
        assert!(parse_xml(&ok).is_ok());
    }

    #[test]
    fn arbitrary_input_never_panics() {
        let samples = [
            "<",
            "<a",
            "<a ",
            "<a x",
            "<a x=",
            "<a x='",
            "</",
            "</a",
            "<!",
            "<!-",
            "<?",
            "<![CDATA[",
            "&",
            "<a>&#x",
            "<a>&#xFFFFFFFFF;</a>",
            "<a>\u{0}</a>",
            "<é/>",
            "<a b='&#55296;'/>",
        ];
        for s in samples {
            let _ = parse_xml(s);
        }
    }
}
