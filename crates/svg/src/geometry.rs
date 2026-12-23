//! Transforms, lengths, `viewBox`, and `preserveAspectRatio`.
//!
//! - [Transform lists][transform] (`matrix`, `translate`, `scale`,
//!   `rotate`, `skewX`, `skewY`).
//! - [Lengths][lengths]: absolute units at 96 px per inch, `em` at the
//!   default 16 px, and percentages of the nearest viewport.
//! - [`viewBox` and `preserveAspectRatio`][viewbox] to a viewport
//!   transform.
//!
//! [transform]: https://www.w3.org/TR/css-transforms-1/#svg-syntax
//! [lengths]: https://www.w3.org/TR/SVG2/coords.html#Units
//! [viewbox]: https://www.w3.org/TR/SVG2/coords.html#ViewBoxAttribute

use tiny_skia::Transform;

use crate::number::{Scanner, number_list};

/// Parse a `transform` list. An invalid list is the identity, as the spec
/// requires for an unparseable attribute.
pub fn parse_transform(s: &str) -> Transform {
    parse_transform_list(s).unwrap_or_default()
}

fn parse_transform_list(s: &str) -> Option<Transform> {
    let mut sc = Scanner::new(s);
    let mut t = Transform::identity();
    sc.skip_wsp();
    while !sc.at_end() {
        let rest = sc.rest();
        let name_len = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
        let name = &rest[..name_len];
        sc.pos += name_len;
        sc.skip_wsp();
        if !sc.eat(b'(') {
            return None;
        }
        let mut args = Vec::new();
        sc.skip_wsp();
        while !sc.eat(b')') {
            args.push(sc.number()?);
            sc.skip_comma_wsp();
            if args.len() > 6 {
                return None;
            }
        }
        let next = match (name, args.as_slice()) {
            ("matrix", &[a, b, c, d, e, f]) => Transform::from_row(a, b, c, d, e, f),
            ("translate", &[x]) => Transform::from_translate(x, 0.0),
            ("translate", &[x, y]) => Transform::from_translate(x, y),
            ("scale", &[s]) => Transform::from_scale(s, s),
            ("scale", &[x, y]) => Transform::from_scale(x, y),
            ("rotate", &[a]) => Transform::from_rotate(a),
            ("rotate", &[a, cx, cy]) => Transform::from_translate(cx, cy)
                .pre_concat(Transform::from_rotate(a))
                .pre_concat(Transform::from_translate(-cx, -cy)),
            ("skewX", &[a]) => Transform::from_row(1.0, 0.0, a.to_radians().tan(), 1.0, 0.0, 0.0),
            ("skewY", &[a]) => Transform::from_row(1.0, a.to_radians().tan(), 0.0, 1.0, 0.0, 0.0),
            _ => return None,
        };
        // Each transform in the list applies inside the previous ones.
        t = t.pre_concat(next);
        sc.skip_comma_wsp();
    }
    t.is_finite().then_some(t)
}

/// A length with its unit; percentages are kept unresolved.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Length {
    /// Absolute, in user units (px).
    Px(f32),
    /// A percentage of a viewport dimension.
    Percent(f32),
}

/// Which viewport dimension a percentage refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    /// Horizontal lengths (`x`, `width`, `cx`, …).
    X,
    /// Vertical lengths (`y`, `height`, `cy`, …).
    Y,
    /// Lengths that are neither (`r`, `stroke-width`): the normalised
    /// diagonal, `sqrt((w² + h²) / 2)`.
    Other,
}

impl Length {
    /// Resolve against a viewport `size` (width, height).
    pub fn resolve(self, size: (f32, f32), axis: Axis) -> f32 {
        match self {
            Length::Px(v) => v,
            Length::Percent(p) => {
                let basis = match axis {
                    Axis::X => size.0,
                    Axis::Y => size.1,
                    Axis::Other => ((size.0 * size.0 + size.1 * size.1) / 2.0).sqrt(),
                };
                p / 100.0 * basis
            }
        }
    }
}

/// Parse a length: a number with an optional unit (`px`, `pt`, `pc`,
/// `mm`, `cm`, `in`, `em`, `ex`, `%`), surrounding whitespace allowed.
pub fn parse_length(s: &str) -> Option<Length> {
    let s = s.trim_matches(|c: char| c.is_ascii_whitespace());
    let mut sc = Scanner::new(s);
    let v = sc.number()?;
    let unit = sc.rest();
    let px = match unit.to_ascii_lowercase().as_str() {
        "" | "px" => v,
        "%" => return Some(Length::Percent(v)),
        "pt" => v * 4.0 / 3.0,
        "pc" => v * 16.0,
        "mm" => v * 96.0 / 25.4,
        "cm" => v * 96.0 / 2.54,
        "in" => v * 96.0,
        "em" => v * 16.0,
        "ex" => v * 8.0,
        _ => return None,
    };
    px.is_finite().then_some(Length::Px(px))
}

