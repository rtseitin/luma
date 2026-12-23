//! Box tree generation: from the DOM and its computed styles to a tree of
//! boxes with no geometry yet ([CSS 2.1 §9.2][boxgen]).
//!
//! [boxgen]: https://www.w3.org/TR/CSS21/visuren.html#box-gen
//!
//! What happens here:
//!
//! - `display: none` subtrees, comments, and the doctype produce nothing.
//! - Elements become block, inline, or inline-block boxes by `display`.
//!   `list-item` boxes are blocks that also remember their marker text.
//!   `flex` and `inline-flex` make flex containers: block-level and atomic
//!   inline-level respectively.
//! - The in-flow children of a flex container are flex items and are
//!   *blockified* ([CSS Flexbox 1 §4][items]): inline and inline-block
//!   children become blocks, `inline-flex` becomes `flex`, and an `<img>`
//!   becomes a block-level image. Each run of text is wrapped in an
//!   anonymous block that becomes one item; whitespace-only runs are
//!   dropped. Items are then stably sorted by `order`, which is also the
//!   order they are painted in.
//! - `::before` and `::after` ([CSS Pseudo-Elements 4][pe]) become the
//!   first and last child box of their element (not of replaced elements,
//!   `<br>`, or form controls), with their generated text as a text
//!   child; `content: ""` still makes an (empty) box. They lay out like
//!   any child: inline by default, blockified in flex containers, possibly
//!   positioned.
//! - Text nodes become text boxes with the whitespace processing of
//!   [CSS Text §4.1][ws] that can be done without knowing line positions:
//!   collapsible whitespace runs become one space and, for `pre-line`,
//!   a newline. Trimming at line edges happens in inline layout.
//! - A block container with both block-level and inline-level children
//!   gets anonymous block boxes around each run of inline-level children
//!   ([§9.2.1.1][anon]). Whitespace-only runs between blocks are dropped.
//! - An inline box containing a block-level box is itself turned into a
//!   block box (a simplification of §9.2.1.1, which would split it).
//! - An `<img>` whose image loaded becomes a replaced image box: atomic
//!   inline-level, or block-level for `display: block`. One that didn't
//!   load is replaced by its `alt` text in an inline (or block) box, and
//!   generates nothing if `alt` is missing or blank. An outermost `<svg>`
//!   is an image too, when the caller supplies one for it in the image map;
//!   otherwise it generates nothing. Its SVG descendants never generate
//!   boxes.
//!
//! - A `table` or `inline-table` element becomes an anonymous wrapper box
//!   (block-level or atomic inline) that takes its place in the flow and
//!   holds the table grid box, which gets the element's children; see the
//!   `table_boxes` module for the anonymous table objects. A generated
//!   (`::before`/`::after`) table or table part is a plain block.
//!
//! - An absolutely positioned or fixed element is *out of flow*: it is
//!   blockified ([CSS Display §2.7][blockify]) and detached from its
//!   parent, which gets a zero-size [`Kind::Placeholder`] in its place.
//!   Flow layout records the placeholder's position, the box's *static
//!   position*, and the positioned pass then lays the box out against its
//!   containing block. Placeholders are inline-level when the element was,
//!   so that its static position follows the text, and they never make
//!   their parent wrap or count as content.
//!
//! The DOM is walked iteratively and the tree is flattened beyond
//! [`MAX_DEPTH`], so arbitrarily deep documents neither overflow the stack
//! here nor in the recursive layout passes that follow.
//!
//! [ws]: https://www.w3.org/TR/css-text-3/#white-space-phase-1
//! [items]: https://www.w3.org/TR/css-flexbox-1/#flex-items
//! [anon]: https://www.w3.org/TR/CSS21/visuren.html#anonymous-block-level
//! [blockify]: https://www.w3.org/TR/css-display-3/#transformations
//! [pe]: https://www.w3.org/TR/css-pseudo-4/#generated-content

use std::sync::Arc;

use luma_dom::{Document, NodeData, NodeId};
use luma_image::ImageData;
use luma_style::{ComputedStyle, Display, PseudoElement, StyleMap, WhiteSpace};

use crate::ImageMap;

/// Boxes nested deeper than this are attached to their nearest ancestor
/// at this depth instead, keeping later recursive passes bounded.
pub(crate) const MAX_DEPTH: usize = 256;

/// Index of a node in a [`BoxTree`].
pub(crate) type BoxIdx = usize;

/// What a box tree node is.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Kind {
    /// A block-level block container.
    Block,
    /// A block container generated to hold inline content next to blocks.
    AnonymousBlock,
    /// An inline box.
    Inline,
    /// An inline-level block container.
    InlineBlock,
    /// A block-level flex container.
    Flex,
    /// An inline-level flex container: an atomic inline.
    InlineFlex,
    /// A block-level grid container.
    Grid,
    /// An inline-level grid container: an atomic inline.
    InlineGrid,
    /// A run of text, already whitespace-collapsed per its `white-space`.
    Text(String),
    /// A forced line break (`<br>`).
    Break,
    /// An inline-level replaced image: an atomic inline.
    Image(Arc<ImageData>),
    /// A block-level replaced image (`display: block`).
    BlockImage(Arc<ImageData>),
    /// The anonymous box around a table and its captions, which takes the
    /// table's place in the flow (CSS 2.1 §17.4): block-level, or an
    /// atomic inline for `inline-table`. Its children are the captions
    /// and exactly one [`Kind::Table`].
    TableWrapper {
        /// `inline-table`.
        inline: bool,
    },
    /// The table grid box.
    Table,
    /// `table-row-group`, `table-header-group`, `table-footer-group`.
    TableRowGroup,
    /// `table-row`
    TableRow,
    /// `table-cell`: a block container.
    TableCell {
        /// Columns spanned, at least 1.
        colspan: u32,
        /// Rows spanned; 0 means to the end of the row group.
        rowspan: u32,
    },
    /// `table-column` or `table-column-group` (with no `table-column`
    /// children): `span` columns.
    TableColumn {
        /// Columns covered, at least 1.
        span: u32,
    },
    /// `table-column-group`; its children are [`Kind::TableColumn`]s.
    TableColumnGroup {
        /// Columns covered when it has no column children.
        span: u32,
    },
    /// `table-caption`: a block container placed above or below the table.
    TableCaption,
    /// Where an out-of-flow box would have been: its static position.
    Placeholder {
        /// The absolutely positioned box.
        target: BoxIdx,
        /// Whether the element was inline-level before blockification.
        inline: bool,
    },
}

