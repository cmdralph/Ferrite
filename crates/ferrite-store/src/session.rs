//! `sessionStorage` (HTML §12.2.3): one tab's session storage areas.

use std::collections::HashMap;

use crate::area::{StorageArea, StorageChange, StorageError};

/// The session storage areas of one top-level traversable, by serialized
/// origin (HTML §12.2.3; Storage §4.4 "session storage shed"). Owned by the
/// tab, never shared between tabs; cloning it copies every area, which is
/// what duplicating a tab (or copying the session storage shed into a new
/// auxiliary traversable) needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionStorage {
    areas: HashMap<String, StorageArea>,
}

impl SessionStorage {
    pub fn new() -> Self {
        Self::default()
    }

    /// The origin's area, if it has ever been written.
    pub fn area(&self, origin: &str) -> Option<&StorageArea> {
        self.areas.get(origin)
    }

    fn area_mut(&mut self, origin: &str) -> &mut StorageArea {
        self.areas.entry(origin.to_owned()).or_default()
    }

    /// HTML §12.2.1 `getItem()`.
    pub fn get(&self, origin: &str, key: &str) -> Option<String> {
        self.area(origin)
            .and_then(|a| a.get(key))
            .map(str::to_owned)
    }

    /// HTML §12.2.1 `setItem()`; see [`StorageArea::set`].
    pub fn set(
        &mut self,
        origin: &str,
        key: &str,
        value: &str,
    ) -> Result<Option<StorageChange>, StorageError> {
        self.area_mut(origin).set(key, value)
    }

    /// HTML §12.2.1 `removeItem()`.
    pub fn remove(&mut self, origin: &str, key: &str) -> Option<StorageChange> {
        self.areas.get_mut(origin).and_then(|a| a.remove(key))
    }

    /// HTML §12.2.1 `clear()`.
    pub fn clear(&mut self, origin: &str) -> Option<StorageChange> {
        self.areas.get_mut(origin).and_then(StorageArea::clear)
    }

    /// HTML §12.2.1 `length`.
    pub fn len(&self, origin: &str) -> usize {
        self.area(origin).map_or(0, StorageArea::len)
    }

    /// HTML §12.2.1 `key(index)`.
    pub fn key(&self, origin: &str, index: usize) -> Option<String> {
        self.area(origin)
            .and_then(|a| a.key(index))
            .map(str::to_owned)
    }

    /// The origin's keys in order (supported property names).
    pub fn keys(&self, origin: &str) -> Vec<String> {
        self.area(origin)
            .map(|a| a.keys().map(str::to_owned).collect())
            .unwrap_or_default()
    }
}
