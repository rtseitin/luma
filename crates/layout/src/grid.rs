//! Grid layout: [CSS Grid Layout Level 1][grid], for the patterns real
//! pages use.
//!
//! [grid]: https://www.w3.org/TR/css-grid-1/
//!
//! [`Ctx::layout_grid`] lays out the items of one grid container, in the
//! spec's order:
//!
//! 1. **Explicit grid** (§7): [`expand_tracks`] expands `repeat()`
//!    (`auto-fill`/`auto-fit` from the definite container size) and
//!    collects line names, including the `-start`/`-end` lines of
//!    `grid-template-areas`.
//! 2. **Placement** (§8.5): [`resolve_span`] turns each item's placement
//!    properties into lines or a span, and [`place_items`] runs the
//!    auto-placement algorithm (sparse or `dense`, by rows or columns).
//!    Grids are capped at [`MAX_TRACKS`] tracks per axis.
//! 3. **Track sizing** (§11–§12): [`size_tracks`], columns first, then
//!    rows measured at the resolved column widths: base sizes and growth
//!    limits, intrinsic contributions of single-span then spanning items,
//!    maximisation, flexible (`fr`) tracks, and stretching `auto` tracks.
//! 4. **Alignment** (§10): `justify-content`/`align-content` distribute
//!    the tracks; `justify-self`/`align-self` (and `auto` margins) place
//!    each item in its area.
//!
//! Simplifications: rows are sized once (no second column pass when row
//! heights would change items' widths); baseline alignment acts as
//! `start`; out-of-flow children sit at the content box's start corner;
//! a named line that doesn't exist makes its item auto-placed. Out of
//! scope: masonry and writing modes.
//!
//! **Subgrid** (CSS Grid 2 §9): a grid item with `subgrid` on an axis
//! takes the parent's tracks it spans (less its own margin, border and
//! padding at the edges) and the parent's gap; its items take part in
//! sizing the parent's tracks instead of the subgrid itself, and are
//! clamped into the spanned tracks. Subgrids see their parent's line names (their own `subgrid [names]` are ignored), and
//! the items of a subgrid nested in a subgrid don't reach the outer grid.

use std::ops::Range;

use luma_style::{
    AlignContent, AlignItems, ComputedStyle, GridAreas, GridLine, JustifyContent, LengthPct,
    RepeatCount, Size, TrackBreadth, TrackEntry, TrackList, TrackSize,
};

use crate::block::{BlockHeight, ContentOut, Ctx, MarginSet};
use crate::box_tree::{BoxIdx, Kind};
use crate::flex::{Distribution, distribute};
use crate::geometry::{
    border_edges, box_sizing_edges, clamp_min_max, content_size, resolve_edges, resolve_lp,
    resolve_max, resolve_size, resolve_size_indefinite, sanitize,
};
use crate::inline::inline_edges;
use crate::tree::LayoutBoxId;

/// The most tracks a grid has per axis. Line numbers and spans are
/// clamped so that hostile values can't allocate more.
pub(crate) const MAX_TRACKS: usize = 1000;

type Track = TrackSize<LengthPct>;

// ----- step 1: the explicit grid ----------------------------------------------

/// The explicit tracks of one axis, with the names of each line (one
/// more than tracks) and the range of `auto-fit` repetitions.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ExplicitAxis {
    pub(crate) tracks: Vec<Track>,
    pub(crate) names: Vec<Vec<String>>,
    pub(crate) auto_fit: Option<Range<usize>>,
}

/// A track's size if it is fixed (for `auto-fill` counting): its maximum
/// if fixed, else its minimum.
fn fixed_size(t: &Track, basis: f32) -> Option<f32> {
    let fixed = |b: TrackBreadth<LengthPct>| match b {
        TrackBreadth::Length(l) => Some(l.resolve(basis).max(0.0)),
        _ => None,
    };
    fixed(t.max()).or_else(|| fixed(t.min()))
}

/// §7.2.3: expand a track list for a container whose size on this axis
/// is `available` (if definite). An `auto-fill`/`auto-fit` repeat repeats
/// as often as fits, at least once (and once for an indefinite size).
pub(crate) fn expand_tracks(
    list: &TrackList<LengthPct>,
    available: Option<f32>,
    gap: f32,
) -> ExplicitAxis {
    let mut out = ExplicitAxis {
        tracks: Vec::new(),
        names: vec![Vec::new()],
        auto_fit: None,
    };
    let auto_count = |inner: &[TrackEntry<LengthPct>]| -> usize {
        let Some(avail) = available else {
            return 1;
        };
        let basis = avail;
        let (mut others, mut others_n) = (0.0f32, 0usize);
        for e in &list.entries {
            match e {
                TrackEntry::Track(t) => {
                    others += fixed_size(t, basis).unwrap_or(0.0);
                    others_n += 1;
                }
                TrackEntry::Repeat(RepeatCount::Count(n), inner) => {
                    for e in inner {
                        if let TrackEntry::Track(t) = e {
                            let n = (*n as usize).min(MAX_TRACKS);
                            others += fixed_size(t, basis).unwrap_or(0.0) * n as f32;
                            others_n += n;
                        }
                    }
                }
                _ => {}
            }
        }
        let (mut sum, mut len) = (0.0f32, 0usize);
        for e in inner {
            if let TrackEntry::Track(t) = e {
                sum += fixed_size(t, basis).unwrap_or(0.0);
                len += 1;
            }
        }
        // others + n·sum + (others_n + n·len − 1)·gap ≤ avail
        let per = sum + len as f32 * gap;
        if per <= 0.0 {
            return 1;
        }
        let room = avail - others - (others_n as f32 - 1.0) * gap;
        let n = (room / per).floor();
        if n.is_finite() && n >= 1.0 {
            (n as usize).min(MAX_TRACKS)
        } else {
            1
        }
    };
    let push_entries = |out: &mut ExplicitAxis, entries: &[TrackEntry<LengthPct>]| {
        for e in entries {
            match e {
                TrackEntry::Names(n) => {
                    if let Some(line) = out.names.last_mut() {
                        line.extend(n.iter().cloned());
                    }
                }
                TrackEntry::Track(t) if out.tracks.len() < MAX_TRACKS => {
                    out.tracks.push(t.clone());
                    out.names.push(Vec::new());
                }
                _ => {}
            }
        }
    };
    for e in &list.entries {
        match e {
            TrackEntry::Repeat(count, inner) => {
                let n = match count {
                    RepeatCount::Count(n) => (*n as usize).min(MAX_TRACKS),
                    RepeatCount::AutoFill | RepeatCount::AutoFit => auto_count(inner),
                };
                let start = out.tracks.len();
                for _ in 0..n {
                    if out.tracks.len() >= MAX_TRACKS {
                        break;
                    }
                    push_entries(&mut out, inner);
                }
                if *count == RepeatCount::AutoFit {
                    out.auto_fit = Some(start..out.tracks.len());
                }
            }
            other => push_entries(&mut out, std::slice::from_ref(other)),
        }
    }
    out
}

/// Add the implicit `<area>-start`/`<area>-end` line names of
/// `grid-template-areas` to both axes, growing them to cover the areas.
fn add_area_names(
    areas: &GridAreas,
    rows: &mut ExplicitAxis,
    columns: &mut ExplicitAxis,
    auto_rows: &[Track],
    auto_columns: &[Track],
) {
    let grow = |axis: &mut ExplicitAxis, n: usize, auto: &[Track]| {
        while axis.tracks.len() < n.min(MAX_TRACKS) {
            let i = axis.tracks.len();
            axis.tracks.push(auto[i % auto.len().max(1)].clone());
            axis.names.push(Vec::new());
        }
    };
    let fallback = [TrackSize::Single(TrackBreadth::Auto)];
    let pick = |auto: &'_ [Track]| -> Vec<Track> {
        if auto.is_empty() {
            fallback.to_vec()
        } else {
            auto.to_vec()
        }
    };
    grow(rows, areas.rows, &pick(auto_rows));
    grow(columns, areas.columns, &pick(auto_columns));
    for a in &areas.areas {
        for (axis, (s, e)) in [(&mut *rows, a.rows), (&mut *columns, a.columns)] {
            if let Some(line) = axis.names.get_mut(s) {
                line.push(format!("{}-start", a.name));
            }
            if let Some(line) = axis.names.get_mut(e) {
                line.push(format!("{}-end", a.name));
            }
        }
    }
}

// ----- step 2: placement --------------------------------------------------------

/// One axis of an item's placement before auto-placement: definite lines
/// (0-based, relative to the explicit grid's first line, possibly
/// negative) or just a span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Span {
    /// `start..end`.
    Lines(i32, i32),
    /// Auto-placed, this many tracks wide.
    Auto(i32),
}

const LINE_LIMIT: i32 = MAX_TRACKS as i32;

/// The line a `grid-*-start`/`-end` value names, if definite. `end`
/// picks an area's `-end` line.
fn resolve_line(line: &GridLine, names: &[Vec<String>], end: bool) -> Option<i32> {
    let explicit_lines = names.len() as i32;
    let nth_named = |n: i32, name: &str| -> i32 {
        let matching: Vec<i32> = names
            .iter()
            .enumerate()
            .filter(|(_, l)| l.iter().any(|x| x == name))
            .map(|(i, _)| i as i32)
            .collect();
        if n > 0 {
            matching
                .get(n as usize - 1)
                .copied()
                .unwrap_or(explicit_lines - 1 + n - matching.len() as i32)
        } else {
            let k = (-n) as usize;
            if k <= matching.len() {
                matching[matching.len() - k]
            } else {
                -(k as i32 - matching.len() as i32)
            }
        }
    };
    let line = match line {
        GridLine::Auto | GridLine::Span(..) => return None,
        GridLine::Line(n, None) if *n > 0 => n - 1,
        GridLine::Line(n, None) => explicit_lines + n,
        GridLine::Line(n, Some(name)) => nth_named(*n, name),
        GridLine::Name(name) => {
            let suffixed = format!("{name}-{}", if end { "end" } else { "start" });
            let find = |want: &str| names.iter().position(|l| l.iter().any(|x| x == want));
            find(&suffixed).or_else(|| find(name))? as i32
        }
    };
    Some(line.clamp(-LINE_LIMIT, LINE_LIMIT))
}

