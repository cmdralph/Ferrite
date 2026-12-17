//! Wiring between the chrome and the tabs' engine threads
//! (ARCHITECTURE.md §3, "The UI thread never blocks on an engine").
//!
//! - [`event_channel`] creates the window's [`EventSink`] (called on engine
//!   threads) and the [`EventReceiver`] a GPUI foreground task awaits. The
//!   sink never blocks: events go into an unbounded channel, and frames are
//!   coalesced in a per-tab slot so that only the newest frame of each tab
//!   is ever queued (a slow UI drops intermediate frames instead of
//!   accumulating display lists). Damage of dropped frames is merged into
//!   the frame that replaces them. Events where only the last one counts (a
//!   title, the hovered link, the cursor, the content size) coalesce the same
//!   way, so that a renderer that sends them by the thousand costs the UI
//!   thread one of each between two of its turns.
//! - [`EngineFactory`] / [`TabEngine`] abstract how a tab's engine is
//!   started and addressed, so the chrome runs unchanged against the real
//!   engine ([`RealEngine`], i.e. [`ferrite_engine::spawn_tab`]; or
//!   [`ProcessEngine`], one renderer process per tab) and against test
//!   doubles such as [`crate::demo_engine::DemoEngine`].

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use ferrite_engine::{
    EngineCommand, EngineConfig, EngineEvent, EventSink, Frame, ProcessConfig, ProcessTab,
    TabHandle, TabId, spawn_tab_process,
};
use ferrite_gfx::Size;
use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};

/// A running tab's engine, as the chrome addresses it.
pub trait TabEngine {
    /// Send a command; never blocks. Returns false if the engine is gone
    /// (its thread ended), which the chrome treats as a crash.
    fn send(&self, command: EngineCommand) -> bool;

    /// End the engine at once, whether it is hung or not (an engine in its
    /// own process: kill the process). Called at most once per engine, by the
    /// window, which drops the engine right after and never sends it another
    /// command. Must not block. The default does nothing: an engine thread
    /// cannot be killed, and dropping its handle already asks it to stop.
    fn kill(&self) {}
}

impl TabEngine for TabHandle {
    fn send(&self, command: EngineCommand) -> bool {
        TabHandle::send(self, command)
    }
}

/// Everything needed to start one tab's engine.
#[derive(Clone, Debug, PartialEq)]
pub struct SpawnRequest {
    pub id: TabId,
    /// Address-bar input to load first (`None` for a blank tab).
    pub initial: Option<String>,
    /// Initial page viewport in window points (CSS px at 100% zoom; see
    /// `ferrite_engine::messages` and [`EngineConfig::viewport`]).
    pub viewport: Size,
    /// The screen's device pixels per window point (the engine multiplies
    /// it by the page zoom).
    pub device_pixel_ratio: f32,
}

/// Starts tab engines. Implementations must not block the calling (UI)
/// thread beyond spawning a thread.
pub trait EngineFactory {
    fn spawn(
        &self,
        request: SpawnRequest,
        events: Arc<dyn EventSink>,
    ) -> std::io::Result<Box<dyn TabEngine>>;
}

/// The real engine: one [`ferrite_engine::spawn_tab`] thread per tab, sharing
/// one [`EngineConfig`] (network service, text system, compat log).
#[derive(Clone)]
pub struct RealEngine {
    config: EngineConfig,
}

