//! Selector queries on documents: `querySelector(All)`, `matches`, `closest` (DOM §4.2.6, §4.9).
//!
//! DOM §4.2.6 "scope-match a selectors string": the string is parsed as a
//! `<selector-list>` (no namespace declarations, so a namespace prefix is
//! invalid; top-level `&` means `:scope`), a parse failure is a
//! SyntaxError, and elements are matched with the style system's own
//! matching ([`crate::matching`]), so HTML-versus-XML case rules and
//! quirks mode behave exactly as they do in style sheets. Candidates are
//! the descendants of the scope node in tree order; combinators may still
//! reach outside it (`el.querySelector("body p")`). A complex selector
//! with a pseudo-element matches no element.
//!
//! `:scope` is the scoping root: the context element for an element
//! scope, the root element for a Document scope (Selectors 4 `:scope`
//! without a scoping element), and nothing for a DocumentFragment scope
//! (it has no element to match).
//!
//! Scripts call these in loops with the same string, so [`SelectorCache`]
//! keeps recently parsed lists; the `*_cached` variants use it.

use std::fmt;

use ferrite_dom::error::DomError;
use ferrite_dom::{Document, NodeData, NodeId};

use crate::matching::{MatchCaches, MatchingContext, matches_complex};
use crate::selectors::{
    SelectorError, SelectorList, SelectorParseContext, parse_selector_list_str,
};

/// A failed query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryError {
    /// The selectors string is not a valid `<selector-list>` (a
    /// SyntaxError DOMException).
    Syntax(SelectorError),
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryError::Syntax(e) => write!(f, "not a valid selector ({e:?})"),
        }
    }
}

impl std::error::Error for QueryError {}

impl From<QueryError> for DomError {
    fn from(e: QueryError) -> Self {
        match e {
            QueryError::Syntax(_) => DomError::Syntax,
        }
    }
}

/// Parse `selectors` as DOM §4.2.6 "scope-match a selectors string" step 1
/// does.
pub fn parse_query(selectors: &str) -> Result<SelectorList, QueryError> {
    parse_selector_list_str(selectors, &SelectorParseContext::default()).map_err(QueryError::Syntax)
}

/// Selectors strings longer than this are parsed every time rather than
/// cached, so one hostile string cannot pin a large allocation.
const MAX_CACHED_KEY_LEN: usize = 4096;

/// A small caller-owned LRU of parsed selector lists (and parse failures),
/// keyed by the selectors string.
#[derive(Clone, Debug)]
pub struct SelectorCache {
    /// Least recently used first.
    entries: Vec<(Box<str>, Result<SelectorList, SelectorError>)>,
    capacity: usize,
}

impl Default for SelectorCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SelectorCache {
    /// Default number of cached selector strings.
    pub const DEFAULT_CAPACITY: usize = 64;

    pub fn new() -> Self {
        Self::with_capacity(Self::DEFAULT_CAPACITY)
    }

