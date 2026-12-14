//! Selector matching (Selectors 4 §3–§14) against a [`Document`].
//!
//! Complex selectors are matched right to left: the subject compound
//! against the element, then each combinator moves to candidate elements
//! (parent, ancestors, previous siblings). The backtracking is the
//! classic one with early exits ("not matched, restart from the closest
//! later sibling / descendant combinator", as in WebKit, Blink and Servo),
//! which keeps descendant-heavy selectors linear in the tree depth.
//!
//! Recursion depth is bounded by the selector's depth
//! ([`MAX_SELECTOR_DEPTH`](crate::selectors::MAX_SELECTOR_DEPTH)), never by
//! the document. Per-pass caches make the expensive pseudo-classes
//! (`:nth-*`, `:has()`, form-group logic) linear over a restyle.
//!
//! HTML specifics follow HTML §4.16 ("Pseudo-classes") and §4.16.2
//! ("Case-sensitivity of selectors"). The HTML case rules (lowercased type
//! selectors and attribute names, case-insensitive legacy attribute
//! values) apply only to HTML elements in HTML documents
//! (`Document::kind`); XML documents, XHTML included, match
//! case-sensitively and are never in quirks mode.

use std::collections::HashMap;

use ferrite_dom::{
    Atom, Document, DocumentKind, ElementData, ElementState, Namespace, NodeData, NodeId, atoms,
};

use crate::selectors::{
    AttrCase, AttrNamespace, AttrOperator, AttrSelector, Combinator, ComplexSelector, Compound,
    NthKind, NthSelector, PseudoClass, SelectorFlags, SelectorList, Simple, TextDirection,
};

/// Caches valid while the DOM does not change (one restyle pass).
#[derive(Debug, Default)]
pub struct MatchCaches {
    /// Element → `[index, index from end, of-type index, of-type index from end]` (1-based).
    nth: HashMap<NodeId, [u32; 4]>,
    /// `(element, selector list)` → `(index, index from end)` among siblings matching the list.
    nth_of: HashMap<(NodeId, usize), (u32, u32)>,
    /// `(anchor, :has() list)` → result.
    has: HashMap<(NodeId, usize), bool>,
    /// `(element, relative selector)` → whether some strict descendant
    /// matches, for `:has(<compound>)` (descendant searches memoized
    /// across nested anchors).
    has_subtree: HashMap<(NodeId, usize), bool>,
    /// `<select>` → its selected option when the selectedness algorithm
    /// picks one by default.
    select_default: HashMap<NodeId, Option<NodeId>>,
    /// Form owner → its default button.
    default_button: HashMap<NodeId, Option<NodeId>>,
    /// `(form owner, radio group name)` → whether some radio in it is checked.
    radio_group_checked: HashMap<(Option<NodeId>, Box<str>), bool>,
    /// Form or fieldset → whether some control in it is invalid.
    group_invalid: HashMap<NodeId, bool>,
}

impl MatchCaches {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.nth.clear();
        self.nth_of.clear();
        self.has.clear();
        self.has_subtree.clear();
        self.select_default.clear();
        self.default_button.clear();
        self.radio_group_checked.clear();
        self.group_invalid.clear();
    }
}

/// Everything selector matching needs besides the selector and element.
pub struct MatchingContext<'a> {
    pub doc: &'a Document,
    /// Quirks mode: class and id selectors match ASCII case-insensitively
    /// (HTML §4.16.2, Selectors 4 §6.6/§6.7).
    pub quirks: bool,
    /// The elements matched are in an HTML document (the HTML case rules,
    /// [`html_case_rules`]).
    pub html_document: bool,
    /// The `:scope` element (`None`: the root element).
    pub scope: Option<NodeId>,
    /// Match `.0` as if its state were `.1` (state invalidation compares
    /// the old and new state).
    pub(crate) state_override: Option<(NodeId, ElementState)>,
    has_anchor: Option<NodeId>,
    caches: &'a mut MatchCaches,
}

impl<'a> MatchingContext<'a> {
    /// A context for matching elements of the document `doc` was loaded
    /// as (its root).
    pub fn new(doc: &'a Document, caches: &'a mut MatchCaches) -> Self {
        let quirks = doc.quirks_mode() == ferrite_dom::QuirksMode::Quirks;
        Self {
            doc,
            quirks,
            html_document: doc.kind == DocumentKind::Html,
            scope: None,
            state_override: None,
            has_anchor: None,
            caches,
        }
    }

    /// A context for matching elements of `node`'s tree, which may belong
    /// to a document script created (its type and mode apply; every node
    /// of a tree shares one node document).
    pub fn for_tree(doc: &'a Document, node: NodeId, caches: &'a mut MatchCaches) -> Self {
        let mut cx = Self::new(doc, caches);
        cx.quirks = doc.quirks_mode_of(node) == ferrite_dom::QuirksMode::Quirks;
        cx.html_document = doc.kind_of(node) == DocumentKind::Html;
        cx
    }
}

/// Whether `element` matches `sel` (ignoring its pseudo-element, which the
/// caller selects by rule map).
pub fn matches_complex(
    sel: &ComplexSelector,
    element: NodeId,
    cx: &mut MatchingContext<'_>,
) -> bool {
    if sel.flags.contains(SelectorFlags::NEVER) {
        return false;
    }
    matches!(match_from(sel, 0, element, cx), Outcome::Matched)
}

/// Whether `element` matches any selector of `list`.
pub fn matches_list(list: &SelectorList, element: NodeId, cx: &mut MatchingContext<'_>) -> bool {
    list.iter().any(|s| matches_complex(s, element, cx))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Matched,
    RestartFromClosestLaterSibling,
    RestartFromClosestDescendant,
    NotMatchedGlobally,
}

fn next_element(doc: &Document, e: NodeId, comb: Combinator) -> Option<NodeId> {
    match comb {
        Combinator::Child | Combinator::Descendant => doc.parent_element(e),
        Combinator::NextSibling | Combinator::LaterSibling => prev_element_sibling(doc, e),
    }
}

