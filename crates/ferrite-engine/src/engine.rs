//! The per-tab engine core: navigation, session history, frames and
//! input, driven by [`Msg`]s. The tab thread ([`crate::tab`]) and the
//! synchronous [`crate::HeadlessPage`] both drive an [`Engine`].

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ferrite_css::Device;
use ferrite_dom::ElementState;
use ferrite_gfx::compat::{CompatArea, report};
use ferrite_gfx::{CompatLog, Point, Rect, Size, TextMeasurer};
use ferrite_net::{
    CacheMode, Canceller, Destination, HeaderMap, HeaderName, HeaderValue, NetError, NetService,
    Origin, Referrer, ReferrerPolicy, Request, Response, ResponseHead, SecurityInfo, StatusCode,
};
use ferrite_paint::DisplayList;
use url::Url;

use crate::EventSink;
use crate::documents::{
    ContentKind, classify, file_name_title, html_document, image_document, internal_document,
    svg_document, text_document, xml_document,
};
use crate::fixup::fixup_input;
use crate::history::{History, HistoryEntry};
use crate::internal_pages::{self, ellipsize};
use crate::loader::{Loader, MAX_DOCUMENT_BYTES, Msg, SinkMode};
use crate::messages::{
    CursorKind, EngineCommand, EngineEvent, Frame, InputEvent, Modifiers, MouseButton,
    SecurityState, TabId,
};
use crate::page::{DocKind, Indicated, Page, PageEnv, PageInit, PageRef};
use crate::script::ScriptRuntime;
use crate::script::bindings::window::NavigatorInfo;
use crate::script::parse::{ParserState, start_html_bytes, start_html_text};
use crate::script::scheduler::{Clock, Pending};

/// Minimum interval between frames while content keeps changing.
pub(crate) const FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// Most moments [`Engine::advance_virtual_time`] stops at to run work.
const MAX_VIRTUAL_STEPS: usize = 100_000;
/// Most event loop turns [`Engine::drain_event_loop`] runs.
const MAX_DRAIN_TURNS: usize = 1000;
/// The display list covers this many viewports above the root scroll
/// position and this many below the viewport, so scrolling within that
/// range needs no repaint.
const PAINT_VIEWPORTS_BEFORE: f32 = 2.0;
const PAINT_VIEWPORTS_AFTER: f32 = 4.0;
/// Line step for arrow-key scrolling (CSS px).
const KEY_SCROLL_STEP: f32 = 40.0;
/// Longest title sent to the UI.
const MAX_TITLE_LEN: usize = 1024;

/// Test-only panic trigger: navigations whose URL contains this string
/// panic while processing the response (crash-recovery tests).
static PANIC_TRIGGER: Mutex<Option<String>> = Mutex::new(None);

/// Install or clear the test panic trigger (see [`crate::testing`]).
pub(crate) fn set_panic_trigger(trigger: Option<&str>) {
    *PANIC_TRIGGER.lock().unwrap_or_else(PoisonError::into_inner) = trigger.map(str::to_string);
}

fn check_panic_trigger(url: &str) {
    let guard = PANIC_TRIGGER.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(trigger) = guard.as_deref()
        && url.contains(trigger)
    {
        drop(guard);
        panic!("test-triggered panic while processing {url}");
    }
}

/// What a committed document brings besides its URL, kind and security
/// state.
#[derive(Default)]
pub(crate) struct DocExtras {
    /// Title for documents without `<title>` (text and image documents).
    pub title: Option<String>,
    /// From the `Referrer-Policy` response header.
    pub policy: Option<ReferrerPolicy>,
    /// An image document's own bytes.
    pub prefetched: Option<(Url, ferrite_net::Bytes)>,
    /// The document's character encoding (`None`: UTF-8).
    pub encoding: Option<&'static encoding_rs::Encoding>,
    /// Scripting is enabled for the document ([`Engine::scripting_for`]).
    pub scripting: bool,
    /// The HTML parser of a document still being parsed (scripting only).
    pub parser: Option<ParserState>,
}

/// What the engine needs besides the event sink.
#[derive(Clone)]
pub(crate) struct EngineSetup {
    pub net: Option<Arc<NetService>>,
    pub text: Arc<dyn TextMeasurer>,
    pub search_url: String,
    pub viewport: Size,
    pub device_pixel_ratio: f32,
    pub compat: CompatLog,
    /// Headless pages paint the whole canvas and never send frames.
    pub headless: bool,
    /// The JavaScript engine (`None`: scripting is disabled and
    /// `<noscript>` content renders).
    pub script: Option<Arc<dyn ferrite_script::ScriptEngine>>,
}

/// How a navigation updates session history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NavKind {
    Push,
    Replace,
    Reload,
    Traverse(usize),
}

/// Who started a navigation.
#[derive(Clone, Debug)]
pub(crate) enum Initiator {
    /// The browser (address bar, history, reload): may open `file:` and
    /// `ferrite:` URLs.
    Browser,
    /// A document (link click).
    Content {
        origin: Origin,
        referrer: Option<Url>,
        policy: ReferrerPolicy,
        local_access: bool,
        /// The initiating document may open `ferrite:` / `data:` URLs.
        privileged: bool,
    },
}

#[derive(Clone)]
pub(crate) struct NavRequest {
    pub url: Url,
    pub fallback: Option<Url>,
    pub kind: NavKind,
    pub initiator: Initiator,
    pub cache_mode: CacheMode,
    pub user_activated: bool,
    pub restore_scroll: Option<Point>,
}

/// A navigation waiting for its response.
struct Navigation {
    token: u64,
    canceller: Option<Canceller>,
    request: NavRequest,
    expected: Option<u64>,
    progress: f32,
    /// When the fetch started (document network time).
    started: Instant,
}

/// Where to scroll once layout allows.
#[derive(Clone, Debug, PartialEq)]
enum PendingScroll {
    Restore(Point),
    Fragment(String),
}

#[derive(Default)]
struct FrameState {
    epoch: u64,
    last: Option<Arc<DisplayList>>,
    last_at: Option<Instant>,
    painted_region: Option<Rect>,
    /// Page the last frame showed.
    page_id: u64,
}

pub(crate) struct Engine {
    tab: TabId,
    setup: EngineSetup,
    sink: Arc<dyn EventSink>,
    env: PageEnv,
    /// The current document, shared with its script runtime.
    pub(crate) page: PageRef,
    /// The current document's JavaScript (scripting enabled only). Dropped
    /// with the document.
    script: Option<ScriptRuntime>,
    history: History,
    nav: Option<Navigation>,
    window_viewport: Size,
    window_dpr: f32,
    zoom: f32,
    device: Device,
    visible: bool,
    scroll: Point,
    last_emitted_scroll: Option<Point>,
    pending_scroll: Option<PendingScroll>,
    layouts_seen: u64,
    frame: FrameState,
    hover: Vec<ferrite_dom::NodeId>,
    hovered_link: Option<String>,
    cursor: CursorKind,
    active: Vec<ferrite_dom::NodeId>,
    pressed_link: Option<(ferrite_dom::NodeId, MouseButton)>,
    progress: f32,
    load_finished_sent: bool,
    pub(crate) shutdown: bool,
    /// The clock documents' scripts see (virtual in headless pages that
    /// drive time themselves).
    clock: Clock,
    /// An [`EngineEvent::AnimationFrameRequested`] was sent and not yet
    /// answered with [`EngineCommand::AnimationFrame`].
    animation_frame_requested: bool,
}

fn sanitize_viewport(s: Size) -> Size {
    let f = |v: f32| {
        if v.is_finite() {
            v.clamp(1.0, 100_000.0)
        } else {
            800.0
        }
    };
    Size::new(f(s.width), f(s.height))
}

fn sanitize_dpr(d: f32) -> f32 {
    if d.is_finite() {
        d.clamp(0.25, 8.0)
    } else {
        1.0
    }
}

/// The address-bar security state for a document URL.
pub(crate) fn security_for(url: &Url, info: Option<&SecurityInfo>) -> SecurityState {
    match url.scheme() {
        "https" => SecurityState::Secure {
            protocol: info.map(|i| i.protocol.clone()).unwrap_or_default(),
            cipher: info.map(|i| i.cipher_suite.clone()).unwrap_or_default(),
            certificate_subject: info
                .and_then(|i| i.certificate.as_ref())
                .map(|c| c.subject.clone()),
        },
        "file" | "data" => SecurityState::Local,
        "ferrite" | "about" => SecurityState::Internal,
        _ => SecurityState::Insecure,
    }
}

/// Whether two URLs are equal ignoring fragments.
fn equal_except_fragment(a: &Url, b: &Url) -> bool {
    let strip = |u: &Url| {
        let mut u = u.clone();
        u.set_fragment(None);
        u
    };
    strip(a) == strip(b)
}

impl Engine {
    pub(crate) fn new(
        tab: TabId,
        setup: EngineSetup,
        sink: Arc<dyn EventSink>,
        tx: std::sync::mpsc::Sender<Msg>,
    ) -> Self {
        let env = PageEnv {
            text: setup.text.clone(),
            loader: Loader::new(setup.net.clone(), tx),
        };
        let window_viewport = sanitize_viewport(setup.viewport);
        let window_dpr = sanitize_dpr(setup.device_pixel_ratio);
        let device = Device {
            viewport: window_viewport,
            device_pixel_ratio: window_dpr,
            ..Device::default()
        };
        let page = PageRef::new(Self::blank_page(&env, &device));
        Self {
            tab,
            setup,
            sink,
            env,
            page,
            script: None,
            history: History::default(),
            nav: None,
            window_viewport,
            window_dpr,
            zoom: 1.0,
            device,
            visible: true,
            scroll: Point::ZERO,
            last_emitted_scroll: None,
            pending_scroll: None,
            layouts_seen: 0,
            frame: FrameState::default(),
            hover: Vec::new(),
            hovered_link: None,
            cursor: CursorKind::Default,
            active: Vec::new(),
            pressed_link: None,
            progress: 1.0,
            load_finished_sent: true,
            shutdown: false,
            clock: Clock::default(),
            animation_frame_requested: false,
        }
    }

