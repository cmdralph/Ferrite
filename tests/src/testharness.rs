//! testharness.js tests: what the runner needs to run a document that uses
//! [testharness.js](https://web-platform-tests.org/writing-tests/testharness-api.html)
//! and to read its results.
//!
//! - **Report script**: the document's `/resources/testharnessreport.js`
//!   is served from `tests/resources/testharnessreport.js` instead of WPT's
//!   stub ([`crate::paths::Locations::map_root_relative`]). It turns the
//!   harness's output off (`setup({output: false})`: no result table is
//!   built in the page) and keeps the results in one non-enumerable window
//!   property, [`REPORT_KEY`], from `add_result_callback` and
//!   `add_completion_callback`.
//! - **Driving**: [`drive`] runs the page on its virtual clock, polling the
//!   report after every step, until the harness completes, the harness's
//!   own timeout (10 s, 60 s with `<meta name=timeout content=long>`, page
//!   time) has passed, nothing is left to run, or the wall-clock budget is
//!   spent.
//! - **`.any.js` / `.window.js`**: WPT's server builds a wrapper document
//!   for them ([`parse_any_js`], [`any_wrapper`]); the runner builds the same
//!   one. The test id is the wrapper's: `dom/x.any.html`, `dom/x.window.html`
//!   (the id the WPT manifest gives the window variant).
//! - **Variants**: `<meta name=variant content="?x">` and `// META:
//!   variant=?x` make one test per variant, with the variant after the id
//!   (`dom/x.html?x`); the page sees it in `location.search`
//!   ([`crate::paths::Locations::variant_id`]).
//! - **Results**: a harness status, the subtests ([`Subtest`]) and from
//!   them the test's status ([`HarnessRun::status`]).

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use ferrite_engine::HeadlessPage;
use serde::{Deserialize, Serialize};

use crate::paths::Locations;
use crate::runner::Status;

/// The window property the report script keeps its object in.
pub const REPORT_KEY: &str = "__ferrite_wpt_report_6f1c2d__";
/// Longest subtest name kept, in characters. Longer ones are cut and end in
/// `…#` and a hash of the whole name ([`cap_name`]), within this length.
pub const MAX_NAME_CHARS: usize = 200;
/// Longest subtest message kept, in characters.
pub const MAX_MESSAGE_CHARS: usize = 300;
/// Most subtests kept per test. A test with more is a harness ERROR
/// ([`parse_report`]): nothing past the limit is looked at.
pub const MAX_SUBTESTS: usize = 20_000;
/// The harness's default timeout, page time (testharness.js `harness_timeout.normal`).
const TIMEOUT_NORMAL_MS: u64 = 10_000;
/// `<meta name=timeout content=long>` (`harness_timeout.long`).
const TIMEOUT_LONG_MS: u64 = 60_000;
/// How far past the harness's own timeout the loop waits for its report.
const TIMEOUT_MARGIN_MS: u64 = 2_000;
/// One animation frame.
const FRAME: Duration = Duration::from_millis(16);
/// Page time stepped frame by frame before steps grow.
const FRAME_STEPPED_MS: u64 = 500;
/// The largest step when only timers are left.
const MAX_STEP: Duration = Duration::from_millis(1_000);
/// Steps without any timer, task or animation frame callback left after
/// which nothing can produce a result any more.
const MAX_IDLE_STEPS: usize = 3;
/// Page time the loop may run ahead of the wall clock for free, in
/// milliseconds; beyond it the page's clock advances at most
/// [`PACE_RATIO`] page milliseconds per wall millisecond. The network and
/// other threads answer in wall time: without pacing, a test that waits
/// for a `fetch()` reply would see its 10 s harness timeout pass in a few
/// wall milliseconds, and its result would depend on how fast the reply
/// came.
const PACE_FREE_MS: u64 = 200;
/// See [`PACE_FREE_MS`].
const PACE_RATIO: u64 = 20;
/// Wall-clock budget of one test, from the start of its load, times 6 for a
/// long-timeout test. The load wait ([`crate::render`]'s `LOAD_TIMEOUT`: 4 s,
/// 20 s in debug builds) can still run past the budget once, so the sum stays
/// below the pool's per-test timeout (10 s, 30 s in debug builds) and the
/// test reports what it reached instead of being killed.
pub const WALL_BUDGET: Duration = Duration::from_secs(if cfg!(debug_assertions) { 8 } else { 5 });

/// A subtest's status (testharness.js `Test.statuses`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SubtestStatus {
    #[serde(rename = "PASS")]
    Pass,
    #[serde(rename = "FAIL")]
    Fail,
    #[serde(rename = "TIMEOUT")]
    Timeout,
    #[serde(rename = "NOTRUN")]
    NotRun,
    #[serde(rename = "PRECONDITION_FAILED")]
    PreconditionFailed,
}