impl Kind {
    pub(crate) fn is_block_level(&self) -> bool {
        matches!(
            self,
            Kind::Block
                | Kind::AnonymousBlock
                | Kind::BlockImage(_)
                | Kind::Flex
                | Kind::Grid
                | Kind::TableWrapper { inline: false }
                | Kind::TableCaption
        ) || self.is_table_internal()
    }

    /// Whether the box is part of a table's structure: a table grid box,
    /// row group, row, cell, column, or column group.
    pub(crate) fn is_table_internal(&self) -> bool {
        matches!(
            self,
            Kind::Table
                | Kind::TableRowGroup
                | Kind::TableRow
                | Kind::TableCell { .. }
                | Kind::TableColumn { .. }
                | Kind::TableColumnGroup { .. }
        )
    }

    /// Whether the box is a flex container, block- or inline-level.
    pub(crate) fn is_flex(&self) -> bool {
        matches!(self, Kind::Flex | Kind::InlineFlex)
    }

    /// Whether the box is a grid container, block- or inline-level.
    pub(crate) fn is_grid(&self) -> bool {
        matches!(self, Kind::Grid | Kind::InlineGrid)
    }

    /// Whether the box lays out its children as items (flex or grid):
    /// they are blockified, text runs become anonymous items, and they
    /// are sorted by `order`.
    pub(crate) fn is_item_container(&self) -> bool {
        self.is_flex() || self.is_grid()
    }

    /// Whether this is an out-of-flow box's placeholder.
    pub(crate) fn is_placeholder(&self) -> bool {
        matches!(self, Kind::Placeholder { .. })
    }
}

/// Whether `display` makes a box block-level.
pub(crate) fn is_block_display(display: Display) -> bool {
    matches!(
        display,
        Display::Block
            | Display::ListItem
            | Display::Flex
            | Display::Grid
            | Display::FlowRoot
            | Display::Table
    ) || display.is_table_internal()
}

/// A node in the box tree.
#[derive(Debug, Clone)]
pub(crate) struct BoxNode {
    pub(crate) kind: Kind,
    /// The DOM node, or `None` for anonymous boxes.
    pub(crate) node: Option<NodeId>,
    pub(crate) style: Arc<ComputedStyle>,
    pub(crate) children: Vec<BoxIdx>,
    /// Marker text for `display: list-item` boxes (`"• "`, `"3. "`).
    pub(crate) marker: Option<String>,
    /// The pseudo-element that generated the box (and its text), if any.
    pub(crate) pseudo: Option<PseudoElement>,
    /// Centre the content vertically when the box is taller than it, as
    /// buttons and single-line text fields do.
    pub(crate) center: bool,
}

/// A tree of boxes without geometry.
#[derive(Debug, Clone)]
pub(crate) struct BoxTree {
    pub(crate) nodes: Vec<BoxNode>,
    /// The root block (the `<html>` element's box).
    pub(crate) root: BoxIdx,
    /// The viewport's `overflow-x` and `overflow-y`, taken from the root
    /// element or, when that is `visible`, the body (CSS Overflow 3 §3.3).
    /// Neither element clips its own content then.
    pub(crate) viewport_overflow: (luma_style::Overflow, luma_style::Overflow),
}

impl BoxTree {
    /// Build the box tree for `doc`.
    ///
    /// The root is always a block box, for the `<html>` element when the
    /// document has one and an empty anonymous block otherwise.
    pub(crate) fn build(doc: &Document, styles: &StyleMap, images: &ImageMap) -> Self {
        let mut tree = BoxTree {
            nodes: Vec::new(),
            root: 0,
            viewport_overflow: (luma_style::Overflow::Visible, luma_style::Overflow::Visible),
        };
        let html = doc
            .children(doc.root())
            .find(|&id| doc.get(id).is_element());
        match html.and_then(|id| styles.get_arc(id).map(|s| (id, s))) {
            Some((id, style)) => {
                // The root is always blockified (CSS Display §2.7).
                let (kind, root_style) = match style.display {
                    Display::Block => (Kind::Block, style),
                    Display::Flex => (Kind::Flex, style),
                    Display::InlineFlex => (Kind::Flex, blockified(&style, Display::Flex)),
                    Display::Grid => (Kind::Grid, style),
                    Display::InlineGrid => (Kind::Grid, blockified(&style, Display::Grid)),
                    // A root table is laid out as a block.
                    _ => (Kind::Block, blockified(&style, Display::Block)),
                };
                // The root's overflow is the viewport's.
                let root_style = if root_style.clips_overflow() {
                    tree.viewport_overflow = (root_style.overflow_x, root_style.overflow_y);
                    Arc::new(ComputedStyle {
                        overflow_x: luma_style::Overflow::Visible,
                        overflow_y: luma_style::Overflow::Visible,
                        ..(*root_style).clone()
                    })
                } else {
                    root_style
                };
                tree.root = tree.push(kind, Some(id), root_style);
                tree.build_subtree(doc, styles, images, id);
            }
            None => {
                let style = Arc::new(ComputedStyle {
                    display: Display::Block,
                    ..ComputedStyle::initial()
                });
                tree.root = tree.push(Kind::Block, None, style);
            }
        }
        tree.fix_up();
        tree
    }

