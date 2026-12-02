//! Hostile-input robustness of the HTML parser and the DOM: pathological
//! documents must parse in time and memory linear in their size, and DOM
//! operations on arbitrarily deep trees must not recurse.
//!
//! - [`hostile_inputs_scale_linearly`] parses every pathological family at
//!   two sizes (×4 apart) and checks the time ratio stays far below the 16×
//!   of quadratic growth. Sizes are small enough for debug builds.
//! - [`amplification_is_bounded`] checks, deterministically, that the
//!   parser's own copying (reconstruction of formatting elements, the
//!   adoption agency algorithm, `selectedcontent` clones) cannot turn a
//!   small input into a huge DOM.
//! - [`hostile_inputs_10mb`] (ignored; run it with `cargo test --release -p
//!   ferrite-html --test hostile_input -- --ignored --nocapture`) parses
//!   every family at about 10 MB, prints a table and checks the absolute
//!   time.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use ferrite_dom::{Document, NodeData, NodeId};
use ferrite_html::tokenizer::{MAX_RECORDED_ERRORS, Token, Tokenizer};
use ferrite_html::{MAX_TREE_DEPTH, ParseOptions, Parser, parse_document, serialize_children};

/// Size and shape of a parsed document.
#[derive(Debug, Default)]
struct DomSize {
    nodes: usize,
    /// Bytes of text, comment, doctype and attribute data.
    bytes: usize,
    /// Deepest ancestor chain (template contents count as one level).
    depth: usize,
}

fn dom_size(doc: &Document) -> DomSize {
    let mut size = DomSize::default();
    let mut stack = vec![(doc.root(), 0usize)];
    while let Some((n, depth)) = stack.pop() {
        size.nodes += 1;
        size.depth = size.depth.max(depth);
        match doc.data(n) {
            NodeData::Text(t) | NodeData::Comment(t) => size.bytes += t.len(),
            NodeData::ProcessingInstruction { target, data } => {
                size.bytes += target.len() + data.len();
            }
            NodeData::Doctype(d) => {
                size.bytes += d.name.len() + d.public_id.len() + d.system_id.len();
            }
            NodeData::Element(e) => {
                size.bytes += e
                    .attrs
                    .iter()
                    .map(|a| a.name.local.len() + a.value.len())
                    .sum::<usize>();
                if let Some(c) = e.template_contents {
                    stack.push((c, depth + 1));
                }
            }
            NodeData::Document | NodeData::DocumentFragment => {}
        }
        stack.extend(doc.children(n).map(|c| (c, depth + 1)));
    }
    size
}

fn parse(input: &str) -> Document {
    parse_document(input, &ParseOptions::default())
}

/// Best wall-clock time of `runs` parses of `input` (the best run is the
/// least disturbed by other load on the machine).
fn best_parse_time(input: &str, runs: usize) -> Duration {
    (0..runs)
        .map(|_| {
            let start = Instant::now();
            let doc = parse(input);
            let t = start.elapsed();
            drop(doc);
            t
        })
        .min()
        .unwrap_or_default()
}

/// A family of pathological inputs: `generate(n)` grows linearly in `n`.
struct Case {
    name: &'static str,
    generate: fn(usize) -> String,
}

fn distinct_formatting(count: usize) -> String {
    (0..count).map(|i| format!("<b id={i}>")).collect()
}

fn attribute_list(prefix: &str, n: usize) -> String {
    let mut s = String::new();
    for i in 0..n {
        let _ = write!(s, " {prefix}{i}");
    }
    s
}

