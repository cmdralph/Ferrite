//! The round-trip rule: parsing `css_text()` of a declaration block gives
//! the same declarations with the same winners.

use std::collections::BTreeMap;

use super::*;
use crate::properties::longhands::to_physical;
use crate::values::{Direction, WritingMode};

fn cx() -> ParserContext {
    ParserContext::default()
}

/// A context with a base URL: relative `url()`s must still read back as
/// the author wrote them.
fn cx_with_base() -> ParserContext {
    ParserContext {
        base_url: Some(Arc::from("https://h/p/")),
        ..ParserContext::default()
    }
}

/// How an entry's value is compared: its text, or for a longhand that has
/// no text of its own the shorthand declaration that set it.
fn value_key(e: &Entry) -> String {
    match (&e.stored, &e.source) {
        (Stored::Pending | Stored::Opaque, Some(s)) if e.text.is_empty() => {
            match &e.name {
                // A reset to the initial value reads the same either way.
                Name::Longhand(l)
                    if matches!(e.stored, Stored::Opaque)
                        && s.text == super::initial::initial_text(*l) =>
                {
                    s.text.clone()
                }
                _ => format!("{}:{}", prop_name(s.shorthand), s.text),
            }
        }
        _ => e.text.to_string(),
    }
}

fn prop_name(id: PropId) -> &'static str {
    match id {
        PropId::Shorthand(sh) => sh.name(),
        PropId::All => "all",
        PropId::Longhand(l) => l.name(),
    }
}

/// The declarations that take effect: per name and per physical slot (in
/// every writing mode and direction) the winning value, importance first,
/// then declaration order.
fn winners(d: &StyleDeclaration) -> BTreeMap<String, String> {
    let mut best: BTreeMap<String, ((bool, usize), String)> = BTreeMap::new();
    let mut put = |key: String, rank: (bool, usize), value: String| {
        if best.get(&key).is_none_or(|(r, _)| rank > *r) {
            best.insert(key, (rank, value));
        }
    };
    let modes = [
        WritingMode::HorizontalTb,
        WritingMode::VerticalRl,
        WritingMode::VerticalLr,
    ];
    for (idx, e) in d.entries.iter().enumerate() {
        let rank = (e.important, idx);
        let own = format!("{}|{}", value_key(e), e.important);
        match &e.name {
            Name::Custom(n) => put(format!("custom {n}"), rank, own),
            Name::Longhand(l) => {
                put(format!("name {}", l.name()), rank, own.clone());
                for wm in modes {
                    for dir in [Direction::Ltr, Direction::Rtl] {
                        let slot = to_physical(*l, wm, dir);
                        let value = if slot == *l {
                            own.clone()
                        } else {
                            format!("{}={own}", l.name())
                        };
                        put(format!("{wm:?} {dir:?} {}", slot.name()), rank, value);
                    }
                }
            }
        }
    }
    best.into_iter().map(|(k, (_, v))| (k, v)).collect()
}

fn check(css: &str, cx: &ParserContext) -> Result<(), String> {
    let a = StyleDeclaration::parse(css, cx);
    let text = a.css_text();
    let b = StyleDeclaration::parse(&text, cx);
    let (wa, wb) = (winners(&a), winners(&b));
    if wa != wb {
        let diff: Vec<String> = wa
            .iter()
            .filter(|(k, v)| wb.get(*k) != Some(v))
            .map(|(k, v)| format!("{k}: {v} -> {:?}", wb.get(k)))
            .chain(
                wb.keys()
                    .filter(|k| !wa.contains_key(*k))
                    .map(|k| format!("{k}: only after")),
            )
            .take(6)
            .collect();
        return Err(format!(
            "round trip changed {css:?}\ntext: {text:?}\n{}",
            diff.join("\n")
        ));
    }
    if b.css_text() != text {
        return Err(format!("css_text is not stable for {css:?}: {text:?}"));
    }
    Ok(())
}