/// §8.3: one axis of an item's placement from its start and end values.
pub(crate) fn resolve_span(start: &GridLine, end: &GridLine, names: &[Vec<String>]) -> Span {
    let span_of = |l: &GridLine| match l {
        GridLine::Span(n, _) => Some((*n as i32).clamp(1, LINE_LIMIT)),
        _ => None,
    };
    match (
        resolve_line(start, names, false),
        resolve_line(end, names, true),
    ) {
        (Some(a), Some(b)) => match a.cmp(&b) {
            std::cmp::Ordering::Less => Span::Lines(a, b),
            std::cmp::Ordering::Greater => Span::Lines(b, a),
            std::cmp::Ordering::Equal => Span::Lines(a, a + 1),
        },
        (Some(a), None) => Span::Lines(a, a + span_of(end).unwrap_or(1)),
        (None, Some(b)) => Span::Lines(b - span_of(start).unwrap_or(1), b),
        (None, None) => Span::Auto(span_of(start).or(span_of(end)).unwrap_or(1)),
    }
}

/// An item to place: its row and column placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Placement {
    pub(crate) row: Span,
    pub(crate) column: Span,
}

/// Placed items (row and column track ranges, 0-based from the grid's
/// first track), the number of rows and columns, and the explicit grid's
/// offset from the first track (for implicit tracks before it).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Placed {
    pub(crate) areas: Vec<(Range<usize>, Range<usize>)>,
    pub(crate) rows: usize,
    pub(crate) columns: usize,
    pub(crate) row_offset: usize,
    pub(crate) column_offset: usize,
}

/// The occupancy of grid cells, by major (the flow axis) then minor.
struct Occupied {
    cells: Vec<Vec<bool>>,
    minor: usize,
}

impl Occupied {
    fn free(&self, major: usize, minor: Range<usize>, span: usize) -> bool {
        (major..major + span).all(|m| {
            self.cells
                .get(m)
                .is_none_or(|row| minor.clone().all(|c| !row.get(c).copied().unwrap_or(false)))
        })
    }

    fn mark(&mut self, major: Range<usize>, minor: Range<usize>) {
        for m in major {
            if m >= MAX_TRACKS {
                break;
            }
            if self.cells.len() <= m {
                self.cells.resize(m + 1, Vec::new());
            }
            let row = &mut self.cells[m];
            if row.len() < minor.end {
                row.resize(minor.end, false);
            }
            for c in minor.clone() {
                row[c] = true;
            }
        }
    }
}

/// §8.5, the grid item placement algorithm. `by_columns` is
/// `grid-auto-flow: column` (the major axis is then columns); `dense`
/// backfills holes. `explicit` is the number of explicit rows and
/// columns.
pub(crate) fn place_items(
    items: &[Placement],
    explicit: (usize, usize),
    by_columns: bool,
    dense: bool,
) -> Placed {
    // Work in (major, minor) terms: rows and columns for row flow.
    let flip = |p: &Placement| {
        if by_columns {
            (p.column, p.row)
        } else {
            (p.row, p.column)
        }
    };
    let (explicit_major, explicit_minor) = if by_columns {
        (explicit.1, explicit.0)
    } else {
        explicit
    };
    // Shift so that implicit tracks before the explicit grid start at 0.
    let min_line = |s: Span| match s {
        Span::Lines(a, _) => a.min(0),
        Span::Auto(_) => 0,
    };
    let major_offset = -items.iter().map(|p| min_line(flip(p).0)).min().unwrap_or(0);
    let minor_offset = -items.iter().map(|p| min_line(flip(p).1)).min().unwrap_or(0);
    let clamp = |v: i32| v.clamp(0, LINE_LIMIT) as usize;
    let shift = |s: Span, off: i32| match s {
        Span::Lines(a, b) => {
            let a = clamp(a + off).min(MAX_TRACKS - 1);
            let b = clamp(b + off).clamp(a + 1, MAX_TRACKS);
            Span::Lines(a as i32, b as i32)
        }
        auto => auto,
    };
    let items: Vec<(Span, Span)> = items
        .iter()
        .map(|p| {
            let (major, minor) = flip(p);
            (shift(major, major_offset), shift(minor, minor_offset))
        })
        .collect();

    let span_len = |s: Span| match s {
        Span::Lines(a, b) => (b - a) as usize,
        Span::Auto(n) => (n as usize).min(MAX_TRACKS),
    };
    // The minor axis's size: explicit, definite placements, and the
    // widest auto span.
    let mut minor_count = (explicit_minor + minor_offset as usize).max(1);
    for &(_, minor) in &items {
        minor_count = minor_count.max(match minor {
            Span::Lines(_, b) => b as usize,
            Span::Auto(n) => (n as usize).min(MAX_TRACKS),
        });
    }
    let minor_count = minor_count.min(MAX_TRACKS);

    let mut occupied = Occupied {
        cells: Vec::new(),
        minor: minor_count,
    };
    let mut out: Vec<Option<(Range<usize>, Range<usize>)>> = vec![None; items.len()];

    // 1. Items locked to both axes.
    for (i, &(major, minor)) in items.iter().enumerate() {
        if let (Span::Lines(a, b), Span::Lines(c, d)) = (major, minor) {
            let (major, minor) = (a as usize..b as usize, c as usize..d as usize);
            occupied.mark(major.clone(), minor.clone());
            out[i] = Some((major, minor));
        }
    }
    // 2. Items locked to the major axis only.
    let mut cursors: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for (i, &(major, minor)) in items.iter().enumerate() {
        let (Span::Lines(a, b), Span::Auto(_)) = (major, minor) else {
            continue;
        };
        let span = span_len(minor).min(occupied.minor);
        let major_range = a as usize..b as usize;
        let start = if dense {
            0
        } else {
            cursors.get(&major_range.start).copied().unwrap_or(0)
        };
        let mut c = start;
        while c + span <= MAX_TRACKS
            && !occupied.free(major_range.start, c..c + span, major_range.len())
        {
            c += 1;
        }
        let c = c.min(MAX_TRACKS - span.max(1));
        occupied.mark(major_range.clone(), c..c + span);
        occupied.minor = occupied.minor.max(c + span);
        cursors.insert(major_range.start, c + span);
        out[i] = Some((major_range, c..c + span));
    }
    // 3. Everything else, with the auto-placement cursor.
    let mut cursor = (0usize, 0usize);
    for (i, &(major, minor)) in items.iter().enumerate() {
        if out[i].is_some() {
            continue;
        }
        if dense {
            cursor = (0, 0);
        }
        let major_span = span_len(major).max(1);
        match minor {
            Span::Lines(c, d) => {
                let (c, d) = (c as usize, d as usize);
                if !dense && c < cursor.1 {
                    cursor.0 += 1;
                }
                cursor.1 = c;
                while cursor.0 + major_span < MAX_TRACKS
                    && !occupied.free(cursor.0, c..d, major_span)
                {
                    cursor.0 += 1;
                }
                let major = cursor.0..(cursor.0 + major_span).min(MAX_TRACKS);
                occupied.mark(major.clone(), c..d);
                out[i] = Some((major, c..d));
            }
            Span::Auto(_) => {
                let span = span_len(minor).min(occupied.minor.max(1));
                loop {
                    if cursor.1 + span > occupied.minor {
                        cursor = (cursor.0 + 1, 0);
                        continue;
                    }
                    if cursor.0 + major_span >= MAX_TRACKS
                        || occupied.free(cursor.0, cursor.1..cursor.1 + span, major_span)
                    {
                        break;
                    }
                    cursor.1 += 1;
                }
                let major = cursor.0..(cursor.0 + major_span).min(MAX_TRACKS);
                let minor = cursor.1..cursor.1 + span;
                occupied.mark(major.clone(), minor.clone());
                out[i] = Some((major, minor.clone()));
                cursor.1 = minor.end;
            }
        }
    }

    let areas: Vec<(Range<usize>, Range<usize>)> = out.into_iter().flatten().collect();
    let major_count = areas
        .iter()
        .map(|(m, _)| m.end)
        .max()
        .unwrap_or(0)
        .max(explicit_major + major_offset as usize)
        .min(MAX_TRACKS);
    let minor_count = areas
        .iter()
        .map(|(_, m)| m.end)
        .max()
        .unwrap_or(0)
        .max(occupied.minor)
        .min(MAX_TRACKS);
    let (major_offset, minor_offset) = (major_offset as usize, minor_offset as usize);
    if by_columns {
        Placed {
            areas: areas.into_iter().map(|(m, n)| (n, m)).collect(),
            rows: minor_count,
            columns: major_count,
            row_offset: minor_offset,
            column_offset: major_offset,
        }
    } else {
        Placed {
            areas,
            rows: major_count,
            columns: minor_count,
            row_offset: major_offset,
            column_offset: minor_offset,
        }
    }
}

// ----- step 3: track sizing -------------------------------------------------------

/// Which size of the container the tracks are sized for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Available {
    /// A definite size.
    Definite(f32),
    /// Under a min-content constraint (no maximisation, `fr` at its
    /// minimum).
    MinContent,
    /// Under a max-content constraint.
    MaxContent,
}

impl Available {
    fn definite(self) -> Option<f32> {
        match self {
            Available::Definite(v) => Some(v),
            _ => None,
        }
    }
}

