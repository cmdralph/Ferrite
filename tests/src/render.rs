//! Rendering documents to images: `HeadlessPage` + the software compositor
//! with the Ahem test font.
//!
//! Reftest rendering conditions (WPT "Reftests": "a 800x600 window"):
//! - viewport 800×600 CSS px, 1 device px per CSS px;
//! - a white canvas under the page: the display list's canvas color (the
//!   propagated root background, CSS 2.1 §14.2) is composited over white,
//!   as a browser window shows an opaque background behind the page;
//! - every font is [`AhemFont`] (layout measures with it and the
//!   compositor rasterizes its box glyphs), so text is deterministic;
//! - the viewport is composited at the page's root scroll position, which
//!   is the origin unless the document id carries a `#fragment` (the
//!   navigation then scrolls to the indicated part, HTML §7.4.6.4, as a
//!   browser window shows it; fixed content stays put against it);
//! - documents load from `file:` URLs ([`crate::paths`]) through a
//!   [`NetService`] with no network access needed, except testharness.js
//!   tests and the reftest documents that need HTTP (`<meta name=flags
//!   content=http>`, a `.headers` file): those load from the loopback HTTP
//!   server of [`crate::server`] (`Load::Http`); testharness.js tests get an
//!   empty cookie jar and HTTP cache each; XML documents (XHTML,
//!   `.xml`, `.svg`) go through the engine's XML parser like any `file:`
//!   load, or, when their root-relative URLs need mapping, as bytes with
//!   their XML content type ([`HeadlessPage::load_bytes`]);
//! - scripting is on for every document, on a virtual clock, so that timers
//!   and animation frames cost no waiting and run the same way every time.
//!
//! When the screenshot is taken (WPT "Reftests", and wptrunner's
//! `executors/test-wait.js`): after the load and two animation frames. If
//! the root element then has the class `reftest-wait`, a bubbling
//! `TestRendered` event is dispatched on it, and the screenshot waits until
//! a script has removed the class, and two frames more. A class that is
//! never removed is a timeout.
//!
//! Compatibility reports made while a document is processed on this
//! thread (`ferrite_gfx::compat::report`) are collected per document.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrite_compositor::FrameParams;
use ferrite_compositor::software::{self, Rgba8Image};
use ferrite_dom::Atom;
use ferrite_engine::{ConsoleLevel, HeadlessPage};
use ferrite_gfx::compat;
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Color, CompatLog, Point, Rect, Size};
use ferrite_net::{NetConfig, NetService};
use ferrite_paint::DisplayList;
use ferrite_script::{BoaEngine, ScriptEngine};

use crate::compare::{difference, is_blank};
use crate::manifest::{self, Doc, Load};
use crate::paths::{ABOUT_BLANK, Locations};
use crate::server::Server;
use crate::source::{self, SourceKind};
use crate::testharness::{self, Driven, HarnessReport, HarnessRun, HarnessStatus};

/// The reftest viewport (WPT: 800×600).
pub const VIEWPORT: Size = Size {
    width: 800.0,
    height: 600.0,
};

/// The class on the root element that holds the screenshot back.
const WAIT_CLASS: &str = "reftest-wait";
/// One animation frame on the page's virtual clock.
const FRAME: Duration = Duration::from_millis(16);
/// Frames a document may keep [`WAIT_CLASS`]: 10 s on the page's clock, the
/// time WPT gives a test.
const MAX_WAIT_FRAMES: usize = 625;
/// Frames without any timer, task or animation frame callback left after
/// which nothing can remove [`WAIT_CLASS`] any more.
const MAX_IDLE_FRAMES: usize = 3;
/// The longest wait for a document's resources. `file:` loads take
/// milliseconds; this stays below the pool's per-test timeout, so a page
/// that never settles is reported with a reason and costs no worker.
const LOAD_TIMEOUT: Duration = Duration::from_secs(if cfg!(debug_assertions) { 20 } else { 4 });
/// Script errors kept per document.
const MAX_SCRIPT_ERRORS: usize = 5;

/// Why a document has no image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenderError {
    /// The document could not be loaded.
    Load(String),
    /// The engine panicked (and recovered).
    Crash(String),
    /// The document never became ready for its screenshot.
    Timeout(String),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load(m) => write!(f, "load error: {m}"),
            Self::Crash(m) => write!(f, "engine panic: {m}"),
            Self::Timeout(m) => f.write_str(m),
        }
    }
}

/// One rendered document.
#[derive(Clone, Debug)]
pub struct Rendered {
    pub image: Arc<Rgba8Image>,
    /// Every pixel is the white canvas ([`is_blank`], computed once).
    pub blank: bool,
    /// Number of display items (0 for an empty page).
    pub display_items: usize,
    /// Compatibility reports, as `area: feature`.
    pub compat: Vec<String>,
    /// Uncaught exceptions and `console.error` messages (the first few).
    pub script_errors: Vec<String>,
    /// Pixels that change when the settled document is styled and laid out
    /// from scratch. Anything but 0 is a bug in the incremental updates,
    /// whatever the test's own verdict.
    pub stale_pixels: u64,
    /// Preprocessing applied by the harness, if any.
    pub preprocessed: Option<String>,
}