/// Every shorthand composer, `var()`, importance mixes, custom properties
/// with odd names and values, and logical/physical pairs.
const TABLE: &[&str] = &[
    // Box shorthands.
    "margin: 1px 2px 3px 4px",
    "margin: 1px 2px",
    "margin-top: 1px; margin-right: 1px; margin-bottom: 1px; margin-left: 1px",
    "padding: 0 1px; padding-left: 2px",
    "inset: 1px 2px; top: auto",
    "margin-block: 1px 2px; margin-inline: 3px",
    "padding-block: 1px; padding-inline: 2px 3px",
    "inset-block: 1px; inset-inline: 2px",
    "scroll-margin: 1px 2px; scroll-padding: 3px 4px 5px",
    "border-width: 1px 2px; border-style: solid dashed; border-color: red blue green",
    "border-block-width: 1px; border-inline-style: dotted; border-block-color: red",
    // Borders.
    "border: 1px solid red",
    "border: 3px solid red",
    "border: 3px",
    "border: solid",
    "border: none",
    "border-top: 2px dashed blue; border-left: 1px solid",
    "border-right: thick double; border-bottom: thin",
    "border: 1px solid red; border-top-color: blue",
    "border-block-start: 1px solid red; border-inline-end: 2px dotted",
    "border-block: 1px solid red",
    "border-inline: 2px dashed blue",
    "border-radius: 1px 2px 3px 4px / 5px 6px",
    "border-radius: 4px",
    "border-image: url(a.png) 10 / 5px / 2px round",
    "border-image: linear-gradient(red, blue) 30 stretch",
    "outline: 3px dashed",
    "outline: 2px solid blue",
    "outline-offset: 2px",
    // Backgrounds.
    "background: url(a.png) no-repeat red",
    "background: url(a.png) center / cover no-repeat, linear-gradient(red, blue) padding-box content-box, white",
    "background: red",
    "background: none",
    "background-position: right 10px bottom, center",
    "background-image: none; background-color: blue",
    "background: url(a.png); background-image: none",
    // Fonts and text.
    "font: bold 12px/1.4 serif",
    "font: italic small-caps 700 condensed 14px Arial, sans-serif",
    "font: 12px serif; font-stretch: 80%",
    "font: 12px \"Default Sans\", serif",
    "font-family: \"BlinkMacSystemFont\", \"-apple-system\"",
    "font-variant: small-caps tabular-nums",
    "font-variant: normal; font-variant-caps: all-small-caps",
    "font-synthesis: weight style",
    "font-synthesis: none",
    "list-style: square",
    "list-style: inside url(a.png) square",
    "list-style: none",
    "overflow: hidden auto",
    "overflow-x: hidden; overflow-y: hidden",
    "text-decoration: underline dotted red",
    "text-decoration: underline overline 2px",
    "text-emphasis: filled red",
    "-webkit-text-stroke: 2px red",
    "white-space: pre-wrap",
    "white-space: break-spaces; text-wrap-mode: nowrap",
    "white-space: preserve nowrap",
    "white-space: nowrap; text-wrap: balance",
    "text-wrap: balance; white-space: nowrap",
    "text-wrap: balance; text-wrap: pretty",
    "text-wrap: pretty",
    // Flex, grid, alignment.
    "flex: 1",
    "flex: 2 3 10%",
    "flex: auto",
    "flex-flow: column wrap",
    "gap: 1px 2px",
    "place-content: center start",
    "place-items: center",
    "place-self: end",
    "grid-template: \"a b\" 1fr \"c d\" 2fr / 1fr 2fr",
    "grid-template-columns: repeat(2, 1fr); grid-template-rows: auto auto; grid-template-areas: \"a b\" \"c d\"",
    "grid-template: 100px 1fr / 50px 1fr auto",
    "grid-template-columns: [full] 100px [main] 1fr [end]",
    "grid: auto-flow dense 40px / 1fr",
    "grid: 100px 300px / auto-flow 200px",
    "grid: \"a b\" \"c d\"",
    "grid-row: 1 / span 2",
    "grid-column: span-start / auto",
    "grid-column: --main / auto",
    "grid-area: a / b / c / d",
    "grid-area: a",
    "grid-area: 1 / 2",
    // Multi-column, transitions, animations, misc.
    "columns: 2 100px",
    "column-rule: 3px dotted red",
    "transition: opacity 1s, transform 2s ease-in 1s",
    "animation: a 1s, b 2s infinite",
    "animation: spin 2s linear infinite alternate both paused",
    "container: sidebar / inline-size",
    "mask: url(a.png) no-repeat",
    "mask-border: url(a.png) 10",
    "contain-intrinsic-size: auto 300px",
    "contain-intrinsic-size: 100px 200px",
    "overscroll-behavior: contain none",
    "all: initial",
    "all: initial; color: red",
    "all: unset !important",
    // Numbers, urls and calc.
    "width: 33.3%; left: 100.1px; top: 300.7px",
    "z-index: 2147483647",
    "rotate: atan2(1em, 10px)",
    "border-top-left-radius: calc(infinity * 1em)",
    "background-image: url(a.png)",
    "clip-path: url(#c)",
    "margin-left: calc(1px + 2%)",
    // var().
    "padding: var(--p)",
    "padding: var(--p); padding-top: 0",
    "margin-left: 1px; margin: var(--m)",
    "border: var(--b); border-top: 1px solid red",
    "background: var(--bg); background-image: none",
    "text-wrap: balance; white-space: nowrap; color: var(--c)",
    "color: var(--c); width: calc( var(--w)  + 1px ) ; margin: var(--m) 0",
    "margin: var(--m); margin-top: var(--t)",
    "font: var(--f); font-size: 10px",
    "all: var(--x)",
    "all: var(--x); color: red",
    "font-variant: var(--v); font-variant-caps: normal",
    // Importance mixes.
    "margin: 1px !important; margin-top: 2px",
    "margin: 1px; margin-top: 2px !important",
    "margin-top: 1px !important; margin-right: 1px !important; margin-bottom: 1px; margin-left: 1px",
    "border: 1px solid red !important; border-top-width: 2px",
    "padding: var(--p) !important; padding-top: 0",
    "color: red !important; color: blue",
    "color: red; color: blue !important",
    // Logical and physical pairs.
    "margin-left: 1px; margin-inline-start: 2px",
    "margin-left: 1px; margin-inline-start: 2px; margin-left: 3px",
    "margin-top: 1px; margin-right: 1px; margin-bottom: 1px; margin-inline-start: 9px; margin-left: 1px",
    "padding-inline-end: 1px; padding-right: 2px; padding-inline-end: 3px",
    "inset-inline-start: 1px; left: 2px; inset-inline-start: 3px; right: 4px",
    "border-left-width: 1px; border-inline-start-width: 2px; border-left-style: solid",
    "border-top-left-radius: 1px; border-start-start-radius: 2px; border-top-left-radius: 3px",
    "width: 1px; inline-size: 2px; width: 3px",
    "min-height: 1px; min-block-size: 2px; min-height: 3px",
    "overflow-x: hidden; overflow-inline: scroll; overflow-x: auto",
    "margin-inline: 1px; margin-left: 2px; margin-right: 3px",
    // Custom properties with odd names and values.
    "--spacing-0\\.5: 2px; color: red",
    "--a\\ b: 1",
    "--\\31 23: x",
    "--: 1",
    "--é: 1",
    "--x: 'a'; --y: \"b\"; --z: url(a.png)",
    "--json: '{\"a\":1}'",
    "--n: 1.50; --e: 1e3",
    "--a: a  b",
    "--c: a /* c */ b",
    "--empty:;",
    "--braces: {a: b}; --list: 1px, 2px",
    "--A: 1; --a: 2",
    "--x: 1 !important; --y: 2",
    "--x: var(--y, fallback); color: var(--x)",
    // Values that rely on the end of the input to be closed.
    "--x: \"abc",
    "--x: (a",
    "--x: url(a",
    "--x: a\\",
    "--x: a /* c",
    "--x: {a: b",
    "color: red; --x: f(1, 2",
    // Relative URLs, in values and in custom properties.
    "background: url(a.png) no-repeat; --u: url(b.png)",
    "background-image: url(\"a b.png\"), linear-gradient(red, blue)",
    "list-style: url(i.png) inside; cursor: url(c.cur), auto",
    "border-image: url(b.png) 30 round",
    "content: url(x.svg); mask: url(m.svg#id) no-repeat",
    // Resolved by the author's own parser after other declarations.
    "rotate: atan2(1em, 10px); opacity: cos(atan2(1em, 2px))",
    "border-top-left-radius: calc(infinity * 1em)",
    "flex: 1 1 content; place-self: center end",
    // Keyword colors read back as the keyword, other forms as rgb().
    "color: Red; background-color: #00F; border-color: TRANSPARENT CurrentColor ButtonFace rgb(1 2 3)",
    "color: -WebKit-Link; caret-color: CanvasText; accent-color: Teal; outline: 1px dotted RebeccaPurple",
    "border: 2px SOLID Red; border-left-color: #fff; text-decoration: underline Wavy Blue",
    "background: url(a.png) Red, linear-gradient(to right, Red, Transparent 30%, #00f, hsl(0 0% 0%)), Lime",
    "box-shadow: 1px 2px 3px Gray, inset 0 0 1px #000, 0 0 Currentcolor; text-shadow: 1px 1px White",
    "color: light-dark(Red, #00f); background-color: color-mix(in srgb, Red 30%, currentcolor)",
    "background: radial-gradient(circle, Red, Blue), conic-gradient(from 10deg, Lime, Teal)",
    "color: Red !important; color: blue; border: 1px solid GREEN; border-top-color: Black",
    "color: var(--c); border-color: Red; background: var(--b) Red",
    "border-image: none; border-inline-start: 1px solid red; border: var(--b)",
];

