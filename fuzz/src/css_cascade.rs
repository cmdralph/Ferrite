//! Harness for `ferrite-css`'s style resolution: `Stylesheet::parse` of a
//! fuzzed author (and user) sheet, then `Stylist::restyle` on a fixed
//! document through a fuzzed sequence of DOM mutations (element state,
//! attributes, inserted and removed elements and text), device changes and
//! incremental restyles, each followed by the matching `invalidate_*` call.
//!
//! The central check is style determinism: after the last incremental
//! restyle, every element's computed style (and pseudo-element styles)
//! must equal what a fresh `Stylist` computes for the same document from
//! scratch. A difference means an invalidation missed an element, style
//! sharing shared a style it should not have, or a computed value is not
//! reproducible (or is NaN).

use std::sync::Arc;

use ferrite_css::cascade::PSEUDO_ELEMENTS;
use ferrite_css::properties::Origin;
use ferrite_css::{Device, StyleMap, Stylesheet, Stylist};
use ferrite_dom::{Atom, Document, ElementState, NodeData, NodeId, atoms};
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use ferrite_html::{ParseOptions, parse_document};

use crate::reader::ByteReader;

/// The fixed document: lists, tables, forms, bidi, languages, generated
/// content and structural shapes the selectors can latch onto.
const BODY: &str = r#"<html lang=en><head><title>t</title></head><body class=page>
<div id=main class="a content"><h1 id=h class=x>Title <span class=y>s</span></h1>
<p id=p1 class=b>one <b class=x>two</b> <a href=/x class=c>link</a> <q>quote <q>in</q></q></p>
<p id=p2 class="b c" dir=auto>שלום <bdi>x</bdi></p><p></p>
<ul id=list><li class=a>1</li><li>2<ol reversed start=4><li>a</li><li>b</li></ol></li><li class=y>3</li></ul>
<table border=1 cellpadding=2><tr align=right><th>h</th><td class=x>d</td></tr><tr><td colspan=2>e</td></tr></table>
<form><fieldset><legend>l</legend><input type=checkbox checked><label class=b>c</label>
<input placeholder=p><input type=submit value=go><select><option>o<option selected>p</select>
<textarea placeholder=t></textarea><button disabled>b</button></fieldset></form>
<details open><summary>s</summary><div class=hot>x</div></details>
<pre>code <code>c</code></pre><blockquote lang=de><p class=x>z</p></blockquote>
</div><div id=side dir=rtl><span class=z>r</span><img alt=i width=10></div>
</body></html>"#;

const CLASSES: &[&str] = &["a", "b", "c", "x", "y", "z", "hot", "a b", "x hot", ""];
const TAGS: &[&str] = &[
    "div", "span", "p", "li", "b", "a", "input", "q", "td", "section", "bdi", "img",
];
const TEXTS: &[&str] = &["abc", "\u{5d0}\u{5d1}", " ", "123", "\u{627}"];
const STATES: &[ElementState] = &[
    ElementState::HOVER,
    ElementState::ACTIVE,
    ElementState::FOCUS,
    ElementState::FOCUS_VISIBLE,
    ElementState::FOCUS_WITHIN,
    ElementState::TARGET,
    ElementState::CHECKED,
    ElementState::INDETERMINATE,
    ElementState::PLACEHOLDER_SHOWN,
    ElementState::USER_INVALID,
    ElementState::USER_VALID,
    ElementState::AUTOFILL,
    ElementState::OPEN,
    ElementState::MODAL,
    ElementState::POPOVER_OPEN,
    ElementState::DIRTY_VALUE,
];
/// Attributes and the values they cycle through (`None` removes).
const ATTRS: &[(&str, &[Option<&str>])] = &[
    ("class", &[Some("a"), Some("b x"), Some("hot"), None]),
    ("id", &[Some("main"), Some("side"), Some("q"), None]),
    ("title", &[Some("t"), None]),
    ("lang", &[Some("de"), Some("ar"), Some("en-US"), None]),
    (
        "dir",
        &[Some("rtl"), Some("ltr"), Some("auto"), Some("x"), None],
    ),
    ("hidden", &[Some(""), Some("until-found"), None]),
    (
        "type",
        &[
            Some("text"),
            Some("checkbox"),
            Some("submit"),
            Some("tel"),
            None,
        ],
    ),
    ("value", &[Some("a"), Some("\u{5d0}"), Some(""), None]),
    (
        "style",
        &[
            Some("color: red"),
            Some("display: none"),
            Some("--v: 2px; width: calc(var(--v) * 3)"),
            Some("font-size: 2em; content: 'x'"),
            None,
        ],
    ),
    (
        "align",
        &[Some("center"), Some("left"), Some("right"), None],
    ),
    ("bgcolor", &[Some("red"), Some("#00f"), None]),
    ("width", &[Some("50"), Some("10%"), None]),
    ("disabled", &[Some(""), None]),
    ("checked", &[Some(""), None]),
    ("placeholder", &[Some("p"), None]),
    ("open", &[Some(""), None]),
    ("href", &[Some("/y"), None]),
    ("data-x", &[Some("1"), Some("2"), None]),
];
/// Bound on the document size (inserted elements).
const MAX_ELEMENTS: usize = 400;