fn cases() -> Vec<Case> {
    macro_rules! case {
        ($name:expr, |$n:ident| $body:expr) => {
            Case {
                name: $name,
                generate: |$n| $body,
            }
        };
    }
    vec![
        // Nesting at and beyond the depth limit.
        case!("100k nested div", |n| "<div>".repeat(n)),
        case!("nested div closed", |n| "<div>".repeat(n)
            + &"</div>".repeat(n)),
        case!("nested template", |n| "<template>".repeat(n)),
        case!("nested template text", |n| "<template>x".repeat(n)),
        case!("nested svg", |n| "<svg>".repeat(n)),
        case!("svg g nest", |n| "<svg>".to_string() + &"<g>".repeat(n)),
        case!("math mi nest", |n| "<math><mi>".repeat(n)),
        case!("svg foreignObject nest", |n| "<svg><foreignObject>"
            .repeat(n)),
        case!("svg desc div nest", |n| "<svg><desc><div>".repeat(n)),
        case!("table tr td nest", |n| "<table><tr><td>".repeat(n)),
        case!("deep form inputs", |n| {
            "<form>".to_string() + &"<div>".repeat(600) + &"<input>".repeat(n)
        }),
        // Formatting elements and the adoption agency algorithm.
        case!("b i unclosed", |n| "<b><i>".repeat(n)),
        case!("b* then </p>*", |n| "<b>".repeat(n) + &"</p>".repeat(n)),
        case!("b* then </b>*", |n| "<b>".repeat(n) + &"</b>".repeat(n)),
        case!("b div misnested", |n| "<b><div>".repeat(n)
            + &"</b>".repeat(n)),
        case!("b over 500 divs, </b>*", |n| {
            "<b>".to_string() + &"<div>".repeat(500) + &"</b>".repeat(n)
        }),
        case!("nested a", |n| "<a>".repeat(n)),
        case!("a div nested", |n| "<a><div>".repeat(n)),
        case!("a p misnested", |n| "<a><p>".repeat(n) + &"</a>".repeat(n)),
        case!("nobr text", |n| "<nobr>x".repeat(n)),
        case!("4 formatting + div adoption", |n| {
            "<b><i><u><s><div>".repeat(n) + &"</b></i></u></s>".repeat(n)
        }),
        case!("60 formatting, div </b>", |n| {
            distinct_formatting(60) + &"<div></b>".repeat(n)
        }),
        case!("64 formatting reopened per p", |n| {
            "<p>".to_string() + &distinct_formatting(64) + &"<p>x".repeat(n)
        }),
        case!("64 formatting reopened per button", |n| {
            "<p>".to_string() + &distinct_formatting(64) + &"<p><button>".repeat(n)
        }),
        case!("64 formatting reopened per p, deep stack", |n| {
            "<div>".repeat(440) + "<p>" + &distinct_formatting(64) + &"<p>x".repeat(n)
        }),
        case!("object markers", |n| "<object><b>".repeat(n)),
        case!("td markers", |n| "<table><tr><td><b>".repeat(n)),
        case!("captions", |n| "<table><caption><b>".repeat(n)),
        // Foster parenting.
        case!("table foster div", |n| "<table>".to_string()
            + &"<div>x".repeat(n)),
        case!("table foster text", |n| "<table>".to_string()
            + &"x<td>".repeat(n)),
        case!("table foster b", |n| "<table>".to_string()
            + &"<b>x".repeat(n)),
        case!("table text and end tags", |n| {
            "<table>".to_string() + &"x</b>".repeat(n)
        }),
        case!("tables in tables", |n| "<table>".repeat(n)),
        case!("foster-parented text at depth", |n| {
            "<div>".repeat(500) + "<table>" + &"x<!---->".repeat(n)
        }),
        // Stray end tags scanning a deep stack.
        case!("end tags, empty stack", |n| "</x>".repeat(n)),
        case!("end tags over 500 spans", |n| {
            "<span>".repeat(500) + &"</x>".repeat(n)
        }),
        case!("end tags over 500 b", |n| "<b>".repeat(500)
            + &"</x>".repeat(n)),
        case!("end tags, name below a special", |n| {
            "<x><div>".to_string() + &"<span>".repeat(500) + &"</x>".repeat(n)
        }),
        case!("end tags in deep svg", |n| {
            "<svg>".to_string() + &"<g>".repeat(500) + &"</x>".repeat(n)
        }),
        case!("</p> storm", |n| "</p>".repeat(n)),
        case!("template open/close at depth", |n| {
            "<div>".repeat(500) + &"<template></template>".repeat(n)
        }),
        case!("form open/close at depth", |n| {
            "<div>".repeat(500) + &"<form><b></form>".repeat(n)
        }),
        case!("table open/close at depth", |n| {
            "<div>".repeat(500) + &"<table></table>".repeat(n)
        }),
        // Lists, implied end tags, select.
        case!("li storm", |n| "<li>".repeat(n)),
        case!("li div storm", |n| "<li><div>".repeat(n)),
        case!("dd dt storm", |n| "<dd><dt>".repeat(n)),
        case!("p storm", |n| "<p>".repeat(n)),
        case!("h1 storm", |n| "<h1>".repeat(n)),
        case!("button storm", |n| "<button>".repeat(n)),
        case!("ruby storm", |n| "<ruby><rb><rt><rp><rtc>".repeat(n)),
        case!("select options", |n| {
            "<select>".to_string() + &"<option>x".repeat(n)
        }),
        case!("select selected options", |n| {
            "<select><button><selectedcontent></selectedcontent></button>".to_string()
                + &"<option selected>x".repeat(n)
        }),
        case!("nested select", |n| "<select><option>".repeat(n)),
        case!("many selectedcontent", |n| {
            "<select><button>".to_string()
                + &"<selectedcontent></selectedcontent>".repeat(n)
                + "</button><option>"
                + &"<i>x</i>".repeat(n)
        }),
        // Huge tokens and attribute lists.
        case!("many attributes", |n| format!(
            "<div{}>",
            attribute_list("a", n)
        )),
        case!("duplicate attributes", |n| {
            "<div".to_string() + &" a".repeat(n) + ">"
        }),
        case!("html attributes merged", |n| {
            format!(
                "<html{}><body><html{}><body{}>",
                attribute_list("a", n),
                attribute_list("b", n),
                attribute_list("c", n)
            )
        }),
        case!("many html start tags, one attribute each", |n| {
            let mut s = String::from("<body>");
            for i in 0..n {
                let _ = write!(s, "<html a{i}><body b{i}>");
            }
            s
        }),
        case!("huge attribute value", |n| format!(
            "<div title=\"{}\">",
            "x".repeat(n)
        )),
        case!("huge comment", |n| format!("<!--{}-->", "x".repeat(n))),
        case!("huge comment of dashes", |n| format!(
            "<!--{}-->",
            "-".repeat(n)
        )),
        case!("huge doctype name", |n| format!(
            "<!DOCTYPE {}>",
            "x".repeat(n)
        )),
        case!("huge doctype public id", |n| {
            format!("<!DOCTYPE html PUBLIC \"{}\">", "x".repeat(n))
        }),
        case!("huge processing instruction", |n| format!(
            "<?x {}?>",
            "?".repeat(n)
        )),
        case!("huge cdata", |n| format!(
            "<svg><![CDATA[{}]]>",
            "]".repeat(n)
        )),
        // Character references and special characters.
        case!("named reference prefixes", |n| "&noti".repeat(n)),
        case!("long named reference prefixes", |n| {
            "&CounterClockwiseContourIntegra".repeat(n)
        }),
        case!("ampersands", |n| "&".repeat(n)),
        case!("huge numeric references", |n| {
            "&#x1111111111111111111;".repeat(n)
        }),
        case!("text", |n| "x".repeat(n)),
        case!("NUL characters", |n| "\0".repeat(n)),
        case!("less-than signs", |n| "<".repeat(n)),
        case!("carriage returns", |n| "\r".repeat(n)),
        case!("control characters", |n| "\u{1}".repeat(n)),
        // Raw text elements.
        case!("script escapes", |n| format!(
            "<script>{}</script>",
            "<!--<script>".repeat(n)
        )),
        case!("script near-end-tags", |n| format!(
            "<script>{}</script>",
            "</scrip".repeat(n)
        )),
        case!("textarea near-end-tags", |n| format!(
            "<textarea>{}",
            "</textare".repeat(n)
        )),
        case!("plaintext", |n| format!("<plaintext>{}", "<a>".repeat(n))),
        // Other insertion modes.
        case!("frameset storm", |n| "<frameset>".repeat(n)),
        case!("frameset text", |n| "<frameset>".to_string()
            + &"x ".repeat(n)),
        case!("head elements", |n| {
            "<head>".to_string() + &"<meta><link>".repeat(n)
        }),
        case!("after body content", |n| {
            "</body></html>".to_string() + &"<div>x".repeat(n)
        }),
    ]
}

