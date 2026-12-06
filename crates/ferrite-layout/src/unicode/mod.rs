//! Unicode character properties that the dependency set does not provide:
//! the General_Category of every code point (UAX #44 §5.7.1), from the
//! Unicode Character Database.
//!
//! Data: `data/UnicodeData.txt` of **Unicode 18.0.0** (vendored with its
//! license, `data/UNICODE-LICENSE.txt`; see `data/SOURCES.txt`). The
//! table in [`general_category`](self::general_category) is generated from
//! it by the ignored test `regenerate_general_category_table`:
//!
//! ```sh
//! cargo test -p ferrite-layout --lib regenerate_general_category_table -- --ignored
//! ```
//!
//! and `general_category_table_is_up_to_date` checks that it matches the
//! data file. Lookups are a binary search over 4,202 runs (16 KiB), with a
//! table for ASCII.
//!
//! Users: `::first-letter` (CSS Pseudo 4 §2.2.1: letters, numbers and
//! symbols, punctuation and typographic spaces around them).

mod general_category;

/// The General_Category property value (UAX #44 Table 12), in the order of
/// that table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(crate) enum GeneralCategory {
    /// Uppercase_Letter.
    Lu,
    /// Lowercase_Letter.
    Ll,
    /// Titlecase_Letter.
    Lt,
    /// Modifier_Letter.
    Lm,
    /// Other_Letter.
    Lo,
    /// Nonspacing_Mark.
    Mn,
    /// Spacing_Mark.
    Mc,
    /// Enclosing_Mark.
    Me,
    /// Decimal_Number.
    Nd,
    /// Letter_Number.
    Nl,
    /// Other_Number.
    No,
    /// Connector_Punctuation.
    Pc,
    /// Dash_Punctuation.
    Pd,
    /// Open_Punctuation.
    Ps,
    /// Close_Punctuation.
    Pe,
    /// Initial_Punctuation.
    Pi,
    /// Final_Punctuation.
    Pf,
    /// Other_Punctuation.
    Po,
    /// Math_Symbol.
    Sm,
    /// Currency_Symbol.
    Sc,
    /// Modifier_Symbol.
    Sk,
    /// Other_Symbol.
    So,
    /// Space_Separator.
    Zs,
    /// Line_Separator.
    Zl,
    /// Paragraph_Separator.
    Zp,
    /// Control.
    Cc,
    /// Format.
    Cf,
    /// Surrogate.
    Cs,
    /// Private_Use.
    Co,
    /// Unassigned.
    Cn,
}

impl GeneralCategory {
    /// Every value, indexed by its discriminant.
    const ALL: [GeneralCategory; 30] = {
        use GeneralCategory::*;
        [
            Lu, Ll, Lt, Lm, Lo, Mn, Mc, Me, Nd, Nl, No, Pc, Pd, Ps, Pe, Pi, Pf, Po, Sm, Sc, Sk, So,
            Zs, Zl, Zp, Cc, Cf, Cs, Co, Cn,
        ]
    };

    /// The value with discriminant `v` (`Cn` when out of range).
    const fn from_u8(v: u8) -> Self {
        if (v as usize) < Self::ALL.len() {
            Self::ALL[v as usize]
        } else {
            GeneralCategory::Cn
        }
    }

    /// The category of `c`.
    pub(crate) fn of(c: char) -> Self {
        let cp = c as u32;
        if let Some(&g) = ASCII.get(cp as usize) {
            return g;
        }
        let runs = &general_category::RUNS;
        let i = runs.partition_point(|&r| r >> 5 <= cp);
        i.checked_sub(1)
            .and_then(|i| runs.get(i))
            .map_or(GeneralCategory::Cn, |&r| Self::from_u8((r & 31) as u8))
    }

    /// `L*`: a letter.
    pub(crate) fn is_letter(self) -> bool {
        use GeneralCategory::*;
        matches!(self, Lu | Ll | Lt | Lm | Lo)
    }

    /// `N*`: a number.
    pub(crate) fn is_number(self) -> bool {
        use GeneralCategory::*;
        matches!(self, Nd | Nl | No)
    }

    /// `P*`: punctuation.
    pub(crate) fn is_punctuation(self) -> bool {
        use GeneralCategory::*;
        matches!(self, Pc | Pd | Ps | Pe | Pi | Pf | Po)
    }

    /// `S*`: a symbol.
    pub(crate) fn is_symbol(self) -> bool {
        use GeneralCategory::*;
        matches!(self, Sm | Sc | Sk | So)
    }
}

/// The run (`start << 5 | category`) as a const fn for the generated
/// table.
const fn run(start: u32, g: GeneralCategory) -> u32 {
    (start << 5) | g as u32
}

/// The categories of ASCII, from the run table at compile time.
static ASCII: [GeneralCategory; 128] = {
    let runs = &general_category::RUNS;
    let mut out = [GeneralCategory::Cn; 128];
    let mut i = 0;
    while i < runs.len() {
        let start = runs[i] >> 5;
        let end = if i + 1 < runs.len() {
            runs[i + 1] >> 5
        } else {
            0x11_0000
        };
        let g = GeneralCategory::from_u8((runs[i] & 31) as u8);
        let mut c = start;
        while c < end && c < 128 {
            out[c as usize] = g;
            c += 1;
        }
        if end >= 128 {
            break;
        }
        i += 1;
    }
    out
};

