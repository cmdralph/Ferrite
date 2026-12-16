//! Stylist behaviour: the restyle traversal, style sharing, dirty bits
//! and invalidation precision.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use ferrite_css::properties::Origin;
use ferrite_css::{Device, MediaList, StyleMap, Stylesheet, Stylist};
use ferrite_dom::{Atom, Document, ElementState, NodeFlags, NodeId, atoms};
use ferrite_gfx::Size;
use ferrite_gfx::test_font::AhemFont;
use ferrite_html::{ParseOptions, parse_document};

struct Page {
    doc: Document,
    stylist: Stylist,
    styles: StyleMap,
}

impl Page {
    fn new(html: &str, css: &str) -> Self {
        let doc = parse_document(html, &ParseOptions::default());
        let mut stylist = Stylist::new(Device::default());
        stylist.set_author_sheets(vec![Arc::new(Stylesheet::parse(
            css,
            None,
            Origin::Author,
            false,
        ))]);
        let mut p = Self {
            doc,
            stylist,
            styles: StyleMap::new(),
        };
        p.restyle();
        p
    }

    fn restyle(&mut self) -> ferrite_css::RestyleStats {
        self.stylist
            .restyle(&mut self.doc, &mut self.styles, &AhemFont)
    }

    fn id(&self, id: &str) -> NodeId {
        self.doc
            .get_element_by_id(self.doc.root(), id)
            .unwrap_or_else(|| panic!("no #{id}"))
    }

    fn elements(&self) -> Vec<NodeId> {
        self.doc
            .descendants(self.doc.root())
            .filter(|&n| self.doc.is_element(n))
            .collect()
    }

    /// Ids (or tag names) of elements marked STYLE_DIRTY.
    fn dirty(&self) -> Vec<String> {
        self.elements()
            .into_iter()
            .filter(|&n| self.doc.node(n).flags.contains(NodeFlags::STYLE_DIRTY))
            .map(|n| {
                let e = self.doc.element(n).unwrap();
                e.id.as_ref()
                    .map_or_else(|| e.name.local.to_string(), |i| i.to_string())
            })
            .collect()
    }

    fn set_class(&mut self, id: &str, class: &str) {
        let n = self.id(id);
        let old = self
            .doc
            .element(n)
            .unwrap()
            .get_attr(&atoms::CLASS)
            .map(str::to_owned);
        self.doc
            .element_mut(n)
            .unwrap()
            .set_attr(atoms::CLASS, class);
        self.stylist.invalidate_attribute_change(
            &mut self.doc,
            n,
            &atoms::CLASS,
            old.as_deref(),
            Some(class),
        );
    }

    fn set_state(&mut self, id: &str, state: ElementState) {
        let n = self.id(id);
        let old = self.doc.set_element_state(n, state).unwrap();
        self.stylist
            .invalidate_state_change(&mut self.doc, n, old, state);
    }
}

fn names(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_owned).collect()
}

const PAGE: &str = r#"<!DOCTYPE html><html><head><title>t</title></head><body>
<div id=main class=content>
  <p id=p1>a <b id=b1>b</b></p>
  <p id=p2 class=x>c</p>
  <p id=p3>d</p>
</div>
<ul id=list><li id=l1>1</li><li id=l2>2</li><li id=l3>3</li><li id=l4>4</li><li id=l5>5</li></ul>
<div id=side><span id=s1></span></div>
</body></html>"#;

/// The engine moves the stylist to its thread and shares parsed sheets.
#[test]
fn thread_safety() {
    fn send<T: Send>() {}
    fn send_sync<T: Send + Sync>() {}
    send::<Stylist>();
    send::<StyleMap>();
    send_sync::<Stylesheet>();
    send_sync::<Arc<Stylesheet>>();
    send_sync::<MediaList>();
    send_sync::<ferrite_css::SelectorList>();
}

#[test]
fn full_restyle_styles_every_element_and_clears_bits() {
    let mut p = Page::new(PAGE, "p { --a: 1 }");
    for n in p.elements() {
        assert!(p.styles.get(n).is_some());
    }
    for n in p.doc.descendants(p.doc.root()) {
        assert!(
            !p.doc
                .node(n)
                .flags
                .intersects(NodeFlags::STYLE_DIRTY | NodeFlags::DESCENDANT_STYLE_DIRTY),
            "{n:?} still dirty"
        );
    }
    // Nothing changed: nothing restyled.
    let stats = p.restyle();
    assert_eq!(stats.elements_styled + stats.elements_reused, 0);
    // A fresh StyleMap forces a full restyle.
    p.styles = StyleMap::new();
    let stats = p.restyle();
    assert_eq!(
        (stats.elements_styled + stats.elements_reused) as usize,
        p.elements().len()
    );
}

