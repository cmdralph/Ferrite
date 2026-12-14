//! Window-level tests: a [`BrowserWindow`] in GPUI's test platform
//! (`TestAppContext`), driven with simulated keystrokes, typed text, mouse
//! events and engine events, against a recording fake engine. They check
//! the wiring the pure-model tests cannot: key bindings → actions → engine
//! commands, the IME input path, focus, engine events → chrome, viewport and
//! device-pixel-ratio reporting, and input coordinates.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ferrite_compositor::gpui_backend::GpuiTextSystem;
use ferrite_engine::messages::MouseButton as PageButton;
use ferrite_engine::{
    EngineCommand, EngineEvent, EventSink, Frame, InputEvent, SecurityState, TabId,
};
use ferrite_gfx::{Color, CompatLog, ImageData, Point};
use ferrite_paint::DisplayList;
use gpui::{
    ClipboardItem, Entity, Modifiers, MouseButton, NavigationDirection, NoopTextSystem,
    ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext, point, px, size,
};

use super::{BrowserWindow, BrowserWindowOptions};
use crate::engine_bridge::{EngineFactory, SpawnRequest, TabEngine};

/// The platform's primary shortcut modifier.
const P: &str = if cfg!(target_os = "macos") {
    "cmd"
} else {
    "ctrl"
};

#[derive(Default)]
struct Log {
    spawned: Vec<SpawnRequest>,
    commands: Vec<(TabId, EngineCommand)>,
    dropped: Vec<TabId>,
    sink: Option<Arc<dyn EventSink>>,
}

type SharedLog = Rc<RefCell<Log>>;

struct FakeEngine(SharedLog);

struct FakeTab {
    id: TabId,
    log: SharedLog,
}

impl TabEngine for FakeTab {
    fn send(&self, command: EngineCommand) -> bool {
        self.log.borrow_mut().commands.push((self.id, command));
        true
    }
}

impl Drop for FakeTab {
    fn drop(&mut self) {
        self.log.borrow_mut().dropped.push(self.id);
    }
}

impl EngineFactory for FakeEngine {
    fn spawn(
        &self,
        request: SpawnRequest,
        events: Arc<dyn EventSink>,
    ) -> std::io::Result<Box<dyn TabEngine>> {
        let id = request.id;
        let mut log = self.0.borrow_mut();
        log.spawned.push(request);
        log.sink = Some(events);
        Ok(Box::new(FakeTab {
            id,
            log: self.0.clone(),
        }))
    }
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    urls: &[&str],
) -> (Entity<BrowserWindow>, &'a mut VisualTestContext, SharedLog) {
    open_with(cx, urls, None)
}

fn open_with<'a>(
    cx: &'a mut TestAppContext,
    urls: &[&str],
    compat: Option<CompatLog>,
) -> (Entity<BrowserWindow>, &'a mut VisualTestContext, SharedLog) {
    cx.update(crate::init);
    let log = SharedLog::default();
    let engine = Rc::new(FakeEngine(log.clone()));
    let text = Arc::new(GpuiTextSystem::new(Arc::new(NoopTextSystem::new())));
    let urls: Vec<String> = urls.iter().map(|u| u.to_string()).collect();
    let (view, cx) = cx.add_window_view(|window, cx| {
        BrowserWindow::new(
            BrowserWindowOptions {
                text_system: text,
                engine,
                urls,
                size: size(px(1000.), px(700.)),
                compat,
            },
            window,
            cx,
        )
    });
    cx.run_until_parked();
    (view, cx, log)
}

fn bar_text(view: &Entity<BrowserWindow>, cx: &mut VisualTestContext) -> String {
    cx.update(|_, app| view.read(app).address_bar().read(app).text().to_owned())
}

fn bar_focused(view: &Entity<BrowserWindow>, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, app| view.read(app).address_bar().read(app).is_focused(window))
}

fn active(view: &Entity<BrowserWindow>, cx: &mut VisualTestContext) -> Option<usize> {
    cx.update(|_, app| view.read(app).active_tab_index())
}

fn tab_count(view: &Entity<BrowserWindow>, cx: &mut VisualTestContext) -> usize {
    cx.update(|_, app| view.read(app).tab_count())
}

/// Commands sent to `tab` since the log was last drained.
fn drain(log: &SharedLog, tab: TabId) -> Vec<EngineCommand> {
    let mut log = log.borrow_mut();
    let (mine, rest): (Vec<_>, Vec<_>) = log.commands.drain(..).partition(|(id, _)| *id == tab);
    log.commands = rest;
    mine.into_iter().map(|(_, c)| c).collect()
}

