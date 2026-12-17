//! `wpt`: run Ferrite's reftests and testharness.js tests (the vendored WPT
//! subset and `tests/reftests`) in worker processes and track their baselines.
//!
//! ```text
//! wpt run [PATHS...]             run, report per directory, fail on baseline regressions
//! wpt update-baselines [PATHS...] run, then rewrite the baselines in tests/baselines/
//! wpt update-testing-md [--run]  regenerate the sections of TESTING.md
//! wpt show TEST                  run one test (reftests: render it and its references)
//! wpt list [PATHS...]            discovery only: counts and NOTRUN reasons
//! ```
//!
//! `--type reftest|testharness|all` (default all) picks the kinds of tests;
//! the two are reported, counted and baselined separately.
//!
//! See `tests/README.md` and `wpt help`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use ferrite_tests::harness_report;
use ferrite_tests::manifest::{self, Load, TestEntry, TestKind};
use ferrite_tests::paths::Locations;
use ferrite_tests::pool::{self, PoolOptions, RunOutcome};
use ferrite_tests::render::{EngineRenderer, Renderer};
use ferrite_tests::report::{self, RunRecord};
use ferrite_tests::runner::{self, Runner, STALE_NOTE, Status, TestResult, describe_comparison};
use ferrite_tests::source::{self, SourceKind};
use ferrite_tests::testharness;

const HELP: &str = "\
wpt: Ferrite test runner: reftests and testharness.js tests (WPT subset in
tests/data/wpt + tests/reftests)

USAGE:
    wpt run [PATHS...] [OPTIONS]            run tests; exit 1 if a baseline entry regressed
    wpt update-baselines [PATHS...] [OPTIONS]
                                            run, then rewrite tests/baselines/wpt-reftests.txt and
                                            wpt-testharness.txt (entries outside PATHS are kept;
                                            --last-run reuses the last full run instead, and
                                            cannot be combined with PATHS)
    wpt update-testing-md [--run] [OPTIONS] regenerate the sections of TESTING.md from the last
                                            full runs (tests/output/results*.json)
    wpt show TEST                           run TEST: reftests render it and its references into
                                            tests/output/show/TEST/; testharness.js tests list their
                                            subtests
    wpt list [PATHS...] [--ids]             discovery only
    wpt worker                              (internal) worker process

PATHS are WPT paths (css/CSS2/borders, css/css-flexbox/align-content-001.htm, dom/abort/event.any.html
or its script dom/abort/event.any.js), files or directories on disk, or `ferrite` for tests/reftests.
A test file with variants is one test per variant: name the file for all of them, or one variant
(html/syntax/parsing/html5lib_url.html?file=svg). Default: everything.

`wpt run` exits 1 when a baselined test regressed (also: it is now NOTRUN) or is not found any more.

OPTIONS:
    --type reftest|testharness|all
                          which tests (default all; PATHS apply to both). Reftests and testharness.js
                          tests are run, reported and baselined separately.
    -j, --jobs N          worker processes (default: available cores - 1; use 3 on a shared machine)
    --timeout SECS        per-test timeout (default 10, 30 in debug builds)
    --images N|all        failure image sets to write to tests/output (default 200)
    --restart-after N     recycle each worker after N tests (default 1000)
    --no-retry            do not re-run regressed tests once before reporting them
    -v, --verbose         print every non-PASS result and the workers' stderr
";

/// Which kinds of tests a command works on (`--type`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kinds {
    Reftest,
    Testharness,
    All,
}

impl Kinds {
    fn reftests(self) -> bool {
        self != Kinds::Testharness
    }

    fn testharness(self) -> bool {
        self != Kinds::Reftest
    }
}

struct Options {
    command: String,
    kinds: Kinds,
    paths: Vec<String>,
    jobs: usize,
    timeout: Duration,
    max_images: usize,
    restart_after: usize,
    retry: bool,
    verbose: bool,
    run_first: bool,
    last_run: bool,
    ids: bool,
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        command: String::new(),
        kinds: Kinds::All,
        paths: Vec::new(),
        jobs: PoolOptions::default_jobs(),
        timeout: Duration::from_secs(if cfg!(debug_assertions) { 30 } else { 10 }),
        max_images: 200,
        restart_after: 1000,
        retry: true,
        verbose: false,
        run_first: false,
        last_run: false,
        ids: false,
    };
    let mut it = args.iter();
    o.command = it.next().cloned().unwrap_or_else(|| "help".into());
    let number = |v: Option<&String>, name: &str| -> Result<u64, String> {
        v.and_then(|v| v.parse::<u64>().ok())
            .ok_or_else(|| format!("{name} needs a number"))
    };
    while let Some(a) = it.next() {
        match a.as_str() {
            "-j" | "--jobs" => o.jobs = number(it.next(), "--jobs")?.clamp(1, 256) as usize,
            "--timeout" => {
                o.timeout = Duration::from_secs(number(it.next(), "--timeout")?.clamp(1, 3600))
            }
            "--images" => {
                let v = it.next();
                o.max_images = match v.map(String::as_str) {
                    Some("all") => usize::MAX,
                    _ => number(v, "--images")? as usize,
                }
            }
            "--restart-after" => {
                o.restart_after = number(it.next(), "--restart-after")?.max(1) as usize
            }
            "--type" => {
                o.kinds = match it.next().map(String::as_str) {
                    Some("reftest") => Kinds::Reftest,
                    Some("testharness") => Kinds::Testharness,
                    Some("all") => Kinds::All,
                    _ => return Err("--type needs reftest, testharness or all".into()),
                }
            }
            "--no-retry" => o.retry = false,
            "-v" | "--verbose" => o.verbose = true,
            "--run" => o.run_first = true,
            "--last-run" => o.last_run = true,
            "--ids" => o.ids = true,
            "-h" | "--help" => o.command = "help".into(),
            s if s.starts_with('-') => return Err(format!("unknown option {s}")),
            s => o.paths.push(s.to_string()),
        }
    }
    Ok(o)
}

