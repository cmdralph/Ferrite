//! The UI ↔ engine message boundary. Everything here is plain data
//! (serde-serializable except the shared display list `Arc`, whose image
//! table becomes shared memory when tabs move out of process).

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
    Back,
    Forward,
}

/// Input in CSS px relative to the top-left of the page viewport.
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
    /// Viewport size in CSS px and device pixel ratio (DPI × zoom).
    Resize {
        viewport: Size,
        device_pixel_ratio: f32,
    },
    /// Page zoom factor (1.0 = 100%).
    SetZoom(f32),
    /// The UI scrolled the root scroller to this position (UI-driven smooth scrolling).
    ScrollTo(Point),
    Input(InputEvent),
    /// Tab became visible/hidden (hidden tabs throttle timers and rendering).
    SetVisible(bool),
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
    NavigationStarted {
        url: String,
    },
    /// The new document was committed (URL bar and security indicator update).
    Committed {
        url: String,
        security: SecurityState,
    },
    TitleChanged(String),
    /// 0.0–1.0.
    LoadProgress(f32),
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
    /// The engine scrolled the root (e.g. fragment navigation, keyboard).
    ScrolledTo(Point),
    Favicon(Option<Arc<ferrite_gfx::ImageData>>),
    /// The engine thread panicked or failed; the UI shows a crash page.
    Crashed {
        reason: String,
    },
}
