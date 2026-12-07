//! Selector matching against documents built by the HTML parser.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use ferrite_css::SelectorList;
use ferrite_css::matching::{MatchCaches, MatchingContext, matches_list};
use ferrite_dom::{Document, ElementState, NodeId, QuirksMode, atoms};
use ferrite_html::{ParseOptions, parse_document};

fn doc(html: &str) -> Document {
    parse_document(html, &ParseOptions::default())
}

fn label(doc: &Document, n: NodeId) -> String {
    let e = doc.element(n).unwrap();
    match &e.id {
        Some(id) => id.to_string(),
        None => e.name.local.to_string(),
    }
}

/// Ids (or tag names) of the elements matching `sel`, in tree order.
fn select(doc: &Document, sel: &str) -> Vec<String> {
    let list = SelectorList::parse(sel).unwrap_or_else(|e| panic!("{sel}: {e:?}"));
    let mut caches = MatchCaches::new();
    let mut cx = MatchingContext::new(doc, &mut caches);
    let mut out = Vec::new();
    for n in doc.descendants(doc.root()) {
        if doc.is_element(n) && matches_list(&list, n, &mut cx) {
            out.push(label(doc, n));
        }
    }
    out
}

fn ids(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_owned).collect()
}

const BASIC: &str = r#"<!DOCTYPE html>
<html id=html lang="en-US"><head id=head></head>
<body id=body>
  <div id=d1 class="a b">
    <p id=p1 class="a">one <span id=s1 class=x>s</span></p>
    <p id=p2 title="hello world" data-x="Foo-bar">two</p>
    <p id=p3 lang="de-Latn-DE">three <span id=s2 class="x y"></span><em id=e1></em></p>
  </div>
  <ul id=list><li id=l1>1</li><li id=l2 class=x>2</li><li id=l3>3</li><li id=l4 class=x>4</li><li id=l5>5</li></ul>
  <div id=empty1></div><div id=empty2>  <!-- c --> </div><div id=nonempty>x</div>
</body></html>"#;

#[test]
fn type_class_id_universal() {
    let d = doc(BASIC);
    assert_eq!(select(&d, "p"), ids("p1 p2 p3"));
    assert_eq!(select(&d, "P"), ids("p1 p2 p3"));
    assert_eq!(select(&d, ".a"), ids("d1 p1"));
    assert_eq!(select(&d, ".a.b"), ids("d1"));
    assert_eq!(select(&d, "#p2"), ids("p2"));
    assert_eq!(select(&d, "p#p2.a"), Vec::<String>::new());
    assert_eq!(select(&d, "*|span"), ids("s1 s2"));
    assert_eq!(select(&d, "span, em"), ids("s1 s2 e1"));
    // Class names are case-sensitive outside quirks mode.
    assert_eq!(select(&d, ".A"), Vec::<String>::new());
}

#[test]
fn combinators() {
    let d = doc(BASIC);
    assert_eq!(select(&d, "div span"), ids("s1 s2"));
    assert_eq!(select(&d, "div > span"), Vec::<String>::new());
    assert_eq!(select(&d, "p > span"), ids("s1 s2"));
    assert_eq!(select(&d, "#p1 + p"), ids("p2"));
    assert_eq!(select(&d, "#p1 ~ p"), ids("p2 p3"));
    assert_eq!(select(&d, "li.x + li"), ids("l3 l5"));
    assert_eq!(select(&d, "li.x ~ li.x"), ids("l4"));
    assert_eq!(select(&d, ".a .a"), ids("p1"));
    assert_eq!(select(&d, "body > div > p + p > span"), ids("s2"));
    assert_eq!(select(&d, "html div p span.y"), ids("s2"));
    assert_eq!(select(&d, "#d1 ~ ul > li:first-child"), ids("l1"));
    // Backtracking: `.a p` must find the `.a` div above p2 even though
    // p2's parent chain starts with a non-matching element.
    assert_eq!(select(&d, ".b p ~ p span"), ids("s2"));
}

