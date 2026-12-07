//! Selector queries (DOM §4.2.6 "scope-match a selectors string", §4.9
//! `matches()`/`closest()`) against parsed documents.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use ferrite_css::query::{
    QueryError, SelectorCache, closest, closest_cached, matches, matches_cached, query_selector,
    query_selector_all, query_selector_all_cached, query_selector_cached,
};
use ferrite_dom::error::DomError;
use ferrite_dom::{Atom, Document, DocumentKind, Namespace, NodeId, QualName};
use ferrite_html::{ParseOptions, parse_document};

fn doc(html: &str) -> Document {
    parse_document(html, &ParseOptions::default())
}

fn by_id(d: &Document, id: &str) -> NodeId {
    d.get_element_by_id(d.root(), id)
        .unwrap_or_else(|| panic!("no #{id}"))
}

fn ids(d: &Document, nodes: &[NodeId]) -> Vec<String> {
    nodes
        .iter()
        .map(|&n| {
            d.element(n)
                .and_then(|e| e.id.as_ref())
                .map_or_else(|| "?".to_owned(), |i| i.to_string())
        })
        .collect()
}

const PAGE: &str = r#"<!DOCTYPE html>
<html><body>
<div id="outer" class="box">
  <p id="p1" class="x">one</p>
  <div id="inner" class="box">
    <p id="p2">two</p>
    <span id="s1" class="x"></span>
  </div>
</div>
<p id="p3" class="X"></p>
</body></html>"#;

#[test]
fn query_selector_all_in_tree_order_descendants_only() {
    let d = doc(PAGE);
    let all = query_selector_all(&d, d.root(), "p, span").unwrap();
    assert_eq!(ids(&d, &all), ["p1", "p2", "s1", "p3"]);
    let outer = by_id(&d, "outer");
    let inside = query_selector_all(&d, outer, ".box, .x").unwrap();
    assert_eq!(
        ids(&d, &inside),
        ["p1", "inner", "s1"],
        "the scope itself is excluded"
    );
    // Combinators may reach outside the scope.
    let inner = by_id(&d, "inner");
    let p = query_selector_all(&d, inner, "#outer p").unwrap();
    assert_eq!(ids(&d, &p), ["p2"]);
    let first = query_selector(&d, d.root(), "p").unwrap();
    assert_eq!(first, Some(by_id(&d, "p1")));
    assert_eq!(query_selector(&d, inner, "#p1").unwrap(), None);
}

#[test]
fn scope_pseudo_class() {
    let d = doc(PAGE);
    let outer = by_id(&d, "outer");
    let kids = query_selector_all(&d, outer, ":scope > *").unwrap();
    assert_eq!(ids(&d, &kids), ["p1", "inner"]);
    // Top-level `&` is :scope.
    let kids = query_selector_all(&d, outer, "& > .box").unwrap();
    assert_eq!(ids(&d, &kids), ["inner"]);
    // A Document scope: :scope is the root element.
    let html = query_selector_all(&d, d.root(), ":scope").unwrap();
    assert_eq!(html, vec![d.document_element().unwrap()]);
    // matches()/closest(): :scope is the element.
    let p2 = by_id(&d, "p2");
    assert!(matches(&d, p2, ":scope").unwrap());
    assert!(matches(&d, p2, "#inner > :scope").unwrap());
    assert_eq!(closest(&d, p2, ":scope").unwrap(), Some(p2));
}

#[test]
fn fragment_scope() {
    let mut d = doc(PAGE);
    let frag = d.create_fragment();
    let a = d.create_html_element("a", &[("id", "fa")]);
    let b = d.create_html_element("b", &[]);
    d.append_child(frag, a).unwrap();
    d.append_child(a, b).unwrap();
    assert_eq!(query_selector_all(&d, frag, "*").unwrap(), vec![a, b]);
    assert_eq!(
        query_selector_all(&d, frag, ":scope").unwrap(),
        Vec::<NodeId>::new()
    );
    assert_eq!(
        query_selector_all(&d, frag, ":scope > a").unwrap(),
        Vec::<NodeId>::new()
    );
    assert_eq!(query_selector(&d, frag, "#fa > b").unwrap(), Some(b));
}

#[test]
fn matches_and_closest() {
    let d = doc(PAGE);
    let s1 = by_id(&d, "s1");
    assert!(matches(&d, s1, ".box span.x").unwrap());
    assert!(!matches(&d, s1, "p").unwrap());
    assert_eq!(closest(&d, s1, ".box").unwrap(), Some(by_id(&d, "inner")));
    assert_eq!(closest(&d, s1, "#outer").unwrap(), Some(by_id(&d, "outer")));
    assert_eq!(closest(&d, s1, "span").unwrap(), Some(s1));
    assert_eq!(closest(&d, s1, "table").unwrap(), None);
    // Non-elements never match.
    assert!(!matches(&d, d.root(), "*").unwrap());
}

