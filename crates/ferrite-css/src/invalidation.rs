//! Style invalidation maps: which elements need restyling after a DOM
//! change, computed from every selector in the cascade.
//!
//! Each dependency a selector has (an id, a class, an attribute name, an
//! [`ElementState`] bit, a structural pseudo-class or sibling combinator)
//! is recorded with a [`Scope`]: where the elements whose matching depends
//! on it sit relative to the element that changed. In
//! `.a > .b + .c { … }`, `.c` is the subject (`SELF`), `.b` is a previous
//! sibling of the subject (a change on `.b` affects later `SIBLINGS`), and
//! `.a` is an ancestor (`DESCENDANTS`). Selectors nested in `:is()`,
//! `:not()`, `:where()` and `:nth-child(… of S)` compose their scope with
//! the enclosing compound's.
//!
//! Dependencies inside `:has()` are kept apart: a change on element E can
//! change `:has()` for E's ancestors and for the previous siblings of E
//! and of its ancestors (the possible anchors), and each such anchor is
//! invalidated with the scope of the `:has()` compound in its selector.
//!
//! The scopes are unions over all selectors, so invalidation is
//! conservative (never misses an element) and cheap to look up.

use std::collections::HashMap;

use ferrite_dom::{Atom, Document, ElementState, NodeFlags, NodeId, atoms};

use crate::matching::{MatchCaches, MatchingContext, matches_compound};
use crate::selectors::{Combinator, ComplexSelector, Compound, PseudoClass, Simple};

/// The state bits of the user-action and element-state pseudo-classes
/// whose dependencies are checked per compound.
fn user_state_mask(pc: PseudoClass) -> Option<ElementState> {
    Some(match pc {
        PseudoClass::Hover => ElementState::HOVER,
        PseudoClass::Active => ElementState::ACTIVE,
        PseudoClass::Focus => ElementState::FOCUS,
        PseudoClass::FocusVisible => ElementState::FOCUS_VISIBLE,
        PseudoClass::FocusWithin => ElementState::FOCUS_WITHIN | ElementState::FOCUS,
        PseudoClass::Target => ElementState::TARGET,
        PseudoClass::Autofill => ElementState::AUTOFILL,
        PseudoClass::UserValid => ElementState::USER_VALID,
        PseudoClass::UserInvalid => ElementState::USER_INVALID,
        PseudoClass::Modal => ElementState::MODAL,
        PseudoClass::PopoverOpen => ElementState::POPOVER_OPEN,
        _ => return None,
    })
}

/// Where dependent elements are, relative to the changed element.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Scope(pub u8);

impl Scope {
    pub const NONE: Scope = Scope(0);
    /// The element itself.
    pub const SELF: Scope = Scope(1);
    /// Its strict descendants.
    pub const DESCENDANTS: Scope = Scope(2);
    /// Its later siblings.
    pub const SIBLINGS: Scope = Scope(4);
    /// Its later siblings and their descendants.
    pub const SIBLING_DESCENDANTS: Scope = Scope(8);
    /// Its ancestors.
    pub const ANCESTORS: Scope = Scope(16);
    /// The subtree of its nearest form, select, datalist or fieldset (or
    /// the whole document): form-group pseudo-classes (`:checked` on
    /// options, `:default`, radio `:indeterminate`).
    pub const FORM_SUBTREE: Scope = Scope(32);

