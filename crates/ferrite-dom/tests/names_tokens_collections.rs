//! Name validation and attribute access by name (DOM §1.5, §4.9),
//! DOMTokenList (DOM §7.1) and the live-collection filters (DOM §4.4).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use ferrite_dom::collections::{
    LiveList, elements_by_class_name, elements_by_name, elements_by_tag_name,
    elements_by_tag_name_ns,
};
use ferrite_dom::error::DomError;
use ferrite_dom::names::{
    NameContext, is_valid_attribute_local_name, is_valid_doctype_name, is_valid_element_local_name,
    is_valid_namespace_prefix, validate_and_extract,
};
use ferrite_dom::tokens::TokenList;
use ferrite_dom::{
    Atom, Document, DocumentKind, Mutation, Namespace, NodeId, QualName, QuirksMode, atoms,
};

#[test]
fn name_validity() {
    for ok in [
        "div",
        "my-element",
        "a:b",
        "x\u{1F600}",
        "_x",
        ":x",
        "\u{E9}t\u{E9}",
        "A1",
    ] {
        assert!(is_valid_element_local_name(ok), "{ok:?}");
    }
    for bad in [
        "",
        "1a",
        "-a",
        "a b",
        "a/b",
        "a>b",
        "a\0",
        "\u{1F600}!",
        "_a$",
        ".",
    ] {
        assert!(!is_valid_element_local_name(bad), "{bad:?}");
    }
    // Names starting with an ASCII alpha are permissive.
    assert!(is_valid_element_local_name("a$!@"));
    assert!(is_valid_attribute_local_name("@click"));
    assert!(is_valid_attribute_local_name("1"));
    assert!(!is_valid_attribute_local_name("a=b"));
    assert!(!is_valid_attribute_local_name(""));
    assert!(!is_valid_attribute_local_name("a b"));
    assert!(is_valid_namespace_prefix("p$"));
    assert!(!is_valid_namespace_prefix("p/"));
    assert!(!is_valid_namespace_prefix(""));
    assert!(is_valid_doctype_name(""));
    assert!(!is_valid_doctype_name("a>"));
}

#[test]
fn validate_and_extract_cases() {
    let (ns, prefix, local) =
        validate_and_extract(Some("urn:x"), "p:local", NameContext::Element).unwrap();
    assert_eq!(ns, Namespace::Other(Atom::from("urn:x")));
    assert_eq!(prefix.as_deref(), Some("p"));
    assert_eq!(local.as_str(), "local");
    // The local name is everything after the first colon.
    let (_, prefix, local) =
        validate_and_extract(Some("urn:x"), "a:b:c", NameContext::Element).unwrap();
    assert_eq!((prefix.as_deref(), local.as_str()), (Some("a"), "b:c"));
    // An empty namespace is null.
    let (ns, prefix, _) = validate_and_extract(Some(""), "x", NameContext::Element).unwrap();
    assert_eq!((ns, prefix), (Namespace::None, None));
    let cases: &[(Option<&str>, &str, NameContext, DomError)] = &[
        (
            Some("urn:x"),
            ":x",
            NameContext::Element,
            DomError::InvalidCharacter,
        ),
        (
            Some("urn:x"),
            "p:",
            NameContext::Element,
            DomError::InvalidCharacter,
        ),
        (
            Some("urn:x"),
            "p:1x",
            NameContext::Element,
            DomError::InvalidCharacter,
        ),
        (
            Some("urn:x"),
            "p>:x",
            NameContext::Element,
            DomError::InvalidCharacter,
        ),
        (
            None,
            "a=b",
            NameContext::Attribute,
            DomError::InvalidCharacter,
        ),
        (None, "p:x", NameContext::Element, DomError::Namespace),
        (
            Some("urn:x"),
            "xml:x",
            NameContext::Attribute,
            DomError::Namespace,
        ),
        (
            Some("urn:x"),
            "xmlns",
            NameContext::Attribute,
            DomError::Namespace,
        ),
        (
            Some("urn:x"),
            "xmlns:x",
            NameContext::Attribute,
            DomError::Namespace,
        ),
        (
            Some(Namespace::XMLNS_URL),
            "x",
            NameContext::Attribute,
            DomError::Namespace,
        ),
    ];
    for (ns, q, cx, err) in cases {
        assert_eq!(validate_and_extract(*ns, q, *cx), Err(*err), "{ns:?} {q:?}");
    }
    assert!(
        validate_and_extract(Some(Namespace::XML_URL), "xml:lang", NameContext::Attribute).is_ok()
    );
    assert!(
        validate_and_extract(Some(Namespace::XMLNS_URL), "xmlns", NameContext::Attribute).is_ok()
    );
    // In the attribute context, attribute rules apply to the local name.
    assert!(validate_and_extract(None, "1x", NameContext::Attribute).is_ok());
    assert_eq!(
        validate_and_extract(None, "1x", NameContext::Element),
        Err(DomError::InvalidCharacter)
    );
}

