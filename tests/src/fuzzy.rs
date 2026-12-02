//! `<meta name="fuzzy">` annotations and the fuzzy comparison rule.
//!
//! Syntax (WPT "Writing Tests › Reftests › Fuzzy Matching",
//! <https://web-platform-tests.org/writing-tests/reftests.html#fuzzy-matching>,
//! as implemented by the WPT manifest's `SourceFile.fuzzy`):
//!
//! ```text
//! content    = [ reference-url ":" ] value
//! value      = part ";" part
//! part       = [ ( "maxDifference" | "totalPixels" ) "=" ] range
//! range      = integer [ "-" integer ]          (inclusive; "N" means N-N)
//! ```
//!
//! Named parts may come in any order; unnamed parts fill the remaining
//! arguments in the order `maxDifference`, `totalPixels`. A value prefixed
//! with a reference URL (resolved against the test's URL) applies to that
//! reference only; an unprefixed value applies to every reference without a
//! more specific one.
//!
//! `maxDifference` is the largest per-channel (R, G, B) difference over all
//! pixels; `totalPixels` is the number of pixels that differ at all.
//! Comparison (wptrunner `RefTestImplementation.check_pass`): without a
//! fuzzy annotation (or with `0;0`) the images must be identical; otherwise
//! they count as equal when no pixel differs and the `totalPixels` range
//! admits 0, or the maximum difference is 0 and the `maxDifference` range
//! admits 0, or both measured values fall inside their ranges.

use serde::{Deserialize, Serialize};

/// An inclusive integer range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range {
    pub min: u64,
    pub max: u64,
}

impl Range {
    pub const ZERO: Range = Range { min: 0, max: 0 };

    pub fn contains(&self, v: u64) -> bool {
        self.min <= v && v <= self.max
    }
}

/// Allowed differences between a test and a reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fuzzy {
    pub max_difference: Range,
    pub total_pixels: Range,
}

impl Fuzzy {
    /// No difference allowed.
    pub const EXACT: Fuzzy = Fuzzy {
        max_difference: Range::ZERO,
        total_pixels: Range::ZERO,
    };

    /// Whether measured differences count as "equal" under this allowance.
    pub fn allows(&self, max_difference: u64, total_pixels: u64) -> bool {
        if *self == Fuzzy::EXACT {
            return max_difference == 0 && total_pixels == 0;
        }
        (total_pixels == 0 && self.total_pixels.min == 0)
            || (max_difference == 0 && self.max_difference.min == 0)
            || (self.max_difference.contains(max_difference)
                && self.total_pixels.contains(total_pixels))
    }
}

impl std::fmt::Display for Fuzzy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "maxDifference={}-{};totalPixels={}-{}",
            self.max_difference.min,
            self.max_difference.max,
            self.total_pixels.min,
            self.total_pixels.max
        )
    }
}

/// One parsed `<meta name=fuzzy>`: an allowance, optionally for one
/// reference (the raw, unresolved URL as written).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuzzyAnnotation {
    pub reference: Option<String>,
    pub fuzzy: Fuzzy,
}

/// Longest `content` attribute considered (hostile input guard).
const MAX_CONTENT_LEN: usize = 4096;

fn parse_range(s: &str) -> Option<Range> {
    let s = s.trim();
    let (lo, hi) = match s.split_once('-') {
        Some((lo, hi)) => (lo.trim(), hi.trim()),
        None => (s, s),
    };
    let parse = |t: &str| -> Option<u64> {
        if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        t.parse::<u64>().ok()
    };
    let (min, max) = (parse(lo)?, parse(hi)?);
    (min <= max).then_some(Range { min, max })
}

