//! Rule and declaration parsing, following CSS Syntax Module Level 3 §5.
//!
//! Tokens are first grouped into component values (tokens plus nested
//! `{}`/`[]`/`()` blocks and functions); rules, selectors, and declarations
//! are then parsed from those.

use crate::media::{self, MediaQuery};
use crate::selector::{self, Selector};
use crate::supports::{self, SupportsCondition};
use crate::tokenizer::{Token, tokenize};

/// Which bracket pair a block uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    /// `{ ... }`
    Curly,
    /// `[ ... ]`
    Square,
    /// `( ... )`
    Paren,
}

/// A token or a nested structure, the unit that preludes and declaration
/// values are made of.
#[derive(Debug, Clone, PartialEq)]
pub enum ComponentValue {
    /// A plain token (never an opening bracket or function token).
    Token(Token),
    /// `name(args)`.
    Function {
        /// Function name as written.
        name: String,
        /// Arguments, including whitespace and comma tokens.
        args: Vec<ComponentValue>,
    },
    /// A bracketed block.
    Block {
        /// Bracket type.
        kind: BlockKind,
        /// Contents, including whitespace tokens.
        content: Vec<ComponentValue>,
    },
}

impl ComponentValue {
    /// Whether this is a whitespace token.
    pub fn is_whitespace(&self) -> bool {
        matches!(self, ComponentValue::Token(Token::Whitespace))
    }

    /// The identifier text, if this is an ident token.
    pub fn as_ident(&self) -> Option<&str> {
        match self {
            ComponentValue::Token(Token::Ident(s)) => Some(s),
            _ => None,
        }
    }

    /// Serialize back to CSS text (approximately).
    pub fn to_css(&self, out: &mut String) {
        match self {
            ComponentValue::Token(t) => out.push_str(&t.to_string()),
            ComponentValue::Function { name, args } => {
                out.push_str(name);
                out.push('(');
                for a in args {
                    a.to_css(out);
                }
                out.push(')');
            }
            ComponentValue::Block { kind, content } => {
                let (open, close) = match kind {
                    BlockKind::Curly => ('{', '}'),
                    BlockKind::Square => ('[', ']'),
                    BlockKind::Paren => ('(', ')'),
                };
                out.push(open);
                for c in content {
                    c.to_css(out);
                }
                out.push(close);
            }
        }
    }
}

/// A problem recovered from while parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CssError {
    /// Short description.
    pub message: &'static str,
}

/// A parsed stylesheet.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stylesheet {
    /// Top-level rules in source order.
    pub rules: Vec<Rule>,
    /// The index of the document node the sheet belongs to (its `<link>`,
    /// or the `<style>` that imports it): where it stands in the cascade.
    pub owner: Option<usize>,
}

/// A rule in a stylesheet.
#[derive(Debug, Clone, PartialEq)]
pub enum Rule {
    /// `selectors { declarations }`
    Style(StyleRule),
    /// `@media queries { rules }`
    Media(MediaRule),
    /// `@supports condition { rules }`
    Supports(SupportsRule),
    /// `@layer name? { rules }`
    Layer(LayerRule),
    /// `@layer a, b.c;`: declares layers (and so their order) without
    /// rules.
    LayerStatement(Vec<LayerName>),
    /// `@container name? condition { rules }`.
    Container(ContainerRule),
    /// `@import url [layer[(name)]] [supports(...)] [media];`. The parser
    /// can't fetch; loaders replace it with the imported sheet's rules.
    Import(ImportRule),
    /// `@font-face { descriptors }`.
    FontFace(Vec<Declaration>),
    /// `@keyframes name { offsets { declarations } ... }`.
    Keyframes(KeyframesRule),
    /// `@property --name { inherits: ...; initial-value: ... }`.
    Property(PropertyRule),
}

/// A `@property` rule. The `syntax` descriptor is ignored.
#[derive(Debug, Clone, PartialEq)]
pub struct PropertyRule {
    /// Whether the custom property inherits.
    pub inherits: bool,
    /// The property set to its initial value (`initial` if it has none).
    pub initial: Declaration,
}

/// A `@keyframes` rule.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyframesRule {
    /// The animation name, as written (case-sensitive).
    pub name: String,
    /// The keyframe blocks in source order.
    pub frames: Vec<Keyframe>,
}

/// One keyframe block: `from, 50% { ... }`.
#[derive(Debug, Clone, PartialEq)]
pub struct Keyframe {
    /// Its offsets, `0.0..=1.0` (`from` is 0, `to` is 1).
    pub offsets: Vec<f32>,
    /// Its declarations.
    pub declarations: Vec<Declaration>,
}

/// An `@import` rule.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportRule {
    /// The URL as written.
    pub url: String,
    /// `layer` (`Some(None)`, anonymous) or `layer(name)`.
    pub layer: Option<Option<LayerName>>,
    /// A `supports(...)` condition.
    pub supports: Option<SupportsCondition>,
    /// The media query list (`all` if empty).
    pub media: Vec<MediaQuery>,
}

/// A layer name: `a.b` is `["a", "b"]`.
pub type LayerName = Vec<String>;

/// A `@supports` rule.
#[derive(Debug, Clone, PartialEq)]
pub struct SupportsRule {
    /// The condition.
    pub condition: SupportsCondition,
    /// Nested rules.
    pub rules: Vec<Rule>,
}

/// A `@layer` block.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerRule {
    /// The layer's name; `None` for an anonymous layer.
    pub name: Option<LayerName>,
    /// Nested rules.
    pub rules: Vec<Rule>,
}