    pub(crate) fn get(&self, idx: BoxIdx) -> &BoxNode {
        &self.nodes[idx]
    }

    pub(crate) fn push(
        &mut self,
        kind: Kind,
        node: Option<NodeId>,
        style: Arc<ComputedStyle>,
    ) -> BoxIdx {
        self.nodes.push(BoxNode {
            kind,
            node,
            style,
            children: Vec::new(),
            marker: None,
            pseudo: None,
            center: false,
        });
        self.nodes.len() - 1
    }

    /// Create boxes for everything beneath `root` (whose box is
    /// `self.root`), iteratively, in document order.
    fn build_subtree(
        &mut self,
        doc: &Document,
        styles: &StyleMap,
        images: &ImageMap,
        root: NodeId,
    ) {
        /// A DOM node to build into a box (with its depth), or an
        /// element's `::after`, generated once its children are done.
        enum Work {
            Node(NodeId, BoxIdx, usize),
            After(NodeId, BoxIdx),
        }
        let mut stack: Vec<Work> = Vec::new();
        let root_box = self.root;
        self.push_pseudo(styles, root, root_box, PseudoElement::Before);
        stack.push(Work::After(root, root_box));
        let kids: Vec<NodeId> = doc.children(root).collect();
        stack.extend(kids.into_iter().rev().map(|c| Work::Node(c, root_box, 1)));

        while let Some(work) = stack.pop() {
            let (id, parent, depth) = match work {
                Work::Node(id, parent, depth) => (id, parent, depth),
                Work::After(id, idx) => {
                    self.push_pseudo(styles, id, idx, PseudoElement::After);
                    continue;
                }
            };
            let node = doc.get(id);
            let Some(mut style) = styles.get_arc(id) else {
                continue; // doctype, comment
            };
            // Element children of a flex container are blockified items.
            if self.nodes[parent].kind.is_item_container() && node.is_element() {
                let display = style.display.blockified();
                if display != style.display {
                    style = blockified(&style, display);
                }
                // `float` has no effect on flex and grid items.
                if style.float != luma_style::Float::None {
                    style = Arc::new(ComputedStyle {
                        float: luma_style::Float::None,
                        ..(*style).clone()
                    });
                }
            }
            let kind = match &node.data {
                NodeData::Text(text) => {
                    let collapsed = collapse_whitespace(text, style.white_space);
                    if collapsed.is_empty() {
                        continue;
                    }
                    // `text-transform` applies before shaping (CSS Text 3
                    // §2.1); each text node is taken to start a word.
                    Kind::Text(style.text_transform.apply(&collapsed, true))
                }
                NodeData::Element(el)
                    if matches!(el.name.as_str(), "input" | "select" | "textarea") =>
                {
                    if matches!(style.display, Display::None | Display::Contents) {
                        continue;
                    }
                    let was_inline = !is_block_display(style.display);
                    let out_of_flow = style.position.is_out_of_flow();
                    let style = out_of_flow_style(&style);
                    let focused = styles.focus() == Some(id);
                    let idx = self.push_control(doc, id, el, style, focused);
                    self.attach(parent, idx, out_of_flow, was_inline);
                    continue;
                }
                // A video shows its poster frame, when it has one.
                NodeData::Element(el)
                    if el.name == "img"
                        || el.name == "svg"
                        || (el.name == "video" && images.contains_key(&id)) =>
                {
                    // Replaced elements can't be `contents` (CSS Display 3
                    // Appendix B): they generate nothing.
                    if matches!(style.display, Display::None | Display::Contents) {
                        continue;
                    }
                    let alt = if el.name == "img" {
                        el.attr("alt")
                    } else {
                        None
                    };
                    let was_inline = !is_block_display(style.display);
                    let out_of_flow = style.position.is_out_of_flow();
                    let style = out_of_flow_style(&style);
                    if let Some(idx) = self.push_img(id, style, images, alt) {
                        self.attach(parent, idx, out_of_flow, was_inline);
                    }
                    continue;
                }
                // No box of its own: its pseudo-elements and children
                // belong to the parent box.
                NodeData::Element(_) if style.display == Display::Contents => {
                    self.push_pseudo(styles, id, parent, PseudoElement::Before);
                    stack.push(Work::After(id, parent));
                    let kids: Vec<NodeId> = rendered_children(doc, id);
                    stack.extend(kids.into_iter().rev().map(|c| Work::Node(c, parent, depth)));
                    continue;
                }
                NodeData::Element(el) => match style.display {
                    Display::None | Display::Contents => continue,
                    Display::Block | Display::ListItem | Display::FlowRoot => Kind::Block,
                    Display::Flex => Kind::Flex,
                    Display::InlineFlex => Kind::InlineFlex,
                    Display::Grid => Kind::Grid,
                    Display::InlineGrid => Kind::InlineGrid,
                    Display::Inline if el.name == "br" => Kind::Break,
                    Display::Inline => Kind::Inline,
                    Display::InlineBlock => Kind::InlineBlock,
                    Display::Table => Kind::TableWrapper { inline: false },
                    Display::InlineTable => Kind::TableWrapper { inline: true },
                    Display::TableRowGroup
                    | Display::TableHeaderGroup
                    | Display::TableFooterGroup => Kind::TableRowGroup,
                    Display::TableRow => Kind::TableRow,
                    Display::TableCell => {
                        let is_cell = matches!(el.name.as_str(), "td" | "th");
                        let span = |name: &str, default: u32, max: u32| {
                            if !is_cell {
                                return default;
                            }
                            el.attr(name)
                                .and_then(parse_span)
                                .map_or(default, |n| n.min(max))
                        };
                        Kind::TableCell {
                            colspan: span("colspan", 1, 1000).max(1),
                            rowspan: span("rowspan", 1, 65534),
                        }
                    }
                    Display::TableColumn => Kind::TableColumn {
                        span: column_span(el),
                    },
                    Display::TableColumnGroup => Kind::TableColumnGroup {
                        span: column_span(el),
                    },
                    Display::TableCaption => Kind::TableCaption,
                },
                _ => continue,
            };
            let is_text = matches!(kind, Kind::Text(_) | Kind::Break);
            let is_list_item = style.display == Display::ListItem;
            let was_inline = !is_block_display(style.display);
            // CSS Overflow 3 §3.3: with a `visible` root, the body's
            // overflow is the viewport's, and the body itself doesn't clip.
            if let NodeData::Element(el) = &node.data
                && el.name == "body"
                && parent == self.root
                && self.viewport_overflow
                    == (luma_style::Overflow::Visible, luma_style::Overflow::Visible)
                && style.clips_overflow()
            {
                self.viewport_overflow = (style.overflow_x, style.overflow_y);
                style = Arc::new(ComputedStyle {
                    overflow_x: luma_style::Overflow::Visible,
                    overflow_y: luma_style::Overflow::Visible,
                    ..(*style).clone()
                });
            }
            // Text shares its element's style, so only elements can be out
            // of flow.
            let out_of_flow = node.is_element() && style.position.is_out_of_flow();
            let floated = node.is_element() && style.float != luma_style::Float::None;
            let (kind, style) = if out_of_flow || floated {
                let style = out_of_flow_style(&style);
                let kind = match kind {
                    Kind::Flex | Kind::InlineFlex => Kind::Flex,
                    Kind::Grid | Kind::InlineGrid => Kind::Grid,
                    Kind::TableWrapper { .. } => Kind::TableWrapper { inline: false },
                    _ => Kind::Block,
                };
                (kind, style)
            } else {
                (kind, style)
            };
            let is_table = matches!(kind, Kind::TableWrapper { .. });
            let (idx, table) = if is_table {
                // The wrapper takes the table's place; the table grid box
                // inside it gets the element's children.
                let wrapper = self.push(kind, Some(id), Arc::new(table_wrapper_style(&style)));
                let table = self.push(Kind::Table, Some(id), Arc::new(table_box_style(&style)));
                self.nodes[wrapper].children.push(table);
                (wrapper, table)
            } else {
                let idx = self.push(kind, Some(id), style);
                (idx, idx)
            };
            self.attach(parent, idx, out_of_flow, was_inline);
            if is_list_item {
                let style = self.nodes[idx].style.clone();
                self.nodes[idx].marker = marker_text(doc, id, style.list_style_type);
            }
            if is_text {
                continue;
            }
            let generates_pseudos = !matches!(
                &node.data,
                NodeData::Element(el) if matches!(el.name.as_str(), "input" | "textarea" | "select")
            );
            let idx = table;
            if matches!(&node.data, NodeData::Element(el) if el.name == "button")
                && !self.nodes[idx].kind.is_item_container()
            {
                self.nodes[idx].center = true;
            }
            if generates_pseudos {
                self.push_pseudo(styles, id, idx, PseudoElement::Before);
                stack.push(Work::After(id, idx));
            }
            // Children of boxes at the depth limit are flattened into the
            // same parent, as browsers' parsers do for very deep trees.
            let (child_parent, child_depth) = if depth < MAX_DEPTH {
                (idx, depth + 1)
            } else {
                (parent, depth)
            };
            let kids: Vec<NodeId> = rendered_children(doc, id);
            stack.extend(
                kids.into_iter()
                    .rev()
                    .map(|c| Work::Node(c, child_parent, child_depth)),
            );
        }
    }

