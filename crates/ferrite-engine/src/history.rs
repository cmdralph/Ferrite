//! Session history of one tab (HTML §7.4.1 "session history"): a list of
//! entries and the index of the current one. Entries that differ only by
//! fragment share a document (`doc_id`), so traversing between them scrolls
//! instead of reloading (HTML §7.4.6 "traverse the history").

use ferrite_gfx::Point;
use url::Url;

/// Entries kept per tab; the oldest are dropped beyond this.
pub(crate) const MAX_ENTRIES: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HistoryEntry {
    pub url: Url,
    pub title: String,
    /// Root scroll position (CSS px), saved as the user scrolls.
    pub scroll: Point,
    /// The page that showed this entry (0 once that page is gone).
    pub doc_id: u64,
}

#[derive(Debug, Default)]
pub(crate) struct History {
    entries: Vec<HistoryEntry>,
    index: Option<usize>,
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

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn get(&self, i: usize) -> Option<&HistoryEntry> {
        self.entries.get(i)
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

    /// Push an entry after the current one, dropping forward entries.
    pub(crate) fn push(&mut self, entry: HistoryEntry) {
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
    pub(crate) fn replace(&mut self, entry: HistoryEntry) {
        match self.current_mut() {
            Some(current) => *current = entry,
            None => self.push(entry),
        }
    }

    /// Make entry `i` current.
    pub(crate) fn set_index(&mut self, i: usize) {
        if i < self.entries.len() {
            self.index = Some(i);
        }
    }

    pub(crate) fn entry_mut(&mut self, i: usize) -> Option<&mut HistoryEntry> {
        self.entries.get_mut(i)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str) -> HistoryEntry {
        HistoryEntry {
            url: Url::parse(&format!("https://a.test/{path}")).unwrap(),
            title: path.to_string(),
            scroll: Point::ZERO,
            doc_id: 1,
        }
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
}