/// An item's contributions to the tracks it spans on one axis, outer
/// sizes (margins included).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Contribution {
    pub(crate) tracks: Range<usize>,
    /// Min-content contribution.
    pub(crate) min_content: f32,
    /// Max-content contribution.
    pub(crate) max_content: f32,
    /// Minimum contribution (the automatic minimum size, for `auto`
    /// minimum track sizing).
    pub(crate) minimum: f32,
    /// Whether `minimum` is the content-based automatic minimum (no
    /// explicit `min-width`/`min-height`), which §6.6 drops to zero for
    /// items spanning several tracks of which one is flexible.
    pub(crate) auto_minimum: bool,
}

/// A track during sizing.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Sized {
    pub(crate) size: Track,
    pub(crate) base: f32,
    pub(crate) limit: f32,
}

fn flex_factor(t: &Track) -> Option<f32> {
    match t.max() {
        TrackBreadth::Flex(f) => Some(f),
        _ => None,
    }
}

/// §12.5.1: share `extra` space equally among the base sizes of tracks
/// `targets`, freezing each at its growth limit, and then share whatever
/// is left over among them all.
fn distribute_to_bases(ts: &mut [Sized], targets: &[usize], mut extra: f32) {
    let mut frozen = vec![false; targets.len()];
    for _ in 0..targets.len() {
        let open: Vec<usize> = (0..targets.len()).filter(|&k| !frozen[k]).collect();
        if extra <= 1e-3 || open.is_empty() {
            break;
        }
        let share = extra / open.len() as f32;
        for k in open {
            let t = &mut ts[targets[k]];
            let room = if t.limit.is_finite() {
                (t.limit - t.base).max(0.0)
            } else {
                f32::INFINITY
            };
            let grow = share.min(room);
            t.base += grow;
            extra -= grow;
            if grow < share {
                frozen[k] = true;
            }
        }
    }
    if extra > 1e-3 {
        let share = extra / targets.len() as f32;
        for &i in targets {
            ts[i].base += share;
        }
    }
    for &i in targets {
        ts[i].limit = ts[i].limit.max(ts[i].base);
    }
}

/// §12: size the tracks of one axis. Percentages resolve against a
/// definite `available` size and behave as `auto` otherwise. `stretch`
/// is whether `auto` tracks take the leftover space.
pub(crate) fn size_tracks(
    tracks: &[Track],
    items: &[Contribution],
    available: Available,
    gap: f32,
    stretch: bool,
) -> Vec<f32> {
    let items: Vec<Contribution> = items
        .iter()
        .filter(|c| !c.tracks.is_empty() && c.tracks.end <= tracks.len())
        .cloned()
        .collect();
    let items = items.as_slice();
    let basis = available.definite();
    // §7.2.1: a percentage track size against an indefinite container
    // size behaves as `auto` (for `fit-content()`, its limit as none).
    let indefinite_percent =
        |b: &TrackBreadth<LengthPct>| matches!(b, TrackBreadth::Length(l) if l.has_percent());
    let as_auto = |b: TrackBreadth<LengthPct>| {
        if indefinite_percent(&b) {
            TrackBreadth::Auto
        } else {
            b
        }
    };
    let normalized: Vec<Track>;
    let tracks = if basis.is_none()
        && tracks.iter().any(|t| {
            indefinite_percent(&t.min())
                || indefinite_percent(&t.max())
                || matches!(t, TrackSize::FitContent(l) if l.has_percent())
        }) {
        normalized = tracks
            .iter()
            .map(|t| match t {
                TrackSize::FitContent(l) if l.has_percent() => {
                    TrackSize::Single(TrackBreadth::MaxContent)
                }
                TrackSize::Single(b) => TrackSize::Single(as_auto(b.clone())),
                TrackSize::MinMax(a, b) => {
                    TrackSize::MinMax(as_auto(a.clone()), as_auto(b.clone()))
                }
                other => other.clone(),
            })
            .collect();
        &normalized[..]
    } else {
        tracks
    };
    let resolve = |b: &TrackBreadth<LengthPct>| -> Option<f32> {
        match b {
            TrackBreadth::Length(l) if l.has_percent() && basis.is_none() => None,
            TrackBreadth::Length(l) => Some(sanitize(l.resolve(basis.unwrap_or(0.0))).max(0.0)),
            _ => None,
        }
    };
    let is_intrinsic_min = |t: &Track| resolve(&t.min()).is_none();
    let is_intrinsic_max =
        |t: &Track| resolve(&t.max()).is_none() && !matches!(t.max(), TrackBreadth::Flex(_));

    // §12.4: initialise.
    let mut ts: Vec<Sized> = tracks
        .iter()
        .map(|t| {
            let base = resolve(&t.min()).unwrap_or(0.0);
            let limit = resolve(&t.max()).unwrap_or(f32::INFINITY).max(base);
            Sized {
                size: t.clone(),
                base,
                limit,
            }
        })
        .collect();

    let gaps = |n: usize| gap * n.saturating_sub(1) as f32;
    let spans_flex = |c: &Contribution| c.tracks.clone().any(|i| flex_factor(&tracks[i]).is_some());

    // §12.5 step 2: single-span items in non-flexible tracks.
    for c in items.iter().filter(|c| c.tracks.len() == 1) {
        let i = c.tracks.start;
        let t = &mut ts[i];
        if flex_factor(&t.size).is_some() {
            continue;
        }
        match t.size.min() {
            TrackBreadth::MinContent => t.base = t.base.max(c.min_content),
            TrackBreadth::MaxContent => t.base = t.base.max(c.max_content),
            TrackBreadth::Auto => {
                // Under a min-content constraint, auto minimums use the
                // min-content contribution.
                let v = if available == Available::MaxContent {
                    c.max_content
                } else {
                    c.minimum
                };
                t.base = t.base.max(v);
            }
            _ => {}
        }
        let contribution = match t.size.max() {
            TrackBreadth::MinContent => Some(c.min_content),
            TrackBreadth::MaxContent | TrackBreadth::Auto => Some(c.max_content),
            _ => None,
        };
        if let Some(v) = contribution {
            let v = match &t.size {
                TrackSize::FitContent(l) => {
                    v.min(sanitize(l.resolve(basis.unwrap_or(0.0))).max(t.base))
                }
                _ => v,
            };
            t.limit = if t.limit.is_infinite() {
                v
            } else {
                t.limit.max(v)
            };
        }
        if t.limit < t.base {
            t.limit = t.base;
        }
    }

    // §12.5 step 3: spanning items not crossing flexible tracks, in
    // increasing span order; extra space is shared equally.
    let mut spanning: Vec<&Contribution> = items
        .iter()
        .filter(|c| c.tracks.len() > 1 && !spans_flex(c))
        .collect();
    spanning.sort_by_key(|c| c.tracks.len());
    for c in spanning {
        let range = c.tracks.clone();
        let spanned = gaps(range.len());
        let mins: Vec<usize> = range
            .clone()
            .filter(|&i| is_intrinsic_min(&ts[i].size))
            .collect();
        let base_sum: f32 = range.clone().map(|i| ts[i].base).sum();
        let extra = c.minimum - base_sum - spanned;
        if extra > 0.0 && !mins.is_empty() {
            distribute_to_bases(&mut ts, &mins, extra);
        }
        let maxes: Vec<usize> = range
            .clone()
            .filter(|&i| is_intrinsic_max(&ts[i].size))
            .collect();
        let limit_sum: f32 = range
            .clone()
            .map(|i| {
                if ts[i].limit.is_finite() {
                    ts[i].limit
                } else {
                    ts[i].base
                }
            })
            .sum();
        let extra = c.max_content - limit_sum - spanned;
        if extra > 0.0 && !maxes.is_empty() {
            let share = extra / maxes.len() as f32;
            for &i in &maxes {
                let current = if ts[i].limit.is_finite() {
                    ts[i].limit
                } else {
                    ts[i].base
                };
                ts[i].limit = current + share;
            }
        }
    }

    // §12.5 step 4: items crossing flexible tracks raise the base sizes
    // of those flexible tracks whose minimum is intrinsic (a plain `1fr`
    // has an `auto` minimum; `minmax(5px, 1fr)` has a fixed one).
    for c in items.iter().filter(|c| spans_flex(c)) {
        let range = c.tracks.clone();
        let flexible: Vec<usize> = range
            .clone()
            .filter(|&i| flex_factor(&ts[i].size).is_some() && is_intrinsic_min(&ts[i].size))
            .collect();
        if flexible.is_empty() {
            continue;
        }
        let base_sum: f32 = range.clone().map(|i| ts[i].base).sum();
        let want = match available {
            Available::MaxContent => c.max_content,
            Available::MinContent => c.min_content,
            // §6.6: an item spanning several tracks, one of them flexible,
            // has no content-based automatic minimum.
            Available::Definite(_) if c.auto_minimum && c.tracks.len() > 1 => 0.0,
            Available::Definite(_) => c.minimum,
        };
        let extra = want - base_sum - gaps(range.len());
        if extra > 0.0 {
            let total: f32 = flexible
                .iter()
                .map(|&i| flex_factor(&ts[i].size).unwrap_or(0.0))
                .sum();
            for &i in &flexible {
                let f = flex_factor(&ts[i].size).unwrap_or(0.0);
                let share = if total > 0.0 {
                    extra * f / total
                } else {
                    extra / flexible.len() as f32
                };
                ts[i].base += share;
            }
        }
    }
    for t in &mut ts {
        if t.limit.is_infinite() || t.limit < t.base {
            t.limit = t.base;
        }
    }

    // §12.6: maximise tracks.
    let total = |ts: &[Sized]| ts.iter().map(|t| t.base).sum::<f32>() + gaps(ts.len());
    match available {
        Available::Definite(avail) => {
            let mut free = avail - total(&ts);
            for _ in 0..ts.len() + 1 {
                let growable: Vec<usize> = (0..ts.len())
                    .filter(|&i| ts[i].base < ts[i].limit && flex_factor(&ts[i].size).is_none())
                    .collect();
                if free <= 1e-3 || growable.is_empty() {
                    break;
                }
                let share = free / growable.len() as f32;
                for i in growable {
                    let grow = share.min(ts[i].limit - ts[i].base);
                    ts[i].base += grow;
                    free -= grow;
                }
            }
        }
        Available::MaxContent => {
            for t in &mut ts {
                if flex_factor(&t.size).is_none() {
                    t.base = t.limit;
                }
            }
        }
        Available::MinContent => {}
    }

    // §12.7: flexible tracks.
    let flexible: Vec<usize> = (0..ts.len())
        .filter(|&i| flex_factor(&ts[i].size).is_some())
        .collect();
    if !flexible.is_empty() {
        let fr = match available {
            Available::Definite(avail) => {
                let mut inflexible = vec![false; ts.len()];
                let mut fr = 0.0;
                for _ in 0..=flexible.len() {
                    let used: f32 = (0..ts.len())
                        .filter(|&i| flex_factor(&ts[i].size).is_none() || inflexible[i])
                        .map(|i| ts[i].base)
                        .sum();
                    let leftover = avail - used - gaps(ts.len());
                    let factors: f32 = flexible
                        .iter()
                        .filter(|&&i| !inflexible[i])
                        .map(|&i| flex_factor(&ts[i].size).unwrap_or(0.0))
                        .sum();
                    fr = leftover.max(0.0) / factors.max(1.0);
                    let mut changed = false;
                    for &i in &flexible {
                        let f = flex_factor(&ts[i].size).unwrap_or(0.0);
                        if !inflexible[i] && fr * f < ts[i].base {
                            inflexible[i] = true;
                            changed = true;
                        }
                    }
                    if !changed {
                        break;
                    }
                }
                fr
            }
            Available::MinContent => 0.0,
            Available::MaxContent => flexible
                .iter()
                .map(|&i| {
                    let f = flex_factor(&ts[i].size).unwrap_or(0.0);
                    if f > 1.0 { ts[i].base / f } else { ts[i].base }
                })
                .fold(0.0, f32::max),
        };
        for &i in &flexible {
            let f = flex_factor(&ts[i].size).unwrap_or(0.0);
            ts[i].base = ts[i].base.max(sanitize(fr * f));
        }
    }

    // §12.8: stretch `auto` tracks.
    if stretch && let Available::Definite(avail) = available {
        let free = avail - total(&ts);
        let autos: Vec<usize> = (0..ts.len())
            .filter(|&i| matches!(ts[i].size.max(), TrackBreadth::Auto))
            .collect();
        if free > 0.0 && !autos.is_empty() {
            let share = free / autos.len() as f32;
            for i in autos {
                ts[i].base += share;
            }
        }
    }

    ts.into_iter().map(|t| sanitize(t.base).max(0.0)).collect()
}

