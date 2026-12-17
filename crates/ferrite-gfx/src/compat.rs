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
//!
//! A renderer process keeps a log of its own and sends what changed
//! ([`CompatLog::take_changes`]) to the browser, whose log
//! [merges](CompatLog::merge) it. The page that shows the log in a renderer
//! asks the browser for it instead ([`CompatLog::set_source`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex, PoisonError};

use serde::de::{self, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

/// Which subsystem reported the entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
/// Maximum length of a feature name taken from another log
/// ([`CompatLog::merge`]), in bytes.
pub const MAX_FEATURE_LEN: usize = 256;
/// Maximum length of a document URL taken from another log
/// ([`CompatLog::merge`]), in bytes.
pub const MAX_DOCUMENT_LEN: usize = 2048;

/// What was reported to a log since [`CompatLog::take_changes`] last
/// returned: one entry's new reports, as one process tells another.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatChange {
    pub area: CompatArea,
    pub feature: Arc<str>,
    /// Detail of the entry's first occurrence.
    pub detail: Arc<str>,
    /// Document URL of the entry's first occurrence.
    pub document: Option<Arc<str>>,
    /// Reports since the last call (not the entry's total).
    pub count: u64,
}

/// Where a log gets its entries from instead of its own
/// ([`CompatLog::set_source`]).
#[derive(Clone)]
struct Source(Arc<dyn Fn() -> (Vec<CompatEntry>, u64) + Send + Sync>);

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Source")
    }
}

#[derive(Debug, Default)]
struct Inner {
    entries: Vec<CompatEntry>,
    index: HashMap<(CompatArea, Arc<str>), usize>,
    dropped: u64,
    /// `taken[i]`: how much of `entries[i].count` `take_changes` has
    /// returned. Always as long as `entries`.
    taken: Vec<u64>,
    /// Entries whose count is ahead of `taken`, each once, in the order
    /// they changed; so `take_changes` costs what changed, not the log's
    /// size. At most `MAX_ENTRIES` long.
    changed: Vec<usize>,
    source: Option<Source>,
}

impl Inner {
    /// Count `by` more reports of entry `i`.
    fn bump(&mut self, i: usize, by: u64) {
        let (Some(entry), Some(&taken)) = (self.entries.get_mut(i), self.taken.get(i)) else {
            return;
        };
        let was_unchanged = entry.count == taken;
        entry.count = entry.count.saturating_add(by);
        if was_unchanged && entry.count != taken {
            self.changed.push(i);
        }
    }

    /// Add an entry (the caller checked the bound) that is all change.
    fn push(&mut self, entry: CompatEntry) {
        let i = self.entries.len();
        self.index
            .insert((entry.area, Arc::clone(&entry.feature)), i);
        self.entries.push(entry);
        self.taken.push(0);
        self.changed.push(i);
    }
}

