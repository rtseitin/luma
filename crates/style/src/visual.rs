//! Values for the properties that change how boxes look but barely how
//! they lay out: `border-radius` ([CSS Backgrounds 3 §5][radius]),
//! `box-shadow` (§7), background images and their positioning (§3),
//! gradients ([CSS Images 3 §3][gradients]), `vertical-align`, the text
//! properties, `outline`, `cursor`, and `list-style-type`.
//!
//! [radius]: https://www.w3.org/TR/css-backgrounds-3/#corners
//! [gradients]: https://www.w3.org/TR/css-images-3/#gradients

use luma_css::{Color, ColorValue, ComponentValue, Length, LengthPercentage, Token};

use crate::computed::LengthPct;
use crate::content::CounterStyle;

fn ident(cv: &ComponentValue) -> Option<String> {
    cv.as_ident().map(str::to_ascii_lowercase)
}

fn comma(cv: &ComponentValue) -> bool {
    matches!(cv, ComponentValue::Token(Token::Comma))
}

fn slash(cv: &ComponentValue) -> bool {
    matches!(cv, ComponentValue::Token(Token::Delim('/')))
}

/// Split a value at top-level commas.
pub(crate) fn layers(v: &[ComponentValue]) -> Vec<&[ComponentValue]> {
    v.split(comma).collect()
}

// ----- corners ------------------------------------------------------------------

/// Four values, one per corner.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Corners<T> {
    /// Top-left.
    pub top_left: T,
    /// Top-right.
    pub top_right: T,
    /// Bottom-right.
    pub bottom_right: T,
    /// Bottom-left.
    pub bottom_left: T,
}

impl<T: Copy> Corners<T> {
    /// The same value at every corner.
    pub fn all(v: T) -> Self {
        Self {
            top_left: v,
            top_right: v,
            bottom_right: v,
            bottom_left: v,
        }
    }
}

/// One corner's radii: horizontal and vertical (percentages of the
/// border box's width and height).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Radius<L> {
    /// Horizontal radius.
    pub h: L,
    /// Vertical radius.
    pub v: L,
}

/// `border-*-radius`: one or two non-negative length-percentages.
pub(crate) fn parse_radius(v: &[ComponentValue]) -> Option<Radius<LengthPercentage>> {
    let lp = |cv: &ComponentValue| LengthPercentage::parse(cv).filter(|l| !l.is_negative());
    match v {
        [a] => {
            let a = lp(a)?;
            Some(Radius { h: a.clone(), v: a })
        }
        [a, b] => Some(Radius {
            h: lp(a)?,
            v: lp(b)?,
        }),
        _ => None,
    }
}

/// `border-radius`: `<lp>{1,4} [ / <lp>{1,4} ]?`, as four corners.
pub(crate) fn parse_border_radius(
    v: &[ComponentValue],
) -> Option<Corners<Radius<LengthPercentage>>> {
    let parts: Vec<&[ComponentValue]> = v.split(slash).collect();
    let side = |p: &[ComponentValue]| -> Option<[LengthPercentage; 4]> {
        let vals: Vec<LengthPercentage> = p
            .iter()
            .map(|cv| LengthPercentage::parse(cv).filter(|l| !l.is_negative()))
            .collect::<Option<_>>()?;
        Some(match vals.as_slice() {
            [a] => [a.clone(), a.clone(), a.clone(), a.clone()],
            [a, b] => [a.clone(), b.clone(), a.clone(), b.clone()],
            [a, b, c] => [a.clone(), b.clone(), c.clone(), b.clone()],
            [a, b, c, d] => [a.clone(), b.clone(), c.clone(), d.clone()],
            _ => return None,
        })
    };
    let (h, v) = match parts.as_slice() {
        [h] => {
            let h = side(h)?;
            (h.clone(), h)
        }
        [h, v] => (side(h)?, side(v)?),
        _ => return None,
    };
    let [h0, h1, h2, h3] = h;
    let [v0, v1, v2, v3] = v;
    Some(Corners {
        top_left: Radius { h: h0, v: v0 },
        top_right: Radius { h: h1, v: v1 },
        bottom_right: Radius { h: h2, v: v2 },
        bottom_left: Radius { h: h3, v: v3 },
    })
}

// ----- filters ------------------------------------------------------------------

/// One function of the `filter` property
/// ([Filter Effects 1 §7](https://www.w3.org/TR/filter-effects-1/)).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Filter<L, C> {
    /// The colour functions. Each of red, green and blue becomes
    /// `r·row[0] + g·row[1] + b·row[2] + row[3]`, on channels in `0..=1`.
    Color([[f32; 4]; 3]),
    /// `opacity()`
    Opacity(f32),
    /// `blur()`: its standard deviation.
    Blur(L),
    /// `drop-shadow()`
    DropShadow(Shadow<L, C>),
}

