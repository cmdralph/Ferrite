//! Replays every checked-in input through its harness on stable Rust:
//!
//! - `regressions/<target>/*`: minimized reproducers of past crashes and
//!   invariant failures (strict mode, see `src/known.rs`).
//! - `regressions/<target>/slow/*`: reproducers of hangs and super-linear
//!   blow-ups; each must also finish within [`SLOW_BUDGET`] (generous: the
//!   inputs are sized so that the buggy behaviour takes far longer and the
//!   fixed one far less).
//! - `corpus/<target>/*`: the seed corpora (a quick smoke test).
//!
//! Run with `cargo test --manifest-path fuzz/Cargo.toml --release`. A
//! reproducer whose bug is not fixed yet is listed in
//! `regressions/KNOWN_FAILING` (one `<target>/<file>` or
//! `<target>/slow/<file>` per line) and is replayed by a separate test that
//! is `#[ignore]`d until the fix lands; delete its line once it passes.

use std::collections::HashSet;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Wall-clock budget for one `slow/` reproducer (`--release`; unoptimized
/// builds get twelve times as much).
const SLOW_BUDGET: Duration = if cfg!(debug_assertions) {
    Duration::from_secs(60)
} else {
    Duration::from_secs(5)
};

struct Input {
    target: &'static str,
    /// `<target>/<file>` or `<target>/slow/<file>`.
    name: String,
    path: PathBuf,
    slow: bool,
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn known_failing() -> HashSet<String> {
    fs::read_to_string(root().join("regressions/KNOWN_FAILING"))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect()
}

fn files_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .filter(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default();
            !name.starts_with('.') && !name.ends_with(".md")
        })
        .collect();
    files.sort();
    files
}

/// Every input under `dir/<target>/` (and `dir/<target>/slow/`).
fn inputs(dir: &str) -> Vec<Input> {
    let mut out = Vec::new();
    for &(target, _) in ferrite_fuzz::TARGETS {
        let base = root().join(dir).join(target);
        for (sub, slow) in [("", false), ("slow/", true)] {
            for path in files_in(&base.join(sub)) {
                let file = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                out.push(Input {
                    target,
                    name: format!("{target}/{sub}{file}"),
                    path,
                    slow,
                });
            }
        }
    }
    out
}

/// Runs each input; returns the failures.
fn replay(inputs: &[Input]) -> Vec<String> {
    let mut failures = Vec::new();
    for input in inputs {
        let Some(harness) = ferrite_fuzz::harness(input.target) else {
            failures.push(format!("{}: unknown target", input.name));
            continue;
        };
        let data = match fs::read(&input.path) {
            Ok(d) => d,
            Err(e) => {
                failures.push(format!("{}: {e}", input.name));
                continue;
            }
        };
        let start = Instant::now();
        if catch_unwind(AssertUnwindSafe(|| harness(&data))).is_err() {
            failures.push(format!("{}: panicked", input.name));
            continue;
        }
        let elapsed = start.elapsed();
        if input.slow && elapsed > SLOW_BUDGET {
            failures.push(format!(
                "{}: took {elapsed:.2?} (budget {SLOW_BUDGET:?})",
                input.name
            ));
        }
    }
    failures
}

#[test]
fn regressions_pass() {
    // Reproducers must trigger their bug even when it is a known one.
    ferrite_fuzz::known::set_strict(true);
    let known = known_failing();
    let files: Vec<_> = inputs("regressions")
        .into_iter()
        .filter(|i| !known.contains(&i.name))
        .collect();
    let failures = replay(&files);
    assert!(failures.is_empty(), "regressions failed: {failures:#?}");
}

#[test]
#[ignore = "reproducers of open bugs; see regressions/README.md"]
fn known_failing_regressions() {
    ferrite_fuzz::known::set_strict(true);
    let known = known_failing();
    let all = inputs("regressions");
    for name in &known {
        assert!(
            all.iter().any(|i| &i.name == name),
            "KNOWN_FAILING lists {name}, which does not exist"
        );
    }
    let files: Vec<_> = all
        .into_iter()
        .filter(|i| known.contains(&i.name))
        .collect();
    let failures = replay(&files);
    assert!(failures.is_empty(), "still failing: {failures:#?}");
}

#[test]
fn seed_corpora_pass() {
    // Seeds are replayed the way the fuzzers run them: known bugs tolerated.
    ferrite_fuzz::known::set_strict(false);
    let files = inputs("corpus");
    assert!(!files.is_empty(), "no seed inputs found");
    let failures = replay(&files);
    assert!(failures.is_empty(), "seed inputs failed: {failures:#?}");
}

#[test]
fn every_target_has_seeds() {
    for &(target, _) in ferrite_fuzz::TARGETS {
        let dir = root().join("corpus").join(target);
        assert!(!files_in(&dir).is_empty(), "no seeds in {}", dir.display());
    }
}