fn prev_element_sibling(doc: &Document, e: NodeId) -> Option<NodeId> {
    let mut cur = doc.prev_sibling(e);
    while let Some(c) = cur {
        if doc.is_element(c) {
            return Some(c);
        }
        cur = doc.prev_sibling(c);
    }
    None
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

/// Match compounds `idx..` with `compounds[idx]` against `element`.
fn match_from(
    sel: &ComplexSelector,
    idx: usize,
    element: NodeId,
    cx: &mut MatchingContext<'_>,
) -> Outcome {
    let Some(compound) = sel.compounds.get(idx) else {
        return Outcome::Matched;
    };
    if !matches_compound(compound, element, cx) {
        return Outcome::RestartFromClosestLaterSibling;
    }
    let Some(comb) = compound.combinator else {
        return Outcome::Matched;
    };
    let not_found = if comb.is_sibling() {
        Outcome::RestartFromClosestDescendant
    } else {
        Outcome::NotMatchedGlobally
    };
    let mut next = next_element(cx.doc, element, comb);
    loop {
        let Some(e) = next else {
            return not_found;
        };
        let r = match_from(sel, idx + 1, e, cx);
        match (r, comb) {
            (Outcome::Matched | Outcome::NotMatchedGlobally, _) | (_, Combinator::NextSibling) => {
                return r;
            }
            (_, Combinator::Child) => return Outcome::RestartFromClosestDescendant,
            (Outcome::RestartFromClosestDescendant, Combinator::LaterSibling) => return r,
            _ => {}
        }
        next = next_element(cx.doc, e, comb);
    }
}

/// Whether `element` matches every simple selector of `compound`.
pub(crate) fn matches_compound(
    compound: &Compound,
    element: NodeId,
    cx: &mut MatchingContext<'_>,
) -> bool {
    let doc = cx.doc;
    let Some(data) = doc.element(element) else {
        return false;
    };
    compound
        .simples
        .iter()
        .all(|s| matches_simple(s, element, data, cx))
}

#[inline]
fn is_html(data: &ElementData) -> bool {
    data.name.ns == Namespace::Html
}

/// Whether the HTML case rules apply to `data` (HTML §4.16.2
/// "Case-sensitivity of selectors"; Selectors 4 §5.1, §6.1): only to HTML
/// elements in HTML documents. In XML documents (XHTML included) type
/// selectors and attribute names match case-sensitively, and the HTML
/// list of case-insensitive attribute values does not apply.
#[inline]
fn html_case_rules(data: &ElementData, cx: &MatchingContext<'_>) -> bool {
    is_html(data) && cx.html_document
}

fn matches_simple(s: &Simple, e: NodeId, data: &ElementData, cx: &mut MatchingContext<'_>) -> bool {
    match s {
        Simple::LocalName { name, lower } => {
            if html_case_rules(data, cx) {
                data.name.local == *lower
            } else {
                data.name.local == *name
            }
        }
        Simple::Namespace(ns) => data.name.ns == *ns,
        Simple::Id(id) => data.id.as_ref().is_some_and(|v| {
            if cx.quirks {
                v.eq_ignore_ascii_case(id)
            } else {
                v == id
            }
        }),
        Simple::Class(class) => {
            if cx.quirks {
                data.classes.iter().any(|c| c.eq_ignore_ascii_case(class))
            } else {
                data.has_class(class)
            }
        }
        Simple::Attr(a) => matches_attribute(a, data, html_case_rules(data, cx)),
        Simple::PseudoClass(pc) => matches_pseudo_class(*pc, e, data, cx),
        Simple::Nth(nth) => matches_nth(nth, e, cx),
        Simple::Is(_, list) => matches_list(list, e, cx),
        Simple::Not(list) => !matches_list(list, e, cx),
        Simple::Has(list) => matches_has(list, e, cx),
        Simple::Lang(ranges) => {
            let lang = element_language(cx.doc, e);
            ranges.iter().any(|r| language_range_matches(r, lang))
        }
        Simple::Dir(d) => d.is_some_and(|d| directionality(cx.doc, e) == d),
        Simple::RelativeAnchor => cx.has_anchor == Some(e),
        Simple::Never(_) => false,
    }
}

// --- attributes (§6) -------------------------------------------------------------

/// `html`: the HTML case rules apply ([`html_case_rules`]).
fn matches_attribute(a: &AttrSelector, data: &ElementData, html: bool) -> bool {
    let name = if html { &a.lower } else { &a.local };
    let insensitive = match a.case {
        AttrCase::Sensitive => false,
        AttrCase::Insensitive => true,
        AttrCase::HtmlLegacy => html,
    };
    let check = |v: &str| attr_value_matches(a.op, &a.value, v, insensitive);
    match &a.ns {
        AttrNamespace::None => data
            .attrs
            .iter()
            .find(|x| x.name.ns == Namespace::None && x.name.local == *name)
            .is_some_and(|x| check(&x.value)),
        AttrNamespace::Any => data
            .attrs
            .iter()
            .any(|x| x.name.local == *name && check(&x.value)),
        AttrNamespace::Is(ns) => data
            .attrs
            .iter()
            .find(|x| x.name.ns == *ns && x.name.local == *name)
            .is_some_and(|x| check(&x.value)),
    }
}

fn eq_case(a: &str, b: &str, insensitive: bool) -> bool {
    if insensitive {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn attr_value_matches(op: AttrOperator, want: &str, value: &str, insensitive: bool) -> bool {
    let starts = |v: &str, p: &str| {
        v.len() >= p.len() && v.get(..p.len()).is_some_and(|s| eq_case(s, p, insensitive))
    };
    let ends = |v: &str, p: &str| {
        v.len() >= p.len()
            && v.get(v.len() - p.len()..)
                .is_some_and(|s| eq_case(s, p, insensitive))
    };
    match op {
        AttrOperator::Exists => true,
        AttrOperator::Equals => eq_case(value, want, insensitive),
        AttrOperator::Includes => {
            !want.is_empty()
                && !want.contains(is_document_whitespace)
                && value
                    .split(is_document_whitespace)
                    .any(|w| eq_case(w, want, insensitive))
        }
        AttrOperator::DashMatch => {
            eq_case(value, want, insensitive)
                || (starts(value, want) && value.as_bytes().get(want.len()) == Some(&b'-'))
        }
        AttrOperator::Prefix => !want.is_empty() && starts(value, want),
        AttrOperator::Suffix => !want.is_empty() && ends(value, want),
        AttrOperator::Substring => {
            !want.is_empty()
                && if insensitive {
                    value
                        .to_ascii_lowercase()
                        .contains(&want.to_ascii_lowercase())
                } else {
                    value.contains(want)
                }
        }
    }
}

/// Document white space (Selectors 4 §3.6: ASCII whitespace for HTML).
fn is_document_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}')
}

// --- structural (§14) -------------------------------------------------------------

/// `[index, index from end, of-type index, of-type index from end]`.
fn child_indices(e: NodeId, cx: &mut MatchingContext<'_>) -> [u32; 4] {
    if let Some(v) = cx.caches.nth.get(&e) {
        return *v;
    }
    let doc = cx.doc;
    let Some(parent) = doc.parent(e) else {
        return [1, 1, 1, 1];
    };
    // One pass over the siblings fills the cache for all of them.
    let kids: Vec<NodeId> = doc.element_children(parent).collect();
    let n = u32::try_from(kids.len()).unwrap_or(u32::MAX);
    let mut seen: HashMap<(&Namespace, &Atom), u32> = HashMap::new();
    let mut partial: Vec<(NodeId, u32, u32)> = Vec::with_capacity(kids.len());
    for (i, &k) in kids.iter().enumerate() {
        let Some(d) = doc.element(k) else { continue };
        let c = seen.entry((&d.name.ns, &d.name.local)).or_insert(0);
        *c += 1;
        partial.push((k, u32::try_from(i + 1).unwrap_or(u32::MAX), *c));
    }
    let mut result = [1, 1, 1, 1];
    for (k, idx, type_idx) in partial {
        let Some(d) = doc.element(k) else { continue };
        let total = seen.get(&(&d.name.ns, &d.name.local)).copied().unwrap_or(1);
        let v = [
            idx,
            n.saturating_sub(idx) + 1,
            type_idx,
            total.saturating_sub(type_idx) + 1,
        ];
        if k == e {
            result = v;
        }
        cx.caches.nth.insert(k, v);
    }
    result
}

fn nth_of_indices(
    e: NodeId,
    of: &SelectorList,
    cx: &mut MatchingContext<'_>,
) -> Option<(u32, u32)> {
    let key = (e, of.key());
    if let Some(v) = cx.caches.nth_of.get(&key) {
        return Some(*v);
    }
    let doc = cx.doc;
    let parent = doc.parent(e)?;
    let kids: Vec<NodeId> = doc.element_children(parent).collect();
    let mut matching: Vec<NodeId> = Vec::new();
    for k in kids {
        if matches_list(of, k, cx) {
            matching.push(k);
        }
    }
    let n = u32::try_from(matching.len()).unwrap_or(u32::MAX);
    let mut result = None;
    for (i, k) in matching.into_iter().enumerate() {
        let idx = u32::try_from(i + 1).unwrap_or(u32::MAX);
        let v = (idx, n.saturating_sub(idx) + 1);
        if k == e {
            result = Some(v);
        }
        cx.caches.nth_of.insert((k, of.key()), v);
    }
    result
}

fn matches_nth(nth: &NthSelector, e: NodeId, cx: &mut MatchingContext<'_>) -> bool {
    let index = match (&nth.of, nth.kind) {
        (Some(of), NthKind::Child | NthKind::LastChild) => {
            // An element that does not match S is not counted (and does
            // not match).
            let Some((idx, last)) = nth_of_indices(e, of, cx) else {
                return false;
            };
            if nth.kind == NthKind::Child {
                idx
            } else {
                last
            }
        }
        _ => {
            let v = child_indices(e, cx);
            match nth.kind {
                NthKind::Child => v[0],
                NthKind::LastChild => v[1],
                NthKind::OfType => v[2],
                NthKind::LastOfType => v[3],
            }
        }
    };
    nth.matches_index(i32::try_from(index).unwrap_or(i32::MAX))
}

fn is_first_child(doc: &Document, e: NodeId) -> bool {
    prev_element_sibling(doc, e).is_none()
}

fn is_last_child(doc: &Document, e: NodeId) -> bool {
    next_element_sibling(doc, e).is_none()
}

/// `:empty` (§14.2): no children except comments, processing instructions
/// and text consisting only of document white space.
fn is_empty(doc: &Document, e: NodeId) -> bool {
    doc.children(e).all(|c| match &doc.node(c).data {
        NodeData::Element(_) => false,
        NodeData::Text(t) => t.chars().all(is_document_whitespace),
        _ => true,
    })
}

// --- :has() (§4.5) ------------------------------------------------------------------

fn matches_has(list: &SelectorList, anchor: NodeId, cx: &mut MatchingContext<'_>) -> bool {
    let key = (anchor, list.key());
    if let Some(&r) = cx.caches.has.get(&key) {
        return r;
    }
    let saved = cx.has_anchor.replace(anchor);
    let result = list.iter().any(|rel| has_relative(rel, anchor, cx));
    cx.has_anchor = saved;
    cx.caches.has.insert(key, result);
    result
}

fn has_relative(rel: &ComplexSelector, anchor: NodeId, cx: &mut MatchingContext<'_>) -> bool {
    let n = rel.compounds.len();
    if n < 2 {
        return false;
    }
    let leading = rel
        .compounds
        .get(n - 2)
        .and_then(|c| c.combinator)
        .unwrap_or(Combinator::Descendant);
    let inner = rel.compounds.get(..n - 2).unwrap_or_default();
    let any_descendant = leading == Combinator::Descendant
        || inner
            .iter()
            .any(|c| c.combinator == Some(Combinator::Descendant));
    let child_steps = usize::from(leading == Combinator::Child)
        + inner
            .iter()
            .filter(|c| c.combinator == Some(Combinator::Child))
            .count();
    let doc = cx.doc;
    if leading == Combinator::Descendant
        && inner.is_empty()
        && let Some(target) = rel.compounds.first()
    {
        return has_descendant_matching(rel, target, anchor, cx);
    }
    if leading.is_sibling() {
        let deeper = child_steps > 0 || any_descendant;
        let mut sib = next_element_sibling(doc, anchor);
        while let Some(s) = sib {
            if matches_complex(rel, s, cx) {
                return true;
            }
            if deeper && search_subtree(rel, s, usize::MAX, cx) {
                return true;
            }
            if leading == Combinator::NextSibling
                && !inner
                    .iter()
                    .any(|c| c.combinator.is_some_and(Combinator::is_sibling))
                && !deeper
            {
                break;
            }
            sib = next_element_sibling(doc, s);
        }
        false
    } else {
        let max_depth = if any_descendant {
            usize::MAX
        } else {
            child_steps
        };
        search_subtree(rel, anchor, max_depth, cx)
    }
}

/// `:has(X)` for a single compound `X`: whether a strict descendant of
/// `anchor` matches `X`. Whether an element matches `X` does not depend on
/// the anchor, so every subtree searched without a match is remembered as
/// such (and every ancestor of a match as having one): nested anchors
/// (`div:has(.x)` on a 100k-deep chain) cost linear time overall.
fn has_descendant_matching(
    rel: &ComplexSelector,
    target: &Compound,
    anchor: NodeId,
    cx: &mut MatchingContext<'_>,
) -> bool {
    enum Step {
        Enter(NodeId),
        Exit(NodeId),
    }
    let key = std::ptr::from_ref(rel) as usize;
    if let Some(&v) = cx.caches.has_subtree.get(&(anchor, key)) {
        return v;
    }
    let doc = cx.doc;
    let mut stack: Vec<Step> = doc.element_children(anchor).map(Step::Enter).collect();
    stack.reverse();
    let mut found_under: Option<NodeId> = None;
    while let Some(step) = stack.pop() {
        match step {
            Step::Exit(e) => {
                cx.caches.has_subtree.insert((e, key), false);
            }
            Step::Enter(e) => {
                if matches_compound(target, e, cx) {
                    found_under = doc.parent_element(e);
                    break;
                }
                match cx.caches.has_subtree.get(&(e, key)) {
                    Some(true) => {
                        found_under = Some(e);
                        break;
                    }
                    Some(false) => continue,
                    None => {}
                }
                stack.push(Step::Exit(e));
                let start = stack.len();
                stack.extend(doc.element_children(e).map(Step::Enter));
                if let Some(s) = stack.get_mut(start..) {
                    s.reverse();
                }
            }
        }
    }
    let Some(mut cur) = found_under else {
        cx.caches.has_subtree.insert((anchor, key), false);
        return false;
    };
    // Every element from the match's parent up to the anchor has a match
    // below it.
    loop {
        cx.caches.has_subtree.insert((cur, key), true);
        if cur == anchor {
            break;
        }
        match doc.parent_element(cur) {
            Some(p) => cur = p,
            None => break,
        }
    }
    true
}

/// Whether some strict descendant of `root` within `max_depth` levels
/// matches `rel`.
fn search_subtree(
    rel: &ComplexSelector,
    root: NodeId,
    max_depth: usize,
    cx: &mut MatchingContext<'_>,
) -> bool {
    let doc = cx.doc;
    let mut stack: Vec<(NodeId, usize)> = doc.element_children(root).map(|c| (c, 1usize)).collect();
    stack.reverse();
    while let Some((e, depth)) = stack.pop() {
        if matches_complex(rel, e, cx) {
            return true;
        }
        if depth < max_depth {
            let start = stack.len();
            stack.extend(doc.element_children(e).map(|c| (c, depth + 1)));
            if let Some(s) = stack.get_mut(start..) {
                s.reverse();
            }
        }
    }
    false
}

// --- language (§7.2) -----------------------------------------------------------------

/// The content language of `e` (HTML §3.2.6.2): the nearest `xml:lang` or
/// `lang` attribute; `""` when unknown.
pub fn element_language(doc: &Document, e: NodeId) -> &str {
    for a in doc.ancestors(e) {
        let Some(d) = doc.element(a) else { continue };
        if let Some(v) = d.get_attr_ns(&Namespace::Xml, &atoms::LANG) {
            return v;
        }
        if matches!(
            d.name.ns,
            Namespace::Html | Namespace::Svg | Namespace::MathMl
        ) && let Some(v) = d.get_attr(&atoms::LANG)
        {
            return v;
        }
    }
    ""
}

/// `:lang()` matching of one language range (§7.2): extended filtering
/// (RFC 4647 §3.3.2) with implicit wildcards; `""` matches only untagged
/// content; `*` matches any tagged content.
pub fn language_range_matches(range: &str, lang: &str) -> bool {
    if range.is_empty() {
        return lang.is_empty();
    }
    if lang.is_empty() {
        return false;
    }
    let mut r = range.split('-');
    let mut t = lang.split('-');
    let (Some(r0), Some(t0)) = (r.next(), t.next()) else {
        return false;
    };
    if r0 != "*" && !r0.eq_ignore_ascii_case(t0) {
        return false;
    }
    let mut cur = t.next();
    for rs in r {
        if rs == "*" {
            continue;
        }
        loop {
            match cur {
                None => return false,
                Some(ts) if ts.eq_ignore_ascii_case(rs) => {
                    cur = t.next();
                    break;
                }
                Some(ts) if ts.len() == 1 => return false,
                Some(_) => cur = t.next(),
            }
        }
    }
    true
}

// --- directionality (HTML §3.2.6.4) ---------------------------------------------------

fn dir_attr(d: &ElementData) -> Option<&str> {
    d.get_attr(&atoms::DIR)
}

/// The directionality of `e` (HTML §3.2.6.4 "the directionality").
pub fn directionality(doc: &Document, e: NodeId) -> TextDirection {
    for a in doc.ancestors(e) {
        let Some(d) = doc.element(a) else { break };
        if !is_html(d) {
            continue;
        }
        let dir = dir_attr(d);
        let auto = match dir {
            Some(v) if v.eq_ignore_ascii_case("ltr") => return TextDirection::Ltr,
            Some(v) if v.eq_ignore_ascii_case("rtl") => return TextDirection::Rtl,
            Some(v) if v.eq_ignore_ascii_case("auto") => true,
            _ => d.name.local == atoms::BDI,
        };
        if auto {
            if let Some(dir) = auto_directionality(doc, a, d) {
                return dir;
            }
            continue;
        }
        if dir.is_none()
            && d.name.local == atoms::INPUT
            && d.get_attr(&atoms::TYPE)
                .is_some_and(|t| t.eq_ignore_ascii_case("tel"))
        {
            return TextDirection::Ltr;
        }
        // No (or an invalid) dir attribute: the parent's directionality.
    }
    TextDirection::Ltr
}

fn strong_direction(c: char) -> Option<TextDirection> {
    use unicode_bidi::BidiClass;
    match unicode_bidi::bidi_class(c) {
        BidiClass::L => Some(TextDirection::Ltr),
        BidiClass::R | BidiClass::AL => Some(TextDirection::Rtl),
        _ => None,
    }
}

fn first_strong(text: &str) -> Option<TextDirection> {
    text.chars().find_map(strong_direction)
}

/// HTML §3.2.6.4 "auto directionality": `None` when no strong character
/// decides (the caller then uses the parent's directionality).
fn auto_directionality(doc: &Document, e: NodeId, d: &ElementData) -> Option<TextDirection> {
    if d.name.local == atoms::TEXTAREA {
        return first_strong(&doc.text_content(e));
    }
    if d.name.local == atoms::INPUT {
        return d.get_attr(&atoms::VALUE).and_then(first_strong);
    }
    // Text descendants, skipping bdi/script/style/textarea and elements
    // with a valid dir attribute (iterative pre-order walk).
    let mut stack: Vec<NodeId> = doc.children(e).collect();
    stack.reverse();
    while let Some(n) = stack.pop() {
        match &doc.node(n).data {
            NodeData::Text(t) => {
                if let Some(dir) = first_strong(t) {
                    return Some(dir);
                }
            }
            NodeData::Element(c) => {
                let skip = is_html(c)
                    && (c.name.local == atoms::BDI
                        || c.name.local == atoms::SCRIPT
                        || c.name.local == atoms::STYLE
                        || c.name.local == atoms::TEXTAREA
                        || dir_attr(c).is_some_and(|v| {
                            ["ltr", "rtl", "auto"]
                                .iter()
                                .any(|k| v.eq_ignore_ascii_case(k))
                        }));
                if !skip {
                    let start = stack.len();
                    stack.extend(doc.children(n));
                    if let Some(s) = stack.get_mut(start..) {
                        s.reverse();
                    }
                }
            }
            _ => {}
        }
    }
    None
}

// --- forms (HTML §4.16.3, §4.10) --------------------------------------------------------

/// The `type` state of an `<input>` (HTML §4.10.5), ASCII-lowercased;
/// missing or invalid values are `text`.
pub(crate) fn input_type(d: &ElementData) -> &'static str {
    const TYPES: &[&str] = &[
        "hidden",
        "text",
        "search",
        "tel",
        "url",
        "email",
        "password",
        "date",
        "month",
        "week",
        "time",
        "datetime-local",
        "number",
        "range",
        "color",
        "checkbox",
        "radio",
        "file",
        "submit",
        "image",
        "reset",
        "button",
    ];
    let Some(t) = d.get_attr(&atoms::TYPE) else {
        return "text";
    };
    TYPES
        .iter()
        .find(|k| t.eq_ignore_ascii_case(k))
        .copied()
        .unwrap_or("text")
}