/// `filter`: `none`, or a list of functions. `url()` filters are invalid
/// here, which leaves the element unfiltered.
pub(crate) fn parse_filter(v: &[ComponentValue]) -> Option<Vec<Filter<Length, ColorValue>>> {
    if let [cv] = v
        && ident(cv).as_deref() == Some("none")
    {
        return Some(Vec::new());
    }
    let functions = v.iter().filter(|cv| !cv.is_whitespace());
    functions.map(parse_filter_function).collect()
}

fn parse_filter_function(cv: &ComponentValue) -> Option<Filter<Length, ColorValue>> {
    let ComponentValue::Function { name, args } = cv else {
        return None;
    };
    let args: Vec<ComponentValue> = args
        .iter()
        .filter(|a| !a.is_whitespace())
        .cloned()
        .collect();
    let name = name.to_ascii_lowercase();
    match (name.as_str(), args.as_slice()) {
        ("blur", []) => return Some(Filter::Opacity(1.0)),
        ("blur", [l]) => return Length::parse(l).map(Filter::Blur),
        ("drop-shadow", args) => {
            return match parse_box_shadow(args)?.as_slice() {
                [shadow] if !shadow.inset => Some(Filter::DropShadow(*shadow)),
                _ => None,
            };
        }
        ("hue-rotate", args) => {
            let degrees = match args {
                [] => 0.0,
                [a] => parse_angle(a)?,
                _ => return None,
            };
            let (sin, cos) = degrees.to_radians().sin_cos();
            let row = |base: [f32; 3], c: [f32; 3], s: [f32; 3]| {
                let at = |i: usize| base[i] + cos * c[i] + sin * s[i];
                [at(0), at(1), at(2), 0.0]
            };
            let luma = [0.213, 0.715, 0.072];
            return Some(Filter::Color([
                row(luma, [0.787, -0.715, -0.072], [-0.213, -0.715, 0.928]),
                row(luma, [-0.213, 0.285, -0.072], [0.143, 0.140, -0.283]),
                row(luma, [-0.213, -0.715, 0.928], [-0.787, 0.715, 0.072]),
            ]));
        }
        _ => {}
    }
    let amount = match args.as_slice() {
        [] => 1.0,
        [ComponentValue::Token(luma_css::Token::Number { value, .. })] => *value,
        [ComponentValue::Token(luma_css::Token::Percentage(p))] => p / 100.0,
        _ => return None,
    };
    if amount.is_nan() || amount < 0.0 {
        return None;
    }
    let part = amount.min(1.0);
    let scale = |by: f32, add: f32| {
        Filter::Color([
            [by, 0.0, 0.0, add],
            [0.0, by, 0.0, add],
            [0.0, 0.0, by, add],
        ])
    };
    // From the identity (`amount` 0) to `full` (1), or beyond.
    let towards = |full: [[f32; 3]; 3], amount: f32| {
        let mut rows = [[0.0; 4]; 3];
        for (i, row) in full.iter().enumerate() {
            for (j, to) in row.iter().enumerate() {
                let from = if i == j { 1.0 } else { 0.0 };
                rows[i][j] = from + (to - from) * amount;
            }
        }
        Filter::Color(rows)
    };
    let grey = [[0.213, 0.715, 0.072]; 3];
    Some(match name.as_str() {
        "brightness" => scale(amount, 0.0),
        "contrast" => scale(amount, 0.5 - 0.5 * amount),
        "invert" => scale(1.0 - 2.0 * part, part),
        "opacity" => Filter::Opacity(part),
        "grayscale" => towards(grey, part),
        "saturate" => towards(grey, 1.0 - amount),
        "sepia" => towards(
            [
                [0.393, 0.769, 0.189],
                [0.349, 0.686, 0.168],
                [0.272, 0.534, 0.131],
            ],
            part,
        ),
        _ => return None,
    })
}

// ----- shadows ------------------------------------------------------------------

/// One `box-shadow`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow<L, C> {
    /// `inset`
    pub inset: bool,
    /// Horizontal offset.
    pub x: L,
    /// Vertical offset.
    pub y: L,
    /// Blur radius (non-negative).
    pub blur: L,
    /// Spread distance.
    pub spread: L,
    /// The colour.
    pub color: C,
}