impl Rendered {
    pub fn new(image: Rgba8Image, display_items: usize) -> Self {
        Self {
            blank: is_blank(&image),
            image: Arc::new(image),
            display_items,
            compat: Vec::new(),
            script_errors: Vec::new(),
            stale_pixels: 0,
            preprocessed: None,
        }
    }

    pub fn is_blank(&self) -> bool {
        self.blank
    }
}

/// Renders reftest documents.
pub trait Renderer {
    /// Render one document (by id) to an image.
    fn render(&mut self, doc: &Doc) -> Result<Rendered, RenderError>;

    /// Whether the engine paints anything at all: the canary page, which
    /// must draw a box, did not come out blank. Renders that are blank on
    /// both sides of a comparison are only trusted when this holds.
    fn engine_paints(&self) -> bool;

    /// Run one testharness.js document to the end of its harness (see
    /// [`crate::testharness`]) and return its results.
    fn run_testharness(&mut self, doc: &Doc) -> Result<HarnessRun, RenderError> {
        let _ = doc;
        Err(RenderError::Load(
            "this renderer cannot run testharness.js tests".into(),
        ))
    }
}

/// The frame parameters for a reftest render of `list`.
pub fn frame_params(list: &DisplayList) -> FrameParams {
    frame_params_at(list, Point::ZERO)
}

/// The frame parameters for a reftest render of `list` with the viewport
/// scrolled to `scroll` (non-finite coordinates count as 0).
pub fn frame_params_at(list: &DisplayList, scroll: Point) -> FrameParams {
    let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
    FrameParams {
        viewport: Rect::new(
            finite(scroll.x),
            finite(scroll.y),
            VIEWPORT.width,
            VIEWPORT.height,
        ),
        scale: 1.0,
        clear_color: over_white(list.canvas_color),
    }
}

/// `c` composited over opaque white (non-finite colors are ignored).
pub fn over_white(c: Color) -> Color {
    let finite = c.r.is_finite() && c.g.is_finite() && c.b.is_finite() && c.a.is_finite();
    if !finite {
        return Color::WHITE;
    }
    let a = c.a.clamp(0.0, 1.0);
    let mix = |v: f32| v.clamp(0.0, 1.0) * a + (1.0 - a);
    Color::new(mix(c.r), mix(c.g), mix(c.b), 1.0)
}

/// Render a display list as a reftest image.
pub fn rasterize(list: &DisplayList) -> Rgba8Image {
    rasterize_with(list, Point::ZERO, Arc::new(AhemFont))
}

fn rasterize_with(list: &DisplayList, scroll: Point, glyphs: Arc<AhemFont>) -> Rgba8Image {
    let params = frame_params_at(list, scroll);
    match software::render_pixmap(list, &params, glyphs) {
        Some(pm) => {
            // Reftest frames are opaque (an opaque clear color is painted
            // first), and for opaque pixels premultiplied and straight
            // alpha coincide: take the buffer as is instead of
            // demultiplying 480,000 pixels (most of the harness's per-test
            // cost otherwise).
            if pm.data().as_chunks::<4>().0.iter().all(|p| p[3] == 255) {
                let (width, height) = (pm.width(), pm.height());
                Rgba8Image {
                    width,
                    height,
                    data: pm.take(),
                }
            } else {
                Rgba8Image::from_pixmap(&pm)
            }
        }
        None => software::render(list, &params, Arc::new(AhemFont)),
    }
}

/// The canary page: a solid 100×100 box. An engine that paints nothing
/// renders it blank.
pub const CANARY_HTML: &str = "<!DOCTYPE html><style>html,body{margin:0}</style><div style=\"width:100px;height:100px;background-color:#00f\"></div>";

/// The script canary: the box appears only if scripts, the load event, the
/// `TestRendered` event, animation frames, timers and the wait for
/// [`WAIT_CLASS`] all work.
pub const SCRIPT_CANARY_HTML: &str = "<!DOCTYPE html><html class=reftest-wait><style>html,body{margin:0}.on{width:100px;height:100px;background-color:#00f}</style><div></div><script>onload=()=>addEventListener('TestRendered',()=>requestAnimationFrame(()=>setTimeout(()=>{document.querySelector('div').className='on';document.documentElement.className=''},20)))</script>";