    fn blank_page(env: &PageEnv, device: &Device) -> Page {
        Page::new(
            PageInit {
                doc: internal_document(""),
                url: about_blank(),
                kind: DocKind::Blank,
                security: SecurityState::Internal,
                title_override: None,
                referrer_policy: None,
                prefetched: None,
                cache_mode: CacheMode::Default,
                device: device.clone(),
                encoding: encoding_rs::UTF_8,
                scripting: false,
                parser: None,
            },
            env.clone(),
        )
    }

    fn send(&self, event: EngineEvent) {
        if !self.setup.headless || !matches!(event, EngineEvent::Frame(_)) {
            self.sink.send(self.tab, event);
        }
    }

    pub(crate) fn compat(&self) -> &CompatLog {
        &self.setup.compat
    }

    pub(crate) fn is_navigating(&self) -> bool {
        self.nav.is_some()
    }

    // ------------------------------------------------------------------
    // Message dispatch
    // ------------------------------------------------------------------

    /// Handle one message inside the compat scope of the current document.
    pub(crate) fn handle(&mut self, msg: Msg) {
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        log.scope(Some(url), || self.handle_inner(msg));
    }

    fn handle_inner(&mut self, msg: Msg) {
        match msg {
            Msg::Command(cmd) => self.command(cmd),
            Msg::Head { token, head } => {
                if self.nav.as_ref().is_some_and(|n| n.token == token) {
                    self.nav_head(*head);
                }
            }
            Msg::Progress { token, received } => {
                if let Some(nav) = self.nav.as_mut().filter(|n| n.token == token) {
                    let fraction = match nav.expected {
                        Some(total) if total > 0 => (received as f32 / total as f32).min(1.0),
                        _ => 1.0 - (-(received as f32) / 1_000_000.0).exp(),
                    };
                    nav.progress = 0.1 + 0.4 * fraction;
                }
            }
            Msg::Done { token, result } => {
                if self.nav.as_ref().is_some_and(|n| n.token == token) {
                    if let Some(nav) = self.nav.take() {
                        self.nav_done(nav, result);
                    }
                } else {
                    self.page.borrow_mut().fetch_done(token, result);
                }
            }
            Msg::Decoded { token, output } => {
                self.page.borrow_mut().decoded(token, output);
            }
        }
    }

    fn command(&mut self, cmd: EngineCommand) {
        match cmd {
            EngineCommand::Navigate { input } => self.navigate_input(&input),
            EngineCommand::Reload { bypass_cache } => self.reload(bypass_cache),
            EngineCommand::Stop => self.stop(),
            EngineCommand::GoBack => self.traverse(-1),
            EngineCommand::GoForward => self.traverse(1),
            EngineCommand::Resize {
                viewport,
                device_pixel_ratio,
            } => {
                self.window_viewport = sanitize_viewport(viewport);
                self.window_dpr = sanitize_dpr(device_pixel_ratio);
                self.apply_device();
            }
            EngineCommand::SetZoom(zoom) => {
                self.zoom = if zoom.is_finite() {
                    zoom.clamp(0.25, 5.0)
                } else {
                    1.0
                };
                self.apply_device();
            }
            EngineCommand::ScrollTo(p) => self.ui_scrolled(p),
            EngineCommand::Input(event) => self.input(event),
            EngineCommand::AnimationFrame => self.animation_frame(),
            EngineCommand::SetVisible(visible) => {
                self.visible = visible;
                // Hidden documents' timers are throttled; they get no
                // animation frames (none are requested while hidden).
                if let Some(runtime) = &self.script {
                    runtime.set_hidden(!visible);
                }
                if visible {
                    // Resend the current frame on show.
                    self.frame.page_id = 0;
                }
            }
            EngineCommand::Shutdown => {
                self.shutdown = true;
                if let Some(nav) = self.nav.take()
                    && let Some(c) = nav.canceller
                {
                    c.cancel();
                }
                self.page.borrow_mut().cancel_all();
            }
        }
    }

    /// After a batch of messages: forward page events, progress and
    /// completion.
    pub(crate) fn after_messages(&mut self) {
        self.sync_script_view();
        self.run_scripts();
        self.settle_image_decodes();
        self.flush_page_events();
        if let Some(nav) = &self.nav {
            let p = nav.progress;
            self.set_progress(p);
            return;
        }
        if !self.page.borrow().is_loading() && !self.load_finished_sent {
            // Images referenced from style sheets (backgrounds, list
            // markers, `content`) are only discovered by a restyle: run it
            // now, so the load does not finish before they have started.
            let log = self.setup.compat.clone();
            let url = self.page.borrow().url_arc();
            log.scope(Some(url), || self.page.borrow_mut().update_style());
            self.flush_page_events();
        }
        if self.page.borrow().is_loading() {
            let p = 0.5 + 0.5 * self.page.borrow().subresource_progress();
            self.set_progress(p);
        } else if !self.load_finished_sent {
            self.load_finished_sent = true;
            self.page.borrow_mut().mark_load_complete();
            self.progress = 1.0;
            self.send(EngineEvent::LoadProgress(1.0));
            self.send(EngineEvent::LoadFinished);
        }
    }

    fn set_progress(&mut self, p: f32) {
        if self.load_finished_sent {
            return;
        }
        if (p - self.progress).abs() >= 0.01 {
            self.progress = p;
            self.send(EngineEvent::LoadProgress(p));
        }
    }

    fn flush_page_events(&mut self) {
        let events = std::mem::take(&mut self.page.borrow_mut().events);
        for event in events {
            self.send(event);
        }
        if self.page.borrow_mut().take_title_changed() {
            let title = self.display_title();
            if let Some(e) = self.history.current_mut() {
                e.title = title.clone();
            }
            self.send(EngineEvent::TitleChanged(title));
        }
    }

    // ------------------------------------------------------------------
    // Scripts
    // ------------------------------------------------------------------

    /// Whether documents at `url` of `kind` run script: a script engine is
    /// configured and the document is a web document (HTML or XML from
    /// `http(s):`, `file:`, `data:`, `blob:`, or `about:blank`); internal
    /// pages, error pages, text and image documents never run script.
    fn scripting_for(&self, url: &Url, kind: DocKind) -> bool {
        self.setup.script.is_some()
            && matches!(kind, DocKind::Html | DocKind::Blank)
            && (matches!(url.scheme(), "http" | "https" | "file" | "data" | "blob")
                || (url.scheme() == "about" && url.path() == "blank"))
    }

    /// Run the document's ready script work (parsing included), then
    /// commit it again if a late `<meta>` changed its encoding.
    fn run_scripts(&mut self) {
        let Some(runtime) = self.script.as_mut() else {
            return;
        };
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        log.scope(Some(url), || runtime.process());
        let restart = self.page.borrow_mut().take_restart();
        if let Some((bytes, encoding)) = restart {
            self.restart_with_encoding(bytes, encoding);
            return;
        }
        // A script's `a.click()` (or a dispatched click event) on a link.
        self.follow_activations();
    }

    /// Enable (or disable) scripting for the documents committed from now
    /// on.
    pub(crate) fn set_script(&mut self, engine: Option<Arc<dyn ferrite_script::ScriptEngine>>) {
        self.setup.script = engine;
    }

    /// Script work is left over from the last turn (the engine wakes up
    /// again at once).
    pub(crate) fn has_script_work(&self) -> bool {
        self.script
            .as_ref()
            .is_some_and(ScriptRuntime::has_more_work)
    }

    /// HTML §13.2.3.4 "change the encoding" step 6 after scripts ran:
    /// commit the document again from its bytes in `encoding` (confidence
    /// certain), replacing the session history entry.
    fn restart_with_encoding(&mut self, bytes: Vec<u8>, encoding: &'static encoding_rs::Encoding) {
        let (url, security, policy, cache_mode) = {
            let page = self.page.borrow();
            (
                page.url.clone(),
                page.security.clone(),
                page.header_policy(),
                page.cache_mode(),
            )
        };
        let req = NavRequest {
            url: url.clone(),
            fallback: None,
            kind: NavKind::Replace,
            initiator: Initiator::Browser,
            cache_mode,
            user_activated: false,
            restore_scroll: None,
        };
        let (doc, parser, encoding) = start_html_bytes(bytes, None, Some(encoding));
        let extras = DocExtras {
            policy,
            encoding: Some(encoding),
            scripting: true,
            parser: Some(parser),
            ..DocExtras::default()
        };
        self.commit_page(req, doc, url, DocKind::Html, security, extras);
    }

    /// Evaluate `source` as a classic script of the current document
    /// (headless API). False without scripting.
    pub(crate) fn evaluate_script(&mut self, source: &str) -> bool {
        self.sync_script_view();
        let Some(runtime) = self.script.as_mut() else {
            return false;
        };
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        log.scope(Some(url), || {
            runtime.evaluate(source);
        });
        self.run_scripts();
        true
    }

    /// Like [`Self::evaluate_script`], returning the completion value
    /// converted with ECMA-262 ToString; `None` when scripting is
    /// disabled, the script threw, or the conversion threw.
    pub(crate) fn evaluate_script_to_string(&mut self, source: &str) -> Option<String> {
        self.sync_script_view();
        let runtime = self.script.as_mut()?;
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        let text = log.scope(Some(url), || {
            let value = runtime.evaluate(source)?;
            runtime.realm.to_string(&value).ok()
        });
        self.run_scripts();
        text
    }

    // ------------------------------------------------------------------
    // Navigation
    // ------------------------------------------------------------------

