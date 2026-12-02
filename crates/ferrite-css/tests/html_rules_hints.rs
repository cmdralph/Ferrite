//! Presentational hints (HTML §15) on parsed documents: every mapping of
//! `ferrite_css::html_rules::hint_declarations`, element by element, and
//! their integration with the property parser (`presentational_hints`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use ferrite_css::html_rules::{hint_declarations, presentational_hints};
use ferrite_css::properties::{ParserContext, parse_declaration};
use ferrite_css::{RawDeclaration, parse_component_values};
use ferrite_dom::{Attribute, Document, ElementState, Namespace, NodeId, QualName, atoms};
use ferrite_gfx::compat::CompatLog;
use ferrite_html::{ParseOptions, parse_document};

fn parse(html: &str) -> Document {
    parse_document(html, &ParseOptions { scripting: false })
}

fn all(doc: &Document, tag: &str) -> Vec<NodeId> {
    doc.descendants(doc.root())
        .filter(|&n| {
            doc.element(n)
                .is_some_and(|e| e.name.ns == Namespace::Html && e.name.local.as_str() == tag)
        })
        .collect()
}

fn nth(doc: &Document, tag: &str, n: usize) -> NodeId {
    *all(doc, tag)
        .get(n)
        .unwrap_or_else(|| panic!("no <{tag}> #{n}"))
}

fn hints(doc: &Document, id: NodeId) -> Vec<(String, String)> {
    hint_declarations(doc, id)
        .into_iter()
        .map(|(p, v)| (p.to_owned(), v))
        .collect()
}

fn expect(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(p, v)| ((*p).to_owned(), (*v).to_owned()))
        .collect()
}

/// Hints of the `n`th `<tag>` of `html` (standards mode unless the markup
/// has no doctype).
fn of(html: &str, tag: &str, n: usize) -> Vec<(String, String)> {
    let doc = parse(html);
    hints(&doc, nth(&doc, tag, n))
}

fn std_mode(body: &str) -> String {
    format!("<!DOCTYPE html><html><body>{body}</body></html>")
}

// --- §15.3.2 the page --------------------------------------------------------------

#[test]
fn body_margins_colors_and_background() {
    let html = "<!DOCTYPE html><body bgcolor=chucknorris text=blue background=' bg.png '
        marginheight=10 topmargin=99 marginwidth=x leftmargin=5>";
    assert_eq!(
        of(html, "body", 0),
        expect(&[
            ("margin-top", "10px"),
            ("margin-bottom", "10px"),
            // marginwidth is the first attribute found; it does not parse,
            // so the 8px default applies and leftmargin is not consulted.
            ("background-image", "url(\"bg.png\")"),
            ("background-color", "#c00000"),
            ("color", "#0000ff"),
        ])
    );
}

#[test]
fn body_topmargin_and_leftmargin_fallbacks() {
    let html = "<!DOCTYPE html><body topmargin=3 leftmargin='4px' rightmargin=7 bottommargin=9>";
    assert_eq!(
        of(html, "body", 0),
        expect(&[
            ("margin-top", "3px"),
            ("margin-bottom", "3px"),
            ("margin-left", "4px"),
            ("margin-right", "4px"),
        ])
    );
    // Empty background and transparent bgcolor give nothing.
    assert!(
        of(
            "<body background='  ' bgcolor=transparent text=''>",
            "body",
            0
        )
        .is_empty()
    );
}

