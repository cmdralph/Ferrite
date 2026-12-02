//! A tiny byte-driven value source for structured fuzzing.
//!
//! Every read is total: once the input runs out, reads return zero/empty
//! values, so a harness never has to handle "not enough bytes" and libFuzzer's
//! minimizer can shrink inputs freely. Kept deliberately simpler than
//! `arbitrary` so reproducers stay easy to read and edit by hand.

/// Consumes fuzzer bytes front to back.
#[derive(Clone, Debug)]
pub struct ByteReader<'a> {
    data: &'a [u8],
}

impl<'a> ByteReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    /// Whether every byte has been consumed.
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Bytes not consumed yet.
    pub fn remaining(&self) -> usize {
        self.data.len()
    }

    pub fn u8(&mut self) -> u8 {
        match self.data.split_first() {
            Some((&b, rest)) => {
                self.data = rest;
                b
            }
            None => 0,
        }
    }

    pub fn bool(&mut self) -> bool {
        self.u8() & 1 == 1
    }

    pub fn u16(&mut self) -> u16 {
        u16::from_le_bytes([self.u8(), self.u8()])
    }

    pub fn u32(&mut self) -> u32 {
        u32::from_le_bytes([self.u8(), self.u8(), self.u8(), self.u8()])
    }

    pub fn u64(&mut self) -> u64 {
        u64::from(self.u32()) | (u64::from(self.u32()) << 32)
    }

    /// A value in `0..n` (`0` when `n == 0`).
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        let v = if n <= 256 {
            usize::from(self.u8())
        } else {
            usize::from(self.u16())
        };
        v % n
    }

    /// One element of `items` (which must be non-empty to return `Some`).
    pub fn pick<'t, T>(&mut self, items: &'t [T]) -> Option<&'t T> {
        let i = self.below(items.len());
        items.get(i)
    }

    /// Up to `n` bytes.
    pub fn take(&mut self, n: usize) -> &'a [u8] {
        let n = n.min(self.data.len());
        let (head, rest) = self.data.split_at(n);
        self.data = rest;
        head
    }

    /// A length-prefixed byte string of at most `max` bytes.
    pub fn bytes(&mut self, max: usize) -> &'a [u8] {
        let n = self.below(max.saturating_add(1));
        self.take(n)
    }

    /// A length-prefixed string (lossy UTF-8) of at most `max` bytes.
    pub fn string(&mut self, max: usize) -> String {
        String::from_utf8_lossy(self.bytes(max)).into_owned()
    }

    /// Everything not consumed yet.
    pub fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.data)
    }

    /// An `f32` biased toward geometry that actually draws, with a steady
    /// supply of hostile values (NaN, ±inf, huge, tiny, negative zero, raw
    /// bit patterns).
    pub fn f32(&mut self) -> f32 {
        let tag = self.u8();
        match tag {
            0 => f32::NAN,
            1 => f32::INFINITY,
            2 => f32::NEG_INFINITY,
            3 => f32::MAX,
            4 => f32::MIN,
            5 => f32::MIN_POSITIVE,
            6 => 1e30,
            7 => -1e30,
            8 => -0.0,
            9 => 1e9,
            10 => -1e9,
            11 => f32::EPSILON,
            12 => f32::from_bits(self.u32()),
            13 => 65_536.0 + f32::from(self.u8()),
            // Mostly small coordinates in about [-32, 224) with quarter steps.
            _ => f32::from(self.u8()) - 32.0 + f32::from(tag & 3) * 0.25,
        }
    }

    /// A non-negative-ish small `f32` (widths, radii, blur) with hostile
    /// values mixed in.
    pub fn small_f32(&mut self) -> f32 {
        let tag = self.u8();
        if tag < 24 {
            // Reuse the hostile table above.
            let mut r = ByteReader::new(std::slice::from_ref(&tag));
            return r.f32();
        }
        f32::from(self.u8() % 64) * 0.5
    }

    /// A unit-interval `f32` (colors, opacity, gradient offsets) with
    /// out-of-range and non-finite values mixed in.
    pub fn unit_f32(&mut self) -> f32 {
        let b = self.u8();
        match b {
            0 => f32::NAN,
            1 => f32::INFINITY,
            2 => -1.0,
            3 => 2.0,
            4 => f32::NEG_INFINITY,
            _ => f32::from(b) / 255.0,
        }
    }
}

/// The largest char boundary of `s` that is `<= i` (clamped to `s.len()`).
pub fn floor_char_boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The smallest char boundary of `s` that is `>= i` (clamped to `s.len()`).
pub fn ceil_char_boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Splits `s` into consecutive non-empty chunks whose byte lengths come
/// from `lengths` (cycled; a zero entry means one byte). Chunk boundaries
/// are moved forward to the next char boundary.
pub fn chunks<'s>(s: &'s str, lengths: &[u8]) -> Vec<&'s str> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut k = 0usize;
    while pos < s.len() {
        let len = lengths
            .get(k % lengths.len().max(1))
            .map_or(s.len(), |&l| usize::from(l).max(1));
        k += 1;
        let end = ceil_char_boundary(s, pos.saturating_add(len));
        let end = if end <= pos { s.len() } else { end };
        if let Some(chunk) = s.get(pos..end) {
            out.push(chunk);
        }
        pos = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_are_total() {
        let mut r = ByteReader::new(&[1, 2]);
        assert_eq!(r.u8(), 1);
        assert_eq!(r.u16(), 2);
        assert_eq!(r.u32(), 0);
        assert!(r.is_empty());
        assert_eq!(r.string(10), "");
        assert_eq!(r.below(0), 0);
    }

    #[test]
    fn chunks_respect_char_boundaries() {
        let s = "aé€😀b";
        for len in 0..8u8 {
            let parts = chunks(s, &[len]);
            assert_eq!(parts.concat(), s);
            assert!(parts.iter().all(|p| !p.is_empty()));
        }
        assert_eq!(chunks(s, &[]), vec![s]);
        assert!(chunks("", &[1]).is_empty());
    }
}
