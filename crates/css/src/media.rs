//! Media query parsing, per [Media Queries Level 4][mq4]: media types,
//! conditions with `and`/`or`/`not` and parentheses, range features in
//! both the `min-`/`max-` and the range (`width >= 600px`) syntax, and
//! discrete features. Evaluation needs the environment (viewport, colour
//! scheme, ...) and lives in `luma-style`.
//!
//! [mq4]: https://www.w3.org/TR/mediaqueries-4/

use crate::parser::{BlockKind, ComponentValue};
use crate::tokenizer::Token;
use crate::value::LengthPercentage;

/// One query in a media query list.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaQuery {
    /// `not` prefix (before a media type).
    pub negated: bool,
    /// Media type; `All` if omitted.
    pub media_type: MediaType,
    /// The condition after the type (or the whole query), if any.
    pub condition: Option<MediaCondition>,
}

impl MediaQuery {
    /// `all`: matches everything.
    pub fn all() -> Self {
        Self {
            negated: false,
            media_type: MediaType::All,
            condition: None,
        }
    }

    /// `not all`: matches nothing. Used for unparseable queries.
    pub fn not_all() -> Self {
        Self {
            negated: true,
            ..Self::all()
        }
    }
}

/// Media types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaType {
    /// `all`
    All,
    /// `screen`
    Screen,
    /// `print`
    Print,
    /// Anything else (never matches).
    Other(String),
}

/// A media condition.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaCondition {
    /// A parenthesized feature test.
    Feature(MediaFeature),
    /// `not <condition>`
    Not(Box<MediaCondition>),
    /// Conditions joined by `and`.
    And(Vec<MediaCondition>),
    /// Conditions joined by `or`.
    Or(Vec<MediaCondition>),
    /// Something in parentheses that is not a known form (CSS's
    /// `<general-enclosed>`). Never matches, so `not (...)` of it does.
    Unknown,
}

/// A comparison in a range feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    /// `<`
    Lt,
    /// `<=`, or the `max-` prefix.
    Le,
    /// `=`, or the plain `name: value` form.
    Eq,
    /// `>=`, or the `min-` prefix.
    Ge,
    /// `>`
    Gt,
}

impl Comparison {
    /// The comparison with its operands swapped (`a < b` is `b > a`).
    fn flip(self) -> Self {
        match self {
            Comparison::Lt => Comparison::Gt,
            Comparison::Le => Comparison::Ge,
            Comparison::Eq => Comparison::Eq,
            Comparison::Ge => Comparison::Le,
            Comparison::Gt => Comparison::Lt,
        }
    }
}

/// Features compared against a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeFeature {
    /// `width`
    Width,
    /// `height`
    Height,
    /// `aspect-ratio` (width / height)
    AspectRatio,
    /// `resolution`, in dots per CSS pixel
    Resolution,
}

/// A value in a range feature.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaValue {
    /// A length (for `width` and `height`).
    Length(LengthPercentage),
    /// A ratio or number (for `aspect-ratio`).
    Ratio(f32),
    /// A resolution in dots per CSS pixel (`dppx`; `2x`, `192dpi`).
    Resolution(f32),
}

/// A parenthesized media feature.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaFeature {
    /// `feature op value`: `(min-width: 600px)` is `Width >= 600px`.
    Range {
        /// The feature.
        feature: RangeFeature,
        /// How the feature compares to the value.
        op: Comparison,
        /// The value.
        value: MediaValue,
    },
    /// A discrete feature with a keyword value, or none in a boolean
    /// context: `(prefers-color-scheme: dark)`, `(hover)`. Name and value
    /// are lowercase.
    Discrete {
        /// The feature name.
        name: String,
        /// The keyword, or `None` for a boolean test.
        value: Option<String>,
    },
    /// A range feature in boolean context, e.g. `(width)`: true when the
    /// feature is non-zero.
    Boolean(RangeFeature),
    /// Any feature we do not understand. Never matches.
    Unknown,
}

pub(crate) fn parse_media_query_list(items: &[ComponentValue]) -> Vec<MediaQuery> {
    if items.iter().all(ComponentValue::is_whitespace) {
        return vec![MediaQuery::all()];
    }
    items
        .split(|cv| matches!(cv, ComponentValue::Token(Token::Comma)))
        .map(|part| parse_media_query(part).unwrap_or_else(MediaQuery::not_all))
        .collect()
}

