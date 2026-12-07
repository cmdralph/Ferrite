//! One storage area: a storage bottle's map (HTML §12.2.1 "Storage
//! interface", Storage §4.2 "storage bottle") with its quota.

use std::collections::HashMap;

/// Per-origin quota, in UTF-16 code units of keys plus values: 5 MiB worth
/// (the de-facto limit of every engine; Storage §4.2 leaves the "quota" of a
/// bottle to the user agent).
pub const QUOTA_CODE_UNITS: usize = 5 * 1024 * 1024;

/// Web Storage failures surfaced to script.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StorageError {
    /// HTML §12.2.1 `setItem()` step 4: the new value does not fit; the
    /// bindings throw a "QuotaExceededError" DOMException. Nothing changed.
    #[error("storage quota exceeded")]
    QuotaExceeded,
}

/// A change to an area, carrying what HTML §12.2.4 "broadcast" needs to
/// fire `storage` events at other same-origin documents. `clear()` reports
/// all three fields as `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageArea {
    entries: Vec<(String, String)>,
    index: HashMap<String, usize>,
    /// Sum of `utf16_len` of every key and value.
    used: usize,
    quota: usize,
}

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
            entries: Vec::new(),
            index: HashMap::new(),
            used: 0,
            quota,
        }
    }

    /// HTML §12.2.1 `length`.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// HTML §12.2.1 `key(index)`.
    pub fn key(&self, index: usize) -> Option<&str> {
        self.entries.get(index).map(|(k, _)| k.as_str())
    }

    /// The keys in order (the supported property names, HTML §12.2.1).
    pub fn keys(&self) -> impl Iterator<Item = &str> + '_ {
        self.entries.iter().map(|(k, _)| k.as_str())
    }

    /// The entries in order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.entries.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// HTML §12.2.1 `getItem(key)`.
    pub fn get(&self, key: &str) -> Option<&str> {
        let &i = self.index.get(key)?;
        self.entries.get(i).map(|(_, v)| v.as_str())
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
        let old_size = match existing.and_then(|i| self.entries.get(i)) {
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
        let old = match existing.and_then(|i| self.entries.get_mut(i)) {
            Some((_, slot)) => Some(std::mem::replace(slot, value.to_owned())),
            None => {
                self.index.insert(key.to_owned(), self.entries.len());
                self.entries.push((key.to_owned(), value.to_owned()));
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
        if i >= self.entries.len() {
            return None;
        }
        let (k, old) = self.entries.remove(i);
        for slot in self.index.values_mut() {
            if *slot > i {
                *slot -= 1;
            }
        }
        self.used = self.used.saturating_sub(utf16_len(&k) + utf16_len(&old));
        Some(StorageChange {
            key: Some(k),
            old: Some(old),
            new: None,
        })
    }

    /// HTML §12.2.1 `clear()`. `None` if the area was already empty.
    pub fn clear(&mut self) -> Option<StorageChange> {
        if self.entries.is_empty() {
            return None;
        }
        self.entries.clear();
        self.index.clear();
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
        self.index.insert(key.clone(), self.entries.len());
        self.entries.push((key, value));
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
    fn replace_keeps_position_and_reports_old() {
        let mut a = StorageArea::new();
        a.set("a", "1").unwrap();
        a.set("b", "2").unwrap();
        let change = a.set("a", "3").unwrap().unwrap();
        assert_eq!(change.old.as_deref(), Some("1"));
        assert_eq!(change.new.as_deref(), Some("3"));
        assert_eq!(a.keys().collect::<Vec<_>>(), ["a", "b"]);
    }
}