#[test]
fn style_sharing_between_siblings_respects_structural_rules() {
    let p = Page::new(
        "<ul><li>1</li><li>2</li><li>3</li><li>4</li><li>5</li></ul>\
         <div><p>a</p><p class=x>b</p><p>c</p><p>d</p><p title=t>e</p></div>",
        "li:first-child { --a: 1 } li:nth-child(2n) { --b: 1 } .x + p { --c: 1 }",
    );
    let by_tag = |tag: &str| -> Vec<NodeId> {
        p.elements()
            .into_iter()
            .filter(|&n| p.doc.element(n).unwrap().name.local.as_str() == tag)
            .collect()
    };
    let eq = |a: NodeId, b: NodeId| Arc::ptr_eq(p.styles.get(a).unwrap(), p.styles.get(b).unwrap());
    let li = by_tag("li");
    // 2 and 4 are both even, not first: shared. 3 and 5 likewise.
    assert!(eq(li[1], li[3]));
    assert!(eq(li[2], li[4]));
    assert!(!eq(li[0], li[2]));
    assert!(!eq(li[1], li[2]));
    let ps = by_tag("p");
    // The third p follows .x, the first does not: no sharing despite
    // equal attributes; the fourth shares with the first.
    assert!(!eq(ps[0], ps[2]));
    assert!(eq(ps[0], ps[3]));
    // Different classes never share.
    assert!(!eq(ps[0], ps[1]));
    // An attribute no selector looks at does not prevent sharing...
    assert!(eq(ps[3], ps[4]));

    // ...but one an attribute selector (or :link, :checked, ...) depends on does.
    let p = Page::new(
        "<div><a href=/a>a</a><a href=/b title=t>b</a><a href=/c>c</a><a>d</a>\
         <span lang=de>x</span><span>y</span><input><input type=checkbox></div>",
        "[title] { --t: 1 } :link { --l: 1 } span { --s: 1 }",
    );
    let tag = |t: &str| -> Vec<NodeId> {
        p.elements()
            .into_iter()
            .filter(|&n| p.doc.element(n).unwrap().name.local.as_str() == t)
            .collect()
    };
    let eq = |a: NodeId, b: NodeId| Arc::ptr_eq(p.styles.get(a).unwrap(), p.styles.get(b).unwrap());
    let a = tag("a");
    assert!(eq(a[0], a[2]), "different hrefs, same matching");
    assert!(!eq(a[0], a[1]), "[title]");
    assert!(!eq(a[0], a[3]), ":link");
    let span = tag("span");
    assert!(!eq(span[0], span[1]), "lang is inherited state");
    let input = tag("input");
    assert!(
        !eq(input[0], input[1]),
        "form controls compare all attributes"
    );
}

#[test]
fn style_sharing_stats_and_cousins() {
    let mut html = String::from("<body>");
    for _ in 0..50 {
        html.push_str("<div class=row><span class=cell>x</span><span class=cell>y</span></div>");
    }
    let mut p = Page::new(&html, ".row { --a: 1 } .cell { --b: 2 }");
    p.styles = StyleMap::new();
    let stats = p.restyle();
    // 150 elements of 3 kinds (plus html/head/body): almost all shared.
    assert!(stats.elements_reused >= 140, "{stats:?}");
    assert!(stats.elements_styled <= 10, "{stats:?}");
    let cells: Vec<NodeId> = p
        .elements()
        .into_iter()
        .filter(|&n| p.doc.element(n).unwrap().has_class(&Atom::from("cell")))
        .collect();
    // Cousins (cells of different rows) share too.
    assert!(Arc::ptr_eq(
        p.styles.get(cells[0]).unwrap(),
        p.styles.get(cells[10]).unwrap()
    ));
}

#[test]
fn class_change_restyles_only_dependents() {
    let mut p = Page::new(
        PAGE,
        ".x { --a: 1 } .content .hl b { --b: 1 } .y + p { --c: 1 } .content > p:first-child { --d: 1 }",
    );
    // `.x` is only ever a subject: just the element.
    p.set_class("p3", "x");
    assert_eq!(p.dirty(), names("p3"));
    let stats = p.restyle();
    assert_eq!(stats.elements_styled + stats.elements_reused, 1);
    // An unknown class: the DOM marks the element itself, nothing else.
    p.set_class("p3", "x unknown");
    assert_eq!(p.dirty(), names("p3"));
    p.restyle();
    // `.hl` is an ancestor position: descendants that can match the
    // subject (`b`).
    p.set_class("p1", "hl");
    assert_eq!(p.dirty(), names("p1 b1"));
    p.restyle();
    // `.y` is followed by a sibling combinator: later siblings.
    p.set_class("p1", "hl y");
    assert_eq!(p.dirty(), names("p1 p2 p3"));
    p.restyle();
    // `.content` changes on #main: the `b` and `p` elements of its subtree.
    p.set_class("main", "");
    assert_eq!(p.dirty(), names("main p1 b1 p2 p3"));
    let stats = p.restyle();
    assert_eq!(stats.elements_styled + stats.elements_reused, 5);
}

