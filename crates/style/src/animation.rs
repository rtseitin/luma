//! Animations and transitions: the `animation-*` and `transition-*`
//! properties ([CSS Animations 1][anim], [CSS Transitions 1][trans]),
//! timing functions ([CSS Easing 1][easing]), and interpolation of
//! computed values.
//!
//! [anim]: https://www.w3.org/TR/css-animations-1/
//! [trans]: https://www.w3.org/TR/css-transitions-1/
//! [easing]: https://www.w3.org/TR/css-easing-1/
//!
//! Styles are computed at a moment of a [`Timeline`]: each running
//! animation applies the values its keyframes give at that time, and each
//! transition the value between its start and end. A static render uses
//! time 0. Between restyles the timeline remembers the previous styles,
//! so that a changed value of a transitioned property starts a
//! transition.
//!
//! Interpolable values: lengths and percentages (mixed ones through
//! `calc()`), numbers, colours (premultiplied), transforms (function by
//! function when the lists match, else by matrix), shadows with matching
//! lists, radii, `visibility`, and integer `z-index`. Everything else
//! flips halfway (discrete), and only interpolable properties
//! transition.

use std::collections::HashMap;
use std::sync::Arc;

use luma_css::{ComponentValue, Token};

use crate::computed::{Color, ComputedStyle, LengthPct, LineHeight, MaxSize, Size, Visibility};
use crate::properties::{Longhand, PropertyDeclaration, Value};
use crate::transform::{Affine, TransformFn};
use crate::visual::{Radius, Shadow};

/// A timing function.
#[derive(Debug, Clone, PartialEq)]
pub enum Easing {
    /// `linear`
    Linear,
    /// `cubic-bezier(x1, y1, x2, y2)`; `ease` and friends.
    CubicBezier(f32, f32, f32, f32),
    /// `steps(n, position)`.
    Steps(u32, StepPosition),
    /// `linear(...)`: `(input, output)` points, ascending input.
    Points(Arc<Vec<(f32, f32)>>),
}

/// Where `steps()` jumps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepPosition {
    /// `jump-start` / `start`
    Start,
    /// `jump-end` / `end`
    End,
    /// `jump-none`
    None,
    /// `jump-both`
    Both,
}

impl Easing {
    /// `ease`
    pub const EASE: Easing = Easing::CubicBezier(0.25, 0.1, 0.25, 1.0);

    /// The output progress for input progress `p`.
    pub fn apply(&self, p: f32) -> f32 {
        let p = if p.is_finite() { p } else { 0.0 };
        match self {
            Easing::Linear => p,
            Easing::CubicBezier(x1, y1, x2, y2) => cubic_bezier(*x1, *y1, *x2, *y2, p),
            Easing::Steps(n, pos) => {
                let n = (*n).max(1) as f32;
                let mut step = (p * n).floor();
                if matches!(pos, StepPosition::Start | StepPosition::Both) {
                    step += 1.0;
                }
                let jumps = match pos {
                    StepPosition::Start | StepPosition::End => n,
                    StepPosition::None => (n - 1.0).max(1.0),
                    StepPosition::Both => n + 1.0,
                };
                if p >= 0.0 && step < 0.0 {
                    step = 0.0;
                }
                if p <= 1.0 && step > jumps {
                    step = jumps;
                }
                step / jumps
            }
            Easing::Points(points) => {
                let Some(&(first_in, first_out)) = points.first() else {
                    return p;
                };
                if p <= first_in {
                    return first_out;
                }
                for w in points.windows(2) {
                    let ((a, va), (b, vb)) = (w[0], w[1]);
                    if p <= b {
                        return if b > a {
                            va + (vb - va) * (p - a) / (b - a)
                        } else {
                            vb
                        };
                    }
                }
                points.last().map_or(p, |l| l.1)
            }
        }
    }
}

/// The y of the cubic Bézier through (0,0), (x1,y1), (x2,y2), (1,1) at x.
fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    if x <= 0.0 {
        // Extrapolate along the start tangent.
        return if x1 > 0.0 {
            y1 / x1 * x
        } else if x2 > 0.0 {
            y2 / x2 * x
        } else {
            0.0
        };
    }
    if x >= 1.0 {
        return if x2 < 1.0 {
            1.0 + (y2 - 1.0) / (x2 - 1.0) * (x - 1.0)
        } else if x1 < 1.0 {
            1.0 + (y1 - 1.0) / (x1 - 1.0) * (x - 1.0)
        } else {
            1.0
        };
    }
    let coord = |t: f32, a: f32, b: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    // Bisection on the parameter: x(t) is monotonic for x1, x2 in 0..=1.
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    let mut t = x;
    for _ in 0..40 {
        let cx = coord(t, x1, x2);
        if (cx - x).abs() < 1e-6 {
            break;
        }
        if cx < x {
            lo = t;
        } else {
            hi = t;
        }
        t = (lo + hi) / 2.0;
    }
    coord(t, y1, y2)
}

/// `animation-direction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationDirection {
    /// `normal`
    Normal,
    /// `reverse`
    Reverse,
    /// `alternate`
    Alternate,
    /// `alternate-reverse`
    AlternateReverse,
}

/// `animation-fill-mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillMode {
    /// `none`
    None,
    /// `forwards`
    Forwards,
    /// `backwards`
    Backwards,
    /// `both`
    Both,
}

/// The computed `animation-*` and `transition-*` lists of an element.
/// Lists other than the names repeat to match them.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationStyle {
    /// `animation-name`; `None` for `none`.
    pub names: Vec<Option<Arc<str>>>,
    /// `animation-duration`, in seconds.
    pub durations: Vec<f32>,
    /// `animation-timing-function`
    pub easings: Vec<Easing>,
    /// `animation-delay`, in seconds.
    pub delays: Vec<f32>,
    /// `animation-iteration-count` (`infinite` is infinity).
    pub iterations: Vec<f32>,
    /// `animation-direction`
    pub directions: Vec<AnimationDirection>,
    /// `animation-fill-mode`
    pub fill_modes: Vec<FillMode>,
    /// `animation-play-state`: whether paused.
    pub paused: Vec<bool>,
    /// `transition-property`: names as written (lowercase), `all`, or
    /// `None` for `none`.
    pub transition_properties: Vec<Option<Arc<str>>>,
    /// `transition-duration`, in seconds.
    pub transition_durations: Vec<f32>,
    /// `transition-timing-function`
    pub transition_easings: Vec<Easing>,
    /// `transition-delay`, in seconds.
    pub transition_delays: Vec<f32>,
}

