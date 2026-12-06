//! Unit tests: DOM construction, namespaces, entities, errors, limits and
//! serialization round trips.

use ferrite_dom::{Document, DocumentKind, Namespace, NodeData, NodeId, QuirksMode};

use super::*;

fn parse(s: &str) -> XmlParseResult {
    parse_xml_document(s.as_bytes(), &XmlParseOptions::default())
}

/// A compact tree dump: one line per node, children indented.
pub(crate) fn dump(doc: &Document) -> String {
    let mut out = String::new();
    let mut work: Vec<(NodeId, usize)> = doc.children(doc.root()).map(|c| (c, 0)).collect();
    work.reverse();
    while let Some((n, depth)) = work.pop() {
        out.push_str(&"  ".repeat(depth));
        match doc.data(n) {
            NodeData::Element(e) => {
                out.push('<');
                if let Some(p) = &e.name.prefix {
                    out.push_str(p.as_str());
                    out.push(':');
                }
                out.push_str(e.name.local.as_str());
                if e.name.ns != Namespace::None {
                    out.push_str(&format!(" {{{}}}", e.name.ns.url()));
                }
                for a in &e.attrs {
                    out.push(' ');
                    if a.name.ns != Namespace::None {
                        out.push_str(&format!("{{{}}}", a.name.ns.url()));
                    }
                    if let Some(p) = &a.name.prefix {
                        out.push_str(p.as_str());
                        out.push(':');
                    }
                    out.push_str(&format!("{}={:?}", a.name.local, a.value));
                }
                out.push('>');
            }
            NodeData::Text(t) => out.push_str(&format!("{t:?}")),
            NodeData::Comment(t) => out.push_str(&format!("<!--{t}-->")),
            NodeData::ProcessingInstruction { target, data } => {
                out.push_str(&format!("<?{target} {data:?}?>"))
            }
            NodeData::Doctype(d) => out.push_str(&format!(
                "<!DOCTYPE {} {:?} {:?}>",
                d.name, d.public_id, d.system_id
            )),
            NodeData::Document | NodeData::DocumentFragment => out.push_str("#fragment"),
        }
        out.push('\n');
        let parent = doc.template_contents(n).unwrap_or(n);
        if doc.template_contents(n).is_some() {
            out.push_str(&"  ".repeat(depth + 1));
            out.push_str("content\n");
        }
        let start = work.len();
        let extra = usize::from(doc.template_contents(n).is_some());
        work.extend(doc.children(parent).map(|c| (c, depth + 1 + extra)));
        if let Some(s) = work.get_mut(start..) {
            s.reverse();
        }
    }
    out
}

fn ok(s: &str) -> String {
    let r = parse(s);
    assert!(r.error.is_none(), "{s:?}: {:?}", r.error);
    assert_eq!(r.document.kind, DocumentKind::Xml);
    assert_eq!(r.document.quirks_mode(), QuirksMode::NoQuirks);
    roundtrip(&r.document);
    dump(&r.document)
}

fn err(s: &str) -> XmlError {
    let r = parse(s);
    roundtrip(&r.document);
    r.error
        .unwrap_or_else(|| panic!("{s:?} should not be well-formed"))
}

/// Serializing and reparsing gives the same tree.
fn roundtrip(doc: &Document) {
    let text = serialize_document(doc);
    let again = parse(&text);
    assert_eq!(dump(doc), dump(&again.document), "round trip of {text:?}");
    if doc.document_element().is_some() {
        assert!(again.error.is_none(), "{text:?}: {:?}", again.error);
    }
}

#[test]
fn elements_text_and_attributes() {
    assert_eq!(
        ok("<?xml version='1.0'?>\n<a x='1' y=\"2\">t<b/>u<c>v</c></a>\n"),
        "<a x=\"1\" y=\"2\">\n  \"t\"\n  <b>\n  \"u\"\n  <c>\n    \"v\"\n"
    );
    // No case folding.
    assert_eq!(ok("<A B='x'><a/></A>"), "<A B=\"x\">\n  <a>\n");
}