fn is_html_named(d: &ElementData, local: &Atom) -> bool {
    is_html(d) && d.name.local == *local
}

fn local_is(d: &ElementData, names: &[Atom]) -> bool {
    is_html(d) && names.contains(&d.name.local)
}

/// Elements that `:enabled`/`:disabled` apply to.
fn is_enableable(d: &ElementData) -> bool {
    local_is(
        d,
        &[
            atoms::BUTTON,
            atoms::INPUT,
            atoms::SELECT,
            atoms::TEXTAREA,
            atoms::OPTGROUP,
            atoms::OPTION,
            atoms::FIELDSET,
        ],
    )
}

/// The first `legend` child of the disabled fieldsets a walk over many
/// controls has met, so each fieldset's children are scanned once (see
/// [`is_disabled_cached`]).
pub type FirstLegends = HashMap<NodeId, Option<NodeId>>;

/// HTML §4.10.18.5 "actually disabled" (plus optgroup/option/fieldset rules).
pub fn is_disabled(doc: &Document, e: NodeId, d: &ElementData) -> bool {
    is_disabled_cached(doc, e, d, &mut FirstLegends::new())
}

/// [`is_disabled`] for a walk over many elements: `legends` remembers the
/// first legend of each disabled fieldset, so a fieldset with thousands of
/// controls is scanned once, not once per control.
pub fn is_disabled_cached(
    doc: &Document,
    e: NodeId,
    d: &ElementData,
    legends: &mut FirstLegends,
) -> bool {
    if !is_html(d) {
        return false;
    }
    let own = d.has_attr(&atoms::DISABLED);
    let l = &d.name.local;
    if *l == atoms::OPTGROUP {
        own
    } else if *l == atoms::OPTION {
        own || doc
            .parent_element(e)
            .and_then(|p| doc.element(p))
            .is_some_and(|p| is_html_named(p, &atoms::OPTGROUP) && p.has_attr(&atoms::DISABLED))
    } else if local_is(
        d,
        &[
            atoms::BUTTON,
            atoms::INPUT,
            atoms::SELECT,
            atoms::TEXTAREA,
            atoms::FIELDSET,
        ],
    ) {
        own || in_disabled_fieldset(doc, e, legends)
    } else {
        false
    }
}

