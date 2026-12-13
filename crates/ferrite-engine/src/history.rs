//! Session history of one tab (HTML §7.4.1 "session history"): a list of
//! entries and the index of the current one. Entries that differ only by
//! fragment share a document (`doc_id`), so traversing between them scrolls
//! instead of reloading (HTML §7.4.6 "traverse the history").
//!
//! The history is shared single-threaded state: the engine owns it, and
//! the current document's `history` and `location` bindings read and
//! change it through a [`HistoryHandle`], so `history.pushState()`,
//! `history.length` and `location.hash = …` take effect before the
//! script's next statement. Nobody holds a borrow across a call into
//! JavaScript or into the engine.

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

use ferrite_gfx::Point;
use url::Url;

use crate::internal_pages::ellipsize;
use crate::page::{DocKind, Page};
use crate::script::bindings::structured_clone::Serialized;

/// Entries kept per tab; the oldest are dropped beyond this.
pub(crate) const MAX_ENTRIES: usize = 100;

/// The longest title a history entry or the UI shows.
const MAX_TITLE_LEN: usize = 1024;

/// The largest serialized `history.state` one entry may hold (browsers
/// refuse state beyond a similar size: Firefox's default is 16 MiB).
pub(crate) const MAX_STATE_BYTES: usize = 16 * 1024 * 1024;

/// The most serialized state the whole session history may hold, so a page
/// cannot pin [`MAX_ENTRIES`] entries of [`MAX_STATE_BYTES`] each.
pub(crate) const MAX_TOTAL_STATE_BYTES: usize = 64 * 1024 * 1024;

/// HTML §7.4.1 "scroll restoration mode" (`history.scrollRestoration`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ScrollRestoration {
    /// The user agent restores the scroll position on traversal.
    #[default]
    Auto,
    /// The page restores it (or not) itself.
    Manual,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HistoryEntry {
    pub url: Url,
    pub title: String,
    /// Root scroll position (CSS px), saved as the user scrolls.
    pub scroll: Point,
    /// The page that showed this entry (0 once that page is gone).
    pub doc_id: u64,
    /// The "classic history API state": what `history.state` returns,
    /// serialized (HTML §7.4.1), so it outlives the document's realm and
    /// survives a reload or a traversal back to a discarded document.
    pub state: Option<Serialized>,
    /// Memory `state` holds, in bytes (0 without state).
    pub state_bytes: usize,
    pub scroll_restoration: ScrollRestoration,
    /// Identifies this version of the entry: [`History::push`],
    /// [`History::replace`] and [`History::replace_at`] give it a fresh
    /// number, so a cached `history.state` is valid only while the
    /// current entry's serial is unchanged. 0 until the entry is stored.
    pub serial: u64,
    /// Names the entry for as long as it exists: [`History::push`] gives it
    /// a number, [`History::replace`] and [`History::replace_at`] keep the
    /// number of the entry they replace. A navigation in flight remembers
    /// the entry it is for by this (an index would name another entry
    /// after a `pushState()`). 0 until the entry is stored.
    pub id: u64,
}

impl HistoryEntry {
    /// An entry without script state.
    pub(crate) fn new(url: Url, title: String, scroll: Point, doc_id: u64) -> Self {
        Self {
            url,
            title,
            scroll,
            doc_id,
            state: None,
            state_bytes: 0,
            scroll_restoration: ScrollRestoration::Auto,
            serial: 0,
            id: 0,
        }
    }

    /// Keep what a reload or traversal does not reset: the scroll
    /// position, the script state and the scroll restoration mode of
    /// `old`, the entry this one replaces (HTML §7.4.6.1 "reload" keeps
    /// the entry's state; traversal restores it).
    pub(crate) fn inherit(&mut self, old: &HistoryEntry) {
        self.scroll = old.scroll;
        self.state = old.state.clone();
        self.state_bytes = old.state_bytes;
        self.scroll_restoration = old.scroll_restoration;
    }
}

#[derive(Debug, Default)]
pub(crate) struct History {
    entries: Vec<HistoryEntry>,
    index: Option<usize>,
    next_serial: u64,
    next_id: u64,
}

impl History {
    pub(crate) fn current(&self) -> Option<&HistoryEntry> {
        self.entries.get(self.index?)
    }

    pub(crate) fn current_mut(&mut self) -> Option<&mut HistoryEntry> {
        let i = self.index?;
        self.entries.get_mut(i)
    }

    #[cfg(test)]
    pub(crate) fn index(&self) -> Option<usize> {
        self.index
    }

    /// The number of entries (`history.length`).
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn get(&self, i: usize) -> Option<&HistoryEntry> {
        self.entries.get(i)
    }