    /// Add element `id`'s `::before` or `::after` box (and its text) to
    /// `parent`, the element's own box, if the pseudo-element generates
    /// one.
    fn push_pseudo(&mut self, styles: &StyleMap, id: NodeId, parent: BoxIdx, pe: PseudoElement) {
        let (Some(mut style), Some(text)) =
            (styles.pseudo_arc(id, pe), styles.pseudo_content(id, pe))
        else {
            return;
        };
        // Like any child, a pseudo-element of a flex container is an item.
        if self.nodes[parent].kind.is_item_container() {
            let display = style.display.blockified();
            if display != style.display {
                style = blockified(&style, display);
            }
        }
        let was_inline = !is_block_display(style.display);
        let out_of_flow = style.position.is_out_of_flow();
        let style = out_of_flow_style(&style);
        let kind = match style.display {
            Display::None => return,
            // A generated `contents` box shows its text inline.
            Display::Contents => Kind::Inline,
            Display::Block | Display::ListItem | Display::FlowRoot => Kind::Block,
            Display::Flex => Kind::Flex,
            Display::InlineFlex => Kind::InlineFlex,
            Display::Grid => Kind::Grid,
            Display::InlineGrid => Kind::InlineGrid,
            Display::Inline => Kind::Inline,
            Display::InlineBlock => Kind::InlineBlock,
            // Generated tables (a common clearfix) and table parts are laid
            // out as plain blocks.
            Display::InlineTable => Kind::InlineBlock,
            Display::Table
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableRow
            | Display::TableColumnGroup
            | Display::TableColumn
            | Display::TableCell
            | Display::TableCaption => Kind::Block,
        };
        let idx = self.push(kind, Some(id), style.clone());
        self.nodes[idx].pseudo = Some(pe);
        let text = collapse_whitespace(text, style.white_space);
        if !text.is_empty() {
            let t = self.push(Kind::Text(text), Some(id), style);
            self.nodes[t].pseudo = Some(pe);
            self.nodes[idx].children.push(t);
        }
        self.attach(parent, idx, out_of_flow, was_inline);
    }

