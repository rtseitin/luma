//! Applying `@keyframes` animations and transitions to computed styles at
//! a moment of a [`Timeline`]; see the `animation` module for the model.
//!
//! Keyframes are interpolated property by property: for each property,
//! only the keyframes that set it count, with the element's own value at
//! 0% and 100% when no keyframe there does (CSS Animations 1 §3.3). Each
//! keyframe is computed against the element's style, so relative units
//! and `var()` resolve as they would on the element.

use std::collections::HashMap;
use std::sync::Arc;

use luma_css::KeyframesRule;

use crate::animation::{
    Easing, Running, Timeline, interpolate, is_animation_longhand, is_interpolable, nth, phase,
};
use crate::cascade::{
    Decl, Units, compute_from, copy_longhand, longhand_at, parse_decls, same_longhand,
    substitute_vars,
};
use crate::computed::ComputedStyle;
use crate::properties::{Longhand, Value, shorthand_longhands};

/// One keyframe offset with everything set there.
struct KeyFrame {
    offset: f32,
    decls: Vec<Decl>,
    /// `animation-timing-function` set in the keyframe: the easing
    /// towards the next keyframe.
    easing: Option<Easing>,
    /// The longhands it sets.
    props: Vec<Longhand>,
}

/// A `@keyframes` rule, ready to apply.
pub(crate) struct Keyframes {
    /// By ascending offset; blocks at the same offset merged.
    frames: Vec<KeyFrame>,
    /// Every longhand some keyframe sets.
    props: Vec<Longhand>,
}

impl std::fmt::Debug for Keyframes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keyframes")
            .field("frames", &self.frames.len())
            .finish_non_exhaustive()
    }
}

impl Keyframes {
    pub(crate) fn new(rule: &KeyframesRule) -> Self {
        let mut frames: Vec<KeyFrame> = Vec::new();
        for block in &rule.frames {
            // `!important` declarations in keyframes are ignored.
            let decls: Vec<Decl> = block
                .declarations
                .iter()
                .filter(|d| !d.important)
                .flat_map(parse_decls)
                .collect();
            for &offset in &block.offsets {
                let i = match frames.iter().position(|f| f.offset == offset) {
                    Some(i) => i,
                    None => {
                        frames.push(KeyFrame {
                            offset,
                            decls: Vec::new(),
                            easing: None,
                            props: Vec::new(),
                        });
                        frames.len() - 1
                    }
                };
                let frame = &mut frames[i];
                for d in &decls {
                    let Decl::Longhand(pd) = d else {
                        continue;
                    };
                    if pd.longhand == Longhand::AnimationTimingFunction {
                        if let Value::Easings(e) = &pd.value {
                            frame.easing = e.first().cloned();
                        }
                        continue;
                    }
                    if is_animation_longhand(pd.longhand) {
                        continue;
                    }
                    frame.decls.push(Decl::Longhand(pd.clone()));
                    if !frame.props.contains(&pd.longhand) {
                        frame.props.push(pd.longhand);
                    }
                }
            }
        }
        frames.sort_by(|a, b| a.offset.total_cmp(&b.offset));
        let mut props: Vec<Longhand> = Vec::new();
        for f in &frames {
            for &p in &f.props {
                if !props.contains(&p) {
                    props.push(p);
                }
            }
        }
        Self { frames, props }
    }
}

/// What computing a keyframe's style needs about the element.
pub(crate) struct Frame<'a> {
    pub(crate) keyframes: &'a HashMap<String, Arc<Keyframes>>,
    pub(crate) parent: &'a ComputedStyle,
    pub(crate) is_root: bool,
    pub(crate) root_font_size: f32,
    pub(crate) units: Units,
}