fn significant(items: &[ComponentValue]) -> Vec<&ComponentValue> {
    items.iter().filter(|cv| !cv.is_whitespace()).collect()
}

fn is_keyword(cv: Option<&&ComponentValue>, kw: &str) -> bool {
    cv.and_then(|cv| cv.as_ident())
        .is_some_and(|s| s.eq_ignore_ascii_case(kw))
}

fn parse_media_query(items: &[ComponentValue]) -> Option<MediaQuery> {
    let items = significant(items);
    if items.is_empty() {
        return None;
    }
    // `<media-condition>` alone: starts with `(` or `not (`.
    let starts_condition = matches!(
        items[0],
        ComponentValue::Block {
            kind: BlockKind::Paren,
            ..
        }
    ) || (is_keyword(items.first(), "not")
        && matches!(
            items.get(1),
            Some(ComponentValue::Block {
                kind: BlockKind::Paren,
                ..
            })
        ));
    if starts_condition {
        return Some(MediaQuery {
            negated: false,
            media_type: MediaType::All,
            condition: Some(parse_condition(&items, true, 0)?),
        });
    }

    let mut pos = 0;
    let mut negated = false;
    if is_keyword(items.first(), "not") {
        negated = true;
        pos += 1;
    } else if is_keyword(items.first(), "only") {
        pos += 1;
    }
    let name = items.get(pos)?.as_ident()?.to_ascii_lowercase();
    if matches!(name.as_str(), "and" | "or" | "not" | "only" | "layer") {
        return None;
    }
    let media_type = match name.as_str() {
        "all" => MediaType::All,
        "screen" => MediaType::Screen,
        "print" => MediaType::Print,
        other => MediaType::Other(other.to_owned()),
    };
    pos += 1;
    let condition = if pos < items.len() {
        if !is_keyword(items.get(pos), "and") {
            return None;
        }
        // After a media type, the condition may not use `or`.
        Some(parse_condition(&items[pos + 1..], false, 0)?)
    } else {
        None
    };
    Some(MediaQuery {
        negated,
        media_type,
        condition,
    })
}

/// `<media-condition>`: `not <in-parens>`, or `<in-parens>` joined by all
/// `and` or all `or` (mixing them is invalid).
/// Deepest nesting of parenthesized conditions; deeper is unknown.
const MAX_DEPTH: usize = 32;

fn parse_condition(
    items: &[&ComponentValue],
    allow_or: bool,
    depth: usize,
) -> Option<MediaCondition> {
    if is_keyword(items.first(), "not") {
        if items.len() != 2 {
            return None;
        }
        return Some(MediaCondition::Not(Box::new(parse_in_parens(
            items[1], depth,
        )?)));
    }
    let mut parts = vec![parse_in_parens(items.first()?, depth)?];
    let mut joiner: Option<String> = None;
    let mut i = 1;
    while i < items.len() {
        let kw = items[i].as_ident()?.to_ascii_lowercase();
        if !(kw == "and" || (kw == "or" && allow_or)) {
            return None;
        }
        if joiner.as_ref().is_some_and(|j| *j != kw) {
            return None;
        }
        joiner = Some(kw);
        parts.push(parse_in_parens(items.get(i + 1)?, depth)?);
        i += 2;
    }
    Some(match joiner.as_deref() {
        None => parts.remove(0),
        Some("and") => MediaCondition::And(parts),
        _ => MediaCondition::Or(parts),
    })
}

/// `( <media-condition> )`, `( <media-feature> )`, or general-enclosed.
fn parse_in_parens(cv: &ComponentValue, depth: usize) -> Option<MediaCondition> {
    if depth > MAX_DEPTH {
        return Some(MediaCondition::Unknown);
    }
    match cv {
        ComponentValue::Block {
            kind: BlockKind::Paren,
            content,
        } => {
            let inner = significant(content);
            let nested = matches!(
                inner.first(),
                Some(ComponentValue::Block {
                    kind: BlockKind::Paren,
                    ..
                })
            ) || (is_keyword(inner.first(), "not") && inner.len() == 2);
            if nested && let Some(c) = parse_condition(&inner, true, depth + 1) {
                return Some(c);
            }
            Some(parse_feature(&inner).unwrap_or(MediaCondition::Unknown))
        }
        // A function is general-enclosed too.
        ComponentValue::Function { .. } => Some(MediaCondition::Unknown),
        _ => None,
    }
}