fn send(log: &SharedLog, tab: TabId, event: EngineEvent, cx: &mut VisualTestContext) {
    let sink = log.borrow().sink.clone();
    if let Some(sink) = sink {
        sink.send(tab, event);
    }
    cx.run_until_parked();
}

fn tab_id(log: &SharedLog, index: usize) -> TabId {
    log.borrow().spawned[index].id
}

fn frame(height: f32, epoch: u64) -> EngineEvent {
    EngineEvent::Frame(Frame {
        display_list: Arc::new(DisplayList::new(
            ferrite_gfx::Size::new(1000.0, height),
            Color::WHITE,
        )),
        damage: None,
        epoch,
        scroll: Point::ZERO,
    })
}

#[test]
fn typing_an_address_and_enter_navigates() {
    let mut cx = TestAppContext::single();
    let (view, cx, log) = open(&mut cx, &["ferrite://about"]);
    let id = tab_id(&log, 0);
    assert_eq!(
        log.borrow().spawned[0].initial.as_deref(),
        Some("ferrite://about")
    );
    assert_eq!(bar_text(&view, cx), "ferrite://about");
    assert!(!bar_focused(&view, cx));

    cx.simulate_keystrokes(&format!("{P}-l"));
    assert!(bar_focused(&view, cx));
    cx.update(|_, app| {
        assert!(
            view.read(app)
                .address_bar()
                .read(app)
                .editor()
                .is_all_selected()
        );
    });
    // Typing replaces the selected URL (through the IME input handler).
    cx.simulate_input("example.com");
    assert_eq!(bar_text(&view, cx), "example.com");
    cx.simulate_keystrokes("left left left backspace");
    assert_eq!(bar_text(&view, cx), "examplecom");
    cx.simulate_keystrokes(&format!("{P}-z"));
    assert_eq!(bar_text(&view, cx), "example.com");
    drain(&log, id);
    cx.simulate_keystrokes("enter");
    assert!(drain(&log, id).contains(&EngineCommand::Navigate {
        input: "example.com".into()
    }));
    // Focus moves to the page; the bar shows the submitted input.
    assert!(!bar_focused(&view, cx));
    assert_eq!(bar_text(&view, cx), "example.com");
}

#[test]
fn escape_reverts_then_returns_focus_to_the_page() {
    let mut cx = TestAppContext::single();
    let (view, cx, _log) = open(&mut cx, &["https://a.test/"]);
    cx.simulate_keystrokes(&format!("{P}-l"));
    cx.simulate_input("typo");
    assert_eq!(bar_text(&view, cx), "typo");
    cx.simulate_keystrokes("escape");
    assert_eq!(bar_text(&view, cx), "https://a.test/");
    assert!(bar_focused(&view, cx));
    cx.simulate_keystrokes("escape");
    assert!(!bar_focused(&view, cx));
}

#[test]
fn paste_strips_line_breaks_and_copy_round_trips() {
    let mut cx = TestAppContext::single();
    let (view, cx, _log) = open(&mut cx, &["ferrite://about"]);
    cx.cx.write_to_clipboard(ClipboardItem::new_string(
        "https://en.wikipedia.org/wiki/\n  Rust\n".into(),
    ));
    cx.simulate_keystrokes(&format!("{P}-l {P}-v"));
    assert_eq!(bar_text(&view, cx), "https://en.wikipedia.org/wiki/Rust");
    cx.simulate_keystrokes(&format!("{P}-a {P}-c"));
    let copied = cx.cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(
        copied.as_deref(),
        Some("https://en.wikipedia.org/wiki/Rust")
    );
    cx.simulate_keystrokes(&format!("{P}-x"));
    assert_eq!(bar_text(&view, cx), "");
}