/// Turn command-line paths into id filters.
fn filters(locations: &Locations, paths: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for p in paths {
        let trimmed = p.trim_end_matches('/');
        if trimmed == "ferrite" || trimmed.starts_with("ferrite/") {
            out.push(trimmed.to_string());
            continue;
        }
        let on_disk = Path::new(p);
        if on_disk.exists()
            && let Ok(abs) = std::fs::canonicalize(on_disk)
            && (abs.starts_with(&locations.wpt_root) || abs.starts_with(&locations.reftests_dir))
        {
            match locations.id_for_path(&abs) {
                // A `.any.js` / `.window.js` file selects the test it makes.
                Some(id) => out.push(testharness::wrapper_id(&id).unwrap_or(id)),
                None if abs == locations.wpt_root => out.push(String::new()),
                None if abs == locations.reftests_dir => out.push("ferrite".into()),
                None => return Err(format!("{p}: not inside the test trees")),
            }
            continue;
        }
        let id = trimmed.trim_start_matches('/');
        // A variant's `?query` or `#fragment` is not part of the file's
        // path: the file is looked up and turned into the id of the test it
        // makes, and the variant is appended again.
        let (file, variant) = id.split_at(id.find(['?', '#']).unwrap_or(id.len()));
        let exists = |id: &str| locations.path_for_id(id).is_some_and(|p| p.exists());
        // A wrapper id (`dom/x.any.html`) names a script that makes it, and
        // a script's own WPT path (`dom/x.any.js`) selects the test it makes.
        if exists(file) || testharness::source_id(file).is_some_and(|s| exists(&s)) {
            let file = testharness::wrapper_id(file).unwrap_or_else(|| file.to_string());
            out.push(format!("{file}{variant}"));
        } else {
            return Err(format!("{p}: no such test or directory"));
        }
    }
    Ok(out)
}

fn discover(
    locations: &Locations,
    filters: &[String],
    kinds: Kinds,
) -> Result<manifest::Discovered, String> {
    let t = Instant::now();
    let found =
        manifest::discover_kinds(locations, filters, kinds.reftests(), kinds.testharness())?;
    manifest::check_variant_filters(filters, &found)?;
    let notrun = |v: &[TestEntry]| v.iter().filter(|e| e.notrun.is_some()).count();
    if kinds.reftests() {
        eprintln!(
            "discovered {} reftests ({} NOTRUN)",
            found.reftests.len(),
            notrun(&found.reftests)
        );
    }
    if kinds.testharness() {
        eprintln!(
            "discovered {} testharness.js tests ({} NOTRUN)",
            found.testharness.len(),
            notrun(&found.testharness)
        );
    }
    eprintln!("discovery took {:.2} s", t.elapsed().as_secs_f64());
    Ok(found)
}

fn pool_options(o: &Options) -> Result<PoolOptions, String> {
    Ok(PoolOptions {
        jobs: o.jobs,
        timeout: o.timeout,
        max_images: o.max_images,
        exe: std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?,
        restart_after: o.restart_after,
        verbose: o.verbose,
        env: Vec::new(),
    })
}

fn run_entries(
    entries: &[TestEntry],
    locations: &Locations,
    o: &Options,
) -> Result<RunOutcome, String> {
    let popts = pool_options(o)?;
    let total = entries.len();
    let mut done = 0usize;
    let mut counts = report::Counts::default();
    let mut last = Instant::now();
    let verbose = o.verbose;
    let mut progress = |r: &TestResult| {
        done += 1;
        counts.add(r);
        if verbose && !matches!(r.status, Status::Pass | Status::NotRun) {
            eprintln!(
                "{:>7} {} ({} ms){}",
                r.status.as_str(),
                r.id,
                r.ms,
                r.message
                    .as_deref()
                    .map(|m| format!(": {m}"))
                    .unwrap_or_default()
            );
        }
        if last.elapsed() >= Duration::from_secs(2) || done == total {
            last = Instant::now();
            eprintln!(
                "[{done}/{total}] PASS {} FAIL {} TIMEOUT {} CRASH {} NOTRUN {}",
                counts.pass, counts.fail, counts.timeout, counts.crash, counts.notrun
            );
        }
    };
    eprintln!(
        "running {total} test(s) with {} worker(s), timeout {} s",
        popts.jobs,
        popts.timeout.as_secs()
    );
    pool::run_pool(entries, locations, &popts, &mut progress)
}

fn record_of(
    locations: &Locations,
    o: &Options,
    filters: &[String],
    outcome: RunOutcome,
) -> RunRecord {
    RunRecord {
        date: report::today(),
        paths: filters.to_vec(),
        jobs: o.jobs,
        wall_seconds: outcome.wall.as_secs_f64(),
        engine_paints: outcome.engine_paints,
        commit: report::git_commit(&locations.tests_dir),
        release_build: !cfg!(debug_assertions),
        results: outcome.results,
    }
}