#[test]
fn misc_nodes() {
    assert_eq!(
        ok(
            "<!DOCTYPE r SYSTEM 'r.dtd'><?pi  data ?><!--c--><r><![CDATA[<x>&]]>y<?p?></r><!--after-->"
        ),
        "<!DOCTYPE r \"\" \"r.dtd\">\n<?pi \"data \"?>\n<!--c-->\n<r>\n  \"<x>&y\"\n  <?p \"\"?>\n<!--after-->\n"
    );
}

#[test]
fn namespaces() {
    let out = ok(concat!(
        "<html xmlns='http://www.w3.org/1999/xhtml' xmlns:s='http://www.w3.org/2000/svg'>",
        "<s:svg s:a='1' b='2' xml:lang='en'><g xmlns=''/></s:svg></html>"
    ));
    assert_eq!(
        out,
        concat!(
            "<html {http://www.w3.org/1999/xhtml} {http://www.w3.org/2000/xmlns/}xmlns=\"http://www.w3.org/1999/xhtml\" ",
            "{http://www.w3.org/2000/xmlns/}xmlns:s=\"http://www.w3.org/2000/svg\">\n",
            "  <s:svg {http://www.w3.org/2000/svg} {http://www.w3.org/2000/svg}s:a=\"1\" b=\"2\" ",
            "{http://www.w3.org/XML/1998/namespace}xml:lang=\"en\">\n",
            "    <g {http://www.w3.org/2000/xmlns/}xmlns=\"\">\n",
        )
    );
    assert!(err("<a:b/>").message.contains("not declared"));
    assert!(err("<a xmlns:p=''/>").message.contains("undeclared"));
    assert!(err("<a xmlns:xml='x'/>").message.contains("xml"));
    assert!(
        err("<a xmlns:p='http://www.w3.org/XML/1998/namespace'/>")
            .message
            .contains("cannot be bound")
    );
    assert!(
        err("<a xmlns='http://www.w3.org/2000/xmlns/'/>")
            .message
            .contains("default namespace")
    );
    assert!(err("<a xmlns:xmlns='x'/>").message.contains("xmlns"));
    assert!(err("<xmlns:a xmlns:xmlns='x'/>").message.contains("xmlns"));
    assert!(err("<a:b:c xmlns:a='x'/>").message.contains("qualified"));
    assert!(
        err("<a xmlns:p='u' xmlns:q='u' p:x='1' q:x='2'/>")
            .message
            .contains("duplicate")
    );
    assert!(err("<a x='1' x='2'/>").message.contains("duplicate"));
    // Scope ends with the element.
    assert!(
        err("<r><a xmlns:p='u'/><p:b/></r>")
            .message
            .contains("not declared")
    );
    ok("<a xmlns:xml='http://www.w3.org/XML/1998/namespace'/>");
}

#[test]
fn references() {
    assert_eq!(
        ok("<a t='&lt;&#x41;&#66;&#10;'>&amp;&lt;&gt;&apos;&quot;&#x10FFFF;</a>"),
        "<a t=\"<AB\\n\">\n  \"&<>'\\\"\\u{10ffff}\"\n"
    );
    assert!(err("<a>&nbsp;</a>").message.contains("undefined entity"));
    assert!(err("<a>&#0;</a>").message.contains("legal"));
    assert!(err("<a>&#xD800;</a>").message.contains("legal"));
    assert!(err("<a>&#X41;</a>").message.contains("malformed"));
    assert!(err("<a>& </a>").message.contains("&amp;"));
    assert!(err("<a>&a</a>").message.contains("';'"));
    assert!(err("<a>&#99999999999;</a>").message.contains("range"));
}