/// The real renderer: `HeadlessPage` with the Ahem font, through the
/// software compositor.
pub struct EngineRenderer {
    locations: Locations,
    net: Arc<NetService>,
    font: Arc<AhemFont>,
    script: Arc<dyn ScriptEngine>,
    /// The loopback server testharness.js tests are loaded from.
    server: Server,
    paints: bool,
    /// The testharness.js canary's verdict, once a testharness test ran.
    harness_canary: Option<Result<(), String>>,
}

impl EngineRenderer {
    /// Start a network service for `file:` loads and render the canaries.
    /// An engine that paints but runs no script is an error: hundreds of
    /// tests would fail for a reason their results do not show.
    pub fn new(locations: Locations) -> Result<Self, String> {
        let config = NetConfig {
            worker_threads: 1,
            ..NetConfig::default()
        };
        let net = NetService::new(config).map_err(|e| format!("network service: {e}"))?;
        let server = Server::for_locations(&locations)?;
        // Names and messages that show the server's address are stored and
        // compared: the port is different in every run.
        locations.note_server_port(server.port());
        let mut r = Self {
            locations,
            net,
            font: Arc::new(AhemFont),
            script: Arc::new(BoaEngine),
            server,
            paints: false,
            harness_canary: None,
        };
        r.paints = r.canary(CANARY_HTML).is_ok_and(|i| !is_blank(&i));
        if r.paints {
            let image = r
                .canary(SCRIPT_CANARY_HTML)
                .map_err(|e| format!("script canary: {e}"))?;
            if is_blank(&image) {
                return Err("script canary: the page's scripts did not run".into());
            }
        }
        Ok(r)
    }

    /// Render a canary page.
    fn canary(&self, html: &str) -> Result<Rgba8Image, RenderError> {
        let mut page = self.page();
        page.load_html(html, self.locations.wpt_root_url().as_str());
        let list = settle(&mut page)?;
        Ok(rasterize_with(&list, Point::ZERO, self.font.clone()))
    }

    fn page(&self) -> HeadlessPage {
        let mut page = HeadlessPage::new(self.font.clone(), Some(self.net.clone()), VIEWPORT);
        page.set_script_engine(Some(self.script.clone()));
        page.enable_virtual_time();
        page.set_load_timeout(LOAD_TIMEOUT);
        page
    }

    /// Load and paint one document; returns the display list and a note
    /// on preprocessing.
    pub fn display_list(
        &mut self,
        doc: &Doc,
    ) -> Result<(Arc<DisplayList>, Option<String>), RenderError> {
        self.load_and_paint(doc).map(|p| (p.list, p.note))
    }

    /// Hand `doc` to `page` as its `Load` says; a note on preprocessing.
    fn load_document(
        &self,
        page: &mut HeadlessPage,
        doc: &Doc,
    ) -> Result<Option<String>, RenderError> {
        let bad_id = || RenderError::Load(format!("bad document id {}", doc.id));
        let url = match doc.load {
            Load::Http => self.server.url_for_id(&self.locations, &doc.id),
            _ => self.locations.url_for_id(&doc.id),
        }
        .ok_or_else(bad_id)?;
        let mut note = None;
        match doc.load {
            Load::Url if doc.id == ABOUT_BLANK => page.load_html("", ABOUT_BLANK),
            Load::Url | Load::Http => {
                if let Err(e) = page.load_url(url.as_str()) {
                    return Err(page
                        .crash_reason()
                        .map_or(RenderError::Load(e), RenderError::Crash));
                }
            }
            Load::PreprocessHtml | Load::PreprocessXhtml => {
                let path = self.locations.path_for_id(&doc.id).ok_or_else(bad_id)?;
                let bytes = std::fs::read(&path)
                    .map_err(|e| RenderError::Load(format!("{}: {e}", path.display())))?;
                if doc.load == Load::PreprocessXhtml {
                    // An XML document with root-relative URLs: mapped, then
                    // parsed by the engine's XML parser as UTF-8 text (the
                    // transport charset overrides the XML declaration).
                    let text = source::decode_xml(&bytes);
                    let p = source::preprocess(&text, SourceKind::Xhtml, Some(&self.locations));
                    note = Some(format!("XML: {} root-relative URLs mapped", p.mapped_urls));
                    let content_type =
                        format!("{}; charset=utf-8", source::xml_content_type(&doc.id));
                    page.load_bytes(p.html.as_bytes(), &content_type, url.as_str());
                } else {
                    let text = source::decode_html(&bytes).0;
                    let p = source::preprocess(&text, SourceKind::Html, Some(&self.locations));
                    note = Some(format!("HTML: {} root-relative URLs mapped", p.mapped_urls));
                    page.load_html(&p.html, url.as_str());
                }
            }
        }
        Ok(note)
    }

