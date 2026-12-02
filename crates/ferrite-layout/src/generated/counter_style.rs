//! Predefined counter styles (CSS Counter Styles 3 §6 "Simple Predefined
//! Counter Styles" and §7.1 "Complex Predefined Counter Styles").
//!
//! [`representation`] generates a counter representation (§3.1 counter
//! systems, §3.3 range, §3.4 pad, §3.2 negative, falling back to `decimal`
//! outside the range, §1.1 "generate a counter representation"); [`marker`]
//! adds the style's prefix and suffix for `::marker` boxes (CSS Lists 3
//! §3.2). `counter()`/`counters()` in `content` use the representation
//! without prefix/suffix (CSS Lists 3 §4.8).
//!
//! Styles are identified by [`ListStyleType`]; the predefined styles that
//! the computed-value enum does not name arrive as `ListStyleType::Other`
//! and are looked up by name here. Unknown names (and author
//! `@counter-style` rules, which the style system does not expose yet) are
//! reported to `ferrite://compat` and fall back to `decimal`, as CSS Lists 3
//! §3.2 requires for styles that do not exist.

use ferrite_css::values::ListStyleType;
use ferrite_gfx::compat::{self, CompatArea};

/// Counter values are clamped to this magnitude (CSS Lists 3 §4.1 leaves
/// overflow UA-defined; browsers clamp to the i32 range).
pub(crate) const MAX_COUNTER: i64 = i32::MAX as i64;

/// A counter system (CSS Counter Styles 3 §3.1).
#[derive(Clone, Copy)]
enum System {
    Cyclic(&'static [&'static str]),
    Numeric(&'static [&'static str]),
    Alphabetic(&'static [&'static str]),
    Additive(&'static [(i64, &'static str)]),
    /// Chinese/Japanese informal styles (§7.1.2–7.1.3).
    CjkInformal(Cjk),
}

#[derive(Clone, Copy)]
enum Cjk {
    Japanese,
    SimpChinese,
    TradChinese,
}

