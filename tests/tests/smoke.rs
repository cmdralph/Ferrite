//! Fast reftest smoke test (part of `cargo test`):
//!
//! 1. The harness itself, with a fake renderer: equal/unequal, match and
//!    mismatch, fuzzy, several references, chains, blank renders with and
//!    without a painting engine, panics (CRASH), hangs (TIMEOUT) and
//!    failure images.
//! 2. Discovery on a synthetic WPT tree: chains, per-reference fuzzy,
//!    NOTRUN classification, root-relative and `about:blank` references.
//! 3. About fifty representative WPT reftests plus Ferrite's own, run
//!    in-process through the real engine; every baseline PASS among them
//!    must still pass.
//!
//! 4. Ten representative testharness.js documents (tests/tests/testharness.rs
//!    has the rest of that path), run in-process through the real engine;
//!    none may regress against `tests/baselines/wpt-testharness.txt`.
//!
//! The full suite is the `wpt` binary (see tests/README.md).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ferrite_compositor::software::Rgba8Image;
use ferrite_gfx::{Color, CornerRadii, Rect};
use ferrite_paint::{DisplayItem, DisplayList};
use ferrite_tests::fuzzy::{Fuzzy, Range};
use ferrite_tests::harness_report;
use ferrite_tests::manifest::{self, Doc, Load, RefNode, Relation, TestEntry, TestKind};
use ferrite_tests::paths::Locations;
use ferrite_tests::pool::run_in_process;
use ferrite_tests::render::{EngineRenderer, RenderError, Rendered, Renderer, VIEWPORT, rasterize};
use ferrite_tests::report;
use ferrite_tests::runner::{Runner, Status};

/// What the fake renderer draws for a document id.
#[derive(Clone)]
enum Fake {
    Blank,
    /// A box of this color at (0,0), 100×100.
    Square(u32),
    /// A box shifted right by this many px.
    Shifted(f32),
    Panic,
    Hang,
    Error,
    /// The engine caught its own panic.
    Crashed,
    /// The document never became ready.
    NeverReady,
}

struct FakeRenderer {
    docs: HashMap<String, Fake>,
    paints: bool,
}

impl Renderer for FakeRenderer {
    fn render(&mut self, doc: &Doc) -> Result<Rendered, RenderError> {
        let mut list = DisplayList::new(VIEWPORT, Color::TRANSPARENT);
        let mut square = |x: f32, rgb: u32| {
            list.push(DisplayItem::Rect {
                rect: Rect::new(x, 0.0, 100.0, 100.0),
                radii: CornerRadii::default(),
                color: Color::from_hex_rgb(rgb),
            })
        };
        match self.docs.get(&doc.id).cloned().unwrap_or(Fake::Blank) {
            Fake::Blank => {}
            Fake::Square(rgb) => square(0.0, rgb),
            Fake::Shifted(x) => square(x, 0x008000),
            Fake::Panic => panic!("fake engine panic in {}", doc.id),
            Fake::Hang => std::thread::sleep(Duration::from_secs(30)),
            Fake::Error => return Err(RenderError::Load("cannot load".into())),
            Fake::Crashed => return Err(RenderError::Crash("layout panicked".into())),
            Fake::NeverReady => return Err(RenderError::Timeout("still waiting".into())),
        }
        Ok(Rendered {
            compat: vec!["css: fake-feature".into()],
            ..Rendered::new(rasterize(&list), list.items.len())
        })
    }

    fn engine_paints(&self) -> bool {
        self.paints
    }
}

fn doc(id: &str) -> Doc {
    Doc {
        id: id.into(),
        load: Load::Url,
    }
}

fn reference(id: &str, relation: Relation) -> RefNode {
    RefNode {
        doc: doc(id),
        relation,
        fuzzy: Fuzzy::EXACT,
        refs: Vec::new(),
    }
}

fn entry(id: &str, refs: Vec<RefNode>) -> TestEntry {
    TestEntry {
        id: id.into(),
        kind: TestKind::Reftest,
        doc: doc(id),
        refs,
        notrun: None,
        notes: Vec::new(),
    }
}

