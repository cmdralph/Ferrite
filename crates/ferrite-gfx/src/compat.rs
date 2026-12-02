//! The compatibility log behind `ferrite://compat`.
//!
//! Every subsystem that meets something it does not support (an unknown CSS
//! property value, `@container`, vertical writing modes, a flex container
//! laid out as a block, an unsupported image format, ...) degrades
//! gracefully and records it here instead of failing or faking support.
//!
//! Recording is ambient: the engine installs a [`CompatLog`] for the
//! document being processed with [`CompatLog::scope`] on its thread, and code
//! anywhere below calls [`report`] without threading a handle through every
//! signature. Outside a scope, reports are dropped (tests, tools).
//!
//! Entries are deduplicated per `(area, feature)`, counting repeats, and the
//! log is bounded so hostile pages cannot grow it without limit.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

/// Which subsystem reported the entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CompatArea {
    Html,
    Css,
    Layout,
    Paint,
    Image,
    Font,
    Script,
    Net,
    Other,
}

impl CompatArea {
    pub fn as_str(self) -> &'static str {
        match self {
            CompatArea::Html => "html",
            CompatArea::Css => "css",
            CompatArea::Layout => "layout",
            CompatArea::Paint => "paint",
            CompatArea::Image => "image",
            CompatArea::Font => "font",
            CompatArea::Script => "script",
            CompatArea::Net => "net",
            CompatArea::Other => "other",
        }
    }
}

/// One deduplicated log entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompatEntry {
    pub area: CompatArea,
    /// Short stable name of the unsupported feature, e.g. `"@container"`,
    /// `"display: grid (laid out as block)"`, `"writing-mode: vertical-rl"`.
    pub feature: Arc<str>,
    /// Detail of the first occurrence (source snippet, URL, element).
    pub detail: Arc<str>,
    /// Document URL of the first occurrence (from the active scope).
    pub document: Option<Arc<str>>,
    /// How many times it was reported.
    pub count: u64,
}

/// Maximum number of distinct entries kept per log.
pub const MAX_ENTRIES: usize = 4096;
/// Maximum length of a stored detail string, in bytes.
pub const MAX_DETAIL_LEN: usize = 512;

#[derive(Debug, Default)]
struct Inner {
    entries: Vec<CompatEntry>,
    index: HashMap<(CompatArea, Arc<str>), usize>,
    dropped: u64,
}

/// A shared, bounded, deduplicating compatibility log. Cheap to clone.
#[derive(Clone, Debug, Default)]
pub struct CompatLog {
    inner: Arc<Mutex<Inner>>,
}

thread_local! {
    static CURRENT: RefCell<Vec<(CompatLog, Option<Arc<str>>)>> = const { RefCell::new(Vec::new()) };
}

impl CompatLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Run `f` with this log installed as the current thread's log, tagging
    /// entries with `document` (the document URL). Scopes nest; the
    /// innermost wins.
    pub fn scope<R>(&self, document: Option<Arc<str>>, f: impl FnOnce() -> R) -> R {
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                CURRENT.with(|c| {
                    c.borrow_mut().pop();
                });
            }
        }
        CURRENT.with(|c| c.borrow_mut().push((self.clone(), document)));
        let _guard = Guard;
        f()
    }

    /// Record an entry directly (normally use [`report`]).
    pub fn record(
        &self,
        area: CompatArea,
        feature: &str,
        detail: &str,
        document: Option<Arc<str>>,
    ) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let key: Arc<str> = Arc::from(feature);
        if let Some(&i) = inner.index.get(&(area, key.clone())) {
            if let Some(e) = inner.entries.get_mut(i) {
                e.count = e.count.saturating_add(1);
            }
            return;
        }
        if inner.entries.len() >= MAX_ENTRIES {
            inner.dropped = inner.dropped.saturating_add(1);
            return;
        }
        let mut end = detail.len().min(MAX_DETAIL_LEN);
        while !detail.is_char_boundary(end) {
            end -= 1;
        }
        let entry = CompatEntry {
            area,
            feature: key.clone(),
            detail: Arc::from(detail.get(..end).unwrap_or("")),
            document,
            count: 1,
        };
        let i = inner.entries.len();
        inner.entries.push(entry);
        inner.index.insert((area, key), i);
    }

    /// Snapshot of all entries, in first-report order.
    pub fn entries(&self) -> Vec<CompatEntry> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .clone()
    }

    /// Number of distinct reports dropped because the log was full.
    pub fn dropped(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .dropped
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.entries.clear();
        inner.index.clear();
        inner.dropped = 0;
    }
}

/// Report an unsupported feature to the current thread's log (no-op outside
/// a [`CompatLog::scope`]).
pub fn report(area: CompatArea, feature: &str, detail: &str) {
    CURRENT.with(|c| {
        if let Some((log, document)) = c.borrow().last() {
            log.record(area, feature, detail, document.clone());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_dedup_and_bounds() {
        report(CompatArea::Css, "outside", "dropped");
        let log = CompatLog::new();
        log.scope(Some(Arc::from("https://a.test/")), || {
            report(CompatArea::Css, "@container", "first");
            report(CompatArea::Css, "@container", "second");
            report(CompatArea::Layout, "@container", "other area");
            let inner = CompatLog::new();
            inner.scope(None, || report(CompatArea::Css, "nested", ""));
            assert_eq!(inner.entries().len(), 1);
            report(CompatArea::Css, "after nested", &"é".repeat(1000));
        });
        let entries = log.entries();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].count, 2);
        assert_eq!(&*entries[0].detail, "first");
        assert_eq!(entries[0].document.as_deref(), Some("https://a.test/"));
        assert!(entries[2].detail.len() <= MAX_DETAIL_LEN);
        report(CompatArea::Css, "after scope", "dropped");
        assert_eq!(log.entries().len(), 3);
    }

    #[test]
    fn log_is_bounded() {
        let log = CompatLog::new();
        for i in 0..MAX_ENTRIES + 10 {
            log.record(CompatArea::Other, &i.to_string(), "", None);
        }
        assert_eq!(log.entries().len(), MAX_ENTRIES);
        assert_eq!(log.dropped(), 10);
    }
}