#[test]
fn state_change_invalidation_is_compound_precise() {
    let mut p = Page::new(
        PAGE,
        "a:hover { --a: 1 } #side:hover span { --b: 1 } .x:focus + p { --c: 1 } :focus-within { --d: 1 }",
    );
    // Nothing selects a hovered <p>.
    p.set_state("p1", ElementState::HOVER);
    assert!(p.dirty().is_empty(), "{:?}", p.dirty());
    p.set_state("side", ElementState::HOVER);
    assert_eq!(p.dirty(), names("s1"));
    p.restyle();
    p.set_state("p2", ElementState::FOCUS);
    // .x:focus + p → p3; :focus-within (FOCUS counts) → p2 itself.
    assert_eq!(p.dirty(), names("p2 p3"));
    p.restyle();
    p.set_state("p2", ElementState::default());
    assert_eq!(p.dirty(), names("p2 p3"));
}

#[test]
fn has_invalidation_reaches_anchors() {
    let mut p = Page::new(PAGE, "div:has(.hot) { --a: 1 } .z { --b: 1 }");
    p.set_class("b1", "hot");
    let d = p.dirty();
    assert!(d.contains(&"main".to_owned()), "{d:?}");
    assert!(d.contains(&"b1".to_owned()));
    assert!(!d.contains(&"side".to_owned()));
}

/// `:dir()` and auto directionality (HTML §3.2.6.4): text inserted under
/// a `dir=auto` element changes the directionality of its whole subtree
/// (the UA sheet's `[dir]:dir(rtl) { direction: rtl }`), while ancestors
/// without a content-dependent direction are not restyled.
#[test]
fn dir_auto_follows_inserted_text() {
    use ferrite_css::values::Direction;
    let html = r#"<!DOCTYPE html><html><body><div id=outer>
        <div id=auto dir=auto><p id=inner dir=x><span id=leaf></span></p></div>
        <p id=other dir=x></p></div></body></html>"#;
    let mut p = Page::new(html, "");
    let dir = |p: &Page, id: &str| p.styles.get(p.id(id)).unwrap().inherited.direction;
    assert_eq!(dir(&p, "auto"), Direction::Ltr);
    assert_eq!(dir(&p, "inner"), Direction::Ltr);
    let leaf = p.id("leaf");
    let text = p.doc.create_text("\u{5e9}\u{5dc}\u{5d5}\u{5dd}");
    p.doc.append_child(leaf, text).unwrap();
    p.stylist.invalidate_children_change(&mut p.doc, leaf);
    let dirty = p.dirty();
    assert!(dirty.contains(&"auto".to_owned()), "{dirty:?}");
    assert!(dirty.contains(&"inner".to_owned()), "{dirty:?}");
    for unaffected in ["html", "body", "outer", "other"] {
        assert!(!dirty.contains(&unaffected.to_owned()), "{dirty:?}");
    }
    p.restyle();
    assert_eq!(dir(&p, "auto"), Direction::Rtl);
    assert_eq!(dir(&p, "inner"), Direction::Rtl);
    assert_eq!(dir(&p, "leaf"), Direction::Rtl);
    assert_eq!(dir(&p, "other"), Direction::Ltr);

    // A `dir` attribute on a descendant removes its text from the scan.
    let inner = p.id("inner");
    p.doc
        .element_mut(inner)
        .unwrap()
        .set_attr(atoms::DIR, "ltr");
    p.stylist
        .invalidate_attribute_change(&mut p.doc, inner, &atoms::DIR, Some("x"), Some("ltr"));
    assert!(p.dirty().contains(&"auto".to_owned()));
    p.restyle();
    assert_eq!(dir(&p, "auto"), Direction::Ltr);
    assert_eq!(dir(&p, "leaf"), Direction::Ltr);
}

fn clear_layout_bits(p: &mut Page) {
    let all: Vec<NodeId> = p.doc.descendants(p.doc.root()).collect();
    for n in all {
        p.doc.clear_node_flags(
            n,
            NodeFlags::LAYOUT_DIRTY
                | NodeFlags::DESCENDANT_LAYOUT_DIRTY
                | NodeFlags::PAINT_DIRTY
                | NodeFlags::CHILDREN_DIRTY,
        );
    }
}