impl Default for AnimationStyle {
    fn default() -> Self {
        Self {
            names: vec![None],
            durations: vec![0.0],
            easings: vec![Easing::EASE],
            delays: vec![0.0],
            iterations: vec![1.0],
            directions: vec![AnimationDirection::Normal],
            fill_modes: vec![FillMode::None],
            paused: vec![false],
            transition_properties: vec![Some("all".into())],
            transition_durations: vec![0.0],
            transition_easings: vec![Easing::EASE],
            transition_delays: vec![0.0],
        }
    }
}

impl AnimationStyle {
    /// Whether any animation is named.
    pub fn has_animations(&self) -> bool {
        self.names.iter().any(Option::is_some)
    }

    /// Whether any transition can run (some duration or delay).
    pub fn has_transitions(&self) -> bool {
        self.transition_durations
            .iter()
            .chain(&self.transition_delays)
            .any(|&t| t != 0.0)
            && self.transition_properties.iter().any(Option::is_some)
    }
}

/// The `i`th item of a list that repeats to fill.
pub(crate) fn nth<T: Clone>(list: &[T], i: usize, default: T) -> T {
    if list.is_empty() {
        default
    } else {
        list[i % list.len()].clone()
    }
}

// ----- parsing ----------------------------------------------------------------

/// Split a value at top-level commas, dropping whitespace.
fn items(v: &[ComponentValue]) -> Vec<Vec<&ComponentValue>> {
    v.split(|cv| matches!(cv, ComponentValue::Token(Token::Comma)))
        .map(|part| part.iter().filter(|cv| !cv.is_whitespace()).collect())
        .collect()
}

fn ident(cv: &ComponentValue) -> Option<String> {
    match cv {
        ComponentValue::Token(Token::Ident(s)) => Some(s.to_ascii_lowercase()),
        _ => None,
    }
}

/// A `<time>` in seconds.
fn time(cv: &ComponentValue) -> Option<f32> {
    match cv {
        ComponentValue::Token(Token::Dimension { value, unit, .. }) => {
            let s = match unit.to_ascii_lowercase().as_str() {
                "s" => *value,
                "ms" => value / 1000.0,
                _ => return None,
            };
            s.is_finite().then_some(s)
        }
        _ => None,
    }
}

fn number(cv: &ComponentValue) -> Option<f32> {
    match cv {
        ComponentValue::Token(Token::Number { value, .. }) if value.is_finite() => Some(*value),
        _ => None,
    }
}

/// A `<easing-function>`.
fn easing(cv: &ComponentValue) -> Option<Easing> {
    if let Some(k) = ident(cv) {
        return Some(match k.as_str() {
            "linear" => Easing::Linear,
            "ease" => Easing::EASE,
            "ease-in" => Easing::CubicBezier(0.42, 0.0, 1.0, 1.0),
            "ease-out" => Easing::CubicBezier(0.0, 0.0, 0.58, 1.0),
            "ease-in-out" => Easing::CubicBezier(0.42, 0.0, 0.58, 1.0),
            "step-start" => Easing::Steps(1, StepPosition::Start),
            "step-end" => Easing::Steps(1, StepPosition::End),
            _ => return None,
        });
    }
    let ComponentValue::Function { name, args } = cv else {
        return None;
    };
    let groups = items(args);
    match name.to_ascii_lowercase().as_str() {
        "cubic-bezier" => {
            let v: Vec<f32> = groups
                .iter()
                .map(|g| match g.as_slice() {
                    [x] => number(x),
                    _ => None,
                })
                .collect::<Option<_>>()?;
            let [x1, y1, x2, y2] = v[..] else {
                return None;
            };
            ((0.0..=1.0).contains(&x1) && (0.0..=1.0).contains(&x2))
                .then_some(Easing::CubicBezier(x1, y1, x2, y2))
        }
        "steps" => {
            let n = match groups.first()?.as_slice() {
                [
                    ComponentValue::Token(Token::Number {
                        value,
                        is_integer: true,
                    }),
                ] if *value >= 1.0 => (*value).min(1.0e6) as u32,
                _ => return None,
            };
            let pos = match groups.get(1).map(|g| g.as_slice()) {
                None => StepPosition::End,
                Some([k]) => match ident(k)?.as_str() {
                    "jump-start" | "start" => StepPosition::Start,
                    "jump-end" | "end" => StepPosition::End,
                    "jump-none" => StepPosition::None,
                    "jump-both" => StepPosition::Both,
                    _ => return None,
                },
                _ => return None,
            };
            if groups.len() > 2 || (pos == StepPosition::None && n < 2) {
                return None;
            }
            Some(Easing::Steps(n, pos))
        }
        "linear" => {
            // `linear(0, 0.25 75%, 1)`: outputs with optional input
            // percentages; missing inputs are spread evenly.
            let mut points: Vec<(Option<f32>, f32)> = Vec::new();
            for g in &groups {
                let mut out = None;
                let mut ins = Vec::new();
                for cv in g {
                    match cv {
                        ComponentValue::Token(Token::Percentage(p)) => ins.push(p / 100.0),
                        _ => out = Some(number(cv)?),
                    }
                }
                let out = out?;
                match ins.as_slice() {
                    [] => points.push((None, out)),
                    [a] => points.push((Some(*a), out)),
                    [a, b] => {
                        points.push((Some(*a), out));
                        points.push((Some(*b), out));
                    }
                    _ => return None,
                }
            }
            if points.len() < 2 {
                return None;
            }
            let n = points.len();
            if points[0].0.is_none() {
                points[0].0 = Some(0.0);
            }
            if points[n - 1].0.is_none() {
                points[n - 1].0 = Some(1.0);
            }
            // Inputs never go backwards; runs without one are spread.
            let mut resolved: Vec<(f32, f32)> = Vec::with_capacity(n);
            let mut i = 0;
            let mut last = 0.0f32;
            while i < n {
                if let Some(x) = points[i].0 {
                    last = last.max(x);
                    resolved.push((last, points[i].1));
                    i += 1;
                    continue;
                }
                let j = (i..n).find(|&j| points[j].0.is_some()).unwrap_or(n - 1);
                let end = points[j].0.unwrap_or(1.0).max(last);
                let steps = (j - i + 1) as f32;
                for (k, p) in points[i..j].iter().enumerate() {
                    resolved.push((last + (end - last) * (k + 1) as f32 / steps, p.1));
                }
                i = j;
            }
            Some(Easing::Points(Arc::new(resolved)))
        }
        _ => None,
    }
}

