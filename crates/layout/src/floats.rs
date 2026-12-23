//! Floats: CSS 2.1 [§9.5][floats] placement and the space they leave.
//!
//! [floats]: https://www.w3.org/TR/CSS21/visuren.html#floats
//!
//! Each block formatting context keeps the floats placed in it, in the
//! coordinates of its root's content box. While laying out, [`Ctx`] tracks
//! where the current containing block's content box sits in those
//! coordinates (`float_origin`), so that blocks nested inside the context
//! see its floats. A child block's position isn't final until its margins
//! collapse, so the origin uses an estimate made before laying it out (the
//! cursor plus the collapsed margins so far and the child's own top
//! margin); margins that collapse up from its own descendants are the one
//! thing the estimate misses.
//!
//! Simplifications: a float met in the middle of a line goes below that
//! line rather than onto it when it would fit; BFC roots beside floats
//! take the free width at their top edge only.

use luma_style::{Clear, Float};

use crate::block::Ctx;
use crate::geometry::{Rect, sanitize};

/// A placed float's margin box, in its formatting context's coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PlacedFloat {
    pub(crate) left: bool,
    pub(crate) rect: Rect,
}

/// The floats of one block formatting context.
#[derive(Debug, Clone, Default)]
pub(crate) struct FloatContext {
    pub(crate) floats: Vec<PlacedFloat>,
}

impl FloatContext {
    /// The free horizontal band `[left, right)` between floats that
    /// overlap the vertical range `y..y + height`, within `left..right`.
    pub(crate) fn band(&self, y: f32, height: f32, left: f32, right: f32) -> (f32, f32) {
        let bottom = y + height.max(0.0);
        let (mut l, mut r) = (left, right);
        for f in &self.floats {
            let overlaps = f.rect.y < bottom.max(y + 1e-3) && f.rect.bottom() > y;
            if !overlaps || f.rect.height <= 0.0 {
                continue;
            }
            if f.left {
                l = l.max(f.rect.right());
            } else {
                r = r.min(f.rect.x);
            }
        }
        (l, r.max(l))
    }

    /// The lowest bottom of the floats `clear` clears, if any.
    pub(crate) fn clear_y(&self, clear: Clear) -> Option<f32> {
        self.floats
            .iter()
            .filter(|f| match clear {
                Clear::None => false,
                Clear::Left => f.left,
                Clear::Right => !f.left,
                Clear::Both => true,
            })
            .map(|f| f.rect.bottom())
            .fold(None, |m: Option<f32>, b| Some(m.map_or(b, |m| m.max(b))))
    }

    /// The bottom of the lowest float.
    pub(crate) fn bottom(&self) -> Option<f32> {
        self.clear_y(Clear::Both)
    }

    /// The first float bottom strictly below `y` among those overlapping
    /// `y`, to move down to when there is no room.
    fn next_bottom(&self, y: f32) -> Option<f32> {
        self.floats
            .iter()
            .map(|f| f.rect.bottom())
            .filter(|&b| b > y + 1e-3)
            .fold(None, |m: Option<f32>, b| Some(m.map_or(b, |m| m.min(b))))
    }

    /// Place a float with margin box `width` × `height` (§9.5.1): as high
    /// as possible but not above `min_y`, any earlier float's top, or
    /// cleared floats; then as far left (or right) as possible within
    /// `left..right` without overlapping other floats. Returns the margin
    /// box's top-left corner and records it.
    pub(crate) fn place(
        &mut self,
        side: Float,
        width: f32,
        height: f32,
        min_y: f32,
        (left, right): (f32, f32),
        clear: Clear,
    ) -> (f32, f32) {
        let left_side = side != Float::Right;
        let mut y = min_y;
        if let Some(top) = self.floats.iter().map(|f| f.rect.y).reduce(f32::max) {
            y = y.max(top);
        }
        if let Some(c) = self.clear_y(clear) {
            y = y.max(c);
        }
        // At most one step down per float.
        for _ in 0..=self.floats.len() {
            let (l, r) = self.band(y, height, left, right);
            let fits = r - l >= width - 1e-3;
            // A float wider than the containing block still goes where
            // no other float is in the way.
            let unobstructed = l <= left && r >= right;
            if fits || unobstructed {
                let x = if left_side { l } else { r - width };
                let rect = Rect::new(sanitize(x), sanitize(y), width.max(0.0), height.max(0.0));
                self.floats.push(PlacedFloat {
                    left: left_side,
                    rect,
                });
                return (rect.x, rect.y);
            }
            match self.next_bottom(y) {
                Some(b) => y = b,
                None => break,
            }
        }
        let x = if left_side { left } else { right - width };
        let rect = Rect::new(sanitize(x), sanitize(y), width.max(0.0), height.max(0.0));
        self.floats.push(PlacedFloat {
            left: left_side,
            rect,
        });
        (rect.x, rect.y)
    }
}