/// Layout compares styles by pointer: a restyle that recomputes elements
/// without changing their values keeps their `Arc`s (elements and
/// pseudo-elements); only the element whose values changed gets a new one.
#[test]
fn unchanged_styles_keep_their_arcs() {
    let css = ".on p { display: block; color: black } .on { font-weight: normal } \
               .on #p2 { color: red } p::before { content: 'x' } li::marker { color: black }";
    let mut p = Page::new(PAGE, css);
    let before: Vec<(NodeId, Arc<ferrite_css::ComputedStyle>)> = p
        .elements()
        .into_iter()
        .map(|n| (n, p.styles.get(n).unwrap().clone()))
        .collect();
    let pseudo = |p: &Page, id: &str, which| p.styles.pseudo(p.id(id), which).cloned().unwrap();
    use ferrite_css::PseudoElement::{Before, Marker};
    let p1_before = pseudo(&p, "p1", Before);
    let l1_marker = pseudo(&p, "l1", Marker);
    p.set_class("main", "content on");
    let stats = p.restyle();
    assert!(
        stats.elements_styled + stats.elements_reused >= 4,
        "{stats:?}"
    );
    let p2 = p.id("p2");
    for (n, old) in &before {
        let new = p.styles.get(*n).unwrap();
        if *n == p2 {
            assert!(!Arc::ptr_eq(old, new), "p2's color changed");
        } else {
            assert!(Arc::ptr_eq(old, new), "{n:?} got a new Arc");
        }
    }
    assert!(Arc::ptr_eq(&p1_before, &pseudo(&p, "p1", Before)));
    assert!(Arc::ptr_eq(&l1_marker, &pseudo(&p, "l1", Marker)));
    // A full restyle (sheet change) recomputes everything; still the same
    // values, so still the same pointers.
    p.stylist.invalidate_sheets();
    p.restyle();
    assert!(Arc::ptr_eq(
        &before[0].1,
        p.styles.get(before[0].0).unwrap()
    ));
    assert!(Arc::ptr_eq(&p1_before, &pseudo(&p, "p1", Before)));
}

/// A change of only a pseudo-element's style (its element's own style is
/// unchanged) marks the element `LAYOUT_DIRTY`: layout keeps
/// pseudo-element styles in their boxes. Appearing/disappearing
/// pseudo-elements also mark `CHILDREN_DIRTY`.
#[test]
fn pseudo_element_only_changes_mark_layout_dirty() {
    let css = "p::before { content: 'a' } .on p::before { color: red } \
               .gen p::after { content: 'b' } .on li::marker { color: blue }";
    let mut p = Page::new(PAGE, css);
    let p1 = p.id("p1");
    let l1 = p.id("l1");
    let own = p.styles.get(p1).unwrap().clone();
    clear_layout_bits(&mut p);
    p.set_class("main", "content on");
    p.restyle();
    assert!(Arc::ptr_eq(&own, p.styles.get(p1).unwrap()));
    let flags = p.doc.node(p1).flags;
    assert!(flags.contains(NodeFlags::LAYOUT_DIRTY), "{flags:?}");
    assert!(!flags.contains(NodeFlags::CHILDREN_DIRTY), "{flags:?}");
    // ::marker: `.on li::marker` does not match (no `.on` ancestor).
    assert!(!p.doc.node(l1).flags.contains(NodeFlags::LAYOUT_DIRTY));

    clear_layout_bits(&mut p);
    p.set_class("main", "content on gen");
    p.restyle();
    let flags = p.doc.node(p1).flags;
    assert!(
        flags.contains(NodeFlags::LAYOUT_DIRTY | NodeFlags::CHILDREN_DIRTY),
        "{flags:?}"
    );
    assert!(
        p.styles
            .pseudo(p1, ferrite_css::PseudoElement::After)
            .is_some()
    );

    // Marker-only change on list items.
    clear_layout_bits(&mut p);
    let own = p.styles.get(l1).unwrap().clone();
    p.set_class("list", "on");
    p.restyle();
    assert!(Arc::ptr_eq(&own, p.styles.get(l1).unwrap()));
    // `.on li::marker` needs an `.on` ancestor of the li: the ul.
    assert!(p.doc.node(l1).flags.contains(NodeFlags::LAYOUT_DIRTY));
}

/// `StyleMap::has_pseudo`: O(1), counts the pseudo-elements that can
/// generate boxes, not `::selection`.
#[test]
fn has_pseudo_tracks_pseudo_element_styles() {
    use ferrite_css::PseudoElement;
    let mut p = Page::new(
        PAGE,
        "#p1::before { content: 'x' } ::selection { color: red }",
    );
    assert!(p.styles.has_pseudo(p.id("p1")));
    assert!(
        p.styles.has_pseudo(p.id("l1")),
        "list items have a ::marker"
    );
    let p2 = p.id("p2");
    assert!(p.styles.pseudo(p2, PseudoElement::Selection).is_some());
    assert!(!p.styles.has_pseudo(p2), "::selection does not count");
    // The pseudo-element goes away when the rule stops matching.
    let p1 = p.id("p1");
    p.doc.element_mut(p1).unwrap().set_attr(atoms::ID, "q1");
    p.stylist
        .invalidate_attribute_change(&mut p.doc, p1, &atoms::ID, Some("p1"), Some("q1"));
    p.restyle();
    assert!(!p.styles.has_pseudo(p1));
    assert!(p.styles.pseudo(p1, PseudoElement::Before).is_none());
    let mut map = StyleMap::new();
    map.set_pseudo(p1, PseudoElement::After, p.styles.get(p1).unwrap().clone());
    assert!(map.has_pseudo(p1));
    map.remove(p1);
    assert!(!map.has_pseudo(p1));
    assert!(!map.has_pseudo(NodeId::from_u32(1_000_000).unwrap()));
}

