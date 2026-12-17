//! The browser window: tab strip, toolbar (history buttons, reload/stop,
//! address bar, zoom badge, load progress) and the content area, which hosts
//! the compositor's [`DisplayListElement`] for the active tab.
//!
//! Each tab owns an engine ([`TabEngine`], normally a
//! `ferrite_engine::TabHandle` from [`EngineFactory::spawn`]) and a
//! [`SurfaceState`]. Engine events arrive through the window's
//! [`ChannelSink`] and are applied by a foreground task in batches
//! ([`crate::engine_bridge`]), so neither side ever blocks the other.
//! Closing a tab drops its engine handle, which tells the engine thread to
//! shut down without joining it. A tab whose engine crashed drops it at
//! once (so that an engine in its own process can end), and closing the
//! window drops all of them.
//!
//! A page that stops answering ([`EngineEvent::Unresponsive`]) gets a bar
//! above the page (in the layout, so it never covers the page's top) with
//! Wait ([`WaitForPage`]) and Close page ([`ClosePage`]). Close page kills
//! the engine ([`TabEngine::kill`]) and shows the crash overlay; navigating
//! or reloading an unresponsive tab kills it and starts a new engine, as for
//! a crashed one. The bar's text is fixed: nothing the page says is shown in
//! it.
//!
//! Coordinates sent to the engine follow `ferrite_engine::messages`: input
//! events are in page coordinates (CSS px from the canvas origin), i.e.
//! `(window point − content origin) / zoom + root scroll position`. Root
//! scrolling by wheel and trackpad stays UI-side in the
//! `DisplayListElement`; the window reports the resulting root scroll
//! position with `EngineCommand::ScrollTo`, and forwards every wheel event
//! as `InputEvent::Wheel` so the engine can scroll nested scroll
//! containers.
//!
//! Animation frames (`requestAnimationFrame`) are paced by GPUI: when the
//! active tab's engine sends `EngineEvent::AnimationFrameRequested`, the
//! window registers one `on_next_frame` callback, which sends that tab one
//! `EngineCommand::AnimationFrame` (see `ferrite_engine::messages`). Hidden
//! tabs keep their request until they are shown again.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrite_compositor::CompositeStats;
use ferrite_compositor::gpui_backend::{
    DisplayListElement, GpuiTextSystem, SurfaceState, WheelInput,
};
use ferrite_engine::messages::{CursorKind, Modifiers as PageModifiers, MouseButton as PageButton};
use ferrite_engine::{EngineCommand, EngineEvent, InputEvent, TabId};
use ferrite_gfx::compat::{CompatArea, report};
use ferrite_gfx::{Color, CompatLog, ImageData};
use ferrite_paint::DisplayList;
use gpui::{
    AnyElement, App, AppContext, Bounds, Context, CursorStyle, ElementId, Entity, FocusHandle,
    Focusable, InteractiveElement, IntoElement, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, NavigationDirection, ParentElement, Pixels, Render, RenderImage,
    SharedString, Size, StatefulInteractiveElement, Styled, Subscription, Task,
    TimedTransformation, TitlebarOptions, Transformation, Window, WindowBounds, WindowHandle,
    WindowOptions, canvas, div, img, point, prelude::FluentBuilder, px, relative, size, svg,
};

use crate::actions::{
    Back, CONTENT_CONTEXT, ClosePage, CloseTab, CloseWindow, FocusAddressBar, Forward, HardReload,
    KEY_CONTEXT, NewTab, NextTab, PreviousTab, Reload, ScrollLineDown, ScrollLineLeft,
    ScrollLineRight, ScrollLineUp, ScrollPageDown, ScrollPageUp, ScrollToBottom, ScrollToTop,
    SelectLastTab, SelectTab1, SelectTab2, SelectTab3, SelectTab4, SelectTab5, SelectTab6,
    SelectTab7, SelectTab8, Stop, WaitForPage, ZoomIn, ZoomOut, ZoomReset,
};
use crate::address_bar::{AddressBar, AddressBarEvent};
use crate::assets::icon;
use crate::engine_bridge::{
    ChannelSink, EngineFactory, SpawnRequest, TabEngine, event_channel, next_tab_id,
};
use crate::favicon::favicon_bgra;
use crate::frame_stats::{FrameStats, FrameSummary};
use crate::line_editor::LineEditor;
use crate::tab_model::{
    Changes, PageState, ScrollKey, TabList, keyboard_scroll, zoom_in, zoom_out,
};
use crate::theme::{Theme, metrics};

/// Options for [`open_browser_window`].
pub struct BrowserWindowOptions {
    /// The GPUI-backed text system (shared with the engines).
    pub text_system: Arc<GpuiTextSystem>,
    /// Starts each tab's engine.
    pub engine: Rc<dyn EngineFactory>,
    /// Address-bar input for each tab to open, in order (the first one is
    /// activated). Empty opens one blank tab with the address bar focused.
    pub urls: Vec<String>,
    /// Initial window content size (logical px).
    pub size: Size<Pixels>,
    /// Where the chrome records unsupported page requests (e.g. cursors
    /// GPUI has no equivalent for).
    pub compat: Option<CompatLog>,
}

/// A tab's favicon, converted for GPUI once.
struct Favicon {
    source: Arc<ImageData>,
    image: Arc<RenderImage>,
}

struct Tab {
    /// The engine's id (a new one after a crashed tab is restarted).
    id: TabId,
    page: PageState,
    engine: Option<Box<dyn TabEngine>>,
    surface: Rc<RefCell<SurfaceState>>,
    zoom: f32,
    /// Last viewport (CSS px) reported to the engine.
    viewport: Option<ferrite_gfx::Size>,
    /// Last root scroll position sent to (or received from) the engine.
    sent_scroll: ferrite_gfx::Point,
    /// Address-bar edit stashed while the tab is in the background.
    edit: Option<LineEditor>,
    /// Whether the address bar had focus when the tab was last active.
    address_focused: bool,
    favicon: Option<Favicon>,
    /// Mouse button pressed in the content area (for a release outside it).
    pressed: Option<PageButton>,
}

/// End a tab's engine: `kill` it first (an engine that does not answer),
/// then drop it. Both are quick; neither waits for the engine.
fn end_engine(engine: Option<Box<dyn TabEngine>>, kill: bool) {
    if let Some(engine) = engine {
        if kill {
            engine.kill();
        }
        drop(engine);
    }
}

/// The browser window's root view.
pub struct BrowserWindow {
    theme: Theme,
    focus: FocusHandle,
    content_focus: FocusHandle,
    address_bar: Entity<AddressBar>,
    tabs: TabList<Tab>,
    engine: Rc<dyn EngineFactory>,
    sink: Arc<ChannelSink>,
    text_system: Arc<GpuiTextSystem>,
    compat: Option<CompatLog>,
    /// Shown for tabs that have not produced a frame yet.
    blank: Arc<DisplayList>,
    /// Window scale factor last sent to the engines.
    scale_factor: f32,
    /// Bounds of the content area (the `DisplayListElement`) last frame.
    content_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    window_title: String,
    /// Set by a mouse down on the tab strip background; the next mouse move
    /// starts a native window drag (macOS, where the strip is the titlebar).
    drag_pending: bool,
    frame_stats: Rc<RefCell<FrameStats>>,
    /// When the last batch of engine events was applied.
    last_engine_event: Instant,
    /// Where the pointer is over the content area (window coordinates),
    /// with the modifiers of its last move; `None` while it is elsewhere.
    pointer: Option<(gpui::Point<Pixels>, Modifiers)>,
    renders: u64,
    /// Favicon textures to drop from GPUI's atlas once no frame shows them.
    retired_images: Vec<(u64, Arc<RenderImage>)>,
    /// A GPUI next-frame callback that answers the active tab's animation
    /// frame request is registered ([`BrowserWindow::schedule_animation_frame`]).
    animation_frame_scheduled: bool,
    _events: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// Open a browser window (see [`BrowserWindowOptions`]).
pub fn open_browser_window(
    cx: &mut App,
    options: BrowserWindowOptions,
) -> anyhow::Result<WindowHandle<BrowserWindow>> {
    let bounds = Bounds::centered(None, options.size, cx);
    let mac = cfg!(target_os = "macos");
    let window_options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("Ferrite".into()),
            // On macOS the tab strip is the titlebar (traffic lights sit in
            // it). Elsewhere the native titlebar stays.
            appears_transparent: mac,
            traffic_light_position: mac.then(|| point(px(14.), px(13.))),
        }),
        app_id: Some("dev.ferrite.Ferrite".to_owned()),
        window_min_size: Some(size(px(480.), px(320.))),
        ..Default::default()
    };
    let handle = cx.open_window(window_options, move |window, cx| {
        cx.new(|cx| BrowserWindow::new(options, window, cx))
    })?;
    handle.update(cx, |_, _, cx| cx.activate(true))?;
    Ok(handle)
}

