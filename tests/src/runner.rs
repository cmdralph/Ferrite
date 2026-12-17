//! Running one reftest: render the test and its references, compare, and
//! decide the status.
//!
//! # Pass condition
//!
//! WPT "Reftests › Multiple references": if a document has match
//! references, at least one must match; if it has mismatch references, all
//! must mismatch. A comparison with a reference that has references of its
//! own (a **chain**) only holds when that reference passes in turn, by the
//! same rule (wptrunner continues its depth-first search into the
//! reference's references after a comparison holds). Comparisons use the
//! fuzzy allowance of the left-hand document for that reference
//! ([`crate::fuzzy`]).
//!
//! # Blank renders
//!
//! An engine that paints nothing renders every document as the blank white
//! canvas, and then every `rel=match` test "passes". Many references are
//! legitimately blank ("the test passes if there is no red"), so blank
//! equality cannot simply be rejected. The rule:
//!
//! - Each renderer renders a canary page that must paint a box
//!   ([`crate::render::CANARY_HTML`]). If the canary comes out blank, the
//!   engine is not painting, and a test whose renders are *all* blank is
//!   **FAIL** ("blank render; canary blank") whatever the comparison says.
//! - If the canary paints, all-blank tests are judged normally, and
//!   [`TestResult::blank`] flags them so the report can count PASSes that
//!   rest on blank-vs-blank equality separately for a sanity check.

use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use ferrite_compositor::software::Rgba8Image;
use serde::{Deserialize, Serialize};

use crate::compare::{Difference, diff_image, difference};
use crate::fuzzy::Fuzzy;
use crate::manifest::{Doc, RefNode, Relation, TestEntry, TestKind};
use crate::paths::Locations;
use crate::render::{RenderError, Rendered, Renderer};
use crate::testharness::{HarnessStatus, Subtest};

/// A test's outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Status {
    #[serde(rename = "PASS")]
    Pass,
    #[serde(rename = "FAIL")]
    Fail,
    #[serde(rename = "TIMEOUT")]
    Timeout,
    #[serde(rename = "CRASH")]
    Crash,
    #[serde(rename = "NOTRUN")]
    NotRun,
}

impl Status {
    pub const ALL: [Status; 5] = [
        Status::Pass,
        Status::Fail,
        Status::Timeout,
        Status::Crash,
        Status::NotRun,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Status::Pass => "PASS",
            Status::Fail => "FAIL",
            Status::Timeout => "TIMEOUT",
            Status::Crash => "CRASH",
            Status::NotRun => "NOTRUN",
        }
    }
}

/// One comparison made while evaluating a test.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comparison {
    pub left: String,
    pub right: String,
    pub relation: Relation,
    pub fuzzy: Fuzzy,
    pub difference: Difference,
    /// Whether the relation holds for this pair (ignoring chains).
    pub holds: bool,
    /// Both sides rendered blank.
    pub blank: bool,
}

/// The result of one test.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestResult {
    pub id: String,
    #[serde(default)]
    pub kind: TestKind,
    pub status: Status,
    pub message: Option<String>,
    /// Every document rendered for the test was blank.
    pub blank: bool,
    pub comparisons: Vec<Comparison>,
    /// Compatibility reports of the test's documents (`area: feature`).
    pub compat: Vec<String>,
    pub notes: Vec<String>,
    /// Wall time in milliseconds.
    pub ms: u64,
    /// Where failure images were written.
    pub images: Option<String>,
    /// testharness.js tests: the harness's own status (`None` for reftests
    /// and for tests that never got to run).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessStatus>,
    /// testharness.js tests: the subtests, in the order the harness lists them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtests: Vec<Subtest>,
}

impl TestResult {
    pub fn new(id: &str, status: Status, message: Option<String>) -> Self {
        Self {
            id: id.to_string(),
            kind: TestKind::Reftest,
            status,
            message,
            blank: false,
            comparisons: Vec::new(),
            compat: Vec::new(),
            notes: Vec::new(),
            ms: 0,
            images: None,
            harness: None,
            subtests: Vec::new(),
        }
    }

    /// A result for `entry`: its kind and discovery notes.
    pub fn for_entry(entry: &TestEntry, status: Status, message: Option<String>) -> Self {
        let mut r = Self::new(&entry.id, status, message);
        r.kind = entry.kind;
        r.notes = entry.notes.clone();
        r
    }

    /// Subtests that passed, and all of them.
    pub fn subtest_counts(&self) -> (usize, usize) {
        let passed = self
            .subtests
            .iter()
            .filter(|s| s.status == crate::testharness::SubtestStatus::Pass)
            .count();
        (passed, self.subtests.len())
    }
}