#[test]
fn css_text_parses_back_to_the_same_declarations() {
    for cx in [cx(), cx_with_base()] {
        let failures: Vec<String> = TABLE
            .iter()
            .filter_map(|css| check(css, &cx).err())
            .collect();
        assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    }
}

/// The one documented exception to the rule: a longhand removed from a
/// shorthand that holds a `var()` has no text of its own. The text keeps the
/// shorthand, so the longhands that remain keep their share of the `var()`,
/// and rolls the removed one back with `revert-layer` (the style attribute
/// is a cascade layer of its own). Parsing that text shows the
/// `revert-layer` declaration where the removed longhand read `""`.
#[test]
fn removing_a_longhand_of_a_pending_shorthand_keeps_the_others() {
    let c = cx();
    let mut d = StyleDeclaration::parse("margin: var(--m); color: red", &c);
    assert!(d.remove_property("margin-top"));
    let text = d.css_text();
    assert_eq!(
        text,
        "margin: var(--m); margin-top: revert-layer; color: red;"
    );
    assert_eq!(d.property_value("margin-top"), "");
    assert_eq!(d.property_value("margin-right"), "");
    assert_eq!(d.len(), 4);
    let back = StyleDeclaration::parse(&text, &c);
    assert_eq!(back.property_value("margin-top"), "revert-layer");
    assert_eq!(back.css_text(), text);
}

