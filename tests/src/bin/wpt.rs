//! `wpt`: run Ferrite's reftests (the vendored WPT subset and
//! `tests/reftests`) in worker processes and track the PASS baseline.
//!
//! ```text
//! wpt run [PATHS...]             run, report per directory, fail on baseline regressions
//! wpt update-baselines [PATHS...] run, then rewrite tests/baselines/wpt-reftests.txt
//! wpt update-testing-md [--run]  regenerate the reftest section of TESTING.md
//! wpt show TEST                  render one test and its references to tests/output/show/
//! wpt list [PATHS...]            discovery only: counts and NOTRUN reasons
//! ```
//!
//! See `tests/README.md` and `wpt help`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use ferrite_tests::manifest::{self, Load, TestEntry};
use ferrite_tests::paths::Locations;
use ferrite_tests::pool::{self, PoolOptions, RunOutcome};
use ferrite_tests::render::{EngineRenderer, Renderer};
use ferrite_tests::report::{self, RunRecord};
use ferrite_tests::runner::{Runner, STALE_NOTE, Status, TestResult, describe_comparison};
use ferrite_tests::source::{self, SourceKind};

const HELP: &str = "\
wpt: Ferrite reftest runner (WPT subset in tests/data/wpt + tests/reftests)

USAGE:
    wpt run [PATHS...] [OPTIONS]            run tests; exit 1 if a baseline PASS regressed
    wpt update-baselines [PATHS...] [OPTIONS]
                                            run, then rewrite tests/baselines/wpt-reftests.txt
                                            (entries outside PATHS are kept; --last-run reuses
                                            the last full run instead of running again)
    wpt update-testing-md [--run] [OPTIONS] regenerate the reftest section of TESTING.md from
                                            the last full run (tests/output/results.json)
    wpt show TEST                           render TEST and its references into
                                            tests/output/show/TEST/ and explain the verdict
    wpt list [PATHS...] [--ids]             discovery only
    wpt worker                              (internal) worker process

PATHS are WPT paths (css/CSS2/borders, css/css-flexbox/align-content-001.htm), files or
directories on disk, or `ferrite` for tests/reftests. Default: everything.

OPTIONS:
    -j, --jobs N          worker processes (default: available cores - 1; use 3 on a shared machine)
    --timeout SECS        per-test timeout (default 10, 30 in debug builds)
    --images N|all        failure image sets to write to tests/output (default 200)
    --restart-after N     recycle each worker after N tests (default 1000)
    --no-retry            do not re-run regressed tests once before reporting them
    -v, --verbose         print every non-PASS result and the workers' stderr
";

struct Options {
    command: String,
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
                Some(id) => out.push(id),
                None if abs == locations.wpt_root => out.push(String::new()),
                None if abs == locations.reftests_dir => out.push("ferrite".into()),
                None => return Err(format!("{p}: not inside the test trees")),
            }
            continue;
        }
        let id = trimmed.trim_start_matches('/').to_string();
        if locations.path_for_id(&id).is_some_and(|p| p.exists()) {
            out.push(id);
        } else {
            return Err(format!("{p}: no such test or directory"));
        }
    }
    Ok(out)
}

fn discover(locations: &Locations, filters: &[String]) -> Result<Vec<TestEntry>, String> {
    let t = Instant::now();
    let entries = manifest::discover(locations, filters)?;
    let notrun = entries.iter().filter(|e| e.notrun.is_some()).count();
    eprintln!(
        "discovered {} reftests ({} NOTRUN) in {:.2} s",
        entries.len(),
        notrun,
        t.elapsed().as_secs_f64()
    );
    Ok(entries)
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
        "running with {} worker(s), timeout {} s",
        popts.jobs,
        popts.timeout.as_secs()
    );
    pool::run_pool(entries, locations, &popts, &mut progress)
}

/// Run, retry regressions once, save the record. Returns the record and
/// the baseline comparison.
fn run_and_record(
    locations: &Locations,
    o: &Options,
) -> Result<(RunRecord, report::BaselineDiff, Vec<String>), String> {
    let filters = filters(locations, &o.paths)?;
    let entries = discover(locations, &filters)?;
    let mut outcome = run_entries(&entries, locations, o)?;
    let baseline = report::read_baseline(&locations.baseline_file)?;
    let mut diff = report::compare_baseline(&baseline, &outcome.results, &filters);
    if o.retry && !diff.regressions.is_empty() && diff.regressions.len() <= 200 {
        eprintln!(
            "re-running {} regressed test(s) once",
            diff.regressions.len()
        );
        let ids: BTreeSet<&str> = diff.regressions.iter().map(|(id, _)| id.as_str()).collect();
        let retry: Vec<TestEntry> = entries
            .iter()
            .filter(|e| ids.contains(e.id.as_str()))
            .cloned()
            .collect();
        let retry_opts = Options {
            jobs: 1,
            verbose: false,
            ..clone_options(o)
        };
        let again = run_entries(&retry, locations, &retry_opts)?;
        for r in again.results {
            if r.status == Status::Pass
                && let Some(slot) = outcome.results.iter_mut().find(|x| x.id == r.id)
            {
                let first = slot.status;
                *slot = r;
                slot.notes
                    .push(format!("flaky: {} on the first run", first.as_str()));
            }
        }
        diff = report::compare_baseline(&baseline, &outcome.results, &filters);
    }
    let record = RunRecord {
        date: report::today(),
        paths: filters.clone(),
        jobs: o.jobs,
        wall_seconds: outcome.wall.as_secs_f64(),
        engine_paints: outcome.engine_paints,
        commit: report::git_commit(&locations.tests_dir),
        release_build: !cfg!(debug_assertions),
        results: outcome.results,
    };
    let path = results_path(locations, &filters);
    report::write_record(&path, &record)?;
    eprintln!("results written to {}", path.display());
    Ok((record, diff, filters))
}

