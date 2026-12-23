//! Table layout: [CSS 2.1 §17][tables] with the automatic and fixed
//! column width algorithms of [CSS Tables 3][tables3].
//!
//! [tables]: https://www.w3.org/TR/CSS21/tables.html
//! [tables3]: https://www.w3.org/TR/css-tables-3/#width-distribution
//!
//! A table is a wrapper box (in the flow, with the table's margins)
//! holding its captions and the table grid box. The grid is built from
//! the row groups in display order (the first header group first, the
//! first footer group last), with cells placed by the HTML table model:
//! each cell takes the first free slot in its row, and `rowspan`/
//! `colspan` reserve slots below and to the right.
//!
//! Columns get min-content and max-content widths from their cells
//! (spanning cells add what the columns they span lack), plus a fixed
//! width or a percentage when a cell or `<col>` specifies one. The table
//! is as wide as its `width` (but at least its minimum), or shrink-to-fit
//! when that is `auto`, and the columns share that width by interpolating
//! between the "guesses" of CSS Tables 3 §3.10. With `table-layout:
//! fixed` and a definite width, only `<col>`s and the first row's cells
//! count.
//!
//! Rows are as tall as their tallest cell (and at least their `height`);
//! a cell spanning rows adds what it lacks to the last row it spans; a
//! table `height` beyond the rows' heights grows them in proportion.
//! Cells are stretched to their rows, and `vertical-align` (`top`,
//! `middle`, `bottom`, otherwise `baseline`) moves their content.
//!
//! In the collapsing border model (§17.6.2), each edge between cells
//! takes the winning border of the cells, rows, row groups, and table
//! that meet there (`hidden` wins, then the widest, then by style, then
//! cells over rows over groups over the table). Cells lay out with half
//! of each edge's width; for painting, each cell draws its top and left
//! edges whole (and its right and bottom ones at the table's edges or
//! where no cell follows), so every edge is drawn once.
//!
//! Simplifications: column and column group borders and backgrounds are
//! ignored; row and row group backgrounds are drawn by their cells (in
//! both models), as colours only; percentage widths count only for
//! columns, not for the table's intrinsic width; `empty-cells` and
//! `visibility: collapse` are not supported.

use std::sync::Arc;

use luma_style::{
    BorderCollapse, BorderStyle, BoxSizing, Color, ComputedStyle, Display, Edges, LengthPct, Size,
    TableLayout, VerticalAlign,
};

use crate::block::{ContentOut, Ctx, MarginSet};
use crate::box_tree::{BoxIdx, Kind};
use crate::geometry::{
    Rect, border_edges, clamp_min_max, resolve_edges, resolve_lp, resolve_max, resolve_size,
    resolve_size_indefinite, sanitize,
};
use crate::tree::{BoxKind, LayoutBox, LayoutBoxId};

/// At most this many columns; cells starting beyond it are dropped.
const MAX_COLUMNS: usize = 1000;
/// At most this many slot entries are indexed for finding neighbouring
/// cells in the collapsing border model.
const MAX_SLOT_ENTRIES: usize = 2_000_000;

/// A row group in display order.
#[derive(Debug, Clone)]
struct Group {
    /// `None` for rows directly inside the table.
    bx: Option<BoxIdx>,
    /// Its rows, as indices into [`TableModel::rows`].
    rows: std::ops::Range<usize>,
}

/// A cell placed in the grid.
#[derive(Debug, Clone)]
struct Cell {
    bx: BoxIdx,
    row: usize,
    col: usize,
    rowspan: usize,
    colspan: usize,
}

/// A column's width constraints.
#[derive(Debug, Clone, Copy, Default)]
struct Column {
    min: f32,
    max: f32,
    /// A cell or `<col>` gave it a fixed width.
    fixed: bool,
    /// A percentage of the table's column space (0–100).
    percent: Option<f32>,
}

/// What table layout needs to know about a table that doesn't depend on
/// the space it gets.
#[derive(Debug)]
pub(crate) struct TableModel {
    groups: Vec<Group>,
    rows: Vec<BoxIdx>,
    cells: Vec<Cell>,
    columns: Vec<Column>,
    /// Widths of `<col>`/`<colgroup>`s, per column.
    col_widths: Vec<Size>,
    collapse: bool,
    /// Horizontal and vertical `border-spacing` (zero when collapsing).
    spacing: (f32, f32),
    /// The table box's border widths for layout.
    border: Edges<f32>,
    /// Each cell's border widths for layout.
    cell_border: Vec<Edges<f32>>,
    /// Each cell's style and border widths for painting.
    cell_paint: Vec<(Arc<ComputedStyle>, Edges<f32>)>,
    /// The table box's style for painting.
    table_paint: Arc<ComputedStyle>,
}

impl TableModel {
    fn ncols(&self) -> usize {
        self.columns.len()
    }

    /// Total horizontal spacing: between columns and at both edges.
    fn spacing_width(&self) -> f32 {
        if self.ncols() == 0 {
            0.0
        } else {
            self.spacing.0 * (self.ncols() + 1) as f32
        }
    }
}

/// A border candidate in the collapsing model.
#[derive(Debug, Clone, Copy)]
struct Candidate {
    width: f32,
    style: BorderStyle,
    color: Color,
    /// Cells 4, rows 3, row groups 2, the table 0.
    origin: u8,
}

impl Candidate {
    fn of(style: &ComputedStyle, side: Side, origin: u8) -> Self {
        let (width, bstyle, color) = match side {
            Side::Top => (
                style.border_width.top,
                style.border_style.top,
                style.border_color.top,
            ),
            Side::Right => (
                style.border_width.right,
                style.border_style.right,
                style.border_color.right,
            ),
            Side::Bottom => (
                style.border_width.bottom,
                style.border_style.bottom,
                style.border_color.bottom,
            ),
            Side::Left => (
                style.border_width.left,
                style.border_style.left,
                style.border_color.left,
            ),
        };
        Candidate {
            width: sanitize(width).max(0.0),
            style: bstyle,
            color,
            origin,
        }
    }

    /// The used width: zero for `none` and `hidden`.
    fn used_width(&self) -> f32 {
        match self.style {
            BorderStyle::None | BorderStyle::Hidden => 0.0,
            _ => self.width,
        }
    }

