//! Transforms: `transform`, `transform-origin`, and the individual
//! `translate`, `rotate` and `scale` properties ([CSS Transforms 1][t1],
//! [CSS Transforms 2][t2]), and the 2D matrices they make.
//!
//! [t1]: https://www.w3.org/TR/css-transforms-1/
//! [t2]: https://www.w3.org/TR/css-transforms-2/
//!
//! Rendering is 2D: 3D functions are flattened by dropping their `z`
//! parts (an orthographic projection), so `rotateX(60deg)` squashes the
//! box vertically by half, and `perspective()` is ignored.

use luma_css::{ComponentValue, LengthPercentage, Token};

use crate::computed::LengthPct;
use crate::visual::parse_angle;

/// One transform function. Lengths are `L`: specified or computed.
#[derive(Debug, Clone, PartialEq)]
pub enum TransformFn<L> {
    /// `translate(x, y)` (percentages are of the border box).
    Translate(L, L),
    /// `scale(x, y)`
    Scale(f32, f32),
    /// `rotate(angle)`, in radians, clockwise.
    Rotate(f32),
    /// `skew(x, y)`, in radians.
    Skew(f32, f32),
    /// `matrix(a, b, c, d, e, f)`, or a flattened 3D function.
    Matrix([f32; 6]),
}

impl<L> TransformFn<L> {
    /// Convert the lengths.
    pub fn map<M>(&self, f: impl Fn(&L) -> M) -> TransformFn<M> {
        match self {
            TransformFn::Translate(x, y) => TransformFn::Translate(f(x), f(y)),
            TransformFn::Scale(x, y) => TransformFn::Scale(*x, *y),
            TransformFn::Rotate(a) => TransformFn::Rotate(*a),
            TransformFn::Skew(x, y) => TransformFn::Skew(*x, *y),
            TransformFn::Matrix(m) => TransformFn::Matrix(*m),
        }
    }
}

impl TransformFn<LengthPct> {
    /// The function's matrix, with percentages of a `width` × `height`
    /// border box.
    pub fn matrix(&self, width: f32, height: f32) -> Affine {
        match *self {
            TransformFn::Translate(x, y) => Affine::translate(x.resolve(width), y.resolve(height)),
            TransformFn::Scale(x, y) => Affine::new([x, 0.0, 0.0, y, 0.0, 0.0]),
            TransformFn::Rotate(a) => {
                let (s, c) = a.sin_cos();
                Affine::new([c, s, -s, c, 0.0, 0.0])
            }
            TransformFn::Skew(x, y) => Affine::new([1.0, y.tan(), x.tan(), 1.0, 0.0, 0.0]),
            TransformFn::Matrix(m) => Affine::new(m),
        }
    }
}

/// A 2D affine transformation: `(x, y)` maps to
/// `(a·x + c·y + e, b·x + d·y + f)`, as in CSS `matrix()`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine {
    /// `[a, b, c, d, e, f]`
    pub m: [f32; 6],
}

impl Affine {
    /// The identity.
    pub const IDENTITY: Affine = Affine {
        m: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    };

    /// A matrix from its six components; non-finite ones become those
    /// of the identity.
    pub fn new(m: [f32; 6]) -> Affine {
        let id = Self::IDENTITY.m;
        let mut out = m;
        for (v, d) in out.iter_mut().zip(id) {
            if !v.is_finite() {
                *v = d;
            }
        }
        Affine { m: out }
    }

    /// A translation.
    pub fn translate(x: f32, y: f32) -> Affine {
        Affine::new([1.0, 0.0, 0.0, 1.0, x, y])
    }

    /// `self · other`: apply `other` first, then `self`.
    pub fn then_apply(&self, other: &Affine) -> Affine {
        let [a1, b1, c1, d1, e1, f1] = self.m;
        let [a2, b2, c2, d2, e2, f2] = other.m;
        Affine::new([
            a1 * a2 + c1 * b2,
            b1 * a2 + d1 * b2,
            a1 * c2 + c1 * d2,
            b1 * c2 + d1 * d2,
            a1 * e2 + c1 * f2 + e1,
            b1 * e2 + d1 * f2 + f1,
        ])
    }

    /// Map a point.
    pub fn apply(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let [a, b, c, d, e, f] = self.m;
        (a * x + c * y + e, b * x + d * y + f)
    }