#[test]
fn attributes() {
    let d = doc(BASIC);
    assert_eq!(select(&d, "[title]"), ids("p2"));
    assert_eq!(select(&d, "[TITLE]"), ids("p2"));
    assert_eq!(select(&d, "[title=\"hello world\"]"), ids("p2"));
    assert_eq!(select(&d, "[title~=world]"), ids("p2"));
    assert_eq!(select(&d, "[title~='hello world']"), Vec::<String>::new());
    assert_eq!(select(&d, "[data-x|=Foo]"), ids("p2"));
    assert_eq!(select(&d, "[data-x|=foo]"), Vec::<String>::new());
    assert_eq!(select(&d, "[data-x|=foo i]"), ids("p2"));
    assert_eq!(select(&d, "[data-x^=Foo]"), ids("p2"));
    assert_eq!(select(&d, "[data-x$=bar]"), ids("p2"));
    assert_eq!(select(&d, "[data-x*=o-b]"), ids("p2"));
    assert_eq!(select(&d, "[data-x*='']"), Vec::<String>::new());
    // HTML §4.16.2: `lang` values are case-insensitive on HTML elements...
    assert_eq!(select(&d, "[lang=EN-us]"), ids("html"));
    // ...unless the `s` flag says otherwise.
    assert_eq!(select(&d, "[lang=EN-us s]"), Vec::<String>::new());
    assert_eq!(select(&d, "[class~=x]"), ids("s1 s2 l2 l4"));
    assert_eq!(select(&d, "[*|title]"), ids("p2"));
    assert_eq!(select(&d, "[|title]"), ids("p2"));
}

#[test]
fn structural() {
    let d = doc(BASIC);
    assert_eq!(select(&d, "li:first-child"), ids("l1"));
    assert_eq!(select(&d, "li:last-child"), ids("l5"));
    assert_eq!(select(&d, "li:nth-child(2n+1)"), ids("l1 l3 l5"));
    assert_eq!(select(&d, "li:nth-child(even)"), ids("l2 l4"));
    assert_eq!(select(&d, "li:nth-last-child(-n+2)"), ids("l4 l5"));
    assert_eq!(select(&d, "li:nth-child(2 of .x)"), ids("l4"));
    assert_eq!(select(&d, "li:nth-last-child(1 of .x)"), ids("l4"));
    assert_eq!(select(&d, "li:nth-child(n of :not(.x))"), ids("l1 l3 l5"));
    assert_eq!(select(&d, "p:first-of-type"), ids("p1"));
    assert_eq!(select(&d, "p:last-of-type"), ids("p3"));
    assert_eq!(select(&d, "p:nth-of-type(2)"), ids("p2"));
    assert_eq!(select(&d, "p > :only-of-type"), ids("s1 s2 e1"));
    assert_eq!(select(&d, "span:only-child"), ids("s1"));
    assert_eq!(select(&d, "#d1 > :only-child"), Vec::<String>::new());
    assert_eq!(select(&d, ":root"), ids("html"));
    assert_eq!(select(&d, "html:first-child"), ids("html"));
    // Selectors 4 §14.2: white space and comments do not prevent :empty.
    assert_eq!(select(&d, "div:empty"), ids("empty1 empty2"));
    assert_eq!(select(&d, "span:empty"), ids("s2"));
}

#[test]
fn logical_combinations() {
    let d = doc(BASIC);
    assert_eq!(select(&d, ":is(p, li).x"), ids("l2 l4"));
    assert_eq!(select(&d, "li:not(.x)"), ids("l1 l3 l5"));
    assert_eq!(select(&d, "li:not(.x, :first-child)"), ids("l3 l5"));
    assert_eq!(select(&d, ":where(#d1) p:not(#p2)"), ids("p1 p3"));
    assert_eq!(select(&d, ":is(:foo, li).x"), ids("l2 l4"));
    assert_eq!(select(&d, ":is(div p) span"), ids("s1 s2"));
    assert_eq!(select(&d, "p:not(:has(span))"), ids("p2"));
    assert_eq!(select(&d, "p:has(> span.y)"), ids("p3"));
    assert_eq!(select(&d, "p:has(+ p)"), ids("p1 p2"));
    assert_eq!(select(&d, "p:has(~ p > em)"), ids("p1 p2"));
    assert_eq!(select(&d, "div:has(span)"), ids("d1"));
    assert_eq!(select(&d, "body:has(> div > p)"), ids("body"));
    assert_eq!(select(&d, ":has(> li.x) > li:last-child"), ids("l5"));
    assert_eq!(
        select(&d, "li:is(:nth-child(1), :nth-child(3))"),
        ids("l1 l3")
    );
}