    #[inline]
    pub fn contains(self, o: Scope) -> bool {
        self.0 & o.0 == o.0
    }
    #[inline]
    pub fn intersects(self, o: Scope) -> bool {
        self.0 & o.0 != 0
    }
    #[inline]
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for Scope {
    type Output = Scope;
    fn bitor(self, o: Scope) -> Scope {
        Scope(self.0 | o.0)
    }
}

impl std::ops::BitOrAssign for Scope {
    fn bitor_assign(&mut self, o: Scope) {
        self.0 |= o.0;
    }
}

/// Alias usable where `PseudoClass::*` shadows `Scope`.
type Sc = Scope;

/// Position of a compound after crossing `comb` to its left, given the
/// position of the compound on its right.
fn cross(pos: Scope, comb: Combinator) -> Scope {
    match comb {
        Combinator::Child | Combinator::Descendant => Scope::DESCENDANTS,
        Combinator::NextSibling | Combinator::LaterSibling => {
            if pos == Scope::SELF || pos == Scope::SIBLINGS {
                Scope::SIBLINGS
            } else {
                Scope::SIBLING_DESCENDANTS
            }
        }
    }
}

/// Compose an inner position (relative to a nested selector's subject)
/// with the enclosing compound's scope.
fn compose(inner: Scope, outer: Scope) -> Scope {
    let mut r = Scope::NONE;
    for bit in [
        Scope::SELF,
        Scope::DESCENDANTS,
        Scope::SIBLINGS,
        Scope::SIBLING_DESCENDANTS,
        Scope::ANCESTORS,
        Scope::FORM_SUBTREE,
    ] {
        if !outer.contains(bit) {
            continue;
        }
        r |= if inner == Scope::SELF {
            bit
        } else if bit == Scope::ANCESTORS || bit == Scope::FORM_SUBTREE {
            // Conservative: the dependency is somewhere around elements
            // that themselves need a wide invalidation.
            bit | Scope::DESCENDANTS
        } else if inner == Scope::DESCENDANTS {
            Scope::DESCENDANTS
        } else if inner == Scope::SIBLINGS {
            if bit == Scope::SELF || bit == Scope::SIBLINGS {
                Scope::SIBLINGS
            } else {
                Scope::SIBLING_DESCENDANTS
            }
        } else {
            Scope::SIBLING_DESCENDANTS
        };
    }
    r
}

/// The dependency maps for one target (direct, or through `:has()`).
#[derive(Debug, Default)]
struct DepMap {
    ids: HashMap<Atom, Scope>,
    classes: HashMap<Atom, Scope>,
    /// ASCII-lowercased attribute local names.
    attrs: HashMap<Atom, Scope>,
    /// Indexed by [`ElementState`] bit.
    states: [Scope; 32],
    /// Child-list changes (structural pseudo-classes, sibling combinators).
    structural: Scope,
}

impl DepMap {
    fn add(map: &mut HashMap<Atom, Scope>, key: Atom, scope: Scope) {
        *map.entry(key).or_default() |= scope;
    }

    fn state(&mut self, s: ElementState, scope: Scope) {
        for (i, slot) in self.states.iter_mut().enumerate() {
            if s.0 & (1 << i) != 0 {
                *slot |= scope;
            }
        }
    }

    fn attr(&mut self, name: &Atom, scope: Scope) {
        Self::add(&mut self.attrs, name.clone(), scope);
    }

    fn state_scope(&self, changed: ElementState) -> Scope {
        let mut r = Scope::NONE;
        for (i, s) in self.states.iter().enumerate() {
            if changed.0 & (1 << i) != 0 {
                r |= *s;
            }
        }
        r
    }
}

/// A dependency on user-action/element state bits, kept with its compound
/// so a state change only invalidates when the element can match the rest
/// of the compound (with its old or new state): hovering an element that
/// no `X:hover` rule can select restyles nothing.
#[derive(Debug)]
struct StateDep {
    mask: ElementState,
    compound: Compound,
    scope: Scope,
}

/// Invalidation maps built from every selector of a cascade.
#[derive(Debug, Default)]
pub struct InvalidationMap {
    direct: DepMap,
    has: DepMap,
    has_any: bool,
    state_deps: Vec<StateDep>,
    /// Union of every state mask in `state_deps`.
    state_dep_mask: ElementState,
}

fn atom(s: &str) -> Atom {
    Atom::from(s)
}

impl InvalidationMap {
    /// Record the dependencies of `sel`.
    pub fn add_selector(&mut self, sel: &ComplexSelector, quirks: bool) {
        self.walk(sel, Scope::SELF, None, quirks);
    }

    /// Whether some selector uses `:has()`.
    pub fn has_has(&self) -> bool {
        self.has_any
    }

    /// Whether some selector mentions the id `id` (ASCII-lowercased in
    /// quirks mode), anywhere, including inside `:is()`/`:has()`.
    pub fn references_id(&self, id: &Atom, quirks: bool) -> bool {
        let key = if quirks {
            crate::cascade::lower_atom(id)
        } else {
            id.clone()
        };
        self.direct.ids.contains_key(&key) || self.has.ids.contains_key(&key)
    }

    fn walk(&mut self, sel: &ComplexSelector, outer: Scope, has: Option<Scope>, quirks: bool) {
        let mut pos = Scope::SELF;
        for (k, compound) in sel.compounds.iter().enumerate() {
            if k > 0
                && let Some(comb) = sel.compounds.get(k - 1).and_then(|c| c.combinator)
            {
                pos = cross(pos, comb);
            }
            let scope = compose(pos, outer);
            if compound.combinator.is_some_and(Combinator::is_sibling) {
                self.target(has).structural |= scope;
            }
            for s in compound.simples.iter() {
                self.simple(s, scope, has, quirks, compound);
            }
        }
    }