/// A descendant of a disabled fieldset, not inside its first legend.
fn in_disabled_fieldset(doc: &Document, e: NodeId, legends: &mut FirstLegends) -> bool {
    let mut below = e;
    let mut cur = doc.parent_element(e);
    while let Some(a) = cur {
        if let Some(ad) = doc.element(a)
            && is_html_named(ad, &atoms::FIELDSET)
            && ad.has_attr(&atoms::DISABLED)
        {
            // Only a legend child can be the first legend: most controls
            // need no scan of the fieldset's children.
            let is_legend = doc
                .element(below)
                .is_some_and(|bd| is_html_named(bd, &atoms::LEGEND));
            if !is_legend {
                return true;
            }
            let first_legend = *legends.entry(a).or_insert_with(|| {
                doc.element_children(a).find(|&c| {
                    doc.element(c)
                        .is_some_and(|cd| is_html_named(cd, &atoms::LEGEND))
                })
            });
            if first_legend != Some(below) {
                return true;
            }
        }
        below = a;
        cur = doc.parent_element(a);
    }
    false
}

fn input_checkedness(d: &ElementData) -> bool {
    // ElementState::CHECKED marks checkedness differing from the attribute.
    d.has_attr(&atoms::CHECKED) != d.state.contains(ElementState::CHECKED)
}