impl SubtestStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Timeout => "TIMEOUT",
            Self::NotRun => "NOTRUN",
            Self::PreconditionFailed => "PRECONDITION_FAILED",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "PASS" => Self::Pass,
            "FAIL" => Self::Fail,
            "TIMEOUT" => Self::Timeout,
            "NOTRUN" => Self::NotRun,
            "PRECONDITION_FAILED" => Self::PreconditionFailed,
            _ => return None,
        })
    }

    fn from_code(code: i64) -> Self {
        match code {
            0 => Self::Pass,
            2 => Self::Timeout,
            3 => Self::NotRun,
            4 => Self::PreconditionFailed,
            _ => Self::Fail,
        }
    }
}

/// The harness's own status (testharness.js `TestsStatus.statuses`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum HarnessStatus {
    #[serde(rename = "OK")]
    Ok,
    #[serde(rename = "ERROR")]
    Error,
    #[serde(rename = "TIMEOUT")]
    Timeout,
    #[serde(rename = "PRECONDITION_FAILED")]
    PreconditionFailed,
}

impl HarnessStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Error => "ERROR",
            Self::Timeout => "TIMEOUT",
            Self::PreconditionFailed => "PRECONDITION_FAILED",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "OK" => Self::Ok,
            "ERROR" => Self::Error,
            "TIMEOUT" => Self::Timeout,
            "PRECONDITION_FAILED" => Self::PreconditionFailed,
            _ => return None,
        })
    }

    fn from_code(code: i64) -> Self {
        match code {
            0 => Self::Ok,
            2 => Self::Timeout,
            3 => Self::PreconditionFailed,
            _ => Self::Error,
        }
    }
}

/// One subtest's result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subtest {
    /// The test's name, cut to [`MAX_NAME_CHARS`] ([`cap_name`]). Names can
    /// repeat within a test.
    pub name: String,
    pub status: SubtestStatus,
    /// The failure message (cut to [`MAX_MESSAGE_CHARS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Characters of a cut name's ending: `…#` and 16 hexadecimal digits.
const HASH_SUFFIX_CHARS: usize = 2 + 16;

/// `name` itself when it has at most [`MAX_NAME_CHARS`] characters; else its
/// first characters, `…#` and the FNV-1a hash of the whole name (16
/// hexadecimal digits), [`MAX_NAME_CHARS`] characters in all. The hash keeps
/// names that differ only after the cut apart: testharness.js accepts them
/// as distinct tests, and the baseline matches subtests by name. It is
/// computed by hand (no dependency, and `RandomState` changes from run to
/// run): a baseline written today must match tomorrow's names.
pub fn cap_name(name: &str) -> String {
    if name.chars().nth(MAX_NAME_CHARS).is_none() {
        return name.to_string();
    }
    let keep = MAX_NAME_CHARS - HASH_SUFFIX_CHARS;
    let end = name.char_indices().nth(keep).map_or(name.len(), |(i, _)| i);
    format!("{}…#{:016x}", &name[..end], fnv1a_64(name.as_bytes()))
}

/// FNV-1a, 64 bits (<http://www.isthe.com/chongo/tech/comp/fnv/>).
fn fnv1a_64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn cap(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &s[..end]),
        None => s.to_string(),
    }
}

/// What a document's harness reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessReport {
    pub status: HarnessStatus,
    pub message: Option<String>,
    pub subtests: Vec<Subtest>,
}

/// One run of a testharness.js document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessRun {
    pub report: HarnessReport,
    /// The harness reported completion (otherwise the report is what
    /// finished before the run gave up, and [`Self::gave_up`] says why).
    pub completed: bool,
    /// Why the run stopped without a completion report.
    pub gave_up: Option<String>,
    /// Page time (virtual clock) the run took, in milliseconds.
    pub page_ms: u64,
    /// Uncaught exceptions and `console.error` messages (the first few).
    pub script_errors: Vec<String>,
    /// Compatibility reports, as `area: feature`.
    pub compat: Vec<String>,
    pub notes: Vec<String>,
}

impl HarnessRun {
    /// The test's status: PASS when the harness is OK and every subtest
    /// passed; TIMEOUT when it never completed or its status is TIMEOUT;
    /// FAIL otherwise.
    pub fn status(&self) -> Status {
        if !self.completed || self.report.status == HarnessStatus::Timeout {
            Status::Timeout
        } else if self.report.status == HarnessStatus::Ok
            && self
                .report
                .subtests
                .iter()
                .all(|s| s.status == SubtestStatus::Pass)
        {
            Status::Pass
        } else {
            Status::Fail
        }
    }

    /// The message of a test that did not pass: the harness's, or a count
    /// of the failing subtests with the first one.
    pub fn message(&self) -> Option<String> {
        if let Some(why) = &self.gave_up {
            return Some(why.clone());
        }
        if let Some(m) = &self.report.message {
            return Some(format!("harness {}: {m}", self.report.status.as_str()));
        }
        let failing: Vec<&Subtest> = self
            .report
            .subtests
            .iter()
            .filter(|s| s.status != SubtestStatus::Pass)
            .collect();
        let Some(first) = failing.first() else {
            // A harness that is not OK without a message or a failing
            // subtest (it timed out before any test finished).
            return (self.report.status != HarnessStatus::Ok).then(|| {
                let error = self
                    .script_errors
                    .first()
                    .map(|e| format!(" (script error: {e})"))
                    .unwrap_or_default();
                format!("harness {}{error}", self.report.status.as_str())
            });
        };
        let detail = first
            .message
            .as_deref()
            .map(|m| format!(": {m}"))
            .unwrap_or_default();
        Some(format!(
            "{} of {} subtests did not pass; first: {} {}{detail}",
            failing.len(),
            self.report.subtests.len(),
            first.status.as_str(),
            first.name
        ))
    }
}

