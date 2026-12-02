//! The cascade (CSS Cascade 5, <https://drafts.csswg.org/css-cascade-5/#cascade-sort>).
//!
//! `CascadeData` is every applicable style rule of the UA, user and
//! author sheets (with `@import`s spliced in place and `@media`/`@supports`
//! evaluated), bucketed by the subject compound's id, class, local name or
//! attribute name so an element only tests rules that can match it.
//!
//! For one element the matched rules are sorted by the cascade criteria of
//! §6.1 and expanded into [`ApplicableDeclaration`]s in **ascending**
//! priority, the order [`crate::properties::compute_style`] applies them:
//!
//! 1. normal UA, then normal user declarations (each by layer, specificity,
//!    order of appearance);
//! 2. author presentational hints (HTML §15.3: author-level, zero
//!    specificity, before all other author declarations; they get layer
//!    [`PRESENTATIONAL_HINT_LAYER`], below every author layer);
//! 3. normal author declarations by layer (earlier layers first,
//!    unlayered last), specificity, order;
//! 4. the `style` attribute's normal declarations (element-attached
//!    styles win over rules of the same origin and importance, §6.1, before
//!    layers are considered);
//! 5. important author declarations: unlayered first, then layers in
//!    *reverse* order (§6.4), then the `style` attribute's important
//!    declarations;
//! 6. important user, then important UA declarations (layers reversed).
//!
//! Layer numbers (`ApplicableDeclaration::layer`) are positions in the
//! origin's layer order: explicit layers count from 1 in the order of
//! §6.4.3 (a post-order walk of the layer tree, so a layer's own rules
//! come after its sublayers), unlayered rules are `u32::MAX`, and the
//! `style` attribute uses [`STYLE_ATTRIBUTE_LAYER`] so that `revert-layer`
//! there only reverts the element-attached declarations (§7.3.4).

use std::collections::HashMap;
use std::sync::Arc;

use ferrite_dom::{Atom, Document, ElementData, NodeId};
use ferrite_gfx::compat::{self, CompatArea};

use crate::bloom::BloomFilter;
use crate::computed::PseudoElement;
use crate::invalidation::InvalidationMap;
use crate::matching::{MatchingContext, matches_complex};
use crate::media::MediaList;
use crate::properties::{ApplicableDeclaration, Origin, PropertyDeclaration};
use crate::rules::{CssRule, DeclarationBlock, ImportRule, StyleRule};
use crate::selectors::{ComplexSelector, SelectorFlags, Simple, Specificity};
use crate::stylist::{Device, FontFaceRule, Stylesheet};

/// Layer of presentational hints (below every explicit author layer).
pub const PRESENTATIONAL_HINT_LAYER: u32 = 0;
/// Layer value of unlayered rule declarations.
pub const UNLAYERED: u32 = u32::MAX;
/// Layer value of `style` attribute declarations: a group of their own, so
/// `revert-layer` in a `style` attribute reverts only element-attached
/// declarations (CSS Cascade 5 §7.3.4), not unlayered author rules.
pub const STYLE_ATTRIBUTE_LAYER: u32 = u32::MAX - 1;

/// `@import` nesting limit.
pub const MAX_IMPORT_DEPTH: usize = 16;

/// All pseudo-elements we compute styles for, in [`pseudo_index`] order.
pub const PSEUDO_ELEMENTS: [PseudoElement; 7] = [
    PseudoElement::Before,
    PseudoElement::After,
    PseudoElement::Marker,
    PseudoElement::FirstLine,
    PseudoElement::FirstLetter,
    PseudoElement::Placeholder,
    PseudoElement::Selection,
];

/// Index of a pseudo-element in [`PSEUDO_ELEMENTS`] (exhaustive, so a new
/// variant fails to compile here).
pub fn pseudo_index(p: PseudoElement) -> usize {
    match p {
        PseudoElement::Before => 0,
        PseudoElement::After => 1,
        PseudoElement::Marker => 2,
        PseudoElement::FirstLine => 3,
        PseudoElement::FirstLetter => 4,
        PseudoElement::Placeholder => 5,
        PseudoElement::Selection => 6,
    }
}

/// One complex selector of a style rule, with its cascade position.
#[derive(Clone, Debug)]
pub(crate) struct RuleEntry {
    pub rule: Arc<StyleRule>,
    /// Index of the selector in `rule.selectors`.
    pub index: u32,
    pub ancestor_hashes: [u32; 4],
    pub specificity: Specificity,
    /// Order of appearance (global, increasing).
    pub order: u32,
    pub layer: u32,
    pub origin: Origin,
}

