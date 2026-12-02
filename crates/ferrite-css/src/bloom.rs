//! A counting Bloom filter of the ancestors of the element being styled.
//!
//! Right-to-left selector matching spends most of its time rejecting
//! descendant selectors such as `.infobox th.label` for elements that have
//! no `.infobox` ancestor. While the restyle traversal walks down the tree
//! it pushes each ancestor's local name, id and classes into this filter;
//! a selector whose precomputed [`AncestorHashes`] are not all "possibly
//! present" cannot match and is skipped without walking the ancestor chain.
//!
//! The filter only ever answers "definitely absent" or "maybe present".
//! Names are hashed ASCII-lowercased, so the filter is valid for every case
//! rule (HTML type selectors, quirks-mode classes) at once: whenever a
//! selector can match a name, their lowercased hashes are equal.
//!
//! Counters saturate: a counter that reached 255 is never decremented, so
//! hostile depth can only make the filter less selective, never wrong.

use ferrite_dom::ElementData;

const LOG2_SIZE: u32 = 12;
const SIZE: usize = 1 << LOG2_SIZE;
const MASK: u32 = (SIZE as u32) - 1;

/// Up to four ancestor hashes of a selector (zero = unused slot).
pub type AncestorHashes = [u32; 4];

/// A counting Bloom filter with 4096 8-bit counters and two probes per key.
#[derive(Clone)]
pub struct BloomFilter {
    counters: Box<[u8; SIZE]>,
}

impl Default for BloomFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for BloomFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let used = self.counters.iter().filter(|&&c| c != 0).count();
        write!(f, "BloomFilter {{ used: {used}/{SIZE} }}")
    }
}

#[inline]
fn probes(hash: u32) -> [usize; 2] {
    [
        (hash & MASK) as usize,
        ((hash >> LOG2_SIZE) & MASK) as usize,
    ]
}

impl BloomFilter {
    pub fn new() -> Self {
        Self {
            counters: Box::new([0; SIZE]),
        }
    }

    pub fn clear(&mut self) {
        self.counters.fill(0);
    }

    pub fn is_empty(&self) -> bool {
        self.counters.iter().all(|&c| c == 0)
    }

    #[inline]
    pub fn insert_hash(&mut self, hash: u32) {
        for i in probes(hash) {
            if let Some(c) = self.counters.get_mut(i)
                && *c != u8::MAX
            {
                *c += 1;
            }
        }
    }

    #[inline]
    pub fn remove_hash(&mut self, hash: u32) {
        for i in probes(hash) {
            if let Some(c) = self.counters.get_mut(i)
                && *c != u8::MAX
                && *c != 0
            {
                *c -= 1;
            }
        }
    }

    #[inline]
    pub fn might_contain_hash(&self, hash: u32) -> bool {
        probes(hash)
            .iter()
            .all(|&i| self.counters.get(i).is_some_and(|&c| c != 0))
    }

    /// True unless some non-zero hash in `hashes` is definitely absent.
    #[inline]
    pub fn might_match(&self, hashes: &AncestorHashes) -> bool {
        hashes.iter().all(|&h| h == 0 || self.might_contain_hash(h))
    }

    /// Push an ancestor: its local name, id and classes.
    pub fn push_element(&mut self, e: &ElementData) {
        for_each_element_hash(e, |h| self.insert_hash(h));
    }

    /// Pop an ancestor pushed with [`push_element`](Self::push_element)
    /// (the element must not have changed in between).
    pub fn pop_element(&mut self, e: &ElementData) {
        for_each_element_hash(e, |h| self.remove_hash(h));
    }
}

/// Every hash an element contributes as an ancestor.
pub fn for_each_element_hash(e: &ElementData, mut f: impl FnMut(u32)) {
    f(hash_name(&e.name.local));
    if let Some(id) = &e.id {
        f(hash_name(id));
    }
    for c in &e.classes {
        f(hash_name(c));
    }
}

/// The filter hash of a name: FxHash-style over the ASCII-lowercased bytes,
/// finished with a multiply-xorshift so both 12-bit probes are well mixed.
/// Never zero (zero marks an unused [`AncestorHashes`] slot).
#[inline]
pub fn hash_name(s: &str) -> u32 {
    const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;
    let mut h: u64 = 0;
    for b in s.bytes() {
        h = (h.rotate_left(5) ^ u64::from(b.to_ascii_lowercase())).wrapping_mul(SEED);
    }
    h ^= h >> 29;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 32;
    let v = h as u32;
    if v == 0 { 1 } else { v }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_remove_and_saturation() {
        let mut b = BloomFilter::new();
        let h = hash_name("infobox");
        assert!(!b.might_contain_hash(h));
        b.insert_hash(h);
        assert!(b.might_contain_hash(h));
        b.insert_hash(h);
        b.remove_hash(h);
        assert!(b.might_contain_hash(h));
        b.remove_hash(h);
        assert!(!b.might_contain_hash(h));
        // Saturate, then remove more than inserted: never underflows and
        // stays "maybe present" (saturated counters stick).
        for _ in 0..300 {
            b.insert_hash(h);
        }
        for _ in 0..600 {
            b.remove_hash(h);
        }
        assert!(b.might_contain_hash(h));
    }

    #[test]
    fn case_insensitive_hash() {
        assert_eq!(hash_name("DIV"), hash_name("div"));
        assert_ne!(hash_name("div"), hash_name("span"));
        assert_ne!(hash_name(""), 0);
    }

    #[test]
    fn element_push_pop() {
        use ferrite_dom::{Atom, Attribute, ElementData, QualName};
        let e = ElementData::new(
            QualName::html(Atom::from("div")),
            vec![
                Attribute::new(QualName::attr(Atom::from("id")), "Main"),
                Attribute::new(QualName::attr(Atom::from("class")), "a b"),
            ],
        );
        let mut b = BloomFilter::new();
        b.push_element(&e);
        for n in ["div", "main", "a", "b"] {
            assert!(b.might_contain_hash(hash_name(n)), "{n}");
        }
        assert!(b.might_match(&[hash_name("a"), hash_name("main"), 0, 0]));
        b.pop_element(&e);
        assert!(b.is_empty());
    }
}
