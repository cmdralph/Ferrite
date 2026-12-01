//! The public entry point of the style system: stylesheet management and
//! style resolution for a document.
//!
//! CONTRACT used by `ferrite-engine`, `ferrite-layout` and `ferrite-paint`.
//! The types and signatures below are agreed. PLACEHOLDER bodies give every
//! element its initial style until Milestone 2 replaces them.

use std::collections::HashMap;
use std::sync::Arc;

use ferrite_dom::{Document, NodeData, NodeId};
use ferrite_gfx::{Size, TextMeasurer};

use crate::computed::{ComputedStyle, PseudoElement};
use crate::properties::Origin;

/// Media-query evaluation environment (Media Queries 4).
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    /// Viewport size in CSS px.
    pub viewport: Size,
    /// Device pixels per CSS px.
    pub device_pixel_ratio: f32,
    pub prefers_dark: bool,
    pub prefers_reduced_motion: bool,
    /// `screen` (default) or `print`.
    pub media_type_print: bool,
}

impl Default for Device {
    fn default() -> Self {
        Self {
            viewport: Size::new(1280.0, 800.0),
            device_pixel_ratio: 1.0,
            prefers_dark: false,
            prefers_reduced_motion: false,
            media_type_print: false,
        }
    }
}

/// A parsed stylesheet.
#[derive(Debug, Default)]
pub struct Stylesheet {
    /// URL the sheet came from (`None` for inline `<style>`).
    pub url: Option<Arc<str>>,
    pub origin: Option<Origin>,
}

impl Stylesheet {
    /// Parse a stylesheet (CSS Syntax 3 §5.3.3 "parse a stylesheet" + rule
    /// grammars). Never fails: invalid parts are dropped per the error-recovery
    /// rules and reported to the compat log.
    pub fn parse(_css: &str, url: Option<Arc<str>>, origin: Origin, _quirks: bool) -> Self {
        Self {
            url,
            origin: Some(origin),
        }
    }

    /// Absolute URLs of `@import` rules (for the engine to fetch).
    pub fn import_urls(&self) -> Vec<Arc<str>> {
        Vec::new()
    }
}

/// Computed styles for every element of a document, plus pseudo-elements.
/// Text nodes have no entry: they use their parent element's style.
#[derive(Clone, Debug, Default)]
pub struct StyleMap {
    elements: Vec<Option<Arc<ComputedStyle>>>,
    pseudos: HashMap<(NodeId, PseudoElement), Arc<ComputedStyle>>,
}

impl StyleMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, node: NodeId) -> Option<&Arc<ComputedStyle>> {
        self.elements.get(node.index()).and_then(Option::as_ref)
    }

    pub fn set(&mut self, node: NodeId, style: Arc<ComputedStyle>) {
        let i = node.index();
        if self.elements.len() <= i {
            self.elements.resize(i + 1, None);
        }
        if let Some(slot) = self.elements.get_mut(i) {
            *slot = Some(style);
        }
    }

    pub fn remove(&mut self, node: NodeId) {
        if let Some(slot) = self.elements.get_mut(node.index()) {
            *slot = None;
        }
        self.pseudos.retain(|(n, _), _| *n != node);
    }

    /// Style for `::before`, `::after`, `::marker`, … if it generates a box.
    pub fn pseudo(&self, node: NodeId, pseudo: PseudoElement) -> Option<&Arc<ComputedStyle>> {
        self.pseudos.get(&(node, pseudo))
    }

    pub fn set_pseudo(&mut self, node: NodeId, pseudo: PseudoElement, style: Arc<ComputedStyle>) {
        self.pseudos.insert((node, pseudo), style);
    }

    pub fn clear_pseudos_of(&mut self, node: NodeId) {
        self.pseudos.retain(|(n, _), _| *n != node);
    }
}

/// Statistics for the performance overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestyleStats {
    pub elements_styled: u32,
    pub elements_reused: u32,
    pub rules_matched: u32,
}

/// Holds the UA, user and author stylesheets of one document and resolves styles.
pub struct Stylist {
    device: Device,
    author: Vec<Arc<Stylesheet>>,
}

impl Stylist {
    /// A stylist with the UA stylesheet loaded.
    pub fn new(device: Device) -> Self {
        Self {
            device,
            author: Vec::new(),
        }
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    /// Change the media environment (resize, DPR change, color scheme).
    /// Invalidates styles whose media queries change result.
    pub fn set_device(&mut self, device: Device) {
        self.device = device;
    }

    /// Replace the author stylesheets (document order: `<link>`/`<style>`).
    pub fn set_author_sheets(&mut self, sheets: Vec<Arc<Stylesheet>>) {
        self.author = sheets;
    }

    /// User stylesheets (per-site user CSS, Milestone 7).
    pub fn set_user_sheets(&mut self, _sheets: Vec<Arc<Stylesheet>>) {}

    /// Provide a fetched `@import`ed sheet.
    pub fn provide_import(&mut self, _url: &str, _sheet: Arc<Stylesheet>) {}

    /// Bring `styles` up to date with `doc`: restyle every element whose
    /// `STYLE_DIRTY` / `DESCENDANT_STYLE_DIRTY` bits are set (or all
    /// elements after a sheet/device change), compute pseudo-element styles,
    /// mark affected nodes `LAYOUT_DIRTY` when their style changed in a
    /// layout-affecting way (`PAINT_DIRTY` otherwise), and clear the style
    /// dirty bits.
    pub fn restyle(
        &mut self,
        doc: &mut Document,
        styles: &mut StyleMap,
        _fonts: &dyn TextMeasurer,
    ) -> RestyleStats {
        let mut stats = RestyleStats::default();
        let root = doc.root();
        let ids: Vec<NodeId> = doc.descendants(root).collect();
        for id in ids {
            if let NodeData::Element(_) = &doc.node(id).data {
                let parent_style = doc
                    .parent_element(id)
                    .and_then(|p| styles.get(p))
                    .cloned();
                let style = match parent_style {
                    Some(p) => ComputedStyle::inherit_from(&p),
                    None => ComputedStyle::initial(),
                };
                styles.set(id, Arc::new(style));
                stats.elements_styled += 1;
            }
        }
        doc.clear_dirty(
            root,
            ferrite_dom::NodeFlags::STYLE_DIRTY | ferrite_dom::NodeFlags::DESCENDANT_STYLE_DIRTY,
        );
        stats
    }

    /// `@font-face` rules collected from all sheets (Milestone 10 loads them).
    pub fn font_faces(&self) -> Vec<FontFaceRule> {
        Vec::new()
    }
}

/// A parsed `@font-face` rule.
#[derive(Clone, Debug, PartialEq)]
pub struct FontFaceRule {
    pub family: Arc<str>,
    /// Absolute URLs in preference order, with optional `format()` hints.
    pub sources: Vec<(Arc<str>, Option<Arc<str>>)>,
    pub weight: (u16, u16),
    pub italic: bool,
}