impl RuleEntry {
    #[inline]
    pub fn selector(&self) -> Option<&ComplexSelector> {
        self.rule.selectors.0.get(self.index as usize)
    }

    #[inline]
    fn normal_key(&self) -> (Origin, u32, Specificity, u32) {
        (self.origin, self.layer, self.specificity, self.order)
    }
}

/// An ASCII-lowercased atom, without re-interning when already lowercase.
#[inline]
pub(crate) fn lower_atom(a: &Atom) -> Atom {
    if a.bytes().any(|b| b.is_ascii_uppercase()) {
        Atom::from_ascii_lowercase(a)
    } else {
        a.clone()
    }
}

/// Duplicate detection for an element's names: linear for the usual
/// handful, hashed beyond (hostile elements can carry thousands).
#[derive(Default)]
struct SeenSet {
    small: smallvec::SmallVec<[Atom; 8]>,
    big: Option<std::collections::HashSet<Atom>>,
}

impl SeenSet {
    /// False if `a` was already seen.
    fn insert(&mut self, a: &Atom) -> bool {
        if let Some(big) = &mut self.big {
            return big.insert(a.clone());
        }
        if self.small.contains(a) {
            return false;
        }
        if self.small.len() == 8 {
            let mut big: std::collections::HashSet<Atom> = self.small.drain(..).collect();
            big.insert(a.clone());
            self.big = Some(big);
        } else {
            self.small.push(a.clone());
        }
        true
    }
}

/// Rules bucketed by their subject compound (the "rule hash" of every
/// engine): one id, class, local name or attribute name per rule, or the
/// universal bucket.
#[derive(Debug, Default)]
pub(crate) struct SelectorMap {
    ids: HashMap<Atom, Vec<RuleEntry>>,
    classes: HashMap<Atom, Vec<RuleEntry>>,
    local_names: HashMap<Atom, Vec<RuleEntry>>,
    attrs: HashMap<Atom, Vec<RuleEntry>>,
    universal: Vec<RuleEntry>,
    len: usize,
}

enum BucketKey {
    Id(Atom),
    Class(Atom),
    LocalName(Atom, Atom),
    Attr(Atom),
    Universal,
}

fn bucket_key(sel: &ComplexSelector, quirks: bool) -> BucketKey {
    let Some(subject) = sel.subject() else {
        return BucketKey::Universal;
    };
    let fold = |a: &Atom| {
        if quirks {
            Atom::from_ascii_lowercase(a)
        } else {
            a.clone()
        }
    };
    let mut class = None;
    let mut local = None;
    let mut attr = None;
    for s in subject.simples.iter() {
        match s {
            Simple::Id(id) => return BucketKey::Id(fold(id)),
            Simple::Class(c) if class.is_none() => class = Some(fold(c)),
            Simple::LocalName { name, lower } if local.is_none() => {
                local = Some((name.clone(), lower.clone()));
            }
            Simple::Attr(a) if attr.is_none() => attr = Some(a.lower.clone()),
            _ => {}
        }
    }
    if let Some(c) = class {
        BucketKey::Class(c)
    } else if let Some((name, lower)) = local {
        BucketKey::LocalName(name, lower)
    } else if let Some(a) = attr {
        BucketKey::Attr(a)
    } else {
        BucketKey::Universal
    }
}

impl SelectorMap {
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn insert(&mut self, entry: RuleEntry, quirks: bool) {
        let Some(sel) = entry.selector() else { return };
        self.len += 1;
        match bucket_key(sel, quirks) {
            BucketKey::Id(k) => self.ids.entry(k).or_default().push(entry),
            BucketKey::Class(k) => self.classes.entry(k).or_default().push(entry),
            BucketKey::LocalName(name, lower) => {
                if name != lower {
                    self.local_names
                        .entry(name)
                        .or_default()
                        .push(entry.clone());
                }
                self.local_names.entry(lower).or_default().push(entry);
            }
            BucketKey::Attr(k) => self.attrs.entry(k).or_default().push(entry),
            BucketKey::Universal => self.universal.push(entry),
        }
    }

