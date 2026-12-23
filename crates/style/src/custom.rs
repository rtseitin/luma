//! Custom properties and `var()` substitution, per [CSS Custom Properties
//! for Cascading Variables 1][vars].
//!
//! A custom property's computed value is its token list with every `var()`
//! already substituted, or the *guaranteed-invalid* value (absent from the
//! map). Values are inherited by sharing: an element that declares no
//! custom property shares its parent's [`CustomProperties`] `Arc`, and one
//! that does stores only its own declarations on top of the parent's map.
//!
//! [vars]: https://www.w3.org/TR/css-variables-1/

use std::hash::{BuildHasherDefault, Hasher};

/// A hash map for custom properties. Styling hashes property names for
/// every element, and the standard library's hasher (which resists
/// crafted collisions at some cost per byte) was most of the time spent
/// on pages with many custom properties. A page that crafts collisions
/// here only slows itself.
pub(crate) type HashMap<K, V> = std::collections::HashMap<K, V, BuildHasherDefault<FastHasher>>;

/// A small multiplicative hasher (the "Fx" scheme), a word at a time.
#[derive(Default, Clone, Copy)]
pub(crate) struct FastHasher(u64);

impl FastHasher {
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for FastHasher {
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.add(u64::from_le_bytes(chunk.try_into().unwrap_or([0; 8])));
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let mut word = [0; 8];
            word[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(word));
        }
    }

    fn write_u8(&mut self, n: u8) {
        self.add(u64::from(n));
    }

    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }

    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}
use std::sync::{Arc, OnceLock};

use luma_css::{ComponentValue, Token};

/// A token list shared between elements.
pub type Tokens = Arc<[ComponentValue]>;

/// Longest substitution result, counted in component values (nested ones
/// included). Longer results are invalid, which stops exponential
/// `--a: var(--b) var(--b)` chains.
pub const MAX_SUBSTITUTION_LEN: usize = 65_536;

/// Deepest `var()` nesting (through fallbacks and through other custom
/// properties) that is followed.
pub const MAX_SUBSTITUTION_DEPTH: usize = 64;

/// How many layers a map may stack before it is flattened, which bounds
/// the cost of a lookup.
const MAX_LAYERS: usize = 8;

/// The computed custom properties of one element.
///
/// A map is a stack of layers: each element that declares custom
/// properties adds a layer with just those, over its parent's map. A
/// `None` entry shadows an inherited value with the guaranteed-invalid
/// value.
#[derive(Debug, Default)]
pub struct CustomProperties {
    parent: Option<Arc<CustomProperties>>,
    own: HashMap<Arc<str>, Option<Tokens>>,
    depth: usize,
    len: usize,
}

impl PartialEq for CustomProperties {
    fn eq(&self, other: &Self) -> bool {
        // Most elements share one map, and comparing the tokens is slow.
        std::ptr::eq(self, other)
            || (self.len == other.len && self.own == other.own && self.parent == other.parent)
    }
}

impl CustomProperties {
    /// The shared empty map, used by elements with no custom properties.
    pub fn empty() -> Arc<CustomProperties> {
        static EMPTY: OnceLock<Arc<CustomProperties>> = OnceLock::new();
        EMPTY.get_or_init(Arc::default).clone()
    }

    /// The value of `--name`, or `None` if it is undefined or invalid.
    pub fn get(&self, name: &str) -> Option<&Tokens> {
        let mut layer = self;
        loop {
            if let Some(v) = layer.own.get(name) {
                return v.as_ref();
            }
            layer = layer.parent.as_deref()?;
        }
    }

    /// Number of defined (valid) custom properties.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether no custom property is defined.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Every defined property, nearest layer winning.
    fn flattened(&self) -> HashMap<Arc<str>, Tokens> {
        let mut layers = Vec::new();
        let mut layer = Some(self);
        while let Some(l) = layer {
            layers.push(l);
            layer = l.parent.as_deref();
        }
        let mut out: HashMap<Arc<str>, Option<Tokens>> = HashMap::default();
        for l in layers.into_iter().rev() {
            for (k, v) in &l.own {
                out.insert(k.clone(), v.clone());
            }
        }
        out.into_iter().filter_map(|(k, v)| Some((k, v?))).collect()
    }