impl RealEngine {
    pub fn new(config: EngineConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &EngineConfig {
        &self.config
    }
}

impl EngineFactory for RealEngine {
    fn spawn(
        &self,
        request: SpawnRequest,
        events: Arc<dyn EventSink>,
    ) -> std::io::Result<Box<dyn TabEngine>> {
        let mut config = self.config.clone();
        if valid_size(request.viewport) {
            config.viewport = request.viewport;
        }
        if request.device_pixel_ratio.is_finite() && request.device_pixel_ratio > 0.0 {
            config.device_pixel_ratio = request.device_pixel_ratio;
        }
        let handle = ferrite_engine::spawn_tab(request.id, config, request.initial, events)?;
        Ok(Box::new(handle))
    }
}

/// The browser's engine: every tab in a renderer process of its own
/// ([`ferrite_engine::spawn_tab_process`]), sharing one [`ProcessConfig`]
/// (the program, network service, text system, compat log, scripting).
///
/// Starting a tab returns at once: the process starts on a thread of its
/// own. One that cannot start (the program is missing, the system is out of
/// processes) reaches the window as [`EngineEvent::Crashed`], which shows the
/// crash page with Reload; there is no fallback to an engine thread. An error
/// here means that not even a thread could be started, which the window
/// shows the same way.
#[derive(Clone)]
pub struct ProcessEngine {
    config: ProcessConfig,
}

impl ProcessEngine {
    pub fn new(config: ProcessConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &ProcessConfig {
        &self.config
    }
}

/// The viewport of a tab whose request carries none that makes sense (the
/// window reports a real one at once).
const FALLBACK_VIEWPORT: Size = Size {
    width: 1280.0,
    height: 800.0,
};

impl EngineFactory for ProcessEngine {
    fn spawn(
        &self,
        request: SpawnRequest,
        events: Arc<dyn EventSink>,
    ) -> std::io::Result<Box<dyn TabEngine>> {
        let viewport = if valid_size(request.viewport) {
            request.viewport
        } else {
            FALLBACK_VIEWPORT
        };
        let dpr = if request.device_pixel_ratio.is_finite() && request.device_pixel_ratio > 0.0 {
            request.device_pixel_ratio
        } else {
            1.0
        };
        let tab = spawn_tab_process(
            request.id,
            &self.config,
            viewport,
            dpr,
            request.initial,
            events,
        )?;
        Ok(Box::new(tab))
    }
}

impl TabEngine for ProcessTab {
    fn send(&self, command: EngineCommand) -> bool {
        ProcessTab::send(self, command)
    }

    /// Ends the process now, hung or not. Nothing reaches the window's sink
    /// afterwards; the process is collected in the background.
    fn kill(&self) {
        ProcessTab::kill(self);
    }
}

fn valid_size(size: Size) -> bool {
    size.width.is_finite() && size.height.is_finite() && size.width > 0.0 && size.height > 0.0
}

/// A process-wide unique tab id.
pub fn next_tab_id() -> TabId {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    TabId(NEXT.fetch_add(1, Ordering::Relaxed))
}

pub use ferrite_engine::messages::{MAX_MERGED_DAMAGE, merge_damage};

enum Message {
    Event(TabId, EngineEvent),
    /// A frame for this tab is waiting in the frame slots.
    FrameReady(TabId),
    /// An event of this kind for this tab is waiting in the last-wins slots.
    Latest(TabId, Latest),
}

type FrameSlots = Arc<Mutex<HashMap<TabId, Frame>>>;

/// The events of which only the newest counts: the UI keeps the last value
/// and nothing else of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Latest {
    Title,
    HoveredLink,
    Cursor,
    ContentSize,
}

const LATEST_KINDS: usize = 4;

impl Latest {
    fn of(event: &EngineEvent) -> Option<Self> {
        match event {
            EngineEvent::TitleChanged(_) => Some(Self::Title),
            EngineEvent::HoveredLink(_) => Some(Self::HoveredLink),
            EngineEvent::CursorChanged(_) => Some(Self::Cursor),
            EngineEvent::ContentSizeChanged(_) => Some(Self::ContentSize),
            _ => None,
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// The pending events of one kind for one tab. Each entry has a
/// [`Message::Latest`] in the channel that stands for its place among the
/// other events; a newer event replaces the last entry while it is still the
/// newest thing queued for the tab ([`Pending::open`]).
#[derive(Default)]
struct LatestSlot {
    entries: VecDeque<EngineEvent>,
    /// Nothing else was queued for the tab since the last entry, so a newer
    /// event of this kind may take its place without changing the order.
    open: bool,
}

type LatestSlots = Arc<Mutex<HashMap<TabId, [LatestSlot; LATEST_KINDS]>>>;

/// The [`EventSink`] engine threads call. Never blocks (the frame-slot lock
/// is held only for a map insert).
pub struct ChannelSink {
    tx: UnboundedSender<Message>,
    frames: FrameSlots,
    latest: LatestSlots,
}

impl ChannelSink {
    /// Drop a closed tab's pending frame (its display list would otherwise
    /// stay alive until the receiver drains it).
    pub fn forget(&self, tab: TabId) {
        self.frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&tab);
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&tab);
    }

    /// Queue an event of which only the newest counts: it replaces the one
    /// queued before it unless something else was queued for the tab since.
    fn send_latest(&self, tab: TabId, kind: Latest, event: EngineEvent) {
        let mut slots = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = &mut slots.entry(tab).or_default()[kind.index()];
        if slot.open
            && let Some(last) = slot.entries.back_mut()
        {
            *last = event;
            return;
        }
        slot.entries.push_back(event);
        slot.open = true;
        // Sent with the lock held, so that the messages come in the order of
        // the entries.
        let _ = self.tx.unbounded_send(Message::Latest(tab, kind));
    }

    /// Something else is queued for the tab: what comes later must not
    /// replace what is queued before it.
    fn close_latest(&self, tab: TabId) {
        let mut slots = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slots) = slots.get_mut(&tab) {
            for slot in slots.iter_mut() {
                slot.open = false;
            }
        }
    }
}

impl EventSink for ChannelSink {
    fn send(&self, tab: TabId, event: EngineEvent) {
        if self.tx.is_closed() {
            // The window is gone; drop events (and do not keep frames alive).
            return;
        }
        match event {
            EngineEvent::Frame(mut frame) => {
                let mut slots = self.frames.lock().unwrap_or_else(PoisonError::into_inner);
                let was_empty = match slots.remove(&tab) {
                    Some(older) => {
                        frame.supersede(older);
                        false
                    }
                    None => true,
                };
                slots.insert(tab, frame);
                drop(slots);
                if was_empty {
                    self.close_latest(tab);
                    let _ = self.tx.unbounded_send(Message::FrameReady(tab));
                }
            }
            event => match Latest::of(&event) {
                Some(kind) => self.send_latest(tab, kind, event),
                None => {
                    self.close_latest(tab);
                    let _ = self.tx.unbounded_send(Message::Event(tab, event));
                }
            },
        }
    }
}

/// Most events handed to the UI in one batch, so a flooding engine cannot
/// starve input handling and rendering.
pub const MAX_BATCH: usize = 512;

/// The UI side of [`event_channel`].
pub struct EventReceiver {
    rx: UnboundedReceiver<Message>,
    frames: FrameSlots,
    latest: LatestSlots,
    /// The previous batch was cut at [`MAX_BATCH`]: yield before the next.
    yield_next: bool,
}

impl EventReceiver {
    /// Wait for events, then return every event already queued (at most
    /// [`MAX_BATCH`]), in order, with each tab's newest frame in place of
    /// its frame notifications. `None` when every sink is gone.
    pub async fn next_batch(&mut self) -> Option<Vec<(TabId, EngineEvent)>> {
        if std::mem::take(&mut self.yield_next) {
            YieldNow(false).await;
        }
        let first = self.rx.next().await?;
        let mut batch = Vec::new();
        self.push(first, &mut batch);
        while batch.len() < MAX_BATCH {
            match self.rx.try_recv() {
                Ok(message) => self.push(message, &mut batch),
                Err(_) => break,
            }
        }
        self.yield_next = batch.len() >= MAX_BATCH;
        Some(batch)
    }