/// A `@container` rule.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerRule {
    /// The container name it queries, if any.
    pub name: Option<String>,
    /// The size condition, as a media query list over the container's
    /// size (`inline-size` and `block-size` read as `width` and
    /// `height`). `None` if it couldn't be parsed: the rule never applies.
    pub condition: Option<Vec<MediaQuery>>,
    /// Nested rules.
    pub rules: Vec<Rule>,
}

/// A style rule.
#[derive(Debug, Clone, PartialEq)]
pub struct StyleRule {
    /// The selector list. Never empty.
    pub selectors: Vec<Selector>,
    /// Declarations in source order.
    pub declarations: Vec<Declaration>,
}

/// An `@media` rule.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaRule {
    /// The media query list; the rule applies if any query matches.
    pub queries: Vec<MediaQuery>,
    /// Nested rules.
    pub rules: Vec<Rule>,
}

/// A `name: value !important` declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct Declaration {
    /// Lowercased property name. Custom property names (`--foo`) are
    /// case-sensitive and kept as written.
    pub name: String,
    /// The value, with `!important` stripped. Top-level whitespace tokens
    /// are removed, except in custom properties, whose value keeps its
    /// inner whitespace and only has leading and trailing whitespace
    /// trimmed.
    pub value: Vec<ComponentValue>,
    /// Whether `!important` was present.
    pub important: bool,
}

/// Tokenize `source` and wrap each token as a component value (nested
/// blocks are grouped lazily by the parser).
pub(crate) fn component_values(source: &str) -> Vec<ComponentValue> {
    let flat: Vec<ComponentValue> = tokenize(source)
        .into_iter()
        .map(ComponentValue::Token)
        .collect();
    let mut errors = Vec::new();
    let mut p = Parser::new(&flat, &mut errors);
    let mut out = Vec::new();
    while let Some(cv) = p.consume_component_value() {
        out.push(cv);
    }
    out
}

pub(crate) fn parse_stylesheet(source: &str) -> (Stylesheet, Vec<CssError>) {
    let items: Vec<ComponentValue> = tokenize(source)
        .into_iter()
        .map(ComponentValue::Token)
        .collect();
    let mut errors = Vec::new();
    let rules = Parser::new(&items, &mut errors).consume_rule_list(true);
    let sheet = Stylesheet { rules, owner: None };
    (sheet, errors)
}

pub(crate) fn parse_declaration_list(source: &str) -> (Vec<Declaration>, Vec<CssError>) {
    let items: Vec<ComponentValue> = tokenize(source)
        .into_iter()
        .map(ComponentValue::Token)
        .collect();
    let mut errors = Vec::new();
    let decls = Parser::new(&items, &mut errors).consume_declaration_list();
    (decls, errors)
}

struct Parser<'i, 'e> {
    items: &'i [ComponentValue],
    pos: usize,
    errors: &'e mut Vec<CssError>,
    /// The selectors of the style rule being parsed inside, for nested
    /// rules ([CSS Nesting](https://www.w3.org/TR/css-nesting-1/)).
    parent: Option<&'i [Selector]>,
    /// How many style rules deep this is.
    depth: usize,
    /// How many blocks and functions the value being consumed is inside.
    open: usize,
}

/// What blocks and functions nested deeper than this hold is dropped, so
/// that no stylesheet can overflow the stack.
const MAX_OPEN: usize = 128;

/// Style rules nested deeper than this are dropped.
const MAX_NESTING: usize = 16;

/// Whether `item` is a token that opens a block or function.
fn opens(item: &ComponentValue) -> bool {
    matches!(
        item,
        ComponentValue::Token(
            Token::OpenCurly | Token::OpenSquare | Token::OpenParen | Token::Function(_)
        )
    )
}

impl<'i, 'e> Parser<'i, 'e> {
    fn new(items: &'i [ComponentValue], errors: &'e mut Vec<CssError>) -> Self {
        Self {
            items,
            pos: 0,
            errors,
            parent: None,
            depth: 0,
            open: 0,
        }
    }

    fn error(&mut self, message: &'static str) {
        self.errors.push(CssError { message });
    }

