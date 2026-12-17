//! The UI ↔ engine message boundary. Everything here is plain data
//! (serde-serializable except the shared display list `Arc`, whose image
//! table becomes shared memory when tabs move out of process).
//!
//! # Coordinates, zoom and scrolling
//!
//! - **Window points**: the UI's device-independent pixels; equal to CSS
//!   px at 100% page zoom. [`EngineCommand::Resize`] carries the page
//!   viewport in window points and the screen's device pixel ratio.
//! - **Page zoom** ([`EngineCommand::SetZoom`]) is applied by the engine:
//!   the layout viewport in CSS px is `viewport / zoom`, and media queries
//!   and image selection see a device pixel ratio of
//!   `device_pixel_ratio × zoom` (the rasterization scale). Display lists
//!   are always in CSS px; the UI draws them scaled by `zoom`.
//! - **Page coordinates**: CSS px from the top-left of the canvas (the
//!   root scroller's content). Every [`InputEvent`] position is in page
//!   coordinates: `window point relative to the page viewport / zoom +
//!   root scroll offset`. Frames, damage and [`EngineEvent::ScrolledTo`]
//!   use page coordinates too.
//! - **Root scrolling is UI-side**: the UI scrolls the root for wheel and
//!   trackpad input without a round trip and reports the result with
//!   [`EngineCommand::ScrollTo`], so the engine can paint the right region,
//!   save the position in session history and scroll by keyboard from it.
//!   The engine scrolls the root itself for fragment navigation, history
//!   traversal and keyboard scrolling, and reports it with
//!   [`EngineEvent::ScrolledTo`]; the UI applies that position (echoing it
//!   back with `ScrollTo` is harmless).
//! - **Nested scroll containers are engine-side**: the UI forwards every
//!   wheel event as [`InputEvent::Wheel`]; the engine scrolls the innermost
//!   user-scrollable container under the pointer (chaining outward while a
//!   container is at its limit) and sends a new frame with updated
//!   `PushScrollFrame` offsets. Known Milestone 2 limitation: there is no
//!   arbitration with root scrolling yet, so a wheel over a vertically
//!   scrollable nested box may scroll both.
//! - **Frames** are coalesced to at most one per ~16 ms while things change,
//!   and none are sent while the tab is hidden ([`EngineCommand::SetVisible`]).
//! - **Animation frames** (HTML §8.1.7.3 "update the rendering", §8.10
//!   `requestAnimationFrame`) are paced by the display: when the page has
//!   animation frame callbacks waiting, the engine sends
//!   [`EngineEvent::AnimationFrameRequested`] once (it does not repeat it
//!   until the request has been answered). The UI answers with exactly one
//!   [`EngineCommand::AnimationFrame`] from the next GPUI frame callback of
//!   the window showing the tab; several requests before that frame get one
//!   answer. Hidden tabs get no animation frames: the UI keeps the request
//!   pending and answers it at the first frame after the tab is shown.

use std::sync::Arc;

use ferrite_gfx::{Point, Rect, Size};
use ferrite_paint::DisplayList;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TabId(pub u64);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    /// Cmd on macOS, Windows key elsewhere.
    pub platform: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    /// Only reported to the page: the traversal is the browser UI's, which
    /// sends [`EngineCommand::GoBack`] (it also handles presses outside the
    /// page, and only one of the two may act on a press).
    Back,
    /// As [`Self::Back`], with [`EngineCommand::GoForward`].
    Forward,
}

/// Input events. Positions are in page coordinates (CSS px from the
/// top-left of the canvas: viewport-relative window point / zoom + root
/// scroll offset; see the module docs).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    MouseDown {
        position: Point,
        button: MouseButton,
        modifiers: Modifiers,
        click_count: u32,
    },
    MouseUp {
        position: Point,
        button: MouseButton,
        modifiers: Modifiers,
    },
    MouseMove {
        position: Point,
        modifiers: Modifiers,
    },
    MouseLeave,
    /// Scroll delta in CSS px (positive = content moves up / reveals below).
    /// The root is scrolled by the UI; the engine scrolls nested scroll
    /// containers under `position` (see the module docs).
    Wheel {
        position: Point,
        delta: Point,
        modifiers: Modifiers,
    },
    KeyDown {
        /// DOM `KeyboardEvent.key` value ("a", "Enter", "ArrowDown", …).
        key: String,
        modifiers: Modifiers,
        repeat: bool,
    },
    KeyUp {
        key: String,
        modifiers: Modifiers,
    },
    /// Committed text input (after IME composition).
    TextInput {
        text: String,
    },
}