/// The unit count that makes `case` generate about `bytes` bytes.
fn units_for(case: &Case, bytes: usize) -> usize {
    let probe = 4096;
    let fixed = (case.generate)(0).len();
    let per_unit = ((case.generate)(probe).len().saturating_sub(fixed) / probe).max(1);
    (bytes.saturating_sub(fixed) / per_unit).max(1)
}

/// Time `case` at `n` and `4n` units; returns the best (t(n), t(4n)).
/// The measurements alternate, so both sizes see the same machine load.
fn growth(case: &Case, n: usize, runs: usize) -> (Duration, Duration) {
    let small = (case.generate)(n);
    let large = (case.generate)(4 * n);
    let mut best = (Duration::MAX, Duration::MAX);
    for _ in 0..runs {
        best.0 = best.0.min(best_parse_time(&small, 1));
        best.1 = best.1.min(best_parse_time(&large, 1));
    }
    best
}

/// Whether going from `n` to `4n` looks linear: well below the 16× of
/// quadratic growth (some slack for cache effects and machine noise).
/// Times under a few milliseconds are dominated by noise, so they pass.
fn looks_linear(t1: Duration, t4: Duration) -> bool {
    t4 < Duration::from_millis(5) || t4.as_secs_f64() < 10.0 * t1.as_secs_f64().max(1e-4)
}

