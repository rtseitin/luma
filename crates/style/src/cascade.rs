//! The cascade: collect matching declarations, order them, compute values.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use luma_css::{
    ColorValue, Comparison, ComponentValue, Declaration, Length, LengthPercentage, LengthUnit,
    MathExpr, MediaCondition, MediaFeature, MediaQuery, MediaType, MediaValue, PseudoElement,
    RangeFeature, Rule, Selector, Specificity, Stylesheet,
};
use luma_dom::{Document, NodeId};

use crate::computed::{
    BorderStyle, ClipPath, ClipRect, ComputedStyle, Content, DEFAULT_FONT_SIZE, Display, Edges,
    FlexBasis, LengthPct, LineHeight, Linear, MaxSize, Overflow, ShapeRadius, Size,
};
use crate::content::GeneratedState;
use crate::custom::{CustomDecl, CustomProperties, CustomValue, compute_custom, substitute};
use crate::hints::presentational_hints;
use crate::matching::{ElementState, matches_selector_in};
use crate::properties::{
    FontSizeSpec, FontWeightSpec, LineHeightSpec, Longhand, PendingShorthand, PropertyDeclaration,
    SpecClipPath, SpecFlexBasis, SpecMaxSize, SpecRadius, SpecSize, Value, parse_declaration,
    parse_declaration_value, parse_substituted_longhand,
};
use crate::visual::{Radius, Shadow};

/// The viewport, used for `vw`/`vh` units and media queries.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    /// Width in CSS pixels.
    pub width: f32,
    /// Height in CSS pixels.
    pub height: f32,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            width: 1024.0,
            height: 768.0,
        }
    }
}

/// Computed styles for every node in a document, indexed by [`NodeId`].
///
/// Element nodes get their own style. Text nodes share their parent's
/// style (text inherits everything it needs). Other nodes have none.
#[derive(Debug, Clone)]
pub struct StyleMap {
    styles: Vec<Option<Arc<ComputedStyle>>>,
    /// `::before` and `::after` of elements that have them: the style,
    /// and the generated text if `content` makes a box.
    pseudos: PseudoStyles,
    /// Compounds of selectors that use `:hover`, `:active`, `:focus` or
    /// `:focus-within`, with those pseudo-classes removed, and which of
    /// the states they use.
    state_compounds: Vec<(luma_css::Compound, StateKinds)>,
    /// Whether some element is a query container.
    has_containers: bool,
    /// Whether some length used `ex` or `ch`.
    uses_font_units: bool,
    /// Elements with animations or transitions in progress, with what
    /// recomputing them needs.
    animated: Vec<AnimatedNode>,
    /// The `@keyframes` rules, by name.
    keyframes: Arc<HashMap<String, Arc<crate::animate::Keyframes>>>,

    /// The focused element the styles were computed for.
    focus: Option<NodeId>,
}

/// An animated element: its style before animations, and what its
/// animations are computed against.
#[derive(Debug, Clone)]
struct AnimatedNode {
    id: NodeId,
    /// `::before` or `::after` of `id`, or `id` itself.
    pseudo: Option<PseudoElement>,
    base: Arc<ComputedStyle>,
    parent: Arc<ComputedStyle>,
    is_root: bool,
    root_font_size: f32,
    units: Units,
}

/// A style that [`StyleMap::advance`] changed.
#[derive(Debug, Clone)]
pub struct StyleChange {
    /// The element.
    pub node: NodeId,
    /// Its `::before` or `::after`, when that is what changed.
    pub pseudo: Option<PseudoElement>,
    /// Its previous computed style (shared by the boxes laid out with it).
    pub old: Arc<ComputedStyle>,
    /// Its new computed style.
    pub new: Arc<ComputedStyle>,
}

/// `style` (a box's style, possibly derived from `old`, such as a
/// blockified copy) with the longhands that differ between `old` and
/// `new` taken from `new`: how an animation step reaches every box of an
/// element.
pub fn restyled(style: &ComputedStyle, old: &ComputedStyle, new: &ComputedStyle) -> ComputedStyle {
    let mut out = style.clone();
    for lh in (0..Longhand::COUNT).map(longhand_at) {
        if !same_longhand(old, new, lh) {
            copy_longhand(&mut out, new, lh);
        }
    }
    out
}

/// Properties whose changes only affect painting, not layout, and don't
/// inherit: an animation of only these needs no restyle of other elements
/// and no relayout.
fn paint_only(lh: Longhand) -> bool {
    use Longhand as L;
    matches!(
        lh,
        L::BorderTopColor
            | L::BorderRightColor
            | L::BorderBottomColor
            | L::BorderLeftColor
            | L::BackgroundColor
            | L::Opacity
            | L::ClipPath
            | L::BorderTopLeftRadius
            | L::BorderTopRightRadius
            | L::BorderBottomRightRadius
            | L::BorderBottomLeftRadius
            | L::BoxShadow
            | L::BackgroundPosition
            | L::BackgroundSize
            | L::OutlineColor
            | L::OutlineOffset
            | L::Transform
            | L::TransformOrigin
            | L::Translate
            | L::Rotate
            | L::Scale
            | L::MaskPosition
            | L::MaskSize
            | L::BackdropFilter
            | L::ZIndex
    )
}

/// Whether a declaration's value means the same on any element: no
/// `var()` or `attr()`, no lengths relative to fonts or containers, no
/// `currentcolor` or CSS-wide keywords.
fn context_free(d: &Declaration) -> bool {
    use luma_css::Token;
    fn check(values: &[ComponentValue]) -> bool {
        values.iter().all(|v| match v {
            ComponentValue::Function { name, args } => {
                !matches!(name.to_ascii_lowercase().as_str(), "var" | "env" | "attr") && check(args)
            }
            ComponentValue::Block { content, .. } => check(content),
            ComponentValue::Token(Token::Dimension { unit, .. }) => matches!(
                unit.to_ascii_lowercase().as_str(),
                "px" | "deg" | "rad" | "grad" | "turn" | "vw" | "vh" | "vmin" | "vmax" | "s" | "ms"
            ),
            ComponentValue::Token(Token::Ident(word)) => !matches!(
                word.to_ascii_lowercase().as_str(),
                "currentcolor" | "inherit" | "initial" | "unset" | "revert" | "revert-layer"
            ),
            _ => true,
        })
    }
    check(&d.value)
}

/// `::before` (`false`) and `::after` (`true`) styles by element index,
/// with their generated text.
type PseudoStyles = HashMap<(usize, bool), (Arc<ComputedStyle>, Option<String>)>;

fn pseudo_key(id: NodeId, pe: PseudoElement) -> Option<(usize, bool)> {
    match pe {
        PseudoElement::Before => Some((id.index(), false)),
        PseudoElement::After => Some((id.index(), true)),
        _ => None,
    }
}

/// A set of interaction states: hover, active, focus (including
/// focus-within).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StateKinds(u8);

impl StateKinds {
    /// `:hover`
    pub const HOVER: StateKinds = StateKinds(1);
    /// `:active`
    pub const ACTIVE: StateKinds = StateKinds(2);
    /// `:focus`, `:focus-visible`, `:focus-within`
    pub const FOCUS: StateKinds = StateKinds(4);

    /// Both sets.
    pub fn union(self, other: StateKinds) -> StateKinds {
        StateKinds(self.0 | other.0)
    }

    /// Whether the sets share a state.
    pub fn intersects(self, other: StateKinds) -> bool {
        self.0 & other.0 != 0
    }
}

impl StyleMap {
    /// Whether a change in whether `node` is hovered, active, or focused
    /// (or contains such an element) could change any style: whether some
    /// selector's `:hover`/`:active`/`:focus`/`:focus-within` compound
    /// could match it. Used to skip restyling on pointer movement.
    pub fn depends_on_state(&self, doc: &Document, node: NodeId, kinds: StateKinds) -> bool {
        let state = ElementState::default();
        self.state_compounds
            .iter()
            .filter(|(_, k)| k.intersects(kinds))
            .any(|(c, _)| {
                let sel = Selector {
                    compounds: vec![c.clone()],
                    combinators: Vec::new(),
                    pseudo_element: None,
                    specificity: Specificity::default(),
                };
                matches_selector_in(doc, node, &sel, &state)
            })
    }

    /// The computed style of element `id`'s `::before` or `::after`, if
    /// any rule matches it. It inherits from the element.
    pub fn pseudo(&self, id: NodeId, pe: PseudoElement) -> Option<&ComputedStyle> {
        self.pseudos.get(&pseudo_key(id, pe)?).map(|(s, _)| &**s)
    }

    /// A shared handle to [`StyleMap::pseudo`].
    pub fn pseudo_arc(&self, id: NodeId, pe: PseudoElement) -> Option<Arc<ComputedStyle>> {
        self.pseudos
            .get(&pseudo_key(id, pe)?)
            .map(|(s, _)| s.clone())
    }

    /// The text a `::before` or `::after` generates (counters, quotes and
    /// `attr()` resolved), or `None` if its `content` is `normal` or
    /// `none` and it generates no box. `Some("")` still makes a box.
    pub fn pseudo_content(&self, id: NodeId, pe: PseudoElement) -> Option<&str> {
        self.pseudos.get(&pseudo_key(id, pe)?)?.1.as_deref()
    }

    /// The focused element, if any: form controls show a caret there.
    pub fn focus(&self) -> Option<NodeId> {
        self.focus
    }

    /// Whether some element is a query container, so that styles may
    /// depend on layout: lay out, measure the containers, and restyle
    /// with [`style_document_with`].
    pub fn has_containers(&self) -> bool {
        self.has_containers
    }

    /// Whether some length was in `ex` or `ch`, which depend on font
    /// metrics: measure them for the families in use and restyle inside
    /// [`with_font_ratios`].
    pub fn uses_font_units(&self) -> bool {
        self.uses_font_units
    }

    /// Restyle element `node` after a script changed its `style`
    /// attribute from `old_attr`, without restyling the document, when
    /// that is safe: every declaration that changed is a normal (not
    /// `!important`) declaration of a property that only affects painting
    /// (`transform`, `opacity`, colours and the like), present before and after, whose old value was
    /// the one in effect, and whose values are context-free (no `var()`,
    /// `em`, `currentcolor`, ...). Scroll-driven animations write styles
    /// like that every frame.
    ///
    /// Returns the change (none if nothing changed), or `None`, changing
    /// nothing, when the caller must restyle the whole document.
    pub fn restyle_inline(
        &mut self,
        doc: &Document,
        node: NodeId,
        old_attr: Option<&str>,
        viewport: Viewport,
    ) -> Option<Option<StyleChange>> {
        let el = doc.element(node)?;
        let old_style = self.styles.get(node.index())?.clone()?;
        if self.animated.iter().any(|a| a.id == node) {
            return None;
        }
        let declarations = |text: Option<&str>| -> HashMap<String, Declaration> {
            luma_css::parse_declaration_list(text.unwrap_or(""))
                .into_iter()
                .map(|d| (d.name.clone(), d))
                .collect()
        };
        let before = declarations(old_attr);
        let after = declarations(el.attr("style"));
        let mut names: Vec<&String> = before.keys().chain(after.keys()).collect();
        names.sort();
        names.dedup();
        let is_root = doc.get(node).parent() == Some(doc.root());
        let parent_style = match doc.get(node).parent().filter(|_| !is_root) {
            Some(p) => self.styles.get(p.index())?.clone()?,
            None => Arc::new(ComputedStyle::initial()),
        };
        let root_font_size = doc
            .children(doc.root())
            .find(|&c| doc.get(c).is_element())
            .and_then(|r| self.styles.get(r.index()).cloned().flatten())
            .map_or(DEFAULT_FONT_SIZE, |s| s.font_size);
        let units = Units {
            viewport,
            container: viewport,
        };
        // The longhands one declaration computes to, on this element.
        let compute = |d: &Declaration| -> Option<(Vec<Longhand>, ComputedStyle)> {
            let decls = parse_decls(d);
            let mut longhands = Vec::new();
            for decl in &decls {
                match decl {
                    Decl::Longhand(p) if paint_only(p.longhand) => longhands.push(p.longhand),
                    _ => return None,
                }
            }
            let matched = decls
                .iter()
                .enumerate()
                .map(|(i, decl)| Matched {
                    precedence: precedence(Origin::Author, false),
                    is_style_attr: true,
                    layer: 0,
                    specificity: Specificity::default(),
                    order: i as u32,
                    decl,
                })
                .collect();
            let style = cascade_matched(matched, &parent_style, is_root, root_font_size, units);
            Some((longhands, style))
        };
        let mut new_style = (*old_style).clone();
        let mut changed = false;
        for name in names {
            let (Some(old), Some(new)) = (before.get(name), after.get(name)) else {
                return None;
            };
            if old.value == new.value && old.important == new.important {
                continue;
            }
            if old.important || new.important || !context_free(old) || !context_free(new) {
                return None;
            }
            let (old_longhands, from_old) = compute(old)?;
            // The old value has to be what was in effect, or something
            // else (an `!important` rule) wins and still would.
            if old_longhands
                .iter()
                .any(|&lh| !same_longhand(&old_style, &from_old, lh))
            {
                return None;
            }
            let (new_longhands, from_new) = compute(new)?;
            for lh in new_longhands {
                copy_longhand(&mut new_style, &from_new, lh);
            }
            changed = true;
        }
        if !changed {
            return Some(None);
        }
        let new_style = Arc::new(new_style);
        self.styles[node.index()] = Some(new_style.clone());
        // Text shares its parent's style.
        for child in doc.children(node) {
            if doc.get(child).is_text() {
                self.styles[child.index()] = Some(new_style.clone());
            }
        }
        Some(Some(StyleChange {
            node,
            pseudo: None,
            old: old_style,
            new: new_style,
        }))
    }

    /// Whether [`StyleMap::advance`] may be able to move this page's
    /// animations without a full restyle.
    pub fn has_animated_elements(&self) -> bool {
        !self.animated.is_empty()
    }

    /// Advance the running animations and transitions to `timeline.time`
    /// by recomputing only the animated elements. Returns the changed
    /// styles if every change only affects painting (`transform`,
    /// `opacity`, colours, and the like; `color` too on elements whose
    /// children are all text), so the caller can patch its layout and
    /// repaint. Returns `None`, changing nothing, when something else
    /// moves: the caller restyles the whole document then.
    pub fn advance(
        &mut self,
        doc: &Document,
        timeline: &mut crate::Timeline,
    ) -> Option<Vec<StyleChange>> {
        let saved = (timeline.transitions.clone(), timeline.moving);
        timeline.moving = false;
        let mut changes = Vec::new();
        for a in &self.animated {
            let frame = crate::animate::Frame {
                keyframes: &self.keyframes,
                parent: &a.parent,
                is_root: a.is_root,
                root_font_size: a.root_font_size,
                units: a.units,
            };
            let i = a.id.index();
            let (new, old) = match a.pseudo {
                None => {
                    let new = frame.animate(a.base.clone(), timeline);
                    let new = frame.transition(i, new, Some(&a.base), timeline);
                    (new, self.styles.get(i).cloned().flatten())
                }
                Some(pe) => (
                    frame.animate(a.base.clone(), timeline),
                    pseudo_key(a.id, pe)
                        .and_then(|k| self.pseudos.get(&k))
                        .map(|(s, _)| s.clone()),
                ),
            };
            let Some(old) = old else {
                continue;
            };
            if Arc::ptr_eq(&old, &new) || *old == *new {
                continue;
            }
            let text_only = || doc.children(a.id).all(|c| !doc[c].is_element());
            let ok = (0..Longhand::COUNT).map(longhand_at).all(|lh| {
                same_longhand(&old, &new, lh)
                    || paint_only(lh)
                    || (matches!(lh, Longhand::Color | Longhand::TextFillColor) && text_only())
            });
            if !ok {
                (timeline.transitions, timeline.moving) = saved;
                return None;
            }
            changes.push(StyleChange {
                node: a.id,
                pseudo: a.pseudo,
                old,
                new,
            });
        }
        for c in &changes {
            if let Some(pe) = c.pseudo {
                if let Some(entry) = pseudo_key(c.node, pe).and_then(|k| self.pseudos.get_mut(&k)) {
                    entry.0 = c.new.clone();
                }
                continue;
            }
            let i = c.node.index();
            self.styles[i] = Some(c.new.clone());
            if let Some(p) = timeline.previous.get_mut(i) {
                *p = Some(c.new.clone());
            }
            // Text inside shares its element's style.
            for child in doc.children(c.node) {
                if let Some(slot) = self.styles.get_mut(child.index())
                    && slot.as_ref().is_some_and(|s| Arc::ptr_eq(s, &c.old))
                {
                    *slot = Some(c.new.clone());
                }
            }
        }
        Some(changes)
    }

    /// The distinct `font-family` lists of the styled elements.
    pub fn font_families(&self) -> Vec<Vec<String>> {
        let mut out: Vec<Vec<String>> = Vec::new();
        for s in self.styles.iter().flatten() {
            if !out.contains(&s.font_family) {
                out.push(s.font_family.clone());
            }
        }
        out
    }

    /// The computed style of a node, if it has one.
    pub fn get(&self, id: NodeId) -> Option<&ComputedStyle> {
        self.styles.get(id.index()).and_then(|s| s.as_deref())
    }

    /// A shared handle to the computed style of a node, if it has one.
    /// Cheap to clone; lets later stages keep styles alive without
    /// borrowing the map.
    pub fn get_arc(&self, id: NodeId) -> Option<Arc<ComputedStyle>> {
        self.styles.get(id.index()).and_then(Clone::clone)
    }

    /// Number of slots (equals the document's node count).
    pub fn len(&self) -> usize {
        self.styles.len()
    }