    fn target(&mut self, has: Option<Scope>) -> &mut DepMap {
        if has.is_some() {
            &mut self.has
        } else {
            &mut self.direct
        }
    }

    fn simple(
        &mut self,
        s: &Simple,
        scope: Scope,
        has: Option<Scope>,
        quirks: bool,
        compound: &Compound,
    ) {
        // Inside :has(), every dependency invalidates the anchors with the
        // :has() compound's scope.
        let eff = has.unwrap_or(scope);
        let fold = |a: &Atom| {
            if quirks {
                Atom::from_ascii_lowercase(a)
            } else {
                a.clone()
            }
        };
        match s {
            Simple::Id(a) => DepMap::add(&mut self.target(has).ids, fold(a), eff),
            Simple::Class(a) => DepMap::add(&mut self.target(has).classes, fold(a), eff),
            Simple::Attr(a) => self.target(has).attr(&a.lower, eff),
            Simple::PseudoClass(pc) => {
                if has.is_none()
                    && let Some(mask) = user_state_mask(*pc)
                {
                    self.state_dep_mask = self.state_dep_mask | mask;
                    self.state_deps.push(StateDep {
                        mask,
                        compound: compound.clone(),
                        scope,
                    });
                } else {
                    self.pseudo_class(*pc, eff, has);
                }
            }
            Simple::Nth(nth) => {
                self.target(has).structural |= eff;
                if let Some(of) = &nth.of {
                    for inner in of.iter() {
                        self.walk(inner, scope, has, quirks);
                    }
                }
            }
            Simple::Is(_, list) | Simple::Not(list) => {
                for inner in list.iter() {
                    self.walk(inner, scope, has, quirks);
                }
            }
            Simple::Has(list) => {
                self.has_any = true;
                for rel in list.iter() {
                    self.walk(rel, Scope::SELF, Some(has.unwrap_or(scope)), quirks);
                }
            }
            Simple::Lang(_) => {
                let t = self.target(has);
                t.attr(&atoms::LANG, eff | Scope::DESCENDANTS);
            }
            Simple::Dir(_) => {
                let t = self.target(has);
                t.attr(&atoms::DIR, eff | Scope::DESCENDANTS | Scope::ANCESTORS);
                t.attr(&atoms::TYPE, eff);
                t.attr(&atoms::VALUE, eff | Scope::ANCESTORS);
                t.structural |= eff | Scope::ANCESTORS;
            }
            Simple::LocalName { .. }
            | Simple::Namespace(_)
            | Simple::RelativeAnchor
            | Simple::Never(_) => {}
        }
    }