fn range_feature(name: &str) -> Option<RangeFeature> {
    Some(match name {
        "width" => RangeFeature::Width,
        "height" => RangeFeature::Height,
        "aspect-ratio" => RangeFeature::AspectRatio,
        "resolution" => RangeFeature::Resolution,
        _ => return None,
    })
}

/// Parse the value of a range feature; `rest` is everything after the
/// operator (a ratio is three tokens).
fn parse_value(feature: RangeFeature, rest: &[&ComponentValue]) -> Option<MediaValue> {
    match feature {
        RangeFeature::Width | RangeFeature::Height => match rest {
            [v] => LengthPercentage::parse_length(v).map(MediaValue::Length),
            _ => None,
        },
        RangeFeature::AspectRatio => {
            let num = |cv: &ComponentValue| match cv {
                ComponentValue::Token(Token::Number { value, .. }) if *value >= 0.0 => Some(*value),
                _ => None,
            };
            match rest {
                [n] => Some(MediaValue::Ratio(num(n)?)),
                [a, ComponentValue::Token(Token::Delim('/')), b] => {
                    let (a, b) = (num(a)?, num(b)?);
                    Some(MediaValue::Ratio(if b == 0.0 {
                        f32::INFINITY
                    } else {
                        a / b
                    }))
                }
                _ => None,
            }
        }
        RangeFeature::Resolution => match rest {
            [ComponentValue::Token(Token::Dimension { value, unit, .. })] => {
                let dppx = match unit.to_ascii_lowercase().as_str() {
                    "dppx" | "x" => *value,
                    "dpi" => value / 96.0,
                    "dpcm" => value * 2.54 / 96.0,
                    _ => return None,
                };
                Some(MediaValue::Resolution(dppx))
            }
            _ => None,
        },
    }
}

/// Split a range-syntax feature at its comparison operators. `<=` and
/// `>=` are two delim tokens.
fn split_ops<'a>(
    items: &[&'a ComponentValue],
) -> Option<Vec<Result<Comparison, Vec<&'a ComponentValue>>>> {
    let mut out: Vec<Result<Comparison, Vec<&'a ComponentValue>>> = Vec::new();
    let mut current = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let op = match items[i] {
            ComponentValue::Token(Token::Delim(c @ ('<' | '>' | '='))) => Some(*c),
            _ => None,
        };
        if let Some(c) = op {
            let eq_next = matches!(
                items.get(i + 1),
                Some(ComponentValue::Token(Token::Delim('=')))
            );
            let cmp = match (c, eq_next) {
                ('<', true) => Comparison::Le,
                ('<', false) => Comparison::Lt,
                ('>', true) => Comparison::Ge,
                ('>', false) => Comparison::Gt,
                _ => Comparison::Eq,
            };
            if c != '=' && eq_next {
                i += 1;
            }
            if current.is_empty() {
                return None;
            }
            out.push(Err(std::mem::take(&mut current)));
            out.push(Ok(cmp));
        } else {
            current.push(items[i]);
        }
        i += 1;
    }
    out.push(Err(current));
    Some(out)
}

