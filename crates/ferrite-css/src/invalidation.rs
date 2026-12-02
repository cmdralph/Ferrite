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
//! Descendant and sibling-subtree invalidations are filtered by
//! [`Features`] (Blink's "invalidation sets"): each dependency remembers a
//! key of its selectors' subject compounds (one id, class, tag or
//! attribute name each, or "any"), and only elements that have one of
//! those keys can start or stop matching. Toggling `.a` when the only rule
//! is `.a .b` marks the `.b` descendants, not the whole subtree.
//!
//! State dependencies (`:hover`, `:focus`, ...) also keep their compound:
//! a state change only invalidates when the element can match the rest of
//! the compound (with its old or new state), so hovering an element no
//! `X:hover` rule can select restyles nothing.
//!
//! Dependencies inside `:has()` are kept apart: a change on element E can
//! change `:has()` for E's ancestors and for the previous siblings of E
//! and of its ancestors (the possible anchors), and each such anchor is
//! invalidated with the scope of the `:has()` compound in its selector.
//!
//! Everything is a union over all selectors: conservative (never misses
//! an element; `tests/invalidation.rs` checks this against the cascade)
//! and cheap to look up.

use std::collections::HashMap;

use ferrite_dom::{Atom, Document, ElementData, ElementState, NodeFlags, NodeId, atoms};

use crate::cascade::lower_atom;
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
    /// The subtree of the nearest auto-directionality element (`dir=auto`,
    /// `<bdi>`) whose content scan sees the element's position (HTML
    /// §3.2.6.4): `:dir()` dependencies on text and on `dir` attributes of
    /// descendants. Filtered by the subject features.
    pub const DIR_AUTO_ROOT: Scope = Scope(64);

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

/// One key an element must have to match a selector's subject compound.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SubjectKey {
    Any,
    Id(Atom),
    Class(Atom),
    /// ASCII-lowercased local name.
    Tag(Atom),
    /// ASCII-lowercased attribute local name.
    Attr(Atom),
}

fn subject_key(sel: &ComplexSelector, quirks: bool) -> SubjectKey {
    let Some(subject) = sel.subject() else {
        return SubjectKey::Any;
    };
    let fold = |a: &Atom| if quirks { lower_atom(a) } else { a.clone() };
    let mut class = None;
    let mut tag = None;
    let mut attr = None;
    for s in subject.simples.iter() {
        match s {
            Simple::Id(a) => return SubjectKey::Id(fold(a)),
            Simple::Class(a) if class.is_none() => class = Some(fold(a)),
            Simple::LocalName { lower, .. } if tag.is_none() => tag = Some(lower.clone()),
            Simple::Attr(a) if attr.is_none() => attr = Some(a.lower.clone()),
            _ => {}
        }
    }
    class
        .map(SubjectKey::Class)
        .or_else(|| tag.map(SubjectKey::Tag))
        .or_else(|| attr.map(SubjectKey::Attr))
        .unwrap_or(SubjectKey::Any)
}

/// Above this many keys a feature set just means "any element".
const MAX_FEATURES: usize = 24;

/// Keys of the subjects that can be affected, for filtering descendant
/// and sibling-subtree invalidations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Features {
    any: bool,
    ids: Vec<Atom>,
    classes: Vec<Atom>,
    tags: Vec<Atom>,
    attrs: Vec<Atom>,
}

impl Features {
    /// Every element.
    pub fn any() -> Features {
        Features {
            any: true,
            ..Features::default()
        }
    }

    fn len(&self) -> usize {
        self.ids.len() + self.classes.len() + self.tags.len() + self.attrs.len()
    }

    fn set_any(&mut self) {
        *self = Features::any();
    }

    fn add(&mut self, k: &SubjectKey) {
        if self.any {
            return;
        }
        let (list, a) = match k {
            SubjectKey::Any => return self.set_any(),
            SubjectKey::Id(a) => (&mut self.ids, a),
            SubjectKey::Class(a) => (&mut self.classes, a),
            SubjectKey::Tag(a) => (&mut self.tags, a),
            SubjectKey::Attr(a) => (&mut self.attrs, a),
        };
        if !list.contains(a) {
            list.push(a.clone());
        }
        if self.len() > MAX_FEATURES {
            self.set_any();
        }
    }

