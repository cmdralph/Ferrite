//! HTML fragment serialization (WHATWG HTML §13.3) through the public API.
//!
//! The first group builds DOMs by hand, so it does not depend on the
//! tokenizer. The round-trip group (parse → serialize → parse) needs the
//! real tokenizer: on a branch that still has the placeholder tokenizer
//! (which turns all input into a single character token) those tests detect
//! it and return early with a note instead of asserting.

use ferrite_dom::dump::html5lib_tree;
use ferrite_dom::{Atom, Attribute, Document, Namespace, NodeId, QualName, atoms};
use ferrite_html::{
    ParseOptions, SerializeOptions, parse_document, parse_fragment, serialize_children,
    serialize_children_with, serialize_node,
};

fn el(doc: &mut Document, ns: Namespace, local: &str, attrs: Vec<Attribute>) -> NodeId {
    doc.create_element(QualName::new(None, ns, Atom::from(local)), attrs)
}

fn attr(local: &str, value: &str) -> Attribute {
    Attribute::new(QualName::attr(Atom::from(local)), value)
}

fn ns_attr(prefix: Option<&str>, ns: Namespace, local: &str, value: &str) -> Attribute {
    Attribute::new(
        QualName::new(prefix.map(Atom::from), ns, Atom::from(local)),
        value,
    )
}

#[test]
fn void_elements_have_no_end_tag_or_children() {
    let mut d = Document::new();
    let div = d.create_html_element("div", &[]);
    for name in [
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source",
        "track", "wbr", "basefont", "bgsound", "frame", "keygen", "param",
    ] {
        let e = d.create_html_element(name, &[]);
        // Children of a void element (possible via the DOM) are not serialized.
        d.append_text(e, "ignored").unwrap();
        d.append_child(div, e).unwrap();
    }
    assert_eq!(
        serialize_children(&d, div),
        "<area><base><br><col><embed><hr><img><input><link><meta><source><track><wbr>\
         <basefont><bgsound><frame><keygen><param>"
    );
    let br = d.first_child(div).unwrap();
    assert_eq!(serialize_children(&d, br), "");
    // Void-ness is an HTML-namespace property.
    let svg_br = el(&mut d, Namespace::Svg, "br", vec![]);
    assert_eq!(serialize_node(&d, svg_br), "<br></br>");
}

#[test]
fn text_and_attribute_escaping() {
    let mut d = Document::new();
    let p = d.create_html_element("p", &[("title", "a&b<c>\"d\"\u{A0}'e'")]);
    d.append_text(p, "x & y < z > w \"q\" \u{A0} 'r'").unwrap();
    assert_eq!(
        serialize_node(&d, p),
        "<p title=\"a&amp;b&lt;c&gt;&quot;d&quot;&nbsp;'e'\">\
         x &amp; y &lt; z &gt; w \"q\" &nbsp; 'r'</p>"
    );
}

#[test]
fn raw_text_elements_are_literal() {
    let mut d = Document::new();
    let root = d.create_html_element("div", &[]);
    for name in [
        "style",
        "script",
        "xmp",
        "iframe",
        "noembed",
        "noframes",
        "plaintext",
        "noscript",
    ] {
        let e = d.create_html_element(name, &[]);
        d.append_text(e, "a<b>&c").unwrap();
        d.append_child(root, e).unwrap();
    }
    let literal = "<style>a<b>&c</style><script>a<b>&c</script><xmp>a<b>&c</xmp>\
                   <iframe>a<b>&c</iframe><noembed>a<b>&c</noembed>\
                   <noframes>a<b>&c</noframes><plaintext>a<b>&c</plaintext>";
    assert_eq!(
        serialize_children(&d, root),
        format!("{literal}<noscript>a<b>&c</noscript>")
    );
    let no_script = SerializeOptions { scripting: false };
    assert_eq!(
        serialize_children_with(&d, root, &no_script),
        format!("{literal}<noscript>a&lt;b&gt;&amp;c</noscript>")
    );
    // Only HTML raw text parents count: SVG <style> text is escaped.
    let svg_style = el(&mut d, Namespace::Svg, "style", vec![]);
    d.append_text(svg_style, "a<b").unwrap();
    assert_eq!(serialize_node(&d, svg_style), "<style>a&lt;b</style>");
}