    fn pseudo_class(&mut self, pc: PseudoClass, scope: Scope, has: Option<Scope>) {
        use PseudoClass::*;
        let t = self.target(has);
        let form = scope | Sc::FORM_SUBTREE;
        match pc {
            Hover => t.state(ElementState::HOVER, scope),
            Active => t.state(ElementState::ACTIVE, scope),
            Focus => t.state(ElementState::FOCUS, scope),
            FocusVisible => t.state(ElementState::FOCUS_VISIBLE, scope),
            FocusWithin => t.state(ElementState::FOCUS_WITHIN | ElementState::FOCUS, scope),
            Target => t.state(ElementState::TARGET, scope),
            Autofill => t.state(ElementState::AUTOFILL, scope),
            UserValid => t.state(ElementState::USER_VALID, scope),
            UserInvalid => t.state(ElementState::USER_INVALID, scope),
            Modal => t.state(ElementState::MODAL, scope),
            PopoverOpen => t.state(ElementState::POPOVER_OPEN, scope),
            Open => {
                t.state(ElementState::OPEN, scope);
                t.attr(&atoms::OPEN, scope);
            }
            Empty | FirstChild | LastChild | OnlyChild | FirstOfType | LastOfType | OnlyOfType => {
                t.structural |= scope
            }
            AnyLink | Link => t.attr(&atoms::HREF, scope),
            Checked => {
                t.state(ElementState::CHECKED, scope);
                for a in [
                    atoms::CHECKED,
                    atoms::SELECTED,
                    atoms::TYPE,
                    atoms::MULTIPLE,
                    atoms::SIZE,
                    atoms::DISABLED,
                ] {
                    t.attr(&a, form);
                }
                t.structural |= form;
            }
            Default => {
                for a in [atoms::CHECKED, atoms::SELECTED, atoms::TYPE] {
                    t.attr(&a, form);
                }
                t.attr(&atom("form"), form);
                t.structural |= form;
            }
            Indeterminate => {
                t.state(ElementState::INDETERMINATE | ElementState::CHECKED, form);
                for a in [atoms::TYPE, atoms::NAME, atoms::CHECKED, atoms::VALUE] {
                    t.attr(&a, form);
                }
                t.attr(&atom("form"), form);
                t.structural |= form;
            }
            Enabled | Disabled => {
                t.attr(&atoms::DISABLED, scope | Sc::DESCENDANTS);
                t.structural |= scope | Sc::DESCENDANTS;
            }
            ReadOnly | ReadWrite => {
                for a in [
                    atoms::READONLY,
                    atoms::DISABLED,
                    atoms::TYPE,
                    atoms::CONTENTEDITABLE,
                ] {
                    t.attr(&a, scope | Sc::DESCENDANTS);
                }
            }
            PlaceholderShown => {
                t.state(
                    ElementState::PLACEHOLDER_SHOWN | ElementState::DIRTY_VALUE,
                    scope,
                );
                for a in [atoms::PLACEHOLDER, atoms::VALUE, atoms::TYPE] {
                    t.attr(&a, scope);
                }
                t.structural |= scope;
            }
            Valid | Invalid | InRange | OutOfRange => {
                let wide = form | Sc::ANCESTORS;
                t.state(ElementState::DIRTY_VALUE | ElementState::CHECKED, wide);
                for a in [
                    atoms::REQUIRED,
                    atoms::VALUE,
                    atoms::MIN,
                    atoms::MAX,
                    atoms::TYPE,
                    atoms::CHECKED,
                    atoms::SELECTED,
                    atoms::DISABLED,
                    atoms::READONLY,
                    atoms::NAME,
                ] {
                    t.attr(&a, wide);
                }
                t.structural |= wide;
            }
            Required | Optional => {
                t.attr(&atoms::REQUIRED, scope);
                t.attr(&atoms::TYPE, scope);
            }
            Muted => t.attr(&atom("muted"), scope),
            Root
            | PseudoClass::Scope
            | Defined
            | Visited
            | Fullscreen
            | PictureInPicture
            | Playing
            | Paused
            | Seeking
            | Buffering
            | Stalled
            | VolumeLocked
            | Host => {}
        }
    }

    /// Scopes (direct, `:has()`) for a state change of `element` from
    /// `old` to `new` (the document already holds `new`).
    pub fn state_change(
        &self,
        doc: &Document,
        element: NodeId,
        old: ElementState,
        new: ElementState,
    ) -> (Scope, Scope) {
        let changed = old ^ new;
        let mut direct = self.direct.state_scope(changed);
        if self.state_dep_mask.intersects(changed) {
            let mut caches = MatchCaches::new();
            let mut cx = MatchingContext::new(doc, &mut caches);
            for dep in &self.state_deps {
                if !dep.mask.intersects(changed) || direct.contains(dep.scope) {
                    continue;
                }
                cx.state_override = Some((element, old));
                let was = matches_compound(&dep.compound, element, &mut cx);
                cx.state_override = None;
                if was || matches_compound(&dep.compound, element, &mut cx) {
                    direct |= dep.scope;
                }
            }
        }
        (direct, self.has.state_scope(changed))
    }

    /// Scopes for an attribute change. `class` and `id` changes look up
    /// only the names that changed.
    pub fn attribute_change(
        &self,
        local_name: &Atom,
        old: Option<&str>,
        new: Option<&str>,
        quirks: bool,
    ) -> (Scope, Scope) {
        let lower = Atom::from_ascii_lowercase(local_name);
        let mut direct = self.direct.attrs.get(&lower).copied().unwrap_or_default();
        let mut has = self.has.attrs.get(&lower).copied().unwrap_or_default();
        let fold = |s: &str| {
            if quirks {
                Atom::from_ascii_lowercase(s)
            } else {
                Atom::from(s)
            }
        };
        if lower == atoms::CLASS {
            let split = |v: Option<&str>| -> Vec<Atom> {
                v.map(|v| {
                    v.split(|c: char| c.is_ascii_whitespace())
                        .filter(|s| !s.is_empty())
                        .map(fold)
                        .collect()
                })
                .unwrap_or_default()
            };
            let (o, n) = (split(old), split(new));
            let mut changed: Vec<&Atom> = o.iter().filter(|c| !n.contains(c)).collect();
            changed.extend(n.iter().filter(|c| !o.contains(c)));
            if o.len() + n.len() > 64 {
                // Large lists: the quadratic diff is not worth it; take
                // every class as changed.
                changed = o.iter().chain(n.iter()).collect();
            }
            for c in changed {
                direct |= self.direct.classes.get(c).copied().unwrap_or_default();
                has |= self.has.classes.get(c).copied().unwrap_or_default();
            }
        } else if lower == atoms::ID {
            for v in [old, new].into_iter().flatten().filter(|v| !v.is_empty()) {
                let k = fold(v);
                direct |= self.direct.ids.get(&k).copied().unwrap_or_default();
                has |= self.has.ids.get(&k).copied().unwrap_or_default();
            }
        }
        (direct, has)
    }