/// `s` cut to at most `max` bytes, at a character boundary.
fn truncated(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s.get(..end).unwrap_or("")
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
            inner.bump(i, 1);
            return;
        }
        if inner.entries.len() >= MAX_ENTRIES {
            inner.dropped = inner.dropped.saturating_add(1);
            return;
        }
        inner.push(CompatEntry {
            area,
            feature: key,
            detail: Arc::from(truncated(detail, MAX_DETAIL_LEN)),
            document,
            count: 1,
        });
    }

    /// What was reported since the last call, one change per entry that
    /// grew, in the order the entries first changed (a new entry carries its
    /// whole count). Costs what changed: nothing when nothing did. The
    /// result is bounded by the log's own bounds ([`MAX_ENTRIES`] changes,
    /// [`MAX_DETAIL_LEN`] bytes of detail each).
    pub fn take_changes(&self) -> Vec<CompatChange> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.changed.is_empty() {
            return Vec::new();
        }
        let changed = std::mem::take(&mut inner.changed);
        let mut out = Vec::with_capacity(changed.len());
        for i in changed {
            let (Some(entry), Some(taken)) = (inner.entries.get(i), inner.taken.get(i)) else {
                continue;
            };
            let count = entry.count.saturating_sub(*taken);
            let change = CompatChange {
                area: entry.area,
                feature: Arc::clone(&entry.feature),
                detail: Arc::clone(&entry.detail),
                document: entry.document.clone(),
                count,
            };
            let total = entry.count;
            if let Some(taken) = inner.taken.get_mut(i) {
                *taken = total;
            }
            out.push(change);
        }
        out
    }

    /// Add what another process's log reported ([`take_changes`]). The
    /// changes are hostile input: the log stays within its bounds (a change
    /// for an entry that does not fit is counted in [`dropped`]), feature
    /// names, details and documents are cut to [`MAX_FEATURE_LEN`],
    /// [`MAX_DETAIL_LEN`] and [`MAX_DOCUMENT_LEN`] bytes, counts saturate,
    /// and a change that counts nothing is ignored. Costs the number of
    /// changes.
    ///
    /// [`take_changes`]: Self::take_changes
    /// [`dropped`]: Self::dropped
    pub fn merge(&self, changes: Vec<CompatChange>) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        for change in changes {
            if change.count == 0 {
                continue;
            }
            let feature = if change.feature.len() <= MAX_FEATURE_LEN {
                change.feature
            } else {
                Arc::from(truncated(&change.feature, MAX_FEATURE_LEN))
            };
            if let Some(&i) = inner.index.get(&(change.area, Arc::clone(&feature))) {
                inner.bump(i, change.count);
                continue;
            }
            if inner.entries.len() >= MAX_ENTRIES {
                inner.dropped = inner.dropped.saturating_add(1);
                continue;
            }
            let detail = if change.detail.len() <= MAX_DETAIL_LEN {
                change.detail
            } else {
                Arc::from(truncated(&change.detail, MAX_DETAIL_LEN))
            };
            let document = change.document.map(|document| {
                if document.len() <= MAX_DOCUMENT_LEN {
                    document
                } else {
                    Arc::from(truncated(&document, MAX_DOCUMENT_LEN))
                }
            });
            inner.push(CompatEntry {
                area: change.area,
                feature,
                detail,
                document,
                count: change.count,
            });
        }
    }

    /// Take [`entries`](Self::entries) and [`dropped`](Self::dropped) from
    /// `source` (called without any lock of the log held; it may block, for
    /// instance on another process) instead of from this log. Reports and
    /// [`take_changes`](Self::take_changes) still use this log, which is how
    /// a renderer's reports reach the browser's.
    pub fn set_source(&self, source: Arc<dyn Fn() -> (Vec<CompatEntry>, u64) + Send + Sync>) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .source = Some(Source(source));
    }

    fn source(&self) -> Option<Source> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .source
            .clone()
    }

    /// Snapshot of all entries, in first-report order.
    pub fn entries(&self) -> Vec<CompatEntry> {
        if let Some(Source(source)) = self.source() {
            return source().0;
        }
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .clone()
    }

    /// Number of distinct reports dropped because the log was full.
    pub fn dropped(&self) -> u64 {
        if let Some(Source(source)) = self.source() {
            return source().1;
        }
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .dropped
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.entries.clear();
        inner.index.clear();
        inner.taken.clear();
        inner.changed.clear();
        inner.dropped = 0;
    }
}

/// Decode a sequence of at most [`MAX_ENTRIES`] elements, allocating as they
/// arrive: a message of a few bytes per element would otherwise become a
/// vector many times its size.
fn bounded_seq<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<T>, D::Error> {
    struct V<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
        type Value = Vec<T>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "at most {MAX_ENTRIES} log entries")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(64));
            while let Some(item) = seq.next_element()? {
                if out.len() >= MAX_ENTRIES {
                    return Err(de::Error::custom("too many log entries"));
                }
                out.push(item);
            }
            Ok(out)
        }
    }
    deserializer.deserialize_seq(V(PhantomData))
}

/// For `#[serde(with = "ferrite_gfx::compat::wire_changes")]` on a message
/// field of type `Vec<CompatChange>` that comes from another process: more
/// than [`MAX_ENTRIES`] changes (a log never reports more) fail to decode.
pub mod wire_changes {
    use serde::{Deserializer, Serializer};

    use super::{CompatChange, bounded_seq};

    pub fn serialize<S: Serializer>(
        changes: &Vec<CompatChange>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(changes)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<CompatChange>, D::Error> {
        bounded_seq(deserializer)
    }
}

/// As [`wire_changes`], for a `Vec<CompatEntry>` (a snapshot of a log).
pub mod wire_entries {
    use serde::{Deserializer, Serializer};