    /// The winner of two conflicting borders (§17.6.2.1).
    fn resolve(self, other: Candidate) -> Candidate {
        if self.style == BorderStyle::Hidden {
            return self;
        }
        if other.style == BorderStyle::Hidden {
            return other;
        }
        let key = |c: &Candidate| {
            let rank = match c.style {
                BorderStyle::None | BorderStyle::Hidden => 0,
                BorderStyle::Inset => 1,
                BorderStyle::Groove => 2,
                BorderStyle::Outset => 3,
                BorderStyle::Ridge => 4,
                BorderStyle::Dotted => 5,
                BorderStyle::Dashed => 6,
                BorderStyle::Solid => 7,
                BorderStyle::Double => 8,
            };
            (c.used_width(), rank, c.origin)
        };
        let (a, b) = (key(&self), key(&other));
        // Earlier (top/left) candidates win ties.
        if b.0 > a.0 || (b.0 == a.0 && (b.1 > a.1 || (b.1 == a.1 && b.2 > a.2))) {
            other
        } else {
            self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

/// The table grid box inside a wrapper.
pub(crate) fn table_of(ctx: &Ctx<'_>, wrapper: BoxIdx) -> Option<BoxIdx> {
    ctx.bt
        .get(wrapper)
        .children
        .iter()
        .copied()
        .find(|&c| ctx.bt.get(c).kind == Kind::Table)
}

impl Ctx<'_> {
    /// The memoised model of table grid box `table`.
    fn table_model(&mut self, table: BoxIdx) -> Arc<TableModel> {
        if let Some(m) = self.table_models.get(&table) {
            return m.clone();
        }
        let m = Arc::new(self.build_table_model(table));
        self.table_models.insert(table, m.clone());
        m
    }

    fn build_table_model(&mut self, table: BoxIdx) -> TableModel {
        let bt = self.bt;
        let style = bt.get(table).style.clone();
        let collapse = style.border_collapse == BorderCollapse::Collapse;

        // Row groups in display order, and columns.
        let mut header = None;
        let mut footer = None;
        let mut bodies: Vec<(Option<BoxIdx>, Vec<BoxIdx>)> = Vec::new();
        let mut col_widths: Vec<Size> = Vec::new();
        for &child in &bt.get(table).children {
            let node = bt.get(child);
            match node.kind {
                Kind::TableRowGroup => {
                    let rows: Vec<BoxIdx> = node
                        .children
                        .iter()
                        .copied()
                        .filter(|&r| bt.get(r).kind == Kind::TableRow)
                        .collect();
                    match node.style.display {
                        Display::TableHeaderGroup if header.is_none() => {
                            header = Some((Some(child), rows));
                        }
                        Display::TableFooterGroup if footer.is_none() => {
                            footer = Some((Some(child), rows));
                        }
                        _ => bodies.push((Some(child), rows)),
                    }
                }
                Kind::TableRow => match bodies.last_mut() {
                    Some((None, rows)) => rows.push(child),
                    _ => bodies.push((None, vec![child])),
                },
                Kind::TableColumn { span } => {
                    for _ in 0..span {
                        col_widths.push(node.style.width);
                    }
                }
                Kind::TableColumnGroup { span } => {
                    let cols: Vec<BoxIdx> = node
                        .children
                        .iter()
                        .copied()
                        .filter(|&c| matches!(bt.get(c).kind, Kind::TableColumn { .. }))
                        .collect();
                    if cols.is_empty() {
                        for _ in 0..span {
                            col_widths.push(node.style.width);
                        }
                    }
                    for c in cols {
                        if let Kind::TableColumn { span } = bt.get(c).kind {
                            let w = match bt.get(c).style.width {
                                Size::Auto => node.style.width,
                                w => w,
                            };
                            for _ in 0..span {
                                col_widths.push(w);
                            }
                        }
                    }
                }
                _ => {}
            }
            col_widths.truncate(MAX_COLUMNS);
        }
        let ordered: Vec<(Option<BoxIdx>, Vec<BoxIdx>)> =
            header.into_iter().chain(bodies).chain(footer).collect();

        // Place cells (HTML §4.9.12.1, simplified).
        let mut groups = Vec::new();
        let mut rows = Vec::new();
        let mut cells = Vec::new();
        let mut ncols = col_widths.len();
        for (bx, group_rows) in ordered {
            let start = rows.len();
            let end = start + group_rows.len();
            // Columns are taken until this row (exclusive).
            let mut busy_until: Vec<usize> = Vec::new();
            for (r, row) in group_rows.iter().enumerate() {
                let row_index = start + r;
                let mut col = 0;
                for &c in &bt.get(*row).children {
                    let Kind::TableCell { colspan, rowspan } = bt.get(c).kind else {
                        continue;
                    };
                    while col < busy_until.len() && busy_until[col] > row_index {
                        col += 1;
                    }
                    if col >= MAX_COLUMNS {
                        break;
                    }
                    let colspan = (colspan.max(1) as usize).min(MAX_COLUMNS - col);
                    let rowspan = if rowspan == 0 {
                        end - row_index
                    } else {
                        (rowspan as usize).min(end - row_index)
                    }
                    .max(1);
                    if busy_until.len() < col + colspan {
                        busy_until.resize(col + colspan, 0);
                    }
                    for b in &mut busy_until[col..col + colspan] {
                        *b = row_index + rowspan;
                    }
                    cells.push(Cell {
                        bx: c,
                        row: row_index,
                        col,
                        rowspan,
                        colspan,
                    });
                    col += colspan;
                    ncols = ncols.max(col);
                }
                rows.push(*row);
            }
            groups.push(Group {
                bx,
                rows: start..end,
            });
        }

        let spacing = if collapse {
            (0.0, 0.0)
        } else {
            (
                sanitize(style.border_spacing.0),
                sanitize(style.border_spacing.1),
            )
        };

        // Borders.
        let row_group: Vec<usize> = {
            let mut v = vec![0; rows.len()];
            for (g, group) in groups.iter().enumerate() {
                for r in group.rows.clone() {
                    v[r] = g;
                }
            }
            v
        };
        let (border, cell_border, cell_paint, table_paint) = if collapse {
            self.collapse_borders(&style, &groups, &rows, &row_group, &cells, ncols)
        } else {
            let border = border_edges(&style.border_width);
            let cell_border: Vec<Edges<f32>> = cells
                .iter()
                .map(|c| border_edges(&bt.get(c.bx).style.border_width))
                .collect();
            let cell_paint = cells
                .iter()
                .zip(&cell_border)
                .map(|(c, b)| {
                    (
                        self.cell_paint_style(c, &groups, &rows, &row_group, None),
                        *b,
                    )
                })
                .collect();
            (border, cell_border, cell_paint, style.clone())
        };

        // Column widths.
        let mut columns = vec![Column::default(); ncols];
        let mut fixed_width: Vec<Option<f32>> = vec![None; ncols];
        for (i, w) in col_widths.iter().enumerate() {
            match *w {
                Size::Length(LengthPct::Px(px)) => fixed_width[i] = Some(sanitize(px).max(0.0)),
                Size::Length(LengthPct::Percent(p)) => {
                    columns[i].percent = Some(sanitize(p).clamp(0.0, 100.0));
                }
                _ => {}
            }
        }
        let mut spanning = Vec::new();
        for (i, cell) in cells.iter().enumerate() {
            let (min, max, fixed, percent) = self.cell_widths(cell.bx, &cell_border[i], collapse);
            if cell.colspan > 1 {
                spanning.push((cell.col, cell.colspan, min, max.max(fixed.unwrap_or(0.0))));
                continue;
            }
            let col = &mut columns[cell.col];
            col.min = col.min.max(min);
            col.max = col.max.max(max);
            if let Some(f) = fixed {
                fixed_width[cell.col] = Some(fixed_width[cell.col].map_or(f, |w: f32| w.max(f)));
            }
            if let Some(p) = percent {
                col.percent = Some(col.percent.map_or(p, |q: f32| q.max(p)));
            }
        }
        for (col, fixed) in columns.iter_mut().zip(&fixed_width) {
            if let Some(f) = *fixed {
                col.fixed = true;
                col.max = col.min.max(f);
            }
            col.max = col.max.max(col.min);
        }
        spanning.sort_by_key(|s| s.1);
        for (start, span, min, max) in spanning {
            let range = start..start + span;
            let inner = spacing.0 * (span - 1) as f32;
            spread(&mut columns[range.clone()], min - inner, |c| &mut c.min);
            spread(&mut columns[range.clone()], max - inner, |c| &mut c.max);
            for c in &mut columns[range] {
                c.max = c.max.max(c.min);
            }
        }

        TableModel {
            groups,
            rows,
            cells,
            columns,
            col_widths,
            collapse,
            spacing,
            border,
            cell_border,
            cell_paint,
            table_paint,
        }
    }

    /// `(min-content, max-content, fixed width, percentage)` of a cell,
    /// border box widths, with `border` its layout borders.
    fn cell_widths(
        &mut self,
        bx: BoxIdx,
        border: &Edges<f32>,
        collapse: bool,
    ) -> (f32, f32, Option<f32>, Option<f32>) {
        let style = self.bt.get(bx).style.clone();
        let (min, max) = self.content_widths(bx);
        let pad = |l: LengthPct| match l {
            LengthPct::Px(px) => sanitize(px).max(0.0),
            _ => 0.0,
        };
        let edges = pad(style.padding.left) + pad(style.padding.right) + border.left + border.right;
        let min_width = match style.min_width {
            Size::Length(LengthPct::Px(px)) => Some(sanitize(px).max(0.0)),
            _ => None,
        };
        let border_box = |w: f32| match style.box_sizing {
            BoxSizing::ContentBox => w + edges,
            // With collapsed borders the specified width still counts
            // the cell's own (unhalved) borders.
            BoxSizing::BorderBox if collapse => w.max(edges),
            BoxSizing::BorderBox => w.max(edges),
        };
        let min = (min + edges).max(min_width.map_or(0.0, border_box));
        let max = (max + edges).max(min);
        let (fixed, percent) = match style.width {
            Size::Length(LengthPct::Px(px)) => (Some(border_box(sanitize(px).max(0.0))), None),
            Size::Length(LengthPct::Percent(p)) => (None, Some(sanitize(p).clamp(0.0, 100.0))),
            _ => (None, None),
        };
        (sanitize(min), sanitize(max), fixed, percent)
    }

    /// A cell's paint style: its own, with the background of its row or
    /// row group when it has none, and the collapsed borders if given.
    fn cell_paint_style(
        &self,
        cell: &Cell,
        groups: &[Group],
        rows: &[BoxIdx],
        row_group: &[usize],
        borders: Option<(Edges<BorderStyle>, Edges<Color>)>,
    ) -> Arc<ComputedStyle> {
        let bt = self.bt;
        let style = &bt.get(cell.bx).style;
        let mut background = None;
        if style.background_color.a == 0 {
            let row = &bt.get(rows[cell.row]).style;
            let group = groups[row_group[cell.row]].bx.map(|g| &bt.get(g).style);
            background = [Some(row), group]
                .into_iter()
                .flatten()
                .map(|s| s.background_color)
                .find(|c| c.a != 0);
        }
        if background.is_none() && borders.is_none() {
            return style.clone();
        }
        let mut s = (**style).clone();
        if let Some(bg) = background {
            s.background_color = bg;
        }
        if let Some((styles, colors)) = borders {
            s.border_style = styles;
            s.border_color = colors;
        }
        Arc::new(s)
    }

    /// Resolve the collapsed borders: the table's layout border, each
    /// cell's layout border, and the paint styles.
    #[allow(clippy::type_complexity)]
    fn collapse_borders(
        &self,
        table: &Arc<ComputedStyle>,
        groups: &[Group],
        rows: &[BoxIdx],
        row_group: &[usize],
        cells: &[Cell],
        ncols: usize,
    ) -> (
        Edges<f32>,
        Vec<Edges<f32>>,
        Vec<(Arc<ComputedStyle>, Edges<f32>)>,
        Arc<ComputedStyle>,
    ) {
        let bt = self.bt;
        let nrows = rows.len();
        // Which cells cover each row, by starting column.
        let mut slots: Vec<Vec<(usize, usize, usize)>> = vec![Vec::new(); nrows];
        let mut entries = 0;
        for (i, c) in cells.iter().enumerate() {
            for row in &mut slots[c.row..c.row + c.rowspan] {
                if entries >= MAX_SLOT_ENTRIES {
                    break;
                }
                row.push((c.col, c.col + c.colspan, i));
                entries += 1;
            }
        }
        for row in &mut slots {
            row.sort_unstable_by_key(|s| s.0);
        }
        let cell_at = |r: usize, col: usize| -> Option<usize> {
            let row = slots.get(r)?;
            let i = row.partition_point(|s| s.0 <= col);
            let (start, end, cell) = *row.get(i.checked_sub(1)?)?;
            (start <= col && col < end).then_some(cell)
        };
        let row_style = |r: usize| &bt.get(rows[r]).style;
        let group_style = |r: usize| groups[row_group[r]].bx.map(|g| &bt.get(g).style);
        let first_in_group = |r: usize| groups[row_group[r]].rows.start == r;
        let last_in_group = |r: usize| groups[row_group[r]].rows.end == r + 1;

        let mut resolved: Vec<[Candidate; 4]> = Vec::with_capacity(cells.len());
        let mut owns: Vec<[bool; 4]> = Vec::with_capacity(cells.len());
        for c in cells {
            let style = &bt.get(c.bx).style;
            let last_row = c.row + c.rowspan - 1;
            let last_col = c.col + c.colspan - 1;
            // Top.
            let mut top = Candidate::of(style, Side::Top, 4).resolve(Candidate::of(
                row_style(c.row),
                Side::Top,
                3,
            ));
            if first_in_group(c.row)
                && let Some(g) = group_style(c.row)
            {
                top = top.resolve(Candidate::of(g, Side::Top, 2));
            }
            let above = c.row.checked_sub(1).and_then(|r| cell_at(r, c.col));
            if c.row == 0 {
                top = top.resolve(Candidate::of(table, Side::Top, 0));
            } else {
                top = top.resolve(Candidate::of(row_style(c.row - 1), Side::Bottom, 3));
                if last_in_group(c.row - 1)
                    && let Some(g) = group_style(c.row - 1)
                {
                    top = top.resolve(Candidate::of(g, Side::Bottom, 2));
                }
                if let Some(a) = above {
                    top = Candidate::of(&bt.get(cells[a].bx).style, Side::Bottom, 4).resolve(top);
                }
            }
            // Bottom.
            let mut bottom = Candidate::of(style, Side::Bottom, 4).resolve(Candidate::of(
                row_style(last_row),
                Side::Bottom,
                3,
            ));
            if last_in_group(last_row)
                && let Some(g) = group_style(last_row)
            {
                bottom = bottom.resolve(Candidate::of(g, Side::Bottom, 2));
            }
            let below = cell_at(last_row + 1, c.col);
            if last_row + 1 == nrows {
                bottom = bottom.resolve(Candidate::of(table, Side::Bottom, 0));
            } else {
                bottom = bottom.resolve(Candidate::of(row_style(last_row + 1), Side::Top, 3));
                if first_in_group(last_row + 1)
                    && let Some(g) = group_style(last_row + 1)
                {
                    bottom = bottom.resolve(Candidate::of(g, Side::Top, 2));
                }
                if let Some(b) = below {
                    bottom =
                        bottom.resolve(Candidate::of(&bt.get(cells[b].bx).style, Side::Top, 4));
                }
            }
            // Left.
            let mut left = Candidate::of(style, Side::Left, 4);
            let before = c.col.checked_sub(1).and_then(|col| cell_at(c.row, col));
            if c.col == 0 {
                left = left.resolve(Candidate::of(row_style(c.row), Side::Left, 3));
                if let Some(g) = group_style(c.row) {
                    left = left.resolve(Candidate::of(g, Side::Left, 2));
                }
                left = left.resolve(Candidate::of(table, Side::Left, 0));
            } else if let Some(b) = before {
                left = Candidate::of(&bt.get(cells[b].bx).style, Side::Right, 4).resolve(left);
            }
            // Right.
            let mut right = Candidate::of(style, Side::Right, 4);
            let after = cell_at(c.row, last_col + 1);
            if last_col + 1 >= ncols {
                right = right.resolve(Candidate::of(row_style(c.row), Side::Right, 3));
                if let Some(g) = group_style(c.row) {
                    right = right.resolve(Candidate::of(g, Side::Right, 2));
                }
                right = right.resolve(Candidate::of(table, Side::Right, 0));
            } else if let Some(a) = after {
                right = right.resolve(Candidate::of(&bt.get(cells[a].bx).style, Side::Left, 4));
            }
            resolved.push([top, right, bottom, left]);
            owns.push([true, after.is_none(), below.is_none(), true]);
        }

        let half = |c: &Candidate| c.used_width() / 2.0;
        let cell_border: Vec<Edges<f32>> = resolved
            .iter()
            .map(|[t, r, b, l]| Edges {
                top: half(t),
                right: half(r),
                bottom: half(b),
                left: half(l),
            })
            .collect();
        // The table's border is half of its widest outer collapsed edge
        // on each side (as in Chrome; CSS 2.1 uses the first row's).
        let mut border = Edges::all(0.0f32);
        let mut any_cell = false;
        for (c, [t, r, b, l]) in cells.iter().zip(&resolved) {
            any_cell = true;
            if c.row == 0 {
                border.top = border.top.max(half(t));
            }
            if c.row + c.rowspan == nrows {
                border.bottom = border.bottom.max(half(b));
            }
            if c.col == 0 {
                border.left = border.left.max(half(l));
            }
            if c.col + c.colspan == ncols {
                border.right = border.right.max(half(r));
            }
        }
        if !any_cell {
            let own = border_edges(&table.border_width);
            border = Edges {
                top: own.top / 2.0,
                right: own.right / 2.0,
                bottom: own.bottom / 2.0,
                left: own.left / 2.0,
            };
        }
        let cell_paint = cells
            .iter()
            .zip(resolved.iter().zip(&owns))
            .map(|(c, (sides, own))| {
                let styles = Edges {
                    top: sides[0].style,
                    right: sides[1].style,
                    bottom: sides[2].style,
                    left: sides[3].style,
                };
                let colors = Edges {
                    top: sides[0].color,
                    right: sides[1].color,
                    bottom: sides[2].color,
                    left: sides[3].color,
                };
                let w = |i: usize| {
                    if own[i] { sides[i].used_width() } else { 0.0 }
                };
                let widths = Edges {
                    top: w(0),
                    right: w(1),
                    bottom: w(2),
                    left: w(3),
                };
                (
                    self.cell_paint_style(c, groups, rows, row_group, Some((styles, colors))),
                    widths,
                )
            })
            .collect();
        let table_paint = Arc::new(ComputedStyle {
            border_style: Edges::all(BorderStyle::None),
            ..(**table).clone()
        });
        (border, cell_border, cell_paint, table_paint)
    }

    /// `(min-content, max-content)` border-box widths of table grid box
    /// `table`, from its columns (and `width` when it is a length).
    pub(crate) fn table_intrinsic(&mut self, table: BoxIdx) -> (f32, f32) {
        let m = self.table_model(table);
        let style = self.bt.get(table).style.clone();
        let edges = self.table_edges(&m, &style, 0.0) + m.spacing_width();
        let (min, max) = if self.is_fixed_layout(&style) {
            let w = self.fixed_columns_min(&m);
            (w, w)
        } else {
            (
                m.columns.iter().map(|c| c.min).sum::<f32>(),
                m.columns.iter().map(|c| c.max).sum::<f32>(),
            )
        };
        let (min, max) = (sanitize(min + edges), sanitize(max + edges));
        match style.width {
            Size::Length(LengthPct::Px(px)) => {
                let w = self.table_specified_border_box(&m, &style, sanitize(px), 0.0);
                let w = w.max(min);
                (w, w)
            }
            _ => (min, max.max(min)),
        }
    }

    fn is_fixed_layout(&self, style: &ComputedStyle) -> bool {
        style.table_layout == TableLayout::Fixed && style.width != Size::Auto
    }

    /// The table's horizontal border and padding for layout (padding is
    /// of `cb_width`; none in the collapsing model).
    fn table_edges(&self, m: &TableModel, style: &ComputedStyle, cb_width: f32) -> f32 {
        let border = m.border.left + m.border.right;
        if m.collapse {
            border
        } else {
            let p = resolve_edges(&style.padding, cb_width);
            border + p.left + p.right
        }
    }

    /// A specified table width as a border-box width.
    fn table_specified_border_box(
        &self,
        m: &TableModel,
        style: &ComputedStyle,
        w: f32,
        cb_width: f32,
    ) -> f32 {
        match style.box_sizing {
            BoxSizing::ContentBox => w + self.table_edges(m, style, cb_width),
            BoxSizing::BorderBox => w,
        }
    }

    /// The narrowest a fixed-layout table's columns can be: their fixed
    /// widths from `<col>`s and the first row.
    fn fixed_columns_min(&mut self, m: &TableModel) -> f32 {
        self.fixed_column_widths(m, 0.0).iter().sum()
    }

    /// The border-box width of the table in wrapper `wrapper`, in a
    /// containing block `cb_width` wide with `available` left after the
    /// wrapper's margins (CSS 2.1 §17.5.2).
    pub(crate) fn table_used_width(
        &mut self,
        wrapper: BoxIdx,
        cb_width: f32,
        available: f32,
    ) -> f32 {
        let Some(table) = table_of(self, wrapper) else {
            return 0.0;
        };
        let m = self.table_model(table);
        let style = self.bt.get(table).style.clone();
        let edges = self.table_edges(&m, &style, cb_width) + m.spacing_width();
        let (min, max) = if self.is_fixed_layout(&style) {
            let w = self.fixed_columns_min(&m) + edges;
            (w, w)
        } else {
            (
                m.columns.iter().map(|c| c.min).sum::<f32>() + edges,
                m.columns.iter().map(|c| c.max).sum::<f32>() + edges,
            )
        };
        // Captions can't be narrower than their min-content width.
        let mut caption_min = 0.0f32;
        for &c in &self.bt.get(wrapper).children {
            if self.bt.get(c).kind == Kind::TableCaption {
                caption_min = caption_min.max(self.intrinsic_widths(c).0);
            }
        }
        let min = sanitize(min).max(caption_min);
        let max = sanitize(max).max(min);
        let to_bb = |ctx: &Self, w: f32| ctx.table_specified_border_box(&m, &style, w, cb_width);
        let width = match resolve_size(style.width, cb_width) {
            Some(w) => to_bb(self, w).max(min),
            None => available.max(min).min(max),
        };
        let min_w = resolve_size(style.min_width, cb_width).map(|w| to_bb(self, w));
        let max_w = resolve_max(style.max_width, Some(cb_width)).map(|w| to_bb(self, w));
        sanitize(clamp_min_max(width, min_w, max_w).max(min))
    }

    /// Column widths for `table-layout: fixed`, in `available` width for
    /// the columns: `<col>` widths, then the first row's cells, with the
    /// rest shared equally.
    fn fixed_column_widths(&mut self, m: &TableModel, available: f32) -> Vec<f32> {
        let n = m.ncols();
        let mut widths: Vec<Option<f32>> = vec![None; n];
        for (i, w) in m.col_widths.iter().enumerate() {
            if let Some(v) = resolve_size(*w, available) {
                widths[i] = Some(v.max(0.0));
            }
        }
        for (i, cell) in m.cells.iter().enumerate() {
            if cell.row != 0 {
                continue;
            }
            let style = self.bt.get(cell.bx).style.clone();
            let Some(w) = resolve_size(style.width, available) else {
                continue;
            };
            let b = &m.cell_border[i];
            let p = resolve_edges(&style.padding, available);
            let w = match style.box_sizing {
                BoxSizing::ContentBox => w + p.left + p.right + b.left + b.right,
                BoxSizing::BorderBox => w,
            };
            let per = (w - m.spacing.0 * (cell.colspan - 1) as f32).max(0.0) / cell.colspan as f32;
            for slot in &mut widths[cell.col..cell.col + cell.colspan] {
                if slot.is_none() {
                    *slot = Some(per);
                }
            }
        }
        let used: f32 = widths.iter().flatten().sum();
        let unset = widths.iter().filter(|w| w.is_none()).count();
        let share = if unset > 0 {
            ((available - used) / unset as f32).max(0.0)
        } else {
            0.0
        };
        let mut out: Vec<f32> = widths.iter().map(|w| w.unwrap_or(share)).collect();
        // Leftover space goes to all columns in proportion.
        let total: f32 = out.iter().sum();
        if unset == 0 && total > 0.0 && available > total {
            let scale = available / total;
            for w in &mut out {
                *w *= scale;
            }
        }
        out.iter().map(|&w| sanitize(w)).collect()
    }

    /// Lay out wrapper `bx` (layout box `id`) `width` wide: its captions
    /// and table, stacked.
    pub(crate) fn layout_table_wrapper(
        &mut self,
        bx: BoxIdx,
        id: LayoutBoxId,
        width: f32,
        cb_height: Option<f32>,
    ) -> ContentOut {
        let bt = self.bt;
        let mut y = 0.0f32;
        let mut first_baseline = None;
        for &child in &bt.get(bx).children {
            match bt.get(child).kind {
                Kind::Table => {
                    let (tid, height, baseline) = self.layout_table_box(child, width, cb_height);
                    let b = self.get_mut(tid);
                    b.content.y += y;
                    if first_baseline.is_none() {
                        first_baseline = baseline.map(|b| b + y);
                    }
                    self.get_mut(id).children.push(tid);
                    y = sanitize(y + height);
                }
                Kind::Placeholder { target, .. } => self.push_placeholder(id, target, 0.0, y),
                _ => {
                    self.child_y_hint = y;
                    let out = self.layout_block(child, width, None, false);
                    let b = &self.boxes[out.id.index()];
                    let top = out.top.collapsed();
                    let offset = b.border.top + b.padding.top;
                    self.get_mut(out.id).content.y = sanitize(y + top + offset);
                    self.get_mut(id).children.push(out.id);
                    y = sanitize(y + top + out.border_box_height + out.bottom.collapsed());
                }
            }
        }
        ContentOut {
            height: y.max(0.0),
            top_through: MarginSet::default(),
            bottom_through: MarginSet::default(),
            empty: false,
            first_baseline,
            last_baseline: first_baseline,
        }
    }

    /// Lay out table grid box `table` with a border box `width` wide.
    /// Returns its layout box (positioned at the top of its parent's
    /// content box), border-box height, and first baseline relative to
    /// the border-box top.
    fn layout_table_box(
        &mut self,
        table: BoxIdx,
        width: f32,
        cb_height: Option<f32>,
    ) -> (LayoutBoxId, f32, Option<f32>) {
        let m = self.table_model(table);
        let bt = self.bt;
        let node = bt.get(table);
        let style = node.style.clone();
        let padding = if m.collapse {
            Edges::all(0.0)
        } else {
            resolve_edges(&style.padding, width)
        };
        let border = m.border;
        let edges_h = padding.left + padding.right + border.left + border.right;
        let n = m.ncols();
        let (hs, vs) = m.spacing;
        let fixed = self.is_fixed_layout(&style);
        let columns_space = (width - edges_h - m.spacing_width()).max(0.0);
        let widths = if fixed {
            self.fixed_column_widths(&m, columns_space)
        } else {
            distribute(&m.columns, columns_space)
        };
        let columns_total: f32 = widths.iter().sum();
        let content_width = sanitize(columns_total + m.spacing_width()).max(width - edges_h);
        let mut col_x = Vec::with_capacity(n + 1);
        let mut x = hs;
        for w in &widths {
            col_x.push(x);
            x += w + hs;
        }
        col_x.push(x);
        let span_width = |c: &Cell| (col_x[c.col + c.colspan] - col_x[c.col] - hs).max(0.0);

        // Cells.
        let mut outs = Vec::with_capacity(m.cells.len());
        for (i, cell) in m.cells.iter().enumerate() {
            outs.push(self.layout_table_cell(
                cell.bx,
                span_width(cell),
                m.cell_border[i],
                content_width,
            ));
        }

        // Row heights.
        let nrows = m.rows.len();
        let mut heights = vec![0.0f32; nrows];
        let mut ascent = vec![None::<f32>; nrows];
        let mut descent = vec![0.0f32; nrows];
        for (r, &row) in m.rows.iter().enumerate() {
            if let Some(h) = resolve_size_indefinite(bt.get(row).style.height, None) {
                heights[r] = h.max(0.0);
            }
        }
        for (cell, out) in m.cells.iter().zip(&outs) {
            if cell_align(&bt.get(cell.bx).style) == Align::Baseline {
                let a = out.baseline;
                ascent[cell.row] = Some(ascent[cell.row].map_or(a, |b: f32| b.max(a)));
                if cell.rowspan == 1 {
                    descent[cell.row] = descent[cell.row].max(out.height - a);
                }
            } else if cell.rowspan == 1 {
                heights[cell.row] = heights[cell.row].max(out.height);
            }
        }
        for r in 0..nrows {
            if let Some(a) = ascent[r] {
                heights[r] = heights[r].max(a + descent[r]);
            }
        }
        // Cells spanning rows grow the last row they span.
        let mut spans: Vec<usize> = (0..m.cells.len())
            .filter(|&i| m.cells[i].rowspan > 1)
            .collect();
        spans.sort_by_key(|&i| m.cells[i].rowspan);
        for i in spans {
            let (c, out) = (&m.cells[i], &outs[i]);
            let rows = c.row..c.row + c.rowspan;
            let have: f32 = heights[rows.clone()].iter().sum::<f32>() + vs * (c.rowspan - 1) as f32;
            let mut need = out.height;
            if cell_align(&bt.get(c.bx).style) == Align::Baseline {
                need = need.max(ascent[c.row].unwrap_or(0.0) - out.baseline + out.height);
            }
            if need > have {
                grow(&mut heights[rows], need - have);
            }
        }
        let rows_total = |h: &[f32]| {
            h.iter().sum::<f32>()
                + if nrows > 0 {
                    vs * (nrows + 1) as f32
                } else {
                    0.0
                }
        };
        // A taller table grows its rows in proportion.
        let pad_v = padding.top + padding.bottom + border.top + border.bottom;
        if let Some(h) = resolve_size_indefinite(style.height, cb_height) {
            let content = match style.box_sizing {
                BoxSizing::ContentBox => h,
                BoxSizing::BorderBox => h - pad_v,
            };
            let extra = content - rows_total(&heights);
            if extra > 0.0 && nrows > 0 {
                // Body rows grow; header and footer rows only if there
                // are no others.
                let body: Vec<usize> = m
                    .groups
                    .iter()
                    .filter(|g| {
                        !g.bx.is_some_and(|b| {
                            matches!(
                                bt.get(b).style.display,
                                Display::TableHeaderGroup | Display::TableFooterGroup
                            )
                        })
                    })
                    .flat_map(|g| g.rows.clone())
                    .collect();
                if body.is_empty() {
                    grow(&mut heights, extra);
                } else {
                    let mut part: Vec<f32> = body.iter().map(|&r| heights[r]).collect();
                    grow(&mut part, extra);
                    for (&r, h) in body.iter().zip(part) {
                        heights[r] = h;
                    }
                }
            }
        }
        for h in &mut heights {
            *h = sanitize(*h);
        }
        let mut row_y = Vec::with_capacity(nrows + 1);
        let mut y = vs;
        for h in &heights {
            row_y.push(y);
            y += h + vs;
        }
        row_y.push(y);
        let content_height = {
            let rows = rows_total(&heights);
            let specified =
                resolve_size_indefinite(style.height, cb_height).map(|h| match style.box_sizing {
                    BoxSizing::ContentBox => h,
                    BoxSizing::BorderBox => h - pad_v,
                });
            sanitize(rows.max(specified.unwrap_or(0.0)).max(0.0))
        };

        // The table box.
        let table_id = self.push(LayoutBox {
            kind: BoxKind::Block,
            node: node.node,
            pseudo: node.pseudo,
            style: m.table_paint.clone(),
            content: Rect::new(
                border.left + padding.left,
                border.top + padding.top,
                content_width,
                content_height,
            ),
            padding,
            border,
            margin: Edges::all(0.0),
            children: Vec::new(),
        });
        let inner_width = (content_width - 2.0 * hs).max(0.0);

        // Row groups and rows.
        let mut row_ids = Vec::with_capacity(nrows);
        let mut row_origin = Vec::with_capacity(nrows);
        for group in &m.groups {
            let top = row_y[group.rows.start];
            let bottom = if group.rows.is_empty() {
                top
            } else {
                row_y[group.rows.end - 1] + heights[group.rows.end - 1]
            };
            let (parent, origin_y) = match group.bx {
                Some(g) => {
                    let gid =
                        self.push_table_part(g, Rect::new(hs, top, inner_width, bottom - top));
                    self.get_mut(table_id).children.push(gid);
                    for &c in &bt.get(g).children {
                        if let Kind::Placeholder { target, .. } = bt.get(c).kind {
                            self.push_placeholder(gid, target, 0.0, 0.0);
                        }
                    }
                    (gid, top)
                }
                None => (table_id, 0.0),
            };
            for r in group.rows.clone() {
                let x = if group.bx.is_some() { 0.0 } else { hs };
                let rid = self.push_table_part(
                    m.rows[r],
                    Rect::new(x, row_y[r] - origin_y, inner_width, heights[r]),
                );
                self.get_mut(parent).children.push(rid);
                for &c in &bt.get(m.rows[r]).children {
                    if let Kind::Placeholder { target, .. } = bt.get(c).kind {
                        self.push_placeholder(rid, target, 0.0, 0.0);
                    }
                }
                row_ids.push(rid);
                row_origin.push(hs);
            }
        }
        for &c in &node.children {
            if let Kind::Placeholder { target, .. } = bt.get(c).kind {
                self.push_placeholder(table_id, target, 0.0, 0.0);
            }
        }

        // Place, stretch and align the cells.
        for (i, (cell, out)) in m.cells.iter().zip(&outs).enumerate() {
            let height = row_y[cell.row + cell.rowspan - 1] + heights[cell.row + cell.rowspan - 1]
                - row_y[cell.row];
            let b = self.boxes[out.id.index()].border;
            let p = self.boxes[out.id.index()].padding;
            let inner = (height - b.top - b.bottom - p.top - p.bottom).max(0.0);
            let shift = match cell_align(&bt.get(cell.bx).style) {
                Align::Top => 0.0,
                Align::Middle => (inner - out.content_height) / 2.0,
                Align::Bottom => inner - out.content_height,
                Align::Baseline => ascent[cell.row].unwrap_or(out.baseline) - out.baseline,
            }
            .max(0.0);
            if shift != 0.0 {
                let children = self.boxes[out.id.index()].children.clone();
                for c in children {
                    let cb = self.get_mut(c);
                    cb.content.y += shift;
                    if let BoxKind::Text(t) | BoxKind::ListMarker(t) = &mut cb.kind {
                        t.baseline += shift;
                    }
                }
            }
            let (paint_style, paint_border) = m.cell_paint[i].clone();
            let x = col_x[cell.col] - row_origin.get(cell.row).copied().unwrap_or(0.0);
            let cb = self.get_mut(out.id);
            cb.content = Rect::new(x + b.left + p.left, b.top + p.top, cb.content.width, inner);
            if m.collapse {
                // Paint the owned edges whole: grow the border box out by
                // the other half on those sides.
                cb.border = paint_border;
            }
            cb.style = paint_style;
            if let Some(&rid) = row_ids.get(cell.row) {
                self.get_mut(rid).children.push(out.id);
            }
        }

        let first_baseline = (nrows > 0)
            .then(|| ascent[0].map(|a| row_y[0] + a + border.top + padding.top))
            .flatten();
        let border_box_height = content_height + pad_v;
        (table_id, sanitize(border_box_height), first_baseline)
    }

    /// The layout box of a row group or row (which draw no borders or
    /// backgrounds of their own; see the module docs).
    fn push_table_part(&mut self, bx: BoxIdx, content: Rect) -> LayoutBoxId {
        let node = self.bt.get(bx);
        let style = Arc::new(ComputedStyle {
            border_style: Edges::all(BorderStyle::None),
            background_color: Color::TRANSPARENT,
            background_image: Arc::new(Vec::new()),
            box_shadow: Arc::new(Vec::new()),
            ..(*node.style).clone()
        });
        self.push(LayoutBox {
            kind: BoxKind::Block,
            node: node.node,
            pseudo: node.pseudo,
            style,
            content: Rect::new(
                sanitize(content.x),
                sanitize(content.y),
                sanitize(content.width).max(0.0),
                sanitize(content.height).max(0.0),
            ),
            padding: Edges::all(0.0),
            border: Edges::all(0.0),
            margin: Edges::all(0.0),
            children: Vec::new(),
        })
    }

    /// Lay out a cell with a border box `width` wide and layout borders
    /// `border`, in a table whose content box is `cb_width` wide.
    fn layout_table_cell(
        &mut self,
        bx: BoxIdx,
        width: f32,
        border: Edges<f32>,
        cb_width: f32,
    ) -> CellOut {
        let node = self.bt.get(bx);
        let style = node.style.clone();
        let padding = resolve_edges(&style.padding, cb_width);
        let content_width =
            (width - padding.left - padding.right - border.left - border.right).max(0.0);
        let id = self.push(LayoutBox {
            kind: BoxKind::Block,
            node: node.node,
            pseudo: node.pseudo,
            style: style.clone(),
            content: Rect::new(0.0, 0.0, content_width, 0.0),
            padding,
            border,
            margin: Edges::all(0.0),
            children: Vec::new(),
        });
        let bfc = self.enter_bfc();
        self.child_y_hint = 0.0;
        let mut content = self.layout_children(bx, id, content_width, None, false, false);
        if let Some(bottom) = self.leave_bfc(bfc) {
            content.height = content.height.max(bottom);
        }
        let edges_v = padding.top + padding.bottom + border.top + border.bottom;
        let content_height = sanitize(content.height).max(0.0);
        let specified =
            resolve_size_indefinite(style.height, None).map(|h| match style.box_sizing {
                BoxSizing::ContentBox => h + edges_v,
                BoxSizing::BorderBox => h.max(edges_v),
            });
        let min = resolve_size_indefinite(style.min_height, None).map(|h| match style.box_sizing {
            BoxSizing::ContentBox => h + edges_v,
            BoxSizing::BorderBox => h.max(edges_v),
        });
        let height = (content_height + edges_v)
            .max(specified.unwrap_or(0.0))
            .max(min.unwrap_or(0.0));
        self.get_mut(id).content.height = content_height;
        let top = border.top + padding.top;
        CellOut {
            id,
            content_height,
            height: sanitize(height),
            baseline: content
                .first_baseline
                .map_or(top + content_height, |b| b + top),
        }
    }
}

/// A laid-out cell before it is placed.
struct CellOut {
    id: LayoutBoxId,
    /// Height of its content, before stretching.
    content_height: f32,
    /// Border-box height it needs.
    height: f32,
    /// Its baseline from the border-box top.
    baseline: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Align {
    Top,
    Middle,
    Bottom,
    Baseline,
}

fn cell_align(style: &ComputedStyle) -> Align {
    match style.vertical_align {
        VerticalAlign::Top | VerticalAlign::TextTop => Align::Top,
        VerticalAlign::Middle => Align::Middle,
        VerticalAlign::Bottom | VerticalAlign::TextBottom => Align::Bottom,
        _ => Align::Baseline,
    }
}

/// Grow `heights` by `extra` in total, in proportion to their sizes
/// (equally if they are all zero).
fn grow(heights: &mut [f32], extra: f32) {
    let sum: f32 = heights.iter().sum();
    let n = heights.len() as f32;
    for h in heights.iter_mut() {
        *h += if sum > 0.0 {
            extra * *h / sum
        } else {
            extra / n
        };
    }
}

/// Add what `columns` lack of `target` in total to the field `get`
/// selects, in proportion to their max-content widths (equally if those
/// are all zero).
fn spread(columns: &mut [Column], target: f32, get: impl Fn(&mut Column) -> &mut f32) {
    let have: f32 = columns.iter_mut().map(|c| *get(c)).sum();
    let excess = target - have;
    if excess <= 0.0 || columns.is_empty() {
        return;
    }
    let weights: Vec<f32> = columns.iter().map(|c| c.max).collect();
    let total: f32 = weights.iter().sum();
    let n = columns.len() as f32;
    for (c, w) in columns.iter_mut().zip(weights) {
        let share = if total > 0.0 {
            excess * w / total
        } else {
            excess / n
        };
        *get(c) = sanitize(*get(c) + share);
    }
}

/// Share `available` among `columns` (CSS Tables 3 §3.10): interpolate
/// between the min-content, percentage, specified, and max-content
/// guesses, or hand out what's left beyond the max-content one.
fn distribute(columns: &[Column], available: f32) -> Vec<f32> {
    let n = columns.len();
    if n == 0 {
        return Vec::new();
    }
    let g_min: Vec<f32> = columns.iter().map(|c| c.min).collect();
    let pct = |c: &Column| {
        c.percent
            .map(|p| c.min.max(resolve_lp(LengthPct::Percent(p), available)))
    };
    let g_pct: Vec<f32> = columns.iter().map(|c| pct(c).unwrap_or(c.min)).collect();
    let g_spec: Vec<f32> = columns
        .iter()
        .map(|c| pct(c).unwrap_or(if c.fixed { c.max } else { c.min }))
        .collect();
    let g_max: Vec<f32> = columns.iter().map(|c| pct(c).unwrap_or(c.max)).collect();
    let sum = |g: &[f32]| g.iter().sum::<f32>();
    if available <= sum(&g_min) {
        return g_min;
    }
    for (lo, hi) in [(&g_min, &g_pct), (&g_pct, &g_spec), (&g_spec, &g_max)] {
        let (a, b) = (sum(lo), sum(hi));
        if available <= b {
            let t = if b > a {
                (available - a) / (b - a)
            } else {
                0.0
            };
            return lo
                .iter()
                .zip(hi.iter())
                .map(|(l, h)| sanitize(l + (h - l) * t))
                .collect();
        }
    }
    let mut out = g_max;
    let excess = available - sum(&out);
    let auto: Vec<usize> = (0..n)
        .filter(|&i| !columns[i].fixed && columns[i].percent.is_none())
        .collect();
    let weighted = |idx: &[usize], out: &mut Vec<f32>, by_max: bool| -> bool {
        if idx.is_empty() {
            return false;
        }
        let weights: Vec<f32> = idx
            .iter()
            .map(|&i| if by_max { columns[i].max } else { 1.0 })
            .collect();
        let total: f32 = weights.iter().sum();
        if total <= 0.0 {
            return false;
        }
        for (&i, w) in idx.iter().zip(weights) {
            out[i] = sanitize(out[i] + excess * w / total);
        }
        true
    };
    let fixed: Vec<usize> = (0..n).filter(|&i| columns[i].fixed).collect();
    let percent: Vec<usize> = (0..n).filter(|&i| columns[i].percent.is_some()).collect();
    let all: Vec<usize> = (0..n).collect();
    let _ = weighted(&auto, &mut out, true)
        || weighted(&auto, &mut out, false)
        || weighted(&fixed, &mut out, true)
        || weighted(&percent, &mut out, false)
        || weighted(&all, &mut out, false);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(min: f32, max: f32) -> Column {
        Column {
            min,
            max,
            fixed: false,
            percent: None,
        }
    }

    #[test]
    fn distributes_between_guesses() {
        let cols = [col(10.0, 100.0), col(20.0, 20.0)];
        assert_eq!(distribute(&cols, 30.0), [10.0, 20.0]);
        assert_eq!(distribute(&cols, 5.0), [10.0, 20.0]);
        // Halfway from min to max for the first column.
        assert_eq!(distribute(&cols, 75.0), [55.0, 20.0]);
        // Beyond max-content: in proportion to max-content.
        assert_eq!(distribute(&cols, 240.0), [200.0, 40.0]);
        let fixed = Column {
            fixed: true,
            ..col(10.0, 50.0)
        };
        assert_eq!(distribute(&[fixed, col(10.0, 40.0)], 200.0), [50.0, 150.0]);
        let pct = Column {
            percent: Some(50.0),
            ..col(10.0, 20.0)
        };
        assert_eq!(distribute(&[pct, col(10.0, 20.0)], 200.0), [100.0, 100.0]);
    }

    #[test]
    fn collapsed_border_conflicts() {
        let c = |width, style, origin| Candidate {
            width,
            style,
            color: Color::TRANSPARENT,
            origin,
        };
        let wide = c(3.0, BorderStyle::Dotted, 0);
        let narrow = c(1.0, BorderStyle::Double, 4);
        assert_eq!(narrow.resolve(wide).width, 3.0);
        let hidden = c(0.0, BorderStyle::Hidden, 0);
        assert_eq!(wide.resolve(hidden).style, BorderStyle::Hidden);
        let none = c(10.0, BorderStyle::None, 4);
        assert_eq!(none.resolve(narrow).style, BorderStyle::Double);
        let solid = c(1.0, BorderStyle::Solid, 0);
        assert_eq!(solid.resolve(narrow).style, BorderStyle::Double);
        let cell = c(1.0, BorderStyle::Solid, 4);
        assert_eq!(solid.resolve(cell).origin, 4);
    }
}
