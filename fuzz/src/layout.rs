//! Harness for flex and grid layout through the whole rendering pipeline:
//! a byte-driven generator writes an HTML document with inline styles and
//! a style sheet biased to CSS Flexbox 1 and CSS Grid 2 (flex/grid
//! nesting, `order`, `repeat()` counts from 1 to a million, spans, named
//! lines and areas, `subgrid`, `minmax()`/`fit-content()`, min/max sizes,
//! percentages, gaps, alignment), mixed with the Milestone 3 effects
//! (sticky, `clip-path`, `border-image`, isolation and blend modes) and
//! CSS 2.1 blocks, floats, tables and positioning. The document goes
//! through `parse_document` → `Stylist::restyle` → `LayoutTree::layout` →
//! `build_display_list` → the software compositor, then once more after a
//! viewport change (incremental restyle and relayout).
//!
//! Beyond "no panic, no hang, bounded memory" (libFuzzer's `-timeout` and
//! `-rss_limit_mb`; the brief's budget is 2 s per input uninstrumented, and
//! the regression replay holds `slow/` inputs to it), it checks that
//! layout geometry is finite: every fragment's rects, baselines and glyph
//! positions, the content size, and the display list (`validate()`:
//! balanced pushes and pops, finite geometry).

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::Arc;

use ferrite_compositor::FrameParams;
use ferrite_compositor::software;
use ferrite_css::properties::Origin;
use ferrite_css::{Device, StyleMap, Stylesheet, Stylist};
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Color, Rect, Size};
use ferrite_html::{ParseOptions, parse_document};
use ferrite_layout::fragment::{BoxFragment, Fragment};
use ferrite_layout::{ImageResources, LayoutContext, LayoutTree};
use ferrite_paint::{PaintContext, build_display_list};

use crate::reader::ByteReader;

/// Elements the generator creates (`#text` children come from [`TEXTS`]).
const TAGS: &[&str] = &[
    "div", "div", "div", "span", "p", "section", "ul", "li", "table", "tr", "td", "b", "img",
    "button", "input", "br", "h1",
];
const CLASSES: &[&str] = &["", "f", "g", "s", "a b", "i", "c", "f g"];
const TEXTS: &[&str] = &[
    "x",
    "xx xx",
    "x x x x x x x x",
    " ",
    "\u{5d0}\u{5d1} x",
    "xxxxxxxxxxxxxxxxxxxx",
    "x\u{00ad}x",
];
/// Selectors for sheet rules (`::before`/`::after` create boxes in flex
/// and grid containers too).
const SELECTORS: &[&str] = &[
    "div",
    ".f",
    ".g",
    ".s",
    ".a",
    ".i",
    ".c",
    ".f > *",
    ".g > *",
    ".g > :nth-child(2n)",
    ".f > :first-child",
    ".g::before",
    ".f::after",
    "li::marker",
    "p::first-letter",
    "p::first-line",
    "span",
    "td",
    "body",
    ":root",
];

/// Numbers substituted for `{n}` (integers and integer-valued) and `{f}`.
const INTS: &[&str] = &[
    "0",
    "1",
    "2",
    "3",
    "4",
    "7",
    "10",
    "100",
    "1000",
    "100000",
    "1000000",
    "-1",
    "-3",
    "2147483647",
    "-2147483648",
    "1e9",
];
const FLOATS: &[&str] = &[
    "0", "1", "0.5", "2", "10", "33.3", "50", "100", "1e9", "1e30", "-5", "1e-7", "3.4e38", "200",
];
/// Units for `{l}` lengths and `{p}` length-percentages.
const UNITS: &[&str] = &["px", "px", "px", "%", "em", "vw", "rem", "ch"];