    fn push(&self, message: Message, batch: &mut Vec<(TabId, EngineEvent)>) {
        match message {
            Message::Event(tab, event) => batch.push((tab, event)),
            Message::FrameReady(tab) => {
                let frame = self
                    .frames
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&tab);
                if let Some(frame) = frame {
                    batch.push((tab, EngineEvent::Frame(frame)));
                }
            }
            Message::Latest(tab, kind) => {
                let event = self
                    .latest
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get_mut(&tab)
                    .and_then(|slots| slots[kind.index()].entries.pop_front());
                if let Some(event) = event {
                    batch.push((tab, event));
                }
            }
        }
    }

    /// Drop a closed tab's pending frame.
    pub fn forget(&self, tab: TabId) {
        self.frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&tab);
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&tab);
    }
}

/// A sink for engine threads and the receiver the UI awaits.
pub fn event_channel() -> (Arc<ChannelSink>, EventReceiver) {
    let (tx, rx) = unbounded();
    let frames: FrameSlots = Arc::default();
    let latest: LatestSlots = Arc::default();
    (
        Arc::new(ChannelSink {
            tx,
            frames: frames.clone(),
            latest: latest.clone(),
        }),
        EventReceiver {
            rx,
            frames,
            latest,
            yield_next: false,
        },
    )
}

/// Returns `Pending` once (waking itself), so other tasks on the same
/// executor run in between.
struct YieldNow(bool);

impl Future for YieldNow {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_gfx::{Color, Point, Rect};
    use ferrite_paint::DisplayList;
    use futures::executor::block_on;

    fn frame(epoch: u64, damage: Option<Vec<Rect>>) -> EngineEvent {
        EngineEvent::Frame(Frame {
            display_list: Arc::new(DisplayList::new(Size::new(1.0, 1.0), Color::WHITE)),
            damage,
            epoch,
            scroll: Point::ZERO,
        })
    }

