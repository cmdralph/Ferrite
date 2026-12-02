//! Invalidation oracle: after a DOM mutation and the matching
//! `Stylist::invalidate_*` call, every element whose cascade (matched
//! declarations) changed must be marked `STYLE_DIRTY`. Mutations are
//! random (deterministic seed) over a document and a stylesheet that
//! exercise every dependency kind: ids, classes, attributes, state,
//! structural pseudo-classes, sibling combinators, `:has()`, `:lang()`,
//! `:dir()` and form pseudo-classes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use ferrite_css::properties::Origin;
use ferrite_css::{CascadeEntry, Device, StyleMap, Stylesheet, Stylist};
use ferrite_dom::{Atom, Document, ElementState, NodeFlags, NodeId, atoms};
use ferrite_gfx::test_font::AhemFont;
use ferrite_html::{ParseOptions, parse_document};

const CSS: &str = r#"
.a { --r: 1 } .a .b { --r: 2 } .a > .b { --r: 3 } .a + .b { --r: 4 } .a ~ .c { --r: 5 }
#main .x { --r: 6 } #side { --r: 7 } [data-x] .b { --r: 8 } [title=t] { --r: 9 } [data-x="1"] + * { --r: 10 }
:hover > .a { --r: 11 } .b:focus-within { --r: 12 } .c:active .x { --r: 13 } :target { --r: 14 }
li:first-child { --r: 15 } li:nth-child(2n of .a) { --r: 16 } li:last-child { --r: 17 } span:only-of-type { --r: 18 }
p:empty { --r: 19 } div:has(> .hot) { --r: 20 } .c:has(+ .a) { --r: 21 } section:has(.hot:hover) .b { --r: 22 }
:not(.a) > .b { --r: 23 } :is(.a, #side) .c { --r: 24 } :where(.x) ~ li { --r: 25 }
:lang(de) .a { --r: 26 } :dir(rtl) { --r: 27 } input:checked + label { --r: 28 } :disabled { --r: 29 }
fieldset:disabled .b { --r: 30 } a:link { --r: 31 } .x .y .z { --r: 32 } .y:nth-last-child(2) { --r: 33 }
.hot:focus { --r: 34 } div:has(~ .x) { --r: 35 } :root.x .b { --r: 36 } li:nth-of-type(odd) { --r: 37 }
"#;

const HTML: &str = r#"<!DOCTYPE html><html><body>
<div id=main class=a>
  <p class=b>one <span class=x>s</span></p>
  <p class="b c"></p>
  <ul><li class=a>1</li><li>2</li><li class=a>3</li><li class=y>4</li><li>5</li></ul>
  <section><div class=b><span class=hot>h</span></div><div class=c></div><div class=a><b class=y><i class=z>z</i></b></div></section>
</div>
<div id=other lang=de><p class=a>x</p><span class=b>y</span><span>z</span></div>
<form><fieldset><input type=checkbox><label class=b>l</label><input><a href=/x class=c>link</a></fieldset></form>
<div dir=rtl><p class=x>r</p><p class=b>q</p></div>
<div dir=auto class=c><p dir=foo class=x><bdi><span class=b></span></bdi></p></div>
</body></html>"#;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn elements(doc: &Document) -> Vec<NodeId> {
    doc.descendants(doc.root())
        .filter(|&n| doc.is_element(n))
        .collect()
}

fn snapshot(stylist: &mut Stylist, doc: &Document) -> Vec<(NodeId, Vec<CascadeEntry>)> {
    elements(doc)
        .into_iter()
        .map(|n| (n, stylist.applicable_declarations(doc, n, None)))
        .collect()
}

fn describe(doc: &Document, n: NodeId) -> String {
    let e = doc.element(n).unwrap();
    format!("<{} {:?}>", e.name.local, e.attrs)
}

fn set_attr(stylist: &mut Stylist, doc: &mut Document, e: NodeId, name: &str, value: Option<&str>) {
    let local = Atom::from(name);
    let old = doc.element(e).unwrap().get_attr(&local).map(str::to_owned);
    match value {
        Some(v) => {
            doc.element_mut(e).unwrap().set_attr(local.clone(), v);
        }
        None => {
            doc.element_mut(e).unwrap().remove_attr(&local);
        }
    }
    stylist.invalidate_attribute_change(doc, e, &local, old.as_deref(), value);
}

