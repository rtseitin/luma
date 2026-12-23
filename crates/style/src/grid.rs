//! Grid values: track lists, areas, lines, and auto-flow, per [CSS Grid
//! Layout 1 §7–§8][grid].
//!
//! [grid]: https://www.w3.org/TR/css-grid-1/
//!
//! Track sizes are generic over their length type: specified values hold
//! [`LengthPercentage`]s (with units like `em`), computed ones
//! [`LengthPct`]s; [`TrackList::map`] converts.

use std::collections::HashMap;

use luma_css::{BlockKind, ComponentValue, LengthPercentage, Token};

/// The largest repetition count kept by `repeat()`; layout caps the
/// number of tracks much lower anyway.
const MAX_REPEAT: u32 = 10_000;

/// A track's minimum or maximum sizing function.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackBreadth<L> {
    /// A length or percentage.
    Length(L),
    /// `<flex>`: a share of the leftover space (`1fr`).
    Flex(f32),
    /// `auto`
    Auto,
    /// `min-content`
    MinContent,
    /// `max-content`
    MaxContent,
}

impl<L> TrackBreadth<L> {
    /// Whether this is a fixed length or percentage.
    pub fn is_fixed(&self) -> bool {
        matches!(self, TrackBreadth::Length(_))
    }

    fn map<M>(&self, f: &mut impl FnMut(&L) -> M) -> TrackBreadth<M> {
        match self {
            TrackBreadth::Length(l) => TrackBreadth::Length(f(l)),
            TrackBreadth::Flex(v) => TrackBreadth::Flex(*v),
            TrackBreadth::Auto => TrackBreadth::Auto,
            TrackBreadth::MinContent => TrackBreadth::MinContent,
            TrackBreadth::MaxContent => TrackBreadth::MaxContent,
        }
    }
}

/// A track sizing function.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackSize<L> {
    /// One breadth for both minimum and maximum (a flexible breadth's
    /// minimum is `auto`).
    Single(TrackBreadth<L>),
    /// `minmax(min, max)`
    MinMax(TrackBreadth<L>, TrackBreadth<L>),
    /// `fit-content(limit)`
    FitContent(L),
}

impl<L: Clone> TrackSize<L> {
    /// The minimum sizing function (§7.2.1: a flexible minimum is `auto`).
    pub fn min(&self) -> TrackBreadth<L> {
        match self {
            TrackSize::Single(TrackBreadth::Flex(_)) => TrackBreadth::Auto,
            TrackSize::Single(b) | TrackSize::MinMax(b, _) => b.clone(),
            TrackSize::FitContent(_) => TrackBreadth::Auto,
        }
    }

    /// The maximum sizing function. `fit-content()` is `max-content`
    /// limited to its argument; callers handle the limit.
    pub fn max(&self) -> TrackBreadth<L> {
        match self {
            TrackSize::Single(b) | TrackSize::MinMax(_, b) => b.clone(),
            TrackSize::FitContent(_) => TrackBreadth::MaxContent,
        }
    }
}

impl<L> TrackSize<L> {
    /// Convert the lengths.
    pub fn map<M>(&self, f: &mut impl FnMut(&L) -> M) -> TrackSize<M> {
        match self {
            TrackSize::Single(b) => TrackSize::Single(b.map(f)),
            TrackSize::MinMax(a, b) => TrackSize::MinMax(a.map(f), b.map(f)),
            TrackSize::FitContent(l) => TrackSize::FitContent(f(l)),
        }
    }

    /// `<fixed-size>`: usable in an auto-repeat.
    fn is_fixed(&self) -> bool {
        match self {
            TrackSize::Single(b) => b.is_fixed(),
            // `minmax(<fixed>, <any>)` or `minmax(<inflexible>, <fixed>)`.
            TrackSize::MinMax(a, b) => {
                a.is_fixed() || (b.is_fixed() && !matches!(a, TrackBreadth::Flex(_)))
            }
            TrackSize::FitContent(_) => false,
        }
    }
}

/// The count of a `repeat()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatCount {
    /// A fixed number of repetitions.
    Count(u32),
    /// `auto-fill`: as many as fit.
    AutoFill,
    /// `auto-fit`: as many as fit, then empty ones collapse.
    AutoFit,
}