    fn peek(&self) -> Option<&'i ComponentValue> {
        self.items.get(self.pos)
    }

    fn peek_token(&self) -> Option<&'i Token> {
        match self.peek() {
            Some(ComponentValue::Token(t)) => Some(t),
            _ => None,
        }
    }

    fn next(&mut self) -> Option<&'i ComponentValue> {
        let item = self.items.get(self.pos)?;
        self.pos += 1;
        Some(item)
    }

    /// §5.4.7. Groups blocks and functions; everything else passes through.
    fn consume_component_value(&mut self) -> Option<ComponentValue> {
        let item = self.next()?;
        if self.open >= MAX_OPEN && opens(item) {
            return Some(self.skip_nested());
        }
        self.open += 1;
        let value = match item {
            ComponentValue::Token(Token::OpenCurly) => self.consume_simple_block(BlockKind::Curly),
            ComponentValue::Token(Token::OpenSquare) => {
                self.consume_simple_block(BlockKind::Square)
            }
            ComponentValue::Token(Token::OpenParen) => self.consume_simple_block(BlockKind::Paren),
            ComponentValue::Token(Token::Function(name)) => self.consume_function(name.clone()),
            other => other.clone(),
        };
        self.open -= 1;
        Some(value)
    }

    /// Skip to where the block or function just opened ends, leaving an
    /// empty block for it.
    fn skip_nested(&mut self) -> ComponentValue {
        self.error("nested too deeply");
        let mut open = 1;
        while open > 0
            && let Some(item) = self.next()
        {
            match item {
                ComponentValue::Token(
                    Token::CloseCurly | Token::CloseSquare | Token::CloseParen,
                ) => open -= 1,
                item if opens(item) => open += 1,
                _ => {}
            }
        }
        ComponentValue::Block {
            kind: BlockKind::Paren,
            content: Vec::new(),
        }
    }

    /// §5.4.8. Called after the opening token has been consumed.
    fn consume_simple_block(&mut self, kind: BlockKind) -> ComponentValue {
        let close = match kind {
            BlockKind::Curly => Token::CloseCurly,
            BlockKind::Square => Token::CloseSquare,
            BlockKind::Paren => Token::CloseParen,
        };
        let mut content = Vec::new();
        loop {
            match self.peek_token() {
                None if self.peek().is_none() => {
                    self.error("unclosed block");
                    break;
                }
                Some(t) if *t == close => {
                    self.pos += 1;
                    break;
                }
                _ => {
                    if let Some(cv) = self.consume_component_value() {
                        content.push(cv);
                    }
                }
            }
        }
        ComponentValue::Block { kind, content }
    }

    /// §5.4.9. Called after the function token has been consumed.
    fn consume_function(&mut self, name: String) -> ComponentValue {
        let mut args = Vec::new();
        loop {
            match self.peek_token() {
                None if self.peek().is_none() => {
                    self.error("unclosed function");
                    break;
                }
                Some(Token::CloseParen) => {
                    self.pos += 1;
                    break;
                }
                _ => {
                    if let Some(cv) = self.consume_component_value() {
                        args.push(cv);
                    }
                }
            }
        }
        ComponentValue::Function { name, args }
    }

    /// §5.4.1.
    fn consume_rule_list(&mut self, top_level: bool) -> Vec<Rule> {
        let mut rules = Vec::new();
        loop {
            match self.peek() {
                None => break,
                Some(ComponentValue::Token(Token::Whitespace)) => self.pos += 1,
                Some(ComponentValue::Token(Token::Cdo | Token::Cdc)) if top_level => self.pos += 1,
                Some(ComponentValue::Token(Token::AtKeyword(_))) => {
                    if let Some(r) = self.consume_at_rule() {
                        rules.push(r);
                    }
                }
                _ => {
                    self.consume_qualified_rule(&mut rules);
                }
            }
        }
        rules
    }

    /// §5.4.2, plus interpretation of the at-rules we understand.
    fn consume_at_rule(&mut self) -> Option<Rule> {
        let Some(ComponentValue::Token(Token::AtKeyword(name))) = self.next() else {
            return None;
        };
        let name = name.to_ascii_lowercase();
        let mut prelude = Vec::new();
        let mut block: Option<Vec<ComponentValue>> = None;
        loop {
            match self.peek() {
                None => {
                    self.error("eof in at-rule");
                    break;
                }
                Some(ComponentValue::Token(Token::Semicolon)) => {
                    self.pos += 1;
                    break;
                }
                Some(ComponentValue::Token(Token::OpenCurly)) => {
                    self.pos += 1;
                    if let ComponentValue::Block { content, .. } =
                        self.consume_simple_block(BlockKind::Curly)
                    {
                        block = Some(content);
                    }
                    break;
                }
                Some(ComponentValue::Block {
                    kind: BlockKind::Curly,
                    content,
                }) => {
                    self.pos += 1;
                    block = Some(content.clone());
                    break;
                }
                _ => {
                    if let Some(cv) = self.consume_component_value() {
                        prelude.push(cv);
                    }
                }
            }
        }

        match name.as_str() {
            "media" => {
                let Some(block) = block else {
                    self.error("@media without block");
                    return None;
                };
                let queries = media::parse_media_query_list(&prelude);
                let rules = self.block_rules(&block);
                Some(Rule::Media(MediaRule { queries, rules }))
            }
            "supports" => {
                let Some(block) = block else {
                    self.error("@supports without block");
                    return None;
                };
                let Some(condition) = supports::parse_supports_condition(&prelude) else {
                    self.error("invalid @supports condition");
                    return None;
                };
                let rules = self.block_rules(&block);
                Some(Rule::Supports(SupportsRule { condition, rules }))
            }
            "layer" => {
                let names = parse_layer_names(&prelude);
                match (block, names) {
                    (Some(block), Some(mut names)) if names.len() <= 1 => {
                        let rules = self.block_rules(&block);
                        Some(Rule::Layer(LayerRule {
                            name: names.pop(),
                            rules,
                        }))
                    }
                    (None, Some(names)) if !names.is_empty() => Some(Rule::LayerStatement(names)),
                    _ => {
                        self.error("invalid @layer");
                        None
                    }
                }
            }
            "import" => {
                if block.is_some() {
                    self.error("@import with a block");
                    return None;
                }
                match parse_import(&prelude) {
                    Some(r) => Some(Rule::Import(r)),
                    None => {
                        self.error("invalid @import");
                        None
                    }
                }
            }
            "font-face" => {
                let Some(block) = block else {
                    self.error("@font-face without block");
                    return None;
                };
                let decls = Parser::new(&block, self.errors).consume_declaration_list();
                Some(Rule::FontFace(decls))
            }
            "keyframes" | "-webkit-keyframes" => {
                let Some(block) = block else {
                    self.error("@keyframes without block");
                    return None;
                };
                let name = match prelude
                    .iter()
                    .filter(|cv| !cv.is_whitespace())
                    .collect::<Vec<_>>()
                    .as_slice()
                {
                    [ComponentValue::Token(Token::Ident(n))]
                        if !matches!(
                            n.to_ascii_lowercase().as_str(),
                            "none" | "initial" | "inherit" | "unset" | "default"
                        ) =>
                    {
                        n.clone()
                    }
                    [ComponentValue::Token(Token::Str(s))] => s.clone(),
                    _ => {
                        self.error("invalid @keyframes name");
                        return None;
                    }
                };
                let frames = self.keyframe_blocks(&block);
                Some(Rule::Keyframes(KeyframesRule { name, frames }))
            }
            "property" => {
                let name = prelude
                    .iter()
                    .find_map(ComponentValue::as_ident)
                    .filter(|n| n.starts_with("--"));
                let (Some(block), Some(name)) = (block, name) else {
                    self.error("invalid @property");
                    return None;
                };
                let decls = Parser::new(&block, self.errors).consume_declaration_list();
                let get = |name: &str| decls.iter().find(|d| d.name == name).map(|d| &d.value);
                let inherits = get("inherits")
                    .and_then(|v| v.first()?.as_ident())
                    .is_some_and(|v| v.eq_ignore_ascii_case("true"));
                let value = get("initial-value").cloned().unwrap_or_else(|| {
                    vec![ComponentValue::Token(Token::Ident("initial".to_owned()))]
                });
                Some(Rule::Property(PropertyRule {
                    inherits,
                    initial: Declaration {
                        name: name.to_owned(),
                        value,
                        important: false,
                    },
                }))
            }
            "container" => {
                let Some(block) = block else {
                    self.error("@container without block");
                    return None;
                };
                let rules = self.block_rules(&block);
                let (name, condition) = parse_container_prelude(&prelude);
                Some(Rule::Container(ContainerRule {
                    name,
                    condition,
                    rules,
                }))
            }
            _ => {
                self.error("unsupported at-rule");
                None
            }
        }
    }

    /// The keyframe blocks inside a `@keyframes` rule: a prelude of
    /// `from`, `to` and percentages, then a block of declarations. Blocks
    /// with an invalid prelude are dropped.
    fn keyframe_blocks(&mut self, block: &[ComponentValue]) -> Vec<Keyframe> {
        let mut frames = Vec::new();
        let mut prelude: Vec<&ComponentValue> = Vec::new();
        for cv in block {
            match cv {
                ComponentValue::Block {
                    kind: BlockKind::Curly,
                    content,
                } => {
                    let offsets = parse_keyframe_offsets(&prelude);
                    prelude.clear();
                    let Some(offsets) = offsets else {
                        self.error("invalid keyframe selector");
                        continue;
                    };
                    let declarations = Parser::new(content, self.errors).consume_declaration_list();
                    frames.push(Keyframe {
                        offsets,
                        declarations,
                    });
                }
                ComponentValue::Token(Token::Semicolon) => prelude.clear(),
                _ => prelude.push(cv),
            }
        }
        frames
    }

    /// The rules in a conditional or `@layer` block. Inside a style rule
    /// it may hold declarations too, which apply to that rule's selectors.
    fn block_rules(&mut self, block: &[ComponentValue]) -> Vec<Rule> {
        let mut inner = Parser::new(block, self.errors);
        match self.parent {
            Some(parent) => {
                inner.depth = self.depth;
                let mut rules = Vec::new();
                inner.consume_style_block(parent, &mut rules);
                rules
            }
            None => inner.consume_rule_list(false),
        }
    }

    /// The contents of a style rule for `selectors`: declarations, and
    /// nested rules, which are written out as rules of their own after it.
    fn consume_style_block(&mut self, selectors: &[Selector], rules: &mut Vec<Rule>) {
        let mut decls = Vec::new();
        let flush = |decls: &mut Vec<Declaration>, rules: &mut Vec<Rule>| {
            if !decls.is_empty() {
                rules.push(Rule::Style(StyleRule {
                    selectors: selectors.to_vec(),
                    declarations: std::mem::take(decls),
                }));
            }
        };
        while let Some(cv) = self.peek() {
            match cv {
                ComponentValue::Token(Token::Whitespace | Token::Semicolon) => self.pos += 1,
                ComponentValue::Token(Token::AtKeyword(_)) => {
                    flush(&mut decls, rules);
                    let mut inner = Parser {
                        items: self.items,
                        pos: self.pos,
                        errors: self.errors,
                        parent: Some(selectors),
                        depth: self.depth,
                        open: 0,
                    };
                    let rule = inner.consume_at_rule();
                    self.pos = inner.pos;
                    rules.extend(rule);
                }
                _ => {
                    // A rule if a block comes before the next `;`, unless
                    // the block is a property's whole value.
                    let rest = &self.items[self.pos..];
                    let end = rest.iter().position(|cv| {
                        matches!(
                            cv,
                            ComponentValue::Token(Token::Semicolon)
                                | ComponentValue::Block {
                                    kind: BlockKind::Curly,
                                    ..
                                }
                        )
                    });
                    let mut before = rest.iter().take(end.unwrap_or(0));
                    let is_value = before
                        .next()
                        .and_then(ComponentValue::as_ident)
                        .is_some_and(|name| {
                            let mut after = before.filter(|cv| !cv.is_whitespace());
                            matches!(after.next(), Some(ComponentValue::Token(Token::Colon)))
                                && (name.starts_with("--") || after.next().is_none())
                        });
                    if let Some(end) = end
                        && !is_value
                        && let ComponentValue::Block { content, .. } = &rest[end]
                    {
                        self.pos += end + 1;
                        match selector::parse_nested_list(&rest[..end], selectors) {
                            Some(nested) if self.depth < MAX_NESTING => {
                                flush(&mut decls, rules);
                                let mut inner = Parser::new(content, self.errors);
                                inner.depth = self.depth + 1;
                                inner.consume_style_block(&nested, rules);
                            }
                            _ => self.error("invalid nested rule"),
                        }
                        continue;
                    }
                    match parse_declaration(self.collect_until_semicolon()) {
                        Some(d) => decls.push(d),
                        None => self.error("invalid declaration"),
                    }
                }
            }
        }
        flush(&mut decls, rules);
    }

    /// §5.4.3.
    fn consume_qualified_rule(&mut self, rules: &mut Vec<Rule>) {
        let mut prelude = Vec::new();
        loop {
            match self.peek() {
                None => {
                    self.error("eof in qualified rule");
                    return;
                }
                Some(ComponentValue::Token(Token::OpenCurly)) => {
                    self.pos += 1;
                    let ComponentValue::Block { content, .. } =
                        self.consume_simple_block(BlockKind::Curly)
                    else {
                        return;
                    };
                    return self.finish_style_rule(&prelude, &content, rules);
                }
                Some(ComponentValue::Block {
                    kind: BlockKind::Curly,
                    content,
                }) => {
                    self.pos += 1;
                    return self.finish_style_rule(&prelude, content, rules);
                }
                _ => {
                    if let Some(cv) = self.consume_component_value() {
                        prelude.push(cv);
                    }
                }
            }
        }
    }

    fn finish_style_rule(
        &mut self,
        prelude: &[ComponentValue],
        block: &[ComponentValue],
        rules: &mut Vec<Rule>,
    ) {
        let Some(selectors) = selector::parse_selector_list(prelude) else {
            self.error("invalid selector");
            return;
        };
        let start = rules.len();
        Parser::new(block, self.errors).consume_style_block(&selectors, rules);
        if rules.len() == start {
            rules.push(Rule::Style(StyleRule {
                selectors,
                declarations: Vec::new(),
            }));
        }
    }

    /// §5.4.5.
    fn consume_declaration_list(&mut self) -> Vec<Declaration> {
        let mut decls = Vec::new();
        loop {
            match self.peek() {
                None => break,
                Some(ComponentValue::Token(Token::Whitespace | Token::Semicolon)) => self.pos += 1,
                Some(ComponentValue::Token(Token::AtKeyword(_))) => {
                    self.error("at-rule inside declaration list");
                    self.consume_at_rule();
                }
                Some(ComponentValue::Token(Token::Ident(_))) => {
                    let items = self.collect_until_semicolon();
                    match parse_declaration(items) {
                        Some(d) => decls.push(d),
                        None => self.error("invalid declaration"),
                    }
                }
                _ => {
                    self.error("invalid declaration");
                    self.collect_until_semicolon();
                }
            }
        }
        decls
    }

    /// Consume component values up to (not including) the next `;`, so
    /// that nested blocks containing `;` are skipped correctly.
    fn collect_until_semicolon(&mut self) -> Vec<ComponentValue> {
        let mut items = Vec::new();
        while let Some(cv) = self.peek() {
            if matches!(cv, ComponentValue::Token(Token::Semicolon)) {
                break;
            }
            if let Some(cv) = self.consume_component_value() {
                items.push(cv);
            }
        }
        items
    }
}