/// Parse an `animation-*` or `transition-*` longhand.
pub(crate) fn parse_longhand(lh: Longhand, v: &[ComponentValue]) -> Option<Value> {
    use Longhand as L;
    let lists = items(v);
    Some(match lh {
        L::AnimationName => Value::Names(Arc::new(
            lists
                .iter()
                .map(|g| match single(g)? {
                    ComponentValue::Token(Token::Ident(n)) if n.eq_ignore_ascii_case("none") => {
                        Some(None)
                    }
                    ComponentValue::Token(Token::Ident(n)) => Some(Some(Arc::from(n.as_str()))),
                    ComponentValue::Token(Token::Str(n)) => Some(Some(Arc::from(n.as_str()))),
                    _ => None,
                })
                .collect::<Option<_>>()?,
        )),
        L::TransitionProperty => {
            let names: Vec<Option<Arc<str>>> = lists
                .iter()
                .map(|g| match ident(single(g)?)?.as_str() {
                    "none" => Some(None),
                    n => Some(Some(Arc::from(n))),
                })
                .collect::<Option<_>>()?;
            // `none` is only valid alone.
            if names.len() > 1 && names.iter().any(Option::is_none) {
                return None;
            }
            Value::Names(Arc::new(names))
        }
        L::AnimationDuration | L::AnimationDelay | L::TransitionDuration | L::TransitionDelay => {
            let negative_ok = matches!(lh, L::AnimationDelay | L::TransitionDelay);
            let v: Vec<f32> = lists
                .iter()
                .map(|g| time(single(g)?).filter(|t| negative_ok || *t >= 0.0))
                .collect::<Option<_>>()?;
            Value::Times(Arc::new(v))
        }
        L::AnimationTimingFunction | L::TransitionTimingFunction => Value::Easings(Arc::new(
            lists
                .iter()
                .map(|g| easing(single(g)?))
                .collect::<Option<_>>()?,
        )),
        L::AnimationIterationCount => Value::Counts(Arc::new(
            lists
                .iter()
                .map(|g| {
                    let cv = single(g)?;
                    if ident(cv).as_deref() == Some("infinite") {
                        return Some(f32::INFINITY);
                    }
                    number(cv).filter(|n| *n >= 0.0)
                })
                .collect::<Option<_>>()?,
        )),
        L::AnimationDirection => Value::Directions(Arc::new(
            lists
                .iter()
                .map(|g| direction(&ident(single(g)?)?))
                .collect::<Option<_>>()?,
        )),
        L::AnimationFillMode => Value::FillModes(Arc::new(
            lists
                .iter()
                .map(|g| fill_mode(&ident(single(g)?)?))
                .collect::<Option<_>>()?,
        )),
        L::AnimationPlayState => Value::PlayStates(Arc::new(
            lists
                .iter()
                .map(|g| match ident(single(g)?)?.as_str() {
                    "running" => Some(false),
                    "paused" => Some(true),
                    _ => None,
                })
                .collect::<Option<_>>()?,
        )),
        _ => return None,
    })
}

/// The only item of a comma-separated group.
fn single<'a>(g: &[&'a ComponentValue]) -> Option<&'a ComponentValue> {
    match g {
        [x] => Some(*x),
        _ => None,
    }
}

fn direction(k: &str) -> Option<AnimationDirection> {
    Some(match k {
        "normal" => AnimationDirection::Normal,
        "reverse" => AnimationDirection::Reverse,
        "alternate" => AnimationDirection::Alternate,
        "alternate-reverse" => AnimationDirection::AlternateReverse,
        _ => return None,
    })
}

fn fill_mode(k: &str) -> Option<FillMode> {
    Some(match k {
        "none" => FillMode::None,
        "forwards" => FillMode::Forwards,
        "backwards" => FillMode::Backwards,
        "both" => FillMode::Both,
        _ => return None,
    })
}

/// Expand the `animation` shorthand: per comma-separated item, times are
/// the duration then the delay; keywords fill the other longhands in any
/// order; the remaining identifier (or string) is the name.
pub(crate) fn expand_animation(v: &[ComponentValue]) -> Vec<PropertyDeclaration> {
    let mut names = Vec::new();
    let mut durations = Vec::new();
    let mut easings = Vec::new();
    let mut delays = Vec::new();
    let mut counts = Vec::new();
    let mut directions = Vec::new();
    let mut fills = Vec::new();
    let mut states = Vec::new();
    for item in items(v) {
        let (mut name, mut dur, mut ease, mut delay, mut count, mut dir, mut fill, mut state) =
            (None, None, None, None, None, None, None, None);
        for cv in item {
            if let Some(t) = time(cv) {
                if dur.is_none() {
                    if t < 0.0 {
                        return Vec::new();
                    }
                    dur = Some(t);
                } else if delay.is_none() {
                    delay = Some(t);
                } else {
                    return Vec::new();
                }
                continue;
            }
            if ease.is_none()
                && let Some(e) = easing(cv)
            {
                ease = Some(e);
                continue;
            }
            if count.is_none() {
                if let Some(n) = number(cv).filter(|n| *n >= 0.0) {
                    count = Some(n);
                    continue;
                }
                if ident(cv).as_deref() == Some("infinite") {
                    count = Some(f32::INFINITY);
                    continue;
                }
            }
            let k = ident(cv);
            if dir.is_none()
                && let Some(d) = k.as_deref().and_then(direction)
            {
                dir = Some(d);
                continue;
            }
            if fill.is_none()
                && let Some(f) = k
                    .as_deref()
                    .and_then(fill_mode)
                    .filter(|f| *f != FillMode::None)
            {
                fill = Some(f);
                continue;
            }
            if state.is_none() {
                match k.as_deref() {
                    Some("running") => {
                        state = Some(false);
                        continue;
                    }
                    Some("paused") => {
                        state = Some(true);
                        continue;
                    }
                    _ => {}
                }
            }
            if name.is_none() {
                match cv {
                    ComponentValue::Token(Token::Ident(n)) if n.eq_ignore_ascii_case("none") => {
                        name = Some(None);
                    }
                    ComponentValue::Token(Token::Ident(n)) => {
                        name = Some(Some(Arc::from(n.as_str())));
                    }
                    ComponentValue::Token(Token::Str(n)) => {
                        name = Some(Some(Arc::from(n.as_str())));
                    }
                    _ => return Vec::new(),
                }
                continue;
            }
            return Vec::new();
        }
        names.push(name.unwrap_or(None));
        durations.push(dur.unwrap_or(0.0));
        easings.push(ease.unwrap_or(Easing::EASE));
        delays.push(delay.unwrap_or(0.0));
        counts.push(count.unwrap_or(1.0));
        directions.push(dir.unwrap_or(AnimationDirection::Normal));
        fills.push(fill.unwrap_or(FillMode::None));
        states.push(state.unwrap_or(false));
    }
    use Longhand as L;
    vec![
        decl(L::AnimationName, Value::Names(Arc::new(names))),
        decl(L::AnimationDuration, Value::Times(Arc::new(durations))),
        decl(
            L::AnimationTimingFunction,
            Value::Easings(Arc::new(easings)),
        ),
        decl(L::AnimationDelay, Value::Times(Arc::new(delays))),
        decl(L::AnimationIterationCount, Value::Counts(Arc::new(counts))),
        decl(
            L::AnimationDirection,
            Value::Directions(Arc::new(directions)),
        ),
        decl(L::AnimationFillMode, Value::FillModes(Arc::new(fills))),
        decl(L::AnimationPlayState, Value::PlayStates(Arc::new(states))),
    ]
}