/// HTML §15.3.8: a th is centered only when its parent's computed
/// `text-align` is the initial value; otherwise it inherits (whether the
/// row's alignment comes from an `align` hint or from author CSS). The UA
/// sheet's internal keyword is not available to pages.
#[test]
fn th_alignment_follows_the_parent() {
    use ferrite_css::values::TextAlign;
    let html = r#"<!DOCTYPE html><html><body>
        <table><tr><th id=plain>a</th></tr><tr align=right><th id=hinted>b</th></tr>
        <tr><th id=own align=left>c</th></tr></table>
        <table id=t2><tr><th id=authored>d</th></tr></table>
        <div><span id=page style="text-align: -internal-center-or-inherit"></span></div>
        </body></html>"#;
    let p = Page::new(html, "#t2 tr { text-align: left }");
    let align = |id: &str| p.styles.get(p.id(id)).unwrap().inherited.text_align;
    assert_eq!(align("plain"), TextAlign::Center);
    assert_eq!(align("hinted"), TextAlign::WebkitRight);
    assert_eq!(align("own"), TextAlign::WebkitLeft);
    assert_eq!(align("authored"), TextAlign::Left);
    assert_eq!(align("page"), TextAlign::Start);
}

/// The generic `monospace` family has its own medium size (13px where the
/// default is 16px, as in every browser): elements whose family is
/// exactly `monospace` and whose size derives from a keyword (`medium`,
/// inherited, `em`/`%` of one) use it; a non-generic first family or an
/// explicit length keeps the size.
#[test]
fn monospace_generic_font_size() {
    let html = r#"<!DOCTYPE html><html><body>
        <p><code id=code>a</code> <kbd id=kbd>b</kbd> <samp id=samp>c</samp> <tt id=tt>d</tt></p>
        <pre id=pre>e <b id=bold>f</b></pre>
        <h1><code id=h1code>g</code></h1>
        <p><code id=mm>h</code></p>
        <div id=px style="font-size: 20px"><code id=pxcode>i</code></div>
        <code id=own style="font-size: 15px">j</code>
        </body></html>"#;
    let p = Page::new(html, "#mm { font-family: monospace, monospace }");
    let size = |id: &str| p.styles.get(p.id(id)).unwrap().font_size();
    for id in ["code", "kbd", "samp", "tt", "pre", "bold"] {
        assert_eq!(size(id), 13.0, "{id}");
    }
    // `h1` is 2em of medium: its monospace code is 2em of 13px.
    assert_eq!(size("h1code"), 26.0);
    assert_eq!(size("mm"), 16.0);
    assert_eq!(size("pxcode"), 20.0);
    assert_eq!(size("own"), 15.0);
}

/// `quotes: auto` (the initial value) uses the marks of the element's
/// content language (CSS Generated Content 3 §4.1); explicit `quotes`
/// win, and `none` gives none.
#[test]
fn quotes_follow_the_content_language() {
    use ferrite_css::matching::element_language;
    let html = r#"<!DOCTYPE html><html lang=en><body>
        <p lang=de-DE><q id=de>a <q id=de2>b</q></q></p>
        <p lang=ja><q id=ja>c</q></p><p><q id=en>d</q></p>
        <p lang=fr><q id=custom style="quotes: '<' '>'">e</q><q id=none style="quotes: none">f</q></p>
        </body></html>"#;
    let p = Page::new(html, "");
    let pair = |id: &str, depth| {
        let n = p.id(id);
        p.styles
            .get(n)
            .unwrap()
            .quote_pair(element_language(&p.doc, n), depth)
            .map(|(o, c)| format!("{o}{c}"))
    };
    assert_eq!(pair("de", 0).as_deref(), Some("„“"));
    assert_eq!(pair("de2", 1).as_deref(), Some("‚‘"));
    assert_eq!(pair("ja", 0).as_deref(), Some("「」"));
    assert_eq!(pair("en", 3).as_deref(), Some("‘’"));
    assert_eq!(pair("custom", 2).as_deref(), Some("<>"));
    assert_eq!(pair("none", 0), None);
}

/// Milestone 2 runs no scripts: `@media (scripting)` is false, so the UA
/// sheet's `noscript { display: none }` does not apply (HTML §15.3.1).
#[test]
fn noscript_renders_without_scripting() {
    use ferrite_css::values::Display;
    let p = Page::new(
        "<!DOCTYPE html><html><body><noscript id=n><p>x</p></noscript></body></html>",
        "",
    );
    let n = p.id("n");
    assert_ne!(p.styles.get(n).unwrap().display(), Display::None);
}