#[test]
fn hostile_inputs_scale_linearly() {
    let mut failures = Vec::new();
    for case in cases() {
        let n = units_for(&case, 48 * 1024);
        // A loaded machine can disturb many measurements in a row, so a
        // case only fails if every attempt (with more and more runs) looks
        // superlinear; a genuinely quadratic case fails them all.
        let mut last = (Duration::ZERO, Duration::ZERO);
        let linear = [3, 5, 7, 9].into_iter().any(|runs| {
            last = growth(&case, n, runs);
            looks_linear(last.0, last.1)
        });
        if !linear {
            let (t1, t4) = last;
            failures.push(format!(
                "{}: {:?} at n={n}, {:?} at 4n (x{:.1})",
                case.name,
                t1,
                t4,
                t4.as_secs_f64() / t1.as_secs_f64().max(1e-9)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "superlinear growth:\n{}",
        failures.join("\n")
    );
}

#[test]
fn hostile_inputs_keep_tree_invariants() {
    for case in cases() {
        let input = (case.generate)(units_for(&case, 32 * 1024));
        let doc = parse(&input);
        let size = dom_size(&doc);
        // Document, html, body, the depth limit, one unpushed leaf, and the
        // template contents levels counted by `dom_size`.
        assert!(
            size.depth <= 2 * MAX_TREE_DEPTH + 8,
            "{}: depth {}",
            case.name,
            size.depth
        );
        // The result always serializes (iteratively) and re-parses.
        let html = serialize_children(&doc, doc.root());
        let _ = parse(&html);
    }
}

/// The parser's own copying is bounded by its clone budget (see
/// `TreeBuilder::spend_clone_budget`): the DOM stays within a small
/// multiple of the input plus a fixed allowance.
#[test]
fn amplification_is_bounded() {
    const ALLOWANCE_NODES: usize = 300_000;
    const ALLOWANCE_BYTES: usize = 24 << 20;
    let big = "a".repeat(100_000);
    let inputs: Vec<(&str, String)> = vec![
        (
            "64 distinct formatting elements reopened per <p>x",
            "<p>".to_string() + &distinct_formatting(64) + &"<p>x".repeat(100_000),
        ),
        (
            "100 KB attributes reopened per <p>x",
            format!("<p><b title={big}><b title={big}x><b title={big}y>") + &"<p>x".repeat(20_000),
        ),
        (
            "100 KB attribute copied by the adoption agency per </b>",
            format!("<b title={big}>") + &"<div></b>".repeat(20_000),
        ),
        (
            "many selectedcontent elements mirroring a big option",
            "<select><button>".to_string()
                + &"<selectedcontent></selectedcontent>".repeat(5_000)
                + "</button><option>"
                + &"<i>x</i>".repeat(5_000),
        ),
        (
            "big option text mirrored many times",
            "<select><button>".to_string()
                + &"<selectedcontent></selectedcontent>".repeat(5_000)
                + "</button><option>"
                + &big,
        ),
    ];
    for (name, input) in inputs {
        let doc = parse(&input);
        let size = dom_size(&doc);
        assert!(
            size.nodes <= 2 * input.len() + ALLOWANCE_NODES,
            "{name}: {} nodes for {} input bytes",
            size.nodes,
            input.len()
        );
        assert!(
            size.bytes <= 300 * input.len() + ALLOWANCE_BYTES,
            "{name}: {} DOM bytes for {} input bytes",
            size.bytes,
            input.len()
        );
    }
    // Ordinary misnesting is untouched by the budget: every paragraph
    // reopens the formatting elements, attributes included.
    let doc = parse(&("<p><b class=x><i title=y>".to_string() + &"<p>z".repeat(1_000)));
    let html = serialize_children(&doc, doc.body().unwrap());
    assert_eq!(
        html.matches("<p><b class=\"x\"><i title=\"y\">z</i></b></p>")
            .count(),
        1_000
    );
}

/// Parse errors are recorded up to a bound, however many the input has.
#[test]
fn recorded_errors_are_bounded() {
    let input = "\0\u{1}<a a a>".repeat(200_000);
    let mut tokenizer = Tokenizer::new();
    tokenizer.feed(&input);
    tokenizer.end();
    while !matches!(tokenizer.next_token(), Some(Token::Eof) | None) {}
    assert_eq!(tokenizer.take_errors().len(), MAX_RECORDED_ERRORS);
    let mut doc = Document::new();
    let mut parser = Parser::new(ParseOptions::default());
    parser.feed(&input);
    parser.finish(&mut doc);
    assert!(parser.take_errors().len() <= 2 * MAX_RECORDED_ERRORS);
}

/// Script-built trees are not depth-bounded: serialization, text content,
/// cloning and the parser re-reading the result must all work on a
/// 100k-deep tree on a small stack.
#[test]
fn deep_dom_operations_do_not_recurse() {
    let handle = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let mut doc = Document::new();
            let mut cur: NodeId = doc.root();
            for i in 0..100_000 {
                let name = if i % 2 == 0 { "div" } else { "template" };
                let el = doc.create_html_element(name, &[]);
                // Alternate between children and template contents.
                let parent = doc.template_contents(cur).unwrap_or(cur);
                doc.append_child(parent, el).unwrap();
                cur = el;
            }
            doc.append_text(doc.template_contents(cur).unwrap(), "<&>")
                .unwrap();
            let html = serialize_children(&doc, doc.root());
            assert!(html.ends_with(&format!(
                "&lt;&amp;&gt;{}",
                "</template></div>".repeat(50_000)
            )));
            let top = doc.document_element().unwrap();
            let copy = doc.clone_node(top, true);
            assert_eq!(
                serialize_children(&doc, copy),
                serialize_children(&doc, top)
            );
            assert!(dom_size(&doc).depth > 100_000);
            assert_eq!(doc.text_content(top), "");
            // The parser re-reads its own output without recursing either
            // (and bounds the depth).
            let reparsed = parse(&html);
            assert!(dom_size(&reparsed).depth <= 2 * MAX_TREE_DEPTH + 8);
        })
        .unwrap();
    handle.join().unwrap();
}

/// Absolute time on ~10 MB of every family, in release mode.
/// `FERRITE_HOSTILE_FILTER=<substring>` selects families by name and
/// `FERRITE_HOSTILE_MB=<n>` changes the size.
#[test]
#[ignore = "slow in debug builds; run with --release"]
fn hostile_inputs_10mb() {
    let mb: usize = std::env::var("FERRITE_HOSTILE_MB")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10);
    let target = mb << 20;
    let filter = std::env::var("FERRITE_HOSTILE_FILTER").unwrap_or_default();
    let mut report = String::new();
    let mut failures = Vec::new();
    for case in cases()
        .into_iter()
        .filter(|c| c.name.contains(filter.as_str()))
    {
        let n = units_for(&case, target);
        let (tq, t) = growth(&case, n / 4, 2);
        let input = (case.generate)(n);
        let doc = parse(&input);
        let size = dom_size(&doc);
        drop(doc);
        let _ = writeln!(
            report,
            "{:<36} {:>6.1} MB {:>9.1} ms (x{:>4.1} vs 1/4) {:>9} nodes {:>7.1} MB data",
            case.name,
            input.len() as f64 / 1e6,
            t.as_secs_f64() * 1e3,
            t.as_secs_f64() / tq.as_secs_f64().max(1e-9),
            size.nodes,
            size.bytes as f64 / 1e6
        );
        if t > Duration::from_secs(2) * u32::try_from(mb.div_ceil(10)).unwrap_or(u32::MAX) {
            failures.push(format!("{}: {t:?}", case.name));
        }
        if !looks_linear(tq, t) {
            failures.push(format!("{}: {tq:?} -> {t:?} for 4x the input", case.name));
        }
    }
    println!("{report}");
    assert!(failures.is_empty(), "too slow:\n{}", failures.join("\n"));
}

/// Parses one family in a loop, for profiling (`FERRITE_HOSTILE_FILTER`).
#[test]
#[ignore = "profiling loop"]
fn hostile_profile_loop() {
    let filter = std::env::var("FERRITE_HOSTILE_FILTER").unwrap_or_default();
    let Some(case) = cases().into_iter().find(|c| c.name == filter) else {
        return;
    };
    let input = (case.generate)(units_for(&case, 4 << 20));
    let start = Instant::now();
    while start.elapsed().as_secs() < 8 {
        drop(parse(&input));
    }
}
