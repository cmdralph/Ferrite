//! Cascade ordering (CSS Cascade 5 §6), tested through the debug API
//! [`Stylist::applicable_declarations`] with custom properties, whose
//! declarations the cascade builds itself (independent of property
//! parsing).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use ferrite_css::cascade::{STYLE_ATTRIBUTE_LAYER, UNLAYERED};
use ferrite_css::properties::{CssWideKeyword, Origin, PropertyDeclaration};
use ferrite_css::syntax::serialize_component_values;
use ferrite_css::{CascadeEntry, DeclarationSource, Device, PseudoElement, Stylesheet, Stylist};
use ferrite_dom::{Document, NodeId};
use ferrite_gfx::Size;
use ferrite_html::{ParseOptions, parse_document};

const HTML: &str = r#"<!DOCTYPE html><html><body>
<div id=x class="c d">
  <p id=y class=c>text</p>
</div>
<div id=styled class=c style="--a: attr; --b: attr-imp !important; --c: attr"></div>
</body></html>"#;

fn author(css: &str) -> Arc<Stylesheet> {
    Arc::new(Stylesheet::parse(
        css,
        Some(Arc::from("https://example.test/main.css")),
        Origin::Author,
        false,
    ))
}

struct Fixture {
    doc: Document,
    stylist: Stylist,
}

impl Fixture {
    fn new(css: &str) -> Self {
        let doc = parse_document(HTML, &ParseOptions::default());
        let mut stylist = Stylist::new(Device::default());
        stylist.set_author_sheets(vec![author(css)]);
        Self { doc, stylist }
    }

    fn node(&self, id: &str) -> NodeId {
        self.doc.get_element_by_id(self.doc.root(), id).unwrap()
    }

    fn entries(&mut self, id: &str) -> Vec<CascadeEntry> {
        let n = self.node(id);
        self.stylist.applicable_declarations(&self.doc, n, None)
    }

    /// The cascaded value of custom property `name`: the last declaration
    /// in ascending priority order.
    fn winner(&mut self, id: &str, name: &str) -> Option<String> {
        self.entries(id)
            .iter()
            .rev()
            .find_map(|e| value_of(&e.declaration, name))
    }

    fn values(&mut self, id: &str, name: &str) -> Vec<String> {
        self.entries(id)
            .iter()
            .filter_map(|e| value_of(&e.declaration, name))
            .collect()
    }
}

fn value_of(d: &PropertyDeclaration, name: &str) -> Option<String> {
    match d {
        PropertyDeclaration::Custom {
            name: n,
            value,
            keyword,
        } if &**n == name => Some(match (value, keyword) {
            (Some(v), _) => serialize_component_values(v),
            (None, Some(k)) => format!("{k:?}"),
            (None, None) => String::new(),
        }),
        _ => None,
    }
}