/// `@import`'s prelude: a URL (string or `url()`), then optional
/// `layer`/`layer(name)`, `supports(...)` and a media query list.
fn parse_import(prelude: &[ComponentValue]) -> Option<ImportRule> {
    let items: Vec<&ComponentValue> = prelude.iter().filter(|cv| !cv.is_whitespace()).collect();
    let (first, mut rest) = items.split_first()?;
    let url = match first {
        ComponentValue::Token(Token::Str(s) | Token::Url(s)) => s.clone(),
        ComponentValue::Function { name, args } if name.eq_ignore_ascii_case("url") => {
            match args.iter().find(|a| !a.is_whitespace()) {
                Some(ComponentValue::Token(Token::Str(s))) => s.clone(),
                _ => return None,
            }
        }
        _ => return None,
    };
    let mut layer = None;
    if let Some(cv) = rest.first() {
        if cv
            .as_ident()
            .is_some_and(|s| s.eq_ignore_ascii_case("layer"))
        {
            layer = Some(None);
            rest = &rest[1..];
        } else if let ComponentValue::Function { name, args } = cv
            && name.eq_ignore_ascii_case("layer")
        {
            let mut names = parse_layer_names(args)?;
            if names.len() != 1 {
                return None;
            }
            layer = Some(names.pop());
            rest = &rest[1..];
        }
    }
    let mut supports = None;
    if let Some(ComponentValue::Function { name, args }) = rest.first()
        && name.eq_ignore_ascii_case("supports")
    {
        // `supports(display: grid)` is a declaration; anything else is a
        // condition.
        let wrapped = [ComponentValue::Block {
            kind: BlockKind::Paren,
            content: args.clone(),
        }];
        supports = Some(
            supports::parse_supports_condition(&wrapped)
                .or_else(|| supports::parse_supports_condition(args))?,
        );
        rest = &rest[1..];
    }
    let media_items: Vec<ComponentValue> = rest.iter().map(|cv| (*cv).clone()).collect();
    let media = if media_items.is_empty() {
        Vec::new()
    } else {
        // Re-insert whitespace between tokens for the media parser.
        let mut spaced = Vec::new();
        for cv in media_items {
            spaced.push(cv);
            spaced.push(ComponentValue::Token(Token::Whitespace));
        }
        media::parse_media_query_list(&spaced)
    };
    Some(ImportRule {
        url,
        layer,
        supports,
        media,
    })
}

