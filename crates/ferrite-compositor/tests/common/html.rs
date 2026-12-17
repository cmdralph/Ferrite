//! Pages written in HTML, laid out and painted by the engine
//! (`HeadlessPage`), and composited three ways: the uncapped software
//! backend (the reference), and the driver with the capabilities of the GPUI
//! backend over a software backend, with the budget of a real window.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use ferrite_compositor::software::{
    Rgba8Image, SoftwareCompositor, SoftwareRasterizer, diff_images,
};
use ferrite_compositor::{
    Capabilities, CompositeStats, Compositor, Driver, FrameParams, RasterLayer,
};
use ferrite_engine::HeadlessPage;
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Color, CornerRadii, Rect, Size, Transform2D};
use ferrite_paint::{
    BlendMode, Border, BoxShadow, ConicGradient, DisplayItem, DisplayList, Filter, GlyphRun,
    ImageData, ImageKey, ImageRendering, LinearGradient, RadialGradient, StackingContext,
};

/// What the GPUI backend declares.
pub fn gpui_capabilities() -> Capabilities {
    #[cfg(feature = "gpui")]
    {
        ferrite_compositor::gpui_backend::GPUI_CAPABILITIES
    }
    #[cfg(not(feature = "gpui"))]
    {
        Capabilities {
            scale_transforms: true,
            per_side_solid_borders: true,
            pixelated_images: true,
            ..Capabilities::NONE
        }
    }
}

/// The window sizes of the brief, in CSS px, all at scale 2.
pub const WINDOWS: [(f32, f32); 4] = [
    (1280.0, 800.0),
    (1512.0, 860.0),
    (1920.0, 1080.0),
    (2560.0, 1440.0),
];
pub const SCALE: f32 = 2.0;

