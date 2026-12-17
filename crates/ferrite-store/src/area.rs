//! One storage area: a storage bottle's map (HTML §12.2.1 "Storage
//! interface", Storage §4.2 "storage bottle") with its quota.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Per-origin quota, in UTF-16 code units of keys plus values: 5 MiB worth
/// (the de-facto limit of every engine; Storage §4.2 leaves the "quota" of a
/// bottle to the user agent).
pub const QUOTA_CODE_UNITS: usize = 5 * 1024 * 1024;

/// Web Storage failures surfaced to script.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
pub enum StorageError {
    /// HTML §12.2.1 `setItem()` step 4: the new value does not fit; the
    /// bindings throw a "QuotaExceededError" DOMException. Nothing changed.
    #[error("storage quota exceeded")]
    QuotaExceeded,
}

/// A change to an area, carrying what HTML §12.2.4 "broadcast" needs to
/// fire `storage` events at other same-origin documents. `clear()` reports
/// all three fields as `None`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageChange {
    pub key: Option<String>,
    pub old: Option<String>,
    pub new: Option<String>,
}

/// Length of `s` in UTF-16 code units (DOMString length), the unit quotas
/// are counted in. Characters outside the BMP count twice.
pub fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// An insertion-ordered key/value map with a quota (HTML §12.2.1: `key(n)`
/// order is "consistent within an object" as long as the key set does not
/// change; Ferrite uses insertion order, and setting an existing key keeps
/// its position).
///
/// Entries live in `slots` in insertion order. Removing one leaves a hole
/// that is skipped by iteration; `ranks` (a Fenwick tree over the slots)
/// counts the live ones, so `key(n)` finds the n-th live slot in O(log n)
/// and a removal costs O(log n) too. Holes are compacted away once they
/// outnumber the live entries, which keeps the memory proportional to the
/// live entries and the cost of a removal amortised O(log n).
#[derive(Clone, Debug)]
pub struct StorageArea {
    slots: Vec<Option<(String, String)>>,
    /// Key to the position of its slot.
    index: HashMap<String, usize>,
    /// Fenwick tree of the live slots: `ranks[p]` (1-based) is the number of
    /// live slots in `(p - lowbit(p), p]`. `ranks.len() == slots.len() + 1`.
    ranks: Vec<u32>,
    /// Number of live entries.
    live: usize,
    /// Sum of `utf16_len` of every key and value.
    used: usize,
    quota: usize,
}

impl PartialEq for StorageArea {
    fn eq(&self, other: &Self) -> bool {
        self.quota == other.quota && self.used == other.used && self.iter().eq(other.iter())
    }
}

impl Eq for StorageArea {}

/// Holes tolerated before compaction is worth its cost.
const MIN_HOLES: usize = 16;

impl Default for StorageArea {
    fn default() -> Self {
        Self::with_quota(QUOTA_CODE_UNITS)
    }
}

impl StorageArea {
    /// An empty area with the default quota ([`QUOTA_CODE_UNITS`]).
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty area holding at most `quota` UTF-16 code units.
    pub fn with_quota(quota: usize) -> Self {
        Self {
            slots: Vec::new(),
            index: HashMap::new(),
            ranks: vec![0],
            live: 0,
            used: 0,
            quota,
        }
    }

    /// HTML §12.2.1 `length`.
    pub fn len(&self) -> usize {
        self.live
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// HTML §12.2.1 `key(index)`.
    pub fn key(&self, index: usize) -> Option<&str> {
        let slot = self.slot_of_rank(index)?;
        self.slots.get(slot)?.as_ref().map(|(k, _)| k.as_str())
    }

    /// The keys in order (the supported property names, HTML §12.2.1).
    pub fn keys(&self) -> impl Iterator<Item = &str> + '_ {
        self.iter().map(|(k, _)| k)
    }

    /// The entries in order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.slots
            .iter()
            .flatten()
            .map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// HTML §12.2.1 `getItem(key)`.
    pub fn get(&self, key: &str) -> Option<&str> {
        let &i = self.index.get(key)?;
        self.slots.get(i)?.as_ref().map(|(_, v)| v.as_str())
    }

    /// Code units in use.
    pub fn usage(&self) -> usize {
        self.used
    }

