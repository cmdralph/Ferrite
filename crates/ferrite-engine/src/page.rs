//! A [`Page`]: one document and everything derived from it — styles, the
//! layout tree, decoded images, subresource loading — plus the rendering
//! update (restyle → layout → paint) that turns it into display lists.
//!
//! Everything here runs on the engine thread. Fetches and decodes are
//! started through the [`Loader`] and their completions come back through
//! [`Page::fetch_done`] and [`Page::decoded`].
//!
//! The page is shared single-threaded state ([`PageRef`]): the engine and
//! the document's script runtime both reach it. Every change to the
//! document after the first discovery pass arrives through the DOM's
//! mutation journal and is applied by [`Page::apply_mutations`]
//! (`mutations`): style invalidation and resource discovery are
//! incremental.

use std::cell::{Ref, RefCell, RefMut};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use encoding_rs::Encoding;
use ferrite_css::properties::Origin;
use ferrite_css::values::{ContentItem, Cursor, Display, ImageValue, Overflow};
use ferrite_css::{Device, MediaList, PseudoElement, StyleMap, Stylesheet, Stylist};
use ferrite_dom::{Document, ElementState, Namespace, NodeData, NodeFlags, NodeId, atoms};
use ferrite_gfx::compat::{CompatArea, report};
use ferrite_gfx::{ImageData, ImageKey, Point, Rect, Size, TextMeasurer};
use ferrite_layout::fragment::{BoxFragment, Fragment};
use ferrite_layout::{HitTestResult, ImageResources, LayoutContext, LayoutTree, LoadedImage};
use ferrite_net::{
    Bytes, CacheMode, Canceller, Destination, NetError, Referrer, ReferrerPolicy, Request,
    Response, Site,
};
use ferrite_paint::{DisplayItem, DisplayList, PaintContext, build_display_list};
use url::Url;

use crate::images::{DecodeError, Decoded, image_key_for_url};
use crate::loader::{
    DecodeOutput, Keepalive, Loader, MAX_FAVICON_BYTES, MAX_IMAGE_BYTES, MAX_KEEPALIVE_BYTES,
    MAX_SCRIPT_BYTES, MAX_SCRIPT_FETCH_BYTES, MAX_STYLESHEET_BYTES, SinkMode,
};
use crate::messages::{CursorKind, EngineEvent, SecurityState};
use crate::script::Console;
use crate::script::loading::ScriptState;
use crate::script::parse::{LoadPhase, ParserState};
use crate::srcset::select_image_source;

mod mutations;
mod objects;
pub(crate) use objects::ObjectState;

/// Linked + inline style sheets per document.
const MAX_SHEETS: usize = 1024;
/// `@import`ed sheets per document.
const MAX_IMPORTS: usize = 256;
/// `@import` nesting depth.
const MAX_IMPORT_DEPTH: u32 = 16;
/// Distinct images fetched per document.
const MAX_IMAGES: usize = 4096;
/// Decoded image memory per document.
const MAX_DECODED_BYTES: usize = 1 << 30;
/// Rendering waits at most this long for render-blocking style sheets
/// (HTML §8.4.? "render-blocking": the UA may unblock rendering).
pub(crate) const RENDER_BLOCK_TIMEOUT: Duration = Duration::from_secs(3);
/// CSS users remembered per image URL (for invalidation on arrival).
const MAX_CSS_USERS: usize = 4096;
/// Failed subresources remembered per document.
const MAX_FAILED: usize = 512;
/// Bound on ancestor chains (hover, active, links).
const MAX_CHAIN: usize = 4096;

static NEXT_PAGE_ID: AtomicU64 = AtomicU64::new(1);

/// What kind of document a page holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DocKind {
    Html,
    Text,
    Image,
    /// A `ferrite:` page.
    Internal,
    /// A generated error or crash page.
    Error,
    /// `about:blank`.
    Blank,
}

/// A keepalive script fetch of a page: its request body size and, with a
/// network service, its handle.
struct KeepaliveEntry {
    handle: Option<Keepalive>,
    bytes: usize,
}

/// Services every page of a tab shares.
#[derive(Clone)]
pub(crate) struct PageEnv {
    pub text: Arc<dyn TextMeasurer>,
    pub loader: Loader,
}

/// Everything needed to create a page.
pub(crate) struct PageInit {
    pub doc: Document,
    pub url: Url,
    pub kind: DocKind,
    pub security: SecurityState,
    /// Title for documents without `<title>` (text and image documents).
    pub title_override: Option<String>,
    /// From the `Referrer-Policy` response header.
    pub referrer_policy: Option<ReferrerPolicy>,
    /// The image document's own bytes (already fetched by navigation).
    pub prefetched: Option<(Url, Bytes)>,
    pub cache_mode: CacheMode,
    pub device: Device,
    /// The document's character encoding (HTML "document's character
    /// encoding"): the environment encoding of its style sheets.
    pub encoding: &'static Encoding,
    /// Scripting is enabled for the document (HTML §8.1 "scripting is
    /// enabled"): the engine has a script engine and the document may run
    /// script.
    pub scripting: bool,
    /// The HTML parser, when the document is still being parsed (only with
    /// scripting: without it, documents are parsed completely before the
    /// page is created).
    pub parser: Option<ParserState>,
}

/// The page shared between the engine and the document's script runtime:
/// script natives reach the page synchronously from inside JavaScript
/// calls, and they only receive the realm, so the page is shared
/// single-threaded state.
///
/// Invariant: a borrow of the page is never held across a call into
/// JavaScript. JavaScript is entered only from code that holds no borrow
/// (the script runtime takes what it needs, releases the borrow, runs the
/// script, then borrows again), so [`PageRef::borrow_mut`] cannot fail in
/// engine code, and natives use [`PageRef::try_borrow_mut`] and throw if
/// the invariant were ever broken.
#[derive(Clone)]
pub(crate) struct PageRef(Rc<RefCell<Page>>);

impl PageRef {
    pub(crate) fn new(page: Page) -> Self {
        Self(Rc::new(RefCell::new(page)))
    }

    /// Shared access. Panics if the page is mutably borrowed, which the
    /// invariant above rules out.
    pub(crate) fn borrow(&self) -> Ref<'_, Page> {
        self.0.borrow()
    }

    /// Exclusive access. Panics if the page is borrowed, which the
    /// invariant above rules out.
    pub(crate) fn borrow_mut(&self) -> RefMut<'_, Page> {
        self.0.borrow_mut()
    }

    /// Shared access, or `None` while the page is mutably borrowed (for
    /// natives).
    pub(crate) fn try_borrow(&self) -> Option<Ref<'_, Page>> {
        self.0.try_borrow().ok()
    }

    /// Exclusive access, or `None` while the page is borrowed (for
    /// natives).
    pub(crate) fn try_borrow_mut(&self) -> Option<RefMut<'_, Page>> {
        self.0.try_borrow_mut().ok()
    }
}

#[derive(Debug)]
enum SheetSource {
    Inline,
    Linked { url: Arc<str> },
}

/// One `<style>`, `<link rel=stylesheet>` or `xml-stylesheet` processing
/// instruction, kept in tree order.
#[derive(Debug)]
struct SheetSlot {
    /// Stable id (pending fetches refer to it; slots come and go as the
    /// document changes).
    id: u64,
    /// The owner node.
    node: NodeId,
    source: SheetSource,
    /// The owner's `media` attribute. The sheet carries it too
    /// ([`Stylesheet::set_media`]), so the stylist re-evaluates it on
    /// device changes.
    media: Option<MediaList>,
    /// The sheet's disabled flag (CSSOM §6.1.1): set when a titled sheet
    /// is not in the preferred set (CSSOM §6.2 "add a CSS style sheet"),
    /// and by `HTMLStyleElement.disabled`. A disabled sheet takes no part
    /// in the cascade and blocks nothing. A sheet reprocessed for new text
    /// is a new one; a changed `media`, `type` or `title` keeps the flag.
    disabled: bool,
    sheet: Option<Arc<Stylesheet>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageState {
    Fetching,
    Decoding,
    Ready { width: u32, height: u32 },
    Failed,
}

#[derive(Debug)]
struct ImageEntry {
    key: ImageKey,
    state: ImageState,
    /// `<img>` elements waiting for this request to finish, each with the
    /// id of the request it made ([`ImgBinding::request`]). Emptied when
    /// the request finishes: a finished request needs nobody.
    imgs: HashMap<NodeId, u64>,
    /// Elements whose computed style references the URL, and whether the
    /// use affects layout (`list-style-image`, `content`) or only paint.
    css_users: Vec<(NodeId, bool)>,
    css: bool,
}

/// An `<img>`'s current request (HTML §4.8.4.3 "current request"). It
/// outlives the element's time in the document: leaving the document is not
/// a relevant mutation, so a pending request still finishes and fires its
/// event, and inserting the element again starts nothing while the source
/// is unchanged. Bindings are only made for elements that were in the
/// document, so they are bounded by the document's nodes.
#[derive(Clone, Debug)]
struct ImgBinding {
    /// The selected source: the resolved URL, or the selected text when it
    /// is empty or does not parse (an `error` was queued for it).
    source: Arc<str>,
    /// `source` is a URL requested through [`Page::images`], and the
    /// element is in its [`ImageEntry::imgs`] until it finishes.
    requested: bool,
    density: f32,
    /// Unique per request. A queued event whose request is not the
    /// element's current one is dropped (HTML §4.8.4.3 "update the image
    /// data" step 10: abort the previous request).
    request: u64,
}

/// The `load` (`ok`) or `error` event due at an `<img>` for one request.
#[derive(Clone, Copy, Debug)]
struct ImgEvent {
    request: u64,
    ok: bool,
}

/// How a pending style sheet blocks the document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SheetBlocking {
    /// Render-blocking (HTML §4.2.4 "implicitly potentially
    /// render-blocking": parser-inserted, before `<body>`).
    render: bool,
    /// HTML §4.2 "contributes a script-blocking style sheet":
    /// parser-inserted, enabled and matching its media when inserted.
    scripts: bool,
}

#[derive(Debug)]
enum Pending {
    Sheet {
        /// [`SheetSlot::id`].
        slot: u64,
        blocking: SheetBlocking,
    },
    Import {
        url: Arc<str>,
        depth: u32,
        chain: Vec<Arc<str>>,
        blocking: SheetBlocking,
        /// The importing sheet's encoding (the imported sheet's
        /// environment encoding, CSS Syntax 3 §3.2).
        environment: &'static Encoding,
    },
    /// The source of a classic script (`crate::script::loading`).
    Script {
        node: NodeId,
        url: Arc<str>,
        /// The fallback encoding: the `charset` attribute's, else the
        /// document's.
        encoding: &'static Encoding,
    },
    Image {
        url: Arc<str>,
    },
    /// The resource of an `<object>` ([`objects`]).
    Object {
        node: NodeId,
        url: Arc<str>,
        type_attr: Option<String>,
    },
    Favicon,
}

#[derive(Debug)]
enum Decoding {
    Image { url: Arc<str> },
    Object { node: NodeId, url: Arc<str> },
    Favicon,
}

/// A nested scroll container, from the fragment tree.
#[derive(Clone, Debug)]
pub(crate) struct ScrollContainer {
    pub id: u64,
    /// Scrollport (padding box) in page coordinates at zero offsets.
    pub rect: Rect,
    /// Largest scroll offset per axis.
    pub max: Point,
    pub scroll_x: bool,
    pub scroll_y: bool,
    /// Enclosing scroll containers, outermost first.
    pub ancestors: Vec<u64>,
}