    /// The inverse, if the matrix is invertible.
    pub fn invert(&self) -> Option<Affine> {
        let [a, b, c, d, e, f] = self.m;
        let det = a * d - b * c;
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let inv = 1.0 / det;
        let m = [
            d * inv,
            -b * inv,
            -c * inv,
            a * inv,
            (c * f - d * e) * inv,
            (b * e - a * f) * inv,
        ];
        m.iter().all(|v| v.is_finite()).then_some(Affine { m })
    }

    /// Whether this is the identity.
    pub fn is_identity(&self) -> bool {
        *self == Self::IDENTITY
    }
}

/// Parse a `transform` value: `none` (an empty list) or functions.
pub(crate) fn parse_transform(v: &[ComponentValue]) -> Option<Vec<TransformFn<LengthPercentage>>> {
    let parts: Vec<&ComponentValue> = v.iter().filter(|cv| !cv.is_whitespace()).collect();
    if let [only] = parts.as_slice()
        && ident(only).as_deref() == Some("none")
    {
        return Some(Vec::new());
    }
    if parts.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for part in parts {
        let ComponentValue::Function { name, args } = part else {
            return None;
        };
        if let Some(f) = parse_function(&name.to_ascii_lowercase(), args)? {
            out.push(f);
        }
    }
    Some(out)
}

/// One transform function; `Some(None)` for one that does nothing in 2D.
fn parse_function(
    name: &str,
    args: &[ComponentValue],
) -> Option<Option<TransformFn<LengthPercentage>>> {
    let a: Vec<&ComponentValue> = args
        .iter()
        .filter(|cv| !cv.is_whitespace() && !matches!(cv, ComponentValue::Token(Token::Comma)))
        .collect();
    let lp = |cv: &ComponentValue| LengthPercentage::parse(cv);
    let len = |cv: &ComponentValue| LengthPercentage::parse_length(cv);
    let zero = || LengthPercentage::Percentage(0.0);
    let num = number;
    let factor = |cv: &ComponentValue| match cv {
        ComponentValue::Token(Token::Percentage(p)) => Some(p / 100.0),
        _ => number(cv),
    };
    let angle = |cv: &ComponentValue| parse_angle(cv).map(f32::to_radians);
    Some(Some(match (name, a.as_slice()) {
        ("matrix", [a, b, c, d, e, f]) => {
            TransformFn::Matrix([num(a)?, num(b)?, num(c)?, num(d)?, num(e)?, num(f)?])
        }
        ("matrix3d", m) if m.len() == 16 => {
            let v: Vec<f32> = m.iter().map(|cv| num(cv)).collect::<Option<_>>()?;
            TransformFn::Matrix([v[0], v[1], v[4], v[5], v[12], v[13]])
        }
        ("translate", [x]) => TransformFn::Translate(lp(x)?, zero()),
        ("translate", [x, y]) => TransformFn::Translate(lp(x)?, lp(y)?),
        ("translatex", [x]) => TransformFn::Translate(lp(x)?, zero()),
        ("translatey", [y]) => TransformFn::Translate(zero(), lp(y)?),
        ("translate3d", [x, y, z]) => {
            len(z)?;
            TransformFn::Translate(lp(x)?, lp(y)?)
        }
        ("translatez", [z]) => {
            len(z)?;
            return Some(None);
        }
        ("scale", [s]) => {
            let s = factor(s)?;
            TransformFn::Scale(s, s)
        }
        ("scale", [x, y]) => TransformFn::Scale(factor(x)?, factor(y)?),
        ("scalex", [x]) => TransformFn::Scale(factor(x)?, 1.0),
        ("scaley", [y]) => TransformFn::Scale(1.0, factor(y)?),
        ("scale3d", [x, y, z]) => {
            factor(z)?;
            TransformFn::Scale(factor(x)?, factor(y)?)
        }
        ("scalez", [z]) => {
            factor(z)?;
            return Some(None);
        }
        ("rotate" | "rotatez", [a]) => TransformFn::Rotate(angle(a)?),
        ("rotatex", [a]) => TransformFn::Matrix(rotate3d(1.0, 0.0, 0.0, angle(a)?)),
        ("rotatey", [a]) => TransformFn::Matrix(rotate3d(0.0, 1.0, 0.0, angle(a)?)),
        ("rotate3d", [x, y, z, a]) => {
            TransformFn::Matrix(rotate3d(num(x)?, num(y)?, num(z)?, angle(a)?))
        }
        ("skew", [x]) => TransformFn::Skew(angle(x)?, 0.0),
        ("skew", [x, y]) => TransformFn::Skew(angle(x)?, angle(y)?),
        ("skewx", [x]) => TransformFn::Skew(angle(x)?, 0.0),
        ("skewy", [y]) => TransformFn::Skew(0.0, angle(y)?),
        ("perspective", [d]) => {
            if ident(d).as_deref() != Some("none") {
                len(d)?;
            }
            return Some(None);
        }
        _ => return None,
    }))
}