    /// Scopes (direct, `:has()`) applied to each child after a child-list
    /// change.
    pub fn children_change(&self) -> (Scope, Scope) {
        let has = if self.has_any {
            self.has.structural | Scope::SELF
        } else {
            Scope::NONE
        };
        (self.direct.structural, has)
    }
}

fn mark(doc: &mut Document, n: NodeId) {
    let node = doc.node(n);
    if node.is_element() && !node.flags.contains(NodeFlags::STYLE_DIRTY) {
        doc.mark_dirty(n, NodeFlags::STYLE_DIRTY);
    }
}

fn mark_subtree(doc: &mut Document, root: NodeId, inclusive: bool) {
    let ids: Vec<NodeId> = doc
        .descendants(root)
        .skip(usize::from(!inclusive))
        .filter(|&n| doc.is_element(n))
        .collect();
    for n in ids {
        mark(doc, n);
    }
}

fn next_element_sibling(doc: &Document, e: NodeId) -> Option<NodeId> {
    let mut cur = doc.next_sibling(e);
    while let Some(c) = cur {
        if doc.is_element(c) {
            return Some(c);
        }
        cur = doc.next_sibling(c);
    }
    None
}

/// Mark the elements `scope` designates relative to `e` as style-dirty.
pub fn apply(doc: &mut Document, e: NodeId, scope: Scope) {
    if scope.is_empty() {
        return;
    }
    if scope.contains(Scope::FORM_SUBTREE) {
        let root = doc
            .ancestors(e)
            .find(|&a| {
                doc.element(a).is_some_and(|d| {
                    d.name.ns == ferrite_dom::Namespace::Html
                        && [atoms::FORM, atoms::SELECT, atoms::DATALIST, atoms::FIELDSET]
                            .contains(&d.name.local)
                })
            })
            .unwrap_or_else(|| doc.root());
        mark_subtree(doc, root, true);
    }
    if scope.contains(Scope::SELF) {
        mark(doc, e);
    }
    if scope.contains(Scope::DESCENDANTS) {
        mark_subtree(doc, e, false);
    }
    if scope.intersects(Scope::SIBLINGS | Scope::SIBLING_DESCENDANTS) {
        let mut s = next_element_sibling(doc, e);
        while let Some(x) = s {
            if scope.contains(Scope::SIBLING_DESCENDANTS) {
                mark_subtree(doc, x, true);
            } else {
                mark(doc, x);
            }
            s = next_element_sibling(doc, x);
        }
    }
    if scope.contains(Scope::ANCESTORS) {
        let ids: Vec<NodeId> = doc.ancestors(e).skip(1).collect();
        for a in ids {
            mark(doc, a);
        }
    }
}

/// Invalidate the possible `:has()` anchors of a change at `e`: its
/// ancestors, and the previous siblings of `e` and of its ancestors.
pub fn apply_has(doc: &mut Document, e: NodeId, scope: Scope) {
    if scope.is_empty() {
        return;
    }
    let chain: Vec<NodeId> = doc.ancestors(e).collect();
    let mut anchors: Vec<NodeId> = Vec::new();
    for (i, &n) in chain.iter().enumerate() {
        if i > 0 && doc.is_element(n) {
            anchors.push(n);
        }
        let mut p = doc.prev_sibling(n);
        while let Some(s) = p {
            if doc.is_element(s) {
                anchors.push(s);
            }
            p = doc.prev_sibling(s);
        }
    }
    for a in anchors {
        apply(doc, a, scope);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selectors::SelectorList;

    fn map(css: &str) -> InvalidationMap {
        let mut m = InvalidationMap::default();
        for s in SelectorList::parse(css).unwrap().iter() {
            m.add_selector(s, false);
        }
        m
    }

    fn class_scope(m: &InvalidationMap, c: &str) -> (Scope, Scope) {
        m.attribute_change(&atoms::CLASS, None, Some(c), false)
    }

    #[test]
    fn positions() {
        let m = map(".a > .b + .c, .d .e, :is(.f .g) + .h, .i:hover, :not(.j) ~ .k .l");
        assert_eq!(class_scope(&m, "c").0, Scope::SELF);
        assert_eq!(class_scope(&m, "b").0, Scope::SIBLINGS);
        assert_eq!(class_scope(&m, "a").0, Scope::DESCENDANTS);
        assert_eq!(class_scope(&m, "d").0, Scope::DESCENDANTS);
        assert_eq!(class_scope(&m, "f").0, Scope::DESCENDANTS);
        assert_eq!(class_scope(&m, "g").0, Scope::SIBLINGS);
        assert_eq!(class_scope(&m, "j").0, Scope::SIBLING_DESCENDANTS);
        assert_eq!(class_scope(&m, "zzz").0, Scope::NONE);
        let mut doc = Document::new();
        let i = doc.create_html_element("div", &[("class", "i")]);
        let other = doc.create_html_element("div", &[]);
        let root = doc.root();
        doc.append_child(root, i).unwrap();
        doc.append_child(i, other).unwrap();
        doc.set_element_state(i, ElementState::HOVER);
        doc.set_element_state(other, ElementState::HOVER);
        let (s, h) = m.state_change(&doc, i, ElementState::default(), ElementState::HOVER);
        assert_eq!(s, Scope::SELF);
        assert!(h.is_empty());
        // No rule can select `other` with :hover.
        let (s, _) = m.state_change(&doc, other, ElementState::default(), ElementState::HOVER);
        assert!(s.is_empty());
        doc.set_element_state(i, ElementState::HOVER | ElementState::FOCUS);
        let (s, _) = m.state_change(
            &doc,
            i,
            ElementState::HOVER,
            ElementState::HOVER | ElementState::FOCUS,
        );
        assert!(s.is_empty());
        assert_eq!(m.children_change().0, Scope::SELF | Scope::DESCENDANTS);
    }

    #[test]
    fn has_dependencies() {
        let m = map(".a:has(> .b:hover) .c, .x:has(+ .y)");
        assert!(m.has_has());
        assert_eq!(class_scope(&m, "b").1, Scope::DESCENDANTS);
        assert_eq!(class_scope(&m, "y").1, Scope::SELF);
        assert_eq!(class_scope(&m, "a").0, Scope::DESCENDANTS);
        let mut doc = Document::new();
        let e = doc.create_html_element("div", &[]);
        let root = doc.root();
        doc.append_child(root, e).unwrap();
        let (_, h) = m.state_change(&doc, e, ElementState::default(), ElementState::HOVER);
        assert_eq!(h, Scope::DESCENDANTS);
    }

    #[test]
    fn attributes_and_ids() {
        let m = map("[data-x] .y, #main, a:link, :lang(de)");
        let (s, _) = m.attribute_change(&Atom::from("data-x"), None, Some("1"), false);
        assert_eq!(s, Scope::DESCENDANTS);
        let (s, _) = m.attribute_change(&atoms::ID, Some("main"), Some("other"), false);
        assert_eq!(s, Scope::SELF);
        let (s, _) = m.attribute_change(&atoms::ID, Some("a"), Some("b"), false);
        assert!(s.is_empty());
        let (s, _) = m.attribute_change(&atoms::HREF, None, Some("/"), false);
        assert_eq!(s, Scope::SELF);
        let (s, _) = m.attribute_change(&atoms::LANG, None, Some("de"), false);
        assert_eq!(s, Scope::SELF | Scope::DESCENDANTS);
        // Unchanged classes are not looked up.
        let m = map(".a, .b .c");
        let (s, _) = m.attribute_change(&atoms::CLASS, Some("a b"), Some("a b x"), false);
        assert!(s.is_empty());
        let (s, _) = m.attribute_change(&atoms::CLASS, Some("a b"), Some("b"), false);
        assert_eq!(s, Scope::SELF);
    }

    #[test]
    fn quirks_folding() {
        let mut m = InvalidationMap::default();
        for s in SelectorList::parse(".Foo").unwrap().iter() {
            m.add_selector(s, true);
        }
        let (s, _) = m.attribute_change(&atoms::CLASS, None, Some("FOO"), true);
        assert_eq!(s, Scope::SELF);
    }
}