/// A `viewBox`: the user-space rectangle mapped onto the viewport.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewBox {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width; always positive.
    pub width: f32,
    /// Height; always positive.
    pub height: f32,
}

/// Parse a `viewBox`. Zero or negative sizes disable it, as the spec says.
pub fn parse_view_box(s: &str) -> Option<ViewBox> {
    match number_list(s)?.as_slice() {
        &[x, y, width, height] if width > 0.0 && height > 0.0 => Some(ViewBox {
            x,
            y,
            width,
            height,
        }),
        _ => None,
    }
}

/// Alignment along one axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    /// `xMin` / `yMin`.
    Min,
    /// `xMid` / `yMid`.
    Mid,
    /// `xMax` / `yMax`.
    Max,
}

/// `preserveAspectRatio`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AspectRatio {
    /// `(x, y)` alignment, or `None` for `none` (stretch non-uniformly).
    pub align: Option<(Align, Align)>,
    /// `slice` (cover) rather than `meet` (contain).
    pub slice: bool,
}

impl Default for AspectRatio {
    /// `xMidYMid meet`.
    fn default() -> Self {
        AspectRatio {
            align: Some((Align::Mid, Align::Mid)),
            slice: false,
        }
    }
}

/// Parse `preserveAspectRatio`; invalid values give the default.
pub fn parse_aspect_ratio(s: &str) -> AspectRatio {
    let mut words = s.split_ascii_whitespace().peekable();
    if words.peek() == Some(&"defer") {
        words.next();
    }
    let align = match words.next() {
        Some("none") => None,
        Some(a) if a.len() == 8 => {
            let axis = |part: &str| match part {
                "Min" => Some(Align::Min),
                "Mid" => Some(Align::Mid),
                "Max" => Some(Align::Max),
                _ => None,
            };
            let (x, y) = a.split_at(4);
            match (
                x.strip_prefix('x').and_then(axis),
                y.strip_prefix('Y').and_then(axis),
            ) {
                (Some(x), Some(y)) => Some((x, y)),
                _ => return AspectRatio::default(),
            }
        }
        _ => return AspectRatio::default(),
    };
    let slice = match words.next() {
        None | Some("meet") => false,
        Some("slice") => true,
        Some(_) => return AspectRatio::default(),
    };
    AspectRatio { align, slice }
}