#[test]
fn language_and_direction() {
    let d = doc(BASIC);
    assert_eq!(select(&d, "p:lang(en)"), ids("p1 p2"));
    assert_eq!(select(&d, "span:lang(de-DE)"), ids("s2"));
    assert_eq!(select(&d, "p:lang(\"*-DE\")"), ids("p3"));
    assert_eq!(select(&d, "p:lang(fr, de)"), ids("p3"));
    assert_eq!(select(&d, "head:lang(\"\")"), Vec::<String>::new());
    let d2 = doc("<div id=a dir=rtl><p id=b>x</p><p id=c dir=ltr>y</p></div>\
         <bdi id=d>שלום</bdi><div id=e dir=auto>  abc</div><div id=f dir=auto><span dir=rtl>א</span></div>\
         <p id=g>no lang</p>");
    assert_eq!(select(&d2, ":dir(rtl)"), ids("a b d span"));
    assert_eq!(select(&d2, "div:dir(ltr)"), ids("e f"));
    assert_eq!(select(&d2, ":dir(sideways)"), Vec::<String>::new());
    assert_eq!(select(&d2, "p:lang(\"\")"), ids("b c g"));
}

#[test]
fn links_and_states() {
    let mut d = doc(
        "<a id=a1 href=/x>x</a><a id=a2>no href</a><area id=ar href=/y>\
         <svg><a id=sa href=/z></a></svg><div id=dv tabindex=0><span id=sp></span></div>",
    );
    assert_eq!(select(&d, ":link"), ids("a1 ar sa"));
    assert_eq!(select(&d, ":any-link"), ids("a1 ar sa"));
    assert_eq!(select(&d, ":visited"), Vec::<String>::new());
    assert_eq!(select(&d, ":is(:link, :visited)"), ids("a1 ar sa"));
    let dv = d.get_element_by_id(d.root(), "dv").unwrap();
    let sp = d.get_element_by_id(d.root(), "sp").unwrap();
    d.set_element_state(dv, ElementState::HOVER | ElementState::FOCUS_WITHIN);
    d.set_element_state(
        sp,
        ElementState::FOCUS | ElementState::FOCUS_VISIBLE | ElementState::TARGET,
    );
    assert_eq!(select(&d, ":hover"), ids("dv"));
    assert_eq!(select(&d, ":focus"), ids("sp"));
    assert_eq!(select(&d, ":focus-visible"), ids("sp"));
    assert_eq!(select(&d, "div:focus-within"), ids("dv"));
    assert_eq!(select(&d, ":target"), ids("sp"));
    assert_eq!(select(&d, ":hover > :target"), ids("sp"));
    assert_eq!(select(&d, ":active"), Vec::<String>::new());
}