    /// A new map with `own` over `parent`.
    fn layered(parent: &Arc<CustomProperties>, own: HashMap<Arc<str>, Option<Tokens>>) -> Self {
        let mut len = parent.len;
        for (k, v) in &own {
            match (parent.get(k).is_some(), v.is_some()) {
                (false, true) => len += 1,
                (true, false) => len -= 1,
                _ => {}
            }
        }
        if parent.own.is_empty() && parent.parent.is_none() {
            return Self {
                parent: None,
                own,
                depth: 0,
                len,
            };
        }
        if parent.depth + 1 >= MAX_LAYERS {
            let mut flat: HashMap<Arc<str>, Option<Tokens>> = parent
                .flattened()
                .into_iter()
                .map(|(k, v)| (k, Some(v)))
                .collect();
            flat.extend(own);
            return Self {
                parent: None,
                own: flat,
                depth: 0,
                len,
            };
        }
        Self {
            parent: Some(parent.clone()),
            own,
            depth: parent.depth + 1,
            len,
        }
    }
}

/// A cascaded custom property value.
#[derive(Debug, Clone, PartialEq)]
pub enum CustomValue {
    /// Raw tokens, possibly containing `var()`.
    Tokens(Tokens),
    /// `inherit`, or `unset` (custom properties inherit).
    Inherit,
    /// `initial`: the guaranteed-invalid value.
    Initial,
}

impl CustomValue {
    /// Classify a declared value: a lone CSS-wide keyword, or tokens.
    pub fn parse(value: &[ComponentValue]) -> Self {
        if let [cv] = value
            && let Some(kw) = cv.as_ident()
        {
            match kw.to_ascii_lowercase().as_str() {
                "inherit" | "unset" => return Self::Inherit,
                "initial" => return Self::Initial,
                _ => {}
            }
        }
        Self::Tokens(value.into())
    }
}

/// A custom property declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomDecl {
    /// The name, including the leading `--`, case preserved.
    pub name: Arc<str>,
    /// The value.
    pub value: CustomValue,
}

/// Whether `value` contains a `var()` call at any depth.
pub fn contains_var(value: &[ComponentValue]) -> bool {
    value.iter().any(|cv| match cv {
        ComponentValue::Function { name, args } => {
            name.eq_ignore_ascii_case("var") || contains_var(args)
        }
        ComponentValue::Block { content, .. } => contains_var(content),
        ComponentValue::Token(_) => false,
    })
}

/// Compute an element's custom properties from the cascaded declarations
/// (`declared`, last wins) and the parent's computed map.
pub fn compute_custom(
    declared: &HashMap<Arc<str>, &CustomValue>,
    parent: &Arc<CustomProperties>,
) -> Arc<CustomProperties> {
    if declared.is_empty() {
        return parent.clone();
    }
    // Declarations that give every property the value the parent already
    // has change nothing, so the parent's map is this element's too. This
    // is the common case under a rule like `* { --x: 0 }` (utility CSS
    // frameworks declare dozens that way), where every element would
    // otherwise get its own layer.
    let same_as_parent = declared.iter().all(|(name, value)| match value {
        CustomValue::Inherit => true,
        CustomValue::Initial => parent.get(name).is_none(),
        CustomValue::Tokens(tokens) => parent.get(name).is_some_and(|inherited| {
            // A computed value has no `var()`, so sharing the allocation
            // means the declared value has none either.
            Arc::ptr_eq(inherited, tokens) || (inherited == tokens && !contains_var(tokens))
        }),
    });
    if same_as_parent {
        return parent.clone();
    }
    // Elements with the same parent and the same winning declarations
    // (siblings in a list, say) compute the same map: reuse it.
    let mut signature: Vec<(usize, usize)> = declared
        .iter()
        .map(|(name, value)| {
            (
                Arc::as_ptr(name).cast::<u8>() as usize,
                std::ptr::from_ref::<CustomValue>(value) as usize,
            )
        })
        .collect();
    signature.sort_unstable();
    let key = signature
        .iter()
        .fold(Arc::as_ptr(parent) as usize as u64, |h, (a, b)| {
            (h ^ (*a as u64))
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                .rotate_left(23)
                ^ (*b as u64)
        });
    let remembering = MEMO_ACTIVE.with(std::cell::Cell::get);
    let cached = MEMO.with(|memo| {
        memo.borrow()
            .get(&key)
            .filter(|_| remembering)
            .and_then(|entries| {
                entries
                    .iter()
                    .find(|e| Arc::ptr_eq(&e.parent, parent) && e.signature == signature)
                    .map(|e| e.computed.clone())
            })
    });
    if let Some(computed) = cached {
        return computed;
    }

    let mut resolver = Resolver {
        declared,
        parent,
        state: HashMap::default(),
    };
    resolver.mark_cycles();
    let names: Vec<Arc<str>> = declared.keys().cloned().collect();
    let mut own = HashMap::with_capacity_and_hasher(names.len(), Default::default());
    for name in names {
        let value = resolver.resolve(&name, 0);
        own.insert(name, value);
    }
    // Values that come out as the parent's (a `var()` of something
    // inherited, redeclared at every level) add no layer either.
    let unchanged = own
        .iter()
        .all(|(name, value)| match (value, parent.get(name)) {
            (None, None) => true,
            (Some(mine), Some(inherited)) => Arc::ptr_eq(mine, inherited) || mine == inherited,
            _ => false,
        });
    let computed = if unchanged {
        parent.clone()
    } else {
        Arc::new(CustomProperties::layered(parent, own))
    };
    MEMO.with(|memo| {
        if !remembering {
            return;
        }
        let mut memo = memo.borrow_mut();
        if memo.len() >= MEMO_LIMIT {
            memo.clear();
        }
        memo.entry(key).or_default().push(Memo {
            parent: parent.clone(),
            signature,
            computed: computed.clone(),
        });
    });
    computed
}