#[test]
fn attribute_value_normalization() {
    // §3.3.3: white space characters become spaces; character references
    // are kept; declared non-CDATA types collapse spaces.
    let doc = "<!DOCTYPE a [<!ATTLIST a t NMTOKENS #IMPLIED d CDATA 'x  y' n ID #IMPLIED>\
               <!ENTITY e 'p\tq'>]><a c='\n1\t2 ' t='  a\n  b ' n=' i ' e='&e;&#9;'/>";
    assert_eq!(
        ok(doc),
        "<!DOCTYPE a \"\" \"\">\n<a c=\" 1 2 \" t=\"a b\" n=\"i\" e=\"p q\\t\" d=\"x  y\">\n"
    );
    assert!(err("<a b='<'/>").message.contains("'<'"));
    assert!(err("<a b=c/>").message.contains("quoted"));
}

#[test]
fn internal_entities() {
    let doc =
        "<!DOCTYPE r [\n<!ENTITY e 'x<b>&f;</b>y'>\n<!ENTITY f \"F&#38;#60;\">\n]><r>&e;&e;</r>";
    assert_eq!(
        ok(doc),
        "<!DOCTYPE r \"\" \"\">\n<r>\n  \"x\"\n  <b>\n    \"F<\"\n  \"yx\"\n  <b>\n    \"F<\"\n  \"y\"\n"
    );
    // Unbalanced replacement text.
    assert!(
        err("<!DOCTYPE r [<!ENTITY e '<b>'>]><r>&e;</b></r>")
            .message
            .contains("entity")
    );
    assert!(
        err("<!DOCTYPE r [<!ENTITY e '</r><r>'>]><r>&e;</r>")
            .message
            .contains("outside the entity")
    );
    // Recursion.
    assert!(
        err("<!DOCTYPE r [<!ENTITY a '&b;'><!ENTITY b '&a;'>]><r>&a;</r>")
            .message
            .contains("recursive")
    );
    assert!(
        err("<!DOCTYPE r [<!ENTITY a '&b;'><!ENTITY b '&a;'>]><r x='&a;'/>")
            .message
            .contains("recursive")
    );
    // No '<' in attribute values, even through entities.
    assert!(
        err("<!DOCTYPE r [<!ENTITY a '&#60;'>]><r x='&a;'/>")
            .message
            .contains("'<'")
    );
    ok("<!DOCTYPE r [<!ENTITY a '&#38;#60;'>]><r x='&a;'/>");
    // External and unparsed entities.
    assert!(
        err("<!DOCTYPE r [<!ENTITY e SYSTEM 'e.xml'>]><r x='&e;'/>")
            .message
            .contains("external")
    );
    assert_eq!(
        ok("<!DOCTYPE r [<!ENTITY e SYSTEM 'e.xml'>]><r>a&e;b</r>"),
        "<!DOCTYPE r \"\" \"\">\n<r>\n  \"ab\"\n"
    );
    assert!(
        err("<!DOCTYPE r [<!NOTATION n SYSTEM 'n'><!ENTITY e SYSTEM 'e' NDATA n>]><r>&e;</r>")
            .message
            .contains("unparsed")
    );
    // The first declaration binds; predefined ones cannot be redefined.
    assert_eq!(
        ok("<!DOCTYPE r [<!ENTITY e '1'><!ENTITY e '2'><!ENTITY lt 'no'>]><r>&e;&lt;</r>"),
        "<!DOCTYPE r \"\" \"\">\n<r>\n  \"1<\"\n"
    );
    // Undeclared entities are only fatal without an external subset or
    // parameter entity references (WFC: Entity Declared).
    assert_eq!(
        ok("<!DOCTYPE r SYSTEM 'r.dtd'><r>a&undeclared;b</r>"),
        "<!DOCTYPE r \"\" \"r.dtd\">\n<r>\n  \"ab\"\n"
    );
    assert!(
        err("<?xml version='1.0' standalone='yes'?><!DOCTYPE r SYSTEM 'r.dtd'><r>&u;</r>")
            .message
            .contains("undefined")
    );
}