// ---------------------------------------------------------------------
// Reading the report.
// ---------------------------------------------------------------------

#[derive(Deserialize)]
struct RawReport {
    status: Option<i64>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    tests: Vec<RawTest>,
}

#[derive(Deserialize)]
struct RawTest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: i64,
    #[serde(default)]
    message: Option<String>,
}

/// Parse the report script's JSON. The harness status is `None` for a
/// report of a test that did not complete. At most [`MAX_SUBTESTS`]
/// subtests are kept; the last value is the number dropped. A test that
/// lost subtests this way is never reported as OK (so it is not a PASS and
/// its baseline status is ERROR): subtests nobody looked at may fail.
pub fn parse_report(json: &str) -> Result<(Option<HarnessStatus>, HarnessReport, usize), String> {
    parse_report_with(json, &|s| s.to_string())
}

/// [`parse_report`] for a run in `locations`: names and messages are put
/// through [`Locations::neutralize`] *before* a name is cut and hashed
/// ([`cap_name`]), so that nothing a test reports depends on where the
/// checkout is (`Check file:///home/x/tests/data/wpt/y.html` is
/// `Check file:///wpt/y.html`).
pub fn parse_report_in(
    json: &str,
    locations: &Locations,
) -> Result<(Option<HarnessStatus>, HarnessReport, usize), String> {
    parse_report_with(json, &|s| locations.neutralize(s))
}

fn parse_report_with(
    json: &str,
    neutral: &dyn Fn(&str) -> String,
) -> Result<(Option<HarnessStatus>, HarnessReport, usize), String> {
    let raw: RawReport =
        serde_json::from_str(json).map_err(|e| format!("unreadable report: {e}"))?;
    let dropped = raw.tests.len().saturating_sub(MAX_SUBTESTS);
    let subtests = raw
        .tests
        .into_iter()
        .take(MAX_SUBTESTS)
        .map(|t| Subtest {
            name: cap_name(&neutral(&t.name)),
            status: SubtestStatus::from_code(t.status),
            message: t
                .message
                .filter(|m| !m.is_empty())
                .map(|m| cap(&neutral(&m), MAX_MESSAGE_CHARS)),
        })
        .collect();
    let status = raw.status.map(HarnessStatus::from_code);
    let mut report_status = status.unwrap_or(HarnessStatus::Timeout);
    let mut message = raw
        .message
        .filter(|m| !m.is_empty())
        .map(|m| cap(&neutral(&m), MAX_MESSAGE_CHARS));
    if dropped > 0 {
        if report_status == HarnessStatus::Ok {
            report_status = HarnessStatus::Error;
        }
        let lost = format!("{dropped} subtests beyond the first {MAX_SUBTESTS} were not looked at");
        message = Some(match message {
            Some(m) => format!("{m}; {lost}"),
            None => lost,
        });
    }
    Ok((
        status,
        HarnessReport {
            status: report_status,
            message,
            subtests,
        },
        dropped,
    ))
}

// ---------------------------------------------------------------------
// Driving a page.
// ---------------------------------------------------------------------

/// How [`drive`] ended.
#[derive(Debug)]
pub enum Driven {
    /// The harness completed: the report's JSON.
    Completed(String),
    /// It did not: why, and the JSON of what had finished (`None` when the
    /// page has no report object at all).
    GaveUp {
        reason: String,
        partial: Option<String>,
    },
    /// The engine panicked.
    Crashed(String),
}

/// `window[REPORT_KEY].json()` once the harness has completed, else "".
fn poll_script() -> String {
    format!(
        "(function(){{var r=window[{k:?}];return r&&r.done()?r.json():'';}})()",
        k = REPORT_KEY
    )
}

/// The JSON of what the report holds now (also before completion).
fn partial_script() -> String {
    format!(
        "(function(){{var r=window[{k:?}];return r?r.json():'';}})()",
        k = REPORT_KEY
    )
}

/// The harness's timeout for this document, in page milliseconds.
fn harness_timeout_ms(page: &HeadlessPage) -> u64 {
    let doc = page.document();
    let long = doc.descendants(doc.root()).any(|n| {
        doc.element(n).is_some_and(|e| {
            e.local_name().as_str() == "meta"
                && e.get_attr(&ferrite_dom::Atom::from("name"))
                    .is_some_and(|v| v.eq_ignore_ascii_case("timeout"))
                && e.get_attr(&ferrite_dom::Atom::from("content"))
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("long"))
        })
    });
    if long {
        TIMEOUT_LONG_MS
    } else {
        TIMEOUT_NORMAL_MS
    }
}

