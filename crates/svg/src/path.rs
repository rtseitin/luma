//! Path data ([SVG 2 §9.3][paths]) to a `tiny_skia::Path`.
//!
//! All commands are supported, absolute and relative, with implicit
//! repetition. Elliptical arcs are converted to cubic Béziers with the
//! [endpoint-to-centre conversion][arcs]. As the spec requires, an error
//! ends parsing but keeps everything before it.
//!
//! [paths]: https://www.w3.org/TR/SVG2/paths.html#PathData
//! [arcs]: https://www.w3.org/TR/SVG2/implnote.html#ArcConversionEndpointToCenter

use std::f32::consts::{FRAC_PI_2, TAU};

use tiny_skia::{Path, PathBuilder};

use crate::number::Scanner;

/// Parse path data. `None` if nothing drawable was produced.
pub fn parse_path(d: &str) -> Option<Path> {
    let mut b = Builder {
        pb: PathBuilder::new(),
        cur: (0.0, 0.0),
        start: (0.0, 0.0),
        last_cubic_ctrl: None,
        last_quad_ctrl: None,
    };
    let mut sc = Scanner::new(d);
    sc.skip_wsp();
    let mut command: Option<u8> = None;
    let mut first = true;
    while !sc.at_end() {
        let c = sc.peek()?;
        let cmd = if c.is_ascii_alphabetic() {
            sc.pos += 1;
            sc.skip_wsp();
            c
        } else {
            // Implicit repetition: a moveto repeats as a lineto.
            match command {
                Some(b'M') => b'L',
                Some(b'm') => b'l',
                Some(b'Z' | b'z') | None => break,
                Some(c) => c,
            }
        };
        if first && !matches!(cmd, b'M' | b'm') {
            break;
        }
        first = false;
        if b.command(cmd, &mut sc).is_none() {
            break;
        }
        command = Some(cmd);
        sc.skip_comma_wsp();
    }
    b.pb.finish()
}

struct Builder {
    pb: PathBuilder,
    cur: (f32, f32),
    start: (f32, f32),
    /// Second control point of the previous cubic, for `S`.
    last_cubic_ctrl: Option<(f32, f32)>,
    /// Control point of the previous quadratic, for `T`.
    last_quad_ctrl: Option<(f32, f32)>,
}

fn coord(sc: &mut Scanner<'_>) -> Option<f32> {
    let v = sc.number()?;
    sc.skip_comma_wsp();
    Some(v)
}

fn pair(sc: &mut Scanner<'_>) -> Option<(f32, f32)> {
    Some((coord(sc)?, coord(sc)?))
}

impl Builder {
    /// Run one command (one set of arguments). `None` on a syntax error,
    /// before anything of this command is added.
    fn command(&mut self, cmd: u8, sc: &mut Scanner<'_>) -> Option<()> {
        let rel = cmd.is_ascii_lowercase();
        let (ox, oy) = if rel { self.cur } else { (0.0, 0.0) };
        let abs = |p: (f32, f32)| (p.0 + ox, p.1 + oy);
        let mut cubic_ctrl = None;
        let mut quad_ctrl = None;
        match cmd.to_ascii_uppercase() {
            b'M' => {
                let p = abs(pair(sc)?);
                self.pb.move_to(p.0, p.1);
                self.cur = p;
                self.start = p;
            }
            b'L' => {
                let p = abs(pair(sc)?);
                self.line_to(p);
            }
            b'H' => {
                let x = coord(sc)? + ox;
                self.line_to((x, self.cur.1));
            }
            b'V' => {
                let y = coord(sc)? + oy;
                self.line_to((self.cur.0, y));
            }
            b'C' => {
                let (c1, c2, p) = (abs(pair(sc)?), abs(pair(sc)?), abs(pair(sc)?));
                self.pb.cubic_to(c1.0, c1.1, c2.0, c2.1, p.0, p.1);
                self.cur = p;
                cubic_ctrl = Some(c2);
            }
            b'S' => {
                let (c2, p) = (abs(pair(sc)?), abs(pair(sc)?));
                let c1 = reflect(self.last_cubic_ctrl, self.cur);
                self.pb.cubic_to(c1.0, c1.1, c2.0, c2.1, p.0, p.1);
                self.cur = p;
                cubic_ctrl = Some(c2);
            }
            b'Q' => {
                let (c, p) = (abs(pair(sc)?), abs(pair(sc)?));
                self.pb.quad_to(c.0, c.1, p.0, p.1);
                self.cur = p;
                quad_ctrl = Some(c);
            }
            b'T' => {
                let p = abs(pair(sc)?);
                let c = reflect(self.last_quad_ctrl, self.cur);
                self.pb.quad_to(c.0, c.1, p.0, p.1);
                self.cur = p;
                quad_ctrl = Some(c);
            }
            b'A' => {
                let rx = coord(sc)?;
                let ry = coord(sc)?;
                let rotation = coord(sc)?;
                let large = sc.flag()?;
                sc.skip_comma_wsp();
                let sweep = sc.flag()?;
                sc.skip_comma_wsp();
                let p = abs(pair(sc)?);
                self.arc(rx, ry, rotation, large, sweep, p);
            }
            b'Z' => {
                self.pb.close();
                self.cur = self.start;
            }
            _ => return None,
        }
        self.last_cubic_ctrl = cubic_ctrl;
        self.last_quad_ctrl = quad_ctrl;
        Some(())
    }