#[test]
fn tab_shortcuts_open_switch_and_close() {
    let mut cx = TestAppContext::single();
    let (view, cx, log) = open(&mut cx, &["a.test", "b.test"]);
    assert_eq!(tab_count(&view, cx), 2);
    assert_eq!(active(&view, cx), Some(0));
    let (a, b) = (tab_id(&log, 0), tab_id(&log, 1));
    assert!(drain(&log, b).contains(&EngineCommand::SetVisible(false)));

    // New tab: blank, active, address bar focused.
    cx.simulate_keystrokes(&format!("{P}-t"));
    assert_eq!(tab_count(&view, cx), 3);
    assert_eq!(active(&view, cx), Some(2));
    assert_eq!(log.borrow().spawned[2].initial, None);
    assert!(bar_focused(&view, cx));
    assert_eq!(bar_text(&view, cx), "");
    assert!(drain(&log, a).contains(&EngineCommand::SetVisible(false)));

    cx.simulate_keystrokes(&format!("{P}-1"));
    assert_eq!(active(&view, cx), Some(0));
    assert!(drain(&log, a).contains(&EngineCommand::SetVisible(true)));
    assert_eq!(bar_text(&view, cx), "a.test");
    cx.simulate_keystrokes(&format!("{P}-9"));
    assert_eq!(active(&view, cx), Some(2));
    cx.simulate_keystrokes("ctrl-tab");
    assert_eq!(active(&view, cx), Some(0));
    cx.simulate_keystrokes("ctrl-shift-tab");
    assert_eq!(active(&view, cx), Some(2));
    cx.simulate_keystrokes(&format!("{P}-2"));
    assert_eq!(active(&view, cx), Some(1));
    // Out of range: nothing happens.
    cx.simulate_keystrokes(&format!("{P}-5"));
    assert_eq!(active(&view, cx), Some(1));

    // Closing the active tab drops its engine and activates its right
    // neighbour.
    cx.simulate_keystrokes(&format!("{P}-w"));
    assert_eq!(tab_count(&view, cx), 2);
    assert_eq!(log.borrow().dropped, vec![b]);
    assert_eq!(active(&view, cx), Some(1));
    if !cfg!(target_os = "macos") {
        cx.simulate_keystrokes("ctrl-f4");
        assert_eq!(tab_count(&view, cx), 1);
    }
}

#[test]
fn address_edits_are_kept_per_tab() {
    let mut cx = TestAppContext::single();
    let (view, cx, _log) = open(&mut cx, &["a.test", "b.test"]);
    cx.simulate_keystrokes(&format!("{P}-l"));
    cx.simulate_input("half-typed");
    cx.simulate_keystrokes(&format!("{P}-2"));
    assert_eq!(bar_text(&view, cx), "b.test");
    assert!(!bar_focused(&view, cx));
    cx.simulate_keystrokes(&format!("{P}-1"));
    assert_eq!(bar_text(&view, cx), "half-typed");
    assert!(bar_focused(&view, cx));
}

/// Deliver the window's next GPUI frame (the test platform has no frame
/// loop): runs the `on_next_frame` callbacks.
fn next_frame(cx: &mut VisualTestContext) {
    cx.update(|window, app| {
        window.simulate_next_frame(app);
    });
    cx.run_until_parked();
}

fn animation_frames(commands: &[EngineCommand]) -> usize {
    commands
        .iter()
        .filter(|c| matches!(c, EngineCommand::AnimationFrame))
        .count()
}

#[test]
fn animation_frame_requests_are_answered_once_at_the_next_frame() {
    let mut cx = TestAppContext::single();
    let (_view, cx, log) = open(&mut cx, &["a.test", "b.test"]);
    let (a, b) = (tab_id(&log, 0), tab_id(&log, 1));
    next_frame(cx);
    drain(&log, a);
    drain(&log, b);

    // Two requests before the frame: one answer, sent only at the frame.
    send(&log, a, EngineEvent::AnimationFrameRequested, cx);
    send(&log, a, EngineEvent::AnimationFrameRequested, cx);
    assert_eq!(animation_frames(&drain(&log, a)), 0);
    next_frame(cx);
    assert_eq!(drain(&log, a), [EngineCommand::AnimationFrame]);
    // Nothing more without a new request.
    next_frame(cx);
    assert_eq!(animation_frames(&drain(&log, a)), 0);
    // A new request gets a new answer.
    send(&log, a, EngineEvent::AnimationFrameRequested, cx);
    next_frame(cx);
    assert_eq!(drain(&log, a), [EngineCommand::AnimationFrame]);

    // The background tab is not ticked while hidden...
    send(&log, b, EngineEvent::AnimationFrameRequested, cx);
    next_frame(cx);
    next_frame(cx);
    assert_eq!(animation_frames(&drain(&log, b)), 0);
    // ...and gets its one frame once shown.
    cx.simulate_keystrokes(&format!("{P}-2"));
    assert!(drain(&log, b).contains(&EngineCommand::SetVisible(true)));
    next_frame(cx);
    assert_eq!(drain(&log, b), [EngineCommand::AnimationFrame]);
    next_frame(cx);
    assert_eq!(animation_frames(&drain(&log, b)), 0);

    // A request pending when its tab is hidden waits for the tab.
    send(&log, b, EngineEvent::AnimationFrameRequested, cx);
    cx.simulate_keystrokes(&format!("{P}-1"));
    next_frame(cx);
    assert_eq!(animation_frames(&drain(&log, b)), 0);
    assert_eq!(animation_frames(&drain(&log, a)), 0);
    cx.simulate_keystrokes(&format!("{P}-2"));
    next_frame(cx);
    assert_eq!(animation_frames(&drain(&log, b)), 1);
}

