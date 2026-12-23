//! Math functions: `calc()`, `min()`, `max()` and `clamp()`, per [CSS
//! Values 4 §10][math].
//!
//! Parsing builds an expression tree and type-checks it. Evaluating it
//! needs context (font sizes, the viewport, a percentage basis), so that
//! is left to `luma-style`.
//!
//! Simplifications: only number, length and percentage types (no angles,
//! times or resolutions); the constants `pi`, `e` and `infinity` are
//! supported, other math functions (`round()`, `abs()`, ...) are not.
//!
//! [math]: https://www.w3.org/TR/css-values-4/#math

use crate::parser::{BlockKind, ComponentValue};
use crate::tokenizer::Token;
use crate::value::{Length, LengthUnit};

/// Deepest nesting of parentheses and math functions accepted.
pub const MAX_MATH_DEPTH: usize = 32;

/// A math expression.
#[derive(Debug, Clone, PartialEq)]
pub enum MathExpr {
    /// A plain number.
    Number(f32),
    /// A length in any unit.
    Length(Length),
    /// A percentage (`50.0` for `50%`).
    Percentage(f32),
    /// The sum of the terms.
    Sum(Vec<MathExpr>),
    /// The negation of the operand (from `-`).
    Negate(Box<MathExpr>),
    /// The product of the factors. At most one is not a number.
    Product(Vec<MathExpr>),
    /// The reciprocal of a number (from `/`).
    Invert(Box<MathExpr>),
    /// `min()`
    Min(Vec<MathExpr>),
    /// `max()`
    Max(Vec<MathExpr>),
    /// `clamp(min, value, max)`
    Clamp(Box<[MathExpr; 3]>),
}

/// The type of a math expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MathType {
    /// `<number>`
    Number,
    /// `<length>`
    Length,
    /// `<percentage>`
    Percentage,
    /// A mix of lengths and percentages.
    LengthPercentage,
}

impl MathType {
    /// Whether this type may stand for a `<length-percentage>`.
    pub fn is_length_percentage(self) -> bool {
        !matches!(self, MathType::Number)
    }

    /// The type of `a + b`, if they can be added.
    fn add(self, other: MathType) -> Option<MathType> {
        use MathType as T;
        Some(match (self, other) {
            (T::Number, T::Number) => T::Number,
            (T::Number, _) | (_, T::Number) => return None,
            (a, b) if a == b => a,
            _ => T::LengthPercentage,
        })
    }
}

impl MathExpr {
    /// Parse a math function (`calc()`, `min()`, `max()`, `clamp()`).
    /// `None` if `cv` is not one, or it is malformed or mistyped.
    pub fn parse(cv: &ComponentValue) -> Option<MathExpr> {
        let expr = parse_function(cv, 0)?;
        expr.ty()?;
        Some(expr)
    }

    /// Whether `cv` is a call to a math function, valid or not.
    pub fn is_math_function(cv: &ComponentValue) -> bool {
        matches!(cv, ComponentValue::Function { name, .. } if math_function_name(name).is_some())
    }

    /// The expression's type; `None` if it is mistyped (adding a number
    /// to a length, multiplying two lengths, dividing by a length).
    pub fn ty(&self) -> Option<MathType> {
        use MathType as T;
        Some(match self {
            MathExpr::Number(_) => T::Number,
            MathExpr::Length(_) => T::Length,
            MathExpr::Percentage(_) => T::Percentage,
            MathExpr::Negate(e) => e.ty()?,
            MathExpr::Invert(e) => match e.ty()? {
                T::Number => T::Number,
                _ => return None,
            },
            MathExpr::Sum(terms) | MathExpr::Min(terms) | MathExpr::Max(terms) => {
                let mut ty = terms.first()?.ty()?;
                for t in &terms[1..] {
                    ty = ty.add(t.ty()?)?;
                }
                ty
            }
            MathExpr::Clamp(args) => args[0].ty()?.add(args[1].ty()?)?.add(args[2].ty()?)?,
            MathExpr::Product(factors) => {
                let mut ty = T::Number;
                for f in factors {
                    match (ty, f.ty()?) {
                        (T::Number, t) => ty = t,
                        (_, T::Number) => {}
                        _ => return None,
                    }
                }
                ty
            }
        })
    }