/// A solid PNG as a `data:` URL (cached per size: encoding is slow).
pub fn png_url(width: u32, height: u32) -> String {
    static CACHE: OnceLock<std::sync::Mutex<HashMap<(u32, u32), String>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(url) = cache.lock().unwrap().get(&(width, height)) {
        return url.clone();
    }
    let mut img = image::RgbaImage::new(width, height);
    // Bands, so that a scaled photo is not a flat colour.
    for (x, y, p) in img.enumerate_pixels_mut() {
        let band = ((x * 8 / width.max(1)) + (y * 6 / height.max(1))) % 2;
        *p = if band == 0 {
            image::Rgba([200, 30, 40, 255])
        } else {
            image::Rgba([40, 90, 200, 255])
        };
    }
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    let url = format!("data:image/png;base64,{}", base64(&out.into_inner()));
    cache.lock().unwrap().insert((width, height), url.clone());
    url
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len() / 3 * 4 + 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Lay out and paint `html` for a window of `width` x `height` CSS px.
pub fn paint(html: &str, width: f32, height: f32) -> Arc<DisplayList> {
    let mut page = HeadlessPage::new(Arc::new(AhemFont), None, Size::new(width, height));
    page.set_device_pixel_ratio(SCALE);
    page.load_html(html, "https://example.test/");
    page.render()
}

pub fn params(width: f32, height: f32) -> FrameParams {
    FrameParams {
        viewport: Rect::new(0.0, 0.0, width, height),
        scale: SCALE,
        clear_color: Color::WHITE,
    }
}

/// The reference: everything drawn by the software backend itself, under no
/// work cap at all, and nothing simplified.
pub fn reference(list: &DisplayList, p: &FrameParams) -> Rgba8Image {
    struct NoFallback;
    impl ferrite_compositor::FallbackRasterizer for NoFallback {
        fn rasterize(
            &mut self,
            _: &[DisplayItem],
            _: &std::collections::BTreeMap<ImageKey, Arc<ImageData>>,
            _: &Transform2D,
            _: Rect,
            _: f32,
        ) -> Option<RasterLayer> {
            None
        }
    }
    let mut c = SoftwareCompositor::new(Arc::new(AhemFont));
    c.set_work_cap(u64::MAX / 4);
    Driver::new().composite(list, p, &HashMap::new(), &mut c, &mut NoFallback);
    assert!(!c.work_refused(), "the reference simplified something");
    c.take_pixmap()
        .map(|pm| Rgba8Image::from_pixmap(&pm))
        .unwrap_or_else(|| Rgba8Image::new(1, 1))
}

/// A software backend that declares the capabilities of the GPUI backend:
/// the driver sends what GPUI cannot draw to the fallback rasterizer.
pub struct GpuiLike(pub SoftwareCompositor);

impl GpuiLike {
    pub fn new() -> Self {
        Self(SoftwareCompositor::new(Arc::new(AhemFont)))
    }
    pub fn image(&self) -> Rgba8Image {
        self.0
            .pixmap()
            .map(Rgba8Image::from_pixmap)
            .unwrap_or_else(|| Rgba8Image::new(1, 1))
    }
}

impl Compositor for GpuiLike {
    fn capabilities(&self) -> Capabilities {
        gpui_capabilities()
    }
    fn begin_frame(&mut self, params: &FrameParams) {
        self.0.begin_frame(params);
    }
    fn end_frame(&mut self) {
        self.0.end_frame();
    }
    fn fill_rect(&mut self, rect: Rect, radii: &CornerRadii, color: Color) {
        self.0.fill_rect(rect, radii, color);
    }
    fn draw_border(&mut self, border: &Border) {
        self.0.draw_border(border);
    }
    fn draw_linear_gradient(&mut self, g: &LinearGradient) {
        self.0.draw_linear_gradient(g);
    }
    fn draw_radial_gradient(&mut self, g: &RadialGradient) {
        self.0.draw_radial_gradient(g);
    }
    fn draw_conic_gradient(&mut self, g: &ConicGradient) {
        self.0.draw_conic_gradient(g);
    }
    fn draw_box_shadow(&mut self, s: &BoxShadow) {
        self.0.draw_box_shadow(s);
    }
    fn draw_glyphs(&mut self, run: &GlyphRun) {
        self.0.draw_glyphs(run);
    }
    fn draw_image(
        &mut self,
        key: ImageKey,
        image: &Arc<ImageData>,
        rect: Rect,
        clip: Rect,
        radii: &CornerRadii,
        rendering: ImageRendering,
    ) {
        self.0.draw_image(key, image, rect, clip, radii, rendering);
    }
    fn push_clip(&mut self, rect: Rect, radii: &CornerRadii) {
        self.0.push_clip(rect, radii);
    }
    fn pop_clip(&mut self) {
        self.0.pop_clip();
    }
    fn push_transform(&mut self, t: &Transform2D) {
        self.0.push_transform(t);
    }
    fn pop_transform(&mut self) {
        self.0.pop_transform();
    }
    fn push_viewport_transform(&mut self, scroll: ferrite_gfx::Point) {
        self.0.push_viewport_transform(scroll);
    }
    fn push_group(&mut self, bounds: Rect, opacity: f32, blend: BlendMode, filters: &[Filter]) {
        self.0.push_group(bounds, opacity, blend, filters);
    }
    fn pop_group(&mut self) {
        self.0.pop_group();
    }
    fn draw_layer(&mut self, id: u64, layer: &RasterLayer, dest: Rect, opacity: f32) {
        self.0.draw_layer(id, layer, dest, opacity);
    }
}

/// One surface of a window: a driver and its fallback rasterizer, kept from
/// frame to frame as the browser keeps them.
pub struct Window {
    pub driver: Driver,
    pub raster: SoftwareRasterizer,
}

impl Window {
    pub fn new() -> Self {
        Self {
            driver: Driver::new(),
            raster: SoftwareRasterizer::new(Arc::new(AhemFont)),
        }
    }

    pub fn frame(&mut self, list: &DisplayList, p: &FrameParams) -> (Rgba8Image, CompositeStats) {
        let mut backend = GpuiLike::new();
        let stats = self
            .driver
            .composite(list, p, &HashMap::new(), &mut backend, &mut self.raster);
        (backend.image(), stats)
    }
}

/// `list` with a rotating 20x20 box (a spinner) painted before everything
/// else, at `angle`: its layer changes every frame, the page's never.
pub fn with_spinner(list: &DisplayList, angle: f32) -> DisplayList {
    let mut out = DisplayList::new(list.canvas_size, list.canvas_color);
    let r = Rect::new(8.0, 8.0, 20.0, 20.0);
    out.push(DisplayItem::PushStackingContext(StackingContext {
        bounds: r,
        transform: Transform2D::translation(-18.0, -18.0)
            .then(&Transform2D::rotation(angle))
            .then(&Transform2D::translation(18.0, 18.0)),
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        filters: vec![],
        id: 0x5b1,
        fixed: false,
        isolate: false,
    }));
    out.push(DisplayItem::Rect {
        rect: r,
        radii: CornerRadii::ZERO,
        color: Color::from_rgba8(30, 30, 30, 255),
    });
    out.push(DisplayItem::PopStackingContext);
    out.items.extend(list.items.iter().cloned());
    out.images = list.images.clone();
    out
}

/// The differences between a driver frame and the reference: the number of
/// pixels more than `tolerance` apart, and the worst channel difference.
pub fn compare(reference: &Rgba8Image, frame: &Rgba8Image, tolerance: u8) -> (u64, u8) {
    let d = diff_images(reference, frame, tolerance);
    assert!(!d.size_mismatch, "sizes differ");
    (d.differing_pixels, d.max_channel_delta)
}