    /// The index of the entry numbered `id` (see [`HistoryEntry::id`]), if
    /// it still exists.
    pub(crate) fn index_of(&self, id: u64) -> Option<usize> {
        if id == 0 {
            return None;
        }
        self.entries.iter().position(|e| e.id == id)
    }

    pub(crate) fn can_go_back(&self) -> bool {
        self.index.is_some_and(|i| i > 0)
    }

    pub(crate) fn can_go_forward(&self) -> bool {
        self.index.is_some_and(|i| i + 1 < self.entries.len())
    }

    /// The index `delta` steps from the current entry, if it exists.
    pub(crate) fn offset(&self, delta: isize) -> Option<usize> {
        let i = self.index?;
        let target = i.checked_add_signed(delta)?;
        (target < self.entries.len()).then_some(target)
    }

    fn stamp(&mut self, entry: &mut HistoryEntry) {
        self.next_serial = self.next_serial.wrapping_add(1);
        entry.serial = self.next_serial;
    }

    /// The serialized state every entry holds, in bytes.
    pub(crate) fn total_state_bytes(&self) -> usize {
        self.entries.iter().map(|e| e.state_bytes).sum()
    }

    /// Push an entry after the current one, dropping forward entries.
    pub(crate) fn push(&mut self, mut entry: HistoryEntry) {
        self.stamp(&mut entry);
        self.next_id = self.next_id.wrapping_add(1).max(1);
        entry.id = self.next_id;
        if let Some(i) = self.index {
            self.entries.truncate(i + 1);
        } else {
            self.entries.clear();
        }
        self.entries.push(entry);
        if self.entries.len() > MAX_ENTRIES {
            let excess = self.entries.len() - MAX_ENTRIES;
            self.entries.drain(..excess);
        }
        self.index = Some(self.entries.len() - 1);
    }

    /// Replace the current entry (or push the first one).
    pub(crate) fn replace(&mut self, mut entry: HistoryEntry) {
        self.stamp(&mut entry);
        match self.current_mut() {
            Some(current) => {
                entry.id = current.id;
                *current = entry;
            }
            None => self.push(entry),
        }
    }

    /// Make entry `i` current and replace it with `entry` (a traversal
    /// that loaded a new document for it).
    pub(crate) fn replace_at(&mut self, i: usize, mut entry: HistoryEntry) {
        if i < self.entries.len() {
            self.stamp(&mut entry);
            entry.id = self.entries[i].id;
            self.entries[i] = entry;
            self.index = Some(i);
        }
    }

    /// Make entry `i` current.
    pub(crate) fn set_index(&mut self, i: usize) {
        if i < self.entries.len() {
            self.index = Some(i);
        }
    }

    /// Forget which page showed each entry except `keep` (entries whose
    /// document is gone must be reloaded on traversal).
    pub(crate) fn retain_doc(&mut self, keep: u64) {
        for e in &mut self.entries {
            if e.doc_id != keep {
                e.doc_id = 0;
            }
        }
    }
}

/// The session history shared by the engine and the document's bindings
/// (both run on the tab thread). Methods borrow for their own duration.
#[derive(Clone, Debug, Default)]
pub(crate) struct HistoryHandle(Rc<RefCell<History>>);

impl HistoryHandle {
    pub(crate) fn current(&self) -> Option<Ref<'_, HistoryEntry>> {
        Ref::filter_map(self.0.borrow(), History::current).ok()
    }

    pub(crate) fn current_mut(&self) -> Option<RefMut<'_, HistoryEntry>> {
        RefMut::filter_map(self.0.borrow_mut(), History::current_mut).ok()
    }

    pub(crate) fn index_of(&self, id: u64) -> Option<usize> {
        self.0.borrow().index_of(id)
    }

    /// The entry at `i`, copied.
    pub(crate) fn get(&self, i: usize) -> Option<HistoryEntry> {
        self.0.borrow().get(i).cloned()
    }

    pub(crate) fn can_go_back(&self) -> bool {
        self.0.borrow().can_go_back()
    }

    pub(crate) fn can_go_forward(&self) -> bool {
        self.0.borrow().can_go_forward()
    }

    pub(crate) fn offset(&self, delta: isize) -> Option<usize> {
        self.0.borrow().offset(delta)
    }

    pub(crate) fn push(&self, entry: HistoryEntry) {
        self.0.borrow_mut().push(entry);
    }

    pub(crate) fn replace(&self, entry: HistoryEntry) {
        self.0.borrow_mut().replace(entry);
    }

    pub(crate) fn replace_at(&self, i: usize, entry: HistoryEntry) {
        self.0.borrow_mut().replace_at(i, entry);
    }

    pub(crate) fn set_index(&self, i: usize) {
        self.0.borrow_mut().set_index(i);
    }

    pub(crate) fn retain_doc(&self, keep: u64) {
        self.0.borrow_mut().retain_doc(keep);
    }

    /// Borrow for a read the methods above do not cover; `None` if the
    /// history is being changed (which the no-borrow-across-calls rule
    /// rules out).
    pub(crate) fn try_borrow(&self) -> Option<Ref<'_, History>> {
        self.0.try_borrow().ok()
    }
}