    /// Address-bar input (see [`crate::fixup`]).
    pub(crate) fn navigate_input(&mut self, input: &str) {
        let Some(fixed) = fixup_input(input, &self.setup.search_url) else {
            return;
        };
        self.begin_navigation(NavRequest {
            url: fixed.url,
            fallback: fixed.http_fallback,
            kind: NavKind::Push,
            initiator: Initiator::Browser,
            cache_mode: CacheMode::Default,
            user_activated: true,
            restore_scroll: None,
        });
    }

    /// Navigate the browser to an absolute URL (headless `load_url`).
    pub(crate) fn navigate_url(&mut self, url: Url) {
        self.begin_navigation(NavRequest {
            url,
            fallback: None,
            kind: NavKind::Push,
            initiator: Initiator::Browser,
            cache_mode: CacheMode::Default,
            user_activated: false,
            restore_scroll: None,
        });
    }

    /// Commit an already parsed HTML document at `url` (headless
    /// `load_html`).
    pub(crate) fn commit_parsed_html(&mut self, doc: ferrite_dom::Document, url: Url) {
        self.commit_html(doc, None, url);
    }

    /// Commit an HTML document at `url` (headless `load_html`); `parser`:
    /// still being parsed, with scripting.
    fn commit_html(&mut self, doc: ferrite_dom::Document, parser: Option<ParserState>, url: Url) {
        self.cancel_navigation();
        let security = security_for(&url, None);
        let req = NavRequest {
            url: url.clone(),
            fallback: None,
            kind: NavKind::Push,
            initiator: Initiator::Browser,
            cache_mode: CacheMode::Default,
            user_activated: false,
            restore_scroll: None,
        };
        self.load_finished_sent = false;
        let extras = DocExtras {
            scripting: parser.is_some(),
            parser,
            ..DocExtras::default()
        };
        self.commit_page(req, doc, url, DocKind::Html, security, extras);
    }

    /// Parse (with scripting, when it applies) and commit an HTML string as
    /// the document at `url` (headless `load_html`).
    pub(crate) fn load_html_document(&mut self, html: &str, url: Url) {
        let log = self.compat().clone();
        log.scope(Some(Arc::from(url.as_str())), || {
            if self.scripting_for(&url, DocKind::Html) {
                let (doc, parser) = start_html_text(html);
                self.commit_html(doc, Some(parser), url);
                return;
            }
            let start = Instant::now();
            let doc = ferrite_html::parse_document(html, &crate::documents::parse_options());
            let parse = start.elapsed();
            self.commit_parsed_html(doc, url);
            self.page.borrow_mut().timings.parse = parse;
        });
    }

    /// Build and commit the document for a synthetic `200 OK` response at
    /// `url` with `content_type` and `body`, exactly as a navigation
    /// response (headless `load_bytes`: XML documents in reftests).
    pub(crate) fn commit_response(&mut self, body: Vec<u8>, content_type: &str, url: Url) {
        self.cancel_navigation();
        let req = NavRequest {
            url: url.clone(),
            fallback: None,
            kind: NavKind::Push,
            initiator: Initiator::Browser,
            cache_mode: CacheMode::Default,
            user_activated: false,
            restore_scroll: None,
        };
        let mut headers = HeaderMap::new();
        if let Ok(value) = HeaderValue::from_str(content_type) {
            headers.insert(HeaderName::from_static("content-type"), value);
        }
        let response = Response::new(url, StatusCode::OK, headers, body);
        self.load_finished_sent = false;
        self.finish_navigation(req, response, Duration::ZERO);
    }