/// Comma-separated layer names (`a.b, c`); an empty prelude is an empty
/// list. `None` if malformed.
fn parse_layer_names(prelude: &[ComponentValue]) -> Option<Vec<LayerName>> {
    let items: Vec<&ComponentValue> = prelude.iter().filter(|cv| !cv.is_whitespace()).collect();
    if items.is_empty() {
        return Some(Vec::new());
    }
    items
        .split(|cv| matches!(cv, ComponentValue::Token(Token::Comma)))
        .map(|part| {
            let mut name = Vec::new();
            for (i, cv) in part.iter().enumerate() {
                if i % 2 == 0 {
                    name.push(cv.as_ident()?.to_owned());
                } else if !matches!(cv, ComponentValue::Token(Token::Delim('.'))) {
                    return None;
                }
            }
            (part.len() % 2 == 1).then_some(name)
        })
        .collect()
}

/// §5.4.6.
pub(crate) fn parse_declaration(items: Vec<ComponentValue>) -> Option<Declaration> {
    let mut it = items.into_iter().peekable();
    let first = it.next()?;
    let name = first.as_ident()?;
    let is_custom = name.starts_with("--");
    let name = if is_custom {
        name.to_owned()
    } else {
        name.to_ascii_lowercase()
    };
    while it.peek().is_some_and(ComponentValue::is_whitespace) {
        it.next();
    }
    if !matches!(it.next(), Some(ComponentValue::Token(Token::Colon))) {
        return None;
    }
    let mut value: Vec<ComponentValue> = it.collect();

    // Strip trailing whitespace, then look for `!important`.
    while value.last().is_some_and(ComponentValue::is_whitespace) {
        value.pop();
    }
    let mut important = false;
    if value.len() >= 2 {
        let is_important = value
            .last()
            .and_then(ComponentValue::as_ident)
            .is_some_and(|s| s.eq_ignore_ascii_case("important"));
        if is_important {
            // Find the `!`, allowing whitespace between it and `important`.
            let mut i = value.len() - 2;
            while i > 0 && value[i].is_whitespace() {
                i -= 1;
            }
            if matches!(value[i], ComponentValue::Token(Token::Delim('!'))) {
                value.truncate(i);
                important = true;
            }
        }
    }

    if is_custom {
        while value.last().is_some_and(ComponentValue::is_whitespace) {
            value.pop();
        }
        let start = value.iter().take_while(|cv| cv.is_whitespace()).count();
        value.drain(..start);
    } else {
        value.retain(|cv| !cv.is_whitespace());
    }
    Some(Declaration {
        name,
        value,
        important,
    })
}