/// Expand the `transition` shorthand: per item, a property name, then
/// the duration and delay, and an easing, in any order.
pub(crate) fn expand_transition(v: &[ComponentValue]) -> Vec<PropertyDeclaration> {
    let mut props = Vec::new();
    let mut durations = Vec::new();
    let mut easings = Vec::new();
    let mut delays = Vec::new();
    let all = items(v);
    let many = all.len() > 1;
    for item in all {
        let (mut prop, mut dur, mut ease, mut delay) = (None, None, None, None);
        for cv in item {
            if let Some(t) = time(cv) {
                if dur.is_none() {
                    if t < 0.0 {
                        return Vec::new();
                    }
                    dur = Some(t);
                } else if delay.is_none() {
                    delay = Some(t);
                } else {
                    return Vec::new();
                }
                continue;
            }
            if ease.is_none()
                && let Some(e) = easing(cv)
            {
                ease = Some(e);
                continue;
            }
            if prop.is_none()
                && let Some(k) = ident(cv)
            {
                if k == "none" && many {
                    return Vec::new();
                }
                prop = Some(if k == "none" {
                    None
                } else {
                    Some(Arc::from(k.as_str()))
                });
                continue;
            }
            return Vec::new();
        }
        props.push(prop.unwrap_or(Some(Arc::from("all"))));
        durations.push(dur.unwrap_or(0.0));
        easings.push(ease.unwrap_or(Easing::EASE));
        delays.push(delay.unwrap_or(0.0));
    }
    use Longhand as L;
    vec![
        decl(L::TransitionProperty, Value::Names(Arc::new(props))),
        decl(L::TransitionDuration, Value::Times(Arc::new(durations))),
        decl(
            L::TransitionTimingFunction,
            Value::Easings(Arc::new(easings)),
        ),
        decl(L::TransitionDelay, Value::Times(Arc::new(delays))),
    ]
}

fn decl(longhand: Longhand, value: Value) -> PropertyDeclaration {
    PropertyDeclaration { longhand, value }
}

/// Store a parsed list in the computed style.
pub(crate) fn apply(cs: &mut ComputedStyle, lh: Longhand, v: &Value) {
    use Longhand as L;
    let a = Arc::make_mut(&mut cs.animation);
    match (lh, v) {
        (L::AnimationName, Value::Names(n)) => a.names = n.to_vec(),
        (L::AnimationDuration, Value::Times(t)) => a.durations = t.to_vec(),
        (L::AnimationTimingFunction, Value::Easings(e)) => a.easings = e.to_vec(),
        (L::AnimationDelay, Value::Times(t)) => a.delays = t.to_vec(),
        (L::AnimationIterationCount, Value::Counts(c)) => a.iterations = c.to_vec(),
        (L::AnimationDirection, Value::Directions(d)) => a.directions = d.to_vec(),
        (L::AnimationFillMode, Value::FillModes(f)) => a.fill_modes = f.to_vec(),
        (L::AnimationPlayState, Value::PlayStates(p)) => a.paused = p.to_vec(),
        (L::TransitionProperty, Value::Names(n)) => a.transition_properties = n.to_vec(),
        (L::TransitionDuration, Value::Times(t)) => a.transition_durations = t.to_vec(),
        (L::TransitionTimingFunction, Value::Easings(e)) => a.transition_easings = e.to_vec(),
        (L::TransitionDelay, Value::Times(t)) => a.transition_delays = t.to_vec(),
        _ => {}
    }
}

/// Copy one `animation-*`/`transition-*` longhand.
pub(crate) fn copy(dst: &mut ComputedStyle, src: &ComputedStyle, lh: Longhand) {
    use Longhand as L;
    let s = &src.animation;
    let d = Arc::make_mut(&mut dst.animation);
    match lh {
        L::AnimationName => d.names.clone_from(&s.names),
        L::AnimationDuration => d.durations.clone_from(&s.durations),
        L::AnimationTimingFunction => d.easings.clone_from(&s.easings),
        L::AnimationDelay => d.delays.clone_from(&s.delays),
        L::AnimationIterationCount => d.iterations.clone_from(&s.iterations),
        L::AnimationDirection => d.directions.clone_from(&s.directions),
        L::AnimationFillMode => d.fill_modes.clone_from(&s.fill_modes),
        L::AnimationPlayState => d.paused.clone_from(&s.paused),
        L::TransitionProperty => d.transition_properties.clone_from(&s.transition_properties),
        L::TransitionDuration => d.transition_durations.clone_from(&s.transition_durations),
        L::TransitionTimingFunction => d.transition_easings.clone_from(&s.transition_easings),
        L::TransitionDelay => d.transition_delays.clone_from(&s.transition_delays),
        _ => {}
    }
}

/// Whether `lh` is one of the `animation-*`/`transition-*` longhands,
/// which keyframes can't set.
pub(crate) fn is_animation_longhand(lh: Longhand) -> bool {
    use Longhand as L;
    matches!(
        lh,
        L::AnimationName
            | L::AnimationDuration
            | L::AnimationTimingFunction
            | L::AnimationDelay
            | L::AnimationIterationCount
            | L::AnimationDirection
            | L::AnimationFillMode
            | L::AnimationPlayState
            | L::TransitionProperty
            | L::TransitionDuration
            | L::TransitionTimingFunction
            | L::TransitionDelay
    )
}

