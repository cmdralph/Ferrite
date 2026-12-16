//! [`HeadlessPage`]: the synchronous page used by reftests and `ferrite
//! --screenshot`. It drives the same [`Engine`] as a tab, on the calling
//! thread, and blocks until every subresource has loaded or failed.

use std::cell::Ref;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ferrite_css::StyleMap;
use ferrite_dom::{Document, NodeId};
use ferrite_gfx::{CompatLog, ImageData, ImageKey, Size, TextMeasurer};
use ferrite_layout::{ImageResources, LayoutTree};
use ferrite_net::NetService;
use ferrite_paint::DisplayList;
use url::Url;

use crate::engine::{Engine, EngineSetup, about_blank};
use crate::fixup::{InputKind, fixup_input};
use crate::loader::Msg;
use crate::messages::{EngineCommand, EngineEvent, TabId};
use crate::page::{FailedLoad, PageTimings};
use crate::script::{ConsoleEntry, DocumentReadyState};
use crate::tab::guarded;
use crate::{EventSink, dump};

/// Default limit for [`HeadlessPage::load_html`] / [`HeadlessPage::load_url`].
pub const DEFAULT_LOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// Events kept by a headless page (the newest ones).
const MAX_EVENTS: usize = 4096;

#[derive(Default)]
struct CollectingSink {
    events: Mutex<Vec<EngineEvent>>,
    /// The first [`EngineEvent::Crashed`] since the load began.
    crash: Mutex<Option<String>>,
}