/// A remembered [`compute_custom`] result. Holding the parent keeps its
/// address from being reused while the entry lives.
struct Memo {
    parent: Arc<CustomProperties>,
    /// The declarations, as sorted (name, value) addresses.
    signature: Vec<(usize, usize)>,
    computed: Arc<CustomProperties>,
}

/// The most [`compute_custom`] results remembered at once.
const MEMO_LIMIT: usize = 16_384;

thread_local! {
    /// Results of [`compute_custom`] during one style pass. The
    /// signatures are addresses into the stylesheets being applied, so
    /// the memo must not outlive them: see [`RememberComputed`].
    static MEMO: std::cell::RefCell<HashMap<u64, Vec<Memo>>> =
        std::cell::RefCell::new(HashMap::default());
}

thread_local! {
    /// Whether a style pass is running, so results may be remembered.
    static MEMO_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Remembers [`compute_custom`] results for as long as it lives: one
/// style pass. The results refer to that pass's stylesheets by address,
/// so nothing is remembered outside one, and everything is forgotten
/// when it ends.
pub(crate) struct RememberComputed(());

impl RememberComputed {
    pub(crate) fn start() -> Self {
        MEMO.with(|memo| memo.borrow_mut().clear());
        MEMO_ACTIVE.with(|active| active.set(true));
        RememberComputed(())
    }
}

impl Drop for RememberComputed {
    fn drop(&mut self) {
        MEMO_ACTIVE.with(|active| active.set(false));
        MEMO.with(|memo| memo.borrow_mut().clear());
    }
}

#[derive(Clone)]
enum State {
    InProgress,
    Done(Option<Tokens>),
}

struct Resolver<'a> {
    declared: &'a HashMap<Arc<str>, &'a CustomValue>,
    parent: &'a Arc<CustomProperties>,
    state: HashMap<Arc<str>, State>,
}