/// The `<select>` an option belongs to (parent, or grandparent through an
/// optgroup).
fn owner_select(doc: &Document, option: NodeId) -> Option<NodeId> {
    let p = doc.parent_element(option)?;
    let pd = doc.element(p)?;
    if is_html_named(pd, &atoms::SELECT) {
        return Some(p);
    }
    if is_html_named(pd, &atoms::OPTGROUP) {
        let g = doc.parent_element(p)?;
        if doc
            .element(g)
            .is_some_and(|gd| is_html_named(gd, &atoms::SELECT))
        {
            return Some(g);
        }
    }
    None
}

fn select_options(doc: &Document, select: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    for c in doc.element_children(select) {
        let Some(cd) = doc.element(c) else { continue };
        if is_html_named(cd, &atoms::OPTION) {
            out.push(c);
        } else if is_html_named(cd, &atoms::OPTGROUP) {
            out.extend(doc.element_children(c).filter(|&o| {
                doc.element(o)
                    .is_some_and(|od| is_html_named(od, &atoms::OPTION))
            }));
        }
    }
    out
}

/// HTML §4.10.10 "selectedness setting algorithm" for single selects: the
/// last option with `selected`, else the first non-disabled option.
fn select_default_option(
    doc: &Document,
    select: NodeId,
    cx: &mut MatchingContext<'_>,
) -> Option<NodeId> {
    if let Some(v) = cx.caches.select_default.get(&select) {
        return *v;
    }
    let sd = doc.element(select)?;
    let display_size = sd
        .get_attr(&atoms::SIZE)
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(1);
    let opts = select_options(doc, select);
    let result = if sd.has_attr(&atoms::MULTIPLE) || display_size > 1 {
        None
    } else {
        opts.iter()
            .rev()
            .find(|&&o| {
                doc.element(o)
                    .is_some_and(|od| od.has_attr(&atoms::SELECTED))
            })
            .copied()
            .or_else(|| {
                opts.iter()
                    .find(|&&o| doc.element(o).is_some_and(|od| !is_disabled(doc, o, od)))
                    .copied()
            })
    };
    cx.caches.select_default.insert(select, result);
    result
}