/// One entry of a track list.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackEntry<L> {
    /// `[name ...]`: names for the line at this position.
    Names(Vec<String>),
    /// A track.
    Track(TrackSize<L>),
    /// `repeat(count, ...)`, whose entries are names and tracks.
    Repeat(RepeatCount, Vec<TrackEntry<L>>),
}

/// `grid-template-columns`/`-rows`: an empty list is `none`.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackList<L> {
    /// The entries in order. For a subgrid, only line names.
    pub entries: Vec<TrackEntry<L>>,
    /// `subgrid`: the tracks are the parent grid's tracks the box spans.
    pub subgrid: bool,
}

impl<L> Default for TrackList<L> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            subgrid: false,
        }
    }
}

impl<L> TrackList<L> {
    /// Convert the lengths.
    pub fn map<M>(&self, f: &mut impl FnMut(&L) -> M) -> TrackList<M> {
        fn entry<L, M>(e: &TrackEntry<L>, f: &mut impl FnMut(&L) -> M) -> TrackEntry<M> {
            match e {
                TrackEntry::Names(n) => TrackEntry::Names(n.clone()),
                TrackEntry::Track(t) => TrackEntry::Track(t.map(f)),
                TrackEntry::Repeat(c, inner) => {
                    TrackEntry::Repeat(*c, inner.iter().map(|e| entry(e, f)).collect())
                }
            }
        }
        TrackList {
            entries: self.entries.iter().map(|e| entry(e, f)).collect(),
            subgrid: self.subgrid,
        }
    }
}

/// A named grid area: lines are 0-based, `start..end`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridArea {
    /// The name.
    pub name: String,
    /// Row lines.
    pub rows: (usize, usize),
    /// Column lines.
    pub columns: (usize, usize),
}

/// `grid-template-areas`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridAreas {
    /// Number of rows (strings).
    pub rows: usize,
    /// Number of columns (cells per string).
    pub columns: usize,
    /// The named areas.
    pub areas: Vec<GridArea>,
}

/// A grid placement line (`grid-row-start` and friends).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GridLine {
    /// `auto`
    Auto,
    /// A line number, counted from the end when negative, and optionally
    /// the nth line with a name.
    Line(i32, Option<String>),
    /// `span n`, optionally `span n name`.
    Span(u32, Option<String>),
    /// A name alone: an area's line, or the first line with the name.
    Name(String),
}

/// `grid-auto-flow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GridAutoFlow {
    /// `column`: auto-placement fills columns first.
    pub column: bool,
    /// `dense`: auto-placement backfills holes.
    pub dense: bool,
}

// ----- parsing -----------------------------------------------------------------

fn ident(cv: &ComponentValue) -> Option<String> {
    cv.as_ident().map(str::to_ascii_lowercase)
}

/// A non-negative length-percentage.
fn non_negative_lp(cv: &ComponentValue) -> Option<LengthPercentage> {
    LengthPercentage::parse(cv).filter(|l| !l.is_negative())
}

fn parse_breadth(cv: &ComponentValue) -> Option<TrackBreadth<LengthPercentage>> {
    match cv {
        ComponentValue::Token(Token::Dimension { value, unit, .. })
            if unit.eq_ignore_ascii_case("fr") =>
        {
            (*value >= 0.0 && value.is_finite()).then_some(TrackBreadth::Flex(*value))
        }
        _ => Some(match ident(cv).as_deref() {
            Some("auto") => TrackBreadth::Auto,
            Some("min-content") => TrackBreadth::MinContent,
            Some("max-content") => TrackBreadth::MaxContent,
            Some(_) => return None,
            None => TrackBreadth::Length(non_negative_lp(cv)?),
        }),
    }
}

/// `<track-size>`.
pub(crate) fn parse_track_size(cv: &ComponentValue) -> Option<TrackSize<LengthPercentage>> {
    if let ComponentValue::Function { name, args } = cv {
        let args: Vec<&ComponentValue> = args.iter().filter(|a| !a.is_whitespace()).collect();
        return match name.to_ascii_lowercase().as_str() {
            "minmax" => match args.as_slice() {
                [a, ComponentValue::Token(Token::Comma), b] => {
                    let min = parse_breadth(a)?;
                    if matches!(min, TrackBreadth::Flex(_)) {
                        return None;
                    }
                    Some(TrackSize::MinMax(min, parse_breadth(b)?))
                }
                _ => None,
            },
            "fit-content" => match args.as_slice() {
                [a] => Some(TrackSize::FitContent(non_negative_lp(a)?)),
                _ => None,
            },
            _ => None,
        };
    }
    parse_breadth(cv).map(TrackSize::Single)
}