#[test]
fn specificity_then_order_of_appearance() {
    let mut f = Fixture::new(
        "#x { --a: id } .c { --a: class } div { --a: type }
         .c { --b: first } .d { --b: second }
         div.c { --e: 1 } .c.d { --e: 2 } :where(#x) { --e: 3 }",
    );
    assert_eq!(f.winner("x", "--a").as_deref(), Some("id"));
    assert_eq!(f.values("x", "--a"), vec!["type", "class", "id"]);
    assert_eq!(f.winner("x", "--b").as_deref(), Some("second"));
    assert_eq!(f.winner("x", "--e").as_deref(), Some("2"));

    // Several selectors of one list match: the rule applies once, with the
    // most specific matching selector's specificity (Selectors 4 §15).
    let mut g = Fixture::new("div, #x.c, .c { --m: 1 } #x { --m: 2 }");
    let e: Vec<CascadeEntry> = g
        .entries("x")
        .into_iter()
        .filter(|e| value_of(&e.declaration, "--m").is_some())
        .collect();
    assert_eq!(e.len(), 2);
    assert_eq!(e[1].specificity, ferrite_css::Specificity::new(1, 1, 0));
    assert_eq!(g.winner("x", "--m").as_deref(), Some("1"));
}

#[test]
fn importance() {
    let mut f = Fixture::new(
        "div { --a: important !important } #x { --a: id } #x { --b: 1 !important } #x { --b: 2 !important }",
    );
    assert_eq!(f.winner("x", "--a").as_deref(), Some("important"));
    assert_eq!(f.winner("x", "--b").as_deref(), Some("2"));
    let e = f.entries("x");
    let last = e.last().unwrap();
    assert!(last.important);
    assert!(matches!(&last.source, DeclarationSource::Rule { selector, .. } if selector == "#x"));
}

#[test]
fn layers_normal_and_important() {
    let mut f = Fixture::new(
        "@layer base, theme;
         @layer theme { #x { --a: theme } }
         @layer base { #x { --a: base } }
         div { --a: unlayered }
         @layer base { div { --i: base !important } }
         @layer theme { div { --i: theme !important } }
         div { --i: unlayered !important }
         @layer theme { #x { --n: theme } }
         @layer base { #x { --n: base } }",
    );
    // Unlayered beats every layer for normal declarations, regardless of specificity.
    assert_eq!(f.winner("x", "--a").as_deref(), Some("unlayered"));
    // Later layers beat earlier ones (order of first declaration).
    assert_eq!(f.winner("x", "--n").as_deref(), Some("theme"));
    // Important: reversed. The first layer wins, unlayered loses.
    assert_eq!(f.winner("x", "--i").as_deref(), Some("base"));
    assert_eq!(f.values("x", "--i"), vec!["unlayered", "theme", "base"]);
    let layers: Vec<u32> = f.entries("x").iter().map(|e| e.layer).collect();
    assert!(layers.contains(&UNLAYERED));
}

#[test]
fn nested_and_anonymous_layers() {
    let mut f = Fixture::new(
        "@layer a { #x { --v: a } @layer b { #x { --v: a.b } } }
         @layer a.c { #x { --w: a.c } }
         @layer a { #x { --w: a } }
         @layer { #x { --z: anon1 } }
         @layer { #x { --z: anon2 } }
         @layer a.b { #x { --z: ab } }",
    );
    // A layer's own rules come after its sublayers.
    assert_eq!(f.winner("x", "--v").as_deref(), Some("a"));
    assert_eq!(f.winner("x", "--w").as_deref(), Some("a"));
    // Anonymous layers are distinct and ordered by appearance; a.b was
    // declared before them.
    assert_eq!(f.values("x", "--z"), vec!["ab", "anon1", "anon2"]);
}

#[test]
fn layer_in_false_media_is_not_declared() {
    let mut f = Fixture::new(
        "@media print { @layer late {} }
         @layer early { #x { --a: early } }
         @layer late { #x { --a: late } }",
    );
    // `late` is first declared after `early` (the print one does not count).
    assert_eq!(f.winner("x", "--a").as_deref(), Some("late"));
    let mut g = Fixture::new(
        "@media screen { @layer late {} }
         @layer early { #x { --a: early } }
         @layer late { #x { --a: late } }",
    );
    assert_eq!(g.winner("x", "--a").as_deref(), Some("early"));
}

#[test]
fn style_attribute() {
    let mut f = Fixture::new(
        "#styled { --a: rule !important } #styled#styled#styled { --b: rule !important; --c: rule }
         @layer l { #styled { --c: layered !important } }",
    );
    // An important rule beats a normal style attribute declaration.
    assert_eq!(f.winner("styled", "--a").as_deref(), Some("rule"));
    // An important style attribute declaration beats important rules.
    assert_eq!(f.winner("styled", "--b").as_deref(), Some("attr-imp"));
    // A normal style attribute declaration beats normal rules of any specificity,
    // but not important layered ones.
    assert_eq!(f.winner("styled", "--c").as_deref(), Some("layered"));
    let e = f.entries("styled");
    let attr: Vec<&CascadeEntry> = e
        .iter()
        .filter(|e| e.source == DeclarationSource::StyleAttribute)
        .collect();
    assert_eq!(attr.len(), 3);
    assert!(
        attr.iter()
            .all(|e| e.layer == STYLE_ATTRIBUTE_LAYER && e.origin == Origin::Author)
    );
}

#[test]
fn origins() {
    let mut f = Fixture::new("#x { --a: author; --b: author !important }");
    let user = Arc::new(Stylesheet::parse(
        "div { --a: user; --b: user !important; --c: user }",
        None,
        Origin::User,
        false,
    ));
    f.stylist.set_user_sheets(vec![user]);
    assert_eq!(f.winner("x", "--a").as_deref(), Some("author"));
    assert_eq!(f.winner("x", "--b").as_deref(), Some("user"));
    assert_eq!(f.winner("x", "--c").as_deref(), Some("user"));
    let e = f.entries("x");
    // The UA sheet's own declarations for `div` (`display`, `unicode-bidi`)
    // come first: normal UA declarations have the lowest priority.
    let custom = |e: &&CascadeEntry| matches!(e.declaration, PropertyDeclaration::Custom { .. });
    assert!(
        e.iter()
            .take_while(|e| !custom(e))
            .all(|e| e.origin == Origin::UserAgent && !e.important)
    );
    let origins: Vec<(Origin, bool)> = e
        .iter()
        .filter(custom)
        .map(|e| (e.origin, e.important))
        .collect();
    // Ascending: normal user, normal author, important author, important user.
    assert_eq!(
        origins,
        vec![
            (Origin::User, false),
            (Origin::User, false),
            (Origin::Author, false),
            (Origin::Author, true),
            (Origin::User, true),
        ]
    );
}

#[test]
fn media_and_supports() {
    let mut f = Fixture::new(
        "@media (min-width: 1000px) { #x { --a: wide } }
         @media (max-width: 999px) { #x { --a: narrow } }
         @media print { #x { --b: print } }
         @supports (--x: 1) { #x { --s: yes } }
         @supports not (--x: 1) { #x { --s: no } }
         @supports selector(:has(a)) { #x { --t: has } }",
    );
    assert_eq!(f.winner("x", "--a").as_deref(), Some("wide"));
    assert_eq!(f.winner("x", "--b"), None);
    assert_eq!(f.winner("x", "--s").as_deref(), Some("yes"));
    assert_eq!(f.winner("x", "--t").as_deref(), Some("has"));
    f.stylist.set_device(Device {
        viewport: Size::new(500.0, 800.0),
        ..Device::default()
    });
    assert_eq!(f.winner("x", "--a").as_deref(), Some("narrow"));
}

#[test]
fn nesting() {
    let mut f = Fixture::new(
        ".c { --a: parent; & { --a: amp } }
         .d { --b: 1; #y & { --b: never } --b: 2 }
         div { .c { --c: nested } }
         #x { &.d { --d: compound } > p { --e: child } }
         .c, .d { @media screen { --f: media } }",
    );
    assert_eq!(f.winner("x", "--a").as_deref(), Some("amp"));
    // The nested declarations rule (`--b: 2`) comes after the nested rule.
    assert_eq!(f.winner("x", "--b").as_deref(), Some("2"));
    assert_eq!(f.winner("y", "--c").as_deref(), Some("nested"));
    assert_eq!(f.winner("x", "--c"), None);
    assert_eq!(f.winner("x", "--d").as_deref(), Some("compound"));
    assert_eq!(f.winner("y", "--e").as_deref(), Some("child"));
    assert_eq!(f.winner("x", "--f").as_deref(), Some("media"));
    assert_eq!(f.winner("y", "--f").as_deref(), Some("media"));
}

#[test]
fn imports_with_layers_and_cycles() {
    let main = author(
        "@import url(a.css) layer(lib);
         @import 'missing.css' layer(missing);
         #x { --a: main }
         div { --b: main }",
    );
    assert_eq!(
        main.import_urls(),
        vec![
            Arc::from("https://example.test/a.css"),
            Arc::from("https://example.test/missing.css")
        ]
    );
    let a = Arc::new(Stylesheet::parse(
        "@import 'b.css'; #x#x { --a: imported; --b: imported } @layer missing { #x { --m: 1 } }",
        Some(Arc::from("https://example.test/a.css")),
        Origin::Author,
        false,
    ));
    let b = Arc::new(Stylesheet::parse(
        "@import 'a.css'; #x { --c: b }",
        Some(Arc::from("https://example.test/b.css")),
        Origin::Author,
        false,
    ));
    let doc = parse_document(HTML, &ParseOptions::default());
    let x = doc.get_element_by_id(doc.root(), "x").unwrap();
    let mut s = Stylist::new(Device::default());
    s.set_author_sheets(vec![main]);
    s.provide_import("https://example.test/a.css", a);
    s.provide_import("https://example.test/b.css", b);
    let e = s.applicable_declarations(&doc, x, None);
    let win = |name: &str| e.iter().rev().find_map(|e| value_of(&e.declaration, name));
    // The import is layered: unlayered main rules beat it despite specificity.
    assert_eq!(win("--a").as_deref(), Some("main"));
    assert_eq!(win("--b").as_deref(), Some("main"));
    // b.css (imported by a.css) is spliced; its import of a.css is a cycle.
    assert_eq!(win("--c").as_deref(), Some("b"));
    assert_eq!(
        e.iter()
            .filter(|e| value_of(&e.declaration, "--c").is_some())
            .count(),
        1
    );
    assert_eq!(win("--m").as_deref(), Some("1"));
}

#[test]
fn pseudo_element_rules() {
    let mut f = Fixture::new(
        "#x::before { --a: before } #x::after { --a: after } #x { --a: element } #x:visited { --a: visited }",
    );
    assert_eq!(f.winner("x", "--a").as_deref(), Some("element"));
    let x = f.node("x");
    let before = f
        .stylist
        .applicable_declarations(&f.doc, x, Some(PseudoElement::Before));
    assert_eq!(before.len(), 1);
    assert_eq!(
        value_of(&before[0].declaration, "--a").as_deref(),
        Some("before")
    );
    // `::marker` only has the UA sheet's `::marker` rule (CSS Lists 3
    // §3.1), whose selector matches every element's marker.
    let marker = f
        .stylist
        .applicable_declarations(&f.doc, x, Some(PseudoElement::Marker));
    assert!(!marker.is_empty());
    assert!(marker.iter().all(|e| e.origin == Origin::UserAgent
        && matches!(&e.source, DeclarationSource::Rule { selector, .. } if selector.ends_with("::marker"))));
    assert!(
        marker
            .iter()
            .all(|e| value_of(&e.declaration, "--a").is_none())
    );
}

#[test]
fn css_wide_keywords_in_custom_properties() {
    let mut f = Fixture::new("#x { --a: revert-layer; --b: INHERIT; --c: initial x }");
    let e = f.entries("x");
    let kw = |name: &str| {
        e.iter().find_map(|e| match &e.declaration {
            PropertyDeclaration::Custom {
                name: n, keyword, ..
            } if &**n == name => Some(*keyword),
            _ => None,
        })
    };
    assert_eq!(kw("--a"), Some(Some(CssWideKeyword::RevertLayer)));
    assert_eq!(kw("--b"), Some(Some(CssWideKeyword::Inherit)));
    assert_eq!(kw("--c"), Some(None));
}

#[test]
fn hostile_sheets_do_not_panic() {
    let doc = parse_document(HTML, &ParseOptions::default());
    let x = doc.get_element_by_id(doc.root(), "x").unwrap();
    for css in [
        "@layer ".repeat(10_000),
        format!("{}#x{{--a:1}}", "@media all{".repeat(1000)),
        format!("{}--a: 1", ".c{".repeat(1000)),
        format!("{} {{--a: 1}}", ":is(".repeat(500)),
        ":not(".repeat(5000),
        "@import url(x) layer(".repeat(1000),
        format!("{} {{ --a: 1 }}", "a ".repeat(100_000)),
        format!("{} {{ --a: 1 }}", ".c".repeat(100_000)),
        format!("{} {{ --a: 1 }}", "*, ".repeat(100_000)),
    ] {
        let mut s = Stylist::new(Device::default());
        s.set_author_sheets(vec![author(&css)]);
        let _ = s.applicable_declarations(&doc, x, None);
    }
}

/// Families that could go quadratic in the rule tree, cascade build or
/// matching: time at n and 4n, expect roughly linear growth.
#[test]
fn hostile_sheets_scale_linearly() {
    use std::time::Instant;
    let doc = parse_document(HTML, &ParseOptions::default());
    let x = doc.get_element_by_id(doc.root(), "x").unwrap();
    type Family = (&'static str, fn(usize) -> String);
    let families: [Family; 6] = [
        ("layer names", |n| {
            let names: Vec<String> = (0..n).map(|i| format!("l{i}")).collect();
            format!("@layer {}; #x {{ --a: 1 }}", names.join(", "))
        }),
        ("nested layers", |n| {
            let mut s = String::new();
            for i in 0..n {
                s.push_str(&format!("@layer a{} {{ #x {{ --a: {i} }} }}", i % 50));
            }
            s
        }),
        ("selector list", |n| {
            format!("{} {{ --a: 1 }}", vec!["#x.c"; n].join(", "))
        }),
        ("many rules", |n| ".c { --a: 1 }\n".repeat(n)),
        ("media rules", |n| {
            "@media screen and (min-width: 1px) { .c { --a: 1 } }\n".repeat(n)
        }),
        ("classes", |n| {
            (0..n).map(|i| format!(".k{i} .c {{ --a: 1 }}\n")).collect()
        }),
    ];
    for (name, make) in families {
        // Best of three, so a busy machine does not fail the ratio.
        let time = |css: &str| {
            (0..3)
                .map(|_| {
                    let t = Instant::now();
                    let mut s = Stylist::new(Device::default());
                    s.set_author_sheets(vec![author(css)]);
                    let _ = s.applicable_declarations(&doc, x, None);
                    t.elapsed().as_secs_f64()
                })
                .fold(f64::MAX, f64::min)
        };
        let n = 5_000;
        let small = time(&make(n)).max(1e-4);
        let big = time(&make(4 * n));
        assert!(
            big / small < 12.0,
            "{name}: n={n} took {small:.4}s, 4n took {big:.4}s"
        );
    }
}

#[test]
fn unsupported_features_are_reported_to_compat() {
    use ferrite_gfx::compat::{CompatArea, CompatLog};
    let log = CompatLog::new();
    log.scope(None, || {
        let _ = Stylesheet::parse(
            "a:-moz-focusring { --a: 1 }
             input::file-selector-button { --a: 1 }
             @container (min-width: 1px) { a { --a: 1 } }
             @keyframes spin { from { --a: 1 } }
             @frobnicate {}
             @media (min-frobs: 3) { a { --a: 1 } }
             a { colr: red }",
            None,
            Origin::Author,
            false,
        );
    });
    let features: Vec<String> = log
        .entries()
        .iter()
        .filter(|e| e.area == CompatArea::Css)
        .map(|e| e.feature.to_string())
        .collect();
    for want in [
        ":-moz-focusring",
        "::file-selector-button",
        "@container",
        "@keyframes",
        "@frobnicate",
        "media feature min-frobs",
        "property colr",
    ] {
        assert!(
            features.iter().any(|f| f == want),
            "{want} missing from {features:?}"
        );
    }
}