    /// Call `f` for every rule that may match an element with `data`.
    /// Bucket visiting order is deterministic for equal elements.
    pub fn for_each_candidate<'s>(
        &'s self,
        data: &ElementData,
        quirks: bool,
        mut f: impl FnMut(&'s RuleEntry),
    ) {
        if self.len == 0 {
            return;
        }
        let fold = |a: &Atom| if quirks { lower_atom(a) } else { a.clone() };
        if let Some(id) = &data.id
            && !self.ids.is_empty()
            && let Some(v) = self.ids.get(&fold(id))
        {
            v.iter().for_each(&mut f);
        }
        if !self.classes.is_empty() {
            // A class listed twice must not match its rules twice.
            let mut seen = SeenSet::default();
            for c in &data.classes {
                let k = fold(c);
                if !seen.insert(&k) {
                    continue;
                }
                if let Some(v) = self.classes.get(&k) {
                    v.iter().for_each(&mut f);
                }
            }
        }
        if let Some(v) = self.local_names.get(&data.name.local) {
            v.iter().for_each(&mut f);
        }
        if !self.attrs.is_empty() {
            let mut seen = SeenSet::default();
            for a in &data.attrs {
                let lower = lower_atom(&a.name.local);
                if !seen.insert(&lower) {
                    continue;
                }
                if let Some(v) = self.attrs.get(&lower) {
                    v.iter().for_each(&mut f);
                }
            }
        }
        self.universal.iter().for_each(&mut f);
    }
}

/// The compiled rules of every origin for one device and quirks mode.
#[derive(Debug, Default)]
pub(crate) struct CascadeData {
    pub element: SelectorMap,
    /// Indexed by [`pseudo_index`].
    pub pseudos: [SelectorMap; 7],
    /// Selectors the style sharing cache must re-check (structural,
    /// sibling, `:has()`, ...), from every map.
    pub revalidation: SelectorMap,
    pub invalidation: InvalidationMap,
    pub font_faces: Vec<FontFaceRule>,
    /// Every media list consulted, with its result (for device changes).
    pub media_deps: Vec<(MediaList, bool)>,
    pub uses_viewport_units: bool,
    pub quirks: bool,
    /// Number of style rules (with declarations) in the cascade.
    pub rule_count: usize,
}

/// A cascade-layer tree for one origin (§6.4.3).
#[derive(Debug)]
struct LayerTree {
    /// `(name, children)`; node 0 is the implicit outer (unlayered) layer.
    nodes: Vec<(Option<Arc<str>>, Vec<usize>)>,
    /// `(parent, name)` → named child, so declaring many layers is linear.
    named: HashMap<(usize, Arc<str>), usize>,
}

impl LayerTree {
    fn new() -> Self {
        Self {
            nodes: vec![(None, Vec::new())],
            named: HashMap::new(),
        }
    }

    fn push_child(&mut self, parent: usize, name: Option<Arc<str>>) -> usize {
        let id = self.nodes.len();
        if let Some(n) = &name {
            self.named.insert((parent, n.clone()), id);
        }
        self.nodes.push((name, Vec::new()));
        if let Some(p) = self.nodes.get_mut(parent) {
            p.1.push(id);
        }
        id
    }

    fn anonymous(&mut self, parent: usize) -> usize {
        self.push_child(parent, None)
    }

    /// The layer `parent.name[0].name[1]...`, declaring missing ones.
    fn resolve(&mut self, parent: usize, name: &[Arc<str>]) -> usize {
        let mut cur = parent;
        for part in name {
            let existing = self.named.get(&(cur, part.clone())).copied();
            cur = match existing {
                Some(k) => k,
                None => self.push_child(cur, Some(part.clone())),
            };
        }
        cur
    }

    /// Layer order values: post-order positions from 1; the root is
    /// [`UNLAYERED`].
    fn orders(&self) -> Vec<u32> {
        let mut out = vec![UNLAYERED; self.nodes.len()];
        let mut next = 1u32;
        // (node, children visited)
        let mut stack: Vec<(usize, bool)> = vec![(0, false)];
        while let Some((n, visited)) = stack.pop() {
            if visited {
                if n != 0
                    && let Some(slot) = out.get_mut(n)
                {
                    *slot = next.min(STYLE_ATTRIBUTE_LAYER - 1);
                    next = next.saturating_add(1);
                }
                continue;
            }
            stack.push((n, true));
            if let Some((_, kids)) = self.nodes.get(n) {
                for &k in kids.iter().rev() {
                    stack.push((k, false));
                }
            }
        }
        out
    }
}

struct Flattener<'a> {
    device: &'a Device,
    imports: &'a HashMap<Arc<str>, Arc<Stylesheet>>,
    tree: LayerTree,
    pending: Vec<(Arc<StyleRule>, usize)>,
    font_faces: Vec<FontFaceRule>,
    media_deps: Vec<(MediaList, bool)>,
    uses_viewport_units: bool,
    chain: Vec<Arc<str>>,
}

