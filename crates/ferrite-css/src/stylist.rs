//! The public entry point of the style system: stylesheet management and
//! style resolution for a document.
//!
//! CONTRACT used by `ferrite-engine`, `ferrite-layout` and `ferrite-paint`.
//! The types and signatures below are agreed; additions are listed in the
//! Milestone 2 integration notes.
//!
//! # Restyle
//!
//! [`Stylist::restyle`] walks the document top-down, iteratively. After
//! the first full pass it visits only `DESCENDANT_STYLE_DIRTY` paths (plus
//! subtrees whose inherited values changed), keeping a counting Bloom
//! filter of the current element's ancestors so most descendant selectors
//! are rejected without walking up the tree. Elements are matched against
//! the rules bucketed in `CascadeData`, cascaded
//! ([`crate::cascade`]) and computed by [`properties::compute_style`].
//!
//! Siblings and cousins with identical matching inputs share one
//! `Arc<ComputedStyle>` through a small style sharing cache: same parent
//! style (by pointer; cousins only when both parents were styled in this
//! pass), same name, state, classes, `style`/`lang`/`dir` attributes and
//! presentational hints, equal ids unless no selector mentions them, and
//! the same set of matching "revalidation" selectors: every selector whose
//! result can differ between such elements (attribute selectors,
//! attribute-dependent, structural and form pseudo-classes, sibling
//! combinators, `:has()`). Elements with generated content and form
//! controls also need identical attributes (`attr()`, control rendering).
//! `tests/perf.rs` checks on real pages that elements sharing a style
//! have identical cascades.
//!
//! After computing a style, the old and new styles are compared group by
//! group: `LAYOUT_DIRTY` if a layout-affecting group changed,
//! `PAINT_DIRTY` if only paint-affecting values changed; `CHILDREN_DIRTY`
//! (on the parent) when the element's box type may have changed, and on
//! the element when its `::before`/`::after`/`::marker` boxes, or its
//! `::first-line`/`::first-letter`/`::placeholder` styles, appear or
//! disappear.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock};

use ferrite_dom::{
    Atom, Document, ElementData, ElementState, Namespace, NodeFlags, NodeId, QuirksMode, atoms,
};
use ferrite_gfx::{Size, TextMeasurer};

use crate::bloom::BloomFilter;
use crate::cascade::{
    self, CascadeData, CascadeEntry, OriginSheets, PSEUDO_ELEMENTS, RuleEntry, pseudo_index,
};
use crate::computed::{ComputedStyle, PseudoElement};
use crate::invalidation::{self, Invalidation, Scope};
use crate::matching::{MatchCaches, MatchingContext, matches_complex};
use crate::media::MediaList;
use crate::properties::{self, ApplicableDeclaration, ComputeContext, Origin, PropertyDeclaration};
use crate::rules::{self, CssRule, DeclarationBlock};
use crate::values::{Align, Content, Display, DisplayInside};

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

/// Font size of the initial font, the basis of font-relative units
/// outside elements (Media Queries 4 §1.3: "relative length units in media
/// queries are based on the initial value").
const INITIAL_FONT_SIZE: f32 = 16.0;

/// Relative units for a [`Device`] without an element: font-relative units
/// at the initial font size (the `ex`, `ch` and `lh` ratios media queries
/// use), viewport units from the device viewport.
struct DeviceUnits<'a>(&'a Device);

impl properties::numeric::UnitResolver for DeviceUnits<'_> {
    fn px_per(&self, unit: properties::numeric::LengthUnit) -> f32 {
        use properties::numeric::LengthUnit as U;
        let (w, h) = (
            self.0.viewport.width / 100.0,
            self.0.viewport.height / 100.0,
        );
        match unit {
            U::Px => 1.0,
            U::Em | U::Rem | U::Cap | U::Rcap | U::Ic | U::Ric => INITIAL_FONT_SIZE,
            U::Ex | U::Rex | U::Ch | U::Rch => INITIAL_FONT_SIZE / 2.0,
            U::Lh | U::Rlh => INITIAL_FONT_SIZE * 1.2,
            U::Vw | U::Vi => w,
            U::Vh | U::Vb => h,
            U::Vmin => w.min(h),
            U::Vmax => w.max(h),
        }
    }
}

/// Evaluate a `<length>` (CSS Values 4 §6, math functions such as
/// `calc()`, `min()`, `max()` and `clamp()` included) for `device`, the way
/// media queries and `<img sizes>` (HTML §4.8.4.3.11) evaluate lengths:
/// font-relative units use the initial font size (16px) and viewport units
/// the device's viewport. `None` unless `values` are exactly one
/// `<length>` (percentages are not lengths here). The result is finite.
pub fn eval_length(values: &[crate::syntax::ComponentValue], device: &Device) -> Option<f32> {
    use properties::input::Input;
    use properties::numeric::{Range, parse_length};
    let ctx = properties::ParserContext::default();
    let cx = properties::ParseCx {
        ctx: &ctx,
        quirky_length: false,
        quirky_color: false,
    };
    let mut i = Input::new(values);
    let len = parse_length(&mut i, &cx, Range::All).ok()?;
    i.expect_exhausted().ok()?;
    let px = len.compute_px(&DeviceUnits(device));
    px.is_finite().then_some(px)
}

/// A parsed stylesheet.
#[derive(Debug, Default)]
pub struct Stylesheet {
    /// URL the sheet came from (`None` for inline `<style>`).
    pub url: Option<Arc<str>>,
    pub origin: Option<Origin>,
    /// The rules, in order.
    pub(crate) rules: Vec<CssRule>,
    /// The `media` attribute of the `<link>`/`<style>` that owns the sheet.
    pub(crate) media: Option<MediaList>,
    pub(crate) uses_viewport_units: bool,
}

impl Stylesheet {
    /// Parse a stylesheet (CSS Syntax 3 §5.3.3 "parse a stylesheet" + rule
    /// grammars). Never fails: invalid parts are dropped per the error-recovery
    /// rules and reported to the compat log. Relative URLs resolve against
    /// `url`.
    pub fn parse(css: &str, url: Option<Arc<str>>, origin: Origin, quirks: bool) -> Self {
        let base = url.clone();
        Self::parse_with_base(css, url, base.as_deref(), origin, quirks)
    }

    /// [`Stylesheet::parse`] with an explicit base URL, for inline
    /// `<style>` sheets (`url` is `None`; `base_url` is the document base
    /// URL).
    pub fn parse_with_base(
        css: &str,
        url: Option<Arc<str>>,
        base_url: Option<&str>,
        origin: Origin,
        quirks: bool,
    ) -> Self {
        let parsed = rules::parse_sheet(css, base_url, quirks);
        Self {
            url,
            origin: Some(origin),
            rules: parsed.rules,
            media: None,
            uses_viewport_units: parsed.uses_viewport_units,
        }
    }

    /// Absolute URLs of `@import` rules (for the engine to fetch). Imports
    /// whose `supports()` condition is false are not listed (they are never
    /// fetched); imports of fetched sheets are listed by those sheets.
    pub fn import_urls(&self) -> Vec<Arc<str>> {
        self.rules
            .iter()
            .filter_map(|r| match r {
                CssRule::Import(i) if i.supports => Some(i.url.clone()),
                _ => None,
            })
            .collect()
    }

