//! DOM tree representation for Luma.
//!
//! This crate owns the document tree and nothing else: no parsing, no
//! styling. The HTML parser writes into it; style and layout read from it.
//!
//! # Storage model
//!
//! Nodes live in a single arena inside [`Document`] and refer to each other
//! by [`NodeId`], a small `Copy` index. Downstream stages (style, layout)
//! keep their per-node data in side tables keyed by `NodeId` rather than
//! adding fields here, so this crate never needs to know about them.
//!
//! # Tolerance
//!
//! The DOM is deliberately permissive. Element and attribute names are not
//! validated, unknown tags are stored exactly as given, and nothing here can
//! fail on malformed input. Error recovery for broken HTML (unclosed tags,
//! misnested elements, stray end tags) is the HTML tree builder's job; its
//! output is always a well-formed tree, and this crate just stores it.

mod document;
mod element;
mod node;
mod traverse;

pub use document::Document;
pub use element::{Attribute, Element};
pub use node::{Node, NodeData, NodeId};
pub use traverse::{Ancestors, Children, Descendants};

/// The name of the element that holds an element's shadow tree.
///
/// Luma emulates shadow DOM in the one tree it has: a shadow root is a
/// real element, the first child of its host. Scripts are shown a
/// separate tree (the script bindings hide the root), style scopes the
/// root's `<style>` rules to it, and rendering follows the *flat tree*
/// ([`flat_children`]): a host shows its shadow tree, with its own
/// children where the tree's `<slot>`s put them.
pub const SHADOW_ROOT: &str = "luma-shadow-root";

/// Give elements the shadow trees their markup declares: a
/// `<template shadowrootmode>` becomes the shadow root of its parent
/// ([HTML §4.12.3][declarative]).
///
/// [declarative]: https://html.spec.whatwg.org/multipage/scripting.html#attr-template-shadowrootmode
pub fn attach_declared_shadow_roots(doc: &mut Document) {
    let templates: Vec<NodeId> = doc
        .descendants(doc.root())
        .filter(|&n| {
            doc.element(n).is_some_and(|e| {
                e.name == "template" && matches!(e.attr("shadowrootmode"), Some("open" | "closed"))
            })
        })
        .collect();
    for template in templates {
        let Some(host) = doc.get(template).parent() else {
            continue;
        };
        let first = doc.get(host).first_child();
        let has_root = first.is_some_and(|c| doc.element(c).is_some_and(|e| e.name == SHADOW_ROOT));
        if !doc.get(host).is_element() || has_root {
            continue;
        }
        let mode = Attribute::new(DECLARED, "");
        let root = doc.create_element(SHADOW_ROOT, vec![mode]);
        let children: Vec<NodeId> = doc.children(template).collect();
        for child in children {
            doc.detach(child);
            doc.append_child(root, child);
        }
        doc.detach(template);
        match doc.get(host).first_child() {
            Some(first) => doc.insert_before(host, root, first),
            None => doc.append_child(host, root),
        }
    }
}

/// The attribute that marks a [`SHADOW_ROOT`] declared in markup:
/// `attachShadow()` takes it over, once.
pub const DECLARED: &str = "luma-declared";

/// The children of `id` in the flat tree, the one that is rendered
/// ([DOM §4.2.2.3][slots]):
///
/// - a shadow host's are its shadow root alone;
/// - a `<slot>` in a shadow tree has the host's children assigned to it
///   (those whose `slot` attribute is its `name`; for the unnamed slot,
///   those without one), or its own children as a fallback if there are
///   none;
/// - anything else has its own.
///
/// [slots]: https://dom.spec.whatwg.org/#finding-slots-and-slotables
pub fn flat_children(doc: &Document, id: NodeId) -> Vec<NodeId> {
    let is_shadow = |n: NodeId| doc.element(n).is_some_and(|e| e.name == SHADOW_ROOT);
    let first = doc.get(id).first_child();
    if let Some(root) = first.filter(|&c| is_shadow(c)) {
        return vec![root];
    }
    let own = || doc.children(id).collect::<Vec<_>>();
    let Some(slot) = doc.element(id).filter(|e| e.name == "slot") else {
        return own();
    };
    let Some(host) = doc
        .ancestors(id)
        .find(|&a| is_shadow(a))
        .and_then(|root| doc.get(root).parent())
    else {
        return own();
    };
    let name = slot.attr("name").unwrap_or("");
    let assigned: Vec<NodeId> = doc
        .children(host)
        .filter(|&c| !is_shadow(c))
        .filter(|&c| match doc.element(c) {
            Some(e) => e.attr("slot").unwrap_or("") == name,
            // Text goes to the unnamed slot; whitespace alone doesn't
            // count as content for it.
            None => name.is_empty() && doc.get(c).as_text().is_some(),
        })
        .collect();
    let has_content = assigned
        .iter()
        .any(|&c| doc.get(c).as_text().is_none_or(|t| !t.trim().is_empty()));
    if has_content { assigned } else { own() }
}