    use super::{CompatEntry, bounded_seq};

    pub fn serialize<S: Serializer>(
        entries: &Vec<CompatEntry>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(entries)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<CompatEntry>, D::Error> {
        bounded_seq(deserializer)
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

    fn change(feature: &str, count: u64) -> CompatChange {
        CompatChange {
            area: CompatArea::Css,
            feature: Arc::from(feature),
            detail: Arc::from("detail"),
            document: Some(Arc::from("https://a.test/")),
            count,
        }
    }

    #[test]
    fn changes_are_what_was_reported_since_the_last_call() {
        let log = CompatLog::new();
        assert!(log.take_changes().is_empty());
        log.record(CompatArea::Css, "a", "first a", None);
        log.record(CompatArea::Css, "a", "second a", None);
        log.record(
            CompatArea::Html,
            "b",
            "",
            Some(Arc::from("https://b.test/")),
        );
        let changes = log.take_changes();
        assert_eq!(changes.len(), 2);
        assert_eq!((&*changes[0].feature, changes[0].count), ("a", 2));
        assert_eq!(&*changes[0].detail, "first a");
        assert_eq!(changes[1].area, CompatArea::Html);
        assert_eq!(changes[1].document.as_deref(), Some("https://b.test/"));
        assert!(log.take_changes().is_empty(), "nothing new");
        // An old entry reports only what is new, an entry once per call.
        log.record(CompatArea::Css, "a", "", None);
        log.record(CompatArea::Css, "a", "", None);
        log.record(CompatArea::Css, "a", "", None);
        let changes = log.take_changes();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].count, 3);
        // The log itself still has the totals.
        assert_eq!(log.entries()[0].count, 5);
        // After `clear` the next report is a new entry again.
        log.clear();
        assert!(log.take_changes().is_empty());
        log.record(CompatArea::Css, "a", "", None);
        assert_eq!(log.take_changes()[0].count, 1);
    }

    #[test]
    fn changes_merge_into_another_log_to_the_same_totals() {
        let renderer = CompatLog::new();
        let browser = CompatLog::new();
        for round in 0..3 {
            for i in 0..5 {
                for _ in 0..=round {
                    renderer.record(CompatArea::Layout, &format!("f{i}"), "d", None);
                }
            }
            browser.merge(renderer.take_changes());
        }
        assert_eq!(browser.entries(), renderer.entries());
        assert_eq!(browser.entries()[0].count, 6);
    }

    #[test]
    fn merged_changes_cannot_break_the_bounds() {
        let log = CompatLog::new();
        let long = "é".repeat(5000);
        log.merge(vec![
            CompatChange {
                feature: Arc::from(long.as_str()),
                detail: Arc::from(long.as_str()),
                document: Some(Arc::from(long.as_str())),
                ..change("x", 1)
            },
            change("zero", 0),
        ]);
        let entries = log.entries();
        assert_eq!(entries.len(), 1, "a change that counts nothing is ignored");
        assert!(entries[0].feature.len() <= MAX_FEATURE_LEN);
        assert!(entries[0].detail.len() <= MAX_DETAIL_LEN);
        assert!(entries[0].document.as_ref().unwrap().len() <= MAX_DOCUMENT_LEN);
        // The same long name finds its entry again.
        log.merge(vec![CompatChange {
            feature: Arc::from(long.as_str()),
            ..change("x", 4)
        }]);
        assert_eq!(log.entries().len(), 1);
        assert_eq!(log.entries()[0].count, 5);
        // Counts saturate.
        log.merge(vec![CompatChange {
            feature: Arc::from(long.as_str()),
            ..change("x", u64::MAX)
        }]);
        assert_eq!(log.entries()[0].count, u64::MAX);
        // The number of entries is bounded; the rest is counted.
        let many: Vec<CompatChange> = (0..MAX_ENTRIES + 20)
            .map(|i| change(&format!("many {i}"), 1))
            .collect();
        log.merge(many);
        assert_eq!(log.entries().len(), MAX_ENTRIES);
        assert_eq!(log.dropped(), 21);
        // Merged entries are changes of this log, bounded by the entries.
        assert_eq!(log.take_changes().len(), MAX_ENTRIES);
    }