impl Flattener<'_> {
    fn media(&mut self, m: &MediaList) -> bool {
        if m.is_empty() {
            return true;
        }
        let ok = m.evaluate(self.device);
        self.media_deps.push((m.clone(), ok));
        ok
    }

    fn sheet(&mut self, sheet: &Stylesheet, layer: usize) {
        if let Some(m) = &sheet.media
            && !self.media(m)
        {
            return;
        }
        self.uses_viewport_units |= sheet.uses_viewport_units;
        self.rules(&sheet.rules, layer);
    }

    fn rules(&mut self, rules: &[CssRule], layer: usize) {
        for r in rules {
            match r {
                CssRule::Style(sr) => {
                    if !sr.block.is_empty() {
                        self.pending.push((sr.clone(), layer));
                    }
                    self.rules(&sr.children, layer);
                }
                CssRule::Media { media, rules } => {
                    if self.media(media) {
                        self.rules(rules, layer);
                    }
                }
                CssRule::Supports { enabled, rules } => {
                    if *enabled {
                        self.rules(rules, layer);
                    }
                }
                CssRule::LayerBlock { name, rules } => {
                    let l = match name {
                        None => self.tree.anonymous(layer),
                        Some(n) => self.tree.resolve(layer, n),
                    };
                    self.rules(rules, l);
                }
                CssRule::LayerStatement { names } => {
                    for n in names {
                        self.tree.resolve(layer, n);
                    }
                }
                CssRule::Import(i) => self.import(i, layer),
                CssRule::FontFace(f) => self.font_faces.push((**f).clone()),
                CssRule::Namespace { .. } | CssRule::Inactive { .. } | CssRule::Skipped { .. } => {}
            }
        }
    }

    fn import(&mut self, i: &ImportRule, layer: usize) {
        if !i.supports || !self.media(&i.media) {
            return;
        }
        // The layer is declared even if the sheet never loads (§2).
        let target = match &i.layer {
            None => layer,
            Some(None) => self.tree.anonymous(layer),
            Some(Some(n)) => self.tree.resolve(layer, n),
        };
        let Some(sheet) = self.imports.get(&i.url).cloned() else {
            return;
        };
        if self.chain.len() >= MAX_IMPORT_DEPTH || self.chain.contains(&i.url) {
            compat::report(CompatArea::Css, "@import cycle or depth limit", &i.url);
            return;
        }
        self.chain.push(i.url.clone());
        self.sheet(&sheet, target);
        self.chain.pop();
    }
}

/// The sheets of one origin, in order.
pub(crate) struct OriginSheets<'a> {
    pub origin: Origin,
    pub sheets: &'a [Arc<Stylesheet>],
}

