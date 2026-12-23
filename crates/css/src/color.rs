//! The colour spaces of [CSS Color 4][c4] and `color-mix()` of
//! [CSS Color 5][c5], all converted to 8-bit sRGB when parsed. Colours
//! outside sRGB are clipped to it, channel by channel.
//!
//! [c4]: https://www.w3.org/TR/css-color-4/
//! [c5]: https://www.w3.org/TR/css-color-5/

use crate::parser::ComponentValue;
use crate::tokenizer::Token;
use crate::value::{Color, ColorValue, clamp_u8, parse_alpha, split_channels};

type Triple = [f32; 3];

#[derive(Clone, Copy, PartialEq)]
enum Space {
    Srgb,
    SrgbLinear,
    DisplayP3,
    Lab,
    Lch,
    Oklab,
    Oklch,
}

impl Space {
    fn from_name(name: &str) -> Option<Space> {
        Some(match name {
            "srgb" => Space::Srgb,
            "srgb-linear" => Space::SrgbLinear,
            "display-p3" => Space::DisplayP3,
            "lab" => Space::Lab,
            "lch" => Space::Lch,
            "oklab" => Space::Oklab,
            "oklch" => Space::Oklch,
            _ => return None,
        })
    }

    /// What `100%` means for each channel.
    fn full(self) -> Triple {
        match self {
            Space::Srgb | Space::SrgbLinear | Space::DisplayP3 => [1.0; 3],
            Space::Lab => [100.0, 125.0, 125.0],
            Space::Lch => [100.0, 150.0, 360.0],
            Space::Oklab => [1.0, 0.4, 0.4],
            Space::Oklch => [1.0, 0.4, 360.0],
        }
    }

    fn is_polar(self) -> bool {
        matches!(self, Space::Lch | Space::Oklch)
    }

    fn to_linear(self, c: Triple) -> Triple {
        match self {
            Space::Srgb => c.map(decode),
            Space::SrgbLinear => c,
            Space::DisplayP3 => apply(&P3_TO_SRGB, c.map(decode)),
            Space::Lab => lab_to_linear(c),
            Space::Lch => lab_to_linear(from_polar(c)),
            Space::Oklab => oklab_to_linear(c),
            Space::Oklch => oklab_to_linear(from_polar(c)),
        }
    }

    fn encode_linear(self, c: Triple) -> Triple {
        match self {
            Space::Srgb => c.map(encode),
            Space::SrgbLinear => c,
            Space::DisplayP3 => apply(&SRGB_TO_P3, c).map(encode),
            Space::Lab => linear_to_lab(c),
            Space::Lch => to_polar(linear_to_lab(c)),
            Space::Oklab => linear_to_oklab(c),
            Space::Oklch => to_polar(linear_to_oklab(c)),
        }
    }
}

type Matrix = [Triple; 3];

const P3_TO_SRGB: Matrix = [
    [1.224_940_2, -0.224_940_2, 0.0],
    [-0.042_056_9, 1.042_056_9, 0.0],
    [-0.019_637_6, -0.078_636_1, 1.098_273_6],
];
const SRGB_TO_P3: Matrix = [
    [0.822_462, 0.177_538, 0.0],
    [0.033_194, 0.966_806, 0.0],
    [0.017_083, 0.072_397, 0.910_52],
];
/// XYZ relative to D50, which `lab()` uses, to and from linear sRGB.
const D50_TO_SRGB: Matrix = [
    [3.134_136, -1.617_386, -0.490_662],
    [-0.978_795, 1.916_254, 0.033_443],
    [0.071_955, -0.228_977, 1.405_386],
];
const SRGB_TO_D50: Matrix = [
    [0.436_066, 0.385_151, 0.143_078],
    [0.222_493, 0.716_887, 0.060_62],
    [0.013_923, 0.097_081, 0.714_099],
];
const D50_WHITE: Triple = [0.964_295_7, 1.0, 0.825_104_6];

