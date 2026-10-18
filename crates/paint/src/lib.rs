//! Painting for Luma: from a laid-out box tree to pixels.
//!
//! Painting happens in two steps, kept apart so each can be tested alone:
//!
//! 1. [`build_display_list`] walks a [`LayoutTree`](luma_layout::LayoutTree)
//!    and produces a flat list of [`DisplayItem`]s (rectangles, borders,
//!    glyph runs, and decoration lines) in the painting order of
//!    [CSS 2.1 Appendix E][appe], with the root or `<body>` background
//!    propagated to the canvas ([§14.2][canvas]) and text decorations
//!    propagated to descendant text ([CSS Text Decoration 3 §2.1][deco]).
//! 2. [`paint`] rasterises the list into a [`Canvas`] with
//!    [tiny-skia](https://docs.rs/tiny-skia), using the coverage masks from
//!    [`FontContext::rasterize`](luma_text::FontContext::rasterize) for
//!    text. [`Canvas::write_png`] saves the result.
//!
//! [appe]: https://www.w3.org/TR/CSS21/zindex.html
//! [canvas]: https://www.w3.org/TR/CSS21/colors.html#background
//! [deco]: https://www.w3.org/TR/css-text-decor-3/#line-decoration
//!
//! # Simplifications
//!
//! - Normal flow only, like layout: no stacking contexts, `z-index`,
//!   opacity, transforms, or clipping by `overflow`.
//! - Backgrounds are colours only, painted under the border box
//!   (`background-clip: border-box`, the initial value). Corners are
//!   square: there is no `border-radius`.
//! - Border corners are mitred where differently coloured sides meet.
//!   Dashed and dotted sides are drawn independently, so their corners
//!   are approximate; dashes and dots are spaced so each side starts and
//!   ends with one. The 3D styles (`inset`, `outset`, `groove`, `ridge`)
//!   draw the shaded sides at two thirds of the colour's brightness.
//! - Text decorations take their colour from the decorating box but are
//!   positioned with each run's own font metrics. They skip ink nowhere.
//! - Box edges and baselines are snapped to whole pixels, and glyph
//!   masks are placed at whole-pixel positions: there is no subpixel text
//!   positioning.
//! - The canvas starts opaque white. Painting works in CSS pixels; any
//!   device scale is the caller's business.

mod display_list;
mod raster;

pub use display_list::{DisplayItem, build_display_list};
pub use raster::{Canvas, MAX_DIMENSION, paint};