#[test]
fn engine_events_update_the_chrome() {
    let mut cx = TestAppContext::single();
    let (view, cx, log) = open(&mut cx, &["example.com"]);
    let id = tab_id(&log, 0);
    send(
        &log,
        id,
        EngineEvent::NavigationStarted {
            url: "https://example.com/".into(),
            browser_initiated: true,
        },
        cx,
    );
    assert_eq!(bar_text(&view, cx), "https://example.com/");
    send(
        &log,
        id,
        EngineEvent::Committed {
            url: "https://example.com/home".into(),
            security: SecurityState::Secure {
                protocol: "TLS 1.3".into(),
                cipher: "AES".into(),
                certificate_subject: None,
            },
        },
        cx,
    );
    send(
        &log,
        id,
        EngineEvent::TitleChanged("Example  Domain".into()),
        cx,
    );
    send(&log, id, EngineEvent::LoadProgress(0.6), cx);
    assert_eq!(cx.window_title().as_deref(), Some("Example Domain"));
    assert_eq!(bar_text(&view, cx), "https://example.com/home");
    cx.update(|_, app| {
        let page = view.read(app).active_page().cloned();
        assert!(page.is_some_and(|p| p.loading && p.progress == 0.6));
        let security = view.read(app).address_bar().read(app).security().cloned();
        assert!(matches!(security, Some(SecurityState::Secure { .. })));
    });
    // The progress bar spans 60% of the toolbar's width while loading.
    let width = cx.update(|window, _| f32::from(window.viewport_size().width));
    let bar = cx.debug_bounds("load-progress");
    assert!(
        bar.is_some_and(|b| (f32::from(b.size.width) - 0.6 * width).abs() < 1.0),
        "{bar:?} in a window {width} wide"
    );

    // Back is enabled by HistoryChanged.
    drain(&log, id);
    let back = if cfg!(target_os = "macos") {
        "cmd-["
    } else {
        "alt-left"
    };
    cx.simulate_keystrokes(back);
    assert!(!drain(&log, id).contains(&EngineCommand::GoBack));
    send(
        &log,
        id,
        EngineEvent::HistoryChanged {
            can_go_back: true,
            can_go_forward: false,
        },
        cx,
    );
    cx.simulate_keystrokes(back);
    assert!(drain(&log, id).contains(&EngineCommand::GoBack));
    // The mouse back button too: once per click, on the press (a swipe on
    // macOS has no release), over the page (which hears of it first) and
    // over the toolbar.
    for (at, over_page) in [((500., 400.), true), ((500., 20.), false)] {
        let at = point(px(at.0), px(at.1));
        let button = MouseButton::Navigate(NavigationDirection::Back);
        cx.simulate_mouse_down(at, button, Modifiers::default());
        let sent = drain(&log, id);
        let press = sent.iter().position(|c| {
            matches!(
                c,
                EngineCommand::Input(ferrite_engine::messages::InputEvent::MouseDown {
                    button: ferrite_engine::messages::MouseButton::Back,
                    ..
                })
            )
        });
        assert_eq!(press.is_some(), over_page, "{sent:?}");
        let back = sent.iter().position(|c| *c == EngineCommand::GoBack);
        assert!(back.is_some() && press < back, "{sent:?}");
        cx.simulate_mouse_up(at, button, Modifiers::default());
        assert!(!drain(&log, id).contains(&EngineCommand::GoBack));
    }

    // Stop while loading, then reload / hard reload.
    cx.simulate_keystrokes("escape");
    assert!(drain(&log, id).contains(&EngineCommand::Stop));
    cx.simulate_keystrokes(&format!("{P}-r"));
    assert!(drain(&log, id).contains(&EngineCommand::Reload {
        bypass_cache: false
    }));
    cx.simulate_keystrokes(&format!("{P}-shift-r"));
    assert!(drain(&log, id).contains(&EngineCommand::Reload { bypass_cache: true }));
}