#[test]
fn create_element_checked_by_document_kind() {
    let mut d = Document::new();
    let e = d.create_element_checked("DIV").unwrap();
    let name = &d.element(e).unwrap().name;
    assert_eq!(
        (name.ns.clone(), name.local.as_str()),
        (Namespace::Html, "div")
    );
    assert_eq!(
        d.create_element_checked("1x"),
        Err(DomError::InvalidCharacter)
    );
    assert_eq!(
        d.create_element_checked(""),
        Err(DomError::InvalidCharacter)
    );
    // A template gets its contents.
    let t = d.create_element_checked("TEMPLATE").unwrap();
    assert!(d.template_contents(t).is_some());

    let mut x = Document::new();
    x.kind = DocumentKind::Xml;
    let e = x.create_element_checked("DIV").unwrap();
    let name = &x.element(e).unwrap().name;
    assert_eq!(
        (name.ns.clone(), name.local.as_str()),
        (Namespace::None, "DIV")
    );
    x.content_type = Some("application/xhtml+xml".into());
    let e = x.create_element_checked("DIV").unwrap();
    let name = &x.element(e).unwrap().name;
    assert_eq!(
        (name.ns.clone(), name.local.as_str()),
        (Namespace::Html, "DIV")
    );

    let e = d
        .create_element_ns_checked(Some(Namespace::SVG_URL), "svg:linearGradient")
        .unwrap();
    let name = &d.element(e).unwrap().name;
    assert_eq!(name.ns, Namespace::Svg);
    assert_eq!(name.prefix.as_deref(), Some("svg"));
    assert_eq!(name.local.as_str(), "linearGradient");
    assert_eq!(
        d.create_element_ns_checked(None, "p:x"),
        Err(DomError::Namespace)
    );
}