/// `box-shadow`: `none` or a comma-separated list of
/// `inset? && <length>{2,4} && <color>?`.
pub(crate) fn parse_box_shadow(v: &[ComponentValue]) -> Option<Vec<Shadow<Length, ColorValue>>> {
    if let [cv] = v
        && ident(cv).as_deref() == Some("none")
    {
        return Some(Vec::new());
    }
    layers(v)
        .into_iter()
        .map(|layer| {
            let mut inset = false;
            let mut color = None;
            let mut lengths = Vec::new();
            for cv in layer {
                if ident(cv).as_deref() == Some("inset") && !inset {
                    inset = true;
                } else if let Some(l) = Length::parse(cv) {
                    if lengths.len() == 4 {
                        return None;
                    }
                    lengths.push(l);
                } else if color.is_none()
                    && let Some(c) = Color::parse(cv)
                {
                    color = Some(c);
                } else {
                    return None;
                }
            }
            if lengths.len() < 2 || lengths.get(2).is_some_and(|b| b.value < 0.0) {
                return None;
            }
            let zero = Length::px(0.0);
            Some(Shadow {
                inset,
                x: lengths[0],
                y: lengths[1],
                blur: lengths.get(2).copied().unwrap_or(zero),
                spread: lengths.get(3).copied().unwrap_or(zero),
                color: color.unwrap_or(ColorValue::CurrentColor),
            })
        })
        .collect()
}

// ----- backgrounds ----------------------------------------------------------------

/// A gradient colour stop.
#[derive(Debug, Clone, PartialEq)]
pub struct ColorStop<L, C> {
    /// The colour.
    pub color: C,
    /// Its position along the gradient line, if given.
    pub position: Option<L>,
}

/// Where a linear gradient points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GradientDirection {
    /// An angle in degrees, clockwise from "to top".
    Angle(f32),
    /// `to <side-or-corner>`: horizontal (-1 left, 1 right, 0 neither)
    /// and vertical (-1 top, 1 bottom, 0 neither).
    ToCorner(i8, i8),
}

/// How far a radial gradient's ending shape reaches.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RadialExtent<L> {
    /// `closest-side`
    ClosestSide,
    /// `farthest-side`
    FarthestSide,
    /// `closest-corner`
    ClosestCorner,
    /// `farthest-corner` (the default)
    FarthestCorner,
    /// Explicit radii (one for a circle).
    Radii(L, L),
}

/// A background image layer.
#[derive(Debug, Clone, PartialEq)]
pub enum BackgroundImage<L, C> {
    /// `none`
    None,
    /// `url()`, as written.
    Url(String),
    /// `linear-gradient()` and `repeating-linear-gradient()`.
    Linear {
        /// The direction.
        direction: GradientDirection,
        /// The colour stops.
        stops: Vec<ColorStop<L, C>>,
        /// `repeating-`
        repeating: bool,
    },
    /// `radial-gradient()` and `repeating-radial-gradient()`.
    Radial {
        /// `circle` (else ellipse).
        circle: bool,
        /// The ending shape's size.
        extent: RadialExtent<L>,
        /// The centre, from the top-left.
        center: (L, L),
        /// The colour stops.
        stops: Vec<ColorStop<L, C>>,
        /// `repeating-`
        repeating: bool,
    },
}

/// `background-repeat` on one axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repeat {
    /// `repeat` (also `space` and `round`, approximated)
    Repeat,
    /// `no-repeat`
    NoRepeat,
}

/// `background-size`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BackgroundSize<L> {
    /// Width and height, `None` for `auto`.
    Explicit(Option<L>, Option<L>),
    /// `cover`
    Cover,
    /// `contain`
    Contain,
}

/// `background-clip` (and the painting area of `background-color`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundClip {
    /// `border-box`
    BorderBox,
    /// `padding-box`
    PaddingBox,
    /// `content-box`
    ContentBox,
    /// `text`: the background shows only through the element's text
    /// (CSS Backgrounds 4 §2.1).
    Text,
}

pub(crate) fn parse_angle(cv: &ComponentValue) -> Option<f32> {
    match cv {
        ComponentValue::Token(Token::Dimension { value, unit, .. }) => {
            Some(match unit.to_ascii_lowercase().as_str() {
                "deg" => *value,
                "grad" => value * 0.9,
                "rad" => value.to_degrees(),
                "turn" => value * 360.0,
                _ => return None,
            })
        }
        ComponentValue::Token(Token::Number { value, .. }) if *value == 0.0 => Some(0.0),
        _ => None,
    }
}