// ----- timing -----------------------------------------------------------------

/// One animation's place at a moment: the progress through its
/// keyframes, or `None` when it has no effect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Phase {
    pub(crate) progress: Option<f32>,
    /// Whether it will still change after this moment.
    pub(crate) running: bool,
}

/// Where animation `i` of `a` is at `time` seconds (CSS Animations 1 §3,
/// Web Animations §4.8). A paused animation stays at its start.
pub(crate) fn phase(a: &AnimationStyle, i: usize, time: f32) -> Phase {
    let duration = nth(&a.durations, i, 0.0).max(0.0);
    let delay = nth(&a.delays, i, 0.0);
    let iterations = nth(&a.iterations, i, 1.0).max(0.0);
    let direction = nth(&a.directions, i, AnimationDirection::Normal);
    let fill = nth(&a.fill_modes, i, FillMode::None);
    let paused = nth(&a.paused, i, false);
    let time = if paused {
        time.min(delay.max(0.0))
    } else {
        time
    };
    let active = time - delay;
    let total = duration * iterations;
    let directed = |iteration: f32, frac: f32| {
        let odd = (iteration as u64) % 2 == 1;
        let reverse = match direction {
            AnimationDirection::Normal => false,
            AnimationDirection::Reverse => true,
            AnimationDirection::Alternate => odd,
            AnimationDirection::AlternateReverse => !odd,
        };
        if reverse { 1.0 - frac } else { frac }
    };
    if active < 0.0 {
        let fills = matches!(fill, FillMode::Backwards | FillMode::Both);
        return Phase {
            progress: fills.then(|| directed(0.0, 0.0)),
            running: !paused,
        };
    }
    if active >= total {
        let fills = matches!(fill, FillMode::Forwards | FillMode::Both);
        // The end of the last iteration.
        let (iteration, frac) = if iterations == 0.0 {
            (0.0, 0.0)
        } else if iterations.fract() == 0.0 && iterations.is_finite() {
            (iterations - 1.0, 1.0)
        } else {
            (iterations.floor(), iterations.fract())
        };
        return Phase {
            progress: fills.then(|| directed(iteration, frac)),
            running: false,
        };
    }
    let overall = if duration > 0.0 {
        active / duration
    } else {
        0.0
    };
    let iteration = overall.floor();
    Phase {
        progress: Some(directed(iteration, overall - iteration)),
        running: !paused,
    }
}

// ----- interpolation ----------------------------------------------------------

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// A length-percentage as `(px, percent)`, if it is one of those.
fn parts(l: LengthPct) -> Option<(f32, f32)> {
    match l {
        LengthPct::Px(px) => Some((px, 0.0)),
        LengthPct::Percent(p) => Some((0.0, p)),
        LengthPct::Calc { px, percent } => Some((px, percent)),
        _ => None,
    }
}

fn lerp_lp(a: LengthPct, b: LengthPct, t: f32) -> Option<LengthPct> {
    let (pa, qa) = parts(a)?;
    let (pb, qb) = parts(b)?;
    let (px, pct) = (lerp(pa, pb, t), lerp(qa, qb, t));
    Some(match (a, b) {
        (LengthPct::Px(_), LengthPct::Px(_)) => LengthPct::Px(px),
        (LengthPct::Percent(_), LengthPct::Percent(_)) => LengthPct::Percent(pct),
        _ => LengthPct::Calc { px, percent: pct },
    })
}

fn lerp_size(a: Size, b: Size, t: f32) -> Option<Size> {
    match (a, b) {
        (Size::Length(a), Size::Length(b)) => lerp_lp(a, b, t).map(Size::Length),
        _ => None,
    }
}

fn lerp_max(a: MaxSize, b: MaxSize, t: f32) -> Option<MaxSize> {
    match (a, b) {
        (MaxSize::Length(a), MaxSize::Length(b)) => lerp_lp(a, b, t).map(MaxSize::Length),
        _ => None,
    }
}

/// Colours mix premultiplied by alpha.
fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    let alpha = lerp(a.a as f32, b.a as f32, t);
    if alpha <= 0.0 {
        return Color {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        };
    }
    let ch = |x: u8, y: u8| {
        let v = lerp(x as f32 * a.a as f32, y as f32 * b.a as f32, t) / alpha;
        v.round().clamp(0.0, 255.0) as u8
    };
    Color {
        r: ch(a.r, b.r),
        g: ch(a.g, b.g),
        b: ch(a.b, b.b),
        a: alpha.round().clamp(0.0, 255.0) as u8,
    }
}

fn lerp_radius(a: Radius<LengthPct>, b: Radius<LengthPct>, t: f32) -> Option<Radius<LengthPct>> {
    Some(Radius {
        h: lerp_lp(a.h, b.h, t)?,
        v: lerp_lp(a.v, b.v, t)?,
    })
}

/// The identity function of the same kind as `f` (for `none` against a
/// list).
fn identity_like(f: &TransformFn<LengthPct>) -> TransformFn<LengthPct> {
    match f {
        TransformFn::Translate(..) => {
            TransformFn::Translate(LengthPct::Px(0.0), LengthPct::Px(0.0))
        }
        TransformFn::Scale(..) => TransformFn::Scale(1.0, 1.0),
        TransformFn::Rotate(_) => TransformFn::Rotate(0.0),
        TransformFn::Skew(..) => TransformFn::Skew(0.0, 0.0),
        TransformFn::Matrix(_) => TransformFn::Matrix(Affine::IDENTITY.m),
    }
}

fn lerp_fn(
    a: &TransformFn<LengthPct>,
    b: &TransformFn<LengthPct>,
    t: f32,
) -> Option<TransformFn<LengthPct>> {
    use TransformFn as F;
    Some(match (a, b) {
        (F::Translate(ax, ay), F::Translate(bx, by)) => {
            F::Translate(lerp_lp(*ax, *bx, t)?, lerp_lp(*ay, *by, t)?)
        }
        (F::Scale(ax, ay), F::Scale(bx, by)) => F::Scale(lerp(*ax, *bx, t), lerp(*ay, *by, t)),
        (F::Rotate(x), F::Rotate(y)) => F::Rotate(lerp(*x, *y, t)),
        (F::Skew(ax, ay), F::Skew(bx, by)) => F::Skew(lerp(*ax, *bx, t), lerp(*ay, *by, t)),
        (F::Matrix(x), F::Matrix(y)) => F::Matrix(std::array::from_fn(|i| lerp(x[i], y[i], t))),
        _ => return None,
    })
}