    /// Restrict the sheet to a media query list (the owner's `media`
    /// attribute). Evaluated against the [`Device`] at each cascade build,
    /// so device changes re-evaluate it.
    pub fn set_media(&mut self, media: MediaList) {
        self.media = if media.is_empty() { None } else { Some(media) };
    }

    /// The sheet's rules (devtools, CSSOM).
    pub fn rules(&self) -> &[CssRule] {
        &self.rules
    }
}

/// Computed styles for every element of a document, plus pseudo-elements.
/// Text nodes have no entry: they use their parent element's style.
///
/// Restyles keep an element's (and pseudo-element's) `Arc` when its
/// computed values did not change, so consumers can compare styles by
/// pointer ([`Arc::ptr_eq`]) to skip unchanged elements.
#[derive(Clone, Debug, Default)]
pub struct StyleMap {
    elements: Vec<Option<Arc<ComputedStyle>>>,
    /// Per node (by arena index): its pseudo-element styles, indexed by
    /// `pseudo_index` (allocated only for nodes that have one, so a lookup
    /// is two indexing operations and no hashing).
    pseudos: Vec<Option<Box<PseudoSlots>>>,
    /// Per node (by arena index): bit `pseudo_index(p)` is set when `p`
    /// has a style in `pseudos`.
    pseudo_bits: Vec<u8>,
}

/// One node's pseudo-element styles.
type PseudoSlots = [Option<Arc<ComputedStyle>>; PSEUDO_ELEMENTS.len()];

/// Bits of the pseudo-elements [`StyleMap::has_pseudo`] counts: every
/// pseudo-element except the `::selection` highlight, which never
/// generates or changes boxes (CSS Pseudo 4 §3).
fn box_pseudo_bits() -> u8 {
    !(1 << pseudo_index(PseudoElement::Selection))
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
        self.clear_pseudos_of(node);
    }

    fn pseudo_bits_of(&self, node: NodeId) -> u8 {
        self.pseudo_bits.get(node.index()).copied().unwrap_or(0)
    }

    /// Style for `::before`, `::after`, `::marker`, … if it generates a box.
    pub fn pseudo(&self, node: NodeId, pseudo: PseudoElement) -> Option<&Arc<ComputedStyle>> {
        if self.pseudo_bits_of(node) & (1 << pseudo_index(pseudo)) == 0 {
            return None;
        }
        self.pseudos
            .get(node.index())?
            .as_deref()?
            .get(pseudo_index(pseudo))?
            .as_ref()
    }

    /// Whether `node` has a style for any pseudo-element that can
    /// generate or change boxes (`::before`, `::after`, `::marker`,
    /// `::first-line`, `::first-letter`, `::placeholder`; not
    /// `::selection`). O(1): a per-node bit set.
    pub fn has_pseudo(&self, node: NodeId) -> bool {
        self.pseudo_bits_of(node) & box_pseudo_bits() != 0
    }

    pub fn set_pseudo(&mut self, node: NodeId, pseudo: PseudoElement, style: Arc<ComputedStyle>) {
        let i = node.index();
        if self.pseudo_bits.len() <= i {
            self.pseudo_bits.resize(i + 1, 0);
        }
        if self.pseudos.len() <= i {
            self.pseudos.resize_with(i + 1, || None);
        }
        let Some(slots) = self.pseudos.get_mut(i) else {
            return;
        };
        let slots = slots.get_or_insert_with(Default::default);
        if let Some(slot) = slots.get_mut(pseudo_index(pseudo)) {
            *slot = Some(style);
            if let Some(b) = self.pseudo_bits.get_mut(i) {
                *b |= 1 << pseudo_index(pseudo);
            }
        }
    }

    /// Remove one pseudo-element style.
    pub fn remove_pseudo(&mut self, node: NodeId, pseudo: PseudoElement) {
        let i = node.index();
        let Some(b) = self.pseudo_bits.get_mut(i) else {
            return;
        };
        *b &= !(1 << pseudo_index(pseudo));
        let empty = *b == 0;
        if let Some(entry) = self.pseudos.get_mut(i) {
            if empty {
                *entry = None;
            } else if let Some(slot) = entry
                .as_deref_mut()
                .and_then(|s| s.get_mut(pseudo_index(pseudo)))
            {
                *slot = None;
            }
        }
    }

    pub fn clear_pseudos_of(&mut self, node: NodeId) {
        let i = node.index();
        if let Some(b) = self.pseudo_bits.get_mut(i) {
            *b = 0;
        }
        if let Some(entry) = self.pseudos.get_mut(i) {
            *entry = None;
        }
    }

    /// Number of element styles stored.
    pub fn len(&self) -> usize {
        self.elements.iter().filter(|s| s.is_some()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.elements.iter().all(Option::is_none)
    }
}

/// Statistics for the performance overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestyleStats {
    pub elements_styled: u32,
    pub elements_reused: u32,
    pub rules_matched: u32,
}

/// Parse a built-in sheet. Its parse-time compat reports (values that are
/// parsed but not rendered, such as `content-visibility: hidden` for
/// `hidden=until-found`) describe the UA sheet, not the page being
/// styled when the sheet is first needed, so they go to a private log.
fn ua_sheet(css: &str, quirks: bool) -> Arc<Stylesheet> {
    ferrite_gfx::compat::CompatLog::new().scope(None, || {
        let parsed = rules::parse_sheet_with(css, None, quirks, true);
        Arc::new(Stylesheet {
            url: None,
            origin: Some(Origin::UserAgent),
            rules: parsed.rules,
            media: None,
            uses_viewport_units: parsed.uses_viewport_units,
        })
    })
}

static UA_SHEET: LazyLock<Arc<Stylesheet>> =
    LazyLock::new(|| ua_sheet(properties::user_agent_stylesheet(), false));

static QUIRKS_SHEET: LazyLock<Arc<Stylesheet>> =
    LazyLock::new(|| ua_sheet(properties::quirks_mode_stylesheet(), true));

/// Maximum size of the style sharing cache.
const SHARING_CACHE_SIZE: usize = 32;

/// A parsed `style` attribute, cached per element.
#[derive(Debug)]
struct StyleAttr {
    source: Box<str>,
    block: Arc<DeclarationBlock>,
}

/// Holds the UA, user and author stylesheets of one document and resolves styles.
pub struct Stylist {
    device: Device,
    author: Vec<Arc<Stylesheet>>,
    user: Vec<Arc<Stylesheet>>,
    imports: HashMap<Arc<str>, Arc<Stylesheet>>,
    /// `None` until built (or after a sheet/device change).
    cascade: Option<CascadeData>,
    /// The next restyle must restyle every element.
    force_full: bool,
    style_attrs: HashMap<NodeId, StyleAttr>,
    /// Some `style` attribute uses viewport units.
    style_attr_viewport_units: bool,
    caches: MatchCaches,
    /// Bit per node (arena index): the element's style or one of its
    /// pseudo-elements' resolved a viewport-percentage length when last
    /// computed. A resize that changes no media query result restyles
    /// only these elements (and what inherits from them).
    viewport_dependent: Vec<u64>,
    /// The viewport size changed since the last restyle.
    viewport_changed: bool,
}