#[test]
fn parameter_entities() {
    let doc = "<!DOCTYPE r [<!ENTITY % decls '<!ENTITY e \"E\"><!ATTLIST r a CDATA \"d\">'>%decls;]><r>&e;</r>";
    assert_eq!(ok(doc), "<!DOCTYPE r \"\" \"\">\n<r a=\"d\">\n  \"E\"\n");
    // PE references inside declarations are not allowed in the internal subset.
    assert!(
        err("<!DOCTYPE r [<!ENTITY % p 'x'><!ENTITY e '%p;'>]><r/>")
            .message
            .contains("parameter entity")
    );
    // After an unread parameter entity, declarations are not processed.
    assert_eq!(
        ok("<!DOCTYPE r [<!ENTITY % ext SYSTEM 'x.ent'>%ext;<!ATTLIST r a CDATA 'd'>]><r/>"),
        "<!DOCTYPE r \"\" \"\">\n<r>\n"
    );
    // Conditional sections only inside parameter entities.
    assert!(
        err("<!DOCTYPE r [<![INCLUDE[]]>]><r/>")
            .message
            .contains("conditional")
    );
    assert_eq!(
        ok(
            "<!DOCTYPE r [<!ENTITY % c '<![IGNORE[<![x[]]> junk ]]><![INCLUDE[<!ENTITY e \"I\">]]>'>%c;]><r>&e;</r>"
        ),
        "<!DOCTYPE r \"\" \"\">\n<r>\n  \"I\"\n"
    );
    // A PE reference in a PE's literal is a reference inside a declaration.
    err("<!DOCTYPE r [<!ENTITY % a '%a;'>]><r/>");
    // A parameter entity's text must hold whole declarations.
    err("<!DOCTYPE r [<!ENTITY % a '<!ENTITY'>%a; x 'y'>]><r/>");
    assert!(
        err("<!DOCTYPE r [<!ENTITY % a '&#37;a;'>%a;]><r/>")
            .message
            .contains("recursive")
    );
}

#[test]
fn dtd_declarations() {
    ok("<!DOCTYPE r [\
        <!ELEMENT r (a|(b,c)*|d?)+>\
        <!ELEMENT a (#PCDATA)>\
        <!ELEMENT b (#PCDATA|a|c)*>\
        <!ELEMENT c EMPTY>\
        <!ELEMENT d ANY>\
        <!ATTLIST r x (p|q) 'p' y NOTATION (n) #IMPLIED z ENTITY #IMPLIED w CDATA #FIXED 'w'>\
        <!NOTATION n PUBLIC 'pub'>\
        <!NOTATION m SYSTEM 'sys'>\
        <!--comment--><?pi data?>\
        ]><r/>");
    for bad in [
        "<!DOCTYPE r [<!ELEMENT r (a,b|c)>]><r/>",
        "<!DOCTYPE r [<!ELEMENT r (#PCDATA|a)>]><r/>",
        "<!DOCTYPE r [<!ELEMENT r ()>]><r/>",
        "<!DOCTYPE r [<!ELEMENT r (a,#PCDATA)>]><r/>",
        "<!DOCTYPE r [<!ELEMENT r>]><r/>",
        "<!DOCTYPE r [<!ATTLIST r a BOGUS #IMPLIED>]><r/>",
        "<!DOCTYPE r [<!ATTLIST r a CDATA>]><r/>",
        "<!DOCTYPE r [<!ENTITY a:b 'x'>]><r/>",
        "<!DOCTYPE r [<!ENTITY e 'x' NDATA n>]><r/>",
        "<!DOCTYPE r [<!ENTITY % e SYSTEM 'x' NDATA n>]><r/>",
        "<!DOCTYPE r [<!NOTATION n>]><r/>",
        "<!DOCTYPE r [<!ENTITY e \"x\" junk>]><r/>",
        "<!DOCTYPE r [<?xml version='1.0'?>]><r/>",
        "<!DOCTYPE r [<!-- a -- b -->]><r/>",
        "<!DOCTYPE r PUBLIC 'a{b' 'x'><r/>",
        "<!DOCTYPE r PUBLIC 'a'><r/>",
        "<!DOCTYPE r [<!ENTITY e 'x'>",
        "<!DOCTYPE r [ junk ]><r/>",
    ] {
        err(bad);
    }
}

