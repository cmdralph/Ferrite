//! [`DisplayListElement`]: a GPUI element that fills its container and paints
//! a [`DisplayList`] through the shared [`Driver`] and the
//! [`GpuiCompositor`]. The per-surface state that must outlive a frame (the
//! driver's fallback-layer cache, uploaded images, scroll position, the
//! fallback rasterizer) lives in a [`SurfaceState`] shared through
//! `Rc<RefCell<_>>`, since GPUI rebuilds elements every frame. After each
//! composite the element hands the surface's pending image conversions
//! ([`crate::gpui_backend::UploadJob`]) to GPUI's background executor and
//! refreshes the window as each one finishes.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use ferrite_gfx::{CompatLog, Point, Rect, Size, Transform2D};
use ferrite_paint::{DisplayItem, DisplayList, ImageData, ImageKey, ScrollId};
use gpui::{
    App, Bounds, DispatchPhase, Element, ElementId, GlobalElementId, Hitbox, HitboxBehavior,
    InspectorElementId, LayoutId, Pixels, ScrollEvent, Style, Window, px, relative,
};

use super::compositor::{GpuiCompositor, clamp_scroll, element_rect, viewport_size};
use super::images::ImageResources;
use super::text::GpuiTextSystem;
use crate::backend::{FallbackRasterizer, FrameParams, RasterLayer};
use crate::driver::{CompositeStats, Driver};

/// Line height used to turn line-based scroll deltas (mouse wheels) into CSS
/// px, matching the 40px per line browsers commonly use.
const SCROLL_LINE_PX: f32 = 40.0;

/// Fallback rasterizer that rasterizes nothing: items outside the GPUI
/// backend's capabilities are skipped. Used until the software backend is
/// plugged in through [`SurfaceState::with_fallback`].
#[derive(Debug, Default)]
pub struct NoopFallback {
    warned: bool,
}

impl FallbackRasterizer for NoopFallback {
    fn rasterize(
        &mut self,
        items: &[DisplayItem],
        _images: &BTreeMap<ImageKey, Arc<ImageData>>,
        _transform: &Transform2D,
        _bounds: Rect,
        _scale: f32,
    ) -> Option<RasterLayer> {
        if !self.warned {
            self.warned = true;
            tracing::warn!(
                items = items.len(),
                "no software fallback rasterizer installed; content outside the GPUI backend's capabilities is not drawn"
            );
        }
        None
    }
}

/// The fallback rasterizer a new surface uses.
fn default_fallback(text: &Arc<GpuiTextSystem>) -> Box<dyn FallbackRasterizer> {
    let glyphs: Arc<dyn ferrite_gfx::GlyphRasterizer> = text.clone();
    Box::new(crate::software::SoftwareRasterizer::new(glyphs))
}

/// Per-surface (per tab content area) compositing state.
pub struct SurfaceState {
    driver: Driver,
    resources: ImageResources,
    text: Arc<GpuiTextSystem>,
    fallback: Box<dyn FallbackRasterizer>,
    /// Root scroll position (CSS px).
    scroll: Point,
    /// UI-side overrides for scroll frames.
    scroll_offsets: HashMap<ScrollId, Point>,
    /// CSS px → logical px.
    zoom: f32,
    /// Last viewport size (CSS px) reported to the resize callback.
    viewport: Option<Size>,
    last_stats: CompositeStats,
    /// Where compositing reports unsupported features (`ferrite://compat`),
    /// and the document URL entries are tagged with.
    compat: Option<(CompatLog, Option<Arc<str>>)>,
}

impl std::fmt::Debug for SurfaceState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SurfaceState")
            .field("scroll", &self.scroll)
            .field("zoom", &self.zoom)
            .field("viewport", &self.viewport)
            .field("last_stats", &self.last_stats)
            .finish_non_exhaustive()
    }
}

impl SurfaceState {
    /// A surface with the default fallback rasterizer.
    pub fn new(text: Arc<GpuiTextSystem>) -> Self {
        let fallback = default_fallback(&text);
        Self::with_fallback(text, fallback)
    }

    /// A surface that rasterizes unsupported content with `fallback`.
    pub fn with_fallback(text: Arc<GpuiTextSystem>, fallback: Box<dyn FallbackRasterizer>) -> Self {
        Self {
            driver: Driver::new(),
            // Large new images are converted on GPUI's background executor
            // (see `DisplayListElement::paint`), so frames never wait for
            // them.
            resources: ImageResources::with_async_uploads(),
            text,
            fallback,
            scroll: Point::ZERO,
            scroll_offsets: HashMap::new(),
            zoom: 1.0,
            viewport: None,
            last_stats: CompositeStats::default(),
            compat: None,
        }
    }

    /// Report unsupported features met while compositing (approximated
    /// filters, `image-rendering: pixelated` drawn smooth, ...) to `log`,
    /// tagged with `document` (the URL of the page the surface shows). `None`
    /// stops reporting.
    pub fn set_compat_scope(&mut self, scope: Option<(CompatLog, Option<Arc<str>>)>) {
        self.compat = scope;
    }