    fn merge(&mut self, o: &Features) {
        if self.any {
            return;
        }
        if o.any {
            return self.set_any();
        }
        for a in &o.ids {
            self.add(&SubjectKey::Id(a.clone()));
        }
        for a in &o.classes {
            self.add(&SubjectKey::Class(a.clone()));
        }
        for a in &o.tags {
            self.add(&SubjectKey::Tag(a.clone()));
        }
        for a in &o.attrs {
            self.add(&SubjectKey::Attr(a.clone()));
        }
    }

    /// Whether an element with `d` could match one of the subjects.
    pub fn matches(&self, d: &ElementData, quirks: bool) -> bool {
        if self.any {
            return true;
        }
        let fold = |a: &Atom| if quirks { lower_atom(a) } else { a.clone() };
        if !self.ids.is_empty()
            && let Some(id) = &d.id
            && self.ids.contains(&fold(id))
        {
            return true;
        }
        if !self.classes.is_empty() && d.classes.iter().any(|c| self.classes.contains(&fold(c))) {
            return true;
        }
        if !self.tags.is_empty() && self.tags.contains(&lower_atom(&d.name.local)) {
            return true;
        }
        !self.attrs.is_empty()
            && d.attrs
                .iter()
                .any(|a| self.attrs.contains(&lower_atom(&a.name.local)))
    }
}

/// What a dependency invalidates: a scope, filtered by subject features
/// for the subtree parts of the scope.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Invalidation {
    pub scope: Scope,
    /// Filters `DESCENDANTS` and `SIBLING_DESCENDANTS`.
    pub features: Features,
    /// The subjects of the dependencies with `SELF` or `ANCESTORS` scope:
    /// filters `ANCESTORS` (whose attributes did not change), and `SELF`
    /// in [`apply_unchanged`].
    pub self_features: Features,
}

impl Invalidation {
    pub fn none() -> Invalidation {
        Invalidation::default()
    }