    /// Whether script may have run in the loaded document, and so changed
    /// it after the parse: the final DOM has a `script` element or an event
    /// handler content attribute (`onload=...`), or the source has a
    /// `<script` start tag (a script can remove itself, and the engine does
    /// not tell the harness that one ran).
    fn ran_script(&self, page: &HeadlessPage, doc: &Doc) -> bool {
        if has_script_elements(page) {
            return true;
        }
        let Some(path) = self.locations.path_for_id(&doc.id) else {
            return false;
        };
        match std::fs::metadata(&path) {
            Ok(m) if m.is_file() && m.len() <= manifest::MAX_DOCUMENT_BYTES => {}
            _ => return false,
        }
        let Ok(bytes) = std::fs::read(&path) else {
            return false;
        };
        let xml = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "xht" | "xhtml" | "xml" | "svg"
            )
        });
        let text = if xml {
            source::decode_xml(&bytes)
        } else {
            source::decode_html(&bytes).0
        };
        has_script_start_tag(&text)
    }

    /// Load one document, wait until it is ready for its screenshot (see
    /// the module docs) and paint it: the display list (the whole canvas),
    /// the root scroll position its navigation left (a `#fragment` in the
    /// id scrolls), and a note on preprocessing.
    pub fn load_and_paint(&mut self, doc: &Doc) -> Result<Painted, RenderError> {
        let mut page = self.page();
        let note = self.load_document(&mut page, doc)?;
        let list = settle(&mut page)?;
        let scroll = page.scroll_position();
        // The engine records its reports in the page's own log (each
        // document processed inside `CompatLog::scope` of that log), so
        // they never reach the harness's scope directly: re-report them
        // here, inside the run's scope, so they join the document's
        // "area: feature" list.
        for entry in page.compat().entries() {
            compat::report(entry.area, &entry.feature, &entry.detail);
        }
        // Without script nothing changed after the load: compare with a
        // fresh layout whenever one could have run (see `ran_script`).
        let fresh = self
            .ran_script(&page, doc)
            .then(|| page.render_from_scratch());
        Ok(Painted {
            list,
            fresh,
            scroll,
            script_errors: script_errors(&page),
            note,
        })
    }
}

/// The testharness.js canary: one passing, one failing and one async test.
/// A broken engine would otherwise fail every testharness test for a reason
/// their results do not show.
pub const HARNESS_CANARY_HTML: &str = "<!DOCTYPE html><script src=\"/resources/testharness.js\"></script>\
<script src=\"/resources/testharnessreport.js\"></script>\
<script>\
test(() => {}, 'passes');\
test(() => { assert_true(false, 'boom'); }, 'fails');\
async_test(t => { setTimeout(t.step_func_done(() => { assert_true(true); }), 50); }, 'async passes');\
</script>";

/// Whether `run` is exactly what [`HARNESS_CANARY_HTML`] must report.
pub fn check_harness_canary(run: &HarnessRun) -> Result<(), String> {
    use crate::testharness::SubtestStatus::{Fail, Pass};
    let got: Vec<(&str, _)> = run
        .report
        .subtests
        .iter()
        .map(|s| (s.name.as_str(), s.status))
        .collect();
    let failure_message = run
        .report
        .subtests
        .iter()
        .find(|s| s.status == Fail)
        .and_then(|s| s.message.as_deref())
        .unwrap_or("");
    if run.completed
        && run.report.status == HarnessStatus::Ok
        && got == [("passes", Pass), ("fails", Fail), ("async passes", Pass)]
        && failure_message.contains("boom")
    {
        Ok(())
    } else {
        Err(format!(
            "reported {:?} {:?} {:?} {:?}",
            run.report.status, got, failure_message, run.gave_up
        ))
    }
}

impl EngineRenderer {
    /// Run the canary page ([`HARNESS_CANARY_HTML`]).
    pub fn harness_canary(&mut self) -> Result<HarnessRun, RenderError> {
        let started = Instant::now();
        self.fresh_network_state();
        let mut page = self.page();
        // As a test is loaded: from the server, so that the scripts it
        // names by their root-relative URLs are served too.
        let base = format!("{}/ferrite-harness-canary.html", self.server.origin());
        page.load_html(HARNESS_CANARY_HTML, &base);
        self.finish_harness(page, started, Vec::new())
    }

    /// The canary's verdict, computed once per renderer.
    fn ensure_harness_canary(&mut self) -> Result<(), RenderError> {
        if self.harness_canary.is_none() {
            let verdict = match self.harness_canary() {
                Ok(run) => check_harness_canary(&run),
                Err(e) => Err(e.to_string()),
            };
            self.harness_canary = Some(verdict);
        }
        match &self.harness_canary {
            Some(Err(why)) => Err(RenderError::Load(format!(
                "the testharness.js canary failed: {why}"
            ))),
            _ => Ok(()),
        }
    }

    /// What an earlier test left on the network side: the one origin of the
    /// server means that cookies and cached responses would reach the next
    /// test otherwise. Also forgets what earlier requests found missing.
    fn fresh_network_state(&self) {
        self.net.cookies().clear();
        self.net.cache().clear();
        self.server.take_misses();
    }