    fn line_to(&mut self, p: (f32, f32)) {
        self.pb.line_to(p.0, p.1);
        self.cur = p;
    }

    /// An elliptical arc from the current point to `to`, as cubics.
    fn arc(
        &mut self,
        rx: f32,
        ry: f32,
        rotation_deg: f32,
        large: bool,
        sweep: bool,
        to: (f32, f32),
    ) {
        let from = self.cur;
        self.cur = to;
        if from == to {
            return; // §9.5.1: omitted entirely.
        }
        let (mut rx, mut ry) = (rx.abs(), ry.abs());
        if rx == 0.0 || ry == 0.0 {
            self.pb.line_to(to.0, to.1);
            return;
        }
        let phi = rotation_deg.to_radians();
        let (sin, cos) = phi.sin_cos();
        let dx2 = (from.0 - to.0) / 2.0;
        let dy2 = (from.1 - to.1) / 2.0;
        let x1p = cos * dx2 + sin * dy2;
        let y1p = -sin * dx2 + cos * dy2;

        // Scale radii up if they can't span the endpoints.
        let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
        if lambda > 1.0 {
            let s = lambda.sqrt();
            rx *= s;
            ry *= s;
        }
        let (rx2, ry2) = (rx * rx, ry * ry);
        let num = rx2 * ry2 - rx2 * y1p * y1p - ry2 * x1p * x1p;
        let den = rx2 * y1p * y1p + ry2 * x1p * x1p;
        let mut coef = if den > 0.0 {
            (num / den).max(0.0).sqrt()
        } else {
            0.0
        };
        if large == sweep {
            coef = -coef;
        }
        let cxp = coef * rx * y1p / ry;
        let cyp = -coef * ry * x1p / rx;
        let cx = cos * cxp - sin * cyp + (from.0 + to.0) / 2.0;
        let cy = sin * cxp + cos * cyp + (from.1 + to.1) / 2.0;

        let angle = |ux: f32, uy: f32, vx: f32, vy: f32| {
            let a = (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
            if a.is_finite() { a } else { 0.0 }
        };
        let ux = (x1p - cxp) / rx;
        let uy = (y1p - cyp) / ry;
        let theta1 = angle(1.0, 0.0, ux, uy);
        let mut dtheta = angle(ux, uy, (-x1p - cxp) / rx, (-y1p - cyp) / ry);
        if !sweep && dtheta > 0.0 {
            dtheta -= TAU;
        } else if sweep && dtheta < 0.0 {
            dtheta += TAU;
        }

        // At most a quarter turn per cubic keeps the approximation tight.
        let segments = (dtheta.abs() / FRAC_PI_2).ceil().clamp(1.0, 4.0) as u32;
        let delta = dtheta / segments as f32;
        let t = 4.0 / 3.0 * (delta / 4.0).tan();
        let map = |x: f32, y: f32| {
            (
                cx + rx * x * cos - ry * y * sin,
                cy + rx * x * sin + ry * y * cos,
            )
        };
        let mut a = theta1;
        for i in 0..segments {
            let b = a + delta;
            let (sa, ca) = a.sin_cos();
            let (sb, cb) = b.sin_cos();
            let c1 = map(ca - t * sa, sa + t * ca);
            let c2 = map(cb + t * sb, sb - t * cb);
            let end = if i + 1 == segments { to } else { map(cb, sb) };
            self.pb.cubic_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1);
            a = b;
        }
    }
}