#[test]
fn attributes_by_name() {
    let mut d = Document::new();
    let el = d.create_html_element("div", &[]);
    d.set_recording(true);
    d.set_attribute_by_name(el, "Title", "t").unwrap();
    assert_eq!(d.get_attribute_by_name(el, "TITLE"), Some("t"));
    assert_eq!(d.attribute_qualified_names(el), vec!["title"]);
    assert_eq!(
        d.set_attribute_by_name(el, "a b", "x"),
        Err(DomError::InvalidCharacter)
    );
    assert_eq!(
        d.set_attribute_by_name(el, "", "x"),
        Err(DomError::InvalidCharacter)
    );
    // Changing the value records the old value.
    d.set_attribute_by_name(el, "title", "u").unwrap();
    let m = d.take_mutations().records;
    assert_eq!(
        m,
        vec![
            Mutation::Attribute {
                element: el,
                name: QualName::attr(atoms::TITLE),
                old: None
            },
            Mutation::Attribute {
                element: el,
                name: QualName::attr(atoms::TITLE),
                old: Some("t".into())
            },
        ]
    );
    // A namespaced attribute is found by its qualified name and changed in place.
    d.set_attribute_ns(el, Some(Namespace::XLINK_URL), "xlink:href", "#a")
        .unwrap();
    assert_eq!(d.get_attribute_by_name(el, "xlink:href"), Some("#a"));
    assert_eq!(d.get_attribute_by_name(el, "href"), None);
    d.set_attribute_by_name(el, "xlink:href", "#b").unwrap();
    assert_eq!(
        d.get_attribute_ns(el, Some(Namespace::XLINK_URL), "href"),
        Some("#b")
    );
    assert_eq!(d.attribute_qualified_names(el), vec!["title", "xlink:href"]);
    // setAttributeNS keeps the existing prefix.
    d.set_attribute_ns(el, Some(Namespace::XLINK_URL), "other:href", "#c")
        .unwrap();
    assert_eq!(d.attribute_qualified_names(el), vec!["title", "xlink:href"]);
    assert_eq!(
        d.set_attribute_ns(el, None, "p:x", "v"),
        Err(DomError::Namespace)
    );
    assert_eq!(
        d.remove_attribute_ns(el, Some(Namespace::XLINK_URL), "href"),
        Some("#c".into())
    );
    assert!(d.has_attribute_by_name(el, "TiTlE"));
    assert_eq!(d.remove_attribute_by_name(el, "TITLE"), Some("u".into()));
    assert!(!d.has_attribute_by_name(el, "title"));
    assert_eq!(d.remove_attribute_by_name(el, "title"), None);
    // getAttributeNS with an empty namespace is the null namespace.
    d.set_attribute_by_name(el, "plain", "p").unwrap();
    assert_eq!(d.get_attribute_ns(el, Some(""), "plain"), Some("p"));
    assert_eq!(d.get_attribute_ns(el, None, "plain"), Some("p"));
}

#[test]
fn attribute_case_rules_depend_on_element_and_document() {
    let mut d = Document::new();
    let svg = d.create_element(
        QualName::new(None, Namespace::Svg, Atom::from("svg")),
        vec![],
    );
    d.set_attribute_by_name(svg, "viewBox", "0 0 1 1").unwrap();
    assert_eq!(d.attribute_qualified_names(svg), vec!["viewBox"]);
    assert_eq!(d.get_attribute_by_name(svg, "viewbox"), None);
    let mut x = Document::new();
    x.kind = DocumentKind::Xml;
    let el = x.create_html_element("div", &[]);
    x.set_attribute_by_name(el, "ID", "a").unwrap();
    assert_eq!(x.get_attribute_by_name(el, "id"), None);
    assert_eq!(x.get_attribute_by_name(el, "ID"), Some("a"));
}

#[test]
fn toggle_attribute_cases() {
    let mut d = Document::new();
    let el = d.create_html_element("input", &[]);
    assert_eq!(d.toggle_attribute(el, "Hidden", None), Ok(true));
    assert_eq!(d.get_attribute_by_name(el, "hidden"), Some(""));
    assert_eq!(d.toggle_attribute(el, "hidden", Some(true)), Ok(true));
    assert_eq!(d.toggle_attribute(el, "hidden", None), Ok(false));
    assert_eq!(d.toggle_attribute(el, "hidden", Some(false)), Ok(false));
    assert!(!d.has_attribute_by_name(el, "hidden"));
    assert_eq!(
        d.toggle_attribute(el, "bad name", None),
        Err(DomError::InvalidCharacter)
    );
}

fn class_list(d: &mut Document, value: Option<&str>) -> (NodeId, TokenList) {
    let el = d.create_html_element("div", &[]);
    if let Some(v) = value {
        d.set_attribute_by_name(el, "class", v).unwrap();
    }
    (el, TokenList::new(el, atoms::CLASS))
}