#[test]
fn well_formedness_errors() {
    for (bad, line, column) in [
        ("", 1, 1),
        ("<a>", 1, 4),
        ("<a></b>", 1, 4),
        ("<a/><b/>", 1, 5),
        ("text<a/>", 1, 1),
        ("<a/>text", 1, 5),
        ("<a>]]></a>", 1, 4),
        ("<a><!-- -- --></a>", 1, 9),
        ("<a><!-- ---></a>", 1, 9),
        ("<a>\n\u{1}</a>", 2, 1),
        ("<a b='1'c='2'/>", 1, 9),
        ("<1a/>", 1, 2),
        ("<a><?xml version='1.0'?></a>", 1, 4),
        ("<a><?XmL x?></a>", 1, 4),
        ("<a><?a:b x?></a>", 1, 4),
        (" <?xml version='1.0'?><a/>", 1, 2),
        ("<?xml version='2.0'?><a/>", 1, 16),
        ("<?xml encoding='UTF-8'?><a/>", 1, 7),
        ("<?xml version='1.0' standalone='maybe'?><a/>", 1, 33),
        (
            "<?xml version='1.0' standalone='yes' encoding='UTF-8'?><a/>",
            1,
            38,
        ),
        ("<a><![CDATA[x</a>", 1, 4),
        ("<a><!DOCTYPE a></a>", 1, 4),
        ("<a/><!DOCTYPE a>", 1, 5),
        ("<!DOCTYPE a><!DOCTYPE a><a/>", 1, 13),
        ("<a>&#xFFFE;</a>", 1, 4),
        ("<a>\u{FFFF}</a>", 1, 4),
    ] {
        let e = err(bad);
        assert_eq!((e.line, e.column), (line, column), "{bad:?}: {e}");
    }
}

#[test]
fn partial_document_is_kept() {
    let r = parse("<r><p>one</p><p>two<b>bold</p></r>");
    let e = r.error.unwrap();
    assert!(e.message.contains("mismatched"), "{e}");
    assert_eq!(
        dump(&r.document),
        "<r>\n  <p>\n    \"one\"\n  <p>\n    \"two\"\n    <b>\n      \"bold\"\n"
    );
}

#[test]
fn encodings() {
    let r = parse_xml_document(
        b"<?xml version='1.0' encoding='ISO-8859-1'?><a>caf\xe9</a>",
        &XmlParseOptions::default(),
    );
    assert!(r.error.is_none());
    assert_eq!(r.encoding, encoding_rs::WINDOWS_1252);
    assert_eq!(dump(&r.document), "<a>\n  \"café\"\n");
    let utf16: Vec<u8> = "\u{FEFF}<a>é</a>"
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let r = parse_xml_document(&utf16, &XmlParseOptions::default());
    assert!(r.error.is_none(), "{:?}", r.error);
    assert_eq!(dump(&r.document), "<a>\n  \"é\"\n");
    // The transport charset wins over the declaration.
    let r = parse_xml_document(
        "<?xml version='1.0' encoding='ISO-8859-1'?><a>é</a>".as_bytes(),
        &XmlParseOptions {
            transport_charset: Some("utf-8".into()),
        },
    );
    assert_eq!(dump(&r.document), "<a>\n  \"é\"\n");
    // Malformed bytes: an error where they are, after earlier content.
    let r = parse_xml_document(b"<a>ok\n<b>x\xFF</b></a>", &XmlParseOptions::default());
    let e = r.error.unwrap();
    assert_eq!((e.line, e.column), (2, 5), "{e}");
    assert!(e.message.contains("encoding"));
    assert_eq!(
        dump(&r.document),
        "<a>\n  \"ok\\n\"\n  <b>\n    \"x\u{FFFD}\"\n"
    );
    // An earlier error wins.
    let e = parse_xml_document(b"<a></b>\xFF", &XmlParseOptions::default())
        .error
        .unwrap();
    assert!(e.message.contains("mismatched"));
    let e = parse_xml_document(
        b"<?xml version='1.0' encoding='x-bogus'?><a/>",
        &XmlParseOptions::default(),
    )
    .error
    .unwrap();
    assert!(e.message.contains("unsupported encoding"), "{e}");
    // Newlines are normalized everywhere.
    assert_eq!(ok("<a b='\r\n'>\r\n\r</a>"), "<a b=\" \">\n  \"\\n\\n\"\n");
}

