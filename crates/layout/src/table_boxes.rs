//! Anonymous table objects ([CSS 2.1 §17.2.1][anon]): the box tree
//! fix-ups that give every table a well-formed structure of row groups,
//! rows and cells.
//!
//! [anon]: https://www.w3.org/TR/CSS21/tables.html#anonymous-boxes
//!
//! - Whitespace-only text directly inside a table, row group or row is
//!   dropped.
//! - Inside a table or row group, each run of children that aren't rows
//!   (or row groups, columns and captions, for a table) is wrapped in an
//!   anonymous row; inside a row, each run of non-cells in an anonymous
//!   cell.
//! - Elsewhere, each run of table parts (cells, rows, row groups) is
//!   wrapped in an anonymous table: inline-level inside an inline box,
//!   block-level otherwise. Stray captions become blocks and stray
//!   columns are dropped.
//! - Captions move from the table grid box to its wrapper.
//!
//! Out-of-flow placeholders stay where they are, without generating
//! cells: table layout gives them a static position at their parent's
//! origin.

use std::sync::Arc;

use luma_style::{ComputedStyle, Display};

use crate::box_tree::{BoxIdx, BoxTree, Kind, anonymous_style};

impl BoxTree {
    /// Table fix-ups for `idx`. Returns whether the box was a table part
    /// that needs no other fix-up.
    pub(crate) fn fix_table_parts(&mut self, idx: BoxIdx) -> bool {
        match self.nodes[idx].kind {
            Kind::Table => {
                self.drop_blank_text(idx);
                self.wrap_runs(
                    idx,
                    |k| {
                        matches!(
                            k,
                            Kind::TableRowGroup
                                | Kind::TableRow
                                | Kind::TableColumn { .. }
                                | Kind::TableColumnGroup { .. }
                                | Kind::TableCaption
                        )
                    },
                    Kind::TableRow,
                    Display::TableRow,
                );
                true
            }
            Kind::TableRowGroup => {
                self.drop_blank_text(idx);
                self.wrap_runs(
                    idx,
                    |k| matches!(k, Kind::TableRow),
                    Kind::TableRow,
                    Display::TableRow,
                );
                true
            }
            Kind::TableRow => {
                self.drop_blank_text(idx);
                self.wrap_runs(
                    idx,
                    |k| matches!(k, Kind::TableCell { .. }),
                    Kind::TableCell {
                        colspan: 1,
                        rowspan: 1,
                    },
                    Display::TableCell,
                );
                true
            }
            Kind::TableColumnGroup { .. } => {
                let children = std::mem::take(&mut self.nodes[idx].children);
                self.nodes[idx].children = children
                    .into_iter()
                    .filter(|&c| matches!(self.nodes[c].kind, Kind::TableColumn { .. }))
                    .collect();
                true
            }
            Kind::TableColumn { .. } => {
                self.nodes[idx].children.clear();
                true
            }
            Kind::TableWrapper { .. } => {
                self.hoist_captions(idx);
                true
            }
            _ => {
                self.wrap_stray_table_parts(idx);
                false
            }
        }
    }

    /// Remove whitespace-only text children of `idx`.
    fn drop_blank_text(&mut self, idx: BoxIdx) {
        let children = std::mem::take(&mut self.nodes[idx].children);
        self.nodes[idx].children = children
            .into_iter()
            .filter(|&c| !matches!(&self.nodes[c].kind, Kind::Text(t) if t.trim_matches(' ').is_empty()))
            .collect();
    }

    /// Wrap each run of children of `idx` that `keep` rejects in a new
    /// anonymous box of `kind` (with `display`), then fix that box up.
    /// Placeholders are left alone, and so is a run of nothing else.
    fn wrap_runs(
        &mut self,
        idx: BoxIdx,
        keep: impl Fn(&Kind) -> bool,
        kind: Kind,
        display: Display,
    ) {
        let children = std::mem::take(&mut self.nodes[idx].children);
        let style = Arc::new(ComputedStyle {
            display,
            ..anonymous_style(&self.nodes[idx].style)
        });
        let mut out = Vec::with_capacity(children.len());
        let mut run: Vec<BoxIdx> = Vec::new();
        let flush = |tree: &mut BoxTree, run: &mut Vec<BoxIdx>, out: &mut Vec<BoxIdx>| {
            if run.iter().all(|&c| tree.nodes[c].kind.is_placeholder()) {
                out.append(run);
                return;
            }
            let anon = tree.push(kind.clone(), None, style.clone());
            tree.nodes[anon].children = std::mem::take(run);
            tree.fix_box(anon);
            out.push(anon);
        };
        for child in children {
            if keep(&self.nodes[child].kind) {
                if !run.is_empty() {
                    flush(self, &mut run, &mut out);
                }
                out.push(child);
            } else {
                run.push(child);
            }
        }
        if !run.is_empty() {
            flush(self, &mut run, &mut out);
        }
        self.nodes[idx].children = out;
    }

