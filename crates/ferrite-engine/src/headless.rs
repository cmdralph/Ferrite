//! [`HeadlessPage`]: the synchronous page used by reftests and `ferrite
//! --screenshot`. It drives the same [`Engine`] as a tab, on the calling
//! thread, and blocks until every subresource has loaded or failed.

use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ferrite_css::StyleMap;
use ferrite_dom::Document;
use ferrite_gfx::{CompatLog, Size, TextMeasurer};
use ferrite_layout::LayoutTree;
use ferrite_net::NetService;
use ferrite_paint::DisplayList;
use url::Url;

use crate::engine::{Engine, EngineSetup, about_blank};
use crate::fixup::{InputKind, fixup_input};
use crate::loader::Msg;
use crate::messages::{EngineCommand, EngineEvent, TabId};
use crate::page::PageTimings;
use crate::tab::guarded;
use crate::{EventSink, dump};

/// Default limit for [`HeadlessPage::load_html`] / [`HeadlessPage::load_url`].
pub const DEFAULT_LOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// Events kept by a headless page (the newest ones).
const MAX_EVENTS: usize = 4096;

#[derive(Default)]
struct CollectingSink {
    events: Mutex<Vec<EngineEvent>>,
}

impl EventSink for CollectingSink {
    fn send(&self, _tab: TabId, event: EngineEvent) {
        let mut events = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        if events.len() >= MAX_EVENTS {
            events.remove(0);
        }
        events.push(event);
    }
}