/// Start of the note on [`Rendered::stale_pixels`].
pub const STALE_NOTE: &str = "incremental update differs from a fresh layout:";

/// Rendered documents kept between tests (references are shared).
const CACHE_ENTRIES: usize = 24;

type RenderOutcome = Result<Arc<Rendered>, RenderError>;

/// Runs tests with a [`Renderer`], caching reference renders.
pub struct Runner<R: Renderer> {
    pub renderer: R,
    locations: Locations,
    cache: HashMap<String, RenderOutcome>,
    order: VecDeque<String>,
}

/// Per-test evaluation state.
struct Eval {
    comparisons: Vec<Comparison>,
    renders: HashMap<String, RenderOutcome>,
    /// The first document without an image, and why it has none.
    error: Option<(String, RenderError)>,
}

impl<R: Renderer> Runner<R> {
    pub fn new(renderer: R, locations: Locations) -> Self {
        Self {
            renderer,
            locations,
            cache: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn locations(&self) -> &Locations {
        &self.locations
    }

    fn render_doc(&mut self, doc: &Doc, eval: &mut Eval) -> RenderOutcome {
        if let Some(r) = eval.renders.get(&doc.id) {
            return r.clone();
        }
        let r = match self.cache.get(&doc.id) {
            Some(r) => r.clone(),
            None => {
                let r = self.renderer.render(doc).map(Arc::new);
                if self.order.len() >= CACHE_ENTRIES
                    && let Some(old) = self.order.pop_front()
                {
                    self.cache.remove(&old);
                }
                self.order.push_back(doc.id.clone());
                self.cache.insert(doc.id.clone(), r.clone());
                r
            }
        };
        eval.renders.insert(doc.id.clone(), r.clone());
        r
    }

    /// Whether `node` passes against `refs` (see the module docs).
    fn node_passes(&mut self, node: &Doc, refs: &[RefNode], eval: &mut Eval, depth: usize) -> bool {
        if depth > crate::manifest::MAX_CHAIN_DEPTH {
            return false;
        }
        let has_match = refs.iter().any(|r| r.relation == Relation::Match);
        let mut any_match = false;
        for r in refs.iter().filter(|r| r.relation == Relation::Match) {
            if self.compare(node, r, eval) && self.node_passes(&r.doc, &r.refs, eval, depth + 1) {
                any_match = true;
                break;
            }
        }
        if has_match && !any_match {
            return false;
        }
        for r in refs.iter().filter(|r| r.relation == Relation::Mismatch) {
            if !(self.compare(node, r, eval) && self.node_passes(&r.doc, &r.refs, eval, depth + 1))
            {
                return false;
            }
        }
        true
    }

    fn compare(&mut self, left: &Doc, r: &RefNode, eval: &mut Eval) -> bool {
        let a = self.render_doc(left, eval);
        let b = self.render_doc(&r.doc, eval);
        let (a, b) = match (a, b) {
            (Ok(a), Ok(b)) => (a, b),
            (Err(e), _) => {
                eval.error.get_or_insert((left.id.clone(), e));
                return false;
            }
            (_, Err(e)) => {
                eval.error.get_or_insert((r.doc.id.clone(), e));
                return false;
            }
        };
        let d = difference(&a.image, &b.image);
        let equal = !d.size_mismatch && r.fuzzy.allows(d.max_difference, d.differing_pixels);
        let holds = match r.relation {
            Relation::Match => equal,
            Relation::Mismatch => !equal,
        };
        eval.comparisons.push(Comparison {
            left: left.id.clone(),
            right: r.doc.id.clone(),
            relation: r.relation,
            fuzzy: r.fuzzy,
            difference: d,
            holds,
            blank: a.is_blank() && b.is_blank(),
        });
        holds
    }

    /// Run one test. Panics in the engine are caught and reported as
    /// CRASH. With `write_images`, failures write `test.png`, `ref.png`,
    /// `diff.png` and `result.txt` to the test's output directory.
    pub fn run(&mut self, entry: &TestEntry, write_images: bool) -> TestResult {
        let start = Instant::now();
        if let Some(reason) = &entry.notrun {
            return TestResult::for_entry(entry, Status::NotRun, Some(reason.clone()));
        }
        if entry.kind == TestKind::Testharness {
            let result = self.run_harness(entry);
            return self.neutralized(result);
        }
        let out_dir = self.locations.output_dir_for(&entry.id);
        if write_images {
            let _ = std::fs::remove_dir_all(&out_dir);
        }
        let mut eval = Eval {
            comparisons: Vec::new(),
            renders: HashMap::new(),
            error: None,
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            self.node_passes(&entry.doc, &entry.refs, &mut eval, 0)
        }));
        let mut result = TestResult::new(&entry.id, Status::Fail, None);
        result.notes = entry.notes.clone();
        match outcome {
            Err(payload) => {
                result.status = Status::Crash;
                result.message = Some(format!("panic: {}", panic_message(&payload)));
                // A panic mid-render may leave a document half-cached.
                self.cache.clear();
                self.order.clear();
            }
            Ok(passed) => {
                result.status = if passed { Status::Pass } else { Status::Fail };
                // A document without an image only matters when the test
                // did not pass anyway (another match reference may have
                // matched).
                if let Some((id, e)) = eval.error.as_ref().filter(|_| !passed) {
                    result.status = match e {
                        RenderError::Load(_) => Status::Fail,
                        RenderError::Crash(_) => Status::Crash,
                        RenderError::Timeout(_) => Status::Timeout,
                    };
                    result.message = Some(format!("{id}: {e}"));
                }
            }
        }
        let rendered: Vec<&Arc<Rendered>> = eval.renders.values().flatten().collect();
        result.blank = !rendered.is_empty() && rendered.iter().all(|r| r.is_blank());
        let mut compat: Vec<String> = rendered
            .iter()
            .flat_map(|r| r.compat.iter().cloned())
            .collect();
        compat.sort();
        compat.dedup();
        result.compat = compat;
        for r in &rendered {
            if let Some(p) = &r.preprocessed {
                result.notes.push(p.clone());
            }
            if r.stale_pixels > 0 {
                result
                    .notes
                    .push(format!("{STALE_NOTE} {} pixels", r.stale_pixels));
            }
            let errors = r.script_errors.iter();
            result
                .notes
                .extend(errors.map(|e| format!("script error: {e}")));
        }
        result.notes.sort();
        result.notes.dedup();
        result.comparisons = eval.comparisons;
        if result.blank && !self.renderer.engine_paints() && result.status != Status::Crash {
            result.status = Status::Fail;
            result.message = Some(
                "blank render: every document rendered blank and the engine canary painted nothing"
                    .into(),
            );
        } else if result.status == Status::Fail && result.message.is_none() {
            result.message = result
                .comparisons
                .iter()
                .find(|c| !c.holds)
                .map(describe_comparison);
        }
        if write_images && result.status == Status::Fail && !result.blank {
            match write_failure(&out_dir, &result, &eval.renders) {
                Ok(()) => result.images = Some(out_dir.display().to_string()),
                Err(e) => result
                    .notes
                    .push(format!("could not write failure images: {e}")),
            }
        }
        result.ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.neutralized(result)
    }