fn bit_set(bits: &mut Vec<u64>, i: usize, on: bool) {
    let w = i / 64;
    if bits.len() <= w {
        if !on {
            return;
        }
        bits.resize(w + 1, 0);
    }
    if let Some(word) = bits.get_mut(w) {
        if on {
            *word |= 1 << (i % 64);
        } else {
            *word &= !(1 << (i % 64));
        }
    }
}

impl std::fmt::Debug for Stylist {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stylist")
            .field("device", &self.device)
            .field("author_sheets", &self.author.len())
            .field("user_sheets", &self.user.len())
            .field("imports", &self.imports.len())
            .field("built", &self.cascade.is_some())
            .finish()
    }
}

impl Stylist {
    /// A stylist with the UA stylesheet loaded.
    pub fn new(device: Device) -> Self {
        Self {
            device,
            author: Vec::new(),
            user: Vec::new(),
            imports: HashMap::new(),
            cascade: None,
            force_full: true,
            style_attrs: HashMap::new(),
            style_attr_viewport_units: false,
            caches: MatchCaches::new(),
            viewport_dependent: Vec::new(),
            viewport_changed: false,
        }
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    /// Change the media environment (resize, DPR change, color scheme).
    /// Invalidates styles whose media queries change result.
    pub fn set_device(&mut self, device: Device) {
        if device == self.device {
            return;
        }
        let old = std::mem::replace(&mut self.device, device);
        let Some(c) = &self.cascade else {
            return;
        };
        if c.media_changed(&self.device) {
            self.cascade = None;
            self.force_full = true;
            return;
        }
        if old.prefers_dark != self.device.prefers_dark {
            // `color-scheme`-dependent computed values.
            self.force_full = true;
        }
        if old.viewport != self.device.viewport
            && (c.uses_viewport_units || self.style_attr_viewport_units)
        {
            // Viewport-relative lengths are absolutized at computed-value
            // time: the elements whose styles resolved one restyle.
            self.viewport_changed = true;
        }
    }

    /// Replace the author stylesheets (document order: `<link>`/`<style>`).
    pub fn set_author_sheets(&mut self, sheets: Vec<Arc<Stylesheet>>) {
        if same_sheets(&self.author, &sheets) {
            return;
        }
        self.author = sheets;
        self.invalidate_sheets();
    }

    /// User stylesheets (per-site user CSS, Milestone 7).
    pub fn set_user_sheets(&mut self, sheets: Vec<Arc<Stylesheet>>) {
        if same_sheets(&self.user, &sheets) {
            return;
        }
        self.user = sheets;
        self.invalidate_sheets();
    }

    /// Provide a fetched `@import`ed sheet. It is spliced in place of every
    /// `@import` of `url` (cycles and nesting beyond 16 levels are ignored).
    pub fn provide_import(&mut self, url: &str, sheet: Arc<Stylesheet>) {
        self.imports.insert(Arc::from(url), sheet);
        self.invalidate_sheets();
    }

    /// Force a full restyle (and cascade rebuild) on the next
    /// [`restyle`](Self::restyle).
    pub fn invalidate_sheets(&mut self) {
        self.cascade = None;
        self.force_full = true;
    }

    fn ensure_cascade(&mut self, quirks: bool) {
        if self.cascade.as_ref().is_some_and(|c| c.quirks == quirks) {
            return;
        }
        let mut ua: Vec<Arc<Stylesheet>> = vec![UA_SHEET.clone()];
        if quirks {
            ua.push(QUIRKS_SHEET.clone());
        }
        let origins = [
            OriginSheets {
                origin: Origin::UserAgent,
                sheets: &ua,
            },
            OriginSheets {
                origin: Origin::User,
                sheets: &self.user,
            },
            OriginSheets {
                origin: Origin::Author,
                sheets: &self.author,
            },
        ];
        self.cascade = Some(CascadeData::build(
            &origins,
            &self.imports,
            &self.device,
            quirks,
        ));
        self.force_full = true;
    }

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
        fonts: &dyn TextMeasurer,
    ) -> RestyleStats {
        let quirks = doc.quirks_mode() == QuirksMode::Quirks;
        self.ensure_cascade(quirks);
        let root_element = doc.document_element();
        let full = std::mem::take(&mut self.force_full)
            || root_element.is_some_and(|r| styles.get(r).is_none());
        if full {
            // Drop cached `style` attributes of elements that no longer exist
            // in the tree (bounded growth).
            self.style_attrs.clear();
            self.style_attr_viewport_units = false;
            self.viewport_dependent.clear();
        } else if std::mem::take(&mut self.viewport_changed) {
            for (w, word) in self.viewport_dependent.iter().enumerate() {
                let mut bits = *word;
                while bits != 0 {
                    let b = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let index = w * 64 + b;
                    if let Some(n) = u32::try_from(index + 1).ok().and_then(NodeId::from_u32)
                        && doc.get(n).is_some()
                    {
                        doc.mark_dirty(n, NodeFlags::STYLE_DIRTY);
                    }
                }
            }
        }
        self.viewport_changed = false;
        self.caches.clear();
        let Some(cascade) = self.cascade.as_ref() else {
            return RestyleStats::default();
        };
        let mut pass = RestylePass {
            doc,
            cascade,
            device: &self.device,
            fonts,
            quirks,
            caches: &mut self.caches,
            style_attrs: &mut self.style_attrs,
            style_attr_viewport_units: &mut self.style_attr_viewport_units,
            viewport_dependent: &mut self.viewport_dependent,
            stats: RestyleStats::default(),
            bloom: BloomFilter::new(),
            restyled: vec![false; doc.len()],
            sharing: VecDeque::with_capacity(SHARING_CACHE_SIZE),
            marks: Vec::new(),
            clears: Vec::new(),
            root_font_size: root_element
                .and_then(|r| styles.get(r))
                .map_or_else(|| ComputedStyle::initial().font_size(), |s| s.font_size()),
            matched: Vec::new(),
        };
        pass.run(styles, full);
        let RestylePass {
            stats,
            marks,
            clears,
            ..
        } = pass;
        for n in clears {
            doc.clear_node_flags(
                n,
                NodeFlags::STYLE_DIRTY | NodeFlags::DESCENDANT_STYLE_DIRTY,
            );
        }
        let root = doc.root();
        doc.clear_node_flags(
            root,
            NodeFlags::STYLE_DIRTY | NodeFlags::DESCENDANT_STYLE_DIRTY,
        );
        for (n, f) in marks {
            doc.mark_dirty(n, f);
        }
        stats
    }

