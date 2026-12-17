//! The chrome's tab model, with no GPUI dependency (unit-tested here):
//!
//! - [`TabList`]: an ordered tab strip with an active tab and the usual
//!   browser rules for opening, closing and switching tabs.
//! - [`PageState`]: what the chrome knows about one tab's page, updated from
//!   [`EngineEvent`]s by [`PageState::apply`].
//! - Page zoom steps ([`zoom_in`], [`zoom_out`]) and keyboard scrolling
//!   ([`keyboard_scroll`]).
//!
//! Everything coming from the engine is treated as hostile: titles and link
//! URLs are sanitized and length-capped, progress values are clamped, and
//! non-finite geometry is ignored.

use std::sync::Arc;

use ferrite_engine::messages::CursorKind;
use ferrite_engine::{EngineEvent, SecurityState};
use ferrite_gfx::{ImageData, Point, Size};
use ferrite_paint::DisplayList;

/// Longest tab/window title kept, in chars (Chromium uses 1024 for tab
/// strip titles).
pub const MAX_TITLE_CHARS: usize = 1024;
/// Longest hovered-link URL kept for the status bubble, in bytes.
pub const MAX_STATUS_LEN: usize = 2048;
/// Longest URL shown in the address bar while not editing, in bytes (the
/// full URL is kept for reloading and editing).
pub const MAX_DISPLAY_URL_LEN: usize = 4096;
/// Title of a tab with neither a title nor a URL.
pub const NEW_TAB_TITLE: &str = "New Tab";
/// What the crash overlay says after the user ended a page that did not
/// respond ([`PageState::close_unresponsive`]).
pub const CLOSED_UNRESPONSIVE_REASON: &str = "You closed this page because it stopped responding.";

/// An ordered list of tabs with one active tab (when not empty).
#[derive(Clone, Debug)]
pub struct TabList<T> {
    tabs: Vec<T>,
    active: usize,
}

impl<T> Default for TabList<T> {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
        }
    }
}

impl<T> TabList<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.tabs.iter()
    }

    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, T> {
        self.tabs.iter_mut()
    }

    pub fn get(&self, index: usize) -> Option<&T> {
        self.tabs.get(index)
    }

    pub fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        self.tabs.get_mut(index)
    }

    /// Index of the active tab (`None` when empty).
    pub fn active_index(&self) -> Option<usize> {
        (!self.tabs.is_empty()).then_some(self.active)
    }

    pub fn active(&self) -> Option<&T> {
        self.tabs.get(self.active)
    }

    pub fn active_mut(&mut self) -> Option<&mut T> {
        self.tabs.get_mut(self.active)
    }

    /// Index of the first tab matching `pred`.
    pub fn position(&self, pred: impl FnMut(&T) -> bool) -> Option<usize> {
        self.tabs.iter().position(pred)
    }

    /// Append a tab at the end. Returns its index. The active tab does not
    /// change (except that the first tab becomes active).
    pub fn push(&mut self, tab: T) -> usize {
        self.tabs.push(tab);
        self.tabs.len() - 1
    }

    /// Insert a tab at `index` (clamped to the end). Returns its index. The
    /// active tab stays the same tab.
    pub fn insert(&mut self, index: usize, tab: T) -> usize {
        let index = index.min(self.tabs.len());
        let had_tabs = !self.tabs.is_empty();
        self.tabs.insert(index, tab);
        if had_tabs && index <= self.active {
            self.active += 1;
        }
        index
    }

    /// Make tab `index` active. Returns false if it does not exist or was
    /// already active.
    pub fn activate(&mut self, index: usize) -> bool {
        if index >= self.tabs.len() || index == self.active {
            return false;
        }
        self.active = index;
        true
    }

    /// Remove tab `index`. Closing the active tab activates the tab that
    /// takes its place (the one to its right), or the new last tab when it
    /// was the last one, as Chromium does for tabs without an opener.
    pub fn remove(&mut self, index: usize) -> Option<T> {
        if index >= self.tabs.len() {
            return None;
        }
        let tab = self.tabs.remove(index);
        if index < self.active {
            self.active -= 1;
        }
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len().saturating_sub(1);
        }
        Some(tab)
    }

    /// Activate the next tab, wrapping around (Ctrl+Tab).
    pub fn activate_next(&mut self) -> bool {
        if self.tabs.len() < 2 {
            return false;
        }
        self.active = (self.active + 1) % self.tabs.len();
        true
    }

    /// Activate the previous tab, wrapping around (Ctrl+Shift+Tab).
    pub fn activate_previous(&mut self) -> bool {
        if self.tabs.len() < 2 {
            return false;
        }
        self.active = (self.active + self.tabs.len() - 1) % self.tabs.len();
        true
    }

    /// Activate the `n`th tab, counting from 1 (Cmd/Ctrl+1..8). Does
    /// nothing when there are fewer tabs.
    pub fn activate_number(&mut self, n: usize) -> bool {
        match n.checked_sub(1) {
            Some(index) => self.activate(index),
            None => false,
        }
    }

    /// Activate the last tab (Cmd/Ctrl+9).
    pub fn activate_last(&mut self) -> bool {
        match self.tabs.len().checked_sub(1) {
            Some(last) => self.activate(last),
            None => false,
        }
    }
}

/// Why a load failed, for the chrome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadError {
    pub url: String,
    pub error: String,
}

/// What [`PageState::apply`] changed, so the window can update only what is
/// needed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Changes {
    /// Something drawn in the chrome (tab strip, toolbar, overlays).
    pub chrome: bool,
    /// The title (window title and tab label).
    pub title: bool,
    /// The URL shown in the address bar.
    pub url: bool,
    /// A new frame to paint.
    pub frame: bool,
    /// The favicon.
    pub favicon: bool,
    /// The engine scrolled the root scroller here (CSS px).
    pub scroll_to: Option<Point>,
    /// A new document was committed (resets per-document UI state).
    pub committed: bool,
    /// The tab crashed.
    pub crashed: bool,
}