impl Resolver<'_> {
    /// Find every declared property that is part of a dependency cycle
    /// (Tarjan's strongly connected components) and mark it invalid.
    /// References inside fallbacks count as dependencies.
    fn mark_cycles(&mut self) {
        let names: Vec<Arc<str>> = self.declared.keys().cloned().collect();
        let index_of: HashMap<&str, usize> =
            names.iter().enumerate().map(|(i, n)| (&**n, i)).collect();
        let edges: Vec<Vec<usize>> = names
            .iter()
            .map(|n| match self.declared[n] {
                CustomValue::Tokens(t) => {
                    let mut refs = Vec::new();
                    collect_refs(t, &mut refs);
                    refs.iter()
                        .filter_map(|r| index_of.get(r).copied())
                        .collect()
                }
                _ => Vec::new(),
            })
            .collect();

        // Iterative Tarjan, so deep chains cannot overflow the stack.
        let n = names.len();
        let mut index = vec![usize::MAX; n];
        let mut low = vec![0; n];
        let mut on_stack = vec![false; n];
        let mut stack = Vec::new();
        let mut next = 0;
        for start in 0..n {
            if index[start] != usize::MAX {
                continue;
            }
            let mut work = vec![(start, 0usize)];
            index[start] = next;
            low[start] = next;
            next += 1;
            stack.push(start);
            on_stack[start] = true;
            while let Some(&mut (v, ref mut ei)) = work.last_mut() {
                if let Some(&w) = edges[v].get(*ei) {
                    *ei += 1;
                    if index[w] == usize::MAX {
                        index[w] = next;
                        low[w] = next;
                        next += 1;
                        stack.push(w);
                        on_stack[w] = true;
                        work.push((w, 0));
                    } else if on_stack[w] {
                        low[v] = low[v].min(index[w]);
                    }
                    continue;
                }
                work.pop();
                if let Some(&(u, _)) = work.last() {
                    low[u] = low[u].min(low[v]);
                }
                if low[v] == index[v] {
                    let mut component = Vec::new();
                    while let Some(w) = stack.pop() {
                        on_stack[w] = false;
                        component.push(w);
                        if w == v {
                            break;
                        }
                    }
                    let cyclic = component.len() > 1 || edges[v].contains(&v);
                    if cyclic {
                        for w in component {
                            self.state.insert(names[w].clone(), State::Done(None));
                        }
                    }
                }
            }
        }
    }

    /// The computed value of a declared property.
    fn resolve(&mut self, name: &Arc<str>, depth: usize) -> Option<Tokens> {
        match self.state.get(name) {
            Some(State::Done(v)) => return v.clone(),
            // Cycles were removed up front; this only guards against bugs.
            Some(State::InProgress) => return None,
            None => {}
        }
        let value = match self.declared[name] {
            CustomValue::Inherit => self.parent.get(name).cloned(),
            CustomValue::Initial => None,
            CustomValue::Tokens(tokens) if !contains_var(tokens) => Some(tokens.clone()),
            CustomValue::Tokens(tokens) => {
                if depth > MAX_SUBSTITUTION_DEPTH {
                    None
                } else {
                    self.state.insert(name.clone(), State::InProgress);
                    let tokens = tokens.clone();
                    let mut lookup = |n: &str, d: usize| -> Option<Tokens> {
                        if let Some((key, _)) = self.declared.get_key_value(n) {
                            let key = key.clone();
                            self.resolve(&key, d)
                        } else {
                            self.parent.get(n).cloned()
                        }
                    };
                    substitute(&tokens, &mut lookup, depth + 1).map(Tokens::from)
                }
            }
        };
        self.state.insert(name.clone(), State::Done(value.clone()));
        value
    }
}

/// Names referenced by `var()` anywhere in `value`, fallbacks included.
fn collect_refs<'v>(value: &'v [ComponentValue], out: &mut Vec<&'v str>) {
    for cv in value {
        match cv {
            ComponentValue::Function { name, args } => {
                if name.eq_ignore_ascii_case("var")
                    && let Some(n) = args
                        .iter()
                        .find(|a| !a.is_whitespace())
                        .and_then(|a| a.as_ident())
                {
                    out.push(n);
                }
                collect_refs(args, out);
            }
            ComponentValue::Block { content, .. } => collect_refs(content, out),
            ComponentValue::Token(_) => {}
        }
    }
}

/// Number of component values in `value`, counting nested ones.
fn weight(value: &[ComponentValue]) -> usize {
    value
        .iter()
        .map(|cv| match cv {
            ComponentValue::Function { args, .. } => 1 + weight(args),
            ComponentValue::Block { content, .. } => 1 + weight(content),
            ComponentValue::Token(_) => 1,
        })
        .sum()
}

/// Replace every `var()` in `value`. `lookup(name, depth)` gives the
/// computed value of a custom property. Returns `None` if a reference is
/// invalid with no fallback, or the result is too long or too deep.
pub fn substitute(
    value: &[ComponentValue],
    lookup: &mut dyn FnMut(&str, usize) -> Option<Tokens>,
    depth: usize,
) -> Option<Vec<ComponentValue>> {
    let mut out = Vec::with_capacity(value.len());
    let mut len = 0;
    substitute_into(value, lookup, depth, &mut out, &mut len)?;
    Some(out)
}