#[test]
fn xhtml_named_references() {
    let xhtml = "<!DOCTYPE html PUBLIC '-//W3C//DTD XHTML 1.0 Strict//EN' \
                 'http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd'>\
                 <html xmlns='http://www.w3.org/1999/xhtml' title='&eacute;&NewLine;'>&nbsp;&hellip;&amp;</html>";
    let out = ok(xhtml);
    assert!(out.contains("title=\"é \">\n  \"\\u{a0}…&\""), "{out}");
    // Other doctypes do not get them (undeclared, external subset: skipped).
    assert!(
        ok("<!DOCTYPE html SYSTEM 'about:legacy-compat'><html>&nbsp;x</html>").contains("\"x\"")
    );
    // Internal declarations win.
    let own = "<!DOCTYPE html PUBLIC '-//W3C//DTD XHTML 1.1//EN' 'x' [<!ENTITY nbsp 'N'>]><html>&nbsp;</html>";
    assert!(ok(own).contains("\"N\""));
}

#[test]
fn template_contents() {
    let out = ok("<html xmlns='http://www.w3.org/1999/xhtml'><template><p>x</p></template></html>");
    assert!(
        out.contains("<template {http://www.w3.org/1999/xhtml}>\n    content\n      <p"),
        "{out}"
    );
    // Not in the XHTML namespace: an ordinary element.
    let out = ok("<template><p>x</p></template>");
    assert!(!out.contains("content"));
}

#[test]
fn default_attributes_declare_namespaces() {
    let doc = "<!DOCTYPE html [<!ATTLIST html xmlns CDATA #FIXED 'http://www.w3.org/1999/xhtml'>]><html><p/></html>";
    let out = ok(doc);
    assert!(out.contains("<p {http://www.w3.org/1999/xhtml}>"), "{out}");
}

#[test]
fn billion_laughs_is_stopped() {
    let mut dtd = String::from("<!DOCTYPE r [<!ENTITY l0 'lol'>");
    for i in 1..20 {
        let prev = format!("&l{};", i - 1);
        dtd.push_str(&format!("<!ENTITY l{i} '{}'>", prev.repeat(10)));
    }
    dtd.push_str("]><r a='&l19;'>&l19;</r>");
    let start = std::time::Instant::now();
    let r = parse(&dtd);
    assert!(r.error.unwrap().message.contains("expansion limit"));
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
    // Default attribute amplification is charged too.
    let mut doc = format!(
        "<!DOCTYPE r [<!ATTLIST e a CDATA '{}'>]><r>",
        "x".repeat(100_000)
    );
    doc.push_str(&"<e/>".repeat(2_000));
    doc.push_str("</r>");
    assert!(
        parse(&doc)
            .error
            .unwrap()
            .message
            .contains("expansion limit")
    );
}