/// A scratch `tests/`-like directory.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ferrite-reftest-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("data/wpt")).unwrap();
    dir
}

fn fake_docs() -> HashMap<String, Fake> {
    let mut d = HashMap::new();
    d.insert("green".into(), Fake::Square(0x008000));
    d.insert("green2".into(), Fake::Square(0x008000));
    d.insert("red".into(), Fake::Square(0xff0000));
    d.insert("almost".into(), Fake::Square(0x018000));
    d.insert("shifted".into(), Fake::Shifted(1.0));
    d.insert("blank".into(), Fake::Blank);
    d.insert("blank2".into(), Fake::Blank);
    d.insert("panic".into(), Fake::Panic);
    d.insert("hang".into(), Fake::Hang);
    d.insert("error".into(), Fake::Error);
    d.insert("crashed".into(), Fake::Crashed);
    d.insert("never-ready".into(), Fake::NeverReady);
    d
}

#[test]
fn harness_verdicts() {
    let dir = scratch("verdicts");
    let locations = Locations::new(&dir).unwrap();
    let renderer = FakeRenderer {
        docs: fake_docs(),
        paints: true,
    };
    let mut runner = Runner::new(renderer, locations.clone());
    let mut status = |e: &TestEntry| runner.run(e, true).status;
    use Relation::{Match, Mismatch};

    // A test identical to its reference passes; a different one fails.
    assert_eq!(
        status(&entry("green", vec![reference("green2", Match)])),
        Status::Pass
    );
    assert_eq!(
        status(&entry("green", vec![reference("red", Match)])),
        Status::Fail
    );
    // Mismatch.
    assert_eq!(
        status(&entry("green", vec![reference("red", Mismatch)])),
        Status::Pass
    );
    assert_eq!(
        status(&entry("green", vec![reference("green2", Mismatch)])),
        Status::Fail
    );
    // Fuzzy: one channel off by 1 over 10,000 pixels.
    let mut fuzzy = reference("green", Match);
    assert_eq!(status(&entry("almost", vec![fuzzy.clone()])), Status::Fail);
    fuzzy.fuzzy = Fuzzy {
        max_difference: Range { min: 0, max: 1 },
        total_pixels: Range {
            min: 0,
            max: 10_000,
        },
    };
    assert_eq!(status(&entry("almost", vec![fuzzy.clone()])), Status::Pass);
    fuzzy.fuzzy.total_pixels.max = 9_999;
    assert_eq!(status(&entry("almost", vec![fuzzy.clone()])), Status::Fail);
    // A fuzzy allowance makes a mismatch fail when within it.
    let mut fuzzy_mismatch = fuzzy.clone();
    fuzzy_mismatch.relation = Mismatch;
    fuzzy_mismatch.fuzzy.total_pixels.max = 10_000;
    assert_eq!(status(&entry("almost", vec![fuzzy_mismatch])), Status::Fail);
    // Several references: one match suffices, every mismatch must differ.
    assert_eq!(
        status(&entry(
            "green",
            vec![reference("red", Match), reference("green2", Match)]
        )),
        Status::Pass
    );
    assert_eq!(
        status(&entry(
            "green",
            vec![
                reference("green2", Match),
                reference("red", Mismatch),
                reference("green2", Mismatch)
            ]
        )),
        Status::Fail
    );
    // Chains: green == green2, and green2 must pass against its own refs.
    let mut chained = reference("green2", Match);
    chained.refs = vec![reference("shifted", Match)];
    assert_eq!(status(&entry("green", vec![chained.clone()])), Status::Fail);
    chained.refs = vec![reference("red", Mismatch)];
    assert_eq!(status(&entry("green", vec![chained])), Status::Pass);
    // Load errors fail with a message.
    let r = runner.run(&entry("green", vec![reference("error", Match)]), false);
    assert_eq!(r.status, Status::Fail);
    assert!(r.message.unwrap().contains("cannot load"));
    // A load the engine reports as crashed is CRASH.
    let r = runner.run(
        &entry("never-ready", vec![reference("green", Match)]),
        false,
    );
    assert_eq!(r.status, Status::Timeout);
    assert!(r.message.unwrap().contains("still waiting"));
    let r = runner.run(&entry("crashed", vec![reference("green", Match)]), false);
    assert_eq!(r.status, Status::Crash);
    assert!(r.message.unwrap().contains("layout panicked"));
    // Engine panics are CRASH, and the runner keeps going.
    let r = runner.run(&entry("panic", vec![reference("green", Match)]), false);
    assert_eq!(r.status, Status::Crash);
    assert!(r.message.unwrap().contains("fake engine panic"));
    assert_eq!(
        runner
            .run(&entry("green", vec![reference("green2", Match)]), false)
            .status,
        Status::Pass
    );
    // NOTRUN entries are not rendered.
    let mut skipped = entry("panic", vec![reference("green", Match)]);
    skipped.notrun = Some("script".into());
    assert_eq!(runner.run(&skipped, false).status, Status::NotRun);

    // Failures leave test.png, ref.png and diff.png behind.
    let r = runner.run(&entry("green", vec![reference("shifted", Match)]), true);
    assert_eq!(r.status, Status::Fail);
    assert_eq!(r.comparisons[0].difference.differing_pixels, 200);
    let out = locations.output_dir_for("green");
    for f in ["test.png", "ref.png", "diff.png", "result.txt"] {
        assert!(out.join(f).is_file(), "{f}");
    }
    let diff = Rgba8Image::decode_png(&std::fs::read(out.join("diff.png")).unwrap()).unwrap();
    assert_eq!(diff.pixel(0, 0), Some([255, 0, 0, 255]));
    assert_eq!(r.compat, vec!["css: fake-feature".to_string()]);
    // A pass removes stale images.
    runner.run(&entry("green", vec![reference("green2", Match)]), true);
    assert!(!out.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn blank_renders_need_a_painting_engine() {
    let dir = scratch("blank");
    let locations = Locations::new(&dir).unwrap();
    let blank_pair = entry("blank", vec![reference("blank2", Relation::Match)]);
    // The engine paints (canary drew its box): a blank reference is fine.
    let mut painting = Runner::new(
        FakeRenderer {
            docs: fake_docs(),
            paints: true,
        },
        locations.clone(),
    );
    let r = painting.run(&blank_pair, true);
    assert_eq!(r.status, Status::Pass);
    assert!(r.blank);
    // The engine paints nothing: trivially equal blank renders are FAIL.
    let mut dead = Runner::new(
        FakeRenderer {
            docs: fake_docs(),
            paints: false,
        },
        locations.clone(),
    );
    let r = dead.run(&blank_pair, true);
    assert_eq!(r.status, Status::Fail);
    assert!(r.blank);
    assert!(r.message.unwrap().contains("canary"));
    // ... but real comparisons are still judged.
    let r = dead.run(
        &entry("green", vec![reference("green2", Relation::Match)]),
        false,
    );
    assert_eq!(r.status, Status::Pass);
    assert!(!r.blank);
    let (_, counts) = report::summarize(&[r], 1);
    assert_eq!(counts.pass, 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hangs_time_out_and_the_run_continues() {
    let dir = scratch("timeout");
    let locations = Locations::new(&dir).unwrap();
    let entries = vec![
        entry("green", vec![reference("green2", Relation::Match)]),
        entry("hang", vec![reference("green", Relation::Match)]),
        entry("green", vec![reference("red", Relation::Mismatch)]),
    ];
    let outcome = run_in_process(&entries, &locations, Duration::from_millis(1500), |_| {
        Ok(FakeRenderer {
            docs: fake_docs(),
            paints: true,
        })
    })
    .unwrap();
    let statuses: Vec<Status> = outcome.results.iter().map(|r| r.status).collect();
    assert_eq!(statuses, vec![Status::Pass, Status::Timeout, Status::Pass]);
    assert_eq!(outcome.worker_restarts, 1);
    let _ = std::fs::remove_dir_all(&dir);
}

fn write(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, content).unwrap();
}

#[test]
fn discovery_on_a_synthetic_tree() {
    let dir = scratch("discovery");
    let wpt = dir.join("data/wpt");
    write(
        &wpt,
        "css/reference/green-ref.html",
        "<!DOCTYPE html><p>ref",
    );
    write(
        &wpt,
        "css/a/simple.html",
        "<!DOCTYPE html><link rel=match href=/css/reference/green-ref.html><meta name=fuzzy content='0-2;0-50'>",
    );
    write(
        &wpt,
        "css/a/per-ref.html",
        "<!DOCTYPE html><link rel=match href=one-ref.html><link rel=match href=two-ref.html>\
         <meta name=fuzzy content='one-ref.html:1-3;4-5'><meta name=fuzzy content='0;7'>",
    );
    write(&wpt, "css/a/one-ref.html", "<!DOCTYPE html>");
    write(&wpt, "css/a/two-ref.html", "<!DOCTYPE html>");
    // A chain test -> mid-ref -> end-ref, and a cycle back to the test.
    write(
        &wpt,
        "css/a/chain.xht",
        "<html xmlns='http://www.w3.org/1999/xhtml'><head><link rel='match' href='mid-ref.xht'/></head><body/></html>",
    );
    write(
        &wpt,
        "css/a/mid-ref.xht",
        "<html xmlns='http://www.w3.org/1999/xhtml'><head><link rel='mismatch' href='end-ref.xht'/><link rel='match' href='chain.xht'/></head></html>",
    );
    write(
        &wpt,
        "css/a/end-ref.xht",
        "<html xmlns='http://www.w3.org/1999/xhtml'/>",
    );
    write(
        &wpt,
        "css/a/wait.html",
        "<html class='reftest-wait'><link rel=match href=one-ref.html>",
    );
    write(
        &wpt,
        "css/a/script.html",
        "<link rel=match href=one-ref.html><script>1</script><script src=/common/here.js></script>\
         <script src=gone.js></script>",
    );
    write(&wpt, "common/here.js", "1");
    // Only a shared helper (a root-relative script) can be missing from the
    // vendored subset; a missing relative one is part of the test.
    write(
        &wpt,
        "css/a/helper.html",
        "<link rel=match href=one-ref.html><script src=/common/gone.js></script>",
    );
    write(
        &wpt,
        "css/a/helper-in-ref.html",
        "<link rel=match href=helper.html>",
    );
    write(
        &wpt,
        "css/a/paged.xht",
        "<html><head><meta name='flags' content='ahem paged'/><link rel='match' href='one-ref.html'/></head></html>",
    );
    write(
        &wpt,
        "css/a/missing.html",
        "<link rel=mismatch href=nope.html>",
    );
    write(
        &wpt,
        "css/a/blank.html",
        "<link rel=match href=about:blank>",
    );
    write(
        &wpt,
        "css/a/th.html",
        "<link rel=match href=one-ref.html><script src=/resources/testharness.js></script>",
    );
    write(
        &wpt,
        "css/a/x-print.html",
        "<link rel=match href=one-ref.html>",
    );
    write(
        &wpt,
        "css/a/x-manual.html",
        "<link rel=match href=one-ref.html>",
    );
    write(
        &wpt,
        "css/a/support/helper.html",
        "<link rel=match href=../one-ref.html>",
    );
    write(&wpt, "css/a/plain.html", "<p>not a reftest");
    let locations = Locations::new(&dir).unwrap();
    let entries = manifest::discover(&locations, &[]).unwrap();
    let by_id: HashMap<&str, &TestEntry> = entries.iter().map(|e| (e.id.as_str(), e)).collect();
    let mut ids: Vec<&str> = by_id.keys().copied().collect();
    ids.sort();
    assert_eq!(
        ids,
        vec![
            "css/a/blank.html",
            "css/a/chain.xht",
            "css/a/helper-in-ref.html",
            "css/a/helper.html",
            "css/a/mid-ref.xht",
            "css/a/missing.html",
            "css/a/paged.xht",
            "css/a/per-ref.html",
            "css/a/script.html",
            "css/a/simple.html",
            "css/a/wait.html",
            "css/a/x-print.html",
        ]
    );
    let simple = by_id["css/a/simple.html"];
    assert_eq!(simple.notrun, None);
    assert_eq!(simple.doc.load, Load::PreprocessHtml);
    assert_eq!(simple.refs[0].doc.id, "css/reference/green-ref.html");
    assert_eq!(
        simple.refs[0].fuzzy.max_difference,
        Range { min: 0, max: 2 }
    );
    let per_ref = by_id["css/a/per-ref.html"];
    assert_eq!(per_ref.doc.load, Load::Url);
    assert_eq!(
        per_ref.refs[0].fuzzy.max_difference,
        Range { min: 1, max: 3 }
    );
    assert_eq!(per_ref.refs[1].fuzzy.total_pixels, Range { min: 7, max: 7 });
    let chain = by_id["css/a/chain.xht"];
    // XHTML without root-relative URLs loads by URL through the engine's
    // XML parser; nothing is noted about it any more.
    assert_eq!(chain.doc.load, Load::Url);
    assert!(!chain.notes.iter().any(|n| n.contains("XHTML")));
    assert_eq!(chain.refs.len(), 1);
    let mid = &chain.refs[0];
    assert_eq!(mid.doc.id, "css/a/mid-ref.xht");
    // The cycle (mid == chain) is not followed again.
    assert_eq!(mid.refs.len(), 1);
    assert_eq!(mid.refs[0].relation, Relation::Mismatch);
    assert_eq!(mid.refs[0].doc.id, "css/a/end-ref.xht");
    assert_eq!(by_id["css/a/wait.html"].notrun, None);
    assert_eq!(by_id["css/a/script.html"].notrun, None);
    for id in ["css/a/helper.html", "css/a/helper-in-ref.html"] {
        assert_eq!(
            by_id[id].notrun.as_deref(),
            Some("missing script /common/gone.js")
        );
    }
    assert_eq!(
        by_id["css/a/paged.xht"].notrun.as_deref(),
        Some("flag paged")
    );
    assert!(
        by_id["css/a/missing.html"]
            .notrun
            .as_deref()
            .unwrap()
            .starts_with("missing reference")
    );
    assert_eq!(
        by_id["css/a/x-print.html"].notrun.as_deref(),
        Some("print reftest")
    );
    assert_eq!(by_id["css/a/blank.html"].notrun, None);
    assert_eq!(by_id["css/a/blank.html"].refs[0].doc.id, "about:blank");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Representative WPT reftests across the vendored directories.
const REPRESENTATIVE: &[&str] = &[
    "css/CSS2/abspos/abspos-containing-block-initial-005c.xht",
    "css/CSS2/backgrounds/background-applies-to-005.xht",
    "css/CSS2/bidi-005.xht",
    "css/CSS2/bidi-text/bidi-box-model-019.xht",
    "css/CSS2/border-seams-001.xht",
    "css/CSS2/borders/border-left-color-175.xht",
    "css/CSS2/box-display/block-in-inline-self-collapsing-only-child.html",
    "css/CSS2/box/negative-margin-inline-001.html",
    "css/CSS2/cascade-import/cascade-import-001.xht",
    "css/CSS2/cascade/cascade-007.xht",
    "css/CSS2/colors/color-applies-to-002.xht",
    "css/CSS2/css-e-notation-test-1.html",
    "css/CSS2/css1/c542-letter-sp-001.xht",
    "css/CSS2/css21-errata/s-11-1-1b-004.html",
    "css/CSS2/floats-clear/float-applies-to-015.xht",
    "css/CSS2/floats/floats-placement-002.html",
    "css/CSS2/fonts/font-family-rule-001.xht",
    "css/CSS2/generated-content/content-016.xht",
    "css/CSS2/inline-svg-margin-padding-border.html",
    "css/CSS2/linebox/line-height-068.xht",
    "css/CSS2/lists/counter-reset-020.xht",
    "css/CSS2/margin-padding-clear/margin-right-041.xht",
    "css/CSS2/media/media-dependency-006.xht",
    "css/CSS2/normal-flow/inline-replaced-height-003.xht",
    "css/CSS2/other-formats/xml/background-19.xml",
    "css/CSS2/positioning/abspos-overflow-002.xht",
    "css/CSS2/sec5/attribute-004.xht",
    "css/CSS2/selectors/first-letter-punctuation-101.xht",
    "css/CSS2/stacking-context/root-element-creates-stacking-context.html",
    "css/CSS2/syntax/bad-selector-001.xht",
    "css/CSS2/tables/fixed-table-layout-003d01.xht",
    "css/CSS2/text/text-indent-088.xht",
    "css/CSS2/ui/outline-width-027.xht",
    "css/CSS2/values/numbers-units-011.xht",
    "css/CSS2/visudet/inline-block-baseline-003.xht",
    "css/CSS2/visufx/clip-041.xht",
    "css/CSS2/visuren/float-inside-inline-between-blocks-1.html",
    "css/css-flexbox/abspos/abspos-autopos-htb-ltr.html",
    "css/css-flexbox/align-items-001.htm",
    "css/css-flexbox/auto-margins-003.html",
    "css/css-flexbox/flex-lines/multi-line-wrap-reverse-row-reverse.html",
    "css/css-flexbox/flexbox-anonymous-items-001.html",
    "css/css-flexbox/flexbox_justifycontent-start.html",
    "css/css-grid/abspos/descendant-static-position-001.html",
    "css/css-grid/grid-items/grid-items-percentage-paddings-016.html",
    "css/css-grid/layout-algorithm/flex-sizing-rows-indefinite-height.html",
    "css/css-grid/layout-algorithm/grid-flex-and-auto-columns-fill-available-width-001.html",
    "css/reference/pass_if_filler_text_underlined.html",
    "html/syntax/charset/after-1kb.html",
    // With scripts: at load, in animation frames, behind `reftest-wait`.
    "css/CSS2/floats/float-paint-relayout.html",
    "css/CSS2/abspos/abspos-containing-block-initial-001.xht",
    "css/CSS2/abspos/hypothetical-box-dynamic.html",
    "css/CSS2/backgrounds/background-root-101.xht",
    // NOTRUN (a helper script is not vendored).
    "acid/acid2/reftest.html",
];

#[test]
fn representative_reftests_keep_their_baseline() {
    let locations = Locations::from_env().unwrap();
    let mut filters: Vec<String> = REPRESENTATIVE.iter().map(|s| s.to_string()).collect();
    filters.push("ferrite".into());
    let entries = manifest::discover(&locations, &filters).unwrap();
    for id in REPRESENTATIVE {
        assert!(
            entries.iter().any(|e| e.id == *id),
            "{id} is no longer discovered"
        );
    }
    assert!(
        entries
            .iter()
            .filter(|e| e.id.starts_with("ferrite/"))
            .count()
            >= 10
    );
    assert!(
        entries
            .iter()
            .any(|e| e.notrun.as_deref() == Some("missing script /common/reftest-wait.js"))
    );
    let fuzzy = entries
        .iter()
        .find(|e| e.id == "css/css-flexbox/align-items-001.htm")
        .unwrap();
    assert_eq!(
        fuzzy.refs[0].fuzzy.total_pixels,
        Range { min: 0, max: 6249 }
    );

    let outcome = run_in_process(
        &entries,
        &locations,
        Duration::from_secs(60),
        EngineRenderer::new,
    )
    .unwrap();
    assert_eq!(outcome.results.len(), entries.len());
    let baseline = report::read_baseline(&locations.baseline_file).unwrap();
    let diff = report::compare_baseline(&baseline, &outcome.results, &filters);
    println!("{}", report::console_summary(&outcome.results, 2));
    println!(
        "engine canary: {:?}; {} tests in {:.2} s",
        outcome.engine_paints,
        outcome.results.len(),
        outcome.wall.as_secs_f64()
    );
    assert!(
        diff.regressions.is_empty(),
        "baseline PASS no longer pass: {:?}",
        diff.regressions
    );
    for r in &outcome.results {
        if r.status == Status::Crash || r.status == Status::Timeout {
            println!("{} {}: {:?}", r.status.as_str(), r.id, r.message);
        }
    }
}

/// Representative testharness.js tests: `.any.js` and `.window.js`
/// wrappers, plain and XHTML documents, a partly failing one, a harness
/// ERROR, a harness TIMEOUT, a passing CSS one and a NOTRUN one.
const REPRESENTATIVE_TESTHARNESS: &[&str] = &[
    "dom/abort/event.any.html",
    "dom/collections/HTMLCollection-live-mutations.window.html",
    "dom/nodes/Node-nodeName.html",
    "dom/nodes/Element-firstElementChild-xhtml.xhtml",
    "dom/nodes/Node-appendChild.html",
    "dom/nodes/moveBefore/dialog-moveBefore-shadow-root.html",
    "dom/nodes/Document-contentType/contentType/contenttype_txt.html",
    "html/syntax/parsing/math-parse01.html",
    "css/css-flexbox/getcomputedstyle/flexbox_computedstyle_flex-flow-column.html",
    // NOTRUN (a helper script is not vendored).
    "css/css-grid/placement/grid-auto-flow-dynamic-change-001.html",
];

#[test]
fn representative_testharness_tests_keep_their_baseline() {
    let locations = Locations::from_env().unwrap();
    let filters: Vec<String> = REPRESENTATIVE_TESTHARNESS
        .iter()
        .map(|s| s.to_string())
        .collect();
    let entries = manifest::discover_testharness(&locations, &filters).unwrap();
    assert_eq!(entries.len(), filters.len(), "{entries:?}");
    let outcome = run_in_process(
        &entries,
        &locations,
        Duration::from_secs(120),
        EngineRenderer::new,
    )
    .unwrap();
    let by_id: HashMap<&str, &ferrite_tests::runner::TestResult> =
        outcome.results.iter().map(|r| (r.id.as_str(), r)).collect();
    let status = |id: &str| by_id[id].status;
    assert_eq!(status("dom/abort/event.any.html"), Status::Pass);
    assert_eq!(
        status("dom/collections/HTMLCollection-live-mutations.window.html"),
        Status::Pass
    );
    assert_eq!(status("dom/nodes/Node-nodeName.html"), Status::Pass);
    assert_eq!(
        status("dom/nodes/Element-firstElementChild-xhtml.xhtml"),
        Status::Pass
    );
    let partial = by_id["dom/nodes/Node-appendChild.html"];
    assert_eq!(partial.status, Status::Fail);
    let (passed, total) = partial.subtest_counts();
    assert!(passed > 0 && passed < total, "{partial:?}");
    assert_eq!(
        status("dom/nodes/moveBefore/dialog-moveBefore-shadow-root.html"),
        Status::Fail
    );
    assert_eq!(
        status("dom/nodes/Document-contentType/contentType/contenttype_txt.html"),
        Status::Timeout
    );
    assert_eq!(
        by_id["css/css-grid/placement/grid-auto-flow-dynamic-change-001.html"]
            .message
            .as_deref(),
        Some("missing script /resources/check-layout-th.js")
    );
    let baseline = harness_report::read_baseline(&locations.harness_baseline_file).unwrap();
    let diff = harness_report::compare_baseline(&baseline, &outcome.results, &filters);
    println!("{}", harness_report::console_summary(&outcome.results, 2));
    assert!(
        diff.regressions.is_empty(),
        "testharness.js baseline regressions: {:?}",
        diff.regressions
    );
    assert!(diff.missing.is_empty(), "{:?}", diff.missing);
    for r in &outcome.results {
        if r.status == Status::Crash {
            println!("CRASH {}: {:?}", r.id, r.message);
        }
    }
}