/// The reflection of `ctrl` about `cur`, or `cur` itself if there was no
/// previous control point of the right kind.
fn reflect(ctrl: Option<(f32, f32)>, cur: (f32, f32)) -> (f32, f32) {
    match ctrl {
        Some(c) => (2.0 * cur.0 - c.0, 2.0 * cur.1 - c.1),
        None => cur,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::PathSegment;

    /// The path as a compact string: `M x y`, `L x y`, `Q …`, `C …`, `Z`,
    /// with coordinates rounded to two decimals.
    fn segs(d: &str) -> String {
        let Some(path) = parse_path(d) else {
            return String::new();
        };
        let n = |v: f32| {
            let s = format!("{:.2}", v);
            let s = s.trim_end_matches('0').trim_end_matches('.').to_owned();
            if s == "-0" { "0".to_owned() } else { s }
        };
        let p = |pt: tiny_skia::Point| format!("{} {}", n(pt.x), n(pt.y));
        path.segments()
            .map(|s| match s {
                PathSegment::MoveTo(a) => format!("M {}", p(a)),
                PathSegment::LineTo(a) => format!("L {}", p(a)),
                PathSegment::QuadTo(a, b) => format!("Q {} {}", p(a), p(b)),
                PathSegment::CubicTo(a, b, c) => format!("C {} {} {}", p(a), p(b), p(c)),
                PathSegment::Close => "Z".to_owned(),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    #[test]
    fn lines_absolute_and_relative() {
        assert_eq!(
            segs("M10 10 L20 10 H30 V40 Z"),
            "M 10 10, L 20 10, L 30 10, L 30 40, Z"
        );
        assert_eq!(
            segs("m10 10 l10 0 h10 v30 z"),
            "M 10 10, L 20 10, L 30 10, L 30 40, Z"
        );
    }

    #[test]
    fn implicit_repetition() {
        // Extra pairs after a moveto are linetos (relative after `m`).
        assert_eq!(segs("M0 0 10 0 10 10"), "M 0 0, L 10 0, L 10 10");
        assert_eq!(segs("m5 5 10 0 0 10"), "M 5 5, L 15 5, L 15 15");
        assert_eq!(segs("M0 0 L1 1 2 2"), "M 0 0, L 1 1, L 2 2");
    }

    #[test]
    fn compact_number_syntax() {
        assert_eq!(segs("M.5.5L-1-1"), "M 0.5 0.5, L -1 -1");
        assert_eq!(segs("M0,0L1e1,2E0"), "M 0 0, L 10 2");
    }

    #[test]
    fn closepath_returns_to_the_subpath_start() {
        assert_eq!(
            segs("M10 10 l5 0 z l0 5"),
            "M 10 10, L 15 10, Z, M 10 10, L 10 15"
        );
    }

    #[test]
    fn curves_and_smooth_reflection() {
        assert_eq!(
            segs("M0 0 C0 10 10 10 10 0 S20 -10 20 0"),
            "M 0 0, C 0 10 10 10 10 0, C 10 -10 20 -10 20 0"
        );
        // S after a non-cubic uses the current point as the first control.
        assert_eq!(
            segs("M0 0 L5 5 S10 10 15 5"),
            "M 0 0, L 5 5, C 5 5 10 10 15 5"
        );
        assert_eq!(
            segs("M0 0 Q5 10 10 0 T20 0"),
            "M 0 0, Q 5 10 10 0, Q 15 -10 20 0"
        );
        assert_eq!(segs("M0 0 t10 0"), "M 0 0, Q 0 0 10 0");
    }

    #[test]
    fn errors_keep_what_came_before() {
        assert_eq!(segs("M0 0 L10 10 L20 x L30 30"), "M 0 0, L 10 10");
        assert_eq!(segs("M0 0 L10 10 X"), "M 0 0, L 10 10");
        assert_eq!(segs("M0 0 L10"), "", "nothing drawable");
        assert_eq!(segs("L10 10"), "", "must start with a moveto");
        assert_eq!(segs(""), "");
    }

    #[test]
    fn arc_quarter_circle() {
        // From (10,0) to (0,10) around the origin, radius 10, sweep on.
        let s = segs("M10 0 A10 10 0 0 1 0 10");
        assert_eq!(s, "M 10 0, C 10 5.52 5.52 10 0 10");
    }

    #[test]
    fn arc_flags_choose_the_arc() {
        // Large arc from (10,0) to (0,10): three quarters of the circle
        // centred on (10,10), so it reaches x = 20 and y = 20.
        let large = parse_path("M10 0 A10 10 0 1 1 0 10").unwrap();
        let b = large.bounds();
        assert!(
            (b.right() - 20.0).abs() < 0.01 && (b.bottom() - 20.0).abs() < 0.01,
            "{b:?}"
        );
        assert!(b.left().abs() < 0.01 && b.top().abs() < 0.01, "{b:?}");
        // Compact flags.
        assert_eq!(
            segs("M10 0a10 10 0 0110 10"),
            segs("M10 0 a10 10 0 0 1 10 10")
        );
    }

    #[test]
    fn arc_degenerate_cases() {
        assert_eq!(
            segs("M0 0 A0 5 0 0 1 10 0"),
            "M 0 0, L 10 0",
            "zero radius is a line"
        );
        assert_eq!(
            segs("M0 0 A5 5 0 0 1 0 0 L1 1"),
            "M 0 0, L 1 1",
            "same endpoint omitted"
        );
        // Radii too small are scaled up: a half circle of radius 5.
        let p = parse_path("M0 0 A1 1 0 0 1 10 0").unwrap();
        assert!((p.bounds().top() - -5.0).abs() < 0.01, "{:?}", p.bounds());
    }

    #[test]
    fn arbitrary_input_never_panics() {
        for d in [
            "M",
            "M0",
            "M0 0 A",
            "M0 0 A1 1 0 2 1 1 1",
            "M0 0 A1e30 1e-30 45 1 0 1 1",
            "M0 0 A-5 -5 720 1 1 3 3",
            "M1e38 1e38 L-1e38 -1e38",
            "MZ",
            "M0 0zzz",
            "M0 0 Q",
            "\u{0}\u{FFFF}",
            "M0 0 C1 1 2 2",
        ] {
            let _ = parse_path(d);
        }
    }
}