impl Ctx<'_> {
    /// The current formatting context's floats.
    pub(crate) fn floats(&self) -> &FloatContext {
        self.float_contexts
            .last()
            .expect("a root formatting context")
    }

    pub(crate) fn floats_mut(&mut self) -> &mut FloatContext {
        self.float_contexts
            .last_mut()
            .expect("a root formatting context")
    }

    /// Start a new block formatting context for a box whose content box
    /// is the coordinate origin; returns what to restore afterwards.
    pub(crate) fn enter_bfc(&mut self) -> ((f32, f32), usize) {
        self.float_contexts.push(FloatContext::default());
        let saved = (self.float_origin, self.float_contexts.len() - 1);
        self.float_origin = (0.0, 0.0);
        saved
    }

    /// End the context started by [`Ctx::enter_bfc`]; returns the bottom
    /// of its lowest float (relative to its content box), which its auto
    /// height must include (§10.6.7).
    pub(crate) fn leave_bfc(&mut self, saved: ((f32, f32), usize)) -> Option<f32> {
        let (origin, depth) = saved;
        let bottom = self
            .float_contexts
            .get(depth)
            .and_then(FloatContext::bottom);
        self.float_contexts.truncate(depth.max(1));
        self.float_origin = origin;
        bottom
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_stack_and_wrap() {
        let mut c = FloatContext::default();
        let cb = (0.0, 100.0);
        assert_eq!(
            c.place(Float::Left, 40.0, 10.0, 0.0, cb, Clear::None),
            (0.0, 0.0)
        );
        assert_eq!(
            c.place(Float::Left, 40.0, 20.0, 0.0, cb, Clear::None),
            (40.0, 0.0)
        );
        assert_eq!(
            c.place(Float::Right, 20.0, 10.0, 0.0, cb, Clear::None),
            (80.0, 0.0)
        );
        // No room beside them (a left float can't go left of an earlier
        // one it overlaps): below the second one.
        assert_eq!(
            c.place(Float::Left, 40.0, 5.0, 0.0, cb, Clear::None),
            (0.0, 20.0)
        );
        assert_eq!(c.band(0.0, 5.0, 0.0, 100.0), (80.0, 80.0), "no room left");
        assert_eq!(c.band(12.0, 2.0, 0.0, 100.0), (80.0, 100.0));
        assert_eq!(c.clear_y(Clear::Right), Some(10.0));
        assert_eq!(c.clear_y(Clear::Both), Some(25.0));
        assert_eq!(c.clear_y(Clear::None), None);
    }

    #[test]
    fn floats_never_go_above_earlier_ones_and_respect_clear() {
        let mut c = FloatContext::default();
        let cb = (0.0, 100.0);
        c.place(Float::Left, 10.0, 50.0, 30.0, cb, Clear::None);
        assert_eq!(
            c.place(Float::Right, 10.0, 10.0, 0.0, cb, Clear::None),
            (90.0, 30.0)
        );
        assert_eq!(
            c.place(Float::Right, 10.0, 10.0, 0.0, cb, Clear::Left),
            (90.0, 80.0)
        );
    }

    #[test]
    fn too_wide_floats_still_place() {
        let mut c = FloatContext::default();
        assert_eq!(
            c.place(Float::Left, 500.0, 10.0, 0.0, (0.0, 100.0), Clear::None),
            (0.0, 0.0)
        );
        assert_eq!(
            c.place(Float::Left, 500.0, 10.0, 0.0, (0.0, 100.0), Clear::None),
            (0.0, 10.0)
        );
    }
}