/// The 2D part of a rotation by `angle` about the axis `(x, y, z)`: the
/// upper-left 2×2 of the 3D rotation matrix.
fn rotate3d(x: f32, y: f32, z: f32, angle: f32) -> [f32; 6] {
    let n = (x * x + y * y + z * z).sqrt();
    if !n.is_finite() || n == 0.0 {
        return Affine::IDENTITY.m;
    }
    let (x, y, z) = (x / n, y / n, z / n);
    let (s, c) = angle.sin_cos();
    let t = 1.0 - c;
    [
        t * x * x + c,
        t * x * y + z * s,
        t * x * y - z * s,
        t * y * y + c,
        0.0,
        0.0,
    ]
}

/// `translate`: `none` or one to three lengths (the third, `z`, is
/// dropped).
pub(crate) fn parse_translate(
    v: &[ComponentValue],
) -> Option<Option<TransformFn<LengthPercentage>>> {
    let parts: Vec<&ComponentValue> = v.iter().filter(|cv| !cv.is_whitespace()).collect();
    match parts.as_slice() {
        [n] if ident(n).as_deref() == Some("none") => Some(None),
        [x] => Some(Some(TransformFn::Translate(
            LengthPercentage::parse(x)?,
            LengthPercentage::Percentage(0.0),
        ))),
        [x, y] => Some(Some(TransformFn::Translate(
            LengthPercentage::parse(x)?,
            LengthPercentage::parse(y)?,
        ))),
        [x, y, z] => {
            LengthPercentage::parse_length(z)?;
            Some(Some(TransformFn::Translate(
                LengthPercentage::parse(x)?,
                LengthPercentage::parse(y)?,
            )))
        }
        _ => None,
    }
}

/// `rotate`: `none`, an angle, or an axis (`x`, `y`, `z`, or three
/// numbers) with an angle.
pub(crate) fn parse_rotate(v: &[ComponentValue]) -> Option<Option<TransformFn<LengthPercentage>>> {
    let parts: Vec<&ComponentValue> = v.iter().filter(|cv| !cv.is_whitespace()).collect();
    let angle = |cv: &ComponentValue| parse_angle(cv).map(f32::to_radians);
    let axis = |cv: &ComponentValue| match ident(cv)?.as_str() {
        "x" => Some((1.0, 0.0, 0.0)),
        "y" => Some((0.0, 1.0, 0.0)),
        "z" => Some((0.0, 0.0, 1.0)),
        _ => None,
    };
    let around = |(x, y, z): (f32, f32, f32), a: f32| {
        if x == 0.0 && y == 0.0 {
            TransformFn::Rotate(if z < 0.0 { -a } else { a })
        } else {
            TransformFn::Matrix(rotate3d(x, y, z, a))
        }
    };
    match parts.as_slice() {
        [n] if ident(n).as_deref() == Some("none") => Some(None),
        [a] => Some(Some(TransformFn::Rotate(angle(a)?))),
        [p, q] => {
            if let (Some(ax), Some(a)) = (axis(p), angle(q)) {
                Some(Some(around(ax, a)))
            } else {
                Some(Some(around(axis(q)?, angle(p)?)))
            }
        }
        [p, q, r, s] => {
            // The angle may come first or last.
            let (a, [x, y, z]) = match angle(p) {
                Some(a) if number(p).is_none() => (a, [q, r, s]),
                _ => (angle(s)?, [p, q, r]),
            };
            Some(Some(around((number(x)?, number(y)?, number(z)?), a)))
        }
        _ => None,
    }
}

