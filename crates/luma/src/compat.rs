//! What the compatibility harness (`compat/`) compares with Chrome: every
//! element's box and computed style, as JSON, with the time each stage of
//! the run took.

use std::fmt::Write;
use std::time::{Duration, Instant};

use luma_dom::{Document, NodeId};
use luma_layout::{LayoutBoxId, LayoutTree, Rect};
use luma_style::{Affine, StyleMap};

/// The computed properties reported, in this order. The harness asks
/// Chrome for the ones named in the dump, so this is the only list.
const PROPERTIES: &[&str] = &[
    "display",
    "position",
    "float",
    "visibility",
    "opacity",
    "box-sizing",
    "overflow-x",
    "overflow-y",
    "z-index",
    "color",
    "background-color",
    "font-family",
    "font-size",
    "font-weight",
    "font-style",
    "line-height",
    "letter-spacing",
    "text-align",
    "text-transform",
    "white-space",
    "flex-direction",
    "flex-wrap",
    "flex-grow",
    "flex-shrink",
    "justify-content",
    "align-items",
    "row-gap",
    "column-gap",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
];

/// How long the stages of a run took, in the order they first ran.
pub struct Timings {
    last: Instant,
    stages: Vec<(&'static str, Duration)>,
}

impl Timings {
    /// Start the clock.
    pub fn start() -> Self {
        Timings {
            last: Instant::now(),
            stages: Vec::new(),
        }
    }