fn option_selectedness(
    doc: &Document,
    e: NodeId,
    d: &ElementData,
    cx: &mut MatchingContext<'_>,
) -> bool {
    match owner_select(doc, e) {
        Some(select) => {
            let multi = doc.element(select).is_some_and(|sd| {
                sd.has_attr(&atoms::MULTIPLE)
                    || sd
                        .get_attr(&atoms::SIZE)
                        .and_then(|s| s.trim().parse::<u32>().ok())
                        .is_some_and(|n| n > 1)
            });
            if multi {
                d.has_attr(&atoms::SELECTED)
            } else {
                select_default_option(doc, select, cx) == Some(e)
            }
        }
        None => d.has_attr(&atoms::SELECTED),
    }
}

/// The form owner (HTML §4.10.17.3): the `form` attribute's target, the
/// parser-set owner, or the nearest ancestor form.
fn form_owner(doc: &Document, e: NodeId, d: &ElementData) -> Option<NodeId> {
    if let Some(id) = d.get_attr(&atoms::FORM)
        && !id.is_empty()
    {
        return doc.get_element_by_id(doc.root(), id).filter(|&f| {
            doc.element(f)
                .is_some_and(|fd| is_html_named(fd, &atoms::FORM))
        });
    }
    if let Some(f) = d.form_owner {
        return Some(f);
    }
    doc.ancestors(e).skip(1).find(|&a| {
        doc.element(a)
            .is_some_and(|ad| is_html_named(ad, &atoms::FORM))
    })
}

fn is_submit_button(d: &ElementData) -> bool {
    if is_html_named(d, &atoms::INPUT) {
        return matches!(input_type(d), "submit" | "image");
    }
    if is_html_named(d, &atoms::BUTTON) {
        return d
            .get_attr(&atoms::TYPE)
            .is_none_or(|t| !t.eq_ignore_ascii_case("button") && !t.eq_ignore_ascii_case("reset"));
    }
    false
}

fn default_button(doc: &Document, form: NodeId, cx: &mut MatchingContext<'_>) -> Option<NodeId> {
    if let Some(v) = cx.caches.default_button.get(&form) {
        return *v;
    }
    let result = doc.descendants(form).skip(1).find(|&n| {
        doc.element(n)
            .is_some_and(|nd| is_submit_button(nd) && form_owner(doc, n, nd) == Some(form))
    });
    cx.caches.default_button.insert(form, result);
    result
}

fn radio_group_has_checked(
    doc: &Document,
    e: NodeId,
    d: &ElementData,
    cx: &mut MatchingContext<'_>,
) -> bool {
    let Some(name) = d.get_attr(&atoms::NAME).filter(|n| !n.is_empty()) else {
        return input_checkedness(d);
    };
    let form = form_owner(doc, e, d);
    let key = (form, Box::<str>::from(name));
    if let Some(&v) = cx.caches.radio_group_checked.get(&key) {
        return v;
    }
    let root = form.unwrap_or_else(|| doc.ancestors(e).last().unwrap_or(e));
    let v = doc.descendants(root).any(|n| {
        doc.element(n).is_some_and(|nd| {
            is_html_named(nd, &atoms::INPUT)
                && input_type(nd) == "radio"
                && nd.get_attr(&atoms::NAME) == Some(name)
                && form_owner(doc, n, nd) == form
                && input_checkedness(nd)
        })
    });
    cx.caches.radio_group_checked.insert(key, v);
    v
}

/// Input types the `required` attribute applies to.
fn required_applies(t: &str) -> bool {
    !matches!(
        t,
        "hidden" | "range" | "color" | "submit" | "image" | "reset" | "button"
    )
}

/// Input types the `readonly` attribute applies to.
fn readonly_applies(t: &str) -> bool {
    matches!(
        t,
        "text"
            | "search"
            | "url"
            | "tel"
            | "email"
            | "password"
            | "date"
            | "month"
            | "week"
            | "time"
            | "datetime-local"
            | "number"
    )
}

fn placeholder_applies(t: &str) -> bool {
    matches!(
        t,
        "text" | "search" | "url" | "tel" | "email" | "password" | "number"
    )
}

/// Whether the element is (inside) an editing host (`contenteditable`).
fn is_editable(doc: &Document, e: NodeId) -> bool {
    for a in doc.ancestors(e) {
        let Some(d) = doc.element(a) else { break };
        if !is_html(d) {
            continue;
        }
        if let Some(v) = d.get_attr(&atoms::CONTENTEDITABLE) {
            let v = v.trim();
            if v.is_empty()
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("plaintext-only")
            {
                return true;
            }
            if v.eq_ignore_ascii_case("false") {
                return false;
            }
        }
    }
    false
}

fn is_read_write(doc: &Document, e: NodeId, d: &ElementData) -> bool {
    if is_html_named(d, &atoms::INPUT) {
        return readonly_applies(input_type(d))
            && !d.has_attr(&atoms::READONLY)
            && !is_disabled(doc, e, d);
    }
    if is_html_named(d, &atoms::TEXTAREA) {
        return !d.has_attr(&atoms::READONLY) && !is_disabled(doc, e, d);
    }
    is_editable(doc, e)
}

fn placeholder_shown(doc: &Document, e: NodeId, d: &ElementData) -> bool {
    if d.state.contains(ElementState::DIRTY_VALUE) {
        return d.state.contains(ElementState::PLACEHOLDER_SHOWN);
    }
    if !d.has_attr(&atoms::PLACEHOLDER) {
        return false;
    }
    if is_html_named(d, &atoms::INPUT) {
        placeholder_applies(input_type(d)) && d.get_attr(&atoms::VALUE).is_none_or(str::is_empty)
    } else if is_html_named(d, &atoms::TEXTAREA) {
        doc.text_content(e).is_empty()
    } else {
        false
    }
}