impl Changes {
    pub fn any(&self) -> bool {
        self.chrome
            || self.title
            || self.url
            || self.frame
            || self.favicon
            || self.scroll_to.is_some()
            || self.committed
            || self.crashed
    }
}

/// What the chrome knows about one tab's page.
#[derive(Clone, Debug)]
pub struct PageState {
    /// The URL shown when the address bar is not being edited: the pending
    /// navigation's URL while loading, then the committed URL.
    pub url: String,
    /// Sanitized page title (empty when the page has none).
    pub title: String,
    /// Security state of the committed document (`None` before the first
    /// commit).
    pub security: Option<SecurityState>,
    pub loading: bool,
    /// Load progress in `0..=1` (meaningful while `loading`).
    pub progress: f32,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub cursor: CursorKind,
    /// Sanitized, length-capped hovered link URL.
    pub hovered_link: Option<String>,
    pub content_size: Option<Size>,
    pub favicon: Option<Arc<ImageData>>,
    /// The newest frame's display list.
    pub display_list: Option<Arc<DisplayList>>,
    /// Epoch of `display_list` (frames with older epochs are ignored).
    pub epoch: Option<u64>,
    /// Whether a frame arrived after the last load ended. The engine paints
    /// on its own schedule, so the frame showing a finished load usually
    /// arrives shortly *after* `LoadFinished` (`ferrite --capture` waits for
    /// it).
    pub frame_after_load: bool,
    pub load_error: Option<LoadError>,
    /// Why the engine crashed, while the crash overlay is shown.
    pub crashed: Option<String>,
    /// The engine asked for an animation frame
    /// ([`EngineEvent::AnimationFrameRequested`]) that has not been sent
    /// yet. Several requests coalesce into one; it stays set while the tab
    /// is hidden. Taken with [`PageState::take_animation_frame_request`].
    pub animation_frame_requested: bool,
    /// The engine reported [`EngineEvent::Unresponsive`] and neither
    /// [`EngineEvent::Responsive`], a crash nor a new engine has ended that
    /// since. Set whether or not the user chose to wait.
    pub unresponsive: bool,
    /// The user chose Wait for the current unresponsive spell: the bar stays
    /// hidden until the next [`EngineEvent::Unresponsive`].
    pub waiting: bool,
    /// The overlay is there because the user ended the page
    /// ([`PageState::close_unresponsive`]), not because it crashed.
    pub closed_by_user: bool,
}

impl Default for PageState {
    fn default() -> Self {
        Self {
            url: String::new(),
            title: String::new(),
            security: None,
            loading: false,
            progress: 0.0,
            can_go_back: false,
            can_go_forward: false,
            cursor: CursorKind::Default,
            hovered_link: None,
            content_size: None,
            favicon: None,
            display_list: None,
            epoch: None,
            frame_after_load: false,
            load_error: None,
            crashed: None,
            animation_frame_requested: false,
            unresponsive: false,
            waiting: false,
            closed_by_user: false,
        }
    }
}

/// Progress shown as soon as a navigation starts, so the bar is visible
/// before the first byte arrives (Chromium starts at 10%).
pub const INITIAL_PROGRESS: f32 = 0.1;

impl PageState {
    /// State for a tab about to navigate to `url` (empty for a blank tab).
    pub fn new(url: &str) -> Self {
        Self {
            url: url.to_owned(),
            ..Self::default()
        }
    }

    /// The tab label: the title, else the URL, else "New Tab".
    pub fn display_title(&self) -> &str {
        if !self.title.is_empty() {
            &self.title
        } else if !self.url.is_empty() {
            truncate_bytes(&self.url, MAX_DISPLAY_URL_LEN)
        } else {
            NEW_TAB_TITLE
        }
    }

    /// The URL for the address bar's non-editing display (length-capped).
    pub fn display_url(&self) -> &str {
        truncate_bytes(&self.url, MAX_DISPLAY_URL_LEN)
    }