/// Per-stage timings of a page, for benchmarks, `ferrite --screenshot`
/// and the performance overlay. `restyle`, `layout` and `paint` (and their
/// counters) describe the last rendering update that did that work; the
/// `*_total` fields add up every update since the document was committed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PageTimings {
    /// Fetching the document: navigation start to its last body byte
    /// (zero for documents that were not fetched, such as `load_html`).
    pub network: Duration,
    /// Parsing the document (bytes to DOM, encoding sniffing included).
    pub parse: Duration,
    /// The discovery pass over the new document (base URL, inline style
    /// sheets parsed, fetches started).
    pub discover: Duration,
    /// Decoding and parsing style sheets (inline, linked, imported).
    pub stylesheet_parse: Duration,
    /// Wall-clock time from the commit until the last subresource (style
    /// sheets, imports, images, their decoding) loaded or failed. It
    /// overlaps the other stages.
    pub subresources: Duration,
    pub restyle: Duration,
    pub layout: Duration,
    pub paint: Duration,
    pub restyle_total: Duration,
    pub layout_total: Duration,
    pub paint_total: Duration,
    pub elements_styled: u32,
    /// Elements styled by every restyle so far (incremental restyles
    /// add only what they restyled).
    pub elements_styled_total: u64,
    pub boxes_laid_out: u32,
    pub display_items: usize,
    /// Subresource loads started (favicons excluded).
    pub subresources_requested: u32,
    /// Subresources that failed (see [`FailedLoad`]).
    pub subresources_failed: u32,
    /// From the commit to the DOMContentLoaded point of HTML §13.2.7 "the
    /// end" (parsing finished and deferred scripts ran).
    pub dom_content_loaded: Duration,
    /// From the commit to the load point (readiness "complete").
    pub load: Duration,
    /// Running scripts (classic scripts, microtask checkpoints included).
    pub script: Duration,
    /// Scripts executed.
    pub scripts_run: u32,
}

/// A subresource that could not be used, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedLoad {
    pub url: String,
    pub reason: String,
}

/// The target of a fragment (HTML §7.4.6.4 "the indicated part").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Indicated {
    Top,
    Element(NodeId),
    Nothing,
}

pub(crate) struct Page {
    pub id: u64,
    pub doc: Document,
    pub url: Url,
    url_arc: Arc<str>,
    pub base_url: Url,
    pub kind: DocKind,
    pub security: SecurityState,
    pub title: Option<String>,
    quirks: bool,
    encoding: &'static Encoding,
    env: PageEnv,
    stylist: Stylist,
    styles: StyleMap,
    layout: LayoutTree,
    device: Device,
    cache_mode: CacheMode,
    referrer_policy: ReferrerPolicy,
    pub base_target: Option<String>,

    sheets: Vec<SheetSlot>,
    next_sheet_id: u64,
    /// `sheets` must be put back into tree order before the next refresh.
    sheets_unsorted: bool,
    /// CSSOM §6.2 "preferred CSS style sheet set name".
    preferred_set: Option<String>,
    active_sheets: Vec<Arc<Stylesheet>>,
    imports: HashMap<Arc<str>, bool>,
    images: HashMap<Arc<str>, ImageEntry>,
    key_owner: HashMap<ImageKey, Arc<str>>,
    /// `<img>` elements in the document, in discovery order.
    img_elements: Vec<NodeId>,
    img_set: HashSet<NodeId>,
    img_bindings: HashMap<NodeId, ImgBinding>,
    next_img_request: u64,
    /// The `load` or `error` event due at each `<img>` whose current
    /// request finished or failed (one per element at most: a newer
    /// request supersedes it): HTML §4.8.4.3 "update the image data" and
    /// "wait for the image" queue an element task for each. Taken by
    /// [`Page::take_img_events`]. Only kept with scripting enabled (nothing
    /// else can observe the events).
    img_events: HashMap<NodeId, ImgEvent>,
    /// Event tasks queued from `img_events` that have not run yet.
    img_event_tasks: usize,
    /// What each `<object>` represents (HTML §4.8.7, [`objects`]).
    objects: HashMap<NodeId, ObjectState>,
    decoded: BTreeMap<ImageKey, Arc<ImageData>>,
    resources: ImageResources,
    decoded_bytes: usize,
    prefetched: Option<(Url, Bytes)>,

    pending: HashMap<u64, Pending>,
    cancellers: HashMap<u64, Canceller>,
    /// The keepalive script fetches in flight (not in `cancellers`: Stop
    /// and navigation do not cancel them).
    keepalive: HashMap<u64, KeepaliveEntry>,
    /// The request body bytes of `keepalive`.
    keepalive_bytes: usize,
    decoding: HashMap<u64, Decoding>,
    loads_total: u32,
    loads_done: u32,
    blocking_pending: u32,
    /// Pending script-blocking style sheets (HTML "has a style sheet that
    /// is blocking scripts").
    script_blocking_pending: u32,
    render_block_deadline: Instant,
    /// The favicon was chosen (once parsing finished); icon link changes
    /// after that choose again.
    favicon_requested: bool,

    /// Title for documents without `<title>` (text and image documents).
    title_override: Option<String>,
    /// `<title>` elements decide the title.
    title_from_document: bool,
    /// The title changed since the engine last looked.
    title_changed: bool,
    /// The `Referrer-Policy` header's policy (it beats `<meta
    /// name=referrer>`).
    header_policy: Option<ReferrerPolicy>,

    /// A restyle ran since the commit (before that, the first restyle is a
    /// full one and journal records need no style invalidation).
    styled: bool,
    full_restyle: bool,
    layout_forced: bool,
    repaint: bool,
    painted_generation: Option<u64>,
    content_size: Size,
    pub scroll_offsets: HashMap<u64, Point>,
    scroll_containers: Option<Vec<ScrollContainer>>,
    target: Option<NodeId>,
    layout_count: u64,
    /// Outgoing events (favicon, content size) for the engine to forward.
    pub events: Vec<EngineEvent>,
    pub timings: PageTimings,
    created: Instant,
    failed: Vec<FailedLoad>,

    /// The document's script elements and their execution queues.
    pub(crate) scripts: ScriptState,
    /// The HTML parser while the document is being parsed.
    pub(crate) parser: Option<ParserState>,
    /// Where the document is in HTML §13.2.7 "the end".
    pub(crate) phase: LoadPhase,
    /// Console messages and reported exceptions (bounded).
    pub(crate) console: Console,
    /// Event handler content attributes (`on…`, no namespace) the HTML
    /// parser added to an existing element (a second `<body>` or `<html>`
    /// start tag), for the script bindings to run the attribute change
    /// steps of (HTML §8.1.8.1). Only kept with scripting enabled.
    pub(crate) parser_handler_attributes: Vec<(NodeId, ferrite_dom::Atom)>,
}

/// HTML "child text content": the concatenated data of Text children.
pub(crate) fn child_text_content(doc: &Document, node: NodeId) -> String {
    let mut s = String::new();
    for c in doc.children(node) {
        if let NodeData::Text(t) = &doc.node(c).data {
            s.push_str(t);
        }
    }
    s
}