/// The transform mapping `vb` onto the viewport rectangle
/// `(x, y, width, height)`.
pub fn view_box_transform(
    vb: ViewBox,
    ar: AspectRatio,
    viewport: (f32, f32, f32, f32),
) -> Transform {
    let (x, y, w, h) = viewport;
    let mut sx = w / vb.width;
    let mut sy = h / vb.height;
    let (mut tx, mut ty) = (x, y);
    if let Some((ax, ay)) = ar.align {
        let s = if ar.slice { sx.max(sy) } else { sx.min(sy) };
        sx = s;
        sy = s;
        let offset = |align: Align, free: f32| match align {
            Align::Min => 0.0,
            Align::Mid => free / 2.0,
            Align::Max => free,
        };
        tx += offset(ax, w - vb.width * s);
        ty += offset(ay, h - vb.height * s);
    }
    Transform::from_row(sx, 0.0, 0.0, sy, tx - vb.x * sx, ty - vb.y * sy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(t: Transform, x: f32, y: f32) -> (f32, f32) {
        let mut p = [tiny_skia::Point::from_xy(x, y)];
        t.map_points(&mut p);
        (
            (p[0].x * 100.0).round() / 100.0,
            (p[0].y * 100.0).round() / 100.0,
        )
    }

    #[test]
    fn transform_functions() {
        assert_eq!(
            apply(parse_transform("translate(10)"), 1.0, 1.0),
            (11.0, 1.0)
        );
        assert_eq!(
            apply(parse_transform("translate(10,20)"), 1.0, 1.0),
            (11.0, 21.0)
        );
        assert_eq!(apply(parse_transform("scale(2)"), 1.0, 3.0), (2.0, 6.0));
        assert_eq!(apply(parse_transform("scale(2 3)"), 1.0, 1.0), (2.0, 3.0));
        assert_eq!(apply(parse_transform("rotate(90)"), 1.0, 0.0), (0.0, 1.0));
        assert_eq!(
            apply(parse_transform("rotate(180 5 5)"), 0.0, 0.0),
            (10.0, 10.0)
        );
        assert_eq!(apply(parse_transform("skewX(45)"), 0.0, 1.0), (1.0, 1.0));
        assert_eq!(apply(parse_transform("skewY(45)"), 1.0, 0.0), (1.0, 1.0));
        assert_eq!(
            apply(parse_transform("matrix(1 0 0 1 5 6)"), 0.0, 0.0),
            (5.0, 6.0)
        );
    }

    #[test]
    fn transform_lists_apply_right_to_left() {
        // Scale first, then translate: (1,1) → (2,2) → (12,2).
        assert_eq!(
            apply(parse_transform("translate(10 0) scale(2)"), 1.0, 1.0),
            (12.0, 2.0)
        );
        assert_eq!(
            apply(parse_transform("scale(2),translate(10 0)"), 1.0, 1.0),
            (22.0, 2.0)
        );
    }

    #[test]
    fn invalid_transforms_are_identity() {
        for bad in [
            "translate(1",
            "nope(1)",
            "scale()",
            "rotate(1 2)",
            "matrix(1 2 3)",
            "translate(1)x",
        ] {
            assert_eq!(parse_transform(bad), Transform::identity(), "{bad}");
        }
        assert_eq!(parse_transform(""), Transform::identity());
    }

    #[test]
    fn lengths() {
        assert_eq!(parse_length("10"), Some(Length::Px(10.0)));
        assert_eq!(parse_length(" 10px "), Some(Length::Px(10.0)));
        assert_eq!(parse_length("1in"), Some(Length::Px(96.0)));
        assert_eq!(parse_length("3pt"), Some(Length::Px(4.0)));
        assert_eq!(parse_length("2em"), Some(Length::Px(32.0)));
        assert_eq!(parse_length("50%"), Some(Length::Percent(50.0)));
        assert_eq!(parse_length("10q"), None);
        assert_eq!(parse_length("auto"), None);
        let half = Length::Percent(50.0);
        assert_eq!(half.resolve((200.0, 100.0), Axis::X), 100.0);
        assert_eq!(half.resolve((200.0, 100.0), Axis::Y), 50.0);
        assert_eq!(
            Length::Percent(100.0).resolve((30.0, 40.0), Axis::Other),
            (1250.0f32).sqrt()
        );
    }

    #[test]
    fn view_boxes() {
        assert_eq!(
            parse_view_box("0 0 100 50"),
            Some(ViewBox {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 50.0
            })
        );
        assert_eq!(parse_view_box("0,0,100,50"), parse_view_box("0 0 100 50"));
        assert_eq!(parse_view_box("0 0 0 50"), None);
        assert_eq!(parse_view_box("0 0 100"), None);
    }

    #[test]
    fn aspect_ratio_parsing() {
        assert_eq!(parse_aspect_ratio(""), AspectRatio::default());
        assert_eq!(
            parse_aspect_ratio("xMinYMax slice"),
            AspectRatio {
                align: Some((Align::Min, Align::Max)),
                slice: true
            }
        );
        assert_eq!(parse_aspect_ratio("none").align, None);
        assert_eq!(
            parse_aspect_ratio("defer xMaxYMin").align,
            Some((Align::Max, Align::Min))
        );
        assert_eq!(parse_aspect_ratio("xmidymid"), AspectRatio::default());
    }

    #[test]
    fn view_box_mapping() {
        let vb = parse_view_box("0 0 100 50").unwrap();
        let viewport = (0.0, 0.0, 200.0, 200.0);
        // meet: scale 2, centred vertically: 100 free px, 50 above.
        let t = view_box_transform(vb, AspectRatio::default(), viewport);
        assert_eq!(apply(t, 0.0, 0.0), (0.0, 50.0));
        assert_eq!(apply(t, 100.0, 50.0), (200.0, 150.0));
        // slice: scale 4, centred horizontally: 200 overflow, 100 each side.
        let t = view_box_transform(vb, parse_aspect_ratio("xMidYMid slice"), viewport);
        assert_eq!(apply(t, 0.0, 0.0), (-100.0, 0.0));
        // Alignment to the max edge.
        let t = view_box_transform(vb, parse_aspect_ratio("xMinYMax meet"), viewport);
        assert_eq!(apply(t, 0.0, 0.0), (0.0, 100.0));
        // none: stretch.
        let t = view_box_transform(vb, parse_aspect_ratio("none"), viewport);
        assert_eq!(apply(t, 100.0, 50.0), (200.0, 200.0));
        // A viewBox origin and a viewport offset.
        let vb = parse_view_box("10 10 10 10").unwrap();
        let t = view_box_transform(vb, AspectRatio::default(), (5.0, 5.0, 20.0, 20.0));
        assert_eq!(apply(t, 10.0, 10.0), (5.0, 5.0));
        assert_eq!(apply(t, 20.0, 20.0), (25.0, 25.0));
    }
}