/// A feature test. Usually one [`MediaFeature`]; a double range
/// (`400px <= width < 800px`) is the `and` of two.
fn parse_feature(items: &[&ComponentValue]) -> Option<MediaCondition> {
    let one = |f| Some(MediaCondition::Feature(f));
    let name = items.first()?.as_ident().map(str::to_ascii_lowercase);

    // `(name)` boolean context.
    if items.len() == 1 {
        let name = name?;
        return one(match range_feature(&name) {
            Some(f) => MediaFeature::Boolean(f),
            None => MediaFeature::Discrete { name, value: None },
        });
    }

    // `(name: value)`, with `min-`/`max-` prefixes on range features.
    if matches!(items.get(1), Some(ComponentValue::Token(Token::Colon))) {
        let name = name?;
        let (op, base) = if let Some(rest) = name.strip_prefix("min-") {
            (Comparison::Ge, rest)
        } else if let Some(rest) = name.strip_prefix("max-") {
            (Comparison::Le, rest)
        } else {
            (Comparison::Eq, name.as_str())
        };
        if let Some(feature) = range_feature(base) {
            let value = parse_value(feature, &items[2..])?;
            return one(MediaFeature::Range { feature, op, value });
        }
        if op != Comparison::Eq {
            return one(MediaFeature::Unknown);
        }
        return one(match &items[2..] {
            [v] => match v.as_ident() {
                Some(kw) => MediaFeature::Discrete {
                    name,
                    value: Some(kw.to_ascii_lowercase()),
                },
                None => MediaFeature::Unknown,
            },
            _ => MediaFeature::Unknown,
        });
    }

    // Range syntax: `name op value`, `value op name`, or
    // `value op name op value`.
    let parts = split_ops(items)?;
    let feature_at = |part: &Vec<&ComponentValue>| match part.as_slice() {
        [cv] => cv
            .as_ident()
            .and_then(|n| range_feature(&n.to_ascii_lowercase())),
        _ => None,
    };
    match parts.as_slice() {
        [Err(a), Ok(op), Err(b)] => {
            if let Some(feature) = feature_at(a) {
                let value = parse_value(feature, b)?;
                one(MediaFeature::Range {
                    feature,
                    op: *op,
                    value,
                })
            } else {
                let feature = feature_at(b)?;
                let value = parse_value(feature, a)?;
                one(MediaFeature::Range {
                    feature,
                    op: op.flip(),
                    value,
                })
            }
        }
        [Err(a), Ok(op1), Err(f), Ok(op2), Err(b)] => {
            // Both operators must point the same way.
            let lt = |o: &Comparison| matches!(o, Comparison::Lt | Comparison::Le);
            let gt = |o: &Comparison| matches!(o, Comparison::Gt | Comparison::Ge);
            if !((lt(op1) && lt(op2)) || (gt(op1) && gt(op2))) {
                return None;
            }
            let feature = feature_at(f)?;
            let low = parse_value(feature, a)?;
            let high = parse_value(feature, b)?;
            Some(MediaCondition::And(vec![
                MediaCondition::Feature(MediaFeature::Range {
                    feature,
                    op: op1.flip(),
                    value: low,
                }),
                MediaCondition::Feature(MediaFeature::Range {
                    feature,
                    op: *op2,
                    value: high,
                }),
            ]))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::component_values;
    use crate::value::Length;
    use crate::value::LengthUnit;

    fn parse(src: &str) -> Vec<MediaQuery> {
        parse_media_query_list(&component_values(src))
    }

    fn cond(src: &str) -> MediaCondition {
        let q = parse(src);
        assert_eq!(q.len(), 1, "{src}");
        q[0].condition
            .clone()
            .unwrap_or_else(|| panic!("no condition: {src}"))
    }

    fn range(feature: RangeFeature, op: Comparison, px: f32) -> MediaCondition {
        MediaCondition::Feature(MediaFeature::Range {
            feature,
            op,
            value: MediaValue::Length(LengthPercentage::Length(Length::px(px))),
        })
    }

    #[test]
    fn empty_is_all() {
        assert_eq!(parse(""), [MediaQuery::all()]);
        assert_eq!(parse("  "), [MediaQuery::all()]);
    }

    #[test]
    fn types_and_features() {
        let q = parse("screen and (min-width: 600px) and (max-height: 50em)");
        assert_eq!(q.len(), 1);
        assert!(!q[0].negated);
        assert_eq!(q[0].media_type, MediaType::Screen);
        assert_eq!(
            q[0].condition,
            Some(MediaCondition::And(vec![
                range(RangeFeature::Width, Comparison::Ge, 600.0),
                MediaCondition::Feature(MediaFeature::Range {
                    feature: RangeFeature::Height,
                    op: Comparison::Le,
                    value: MediaValue::Length(LengthPercentage::Length(Length::new(
                        50.0,
                        LengthUnit::Em
                    ))),
                }),
            ]))
        );
    }

    #[test]
    fn feature_only_and_not() {
        let q = parse("(width: 0), not print, only screen");
        assert_eq!(q.len(), 3);
        assert_eq!(q[0].media_type, MediaType::All);
        assert_eq!(
            q[0].condition,
            Some(range(RangeFeature::Width, Comparison::Eq, 0.0))
        );
        assert!(q[1].negated);
        assert_eq!(q[1].media_type, MediaType::Print);
        assert_eq!(q[2].media_type, MediaType::Screen);
    }

    #[test]
    fn invalid_becomes_not_all() {
        for bad in [
            "and (min-width: 1px)",
            "screen (min-width: 1px)",
            "screen and",
            "screen and (a) or (b)",
            "(a) and (b) or (c)",
        ] {
            assert_eq!(parse(bad), [MediaQuery::not_all()], "{bad}");
        }
        // Unrecognised parenthesized content is general-enclosed: valid,
        // and false when evaluated.
        for unknown in ["(min-width 1px)", "(400px < width > 100px)", "(width < )"] {
            assert_eq!(cond(unknown), MediaCondition::Unknown, "{unknown}");
        }
    }

    #[test]
    fn math_functions_are_lengths() {
        assert_ne!(
            cond("(width >= calc(1rem * 2 + 31rem))"),
            MediaCondition::Unknown
        );
        assert_eq!(cond("(width >= calc(1 * 2))"), MediaCondition::Unknown);
    }

    #[test]
    fn range_syntax() {
        assert_eq!(
            cond("(width >= 600px)"),
            range(RangeFeature::Width, Comparison::Ge, 600.0)
        );
        assert_eq!(
            cond("(600px < width)"),
            range(RangeFeature::Width, Comparison::Gt, 600.0)
        );
        assert_eq!(
            cond("(height = 10px)"),
            range(RangeFeature::Height, Comparison::Eq, 10.0)
        );
        assert_eq!(
            cond("(400px <= width < 800px)"),
            MediaCondition::And(vec![
                range(RangeFeature::Width, Comparison::Ge, 400.0),
                range(RangeFeature::Width, Comparison::Lt, 800.0),
            ])
        );
        assert_eq!(
            cond("(800px > width >= 400px)"),
            MediaCondition::And(vec![
                range(RangeFeature::Width, Comparison::Lt, 800.0),
                range(RangeFeature::Width, Comparison::Ge, 400.0),
            ])
        );
    }

    #[test]
    fn discrete_ratio_and_resolution() {
        assert_eq!(
            cond("(prefers-color-scheme: Dark)"),
            MediaCondition::Feature(MediaFeature::Discrete {
                name: "prefers-color-scheme".into(),
                value: Some("dark".into())
            })
        );
        assert_eq!(
            cond("(hover)"),
            MediaCondition::Feature(MediaFeature::Discrete {
                name: "hover".into(),
                value: None
            })
        );
        assert_eq!(
            cond("(min-aspect-ratio: 16/9)"),
            MediaCondition::Feature(MediaFeature::Range {
                feature: RangeFeature::AspectRatio,
                op: Comparison::Ge,
                value: MediaValue::Ratio(16.0 / 9.0),
            })
        );
        assert_eq!(
            cond("(resolution >= 192dpi)"),
            MediaCondition::Feature(MediaFeature::Range {
                feature: RangeFeature::Resolution,
                op: Comparison::Ge,
                value: MediaValue::Resolution(2.0),
            })
        );
        assert_eq!(
            cond("(width)"),
            MediaCondition::Feature(MediaFeature::Boolean(RangeFeature::Width))
        );
        assert_eq!(
            cond("(min-color: 2)"),
            MediaCondition::Feature(MediaFeature::Unknown)
        );
    }

    #[test]
    fn nested_conditions() {
        assert_eq!(
            cond("not (hover: none)"),
            MediaCondition::Not(Box::new(MediaCondition::Feature(MediaFeature::Discrete {
                name: "hover".into(),
                value: Some("none".into())
            })))
        );
        let c = cond("((width > 1px) or (height > 1px)) and (not (hover))");
        let MediaCondition::And(parts) = c else {
            panic!("expected and");
        };
        assert!(matches!(parts[0], MediaCondition::Or(_)));
        assert!(matches!(parts[1], MediaCondition::Not(_)));
        assert_eq!(cond("(foo(bar))"), MediaCondition::Unknown);
        assert_eq!(
            cond("not (unknown stuff here)"),
            MediaCondition::Not(Box::new(MediaCondition::Unknown))
        );
    }
}