    /// Move the captions of wrapper `idx`'s table up into the wrapper,
    /// around the table by `caption-side`.
    fn hoist_captions(&mut self, idx: BoxIdx) {
        let Some(&table) = self.nodes[idx]
            .children
            .iter()
            .find(|&&c| self.nodes[c].kind == Kind::Table)
        else {
            return;
        };
        let children = std::mem::take(&mut self.nodes[table].children);
        let (captions, rest): (Vec<BoxIdx>, Vec<BoxIdx>) = children
            .into_iter()
            .partition(|&c| self.nodes[c].kind == Kind::TableCaption);
        self.nodes[table].children = rest;
        let (top, bottom): (Vec<BoxIdx>, Vec<BoxIdx>) = captions
            .into_iter()
            .partition(|&c| self.nodes[c].style.caption_side == luma_style::CaptionSide::Top);
        let mut out = top;
        out.push(table);
        out.extend(bottom);
        self.nodes[idx].children = out;
    }

    /// Outside a table: wrap runs of table parts of `idx` in anonymous
    /// tables, turn captions into blocks and drop columns.
    fn wrap_stray_table_parts(&mut self, idx: BoxIdx) {
        let is_part = |k: &Kind| {
            matches!(
                k,
                Kind::TableRowGroup | Kind::TableRow | Kind::TableCell { .. }
            )
        };
        if !self.nodes[idx].children.iter().any(|&c| {
            let k = &self.nodes[c].kind;
            is_part(k)
                || matches!(
                    k,
                    Kind::TableCaption | Kind::TableColumn { .. } | Kind::TableColumnGroup { .. }
                )
        }) {
            return;
        }
        let inline = self.nodes[idx].kind == Kind::Inline;
        let parent_style = self.nodes[idx].style.clone();
        let children = std::mem::take(&mut self.nodes[idx].children);
        let mut out = Vec::with_capacity(children.len());
        let mut run: Vec<BoxIdx> = Vec::new();
        let flush = |tree: &mut BoxTree, run: &mut Vec<BoxIdx>, out: &mut Vec<BoxIdx>| {
            if run.is_empty() {
                return;
            }
            let display = if inline {
                Display::InlineTable
            } else {
                Display::Table
            };
            let table_style = Arc::new(ComputedStyle {
                display,
                ..anonymous_style(&parent_style)
            });
            let wrapper = tree.push(Kind::TableWrapper { inline }, None, table_style.clone());
            let table = tree.push(Kind::Table, None, table_style);
            tree.nodes[wrapper].children.push(table);
            // Trailing whitespace belongs outside the table.
            let mut trailing = Vec::new();
            while let Some(&last) = run.last()
                && matches!(&tree.nodes[last].kind, Kind::Text(t) if t.trim_matches(' ').is_empty())
            {
                trailing.push(last);
                run.pop();
            }
            tree.nodes[table].children = std::mem::take(run);
            tree.fix_box(table);
            out.push(wrapper);
            out.extend(trailing.into_iter().rev());
        };
        for child in children {
            let kind = self.nodes[child].kind.clone();
            if is_part(&kind) {
                run.push(child);
                continue;
            }
            let blank = matches!(&kind, Kind::Text(t) if t.trim_matches(' ').is_empty());
            if blank && !run.is_empty() {
                // Whitespace between table parts stays in the run.
                run.push(child);
                continue;
            }
            flush(self, &mut run, &mut out);
            match kind {
                Kind::TableColumn { .. } | Kind::TableColumnGroup { .. } => {}
                Kind::TableCaption => {
                    self.nodes[child].kind = Kind::Block;
                    out.push(child);
                }
                _ => out.push(child),
            }
        }
        flush(self, &mut run, &mut out);
        self.nodes[idx].children = out;
    }
}