/// GPUI cursor for a page cursor. GPUI has no wait, progress, help or move
/// cursors; those fall back to the closest one and are recorded as compat
/// entries.
pub fn cursor_style(cursor: CursorKind) -> (CursorStyle, Option<&'static str>) {
    match cursor {
        CursorKind::Default => (CursorStyle::Arrow, None),
        CursorKind::Pointer => (CursorStyle::PointingHand, None),
        CursorKind::Text => (CursorStyle::IBeam, None),
        CursorKind::Crosshair => (CursorStyle::Crosshair, None),
        CursorKind::NotAllowed => (CursorStyle::OperationNotAllowed, None),
        CursorKind::ResizeEw => (CursorStyle::ResizeLeftRight, None),
        CursorKind::ResizeNs => (CursorStyle::ResizeUpDown, None),
        CursorKind::Grab => (CursorStyle::OpenHand, None),
        CursorKind::Grabbing => (CursorStyle::ClosedHand, None),
        CursorKind::Move => (CursorStyle::OpenHand, Some("cursor: move")),
        CursorKind::Wait => (CursorStyle::Arrow, Some("cursor: wait")),
        CursorKind::Progress => (CursorStyle::Arrow, Some("cursor: progress")),
        CursorKind::Help => (CursorStyle::Arrow, Some("cursor: help")),
    }
}

/// Page modifiers from GPUI's.
pub fn page_modifiers(m: &Modifiers) -> PageModifiers {
    PageModifiers {
        shift: m.shift,
        control: m.control,
        alt: m.alt,
        platform: m.platform,
    }
}

/// Page mouse button from GPUI's.
pub fn page_button(button: MouseButton) -> PageButton {
    match button {
        MouseButton::Left => PageButton::Left,
        MouseButton::Right => PageButton::Right,
        MouseButton::Middle => PageButton::Middle,
        MouseButton::Navigate(NavigationDirection::Back) => PageButton::Back,
        MouseButton::Navigate(NavigationDirection::Forward) => PageButton::Forward,
    }
}

/// A window point in page coordinates: CSS px from the canvas origin, for a
/// page scrolled to `scroll` (see the module docs). `None` for non-finite
/// results.
pub fn page_point(
    position: gpui::Point<Pixels>,
    content_origin: gpui::Point<Pixels>,
    zoom: f32,
    scroll: ferrite_gfx::Point,
) -> Option<ferrite_gfx::Point> {
    let zoom = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    };
    let x = f32::from(position.x - content_origin.x) / zoom + scroll.x;
    let y = f32::from(position.y - content_origin.y) / zoom + scroll.y;
    (x.is_finite() && y.is_finite()).then(|| ferrite_gfx::Point::new(x, y))
}

/// The `Resize` command for a content area showing `viewport` CSS px at
/// page zoom `zoom` on a screen with `scale` device px per window point.
/// Following `ferrite_engine::messages`, the engine gets the viewport in
/// window points (CSS px at 100% zoom) and the screen's scale, and applies
/// the zoom itself (it was told with `SetZoom`).
pub fn resize_command(viewport: ferrite_gfx::Size, zoom: f32, scale: f32) -> EngineCommand {
    let zoom = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    };
    EngineCommand::Resize {
        viewport: ferrite_gfx::Size::new(viewport.width * zoom, viewport.height * zoom),
        device_pixel_ratio: scale,
    }
}

/// Tab width for `count` tabs in `available` logical px.
pub fn tab_width(available: f32, count: usize) -> f32 {
    let min = f32::from(metrics::tab_min_width());
    let max = f32::from(metrics::tab_max_width());
    if count == 0 || !available.is_finite() {
        return max;
    }
    (available / count as f32).clamp(min, max)
}

fn render_image(width: u32, height: u32, bgra: Vec<u8>) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

impl BrowserWindow {
    fn new(options: BrowserWindowOptions, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let theme = Theme::dark();
        let address_bar = cx.new(|cx| AddressBar::new(theme, window, cx));
        let (sink, mut receiver) = event_channel();
        let events = cx.spawn_in(window, async move |this, cx| {
            while let Some(batch) = receiver.next_batch().await {
                let applied = this.update_in(cx, |this, window, cx| {
                    this.apply_engine_events(batch, window, cx);
                });
                if applied.is_err() {
                    break;
                }
            }
        });
        let address_events = cx.subscribe_in(
            &address_bar,
            window,
            |this: &mut Self, _bar, event: &AddressBarEvent, window, cx| match event {
                AddressBarEvent::Submit(input) => this.navigate(input.clone(), window, cx),
                AddressBarEvent::Dismiss => {
                    window.focus(&this.content_focus, cx);
                    cx.notify();
                }
            },
        );
        // However the window goes (the close button too), every engine ends.
        let released = cx.on_release(|this: &mut Self, _| this.release_engines());
        let mut this = Self {
            theme,
            focus: cx.focus_handle(),
            content_focus: cx.focus_handle(),
            address_bar,
            tabs: TabList::new(),
            engine: options.engine,
            sink,
            text_system: options.text_system,
            compat: options.compat,
            blank: Arc::new(DisplayList::new(
                ferrite_gfx::Size::new(0.0, 0.0),
                Color::WHITE,
            )),
            scale_factor: window.scale_factor(),
            content_bounds: Rc::new(Cell::new(None)),
            window_title: String::new(),
            drag_pending: false,
            frame_stats: Rc::new(RefCell::new(FrameStats::default())),
            last_engine_event: Instant::now(),
            pointer: None,
            renders: 0,
            retired_images: Vec::new(),
            animation_frame_scheduled: false,
            _events: events,
            _subscriptions: vec![address_events, released],
        };
        if options.urls.is_empty() {
            this.open_tab(None, true, window, cx);
        } else {
            for (i, url) in options.urls.into_iter().enumerate() {
                this.open_tab(Some(url), i == 0, window, cx);
            }
        }
        this
    }

    // --- queries (also used by `ferrite --capture`) -------------------------

    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    pub fn active_tab_index(&self) -> Option<usize> {
        self.tabs.active_index()
    }

    /// The active tab's page state.
    pub fn active_page(&self) -> Option<&PageState> {
        self.tabs.active().map(|t| &t.page)
    }

    /// Whether every tab has painted a frame and none is loading.
    pub fn is_settled(&self) -> bool {
        self.tabs
            .iter()
            .all(|t| t.page.crashed.is_some() || (t.page.display_list.is_some() && !t.page.loading))
    }

    /// [`Self::is_settled`], and every live tab has painted a frame since its
    /// load ended (the engine paints on its own schedule, so the frame that
    /// shows a finished load arrives after `LoadFinished`).
    pub fn is_painted_after_load(&self) -> bool {
        self.is_settled()
            && self
                .tabs
                .iter()
                .all(|t| t.page.crashed.is_some() || t.page.frame_after_load)
    }