    fn describe(batch: &[(TabId, EngineEvent)]) -> Vec<String> {
        batch
            .iter()
            .map(|(tab, e)| match e {
                EngineEvent::Frame(f) => format!("{}:frame{}", tab.0, f.epoch),
                EngineEvent::TitleChanged(t) => format!("{}:title {t}", tab.0),
                other => format!("{}:{other:?}", tab.0),
            })
            .collect()
    }

    #[test]
    fn events_arrive_in_order_and_frames_coalesce() {
        let (sink, mut rx) = event_channel();
        let (a, b) = (TabId(1), TabId(2));
        sink.send(a, EngineEvent::TitleChanged("one".into()));
        sink.send(a, frame(1, None));
        sink.send(b, frame(1, None));
        sink.send(a, frame(2, None));
        sink.send(a, frame(3, None));
        sink.send(a, EngineEvent::TitleChanged("two".into()));
        let batch = block_on(rx.next_batch()).unwrap_or_default();
        assert_eq!(
            describe(&batch),
            ["1:title one", "1:frame3", "2:frame1", "1:title two"]
        );
        // A frame after the batch was taken is delivered on its own.
        sink.send(b, frame(2, None));
        let batch = block_on(rx.next_batch()).unwrap_or_default();
        assert_eq!(describe(&batch), ["2:frame2"]);
    }

    #[test]
    fn events_where_only_the_last_counts_coalesce_and_keep_their_place() {
        let (sink, mut rx) = event_channel();
        let (a, b) = (TabId(1), TabId(2));
        // A renderer that floods titles, links and cursors: one of each.
        for i in 0..10_000 {
            sink.send(a, EngineEvent::TitleChanged(format!("t{i}")));
            sink.send(a, EngineEvent::HoveredLink(Some(format!("l{i}"))));
            sink.send(b, EngineEvent::TitleChanged(format!("b{i}")));
        }
        sink.send(
            a,
            EngineEvent::Committed {
                url: "https://a.test/".into(),
                security: ferrite_engine::SecurityState::Insecure,
            },
        );
        // After another event of the tab, a title is a new one: it must not
        // jump in front of the commit that clears the old.
        for i in 0..100 {
            sink.send(a, EngineEvent::TitleChanged(format!("after{i}")));
        }
        let batch = block_on(rx.next_batch()).unwrap_or_default();
        assert_eq!(
            describe(&batch),
            [
                "1:title t9999",
                "1:HoveredLink(Some(\"l9999\"))",
                "2:title b9999",
                "1:Committed { url: \"https://a.test/\", security: Insecure }",
                "1:title after99",
            ]
        );
        // And what is sent to a tab that was forgotten is not kept for it.
        sink.send(a, EngineEvent::TitleChanged("gone".into()));
        rx.forget(a);
        sink.send(b, EngineEvent::LoadFinished);
        let batch = block_on(rx.next_batch()).unwrap_or_default();
        assert_eq!(describe(&batch), ["2:LoadFinished"]);
    }

    #[test]
    fn coalesced_frames_merge_damage() {
        let (sink, mut rx) = event_channel();
        let t = TabId(7);
        let r = |x: f32| Rect::new(x, 0.0, 1.0, 1.0);
        sink.send(t, frame(1, Some(vec![r(1.0)])));
        sink.send(t, frame(2, Some(vec![r(2.0)])));
        let batch = block_on(rx.next_batch()).unwrap_or_default();
        let EngineEvent::Frame(f) = &batch[0].1 else {
            panic!("expected a frame, got {:?}", batch[0].1);
        };
        assert_eq!(f.damage, Some(vec![r(1.0), r(2.0)]));
        // Full damage anywhere makes the result full damage.
        sink.send(t, frame(3, Some(vec![r(3.0)])));
        sink.send(t, frame(4, None));
        sink.send(t, frame(5, Some(vec![r(5.0)])));
        let batch = block_on(rx.next_batch()).unwrap_or_default();
        let EngineEvent::Frame(f) = &batch[0].1 else {
            panic!("expected a frame");
        };
        assert_eq!((f.epoch, f.damage.clone()), (5, None));
    }

    #[test]
    fn damage_merging_is_bounded() {
        let r = Rect::new(0.0, 0.0, 1.0, 1.0);
        assert_eq!(merge_damage(Some(vec![r]), Some(vec![r])), Some(vec![r, r]));
        assert_eq!(merge_damage(None, Some(vec![r])), None);
        assert_eq!(merge_damage(Some(vec![r]), None), None);
        assert_eq!(
            merge_damage(Some(vec![r; MAX_MERGED_DAMAGE]), Some(vec![r])),
            None
        );
    }