fn parse_stops(
    groups: &[Vec<&ComponentValue>],
) -> Option<Vec<ColorStop<LengthPercentage, ColorValue>>> {
    let mut stops = Vec::new();
    for g in groups {
        match g.as_slice() {
            // A lone position is a colour hint: skipped (linear
            // interpolation instead).
            [p] if LengthPercentage::parse(p).is_some() => {}
            [c] => stops.push(ColorStop {
                color: Color::parse(c)?,
                position: None,
            }),
            [c, p] => stops.push(ColorStop {
                color: Color::parse(c)?,
                position: Some(LengthPercentage::parse(p)?),
            }),
            // `red 10% 20%`: two stops of the same colour.
            [c, p, q] => {
                let color = Color::parse(c)?;
                stops.push(ColorStop {
                    color,
                    position: Some(LengthPercentage::parse(p)?),
                });
                stops.push(ColorStop {
                    color,
                    position: Some(LengthPercentage::parse(q)?),
                });
            }
            _ => return None,
        }
    }
    (stops.len() >= 2).then_some(stops)
}

/// A `<position>` of one or two values: offsets from the top-left.
pub(crate) fn parse_position(
    v: &[&ComponentValue],
) -> Option<(LengthPercentage, LengthPercentage)> {
    let pct = LengthPercentage::Percentage;
    let kw = |cv: &ComponentValue| -> Option<(Option<f32>, Option<f32>)> {
        Some(match ident(cv)?.as_str() {
            "left" => (Some(0.0), None),
            "right" => (Some(100.0), None),
            "top" => (None, Some(0.0)),
            "bottom" => (None, Some(100.0)),
            "center" => (None, None),
            _ => return None,
        })
    };
    match v {
        [a] => match kw(a) {
            Some((x, y)) => Some((pct(x.unwrap_or(50.0)), pct(y.unwrap_or(50.0)))),
            None => Some((LengthPercentage::parse(a)?, pct(50.0))),
        },
        [a, b] => {
            let axis = |cv: &ComponentValue, horizontal: bool| -> Option<LengthPercentage> {
                match kw(cv) {
                    Some((x, y)) => {
                        match (if horizontal { x } else { y }, x.is_none() && y.is_none()) {
                            (Some(p), _) => Some(pct(p)),
                            (None, true) => Some(pct(50.0)),
                            (None, false) => None,
                        }
                    }
                    None => LengthPercentage::parse(cv),
                }
            };
            axis(a, true)
                .zip(axis(b, false))
                .or_else(|| axis(b, true).zip(axis(a, false)))
        }
        _ => None,
    }
}

/// One `<bg-image>`.
pub(crate) fn parse_image(
    cv: &ComponentValue,
) -> Option<BackgroundImage<LengthPercentage, ColorValue>> {
    if ident(cv).as_deref() == Some("none") {
        return Some(BackgroundImage::None);
    }
    if let ComponentValue::Token(Token::Url(u)) = cv {
        return Some(BackgroundImage::Url(u.clone()));
    }
    let ComponentValue::Function { name, args } = cv else {
        return None;
    };
    let groups: Vec<Vec<&ComponentValue>> = args
        .split(comma)
        .map(|g| g.iter().filter(|a| !a.is_whitespace()).collect())
        .collect();
    let name = name.to_ascii_lowercase();
    let (repeating, kind) = match name.strip_prefix("repeating-") {
        Some(rest) => (true, rest.to_owned()),
        None => (false, name.clone()),
    };
    match kind.as_str() {
        "url" => match groups.as_slice() {
            [g] => match g.as_slice() {
                [ComponentValue::Token(Token::Str(s))] => Some(BackgroundImage::Url(s.clone())),
                _ => None,
            },
            _ => None,
        },
        "linear-gradient" | "-webkit-linear-gradient" => {
            let first = groups.first()?;
            let direction = if let [a] = first.as_slice()
                && let Some(deg) = parse_angle(a)
            {
                Some(GradientDirection::Angle(deg))
            } else if ident(first.first()?).as_deref() == Some("to") {
                let (mut h, mut v) = (0i8, 0i8);
                for cv in &first[1..] {
                    match ident(cv)?.as_str() {
                        "left" if h == 0 => h = -1,
                        "right" if h == 0 => h = 1,
                        "top" if v == 0 => v = -1,
                        "bottom" if v == 0 => v = 1,
                        _ => return None,
                    }
                }
                if h == 0 && v == 0 {
                    return None;
                }
                Some(GradientDirection::ToCorner(h, v))
            } else {
                None
            };
            let stops = match direction {
                Some(_) => parse_stops(&groups[1..])?,
                None => parse_stops(&groups)?,
            };
            Some(BackgroundImage::Linear {
                direction: direction.unwrap_or(GradientDirection::ToCorner(0, 1)),
                stops,
                repeating,
            })
        }
        "radial-gradient" | "-webkit-radial-gradient" => {
            let first = groups.first()?;
            let is_stop = first.first().is_some_and(|cv| Color::parse(cv).is_some());
            let (mut circle, mut extent, mut center) = (
                false,
                RadialExtent::FarthestCorner,
                (
                    LengthPercentage::Percentage(50.0),
                    LengthPercentage::Percentage(50.0),
                ),
            );
            let mut sizes: Vec<LengthPercentage> = Vec::new();
            if !is_stop {
                let at = first
                    .iter()
                    .position(|cv| ident(cv).as_deref() == Some("at"));
                let (shape, pos) = match at {
                    Some(i) => (&first[..i], Some(&first[i + 1..])),
                    None => (&first[..], None),
                };
                for cv in shape {
                    match ident(cv).as_deref() {
                        Some("circle") => circle = true,
                        Some("ellipse") => {}
                        Some("closest-side") => extent = RadialExtent::ClosestSide,
                        Some("farthest-side") => extent = RadialExtent::FarthestSide,
                        Some("closest-corner") => extent = RadialExtent::ClosestCorner,
                        Some("farthest-corner") => extent = RadialExtent::FarthestCorner,
                        _ => sizes.push(LengthPercentage::parse(cv).filter(|l| !l.is_negative())?),
                    }
                }
                match sizes.as_slice() {
                    [] => {}
                    [r] => {
                        circle = true;
                        extent = RadialExtent::Radii(r.clone(), r.clone());
                    }
                    [a, b] => extent = RadialExtent::Radii(a.clone(), b.clone()),
                    _ => return None,
                }
                if let Some(pos) = pos {
                    center = parse_position(pos)?;
                }
            }
            let stops = parse_stops(if is_stop { &groups } else { &groups[1..] })?;
            Some(BackgroundImage::Radial {
                circle,
                extent,
                center,
                stops,
                repeating,
            })
        }
        _ => None,
    }
}