#[test]
fn token_list_basics() {
    let mut d = Document::new();
    let (el, list) = class_list(&mut d, Some("  a b  a\tc "));
    assert_eq!(list.tokens(&d), vec!["a", "b", "c"]);
    assert_eq!(list.len(&d), 3);
    assert_eq!(list.item(&d, 1).as_deref(), Some("b"));
    assert_eq!(list.item(&d, 3), None);
    assert!(list.contains(&d, "c"));
    assert!(!list.contains(&d, "d"));
    assert_eq!(list.value(&d), "  a b  a\tc ");
    // add() normalizes the attribute.
    list.add(&mut d, &["d", "a"]).unwrap();
    assert_eq!(list.value(&d), "a b c d");
    assert!(d.element(el).unwrap().has_class(&Atom::from("d")));
    list.remove(&mut d, &["a", "zz"]).unwrap();
    assert_eq!(list.value(&d), "b c d");
    assert_eq!(list.toggle(&mut d, "b", None), Ok(false));
    assert_eq!(list.toggle(&mut d, "e", None), Ok(true));
    assert_eq!(list.toggle(&mut d, "e", Some(true)), Ok(true));
    assert_eq!(list.toggle(&mut d, "f", Some(false)), Ok(false));
    assert_eq!(list.value(&d), "c d e");
    assert_eq!(list.replace(&mut d, "d", "c"), Ok(true));
    assert_eq!(list.value(&d), "c e");
    assert_eq!(list.replace(&mut d, "e", "x"), Ok(true));
    assert_eq!(list.value(&d), "c x");
    assert_eq!(list.replace(&mut d, "nope", "y"), Ok(false));
    assert_eq!(list.value(&d), "c x");
    list.set_value(&mut d, "  raw  ");
    assert_eq!(list.value(&d), "  raw  ");
    assert!(!list.is_empty(&d));
}

#[test]
fn token_list_validation_happens_before_changes() {
    let mut d = Document::new();
    let (_, list) = class_list(&mut d, Some("a"));
    assert_eq!(list.add(&mut d, &["b", ""]), Err(DomError::Syntax));
    assert_eq!(
        list.add(&mut d, &["b", "c d"]),
        Err(DomError::InvalidCharacter)
    );
    assert_eq!(list.remove(&mut d, &["a", ""]), Err(DomError::Syntax));
    assert_eq!(list.value(&d), "a");
    assert_eq!(list.toggle(&mut d, "", None), Err(DomError::Syntax));
    assert_eq!(
        list.toggle(&mut d, "a b", None),
        Err(DomError::InvalidCharacter)
    );
    // replace(): emptiness is checked for both before whitespace.
    assert_eq!(list.replace(&mut d, "a b", ""), Err(DomError::Syntax));
    assert_eq!(
        list.replace(&mut d, "a b", "c"),
        Err(DomError::InvalidCharacter)
    );
    assert_eq!(
        list.replace(&mut d, "a", "c\n"),
        Err(DomError::InvalidCharacter)
    );
    assert_eq!(list.value(&d), "a");
}

#[test]
fn token_list_update_steps() {
    let mut d = Document::new();
    let (el, list) = class_list(&mut d, None);
    d.set_recording(true);
    // No attribute and an empty set: nothing is created.
    list.remove(&mut d, &["x"]).unwrap();
    list.add(&mut d, &[]).unwrap();
    assert_eq!(list.toggle(&mut d, "x", Some(false)), Ok(false));
    assert!(!d.has_mutations());
    assert!(!d.has_attribute_by_name(el, "class"));
    // With the attribute present, an empty set still writes "".
    list.add(&mut d, &["x"]).unwrap();
    list.remove(&mut d, &["x"]).unwrap();
    assert_eq!(d.get_attribute_by_name(el, "class"), Some(""));
    let m = d.take_mutations().records;
    assert_eq!(m.len(), 2);
    assert!(matches!(&m[1], Mutation::Attribute { old: Some(v), .. } if v == "x"));
}