    /// Load `doc` and run it to the end of its harness.
    fn harness_run(&mut self, doc: &Doc) -> Result<HarnessRun, RenderError> {
        let started = Instant::now();
        self.fresh_network_state();
        let mut page = self.page();
        let note = self.load_document(&mut page, doc)?;
        self.finish_harness(page, started, note.into_iter().collect())
    }

    /// Drive a loaded page until its harness reports, and read the report.
    fn finish_harness(
        &self,
        mut page: HeadlessPage,
        started: Instant,
        mut notes: Vec<String>,
    ) -> Result<HarnessRun, RenderError> {
        let (driven, page_ms) = testharness::drive(&mut page, started, testharness::WALL_BUDGET);
        // See `load_and_paint`: the engine's own reports join the run's.
        for entry in page.compat().entries() {
            compat::report(entry.area, &entry.feature, &entry.detail);
        }
        let errors = script_errors(&page);
        let unreadable = |e: String| HarnessReport {
            status: HarnessStatus::Error,
            message: Some(e),
            subtests: Vec::new(),
        };
        let (completed, gave_up, report, dropped) = match driven {
            Driven::Crashed(reason) => return Err(RenderError::Crash(reason)),
            Driven::Completed(json) => match testharness::parse_report_in(&json, &self.locations) {
                Ok((_, report, dropped)) => (true, None, report, dropped),
                Err(e) => (true, None, unreadable(e), 0),
            },
            Driven::GaveUp { reason, partial } => {
                let (report, dropped) = match partial
                    .as_deref()
                    .map(|j| testharness::parse_report_in(j, &self.locations))
                {
                    Some(Ok((_, report, dropped))) => (report, dropped),
                    Some(Err(e)) => (unreadable(e), 0),
                    None => (
                        HarnessReport {
                            status: HarnessStatus::Timeout,
                            message: None,
                            subtests: Vec::new(),
                        },
                        0,
                    ),
                };
                let mut why = if partial.is_none() {
                    format!("{reason}; the page has no report (testharnessreport.js not loaded?)")
                } else {
                    reason
                };
                if let Some(e) = errors.first() {
                    why.push_str(&format!(" (script error: {e})"));
                }
                (false, Some(why), report, dropped)
            }
        };
        if dropped > 0 {
            notes.push(format!(
                "{dropped} subtests beyond the first {} were dropped",
                testharness::MAX_SUBTESTS
            ));
        }
        // What the page asked the server for in vain (a Python handler, a
        // file that is not vendored).
        notes.extend(
            self.server
                .take_misses()
                .into_iter()
                .map(|miss| format!("server: {miss}")),
        );
        Ok(HarnessRun {
            report,
            completed,
            gave_up,
            page_ms,
            script_errors: errors,
            compat: Vec::new(),
            notes,
        })
    }
}

/// Wait until the loaded page is ready for its screenshot (see the module
/// docs) and paint it.
fn settle(page: &mut HeadlessPage) -> Result<Arc<DisplayList>, RenderError> {
    let mut list = two_frames(page);
    if waits(page) {
        // As wptrunner does it: with the page's own `Event`.
        page.evaluate_script(
            "document.documentElement.dispatchEvent(new Event('TestRendered', {bubbles: true}))",
        );
        let mut idle = 0;
        for _ in 0..MAX_WAIT_FRAMES {
            if !waits(page) || idle == MAX_IDLE_FRAMES || page.timed_out() {
                break;
            }
            idle = if has_work(page) { 0 } else { idle + 1 };
            page.advance_time(FRAME);
            page.render();
        }
        list = two_frames(page);
    }
    if let Some(reason) = page.crash_reason() {
        return Err(RenderError::Crash(reason));
    }
    let reason = if page.timed_out() {
        "the page did not finish loading"
    } else if waits(page) {
        "the class reftest-wait was never removed"
    } else {
        return Ok(list);
    };
    let errors = script_errors(page);
    Err(RenderError::Timeout(match errors.first() {
        Some(e) => format!("{reason} (script error: {e})"),
        None => reason.to_string(),
    }))
}

/// Two animation frames; the display list of the last. A page without
/// anything left to run would paint the same list twice, so it gets one.
fn two_frames(page: &mut HeadlessPage) -> Arc<DisplayList> {
    let list = page.render();
    if !has_work(page) {
        return list;
    }
    page.advance_time(FRAME);
    page.render()
}

/// Whether scripts of the page are still to run.
fn has_work(page: &HeadlessPage) -> bool {
    page.pending_timers() > 0
        || page.pending_animation_frame_callbacks() > 0
        || page.pending_tasks() > 0
}