/// The options of the single-worker re-run of regressed tests.
fn retry_options(o: &Options) -> Options {
    Options {
        jobs: 1,
        verbose: false,
        ..clone_options(o)
    }
}

/// The entries of `entries` named by `ids`.
fn entries_named(entries: &[TestEntry], ids: &BTreeSet<&str>) -> Vec<TestEntry> {
    entries
        .iter()
        .filter(|e| ids.contains(e.id.as_str()))
        .cloned()
        .collect()
}

/// Name each test whose first result a clean re-run replaced: a regression
/// that does not repeat is not dropped silently.
fn print_flaky(flaky: &[report::Flaky]) {
    if flaky.is_empty() {
        return;
    }
    eprintln!(
        "{} test(s) regressed on the first run and not on the re-run (their first result is \
         replaced; flaky):",
        flaky.len()
    );
    for f in flaky {
        eprintln!("  {}", f.line());
    }
}

/// Run reftests, retry regressions once, save the record.
fn run_reftests(
    entries: &[TestEntry],
    locations: &Locations,
    o: &Options,
    filters: &[String],
) -> Result<(RunRecord, report::BaselineDiff), String> {
    let mut outcome = run_entries(entries, locations, o)?;
    let baseline = report::read_baseline(&locations.baseline_file)?;
    let mut diff = report::compare_baseline(&baseline, &outcome.results, filters);
    if o.retry && !diff.regressions.is_empty() && diff.regressions.len() <= 200 {
        eprintln!(
            "re-running {} regressed reftest(s) once",
            diff.regressions.len()
        );
        let ids: BTreeSet<&str> = diff.regressions.iter().map(|(id, _)| id.as_str()).collect();
        let retry = entries_named(entries, &ids);
        let again = run_entries(&retry, locations, &retry_options(o))?;
        let flaky = report::replace_flaky(&mut outcome.results, again.results, |r| {
            r.status == Status::Pass
        });
        print_flaky(&flaky);
        diff = report::compare_baseline(&baseline, &outcome.results, filters);
    }
    let record = record_of(locations, o, filters, outcome);
    let path = results_path(locations, filters, TestKind::Reftest);
    report::write_record(&path, &record)?;
    eprintln!("results written to {}", path.display());
    Ok((record, diff))
}

/// Run testharness.js tests, retry regressions once, save the record.
fn run_harness_tests(
    entries: &[TestEntry],
    locations: &Locations,
    o: &Options,
    filters: &[String],
) -> Result<(RunRecord, harness_report::HarnessDiff), String> {
    let mut outcome = run_entries(entries, locations, o)?;
    let baseline = harness_report::read_baseline(&locations.harness_baseline_file)?;
    let mut diff = harness_report::compare_baseline(&baseline, &outcome.results, filters);
    if o.retry && !diff.regressions.is_empty() && diff.regressions.len() <= 200 {
        eprintln!(
            "re-running {} regressed testharness.js test(s) once",
            diff.regressions.len()
        );
        let ids: BTreeSet<&str> = diff.regressions.iter().map(|(id, _)| id.as_str()).collect();
        let retry = entries_named(entries, &ids);
        let again = run_entries(&retry, locations, &retry_options(o))?;
        // The re-run replaces the first result when it no longer regresses.
        let flaky = report::replace_flaky(&mut outcome.results, again.results, |r| {
            harness_report::rerun_is_clean(&baseline, r)
        });
        print_flaky(&flaky);
        diff = harness_report::compare_baseline(&baseline, &outcome.results, filters);
    }
    let record = record_of(locations, o, filters, outcome);
    let path = results_path(locations, filters, TestKind::Testharness);
    report::write_record(&path, &record)?;
    eprintln!("results written to {}", path.display());
    Ok((record, diff))
}

/// What a run produced, per kind.
struct Run {
    filters: Vec<String>,
    reftests: Option<(RunRecord, report::BaselineDiff)>,
    harness: Option<(RunRecord, harness_report::HarnessDiff)>,
}

/// Discover, run the kinds asked for (reftests first), retry regressions
/// once, save the records.
fn run_and_record(locations: &Locations, o: &Options) -> Result<Run, String> {
    let filters = filters(locations, &o.paths)?;
    let found = discover(locations, &filters, o.kinds)?;
    let reftests = if o.kinds.reftests() {
        Some(run_reftests(&found.reftests, locations, o, &filters)?)
    } else {
        None
    };
    let harness = if o.kinds.testharness() {
        Some(run_harness_tests(
            &found.testharness,
            locations,
            o,
            &filters,
        )?)
    } else {
        None
    };
    Ok(Run {
        filters,
        reftests,
        harness,
    })
}

fn clone_options(o: &Options) -> Options {
    Options {
        command: o.command.clone(),
        kinds: o.kinds,
        paths: o.paths.clone(),
        jobs: o.jobs,
        timeout: o.timeout,
        max_images: o.max_images,
        restart_after: o.restart_after,
        retry: o.retry,
        verbose: o.verbose,
        run_first: o.run_first,
        last_run: o.last_run,
        ids: o.ids,
    }
}