    /// Whether the map is empty.
    pub fn is_empty(&self) -> bool {
        self.styles.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    UserAgent,
    Author,
}

/// A declaration ready for the cascade.
#[derive(Clone)]
pub(crate) enum Decl {
    /// A longhand (possibly from a shorthand, possibly with `var()`).
    Longhand(PropertyDeclaration),
    /// A custom property.
    Custom(CustomDecl),
}

/// Parse a declaration into cascade declarations: one custom property, or
/// the longhands it expands to.
pub(crate) fn parse_decls(d: &Declaration) -> Vec<Decl> {
    if d.name.starts_with("--") {
        return vec![Decl::Custom(CustomDecl {
            name: Arc::from(d.name.as_str()),
            value: CustomValue::parse(&d.value),
        })];
    }
    parse_declaration(d)
        .into_iter()
        .map(Decl::Longhand)
        .collect()
}

/// A flattened rule: media queries already evaluated, declarations already
/// parsed into longhands.
struct RuleEntry {
    selectors: Vec<Selector>,
    /// The `@container` conditions around the rule; all must hold.
    containers: Arc<[Arc<luma_css::ContainerRule>]>,
    decls: Arc<[(Decl, bool)]>,
    /// The pseudo-element the selectors end in, if any.
    pseudo: Option<PseudoElement>,
    origin: Origin,
    scope: Scope,
    /// Index into the `Layers` tree.
    layer: usize,
    order: u32,
}

struct Matched<'a> {
    /// Cascade precedence: higher wins. UA normal < presentational hints <
    /// author normal < author !important < UA !important.
    precedence: u8,
    /// The `style` attribute beats any selector of the same precedence.
    is_style_attr: bool,
    /// Cascade layer order: higher wins. Reversed for `!important`.
    layer: u32,
    specificity: Specificity,
    order: u32,
    decl: &'a Decl,
}

impl Matched<'_> {
    /// The cascade's sort key: the last one wins.
    fn order(&self) -> (u8, bool, u32, Specificity, u32) {
        (
            self.precedence,
            self.is_style_attr,
            self.layer,
            self.specificity,
            self.order,
        )
    }
}

fn precedence(origin: Origin, important: bool) -> u8 {
    match (origin, important) {
        (Origin::UserAgent, false) => 0,
        (Origin::Author, false) => 2,
        (Origin::Author, true) => 3,
        (Origin::UserAgent, true) => 4,
    }
}

/// Presentational hints are author-level declarations that every author
/// rule overrides, so they sit just above the UA's normal declarations.
const HINT_PRECEDENCE: u8 = 1;

fn ua_stylesheet() -> &'static Stylesheet {
    static UA: OnceLock<Stylesheet> = OnceLock::new();
    UA.get_or_init(|| luma_css::parse_stylesheet(include_str!("ua.css")))
}

/// Extra UA rules for documents in quirks mode (HTML §15.3.8, as in
/// browsers' `quirks.css`): tables don't inherit text styles.
fn quirks_stylesheet() -> &'static Stylesheet {
    static QUIRKS: OnceLock<Stylesheet> = OnceLock::new();
    QUIRKS.get_or_init(|| {
        luma_css::parse_stylesheet(
            "table { text-align: start; white-space: normal; line-height: normal; \
             font-weight: normal; font-size: medium; font-style: normal; } \
             form { margin-bottom: 1em; } img[align=left i] { margin-right: 3px; } \
             img[align=right i] { margin-left: 3px; }",
        )
    })
}

/// Whether the document is in quirks mode: it has no doctype. (Old
/// doctypes that also trigger quirks mode are treated as standards.)
fn is_quirks(doc: &Document) -> bool {
    !doc.children(doc.root())
        .any(|n| matches!(doc.get(n).data, luma_dom::NodeData::Doctype { .. }))
}

/// Stylesheets from `<style>` elements, and those of `extra` that belong to
/// a node of the document, in document order. A `media`
/// attribute wraps the sheet in an `@media` rule.
///
/// Parsed sheets are remembered by their text, so restyling (for hover,
/// resizing, animation) doesn't parse a page's inline CSS again.
///
/// Those in shadow trees come with the name of their host.
fn document_stylesheets(doc: &Document, extra: &[Stylesheet]) -> Vec<OwnSheet> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::sync::Mutex;
    type Cache = HashMap<u64, Vec<(String, Option<String>, Arc<Stylesheet>)>>;
    static CACHE: Mutex<Option<(Cache, usize)>> = Mutex::new(None);
    /// Bytes of CSS text the cache may hold before it starts over.
    const LIMIT: usize = 64 << 20;

    doc.descendants(doc.root())
        .filter_map(|id| {
            let el = doc
                .element(id)
                .filter(|e| e.name == "style" || e.name == "link")?;
            // A `<style>` in a shadow tree styles that tree only.
            let host = doc
                .ancestors(id)
                .find(|&a| {
                    doc.element(a)
                        .is_some_and(|e| e.name == luma_dom::SHADOW_ROOT)
                })
                .and_then(|root| doc.get(root).parent())
                .and_then(|host| doc.element(host))
                .map(|e| e.name.clone());
            let linked = extra.iter().enumerate();
            let linked = linked.filter(|(_, sheet)| sheet.owner == Some(id.index()));
            let mut sheets: Vec<OwnSheet> = linked
                .map(|(i, _)| (SheetSource::Extra(i), host.clone()))
                .collect();
            if el.name == "link" {
                return Some(sheets);
            }
            let text = doc.text_content(id);
            let text = match &host {
                Some(host) => shadow_css(&text, host),
                None => text,
            };
            let media = el
                .attr("media")
                .filter(|m| !m.trim().is_empty())
                .map(str::to_owned);
            let mut h = DefaultHasher::new();
            text.hash(&mut h);
            media.hash(&mut h);
            let key = h.finish();
            let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let (cache, _) = guard.get_or_insert_with(|| (HashMap::new(), 0));
            if let Some((_, _, sheet)) = cache
                .get(&key)
                .and_then(|v| v.iter().find(|(t, m, _)| *t == text && *m == media))
            {
                sheets.push((SheetSource::Style(sheet.clone()), host));
                return Some(sheets);
            }
            drop(guard);
            let sheet = luma_css::parse_stylesheet(&text);
            let sheet = Arc::new(match &media {
                Some(media) => Stylesheet {
                    rules: vec![Rule::Media(luma_css::MediaRule {
                        queries: luma_css::parse_media_query_list(media),
                        rules: sheet.rules,
                    })],
                    owner: None,
                },
                None => sheet,
            });
            let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let (cache, bytes) = guard.get_or_insert_with(|| (HashMap::new(), 0));
            if *bytes + text.len() > LIMIT {
                cache.clear();
                *bytes = 0;
            }
            *bytes += text.len();
            cache
                .entry(key)
                .or_default()
                .push((text, media, sheet.clone()));
            sheets.push((SheetSource::Style(sheet), host));
            Some(sheets)
        })
        .flatten()
        .collect()
}

/// A stylesheet of the document's own, and for one in a shadow tree, the
/// name of the tree's host.
type OwnSheet = (SheetSource, Option<String>);

/// Where the rules of an [`OwnSheet`] are.
enum SheetSource {
    /// Parsed from a `<style>` element.
    Style(Arc<Stylesheet>),
    /// The `extra` sheet with this index.
    Extra(usize),
}

impl PartialEq for SheetSource {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (SheetSource::Style(a), SheetSource::Style(b)) => Arc::ptr_eq(a, b),
            (SheetSource::Extra(a), SheetSource::Extra(b)) => a == b,
            _ => false,
        }
    }
}

/// Which trees a rule applies in: a page's styles stop at shadow roots,
/// and a shadow tree's stay inside.
#[derive(Clone, PartialEq)]
enum Scope {
    /// The browser's own rules.
    Everywhere,
    /// The document, outside shadow trees.
    Document,
    /// The shadow trees of elements with this name, those elements
    /// (`:host`) and their children (`::slotted()`).
    // shortcut: hosts with one name share their styles, until a page styles
    // them apart
    Shadow(Arc<str>),
}

/// For each node in a shadow tree, the name of the tree's host. Empty if
/// there are no shadow trees.
fn shadow_hosts(doc: &Document) -> HashMap<NodeId, Arc<str>> {
    let mut hosts: HashMap<NodeId, Arc<str>> = HashMap::new();
    for id in doc.descendants(doc.root()) {
        let Some(parent) = doc.get(id).parent() else {
            continue;
        };
        let is_root = doc
            .element(id)
            .is_some_and(|e| e.name == luma_dom::SHADOW_ROOT);
        let host = if is_root {
            doc.element(parent).map(|e| e.name.as_str().into())
        } else {
            hosts.get(&parent).cloned()
        };
        if let Some(host) = host {
            hosts.insert(id, host);
        }
    }
    hosts
}

impl Scope {
    /// Whether `sel`, of a rule with this scope, can apply to element `id`.
    fn includes(
        &self,
        doc: &Document,
        id: NodeId,
        sel: &Selector,
        hosts: &HashMap<NodeId, Arc<str>>,
    ) -> bool {
        // `::part()` reaches into a shadow tree from where its host is.
        let id = match sel.combinators.first() {
            Some(luma_css::Combinator::Part) => match crate::matching::shadow_host(doc, id) {
                Some(host) => host,
                None => return false,
            },
            _ => id,
        };
        let named = |n: NodeId, name: &str| doc.element(n).is_some_and(|e| e.name == name);
        // `:host` and `::slotted()` were rewritten to the host's name.
        let from_host = |host: &str| {
            sel.compounds.last().is_some_and(|c| {
                c.parts
                    .iter()
                    .any(|p| matches!(p, luma_css::SimpleSelector::Type(t) if t == host))
            })
        };
        match self {
            Scope::Everywhere => true,
            Scope::Document => hosts.is_empty() || !hosts.contains_key(&id),
            Scope::Shadow(host) => {
                hosts.get(&id) == Some(host)
                    || from_host(host)
                        && (named(id, host) || doc.get(id).parent().is_some_and(|p| named(p, host)))
            }
        }
    }
}

