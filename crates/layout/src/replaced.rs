//! Sizing replaced elements (images) from their intrinsic dimensions:
//! [CSS 2.1 §10.3.2][w] (width), [§10.6.2][h] (height), and the
//! aspect-ratio-preserving [§10.4 constraint table][minmax] for `min-*` and
//! `max-*`. Missing intrinsic dimensions (SVG images often have only a
//! ratio, or nothing) follow the [CSS Images 3 default sizing
//! algorithm][default] with a default object size of 300 × 150.
//!
//! [w]: https://www.w3.org/TR/CSS21/visudet.html#inline-replaced-width
//! [default]: https://www.w3.org/TR/css-images-3/#default-sizing
//! [h]: https://www.w3.org/TR/CSS21/visudet.html#inline-replaced-height
//! [minmax]: https://www.w3.org/TR/CSS21/visudet.html#min-max-widths

use luma_image::IntrinsicSize;
use luma_style::{ComputedStyle, Size};

use crate::geometry::{
    border_edges, box_sizing_edges, clamp_min_max, content_size, resolve_edges, resolve_lp,
    resolve_max, resolve_size_indefinite, sanitize,
};

/// Used content-box `(width, height)` of a replaced element with the given
/// intrinsic size, in a containing block `cb_width` × `cb_height`.
///
/// `None` for a containing block dimension means it is unknown (intrinsic
/// sizing) or indefinite (auto heights); percentages against it behave as
/// `auto` (or `none` for maximums).
pub(crate) fn replaced_size(
    style: &ComputedStyle,
    intrinsic: IntrinsicSize,
    cb_width: Option<f32>,
    cb_height: Option<f32>,
) -> (f32, f32) {
    let known = |v: Option<f32>| v.map(|v| sanitize(v).max(0.0));
    let iw = known(intrinsic.width);
    let ih = known(intrinsic.height);
    let ratio = intrinsic.ratio.filter(|r| r.is_finite() && *r > 0.0);

    let (sw, sh) = box_sizing_edges(style, cb_width.unwrap_or(0.0));
    let non_negative = |v: Option<f32>| v.map(|v| v.max(0.0));
    let w_of = |v: Option<f32>| non_negative(content_size(v, sw));
    let h_of = |v: Option<f32>| non_negative(content_size(v, sh));
    let width = w_of(resolve_size_indefinite(style.width, cb_width));
    let height = h_of(resolve_size_indefinite(style.height, cb_height));
    let min_w = w_of(resolve_size_indefinite(style.min_width, cb_width)).unwrap_or(0.0);
    let min_h = h_of(resolve_size_indefinite(style.min_height, cb_height)).unwrap_or(0.0);
    // §10.4: a maximum below the minimum is raised to it.
    let max_w = content_size(resolve_max(style.max_width, cb_width), sw).map(|m| m.max(min_w));
    let max_h = content_size(resolve_max(style.max_height, cb_height), sh).map(|m| m.max(min_h));
    let clamp_w = |v: f32| clamp_min_max(v, Some(min_w), max_w);
    let clamp_h = |v: f32| clamp_min_max(v, Some(min_h), max_h);

    let (w, h) = match (width, height) {
        (Some(w), Some(h)) => (clamp_w(w), clamp_h(h)),
        // One dimension given: the other follows through the intrinsic
        // ratio, from the used (clamped) value of the given one.
        (Some(w), None) => {
            let w = clamp_w(w);
            (
                w,
                clamp_h(ratio.map_or(ih.unwrap_or(DEFAULT_HEIGHT), |r| w / r)),
            )
        }
        (None, Some(h)) => {
            let h = clamp_h(h);
            (
                clamp_w(ratio.map_or(iw.unwrap_or(DEFAULT_WIDTH), |r| h * r)),
                h,
            )
        }
        (None, None) => {
            let (tw, th) = match (iw, ih, ratio) {
                // A ratio alone fills the width there is, as a block would
                // (CSS 2.2 §10.3.2), and asks for none of its own unless it
                // is to be a percentage of that.
                (None, None, Some(r))
                    if cb_width.is_some()
                        || !matches!(style.width, Size::Length(l) if l.has_percent()) =>
                {
                    let cb = cb_width.unwrap_or(0.0);
                    let margin = |s| match s {
                        Size::Length(l) => resolve_lp(l, cb),
                        Size::Auto => 0.0,
                    };
                    let p = resolve_edges(&style.padding, cb);
                    let b = border_edges(&style.border_width);
                    let around = margin(style.margin.left)
                        + margin(style.margin.right)
                        + p.left
                        + p.right
                        + b.left
                        + b.right;
                    let w = (cb - around).max(0.0);
                    (w, w / r)
                }
                _ => default_size(iw, ih, ratio),
            };
            constrain(
                tw,
                th,
                min_w,
                max_w.unwrap_or(f32::INFINITY),
                min_h,
                max_h.unwrap_or(f32::INFINITY),
            )
        }
    };
    (sanitize(w).max(0.0), sanitize(h).max(0.0))
}