#[test]
fn template_contents_are_serialized() {
    let mut d = Document::new();
    let t = d.create_html_element("template", &[("id", "t")]);
    let contents = d.template_contents(t).unwrap();
    let b = d.create_html_element("b", &[]);
    d.append_text(b, "x").unwrap();
    d.append_child(contents, b).unwrap();
    assert_eq!(
        serialize_node(&d, t),
        "<template id=\"t\"><b>x</b></template>"
    );
    assert_eq!(serialize_children(&d, t), "<b>x</b>");
    // A non-HTML element named template has no contents.
    let svg_t = el(&mut d, Namespace::Svg, "template", vec![]);
    assert_eq!(serialize_node(&d, svg_t), "<template></template>");
}

#[test]
fn foreign_names() {
    let mut d = Document::new();
    let svg = el(
        &mut d,
        Namespace::Svg,
        "svg",
        vec![
            attr("viewBox", "0 0 1 1"),
            ns_attr(None, Namespace::Xmlns, "xmlns", Namespace::SVG_URL),
            ns_attr(
                Some("xmlns"),
                Namespace::Xmlns,
                "xlink",
                Namespace::XLINK_URL,
            ),
            ns_attr(Some("xml"), Namespace::Xml, "lang", "en"),
        ],
    );
    let grad = el(&mut d, Namespace::Svg, "linearGradient", vec![]);
    let use_ = el(
        &mut d,
        Namespace::Svg,
        "use",
        vec![ns_attr(Some("xlink"), Namespace::XLink, "href", "#g")],
    );
    d.append_child(svg, grad).unwrap();
    d.append_child(svg, use_).unwrap();
    assert_eq!(
        serialize_node(&d, svg),
        "<svg viewBox=\"0 0 1 1\" xmlns=\"http://www.w3.org/2000/svg\" \
         xmlns:xlink=\"http://www.w3.org/1999/xlink\" xml:lang=\"en\">\
         <linearGradient></linearGradient><use xlink:href=\"#g\"></use></svg>"
    );
    // Elements and attributes in other namespaces use their qualified names.
    let other = Namespace::Other(Atom::from("urn:x"));
    let x = d.create_element(
        QualName::new(Some(Atom::from("x")), other.clone(), Atom::from("thing")),
        vec![Attribute::new(
            QualName::new(Some(Atom::from("x")), other, Atom::from("a")),
            "1",
        )],
    );
    assert_eq!(serialize_node(&d, x), "<x:thing x:a=\"1\"></x:thing>");
    let math = el(
        &mut d,
        Namespace::MathMl,
        "mi",
        vec![attr("definitionURL", "u")],
    );
    assert_eq!(serialize_node(&d, math), "<mi definitionURL=\"u\"></mi>");
}

#[test]
fn other_node_types() {
    let mut d = Document::new();
    let root = d.root();
    let dt = d.create_doctype("html", "-//pub", "sys");
    let c = d.create_comment(" note ");
    let pi = d.create_processing_instruction("xml-stylesheet", "href=\"a\"");
    let html = d.create_html_element("html", &[]);
    for n in [dt, c, pi, html] {
        d.append_child(root, n).unwrap();
    }
    let t = d.append_text(html, "a<").unwrap();
    assert_eq!(
        serialize_children(&d, root),
        "<!DOCTYPE html><!-- note --><?xml-stylesheet href=\"a\"?><html>a&lt;</html>"
    );
    assert_eq!(serialize_node(&d, root), serialize_children(&d, root));
    assert_eq!(serialize_node(&d, t), "a&lt;");
    assert_eq!(serialize_node(&d, c), "<!-- note -->");
    let frag = d.create_fragment();
    let span = d.create_html_element("span", &[]);
    d.append_child(frag, span).unwrap();
    assert_eq!(serialize_node(&d, frag), "<span></span>");
    assert_eq!(serialize_children(&d, frag), "<span></span>");
}

#[test]
fn attribute_order_is_stable() {
    let mut d = Document::new();
    let e = d.create_html_element("div", &[("b", "2"), ("a", "1"), ("c", "3")]);
    let once = serialize_node(&d, e);
    assert_eq!(once, "<div b=\"2\" a=\"1\" c=\"3\"></div>");
    assert_eq!(serialize_node(&d, e), once);
}

/// Whether this build has a real tokenizer (the placeholder produces no
/// elements from markup).
fn has_real_tokenizer() -> bool {
    let doc = parse_document("<p>x</p>", &ParseOptions::default());
    let found = doc
        .descendants(doc.root())
        .any(|n| doc.is_html_element(n, &atoms::P));
    if !found {
        println!("placeholder tokenizer detected: round-trip assertions skipped");
    }
    found
}

fn dump_doc(doc: &Document) -> String {
    html5lib_tree(doc, doc.root())
}