#[test]
fn body_background_is_escaped_as_a_css_string() {
    let html = r#"<body background='a") ; color: red; x("b\c'>"#;
    assert_eq!(
        of(html, "body", 0),
        expect(&[("background-image", r#"url("a\") ; color: red; x(\"b\\c")"#)])
    );
}

#[test]
fn link_colors_come_from_the_body() {
    let html = std_mode("<a href=x>a</a><a name=n>anchor</a><map><area href=y></map>")
        .replace("<body>", "<body link=red alink=lime vlink=blue>");
    let mut doc = parse(&html);
    let a = nth(&doc, "a", 0);
    assert_eq!(hints(&doc, a), expect(&[("color", "#ff0000")]));
    assert!(
        hints(&doc, nth(&doc, "a", 1)).is_empty(),
        "no href, no :link"
    );
    assert_eq!(
        hints(&doc, nth(&doc, "area", 0)),
        expect(&[("color", "#ff0000")])
    );
    doc.element_mut(a)
        .unwrap()
        .state
        .insert(ElementState::ACTIVE);
    assert_eq!(hints(&doc, a), expect(&[("color", "#00ff00")]));

    // No body attributes: no hint.
    assert!(of(&std_mode("<a href=x>a</a>"), "a", 0).is_empty());
    // An active link without alink keeps the link color.
    let mut doc = parse(&std_mode("<a href=x>a</a>").replace("<body>", "<body link=navy>"));
    let a = nth(&doc, "a", 0);
    doc.element_mut(a)
        .unwrap()
        .state
        .insert(ElementState::ACTIVE);
    assert_eq!(hints(&doc, a), expect(&[("color", "#000080")]));
}

// --- §15.3.3 / §15.3.4 ----------------------------------------------------------------

#[test]
fn div_center_and_paragraph_alignment() {
    let html = std_mode(
        "<div align=center></div><div align=middle></div><div align=LEFT></div>\
         <div align=right></div><div align=justify></div><div align=bogus></div>\
         <center></center><p align=center></p><h3 align=Right></h3><p align=middle></p>\
         <h1 align=justify></h1><h6 align=left></h6>",
    );
    let doc = parse(&html);
    let div = |n| hints(&doc, nth(&doc, "div", n));
    assert_eq!(div(0), expect(&[("text-align", "-webkit-center")]));
    assert_eq!(div(1), expect(&[("text-align", "-webkit-center")]));
    assert_eq!(div(2), expect(&[("text-align", "-webkit-left")]));
    assert_eq!(div(3), expect(&[("text-align", "-webkit-right")]));
    assert_eq!(div(4), expect(&[("text-align", "justify")]));
    assert!(div(5).is_empty());
    assert_eq!(
        hints(&doc, nth(&doc, "center", 0)),
        expect(&[("text-align", "-webkit-center")])
    );
    assert_eq!(
        hints(&doc, nth(&doc, "p", 0)),
        expect(&[("text-align", "center")])
    );
    assert_eq!(
        hints(&doc, nth(&doc, "h3", 0)),
        expect(&[("text-align", "right")])
    );
    assert!(hints(&doc, nth(&doc, "p", 1)).is_empty(), "p has no middle");
    assert_eq!(
        hints(&doc, nth(&doc, "h1", 0)),
        expect(&[("text-align", "justify")])
    );
    assert_eq!(
        hints(&doc, nth(&doc, "h6", 0)),
        expect(&[("text-align", "left")])
    );
}

#[test]
fn pre_wrap_and_br_clear() {
    assert_eq!(
        of(&std_mode("<pre wrap>x</pre>"), "pre", 0),
        expect(&[("white-space", "pre-wrap")])
    );
    assert!(of(&std_mode("<pre>x</pre>"), "pre", 0).is_empty());
    let doc = parse(&std_mode(
        "<br clear=left><br clear=RIGHT><br clear=all><br clear=both><br clear=none>",
    ));
    let br = |n| hints(&doc, nth(&doc, "br", n));
    assert_eq!(br(0), expect(&[("clear", "left")]));
    assert_eq!(br(1), expect(&[("clear", "right")]));
    assert_eq!(br(2), expect(&[("clear", "both")]));
    assert_eq!(br(3), expect(&[("clear", "both")]));
    assert!(br(4).is_empty());
}

#[test]
fn font_color_face_and_size() {
    let doc = parse(&std_mode(
        "<font color=red face='Times New Roman, serif' size=+2>a</font>\
         <font size=-5 color=transparent face='  '>b</font><font size=x>c</font>\
         <font size=' 7'>d</font><font size=0>e</font><font size='-1'>f</font>",
    ));
    let font = |n| hints(&doc, nth(&doc, "font", n));
    assert_eq!(
        font(0),
        expect(&[
            ("color", "#ff0000"),
            ("font-family", "Times New Roman, serif"),
            ("font-size", "x-large"),
        ])
    );
    assert_eq!(font(1), expect(&[("font-size", "x-small")]));
    assert!(font(2).is_empty());
    assert_eq!(font(3), expect(&[("font-size", "xxx-large")]));
    assert_eq!(font(4), expect(&[("font-size", "x-small")]));
    assert_eq!(font(5), expect(&[("font-size", "small")]));
}

// --- §15.3.7 lists ------------------------------------------------------------------------

#[test]
fn list_types_are_case_sensitive_for_ordered_values() {
    let doc = parse(&std_mode(
        "<ol type=a></ol><ol type=A></ol><ol type=i></ol><ol type=I></ol><ol type=1></ol>\
         <ol type=disc></ol><ul type=CIRCLE></ul><ul type=a></ul><ul type=none></ul>\
         <ul type=Square></ul><ul type=disc></ul>\
         <ol><li type=I><li type=Square><li type=x></ol>",
    ));
    let ol = |n| hints(&doc, nth(&doc, "ol", n));
    let ul = |n| hints(&doc, nth(&doc, "ul", n));
    let li = |n| hints(&doc, nth(&doc, "li", n));
    assert_eq!(ol(0), expect(&[("list-style-type", "lower-alpha")]));
    assert_eq!(ol(1), expect(&[("list-style-type", "upper-alpha")]));
    assert_eq!(ol(2), expect(&[("list-style-type", "lower-roman")]));
    assert_eq!(ol(3), expect(&[("list-style-type", "upper-roman")]));
    assert_eq!(ol(4), expect(&[("list-style-type", "decimal")]));
    assert!(ol(5).is_empty(), "ol does not take ul types");
    assert_eq!(ul(0), expect(&[("list-style-type", "circle")]));
    assert!(ul(1).is_empty(), "ul does not take ol types");
    assert_eq!(ul(2), expect(&[("list-style-type", "none")]));
    assert_eq!(ul(3), expect(&[("list-style-type", "square")]));
    assert_eq!(ul(4), expect(&[("list-style-type", "disc")]));
    assert_eq!(li(0), expect(&[("list-style-type", "upper-roman")]));
    assert_eq!(li(1), expect(&[("list-style-type", "square")]));
    assert!(li(2).is_empty());
}

#[test]
fn ol_start_reversed_and_li_value() {
    let doc = parse(&std_mode(
        "<ol start=5></ol><ol reversed start=3></ol><ol reversed></ol><ol start=x></ol>\
         <ol start=-2></ol><ol start=99999999999999></ol><ol reversed start=99999999999999></ol>\
         <ol><li value=7><li value=-3><li value=z></ol>",
    ));
    let ol = |n| hints(&doc, nth(&doc, "ol", n));
    assert_eq!(ol(0), expect(&[("counter-reset", "list-item 4")]));
    assert_eq!(ol(1), expect(&[("counter-reset", "reversed(list-item) 4")]));
    assert_eq!(ol(2), expect(&[("counter-reset", "reversed(list-item)")]));
    assert!(ol(3).is_empty());
    assert_eq!(ol(4), expect(&[("counter-reset", "list-item -3")]));
    assert_eq!(ol(5), expect(&[("counter-reset", "list-item 2147483646")]));
    assert_eq!(
        ol(6),
        expect(&[("counter-reset", "reversed(list-item) 2147483647")])
    );
    let li = |n| hints(&doc, nth(&doc, "li", n));
    assert_eq!(li(0), expect(&[("counter-set", "list-item 7")]));
    assert_eq!(li(1), expect(&[("counter-set", "list-item -3")]));
    assert!(li(2).is_empty());
}

// --- §15.3.8 tables -------------------------------------------------------------------------

#[test]
fn table_attributes() {
    let html = std_mode(
        "<table align=center border cellspacing=0 cellpadding=5 width=100% height=0
            bgcolor=#eee frame=hsides rules=all bordercolor=red background=t.png></table>",
    );
    assert_eq!(
        of(&html, "table", 0),
        expect(&[
            ("margin-inline-start", "auto"),
            ("margin-inline-end", "auto"),
            ("border-style", "hidden"),
            ("border-collapse", "collapse"),
            ("border-width", "1px"),
            ("border-style", "outset"),
            ("border-style", "outset hidden outset hidden"),
            ("border-spacing", "0px"),
            ("width", "100%"),
            ("height", "0px"),
            ("background-image", "url(\"t.png\")"),
            ("background-color", "#eeeeee"),
            ("border-color", "#ff0000"),
        ])
    );
    let doc = parse(&std_mode(
        "<table border=0 width=0 align=left></table><table border=2 align=RIGHT frame=void>\
         </table><table border=x rules=bogus frame=bogus align=middle></table>",
    ));
    let t = |n| hints(&doc, nth(&doc, "table", n));
    assert_eq!(
        t(0),
        expect(&[("float", "left"), ("border-width", "0px")]),
        "border=0: no outset; width=0 ignored"
    );
    assert_eq!(
        t(1),
        expect(&[
            ("float", "right"),
            ("border-width", "2px"),
            ("border-style", "outset"),
            ("border-style", "hidden"),
        ])
    );
    assert_eq!(
        t(2),
        expect(&[("border-width", "1px"), ("border-style", "outset")])
    );
}

#[test]
fn table_frame_values() {
    for (frame, style) in [
        ("above", "outset hidden hidden hidden"),
        ("below", "hidden hidden outset hidden"),
        ("lhs", "hidden hidden hidden outset"),
        ("rhs", "hidden outset hidden hidden"),
        ("vsides", "hidden outset"),
        ("box", "outset"),
        ("BORDER", "outset"),
    ] {
        assert_eq!(
            of(
                &std_mode(&format!("<table frame={frame}></table>")),
                "table",
                0
            ),
            expect(&[("border-style", style)]),
            "frame={frame}"
        );
    }
}

#[test]
fn cells_rows_and_row_groups() {
    let html = std_mode(
        "<table border=1 cellpadding=3 rules=cols>\
           <tr align=center><th>h</th>\
           <td align=right valign=top nowrap width=50 height=0 bgcolor=yellow>d</td>\
           <td align=absmiddle valign=Baseline width=0 height=10% background=c.png>e</td></tr>\
         </table>",
    );
    let doc = parse(&html);
    let cell_borders = [
        ("border-width", "1px"),
        ("border-style", "inset"),
        ("border-width", "1px"),
        ("border-block-style", "none"),
        ("border-inline-style", "solid"),
        ("padding", "3px"),
    ];
    // The th's alignment comes from the UA sheet's
    // `-internal-center-or-inherit`, not from a hint.
    assert_eq!(hints(&doc, nth(&doc, "th", 0)), expect(&cell_borders));
    let mut td = vec![
        ("text-align", "-webkit-right"),
        ("vertical-align", "top"),
        ("background-color", "#ffff00"),
        ("width", "50px"),
        ("white-space", "nowrap"),
    ];
    td.extend(cell_borders);
    assert_eq!(hints(&doc, nth(&doc, "td", 0)), expect(&td));
    let mut td = vec![
        ("text-align", "center"),
        ("vertical-align", "baseline"),
        ("background-image", "url(\"c.png\")"),
        ("height", "10%"),
    ];
    td.extend(cell_borders);
    assert_eq!(hints(&doc, nth(&doc, "td", 1)), expect(&td));
    assert_eq!(
        hints(&doc, nth(&doc, "tr", 0)),
        expect(&[("text-align", "-webkit-center")])
    );
    assert!(hints(&doc, nth(&doc, "tbody", 0)).is_empty());
}

/// Row-group hints; the th inherits the alignment through the UA sheet's
/// `-internal-center-or-inherit` (see `tests/stylist.rs`), so it gets no
/// hint of its own unless it has an `align` attribute.
#[test]
fn th_in_an_aligned_row_group() {
    let doc = parse(&std_mode(
        "<table><thead align=left valign=bottom height=20><tr><th>a</th></tr></thead>\
         <tbody><tr><th align=right>b</th><th>c</th></tr></tbody></table>",
    ));
    assert_eq!(
        hints(&doc, nth(&doc, "thead", 0)),
        expect(&[
            ("text-align", "-webkit-left"),
            ("vertical-align", "bottom"),
            ("height", "20px"),
        ])
    );
    assert!(hints(&doc, nth(&doc, "th", 0)).is_empty());
    assert_eq!(
        hints(&doc, nth(&doc, "th", 1)),
        expect(&[("text-align", "-webkit-right")])
    );
    assert!(hints(&doc, nth(&doc, "th", 2)).is_empty());
}

#[test]
fn cell_rules_and_group_rules() {
    let doc = parse(&std_mode(
        "<table rules=groups><colgroup><col width=30%></colgroup><thead><tr><td>a</td></tr>\
         </thead><tbody><tr><td>b</td></tr></tbody></table>\
         <table rules=rows><tr><td>c</td></tr></table>\
         <table rules=all><tr><td>d</td></tr></table>\
         <table rules=none border=0><tr><td>e</td></tr></table>",
    ));
    let groups_cell = [("border-width", "1px"), ("border-style", "none")];
    assert_eq!(
        hints(&doc, nth(&doc, "colgroup", 0)),
        expect(&[
            ("border-inline-width", "1px"),
            ("border-inline-style", "solid"),
        ])
    );
    assert_eq!(
        hints(&doc, nth(&doc, "col", 0)),
        expect(&[("width", "30%")])
    );
    let group = [
        ("border-block-width", "1px"),
        ("border-block-style", "solid"),
    ];
    assert_eq!(hints(&doc, nth(&doc, "thead", 0)), expect(&group));
    assert_eq!(hints(&doc, nth(&doc, "tbody", 0)), expect(&group));
    assert_eq!(hints(&doc, nth(&doc, "td", 0)), expect(&groups_cell));
    assert_eq!(hints(&doc, nth(&doc, "td", 1)), expect(&groups_cell));
    // rules=rows: rows get block borders (tr inside the implied tbody).
    assert_eq!(hints(&doc, nth(&doc, "tr", 2)), expect(&group));
    assert!(hints(&doc, nth(&doc, "tbody", 1)).is_empty());
    assert_eq!(hints(&doc, nth(&doc, "td", 2)), expect(&groups_cell));
    assert_eq!(
        hints(&doc, nth(&doc, "td", 3)),
        expect(&[("border-width", "1px"), ("border-style", "solid")])
    );
    // border=0 adds no cell border rule.
    assert_eq!(hints(&doc, nth(&doc, "td", 4)), expect(&groups_cell));
}

#[test]
fn cell_hints_need_the_table_structure() {
    // A td that is not in a table row (built through the DOM: the parser
    // never produces one) only gets its own attributes.
    let mut doc = Document::new();
    let table = doc.create_html_element("table", &[("border", "1"), ("cellpadding", "4")]);
    let div = doc.create_html_element("div", &[]);
    let td = doc.create_html_element("td", &[("bgcolor", "red")]);
    let root = doc.root();
    doc.append_child(root, table).unwrap();
    doc.append_child(table, div).unwrap();
    doc.append_child(div, td).unwrap();
    assert_eq!(hints(&doc, td), expect(&[("background-color", "#ff0000")]));
}

#[test]
fn caption_align() {
    let doc = parse(&std_mode(
        "<table><caption align=BOTTOM>a</caption></table>\
         <table><caption align=top>b</caption></table>",
    ));
    assert_eq!(
        hints(&doc, nth(&doc, "caption", 0)),
        expect(&[("caption-side", "bottom")])
    );
    assert!(hints(&doc, nth(&doc, "caption", 1)).is_empty());
}

#[test]
fn nowrap_quirk() {
    let cells = "<table><tr><td nowrap width=100>a</td><td nowrap width=50%>b</td>\
                 <td nowrap width=0>c</td></tr></table>";
    let quirks = parse(cells);
    let standards = parse(&std_mode(cells));
    let ws = |doc: &Document, n| {
        hints(doc, nth(doc, "td", n))
            .into_iter()
            .find(|(p, _)| p == "white-space")
            .map(|(_, v)| v)
    };
    assert_eq!(ws(&quirks, 0).as_deref(), Some("normal"));
    assert_eq!(ws(&quirks, 1).as_deref(), Some("nowrap"));
    assert_eq!(ws(&quirks, 2).as_deref(), Some("nowrap"));
    assert_eq!(ws(&standards, 0).as_deref(), Some("nowrap"));
}

// --- §15.3.9 margin collapsing quirks --------------------------------------------------------

#[test]
fn margin_collapsing_quirks() {
    let html = "<body>\n<!-- c -->\n<p>first</p><p>second</p>\
        <table><tr><td>text<p>after text</p></td><td> <p>only</p> </td>\
        <td><p> </p>x</td><td><ul><li>a</ul></td><td><div>d</div></td></tr></table>";
    let doc = parse(html);
    let p = |n| hints(&doc, nth(&doc, "p", n));
    assert_eq!(p(0), expect(&[("margin-block-start", "0")]));
    assert!(p(1).is_empty());
    assert_eq!(p(2), expect(&[("margin-block-end", "0")]));
    assert_eq!(
        p(3),
        expect(&[("margin-block-start", "0"), ("margin-block-end", "0")])
    );
    assert_eq!(
        p(4),
        expect(&[("margin-block-start", "0"), ("margin-block-end", "0")]),
        "blank and first"
    );
    assert_eq!(
        hints(&doc, nth(&doc, "ul", 0)),
        expect(&[("margin-block-start", "0")])
    );
    assert!(
        hints(&doc, nth(&doc, "div", 0)).is_empty(),
        "no default margins"
    );

    // A blank last element in a cell, after text.
    let doc = parse("<table><tr><td>x<h2></h2></td></tr></table>");
    assert_eq!(
        hints(&doc, nth(&doc, "h2", 0)),
        expect(&[("margin-block-start", "0")])
    );

    // Not in standards or limited-quirks mode.
    let standards = parse(&format!("<!DOCTYPE html>{html}"));
    assert!(hints(&standards, nth(&standards, "p", 0)).is_empty());
    let limited = parse(&format!(
        "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"x\">{html}"
    ));
    assert!(hints(&limited, nth(&limited, "p", 0)).is_empty());
}

// --- §15.3.11 hr ---------------------------------------------------------------------------------

#[test]
fn hr_attributes() {
    let doc = parse(&std_mode(
        "<hr align=left color=red size=4 width=50%><hr size=1><hr size=10><hr noshade size=3>\
         <hr size=0><hr align=right><hr align=CENTER color=bogus><hr size=x noshade>",
    ));
    let hr = |n| hints(&doc, nth(&doc, "hr", n));
    assert_eq!(
        hr(0),
        expect(&[
            ("margin-left", "0"),
            ("margin-right", "auto"),
            ("border-style", "solid"),
            ("color", "#ff0000"),
            ("border-width", "2px"),
            ("width", "50%"),
        ])
    );
    assert_eq!(hr(1), expect(&[("border-bottom-width", "0")]));
    assert_eq!(hr(2), expect(&[("height", "8px")]));
    assert_eq!(
        hr(3),
        expect(&[("border-style", "solid"), ("border-width", "1.5px")])
    );
    assert!(hr(4).is_empty());
    assert_eq!(
        hr(5),
        expect(&[("margin-left", "auto"), ("margin-right", "0")])
    );
    assert_eq!(
        hr(6),
        expect(&[
            ("margin-left", "auto"),
            ("margin-right", "auto"),
            ("border-style", "solid"),
            ("color", "#b00000"),
        ])
    );
    assert_eq!(hr(7), expect(&[("border-style", "solid")]));
}

// --- §15.4 embedded content ------------------------------------------------------------------

#[test]
fn img_attributes() {
    let doc = parse(&std_mode(
        "<img align=left hspace=5 vspace=10% border=2 width=100 height=50%>\
         <img width=200 height=100><img align=texttop border=0><img align=absmiddle>\
         <img align=abscenter width=0 height=0><img align=TOP><img align=baseline>\
         <img align=Bottom><img width=12.5 height=10.0>",
    ));
    let img = |n| hints(&doc, nth(&doc, "img", n));
    assert_eq!(
        img(0),
        expect(&[
            ("float", "left"),
            ("margin-left", "5px"),
            ("margin-right", "5px"),
            ("margin-top", "10%"),
            ("margin-bottom", "10%"),
            ("border-width", "2px"),
            ("border-style", "solid"),
            ("width", "100px"),
            ("height", "50%"),
        ])
    );
    assert_eq!(
        img(1),
        expect(&[
            ("width", "200px"),
            ("height", "100px"),
            ("aspect-ratio", "auto 200 / 100"),
        ])
    );
    assert_eq!(img(2), expect(&[("vertical-align", "text-top")]));
    assert_eq!(img(3), expect(&[("vertical-align", "middle")]));
    assert_eq!(
        img(4),
        expect(&[
            ("vertical-align", "middle"),
            ("width", "0px"),
            ("height", "0px"),
            ("aspect-ratio", "auto 0 / 0"),
        ])
    );
    assert_eq!(img(5), expect(&[("vertical-align", "top")]));
    assert_eq!(img(6), expect(&[("vertical-align", "baseline")]));
    assert_eq!(img(7), expect(&[("vertical-align", "bottom")]));
    assert_eq!(
        img(8),
        expect(&[
            ("width", "12.5px"),
            ("height", "10px"),
            ("aspect-ratio", "auto 12.5 / 10"),
        ])
    );
}

#[test]
fn img_align_middle_is_reported_as_approximated() {
    let log = CompatLog::new();
    let doc = parse(&std_mode("<img align=middle><img align=center>"));
    let (a, b) = log.scope(Some(Arc::from("https://a.test/")), || {
        (
            hints(&doc, nth(&doc, "img", 0)),
            hints(&doc, nth(&doc, "img", 1)),
        )
    });
    assert_eq!(a, expect(&[("vertical-align", "middle")]));
    assert_eq!(b, a);
    let entries = log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].count, 2);
}

#[test]
fn object_embed_iframe_video_canvas() {
    let doc = parse(&std_mode(
        "<object align=right border=3 hspace=1 width=10 height=20></object>\
         <embed align=right vspace=4 width=5%>\
         <iframe align=left frameborder=0 hspace=9 width=300 height=150></iframe>\
         <iframe frameborder=no></iframe><iframe frameborder=1></iframe>\
         <iframe frameborder=''></iframe>\
         <video width=640 height=360></video><video width=50% height=360></video>\
         <canvas width=300 height=150></canvas><canvas width=30% height=10></canvas>\
         <canvas width=300></canvas>",
    ));
    assert_eq!(
        hints(&doc, nth(&doc, "object", 0)),
        expect(&[
            ("float", "right"),
            ("margin-left", "1px"),
            ("margin-right", "1px"),
            ("border-width", "3px"),
            ("border-style", "solid"),
            ("width", "10px"),
            ("height", "20px"),
        ])
    );
    assert_eq!(
        hints(&doc, nth(&doc, "embed", 0)),
        expect(&[
            ("float", "right"),
            ("margin-top", "4px"),
            ("margin-bottom", "4px"),
            ("width", "5%"),
        ])
    );
    let iframe = |n| hints(&doc, nth(&doc, "iframe", n));
    assert_eq!(
        iframe(0),
        expect(&[
            ("float", "left"),
            ("width", "300px"),
            ("height", "150px"),
            ("border-width", "0"),
        ]),
        "no hspace on iframe"
    );
    assert_eq!(iframe(1), expect(&[("border-width", "0")]));
    assert!(iframe(2).is_empty());
    assert_eq!(iframe(3), expect(&[("border-width", "0")]));
    assert_eq!(
        hints(&doc, nth(&doc, "video", 0)),
        expect(&[
            ("width", "640px"),
            ("height", "360px"),
            ("aspect-ratio", "auto 640 / 360"),
        ])
    );
    assert_eq!(
        hints(&doc, nth(&doc, "video", 1)),
        expect(&[("width", "50%"), ("height", "360px")])
    );
    let canvas = |n| hints(&doc, nth(&doc, "canvas", n));
    assert_eq!(canvas(0), expect(&[("aspect-ratio", "auto 300 / 150")]));
    assert_eq!(
        canvas(1),
        expect(&[("aspect-ratio", "auto 30 / 10")]),
        "canvas uses the integer rules: 30% parses as 30"
    );
    assert!(canvas(2).is_empty());
}

#[test]
fn input_elements() {
    let doc = parse(&std_mode(
        "<input type=IMAGE align=bottom border=1 width=10 height=20 hspace=2>\
         <input><input size=5><input type=checkbox size=5><input type=bogus size=0>\
         <input type=search size=99999999999><input type=submit><input type=hidden>",
    ));
    let input = |n| hints(&doc, nth(&doc, "input", n));
    assert_eq!(
        input(0),
        expect(&[
            ("vertical-align", "bottom"),
            ("margin-left", "2px"),
            ("margin-right", "2px"),
            ("border-width", "1px"),
            ("border-style", "solid"),
            ("width", "10px"),
            ("height", "20px"),
            ("aspect-ratio", "auto 10 / 20"),
        ])
    );
    assert_eq!(input(1), expect(&[("width", "20ch")]));
    assert_eq!(input(2), expect(&[("width", "5ch")]));
    assert!(input(3).is_empty());
    assert_eq!(input(4), expect(&[("width", "20ch")]));
    assert_eq!(input(5), expect(&[("width", "100000ch")]));
    assert!(input(6).is_empty());
    assert!(input(7).is_empty());
}

#[test]
fn textarea_and_marquee() {
    let doc = parse(&std_mode(
        "<textarea wrap=OFF cols=40 rows=3></textarea><textarea wrap=hard cols=0></textarea>",
    ));
    assert_eq!(
        hints(&doc, nth(&doc, "textarea", 0)),
        expect(&[
            ("white-space", "pre"),
            ("width", "40ch"),
            ("height", "3.6em"),
        ])
    );
    assert_eq!(
        hints(&doc, nth(&doc, "textarea", 1)),
        expect(&[("width", "20ch"), ("height", "2.4em")])
    );

    let log = CompatLog::new();
    let doc = parse(&std_mode(
        "<marquee bgcolor=red width=100 height=20% hspace=2 vspace=x>hi</marquee>",
    ));
    let m = log.scope(None, || hints(&doc, nth(&doc, "marquee", 0)));
    assert_eq!(
        m,
        expect(&[
            ("background-color", "#ff0000"),
            ("width", "100px"),
            ("height", "20%"),
            ("margin-left", "2px"),
            ("margin-right", "2px"),
        ])
    );
    assert!(log.entries().iter().any(|e| &*e.feature == "marquee"));
}

#[test]
fn frameset_is_reported() {
    let log = CompatLog::new();
    let doc = parse("<frameset cols='50%,50%'><frame src=a><frame src=b></frameset>");
    let h = log.scope(None, || hints(&doc, nth(&doc, "frameset", 0)));
    assert!(h.is_empty());
    assert!(log.entries().iter().any(|e| &*e.feature == "frameset"));
}

// --- robustness -------------------------------------------------------------------------------------

#[test]
fn elements_without_hints() {
    let doc = parse(&std_mode(
        "<span bgcolor=red width=10 align=center>x</span><section align=center></section>\
         <custom-el width=5></custom-el><svg><rect width=10 height=10 bgcolor=red/></svg>\
         <math><mi align=left>x</mi></math>",
    ));
    for tag in ["span", "section", "custom-el", "html", "head"] {
        for id in all(&doc, tag) {
            assert!(hints(&doc, id).is_empty(), "<{tag}>");
        }
    }
    for id in doc.descendants(doc.root()) {
        if doc
            .element(id)
            .is_some_and(|e| e.name.ns != Namespace::Html)
        {
            assert!(hints(&doc, id).is_empty());
        }
    }
}

#[test]
fn hostile_attribute_values() {
    let digits = "9".repeat(1 << 20);
    let html = std_mode(&format!(
        "<table width={digits} cellspacing={digits} border={digits} bgcolor={digits}>\
         <tr><td height={digits}.{digits}% cellpadding=1>x</td></tr></table>\
         <img width={digits} height=1 hspace=-1 vspace=+1><font size=+{digits}>f</font>\
         <hr size={digits} noshade><ol start=-{digits}></ol>"
    ));
    let doc = parse(&html);
    assert_eq!(
        hints(&doc, nth(&doc, "table", 0)),
        expect(&[
            ("border-width", "10000000px"),
            ("border-style", "outset"),
            ("border-spacing", "10000000px"),
            ("width", "10000000px"),
            ("background-color", "#999999"),
        ])
    );
    assert_eq!(
        hints(&doc, nth(&doc, "td", 0)),
        expect(&[
            ("height", "10000000%"),
            ("border-width", "1px"),
            ("border-style", "inset"),
        ])
    );
    assert_eq!(
        hints(&doc, nth(&doc, "img", 0)),
        expect(&[
            ("width", "10000000px"),
            ("height", "1px"),
            ("aspect-ratio", "auto 10000000 / 1"),
        ])
    );
    assert_eq!(
        hints(&doc, nth(&doc, "font", 0)),
        expect(&[("font-size", "xxx-large")])
    );
    assert_eq!(
        hints(&doc, nth(&doc, "hr", 0)),
        expect(&[("border-style", "solid"), ("border-width", "10000000px")])
    );
    assert_eq!(
        hints(&doc, nth(&doc, "ol", 0)),
        expect(&[("counter-reset", "list-item -2147483648")])
    );
}

#[test]
fn deep_and_wide_trees_stay_linear() {
    // 100,000 nested tds (not produced by the parser, which caps depth) and
    // a body with 100,000 whitespace-separated paragraphs in quirks mode.
    let mut doc = Document::new();
    let root = doc.root();
    let mut parent = root;
    for _ in 0..100_000 {
        let td = doc.create_html_element("td", &[("nowrap", "")]);
        doc.append_child(parent, td).unwrap();
        parent = td;
    }
    let start = std::time::Instant::now();
    let mut n = 0usize;
    for id in doc.descendants(root) {
        n += hint_declarations(&doc, id).len();
    }
    assert_eq!(n, 100_000);
    assert!(start.elapsed().as_secs() < 5);

    let mut html = String::from("<body>");
    for _ in 0..100_000 {
        html.push_str("<p>x</p> <!-- c --> ");
    }
    let doc = parse(&html);
    let start = std::time::Instant::now();
    let mut n = 0usize;
    for id in doc.descendants(doc.root()) {
        n += hint_declarations(&doc, id).len();
    }
    assert_eq!(n, 1, "only the first paragraph loses its top margin");
    assert!(start.elapsed().as_secs() < 5);
}

#[test]
fn many_attributes_on_one_element() {
    let mut doc = Document::new();
    let attrs: Vec<Attribute> = (0..100_000)
        .map(|i| Attribute::new(QualName::attr(format!("data-{i}").as_str().into()), "x"))
        .chain([Attribute::new(QualName::attr(atoms::BGCOLOR), "red")])
        .collect();
    let td = doc.create_element(QualName::html(atoms::TD), attrs);
    let root = doc.root();
    doc.append_child(root, td).unwrap();
    assert_eq!(hints(&doc, td), expect(&[("background-color", "#ff0000")]));
}

// --- integration with the property parser ----------------------------------------------------------

/// Approximations the hint mappings report on purpose (HTML §15 features
/// that are rendered differently), with the reason.
const EXPECTED_COMPAT: &[(&str, &str)] = &[
    (
        "align=middle on replaced elements",
        "HTML §15.4.3 centers the box on the parent's baseline; \
         vertical-align: middle is the documented approximation",
    ),
    (
        "marquee",
        "no animation: marquee is a static inline-block (HTML §15.5.13)",
    ),
];

/// Every hint the mappings can produce is accepted by
/// `properties::parse_declaration`, and nothing but the expected
/// approximations is reported to the compat log.
#[test]
fn every_hint_parses() {
    let html = "<body bgcolor=red text=blue link=green alink=red background=b.png marginheight=1
        marginwidth=2><a href=x>a</a><div align=center><center>c</center></div>
        <p align=justify>p</p><h1 align=left>h</h1><pre wrap>pre</pre><br clear=all>
        <font color=red face='Arial, sans-serif' size=+1>f</font>
        <ol type=I start=3 reversed><li value=2 type=a>x</ol><ul type=square><li type=disc></ul>
        <table align=center border=1 cellspacing=2 cellpadding=3 width=50% height=10
            bgcolor=#eee background=t.png bordercolor=red frame=above rules=cols>
          <caption align=bottom>c</caption><colgroup><col width=10></colgroup>
          <thead align=right valign=top height=5 bgcolor=red background=h.png>
            <tr align=absmiddle valign=middle height=10><th nowrap width=10 height=10%>h</th></tr>
          </thead></table>
        <table rules=rows frame=vsides><tbody><tr><td>x</td></tr></tbody></table>
        <table rules=groups><colgroup></colgroup><tbody><tr><td>x</td></tr></tbody></table>
        <hr align=left color=red size=3 width=50%><hr size=4><hr size=1>
        <img align=texttop hspace=1 vspace=2 border=3 width=4 height=5>
        <img align=middle><object align=bottom width=1 height=1 border=1></object>
        <embed align=left hspace=1><iframe align=right frameborder=0 width=1 height=2></iframe>
        <video width=10 height=20></video><canvas width=10 height=20></canvas>
        <input type=image align=top border=2 width=10 height=20><input size=10>
        <textarea wrap=off cols=10 rows=2></textarea><marquee bgcolor=red width=10 hspace=3>m
        </marquee><table><tr><td><p>quirk</p></td></tr></table>";
    let doc = parse(html);
    let ctx = ParserContext::default();
    let mut produced = 0usize;
    let mut parsed = 0usize;
    let mut rejected = std::collections::BTreeSet::new();
    let log = CompatLog::new();
    log.scope(None, || {
        for id in doc.descendants(doc.root()) {
            for (name, value) in hint_declarations(&doc, id) {
                produced += 1;
                let raw = RawDeclaration {
                    name: Arc::from(name),
                    value: parse_component_values(&value),
                    important: false,
                    line: 0,
                };
                if parse_declaration(&raw, &ctx).is_err() {
                    rejected.insert(format!("{name}: {value}"));
                }
            }
            parsed += presentational_hints(&doc, id).len();
        }
    });
    assert!(produced > 100, "{produced}");
    assert!(
        rejected.is_empty(),
        "{} distinct hints rejected:\n{}",
        rejected.len(),
        rejected.into_iter().collect::<Vec<_>>().join("\n")
    );
    assert!(
        parsed >= produced,
        "{parsed} longhands from {produced} hints"
    );
    let unexpected: Vec<_> = log
        .entries()
        .into_iter()
        .filter(|e| !EXPECTED_COMPAT.iter().any(|(f, _)| *f == &*e.feature))
        .collect();
    assert!(unexpected.is_empty(), "{unexpected:?}");
}

/// `url()` hints resolve against the document base URL.
#[test]
fn background_hint_uses_the_document_base_url() {
    let mut doc = parse("<body background=img/bg.png>");
    doc.base_url = Some(Arc::from("https://example.test/dir/page.html"));
    let body = nth(&doc, "body", 0);
    let decls = presentational_hints(&doc, body);
    let text = format!("{decls:?}");
    assert!(
        text.contains("https://example.test/dir/img/bg.png"),
        "{text}"
    );
}
