//! `@supports` conditions, per [CSS Conditional Rules 3 §5][supports].
//!
//! Whether a declaration is supported depends on the property table in
//! `luma-style`, so declarations are kept and evaluated there.
//! `selector()` is evaluated here.
//!
//! [supports]: https://www.w3.org/TR/css-conditional-3/#at-supports

use crate::parser::{BlockKind, ComponentValue, Declaration, parse_declaration};
use crate::selector;
use crate::tokenizer::Token;

/// A parsed `@supports` condition.
#[derive(Debug, Clone, PartialEq)]
pub enum SupportsCondition {
    /// `not <condition>`
    Not(Box<SupportsCondition>),
    /// Conditions joined by `and`.
    And(Vec<SupportsCondition>),
    /// Conditions joined by `or`.
    Or(Vec<SupportsCondition>),
    /// `(property: value)`, true if the value is supported.
    Declaration(Declaration),
    /// `selector(...)`: whether the selector parses.
    Selector(bool),
    /// Anything else in parentheses or a function: false.
    Unknown,
}

impl SupportsCondition {
    /// Evaluate, deciding declarations with `supported`.
    pub fn evaluate(&self, supported: &dyn Fn(&Declaration) -> bool) -> bool {
        match self {
            SupportsCondition::Not(c) => !c.evaluate(supported),
            SupportsCondition::And(cs) => cs.iter().all(|c| c.evaluate(supported)),
            SupportsCondition::Or(cs) => cs.iter().any(|c| c.evaluate(supported)),
            SupportsCondition::Declaration(d) => supported(d),
            SupportsCondition::Selector(ok) => *ok,
            SupportsCondition::Unknown => false,
        }
    }
}

/// Parse a `@supports` prelude. `None` if it does not match the grammar,
/// which makes the whole rule invalid.
pub(crate) fn parse_supports_condition(prelude: &[ComponentValue]) -> Option<SupportsCondition> {
    let items: Vec<&ComponentValue> = prelude.iter().filter(|cv| !cv.is_whitespace()).collect();
    parse_condition(&items, 0)
}

const MAX_DEPTH: usize = 32;

fn keyword(cv: &ComponentValue) -> Option<String> {
    cv.as_ident().map(str::to_ascii_lowercase)
}

fn parse_condition(items: &[&ComponentValue], depth: usize) -> Option<SupportsCondition> {
    if depth > MAX_DEPTH {
        return None;
    }
    if items.first().and_then(|cv| keyword(cv)).as_deref() == Some("not") {
        if items.len() != 2 {
            return None;
        }
        return Some(SupportsCondition::Not(Box::new(parse_in_parens(
            items[1], depth,
        )?)));
    }
    let mut parts = vec![parse_in_parens(items.first()?, depth)?];
    let mut joiner: Option<String> = None;
    let mut i = 1;
    while i < items.len() {
        let kw = keyword(items[i])?;
        if !matches!(kw.as_str(), "and" | "or") || joiner.as_ref().is_some_and(|j| *j != kw) {
            return None;
        }
        joiner = Some(kw);
        parts.push(parse_in_parens(items.get(i + 1)?, depth)?);
        i += 2;
    }
    Some(match joiner.as_deref() {
        None => parts.remove(0),
        Some("and") => SupportsCondition::And(parts),
        _ => SupportsCondition::Or(parts),
    })
}

/// `( <condition> )`, `( <declaration> )`, `selector( ... )`, or
/// general-enclosed (false).
fn parse_in_parens(cv: &ComponentValue, depth: usize) -> Option<SupportsCondition> {
    match cv {
        ComponentValue::Block {
            kind: BlockKind::Paren,
            content,
        } => {
            let inner: Vec<&ComponentValue> =
                content.iter().filter(|cv| !cv.is_whitespace()).collect();
            let looks_like_condition = matches!(
                inner.first(),
                Some(ComponentValue::Block {
                    kind: BlockKind::Paren,
                    ..
                }) | Some(ComponentValue::Function { .. })
            ) || inner.first().and_then(|cv| keyword(cv)).as_deref()
                == Some("not");
            if looks_like_condition && let Some(c) = parse_condition(&inner, depth + 1) {
                return Some(c);
            }
            let is_declaration =
                matches!(inner.first(), Some(ComponentValue::Token(Token::Ident(_))))
                    && matches!(inner.get(1), Some(ComponentValue::Token(Token::Colon)));
            let trimmed = content
                .iter()
                .skip_while(|cv| cv.is_whitespace())
                .cloned()
                .collect();
            if is_declaration && let Some(d) = parse_declaration(trimmed) {
                return Some(SupportsCondition::Declaration(d));
            }
            Some(SupportsCondition::Unknown)
        }
        ComponentValue::Function { name, args } if name.eq_ignore_ascii_case("selector") => Some(
            SupportsCondition::Selector(selector::parse_selector_list(args).is_some()),
        ),
        ComponentValue::Function { .. } => Some(SupportsCondition::Unknown),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::component_values;

    fn parse(src: &str) -> Option<SupportsCondition> {
        parse_supports_condition(&component_values(src))
    }

    /// Evaluate with every declaration whose name is not `bogus` supported.
    fn eval(src: &str) -> bool {
        parse(src)
            .unwrap_or_else(|| panic!("{src:?} invalid"))
            .evaluate(&|d| d.name != "bogus")
    }

    #[test]
    fn declarations_and_operators() {
        assert!(eval("(display: grid)"));
        assert!(!eval("(bogus: 1)"));
        assert!(eval("not (bogus: 1)"));
        assert!(eval("(a: 1) and (b: 2)"));
        assert!(!eval("(a: 1) and (bogus: 2)"));
        assert!(eval("(bogus: 1) or (b: 2)"));
        assert!(eval("((bogus: 1) or (b: 2)) and (not (bogus: x))"));
        assert!(eval("(display: grid !important)"));
        assert!(eval("( display : grid )"));
    }

    #[test]
    fn selectors_and_unknowns() {
        assert!(eval("selector(a > b:not(.c))"));
        assert!(!eval("selector(a >>> b)"));
        assert!(!eval("font-tech(color-COLRv1)"));
        assert!(!eval("(unknown thing)"));
        assert!(eval("not (unknown thing)"), "general-enclosed is false");
    }

    #[test]
    fn invalid_grammar() {
        for bad in [
            "",
            "display: grid",
            "(a: 1) and (b: 2) or (c: 3)",
            "not (a: 1) and (b: 2)",
            "(a: 1) (b: 2)",
            "(a: 1) and",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn deep_nesting_is_limited() {
        let deep = format!("{}(a: 1){}", "(".repeat(100), ")".repeat(100));
        assert!(!parse(&deep).is_some_and(|c| c.evaluate(&|_| true)));
    }
}