/// One layer's worth of `background-repeat`.
pub(crate) fn parse_repeat(v: &[&ComponentValue]) -> Option<(Repeat, Repeat)> {
    let one = |cv: &ComponentValue| -> Option<Repeat> {
        match ident(cv)?.as_str() {
            "repeat" | "space" | "round" => Some(Repeat::Repeat),
            "no-repeat" => Some(Repeat::NoRepeat),
            _ => None,
        }
    };
    match v {
        [a] => match ident(a)?.as_str() {
            "repeat-x" => Some((Repeat::Repeat, Repeat::NoRepeat)),
            "repeat-y" => Some((Repeat::NoRepeat, Repeat::Repeat)),
            _ => {
                let r = one(a)?;
                Some((r, r))
            }
        },
        [a, b] => Some((one(a)?, one(b)?)),
        _ => None,
    }
}

/// One layer's worth of `background-size`.
pub(crate) fn parse_size(v: &[&ComponentValue]) -> Option<BackgroundSize<LengthPercentage>> {
    let one = |cv: &ComponentValue| -> Option<Option<LengthPercentage>> {
        if ident(cv).as_deref() == Some("auto") {
            return Some(None);
        }
        LengthPercentage::parse(cv)
            .filter(|l| !l.is_negative())
            .map(Some)
    };
    match v {
        [a] => match ident(a).as_deref() {
            Some("cover") => Some(BackgroundSize::Cover),
            Some("contain") => Some(BackgroundSize::Contain),
            _ => Some(BackgroundSize::Explicit(one(a)?, None)),
        },
        [a, b] => Some(BackgroundSize::Explicit(one(a)?, one(b)?)),
        _ => None,
    }
}

pub(crate) fn parse_clip(cv: &ComponentValue) -> Option<BackgroundClip> {
    Some(match ident(cv)?.as_str() {
        "border-box" => BackgroundClip::BorderBox,
        "padding-box" => BackgroundClip::PaddingBox,
        "content-box" => BackgroundClip::ContentBox,
        "text" => BackgroundClip::Text,
        _ => return None,
    })
}

/// A layer of the `background` shorthand.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ShorthandLayer {
    pub(crate) image: BackgroundImage<LengthPercentage, ColorValue>,
    pub(crate) position: (LengthPercentage, LengthPercentage),
    pub(crate) size: BackgroundSize<LengthPercentage>,
    pub(crate) repeat: (Repeat, Repeat),
    pub(crate) clip: BackgroundClip,
}

