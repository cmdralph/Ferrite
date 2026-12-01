//! Character reference support for the tokenizer: named-reference lookup
//! (WHATWG HTML §13.2.5.78 against the §13.5 table) and the numeric
//! reference fix-ups of §13.2.5.84.

use super::named_entities::NAMED_ENTITIES;

/// Outcome of matching the input after `&` against the named character
/// reference table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NamedMatch {
    /// The longest match cannot be determined until more input arrives.
    NeedMore,
    /// No identifier in the table is a prefix of the input.
    NoMatch,
    /// The longest identifier that is a prefix of the input is `len` bytes
    /// long (all ASCII; it may or may not end in `;`) and expands to `value`.
    Found { len: usize, value: &'static str },
}

/// Finds the longest named character reference that is a prefix of `input`
/// (the text right after `&`), as required by §13.2.5.78 "consume the maximum
/// number of characters possible".
///
/// The table is sorted by name bytes, so the names sharing a prefix form a
/// contiguous range that is narrowed one byte at a time. Because a longer
/// identifier may still match once more input arrives, the answer is
/// [`NamedMatch::NeedMore`] whenever `input` runs out while a longer name is
/// still possible and `at_eof` is false. Identifiers are at most 32 bytes, so
/// at most 33 bytes of `input` are examined.
pub(super) fn match_named(input: &[u8], at_eof: bool) -> NamedMatch {
    let table: &[(&str, &str)] = &NAMED_ENTITIES;
    let (mut lo, mut hi) = (0usize, table.len());
    let mut depth = 0usize;
    let mut best: Option<(usize, &'static str)> = None;
    loop {
        // Invariant: table[lo..hi] are exactly the names that start with
        // input[..depth], and a name equal to that prefix sorts first.
        let exact = depth > 0
            && table
                .get(lo)
                .is_some_and(|(name, _)| name.len() == depth && lo < hi);
        if exact {
            best = table.get(lo).map(|(_, value)| (depth, *value));
        }
        let longer_exists = hi.saturating_sub(lo) > usize::from(exact);
        if !longer_exists {
            break;
        }
        let Some(&b) = input.get(depth) else {
            if at_eof {
                break;
            }
            return NamedMatch::NeedMore;
        };
        let Some(range) = table.get(lo..hi) else {
            break;
        };
        // Names with no byte at `depth` (only the exact match) sort first.
        let below = |name: &str, inclusive: bool| match name.as_bytes().get(depth) {
            None => true,
            Some(&x) => x < b || (inclusive && x == b),
        };
        let start = range.partition_point(|(name, _)| below(name, false));
        let end = range.partition_point(|(name, _)| below(name, true));
        hi = lo + end;
        lo += start;
        if lo >= hi {
            break;
        }
        depth += 1;
    }
    match best {
        Some((len, value)) => NamedMatch::Found { len, value },
        None => NamedMatch::NoMatch,
    }
}

/// §13.2.5.84: replacements for character reference codes 0x80..=0x9F that
/// name windows-1252 characters. Indexed by `code - 0x80`; 0 means "no
/// replacement" (the code point is kept).
const C1_REPLACEMENTS: [u32; 32] = [
    0x20AC, 0, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, // 0x80-0x87
    0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0, 0x017D, 0, // 0x88-0x8F
    0, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, // 0x90-0x97
    0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0, 0x017E, 0x0178, // 0x98-0x9F
];

/// Applies the checks of the numeric character reference end state
/// (§13.2.5.84) to `code`, returning the resulting character and the parse
/// error to report, if any.
pub(super) fn resolve_numeric(code: u32) -> (char, Option<&'static str>) {
    const REPLACEMENT: char = '\u{FFFD}';
    if code == 0 {
        return (REPLACEMENT, Some("null-character-reference"));
    }
    if code > 0x10FFFF {
        return (
            REPLACEMENT,
            Some("character-reference-outside-unicode-range"),
        );
    }
    if (0xD800..=0xDFFF).contains(&code) {
        return (REPLACEMENT, Some("surrogate-character-reference"));
    }
    let as_char = |cp: u32| char::from_u32(cp).unwrap_or(REPLACEMENT);
    if super::input::is_noncharacter(code) {
        return (as_char(code), Some("noncharacter-character-reference"));
    }
    let is_control = code <= 0x1F || (0x7F..=0x9F).contains(&code);
    let is_ascii_whitespace = matches!(code, 0x09 | 0x0A | 0x0C | 0x0D | 0x20);
    if code == 0x0D || (is_control && !is_ascii_whitespace) {
        let replaced = code
            .checked_sub(0x80)
            .and_then(|i| C1_REPLACEMENTS.get(i as usize))
            .copied()
            .filter(|&r| r != 0)
            .unwrap_or(code);
        return (as_char(replaced), Some("control-character-reference"));
    }
    (as_char(code), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_match() {
        assert_eq!(
            match_named(b"notin; x", false),
            NamedMatch::Found {
                len: 6,
                value: "\u{2209}"
            }
        );
        assert_eq!(
            match_named(b"notit;", false),
            NamedMatch::Found {
                len: 3,
                value: "\u{AC}"
            }
        );
        assert_eq!(match_named(b"noti", false), NamedMatch::NeedMore);
        assert_eq!(
            match_named(b"noti", true),
            NamedMatch::Found {
                len: 3,
                value: "\u{AC}"
            }
        );
        assert_eq!(match_named(b"amp", false), NamedMatch::NeedMore);
        assert_eq!(
            match_named(b"amp;", false),
            NamedMatch::Found { len: 4, value: "&" }
        );
        assert_eq!(match_named(b"xyzzy;", false), NamedMatch::NoMatch);
        assert_eq!(match_named(b"", true), NamedMatch::NoMatch);
        assert_eq!(match_named(b"", false), NamedMatch::NeedMore);
        assert_eq!(
            match_named(b"NotEqualTilde;", true),
            NamedMatch::Found {
                len: 14,
                value: "\u{2242}\u{338}"
            }
        );
        assert_eq!(
            match_named(b"CounterClockwiseContourIntegral;", false),
            NamedMatch::Found {
                len: 32,
                value: "\u{2233}"
            }
        );
    }

    #[test]
    fn numeric_fixups() {
        assert_eq!(
            resolve_numeric(0),
            ('\u{FFFD}', Some("null-character-reference"))
        );
        assert_eq!(
            resolve_numeric(0x80),
            ('\u{20AC}', Some("control-character-reference"))
        );
        assert_eq!(
            resolve_numeric(0x81),
            ('\u{81}', Some("control-character-reference"))
        );
        assert_eq!(
            resolve_numeric(0x0D),
            ('\r', Some("control-character-reference"))
        );
        assert_eq!(resolve_numeric(0x09), ('\t', None));
        assert_eq!(
            resolve_numeric(0xD800).1,
            Some("surrogate-character-reference")
        );
        assert_eq!(
            resolve_numeric(0x110000).1,
            Some("character-reference-outside-unicode-range")
        );
        assert_eq!(
            resolve_numeric(0xFFFF),
            ('\u{FFFF}', Some("noncharacter-character-reference"))
        );
        assert_eq!(resolve_numeric(0x41), ('A', None));
    }

    #[test]
    fn table_is_sorted_and_complete() {
        assert_eq!(NAMED_ENTITIES.len(), 2231);
        assert!(
            NAMED_ENTITIES
                .windows(2)
                .all(|w| w[0].0.as_bytes() < w[1].0.as_bytes())
        );
        assert!(NAMED_ENTITIES.iter().all(|(n, v)| {
            !n.is_empty()
                && n.len() <= 32
                && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b';')
                && !v.is_empty()
        }));
    }

    const TABLE_PATH: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/tokenizer/named_entities.rs"
    );
    const JSON_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/data/entities.json");

    /// Renders `named_entities.rs` from the vendored WHATWG `entities.json`.
    fn render_table() -> String {
        use std::fmt::Write as _;
        let json = std::fs::read_to_string(JSON_PATH).expect("read entities.json");
        let map: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&json).expect("parse entities.json");
        let mut entries: Vec<(String, String)> = map
            .iter()
            .map(|(name, v)| {
                let name = name.strip_prefix('&').expect("leading &").to_string();
                let chars: String = v["codepoints"]
                    .as_array()
                    .expect("codepoints")
                    .iter()
                    .map(|cp| {
                        char::from_u32(cp.as_u64().expect("u64") as u32).expect("scalar value")
                    })
                    .collect();
                assert_eq!(Some(chars.as_str()), v["characters"].as_str());
                (name, chars)
            })
            .collect();
        entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        let mut out = String::new();
        out.push_str(
            "//! Named character references (WHATWG HTML §13.5), sorted by name bytes.\n\
             //!\n\
             //! GENERATED from `data/entities.json` by the ignored test\n\
             //! `tokenizer::char_ref::tests::regenerate_named_entity_table`\n\
             //! (`cargo test -p ferrite-html regenerate_named_entity_table -- --ignored`).\n\
             //! Do not edit by hand; `named_entity_table_is_up_to_date` checks it.\n\
             \n\
             /// `(name without the leading '&', replacement characters)`.\n\
             #[rustfmt::skip]\n",
        );
        writeln!(
            out,
            "pub(super) static NAMED_ENTITIES: [(&str, &str); {}] = [",
            entries.len()
        )
        .expect("write");
        for (name, chars) in &entries {
            let escaped: String = chars
                .chars()
                .map(|c| format!("\\u{{{:X}}}", u32::from(c)))
                .collect();
            writeln!(out, "    (\"{name}\", \"{escaped}\"),").expect("write");
        }
        out.push_str("];\n");
        out
    }

    #[test]
    fn named_entity_table_is_up_to_date() {
        let current = std::fs::read_to_string(TABLE_PATH).expect("read table");
        assert!(
            current == render_table(),
            "src/tokenizer/named_entities.rs is stale; run \
             `cargo test -p ferrite-html regenerate_named_entity_table -- --ignored`"
        );
    }

    #[test]
    #[ignore = "writes src/tokenizer/named_entities.rs; run manually after updating entities.json"]
    fn regenerate_named_entity_table() {
        std::fs::write(TABLE_PATH, render_table()).expect("write table");
    }
}