/// The default object size, used for whatever the image doesn't specify.
const DEFAULT_WIDTH: f32 = 300.0;
const DEFAULT_HEIGHT: f32 = 150.0;

/// The size of an image with no specified size: its intrinsic size, with
/// missing parts filled from the ratio or the default object size.
fn default_size(iw: Option<f32>, ih: Option<f32>, ratio: Option<f32>) -> (f32, f32) {
    match (iw, ih, ratio) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some(r)) => (w, w / r),
        (None, Some(h), Some(r)) => (h * r, h),
        (Some(w), None, None) => (w, DEFAULT_HEIGHT),
        (None, Some(h), None) => (DEFAULT_WIDTH, h),
        (None, None, Some(r)) => (DEFAULT_WIDTH, DEFAULT_WIDTH / r),
        (None, None, None) => (DEFAULT_WIDTH, DEFAULT_HEIGHT),
    }
}

/// The §10.4 table: resolve min/max violations of an auto-sized replaced
/// element of tentative size `w` × `h` while keeping its aspect ratio
/// where possible.
fn constrain(w: f32, h: f32, min_w: f32, max_w: f32, min_h: f32, max_h: f32) -> (f32, f32) {
    if w <= 0.0 || h <= 0.0 {
        // No ratio to keep.
        return (w.clamp(min_w, max_w), h.clamp(min_h, max_h));
    }
    let (over_w, under_w) = (w > max_w, w < min_w);
    let (over_h, under_h) = (h > max_h, h < min_h);
    if over_w && over_h {
        if max_w / w <= max_h / h {
            (max_w, (max_w * h / w).max(min_h))
        } else {
            ((max_h * w / h).max(min_w), max_h)
        }
    } else if under_w && under_h {
        if min_w / w <= min_h / h {
            ((min_h * w / h).min(max_w), min_h)
        } else {
            (min_w, (min_w * h / w).min(max_h))
        }
    } else if under_w && over_h {
        (min_w, max_h)
    } else if over_w && under_h {
        (max_w, min_h)
    } else if over_w {
        (max_w, (max_w * h / w).max(min_h))
    } else if under_w {
        (min_w, (min_w * h / w).min(max_h))
    } else if over_h {
        ((max_h * w / h).max(min_w), max_h)
    } else if under_h {
        ((min_h * w / h).min(max_w), min_h)
    } else {
        (w, h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_style::{LengthPct, MaxSize, Size};

    fn known(w: f32, h: f32) -> IntrinsicSize {
        IntrinsicSize {
            width: Some(w),
            height: Some(h),
            ratio: (h > 0.0).then(|| w / h),
        }
    }

    fn vector(width: Option<f32>, height: Option<f32>, ratio: Option<f32>) -> IntrinsicSize {
        IntrinsicSize {
            width,
            height,
            ratio,
        }
    }

    #[test]
    fn missing_intrinsic_dimensions_use_the_default_object_size() {
        let s = style();
        let size = |i| replaced_size(&s, i, Some(500.0), None);
        assert_eq!(size(vector(None, None, None)), (300.0, 150.0));
        // A ratio alone fills the container.
        assert_eq!(size(vector(None, None, Some(2.0))), (500.0, 250.0));
        // One dimension and a ratio give the other.
        assert_eq!(size(vector(Some(60.0), None, Some(3.0))), (60.0, 20.0));
        assert_eq!(size(vector(None, Some(60.0), Some(0.5))), (30.0, 60.0));
        // One dimension and no ratio: the default for the other.
        assert_eq!(size(vector(Some(60.0), None, None)), (60.0, 150.0));
        // A specified width with only a ratio.
        let w = ComputedStyle {
            width: px(90.0),
            ..style()
        };
        assert_eq!(
            replaced_size(&w, vector(None, None, Some(3.0)), Some(500.0), None),
            (90.0, 30.0)
        );
        assert_eq!(
            replaced_size(&w, vector(None, None, None), Some(500.0), None),
            (90.0, 150.0)
        );
    }

    fn px(v: f32) -> Size {
        Size::Length(LengthPct::Px(v))
    }

    fn max_px(v: f32) -> MaxSize {
        MaxSize::Length(LengthPct::Px(v))
    }

    fn size(style: ComputedStyle, cb: Option<f32>) -> (f32, f32) {
        replaced_size(&style, known(200.0, 100.0), cb, None)
    }

    fn style() -> ComputedStyle {
        ComputedStyle::initial()
    }

    #[test]
    fn auto_is_intrinsic() {
        assert_eq!(size(style(), Some(500.0)), (200.0, 100.0));
    }

    #[test]
    fn one_dimension_keeps_the_ratio() {
        let s = ComputedStyle {
            width: px(50.0),
            ..style()
        };
        assert_eq!(size(s, Some(500.0)), (50.0, 25.0));
        let s = ComputedStyle {
            height: px(50.0),
            ..style()
        };
        assert_eq!(size(s, Some(500.0)), (100.0, 50.0));
    }

    #[test]
    fn both_dimensions_ignore_the_ratio() {
        let s = ComputedStyle {
            width: px(30.0),
            height: px(70.0),
            ..style()
        };
        assert_eq!(size(s, Some(500.0)), (30.0, 70.0));
    }

    #[test]
    fn percentage_width_uses_the_containing_block() {
        let s = ComputedStyle {
            width: Size::Length(LengthPct::Percent(50.0)),
            ..style()
        };
        assert_eq!(size(s.clone(), Some(80.0)), (40.0, 20.0));
        // Unknown containing block: the percentage acts as auto.
        assert_eq!(size(s, None), (200.0, 100.0));
    }

    #[test]
    fn percentage_height_of_an_indefinite_block_is_auto() {
        let s = ComputedStyle {
            height: Size::Length(LengthPct::Percent(50.0)),
            ..style()
        };
        assert_eq!(size(s.clone(), Some(500.0)), (200.0, 100.0));
        assert_eq!(
            replaced_size(&s, known(200.0, 100.0), Some(500.0), Some(40.0)),
            (40.0, 20.0)
        );
    }

    #[test]
    fn border_box_sizes_include_padding_and_border() {
        let s = ComputedStyle {
            box_sizing: luma_style::BoxSizing::BorderBox,
            width: px(120.0),
            padding: luma_style::Edges::all(LengthPct::Px(5.0)),
            border_width: luma_style::Edges::all(5.0),
            border_style: luma_style::Edges::all(luma_style::BorderStyle::Solid),
            ..style()
        };
        assert_eq!(
            size(s.clone(), Some(500.0)),
            (100.0, 50.0),
            "ratio from the content box"
        );
        let s = ComputedStyle {
            width: Size::Auto,
            max_width: MaxSize::Length(LengthPct::Percent(100.0)),
            ..s
        };
        assert_eq!(
            size(s, Some(100.0)),
            (80.0, 40.0),
            "max-width: 100% of the border box"
        );
    }

    #[test]
    fn max_width_100_percent_shrinks_proportionally() {
        let s = ComputedStyle {
            max_width: MaxSize::Length(LengthPct::Percent(100.0)),
            ..style()
        };
        assert_eq!(size(s.clone(), Some(80.0)), (80.0, 40.0));
        assert_eq!(size(s, Some(500.0)), (200.0, 100.0));
    }

    #[test]
    fn max_width_with_explicit_width_derives_height_from_used_width() {
        let s = ComputedStyle {
            width: px(400.0),
            max_width: max_px(100.0),
            ..style()
        };
        assert_eq!(size(s, Some(500.0)), (100.0, 50.0));
    }

    #[test]
    fn constraint_table_cases() {
        let inf = f32::INFINITY;
        // (w, h, min_w, max_w, min_h, max_h) -> expected; intrinsic 200x100.
        let cases = [
            ((0.0, inf, 0.0, inf), (200.0, 100.0)),
            ((0.0, 100.0, 0.0, inf), (100.0, 50.0)), // w > max-width
            ((300.0, inf, 0.0, inf), (300.0, 150.0)), // w < min-width
            ((0.0, inf, 0.0, 50.0), (100.0, 50.0)),  // h > max-height
            ((0.0, inf, 120.0, inf), (240.0, 120.0)), // h < min-height
            ((0.0, 100.0, 0.0, 20.0), (40.0, 20.0)), // both over, height binds
            ((0.0, 40.0, 0.0, 80.0), (40.0, 20.0)),  // both over, width binds
            ((300.0, inf, 200.0, inf), (400.0, 200.0)), // both under, height binds
            ((400.0, inf, 120.0, inf), (400.0, 200.0)), // both under, width binds
            ((300.0, inf, 0.0, 50.0), (300.0, 50.0)), // w under, h over
            ((0.0, 100.0, 150.0, inf), (100.0, 150.0)), // w over, h under
            ((300.0, 250.0, 0.0, inf), (300.0, 150.0)), // max raised to min
        ];
        for ((min_w, max_w, min_h, max_h), expected) in cases {
            let max_w = max_w.max(min_w);
            let max_h = max_h.max(min_h);
            assert_eq!(
                constrain(200.0, 100.0, min_w, max_w, min_h, max_h),
                expected,
                "min_w={min_w} max_w={max_w} min_h={min_h} max_h={max_h}"
            );
        }
    }

    #[test]
    fn degenerate_images_do_not_divide_by_zero() {
        assert_eq!(
            replaced_size(&style(), known(0.0, 0.0), Some(100.0), None),
            (0.0, 0.0)
        );
        let s = ComputedStyle {
            width: px(50.0),
            ..style()
        };
        assert_eq!(
            replaced_size(&s, known(0.0, 30.0), Some(100.0), None),
            (50.0, 30.0)
        );
        let (w, h) = replaced_size(&style(), known(f32::NAN, f32::INFINITY), Some(100.0), None);
        assert!(w.is_finite() && h.is_finite());
    }
}