// ----- step 4: alignment -----------------------------------------------------------

fn justify_tracks(j: JustifyContent) -> Option<Distribution> {
    Some(match j {
        JustifyContent::Normal => return None,
        JustifyContent::FlexStart | JustifyContent::Start | JustifyContent::Left => {
            Distribution::Start
        }
        JustifyContent::FlexEnd | JustifyContent::End | JustifyContent::Right => Distribution::End,
        JustifyContent::Center => Distribution::Center,
        JustifyContent::SpaceBetween => Distribution::SpaceBetween,
        JustifyContent::SpaceAround => Distribution::SpaceAround,
        JustifyContent::SpaceEvenly => Distribution::SpaceEvenly,
    })
}

fn align_tracks(a: AlignContent) -> Option<Distribution> {
    Some(match a {
        AlignContent::Normal | AlignContent::Stretch => return None,
        AlignContent::FlexStart => Distribution::Start,
        AlignContent::FlexEnd => Distribution::End,
        AlignContent::Center => Distribution::Center,
        AlignContent::SpaceBetween => Distribution::SpaceBetween,
        AlignContent::SpaceAround => Distribution::SpaceAround,
        AlignContent::SpaceEvenly => Distribution::SpaceEvenly,
    })
}

/// Track start positions: `distribution` of the free space (if any) and
/// the gaps.
fn positions(sizes: &[f32], gap: f32, free: f32, distribution: Option<Distribution>) -> Vec<f32> {
    let (mut pos, between) = match distribution {
        Some(d) => distribute(free, sizes.len(), d),
        None => (0.0, 0.0),
    };
    sizes
        .iter()
        .map(|&s| {
            let p = pos;
            pos += s + gap + between;
            sanitize(p)
        })
        .collect()
}

/// Where an item's margin box goes within its area's `area` length on one
/// axis, and the used margins: `auto` margins absorb free space first,
/// then `align` positions it. `size` is the item's border-box size.
fn self_offset(
    align: AlignItems,
    margins: (Option<f32>, Option<f32>),
    area: f32,
    size: f32,
) -> (f32, f32, f32) {
    let used = margins.0.unwrap_or(0.0) + margins.1.unwrap_or(0.0);
    let free = area - size - used;
    let f = free.max(0.0);
    match margins {
        (None, None) => (0.0, f / 2.0, f / 2.0),
        (None, Some(e)) => (0.0, f, e),
        (Some(s), None) => (0.0, s, f),
        (Some(s), Some(e)) => {
            let offset = match align {
                AlignItems::FlexEnd => free,
                AlignItems::Center => free / 2.0,
                _ => 0.0,
            };
            (offset, s, e)
        }
    }
}

// ----- the container ----------------------------------------------------------------

/// A grid axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Axis {
    Columns,
    Rows,
}

/// The parent's tracks a subgrid spans on one axis: their sizes (the
/// edge ones less the subgrid's own margin, border and padding) and gap.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct SubgridAxis {
    pub(crate) sizes: Vec<f32>,
    pub(crate) gap: f32,
    /// The parent's names for the lines the subgrid spans (one more
    /// than `sizes`), which its items can use too.
    pub(crate) names: Vec<Vec<String>>,
}

/// A subgrid's own gap on an axis: its `gap` if it sets one (a zero gap
/// counts as `normal`, which keeps the parent's), else the parent's.
fn subgrid_gap(a: &SubgridAxis, own_gap: f32) -> f32 {
    if own_gap > 0.0 { own_gap } else { a.gap }
}

/// The track sizes a subgrid uses: its parent's, less half the difference
/// between its own gap and the parent's on each inner side.
fn subgrid_sizes(a: &SubgridAxis, own_gap: f32) -> Vec<f32> {
    let extra = (subgrid_gap(a, own_gap) - a.gap) / 2.0;
    let n = a.sizes.len();
    a.sizes
        .iter()
        .enumerate()
        .map(|(i, &s)| {
            let sides = usize::from(i > 0) + usize::from(i + 1 < n);
            (s - extra * sides as f32).max(0.0)
        })
        .collect()
}

/// The names of `lines` of a grid axis with line names `names`, for a
/// subgrid spanning tracks `tracks`.
fn span_names(names: &[Vec<String>], tracks: &Range<usize>) -> Vec<Vec<String>> {
    (tracks.start..=tracks.end)
        .map(|i| names.get(i).cloned().unwrap_or_default())
        .collect()
}

/// What a subgrid takes from its parent grid, per axis.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct SubgridTracks {
    pub(crate) columns: Option<SubgridAxis>,
    pub(crate) rows: Option<SubgridAxis>,
}

/// One grid item during layout.
struct GridItem {
    bx: BoxIdx,
    rows: Range<usize>,
    columns: Range<usize>,
}

/// The container's grid, placed.
struct Grid {
    rows: Vec<Track>,
    columns: Vec<Track>,
    items: Vec<GridItem>,
    /// Each line's names, in final (placed) line numbers.
    row_names: Vec<Vec<String>>,
    column_names: Vec<Vec<String>>,
    auto_fit_columns: Option<Range<usize>>,
    auto_fit_rows: Option<Range<usize>>,
}

/// Implicit track `i` of `auto` (cycling), where `i` counts from the
/// grid's first track and `offset` explicit-grid lines precede it.
fn implicit(auto: &[Track], i: isize) -> Track {
    if auto.is_empty() {
        return TrackSize::Single(TrackBreadth::Auto);
    }
    let n = auto.len() as isize;
    auto[(i.rem_euclid(n)) as usize].clone()
}