    /// Time since the last engine event arrived.
    pub fn engine_idle_for(&self) -> Duration {
        self.last_engine_event.elapsed()
    }

    pub fn frame_summary(&self) -> FrameSummary {
        self.frame_stats.borrow().summary()
    }

    /// Build time of the most recent frame.
    pub fn last_frame_time(&self) -> Option<Duration> {
        self.frame_stats.borrow().last()
    }

    /// Start frame-time statistics afresh (e.g. once loading settled).
    pub fn reset_frame_stats(&mut self) {
        *self.frame_stats.borrow_mut() = FrameStats::default();
    }

    pub fn address_bar(&self) -> &Entity<AddressBar> {
        &self.address_bar
    }

    /// Compositing statistics of the active tab's last frame.
    pub fn active_composite_stats(&self) -> Option<CompositeStats> {
        let tab = self.tabs.active()?;
        tab.surface.try_borrow().ok().map(|s| s.last_stats())
    }

    /// Scroll the active tab's page down by `dy` CSS px (up when negative),
    /// back to the top once the bottom was reached (`ferrite --capture
    /// --scroll-by`, scrolling benchmarks).
    pub fn scroll_active_by(&mut self, dy: f32, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.active() else {
            return;
        };
        let (Some(viewport), Some(list)) = (tab.viewport, tab.page.display_list.as_ref()) else {
            return;
        };
        let max = (list.canvas_size.height - viewport.height).max(0.0);
        let Ok(mut surface) = tab.surface.try_borrow_mut() else {
            return;
        };
        let current = surface.scroll_position();
        let y = if dy > 0.0 && current.y >= max - 0.5 {
            0.0
        } else {
            (current.y + dy).clamp(0.0, max)
        };
        if y.is_finite() {
            surface.set_scroll_position(ferrite_gfx::Point::new(current.x, y));
        }
        cx.notify();
    }

    // --- tabs -----------------------------------------------------------

    /// The viewport (window points) a new tab starts with: the content area
    /// if it was laid out, else an estimate from the window size.
    fn current_viewport(&self, window: &Window) -> ferrite_gfx::Size {
        let (width, height) = match self.content_bounds.get() {
            Some(b) => (f32::from(b.size.width), f32::from(b.size.height)),
            None => {
                let v = window.viewport_size();
                let chrome = metrics::tab_strip_height() + metrics::toolbar_height();
                (f32::from(v.width), f32::from(v.height - chrome))
            }
        };
        ferrite_gfx::Size::new(width.max(1.0), height.max(1.0))
    }

    /// Start an engine for tab `id` (at 100% zoom; a zoomed tab is sent
    /// `SetZoom` next).
    fn spawn_engine(
        &self,
        id: TabId,
        initial: Option<String>,
        window: &Window,
    ) -> Result<Box<dyn TabEngine>, String> {
        let request = SpawnRequest {
            id,
            initial,
            viewport: self.current_viewport(window),
            device_pixel_ratio: window.scale_factor(),
        };
        let sink: Arc<dyn ferrite_engine::EventSink> = self.sink.clone();
        self.engine.spawn(request, sink).map_err(|err| {
            tracing::error!("cannot start a tab: {err}");
            format!("The tab could not be started: {err}")
        })
    }

    /// Open a tab at the end of the strip (loading `initial`, or blank),
    /// making it active if `activate` (the first tab always is). Returns its
    /// index.
    fn open_tab(
        &mut self,
        initial: Option<String>,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let id = next_tab_id();
        let mut page = PageState::new(initial.as_deref().unwrap_or(""));
        let engine = match self.spawn_engine(id, initial.clone(), window) {
            Ok(engine) => Some(engine),
            Err(reason) => {
                page.crashed = Some(reason);
                None
            }
        };
        let mut surface = SurfaceState::new(self.text_system.clone());
        surface.set_compat_scope(self.compat_scope(&page.url));
        let tab = Tab {
            id,
            page,
            engine,
            surface: surface.shared(),
            zoom: 1.0,
            viewport: None,
            sent_scroll: ferrite_gfx::Point::ZERO,
            edit: None,
            address_focused: initial.is_none(),
            favicon: None,
            pressed: None,
        };
        let index = self.tabs.push(tab);
        if activate {
            if self.tabs.len() == 1 {
                self.show_active(index, window, cx);
            } else {
                self.activate(index, window, cx);
            }
        } else if self.tabs.active_index() != Some(index) {
            // Background tabs throttle timers and rendering.
            self.send(index, EngineCommand::SetVisible(false));
        }
        cx.notify();
        index
    }

    /// Restart a crashed, unresponsive (or never started) tab's engine on
    /// its URL.
    fn restart_tab(
        &mut self,
        index: usize,
        input: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        let input = input.or_else(|| (!tab.page.url.is_empty()).then(|| tab.page.url.clone()));
        let old_id = tab.id;
        // An engine still here does not answer: it ends before its
        // replacement starts, and nothing it sends reaches the new one (the
        // new tab has a new id).
        end_engine(tab.engine.take(), true);
        let id = next_tab_id();
        // The engine starts at 100%; `SetZoom` below restores the tab's zoom
        // (the engine applies it to the viewport and device pixel ratio).
        let engine = self.spawn_engine(id, input.clone(), window);
        self.sink.forget(old_id);
        let active = self.tabs.active_index() == Some(index);
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        tab.id = id;
        tab.page = PageState::new(input.as_deref().unwrap_or(""));
        let scope = self
            .compat
            .clone()
            .map(|log| (log, input.as_deref().map(Arc::from)));
        if let Ok(mut surface) = tab.surface.try_borrow_mut() {
            surface.set_compat_scope(scope);
        }
        tab.sent_scroll = ferrite_gfx::Point::ZERO;
        tab.viewport = None;
        tab.pressed = None;
        if let Ok(mut surface) = tab.surface.try_borrow_mut() {
            surface.set_scroll_position(ferrite_gfx::Point::ZERO);
        }
        match engine {
            Ok(engine) => {
                if (tab.zoom - 1.0).abs() > f32::EPSILON {
                    engine.send(EngineCommand::SetZoom(tab.zoom));
                }
                tab.engine = Some(engine);
            }
            Err(reason) => {
                tab.engine = None;
                tab.page.crashed = Some(reason);
            }
        }
        if let Some(old) = tab.favicon.take() {
            self.retired_images.push((self.renders, old.image));
        }
        if active {
            self.update_address_bar(cx);
        }
        cx.notify();
    }