    /// Wrap in the shared handle [`DisplayListElement`] takes.
    pub fn shared(self) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(self))
    }

    pub fn text_system(&self) -> &Arc<GpuiTextSystem> {
        &self.text
    }

    /// Replace the fallback rasterizer (cached layers are discarded).
    pub fn set_fallback(&mut self, fallback: Box<dyn FallbackRasterizer>) {
        self.fallback = fallback;
        self.driver.cache.clear();
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// Page zoom (CSS px → logical px), clamped to 0.1..=10.
    pub fn set_zoom(&mut self, zoom: f32) {
        self.zoom = if zoom.is_finite() {
            zoom.clamp(0.1, 10.0)
        } else {
            1.0
        };
    }

    /// Root scroll position in CSS px.
    pub fn scroll_position(&self) -> Point {
        self.scroll
    }

    /// Set the root scroll position. It is clamped to the canvas on the next
    /// paint.
    pub fn set_scroll_position(&mut self, scroll: Point) {
        self.scroll = scroll;
    }

    /// Override the scroll offset of a scroll frame (`None` restores the
    /// offset recorded in the display list).
    pub fn set_scroll_offset(&mut self, id: ScrollId, offset: Option<Point>) {
        match offset {
            Some(offset) => {
                self.scroll_offsets.insert(id, offset);
            }
            None => {
                self.scroll_offsets.remove(&id);
            }
        }
    }

    /// Statistics of the most recent composite.
    pub fn last_stats(&self) -> CompositeStats {
        self.last_stats
    }

    /// Images being converted off the UI thread: the surface does not show
    /// them yet (it repaints when each is ready). Captures that must show
    /// every image wait until this is zero.
    pub fn pending_uploads(&self) -> usize {
        self.resources.pending_uploads()
    }

    /// Drop every GPU upload this surface owns (call before discarding a
    /// surface whose window stays open).
    pub fn release(&mut self, window: &mut Window) {
        self.resources.release(window);
        self.driver.cache.clear();
    }

    fn composite(&mut self, list: &Arc<DisplayList>, element: Rect, window: &mut Window) {
        match self.compat.clone() {
            Some((log, document)) => {
                log.scope(document, || self.composite_unscoped(list, element, window));
            }
            None => self.composite_unscoped(list, element, window),
        }
    }

    fn composite_unscoped(&mut self, list: &Arc<DisplayList>, element: Rect, window: &mut Window) {
        let viewport_size = viewport_size(&element, self.zoom);
        self.scroll = clamp_scroll(self.scroll, list.canvas_size, viewport_size);
        let params = FrameParams {
            viewport: Rect {
                origin: self.scroll,
                size: viewport_size,
            },
            // Device pixels per CSS px. GPUI geometry is in logical px and
            // GPUI applies the window scale itself; the scale only decides
            // the resolution fallback layers are rasterized at, so they stay
            // crisp on HiDPI displays.
            scale: window.scale_factor() * self.zoom,
            clear_color: list.canvas_color,
        };
        let Self {
            driver,
            resources,
            text,
            fallback,
            scroll_offsets,
            zoom,
            last_stats,
            ..
        } = self;
        let started = std::time::Instant::now();
        let mut backend = GpuiCompositor::new(window, text, resources, element, *zoom);
        // The shared variant keeps the list's index across frames, so a
        // scroll frame only visits the items near the viewport.
        *last_stats = driver.composite_shared(
            list,
            &params,
            scroll_offsets,
            &mut backend,
            fallback.as_mut(),
        );
        let elapsed = started.elapsed();
        if elapsed.as_micros() >= 2000 {
            tracing::debug!(
                micros = elapsed.as_micros() as u64,
                items_drawn = last_stats.items_drawn,
                items_culled = last_stats.items_culled,
                layers_rasterized = last_stats.layers_rasterized,
                layers_reused = last_stats.layers_reused,
                texels_converted = resources.last_frame_sync_texels(),
                uploads_pending = resources.pending_uploads(),
                "slow composite"
            );
        }
    }
}

type ResizeCallback = Rc<dyn Fn(Size, &mut Window, &mut App)>;
type WheelCallback = Rc<dyn Fn(WheelInput, &mut Window, &mut App)>;

/// A wheel or trackpad scroll over the surface, for the page: nested scroll
/// containers are scrolled by the engine (`ferrite_engine::messages`,
/// "Nested scroll containers are engine-side").
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelInput {
    /// Pointer position in page coordinates (CSS px from the canvas origin:
    /// the position in the surface divided by the zoom, plus the root scroll
    /// position before this event).
    pub position: Point,
    /// Scroll delta in CSS px, positive when the content moves up or left
    /// (revealing what is below or to the right).
    pub delta: Point,
    pub modifiers: gpui::Modifiers,
}

