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
//!   [`NetService`] with no network access needed; XML documents (XHTML,
//!   `.xml`, `.svg`) go through the engine's XML parser like any `file:`
//!   load, or, when their root-relative URLs need mapping, as bytes with
//!   their XML content type ([`HeadlessPage::load_bytes`]).
//!
//! Compatibility reports made while a document is processed on this
//! thread (`ferrite_gfx::compat::report`) are collected per document.

use std::sync::Arc;

use ferrite_compositor::FrameParams;
use ferrite_compositor::software::{self, Rgba8Image};
use ferrite_engine::HeadlessPage;
use ferrite_gfx::compat;
use ferrite_gfx::test_font::AhemFont;
use ferrite_gfx::{Color, CompatLog, Point, Rect, Size};
use ferrite_net::{NetConfig, NetService};
use ferrite_paint::DisplayList;

use crate::compare::is_blank;
use crate::manifest::{Doc, Load};
use crate::paths::{ABOUT_BLANK, Locations};
use crate::source::{self, SourceKind};

/// The reftest viewport (WPT: 800×600).
pub const VIEWPORT: Size = Size {
    width: 800.0,
    height: 600.0,
};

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
    fn render(&mut self, doc: &Doc) -> Result<Rendered, String>;

    /// Whether the engine paints anything at all: the canary page, which
    /// must draw a box, did not come out blank. Renders that are blank on
    /// both sides of a comparison are only trusted when this holds.
    fn engine_paints(&self) -> bool;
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

/// The real renderer: `HeadlessPage` with the Ahem font, through the
/// software compositor.
pub struct EngineRenderer {
    locations: Locations,
    net: Arc<NetService>,
    font: Arc<AhemFont>,
    paints: bool,
}

impl EngineRenderer {
    /// Start a network service for `file:` loads and render the canary.
    pub fn new(locations: Locations) -> Result<Self, String> {
        let config = NetConfig {
            worker_threads: 1,
            ..NetConfig::default()
        };
        let net = NetService::new(config).map_err(|e| format!("network service: {e}"))?;
        let mut r = Self {
            locations,
            net,
            font: Arc::new(AhemFont),
            paints: false,
        };
        r.paints = r.canary().map(|i| !is_blank(&i)).unwrap_or(false);
        Ok(r)
    }

    /// Render the canary page.
    pub fn canary(&mut self) -> Result<Rgba8Image, String> {
        let base = self.locations.wpt_root_url().to_string();
        let mut page = self.page();
        page.load_html(CANARY_HTML, &base);
        let list = page.render();
        Ok(rasterize_with(&list, Point::ZERO, self.font.clone()))
    }

    fn page(&self) -> HeadlessPage {
        HeadlessPage::new(self.font.clone(), Some(self.net.clone()), VIEWPORT)
    }

    /// Load and paint one document; returns the display list and a note
    /// on preprocessing.
    pub fn display_list(
        &mut self,
        doc: &Doc,
    ) -> Result<(Arc<DisplayList>, Option<String>), String> {
        self.load_and_paint(doc).map(|p| (p.list, p.note))
    }

    /// Load and paint one document: the display list (the whole canvas),
    /// the root scroll position its navigation left (a `#fragment` in the
    /// id scrolls), and a note on preprocessing.
    pub fn load_and_paint(&mut self, doc: &Doc) -> Result<Painted, String> {
        let url = self
            .locations
            .url_for_id(&doc.id)
            .ok_or_else(|| format!("bad document id {}", doc.id))?;
        let mut page = self.page();
        let mut note = None;
        match doc.load {
            Load::Url if doc.id == ABOUT_BLANK => page.load_html("", ABOUT_BLANK),
            Load::Url => page.load_url(url.as_str())?,
            Load::PreprocessHtml | Load::PreprocessXhtml => {
                let path = self
                    .locations
                    .path_for_id(&doc.id)
                    .ok_or_else(|| format!("bad document id {}", doc.id))?;
                let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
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
        let list = page.render();
        let scroll = page.scroll_position();
        // The engine records its reports in the page's own log (each
        // document processed inside `CompatLog::scope` of that log), so
        // they never reach the harness's scope directly: re-report them
        // here, inside the run's scope, so they join the document's
        // "area: feature" list.
        for entry in page.compat().entries() {
            compat::report(entry.area, &entry.feature, &entry.detail);
        }
        Ok(Painted { list, scroll, note })
    }
}

/// A document loaded and painted by [`EngineRenderer::load_and_paint`].
pub struct Painted {
    pub list: Arc<DisplayList>,
    /// The root scroll position to composite the viewport at.
    pub scroll: Point,
    /// Preprocessing applied by the harness, if any.
    pub note: Option<String>,
}

impl Renderer for EngineRenderer {
    fn render(&mut self, doc: &Doc) -> Result<Rendered, String> {
        let log = CompatLog::new();
        let scope_url: Arc<str> = Arc::from(doc.id.as_str());
        let Painted { list, scroll, note } =
            log.scope(Some(scope_url), || self.load_and_paint(doc))?;
        let preprocessed = note;
        let image = rasterize_with(&list, scroll, self.font.clone());
        let mut compat: Vec<String> = log
            .entries()
            .iter()
            .map(|e| format!("{}: {}", e.area.as_str(), e.feature))
            .collect();
        compat.sort();
        compat.dedup();
        Ok(Rendered {
            compat,
            preprocessed,
            ..Rendered::new(image, list.items.len())
        })
    }

    fn engine_paints(&self) -> bool {
        self.paints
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
        let html = "<!DOCTYPE html><script>1</script><iframe></iframe><p>x</p>";
        std::fs::write(reftests.join("compat.html"), html).unwrap();
        let locations = Locations::new(&dir).unwrap();
        let mut renderer = EngineRenderer::new(locations).unwrap();
        for load in [Load::Url, Load::PreprocessHtml] {
            let doc = Doc {
                id: "ferrite/compat.html".into(),
                load,
            };
            let rendered = renderer.render(&doc).unwrap();
            for expected in [
                "script: script (not executed before Milestone 4)",
                "html: embedded content (iframe/object/embed) not rendered",
            ] {
                assert!(
                    rendered.compat.iter().any(|c| c == expected),
                    "{load:?}: {:?}",
                    rendered.compat
                );
            }
        }
        let _ = std::fs::remove_dir_all(dir);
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