    /// Make tab `index` active: stash the old tab's address-bar state, hide
    /// it, show the new one.
    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.tabs.active_index();
        if previous == Some(index) || self.tabs.get(index).is_none() {
            return;
        }
        if let Some(prev) = previous {
            let edit = self.address_bar.update(cx, |bar, _| bar.take_edit());
            let focused = self.address_bar.read(cx).is_focused(window);
            if let Some(tab) = self.tabs.get_mut(prev) {
                tab.edit = edit;
                tab.address_focused = focused;
                tab.pressed = None;
            }
            self.send(prev, EngineCommand::SetVisible(false));
        }
        self.tabs.activate(index);
        self.show_active(index, window, cx);
    }

    /// Bring the (already active) tab `index` on screen.
    fn show_active(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.send(index, EngineCommand::SetVisible(true));
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        let edit = tab.edit.take();
        let focus_bar = tab.address_focused || edit.is_some();
        let (url, security) = (tab.page.url.clone(), tab.page.security.clone());
        self.address_bar
            .update(cx, |bar, cx| bar.show_tab(&url, security, edit, cx));
        if focus_bar {
            self.address_bar
                .update(cx, |bar, cx| bar.focus_and_select_all(window, cx));
        } else {
            window.focus(&self.content_focus, cx);
        }
        // A request made while the tab was hidden is answered now.
        self.schedule_animation_frame(window, cx);
        cx.notify();
    }

    fn close_tab_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let was_active = self.tabs.active_index() == Some(index);
        let Some(tab) = self.tabs.remove(index) else {
            return;
        };
        if let Ok(mut surface) = tab.surface.try_borrow_mut() {
            surface.release(window);
        }
        self.sink.forget(tab.id);
        if let Some(favicon) = tab.favicon {
            self.retired_images.push((self.renders, favicon.image));
        }
        // Dropping the engine handle shuts the tab down without joining its
        // thread (a hung tab must not freeze the browser); one that does not
        // answer is killed.
        end_engine(tab.engine, tab.page.unresponsive);
        if self.tabs.is_empty() {
            window.remove_window();
            return;
        }
        if was_active && let Some(active) = self.tabs.active_index() {
            self.show_active(active, window, cx);
        }
        cx.notify();
    }

    /// The compat scope a tab's surface composites in: the window's log,
    /// tagged with the tab's URL.
    fn compat_scope(&self, url: &str) -> Option<(CompatLog, Option<Arc<str>>)> {
        let document = (!url.is_empty()).then(|| Arc::from(url));
        self.compat.clone().map(|log| (log, document))
    }

    fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.position(|t| t.id == id)
    }

    /// Send a command to tab `index`'s engine. An engine that is gone is
    /// reported as a crash.
    fn send(&mut self, index: usize, command: EngineCommand) {
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        let Some(engine) = &tab.engine else {
            return;
        };
        if !engine.send(command) {
            tab.engine = None;
            tab.page.apply(EngineEvent::Crashed {
                reason: "The tab's engine stopped unexpectedly.".to_owned(),
            });
        }
    }

    fn send_active(&mut self, command: EngineCommand) {
        if let Some(index) = self.tabs.active_index() {
            self.send(index, command);
        }
    }

    fn update_address_bar(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.active() else {
            return;
        };
        let (url, security) = (tab.page.url.clone(), tab.page.security.clone());
        self.address_bar
            .update(cx, |bar, cx| bar.set_url(&url, security, cx));
    }

    // --- engine events --------------------------------------------------

    fn apply_engine_events(
        &mut self,
        batch: Vec<(TabId, EngineEvent)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.last_engine_event = Instant::now();
        let active = self.tabs.active().map(|t| t.id);
        let mut notify = false;
        let mut address_bar = false;
        for (id, event) in batch {
            let Some(index) = self.index_of(id) else {
                continue;
            };
            let is_active = Some(id) == active;
            let changes = self.apply_to_tab(index, event);
            notify |= changes.chrome || changes.title || (is_active && changes.any());
            address_bar |= is_active && (changes.url || changes.committed);
            if is_active && changes.scroll_to.is_some() {
                self.hover_after_scroll();
            }
        }
        if address_bar {
            self.update_address_bar(cx);
        }
        self.schedule_animation_frame(window, cx);
        if notify {
            cx.notify();
        }
    }

    /// If the active tab's engine is waiting for an animation frame, have
    /// GPUI call [`BrowserWindow::animation_frame`] at the window's next
    /// frame (at most one such callback is registered at a time, so
    /// requests coalesce). Background tabs are not ticked.
    fn schedule_animation_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.animation_frame_scheduled {
            return;
        }
        let waiting = self
            .tabs
            .active()
            .is_some_and(|t| t.page.animation_frame_requested);
        if waiting {
            self.animation_frame_scheduled = true;
            cx.on_next_frame(window, |this, _window, cx| this.animation_frame(cx));
        }
    }

    /// GPUI's next-frame callback: answer the active tab's animation frame
    /// request with exactly one `EngineCommand::AnimationFrame`.
    fn animation_frame(&mut self, cx: &mut Context<Self>) {
        self.animation_frame_scheduled = false;
        let Some(index) = self.tabs.active_index() else {
            return;
        };
        let requested = self
            .tabs
            .get_mut(index)
            .is_some_and(|t| t.page.take_animation_frame_request());
        if requested {
            self.send(index, EngineCommand::AnimationFrame);
            if self.tabs.get(index).is_some_and(|t| t.engine.is_none()) {
                // The engine was gone: `send` showed the crash overlay.
                cx.notify();
            }
        }
    }

    fn apply_to_tab(&mut self, index: usize, event: EngineEvent) -> Changes {
        let renders = self.renders;
        let Some(tab) = self.tabs.get_mut(index) else {
            return Changes::default();
        };
        let changes = tab.page.apply(event);
        if changes.url || changes.committed {
            let scope = self
                .compat
                .clone()
                .map(|log| (log, Some(Arc::from(tab.page.url.as_str()))));
            if let Ok(mut surface) = tab.surface.try_borrow_mut() {
                surface.set_compat_scope(scope);
            }
        }
        if changes.committed {
            // A new document starts at the top unless the engine scrolls it
            // (history restoration, fragments) with `ScrolledTo`.
            tab.sent_scroll = ferrite_gfx::Point::ZERO;
            if let Ok(mut surface) = tab.surface.try_borrow_mut() {
                surface.set_scroll_position(ferrite_gfx::Point::ZERO);
            }
        }
        if let Some(scroll) = changes.scroll_to {
            tab.sent_scroll = scroll;
            if let Ok(mut surface) = tab.surface.try_borrow_mut() {
                surface.set_scroll_position(scroll);
            }
        }
        if changes.crashed {
            // Drop the engine now: an engine in its own process ends with it.
            tab.engine = None;
            tab.pressed = None;
        }
        if changes.favicon {
            let current = tab.page.favicon.clone();
            let unchanged = match (&tab.favicon, &current) {
                (Some(old), Some(new)) => Arc::ptr_eq(&old.source, new),
                (None, None) => true,
                _ => false,
            };
            if !unchanged {
                if let Some(old) = tab.favicon.take() {
                    self.retired_images.push((renders, old.image));
                }
                tab.favicon = current.and_then(|source| {
                    let (w, h, bgra) = favicon_bgra(&source)?;
                    Some(Favicon {
                        image: render_image(w, h, bgra)?,
                        source,
                    })
                });
            }
        }
        if changes.chrome {
            let (_, unsupported) = cursor_style(tab.page.cursor);
            if let (Some(feature), Some(log)) = (unsupported, &self.compat) {
                let url: Arc<str> = Arc::from(tab.page.url.as_str());
                log.scope(Some(url), || {
                    report(
                        CompatArea::Other,
                        feature,
                        "GPUI has no matching platform cursor; a fallback cursor is shown",
                    );
                });
            }
        }
        changes
    }

    /// The content area's viewport changed (`viewport` in CSS px at the
    /// tab's zoom); tell the engine.
    fn viewport_resized(&mut self, id: TabId, viewport: ferrite_gfx::Size, scale: f32) {
        let Some(index) = self.index_of(id) else {
            return;
        };
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        tab.viewport = Some(viewport);
        let command = resize_command(viewport, tab.zoom, scale);
        self.send(index, command);
    }

    /// Per-frame bookkeeping: propagate scale factor changes, report
    /// UI-side scrolling, keep the window title in sync.
    fn sync(&mut self, window: &mut Window) {
        let scale = window.scale_factor();
        if scale.is_finite() && scale != self.scale_factor {
            self.scale_factor = scale;
            for index in 0..self.tabs.len() {
                let Some(tab) = self.tabs.get(index) else {
                    continue;
                };
                if let Some(viewport) = tab.viewport {
                    let command = resize_command(viewport, tab.zoom, scale);
                    self.send(index, command);
                }
            }
        }
        if let Some(index) = self.tabs.active_index()
            && let Some(tab) = self.tabs.get_mut(index)
        {
            let scroll = tab
                .surface
                .try_borrow()
                .map(|s| s.scroll_position())
                .unwrap_or(tab.sent_scroll);
            if scroll != tab.sent_scroll {
                tab.sent_scroll = scroll;
                self.send(index, EngineCommand::ScrollTo(scroll));
                self.hover_after_scroll();
            }
        }
        let title = self
            .tabs
            .active()
            .map(|t| t.page.display_title().to_owned())
            .unwrap_or_else(|| "Ferrite".to_owned());
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }
        // Favicon textures retired two renders ago are no longer on screen.
        let renders = self.renders;
        let mut keep = Vec::new();
        for (when, image) in std::mem::take(&mut self.retired_images) {
            if when + 2 <= renders {
                let _ = window.drop_image(image);
            } else {
                keep.push((when, image));
            }
        }
        self.retired_images = keep;
    }

    // --- navigation actions ---------------------------------------------

    fn navigate(&mut self, input: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.active_index() else {
            return;
        };
        let has_engine = self
            .tabs
            .get(index)
            .is_some_and(|t| t.engine.is_some() && !t.page.unresponsive);
        if has_engine {
            self.send(index, EngineCommand::Navigate { input });
        } else {
            self.restart_tab(index, Some(input), window, cx);
        }
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.address_focused = false;
        }
        window.focus(&self.content_focus, cx);
        cx.notify();
    }

    fn back(&mut self, _: &Back, _w: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.active().is_some_and(|t| t.page.can_go_back) {
            self.send_active(EngineCommand::GoBack);
            cx.notify();
        }
    }

    fn forward(&mut self, _: &Forward, _w: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.active().is_some_and(|t| t.page.can_go_forward) {
            self.send_active(EngineCommand::GoForward);
            cx.notify();
        }
    }

    fn reload_active(&mut self, bypass_cache: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.active_index() else {
            return;
        };
        let needs_restart = self
            .tabs
            .get(index)
            .is_some_and(|t| t.engine.is_none() || t.page.crashed.is_some() || t.page.unresponsive);
        if needs_restart {
            self.restart_tab(index, None, window, cx);
        } else {
            self.send(index, EngineCommand::Reload { bypass_cache });
        }
        cx.notify();
    }

    fn reload(&mut self, _: &Reload, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_active(false, window, cx);
    }

    fn hard_reload(&mut self, _: &HardReload, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_active(true, window, cx);
    }

    fn stop(&mut self, _: &Stop, _w: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.active().is_some_and(|t| t.page.loading) {
            self.send_active(EngineCommand::Stop);
            cx.notify();
        }
    }

    fn focus_address_bar(
        &mut self,
        _: &FocusAddressBar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.address_bar
            .update(cx, |bar, cx| bar.focus_and_select_all(window, cx));
        cx.notify();
    }

    fn new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        self.open_tab(None, true, window, cx);
    }

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tabs.active_index() {
            self.close_tab_at(index, window, cx);
        }
    }

    fn close_window(&mut self, _: &CloseWindow, window: &mut Window, _cx: &mut Context<Self>) {
        self.release_engines();
        window.remove_window();
    }

    /// End every tab's engine (the window is going away).
    fn release_engines(&mut self) {
        for tab in self.tabs.iter_mut() {
            end_engine(tab.engine.take(), tab.page.unresponsive);
        }
    }

    /// Wait: hide the bar of the active tab until its next `Unresponsive`.
    fn wait_for_page(&mut self, _: &WaitForPage, _w: &mut Window, cx: &mut Context<Self>) {
        if self
            .tabs
            .active_mut()
            .is_some_and(|t| t.page.wait_for_page())
        {
            cx.notify();
        }
    }

    /// Close page: kill the active tab's unresponsive engine and show the
    /// crash overlay. The tab gets a new id, so that whatever the dead
    /// engine still had in flight (a `Crashed` with another reason, frames)
    /// finds no tab.
    fn close_page(&mut self, _: &ClosePage, _w: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.active_mut() else {
            return;
        };
        if !tab.page.close_unresponsive() {
            return;
        }
        end_engine(tab.engine.take(), true);
        tab.pressed = None;
        let old = std::mem::replace(&mut tab.id, next_tab_id());
        self.sink.forget(old);
        cx.notify();
    }

    fn switch_to(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(index, window, cx);
    }

    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(active) = self.tabs.active_index()
            && self.tabs.len() > 1
        {
            self.switch_to((active + 1) % self.tabs.len(), window, cx);
        }
    }

    fn previous_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(active) = self.tabs.active_index()
            && self.tabs.len() > 1
        {
            let n = self.tabs.len();
            self.switch_to((active + n - 1) % n, window, cx);
        }
    }

    fn select_number(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        if (1..=self.tabs.len()).contains(&n) {
            self.switch_to(n - 1, window, cx);
        }
    }

    fn select_last(&mut self, _: &SelectLastTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(last) = self.tabs.len().checked_sub(1) {
            self.switch_to(last, window, cx);
        }
    }

    fn set_zoom(&mut self, zoom: impl FnOnce(f32) -> f32, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.active_index() else {
            return;
        };
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        let new = zoom(tab.zoom);
        if (new - tab.zoom).abs() < f32::EPSILON {
            return;
        }
        tab.zoom = new;
        if let Ok(mut surface) = tab.surface.try_borrow_mut() {
            surface.set_zoom(new);
        }
        // The content element reports the new CSS viewport (and with it the
        // new device pixel ratio) through the resize callback next frame.
        self.send(index, EngineCommand::SetZoom(new));
        cx.notify();
    }

    fn zoom_in(&mut self, _: &ZoomIn, _w: &mut Window, cx: &mut Context<Self>) {
        self.set_zoom(zoom_in, cx);
    }

    fn zoom_out(&mut self, _: &ZoomOut, _w: &mut Window, cx: &mut Context<Self>) {
        self.set_zoom(zoom_out, cx);
    }

    fn zoom_reset(&mut self, _: &ZoomReset, _w: &mut Window, cx: &mut Context<Self>) {
        self.set_zoom(|_| 1.0, cx);
    }

    // --- content input --------------------------------------------------

    fn scroll_by_key(&mut self, key: ScrollKey, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.active_index() else {
            return;
        };
        let content = self.content_bounds.get();
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        let zoom = tab.zoom;
        let viewport = tab.viewport.or_else(|| {
            content.map(|b| {
                ferrite_gfx::Size::new(
                    f32::from(b.size.width) / zoom,
                    f32::from(b.size.height) / zoom,
                )
            })
        });
        let (Some(viewport), Some(list)) = (viewport, tab.page.display_list.clone()) else {
            return;
        };
        let Ok(mut surface) = tab.surface.try_borrow_mut() else {
            return;
        };
        let target = keyboard_scroll(surface.scroll_position(), key, viewport, list.canvas_size);
        surface.set_scroll_position(target);
        drop(surface);
        if target != tab.sent_scroll {
            tab.sent_scroll = target;
            self.send(index, EngineCommand::ScrollTo(target));
        }
        cx.notify();
    }

    fn content_point(&self, position: gpui::Point<Pixels>) -> Option<ferrite_gfx::Point> {
        let bounds = self.content_bounds.get()?;
        let tab = self.tabs.active()?;
        let scroll = tab
            .surface
            .try_borrow()
            .map(|s| s.scroll_position())
            .unwrap_or(tab.sent_scroll);
        page_point(position, bounds.origin, tab.zoom, scroll)
    }

    /// A wheel or trackpad scroll over the page: the engine scrolls nested
    /// scroll containers under the pointer (the surface scrolls the root).
    fn content_wheel(&mut self, id: TabId, input: WheelInput) {
        if self.tabs.active().map(|t| t.id) != Some(id) {
            return;
        }
        self.send_active(EngineCommand::Input(InputEvent::Wheel {
            position: input.position,
            delta: input.delta,
            modifiers: page_modifiers(&input.modifiers),
        }));
    }

    fn content_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.pointer = Some((event.position, event.modifiers));
        if let Some(position) = self.content_point(event.position) {
            self.send_active(EngineCommand::Input(InputEvent::MouseMove {
                position,
                modifiers: page_modifiers(&event.modifiers),
            }));
        }
    }

    /// The page moved under a resting pointer: send the engine a mouse move
    /// at the pointer's new page position, so hover state, the cursor and
    /// the status bubble follow the content (as browsers do after scrolling).
    fn hover_after_scroll(&mut self) {
        let Some((at, modifiers)) = self.pointer else {
            return;
        };
        if let Some(position) = self.content_point(at) {
            self.send_active(EngineCommand::Input(InputEvent::MouseMove {
                position,
                modifiers: page_modifiers(&modifiers),
            }));
        }
    }

    fn content_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.content_focus.is_focused(window) {
            window.focus(&self.content_focus, cx);
        }
        let Some(position) = self.content_point(event.position) else {
            return;
        };
        let button = page_button(event.button);
        if let Some(tab) = self.tabs.active_mut() {
            tab.pressed = Some(button);
        }
        self.send_active(EngineCommand::Input(InputEvent::MouseDown {
            position,
            button,
            modifiers: page_modifiers(&event.modifiers),
            click_count: u32::try_from(event.click_count).unwrap_or(u32::MAX),
        }));
    }

    fn content_mouse_up(&mut self, event: &MouseUpEvent, _w: &mut Window, _cx: &mut Context<Self>) {
        let Some(position) = self.content_point(event.position) else {
            return;
        };
        if let Some(tab) = self.tabs.active_mut() {
            tab.pressed = None;
        }
        self.send_active(EngineCommand::Input(InputEvent::MouseUp {
            position,
            button: page_button(event.button),
            modifiers: page_modifiers(&event.modifiers),
        }));
    }

    /// A button pressed in the content area was released outside it.
    fn content_mouse_up_out(
        &mut self,
        event: &MouseUpEvent,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let pressed = self.tabs.active_mut().and_then(|t| t.pressed.take());
        if pressed != Some(page_button(event.button)) {
            return;
        }
        if let Some(position) = self.content_point(event.position) {
            self.send_active(EngineCommand::Input(InputEvent::MouseUp {
                position,
                button: page_button(event.button),
                modifiers: page_modifiers(&event.modifiers),
            }));
        }
    }

    // --- rendering ------------------------------------------------------

    fn render_tab_strip(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let mac = cfg!(target_os = "macos");
        let left_pad = if mac && !window.is_fullscreen() {
            metrics::traffic_light_padding()
        } else {
            px(8.)
        };
        let available =
            window.viewport_size().width - left_pad - px(8.) - metrics::new_tab_button_width();
        let width = tab_width(f32::from(available), self.tabs.len());
        let tabs: Vec<AnyElement> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, tab)| self.render_tab(ix, tab, px(width), cx))
            .collect();
        div()
            .id("tab-strip")
            .flex()
            .flex_row()
            .items_end()
            .flex_none()
            .w_full()
            .h(metrics::tab_strip_height())
            .overflow_hidden()
            .bg(theme.tab_strip_bg)
            .pl(left_pad)
            .when(mac, |d| {
                d.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, window, _cx| {
                        if event.click_count >= 2 {
                            this.drag_pending = false;
                            window.titlebar_double_click();
                        } else {
                            this.drag_pending = true;
                        }
                    }),
                )
                .on_mouse_move(cx.listener(|this, _, window, _cx| {
                    if this.drag_pending {
                        this.drag_pending = false;
                        window.start_window_move();
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _window, _cx| this.drag_pending = false),
                )
            })
            .children(tabs)
            .child(
                div()
                    .h(metrics::tab_height())
                    .flex()
                    .flex_none()
                    .items_center()
                    .pl(px(4.))
                    .child(
                        icon_button("new-tab", icon::PLUS, px(26.), px(14.), true, &theme)
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(NewTab), cx)),
                    ),
            )
    }

    fn render_tab(
        &self,
        ix: usize,
        tab: &Tab,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let active = self.tabs.active_index() == Some(ix);
        let id = tab.id;
        let show_title = width >= metrics::tab_title_min_width();
        let show_close = active || width >= metrics::tab_close_min_width();
        let title: SharedString = tab.page.display_title().to_owned().into();
        let icon_el: AnyElement = if tab.page.loading {
            svg()
                .path(icon::SPINNER)
                .flex_none()
                .size(px(14.))
                .text_color(theme.accent)
                .with_timed_transformation(TimedTransformation::rotation(
                    Duration::from_millis(900),
                    Transformation::default(),
                ))
                .into_any_element()
        } else if tab.page.crashed.is_some() {
            svg()
                .path(icon::BROKEN)
                .flex_none()
                .size(px(14.))
                .text_color(theme.insecure)
                .into_any_element()
        } else if let Some(favicon) = &tab.favicon {
            img(favicon.image.clone())
                .flex_none()
                .size(px(16.))
                .into_any_element()
        } else {
            svg()
                .path(icon::PAGE)
                .flex_none()
                .size(px(14.))
                .text_color(theme.internal)
                .into_any_element()
        };
        div()
            .id(ElementId::NamedInteger("tab".into(), id.0))
            .relative()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .when(show_title, |d| d.justify_start())
            .when(!show_title, |d| d.justify_center())
            .gap(px(8.))
            .h(metrics::tab_height())
            .w(width)
            .when(show_title, |d| d.pl(px(12.)).pr(px(6.)))
            .when(!show_title, |d| d.px(px(4.)))
            .rounded_t(px(8.))
            .map(|d| {
                if active {
                    d.bg(theme.tab_active_bg)
                } else {
                    d.hover(|s| s.bg(theme.tab_hover_bg))
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if let Some(index) = this.index_of(id) {
                        this.activate(index, window, cx);
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(move |this, _: &MouseUpEvent, window, cx| {
                    if let Some(index) = this.index_of(id) {
                        this.close_tab_at(index, window, cx);
                    }
                }),
            )
            .child(icon_el)
            .when(show_title, |d| {
                d.child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.5))
                        .text_color(if active { theme.text } else { theme.text_muted })
                        .child(title),
                )
            })
            .when(show_close, |d| {
                d.child(
                    icon_button(
                        ElementId::NamedInteger("close-tab".into(), id.0),
                        icon::CLOSE,
                        px(20.),
                        px(12.),
                        true,
                        &theme,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(index) = this.index_of(id) {
                            this.close_tab_at(index, window, cx);
                        }
                    })),
                )
            })
            .into_any_element()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let button = metrics::nav_button_size();
        let page = self.tabs.active().map(|t| &t.page);
        let can_back = page.is_some_and(|p| p.can_go_back);
        let can_forward = page.is_some_and(|p| p.can_go_forward);
        let loading = page.is_some_and(|p| p.loading);
        let progress = page
            .filter(|p| p.loading)
            .map(|p| p.progress.clamp(0.0, 1.0));
        let zoom = self.tabs.active().map_or(1.0, |t| t.zoom);
        div()
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .gap(px(2.))
            .w_full()
            .h(metrics::toolbar_height())
            .px(px(8.))
            .bg(theme.toolbar_bg)
            .border_b_1()
            .border_color(theme.border)
            .child(
                icon_button("back", icon::ARROW_LEFT, button, px(16.), can_back, &theme)
                    .when(can_back, |b| {
                        b.on_click(|_, window, cx| window.dispatch_action(Box::new(Back), cx))
                    }),
            )
            .child(
                icon_button(
                    "forward",
                    icon::ARROW_RIGHT,
                    button,
                    px(16.),
                    can_forward,
                    &theme,
                )
                .when(can_forward, |b| {
                    b.on_click(|_, window, cx| window.dispatch_action(Box::new(Forward), cx))
                }),
            )
            .child(if loading {
                icon_button("stop", icon::CLOSE, button, px(16.), true, &theme)
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(Stop), cx))
            } else {
                icon_button("reload", icon::RELOAD, button, px(16.), true, &theme).on_click(
                    |event, window, cx| {
                        let action: Box<dyn gpui::Action> = if event.modifiers().shift {
                            Box::new(HardReload)
                        } else {
                            Box::new(Reload)
                        };
                        window.dispatch_action(action, cx);
                    },
                )
            })
            .child(div().w(px(6.)))
            .child(self.address_bar.clone())
            .when((zoom - 1.0).abs() > 0.001, |d| {
                d.child(
                    div()
                        .id("zoom-badge")
                        .flex_none()
                        .ml(px(6.))
                        .px(px(8.))
                        .h(px(24.))
                        .flex()
                        .items_center()
                        .rounded(px(6.))
                        .text_size(px(12.))
                        .text_color(theme.text_muted)
                        .border_1()
                        .border_color(theme.border_subtle)
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.button_hover_bg))
                        .on_click(cx.listener(|this, _, _w, cx| this.set_zoom(|_| 1.0, cx)))
                        .child(format!("{:.0}%", zoom * 100.0)),
                )
            })
            .child(div().w(px(6.)))
            .when_some(progress, |d, progress| {
                d.child(
                    div()
                        .debug_selector(|| "load-progress".to_owned())
                        .absolute()
                        .left_0()
                        .bottom(px(-1.))
                        .h(metrics::progress_height())
                        .w(relative(progress))
                        .bg(theme.progress)
                        .rounded_r(px(1.)),
                )
            })
    }

    fn render_overlay(&self, tab: &Tab, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = self.theme;
        // Only crashes get an overlay: for a failed load the engine commits
        // and paints its own error document (with the URL and the reason),
        // which stays scrollable, selectable and reloadable like any page.
        let reason = tab.page.crashed.as_ref()?;
        let heading = if tab.page.closed_by_user {
            "This page was closed"
        } else {
            "This tab crashed"
        };
        let (detail, button) = (reason.clone(), "Reload");
        let detail: SharedString = crate::tab_model::truncate_bytes(&detail, 1024)
            .to_owned()
            .into();
        Some(
            div()
                .id("page-overlay")
                .debug_selector(|| "page-overlay".to_owned())
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .px(px(24.))
                .bg(theme.overlay_bg)
                .cursor(CursorStyle::Arrow)
                .child(
                    svg()
                        .path(icon::BROKEN)
                        .size(px(48.))
                        .text_color(theme.overlay_text_muted),
                )
                .child(
                    div()
                        .text_size(px(20.))
                        .text_color(theme.overlay_text)
                        .child(heading),
                )
                .child(
                    div()
                        .max_w(px(560.))
                        .text_size(px(13.))
                        .text_color(theme.overlay_text_muted)
                        .child(detail),
                )
                .child(
                    div()
                        .id("overlay-reload")
                        .mt(px(8.))
                        .px(px(16.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(theme.overlay_button_bg)
                        .hover(|s| s.bg(theme.overlay_button_hover_bg))
                        .text_size(px(13.))
                        .text_color(theme.overlay_button_text)
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.reload_active(false, window, cx);
                        }))
                        .child(button),
                )
                .into_any_element(),
        )
    }

    /// The bar above the page of the active tab while it does not respond:
    /// a row of the window's column, so the page below it starts lower
    /// instead of being covered (and starts at the top again when the bar
    /// goes). Its text is fixed.
    fn render_unresponsive_bar(&self) -> Option<AnyElement> {
        let theme = self.theme;
        let tab = self.tabs.active()?;
        if !tab.page.shows_unresponsive_bar() {
            return None;
        }
        let button = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .debug_selector(|| id.to_owned())
                .flex_none()
                .px(px(12.))
                .py(px(4.))
                .rounded(px(6.))
                .bg(theme.notice_button_bg)
                .hover(|s| s.bg(theme.notice_button_hover_bg))
                .text_size(px(13.))
                .text_color(theme.notice_text)
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(label)
        };
        Some(
            div()
                .id("unresponsive-bar")
                .debug_selector(|| "unresponsive-bar".to_owned())
                .flex()
                .flex_row()
                .items_center()
                .flex_none()
                .gap(px(8.))
                .w_full()
                .h(metrics::notice_bar_height())
                .px(px(12.))
                .bg(theme.notice_bg)
                .border_b_1()
                .border_color(theme.notice_border)
                .text_color(theme.notice_text)
                .child(
                    svg()
                        .path(icon::WARNING)
                        .flex_none()
                        .size(px(16.))
                        .text_color(theme.insecure),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(13.))
                        .child("This page isn't responding."),
                )
                .child(
                    button("unresponsive-wait", "Wait").on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(WaitForPage), cx)
                    }),
                )
                .child(
                    button("unresponsive-close", "Close page")
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(ClosePage), cx)),
                )
                .into_any_element(),
        )
    }

    fn render_content(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(tab) = self.tabs.active() else {
            return div()
                .flex_1()
                .w_full()
                .bg(theme.content_bg)
                .into_any_element();
        };
        let list = tab
            .page
            .display_list
            .clone()
            .unwrap_or_else(|| self.blank.clone());
        let id = tab.id;
        let entity = cx.entity().downgrade();
        let wheel_entity = entity.clone();
        let element = DisplayListElement::new(list, tab.surface.clone())
            .on_viewport_resize(move |viewport, window, cx| {
                let scale = window.scale_factor();
                let _ = entity.update(cx, |this, cx| {
                    this.viewport_resized(id, viewport, scale);
                    cx.notify();
                });
            })
            .on_wheel(move |input, _window, cx| {
                let _ = wheel_entity.update(cx, |this, _cx| this.content_wheel(id, input));
            });
        let bounds_cell = self.content_bounds.clone();
        let (cursor, _) = cursor_style(tab.page.cursor);
        let status = tab.page.hovered_link.clone();
        let overlay = self.render_overlay(tab, cx);
        div()
            .on_children_prepainted(move |bounds, _window, _cx| {
                bounds_cell.set(bounds.first().copied());
            })
            .id("content")
            .debug_selector(|| "content".to_owned())
            .key_context(CONTENT_CONTEXT)
            .track_focus(&self.content_focus)
            .on_action(cx.listener(|this, _: &ScrollLineUp, _, cx| {
                this.scroll_by_key(ScrollKey::LineUp, cx)
            }))
            .on_action(cx.listener(|this, _: &ScrollLineDown, _, cx| {
                this.scroll_by_key(ScrollKey::LineDown, cx)
            }))
            .on_action(cx.listener(|this, _: &ScrollLineLeft, _, cx| {
                this.scroll_by_key(ScrollKey::LineLeft, cx)
            }))
            .on_action(cx.listener(|this, _: &ScrollLineRight, _, cx| {
                this.scroll_by_key(ScrollKey::LineRight, cx)
            }))
            .on_action(cx.listener(|this, _: &ScrollPageUp, _, cx| {
                this.scroll_by_key(ScrollKey::PageUp, cx)
            }))
            .on_action(cx.listener(|this, _: &ScrollPageDown, _, cx| {
                this.scroll_by_key(ScrollKey::PageDown, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ScrollToTop, _, cx| this.scroll_by_key(ScrollKey::Top, cx)),
            )
            .on_action(cx.listener(|this, _: &ScrollToBottom, _, cx| {
                this.scroll_by_key(ScrollKey::Bottom, cx)
            }))
            .on_mouse_move(cx.listener(Self::content_mouse_move))
            .on_any_mouse_down(cx.listener(Self::content_mouse_down))
            .map(|d| {
                MouseButton::all().into_iter().fold(d, |d, button| {
                    d.on_mouse_up(button, cx.listener(Self::content_mouse_up))
                        .on_mouse_up_out(button, cx.listener(Self::content_mouse_up_out))
                })
            })
            .on_hover(cx.listener(|this, hovered: &bool, _window, _cx| {
                if !*hovered {
                    this.pointer = None;
                    this.send_active(EngineCommand::Input(InputEvent::MouseLeave));
                }
            }))
            .relative()
            .flex()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .overflow_hidden()
            .bg(theme.content_bg)
            .cursor(cursor)
            .child(element)
            .when_some(status.filter(|_| overlay.is_none()), |d, link| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .bottom_0()
                        .max_w(relative(0.6))
                        .px(px(8.))
                        .py(px(3.))
                        .bg(theme.status_bg)
                        .border_t_1()
                        .border_r_1()
                        .border_color(theme.status_border)
                        .rounded_tr(px(6.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.))
                        .text_color(theme.status_text)
                        .child(SharedString::from(link)),
                )
            })
            .children(overlay)
            .into_any_element()
    }
}