/// Run the loaded page until its harness reports. The page runs on its
/// virtual clock ([`HeadlessPage::enable_virtual_time`]): frame by frame
/// (16 ms, rendering each) for the first half second and while animation
/// frame callbacks wait, then in steps that double up to one second while
/// only timers and tasks are left (timers still run at their due times,
/// in order, inside a step). The run gives up when the harness's own
/// timeout plus a margin has passed, when nothing is left to run, when
/// the page's load wait timed out, or when `wall` has passed since
/// `started`.
pub fn drive(page: &mut HeadlessPage, started: Instant, wall: Duration) -> (Driven, u64) {
    let timeout_ms = harness_timeout_ms(page);
    let bound = timeout_ms + TIMEOUT_MARGIN_MS;
    // A long-timeout test gets the same factor of wall time.
    let wall = wall.saturating_mul(u32::try_from(timeout_ms / TIMEOUT_NORMAL_MS).unwrap_or(1));
    let poll = poll_script();
    let driving = Instant::now();
    let mut elapsed_ms: u64 = 0;
    let mut step = FRAME;
    let mut idle = 0usize;
    let gave_up = |page: &mut HeadlessPage, reason: &str| Driven::GaveUp {
        reason: reason.to_string(),
        partial: page
            .evaluate_to_string(&partial_script())
            .filter(|s| !s.is_empty()),
    };
    let driven = loop {
        if let Some(reason) = page.crash_reason() {
            break Driven::Crashed(reason);
        }
        if let Some(json) = page.evaluate_to_string(&poll).filter(|s| !s.is_empty()) {
            break Driven::Completed(json);
        }
        if let Some(reason) = page.crash_reason() {
            break Driven::Crashed(reason);
        }
        if page.timed_out() {
            break gave_up(page, "the page did not finish loading");
        }
        if started.elapsed() >= wall {
            let why = format!(
                "wall-clock budget of {} s spent after {elapsed_ms} ms of page time",
                wall.as_secs()
            );
            break gave_up(page, &why);
        }
        if elapsed_ms >= bound {
            let why = format!("no result after {elapsed_ms} ms of page time");
            break gave_up(page, &why);
        }
        let frames = page.pending_animation_frame_callbacks() > 0;
        let busy = frames || page.pending_timers() > 0 || page.pending_tasks() > 0;
        idle = if busy { 0 } else { idle + 1 };
        if idle >= MAX_IDLE_STEPS {
            break gave_up(page, "no result and nothing left to run");
        }
        step = if frames || elapsed_ms < FRAME_STEPPED_MS {
            FRAME
        } else {
            (step * 2).min(MAX_STEP)
        };
        let remaining = Duration::from_millis(bound - elapsed_ms);
        let step_now = step.min(remaining);
        // Messages that arrived (replies to requests the page made) were
        // handled by the poll above; give slower ones wall time before
        // the page's clock passes their deadlines.
        let step_ms = u64::try_from(step_now.as_millis()).unwrap_or(u64::MAX);
        let wall_ms = u64::try_from(driving.elapsed().as_millis()).unwrap_or(u64::MAX);
        let allowed = PACE_FREE_MS.saturating_add(wall_ms.saturating_mul(PACE_RATIO));
        let ahead = elapsed_ms.saturating_add(step_ms).saturating_sub(allowed);
        if ahead > 0 {
            std::thread::sleep(Duration::from_millis((ahead / PACE_RATIO).max(1)));
        }
        page.advance_time(step_now);
        page.render();
        elapsed_ms += step_ms;
    };
    (driven, elapsed_ms)
}

// ---------------------------------------------------------------------
// `.any.js` and `.window.js`.
// ---------------------------------------------------------------------

/// The `// META:` header of a `.any.js` / `.window.js` file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnyMeta {
    /// `// META: global=…`, if given.
    pub global: Option<String>,
    /// `// META: timeout=long`.
    pub timeout_long: bool,
    pub title: Option<String>,
    /// `// META: script=…` includes, in order.
    pub scripts: Vec<String>,
    /// `// META: variant=…` values, in order (not checked: see
    /// [`crate::paths::Locations::variant_id`]).
    pub variants: Vec<String>,
}

impl AnyMeta {
    /// The globals the file runs in. The default set is `window` and
    /// `dedicatedworker`; `default` names it, `worker` stands for the three
    /// worker globals, a leading `!` removes a global, and a list of
    /// removals alone starts from the default.
    pub fn globals(&self) -> BTreeSet<String> {
        const DEFAULT: [&str; 2] = ["window", "dedicatedworker"];
        const WORKERS: [&str; 3] = ["dedicatedworker", "sharedworker", "serviceworker"];
        let Some(value) = &self.global else {
            return DEFAULT.iter().map(|g| (*g).to_string()).collect();
        };
        let mut set: BTreeSet<String> = BTreeSet::new();
        let mut removed: Vec<&str> = Vec::new();
        let mut positive = false;
        for item in value.split(',').map(str::trim).filter(|i| !i.is_empty()) {
            if let Some(name) = item.strip_prefix('!') {
                removed.push(name);
            } else {
                positive = true;
                match item {
                    "default" => set.extend(DEFAULT.iter().map(|g| (*g).to_string())),
                    "worker" => set.extend(WORKERS.iter().map(|g| (*g).to_string())),
                    other => {
                        set.insert(other.to_string());
                    }
                }
            }
        }
        if !positive {
            set.extend(DEFAULT.iter().map(|g| (*g).to_string()));
        }
        // `!worker` removes all three worker globals.
        set.retain(|g| {
            !removed.contains(&g.as_str())
                && !(removed.contains(&"worker") && WORKERS.contains(&g.as_str()))
        });
        set
    }