impl CascadeData {
    /// Compile `origins` (UA, user, author order) for `device`.
    pub fn build(
        origins: &[OriginSheets<'_>],
        imports: &HashMap<Arc<str>, Arc<Stylesheet>>,
        device: &Device,
        quirks: bool,
    ) -> CascadeData {
        let mut data = CascadeData {
            quirks,
            ..CascadeData::default()
        };
        let mut order = 0u32;
        for o in origins {
            let mut f = Flattener {
                device,
                imports,
                tree: LayerTree::new(),
                pending: Vec::new(),
                font_faces: Vec::new(),
                media_deps: Vec::new(),
                uses_viewport_units: false,
                chain: Vec::new(),
            };
            for sheet in o.sheets {
                if let Some(u) = &sheet.url {
                    f.chain.push(u.clone());
                }
                f.sheet(sheet, 0);
                f.chain.clear();
            }
            let orders = f.tree.orders();
            for (rule, layer_node) in f.pending {
                let layer = orders.get(layer_node).copied().unwrap_or(UNLAYERED);
                data.rule_count += 1;
                for (index, sel) in rule.selectors.iter().enumerate() {
                    let entry = RuleEntry {
                        rule: rule.clone(),
                        index: u32::try_from(index).unwrap_or(u32::MAX),
                        ancestor_hashes: sel.ancestor_hashes,
                        specificity: sel.specificity,
                        order,
                        layer,
                        origin: o.origin,
                    };
                    data.add(entry, sel);
                }
                order = order.saturating_add(1);
            }
            data.font_faces.extend(f.font_faces);
            data.media_deps.extend(f.media_deps);
            data.uses_viewport_units |= f.uses_viewport_units;
        }
        data
    }

    fn add(&mut self, entry: RuleEntry, sel: &ComplexSelector) {
        if sel.flags.contains(SelectorFlags::NEVER) {
            return;
        }
        self.invalidation.add_selector(sel, self.quirks);
        if sel.flags.contains(SelectorFlags::REVALIDATE) {
            self.revalidation.insert(entry.clone(), self.quirks);
        }
        match &sel.pseudo_element {
            None => self.element.insert(entry, self.quirks),
            Some(pe) => {
                if let Some(p) = pe.computed()
                    && let Some(map) = self.pseudos.get_mut(pseudo_index(p))
                {
                    map.insert(entry, self.quirks);
                }
            }
        }
    }

    /// Whether some media list's result differs on `device`.
    pub fn media_changed(&self, device: &Device) -> bool {
        self.media_deps
            .iter()
            .any(|(m, was)| m.evaluate(device) != *was)
    }

    /// Rules of `map` matching `element`, appended to `out` (unsorted).
    /// `bloom` must hold exactly the ancestors of `element`, if given.
    pub fn collect<'a>(
        map: &'a SelectorMap,
        element: NodeId,
        data: &ElementData,
        cx: &mut MatchingContext<'_>,
        bloom: Option<&BloomFilter>,
        out: &mut Vec<&'a RuleEntry>,
    ) {
        let quirks = cx.quirks;
        map.for_each_candidate(data, quirks, |e| {
            if let Some(b) = bloom
                && !b.might_match(&e.ancestor_hashes)
            {
                return;
            }
            if let Some(sel) = e.selector()
                && matches_complex(sel, element, cx)
            {
                out.push(e);
            }
        });
    }
}

/// Sort matched rules into ascending normal cascade order.
/// Sort matched rules into ascending normal cascade order, keeping one
/// entry per style rule: when several selectors of a rule's list match,
/// the most specific one is in effect (Selectors 4 §15).
pub(crate) fn sort_matched(matched: &mut Vec<&RuleEntry>) {
    matched.sort_unstable_by_key(|e| e.normal_key());
    if matched.len() < 2 {
        return;
    }
    // Entries of one rule share origin, layer and order, so after the sort
    // the last one of each rule has the highest specificity.
    let key = |e: &RuleEntry| Arc::as_ptr(&e.rule) as usize;
    let duplicates = if matched.len() <= 16 {
        matched.iter().enumerate().any(|(i, e)| {
            matched
                .get(..i)
                .is_some_and(|p| p.iter().any(|q| key(q) == key(e)))
        })
    } else {
        let mut seen = std::collections::HashSet::with_capacity(matched.len());
        !matched.iter().all(|e| seen.insert(key(e)))
    };
    if !duplicates {
        return;
    }
    let mut seen = std::collections::HashSet::with_capacity(matched.len());
    let mut kept: Vec<&RuleEntry> = matched
        .iter()
        .rev()
        .filter(|e| seen.insert(key(e)))
        .copied()
        .collect();
    kept.reverse();
    *matched = kept;
}

fn important_rank(o: Origin) -> u8 {
    match o {
        Origin::Author => 0,
        Origin::User => 1,
        Origin::UserAgent => 2,
    }
}

/// Expand sorted matched rules, presentational hints and the `style`
/// attribute into declarations in ascending cascade priority.
pub(crate) fn applicable_declarations<'a>(
    matched: &[&'a RuleEntry],
    hints: &'a [PropertyDeclaration],
    style_attr: Option<&'a DeclarationBlock>,
    out: &mut Vec<ApplicableDeclaration<'a>>,
) {
    let push = |out: &mut Vec<ApplicableDeclaration<'a>>,
                decl: &'a PropertyDeclaration,
                origin: Origin,
                layer: u32,
                important: bool| {
        out.push(ApplicableDeclaration {
            decl,
            origin,
            layer,
            important,
        });
    };
    let emit_hints = |out: &mut Vec<ApplicableDeclaration<'a>>| {
        for h in hints {
            push(out, h, Origin::Author, PRESENTATIONAL_HINT_LAYER, false);
        }
    };
    let emit_attr = |out: &mut Vec<ApplicableDeclaration<'a>>, important: bool| {
        if let Some(b) = style_attr {
            for (d, imp) in b.iter() {
                if imp == important {
                    push(out, d, Origin::Author, STYLE_ATTRIBUTE_LAYER, imp);
                }
            }
        }
    };
    // Normal declarations.
    let mut hints_done = false;
    let mut any_important = false;
    for e in matched {
        if !hints_done && e.origin == Origin::Author {
            emit_hints(out);
            hints_done = true;
        }
        for (d, imp) in e.rule.block.iter() {
            if imp {
                any_important = true;
            } else {
                push(out, d, e.origin, e.layer, false);
            }
        }
    }
    if !hints_done {
        emit_hints(out);
    }
    emit_attr(out, false);
    // Important declarations: origins and layers reversed.
    let mut attr_done = false;
    if any_important {
        let mut imp: Vec<&RuleEntry> = matched
            .iter()
            .copied()
            .filter(|e| e.rule.block.has_important())
            .collect();
        imp.sort_by_key(|e| {
            (
                important_rank(e.origin),
                UNLAYERED - e.layer,
                e.specificity,
                e.order,
            )
        });
        for e in imp {
            if !attr_done && e.origin != Origin::Author {
                emit_attr(out, true);
                attr_done = true;
            }
            for (d, imp) in e.rule.block.iter() {
                if imp {
                    push(out, d, e.origin, e.layer, true);
                }
            }
        }
    }
    if !attr_done {
        emit_attr(out, true);
    }
}