    /// The value of a number-typed expression; `None` for any other type.
    /// Infinities are clamped to `±f32::MAX`, NaN becomes 0.
    pub fn eval_number(&self) -> Option<f32> {
        if self.ty()? != MathType::Number {
            return None;
        }
        Some(finite(self.eval(&mut |_| 0.0, 0.0)))
    }

    /// Evaluate with every length converted by `length` and percentages
    /// taken of `percent_basis`. The result may be infinite or NaN.
    pub fn eval(&self, length: &mut dyn FnMut(Length) -> f32, percent_basis: f32) -> f32 {
        match self {
            MathExpr::Number(n) => *n,
            MathExpr::Length(l) => length(*l),
            MathExpr::Percentage(p) => percent_basis * p / 100.0,
            MathExpr::Sum(terms) => terms.iter().map(|t| t.eval(length, percent_basis)).sum(),
            MathExpr::Negate(e) => -e.eval(length, percent_basis),
            MathExpr::Product(factors) => factors
                .iter()
                .map(|f| f.eval(length, percent_basis))
                .product(),
            MathExpr::Invert(e) => 1.0 / e.eval(length, percent_basis),
            MathExpr::Min(args) => args
                .iter()
                .map(|a| a.eval(length, percent_basis))
                .fold(f32::INFINITY, f32::min),
            MathExpr::Max(args) => args
                .iter()
                .map(|a| a.eval(length, percent_basis))
                .fold(f32::NEG_INFINITY, f32::max),
            MathExpr::Clamp(args) => {
                let [lo, v, hi] = &**args;
                let lo = lo.eval(length, percent_basis);
                let v = v.eval(length, percent_basis);
                let hi = hi.eval(length, percent_basis);
                // `max(lo, min(v, hi))`: the minimum wins a conflict.
                v.min(hi).max(lo)
            }
        }
    }
}

/// Clamp infinities to the largest finite values, and NaN to zero.
pub fn finite(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(-f32::MAX, f32::MAX)
    }
}

#[derive(Clone, Copy)]
enum Function {
    Calc,
    Min,
    Max,
    Clamp,
}

fn math_function_name(name: &str) -> Option<Function> {
    Some(match name.to_ascii_lowercase().as_str() {
        "calc" | "-webkit-calc" => Function::Calc,
        "min" => Function::Min,
        "max" => Function::Max,
        "clamp" => Function::Clamp,
        _ => return None,
    })
}

fn parse_function(cv: &ComponentValue, depth: usize) -> Option<MathExpr> {
    let ComponentValue::Function { name, args } = cv else {
        return None;
    };
    if depth > MAX_MATH_DEPTH {
        return None;
    }
    let function = math_function_name(name)?;
    let mut parts = args
        .split(|a| matches!(a, ComponentValue::Token(Token::Comma)))
        .map(|part| parse_sum(part, depth + 1));
    match function {
        Function::Calc => {
            let e = parts.next()??;
            parts.next().is_none().then_some(e)
        }
        Function::Min | Function::Max => {
            let args: Vec<MathExpr> = parts.collect::<Option<_>>()?;
            Some(match function {
                Function::Min => MathExpr::Min(args),
                _ => MathExpr::Max(args),
            })
        }
        Function::Clamp => {
            let args: Vec<MathExpr> = parts.collect::<Option<_>>()?;
            let args: [MathExpr; 3] = args.try_into().ok()?;
            Some(MathExpr::Clamp(Box::new(args)))
        }
    }
}

