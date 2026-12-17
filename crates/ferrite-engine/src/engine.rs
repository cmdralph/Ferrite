//! The per-tab engine core: navigation, session history, frames and
//! input, driven by [`Msg`]s. The tab thread ([`crate::tab`]) and the
//! synchronous [`crate::HeadlessPage`] both drive an [`Engine`].

mod fetching;
mod navigation;
mod scrolling;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ferrite_css::Device;
use ferrite_dom::ElementState;
use ferrite_gfx::compat::{CompatArea, report};
use ferrite_gfx::{CompatLog, Point, Rect, Size, TextMeasurer};
use ferrite_net::{
    CacheMode, Canceller, Destination, Fetcher, HeaderMap, HeaderName, HeaderValue, NetError,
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
use crate::history::{HistoryEntry, HistoryHandle, equal_except_fragment};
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
    /// A document committed again for an encoding change takes the state,
    /// scroll position and scroll restoration mode from this entry (what
    /// the first commit's request inherited), not from what the aborted
    /// first run left in the session history.
    pub inherit: Option<HistoryEntry>,
    /// The document is committed again for an encoding change: it replaces
    /// the document, not the navigation that may be in flight, which goes
    /// on.
    pub restart: bool,
}

/// What the engine needs besides the event sink.
#[derive(Clone)]
pub(crate) struct EngineSetup {
    pub net: Option<Arc<dyn Fetcher>>,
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
    /// `localStorage` and the `storage` event channels.
    pub storage: Arc<crate::WebStorage>,
}