fn substitute_into(
    value: &[ComponentValue],
    lookup: &mut dyn FnMut(&str, usize) -> Option<Tokens>,
    depth: usize,
    out: &mut Vec<ComponentValue>,
    len: &mut usize,
) -> Option<()> {
    if depth > MAX_SUBSTITUTION_DEPTH {
        return None;
    }
    for cv in value {
        match cv {
            ComponentValue::Function { name, args } if name.eq_ignore_ascii_case("var") => {
                let (var_name, fallback) = parse_var_args(args)?;
                if let Some(tokens) = lookup(var_name, depth) {
                    *len += weight(&tokens);
                    if *len > MAX_SUBSTITUTION_LEN {
                        return None;
                    }
                    out.extend(tokens.iter().cloned());
                } else {
                    substitute_into(fallback?, lookup, depth + 1, out, len)?;
                }
            }
            ComponentValue::Function { name, args } => {
                let mut inner = Vec::with_capacity(args.len());
                substitute_into(args, lookup, depth, &mut inner, len)?;
                *len += 1;
                out.push(ComponentValue::Function {
                    name: name.clone(),
                    args: inner,
                });
            }
            ComponentValue::Block { kind, content } => {
                let mut inner = Vec::with_capacity(content.len());
                substitute_into(content, lookup, depth, &mut inner, len)?;
                *len += 1;
                out.push(ComponentValue::Block {
                    kind: *kind,
                    content: inner,
                });
            }
            ComponentValue::Token(_) => {
                *len += 1;
                out.push(cv.clone());
            }
        }
        if *len > MAX_SUBSTITUTION_LEN {
            return None;
        }
    }
    Some(())
}

/// Split `var()` arguments into the property name and the fallback (all
/// tokens after the first comma, which may itself contain commas).
/// `None` if the first argument is not a custom property name.
fn parse_var_args(args: &[ComponentValue]) -> Option<(&str, Option<&[ComponentValue]>)> {
    let mut i = 0;
    while args.get(i).is_some_and(ComponentValue::is_whitespace) {
        i += 1;
    }
    let name = args.get(i)?.as_ident().filter(|n| n.starts_with("--"))?;
    i += 1;
    while args.get(i).is_some_and(ComponentValue::is_whitespace) {
        i += 1;
    }
    match args.get(i) {
        None => Some((name, None)),
        Some(ComponentValue::Token(Token::Comma)) => Some((name, Some(&args[i + 1..]))),
        Some(_) => None,
    }
}

#[cfg(test)]
mod same_as_parent_tests {
    use super::*;