    /// Invalidate after `element`'s [`ElementState`] changed from `old` to
    /// `new` (hover, focus, ...). Marks `STYLE_DIRTY` only on the elements
    /// whose matching can change: the element itself when a rule's subject
    /// depends on a changed bit, descendants for descendant/child
    /// combinators, later siblings for `+`/`~`, ancestors for `:has()`.
    pub fn invalidate_state_change(
        &mut self,
        doc: &mut Document,
        element: NodeId,
        old: ElementState,
        new: ElementState,
    ) {
        if old == new {
            return;
        }
        // Without compiled rules the next restyle is a full one anyway.
        let Some(c) = &self.cascade else { return };
        let quirks = doc.quirks_mode() == QuirksMode::Quirks;
        let (direct, has) = c.invalidation.state_change(doc, element, old, new);
        invalidation::apply(doc, element, &direct, quirks);
        invalidation::apply_has(doc, element, &has, quirks);
    }

    /// Invalidate after an attribute of `element` changed (`local_name` is
    /// the attribute's local name; `old`/`new` are `None` when absent). `id`
    /// and `class` changes consult the id/class invalidation maps; other
    /// attributes only matter if some attribute selector names them (or
    /// they are the `style` attribute or a presentational hint).
    pub fn invalidate_attribute_change(
        &mut self,
        doc: &mut Document,
        element: NodeId,
        local_name: &Atom,
        old: Option<&str>,
        new: Option<&str>,
    ) {
        if old == new {
            return;
        }
        let Some(c) = &self.cascade else { return };
        let quirks = doc.quirks_mode() == QuirksMode::Quirks;
        let (mut direct, has) = c
            .invalidation
            .attribute_change(local_name, old, new, quirks);
        let lower = Atom::from_ascii_lowercase(local_name);
        if lower == atoms::STYLE {
            direct.merge(&Invalidation::scope(Scope::SELF));
        }
        direct.merge(&Invalidation::scope(presentational_attribute_scope(
            doc, element, &lower,
        )));
        invalidation::apply(doc, element, &direct, quirks);
        invalidation::apply_has(doc, element, &has, quirks);
    }

    /// Invalidate after `parent`'s children list changed: inserted nodes
    /// need styles, and structural pseudo-classes (`:nth-child`, `:empty`,
    /// `:first-child`, ...), sibling combinators and `:has()` may change for
    /// siblings and ancestors. Also call it after a text child's data
    /// changes: `:empty`, `:dir(auto)` and `<textarea>`'s
    /// `:placeholder-shown` depend on text.
    pub fn invalidate_children_change(&mut self, doc: &mut Document, parent: NodeId) {
        let quirks = doc.quirks_mode() == QuirksMode::Quirks;
        let children: Vec<NodeId> = doc.element_children(parent).collect();
        // Inserted (or moved) subtrees: every element in them needs a style
        // for its new position.
        let subtree = Invalidation::scope(Scope::SELF | Scope::DESCENDANTS);
        for &c in &children {
            if doc.node(c).flags.contains(NodeFlags::STYLE_DIRTY) {
                invalidation::apply(doc, c, &subtree, quirks);
            }
        }
        if doc.is_element(parent) {
            invalidation::apply(doc, parent, &Invalidation::scope(Scope::SELF), quirks);
        }
        // Quirks mode: the margin-collapsing hints of the children of body,
        // td and th depend on their siblings (HTML §15.3.9), so a child-list
        // change restyles every child, matching selectors or not.
        if quirks
            && doc.element(parent).is_some_and(|d| {
                d.name.ns == Namespace::Html
                    && [atoms::BODY, atoms::TD, atoms::TH].contains(&d.name.local)
            })
        {
            let own = Invalidation::scope(Scope::SELF);
            for &child in &children {
                invalidation::apply(doc, child, &own, quirks);
            }
        }
        let Some(c) = &self.cascade else { return };
        let (direct, has) = c.invalidation.children_change();
        if !direct.is_empty() {
            // Only the child list changed: an element whose own subject
            // features match no structural selector keeps its matching.
            for &child in &children {
                invalidation::apply_unchanged(doc, child, &direct, quirks);
            }
            if doc.is_element(parent) {
                invalidation::apply_unchanged(doc, parent, &direct, quirks);
            }
        }
        if !has.is_empty() {
            for &child in &children {
                invalidation::apply(doc, child, &has, quirks);
            }
            if doc.is_element(parent) {
                invalidation::apply(doc, parent, &has, quirks);
                invalidation::apply_has(doc, parent, &has, quirks);
            }
        }
    }

    /// `@font-face` rules collected from all sheets (Milestone 10 loads them).
    pub fn font_faces(&self) -> Vec<FontFaceRule> {
        if let Some(c) = &self.cascade {
            return c.font_faces.clone();
        }
        let origins = [
            OriginSheets {
                origin: Origin::User,
                sheets: &self.user,
            },
            OriginSheets {
                origin: Origin::Author,
                sheets: &self.author,
            },
        ];
        CascadeData::build(&origins, &self.imports, &self.device, false).font_faces
    }

    /// Every declaration that applies to `element` (or one of its
    /// pseudo-elements), in ascending cascade priority, with its origin,
    /// layer, importance, specificity and source. For devtools and tests;
    /// this is exactly the list [`restyle`](Self::restyle) hands to
    /// [`properties::compute_style`].
    pub fn applicable_declarations(
        &mut self,
        doc: &Document,
        element: NodeId,
        pseudo: Option<PseudoElement>,
    ) -> Vec<CascadeEntry> {
        let quirks = doc.quirks_mode() == QuirksMode::Quirks;
        self.ensure_cascade(quirks);
        let Some(c) = &self.cascade else {
            return Vec::new();
        };
        let Some(data) = doc.element(element) else {
            return Vec::new();
        };
        let mut caches = MatchCaches::new();
        let mut cx = MatchingContext::new(doc, &mut caches);
        let map = match pseudo {
            None => &c.element,
            Some(p) => match c.pseudos.get(pseudo_index(p)) {
                Some(m) => m,
                None => return Vec::new(),
            },
        };
        let mut matched = Vec::new();
        CascadeData::collect(map, element, data, &mut cx, None, &mut matched);
        cascade::sort_matched(&mut matched);
        let (hints, attr) = if pseudo.is_none() {
            let hints = properties::presentational_hints(doc, element);
            let attr = style_attribute(data)
                .map(|s| rules::parse_style_attribute(s, doc.base_url.as_deref(), quirks).0);
            (hints, attr)
        } else {
            (Vec::new(), None)
        };
        cascade::describe(&matched, &hints, attr.as_ref())
    }
}

fn same_sheets(a: &[Arc<Stylesheet>], b: &[Arc<Stylesheet>]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| Arc::ptr_eq(x, y))
}

/// The `style` attribute of an HTML, SVG or MathML element.
fn style_attribute(d: &ElementData) -> Option<&str> {
    if matches!(
        d.name.ns,
        Namespace::Html | Namespace::Svg | Namespace::MathMl
    ) {
        d.get_attr(&atoms::STYLE)
    } else {
        None
    }
}