fn elements(doc: &Document) -> Vec<NodeId> {
    doc.descendants(doc.root())
        .filter(|&n| doc.is_element(n))
        .collect()
}

fn pick(r: &mut ByteReader<'_>, all: &[NodeId]) -> Option<NodeId> {
    all.get(r.below(all.len())).copied()
}

fn device(width: u16, dark: bool, print: bool) -> Device {
    Device {
        viewport: Size::new(f32::from(width.max(1)), 600.0),
        prefers_dark: dark,
        media_type_print: print,
        ..Device::default()
    }
}

/// Input layout: byte 0 flags (bit 0 a quirks-mode document, bit 1 the
/// user prefers dark, bit 2 print media), bytes 1–2 the viewport width
/// (`u16` LE), then a length-prefixed author sheet (`u16` length, lossy
/// UTF-8) and a length-prefixed user sheet, then operations until the
/// input ends. Each operation is a byte (`% 9`) and its arguments:
///
/// 0. element state: element, `u16` of [`STATES`] bits;
/// 1. class: element, [`CLASSES`] index;
/// 2. attribute: element, [`ATTRS`] index, value index (`None` removes);
/// 3. insert an element: parent, [`TAGS`] index, [`CLASSES`] index,
///    position among the children;
/// 4. remove an element (not `html`/`body`);
/// 5. insert text: parent, [`TEXTS`] index, position;
/// 6. device: `u16` width, dark bit;
/// 7. restyle now;
/// 8. replace the author sheet with a fresh parse of the same text.
pub fn cascade(data: &[u8]) {
    let mut r = ByteReader::new(data);
    let flags = r.u8();
    let quirks = flags & 1 != 0;
    let mut dark = flags & 2 != 0;
    let print = flags & 4 != 0;
    let mut width = r.u16();
    let author_len = usize::from(r.u16());
    let author_css = String::from_utf8_lossy(r.take(author_len)).into_owned();
    let user_len = usize::from(r.u16());
    let user_css = String::from_utf8_lossy(r.take(user_len)).into_owned();

    let html = if quirks {
        BODY.to_owned()
    } else {
        format!("<!DOCTYPE html>{BODY}")
    };
    let mut doc = parse_document(&html, &ParseOptions { scripting: false });
    doc.base_url = Some(Arc::from("https://fuzz.test/page.html"));
    let sheet = |css: &str, origin| {
        Arc::new(Stylesheet::parse(
            css,
            Some(Arc::from("https://fuzz.test/style.css")),
            origin,
            quirks,
        ))
    };
    let author = sheet(&author_css, Origin::Author);
    let user = sheet(&user_css, Origin::User);
    let mut stylist = Stylist::new(device(width, dark, print));
    stylist.set_author_sheets(vec![author]);
    stylist.set_user_sheets(vec![user.clone()]);
    let mut styles = StyleMap::new();
    stylist.restyle(&mut doc, &mut styles, &AhemFont);

    let mut ops = 0;
    while !r.is_empty() && ops < 256 {
        ops += 1;
        let all = elements(&doc);
        match r.u8() % 9 {
            0 => {
                let Some(e) = pick(&mut r, &all) else {
                    continue;
                };
                let bits = r.u16();
                let mut state = ElementState::default();
                for (i, s) in STATES.iter().enumerate() {
                    if bits & (1 << i) != 0 {
                        state.insert(*s);
                    }
                }
                if let Some(old) = doc.set_element_state(e, state) {
                    stylist.invalidate_state_change(&mut doc, e, old, state);
                }
            }
            1 => {
                let Some(e) = pick(&mut r, &all) else {
                    continue;
                };
                let class = CLASSES.get(r.below(CLASSES.len())).copied().unwrap_or("");
                set_attr(&mut stylist, &mut doc, e, "class", Some(class));
            }
            2 => {
                let Some(e) = pick(&mut r, &all) else {
                    continue;
                };
                let Some((name, values)) = ATTRS.get(r.below(ATTRS.len())) else {
                    continue;
                };
                let value = values.get(r.below(values.len())).copied().flatten();
                set_attr(&mut stylist, &mut doc, e, name, value);
            }
            3 => {
                let Some(parent) = pick(&mut r, &all) else {
                    continue;
                };
                let tag = TAGS.get(r.below(TAGS.len())).copied().unwrap_or("div");
                let class = CLASSES.get(r.below(CLASSES.len())).copied().unwrap_or("");
                let pos = r.u8();
                if all.len() >= MAX_ELEMENTS {
                    continue;
                }
                let new = doc.create_html_element(tag, &[("class", class)]);
                let kids: Vec<NodeId> = doc.children(parent).collect();
                let reference = kids.get(usize::from(pos) % (kids.len() + 1)).copied();
                if doc.insert_before(parent, new, reference).is_ok() {
                    stylist.invalidate_children_change(&mut doc, parent);
                }
            }
            4 => {
                let Some(e) = pick(&mut r, &all) else {
                    continue;
                };
                let Some(parent) = doc.parent(e) else {
                    continue;
                };
                if doc.is_html_element(e, &atoms::BODY)
                    || doc.is_html_element(e, &atoms::HTML)
                    || doc.is_html_element(e, &atoms::HEAD)
                {
                    continue;
                }
                doc.detach(e);
                stylist.invalidate_children_change(&mut doc, parent);
            }
            5 => {
                let Some(parent) = pick(&mut r, &all) else {
                    continue;
                };
                let t = TEXTS.get(r.below(TEXTS.len())).copied().unwrap_or("");
                let pos = r.u8();
                let kids: Vec<NodeId> = doc.children(parent).collect();
                let reference = kids.get(usize::from(pos) % (kids.len() + 1)).copied();
                let text = doc.create_text(t);
                if doc.insert_before(parent, text, reference).is_ok() {
                    stylist.invalidate_children_change(&mut doc, parent);
                }
            }
            6 => {
                width = r.u16();
                dark = r.bool();
                stylist.set_device(device(width, dark, print));
            }
            7 => {
                stylist.restyle(&mut doc, &mut styles, &AhemFont);
            }
            _ => {
                stylist.set_author_sheets(vec![sheet(&author_css, Origin::Author)]);
            }
        }
    }
    stylist.restyle(&mut doc, &mut styles, &AhemFont);

    // Determinism: a fresh stylist styles the final document from scratch.
    let mut fresh = Stylist::new(device(width, dark, print));
    fresh.set_author_sheets(vec![sheet(&author_css, Origin::Author)]);
    fresh.set_user_sheets(vec![user]);
    let mut expected = StyleMap::new();
    fresh.restyle(&mut doc, &mut expected, &AhemFont);
    for e in elements(&doc) {
        let (got, want) = (styles.get(e), expected.get(e));
        assert!(
            got.is_some() && got == want,
            "incremental style of {} differs from a full restyle:\n{got:?}\nvs\n{want:?}",
            describe(&doc, e)
        );
        for p in PSEUDO_ELEMENTS {
            let (got, want) = (styles.pseudo(e, p), expected.pseudo(e, p));
            assert!(
                got == want,
                "incremental {p:?} style of {} differs from a full restyle:\n{got:?}\nvs\n{want:?}",
                describe(&doc, e)
            );
        }
        assert_eq!(styles.has_pseudo(e), expected.has_pseudo(e));
    }
}

fn set_attr(stylist: &mut Stylist, doc: &mut Document, e: NodeId, name: &str, value: Option<&str>) {
    let local = Atom::from(name);
    let Some(el) = doc.element_mut(e) else {
        return;
    };
    let old = match value {
        Some(v) => el.set_attr(local.clone(), v),
        None => el.remove_attr(&local),
    };
    stylist.invalidate_attribute_change(doc, e, &local, old.as_deref(), value);
}

fn describe(doc: &Document, e: NodeId) -> String {
    match &doc.node(e).data {
        NodeData::Element(d) => {
            let attrs: Vec<String> = d
                .attrs
                .iter()
                .map(|a| format!("{}={:?}", a.name.local, a.value))
                .collect();
            format!("<{} {}>", d.name.local, attrs.join(" "))
        }
        _ => format!("{e:?}"),
    }
}