    pub fn quota(&self) -> usize {
        self.quota
    }

    /// HTML §12.2.1 `setItem(key, value)`. Returns `None` when the key
    /// already holds `value` (no change, no storage event); fails with
    /// [`StorageError::QuotaExceeded`], changing nothing, when the area
    /// would exceed its quota.
    pub fn set(&mut self, key: &str, value: &str) -> Result<Option<StorageChange>, StorageError> {
        let existing = self.index.get(key).copied();
        let old_size = match existing.and_then(|i| self.slots.get(i)?.as_ref()) {
            Some((_, old)) if old == value => return Ok(None),
            Some((k, old)) => utf16_len(k) + utf16_len(old),
            None => 0,
        };
        let new_size = utf16_len(key) + utf16_len(value);
        let used = self
            .used
            .saturating_sub(old_size)
            .checked_add(new_size)
            .ok_or(StorageError::QuotaExceeded)?;
        if used > self.quota {
            return Err(StorageError::QuotaExceeded);
        }
        self.used = used;
        let old = match existing.and_then(|i| self.slots.get_mut(i)?.as_mut()) {
            Some((_, slot)) => Some(std::mem::replace(slot, value.to_owned())),
            None => {
                self.push(key.to_owned(), value.to_owned());
                None
            }
        };
        Ok(Some(StorageChange {
            key: Some(key.to_owned()),
            old,
            new: Some(value.to_owned()),
        }))
    }

    /// HTML §12.2.1 `removeItem(key)`. `None` if the key was absent.
    pub fn remove(&mut self, key: &str) -> Option<StorageChange> {
        let i = self.index.remove(key)?;
        let (k, old) = self.slots.get_mut(i)?.take()?;
        self.live -= 1;
        self.ranks_add(i, -1);
        self.used = self.used.saturating_sub(utf16_len(&k) + utf16_len(&old));
        // Holes at the end carry no order information: drop them.
        while matches!(self.slots.last(), Some(None)) {
            self.slots.pop();
            self.ranks.pop();
        }
        if self.slots.len() - self.live > MIN_HOLES.max(self.live) {
            self.compact();
        }
        Some(StorageChange {
            key: Some(k),
            old: Some(old),
            new: None,
        })
    }

    /// HTML §12.2.1 `clear()`. `None` if the area was already empty.
    pub fn clear(&mut self) -> Option<StorageChange> {
        if self.live == 0 {
            return None;
        }
        self.slots = Vec::new();
        self.index = HashMap::new();
        self.ranks = vec![0];
        self.live = 0;
        self.used = 0;
        Some(StorageChange {
            key: None,
            old: None,
            new: None,
        })
    }

    /// Append an entry loaded from disk without the quota check (data
    /// stored under an older, larger quota stays readable; new writes are
    /// checked as usual). A key already present keeps its first value.
    pub(crate) fn load_entry(&mut self, key: String, value: String) {
        if self.index.contains_key(&key) {
            return;
        }
        self.used = self
            .used
            .saturating_add(utf16_len(&key) + utf16_len(&value));
        self.push(key, value);
    }

    /// Append a new entry (the key must not be present): its slot, index
    /// entry and rank.
    fn push(&mut self, key: String, value: String) {
        let position = self.slots.len() + 1;
        // The new node covers itself and the nodes just below it.
        let low = position.isolate_lowest_one();
        let mut count = 1;
        let mut below = position - 1;
        while below > position - low {
            count += self.ranks.get(below).copied().unwrap_or(0);
            below &= below - 1;
        }
        self.ranks.push(count);
        self.index.insert(key.clone(), self.slots.len());
        self.slots.push(Some((key, value)));
        self.live += 1;
    }

    /// Add `delta` to the live count of slot `slot` in the rank tree.
    fn ranks_add(&mut self, slot: usize, delta: i32) {
        let mut p = slot + 1;
        while let Some(node) = self.ranks.get_mut(p) {
            *node = node.wrapping_add_signed(delta);
            p += p.isolate_lowest_one();
        }
    }