fn mutate(rng: &mut Rng, stylist: &mut Stylist, doc: &mut Document) -> String {
    let all = elements(doc);
    let e = all[rng.below(all.len())];
    match rng.below(8) {
        0 | 1 => {
            let classes = ["a", "b", "c", "x", "y", "z", "hot", ""];
            let v = format!(
                "{} {}",
                classes[rng.below(classes.len())],
                classes[rng.below(classes.len())]
            );
            set_attr(stylist, doc, e, "class", Some(v.trim()));
            format!("class={v:?} on {}", describe(doc, e))
        }
        2 => {
            let (name, values): (&str, &[Option<&str>]) = match rng.below(6) {
                0 => ("id", &[Some("main"), Some("side"), None]),
                1 => ("data-x", &[Some("1"), Some("2"), None]),
                2 => ("title", &[Some("t"), Some("u"), None]),
                3 => ("lang", &[Some("de"), Some("en"), None]),
                4 => ("dir", &[Some("rtl"), Some("ltr"), Some("auto"), None]),
                _ => ("disabled", &[Some(""), None]),
            };
            let v = values[rng.below(values.len())];
            set_attr(stylist, doc, e, name, v);
            format!("{name}={v:?} on {}", describe(doc, e))
        }
        3 => {
            let bits = [
                ElementState::HOVER,
                ElementState::FOCUS,
                ElementState::ACTIVE,
                ElementState::FOCUS_WITHIN,
                ElementState::TARGET,
                ElementState::CHECKED,
            ];
            let mut s = ElementState::default();
            for b in bits {
                if rng.below(3) == 0 {
                    s.insert(b);
                }
            }
            let old = doc.set_element_state(e, s).unwrap();
            stylist.invalidate_state_change(doc, e, old, s);
            format!("state {s:?} on {}", describe(doc, e))
        }
        4 | 5 => {
            // Insert a new element before a random child of `e`.
            let tags = ["li", "span", "p", "div", "b"];
            let classes = ["a", "b", "c", "x", "hot", ""];
            let tag = tags[rng.below(tags.len())];
            let class = classes[rng.below(classes.len())];
            let new = doc.create_html_element(tag, &[("class", class)]);
            let kids: Vec<NodeId> = doc.children(e).collect();
            let reference = if kids.is_empty() || rng.below(3) == 0 {
                None
            } else {
                Some(kids[rng.below(kids.len())])
            };
            if doc.insert_before(e, new, reference).is_err() {
                return "noop".into();
            }
            stylist.invalidate_children_change(doc, e);
            format!("insert <{tag} class={class}> into {}", describe(doc, e))
        }
        6 => {
            // Insert text: strong LTR, strong RTL or neutral (`:empty`,
            // `:dir()` of `dir=auto` ancestors and `bdi`).
            let texts = ["abc", "\u{5d0}\u{5d1}", "123", " "];
            let t = texts[rng.below(texts.len())];
            let text = doc.create_text(t);
            let kids: Vec<NodeId> = doc.children(e).collect();
            let reference = kids.first().copied().filter(|_| rng.below(2) == 0);
            if doc.insert_before(e, text, reference).is_err() {
                return "noop".into();
            }
            stylist.invalidate_children_change(doc, e);
            format!("insert text {t:?} into {}", describe(doc, e))
        }
        _ => {
            // Remove a random element (not html/body).
            let Some(parent) = doc.parent_element(e) else {
                return "noop".into();
            };
            if doc.is_html_element(e, &atoms::BODY) || doc.is_html_element(parent, &atoms::HTML) {
                return "noop".into();
            }
            let d = describe(doc, e);
            doc.detach(e);
            stylist.invalidate_children_change(doc, parent);
            format!("remove {d}")
        }
    }
}

#[test]
fn invalidation_covers_every_cascade_change() {
    let mut total = 0;
    // `FERRITE_INVALIDATION_SEEDS=<n>` runs more seeds (e.g. after changes).
    let seeds = std::env::var("FERRITE_INVALIDATION_SEEDS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(12);
    for seed in 1..=seeds {
        let seed = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        total += run_seed(seed, 300, false);
        // Quirks mode adds hints that depend on siblings (HTML §15.3.9).
        total += run_seed(seed, 100, true);
    }
    assert!(total > 1000, "only {total} cascade changes exercised");
}

/// Returns how many cascade changes were checked.
fn run_seed(seed: u64, steps: usize, quirks: bool) -> usize {
    let html = if quirks {
        HTML.trim_start_matches("<!DOCTYPE html>")
    } else {
        HTML
    };
    let mut doc = parse_document(html, &ParseOptions::default());
    assert_eq!(doc.quirks_mode() == ferrite_dom::QuirksMode::Quirks, quirks);
    let mut stylist = Stylist::new(Device::default());
    stylist.set_author_sheets(vec![Arc::new(Stylesheet::parse(
        CSS,
        None,
        Origin::Author,
        quirks,
    ))]);
    let mut styles = StyleMap::new();
    stylist.restyle(&mut doc, &mut styles, &AhemFont);
    let mut rng = Rng(seed | 1);
    let mut checked = 0usize;
    for step in 0..steps {
        let before = snapshot(&mut stylist, &doc);
        let what = mutate(&mut rng, &mut stylist, &mut doc);
        for (n, old) in &before {
            if !doc.is_connected(*n) {
                continue;
            }
            let new = stylist.applicable_declarations(&doc, *n, None);
            if &new != old {
                checked += 1;
                assert!(
                    doc.node(*n).flags.contains(NodeFlags::STYLE_DIRTY),
                    "seed {seed:#x} (quirks: {quirks}) step {step}: after {what}, {} changed cascade but was not invalidated",
                    describe(&doc, *n)
                );
            }
        }
        stylist.restyle(&mut doc, &mut styles, &AhemFont);
    }
    checked
}