/// Validity as far as it is knowable without a value model (M5):
/// `Some(valid)` for candidates for constraint validation, `None` otherwise.
fn validity(
    doc: &Document,
    e: NodeId,
    d: &ElementData,
    cx: &mut MatchingContext<'_>,
) -> Option<bool> {
    if !is_html(d) || is_disabled(doc, e, d) {
        return None;
    }
    if doc.ancestors(e).skip(1).any(|a| {
        doc.element(a)
            .is_some_and(|ad| is_html_named(ad, &atoms::DATALIST))
    }) {
        return None;
    }
    let required = d.has_attr(&atoms::REQUIRED);
    let l = &d.name.local;
    if *l == atoms::INPUT {
        let t = input_type(d);
        if matches!(t, "hidden" | "reset" | "button")
            || (readonly_applies(t) && d.has_attr(&atoms::READONLY))
        {
            return None;
        }
        if matches!(t, "submit" | "image") {
            return Some(true);
        }
        let value = d.get_attr(&atoms::VALUE).unwrap_or("");
        let missing = required
            && required_applies(t)
            && match t {
                "checkbox" => !input_checkedness(d),
                "radio" => !radio_group_has_checked(doc, e, d, cx),
                "file" => true,
                _ => value.is_empty(),
            };
        Some(!missing && range_state(d) != Some(false))
    } else if *l == atoms::TEXTAREA {
        if d.has_attr(&atoms::READONLY) {
            return None;
        }
        Some(!(required && doc.text_content(e).is_empty()))
    } else if *l == atoms::SELECT {
        if !required {
            return Some(true);
        }
        let selected = select_options(doc, e)
            .into_iter()
            .filter(|&o| {
                doc.element(o)
                    .is_some_and(|od| option_selectedness(doc, o, od, cx))
            })
            .collect::<Vec<_>>();
        // A required single select whose selected option is the
        // placeholder label option (first option, empty value) is missing.
        let missing = selected.is_empty()
            || selected.iter().all(|&o| {
                doc.element(o)
                    .and_then(|od| od.get_attr(&atoms::VALUE).map(str::is_empty))
                    .unwrap_or_else(|| doc.text_content(o).trim().is_empty())
            });
        Some(!missing)
    } else if *l == atoms::BUTTON {
        is_submit_button(d).then_some(true)
    } else if *l == atoms::FORM || *l == atoms::FIELDSET {
        Some(!group_has_invalid(doc, e, cx))
    } else {
        None
    }
}

fn group_has_invalid(doc: &Document, group: NodeId, cx: &mut MatchingContext<'_>) -> bool {
    if let Some(&v) = cx.caches.group_invalid.get(&group) {
        return v;
    }
    let mut invalid = false;
    let ids: Vec<NodeId> = doc.descendants(group).skip(1).collect();
    for n in ids {
        let Some(nd) = doc.element(n) else { continue };
        if local_is(nd, &[atoms::FORM, atoms::FIELDSET]) {
            continue;
        }
        if validity(doc, n, nd, cx) == Some(false) {
            invalid = true;
            break;
        }
    }
    cx.caches.group_invalid.insert(group, invalid);
    invalid
}

/// `Some(in range)` for number/range inputs with a min or max.
fn range_state(d: &ElementData) -> Option<bool> {
    if !is_html_named(d, &atoms::INPUT) || !matches!(input_type(d), "number" | "range") {
        return None;
    }
    let parse = |a: &Atom| {
        d.get_attr(a)
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
    };
    let (min, max) = (parse(&atoms::MIN), parse(&atoms::MAX));
    if min.is_none() && max.is_none() {
        return None;
    }
    let Some(v) = parse(&atoms::VALUE) else {
        return Some(true);
    };
    Some(min.is_none_or(|m| v >= m) && max.is_none_or(|m| v <= m))
}

fn is_link(d: &ElementData) -> bool {
    match d.name.ns {
        Namespace::Html => {
            (d.name.local == atoms::A || d.name.local == atoms::AREA) && d.has_attr(&atoms::HREF)
        }
        Namespace::Svg => {
            d.name.local == atoms::A
                && (d.has_attr(&atoms::HREF)
                    || d.get_attr_ns(&Namespace::XLink, &atoms::HREF).is_some())
        }
        _ => false,
    }
}

/// HTML §4.13.3 "valid custom element name" (approximate code point check).
fn is_custom_element_name(name: &str) -> bool {
    const RESERVED: &[&str] = &[
        "annotation-xml",
        "color-profile",
        "font-face",
        "font-face-src",
        "font-face-uri",
        "font-face-format",
        "font-face-name",
        "missing-glyph",
    ];
    name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name.contains('-')
        && !name.bytes().any(|b| b.is_ascii_uppercase())
        && !RESERVED.contains(&name)
}