/// Where a declaration of [`CascadeEntry`] came from.
#[derive(Clone, Debug, PartialEq)]
pub enum DeclarationSource {
    Rule {
        /// The selector that matched, serialized.
        selector: String,
        line: u32,
    },
    StyleAttribute,
    PresentationalHint,
}

/// One declaration applying to an element, in cascade order (devtools and
/// tests; see [`crate::Stylist::applicable_declarations`]).
#[derive(Clone, Debug, PartialEq)]
pub struct CascadeEntry {
    pub declaration: PropertyDeclaration,
    pub origin: Origin,
    pub layer: u32,
    pub important: bool,
    pub specificity: Specificity,
    pub source: DeclarationSource,
}

/// Build the owned debug form of an element's cascade.
pub(crate) fn describe<'a>(
    matched: &[&'a RuleEntry],
    hints: &'a [PropertyDeclaration],
    style_attr: Option<&'a DeclarationBlock>,
) -> Vec<CascadeEntry> {
    let mut decls = Vec::new();
    applicable_declarations(matched, hints, style_attr, &mut decls);
    let by_decl: HashMap<usize, &RuleEntry> = matched
        .iter()
        .flat_map(|e| {
            e.rule
                .block
                .declarations
                .iter()
                .map(move |d| (std::ptr::from_ref(d) as usize, *e))
        })
        .collect();
    decls
        .into_iter()
        .map(|a| {
            let source_rule = by_decl.get(&(std::ptr::from_ref(a.decl) as usize));
            let (source, specificity) = if let Some(e) = source_rule {
                (
                    DeclarationSource::Rule {
                        selector: e
                            .selector()
                            .map(ComplexSelector::to_css)
                            .unwrap_or_default(),
                        line: e.rule.line,
                    },
                    e.specificity,
                )
            } else if hints.iter().any(|h| std::ptr::eq(h, a.decl)) {
                (DeclarationSource::PresentationalHint, Specificity::ZERO)
            } else {
                (
                    DeclarationSource::StyleAttribute,
                    Specificity::new(1023, 1023, 1023),
                )
            };
            CascadeEntry {
                declaration: a.decl.clone(),
                origin: a.origin,
                layer: a.layer,
                important: a.important,
                specificity,
                source,
            }
        })
        .collect()
}

/// [`crate::Stylist::applicable_declarations`] as a free function.
pub fn applicable_declarations_for(
    stylist: &mut crate::Stylist,
    doc: &Document,
    element: NodeId,
    pseudo: Option<PseudoElement>,
) -> Vec<CascadeEntry> {
    stylist.applicable_declarations(doc, element, pseudo)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_orders_post_order() {
        let mut t = LayerTree::new();
        let a = t.resolve(0, &[Arc::from("a")]);
        let b = t.resolve(0, &[Arc::from("b")]);
        let ab = t.resolve(0, &[Arc::from("a"), Arc::from("b")]);
        let anon = t.anonymous(a);
        assert_eq!(t.resolve(0, &[Arc::from("a")]), a);
        let o = t.orders();
        // a.b < anon(a) < a < b < unlayered
        assert!(o[ab] < o[anon]);
        assert!(o[anon] < o[a]);
        assert!(o[a] < o[b]);
        assert_eq!(o[0], UNLAYERED);
        assert!(o[ab] >= 1);
    }
}