/// Paints a display list. Fills its container (100% × 100%, flex-grow 1).
pub struct DisplayListElement {
    list: Arc<DisplayList>,
    surface: Rc<RefCell<SurfaceState>>,
    on_viewport_resize: Option<ResizeCallback>,
    on_wheel: Option<WheelCallback>,
}

impl DisplayListElement {
    pub fn new(list: Arc<DisplayList>, surface: Rc<RefCell<SurfaceState>>) -> Self {
        Self {
            list,
            surface,
            on_viewport_resize: None,
            on_wheel: None,
        }
    }

    /// Called for every wheel or trackpad scroll event over the surface,
    /// before the surface scrolls its root scroller (whether or not the root
    /// can scroll further).
    pub fn on_wheel(
        mut self,
        callback: impl Fn(WheelInput, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_wheel = Some(Rc::new(callback));
        self
    }

    /// Called (deferred, after the current frame) whenever the viewport size
    /// in CSS px changes, including the first layout. This is the hook a
    /// page uses to re-layout for the new width.
    pub fn on_viewport_resize(
        mut self,
        callback: impl Fn(Size, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_viewport_resize = Some(Rc::new(callback));
        self
    }
}

impl Element for DisplayListElement {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        style.min_size.width = px(0.).into();
        style.min_size.height = px(0.).into();
        style.flex_grow = 1.0;
        style.flex_shrink = 1.0;
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        if let Ok(mut surface) = self.surface.try_borrow_mut() {
            let size = viewport_size(&element_rect(bounds), surface.zoom);
            if surface.viewport != Some(size) {
                surface.viewport = Some(size);
                if let Some(callback) = self.on_viewport_resize.clone() {
                    window.defer(cx, move |window, cx| callback(size, window, cx));
                }
            }
        }
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let element = element_rect(bounds);
        let Ok(mut surface) = self.surface.try_borrow_mut() else {
            // Re-entrant paint of the same surface (two elements sharing one
            // surface in one frame). Painting it twice would corrupt the
            // caches' frame accounting, so the second element is skipped.
            tracing::warn!("display list surface is already being painted; skipped");
            return;
        };
        surface.composite(&self.list, element, window);
        let jobs = surface.resources.take_upload_jobs();
        drop(surface);
        // Convert large new images on the background executor; the window
        // paints again when each one is ready (its result is installed at
        // the start of the next composite).
        for job in jobs {
            let task = cx.background_executor().spawn(async move { job.run() });
            window
                .spawn(cx, async move |cx| {
                    task.await;
                    // The window may be gone by now: nothing to repaint.
                    let _ = cx.update(|window, _| window.refresh());
                })
                .detach();
        }

        // Wheel / trackpad scrolling of the root scroller (UI-side, so it
        // never waits for the engine; ARCHITECTURE.md §6.6).
        let surface = self.surface.clone();
        let hitbox = hitbox.clone();
        let canvas = self.list.canvas_size;
        let view = window.current_view();
        let on_wheel = self.on_wheel.clone();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || !hitbox.should_handle_scroll(window) {
                return;
            }
            let delta = event.delta.pixel_delta(px(SCROLL_LINE_PX));
            if let Some(on_wheel) = &on_wheel
                && let Some(input) = surface
                    .try_borrow()
                    .ok()
                    .and_then(|s| wheel_input(event, delta, hitbox.bounds, s.zoom, s.scroll))
            {
                on_wheel(input, window, cx);
            }
            let Ok(mut surface) = surface.try_borrow_mut() else {
                return;
            };
            let zoom = surface.zoom;
            let viewport = viewport_size(&element_rect(hitbox.bounds), zoom);
            let before = surface.scroll;
            let wanted = Point::new(
                before.x - f32::from(delta.x) / zoom,
                before.y - f32::from(delta.y) / zoom,
            );
            surface.scroll = clamp_scroll(wanted, canvas, viewport);
            if surface.scroll != before {
                cx.stop_propagation();
                cx.notify(view);
            }
        });
    }
}

/// The [`WheelInput`] for `event` over a surface at `bounds` with `zoom` and
/// root `scroll`. `None` for non-finite values.
fn wheel_input(
    event: &ScrollEvent,
    delta: gpui::Point<Pixels>,
    bounds: Bounds<Pixels>,
    zoom: f32,
    scroll: Point,
) -> Option<WheelInput> {
    let zoom = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    };
    let position = Point::new(
        f32::from(event.position.x - bounds.origin.x) / zoom + scroll.x,
        f32::from(event.position.y - bounds.origin.y) / zoom + scroll.y,
    );
    // GPUI's delta is positive when the content should move down/right.
    let delta = Point::new(-f32::from(delta.x) / zoom, -f32::from(delta.y) / zoom);
    let finite = position.x.is_finite()
        && position.y.is_finite()
        && delta.x.is_finite()
        && delta.y.is_finite();
    finite.then_some(WheelInput {
        position,
        delta,
        modifiers: event.modifiers,
    })
}
