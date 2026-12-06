//! Well-formedness conformance cases written from the XML 1.0 (Fifth
//! Edition) and Namespaces in XML 1.0 (Third Edition) productions and
//! constraints, one or more per production / WFC / NSC, in the style of the
//! W3C XML Conformance Test Suite ("not-wf" documents must be rejected,
//! "wf" documents accepted). The W3C suite itself runs from
//! `tests/xmlconf.rs` when it is vendored under `tests/data/xmlconf/`.
//!
//! Every case must pass: the suite enforces 100% (`PASS_FLOOR` equals the
//! number of cases).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use ferrite_xml::{XmlParseOptions, parse_xml_document};

/// `(section, well-formed?, document)`.
const CASES: &[(&str, bool, &str)] = &[
    // §2.1 document ::= prolog element Misc*
    ("2.1 empty", false, ""),
    ("2.1 only whitespace", false, " \n"),
    ("2.1 only prolog", false, "<?xml version='1.0'?><!-- c -->"),
    ("2.1 two roots", false, "<a/><b/>"),
    ("2.1 text before root", false, "x<a/>"),
    ("2.1 text after root", false, "<a/>x"),
    ("2.1 misc after root", true, "<a/><!--c--><?p?> \n"),
    ("2.1 minimal", true, "<a/>"),
    // §2.2 Char
    ("2.2 NUL", false, "<a>\u{0}</a>"),
    ("2.2 C0 control", false, "<a>\u{1B}</a>"),
    ("2.2 U+FFFE", false, "<a>\u{FFFE}</a>"),
    ("2.2 U+FFFF in attribute", false, "<a b='\u{FFFF}'/>"),
    ("2.2 C1 controls are allowed", true, "<a>\u{85}\u{9F}</a>"),
    ("2.2 astral", true, "<a>\u{1F600}\u{10FFFF}</a>"),
    ("2.2 control in comment", false, "<a><!--\u{2}--></a>"),
    ("2.2 control in PI", false, "<a><?p \u{2}?></a>"),
    ("2.2 control in CDATA", false, "<a><![CDATA[\u{2}]]></a>"),
    // §2.3 names
    ("2.3 digit start", false, "<1/>"),
    ("2.3 dash start", false, "<-a/>"),
    ("2.3 dot start", false, "<.a/>"),
    ("2.3 name chars", true, "<a-b.c_d\u{B7}e\u{300}/>"),
    ("2.3 non-ASCII start", true, "<\u{C0}\u{4E00}/>"),
    ("2.3 excluded U+00D7", false, "<\u{D7}/>"),
    ("2.3 U+037E excluded", false, "<\u{37E}/>"),
    ("2.3 combining start", false, "<\u{300}a/>"),
    ("2.3 attribute name", false, "<a 1b='x'/>"),
    // §2.3 literals
    ("2.3 attr unquoted", false, "<a b=c/>"),
    ("2.3 attr unterminated", false, "<a b='c/>"),
    ("2.3 attr mixed quotes", true, "<a b=\"'\" c='\"'/>"),
    ("2.3 attr no value", false, "<a b/>"),
    ("2.3 attr no equals", false, "<a b 'c'/>"),
    (
        "2.3 pubid bad char",
        false,
        "<!DOCTYPE a PUBLIC 'a{' 's'><a/>",
    ),
    (
        "2.3 pubid apostrophe in double quotes",
        true,
        "<!DOCTYPE a PUBLIC \"it's\" 's'><a/>",
    ),
    (
        "2.3 system literal",
        true,
        "<!DOCTYPE a SYSTEM \"a'b\"><a/>",
    ),
    // §2.4 character data
    ("2.4 ]]> in content", false, "<a>]]></a>"),
    ("2.4 ]] > ok", true, "<a>]] ></a>"),
    ("2.4 ] ok", true, "<a>]]</a>"),
    ("2.4 bare &", false, "<a>&</a>"),
    ("2.4 bare & space", false, "<a>a & b</a>"),
    ("2.4 bare <", false, "<a>a < b</a>"),
    ("2.4 > ok", true, "<a>a > b</a>"),
    // §2.5 comments
    ("2.5 comment", true, "<a><!-- x - y --></a>"),
    ("2.5 empty comment", true, "<a><!----></a>"),
    ("2.5 double dash", false, "<a><!-- x -- y --></a>"),
    ("2.5 ends with dash", false, "<a><!-- x ---></a>"),
    ("2.5 unterminated", false, "<a><!-- x </a>"),
    ("2.5 short open", false, "<a><!- x --></a>"),
    ("2.5 in prolog and epilog", true, "<!--a--><a/><!--b-->"),
    (
        "2.5 before declaration",
        false,
        "<!--a--><?xml version='1.0'?><a/>",
    ),
    // §2.6 processing instructions
    ("2.6 PI", true, "<a><?target data?></a>"),
    ("2.6 PI no data", true, "<a><?target?></a>"),
    ("2.6 PI data needs space", false, "<a><?target-data?x?></a>"),
    ("2.6 PI xml reserved", false, "<a><?xml data?></a>"),
    ("2.6 PI XmL reserved", false, "<a><?XmL data?></a>"),
    (
        "2.6 PI xml-prefixed ok",
        true,
        "<a><?xml-stylesheet href='a'?></a>",
    ),
    ("2.6 PI no target", false, "<a><? data?></a>"),
    ("2.6 PI unterminated", false, "<a><?t data</a>"),
    (
        "2.6 PI in prolog",
        true,
        "<?xml-stylesheet href='a.css'?><a/>",
    ),
    // §2.7 CDATA
    ("2.7 CDATA", true, "<a><![CDATA[<&>]]]]></a>"),
    ("2.7 CDATA unterminated", false, "<a><![CDATA[x</a>"),
    ("2.7 CDATA lowercase", false, "<a><![cdata[x]]></a>"),
    ("2.7 CDATA outside root", false, "<![CDATA[x]]><a/>"),
    (
        "2.7 CDATA nested marker",
        true,
        "<a><![CDATA[<![CDATA[]]></a>",
    ),
    // §2.8 prolog, XML declaration, doctype
    (
        "2.8 declaration",
        true,
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?><a/>",
    ),
    (
        "2.8 declaration single quotes",
        true,
        "<?xml version='1.0'?><a/>",
    ),
    (
        "2.8 version 1.1 read as 1.0",
        true,
        "<?xml version='1.1'?><a/>",
    ),
    ("2.8 version 2.0", false, "<?xml version='2.0'?><a/>"),
    ("2.8 version missing", false, "<?xml encoding='UTF-8'?><a/>"),
    ("2.8 version only", true, "<?xml version='1.0' ?><a/>"),
    (
        "2.8 order",
        false,
        "<?xml version='1.0' standalone='yes' encoding='UTF-8'?><a/>",
    ),
    (
        "2.8 standalone value",
        false,
        "<?xml version='1.0' standalone='YES'?><a/>",
    ),
    (
        "2.8 unknown pseudo-attribute",
        false,
        "<?xml version='1.0' foo='bar'?><a/>",
    ),
    (
        "2.8 no space",
        false,
        "<?xml version='1.0'encoding='UTF-8'?><a/>",
    ),
    (
        "2.8 bad encoding name",
        false,
        "<?xml version='1.0' encoding='1UTF'?><a/>",
    ),
    (
        "2.8 declaration not first",
        false,
        "\n<?xml version='1.0'?><a/>",
    ),
    (
        "2.8 declaration twice",
        false,
        "<?xml version='1.0'?><?xml version='1.0'?><a/>",
    ),
    ("2.8 uppercase XML", false, "<?XML version='1.0'?><a/>"),
    ("2.8 doctype", true, "<!DOCTYPE a><a/>"),
    (
        "2.8 doctype system",
        true,
        "<!DOCTYPE a SYSTEM 'a.dtd'><a/>",
    ),
    (
        "2.8 doctype public",
        true,
        "<!DOCTYPE a PUBLIC '-//A//EN' 'a.dtd'><a/>",
    ),
    (
        "2.8 doctype public without system",
        false,
        "<!DOCTYPE a PUBLIC '-//A//EN'><a/>",
    ),
    ("2.8 doctype lowercase", false, "<!doctype a><a/>"),
    ("2.8 doctype after root", false, "<a/><!DOCTYPE a>"),
    ("2.8 two doctypes", false, "<!DOCTYPE a><!DOCTYPE a><a/>"),
    ("2.8 doctype no space", false, "<!DOCTYPEa><a/>"),
    ("2.8 doctype no name", false, "<!DOCTYPE><a/>"),
    ("2.8 doctype in content", false, "<a><!DOCTYPE a></a>"),
    (
        "2.8 internal subset",
        true,
        "<!DOCTYPE a [ <!-- c --> <?p d?> ]><a/>",
    ),
    ("2.8 unterminated subset", false, "<!DOCTYPE a [ <!-- c -->"),
    ("2.8 junk in subset", false, "<!DOCTYPE a [ junk ]><a/>"),
    (
        "2.8 subset text",
        false,
        "<!DOCTYPE a [ <!ELEMENT a EMPTY> x ]><a/>",
    ),
    (
        "2.8 conditional in internal subset",
        false,
        "<!DOCTYPE a [<![INCLUDE[]]>]><a/>",
    ),
    // §2.9 standalone (WFC: Entity Declared)
    (
        "2.9 standalone undeclared entity",
        false,
        "<?xml version='1.0' standalone='yes'?><!DOCTYPE a SYSTEM 'a.dtd'><a>&e;</a>",
    ),
    (
        "2.9 external subset undeclared entity",
        true,
        "<!DOCTYPE a SYSTEM 'a.dtd'><a>&e;</a>",
    ),
    ("2.9 no DTD undeclared entity", false, "<a>&e;</a>"),
    (
        "2.9 internal subset only",
        false,
        "<!DOCTYPE a [<!ENTITY f 'x'>]><a>&e;</a>",
    ),
    (
        "2.9 unread PE: undeclared is not fatal",
        true,
        "<!DOCTYPE a [<!ENTITY % p SYSTEM 'p.ent'>%p;]><a>&e;</a>",
    ),
    // §3 elements
    ("3 mismatched end tag", false, "<a></b>"),
    ("3 case-sensitive end tag", false, "<a></A>"),
    ("3 unclosed", false, "<a><b></a>"),
    ("3 overlapping", false, "<a><b></a></b>"),
    ("3 extra end tag", false, "<a></a></a>"),
    ("3 end tag whitespace", true, "<a></a \n>"),
    ("3 end tag attribute", false, "<a></a b='c'>"),
    ("3 start tag space before >", true, "<a b='c' \n/>"),
    ("3 space after <", false, "< a/>"),
    ("3 space in />", false, "<a / >"),
    ("3 attr without space", false, "<a b='1'c='2'/>"),
    ("3 duplicate attribute", false, "<a b='1' b='2'/>"),
    ("3 < in attribute", false, "<a b='<'/>"),
    ("3 & in attribute", false, "<a b='&'/>"),
    ("3 > in attribute", true, "<a b='>'/>"),
    ("3 deep nesting", true, "<a><a><a><a><a/></a></a></a></a>"),
    // §3.3 attribute-list declarations
    (
        "3.3 attlist",
        true,
        "<!DOCTYPE a [<!ATTLIST a b CDATA #IMPLIED c ID #REQUIRED d (x|y) 'x' e NOTATION (n) #IMPLIED f CDATA #FIXED 'f'>\
         <!NOTATION n SYSTEM 'n'>]><a c='i'/>",
    ),
    (
        "3.3 attlist bad type",
        false,
        "<!DOCTYPE a [<!ATTLIST a b STRING #IMPLIED>]><a/>",
    ),
    (
        "3.3 attlist no default",
        false,
        "<!DOCTYPE a [<!ATTLIST a b CDATA>]><a/>",
    ),
    (
        "3.3 attlist #FIXED no value",
        false,
        "<!DOCTYPE a [<!ATTLIST a b CDATA #FIXED>]><a/>",
    ),
    (
        "3.3 attlist enumeration",
        false,
        "<!DOCTYPE a [<!ATTLIST a b (x,y) 'x'>]><a/>",
    ),
    (
        "3.3 attlist empty enumeration",
        false,
        "<!DOCTYPE a [<!ATTLIST a b () 'x'>]><a/>",
    ),
    (
        "3.3 attlist nmtoken enumeration",
        true,
        "<!DOCTYPE a [<!ATTLIST a b (1|2) '1'>]><a/>",
    ),
    (
        "3.3 attlist default with <",
        false,
        "<!DOCTYPE a [<!ATTLIST a b CDATA '<'>]><a/>",
    ),
    (
        "3.3 default refers to later entity",
        false,
        "<!DOCTYPE a [<!ATTLIST a b CDATA '&e;'><!ENTITY e 'x'>]><a/>",
    ),
    (
        "3.3 default refers to earlier entity",
        true,
        "<!DOCTYPE a [<!ENTITY e 'x'><!ATTLIST a b CDATA '&e;'>]><a/>",
    ),
    (
        "3.3 attlist no space",
        false,
        "<!DOCTYPE a [<!ATTLIST a b CDATA #IMPLIEDc CDATA #IMPLIED>]><a/>",
    ),
    // §3.2 element type declarations
    (
        "3.2 element declarations",
        true,
        "<!DOCTYPE a [<!ELEMENT a (b, (c | d)*, e?)+><!ELEMENT b EMPTY><!ELEMENT c ANY>\
         <!ELEMENT d (#PCDATA)><!ELEMENT e (#PCDATA | b | c)*><!ELEMENT f (#PCDATA)*>]><a/>",
    ),
    (
        "3.2 mixed separators",
        false,
        "<!DOCTYPE a [<!ELEMENT a (b, c | d)>]><a/>",
    ),
    (
        "3.2 mixed needs star",
        false,
        "<!DOCTYPE a [<!ELEMENT a (#PCDATA | b)>]><a/>",
    ),
    (
        "3.2 PCDATA not first",
        false,
        "<!DOCTYPE a [<!ELEMENT a (b | #PCDATA)*>]><a/>",
    ),
    (
        "3.2 empty group",
        false,
        "<!DOCTYPE a [<!ELEMENT a ()>]><a/>",
    ),
    (
        "3.2 lowercase empty",
        false,
        "<!DOCTYPE a [<!ELEMENT a empty>]><a/>",
    ),
    (
        "3.2 no content spec",
        false,
        "<!DOCTYPE a [<!ELEMENT a>]><a/>",
    ),
    (
        "3.2 occurrence on mixed",
        false,
        "<!DOCTYPE a [<!ELEMENT a (#PCDATA)+>]><a/>",
    ),
    (
        "3.2 space before occurrence",
        false,
        "<!DOCTYPE a [<!ELEMENT a (b) *>]><a/>",
    ),
    // §4.1 references
    ("4.1 char refs", true, "<a>&#65;&#x42;&#x10FFFF;&#9;</a>"),
    ("4.1 uppercase X", false, "<a>&#X41;</a>"),
    ("4.1 empty char ref", false, "<a>&#;</a>"),
    ("4.1 hex in decimal", false, "<a>&#4a;</a>"),
    ("4.1 NUL char ref", false, "<a>&#0;</a>"),
    ("4.1 surrogate char ref", false, "<a>&#xD800;</a>"),
    ("4.1 U+FFFE char ref", false, "<a>&#xFFFE;</a>"),
    ("4.1 out of range", false, "<a>&#x110000;</a>"),
    ("4.1 control char ref", false, "<a>&#x1;</a>"),
    ("4.1 missing ;", false, "<a>&#65</a>"),
    ("4.1 entity ref missing ;", false, "<a>&amp</a>"),
    (
        "4.1 predefined",
        true,
        "<a b='&lt;&gt;&amp;&apos;&quot;'>&lt;&gt;&amp;&apos;&quot;</a>",
    ),
    ("4.1 ref outside root", false, "&amp;<a/>"),
    ("4.1 PE ref in content", true, "<a>%e;</a>"),
    // §4.2 entity declarations
    (
        "4.2 entities",
        true,
        "<!DOCTYPE a [<!ENTITY e 'x'><!ENTITY f SYSTEM 'f.xml'><!ENTITY g PUBLIC '-//G//EN' 'g.xml'>\
         <!ENTITY % p 'y'><!ENTITY u SYSTEM 'u.gif' NDATA gif><!NOTATION gif SYSTEM 'gif'>]><a>&e;</a>",
    ),
    (
        "4.2 entity no value",
        false,
        "<!DOCTYPE a [<!ENTITY e>]><a/>",
    ),
    (
        "4.2 entity unquoted",
        false,
        "<!DOCTYPE a [<!ENTITY e x>]><a/>",
    ),
    (
        "4.2 entity PE ref in value",
        false,
        "<!DOCTYPE a [<!ENTITY % p 'x'><!ENTITY e '%p;'>]><a/>",
    ),
    (
        "4.2 entity percent in value",
        false,
        "<!DOCTYPE a [<!ENTITY e '100%'>]><a/>",
    ),
    (
        "4.2 entity bad ref in value",
        false,
        "<!DOCTYPE a [<!ENTITY e '&'>]><a/>",
    ),
    (
        "4.2 entity value char ref",
        true,
        "<!DOCTYPE a [<!ENTITY e '&#37;'>]><a>&e;</a>",
    ),
    (
        "4.2 PE NDATA",
        false,
        "<!DOCTYPE a [<!ENTITY % p SYSTEM 'p' NDATA n>]><a/>",
    ),
    (
        "4.2 NDATA without space",
        false,
        "<!DOCTYPE a [<!ENTITY u SYSTEM 'u'NDATA n>]><a/>",
    ),
    (
        "4.2 entity name colon",
        false,
        "<!DOCTYPE a [<!ENTITY a:b 'x'>]><a/>",
    ),
    (
        "4.2 redeclaration ignored",
        true,
        "<!DOCTYPE a [<!ENTITY e 'x'><!ENTITY e '<'>]><a b='&e;'/>",
    ),
    (
        "4.2 predefined redeclared",
        true,
        "<!DOCTYPE a [<!ENTITY lt '&#38;#60;'>]><a>&lt;</a>",
    ),
    (
        "4.2 lowercase entity",
        false,
        "<!DOCTYPE a [<!entity e 'x'>]><a/>",
    ),
    // §4.3.2 / WFCs on references
    (
        "4.3.2 entity with markup",
        true,
        "<!DOCTYPE a [<!ENTITY e '<b>x</b>'>]><a>&e;</a>",
    ),
    (
        "4.3.2 unbalanced start",
        false,
        "<!DOCTYPE a [<!ENTITY e '<b>'>]><a>&e;</b></a>",
    ),
    (
        "4.3.2 unbalanced end",
        false,
        "<!DOCTYPE a [<!ENTITY e '</b>'>]><a><b>&e;</a>",
    ),
    (
        "4.3.2 split tag",
        false,
        "<!DOCTYPE a [<!ENTITY e '<b'>]><a>&e;/></a>",
    ),
    (
        "4.3.2 unused malformed entity",
        true,
        "<!DOCTYPE a [<!ENTITY e '<b>'>]><a/>",
    ),
    (
        "4.3.2 entity with ]]>",
        false,
        "<!DOCTYPE a [<!ENTITY e ']]&#62;'>]><a>&e;</a>",
    ),
    (
        "4.3.2 entity with bare &",
        false,
        "<!DOCTYPE a [<!ENTITY e '&#38;'>]><a>&e;</a>",
    ),
    (
        "4.3.2 entity with escaped &",
        true,
        "<!DOCTYPE a [<!ENTITY e '&#38;#38;'>]><a>&e;</a>",
    ),
    (
        "WFC No Recursion",
        false,
        "<!DOCTYPE a [<!ENTITY e '&f;'><!ENTITY f '&e;'>]><a>&e;</a>",
    ),
    (
        "WFC No Recursion self",
        false,
        "<!DOCTYPE a [<!ENTITY e 'x&e;'>]><a>&e;</a>",
    ),
    (
        "WFC No Recursion unused",
        true,
        "<!DOCTYPE a [<!ENTITY e '&e;'>]><a/>",
    ),
    (
        "WFC Parsed Entity",
        false,
        "<!DOCTYPE a [<!NOTATION n SYSTEM 'n'><!ENTITY u SYSTEM 'u' NDATA n>]><a>&u;</a>",
    ),
    (
        "WFC No < in Attribute Values",
        false,
        "<!DOCTYPE a [<!ENTITY e '&#60;'>]><a b='&e;'/>",
    ),
    (
        "WFC No < via char ref",
        true,
        "<!DOCTYPE a [<!ENTITY e '&#38;#60;'>]><a b='&e;'/>",
    ),
    (
        "WFC No < nested",
        false,
        "<!DOCTYPE a [<!ENTITY e '&#60;'><!ENTITY f '&e;'>]><a b='&f;'/>",
    ),
    (
        "WFC No External Entity References",
        false,
        "<!DOCTYPE a [<!ENTITY e SYSTEM 'e'>]><a b='&e;'/>",
    ),
    (
        "WFC external in content is fine",
        true,
        "<!DOCTYPE a [<!ENTITY e SYSTEM 'e'>]><a>&e;</a>",
    ),
    // WFC In DTD: outside the DTD, `%name;` is only character data.
    (
        "WFC In DTD",
        true,
        "<!DOCTYPE a [<!ENTITY % p 'x'>]><a b='%p;'>%p;</a>",
    ),
    (
        "WFC PE between declarations",
        true,
        "<!DOCTYPE a [<!ENTITY % p '<!ENTITY e \"x\">'>%p;]><a>&e;</a>",
    ),
    (
        "WFC PE incomplete declaration",
        false,
        "<!DOCTYPE a [<!ENTITY % p '<!ENTITY e'>%p; \"x\">]><a/>",
    ),
    (
        "WFC PE inside declaration",
        false,
        "<!DOCTYPE a [<!ENTITY % p 'CDATA'><!ATTLIST a b %p; #IMPLIED>]><a/>",
    ),
    (
        "WFC PE recursion",
        false,
        "<!DOCTYPE a [<!ENTITY % p '&#37;p;'>%p;]><a/>",
    ),
    (
        "PE conditional sections",
        true,
        "<!DOCTYPE a [<!ENTITY % c '<![IGNORE[ <![ junk ]]> ]]><![INCLUDE[ <!ENTITY e \"y\"> ]]>'>%c;]><a>&e;</a>",
    ),
    (
        "PE unclosed conditional",
        false,
        "<!DOCTYPE a [<!ENTITY % c '<![INCLUDE[ <!ENTITY e \"y\">'>%c;]><a/>",
    ),
    // §4.3.3 encodings (byte-level cases are in `encodings` below)
    // §5.1 declarations after an unread PE are not processed
    (
        "5.1 skipped declarations",
        true,
        "<!DOCTYPE a [<!ENTITY % p SYSTEM 'p'>%p;<!ENTITY e '<'>]><a b='&e;'/>",
    ),
    // Namespaces in XML 1.0
    (
        "NS 3 declared prefix",
        true,
        "<p:a xmlns:p='urn:p' p:b='1'/>",
    ),
    ("NS 3 undeclared element prefix", false, "<p:a/>"),
    ("NS 3 undeclared attribute prefix", false, "<a p:b='1'/>"),
    ("NS 3 empty prefix value", false, "<a xmlns:p=''/>"),
    (
        "NS 3 default undeclared",
        true,
        "<a xmlns='urn:a'><b xmlns=''/></a>",
    ),
    ("NS 3 xml prefix predeclared", true, "<a xml:lang='en'/>"),
    ("NS 3 xml prefix rebound", false, "<a xmlns:xml='urn:x'/>"),
    (
        "NS 3 xml prefix bound correctly",
        true,
        "<a xmlns:xml='http://www.w3.org/XML/1998/namespace'/>",
    ),
    (
        "NS 3 XML namespace to other prefix",
        false,
        "<a xmlns:x='http://www.w3.org/XML/1998/namespace'/>",
    ),
    (
        "NS 3 XML namespace as default",
        false,
        "<a xmlns='http://www.w3.org/XML/1998/namespace'/>",
    ),
    (
        "NS 3 xmlns prefix declared",
        false,
        "<a xmlns:xmlns='urn:x'/>",
    ),
    (
        "NS 3 xmlns namespace bound",
        false,
        "<a xmlns:x='http://www.w3.org/2000/xmlns/'/>",
    ),
    (
        "NS 3 xmlns namespace default",
        false,
        "<a xmlns='http://www.w3.org/2000/xmlns/'/>",
    ),
    ("NS 3 element prefix xmlns", false, "<xmlns:a/>"),
    ("NS 3 scope ends", false, "<r><a xmlns:p='u'/><p:b/></r>"),
    (
        "NS 3 scope nested",
        true,
        "<r xmlns:p='u'><a xmlns:p='v'><p:b/></a><p:c/></r>",
    ),
    ("NS 4 two colons", false, "<a:b:c xmlns:a='u'/>"),
    ("NS 4 leading colon", false, "<:a/>"),
    ("NS 4 trailing colon", false, "<a: xmlns:a='u'/>"),
    (
        "NS 4 attribute two colons",
        false,
        "<a xmlns:b='u' b:c:d='1'/>",
    ),
    ("NS 4 empty local in xmlns", false, "<a xmlns:='u'/>"),
    (
        "NS 6.3 attributes unique",
        false,
        "<a xmlns:p='u' xmlns:q='u' p:x='1' q:x='2'/>",
    ),
    (
        "NS 6.3 unprefixed and prefixed",
        true,
        "<a xmlns:p='u' xmlns='u' x='1' p:x='2'/>",
    ),
    ("NS 7 PI target colon", false, "<a><?p:q x?></a>"),
    (
        "NS 7 notation colon",
        false,
        "<!DOCTYPE a [<!NOTATION p:q SYSTEM 'n'>]><a/>",
    ),
    (
        "NS 7 element decl QName",
        false,
        "<!DOCTYPE a [<!ELEMENT a:b:c EMPTY>]><a/>",
    ),
    (
        "NS defaulted xmlns",
        true,
        "<!DOCTYPE p:a [<!ATTLIST p:a xmlns:p CDATA 'urn:p'>]><p:a/>",
    ),
];