fn matches_pseudo_class(
    pc: PseudoClass,
    e: NodeId,
    d: &ElementData,
    cx: &mut MatchingContext<'_>,
) -> bool {
    use PseudoClass::*;
    let doc = cx.doc;
    let state = match cx.state_override {
        Some((n, s)) if n == e => s,
        _ => d.state,
    };
    match pc {
        Root => doc
            .parent(e)
            .is_some_and(|p| matches!(doc.node(p).data, NodeData::Document)),
        Empty => is_empty(doc, e),
        Scope => match cx.scope {
            Some(s) => s == e,
            None => doc
                .parent(e)
                .is_some_and(|p| matches!(doc.node(p).data, NodeData::Document)),
        },
        // No custom element registry yet: elements with a valid custom
        // element name stay "undefined" (HTML §4.13.6, scripting off).
        Defined => !(is_html(d) && is_custom_element_name(&d.name.local)),
        FirstChild => is_first_child(doc, e),
        LastChild => is_last_child(doc, e),
        OnlyChild => is_first_child(doc, e) && is_last_child(doc, e),
        FirstOfType => child_indices(e, cx)[2] == 1,
        LastOfType => child_indices(e, cx)[3] == 1,
        OnlyOfType => {
            let v = child_indices(e, cx);
            v[2] == 1 && v[3] == 1
        }
        AnyLink | Link => is_link(d),
        Visited => false,
        Target => state.contains(ElementState::TARGET),
        Hover => state.contains(ElementState::HOVER),
        Active => state.contains(ElementState::ACTIVE),
        Focus => state.contains(ElementState::FOCUS),
        FocusVisible => state.contains(ElementState::FOCUS_VISIBLE),
        FocusWithin => state.intersects(ElementState::FOCUS_WITHIN | ElementState::FOCUS),
        Enabled => is_enableable(d) && !is_disabled(doc, e, d),
        Disabled => is_enableable(d) && is_disabled(doc, e, d),
        ReadWrite => is_read_write(doc, e, d),
        ReadOnly => !is_read_write(doc, e, d),
        PlaceholderShown => placeholder_shown(doc, e, d),
        Autofill => state.contains(ElementState::AUTOFILL),
        Checked => {
            if is_html_named(d, &atoms::INPUT) {
                matches!(input_type(d), "checkbox" | "radio") && input_checkedness(d)
            } else if is_html_named(d, &atoms::OPTION) {
                option_selectedness(doc, e, d, cx)
            } else {
                false
            }
        }
        Default => {
            if is_html_named(d, &atoms::INPUT) && matches!(input_type(d), "checkbox" | "radio") {
                d.has_attr(&atoms::CHECKED)
            } else if is_html_named(d, &atoms::OPTION) {
                d.has_attr(&atoms::SELECTED)
            } else if is_submit_button(d) {
                form_owner(doc, e, d).is_some_and(|f| default_button(doc, f, cx) == Some(e))
            } else {
                false
            }
        }
        Indeterminate => {
            if is_html_named(d, &atoms::INPUT) {
                match input_type(d) {
                    "checkbox" => state.contains(ElementState::INDETERMINATE),
                    "radio" => !radio_group_has_checked(doc, e, d, cx),
                    _ => false,
                }
            } else if is_html_named(d, &atoms::PROGRESS) {
                !d.has_attr(&atoms::VALUE)
            } else {
                false
            }
        }
        Valid => validity(doc, e, d, cx) == Some(true),
        Invalid => validity(doc, e, d, cx) == Some(false),
        InRange => range_state(d) == Some(true) && validity(doc, e, d, cx).is_some(),
        OutOfRange => range_state(d) == Some(false) && validity(doc, e, d, cx).is_some(),
        Required => {
            (is_html_named(d, &atoms::INPUT) && required_applies(input_type(d))
                || local_is(d, &[atoms::SELECT, atoms::TEXTAREA]))
                && d.has_attr(&atoms::REQUIRED)
        }
        Optional => {
            (is_html_named(d, &atoms::INPUT) && required_applies(input_type(d))
                || local_is(d, &[atoms::SELECT, atoms::TEXTAREA]))
                && !d.has_attr(&atoms::REQUIRED)
        }
        UserValid => state.contains(ElementState::USER_VALID),
        UserInvalid => state.contains(ElementState::USER_INVALID),
        Open => {
            state.contains(ElementState::OPEN)
                || (local_is(d, &[atoms::DETAILS, atoms::DIALOG]) && d.has_attr(&atoms::OPEN))
        }
        Modal => state.contains(ElementState::MODAL),
        PopoverOpen => state.contains(ElementState::POPOVER_OPEN),
        Fullscreen | PictureInPicture => false,
        // No media playback yet: media elements are paused.
        Paused => local_is(d, &[atoms::AUDIO, atoms::VIDEO]),
        Playing | Seeking | Buffering | Stalled | VolumeLocked => false,
        Muted => local_is(d, &[atoms::AUDIO, atoms::VIDEO]) && d.has_attr(&Atom::from("muted")),
        Host => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SelectorList;
    use ferrite_dom::{Attribute, QualName};

    /// A document with an (X)HTML `<DIV TITLE=X type=A>` containing a
    /// `<div title=x type=A>`.
    fn case_document(kind: DocumentKind) -> (Document, NodeId, NodeId) {
        let mut doc = Document::new();
        doc.kind = kind;
        let root = doc.root();
        let upper = doc.create_element(
            QualName::html(Atom::from("DIV")),
            vec![
                Attribute::new(QualName::attr(Atom::from("TITLE")), "X"),
                Attribute::new(QualName::attr(atoms::TYPE), "A"),
            ],
        );
        let lower = doc.create_html_element("div", &[("title", "x"), ("type", "A")]);
        doc.append_child(root, upper).unwrap();
        doc.append_child(upper, lower).unwrap();
        (doc, upper, lower)
    }

    fn matches(doc: &Document, sel: &str, e: NodeId) -> bool {
        let list = SelectorList::parse(sel).unwrap();
        let mut caches = MatchCaches::new();
        let mut cx = MatchingContext::new(doc, &mut caches);
        matches_list(&list, e, &mut cx)
    }

    /// HTML §4.16.2: the HTML case rules hold only in HTML documents; in an
    /// XML document type selectors, attribute names and the legacy
    /// case-insensitive attribute values are all case-sensitive.
    #[test]
    fn case_rules_depend_on_the_document_kind() {
        // (The HTML parser lowercases names, so only `lower` is realistic
        // in an HTML document.)
        let (html, _, lower) = case_document(DocumentKind::Html);
        assert!(matches(&html, "div", lower) && matches(&html, "DIV", lower));
        assert!(matches(&html, "[title]", lower) && matches(&html, "[TITLE]", lower));
        assert!(matches(&html, "[type=a]", lower) && matches(&html, "[TYPE=a]", lower));
        let (xml, upper, lower) = case_document(DocumentKind::Xml);
        assert!(!matches(&xml, "[TITLE]", lower) && !matches(&xml, "[type=a]", lower));
        assert!(!matches(&xml, "div", upper) && matches(&xml, "DIV", upper));
        assert!(matches(&xml, "div", lower) && !matches(&xml, "DIV", lower));
        assert!(!matches(&xml, "[title]", upper) && matches(&xml, "[TITLE]", upper));
        assert!(!matches(&xml, "[type=a]", upper) && matches(&xml, "[type=A]", upper));
        assert!(matches(&xml, "[type=a i]", upper));
    }

    #[test]
    fn extended_filtering() {
        assert!(language_range_matches("de", "de"));
        assert!(language_range_matches("de", "de-DE"));
        assert!(language_range_matches("de-DE", "de-Latn-DE"));
        assert!(language_range_matches("de-DE", "de-DE-1996"));
        assert!(language_range_matches("DE-de", "de-de"));
        assert!(!language_range_matches("de-DE", "de"));
        assert!(!language_range_matches("de-DE", "de-x-DE"));
        assert!(!language_range_matches("en", "english"));
        assert!(language_range_matches("*-CH", "de-CH"));
        assert!(language_range_matches("*-CH", "fr-Latn-CH"));
        assert!(!language_range_matches("*-CH", "de-DE"));
        assert!(language_range_matches("*", "und"));
        assert!(!language_range_matches("*", ""));
        assert!(language_range_matches("", ""));
        assert!(!language_range_matches("", "en"));
        assert!(!language_range_matches("en", ""));
    }

    #[test]
    fn attribute_operators() {
        use AttrOperator::*;
        assert!(attr_value_matches(Includes, "b", "a b c", false));
        assert!(!attr_value_matches(Includes, "", "a b c", false));
        assert!(!attr_value_matches(Includes, "a b", "a b c", false));
        assert!(attr_value_matches(DashMatch, "en", "en-US", false));
        assert!(attr_value_matches(DashMatch, "en", "en", false));
        assert!(!attr_value_matches(DashMatch, "en", "english", false));
        assert!(attr_value_matches(Prefix, "ab", "abc", false));
        assert!(!attr_value_matches(Prefix, "", "abc", false));
        assert!(attr_value_matches(Suffix, "BC", "abc", true));
        assert!(!attr_value_matches(Suffix, "BC", "abc", false));
        assert!(attr_value_matches(Substring, "B", "abc", true));
        assert!(!attr_value_matches(Substring, "", "abc", true));
        assert!(attr_value_matches(Equals, "", "", false));
        // Multi-byte values never split inside a character.
        assert!(!attr_value_matches(Prefix, "é", "e\u{301}", false));
        assert!(attr_value_matches(Suffix, "é", "café", true));
        assert!(!attr_value_matches(Suffix, "xé", "é", true));
    }

    #[test]
    fn custom_element_names() {
        assert!(is_custom_element_name("my-element"));
        assert!(!is_custom_element_name("div"));
        assert!(!is_custom_element_name("font-face"));
        assert!(!is_custom_element_name("-x"));
    }
}