fn line_names(content: &[ComponentValue]) -> Option<Vec<String>> {
    content
        .iter()
        .filter(|cv| !cv.is_whitespace())
        .map(|cv| {
            let name = cv.as_ident()?;
            (!matches!(name.to_ascii_lowercase().as_str(), "span" | "auto"))
                .then(|| name.to_owned())
        })
        .collect()
}

/// `none` or a `<track-list>`/`<auto-track-list>`.
pub(crate) fn parse_track_list(v: &[ComponentValue]) -> Option<TrackList<LengthPercentage>> {
    if let [cv] = v
        && ident(cv).as_deref() == Some("none")
    {
        return Some(TrackList::default());
    }
    if let [first, rest @ ..] = v
        && ident(first).as_deref() == Some("subgrid")
    {
        let entries = rest
            .iter()
            .map(|cv| match cv {
                ComponentValue::Block {
                    kind: BlockKind::Square,
                    content,
                } => line_names(content).map(TrackEntry::Names),
                _ => None,
            })
            .collect::<Option<_>>()?;
        return Some(TrackList {
            entries,
            subgrid: true,
        });
    }
    let mut entries = Vec::new();
    let mut auto_repeats = 0;
    let mut tracks = 0;
    for cv in v {
        match cv {
            ComponentValue::Block {
                kind: BlockKind::Square,
                content,
            } => entries.push(TrackEntry::Names(line_names(content)?)),
            ComponentValue::Function { name, args } if name.eq_ignore_ascii_case("repeat") => {
                let entry = parse_repeat(args)?;
                if let TrackEntry::Repeat(RepeatCount::AutoFill | RepeatCount::AutoFit, _) = entry {
                    auto_repeats += 1;
                }
                tracks += 1;
                entries.push(entry);
            }
            _ => {
                entries.push(TrackEntry::Track(parse_track_size(cv)?));
                tracks += 1;
            }
        }
    }
    if tracks == 0 || auto_repeats > 1 {
        return None;
    }
    // With an auto-repeat, every track must have a fixed size.
    if auto_repeats == 1 {
        let all_fixed = entries.iter().all(|e| match e {
            TrackEntry::Names(_) => true,
            TrackEntry::Track(t) => t.is_fixed(),
            TrackEntry::Repeat(_, inner) => inner.iter().all(|e| match e {
                TrackEntry::Track(t) => t.is_fixed(),
                _ => true,
            }),
        });
        if !all_fixed {
            return None;
        }
    }
    Some(TrackList {
        entries,
        subgrid: false,
    })
}

fn parse_repeat(args: &[ComponentValue]) -> Option<TrackEntry<LengthPercentage>> {
    let comma = args
        .iter()
        .position(|a| matches!(a, ComponentValue::Token(Token::Comma)))?;
    let count: Vec<&ComponentValue> = args[..comma]
        .iter()
        .filter(|a| !a.is_whitespace())
        .collect();
    let count = match count.as_slice() {
        [
            ComponentValue::Token(Token::Number {
                value,
                is_integer: true,
            }),
        ] if *value >= 1.0 => RepeatCount::Count((*value as u32).min(MAX_REPEAT)),
        [cv] => match ident(cv).as_deref() {
            Some("auto-fill") => RepeatCount::AutoFill,
            Some("auto-fit") => RepeatCount::AutoFit,
            _ => return None,
        },
        _ => return None,
    };
    let mut inner = Vec::new();
    let mut tracks = 0;
    for cv in args[comma + 1..].iter().filter(|a| !a.is_whitespace()) {
        match cv {
            ComponentValue::Block {
                kind: BlockKind::Square,
                content,
            } => inner.push(TrackEntry::Names(line_names(content)?)),
            _ => {
                inner.push(TrackEntry::Track(parse_track_size(cv)?));
                tracks += 1;
            }
        }
    }
    (tracks > 0).then_some(TrackEntry::Repeat(count, inner))
}