/// Commands from the UI to a tab's engine thread.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum EngineCommand {
    /// Navigate to user input (a URL, a host like "wikipedia.org", or a search query).
    Navigate {
        input: String,
    },
    Reload {
        bypass_cache: bool,
    },
    Stop,
    GoBack,
    GoForward,
    /// Page viewport size in window points (CSS px at 100% zoom) and the
    /// screen's device pixel ratio. The engine applies the page zoom:
    /// layout viewport = `viewport / zoom`, effective DPR =
    /// `device_pixel_ratio × zoom` (see the module docs).
    Resize {
        viewport: Size,
        device_pixel_ratio: f32,
    },
    /// Page zoom factor (1.0 = 100%; clamped to 0.25–5). Changes the layout
    /// viewport (`viewport / zoom`) and the effective DPR (`dpr × zoom`).
    SetZoom(f32),
    /// The UI scrolled the root scroller to this position (page
    /// coordinates, CSS px; UI-driven smooth scrolling). Keeps the engine's
    /// root scroll offset, painted region and history entry up to date.
    ScrollTo(Point),
    Input(InputEvent),
    /// Tab became visible/hidden (hidden tabs throttle timers and rendering).
    SetVisible(bool),
    /// A display-synchronized rendering opportunity, answering
    /// [`EngineEvent::AnimationFrameRequested`]: the window showing the tab
    /// is drawing a frame (sent from GPUI's next-frame callback). The engine
    /// timestamps it on receipt and runs "update the rendering" (HTML
    /// §8.1.7.3): the animation frame callbacks with that timestamp, then
    /// style, layout and paint. See the module docs.
    AnimationFrame,
    Shutdown,
}

/// TLS/security state of the committed document, for the address bar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SecurityState {
    /// `ferrite:` / `about:` internal pages.
    Internal,
    /// `file:` or `data:`.
    Local,
    Insecure,
    Secure {
        protocol: String,
        cipher: String,
        certificate_subject: Option<String>,
    },
}

/// One rendered frame.
#[derive(Clone, Debug)]
pub struct Frame {
    pub display_list: Arc<DisplayList>,
    /// Damage in page coordinates since the previous frame (`None` = everything).
    pub damage: Option<Vec<Rect>>,
    /// Monotonic per tab.
    pub epoch: u64,
    /// Root scroll position the frame was built for.
    pub scroll: Point,
}

/// Mouse cursor requested by the page (CSS `cursor` used value).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorKind {
    Default,
    Pointer,
    Text,
    Crosshair,
    Move,
    NotAllowed,
    Wait,
    Progress,
    Help,
    ResizeEw,
    ResizeNs,
    Grab,
    Grabbing,
}

/// Events from a tab's engine thread to the UI.
#[derive(Clone, Debug)]
pub enum EngineEvent {
    Frame(Frame),
    /// A navigation to `url` started. `browser_initiated`: the user started
    /// it from the browser's own UI (a typed URL, the Reload, Back and
    /// Forward buttons); only then does the address bar show the pending
    /// `url`. A page's own navigations and clicked links leave it alone, so
    /// a page cannot make the bar name another site while it stays on
    /// screen.
    NavigationStarted {
        url: String,
        browser_initiated: bool,
    },
    /// A new document was committed: the UI starts afresh (URL bar,
    /// security indicator, title, favicon, scroll position). Same-document
    /// navigations send [`EngineEvent::DocumentUrlChanged`] instead.
    Committed {
        url: String,
        security: SecurityState,
    },
    /// The current document's URL and security state, with the document
    /// itself unchanged: after a fragment navigation, `pushState()` and
    /// `replaceState()`, a traversal within the document, and whenever a
    /// navigation ends without a commit (`204`/`205`, Stop, one a
    /// same-document navigation cancelled), so the address bar shows the
    /// document on screen again. The UI updates the URL and the security
    /// indicator and nothing else (title, favicon, hovered link, cursor,
    /// load error and scroll stay).
    DocumentUrlChanged {
        url: String,
        security: SecurityState,
    },
    /// The document title (`<title>` with whitespace collapsed; the file
    /// name for text and image documents; the URL when there is none).
    TitleChanged(String),
    /// 0.0–1.0.
    LoadProgress(f32),
    /// Loading ended: the document and its subresources (style sheets,
    /// imports, images) loaded or failed, or the user pressed Stop.
    LoadFinished,
    LoadFailed {
        url: String,
        error: String,
    },
    HistoryChanged {
        can_go_back: bool,
        can_go_forward: bool,
    },
    CursorChanged(CursorKind),
    /// Hovered link URL for the status bubble (`None` to hide).
    HoveredLink(Option<String>),
    /// Canvas size and root scroll limits changed.
    ContentSizeChanged(Size),
    /// The engine scrolled the root (e.g. fragment navigation, keyboard,
    /// history traversal); page coordinates.
    ScrolledTo(Point),
    Favicon(Option<Arc<ferrite_gfx::ImageData>>),
    /// The engine thread panicked or failed; the UI shows a crash page.
    Crashed {
        reason: String,
    },
    /// The page has animation frame callbacks (`requestAnimationFrame`)
    /// waiting: answer with one [`EngineCommand::AnimationFrame`] at the
    /// next frame of the window showing the tab (not while it is hidden).
    /// Sent once per outstanding request. See the module docs.
    AnimationFrameRequested,
    /// The tab's event loop has not answered for several seconds (a script
    /// that does not end, or very long work). Sent by the browser side of a
    /// tab in its own process, never by an engine.
    Unresponsive,
    /// The event loop answers again after [`EngineEvent::Unresponsive`].
    Responsive,
}