/// Parse the `content` of a `<meta name=fuzzy>` element. `None` when it
/// is malformed (the WPT manifest rejects such files; the harness ignores
/// the annotation and reports it).
pub fn parse_fuzzy(content: &str) -> Option<FuzzyAnnotation> {
    if content.len() > MAX_CONTENT_LEN {
        return None;
    }
    let (reference, value) = match content.rsplit_once(':') {
        Some((r, v)) => (Some(r.trim().to_string()), v),
        None => (None, content),
    };
    if reference.as_deref() == Some("") {
        return None;
    }
    let parts: Vec<&str> = value.split(';').collect();
    if parts.len() != 2 {
        return None;
    }
    let mut named: [Option<Range>; 2] = [None, None];
    let mut positional: Vec<Range> = Vec::new();
    for part in parts {
        match part.split_once('=') {
            Some((name, range)) => {
                let slot = match name.trim() {
                    "maxDifference" => 0,
                    "totalPixels" => 1,
                    _ => return None,
                };
                if named[slot].is_some() {
                    return None;
                }
                named[slot] = Some(parse_range(range)?);
            }
            None => positional.push(parse_range(part)?),
        }
    }
    let mut positional = positional.into_iter();
    let mut take = |slot: usize| named[slot].or_else(|| positional.next());
    let max_difference = take(0)?;
    let total_pixels = take(1)?;
    Some(FuzzyAnnotation {
        reference,
        fuzzy: Fuzzy {
            max_difference,
            total_pixels,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(md: (u64, u64), tp: (u64, u64)) -> Fuzzy {
        Fuzzy {
            max_difference: Range {
                min: md.0,
                max: md.1,
            },
            total_pixels: Range {
                min: tp.0,
                max: tp.1,
            },
        }
    }

    #[test]
    fn parses_every_documented_form() {
        let a = parse_fuzzy("maxDifference=15;totalPixels=300").unwrap();
        assert_eq!(a.reference, None);
        assert_eq!(a.fuzzy, f((15, 15), (300, 300)));
        assert_eq!(
            parse_fuzzy("15;300").unwrap().fuzzy,
            f((15, 15), (300, 300))
        );
        assert_eq!(
            parse_fuzzy("maxDifference=10-15;totalPixels=200-300")
                .unwrap()
                .fuzzy,
            f((10, 15), (200, 300))
        );
        assert_eq!(
            parse_fuzzy("10-15;200-300").unwrap().fuzzy,
            f((10, 15), (200, 300))
        );
        // Named arguments in any order; positional ones fill the rest.
        assert_eq!(
            parse_fuzzy("totalPixels=0-5;maxDifference=1")
                .unwrap()
                .fuzzy,
            f((1, 1), (0, 5))
        );
        assert_eq!(
            parse_fuzzy("totalPixels=7; 0-2").unwrap().fuzzy,
            f((0, 2), (7, 7))
        );
        let per_ref = parse_fuzzy("option1-ref.html:10-15;200-300").unwrap();
        assert_eq!(per_ref.reference.as_deref(), Some("option1-ref.html"));
        assert_eq!(per_ref.fuzzy, f((10, 15), (200, 300)));
        let spaced = parse_fuzzy(" maxDifference = 0-1 ; totalPixels = 0-10 ").unwrap();
        assert_eq!(spaced.fuzzy, f((0, 1), (0, 10)));
    }

    #[test]
    fn rejects_malformed_values() {
        for bad in [
            "",
            "15",
            "1;2;3",
            "maxDifference=1;maxDifference=2",
            "foo=1;totalPixels=2",
            "5-1;0",
            "a;b",
            "-1;2",
            "1;99999999999999999999999",
            ":1;2",
        ] {
            assert!(parse_fuzzy(bad).is_none(), "{bad:?}");
        }
        assert!(parse_fuzzy(&"1".repeat(10_000)).is_none());
    }

    #[test]
    fn allowance_rules_follow_wptrunner() {
        assert!(Fuzzy::EXACT.allows(0, 0));
        assert!(!Fuzzy::EXACT.allows(1, 1));
        let exact_range = f((15, 15), (300, 300));
        assert!(exact_range.allows(15, 300));
        assert!(!exact_range.allows(14, 300));
        assert!(!exact_range.allows(15, 299));
        // Identical images always pass when the ranges admit zero...
        assert!(f((0, 2), (0, 10)).allows(0, 0));
        assert!(f((0, 2), (0, 10)).allows(2, 10));
        assert!(!f((0, 2), (0, 10)).allows(3, 10));
        assert!(!f((0, 2), (0, 10)).allows(2, 11));
        // ...and fail when a minimum demands a difference.
        assert!(!f((1, 2), (1, 10)).allows(0, 0));
    }
}