    #[test]
    fn redeclaring_the_inherited_value_shares_the_parents_map() {
        let parse = |css: &str| CustomValue::parse(&luma_css::parse_declaration_list(css)[0].value);
        let (zero, one, refers) = (parse("--x: 0"), parse("--x: 1"), parse("--x: var(--y)"));
        let name: Arc<str> = Arc::from("--x");
        let declared = |value| -> HashMap<Arc<str>, &CustomValue> {
            [(name.clone(), value)].into_iter().collect()
        };
        let root = compute_custom(&declared(&zero), &CustomProperties::empty());
        // The same value again: no new map.
        let same = compute_custom(&declared(&zero), &root);
        assert!(Arc::ptr_eq(&same, &root));
        assert!(Arc::ptr_eq(
            &compute_custom(&declared(&CustomValue::Inherit), &root),
            &root
        ));
        // A different value, or one that depends on something, is its own.
        let other = compute_custom(&declared(&one), &root);
        assert!(!Arc::ptr_eq(&other, &root));
        assert_ne!(other.get("--x"), root.get("--x"));
        assert!(!Arc::ptr_eq(
            &compute_custom(&declared(&refers), &root),
            &root
        ));
        assert!(!Arc::ptr_eq(
            &compute_custom(&declared(&CustomValue::Initial), &root),
            &root
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(src: &str) -> Tokens {
        let d = luma_css::parse_declaration_list(&format!("--x: {src}"));
        d.into_iter()
            .next()
            .map(|d| d.value)
            .unwrap_or_default()
            .into()
    }

    fn css(t: &[ComponentValue]) -> String {
        let mut s = String::new();
        for cv in t {
            cv.to_css(&mut s);
        }
        s
    }

    fn compute(decls: &[(&str, &str)], parent: &Arc<CustomProperties>) -> Arc<CustomProperties> {
        let values: Vec<(Arc<str>, CustomValue)> = decls
            .iter()
            .map(|(n, v)| (Arc::from(*n), CustomValue::parse(&tokens(v))))
            .collect();
        let declared: HashMap<Arc<str>, &CustomValue> =
            values.iter().map(|(n, v)| (n.clone(), v)).collect();
        compute_custom(&declared, parent)
    }

    fn get(map: &CustomProperties, name: &str) -> Option<String> {
        map.get(name).map(|t| css(t))
    }

    #[test]
    fn plain_values_and_references() {
        let m = compute(
            &[
                ("--a", "1px"),
                ("--b", "var(--a) 2px"),
                ("--c", "var(--zz, var(--a))"),
            ],
            &CustomProperties::empty(),
        );
        assert_eq!(get(&m, "--a").as_deref(), Some("1px"));
        assert_eq!(get(&m, "--b").as_deref(), Some("1px 2px"));
        assert_eq!(get(&m, "--c").as_deref(), Some(" 1px"), "nested fallback");
        assert_eq!(m.len(), 3);
    }

    #[test]
    fn fallback_may_contain_commas() {
        let m = compute(&[("--f", "var(--nope, a, b)")], &CustomProperties::empty());
        assert_eq!(get(&m, "--f").as_deref(), Some(" a, b"));
    }

    #[test]
    fn cycles_and_references_to_cycles() {
        let m = compute(
            &[
                ("--a", "var(--b)"),
                ("--b", "var(--a)"),
                ("--self", "var(--self)"),
                ("--c", "var(--a, fine)"),
                ("--d", "var(--a)"),
            ],
            &CustomProperties::empty(),
        );
        assert_eq!(get(&m, "--a"), None);
        assert_eq!(get(&m, "--b"), None);
        assert_eq!(get(&m, "--self"), None);
        assert_eq!(get(&m, "--c").as_deref(), Some(" fine"));
        assert_eq!(get(&m, "--d"), None);
    }

    #[test]
    fn layering_shares_and_shadows() {
        let root = compute(&[("--a", "1"), ("--b", "2")], &CustomProperties::empty());
        let child = compute(&[], &root);
        assert!(Arc::ptr_eq(&root, &child), "no declarations: shared");
        let child = compute(&[("--a", "initial"), ("--c", "var(--b)")], &root);
        assert_eq!(get(&child, "--a"), None, "initial shadows");
        assert_eq!(get(&child, "--b").as_deref(), Some("2"));
        assert_eq!(get(&child, "--c").as_deref(), Some("2"));
        assert_eq!(child.len(), 2);
        let grandchild = compute(&[("--a", "inherit")], &child);
        assert_eq!(get(&grandchild, "--a"), None);
    }

    #[test]
    fn deep_layer_stacks_are_flattened() {
        let mut map = CustomProperties::empty();
        for i in 0..50 {
            map = compute(&[(&format!("--p{i}"), "1")], &map);
            assert!(map.depth < MAX_LAYERS);
        }
        assert_eq!(map.len(), 50);
        assert_eq!(map.flattened().len(), 50);
        assert_eq!(get(&map, "--p0").as_deref(), Some("1"));
    }

    #[test]
    fn exponential_growth_is_capped() {
        let names: Vec<String> = (0..40).map(|i| format!("--v{i}")).collect();
        let mut decls: Vec<(String, String)> = (0..39)
            .map(|i| (names[i].clone(), format!("var({0}) var({0})", names[i + 1])))
            .collect();
        decls.push((names[39].clone(), "x".into()));
        let refs: Vec<(&str, &str)> = decls
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        let m = compute(&refs, &CustomProperties::empty());
        assert_eq!(get(&m, "--v0"), None, "too long");
        assert!(get(&m, "--v35").is_some(), "short enough");
    }

    #[test]
    fn invalid_var_syntax() {
        let m = compute(
            &[("--a", "var(a)"), ("--b", "var()"), ("--c", "var(--x y)")],
            &CustomProperties::empty(),
        );
        assert!(m.is_empty());
    }

    #[test]
    fn names_are_case_sensitive() {
        let m = compute(
            &[("--A", "1"), ("--b", "var(--a, no)")],
            &CustomProperties::empty(),
        );
        assert_eq!(get(&m, "--A").as_deref(), Some("1"));
        assert_eq!(get(&m, "--a"), None);
        assert_eq!(get(&m, "--b").as_deref(), Some(" no"));
    }
}