    /// Fold one engine event into the state.
    pub fn apply(&mut self, event: EngineEvent) -> Changes {
        let mut changes = Changes::default();
        match event {
            EngineEvent::Frame(frame) => {
                if self.epoch.is_some_and(|e| frame.epoch < e) {
                    return changes;
                }
                self.epoch = Some(frame.epoch);
                self.display_list = Some(frame.display_list);
                self.frame_after_load = !self.loading;
                changes.frame = true;
            }
            EngineEvent::NavigationStarted {
                url,
                browser_initiated,
            } => {
                self.loading = true;
                self.frame_after_load = false;
                self.progress = INITIAL_PROGRESS;
                self.load_error = None;
                // Only the user's own navigations (typed URL, Reload, Back
                // and Forward) put the pending URL in the address bar: a
                // page's navigation may never come to anything (`204`, a
                // hanging server), and the bar must keep naming the
                // document on screen.
                if browser_initiated && self.url != url {
                    self.url = url;
                    // The lock belongs to the document that was committed,
                    // not to a page that is still to come: whenever the bar
                    // shows another URL than the document's, it shows no
                    // lock (`DocumentUrlChanged` brings it back).
                    self.security = None;
                    changes.url = true;
                    changes.title = self.title.is_empty();
                }
                changes.chrome = true;
            }
            EngineEvent::Committed { url, security } => {
                self.url = url;
                self.security = Some(security);
                self.title.clear();
                self.favicon = None;
                self.hovered_link = None;
                self.cursor = CursorKind::Default;
                self.load_error = None;
                changes.url = true;
                changes.title = true;
                changes.favicon = true;
                changes.committed = true;
                changes.chrome = true;
            }
            EngineEvent::DocumentUrlChanged { url, security } => {
                // The same document: only where it says it is changes.
                if self.url != url {
                    self.url = url;
                    changes.url = true;
                }
                if self.security.as_ref() != Some(&security) {
                    self.security = Some(security);
                    changes.url = true;
                }
                changes.chrome = changes.url;
            }
            EngineEvent::TitleChanged(title) => {
                let title = sanitize_title(&title);
                if title != self.title {
                    self.title = title;
                    changes.title = true;
                    changes.chrome = true;
                }
            }
            EngineEvent::LoadProgress(p) => {
                if p.is_finite() {
                    let p = p.clamp(0.0, 1.0);
                    // Progress never runs backwards within a load.
                    let p = if self.loading {
                        p.max(self.progress)
                    } else {
                        p
                    };
                    if p < 1.0 {
                        self.loading = true;
                        self.frame_after_load = false;
                    }
                    if p != self.progress {
                        self.progress = p;
                        changes.chrome = true;
                    }
                }
            }
            EngineEvent::LoadFinished => {
                if self.loading {
                    self.loading = false;
                    self.progress = 1.0;
                    changes.chrome = true;
                }
            }
            EngineEvent::LoadFailed { url, error } => {
                // The address bar already shows the page that failed (its
                // error page was committed first): what a failure names is
                // never put there, or a lock could stand next to a URL of
                // another document.
                self.loading = false;
                self.load_error = Some(LoadError {
                    url,
                    error: sanitize_title(&error),
                });
                changes.chrome = true;
            }
            EngineEvent::HistoryChanged {
                can_go_back,
                can_go_forward,
            } => {
                if (can_go_back, can_go_forward) != (self.can_go_back, self.can_go_forward) {
                    self.can_go_back = can_go_back;
                    self.can_go_forward = can_go_forward;
                    changes.chrome = true;
                }
            }
            EngineEvent::CursorChanged(cursor) => {
                if cursor != self.cursor {
                    self.cursor = cursor;
                    changes.chrome = true;
                }
            }
            EngineEvent::HoveredLink(link) => {
                let link = link.map(|l| sanitize_status(&l)).filter(|l| !l.is_empty());
                if link != self.hovered_link {
                    self.hovered_link = link;
                    changes.chrome = true;
                }
            }
            EngineEvent::ContentSizeChanged(size) => {
                if size.width.is_finite() && size.height.is_finite() {
                    self.content_size = Some(size);
                }
            }
            EngineEvent::ScrolledTo(p) => {
                if p.x.is_finite() && p.y.is_finite() {
                    changes.scroll_to = Some(p);
                }
            }
            EngineEvent::Favicon(icon) => {
                self.favicon = icon;
                changes.favicon = true;
                changes.chrome = true;
            }
            EngineEvent::Crashed { reason } => {
                self.unresponsive = false;
                self.waiting = false;
                self.closed_by_user = false;
                self.loading = false;
                self.animation_frame_requested = false;
                self.hovered_link = None;
                self.cursor = CursorKind::Default;
                self.crashed = Some(sanitize_title(&reason));
                changes.crashed = true;
                changes.chrome = true;
            }
            EngineEvent::Unresponsive => {
                // A tab that is already gone cannot be waited for. A report
                // of a new spell shows the bar again, also after Wait.
                if self.crashed.is_none() && (!self.unresponsive || self.waiting) {
                    self.unresponsive = true;
                    self.waiting = false;
                    changes.chrome = true;
                }
            }
            EngineEvent::Responsive => {
                if self.unresponsive {
                    self.unresponsive = false;
                    self.waiting = false;
                    changes.chrome = true;
                }
            }
            EngineEvent::AnimationFrameRequested => {
                // Nothing to redraw: the window answers at its next frame
                // (see `animation_frame_requested`).
                if self.crashed.is_none() {
                    self.animation_frame_requested = true;
                }
            }
        }
        changes
    }

    /// Whether the bar "This page isn't responding." is due above the page.
    pub fn shows_unresponsive_bar(&self) -> bool {
        self.unresponsive && !self.waiting && self.crashed.is_none()
    }

    /// The user chose Wait. Returns whether the bar was showing.
    pub fn wait_for_page(&mut self) -> bool {
        let showing = self.shows_unresponsive_bar();
        if showing {
            self.waiting = true;
        }
        showing
    }

    /// The user ended an unresponsive page (the window has killed its
    /// engine): the crash overlay says so. Returns whether the page was
    /// unresponsive; if not, nothing changes.
    pub fn close_unresponsive(&mut self) -> bool {
        if !self.unresponsive || self.crashed.is_some() {
            return false;
        }
        self.apply(EngineEvent::Crashed {
            reason: CLOSED_UNRESPONSIVE_REASON.to_owned(),
        });
        self.closed_by_user = true;
        true
    }

    /// Whether an animation frame is owed to the engine, clearing the
    /// request: the window calls this from its GPUI frame callback and
    /// sends one `EngineCommand::AnimationFrame` if it returns true.
    pub fn take_animation_frame_request(&mut self) -> bool {
        std::mem::take(&mut self.animation_frame_requested)
    }
}

/// `text` cut to at most `max` bytes on a `char` boundary.
pub fn truncate_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or("")
}

/// A page title for display: whitespace runs collapsed to one space
/// (HTML §4.2.2 "the title element": strip and collapse ASCII whitespace;
/// we also collapse other whitespace and drop control characters, which a
/// tab label cannot show), trimmed, capped at [`MAX_TITLE_CHARS`].
pub fn sanitize_title(title: &str) -> String {
    let mut out = String::with_capacity(title.len().min(MAX_TITLE_CHARS * 4));
    let mut chars = 0;
    let mut pending_space = false;
    for c in title.chars() {
        if c.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if c.is_control() {
            continue;
        }
        if pending_space {
            // Room for the space and the char after it, or stop (a title
            // never ends in a space).
            if chars + 2 > MAX_TITLE_CHARS {
                break;
            }
            out.push(' ');
            chars += 1;
            pending_space = false;
        }
        if chars >= MAX_TITLE_CHARS {
            break;
        }
        out.push(c);
        chars += 1;
    }
    out
}