/// The `background` shorthand: layers, with a colour only in the last.
pub(crate) fn parse_background(
    v: &[ComponentValue],
) -> Option<(Vec<ShorthandLayer>, Option<ColorValue>)> {
    let all = layers(v);
    let n = all.len();
    let mut out = Vec::with_capacity(n);
    let mut color = None;
    for (i, layer) in all.into_iter().enumerate() {
        let items: Vec<&ComponentValue> = layer.iter().filter(|cv| !cv.is_whitespace()).collect();
        let mut image = None;
        let mut position = None;
        let mut size = None;
        let mut repeat = None;
        let mut boxes: Vec<BackgroundClip> = Vec::new();
        let mut k = 0;
        while k < items.len() {
            let cv = items[k];
            let id = ident(cv);
            if image.is_none()
                && let Some(img) = parse_image(cv)
            {
                image = Some(img);
                k += 1;
            } else if i + 1 == n
                && color.is_none()
                && let Some(c) = Color::parse(cv)
            {
                color = Some(c);
                k += 1;
            } else if repeat.is_none()
                && matches!(
                    id.as_deref(),
                    Some("repeat" | "repeat-x" | "repeat-y" | "no-repeat" | "space" | "round")
                )
            {
                let two = items.get(k + 1).is_some_and(|b| {
                    matches!(
                        ident(b).as_deref(),
                        Some("repeat" | "no-repeat" | "space" | "round")
                    )
                }) && !matches!(id.as_deref(), Some("repeat-x" | "repeat-y"));
                let len = if two { 2 } else { 1 };
                repeat = Some(parse_repeat(&items[k..k + len])?);
                k += len;
            } else if let Some(b) = parse_clip(cv) {
                boxes.push(b);
                k += 1;
            } else if matches!(id.as_deref(), Some("scroll" | "fixed" | "local")) {
                k += 1;
            } else if position.is_none() {
                // A position: one or two values, then maybe `/ size`.
                let mut end = k;
                while end < items.len() && end - k < 2 && !slash(items[end]) {
                    let is_pos = LengthPercentage::parse(items[end]).is_some()
                        || matches!(
                            ident(items[end]).as_deref(),
                            Some("left" | "right" | "top" | "bottom" | "center")
                        );
                    if !is_pos {
                        break;
                    }
                    end += 1;
                }
                if end == k {
                    return None;
                }
                position = Some(parse_position(&items[k..end])?);
                k = end;
                if items.get(k).is_some_and(|cv| slash(cv)) {
                    let mut send = k + 1;
                    while send < items.len() && send - (k + 1) < 2 {
                        let is_size = LengthPercentage::parse(items[send]).is_some()
                            || matches!(
                                ident(items[send]).as_deref(),
                                Some("auto" | "cover" | "contain")
                            );
                        if !is_size {
                            break;
                        }
                        send += 1;
                    }
                    size = Some(parse_size(&items[k + 1..send])?);
                    k = send;
                }
            } else {
                return None;
            }
        }
        out.push(ShorthandLayer {
            image: image.unwrap_or(BackgroundImage::None),
            position: position.unwrap_or((
                LengthPercentage::Percentage(0.0),
                LengthPercentage::Percentage(0.0),
            )),
            size: size.unwrap_or(BackgroundSize::Explicit(None, None)),
            repeat: repeat.unwrap_or((Repeat::Repeat, Repeat::Repeat)),
            // With two boxes, the second is the clip; with one, both.
            clip: boxes.last().copied().unwrap_or(BackgroundClip::BorderBox),
        });
    }
    Some((out, color))
}

// ----- text and inline ---------------------------------------------------------------

/// `vertical-align`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VerticalAlign {
    /// `baseline`
    Baseline,
    /// `sub`
    Sub,
    /// `super`
    Super,
    /// `text-top`
    TextTop,
    /// `text-bottom`
    TextBottom,
    /// `middle`
    Middle,
    /// `top`
    Top,
    /// `bottom`
    Bottom,
    /// A raise above the baseline (percentages of the line height,
    /// already resolved).
    Length(f32),
}

/// `text-transform`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextTransform {
    /// `none`
    None,
    /// `uppercase`
    Uppercase,
    /// `lowercase`
    Lowercase,
    /// `capitalize`
    Capitalize,
}

