//! testharness.js tests through the real engine: the canary, the verdicts on
//! synthetic documents (timeouts, errors, duplicate names, `.any.js`
//! wrappers), discovery rules, the panic/timeout paths of the runner and the
//! worker-process path.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use ferrite_tests::manifest::{self, Doc, Load, TestEntry, TestKind};
use ferrite_tests::paths::Locations;
use ferrite_tests::pool::{FAULTS_ENV, PoolOptions, run_pool};
use ferrite_tests::render::{EngineRenderer, RenderError, Renderer, check_harness_canary};
use ferrite_tests::runner::{Runner, Status, TestResult};
use ferrite_tests::testharness::{
    HarnessRun, HarnessStatus, MAX_NAME_CHARS, SubtestStatus, cap_name,
};

const SCRIPTS: &str = "<script src=/resources/testharness.js></script>\
    <script src=/resources/testharnessreport.js></script>";

/// A scratch tree with the real testharness.js and report script, so that
/// synthetic documents can use them.
fn scratch(name: &str) -> (PathBuf, Locations) {
    let dir = std::env::temp_dir().join(format!("ferrite-th-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let real = Locations::from_env().unwrap();
    let wpt = dir.join("data/wpt");
    std::fs::create_dir_all(wpt.join("resources")).unwrap();
    std::fs::create_dir_all(dir.join("reftests")).unwrap();
    std::fs::create_dir_all(dir.join("resources")).unwrap();
    std::fs::copy(
        real.wpt_root.join("resources/testharness.js"),
        wpt.join("resources/testharness.js"),
    )
    .unwrap();
    std::fs::copy(
        real.resources_dir.join("testharnessreport.js"),
        dir.join("resources/testharnessreport.js"),
    )
    .unwrap();
    let locations = Locations::new(&dir).unwrap();
    (dir, locations)
}

fn write(wpt: &Path, rel: &str, content: &str) {
    let p = wpt.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, content).unwrap();
}

/// Run every testharness.js test of `locations` in this process.
fn run_all(locations: &Locations) -> Vec<TestResult> {
    let entries = manifest::discover_testharness(locations, &[]).unwrap();
    let renderer = EngineRenderer::new(locations.clone()).unwrap();
    let mut runner = Runner::new(renderer, locations.clone());
    entries.iter().map(|e| runner.run(e, false)).collect()
}

fn find<'a>(results: &'a [TestResult], id: &str) -> &'a TestResult {
    results.iter().find(|r| r.id == id).unwrap_or_else(|| {
        panic!(
            "{id} was not run: {:?}",
            results.iter().map(|r| &r.id).collect::<Vec<_>>()
        )
    })
}

/// The page time of a result, parsed from its `page time: N ms` note.
fn page_time(r: &TestResult) -> u64 {
    r.notes
        .iter()
        .find_map(|n| {
            n.strip_prefix("page time: ")
                .and_then(|n| n.strip_suffix(" ms"))
                .and_then(|n| n.parse().ok())
        })
        .unwrap_or_else(|| panic!("no page time note: {r:?}"))
}

fn names(r: &TestResult) -> Vec<(&str, SubtestStatus)> {
    r.subtests
        .iter()
        .map(|s| (s.name.as_str(), s.status))
        .collect()
}

/// The harness canary: one passing, one failing and one async test report
/// exactly that, on the real tree and its real report script.
#[test]
fn canary_reports_exactly_what_it_ran() {
    use SubtestStatus::{Fail, Pass};
    let mut renderer = EngineRenderer::new(Locations::from_env().unwrap()).unwrap();
    let run: HarnessRun = renderer.harness_canary().unwrap();
    assert!(run.completed, "{run:?}");
    assert_eq!(run.report.status, HarnessStatus::Ok);
    let got: Vec<_> = run
        .report
        .subtests
        .iter()
        .map(|s| (s.name.as_str(), s.status))
        .collect();
    assert_eq!(
        got,
        [("passes", Pass), ("fails", Fail), ("async passes", Pass)]
    );
    assert!(
        run.report.subtests[1]
            .message
            .as_deref()
            .unwrap()
            .contains("boom"),
        "{run:?}"
    );
    check_harness_canary(&run).unwrap();
    // A different report is not the canary's.
    let mut other = run.clone();
    other.report.subtests[1].status = Pass;
    assert!(check_harness_canary(&other).is_err());
    let mut incomplete = run;
    incomplete.completed = false;
    assert!(check_harness_canary(&incomplete).is_err());
}