/// `scale`: `none` or one to three numbers or percentages.
pub(crate) fn parse_scale(v: &[ComponentValue]) -> Option<Option<TransformFn<LengthPercentage>>> {
    let parts: Vec<&ComponentValue> = v.iter().filter(|cv| !cv.is_whitespace()).collect();
    let factor = |cv: &ComponentValue| match cv {
        ComponentValue::Token(Token::Percentage(p)) => Some(p / 100.0),
        _ => number(cv),
    };
    match parts.as_slice() {
        [n] if ident(n).as_deref() == Some("none") => Some(None),
        [s] => {
            let s = factor(s)?;
            Some(Some(TransformFn::Scale(s, s)))
        }
        [x, y] => Some(Some(TransformFn::Scale(factor(x)?, factor(y)?))),
        [x, y, z] => {
            factor(z)?;
            Some(Some(TransformFn::Scale(factor(x)?, factor(y)?)))
        }
        _ => None,
    }
}

/// `transform-origin`: a position of one or two values, and an optional
/// `z` length (dropped).
pub(crate) fn parse_origin(v: &[ComponentValue]) -> Option<(LengthPercentage, LengthPercentage)> {
    let mut parts: Vec<&ComponentValue> = v.iter().filter(|cv| !cv.is_whitespace()).collect();
    if parts.len() == 3 {
        let z = parts.pop()?;
        LengthPercentage::parse_length(z)?;
    }
    if parts.is_empty() || parts.len() > 2 {
        return None;
    }
    crate::visual::parse_position(&parts)
}

fn number(cv: &ComponentValue) -> Option<f32> {
    match cv {
        ComponentValue::Token(Token::Number { value, .. }) => Some(*value),
        _ if luma_css::MathExpr::is_math_function(cv) => {
            luma_css::MathExpr::parse(cv)?.eval_number()
        }
        _ => None,
    }
}

fn ident(cv: &ComponentValue) -> Option<String> {
    match cv {
        ComponentValue::Token(Token::Ident(s)) => Some(s.to_ascii_lowercase()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Option<Vec<TransformFn<LengthPercentage>>> {
        let decls = luma_css::parse_declaration_list(&format!("transform: {s}"));
        parse_transform(&decls[0].value)
    }

    fn close(a: (f32, f32), b: (f32, f32)) -> bool {
        (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4
    }

    #[test]
    fn parses_functions() {
        assert_eq!(parse("none"), Some(Vec::new()));
        assert_eq!(
            parse("translate(10px) scale(2) rotate(90deg)").map(|v| v.len()),
            Some(3)
        );
        assert_eq!(
            parse("translateZ(5px) perspective(100px)"),
            Some(Vec::new())
        );
        assert_eq!(parse("rotate(1)"), None);
        assert_eq!(parse("scale(1, 2, 3)"), None);
        assert_eq!(parse("wobble(1)"), None);
        assert_eq!(parse("translate(10px), scale(2)"), None);
        assert!(matches!(
            parse("skewX(45deg)").as_deref(),
            Some([TransformFn::Skew(x, y)]) if (x - std::f32::consts::FRAC_PI_4).abs() < 1e-6 && *y == 0.0
        ));
    }

    #[test]
    fn matrices_compose_and_invert() {
        let rot: TransformFn<LengthPct> = TransformFn::Rotate(std::f32::consts::FRAC_PI_2);
        assert!(close(rot.matrix(0.0, 0.0).apply((1.0, 0.0)), (0.0, 1.0)));
        let t: TransformFn<LengthPct> =
            TransformFn::Translate(LengthPct::Percent(50.0), LengthPct::Px(3.0));
        assert!(close(t.matrix(100.0, 0.0).apply((0.0, 0.0)), (50.0, 3.0)));
        // translate then scale: the scale applies first to the point.
        let m = t
            .matrix(100.0, 0.0)
            .then_apply(&TransformFn::<LengthPct>::Scale(2.0, 2.0).matrix(0.0, 0.0));
        assert!(close(m.apply((1.0, 1.0)), (52.0, 5.0)));
        let inv = m.invert().unwrap();
        assert!(close(inv.apply((52.0, 5.0)), (1.0, 1.0)));
        assert_eq!(
            TransformFn::<LengthPct>::Scale(0.0, 1.0)
                .matrix(0.0, 0.0)
                .invert(),
            None
        );
        // rotateX(60deg) squashes y by cos 60°.
        let squash = Affine::new(rotate3d(1.0, 0.0, 0.0, 60f32.to_radians()));
        assert!(close(squash.apply((1.0, 1.0)), (1.0, 0.5)));
        assert_eq!(Affine::new([f32::NAN; 6]), Affine::IDENTITY);
    }
}