/// `grid-template-areas`: `none` or strings forming rectangles.
pub(crate) fn parse_areas(v: &[ComponentValue]) -> Option<Option<GridAreas>> {
    if let [cv] = v
        && ident(cv).as_deref() == Some("none")
    {
        return Some(None);
    }
    let rows: Vec<&str> = v
        .iter()
        .map(|cv| match cv {
            ComponentValue::Token(Token::Str(s)) => Some(s.as_str()),
            _ => None,
        })
        .collect::<Option<_>>()?;
    areas_from_strings(&rows).map(Some)
}

/// Build areas from template strings; `None` if rows differ in length or
/// an area is not a rectangle.
pub(crate) fn areas_from_strings(rows: &[&str]) -> Option<GridAreas> {
    let cells: Vec<Vec<Option<&str>>> = rows
        .iter()
        .map(|row| {
            row.split_ascii_whitespace()
                .map(|t| (!t.chars().all(|c| c == '.')).then_some(t))
                .collect()
        })
        .collect();
    let columns = cells.first()?.len();
    if columns == 0 || cells.iter().any(|r| r.len() != columns) {
        return None;
    }
    let mut bounds: HashMap<&str, (usize, usize, usize, usize)> = HashMap::new();
    let mut order: Vec<&str> = Vec::new();
    for (r, row) in cells.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            if let Some(name) = cell {
                let b = bounds.entry(name).or_insert_with(|| {
                    order.push(name);
                    (r, r, c, c)
                });
                b.0 = b.0.min(r);
                b.1 = b.1.max(r);
                b.2 = b.2.min(c);
                b.3 = b.3.max(c);
            }
        }
    }
    // Every cell of each bounding box must carry the name.
    for (name, &(r0, r1, c0, c1)) in &bounds {
        for row in &cells[r0..=r1] {
            if row[c0..=c1].iter().any(|cell| cell != &Some(*name)) {
                return None;
            }
        }
    }
    let areas = order
        .into_iter()
        .map(|name| {
            let (r0, r1, c0, c1) = bounds[name];
            GridArea {
                name: name.to_owned(),
                rows: (r0, r1 + 1),
                columns: (c0, c1 + 1),
            }
        })
        .collect();
    Some(GridAreas {
        rows: cells.len(),
        columns,
        areas,
    })
}

/// `<grid-line>`: `auto`, `<custom-ident>`, `[<integer> && <custom-ident>?]`,
/// or `[span && [<integer> || <custom-ident>]]`.
pub(crate) fn parse_grid_line(v: &[&ComponentValue]) -> Option<GridLine> {
    if let [cv] = v
        && ident(cv).as_deref() == Some("auto")
    {
        return Some(GridLine::Auto);
    }
    let mut span = false;
    let mut number: Option<i32> = None;
    let mut name: Option<String> = None;
    for cv in v {
        match cv {
            ComponentValue::Token(Token::Number {
                value,
                is_integer: true,
            }) if number.is_none() => {
                number = Some(value.clamp(-1.0e4, 1.0e4) as i32);
            }
            _ => {
                let id = cv.as_ident()?;
                match id.to_ascii_lowercase().as_str() {
                    "span" if !span => span = true,
                    "span" | "auto" | "inherit" | "initial" | "unset" | "default" => return None,
                    _ if name.is_none() => name = Some(id.to_owned()),
                    _ => return None,
                }
            }
        }
    }
    match (span, number, name) {
        (true, Some(n), name) if n > 0 => Some(GridLine::Span(n as u32, name)),
        (true, None, Some(name)) => Some(GridLine::Span(1, Some(name))),
        (false, Some(n), name) if n != 0 => Some(GridLine::Line(n, name)),
        (false, None, Some(name)) => Some(GridLine::Name(name)),
        _ => None,
    }
}

/// `grid-auto-flow`: `[row | column] || dense`.
pub(crate) fn parse_auto_flow(v: &[ComponentValue]) -> Option<GridAutoFlow> {
    let mut flow = GridAutoFlow::default();
    let (mut axis, mut dense) = (false, false);
    for cv in v {
        match ident(cv)?.as_str() {
            "row" if !axis => axis = true,
            "column" if !axis => {
                axis = true;
                flow.column = true;
            }
            "dense" if !dense => {
                dense = true;
                flow.dense = true;
            }
            _ => return None,
        }
    }
    (axis || dense).then_some(flow)
}