/// Full runs go to `results.json` (reftests) and `results-testharness.json`
/// (what `update-testing-md` reads); partial runs to the `-partial` files.
fn results_path(locations: &Locations, filters: &[String], kind: TestKind) -> PathBuf {
    let name = match (kind, filters.is_empty()) {
        (TestKind::Reftest, true) => "results.json",
        (TestKind::Reftest, false) => "results-partial.json",
        (TestKind::Testharness, true) => "results-testharness.json",
        (TestKind::Testharness, false) => "results-testharness-partial.json",
    };
    locations.output_dir.join(name)
}

fn print_report(record: &RunRecord, diff: &report::BaselineDiff) {
    println!("{}", report::console_summary(&record.results, 3));
    let (_, total) = report::summarize(&record.results, 1);
    println!(
        "{} tests in {:.1} s ({} worker(s), {} build)",
        total.total(),
        record.wall_seconds,
        record.jobs,
        if record.release_build {
            "release"
        } else {
            "debug"
        }
    );
    match record.engine_paints {
        Some(false) => println!(
            "engine canary: BLANK (the engine painted nothing); {} all-blank tests counted as FAIL",
            total.blank
        ),
        Some(true) => println!(
            "engine canary: paints; {} PASS rest on blank-vs-blank equality",
            total.blank_pass
        ),
        None => {}
    }
    let stale: Vec<&str> = record
        .results
        .iter()
        .filter(|r| r.notes.iter().any(|n| n.starts_with(STALE_NOTE)))
        .map(|r| r.id.as_str())
        .collect();
    if !stale.is_empty() {
        println!(
            "STALE: {} scripted test(s) render differently from a fresh layout:",
            stale.len()
        );
        for id in &stale {
            println!("  {id}");
        }
    }
    let reasons = report::notrun_reasons(&record.results);
    if !reasons.is_empty() {
        let parts: Vec<String> = reasons.iter().map(|(r, n)| format!("{r} {n}")).collect();
        println!("NOTRUN: {}", parts.join(", "));
    }
    let compat = report::top_compat(&record.results, 8);
    if !compat.is_empty() {
        let parts: Vec<String> = compat.iter().map(|(r, n)| format!("{r} ({n})")).collect();
        println!(
            "top compat reports in non-passing tests: {}",
            parts.join(", ")
        );
    }
    print_slowest(&record.results);
    if !diff.new_passes.is_empty() {
        println!(
            "{} new PASS not in the baseline (run `wpt update-baselines`)",
            diff.new_passes.len()
        );
    }
    if !diff.missing.is_empty() {
        println!(
            "{} baseline entries were not found (tests removed from discovery; this fails the run, \
             `wpt update-baselines` drops them):",
            diff.missing.len()
        );
        for id in diff.missing.iter().take(20) {
            println!("  {id}");
        }
    }
    if !diff.regressions.is_empty() {
        println!(
            "REGRESSIONS: {} baseline PASS no longer pass:",
            diff.regressions.len()
        );
        for (id, status) in &diff.regressions {
            let msg = record
                .results
                .iter()
                .find(|r| &r.id == id)
                .and_then(|r| r.message.clone())
                .unwrap_or_default();
            println!("  {} {id} {msg}", status.as_str());
        }
    }
}

fn print_slowest(results: &[TestResult]) {
    let mut slow: Vec<&TestResult> = results
        .iter()
        .filter(|r| r.status != Status::NotRun)
        .collect();
    slow.sort_by_key(|r| std::cmp::Reverse(r.ms));
    if let Some(s) = slow.first().filter(|s| s.ms > 0) {
        let parts: Vec<String> = slow
            .iter()
            .take(5)
            .map(|r| format!("{} {} ms", r.id, r.ms))
            .collect();
        let run: Vec<u64> = slow.iter().map(|r| r.ms).collect();
        let sum: u64 = run.iter().sum();
        println!(
            "per test: mean {:.1} ms, slowest {} ms; slowest: {}",
            sum as f64 / run.len().max(1) as f64,
            s.ms,
            parts.join(", ")
        );
    }
}

fn print_harness_report(record: &RunRecord, diff: &harness_report::HarnessDiff) {
    println!("testharness.js tests:");
    println!("{}", harness_report::console_summary(&record.results, 3));
    let (_, total) = harness_report::summarize(&record.results, 1);
    println!(
        "{} tests ({} run) in {:.1} s ({} worker(s), {} build)",
        total.tests.total(),
        total.tests.run(),
        record.wall_seconds,
        record.jobs,
        if record.release_build {
            "release"
        } else {
            "debug"
        }
    );
    let reasons = report::notrun_reasons(&record.results);
    if !reasons.is_empty() {
        let parts: Vec<String> = reasons.iter().map(|(r, n)| format!("{r} {n}")).collect();
        println!("NOTRUN: {}", parts.join(", "));
    }
    let causes = harness_report::failure_causes(&record.results, 10);
    if !causes.is_empty() {
        println!("top causes of failing subtests:");
        for (cause, n, example) in &causes {
            println!("  {n:>6}  {cause}   (e.g. {example})");
        }
    }
    print_slowest(&record.results);
    if !diff.new_tests.is_empty() {
        println!(
            "{} test(s) not in the baseline (run `wpt update-baselines`)",
            diff.new_tests.len()
        );
    }
    if diff.improved > 0 {
        println!(
            "{} test(s) pass more subtests than the baseline says (run `wpt update-baselines`)",
            diff.improved
        );
    }
    if !diff.missing.is_empty() {
        println!(
            "{} baseline entries were not found (tests removed from discovery; this fails the run, \
             `wpt update-baselines` drops them):",
            diff.missing.len()
        );
        for id in diff.missing.iter().take(20) {
            println!("  {id}");
        }
    }
    if !diff.regressions.is_empty() {
        println!(
            "REGRESSIONS: {} testharness.js test(s) are worse than the baseline:",
            diff.regressions.len()
        );
        for (id, why) in &diff.regressions {
            println!("  {id}: {why}");
        }
    }
}