/// The text of a shadow tree's stylesheet, with the selectors only a
/// shadow tree has rewritten to ones the (single) document tree
/// understands. `host` is the host element's tag name:
///
/// - `:host` is the host, and `:host(x)` the host if it matches `x`;
/// - `::slotted(x)` is a child of the host matching `x`;
/// - `:host-context(x)` matches nothing.
///
/// The result starts with a comment naming the host, so that the same
/// text under different hosts is a different sheet.
fn shadow_css(text: &str, host: &str) -> String {
    let mut out = format!("/* shadow tree of {host} */");
    let mut rest = text;
    while let Some(at) = rest.find(':') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let rewrite = [
            (":host-context(", ":not(*):is("),
            (":host(", "\u{0}:is("),
            ("::slotted(", "\u{0} > :is("),
            (":host", "\u{0}"),
        ]
        .into_iter()
        .find(|(from, _)| {
            tail.starts_with(from)
                // `:host` itself, not a longer name such as `:hostile`.
                && (from.ends_with('(')
                    || !tail[from.len()..]
                        .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        });
        match rewrite {
            Some((from, to)) => {
                out.push_str(&to.replace('\u{0}', host));
                rest = &tail[from.len()..];
            }
            None => {
                out.push(':');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The cascade layers seen so far, as a tree: node 0 is the implicit
/// outermost layer that holds unlayered rules. Layers are ordered by first
/// appearance, and within a layer its sub-layers come before its own
/// rules ([CSS Cascade 5 §6.4.3][order]).
///
/// [order]: https://www.w3.org/TR/css-cascade-5/#layer-ordering
struct Layers {
    /// `(name, children)` per layer; anonymous layers have no name.
    nodes: Vec<(Option<String>, Vec<usize>)>,
}

impl Layers {
    const ROOT: usize = 0;

    fn new() -> Self {
        Self {
            nodes: vec![(None, Vec::new())],
        }
    }

    /// The layer `name` (dotted path) inside `parent`, created if new.
    fn named(&mut self, parent: usize, name: &[String]) -> usize {
        let mut at = parent;
        for part in name {
            let existing = self.nodes[at]
                .1
                .iter()
                .copied()
                .find(|&c| self.nodes[c].0.as_deref() == Some(part.as_str()));
            at = match existing {
                Some(c) => c,
                None => self.push(at, Some(part.clone())),
            };
        }
        at
    }

    fn push(&mut self, parent: usize, name: Option<String>) -> usize {
        let id = self.nodes.len();
        self.nodes.push((name, Vec::new()));
        self.nodes[parent].1.push(id);
        id
    }

    /// Each layer's rank: higher wins for normal declarations. The root
    /// (unlayered rules) ranks last, so highest.
    fn ranks(&self) -> Vec<u32> {
        let mut ranks = vec![0; self.nodes.len()];
        let mut next = 0;
        // Post-order without recursion: children before their parent.
        let mut stack = vec![(Self::ROOT, 0usize)];
        while let Some((node, child)) = stack.pop() {
            if let Some(&c) = self.nodes[node].1.get(child) {
                stack.push((node, child + 1));
                stack.push((c, 0));
            } else {
                ranks[node] = next;
                next += 1;
            }
        }
        ranks
    }
}

/// What flattening needs besides the rules.
struct FlattenCtx<'a> {
    origin: Origin,
    scope: Scope,
    env: &'a MediaEnvironment,
    order: u32,
    layers: Layers,
    /// `@keyframes` by name; a later rule replaces an earlier one.
    keyframes: HashMap<String, Arc<crate::animate::Keyframes>>,
    /// The `@container` rules being flattened, outermost first (without
    /// their nested rules).
    containers: Vec<Arc<luma_css::ContainerRule>>,
    /// Whether some declaration uses a `cq*` unit.
    uses_container_units: bool,
    /// `@property` rules.
    registered: Vec<luma_css::PropertyRule>,
}

fn flatten(rules: &[Rule], layer: usize, ctx: &mut FlattenCtx, out: &mut Vec<RuleEntry>) {
    for rule in rules {
        match rule {
            Rule::Style(sr) => {
                // One entry per target: the element itself, `::before`,
                // `::after`. Other pseudo-elements are not generated.
                let targets = [
                    None,
                    Some(PseudoElement::Before),
                    Some(PseudoElement::After),
                ];
                if !ctx.uses_container_units
                    && sr.declarations.iter().any(|d| has_container_unit(&d.value))
                {
                    ctx.uses_container_units = true;
                }
                let mut decls: Option<Arc<[(Decl, bool)]>> = None;
                for pseudo in targets {
                    let selectors: Vec<Selector> = sr
                        .selectors
                        .iter()
                        .filter(|s| s.pseudo_element == pseudo)
                        .cloned()
                        .collect();
                    if selectors.is_empty() {
                        continue;
                    }
                    let decls = decls
                        .get_or_insert_with(|| {
                            sr.declarations
                                .iter()
                                .flat_map(|d| {
                                    parse_decls(d).into_iter().map(move |pd| (pd, d.important))
                                })
                                .collect()
                        })
                        .clone();
                    if !decls.is_empty() {
                        out.push(RuleEntry {
                            containers: ctx.containers.as_slice().into(),
                            selectors,
                            decls,
                            pseudo,
                            origin: ctx.origin,
                            scope: ctx.scope.clone(),
                            layer,
                            order: ctx.order,
                        });
                    }
                }
                ctx.order += 1;
            }
            Rule::Media(mr) => {
                if mr.queries.iter().any(|q| media_matches_in(q, ctx.env)) {
                    flatten(&mr.rules, layer, ctx, out);
                }
            }
            Rule::Supports(sr) => {
                if supports(&sr.condition) {
                    flatten(&sr.rules, layer, ctx, out);
                }
            }
            Rule::Layer(lr) => {
                let inner = match &lr.name {
                    Some(name) => ctx.layers.named(layer, name),
                    None => ctx.layers.push(layer, None),
                };
                flatten(&lr.rules, inner, ctx, out);
            }
            Rule::LayerStatement(names) => {
                for name in names {
                    ctx.layers.named(layer, name);
                }
            }
            // Container queries are evaluated per element, against the
            // container sizes of the previous layout.
            Rule::Container(cr) => {
                ctx.containers.push(Arc::new(luma_css::ContainerRule {
                    rules: Vec::new(),
                    ..cr.clone()
                }));
                flatten(&cr.rules, layer, ctx, out);
                ctx.containers.pop();
            }
            Rule::Property(p) => ctx.registered.push(p.clone()),
            // Loaders inline imports and load fonts; nothing to cascade.
            Rule::Import(_) | Rule::FontFace(_) => {}
            Rule::Keyframes(k) => {
                ctx.keyframes
                    .insert(k.name.clone(), Arc::new(crate::animate::Keyframes::new(k)));
            }
        }
    }
}

/// Whether a value uses a `cq*` length unit anywhere.
fn has_container_unit(v: &[ComponentValue]) -> bool {
    v.iter().any(|cv| match cv {
        ComponentValue::Token(luma_css::Token::Dimension { unit, .. }) => {
            unit.len() >= 3 && unit[..2].eq_ignore_ascii_case("cq")
        }
        ComponentValue::Function { args, .. } => has_container_unit(args),
        ComponentValue::Block { content, .. } => has_container_unit(content),
        _ => false,
    })
}

/// Whether an `@supports` rule with this condition applies.
pub fn supports(condition: &luma_css::SupportsCondition) -> bool {
    condition.evaluate(&supports_declaration)
}

/// `@supports (property: value)`: true when the property is known and the
/// value parses. Custom properties accept anything.
fn supports_declaration(d: &Declaration) -> bool {
    d.name.starts_with("--") || !parse_declaration(d).is_empty()
}

/// The user's preferred colour scheme, for `prefers-color-scheme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorScheme {
    /// `light` (the default).
    #[default]
    Light,
    /// `dark`
    Dark,
}

/// Everything media queries can ask about.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaEnvironment {
    /// The viewport, for `width`, `height`, `aspect-ratio` and
    /// `orientation`.
    pub viewport: Viewport,
    /// For `prefers-color-scheme`.
    pub color_scheme: ColorScheme,
    /// Device pixels per CSS pixel, for `resolution`.
    pub device_scale: f32,
    /// What is hovered, active and focused, for `:hover` and friends.
    pub state: ElementState,
}

/// Measured font metrics for `ex` and `ch`: by `font-family` list (see
/// [`font_ratio_key`]), the x-height and the advance of `0` as fractions
/// of the font size.
pub type FontRatios = HashMap<String, (f32, f32)>;

/// The key of [`FontRatios`] for a `font-family` list.
pub fn font_ratio_key(family: &[String]) -> String {
    family.join(",")
}

/// Run `f` (which styles documents) with `ratios` for `ex` and `ch`.
/// Without them, or for families not listed, both are half an em, as in
/// browsers without font metrics.
pub fn with_font_ratios<R>(ratios: Arc<FontRatios>, f: impl FnOnce() -> R) -> R {
    let old = FONT_RATIOS.with(|r| std::mem::replace(&mut *r.borrow_mut(), ratios));
    let out = f();
    FONT_RATIOS.with(|r| *r.borrow_mut() = old);
    out
}

thread_local! {
    /// The font ratios set by [`with_font_ratios`].
    static FONT_RATIOS: std::cell::RefCell<Arc<FontRatios>> =
        std::cell::RefCell::default();
    /// Whether the current styling run met an `ex` or `ch` length.
    static FONT_UNITS_USED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl MediaEnvironment {
    /// A light-mode, scale-1 screen with this viewport.
    pub fn new(viewport: Viewport) -> Self {
        Self {
            viewport,
            color_scheme: ColorScheme::Light,
            device_scale: 1.0,
            state: ElementState::default(),
        }
    }
}

impl Default for MediaEnvironment {
    fn default() -> Self {
        Self::new(Viewport::default())
    }
}

/// Evaluate a media query against a light-mode, scale-1 screen. Luma is a
/// screen UA.
pub fn media_matches(q: &MediaQuery, viewport: Viewport) -> bool {
    media_matches_in(q, &MediaEnvironment::new(viewport))
}

/// Evaluate a media query against `env`.
pub fn media_matches_in(q: &MediaQuery, env: &MediaEnvironment) -> bool {
    let type_ok = matches!(q.media_type, MediaType::All | MediaType::Screen);
    let condition_ok = q
        .condition
        .as_ref()
        .is_none_or(|c| condition_matches(c, env));
    (type_ok && condition_ok) != q.negated
}

fn condition_matches(c: &MediaCondition, env: &MediaEnvironment) -> bool {
    match c {
        MediaCondition::Feature(f) => feature_matches(f, env),
        MediaCondition::Not(c) => !condition_matches(c, env),
        MediaCondition::And(cs) => cs.iter().all(|c| condition_matches(c, env)),
        MediaCondition::Or(cs) => cs.iter().any(|c| condition_matches(c, env)),
        MediaCondition::Unknown => false,
    }
}

fn feature_matches(f: &MediaFeature, env: &MediaEnvironment) -> bool {
    let vp = env.viewport;
    let actual = |feature: RangeFeature| match feature {
        RangeFeature::Width => vp.width,
        RangeFeature::Height => vp.height,
        RangeFeature::AspectRatio => {
            if vp.height > 0.0 {
                vp.width / vp.height
            } else {
                f32::INFINITY
            }
        }
        RangeFeature::Resolution => env.device_scale,
    };
    match f {
        MediaFeature::Range { feature, op, value } => {
            // Relative units in media queries use the initial font size.
            let ctx = LengthCtx {
                font_size: DEFAULT_FONT_SIZE,
                ex_ratio: 0.5,
                ch_ratio: 0.5,
                root_font_size: DEFAULT_FONT_SIZE,
                viewport: vp,
                container: vp,
            };
            let (actual, expected, tolerance) = match (feature, value) {
                (RangeFeature::Width | RangeFeature::Height, MediaValue::Length(l)) => {
                    (actual(*feature), ctx.resolve_px(l, 0.0), 0.5)
                }
                (RangeFeature::AspectRatio, MediaValue::Ratio(r)) => (actual(*feature), *r, 1.0e-4),
                (RangeFeature::Resolution, MediaValue::Resolution(r)) => {
                    (actual(*feature), *r, 1.0e-4)
                }
                _ => return false,
            };
            match op {
                Comparison::Lt => actual < expected,
                Comparison::Le => actual <= expected,
                Comparison::Eq => (actual - expected).abs() < tolerance,
                Comparison::Ge => actual >= expected,
                Comparison::Gt => actual > expected,
            }
        }
        MediaFeature::Boolean(feature) => actual(*feature) != 0.0,
        MediaFeature::Discrete { name, value } => {
            let current: &str = match name.as_str() {
                "prefers-color-scheme" => match env.color_scheme {
                    ColorScheme::Light => "light",
                    ColorScheme::Dark => "dark",
                },
                "prefers-reduced-motion"
                | "prefers-reduced-transparency"
                | "prefers-contrast"
                | "prefers-reduced-data" => "no-preference",
                "hover" | "any-hover" => "hover",
                "pointer" | "any-pointer" => "fine",
                "orientation" => {
                    if vp.height >= vp.width {
                        "portrait"
                    } else {
                        "landscape"
                    }
                }
                "forced-colors" | "inverted-colors" => "none",
                "update" => "fast",
                "scripting" => "none",
                "display-mode" => "browser",
                "color-gamut" => "srgb",
                "dynamic-range" | "video-dynamic-range" => "standard",
                // `color` is 8 bits per channel; `monochrome` is 0.
                "color" => "8",
                "grid" | "monochrome" => "0",
                _ => return false,
            };
            match value {
                Some(v) => v == current,
                // Boolean context: true unless the value is `none`, `0`
                // or `no-preference`.
                None => !matches!(current, "none" | "0" | "no-preference"),
            }
        }
        MediaFeature::Unknown => false,
    }
}

/// Compute styles for every element in `doc`, with media queries
/// evaluated for a light-mode, scale-1 screen of `viewport`'s size.
///
/// `extra` are author stylesheets that apply before the document's own
/// `<style>` elements (e.g. external sheets loaded by the caller).
pub fn style_document(doc: &Document, extra: &[Stylesheet], viewport: Viewport) -> StyleMap {
    style_document_in(doc, extra, &MediaEnvironment::new(viewport))
}

/// [`style_document`] with every media feature input given.
pub fn style_document_in(doc: &Document, extra: &[Stylesheet], env: &MediaEnvironment) -> StyleMap {
    style_document_at(doc, extra, env, &mut crate::animation::Timeline::new())
}

/// [`style_document_in`] at the moment `timeline.time` of the document's
/// timeline: running animations and transitions apply their current
/// values. Restyling the same document with the same timeline starts
/// transitions for transitioned properties whose values changed.
pub fn style_document_at(
    doc: &Document,
    extra: &[Stylesheet],
    env: &MediaEnvironment,
    timeline: &mut crate::animation::Timeline,
) -> StyleMap {
    style_document_with(doc, extra, env, timeline, &ContainerSizes::default())
}

/// The content-box sizes of query containers (elements with a
/// `container-type`), from a layout, for `@container` and `cq*` units.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContainerSizes {
    sizes: HashMap<NodeId, (f32, f32)>,
}

impl ContainerSizes {
    /// No sizes: every container query is false.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record container `node`'s content-box `(width, height)`.
    pub fn insert(&mut self, node: NodeId, size: (f32, f32)) {
        self.sizes.insert(node, size);
    }

    /// Container `node`'s size, if known.
    pub fn get(&self, node: NodeId) -> Option<(f32, f32)> {
        self.sizes.get(&node).copied()
    }
}

/// [`style_document_at`] with the query containers sized as in a
/// previous layout. Callers lay out, measure the containers (see
/// [`StyleMap::has_containers`]), and restyle until the sizes settle.
pub fn style_document_with(
    doc: &Document,
    extra: &[Stylesheet],
    env: &MediaEnvironment,
    timeline: &mut crate::animation::Timeline,
    containers: &ContainerSizes,
) -> StyleMap {
    style_document_cached(
        doc,
        extra,
        env,
        timeline,
        containers,
        &mut StyleCache::default(),
    )
}

/// What styling a document again can reuse from the last time. The owner
/// must start over with an empty one whenever the `extra` stylesheets it
/// passes change; everything else is checked.
#[derive(Default)]
pub struct StyleCache {
    rules: Option<Arc<CompiledRules>>,
    /// The font ratios `computed` is for.
    ratios: Arc<FontRatios>,
    /// Whether some length used `ex` or `ch` since `computed` was empty.
    uses_font_units: bool,
    /// Computed styles, by what they were computed from.
    computed: SharedMap,
    /// The styles of the last pass, before animations.
    last: Vec<Option<Arc<ComputedStyle>>>,
}

/// Every rule that applies in one environment, ready for matching.
struct CompiledRules {
    env: MediaEnvironment,
    quirks: bool,
    /// The document's own stylesheets.
    own: Vec<OwnSheet>,
    entries: Vec<RuleEntry>,
    index: RuleIndex,
    pseudos: [(PseudoElement, Vec<RuleEntry>, RuleIndex); 2],
    ranks: Vec<u32>,
    keyframes: Arc<HashMap<String, Arc<crate::animate::Keyframes>>>,
    /// Whether styles depend on container sizes: only through
    /// `@container` rules and `cq*` units.
    queries_containers: bool,
    state_compounds: Vec<(luma_css::Compound, StateKinds)>,
}

impl CompiledRules {
    fn new(extra: &[Stylesheet], own: Vec<OwnSheet>, quirks: bool, env: &MediaEnvironment) -> Self {
        let mut entries = Vec::new();
        let mut ctx = FlattenCtx {
            origin: Origin::UserAgent,
            scope: Scope::Everywhere,
            env,
            order: 0,
            layers: Layers::new(),
            keyframes: HashMap::new(),
            containers: Vec::new(),
            uses_container_units: false,
            registered: Vec::new(),
        };
        flatten(&ua_stylesheet().rules, Layers::ROOT, &mut ctx, &mut entries);
        if quirks {
            flatten(
                &quirks_stylesheet().rules,
                Layers::ROOT,
                &mut ctx,
                &mut entries,
            );
        }
        ctx.origin = Origin::Author;
        ctx.scope = Scope::Document;
        for sheet in extra.iter().filter(|s| s.owner.is_none()) {
            flatten(&sheet.rules, Layers::ROOT, &mut ctx, &mut entries);
        }
        for (sheet, host) in &own {
            let sheet = match sheet {
                SheetSource::Style(sheet) => &**sheet,
                SheetSource::Extra(index) => &extra[*index],
            };
            ctx.scope = match host {
                Some(host) => Scope::Shadow(host.as_str().into()),
                None => Scope::Document,
            };
            flatten(&sheet.rules, Layers::ROOT, &mut ctx, &mut entries);
        }
        // Registered custom properties start from their initial values, on the
        // root if they inherit and on everything if they don't.
        let registered = std::mem::take(&mut ctx.registered);
        ctx.origin = Origin::UserAgent;
        ctx.scope = Scope::Everywhere;
        for (selector, inherits) in [(":root", true), ("*, ::before, ::after", false)] {
            let declarations: Vec<Declaration> = registered
                .iter()
                .filter(|p| p.inherits == inherits)
                .map(|p| p.initial.clone())
                .collect();
            if let (false, Some(selectors)) = (
                declarations.is_empty(),
                luma_css::parse_selector_list(selector),
            ) {
                let rule = Rule::Style(luma_css::StyleRule {
                    selectors,
                    declarations,
                });
                flatten(&[rule], Layers::ROOT, &mut ctx, &mut entries);
            }
        }
        let ranks = ctx.layers.ranks();
        let keyframes = Arc::new(std::mem::take(&mut ctx.keyframes));
        let (pseudo_entries, entries): (Vec<RuleEntry>, Vec<RuleEntry>) =
            entries.into_iter().partition(|e| e.pseudo.is_some());
        let index = RuleIndex::new(&entries);
        // Only `::before` and `::after` generate boxes.
        let (before_entries, after_entries): (Vec<RuleEntry>, Vec<RuleEntry>) = pseudo_entries
            .into_iter()
            .filter(|e| matches!(e.pseudo, Some(PseudoElement::Before | PseudoElement::After)))
            .partition(|e| e.pseudo == Some(PseudoElement::Before));
        // Styles depend on container sizes only through `@container` rules
        // and `cq*` units.
        let queries_containers = ctx.uses_container_units
            || entries
                .iter()
                .chain(&before_entries)
                .chain(&after_entries)
                .any(|e| !e.containers.is_empty());

        let state_compounds = entries
            .iter()
            .chain(&before_entries)
            .chain(&after_entries)
            .flat_map(|e| e.selectors.iter())
            .flat_map(|s| s.compounds.iter())
            .filter_map(|c| {
                use luma_css::{PseudoClass as P, SimpleSelector as S};
                let kind = |p: &S| match p {
                    S::PseudoClass(P::Hover) => StateKinds::HOVER,
                    S::PseudoClass(P::Active) => StateKinds::ACTIVE,
                    S::PseudoClass(P::Focus | P::FocusWithin) => StateKinds::FOCUS,
                    _ => StateKinds::default(),
                };
                let kinds = c
                    .parts
                    .iter()
                    .fold(StateKinds::default(), |k, p| k.union(kind(p)));
                (kinds != StateKinds::default()).then(|| {
                    let compound = luma_css::Compound {
                        parts: c
                            .parts
                            .iter()
                            .filter(|p| kind(p) == StateKinds::default())
                            .cloned()
                            .collect(),
                    };
                    (compound, kinds)
                })
            })
            .collect();

        let [before_index, after_index] =
            [&before_entries, &after_entries].map(|e| RuleIndex::new(e));
        CompiledRules {
            env: *env,
            quirks,
            own,
            entries,
            index,
            pseudos: [
                (PseudoElement::Before, before_entries, before_index),
                (PseudoElement::After, after_entries, after_index),
            ],
            ranks,
            keyframes,
            queries_containers,
            state_compounds,
        }
    }

    /// Whether these are the rules for `own` and `env`.
    fn are_for(&self, own: &[OwnSheet], quirks: bool, env: &MediaEnvironment) -> bool {
        let state = ElementState::default();
        MediaEnvironment { state, ..self.env } == MediaEnvironment { state, ..*env }
            && self.quirks == quirks
            && self.own == own
    }
}

/// [`style_document_with`], reusing what it can from the last pass that
/// was given `cache`.
pub fn style_document_cached(
    doc: &Document,
    extra: &[Stylesheet],
    env: &MediaEnvironment,
    timeline: &mut crate::animation::Timeline,
    containers: &ContainerSizes,
    cache: &mut StyleCache,
) -> StyleMap {
    let viewport = env.viewport;
    // Custom property results are remembered within this pass only.
    let _remember = crate::custom::RememberComputed::start();
    let _remember_has = crate::matching::RememberHas::start();
    let own = document_stylesheets(doc, extra);
    let quirks = is_quirks(doc);
    let rules = match &cache.rules {
        Some(rules) if rules.are_for(&own, quirks, env) => rules.clone(),
        _ => {
            let rules = Arc::new(CompiledRules::new(extra, own, quirks, env));
            *cache = StyleCache {
                rules: Some(rules.clone()),
                ..StyleCache::default()
            };
            rules
        }
    };
    let ratios = FONT_RATIOS.with_borrow(Arc::clone);
    if cache.ratios != ratios {
        cache.computed.clear();
        cache.uses_font_units = false;
        cache.ratios = ratios;
    }
    FONT_UNITS_USED.set(cache.uses_font_units);
    let CompiledRules {
        entries,
        index,
        pseudos: pseudo_indexes,
        ranks,
        keyframes,
        ..
    } = &*rules;
    let mut animated: Vec<AnimatedNode> = Vec::new();

    if timeline.previous.len() != doc.node_count() {
        timeline.reset();
    }
    timeline.moving = false;
    let mut bases: Vec<Option<Arc<ComputedStyle>>> = vec![None; doc.node_count()];

    let initial = Arc::new(ComputedStyle::initial());
    let mut styles: Vec<Option<Arc<ComputedStyle>>> = vec![None; doc.node_count()];
    let mut pseudos = HashMap::new();
    let mut root_font_size = DEFAULT_FONT_SIZE;
    let mut generated = GeneratedState::default();
    // `::after` boxes whose text waits until their element's subtree has
    // been through (its counters and quotes come after the children's).
    let mut pending_after: Vec<(NodeId, Arc<ComputedStyle>)> = Vec::new();
    let finish_after = |generated: &mut GeneratedState,
                        pseudos: &mut PseudoStyles,
                        (el, style): (NodeId, Arc<ComputedStyle>)| {
        if let Content::Items(items) = &style.content {
            generated.enter(doc, Some(el));
            generated.apply(
                Some(el),
                &style.counter_reset,
                &style.counter_increment,
                &style.counter_set,
            );
            let text = generated.text(items, doc, el);
            pseudos.insert((el.index(), true), (style, Some(text)));
        }
    };

    let mut shared = SharedStyles {
        old: std::mem::take(&mut cache.computed),
        new: SharedMap::default(),
        last: &cache.last,
    };
    let hosts = shadow_hosts(doc);
    let mut filter = AncestorFilter::new();
    // Pre-order: parents are always styled before their children.
    for id in doc.descendants(doc.root()) {
        while let Some(&(el, _)) = pending_after.last()
            && !doc.ancestors(id).any(|a| a == el)
        {
            let done = pending_after.pop().expect("checked above");
            finish_after(&mut generated, &mut pseudos, done);
        }
        let node = &doc[id];
        let parent_style = node
            .parent()
            .and_then(|p| styles[p.index()].clone())
            .unwrap_or_else(|| initial.clone());

        if node.is_text() {
            styles[id.index()] = Some(parent_style);
            continue;
        }
        let Some(el) = node.as_element() else {
            continue;
        };

        let is_root = node.parent() == Some(doc.root());
        let style_attr = el.attr("style").map(luma_css::parse_declaration_list);
        // `!important` in a style attribute still wins over normal author
        // rules; model it by giving it author-important precedence via a
        // separate pass below.
        let style_attr_decls: Vec<Decl> = style_attr
            .iter()
            .flatten()
            .filter(|d| !d.important)
            .flat_map(parse_decls)
            .collect();
        let style_attr_important: Vec<Decl> = style_attr
            .iter()
            .flatten()
            .filter(|d| d.important)
            .flat_map(parse_decls)
            .collect();

        let hints: Vec<Decl> = presentational_hints(doc, id, el)
            .into_iter()
            .map(Decl::Longhand)
            .collect();
        let mut matched: Vec<Matched> = Vec::new();
        for (i, decl) in hints.iter().enumerate() {
            matched.push(Matched {
                precedence: HINT_PRECEDENCE,
                is_style_attr: false,
                layer: 0,
                specificity: Specificity::default(),
                order: i as u32,
                decl,
            });
        }
        let container_query = |conds: &[Arc<luma_css::ContainerRule>]| {
            conds
                .iter()
                .all(|c| container_matches(doc, id, false, c, &styles, containers, env))
        };
        filter.enter(node.parent());
        match_indexed(
            doc,
            id,
            el,
            entries,
            index,
            &filter,
            &hosts,
            ranks,
            &env.state,
            &container_query,
            &mut matched,
        );
        filter.push(id, el);
        let units = Units {
            viewport,
            container: container_units(doc, id, &styles, containers, viewport),
        };
        for (i, decl) in style_attr_decls.iter().enumerate() {
            matched.push(Matched {
                precedence: precedence(Origin::Author, false),
                is_style_attr: true,
                layer: 0,
                specificity: Specificity::default(),
                order: i as u32,
                decl,
            });
        }
        for (i, decl) in style_attr_important.iter().enumerate() {
            matched.push(Matched {
                precedence: precedence(Origin::Author, true),
                is_style_attr: true,
                layer: 0,
                specificity: Specificity::default(),
                order: i as u32,
                decl,
            });
        }

        let computed = if is_root {
            let computed = cascade_matched(matched, &parent_style, true, root_font_size, units);
            root_font_size = computed.font_size;
            shared.settled(id, computed)
        } else {
            shared.cascade(Some(id), matched, &parent_style, root_font_size, units)
        };
        bases[id.index()] = Some(computed.clone());
        let frame = crate::animate::Frame {
            keyframes,
            parent: &parent_style,
            is_root,
            root_font_size,
            units,
        };
        let base = computed.clone();
        let computed = frame.animate(computed, timeline);
        let computed = frame.transition(id.index(), computed, bases[id.index()].as_ref(), timeline);
        styles[id.index()] = Some(computed.clone());
        if base.animation.has_animations() || timeline.transitions.contains_key(&id.index()) {
            animated.push(AnimatedNode {
                id,
                pseudo: None,
                base,
                parent: parent_style.clone(),
                is_root,
                root_font_size,
                units,
            });
        }

        // Counters change in tree order, on boxes that are rendered.
        let rendered = computed.display != Display::None;
        if rendered {
            generated.enter(doc, node.parent());
            generated.apply(
                node.parent(),
                &computed.counter_reset,
                &computed.counter_increment,
                &computed.counter_set,
            );
        }

        for (pe, pe_entries, pe_index) in pseudo_indexes {
            if pe_entries.is_empty() {
                continue;
            }
            let is_after = *pe == PseudoElement::After;
            let mut matched: Vec<Matched> = Vec::new();
            let pseudo_query = |conds: &[Arc<luma_css::ContainerRule>]| {
                conds
                    .iter()
                    .all(|c| container_matches(doc, id, true, c, &styles, containers, env))
            };
            // The filter holds `id` itself too by now: a superset of its
            // ancestors, which can only let more selectors through.
            match_indexed(
                doc,
                id,
                el,
                pe_entries,
                pe_index,
                &filter,
                &hosts,
                ranks,
                &env.state,
                &pseudo_query,
                &mut matched,
            );
            if matched.is_empty() {
                continue;
            }
            let base = shared.cascade(None, matched, &computed, root_font_size, units);
            let frame = crate::animate::Frame {
                keyframes,
                parent: &computed,
                is_root: false,
                root_font_size,
                units,
            };
            if base.animation.has_animations() {
                animated.push(AnimatedNode {
                    id,
                    pseudo: Some(*pe),
                    base: base.clone(),
                    parent: computed.clone(),
                    is_root: false,
                    root_font_size,
                    units,
                });
            }
            let style = frame.animate(base, timeline);
            let generates = rendered
                && style.display != Display::None
                && matches!(style.content, Content::Items(_));
            if is_after && generates {
                pending_after.push((id, style));
                continue;
            }
            let text = match &style.content {
                Content::Items(items) if generates => {
                    generated.enter(doc, Some(id));
                    generated.apply(
                        Some(id),
                        &style.counter_reset,
                        &style.counter_increment,
                        &style.counter_set,
                    );
                    Some(generated.text(items, doc, id))
                }
                _ => None,
            };
            pseudos.insert((id.index(), is_after), (style, text));
        }
    }

    while let Some(done) = pending_after.pop() {
        finish_after(&mut generated, &mut pseudos, done);
    }

    cache.computed = shared.new;
    cache.last.clone_from(&bases);
    cache.uses_font_units = FONT_UNITS_USED.get();
    timeline.previous = bases;
    let has_containers = rules.queries_containers
        && styles
            .iter()
            .flatten()
            .any(|s| s.container_type != crate::computed::ContainerType::Normal);
    StyleMap {
        styles,
        pseudos,
        state_compounds: rules.state_compounds.clone(),
        has_containers,
        uses_font_units: cache.uses_font_units,
        animated,
        keyframes: keyframes.clone(),
        focus: env.state.focus,
    }
}

/// Rules bucketed by an id, class, attribute, or type their subject
/// compound requires, so each element is only tested against rules that could
/// match it. Entries are `(rule entry, selector)` indices.
struct RuleIndex {
    by_id: HashMap<String, Vec<(u32, u32)>>,
    by_class: HashMap<String, Vec<(u32, u32)>>,
    by_tag: HashMap<String, Vec<(u32, u32)>>,
    /// By the name of an attribute the subject must have.
    by_attr: HashMap<String, Vec<(u32, u32)>>,
    /// Selectors only the root element can match (`:root`).
    root: Vec<(u32, u32)>,
    rest: Vec<(u32, u32)>,
    /// For each rule entry and selector: hashes of the ids, classes, and
    /// types that some ancestor of a matching element must have.
    ancestor_hashes: Vec<Vec<Vec<u64>>>,
}

/// A hash of an id (`'#'`), class (`'.'`), or type (`'t'`) name, for the
/// [`AncestorFilter`].
fn name_hash(kind: u8, name: &str) -> u64 {
    // FNV-1a.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ u64::from(kind);
    for b in name.bytes() {
        h ^= u64::from(b.to_ascii_lowercase());
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The hashes an element contributes to its descendants' filter.
fn element_hashes(el: &luma_dom::Element) -> Vec<u64> {
    let mut out = vec![name_hash(b't', &el.name)];
    if let Some(id) = el.attr("id") {
        out.push(name_hash(b'#', id));
    }
    out.extend(el.classes().map(|c| name_hash(b'.', c)));
    out
}

/// A counting Bloom filter of the ids, classes, and types of the current
/// element's ancestors, as browsers keep while styling: a selector that
/// needs an ancestor with a name none of them has is rejected without
/// walking up the tree. It can say "maybe" wrongly, never "no".
struct AncestorFilter {
    counts: Vec<u16>,
    /// The elements whose names are in the filter, outermost first.
    stack: Vec<(NodeId, Vec<u64>)>,
}

impl AncestorFilter {
    const BITS: u64 = 12;

    fn new() -> Self {
        AncestorFilter {
            counts: vec![0; 1 << Self::BITS],
            stack: Vec::new(),
        }
    }

    fn slots(h: u64) -> [usize; 2] {
        let mask = (1u64 << Self::BITS) - 1;
        [(h & mask) as usize, ((h >> 32) & mask) as usize]
    }

    /// Make the filter hold exactly the element ancestors of a node whose
    /// parent is `parent`.
    fn enter(&mut self, parent: Option<NodeId>) {
        while let Some((top, _)) = self.stack.last() {
            if Some(*top) == parent {
                break;
            }
            let (_, hashes) = self.stack.pop().expect("checked above");
            for h in hashes {
                for s in Self::slots(h) {
                    self.counts[s] = self.counts[s].saturating_sub(1);
                }
            }
        }
    }

    /// Add element `id` (whose children come next).
    fn push(&mut self, id: NodeId, el: &luma_dom::Element) {
        let hashes = element_hashes(el);
        for &h in &hashes {
            for s in Self::slots(h) {
                self.counts[s] = self.counts[s].saturating_add(1);
            }
        }
        self.stack.push((id, hashes));
    }

    fn may_have_all(&self, hashes: &[u64]) -> bool {
        hashes
            .iter()
            .all(|&h| Self::slots(h).iter().all(|&s| self.counts[s] > 0))
    }
}

/// The ancestor names `sel` requires: those of compounds it reaches from
/// the subject through a descendant or child combinator.
fn required_ancestor_hashes(sel: &luma_css::Selector) -> Vec<u64> {
    let mut out = Vec::new();
    add_required_hashes(sel, false, &mut out);
    out
}

/// Add the names `sel` requires of ancestors to `out`, and those it
/// requires of its subject if that is an ancestor itself.
fn add_required_hashes(sel: &luma_css::Selector, subject_is_ancestor: bool, out: &mut Vec<u64>) {
    use luma_css::{Combinator, PseudoClass as P, SimpleSelector as S};
    for (i, compound) in sel.compounds.iter().enumerate() {
        let is_ancestor = match i.checked_sub(1).map(|c| sel.combinators[c]) {
            None => subject_is_ancestor,
            Some(comb) => matches!(comb, Combinator::Descendant | Combinator::Child),
        };
        for part in &compound.parts {
            match part {
                S::Id(id) if is_ancestor => out.push(name_hash(b'#', id)),
                S::Class(c) if is_ancestor => out.push(name_hash(b'.', c)),
                S::Type(t) if is_ancestor => out.push(name_hash(b't', t)),
                S::PseudoClass(P::Is(list) | P::Where(list)) if list.len() == 1 => {
                    add_required_hashes(&list[0], is_ancestor, out);
                }
                _ => {}
            }
        }
    }
}

/// Where a selector goes in a [`RuleIndex`]: something its subject must
/// have.
enum Bucket<'s> {
    Id(&'s str),
    Class(&'s str),
    Attr(String),
    Tag(String),
    Root,
}

/// The buckets for a subject compound: one requirement of the compound,
/// or, for `:is()`/`:where()`, one per alternative when every alternative
/// has one. `None` if the compound could match any element.
fn buckets_of(parts: &[luma_css::SimpleSelector]) -> Option<Vec<Bucket<'_>>> {
    use luma_css::{PseudoClass as P, SimpleSelector as S};
    let find =
        |f: &dyn Fn(&luma_css::SimpleSelector) -> Option<Bucket<'_>>| parts.iter().find_map(f);
    if let Some(b) = find(&|p| match p {
        S::Id(id) => Some(Bucket::Id(id)),
        _ => None,
    })
    .or_else(|| {
        find(&|p| match p {
            S::Class(c) => Some(Bucket::Class(c)),
            _ => None,
        })
    })
    .or_else(|| {
        find(&|p| match p {
            S::Attribute(a) => Some(Bucket::Attr(a.name.to_ascii_lowercase())),
            _ => None,
        })
    })
    .or_else(|| {
        find(&|p| match p {
            S::Type(t) => Some(Bucket::Tag(t.to_ascii_lowercase())),
            _ => None,
        })
    })
    .or_else(|| {
        find(&|p| match p {
            S::PseudoClass(P::Root) => Some(Bucket::Root),
            _ => None,
        })
    }) {
        return Some(vec![b]);
    }
    parts.iter().find_map(|p| match p {
        S::PseudoClass(P::Is(list) | P::Where(list)) if !list.is_empty() => {
            let mut all = Vec::new();
            for sel in list {
                // Pseudo-elements inside never match an element.
                let first = sel.compounds.first()?;
                all.extend(buckets_of(&first.parts)?);
            }
            Some(all)
        }
        _ => None,
    })
}

impl RuleIndex {
    fn new(entries: &[RuleEntry]) -> Self {
        let mut index = RuleIndex {
            by_id: HashMap::new(),
            by_class: HashMap::new(),
            by_tag: HashMap::new(),
            by_attr: HashMap::new(),
            root: Vec::new(),
            rest: Vec::new(),
            ancestor_hashes: entries
                .iter()
                .map(|entry| {
                    entry
                        .selectors
                        .iter()
                        .map(required_ancestor_hashes)
                        .collect()
                })
                .collect(),
        };
        for (e, entry) in entries.iter().enumerate() {
            for (s, sel) in entry.selectors.iter().enumerate() {
                let key = (e as u32, s as u32);
                let parts = sel.compounds.first().map_or(&[][..], |c| &c.parts[..]);
                let Some(buckets) = buckets_of(parts) else {
                    index.rest.push(key);
                    continue;
                };
                for b in buckets {
                    match b {
                        Bucket::Id(id) => index.by_id.entry(id.to_owned()).or_default().push(key),
                        Bucket::Class(c) => {
                            index.by_class.entry(c.to_owned()).or_default().push(key)
                        }
                        Bucket::Attr(a) => index.by_attr.entry(a).or_default().push(key),
                        Bucket::Tag(t) => index.by_tag.entry(t).or_default().push(key),
                        Bucket::Root => index.root.push(key),
                    }
                }
            }
        }
        index
    }

    /// The selectors that could match element `el` (the root element if
    /// `is_root`), in rule order.
    fn candidates(&self, el: &luma_dom::Element, is_root: bool) -> Vec<(u32, u32)> {
        let mut out: Vec<(u32, u32)> = self.rest.clone();
        if is_root {
            out.extend_from_slice(&self.root);
        }
        if let Some(id) = el.attr("id")
            && let Some(v) = self.by_id.get(id)
        {
            out.extend_from_slice(v);
        }
        if let Some(classes) = el.attr("class") {
            for class in classes.split_ascii_whitespace() {
                if let Some(v) = self.by_class.get(class) {
                    out.extend_from_slice(v);
                }
            }
        }
        if !self.by_attr.is_empty() {
            for a in &el.attrs {
                let v = if a.name.bytes().any(|b| b.is_ascii_uppercase()) {
                    self.by_attr.get(&a.name.to_ascii_lowercase())
                } else {
                    self.by_attr.get(a.name.as_str())
                };
                if let Some(v) = v {
                    out.extend_from_slice(v);
                }
            }
        }
        if let Some(v) = self.by_tag.get(&el.name.to_ascii_lowercase()) {
            out.extend_from_slice(v);
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// [`match_rules`] for the selectors `index` offers for element `id`.
#[allow(clippy::too_many_arguments)]
fn match_indexed<'e>(
    doc: &Document,
    id: NodeId,
    el: &luma_dom::Element,
    entries: &'e [RuleEntry],
    index: &RuleIndex,
    filter: &AncestorFilter,
    hosts: &HashMap<NodeId, Arc<str>>,
    ranks: &[u32],
    state: &ElementState,
    query: &dyn Fn(&[Arc<luma_css::ContainerRule>]) -> bool,
    matched: &mut Vec<Matched<'e>>,
) {
    // As `:root` matches: no parent element.
    let is_root = doc.get(id).parent().is_none_or(|p| !doc[p].is_element());
    let mut hits = Vec::new();
    for (e, s) in index.candidates(el, is_root) {
        if !filter.may_have_all(&index.ancestor_hashes[e as usize][s as usize]) {
            continue;
        }
        let entry = &entries[e as usize];
        if !entry.containers.is_empty() && !query(&entry.containers) {
            continue;
        }
        let sel = &entry.selectors[s as usize];
        if entry.scope.includes(doc, id, sel, hosts) && matches_selector_in(doc, id, sel, state) {
            // Outer styles beat a shadow tree's own for its host and parts,
            // whatever their layers; `!important` reverses it.
            let part = sel.combinators.first() == Some(&luma_css::Combinator::Part);
            let outer = part || entry.scope == Scope::Document;
            let rank = ranks[entry.layer] + if outer { ranks.len() as u32 } else { 0 };
            hits.push((entry, sel.specificity, rank));
        }
    }
    // Rules are few and declarations many: with the rules in order, the
    // cascade's sort finds its input all but sorted.
    hits.sort_by_key(|&(entry, specificity, rank)| {
        (
            precedence(entry.origin, false),
            rank,
            specificity,
            entry.order,
        )
    });
    for (entry, specificity, rank) in hits {
        for (decl, important) in entry.decls.iter() {
            matched.push(Matched {
                precedence: precedence(entry.origin, *important),
                is_style_attr: false,
                layer: if *important { u32::MAX - rank } else { rank },
                specificity,
                order: entry.order,
                decl,
            });
        }
    }
}

/// The nearest query container of `id` (or `id` itself, if
/// `include_self`) that `name` (if any) names, with its style.
fn query_container<'s>(
    doc: &Document,
    id: NodeId,
    include_self: bool,
    name: Option<&str>,
    styles: &'s [Option<Arc<ComputedStyle>>],
) -> Option<(NodeId, &'s ComputedStyle)> {
    let own = include_self.then_some(id);
    own.into_iter().chain(doc.ancestors(id)).find_map(|a| {
        let s = styles.get(a.index())?.as_deref()?;
        let named = name.is_none_or(|n| s.container_name.iter().any(|c| c == n));
        (s.container_type != crate::computed::ContainerType::Normal && named).then_some((a, s))
    })
}

/// Whether `@container` condition `c` holds for `id`: against its
/// nearest matching container's size from the last layout. Unknown sizes
/// and queries on an axis the container doesn't measure are false.
fn container_matches(
    doc: &Document,
    id: NodeId,
    include_self: bool,
    c: &luma_css::ContainerRule,
    styles: &[Option<Arc<ComputedStyle>>],
    containers: &ContainerSizes,
    env: &MediaEnvironment,
) -> bool {
    let Some(queries) = &c.condition else {
        return false;
    };
    let Some((node, style)) = query_container(doc, id, include_self, c.name.as_deref(), styles)
    else {
        return false;
    };
    let Some((w, h)) = containers.get(node) else {
        return false;
    };
    let h = if style.container_type == crate::computed::ContainerType::Size {
        h
    } else {
        f32::NAN
    };
    let env = MediaEnvironment {
        viewport: Viewport {
            width: w,
            height: h,
        },
        ..*env
    };
    queries.iter().any(|q| media_matches_in(q, &env))
}

/// The size `cq*` units of `id` refer to: its nearest container's, with
/// the viewport's on axes no container measures.
fn container_units(
    doc: &Document,
    id: NodeId,
    styles: &[Option<Arc<ComputedStyle>>],
    containers: &ContainerSizes,
    viewport: Viewport,
) -> Viewport {
    let Some((node, style)) = query_container(doc, id, false, None, styles) else {
        return viewport;
    };
    match containers.get(node) {
        Some((w, h)) => Viewport {
            width: w,
            height: if style.container_type == crate::computed::ContainerType::Size {
                h
            } else {
                viewport.height
            },
        },
        None => viewport,
    }
}

/// Computed styles by what they were computed from: the parent's style
/// and the matched declarations, by address, and the lengths units stand
/// for. Holding the parent keeps its address from being reused; the
/// declarations live as long as the [`CompiledRules`].
type SharedMap = crate::custom::HashMap<SharedKey, (Arc<ComputedStyle>, Arc<ComputedStyle>)>;

#[derive(PartialEq, Eq, Hash)]
struct SharedKey {
    parent: usize,
    decls: Vec<usize>,
    units: [u32; 3],
}

/// The computed styles elements of this pass can share: elements alike in
/// all of [`SharedKey`] (items of a list, say) do.
struct SharedStyles<'a> {
    /// Those of the last pass, moved to `new` when used.
    old: SharedMap,
    new: SharedMap,
    last: &'a [Option<Arc<ComputedStyle>>],
}

impl SharedStyles<'_> {
    /// [`cascade_matched`] for anything but the root element. `id` is the
    /// element, unless this is for a pseudo-element.
    fn cascade(
        &mut self,
        id: Option<NodeId>,
        mut matched: Vec<Matched>,
        parent: &Arc<ComputedStyle>,
        root_font_size: f32,
        units: Units,
    ) -> Arc<ComputedStyle> {
        // Declarations from the element's own attributes are temporary, so
        // their addresses mean nothing later.
        let own = |m: &Matched| m.is_style_attr || m.precedence == HINT_PRECEDENCE;
        if matched.iter().any(own) {
            let style = cascade_matched(matched, parent, false, root_font_size, units);
            return match id {
                Some(id) => self.settled(id, style),
                None => Arc::new(style),
            };
        }
        matched.sort_by_key(Matched::order);
        let key = SharedKey {
            parent: Arc::as_ptr(parent) as usize,
            decls: matched
                .iter()
                .map(|m| std::ptr::from_ref(m.decl) as usize)
                .collect(),
            units: [
                root_font_size,
                units.container.width,
                units.container.height,
            ]
            .map(f32::to_bits),
        };
        if let Some((style, _)) = self.new.get(&key) {
            return style.clone();
        }
        let entry = self.old.remove(&key).unwrap_or_else(|| {
            let style = cascade_matched(matched, parent, false, root_font_size, units);
            (Arc::new(style), parent.clone())
        });
        let style = entry.0.clone();
        self.new.insert(key, entry);
        style
    }

    /// `style`, as the last pass's `Arc` if `id` had the same then, so
    /// that what inherits from it is found again.
    fn settled(&self, id: NodeId, style: ComputedStyle) -> Arc<ComputedStyle> {
        match self.last.get(id.index()) {
            Some(Some(last)) if **last == style => last.clone(),
            _ => Arc::new(style),
        }
    }
}

/// Order matched declarations, take the winner per property, resolve
/// custom properties and `var()`, and compute.
fn cascade_matched(
    mut matched: Vec<Matched>,
    parent_style: &ComputedStyle,
    is_root: bool,
    root_font_size: f32,
    units: Units,
) -> ComputedStyle {
    matched.sort_by_key(Matched::order);

    let mut specified: [Option<&Value>; Longhand::COUNT] = [None; Longhand::COUNT];
    let mut custom_declared: crate::custom::HashMap<Arc<str>, &CustomValue> = Default::default();
    for m in &matched {
        match m.decl {
            Decl::Longhand(d) => specified[d.longhand.index()] = Some(&d.value),
            Decl::Custom(c) => {
                custom_declared.insert(c.name.clone(), &c.value);
            }
        }
    }

    let custom = compute_custom(&custom_declared, &parent_style.custom);
    let substituted = substitute_vars(&specified, &custom);
    for (lh, value) in &substituted {
        specified[lh.index()] = Some(value);
    }

    let mut computed = compute(&specified, parent_style, is_root, root_font_size, units);
    computed.custom = custom;
    computed
}

// ----- var() substitution -----------------------------------------------------

/// Substitute `var()` in every unparsed specified value and parse the
/// result. A value that is invalid after substitution is invalid at
/// computed-value time and becomes `unset`; it does not fall back to an
/// earlier declaration.
pub(crate) fn substitute_vars(
    specified: &[Option<&Value>; Longhand::COUNT],
    custom: &CustomProperties,
) -> Vec<(Longhand, Value)> {
    let mut out = Vec::new();
    // Each pending shorthand is expanded once, however many longhands it
    // covers.
    let mut expanded: Vec<(*const PendingShorthand, Vec<PropertyDeclaration>)> = Vec::new();
    let mut lookup = |name: &str, _depth: usize| custom.get(name).cloned();
    for (i, v) in specified.iter().enumerate() {
        let lh = LONGHANDS[i];
        let value = match v {
            Some(Value::Unparsed(tokens)) => substitute(tokens, &mut lookup, 0)
                .map(strip_whitespace)
                .and_then(|v| parse_substituted_longhand(lh, &v)),
            Some(Value::PendingShorthand(p)) => {
                let key = Arc::as_ptr(p);
                let decls = match expanded.iter().position(|(k, _)| *k == key) {
                    Some(i) => &expanded[i].1,
                    None => {
                        let decls = substitute(&p.value, &mut lookup, 0)
                            .map(strip_whitespace)
                            .map(|v| parse_declaration_value(&p.name, &v))
                            .unwrap_or_default();
                        expanded.push((key, decls));
                        &expanded[expanded.len() - 1].1
                    }
                };
                decls
                    .iter()
                    .find(|d| d.longhand == lh)
                    .map(|d| d.value.clone())
            }
            _ => continue,
        };
        out.push((lh, value.unwrap_or(Value::Unset)));
    }
    out
}

fn strip_whitespace(mut v: Vec<ComponentValue>) -> Vec<ComponentValue> {
    v.retain(|cv| !cv.is_whitespace());
    v
}

// ----- computation -------------------------------------------------------------

#[derive(Clone, Copy)]
struct LengthCtx {
    font_size: f32,
    /// x-height and `0` advance over the font size, for `ex` and `ch`.
    ex_ratio: f32,
    ch_ratio: f32,
    root_font_size: f32,
    viewport: Viewport,
    /// The query container's size, for `cq*` units.
    container: Viewport,
}

/// What viewport and container units are relative to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Units {
    pub(crate) viewport: Viewport,
    /// The nearest query container's content box (the viewport when
    /// there is none, or on an axis it doesn't measure).
    pub(crate) container: Viewport,
}

impl LengthCtx {
    fn shadow(
        &self,
        s: &Shadow<Length, ColorValue>,
        current: luma_css::Color,
    ) -> Shadow<f32, luma_css::Color> {
        Shadow {
            inset: s.inset,
            x: self.resolve(s.x),
            y: self.resolve(s.y),
            blur: self.resolve(s.blur).max(0.0),
            spread: self.resolve(s.spread),
            color: match s.color {
                ColorValue::Color(c) => c,
                ColorValue::CurrentColor => current,
            },
        }
    }

    /// Resolve a length to pixels, kept finite and within
    /// `MAX_COMPUTED_LENGTH`.
    fn resolve(&self, len: Length) -> f32 {
        clamp_length(self.resolve_unclamped(len))
    }

    fn resolve_unclamped(&self, len: Length) -> f32 {
        if let Some(px) = len.absolute_px() {
            return px;
        }
        let v = len.value;
        match len.unit {
            LengthUnit::Em => v * self.font_size,
            LengthUnit::Rem => v * self.root_font_size,
            LengthUnit::Ex => {
                FONT_UNITS_USED.with(|u| u.set(true));
                v * self.font_size * self.ex_ratio
            }
            LengthUnit::Ch => {
                FONT_UNITS_USED.with(|u| u.set(true));
                v * self.font_size * self.ch_ratio
            }
            LengthUnit::Vw => v * self.viewport.width / 100.0,
            LengthUnit::Vh => v * self.viewport.height / 100.0,
            LengthUnit::Vmin => v * self.viewport.width.min(self.viewport.height) / 100.0,
            LengthUnit::Vmax => v * self.viewport.width.max(self.viewport.height) / 100.0,
            LengthUnit::Cqw | LengthUnit::Cqi => v * self.container.width / 100.0,
            LengthUnit::Cqh | LengthUnit::Cqb => v * self.container.height / 100.0,
            LengthUnit::Cqmin => v * self.container.width.min(self.container.height) / 100.0,
            LengthUnit::Cqmax => v * self.container.width.max(self.container.height) / 100.0,
            // Absolute units were handled above.
            _ => v,
        }
    }

    fn resolve_lp(&self, lp: &LengthPercentage) -> LengthPct {
        match lp {
            LengthPercentage::Length(l) => LengthPct::Px(self.resolve(*l)),
            LengthPercentage::Percentage(p) => LengthPct::Percent(*p),
            // `compute` checks `representable` first; this is a fallback.
            LengthPercentage::Calc(e) => self.resolve_calc(e).unwrap_or(LengthPct::ZERO),
        }
    }

    /// Resolve a length-percentage whose percentages are of a known
    /// `basis` (font sizes, line heights) or that has none (border widths).
    fn resolve_px(&self, lp: &LengthPercentage, basis: f32) -> f32 {
        match lp {
            LengthPercentage::Length(l) => self.resolve(*l),
            LengthPercentage::Percentage(p) => basis * p / 100.0,
            LengthPercentage::Calc(e) => clamp_length(e.eval(&mut |l| self.resolve(l), basis)),
        }
    }

    fn resolve_radius(&self, r: &crate::visual::Radius<LengthPercentage>) -> Radius<LengthPct> {
        let nn = |l: LengthPct| match l {
            LengthPct::Px(px) => LengthPct::Px(px.max(0.0)),
            other => other,
        };
        Radius {
            h: nn(self.resolve_lp(&r.h)),
            v: nn(self.resolve_lp(&r.v)),
        }
    }

    fn resolve_clip_path(&self, c: &SpecClipPath) -> ClipPath {
        let lp = |l: &LengthPercentage| self.resolve_lp(l);
        let radius = |r: &SpecRadius| match r {
            SpecRadius::Length(l) => ShapeRadius::Length(lp(l)),
            SpecRadius::ClosestSide => ShapeRadius::ClosestSide,
            SpecRadius::FarthestSide => ShapeRadius::FarthestSide,
        };
        match c {
            SpecClipPath::None => ClipPath::None,
            SpecClipPath::Inset([t, r, b, l]) => ClipPath::Inset(Edges {
                top: lp(t),
                right: lp(r),
                bottom: lp(b),
                left: lp(l),
            }),
            SpecClipPath::InsetRound([t, r, b, l], radii) => ClipPath::InsetRound(
                Edges {
                    top: lp(t),
                    right: lp(r),
                    bottom: lp(b),
                    left: lp(l),
                },
                radii.clone().map(|x| lp(&x)),
            ),
            SpecClipPath::Circle { radius: r, center } => ClipPath::Circle {
                radius: radius(r),
                center: (lp(&center.0), lp(&center.1)),
            },
            SpecClipPath::Ellipse { radii, center } => ClipPath::Ellipse {
                radii: (radius(&radii.0), radius(&radii.1)),
                center: (lp(&center.0), lp(&center.1)),
            },
            SpecClipPath::Polygon(points) => {
                ClipPath::Polygon(points.iter().map(|(x, y)| (lp(x), lp(y))).collect())
            }
        }
    }

    fn resolve_size(&self, s: &SpecSize) -> Size {
        match s {
            SpecSize::Auto | SpecSize::Content(_) => Size::Auto,
            SpecSize::Length(lp) => Size::Length(self.resolve_lp(lp)),
        }
    }

    fn resolve_max(&self, s: &SpecMaxSize) -> MaxSize {
        match s {
            SpecMaxSize::None => MaxSize::None,
            SpecMaxSize::Length(lp) => MaxSize::Length(self.resolve_lp(lp)),
        }
    }

    /// Whether a length-percentage value can be computed. Math functions
    /// that `resolve_calc` cannot represent are invalid at computed-value
    /// time.
    fn representable(&self, v: &Value) -> bool {
        match v {
            Value::Size(SpecSize::Length(LengthPercentage::Calc(e)))
            | Value::MaxSize(SpecMaxSize::Length(LengthPercentage::Calc(e)))
            | Value::LengthPct(LengthPercentage::Calc(e))
            | Value::FlexBasis(SpecFlexBasis::Length(LengthPercentage::Calc(e))) => {
                self.resolve_calc(e).is_some()
            }
            _ => true,
        }
    }

    /// Resolve a math function to a computed length-percentage: every unit
    /// but `%` becomes pixels, giving `a px + b %`, `min()`/`max()` of two
    /// such forms, or `max(lo, min(a, b))` (what a percentage `clamp()`
    /// is). `None` for forms that need more (a three-way percentage
    /// `min()`, or a percentage `min()` multiplied by another).
    fn resolve_calc(&self, e: &MathExpr) -> Option<LengthPct> {
        Some(match self.calc_term(e, 0)? {
            Term::Number(_) => return None,
            Term::Linear(l) => LengthPct::from_linear(clamp_linear(l)),
            Term::Min(a, b) => LengthPct::Min(clamp_linear(a), clamp_linear(b)),
            Term::Max(a, b) => LengthPct::Max(clamp_linear(a), clamp_linear(b)),
            Term::Clamp(lo, a, b) => {
                LengthPct::Clamp(clamp_linear(lo), clamp_linear(a), clamp_linear(b))
            }
        })
    }

    fn calc_term(&self, e: &MathExpr, depth: usize) -> Option<Term> {
        if depth > luma_css::MAX_MATH_DEPTH * 2 {
            return None;
        }
        let sub = |e: &MathExpr| self.calc_term(e, depth + 1);
        Some(match e {
            MathExpr::Number(n) => Term::Number(*n),
            MathExpr::Length(l) => Term::Linear(Linear {
                px: self.resolve(*l),
                percent: 0.0,
            }),
            MathExpr::Percentage(p) => Term::Linear(Linear {
                px: 0.0,
                percent: *p,
            }),
            MathExpr::Negate(e) => sub(e)?.scale(-1.0)?,
            MathExpr::Invert(e) => match sub(e)? {
                Term::Number(n) => Term::Number(1.0 / n),
                _ => return None,
            },
            MathExpr::Sum(terms) => {
                let mut acc = sub(terms.first()?)?;
                for t in &terms[1..] {
                    acc = acc.add(sub(t)?)?;
                }
                acc
            }
            MathExpr::Product(factors) => {
                let mut k = 1.0;
                let mut other = None;
                for f in factors {
                    match sub(f)? {
                        Term::Number(n) => k *= n,
                        t if other.is_none() => other = Some(t),
                        _ => return None,
                    }
                }
                match other {
                    Some(t) => t.scale(k)?,
                    None => Term::Number(k),
                }
            }
            MathExpr::Min(args) => min_max(args.iter().map(sub).collect::<Option<_>>()?, true)?,
            MathExpr::Max(args) => min_max(args.iter().map(sub).collect::<Option<_>>()?, false)?,
            MathExpr::Clamp(args) => {
                let [lo, v, hi] = &**args;
                let inner = min_max(vec![sub(v)?, sub(hi)?], true)?;
                min_max(vec![sub(lo)?, inner], false)?
            }
        })
    }
}

/// An intermediate math result.
#[derive(Clone, Copy)]
enum Term {
    Number(f32),
    Linear(Linear),
    Min(Linear, Linear),
    Max(Linear, Linear),
    /// `max(lo, min(a, b))`.
    Clamp(Linear, Linear, Linear),
}

impl Term {
    fn scale(self, k: f32) -> Option<Term> {
        let s = |l: Linear| Linear {
            px: l.px * k,
            percent: l.percent * k,
        };
        Some(match self {
            Term::Number(n) => Term::Number(n * k),
            Term::Linear(l) => Term::Linear(s(l)),
            // Scaling by a negative number swaps min and max.
            Term::Min(a, b) if k >= 0.0 => Term::Min(s(a), s(b)),
            Term::Min(a, b) => Term::Max(s(a), s(b)),
            Term::Max(a, b) if k >= 0.0 => Term::Max(s(a), s(b)),
            Term::Max(a, b) => Term::Min(s(a), s(b)),
            Term::Clamp(lo, a, b) if k >= 0.0 => Term::Clamp(s(lo), s(a), s(b)),
            // `min(-lo, max(-a, -b))` has no form here.
            Term::Clamp(..) => return None,
        })
    }

    fn add(self, other: Term) -> Option<Term> {
        let plus = |a: Linear, b: Linear| Linear {
            px: a.px + b.px,
            percent: a.percent + b.percent,
        };
        Some(match (self, other) {
            (Term::Number(a), Term::Number(b)) => Term::Number(a + b),
            (Term::Linear(a), Term::Linear(b)) => Term::Linear(plus(a, b)),
            // Addition distributes over min and max.
            (Term::Min(a, b), Term::Linear(c)) | (Term::Linear(c), Term::Min(a, b)) => {
                Term::Min(plus(a, c), plus(b, c))
            }
            (Term::Max(a, b), Term::Linear(c)) | (Term::Linear(c), Term::Max(a, b)) => {
                Term::Max(plus(a, c), plus(b, c))
            }
            (Term::Clamp(lo, a, b), Term::Linear(c)) | (Term::Linear(c), Term::Clamp(lo, a, b)) => {
                Term::Clamp(plus(lo, c), plus(a, c), plus(b, c))
            }
            _ => return None,
        })
    }
}

/// `min()` (`is_min`) or `max()` of terms. Arguments without a
/// percentage collapse into one, as do pure percentages (containing
/// blocks are never negative); at most two linear forms may remain.
fn min_max(args: Vec<Term>, is_min: bool) -> Option<Term> {
    // `max(lo, min(a, b))`: a clamp, when the other arguments come to one
    // form.
    if !is_min {
        let inner: Vec<(Linear, Linear)> = args
            .iter()
            .filter_map(|t| match *t {
                Term::Min(a, b) => Some((a, b)),
                _ => None,
            })
            .collect();
        if let [(a, b)] = inner[..] {
            let rest: Vec<Term> = args
                .into_iter()
                .filter(|t| !matches!(t, Term::Min(..)))
                .collect();
            return match min_max(rest, false)? {
                Term::Linear(lo) => Some(Term::Clamp(lo, a, b)),
                _ => None,
            };
        }
    }
    let pick = |a: f32, b: f32| if is_min { a.min(b) } else { a.max(b) };
    let mut number: Option<f32> = None;
    let mut px: Option<f32> = None;
    let mut pct: Option<f32> = None;
    let mut mixed: Vec<Linear> = Vec::new();
    for t in args {
        match t {
            Term::Number(n) => number = Some(number.map_or(n, |m| pick(m, n))),
            Term::Linear(l) if l.percent == 0.0 => px = Some(px.map_or(l.px, |m| pick(m, l.px))),
            Term::Linear(l) if l.px == 0.0 => {
                pct = Some(pct.map_or(l.percent, |m| pick(m, l.percent)));
            }
            Term::Linear(l) => mixed.push(l),
            Term::Min(a, b) if is_min => mixed.extend([a, b]),
            Term::Max(a, b) if !is_min => mixed.extend([a, b]),
            _ => return None,
        }
    }
    if let Some(n) = number {
        return (px.is_none() && pct.is_none() && mixed.is_empty()).then_some(Term::Number(n));
    }
    if let Some(px) = px {
        mixed.push(Linear { px, percent: 0.0 });
    }
    if let Some(percent) = pct {
        mixed.push(Linear { px: 0.0, percent });
    }
    match mixed[..] {
        [l] => Some(Term::Linear(l)),
        [a, b] if is_min => Some(Term::Min(a, b)),
        [a, b] => Some(Term::Max(a, b)),
        _ => None,
    }
}

/// Lengths are kept finite and within what layout can handle: division by
/// zero gives the limit, NaN gives zero.
const MAX_COMPUTED_LENGTH: f32 = 1.0e7;

fn clamp_length(v: f32) -> f32 {
    luma_css::finite(v).clamp(-MAX_COMPUTED_LENGTH, MAX_COMPUTED_LENGTH)
}

fn clamp_linear(l: Linear) -> Linear {
    Linear {
        px: clamp_length(l.px),
        percent: clamp_length(l.percent),
    }
}

fn compute(
    specified: &[Option<&Value>; Longhand::COUNT],
    parent: &ComputedStyle,
    is_root: bool,
    root_font_size: f32,
    units: Units,
) -> ComputedStyle {
    compute_from(
        ComputedStyle::inherit_from(parent),
        specified,
        parent,
        is_root,
        root_font_size,
        units,
    )
}

/// Compute `specified` on top of `start`: the inherited values for a
/// normal cascade, or an element's style for a keyframe.
pub(crate) fn compute_from(
    start: ComputedStyle,
    specified: &[Option<&Value>; Longhand::COUNT],
    parent: &ComputedStyle,
    is_root: bool,
    root_font_size: f32,
    units: Units,
) -> ComputedStyle {
    let initial = ComputedStyle::initial();
    let mut cs = start;

    // Resolve the "source" for css-wide keywords: inherit copies from the
    // parent (or initial for the root), unset depends on the property.
    let source_for = |value: &Value, lh: Longhand| -> Option<&ComputedStyle> {
        match value {
            Value::Inherit => Some(if is_root { &initial } else { parent }),
            Value::Initial => Some(&initial),
            Value::Unset => Some(if lh.is_inherited() && !is_root {
                parent
            } else {
                &initial
            }),
            _ => None,
        }
    };

    // Font size first: every em below depends on it. Its own em/% are
    // relative to the parent's font size.
    // `ex` and `ch` use the element's font (its parent's, for its own
    // font size).
    let ratios_for = |family: &[String]| {
        FONT_RATIOS
            .with(|r| r.borrow().get(&font_ratio_key(family)).copied())
            .unwrap_or((0.5, 0.5))
    };
    let (parent_ex, parent_ch) = ratios_for(&parent.font_family);
    let parent_ctx = LengthCtx {
        font_size: parent.font_size,
        ex_ratio: parent_ex,
        ch_ratio: parent_ch,
        root_font_size: if is_root {
            DEFAULT_FONT_SIZE
        } else {
            root_font_size
        },
        viewport: units.viewport,
        container: units.container,
    };
    if let Some(v) = specified[Longhand::FontSize.index()] {
        cs.font_size = match v {
            Value::FontSize(spec) => match spec {
                FontSizeSpec::Length(lp) => parent_ctx.resolve_px(lp, parent.font_size).max(0.0),
                FontSizeSpec::Absolute(px) => *px,
                FontSizeSpec::Smaller => parent.font_size / 1.2,
                FontSizeSpec::Larger => parent.font_size * 1.2,
            },
            other => source_for(other, Longhand::FontSize).map_or(cs.font_size, |s| s.font_size),
        };
    }

    // Browsers' default size for `font-family: monospace` alone is 13px,
    // not 16px: text switching into (or out of) exactly that family
    // without setting a size is scaled to match.
    if specified[Longhand::FontSize.index()].is_none()
        && let Some(Value::FontFamily(family)) = specified[Longhand::FontFamily.index()]
    {
        let only_mono = |f: &[String]| matches!(f, [one] if one.eq_ignore_ascii_case("monospace"));
        match (only_mono(&parent.font_family), only_mono(family)) {
            (false, true) => cs.font_size = parent.font_size * 13.0 / 16.0,
            (true, false) => cs.font_size = parent.font_size * 16.0 / 13.0,
            _ => {}
        }
    }

    let (ex_ratio, ch_ratio) = match specified[Longhand::FontFamily.index()] {
        Some(Value::FontFamily(family)) => ratios_for(family),
        _ => (parent_ex, parent_ch),
    };
    let ctx = LengthCtx {
        font_size: cs.font_size,
        ex_ratio,
        ch_ratio,
        ..parent_ctx
    };

    // Color next: `currentcolor` elsewhere refers to it.
    if let Some(v) = specified[Longhand::Color.index()] {
        cs.color = match v {
            // `currentcolor` on `color` itself means inherit.
            Value::Color(ColorValue::CurrentColor) => parent.color,
            Value::Color(ColorValue::Color(c)) => *c,
            other => source_for(other, Longhand::Color).map_or(cs.color, |s| s.color),
        };
    }

    for (i, v) in specified.iter().enumerate() {
        let Some(v) = v else {
            continue;
        };
        let lh = LONGHANDS[i];
        if matches!(lh, Longhand::FontSize | Longhand::Color) {
            continue;
        }
        if let Some(src) = source_for(v, lh) {
            copy_longhand(&mut cs, src, lh);
            continue;
        }
        if !ctx.representable(v) {
            // Invalid at computed-value time: `unset`, and none of these
            // properties inherit.
            copy_longhand(&mut cs, &initial, lh);
            continue;
        }
        apply(&mut cs, lh, v, parent, &ctx);
    }

    // CSS Overflow 3 §3.1: `visible`/`clip` beside a scrollable value
    // compute to `auto`/`hidden`.
    let fix = |o: Overflow| match o {
        Overflow::Visible => Overflow::Auto,
        Overflow::Clip => Overflow::Hidden,
        o => o,
    };
    if cs.overflow_x.is_scroll_container() != cs.overflow_y.is_scroll_container() {
        if cs.overflow_x.is_scroll_container() {
            cs.overflow_y = fix(cs.overflow_y);
        } else {
            cs.overflow_x = fix(cs.overflow_x);
        }
    }

    // CSS Display 3 §2.8: `display: contents` on the root is `block`.
    if is_root && cs.display == Display::Contents {
        cs.display = Display::Block;
    }

    // CSS 2.1 §9.7: absolutely positioned boxes don't float.
    if cs.position.is_out_of_flow() {
        cs.float = crate::computed::Float::None;
    }

    if matches!(cs.outline_style, BorderStyle::None) {
        cs.outline_width = 0.0;
    }

    // Border widths compute to zero when the side has no visible style.
    for (style, width) in [
        (cs.border_style.top, &mut cs.border_width.top),
        (cs.border_style.right, &mut cs.border_width.right),
        (cs.border_style.bottom, &mut cs.border_width.bottom),
        (cs.border_style.left, &mut cs.border_width.left),
    ] {
        if matches!(style, BorderStyle::None | BorderStyle::Hidden) {
            *width = 0.0;
        }
    }

    cs
}

fn color_of(v: &ColorValue, cs: &ComputedStyle) -> luma_css::Color {
    match v {
        ColorValue::Color(c) => *c,
        ColorValue::CurrentColor => cs.color,
    }
}

fn apply(cs: &mut ComputedStyle, lh: Longhand, v: &Value, parent: &ComputedStyle, ctx: &LengthCtx) {
    use Longhand as L;
    match (lh, v) {
        (L::Display, Value::Display(d)) => cs.display = *d,
        (L::Width, Value::Size(s)) => {
            cs.width = ctx.resolve_size(s);
            cs.width_content = match s {
                SpecSize::Content(c) => Some(*c),
                _ => None,
            };
        }
        (L::Height, Value::Size(s)) => cs.height = ctx.resolve_size(s),
        (L::MinWidth, Value::Size(s)) => cs.min_width = ctx.resolve_size(s),
        (L::MinHeight, Value::Size(s)) => cs.min_height = ctx.resolve_size(s),
        (L::MaxWidth, Value::MaxSize(s)) => cs.max_width = ctx.resolve_max(s),
        (L::MaxHeight, Value::MaxSize(s)) => cs.max_height = ctx.resolve_max(s),
        (L::MarginTop, Value::Size(s)) => cs.margin.top = ctx.resolve_size(s),
        (L::MarginRight, Value::Size(s)) => cs.margin.right = ctx.resolve_size(s),
        (L::MarginBottom, Value::Size(s)) => cs.margin.bottom = ctx.resolve_size(s),
        (L::MarginLeft, Value::Size(s)) => cs.margin.left = ctx.resolve_size(s),
        (L::PaddingTop, Value::LengthPct(lp)) => cs.padding.top = ctx.resolve_lp(lp),
        (L::PaddingRight, Value::LengthPct(lp)) => cs.padding.right = ctx.resolve_lp(lp),
        (L::PaddingBottom, Value::LengthPct(lp)) => cs.padding.bottom = ctx.resolve_lp(lp),
        (L::PaddingLeft, Value::LengthPct(lp)) => cs.padding.left = ctx.resolve_lp(lp),
        (L::BorderTopWidth, Value::Length(l)) => {
            cs.border_width.top = ctx.resolve_px(l, 0.0).max(0.0)
        }
        (L::BorderRightWidth, Value::Length(l)) => {
            cs.border_width.right = ctx.resolve_px(l, 0.0).max(0.0)
        }
        (L::BorderBottomWidth, Value::Length(l)) => {
            cs.border_width.bottom = ctx.resolve_px(l, 0.0).max(0.0)
        }
        (L::BorderLeftWidth, Value::Length(l)) => {
            cs.border_width.left = ctx.resolve_px(l, 0.0).max(0.0)
        }
        (L::BorderTopStyle, Value::BorderStyle(s)) => cs.border_style.top = *s,
        (L::BorderRightStyle, Value::BorderStyle(s)) => cs.border_style.right = *s,
        (L::BorderBottomStyle, Value::BorderStyle(s)) => cs.border_style.bottom = *s,
        (L::BorderLeftStyle, Value::BorderStyle(s)) => cs.border_style.left = *s,
        (L::BorderTopColor, Value::Color(c)) => cs.border_color.top = color_of(c, cs),
        (L::BorderRightColor, Value::Color(c)) => cs.border_color.right = color_of(c, cs),
        (L::BorderBottomColor, Value::Color(c)) => cs.border_color.bottom = color_of(c, cs),
        (L::BorderLeftColor, Value::Color(c)) => cs.border_color.left = color_of(c, cs),
        (L::BackgroundColor, Value::Color(c)) => cs.background_color = color_of(c, cs),
        (L::FontFamily, Value::FontFamily(f)) => cs.font_family = f.clone(),
        (L::FontWeight, Value::FontWeight(w)) => {
            cs.font_weight = match w {
                FontWeightSpec::Absolute(w) => *w,
                FontWeightSpec::Bolder => match parent.font_weight {
                    w if w < 350 => 400,
                    w if w < 550 => 700,
                    _ => 900,
                },
                FontWeightSpec::Lighter => match parent.font_weight {
                    w if w < 550 => 100,
                    w if w < 750 => 400,
                    _ => 700,
                },
            }
        }
        (L::FontStyle, Value::FontStyle(s)) => cs.font_style = *s,
        (L::LineHeight, Value::LineHeight(lh)) => {
            cs.line_height = match lh {
                LineHeightSpec::Normal => LineHeight::Normal,
                LineHeightSpec::Number(n) => LineHeight::Number(n.clamp(0.0, MAX_COMPUTED_LENGTH)),
                LineHeightSpec::Length(lp) => {
                    LineHeight::Px(ctx.resolve_px(lp, cs.font_size).max(0.0))
                }
            }
        }
        (L::TextAlign, Value::TextAlign(t)) => cs.text_align = *t,
        (L::WhiteSpace, Value::WhiteSpace(w)) => cs.white_space = *w,
        (L::TextDecorationLine, Value::TextDecoration(t)) => cs.text_decoration = *t,
        (L::FlexDirection, Value::FlexDirection(d)) => cs.flex_direction = *d,
        (L::FlexWrap, Value::FlexWrap(w)) => cs.flex_wrap = *w,
        (L::JustifyContent, Value::JustifyContent(j)) => cs.justify_content = *j,
        (L::AlignItems, Value::AlignItems(a)) => cs.align_items = *a,
        (L::AlignSelf, Value::AlignSelf(a)) => cs.align_self = *a,
        (L::AlignContent, Value::AlignContent(a)) => cs.align_content = *a,
        (L::FlexGrow, Value::Number(n)) => cs.flex_grow = *n,
        (L::FlexShrink, Value::Number(n)) => cs.flex_shrink = *n,
        (L::FlexBasis, Value::FlexBasis(b)) => {
            cs.flex_basis = match b {
                SpecFlexBasis::Auto => FlexBasis::Auto,
                SpecFlexBasis::Content => FlexBasis::Content,
                SpecFlexBasis::Length(lp) => FlexBasis::Length(ctx.resolve_lp(lp)),
            }
        }
        (L::Order, Value::Integer(n)) => cs.order = *n,
        (L::RowGap, Value::LengthPct(lp)) => cs.row_gap = ctx.resolve_lp(lp),
        (L::ColumnGap, Value::LengthPct(lp)) => cs.column_gap = ctx.resolve_lp(lp),
        (L::BoxSizing, Value::BoxSizing(b)) => cs.box_sizing = *b,
        (L::Position, Value::Position(p)) => cs.position = *p,
        (L::Top, Value::Size(s)) => cs.inset.top = ctx.resolve_size(s),
        (L::Right, Value::Size(s)) => cs.inset.right = ctx.resolve_size(s),
        (L::Bottom, Value::Size(s)) => cs.inset.bottom = ctx.resolve_size(s),
        (L::Left, Value::Size(s)) => cs.inset.left = ctx.resolve_size(s),
        (L::ZIndex, Value::ZIndex(z)) => cs.z_index = *z,
        (L::Visibility, Value::Visibility(v)) => cs.visibility = *v,
        (L::Opacity, Value::Opacity(o)) => cs.opacity = luma_css::finite(*o).clamp(0.0, 1.0),
        (L::OverflowX, Value::Overflow(o)) => cs.overflow_x = *o,
        (L::OverflowY, Value::Overflow(o)) => cs.overflow_y = *o,
        (L::ClipPath, Value::ClipPath(c)) => cs.clip_path = ctx.resolve_clip_path(c),
        (L::Clip, Value::Clip(c)) => {
            cs.clip = c.map(|c| {
                let side = |l: Option<Length>| l.map(|l| ctx.resolve(l));
                ClipRect {
                    top: side(c.sides[0]),
                    right: side(c.sides[1]),
                    bottom: side(c.sides[2]),
                    left: side(c.sides[3]),
                }
            })
        }
        (L::TextOverflow, Value::TextOverflow(t)) => cs.text_overflow = *t,
        (L::Content, Value::Content(c)) => cs.content = c.clone(),
        (L::CounterReset, Value::Counters(c)) => cs.counter_reset.clone_from(c),
        (L::CounterIncrement, Value::Counters(c)) => cs.counter_increment.clone_from(c),
        (L::CounterSet, Value::Counters(c)) => cs.counter_set.clone_from(c),
        (L::GridTemplateColumns, Value::TrackList(t)) => {
            cs.grid_template_columns = Arc::new(t.map(&mut |l| ctx.resolve_lp(l)));
        }
        (L::GridTemplateRows, Value::TrackList(t)) => {
            cs.grid_template_rows = Arc::new(t.map(&mut |l| ctx.resolve_lp(l)));
        }
        (L::GridTemplateAreas, Value::GridAreas(a)) => cs.grid_template_areas.clone_from(a),
        (L::GridAutoColumns, Value::AutoTracks(t)) => {
            cs.grid_auto_columns = Arc::new(
                t.iter()
                    .map(|t| t.map(&mut |l| ctx.resolve_lp(l)))
                    .collect(),
            );
        }
        (L::GridAutoRows, Value::AutoTracks(t)) => {
            cs.grid_auto_rows = Arc::new(
                t.iter()
                    .map(|t| t.map(&mut |l| ctx.resolve_lp(l)))
                    .collect(),
            );
        }
        (L::GridAutoFlow, Value::AutoFlow(f)) => cs.grid_auto_flow = *f,
        (L::GridRowStart, Value::GridLine(l)) => cs.grid_row_start = l.clone(),
        (L::GridRowEnd, Value::GridLine(l)) => cs.grid_row_end = l.clone(),
        (L::GridColumnStart, Value::GridLine(l)) => cs.grid_column_start = l.clone(),
        (L::GridColumnEnd, Value::GridLine(l)) => cs.grid_column_end = l.clone(),
        (L::JustifyItems, Value::JustifyItems(j)) => cs.justify_items = *j,
        (L::JustifySelf, Value::JustifySelf(j)) => cs.justify_self = *j,
        (L::BorderTopLeftRadius, Value::Radius(r)) => {
            cs.border_radius.top_left = ctx.resolve_radius(r)
        }
        (L::BorderTopRightRadius, Value::Radius(r)) => {
            cs.border_radius.top_right = ctx.resolve_radius(r)
        }
        (L::BorderBottomRightRadius, Value::Radius(r)) => {
            cs.border_radius.bottom_right = ctx.resolve_radius(r)
        }
        (L::BorderBottomLeftRadius, Value::Radius(r)) => {
            cs.border_radius.bottom_left = ctx.resolve_radius(r)
        }
        (L::BoxShadow, Value::BoxShadow(list)) => {
            let current = cs.color;
            cs.box_shadow = Arc::new(list.iter().map(|s| ctx.shadow(s, current)).collect());
        }
        (L::Filter, Value::Filter(list)) => {
            use crate::visual::Filter as F;
            let current = cs.color;
            cs.filter = Arc::new(
                list.iter()
                    .map(|f| match f {
                        F::Color(rows) => F::Color(*rows),
                        F::Opacity(o) => F::Opacity(*o),
                        F::Blur(l) => F::Blur(ctx.resolve(*l).max(0.0)),
                        F::DropShadow(s) => F::DropShadow(ctx.shadow(s, current)),
                    })
                    .collect(),
            );
        }
        (L::BackgroundImage, Value::BackgroundImages(list)) => {
            let current = cs.color;
            cs.background_image = Arc::new(
                list.iter()
                    .filter(|i| !matches!(i, crate::visual::BackgroundImage::None))
                    .map(|i| crate::visual::resolve_image(i, current, |l| ctx.resolve_lp(l)))
                    .collect(),
            );
            // A `none` layer still counts for the other layered properties,
            // but drawing nothing; layers are paired by index, so keep the
            // simple case exact: all `none` is no layers.
        }
        (L::BackgroundRepeat, Value::BackgroundRepeats(r)) => cs.background_repeat = r.clone(),
        (L::BackgroundPosition, Value::BackgroundPositions(p)) => {
            cs.background_position = Arc::new(
                p.iter()
                    .map(|(x, y)| (ctx.resolve_lp(x), ctx.resolve_lp(y)))
                    .collect(),
            );
        }
        (L::BackgroundSize | L::MaskSize, Value::BackgroundSizes(sizes)) => {
            use crate::visual::BackgroundSize as BS;
            let resolved = Arc::new(
                sizes
                    .iter()
                    .map(|s| match s {
                        BS::Cover => BS::Cover,
                        BS::Contain => BS::Contain,
                        BS::Explicit(w, h) => BS::Explicit(
                            w.as_ref().map(|l| ctx.resolve_lp(l)),
                            h.as_ref().map(|l| ctx.resolve_lp(l)),
                        ),
                    })
                    .collect(),
            );
            if lh == L::MaskSize {
                cs.mask_size = resolved;
            } else {
                cs.background_size = resolved;
            }
        }
        (L::BackgroundClip, Value::BackgroundClips(c)) => cs.background_clip = c.clone(),
        (L::VerticalAlign, Value::VerticalAlign(v)) => cs.vertical_align = *v,
        (L::VerticalAlign, Value::VerticalAlignLength(lp)) => {
            let lh = cs.line_height_px();
            cs.vertical_align = crate::visual::VerticalAlign::Length(ctx.resolve_px(lp, lh));
        }
        (L::TextTransform, Value::TextTransform(t)) => cs.text_transform = *t,
        (L::LetterSpacing, Value::Spacing(s)) => {
            cs.letter_spacing = s.map_or(0.0, |l| ctx.resolve(l));
        }
        (L::WordSpacing, Value::Spacing(s)) => cs.word_spacing = s.map_or(0.0, |l| ctx.resolve(l)),
        (L::OverflowWrap, Value::Flag(f)) => cs.overflow_wrap_anywhere = *f,
        (L::WordBreak, Value::Flag(f)) => cs.word_break_all = *f,
        (L::TextWrapStyle, Value::Flag(f)) => cs.text_balance = *f,
        (L::TextIndent, Value::LengthPct(lp)) => cs.text_indent = ctx.resolve_lp(lp),
        (L::OutlineWidth, Value::Length(l)) => cs.outline_width = ctx.resolve_px(l, 0.0).max(0.0),
        (L::OutlineStyle, Value::BorderStyle(s)) => cs.outline_style = *s,
        (L::OutlineColor, Value::Color(c)) => cs.outline_color = color_of(c, cs),
        (L::OutlineOffset, Value::Length(l)) => cs.outline_offset = ctx.resolve_px(l, 0.0),
        (L::Cursor, Value::Cursor(c)) => cs.cursor = *c,
        (L::ListStyleType, Value::ListStyleType(t)) => cs.list_style_type = *t,
        (L::Float, Value::Float(f)) => cs.float = *f,
        (L::Clear, Value::Clear(c)) => cs.clear = *c,
        (L::BorderCollapse, Value::BorderCollapse(b)) => cs.border_collapse = *b,
        (L::BorderSpacing, Value::Spacing2(h, v)) => {
            cs.border_spacing = (
                ctx.resolve_px(h, 0.0).max(0.0),
                ctx.resolve_px(v, 0.0).max(0.0),
            );
        }
        (L::CaptionSide, Value::CaptionSide(c)) => cs.caption_side = *c,
        (L::TableLayout, Value::TableLayout(t)) => cs.table_layout = *t,
        (L::ScrollSnapType, Value::ScrollSnapType(t)) => cs.scroll_snap_type = *t,
        (L::ScrollSnapAlign, Value::ScrollSnapAlign(a)) => cs.scroll_snap_align = *a,
        (L::ScrollPaddingTop, Value::LengthPct(lp)) => cs.scroll_padding.top = ctx.resolve_lp(lp),
        (L::ScrollPaddingRight, Value::LengthPct(lp)) => {
            cs.scroll_padding.right = ctx.resolve_lp(lp);
        }
        (L::ScrollPaddingBottom, Value::LengthPct(lp)) => {
            cs.scroll_padding.bottom = ctx.resolve_lp(lp);
        }
        (L::ScrollPaddingLeft, Value::LengthPct(lp)) => {
            cs.scroll_padding.left = ctx.resolve_lp(lp);
        }
        (L::Transform, Value::Transform(t)) => {
            cs.transform = Arc::new(t.iter().map(|f| f.map(|l| ctx.resolve_lp(l))).collect());
        }
        (L::TransformOrigin, Value::Origin(x, y)) => {
            cs.transform_origin = (ctx.resolve_lp(x), ctx.resolve_lp(y));
        }
        (L::Translate, Value::TransformPart(t)) => {
            cs.translate = t.as_ref().map(|f| f.map(|l| ctx.resolve_lp(l)));
        }
        (L::Rotate, Value::TransformPart(t)) => {
            cs.rotate = t.as_ref().map(|f| f.map(|l| ctx.resolve_lp(l)));
        }
        (L::Scale, Value::TransformPart(t)) => {
            cs.scale = t.as_ref().map(|f| f.map(|l| ctx.resolve_lp(l)));
        }
        (L::MaskImage, Value::BackgroundImages(list)) => {
            let current = cs.color;
            cs.mask_image = Arc::new(
                list.iter()
                    .filter(|i| !matches!(i, crate::visual::BackgroundImage::None))
                    .map(|i| crate::visual::resolve_image(i, current, |l| ctx.resolve_lp(l)))
                    .collect(),
            );
        }
        (L::MaskRepeat, Value::BackgroundRepeats(r)) => cs.mask_repeat = r.clone(),
        (L::MaskPosition, Value::BackgroundPositions(p)) => {
            cs.mask_position = Arc::new(
                p.iter()
                    .map(|(x, y)| (ctx.resolve_lp(x), ctx.resolve_lp(y)))
                    .collect(),
            );
        }
        (L::Appearance, Value::Flag(f)) => cs.appearance_none = *f,
        (L::FontFeatureSettings, Value::FontFeatures(f)) => cs.font_features = f.clone(),
        (L::BackdropFilter, Value::Spacing(s)) => {
            cs.backdrop_blur = s.map_or(0.0, |l| ctx.resolve(l).max(0.0));
        }
        (L::TextUnderlineOffset, Value::Size(s)) => {
            cs.text_underline_offset = match s {
                SpecSize::Length(lp) => Some(ctx.resolve_px(lp, cs.font_size)),
                _ => None,
            }
        }
        (L::TextFillColor, Value::Color(c)) => {
            cs.text_fill_color = match c {
                ColorValue::Color(c) => Some(*c),
                ColorValue::CurrentColor => None,
            }
        }
        (L::ContainerType, Value::ContainerType(t)) => cs.container_type = *t,
        (L::ContainerName, Value::Idents(n)) => cs.container_name = n.clone(),
        (lh, v) if crate::animation::is_animation_longhand(lh) => {
            crate::animation::apply(cs, lh, v);
        }
        // Font size and color are handled before this loop; a mismatched
        // (longhand, value) pair cannot be produced by `parse_declaration`.
        _ => {}
    }
}

/// Copy one longhand's computed value from `src` into `dst`.
/// Whether `a` and `b` have the same computed value for `lh`.
pub(crate) fn same_longhand(a: &ComputedStyle, b: &ComputedStyle, lh: Longhand) -> bool {
    use Longhand as L;
    match lh {
        L::Display => a.display == b.display,
        L::Width => a.width == b.width && a.width_content == b.width_content,
        L::Height => a.height == b.height,
        L::MinWidth => a.min_width == b.min_width,
        L::MinHeight => a.min_height == b.min_height,
        L::MaxWidth => a.max_width == b.max_width,
        L::MaxHeight => a.max_height == b.max_height,
        L::MarginTop => a.margin.top == b.margin.top,
        L::MarginRight => a.margin.right == b.margin.right,
        L::MarginBottom => a.margin.bottom == b.margin.bottom,
        L::MarginLeft => a.margin.left == b.margin.left,
        L::PaddingTop => a.padding.top == b.padding.top,
        L::PaddingRight => a.padding.right == b.padding.right,
        L::PaddingBottom => a.padding.bottom == b.padding.bottom,
        L::PaddingLeft => a.padding.left == b.padding.left,
        L::BorderTopWidth => a.border_width.top == b.border_width.top,
        L::BorderRightWidth => a.border_width.right == b.border_width.right,
        L::BorderBottomWidth => a.border_width.bottom == b.border_width.bottom,
        L::BorderLeftWidth => a.border_width.left == b.border_width.left,
        L::BorderTopStyle => a.border_style.top == b.border_style.top,
        L::BorderRightStyle => a.border_style.right == b.border_style.right,
        L::BorderBottomStyle => a.border_style.bottom == b.border_style.bottom,
        L::BorderLeftStyle => a.border_style.left == b.border_style.left,
        L::BorderTopColor => a.border_color.top == b.border_color.top,
        L::BorderRightColor => a.border_color.right == b.border_color.right,
        L::BorderBottomColor => a.border_color.bottom == b.border_color.bottom,
        L::BorderLeftColor => a.border_color.left == b.border_color.left,
        L::Color => a.color == b.color,
        L::BackgroundColor => a.background_color == b.background_color,
        L::FontSize => a.font_size == b.font_size,
        L::FontFamily => a.font_family == b.font_family,
        L::FontWeight => a.font_weight == b.font_weight,
        L::FontStyle => a.font_style == b.font_style,
        L::LineHeight => a.line_height == b.line_height,
        L::TextAlign => a.text_align == b.text_align,
        L::WhiteSpace => a.white_space == b.white_space,
        L::TextDecorationLine => a.text_decoration == b.text_decoration,
        L::FlexDirection => a.flex_direction == b.flex_direction,
        L::FlexWrap => a.flex_wrap == b.flex_wrap,
        L::JustifyContent => a.justify_content == b.justify_content,
        L::AlignItems => a.align_items == b.align_items,
        L::AlignSelf => a.align_self == b.align_self,
        L::AlignContent => a.align_content == b.align_content,
        L::FlexGrow => a.flex_grow == b.flex_grow,
        L::FlexShrink => a.flex_shrink == b.flex_shrink,
        L::FlexBasis => a.flex_basis == b.flex_basis,
        L::Order => a.order == b.order,
        L::RowGap => a.row_gap == b.row_gap,
        L::ColumnGap => a.column_gap == b.column_gap,
        L::BoxSizing => a.box_sizing == b.box_sizing,
        L::Position => a.position == b.position,
        L::Top => a.inset.top == b.inset.top,
        L::Right => a.inset.right == b.inset.right,
        L::Bottom => a.inset.bottom == b.inset.bottom,
        L::Left => a.inset.left == b.inset.left,
        L::ZIndex => a.z_index == b.z_index,
        L::Visibility => a.visibility == b.visibility,
        L::Opacity => a.opacity == b.opacity,
        L::OverflowX => a.overflow_x == b.overflow_x,
        L::OverflowY => a.overflow_y == b.overflow_y,
        L::ClipPath => a.clip_path == b.clip_path,
        L::Clip => a.clip == b.clip,
        L::TextOverflow => a.text_overflow == b.text_overflow,
        L::Content => a.content == b.content,
        L::CounterReset => a.counter_reset == b.counter_reset,
        L::CounterIncrement => a.counter_increment == b.counter_increment,
        L::CounterSet => a.counter_set == b.counter_set,
        L::GridTemplateColumns => a.grid_template_columns == b.grid_template_columns,
        L::GridTemplateRows => a.grid_template_rows == b.grid_template_rows,
        L::GridTemplateAreas => a.grid_template_areas == b.grid_template_areas,
        L::GridAutoColumns => a.grid_auto_columns == b.grid_auto_columns,
        L::GridAutoRows => a.grid_auto_rows == b.grid_auto_rows,
        L::GridAutoFlow => a.grid_auto_flow == b.grid_auto_flow,
        L::GridRowStart => a.grid_row_start == b.grid_row_start,
        L::GridRowEnd => a.grid_row_end == b.grid_row_end,
        L::GridColumnStart => a.grid_column_start == b.grid_column_start,
        L::GridColumnEnd => a.grid_column_end == b.grid_column_end,
        L::JustifyItems => a.justify_items == b.justify_items,
        L::JustifySelf => a.justify_self == b.justify_self,
        L::BorderTopLeftRadius => a.border_radius.top_left == b.border_radius.top_left,
        L::BorderTopRightRadius => a.border_radius.top_right == b.border_radius.top_right,
        L::BorderBottomRightRadius => a.border_radius.bottom_right == b.border_radius.bottom_right,
        L::BorderBottomLeftRadius => a.border_radius.bottom_left == b.border_radius.bottom_left,
        L::BoxShadow => a.box_shadow == b.box_shadow,
        L::BackgroundImage => a.background_image == b.background_image,
        L::BackgroundRepeat => a.background_repeat == b.background_repeat,
        L::BackgroundPosition => a.background_position == b.background_position,
        L::BackgroundSize => a.background_size == b.background_size,
        L::BackgroundClip => a.background_clip == b.background_clip,
        L::VerticalAlign => a.vertical_align == b.vertical_align,
        L::TextTransform => a.text_transform == b.text_transform,
        L::LetterSpacing => a.letter_spacing == b.letter_spacing,
        L::WordSpacing => a.word_spacing == b.word_spacing,
        L::OverflowWrap => a.overflow_wrap_anywhere == b.overflow_wrap_anywhere,
        L::WordBreak => a.word_break_all == b.word_break_all,
        L::TextWrapStyle => a.text_balance == b.text_balance,
        L::TextIndent => a.text_indent == b.text_indent,
        L::OutlineWidth => a.outline_width == b.outline_width,
        L::OutlineStyle => a.outline_style == b.outline_style,
        L::OutlineColor => a.outline_color == b.outline_color,
        L::OutlineOffset => a.outline_offset == b.outline_offset,
        L::Cursor => a.cursor == b.cursor,
        L::ListStyleType => a.list_style_type == b.list_style_type,
        L::Float => a.float == b.float,
        L::Clear => a.clear == b.clear,
        L::BorderCollapse => a.border_collapse == b.border_collapse,
        L::BorderSpacing => a.border_spacing == b.border_spacing,
        L::CaptionSide => a.caption_side == b.caption_side,
        L::TableLayout => a.table_layout == b.table_layout,
        L::ScrollSnapType => a.scroll_snap_type == b.scroll_snap_type,
        L::ScrollSnapAlign => a.scroll_snap_align == b.scroll_snap_align,
        L::ScrollPaddingTop => a.scroll_padding.top == b.scroll_padding.top,
        L::ScrollPaddingRight => a.scroll_padding.right == b.scroll_padding.right,
        L::ScrollPaddingBottom => a.scroll_padding.bottom == b.scroll_padding.bottom,
        L::ScrollPaddingLeft => a.scroll_padding.left == b.scroll_padding.left,
        L::Transform => a.transform == b.transform,
        L::TransformOrigin => a.transform_origin == b.transform_origin,
        L::Translate => a.translate == b.translate,
        L::Rotate => a.rotate == b.rotate,
        L::Scale => a.scale == b.scale,
        L::MaskImage => a.mask_image == b.mask_image,
        L::MaskRepeat => a.mask_repeat == b.mask_repeat,
        L::MaskPosition => a.mask_position == b.mask_position,
        L::MaskSize => a.mask_size == b.mask_size,
        L::Appearance => a.appearance_none == b.appearance_none,
        L::TextFillColor => a.text_fill_color == b.text_fill_color,
        L::FontFeatureSettings => a.font_features == b.font_features,
        L::TextUnderlineOffset => a.text_underline_offset == b.text_underline_offset,
        L::BackdropFilter => a.backdrop_blur == b.backdrop_blur,
        L::Filter => a.filter == b.filter,
        L::ContainerType => a.container_type == b.container_type,
        L::ContainerName => a.container_name == b.container_name,
        _ => a.animation == b.animation,
    }
}

pub(crate) fn copy_longhand(dst: &mut ComputedStyle, src: &ComputedStyle, lh: Longhand) {
    use Longhand as L;
    match lh {
        L::Display => dst.display = src.display,
        L::Width => {
            dst.width = src.width;
            dst.width_content = src.width_content;
        }
        L::Height => dst.height = src.height,
        L::MinWidth => dst.min_width = src.min_width,
        L::MinHeight => dst.min_height = src.min_height,
        L::MaxWidth => dst.max_width = src.max_width,
        L::MaxHeight => dst.max_height = src.max_height,
        L::MarginTop => dst.margin.top = src.margin.top,
        L::MarginRight => dst.margin.right = src.margin.right,
        L::MarginBottom => dst.margin.bottom = src.margin.bottom,
        L::MarginLeft => dst.margin.left = src.margin.left,
        L::PaddingTop => dst.padding.top = src.padding.top,
        L::PaddingRight => dst.padding.right = src.padding.right,
        L::PaddingBottom => dst.padding.bottom = src.padding.bottom,
        L::PaddingLeft => dst.padding.left = src.padding.left,
        L::BorderTopWidth => dst.border_width.top = src.border_width.top,
        L::BorderRightWidth => dst.border_width.right = src.border_width.right,
        L::BorderBottomWidth => dst.border_width.bottom = src.border_width.bottom,
        L::BorderLeftWidth => dst.border_width.left = src.border_width.left,
        L::BorderTopStyle => dst.border_style.top = src.border_style.top,
        L::BorderRightStyle => dst.border_style.right = src.border_style.right,
        L::BorderBottomStyle => dst.border_style.bottom = src.border_style.bottom,
        L::BorderLeftStyle => dst.border_style.left = src.border_style.left,
        L::BorderTopColor => dst.border_color.top = src.border_color.top,
        L::BorderRightColor => dst.border_color.right = src.border_color.right,
        L::BorderBottomColor => dst.border_color.bottom = src.border_color.bottom,
        L::BorderLeftColor => dst.border_color.left = src.border_color.left,
        L::Color => dst.color = src.color,
        L::BackgroundColor => dst.background_color = src.background_color,
        L::FontSize => dst.font_size = src.font_size,
        L::FontFamily => dst.font_family.clone_from(&src.font_family),
        L::FontWeight => dst.font_weight = src.font_weight,
        L::FontStyle => dst.font_style = src.font_style,
        L::LineHeight => dst.line_height = src.line_height,
        L::TextAlign => dst.text_align = src.text_align,
        L::WhiteSpace => dst.white_space = src.white_space,
        L::TextDecorationLine => dst.text_decoration = src.text_decoration,
        L::FlexDirection => dst.flex_direction = src.flex_direction,
        L::FlexWrap => dst.flex_wrap = src.flex_wrap,
        L::JustifyContent => dst.justify_content = src.justify_content,
        L::AlignItems => dst.align_items = src.align_items,
        L::AlignSelf => dst.align_self = src.align_self,
        L::AlignContent => dst.align_content = src.align_content,
        L::FlexGrow => dst.flex_grow = src.flex_grow,
        L::FlexShrink => dst.flex_shrink = src.flex_shrink,
        L::FlexBasis => dst.flex_basis = src.flex_basis,
        L::Order => dst.order = src.order,
        L::RowGap => dst.row_gap = src.row_gap,
        L::ColumnGap => dst.column_gap = src.column_gap,
        L::BoxSizing => dst.box_sizing = src.box_sizing,
        L::Position => dst.position = src.position,
        L::Top => dst.inset.top = src.inset.top,
        L::Right => dst.inset.right = src.inset.right,
        L::Bottom => dst.inset.bottom = src.inset.bottom,
        L::Left => dst.inset.left = src.inset.left,
        L::ZIndex => dst.z_index = src.z_index,
        L::Visibility => dst.visibility = src.visibility,
        L::Opacity => dst.opacity = src.opacity,
        L::OverflowX => dst.overflow_x = src.overflow_x,
        L::OverflowY => dst.overflow_y = src.overflow_y,
        L::ClipPath => dst.clip_path.clone_from(&src.clip_path),
        L::Clip => dst.clip = src.clip,
        L::TextOverflow => dst.text_overflow = src.text_overflow,
        L::Content => dst.content.clone_from(&src.content),
        L::CounterReset => dst.counter_reset.clone_from(&src.counter_reset),
        L::CounterIncrement => dst.counter_increment.clone_from(&src.counter_increment),
        L::CounterSet => dst.counter_set.clone_from(&src.counter_set),
        L::GridTemplateColumns => dst.grid_template_columns = src.grid_template_columns.clone(),
        L::GridTemplateRows => dst.grid_template_rows = src.grid_template_rows.clone(),
        L::GridTemplateAreas => dst.grid_template_areas.clone_from(&src.grid_template_areas),
        L::GridAutoColumns => dst.grid_auto_columns = src.grid_auto_columns.clone(),
        L::GridAutoRows => dst.grid_auto_rows = src.grid_auto_rows.clone(),
        L::GridAutoFlow => dst.grid_auto_flow = src.grid_auto_flow,
        L::GridRowStart => dst.grid_row_start.clone_from(&src.grid_row_start),
        L::GridRowEnd => dst.grid_row_end.clone_from(&src.grid_row_end),
        L::GridColumnStart => dst.grid_column_start.clone_from(&src.grid_column_start),
        L::GridColumnEnd => dst.grid_column_end.clone_from(&src.grid_column_end),
        L::JustifyItems => dst.justify_items = src.justify_items,
        L::JustifySelf => dst.justify_self = src.justify_self,
        L::BorderTopLeftRadius => dst.border_radius.top_left = src.border_radius.top_left,
        L::BorderTopRightRadius => dst.border_radius.top_right = src.border_radius.top_right,
        L::BorderBottomRightRadius => {
            dst.border_radius.bottom_right = src.border_radius.bottom_right
        }
        L::BorderBottomLeftRadius => dst.border_radius.bottom_left = src.border_radius.bottom_left,
        L::BoxShadow => dst.box_shadow = src.box_shadow.clone(),
        L::BackgroundImage => dst.background_image = src.background_image.clone(),
        L::BackgroundRepeat => dst.background_repeat = src.background_repeat.clone(),
        L::BackgroundPosition => dst.background_position = src.background_position.clone(),
        L::BackgroundSize => dst.background_size = src.background_size.clone(),
        L::BackgroundClip => dst.background_clip = src.background_clip.clone(),
        L::VerticalAlign => dst.vertical_align = src.vertical_align,
        L::TextTransform => dst.text_transform = src.text_transform,
        L::LetterSpacing => dst.letter_spacing = src.letter_spacing,
        L::WordSpacing => dst.word_spacing = src.word_spacing,
        L::OverflowWrap => dst.overflow_wrap_anywhere = src.overflow_wrap_anywhere,
        L::WordBreak => dst.word_break_all = src.word_break_all,
        L::TextWrapStyle => dst.text_balance = src.text_balance,
        L::TextIndent => dst.text_indent = src.text_indent,
        L::OutlineWidth => dst.outline_width = src.outline_width,
        L::OutlineStyle => dst.outline_style = src.outline_style,
        L::OutlineColor => dst.outline_color = src.outline_color,
        L::OutlineOffset => dst.outline_offset = src.outline_offset,
        L::Cursor => dst.cursor = src.cursor,
        L::ListStyleType => dst.list_style_type = src.list_style_type,
        L::Float => dst.float = src.float,
        L::Clear => dst.clear = src.clear,
        L::BorderCollapse => dst.border_collapse = src.border_collapse,
        L::BorderSpacing => dst.border_spacing = src.border_spacing,
        L::CaptionSide => dst.caption_side = src.caption_side,
        L::TableLayout => dst.table_layout = src.table_layout,
        L::ScrollSnapType => dst.scroll_snap_type = src.scroll_snap_type,
        L::ScrollSnapAlign => dst.scroll_snap_align = src.scroll_snap_align,
        L::ScrollPaddingTop => dst.scroll_padding.top = src.scroll_padding.top,
        L::ScrollPaddingRight => dst.scroll_padding.right = src.scroll_padding.right,
        L::ScrollPaddingBottom => dst.scroll_padding.bottom = src.scroll_padding.bottom,
        L::ScrollPaddingLeft => dst.scroll_padding.left = src.scroll_padding.left,
        L::Transform => dst.transform = src.transform.clone(),
        L::TransformOrigin => dst.transform_origin = src.transform_origin,
        L::Translate => dst.translate.clone_from(&src.translate),
        L::Rotate => dst.rotate.clone_from(&src.rotate),
        L::Scale => dst.scale.clone_from(&src.scale),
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
        | L::TransitionDelay => crate::animation::copy(dst, src, lh),
        L::MaskImage => dst.mask_image = src.mask_image.clone(),
        L::MaskRepeat => dst.mask_repeat = src.mask_repeat.clone(),
        L::MaskPosition => dst.mask_position = src.mask_position.clone(),
        L::MaskSize => dst.mask_size = src.mask_size.clone(),
        L::Appearance => dst.appearance_none = src.appearance_none,
        L::TextFillColor => dst.text_fill_color = src.text_fill_color,
        L::FontFeatureSettings => dst.font_features = src.font_features.clone(),
        L::TextUnderlineOffset => dst.text_underline_offset = src.text_underline_offset,
        L::BackdropFilter => dst.backdrop_blur = src.backdrop_blur,
        L::Filter => dst.filter = src.filter.clone(),
        L::ContainerType => dst.container_type = src.container_type,
        L::ContainerName => dst.container_name = src.container_name.clone(),
    }
}

/// All longhands, in `index()` order.
const LONGHANDS: [Longhand; Longhand::COUNT] = [
    Longhand::Display,
    Longhand::Width,
    Longhand::Height,
    Longhand::MinWidth,
    Longhand::MinHeight,
    Longhand::MaxWidth,
    Longhand::MaxHeight,
    Longhand::MarginTop,
    Longhand::MarginRight,
    Longhand::MarginBottom,
    Longhand::MarginLeft,
    Longhand::PaddingTop,
    Longhand::PaddingRight,
    Longhand::PaddingBottom,
    Longhand::PaddingLeft,
    Longhand::BorderTopWidth,
    Longhand::BorderRightWidth,
    Longhand::BorderBottomWidth,
    Longhand::BorderLeftWidth,
    Longhand::BorderTopStyle,
    Longhand::BorderRightStyle,
    Longhand::BorderBottomStyle,
    Longhand::BorderLeftStyle,
    Longhand::BorderTopColor,
    Longhand::BorderRightColor,
    Longhand::BorderBottomColor,
    Longhand::BorderLeftColor,
    Longhand::Color,
    Longhand::BackgroundColor,
    Longhand::FontSize,
    Longhand::FontFamily,
    Longhand::FontWeight,
    Longhand::FontStyle,
    Longhand::LineHeight,
    Longhand::TextAlign,
    Longhand::WhiteSpace,
    Longhand::TextDecorationLine,
    Longhand::FlexDirection,
    Longhand::FlexWrap,
    Longhand::JustifyContent,
    Longhand::AlignItems,
    Longhand::AlignSelf,
    Longhand::AlignContent,
    Longhand::FlexGrow,
    Longhand::FlexShrink,
    Longhand::FlexBasis,
    Longhand::Order,
    Longhand::RowGap,
    Longhand::ColumnGap,
    Longhand::BoxSizing,
    Longhand::Position,
    Longhand::Top,
    Longhand::Right,
    Longhand::Bottom,
    Longhand::Left,
    Longhand::ZIndex,
    Longhand::Visibility,
    Longhand::Opacity,
    Longhand::OverflowX,
    Longhand::OverflowY,
    Longhand::ClipPath,
    Longhand::Clip,
    Longhand::TextOverflow,
    Longhand::Content,
    Longhand::CounterReset,
    Longhand::CounterIncrement,
    Longhand::CounterSet,
    Longhand::GridTemplateColumns,
    Longhand::GridTemplateRows,
    Longhand::GridTemplateAreas,
    Longhand::GridAutoColumns,
    Longhand::GridAutoRows,
    Longhand::GridAutoFlow,
    Longhand::GridRowStart,
    Longhand::GridRowEnd,
    Longhand::GridColumnStart,
    Longhand::GridColumnEnd,
    Longhand::JustifyItems,
    Longhand::JustifySelf,
    Longhand::BorderTopLeftRadius,
    Longhand::BorderTopRightRadius,
    Longhand::BorderBottomRightRadius,
    Longhand::BorderBottomLeftRadius,
    Longhand::BoxShadow,
    Longhand::BackgroundImage,
    Longhand::BackgroundRepeat,
    Longhand::BackgroundPosition,
    Longhand::BackgroundSize,
    Longhand::BackgroundClip,
    Longhand::VerticalAlign,
    Longhand::TextTransform,
    Longhand::LetterSpacing,
    Longhand::WordSpacing,
    Longhand::OverflowWrap,
    Longhand::WordBreak,
    Longhand::OutlineWidth,
    Longhand::OutlineStyle,
    Longhand::OutlineColor,
    Longhand::OutlineOffset,
    Longhand::Cursor,
    Longhand::ListStyleType,
    Longhand::Float,
    Longhand::Clear,
    Longhand::BorderCollapse,
    Longhand::BorderSpacing,
    Longhand::CaptionSide,
    Longhand::TableLayout,
    Longhand::Transform,
    Longhand::TransformOrigin,
    Longhand::Translate,
    Longhand::Rotate,
    Longhand::Scale,
    Longhand::AnimationName,
    Longhand::AnimationDuration,
    Longhand::AnimationTimingFunction,
    Longhand::AnimationDelay,
    Longhand::AnimationIterationCount,
    Longhand::AnimationDirection,
    Longhand::AnimationFillMode,
    Longhand::AnimationPlayState,
    Longhand::TransitionProperty,
    Longhand::TransitionDuration,
    Longhand::TransitionTimingFunction,
    Longhand::TransitionDelay,
    Longhand::ContainerType,
    Longhand::ContainerName,
    Longhand::MaskImage,
    Longhand::MaskRepeat,
    Longhand::MaskPosition,
    Longhand::MaskSize,
    Longhand::Appearance,
    Longhand::TextFillColor,
    Longhand::FontFeatureSettings,
    Longhand::TextUnderlineOffset,
    Longhand::BackdropFilter,
    Longhand::Filter,
    Longhand::TextWrapStyle,
    Longhand::TextIndent,
    Longhand::ScrollSnapType,
    Longhand::ScrollSnapAlign,
    Longhand::ScrollPaddingTop,
    Longhand::ScrollPaddingRight,
    Longhand::ScrollPaddingBottom,
    Longhand::ScrollPaddingLeft,
];

/// The longhand with index `i` (for iterating over all of them).
pub(crate) fn longhand_at(i: usize) -> Longhand {
    LONGHANDS[i]
}

#[cfg(test)]
mod inheritance_tests {
    use super::*;

    /// Every inherited longhand, set to something other than its initial
    /// value on a parent, reaches a child through `inherit_from`.
    #[test]
    fn inherit_from_covers_every_inherited_longhand() {
        let css = "color: red; -webkit-text-fill-color: blue; font-feature-settings: 'tnum'; \
                   text-underline-offset: 3px; font-size: 20px; font-family: Testface; \
                   font-weight: bold; font-style: italic; line-height: 3; text-align: right; \
                   white-space: pre; visibility: hidden; text-transform: uppercase; \
                   letter-spacing: 2px; word-spacing: 3px; overflow-wrap: anywhere; \
                   word-break: break-all; text-wrap: balance; text-indent: 5px; cursor: pointer; list-style-type: square; \
                   border-collapse: collapse; border-spacing: 4px; caption-side: bottom";
        let doc = luma_html::parse(&format!("<div style=\"{css}\"></div>"));
        let styles = crate::style_document(&doc, &[], crate::Viewport::default());
        let div = doc
            .descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.name == "div"))
            .unwrap();
        let parent = styles.get(div).unwrap();
        let child = ComputedStyle::inherit_from(parent);
        let initial = ComputedStyle::initial();
        for i in 0..Longhand::COUNT {
            let lh = longhand_at(i);
            if !lh.is_inherited() {
                continue;
            }
            assert!(
                !same_longhand(parent, &initial, lh),
                "{lh:?}: give it a non-initial value in this test"
            );
            assert!(
                same_longhand(&child, parent, lh),
                "{lh:?} is inherited but `inherit_from` doesn't copy it"
            );
        }
    }
}