/// `grid-auto-columns`/`-rows`: one or more track sizes.
pub(crate) fn parse_auto_tracks(v: &[ComponentValue]) -> Option<Vec<TrackSize<LengthPercentage>>> {
    let tracks: Vec<_> = v.iter().map(parse_track_size).collect::<Option<_>>()?;
    (!tracks.is_empty()).then_some(tracks)
}

/// Split at top-level `/` delimiters.
pub(crate) fn split_slash(v: &[ComponentValue]) -> Vec<Vec<&ComponentValue>> {
    v.split(|cv| matches!(cv, ComponentValue::Token(Token::Delim('/'))))
        .map(|part| part.iter().collect())
        .collect()
}

/// The `grid-template` forms: `none`, `<rows> / <columns>`, or the areas
/// form `[ <line-names>? <string> <track-size>? <line-names>? ]+ [ /
/// <explicit-track-list> ]?`. Returns rows, columns, and areas.
#[allow(clippy::type_complexity)]
pub(crate) fn parse_template(
    v: &[ComponentValue],
) -> Option<(
    TrackList<LengthPercentage>,
    TrackList<LengthPercentage>,
    Option<GridAreas>,
)> {
    if let [cv] = v
        && ident(cv).as_deref() == Some("none")
    {
        return Some((TrackList::default(), TrackList::default(), None));
    }
    let parts = split_slash(v);
    let has_string = v
        .iter()
        .any(|cv| matches!(cv, ComponentValue::Token(Token::Str(_))));
    if !has_string {
        let [rows, columns] = parts.as_slice() else {
            return None;
        };
        let owned = |p: &Vec<&ComponentValue>| p.iter().map(|cv| (*cv).clone()).collect::<Vec<_>>();
        return Some((
            parse_track_list(&owned(rows))?,
            parse_track_list(&owned(columns))?,
            None,
        ));
    }
    let (rows_part, columns) = match parts.as_slice() {
        [rows] => (rows, TrackList::default()),
        [rows, columns] => {
            let owned: Vec<ComponentValue> = columns.iter().map(|cv| (*cv).clone()).collect();
            let list = parse_track_list(&owned)?;
            if list
                .entries
                .iter()
                .any(|e| matches!(e, TrackEntry::Repeat(..)))
            {
                return None;
            }
            (rows, list)
        }
        _ => return None,
    };
    let mut strings: Vec<&str> = Vec::new();
    let mut entries = Vec::new();
    // Each string is one row, sized `auto` unless a size follows it.
    let mut pending_auto = false;
    for cv in rows_part {
        match cv {
            ComponentValue::Token(Token::Str(s)) => {
                if pending_auto {
                    entries.push(TrackEntry::Track(TrackSize::Single(TrackBreadth::Auto)));
                }
                strings.push(s);
                pending_auto = true;
            }
            ComponentValue::Block {
                kind: BlockKind::Square,
                content,
            } => {
                if pending_auto {
                    // Names after a size-less string end that row.
                    entries.push(TrackEntry::Track(TrackSize::Single(TrackBreadth::Auto)));
                    pending_auto = false;
                }
                entries.push(TrackEntry::Names(line_names(content)?));
            }
            _ => {
                if !pending_auto {
                    return None;
                }
                entries.push(TrackEntry::Track(parse_track_size(cv)?));
                pending_auto = false;
            }
        }
    }
    if pending_auto {
        entries.push(TrackEntry::Track(TrackSize::Single(TrackBreadth::Auto)));
    }
    let areas = areas_from_strings(&strings)?;
    Some((
        TrackList {
            entries,
            subgrid: false,
        },
        columns,
        Some(areas),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_css::Length;

    fn values(src: &str) -> Vec<ComponentValue> {
        luma_css::parse_declaration_list(&format!("x: {src}"))
            .into_iter()
            .next()
            .map(|d| d.value)
            .unwrap_or_default()
    }

    fn tracks(src: &str) -> Option<TrackList<LengthPercentage>> {
        parse_track_list(&values(src))
    }

    fn px(v: f32) -> TrackBreadth<LengthPercentage> {
        TrackBreadth::Length(LengthPercentage::Length(Length::px(v)))
    }

    #[test]
    fn track_lists() {
        let t =
            tracks("[a] 100px [b c] 1fr minmax(10px, auto) fit-content(50%) min-content").unwrap();
        assert_eq!(t.entries.len(), 7);
        assert_eq!(t.entries[0], TrackEntry::Names(vec!["a".into()]));
        assert_eq!(
            t.entries[1],
            TrackEntry::Track(TrackSize::Single(px(100.0)))
        );
        assert_eq!(
            t.entries[3],
            TrackEntry::Track(TrackSize::Single(TrackBreadth::Flex(1.0)))
        );
        assert_eq!(tracks("none"), Some(TrackList::default()));
        let r = tracks("repeat(3, [x] 10px)").unwrap();
        assert!(
            matches!(&r.entries[0], TrackEntry::Repeat(RepeatCount::Count(3), inner) if inner.len() == 2)
        );
        assert!(tracks("repeat(auto-fill, minmax(200px, 1fr))").is_some());
        assert!(tracks("repeat(99999999, 1px)").is_some(), "capped later");
    }

    #[test]
    fn invalid_track_lists() {
        for bad in [
            "repeat(auto-fill, 10px) repeat(auto-fit, 10px)",
            "repeat(auto-fill, 1fr)",
            "repeat(auto-fill, 10px) auto",
            "minmax(1fr, 10px)",
            "-5px",
            "-1fr",
            "repeat(0, 10px)",
            "repeat(2)",
            "[span] 10px",
            "bogus",
            "[a]",
        ] {
            assert_eq!(tracks(bad), None, "{bad}");
        }
    }

    #[test]
    fn areas_must_be_rectangles() {
        let a = parse_areas(&values("'head head' 'nav main' '. foot'"))
            .unwrap()
            .unwrap();
        assert_eq!((a.rows, a.columns), (3, 2));
        assert_eq!(
            a.areas[0],
            GridArea {
                name: "head".into(),
                rows: (0, 1),
                columns: (0, 2)
            }
        );
        assert_eq!(a.areas.len(), 4);
        assert_eq!(parse_areas(&values("'a b' 'b a'")), None, "not rectangles");
        assert_eq!(parse_areas(&values("'a a' 'a'")), None, "ragged");
        assert_eq!(parse_areas(&values("''")), None, "empty string");
        assert_eq!(parse_areas(&values("none")), Some(None));
    }

    #[test]
    fn lines() {
        let line = |src: &str| {
            let v = values(src);
            let refs: Vec<&ComponentValue> = v.iter().collect();
            parse_grid_line(&refs)
        };
        assert_eq!(line("auto"), Some(GridLine::Auto));
        assert_eq!(line("-2"), Some(GridLine::Line(-2, None)));
        assert_eq!(line("span 3"), Some(GridLine::Span(3, None)));
        assert_eq!(line("main"), Some(GridLine::Name("main".into())));
        assert_eq!(line("2 main"), Some(GridLine::Line(2, Some("main".into()))));
        assert_eq!(line("span a"), Some(GridLine::Span(1, Some("a".into()))));
        assert_eq!(line("0"), None);
        assert_eq!(line("span 0"), None);
        assert_eq!(line("span -1"), None);
        assert_eq!(
            line("999999"),
            Some(GridLine::Line(10_000, None)),
            "clamped"
        );
    }

    #[test]
    fn templates() {
        let (rows, cols, areas) =
            parse_template(&values("[top] 'a a' 40px [mid] 'b c' / 1fr 2fr")).unwrap();
        assert_eq!(areas.unwrap().areas.len(), 3);
        assert_eq!(cols.entries.len(), 2);
        let row_tracks = rows
            .entries
            .iter()
            .filter(|e| matches!(e, TrackEntry::Track(_)))
            .count();
        assert_eq!(row_tracks, 2);
        let (rows, cols, areas) = parse_template(&values("100px auto / repeat(2, 1fr)")).unwrap();
        assert!(areas.is_none() && rows.entries.len() == 2 && cols.entries.len() == 1);
        assert!(parse_template(&values("'a' / repeat(2, 1fr)")).is_none());
        assert!(parse_template(&values("10px")).is_none());
    }
}