/// A hovered link URL for the status bubble: control characters removed,
/// capped at [`MAX_STATUS_LEN`] bytes.
pub fn sanitize_status(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_STATUS_LEN));
    for c in text.chars() {
        if c.is_control() {
            continue;
        }
        if out.len() + c.len_utf8() > MAX_STATUS_LEN {
            break;
        }
        out.push(c);
    }
    out
}

/// Page zoom levels (Chromium's preset zoom factors).
pub const ZOOM_LEVELS: [f32; 17] = [
    0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
];
const ZOOM_EPSILON: f32 = 0.001;

/// The next zoom level above `zoom` (the largest level stays).
pub fn zoom_in(zoom: f32) -> f32 {
    let zoom = if zoom.is_finite() { zoom } else { 1.0 };
    ZOOM_LEVELS
        .iter()
        .copied()
        .find(|&z| z > zoom + ZOOM_EPSILON)
        .unwrap_or(ZOOM_LEVELS[ZOOM_LEVELS.len() - 1])
}

/// The next zoom level below `zoom` (the smallest level stays).
pub fn zoom_out(zoom: f32) -> f32 {
    let zoom = if zoom.is_finite() { zoom } else { 1.0 };
    ZOOM_LEVELS
        .iter()
        .rev()
        .copied()
        .find(|&z| z < zoom - ZOOM_EPSILON)
        .unwrap_or(ZOOM_LEVELS[0])
}

/// Keyboard scrolling commands for the content area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollKey {
    LineUp,
    LineDown,
    LineLeft,
    LineRight,
    PageUp,
    PageDown,
    Top,
    Bottom,
}

/// One arrow-key step, in CSS px (the line height browsers use).
pub const LINE_SCROLL_PX: f32 = 40.0;
/// Fraction of the viewport a page step scrolls (Chromium's
/// `kMinFractionToStepWhenPaging`), so some context stays visible.
pub const PAGE_SCROLL_FRACTION: f32 = 0.875;