/// Scope to restyle when a presentational attribute changes (HTML §15.3):
/// table attributes also map onto cells, `<body>` colors onto links.
fn presentational_attribute_scope(doc: &Document, e: NodeId, lower: &Atom) -> Scope {
    const SELF_ATTRS: &[&str] = &[
        "align",
        "valign",
        "bgcolor",
        "background",
        "color",
        "face",
        "size",
        "width",
        "height",
        "border",
        "hspace",
        "vspace",
        "nowrap",
        "hidden",
        "dir",
        "lang",
        "type",
        "start",
        "value",
        "clear",
        "noshade",
        "marginwidth",
        "marginheight",
        "leftmargin",
        "topmargin",
        "rightmargin",
        "bottommargin",
        "cols",
        "rows",
        "span",
        "char",
        "frame",
        "rules",
        "cellspacing",
        "cellpadding",
        "bordercolor",
    ];
    let Some(d) = doc.element(e) else {
        return Scope::NONE;
    };
    if !SELF_ATTRS.contains(&lower.as_str())
        && !matches!(lower.as_str(), "text" | "link" | "vlink" | "alink")
    {
        return Scope::NONE;
    }
    let local = &d.name.local;
    if d.name.ns == Namespace::Html {
        if *local == atoms::BODY && matches!(lower.as_str(), "text" | "link" | "vlink" | "alink") {
            // Link colors apply to every link in the document.
            return Scope::SELF | Scope::DESCENDANTS;
        }
        if [
            atoms::TABLE,
            atoms::TBODY,
            atoms::THEAD,
            atoms::TFOOT,
            atoms::TR,
            atoms::COLGROUP,
        ]
        .contains(local)
        {
            return Scope::SELF | Scope::DESCENDANTS;
        }
    }
    Scope::SELF
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Force {
    None,
    /// Restyle the direct children.
    Children,
    /// Restyle the whole subtree.
    Subtree,
}

struct Frame {
    node: NodeId,
    next_child: Option<NodeId>,
    style: Option<Arc<ComputedStyle>>,
    force: Force,
    /// The children's box parent is a flex or grid container.
    flex_parent: bool,
    /// The node's non-inherited values changed: children that took one of
    /// them through `inherit` ([`ComputedStyle::inherits_reset`]) are
    /// restyled, and so on down the chain.
    reset_changed: bool,
    /// The node's `align-items` or `justify-items` changed: children whose
    /// `align-self`/`justify-self` is `auto` are restyled
    /// ([`depends_on_parent_items`]).
    items_changed: bool,
    pushed: bool,
}

/// An element's pseudo-element styles.
type PseudoStyles = Vec<(PseudoElement, Arc<ComputedStyle>)>;

struct Candidate {
    element: NodeId,
    parent: NodeId,
    parent_style: Arc<ComputedStyle>,
    flex_parent: bool,
    style: Arc<ComputedStyle>,
    hints: Vec<PropertyDeclaration>,
    revalidation: Option<Vec<(u32, u32)>>,
    pseudos: Vec<(PseudoElement, Arc<ComputedStyle>)>,
    /// The styles resolved viewport-percentage lengths.
    viewport: bool,
}

struct RestylePass<'a> {
    doc: &'a Document,
    cascade: &'a CascadeData,
    device: &'a Device,
    fonts: &'a dyn TextMeasurer,
    quirks: bool,
    caches: &'a mut MatchCaches,
    style_attrs: &'a mut HashMap<NodeId, StyleAttr>,
    style_attr_viewport_units: &'a mut bool,
    viewport_dependent: &'a mut Vec<u64>,
    stats: RestyleStats,
    bloom: BloomFilter,
    /// Elements restyled in this pass (by arena index).
    restyled: Vec<bool>,
    sharing: VecDeque<Candidate>,
    /// Dirty bits to set after the pass.
    marks: Vec<(NodeId, NodeFlags)>,
    /// Nodes whose style dirty bits to clear after the pass.
    clears: Vec<NodeId>,
    root_font_size: f32,
    /// Scratch buffer for matched rules.
    matched: Vec<&'a RuleEntry>,
}

/// Attributes that affect style outside selectors and hints: the `style`
/// attribute, and the inherited `lang`/`xml:lang`/`dir` (`:lang()`,
/// `:dir()` and their descendants). Attribute selectors and
/// attribute-dependent pseudo-classes are re-checked by revalidation.
fn same_style_affecting_attributes(a: &ElementData, b: &ElementData) -> bool {
    a.get_attr(&atoms::STYLE) == b.get_attr(&atoms::STYLE)
        && a.get_attr(&atoms::LANG) == b.get_attr(&atoms::LANG)
        && a.get_attr(&atoms::DIR) == b.get_attr(&atoms::DIR)
        && a.get_attr_ns(&Namespace::Xml, &atoms::LANG)
            == b.get_attr_ns(&Namespace::Xml, &atoms::LANG)
}

fn is_form_control(d: &ElementData) -> bool {
    d.name.ns == Namespace::Html
        && [
            atoms::INPUT,
            atoms::SELECT,
            atoms::TEXTAREA,
            atoms::BUTTON,
            atoms::OPTION,
            atoms::OPTGROUP,
            atoms::FIELDSET,
            atoms::PROGRESS,
            atoms::METER,
        ]
        .contains(&d.name.local)
}

fn is_flex_or_grid(d: Display) -> bool {
    matches!(
        d,
        Display::Normal {
            inside: DisplayInside::Flex | DisplayInside::Grid,
            ..
        }
    )
}

fn is_list_item(d: Display) -> bool {
    matches!(
        d,
        Display::Normal {
            list_item: true,
            ..
        }
    )
}

/// How a style change affects later stages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Change {
    None,
    Paint,
    Layout,
}

fn group_change<T: PartialEq>(a: &Arc<T>, b: &Arc<T>) -> bool {
    !Arc::ptr_eq(a, b) && **a != **b
}

/// Equal computed values, comparing shared groups by pointer first.
fn same_style(a: &Arc<ComputedStyle>, b: &Arc<ComputedStyle>) -> bool {
    Arc::ptr_eq(a, b)
        || (a.pseudo == b.pseudo
            && a.inherits_reset == b.inherits_reset
            && !group_change(&a.font, &b.font)
            && !group_change(&a.inherited, &b.inherited)
            && !group_change(&a.custom, &b.custom)
            && !group_change(&a.box_, &b.box_)
            && !group_change(&a.spacing, &b.spacing)
            && !group_change(&a.border, &b.border)
            && !group_change(&a.background, &b.background)
            && !group_change(&a.text_reset, &b.text_reset)
            && !group_change(&a.flex_grid, &b.flex_grid)
            && !group_change(&a.content, &b.content))
}