impl Frame<'_> {
    /// The element's style with keyframe `f`'s declarations applied.
    fn keyframe_style(&self, base: &ComputedStyle, f: &KeyFrame) -> ComputedStyle {
        let mut specified: [Option<&Value>; Longhand::COUNT] = [None; Longhand::COUNT];
        for d in &f.decls {
            if let Decl::Longhand(pd) = d {
                specified[pd.longhand.index()] = Some(&pd.value);
            }
        }
        let substituted = substitute_vars(&specified, &base.custom);
        for (lh, value) in &substituted {
            specified[lh.index()] = Some(value);
        }
        compute_from(
            base.clone(),
            &specified,
            self.parent,
            self.is_root,
            self.root_font_size,
            self.units,
        )
    }

    /// Apply `base`'s running animations at `timeline.time`.
    pub(crate) fn animate(
        &self,
        base: Arc<ComputedStyle>,
        timeline: &mut Timeline,
    ) -> Arc<ComputedStyle> {
        let a = base.animation.clone();
        if !a.has_animations() {
            return base;
        }
        let mut out: Option<ComputedStyle> = None;
        for (i, name) in a.names.iter().enumerate() {
            let Some(kf) = name.as_ref().and_then(|n| self.keyframes.get(&**n)) else {
                continue;
            };
            let ph = phase(&a, i, timeline.time);
            timeline.moving |= ph.running;
            let Some(p) = ph.progress else {
                continue;
            };
            let easing = nth(&a.easings, i, Easing::EASE);
            let result = out.get_or_insert_with(|| (*base).clone());
            let mut styles: Vec<Option<ComputedStyle>> = Vec::new();
            styles.resize_with(kf.frames.len(), || None);
            for &lh in &kf.props {
                // The keyframes for this property, with the element's own
                // value at the ends when no keyframe is there.
                let mut stops: Vec<(f32, Option<usize>)> = kf
                    .frames
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| f.props.contains(&lh))
                    .map(|(k, f)| (f.offset, Some(k)))
                    .collect();
                if stops.first().is_none_or(|s| s.0 > 0.0) {
                    stops.insert(0, (0.0, None));
                }
                if stops.last().is_none_or(|s| s.0 < 1.0) {
                    stops.push((1.0, None));
                }
                let j = stops
                    .iter()
                    .position(|s| s.0 > p)
                    .unwrap_or(stops.len() - 1)
                    .max(1);
                let ((o0, k0), (o1, k1)) = (stops[j - 1], stops[j]);
                let local = if o1 > o0 {
                    ((p - o0) / (o1 - o0)).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let seg_easing = k0
                    .and_then(|k| kf.frames[k].easing.clone())
                    .unwrap_or_else(|| easing.clone());
                let t = seg_easing.apply(local);
                for k in [k0, k1].into_iter().flatten() {
                    if styles[k].is_none() {
                        styles[k] = Some(self.keyframe_style(&base, &kf.frames[k]));
                    }
                }
                let style_of = |k: Option<usize>| match k {
                    Some(k) => styles[k].as_ref().unwrap_or(&base),
                    None => &base,
                };
                let (from, to) = (style_of(k0), style_of(k1));
                if !interpolate(result, from, to, lh, t) {
                    copy_longhand(result, if t < 0.5 { from } else { to }, lh);
                }
            }
        }
        out.map_or(base, Arc::new)
    }

    /// Start, retarget and apply the transitions of node `id`, whose
    /// newly computed style (with animations) is `after` and whose style
    /// without animations is `base`.
    pub(crate) fn transition(
        &self,
        id: usize,
        after: Arc<ComputedStyle>,
        base: Option<&Arc<ComputedStyle>>,
        timeline: &mut Timeline,
    ) -> Arc<ComputedStyle> {
        let time = timeline.time;
        let before = timeline.previous.get(id).cloned().flatten();
        let a = &after.animation;
        // The transitioned properties and their timing (later entries
        // win).
        let mut spec: Vec<(Longhand, f32, f32, Easing)> = Vec::new();
        if a.has_transitions() {
            for (i, name) in a.transition_properties.iter().enumerate() {
                let Some(name) = name else {
                    continue;
                };
                let duration = nth(&a.transition_durations, i, 0.0).max(0.0);
                let delay = nth(&a.transition_delays, i, 0.0);
                let easing = nth(&a.transition_easings, i, Easing::EASE);
                let longhands: Vec<Longhand> = if &**name == "all" {
                    (0..Longhand::COUNT)
                        .map(longhand_at)
                        .filter(|&l| is_interpolable(l))
                        .collect()
                } else if let Some(l) = Longhand::from_css_name(name) {
                    vec![l]
                } else {
                    shorthand_longhands(name)
                        .map(<[_]>::to_vec)
                        .unwrap_or_default()
                };
                for l in longhands {
                    spec.retain(|s| s.0 != l);
                    if duration + delay > 0.0 && is_interpolable(l) {
                        spec.push((l, duration, delay, easing.clone()));
                    }
                }
            }
        }
        let mut running = timeline.transitions.remove(&id).unwrap_or_default();
        running.retain(|(l, _)| spec.iter().any(|s| s.0 == *l));
        if let (Some(before), Some(base)) = (&before, base) {
            for (lh, duration, delay, easing) in &spec {
                let current = running.iter().position(|(l, _)| l == lh);
                let target_changed = match current {
                    Some(k) => !same_longhand(&running[k].1.to, base, *lh),
                    None => !same_longhand(before, base, *lh),
                };
                if !target_changed {
                    continue;
                }
                // Start from where the property is now: mid-transition,
                // or its previous value.
                let from = match current {
                    Some(k) => {
                        let r = &running[k].1;
                        let mut now = (*r.from).clone();
                        let t = progress(r, time);
                        if !interpolate(&mut now, &r.from, &r.to, *lh, t) {
                            copy_longhand(&mut now, if t < 0.5 { &r.from } else { &r.to }, *lh);
                        }
                        running.remove(k);
                        Arc::new(now)
                    }
                    None => before.clone(),
                };
                // Values that can't be interpolated jump.
                let mut probe = (*from).clone();
                if !interpolate(&mut probe, &from, base, *lh, 0.5) {
                    continue;
                }
                running.push((
                    *lh,
                    Running {
                        from,
                        to: base.clone(),
                        start: time + delay,
                        duration: *duration,
                        easing: easing.clone(),
                    },
                ));
            }
        }
        running.retain(|(_, r)| time < r.start + r.duration);
        if running.is_empty() {
            return after;
        }
        timeline.moving = true;
        let mut out = (*after).clone();
        for (lh, r) in &running {
            let t = progress(r, time);
            if !interpolate(&mut out, &r.from, &r.to, *lh, t) {
                copy_longhand(&mut out, if t < 0.5 { &r.from } else { &r.to }, *lh);
            }
        }
        timeline.transitions.insert(id, running);
        Arc::new(out)
    }
}

/// The eased progress of transition `r` at `time`.
fn progress(r: &Running, time: f32) -> f32 {
    if time <= r.start {
        return r.easing.apply(0.0);
    }
    let p = if r.duration > 0.0 {
        ((time - r.start) / r.duration).min(1.0)
    } else {
        1.0
    };
    r.easing.apply(p)
}