fn apply(m: &Matrix, v: Triple) -> Triple {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

fn decode(v: f32) -> f32 {
    if v.abs() <= 0.040_45 {
        v / 12.92
    } else {
        ((v.abs() + 0.055) / 1.055).powf(2.4).copysign(v)
    }
}

fn encode(v: f32) -> f32 {
    if v.abs() <= 0.003_130_8 {
        v * 12.92
    } else {
        (1.055 * v.abs().powf(1.0 / 2.4) - 0.055).copysign(v)
    }
}

fn from_polar([l, c, h]: Triple) -> Triple {
    let (sin, cos) = h.to_radians().sin_cos();
    [l, c.max(0.0) * cos, c.max(0.0) * sin]
}

fn to_polar([l, a, b]: Triple) -> Triple {
    [l, a.hypot(b), b.atan2(a).to_degrees().rem_euclid(360.0)]
}

fn lab_to_linear([l, a, b]: Triple) -> Triple {
    let y = (l + 16.0) / 116.0;
    let f = [y + a / 500.0, y, y - b / 200.0];
    let xyz = f.map(|t| {
        if t > 6.0 / 29.0 {
            t * t * t
        } else {
            (116.0 * t - 16.0) * 27.0 / 24389.0
        }
    });
    let xyz = [
        xyz[0] * D50_WHITE[0],
        xyz[1] * D50_WHITE[1],
        xyz[2] * D50_WHITE[2],
    ];
    apply(&D50_TO_SRGB, xyz)
}

fn linear_to_lab(c: Triple) -> Triple {
    let xyz = apply(&SRGB_TO_D50, c);
    let f = |i: usize| {
        let t = xyz[i] / D50_WHITE[i];
        if t > 216.0 / 24389.0 {
            t.cbrt()
        } else {
            (t * 24389.0 / 27.0 + 16.0) / 116.0
        }
    };
    [
        116.0 * f(1) - 16.0,
        500.0 * (f(0) - f(1)),
        200.0 * (f(1) - f(2)),
    ]
}

fn oklab_to_linear(c: Triple) -> Triple {
    let lms = apply(
        &[
            [1.0, 0.396_337_78, 0.215_803_76],
            [1.0, -0.105_561_346, -0.063_854_17],
            [1.0, -0.089_484_18, -1.291_485_5],
        ],
        c,
    );
    apply(
        &[
            [4.076_741_7, -3.307_711_6, 0.230_969_94],
            [-1.268_438, 2.609_757_4, -0.341_319_38],
            [-0.004_196_086, -0.703_418_6, 1.707_614_7],
        ],
        lms.map(|v| v * v * v),
    )
}

fn linear_to_oklab(c: Triple) -> Triple {
    let lms = apply(
        &[
            [0.412_221_46, 0.536_332_55, 0.051_445_995],
            [0.211_903_5, 0.680_699_5, 0.107_396_96],
            [0.088_302_46, 0.281_718_85, 0.629_978_7],
        ],
        c,
    );
    apply(
        &[
            [0.210_454_26, 0.793_617_8, -0.004_072_047],
            [1.977_998_5, -2.428_592_2, 0.450_593_7],
            [0.025_904_037, 0.782_771_77, -0.808_675_77],
        ],
        lms.map(f32::cbrt),
    )
}

fn to_color(space: Space, c: Triple, alpha: u8) -> Color {
    let [r, g, b] = space
        .to_linear(c)
        .map(|v| clamp_u8(encode(v.clamp(0.0, 1.0)) * 255.0));
    Color::rgba(r, g, b, alpha)
}

/// Parse a colour function other than `rgb()` and `hsl()`, given its
/// lowercase name and its arguments without whitespace.
pub(crate) fn parse_function(name: &str, args: &[&ComponentValue]) -> Option<ColorValue> {
    match name {
        "lab" | "lch" | "oklab" | "oklch" => channels(Space::from_name(name)?, args),
        "color" => {
            let space = args.first()?.as_ident()?.to_ascii_lowercase();
            channels(Space::from_name(&space)?, &args[1..])
        }
        "color-mix" => mix(args),
        // shortcut: always the light colour, until `color-scheme` is computed
        "light-dark" => {
            let [light, comma, dark] = args else {
                return None;
            };
            Color::parse(dark)?;
            is_comma(comma).then(|| Color::parse(light))?
        }
        _ => None,
    }
}

fn channels(space: Space, args: &[&ComponentValue]) -> Option<ColorValue> {
    if args.iter().any(|a| is_comma(a)) {
        return None;
    }
    let (values, alpha) = split_channels(args)?;
    let mut c = [0.0; 3];
    for (i, cv) in values.iter().enumerate() {
        let hue = space.is_polar() && i == 2;
        c[i] = match cv {
            ComponentValue::Token(Token::Number { value, .. }) => *value,
            ComponentValue::Token(Token::Percentage(p)) if !hue => p / 100.0 * space.full()[i],
            ComponentValue::Token(Token::Dimension { value, unit, .. }) if hue => {
                match unit.to_ascii_lowercase().as_str() {
                    "deg" => *value,
                    "grad" => value * 0.9,
                    "rad" => value.to_degrees(),
                    "turn" => value * 360.0,
                    _ => return None,
                }
            }
            cv if cv.as_ident()?.eq_ignore_ascii_case("none") => 0.0,
            _ => return None,
        };
    }
    if !matches!(space, Space::Srgb | Space::SrgbLinear | Space::DisplayP3) {
        c[0] = c[0].clamp(0.0, space.full()[0]);
    }
    Some(ColorValue::Color(to_color(space, c, parse_alpha(alpha)?)))
}

fn is_comma(cv: &ComponentValue) -> bool {
    matches!(cv, ComponentValue::Token(Token::Comma))
}

/// `color-mix(in <space> [shorter hue]?, <color> <percentage>?, ...)`.
fn mix(args: &[&ComponentValue]) -> Option<ColorValue> {
    let parts: Vec<&[&ComponentValue]> = args.split(|a| is_comma(a)).collect();
    let [method, first, second] = parts.as_slice() else {
        return None;
    };
    let [keyword, space, hue @ ..] = method else {
        return None;
    };
    let space = match space.as_ident()?.to_ascii_lowercase().as_str() {
        // Mixing is linear, so any linear space gives the same result.
        "xyz" | "xyz-d50" | "xyz-d65" => Space::SrgbLinear,
        name => Space::from_name(name)?,
    };
    // shortcut: only `shorter hue`, the default, until a page needs others
    let shorter = matches!(hue, [a, b] if space.is_polar()
        && a.as_ident().is_some_and(|s| s.eq_ignore_ascii_case("shorter"))
        && b.as_ident().is_some_and(|s| s.eq_ignore_ascii_case("hue")));
    if !keyword.as_ident()?.eq_ignore_ascii_case("in") || !(hue.is_empty() || shorter) {
        return None;
    }
    let (a, pa) = mix_part(first)?;
    let (b, pb) = mix_part(second)?;
    let (pa, pb) = match (pa, pb) {
        (None, None) => (0.5, 0.5),
        (Some(a), None) => (a, 1.0 - a),
        (None, Some(b)) => (1.0 - b, b),
        (Some(a), Some(b)) => (a, b),
    };
    let sum = pa + pb;
    if sum <= 0.0 {
        return None;
    }
    if a == ColorValue::CurrentColor && b == ColorValue::CurrentColor && sum >= 1.0 {
        return Some(a);
    }
    // shortcut: mixing with `currentcolor` is unsupported, until colours can
    // be mixed at computed-value time
    let (ColorValue::Color(a), ColorValue::Color(b)) = (a, b) else {
        return None;
    };
    let t = pb / sum;
    let (alpha_a, alpha_b) = (f32::from(a.a) / 255.0, f32::from(b.a) / 255.0);
    let alpha = alpha_a * (1.0 - t) + alpha_b * t;
    let convert =
        |c: Color| space.encode_linear([c.r, c.g, c.b].map(|v| decode(f32::from(v) / 255.0)));
    let (ca, mut cb) = (convert(a), convert(b));
    let mut ca = ca;
    if space.is_polar() {
        // A grey or transparent colour has no hue of its own.
        let grey = |c: Triple, alpha: f32| alpha == 0.0 || c[1] < space.full()[1] * 1e-3;
        if grey(ca, alpha_a) {
            ca[2] = cb[2];
        } else if grey(cb, alpha_b) {
            cb[2] = ca[2];
        }
        let turn = cb[2] - ca[2];
        if turn > 180.0 {
            ca[2] += 360.0;
        } else if turn < -180.0 {
            cb[2] += 360.0;
        }
    }
    let mut out = [0.0; 3];
    for i in 0..3 {
        out[i] = if space.is_polar() && i == 2 {
            ca[i] * (1.0 - t) + cb[i] * t
        } else if alpha > 0.0 {
            (ca[i] * alpha_a * (1.0 - t) + cb[i] * alpha_b * t) / alpha
        } else {
            0.0
        };
    }
    Some(ColorValue::Color(to_color(
        space,
        out,
        clamp_u8(alpha * sum.min(1.0) * 255.0),
    )))
}

/// A colour and its percentage (as a fraction), in either order.
fn mix_part(part: &[&ComponentValue]) -> Option<(ColorValue, Option<f32>)> {
    let percentage = |cv: &ComponentValue| match cv {
        ComponentValue::Token(Token::Percentage(p)) if (0.0..=100.0).contains(p) => Some(p / 100.0),
        _ => None,
    };
    match part {
        [c] => Some((Color::parse(c)?, None)),
        [a, b] => match percentage(b) {
            Some(p) => Some((Color::parse(a)?, Some(p))),
            None => Some((Color::parse(b)?, Some(percentage(a)?))),
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::component_values;

    fn color(src: &str) -> Option<[u8; 4]> {
        match Color::parse(&component_values(src)[0])? {
            ColorValue::Color(c) => Some([c.r, c.g, c.b, c.a]),
            ColorValue::CurrentColor => None,
        }
    }

    #[test]
    fn color_spaces_convert_to_srgb() {
        for (src, want) in [
            ("lab(100% 0 0)", [255, 255, 255, 255]),
            ("lab(54.29 80.8 69.89)", [255, 0, 0, 255]),
            ("lch(54.29 106.84 40.86)", [255, 0, 0, 255]),
            ("oklab(0.62796 0.22486 0.12585)", [255, 0, 0, 255]),
            ("oklch(62.8% 0.25768 29.234deg / 50%)", [255, 0, 0, 128]),
            ("oklch(1 none none)", [255, 255, 255, 255]),
            ("color(srgb 1 0.5 0)", [255, 128, 0, 255]),
            ("color(display-p3 0 1 0)", [0, 255, 0, 255]),
        ] {
            let got = color(src).unwrap_or_else(|| panic!("{src} invalid"));
            assert!(
                got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1),
                "{src}: {got:?}"
            );
        }
        for bad in ["lab(1, 2, 3)", "oklch(1 2)", "color(nope 1 1 1)"] {
            assert_eq!(color(bad), None, "{bad}");
        }
    }

    #[test]
    fn color_mix_weighs_and_premultiplies() {
        for (src, want) in [
            ("color-mix(in srgb, red, blue)", [128, 0, 128, 255]),
            ("color-mix(in srgb, red 25%, blue)", [64, 0, 191, 255]),
            (
                "color-mix(in oklab, red 40%, transparent)",
                [255, 0, 0, 102],
            ),
            ("color-mix(in lab, red, red)", [255, 0, 0, 255]),
            ("color-mix(in srgb, red 20%, red 20%)", [255, 0, 0, 102]),
            ("color-mix(in oklch, white, red 0%)", [255, 255, 255, 255]),
        ] {
            let got = color(src).unwrap_or_else(|| panic!("{src} invalid"));
            assert!(
                got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1),
                "{src}: {got:?}"
            );
        }
        assert_eq!(color("color-mix(in srgb, red 0%, blue 0%)"), None);
    }
}