impl Focusable for BrowserWindow {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for BrowserWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let started = Instant::now();
        self.renders += 1;
        self.sync(window);
        let theme = self.theme;
        let stats = self.frame_stats.clone();
        div()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::back))
            .on_action(cx.listener(Self::forward))
            .on_action(cx.listener(Self::reload))
            .on_action(cx.listener(Self::hard_reload))
            .on_action(cx.listener(Self::stop))
            .on_action(cx.listener(Self::focus_address_bar))
            .on_action(cx.listener(Self::new_tab))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::close_window))
            .on_action(cx.listener(Self::wait_for_page))
            .on_action(cx.listener(Self::close_page))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::previous_tab))
            .on_action(cx.listener(|this, _: &SelectTab1, w, cx| this.select_number(1, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab2, w, cx| this.select_number(2, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab3, w, cx| this.select_number(3, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab4, w, cx| this.select_number(4, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab5, w, cx| this.select_number(5, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab6, w, cx| this.select_number(6, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab7, w, cx| this.select_number(7, w, cx)))
            .on_action(cx.listener(|this, _: &SelectTab8, w, cx| this.select_number(8, w, cx)))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::zoom_in))
            .on_action(cx.listener(Self::zoom_out))
            .on_action(cx.listener(Self::zoom_reset))
            // Mouse back/forward buttons navigate on the press, anywhere in
            // the window: macOS reports a swipe as a press without a
            // release. The page hears of the press first.
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, w, cx| this.back(&Back, w, cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, w, cx| this.forward(&Forward, w, cx)),
            )
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.toolbar_bg)
            .font_family(".SystemUIFont")
            .text_color(theme.text)
            .child(self.render_tab_strip(window, cx))
            .child(self.render_toolbar(cx))
            .children(self.render_unresponsive_bar())
            .child(self.render_content(cx))
            // Last in paint order: records the frame's build time.
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, _, _, _| {
                        let mut stats = stats.borrow_mut();
                        stats.record(started.elapsed());
                        let total = stats.total_frames();
                        if total.is_multiple_of(240) {
                            tracing::debug!("{}", stats.summary());
                        }
                    },
                )
                .absolute()
                .size_0(),
            )
    }
}