#[test]
fn a_crashed_tab_restarts_on_reload() {
    let mut cx = TestAppContext::single();
    let (view, cx, log) = open(&mut cx, &["https://a.test/"]);
    let id = tab_id(&log, 0);
    send(
        &log,
        id,
        EngineEvent::Committed {
            url: "https://a.test/page".into(),
            security: SecurityState::Insecure,
        },
        cx,
    );
    send(
        &log,
        id,
        EngineEvent::Crashed {
            reason: "engine panicked".into(),
        },
        cx,
    );
    cx.update(|_, app| {
        let crashed = view.read(app).active_page().and_then(|p| p.crashed.clone());
        assert_eq!(crashed.as_deref(), Some("engine panicked"));
    });
    // The crash overlay covers the content area.
    assert!(cx.debug_bounds("page-overlay").is_some());
    assert_eq!(log.borrow().dropped, vec![id]);
    cx.simulate_keystrokes("f5");
    let log = log.borrow();
    assert_eq!(log.spawned.len(), 2);
    assert_eq!(
        log.spawned[1].initial.as_deref(),
        Some("https://a.test/page")
    );
    assert_ne!(log.spawned[1].id, id);
}

#[test]
fn failed_loads_show_the_engine_error_page_without_an_overlay() {
    let mut cx = TestAppContext::single();
    let (view, cx, log) = open(&mut cx, &["https://unreachable.test/"]);
    let id = tab_id(&log, 0);
    send(
        &log,
        id,
        EngineEvent::NavigationStarted {
            url: "https://unreachable.test/".into(),
            browser_initiated: true,
        },
        cx,
    );
    send(
        &log,
        id,
        EngineEvent::LoadFailed {
            url: "https://unreachable.test/".into(),
            error: "connection refused".into(),
        },
        cx,
    );
    // The engine commits and paints its own error document.
    send(&log, id, frame(600.0, 1), cx);
    cx.update(|_, app| {
        let page = view.read(app).active_page().cloned();
        assert!(page.is_some_and(|p| p.load_error.is_some() && !p.loading));
    });
    assert_eq!(cx.debug_bounds("page-overlay"), None);
    // The status bubble is not hidden behind an overlay either.
    send(
        &log,
        id,
        EngineEvent::HoveredLink(Some("https://unreachable.test/retry".into())),
        cx,
    );
    assert_eq!(cx.debug_bounds("page-overlay"), None);
}

/// A fallback rasterizer that reports an unsupported feature whenever it
/// is asked for a layer (standing in for the software backend's reports).
struct ReportingFallback;

impl ferrite_compositor::FallbackRasterizer for ReportingFallback {
    fn rasterize(
        &mut self,
        _items: &[ferrite_paint::DisplayItem],
        _images: &std::collections::BTreeMap<ferrite_paint::ImageKey, Arc<ImageData>>,
        _transform: &ferrite_gfx::Transform2D,
        _bounds: ferrite_gfx::Rect,
        _scale: f32,
    ) -> Option<ferrite_compositor::RasterLayer> {
        ferrite_gfx::compat::report(ferrite_gfx::CompatArea::Paint, "test: fallback layer", "");
        None
    }
}

#[test]
fn compositor_reports_reach_ferrite_compat_with_the_tab_url() {
    use ferrite_paint::{Border, BorderSide, BorderStyle, DisplayItem};
    let mut cx = TestAppContext::single();
    let compat = CompatLog::new();
    let (view, cx, log) = open_with(&mut cx, &["https://a.test/"], Some(compat.clone()));
    let id = tab_id(&log, 0);
    send(
        &log,
        id,
        EngineEvent::Committed {
            url: "https://a.test/page".into(),
            security: SecurityState::Insecure,
        },
        cx,
    );
    cx.update(|_, app| {
        if let Some(tab) = view.read(app).tabs.active() {
            tab.surface
                .borrow_mut()
                .set_fallback(Box::new(ReportingFallback));
        }
    });
    // A dashed border is drawn through a fallback layer.
    let mut list = DisplayList::new(ferrite_gfx::Size::new(1000.0, 600.0), Color::WHITE);
    let dashed = BorderSide {
        width: 4.0,
        color: Color::BLACK,
        style: BorderStyle::Dashed,
    };
    list.push(DisplayItem::Border(Border {
        rect: ferrite_gfx::Rect::new(10.0, 10.0, 200.0, 100.0),
        radii: Default::default(),
        top: dashed,
        right: dashed,
        bottom: dashed,
        left: dashed,
    }));
    send(
        &log,
        id,
        EngineEvent::Frame(Frame {
            display_list: Arc::new(list),
            damage: None,
            epoch: 1,
            scroll: Point::ZERO,
        }),
        cx,
    );
    cx.run_until_parked();
    let entries = compat.entries();
    let entry = entries
        .iter()
        .find(|e| &*e.feature == "test: fallback layer");
    assert!(
        entry.is_some_and(|e| e.document.as_deref() == Some("https://a.test/page")),
        "{entries:?}"
    );
}