#[test]
fn spec_cases() {
    let mut failures = Vec::new();
    for (name, wf, doc) in CASES {
        let r = parse_xml_document(doc.as_bytes(), &XmlParseOptions::default());
        if r.error.is_none() != *wf {
            failures.push(format!(
                "{name}: expected {}, got {:?} for {doc:?}",
                if *wf { "well-formed" } else { "an error" },
                r.error.map(|e| e.to_string())
            ));
        }
    }
    let passed = CASES.len() - failures.len();
    println!("well-formedness cases: {passed} / {}", CASES.len());
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn encodings() {
    let opts = XmlParseOptions::default();
    let ok = |bytes: &[u8]| parse_xml_document(bytes, &opts).error.is_none();
    // §4.3.3: UTF-8 with and without BOM, UTF-16 with BOM (both orders)
    // and without (Appendix F), declared 8-bit encodings.
    assert!(ok(b"<a>\xC3\xA9</a>"));
    assert!(ok(b"\xEF\xBB\xBF<a/>"));
    let utf16 = |be: bool, bom: bool| -> Vec<u8> {
        let mut s = String::new();
        if bom {
            s.push('\u{FEFF}');
        }
        s.push_str("<?xml version='1.0' encoding='UTF-16'?><a>\u{E9}</a>");
        s.encode_utf16()
            .flat_map(|u| if be { u.to_be_bytes() } else { u.to_le_bytes() })
            .collect()
    };
    for be in [true, false] {
        for bom in [true, false] {
            assert!(ok(&utf16(be, bom)), "be={be} bom={bom}");
        }
    }
    assert!(ok(
        b"<?xml version='1.0' encoding='ISO-8859-1'?><a>\xE9</a>"
    ));
    assert!(ok(
        b"<?xml version='1.0' encoding='Shift_JIS'?><a>\x82\xA0</a>"
    ));
    // Malformed UTF-8, unknown and unsupported encodings are fatal.
    assert!(!ok(b"<a>\xC3</a>"));
    assert!(!ok(b"<a>\xFF</a>"));
    assert!(!ok(b"<?xml version='1.0' encoding='x-unknown'?><a/>"));
    assert!(!ok(b"\0\0\0<\0\0\0a\0\0\0/\0\0\0>"));
    // A BOM-less document with a UTF-8 BOM in the middle is just U+FEFF.
    assert!(ok("<a>\u{FEFF}</a>".as_bytes()));
}