impl CollectingSink {
    fn take(&self) -> Vec<EngineEvent> {
        std::mem::take(&mut *self.events.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Synchronous, single-threaded page for headless rendering, reftests and
/// the CLI `--screenshot` mode: load → (subresources) → style → layout →
/// paint. Deterministic: the same input renders the same display list.
pub struct HeadlessPage {
    engine: Engine,
    rx: Mutex<Receiver<Msg>>,
    sink: Arc<CollectingSink>,
    compat: CompatLog,
    timeout: Duration,
    dpr: f32,
    viewport: Size,
    last_list: Option<Arc<DisplayList>>,
}

impl HeadlessPage {
    /// `net` is used for subresources (file: URLs for reftests); `None` =
    /// offline (only `data:` URLs load).
    pub fn new(text: Arc<dyn TextMeasurer>, net: Option<Arc<NetService>>, viewport: Size) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let compat = CompatLog::new();
        let sink = Arc::new(CollectingSink::default());
        let setup = EngineSetup {
            net,
            text,
            search_url: String::new(),
            viewport,
            device_pixel_ratio: 1.0,
            compat: compat.clone(),
            headless: true,
        };
        let engine = Engine::new(TabId(0), setup, sink.clone(), tx);
        Self {
            engine,
            rx: Mutex::new(rx),
            sink,
            compat,
            timeout: DEFAULT_LOAD_TIMEOUT,
            dpr: 1.0,
            viewport,
            last_list: None,
        }
    }

    /// Load an HTML string as if fetched from `base_url`; blocks until all
    /// stylesheets and images it references have loaded (or failed).
    pub fn load_html(&mut self, html: &str, base_url: &str) {
        let url = Url::parse(base_url).unwrap_or_else(|_| about_blank());
        self.sink.take();
        let html = html.to_string();
        guarded(&mut self.engine, |e| e.load_html_document(&html, url));
        self.wait_until_loaded();
    }

    /// Fetch and load a URL (blocking). Accepts absolute URLs and, as a
    /// convenience for the CLI, host names and file paths (address-bar
    /// fixup without search). Returns an error for network failures and
    /// for content that cannot be displayed; HTTP error pages load.
    pub fn load_url(&mut self, url: &str) -> Result<(), String> {
        let parsed = match Url::parse(url) {
            Ok(u) => u,
            Err(_) => match fixup_input(url, "about:blank?%s") {
                Some(f) if f.kind != InputKind::Search => f.url,
                _ => return Err(format!("not a URL: {url}")),
            },
        };
        self.sink.take();
        guarded(&mut self.engine, |e| e.navigate_url(parsed));
        self.wait_until_loaded();
        for event in self.sink.take() {
            match event {
                EngineEvent::LoadFailed { error, .. } => return Err(error),
                EngineEvent::Crashed { reason } => return Err(format!("crashed: {reason}")),
                _ => {}
            }
        }
        Ok(())
    }

    pub fn set_viewport(&mut self, viewport: Size) {
        self.viewport = viewport;
        self.resize();
    }

    /// Device pixel ratio for media queries and `srcset` selection
    /// (default 1).
    pub fn set_device_pixel_ratio(&mut self, dpr: f32) {
        self.dpr = dpr;
        self.resize();
    }

    fn resize(&mut self) {
        let cmd = EngineCommand::Resize {
            viewport: self.viewport,
            device_pixel_ratio: self.dpr,
        };
        guarded(&mut self.engine, |e| e.handle(Msg::Command(cmd)));
        // A new viewport can select other image sources.
        self.wait_until_loaded();
    }

    /// Maximum time `load_*` waits for subresources (default 30 s).
    pub fn set_load_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    /// Run style → layout → paint and return the display list (the whole
    /// canvas).
    pub fn render(&mut self) -> Arc<DisplayList> {
        let mut list = None;
        guarded(&mut self.engine, |e| list = Some(e.render_now()));
        let list = match list {
            Some(l) => l,
            // The engine crashed and recovered: render the crash page.
            None => {
                let mut again = None;
                guarded(&mut self.engine, |e| again = Some(e.render_now()));
                again.unwrap_or_else(|| {
                    Arc::new(DisplayList::new(self.viewport, ferrite_gfx::Color::WHITE))
                })
            }
        };
        self.last_list = Some(list.clone());
        list
    }

    pub fn title(&self) -> Option<String> {
        self.engine.page.title.clone()
    }

    /// The compatibility log of this page (`ferrite://compat` entries).
    pub fn compat(&self) -> &CompatLog {
        &self.compat
    }

    /// The document URL.
    pub fn url(&self) -> String {
        self.engine.page.url.to_string()
    }

    /// The document.
    pub fn document(&self) -> &Document {
        &self.engine.page.doc
    }

    /// Computed styles (after [`HeadlessPage::render`]).
    pub fn styles(&self) -> &StyleMap {
        self.engine.page.styles()
    }

    /// The layout tree (after [`HeadlessPage::render`]).
    pub fn layout(&self) -> &LayoutTree {
        self.engine.page.layout_tree()
    }

    /// Canvas size from the last layout.
    pub fn content_size(&self) -> Size {
        self.engine.page.content_size()
    }

    /// Per-stage timings of the last load and render.
    pub fn timings(&self) -> PageTimings {
        self.engine.page.timings
    }

    /// The DOM in html5lib test format.
    pub fn dump_dom(&self) -> String {
        dump::dump_dom(&self.engine.page.doc)
    }

    /// Every element's main computed values (run [`HeadlessPage::render`]
    /// first).
    pub fn dump_styles(&self) -> String {
        dump::dump_styles(&self.engine.page.doc, self.engine.page.styles())
    }

    /// The fragment tree (run [`HeadlessPage::render`] first).
    pub fn dump_layout(&self) -> String {
        dump::dump_layout(&self.engine.page.doc, self.engine.page.layout_tree())
    }

    /// The last rendered display list.
    pub fn dump_display_list(&self) -> String {
        match &self.last_list {
            Some(list) => dump::dump_display_list(list),
            None => "(not rendered)\n".into(),
        }
    }

    /// Process messages until the navigation, every subresource and every
    /// decode has finished (or the timeout expires; then what is still
    /// loading is cancelled and reported).
    fn wait_until_loaded(&mut self) {
        let deadline = Instant::now() + self.timeout;
        let rx = self.rx.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            loop {
                match rx.try_recv() {
                    Ok(msg) => {
                        guarded(&mut self.engine, |e| e.handle(msg));
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            guarded(&mut self.engine, Engine::after_messages);
            if !self.engine.is_navigating() && !self.engine.page.has_outstanding_work() {
                // Restyle to discover CSS images; done when none appear.
                guarded(&mut self.engine, Engine::discover_css_images);
                if !self.engine.page.has_outstanding_work() {
                    guarded(&mut self.engine, Engine::after_messages);
                    return;
                }
                continue;
            }
            let now = Instant::now();
            if now >= deadline {
                let url = self.engine.page.url_arc();
                self.compat.record(
                    ferrite_gfx::CompatArea::Net,
                    "headless load timeout (unfinished loads cancelled)",
                    &url,
                    Some(url.clone()),
                );
                let cmd = EngineCommand::Stop;
                guarded(&mut self.engine, |e| e.handle(Msg::Command(cmd)));
                return;
            }
            match rx.recv_timeout(deadline - now) {
                Ok(msg) => {
                    guarded(&mut self.engine, |e| e.handle(msg));
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

impl Engine {
    /// Parse and commit an HTML string as the document at `url` (headless).
    pub(crate) fn load_html_document(&mut self, html: &str, url: Url) {
        let log = self.compat().clone();
        log.scope(Some(Arc::from(url.as_str())), || {
            let start = Instant::now();
            let doc = ferrite_html::parse_document(html, &crate::documents::parse_options());
            let parse = start.elapsed();
            self.commit_parsed_html(doc, url);
            self.page.timings.parse = parse;
        });
    }
}
