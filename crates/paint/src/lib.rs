//! Painting for Luma: from a laid-out box tree to pixels.
//!
//! Painting happens in two steps, kept apart so each can be tested alone:
//!
//! 1. [`build_display_list`] walks a [`LayoutTree`](luma_layout::LayoutTree)
//!    and produces a flat list of [`DisplayItem`]s (rectangles, borders,
//!    glyph runs, images, and decoration lines) in the painting order of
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
//! - Stacking contexts follow Appendix E, except that within one context
//!   block backgrounds and inline content are painted together in tree
//!   order rather than in two passes. `fixed` boxes are bracketed by
//!   [`DisplayItem::PushFixed`]/[`DisplayItem::PopFixed`] so a scrolled
//!   view keeps them in place; [`paint_order`] gives the same order for
//!   hit testing (which ignores clips).
//! - `visibility: hidden` boxes paint nothing of their own. `opacity`
//!   paints a stacking context into an offscreen layer composited once;
//!   `opacity: 0` skips it. `overflow` clips descendants to the padding
//!   box (absolutely positioned ones only when their containing block is
//!   inside the clipping box); `clip-path` basic shapes and the legacy
//!   `clip` clip the box itself. Clips are layers too, composited through
//!   a mask for non-rectangular shapes. There are no scrollbars: scroll
//!   containers show the top-left of their content.
//! - Transforms paint their stacking context untransformed into an
//!   offscreen layer (only the part that can land on the canvas) that is
//!   drawn through the matrix with bilinear filtering, so rotated text is
//!   resampled rather than re-rasterised; pure translations stay on whole
//!   pixels. A transform that flattens its box to nothing hides it.
//!   [`paint_order`] records each box's inverse transform so hit testing
//!   follows transforms.
//! - Backgrounds: a colour plus layers of `url()` images (decoded by the
//!   caller, see [`build_display_list_with_images`]) and linear or radial
//!   gradients, sized, positioned, tiled and clipped per
//!   `background-size`/`-position`/`-repeat`/`-clip` (`space` and `round`
//!   repeat plainly; `background-attachment` and `-origin` are ignored).
//!   Tiles are at least a device pixel, and at most about 4 096 are drawn
//!   per layer (more are enlarged to fit). Repeating radial gradients and
//!   colour hints are approximated.
//! - `border-radius` rounds backgrounds, borders (non-solid styles are
//!   drawn solid when rounded), images, outlines and `overflow` clips;
//!   overlapping radii are scaled down together. `box-shadow` (outer and
//!   inset, with blur and spread) blurs an alpha mask with three box-blur
//!   passes, the blur capped at 200 device pixels. Outlines are drawn
//!   after their box's subtree rather than in a final pass.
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
//! - Images are stretched to fill their content box with bilinear
//!   filtering (exact copies when unscaled). There are no mipmaps, so
//!   strong downscaling can alias, and no `object-fit`.
//! - The canvas starts opaque white. [`paint_scaled`] paints at a device
//!   scale factor for HiDPI displays; snapping happens in device pixels.

mod display_list;
mod raster;

pub use display_list::{
    Clip, DisplayItem, Gradient, PaintedBox, Radii, build_display_list,
    build_display_list_with_images, is_square, paint_order,
};
pub use raster::{
    Canvas, MAX_DIMENSION, PaintPass, apply_fixed_backdrops, fixed_paints_last, paint, paint_pass,
    paint_scaled,
};