fn cmd_run(locations: &Locations, o: &Options) -> Result<ExitCode, String> {
    let run = run_and_record(locations, o)?;
    let mut regressed = false;
    if let Some((record, diff)) = &run.reftests {
        print_report(record, diff);
        regressed |= diff.fails();
    }
    if let Some((record, diff)) = &run.harness {
        print_harness_report(record, diff);
        regressed |= diff.fails();
    }
    Ok(if regressed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

/// `--last-run` takes the baselines from the last *full* run, and so cannot
/// be limited to PATHS: the rest of the run would be written to the
/// baselines as well, including the regressions the user did not look at.
fn check_last_run(o: &Options) -> Result<(), String> {
    if o.last_run && !o.paths.is_empty() {
        return Err(format!(
            "--last-run takes the baselines from the last full run and cannot be limited to \
             PATHS ({}); drop --last-run to run just those paths, or drop the paths to take \
             the whole run",
            o.paths.join(" ")
        ));
    }
    Ok(())
}

fn cmd_update_baselines(locations: &Locations, o: &Options) -> Result<ExitCode, String> {
    check_last_run(o)?;
    // The records to take the baselines from, per kind, and their scope.
    let mut reftests: Option<(RunRecord, Vec<String>)> = None;
    let mut harness: Option<(RunRecord, Vec<String>)> = None;
    if o.last_run {
        // Reuse the last full runs instead of running again.
        let read = |kind: TestKind| {
            report::read_record(&results_path(locations, &[], kind))
                .map_err(|e| format!("{e} (no full run recorded; drop --last-run)"))
        };
        if o.kinds.reftests() {
            let record = read(TestKind::Reftest)?;
            let scope = record.paths.clone();
            reftests = Some((record, scope));
        }
        if o.kinds.testharness() {
            let record = read(TestKind::Testharness)?;
            let scope = record.paths.clone();
            harness = Some((record, scope));
        }
    } else {
        let run = run_and_record(locations, o)?;
        if let Some((record, diff)) = run.reftests {
            print_report(&record, &diff);
            reftests = Some((record, run.filters.clone()));
        }
        if let Some((record, diff)) = run.harness {
            print_harness_report(&record, &diff);
            harness = Some((record, run.filters.clone()));
        }
    }
    if let Some((record, filters)) = reftests {
        let baseline = report::read_baseline(&locations.baseline_file)?;
        let updated = report::updated_baseline(&baseline, &record.results, &filters);
        report::write_baseline(&locations.baseline_file, &updated)?;
        let added = updated.difference(&baseline).count();
        let removed = baseline.difference(&updated).count();
        println!(
            "{}: {} PASS (+{added}, -{removed})",
            locations.baseline_file.display(),
            updated.len()
        );
    }
    if let Some((record, filters)) = harness {
        let baseline = harness_report::read_baseline(&locations.harness_baseline_file)?;
        let updated = harness_report::updated_baseline(&baseline, &record.results, &filters);
        harness_report::write_baseline(&locations.harness_baseline_file, &updated)?;
        let passing = |b: &harness_report::Baseline| b.values().map(|e| e.passed).sum::<usize>();
        println!(
            "{}: {} tests, {} passing subtests (was {} tests, {})",
            locations.harness_baseline_file.display(),
            updated.len(),
            passing(&updated),
            baseline.len(),
            passing(&baseline)
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_update_testing_md(locations: &Locations, o: &Options) -> Result<ExitCode, String> {
    if o.run_first {
        let mut full = clone_options(o);
        full.paths.clear();
        let run = run_and_record(locations, &full)?;
        if let Some((record, diff)) = &run.reftests {
            print_report(record, diff);
        }
        if let Some((record, diff)) = &run.harness {
            print_harness_report(record, diff);
        }
    }
    let mut doc = std::fs::read_to_string(&locations.testing_md)
        .map_err(|e| format!("{}: {e}", locations.testing_md.display()))?;
    let mut updated = 0usize;
    let hint = "(run `wpt run` over everything first, or pass --run)";
    if o.kinds.reftests() {
        match report::read_record(&results_path(locations, &[], TestKind::Reftest)) {
            Ok(record) => {
                let baseline = report::read_baseline(&locations.baseline_file)?;
                let section = report::testing_md_section(&record, baseline.len());
                doc = report::replace_section(&doc, &section)?;
                updated += 1;
            }
            Err(e) if o.kinds == Kinds::Reftest => return Err(format!("{e} {hint}")),
            Err(e) => eprintln!("reftest section not updated: {e}"),
        }
    }
    if o.kinds.testharness() {
        match report::read_record(&results_path(locations, &[], TestKind::Testharness)) {
            Ok(record) => {
                let baseline = harness_report::read_baseline(&locations.harness_baseline_file)?;
                let section = harness_report::testing_md_section(&record, baseline.len());
                doc = report::replace_section_between(
                    &doc,
                    &section,
                    harness_report::BEGIN_MARKER,
                    harness_report::END_MARKER,
                )?;
                updated += 1;
            }
            Err(e) if o.kinds == Kinds::Testharness => return Err(format!("{e} {hint}")),
            Err(e) => eprintln!("testharness section not updated: {e}"),
        }
    }
    if updated == 0 {
        return Err(format!("no full run recorded {hint}"));
    }
    std::fs::write(&locations.testing_md, doc)
        .map_err(|e| format!("{}: {e}", locations.testing_md.display()))?;
    println!("updated {}", locations.testing_md.display());
    Ok(ExitCode::SUCCESS)
}

/// The directory `wpt show` writes the files of test `id` to. A variant's
/// query can hold `/` and `..` (it is page-independent text from a test
/// file), so only the file part of the id keeps its directories; the
/// variant becomes part of the last name.
fn show_dir(locations: &Locations, id: &str) -> PathBuf {
    let (file, variant) = id.split_at(id.find(['?', '#']).unwrap_or(id.len()));
    let variant: String = variant
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._=&%-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    locations
        .output_dir
        .join("show")
        .join(format!("{file}{variant}"))
}

fn cmd_show(locations: &Locations, o: &Options) -> Result<ExitCode, String> {
    let [path] = o.paths.as_slice() else {
        return Err("usage: wpt show TEST".into());
    };
    let ids = filters(locations, std::slice::from_ref(path))?;
    let id = ids.first().cloned().unwrap_or_default();
    let entry = manifest::find_test(locations, &id)?
        .ok_or_else(|| format!("{id} is not a reftest or a testharness.js test"))?;
    if let Some(reason) = &entry.notrun {
        println!("note: normally NOTRUN ({reason}); running anyway");
    }
    let dir = show_dir(locations, &id);
    let _ = std::fs::remove_dir_all(&dir);
    let mut renderer = EngineRenderer::new(locations.clone())?;
    println!(
        "engine canary: {}",
        if renderer.engine_paints() {
            "paints"
        } else {
            "BLANK"
        }
    );
    if entry.kind == TestKind::Testharness {
        return show_testharness(locations, renderer, &entry, &dir);
    }
    for (i, doc) in entry.documents().iter().enumerate() {
        let kind = match doc.load {
            Load::Url => "loaded by URL",
            Load::PreprocessHtml => "preprocessed HTML",
            Load::PreprocessXhtml => "XML with root-relative URLs mapped",
            Load::Http => "served by the loopback server",
        };
        let items = renderer
            .display_list(doc)
            .map(|(l, _)| l.items.len().to_string())
            .unwrap_or_else(|e| format!("error: {e}"));
        println!("document {i}: {} ({kind}, {items} display items)", doc.id);
        if matches!(doc.load, Load::PreprocessHtml | Load::PreprocessXhtml)
            && let Some(p) = locations.path_for_id(&doc.id)
            && let Ok(bytes) = std::fs::read(&p)
        {
            let (text, kind) = if doc.load == Load::PreprocessXhtml {
                (source::decode_xml(&bytes), SourceKind::Xhtml)
            } else {
                (source::decode_html(&bytes).0, SourceKind::Html)
            };
            let pre = source::preprocess(&text, kind, Some(locations));
            let _ = std::fs::create_dir_all(&dir);
            let ext = if kind == SourceKind::Xhtml {
                "xml"
            } else {
                "html"
            };
            let name = if i == 0 {
                format!("test.preprocessed.{ext}")
            } else {
                format!("ref-{i}.preprocessed.{ext}")
            };
            let _ = std::fs::write(dir.join(name), pre.html);
        }
    }
    let mut runner = Runner::new(renderer, locations.clone());
    let result = runner.show(&entry, &dir)?;
    println!("{} {}", result.status.as_str(), result.id);
    if let Some(m) = &result.message {
        println!("  {m}");
    }
    for c in &result.comparisons {
        println!("  {}", describe_comparison(c));
    }
    for n in &result.notes {
        println!("  note: {n}");
    }
    for c in &result.compat {
        println!("  compat: {c}");
    }
    println!("images: {}", dir.display());
    Ok(ExitCode::SUCCESS)
}

/// `wpt show` for a testharness.js test: run it, list its subtests, write
/// the result and the source the engine was given.
fn show_testharness(
    locations: &Locations,
    renderer: EngineRenderer,
    entry: &TestEntry,
    dir: &Path,
) -> Result<ExitCode, String> {
    let mut entry = entry.clone();
    entry.notrun = None;
    let mut runner = Runner::new(renderer, locations.clone());
    let result = runner.run(&entry, false);
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    std::fs::write(dir.join("result.txt"), runner::result_text(&result))
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    println!("{} {}", result.status.as_str(), result.id);
    if let Some(h) = result.harness {
        let (passed, total) = result.subtest_counts();
        println!("  harness {}: {passed}/{total} subtests pass", h.as_str());
    }
    if let Some(m) = &result.message {
        println!("  {m}");
    }
    for t in &result.subtests {
        let detail = t
            .message
            .as_deref()
            .map(|m| format!(" -- {m}"))
            .unwrap_or_default();
        println!("  {:<7} {}{detail}", t.status.as_str(), t.name);
    }
    for n in &result.notes {
        println!("  note: {n}");
    }
    for c in &result.compat {
        println!("  compat: {c}");
    }
    println!("result: {}", dir.join("result.txt").display());
    Ok(ExitCode::SUCCESS)
}

fn cmd_list(locations: &Locations, o: &Options) -> Result<ExitCode, String> {
    let filters = filters(locations, &o.paths)?;
    let found = discover(locations, &filters, o.kinds)?;
    let lists: Vec<(&str, &Vec<TestEntry>)> = [
        (o.kinds.reftests(), "reftests", &found.reftests),
        (
            o.kinds.testharness(),
            "testharness.js tests",
            &found.testharness,
        ),
    ]
    .into_iter()
    .filter(|(wanted, _, _)| *wanted)
    .map(|(_, name, list)| (name, list))
    .collect();
    if o.ids {
        for (_, entries) in &lists {
            for e in *entries {
                match &e.notrun {
                    Some(r) => println!("{} NOTRUN {r}", e.id),
                    None => println!("{}", e.id),
                }
            }
        }
        return Ok(ExitCode::SUCCESS);
    }
    for (name, entries) in lists {
        println!("== {name}");
        list_summary(entries, name == "reftests");
    }
    Ok(ExitCode::SUCCESS)
}

/// The tests that are a `.any.js` / `.window.js` wrapper document. A worker
/// test made from such a file (NOTRUN, `x.any.worker.html`) has none.
fn wrapper_documents(entries: &[TestEntry]) -> usize {
    entries
        .iter()
        .filter(|e| e.doc.load == Load::Http && testharness::script_id(&e.id).is_some())
        .count()
}

fn list_summary(entries: &[TestEntry], reftests: bool) {
    let results: Vec<TestResult> = entries
        .iter()
        .map(|e| match &e.notrun {
            Some(r) => TestResult::for_entry(e, Status::NotRun, Some(r.clone())),
            None => TestResult::for_entry(e, Status::Fail, None),
        })
        .collect();
    let (groups, total) = report::summarize(&results, 3);
    for (g, c) in &groups {
        println!("{g:<48} {:>6} tests {:>6} runnable", c.total(), c.run());
    }
    println!(
        "{:<48} {:>6} tests {:>6} runnable",
        "TOTAL",
        total.total(),
        total.run()
    );
    for (r, n) in report::notrun_reasons(&results) {
        println!("NOTRUN {r}: {n}");
    }
    if !reftests {
        println!(
            ".any.js / .window.js wrapper documents: {}",
            wrapper_documents(entries)
        );
        let variants = entries.iter().filter(|e| e.id.contains(['?', '#'])).count();
        println!("variants (one test each, id with ?query): {variants}");
        return;
    }
    let count = |p: &dyn Fn(&TestEntry) -> bool| entries.iter().filter(|e| p(e)).count();
    println!(
        "XML documents with root-relative URLs mapped: {}",
        count(&|e| e
            .documents()
            .iter()
            .any(|d| d.load == Load::PreprocessXhtml))
    );
    println!(
        "with reference chains: {}",
        count(&|e| e.notes.iter().any(|n| n == "reference chain"))
    );
    println!("with several references: {}", count(&|e| e.refs.len() > 1));
    println!(
        "with fuzzy annotations: {}",
        count(&|e| e
            .refs
            .iter()
            .any(|r| r.fuzzy != ferrite_tests::fuzzy::Fuzzy::EXACT))
    );
    println!(
        "preprocessed HTML (root-relative URLs): {}",
        count(&|e| e.documents().iter().any(|d| d.load == Load::PreprocessHtml))
    );
    let malformed = count(&|e| {
        e.notes
            .iter()
            .any(|n| n.starts_with("ignored malformed fuzzy"))
    });
    println!("with malformed fuzzy annotations: {malformed}");
}

/// Everything runs on a thread with a tab's stack, which
/// [`ferrite_engine::HeadlessPage`] needs for layout and script.
fn main() -> ExitCode {
    let runner = std::thread::Builder::new()
        .name("wpt-main".into())
        .stack_size(ferrite_engine::TAB_STACK_SIZE)
        .spawn(run);
    match runner.map(std::thread::JoinHandle::join) {
        Ok(Ok(code)) => code,
        // The panic hook has printed the message.
        Ok(Err(_)) => ExitCode::from(101),
        Err(e) => {
            eprintln!("wpt: cannot start the main thread: {e}");
            ExitCode::from(2)
        }
    }
}

fn run() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let o = match parse_args(&args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("wpt: {e}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    if o.command == "worker" {
        return match pool::worker_main() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("wpt worker: {e}");
                ExitCode::from(3)
            }
        };
    }
    let locations = match Locations::from_env() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("wpt: {e}");
            return ExitCode::from(2);
        }
    };
    let result = match o.command.as_str() {
        "run" => cmd_run(&locations, &o),
        "update-baselines" => cmd_update_baselines(&locations, &o),
        "update-testing-md" => cmd_update_testing_md(&locations, &o),
        "show" => cmd_show(&locations, &o),
        "list" => cmd_list(&locations, &o),
        "help" => {
            print!("{HELP}");
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("unknown command {other}\n\n{HELP}")),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("wpt: {e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    /// Naming a `.any.js` / `.window.js` / `.worker.js` file by its WPT path
    /// selects the test it makes, as naming it on disk does; a variant's
    /// query is kept, so that it selects that variant.
    #[test]
    fn scripts_and_variants_name_the_tests_they_make() {
        let l = Locations::from_env().unwrap();
        let f = |p: &str| filters(&l, &args(&[p])).unwrap();
        assert_eq!(f("dom/abort/event.any.js"), ["dom/abort/event.any.html"]);
        assert_eq!(f("dom/abort/event.any.html"), ["dom/abort/event.any.html"]);
        assert_eq!(
            f("dom/events/event-global.worker.js"),
            ["dom/events/event-global.worker.html"]
        );
        assert_eq!(
            f("dom/idlharness.window.js"),
            ["dom/idlharness.window.html"]
        );
        assert_eq!(
            f("html/syntax/parsing/html5lib_url.html?file=svg"),
            ["html/syntax/parsing/html5lib_url.html?file=svg"]
        );
        assert_eq!(
            f("dom/idlharness.window.html?include=Node"),
            ["dom/idlharness.window.html?include=Node"]
        );
        assert!(filters(&l, &args(&["dom/abort/nothing.any.js"])).is_err());
        // The same on disk.
        let on_disk = l.wpt_root.join("dom/abort/event.any.js");
        assert_eq!(
            filters(&l, &[on_disk.display().to_string()]).unwrap(),
            ["dom/abort/event.any.html"]
        );
        // And discovery agrees: the filter selects the 1 test, not 0.
        let found = manifest::discover_kinds(&l, &f("dom/abort/event.any.js"), true, true).unwrap();
        assert_eq!(found.testharness.len(), 1);
    }

    /// A `?query` on a script's path names the variant of the test it makes;
    /// one that names no discovered test is an error, not a run of nothing.
    #[test]
    fn a_variant_that_does_not_exist_is_an_error() {
        let l = Locations::from_env().unwrap();
        let found = |p: &str| -> Result<manifest::Discovered, String> {
            discover(&l, &filters(&l, &args(&[p]))?, Kinds::All)
        };
        // Script path and query together.
        assert_eq!(
            filters(&l, &args(&["dom/idlharness.window.js?include=Node"])).unwrap(),
            ["dom/idlharness.window.html?include=Node"]
        );
        let ok = found("dom/idlharness.window.js?include=Node").unwrap();
        assert_eq!(ok.testharness.len(), 1);
        assert_eq!(
            ok.testharness[0].id,
            "dom/idlharness.window.html?include=Node"
        );
        assert_eq!(
            found("html/syntax/parsing/html5lib_url.html?file=svg")
                .unwrap()
                .testharness
                .len(),
            1
        );
        // A typo, a file without variants, a script's variant that is not.
        for bad in [
            "html/syntax/parsing/html5lib_url.html?file=svgg",
            "dom/abort/event.any.html?x",
            "dom/idlharness.window.js?include=Nod",
            "dom/idlharness.window.html#frag",
        ] {
            let e = found(bad)
                .err()
                .unwrap_or_else(|| panic!("{bad} selected nothing, no error"));
            assert!(e.contains("no such variant"), "{bad}: {e}");
        }
        // The variants' file still selects all of them.
        assert_eq!(
            found("dom/idlharness.window.js").unwrap().testharness.len(),
            2
        );
    }

    /// The wrapper count of `wpt list` counts window wrapper documents, not
    /// the NOTRUN entries of worker tests made from `.any.js` files.
    #[test]
    fn worker_tests_are_not_wrapper_documents() {
        let l = Locations::from_env().unwrap();
        let paths = [
            "dom/abort/event.any.js",
            "dom/idlharness.any.js",
            "dom/events/event-global.worker.js",
        ];
        let f = filters(&l, &args(&paths)).unwrap();
        let found = manifest::discover_kinds(&l, &f, false, true).unwrap();
        let notrun: Vec<&str> = found
            .testharness
            .iter()
            .filter(|e| e.notrun.is_some())
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(notrun.len(), 4, "{notrun:?}");
        assert_eq!(found.testharness.len(), 5);
        assert_eq!(wrapper_documents(&found.testharness), 1);
    }

    /// A variant's query cannot send `wpt show` out of its output directory
    /// (it deletes and recreates the directory).
    #[test]
    fn show_directories_stay_inside_the_output_directory() {
        let l = Locations::from_env().unwrap();
        let base = l.output_dir.join("show");
        for id in [
            "dom/a.html?x=../../..",
            "dom/a.html?x=/../../b",
            "dom/a.html#../../..",
            "dom/a.html?..",
        ] {
            let dir = show_dir(&l, id);
            assert!(dir.starts_with(&base), "{id}: {dir:?}");
            let rel = dir.strip_prefix(&base).unwrap();
            assert!(
                rel.components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))),
                "{id}: {dir:?}"
            );
            assert_eq!(rel.parent(), Some(Path::new("dom")), "{id}: {dir:?}");
        }
        assert_eq!(show_dir(&l, "dom/a.html"), base.join("dom/a.html"));
    }

    /// `--last-run` reuses a whole run: it cannot be limited to paths, and
    /// says so instead of writing everything.
    #[test]
    fn last_run_cannot_be_limited_to_paths() {
        let o = parse_args(&args(&["update-baselines", "dom", "--last-run"])).unwrap();
        let e = check_last_run(&o).unwrap_err();
        assert!(e.contains("--last-run") && e.contains("dom"), "{e}");
        assert!(
            check_last_run(&parse_args(&args(&["update-baselines", "--last-run"])).unwrap())
                .is_ok()
        );
        assert!(check_last_run(&parse_args(&args(&["update-baselines", "dom"])).unwrap()).is_ok());
    }
}