/// Strip and collapse ASCII whitespace (Infra §4.6).
pub(crate) fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s
        .split(|c: char| c.is_ascii_whitespace())
        .filter(|w| !w.is_empty())
    {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// The legacy `<meta name=referrer>` keywords (HTML §4.2.5.1 "referrer").
fn meta_referrer_policy(value: &str) -> Option<ReferrerPolicy> {
    match value.trim().to_ascii_lowercase().as_str() {
        "never" => Some(ReferrerPolicy::NoReferrer),
        "default" => Some(ReferrerPolicy::StrictOriginWhenCrossOrigin),
        "always" => Some(ReferrerPolicy::UnsafeUrl),
        "origin-when-crossorigin" => Some(ReferrerPolicy::OriginWhenCrossOrigin),
        other => ReferrerPolicy::parse(other),
    }
}

/// Decode and parse a fetched style sheet (`<link>` or `@import`): CSS
/// Syntax 3 §3.2 "decode" with the Content-Type charset and the
/// environment encoding (the referring document's or style sheet's), then
/// parse with the response URL as the sheet URL (relative URLs resolve
/// against it). Returns the sheet and the encoding it was decoded with.
fn parse_fetched_sheet(
    response: &Response,
    environment: &'static Encoding,
    quirks: bool,
) -> (Stylesheet, &'static Encoding) {
    let charset = response
        .head
        .mime_type()
        .and_then(|m| m.charset().map(str::to_string));
    // An UTF-16 document's style sheets are ASCII-compatible text: their
    // fallback is the byte-based output encoding (UTF-8), as in browsers.
    let (text, encoding) = ferrite_css::decode_stylesheet_bytes(
        &response.body,
        charset.as_deref(),
        Some(environment.output_encoding()),
    );
    let url: Arc<str> = Arc::from(response.head.url.as_str());
    let sheet = Stylesheet::parse(&text, Some(url), Origin::Author, quirks);
    (sheet, encoding)
}

/// Split a `rel` attribute into lowercase tokens.
fn rel_tokens(rel: &str) -> Vec<String> {
    rel.split(|c: char| c.is_ascii_whitespace())
        .filter(|t| !t.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// Whether a stylesheet response may be applied (HTML §4.6.7.? link type
/// "stylesheet", "process the linked resource": an OK status, and a
/// `text/css` Content-Type, which may be missing; in quirks mode a
/// same-origin response of any type is accepted). `Err` holds the reason.
fn stylesheet_response_ok(response: &Response, doc_url: &Url, quirks: bool) -> Result<(), String> {
    if !response.head.ok() {
        return Err(http_status_reason(response));
    }
    match response.head.mime_type() {
        None => Ok(()),
        Some(m) if m.essence() == "text/css" => Ok(()),
        Some(m) => {
            let same_origin = response.head.url.origin() == doc_url.origin();
            if quirks && same_origin {
                Ok(())
            } else {
                report(
                    CompatArea::Css,
                    "style sheet with a non-CSS Content-Type (ignored)",
                    &format!("{} ({})", response.head.url, m.essence()),
                );
                Err(format!("Content-Type {} is not text/css", m.essence()))
            }
        }
    }
}

/// `HTTP 404 Not Found`.
pub(crate) fn http_status_reason(response: &Response) -> String {
    let status = response.head.status;
    format!(
        "HTTP {} {}",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    )
    .trim_end()
    .to_string()
}

impl Drop for Page {
    /// The document goes away: its keepalive fetches run on (Fetch §5.6
    /// `keepalive`), within the tab's bound.
    fn drop(&mut self) {
        for (_, entry) in self.keepalive.drain() {
            if let Some(handle) = entry.handle {
                handle.release();
            }
        }
    }
}

impl Page {
    /// Create a page for a parsed document and start loading its
    /// subresources.
    pub(crate) fn new(init: PageInit, env: PageEnv) -> Self {
        let PageInit {
            mut doc,
            url,
            kind,
            security,
            title_override,
            referrer_policy,
            prefetched,
            cache_mode,
            device,
            encoding,
            scripting,
            parser,
        } = init;
        let url_arc: Arc<str> = Arc::from(url.as_str());
        doc.url = Some(url_arc.clone());
        doc.base_url = Some(url_arc.clone());
        let quirks = doc.quirks_mode() == ferrite_dom::QuirksMode::Quirks;
        let title_from_document =
            title_override.is_none() || matches!(kind, DocKind::Html | DocKind::Internal);
        let mut page = Self {
            id: NEXT_PAGE_ID.fetch_add(1, Ordering::Relaxed),
            doc,
            base_url: url.clone(),
            url,
            url_arc,
            kind,
            security,
            title: title_override.clone(),
            quirks,
            encoding,
            stylist: Stylist::new(device.clone()),
            styles: StyleMap::new(),
            layout: LayoutTree::new(),
            device,
            cache_mode,
            referrer_policy: referrer_policy.unwrap_or_default(),
            base_target: None,
            env,
            sheets: Vec::new(),
            next_sheet_id: 1,
            sheets_unsorted: false,
            preferred_set: None,
            active_sheets: Vec::new(),
            imports: HashMap::new(),
            images: HashMap::new(),
            key_owner: HashMap::new(),
            img_elements: Vec::new(),
            img_set: HashSet::new(),
            img_bindings: HashMap::new(),
            next_img_request: 0,
            img_events: HashMap::new(),
            img_event_tasks: 0,
            objects: HashMap::new(),
            decoded: BTreeMap::new(),
            resources: ImageResources::default(),
            decoded_bytes: 0,
            prefetched,
            pending: HashMap::new(),
            cancellers: HashMap::new(),
            keepalive: HashMap::new(),
            keepalive_bytes: 0,
            decoding: HashMap::new(),
            loads_total: 0,
            loads_done: 0,
            blocking_pending: 0,
            script_blocking_pending: 0,
            render_block_deadline: Instant::now() + RENDER_BLOCK_TIMEOUT,
            favicon_requested: false,
            title_override,
            title_from_document,
            title_changed: false,
            header_policy: referrer_policy,
            styled: false,
            full_restyle: true,
            layout_forced: true,
            repaint: true,
            painted_generation: None,
            content_size: Size::ZERO,
            scroll_offsets: HashMap::new(),
            scroll_containers: None,
            target: None,
            layout_count: 0,
            events: Vec::new(),
            timings: PageTimings::default(),
            created: Instant::now(),
            failed: Vec::new(),
            scripts: ScriptState::new(scripting),
            parser,
            phase: LoadPhase::Parsing,
            console: Console::default(),
            parser_handler_attributes: Vec::new(),
        };
        let start = Instant::now();
        page.discover();
        page.refresh_author_sheets();
        page.timings.discover = start.elapsed();
        // From here on every change arrives through the mutation journal
        // (`apply_mutations`).
        page.doc.set_recording(true);
        page.title_changed = false;
        let parsed = match &page.parser {
            Some(parser) => {
                page.timings.parse = parser.elapsed();
                parser.is_done()
            }
            None => true,
        };
        // A prebuilt document with scripts finishes "parsing" once they
        // have been prepared (`crate::script::loading`).
        if parsed && page.scripts.prebuilt_is_empty() {
            page.parsing_finished();
        }
        page
    }

    pub(crate) fn url_arc(&self) -> Arc<str> {
        self.url_arc.clone()
    }

    /// The document's character encoding.
    pub(crate) fn encoding(&self) -> &'static Encoding {
        self.encoding
    }

    /// The `Referrer-Policy` header's policy.
    pub(crate) fn header_policy(&self) -> Option<ReferrerPolicy> {
        self.header_policy
    }

    /// The network layer's side of `document.cookie`.
    pub(crate) fn loader(&self) -> &Loader {
        &self.env.loader
    }

    /// The cache mode the document was loaded with.
    pub(crate) fn cache_mode(&self) -> CacheMode {
        self.cache_mode
    }

    /// Time since the page was created (load timings).
    pub(crate) fn since_created(&self) -> Duration {
        self.created.elapsed()
    }

    pub(crate) fn layout_tree(&self) -> &LayoutTree {
        &self.layout
    }

    pub(crate) fn styles(&self) -> &StyleMap {
        &self.styles
    }

    /// Images available to layout.
    pub(crate) fn resources(&self) -> &ImageResources {
        &self.resources
    }

    /// Decoded images by key.
    pub(crate) fn decoded_images(&self) -> &BTreeMap<ImageKey, Arc<ImageData>> {
        &self.decoded
    }

    /// URLs of the linked style sheets that are loaded and applied, in
    /// document order (inline sheets are listed as `inline`).
    pub(crate) fn applied_stylesheets(&self) -> Vec<String> {
        self.sheets
            .iter()
            .filter(|s| {
                !s.disabled
                    && s.sheet.is_some()
                    && s.media.as_ref().is_none_or(|m| m.evaluate(&self.device))
            })
            .map(|s| match &s.source {
                SheetSource::Inline => "inline".to_string(),
                SheetSource::Linked { url } => url.to_string(),
            })
            .collect()
    }

    /// URLs of `@import`ed sheets that loaded.
    pub(crate) fn loaded_imports(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .imports
            .iter()
            .filter(|(_, loaded)| **loaded)
            .map(|(u, _)| u.to_string())
            .collect();
        v.sort();
        v
    }

    pub(crate) fn content_size(&self) -> Size {
        self.content_size
    }

    /// How many layouts ran (scroll restoration waits for one).
    pub(crate) fn layout_count(&self) -> u64 {
        self.layout_count
    }

    /// The document's referrer policy (header, else `<meta name=referrer>`).
    pub(crate) fn referrer_policy(&self) -> ReferrerPolicy {
        self.referrer_policy
    }

    /// Whether requests made by this document may load `file:` and app
    /// schemes (`Request::local_access`): only `file:` and internal pages.
    pub(crate) fn local_access(&self) -> bool {
        matches!(self.url.scheme(), "file" | "ferrite") || self.kind == DocKind::Internal
    }

    /// Change the document URL in place (fragment navigations).
    pub(crate) fn set_url(&mut self, url: Url) {
        self.url_arc = Arc::from(url.as_str());
        self.doc.url = Some(self.url_arc.clone());
        self.url = url;
        self.update_base_url();
    }

    // ------------------------------------------------------------------
    // Discovery
    // ------------------------------------------------------------------

    /// HTML §2.4.3 "document base URL": the frozen base URL of the first
    /// `base` element with an `href` (§4.2.3 "set the frozen base URL":
    /// parsed against the fallback base URL; failures and `data:` /
    /// `javascript:` results fall back), else the fallback base URL (the
    /// document URL; `about:blank` has no creator base URL here). Also the
    /// first `base` element's `target` (HTML §4.2.3 "the document's base
    /// target").
    fn update_base_url(&mut self) {
        let fallback = self.url.clone();
        let mut base = fallback.clone();
        let mut first_href = None;
        let mut target = None;
        for n in self.doc.descendants(self.doc.root()) {
            if !self.doc.is_html_element(n, &atoms::BASE) {
                continue;
            }
            let Some(el) = self.doc.element(n) else {
                continue;
            };
            if first_href.is_none() && el.has_attr(&atoms::HREF) {
                first_href = Some(n);
            }
            if target.is_none()
                && let Some(t) = el.get_attr(&atoms::TARGET)
            {
                target = Some(t.to_string());
            }
            if first_href.is_some() && target.is_some() {
                break;
            }
        }
        if let Some(node) = first_href
            && let Some(href) = self
                .doc
                .element(node)
                .and_then(|e| e.get_attr(&atoms::HREF))
            && let Ok(parsed) = fallback.join(href.trim())
            && !matches!(parsed.scheme(), "data" | "javascript")
        {
            base = parsed;
        }
        self.doc.base_url = Some(Arc::from(base.as_str()));
        self.base_url = base;
        self.base_target = target;
    }

    /// Resolve a URL attribute against the document base URL (HTML §2.4.2
    /// "encoding-parsing a URL"; leading/trailing ASCII whitespace is
    /// stripped by the URL parser).
    pub(crate) fn resolve(&self, href: &str) -> Option<Url> {
        self.base_url.join(href).ok()
    }

    /// The first discovery pass over a new document: everything in it is
    /// treated as inserted (base URL, title, referrer policy, style sheets,
    /// images, objects, scripts). Later changes arrive through the
    /// mutation journal and take the same path for the nodes they insert
    /// (`mutations`).
    fn discover(&mut self) {
        self.update_base_url();
        let root = self.doc.root();
        // The parser created everything that is in the document now.
        self.scan_inserted(&[root], true);
        // A tree-order walk registers sheets in tree order.
        self.sheets_unsorted = false;
        self.update_title();
    }

    /// HTML §3.1 `document.title`: the first `title` element's child text
    /// content, ASCII whitespace stripped and collapsed; documents without
    /// one (or with an empty one) keep their fallback title.
    fn update_title(&mut self) {
        if !self.title_from_document {
            return;
        }
        let root = self.doc.root();
        let first = self
            .doc
            .descendants(root)
            .find(|&n| self.doc.is_html_element(n, &atoms::TITLE));
        let title = first
            .map(|t| collapse_whitespace(&child_text_content(&self.doc, t)))
            .filter(|t| !t.is_empty())
            .or_else(|| self.title_override.clone());
        if title != self.title {
            self.title = title;
            self.title_changed = true;
        }
    }

    /// Whether the title changed since the last call (the engine tells the
    /// UI).
    pub(crate) fn take_title_changed(&mut self) -> bool {
        std::mem::take(&mut self.title_changed)
    }

    /// Register a `<style>` or `<link rel=stylesheet>` (unless already
    /// registered) and start fetching a linked sheet. `blocking` says how a
    /// parser-inserted sheet blocks rendering and scripts.
    fn add_sheet(&mut self, node: NodeId, blocking: SheetBlocking) {
        if self.sheets.iter().any(|s| s.node == node) {
            return;
        }
        if self.sheets.len() >= MAX_SHEETS {
            report(CompatArea::Css, "too many style sheets (rest ignored)", "");
            return;
        }
        let preferred_set = self.preferred_set.clone();
        let preferred_set = preferred_set.as_deref();
        let Some(el) = self.doc.element(node) else {
            self.add_xml_stylesheet(node, blocking, preferred_set);
            return;
        };
        let is_link = el.local_name() == &atoms::LINK;
        // HTML §4.2.4 / §4.2.6: the `media` attribute is a media query list.
        let media = el.get_attr(&atoms::MEDIA).map(MediaList::parse);
        let title = el.get_attr(&atoms::TITLE).unwrap_or("").trim().to_string();
        let type_attr = el
            .get_attr(&atoms::TYPE)
            .map(|t| t.trim().to_ascii_lowercase());
        let type_ok = type_attr
            .as_deref()
            .is_none_or(|t| t.is_empty() || t == "text/css");
        let disabled = !title.is_empty() && preferred_set.is_some_and(|p| p != title);
        let source = if is_link {
            let rel = el.get_attr(&atoms::REL).map(rel_tokens).unwrap_or_default();
            if !rel.iter().any(|t| t == "stylesheet") {
                return;
            }
            if rel.iter().any(|t| t == "alternate") {
                report(
                    CompatArea::Css,
                    "alternate style sheet (not selectable yet)",
                    el.get_attr(&atoms::HREF).unwrap_or(""),
                );
                return;
            }
            if el.has_attr(&atoms::DISABLED) || !type_ok {
                return;
            }
            let Some(href) = el.get_attr(&atoms::HREF).filter(|h| !h.trim().is_empty()) else {
                return;
            };
            let href = href.to_string();
            let Some(url) = self.resolve(&href) else {
                return;
            };
            SheetSource::Linked {
                url: Arc::from(url.as_str()),
            }
        } else {
            if !type_ok {
                return;
            }
            SheetSource::Inline
        };
        self.register_sheet(node, source, media, disabled, blocking);
    }

    /// CSSOM §6.3.2 "The xml-stylesheet processing instruction": a linked
    /// sheet like `<link rel=stylesheet>`.
    fn add_xml_stylesheet(
        &mut self,
        node: NodeId,
        blocking: SheetBlocking,
        preferred_set: Option<&str>,
    ) {
        let Some(pi) = crate::documents::xml_stylesheet(&self.doc, node) else {
            return;
        };
        if pi.alternate {
            report(
                CompatArea::Css,
                "alternate style sheet (not selectable yet)",
                &pi.href,
            );
            return;
        }
        let disabled = !pi.title.is_empty() && preferred_set.is_some_and(|p| p != pi.title);
        let Some(url) = self.resolve(&pi.href) else {
            return;
        };
        let media = pi.media.as_deref().map(MediaList::parse);
        let source = SheetSource::Linked {
            url: Arc::from(url.as_str()),
        };
        self.register_sheet(node, source, media, disabled, blocking);
    }

    /// Add a style sheet slot: parse an inline sheet, or start fetching a
    /// linked one. Blocking applies only to sheets that are not disabled and
    /// match their media now.
    fn register_sheet(
        &mut self,
        node: NodeId,
        source: SheetSource,
        media: Option<MediaList>,
        disabled: bool,
        blocking: SheetBlocking,
    ) {
        let media_matches = media.as_ref().is_none_or(|m| m.evaluate(&self.device));
        let applies = media_matches && !disabled;
        let blocking = SheetBlocking {
            render: blocking.render && applies,
            scripts: blocking.scripts && applies,
        };
        let id = self.next_sheet_id;
        self.next_sheet_id += 1;
        // Insertions may land anywhere in tree order (the first discovery
        // pass, a tree-order walk, clears this again).
        self.sheets_unsorted |= !self.sheets.is_empty();
        match &source {
            SheetSource::Inline => {
                let sheet = Arc::new(self.parse_inline_sheet(node, media.as_ref()));
                self.sheets.push(SheetSlot {
                    id,
                    node,
                    source,
                    media,
                    disabled,
                    sheet: Some(sheet.clone()),
                });
                let encoding = self.encoding;
                self.request_imports(&sheet, None, &[], 0, blocking, encoding);
            }
            SheetSource::Linked { url } => {
                let url_str = url.clone();
                self.sheets.push(SheetSlot {
                    id,
                    node,
                    source,
                    media,
                    disabled,
                    sheet: None,
                });
                let Ok(parsed) = Url::parse(&url_str) else {
                    return;
                };
                let request = self.subresource_request(parsed, Destination::Style, None);
                self.start_fetch(
                    request,
                    Pending::Sheet { slot: id, blocking },
                    MAX_STYLESHEET_BYTES,
                    blocking,
                );
            }
        }
    }

    /// Parse the child text of a `<style>` element. CSSOM §6.1: an inline
    /// sheet has no location; its `url()` values and `@import`s resolve
    /// against the document base URL.
    fn parse_inline_sheet(&mut self, node: NodeId, media: Option<&MediaList>) -> Stylesheet {
        let text = child_text_content(&self.doc, node);
        let start = Instant::now();
        let mut sheet = Stylesheet::parse_with_base(
            &text,
            None,
            Some(self.base_url.as_str()),
            Origin::Author,
            self.quirks,
        );
        self.timings.stylesheet_parse += start.elapsed();
        if let Some(m) = media {
            sheet.set_media(m.clone());
        }
        sheet
    }

    /// Remove the style sheet owned by `node`, if any. A pending fetch for
    /// it stops blocking rendering and scripts; its completion is ignored.
    fn remove_sheet(&mut self, node: NodeId) {
        let Some(index) = self.sheets.iter().position(|s| s.node == node) else {
            return;
        };
        let slot = self.sheets.remove(index);
        for pending in self.pending.values_mut() {
            if let Pending::Sheet { slot: id, blocking } = pending
                && *id == slot.id
            {
                let was = std::mem::take(blocking);
                if was.render {
                    self.blocking_pending = self.blocking_pending.saturating_sub(1);
                }
                if was.scripts {
                    self.script_blocking_pending = self.script_blocking_pending.saturating_sub(1);
                }
            }
        }
    }

    /// Re-process the sheet of a `<style>`, `<link>` or `xml-stylesheet`
    /// processing instruction after its text or attributes changed (HTML
    /// §4.2.6 "update a style block", §4.2.4 "process the linked
    /// resource"). Not parser-inserted any more: nothing blocks. New text
    /// makes a new sheet, with a fresh disabled flag.
    fn resync_sheet(&mut self, node: NodeId) {
        self.remove_sheet(node);
        if self.doc.is_connected(node) {
            self.add_sheet(node, SheetBlocking::default());
        }
    }

    /// [`Self::resync_sheet`] after the `media`, `type` or `title` of a
    /// `<style>` changed: CSSOM §6.1 updates the existing sheet's media and
    /// title, so its disabled flag stays as script or the preferred set
    /// left it (a sheet the change makes valid starts as a new one).
    fn resync_style_attribute(&mut self, node: NodeId) {
        let disabled = self
            .sheets
            .iter()
            .find(|s| s.node == node)
            .map(|s| s.disabled);
        self.resync_sheet(node);
        if let Some(disabled) = disabled
            && let Some(slot) = self.sheets.iter_mut().find(|s| s.node == node)
        {
            slot.disabled = disabled;
        }
    }

    /// HTML §4.2.6 `HTMLStyleElement.disabled` getter: the disabled flag
    /// of the element's sheet; false if it has none.
    pub(crate) fn sheet_disabled(&self, node: NodeId) -> bool {
        self.sheets
            .iter()
            .any(|s| s.node == node && s.sheet.is_some() && s.disabled)
    }

    /// HTML §4.2.6 `HTMLStyleElement.disabled` setter: set the disabled
    /// flag of the element's sheet (CSSOM §6.1.1: a disabled sheet takes no
    /// part in the cascade); nothing without a sheet.
    pub(crate) fn set_sheet_disabled(&mut self, node: NodeId, disabled: bool) {
        let Some(slot) = self
            .sheets
            .iter_mut()
            .find(|s| s.node == node && s.sheet.is_some())
        else {
            return;
        };
        if slot.disabled != disabled {
            slot.disabled = disabled;
            self.refresh_author_sheets();
        }
    }

    /// Fetch the `@import`s of `sheet` (CSS Cascade 5 §2 "@import":
    /// fetched relative to the sheet's URL, recursively), with cycle and
    /// depth limits.
    fn request_imports(
        &mut self,
        sheet: &Stylesheet,
        parent: Option<&Url>,
        chain: &[Arc<str>],
        depth: u32,
        blocking: SheetBlocking,
        environment: &'static Encoding,
    ) {
        let urls = sheet.import_urls();
        if urls.is_empty() {
            return;
        }
        if depth >= MAX_IMPORT_DEPTH {
            report(CompatArea::Css, "@import nesting too deep (ignored)", "");
            return;
        }
        for url in urls {
            if chain.contains(&url) {
                report(CompatArea::Css, "@import cycle (ignored)", &url);
                continue;
            }
            if self.imports.contains_key(&url) {
                continue;
            }
            if self.imports.len() >= MAX_IMPORTS {
                report(CompatArea::Css, "too many @import rules (rest ignored)", "");
                return;
            }
            let Ok(parsed) = Url::parse(&url) else {
                continue;
            };
            self.imports.insert(url.clone(), false);
            let mut next_chain = chain.to_vec();
            next_chain.push(url.clone());
            let request = self.subresource_request(parsed, Destination::Style, parent);
            self.start_fetch(
                request,
                Pending::Import {
                    url,
                    depth: depth + 1,
                    chain: next_chain,
                    blocking,
                    environment,
                },
                MAX_STYLESHEET_BYTES,
                blocking,
            );
        }
    }

    /// The active author sheets in document order (enabled and loaded),
    /// pushed to the stylist when they change. Sheets whose `media` does
    /// not match are included: the stylist evaluates their media lists
    /// for the current device (and again after device changes).
    fn refresh_author_sheets(&mut self) {
        if std::mem::take(&mut self.sheets_unsorted) {
            self.sort_sheets();
        }
        let active: Vec<Arc<Stylesheet>> = self
            .sheets
            .iter()
            .filter(|s| !s.disabled)
            .filter_map(|s| s.sheet.clone())
            .collect();
        let same = active.len() == self.active_sheets.len()
            && active
                .iter()
                .zip(&self.active_sheets)
                .all(|(a, b)| Arc::ptr_eq(a, b));
        if !same {
            self.stylist.set_author_sheets(active.clone());
            self.active_sheets = active;
            self.full_restyle = true;
        }
    }

    /// Put the sheet slots in tree order of their owners (CSSOM §6.2
    /// "document or shadow root CSS style sheets": tree order).
    fn sort_sheets(&mut self) {
        let owners: HashSet<NodeId> = self.sheets.iter().map(|s| s.node).collect();
        let root = self.doc.root();
        let order: HashMap<NodeId, usize> = self
            .doc
            .descendants(root)
            .filter(|n| owners.contains(n))
            .enumerate()
            .map(|(i, n)| (n, i))
            .collect();
        self.sheets
            .sort_by_key(|s| order.get(&s.node).copied().unwrap_or(usize::MAX));
    }

    /// Build a subresource request with this document's origin, referrer
    /// (W3C Referrer Policy; ferrite-net strips it per policy), top-level
    /// site (cookies, cache partition) and local-access grant.
    fn subresource_request(
        &self,
        url: Url,
        destination: Destination,
        referrer: Option<&Url>,
    ) -> Request {
        let mut request = Request::get(url).with_destination(destination);
        request.origin = Some(self.url.origin());
        request.referrer = Referrer::Url(referrer.unwrap_or(&self.url).clone());
        request.referrer_policy = self.referrer_policy;
        request.top_level_site = Some(Site::from_url(&self.url));
        request.local_access = self.local_access();
        request.cache_mode = match self.cache_mode {
            CacheMode::Reload | CacheMode::NoStore => CacheMode::Reload,
            _ => CacheMode::Default,
        };
        request
    }

    fn start_fetch(
        &mut self,
        request: Request,
        pending: Pending,
        max: usize,
        blocking: SheetBlocking,
    ) {
        let counts = !matches!(pending, Pending::Favicon);
        let (token, canceller) = self.env.loader.fetch(request, SinkMode::Subresource, max);
        self.pending.insert(token, pending);
        if let Some(c) = canceller {
            self.cancellers.insert(token, c);
        }
        if counts {
            self.loads_total += 1;
            self.timings.subresources_requested += 1;
        }
        if blocking.render {
            self.blocking_pending += 1;
        }
        if blocking.scripts {
            self.script_blocking_pending += 1;
        }
    }

    /// HTML "has a style sheet that is blocking scripts".
    pub(crate) fn has_script_blocking_sheets(&self) -> bool {
        self.script_blocking_pending > 0
    }

    /// Start fetching the source of an external classic script (HTML
    /// §8.1 "fetch a classic script": destination "script", no-cors);
    /// `encoding` is the fallback encoding.
    pub(crate) fn fetch_script(&mut self, node: NodeId, url: Url, encoding: &'static Encoding) {
        let url_arc: Arc<str> = Arc::from(url.as_str());
        let request = self.subresource_request(url, Destination::Script, None);
        self.start_fetch(
            request,
            Pending::Script {
                node,
                url: url_arc,
                encoding,
            },
            MAX_SCRIPT_BYTES,
            SheetBlocking::default(),
        );
    }

    // ------------------------------------------------------------------
    // Images
    // ------------------------------------------------------------------

    fn key_for(&mut self, url: &Arc<str>) -> ImageKey {
        let mut key = image_key_for_url(url);
        // Probe past the (astronomically unlikely) hash collision.
        for _ in 0..64 {
            match self.key_owner.get(&key) {
                Some(owner) if owner != url => key = ImageKey(key.0.wrapping_add(1)),
                _ => break,
            }
        }
        self.key_owner.insert(key, url.clone());
        key
    }

    /// Whether an `<img>` without a usable source still has one in the
    /// sense of HTML §4.8.4.3 "update the image data" step 9: a `src` or
    /// `srcset` attribute, or a `<picture>` parent.
    fn img_has_source(&self, img: NodeId) -> bool {
        self.doc
            .element(img)
            .is_some_and(|e| e.has_attr(&atoms::SRC) || e.has_attr(&atoms::SRCSET))
            || self
                .doc
                .parent(img)
                .is_some_and(|p| self.doc.is_html_element(p, &atoms::PICTURE))
    }

    /// HTML §4.8.4.3 "update the image data": select the source of an
    /// `<img>` and make its request. A source that is unchanged since the
    /// element's last request starts nothing (a rescan, a changed device
    /// or an insertion after removal do not make a new request). An empty
    /// or unparsable source, or an image the per-document limit refuses,
    /// queues an `error` event.
    fn bind_img(&mut self, img: NodeId) {
        let selected = select_image_source(&self.doc, img, &self.device);
        let (source, url, density): (Arc<str>, Option<Arc<str>>, f32) = match selected {
            Some(selected) => {
                let text = selected.url.trim();
                match self.resolve(text) {
                    Some(url) => {
                        let url: Arc<str> = Arc::from(url.as_str());
                        (url.clone(), Some(url), selected.density)
                    }
                    None => (Arc::from(text), None, selected.density),
                }
            }
            None if self.img_has_source(img) => (Arc::from(""), None, 1.0),
            None => {
                self.detach_img(img);
                self.drop_img_layout(img);
                return;
            }
        };
        if let Some(old) = self.img_bindings.get_mut(&img)
            && old.source == source
        {
            old.density = density;
            self.publish_img(img);
            return;
        }
        if self
            .doc
            .element(img)
            .and_then(|e| e.get_attr(&atoms::LOADING))
            .is_some_and(|l| l.eq_ignore_ascii_case("lazy"))
        {
            report(CompatArea::Html, "loading=lazy (images load eagerly)", "");
        }
        // Switching sources (a new DPR or viewport selected another
        // candidate): keep showing the current image until the new one is
        // ready (HTML §4.8.4.3 "update the image data" keeps the current
        // request while the pending request loads).
        self.detach_img(img);
        let request = self.next_img_request;
        self.next_img_request += 1;
        let requested = match &url {
            Some(url) => self.request_image(url),
            None => false,
        };
        self.img_bindings.insert(
            img,
            ImgBinding {
                source,
                requested,
                density,
                request,
            },
        );
        let Some(url) = url.filter(|_| requested) else {
            self.drop_img_layout(img);
            self.queue_img_event(img, request, false);
            return;
        };
        let settled = self.images.get_mut(&url).and_then(|entry| {
            let settled = match entry.state {
                ImageState::Ready { .. } => Some(true),
                ImageState::Failed => Some(false),
                ImageState::Fetching | ImageState::Decoding => None,
            };
            if settled.is_none() {
                entry.imgs.insert(img, request);
            }
            settled
        });
        self.publish_img(img);
        // An image that is already known settles at once; the others when
        // their request finishes.
        if let Some(ok) = settled {
            if !ok {
                self.drop_img_layout(img);
            }
            self.queue_img_event(img, request, ok);
        }
    }

    /// Queue the `load` (`ok`) or `error` event of `img`'s `request`. It
    /// delays the document's load event until its task has run.
    fn queue_img_event(&mut self, img: NodeId, request: u64, ok: bool) {
        if self.scripts.enabled() {
            self.img_events.insert(img, ImgEvent { request, ok });
        }
    }

    /// The `load` (true) and `error` (false) events due at `<img>`
    /// elements whose current request finished, in the order the requests
    /// were made. The caller queues a task for each and tells
    /// [`Self::img_event_tasks_queued`] how many it queued; each task
    /// ends with [`Self::img_event_fired`].
    pub(crate) fn take_img_events(&mut self) -> Vec<(NodeId, bool)> {
        let mut due: Vec<(NodeId, ImgEvent)> = self
            .img_events
            .drain()
            .filter(|(img, e)| {
                self.img_bindings
                    .get(img)
                    .is_some_and(|b| b.request == e.request)
            })
            .collect();
        due.sort_by_key(|(_, e)| e.request);
        due.into_iter().map(|(img, e)| (img, e.ok)).collect()
    }

    /// `count` event tasks were queued for events from
    /// [`Self::take_img_events`] (HTML §4.8.4.3: the image delays the load
    /// event until its task has fired the event).
    pub(crate) fn img_event_tasks_queued(&mut self, count: usize) {
        self.img_event_tasks = self.img_event_tasks.saturating_add(count);
    }

    /// An `<img>` event task has run.
    pub(crate) fn img_event_fired(&mut self) {
        self.img_event_tasks = self.img_event_tasks.saturating_sub(1);
    }

    /// Forget `img`'s request: it no longer waits for its image, and its
    /// queued event is dropped.
    fn detach_img(&mut self, img: NodeId) {
        if let Some(old) = self.img_bindings.remove(&img)
            && old.requested
            && let Some(entry) = self.images.get_mut(&old.source)
        {
            entry.imgs.remove(&img);
        }
        self.img_events.remove(&img);
    }

    /// The image of `img` is gone for layout.
    fn drop_img_layout(&mut self, img: NodeId) {
        if self.resources.by_node.remove(&img).is_some() {
            self.doc.mark_dirty(img, NodeFlags::LAYOUT_DIRTY);
        }
    }

    /// The decoded image of `img`'s current request with its
    /// density-corrected natural size (HTML §4.8.4.3 "density-corrected
    /// natural width and height"), whether or not the element is in the
    /// document; `None` while the request is unfinished or failed.
    pub(crate) fn img_loaded(&self, img: NodeId) -> Option<LoadedImage> {
        let binding = self.img_bindings.get(&img)?;
        if !binding.requested {
            return None;
        }
        let entry = self.images.get(&binding.source)?;
        let ImageState::Ready { width, height } = entry.state else {
            return None;
        };
        let density = if binding.density.is_finite() && binding.density > 0.0 {
            binding.density
        } else {
            1.0
        };
        let corrected = |v: u32| ((v as f32 / density).round() as u32).max(1);
        Some(LoadedImage {
            key: entry.key,
            width: corrected(width),
            height: corrected(height),
        })
    }

    /// Publish a bound `<img>`'s image to layout once it is decoded, with
    /// its density-corrected natural size.
    fn publish_img(&mut self, img: NodeId) {
        // Only elements in the document take part in layout.
        if !self.img_set.contains(&img) {
            return;
        }
        let Some(loaded) = self.img_loaded(img) else {
            return;
        };
        if self.resources.by_node.insert(img, loaded) != Some(loaded) {
            self.doc.mark_dirty(img, NodeFlags::LAYOUT_DIRTY);
        }
    }

    /// Start loading an image URL unless known. Returns false when the
    /// per-document image limit refuses it.
    fn request_image(&mut self, url: &Arc<str>) -> bool {
        if self.images.contains_key(url) {
            return true;
        }
        if self.images.len() >= MAX_IMAGES {
            report(CompatArea::Image, "too many images (rest not loaded)", "");
            return false;
        }
        let key = self.key_for(url);
        let prefetched = match &self.prefetched {
            Some((u, bytes)) if u.as_str() == &**url => Some(bytes.clone()),
            _ => None,
        };
        let state = if let Some(bytes) = prefetched {
            self.prefetched = None;
            let token = self.env.loader.token();
            self.decoding
                .insert(token, Decoding::Image { url: url.clone() });
            self.loads_total += 1;
            self.timings.subresources_requested += 1;
            self.env.loader.spawn_decode(token, bytes, false);
            ImageState::Decoding
        } else {
            let Ok(parsed) = Url::parse(url) else {
                return false;
            };
            let request = self.subresource_request(parsed, Destination::Image, None);
            self.start_fetch(
                request,
                Pending::Image { url: url.clone() },
                MAX_IMAGE_BYTES,
                SheetBlocking::default(),
            );
            ImageState::Fetching
        };
        self.images.insert(
            url.clone(),
            ImageEntry {
                key,
                state,
                imgs: HashMap::new(),
                css_users: Vec::new(),
                css: false,
            },
        );
        true
    }

    /// An image referenced from a computed style.
    fn request_css_image(&mut self, url: &str, node: NodeId, affects_layout: bool) {
        let url: Arc<str> = Arc::from(url);
        if !self.request_image(&url) {
            return;
        }
        let Some(entry) = self.images.get_mut(&url) else {
            return;
        };
        entry.css = true;
        if entry.css_users.len() < MAX_CSS_USERS {
            entry.css_users.push((node, affects_layout));
        }
        if let ImageState::Ready { width, height } = entry.state {
            let loaded = LoadedImage {
                key: entry.key,
                width,
                height,
            };
            if self.resources.by_url.insert(url, loaded).is_none() {
                self.doc.mark_dirty(
                    node,
                    if affects_layout {
                        NodeFlags::LAYOUT_DIRTY
                    } else {
                        NodeFlags::PAINT_DIRTY
                    },
                );
            }
        }
    }

    /// An HTML `<link>` whose `rel` has the `icon` keyword.
    fn is_icon_link(&self, node: NodeId) -> bool {
        self.doc.is_html_element(node, &atoms::LINK)
            && self
                .doc
                .element(node)
                .and_then(|e| e.get_attr(&atoms::REL))
                .is_some_and(|r| rel_tokens(r).iter().any(|t| t == "icon"))
    }

    /// The best `<link rel=icon>` (HTML §4.6.7.8 "link type icon": the UA
    /// picks by type and sizes; we skip SVG and prefer 32px-ish icons),
    /// else `/favicon.ico` for HTTP(S) documents.
    ///
    /// Chosen once parsing has finished, and again when icon links change
    /// later.
    pub(crate) fn request_favicon(&mut self) {
        self.favicon_requested = true;
        if !matches!(self.kind, DocKind::Html | DocKind::Text | DocKind::Image) {
            return;
        }
        let root = self.doc.root();
        let icons: Vec<NodeId> = self
            .doc
            .descendants(root)
            .filter(|&n| self.is_icon_link(n))
            .collect();
        let mut best: Option<(u32, Url)> = None;
        for &n in &icons {
            let Some(el) = self.doc.element(n) else {
                continue;
            };
            let Some(href) = el.get_attr(&atoms::HREF).filter(|h| !h.trim().is_empty()) else {
                continue;
            };
            let ty = el.get_attr(&atoms::TYPE).unwrap_or("").to_ascii_lowercase();
            if ty.contains("svg") || href.to_ascii_lowercase().ends_with(".svg") {
                continue;
            }
            let sizes = el
                .get_attr(&atoms::SIZES)
                .unwrap_or("")
                .to_ascii_lowercase();
            let score = sizes
                .split_ascii_whitespace()
                .filter_map(|s| s.split_once('x').and_then(|(w, _)| w.parse::<u32>().ok()))
                .map(|w| w.abs_diff(32))
                .min()
                .unwrap_or(16);
            let href = href.to_string();
            if let Some(url) = self.resolve(&href)
                && best.as_ref().is_none_or(|(s, _)| score < *s)
            {
                best = Some((score, url));
            }
        }
        let url = match best {
            Some((_, url)) => url,
            None if matches!(self.url.scheme(), "http" | "https") => {
                match self.url.join("/favicon.ico") {
                    Ok(u) => u,
                    Err(_) => return,
                }
            }
            None => return,
        };
        let request = self.subresource_request(url, Destination::Image, None);
        self.start_fetch(
            request,
            Pending::Favicon,
            MAX_FAVICON_BYTES,
            SheetBlocking::default(),
        );
    }

    // ------------------------------------------------------------------
    // Completions
    // ------------------------------------------------------------------

    /// A fetch finished. Returns false if the token is not this page's.
    pub(crate) fn fetch_done(
        &mut self,
        token: u64,
        result: Result<Box<Response>, NetError>,
    ) -> bool {
        let Some(pending) = self.pending.remove(&token) else {
            return false;
        };
        self.cancellers.remove(&token);
        match pending {
            Pending::Sheet { slot, blocking } => {
                self.loads_done += 1;
                self.unblock(blocking);
                self.sheet_loaded(slot, blocking, result);
            }
            Pending::Import {
                url,
                depth,
                chain,
                blocking,
                environment,
            } => {
                self.loads_done += 1;
                self.unblock(blocking);
                self.import_loaded(url, depth, chain, blocking, environment, result);
            }
            Pending::Script {
                node,
                url,
                encoding,
            } => {
                self.loads_done += 1;
                self.script_fetched(node, &url, encoding, result);
            }
            Pending::Image { url } => match result {
                Ok(response) if response.head.ok() && !response.body.is_empty() => {
                    let token = self.env.loader.token();
                    self.decoding
                        .insert(token, Decoding::Image { url: url.clone() });
                    if let Some(entry) = self.images.get_mut(&url) {
                        entry.state = ImageState::Decoding;
                    }
                    self.env.loader.spawn_decode(token, response.body, false);
                }
                other => {
                    self.loads_done += 1;
                    let reason = match other {
                        Err(e) => e.to_string(),
                        Ok(r) if !r.head.ok() => http_status_reason(&r),
                        Ok(_) => "empty response".to_string(),
                    };
                    self.load_failed(&url, reason);
                    self.image_failed(&url);
                }
            },
            Pending::Object {
                node,
                url,
                type_attr,
            } => self.object_fetched(node, url, type_attr, result),
            Pending::Favicon => {
                if let Ok(response) = result
                    && response.head.ok()
                    && !response.body.is_empty()
                {
                    let token = self.env.loader.token();
                    self.decoding.insert(token, Decoding::Favicon);
                    self.env.loader.spawn_decode(token, response.body, true);
                }
            }
        }
        self.loads_settled();
        true
    }

    /// Record a failed subresource (bounded) for diagnostics.
    pub(crate) fn load_failed(&mut self, url: &str, reason: String) {
        self.timings.subresources_failed += 1;
        tracing::debug!(url = %crate::internal_pages::ellipsize(url, 300), %reason, "subresource failed");
        if self.failed.len() < MAX_FAILED {
            self.failed.push(FailedLoad {
                url: crate::internal_pages::ellipsize(url, 2000),
                reason,
            });
        }
    }

    /// Subresources that failed (bounded), in the order they failed.
    pub(crate) fn failed_loads(&self) -> &[FailedLoad] {
        &self.failed
    }

    /// After a completion: note when the last outstanding load finished.
    fn loads_settled(&mut self) {
        if self.loads_total > 0 && self.loads_done >= self.loads_total {
            self.timings.subresources = self.created.elapsed();
        }
    }

    /// A pending sheet finished: it no longer blocks.
    fn unblock(&mut self, blocking: SheetBlocking) {
        if blocking.render {
            self.blocking_pending = self.blocking_pending.saturating_sub(1);
        }
        if blocking.scripts {
            self.script_blocking_pending = self.script_blocking_pending.saturating_sub(1);
        }
    }

    fn sheet_loaded(
        &mut self,
        slot_id: u64,
        blocking: SheetBlocking,
        result: Result<Box<Response>, NetError>,
    ) {
        // The owner was removed (or re-processed) meanwhile: nothing to
        // apply.
        let Some(slot) = self.sheets.iter().position(|s| s.id == slot_id) else {
            return;
        };
        let requested_url = match self.sheets.get(slot).map(|s| &s.source) {
            Some(SheetSource::Linked { url }) => url.to_string(),
            _ => String::new(),
        };
        let response = match result {
            Ok(r) => r,
            Err(e) => return self.load_failed(&requested_url, e.to_string()),
        };
        if let Err(reason) = stylesheet_response_ok(&response, &self.url, self.quirks) {
            return self.load_failed(&requested_url, reason);
        }
        let start = Instant::now();
        let (mut sheet, encoding) = parse_fetched_sheet(&response, self.encoding, self.quirks);
        self.timings.stylesheet_parse += start.elapsed();
        if let Some(m) = self.sheets.get(slot).and_then(|s| s.media.clone()) {
            sheet.set_media(m);
        }
        let sheet = Arc::new(sheet);
        let final_url = response.head.url.clone();
        let sheet_url: Arc<str> = Arc::from(final_url.as_str());
        let requested = match self.sheets.get(slot).map(|s| &s.source) {
            Some(SheetSource::Linked { url }) => url.clone(),
            _ => sheet_url.clone(),
        };
        if let Some(s) = self.sheets.get_mut(slot) {
            s.sheet = Some(sheet.clone());
        }
        let chain = vec![requested, sheet_url];
        self.request_imports(&sheet, Some(&final_url), &chain, 0, blocking, encoding);
        self.refresh_author_sheets();
    }

    fn import_loaded(
        &mut self,
        url: Arc<str>,
        depth: u32,
        chain: Vec<Arc<str>>,
        blocking: SheetBlocking,
        environment: &'static Encoding,
        result: Result<Box<Response>, NetError>,
    ) {
        let response = match result {
            Ok(r) => r,
            Err(e) => return self.load_failed(&url, e.to_string()),
        };
        if let Err(reason) = stylesheet_response_ok(&response, &self.url, self.quirks) {
            return self.load_failed(&url, reason);
        }
        let start = Instant::now();
        let (sheet, encoding) = parse_fetched_sheet(&response, environment, self.quirks);
        self.timings.stylesheet_parse += start.elapsed();
        let sheet = Arc::new(sheet);
        let final_url = response.head.url.clone();
        // The stylist splices the sheet in place of every `@import` of the
        // requested URL (the key `import_urls` returned).
        self.imports.insert(url.clone(), true);
        self.stylist.provide_import(&url, sheet.clone());
        let mut chain = chain;
        if final_url.as_str() != &*url {
            chain.push(Arc::from(final_url.as_str()));
        }
        self.request_imports(&sheet, Some(&final_url), &chain, depth, blocking, encoding);
        // An import changes its parent sheet's rules: restyle everything.
        self.stylist.set_author_sheets(self.active_sheets.clone());
        self.full_restyle = true;
    }

    fn image_failed(&mut self, url: &Arc<str>) {
        let Some(entry) = self.images.get_mut(url) else {
            return;
        };
        entry.state = ImageState::Failed;
        let waiting = std::mem::take(&mut entry.imgs);
        for (img, request) in waiting {
            self.drop_img_layout(img);
            self.queue_img_event(img, request, false);
        }
    }

    /// A decode finished. Returns false if the token is not this page's.
    pub(crate) fn decoded(&mut self, token: u64, output: DecodeOutput) -> bool {
        let Some(decoding) = self.decoding.remove(&token) else {
            return false;
        };
        match (decoding, output) {
            (Decoding::Image { url }, DecodeOutput::Image(result)) => {
                self.loads_done += 1;
                self.image_decoded(&url, result);
            }
            (Decoding::Object { node, url }, DecodeOutput::Image(result)) => {
                self.loads_done += 1;
                self.object_decoded(node, &url, result);
            }
            (Decoding::Object { node, url }, DecodeOutput::Favicon(_)) => {
                self.loads_done += 1;
                let error = DecodeError {
                    unsupported: None,
                    detail: "unexpected decode".into(),
                };
                self.object_decoded(node, &url, Err(error));
            }
            (Decoding::Favicon, DecodeOutput::Favicon(Ok(data))) => {
                self.events.push(EngineEvent::Favicon(Some(Arc::new(data))));
            }
            (Decoding::Favicon, DecodeOutput::Favicon(Err(e))) => {
                if let Some(feature) = e.unsupported {
                    report(
                        CompatArea::Image,
                        feature,
                        &format!("favicon: {}", e.detail),
                    );
                }
            }
            (Decoding::Image { url }, _) => {
                self.loads_done += 1;
                self.image_failed(&url);
            }
            (Decoding::Favicon, _) => {}
        }
        self.loads_settled();
        true
    }

    fn image_decoded(&mut self, url: &Arc<str>, result: Result<Decoded, DecodeError>) {
        let decoded = match result {
            Ok(d) => d,
            Err(e) => {
                let reason = match e.unsupported {
                    Some(feature) => format!("unsupported: {feature} ({})", e.detail),
                    None => format!("undecodable image: {}", e.detail),
                };
                self.load_failed(url, reason);
                if let Some(feature) = e.unsupported {
                    report(
                        CompatArea::Image,
                        feature,
                        &format!(
                            "{}: {}",
                            crate::internal_pages::ellipsize(url, 200),
                            e.detail
                        ),
                    );
                }
                self.image_failed(url);
                return;
            }
        };
        if decoded.animated {
            report(
                CompatArea::Image,
                "animated image (first frame shown)",
                &format!(
                    "{} {}",
                    decoded.format,
                    crate::internal_pages::ellipsize(url, 200)
                ),
            );
        }
        let bytes = decoded.data.rgba.len();
        if self.decoded_bytes.saturating_add(bytes) > MAX_DECODED_BYTES {
            report(
                CompatArea::Image,
                "decoded image memory limit reached (image dropped)",
                &crate::internal_pages::ellipsize(url, 200),
            );
            self.load_failed(url, "decoded image memory limit reached".into());
            self.image_failed(url);
            return;
        }
        self.decoded_bytes += bytes;
        let (width, height) = (decoded.data.width, decoded.data.height);
        let Some(entry) = self.images.get_mut(url) else {
            return;
        };
        entry.state = ImageState::Ready { width, height };
        let key = entry.key;
        let waiting = std::mem::take(&mut entry.imgs);
        let css = entry.css;
        let users = entry.css_users.clone();
        self.decoded.insert(key, Arc::new(decoded.data));
        for (img, request) in waiting {
            self.publish_img(img);
            self.queue_img_event(img, request, true);
        }
        if css {
            self.resources
                .by_url
                .insert(url.clone(), LoadedImage { key, width, height });
            for (node, layout) in users {
                self.doc.mark_dirty(
                    node,
                    if layout {
                        NodeFlags::LAYOUT_DIRTY
                    } else {
                        NodeFlags::PAINT_DIRTY
                    },
                );
            }
        }
        self.repaint = true;
    }

    // ------------------------------------------------------------------
    // Loading state
    // ------------------------------------------------------------------

    /// Subresources still loading (style sheets, imports, images,
    /// scripts), images whose `load` or `error` event has not fired, or
    /// the document has not reached the load point of HTML
    /// §13.2.7 "the end" (still parsing, or deferred or async scripts not
    /// yet run).
    pub(crate) fn is_loading(&self) -> bool {
        self.loads_done < self.loads_total
            || self.phase < LoadPhase::Load
            || self.img_event_pending()
    }

    /// An `<img>` event is due or queued but has not fired: the image
    /// still delays the document's load event (HTML §4.8.4.3 "update the
    /// image data": the request delays it until its task has run).
    pub(crate) fn img_event_pending(&self) -> bool {
        !self.img_events.is_empty() || self.img_event_tasks > 0
    }

    /// Whether any fetch or decode is outstanding (favicon included).
    pub(crate) fn has_outstanding_work(&self) -> bool {
        !self.pending.is_empty() || !self.decoding.is_empty()
    }

    /// Subresource progress in 0..=1.
    pub(crate) fn subresource_progress(&self) -> f32 {
        if self.loads_total == 0 {
            1.0
        } else {
            self.loads_done as f32 / self.loads_total as f32
        }
    }

    /// Rendering is blocked by pending render-blocking sheets (until the
    /// timeout).
    pub(crate) fn render_blocked(&self, now: Instant) -> bool {
        self.blocking_pending > 0 && now < self.render_block_deadline
    }

    pub(crate) fn render_block_deadline(&self) -> Option<Instant> {
        (self.blocking_pending > 0).then_some(self.render_block_deadline)
    }

    /// A request made by a script (`fetch()`, XMLHttpRequest): this
    /// document's origin, referrer, referrer policy, top-level site and
    /// local-access grant, for `destination`.
    pub(crate) fn script_request(&self, url: Url, destination: Destination) -> Request {
        self.subresource_request(url, destination, None)
    }

    /// Start a script fetch (`fetch()`, XMLHttpRequest) whose events go to
    /// the bindings as [`crate::loader::Msg::Script`], and have
    /// [`Page::cancel_all`] cancel it too. Returns its token.
    ///
    /// A `keepalive` fetch (Fetch §5.6) is not cancelled by
    /// [`Page::cancel_all`] and runs on when the page is dropped (its
    /// events are then dropped). Its request body and those of the page's
    /// other keepalive fetches in flight may add up to
    /// [`MAX_KEEPALIVE_BYTES`] (Fetch §4.6 step 8.10); beyond that no fetch
    /// is started (`None`: a network error).
    pub(crate) fn start_script_fetch(&mut self, request: Request, keepalive: bool) -> Option<u64> {
        if !keepalive {
            let (token, canceller) =
                self.env
                    .loader
                    .fetch(request, SinkMode::Script, MAX_SCRIPT_FETCH_BYTES);
            if let Some(c) = canceller {
                self.cancellers.insert(token, c);
            }
            return Some(token);
        }
        let bytes = request.body.as_ref().map_or(0, Bytes::len);
        if self.keepalive_bytes.saturating_add(bytes) > MAX_KEEPALIVE_BYTES {
            return None;
        }
        let (token, handle) = self
            .env
            .loader
            .fetch_keepalive(request, MAX_SCRIPT_FETCH_BYTES);
        self.keepalive_bytes += bytes;
        self.keepalive
            .insert(token, KeepaliveEntry { handle, bytes });
        Some(token)
    }

    /// The script fetch `token` is over; `cancel` also stops the network
    /// request (an abort), whose late events are then dropped.
    pub(crate) fn end_script_fetch(&mut self, token: u64, cancel: bool) {
        if let Some(c) = self.cancellers.remove(&token)
            && cancel
        {
            c.cancel();
        }
        if let Some(entry) = self.keepalive.remove(&token) {
            self.keepalive_bytes = self.keepalive_bytes.saturating_sub(entry.bytes);
            if cancel && let Some(handle) = entry.handle {
                handle.cancel();
            }
        }
    }

    /// Cancel every outstanding fetch (Stop, navigation away).
    pub(crate) fn cancel_all(&mut self) {
        for (_, c) in self.cancellers.drain() {
            c.cancel();
        }
        let dropped = self.pending.len() + self.decoding.len();
        let mut cancelled: Vec<String> = Vec::new();
        for p in self.pending.values() {
            match p {
                Pending::Sheet { slot, .. } => {
                    if let Some(SheetSlot {
                        source: SheetSource::Linked { url },
                        ..
                    }) = self.sheets.iter().find(|s| s.id == *slot)
                    {
                        cancelled.push(url.to_string());
                    }
                }
                Pending::Import { url, .. }
                | Pending::Image { url }
                | Pending::Script { url, .. }
                | Pending::Object { url, .. } => {
                    cancelled.push(url.to_string());
                }
                Pending::Favicon => {}
            }
        }
        for d in self.decoding.values() {
            if let Decoding::Image { url } | Decoding::Object { url, .. } = d {
                cancelled.push(url.to_string());
            }
        }
        cancelled.sort();
        for url in cancelled {
            self.load_failed(&url, "cancelled (stopped or timed out)".into());
        }
        self.pending.clear();
        self.decoding.clear();
        self.blocking_pending = 0;
        self.script_blocking_pending = 0;
        self.loads_done = self.loads_total;
        // HTML §7.4 "stop document loading" aborts the parser; scripts
        // waiting for their source never run.
        self.abort_parser();
        if dropped > 0 {
            self.repaint = true;
        }
    }

    // ------------------------------------------------------------------
    // Device
    // ------------------------------------------------------------------

    /// New viewport / DPR / color scheme: re-evaluate media queries, image
    /// sources, styles and layout.
    pub(crate) fn set_device(&mut self, device: Device) {
        if device == self.device {
            return;
        }
        self.device = device.clone();
        self.stylist.set_device(device);
        self.full_restyle = true;
        self.layout_forced = true;
        if let Some(root) = self.doc.document_element() {
            self.doc.mark_dirty(root, NodeFlags::LAYOUT_DIRTY);
        }
        // Sheet `media` lists are re-evaluated by the stylist
        // (`Stylesheet::set_media`).
        let imgs = self.img_elements.clone();
        for img in imgs {
            self.bind_img(img);
        }
    }

    // ------------------------------------------------------------------
    // Rendering update
    // ------------------------------------------------------------------

    fn root_flags(&self) -> NodeFlags {
        self.doc.node(self.doc.root()).flags
    }

    /// Whether a rendering update would do anything.
    pub(crate) fn needs_update(&self) -> bool {
        let flags = self.root_flags();
        self.full_restyle
            || self.layout_forced
            || self.repaint
            || flags.intersects(
                NodeFlags::STYLE_DIRTY
                    | NodeFlags::DESCENDANT_STYLE_DIRTY
                    | NodeFlags::LAYOUT_DIRTY
                    | NodeFlags::DESCENDANT_LAYOUT_DIRTY
                    | NodeFlags::CHILDREN_DIRTY,
            )
            || self.painted_generation != Some(self.doc.generation())
    }

    /// Apply pending document changes (the mutation journal), restyle what
    /// is dirty, then collect CSS image URLs from the new styles and start
    /// loading them.
    pub(crate) fn update_style(&mut self) {
        self.apply_mutations();
        let flags = self.root_flags();
        if !self.full_restyle
            && !flags.intersects(NodeFlags::STYLE_DIRTY | NodeFlags::DESCENDANT_STYLE_DIRTY)
        {
            return;
        }
        let scan_roots = if self.full_restyle {
            None
        } else {
            collect_style_dirty_roots(&self.doc)
        };
        let start = Instant::now();
        let stats = self
            .stylist
            .restyle(&mut self.doc, &mut self.styles, &*self.env.text);
        self.timings.restyle = start.elapsed();
        self.timings.restyle_total += self.timings.restyle;
        self.timings.elements_styled = stats.elements_styled;
        self.timings.elements_styled_total += u64::from(stats.elements_styled);
        self.styled = true;
        if self.full_restyle || stats.elements_styled > 0 {
            // Fragments carry the computed styles paint reads, and a
            // paint-only change (`:hover` colours, say) marks its element
            // `PAINT_DIRTY` without any ancestor bit, so layout must run
            // after every restyle that changed something: its incremental
            // pass finds the elements whose style changed and refreshes
            // their fragments (re-laying out only what is dirty).
            self.layout_forced = true;
        }
        self.full_restyle = false;
        self.scan_css_images(scan_roots);
    }

    /// CSS image URLs from computed styles (`background-image`,
    /// `list-style-image`, `content: url()`, on elements and their
    /// `::before`/`::after`), skipping `display: none` subtrees, which
    /// browsers do not fetch for.
    fn scan_css_images(&mut self, roots: Option<Vec<NodeId>>) {
        let roots = match roots {
            Some(r) => r,
            None => self.doc.document_element().into_iter().collect(),
        };
        let mut found: Vec<(String, NodeId, bool)> = Vec::new();
        let mut stack: Vec<NodeId> = roots;
        let mut visited = 0usize;
        while let Some(n) = stack.pop() {
            visited += 1;
            if visited > 4_000_000 {
                break;
            }
            match &self.doc.node(n).data {
                NodeData::Element(_) => {
                    let Some(style) = self.styles.get(n) else {
                        continue;
                    };
                    if style.display() == Display::None {
                        continue;
                    }
                    collect_style_images(style, n, &mut found);
                    for pseudo in [
                        PseudoElement::Before,
                        PseudoElement::After,
                        PseudoElement::Marker,
                    ] {
                        if let Some(ps) = self.styles.pseudo(n, pseudo) {
                            collect_style_images(ps, n, &mut found);
                        }
                    }
                }
                // A dirty root can be the Document node itself.
                NodeData::Document => {}
                _ => continue,
            }
            // Children in reverse so the stack pops them in tree order.
            let mut child = self.doc.last_child(n);
            while let Some(c) = child {
                stack.push(c);
                child = self.doc.prev_sibling(c);
            }
        }
        for (url, node, layout) in found {
            if Url::parse(&url).is_ok() {
                self.request_css_image(&url, node, layout);
            }
        }
    }

    /// Lay out what is dirty. Pushes `ContentSizeChanged` when the canvas
    /// size changes.
    pub(crate) fn update_layout(&mut self) {
        let flags = self.root_flags();
        if !self.layout_forced
            && !flags.intersects(
                NodeFlags::LAYOUT_DIRTY
                    | NodeFlags::DESCENDANT_LAYOUT_DIRTY
                    | NodeFlags::CHILDREN_DIRTY,
            )
        {
            return;
        }
        let start = Instant::now();
        let ctx = LayoutContext {
            styles: &self.styles,
            text: &*self.env.text,
            images: &self.resources,
            viewport: self.device.viewport,
        };
        let stats = self.layout.layout(&mut self.doc, &ctx);
        self.timings.layout = start.elapsed();
        self.timings.layout_total += self.timings.layout;
        self.timings.boxes_laid_out = stats.boxes_laid_out;
        self.layout_forced = false;
        self.repaint = true;
        self.scroll_containers = None;
        self.layout_count += 1;
        let size = sanitize_size(self.layout.content_size());
        if size != self.content_size {
            self.content_size = size;
            self.events.push(EngineEvent::ContentSizeChanged(size));
        }
    }

    /// Forget every computed style, box and fragment: the next update
    /// computes them anew from the document, as for a page just loaded.
    pub(crate) fn discard_rendering(&mut self) {
        self.styles = StyleMap::new();
        self.layout = LayoutTree::new();
        self.stylist.invalidate_sheets();
        self.full_restyle = true;
        self.layout_forced = true;
        self.refresh_author_sheets();
    }

    /// Bring style and layout up to date now, for a script that reads
    /// geometry or computed values (CSSOM View, CSSOM §9): what it changed
    /// so far counts, and only what is dirty is recomputed.
    pub(crate) fn flush_layout(&mut self) {
        self.update_style();
        self.update_layout();
    }

    /// Whether the display list must be rebuilt.
    pub(crate) fn needs_paint(&self) -> bool {
        self.repaint || self.painted_generation != Some(self.doc.generation())
    }

    /// Build the display list for `visible` (page coordinates).
    pub(crate) fn paint(&mut self, visible: Rect) -> DisplayList {
        let start = Instant::now();
        let mut list = {
            let ctx = PaintContext {
                doc: &self.doc,
                styles: &self.styles,
                layout: &self.layout,
                images: &self.decoded,
                resources: &self.resources,
                scroll_offsets: &self.scroll_offsets,
                visible,
            };
            build_display_list(&ctx)
        };
        // Make sure every referenced image travels with the list.
        for item in &list.items {
            if let DisplayItem::Image { image, .. } = item
                && !list.images.contains_key(image)
                && let Some(data) = self.decoded.get(image)
            {
                list.images.insert(*image, data.clone());
            }
        }
        if self.painted_generation != Some(self.doc.generation()) {
            // Every node by arena index: no traversal or allocation (this
            // runs on every frame after a change).
            let count = u32::try_from(self.doc.len()).unwrap_or(u32::MAX);
            for i in 1..=count {
                if let Some(n) = NodeId::from_u32(i) {
                    self.doc.node_mut(n).flags.remove(NodeFlags::PAINT_DIRTY);
                }
            }
        }
        self.painted_generation = Some(self.doc.generation());
        self.repaint = false;
        self.timings.paint = start.elapsed();
        self.timings.paint_total += self.timings.paint;
        self.timings.display_items = list.items.len();
        list
    }

    pub(crate) fn invalidate_paint(&mut self) {
        self.repaint = true;
    }

    /// The device the page is styled for (media queries, `srcset`).
    pub(crate) fn device(&self) -> &Device {
        &self.device
    }

    /// Tests: replace computed styles, then scan them for CSS images as a
    /// full restyle would.
    #[cfg(test)]
    pub(crate) fn test_set_styles_and_scan(&mut self, f: impl FnOnce(&mut StyleMap)) {
        f(&mut self.styles);
        self.scan_css_images(None);
    }

    // ------------------------------------------------------------------
    // Hit testing, element state, links
    // ------------------------------------------------------------------

    /// The topmost box at `point` (page coordinates, see
    /// [`crate::messages`]), honouring the scroll offsets of nested scroll
    /// containers and the root scroll offset `root_scroll` (boxes fixed to
    /// the viewport are at `point - root_scroll`).
    pub(crate) fn hit_test(&self, point: Point, root_scroll: Point) -> Option<HitTestResult> {
        if !point.x.is_finite() || !point.y.is_finite() {
            return None;
        }
        self.layout
            .hit_test_scrolled(point, root_scroll, &self.scroll_offsets)
    }

    /// The element for a hit (text hits report their parent element).
    pub(crate) fn hit_element(&self, hit: &HitTestResult) -> Option<NodeId> {
        self.doc.get(hit.node)?;
        if self.doc.is_element(hit.node) {
            Some(hit.node)
        } else {
            self.doc.parent_element(hit.node)
        }
    }

    /// Inclusive element ancestors of `node`, innermost first.
    pub(crate) fn element_chain(&self, node: Option<NodeId>) -> Vec<NodeId> {
        let Some(node) = node else {
            return Vec::new();
        };
        self.doc
            .ancestors(node)
            .filter(|&n| self.doc.is_element(n))
            .take(MAX_CHAIN)
            .collect()
    }

    /// Move `bit` from the elements of `old` to those of `new`, telling the
    /// stylist about each change (Selectors 4 §9 user action
    /// pseudo-classes: `:hover` and `:active` also match ancestors).
    pub(crate) fn move_state(&mut self, old: &[NodeId], new: &[NodeId], bit: ElementState) {
        let new_set: HashSet<NodeId> = new.iter().copied().collect();
        let old_set: HashSet<NodeId> = old.iter().copied().collect();
        for &n in old.iter().filter(|n| !new_set.contains(n)) {
            self.change_state(n, |s| s.remove(bit));
        }
        for &n in new.iter().filter(|n| !old_set.contains(n)) {
            self.change_state(n, |s| s.insert(bit));
        }
    }

    fn change_state(&mut self, node: NodeId, f: impl FnOnce(&mut ElementState)) {
        let Some(el) = self.doc.element(node) else {
            return;
        };
        let old = el.state;
        let mut new = old;
        f(&mut new);
        if new == old {
            return;
        }
        self.doc.set_element_state(node, new);
        self.stylist
            .invalidate_state_change(&mut self.doc, node, old, new);
    }

    /// The hyperlink containing `node`: an HTML `a`/`area` or SVG `a`
    /// with an `href` (or `xlink:href`), resolved against the base URL
    /// (HTML §4.6.2 "following hyperlinks").
    pub(crate) fn link_for(&self, node: NodeId) -> Option<(NodeId, Url)> {
        for n in self.doc.ancestors(node).take(MAX_CHAIN) {
            let Some(el) = self.doc.element(n) else {
                continue;
            };
            let href = match el.name.ns {
                Namespace::Html
                    if el.local_name() == &atoms::A || el.local_name() == &atoms::AREA =>
                {
                    el.get_attr(&atoms::HREF)
                }
                Namespace::Svg if el.local_name() == &atoms::A => el
                    .get_attr(&atoms::HREF)
                    .or_else(|| el.get_attr_ns(&Namespace::XLink, &atoms::HREF)),
                _ => None,
            };
            if let Some(href) = href {
                return self.resolve(href).map(|u| (n, u));
            }
        }
        None
    }

    /// The `target` of a link element, else the `<base target>`.
    pub(crate) fn link_target(&self, link: NodeId) -> Option<String> {
        self.doc
            .element(link)
            .and_then(|e| e.get_attr(&atoms::TARGET))
            .map(str::to_string)
            .or_else(|| self.base_target.clone())
            .filter(|t| !t.trim().is_empty())
    }

    pub(crate) fn link_has_rel(&self, link: NodeId, token: &str) -> bool {
        self.doc
            .element(link)
            .and_then(|e| e.get_attr(&atoms::REL))
            .is_some_and(|r| rel_tokens(r).iter().any(|t| t == token))
    }

    /// The cursor for `element` (CSS UI 4 §6.1 `cursor`; `auto` is a
    /// pointer over links and a text cursor over text).
    pub(crate) fn cursor_for(
        &self,
        element: Option<NodeId>,
        over_text: bool,
        over_link: bool,
    ) -> CursorKind {
        let cursor = element
            .and_then(|n| self.styles.get(n))
            .map(|s| s.inherited.cursor.clone())
            .unwrap_or_default();
        match cursor {
            Cursor::Auto => {
                if over_link {
                    CursorKind::Pointer
                } else if over_text {
                    CursorKind::Text
                } else {
                    CursorKind::Default
                }
            }
            Cursor::Pointer => CursorKind::Pointer,
            Cursor::Text | Cursor::VerticalText => CursorKind::Text,
            Cursor::Move | Cursor::AllScroll => CursorKind::Move,
            Cursor::Wait => CursorKind::Wait,
            Cursor::Progress => CursorKind::Progress,
            Cursor::Help => CursorKind::Help,
            Cursor::Crosshair | Cursor::Cell => CursorKind::Crosshair,
            Cursor::NotAllowed | Cursor::NoDrop => CursorKind::NotAllowed,
            Cursor::Grab => CursorKind::Grab,
            Cursor::Grabbing => CursorKind::Grabbing,
            Cursor::EwResize | Cursor::EResize | Cursor::WResize | Cursor::ColResize => {
                CursorKind::ResizeEw
            }
            Cursor::NsResize | Cursor::NResize | Cursor::SResize | Cursor::RowResize => {
                CursorKind::ResizeNs
            }
            _ => CursorKind::Default,
        }
    }

    // ------------------------------------------------------------------
    // Fragments and scrolling
    // ------------------------------------------------------------------

    /// HTML §7.4.6.4 "find a potential indicated element" and "the
    /// indicated part": an element with the id, else an `a` with the name,
    /// first as written, then percent-decoded; `top` (ASCII
    /// case-insensitive) and the empty fragment mean the top.
    pub(crate) fn indicated_part(&self, fragment: &str) -> Indicated {
        if fragment.is_empty() {
            return Indicated::Top;
        }
        if let Some(n) = self.find_potential_indicated(fragment) {
            return Indicated::Element(n);
        }
        let decoded =
            String::from_utf8_lossy(&crate::documents::percent_decode(fragment)).into_owned();
        if let Some(n) = self.find_potential_indicated(&decoded) {
            return Indicated::Element(n);
        }
        if decoded.eq_ignore_ascii_case("top") {
            return Indicated::Top;
        }
        Indicated::Nothing
    }

    fn find_potential_indicated(&self, fragment: &str) -> Option<NodeId> {
        let root = self.doc.root();
        self.doc.get_element_by_id(root, fragment).or_else(|| {
            self.doc.descendants(root).find(|&n| {
                self.doc.is_html_element(n, &atoms::A)
                    && self
                        .doc
                        .element(n)
                        .and_then(|e| e.get_attr(&atoms::NAME))
                        .is_some_and(|name| name == fragment)
            })
        })
    }

    /// Set the `:target` element (Selectors 4 §8.3).
    pub(crate) fn set_target(&mut self, target: Option<NodeId>) {
        if self.target == target {
            return;
        }
        if let Some(old) = self.target.take() {
            self.change_state(old, |s| s.remove(ElementState::TARGET));
        }
        if let Some(new) = target {
            self.change_state(new, |s| s.insert(ElementState::TARGET));
        }
        self.target = target;
    }

    /// The root scroll position that brings `node` into view ("scroll an
    /// element into view" with block `start`, inline `nearest`).
    pub(crate) fn scroll_position_for(&self, node: NodeId, current: Point) -> Option<Point> {
        let rect = self
            .layout
            .border_boxes(node)
            .into_iter()
            .find(|r| r.is_finite())?;
        let vw = self.device.viewport.width;
        let x = if rect.min_x() >= current.x && rect.max_x() <= current.x + vw {
            current.x
        } else {
            rect.min_x()
        };
        Some(self.clamp_scroll(Point::new(x, rect.min_y())))
    }

    /// Clamp a root scroll position to the scrollable range.
    pub(crate) fn clamp_scroll(&self, p: Point) -> Point {
        let max_x = (self.content_size.width - self.device.viewport.width).max(0.0);
        let max_y = (self.content_size.height - self.device.viewport.height).max(0.0);
        let fx = if p.x.is_finite() { p.x } else { 0.0 };
        let fy = if p.y.is_finite() { p.y } else { 0.0 };
        Point::new(fx.clamp(0.0, max_x), fy.clamp(0.0, max_y))
    }

    /// Nested scroll containers (collected lazily from the fragment tree
    /// after each layout).
    pub(crate) fn scroll_containers(&mut self) -> &[ScrollContainer] {
        if self.scroll_containers.is_none() {
            self.scroll_containers = Some(collect_scroll_containers(&self.layout));
        }
        self.scroll_containers.as_deref().unwrap_or(&[])
    }
}

fn sanitize_size(s: Size) -> Size {
    let f = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0e7)
        } else {
            0.0
        }
    };
    Size::new(f(s.width), f(s.height))
}