impl TextTransform {
    /// Apply to `text`. `capitalize` uppercases the first letter of each
    /// word; `word_start` says whether `text` begins a word.
    pub fn apply(self, text: &str, word_start: bool) -> String {
        match self {
            TextTransform::None => text.to_owned(),
            TextTransform::Uppercase => text.to_uppercase(),
            TextTransform::Lowercase => text.to_lowercase(),
            TextTransform::Capitalize => {
                let mut out = String::with_capacity(text.len());
                let mut at_start = word_start;
                for c in text.chars() {
                    if at_start && c.is_alphanumeric() {
                        out.extend(c.to_uppercase());
                        at_start = false;
                    } else {
                        out.push(c);
                        if c.is_whitespace() {
                            at_start = true;
                        } else if c.is_alphanumeric() {
                            at_start = false;
                        }
                    }
                }
                out
            }
        }
    }
}

/// `overflow-wrap` and `word-break` combined: where else lines may break.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WordBreak {
    /// Only at the usual opportunities.
    Normal,
    /// `overflow-wrap: anywhere | break-word`: inside a word, but only if
    /// it can't otherwise fit on a line.
    OverflowAnywhere,
    /// `word-break: break-all`: between any two letters.
    BreakAll,
}

/// `outline-style` (`auto` paints like `solid`).
pub fn parse_outline_style(cv: &ComponentValue) -> Option<crate::computed::BorderStyle> {
    use crate::computed::BorderStyle;
    Some(match ident(cv)?.as_str() {
        "none" => BorderStyle::None,
        "auto" | "solid" => BorderStyle::Solid,
        "dashed" => BorderStyle::Dashed,
        "dotted" => BorderStyle::Dotted,
        "double" => BorderStyle::Double,
        "groove" => BorderStyle::Groove,
        "ridge" => BorderStyle::Ridge,
        "inset" => BorderStyle::Inset,
        "outset" => BorderStyle::Outset,
        _ => return None,
    })
}

/// `cursor`, as far as a window can show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cursor {
    /// `auto`: an arrow, or a text cursor over text.
    Auto,
    /// `default`
    Default,
    /// `pointer`
    Pointer,
    /// `text`
    Text,
    /// `move`
    Move,
    /// `not-allowed`
    NotAllowed,
    /// `wait`, `progress`
    Wait,
    /// `help`
    Help,
    /// `crosshair`
    Crosshair,
    /// `grab`
    Grab,
    /// `none`
    None,
}

pub(crate) fn parse_cursor(v: &[ComponentValue]) -> Option<Cursor> {
    // `url(...) x y, ..., <keyword>`: only the final keyword matters.
    let last = layers(v).into_iter().last()?;
    let [cv] = last else {
        return None;
    };
    Some(match ident(cv)?.as_str() {
        "auto" => Cursor::Auto,
        "default" | "context-menu" | "cell" | "alias" | "copy" | "vertical-text" => Cursor::Default,
        "pointer" => Cursor::Pointer,
        "text" => Cursor::Text,
        "move" | "all-scroll" => Cursor::Move,
        "not-allowed" | "no-drop" => Cursor::NotAllowed,
        "wait" | "progress" => Cursor::Wait,
        "help" => Cursor::Help,
        "crosshair" => Cursor::Crosshair,
        "grab" | "grabbing" => Cursor::Grab,
        "none" => Cursor::None,
        s if s.ends_with("-resize") || s == "zoom-in" || s == "zoom-out" => Cursor::Default,
        _ => return None,
    })
}

/// `list-style-type`: a counter style or `none` (strings are taken as
/// `disc`).
pub(crate) fn parse_list_style_type(cv: &ComponentValue) -> Option<CounterStyle> {
    match cv {
        ComponentValue::Token(Token::Str(_)) => Some(CounterStyle::Disc),
        _ => CounterStyle::from_name(&ident(cv)?),
    }
}

/// Resolve a stop list's colours.
pub(crate) fn resolve_stops<A, B>(
    stops: &[ColorStop<A, ColorValue>],
    current: Color,
    mut f: impl FnMut(&A) -> B,
) -> Vec<ColorStop<B, Color>> {
    stops
        .iter()
        .map(|s| ColorStop {
            color: match s.color {
                ColorValue::Color(c) => c,
                ColorValue::CurrentColor => current,
            },
            position: s.position.as_ref().map(&mut f),
        })
        .collect()
}