    /// Everything since the last call was `stage`. A stage that runs twice
    /// is reported once, with the total.
    pub fn done(&mut self, stage: &'static str) {
        let now = Instant::now();
        let spent = now - self.last;
        self.last = now;
        match self.stages.iter_mut().find(|(name, _)| *name == stage) {
            Some((_, total)) => *total += spent,
            None => self.stages.push((stage, spent)),
        }
    }
}

/// The dump: `{"properties": [...], "timings": {stage: ms}, "misses":
/// [...], "width": w, "height": h, "nodes": [...]}`. Each node is
/// `[parent, tag, id, class, rect, text, values]`: `parent` indexes
/// `nodes` (-1 for the root), `rect` is `[x, y, w, h]` in document
/// coordinates or `null` without a box, `text` is the element's own text,
/// and `values` follow `properties`. What is inside an `<svg>` is left out.
pub fn dump(doc: &Document, styles: &StyleMap, tree: &LayoutTree, timings: &Timings) -> String {
    let rects = bounding_rects(doc, tree);
    let mut out = String::from("{\"properties\":[");
    list(&mut out, PROPERTIES.iter(), |out, p| string(out, p));
    out.push_str("],\"timings\":{");
    list(&mut out, timings.stages.iter(), |out, (name, spent)| {
        let _ = write!(out, "\"{name}\":{:.2}", spent.as_secs_f64() * 1000.0);
    });
    out.push_str("},\"misses\":[");
    list(&mut out, luma_loader::replay::misses().iter(), |out, m| {
        string(out, m);
    });
    let _ = write!(
        out,
        "],\"width\":{},\"height\":{},\"nodes\":[",
        tree.document_width(),
        tree.document_height()
    );
    let mut count = 0;
    let mut stack: Vec<(NodeId, i64)> = vec![(doc.root(), -1)];
    while let Some((id, parent)) = stack.pop() {
        let mut child_parent = parent;
        let mut in_svg = false;
        if let (Some(el), Some(style)) = (doc.element(id), styles.get(id)) {
            if count > 0 {
                out.push_str(",\n");
            }
            let _ = write!(out, "[{parent},");
            string(&mut out, &el.name);
            for attr in ["id", "class"] {
                out.push(',');
                string(&mut out, el.attr(attr).unwrap_or(""));
            }
            match rects[id.index()] {
                Some((r, _)) => {
                    let _ = write!(
                        out,
                        ",[{:.2},{:.2},{:.2},{:.2}],",
                        r.x, r.y, r.width, r.height
                    );
                }
                None => out.push_str(",null,"),
            }
            let mut text = String::new();
            for child in doc.children(id) {
                text.push_str(doc.get(child).as_text().unwrap_or(""));
            }
            let text: Vec<&str> = text.split_whitespace().collect();
            string(&mut out, &text.join(" "));
            out.push_str(",[");
            let first = rects[id.index()].map(|(_, first)| tree.get(first));
            list(&mut out, PROPERTIES.iter(), |out, p| {
                string(out, &luma_js::computed_value(style, first, p));
            });
            out.push_str("]]");
            child_parent = count;
            count += 1;
            in_svg = el.name == "svg";
        }
        if !in_svg {
            let children: Vec<NodeId> = doc.children(id).collect();
            stack.extend(children.into_iter().rev().map(|c| (c, child_parent)));
        }
    }
    out.push_str("]}\n");
    out
}

/// For each node, the rectangle around its transformed border boxes
/// (`getBoundingClientRect`) and its first box.
fn bounding_rects(doc: &Document, tree: &LayoutTree) -> Vec<Option<(Rect, LayoutBoxId)>> {
    let mut rects: Vec<Option<(Rect, LayoutBoxId)>> = vec![None; doc.node_count()];
    let mut stack: Vec<(LayoutBoxId, Option<Affine>)> = vec![(tree.root(), None)];
    while let Some((id, outer)) = stack.pop() {
        let b = tree.get(id);
        let border = b.border_rect();
        let own = (b.node.is_some() && b.style.has_transform())
            .then(|| {
                b.style
                    .transform_matrix((border.x, border.y, border.width, border.height))
            })
            .flatten();
        let transform = match (outer, own) {
            (Some(outer), Some(own)) => Some(outer.then_apply(&own)),
            (outer, own) => outer.or(own),
        };
        if let Some(node) = b.node
            && b.pseudo.is_none()
        {
            let r = match &transform {
                Some(m) => luma_layout::transformed_bounds(border, m),
                None => border,
            };
            let slot = &mut rects[node.index()];
            *slot = Some(match *slot {
                None => (r, id),
                Some((a, first)) => {
                    let (x, y) = (a.x.min(r.x), a.y.min(r.y));
                    let union = Rect {
                        x,
                        y,
                        width: (a.x + a.width).max(r.x + r.width) - x,
                        height: (a.y + a.height).max(r.y + r.height) - y,
                    };
                    (union, first)
                }
            });
        }
        stack.extend(b.children.iter().rev().map(|&c| (c, transform)));
    }
    rects
}

fn list<T>(
    out: &mut String,
    items: impl Iterator<Item = T>,
    mut write: impl FnMut(&mut String, T),
) {
    for (i, item) in items.enumerate() {
        if i > 0 {
            out.push(',');
        }
        write(out, item);
    }
}

/// `s` as a JSON string.
fn string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dump_lists_boxes_styles_and_text() {
        let doc = luma_html::parse(
            "<body style='margin:0'><div id=a class='x \"y\"' style='width:10px;height:20px;\
             transform:translateX(5px)'>hi <b style='display:none'>no</b> there</div>\
             <svg><path/></svg>",
        );
        let (styles, tree) = luma_layout::style_and_layout(
            &doc,
            &[],
            &luma_style::MediaEnvironment::new(luma_style::Viewport::default()),
            &mut luma_style::Timeline::new(),
            &luma_text::FontContext::new(),
            &luma_layout::ImageMap::new(),
        );
        let mut timings = Timings::start();
        timings.done("layout");
        let out = dump(&doc, &styles, &tree, &timings);
        assert!(
            out.contains(r#""div","a","x \"y\"",[5.00,0.00,10.00,20.00],"hi there",["block","#),
            "{out}"
        );
        assert!(out.contains(r#""b","","",null,"no",["none","#), "{out}");
        assert!(out.contains(r#""timings":{"layout":"#));
        assert!(out.contains(r#""svg""#) && !out.contains(r#""path""#));
    }
}