/// Topmost nodes with `STYLE_DIRTY`, following `DESCENDANT_STYLE_DIRTY`
/// paths. `None` when there are so many that a full scan is cheaper.
fn collect_style_dirty_roots(doc: &Document) -> Option<Vec<NodeId>> {
    let mut roots = Vec::new();
    let mut stack = vec![doc.root()];
    while let Some(n) = stack.pop() {
        let flags = doc.node(n).flags;
        if flags.contains(NodeFlags::STYLE_DIRTY) {
            roots.push(n);
            if roots.len() > 10_000 {
                return None;
            }
            continue;
        }
        if flags.contains(NodeFlags::DESCENDANT_STYLE_DIRTY) {
            stack.extend(doc.children(n));
        }
    }
    Some(roots)
}

fn collect_style_images(
    style: &ferrite_css::ComputedStyle,
    node: NodeId,
    out: &mut Vec<(String, NodeId, bool)>,
) {
    for layer in style.background.layers.iter() {
        if let Some(ImageValue::Url(u)) = &layer.image {
            out.push((u.to_string(), node, false));
        }
    }
    // `border-image-source` (CSS Backgrounds 3 §4.1; painted by
    // ferrite-paint, no layout effect).
    if let Some(ImageValue::Url(u)) = &style.border.border_image.source {
        out.push((u.to_string(), node, false));
    }
    let is_list_item = matches!(
        style.display(),
        Display::Normal {
            list_item: true,
            ..
        }
    );
    if is_list_item && let Some(ImageValue::Url(u)) = &style.inherited.list_style_image {
        out.push((u.to_string(), node, true));
    }
    if let ferrite_css::values::Content::Items(items) = &style.content.content {
        for item in items {
            if let ContentItem::Image(ImageValue::Url(u)) = item {
                out.push((u.to_string(), node, true));
            }
        }
    }
}