    /// Make `idx` a child of `parent`, or, if it is `out_of_flow`, give
    /// `parent` a placeholder for it instead.
    fn attach(&mut self, parent: BoxIdx, idx: BoxIdx, out_of_flow: bool, was_inline: bool) {
        if !out_of_flow || idx == self.root {
            self.nodes[parent].children.push(idx);
            return;
        }
        let style = self.nodes[idx].style.clone();
        let placeholder = self.push(
            Kind::Placeholder {
                target: idx,
                inline: was_inline,
            },
            None,
            style,
        );
        self.nodes[parent].children.push(placeholder);
    }

    /// The box for an `<img>` (or `<svg>`): the image if it loaded, else
    /// its `alt` text. Not attached to a parent.
    fn push_img(
        &mut self,
        id: NodeId,
        style: Arc<ComputedStyle>,
        images: &ImageMap,
        alt: Option<&str>,
    ) -> Option<BoxIdx> {
        let block = is_block_display(style.display);
        if let Some(image) = images.get(&id) {
            let kind = if block {
                Kind::BlockImage(image.clone())
            } else {
                Kind::Image(image.clone())
            };
            return Some(self.push(kind, Some(id), style));
        }
        let text = collapse_whitespace(alt.unwrap_or(""), style.white_space);
        if text.trim_matches(' ').is_empty() {
            return None;
        }
        let kind = if block { Kind::Block } else { Kind::Inline };
        let idx = self.push(kind, Some(id), style.clone());
        let text_idx = self.push(Kind::Text(text), Some(id), style);
        self.nodes[idx].children.push(text_idx);
        Some(idx)
    }

    /// Post-order fix-ups: inline boxes with block children become blocks,
    /// and block containers with mixed children get anonymous blocks.
    ///
    /// Children always have larger indices than their parents, so walking
    /// the arena backwards visits every box after all of its children.
    fn fix_up(&mut self) {
        for idx in (0..self.nodes.len()).rev() {
            self.fix_box(idx);
        }
    }

    /// The fix-ups of one box, whose children are already fixed up.
    pub(crate) fn fix_box(&mut self, idx: BoxIdx) {
        if self.nodes[idx].children.is_empty() {
            return;
        }
        if self.fix_table_parts(idx) {
            return;
        }
        if self.nodes[idx].kind.is_item_container() {
            // Only text is still inline-level here: every element
            // child was blockified.
            self.wrap_inline_runs(idx);
            let mut children = std::mem::take(&mut self.nodes[idx].children);
            children.sort_by_key(|&c| self.nodes[c].style.order);
            self.nodes[idx].children = children;
            return;
        }
        let has_block_child = self.nodes[idx]
            .children
            .iter()
            .any(|&c| self.nodes[c].kind.is_block_level() && !self.is_float(c));
        if !has_block_child {
            return;
        }
        if self.nodes[idx].kind == Kind::Inline {
            self.nodes[idx].kind = Kind::Block;
            // Sizes and vertical margins don't apply to the inline box
            // this stands in for: they mustn't start to now.
            let style = &self.nodes[idx].style;
            use luma_style::{LengthPct, Size};
            let auto = Size::Auto;
            if style.width != auto
                || style.height != auto
                || style.min_width != auto
                || style.min_height != auto
                || style.max_width != luma_style::MaxSize::None
                || style.max_height != luma_style::MaxSize::None
                || style.margin.top != Size::Length(LengthPct::ZERO)
                || style.margin.bottom != Size::Length(LengthPct::ZERO)
                || style.width_content.is_some()
            {
                self.nodes[idx].style = Arc::new(ComputedStyle {
                    width: auto,
                    height: auto,
                    min_width: auto,
                    min_height: auto,
                    max_width: luma_style::MaxSize::None,
                    max_height: luma_style::MaxSize::None,
                    width_content: None,
                    margin: luma_style::Edges {
                        top: Size::Length(LengthPct::ZERO),
                        bottom: Size::Length(LengthPct::ZERO),
                        ..style.margin
                    },
                    ..(**style).clone()
                });
            }
        }
        self.wrap_inline_runs(idx);
    }

    /// CSS 2.1 §9.2.1.1: wrap each maximal run of inline-level children of
    /// `idx` in an anonymous block box. Runs that contain only collapsible
    /// whitespace are dropped.
    pub(crate) fn wrap_inline_runs(&mut self, idx: BoxIdx) {
        let children = std::mem::take(&mut self.nodes[idx].children);
        let container = matches!(
            self.nodes[idx].kind,
            Kind::Flex | Kind::InlineFlex | Kind::Grid | Kind::InlineGrid
        );
        let anon_style = Arc::new(anonymous_style(&self.nodes[idx].style));
        let mut out = Vec::with_capacity(children.len());
        let mut run: Vec<BoxIdx> = Vec::new();

        let flush = |tree: &mut BoxTree, run: &mut Vec<BoxIdx>, out: &mut Vec<BoxIdx>| {
            if run.is_empty() {
                return;
            }
            // Placeholders are not content: a run of them and spaces needs
            // no anonymous block, but the placeholders themselves stay.
            let only_space = run.iter().all(|&c| match &tree.nodes[c].kind {
                // Flex and grid items are never made of space, even preserved.
                Kind::Text(t) if container => t.trim().is_empty(),
                Kind::Text(t) => t.trim_matches(' ').is_empty(),
                Kind::Placeholder { .. } => true,
                _ if tree.is_float(c) => true,
                _ => false,
            });
            if !only_space {
                let anon = tree.push(Kind::AnonymousBlock, None, anon_style.clone());
                tree.nodes[anon].children = std::mem::take(run);
                out.push(anon);
            } else {
                out.extend(
                    run.drain(..)
                        .filter(|&c| tree.nodes[c].kind.is_placeholder() || tree.is_float(c)),
                );
            }
        };

        for child in children {
            if self.nodes[child].kind.is_block_level() && !self.is_float(child) {
                flush(self, &mut run, &mut out);
                out.push(child);
            } else {
                run.push(child);
            }
        }
        flush(self, &mut run, &mut out);
        self.nodes[idx].children = out;
    }