#[test]
fn document_round_trips() {
    if !has_real_tokenizer() {
        return;
    }
    let opts = ParseOptions::default();
    let inputs = [
        "<!DOCTYPE html><html lang=en><head><meta charset=utf-8><title>a &amp; b &lt;c&gt;</title>\
         <style>p > q { content: \"&amp;\" }</style><script>if (a < b && c > d) {}</script>\
         </head><body><p class='x y' title=\"&quot;q&quot; &lt;&gt;\">1 &lt; 2&nbsp;3</p>\
         <!--c--><br><img src=a alt=\"\"><table><caption>c</caption><colgroup><col></colgroup>\
         <thead><tr><th>h</th></tr></thead><tbody><tr><td>x</td></tr></tbody></table>\
         <template><b>t</b><tr><td>in template</td></tr></template>\
         <textarea>&lt;/textarea&gt; &amp;</textarea><pre>no leading newline</pre>\
         <select><option selected>o</option><optgroup label=g><option>p</option></optgroup></select>\
         </body></html>",
        "<!DOCTYPE html><svg viewBox=\"0 0 1 1\" xmlns:xlink=\"http://www.w3.org/1999/xlink\">\
         <linearGradient id=g></linearGradient><use xlink:href=\"#g\"/><foreignObject><p>html</p>\
         </foreignObject><![CDATA[<x>]]></svg><math><mi>x</mi><annotation-xml encoding=\"text/html\">\
         <div>h</div></annotation-xml></math>",
        "<!DOCTYPE html><ul><li>a<li>b</ul><dl><dt>x<dd>y</dl><ruby>a<rt>b</ruby><p>p1<p>p2",
        "<!DOCTYPE html><frameset><frame src=a><frameset><frame></frameset></frameset>",
        "<!DOCTYPE html><noscript><p>alt</p></noscript><xmp><b>&amp;</xmp>",
    ];
    for input in inputs {
        let first = parse_document(input, &opts);
        let html = serialize_children(&first, first.root());
        let second = parse_document(&html, &opts);
        assert_eq!(
            dump_doc(&second),
            dump_doc(&first),
            "round trip changed the tree\ninput: {input:?}\nserialized: {html}"
        );
        assert_eq!(serialize_children(&second, second.root()), html);
    }
}

#[test]
fn fragment_round_trips_and_inner_html() {
    if !has_real_tokenizer() {
        return;
    }
    let opts = ParseOptions::default();
    let mut doc = Document::new();
    let div = doc.create_html_element("div", &[]);
    let cases = [
        ("div", "<p>a<b>b</b></p><!--c-->text &amp; more"),
        ("td", "<b>bold</b> <i>it</i>"),
        ("tbody", "<tr><td>1</td><td>2</td></tr>"),
        ("select", "<option>a</option><option selected>b</option>"),
        ("textarea", "<b>not markup</b> &amp;"),
        ("template", "<td>cell</td>"),
    ];
    for (context, input) in cases {
        let ctx = doc.create_html_element(context, &[]);
        let frag = parse_fragment(&mut doc, ctx, input, &opts);
        let html = serialize_children(&doc, frag);
        let again = parse_fragment(&mut doc, ctx, &html, &opts);
        assert_eq!(
            html5lib_tree(&doc, again),
            html5lib_tree(&doc, frag),
            "context <{context}> input {input:?} serialized {html:?}"
        );
    }
    // innerHTML of a parsed element.
    let frag = parse_fragment(
        &mut doc,
        div,
        "<span id=s title='a\"b'>x<br>y</span>",
        &opts,
    );
    let span = doc.first_child(frag).unwrap();
    assert_eq!(serialize_children(&doc, span), "x<br>y");
    assert_eq!(
        serialize_node(&doc, span),
        "<span id=\"s\" title=\"a&quot;b\">x<br>y</span>"
    );
}

#[test]
fn known_non_round_trips_match_the_spec_examples() {
    if !has_real_tokenizer() {
        return;
    }
    // §13.3: the leading newline of a <pre> is not preserved...
    let opts = ParseOptions::default();
    let doc = parse_document("<!DOCTYPE html><pre>\n\nHello.</pre>", &opts);
    let html = serialize_children(&doc, doc.root());
    assert!(html.contains("<pre>\nHello.</pre>"), "{html}");
    let again = parse_document(&html, &opts);
    let pre = again
        .descendants(again.root())
        .find(|&n| again.is_html_element(n, &atoms::PRE))
        .unwrap();
    assert_eq!(again.text_content(pre), "Hello.");
    // ...and foster-parented <a> nesting is flattened by a reparse.
    let doc = parse_document("<a><table><a>", &opts);
    assert_eq!(
        serialize_children(&doc, doc.root()),
        "<html><head></head><body><a><a></a><table></table></a></body></html>"
    );
}