/// Interpolate transform lists: function by function when they match
/// (`none` matching anything), else as matrices of a `w`×`h` box... but
/// with no box size here, percentages in mismatched lists flip halfway.
fn lerp_transforms(
    a: &[TransformFn<LengthPct>],
    b: &[TransformFn<LengthPct>],
    t: f32,
) -> Vec<TransformFn<LengthPct>> {
    let (a, b): (Vec<_>, Vec<_>) = match (a.is_empty(), b.is_empty()) {
        (true, false) => (b.iter().map(identity_like).collect(), b.to_vec()),
        (false, true) => (a.to_vec(), a.iter().map(identity_like).collect()),
        _ => (a.to_vec(), b.to_vec()),
    };
    if a.len() == b.len()
        && let Some(v) = a
            .iter()
            .zip(&b)
            .map(|(x, y)| lerp_fn(x, y, t))
            .collect::<Option<Vec<_>>>()
    {
        return v;
    }
    // Different shapes: blend the matrices (lengths only; a percentage
    // makes the matrix depend on the box, so flip instead).
    let px_only = |l: &[TransformFn<LengthPct>]| {
        l.iter().all(|f| match f {
            TransformFn::Translate(x, y) => {
                matches!(x, LengthPct::Px(_)) && matches!(y, LengthPct::Px(_))
            }
            _ => true,
        })
    };
    if px_only(&a) && px_only(&b) {
        let m = |l: &[TransformFn<LengthPct>]| {
            l.iter()
                .fold(Affine::IDENTITY, |m, f| m.then_apply(&f.matrix(0.0, 0.0)))
        };
        let (ma, mb) = (m(&a), m(&b));
        return vec![TransformFn::Matrix(std::array::from_fn(|i| {
            lerp(ma.m[i], mb.m[i], t)
        }))];
    }
    if t < 0.5 { a } else { b }
}

fn lerp_part(
    a: &Option<TransformFn<LengthPct>>,
    b: &Option<TransformFn<LengthPct>>,
    t: f32,
) -> Option<Option<TransformFn<LengthPct>>> {
    match (a, b) {
        (None, None) => Some(None),
        (Some(x), None) => lerp_fn(x, &identity_like(x), t).map(Some),
        (None, Some(y)) => lerp_fn(&identity_like(y), y, t).map(Some),
        (Some(x), Some(y)) => lerp_fn(x, y, t).map(Some),
    }
}

fn lerp_shadows(
    a: &[Shadow<f32, Color>],
    b: &[Shadow<f32, Color>],
    t: f32,
) -> Option<Vec<Shadow<f32, Color>>> {
    // A missing shadow is a transparent zero one of the same kind.
    let none = |s: &Shadow<f32, Color>| Shadow {
        inset: s.inset,
        x: 0.0,
        y: 0.0,
        blur: 0.0,
        spread: 0.0,
        color: Color {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        },
    };
    let n = a.len().max(b.len());
    (0..n)
        .map(|i| {
            let x = a.get(i).cloned().or_else(|| b.get(i).map(none))?;
            let y = b.get(i).cloned().or_else(|| a.get(i).map(none))?;
            (x.inset == y.inset).then(|| Shadow {
                inset: x.inset,
                x: lerp(x.x, y.x, t),
                y: lerp(x.y, y.y, t),
                blur: lerp(x.blur, y.blur, t).max(0.0),
                spread: lerp(x.spread, y.spread, t),
                color: lerp_color(x.color, y.color, t),
            })
        })
        .collect()
}