/// How a navigation updates session history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NavKind {
    Push,
    Replace,
    /// Reload the session history entry with this id
    /// ([`crate::history::HistoryEntry::id`]).
    Reload(u64),
    /// Traverse to the entry with this id (not an index: the history may
    /// change while the document loads).
    Traverse(u64),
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
    /// The user started it from the browser's own UI (a typed URL, the
    /// Reload, Back and Forward buttons), as opposed to a page (a link
    /// the user clicked included) or the engine itself.
    pub browser_initiated: bool,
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
    history: HistoryHandle,
    nav: Option<Navigation>,
    /// The entry the document last committed inherited its state from
    /// (before its scripts ran), for [`Engine::restart_with_encoding`].
    inherited_entry: Option<HistoryEntry>,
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
    /// The tab's `sessionStorage` areas (HTML §12.2.3): they outlive the
    /// documents and a crash recovery.
    session: Rc<RefCell<ferrite_store::SessionStorage>>,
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
            history: HistoryHandle::default(),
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
            inherited_entry: None,
            shutdown: false,
            clock: Clock::default(),
            animation_frame_requested: false,
            session: Rc::default(),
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
            Msg::Script { token, event } => self.script_fetch_event(token, event),
            Msg::Storage(delivery) => {
                if let Some(runtime) = &self.script {
                    crate::script::bindings::storage::receive(&runtime.host, delivery);
                }
            }
            Msg::StorageOverflow => crate::script::bindings::storage::report_overflow(),
            // Answered by the tab loop before it reaches the engine.
            Msg::Ping(_) => {}
        }
    }

    fn command(&mut self, cmd: EngineCommand) {
        match cmd {
            EngineCommand::Navigate { input } => self.navigate_input(&input),
            EngineCommand::Reload { bypass_cache } => self.reload(bypass_cache),
            EngineCommand::Stop => self.stop(),
            EngineCommand::GoBack => self.traverse(-1, true),
            EngineCommand::GoForward => self.traverse(1, true),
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
            if let Some(mut e) = self.history.current_mut() {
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
        self.apply_script_requests();
    }

    /// Enable (or disable) scripting for the documents committed from now
    /// on.
    pub(crate) fn set_script(&mut self, engine: Option<Arc<dyn ferrite_script::ScriptEngine>>) {
        self.setup.script = engine;
    }

    /// Use `storage` for the documents committed from now on.
    pub(crate) fn set_web_storage(&mut self, storage: Arc<crate::WebStorage>) {
        self.setup.storage = storage;
    }

    /// Script work is left over from the last turn (the engine wakes up
    /// again at once).
    pub(crate) fn has_script_work(&self) -> bool {
        self.script.as_ref().is_some_and(|runtime| {
            runtime.has_more_work()
                || crate::script::bindings::navigation::has_pending(&runtime.host)
        })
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
            browser_initiated: false,
        };
        let (doc, parser, encoding) = start_html_bytes(bytes, None, Some(encoding));
        let extras = DocExtras {
            policy,
            encoding: Some(encoding),
            scripting: true,
            parser: Some(parser),
            inherit: self.inherited_entry.take(),
            restart: true,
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
            Some(net) => NavigatorInfo::from_client(&net.client()),
            None => NavigatorInfo::default(),
        };
        let clock = self.clock.clone();
        let hidden = !self.visible;
        let storage = crate::script::bindings::storage::StorageEnv {
            tab: self.tab,
            web: self.setup.storage.clone(),
            session: self.session.clone(),
        };
        if let Some(runtime) = self.script.as_mut() {
            runtime.attach(clock, navigator, hidden);
            crate::script::bindings::storage::attach(&runtime.host, storage);
        }
        self.sync_script_view();
    }

    /// Tell the storage service the origin of the current document, so
    /// that only tabs whose document can see a `localStorage` change are
    /// sent its notice: none without scripting or with an opaque origin
    /// (the conditions of `storage::receive`).
    pub(crate) fn publish_storage_origin(&self) {
        let origin = self.script.as_ref().and_then(|_| {
            let origin = self.page.borrow().url.origin();
            origin.is_tuple().then(|| origin.ascii_serialization())
        });
        self.setup.storage.set_origin(self.tab, origin);
    }

    /// Settle the `img.decode()` promises whose image finished loading
    /// (or failed) in this batch of messages, and run their reactions.
    fn settle_image_decodes(&mut self) {
        let Some(runtime) = self.script.as_mut() else {
            return;
        };
        let realm = &mut *runtime.realm;
        match crate::script::bindings::html_elements::settle_image_decodes(realm) {
            Ok(true) => {
                runtime.host.microtask_checkpoint(realm);
                self.apply_script_requests();
            }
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
        self.apply_script_requests();
        // Requests may have queued tasks (`hashchange`) or left more
        // requests (a `popstate` listener navigating again).
        more || self.script.as_ref().is_some_and(|runtime| {
            runtime.has_runnable_work()
                || crate::script::bindings::navigation::has_pending(&runtime.host)
        })
    }

    /// Animation frame callbacks wait for a rendering opportunity.
    fn wants_animation_frame(&self) -> bool {
        self.script
            .as_ref()
            .is_some_and(ScriptRuntime::has_animation_frame_callbacks)
            || self.rendering_steps_pending()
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

    /// HTML §8.1.7.3 "update the rendering" for the document: the resize
    /// and scroll steps, the media query changes and the animation frame
    /// callbacks ([`Engine::run_animation_frame_callbacks`]), then style,
    /// layout and paint, producing the frame at once (not at the next
    /// [`FRAME_INTERVAL`]) so animation keeps pace with the display.
    fn update_the_rendering(&mut self, now: Instant) {
        self.run_animation_frame_callbacks();
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        log.scope(Some(url), || self.produce_frame(now));
    }

    /// CSSOM View §4.2 "evaluate media queries and report changes" for
    /// the document: a no-op unless the device changed since the last
    /// evaluation (see [`ScriptRuntime::evaluate_media_queries`]).
    pub(crate) fn report_media_query_changes(&mut self) {
        if self.script.is_none() {
            return;
        }
        self.sync_script_view();
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        if let Some(runtime) = self.script.as_mut() {
            log.scope(Some(url), || runtime.evaluate_media_queries());
        }
        self.flush_page_events();
        self.apply_script_requests();
    }

    /// The script-visible steps of HTML §8.1.7.3 "update the rendering", in
    /// order: "run the resize steps", "run the scroll steps", CSSOM View
    /// §4.2 "evaluate media queries and report changes", then HTML §8.10
    /// "run the animation frame callbacks" for the document.
    pub(crate) fn run_animation_frame_callbacks(&mut self) {
        if self.script.is_none() {
            return;
        }
        self.sync_script_view();
        self.run_scroll_and_resize_steps();
        self.report_media_query_changes();
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        if let Some(runtime) = self.script.as_mut() {
            log.scope(Some(url), || runtime.run_animation_frame_callbacks());
        }
        self.flush_page_events();
        self.apply_script_requests();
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

    /// A press or release is meant for what the page is now, not for the
    /// last frame: right after a load there is no layout to hit yet, and a
    /// click there would be lost.
    fn flush_for_hit_test(&mut self) {
        let log = self.setup.compat.clone();
        let url = self.page.borrow().url_arc();
        log.scope(Some(url), || self.page.borrow_mut().flush_layout());
    }

    /// The element under `position` (text hits report their parent).
    fn hit_element_at(&self, position: Point) -> Option<ferrite_dom::NodeId> {
        let page = self.page.borrow();
        let hit = page.hit_test(position, self.scroll)?;
        page.hit_element(&hit)
    }

    /// Follow the hyperlink whose activation behaviour ran during the
    /// events just dispatched (a click, or `click()` from a listener; HTML
    /// §4.6.4 "follow the hyperlink", with the activating event's button
    /// and modifier keys). A later activation replaced earlier ones, as a
    /// later navigation cancels an earlier one. Returns whether one was
    /// followed. Engine code that runs script outside input (scripts,
    /// tasks, timers, animation frames) calls this afterwards too.
    pub(crate) fn apply_script_requests(&mut self) -> bool {
        self.apply_geometry_requests();
        // A hyperlink that does not start a document navigation of its own
        // (a fragment of this document, `javascript:`) happened before a
        // navigation the script recorded after or before it, and does not
        // cancel it.
        let mut acted = false;
        if let Some(runtime) = self.script.as_ref()
            && let Some(activation) =
                crate::script::bindings::events::take_local_link_activation(&runtime.host)
        {
            self.follow_activation(activation);
            acted = true;
        }
        // `location`, `history` and `pushState` (a later one replaces an
        // earlier hyperlink activation that navigates, and the other way
        // round).
        if self.apply_navigation_requests() {
            return true;
        }
        let Some(runtime) = self.script.as_ref() else {
            return acted;
        };
        let Some(activation) = crate::script::bindings::events::take_link_activation(&runtime.host)
        else {
            return acted;
        };
        self.follow_activation(activation);
        true
    }

    fn follow_activation(&mut self, activation: crate::script::bindings::events::LinkActivation) {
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
            activation.gesture,
        );
    }

    fn mouse_move(&mut self, position: Point, modifiers: Modifiers) {
        let hit = self.page.borrow().hit_test(position, self.scroll);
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
            self.apply_script_requests();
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
            self.apply_script_requests();
        }
    }

    fn mouse_down(
        &mut self,
        position: Point,
        button: MouseButton,
        modifiers: Modifiers,
        click_count: u32,
    ) {
        self.flush_for_hit_test();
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
            self.apply_script_requests();
            if self.page.borrow().id != page_id {
                return;
            }
        }
        match button {
            // The browser's window turns Back and Forward into commands.
            MouseButton::Back | MouseButton::Forward | MouseButton::Right => return,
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
        self.flush_for_hit_test();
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
            if self.apply_script_requests() || self.page.borrow().id != page_id {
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
        self.follow_link_with(link, url, button, modifiers, true, true);
    }

    /// HTML §4.6.4 "follow the hyperlink"; `user_activated`: the user
    /// clicked (HTML "user navigation involvement" is "activation"), not a
    /// script; `gesture`: that, or a script's activation while the document
    /// has transient activation.
    fn follow_link_with(
        &mut self,
        link: ferrite_dom::NodeId,
        url: Url,
        button: MouseButton,
        modifiers: Modifiers,
        user_activated: bool,
        gesture: bool,
    ) {
        // A page's own link activation (`a.click()` from a timer) is not
        // the user's: it cannot cancel what the user started.
        if !gesture && self.browser_navigation_in_flight() {
            return;
        }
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
            browser_initiated: false,
        });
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
            self.apply_script_requests();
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
            self.apply_script_requests();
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
        self.sink.committing(self.tab, &init.url);
        self.page = PageRef::new(Page::new(init, self.env.clone()));
        self.publish_storage_origin();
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
        engine.sink.committing(engine.tab, &about_blank());
        engine.clock = self.clock.clone();
        engine.session = self.session.clone();
        engine.publish_storage_origin();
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