/// The title shown for `page`: its `<title>`, else its URL (empty for
/// `about:blank`).
pub(crate) fn display_title(page: &Page) -> String {
    let title = match &page.title {
        Some(t) => t.clone(),
        None if page.kind == DocKind::Blank => String::new(),
        None => page.url.to_string(),
    };
    ellipsize(&title, MAX_TITLE_LEN)
}

/// Whether `a` and `b` are equal when fragments are ignored (URL Standard
/// "equals" with the exclude fragments flag).
pub(crate) fn equal_except_fragment(a: &Url, b: &Url) -> bool {
    let strip = |u: &Url| {
        let mut u = u.clone();
        u.set_fragment(None);
        u
    };
    strip(a) == strip(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str) -> HistoryEntry {
        HistoryEntry::new(
            Url::parse(&format!("https://a.test/{path}")).unwrap(),
            path.to_string(),
            Point::ZERO,
            1,
        )
    }

    #[test]
    fn push_truncates_forward_entries() {
        let mut h = History::default();
        assert!(!h.can_go_back() && !h.can_go_forward());
        h.push(entry("a"));
        h.push(entry("b"));
        h.push(entry("c"));
        assert_eq!(h.offset(-1), Some(1));
        h.set_index(0);
        assert!(h.can_go_forward() && !h.can_go_back());
        h.push(entry("d"));
        assert_eq!(h.len(), 2);
        assert_eq!(h.current().map(|e| e.title.as_str()), Some("d"));
        assert_eq!(h.offset(1), None);
        assert_eq!(h.offset(-5), None);
    }

    #[test]
    fn bounded() {
        let mut h = History::default();
        for i in 0..(MAX_ENTRIES + 20) {
            h.push(entry(&i.to_string()));
        }
        assert_eq!(h.len(), MAX_ENTRIES);
        assert_eq!(h.index(), Some(MAX_ENTRIES - 1));
    }

    #[test]
    fn entries_get_fresh_serials_and_keep_what_traversal_keeps() {
        let mut h = History::default();
        h.push(entry("a"));
        h.push(entry("b"));
        let b = h.current().unwrap().serial;
        assert_ne!(h.get(0).unwrap().serial, b);
        // Replacing makes a new version of the entry.
        let mut next = entry("b2");
        next.state_bytes = 10;
        h.replace(next);
        assert_ne!(h.current().unwrap().serial, b);
        assert_eq!(h.total_state_bytes(), 10);
        // A traversal that loads a document for entry 0 keeps its state.
        let mut old = h.get(0).unwrap().clone();
        old.scroll = Point::new(0.0, 50.0);
        old.scroll_restoration = ScrollRestoration::Manual;
        h.replace_at(0, old.clone());
        let mut fresh = entry("a");
        fresh.inherit(&old);
        h.replace_at(0, fresh);
        assert_eq!(h.index(), Some(0));
        assert_eq!(h.current().unwrap().scroll, Point::new(0.0, 50.0));
        assert_eq!(
            h.current().unwrap().scroll_restoration,
            ScrollRestoration::Manual
        );
        // Out of range: nothing changes.
        h.replace_at(9, entry("z"));
        assert_eq!(h.len(), 2);
    }

    #[test]
    fn entries_keep_their_id_when_replaced() {
        let mut h = History::default();
        h.push(entry("a"));
        h.push(entry("b"));
        let (a, b) = (h.get(0).unwrap().id, h.get(1).unwrap().id);
        assert!(a != 0 && b != 0 && a != b);
        h.replace(entry("b2"));
        assert_eq!(h.current().unwrap().id, b);
        h.replace_at(0, entry("a2"));
        assert_eq!(h.get(0).unwrap().id, a);
        assert_eq!(h.index_of(b), Some(1));
        // Pushing after going back drops the forward entry and its id; ids
        // are never reused.
        assert_eq!(h.index(), Some(0));
        h.push(entry("d"));
        assert_eq!(h.index_of(b), None);
        assert_eq!(h.index_of(0), None);
        assert_eq!(h.len(), 2);
        assert!(h.current().unwrap().id > b);
    }

    #[test]
    fn handle_shares_one_history() {
        let a = HistoryHandle::default();
        let b = a.clone();
        a.push(entry("x"));
        assert_eq!(b.current().unwrap().title, "x");
        b.current_mut().unwrap().title = "y".into();
        assert_eq!(a.get(0).unwrap().title, "y");
        assert!(!a.can_go_back());
    }
}