    /// The slot of the live entry with rank `n` (0-based).
    fn slot_of_rank(&self, n: usize) -> Option<usize> {
        if n >= self.live {
            return None;
        }
        // Descend the Fenwick tree to the last position with fewer than
        // `n + 1` live slots at or before it.
        let size = self.slots.len();
        let mut position = 0;
        let mut remaining = u32::try_from(n).ok()?.checked_add(1)?;
        let mut step = 1usize << size.checked_ilog2()?;
        while step > 0 {
            let next = position + step;
            if next <= size {
                let count = self.ranks.get(next).copied()?;
                if count < remaining {
                    position = next;
                    remaining -= count;
                }
            }
            step >>= 1;
        }
        Some(position)
    }

    /// Squeeze the holes out of `slots` and rebuild the index and ranks.
    fn compact(&mut self) {
        let slots: Vec<_> = std::mem::take(&mut self.slots)
            .into_iter()
            .flatten()
            .map(Some)
            .collect();
        for (i, slot) in slots.iter().enumerate() {
            if let Some((key, _)) = slot
                && let Some(position) = self.index.get_mut(key)
            {
                *position = i;
            }
        }
        // Linear Fenwick construction: every slot is live.
        let n = slots.len();
        let mut ranks = vec![1u32; n + 1];
        ranks[0] = 0;
        for p in 1..=n {
            let parent = p + p.isolate_lowest_one();
            if parent <= n {
                ranks[parent] += ranks[p];
            }
        }
        self.slots = slots;
        self.ranks = ranks;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_utf16_code_units() {
        assert_eq!(utf16_len(""), 0);
        assert_eq!(utf16_len("abc"), 3);
        assert_eq!(utf16_len("é"), 1);
        assert_eq!(utf16_len("😀"), 2);
    }

    #[test]
    fn set_same_value_is_not_a_change() {
        let mut a = StorageArea::new();
        assert!(a.set("k", "v").unwrap().is_some());
        assert_eq!(a.set("k", "v"), Ok(None));
        assert_eq!(a.usage(), 2);
    }

    #[test]
    fn removed_entries_do_not_keep_memory_alive() {
        let mut a = StorageArea::new();
        for i in 0..10_000 {
            a.set(&format!("k{i}"), "v").unwrap();
        }
        for i in 0..9_990 {
            a.remove(&format!("k{i}"));
        }
        assert_eq!(a.len(), 10);
        assert!(a.slots.len() <= 2 * MIN_HOLES + 10, "{}", a.slots.len());
        assert_eq!(a.slots.len() + 1, a.ranks.len());
        assert_eq!(a.key(0), Some("k9990"));
        assert_eq!(a.key(9), Some("k9999"));
        assert_eq!(a.key(10), None);
        // Removing from the end leaves no holes behind.
        for i in (9_990..10_000).rev() {
            a.remove(&format!("k{i}"));
        }
        assert!(a.slots.is_empty());
        assert_eq!(a.usage(), 0);
        a.set("again", "1").unwrap();
        assert_eq!(a.key(0), Some("again"));
    }

    #[test]
    fn replace_keeps_position_and_reports_old() {
        let mut a = StorageArea::new();
        a.set("a", "1").unwrap();
        a.set("b", "2").unwrap();
        let change = a.set("a", "3").unwrap().unwrap();
        assert_eq!(change.old.as_deref(), Some("1"));
        assert_eq!(change.new.as_deref(), Some("3"));
        assert_eq!(a.keys().collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn changes_and_errors_survive_the_message_format() {
        let changes = [
            StorageChange {
                key: Some("k".into()),
                old: None,
                new: Some("v".into()),
            },
            StorageChange {
                key: None,
                old: None,
                new: None,
            },
        ];
        for change in changes {
            let bytes = ferrite_ipc::to_bytes(&change).unwrap();
            assert_eq!(
                ferrite_ipc::from_bytes::<StorageChange>(&bytes).unwrap(),
                change
            );
        }
        let bytes = ferrite_ipc::to_bytes(&StorageError::QuotaExceeded).unwrap();
        assert_eq!(
            ferrite_ipc::from_bytes::<StorageError>(&bytes).unwrap(),
            StorageError::QuotaExceeded
        );
        // A variant that does not exist is an error, not a panic.
        assert!(ferrite_ipc::from_bytes::<StorageError>(&[7]).is_err());
    }
}