#[test]
fn invalid_selectors_are_syntax_errors() {
    let d = doc(PAGE);
    for bad in ["", "p[", "::nonsense", ":nope", "ns|p", "a,,b", "#"] {
        let r = query_selector(&d, d.root(), bad);
        assert!(matches!(r, Err(QueryError::Syntax(_))), "{bad:?}: {r:?}");
        let e: DomError = r.unwrap_err().into();
        assert_eq!(e, DomError::Syntax);
    }
    let p1 = by_id(&d, "p1");
    assert!(matches(&d, p1, "p >").is_err());
    assert!(closest(&d, p1, "[").is_err());
    assert!(query_selector_all(&d, p1, ")").is_err());
}

#[test]
fn pseudo_elements_match_nothing() {
    let d = doc(PAGE);
    assert_eq!(
        query_selector_all(&d, d.root(), "p::before").unwrap(),
        Vec::<NodeId>::new()
    );
    let p1 = by_id(&d, "p1");
    assert!(!matches(&d, p1, "p::after").unwrap());
    // Other selectors of the list still match.
    let r = query_selector_all(&d, d.root(), "p::before, #p3").unwrap();
    assert_eq!(ids(&d, &r), ["p3"]);
}

#[test]
fn quirks_and_document_kind_follow_the_style_system() {
    // No doctype: quirks mode, class selectors are case-insensitive.
    let quirky = doc(r#"<p id="a" class="Foo"></p>"#);
    assert_eq!(
        query_selector_all(&quirky, quirky.root(), ".foo")
            .unwrap()
            .len(),
        1
    );
    let standard = doc(r#"<!DOCTYPE html><p id="a" class="Foo"></p>"#);
    assert_eq!(
        query_selector_all(&standard, standard.root(), ".foo")
            .unwrap()
            .len(),
        0
    );
    // HTML documents: type selectors match HTML elements case-insensitively.
    assert_eq!(
        query_selector_all(&standard, standard.root(), "P")
            .unwrap()
            .len(),
        1
    );
    // XML documents match case-sensitively.
    let mut xml = Document::new();
    xml.kind = DocumentKind::Xml;
    let root = xml.create_element(
        QualName::new(None, Namespace::Html, Atom::from("P")),
        vec![],
    );
    xml.append_child(xml.root(), root).unwrap();
    assert_eq!(query_selector_all(&xml, xml.root(), "p").unwrap().len(), 0);
    assert_eq!(
        query_selector_all(&xml, xml.root(), "P").unwrap(),
        vec![root]
    );
}

#[test]
fn cached_variants_agree_and_bound_the_cache() {
    let d = doc(PAGE);
    let mut cache = SelectorCache::with_capacity(4);
    let root = d.root();
    let s1 = by_id(&d, "s1");
    for _ in 0..3 {
        assert_eq!(
            query_selector_all_cached(&d, root, ".x", &mut cache).unwrap(),
            query_selector_all(&d, root, ".x").unwrap()
        );
        assert_eq!(
            query_selector_cached(&d, root, "span", &mut cache).unwrap(),
            Some(s1)
        );
        assert!(matches_cached(&d, s1, ".x", &mut cache).unwrap());
        assert_eq!(
            closest_cached(&d, s1, "div", &mut cache).unwrap(),
            Some(by_id(&d, "inner"))
        );
        assert!(query_selector_cached(&d, root, "[", &mut cache).is_err());
    }
    assert_eq!(cache.len(), 4);
    for i in 0..10 {
        query_selector_cached(&d, root, &format!("#n{i}"), &mut cache).unwrap();
    }
    assert_eq!(cache.len(), 4);
    // The most recently used entry survives eviction.
    let mut lru = SelectorCache::with_capacity(2);
    query_selector_cached(&d, root, "a", &mut lru).unwrap();
    query_selector_cached(&d, root, "b", &mut lru).unwrap();
    query_selector_cached(&d, root, "a", &mut lru).unwrap();
    query_selector_cached(&d, root, "c", &mut lru).unwrap();
    assert_eq!(lru.len(), 2);
    assert!(SelectorCache::new().is_empty());
}

#[test]
fn deep_trees_do_not_overflow() {
    let mut d = Document::new();
    let top = d.create_html_element("div", &[]);
    d.append_child(d.root(), top).unwrap();
    let mut cur = top;
    for _ in 0..20_000 {
        let el = d.create_html_element("div", &[]);
        d.append_child(cur, el).unwrap();
        cur = el;
    }
    let leaf = d.create_html_element("span", &[("class", "leaf")]);
    d.append_child(cur, leaf).unwrap();
    let found = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(move || {
            (
                query_selector(&d, d.root(), "div span.leaf").unwrap(),
                closest(&d, leaf, "body, html").unwrap(),
                query_selector_all(&d, top, "div").unwrap().len(),
            )
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(found, (Some(leaf), None, 20_000));
}