/// Compare two styles group by group.
fn style_change(old: &ComputedStyle, new: &ComputedStyle) -> Change {
    let mut change = Change::None;
    let mut bump = |c: Change| {
        if c > change {
            change = c;
        }
    };
    if group_change(&old.font, &new.font)
        || group_change(&old.spacing, &new.spacing)
        || group_change(&old.flex_grid, &new.flex_grid)
        || group_change(&old.content, &new.content)
    {
        return Change::Layout;
    }
    if group_change(&old.inherited, &new.inherited) {
        // Paint-only inherited values.
        let mut o = (*old.inherited).clone();
        let n = &*new.inherited;
        o.color = n.color;
        o.text_shadow = n.text_shadow.clone();
        o.visibility = n.visibility;
        o.cursor = n.cursor.clone();
        o.pointer_events = n.pointer_events;
        o.caret_color = n.caret_color;
        o.accent_color = n.accent_color;
        o.image_rendering = n.image_rendering;
        o.text_underline_offset = n.text_underline_offset.clone();
        o.text_underline_position = n.text_underline_position;
        o.text_decoration_skip_ink = n.text_decoration_skip_ink;
        bump(if o == *n {
            Change::Paint
        } else {
            Change::Layout
        });
    }
    if group_change(&old.box_, &new.box_) {
        let mut o = (*old.box_).clone();
        let n = &*new.box_;
        o.opacity = n.opacity;
        o.transform = n.transform.clone();
        o.transform_origin = n.transform_origin.clone();
        o.mix_blend_mode = n.mix_blend_mode;
        o.isolation_isolate = n.isolation_isolate;
        o.filter = n.filter.clone();
        o.z_index = n.z_index.clone();
        o.user_select = n.user_select;
        o.individual_transforms = n.individual_transforms.clone();
        o.clip = n.clip;
        o.clip_path = n.clip_path.clone();
        bump(if o == *n {
            Change::Paint
        } else {
            Change::Layout
        });
    }
    if group_change(&old.border, &new.border) {
        let geometry = |b: &crate::computed::BorderGroup| {
            b.sides
                .iter()
                .map(|s| (s.width, s.style))
                .collect::<Vec<_>>()
        };
        bump(if geometry(&old.border) == geometry(&new.border) {
            Change::Paint
        } else {
            Change::Layout
        });
    }
    if group_change(&old.background, &new.background) {
        bump(Change::Paint);
    }
    if group_change(&old.text_reset, &new.text_reset) {
        let (o, n) = (&old.text_reset, &new.text_reset);
        bump(
            if o.unicode_bidi == n.unicode_bidi && o.text_overflow == n.text_overflow {
                Change::Paint
            } else {
                Change::Layout
            },
        );
    }
    change
}

/// Whether any non-inherited value differs. A child that copies one with
/// `inherit` (Cascade 4 §7.3.1) is computed from it.
fn reset_values_changed(old: &ComputedStyle, new: &ComputedStyle) -> bool {
    group_change(&old.box_, &new.box_)
        || group_change(&old.spacing, &new.spacing)
        || group_change(&old.border, &new.border)
        || group_change(&old.background, &new.background)
        || group_change(&old.text_reset, &new.text_reset)
        || group_change(&old.flex_grid, &new.flex_grid)
        || group_change(&old.content, &new.content)
}

/// Whether the `align-items` or `justify-items` children copy into an
/// `auto` `align-self`/`justify-self` differ (Box Alignment 3 §6.1, §6.2).
fn parent_items_changed_by(old: &ComputedStyle, new: &ComputedStyle) -> bool {
    let (o, n) = (&old.flex_grid, &new.flex_grid);
    !Arc::ptr_eq(o, n)
        && (o.align_items != n.align_items
            || o.align_items_safe != n.align_items_safe
            || o.justify_items != n.justify_items
            || o.justify_items_safe != n.justify_items_safe)
}

/// Whether the style takes its `align-self` or `justify-self` from the
/// parent's `align-items`/`justify-items`: either replaced already
/// (`*_self_auto`), or still `auto` because the parent's value is `normal`
/// (a later `align-items` change then reaches it too).
fn depends_on_parent_items(style: &ComputedStyle) -> bool {
    let fg = &style.flex_grid;
    fg.align_self_auto
        || fg.justify_self_auto
        || fg.align_self == Align::Auto
        || fg.justify_self == Align::Auto
}

/// Whether the box type may have changed (box tree rebuild for the parent).
fn box_type_changed(old: &ComputedStyle, new: &ComputedStyle) -> bool {
    old.box_.display != new.box_.display
        || old.box_.position != new.box_.position
        || old.box_.float != new.box_.float
}

impl<'a> RestylePass<'a> {
    fn run(&mut self, styles: &mut StyleMap, full: bool) {
        let doc = self.doc;
        let root = doc.root();
        let mut stack = vec![Frame {
            node: root,
            next_child: doc.first_child(root),
            style: None,
            force: if full { Force::Subtree } else { Force::None },
            flex_parent: false,
            reset_changed: false,
            items_changed: false,
            pushed: false,
        }];
        while let Some(top) = stack.last_mut() {
            let Some(child) = top.next_child else {
                if let Some(f) = stack.pop()
                    && f.pushed
                    && let Some(d) = doc.element(f.node)
                {
                    self.bloom.pop_element(d);
                }
                continue;
            };
            top.next_child = doc.next_sibling(child);
            let parent = top.node;
            let parent_force = top.force;
            let flex_parent = top.flex_parent;
            let parent_reset_changed = top.reset_changed;
            let parent_items_changed = top.items_changed;
            let parent_style = top.style.clone();
            let node = doc.node(child);
            let flags = node.flags;
            if flags.intersects(NodeFlags::STYLE_DIRTY | NodeFlags::DESCENDANT_STYLE_DIRTY) {
                self.clears.push(child);
            }
            let Some(data) = node.as_element() else {
                continue;
            };
            let old = styles.get(child).cloned();
            let needs_style = parent_force != Force::None
                || flags.contains(NodeFlags::STYLE_DIRTY)
                || old.as_ref().is_none_or(|o| {
                    (parent_reset_changed && o.inherits_reset)
                        || (parent_items_changed && depends_on_parent_items(o))
                });
            if !needs_style && !flags.contains(NodeFlags::DESCENDANT_STYLE_DIRTY) {
                continue;
            }
            let is_root = parent == root;
            let mut child_force = if parent_force == Force::Subtree {
                Force::Subtree
            } else {
                Force::None
            };
            let mut reset_changed = false;
            let mut items_changed = false;
            let style = if needs_style {
                let new = self.style_element(
                    child,
                    data,
                    parent,
                    parent_style.as_ref(),
                    flex_parent,
                    is_root,
                    old.as_ref(),
                    styles,
                );
                match &old {
                    None => child_force = Force::Subtree,
                    Some(o) => {
                        if !Arc::ptr_eq(o, &new) {
                            reset_changed = reset_values_changed(o, &new);
                            items_changed = parent_items_changed_by(o, &new);
                            if group_change(&o.font, &new.font)
                                || group_change(&o.inherited, &new.inherited)
                                || group_change(&o.custom, &new.custom)
                            {
                                child_force = child_force.max(Force::Children);
                            }
                            if is_flex_or_grid(o.display()) != is_flex_or_grid(new.display())
                                || (new.display() == Display::Contents
                                    && parent_force >= Force::Children)
                            {
                                child_force = child_force.max(Force::Children);
                            }
                            if is_root && o.font_size() != new.font_size() {
                                child_force = Force::Subtree;
                            }
                        }
                    }
                }
                if is_root {
                    self.root_font_size = new.font_size();
                }
                self.record_changes(child, parent, old.as_ref(), &new);
                if old.as_ref().is_none_or(|o| !Arc::ptr_eq(o, &new)) {
                    styles.set(child, new.clone());
                }
                new
            } else {
                match old {
                    Some(o) => o,
                    None => continue,
                }
            };
            if (child_force != Force::None
                || reset_changed
                || items_changed
                || flags.contains(NodeFlags::DESCENDANT_STYLE_DIRTY))
                && doc.first_child(child).is_some()
            {
                self.bloom.push_element(data);
                let child_flex = if style.display() == Display::Contents {
                    flex_parent
                } else {
                    is_flex_or_grid(style.display())
                };
                stack.push(Frame {
                    node: child,
                    next_child: doc.first_child(child),
                    style: Some(style),
                    force: child_force,
                    flex_parent: child_flex,
                    reset_changed,
                    items_changed,
                    pushed: true,
                });
            }
        }
    }