#[cfg(test)]
mod restyle_inline_tests {
    use super::*;

    const VIEWPORT: Viewport = Viewport {
        width: 800.0,
        height: 600.0,
    };

    fn styled(html: &str, css: &str) -> (Document, StyleMap, NodeId) {
        let doc = luma_html::parse(html);
        let sheets = [luma_css::parse_stylesheet(css)];
        let styles = crate::style_document(&doc, &sheets, VIEWPORT);
        let id = doc
            .descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some("a")))
            .unwrap();
        (doc, styles, id)
    }

    /// Set `a`'s style attribute and try the fast path.
    fn change(html: &str, css: &str, to: &str) -> Option<Option<StyleChange>> {
        let (mut doc, mut styles, id) = styled(html, css);
        let old = doc.element(id).unwrap().attr("style").map(str::to_owned);
        doc.element_mut(id).unwrap().set_attr("style", to);
        let result = styles.restyle_inline(&doc, id, old.as_deref(), VIEWPORT);
        if let Some(Some(change)) = &result {
            // The result is what a full restyle gives.
            let full = crate::style_document(&doc, &[luma_css::parse_stylesheet(css)], VIEWPORT);
            assert_eq!(*change.new, *full.get(id).unwrap());
        }
        result
    }

    #[test]
    fn paint_only_inline_changes_take_the_fast_path() {
        let html =
            "<div id=a style='transform: translateX(1px); opacity: 0.5; width: 10px'>x</div>";
        let changed = change(
            html,
            "",
            "transform: translateX(30px) rotate(5deg); opacity: 0.25; width: 10px",
        );
        let change = changed.expect("fast").expect("a change");
        assert_eq!(change.new.opacity, 0.25);
        // Writing the same thing again changes nothing.
        assert!(matches!(
            super::restyle_inline_tests::change(
                html,
                "",
                "transform: translateX(1px); opacity: 0.5; width: 10px"
            ),
            Some(None)
        ));
    }

    #[test]
    fn anything_else_needs_a_full_restyle() {
        let html = "<div id=a style='transform: translateX(1px); width: 10px'>x</div>";
        // A layout property.
        assert!(change(html, "", "transform: translateX(1px); width: 20px").is_none());
        // A property that wasn't there before, or is gone now.
        assert!(
            change(
                html,
                "",
                "transform: translateX(1px); width: 10px; opacity: 0"
            )
            .is_none()
        );
        assert!(change(html, "", "width: 10px").is_none());
        // Values that depend on the element.
        assert!(change(html, "", "transform: translateX(2em); width: 10px").is_none());
        assert!(change(html, "", "transform: translateX(var(--x)); width: 10px").is_none());
        // A custom property (its users can be anywhere).
        let custom = "<div id=a style='--p: 1; transform: none'>x</div>";
        assert!(change(custom, "", "--p: 2; transform: none").is_none());
        // An `!important` rule that wins over the attribute.
        assert!(
            change(
                html,
                "#a { transform: none !important }",
                "transform: translateX(9px); width: 10px"
            )
            .is_none()
        );
    }
}