    /// Whether the window global is among the file's globals.
    pub fn includes_window(&self) -> bool {
        self.globals().contains("window")
    }
}

/// Parse the leading `// META: key=value` lines of a script (WPT's
/// `read_script_metadata`: the header ends at the first other line).
pub fn parse_any_js(source: &str) -> AnyMeta {
    let mut meta = AnyMeta::default();
    for line in source.trim_start_matches('\u{feff}').lines() {
        let Some(rest) = line.strip_prefix("//") else {
            break;
        };
        let Some(rest) = rest.trim_start().strip_prefix("META:") else {
            break;
        };
        let rest = rest.trim_start();
        let key_len = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        let Some(value) = rest[key_len..].strip_prefix('=') else {
            break;
        };
        let value = value.trim();
        match &rest[..key_len] {
            "global" => meta.global = Some(value.to_string()),
            "timeout" => meta.timeout_long = value == "long",
            "title" => meta.title = Some(value.to_string()),
            "script" => meta.scripts.push(value.to_string()),
            "variant" => meta.variants.push(value.to_string()),
            _ => {}
        }
    }
    meta
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

/// The document WPT's server (`wptserve` `AnyHtmlHandler` /
/// `WindowHandler`) serves for the window variant of a script: the
/// harness and the report script, the `META: script=` includes, a `log`
/// element and the script itself. `file_name` is the script's own file
/// name (it sits in the wrapper's directory). `any` is for `.any.js`
/// (which also defines `self.GLOBAL`), false for `.window.js`.
pub fn any_wrapper(file_name: &str, meta: &AnyMeta, any: bool) -> String {
    let mut html = String::from("<!doctype html>\n<meta charset=utf-8>\n");
    if meta.timeout_long {
        html.push_str("<meta name=\"timeout\" content=\"long\">\n");
    }
    if let Some(t) = &meta.title {
        html.push_str(&format!("<title>{}</title>\n", escape_html(t)));
    }
    if any {
        html.push_str(
            "<script>\nself.GLOBAL = {\n  isWindow: function() { return true; },\n  \
             isWorker: function() { return false; },\n  \
             isShadowRealm: function() { return false; },\n};\n</script>\n",
        );
    }
    html.push_str("<script src=\"/resources/testharness.js\"></script>\n");
    html.push_str("<script src=\"/resources/testharnessreport.js\"></script>\n");
    for s in &meta.scripts {
        html.push_str(&format!("<script src=\"{}\"></script>\n", escape_html(s)));
    }
    html.push_str("<div id=log></div>\n");
    html.push_str(&format!(
        "<script src=\"{}\"></script>\n",
        escape_html(file_name)
    ));
    html
}

/// The test id of a `.any.js` / `.window.js` / `.worker.js` file id
/// (`dom/x.any.js` → `dom/x.any.html`), `None` for another file. The first
/// two have a window variant that is run; a `.worker.js` file is a worker
/// test (`dom/x.worker.html` in WPT's manifest), which is not.
pub fn wrapper_id(js_id: &str) -> Option<String> {
    let stem = js_id.strip_suffix(".js")?;
    (stem.ends_with(".any") || stem.ends_with(".window") || stem.ends_with(".worker"))
        .then(|| format!("{stem}.html"))
}

/// The script id of a window wrapper id (`dom/x.any.html` →
/// `dom/x.any.js`), without the id's query or fragment: the file the
/// wrapper document is built from. `None` for anything else, in particular
/// for the ids of worker tests, which have no wrapper to run.
pub fn script_id(wrapper_id: &str) -> Option<String> {
    let stem = crate::paths::file_part(wrapper_id).strip_suffix(".html")?;
    (stem.ends_with(".any") || stem.ends_with(".window")).then(|| format!("{stem}.js"))
}

/// The source file of any test id made from a script: [`script_id`], and
/// the worker tests' ids (`dom/x.worker.html`, `dom/x.any.worker.html`,
/// `dom/x.any.sharedworker.html`) too.
pub fn source_id(test_id: &str) -> Option<String> {
    if let Some(s) = script_id(test_id) {
        return Some(s);
    }
    let stem = crate::paths::file_part(test_id).strip_suffix(".html")?;
    if let Some((base, global)) = stem.rsplit_once('.')
        && base.ends_with(".any")
        && WORKER_SUFFIXES.contains(&global)
    {
        return Some(format!("{base}.js"));
    }
    stem.ends_with(".worker").then(|| format!("{stem}.js"))
}

/// The globals of `.any.js` files that are not windows, as the ids of their
/// tests spell them (`x.any.worker.html` is the dedicated worker's).
const WORKER_SUFFIXES: [&str; 3] = ["worker", "sharedworker", "serviceworker"];

/// The id WPT's manifest gives the test of `.any.js` file `js_id` in the
/// global `global`, and the NOTRUN reason for it (`None` for `window`,
/// which is run).
pub fn global_test(js_id: &str, global: &str) -> Option<(String, String)> {
    if global == "window" {
        return None;
    }
    let stem = js_id.strip_suffix(".js")?;
    let (suffix, reason) = match global {
        "dedicatedworker" => ("worker", "needs a worker global".to_string()),
        "sharedworker" | "serviceworker" => (global, "needs a worker global".to_string()),
        other => (other, format!("needs the {other} global")),
    };
    Some((format!("{stem}.{suffix}.html"), reason))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name or message that shows the checkout's location is reported
    /// without it, and the name is cut and hashed after that: two checkouts
    /// give the same names, also for names over the limit.
    #[test]
    fn names_and_messages_do_not_show_the_checkout() {
        let a = Locations::from_env().unwrap();
        let url = a.wpt_root_url().to_string();
        let path = a.wpt_root.display().to_string();
        let long = "n".repeat(MAX_NAME_CHARS);
        let json = serde_json::json!({
            "status": 0,
            "message": format!("harness {path}/x.html"),
            "tests": [
                {"name": format!("Check {url}html/x.html"), "status": 1,
                 "message": format!("assert_equals: {url}y.html")},
                {"name": format!("{long} {url}html/x.html"), "status": 0, "message": null},
            ]
        })
        .to_string();
        let (_, report, _) = parse_report_in(&json, &a).unwrap();
        assert_eq!(report.subtests[0].name, "Check file:///wpt/html/x.html");
        assert_eq!(
            report.subtests[0].message.as_deref(),
            Some("assert_equals: file:///wpt/y.html")
        );
        assert_eq!(
            report.message.as_deref(),
            Some("harness file:///wpt/x.html")
        );
        // The hash is of the neutral name.
        assert_eq!(
            report.subtests[1].name,
            cap_name(&format!("{long} file:///wpt/html/x.html"))
        );
        assert!(!format!("{report:?}").contains(&path));
    }

    #[test]
    fn meta_header_ends_at_the_first_other_line() {
        let m = parse_any_js(
            "// META: global=window,worker\n// META: timeout=long\n//META: script=/common/a.js\n\
             // META: script=b.js\n// META: title=A <test> & more\n\n// META: script=late.js\n",
        );
        assert_eq!(m.global.as_deref(), Some("window,worker"));
        assert!(m.timeout_long);
        assert_eq!(m.scripts, ["/common/a.js", "b.js"]);
        assert_eq!(m.title.as_deref(), Some("A <test> & more"));
        assert_eq!(parse_any_js("test(() => {});\n"), AnyMeta::default());
        assert_eq!(
            parse_any_js("// META: bad\n// META: script=a.js\n")
                .scripts
                .len(),
            0
        );
    }

    #[test]
    fn variants_and_globals_of_a_header() {
        let m = parse_any_js("// META: variant=?a=b\n// META: variant=#c\n// META: variant=\n");
        assert_eq!(m.variants, ["?a=b", "#c", ""]);
        let globals = |v: &str| {
            AnyMeta {
                global: Some(v.to_string()),
                ..AnyMeta::default()
            }
            .globals()
            .into_iter()
            .collect::<Vec<_>>()
        };
        assert_eq!(
            AnyMeta::default().globals().into_iter().collect::<Vec<_>>(),
            ["dedicatedworker", "window"]
        );
        assert_eq!(
            globals("worker"),
            ["dedicatedworker", "serviceworker", "sharedworker"]
        );
        assert_eq!(globals("!window"), ["dedicatedworker"]);
        assert_eq!(globals("default,!dedicatedworker"), ["window"]);
        assert_eq!(globals("window,!worker"), ["window"]);
        assert_eq!(globals("sharedworker,jsshell"), ["jsshell", "sharedworker"]);
    }

    #[test]
    fn worker_tests_have_their_own_ids() {
        assert_eq!(
            global_test("dom/x.any.js", "dedicatedworker"),
            Some((
                "dom/x.any.worker.html".into(),
                "needs a worker global".into()
            ))
        );
        assert_eq!(
            global_test("dom/x.any.js", "sharedworker").map(|t| t.0),
            Some("dom/x.any.sharedworker.html".into())
        );
        assert_eq!(
            global_test("dom/x.any.js", "jsshell"),
            Some((
                "dom/x.any.jsshell.html".into(),
                "needs the jsshell global".into()
            ))
        );
        assert_eq!(global_test("dom/x.any.js", "window"), None);
        assert_eq!(
            wrapper_id("dom/x.worker.js").as_deref(),
            Some("dom/x.worker.html")
        );
        // The source of a test id, with a variant's query; and only window
        // wrappers can be run.
        for (id, source) in [
            ("dom/x.any.html", "dom/x.any.js"),
            ("dom/x.window.html?include=Node", "dom/x.window.js"),
            ("dom/x.any.worker.html", "dom/x.any.js"),
            ("dom/x.any.sharedworker.html?a", "dom/x.any.js"),
            ("dom/x.worker.html", "dom/x.worker.js"),
        ] {
            assert_eq!(source_id(id).as_deref(), Some(source), "{id}");
        }
        assert_eq!(source_id("dom/x.html"), None);
        assert_eq!(
            script_id("dom/x.window.html?include=Node").as_deref(),
            Some("dom/x.window.js")
        );
        assert_eq!(script_id("dom/x.any.worker.html"), None);
        assert_eq!(script_id("dom/x.worker.html"), None);
    }

    #[test]
    fn window_is_among_the_globals() {
        let g = |v: &str| {
            AnyMeta {
                global: Some(v.to_string()),
                ..AnyMeta::default()
            }
            .includes_window()
        };
        assert!(AnyMeta::default().includes_window());
        assert!(g("window"));
        assert!(g("window,dedicatedworker"));
        assert!(g("default"));
        assert!(g("!sharedworker"));
        assert!(g("default,!dedicatedworker"));
        assert!(!g("!window"));
        assert!(!g("default,!window"));
        assert!(!g("worker"));
        assert!(!g("dedicatedworker,sharedworker"));
        assert!(!g("jsshell"));
    }

    #[test]
    fn wrapper_matches_what_wptserve_builds() {
        let meta = AnyMeta {
            timeout_long: true,
            title: Some("a & b".into()),
            scripts: vec!["/common/x.js".into(), "y\"z.js".into()],
            ..AnyMeta::default()
        };
        let w = any_wrapper("t.any.js", &meta, true);
        assert!(w.starts_with("<!doctype html>\n<meta charset=utf-8>\n"));
        assert!(w.contains("<meta name=\"timeout\" content=\"long\">"));
        assert!(w.contains("<title>a &amp; b</title>"));
        assert!(w.contains("isWindow: function() { return true; }"));
        let order: Vec<usize> = [
            "/resources/testharness.js",
            "/resources/testharnessreport.js",
            "/common/x.js",
            "y&quot;z.js",
            "<div id=log>",
            "t.any.js",
        ]
        .iter()
        .map(|s| w.find(s).unwrap_or(usize::MAX))
        .collect();
        assert!(order.windows(2).all(|p| p[0] < p[1]), "{order:?}");
        let window = any_wrapper("t.window.js", &AnyMeta::default(), false);
        assert!(!window.contains("self.GLOBAL"));
        assert!(!window.contains("<meta name=\"timeout\""));
    }

    #[test]
    fn ids_map_between_scripts_and_wrappers() {
        assert_eq!(
            wrapper_id("dom/x.any.js").as_deref(),
            Some("dom/x.any.html")
        );
        assert_eq!(
            wrapper_id("dom/x.window.js").as_deref(),
            Some("dom/x.window.html")
        );
        assert_eq!(wrapper_id("dom/x.js"), None);
        assert_eq!(wrapper_id("dom/x.any.html"), None);
        assert_eq!(script_id("dom/x.any.html").as_deref(), Some("dom/x.any.js"));
        assert_eq!(script_id("dom/x.html"), None);
    }

    #[test]
    fn names_are_cut_by_characters() {
        assert_eq!(cap_name("short"), "short");
        let long = "é".repeat(MAX_NAME_CHARS + 5);
        let cut = cap_name(&long);
        assert_eq!(cut.chars().count(), MAX_NAME_CHARS);
        assert!(cut.starts_with("éééé") && cut.contains("…#"));
        assert_eq!(
            cap_name(&"x".repeat(MAX_NAME_CHARS)),
            "x".repeat(MAX_NAME_CHARS)
        );
        assert_ne!(
            cap_name(&"x".repeat(MAX_NAME_CHARS + 1)),
            "x".repeat(MAX_NAME_CHARS + 1)
        );
    }

    /// Names that differ only after the cut stay distinct (testharness.js
    /// accepts them as different tests), and the hash does not change from
    /// one run or one build to the next: a baseline written today has to
    /// match tomorrow's names.
    #[test]
    fn cut_names_keep_their_differences() {
        let prefix = "Compositing CSS Animations: property <grid-template-columns> ".repeat(4);
        let a = cap_name(&format!("{prefix} at (0)"));
        let b = cap_name(&format!("{prefix} at (0.5)"));
        assert_ne!(a, b);
        assert_eq!(a.chars().count(), MAX_NAME_CHARS);
        assert_eq!(b.chars().count(), MAX_NAME_CHARS);
        assert_eq!(a, cap_name(&format!("{prefix} at (0)")));
        // FNV-1a of "a" and of the empty string (the published test vectors).
        assert_eq!(fnv1a_64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a_64(b""), 0xcbf2_9ce4_8422_2325);
        // A fixed input has a fixed result.
        assert_eq!(
            cap_name(&"n".repeat(MAX_NAME_CHARS * 2)),
            format!("{}…#813e099b8800ee65", "n".repeat(MAX_NAME_CHARS - 18))
        );
    }

    #[test]
    fn reports_parse_and_decide_the_status() {
        let (status, report, dropped) = parse_report(
            r#"{"status":0,"message":null,"tests":[{"name":"a","status":0,"message":null},
            {"name":"b","status":1,"message":"boom"},{"name":"b","status":3}]}"#,
        )
        .unwrap();
        assert_eq!((status, dropped), (Some(HarnessStatus::Ok), 0));
        assert_eq!(report.subtests.len(), 3);
        assert_eq!(report.subtests[1].status, SubtestStatus::Fail);
        assert_eq!(report.subtests[1].message.as_deref(), Some("boom"));
        assert_eq!(report.subtests[2].status, SubtestStatus::NotRun);
        let run = |report: HarnessReport, completed: bool| HarnessRun {
            report,
            completed,
            gave_up: None,
            page_ms: 0,
            script_errors: Vec::new(),
            compat: Vec::new(),
            notes: Vec::new(),
        };
        let failing = run(report.clone(), true);
        assert_eq!(failing.status(), Status::Fail);
        assert!(failing.message().unwrap().starts_with("2 of 3 subtests"));
        let mut passing = report;
        passing.subtests.truncate(1);
        assert_eq!(run(passing.clone(), true).status(), Status::Pass);
        assert_eq!(run(passing.clone(), false).status(), Status::Timeout);
        passing.status = HarnessStatus::Error;
        assert_eq!(run(passing.clone(), true).status(), Status::Fail);
        passing.status = HarnessStatus::Timeout;
        assert_eq!(run(passing, true).status(), Status::Timeout);
        // Not OK without a message or a failing subtest: say which status.
        let mut silent = run(
            HarnessReport {
                status: HarnessStatus::Timeout,
                message: None,
                subtests: Vec::new(),
            },
            true,
        );
        silent.script_errors = vec!["x is not defined".into()];
        assert_eq!(
            silent.message().as_deref(),
            Some("harness TIMEOUT (script error: x is not defined)")
        );
        assert!(parse_report("not json").is_err());
        // A report of a test that has not completed has no harness status.
        let (status, report, _) = parse_report(r#"{"status":null,"tests":[]}"#).unwrap();
        assert_eq!(status, None);
        assert_eq!(report.status, HarnessStatus::Timeout);
    }

    /// A test with more subtests than are kept is never a PASS, even when
    /// every kept subtest passed and the harness said OK; its harness status
    /// is ERROR. A worse status stays.
    #[test]
    fn dropped_subtests_are_never_a_pass() {
        let tests = |n: usize, status: i64| {
            let t: Vec<String> = (0..n)
                .map(|i| format!(r#"{{"name":"t{i}","status":0}}"#))
                .collect();
            format!(
                r#"{{"status":{status},"message":"m","tests":[{}]}}"#,
                t.join(",")
            )
        };
        let run = |report: HarnessReport| HarnessRun {
            report,
            completed: true,
            gave_up: None,
            page_ms: 0,
            script_errors: Vec::new(),
            compat: Vec::new(),
            notes: Vec::new(),
        };
        let (_, exact, dropped) = parse_report(&tests(MAX_SUBTESTS, 0)).unwrap();
        assert_eq!(dropped, 0);
        assert_eq!(run(exact).status(), Status::Pass);
        let (_, over, dropped) = parse_report(&tests(MAX_SUBTESTS + 1, 0)).unwrap();
        assert_eq!(dropped, 1);
        assert_eq!(over.status, HarnessStatus::Error);
        assert!(
            over.message
                .as_deref()
                .unwrap()
                .starts_with("m; 1 subtests")
        );
        assert_eq!(
            over.subtests
                .iter()
                .filter(|s| s.status == SubtestStatus::Pass)
                .count(),
            MAX_SUBTESTS
        );
        let over = run(over);
        assert_eq!(over.status(), Status::Fail);
        assert!(over.message().unwrap().contains("not looked at"));
        // A timeout stays a timeout.
        let (_, slow, _) = parse_report(&tests(MAX_SUBTESTS + 1, 2)).unwrap();
        assert_eq!(slow.status, HarnessStatus::Timeout);
    }

    #[test]
    fn hostile_reports_are_bounded() {
        let tests: Vec<String> = (0..MAX_SUBTESTS + 3)
            .map(|i| format!(r#"{{"name":"t{i}","status":1}}"#))
            .collect();
        let json = format!(r#"{{"status":0,"tests":[{}]}}"#, tests.join(","));
        let (_, report, dropped) = parse_report(&json).unwrap();
        assert_eq!(report.subtests.len(), MAX_SUBTESTS);
        assert_eq!(dropped, 3);
        // Subtests nobody looked at may fail: never OK.
        assert_eq!(report.status, HarnessStatus::Error);
        assert!(
            report
                .message
                .as_deref()
                .unwrap()
                .contains("3 subtests beyond")
        );
        let long = "m".repeat(5000);
        let json = format!(r#"{{"status":1,"message":"{long}","tests":[]}}"#);
        let (_, report, _) = parse_report(&json).unwrap();
        assert_eq!(
            report.message.unwrap().chars().count(),
            MAX_MESSAGE_CHARS + 1
        );
    }
}