#[test]
fn form_pseudo_classes() {
    let d = doc(r#"<form id=f>
      <input id=t1 required>
      <input id=t2 value=v readonly>
      <input id=t3 disabled placeholder=p>
      <input id=t4 placeholder=p>
      <input id=t5 placeholder=p value=x>
      <input id=c1 type=checkbox checked>
      <input id=c2 type=CHECKBOX>
      <input id=r1 type=radio name=g>
      <input id=r2 type=radio name=g>
      <input id=r3 type=radio name=h checked>
      <input id=n1 type=number min=1 max=5 value=7>
      <input id=n2 type=number min=1 max=5 value=3>
      <input id=hid type=hidden>
      <textarea id=ta></textarea>
      <select id=s1><option id=o1>a</option><option id=o2 selected>b</option></select>
      <select id=s2><optgroup id=og disabled><option id=o3>c</option></optgroup><option id=o4>d</option></select>
      <select id=s3 multiple><option id=o5>e</option></select>
      <fieldset id=fs disabled><legend id=lg><input id=in_legend></legend><input id=in_fs></fieldset>
      <button id=b1>go</button><button id=b2 type=submit>go</button>
      <progress id=pr></progress>
      <div id=ce contenteditable><span id=ces></span></div>
      <my-element id=custom></my-element>
    </form>"#);
    assert_eq!(select(&d, ":required"), ids("t1"));
    assert_eq!(
        select(&d, "input:optional"),
        ids("t2 t3 t4 t5 c1 c2 r1 r2 r3 n1 n2 in_legend in_fs")
    );
    assert_eq!(select(&d, ":disabled"), ids("t3 og o3 fs in_fs"));
    assert_eq!(select(&d, "option:enabled"), ids("o1 o2 o4 o5"));
    assert_eq!(
        select(&d, "input:read-only"),
        ids("t2 t3 c1 c2 r1 r2 r3 hid in_fs")
    );
    assert_eq!(
        select(&d, ":read-write"),
        ids("t1 t4 t5 n1 n2 ta in_legend ce ces")
    );
    assert_eq!(select(&d, ":placeholder-shown"), ids("t3 t4"));
    assert_eq!(select(&d, ":checked"), ids("c1 r3 o2 o4"));
    assert_eq!(select(&d, ":default"), ids("c1 r3 o2 b1"));
    assert_eq!(select(&d, ":indeterminate"), ids("r1 r2 pr"));
    assert_eq!(select(&d, ":out-of-range"), ids("n1"));
    assert_eq!(select(&d, ":in-range"), ids("n2"));
    assert_eq!(select(&d, "input:invalid"), ids("t1 n1"));
    assert_eq!(select(&d, "form:invalid"), ids("f"));
    assert_eq!(select(&d, ":not(:defined)"), ids("custom"));
}

#[test]
fn quirks_mode_case_insensitive_class_and_id() {
    let mut d = doc("<div id=Main class=Foo></div>");
    d.set_quirks_mode(QuirksMode::Quirks);
    assert_eq!(select(&d, ".foo"), ids("Main"));
    assert_eq!(select(&d, "#main"), ids("Main"));
    d.set_quirks_mode(QuirksMode::NoQuirks);
    assert_eq!(select(&d, ".foo"), Vec::<String>::new());
    assert_eq!(select(&d, "#main"), Vec::<String>::new());
    assert_eq!(select(&d, "#Main.Foo"), ids("Main"));
}

#[test]
fn svg_case_sensitivity() {
    let d = doc(
        "<svg><foreignObject id=fo viewBox='0 0 1 1'></foreignObject></svg><div id=dv viewbox=1></div>",
    );
    assert_eq!(select(&d, "foreignObject"), ids("fo"));
    assert_eq!(select(&d, "foreignobject"), Vec::<String>::new());
    assert_eq!(select(&d, "[viewBox]"), ids("fo dv"));
    assert_eq!(select(&d, "[viewbox]"), ids("dv"));
}

#[test]
fn deep_document_matching_is_iterative() {
    // 100k-deep nesting through the DOM API: matching walks ancestors in a
    // loop, never recursing on document depth.
    let mut d = Document::new();
    let mut parent = d.root();
    let first = d.create_html_element("div", &[("class", "top")]);
    d.append_child(parent, first).unwrap();
    parent = first;
    for _ in 0..100_000 {
        let c = d.create_html_element("div", &[]);
        d.append_child(parent, c).unwrap();
        parent = c;
    }
    let leaf = d.create_html_element("span", &[("id", "leaf")]);
    d.append_child(parent, leaf).unwrap();
    let list = SelectorList::parse(".top span, .missing span, :has(> .x) span").unwrap();
    let mut caches = MatchCaches::new();
    let mut cx = MatchingContext::new(&d, &mut caches);
    assert!(matches_list(&list, leaf, &mut cx));
    let missing = SelectorList::parse(".missing div span").unwrap();
    assert!(!matches_list(&missing, leaf, &mut cx));
    let body_like = d.element(first).unwrap();
    assert!(body_like.has_class(&ferrite_dom::Atom::from("top")));
    assert_eq!(d.element(leaf).unwrap().name.local, atoms::SPAN);
}

#[test]
fn trees_of_script_created_documents_match_by_their_document_type() {
    // An XML document created by script in an HTML page's arena: its HTML
    // elements match type selectors case-sensitively; the page's do not.
    let mut d = doc("<!doctype html><div id=page></div>");
    let xml = d.create_document(ferrite_dom::document::DocumentInfo {
        kind: ferrite_dom::DocumentKind::Xml,
        ..Default::default()
    });
    let root = d
        .create_element_ns_in(xml, Some("http://www.w3.org/1999/xhtml"), "DIV")
        .unwrap();
    d.append_child(xml, root).unwrap();
    let lower = ferrite_css::query::query_selector_all(&d, xml, "div").unwrap();
    let upper = ferrite_css::query::query_selector_all(&d, xml, "DIV").unwrap();
    assert_eq!((lower.len(), upper.len()), (0, 1));
    let page = ferrite_css::query::query_selector_all(&d, d.root(), "DIV").unwrap();
    assert_eq!(page.len(), 1);
}