    /// Whether every child of `idx` is inline-level (so the box lays out
    /// its content as lines). A box with no children counts as `true`.
    pub(crate) fn has_inline_content(&self, idx: BoxIdx) -> bool {
        self.nodes[idx]
            .children
            .iter()
            .all(|&c| !self.nodes[c].kind.is_block_level() || self.is_float(c))
    }

    /// Whether `idx` is a floated box (not its text, which shares the
    /// style).
    pub(crate) fn is_float(&self, idx: BoxIdx) -> bool {
        let n = &self.nodes[idx];
        n.style.float != luma_style::Float::None
            && !matches!(
                n.kind,
                Kind::Text(_) | Kind::Break | Kind::Placeholder { .. }
            )
    }
}

/// The children of `id` that can generate boxes: all of them, except
/// that a `<details>` without `open` shows only its first `<summary>`
/// (HTML §15.5.5).
fn rendered_children(doc: &Document, id: NodeId) -> Vec<NodeId> {
    let closed = doc
        .element(id)
        .is_some_and(|e| e.name == "details" && !e.has_attr("open"));
    if closed {
        return doc
            .children(id)
            .find(|&c| doc.element(c).is_some_and(|e| e.name == "summary"))
            .into_iter()
            .collect();
    }
    // Shadow hosts show their shadow tree, and slots what is assigned to
    // them.
    luma_dom::flat_children(doc, id)
}

/// The style of a possibly out-of-flow element: absolutely positioned,
/// fixed, and floated boxes are blockified (CSS Display §2.7).
fn out_of_flow_style(style: &Arc<ComputedStyle>) -> Arc<ComputedStyle> {
    if !style.position.is_out_of_flow() && style.float == luma_style::Float::None {
        return style.clone();
    }
    let display = style.display.blockified();
    if display == style.display {
        style.clone()
    } else {
        blockified(style, display)
    }
}

/// The style of the anonymous wrapper around a table (CSS 2.1 §17.4): the
/// table's inherited properties, plus the properties that place it in
/// its formatting context (`position`, offsets, `float`, `clear`,
/// margins, `z-index`).
fn table_wrapper_style(table: &ComputedStyle) -> ComputedStyle {
    ComputedStyle {
        display: table.display,
        position: table.position,
        inset: table.inset,
        float: table.float,
        clear: table.clear,
        margin: table.margin,
        z_index: table.z_index,
        ..ComputedStyle::inherit_from(table)
    }
}

/// The table grid box's style: everything the wrapper didn't take.
fn table_box_style(table: &ComputedStyle) -> ComputedStyle {
    use luma_style::{LengthPct, Size};
    ComputedStyle {
        position: luma_style::Position::Static,
        inset: luma_style::Edges::all(Size::Auto),
        float: luma_style::Float::None,
        clear: luma_style::Clear::None,
        margin: luma_style::Edges::all(Size::Length(LengthPct::ZERO)),
        z_index: None,
        ..table.clone()
    }
}

/// [The rules for parsing non-negative integers][int], for `colspan`,
/// `rowspan` and `span`.
///
/// [int]: https://html.spec.whatwg.org/multipage/common-microsyntaxes.html#rules-for-parsing-non-negative-integers
fn parse_span(input: &str) -> Option<u32> {
    let s = input.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let s = s.strip_prefix('+').unwrap_or(s);
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    Some(s[..digits].parse().unwrap_or(u32::MAX))
}

/// A `<col>` or `<colgroup>`'s `span`: 1 to 1000, 1 if invalid.
fn column_span(el: &luma_dom::Element) -> u32 {
    if !matches!(el.name.as_str(), "col" | "colgroup") {
        return 1;
    }
    el.attr("span")
        .and_then(parse_span)
        .filter(|&n| n > 0)
        .map_or(1, |n| n.min(1000))
}

/// `style` with its `display` replaced, for blockified boxes.
fn blockified(style: &Arc<ComputedStyle>, display: Display) -> Arc<ComputedStyle> {
    Arc::new(ComputedStyle {
        display,
        ..(**style).clone()
    })
}

/// The style of an anonymous box: inherited properties from the parent,
/// everything else initial, and `display: block`.
pub(crate) fn anonymous_style(parent: &ComputedStyle) -> ComputedStyle {
    ComputedStyle {
        display: Display::Block,
        ..ComputedStyle::inherit_from(parent)
    }
}

/// Marker text for a list item in `style`: a bullet, or its ordinal
/// (counted among `<li>` siblings from an `<ol start>`) formatted per
/// `list-style-type`; `None` for `none`.
fn marker_text(doc: &Document, li: NodeId, style: luma_style::CounterStyle) -> Option<String> {
    use luma_style::CounterStyle as S;
    match style {
        S::None => return None,
        S::Disc | S::Circle | S::Square => return Some(format!("{} ", style.format(0))),
        _ => {}
    }
    let parent = doc.get(li).parent();
    let start: i64 = parent
        .and_then(|p| doc.element(p))
        .and_then(|e| e.attr("start"))
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(1);
    let mut n = start;
    if let Some(parent) = parent {
        for sibling in doc.children(parent) {
            if sibling == li {
                break;
            }
            if doc.element(sibling).is_some_and(|e| e.name == "li") {
                n = n.saturating_add(1);
            }
        }
    }
    let n = n.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    Some(format!("{}. ", style.format(n)))
}

/// Whether `c` is document whitespace for the purposes of collapsing.
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C')
}