/// A square icon button. Disabled buttons are dimmed and have no hover state.
/// Mouse downs never reach the tab strip's window-drag handler.
fn icon_button(
    id: impl Into<ElementId>,
    path: &'static str,
    size: Pixels,
    icon_size: Pixels,
    enabled: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let theme = *theme;
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(size)
        .rounded(px(7.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(svg().path(path).size(icon_size).text_color(if enabled {
            theme.text
        } else {
            theme.text_disabled
        }))
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(theme.button_hover_bg))
                .active(|s| s.bg(theme.button_active_bg))
        })
}

#[cfg(test)]
#[path = "gui_tests.rs"]
mod gui_tests;

#[cfg(test)]
#[path = "engine_gui_tests.rs"]
mod engine_gui_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_coordinates_are_page_css_px() {
        let origin = point(px(0.), px(84.));
        let top = ferrite_gfx::Point::ZERO;
        assert_eq!(
            page_point(point(px(100.), px(184.)), origin, 1.0, top),
            Some(ferrite_gfx::Point::new(100.0, 100.0))
        );
        assert_eq!(
            page_point(point(px(100.), px(184.)), origin, 2.0, top),
            Some(ferrite_gfx::Point::new(50.0, 50.0))
        );
        // Page coordinates include the root scroll position (CSS px, added
        // after dividing by the zoom).
        assert_eq!(
            page_point(
                point(px(100.), px(184.)),
                origin,
                2.0,
                ferrite_gfx::Point::new(5.0, 1000.0)
            ),
            Some(ferrite_gfx::Point::new(55.0, 1050.0))
        );
        // Bad zoom values fall back to 1.
        assert_eq!(
            page_point(point(px(10.), px(94.)), origin, f32::NAN, top),
            Some(ferrite_gfx::Point::new(10.0, 10.0))
        );
        assert_eq!(
            page_point(point(px(10.), px(94.)), origin, 0.0, top),
            Some(ferrite_gfx::Point::new(10.0, 10.0))
        );
        // Above the content area: negative, still delivered.
        assert_eq!(
            page_point(point(px(10.), px(80.)), origin, 1.0, top),
            Some(ferrite_gfx::Point::new(10.0, -4.0))
        );
        assert_eq!(
            page_point(
                point(px(10.), px(94.)),
                origin,
                1.0,
                ferrite_gfx::Point::new(f32::NAN, 0.0)
            ),
            None
        );
    }

    #[test]
    fn resize_commands_carry_window_points_and_the_screen_scale() {
        // Regression: the viewport was sent in zoomed CSS px and the DPR
        // multiplied by the zoom, which the engine applies again (it laid
        // a 200% page out for a quarter of the width).
        let css = ferrite_gfx::Size::new(500.0, 300.0);
        assert_eq!(
            resize_command(css, 2.0, 2.0),
            EngineCommand::Resize {
                viewport: ferrite_gfx::Size::new(1000.0, 600.0),
                device_pixel_ratio: 2.0
            }
        );
        assert_eq!(
            resize_command(css, f32::NAN, 1.0),
            EngineCommand::Resize {
                viewport: css,
                device_pixel_ratio: 1.0
            }
        );
    }

    #[test]
    fn button_and_modifier_mapping() {
        assert_eq!(page_button(MouseButton::Left), PageButton::Left);
        assert_eq!(page_button(MouseButton::Middle), PageButton::Middle);
        assert_eq!(page_button(MouseButton::Right), PageButton::Right);
        assert_eq!(
            page_button(MouseButton::Navigate(NavigationDirection::Back)),
            PageButton::Back
        );
        assert_eq!(
            page_button(MouseButton::Navigate(NavigationDirection::Forward)),
            PageButton::Forward
        );
        let m = Modifiers {
            control: true,
            alt: false,
            shift: true,
            platform: false,
            function: true,
        };
        assert_eq!(
            page_modifiers(&m),
            PageModifiers {
                shift: true,
                control: true,
                alt: false,
                platform: false
            }
        );
    }

    #[test]
    fn cursors_map_or_fall_back() {
        assert_eq!(
            cursor_style(CursorKind::Pointer),
            (CursorStyle::PointingHand, None)
        );
        assert_eq!(cursor_style(CursorKind::Text).0, CursorStyle::IBeam);
        assert_eq!(
            cursor_style(CursorKind::Wait),
            (CursorStyle::Arrow, Some("cursor: wait"))
        );
        assert!(cursor_style(CursorKind::Help).1.is_some());
    }

    #[test]
    fn tab_widths() {
        assert_eq!(tab_width(1000.0, 2), 240.0);
        assert_eq!(tab_width(1000.0, 10), 100.0);
        assert_eq!(tab_width(1000.0, 100), 44.0);
        assert_eq!(tab_width(1000.0, 0), 240.0);
        assert_eq!(tab_width(f32::NAN, 3), 240.0);
        assert_eq!(tab_width(-50.0, 3), 44.0);
    }
}