impl EventSink for CollectingSink {
    fn send(&self, _tab: TabId, event: EngineEvent) {
        if let EngineEvent::Crashed { reason } = &event {
            let mut crash = self.crash.lock().unwrap_or_else(PoisonError::into_inner);
            crash.get_or_insert_with(|| reason.clone());
        }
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

    fn crash(&self) -> Option<String> {
        self.crash
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Forget what earlier documents reported.
    fn clear(&self) {
        self.take();
        *self.crash.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// Synchronous, single-threaded page for headless rendering, reftests and
/// the CLI `--screenshot` mode: load → (subresources) → style → layout →
/// paint. Deterministic: the same input renders the same display list.
///
/// It runs on the calling thread, which should have a stack of at least
/// [`crate::TAB_STACK_SIZE`] (as tab threads do): scripts may use half of
/// it, and layout recursion follows the box tree, up to 1000 levels.
pub struct HeadlessPage {
    engine: Engine,
    rx: Mutex<Receiver<Msg>>,
    sink: Arc<CollectingSink>,
    compat: CompatLog,
    timeout: Duration,
    timed_out: bool,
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
            script: None,
            storage: crate::WebStorage::in_memory(),
        };
        let engine = Engine::new(TabId(0), setup, sink.clone(), tx);
        Self {
            engine,
            rx: Mutex::new(rx),
            sink,
            compat,
            timeout: DEFAULT_LOAD_TIMEOUT,
            timed_out: false,
            dpr: 1.0,
            viewport,
            last_list: None,
        }
    }

    /// Enable scripting with `engine` for the documents loaded from now on
    /// (`None`: disabled, the default; `<noscript>` content renders).
    pub fn set_script_engine(&mut self, engine: Option<Arc<dyn ferrite_script::ScriptEngine>>) {
        self.engine.set_script(engine);
    }

    /// Use `storage` for `localStorage` (the default is a private in-memory
    /// store, so pages do not share it).
    pub fn set_web_storage(&mut self, storage: Arc<crate::WebStorage>) {
        self.engine.set_web_storage(storage);
    }

    /// Load an HTML string as if fetched from `base_url`; blocks until all
    /// stylesheets and images it references have loaded (or failed), and
    /// the scripts that delay the load have run.
    pub fn load_html(&mut self, html: &str, base_url: &str) {
        let url = Url::parse(base_url).unwrap_or_else(|_| about_blank());
        self.begin_load();
        let html = html.to_string();
        guarded(&mut self.engine, |e| e.load_html_document(&html, url));
        self.wait_until_loaded();
    }

    /// Load `bytes` as if fetched from `base_url` with the `Content-Type`
    /// `content_type` (e.g. `application/xhtml+xml`): the document is built
    /// as for a navigation response (HTML §7.5 "load a document" picks the
    /// parser by type). Blocks like [`HeadlessPage::load_html`].
    pub fn load_bytes(&mut self, bytes: &[u8], content_type: &str, base_url: &str) {
        let url = Url::parse(base_url).unwrap_or_else(|_| about_blank());
        self.begin_load();
        let body = bytes.to_vec();
        let content_type = content_type.to_string();
        guarded(&mut self.engine, |e| {
            e.commit_response(body, &content_type, url)
        });
        self.wait_until_loaded();
    }

    /// Fetch and load a URL (blocking). Accepts absolute URLs and, as a
    /// convenience for the CLI, host names and file paths (address-bar
    /// fixup without search). Returns an error (the `LoadFailed` message)
    /// for network failures, HTTP errors without a body and content that
    /// cannot be displayed; the generated error document is loaded all the
    /// same and renders. HTTP errors with a body load as pages.
    pub fn load_url(&mut self, url: &str) -> Result<(), String> {
        let parsed = match Url::parse(url) {
            Ok(u) => u,
            Err(_) => match fixup_input(url, "about:blank?%s") {
                Some(f) if f.kind != InputKind::Search => f.url,
                _ => return Err(format!("not a URL: {url}")),
            },
        };
        self.begin_load();
        guarded(&mut self.engine, |e| e.navigate_url(parsed));
        self.wait_until_loaded();
        self.log_load();
        for event in self.sink.take() {
            match event {
                EngineEvent::LoadFailed { error, .. } => return Err(error),
                EngineEvent::Crashed { reason } => return Err(format!("crashed: {reason}")),
                _ => {}
            }
        }
        Ok(())
    }

    fn begin_load(&mut self) {
        self.sink.clear();
        self.timed_out = false;
    }

    /// The first engine panic since the last `load_*` call began (the page
    /// then shows the crash page), whichever method ran into it.
    pub fn crash_reason(&self) -> Option<String> {
        self.sink.crash()
    }

    /// Whether the load, or a later wait for what scripts started, hit the
    /// load timeout since the last `load_*` call began. What was unfinished
    /// then has been cancelled.
    pub fn timed_out(&self) -> bool {
        self.timed_out
    }

    /// Log the load's timings and failed subresources (`ferrite
    /// --screenshot` shows them at the default `info` level).
    fn log_load(&self) {
        let t = self.engine.page.borrow().timings;
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        tracing::info!(
            url = %crate::internal_pages::ellipsize(self.engine.page.borrow().url.as_str(), 300),
            network_ms = ms(t.network),
            parse_ms = ms(t.parse),
            discover_ms = ms(t.discover),
            css_parse_ms = ms(t.stylesheet_parse),
            subresources_ms = ms(t.subresources),
            restyle_ms = ms(t.restyle_total),
            requested = t.subresources_requested,
            failed = t.subresources_failed,
            "page loaded"
        );
        for f in self.engine.page.borrow().failed_loads().iter().take(40) {
            tracing::info!(url = %crate::internal_pages::ellipsize(&f.url, 300), reason = %f.reason, "subresource failed");
        }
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

    /// "Update the rendering" (HTML §8.1.7.3) and return the display list
    /// (the whole canvas): run the document's animation frame callbacks
    /// (`requestAnimationFrame`, one frame's worth, timestamped with the
    /// page clock) and wait for what they started to load, then style →
    /// layout → paint.
    pub fn render(&mut self) -> Arc<DisplayList> {
        let frame_callbacks = self.engine.pending_script_work().animation_frame_callbacks;
        if frame_callbacks > 0 || self.engine.rendering_steps_pending() {
            guarded(&mut self.engine, Engine::run_animation_frame_callbacks);
            self.wait_until_loaded();
        }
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
        let t = self.engine.page.borrow().timings;
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        tracing::info!(
            restyle_ms = ms(t.restyle_total),
            layout_ms = ms(t.layout_total),
            paint_ms = ms(t.paint_total),
            elements = t.elements_styled,
            boxes = t.boxes_laid_out,
            items = t.display_items,
            "engine stages"
        );
        list
    }

    /// The display list of the document as it is now, with every style and
    /// box computed anew instead of updated. It must equal what
    /// [`Self::render`] last returned: a difference is a change that the
    /// incremental style or layout update missed. Runs no scripts.
    pub fn render_from_scratch(&mut self) -> Arc<DisplayList> {
        self.engine.page.borrow_mut().discard_rendering();
        let mut list = None;
        guarded(&mut self.engine, |e| list = Some(e.render_now()));
        list.unwrap_or_else(|| Arc::new(DisplayList::new(self.viewport, ferrite_gfx::Color::WHITE)))
    }

    pub fn title(&self) -> Option<String> {
        self.engine.page.borrow().title.clone()
    }

    /// The root scroll position in CSS px (page coordinates of the
    /// viewport's top-left corner): where loading a URL with a fragment
    /// scrolled the viewport (HTML §7.4.6.4 "scroll to the fragment"),
    /// after the last [`HeadlessPage::render`]. The display list covers
    /// the whole canvas; rendering what a window shows means compositing
    /// the viewport at this origin (fixed content and fixed backgrounds
    /// stay put against it).
    pub fn scroll_position(&self) -> ferrite_gfx::Point {
        self.engine.scroll_position()
    }

    /// The compatibility log of this page (`ferrite://compat` entries).
    pub fn compat(&self) -> &CompatLog {
        &self.compat
    }

    /// The document URL.
    pub fn url(&self) -> String {
        self.engine.page.borrow().url.to_string()
    }

    /// The document. A borrow of the page: release it before calling a
    /// `&mut self` method.
    pub fn document(&self) -> Ref<'_, Document> {
        Ref::map(self.engine.page.borrow(), |p| &p.doc)
    }

    /// Change the document from Rust, as a script would: the changes reach
    /// style, layout and resource loading through the mutation journal
    /// (new style sheets and images load, removed ones unload). Blocks
    /// until what the change started has loaded.
    pub fn mutate(&mut self, f: impl FnOnce(&mut Document)) {
        {
            let mut page = self.engine.page.borrow_mut();
            f(&mut page.doc);
            page.apply_mutations();
        }
        self.wait_until_loaded();
    }

    /// Run `source` as a classic script of the document (as a task would),
    /// then wait for what it started. False when scripting is disabled.
    pub fn evaluate_script(&mut self, source: &str) -> bool {
        let source = source.to_string();
        let mut ran = false;
        guarded(&mut self.engine, |e| ran = e.evaluate_script(&source));
        self.wait_until_loaded();
        ran
    }

    /// Run `source` like [`Self::evaluate_script`] and return its
    /// completion value as a string (ECMA-262 ToString); `None` when
    /// scripting is disabled or the script threw (the exception is in
    /// [`Self::console`]).
    pub fn evaluate_to_string(&mut self, source: &str) -> Option<String> {
        let source = source.to_string();
        let mut text = None;
        guarded(&mut self.engine, |e| {
            text = e.evaluate_script_to_string(&source)
        });
        self.wait_until_loaded();
        text
    }

    /// Freeze the page clock (`performance.now()`, timers, idle callback
    /// deadlines, animation frame timestamps): from now on, for this
    /// document and later ones, time passes only through
    /// [`Self::advance_time`], so timer-driven pages behave the same on
    /// every run. Work already due (a `setTimeout(f, 0)`, queued tasks)
    /// still runs whenever the page waits for loads.
    pub fn enable_virtual_time(&mut self) {
        guarded(&mut self.engine, Engine::use_virtual_clock);
    }

    /// Advance the virtual clock by `by` (turning virtual time on first if
    /// needed), running timers at their due times in order — so
    /// `setInterval(f, 100)` runs `f` ten times per second advanced —
    /// along with queued tasks and idle callbacks, then wait for what they
    /// started to load.
    pub fn advance_time(&mut self, by: Duration) {
        guarded(&mut self.engine, |e| e.advance_virtual_time(by));
        self.wait_until_loaded();
    }

    /// Live timers (`setTimeout`/`setInterval` not yet run or cleared) of
    /// the document.
    pub fn pending_timers(&self) -> usize {
        self.engine.pending_script_work().timers
    }

    /// Registered animation frame callbacks of the document (they run at
    /// the next [`Self::render`]).
    pub fn pending_animation_frame_callbacks(&self) -> usize {
        self.engine.pending_script_work().animation_frame_callbacks
    }

    /// Tasks the document's event loop has queued and not run yet (they
    /// run whenever the page waits, e.g. after [`Self::evaluate_script`]).
    pub fn pending_tasks(&self) -> usize {
        self.engine.pending_script_work().tasks
    }

    /// Console messages and uncaught exceptions of the document (the last
    /// [`crate::MAX_CONSOLE_ENTRIES`]).
    pub fn console(&self) -> Vec<ConsoleEntry> {
        self.engine.page.borrow().console.entries()
    }

    /// `document.readyState`.
    pub fn ready_state(&self) -> DocumentReadyState {
        self.engine.page.borrow().ready_state()
    }

    /// `document.currentScript` (`None` outside script execution).
    pub fn current_script(&self) -> Option<NodeId> {
        self.engine.page.borrow().current_script()
    }

    /// Computed styles (after [`HeadlessPage::render`]).
    pub fn styles(&self) -> Ref<'_, StyleMap> {
        Ref::map(self.engine.page.borrow(), |p| p.styles())
    }

    /// The layout tree (after [`HeadlessPage::render`]).
    pub fn layout(&self) -> Ref<'_, LayoutTree> {
        Ref::map(self.engine.page.borrow(), |p| p.layout_tree())
    }