    #[test]
    fn a_source_replaces_the_entries_and_the_drop_count() {
        let log = CompatLog::new();
        log.record(CompatArea::Css, "own", "", None);
        let browser = CompatLog::new();
        browser.record(CompatArea::Net, "theirs", "", None);
        let theirs = browser.clone();
        log.set_source(Arc::new(move || (theirs.entries(), 7)));
        let entries = log.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(&*entries[0].feature, "theirs");
        assert_eq!(log.dropped(), 7);
        // Reports go to the log itself, and leave as changes.
        log.record(CompatArea::Css, "own 2", "", None);
        assert_eq!(log.take_changes().len(), 2);
        // The source may call into the log it serves.
        let again = log.clone();
        log.set_source(Arc::new(move || {
            again.record(CompatArea::Css, "from the source", "", None);
            (Vec::new(), again.take_changes().len() as u64)
        }));
        assert_eq!(log.dropped(), 1);
    }

    #[test]
    fn entries_and_changes_survive_the_message_format() {
        let entry = CompatEntry {
            area: CompatArea::Font,
            feature: Arc::from("f"),
            detail: Arc::from("d"),
            document: None,
            count: 1 << 40,
        };
        let bytes = ferrite_ipc::to_bytes(&vec![entry.clone()]).unwrap();
        assert_eq!(
            ferrite_ipc::from_bytes::<Vec<CompatEntry>>(&bytes).unwrap(),
            vec![entry]
        );
        let changes = vec![
            change("a", 2),
            CompatChange {
                document: None,
                ..change("b", 1)
            },
        ];
        let bytes = ferrite_ipc::to_bytes(&changes).unwrap();
        assert_eq!(
            ferrite_ipc::from_bytes::<Vec<CompatChange>>(&bytes).unwrap(),
            changes
        );
        for area in [
            CompatArea::Html,
            CompatArea::Css,
            CompatArea::Layout,
            CompatArea::Paint,
            CompatArea::Image,
            CompatArea::Font,
            CompatArea::Script,
            CompatArea::Net,
            CompatArea::Other,
        ] {
            let bytes = ferrite_ipc::to_bytes(&area).unwrap();
            assert_eq!(ferrite_ipc::from_bytes::<CompatArea>(&bytes).unwrap(), area);
        }
        assert!(ferrite_ipc::from_bytes::<CompatArea>(&[9]).is_err());
    }

    #[test]
    fn a_decoded_sequence_of_changes_is_bounded() {
        #[derive(Serialize, Deserialize)]
        struct Message {
            #[serde(with = "wire_changes")]
            changes: Vec<CompatChange>,
            #[serde(with = "wire_entries")]
            entries: Vec<CompatEntry>,
        }
        let message = |n: usize, entries: usize| Message {
            changes: (0..n).map(|i| change(&i.to_string(), 1)).collect(),
            entries: (0..entries)
                .map(|i| CompatEntry {
                    area: CompatArea::Other,
                    feature: Arc::from(i.to_string()),
                    detail: Arc::from(""),
                    document: None,
                    count: 1,
                })
                .collect(),
        };
        let bytes = ferrite_ipc::to_bytes(&message(MAX_ENTRIES, MAX_ENTRIES)).unwrap();
        let back: Message = ferrite_ipc::from_bytes(&bytes).unwrap();
        assert_eq!(
            (back.changes.len(), back.entries.len()),
            (MAX_ENTRIES, MAX_ENTRIES)
        );
        let bytes = ferrite_ipc::to_bytes(&message(MAX_ENTRIES + 1, 0)).unwrap();
        assert!(ferrite_ipc::from_bytes::<Message>(&bytes).is_err());
        let bytes = ferrite_ipc::to_bytes(&message(0, MAX_ENTRIES + 1)).unwrap();
        assert!(ferrite_ipc::from_bytes::<Message>(&bytes).is_err());
        // The cheapest possible change, a million times, is refused after
        // MAX_ENTRIES of them, whatever its length says.
        let mut bytes = vec![0u8; 0];
        bytes.extend([0x80, 0x89, 0x7a]); // LEB128 of 2,000,000
        for _ in 0..2_000_000 {
            bytes.extend([0, 0, 0, 0, 1]); // area, feature, detail, document, count
        }
        bytes.push(0); // no entries
        assert!(ferrite_ipc::from_bytes::<Message>(&bytes).is_err());
    }
}