    #[test]
    fn batches_are_bounded_and_end_when_sinks_drop() {
        let (sink, mut rx) = event_channel();
        // Events that all count (titles would coalesce into one).
        for i in 0..(MAX_BATCH + 10) {
            sink.send(TabId(1), EngineEvent::LoadProgress(i as f32 / 1000.0));
        }
        let first = block_on(rx.next_batch()).unwrap_or_default();
        assert_eq!(first.len(), MAX_BATCH);
        let second = block_on(rx.next_batch()).unwrap_or_default();
        assert_eq!(second.len(), 10);
        drop(sink);
        assert!(block_on(rx.next_batch()).is_none());
    }

    #[test]
    fn sink_drops_events_once_the_window_is_gone() {
        let (sink, rx) = event_channel();
        let frames = rx.frames.clone();
        drop(rx);
        sink.send(TabId(1), frame(1, None));
        sink.send(TabId(1), EngineEvent::LoadFinished);
        assert!(frames.lock().map(|f| f.is_empty()).unwrap_or(false));
    }

    #[test]
    fn forgetting_a_tab_drops_its_pending_frame() {
        let (sink, mut rx) = event_channel();
        sink.send(TabId(1), frame(1, None));
        rx.forget(TabId(1));
        sink.send(TabId(2), EngineEvent::LoadFinished);
        let batch = block_on(rx.next_batch()).unwrap_or_default();
        assert_eq!(describe(&batch), ["2:LoadFinished"]);
    }

    #[test]
    fn sink_works_across_threads() {
        let (sink, mut rx) = event_channel();
        let sink: Arc<dyn EventSink> = sink;
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let sink = sink.clone();
                std::thread::spawn(move || {
                    for i in 0..100 {
                        sink.send(TabId(t), frame(i, None));
                        sink.send(TabId(t), EngineEvent::LoadProgress(i as f32 / 100.0));
                    }
                })
            })
            .collect();
        for t in threads {
            assert!(t.join().is_ok());
        }
        drop(sink);
        let mut newest = HashMap::new();
        let mut progress = 0;
        while let Some(batch) = block_on(rx.next_batch()) {
            for (tab, event) in batch {
                match event {
                    EngineEvent::Frame(f) => {
                        let last = newest.entry(tab).or_insert(f.epoch);
                        assert!(f.epoch >= *last);
                        *last = f.epoch;
                    }
                    EngineEvent::LoadProgress(_) => progress += 1,
                    _ => {}
                }
            }
        }
        assert_eq!(progress, 400);
        assert_eq!(newest.len(), 4);
        assert!(newest.values().all(|&e| e == 99));
    }

    /// What a window shows for a tab whose process cannot start: a crash,
    /// not a panic and not a thread in its place.
    #[test]
    fn a_process_that_cannot_start_is_a_crashed_tab() {
        use ferrite_engine::{ProcessLimits, RendererCommand, WebStorage};
        use ferrite_gfx::CompatLog;
        use ferrite_gfx::test_font::AhemFont;
        use ferrite_net::{NetConfig, NetService};

        let config = ProcessConfig {
            command: RendererCommand::new("/definitely/not/a/ferrite/renderer"),
            net: NetService::new(NetConfig::default()).unwrap(),
            text: Arc::new(AhemFont),
            search_url: "https://search.example/?q=%s".into(),
            compat: CompatLog::new(),
            storage: WebStorage::in_memory(),
            scripting: true,
            limits: ProcessLimits::default(),
        };
        let (sink, mut rx) = event_channel();
        let request = SpawnRequest {
            id: TabId(9),
            initial: Some("https://example.test/".into()),
            // A window that has no size yet: the engine takes its own.
            viewport: Size::new(f32::NAN, 0.0),
            device_pixel_ratio: f32::INFINITY,
        };
        let tab = ProcessEngine::new(config)
            .spawn(request, sink.clone())
            .unwrap();
        let batch = block_on(rx.next_batch()).unwrap_or_default();
        assert!(
            matches!(batch.as_slice(), [(TabId(9), EngineEvent::Crashed { reason })]
                if reason.contains("could not be started")),
            "{}",
            describe(&batch).join(" | ")
        );
        // The tab is over: commands find nobody.
        assert!(!tab.send(EngineCommand::Stop));
        tab.kill();
    }

    #[test]
    fn tab_ids_are_unique() {
        let a = next_tab_id();
        let b = next_tab_id();
        assert_ne!(a, b);
    }
}