/// Walk the fragment tree for scroll containers (boxes with a
/// `scroll_id`), with their scrollports in page coordinates.
fn collect_scroll_containers(layout: &LayoutTree) -> Vec<ScrollContainer> {
    let mut out = Vec::new();
    let Some(root) = layout.fragments().root.as_ref() else {
        return out;
    };
    // (fragment, parent origin, enclosing containers)
    enum Item<'a> {
        Box(&'a BoxFragment, Point, Vec<u64>),
        Frag(&'a Fragment, Point, Vec<u64>),
    }
    let mut stack = vec![Item::Box(root, Point::ZERO, Vec::new())];
    let mut visited = 0usize;
    while let Some(item) = stack.pop() {
        visited += 1;
        if visited > 2_000_000 {
            break;
        }
        let (b, origin, ancestors) = match item {
            Item::Box(b, o, a) => (b, o, a),
            Item::Frag(f, o, a) => match f {
                Fragment::Box(b) => (&**b, o, a),
                Fragment::Line(l) => {
                    let lo = Point::new(o.x + l.rect.x(), o.y + l.rect.y());
                    for c in &l.children {
                        stack.push(Item::Frag(c, lo, a.clone()));
                    }
                    continue;
                }
                Fragment::Text(_) => continue,
            },
        };
        let abs = Point::new(origin.x + b.border_box.x(), origin.y + b.border_box.y());
        let mut child_ancestors = ancestors.clone();
        if let Some(id) = b.scroll_id {
            let padding = b.padding_box().translate(abs.x, abs.y);
            let overflow = b.scrollable_overflow;
            let pb = b.padding_box();
            let max = Point::new(
                (overflow.max_x() - pb.max_x()).max(0.0),
                (overflow.max_y() - pb.max_y()).max(0.0),
            );
            let user_scrollable = |o: Overflow| matches!(o, Overflow::Scroll | Overflow::Auto);
            out.push(ScrollContainer {
                id,
                rect: padding,
                max,
                scroll_x: user_scrollable(b.style.box_.overflow_x),
                scroll_y: user_scrollable(b.style.box_.overflow_y),
                ancestors: ancestors.clone(),
            });
            child_ancestors.push(id);
        }
        for c in &b.children {
            stack.push(Item::Frag(c, abs, child_ancestors.clone()));
        }
    }
    out
}
