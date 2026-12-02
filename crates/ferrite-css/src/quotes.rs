//! `quotes: auto` (CSS Generated Content 3 §4.1): typographic quotation
//! marks for the content language of an element.
//!
//! The marks are the CLDR `delimiters` of each locale
//! (`quotationStart`/`quotationEnd` for the outer level,
//! `alternateQuotationStart`/`alternateQuotationEnd` for nested quotes),
//! as browsers use them, for the most common languages plus regional
//! variants that differ from their language. Anything else (and untagged
//! content) gets the English marks.
//!
//! The content language is the element's `lang`/`xml:lang`
//! ([`crate::matching::element_language`], HTML §3.2.6.2).

/// One locale's marks: outer open/close, then nested open/close.
type Marks = [(&'static str, &'static str); 2];

const EN: Marks = [("\u{201c}", "\u{201d}"), ("\u{2018}", "\u{2019}")];
/// „ “ ‚ ‘
const LOW9_DE: Marks = [("\u{201e}", "\u{201c}"), ("\u{201a}", "\u{2018}")];
/// « » “ ”
const GUILLEMETS_EN: Marks = [("\u{ab}", "\u{bb}"), ("\u{201c}", "\u{201d}")];
/// « » „ “
const GUILLEMETS_LOW9: Marks = [("\u{ab}", "\u{bb}"), ("\u{201e}", "\u{201c}")];
/// « » ‹ ›
const GUILLEMETS_SINGLE: Marks = [("\u{ab}", "\u{bb}"), ("\u{2039}", "\u{203a}")];
/// „ ” « »
const LOW9_GUILLEMETS: Marks = [("\u{201e}", "\u{201d}"), ("\u{ab}", "\u{bb}")];
/// ” ” ’ ’
const RIGHT_RIGHT: Marks = [("\u{201d}", "\u{201d}"), ("\u{2019}", "\u{2019}")];
/// 「 」 『 』
const CORNER: Marks = [("\u{300c}", "\u{300d}"), ("\u{300e}", "\u{300f}")];

/// Full tags (lower-case, `-` separated) whose marks differ from their
/// language's.
const REGIONAL: &[(&str, Marks)] = &[
    ("de-ch", GUILLEMETS_SINGLE),
    ("de-li", GUILLEMETS_SINGLE),
    ("fr-ch", GUILLEMETS_SINGLE),
    ("it-ch", GUILLEMETS_SINGLE),
    ("pt-pt", GUILLEMETS_EN),
    ("pt-ao", GUILLEMETS_EN),
    ("pt-mz", GUILLEMETS_EN),
    ("zh-hant", CORNER),
    ("zh-tw", CORNER),
    ("zh-hk", CORNER),
    ("zh-mo", CORNER),
];