#[test]
fn viewport_zoom_and_scale_factor_reach_the_engine() {
    let mut cx = TestAppContext::single();
    let (_view, cx, log) = open(&mut cx, &["a.test"]);
    let id = tab_id(&log, 0);
    let resizes = |commands: &[EngineCommand]| -> Vec<(ferrite_gfx::Size, f32)> {
        commands
            .iter()
            .filter_map(|c| match c {
                EngineCommand::Resize {
                    viewport,
                    device_pixel_ratio,
                } => Some((*viewport, *device_pixel_ratio)),
                _ => None,
            })
            .collect()
    };
    let first = resizes(&drain(&log, id));
    let Some(&(viewport, dpr)) = first.last() else {
        panic!("no Resize after the first layout");
    };
    assert!(viewport.width > 0.0 && viewport.height > 0.0);
    let scale = cx.update(|window, _| window.scale_factor());
    assert_eq!(dpr, scale);

    cx.simulate_keystrokes(&format!("{P}-="));
    cx.run_until_parked();
    let commands = drain(&log, id);
    assert!(commands.contains(&EngineCommand::SetZoom(1.1)));
    // The engine applies the zoom: Resize keeps carrying window points and
    // the screen's scale (`ferrite_engine::messages`).
    for (zoomed, zoomed_dpr) in resizes(&commands) {
        assert!((zoomed.width - viewport.width).abs() < 0.01, "{zoomed:?}");
        assert_eq!(zoomed_dpr, scale);
    }
    cx.simulate_keystrokes(&format!("{P}-0"));
    assert!(drain(&log, id).contains(&EngineCommand::SetZoom(1.0)));

    let handle = cx.update(|window, _| window.window_handle());
    cx.cx
        .simulate_window_scale_factor_change(handle, scale * 2.0);
    cx.run_until_parked();
    let after = resizes(&drain(&log, id));
    assert!(
        after.iter().any(|&(_, dpr)| dpr == scale * 2.0),
        "no Resize with the new scale factor: {after:?}"
    );
}

#[test]
fn keyboard_scrolling_and_scrolled_to() {
    let mut cx = TestAppContext::single();
    let (_view, cx, log) = open(&mut cx, &["a.test"]);
    let id = tab_id(&log, 0);
    send(&log, id, frame(5000.0, 1), cx);
    let viewport = drain(&log, id).iter().rev().find_map(|c| match c {
        EngineCommand::Resize { viewport, .. } => Some(*viewport),
        _ => None,
    });
    let Some(viewport) = viewport else {
        panic!("no viewport reported");
    };
    // The page has focus after loading; Space pages down.
    cx.simulate_keystrokes("space");
    let page = viewport.height * crate::tab_model::PAGE_SCROLL_FRACTION;
    assert!(drain(&log, id).contains(&EngineCommand::ScrollTo(Point::new(0.0, page))));
    cx.simulate_keystrokes("down");
    assert!(drain(&log, id).contains(&EngineCommand::ScrollTo(Point::new(0.0, page + 40.0))));
    cx.simulate_keystrokes("end");
    let bottom = 5000.0 - viewport.height;
    assert!(drain(&log, id).contains(&EngineCommand::ScrollTo(Point::new(0.0, bottom))));
    // The engine scrolling the page is not echoed back.
    send(
        &log,
        id,
        EngineEvent::ScrolledTo(Point::new(0.0, 100.0)),
        cx,
    );
    cx.simulate_keystrokes("up");
    let commands = drain(&log, id);
    assert!(!commands.contains(&EngineCommand::ScrollTo(Point::new(0.0, 100.0))));
    assert!(commands.contains(&EngineCommand::ScrollTo(Point::new(0.0, 60.0))));
    // Arrow keys in the address bar edit text instead of scrolling.
    cx.simulate_keystrokes(&format!("{P}-l down"));
    assert!(drain(&log, id).is_empty());
}