/// The root scroll position after `key`, clamped to the scrollable range
/// (`0..=canvas − viewport` on each axis). Non-finite input yields the
/// origin of that axis.
pub fn keyboard_scroll(current: Point, key: ScrollKey, viewport: Size, canvas: Size) -> Point {
    let page = |extent: f32| (extent * PAGE_SCROLL_FRACTION).max(LINE_SCROLL_PX);
    let (dx, dy) = match key {
        ScrollKey::LineUp => (0.0, -LINE_SCROLL_PX),
        ScrollKey::LineDown => (0.0, LINE_SCROLL_PX),
        ScrollKey::LineLeft => (-LINE_SCROLL_PX, 0.0),
        ScrollKey::LineRight => (LINE_SCROLL_PX, 0.0),
        ScrollKey::PageUp => (0.0, -page(viewport.height)),
        ScrollKey::PageDown => (0.0, page(viewport.height)),
        ScrollKey::Top => (0.0, f32::NEG_INFINITY),
        ScrollKey::Bottom => (0.0, f32::INFINITY),
    };
    let axis = |pos: f32, delta: f32, view: f32, content: f32| {
        let max = (content - view).max(0.0);
        if !max.is_finite() {
            return 0.0;
        }
        let pos = if pos.is_finite() { pos } else { 0.0 };
        let target = pos + delta;
        if target.is_nan() {
            0.0
        } else {
            target.clamp(0.0, max)
        }
    };
    Point::new(
        axis(current.x, dx, viewport.width, canvas.width),
        axis(current.y, dy, viewport.height, canvas.height),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrite_engine::Frame;
    use ferrite_gfx::Color;

    fn list(tabs: &[&'static str], active: usize) -> TabList<&'static str> {
        let mut l = TabList::new();
        for t in tabs {
            l.push(*t);
        }
        l.activate(active);
        l
    }

    fn state(l: &TabList<&'static str>) -> (Vec<&'static str>, Option<&'static str>) {
        (l.iter().copied().collect(), l.active().copied())
    }

    #[test]
    fn empty_list() {
        let mut l: TabList<u8> = TabList::new();
        assert!(l.is_empty());
        assert_eq!(l.active_index(), None);
        assert_eq!(l.active(), None);
        assert!(l.active_mut().is_none());
        assert!(!l.activate(0));
        assert!(!l.activate_next());
        assert!(!l.activate_previous());
        assert!(!l.activate_last());
        assert!(!l.activate_number(1));
        assert_eq!(l.remove(0), None);
        assert_eq!(l.push(7), 0);
        assert_eq!(l.active(), Some(&7));
    }

    #[test]
    fn insert_keeps_the_active_tab() {
        let mut l = list(&["a", "b", "c"], 1);
        assert_eq!(l.insert(2, "x"), 2);
        assert_eq!(state(&l), (vec!["a", "b", "x", "c"], Some("b")));
        assert_eq!(l.insert(0, "y"), 0);
        assert_eq!(state(&l), (vec!["y", "a", "b", "x", "c"], Some("b")));
        assert_eq!(l.insert(99, "z"), 5);
        assert_eq!(l.active_index(), Some(2));
        let mut empty = TabList::new();
        assert_eq!(empty.insert(3, "only"), 0);
        assert_eq!(empty.active(), Some(&"only"));
    }

    #[test]
    fn closing_tabs_picks_the_right_neighbour() {
        let mut l = list(&["a", "b", "c", "d"], 1);
        // Closing the active tab activates the one to its right.
        assert_eq!(l.remove(1), Some("b"));
        assert_eq!(state(&l), (vec!["a", "c", "d"], Some("c")));
        // Closing a tab left of the active one keeps the active tab.
        assert_eq!(l.remove(0), Some("a"));
        assert_eq!(state(&l), (vec!["c", "d"], Some("c")));
        // Closing a tab right of it too.
        l.push("e");
        assert_eq!(l.remove(2), Some("e"));
        assert_eq!(state(&l), (vec!["c", "d"], Some("c")));
        // Closing the active last tab activates the new last tab.
        l.activate(1);
        assert_eq!(l.remove(1), Some("d"));
        assert_eq!(state(&l), (vec!["c"], Some("c")));
        assert_eq!(l.remove(0), Some("c"));
        assert!(l.is_empty());
        assert_eq!(l.active_index(), None);
        assert_eq!(l.remove(0), None);
    }

    #[test]
    fn switching_tabs() {
        let mut l = list(&["a", "b", "c"], 0);
        assert!(l.activate_next());
        assert_eq!(l.active(), Some(&"b"));
        assert!(l.activate_next());
        assert!(l.activate_next());
        assert_eq!(l.active(), Some(&"a"));
        assert!(l.activate_previous());
        assert_eq!(l.active(), Some(&"c"));
        assert!(l.activate_number(2));
        assert_eq!(l.active(), Some(&"b"));
        assert!(!l.activate_number(2));
        assert!(!l.activate_number(4));
        assert!(!l.activate_number(0));
        assert_eq!(l.active(), Some(&"b"));
        assert!(l.activate_last());
        assert_eq!(l.active(), Some(&"c"));
        assert!(!l.activate_last());
        assert!(!l.activate(3));
        let mut one = list(&["solo"], 0);
        assert!(!one.activate_next());
        assert!(!one.activate_previous());
        assert_eq!(l.position(|t| *t == "b"), Some(1));
        if let Some(t) = l.get_mut(0) {
            *t = "A";
        }
        assert_eq!(l.get(0), Some(&"A"));
        for t in l.iter_mut() {
            *t = "z";
        }
        assert_eq!(state(&l).0, vec!["z", "z", "z"]);
    }

    fn frame(epoch: u64) -> EngineEvent {
        EngineEvent::Frame(Frame {
            display_list: Arc::new(DisplayList::new(Size::new(10.0, 10.0), Color::WHITE)),
            damage: None,
            epoch,
            scroll: Point::ZERO,
        })
    }

    #[test]
    fn navigation_lifecycle() {
        let mut p = PageState::new("");
        assert_eq!(p.display_title(), NEW_TAB_TITLE);
        let c = p.apply(EngineEvent::NavigationStarted {
            url: "https://example.com/".into(),
            browser_initiated: true,
        });
        assert!(c.url && c.chrome && c.title);
        assert!(p.loading);
        assert_eq!(p.progress, INITIAL_PROGRESS);
        assert_eq!(p.display_title(), "https://example.com/");
        p.apply(EngineEvent::LoadProgress(0.5));
        assert_eq!(p.progress, 0.5);
        // Progress never runs backwards within a load.
        p.apply(EngineEvent::LoadProgress(0.3));
        assert_eq!(p.progress, 0.5);
        let c = p.apply(EngineEvent::Committed {
            url: "https://example.com/home".into(),
            security: SecurityState::Insecure,
        });
        assert!(c.committed && c.url && c.title);
        assert_eq!(p.security, Some(SecurityState::Insecure));
        let c = p.apply(EngineEvent::TitleChanged("  Example \n\t Domain ".into()));
        assert!(c.title);
        assert_eq!(p.display_title(), "Example Domain");
        let c = p.apply(EngineEvent::TitleChanged("Example Domain".into()));
        assert!(!c.any());
        let c = p.apply(EngineEvent::LoadFinished);
        assert!(c.chrome);
        assert!(!p.loading);
        assert_eq!(p.progress, 1.0);
        assert!(!p.apply(EngineEvent::LoadFinished).any());
        // A new commit clears the title, favicon and link.
        p.apply(EngineEvent::HoveredLink(Some("https://a/".into())));
        p.apply(EngineEvent::Committed {
            url: "https://example.org/".into(),
            security: SecurityState::Internal,
        });
        assert_eq!(p.title, "");
        assert_eq!(p.hovered_link, None);
    }

    #[test]
    fn only_the_users_navigations_put_their_url_in_the_address_bar() {
        let mut p = PageState::new("https://a.test/");
        p.apply(EngineEvent::Committed {
            url: "https://a.test/".into(),
            security: SecurityState::Insecure,
        });
        // A page's own navigation (a script, a clicked link) is loading,
        // but the bar keeps naming the document on screen.
        let c = p.apply(EngineEvent::NavigationStarted {
            url: "https://evil.test/".into(),
            browser_initiated: false,
        });
        assert!(p.loading && c.chrome);
        assert!(!c.url);
        assert_eq!(p.url, "https://a.test/");
        // The user's own (typed URL, Reload, Back, Forward) shows at once.
        let c = p.apply(EngineEvent::NavigationStarted {
            url: "https://b.test/".into(),
            browser_initiated: true,
        });
        assert!(c.url);
        assert_eq!(p.url, "https://b.test/");
        // It ended without a commit (`204`, Stop): the document's URL and
        // security state are shown again.
        let c = p.apply(EngineEvent::DocumentUrlChanged {
            url: "https://a.test/".into(),
            security: SecurityState::Insecure,
        });
        assert!(c.url && !c.committed);
        assert_eq!(p.url, "https://a.test/");
        assert_eq!(p.security, Some(SecurityState::Insecure));
    }

    #[test]
    fn a_same_document_change_updates_the_url_and_nothing_else() {
        let mut p = PageState::new("https://a.test/");
        p.apply(EngineEvent::Committed {
            url: "https://a.test/".into(),
            security: SecurityState::Insecure,
        });
        p.apply(EngineEvent::TitleChanged("Title".into()));
        p.apply(EngineEvent::Favicon(
            ImageData::new(1, 1, vec![1, 2, 3, 4]).map(Arc::new),
        ));
        p.apply(EngineEvent::HoveredLink(Some("https://a.test/x".into())));
        p.apply(EngineEvent::CursorChanged(CursorKind::Pointer));
        p.apply(EngineEvent::LoadFailed {
            url: "https://a.test/".into(),
            error: "boom".into(),
        });
        p.apply(EngineEvent::ScrolledTo(Point::new(0.0, 1000.0)));
        let c = p.apply(EngineEvent::DocumentUrlChanged {
            url: "https://a.test/#s2".into(),
            security: SecurityState::Insecure,
        });
        assert!(c.url && !c.committed && !c.title && !c.favicon);
        assert_eq!(c.scroll_to, None, "the window keeps its scroll position");
        assert_eq!(p.url, "https://a.test/#s2");
        assert_eq!(p.title, "Title");
        assert!(p.favicon.is_some());
        assert_eq!(p.hovered_link.as_deref(), Some("https://a.test/x"));
        assert_eq!(p.cursor, CursorKind::Pointer);
        assert!(p.load_error.is_some());
        // Nothing changed: nothing to redraw.
        let c = p.apply(EngineEvent::DocumentUrlChanged {
            url: "https://a.test/#s2".into(),
            security: SecurityState::Insecure,
        });
        assert!(!c.any());
        // Only a new document starts afresh.
        let c = p.apply(EngineEvent::Committed {
            url: "https://a.test/other".into(),
            security: SecurityState::Insecure,
        });
        assert!(c.committed);
        assert_eq!(p.title, "");
        assert!(p.favicon.is_none());
    }

    #[test]
    fn a_failure_never_puts_its_url_in_the_address_bar() {
        // A renderer that was taken over names another site in its failure:
        // the bar keeps the document, and the lock stays with it.
        let mut p = PageState::new("https://evil.test/");
        p.apply(EngineEvent::Committed {
            url: "https://evil.test/".into(),
            security: SecurityState::Secure {
                protocol: "TLSv1.3".into(),
                cipher: "c".into(),
                certificate_subject: Some("evil.test".into()),
            },
        });
        let before = p.security.clone();
        let c = p.apply(EngineEvent::LoadFailed {
            url: "https://bank.example/login".into(),
            error: "down".into(),
        });
        assert!(!c.url);
        assert_eq!(p.url, "https://evil.test/");
        assert_eq!(p.security, before);
    }

    #[test]
    fn the_lock_goes_when_the_bar_shows_a_url_that_is_not_the_documents() {
        let secure = SecurityState::Secure {
            protocol: "TLSv1.3".into(),
            cipher: "c".into(),
            certificate_subject: Some("a.test".into()),
        };
        let mut p = PageState::new("https://a.test/");
        p.apply(EngineEvent::Committed {
            url: "https://a.test/".into(),
            security: secure.clone(),
        });
        // A reload of the document: the bar and the document agree.
        p.apply(EngineEvent::NavigationStarted {
            url: "https://a.test/".into(),
            browser_initiated: true,
        });
        assert_eq!(p.security, Some(secure.clone()));
        // The user's navigation to another URL: its URL, and no lock of
        // the document that is still on screen.
        p.apply(EngineEvent::NavigationStarted {
            url: "https://b.test/".into(),
            browser_initiated: true,
        });
        assert_eq!(p.url, "https://b.test/");
        assert_eq!(p.security, None);
        // It came to nothing (Stop, `204`): the document and its lock.
        p.apply(EngineEvent::DocumentUrlChanged {
            url: "https://a.test/".into(),
            security: secure.clone(),
        });
        assert_eq!(p.security, Some(secure.clone()));
        // A page's own navigation changes neither.
        p.apply(EngineEvent::NavigationStarted {
            url: "https://c.test/".into(),
            browser_initiated: false,
        });
        assert_eq!(p.url, "https://a.test/");
        assert_eq!(p.security, Some(secure));
    }

    #[test]
    fn load_failure_and_crash() {
        let mut p = PageState::new("https://a.test/");
        p.apply(EngineEvent::NavigationStarted {
            url: "https://b.test/".into(),
            browser_initiated: true,
        });
        let c = p.apply(EngineEvent::LoadFailed {
            url: "https://b.test/".into(),
            error: "connection\nrefused".into(),
        });
        // The bar already shows the page that failed.
        assert!(!c.url);
        assert_eq!(p.url, "https://b.test/");
        assert!(!p.loading);
        assert_eq!(
            p.load_error,
            Some(LoadError {
                url: "https://b.test/".into(),
                error: "connection refused".into()
            })
        );
        p.apply(EngineEvent::NavigationStarted {
            url: "https://d.test/".into(),
            browser_initiated: true,
        });
        assert_eq!(p.load_error, None);
        let c = p.apply(EngineEvent::Crashed {
            reason: "panic".into(),
        });
        assert!(c.crashed);
        assert_eq!(p.crashed.as_deref(), Some("panic"));
        assert!(!p.loading);
    }

    #[test]
    fn the_unresponsive_bar_follows_the_events() {
        let mut p = PageState::new("https://a.test/");
        assert!(!p.shows_unresponsive_bar());
        // Responsive without a spell changes nothing.
        assert!(!p.apply(EngineEvent::Responsive).any());

        let c = p.apply(EngineEvent::Unresponsive);
        assert!(c.chrome);
        assert!(p.shows_unresponsive_bar());
        // A second report while the bar is up is not news.
        assert!(!p.apply(EngineEvent::Unresponsive).any());

        let c = p.apply(EngineEvent::Responsive);
        assert!(c.chrome);
        assert!(!p.shows_unresponsive_bar());
        assert!(!p.unresponsive);

        // Wait hides the bar, the page stays unresponsive, and only the next
        // Unresponsive brings the bar back.
        p.apply(EngineEvent::Unresponsive);
        assert!(p.wait_for_page());
        assert!(!p.shows_unresponsive_bar());
        assert!(p.unresponsive);
        assert!(!p.wait_for_page(), "nothing to wait for twice");
        let c = p.apply(EngineEvent::Unresponsive);
        assert!(c.chrome);
        assert!(p.shows_unresponsive_bar());

        // Responsive after Wait ends the spell for good.
        p.wait_for_page();
        p.apply(EngineEvent::Responsive);
        assert!(!p.unresponsive && !p.waiting);
        p.apply(EngineEvent::Unresponsive);
        assert!(
            p.shows_unresponsive_bar(),
            "a new spell shows the bar again"
        );
    }

    #[test]
    fn a_crash_ends_the_unresponsive_state_and_ignores_late_reports() {
        let mut p = PageState::new("https://a.test/");
        p.apply(EngineEvent::Unresponsive);
        let c = p.apply(EngineEvent::Crashed {
            reason: "gone".into(),
        });
        assert!(c.crashed);
        assert!(!p.unresponsive && !p.shows_unresponsive_bar());
        assert!(!p.apply(EngineEvent::Unresponsive).any());
        assert!(!p.unresponsive);
        assert!(
            !p.close_unresponsive(),
            "a crashed page is not closed again"
        );
        assert_eq!(p.crashed.as_deref(), Some("gone"));
        assert!(!p.closed_by_user);
    }

    #[test]
    fn closing_an_unresponsive_page_shows_the_crash_overlay() {
        let mut p = PageState::new("https://a.test/");
        assert!(!p.close_unresponsive(), "responsive pages are not closed");
        assert_eq!(p.crashed, None);
        p.apply(EngineEvent::Unresponsive);
        p.apply(EngineEvent::LoadProgress(0.5));
        assert!(p.close_unresponsive());
        assert_eq!(p.crashed.as_deref(), Some(CLOSED_UNRESPONSIVE_REASON));
        assert!(p.closed_by_user);
        assert!(!p.unresponsive && !p.waiting && !p.loading);
        assert!(!p.shows_unresponsive_bar());
    }

    #[test]
    fn animation_frame_requests_coalesce_until_taken() {
        let mut p = PageState::new("https://a.test/");
        assert!(!p.take_animation_frame_request());
        let c = p.apply(EngineEvent::AnimationFrameRequested);
        assert!(!c.any(), "a request redraws nothing by itself");
        p.apply(EngineEvent::AnimationFrameRequested);
        assert!(p.take_animation_frame_request());
        assert!(!p.take_animation_frame_request());
        // A crash drops the request, and a crashed tab asks for nothing.
        p.apply(EngineEvent::AnimationFrameRequested);
        p.apply(EngineEvent::Crashed {
            reason: "panic".into(),
        });
        assert!(!p.take_animation_frame_request());
        p.apply(EngineEvent::AnimationFrameRequested);
        assert!(!p.animation_frame_requested);
    }

    #[test]
    fn frames_keep_the_newest_epoch() {
        let mut p = PageState::default();
        assert!(p.apply(frame(3)).frame);
        assert_eq!(p.epoch, Some(3));
        assert!(!p.apply(frame(2)).frame);
        assert_eq!(p.epoch, Some(3));
        assert!(p.apply(frame(3)).frame);
        assert!(p.apply(frame(9)).frame);
        assert!(p.display_list.is_some());
    }

    #[test]
    fn frames_after_the_load_are_tracked() {
        let mut p = PageState::default();
        p.apply(EngineEvent::NavigationStarted {
            url: "https://a.test/".into(),
            browser_initiated: true,
        });
        p.apply(frame(1));
        assert!(!p.frame_after_load);
        p.apply(EngineEvent::LoadFinished);
        assert!(!p.frame_after_load, "LoadFinished precedes the final frame");
        p.apply(frame(2));
        assert!(p.frame_after_load);
        // A new load starts over.
        p.apply(EngineEvent::NavigationStarted {
            url: "https://b.test/".into(),
            browser_initiated: true,
        });
        assert!(!p.frame_after_load);
        p.apply(EngineEvent::LoadFailed {
            url: "https://b.test/".into(),
            error: "refused".into(),
        });
        p.apply(frame(3));
        assert!(p.frame_after_load);
    }

    #[test]
    fn hostile_values_are_sanitized() {
        let mut p = PageState::default();
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(!p.apply(EngineEvent::LoadProgress(bad)).any());
            assert!(
                p.apply(EngineEvent::ScrolledTo(Point::new(bad, 1.0)))
                    .scroll_to
                    .is_none()
            );
            p.apply(EngineEvent::ContentSizeChanged(Size::new(bad, 1.0)));
            assert_eq!(p.content_size, None);
        }
        p.apply(EngineEvent::LoadProgress(7.0));
        assert_eq!(p.progress, 1.0);
        assert!(!p.loading);
        p.apply(EngineEvent::LoadProgress(-3.0));
        assert_eq!(p.progress, 0.0);
        assert!(p.loading);
        assert_eq!(
            p.apply(EngineEvent::ScrolledTo(Point::new(0.0, 50.0)))
                .scroll_to,
            Some(Point::new(0.0, 50.0))
        );
        let huge = "x".repeat(10 * MAX_TITLE_CHARS);
        p.apply(EngineEvent::TitleChanged(huge));
        assert_eq!(p.title.chars().count(), MAX_TITLE_CHARS);
        let link = format!("https://e.test/{}\u{0}\u{1b}", "é".repeat(MAX_STATUS_LEN));
        p.apply(EngineEvent::HoveredLink(Some(link)));
        let shown = p.hovered_link.clone().unwrap_or_default();
        assert!(shown.len() <= MAX_STATUS_LEN && shown.starts_with("https://e.test/"));
        assert!(!shown.chars().any(char::is_control));
        p.apply(EngineEvent::HoveredLink(Some("\u{7}".into())));
        assert_eq!(p.hovered_link, None);
        p.url = "data:".to_owned() + &"A".repeat(MAX_DISPLAY_URL_LEN * 2);
        assert_eq!(p.display_url().len(), MAX_DISPLAY_URL_LEN);
        p.title.clear();
        assert_eq!(p.display_title().len(), MAX_DISPLAY_URL_LEN);
    }

    #[test]
    fn history_cursor_favicon_events() {
        let mut p = PageState::default();
        let c = p.apply(EngineEvent::HistoryChanged {
            can_go_back: true,
            can_go_forward: false,
        });
        assert!(c.chrome && p.can_go_back && !p.can_go_forward);
        assert!(
            !p.apply(EngineEvent::HistoryChanged {
                can_go_back: true,
                can_go_forward: false,
            })
            .any()
        );
        assert!(
            p.apply(EngineEvent::CursorChanged(CursorKind::Pointer))
                .chrome
        );
        assert!(
            !p.apply(EngineEvent::CursorChanged(CursorKind::Pointer))
                .any()
        );
        let icon = ImageData::new(1, 1, vec![1, 2, 3, 4]).map(Arc::new);
        assert!(p.apply(EngineEvent::Favicon(icon)).favicon);
        assert!(p.favicon.is_some());
        p.apply(EngineEvent::ContentSizeChanged(Size::new(800.0, 4000.0)));
        assert_eq!(p.content_size, Some(Size::new(800.0, 4000.0)));
    }

    #[test]
    fn titles() {
        assert_eq!(sanitize_title("\u{0}  a\u{7}b  c  "), "ab c");
        assert_eq!(sanitize_title("   "), "");
        assert_eq!(sanitize_title("x\u{a0}\u{2003}y"), "x y");
        let long = format!("{} {}", "a".repeat(MAX_TITLE_CHARS - 1), "b");
        assert_eq!(sanitize_title(&long).chars().count(), MAX_TITLE_CHARS - 1);
        assert!(!sanitize_title(&long).ends_with(' '));
        let long = format!("{} {}", "a".repeat(MAX_TITLE_CHARS - 2), "b");
        assert_eq!(sanitize_title(&long).chars().count(), MAX_TITLE_CHARS);
        assert!(sanitize_title(&long).ends_with(" b"));
        assert_eq!(truncate_bytes("äöü", 3), "ä");
        assert_eq!(truncate_bytes("äöü", 100), "äöü");
    }

    #[test]
    fn zoom_steps() {
        assert_eq!(zoom_in(1.0), 1.1);
        assert_eq!(zoom_out(1.0), 0.9);
        assert_eq!(zoom_in(5.0), 5.0);
        assert_eq!(zoom_out(0.25), 0.25);
        assert_eq!(zoom_in(1.05), 1.1);
        assert_eq!(zoom_out(1.05), 1.0);
        assert_eq!(zoom_in(f32::NAN), 1.1);
        assert_eq!(zoom_out(f32::INFINITY), 0.9);
        assert_eq!(zoom_in(100.0), 5.0);
        assert_eq!(zoom_out(-1.0), 0.25);
    }

    #[test]
    fn keyboard_scrolling() {
        let view = Size::new(800.0, 600.0);
        let canvas = Size::new(1000.0, 3000.0);
        let at = |x, y| Point::new(x, y);
        let k = |p, key| keyboard_scroll(p, key, view, canvas);
        assert_eq!(k(at(0.0, 0.0), ScrollKey::LineDown), at(0.0, 40.0));
        assert_eq!(k(at(0.0, 0.0), ScrollKey::LineUp), at(0.0, 0.0));
        assert_eq!(k(at(0.0, 0.0), ScrollKey::PageDown), at(0.0, 525.0));
        assert_eq!(k(at(0.0, 600.0), ScrollKey::PageUp), at(0.0, 75.0));
        assert_eq!(k(at(0.0, 100.0), ScrollKey::Bottom), at(0.0, 2400.0));
        assert_eq!(k(at(0.0, 2400.0), ScrollKey::LineDown), at(0.0, 2400.0));
        assert_eq!(k(at(0.0, 100.0), ScrollKey::Top), at(0.0, 0.0));
        assert_eq!(k(at(0.0, 0.0), ScrollKey::LineRight), at(40.0, 0.0));
        assert_eq!(k(at(190.0, 0.0), ScrollKey::LineRight), at(200.0, 0.0));
        assert_eq!(k(at(10.0, 0.0), ScrollKey::LineLeft), at(0.0, 0.0));
        // A page shorter than the viewport does not scroll.
        let short = Size::new(800.0, 100.0);
        assert_eq!(
            keyboard_scroll(at(0.0, 0.0), ScrollKey::Bottom, view, short),
            at(0.0, 0.0)
        );
        // Hostile values.
        assert_eq!(
            k(at(f32::NAN, f32::INFINITY), ScrollKey::LineDown),
            at(0.0, 40.0)
        );
        assert_eq!(
            keyboard_scroll(
                at(0.0, 0.0),
                ScrollKey::PageDown,
                Size::new(f32::NAN, f32::NAN),
                Size::new(f32::INFINITY, f32::INFINITY)
            ),
            at(0.0, 0.0)
        );
        // A tiny viewport still pages by at least a line.
        assert_eq!(
            keyboard_scroll(
                at(0.0, 0.0),
                ScrollKey::PageDown,
                Size::new(10.0, 10.0),
                canvas
            ),
            at(0.0, 40.0)
        );
    }
}