    fn record_changes(
        &mut self,
        e: NodeId,
        parent: NodeId,
        old: Option<&Arc<ComputedStyle>>,
        new: &Arc<ComputedStyle>,
    ) {
        let Some(old) = old else {
            self.marks.push((e, NodeFlags::LAYOUT_DIRTY));
            return;
        };
        if Arc::ptr_eq(old, new) {
            return;
        }
        match style_change(old, new) {
            Change::Layout => {
                self.marks.push((e, NodeFlags::LAYOUT_DIRTY));
                if box_type_changed(old, new) {
                    self.marks
                        .push((parent, NodeFlags::CHILDREN_DIRTY | NodeFlags::LAYOUT_DIRTY));
                }
            }
            Change::Paint => self.marks.push((e, NodeFlags::PAINT_DIRTY)),
            Change::None => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn style_element(
        &mut self,
        e: NodeId,
        data: &'a ElementData,
        parent: NodeId,
        parent_style: Option<&Arc<ComputedStyle>>,
        flex_parent: bool,
        is_root: bool,
        old: Option<&Arc<ComputedStyle>>,
        styles: &mut StyleMap,
    ) -> Arc<ComputedStyle> {
        let doc = self.doc;
        if let Some(i) = self.restyled.get_mut(e.index()) {
            *i = true;
        }
        // An unchanged style keeps its `Arc` (consumers compare pointers).
        let keep = |new: Arc<ComputedStyle>| match old {
            Some(o) if same_style(o, &new) => o.clone(),
            _ => new,
        };
        let old_pseudos: Vec<(PseudoElement, Arc<ComputedStyle>)> = PSEUDO_ELEMENTS
            .iter()
            .filter_map(|&p| styles.pseudo(e, p).map(|s| (p, s.clone())))
            .collect();
        let hints = properties::presentational_hints(doc, e);

        // Style sharing.
        if let Some(ps) = parent_style
            && !is_root
            && let Some((style, pseudos, viewport)) =
                self.find_shared(e, data, parent, ps, flex_parent, &hints)
        {
            self.stats.elements_reused += 1;
            bit_set(self.viewport_dependent, e.index(), viewport);
            self.apply_pseudos(e, &old_pseudos, &pseudos, styles);
            return keep(style);
        }

        self.stats.elements_styled += 1;
        let style_attr = self.style_attr_block(e, data);
        let mut matched = std::mem::take(&mut self.matched);
        matched.clear();
        {
            let cascade = self.cascade;
            let mut cx = MatchingContext::new(doc, self.caches);
            CascadeData::collect(
                &cascade.element,
                e,
                data,
                &mut cx,
                Some(&self.bloom),
                &mut matched,
            );
        }
        cascade::sort_matched(&mut matched);
        self.stats.rules_matched = self
            .stats
            .rules_matched
            .saturating_add(u32::try_from(matched.len()).unwrap_or(u32::MAX));
        let mut decls: Vec<ApplicableDeclaration<'_>> = Vec::with_capacity(matched.len() * 4);
        cascade::applicable_declarations(&matched, &hints, style_attr.as_deref(), &mut decls);
        let ctx = ComputeContext {
            viewport: self.device.viewport,
            root_font_size: if is_root {
                ComputedStyle::initial().font_size()
            } else {
                self.root_font_size
            },
            fonts: self.fonts,
            quirks: self.quirks,
            is_root,
            element: Some((doc, e)),
            prefers_dark: self.device.prefers_dark,
            device_pixel_ratio: self.device.device_pixel_ratio,
        };
        let (computed, own_viewport) = properties::compute::compute_style_tracked(
            &decls,
            parent_style.map(|s| &**s),
            flex_parent,
            &ctx,
        );
        let style = keep(Arc::new(computed));
        drop(decls);
        self.matched = matched;

        let (pseudos, pseudo_viewport) = self.pseudo_styles(e, data, &style, is_root);
        self.apply_pseudos(e, &old_pseudos, &pseudos, styles);
        let viewport = own_viewport || pseudo_viewport;
        bit_set(self.viewport_dependent, e.index(), viewport);

        if let Some(ps) = parent_style
            && !is_root
        {
            if self.sharing.len() >= SHARING_CACHE_SIZE {
                self.sharing.pop_back();
            }
            self.sharing.push_front(Candidate {
                element: e,
                parent,
                parent_style: ps.clone(),
                flex_parent,
                style: style.clone(),
                hints,
                revalidation: None,
                pseudos,
                viewport,
            });
        }
        style
    }

    /// Store an element's new pseudo-element styles and record box changes.
    ///
    /// Pseudo-elements have no nodes: layout keeps their styles in the
    /// boxes it builds for them, so any change of a pseudo-element's
    /// computed values marks the element `LAYOUT_DIRTY` (paint-only
    /// changes included), even when the element's own style is unchanged.
    /// Unchanged pseudo-element styles keep their `Arc`.
    fn apply_pseudos(
        &mut self,
        e: NodeId,
        old: &[(PseudoElement, Arc<ComputedStyle>)],
        new: &[(PseudoElement, Arc<ComputedStyle>)],
        styles: &mut StyleMap,
    ) {
        let mut changed = false;
        let mut boxes_changed = false;
        for &p in &PSEUDO_ELEMENTS {
            let o = old.iter().find(|(q, _)| *q == p).map(|(_, s)| s);
            let n = new.iter().find(|(q, _)| *q == p).map(|(_, s)| s);
            match (o, n) {
                (None, None) => {}
                (Some(_), None) | (None, Some(_)) => {
                    if matches!(
                        p,
                        PseudoElement::Before
                            | PseudoElement::After
                            | PseudoElement::Marker
                            | PseudoElement::FirstLine
                            | PseudoElement::FirstLetter
                            | PseudoElement::Placeholder
                    ) {
                        boxes_changed = true;
                    }
                    changed = true;
                }
                (Some(o), Some(n)) => {
                    if same_style(o, n) {
                        // Keep the stored `Arc`.
                        continue;
                    }
                    changed = true;
                }
            }
            match n {
                Some(s) => styles.set_pseudo(e, p, s.clone()),
                None => styles.remove_pseudo(e, p),
            }
        }
        if boxes_changed {
            self.marks
                .push((e, NodeFlags::CHILDREN_DIRTY | NodeFlags::LAYOUT_DIRTY));
        } else if changed {
            self.marks.push((e, NodeFlags::LAYOUT_DIRTY));
        }
    }

    fn style_attr_block(&mut self, e: NodeId, data: &ElementData) -> Option<Arc<DeclarationBlock>> {
        let src = style_attribute(data)?;
        if let Some(c) = self.style_attrs.get(&e)
            && &*c.source == src
        {
            return Some(c.block.clone());
        }
        let (block, vw) =
            rules::parse_style_attribute(src, self.doc.base_url.as_deref(), self.quirks);
        if vw {
            *self.style_attr_viewport_units = true;
        }
        let block = Arc::new(block);
        self.style_attrs.insert(
            e,
            StyleAttr {
                source: src.into(),
                block: block.clone(),
            },
        );
        Some(block)
    }

    /// Styles of the pseudo-elements of `e` that exist.
    fn pseudo_styles(
        &mut self,
        e: NodeId,
        data: &ElementData,
        style: &Arc<ComputedStyle>,
        is_root: bool,
    ) -> (PseudoStyles, bool) {
        let doc = self.doc;
        let mut out = Vec::new();
        let mut viewport = false;
        let list_item = is_list_item(style.display());
        for &p in &PSEUDO_ELEMENTS {
            let Some(map) = self.cascade.pseudos.get(pseudo_index(p)) else {
                continue;
            };
            let is_marker = p == PseudoElement::Marker;
            if is_marker && !list_item {
                continue;
            }
            if map.is_empty() && !is_marker {
                continue;
            }
            if p == PseudoElement::Placeholder
                && !(data.name.ns == Namespace::Html
                    && (data.name.local == atoms::INPUT || data.name.local == atoms::TEXTAREA))
            {
                continue;
            }
            let mut matched: Vec<&RuleEntry> = Vec::new();
            {
                let mut cx = MatchingContext::new(doc, self.caches);
                CascadeData::collect(map, e, data, &mut cx, Some(&self.bloom), &mut matched);
            }
            if matched.is_empty() && !is_marker {
                continue;
            }
            cascade::sort_matched(&mut matched);
            let mut decls = Vec::new();
            cascade::applicable_declarations(&matched, &[], None, &mut decls);
            let ctx = ComputeContext {
                viewport: self.device.viewport,
                root_font_size: if is_root {
                    style.font_size()
                } else {
                    self.root_font_size
                },
                fonts: self.fonts,
                quirks: self.quirks,
                is_root: false,
                element: Some((doc, e)),
                prefers_dark: self.device.prefers_dark,
                device_pixel_ratio: self.device.device_pixel_ratio,
            };
            let (mut ps, vp) = properties::compute::compute_style_tracked(
                &decls,
                Some(style),
                is_flex_or_grid(style.display()),
                &ctx,
            );
            viewport |= vp;
            ps.pseudo = Some(p);
            if matches!(p, PseudoElement::Before | PseudoElement::After)
                && matches!(ps.content.content, Content::None | Content::Normal)
            {
                continue;
            }
            out.push((p, Arc::new(ps)));
        }
        (out, viewport)
    }

    /// The revalidation selectors matching `e`, as sorted `(order,
    /// selector index)` pairs: comparable between elements whose
    /// attributes differ (different attribute buckets are visited).
    ///
    /// The Bloom filter holds the ancestors of the element being styled; it
    /// is also valid for sharing candidates, whose parent style is the same
    /// `Arc`: siblings have the same ancestors, and cousins' parents only
    /// share a style after the cache verified equal names, ids and
    /// classes up the chain.
    fn revalidation(&mut self, e: NodeId, data: &ElementData) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        if self.cascade.revalidation.is_empty() {
            return out;
        }
        let bloom = &self.bloom;
        let mut cx = MatchingContext::new(self.doc, self.caches);
        self.cascade
            .revalidation
            .for_each_candidate(data, self.quirks, |entry| {
                if bloom.might_match(&entry.ancestor_hashes)
                    && entry
                        .selector()
                        .is_some_and(|s| matches_complex(s, e, &mut cx))
                {
                    out.push((entry.order, entry.index));
                }
            });
        out.sort_unstable();
        out
    }

    /// Equal ids, or ids no selector mentions (reference lists, headings
    /// and anchors carry unique ids that no rule uses).
    fn ids_equivalent(&self, a: &ElementData, b: &ElementData) -> bool {
        if a.id == b.id {
            return true;
        }
        let referenced = |d: &ElementData| {
            d.id.as_ref()
                .is_some_and(|id| self.cascade.invalidation.references_id(id, self.quirks))
        };
        !referenced(a) && !referenced(b)
    }

    fn find_shared(
        &mut self,
        e: NodeId,
        data: &ElementData,
        parent: NodeId,
        parent_style: &Arc<ComputedStyle>,
        flex_parent: bool,
        hints: &[PropertyDeclaration],
    ) -> Option<(Arc<ComputedStyle>, PseudoStyles, bool)> {
        let doc = self.doc;
        let mut own_revalidation: Option<Vec<(u32, u32)>> = None;
        for i in 0..self.sharing.len() {
            let candidate_element = {
                let Some(c) = self.sharing.get(i) else { break };
                if !Arc::ptr_eq(&c.parent_style, parent_style) || c.flex_parent != flex_parent {
                    continue;
                }
                if c.parent != parent {
                    // Cousins: both parents must have been (re)styled in this
                    // pass, so their equal styles imply equal ancestors.
                    let restyled =
                        |n: NodeId| self.restyled.get(n.index()).copied().unwrap_or(false);
                    if !restyled(c.parent) || !restyled(parent) {
                        continue;
                    }
                }
                let Some(cd) = doc.element(c.element) else {
                    continue;
                };
                if cd.name.ns != data.name.ns
                    || cd.name.local != data.name.local
                    || cd.state != data.state
                    || !self.ids_equivalent(cd, data)
                    || cd.classes != data.classes
                    || c.hints.as_slice() != hints
                    || !same_style_affecting_attributes(cd, data)
                {
                    continue;
                }
                // `attr()` (generated content) and form-control rendering
                // read attributes directly: those need identical attributes.
                let attr_sensitive = !c.pseudos.is_empty()
                    || c.style.content.content != Content::Normal
                    || is_form_control(data);
                if attr_sensitive && cd.attrs != data.attrs {
                    continue;
                }
                c.element
            };
            if !self.cascade.revalidation.is_empty() {
                if own_revalidation.is_none() {
                    own_revalidation = Some(self.revalidation(e, data));
                }
                if self
                    .sharing
                    .get(i)
                    .is_some_and(|c| c.revalidation.is_none())
                {
                    let Some(cd) = doc.element(candidate_element) else {
                        continue;
                    };
                    let r = self.revalidation(candidate_element, cd);
                    if let Some(c) = self.sharing.get_mut(i) {
                        c.revalidation = Some(r);
                    }
                }
                if self
                    .sharing
                    .get(i)
                    .is_none_or(|c| c.revalidation != own_revalidation)
                {
                    continue;
                }
            }
            let c = self.sharing.get(i)?;
            return Some((c.style.clone(), c.pseudos.clone(), c.viewport));
        }
        None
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