#[test]
fn verdicts_on_synthetic_documents() {
    let (dir, locations) = scratch("verdicts");
    let wpt = &locations.wpt_root;
    let page = |body: &str| format!("<!DOCTYPE html>{SCRIPTS}<script>{body}</script>");
    write(
        wpt,
        "t/pass.html",
        &page("test(() => {}, 'a'); test(() => assert_true(true), 'b');"),
    );
    // Duplicate names, an overlong name, a NOTRUN-able promise test.
    let long = "n".repeat(MAX_NAME_CHARS * 2);
    write(
        wpt,
        "t/dup.html",
        &page(&format!(
            "test(() => {{}}, 'same'); test(() => assert_true(false), 'same'); \
             test(() => {{}}, '{long}'); test(() => {{}}, 'a \"quoted\" \\\\ name\\n2');"
        )),
    );
    // An async test that never finishes: the harness times out (10 s of
    // page time) and says which test did not finish.
    write(
        wpt,
        "t/hang.html",
        &page("test(() => {}, 'first'); async_test(t => {}, 'never');"),
    );
    // Long timeout: 30 s of page time pass without waiting for them.
    write(
        wpt,
        "t/long.html",
        &format!(
            "<!DOCTYPE html><meta name=timeout content=long>{SCRIPTS}<script>\
             async_test(t => {{ setTimeout(t.step_func_done(), 30000); }}, 'late');</script>"
        ),
    );
    write(
        wpt,
        "t/explicit.html",
        &page("setup({explicit_done: true}); test(() => {}, 'x'); setTimeout(done, 250);"),
    );
    write(
        wpt,
        "t/promise.html",
        &page(
            "promise_test(() => Promise.reject(new Error('nope')), 'rejects');\
             promise_test(async () => { await new Promise(r => setTimeout(r, 100)); }, 'waits');",
        ),
    );
    // An uncaught exception: harness status ERROR.
    write(
        wpt,
        "t/error.html",
        &page("test(() => {}, 'fine'); throw new Error('late');"),
    );
    // No report script: nothing to read.
    write(
        wpt,
        "t/noreport.html",
        "<!DOCTYPE html><script src=/resources/testharness.js></script><script>test(() => {}, 'x')</script>",
    );
    // `.any.js` with an include; `.window.js`; a worker-only file; a missing include.
    write(wpt, "t/helper.js", "function helper() { return 42; }");
    write(
        wpt,
        "t/a.any.js",
        "// META: script=helper.js\n// META: title=An any test\n\
         test(() => assert_equals(helper(), 42), 'helper'); \
         test(() => assert_true(self.GLOBAL.isWindow()), 'global');",
    );
    write(
        wpt,
        "t/b.window.js",
        "test(() => assert_equals(typeof document, 'object'), 'document');",
    );
    write(
        wpt,
        "t/c.any.js",
        "// META: global=worker\ntest(() => {}, 'worker');",
    );
    write(
        wpt,
        "t/d.any.js",
        "// META: script=/common/gone.js\ntest(() => {}, 'x');",
    );

    let results = run_all(&locations);
    let ids: Vec<&str> = results.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "t/a.any.html",
            "t/b.window.html",
            "t/c.any.serviceworker.html",
            "t/c.any.sharedworker.html",
            "t/c.any.worker.html",
            "t/d.any.html",
            "t/dup.html",
            "t/error.html",
            "t/explicit.html",
            "t/hang.html",
            "t/long.html",
            "t/noreport.html",
            "t/pass.html",
            "t/promise.html",
        ]
    );
    for r in &results {
        assert_eq!(r.kind, TestKind::Testharness, "{r:?}");
    }

    let pass = find(&results, "t/pass.html");
    assert_eq!(
        (pass.status, pass.harness),
        (Status::Pass, Some(HarnessStatus::Ok)),
        "{pass:?}"
    );
    assert_eq!(pass.subtest_counts(), (2, 2));
    assert!(page_time(pass) < 5_000, "{pass:?}");

    let dup = find(&results, "t/dup.html");
    assert_eq!(dup.status, Status::Fail);
    assert_eq!(dup.subtest_counts(), (3, 4));
    // Cut names end in a hash of the whole name, within the limit.
    let capped = cap_name(&long);
    assert_eq!(capped.chars().count(), MAX_NAME_CHARS);
    assert_eq!(
        names(dup),
        [
            ("same", SubtestStatus::Pass),
            ("same", SubtestStatus::Fail),
            (capped.as_str(), SubtestStatus::Pass),
            ("a \"quoted\" \\ name\n2", SubtestStatus::Pass),
        ]
    );

    let hang = find(&results, "t/hang.html");
    assert_eq!(
        (hang.status, hang.harness),
        (Status::Timeout, Some(HarnessStatus::Timeout)),
        "{hang:?}"
    );
    assert_eq!(
        names(hang),
        [
            ("first", SubtestStatus::Pass),
            ("never", SubtestStatus::Timeout)
        ]
    );

    let long_page = find(&results, "t/long.html");
    assert_eq!(long_page.status, Status::Pass, "{long_page:?}");
    // The timer fires at 30 s of page time; the loop polls in steps of at
    // most a second, so the report is read a step later at most. The wall
    // time of the run (it paces itself against the wall clock) is not what
    // is checked here.
    let page_ms = page_time(long_page);
    assert!(
        (30_000..=32_000).contains(&page_ms),
        "page time {page_ms} ms: {long_page:?}"
    );

    let explicit = find(&results, "t/explicit.html");
    assert_eq!(explicit.status, Status::Pass, "{explicit:?}");

    let promise = find(&results, "t/promise.html");
    assert_eq!(promise.status, Status::Fail);
    assert_eq!(
        names(promise),
        [
            ("rejects", SubtestStatus::Fail),
            ("waits", SubtestStatus::Pass)
        ]
    );
    assert!(
        promise.subtests[0]
            .message
            .as_deref()
            .unwrap()
            .contains("nope")
    );

    let error = find(&results, "t/error.html");
    assert_eq!(
        (error.status, error.harness),
        (Status::Fail, Some(HarnessStatus::Error)),
        "{error:?}"
    );
    assert!(
        error.message.as_deref().unwrap().contains("late"),
        "{error:?}"
    );
    assert_eq!(error.subtest_counts(), (1, 1));

    let noreport = find(&results, "t/noreport.html");
    assert_eq!(noreport.status, Status::Timeout, "{noreport:?}");
    assert!(
        noreport.message.as_deref().unwrap().contains("no report"),
        "{noreport:?}"
    );

    let any = find(&results, "t/a.any.html");
    assert_eq!(any.status, Status::Pass, "{any:?}");
    assert_eq!(names(any).len(), 2);
    let window = find(&results, "t/b.window.html");
    assert_eq!(window.status, Status::Pass, "{window:?}");
    // A worker-only file is NOTRUN under the ids WPT gives its tests, and
    // nothing pretends to run it in a window.
    for id in [
        "t/c.any.worker.html",
        "t/c.any.sharedworker.html",
        "t/c.any.serviceworker.html",
    ] {
        let worker = find(&results, id);
        assert_eq!(worker.status, Status::NotRun, "{id}");
        assert_eq!(worker.message.as_deref(), Some("needs a worker global"));
    }
    let gone = find(&results, "t/d.any.html");
    assert_eq!(gone.status, Status::NotRun);
    assert_eq!(
        gone.message.as_deref(),
        Some("missing script /common/gone.js")
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Discovery: which documents are testharness.js tests and which cannot run.
#[test]
fn discovery_rules() {
    let (dir, locations) = scratch("discovery");
    let wpt = &locations.wpt_root;
    let page = |extra: &str| format!("<!DOCTYPE html>{SCRIPTS}{extra}");
    write(wpt, "d/ok.html", &page(""));
    write(
        wpt,
        "d/ok.xhtml",
        "<html xmlns='http://www.w3.org/1999/xhtml'><head><script src='/resources/testharness.js'/>\
         <script src='/resources/testharnessreport.js'/></head><body/></html>",
    );
    // Reference links do not make a reftest of a testharness.js test.
    write(wpt, "d/ref.html", &page("<link rel=match href=ok.html>"));
    write(
        wpt,
        "d/long.html",
        &page("<meta name=timeout content=long>"),
    );
    // `.sub.` files run when the server can substitute what they use.
    write(
        wpt,
        "d/x.sub.html",
        &page("<script>var p = '{{ports[http][0]}}';</script>"),
    );
    write(
        wpt,
        "d/y.sub.html",
        &page("<iframe src='//{{domains[www1]}}:{{ports[http][0]}}/'></iframe>"),
    );
    write(wpt, "d/x.https.html", &page(""));
    write(
        wpt,
        "d/driver.html",
        &page("<script src=/resources/testdriver.js></script>"),
    );
    write(
        wpt,
        "d/svg.svg",
        "<svg xmlns='http://www.w3.org/2000/svg'><script src='/resources/testharness.js'/></svg>",
    );
    write(wpt, "d/support/helper.html", &page(""));
    write(wpt, "d/resources/helper.html", &page(""));
    write(wpt, "d/x-manual.html", &page(""));
    write(wpt, "d/plain.html", "<p>no harness");
    write(wpt, "d/a.any.js", "test(() => {});");
    write(wpt, "d/b.window.js", "test(() => {});");
    write(wpt, "d/c.worker.js", "test(() => {});");
    write(
        wpt,
        "d/e.any.js",
        "// META: global=!window\ntest(() => {});",
    );
    write(
        wpt,
        "d/f.sub.any.js",
        "var h = '{{host}}'; test(() => {}, '{{GET[x]}}');",
    );
    write(
        wpt,
        "d/g.sub.window.js",
        "// META: title={{hosts[alt][]}}\ntest(() => { var u = '{{hosts[alt][]}}'; });",
    );
    write(wpt, "d/support/g.any.js", "test(() => {});");
    write(
        wpt,
        "d/h.any.js",
        "// META: timeout=long\n// META: script=a.any.js\ntest(() => {});",
    );

    // Reftest discovery does not see them, and the other way round.
    assert!(manifest::discover(&locations, &[]).unwrap().is_empty());
    let found = manifest::discover_kinds(&locations, &[], true, true).unwrap();
    assert!(found.reftests.is_empty());
    let entries = found.testharness;
    let state: Vec<(&str, Option<&str>)> = entries
        .iter()
        .map(|e| (e.id.as_str(), e.notrun.as_deref()))
        .collect();
    assert_eq!(
        state,
        [
            ("d/a.any.html", None),
            ("d/b.window.html", None),
            ("d/c.worker.html", Some("needs a worker global")),
            (
                "d/driver.html",
                Some("missing script /resources/testdriver.js")
            ),
            ("d/e.any.worker.html", Some("needs a worker global")),
            ("d/f.sub.any.html", None),
            (
                "d/g.sub.window.html",
                Some("needs wptserve substitution {{hosts[alt][]}}")
            ),
            ("d/h.any.html", None),
            ("d/long.html", None),
            ("d/ok.html", None),
            ("d/ok.xhtml", None),
            ("d/ref.html", None),
            ("d/svg.svg", Some("SVG document")),
            ("d/x.https.html", Some("needs wptserve (.https.)")),
            ("d/x.sub.html", None),
            (
                "d/y.sub.html",
                Some("needs wptserve substitution {{domains[www1]}}")
            ),
        ]
    );
    let by_id = |id: &str| entries.iter().find(|e| e.id == id).unwrap();
    // Every testharness.js test is served by the loopback server.
    for id in ["d/ok.html", "d/ok.xhtml", "d/a.any.html", "d/x.sub.html"] {
        assert_eq!(by_id(id).doc.load, Load::Http, "{id}");
    }
    assert!(
        entries
            .iter()
            .all(|e| e.kind == TestKind::Testharness && e.refs.is_empty())
    );

    // Filters: a directory, a wrapper id, a script's own path.
    let ids = |filters: &[&str]| -> Vec<String> {
        let f: Vec<String> = filters.iter().map(|s| s.to_string()).collect();
        manifest::discover_testharness(&locations, &f)
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect()
    };
    assert_eq!(ids(&["d/a.any.html"]), ["d/a.any.html"]);
    assert_eq!(
        ids(&["d/b.window.html", "d/ok.html"]),
        ["d/b.window.html", "d/ok.html"]
    );
    assert_eq!(ids(&["d/a.any"]).len(), 0);
    assert_eq!(ids(&["d"]).len(), 16);
    // A worker test is selected by its own id, by its script's wrapper id
    // and by the script's id, and cannot run in a window.
    assert_eq!(ids(&["d/c.worker.html"]), ["d/c.worker.html"]);
    assert_eq!(ids(&["d/e.any.worker.html"]), ["d/e.any.worker.html"]);
    assert_eq!(ids(&["d/e.any.html"]), ["d/e.any.worker.html"]);
    assert_eq!(
        ids(&["d/e.any.js"]).len(),
        0,
        "a script id is not a test id"
    );
    // Long timeouts come from the meta element and from `// META: timeout=long`;
    // the pool gives those six times the time.
    let long: Vec<&str> = entries
        .iter()
        .filter(|e| e.long_timeout)
        .map(|e| e.id.as_str())
        .collect();
    assert_eq!(long, ["d/h.any.html", "d/long.html"]);
    let opts = PoolOptions {
        jobs: 1,
        timeout: Duration::from_secs(10),
        max_images: 0,
        exe: PathBuf::new(),
        restart_after: 3,
        verbose: false,
        env: Vec::new(),
    };
    assert_eq!(
        opts.timeout_for(by_id("d/ok.html")),
        Duration::from_secs(10)
    );
    assert_eq!(
        opts.timeout_for(by_id("d/long.html")),
        Duration::from_secs(60)
    );
    assert!(
        manifest::find_test(&locations, "d/a.any.html")
            .unwrap()
            .is_some()
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The runner turns what a renderer does into the right statuses: an engine
/// panic is CRASH, an engine crash report CRASH, a timeout TIMEOUT, a load
/// error FAIL; a renderer that cannot run testharness.js tests fails them.
#[test]
fn runner_statuses_for_testharness_tests() {
    use SubtestStatus::Pass;
    struct Fake(&'static str);
    impl Renderer for Fake {
        fn render(&mut self, _doc: &Doc) -> Result<ferrite_tests::render::Rendered, RenderError> {
            Err(RenderError::Load("no reftests here".into()))
        }
        fn engine_paints(&self) -> bool {
            true
        }
        fn run_testharness(&mut self, _doc: &Doc) -> Result<HarnessRun, RenderError> {
            match self.0 {
                "panic" => panic!("engine panic in the test"),
                "crash" => Err(RenderError::Crash("layout panicked".into())),
                "timeout" => Err(RenderError::Timeout(
                    "the page did not finish loading".into(),
                )),
                "load" => Err(RenderError::Load("cannot load".into())),
                _ => Ok(HarnessRun {
                    report: ferrite_tests::testharness::HarnessReport {
                        status: HarnessStatus::Ok,
                        message: None,
                        subtests: vec![ferrite_tests::testharness::Subtest {
                            name: "x".into(),
                            status: Pass,
                            message: None,
                        }],
                    },
                    completed: true,
                    gave_up: None,
                    page_ms: 5,
                    script_errors: vec!["boom".into()],
                    compat: vec!["css: x".into()],
                    notes: Vec::new(),
                }),
            }
        }
    }
    let locations = Locations::from_env().unwrap();
    let entry = TestEntry {
        id: "t/x.html".into(),
        kind: TestKind::Testharness,
        doc: Doc {
            id: "t/x.html".into(),
            load: Load::PreprocessHtml,
        },
        refs: Vec::new(),
        notrun: None,
        notes: vec!["discovery note".into()],
        long_timeout: false,
    };
    let run = |how: &'static str| {
        let mut runner = Runner::new(Fake(how), locations.clone());
        runner.run(&entry, false)
    };
    let panicked = run("panic");
    assert_eq!(panicked.status, Status::Crash);
    assert!(
        panicked
            .message
            .as_deref()
            .unwrap()
            .contains("engine panic in the test")
    );
    assert_eq!(run("crash").status, Status::Crash);
    assert_eq!(run("timeout").status, Status::Timeout);
    assert_eq!(run("load").status, Status::Fail);
    let ok = run("ok");
    assert_eq!((ok.status, ok.kind), (Status::Pass, TestKind::Testharness));
    assert!(ok.notes.iter().any(|n| n == "script error: boom"));
    assert!(ok.notes.iter().any(|n| n == "discovery note"));
    assert_eq!(ok.compat, ["css: x"]);
    assert_eq!(ok.subtest_counts(), (1, 1));
    // The default `run_testharness` of a renderer says it cannot.
    struct Plain;
    impl Renderer for Plain {
        fn render(&mut self, _doc: &Doc) -> Result<ferrite_tests::render::Rendered, RenderError> {
            Err(RenderError::Load("x".into()))
        }
        fn engine_paints(&self) -> bool {
            true
        }
    }
    let mut runner = Runner::new(Plain, locations);
    assert_eq!(runner.run(&entry, false).status, Status::Fail);
}

/// Worker processes: results carry subtests, kinds survive the protocol, an
/// abort is CRASH for that test only and NOTRUN tests need no worker.
#[test]
fn workers_run_testharness_tests() {
    let locations = Locations::from_env().unwrap();
    let ids = [
        "dom/abort/event.any.html",
        "dom/abort/AbortSignal.any.html",
        "dom/events/CustomEvent.html",
        "dom/nodes/Node-nodeName.html",
        "css/css-grid/alignment/grid-align-baseline-001.html",
    ];
    let filters: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
    let entries = manifest::discover_testharness(&locations, &filters).unwrap();
    assert_eq!(entries.len(), ids.len(), "{entries:?}");
    let abort = "dom/abort/AbortSignal.any.html";
    let opts = PoolOptions {
        jobs: 2,
        timeout: Duration::from_secs(if cfg!(debug_assertions) { 120 } else { 20 }),
        max_images: 0,
        exe: PathBuf::from(env!("CARGO_BIN_EXE_wpt")),
        restart_after: 3,
        verbose: false,
        env: vec![(FAULTS_ENV.to_string(), format!("abort={abort}"))],
    };
    let outcome = run_pool(&entries, &locations, &opts, &mut |_| {}).unwrap();
    assert_eq!(outcome.results.len(), entries.len());
    for (e, r) in entries.iter().zip(&outcome.results) {
        assert_eq!(e.id, r.id);
        assert_eq!(r.kind, TestKind::Testharness, "{r:?}");
        if e.id == abort {
            assert_eq!(r.status, Status::Crash, "{r:?}");
        } else if let Some(reason) = &e.notrun {
            assert_eq!(r.status, Status::NotRun, "{reason}");
        } else {
            assert!(r.harness.is_some() && !r.subtests.is_empty(), "{r:?}");
        }
    }
    assert!(outcome.worker_restarts >= 1);
}

/// Variants: one test per `<meta name=variant>` and `// META: variant=`,
/// with the variant after the id, the page loaded from that URL (it sees
/// the query in `location.search`), the bare file not a test, and filters
/// that select the file or one variant.
#[test]
fn variants_are_tests_with_their_own_query() {
    let (dir, locations) = scratch("variants");
    let wpt = &locations.wpt_root;
    let page =
        |metas: &str, body: &str| format!("<!DOCTYPE html>{metas}{SCRIPTS}<script>{body}</script>");
    // The page checks the query it was loaded with against the variant.
    write(
        wpt,
        "v/mode.html",
        &page(
            "<meta name=variant content=\"?mode=open\"><meta name=variant content=\"?mode=closed\">\
             <meta name=variant content=\"?mode=open\">",
            "test(() => { \
               const mode = new URLSearchParams(location.search).get('mode'); \
               assert_in_array(mode, ['open', 'closed']); \
               assert_equals(new URL(location.href).searchParams.get('mode'), mode); \
             }, 'mode from the query');\
             test(() => assert_true(location.search.startsWith('?mode=')), 'search');",
        ),
    );
    // An empty variant is the bare file; one that is not a variant is ignored.
    write(
        wpt,
        "v/plain.html",
        &page(
            "<meta name=variant content=''><meta name=variant content='?x=1&y=a b'>\
             <meta name=variant content='nope'><meta name=variant>",
            "test(() => assert_true(location.search === '' || location.search === '?x=1&y=a%20b', \
             location.search), 'search is the variant');",
        ),
    );
    // `.window.js` / `.any.js` files take variants from their META header.
    write(
        wpt,
        "v/w.window.js",
        "// META: variant=?include=Node\n// META: variant=?exclude=Node\n\
         test(() => assert_true(['?include=Node', '?exclude=Node'].includes(location.search)), \
         'search ' + location.search);",
    );
    write(
        wpt,
        "v/fragment.any.js",
        "// META: variant=#part\ntest(() => assert_equals(location.hash, '#part'), 'hash');",
    );
    // No variants: the bare file.
    write(
        wpt,
        "v/bare.html",
        &page(
            "",
            "test(() => assert_equals(location.search, ''), 'none');",
        ),
    );
    // Worker-only files can have variants; each is a NOTRUN entry.
    write(
        wpt,
        "v/work.any.js",
        "// META: global=dedicatedworker\n// META: variant=?a\ntest(() => {});",
    );

    let entries = manifest::discover_testharness(&locations, &[]).unwrap();
    let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "v/bare.html",
            "v/fragment.any.html#part",
            "v/mode.html?mode=closed",
            "v/mode.html?mode=open",
            "v/plain.html",
            "v/plain.html?x=1&y=a%20b",
            "v/w.window.html?exclude=Node",
            "v/w.window.html?include=Node",
            "v/work.any.worker.html?a",
        ]
    );
    let by_id = |id: &str| entries.iter().find(|e| e.id == id).unwrap();
    assert_eq!(
        by_id("v/mode.html?mode=open").doc.id,
        "v/mode.html?mode=open"
    );
    assert!(
        by_id("v/plain.html")
            .notes
            .iter()
            .any(|n| n.contains("ignored variant \"nope\"")),
        "{:?}",
        by_id("v/plain.html")
    );
    assert_eq!(
        by_id("v/work.any.worker.html?a").notrun.as_deref(),
        Some("needs a worker global")
    );

    // Filters: the file selects all its variants, a variant selects itself,
    // a directory selects everything, another file selects nothing.
    let ids_of = |filters: &[&str]| -> Vec<String> {
        let f: Vec<String> = filters.iter().map(|s| s.to_string()).collect();
        manifest::discover_testharness(&locations, &f)
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect()
    };
    assert_eq!(
        ids_of(&["v/mode.html"]),
        ["v/mode.html?mode=closed", "v/mode.html?mode=open"]
    );
    assert_eq!(
        ids_of(&["v/mode.html?mode=open"]),
        ["v/mode.html?mode=open"]
    );
    assert_eq!(ids_of(&["v/w.window.html"]).len(), 2);
    assert_eq!(
        ids_of(&["v/w.window.html?include=Node"]),
        ["v/w.window.html?include=Node"]
    );
    assert_eq!(
        ids_of(&["v/fragment.any.html"]),
        ["v/fragment.any.html#part"]
    );
    assert_eq!(ids_of(&["v/mode.html?mode=nope"]).len(), 0);
    assert_eq!(ids_of(&["v"]).len(), 9);
    assert!(
        manifest::find_test(&locations, "v/mode.html?mode=closed")
            .unwrap()
            .is_some()
    );
    // `wpt show FILE`: the bare test, the only variant, or an error that
    // lists the variants to choose from; a directory and a typo are not tests.
    let found_id = |id: &str| {
        manifest::find_test(&locations, id)
            .unwrap()
            .map(|e| e.id)
            .unwrap_or_default()
    };
    assert_eq!(found_id("v/plain.html"), "v/plain.html");
    assert_eq!(found_id("v/fragment.any.html"), "v/fragment.any.html#part");
    assert_eq!(found_id("v"), "");
    for file in ["v/mode.html", "v/w.window.html"] {
        let e = manifest::find_test(&locations, file).unwrap_err();
        assert!(
            e.contains("2 variants") && e.contains(&format!("{file}?")),
            "{e}"
        );
    }
    let e = manifest::find_test(&locations, "v/mode.html?mode=nope").unwrap_err();
    assert!(e.contains("no such variant"), "{e}");

    // They run, each with its own query.
    let renderer = EngineRenderer::new(locations.clone()).unwrap();
    let mut runner = Runner::new(renderer, locations.clone());
    let results: Vec<TestResult> = entries.iter().map(|e| runner.run(e, false)).collect();
    for r in &results {
        if r.id.contains(".worker.") {
            assert_eq!(r.status, Status::NotRun, "{r:?}");
        } else {
            assert_eq!(r.status, Status::Pass, "{r:?}");
        }
    }
    let closed = find(&results, "v/mode.html?mode=closed");
    assert_eq!(closed.subtest_counts(), (2, 2));
    let _ = std::fs::remove_dir_all(dir);
}

/// What a page reports about where it was loaded from does not show the
/// checkout (the baseline would differ per checkout, and show a home
/// directory): in subtest names, messages and notes.
#[test]
fn reports_do_not_show_the_checkout() {
    let (dir, locations) = scratch("neutral");
    let wpt = &locations.wpt_root;
    let root = locations.wpt_root_url().to_string();
    let path = locations.wpt_root.display().to_string();
    write(
        wpt,
        "n/where.html",
        &format!(
            "<!DOCTYPE html>{SCRIPTS}<script>\
             test(() => assert_unreached(location.href), 'Check ' + location.href);\
             test(() => assert_equals(1, 2, '{path}/n/x'), 'plain {path}/n/x');\
             test(() => {{}}, 'long ' + 'x'.repeat(190) + ' ' + location.href);\
             </script>"
        ),
    );
    let results = run_all(&locations);
    let r = find(&results, "n/where.html");
    // The page is served from the loopback server, whose port changes from
    // run to run: the name is its WPT-style address.
    assert_eq!(
        r.subtests[0].name, "Check http://web-platform.test:8000/n/where.html",
        "{r:?}"
    );
    assert_eq!(r.subtests[1].name, "plain file:///wpt/n/x", "{r:?}");
    let long = &r.subtests[2].name;
    assert_eq!(long.chars().count(), MAX_NAME_CHARS, "{long}");
    assert_eq!(
        long,
        &cap_name(&format!(
            "long {} http://web-platform.test:8000/n/where.html",
            "x".repeat(190)
        ))
    );
    let shown = format!("{r:?}");
    assert!(!shown.contains(&root) && !shown.contains(&path), "{shown}");
    assert!(!shown.contains("127.0.0.1"), "{shown}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Tests are served over HTTP from the loopback server: they have an HTTP
/// origin, `fetch()` and XHR of their own files work, `.sub.` files and
/// `.headers` files are applied, `.any.js` documents are built by the
/// server, and a Python handler is a 404 that the test's notes name.
#[test]
fn tests_are_served_over_http() {
    let (dir, locations) = scratch("http");
    let wpt = &locations.wpt_root;
    let page = |body: &str| format!("<!DOCTYPE html>{SCRIPTS}<script>{body}</script>");
    write(wpt, "h/data.txt", "hello");
    write(
        wpt,
        "h/fetch.html",
        &page(
            "test(() => {
               assert_equals(location.protocol, 'http:');
               assert_equals(location.hostname, '127.0.0.1');
               assert_equals(location.origin, 'http://127.0.0.1:' + location.port);
             }, 'http origin');
             promise_test(async () => {
               const r = await fetch('data.txt');
               assert_equals(r.status, 200);
               assert_equals(await r.text(), 'hello');
               assert_equals((await fetch('/h/data.txt')).status, 200);
             }, 'fetch');
             promise_test(async () => {
               const r = await fetch('/h/missing.py?x=1');
               assert_equals(r.status, 404);
             }, 'python handler');
             async_test(t => {
               const x = new XMLHttpRequest();
               x.open('GET', 'data.txt');
               x.onload = t.step_func_done(() => assert_equals(x.responseText, 'hello'));
               x.send();
             }, 'xhr');
             promise_test(async () => {
               const r = await fetch(location.href);
               assert_equals(r.headers.get('x-test'), 'yes');
               assert_equals(r.headers.get('content-type'), 'text/html');
             }, 'headers file');",
        ),
    );
    write(wpt, "h/fetch.html.headers", "X-Test: yes\n");
    write(
        wpt,
        "h/sub.sub.html",
        &format!(
            "<!DOCTYPE html>{SCRIPTS}<meta name=variant content='?a=x'><script>\
             test(() => {{
               assert_equals('{{{{ports[http][0]}}}}', location.port);
               assert_equals('{{{{host}}}}', location.hostname);
               assert_equals('{{{{location[path]}}}}', location.pathname);
               assert_equals('{{{{GET[a]}}}}', 'x');
             }}, 'substitution');</script>"
        ),
    );
    write(
        wpt,
        "h/w.any.js",
        "test(() => assert_equals(location.pathname.split('/').pop(), 'w.any.html'), 'wrapper');",
    );
    write(wpt, "h/z-missing.html", &page("test(() => {}, 'x');"));
    let results = run_all(&locations);
    for id in [
        "h/fetch.html",
        "h/sub.sub.html?a=x",
        "h/w.any.html",
        "h/z-missing.html",
    ] {
        let r = find(&results, id);
        assert_eq!(r.status, Status::Pass, "{id}: {r:?}");
    }
    let r = find(&results, "h/fetch.html");
    assert!(
        r.notes
            .iter()
            .any(|n| n == "server: no Python handler for /h/missing.py"),
        "{:?}",
        r.notes
    );
    // What the server found missing is told once, to the test that asked.
    assert!(
        !find(&results, "h/z-missing.html")
            .notes
            .iter()
            .any(|n| n.starts_with("server:"))
    );
    let _ = std::fs::remove_dir_all(dir);
}