#[cfg(test)]
mod tests {
    use super::GeneralCategory as G;

    fn data_path() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("data/UnicodeData.txt")
    }

    /// Parse UnicodeData.txt (UAX #44 §4.2.3: `<..., First>`/`<..., Last>`
    /// lines give ranges; unlisted code points are `Cn`) into runs.
    fn runs_from_data(data: &str) -> Vec<(u32, &str)> {
        let mut cats: Vec<&str> = vec!["Cn"; 0x11_0000];
        let mut first: Option<u32> = None;
        for line in data.lines() {
            let f: Vec<&str> = line.split(';').collect();
            let (Some(cp), Some(name), Some(gc)) = (f.first(), f.get(1), f.get(2)) else {
                continue;
            };
            let cp = u32::from_str_radix(cp, 16).expect("code point");
            if name.ends_with(", First>") {
                first = Some(cp);
                continue;
            }
            let lo = if name.ends_with(", Last>") {
                first.take().expect("range start")
            } else {
                cp
            };
            for c in lo..=cp {
                cats[c as usize] = gc;
            }
        }
        let mut runs: Vec<(u32, &str)> = Vec::new();
        for (cp, &g) in cats.iter().enumerate() {
            if runs.last().is_none_or(|r| r.1 != g) {
                runs.push((cp as u32, g));
            }
        }
        runs
    }

    fn render(runs: &[(u32, &str)]) -> String {
        let mut s = String::new();
        s.push_str(
            "//! General_Category runs of Unicode 18.0.0 (UAX #44 §5.7.1).\n\
             //!\n\
             //! GENERATED from `data/UnicodeData.txt` by the ignored test\n\
             //! `unicode::tests::regenerate_general_category_table`\n\
             //! (`cargo test -p ferrite-layout --lib regenerate_general_category_table -- --ignored`).\n\
             //! Do not edit by hand; `general_category_table_is_up_to_date` checks it.\n\
             //! Derived from the Unicode Character Database: Unicode License v3,\n\
             //! see `data/UNICODE-LICENSE.txt`.\n\n\
             use super::GeneralCategory::*;\n\
             use super::run;\n\n\
             /// `run(first code point, category)`, sorted; a run lasts until the\n\
             /// next one starts (the last one to U+10FFFF).\n\
             #[rustfmt::skip]\n",
        );
        s.push_str(&format!(
            "pub(super) static RUNS: [u32; {}] = [\n",
            runs.len()
        ));
        for chunk in runs.chunks(4) {
            s.push_str("   ");
            for (cp, g) in chunk {
                s.push_str(&format!(" run(0x{cp:05X}, {g}),"));
            }
            s.push('\n');
        }
        s.push_str("];\n");
        s
    }

    fn table_path() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/unicode/general_category.rs")
    }

    #[test]
    #[ignore = "writes src/unicode/general_category.rs"]
    fn regenerate_general_category_table() {
        let data = std::fs::read_to_string(data_path()).expect("UnicodeData.txt");
        let out = render(&runs_from_data(&data));
        std::fs::write(table_path(), out).expect("write table");
    }

    #[test]
    fn general_category_table_is_up_to_date() {
        let data = std::fs::read_to_string(data_path()).expect("UnicodeData.txt");
        let want = render(&runs_from_data(&data));
        let have = std::fs::read_to_string(table_path()).expect("table");
        assert!(
            want == have,
            "src/unicode/general_category.rs is stale: run the ignored test \
             regenerate_general_category_table"
        );
    }

    #[test]
    fn every_code_point_matches_the_data() {
        let data = std::fs::read_to_string(data_path()).expect("UnicodeData.txt");
        let runs = runs_from_data(&data);
        for (i, &(start, g)) in runs.iter().enumerate() {
            let end = runs.get(i + 1).map_or(0x11_0000, |r| r.0);
            for cp in [start, end - 1, start + (end - start) / 2] {
                if let Some(c) = char::from_u32(cp) {
                    assert_eq!(format!("{:?}", G::of(c)), g, "U+{cp:04X}");
                }
            }
        }
    }

    #[test]
    fn spot_checks() {
        assert_eq!(G::of('A'), G::Lu);
        assert_eq!(G::of('a'), G::Ll);
        assert_eq!(G::of('5'), G::Nd);
        assert_eq!(G::of(' '), G::Zs);
        assert_eq!(G::of('('), G::Ps);
        assert_eq!(G::of(')'), G::Pe);
        assert_eq!(G::of('-'), G::Pd);
        assert_eq!(G::of('_'), G::Pc);
        assert_eq!(G::of('$'), G::Sc);
        assert_eq!(G::of('\u{AB}'), G::Pi);
        assert_eq!(G::of('\u{BB}'), G::Pf);
        assert_eq!(G::of('\u{301}'), G::Mn);
        assert_eq!(G::of('\u{3000}'), G::Zs);
        assert_eq!(G::of('\u{4E00}'), G::Lo);
        assert_eq!(G::of('\u{FF65}'), G::Po);
        assert_eq!(G::of('\u{E000}'), G::Co);
        assert_eq!(G::of('\u{10FFFF}'), G::Cn);
        assert_eq!(G::of('\u{1F600}'), G::So);
    }
}