/// Properties and value templates. `{n}` is an integer from [`INTS`],
/// `{f}` a number from [`FLOATS`], `{l}` a length or percentage.
const PROPS: &[(&str, &[&str])] = &[
    (
        "display",
        &[
            "flex",
            "grid",
            "inline-flex",
            "inline-grid",
            "block",
            "inline",
            "inline-block",
            "contents",
            "none",
            "flow-root",
            "table",
            "table-cell",
            "list-item",
            "flex",
            "grid",
        ],
    ),
    (
        "flex-direction",
        &["row", "row-reverse", "column", "column-reverse"],
    ),
    ("flex-wrap", &["wrap", "nowrap", "wrap-reverse"]),
    (
        "flex-flow",
        &["column wrap", "row-reverse wrap-reverse", "column-reverse"],
    ),
    (
        "flex",
        &[
            "1",
            "auto",
            "none",
            "{f}",
            "{f} {f} {l}",
            "0 0 {l}",
            "1 1 0%",
            "{f} {f} content",
            "1 1 calc({l} + {l})",
            "0 1 max-content",
        ],
    ),
    (
        "flex-basis",
        &["{l}", "auto", "content", "min-content", "fit-content"],
    ),
    ("flex-grow", &["{f}"]),
    ("flex-shrink", &["{f}"]),
    ("order", &["{n}"]),
    (
        "justify-content",
        &[
            "center",
            "space-between",
            "space-around",
            "space-evenly",
            "flex-end",
            "end",
            "stretch",
            "safe center",
            "unsafe end",
            "left",
            "right",
            "normal",
        ],
    ),
    (
        "align-items",
        &[
            "center",
            "baseline",
            "last baseline",
            "stretch",
            "flex-start",
            "end",
            "self-end",
            "safe end",
            "normal",
        ],
    ),
    (
        "align-self",
        &[
            "auto",
            "center",
            "baseline",
            "stretch",
            "end",
            "last baseline",
            "unsafe center",
        ],
    ),
    (
        "align-content",
        &[
            "center",
            "space-between",
            "space-around",
            "space-evenly",
            "stretch",
            "end",
            "baseline",
            "normal",
        ],
    ),
    (
        "justify-items",
        &[
            "center",
            "start",
            "end",
            "stretch",
            "baseline",
            "legacy right",
            "self-end",
        ],
    ),
    (
        "justify-self",
        &[
            "center",
            "start",
            "end",
            "stretch",
            "auto",
            "left",
            "safe right",
        ],
    ),
    ("place-content", &["center", "end space-between", "stretch"]),
    ("place-items", &["center", "end start", "baseline"]),
    ("gap", &["{l}", "{l} {l}", "normal", "calc({l} - {l})"]),
    ("row-gap", &["{l}", "normal"]),
    ("column-gap", &["{l}", "normal"]),
    (
        "grid-template-columns",
        &[
            "repeat({n}, 1fr)",
            "repeat({n}, {l})",
            "repeat(auto-fill, minmax({l}, 1fr))",
            "repeat(auto-fit, {l})",
            "repeat(auto-fill, {l} [x] {l})",
            "subgrid",
            "subgrid [a] [b] repeat({n}, [c])",
            "subgrid repeat(auto-fill, [x])",
            "[a] {l} [b] auto [c]",
            "minmax(min-content, max-content) {f}fr",
            "fit-content({l}) 1fr",
            "{f}fr {f}fr",
            "repeat({n}, [a] minmax(0, {f}fr) [b])",
            "none",
            "auto auto auto",
            "max-content min-content",
            "{l} repeat(auto-fill, {l}) {l}",
        ],
    ),
    (
        "grid-template-rows",
        &[
            "repeat({n}, {l})",
            "repeat({n}, auto)",
            "subgrid",
            "repeat(auto-fill, {l})",
            "{l} 1fr",
            "minmax({l}, {f}fr)",
            "auto",
            "masonry",
        ],
    ),
    (
        "grid-template-areas",
        &[
            "'a b' 'c d'",
            "'a a' 'a a'",
            "'. a' 'b .'",
            "'a b c d e f g h'",
            "'a' 'b' 'a'",
        ],
    ),
    (
        "grid-template",
        &[
            "'a b' {l} 'c d' auto / 1fr {l}",
            "none",
            "subgrid / subgrid",
        ],
    ),
    (
        "grid-auto-flow",
        &["row", "column", "dense", "row dense", "column dense"],
    ),
    (
        "grid-auto-rows",
        &[
            "auto",
            "{l}",
            "minmax(0, 1fr)",
            "min-content",
            "{l} {l}",
            "max-content",
        ],
    ),
    (
        "grid-auto-columns",
        &[
            "auto",
            "{l}",
            "minmax({l}, auto)",
            "1fr",
            "fit-content({l})",
        ],
    ),
    (
        "grid-row",
        &[
            "span {n}",
            "{n} / {n}",
            "{n}",
            "a",
            "a / b",
            "auto",
            "span a {n}",
            "1 / -1",
            "{n} / span {n}",
            "c {n} / x",
        ],
    ),
    (
        "grid-column",
        &[
            "span {n}",
            "{n} / {n}",
            "{n}",
            "b",
            "1 / -1",
            "-{n}",
            "span {n} / {n}",
            "x 2",
            "a / span b",
        ],
    ),
    (
        "grid-area",
        &["a", "b", "{n} / {n} / {n} / {n}", "auto", "d"],
    ),
    (
        "width",
        &[
            "{l}",
            "auto",
            "min-content",
            "max-content",
            "fit-content",
            "fit-content({l})",
            "calc({l} + {l})",
            "stretch",
        ],
    ),
    (
        "height",
        &[
            "{l}",
            "auto",
            "min-content",
            "max-content",
            "calc(100% - {l})",
        ],
    ),
    ("min-width", &["{l}", "auto", "min-content", "0"]),
    ("max-width", &["{l}", "none", "max-content"]),
    ("min-height", &["{l}", "auto", "min-content"]),
    ("max-height", &["{l}", "none"]),
    ("margin", &["{l}", "auto", "{l} auto", "-{l}"]),
    ("padding", &["{l}", "{l} {l}"]),
    ("border", &["{l} solid", "1px dashed red", "medium double"]),
    ("box-sizing", &["border-box", "content-box"]),
    ("aspect-ratio", &["1", "16 / 9", "{f}", "auto 2"]),
    (
        "position",
        &["relative", "absolute", "fixed", "sticky", "static"],
    ),
    ("top", &["{l}", "auto"]),
    ("left", &["{l}", "auto"]),
    ("right", &["{l}"]),
    ("bottom", &["{l}"]),
    ("inset", &["0", "{l}"]),
    ("float", &["left", "right", "none"]),
    ("clear", &["both", "left"]),
    ("overflow", &["hidden", "auto", "scroll", "visible", "clip"]),
    ("direction", &["rtl", "ltr"]),
    ("writing-mode", &["vertical-rl", "horizontal-tb"]),
    ("font-size", &["{l}", "0", "10px"]),
    ("line-height", &["{f}", "{l}", "normal"]),
    (
        "white-space",
        &["nowrap", "pre", "pre-wrap", "break-spaces", "normal"],
    ),
    ("text-align", &["center", "right", "justify", "end"]),
    ("visibility", &["collapse", "hidden", "visible"]),
    (
        "clip-path",
        &[
            "circle({l})",
            "ellipse({l} {l} at {l} {l})",
            "inset({l} round {l})",
            "polygon({l} {l}, {l} {l}, {l} {l})",
            "polygon(evenodd, 0 0, {l} 0, 0 {l}, {l} {l})",
            "path('M0 0 L {f} {f} Q 1 1 {f} 0 Z')",
            "border-box",
            "none",
        ],
    ),
    (
        "border-image",
        &[
            "linear-gradient(red, blue) {n} / {l} round",
            "linear-gradient(red, blue) {n} fill / {l} / {l} space",
            "repeating-linear-gradient(red, blue {l}) {n}% / {f} repeat",
        ],
    ),
    ("isolation", &["isolate", "auto"]),
    (
        "mix-blend-mode",
        &["multiply", "screen", "difference", "luminosity", "normal"],
    ),
    ("opacity", &["{f}", "0.5"]),
    (
        "transform",
        &[
            "translate({l}, {l})",
            "rotate({f}deg)",
            "scale({f})",
            "skew({f}deg)",
            "matrix(1, 0, 0, 1, {f}, {f})",
        ],
    ),
    (
        "filter",
        &["blur({l})", "drop-shadow({l} {l} {l} red)", "opacity(0.5)"],
    ),
    (
        "background",
        &["red", "linear-gradient(red, blue)", "rgba(0,0,255,.5)"],
    ),
    ("box-shadow", &["{l} {l} {l} red", "inset 0 0 {l} blue"]),
    ("content", &["'x'", "counter(c)", "none", "''"]),
    ("list-style", &["inside", "square outside"]),
    ("table-layout", &["fixed", "auto"]),
    ("vertical-align", &["middle", "baseline", "{l}", "top"]),
    ("contain", &["size", "layout", "paint", "strict"]),
    ("columns", &["2", "{l} 3"]),
];