    /// `result` with the checkout's location replaced in its message and
    /// notes ([`Locations::neutralize`]): they are stored and compared, and
    /// must not name a home directory. (A subtest's name and message were
    /// done when the report was read, before the name is cut and hashed.)
    fn neutralized(&self, mut result: TestResult) -> TestResult {
        result.message = result.message.map(|m| self.locations.neutralize(&m));
        for note in &mut result.notes {
            *note = self.locations.neutralize(note);
        }
        result
    }

    /// Run one testharness.js test (see [`crate::testharness`]): PASS when
    /// the harness is OK and every subtest passed, TIMEOUT when it never
    /// completed or reports TIMEOUT, CRASH on an engine panic, FAIL
    /// otherwise (a document that cannot be loaded included).
    fn run_harness(&mut self, entry: &TestEntry) -> TestResult {
        let start = Instant::now();
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            self.renderer.run_testharness(&entry.doc)
        }));
        let mut result = TestResult::for_entry(entry, Status::Fail, None);
        match outcome {
            Err(payload) => {
                result.status = Status::Crash;
                result.message = Some(format!("panic: {}", panic_message(&payload)));
            }
            Ok(Err(e)) => {
                result.status = match e {
                    RenderError::Load(_) => Status::Fail,
                    RenderError::Crash(_) => Status::Crash,
                    RenderError::Timeout(_) => Status::Timeout,
                };
                result.message = Some(e.to_string());
            }
            Ok(Ok(run)) => {
                result.status = run.status();
                if result.status != Status::Pass {
                    result.message = run.message();
                }
                result.notes.extend(
                    run.script_errors
                        .iter()
                        .map(|e| format!("script error: {e}")),
                );
                result.notes.extend(run.notes.iter().cloned());
                result.notes.push(format!("page time: {} ms", run.page_ms));
                result.notes.sort();
                result.notes.dedup();
                result.compat = run.compat;
                result.harness = Some(run.report.status);
                result.subtests = run.report.subtests;
            }
        }
        result.ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        result
    }

    /// Render every document of `entry` and write all images (for
    /// `wpt show`). Returns the comparisons and the documents rendered.
    pub fn show(&mut self, entry: &TestEntry, dir: &Path) -> Result<TestResult, String> {
        let mut entry = entry.clone();
        entry.notrun = None;
        let result = self.run(&entry, false);
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let docs = entry.documents();
        for (i, doc) in docs.iter().enumerate() {
            let name = if i == 0 {
                "test.png".to_string()
            } else {
                format!("ref-{i}.png")
            };
            let mut eval = Eval {
                comparisons: Vec::new(),
                renders: HashMap::new(),
                error: None,
            };
            match self.render_doc(doc, &mut eval) {
                Ok(r) => write_png(&dir.join(&name), &r.image)?,
                Err(e) => eprintln!("{}: {e}", doc.id),
            }
        }
        for (i, c) in result.comparisons.iter().enumerate() {
            let mut eval = Eval {
                comparisons: Vec::new(),
                renders: HashMap::new(),
                error: None,
            };
            let left = docs.iter().find(|d| d.id == c.left);
            let right = docs.iter().find(|d| d.id == c.right);
            if let (Some(l), Some(r)) = (left, right)
                && let (Ok(a), Ok(b)) =
                    (self.render_doc(l, &mut eval), self.render_doc(r, &mut eval))
            {
                write_png(
                    &dir.join(format!("diff-{}.png", i + 1)),
                    &diff_image(&a.image, &b.image),
                )?;
            }
        }
        std::fs::write(dir.join("result.txt"), result_text(&result))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(result)
    }
}