/// A `@container` prelude: an optional name, then a condition parsed as a
/// media condition with the logical size features renamed.
fn parse_container_prelude(
    prelude: &[ComponentValue],
) -> (Option<String>, Option<Vec<MediaQuery>>) {
    let mut rest: Vec<ComponentValue> = prelude.to_vec();
    while rest.first().is_some_and(ComponentValue::is_whitespace) {
        rest.remove(0);
    }
    let name = match rest.first() {
        Some(ComponentValue::Token(Token::Ident(n)))
            if !matches!(
                n.to_ascii_lowercase().as_str(),
                "not" | "and" | "or" | "none"
            ) =>
        {
            let n = n.clone();
            rest.remove(0);
            Some(n)
        }
        _ => None,
    };
    fn rename(v: &mut [ComponentValue]) {
        for cv in v {
            match cv {
                ComponentValue::Token(Token::Ident(n)) => {
                    let lower = n.to_ascii_lowercase();
                    let renamed = match lower.as_str() {
                        "inline-size" => "width",
                        "block-size" => "height",
                        "min-inline-size" => "min-width",
                        "max-inline-size" => "max-width",
                        "min-block-size" => "min-height",
                        "max-block-size" => "max-height",
                        _ => continue,
                    };
                    *n = renamed.to_owned();
                }
                ComponentValue::Block { content, .. } => rename(content),
                ComponentValue::Function { args, .. } => rename(args),
                _ => {}
            }
        }
    }
    rename(&mut rest);
    if rest.iter().all(ComponentValue::is_whitespace) {
        return (name, None);
    }
    let queries = media::parse_media_query_list(&rest);
    // An unparsable condition becomes `not all`, which never matches.
    (name, Some(queries))
}