#[test]
fn mouse_input_is_sent_in_viewport_css_px() {
    let mut cx = TestAppContext::single();
    let (view, cx, log) = open(&mut cx, &["a.test"]);
    let id = tab_id(&log, 0);
    send(&log, id, frame(2000.0, 1), cx);
    let origin = cx.update(|_, app| view.read(app).content_bounds.get().map(|b| b.origin));
    let Some(origin) = origin else {
        panic!("content area was not laid out");
    };
    drain(&log, id);
    let at = point(origin.x + px(120.), origin.y + px(30.));
    cx.simulate_mouse_move(at, None, Modifiers::default());
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::shift());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    let expected = Point::new(120.0, 30.0);
    let commands = drain(&log, id);
    assert!(
        commands.contains(&EngineCommand::Input(InputEvent::MouseMove {
            position: expected,
            modifiers: Default::default(),
        }))
    );
    assert!(commands.iter().any(|c| matches!(
        c,
        EngineCommand::Input(InputEvent::MouseDown { position, button: PageButton::Left, modifiers, click_count: 1 })
            if *position == expected && modifiers.shift
    )));
    assert!(commands.iter().any(|c| matches!(
        c,
        EngineCommand::Input(InputEvent::MouseUp { position, button: PageButton::Left, .. })
            if *position == expected
    )));
    // At 200% zoom the same point is half as far into the page.
    cx.simulate_keystrokes(&format!("{P}-= {P}-= {P}-= {P}-= {P}-="));
    cx.run_until_parked();
    let zoom = cx.update(|_, app| view.read(app).tabs.active().map_or(1.0, |t| t.zoom));
    assert_eq!(zoom, 2.0);
    drain(&log, id);
    cx.simulate_mouse_move(point(at.x, at.y + px(1.)), None, Modifiers::default());
    let commands = drain(&log, id);
    assert!(
        commands.iter().any(|c| matches!(
            c,
            EngineCommand::Input(InputEvent::MouseMove { position, .. })
                if (position.x - 60.0).abs() < 0.01 && (position.y - 15.5).abs() < 0.01
        )),
        "{commands:?}"
    );

    // Page coordinates include the root scroll position (regression: they
    // were viewport-relative, so clicks after scrolling hit the wrong
    // element).
    cx.simulate_keystrokes(&format!("{P}-0"));
    cx.run_until_parked();
    send(
        &log,
        id,
        EngineEvent::ScrolledTo(Point::new(0.0, 700.0)),
        cx,
    );
    cx.run_until_parked();
    drain(&log, id);
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    let scrolled = Point::new(120.0, 730.0);
    let commands = drain(&log, id);
    assert!(
        commands.iter().any(|c| matches!(
            c,
            EngineCommand::Input(InputEvent::MouseDown { position, .. }) if *position == scrolled
        )),
        "{commands:?}"
    );
}

#[test]
fn wheel_events_scroll_the_root_and_reach_the_engine() {
    let mut cx = TestAppContext::single();
    let (view, cx, log) = open(&mut cx, &["a.test"]);
    let id = tab_id(&log, 0);
    send(&log, id, frame(3000.0, 1), cx);
    let origin = cx.update(|_, app| view.read(app).content_bounds.get().map(|b| b.origin));
    let Some(origin) = origin else {
        panic!("content area was not laid out");
    };
    drain(&log, id);
    let at = point(origin.x + px(50.), origin.y + px(20.));
    let wheel = |dy: f32| ScrollEvent {
        position: at,
        // GPUI: a negative delta moves the content up (scrolls down).
        delta: ScrollDelta::Pixels(point(px(0.), px(-dy))),
        ..Default::default()
    };
    cx.simulate_event(wheel(250.0));
    cx.run_until_parked();
    let commands = drain(&log, id);
    // The engine is told about the wheel (for nested scroll containers), at
    // the page position before the root scrolled, and about the new root
    // scroll position.
    assert!(
        commands.contains(&EngineCommand::Input(InputEvent::Wheel {
            position: Point::new(50.0, 20.0),
            delta: Point::new(0.0, 250.0),
            modifiers: Default::default(),
        })),
        "{commands:?}"
    );
    assert!(
        commands.contains(&EngineCommand::ScrollTo(Point::new(0.0, 250.0))),
        "{commands:?}"
    );
    cx.simulate_event(wheel(100.0));
    cx.run_until_parked();
    let commands = drain(&log, id);
    assert!(
        commands.contains(&EngineCommand::Input(InputEvent::Wheel {
            position: Point::new(50.0, 270.0),
            delta: Point::new(0.0, 100.0),
            modifiers: Default::default(),
        })),
        "{commands:?}"
    );
    assert!(commands.contains(&EngineCommand::ScrollTo(Point::new(0.0, 350.0))));
    // Wheeling up past the top clamps at 0; the engine still gets the wheel.
    cx.simulate_event(wheel(-1000.0));
    cx.run_until_parked();
    let commands = drain(&log, id);
    assert!(commands.contains(&EngineCommand::ScrollTo(Point::ZERO)));
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, EngineCommand::Input(InputEvent::Wheel { .. })))
    );
}

