//! `text-transform` (CSS Text 3 §2.1): full Unicode case mappings,
//! `capitalize` with titlecase mappings, and `full-width`.
//!
//! Order of operations (§2.1.2): the case transform first, then
//! `full-width`. Transforms run after white-space collapsing (Phase I), so
//! `full-width` only turns *preserved* spaces into U+3000.
//!
//! Language-sensitive mappings (Turkish dotted/dotless i, Lithuanian, ...)
//! need the content language, which layout does not know yet; the
//! language-independent mappings of the Unicode Default Case Algorithms are
//! used, including the conditional Final_Sigma rule.

use ferrite_css::values::TextTransform;

use crate::unicode::GeneralCategory;

/// State carried across characters (and across inline boundaries, since
/// words and sigma contexts span them).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CaseState {
    /// Inside a word, after its first letter or digit (`capitalize`).
    in_word: bool,
    /// The previous non-case-ignorable character was cased (Final_Sigma).
    prev_cased: bool,
}

impl CaseState {
    /// A white space character or forced break: the next letter starts a word.
    pub(crate) fn boundary(&mut self) {
        self.in_word = false;
        self.prev_cased = false;
    }
}

/// Characters that continue a word for `capitalize` even though they are
/// not letters (UAX #29 MidLetter / MidNumLet: "don't", "e.g.").
fn word_joiner(c: char) -> bool {
    matches!(
        c,
        '\'' | '\u{2019}' | '.' | ':' | '\u{00B7}' | '\u{2027}' | '\u{FE13}' | '\u{FF07}'
    )
}

/// Case_Ignorable (Unicode 3.13 D136): general category Mn, Me, Cf, Lm or
/// Sk, or Word_Break MidLetter, MidNumLet or Single_Quote (those listed
/// explicitly; WordBreakProperty.txt is not vendored).
fn case_ignorable(c: char) -> bool {
    use GeneralCategory::*;
    matches!(
        c,
        '\'' | '.'
            | ':'
            | '\u{00B7}'
            | '\u{0387}'
            | '\u{055F}'
            | '\u{05F4}'
            | '\u{2018}'
            | '\u{2019}'
            | '\u{2024}'
            | '\u{2027}'
            | '\u{FE13}'
            | '\u{FE52}'
            | '\u{FE55}'
            | '\u{FF07}'
            | '\u{FF0E}'
            | '\u{FF1A}'
    ) || (!c.is_ascii() && matches!(GeneralCategory::of(c), Mn | Me | Cf | Lm | Sk))
}

fn is_cased(c: char) -> bool {
    c.is_lowercase() || c.is_uppercase() || is_titlecase(c)
}

/// General category Lt.
fn is_titlecase(c: char) -> bool {
    !c.is_ascii() && GeneralCategory::of(c) == GeneralCategory::Lt
}

/// Titlecase mapping (UnicodeData.txt titlecase field and SpecialCasing.txt)
/// for the characters where it differs from the uppercase mapping.
fn push_titlecase(c: char, out: &mut String) {
    let s: &str = match c {
        '\u{01C4}'..='\u{01C6}' => "\u{01C5}",
        '\u{01C7}'..='\u{01C9}' => "\u{01C8}",
        '\u{01CA}'..='\u{01CC}' => "\u{01CB}",
        '\u{01F1}'..='\u{01F3}' => "\u{01F2}",
        'ß' => "Ss",
        '\u{FB00}' => "Ff",
        '\u{FB01}' => "Fi",
        '\u{FB02}' => "Fl",
        '\u{FB03}' => "Ffi",
        '\u{FB04}' => "Ffl",
        '\u{FB05}' | '\u{FB06}' => "St",
        '\u{0587}' => "\u{0535}\u{0582}",
        '\u{FB13}' => "\u{0544}\u{0576}",
        '\u{FB14}' => "\u{0544}\u{0565}",
        '\u{FB15}' => "\u{0544}\u{056B}",
        '\u{FB16}' => "\u{054E}\u{0576}",
        '\u{FB17}' => "\u{0544}\u{056D}",
        '\u{0149}' => "\u{02BC}N",
        _ => {
            if is_titlecase(c) {
                out.push(c);
            } else {
                out.extend(c.to_uppercase());
            }
            return;
        }
    };
    out.push_str(s);
}