/// `<root>` holding a mix of HTML, SVG and prefixed elements.
fn collection_doc() -> (Document, NodeId, Vec<NodeId>) {
    let mut d = Document::new();
    let root = d.create_html_element("div", &[("id", "root")]);
    d.append_child(d.root(), root).unwrap();
    let p1 = d.create_html_element("p", &[("class", "A b"), ("name", "n")]);
    let p2 = d.create_html_element("p", &[("class", "b")]);
    let svg = d.create_element(QualName::new(None, Namespace::Svg, Atom::from("P")), vec![]);
    let pref = d.create_element(
        QualName::new(
            Some(Atom::from("x")),
            Namespace::Other(Atom::from("urn:x")),
            Atom::from("p"),
        ),
        vec![],
    );
    let svg_named = d.create_element(QualName::new(None, Namespace::Svg, Atom::from("g")), vec![]);
    d.set_attribute(svg_named, QualName::attr(atoms::NAME), "n".into());
    d.append_child(root, p1).unwrap();
    d.append_child(p1, p2).unwrap();
    d.append_child(root, svg).unwrap();
    d.append_child(root, pref).unwrap();
    d.append_child(root, svg_named).unwrap();
    (d, root, vec![p1, p2, svg, pref, svg_named])
}

#[test]
fn tag_name_filters() {
    let (mut d, root, n) = collection_doc();
    let [p1, p2, svg, pref, svg_named] = [n[0], n[1], n[2], n[3], n[4]];
    assert_eq!(
        elements_by_tag_name(&d, root, "*"),
        vec![p1, p2, svg, pref, svg_named]
    );
    // HTML elements match lowercased; others exactly.
    assert_eq!(elements_by_tag_name(&d, root, "P"), vec![p1, p2, svg]);
    assert_eq!(elements_by_tag_name(&d, root, "p"), vec![p1, p2]);
    assert_eq!(elements_by_tag_name(&d, root, "x:p"), vec![pref]);
    // The root itself is excluded.
    assert_eq!(elements_by_tag_name(&d, root, "div"), Vec::<NodeId>::new());
    d.kind = DocumentKind::Xml;
    assert_eq!(elements_by_tag_name(&d, root, "P"), vec![svg]);
    assert_eq!(
        elements_by_tag_name_ns(&d, root, Some(Namespace::HTML_URL), "p"),
        vec![p1, p2]
    );
    assert_eq!(
        elements_by_tag_name_ns(&d, root, Some("*"), "p"),
        vec![p1, p2, pref]
    );
    assert_eq!(
        elements_by_tag_name_ns(&d, root, Some(Namespace::SVG_URL), "*"),
        vec![svg, svg_named]
    );
    assert_eq!(elements_by_tag_name_ns(&d, root, Some("*"), "*").len(), 5);
    assert_eq!(
        elements_by_tag_name_ns(&d, root, Some(""), "p"),
        Vec::<NodeId>::new()
    );
}

#[test]
fn class_and_name_filters() {
    let (mut d, root, n) = collection_doc();
    let [p1, p2] = [n[0], n[1]];
    assert_eq!(elements_by_class_name(&d, root, "b"), vec![p1, p2]);
    assert_eq!(elements_by_class_name(&d, root, " b  A "), vec![p1]);
    assert_eq!(elements_by_class_name(&d, root, "a"), Vec::<NodeId>::new());
    assert_eq!(
        elements_by_class_name(&d, root, "   "),
        Vec::<NodeId>::new()
    );
    d.set_quirks_mode(QuirksMode::Quirks);
    assert_eq!(elements_by_class_name(&d, root, "a B"), vec![p1]);
    // getElementsByName: HTML elements only.
    assert_eq!(elements_by_name(&d, d.root(), "n"), vec![p1]);
    assert_eq!(elements_by_name(&d, d.root(), "N"), Vec::<NodeId>::new());
}

#[test]
fn live_list_recomputes_only_on_change() {
    let (mut d, root, _) = collection_doc();
    let mut live = LiveList::new();
    let computed = std::cell::Cell::new(0);
    let get = |d: &Document, live: &mut LiveList| {
        live.get(d, |d| {
            computed.set(computed.get() + 1);
            elements_by_class_name(d, root, "b")
        })
        .len()
    };
    assert_eq!(get(&d, &mut live), 2);
    assert_eq!(get(&d, &mut live), 2);
    let extra = d.create_html_element("span", &[("class", "b")]);
    d.append_child(root, extra).unwrap();
    assert_eq!(get(&d, &mut live), 3);
    live.invalidate();
    assert_eq!(get(&d, &mut live), 3);
    assert_eq!(computed.get(), 3);
}