/// Resolve an image's lengths and colours.
pub(crate) fn resolve_image(
    img: &BackgroundImage<LengthPercentage, ColorValue>,
    current: Color,
    mut f: impl FnMut(&LengthPercentage) -> LengthPct,
) -> BackgroundImage<LengthPct, Color> {
    match img {
        BackgroundImage::None => BackgroundImage::None,
        BackgroundImage::Url(u) => BackgroundImage::Url(u.clone()),
        BackgroundImage::Linear {
            direction,
            stops,
            repeating,
        } => BackgroundImage::Linear {
            direction: *direction,
            stops: resolve_stops(stops, current, &mut f),
            repeating: *repeating,
        },
        BackgroundImage::Radial {
            circle,
            extent,
            center,
            stops,
            repeating,
        } => BackgroundImage::Radial {
            circle: *circle,
            extent: match extent {
                RadialExtent::Radii(a, b) => RadialExtent::Radii(f(a), f(b)),
                RadialExtent::ClosestSide => RadialExtent::ClosestSide,
                RadialExtent::FarthestSide => RadialExtent::FarthestSide,
                RadialExtent::ClosestCorner => RadialExtent::ClosestCorner,
                RadialExtent::FarthestCorner => RadialExtent::FarthestCorner,
            },
            center: (f(&center.0), f(&center.1)),
            stops: resolve_stops(stops, current, &mut f),
            repeating: *repeating,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(src: &str) -> Vec<ComponentValue> {
        luma_css::parse_declaration_list(&format!("x: {src}"))
            .into_iter()
            .next()
            .map(|d| d.value)
            .unwrap_or_default()
    }

    #[test]
    fn border_radius_forms() {
        let r = parse_border_radius(&values("1px 2px 3px 4px / 5px 6px")).unwrap();
        assert_eq!(r.top_left.h, LengthPercentage::Length(Length::px(1.0)));
        assert_eq!(r.bottom_right.v, LengthPercentage::Length(Length::px(5.0)));
        assert_eq!(r.bottom_left.v, LengthPercentage::Length(Length::px(6.0)));
        assert!(parse_border_radius(&values("50%")).is_some());
        assert!(parse_border_radius(&values("-1px")).is_none());
        assert!(parse_border_radius(&values("1px / 2px / 3px")).is_none());
    }

    #[test]
    fn shadows() {
        let s = parse_box_shadow(&values("0 1px 2px rgba(0,0,0,.2), inset 0 0 0 1px red")).unwrap();
        assert_eq!(s.len(), 2);
        assert!(!s[0].inset && s[1].inset);
        assert_eq!(s[1].spread, Length::px(1.0));
        assert_eq!(parse_box_shadow(&values("none")), Some(vec![]));
        assert!(parse_box_shadow(&values("1px")).is_none());
        assert!(
            parse_box_shadow(&values("1px 1px -2px")).is_none(),
            "negative blur"
        );
    }

    #[test]
    fn gradients() {
        let img = |src: &str| parse_image(&values(src)[0]);
        assert!(matches!(
            img("linear-gradient(to right, red, blue 50%, green)"),
            Some(BackgroundImage::Linear { direction: GradientDirection::ToCorner(1, 0), ref stops, .. }) if stops.len() == 3
        ));
        assert!(matches!(
            img("linear-gradient(45deg, red 0 50%, blue)"),
            Some(BackgroundImage::Linear { direction: GradientDirection::Angle(a), ref stops, .. }) if a == 45.0 && stops.len() == 3
        ));
        assert!(matches!(
            img("radial-gradient(circle at top left, red, blue)"),
            Some(BackgroundImage::Radial { circle: true, .. })
        ));
        assert!(matches!(
            img("repeating-linear-gradient(red, blue 10px)"),
            Some(BackgroundImage::Linear {
                repeating: true,
                ..
            })
        ));
        assert_eq!(
            img("url(a.png)"),
            Some(BackgroundImage::Url("a.png".into()))
        );
        assert_eq!(img("linear-gradient(red)"), None, "one stop");
        assert_eq!(img("linear-gradient(to middle, red, blue)"), None);
    }

    #[test]
    fn background_shorthand() {
        let (layers, color) = parse_background(&values(
            "url(x.png) no-repeat center / cover, linear-gradient(red, blue) #fff",
        ))
        .unwrap();
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[0].repeat, (Repeat::NoRepeat, Repeat::NoRepeat));
        assert_eq!(layers[0].size, BackgroundSize::Cover);
        assert!(color.is_some());
        assert!(
            parse_background(&values("red, url(x.png)")).is_none(),
            "colour only last"
        );
        let (layers, color) = parse_background(&values("#fff")).unwrap();
        assert_eq!(
            (layers[0].image.clone(), color.is_some()),
            (BackgroundImage::None, true)
        );
    }

    #[test]
    fn transforms() {
        assert_eq!(
            TextTransform::Capitalize.apply("hello big world", true),
            "Hello Big World"
        );
        assert_eq!(
            TextTransform::Capitalize.apply("lo there", false),
            "lo There"
        );
        assert_eq!(TextTransform::Uppercase.apply("straße", true), "STRASSE");
    }
}