#[test]
fn clicking_into_the_address_bar_selects_everything() {
    let mut cx = TestAppContext::single();
    let (view, cx, _log) = open(&mut cx, &["https://example.com/a/b"]);
    let bounds = cx.update(|_, app| view.read(app).address_bar().read(app).text_bounds());
    let Some(bounds) = bounds else {
        panic!("address bar text was not painted");
    };
    let at = point(bounds.left() + px(20.), bounds.center().y);
    cx.simulate_click(at, Modifiers::default());
    assert!(bar_focused(&view, cx));
    cx.update(|_, app| {
        assert!(
            view.read(app)
                .address_bar()
                .read(app)
                .editor()
                .is_all_selected()
        );
    });
    // A second click places the caret.
    cx.simulate_click(at, Modifiers::default());
    cx.update(|_, app| {
        let editor = view.read(app).address_bar().read(app).editor().clone();
        assert!(!editor.has_selection());
    });
}

#[test]
fn tab_clicks_activate_middle_click_closes_and_the_last_tab_closes_the_window() {
    let mut cx = TestAppContext::single();
    let (view, cx, log) = open(&mut cx, &["a.test", "b.test"]);
    let left = if cfg!(target_os = "macos") { 78. } else { 8. };
    let width = cx.update(|window, _| {
        let available = f32::from(window.viewport_size().width) - left - 8.0 - 34.0;
        super::tab_width(available, 2)
    });
    let second = point(px(left + width + 30.), px(24.));
    cx.simulate_click(second, Modifiers::default());
    assert_eq!(active(&view, cx), Some(1));
    let first = point(px(left + 30.), px(24.));
    cx.simulate_mouse_down(first, MouseButton::Middle, Modifiers::default());
    cx.simulate_mouse_up(first, MouseButton::Middle, Modifiers::default());
    assert_eq!(tab_count(&view, cx), 1);
    assert_eq!(log.borrow().dropped, vec![tab_id(&log, 0)]);
    assert_eq!(active(&view, cx), Some(0));
    assert_eq!(bar_text(&view, cx), "b.test");
    cx.simulate_keystrokes(&format!("{P}-w"));
    assert!(cx.cx.windows().is_empty());
    assert_eq!(log.borrow().dropped.len(), 2);
}

#[test]
fn favicons_cursors_and_status_follow_the_engine() {
    let mut cx = TestAppContext::single();
    let compat = CompatLog::new();
    let (view, cx, log) = open_with(&mut cx, &["https://a.test/"], Some(compat.clone()));
    let id = tab_id(&log, 0);
    let icon = ImageData::new(32, 32, vec![200; 32 * 32 * 4]).map(Arc::new);
    send(&log, id, EngineEvent::Favicon(icon), cx);
    let has_favicon = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            view.read(app)
                .tabs
                .active()
                .is_some_and(|t| t.favicon.is_some())
        })
    };
    assert!(has_favicon(cx));
    // A favicon whose data is inconsistent is dropped, not drawn.
    let bad = Arc::new(ImageData {
        width: 64,
        height: 64,
        rgba: vec![0; 3],
    });
    send(&log, id, EngineEvent::Favicon(Some(bad)), cx);
    assert!(!has_favicon(cx));

    send(
        &log,
        id,
        EngineEvent::HoveredLink(Some("https://a.test/next".into())),
        cx,
    );
    cx.update(|_, app| {
        let link = view
            .read(app)
            .active_page()
            .and_then(|p| p.hovered_link.clone());
        assert_eq!(link.as_deref(), Some("https://a.test/next"));
    });
    // GPUI has no wait cursor: the fallback is recorded for ferrite://compat.
    send(
        &log,
        id,
        EngineEvent::CursorChanged(ferrite_engine::messages::CursorKind::Wait),
        cx,
    );
    let entries = compat.entries();
    assert!(
        entries.iter().any(|e| &*e.feature == "cursor: wait"),
        "{entries:?}"
    );
}