/// Set longhand `lh` of `dst` to the value `t` of the way from `a`'s to
/// `b`'s. Returns `false` (and sets nothing) when the values can't be
/// interpolated; the caller then flips discretely.
pub(crate) fn interpolate(
    dst: &mut ComputedStyle,
    a: &ComputedStyle,
    b: &ComputedStyle,
    lh: Longhand,
    t: f32,
) -> bool {
    use Longhand as L;
    macro_rules! num {
        ($($f:ident).+) => {{
            dst.$($f).+ = lerp(a.$($f).+, b.$($f).+, t);
            true
        }};
    }
    macro_rules! col {
        ($($f:ident).+) => {{
            dst.$($f).+ = lerp_color(a.$($f).+, b.$($f).+, t);
            true
        }};
    }
    macro_rules! with {
        ($f:expr, $($g:ident).+) => {
            match $f(a.$($g).+, b.$($g).+, t) {
                Some(v) => {
                    dst.$($g).+ = v;
                    true
                }
                None => false,
            }
        };
    }
    match lh {
        L::Width => with!(lerp_size, width),
        L::Height => with!(lerp_size, height),
        L::MinWidth => with!(lerp_size, min_width),
        L::MinHeight => with!(lerp_size, min_height),
        L::MaxWidth => with!(lerp_max, max_width),
        L::MaxHeight => with!(lerp_max, max_height),
        L::MarginTop => with!(lerp_size, margin.top),
        L::MarginRight => with!(lerp_size, margin.right),
        L::MarginBottom => with!(lerp_size, margin.bottom),
        L::MarginLeft => with!(lerp_size, margin.left),
        L::PaddingTop => with!(lerp_lp, padding.top),
        L::PaddingRight => with!(lerp_lp, padding.right),
        L::PaddingBottom => with!(lerp_lp, padding.bottom),
        L::PaddingLeft => with!(lerp_lp, padding.left),
        L::Top => with!(lerp_size, inset.top),
        L::Right => with!(lerp_size, inset.right),
        L::Bottom => with!(lerp_size, inset.bottom),
        L::Left => with!(lerp_size, inset.left),
        L::RowGap => with!(lerp_lp, row_gap),
        L::ColumnGap => with!(lerp_lp, column_gap),
        L::BorderTopWidth => num!(border_width.top),
        L::BorderRightWidth => num!(border_width.right),
        L::BorderBottomWidth => num!(border_width.bottom),
        L::BorderLeftWidth => num!(border_width.left),
        L::BorderTopColor => col!(border_color.top),
        L::BorderRightColor => col!(border_color.right),
        L::BorderBottomColor => col!(border_color.bottom),
        L::BorderLeftColor => col!(border_color.left),
        L::Color => col!(color),
        L::BackgroundColor => col!(background_color),
        L::OutlineColor => col!(outline_color),
        L::OutlineWidth => num!(outline_width),
        L::OutlineOffset => num!(outline_offset),
        L::FontSize => num!(font_size),
        L::LetterSpacing => num!(letter_spacing),
        L::WordSpacing => num!(word_spacing),
        L::FlexGrow => num!(flex_grow),
        L::FlexShrink => num!(flex_shrink),
        L::Opacity => {
            dst.opacity = lerp(a.opacity, b.opacity, t).clamp(0.0, 1.0);
            true
        }
        L::FontWeight => {
            dst.font_weight = lerp(a.font_weight as f32, b.font_weight as f32, t)
                .round()
                .clamp(1.0, 1000.0) as u16;
            true
        }
        L::LineHeight => match (a.line_height, b.line_height) {
            (LineHeight::Number(x), LineHeight::Number(y)) => {
                dst.line_height = LineHeight::Number(lerp(x, y, t));
                true
            }
            (LineHeight::Px(x), LineHeight::Px(y)) => {
                dst.line_height = LineHeight::Px(lerp(x, y, t));
                true
            }
            _ => false,
        },
        L::ZIndex => match (a.z_index, b.z_index) {
            (Some(x), Some(y)) => {
                dst.z_index = Some(lerp(x as f32, y as f32, t).round() as i32);
                true
            }
            _ => false,
        },
        L::Visibility => {
            // Visible throughout if either end is (CSS Transitions 1 §6).
            let visible = |v: Visibility| v.is_visible();
            dst.visibility = if t <= 0.0 {
                a.visibility
            } else if t >= 1.0 {
                b.visibility
            } else if visible(a.visibility) {
                a.visibility
            } else if visible(b.visibility) {
                b.visibility
            } else {
                return false;
            };
            true
        }
        L::BorderSpacing => {
            dst.border_spacing = (
                lerp(a.border_spacing.0, b.border_spacing.0, t),
                lerp(a.border_spacing.1, b.border_spacing.1, t),
            );
            true
        }
        L::BorderTopLeftRadius => with!(lerp_radius, border_radius.top_left),
        L::BorderTopRightRadius => with!(lerp_radius, border_radius.top_right),
        L::BorderBottomRightRadius => with!(lerp_radius, border_radius.bottom_right),
        L::BorderBottomLeftRadius => with!(lerp_radius, border_radius.bottom_left),
        L::Transform => {
            dst.transform = Arc::new(lerp_transforms(&a.transform, &b.transform, t));
            true
        }
        L::TransformOrigin => {
            match (
                lerp_lp(a.transform_origin.0, b.transform_origin.0, t),
                lerp_lp(a.transform_origin.1, b.transform_origin.1, t),
            ) {
                (Some(x), Some(y)) => {
                    dst.transform_origin = (x, y);
                    true
                }
                _ => false,
            }
        }
        L::Translate => match lerp_part(&a.translate, &b.translate, t) {
            Some(v) => {
                dst.translate = v;
                true
            }
            None => false,
        },
        L::Rotate => match lerp_part(&a.rotate, &b.rotate, t) {
            Some(v) => {
                dst.rotate = v;
                true
            }
            None => false,
        },
        L::Scale => match lerp_part(&a.scale, &b.scale, t) {
            Some(v) => {
                dst.scale = v;
                true
            }
            None => false,
        },
        L::BoxShadow => match lerp_shadows(&a.box_shadow, &b.box_shadow, t) {
            Some(v) => {
                dst.box_shadow = Arc::new(v);
                true
            }
            None => false,
        },
        _ => false,
    }
}

/// Whether `lh` has interpolable values (so it can transition).
pub(crate) fn is_interpolable(lh: Longhand) -> bool {
    use Longhand as L;
    matches!(
        lh,
        L::Width
            | L::Height
            | L::MinWidth
            | L::MinHeight
            | L::MaxWidth
            | L::MaxHeight
            | L::MarginTop
            | L::MarginRight
            | L::MarginBottom
            | L::MarginLeft
            | L::PaddingTop
            | L::PaddingRight
            | L::PaddingBottom
            | L::PaddingLeft
            | L::Top
            | L::Right
            | L::Bottom
            | L::Left
            | L::RowGap
            | L::ColumnGap
            | L::BorderTopWidth
            | L::BorderRightWidth
            | L::BorderBottomWidth
            | L::BorderLeftWidth
            | L::BorderTopColor
            | L::BorderRightColor
            | L::BorderBottomColor
            | L::BorderLeftColor
            | L::Color
            | L::BackgroundColor
            | L::OutlineColor
            | L::OutlineWidth
            | L::OutlineOffset
            | L::FontSize
            | L::LetterSpacing
            | L::WordSpacing
            | L::FlexGrow
            | L::FlexShrink
            | L::Opacity
            | L::FontWeight
            | L::LineHeight
            | L::ZIndex
            | L::Visibility
            | L::BorderSpacing
            | L::BorderTopLeftRadius
            | L::BorderTopRightRadius
            | L::BorderBottomRightRadius
            | L::BorderBottomLeftRadius
            | L::Transform
            | L::TransformOrigin
            | L::Translate
            | L::Rotate
            | L::Scale
            | L::BoxShadow
    )
}

/// A transition in progress for one property of one element.
#[derive(Debug, Clone)]
pub(crate) struct Running {
    pub(crate) from: Arc<ComputedStyle>,
    pub(crate) to: Arc<ComputedStyle>,
    pub(crate) start: f32,
    pub(crate) duration: f32,
    pub(crate) easing: Easing,
}

/// The clock and memory that animations and transitions need between
/// restyles of one document.
#[derive(Debug, Clone, Default)]
pub struct Timeline {
    /// Seconds since the document's timeline started. Styles are
    /// computed at this moment.
    pub time: f32,
    /// The styles of the previous restyle, by node index.
    pub(crate) previous: Vec<Option<Arc<ComputedStyle>>>,
    /// Transitions in progress, by node index, with their property.
    pub(crate) transitions: HashMap<usize, Vec<(Longhand, Running)>>,
    /// Whether the last restyle found anything still moving.
    pub(crate) moving: bool,
}

impl Timeline {
    /// A timeline at time 0 with no history.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether, as of the last restyle, an animation or transition will
    /// still change some style, so another frame is needed.
    pub fn is_animating(&self) -> bool {
        self.moving
    }