#[test]
fn deep_nesting_is_bounded_and_linear() {
    let n = 100_000;
    let doc = format!("{}{}", "<a>".repeat(n), "</a>".repeat(n));
    let start = std::time::Instant::now();
    let r = parse(&doc);
    assert!(r.error.is_none());
    assert!(start.elapsed() < std::time::Duration::from_secs(10));
    // DOM depth is capped; every element is still there.
    let mut depth = 0;
    let mut node = r.document.document_element();
    while let Some(n) = node {
        depth += 1;
        node = r.document.element_children(n).next();
    }
    assert_eq!(depth, MAX_DOM_DEPTH + 1);
    let count = r
        .document
        .descendants(r.document.root())
        .filter(|&n| r.document.is_element(n))
        .count();
    assert_eq!(count, n);
    // Mismatched end tags are still detected beyond the cap.
    let bad = format!("{}</b>{}", "<a>".repeat(1000), "</a>".repeat(1000));
    assert!(parse(&bad).error.unwrap().message.contains("mismatched"));
    // Entity nesting.
    let mut dtd = String::from("<!DOCTYPE r [<!ENTITY e0 'x'>");
    for i in 1..100 {
        dtd.push_str(&format!("<!ENTITY e{i} '&e{};'>", i - 1));
    }
    dtd.push_str("]><r>&e99;</r>");
    assert!(
        parse(&dtd)
            .error
            .unwrap()
            .message
            .contains("nested too deeply")
    );
}

#[test]
fn many_attributes_and_namespaces_are_linear() {
    let attrs: String = (0..20_000).map(|i| format!(" a{i}='{i}'")).collect();
    let start = std::time::Instant::now();
    assert!(parse(&format!("<r{attrs}/>")).error.is_none());
    let dup = format!("<r{attrs} a5='x'/>");
    assert!(parse(&dup).error.unwrap().message.contains("duplicate"));
    let nested: String = (0..20_000)
        .map(|i| format!("<p:e xmlns:p='u{i}'>"))
        .collect();
    let doc = format!("<r xmlns:p='x'>{nested}{}</r>", "</p:e>".repeat(20_000));
    assert!(parse(&doc).error.is_none());
    assert!(start.elapsed() < std::time::Duration::from_secs(10));
}

#[test]
fn serializer_declares_missing_namespaces() {
    let mut doc = Document::new();
    let root = doc.root();
    let svg = doc.create_element(
        ferrite_dom::QualName::new(None, Namespace::Svg, ferrite_dom::Atom::from("svg")),
        vec![ferrite_dom::Attribute::new(
            ferrite_dom::QualName::new(
                Some(ferrite_dom::Atom::from("xlink")),
                Namespace::XLink,
                ferrite_dom::Atom::from("href"),
            ),
            "#a",
        )],
    );
    doc.append_child(root, svg).unwrap();
    let br = doc.create_html_element("br", &[("title", "a\"<&\n")]);
    doc.append_child(svg, br).unwrap();
    let p = doc.create_html_element("p", &[]);
    doc.append_child(svg, p).unwrap();
    let text = serialize_document(&doc);
    assert_eq!(
        text,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" xlink:href=\"#a\">\
         <br xmlns=\"http://www.w3.org/1999/xhtml\" title=\"a&quot;&lt;&amp;&#xA;\" />\
         <p xmlns=\"http://www.w3.org/1999/xhtml\"></p></svg>"
    );
    let again = parse(&text);
    assert!(again.error.is_none());
    assert_eq!(
        serialize_node(&again.document, again.document.document_element().unwrap()),
        text
    );
}

#[test]
fn html_named_reference_lookup() {
    assert_eq!(
        ferrite_html::tokenizer::named_character_reference("nbsp;"),
        Some("\u{a0}")
    );
    assert_eq!(
        ferrite_html::tokenizer::named_character_reference("nbsp"),
        Some("\u{a0}")
    );
    assert_eq!(
        ferrite_html::tokenizer::named_character_reference("bogus;"),
        None
    );
}