#[derive(Clone, Copy)]
struct Def {
    system: System,
    prefix: &'static str,
    suffix: &'static str,
    /// Inclusive range; outside it the `decimal` fallback is used.
    range: (i64, i64),
    /// `pad` descriptor: minimum length and the pad symbol.
    pad: (usize, &'static str),
    negative: &'static str,
}

const DOT: &str = ". ";
const IDEO: &str = "\u{3001}";
const ALL: (i64, i64) = (i64::MIN, i64::MAX);
const POSITIVE: (i64, i64) = (1, i64::MAX);

const fn def(system: System, suffix: &'static str, range: (i64, i64)) -> Def {
    Def {
        system,
        prefix: "",
        suffix,
        range,
        pad: (0, ""),
        negative: "-",
    }
}

macro_rules! digits {
    ($s:expr) => {{
        const D: [&str; 10] = $s;
        &D
    }};
}

const DECIMAL: &[&str] = digits!(["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"]);
const ARABIC_INDIC: &[&str] = digits!(["٠", "١", "٢", "٣", "٤", "٥", "٦", "٧", "٨", "٩"]);
const PERSIAN: &[&str] = digits!(["۰", "۱", "۲", "۳", "۴", "۵", "۶", "۷", "۸", "۹"]);
const DEVANAGARI: &[&str] = digits!(["०", "१", "२", "३", "४", "५", "६", "७", "८", "९"]);
const BENGALI: &[&str] = digits!(["০", "১", "২", "৩", "৪", "৫", "৬", "৭", "৮", "৯"]);
const GURMUKHI: &[&str] = digits!(["੦", "੧", "੨", "੩", "੪", "੫", "੬", "੭", "੮", "੯"]);
const GUJARATI: &[&str] = digits!(["૦", "૧", "૨", "૩", "૪", "૫", "૬", "૭", "૮", "૯"]);
const ORIYA: &[&str] = digits!(["୦", "୧", "୨", "୩", "୪", "୫", "୬", "୭", "୮", "୯"]);
const TAMIL: &[&str] = digits!(["௦", "௧", "௨", "௩", "௪", "௫", "௬", "௭", "௮", "௯"]);
const TELUGU: &[&str] = digits!(["౦", "౧", "౨", "౩", "౪", "౫", "౬", "౭", "౮", "౯"]);
const KANNADA: &[&str] = digits!(["೦", "೧", "೨", "೩", "೪", "೫", "೬", "೭", "೮", "೯"]);
const MALAYALAM: &[&str] = digits!(["൦", "൧", "൨", "൩", "൪", "൫", "൬", "൭", "൮", "൯"]);
const THAI: &[&str] = digits!(["๐", "๑", "๒", "๓", "๔", "๕", "๖", "๗", "๘", "๙"]);
const LAO: &[&str] = digits!(["໐", "໑", "໒", "໓", "໔", "໕", "໖", "໗", "໘", "໙"]);
const MYANMAR: &[&str] = digits!(["၀", "၁", "၂", "၃", "၄", "၅", "၆", "၇", "၈", "၉"]);
const KHMER: &[&str] = digits!(["០", "១", "២", "៣", "៤", "៥", "៦", "៧", "៨", "៩"]);
const MONGOLIAN: &[&str] = digits!(["᠐", "᠑", "᠒", "᠓", "᠔", "᠕", "᠖", "᠗", "᠘", "᠙"]);
const TIBETAN: &[&str] = digits!(["༠", "༡", "༢", "༣", "༤", "༥", "༦", "༧", "༨", "༩"]);
const CJK_DECIMAL: &[&str] = digits!(["〇", "一", "二", "三", "四", "五", "六", "七", "八", "九"]);

const LOWER_LATIN: &[&str] = &[
    "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s",
    "t", "u", "v", "w", "x", "y", "z",
];
const UPPER_LATIN: &[&str] = &[
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S",
    "T", "U", "V", "W", "X", "Y", "Z",
];
const LOWER_GREEK: &[&str] = &[
    "α", "β", "γ", "δ", "ε", "ζ", "η", "θ", "ι", "κ", "λ", "μ", "ν", "ξ", "ο", "π", "ρ", "σ", "τ",
    "υ", "φ", "χ", "ψ", "ω",
];
const HIRAGANA: &[&str] = &[
    "あ", "い", "う", "え", "お", "か", "き", "く", "け", "こ", "さ", "し", "す", "せ", "そ", "た",
    "ち", "つ", "て", "と", "な", "に", "ぬ", "ね", "の", "は", "ひ", "ふ", "へ", "ほ", "ま", "み",
    "む", "め", "も", "や", "ゆ", "よ", "ら", "り", "る", "れ", "ろ", "わ", "を", "ん",
];
const HIRAGANA_IROHA: &[&str] = &[
    "い", "ろ", "は", "に", "ほ", "へ", "と", "ち", "り", "ぬ", "る", "を", "わ", "か", "よ", "た",
    "れ", "そ", "つ", "ね", "な", "ら", "む", "う", "ゐ", "の", "お", "く", "や", "ま", "け", "ふ",
    "こ", "え", "て", "あ", "さ", "き", "ゆ", "め", "み", "し", "ゑ", "ひ", "も", "せ", "す",
];
const KATAKANA: &[&str] = &[
    "ア", "イ", "ウ", "エ", "オ", "カ", "キ", "ク", "ケ", "コ", "サ", "シ", "ス", "セ", "ソ", "タ",
    "チ", "ツ", "テ", "ト", "ナ", "ニ", "ヌ", "ネ", "ノ", "ハ", "ヒ", "フ", "ヘ", "ホ", "マ", "ミ",
    "ム", "メ", "モ", "ヤ", "ユ", "ヨ", "ラ", "リ", "ル", "レ", "ロ", "ワ", "ヲ", "ン",
];
const KATAKANA_IROHA: &[&str] = &[
    "イ", "ロ", "ハ", "ニ", "ホ", "ヘ", "ト", "チ", "リ", "ヌ", "ル", "ヲ", "ワ", "カ", "ヨ", "タ",
    "レ", "ソ", "ツ", "ネ", "ナ", "ラ", "ム", "ウ", "ヰ", "ノ", "オ", "ク", "ヤ", "マ", "ケ", "フ",
    "コ", "エ", "テ", "ア", "サ", "キ", "ユ", "メ", "ミ", "シ", "ヱ", "ヒ", "モ", "セ", "ス",
];
const EARTHLY_BRANCH: &[&str] = &[
    "子", "丑", "寅", "卯", "辰", "巳", "午", "未", "申", "酉", "戌", "亥",
];
const HEAVENLY_STEM: &[&str] = &["甲", "乙", "丙", "丁", "戊", "己", "庚", "辛", "壬", "癸"];

const UPPER_ROMAN: &[(i64, &str)] = &[
    (1000, "M"),
    (900, "CM"),
    (500, "D"),
    (400, "CD"),
    (100, "C"),
    (90, "XC"),
    (50, "L"),
    (40, "XL"),
    (10, "X"),
    (9, "IX"),
    (5, "V"),
    (4, "IV"),
    (1, "I"),
];
const LOWER_ROMAN: &[(i64, &str)] = &[
    (1000, "m"),
    (900, "cm"),
    (500, "d"),
    (400, "cd"),
    (100, "c"),
    (90, "xc"),
    (50, "l"),
    (40, "xl"),
    (10, "x"),
    (9, "ix"),
    (5, "v"),
    (4, "iv"),
    (1, "i"),
];
const UPPER_ARMENIAN: &[(i64, &str)] = &[
    (9000, "Ք"),
    (8000, "Փ"),
    (7000, "Ւ"),
    (6000, "Ց"),
    (5000, "Ր"),
    (4000, "Տ"),
    (3000, "Վ"),
    (2000, "Ս"),
    (1000, "Ռ"),
    (900, "Ջ"),
    (800, "Պ"),
    (700, "Չ"),
    (600, "Ո"),
    (500, "Շ"),
    (400, "Ն"),
    (300, "Յ"),
    (200, "Մ"),
    (100, "Ճ"),
    (90, "Ղ"),
    (80, "Ձ"),
    (70, "Հ"),
    (60, "Կ"),
    (50, "Ծ"),
    (40, "Խ"),
    (30, "Լ"),
    (20, "Ի"),
    (10, "Ժ"),
    (9, "Թ"),
    (8, "Ը"),
    (7, "Է"),
    (6, "Զ"),
    (5, "Ե"),
    (4, "Դ"),
    (3, "Գ"),
    (2, "Բ"),
    (1, "Ա"),
];
const LOWER_ARMENIAN: &[(i64, &str)] = &[
    (9000, "ք"),
    (8000, "փ"),
    (7000, "ւ"),
    (6000, "ց"),
    (5000, "ր"),
    (4000, "տ"),
    (3000, "վ"),
    (2000, "ս"),
    (1000, "ռ"),
    (900, "ջ"),
    (800, "պ"),
    (700, "չ"),
    (600, "ո"),
    (500, "շ"),
    (400, "ն"),
    (300, "յ"),
    (200, "մ"),
    (100, "ճ"),
    (90, "ղ"),
    (80, "ձ"),
    (70, "հ"),
    (60, "կ"),
    (50, "ծ"),
    (40, "խ"),
    (30, "լ"),
    (20, "ի"),
    (10, "ժ"),
    (9, "թ"),
    (8, "ը"),
    (7, "է"),
    (6, "զ"),
    (5, "ե"),
    (4, "դ"),
    (3, "գ"),
    (2, "բ"),
    (1, "ա"),
];
const GEORGIAN: &[(i64, &str)] = &[
    (10000, "ჵ"),
    (9000, "ჰ"),
    (8000, "ჯ"),
    (7000, "ჴ"),
    (6000, "ხ"),
    (5000, "ჭ"),
    (4000, "წ"),
    (3000, "ძ"),
    (2000, "ც"),
    (1000, "ჩ"),
    (900, "შ"),
    (800, "ყ"),
    (700, "ღ"),
    (600, "ქ"),
    (500, "ფ"),
    (400, "ჳ"),
    (300, "ტ"),
    (200, "ს"),
    (100, "რ"),
    (90, "ჟ"),
    (80, "პ"),
    (70, "ო"),
    (60, "ჲ"),
    (50, "ნ"),
    (40, "მ"),
    (30, "ლ"),
    (20, "კ"),
    (10, "ი"),
    (9, "თ"),
    (8, "ჱ"),
    (7, "ზ"),
    (6, "ვ"),
    (5, "ე"),
    (4, "დ"),
    (3, "გ"),
    (2, "ბ"),
    (1, "ა"),
];
const HEBREW: &[(i64, &str)] = &[
    (10000, "י׳"),
    (9000, "ט׳"),
    (8000, "ח׳"),
    (7000, "ז׳"),
    (6000, "ו׳"),
    (5000, "ה׳"),
    (4000, "ד׳"),
    (3000, "ג׳"),
    (2000, "ב׳"),
    (1000, "א׳"),
    (400, "ת"),
    (300, "ש"),
    (200, "ר"),
    (100, "ק"),
    (90, "צ"),
    (80, "פ"),
    (70, "ע"),
    (60, "ס"),
    (50, "נ"),
    (40, "מ"),
    (30, "ל"),
    (20, "כ"),
    (19, "יט"),
    (18, "יח"),
    (17, "יז"),
    (16, "טז"),
    (15, "טו"),
    (10, "י"),
    (9, "ט"),
    (8, "ח"),
    (7, "ז"),
    (6, "ו"),
    (5, "ה"),
    (4, "ד"),
    (3, "ג"),
    (2, "ב"),
    (1, "א"),
];

const DECIMAL_DEF: Def = def(System::Numeric(DECIMAL), DOT, ALL);

/// A predefined style by name (case-insensitive, CSS Counter Styles 3 §6).
fn by_name(name: &str) -> Option<Def> {
    let n = name.to_ascii_lowercase();
    let numeric = |d| def(System::Numeric(d), DOT, ALL);
    Some(match n.as_str() {
        "decimal" => DECIMAL_DEF,
        "decimal-leading-zero" => Def {
            pad: (2, "0"),
            ..DECIMAL_DEF
        },
        "arabic-indic" => numeric(ARABIC_INDIC),
        "persian" => numeric(PERSIAN),
        "devanagari" => numeric(DEVANAGARI),
        "bengali" => numeric(BENGALI),
        "gurmukhi" => numeric(GURMUKHI),
        "gujarati" => numeric(GUJARATI),
        "oriya" => numeric(ORIYA),
        "tamil" => numeric(TAMIL),
        "telugu" => numeric(TELUGU),
        "kannada" => numeric(KANNADA),
        "malayalam" => numeric(MALAYALAM),
        "thai" => numeric(THAI),
        "lao" => numeric(LAO),
        "myanmar" => numeric(MYANMAR),
        "khmer" | "cambodian" => numeric(KHMER),
        "mongolian" => numeric(MONGOLIAN),
        "tibetan" => numeric(TIBETAN),
        "cjk-decimal" => def(System::Numeric(CJK_DECIMAL), IDEO, ALL),
        "lower-roman" => def(System::Additive(LOWER_ROMAN), DOT, (1, 3999)),
        "upper-roman" => def(System::Additive(UPPER_ROMAN), DOT, (1, 3999)),
        "armenian" | "upper-armenian" => def(System::Additive(UPPER_ARMENIAN), DOT, (1, 9999)),
        "lower-armenian" => def(System::Additive(LOWER_ARMENIAN), DOT, (1, 9999)),
        "georgian" => def(System::Additive(GEORGIAN), DOT, (1, 19999)),
        "hebrew" => def(System::Additive(HEBREW), DOT, (1, 10999)),
        "lower-alpha" | "lower-latin" => def(System::Alphabetic(LOWER_LATIN), DOT, POSITIVE),
        "upper-alpha" | "upper-latin" => def(System::Alphabetic(UPPER_LATIN), DOT, POSITIVE),
        "lower-greek" => def(System::Alphabetic(LOWER_GREEK), DOT, POSITIVE),
        "hiragana" => def(System::Alphabetic(HIRAGANA), IDEO, POSITIVE),
        "hiragana-iroha" => def(System::Alphabetic(HIRAGANA_IROHA), IDEO, POSITIVE),
        "katakana" => def(System::Alphabetic(KATAKANA), IDEO, POSITIVE),
        "katakana-iroha" => def(System::Alphabetic(KATAKANA_IROHA), IDEO, POSITIVE),
        "cjk-earthly-branch" => def(System::Alphabetic(EARTHLY_BRANCH), IDEO, POSITIVE),
        "cjk-heavenly-stem" => def(System::Alphabetic(HEAVENLY_STEM), IDEO, POSITIVE),
        "disc" => def(System::Cyclic(&["\u{2022}"]), " ", ALL),
        "circle" => def(System::Cyclic(&["\u{25e6}"]), " ", ALL),
        "square" => def(System::Cyclic(&["\u{25aa}"]), " ", ALL),
        "disclosure-open" => def(System::Cyclic(&["\u{25be}"]), " ", ALL),
        "disclosure-closed" => def(System::Cyclic(&["\u{25b8}"]), " ", ALL),
        "japanese-informal" => Def {
            negative: "マイナス",
            ..def(System::CjkInformal(Cjk::Japanese), IDEO, CJK_RANGE)
        },
        "simp-chinese-informal" => Def {
            negative: "负",
            ..def(System::CjkInformal(Cjk::SimpChinese), IDEO, CJK_RANGE)
        },
        "trad-chinese-informal" | "cjk-ideographic" => Def {
            negative: "負",
            ..def(System::CjkInformal(Cjk::TradChinese), IDEO, CJK_RANGE)
        },
        _ => return None,
    })
}

const CJK_RANGE: (i64, i64) = (-9_999_999_999_999_999, 9_999_999_999_999_999);

/// The definition for a `list-style-type` (`None` for `none` and strings).
fn lookup(ty: &ListStyleType) -> Option<Def> {
    let name = match ty {
        ListStyleType::None | ListStyleType::String(_) => return None,
        ListStyleType::Disc => "disc",
        ListStyleType::Circle => "circle",
        ListStyleType::Square => "square",
        ListStyleType::Decimal => "decimal",
        ListStyleType::DecimalLeadingZero => "decimal-leading-zero",
        ListStyleType::LowerRoman => "lower-roman",
        ListStyleType::UpperRoman => "upper-roman",
        ListStyleType::LowerAlpha => "lower-alpha",
        ListStyleType::UpperAlpha => "upper-alpha",
        ListStyleType::LowerGreek => "lower-greek",
        ListStyleType::LowerLatin => "lower-latin",
        ListStyleType::UpperLatin => "upper-latin",
        ListStyleType::DisclosureOpen => "disclosure-open",
        ListStyleType::DisclosureClosed => "disclosure-closed",
        ListStyleType::Other(name) => {
            return Some(by_name(name).unwrap_or_else(|| {
                compat::report(
                    CompatArea::Layout,
                    "counter style (unsupported, decimal used)",
                    name,
                );
                DECIMAL_DEF
            }));
        }
    };
    Some(by_name(name).unwrap_or(DECIMAL_DEF))
}

/// The counter representation of `value` in `ty` without prefix and suffix
/// (`counter()` in `content`). `None` for `list-style-type: none`; a string
/// style yields the string itself (CSS Lists 3 §4.8: `counter(x, "s")`
/// is not valid syntax, but a `<string>` list style is its own marker).
pub(crate) fn representation(ty: &ListStyleType, value: i64) -> Option<String> {
    match ty {
        ListStyleType::None => None,
        ListStyleType::String(s) => Some(s.to_string()),
        _ => {
            let d = lookup(ty)?;
            Some(generate(&d, value))
        }
    }
}

/// The `::marker` string for a list item whose `list-item` counter is
/// `value`: prefix, representation and suffix (CSS Lists 3 §3.2), or the
/// string itself for a `<string>` style. `None` for `none`.
pub(crate) fn marker(ty: &ListStyleType, value: i64) -> Option<String> {
    match ty {
        ListStyleType::None => None,
        ListStyleType::String(s) => Some(s.to_string()),
        _ => {
            let d = lookup(ty)?;
            let mut s = String::from(d.prefix);
            s.push_str(&generate(&d, value));
            s.push_str(d.suffix);
            Some(s)
        }
    }
}

/// Generate a counter representation (CSS Counter Styles 3 §1.1 steps 2–7),
/// with the `decimal` fallback.
fn generate(d: &Def, value: i64) -> String {
    let value = value.clamp(-MAX_COUNTER, MAX_COUNTER);
    if value < d.range.0 || value > d.range.1 {
        return generate(&DECIMAL_DEF, value);
    }
    // Systems that use a negative sign (§3.2): symbolic, alphabetic,
    // numeric and additive. Cyclic styles represent the value as is.
    let uses_negative = !matches!(d.system, System::Cyclic(_));
    let negative = uses_negative && value < 0;
    let abs = value.unsigned_abs();
    let Some(mut rep) = initial(d.system, if negative { abs as i64 } else { value }) else {
        return generate(&DECIMAL_DEF, value);
    };
    // Pad (§3.4): measured in grapheme clusters, approximated as chars.
    let len = rep.chars().count()
        + if negative {
            d.negative.chars().count()
        } else {
            0
        };
    if d.pad.0 > len {
        let mut p = d.pad.1.repeat(d.pad.0 - len);
        p.push_str(&rep);
        rep = p;
    }
    if negative {
        let mut s = String::from(d.negative);
        s.push_str(&rep);
        s
    } else {
        rep
    }
}

/// The initial representation (§3.1), `None` when the system cannot
/// represent the value.
fn initial(system: System, value: i64) -> Option<String> {
    match system {
        System::Cyclic(symbols) => {
            let n = symbols.len() as i64;
            let i = (value - 1).rem_euclid(n.max(1));
            symbols.get(i as usize).map(|s| (*s).to_owned())
        }
        System::Numeric(digits) => {
            let n = digits.len() as u64;
            if n < 2 || value < 0 {
                return None;
            }
            let mut v = value as u64;
            if v == 0 {
                return digits.first().map(|s| (*s).to_owned());
            }
            let mut out: Vec<&str> = Vec::new();
            while v > 0 {
                out.push(digits.get((v % n) as usize).copied().unwrap_or(""));
                v /= n;
            }
            Some(out.iter().rev().copied().collect())
        }
        System::Alphabetic(symbols) => {
            let n = symbols.len() as u64;
            if n < 2 || value < 1 {
                return None;
            }
            let mut v = value as u64;
            let mut out: Vec<&str> = Vec::new();
            while v > 0 {
                v -= 1;
                out.push(symbols.get((v % n) as usize).copied().unwrap_or(""));
                v /= n;
            }
            Some(out.iter().rev().copied().collect())
        }
        System::Additive(symbols) => {
            if value < 0 {
                return None;
            }
            let mut v = value;
            if v == 0 {
                return symbols
                    .iter()
                    .find(|(w, _)| *w == 0)
                    .map(|(_, s)| (*s).to_owned());
            }
            let mut out = String::new();
            for &(w, s) in symbols {
                if w <= 0 {
                    continue;
                }
                let reps = v / w;
                if reps > 0 {
                    // Bounded: ranges of the predefined additive styles
                    // keep the repetition count small.
                    for _ in 0..reps.min(64) {
                        out.push_str(s);
                    }
                    v -= reps * w;
                }
                if v == 0 {
                    break;
                }
            }
            (v == 0).then_some(out)
        }
        System::CjkInformal(kind) => Some(cjk_informal(kind, value)),
    }
}

/// Chinese and Japanese informal styles (CSS Counter Styles 3 §7.1.2,
/// §7.1.3). `value` is non-negative here.
fn cjk_informal(kind: Cjk, value: i64) -> String {
    let (digits, units, groups): (&[&str; 10], [&str; 3], [&str; 3]) = match kind {
        Cjk::Japanese => (
            &["〇", "一", "二", "三", "四", "五", "六", "七", "八", "九"],
            ["十", "百", "千"],
            ["万", "億", "兆"],
        ),
        Cjk::SimpChinese => (
            &["零", "一", "二", "三", "四", "五", "六", "七", "八", "九"],
            ["十", "百", "千"],
            ["万", "亿", "万亿"],
        ),
        Cjk::TradChinese => (
            &["零", "一", "二", "三", "四", "五", "六", "七", "八", "九"],
            ["十", "百", "千"],
            ["萬", "億", "兆"],
        ),
    };
    let japanese = matches!(kind, Cjk::Japanese);
    if value == 0 {
        return digits[0].to_owned();
    }
    // Split into four-digit groups, least significant first.
    let mut gs = [0u16; 4];
    let mut v = value.unsigned_abs();
    for g in &mut gs {
        *g = (v % 10_000) as u16;
        v /= 10_000;
    }
    let mut out = String::new();
    let mut pending_zero = false;
    let mut started = false;
    for gi in (0..4).rev() {
        let g = gs[gi];
        if g == 0 {
            if started {
                pending_zero = true;
            }
            continue;
        }
        let ds = [g / 1000, (g / 100) % 10, (g / 10) % 10, g % 10];
        for (di, &dgt) in ds.iter().enumerate() {
            if dgt == 0 {
                if started {
                    pending_zero = true;
                }
                continue;
            }
            if pending_zero && !japanese {
                out.push_str(digits[0]);
            }
            pending_zero = false;
            let unit = match di {
                0 => Some(units[2]),
                1 => Some(units[1]),
                2 => Some(units[0]),
                _ => None,
            };
            // Informal styles drop the digit 1 before 十 when it starts the
            // number (Chinese), and before 十/百/千 (Japanese).
            let drop_one =
                dgt == 1 && unit.is_some() && (if japanese { true } else { !started && di == 2 });
            if !drop_one {
                out.push_str(digits[usize::from(dgt)]);
            }
            if let Some(u) = unit {
                out.push_str(u);
            }
            started = true;
        }
        if gi > 0 {
            out.push_str(groups[gi - 1]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn other(n: &str) -> ListStyleType {
        ListStyleType::Other(n.into())
    }

    #[test]
    fn numeric_and_additive() {
        assert_eq!(marker(&ListStyleType::Decimal, 3).as_deref(), Some("3. "));
        assert_eq!(marker(&ListStyleType::Decimal, -3).as_deref(), Some("-3. "));
        assert_eq!(
            marker(&ListStyleType::DecimalLeadingZero, 7).as_deref(),
            Some("07. ")
        );
        assert_eq!(
            representation(&ListStyleType::DecimalLeadingZero, -7).as_deref(),
            Some("-7"),
            "the negative sign counts towards the pad length (§3.4)"
        );
        assert_eq!(
            representation(&ListStyleType::UpperRoman, 1994).as_deref(),
            Some("MCMXCIV")
        );
        assert_eq!(
            representation(&ListStyleType::LowerRoman, 4).as_deref(),
            Some("iv")
        );
        // Out of range: decimal fallback.
        assert_eq!(
            representation(&ListStyleType::UpperRoman, 4000).as_deref(),
            Some("4000")
        );
        assert_eq!(
            representation(&ListStyleType::LowerRoman, 0).as_deref(),
            Some("0")
        );
        assert_eq!(representation(&other("armenian"), 1).as_deref(), Some("Ա"));
        assert_eq!(
            representation(&other("lower-armenian"), 1999).as_deref(),
            Some("ռջղթ")
        );
        assert_eq!(
            representation(&other("georgian"), 21).as_deref(),
            Some("კა")
        );
        assert_eq!(representation(&other("hebrew"), 15).as_deref(), Some("טו"));
        assert_eq!(
            representation(&other("hebrew"), 115).as_deref(),
            Some("קטו")
        );
        assert_eq!(
            marker(&other("cjk-decimal"), 2026).as_deref(),
            Some("二〇二六、")
        );
        assert_eq!(
            representation(&other("arabic-indic"), 12).as_deref(),
            Some("١٢")
        );
        assert_eq!(representation(&other("thai"), 9).as_deref(), Some("๙"));
    }

    #[test]
    fn alphabetic_and_cyclic() {
        assert_eq!(
            representation(&ListStyleType::LowerAlpha, 1).as_deref(),
            Some("a")
        );
        assert_eq!(
            representation(&ListStyleType::LowerAlpha, 27).as_deref(),
            Some("aa")
        );
        assert_eq!(
            representation(&ListStyleType::UpperLatin, 702).as_deref(),
            Some("ZZ")
        );
        // Alphabetic styles cannot represent 0 or negatives: decimal.
        assert_eq!(
            representation(&ListStyleType::LowerAlpha, 0).as_deref(),
            Some("0")
        );
        assert_eq!(
            representation(&ListStyleType::LowerGreek, 25).as_deref(),
            Some("αα")
        );
        assert_eq!(marker(&other("hiragana"), 2).as_deref(), Some("い、"));
        assert_eq!(marker(&other("katakana"), 47).as_deref(), Some("アア、"));
        assert_eq!(
            marker(&ListStyleType::Disc, 5).as_deref(),
            Some("\u{2022} ")
        );
        assert_eq!(
            marker(&ListStyleType::Square, -5).as_deref(),
            Some("\u{25aa} ")
        );
        assert_eq!(marker(&ListStyleType::None, 1), None);
        assert_eq!(
            marker(&ListStyleType::String("-> ".into()), 1).as_deref(),
            Some("-> ")
        );
        // Unknown styles fall back to decimal.
        assert_eq!(marker(&other("no-such-style"), 4).as_deref(), Some("4. "));
    }

    #[test]
    fn cjk_informal_styles() {
        assert_eq!(
            representation(&other("trad-chinese-informal"), 10).as_deref(),
            Some("十")
        );
        assert_eq!(
            representation(&other("trad-chinese-informal"), 15).as_deref(),
            Some("十五")
        );
        assert_eq!(
            representation(&other("simp-chinese-informal"), 105).as_deref(),
            Some("一百零五")
        );
        assert_eq!(
            representation(&other("simp-chinese-informal"), 110).as_deref(),
            Some("一百一十")
        );
        assert_eq!(
            representation(&other("japanese-informal"), 1111).as_deref(),
            Some("千百十一")
        );
        assert_eq!(
            representation(&other("japanese-informal"), 20_005).as_deref(),
            Some("二万五")
        );
        assert_eq!(
            representation(&other("cjk-ideographic"), -3).as_deref(),
            Some("負三")
        );
    }

    #[test]
    fn hostile_values() {
        for v in [i64::MIN, i64::MAX, 0, -1, 1, MAX_COUNTER, -MAX_COUNTER] {
            for ty in [
                ListStyleType::Decimal,
                ListStyleType::UpperRoman,
                ListStyleType::LowerAlpha,
                ListStyleType::LowerGreek,
                other("hebrew"),
                other("georgian"),
                other("japanese-informal"),
                other("cjk-decimal"),
            ] {
                let s = representation(&ty, v).unwrap_or_default();
                assert!(s.len() < 200, "{ty:?} {v} -> {s}");
            }
        }
    }
}