/// Quirks mode (HTML §15.3.9): the margins of the first and last
/// substantial children of body/td/th collapse to zero through hints that
/// depend on siblings, so inserting or removing a sibling restyles the
/// children even though no selector depends on the child list. (Found by
/// the `css_cascade` fuzzer, `fuzz/regressions/css_cascade/`.)
#[test]
fn quirks_margin_hints_follow_sibling_changes() {
    use ferrite_css::values::LengthPercentageOrAuto;
    let mut p = Page::new("<html><body><p id=a>x</p><p id=b>y</p></body></html>", "");
    assert_eq!(p.doc.quirks_mode(), ferrite_dom::QuirksMode::Quirks);
    let top = |p: &Page, id: &str| p.styles.get(p.id(id)).unwrap().spacing.margin[0].clone();
    assert_eq!(top(&p, "a"), LengthPercentageOrAuto::zero());
    assert_ne!(top(&p, "b"), LengthPercentageOrAuto::zero());
    let a = p.id("a");
    let body = p.doc.body().unwrap();
    p.doc.detach(a);
    p.stylist.invalidate_children_change(&mut p.doc, body);
    p.restyle();
    assert_eq!(top(&p, "b"), LengthPercentageOrAuto::zero());
    // And back: a new first child takes the collapsed margin.
    let d = p.doc.create_html_element("div", &[("id", "d")]);
    let b = p.id("b");
    p.doc.insert_before(body, d, Some(b)).unwrap();
    p.stylist.invalidate_children_change(&mut p.doc, body);
    p.restyle();
    assert_ne!(top(&p, "b"), LengthPercentageOrAuto::zero());
}

#[test]
fn children_change() {
    let mut p = Page::new(PAGE, "li:first-child { --a: 1 }");
    let list = p.id("list");
    let l1 = p.id("l1");
    let new = p.doc.create_html_element("li", &[("id", "l0")]);
    let text = p.doc.create_text("0");
    p.doc.append_child(new, text).unwrap();
    p.doc.insert_before(list, new, Some(l1)).unwrap();
    p.stylist.invalidate_children_change(&mut p.doc, list);
    // Structural rules: every child, plus the parent and the new node.
    assert_eq!(p.dirty(), names("list l0 l1 l2 l3 l4 l5"));
    p.restyle();
    assert!(p.styles.get(new).is_some());
    assert!(p.dirty().is_empty());

    // Without structural rules only the parent and the new subtree.
    let mut p = Page::new(PAGE, "li { --a: 1 }");
    let side = p.id("side");
    let sub = p.doc.create_html_element("div", &[("id", "sub")]);
    let inner = p.doc.create_html_element("em", &[("id", "inner")]);
    p.doc.append_child(sub, inner).unwrap();
    p.doc.append_child(side, sub).unwrap();
    p.stylist.invalidate_children_change(&mut p.doc, side);
    assert_eq!(p.dirty(), names("side sub inner"));
    let stats = p.restyle();
    assert_eq!(stats.elements_styled + stats.elements_reused, 3);
    assert!(p.doc.node(inner).flags.contains(NodeFlags::LAYOUT_DIRTY));
}