/// Bound on generated elements, so inputs stay fast to lay out.
const MAX_ELEMENTS: usize = 160;
/// Bound on declarations per element and per sheet rule.
const MAX_DECLS: usize = 8;
/// Bound on the copies of a leaf the "many items" op creates.
const MAX_COPIES: usize = 2000;

/// Viewports (CSS px) the first flag bits choose from; the compositor
/// renders at most the first 256×192 px of each.
const VIEWPORTS: &[(f32, f32)] = &[(200.0, 150.0), (800.0, 600.0), (0.0, 0.0), (1.0, 10000.0)];

fn value(r: &mut ByteReader<'_>, template: &str) -> String {
    let mut out = String::with_capacity(template.len() + 8);
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '{' {
            let kind = chars.next();
            let _ = chars.next(); // '}'
            match kind {
                Some('n') => out.push_str(r.pick(INTS).copied().unwrap_or("0")),
                Some('f') => out.push_str(r.pick(FLOATS).copied().unwrap_or("0")),
                _ => {
                    out.push_str(r.pick(FLOATS).copied().unwrap_or("0"));
                    out.push_str(r.pick(UNITS).copied().unwrap_or("px"));
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn declarations(r: &mut ByteReader<'_>, out: &mut String) {
    let n = r.below(MAX_DECLS + 1);
    for _ in 0..n {
        let Some(&(name, values)) = r.pick(PROPS) else {
            return;
        };
        let template = r.pick(values).copied().unwrap_or("");
        let v = value(r, template);
        let _ = write!(out, "{name}:{v};");
    }
}

fn escape_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;")
}

/// The generated document and author sheet for an input (for the
/// `layout_doc` example, which prints and times them).
pub fn document(data: &[u8]) -> (String, String) {
    let mut r = ByteReader::new(data);
    let _flags = r.u8();
    generate(&mut r)
}

/// Writes the document and the author sheet from the input.
fn generate(r: &mut ByteReader<'_>) -> (String, String) {
    let mut body = String::new();
    let mut sheet = String::new();
    let mut open: Vec<&str> = Vec::new();
    let mut elements = 0usize;
    while !r.is_empty() && elements < MAX_ELEMENTS {
        match r.u8() % 10 {
            0..=3 => {
                let tag = r.pick(TAGS).copied().unwrap_or("div");
                let class = r.pick(CLASSES).copied().unwrap_or("");
                let mut style = String::new();
                declarations(r, &mut style);
                elements += 1;
                let _ = write!(
                    body,
                    "<{tag} class=\"{class}\" style=\"{}\">",
                    escape_attr(&style)
                );
                if matches!(tag, "img" | "input" | "br") {
                    continue;
                }
                open.push(tag);
            }
            4 | 5 => {
                if let Some(tag) = open.pop() {
                    let _ = write!(body, "</{tag}>");
                }
            }
            6 => body.push_str(r.pick(TEXTS).copied().unwrap_or("x")),
            7 => {
                let selector = r.pick(SELECTORS).copied().unwrap_or("div");
                let _ = write!(sheet, "{selector}{{");
                declarations(r, &mut sheet);
                sheet.push('}');
            }
            8 => {
                // Many copies of one leaf: flex lines and grid auto-placement
                // at scale.
                let copies = (usize::from(r.u8()) * 8).min(MAX_COPIES);
                let mut style = String::new();
                declarations(r, &mut style);
                let leaf = format!("<i style=\"{}\">x</i>", escape_attr(&style));
                for _ in 0..copies {
                    body.push_str(&leaf);
                }
                elements += 1;
            }
            _ => {
                // A raw fragment for parser and error-recovery coverage.
                let raw = r.string(24);
                let _ = write!(body, "<div style=\"{}\">", escape_attr(&raw));
                open.push("div");
                elements += 1;
            }
        }
    }
    (format!("<body>{body}"), sheet)
}

fn finite_rect(r: Rect) -> bool {
    r.origin.x.is_finite()
        && r.origin.y.is_finite()
        && r.size.width.is_finite()
        && r.size.height.is_finite()
}

/// Asserts that every fragment under `b` has finite geometry. Iterative:
/// fragment trees can be as deep as the box tree.
fn check_fragments(root: &Arc<BoxFragment>) {
    let mut stack: Vec<Fragment> = vec![Fragment::Box(root.clone())];
    let mut seen = 0usize;
    while let Some(f) = stack.pop() {
        seen += 1;
        assert!(seen < 50_000_000, "fragment tree too large");
        assert!(finite_rect(f.rect()), "non-finite fragment rect {f:?}");
        match f {
            Fragment::Box(b) => {
                assert!(
                    finite_rect(b.scrollable_overflow),
                    "non-finite scrollable overflow {:?}",
                    b.scrollable_overflow
                );
                assert!(b.baseline.is_none_or(f32::is_finite), "non-finite baseline");
                for side in [b.border, b.padding, b.margin] {
                    assert!(
                        side.top.is_finite()
                            && side.right.is_finite()
                            && side.bottom.is_finite()
                            && side.left.is_finite(),
                        "non-finite box edges {side:?}"
                    );
                }
                stack.extend(b.children.iter().cloned());
            }
            Fragment::Line(l) => {
                assert!(l.baseline.is_finite(), "non-finite line baseline");
                stack.extend(l.children.iter().cloned());
            }
            Fragment::Text(t) => {
                assert!(t.baseline.is_finite(), "non-finite text baseline");
                for run in &t.runs {
                    assert!(run.size.is_finite(), "non-finite font size");
                    for g in &run.glyphs {
                        assert!(
                            g.x.is_finite() && g.y.is_finite(),
                            "non-finite glyph position"
                        );
                    }
                }
            }
        }
    }
}

/// Lays out, checks, paints and rasterizes one state of the document.
fn pass(doc: &mut ferrite_dom::Document, styles: &StyleMap, tree: &mut LayoutTree, viewport: Size) {
    let images = ImageResources::default();
    let ctx = LayoutContext {
        styles,
        text: &AhemFont,
        images: &images,
        viewport,
    };
    tree.layout(doc, &ctx);
    let content = tree.content_size();
    assert!(
        content.width.is_finite() && content.height.is_finite(),
        "non-finite content size {content:?}"
    );
    if let Some(root) = &tree.fragments().root {
        check_fragments(root);
    }
    let decoded = BTreeMap::new();
    let offsets = HashMap::new();
    let visible = Rect::new(0.0, 0.0, viewport.width.max(1.0), viewport.height.max(1.0));
    let list = build_display_list(&PaintContext {
        doc,
        styles,
        layout: tree,
        images: &decoded,
        resources: &images,
        scroll_offsets: &offsets,
        visible,
    });
    if let Err(e) = list.validate() {
        panic!("invalid display list: {e}");
    }
    // The software compositor: at most 256×192 CSS px at scale 1.
    let params = FrameParams {
        viewport: Rect::new(
            0.0,
            0.0,
            viewport.width.clamp(1.0, 256.0),
            viewport.height.clamp(1.0, 192.0),
        ),
        scale: 1.0,
        clear_color: Color::WHITE,
    };
    let _ = software::render(&list, &params, Arc::new(AhemFont));
}

/// `layout_flex_grid`. Input: byte 0 flags (bit 0 a quirks-mode document,
/// bits 1–2 the first viewport from [`VIEWPORTS`], bits 3–4 the second),
/// then generator operations until the input ends (each a byte `% 10`):
///
/// - 0–3: open an element: tag ([`TAGS`]), class ([`CLASSES`]), up to
///   [`MAX_DECLS`] declarations (property index into [`PROPS`], template
///   index, then one byte per `{n}`/`{f}`/`{l}` placeholder);
/// - 4–5: close the innermost open element;
/// - 6: a text node ([`TEXTS`]);
/// - 7: a style sheet rule ([`SELECTORS`] and declarations);
/// - 8: `8 × byte` (≤ [`MAX_COPIES`]) copies of a styled leaf;
/// - 9: an element whose `style` attribute is a raw string (≤ 24 bytes).
pub fn flex_grid(data: &[u8]) {
    let mut r = ByteReader::new(data);
    let flags = r.u8();
    let quirks = flags & 1 != 0;
    let first = VIEWPORTS
        .get(usize::from((flags >> 1) & 3))
        .copied()
        .unwrap_or((800.0, 600.0));
    let second = VIEWPORTS
        .get(usize::from((flags >> 3) & 3))
        .copied()
        .unwrap_or((800.0, 600.0));
    let (body, sheet_text) = generate(&mut r);
    let html = if quirks {
        body
    } else {
        format!("<!DOCTYPE html>{body}")
    };
    let mut doc = parse_document(&html, &ParseOptions { scripting: false });
    let sheet = Arc::new(Stylesheet::parse(&sheet_text, None, Origin::Author, quirks));
    let device = |(w, h): (f32, f32)| Device {
        viewport: Size::new(w, h),
        ..Device::default()
    };
    let mut stylist = Stylist::new(device(first));
    stylist.set_author_sheets(vec![sheet]);
    let mut styles = StyleMap::new();
    stylist.restyle(&mut doc, &mut styles, &AhemFont);
    let mut tree = LayoutTree::new();
    pass(&mut doc, &styles, &mut tree, Size::new(first.0, first.1));
    if second != first {
        stylist.set_device(device(second));
        stylist.restyle(&mut doc, &mut styles, &AhemFont);
        pass(&mut doc, &styles, &mut tree, Size::new(second.0, second.1));
    }
}