/// A one-line description of a comparison.
pub fn describe_comparison(c: &Comparison) -> String {
    format!(
        "{} {} {}: {} pixels differ (max channel difference {}){}{}",
        c.left,
        c.relation.as_str(),
        c.right,
        c.difference.differing_pixels,
        c.difference.max_difference,
        if c.fuzzy == Fuzzy::EXACT {
            String::new()
        } else {
            format!(", allowed {}", c.fuzzy)
        },
        if c.holds { "" } else { " — does not hold" }
    )
}

pub fn result_text(r: &TestResult) -> String {
    let mut s = format!("{} {}\n", r.status.as_str(), r.id);
    if let Some(m) = &r.message {
        s.push_str(&format!("message: {m}\n"));
    }
    if let Some(h) = r.harness {
        let (passed, total) = r.subtest_counts();
        s.push_str(&format!(
            "harness: {} ({passed}/{total} subtests pass)\n",
            h.as_str()
        ));
    }
    for t in &r.subtests {
        let detail = t
            .message
            .as_deref()
            .map(|m| format!(" -- {m}"))
            .unwrap_or_default();
        s.push_str(&format!(
            "subtest: {} {:?}{detail}\n",
            t.status.as_str(),
            t.name
        ));
    }
    for c in &r.comparisons {
        s.push_str(&format!("comparison: {}\n", describe_comparison(c)));
    }
    for n in &r.notes {
        s.push_str(&format!("note: {n}\n"));
    }
    for c in &r.compat {
        s.push_str(&format!("compat: {c}\n"));
    }
    s
}

fn write_png(path: &Path, image: &Rgba8Image) -> Result<(), String> {
    let png = image.encode_png().map_err(|e| e.to_string())?;
    std::fs::write(path, png).map_err(|e| format!("{}: {e}", path.display()))
}

fn write_failure(
    dir: &Path,
    result: &TestResult,
    renders: &HashMap<String, RenderOutcome>,
) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let get = |id: &str| renders.get(id).and_then(|r| r.as_ref().ok());
    match result.comparisons.iter().find(|c| !c.holds) {
        Some(c) => {
            if let (Some(a), Some(b)) = (get(&c.left), get(&c.right)) {
                write_png(&dir.join("test.png"), &a.image)?;
                write_png(&dir.join("ref.png"), &b.image)?;
                write_png(&dir.join("diff.png"), &diff_image(&a.image, &b.image))?;
            }
        }
        None => {
            if let Some(a) = get(&result.id) {
                write_png(&dir.join("test.png"), &a.image)?;
            }
        }
    }
    std::fs::write(dir.join("result.txt"), result_text(result))
        .map_err(|e| format!("{}: {e}", dir.display()))
}

/// The message of a caught panic payload.
pub fn panic_message(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    }
}