    /// `scope` without feature filtering.
    pub fn scope(scope: Scope) -> Invalidation {
        Invalidation {
            scope,
            features: Features::any(),
            self_features: Features::any(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.scope.is_empty()
    }

    pub fn merge(&mut self, o: &Invalidation) {
        if o.scope.is_empty() {
            return;
        }
        if o.scope
            .intersects(Scope::DESCENDANTS | Scope::SIBLING_DESCENDANTS | Scope::DIR_AUTO_ROOT)
        {
            self.features.merge(&o.features);
        }
        if o.scope.intersects(Scope::SELF | Scope::ANCESTORS) {
            self.self_features.merge(&o.self_features);
        }
        self.scope |= o.scope;
    }

    fn add(&mut self, scope: Scope, subject: &SubjectKey) {
        if scope.intersects(Scope::DESCENDANTS | Scope::SIBLING_DESCENDANTS | Scope::DIR_AUTO_ROOT)
        {
            self.features.add(subject);
        }
        if scope.intersects(Scope::SELF | Scope::ANCESTORS) {
            self.self_features.add(subject);
        }
        self.scope |= scope;
    }
}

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
        Scope::DIR_AUTO_ROOT,
    ] {
        if !outer.contains(bit) {
            continue;
        }
        r |= if inner == Scope::SELF {
            bit
        } else if bit == Scope::ANCESTORS
            || bit == Scope::FORM_SUBTREE
            || bit == Scope::DIR_AUTO_ROOT
        {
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
    ids: HashMap<Atom, Invalidation>,
    classes: HashMap<Atom, Invalidation>,
    /// ASCII-lowercased attribute local names.
    attrs: HashMap<Atom, Invalidation>,
    /// Indexed by [`ElementState`] bit (form-related states).
    states: Vec<Invalidation>,
    /// Child-list changes (structural pseudo-classes, sibling combinators).
    structural: Invalidation,
}

impl DepMap {
    fn add(map: &mut HashMap<Atom, Invalidation>, key: Atom, scope: Scope, subject: &SubjectKey) {
        map.entry(key).or_default().add(scope, subject);
    }

    fn state(&mut self, s: ElementState, scope: Scope, subject: &SubjectKey) {
        if self.states.len() < 32 {
            self.states.resize(32, Invalidation::none());
        }
        for (i, slot) in self.states.iter_mut().enumerate() {
            if s.0 & (1 << i) != 0 {
                slot.add(scope, subject);
            }
        }
    }

    fn attr(&mut self, name: &Atom, scope: Scope, subject: &SubjectKey) {
        Self::add(&mut self.attrs, name.clone(), scope, subject);
    }

    fn state_invalidation(&self, changed: ElementState) -> Invalidation {
        let mut r = Invalidation::none();
        for (i, s) in self.states.iter().enumerate() {
            if changed.0 & (1 << i) != 0 {
                r.merge(s);
            }
        }
        r
    }
}

/// A dependency on user-action/element state bits, kept with its compound.
#[derive(Debug)]
struct StateDep {
    mask: ElementState,
    compound: Compound,
    scope: Scope,
    subject: SubjectKey,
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

/// Where a walk is: the scope of the enclosing compound, the top-level
/// selector's subject key, and the `:has()` compound's scope if inside one.
#[derive(Clone)]
struct WalkCx<'a> {
    outer: Scope,
    subject: &'a SubjectKey,
    has: Option<Scope>,
    quirks: bool,
}

impl InvalidationMap {
    /// Record the dependencies of `sel`.
    pub fn add_selector(&mut self, sel: &ComplexSelector, quirks: bool) {
        let subject = subject_key(sel, quirks);
        let cx = WalkCx {
            outer: Scope::SELF,
            subject: &subject,
            has: None,
            quirks,
        };
        self.walk(sel, &cx);
    }

    /// Whether some selector uses `:has()`.
    pub fn has_has(&self) -> bool {
        self.has_any
    }

    /// Whether some selector mentions the id `id` (ASCII-lowercased in
    /// quirks mode), anywhere, including inside `:is()`/`:has()`.
    pub fn references_id(&self, id: &Atom, quirks: bool) -> bool {
        let key = if quirks { lower_atom(id) } else { id.clone() };
        self.direct.ids.contains_key(&key) || self.has.ids.contains_key(&key)
    }

    fn walk(&mut self, sel: &ComplexSelector, cx: &WalkCx<'_>) {
        let mut pos = Scope::SELF;
        for (k, compound) in sel.compounds.iter().enumerate() {
            if k > 0
                && let Some(comb) = sel.compounds.get(k - 1).and_then(|c| c.combinator)
            {
                pos = cross(pos, comb);
            }
            let scope = compose(pos, cx.outer);
            if compound.combinator.is_some_and(Combinator::is_sibling) {
                let eff = cx.has.unwrap_or(scope);
                self.target(cx.has).structural.add(eff, cx.subject);
            }
            for s in compound.simples.iter() {
                self.simple(s, scope, cx, compound);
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

    fn simple(&mut self, s: &Simple, scope: Scope, cx: &WalkCx<'_>, compound: &Compound) {
        // Inside :has(), every dependency invalidates the anchors with the
        // :has() compound's scope.
        let eff = cx.has.unwrap_or(scope);
        let subject = cx.subject;
        let fold = |a: &Atom| if cx.quirks { lower_atom(a) } else { a.clone() };
        let nested = WalkCx {
            outer: scope,
            ..cx.clone()
        };
        match s {
            Simple::Id(a) => DepMap::add(&mut self.target(cx.has).ids, fold(a), eff, subject),
            Simple::Class(a) => {
                DepMap::add(&mut self.target(cx.has).classes, fold(a), eff, subject);
            }
            Simple::Attr(a) => self.target(cx.has).attr(&a.lower, eff, subject),
            Simple::PseudoClass(pc) => {
                if cx.has.is_none()
                    && let Some(mask) = user_state_mask(*pc)
                {
                    self.state_dep_mask = self.state_dep_mask | mask;
                    self.state_deps.push(StateDep {
                        mask,
                        compound: compound.clone(),
                        scope,
                        subject: subject.clone(),
                    });
                } else {
                    self.pseudo_class(*pc, eff, cx.has, subject);
                }
            }
            Simple::Nth(nth) => {
                self.target(cx.has).structural.add(eff, subject);
                if let Some(of) = &nth.of {
                    for inner in of.iter() {
                        self.walk(inner, &nested);
                    }
                }
            }
            Simple::Is(_, list) | Simple::Not(list) => {
                for inner in list.iter() {
                    self.walk(inner, &nested);
                }
            }
            Simple::Has(list) => {
                self.has_any = true;
                let in_has = WalkCx {
                    outer: Scope::SELF,
                    has: Some(cx.has.unwrap_or(scope)),
                    ..cx.clone()
                };
                for rel in list.iter() {
                    self.walk(rel, &in_has);
                }
            }
            Simple::Lang(_) => {
                let t = self.target(cx.has);
                t.attr(&atoms::LANG, eff | Scope::DESCENDANTS, subject);
            }
            Simple::Dir(_) => {
                // The directionality (HTML §3.2.6.4) of an element depends
                // on its `dir` attribute and its ancestors' (descendants
                // inherit it), on the value of an `input dir=auto`, on the
                // text of a `textarea dir=auto`, and on the text that the
                // nearest `dir=auto`/`bdi` ancestor's content scan sees:
                // a `dir` attribute change also adds or removes the
                // element from that scan.
                let t = self.target(cx.has);
                let wide = eff | Scope::DESCENDANTS | Scope::DIR_AUTO_ROOT;
                t.attr(&atoms::DIR, wide, subject);
                t.attr(&atoms::TYPE, eff, subject);
                t.attr(&atoms::VALUE, eff, subject);
                t.structural.add(eff | Scope::DIR_AUTO_ROOT, subject);
            }
            Simple::LocalName { .. }
            | Simple::Namespace(_)
            | Simple::RelativeAnchor
            | Simple::Never(_) => {}
        }
    }

    fn pseudo_class(
        &mut self,
        pc: PseudoClass,
        scope: Scope,
        has: Option<Scope>,
        subject: &SubjectKey,
    ) {
        use PseudoClass::*;
        let t = self.target(has);
        let form = scope | Sc::FORM_SUBTREE;
        let any = SubjectKey::Any;
        match pc {
            Hover => t.state(ElementState::HOVER, scope, subject),
            Active => t.state(ElementState::ACTIVE, scope, subject),
            Focus => t.state(ElementState::FOCUS, scope, subject),
            FocusVisible => t.state(ElementState::FOCUS_VISIBLE, scope, subject),
            FocusWithin => t.state(
                ElementState::FOCUS_WITHIN | ElementState::FOCUS,
                scope,
                subject,
            ),
            Target => t.state(ElementState::TARGET, scope, subject),
            Autofill => t.state(ElementState::AUTOFILL, scope, subject),
            UserValid => t.state(ElementState::USER_VALID, scope, subject),
            UserInvalid => t.state(ElementState::USER_INVALID, scope, subject),
            Modal => t.state(ElementState::MODAL, scope, subject),
            PopoverOpen => t.state(ElementState::POPOVER_OPEN, scope, subject),
            Open => {
                t.state(ElementState::OPEN, scope, subject);
                t.attr(&atoms::OPEN, scope, subject);
            }
            Empty | FirstChild | LastChild | OnlyChild | FirstOfType | LastOfType | OnlyOfType => {
                t.structural.add(scope, subject)
            }
            AnyLink | Link => t.attr(&atoms::HREF, scope, subject),
            // Form-group dependencies reach other elements of the group:
            // no subject filtering.
            Checked => {
                t.state(ElementState::CHECKED, scope, &any);
                for a in [
                    atoms::CHECKED,
                    atoms::SELECTED,
                    atoms::TYPE,
                    atoms::MULTIPLE,
                    atoms::SIZE,
                    atoms::DISABLED,
                ] {
                    t.attr(&a, form, &any);
                }
                t.structural.add(form, &any);
            }
            Default => {
                for a in [atoms::CHECKED, atoms::SELECTED, atoms::TYPE] {
                    t.attr(&a, form, &any);
                }
                t.attr(&Atom::from("form"), form, &any);
                t.structural.add(form, &any);
            }
            Indeterminate => {
                t.state(
                    ElementState::INDETERMINATE | ElementState::CHECKED,
                    form,
                    &any,
                );
                for a in [atoms::TYPE, atoms::NAME, atoms::CHECKED, atoms::VALUE] {
                    t.attr(&a, form, &any);
                }
                t.attr(&Atom::from("form"), form, &any);
                t.structural.add(form, &any);
            }
            Enabled | Disabled => {
                t.attr(&atoms::DISABLED, scope | Sc::DESCENDANTS, &any);
                t.structural.add(scope | Sc::DESCENDANTS, &any);
            }
            ReadOnly | ReadWrite => {
                for a in [
                    atoms::READONLY,
                    atoms::DISABLED,
                    atoms::TYPE,
                    atoms::CONTENTEDITABLE,
                ] {
                    t.attr(&a, scope | Sc::DESCENDANTS, &any);
                }
            }
            PlaceholderShown => {
                t.state(
                    ElementState::PLACEHOLDER_SHOWN | ElementState::DIRTY_VALUE,
                    scope,
                    subject,
                );
                for a in [atoms::PLACEHOLDER, atoms::VALUE, atoms::TYPE] {
                    t.attr(&a, scope, subject);
                }
                t.structural.add(scope, subject);
            }
            Valid | Invalid | InRange | OutOfRange => {
                let wide = form | Sc::ANCESTORS;
                t.state(
                    ElementState::DIRTY_VALUE | ElementState::CHECKED,
                    wide,
                    &any,
                );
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
                    t.attr(&a, wide, &any);
                }
                t.structural.add(wide, &any);
            }
            Required | Optional => {
                t.attr(&atoms::REQUIRED, scope, subject);
                t.attr(&atoms::TYPE, scope, subject);
            }
            Muted => t.attr(&Atom::from("muted"), scope, subject),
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

    /// Invalidations (direct, `:has()`) for a state change of `element`
    /// from `old` to `new` (the document already holds `new`).
    pub fn state_change(
        &self,
        doc: &Document,
        element: NodeId,
        old: ElementState,
        new: ElementState,
    ) -> (Invalidation, Invalidation) {
        let changed = old ^ new;
        let mut direct = self.direct.state_invalidation(changed);
        if self.state_dep_mask.intersects(changed) {
            let mut caches = MatchCaches::new();
            let mut cx = MatchingContext::new(doc, &mut caches);
            for dep in &self.state_deps {
                if !dep.mask.intersects(changed) {
                    continue;
                }
                cx.state_override = Some((element, old));
                let was = matches_compound(&dep.compound, element, &mut cx);
                cx.state_override = None;
                if was || matches_compound(&dep.compound, element, &mut cx) {
                    direct.add(dep.scope, &dep.subject);
                }
            }
        }
        (direct, self.has.state_invalidation(changed))
    }

    /// Invalidations for an attribute change. `class` and `id` changes
    /// look up only the names that changed.
    pub fn attribute_change(
        &self,
        local_name: &Atom,
        old: Option<&str>,
        new: Option<&str>,
        quirks: bool,
    ) -> (Invalidation, Invalidation) {
        let lower = lower_atom(local_name);
        let mut direct = self.direct.attrs.get(&lower).cloned().unwrap_or_default();
        let mut has = self.has.attrs.get(&lower).cloned().unwrap_or_default();
        let fold = |s: &str| {
            if quirks {
                Atom::from_ascii_lowercase(s)
            } else {
                Atom::from(s)
            }
        };
        let mut lookup = |map: fn(&DepMap) -> &HashMap<Atom, Invalidation>, k: &Atom| {
            if let Some(i) = map(&self.direct).get(k) {
                direct.merge(i);
            }
            if let Some(i) = map(&self.has).get(k) {
                has.merge(i);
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
            if o.len() + n.len() > 64 {
                // Large lists: the quadratic diff is not worth it; take
                // every class as changed.
                for c in o.iter().chain(n.iter()) {
                    lookup(|m| &m.classes, c);
                }
            } else {
                for c in o.iter().filter(|c| !n.contains(c)) {
                    lookup(|m| &m.classes, c);
                }
                for c in n.iter().filter(|c| !o.contains(c)) {
                    lookup(|m| &m.classes, c);
                }
            }
        } else if lower == atoms::ID {
            for v in [old, new].into_iter().flatten().filter(|v| !v.is_empty()) {
                lookup(|m| &m.ids, &fold(v));
            }
        }
        (direct, has)
    }

    /// Invalidations (direct, `:has()`) applied to each child after a
    /// child-list change.
    pub fn children_change(&self) -> (Invalidation, Invalidation) {
        let has = if self.has_any {
            let mut h = self.has.structural.clone();
            h.merge(&Invalidation::scope(Scope::SELF));
            h
        } else {
            Invalidation::none()
        };
        (self.direct.structural.clone(), has)
    }
}

fn mark(doc: &mut Document, n: NodeId) {
    let node = doc.node(n);
    if node.is_element() && !node.flags.contains(NodeFlags::STYLE_DIRTY) {
        doc.mark_dirty(n, NodeFlags::STYLE_DIRTY);
    }
}

/// Mark the elements of `root`'s subtree that can match `features`.
fn mark_subtree(
    doc: &mut Document,
    root: NodeId,
    inclusive: bool,
    features: &Features,
    quirks: bool,
) {
    let ids: Vec<NodeId> = doc
        .descendants(root)
        .skip(usize::from(!inclusive))
        .filter(|&n| doc.element(n).is_some_and(|d| features.matches(d, quirks)))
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

/// Mark the elements `inv` designates relative to `e` as style-dirty.
pub fn apply(doc: &mut Document, e: NodeId, inv: &Invalidation, quirks: bool) {
    let scope = inv.scope;
    if scope.is_empty() {
        return;
    }
    let any = Features::any();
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
        mark_subtree(doc, root, true, &any, quirks);
    }
    if scope.contains(Scope::SELF) {
        mark(doc, e);
    }
    if scope.contains(Scope::DESCENDANTS) {
        mark_subtree(doc, e, false, &inv.features, quirks);
    }
    if scope.intersects(Scope::SIBLINGS | Scope::SIBLING_DESCENDANTS) {
        let mut s = next_element_sibling(doc, e);
        while let Some(x) = s {
            if scope.contains(Scope::SIBLINGS) {
                mark(doc, x);
            }
            if scope.contains(Scope::SIBLING_DESCENDANTS) {
                mark_subtree(doc, x, true, &inv.features, quirks);
            }
            s = next_element_sibling(doc, x);
        }
    }
    if scope.contains(Scope::DIR_AUTO_ROOT)
        && let Some(p) = doc.parent(e)
        && let Some(root) = dir_auto_root(doc, p)
    {
        // The root's directionality may change: invalidate as if the root
        // itself had changed, plus its subtree.
        let positional =
            Scope::SELF | Scope::DESCENDANTS | Scope::SIBLINGS | Scope::SIBLING_DESCENDANTS;
        let at_root = Invalidation {
            scope: Scope(scope.0 & positional.0) | Scope::SELF | Scope::DESCENDANTS,
            features: inv.features.clone(),
            self_features: Features::any(),
        };
        apply(doc, root, &at_root, quirks);
    }
    if scope.contains(Scope::ANCESTORS) {
        // An ancestor's own attributes did not change, so only ancestors
        // that can match one of the subjects need restyling.
        let ids: Vec<NodeId> = doc
            .ancestors(e)
            .skip(1)
            .filter(|&a| {
                doc.element(a)
                    .is_some_and(|d| inv.self_features.matches(d, quirks))
            })
            .collect();
        for a in ids {
            mark(doc, a);
        }
    }
}

/// The nearest auto-directionality element whose content scan (HTML
/// §3.2.6.4 "auto directionality", as `matching::directionality` runs it)
/// sees text at `start`'s position, starting at `start` itself: `None`
/// when an explicit `dir=ltr`/`rtl`, or a `script`/`style`/`textarea`
/// boundary, comes first.
fn dir_auto_root(doc: &Document, start: NodeId) -> Option<NodeId> {
    for a in doc.ancestors(start) {
        let d = doc.element(a)?;
        if d.name.ns != ferrite_dom::Namespace::Html {
            continue;
        }
        let dir = d.get_attr(&atoms::DIR);
        let is = |k: &str| dir.is_some_and(|v| v.eq_ignore_ascii_case(k));
        if is("auto") {
            return Some(a);
        }
        if is("ltr")
            || is("rtl")
            || [atoms::SCRIPT, atoms::STYLE, atoms::TEXTAREA].contains(&d.name.local)
        {
            return None;
        }
        if d.name.local == atoms::BDI {
            return Some(a);
        }
    }
    None
}

/// [`apply`] for an element whose own attributes and state did not change
/// (a child-list change of its parent, or of itself): `SELF` is filtered
/// by the subject features too, since the element can only start or stop
/// matching selectors whose subject it can match.
pub fn apply_unchanged(doc: &mut Document, e: NodeId, inv: &Invalidation, quirks: bool) {
    if inv.scope.contains(Scope::SELF)
        && !doc
            .element(e)
            .is_some_and(|d| inv.self_features.matches(d, quirks))
    {
        let rest = Invalidation {
            scope: Scope(inv.scope.0 & !Scope::SELF.0),
            ..inv.clone()
        };
        apply(doc, e, &rest, quirks);
    } else {
        apply(doc, e, inv, quirks);
    }
}

/// Invalidate the possible `:has()` anchors of a change at `e`: its
/// ancestors, and the previous siblings of `e` and of its ancestors.
pub fn apply_has(doc: &mut Document, e: NodeId, inv: &Invalidation, quirks: bool) {
    if inv.is_empty() {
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
        apply(doc, a, inv, quirks);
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
        let (d, h) = m.attribute_change(&atoms::CLASS, None, Some(c), false);
        (d.scope, h.scope)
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
        assert_eq!(s.scope, Scope::SELF);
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
        assert_eq!(
            m.children_change().0.scope,
            Scope::SELF | Scope::DESCENDANTS
        );
    }

    #[test]
    fn subject_features_filter_descendants() {
        let m = map(".a .b, .a > span, .c .d, .c *");
        let (d, _) = m.attribute_change(&atoms::CLASS, None, Some("a"), false);
        assert_eq!(d.scope, Scope::DESCENDANTS);
        assert_eq!(d.features.classes, vec![Atom::from("b")]);
        assert_eq!(d.features.tags, vec![Atom::from("span")]);
        assert!(!d.features.any);
        let (d, _) = m.attribute_change(&atoms::CLASS, None, Some("c"), false);
        assert!(d.features.any);

        let mut doc = Document::new();
        let root = doc.root();
        let top = doc.create_html_element("div", &[("class", "a")]);
        let b = doc.create_html_element("p", &[("class", "b")]);
        let s = doc.create_html_element("span", &[]);
        let other = doc.create_html_element("em", &[]);
        doc.append_child(root, top).unwrap();
        doc.append_child(top, b).unwrap();
        doc.append_child(top, s).unwrap();
        doc.append_child(top, other).unwrap();
        doc.clear_dirty(
            root,
            NodeFlags::STYLE_DIRTY | NodeFlags::DESCENDANT_STYLE_DIRTY,
        );
        let (d, _) = m.attribute_change(&atoms::CLASS, None, Some("a"), false);
        apply(&mut doc, top, &d, false);
        let dirty = |n| doc.node(n).flags.contains(NodeFlags::STYLE_DIRTY);
        assert!(dirty(b) && dirty(s));
        assert!(!dirty(other) && !dirty(top));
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
        assert_eq!(h.scope, Scope::DESCENDANTS);
    }

    #[test]
    fn attributes_and_ids() {
        let m = map("[data-x] .y, #main, a:link, :lang(de)");
        let attr = |name: &str, old: Option<&str>, new: Option<&str>| {
            m.attribute_change(&Atom::from(name), old, new, false)
                .0
                .scope
        };
        assert_eq!(attr("data-x", None, Some("1")), Scope::DESCENDANTS);
        assert_eq!(attr("id", Some("main"), Some("other")), Scope::SELF);
        assert!(attr("id", Some("a"), Some("b")).is_empty());
        assert_eq!(attr("href", None, Some("/")), Scope::SELF);
        assert_eq!(
            attr("lang", None, Some("de")),
            Scope::SELF | Scope::DESCENDANTS
        );
        assert!(m.references_id(&Atom::from("main"), false));
        assert!(!m.references_id(&Atom::from("other"), false));
        // Unchanged classes are not looked up.
        let m = map(".a, .b .c");
        let cls = |old: &str, new: &str| {
            m.attribute_change(&atoms::CLASS, Some(old), Some(new), false)
                .0
                .scope
        };
        assert!(cls("a b", "a b x").is_empty());
        assert_eq!(cls("a b", "b"), Scope::SELF);
    }

    #[test]
    fn quirks_folding() {
        let mut m = InvalidationMap::default();
        for s in SelectorList::parse(".Foo .Bar").unwrap().iter() {
            m.add_selector(s, true);
        }
        let (d, _) = m.attribute_change(&atoms::CLASS, None, Some("FOO"), true);
        assert_eq!(d.scope, Scope::DESCENDANTS);
        let e = ElementData::new(
            ferrite_dom::QualName::html(Atom::from("p")),
            vec![ferrite_dom::Attribute::new(
                ferrite_dom::QualName::attr(atoms::CLASS),
                "BAR",
            )],
        );
        assert!(d.features.matches(&e, true));
        assert!(!d.features.matches(&e, false));
    }

    #[test]
    fn feature_sets_saturate() {
        let mut css = String::new();
        for i in 0..100 {
            css.push_str(&format!(".a .s{i}, "));
        }
        css.push_str(".a .last");
        let m = map(&css);
        let (d, _) = m.attribute_change(&atoms::CLASS, None, Some("a"), false);
        assert!(d.features.any);
    }
}