/// Full-width mapping (§2.1 `full-width`): ASCII graphic characters to the
/// Halfwidth and Fullwidth Forms block, preserved U+0020 to U+3000, and the
/// Latin-1 symbols that have full-width forms.
fn full_width(c: char) -> char {
    match c {
        '\u{21}'..='\u{7E}' => char::from_u32(c as u32 + 0xFEE0).unwrap_or(c),
        ' ' => '\u{3000}',
        '\u{A2}' => '\u{FFE0}',
        '\u{A3}' => '\u{FFE1}',
        '\u{AC}' => '\u{FFE2}',
        '\u{AF}' => '\u{FFE3}',
        '\u{A6}' => '\u{FFE4}',
        '\u{A5}' => '\u{FFE5}',
        '\u{20A9}' => '\u{FFE6}',
        _ => c,
    }
}

/// Append `c` transformed by `tt` to `out`. `next` is the following source
/// character, if known (Final_Sigma). Returns false when the output has a
/// different UTF-8 length than `c` (offsets inside it do not map 1:1).
pub(crate) fn push_transformed(
    c: char,
    next: Option<char>,
    tt: TextTransform,
    st: &mut CaseState,
    out: &mut String,
) -> bool {
    let before = out.len();
    match tt {
        TextTransform::None => out.push(c),
        TextTransform::Uppercase => out.extend(c.to_uppercase()),
        TextTransform::Lowercase => {
            if c == '\u{03A3}' {
                // Final_Sigma (Unicode 3.13): preceded by a cased letter and
                // not followed by one.
                let followed = next.is_some_and(is_cased);
                if st.prev_cased && !followed {
                    out.push('\u{03C2}');
                } else {
                    out.push('\u{03C3}');
                }
            } else {
                out.extend(c.to_lowercase());
            }
        }
        TextTransform::Capitalize => {
            if !st.in_word && c.is_alphabetic() {
                push_titlecase(c, out);
            } else {
                out.push(c);
            }
        }
        TextTransform::FullWidth => out.push(full_width(c)),
    }
    st.observe(c);
    out.len() - before == c.len_utf8()
}

impl CaseState {
    /// Update the word and case state after character `c`.
    pub(crate) fn observe(&mut self, c: char) {
        if c.is_alphanumeric() {
            self.in_word = true;
        } else if !word_joiner(c) && !case_ignorable(c) {
            // Punctuation, symbols and spaces end a word (UAX #29-like).
            self.in_word = false;
        }
        if !case_ignorable(c) {
            self.prev_cased = is_cased(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str, tt: TextTransform) -> String {
        let mut st = CaseState::default();
        let mut out = String::new();
        let chars: Vec<char> = s.chars().collect();
        for (i, &c) in chars.iter().enumerate() {
            if c == ' ' {
                st.boundary();
                out.push(c);
                continue;
            }
            push_transformed(c, chars.get(i + 1).copied(), tt, &mut st, &mut out);
        }
        out
    }

    #[test]
    fn case_mappings() {
        assert_eq!(t("straße", TextTransform::Uppercase), "STRASSE");
        assert_eq!(t("ΟΔΟΣ ΣΑ", TextTransform::Lowercase), "οδος σα");
        assert_eq!(
            t(
                "hello (world) don't 3rd-place ǆungla",
                TextTransform::Capitalize
            ),
            "Hello (World) Don't 3rd-Place ǅungla"
        );
        assert_eq!(t("ﬁne", TextTransform::Capitalize), "Fine");
        assert_eq!(t("a1!", TextTransform::FullWidth), "ａ１！");
    }
}