/// Primary language subtags, sorted for binary search.
const LANGUAGES: &[(&str, Marks)] = &[
    ("af", EN),
    ("am", GUILLEMETS_SINGLE),
    ("ar", [("\u{201d}", "\u{201c}"), ("\u{2019}", "\u{2018}")]),
    ("be", GUILLEMETS_LOW9),
    ("bg", LOW9_DE),
    ("bn", EN),
    ("bs", [("\u{201e}", "\u{201c}"), ("\u{2018}", "\u{2019}")]),
    ("ca", GUILLEMETS_EN),
    ("cs", LOW9_DE),
    ("cy", EN),
    ("da", EN),
    ("de", LOW9_DE),
    ("el", GUILLEMETS_EN),
    ("en", EN),
    ("es", GUILLEMETS_EN),
    ("et", LOW9_DE),
    ("fa", GUILLEMETS_SINGLE),
    ("fi", RIGHT_RIGHT),
    ("fil", EN),
    ("fr", [("\u{ab}", "\u{bb}"), ("\u{ab}", "\u{bb}")]),
    ("ga", EN),
    ("gu", EN),
    ("he", RIGHT_RIGHT),
    ("hi", EN),
    ("hr", LOW9_DE),
    ("hu", [("\u{201e}", "\u{201d}"), ("\u{bb}", "\u{ab}")]),
    ("hy", [("\u{ab}", "\u{bb}"), ("\u{ab}", "\u{bb}")]),
    ("id", EN),
    ("is", LOW9_DE),
    ("it", GUILLEMETS_EN),
    ("ja", CORNER),
    ("ka", [("\u{201e}", "\u{201c}"), ("\u{ab}", "\u{bb}")]),
    ("kk", GUILLEMETS_EN),
    ("km", EN),
    ("kn", EN),
    ("ko", EN),
    ("ky", GUILLEMETS_LOW9),
    ("lo", EN),
    ("lt", [("\u{201e}", "\u{201c}"), ("\u{201e}", "\u{201c}")]),
    ("lv", [("\u{201c}", "\u{201d}"), ("\u{201e}", "\u{201c}")]),
    ("mk", LOW9_DE),
    ("ml", EN),
    ("mn", EN),
    ("mr", EN),
    ("ms", EN),
    ("my", EN),
    ("nb", [("\u{ab}", "\u{bb}"), ("\u{2018}", "\u{2019}")]),
    ("ne", EN),
    ("nl", [("\u{2018}", "\u{2019}"), ("\u{201c}", "\u{201d}")]),
    ("nn", [("\u{ab}", "\u{bb}"), ("\u{2018}", "\u{2019}")]),
    ("no", [("\u{ab}", "\u{bb}"), ("\u{2018}", "\u{2019}")]),
    ("pa", EN),
    ("pl", LOW9_GUILLEMETS),
    ("pt", EN),
    ("ro", LOW9_GUILLEMETS),
    ("ru", GUILLEMETS_LOW9),
    ("si", EN),
    ("sk", LOW9_DE),
    ("sl", LOW9_DE),
    ("sq", GUILLEMETS_EN),
    ("sr", [("\u{201e}", "\u{201c}"), ("\u{2018}", "\u{2018}")]),
    ("sv", RIGHT_RIGHT),
    ("sw", EN),
    ("ta", EN),
    ("te", EN),
    ("th", EN),
    ("tl", EN),
    ("tr", EN),
    ("uk", GUILLEMETS_LOW9),
    ("ur", [("\u{201d}", "\u{201c}"), ("\u{2019}", "\u{2018}")]),
    ("uz", [("\u{201c}", "\u{201d}"), ("\u{2019}", "\u{2018}")]),
    ("vi", EN),
    ("zh", EN),
    ("zu", EN),
];

/// The `quotes: auto` marks for a BCP 47 language tag (`""` for unknown
/// or untagged content): `[outer, nested]`, each `(open, close)`.
pub fn auto_quotes(lang: &str) -> [(&'static str, &'static str); 2] {
    // Tags are short; anything long is not a real tag.
    if lang.is_empty() || lang.len() > 64 {
        return EN;
    }
    let tag: String = lang
        .chars()
        .map(|c| {
            if c == '_' {
                '-'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    let mut subtags = tag.split('-');
    let primary = subtags.next().unwrap_or("");
    // Regional variants: `zh-Hant-TW`, `pt-PT`, `de-CH-1996`, ...
    for sub in subtags {
        let key = format!("{primary}-{sub}");
        if let Some((_, m)) = REGIONAL.iter().find(|(t, _)| *t == key) {
            return *m;
        }
    }
    LANGUAGES
        .binary_search_by(|(l, _)| (*l).cmp(primary))
        .ok()
        .and_then(|i| LANGUAGES.get(i))
        .map_or(EN, |(_, m)| *m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_and_large_enough() {
        assert!(LANGUAGES.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(LANGUAGES.len() >= 30);
    }

    #[test]
    fn languages_and_variants() {
        assert_eq!(auto_quotes("en-US"), EN);
        assert_eq!(auto_quotes(""), EN);
        assert_eq!(auto_quotes("x-klingon"), EN);
        assert_eq!(auto_quotes("de"), [("„", "“"), ("‚", "‘")]);
        assert_eq!(auto_quotes("DE-ch"), [("«", "»"), ("‹", "›")]);
        assert_eq!(auto_quotes("fr-FR")[0], ("«", "»"));
        assert_eq!(auto_quotes("ja")[1], ("『", "』"));
        assert_eq!(auto_quotes("zh-CN")[0], ("“", "”"));
        assert_eq!(auto_quotes("zh-Hant-TW")[0], ("「", "」"));
        assert_eq!(auto_quotes("zh_TW")[0], ("「", "」"));
        assert_eq!(auto_quotes("pt-BR")[0], ("“", "”"));
        assert_eq!(auto_quotes("pt-PT")[0], ("«", "»"));
        assert_eq!(auto_quotes("ru")[1], ("„", "“"));
        assert_eq!(auto_quotes("pl")[0], ("„", "”"));
        assert_eq!(auto_quotes("sv")[0], ("”", "”"));
        assert_eq!(auto_quotes(&"a".repeat(100_000)), EN);
    }
}