/// Whether the root element has [`WAIT_CLASS`].
fn waits(page: &HeadlessPage) -> bool {
    let doc = page.document();
    doc.document_element()
        .and_then(|root| doc.element(root))
        .and_then(|e| e.get_attr(&Atom::from("class")))
        .is_some_and(|c| c.split_ascii_whitespace().any(|t| t == WAIT_CLASS))
}

/// Whether the document has a `script` element or an event handler content
/// attribute (HTML §8.1.8.2: a name starting with `on`) on an element.
fn has_script_elements(page: &HeadlessPage) -> bool {
    let doc = page.document();
    doc.descendants(doc.root()).any(|n| {
        doc.element(n).is_some_and(|e| {
            e.local_name().as_str() == "script"
                || e.attrs.iter().any(|a| {
                    let name = a.name.local.as_str().as_bytes();
                    name.len() > 2 && name[..2].eq_ignore_ascii_case(b"on")
                })
        })
    })
}

/// Whether `source` has a `<script` start tag (ASCII case-insensitive).
/// One pass, no allocation.
fn has_script_start_tag(source: &str) -> bool {
    source
        .as_bytes()
        .windows(7)
        .any(|w| w[0] == b'<' && w[1..].eq_ignore_ascii_case(b"script"))
}

fn script_errors(page: &HeadlessPage) -> Vec<String> {
    page.console()
        .into_iter()
        .filter(|e| e.level == ConsoleLevel::Error)
        .take(MAX_SCRIPT_ERRORS)
        .map(|e| {
            let message: String = e.message.chars().take(200).collect();
            match e.line {
                0 => message,
                line => format!("{message} (line {line})"),
            }
        })
        .collect()
}

/// A document loaded and painted by [`EngineRenderer::load_and_paint`].
pub struct Painted {
    pub list: Arc<DisplayList>,
    /// The same document styled and laid out from scratch, if it has
    /// scripts.
    pub fresh: Option<Arc<DisplayList>>,
    /// The root scroll position to composite the viewport at.
    pub scroll: Point,
    /// See [`Rendered::script_errors`].
    pub script_errors: Vec<String>,
    /// Preprocessing applied by the harness, if any.
    pub note: Option<String>,
}

impl Renderer for EngineRenderer {
    fn render(&mut self, doc: &Doc) -> Result<Rendered, RenderError> {
        let log = CompatLog::new();
        let scope_url: Arc<str> = Arc::from(doc.id.as_str());
        let Painted {
            list,
            fresh,
            scroll,
            script_errors,
            note: preprocessed,
        } = log.scope(Some(scope_url), || self.load_and_paint(doc))?;
        let image = rasterize_with(&list, scroll, self.font.clone());
        let stale_pixels = fresh.map_or(0, |fresh| {
            let fresh = rasterize_with(&fresh, scroll, self.font.clone());
            difference(&image, &fresh).differing_pixels
        });
        let mut compat: Vec<String> = log
            .entries()
            .iter()
            .map(|e| format!("{}: {}", e.area.as_str(), e.feature))
            .collect();
        compat.sort();
        compat.dedup();
        Ok(Rendered {
            compat,
            script_errors,
            stale_pixels,
            preprocessed,
            ..Rendered::new(image, list.items.len())
        })
    }

    fn engine_paints(&self) -> bool {
        self.paints
    }