#[test]
fn device_and_sheet_changes() {
    let mut p = Page::new(
        PAGE,
        "@media (min-width: 1000px) { p { --a: 1 } } li { --w: 1vw }",
    );
    let n = p.elements().len() as u32;
    // Same sheets: nothing to do.
    let sheets = vec![Arc::new(Stylesheet::parse(
        "p {--a: 1}",
        None,
        Origin::Author,
        false,
    ))];
    p.stylist.set_author_sheets(sheets.clone());
    let s = p.restyle();
    assert_eq!(s.elements_styled + s.elements_reused, n);
    p.stylist.set_author_sheets(sheets);
    let s = p.restyle();
    assert_eq!(s.elements_styled + s.elements_reused, 0);
    // DPR change without media dependence: no restyle.
    p.stylist.set_device(Device {
        device_pixel_ratio: 2.0,
        ..Device::default()
    });
    let s = p.restyle();
    assert_eq!(s.elements_styled + s.elements_reused, 0);

    let mut p = Page::new(PAGE, "@media (min-width: 1000px) { p { --a: 1 } }");
    // Resize keeping the media result: nothing.
    p.stylist.set_device(Device {
        viewport: Size::new(1100.0, 700.0),
        ..Device::default()
    });
    let s = p.restyle();
    assert_eq!(s.elements_styled + s.elements_reused, 0);
    // Crossing the breakpoint: full restyle.
    p.stylist.set_device(Device {
        viewport: Size::new(900.0, 700.0),
        ..Device::default()
    });
    let s = p.restyle();
    assert_eq!(s.elements_styled + s.elements_reused, n);
    // Viewport units: a resize restyles the elements whose styles resolved
    // one (custom properties keep tokens) and what inherits from them.
    let mut p = Page::new(
        PAGE,
        "li { --w: 1vw } #l2 { width: var(--w) } #side { font-size: 2vw } \
         #p3::before { content: 'x'; width: 2vh }",
    );
    let before: Vec<_> = p
        .elements()
        .into_iter()
        .map(|e| (e, p.styles.get(e).cloned()))
        .collect();
    p.stylist.set_device(Device {
        viewport: Size::new(900.0, 700.0),
        ..Device::default()
    });
    let s = p.restyle();
    // #l2, #side, #side's span (inherited font size) and #p3 (pseudo).
    assert_eq!(s.elements_styled + s.elements_reused, 4);
    let width = |p: &Page, id: &str| p.styles.get(p.id(id)).map(|s| s.box_.width.clone());
    use ferrite_css::values::{LengthPercentage, Size as CssSize};
    assert_eq!(
        width(&p, "l2"),
        Some(CssSize::Length(LengthPercentage::Px(9.0)))
    );
    assert_eq!(p.styles.get(p.id("s1")).map(|s| s.font_size()), Some(18.0));
    for (e, old) in before {
        let changed = [p.id("l2"), p.id("side"), p.id("s1")].contains(&e);
        let same = matches!((&old, p.styles.get(e)), (Some(a), Some(b)) if Arc::ptr_eq(a, b));
        assert_eq!(same, !changed, "{e:?}");
    }
    // A full restyle keeps the record: the next resize still finds them.
    p.stylist.invalidate_sheets();
    p.restyle();
    p.stylist.set_device(Device {
        viewport: Size::new(800.0, 700.0),
        ..Device::default()
    });
    let s = p.restyle();
    assert_eq!(s.elements_styled + s.elements_reused, 4);
    assert_eq!(
        width(&p, "l2"),
        Some(CssSize::Length(LengthPercentage::Px(8.0)))
    );
}

#[test]
fn sheet_media_attribute() {
    let mut sheet = Stylesheet::parse("p { --a: 1 }", None, Origin::Author, false);
    sheet.set_media(MediaList::parse("print"));
    let doc = parse_document(PAGE, &ParseOptions::default());
    let mut s = Stylist::new(Device::default());
    s.set_author_sheets(vec![Arc::new(sheet)]);
    let p1 = doc.get_element_by_id(doc.root(), "p1").unwrap();
    // The UA sheet's `p` rules always apply; only the author sheet is
    // restricted by its media list.
    let author = |s: &mut Stylist| {
        s.applicable_declarations(&doc, p1, None)
            .into_iter()
            .filter(|e| e.origin == Origin::Author)
            .count()
    };
    assert_eq!(author(&mut s), 0);
    assert!(!s.applicable_declarations(&doc, p1, None).is_empty());
    s.set_device(Device {
        media_type_print: true,
        ..Device::default()
    });
    assert_eq!(author(&mut s), 1);
}

#[test]
fn font_faces_collected() {
    let mut s = Stylist::new(Device::default());
    s.set_author_sheets(vec![Arc::new(Stylesheet::parse(
        "@font-face { font-family: A; src: url(a.woff2) format(woff2) }
         @media print { @font-face { font-family: B; src: url(b.woff) } }",
        Some(Arc::from("https://fonts.test/css/main.css")),
        Origin::Author,
        false,
    ))]);
    let faces = s.font_faces();
    assert_eq!(faces.len(), 1);
    assert_eq!(&*faces[0].sources[0].0, "https://fonts.test/css/a.woff2");
}

#[test]
fn hostile_document_shapes() {
    // Deep nesting through the DOM API and very wide sibling lists: the
    // traversal and the sibling index cache stay iterative and linear.
    let mut doc = Document::new();
    let html = doc.create_html_element("html", &[]);
    let root = doc.root();
    doc.append_child(root, html).unwrap();
    let mut parent = html;
    for i in 0..50_000 {
        let c = doc.create_html_element("div", &[("class", if i % 2 == 0 { "a" } else { "b" })]);
        doc.append_child(parent, c).unwrap();
        parent = c;
    }
    let leaf = doc.create_html_element("span", &[]);
    doc.append_child(parent, leaf).unwrap();
    let wide = doc.create_html_element("ul", &[]);
    doc.append_child(html, wide).unwrap();
    for _ in 0..20_000 {
        let li = doc.create_html_element("li", &[]);
        doc.append_child(wide, li).unwrap();
    }
    let mut stylist = Stylist::new(Device::default());
    stylist.set_author_sheets(vec![Arc::new(Stylesheet::parse(
        ".a .b .a .b div { --x: 1 } li:nth-child(odd) { --y: 1 } li:nth-last-of-type(3) { --z: 1 } \
         li:has(+ li) { --q: 1 } div:has(.nope) { --h: 1 } div:has(span) { --i: 1 } \
         :is(.nope div) { --j: 1 } .nope :where(div) { --k: 1 }",
        None,
        Origin::Author,
        false,
    ))]);
    let mut styles = StyleMap::new();
    let stats = stylist.restyle(&mut doc, &mut styles, &AhemFont);
    assert_eq!(
        (stats.elements_styled + stats.elements_reused) as usize,
        1 + 50_000 + 1 + 1 + 20_000
    );
}