/// `<calc-sum> = <calc-product> [ [ '+' | '-' ] <calc-product> ]*`. The
/// operators need whitespace on both sides.
fn parse_sum(items: &[ComponentValue], depth: usize) -> Option<MathExpr> {
    let items = trim(items);
    let mut terms = Vec::new();
    let mut start = 0;
    let mut negate_next = false;
    let mut i = 0;
    while i < items.len() {
        let op = match &items[i] {
            ComponentValue::Token(Token::Delim(c @ ('+' | '-'))) => Some(*c),
            _ => None,
        };
        if let Some(op) = op {
            let spaced = i > 0
                && items[i - 1].is_whitespace()
                && items.get(i + 1).is_some_and(ComponentValue::is_whitespace);
            if !spaced {
                return None;
            }
            let term = parse_product(&items[start..i], depth)?;
            terms.push(if negate_next {
                MathExpr::Negate(Box::new(term))
            } else {
                term
            });
            negate_next = op == '-';
            start = i + 1;
        }
        i += 1;
    }
    let last = parse_product(&items[start..], depth)?;
    terms.push(if negate_next {
        MathExpr::Negate(Box::new(last))
    } else {
        last
    });
    Some(if terms.len() == 1 {
        terms.remove(0)
    } else {
        MathExpr::Sum(terms)
    })
}

/// `<calc-product> = <calc-value> [ [ '*' | '/' ] <calc-value> ]*`.
fn parse_product(items: &[ComponentValue], depth: usize) -> Option<MathExpr> {
    let items: Vec<&ComponentValue> = items.iter().filter(|cv| !cv.is_whitespace()).collect();
    let mut factors = vec![parse_value(items.first()?, depth)?];
    let mut i = 1;
    while i < items.len() {
        let op = match items[i] {
            ComponentValue::Token(Token::Delim(c @ ('*' | '/'))) => *c,
            _ => return None,
        };
        let v = parse_value(items.get(i + 1)?, depth)?;
        factors.push(if op == '/' {
            MathExpr::Invert(Box::new(v))
        } else {
            v
        });
        i += 2;
    }
    Some(if factors.len() == 1 {
        factors.remove(0)
    } else {
        MathExpr::Product(factors)
    })
}

/// `<calc-value> = <number> | <dimension> | <percentage> |
/// <calc-keyword> | ( <calc-sum> )`, or a nested math function.
fn parse_value(cv: &ComponentValue, depth: usize) -> Option<MathExpr> {
    match cv {
        ComponentValue::Token(Token::Number { value, .. }) => Some(MathExpr::Number(*value)),
        ComponentValue::Token(Token::Percentage(p)) => Some(MathExpr::Percentage(*p)),
        ComponentValue::Token(Token::Dimension { value, unit, .. }) => Some(MathExpr::Length(
            Length::new(*value, LengthUnit::from_name(unit)?),
        )),
        ComponentValue::Token(Token::Ident(name)) => {
            Some(MathExpr::Number(match name.to_ascii_lowercase().as_str() {
                "pi" => std::f32::consts::PI,
                "e" => std::f32::consts::E,
                "infinity" => f32::INFINITY,
                "-infinity" => f32::NEG_INFINITY,
                "nan" => f32::NAN,
                _ => return None,
            }))
        }
        ComponentValue::Block {
            kind: BlockKind::Paren,
            content,
        } => {
            if depth > MAX_MATH_DEPTH {
                return None;
            }
            parse_sum(content, depth + 1)
        }
        ComponentValue::Function { .. } => parse_function(cv, depth + 1),
        _ => None,
    }
}