    fn run_testharness(&mut self, doc: &Doc) -> Result<HarnessRun, RenderError> {
        self.ensure_harness_canary()?;
        let log = CompatLog::new();
        let scope_url: Arc<str> = Arc::from(doc.id.as_str());
        let mut run = log.scope(Some(scope_url), || self.harness_run(doc))?;
        let mut compat: Vec<String> = log
            .entries()
            .iter()
            .map(|e| format!("{}: {}", e.area.as_str(), e.feature))
            .collect();
        compat.sort();
        compat.dedup();
        run.compat = compat;
        Ok(run)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_gfx::CornerRadii;
    use ferrite_paint::DisplayItem;

    /// The engine's own compat reports (made inside its per-page log)
    /// reach the run's per-document list, for documents loaded by URL and
    /// preprocessed ones alike.
    #[test]
    fn engine_compat_reports_are_collected() {
        let dir =
            std::env::temp_dir().join(format!("ferrite-render-compat-{}", std::process::id()));
        let reftests = dir.join("reftests");
        std::fs::create_dir_all(&reftests).unwrap();
        std::fs::create_dir_all(dir.join("data").join("wpt")).unwrap();
        let html = "<!DOCTYPE html><script>throw new Error('from the page')</script>\
            <noscript><object></object></noscript><iframe></iframe><p>x</p>";
        std::fs::write(reftests.join("compat.html"), html).unwrap();
        let locations = Locations::new(&dir).unwrap();
        let mut renderer = EngineRenderer::new(locations).unwrap();
        for load in [Load::Url, Load::PreprocessHtml] {
            let doc = Doc {
                id: "ferrite/compat.html".into(),
                load,
            };
            let rendered = renderer.render(&doc).unwrap();
            let compat = &rendered.compat;
            let embedded = "html: embedded content (iframe/object/embed) not rendered";
            assert!(compat.iter().any(|c| c == embedded), "{load:?}: {compat:?}");
            assert!(
                !compat.iter().any(|c| c.starts_with("script:")),
                "{load:?}: {compat:?}"
            );
            let errors = &rendered.script_errors;
            assert!(
                errors.len() == 1 && errors[0].contains("from the page"),
                "{load:?}: {errors:?}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Loads `html` as a reftest document and returns its settled render's
    /// top-left pixel.
    fn settled(name: &str, html: &str) -> Result<Option<[u8; 4]>, RenderError> {
        let dir = std::env::temp_dir().join(format!("ferrite-{name}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("data").join("wpt")).unwrap();
        std::fs::create_dir_all(dir.join("reftests")).unwrap();
        std::fs::write(dir.join("reftests").join("t.html"), html).unwrap();
        let mut renderer = EngineRenderer::new(Locations::new(&dir).unwrap()).unwrap();
        let doc = Doc {
            id: "ferrite/t.html".into(),
            load: Load::Url,
        };
        let rendered = renderer.render(&doc).map(|r| r.image.pixel(5, 5));
        let _ = std::fs::remove_dir_all(dir);
        rendered
    }

    const BOX: &str = "<!DOCTYPE html><style>body{margin:0}div{height:50px;background:red}\
        .ok{background:#008000}</style><div></div>\
        <script>const ok = () => document.querySelector('div').className = 'ok';\
        const done = () => document.documentElement.className = '';</script>";
    const GREEN: Option<[u8; 4]> = Some([0, 128, 0, 255]);
    const RED: Option<[u8; 4]> = Some([255, 0, 0, 255]);

    /// Without `reftest-wait`: the load and two animation frames.
    #[test]
    fn the_screenshot_comes_two_frames_after_the_load() {
        let after = |frames: &str| format!("{BOX}<script>onload = () => {frames}</script>");
        let one = after("requestAnimationFrame(ok)");
        assert_eq!(settled("raf1", &one).unwrap(), GREEN);
        let two = after("requestAnimationFrame(() => requestAnimationFrame(ok))");
        assert_eq!(settled("raf2", &two).unwrap(), GREEN);
        let late = after("setTimeout(ok, 1000)");
        assert_eq!(settled("late", &late).unwrap(), RED);
    }

    /// With it: `TestRendered` on the root, then until the class is gone,
    /// then two more frames.
    #[test]
    fn reftest_wait_holds_the_screenshot_back() {
        let wait = |script: &str| {
            let doc = BOX.replace(
                "<!DOCTYPE html>",
                "<!DOCTYPE html><html class='x reftest-wait'>",
            );
            format!("{doc}<script>{script}</script>")
        };
        let timer = wait("setTimeout(() => { ok(); done() }, 5000)");
        assert_eq!(settled("timer", &timer).unwrap(), GREEN);
        let event = wait(
            "document.documentElement.addEventListener('TestRendered', e => {\
             if (e.bubbles && e.target === document.documentElement) { ok(); done() } })",
        );
        assert_eq!(settled("event", &event).unwrap(), GREEN);
        let frames_after = wait(
            "setTimeout(() => { done(); requestAnimationFrame(() => requestAnimationFrame(ok)) }, 100)",
        );
        assert_eq!(settled("after", &frames_after).unwrap(), GREEN);
    }

    /// A class that is never removed is a timeout, at once when nothing is
    /// left to run, and with the script error that probably caused it.
    #[test]
    fn an_endless_reftest_wait_is_a_timeout() {
        let timeout = |name: &str, script: &str| {
            let doc = format!("<!DOCTYPE html><html class=reftest-wait><script>{script}</script>");
            match settled(name, &doc) {
                Err(RenderError::Timeout(message)) => message,
                other => panic!("{name}: {other:?}"),
            }
        };
        let idle = timeout("idle", "onload = () => missing()");
        assert!(
            idle.contains("never removed") && idle.contains("missing"),
            "{idle}"
        );
        let busy = timeout("busy", "setInterval(() => {}, 100)");
        assert!(busy.contains("never removed"), "{busy}");
    }

    /// XHTML goes through the engine's XML parser on both load paths: `<div/>`
    /// is an empty element, type selectors are case-sensitive, and CDATA in
    /// a style sheet is character data.
    #[test]
    fn xhtml_documents_use_the_xml_parser() {
        let dir = std::env::temp_dir().join(format!("ferrite-render-xhtml-{}", std::process::id()));
        let reftests = dir.join("reftests");
        std::fs::create_dir_all(&reftests).unwrap();
        std::fs::create_dir_all(dir.join("data").join("wpt")).unwrap();
        let xhtml = "<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?>\
            <html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>caf\u{e9}</title><style><![CDATA[\
            html, body { margin: 0 } div { width: 100px; height: 100px; background: #008000 } DIV { background: red }\
            ]]></style></head><body><div/><div style=\"background: url(/missing.png) #008000\"/></body></html>";
        let (bytes, _, _) = encoding_rs::WINDOWS_1252.encode(xhtml);
        std::fs::write(reftests.join("x.xht"), &bytes).unwrap();
        let locations = Locations::new(&dir).unwrap();
        let mut renderer = EngineRenderer::new(locations).unwrap();
        for load in [Load::Url, Load::PreprocessXhtml] {
            let doc = Doc {
                id: "ferrite/x.xht".into(),
                load,
            };
            let rendered = renderer.render(&doc).unwrap();
            let green = Some([0, 128, 0, 255]);
            assert_eq!(rendered.image.pixel(50, 50), green, "{load:?}");
            assert_eq!(rendered.image.pixel(50, 150), green, "{load:?}");
            assert!(
                !rendered.compat.iter().any(|c| c.contains("XML")),
                "{load:?}: {:?}",
                rendered.compat
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The comparison with a fresh layout is made for every document in
    /// which script may have run: one with a `script` element, one with an
    /// event handler attribute only (`<body onload=...>`), and one whose
    /// script removed itself (the element is gone, the source has it). A
    /// document without any is not laid out twice.
    #[test]
    fn scripted_documents_are_compared_with_a_fresh_layout() {
        let dir = std::env::temp_dir().join(format!("ferrite-render-fresh-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("data").join("wpt")).unwrap();
        std::fs::create_dir_all(dir.join("reftests")).unwrap();
        let docs = [
            (
                "static",
                "<!DOCTYPE html><p style='letter-spacing: 1px'>x</p>",
                false,
            ),
            (
                "script",
                "<!DOCTYPE html><p id=a>x</p><script>document.getElementById('a').style.color='red'</script>",
                true,
            ),
            (
                "handler",
                "<!DOCTYPE html><body onload=\"document.getElementById('a').style.letterSpacing='7em'\"><p id=a>x</p>",
                true,
            ),
            (
                "removed",
                "<!DOCTYPE html><p id=a>x</p><SCRIPT>document.getElementById('a').style.color='red';\
                 document.currentScript.remove()</SCRIPT>",
                true,
            ),
            (
                "not-a-handler",
                "<!DOCTYPE html><p o=2 data-onclick=x id=a>x</p>",
                false,
            ),
        ];
        let mut renderer = EngineRenderer::new(Locations::new(&dir).unwrap()).unwrap();
        for (name, html, scripted) in docs {
            std::fs::write(dir.join("reftests").join(format!("{name}.html")), html).unwrap();
            for load in [Load::Url, Load::PreprocessHtml] {
                let doc = Doc {
                    id: format!("ferrite/{name}.html"),
                    load,
                };
                let painted = renderer.load_and_paint(&doc).unwrap();
                assert_eq!(painted.fresh.is_some(), scripted, "{name} ({load:?})");
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn canvas_color_is_composited_over_white() {
        assert_eq!(over_white(Color::TRANSPARENT), Color::WHITE);
        assert_eq!(
            over_white(Color::new(f32::NAN, 0.0, 0.0, 1.0)),
            Color::WHITE
        );
        let half = over_white(Color::new(0.0, 0.0, 0.0, 0.5));
        assert!((half.r - 0.5).abs() < 1e-6 && half.a == 1.0);
        assert_eq!(over_white(Color::BLACK), Color::BLACK);
    }

    #[test]
    fn display_lists_rasterize_at_800_by_600() {
        let mut list = DisplayList::new(VIEWPORT, Color::TRANSPARENT);
        let blank = rasterize(&list);
        assert_eq!((blank.width, blank.height), (800, 600));
        assert!(is_blank(&blank));
        list.push(DisplayItem::Rect {
            rect: Rect::new(0.0, 0.0, 100.0, 100.0),
            radii: CornerRadii::default(),
            color: Color::from_hex_rgb(0x008000),
        });
        let green = rasterize(&list);
        assert_eq!(green.pixel(50, 50), Some([0, 128, 0, 255]));
        assert_eq!(green.pixel(150, 50), Some([255, 255, 255, 255]));
        // The opaque fast path equals the compositor's own conversion.
        list.push(DisplayItem::Rect {
            rect: Rect::new(10.5, 10.25, 50.0, 50.0),
            radii: CornerRadii::default(),
            color: Color::new(1.0, 0.0, 0.0, 0.5),
        });
        let reference = software::render(&list, &frame_params(&list), Arc::new(AhemFont));
        assert_eq!(rasterize(&list), reference);
    }
}