impl Ctx<'_> {
    /// Steps 1 and 2 for container `bx`: its explicit grid at the given
    /// definite sizes, its items, and their areas.
    fn build_grid(&mut self, bx: BoxIdx, width: Option<f32>, height: Option<f32>) -> Grid {
        let style = self.bt.get(bx).style.clone();
        let column_gap = width.map_or(0.0, |w| resolve_lp(style.column_gap, w).max(0.0));
        let row_gap = resolve_lp(style.row_gap, height.unwrap_or(0.0)).max(0.0);
        let mut columns = expand_tracks(&style.grid_template_columns, width, column_gap);
        let mut rows = expand_tracks(&style.grid_template_rows, height, row_gap);
        // A subgrid's tracks on a subgridded axis are its parent's; with a
        // gap of its own, each loses half the difference on its inner
        // sides (CSS Grid 2 §9.2).
        let inherited = |axis: &Option<SubgridAxis>, subgrid: bool, own_gap: f32| {
            axis.as_ref().filter(|_| subgrid).map(|a| ExplicitAxis {
                tracks: subgrid_sizes(a, own_gap)
                    .into_iter()
                    .map(|s| TrackSize::Single(TrackBreadth::Length(LengthPct::Px(s))))
                    .collect(),
                names: if a.names.len() == a.sizes.len() + 1 {
                    a.names.clone()
                } else {
                    vec![Vec::new(); a.sizes.len() + 1]
                },
                auto_fit: None,
            })
        };
        let parent = self.subgrid_tracks.get(&bx).cloned().unwrap_or_default();
        let sub_columns = inherited(
            &parent.columns,
            self.is_subgrid(bx, Axis::Columns),
            column_gap,
        );
        let sub_rows = inherited(&parent.rows, self.is_subgrid(bx, Axis::Rows), row_gap);
        if let Some(c) = &sub_columns {
            columns = c.clone();
        }
        if let Some(r) = &sub_rows {
            rows = r.clone();
        }
        if let Some(areas) = &style.grid_template_areas {
            add_area_names(
                areas,
                &mut rows,
                &mut columns,
                &style.grid_auto_rows,
                &style.grid_auto_columns,
            );
        }

        let children: Vec<BoxIdx> = self
            .bt
            .get(bx)
            .children
            .iter()
            .copied()
            .filter(|&c| !self.bt.get(c).kind.is_placeholder())
            .collect();
        let placements: Vec<Placement> = children
            .iter()
            .map(|&c| {
                let s = &self.bt.get(c).style;
                Placement {
                    row: resolve_span(&s.grid_row_start, &s.grid_row_end, &rows.names),
                    column: resolve_span(&s.grid_column_start, &s.grid_column_end, &columns.names),
                }
            })
            .collect();
        let placed = place_items(
            &placements,
            (rows.tracks.len(), columns.tracks.len()),
            style.grid_auto_flow.column,
            style.grid_auto_flow.dense,
        );

        // Implicit tracks before (counting back from the explicit grid)
        // and after it use `grid-auto-*`.
        let full =
            |explicit: &[Track], count: usize, offset: usize, auto: &[Track]| -> Vec<Track> {
                (0..count.max(explicit.len() + offset))
                    .map(|i| {
                        let e = i as isize - offset as isize;
                        if e >= 0 && (e as usize) < explicit.len() {
                            explicit[e as usize].clone()
                        } else if e < 0 {
                            implicit(auto, e)
                        } else {
                            implicit(auto, e - explicit.len() as isize)
                        }
                    })
                    .take(MAX_TRACKS)
                    .collect()
            };
        let row_tracks = full(
            &rows.tracks,
            placed.rows,
            placed.row_offset,
            &style.grid_auto_rows,
        );
        let column_tracks = full(
            &columns.tracks,
            placed.columns,
            placed.column_offset,
            &style.grid_auto_columns,
        );
        let shift = |r: Option<Range<usize>>, by: usize| r.map(|r| r.start + by..r.end + by);
        // A subgridded axis has no implicit tracks: items are clamped
        // into the explicit ones.
        let clamp = |r: Range<usize>, offset: usize, n: usize| {
            let start = r.start.saturating_sub(offset).min(n.saturating_sub(1));
            let end = r
                .end
                .saturating_sub(offset)
                .clamp(start + 1, n.max(start + 1));
            start..end
        };
        let (row_tracks, row_n) = match &sub_rows {
            Some(r) => (r.tracks.clone(), Some(r.tracks.len())),
            None => (row_tracks, None),
        };
        let (column_tracks, column_n) = match &sub_columns {
            Some(c) => (c.tracks.clone(), Some(c.tracks.len())),
            None => (column_tracks, None),
        };
        // Line names in placed line numbers: shifted past implicit tracks
        // before the explicit grid (which a subgridded axis has none of).
        let placed_names = |names: &[Vec<String>], offset: usize, subgridded: bool| {
            let offset = if subgridded { 0 } else { offset };
            let mut out = vec![Vec::new(); offset];
            out.extend(names.iter().cloned());
            out
        };
        let row_names = placed_names(&rows.names, placed.row_offset, sub_rows.is_some());
        let column_names =
            placed_names(&columns.names, placed.column_offset, sub_columns.is_some());
        Grid {
            row_names,
            column_names,
            items: children
                .into_iter()
                .zip(placed.areas)
                .map(|(bx, (rows, columns))| GridItem {
                    bx,
                    rows: match row_n {
                        Some(n) => clamp(rows, placed.row_offset, n),
                        None => rows,
                    },
                    columns: match column_n {
                        Some(n) => clamp(columns, placed.column_offset, n),
                        None => columns,
                    },
                })
                .collect(),
            rows: row_tracks,
            columns: column_tracks,
            auto_fit_columns: shift(columns.auto_fit, placed.column_offset),
            auto_fit_rows: shift(rows.auto_fit, placed.row_offset),
        }
    }

    /// Row contributions of the items of row subgrid `bx`, `width` wide,
    /// nested `depth` subgrids deep, which spans the outer grid's rows
    /// `outer`. Deeper subgrids recurse, a few levels at most.
    #[allow(clippy::too_many_arguments)]
    fn nested_row_contributions(
        &mut self,
        bx: BoxIdx,
        outer: Range<usize>,
        width: f32,
        row_gap: f32,
        names: Vec<Vec<String>>,
        depth: usize,
        out: &mut Vec<Contribution>,
    ) {
        let n = outer.len();
        self.subgrid_tracks.entry(bx).or_default().rows = Some(SubgridAxis {
            sizes: vec![0.0; n],
            gap: row_gap,
            names,
        });
        let s = self.bt.get(bx).style.clone();
        let inner = self.build_grid(bx, Some(width), None);
        let padding = resolve_edges(&s.padding, width);
        let border = border_edges(&s.border_width);
        let margin = |v: Size| resolve_size(v, width).unwrap_or(0.0);
        let start_edge = margin(s.margin.top) + border.top + padding.top;
        let end_edge = margin(s.margin.bottom) + border.bottom + padding.bottom;
        let own_gap = resolve_lp(s.row_gap, 0.0).max(0.0);
        let gap_extra = ((own_gap - row_gap) / 2.0).max(0.0);
        let effective_gap = if own_gap > 0.0 { own_gap } else { row_gap };
        for sub in &inner.items {
            let ss = self.bt.get(sub.bx).style.clone();
            let justify = match ss.justify_self.unwrap_or(s.justify_items) {
                AlignItems::Baseline => AlignItems::FlexStart,
                a => a,
            };
            let sw = self.item_width(sub.bx, width, justify);
            let tracks = outer.start + sub.rows.start..(outer.start + sub.rows.end).min(outer.end);
            if tracks.is_empty() {
                continue;
            }
            if self.is_subgrid(sub.bx, Axis::Rows) && depth < 4 {
                let names = span_names(&inner.row_names, &sub.rows);
                self.nested_row_contributions(
                    sub.bx,
                    tracks,
                    sw,
                    effective_gap,
                    names,
                    depth + 1,
                    out,
                );
                continue;
            }
            let sp = resolve_edges(&ss.padding, width);
            let sb = border_edges(&ss.border_width);
            let sm = |v: Size| resolve_size(v, width).unwrap_or(0.0);
            let edges =
                sp.top + sp.bottom + sb.top + sb.bottom + sm(ss.margin.top) + sm(ss.margin.bottom);
            let h = self
                .measure_block_at(sub.bx, sw, BlockHeight::Auto, width, None)
                .height
                + edges
                + if sub.rows.start == 0 {
                    start_edge
                } else {
                    gap_extra
                }
                + if sub.rows.end >= n {
                    end_edge
                } else {
                    gap_extra
                };
            out.push(Contribution {
                tracks,
                min_content: h,
                max_content: h,
                minimum: h,
                auto_minimum: true,
            });
        }
    }

    /// An item's horizontal edges (padding, border, margins) and whether
    /// either margin is `auto`.
    fn item_horizontal(&self, bx: BoxIdx, cb: Option<f32>) -> f32 {
        let (p, b, ml, mr) = inline_edges(&self.bt.get(bx).style, cb);
        p.left + p.right + b.left + b.right + ml + mr
    }

    /// Column contributions of every item. A subgrid contributes its
    /// items instead, in the tracks they span (§9).
    fn column_contributions(
        &mut self,
        grid: &Grid,
        cb: Option<f32>,
        gap: f32,
    ) -> Vec<Contribution> {
        let mut out = Vec::with_capacity(grid.items.len());
        for item in &grid.items {
            if self.is_subgrid(item.bx, Axis::Columns) {
                let n = item.columns.len();
                self.subgrid_tracks.entry(item.bx).or_default().columns = Some(SubgridAxis {
                    sizes: vec![0.0; n],
                    gap,
                    names: span_names(&grid.column_names, &item.columns),
                });
                let inner = self.build_grid(item.bx, None, None);
                let (p, b, ml, mr) = inline_edges(&self.bt.get(item.bx).style, cb);
                let (start_edge, end_edge) = (ml + b.left + p.left, mr + b.right + p.right);
                for sub in &inner.items {
                    let mut c = self.item_column_contribution(sub.bx, sub.columns.clone(), None);
                    let extra = if sub.columns.start == 0 {
                        start_edge
                    } else {
                        0.0
                    } + if sub.columns.end >= n { end_edge } else { 0.0 };
                    c.min_content += extra;
                    c.max_content += extra;
                    c.minimum += extra;
                    c.tracks = item.columns.start + sub.columns.start
                        ..(item.columns.start + sub.columns.end).min(item.columns.end);
                    out.push(c);
                }
                continue;
            }
            out.push(self.item_column_contribution(item.bx, item.columns.clone(), cb));
        }
        out
    }

    /// Whether grid item `bx` is a subgrid on `axis`.
    fn is_subgrid(&self, bx: BoxIdx, axis: Axis) -> bool {
        let node = self.bt.get(bx);
        node.kind.is_grid()
            && match axis {
                Axis::Columns => node.style.grid_template_columns.subgrid,
                Axis::Rows => node.style.grid_template_rows.subgrid,
            }
    }

    /// One item's column contribution, in `tracks`.
    fn item_column_contribution(
        &mut self,
        bx: BoxIdx,
        tracks: Range<usize>,
        cb: Option<f32>,
    ) -> Contribution {
        {
            {
                let item_bx = bx;
                let style = self.bt.get(item_bx).style.clone();
                let edges = self.item_horizontal(item_bx, cb);
                let (sizing, _) = box_sizing_edges(&style, cb.unwrap_or(0.0));
                // Percentages are of the grid area, which is what is being
                // sized: they contribute as `auto` (as browsers do).
                let specified = match style.width {
                    Size::Length(l) if !l.has_percent() => {
                        content_size(Some(resolve_lp(l, cb.unwrap_or(0.0))), sizing)
                    }
                    _ => None,
                };
                let (min_c, max_c) = match specified {
                    Some(w) => (w, w),
                    None => self.intrinsic_widths(item_bx),
                };
                let min_w = content_size(resolve_size_indefinite(style.min_width, cb), sizing);
                let max_w = content_size(resolve_max(style.max_width, cb), sizing);
                let clamp = |v: f32| clamp_min_max(v, min_w, max_w);
                // §6.6: the automatic minimum is the min-content size,
                // except for scroll containers.
                let minimum = match style.min_width {
                    Size::Auto if style.is_scroll_container() => 0.0,
                    Size::Auto => clamp(min_c),
                    _ => min_w.unwrap_or(0.0),
                };
                Contribution {
                    tracks,
                    min_content: clamp(min_c) + edges,
                    max_content: clamp(max_c) + edges,
                    minimum: minimum + edges,
                    auto_minimum: style.min_width == Size::Auto,
                }
            }
        }
    }

    /// The width an item lays out at in an area `area` wide: stretched,
    /// specified, or fit-content.
    fn item_width(&mut self, bx: BoxIdx, area: f32, justify: AlignItems) -> f32 {
        let style = self.bt.get(bx).style.clone();
        let (p, b, ml, mr) = inline_edges(&style, Some(area));
        let edges = p.left + p.right + b.left + b.right;
        let margins = ml + mr;
        let (sizing, _) = box_sizing_edges(&style, area);
        let min_w = content_size(resolve_size(style.min_width, area), sizing);
        let max_w = content_size(resolve_max(style.max_width, Some(area)), sizing);
        let auto_margin =
            matches!(style.margin.left, Size::Auto) || matches!(style.margin.right, Size::Auto);
        let replaced = matches!(self.bt.get(bx).kind, Kind::Image(_) | Kind::BlockImage(_));
        let available = (area - margins - edges).max(0.0);
        let width = match content_size(resolve_size(style.width, area), sizing) {
            Some(w) => w,
            None if replaced => {
                let image = match &self.bt.get(bx).kind {
                    Kind::Image(i) | Kind::BlockImage(i) => i.clone(),
                    _ => unreachable!("checked above"),
                };
                let basis = self.percent_heights.get(&bx).copied();
                crate::replaced::replaced_size(&style, image.intrinsic(), Some(area), basis).0
            }
            None if let Some(keyword) = style.width_content => {
                let (min_c, max_c) = self.intrinsic_widths(bx);
                crate::block::keyword_width(keyword, min_c, max_c, available)
            }
            None if matches!(justify, AlignItems::Normal | AlignItems::Stretch) && !auto_margin => {
                available
            }
            None => {
                let (min_c, max_c) = self.intrinsic_widths(bx);
                min_c.max(available).min(max_c)
            }
        };
        sanitize(clamp_min_max(width, min_w, max_w)).max(0.0)
    }

    /// Lay out the items of grid container `bx` (layout box `id`) into a
    /// content box `width` wide and, if definite, `height` tall.
    pub(crate) fn layout_grid(
        &mut self,
        bx: BoxIdx,
        id: LayoutBoxId,
        width: f32,
        height: Option<f32>,
        min_height: f32,
        max_height: Option<f32>,
    ) -> ContentOut {
        let style = self.bt.get(bx).style.clone();
        self.note_percent_heights(bx, height);
        let grid = self.build_grid(bx, Some(width), height);
        let parent = self.subgrid_tracks.get(&bx).cloned().unwrap_or_default();
        let own_column_gap = resolve_lp(style.column_gap, width).max(0.0);
        let own_row_gap = resolve_lp(style.row_gap, height.unwrap_or(0.0)).max(0.0);
        let column_gap = match &parent.columns {
            Some(a) if self.is_subgrid(bx, Axis::Columns) => subgrid_gap(a, own_column_gap),
            _ => own_column_gap,
        };
        let row_gap = match &parent.rows {
            Some(a) if self.is_subgrid(bx, Axis::Rows) => subgrid_gap(a, own_row_gap),
            _ => own_row_gap,
        };

        // Columns.
        let mut columns = grid.columns.clone();
        let occupied = |range: &Option<Range<usize>>, axis: &dyn Fn(&GridItem) -> Range<usize>| {
            range.clone().map(|r| {
                r.filter(|&i| !grid.items.iter().any(|it| axis(it).contains(&i)))
                    .collect::<Vec<usize>>()
            })
        };
        // `auto-fit`: empty repeated tracks collapse.
        let collapsed_columns =
            occupied(&grid.auto_fit_columns, &|it| it.columns.clone()).unwrap_or_default();
        for &i in &collapsed_columns {
            columns[i] = TrackSize::Single(TrackBreadth::Length(LengthPct::ZERO));
        }
        let contributions = self.column_contributions(&grid, Some(width), column_gap);
        let stretch_columns = matches!(style.justify_content, JustifyContent::Normal);
        let column_sizes = size_tracks(
            &columns,
            &contributions,
            Available::Definite(width),
            column_gap,
            stretch_columns,
        );
        let columns_total: f32 = column_sizes.iter().sum::<f32>()
            + column_gap * column_sizes.len().saturating_sub(1) as f32;
        let column_pos = positions(
            &column_sizes,
            column_gap,
            width - columns_total,
            justify_tracks(style.justify_content),
        );
        let area_width = |r: &Range<usize>| -> f32 {
            if r.is_empty() {
                return 0.0;
            }
            let end = r.end - 1;
            (column_pos[end] + column_sizes[end] - column_pos[r.start]).max(0.0)
        };

        // Rows, from items measured at their column widths.
        let justify_of = |s: &ComputedStyle| match s.justify_self.unwrap_or(style.justify_items) {
            AlignItems::Baseline => AlignItems::FlexStart,
            a => a,
        };
        let align_of = |s: &ComputedStyle| match s.align_self.unwrap_or(style.align_items) {
            AlignItems::Baseline => AlignItems::FlexStart,
            a => a,
        };
        // Subgrids get the column tracks they span.
        for item in &grid.items {
            if self.is_subgrid(item.bx, Axis::Columns) && !item.columns.is_empty() {
                let (p, b, ml, mr) =
                    inline_edges(&self.bt.get(item.bx).style, Some(area_width(&item.columns)));
                let mut sizes = column_sizes[item.columns.clone()].to_vec();
                if let Some(first) = sizes.first_mut() {
                    *first = (*first - ml - b.left - p.left).max(0.0);
                }
                if let Some(last) = sizes.last_mut() {
                    *last = (*last - mr - b.right - p.right).max(0.0);
                }
                self.subgrid_tracks.entry(item.bx).or_default().columns = Some(SubgridAxis {
                    sizes,
                    gap: column_gap,
                    names: span_names(&grid.column_names, &item.columns),
                });
            }
        }
        let mut widths = Vec::with_capacity(grid.items.len());
        let mut row_contributions = Vec::with_capacity(grid.items.len());
        for item in &grid.items {
            let s = self.bt.get(item.bx).style.clone();
            let area = area_width(&item.columns);
            let w = self.item_width(item.bx, area, justify_of(&s));
            widths.push(w);
            if self.is_subgrid(item.bx, Axis::Rows) {
                // Its items contribute to the rows they span.
                let n = item.rows.len();
                self.subgrid_tracks.entry(item.bx).or_default().rows = Some(SubgridAxis {
                    sizes: vec![0.0; n],
                    gap: row_gap,
                    names: span_names(&grid.row_names, &item.rows),
                });
                let inner = self.build_grid(item.bx, Some(w), None);
                let padding = resolve_edges(&s.padding, area);
                let border = border_edges(&s.border_width);
                let margin = |v: Size| resolve_size(v, area).unwrap_or(0.0);
                let start_edge = margin(s.margin.top) + border.top + padding.top;
                let end_edge = margin(s.margin.bottom) + border.bottom + padding.bottom;
                // Its own row gap, past the parent's, is extra margin on
                // its items' inner sides.
                let own_gap = resolve_lp(s.row_gap, 0.0).max(0.0);
                let gap_extra = ((own_gap - row_gap) / 2.0).max(0.0);
                let sub_columns = self.is_subgrid(item.bx, Axis::Columns);
                for sub in &inner.items {
                    let sub_area = if sub_columns {
                        let start = item.columns.start + sub.columns.start;
                        let end = (item.columns.start + sub.columns.end).min(item.columns.end);
                        area_width(&(start..end))
                    } else {
                        w
                    };
                    let ss = self.bt.get(sub.bx).style.clone();
                    let sw = self.item_width(sub.bx, sub_area, justify_of(&ss));
                    let tracks = item.rows.start + sub.rows.start
                        ..(item.rows.start + sub.rows.end).min(item.rows.end);
                    // A subgrid in the subgrid: its items reach these rows too.
                    if self.is_subgrid(sub.bx, Axis::Rows) && !tracks.is_empty() {
                        let names = span_names(&inner.row_names, &sub.rows);
                        self.nested_row_contributions(
                            sub.bx,
                            tracks,
                            sw,
                            row_gap,
                            names,
                            1,
                            &mut row_contributions,
                        );
                        continue;
                    }
                    let sp = resolve_edges(&ss.padding, sub_area);
                    let sb = border_edges(&ss.border_width);
                    let sm = |v: Size| resolve_size(v, sub_area).unwrap_or(0.0);
                    let outer = sp.top
                        + sp.bottom
                        + sb.top
                        + sb.bottom
                        + sm(ss.margin.top)
                        + sm(ss.margin.bottom);
                    let h = self
                        .measure_block_at(sub.bx, sw, BlockHeight::Auto, sub_area, None)
                        .height
                        + outer
                        + if sub.rows.start == 0 {
                            start_edge
                        } else {
                            gap_extra
                        }
                        + if sub.rows.end >= n {
                            end_edge
                        } else {
                            gap_extra
                        };
                    row_contributions.push(Contribution {
                        tracks: item.rows.start + sub.rows.start
                            ..(item.rows.start + sub.rows.end).min(item.rows.end),
                        min_content: h,
                        max_content: h,
                        minimum: h,
                        auto_minimum: true,
                    });
                }
                continue;
            }
            let padding = resolve_edges(&s.padding, area);
            let border = border_edges(&s.border_width);
            let margin = |v: Size| resolve_size(v, area).unwrap_or(0.0);
            let outer = padding.top
                + padding.bottom
                + border.top
                + border.bottom
                + margin(s.margin.top)
                + margin(s.margin.bottom);
            let h = self
                .measure_block_at(item.bx, w, BlockHeight::Auto, area, None)
                .height;
            row_contributions.push(Contribution {
                tracks: item.rows.clone(),
                min_content: h + outer,
                max_content: h + outer,
                minimum: h + outer,
                auto_minimum: s.min_height == Size::Auto,
            });
        }
        let mut rows = grid.rows.clone();
        let collapsed_rows =
            occupied(&grid.auto_fit_rows, &|it| it.rows.clone()).unwrap_or_default();
        for &i in &collapsed_rows {
            rows[i] = TrackSize::Single(TrackBreadth::Length(LengthPct::ZERO));
        }
        let stretch_rows = matches!(
            style.align_content,
            AlignContent::Normal | AlignContent::Stretch
        );
        let row_available = match height {
            Some(h) => Available::Definite(h),
            None => Available::MaxContent,
        };
        let row_sizes = size_tracks(
            &rows,
            &row_contributions,
            row_available,
            row_gap,
            stretch_rows,
        );
        let rows_total: f32 =
            row_sizes.iter().sum::<f32>() + row_gap * row_sizes.len().saturating_sub(1) as f32;
        // An auto height is the rows' total, clamped.
        let content_height =
            height.unwrap_or_else(|| clamp_min_max(rows_total, Some(min_height), max_height));
        let row_pos = positions(
            &row_sizes,
            row_gap,
            content_height - rows_total,
            align_tracks(style.align_content),
        );
        let area_height = |r: &Range<usize>| -> f32 {
            if r.is_empty() {
                return 0.0;
            }
            let end = r.end - 1;
            (row_pos[end] + row_sizes[end] - row_pos[r.start]).max(0.0)
        };

        // Subgrids get the row tracks they span.
        for item in &grid.items {
            if self.is_subgrid(item.bx, Axis::Rows) && !item.rows.is_empty() {
                let s = self.bt.get(item.bx).style.clone();
                let aw = area_width(&item.columns);
                let padding = resolve_edges(&s.padding, aw);
                let border = border_edges(&s.border_width);
                let margin = |v: Size| resolve_size(v, aw).unwrap_or(0.0);
                let mut sizes = row_sizes[item.rows.clone()].to_vec();
                if let Some(first) = sizes.first_mut() {
                    *first = (*first - margin(s.margin.top) - border.top - padding.top).max(0.0);
                }
                if let Some(last) = sizes.last_mut() {
                    *last =
                        (*last - margin(s.margin.bottom) - border.bottom - padding.bottom).max(0.0);
                }
                self.subgrid_tracks.entry(item.bx).or_default().rows = Some(SubgridAxis {
                    sizes,
                    gap: row_gap,
                    names: span_names(&grid.row_names, &item.rows),
                });
            }
        }

        // Lay each item out in its area.
        let mut first_baseline: Option<(usize, usize, f32)> = None;
        for (k, item) in grid.items.iter().enumerate() {
            let s = self.bt.get(item.bx).style.clone();
            let (aw, ah) = (area_width(&item.columns), area_height(&item.rows));
            let (ax, ay) = (
                column_pos.get(item.columns.start).copied().unwrap_or(0.0),
                row_pos.get(item.rows.start).copied().unwrap_or(0.0),
            );
            let padding = resolve_edges(&s.padding, aw);
            let border = border_edges(&s.border_width);
            let margin = |v: Size| resolve_size(v, aw);
            let (mt, mb) = (margin(s.margin.top), margin(s.margin.bottom));
            let (ml, mr) = (margin(s.margin.left), margin(s.margin.right));
            let v_edges = padding.top + padding.bottom + border.top + border.bottom;
            let h_edges = padding.left + padding.right + border.left + border.right;
            let align = align_of(&s);
            let (_, sizing_h) = box_sizing_edges(&s, aw);
            let auto_height = matches!(s.height, Size::Auto);
            let replaced = matches!(
                self.bt.get(item.bx).kind,
                Kind::Image(_) | Kind::BlockImage(_)
            );
            let stretched = auto_height
                && !replaced
                && mt.is_some()
                && mb.is_some()
                && matches!(align, AlignItems::Normal | AlignItems::Stretch);
            let block_height = if stretched {
                let min_h = content_size(resolve_size_indefinite(s.min_height, Some(ah)), sizing_h);
                let max_h = content_size(resolve_max(s.max_height, Some(ah)), sizing_h);
                let h = (ah - mt.unwrap_or(0.0) - mb.unwrap_or(0.0) - v_edges).max(0.0);
                BlockHeight::Definite(clamp_min_max(h, min_h, max_h))
            } else {
                BlockHeight::Auto
            };
            let out = self.layout_block_at(item.bx, widths[k], block_height, aw, Some(ah));
            let border_h = out.height + v_edges;
            let border_w = widths[k] + h_edges;
            let (y_off, m_top, m_bottom) = self_offset(align, (mt, mb), ah, border_h);
            let (x_off, m_left, m_right) = self_offset(justify_of(&s), (ml, mr), aw, border_w);
            let b = self.get_mut(out.id);
            b.margin.top = m_top;
            b.margin.bottom = m_bottom;
            b.margin.left = m_left;
            b.margin.right = m_right;
            b.content.x = sanitize(ax + x_off + m_left + border.left + padding.left);
            b.content.y = sanitize(ay + y_off + m_top + border.top + padding.top);
            let top = b.content.y - padding.top - border.top;
            self.get_mut(id).children.push(out.id);
            // The grid's first baseline: the first item, in grid order, of
            // the first row that has one.
            if let Some(base) = out.first_baseline {
                let key = (item.rows.start, item.columns.start);
                if first_baseline.is_none_or(|(r, c, _)| key < (r, c)) {
                    first_baseline = Some((key.0, key.1, top + base));
                }
            }
        }

        for &c in &self.bt.get(bx).children.clone() {
            if let Kind::Placeholder { target, .. } = self.bt.get(c).kind {
                self.push_placeholder(id, target, 0.0, 0.0);
            }
        }

        let baseline = first_baseline.map(|(_, _, b)| b);
        ContentOut {
            height: sanitize(rows_total).max(0.0),
            top_through: MarginSet::default(),
            bottom_through: MarginSet::default(),
            empty: grid.items.is_empty(),
            first_baseline: baseline,
            last_baseline: baseline,
        }
    }

    /// `(min-content, max-content)` widths of grid container `bx`: its
    /// columns sized under each constraint, plus the gaps.
    pub(crate) fn grid_intrinsic(&mut self, bx: BoxIdx) -> (f32, f32) {
        let style = self.bt.get(bx).style.clone();
        self.note_percent_heights(bx, None);
        let grid = self.build_grid(bx, None, None);
        let gap = match style.column_gap {
            LengthPct::Px(px) => sanitize(px).max(0.0),
            _ => 0.0,
        };
        let contributions = self.column_contributions(&grid, None, gap);
        let gaps = gap * grid.columns.len().saturating_sub(1) as f32;
        let sum = |a: Available| -> f32 {
            size_tracks(&grid.columns, &contributions, a, gap, false)
                .iter()
                .sum::<f32>()
                + gaps
        };
        let min = sum(Available::MinContent);
        let max = sum(Available::MaxContent).max(min);
        (sanitize(min), sanitize(max))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(v: f32) -> Track {
        TrackSize::Single(TrackBreadth::Length(LengthPct::Px(v)))
    }

    fn fr(v: f32) -> Track {
        TrackSize::Single(TrackBreadth::Flex(v))
    }

    fn auto() -> Track {
        TrackSize::Single(TrackBreadth::Auto)
    }

    fn item(tracks: Range<usize>, min: f32, max: f32) -> Contribution {
        Contribution {
            tracks,
            min_content: min,
            max_content: max,
            minimum: min,
            auto_minimum: true,
        }
    }

    fn list(tracks: Vec<TrackEntry<LengthPct>>) -> TrackList<LengthPct> {
        TrackList {
            entries: tracks,
            subgrid: false,
        }
    }

    #[test]
    fn expand_repeat_and_names() {
        let l = list(vec![
            TrackEntry::Names(vec!["a".into()]),
            TrackEntry::Repeat(
                RepeatCount::Count(2),
                vec![
                    TrackEntry::Track(px(10.0)),
                    TrackEntry::Names(vec!["x".into()]),
                ],
            ),
        ]);
        let e = expand_tracks(&l, None, 0.0);
        assert_eq!(e.tracks.len(), 2);
        assert_eq!(
            e.names,
            [vec!["a".to_owned()], vec!["x".into()], vec!["x".into()]]
        );
    }

    #[test]
    fn auto_fill_counts_what_fits() {
        let l = list(vec![TrackEntry::Repeat(
            RepeatCount::AutoFill,
            vec![TrackEntry::Track(TrackSize::MinMax(
                TrackBreadth::Length(LengthPct::Px(200.0)),
                TrackBreadth::Flex(1.0),
            ))],
        )]);
        assert_eq!(
            expand_tracks(&l, Some(650.0), 10.0).tracks.len(),
            3,
            "3×200 + 2×10"
        );
        assert_eq!(expand_tracks(&l, Some(619.0), 10.0).tracks.len(), 2);
        assert_eq!(
            expand_tracks(&l, Some(50.0), 10.0).tracks.len(),
            1,
            "at least one"
        );
        assert_eq!(expand_tracks(&l, None, 10.0).tracks.len(), 1, "indefinite");
        let huge = list(vec![TrackEntry::Repeat(
            RepeatCount::Count(10_000),
            vec![TrackEntry::Track(px(1.0))],
        )]);
        assert_eq!(expand_tracks(&huge, None, 0.0).tracks.len(), MAX_TRACKS);
    }

    #[test]
    fn spans_and_lines() {
        let names = vec![vec![], vec!["mid".to_owned()], vec![]];
        let line = |n| GridLine::Line(n, None);
        assert_eq!(resolve_span(&line(1), &line(3), &names), Span::Lines(0, 2));
        assert_eq!(
            resolve_span(&line(3), &line(1), &names),
            Span::Lines(0, 2),
            "swapped"
        );
        assert_eq!(
            resolve_span(&line(-1), &GridLine::Auto, &names),
            Span::Lines(2, 3)
        );
        assert_eq!(
            resolve_span(&GridLine::Span(2, None), &line(3), &names),
            Span::Lines(0, 2)
        );
        assert_eq!(
            resolve_span(&GridLine::Name("mid".into()), &GridLine::Auto, &names),
            Span::Lines(1, 2)
        );
        assert_eq!(
            resolve_span(&GridLine::Auto, &GridLine::Span(3, None), &names),
            Span::Auto(3)
        );
        assert_eq!(
            resolve_span(&GridLine::Name("nope".into()), &GridLine::Auto, &names),
            Span::Auto(1)
        );
        assert_eq!(
            resolve_span(&line(999_999), &GridLine::Span(99_999, None), &names).clone(),
            Span::Lines(LINE_LIMIT, LINE_LIMIT + 1000)
        );
    }

    #[test]
    fn auto_placement_fills_rows() {
        let auto = Placement {
            row: Span::Auto(1),
            column: Span::Auto(1),
        };
        let wide = Placement {
            row: Span::Auto(1),
            column: Span::Auto(2),
        };
        let p = place_items(&[auto, auto, wide, auto], (0, 3), false, false);
        let cells: Vec<(usize, usize)> = p.areas.iter().map(|(r, c)| (r.start, c.start)).collect();
        assert_eq!(
            cells,
            [(0, 0), (0, 1), (1, 0), (1, 2)],
            "sparse: no backfill"
        );
        let p = place_items(&[auto, auto, wide, auto], (0, 3), false, true);
        let cells: Vec<(usize, usize)> = p.areas.iter().map(|(r, c)| (r.start, c.start)).collect();
        assert_eq!(cells, [(0, 0), (0, 1), (1, 0), (0, 2)], "dense backfills");
        assert_eq!((p.rows, p.columns), (2, 3));
    }

    #[test]
    fn definite_and_negative_placements() {
        let fixed = Placement {
            row: Span::Lines(1, 2),
            column: Span::Lines(0, 1),
        };
        let before = Placement {
            row: Span::Lines(-2, -1),
            column: Span::Auto(1),
        };
        let p = place_items(&[fixed, before], (2, 2), false, false);
        assert_eq!(
            p.row_offset, 2,
            "two implicit rows before the explicit grid"
        );
        assert_eq!(p.areas[0].0, 3..4);
        assert_eq!(p.areas[1].0, 0..1);
        assert_eq!(p.rows, 4);
    }

    #[test]
    fn column_flow() {
        let auto = Placement {
            row: Span::Auto(1),
            column: Span::Auto(1),
        };
        let p = place_items(&[auto, auto, auto], (2, 0), true, false);
        let cells: Vec<(usize, usize)> = p.areas.iter().map(|(r, c)| (r.start, c.start)).collect();
        assert_eq!(cells, [(0, 0), (1, 0), (0, 1)]);
    }

    #[test]
    fn placement_is_capped() {
        let far = Placement {
            row: Span::Lines(LINE_LIMIT, LINE_LIMIT + 1000),
            column: Span::Auto(5000),
        };
        let p = place_items(&[far], (0, 0), false, false);
        assert!(
            p.rows <= MAX_TRACKS && p.columns <= MAX_TRACKS,
            "{} {}",
            p.rows,
            p.columns
        );
    }

    #[test]
    fn fixed_fr_and_auto_tracks() {
        let sizes = size_tracks(
            &[px(100.0), fr(1.0), fr(3.0)],
            &[],
            Available::Definite(500.0),
            0.0,
            true,
        );
        assert_eq!(sizes, [100.0, 100.0, 300.0]);
        let sizes = size_tracks(
            &[auto(), auto()],
            &[item(0..1, 50.0, 80.0), item(1..2, 10.0, 20.0)],
            Available::Definite(300.0),
            10.0,
            true,
        );
        // Max-content first (80 + 20), then the rest stretched equally.
        assert_eq!(sizes, [175.0, 115.0]);
        let sizes = size_tracks(
            &[auto(), auto()],
            &[item(0..1, 50.0, 80.0)],
            Available::Definite(300.0),
            0.0,
            false,
        );
        assert_eq!(sizes, [80.0, 0.0], "no stretch");
    }

    #[test]
    fn fr_respects_min_content() {
        // A long word (min-content 300) in a `1fr` column beside `1fr`.
        let sizes = size_tracks(
            &[fr(1.0), fr(1.0)],
            &[item(0..1, 300.0, 300.0)],
            Available::Definite(400.0),
            0.0,
            true,
        );
        assert_eq!(sizes, [300.0, 100.0]);
        // Fractions below one take only part of the space.
        let sizes = size_tracks(
            &[fr(0.25), fr(0.25)],
            &[],
            Available::Definite(400.0),
            0.0,
            true,
        );
        assert_eq!(sizes, [100.0, 100.0]);
    }

    #[test]
    fn spanning_items_grow_intrinsic_tracks() {
        let sizes = size_tracks(
            &[px(50.0), auto(), auto()],
            &[item(0..3, 250.0, 250.0)],
            Available::MaxContent,
            0.0,
            false,
        );
        assert_eq!(sizes, [50.0, 100.0, 100.0]);
    }

    #[test]
    fn spanning_items_fill_tracks_up_to_their_limits_first() {
        // Row 0 holds a 100px item; a 400px item spans rows 0 and 1. Row 0
        // stops at its growth limit and row 1 takes the rest.
        let sizes = size_tracks(
            &[auto(), auto()],
            &[item(0..1, 100.0, 100.0), item(0..2, 400.0, 400.0)],
            Available::Definite(400.0),
            0.0,
            false,
        );
        assert_eq!(sizes, [100.0, 300.0]);
    }

    #[test]
    fn fixed_minimum_fr_tracks_ignore_item_sizes() {
        // `minmax(5px, 1fr)` columns split the space evenly however wide
        // the content spanning them is.
        let mm = TrackSize::MinMax(
            TrackBreadth::Length(LengthPct::Px(5.0)),
            TrackBreadth::Flex(1.0),
        );
        let sizes = size_tracks(
            &[mm.clone(), mm],
            &[item(0..2, 900.0, 900.0)],
            Available::Definite(200.0),
            0.0,
            false,
        );
        assert_eq!(sizes, [100.0, 100.0]);
    }

    #[test]
    fn minmax_and_fit_content() {
        let mm = TrackSize::MinMax(
            TrackBreadth::Length(LengthPct::Px(100.0)),
            TrackBreadth::Flex(1.0),
        );
        let sizes = size_tracks(
            &[mm.clone(), mm],
            &[],
            Available::Definite(150.0),
            0.0,
            true,
        );
        assert_eq!(sizes, [100.0, 100.0], "minimums win over too little space");
        let fit = TrackSize::FitContent(LengthPct::Px(60.0));
        let sizes = size_tracks(
            &[fit],
            &[item(0..1, 20.0, 200.0)],
            Available::Definite(500.0),
            0.0,
            false,
        );
        assert_eq!(sizes, [60.0]);
    }

    #[test]
    fn intrinsic_constraints() {
        let tracks = [auto(), fr(1.0)];
        let items = [item(0..1, 30.0, 90.0), item(1..2, 40.0, 120.0)];
        let min = size_tracks(&tracks, &items, Available::MinContent, 0.0, false);
        let max = size_tracks(&tracks, &items, Available::MaxContent, 0.0, false);
        assert_eq!(min, [30.0, 40.0]);
        assert_eq!(max, [90.0, 120.0]);
    }

    #[test]
    fn hostile_sizes_stay_finite() {
        let sizes = size_tracks(
            &[fr(1e30), fr(1e-30), px(1e30)],
            &[item(0..3, f32::MAX, f32::MAX)],
            Available::Definite(100.0),
            1e30,
            true,
        );
        assert!(
            sizes.iter().all(|s| s.is_finite() && *s >= 0.0),
            "{sizes:?}"
        );
    }
}