fn clone_options(o: &Options) -> Options {
    Options {
        command: o.command.clone(),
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

/// Full runs go to `results.json` (what `update-testing-md` reads);
/// partial runs to `results-partial.json`.
fn results_path(locations: &Locations, filters: &[String]) -> PathBuf {
    if filters.is_empty() {
        locations.output_dir.join("results.json")
    } else {
        locations.output_dir.join("results-partial.json")
    }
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
    let mut slow: Vec<&TestResult> = record
        .results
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
    if !diff.new_passes.is_empty() {
        println!(
            "{} new PASS not in the baseline (run `wpt update-baselines`)",
            diff.new_passes.len()
        );
    }
    if !diff.missing.is_empty() {
        println!(
            "{} baseline entries were not found (removed tests?):",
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

fn cmd_run(locations: &Locations, o: &Options) -> Result<ExitCode, String> {
    let (record, diff, _) = run_and_record(locations, o)?;
    print_report(&record, &diff);
    Ok(if diff.regressions.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn cmd_update_baselines(locations: &Locations, o: &Options) -> Result<ExitCode, String> {
    let (record, filters) = if o.last_run {
        // Reuse the last full run instead of running again.
        let record = report::read_record(&results_path(locations, &[]))
            .map_err(|e| format!("{e} (no full run recorded; drop --last-run)"))?;
        let filters = record.paths.clone();
        (record, filters)
    } else {
        let (record, diff, filters) = run_and_record(locations, o)?;
        print_report(&record, &diff);
        (record, filters)
    };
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
    Ok(ExitCode::SUCCESS)
}

fn cmd_update_testing_md(locations: &Locations, o: &Options) -> Result<ExitCode, String> {
    if o.run_first {
        let mut full = clone_options(o);
        full.paths.clear();
        let (record, diff, _) = run_and_record(locations, &full)?;
        print_report(&record, &diff);
    }
    let record = report::read_record(&results_path(locations, &[]))
        .map_err(|e| format!("{e} (run `wpt run` over everything first, or pass --run)"))?;
    let baseline = report::read_baseline(&locations.baseline_file)?;
    let section = report::testing_md_section(&record, baseline.len());
    let doc = std::fs::read_to_string(&locations.testing_md)
        .map_err(|e| format!("{}: {e}", locations.testing_md.display()))?;
    let new = report::replace_section(&doc, &section)?;
    std::fs::write(&locations.testing_md, new)
        .map_err(|e| format!("{}: {e}", locations.testing_md.display()))?;
    println!("updated {}", locations.testing_md.display());
    Ok(ExitCode::SUCCESS)
}

fn cmd_show(locations: &Locations, o: &Options) -> Result<ExitCode, String> {
    let [path] = o.paths.as_slice() else {
        return Err("usage: wpt show TEST".into());
    };
    let ids = filters(locations, std::slice::from_ref(path))?;
    let id = ids.first().cloned().unwrap_or_default();
    let entry =
        manifest::find_test(locations, &id)?.ok_or_else(|| format!("{id} is not a reftest"))?;
    if let Some(reason) = &entry.notrun {
        println!("note: normally NOTRUN ({reason}); rendering anyway");
    }
    let dir = locations.output_dir.join("show").join(&id);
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
    for (i, doc) in entry.documents().iter().enumerate() {
        let kind = match doc.load {
            Load::Url => "loaded by URL",
            Load::PreprocessHtml => "preprocessed HTML",
            Load::PreprocessXhtml => "XML with root-relative URLs mapped",
        };
        let items = renderer
            .display_list(doc)
            .map(|(l, _)| l.items.len().to_string())
            .unwrap_or_else(|e| format!("error: {e}"));
        println!("document {i}: {} ({kind}, {items} display items)", doc.id);
        if doc.load != Load::Url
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

fn cmd_list(locations: &Locations, o: &Options) -> Result<ExitCode, String> {
    let filters = filters(locations, &o.paths)?;
    let entries = discover(locations, &filters)?;
    if o.ids {
        for e in &entries {
            match &e.notrun {
                Some(r) => println!("{} NOTRUN {r}", e.id),
                None => println!("{}", e.id),
            }
        }
        return Ok(ExitCode::SUCCESS);
    }
    let results: Vec<TestResult> = entries
        .iter()
        .map(|e| match &e.notrun {
            Some(r) => TestResult::new(&e.id, Status::NotRun, Some(r.clone())),
            None => TestResult::new(&e.id, Status::Fail, None),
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
    Ok(ExitCode::SUCCESS)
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