    /// A cache holding at most `capacity` (at least 1) entries.
    pub fn with_capacity(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            entries: Vec::with_capacity(capacity),
            capacity,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// The parsed list for `selectors`, parsing (and caching) on a miss.
    pub fn get_or_parse(&mut self, selectors: &str) -> Result<SelectorList, QueryError> {
        if let Some(pos) = self.entries.iter().position(|(k, _)| &**k == selectors) {
            let entry = self.entries.remove(pos);
            let result = entry.1.clone();
            self.entries.push(entry);
            return result.map_err(QueryError::Syntax);
        }
        let parsed = parse_selector_list_str(selectors, &SelectorParseContext::default());
        if selectors.len() <= MAX_CACHED_KEY_LEN {
            if self.entries.len() >= self.capacity {
                let _evicted = self.entries.remove(0);
            }
            self.entries.push((selectors.into(), parsed.clone()));
        }
        parsed.map_err(QueryError::Syntax)
    }
}

/// The `:scope` element for scoping root `scope`: the element itself,
/// `None` (the root element) for a Document, and the non-element node
/// itself otherwise, which no element equals.
fn scope_element(doc: &Document, scope: NodeId) -> Option<NodeId> {
    match doc.data(scope) {
        NodeData::Document => None,
        _ => Some(scope),
    }
}

/// Whether `element` matches some complex selector of `list` that has no
/// pseudo-element.
fn matches_in(list: &SelectorList, element: NodeId, cx: &mut MatchingContext<'_>) -> bool {
    list.iter()
        .any(|s| s.pseudo_element.is_none() && matches_complex(s, element, cx))
}

/// The matching descendants of `scope` in tree order; with `first`, stop
/// at the first.
fn scope_match(doc: &Document, scope: NodeId, list: &SelectorList, first: bool) -> Vec<NodeId> {
    let mut caches = MatchCaches::new();
    let mut cx = MatchingContext::for_tree(doc, scope, &mut caches);
    cx.scope = scope_element(doc, scope);
    let mut out = Vec::new();
    for n in doc.descendants(scope).skip(1) {
        if doc.is_element(n) && matches_in(list, n, &mut cx) {
            out.push(n);
            if first {
                break;
            }
        }
    }
    out
}

/// `querySelector()` with an already parsed list.
pub fn query_selector_list(doc: &Document, scope: NodeId, list: &SelectorList) -> Option<NodeId> {
    scope_match(doc, scope, list, true).first().copied()
}

/// `querySelectorAll()` with an already parsed list.
pub fn query_selector_all_list(doc: &Document, scope: NodeId, list: &SelectorList) -> Vec<NodeId> {
    scope_match(doc, scope, list, false)
}

/// `element.matches()` with an already parsed list (`:scope` is
/// `element`). False for non-elements.
pub fn matches_selector_list(doc: &Document, element: NodeId, list: &SelectorList) -> bool {
    if !doc.is_element(element) {
        return false;
    }
    let mut caches = MatchCaches::new();
    let mut cx = MatchingContext::for_tree(doc, element, &mut caches);
    cx.scope = Some(element);
    matches_in(list, element, &mut cx)
}

/// `element.closest()` with an already parsed list: the first inclusive
/// ancestor element that matches, with `:scope` being `element`.
pub fn closest_list(doc: &Document, element: NodeId, list: &SelectorList) -> Option<NodeId> {
    let mut caches = MatchCaches::new();
    let mut cx = MatchingContext::for_tree(doc, element, &mut caches);
    cx.scope = Some(element);
    doc.ancestors(element)
        .filter(|&n| doc.is_element(n))
        .find(|&n| matches_in(list, n, &mut cx))
}

/// `querySelector(selectors)` on `scope` (DOM §4.2.6): the first matching
/// descendant element in tree order.
pub fn query_selector(
    doc: &Document,
    scope: NodeId,
    selectors: &str,
) -> Result<Option<NodeId>, QueryError> {
    Ok(query_selector_list(doc, scope, &parse_query(selectors)?))
}

/// `querySelectorAll(selectors)` on `scope` (DOM §4.2.6): every matching
/// descendant element in tree order.
pub fn query_selector_all(
    doc: &Document,
    scope: NodeId,
    selectors: &str,
) -> Result<Vec<NodeId>, QueryError> {
    Ok(query_selector_all_list(
        doc,
        scope,
        &parse_query(selectors)?,
    ))
}

/// `matches(selectors)` / `webkitMatchesSelector()` (DOM §4.9).
pub fn matches(doc: &Document, element: NodeId, selectors: &str) -> Result<bool, QueryError> {
    Ok(matches_selector_list(
        doc,
        element,
        &parse_query(selectors)?,
    ))
}

/// `closest(selectors)` (DOM §4.9).
pub fn closest(
    doc: &Document,
    element: NodeId,
    selectors: &str,
) -> Result<Option<NodeId>, QueryError> {
    Ok(closest_list(doc, element, &parse_query(selectors)?))
}

/// [`query_selector`] through `cache`.
pub fn query_selector_cached(
    doc: &Document,
    scope: NodeId,
    selectors: &str,
    cache: &mut SelectorCache,
) -> Result<Option<NodeId>, QueryError> {
    Ok(query_selector_list(
        doc,
        scope,
        &cache.get_or_parse(selectors)?,
    ))
}

/// [`query_selector_all`] through `cache`.
pub fn query_selector_all_cached(
    doc: &Document,
    scope: NodeId,
    selectors: &str,
    cache: &mut SelectorCache,
) -> Result<Vec<NodeId>, QueryError> {
    Ok(query_selector_all_list(
        doc,
        scope,
        &cache.get_or_parse(selectors)?,
    ))
}

/// [`matches`] through `cache`.
pub fn matches_cached(
    doc: &Document,
    element: NodeId,
    selectors: &str,
    cache: &mut SelectorCache,
) -> Result<bool, QueryError> {
    Ok(matches_selector_list(
        doc,
        element,
        &cache.get_or_parse(selectors)?,
    ))
}

/// [`closest`] through `cache`.
pub fn closest_cached(
    doc: &Document,
    element: NodeId,
    selectors: &str,
    cache: &mut SelectorCache,
) -> Result<Option<NodeId>, QueryError> {
    Ok(closest_list(doc, element, &cache.get_or_parse(selectors)?))
}