#[test]
fn removed_longhands_of_a_pending_shorthand_inherit_its_importance() {
    let c = cx();
    let mut d = StyleDeclaration::parse("padding: var(--p) !important", &c);
    assert!(d.remove_property("padding-top"));
    assert!(d.remove_property("padding-left"));
    assert_eq!(
        d.css_text(),
        "padding: var(--p) !important; padding-top: revert-layer !important; \
         padding-left: revert-layer !important;"
    );
}

#[test]
fn set_property_states_round_trip() {
    let c = cx();
    let mut d = StyleDeclaration::parse("margin-left: 1px; margin-inline-start: 2px", &c);
    d.set_property("margin-left", "3px", false, &c);
    let b = StyleDeclaration::parse(&d.css_text(), &c);
    assert_eq!(winners(&d), winners(&b), "{}", d.css_text());
    let mut d = StyleDeclaration::parse("margin-left: 1px; margin: var(--m)", &c);
    d.set_property("margin-left", "5px", false, &c);
    let b = StyleDeclaration::parse(&d.css_text(), &c);
    assert_eq!(winners(&d), winners(&b), "{}", d.css_text());
    let mut d = StyleDeclaration::parse("--x: 1", &c);
    d.set_property("--x: 1; color", "red", false, &c);
    d.set_property("--size-1.5", "6px", false, &c);
    let b = StyleDeclaration::parse(&d.css_text(), &c);
    assert_eq!(winners(&d), winners(&b), "{}", d.css_text());
}