/// A keyframe selector list: `from`, `to` and percentages from 0% to
/// 100%, separated by commas.
fn parse_keyframe_offsets(prelude: &[&ComponentValue]) -> Option<Vec<f32>> {
    let mut out = Vec::new();
    for part in prelude.split(|cv| matches!(cv, ComponentValue::Token(Token::Comma))) {
        let part: Vec<&&ComponentValue> = part.iter().filter(|cv| !cv.is_whitespace()).collect();
        let [only] = part.as_slice() else {
            return None;
        };
        out.push(match only {
            ComponentValue::Token(Token::Ident(s)) if s.eq_ignore_ascii_case("from") => 0.0,
            ComponentValue::Token(Token::Ident(s)) if s.eq_ignore_ascii_case("to") => 1.0,
            ComponentValue::Token(Token::Percentage(p)) if (0.0..=100.0).contains(p) => p / 100.0,
            _ => return None,
        });
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet(src: &str) -> Stylesheet {
        parse_stylesheet(src).0
    }

    fn style_rules(s: &Stylesheet) -> Vec<&StyleRule> {
        s.rules
            .iter()
            .filter_map(|r| match r {
                Rule::Style(s) => Some(s),
                _ => None,
            })
            .collect()
    }

    fn decl_names(r: &StyleRule) -> Vec<&str> {
        r.declarations.iter().map(|d| d.name.as_str()).collect()
    }

    #[test]
    fn deep_nesting_neither_overflows_nor_hides_what_follows() {
        for (open, close) in [(":not(", ")"), ("a{", "}"), ("[", "]")] {
            let n = 50_000;
            let css = format!(
                "{}{}{{}} b {{ color: red }}",
                open.repeat(n),
                close.repeat(n)
            );
            let sheet = crate::parse_stylesheet(&css);
            assert!(!sheet.rules.is_empty(), "{open}");
        }
    }

    #[test]
    fn simple_stylesheet() {
        let s = sheet("p { color: red; margin: 0 auto }\n.a, #b > c { x: 1 }");
        let rules = style_rules(&s);
        assert_eq!(rules.len(), 2);
        assert_eq!(decl_names(rules[0]), ["color", "margin"]);
        assert_eq!(
            rules[0].declarations[1].value.len(),
            2,
            "whitespace removed"
        );
        assert_eq!(rules[1].selectors.len(), 2);
    }

    #[test]
    fn important() {
        let s = sheet("p { a: 1 !important; b: 2 ! important ; c: 3 }");
        let d = &style_rules(&s)[0].declarations;
        assert!(d[0].important);
        assert!(d[1].important);
        assert!(!d[2].important);
        assert_eq!(d[0].value.len(), 1);
        assert_eq!(d[1].value.len(), 1);
    }

    #[test]
    fn invalid_declarations_are_skipped_individually() {
        let (s, errors) =
            parse_stylesheet("p { color: red; junk; : 1; margin: { nested; } ; good: 1 }");
        let d = &style_rules(&s)[0].declarations;
        assert_eq!(
            d.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            ["color", "margin", "good"],
            "the block value is syntactically a declaration; property parsing rejects it later"
        );
        assert_eq!(errors.len(), 2);
    }

    #[test]
    fn invalid_selector_drops_whole_rule() {
        let (s, errors) = parse_stylesheet("p, 123 { a: 1 } q { b: 2 }");
        let rules = style_rules(&s);
        assert_eq!(rules.len(), 1);
        assert_eq!(decl_names(rules[0]), ["b"]);
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn unclosed_block_at_eof() {
        let s = sheet("p { color: red; margin: 0");
        let rules = style_rules(&s);
        assert_eq!(decl_names(rules[0]), ["color", "margin"]);
    }

    #[test]
    fn rule_without_block_is_dropped() {
        let (s, errors) = parse_stylesheet("p q r");
        assert!(s.rules.is_empty());
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn stray_close_brace_recovers() {
        let s = sheet("} p { a: 1 }");
        // The `}` is consumed as the prelude of a rule that then finds `{`;
        // selector `} p` is invalid, so the rule is dropped. Nothing else.
        assert!(style_rules(&s).is_empty());
        let s = sheet("p { a: 1 } } q { b: 2 }");
        assert_eq!(
            style_rules(&s).len(),
            1,
            "the extra `}}` eats the next rule's prelude"
        );
    }

    #[test]
    fn unknown_at_rules_are_dropped() {
        let (s, errors) = parse_stylesheet(
            "@keyframes x { from { a: 1 } } @font-face { font-family: X } p { a: 1 } @charset \"utf-8\"; @page { margin: 0 }",
        );
        assert_eq!(style_rules(&s).len(), 1);
        assert_eq!(
            errors.len(),
            2,
            "@keyframes and @font-face are kept, the others are dropped"
        );
    }

    #[test]
    fn media_rule() {
        let s = sheet("@media screen and (min-width: 600px) { p { a: 1 } q { b: 2 } } r { c: 3 }");
        assert_eq!(s.rules.len(), 2);
        let Rule::Media(m) = &s.rules[0] else {
            panic!("expected media rule");
        };
        assert_eq!(m.queries.len(), 1);
        assert_eq!(m.rules.len(), 2);
    }

    #[test]
    fn import_rules() {
        let s = sheet(
            "@import 'a.css'; @import url(b.css) layer(base) supports(display: grid) screen and (min-width: 1px); \
             @import url('c.css') layer print; p { a: 1 }",
        );
        let imports: Vec<&ImportRule> = s
            .rules
            .iter()
            .filter_map(|r| match r {
                Rule::Import(i) => Some(i),
                _ => None,
            })
            .collect();
        assert_eq!(imports.len(), 3);
        assert_eq!(imports[0].url, "a.css");
        assert_eq!(imports[1].layer, Some(Some(vec!["base".into()])));
        assert!(imports[1].supports.is_some());
        assert_eq!(imports[1].media.len(), 1);
        assert_eq!(imports[2].url, "c.css");
        assert_eq!(imports[2].layer, Some(None));
        let (s, errors) = parse_stylesheet("@import 12; @import 'x' { }");
        assert!(s.rules.is_empty());
        assert_eq!(errors.len(), 2);
    }

    #[test]
    fn layer_rules() {
        let s = sheet(
            "@layer base, components.buttons; @layer { a { b: 1 } } @layer x.y { c { d: 2 } }",
        );
        assert_eq!(
            s.rules[0],
            Rule::LayerStatement(vec![
                vec!["base".to_owned()],
                vec!["components".to_owned(), "buttons".to_owned()]
            ])
        );
        let Rule::Layer(anon) = &s.rules[1] else {
            panic!("expected layer");
        };
        assert_eq!(anon.name, None);
        assert_eq!(anon.rules.len(), 1);
        let Rule::Layer(named) = &s.rules[2] else {
            panic!("expected layer");
        };
        assert_eq!(named.name, Some(vec!["x".to_owned(), "y".to_owned()]));
        let (s, errors) = parse_stylesheet("@layer a, b { p { a: 1 } } @layer a..b; @layer;");
        assert!(s.rules.is_empty());
        assert_eq!(errors.len(), 3);
    }

    #[test]
    fn supports_and_container_rules() {
        let s = sheet(
            "@supports (display: grid) { a { b: 1 } } @container sidebar (width > 1px) { c { d: 2 } }",
        );
        assert!(matches!(&s.rules[0], Rule::Supports(r) if r.rules.len() == 1));
        assert!(matches!(&s.rules[1], Rule::Container(r) if r.rules.len() == 1));
        let (s, errors) = parse_stylesheet("@supports display: grid { a { b: 1 } }");
        assert!(s.rules.is_empty());
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn cdo_cdc_ignored_at_top_level() {
        let s = sheet("<!-- p { a: 1 } -->");
        assert_eq!(style_rules(&s).len(), 1);
    }

    #[test]
    fn declaration_list_for_style_attribute() {
        let d = parse_declaration_list("color: red; bogus; margin: 1px 2px !important").0;
        assert_eq!(d.len(), 2);
        assert_eq!(d[1].name, "margin");
        assert!(d[1].important);
    }

    #[test]
    fn custom_properties_keep_case_and_whitespace() {
        let d =
            parse_declaration_list("--Main-Color:  1px  solid red ; --empty:; --imp: x !important")
                .0;
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].name, "--Main-Color");
        assert_eq!(d[0].value.len(), 5, "inner whitespace kept, ends trimmed");
        assert_eq!(d[1].name, "--empty");
        assert!(d[1].value.is_empty());
        assert!(d[2].important);
        assert_eq!(d[2].value.len(), 1);
    }

    #[test]
    fn nested_semicolons_inside_blocks_do_not_split() {
        let d = parse_declaration_list("a: f(1;2); b: 1").0;
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].name, "a");
    }

    #[test]
    fn keyframes_rules() {
        let sheet = crate::parse_stylesheet(
            "@keyframes spin { from { opacity: 0 } 50%, 75% { opacity: .5 } 120% { x: y } to { opacity: 1 } }\
             @-webkit-keyframes 'quoted' { to { color: red } }\
             @keyframes none { to { color: red } }",
        );
        let frames: Vec<(&str, Vec<Vec<f32>>)> = sheet
            .rules
            .iter()
            .filter_map(|r| match r {
                Rule::Keyframes(k) => Some((
                    k.name.as_str(),
                    k.frames.iter().map(|f| f.offsets.clone()).collect(),
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            frames,
            [
                ("spin", vec![vec![0.0], vec![0.5, 0.75], vec![1.0]]),
                ("quoted", vec![vec![1.0]]),
            ]
        );
    }

    /// The style rules of a sheet as `selectors { names }`, in order.
    fn flat_rules(css: &str) -> Vec<String> {
        fn walk(rules: &[Rule], out: &mut Vec<String>) {
            for r in rules {
                match r {
                    Rule::Style(s) => {
                        let sel: Vec<String> = s.selectors.iter().map(|s| s.to_string()).collect();
                        let names: Vec<&str> =
                            s.declarations.iter().map(|d| d.name.as_str()).collect();
                        out.push(format!("{} {{{}}}", sel.join(", "), names.join(" ")));
                    }
                    Rule::Media(m) => walk(&m.rules, out),
                    _ => {}
                }
            }
        }
        let mut out = Vec::new();
        walk(&parse_stylesheet(css).0.rules, &mut out);
        out
    }

    #[test]
    fn nested_rules_stand_on_their_own() {
        assert_eq!(
            flat_rules(
                ".a .b { color: red; &:hover { top: 0 } > i { left: 0 } .c & { right: 0 }
                 span:hover { width: 0 } &::before { height: 0 } margin: 0;
                 @media print { padding: 0; em { float: left } } --x: { y: z }; }"
            ),
            [
                ".a .b {color}",
                ".a :hover.b {top}",
                ".a .b > i {left}",
                ".c :is(.a .b) {right}",
                ".a .b span:hover {width}",
                ".a .b::before {height}",
                ".a .b {margin}",
                ".a .b {padding}",
                ".a .b em {float}",
                ".a .b {--x}",
            ]
        );
        assert_eq!(
            flat_rules("a, b { & + & { top: 0 } i { left: 0 } }"),
            [":is(a, b) + :is(a, b) {top}", ":is(a, b) i {left}"]
        );
    }

    #[test]
    fn nesting_bombs_are_bounded() {
        let css = format!("a{{{}top:0{}}}", "& & &{".repeat(200), "}".repeat(200));
        assert!(flat_rules(&css).len() < 20);
    }

    #[test]
    fn unfamiliar_pseudos_do_not_drop_the_rule() {
        assert_eq!(
            flat_rules(
                "*, ::backdrop, ::-webkit-scrollbar:hover, a:autofill { top: 0 } ::nope { left: 0 }"
            )
            .len(),
            1
        );
    }
}