    /// Forget the previous styles and running transitions (for a new
    /// document).
    pub fn reset(&mut self) {
        self.previous.clear();
        self.transitions.clear();
        self.moving = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(name: &str, value: &str) -> Vec<PropertyDeclaration> {
        let decls = luma_css::parse_declaration_list(&format!("{name}: {value}"));
        crate::properties::parse_declaration(&decls[0])
    }

    #[test]
    fn easings() {
        let close = |a: f32, b: f32| (a - b).abs() < 1e-3;
        assert!(close(Easing::Linear.apply(0.3), 0.3));
        let ease = Easing::EASE;
        assert!(close(ease.apply(0.0), 0.0) && close(ease.apply(1.0), 1.0));
        assert!(ease.apply(0.5) > 0.75, "ease is fast in the middle");
        let steps = Easing::Steps(4, StepPosition::End);
        assert_eq!(steps.apply(0.3), 0.25);
        assert_eq!(Easing::Steps(4, StepPosition::Start).apply(0.3), 0.5);
        assert_eq!(Easing::Steps(3, StepPosition::None).apply(0.5), 0.5);
        assert_eq!(steps.apply(1.0), 1.0);
        let pts = Easing::Points(Arc::new(vec![(0.0, 0.0), (0.5, 1.0), (1.0, 0.0)]));
        assert!(close(pts.apply(0.25), 0.5) && close(pts.apply(0.75), 0.5));
    }

    #[test]
    fn shorthands_expand() {
        let a = parse("animation", "spin 2s linear infinite reverse both 100ms");
        assert_eq!(a.len(), 8);
        assert_eq!(
            a[0].value,
            Value::Names(Arc::new(vec![Some("spin".into())]))
        );
        assert_eq!(a[1].value, Value::Times(Arc::new(vec![2.0])));
        assert_eq!(a[3].value, Value::Times(Arc::new(vec![0.1])));
        assert_eq!(a[4].value, Value::Counts(Arc::new(vec![f32::INFINITY])));
        let t = parse("transition", "opacity .3s, transform 1s ease-in 50ms");
        assert_eq!(
            t[0].value,
            Value::Names(Arc::new(vec![
                Some("opacity".into()),
                Some("transform".into())
            ]))
        );
        assert_eq!(t[3].value, Value::Times(Arc::new(vec![0.0, 0.05])));
        assert!(parse("transition", "none 1s, opacity 1s").is_empty());
        assert!(parse("animation", "a 1s 2s 3s").is_empty());
        assert!(!parse("animation-timing-function", "cubic-bezier(0.1, 2, 0.3, 1)").is_empty());
        assert!(parse("animation-timing-function", "cubic-bezier(2, 0, 0, 1)").is_empty());
        assert!(parse("animation-duration", "-1s").is_empty());
    }

    #[test]
    fn phases() {
        let a = AnimationStyle {
            names: vec![Some("x".into())],
            durations: vec![2.0],
            delays: vec![1.0],
            iterations: vec![2.0],
            directions: vec![AnimationDirection::Alternate],
            fill_modes: vec![FillMode::Both],
            ..AnimationStyle::default()
        };
        assert_eq!(phase(&a, 0, 0.0).progress, Some(0.0), "backwards fill");
        assert_eq!(phase(&a, 0, 2.0).progress, Some(0.5));
        assert_eq!(
            phase(&a, 0, 4.0).progress,
            Some(0.5),
            "second iteration reversed"
        );
        let end = phase(&a, 0, 10.0);
        assert_eq!(end.progress, Some(0.0), "ends reversed");
        assert!(!end.running);
        let none = AnimationStyle {
            fill_modes: vec![FillMode::None],
            ..a.clone()
        };
        assert_eq!(phase(&none, 0, 10.0).progress, None);
        assert_eq!(phase(&none, 0, 0.5).progress, None);
        let infinite = AnimationStyle {
            iterations: vec![f32::INFINITY],
            ..none
        };
        assert!(phase(&infinite, 0, 1e6).running);
    }

    #[test]
    fn values_interpolate() {
        let mut a = ComputedStyle::initial();
        let mut b = a.clone();
        a.opacity = 0.0;
        a.width = Size::Length(LengthPct::Px(10.0));
        b.width = Size::Length(LengthPct::Percent(50.0));
        a.background_color = Color {
            r: 255,
            g: 0,
            b: 0,
            a: 255,
        };
        let mut d = a.clone();
        assert!(interpolate(&mut d, &a, &b, Longhand::Opacity, 0.25));
        assert_eq!(d.opacity, 0.25);
        assert!(interpolate(&mut d, &a, &b, Longhand::Width, 0.5));
        assert_eq!(
            d.width,
            Size::Length(LengthPct::Calc {
                px: 5.0,
                percent: 25.0
            })
        );
        assert!(interpolate(&mut d, &a, &b, Longhand::BackgroundColor, 0.5));
        assert_eq!(
            d.background_color,
            Color {
                r: 255,
                g: 0,
                b: 0,
                a: 128
            },
            "premultiplied: the colour of the opaque end stays"
        );
        assert!(!interpolate(&mut d, &a, &b, Longhand::Display, 0.5));
        assert!(is_interpolable(Longhand::Width));
        assert!(!is_interpolable(Longhand::Display));
        // Every interpolable property is handled by `interpolate`.
        let mut b = ComputedStyle::initial();
        b.z_index = Some(3);
        b.line_height = LineHeight::Number(2.0);
        let mut a = b.clone();
        a.z_index = Some(1);
        a.line_height = LineHeight::Number(1.0);
        for i in 0..Longhand::COUNT {
            let lh = crate::cascade::longhand_at(i);
            if is_interpolable(lh) {
                let mut d = a.clone();
                let sized = !matches!(
                    lh,
                    Longhand::Width
                        | Longhand::Height
                        | Longhand::MinWidth
                        | Longhand::MinHeight
                        | Longhand::MaxWidth
                        | Longhand::MaxHeight
                        | Longhand::MarginTop
                        | Longhand::MarginRight
                        | Longhand::MarginBottom
                        | Longhand::MarginLeft
                        | Longhand::Top
                        | Longhand::Right
                        | Longhand::Bottom
                        | Longhand::Left
                );
                if sized {
                    assert!(interpolate(&mut d, &a, &b, lh, 0.5), "{lh:?}");
                }
            }
        }
    }
}