    /// Decoded images known to layout (`<img>` by element, CSS images by
    /// URL), with density-corrected sizes.
    pub fn image_resources(&self) -> Ref<'_, ImageResources> {
        Ref::map(self.engine.page.borrow(), |p| p.resources())
    }

    /// A decoded image by key.
    pub fn image(&self, key: ImageKey) -> Option<Arc<ImageData>> {
        self.engine
            .page
            .borrow()
            .decoded_images()
            .get(&key)
            .cloned()
    }

    /// The style sheets applied to the document, in order (linked sheets
    /// by URL, `<style>` elements as `inline`).
    pub fn stylesheets(&self) -> Vec<String> {
        self.engine.page.borrow().applied_stylesheets()
    }

    /// `@import`ed sheets that loaded (sorted URLs).
    pub fn imported_stylesheets(&self) -> Vec<String> {
        self.engine.page.borrow().loaded_imports()
    }

    /// Canvas size from the last layout.
    pub fn content_size(&self) -> Size {
        self.engine.page.borrow().content_size()
    }

    /// Per-stage timings of the last load and render.
    pub fn timings(&self) -> PageTimings {
        self.engine.page.borrow().timings
    }

    /// Subresources of the current document that failed to load or
    /// decode, with the reason (bounded).
    pub fn failed_subresources(&self) -> Vec<FailedLoad> {
        self.engine.page.borrow().failed_loads().to_vec()
    }

    /// The DOM in html5lib test format.
    pub fn dump_dom(&self) -> String {
        dump::dump_dom(&self.engine.page.borrow().doc)
    }

    /// Every element's main computed values (run [`HeadlessPage::render`]
    /// first).
    pub fn dump_styles(&self) -> String {
        let page = self.engine.page.borrow();
        dump::dump_styles(&page.doc, page.styles())
    }

    /// The fragment tree (run [`HeadlessPage::render`] first).
    pub fn dump_layout(&self) -> String {
        let page = self.engine.page.borrow();
        dump::dump_layout(&page.doc, page.layout_tree())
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
            // Tasks the page queued and timers already due on the page
            // clock run as the event loop would while loading.
            guarded(&mut self.engine, Engine::drain_event_loop);
            // Queued `<img>` event tasks hold back the window's `load`
            // event (HTML §4.8.4.3): the next drain runs them, and the
            // load event is not due before they have. After it they are
            // ordinary tasks: a page whose `onload` keeps switching the
            // source would never be done.
            let load_held_back = {
                let page = self.engine.page.borrow();
                page.img_event_pending() && page.ready_state() != DocumentReadyState::Complete
            };
            if self.engine.has_script_work() || load_held_back {
                if Instant::now() >= deadline {
                    self.timed_out = true;
                    let cmd = EngineCommand::Stop;
                    guarded(&mut self.engine, |e| e.handle(Msg::Command(cmd)));
                    return;
                }
                continue;
            }
            if !self.engine.is_navigating() && !self.engine.page.borrow().has_outstanding_work() {
                // Restyle to discover CSS images; done when none appear.
                guarded(&mut self.engine, Engine::discover_css_images);
                if !self.engine.page.borrow().has_outstanding_work() {
                    guarded(&mut self.engine, Engine::after_messages);
                    return;
                }
                continue;
            }
            let now = Instant::now();
            if now >= deadline {
                self.timed_out = true;
                let url = self.engine.page.borrow().url_arc();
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

#[cfg(test)]
mod tests {
    //! Engine behaviour that needs hit testing in the full pipeline,
    //! exercised directly on the engine (the layout placeholder hit-tests
    //! nothing yet): links, `:hover`/`:active`, cursors, `:target`.

    use super::*;
    use crate::messages::{CursorKind, Modifiers, MouseButton};
    use ferrite_dom::{ElementState, NodeFlags, NodeId};
    use ferrite_gfx::Rect;
    use ferrite_gfx::test_font::AhemFont;

    fn page(html: &str) -> HeadlessPage {
        let mut p = HeadlessPage::new(Arc::new(AhemFont), None, Size::new(800.0, 600.0));
        p.load_html(html, "https://example.test/dir/page");
        p.sink.take();
        p
    }

    fn id(p: &HeadlessPage, id: &str) -> NodeId {
        let page = p.engine.page.borrow();
        page.doc.get_element_by_id(page.doc.root(), id).unwrap()
    }

    fn has_state(p: &HeadlessPage, node: NodeId, bit: ElementState) -> bool {
        p.engine
            .page
            .borrow()
            .doc
            .element(node)
            .unwrap()
            .state
            .contains(bit)
    }

    fn click(p: &mut HeadlessPage, link_id: &str) {
        let node = id(p, link_id);
        let (link, url) = p.engine.page.borrow().link_for(node).unwrap();
        // As `Engine::handle` would: inside the document's compat scope.
        let log = p.compat.clone();
        let url_arc = p.engine.page.borrow().url_arc();
        log.scope(Some(url_arc), || {
            p.engine
                .follow_link(link, url, MouseButton::Left, Modifiers::default())
        });
        p.wait_until_loaded();
    }

    const LINKS: &str = "<base target=_self>\
        <p id=target>t</p><a id=named name=n>n</a>\
        <a id=frag href='#target'><span id=inner>x</span></a>\
        <a id=totop href='#top'>top</a>\
        <a id=name href='#n'>n</a>\
        <a id=internal href='ferrite://compat'>c</a>\
        <a id=file href='file:///etc/passwd'>f</a>\
        <a id=data href='data:text/html,hi'>d</a>\
        <a id=js href='javascript:alert(1)'>j</a>\
        <a id=blank href='other' target=_blank>b</a>\
        <svg><a id=svg href='#target'><text>s</text></a></svg>";

    #[test]
    fn link_resolution() {
        let p = page(LINKS);
        let inner = id(&p, "inner");
        let (link, url) = p.engine.page.borrow().link_for(inner).unwrap();
        assert_eq!(link, id(&p, "frag"));
        assert_eq!(url.as_str(), "https://example.test/dir/page#target");
        let (_, svg) = p.engine.page.borrow().link_for(id(&p, "svg")).unwrap();
        assert_eq!(svg.as_str(), "https://example.test/dir/page#target");
        assert!(p.engine.page.borrow().link_for(id(&p, "target")).is_none());
    }

    #[test]
    fn fragment_links_set_target_and_history() {
        let mut p = page(LINKS);
        click(&mut p, "frag");
        assert_eq!(p.url(), "https://example.test/dir/page#target");
        let target = id(&p, "target");
        assert!(has_state(&p, target, ElementState::TARGET));
        let events = p.sink.take();
        assert!(events.iter().any(|e| matches!(
            e,
            EngineEvent::HistoryChanged {
                can_go_back: true,
                ..
            }
        )));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, EngineEvent::NavigationStarted { .. }))
        );
        // `#n` finds <a name=n>; :target moves.
        click(&mut p, "name");
        assert!(!has_state(&p, target, ElementState::TARGET));
        let named = id(&p, "named");
        assert!(has_state(&p, named, ElementState::TARGET));
        // `#top` scrolls to the top and clears :target.
        click(&mut p, "totop");
        assert!(!has_state(&p, named, ElementState::TARGET));
        assert!(
            p.sink
                .take()
                .iter()
                .any(|e| matches!(e, EngineEvent::ScrolledTo(_)))
        );
    }

    #[test]
    fn web_content_cannot_open_privileged_urls() {
        for link in ["internal", "file", "data"] {
            let mut p = page(LINKS);
            click(&mut p, link);
            let events = p.sink.take();
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e, EngineEvent::NavigationStarted { .. })),
                "{link}: {events:?}"
            );
            assert_eq!(p.url(), "https://example.test/dir/page");
        }
    }

    #[test]
    fn javascript_links_and_blank_targets_are_reported() {
        let mut p = page(LINKS);
        click(&mut p, "js");
        assert_eq!(p.url(), "https://example.test/dir/page");
        click(&mut p, "blank");
        let features: Vec<String> = p
            .compat()
            .entries()
            .iter()
            .map(|e| e.feature.to_string())
            .collect();
        assert!(
            features.iter().any(|f| f.contains("javascript: URL")),
            "{features:?}"
        );
        assert!(
            features.iter().any(|f| f.contains("link target")),
            "{features:?}"
        );
        // The _blank link navigated this tab (offline: an error page).
        assert_eq!(p.url(), "https://example.test/dir/other");
    }

    #[test]
    fn hover_and_active_chains() {
        let mut p = page(LINKS);
        let inner = id(&p, "inner");
        let chain = p.engine.page.borrow().element_chain(Some(inner));
        assert_eq!(chain.len(), 4, "span, a, body, html");
        p.engine
            .page
            .borrow_mut()
            .move_state(&[], &chain, ElementState::HOVER);
        for &n in &chain {
            assert!(has_state(&p, n, ElementState::HOVER));
        }
        let target = id(&p, "target");
        let other = p.engine.page.borrow().element_chain(Some(target));
        p.engine
            .page
            .borrow_mut()
            .move_state(&chain, &other, ElementState::HOVER);
        assert!(!has_state(&p, inner, ElementState::HOVER));
        assert!(has_state(&p, target, ElementState::HOVER));
        let body = p.engine.page.borrow().doc.body().unwrap();
        assert!(has_state(&p, body, ElementState::HOVER));
        // State changes invalidate style and repaint.
        assert!(p.engine.page.borrow().needs_update());
        let _ = p.render();
        assert!(!p.engine.page.borrow().needs_update());
    }

    /// Rows of 20px Ahem text, one per line, at y = 0, 20, 40, ...
    const CURSORS: &str = "<!DOCTYPE html><style>\
        body { margin: 0; font: 20px/20px Ahem; }\
        p { margin: 0; height: 20px; }\
        .wait { cursor: wait }\
        a.auto { cursor: auto }\
        </style>\
        <p><a id=link href=other><span id=inner>xx</span></a> plain</p>\
        <p></p>\
        <p class=wait>ww</p>\
        <p><a class=auto href=other>aa</a></p>";

    fn move_to(p: &mut HeadlessPage, x: f32, y: f32) -> Vec<EngineEvent> {
        p.sink.take();
        let event = crate::messages::InputEvent::MouseMove {
            position: ferrite_gfx::Point::new(x, y),
            modifiers: Modifiers::default(),
        };
        p.engine.handle(Msg::Command(EngineCommand::Input(event)));
        p.sink.take()
    }

    fn cursor_of(events: &[EngineEvent]) -> Option<CursorKind> {
        events.iter().rev().find_map(|e| match e {
            EngineEvent::CursorChanged(c) => Some(*c),
            _ => None,
        })
    }

    /// Cursors come from real hit testing: the UA sheet's `:any-link {
    /// cursor: pointer }` (inherited by the link's text), `auto` over text
    /// (CSS UI 4 §6.1.1: a text cursor), an author `cursor`, and `auto`
    /// over nothing. (This test used to call `cursor_for` with a link's
    /// descendant while claiming it was not over a link, which the UA
    /// sheet's `cursor: pointer` on links now contradicts.)
    #[test]
    fn cursors() {
        let mut p = page(CURSORS);
        let _ = p.render();
        let over_link = move_to(&mut p, 10.0, 10.0);
        assert_eq!(cursor_of(&over_link), Some(CursorKind::Pointer));
        assert!(over_link.iter().any(|e| matches!(
            e,
            EngineEvent::HoveredLink(Some(u)) if u == "https://example.test/dir/other"
        )));
        let inner = id(&p, "inner");
        assert!(has_state(&p, inner, ElementState::HOVER));
        // " plain" starts after "xx " (3 × 20px).
        let over_text = move_to(&mut p, 90.0, 10.0);
        assert_eq!(cursor_of(&over_text), Some(CursorKind::Text));
        assert!(
            over_text
                .iter()
                .any(|e| matches!(e, EngineEvent::HoveredLink(None)))
        );
        assert!(!has_state(&p, inner, ElementState::HOVER));
        let over_nothing = move_to(&mut p, 10.0, 30.0);
        assert_eq!(cursor_of(&over_nothing), Some(CursorKind::Default));
        let author = move_to(&mut p, 10.0, 50.0);
        assert_eq!(cursor_of(&author), Some(CursorKind::Wait));
        // `cursor: auto` on a link: still a pointer over the link.
        let auto_link = move_to(&mut p, 10.0, 70.0);
        assert_eq!(cursor_of(&auto_link), Some(CursorKind::Pointer));
        let page = p.engine.page.borrow();
        assert_eq!(page.cursor_for(None, false, false), CursorKind::Default);
    }

    /// HTML §4.8.7: an `<object>` shows its fallback content until its
    /// image has loaded, then becomes a replaced element; the box tree is
    /// rebuilt incrementally (the object and its subtree are dirty).
    #[test]
    fn objects_turn_into_images_when_loaded() {
        let html = format!(
            "<style>body {{ margin: 0; font: 10px/10px Ahem }}</style>\
             <object id=o data='{}'><span id=f>fallback</span></object>\
             <object id=bad data='data:text/plain,x'><span id=g>g</span></object>",
            png_url(7, 5)
        );
        let mut p = HeadlessPage::new(Arc::new(AhemFont), None, Size::new(800.0, 600.0));
        let url = Url::parse("https://example.test/").unwrap();
        p.engine.load_html_document(&html, url);
        let _ = p.render();
        let (o, f, bad, g) = (id(&p, "o"), id(&p, "f"), id(&p, "bad"), id(&p, "g"));
        assert_eq!(
            p.engine.page.borrow().object_state(o),
            Some(crate::page::ObjectState::Loading)
        );
        assert!(!p.layout().border_boxes(f).is_empty(), "fallback first");
        p.wait_until_loaded();
        assert_eq!(
            p.engine.page.borrow().object_state(o),
            Some(crate::page::ObjectState::Image)
        );
        assert_eq!(
            p.engine.page.borrow().object_state(bad),
            Some(crate::page::ObjectState::Fallback)
        );
        let _ = p.render();
        assert_eq!(
            p.layout().border_boxes(o).first().map(|r| r.size),
            Some(Size::new(7.0, 5.0))
        );
        assert!(p.layout().border_boxes(f).is_empty(), "fallback gone");
        assert!(!p.layout().border_boxes(g).is_empty());
    }

    /// A data: URL for a solid PNG.
    fn png_url(w: u32, h: u32) -> String {
        let bytes = crate::images::tests::png(w, h, [1, 2, 3, 255]);
        let mut s = String::from("data:image/png;base64,");
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        for c in bytes.chunks(3) {
            let n = (u32::from(c[0]) << 16)
                | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
                | u32::from(*c.get(2).unwrap_or(&0));
            for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
                if i <= c.len() {
                    s.push(A[(n >> shift) as usize & 63] as char);
                } else {
                    s.push('=');
                }
            }
        }
        s
    }

    #[test]
    fn css_images_from_computed_styles() {
        use ferrite_css::ComputedStyle;
        use ferrite_css::values::{BackgroundLayer, Display, ImageValue};
        let mut p = page("<div id=bg></div><div id=hidden><span id=inside></span></div>");
        let bg = id(&p, "bg");
        let hidden = id(&p, "hidden");
        let inside = id(&p, "inside");
        let shown_url = png_url(3, 2);
        let hidden_url = png_url(5, 5);
        let with_image = |url: &str| {
            let mut s = ComputedStyle::initial();
            Arc::make_mut(&mut s.background).layers = Arc::from(vec![BackgroundLayer {
                image: Some(ImageValue::Url(Arc::from(url))),
                ..BackgroundLayer::default()
            }]);
            Arc::make_mut(&mut s.box_).display = Display::BLOCK;
            s
        };
        let shown = Arc::new(with_image(&shown_url));
        let inside_style = Arc::new(with_image(&hidden_url));
        p.engine
            .page
            .borrow_mut()
            .test_set_styles_and_scan(|styles| {
                let doc_root = ComputedStyle::initial();
                let mut none = doc_root.clone();
                Arc::make_mut(&mut none.box_).display = Display::None;
                for n in [bg, hidden, inside] {
                    styles.set(n, Arc::new(doc_root.clone()));
                }
                styles.set(bg, shown);
                styles.set(hidden, Arc::new(none));
                styles.set(inside, inside_style);
            });
        p.wait_until_loaded();
        let page = p.engine.page.borrow();
        let by_url = &page.resources().by_url;
        let loaded = by_url.get(&*shown_url).copied().unwrap();
        assert_eq!((loaded.width, loaded.height), (3, 2));
        assert!(
            !by_url.contains_key(&*hidden_url),
            "display: none subtrees are not fetched"
        );
    }

    /// Images that arrive after the first layout invalidate exactly what
    /// uses them: `<img>`, `list-style-image` and `content: url()` users
    /// are marked `LAYOUT_DIRTY` (their boxes change), `background-image`
    /// users `PAINT_DIRTY`; the next update lays out and paints them.
    #[test]
    fn arriving_images_dirty_their_users() {
        let (img_url, list_url, before_url, bg_url) =
            (png_url(4, 3), png_url(5, 5), png_url(6, 2), png_url(7, 7));
        let html = format!(
            "<!DOCTYPE html><style>\
             body {{ margin: 0; font: 10px/10px Ahem }}\
             ul {{ margin: 0; padding-left: 40px; list-style-image: url('{list_url}') }}\
             #before::before {{ content: url('{before_url}') }}\
             #bg {{ width: 20px; height: 20px; background-image: url('{bg_url}') }}\
             </style>\
             <img id=img src='{img_url}'>\
             <ul><li id=li>x</li></ul>\
             <p id=before></p>\
             <div id=bg></div>"
        );
        let mut p = HeadlessPage::new(Arc::new(AhemFont), None, Size::new(800.0, 600.0));
        let url = Url::parse("https://example.test/").unwrap();
        // Commit and lay out before any image has arrived.
        p.engine.load_html_document(&html, url);
        let _ = p.render();
        let img = id(&p, "img");
        let li = id(&p, "li");
        let before = id(&p, "before");
        let bg = id(&p, "bg");
        assert!(p.image_resources().by_node.is_empty());
        assert!(p.image_resources().by_url.is_empty());
        let img_box = p.layout().border_boxes(img);
        assert!(
            img_box.first().is_none_or(|r| r.width() != 4.0),
            "{img_box:?}"
        );
        p.wait_until_loaded();
        let flags = |n: NodeId| p.engine.page.borrow().doc.node(n).flags;
        assert!(flags(img).contains(NodeFlags::LAYOUT_DIRTY));
        assert!(flags(li).contains(NodeFlags::LAYOUT_DIRTY));
        assert!(flags(before).contains(NodeFlags::LAYOUT_DIRTY));
        assert!(flags(bg).contains(NodeFlags::PAINT_DIRTY));
        assert!(!flags(bg).contains(NodeFlags::LAYOUT_DIRTY));
        assert!(p.engine.page.borrow().needs_update());
        let list = p.render();
        assert!(!p.engine.page.borrow().needs_update());
        let img_box = p.layout().border_boxes(img);
        assert_eq!(
            img_box.first().map(|r| (r.width(), r.height())),
            Some((4.0, 3.0))
        );
        let painted: Vec<(ImageKey, Rect)> = list
            .items
            .iter()
            .filter_map(|i| match i {
                ferrite_paint::DisplayItem::Image { image, rect, .. } => Some((*image, *rect)),
                _ => None,
            })
            .collect();
        let key = |u: &str| p.image_resources().by_url.get(u).map(|l| l.key);
        let img_key = p.image_resources().by_node.get(&img).map(|l| l.key);
        for (what, k, size) in [
            ("img", img_key, (4.0, 3.0)),
            ("list-style-image", key(&list_url), (5.0, 5.0)),
            ("content: url()", key(&before_url), (6.0, 2.0)),
        ] {
            let k = k.unwrap_or_else(|| panic!("{what} not loaded"));
            assert!(
                painted
                    .iter()
                    .any(|(i, r)| *i == k && (r.width(), r.height()) == size),
                "{what}: {painted:?}"
            );
        }
        let bg_key = key(&bg_url).unwrap();
        assert!(
            painted.iter().any(|(i, _)| *i == bg_key),
            "background: {painted:?}"
        );
    }

    #[test]
    fn device_changes_reselect_image_sources() {
        let html = format!(
            "<img id=i srcset='{} 1x, {} 2x'>",
            png_url(4, 4),
            png_url(8, 8)
        );
        let mut p = page(&html);
        let img = id(&p, "i");
        let at_1x = p.image_resources().by_node.get(&img).copied().unwrap();
        assert_eq!((at_1x.width, at_1x.height), (4, 4));
        p.set_device_pixel_ratio(2.0);
        let at_2x = p.image_resources().by_node.get(&img).copied().unwrap();
        assert_ne!(at_1x.key, at_2x.key, "the 2x candidate is used");
        // 8×8 at 2x: the same 4×4 CSS size.
        assert_eq!((at_2x.width, at_2x.height), (4, 4));
    }

    /// Hit testing honours the scroll offsets of nested scroll containers
    /// (the engine scrolls them on wheel input): after scrolling a
    /// scroller by 40px, the point that showed its first link shows the
    /// third, and clicking it follows the third.
    #[test]
    fn hit_testing_follows_nested_scrolling() {
        let mut p = page(
            "<!DOCTYPE html><style>body { margin: 0; font: 20px/20px Ahem }\
             #s { overflow: auto; height: 60px; width: 200px } a { display: block }</style>\
             <div id=s><a id=a0 href='#0'>a</a><a id=a1 href='#1'>b</a><a id=a2 href='#2'>c</a>\
             <a id=a3 href='#3'>d</a><a id=a4 href='#4'>e</a><a id=a5 href='#5'>f</a></div>",
        );
        let _ = p.render();
        let send = |p: &mut HeadlessPage, event: crate::messages::InputEvent| {
            p.engine.handle(Msg::Command(EngineCommand::Input(event)));
        };
        let at = ferrite_gfx::Point::new(10.0, 10.0);
        send(
            &mut p,
            crate::messages::InputEvent::MouseMove {
                position: at,
                modifiers: Modifiers::default(),
            },
        );
        assert!(has_state(&p, id(&p, "a0"), ElementState::HOVER));
        send(
            &mut p,
            crate::messages::InputEvent::Wheel {
                position: at,
                delta: ferrite_gfx::Point::new(0.0, 40.0),
                modifiers: Modifiers::default(),
            },
        );
        assert_eq!(
            p.engine
                .page
                .borrow()
                .scroll_offsets
                .values()
                .copied()
                .collect::<Vec<_>>(),
            vec![ferrite_gfx::Point::new(0.0, 40.0)]
        );
        let _ = p.render();
        send(
            &mut p,
            crate::messages::InputEvent::MouseMove {
                position: at,
                modifiers: Modifiers::default(),
            },
        );
        assert!(has_state(&p, id(&p, "a2"), ElementState::HOVER));
        assert!(!has_state(&p, id(&p, "a0"), ElementState::HOVER));
        for event in [
            crate::messages::InputEvent::MouseDown {
                position: at,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 1,
            },
            crate::messages::InputEvent::MouseUp {
                position: at,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            },
        ] {
            send(&mut p, event);
        }
        assert_eq!(p.url(), "https://example.test/dir/page#2");
        // Below the scroller nothing is hit by the scrolled content.
        send(
            &mut p,
            crate::messages::InputEvent::MouseMove {
                position: ferrite_gfx::Point::new(10.0, 70.0),
                modifiers: Modifiers::default(),
            },
        );
        for i in 0..6 {
            assert!(!has_state(
                &p,
                id(&p, &format!("a{i}")),
                ElementState::HOVER
            ));
        }
    }

    /// Regression: a paint-only style change (`:hover` background) marks
    /// its element `PAINT_DIRTY` with no ancestor bit; layout must still
    /// run so the fragments paint reads carry the new style.
    #[test]
    fn paint_only_style_changes_are_painted() {
        let lime = ferrite_gfx::Color::from_rgba8(0, 255, 0, 255);
        let has_lime = |list: &DisplayList| {
            list.items.iter().any(
                |i| matches!(i, ferrite_paint::DisplayItem::Rect { color, .. } if *color == lime),
            )
        };
        let mut p = page(
            "<style>body { margin: 0; font: 20px/20px Ahem } a:hover { background: lime }</style>\
             <a id=a href=x>link</a>",
        );
        assert!(!has_lime(&p.render()));
        let chain = p.engine.page.borrow().element_chain(Some(id(&p, "a")));
        p.engine
            .page
            .borrow_mut()
            .move_state(&[], &chain, ElementState::HOVER);
        assert!(has_lime(&p.render()));
        p.engine
            .page
            .borrow_mut()
            .move_state(&chain, &[], ElementState::HOVER);
        assert!(!has_lime(&p.render()));
    }

    #[test]
    fn zoom_scales_the_layout_viewport() {
        let mut p = page("<p>x</p>");
        p.engine.handle(Msg::Command(EngineCommand::SetZoom(2.0)));
        let d = p.engine.page.borrow().device().clone();
        assert_eq!(d.viewport, Size::new(400.0, 300.0));
        assert_eq!(d.device_pixel_ratio, 2.0);
        p.engine.handle(Msg::Command(EngineCommand::Resize {
            viewport: Size::new(1000.0, 500.0),
            device_pixel_ratio: 1.5,
        }));
        let d = p.engine.page.borrow().device().clone();
        assert_eq!(d.viewport, Size::new(500.0, 250.0));
        assert_eq!(d.device_pixel_ratio, 3.0);
    }

    /// Nesting patterns for deep documents: each level appends these
    /// elements, each inside the previous one.
    const DEEP_PATTERNS: &[(&str, &[(&str, &str)])] = &[
        ("div", &[("div", "")]),
        ("block in inline", &[("span", ""), ("div", "")]),
        (
            "table",
            &[("table", ""), ("tbody", ""), ("tr", ""), ("td", "")],
        ),
        ("float", &[("div", "float: left")]),
        ("inline-block", &[("span", "display: inline-block")]),
        ("list", &[("ol", ""), ("li", "")]),
        ("abspos", &[("div", "position: absolute")]),
        ("relative", &[("div", "position: relative; z-index: 1")]),
        ("scroller", &[("div", "overflow: auto; max-height: 500px")]),
        ("opacity", &[("div", "opacity: 0.9")]),
        ("flex", &[("div", "display: flex")]),
    ];

    /// A document whose body nests `elements` elements following
    /// `pattern`, with text at the bottom. Built through the DOM API, so
    /// it is not limited by the parser's 512-level depth cap (script can
    /// build such trees too).
    fn deep_document(pattern: &[(&str, &str)], elements: usize) -> ferrite_dom::Document {
        let mut doc = ferrite_dom::Document::new();
        doc.set_quirks_mode(ferrite_dom::QuirksMode::NoQuirks);
        let root = doc.root();
        let html = doc.create_html_element("html", &[]);
        let body = doc.create_html_element("body", &[]);
        doc.append_child(root, html).unwrap();
        doc.append_child(html, body).unwrap();
        let mut parent = body;
        for i in 0..elements {
            let (tag, style) = pattern[i % pattern.len()];
            let attrs: &[(&str, &str)] = if style.is_empty() {
                &[]
            } else {
                &[("style", style)]
            };
            let el = doc.create_html_element(tag, attrs);
            doc.append_child(parent, el).unwrap();
            parent = el;
        }
        doc.append_text(parent, "deep").unwrap();
        doc
    }

    /// The whole pipeline on one deep document: style, layout, paint,
    /// hit testing, input, dumps, and dropping the trees.
    fn run_deep(pattern: &[(&str, &str)], elements: usize) {
        let mut p = HeadlessPage::new(Arc::new(AhemFont), None, Size::new(800.0, 600.0));
        let url = Url::parse("https://example.test/deep").unwrap();
        p.engine
            .commit_parsed_html(deep_document(pattern, elements), url);
        p.wait_until_loaded();
        let list = p.render();
        assert!(list.validate().is_ok());
        for (x, y) in [(1.0, 1.0), (400.0, 300.0)] {
            let event = crate::messages::InputEvent::MouseMove {
                position: ferrite_gfx::Point::new(x, y),
                modifiers: Modifiers::default(),
            };
            p.engine.handle(Msg::Command(EngineCommand::Input(event)));
        }
        let wheel = crate::messages::InputEvent::Wheel {
            position: ferrite_gfx::Point::new(10.0, 10.0),
            delta: ferrite_gfx::Point::new(0.0, 100.0),
            modifiers: Modifiers::default(),
        };
        p.engine.handle(Msg::Command(EngineCommand::Input(wheel)));
        let _ = p.render();
        assert!(!p.dump_layout().is_empty());
        assert!(!p.dump_styles().is_empty());
        assert!(!p.dump_display_list().is_empty());
        assert!(
            !p.sink
                .take()
                .iter()
                .any(|e| matches!(e, EngineEvent::Crashed { .. })),
            "the engine crashed"
        );
        drop(p);
    }

    /// Layout recurses once per box-tree level (capped at 1000 levels by
    /// the layout crate); everything else is iterative or bounded. Every
    /// pattern at 1000 elements and at 3000 (beyond the cap) must run on a
    /// thread with half of [`crate::TAB_STACK_SIZE`] in a debug build: a
    /// script that used the other half may ask for a layout.
    /// `FERRITE_DEEP_STACK=<bytes>` overrides the stack size, to measure
    /// the real need.
    #[test]
    fn deep_documents() {
        let stack = std::env::var("FERRITE_DEEP_STACK")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(crate::TAB_STACK_SIZE / 2);
        std::thread::Builder::new()
            .stack_size(stack)
            .spawn(|| {
                for (name, pattern) in DEEP_PATTERNS {
                    for elements in [1000, 3000] {
                        let start = std::time::Instant::now();
                        run_deep(pattern, elements);
                        eprintln!("{name} × {elements}: {:?}", start.elapsed());
                    }
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    /// A journal that overflowed says nothing about what changed: the
    /// whole document is scanned again (new sheets and images are found,
    /// removed ones unbound) and the next restyle is a full one.
    #[test]
    fn journal_overflow_rescans_the_document() {
        let mut p = page(&format!(
            "<style id=s>p {{ color: rgb(0 0 1) }}</style><p id=p>x</p><img id=i src='{}'>",
            png_url(2, 2)
        ));
        let _ = p.render();
        assert_eq!(p.stylesheets().len(), 1);
        let img = id(&p, "i");
        {
            let mut page = p.engine.page.borrow_mut();
            let doc = &mut page.doc;
            // Changes the journal does not record.
            doc.set_recording(false);
            let style = doc.get_element_by_id(doc.root(), "s").unwrap();
            doc.detach(style);
            doc.detach(img);
            let body = doc.body().unwrap();
            let added = doc.create_html_element("style", &[]);
            doc.append_text(added, "p { color: rgb(0 0 2) }").unwrap();
            doc.append_child(body, added).unwrap();
            doc.set_recording(true);
            page.process_mutations(
                ferrite_dom::Mutations {
                    records: Vec::new(),
                    overflowed: true,
                },
                false,
            );
        }
        p.wait_until_loaded();
        let _ = p.render();
        assert_eq!(p.stylesheets(), ["inline"]);
        assert!(!p.image_resources().by_node.contains_key(&img));
        let n = id(&p, "p");
        assert_eq!(
            p.styles().get(n).unwrap().inherited.color,
            ferrite_gfx::Color::from_rgba8(0, 0, 2, 255)
        );
    }
}