fn trim(items: &[ComponentValue]) -> &[ComponentValue] {
    let start = items.iter().take_while(|cv| cv.is_whitespace()).count();
    let end = items.len()
        - items[start..]
            .iter()
            .rev()
            .take_while(|cv| cv.is_whitespace())
            .count();
    &items[start..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::component_values;

    fn parse(src: &str) -> Option<MathExpr> {
        let v = component_values(src);
        assert_eq!(v.len(), 1, "{src:?}");
        MathExpr::parse(&v[0])
    }

    fn ty(src: &str) -> Option<MathType> {
        parse(src).and_then(|e| e.ty())
    }

    fn px(src: &str) -> f32 {
        parse(src)
            .unwrap_or_else(|| panic!("{src:?} invalid"))
            .eval(&mut |l| l.absolute_px().unwrap_or(l.value * 10.0), 200.0)
    }

    #[test]
    fn arithmetic_and_precedence() {
        assert_eq!(px("calc(1px + 2px * 3)"), 7.0);
        assert_eq!(px("calc((1px + 2px) * 3)"), 9.0);
        assert_eq!(px("calc(10px - 2px - 3px)"), 5.0);
        assert_eq!(px("calc(12px / 4 * 2)"), 6.0);
        assert_eq!(px("calc(2 * 3px)"), 6.0);
        assert_eq!(px("calc(100% - 16px)"), 184.0);
        assert_eq!(px("calc(1em + 1in)"), 106.0);
        assert_eq!(px("calc(calc(1px + 1px) * 2)"), 4.0);
        assert_eq!(px("-webkit-calc(1px)"), 1.0);
    }

    #[test]
    fn min_max_clamp() {
        assert_eq!(px("min(100%, 600px)"), 200.0);
        assert_eq!(px("max(10px, 2px, 30px)"), 30.0);
        assert_eq!(px("clamp(10px, 50%, 50px)"), 50.0);
        assert_eq!(px("clamp(10px, 1px, 50px)"), 10.0);
        assert_eq!(px("clamp(60px, 1px, 50px)"), 60.0, "min wins");
        assert_eq!(px("min(1px + 2px, 2px)"), 2.0, "args are sums");
        assert_eq!(px("calc(min(5px, 9px) * 2)"), 10.0);
        assert!(parse("clamp(1px, 2px)").is_none());
        assert!(parse("min()").is_none());
    }

    #[test]
    fn types() {
        assert_eq!(ty("calc(1 + 2)"), Some(MathType::Number));
        assert_eq!(ty("calc(1px + 2em)"), Some(MathType::Length));
        assert_eq!(ty("calc(10%)"), Some(MathType::Percentage));
        assert_eq!(ty("calc(10% + 1px)"), Some(MathType::LengthPercentage));
        assert_eq!(ty("calc(2px * 3)"), Some(MathType::Length));
        assert_eq!(ty("calc(2px / 3)"), Some(MathType::Length));
        assert_eq!(parse("calc(1px + 1)"), None, "length + number");
        assert_eq!(parse("calc(0 + 1px)"), None, "unitless zero is a number");
        assert_eq!(parse("calc(2px * 3px)"), None);
        assert_eq!(parse("calc(2px / 1px)"), None);
        assert_eq!(parse("calc(2 / 1px)"), None);
        assert_eq!(parse("min(1px, 2)"), None);
        assert_eq!(parse("calc(1deg)"), None, "angles are not modelled");
    }

    #[test]
    fn whitespace_around_plus_and_minus() {
        assert!(parse("calc(1px+2px)").is_none());
        assert!(parse("calc(1px +2px)").is_none());
        assert!(parse("calc(1px -2px)").is_none());
        assert!(parse("calc(1px - 2px)").is_some());
        assert!(parse("calc(1px*2)").is_some(), "* and / need no whitespace");
        assert!(parse("calc( 1px )").is_some());
    }

    #[test]
    fn malformed() {
        for bad in [
            "calc()",
            "calc(1px 2px)",
            "calc(1px * )",
            "calc(* 2)",
            "calc(1px, 2px)",
            "calc(red)",
            "calc(1px + )",
            "calc([1px])",
            "rgb(1px)",
        ] {
            assert!(parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn numbers_and_non_finite_values() {
        assert_eq!(parse("calc(1 + 1)").unwrap().eval_number(), Some(2.0));
        assert_eq!(parse("calc(1px)").unwrap().eval_number(), None);
        assert_eq!(parse("calc(1 / 0)").unwrap().eval_number(), Some(f32::MAX));
        assert_eq!(
            parse("calc(-1 / 0)").unwrap().eval_number(),
            Some(-f32::MAX)
        );
        assert_eq!(parse("calc(0 / 0)").unwrap().eval_number(), Some(0.0));
        assert_eq!(
            parse("calc(pi)").unwrap().eval_number(),
            Some(std::f32::consts::PI)
        );
    }

    #[test]
    fn nesting_depth_is_limited() {
        let deep = format!("{}1px{}", "calc(".repeat(40), ")".repeat(40));
        assert!(parse(&deep).is_none());
        let ok = format!("{}1px{}", "calc(".repeat(10), ")".repeat(10));
        assert!(parse(&ok).is_some());
        let parens = format!("calc({}1px{})", "(".repeat(40), ")".repeat(40));
        assert!(parse(&parens).is_none());
    }
}