    fn begin_navigation(&mut self, mut req: NavRequest) {
        let url = req.url.clone();
        if url.scheme() == "javascript" {
            report(
                CompatArea::Script,
                "javascript: URL (not supported yet)",
                &ellipsize(url.as_str(), 200),
            );
            return;
        }
        // HTML §7.4.2.2 "navigate": history handling "auto" becomes
        // "replace" when the URL equals the active document's URL.
        if req.kind == NavKind::Push
            && url == self.page.borrow().url
            && self.page.borrow().kind != DocKind::Blank
        {
            req.kind = NavKind::Replace;
        }
        // HTML §7.4.2.2 "navigate" step: same document with a fragment →
        // "navigate to a fragment" (not for reloads and traversals).
        if matches!(req.kind, NavKind::Push | NavKind::Replace)
            && url.fragment().is_some()
            && self.page.borrow().kind != DocKind::Error
            && equal_except_fragment(&url, &self.page.borrow().url)
        {
            self.cancel_navigation();
            self.navigate_to_fragment(url, req.kind);
            return;
        }
        if let Initiator::Content {
            local_access,
            privileged,
            ..
        } = &req.initiator
        {
            let allowed = match url.scheme() {
                "http" | "https" => true,
                "about" => url.path() == "blank",
                "file" => *local_access,
                "ferrite" | "data" => *privileged,
                _ => true,
            };
            if !allowed {
                tracing::debug!("blocked a content-initiated navigation to {url}");
                return;
            }
        }
        self.fire_before_unload();
        self.cancel_navigation();
        self.send(EngineEvent::NavigationStarted {
            url: url.to_string(),
        });
        self.load_finished_sent = false;
        self.progress = 0.05;
        self.send(EngineEvent::LoadProgress(0.05));
        match url.scheme() {
            "about" => {
                if url.path() == "blank" {
                    let doc = internal_document("");
                    self.commit_document(doc, url, DocKind::Blank, None, None, &req);
                } else {
                    let html = internal_pages::not_found_page(url.as_str());
                    self.commit_document(
                        internal_document(&html),
                        url,
                        DocKind::Error,
                        None,
                        None,
                        &req,
                    );
                }
            }
            "ferrite" => {
                let name = url
                    .host_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| url.path().trim_matches('/').to_string())
                    .to_ascii_lowercase();
                let entries = self.setup.compat.entries();
                let dropped = self.setup.compat.dropped();
                let (html, kind) = match internal_pages::page_for(&name, &entries, dropped) {
                    Some(html) => (html, DocKind::Internal),
                    None => (internal_pages::not_found_page(url.as_str()), DocKind::Error),
                };
                self.commit_document(internal_document(&html), url, kind, None, None, &req);
            }
            "http" | "https" | "file" | "data" => self.start_fetch(req),
            scheme => {
                report(CompatArea::Net, "URL scheme (unsupported)", scheme);
                let error = NetError::UnsupportedScheme(scheme.to_string());
                self.commit_error(&req, &error);
            }
        }
    }

    fn start_fetch(&mut self, req: NavRequest) {
        let mut request = Request::get(req.url.clone()).with_destination(Destination::Document);
        request.cache_mode = req.cache_mode;
        request.user_activated = req.user_activated;
        if let Initiator::Content {
            origin,
            referrer,
            policy,
            local_access,
            ..
        } = &req.initiator
        {
            request.origin = Some(origin.clone());
            request.referrer = referrer.clone().map_or(Referrer::NoReferrer, Referrer::Url);
            request.referrer_policy = *policy;
            request.local_access = *local_access;
        }
        let (token, canceller) =
            self.env
                .loader
                .fetch(request, SinkMode::Navigation, MAX_DOCUMENT_BYTES);
        self.nav = Some(Navigation {
            token,
            canceller,
            request: req,
            expected: None,
            progress: 0.05,
            started: Instant::now(),
        });
    }

    fn cancel_navigation(&mut self) {
        if let Some(nav) = self.nav.take()
            && let Some(c) = nav.canceller
        {
            c.cancel();
        }
    }

    /// The navigation response head arrived: refuse downloads and
    /// `204`/`205` early, without fetching the body.
    fn nav_head(&mut self, head: ResponseHead) {
        let status = head.status.as_u16();
        let attachment = head
            .header_str("content-disposition")
            .is_some_and(|v| v.trim().to_ascii_lowercase().starts_with("attachment"));
        let mime = head.mime_type();
        let known_unsupported = mime.as_ref().is_some_and(|m| {
            let essence = m.essence();
            !matches!(
                essence.as_str(),
                "unknown/unknown" | "application/unknown" | "*/*" | "application/octet-stream"
            ) && matches!(classify(Some(m), b"", false), ContentKind::Unsupported(_))
        });
        let Some(nav) = self.nav.as_mut() else {
            return;
        };
        nav.expected = head
            .header_str("content-length")
            .and_then(|v| v.trim().parse::<u64>().ok());
        nav.progress = 0.1;
        if status == 204 || status == 205 {
            // HTML §7.4.2.2: no content means no navigation.
            if let Some(nav) = self.nav.take()
                && let Some(c) = nav.canceller
            {
                c.cancel();
            }
            self.send(EngineEvent::LoadFinished);
            self.load_finished_sent = true;
            return;
        }
        if (attachment || known_unsupported) && head.ok() {
            let Some(nav) = self.nav.take() else {
                return;
            };
            if let Some(c) = &nav.canceller {
                c.cancel();
            }
            let essence = mime
                .map(|m| m.essence())
                .unwrap_or_else(|| "attachment".into());
            self.commit_unsupported(nav.request, &head.url, &essence);
        }
    }

    fn nav_done(&mut self, nav: Navigation, result: Result<Box<Response>, NetError>) {
        match result {
            Ok(response) => {
                let network = nav.started.elapsed();
                self.finish_navigation(nav.request, *response, network);
            }
            Err(error) if error.is_cancelled() => {}
            Err(error) => {
                if error.is_connection_failure()
                    && let Some(fallback) = nav.request.fallback.clone()
                {
                    // Rule 5 of the input fixup: typed hosts fall back to
                    // http:// when https:// cannot connect.
                    let mut req = nav.request;
                    req.url = fallback;
                    req.fallback = None;
                    self.begin_navigation(req);
                    return;
                }
                self.commit_error(&nav.request, &error);
            }
        }
    }

    /// HTML §7.5 "load a document": build the document for a response.
    fn finish_navigation(&mut self, req: NavRequest, response: Response, network: Duration) {
        let head = &response.head;
        let mut url = head.url.clone();
        // Fetch §4.4 step: a redirect target without a fragment keeps the
        // request's fragment.
        if url.fragment().is_none()
            && let Some(f) = req.url.fragment()
        {
            url.set_fragment(Some(f));
        }
        let status = head.status.as_u16();
        if status == 204 || status == 205 {
            self.send(EngineEvent::LoadFinished);
            self.load_finished_sent = true;
            return;
        }
        check_panic_trigger(url.as_str());
        let mime = head.mime_type();
        let charset = mime.as_ref().and_then(|m| m.charset().map(str::to_string));
        let kind = classify(mime.as_ref(), &response.body, url.scheme() == "file");
        let security = security_for(&url, head.security.as_ref());
        let policy = head
            .header_str("referrer-policy")
            .and_then(ReferrerPolicy::from_header_value);
        if !head.ok() && response.body.is_empty() {
            // An HTTP error with nothing to show: our own error document,
            // and a failed load. (Error statuses with a body show the
            // server's page, as every browser does.)
            let reason = head.status.canonical_reason().unwrap_or("");
            let html = internal_pages::http_status_page(url.as_str(), status, reason);
            let doc = internal_document(&html);
            let extras = DocExtras {
                policy,
                ..DocExtras::default()
            };
            self.commit_page(req, doc, url.clone(), DocKind::Error, security, extras);
            self.send(EngineEvent::LoadFailed {
                url: url.to_string(),
                error: format!("HTTP {status} {reason}").trim_end().to_string(),
            });
            return;
        }
        let log = self.setup.compat.clone();
        let scope_url: Arc<str> = Arc::from(url.as_str());
        log.scope(Some(scope_url), || match kind {
            ContentKind::Xml | ContentKind::Svg => {
                // HTML §7.5.2 "loading XML documents" (crate::documents).
                let start = Instant::now();
                let mut loaded = if kind == ContentKind::Svg {
                    svg_document(&response.body, charset.as_deref(), &url)
                } else {
                    xml_document(&response.body, charset.as_deref(), &url)
                };
                // DOM §4.5 "content type": `createElement` creates HTML
                // elements in XHTML documents (DOM §4.6).
                loaded.doc.content_type = mime.as_ref().map(|m| Arc::from(m.essence().as_str()));
                let parse = start.elapsed();
                if let Some(e) = &loaded.error {
                    tracing::info!(url = %url, "{e}");
                }
                let extras = DocExtras {
                    title: loaded.title,
                    policy,
                    encoding: Some(loaded.encoding),
                    scripting: self.scripting_for(&url, DocKind::Html),
                    ..DocExtras::default()
                };
                // XML documents are web documents like HTML ones (the
                // Document's own `kind` says XML).
                self.commit_page(req, loaded.doc, url, DocKind::Html, security, extras);
                self.page.borrow_mut().timings.parse = parse;
                self.page.borrow_mut().timings.network = network;
            }
            ContentKind::Html if self.scripting_for(&url, DocKind::Html) => {
                let (doc, parser, encoding) =
                    start_html_bytes(response.body.to_vec(), charset.as_deref(), None);
                let extras = DocExtras {
                    policy,
                    encoding: Some(encoding),
                    scripting: true,
                    parser: Some(parser),
                    ..DocExtras::default()
                };
                self.commit_page(req, doc, url, DocKind::Html, security, extras);
                self.page.borrow_mut().timings.network = network;
            }
            ContentKind::Html => {
                let start = Instant::now();
                let (doc, encoding) = html_document(&response.body, charset.as_deref());
                let parse = start.elapsed();
                let extras = DocExtras {
                    policy,
                    encoding: Some(encoding),
                    ..DocExtras::default()
                };
                self.commit_page(req, doc, url, DocKind::Html, security, extras);
                self.page.borrow_mut().timings.parse = parse;
                self.page.borrow_mut().timings.network = network;
            }
            ContentKind::Text => {
                let (doc, encoding) = text_document(&response.body, charset.as_deref());
                let extras = DocExtras {
                    title: Some(file_name_title(&url)),
                    policy,
                    encoding: Some(encoding),
                    ..DocExtras::default()
                };
                self.commit_page(req, doc, url, DocKind::Text, security, extras);
                self.page.borrow_mut().timings.network = network;
            }
            ContentKind::Image => {
                let doc = image_document(&url);
                let extras = DocExtras {
                    title: Some(file_name_title(&url)),
                    policy,
                    prefetched: Some((url.clone(), response.body.clone())),
                    ..DocExtras::default()
                };
                self.commit_page(req, doc, url, DocKind::Image, security, extras);
                self.page.borrow_mut().timings.network = network;
            }
            ContentKind::Unsupported(essence) => {
                self.commit_unsupported(req, &url, &essence);
            }
        });
    }

    fn commit_unsupported(&mut self, req: NavRequest, url: &Url, essence: &str) {
        let html = internal_pages::unsupported_type_page(url.as_str(), essence);
        let doc = internal_document(&html);
        let security = security_for(url, None);
        self.commit_page(
            req,
            doc,
            url.clone(),
            DocKind::Error,
            security,
            DocExtras::default(),
        );
        self.send(EngineEvent::LoadFailed {
            url: url.to_string(),
            error: format!("cannot display {essence} (downloads arrive in Milestone 6)"),
        });
    }

    fn commit_error(&mut self, req: &NavRequest, error: &NetError) {
        let url = req.url.clone();
        let html = internal_pages::net_error_page(url.as_str(), error);
        let doc = internal_document(&html);
        let request = NavRequest {
            url: url.clone(),
            fallback: None,
            kind: req.kind,
            initiator: Initiator::Browser,
            cache_mode: req.cache_mode,
            user_activated: false,
            restore_scroll: None,
        };
        self.commit_page(
            request,
            doc,
            url.clone(),
            DocKind::Error,
            SecurityState::Internal,
            DocExtras::default(),
        );
        self.send(EngineEvent::LoadFailed {
            url: url.to_string(),
            error: error.to_string(),
        });
    }

    fn commit_document(
        &mut self,
        doc: ferrite_dom::Document,
        url: Url,
        kind: DocKind,
        title: Option<String>,
        policy: Option<ReferrerPolicy>,
        req: &NavRequest,
    ) {
        let security = security_for(&url, None);
        let request = NavRequest {
            url: req.url.clone(),
            fallback: None,
            kind: req.kind,
            initiator: Initiator::Browser,
            cache_mode: req.cache_mode,
            user_activated: false,
            restore_scroll: req.restore_scroll,
        };
        let extras = DocExtras {
            title,
            policy,
            ..DocExtras::default()
        };
        self.commit_page(request, doc, url, kind, security, extras);
    }

    /// Replace the page with a new document and update history (HTML
    /// §7.4.2.? "finalize a cross-document navigation").
    fn commit_page(
        &mut self,
        req: NavRequest,
        doc: ferrite_dom::Document,
        url: Url,
        kind: DocKind,
        security: SecurityState,
        extras: DocExtras,
    ) {
        self.nav = None;
        let init = PageInit {
            doc,
            url: url.clone(),
            kind,
            security: security.clone(),
            title_override: extras.title,
            referrer_policy: extras.policy,
            prefetched: extras.prefetched,
            cache_mode: req.cache_mode,
            device: self.device.clone(),
            encoding: extras.encoding.unwrap_or(encoding_rs::UTF_8),
            scripting: extras.scripting,
            parser: extras.parser,
        };
        // The old document is unloaded and its realm goes first (its host
        // holds the page).
        self.unload_document();
        let page = PageRef::new(Page::new(init, self.env.clone()));
        let old = std::mem::replace(&mut self.page, page);
        old.borrow_mut().cancel_all();
        drop(old);
        if extras.scripting
            && let Some(engine) = &self.setup.script
        {
            self.script = Some(ScriptRuntime::new(&**engine, self.page.clone()));
        }
        self.reset_document_state();
        self.attach_script_runtime();
        let title = self.display_title();
        let entry = HistoryEntry {
            url: url.clone(),
            title: title.clone(),
            scroll: Point::ZERO,
            doc_id: self.page.borrow().id,
        };
        let previous_scroll = self.history.current().map(|e| e.scroll);
        match req.kind {
            NavKind::Push => self.history.push(entry),
            NavKind::Replace => self.history.replace(entry),
            NavKind::Reload => {
                let scroll = previous_scroll.unwrap_or(Point::ZERO);
                self.history.replace(HistoryEntry { scroll, ..entry });
                self.pending_scroll = Some(PendingScroll::Restore(scroll));
            }
            NavKind::Traverse(i) => {
                self.history.set_index(i);
                let scroll = self.history.get(i).map(|e| e.scroll).unwrap_or(Point::ZERO);
                if let Some(e) = self.history.entry_mut(i) {
                    *e = HistoryEntry { scroll, ..entry };
                }
                self.pending_scroll = Some(PendingScroll::Restore(scroll));
            }
        }
        if let Some(p) = req.restore_scroll {
            self.pending_scroll = Some(PendingScroll::Restore(p));
        }
        if self.pending_scroll.is_none()
            && let Some(f) = url.fragment()
        {
            self.pending_scroll = Some(PendingScroll::Fragment(f.to_string()));
        }
        self.history.retain_doc(self.page.borrow().id);
        self.load_finished_sent = false;
        self.send(EngineEvent::Committed {
            url: url.to_string(),
            security,
        });
        self.send(EngineEvent::TitleChanged(title));
        self.send(EngineEvent::Favicon(None));
        self.send_history();
        self.set_progress(0.5);
        self.page.borrow_mut().take_title_changed();
        // Parse the rest and run the scripts that are ready.
        self.run_scripts();
    }

    fn reset_document_state(&mut self) {
        self.scroll = Point::ZERO;
        self.last_emitted_scroll = None;
        self.pending_scroll = None;
        self.layouts_seen = 0;
        self.frame.last = None;
        self.frame.painted_region = None;
        self.hover.clear();
        self.active.clear();
        self.pressed_link = None;
        if self.hovered_link.take().is_some() {
            self.send(EngineEvent::HoveredLink(None));
        }
        if self.cursor != CursorKind::Default {
            self.cursor = CursorKind::Default;
            self.send(EngineEvent::CursorChanged(CursorKind::Default));
        }
    }

    /// The title shown for the current page.
    fn display_title(&self) -> String {
        let title = match &self.page.borrow().title {
            Some(t) => t.clone(),
            None if self.page.borrow().kind == DocKind::Blank => String::new(),
            None => self.page.borrow().url.to_string(),
        };
        ellipsize(&title, MAX_TITLE_LEN)
    }

    fn send_history(&self) {
        self.send(EngineEvent::HistoryChanged {
            can_go_back: self.history.can_go_back(),
            can_go_forward: self.history.can_go_forward(),
        });
    }

    /// HTML §7.4.2.3.3 "navigate to a fragment": same document, new
    /// session history entry, scroll to the indicated part, update
    /// `:target`.
    fn navigate_to_fragment(&mut self, url: Url, kind: NavKind) {
        self.page.borrow_mut().set_url(url.clone());
        let entry = HistoryEntry {
            url: url.clone(),
            title: self.display_title(),
            scroll: self.scroll,
            doc_id: self.page.borrow().id,
        };
        if kind == NavKind::Replace {
            self.history.replace(entry);
        } else {
            self.history.push(entry);
        }
        self.pending_scroll = None;
        let fragment = url.fragment().unwrap_or("").to_string();
        self.scroll_to_fragment(&fragment);
        self.send(EngineEvent::Committed {
            url: url.to_string(),
            security: self.page.borrow().security.clone(),
        });
        self.send_history();
    }

    /// Scroll to the indicated part of the document and set `:target`.
    /// Returns false when the target has no box yet.
    fn scroll_to_fragment(&mut self, fragment: &str) -> bool {
        let indicated = self.page.borrow().indicated_part(fragment);
        match indicated {
            Indicated::Top => {
                self.page.borrow_mut().set_target(None);
                self.scroll_root_to(Point::ZERO);
                true
            }
            Indicated::Element(node) => {
                self.page.borrow_mut().set_target(Some(node));
                let position = self.page.borrow().scroll_position_for(node, self.scroll);
                match position {
                    Some(p) => {
                        self.scroll_root_to(p);
                        true
                    }
                    None => false,
                }
            }
            Indicated::Nothing => {
                self.page.borrow_mut().set_target(None);
                false
            }
        }
    }

    fn reload(&mut self, bypass_cache: bool) {
        let url = self
            .history
            .current()
            .map(|e| e.url.clone())
            .unwrap_or_else(|| self.page.borrow().url.clone());
        self.begin_navigation(NavRequest {
            url,
            fallback: None,
            kind: NavKind::Reload,
            initiator: Initiator::Browser,
            // A normal reload revalidates; a hard reload bypasses the cache.
            cache_mode: if bypass_cache {
                CacheMode::Reload
            } else {
                CacheMode::NoCache
            },
            user_activated: true,
            restore_scroll: None,
        });
    }

    fn stop(&mut self) {
        self.cancel_navigation();
        self.page.borrow_mut().cancel_all();
        if !self.load_finished_sent {
            self.load_finished_sent = true;
            self.send(EngineEvent::LoadFinished);
        }
    }

    /// HTML §7.4.6 "traverse the history by a delta".
    fn traverse(&mut self, delta: isize) {
        let Some(target) = self.history.offset(delta) else {
            return;
        };
        let Some(entry) = self.history.get(target).cloned() else {
            return;
        };
        if entry.doc_id == self.page.borrow().id && entry.doc_id != 0 {
            // Same document: a fragment traversal.
            self.cancel_navigation();
            self.history.set_index(target);
            self.page.borrow_mut().set_url(entry.url.clone());
            let fragment = entry.url.fragment().unwrap_or("").to_string();
            let indicated = self.page.borrow().indicated_part(&fragment);
            match indicated {
                Indicated::Element(n) => self.page.borrow_mut().set_target(Some(n)),
                _ => self.page.borrow_mut().set_target(None),
            }
            self.scroll_root_to(entry.scroll);
            self.send(EngineEvent::Committed {
                url: entry.url.to_string(),
                security: self.page.borrow().security.clone(),
            });
            self.send_history();
            return;
        }
        self.begin_navigation(NavRequest {
            url: entry.url,
            fallback: None,
            kind: NavKind::Traverse(target),
            initiator: Initiator::Browser,
            cache_mode: CacheMode::ForceCache,
            user_activated: false,
            restore_scroll: Some(entry.scroll),
        });
    }

    // ------------------------------------------------------------------
    // Viewport and scrolling
    // ------------------------------------------------------------------

    /// The root scroll position (headless rendering composites the
    /// viewport at this origin).
    pub(crate) fn scroll_position(&self) -> Point {
        self.scroll
    }

    fn apply_device(&mut self) {
        let zoom = self.zoom;
        let viewport = Size::new(
            (self.window_viewport.width / zoom).max(1.0),
            (self.window_viewport.height / zoom).max(1.0),
        );
        let device = Device {
            viewport,
            device_pixel_ratio: self.window_dpr * zoom,
            ..self.device.clone()
        };
        if device != self.device {
            self.device = device.clone();
            self.page.borrow_mut().set_device(device);
            self.sync_script_view();
        }
    }

    fn ui_scrolled(&mut self, p: Point) {
        let p = self.page.borrow().clamp_scroll(p);
        if self.last_emitted_scroll != Some(p) {
            // The user scrolled: stop restoring scroll positions.
            self.pending_scroll = None;
        }
        self.set_scroll(p);
    }

    fn set_scroll(&mut self, p: Point) {
        self.scroll = p;
        self.sync_script_view();
        if let Some(e) = self.history.current_mut() {
            e.scroll = p;
        }
        if let Some(region) = self.frame.painted_region
            && !self.region_covers(region)
        {
            self.page.borrow_mut().invalidate_paint();
        }
    }

    /// Scroll the root from the engine side and tell the UI.
    fn scroll_root_to(&mut self, p: Point) {
        let p = self.page.borrow().clamp_scroll(p);
        self.set_scroll(p);
        self.last_emitted_scroll = Some(p);
        self.send(EngineEvent::ScrolledTo(p));
    }

    /// The region to paint: the whole canvas for headless pages, else the
    /// viewport plus margins.
    fn paint_region(&self) -> Rect {
        let content = self.page.borrow().content_size();
        let vp = self.device.viewport;
        let width = content.width.max(vp.width);
        if self.setup.headless {
            return Rect::new(0.0, 0.0, width, content.height.max(vp.height));
        }
        let y0 = (self.scroll.y - PAINT_VIEWPORTS_BEFORE * vp.height).max(0.0);
        let y1 = self.scroll.y + vp.height * (1.0 + PAINT_VIEWPORTS_AFTER);
        Rect::new(0.0, y0, width, (y1 - y0).max(vp.height))
    }

    /// Whether `region` still covers the viewport with a one-viewport
    /// margin (or the whole canvas).
    fn region_covers(&self, region: Rect) -> bool {
        let vh = self.device.viewport.height;
        let content_h = self.page.borrow().content_size().height;
        let need_top = (self.scroll.y - vh).max(0.0);
        let need_bottom = (self.scroll.y + 2.0 * vh).min(content_h.max(vh));
        region.min_y() <= need_top && region.max_y() >= need_bottom
    }

    /// After each layout of a new document, scroll to the restored
    /// position (reload, history) or the URL's fragment. Repeated while
    /// subresources load (content may grow or move) until the user
    /// scrolls.
    fn apply_pending_scroll(&mut self) {
        let layouts = self.page.borrow().layout_count();
        if layouts == self.layouts_seen {
            return;
        }
        self.layouts_seen = layouts;
        let Some(pending) = self.pending_scroll.clone() else {
            return;
        };
        match pending {
            PendingScroll::Restore(p) => {
                let clamped = self.page.borrow().clamp_scroll(p);
                if clamped != self.scroll || self.last_emitted_scroll.is_none() {
                    self.scroll_root_to(clamped);
                }
                // Keep restoring while content grows towards the target.
                if clamped == p || !self.page.borrow().is_loading() {
                    self.pending_scroll = None;
                }
            }
            PendingScroll::Fragment(f) => {
                let before = self.scroll;
                let emitted = self.last_emitted_scroll;
                self.scroll_to_fragment_quiet(&f, before, emitted);
                if !self.page.borrow().is_loading() {
                    self.pending_scroll = None;
                }
            }
        }
    }

    /// Like [`Engine::scroll_to_fragment`], without re-sending an
    /// unchanged position.
    fn scroll_to_fragment_quiet(&mut self, fragment: &str, before: Point, emitted: Option<Point>) {
        let indicated = self.page.borrow().indicated_part(fragment);
        let target = match indicated {
            Indicated::Top => {
                self.page.borrow_mut().set_target(None);
                Some(Point::ZERO)
            }
            Indicated::Element(node) => {
                self.page.borrow_mut().set_target(Some(node));
                self.page.borrow().scroll_position_for(node, before)
            }
            Indicated::Nothing => None,
        };
        if let Some(p) = target {
            let p = self.page.borrow().clamp_scroll(p);
            if p != before || emitted.is_none() {
                self.scroll_root_to(p);
            }
        }
    }

    // ------------------------------------------------------------------
    // Frames
    // ------------------------------------------------------------------

    fn wants_frame(&self) -> bool {
        self.page.borrow().needs_update() || self.frame.page_id != self.page.borrow().id
    }

    /// When the engine thread must wake up next without a message: now
    /// when script work is left over, else the earliest of the event
    /// loop's next timer, task or idle callback (real clock only: virtual
    /// time does not pass by itself), the end of render blocking while an
    /// animation frame waits for it, and the next frame.
    pub(crate) fn next_deadline(&self, now: Instant) -> Option<Instant> {
        if self.has_script_work() {
            return Some(now);
        }
        let mut deadline: Option<Instant> = None;
        let mut consider = |t: Option<Instant>| {
            if let Some(t) = t {
                deadline = Some(deadline.map_or(t, |d| d.min(t)));
            }
        };
        if let Some(runtime) = &self.script
            && !self.clock.is_virtual()
        {
            consider(runtime.next_wakeup());
            if self.wants_animation_frame() && self.page.borrow().render_blocked(now) {
                consider(self.page.borrow().render_block_deadline());
            }
        }
        if self.visible && !self.setup.headless && self.wants_frame() {
            consider(if self.page.borrow().render_blocked(now) {
                self.page.borrow().render_block_deadline()
            } else {
                Some(match self.frame.last_at {
                    Some(t) => (t + FRAME_INTERVAL).max(now),
                    None => now,
                })
            });
        }
        deadline
    }

    /// One pass of the engine's own work between message batches: a
    /// bounded turn of the document's event loop (tasks, timers, idle
    /// callbacks), an animation frame request if callbacks wait for one,
    /// then a frame if one is due (at most one per [`FRAME_INTERVAL`]).
    pub(crate) fn tick(&mut self, now: Instant) {
        self.run_event_loop();
        self.request_animation_frame_if_needed(now);
        if !self.visible || self.setup.headless || !self.wants_frame() {
            return;
        }
        if self.page.borrow().render_blocked(now) {
            return;
        }
        if let Some(t) = self.frame.last_at
            && now < t + FRAME_INTERVAL
        {
            return;
        }
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        log.scope(Some(url), || self.produce_frame(now));
    }

    fn produce_frame(&mut self, now: Instant) {
        let new_document = self.frame.page_id != self.page.borrow().id;
        self.page.borrow_mut().update_style();
        self.page.borrow_mut().update_layout();
        self.apply_pending_scroll();
        self.flush_page_events();
        if !new_document && !self.page.borrow().needs_paint() {
            return;
        }
        let region = self.paint_region();
        let list = Arc::new(self.page.borrow_mut().paint(region));
        self.frame.painted_region = Some(region);
        self.frame.last_at = Some(now);
        self.frame.page_id = self.page.borrow().id;
        let damage = match (&self.frame.last, new_document) {
            (Some(prev), false) => match list.diff_bounds(prev) {
                None => {
                    self.frame.last = Some(list);
                    return;
                }
                Some(r) => Some(vec![r]),
            },
            _ => None,
        };
        self.frame.epoch += 1;
        self.frame.last = Some(list.clone());
        self.send(EngineEvent::Frame(Frame {
            display_list: list,
            damage,
            epoch: self.frame.epoch,
            scroll: self.scroll,
        }));
    }

    // ------------------------------------------------------------------
    // The event loop (HTML §8.1.7.3), see `crate::script::scheduler`
    // ------------------------------------------------------------------

    /// Connect a newly committed document's script runtime: the clock,
    /// what `navigator` reports, visibility (timer throttling) and the
    /// viewport.
    fn attach_script_runtime(&mut self) {
        let navigator = match &self.setup.net {
            Some(net) => NavigatorInfo::from_config(net.config()),
            None => NavigatorInfo::default(),
        };
        let clock = self.clock.clone();
        let hidden = !self.visible;
        if let Some(runtime) = self.script.as_mut() {
            runtime.attach(clock, navigator, hidden);
        }
        self.sync_script_view();
    }

    /// Settle the `img.decode()` promises whose image finished loading
    /// (or failed) in this batch of messages, and run their reactions.
    fn settle_image_decodes(&mut self) {
        let Some(runtime) = self.script.as_mut() else {
            return;
        };
        let realm = &mut *runtime.realm;
        match crate::script::bindings::html_elements::settle_image_decodes(realm) {
            Ok(true) => runtime.host.microtask_checkpoint(realm),
            Ok(false) => {}
            Err(thrown) => {
                let report = realm.error_report(&thrown);
                tracing::warn!(message = %report.message, "settling image decodes failed");
            }
        }
    }

    /// HTML "checking if unloading is canceled" before a cross-document
    /// navigation: `beforeunload` at the current document. A cancel would
    /// ask the user to confirm; there is no prompt, so it is logged and the
    /// navigation goes ahead.
    fn fire_before_unload(&mut self) {
        let Some(runtime) = self.script.as_mut() else {
            return;
        };
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        let proceed = log.scope(Some(url), || {
            crate::script::loading::before_unload(&mut *runtime.realm, &runtime.host)
        });
        if !proceed {
            report(
                CompatArea::Script,
                "beforeunload confirmation prompt (navigated without asking)",
                "",
            );
        }
    }

    /// HTML "unload a document" for the document being replaced: its
    /// `pagehide` and `unload` listeners run, then its realm is dropped.
    fn unload_document(&mut self) {
        let Some(mut runtime) = self.script.take() else {
            return;
        };
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        log.scope(Some(url), || {
            crate::script::loading::unload(&mut *runtime.realm, &runtime.host);
        });
    }

    /// Tell the document's window the current viewport and scroll
    /// position (`innerWidth`, `scrollY`, …).
    pub(crate) fn sync_script_view(&self) {
        if let Some(runtime) = &self.script {
            runtime.set_view(&self.device, self.scroll);
            crate::script::bindings::events::set_root_scroll(
                &runtime.host,
                f64::from(self.scroll.x),
                f64::from(self.scroll.y),
            );
        }
    }

    /// Run one bounded turn of the document's event loop (see
    /// [`ScriptRuntime::run_turn`]). Returns whether runnable work is
    /// left.
    pub(crate) fn run_event_loop(&mut self) -> bool {
        if self.script.is_none() {
            return false;
        }
        self.sync_script_view();
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        let Some(runtime) = self.script.as_mut() else {
            return false;
        };
        let more = log.scope(Some(url), || runtime.run_turn());
        self.follow_activations();
        more
    }

    /// Animation frame callbacks wait for a rendering opportunity.
    fn wants_animation_frame(&self) -> bool {
        self.script
            .as_ref()
            .is_some_and(ScriptRuntime::has_animation_frame_callbacks)
    }

    /// Ask the UI for an animation frame when callbacks wait for one, the
    /// tab is visible, rendering is not blocked and no request is
    /// outstanding (the protocol in [`crate::messages`]).
    fn request_animation_frame_if_needed(&mut self, now: Instant) {
        if self.setup.headless
            || !self.visible
            || self.animation_frame_requested
            || !self.wants_animation_frame()
            || self.page.borrow().render_blocked(now)
        {
            return;
        }
        self.animation_frame_requested = true;
        self.send(EngineEvent::AnimationFrameRequested);
    }

    /// [`EngineCommand::AnimationFrame`]: the window showing the tab is
    /// drawing a frame. Run "update the rendering" with this moment as
    /// the frame's time, unless the tab was hidden or rendering became
    /// blocked meanwhile (then the callbacks keep waiting and are asked
    /// for again once that changes).
    fn animation_frame(&mut self) {
        self.animation_frame_requested = false;
        let now = Instant::now();
        if self.setup.headless || !self.visible || self.page.borrow().render_blocked(now) {
            return;
        }
        self.update_the_rendering(now);
        // Callbacks registered by these callbacks need the next frame.
        self.request_animation_frame_if_needed(now);
    }

    /// HTML §8.1.7.3 "update the rendering" for the document: run the
    /// animation frame callbacks, then style, layout and paint, producing
    /// the frame at once (not at the next [`FRAME_INTERVAL`]) so animation
    /// keeps pace with the display.
    fn update_the_rendering(&mut self, now: Instant) {
        self.run_animation_frame_callbacks();
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        log.scope(Some(url), || self.produce_frame(now));
    }

    /// HTML §8.10 "run the animation frame callbacks" for the document.
    pub(crate) fn run_animation_frame_callbacks(&mut self) {
        if self.script.is_none() {
            return;
        }
        self.sync_script_view();
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        if let Some(runtime) = self.script.as_mut() {
            log.scope(Some(url), || runtime.run_animation_frame_callbacks());
        }
        self.flush_page_events();
        self.follow_activations();
    }

    /// Switch documents (the current one and later ones) to a virtual
    /// clock starting now, which only [`Engine::advance_virtual_time`]
    /// moves. No effect if the clock is virtual already.
    pub(crate) fn use_virtual_clock(&mut self) {
        if self.clock.is_virtual() {
            return;
        }
        self.clock = Clock::virtual_at(Instant::now());
        if let Some(runtime) = &self.script {
            runtime.set_clock(self.clock.clone());
        }
    }

    /// Move the virtual clock forward by `by`, running the event loop at
    /// each moment work becomes due on the way (timers fire at their due
    /// times, in order). At most [`MAX_VIRTUAL_STEPS`] stops are made;
    /// work still due after that runs at the target time. Switches to the
    /// virtual clock first if needed.
    pub(crate) fn advance_virtual_time(&mut self, by: Duration) {
        self.use_virtual_clock();
        let start = self.clock.now();
        let target = start.checked_add(by).unwrap_or(start);
        for _ in 0..MAX_VIRTUAL_STEPS {
            let next = self.script.as_ref().and_then(ScriptRuntime::next_wakeup);
            match next {
                Some(t) if t <= target => {
                    self.clock.advance_to(t);
                    self.drain_event_loop();
                }
                _ => break,
            }
        }
        self.clock.advance_to(target);
        self.drain_event_loop();
    }

    /// Run event loop turns while work is runnable now, at most
    /// [`MAX_DRAIN_TURNS`] of them.
    pub(crate) fn drain_event_loop(&mut self) {
        for _ in 0..MAX_DRAIN_TURNS {
            if !self.run_event_loop() {
                break;
            }
        }
        self.after_messages();
    }

    /// What the document's event loop holds (nothing without scripting).
    pub(crate) fn pending_script_work(&self) -> Pending {
        self.script
            .as_ref()
            .map_or_else(Pending::default, ScriptRuntime::pending)
    }

    /// Headless rendering: the full update, the whole canvas.
    pub(crate) fn render_now(&mut self) -> Arc<DisplayList> {
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        log.scope(Some(url), || {
            self.page.borrow_mut().update_style();
            self.page.borrow_mut().update_layout();
            self.apply_pending_scroll();
            self.flush_page_events();
            let region = self.paint_region();
            let list = Arc::new(self.page.borrow_mut().paint(region));
            self.frame.last = Some(list.clone());
            self.frame.page_id = self.page.borrow().id;
            list
        })
    }

    /// Restyle so CSS images are discovered (headless loading).
    pub(crate) fn discover_css_images(&mut self) {
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        log.scope(Some(url), || self.page.borrow_mut().update_style());
    }

    // ------------------------------------------------------------------
    // Input
    // ------------------------------------------------------------------

    /// UI input. Without a realm (scripting disabled) it only drives the
    /// engine's own behaviour (`:hover`/`:active`, cursors, links,
    /// scrolling); with one, the input is first dispatched as DOM events
    /// (`crate::script::bindings::interaction::input`) and the default
    /// actions run only when the events were not canceled.
    fn input(&mut self, event: InputEvent) {
        match event {
            InputEvent::MouseMove {
                position,
                modifiers,
            } => self.mouse_move(position, modifiers),
            InputEvent::MouseLeave => self.mouse_leave(),
            InputEvent::MouseDown {
                position,
                button,
                modifiers,
                click_count,
            } => self.mouse_down(position, button, modifiers, click_count),
            InputEvent::MouseUp {
                position,
                button,
                modifiers,
            } => self.mouse_up(position, button, modifiers),
            InputEvent::Wheel {
                position,
                delta,
                modifiers,
            } => self.wheel(position, delta, modifiers),
            InputEvent::KeyDown {
                key,
                modifiers,
                repeat,
            } => self.key_down(&key, modifiers, repeat),
            InputEvent::KeyUp { key, modifiers } => self.key_up(&key, modifiers),
            InputEvent::TextInput { .. } => {}
        }
    }

    /// A mouse input event at `position` (page coordinates) over `hit`, as
    /// the DOM sees it (viewport coordinates).
    fn dom_pointer(
        &self,
        position: Point,
        hit: Option<ferrite_dom::NodeId>,
        modifiers: Modifiers,
    ) -> crate::script::bindings::interaction::input::Pointer {
        crate::script::bindings::interaction::input::Pointer {
            hit,
            client: Point::new(position.x - self.scroll.x, position.y - self.scroll.y),
            modifiers,
        }
    }

    /// The element under `position` (text hits report their parent).
    fn hit_element_at(&self, position: Point) -> Option<ferrite_dom::NodeId> {
        let page = self.page.borrow();
        let hit = page.hit_test(position)?;
        page.hit_element(&hit)
    }

    /// Follow the hyperlink whose activation behaviour ran during the
    /// events just dispatched (a click, or `click()` from a listener; HTML
    /// §4.6.4 "follow the hyperlink", with the activating event's button
    /// and modifier keys). A later activation replaced earlier ones, as a
    /// later navigation cancels an earlier one. Returns whether one was
    /// followed. Engine code that runs script outside input (scripts,
    /// tasks, timers, animation frames) calls this afterwards too.
    pub(crate) fn follow_activations(&mut self) -> bool {
        let Some(runtime) = self.script.as_ref() else {
            return false;
        };
        let Some(activation) = crate::script::bindings::events::take_link_activation(&runtime.host)
        else {
            return false;
        };
        let button = if activation.button == 1 {
            MouseButton::Middle
        } else {
            MouseButton::Left
        };
        self.follow_link_with(
            activation.link,
            activation.url,
            button,
            activation.modifiers,
            activation.user_activated,
        );
        true
    }

    fn mouse_move(&mut self, position: Point, modifiers: Modifiers) {
        let hit = self.page.borrow().hit_test(position);
        let element = hit.as_ref().and_then(|h| self.page.borrow().hit_element(h));
        let chain = self.page.borrow().element_chain(element);
        if chain != self.hover {
            let old = std::mem::take(&mut self.hover);
            self.page
                .borrow_mut()
                .move_state(&old, &chain, ElementState::HOVER);
            self.hover = chain;
        }
        let link = element.and_then(|e| self.page.borrow().link_for(e));
        let link_url = link.as_ref().map(|(_, u)| u.to_string());
        if link_url != self.hovered_link {
            self.hovered_link = link_url.clone();
            self.send(EngineEvent::HoveredLink(link_url));
        }
        let over_text = hit.as_ref().is_some_and(|h| h.text_offset.is_some());
        let cursor = self
            .page
            .borrow()
            .cursor_for(element, over_text, link.is_some());
        if cursor != self.cursor {
            self.cursor = cursor;
            self.send(EngineEvent::CursorChanged(cursor));
        }
        if self.script.is_some() {
            let pointer = self.dom_pointer(position, element, modifiers);
            if let Some(rt) = self.script.as_mut() {
                crate::script::bindings::interaction::input::pointer_move(
                    &mut *rt.realm,
                    &rt.host,
                    &pointer,
                );
            }
            self.follow_activations();
        }
    }

    fn mouse_leave(&mut self) {
        let old = std::mem::take(&mut self.hover);
        self.page
            .borrow_mut()
            .move_state(&old, &[], ElementState::HOVER);
        if self.hovered_link.take().is_some() {
            self.send(EngineEvent::HoveredLink(None));
        }
        if self.cursor != CursorKind::Default {
            self.cursor = CursorKind::Default;
            self.send(EngineEvent::CursorChanged(CursorKind::Default));
        }
        if let Some(rt) = self.script.as_mut() {
            crate::script::bindings::interaction::input::pointer_leave(&mut *rt.realm, &rt.host);
            self.follow_activations();
        }
    }

    fn mouse_down(
        &mut self,
        position: Point,
        button: MouseButton,
        modifiers: Modifiers,
        click_count: u32,
    ) {
        let element = self.hit_element_at(position);
        if self.script.is_some() {
            let page_id = self.page.borrow().id;
            let pointer = self.dom_pointer(position, element, modifiers);
            if let Some(rt) = self.script.as_mut() {
                let not_canceled = crate::script::bindings::interaction::input::pointer_down(
                    &mut *rt.realm,
                    &rt.host,
                    &pointer,
                    button,
                    click_count,
                );
                // UI Events §5.3: moving the focus is a default action of
                // `mousedown` (HTML §6.6.4: activating a click focusable
                // area focuses it); a canceled `pointerdown` prevents it
                // too, as it prevents `mousedown`.
                if not_canceled != Some(false)
                    && matches!(
                        button,
                        MouseButton::Left | MouseButton::Middle | MouseButton::Right
                    )
                {
                    crate::script::bindings::interaction::focus::focus_for_pointer(
                        &mut *rt.realm,
                        &rt.host,
                        element,
                    );
                }
            }
            self.follow_activations();
            if self.page.borrow().id != page_id {
                return;
            }
        }
        match button {
            MouseButton::Back => return self.traverse(-1),
            MouseButton::Forward => return self.traverse(1),
            MouseButton::Right => return,
            MouseButton::Left | MouseButton::Middle => {}
        }
        if button == MouseButton::Left {
            let chain = self.page.borrow().element_chain(element);
            let old = std::mem::take(&mut self.active);
            self.page
                .borrow_mut()
                .move_state(&old, &chain, ElementState::ACTIVE);
            self.active = chain;
        }
        self.pressed_link = element
            .and_then(|e| self.page.borrow().link_for(e))
            .map(|(n, _)| (n, button));
    }

    fn mouse_up(&mut self, position: Point, button: MouseButton, modifiers: Modifiers) {
        if button == MouseButton::Left {
            let old = std::mem::take(&mut self.active);
            self.page
                .borrow_mut()
                .move_state(&old, &[], ElementState::ACTIVE);
        }
        let pressed_link = self.pressed_link.take();
        let element = self.hit_element_at(position);
        if self.script.is_some() {
            let page_id = self.page.borrow().id;
            let pointer = self.dom_pointer(position, element, modifiers);
            let mut release = crate::script::bindings::interaction::input::Release::default();
            if let Some(rt) = self.script.as_mut() {
                release = crate::script::bindings::interaction::input::pointer_up(
                    &mut *rt.realm,
                    &rt.host,
                    &pointer,
                    button,
                );
            }
            // A hyperlink's activation behaviour asked to be followed: that
            // is the click's default action, done.
            if self.follow_activations() || self.page.borrow().id != page_id {
                return;
            }
            // A canceled `click` or `auxclick` has no default action. A
            // dispatched `click` ran the target's activation behaviour
            // (DOM §2.9 "dispatch"), so it decided. The middle button's
            // link opening is the browser's own default action, below, as
            // is following the pressed link when no click could be fired.
            match release.click {
                Some(false) => return,
                Some(true) if button == MouseButton::Left => return,
                _ => {}
            }
        }
        let Some((pressed, pressed_button)) = pressed_link else {
            return;
        };
        if pressed_button != button {
            return;
        }
        let Some((link, url)) = element.and_then(|e| self.page.borrow().link_for(e)) else {
            return;
        };
        if link != pressed {
            return;
        }
        self.follow_link(link, url, button, modifiers);
    }

    /// HTML §4.6.4 "follow the hyperlink" for a user click.
    pub(crate) fn follow_link(
        &mut self,
        link: ferrite_dom::NodeId,
        url: Url,
        button: MouseButton,
        modifiers: Modifiers,
    ) {
        self.follow_link_with(link, url, button, modifiers, true);
    }

    /// HTML §4.6.4 "follow the hyperlink"; `user_activated`: the user
    /// clicked (HTML "user navigation involvement" is "activation"), not a
    /// script.
    fn follow_link_with(
        &mut self,
        link: ferrite_dom::NodeId,
        url: Url,
        button: MouseButton,
        modifiers: Modifiers,
        user_activated: bool,
    ) {
        let link_target = self.page.borrow().link_target(link);
        if let Some(target) = link_target {
            let t = target.trim().to_ascii_lowercase();
            if !matches!(t.as_str(), "_self" | "_top" | "_parent") {
                report(
                    CompatArea::Html,
                    "link target (new browsing context opened in this tab)",
                    &target,
                );
            }
        }
        if button == MouseButton::Middle
            || modifiers.platform
            || modifiers.control
            || modifiers.shift
        {
            report(
                CompatArea::Other,
                "open link in a new tab or window (opened in this tab)",
                "",
            );
        }
        let download = self
            .page
            .borrow()
            .doc
            .element(link)
            .is_some_and(|e| e.has_attr(&ferrite_dom::Atom::from("download")));
        if download {
            report(
                CompatArea::Html,
                "download attribute (navigated instead; downloads arrive in Milestone 6)",
                "",
            );
        }
        let noreferrer = self.page.borrow().link_has_rel(link, "noreferrer");
        let policy = self
            .page
            .borrow()
            .doc
            .element(link)
            .and_then(|e| e.get_attr(&ferrite_dom::atoms::REFERRERPOLICY))
            .and_then(ReferrerPolicy::parse)
            .unwrap_or(self.page.borrow().referrer_policy());
        let privileged = self.page.borrow().kind == DocKind::Internal
            || matches!(self.page.borrow().url.scheme(), "file" | "data" | "ferrite");
        let initiator = Initiator::Content {
            origin: self.page.borrow().url.origin(),
            referrer: (!noreferrer).then(|| self.page.borrow().url.clone()),
            policy,
            local_access: self.page.borrow().local_access(),
            privileged,
        };
        self.begin_navigation(NavRequest {
            url,
            fallback: None,
            kind: NavKind::Push,
            initiator,
            cache_mode: CacheMode::Default,
            user_activated,
            restore_scroll: None,
        });
    }

    /// Scroll nested scroll containers under the pointer (innermost first,
    /// chaining outward while a container is at its limit), unless a
    /// `wheel` listener canceled the event. The root is scrolled by the UI
    /// without a round trip, so canceling cannot stop root scrolling.
    fn wheel(&mut self, position: Point, delta: Point, modifiers: Modifiers) {
        let clean = |v: f32| {
            if v.is_finite() {
                v.clamp(-1.0e5, 1.0e5)
            } else {
                0.0
            }
        };
        let mut remaining = Point::new(clean(delta.x), clean(delta.y));
        if remaining == Point::ZERO {
            return;
        }
        if self.script.is_some() {
            let page_id = self.page.borrow().id;
            let element = self.hit_element_at(position);
            let pointer = self.dom_pointer(position, element, modifiers);
            let mut not_canceled = None;
            if let Some(rt) = self.script.as_mut() {
                not_canceled = crate::script::bindings::interaction::input::wheel(
                    &mut *rt.realm,
                    &rt.host,
                    &pointer,
                    remaining,
                );
            }
            self.follow_activations();
            if not_canceled == Some(false) || self.page.borrow().id != page_id {
                return;
            }
        }
        let containers = self.page.borrow_mut().scroll_containers().to_vec();
        if containers.is_empty() {
            return;
        }
        let offsets = self.page.borrow().scroll_offsets.clone();
        let shift_of = |ids: &[u64]| {
            ids.iter().fold(Point::ZERO, |acc, id| {
                let o = offsets.get(id).copied().unwrap_or(Point::ZERO);
                Point::new(acc.x + o.x, acc.y + o.y)
            })
        };
        let mut hits: Vec<&crate::page::ScrollContainer> = containers
            .iter()
            .filter(|c| {
                let s = shift_of(&c.ancestors);
                c.rect.translate(-s.x, -s.y).contains(position)
            })
            .collect();
        hits.sort_by_key(|c| std::cmp::Reverse(c.ancestors.len()));
        let mut changed = false;
        for c in hits {
            let current = self
                .page
                .borrow()
                .scroll_offsets
                .get(&c.id)
                .copied()
                .unwrap_or(Point::ZERO);
            let mut next = current;
            if c.scroll_x && remaining.x != 0.0 {
                next.x = (current.x + remaining.x).clamp(0.0, c.max.x);
                remaining.x -= next.x - current.x;
            }
            if c.scroll_y && remaining.y != 0.0 {
                next.y = (current.y + remaining.y).clamp(0.0, c.max.y);
                remaining.y -= next.y - current.y;
            }
            if next != current {
                self.page.borrow_mut().scroll_offsets.insert(c.id, next);
                changed = true;
            }
            if remaining.x.abs() < 0.01 && remaining.y.abs() < 0.01 {
                break;
            }
        }
        if changed {
            self.page.borrow_mut().invalidate_paint();
        }
    }

    /// A key was pressed: `keydown`/`keypress` at the focused element,
    /// then, unless canceled, keyboard scrolling of the root (no focusable
    /// text controls before Milestone 5).
    fn key_down(&mut self, key: &str, modifiers: Modifiers, repeat: bool) {
        if self.script.is_some() {
            let page_id = self.page.borrow().id;
            let mut not_canceled = None;
            if let Some(rt) = self.script.as_mut() {
                not_canceled = crate::script::bindings::interaction::input::key_down(
                    &mut *rt.realm,
                    &rt.host,
                    key,
                    modifiers,
                    repeat,
                );
            }
            self.follow_activations();
            if not_canceled == Some(false) || self.page.borrow().id != page_id {
                return;
            }
        }
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let vp = self.device.viewport;
        let page_step = (vp.height * 0.875).max(KEY_SCROLL_STEP);
        let s = self.scroll;
        let target = match key {
            "ArrowDown" | "Down" => Point::new(s.x, s.y + KEY_SCROLL_STEP),
            "ArrowUp" | "Up" => Point::new(s.x, s.y - KEY_SCROLL_STEP),
            "ArrowRight" | "Right" => Point::new(s.x + KEY_SCROLL_STEP, s.y),
            "ArrowLeft" | "Left" => Point::new(s.x - KEY_SCROLL_STEP, s.y),
            "PageDown" => Point::new(s.x, s.y + page_step),
            "PageUp" => Point::new(s.x, s.y - page_step),
            " " | "Spacebar" if modifiers.shift => Point::new(s.x, s.y - page_step),
            " " | "Spacebar" => Point::new(s.x, s.y + page_step),
            "Home" => Point::new(s.x, 0.0),
            "End" => Point::new(s.x, f32::MAX),
            _ => return,
        };
        let target = self.page.borrow().clamp_scroll(target);
        if target != self.scroll {
            self.pending_scroll = None;
            self.scroll_root_to(target);
        }
    }

    /// A key was released: `keyup` at the focused element.
    fn key_up(&mut self, key: &str, modifiers: Modifiers) {
        if let Some(rt) = self.script.as_mut() {
            crate::script::bindings::interaction::input::key_up(
                &mut *rt.realm,
                &rt.host,
                key,
                modifiers,
            );
            self.follow_activations();
        }
    }

    // ------------------------------------------------------------------
    // Crash recovery
    // ------------------------------------------------------------------

    /// Replace the page with an internal "this page crashed" document
    /// after a panic (state may be inconsistent: only plain data is kept).
    pub(crate) fn recover(&mut self, reason: &str) {
        if let Some(nav) = self.nav.take()
            && let Some(c) = nav.canceller
        {
            c.cancel();
        }
        self.page.borrow_mut().cancel_all();
        self.send(EngineEvent::Crashed {
            reason: reason.to_string(),
        });
        let url = self
            .history
            .current()
            .map(|e| e.url.clone())
            .unwrap_or_else(|| self.page.borrow().url.clone());
        let html = internal_pages::crash_page(Some(url.as_str()), reason);
        let init = PageInit {
            doc: internal_document(&html),
            url,
            kind: DocKind::Error,
            security: SecurityState::Internal,
            title_override: None,
            referrer_policy: None,
            prefetched: None,
            cache_mode: CacheMode::Default,
            device: self.device.clone(),
            encoding: encoding_rs::UTF_8,
            scripting: false,
            parser: None,
        };
        self.script = None;
        self.page = PageRef::new(Page::new(init, self.env.clone()));
        self.reset_document_state();
        self.history.retain_doc(self.page.borrow().id);
        self.send(EngineEvent::TitleChanged(self.display_title()));
        if !self.load_finished_sent {
            // End the UI's loading indicator.
            self.load_finished_sent = true;
            self.send(EngineEvent::LoadFinished);
        }
        self.frame.page_id = 0;
        // The UI drops an outstanding animation frame request when it
        // sees `Crashed`; the crash page has no callbacks anyway.
        self.animation_frame_requested = false;
    }

    /// A last-resort engine after recovery itself failed (keeping the
    /// clock, so a headless page's virtual time stays virtual).
    pub(crate) fn fresh(&self) -> Self {
        let tx = self.env.loader.sender().clone();
        let mut engine = Self::new(self.tab, self.setup.clone(), self.sink.clone(), tx);
        engine.clock = self.clock.clone();
        engine
    }
}

/// `about:blank` (`Url` has no infallible constructor; the literal parses).
pub(crate) fn about_blank() -> Url {
    match Url::parse("about:blank") {
        Ok(url) => url,
        Err(e) => unreachable!("about:blank must parse: {e}"),
    }
}