/// A non-inherited value copied with `inherit` follows its source down a
/// chain of elements, though only the chain's first element was
/// invalidated (Cascade 4 §7.3.1).
#[test]
fn inherit_of_a_reset_property_follows_the_parent_down_a_chain() {
    let html = "<div id=a><div id=b><div id=c><i id=d></i></div></div><div id=e></div></div>";
    let mut p = Page::new(
        html,
        "#a { position: relative } #b, #c { position: relative; top: inherit } .on { top: 20px }",
    );
    let top = |p: &Page, id: &str| p.styles.get(p.id(id)).unwrap().box_.inset[0].clone();
    let before = top(&p, "c");
    p.set_class("a", "on");
    p.restyle();
    assert_ne!(top(&p, "b"), before);
    assert_eq!(top(&p, "c"), top(&p, "a"));
    assert!(p.styles.get(p.id("c")).unwrap().inherits_reset);
    assert!(!p.styles.get(p.id("e")).unwrap().inherits_reset);
}

/// `::first-letter`, `::first-line` and `::placeholder` styles shape the
/// boxes layout builds, so their appearing or disappearing rebuilds the
/// element's children (CSS Pseudo 4 §3, §4).
#[test]
fn first_letter_and_first_line_appearing_or_disappearing_mark_children_dirty() {
    let css = ".on p::first-letter { color: red } .on p::first-line { color: blue }";
    let mut p = Page::new(PAGE, css);
    let p1 = p.id("p1");
    clear_layout_bits(&mut p);
    p.set_class("main", "content on");
    p.restyle();
    let flags = p.doc.node(p1).flags;
    assert!(
        flags.contains(NodeFlags::LAYOUT_DIRTY | NodeFlags::CHILDREN_DIRTY),
        "{flags:?}"
    );
    clear_layout_bits(&mut p);
    p.set_class("main", "content");
    p.restyle();
    let flags = p.doc.node(p1).flags;
    assert!(
        flags.contains(NodeFlags::LAYOUT_DIRTY | NodeFlags::CHILDREN_DIRTY),
        "{flags:?}"
    );
}

/// An `auto` `align-self`/`justify-self` takes the parent's
/// `align-items`/`justify-items` (Box Alignment 3 §6.1, §6.2), so a change
/// of the parent's value restyles its children: both when they hold a
/// copy of the old value and when the parent's value was `normal` and
/// nothing was copied. Children with their own value, and children of a
/// parent whose other properties change, are not restyled.
#[test]
fn items_changes_reach_children_with_auto_self_alignment() {
    use ferrite_css::values::Align;
    let html = "<div id=p class=f><div id=a></div><div id=b class=own></div></div>";
    let css = ".f { display: flex } .own { align-self: start; justify-self: end } \
              .c { align-items: center; justify-items: center } \
              .e { align-items: flex-end; justify-items: start } \
              .bg { background: red }";
    let mut p = Page::new(html, css);
    let fg = |p: &Page, id: &str| p.styles.get(p.id(id)).unwrap().flex_grid.clone();
    // Normal to another value: nothing was copied before.
    assert_eq!(fg(&p, "a").align_self, Align::Auto);
    p.set_class("p", "f c");
    p.restyle();
    assert_eq!(fg(&p, "a").align_self, Align::Center);
    assert_eq!(fg(&p, "a").justify_self, Align::Center);
    // One value to another: the copy is replaced.
    p.set_class("p", "f e");
    p.restyle();
    assert_eq!(fg(&p, "a").align_self, Align::FlexEnd);
    assert_eq!(fg(&p, "a").justify_self, Align::Start);
    // Back to `normal`.
    p.set_class("p", "f");
    p.restyle();
    assert_eq!(fg(&p, "a").align_self, Align::Auto);
    assert_eq!(fg(&p, "a").justify_self, Align::Auto);
    // The child with its own values keeps them throughout.
    assert_eq!(fg(&p, "b").align_self, Align::Start);
    assert_eq!(fg(&p, "b").justify_self, Align::End);
    // A parent change that is not the items does not restyle children.
    p.set_class("p", "f bg");
    let stats = p.restyle();
    assert_eq!(stats.elements_styled + stats.elements_reused, 1);
}