/// Within-node whitespace processing (CSS Text §4.1.1).
///
/// - `normal`/`nowrap`: every run of whitespace becomes one space.
/// - `pre-line`: runs containing a newline become one newline, others one
///   space.
/// - `pre`/`pre-wrap`: preserved, except that tabs are expanded to the
///   next multiple of 8 columns (the default tab size) and `\r` is dropped.
pub(crate) fn collapse_whitespace(text: &str, ws: WhiteSpace) -> String {
    match ws {
        WhiteSpace::Normal | WhiteSpace::Nowrap | WhiteSpace::PreLine => {
            let mut out = String::with_capacity(text.len());
            let mut run: Option<bool> = None; // Some(has_newline) while in a run
            for c in text.chars() {
                if is_space(c) {
                    let nl = run.unwrap_or(false) || c == '\n';
                    run = Some(nl);
                } else {
                    if let Some(nl) = run.take() {
                        out.push(if nl && ws == WhiteSpace::PreLine {
                            '\n'
                        } else {
                            ' '
                        });
                    }
                    out.push(c);
                }
            }
            if let Some(nl) = run {
                out.push(if nl && ws == WhiteSpace::PreLine {
                    '\n'
                } else {
                    ' '
                });
            }
            out
        }
        WhiteSpace::Pre | WhiteSpace::PreWrap => {
            let mut out = String::with_capacity(text.len());
            let mut column = 0usize;
            for c in text.chars() {
                match c {
                    '\t' => {
                        let n = 8 - column % 8;
                        out.extend(std::iter::repeat_n(' ', n));
                        column += n;
                    }
                    '\n' => {
                        out.push('\n');
                        column = 0;
                    }
                    '\r' => {}
                    c => {
                        out.push(c);
                        column += 1;
                    }
                }
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;
    use luma_style::{Viewport, style_document};

    /// Build the tree for `html`, then rewrite the dump so element boxes
    /// show their tag name (the dump itself has no DOM access).
    fn dump(html: &str) -> String {
        let doc = luma_html::parse(html);
        let styles = style_document(&doc, &[], Viewport::default());
        let tree = BoxTree::build(&doc, &styles, &ImageMap::new());
        let mut out = String::new();
        let mut stack = vec![(tree.root, 0usize)];
        while let Some((idx, depth)) = stack.pop() {
            let node = &tree.nodes[idx];
            out.push_str(&"  ".repeat(depth));
            match &node.kind {
                Kind::Text(t) => {
                    let _ = write!(out, "Text {t:?}");
                }
                Kind::Break => out.push_str("Break"),
                kind => {
                    let _ = write!(out, "{kind:?}");
                    if let Some(el) = node.node.and_then(|id| doc.element(id)) {
                        let _ = write!(out, " <{}>", el.name);
                    }
                    if let Some(m) = &node.marker {
                        let _ = write!(out, " marker={m:?}");
                    }
                }
            }
            out.push('\n');
            stack.extend(node.children.iter().rev().map(|&c| (c, depth + 1)));
        }
        out
    }

    #[test]
    fn simple_blocks_and_inlines() {
        let out = dump("<p>Hello <b>bold</b> world</p>");
        assert_eq!(
            out,
            "\
Block <html>
  Block <body>
    Block <p>
      Text \"Hello \"
      Inline <b>
        Text \"bold\"
      Text \" world\"
"
        );
    }

    #[test]
    fn hidden_and_non_rendered_nodes_are_skipped() {
        let out = dump(
            "<!DOCTYPE html><head><title>t</title><style>p{}</style></head>
             <body><!-- c --><p hidden>x</p><p style='display:none'>y</p><p>z</p></body>",
        );
        assert_eq!(
            out,
            "\
Block <html>
  Block <body>
    Block <p>
      Text \"z\"
"
        );
    }

    #[test]
    fn anonymous_blocks_wrap_inline_runs() {
        let out = dump("<div>text <i>a</i><p>block</p> <span>tail</span><p>b</p>  </div>");
        assert_eq!(
            out,
            "\
Block <html>
  Block <body>
    Block <div>
      AnonymousBlock
        Text \"text \"
        Inline <i>
          Text \"a\"
      Block <p>
        Text \"block\"
      AnonymousBlock
        Text \" \"
        Inline <span>
          Text \"tail\"
      Block <p>
        Text \"b\"
"
        );
    }

    #[test]
    fn whitespace_only_runs_between_blocks_are_dropped() {
        let out = dump("<div>\n  <p>a</p>\n  <p>b</p>\n</div>");
        assert!(!out.contains("Anonymous"), "{out}");
        assert_eq!(out.matches("Block <p>").count(), 2);
    }

    #[test]
    fn preserved_space_makes_no_grid_items() {
        let out = dump("<div style='display:grid; white-space:pre'><i>a</i>\n<i>b</i>\n</div>");
        assert!(!out.contains("Anonymous"), "{out}");
    }

    #[test]
    fn inline_with_block_child_becomes_block() {
        // (Not <p>: the HTML parser closes a <p> when a <div> starts.)
        let out = dump("<div>x <span>a <div>block</div> b</span> y</div>");
        assert_eq!(
            out,
            "\
Block <html>
  Block <body>
    Block <div>
      AnonymousBlock
        Text \"x \"
      Block <span>
        AnonymousBlock
          Text \"a \"
        Block <div>
          Text \"block\"
        AnonymousBlock
          Text \" b\"
      AnonymousBlock
        Text \" y\"
"
        );
    }

    #[test]
    fn nested_inlines_around_a_block_all_become_blocks() {
        let out = dump("<span><i><div>x</div></i></span>");
        assert!(
            out.contains("Block <span>\n      Block <i>\n        Block <div>"),
            "{out}"
        );
    }

    #[test]
    fn list_items_get_markers() {
        let out =
            dump("<ul><li>a</li><li>b</li></ul><ol start=3><li>c</li><p>not li</p><li>d</li></ol>");
        assert!(out.contains("Block <li> marker=\"\u{2022} \"\n"), "{out}");
        assert!(out.contains("Block <li> marker=\"3. \"\n"), "{out}");
        assert!(out.contains("Block <li> marker=\"4. \"\n"), "{out}");
    }

    #[test]
    fn br_and_inline_block() {
        let out = dump("<p>a<br>b <span style='display:inline-block'>c</span></p>");
        assert_eq!(
            out,
            "\
Block <html>
  Block <body>
    Block <p>
      Text \"a\"
      Break
      Text \"b \"
      InlineBlock <span>
        Text \"c\"
"
        );
    }

    #[test]
    fn flex_children_are_blockified_items() {
        let out = dump(
            "<div style='display:flex'> <span>a</span> text <b>b</b><br>\
             <i style='display:inline-block'>c</i><em style='display:inline-flex'>d</em> </div>",
        );
        assert_eq!(
            out,
            "\
Block <html>
  Block <body>
    Flex <div>
      Block <span>
        Text \"a\"
      AnonymousBlock
        Text \" text \"
      Block <b>
        Text \"b\"
      Block <br>
      Block <i>
        Text \"c\"
      Flex <em>
        AnonymousBlock
          Text \"d\"
"
        );
    }

    #[test]
    fn inline_flex_is_an_atom_and_its_text_an_item() {
        let out = dump("<p>a <span style='display:inline-flex'>b</span> c</p>");
        assert!(
            out.contains("InlineFlex <span>\n        AnonymousBlock\n          Text \"b\""),
            "{out}"
        );
    }

    #[test]
    fn flex_items_sort_by_order_stably() {
        let out = dump(
            "<div style='display:flex'><p>1</p><p style='order:-1'>2</p>\
             <p style='order:1'>3</p><p>4</p><p style='order:-1'>5</p></div>",
        );
        let texts: Vec<&str> = out
            .lines()
            .filter_map(|l| l.trim().strip_prefix("Text "))
            .collect();
        assert_eq!(texts, ["\"2\"", "\"5\"", "\"1\"", "\"4\"", "\"3\""]);
    }

    #[test]
    fn flex_root_and_images_in_flex() {
        let out = dump("<html style='display:inline-flex'><body>x</body></html>");
        assert!(out.starts_with("Flex <html>\n  Block <body>\n"), "{out}");
        // A broken image's alt text becomes a block item.
        let out = dump("<div style='display:flex'><img alt=pic></div>");
        assert!(
            out.contains("Flex <div>\n      Block <img>\n        Text \"pic\""),
            "{out}"
        );
    }

    #[test]
    fn root_is_always_a_block() {
        let out = dump("<html style='display:inline'><body>x</body></html>");
        assert!(out.starts_with("Block <html>\n"), "{out}");
        let empty = {
            let doc = Document::new();
            let styles = style_document(&doc, &[], Viewport::default());
            BoxTree::build(&doc, &styles, &ImageMap::new())
        };
        assert_eq!(empty.nodes.len(), 1);
        assert_eq!(empty.nodes[0].kind, Kind::Block);
    }

    #[test]
    fn collapse_normal() {
        assert_eq!(
            collapse_whitespace("a  b\n\tc", WhiteSpace::Normal),
            "a b c"
        );
        assert_eq!(collapse_whitespace("  a  ", WhiteSpace::Nowrap), " a ");
        assert_eq!(collapse_whitespace("\n\n", WhiteSpace::Normal), " ");
        assert_eq!(collapse_whitespace("", WhiteSpace::Normal), "");
        assert_eq!(
            collapse_whitespace("a\u{a0}b", WhiteSpace::Normal),
            "a\u{a0}b"
        );
    }

    #[test]
    fn collapse_pre_line() {
        assert_eq!(
            collapse_whitespace("a  \n  b   c\n\n d", WhiteSpace::PreLine),
            "a\nb c\nd"
        );
    }

    #[test]
    fn preserve_pre_and_expand_tabs() {
        assert_eq!(collapse_whitespace("a\tb", WhiteSpace::Pre), "a       b");
        assert_eq!(
            collapse_whitespace("12345678\tx\n\ty", WhiteSpace::PreWrap),
            "12345678        x\n        y"
        );
        assert_eq!(collapse_whitespace("a\r\nb", WhiteSpace::Pre), "a\nb");
    }

    #[test]
    fn empty_text_nodes_produce_no_boxes() {
        let out = dump("<p></p><p> </p>");
        assert_eq!(out.matches("Text").count(), 1, "{out}");
        assert!(out.contains("Text \" \""), "{out}");
    }

    #[test]
    fn deep_trees_are_flattened_at_the_depth_limit() {
        let html = "<div>".repeat(MAX_DEPTH * 4) + "deep";
        let doc = luma_html::parse(&html);
        let styles = style_document(&doc, &[], Viewport::default());
        let tree = BoxTree::build(&doc, &styles, &ImageMap::new());
        assert!(
            tree.nodes.len() >= MAX_DEPTH * 4 + 3,
            "html, body, divs, text"
        );
        let mut depth = 0;
        let mut idx = tree.root;
        while let Some(&first) = tree.nodes[idx].children.first() {
            depth += 1;
            idx = first;
        }
        assert!(depth <= MAX_DEPTH + 1, "depth {depth}");
        // Flattening attaches overflow children as siblings of the box at
        // the depth limit, so the first-child spine ends on an empty
        // block; the text is still in the tree.
        assert!(
            tree.nodes
                .iter()
                .any(|n| matches!(&n.kind, Kind::Text(t) if t.contains("deep"))),
            "text survived flattening"
        );
    }
}
