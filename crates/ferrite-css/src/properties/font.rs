//! Font properties (CSS Fonts 4 §2–§6): `font-family`, `font-size`,
//! `font-weight`, `font-width`/`font-stretch`, `font-style`,
//! `line-height` (CSS Inline 3 §5.1), the `font` and `font-variant`
//! shorthands, and the grammar of the font properties we parse but do not
//! render.

use std::sync::Arc;

use ferrite_gfx::compat::{CompatArea, report};
use ferrite_gfx::{FamilyName, FontStyle, GenericFamily};

use super::ParseCx;
use super::input::{Input, PResult, ParseError};
use super::numeric::{
    Range, SpecLength, SpecNumber, parse_angle, parse_integer, parse_length_percentage,
    parse_number, parse_percentage,
};
use crate::syntax::{ComponentValue, Token};

/// `<absolute-size>` keywords, xx-small = 0 … xxx-large = 7.
pub(crate) const ABSOLUTE_SIZES: &[(&str, u8)] = &[
    ("xx-small", 0),
    ("x-small", 1),
    ("small", 2),
    ("medium", 3),
    ("large", 4),
    ("x-large", 5),
    ("xx-large", 6),
    ("xxx-large", 7),
];

/// Sizes of the absolute-size keywords for a `medium` of 16px and of 13px
/// (the default monospace size). CSS Fonts 4 §2.5.1 gives scaling-factor
/// guidelines (3/5, 3/4, 8/9, 1, 6/5, 3/2, 2, 3) and leaves the table to
/// the UA; these are the values every browser uses, which also keep
/// `<font size=N>` (HTML §15.3.4) at its traditional sizes.
const SIZE_TABLE_16: [f32; 8] = [9.0, 10.0, 13.0, 16.0, 18.0, 24.0, 32.0, 48.0];
const SIZE_TABLE_13: [f32; 8] = [9.0, 10.0, 12.0, 13.0, 14.0, 19.0, 26.0, 39.0];

/// The px size of absolute-size keyword `k` for a `medium` of `medium` px.
pub(crate) fn keyword_size(k: u8, medium: f32) -> f32 {
    let i = usize::from(k.min(7));
    if medium == 16.0 {
        SIZE_TABLE_16[i]
    } else if medium == 13.0 {
        SIZE_TABLE_13[i]
    } else {
        const FACTORS: [f32; 8] = [0.6, 0.75, 8.0 / 9.0, 1.0, 1.2, 1.5, 2.0, 3.0];
        medium * FACTORS[i]
    }
}

/// The user's default font size (`medium`), and the default size when
/// the family is exactly `monospace`.
pub(crate) const MEDIUM: f32 = 16.0;
pub(crate) const MEDIUM_MONOSPACE: f32 = 13.0;

/// `larger`/`smaller` ratio when the parent size is not a table entry
/// (CSS Fonts 4 §2.5: "around 1.2").
pub(crate) const RELATIVE_SIZE_RATIO: f32 = 1.2;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecFontSize {
    Keyword(u8),
    Larger,
    Smaller,
    /// Lengths and percentages (relative to the parent's font size).
    Length(SpecLength),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecFontWeight {
    Absolute(SpecNumber),
    Bolder,
    Lighter,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecLineHeight {
    Normal,
    Number(SpecNumber),
    Length(SpecLength),
}

/// A system font keyword of the `font` shorthand (Fonts 4 §6.1).
pub(crate) const SYSTEM_FONTS: &[&str] = &[
    "caption",
    "icon",
    "menu",
    "message-box",
    "small-caption",
    "status-bar",
    // Non-standard keywords used by browser UA sheets for form controls.
    "-webkit-small-control",
    "-webkit-control",
    "-webkit-mini-control",
];

/// Size of system fonts (the platform UI font size).
pub(crate) const SYSTEM_FONT_SIZE: f32 = 13.0;

const GENERICS: &[(&str, GenericFamily)] = &[
    ("serif", GenericFamily::Serif),
    ("sans-serif", GenericFamily::SansSerif),
    ("monospace", GenericFamily::Monospace),
    ("cursive", GenericFamily::Cursive),
    ("fantasy", GenericFamily::Fantasy),
    ("system-ui", GenericFamily::SystemUi),
    ("math", GenericFamily::Math),
    ("emoji", GenericFamily::Emoji),
    // CSS Fonts 4 §2.1.3 `ui-*` generics: the platform's UI faces.
    ("ui-sans-serif", GenericFamily::SystemUi),
    ("ui-rounded", GenericFamily::SystemUi),
    ("ui-serif", GenericFamily::Serif),
    ("ui-monospace", GenericFamily::Monospace),
];

/// Names that are not valid as the first identifier of an unquoted family
/// name (CSS-wide keywords, `default`, generic keywords are handled
/// separately).
fn reserved_family_ident(s: &str) -> bool {
    [
        "initial",
        "inherit",
        "unset",
        "revert",
        "revert-layer",
        "default",
    ]
    .iter()
    .any(|k| s.eq_ignore_ascii_case(k))
}

/// `font-family: [ <family-name> | <generic-family> ]#` (Fonts 4 §2.1).
pub(crate) fn parse_font_family(i: &mut Input<'_>) -> PResult<Arc<[FamilyName]>> {
    let list = i.parse_comma_list(parse_one_family)?;
    Ok(Arc::from(list))
}

fn parse_one_family(i: &mut Input<'_>) -> PResult<FamilyName> {
    if let Ok(s) = i.try_parse(|i| i.expect_string()) {
        return Ok(FamilyName::Named(s.to_string()));
    }
    let first = i.expect_ident()?;
    // A generic keyword must stand alone.
    let next_is_ident = matches!(i.peek(), Some(ComponentValue::Token(Token::Ident(_))));
    if !next_is_ident {
        if let Some(g) = super::input::keyword(first, GENERICS) {
            if first.to_ascii_lowercase().starts_with("ui-") {
                report(CompatArea::Font, "ui-* generic font family", first);
            }
            return Ok(FamilyName::Generic(g));
        }
        if first.eq_ignore_ascii_case("-apple-system")
            || first.eq_ignore_ascii_case("BlinkMacSystemFont")
        {
            return Ok(FamilyName::Generic(GenericFamily::SystemUi));
        }
        if first.eq_ignore_ascii_case("fangsong") {
            report(CompatArea::Font, "generic font family fangsong", "");
        }
    }
    if reserved_family_ident(first) {
        return Err(ParseError);
    }
    let mut name = first.to_string();
    while let Some(ComponentValue::Token(Token::Ident(s))) = i.peek() {
        i.next();
        name.push(' ');
        name.push_str(s);
        if name.len() > 1024 {
            return Err(ParseError);
        }
    }
    Ok(FamilyName::Named(name))
}

/// `font-size: <absolute-size> | <relative-size> | <length-percentage
/// [0,∞]> | math` (Fonts 4 §2.5). `math` is reported and treated as
/// `inherit`-like (an unscaled parent size).
pub(crate) fn parse_font_size(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecFontSize> {
    if let Some(k) = i.try_keyword(ABSOLUTE_SIZES) {
        return Ok(SpecFontSize::Keyword(k));
    }
    if i.try_ident("larger") {
        return Ok(SpecFontSize::Larger);
    }
    if i.try_ident("smaller") {
        return Ok(SpecFontSize::Smaller);
    }
    if i.try_ident("-webkit-xxx-large") {
        return Ok(SpecFontSize::Keyword(7));
    }
    if i.try_ident("math") {
        report(CompatArea::Font, "font-size: math", "treated as 1em");
        return Ok(SpecFontSize::Length(SpecLength::Percent(100.0)));
    }
    parse_length_percentage(i, cx, Range::NonNegative).map(SpecFontSize::Length)
}

/// `font-weight: <font-weight-absolute> | bolder | lighter` (Fonts 4 §2.2).
pub(crate) fn parse_font_weight(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecFontWeight> {
    if i.try_ident("normal") {
        return Ok(SpecFontWeight::Absolute(SpecNumber::Value(400.0)));
    }
    if i.try_ident("bold") {
        return Ok(SpecFontWeight::Absolute(SpecNumber::Value(700.0)));
    }
    if i.try_ident("bolder") {
        return Ok(SpecFontWeight::Bolder);
    }
    if i.try_ident("lighter") {
        return Ok(SpecFontWeight::Lighter);
    }
    // Literal values outside [1, 1000] are invalid; math functions are
    // clamped at computed-value time (CSS Values 4 §10.9).
    let literal = matches!(i.peek(), Some(ComponentValue::Token(Token::Number(_))));
    let n = parse_number(i, cx, Range::All)?;
    if literal && n.constant().is_some_and(|v| !(1.0..=1000.0).contains(&v)) {
        return Err(ParseError);
    }
    Ok(SpecFontWeight::Absolute(n))
}

/// Fonts 4 §2.2.1: `bolder`/`lighter` relative to the inherited weight.
pub(crate) fn bolder(w: f32) -> f32 {
    if w < 350.0 {
        400.0
    } else if w < 550.0 {
        700.0
    } else if w < 900.0 {
        900.0
    } else {
        w
    }
}

pub(crate) fn lighter(w: f32) -> f32 {
    if w < 100.0 {
        w
    } else if w < 550.0 {
        100.0
    } else if w < 750.0 {
        400.0
    } else {
        700.0
    }
}

pub(crate) const STRETCH_KEYWORDS: &[(&str, f32)] = &[
    ("normal", 100.0),
    ("ultra-condensed", 50.0),
    ("extra-condensed", 62.5),
    ("condensed", 75.0),
    ("semi-condensed", 87.5),
    ("semi-expanded", 112.5),
    ("expanded", 125.0),
    ("extra-expanded", 150.0),
    ("ultra-expanded", 200.0),
];

/// `font-width`/`font-stretch: normal | <percentage [0,∞]> | <keyword>`
/// (Fonts 4 §2.3); returns the percentage.
pub(crate) fn parse_font_stretch(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<f32> {
    if let Some(v) = i.try_keyword(STRETCH_KEYWORDS) {
        return Ok(v);
    }
    let p = parse_percentage(i, cx, Range::NonNegative)?;
    p.constant().ok_or(ParseError)
}

/// `font-style: normal | italic | oblique <angle [-90deg,90deg]>?`
/// (Fonts 4 §2.4). The oblique angle is not rendered.
pub(crate) fn parse_font_style(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<FontStyle> {
    if i.try_ident("normal") {
        return Ok(FontStyle::Normal);
    }
    if i.try_ident("italic") {
        return Ok(FontStyle::Italic);
    }
    i.expect_ident_matching("oblique")?;
    if let Ok(a) = parse_angle(i, cx, false) {
        if let Some(v) = a.constant()
            && !(-90.0..=90.0).contains(&v)
        {
            return Err(ParseError);
        }
        report(
            CompatArea::Font,
            "font-style: oblique <angle>",
            "angle ignored",
        );
    }
    Ok(FontStyle::Oblique)
}

/// `line-height: normal | <number [0,∞]> | <length-percentage [0,∞]>`
/// (CSS Inline 3 §5.1).
pub(crate) fn parse_line_height(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecLineHeight> {
    if i.try_ident("normal") {
        return Ok(SpecLineHeight::Normal);
    }
    if let Ok(n) = parse_number(i, cx, Range::NonNegative) {
        return Ok(SpecLineHeight::Number(n));
    }
    parse_length_percentage(i, cx, Range::NonNegative).map(SpecLineHeight::Length)
}

/// Parse a set of keywords where each group may appear at most once (in
/// any order) and at least one must appear: `[ a || b || c ]` where each
/// of `a`, `b`, `c` is a choice of keywords. Returns the chosen keyword of
/// each group.
pub(crate) fn parse_keyword_groups(
    i: &mut Input<'_>,
    groups: &[&[&str]],
) -> PResult<Vec<Option<usize>>> {
    let mut chosen: Vec<Option<usize>> = vec![None; groups.len()];
    let mut any = false;
    'outer: while let Some(ident) = i.peek_ident() {
        for (g, kws) in groups.iter().enumerate() {
            if let Some(k) = kws.iter().position(|k| ident.eq_ignore_ascii_case(k)) {
                if chosen[g].is_some() {
                    return Err(ParseError);
                }
                chosen[g] = Some(k);
                any = true;
                i.next();
                continue 'outer;
            }
        }
        break;
    }
    if any { Ok(chosen) } else { Err(ParseError) }
}

const LIGATURE_GROUPS: &[&[&str]] = &[
    &["common-ligatures", "no-common-ligatures"],
    &["discretionary-ligatures", "no-discretionary-ligatures"],
    &["historical-ligatures", "no-historical-ligatures"],
    &["contextual", "no-contextual"],
];
const NUMERIC_GROUPS: &[&[&str]] = &[
    &["lining-nums", "oldstyle-nums"],
    &["proportional-nums", "tabular-nums"],
    &["diagonal-fractions", "stacked-fractions"],
    &["ordinal"],
    &["slashed-zero"],
];
const EAST_ASIAN_GROUPS: &[&[&str]] = &[
    &[
        "jis78",
        "jis83",
        "jis90",
        "jis04",
        "simplified",
        "traditional",
    ],
    &["full-width", "proportional-width"],
    &["ruby"],
];
pub(crate) const CAPS_KEYWORDS: &[&str] = &[
    "small-caps",
    "all-small-caps",
    "petite-caps",
    "all-petite-caps",
    "unicase",
    "titling-caps",
];

/// `font-variant-ligatures` (Fonts 4 §6.4).
pub(crate) fn parse_font_variant_ligatures(i: &mut Input<'_>) -> PResult<()> {
    if i.try_ident("normal") || i.try_ident("none") {
        return Ok(());
    }
    parse_keyword_groups(i, LIGATURE_GROUPS).map(|_| ())
}

/// `font-variant-numeric` (Fonts 4 §6.7).
pub(crate) fn parse_font_variant_numeric(i: &mut Input<'_>) -> PResult<()> {
    if i.try_ident("normal") {
        return Ok(());
    }
    parse_keyword_groups(i, NUMERIC_GROUPS).map(|_| ())
}

/// `font-variant-east-asian` (Fonts 4 §6.10).
pub(crate) fn parse_font_variant_east_asian(i: &mut Input<'_>) -> PResult<()> {
    if i.try_ident("normal") {
        return Ok(());
    }
    parse_keyword_groups(i, EAST_ASIAN_GROUPS).map(|_| ())
}

/// `font-variant-alternates` (Fonts 4 §6.8): keywords and functions with
/// identifier arguments.
pub(crate) fn parse_font_variant_alternates(i: &mut Input<'_>) -> PResult<()> {
    if i.try_ident("normal") {
        return Ok(());
    }
    let mut seen = 0u8;
    loop {
        let bit = if i.try_ident("historical-forms") {
            1
        } else if let Some(name) = i.peek_function_name() {
            const FNS: &[&str] = &[
                "stylistic",
                "styleset",
                "character-variant",
                "swash",
                "ornaments",
                "annotation",
            ];
            let Some(k) = FNS.iter().position(|f| name.eq_ignore_ascii_case(f)) else {
                break;
            };
            let (_, args) = i.expect_function()?;
            Input::parse_nested(args, |a| {
                a.parse_comma_list(|a| a.expect_ident().map(|_| ()))
            })?;
            2 << k
        } else {
            break;
        };
        if seen & bit != 0 {
            return Err(ParseError);
        }
        seen |= bit;
    }
    if seen == 0 { Err(ParseError) } else { Ok(()) }
}

/// `<opentype-tag>`: a string of exactly four printable ASCII characters.
fn parse_opentype_tag(i: &mut Input<'_>) -> PResult<()> {
    let s = i.expect_string()?;
    if s.len() == 4 && s.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        Ok(())
    } else {
        Err(ParseError)
    }
}

/// `font-feature-settings: normal | <feature-tag-value>#` (Fonts 4 §6.12).
pub(crate) fn parse_font_feature_settings(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<()> {
    if i.try_ident("normal") {
        return Ok(());
    }
    i.parse_comma_list(|i| {
        parse_opentype_tag(i)?;
        if !(i.try_ident("on") || i.try_ident("off")) {
            let _ = parse_integer(i, cx, Some(0));
        }
        Ok(())
    })
    .map(|_| ())
}

/// `font-variation-settings: normal | [ <opentype-tag> <number> ]#`
/// (Fonts 4 §7.2).
pub(crate) fn parse_font_variation_settings(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<()> {
    if i.try_ident("normal") {
        return Ok(());
    }
    i.parse_comma_list(|i| {
        parse_opentype_tag(i)?;
        parse_number(i, cx, Range::All).map(|_| ())
    })
    .map(|_| ())
}

/// `font-size-adjust: none | [ ex-height | cap-height | ch-width |
/// ic-width | ic-height ]? [ from-font | <number [0,∞]> ]` (Fonts 5 §3.2).
pub(crate) fn parse_font_size_adjust(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<()> {
    if i.try_ident("none") {
        return Ok(());
    }
    let _ = i.try_keyword(&[
        ("ex-height", ()),
        ("cap-height", ()),
        ("ch-width", ()),
        ("ic-width", ()),
        ("ic-height", ()),
    ]);
    if i.try_ident("from-font") {
        return Ok(());
    }
    parse_number(i, cx, Range::NonNegative).map(|_| ())
}

/// `font-palette: normal | light | dark | <palette-identifier>`.
pub(crate) fn parse_font_palette(i: &mut Input<'_>) -> PResult<()> {
    let id = i.expect_ident()?;
    if ["normal", "light", "dark"]
        .iter()
        .any(|k| id.eq_ignore_ascii_case(k))
        || id.starts_with("--")
    {
        Ok(())
    } else {
        Err(ParseError)
    }
}

/// `font-language-override: normal | <string>`.
pub(crate) fn parse_font_language_override(i: &mut Input<'_>) -> PResult<()> {
    if i.try_ident("normal") {
        return Ok(());
    }
    i.expect_string().map(|_| ())
}

/// The longhands the `font` shorthand sets (Fonts 4 §2.8).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FontShorthand {
    pub style: FontStyle,
    pub small_caps: bool,
    pub weight: SpecFontWeight,
    pub stretch: f32,
    pub size: SpecFontSize,
    /// Fixed px size for system fonts.
    pub system_size: Option<f32>,
    pub line_height: SpecLineHeight,
    pub family: Arc<[FamilyName]>,
}

/// `font: [ [ <'font-style'> || <font-variant-css2> || <'font-weight'> ||
/// <font-width-css3> ]? <'font-size'> [ / <'line-height'> ]?
/// <'font-family'># ] | <system-family-name>` (Fonts 4 §2.8).
pub(crate) fn parse_font_shorthand(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<FontShorthand> {
    if let Some(name) = i.peek_ident()
        && SYSTEM_FONTS.iter().any(|s| name.eq_ignore_ascii_case(s))
    {
        i.next();
        i.expect_exhausted()?;
        report(
            CompatArea::Font,
            "system font keyword",
            "uses system-ui at 13px",
        );
        return Ok(FontShorthand {
            style: FontStyle::Normal,
            small_caps: false,
            weight: SpecFontWeight::Absolute(SpecNumber::Value(400.0)),
            stretch: 100.0,
            size: SpecFontSize::Length(SpecLength::px(SYSTEM_FONT_SIZE)),
            system_size: Some(SYSTEM_FONT_SIZE),
            line_height: SpecLineHeight::Normal,
            family: Arc::from(vec![FamilyName::Generic(GenericFamily::SystemUi)]),
        });
    }
    let mut style = None;
    let mut small_caps = None;
    let mut weight = None;
    let mut stretch = None;
    let mut normals = 0;
    for _ in 0..4 {
        if i.try_ident("normal") {
            normals += 1;
            continue;
        }
        if style.is_none()
            && let Ok(s) = i.try_parse(|i| parse_font_style(i, cx))
        {
            style = Some(s);
            continue;
        }
        if small_caps.is_none() && i.try_ident("small-caps") {
            small_caps = Some(true);
            continue;
        }
        if weight.is_none()
            && let Ok(w) = i.try_parse(|i| {
                // A bare number here is a weight only if a size follows.
                let w = parse_font_weight(i, cx)?;
                Ok(w)
            })
        {
            weight = Some(w);
            continue;
        }
        if stretch.is_none()
            && let Some(v) = i.try_keyword(&STRETCH_KEYWORDS[1..])
        {
            stretch = Some(v);
            continue;
        }
        break;
    }
    let set = usize::from(style.is_some())
        + usize::from(small_caps.is_some())
        + usize::from(weight.is_some())
        + usize::from(stretch.is_some());
    if set + normals > 4 {
        return Err(ParseError);
    }
    let size = parse_font_size(i, cx)?;
    let line_height = if i.try_delim('/') {
        parse_line_height(i, cx)?
    } else {
        SpecLineHeight::Normal
    };
    let family = parse_font_family(i)?;
    Ok(FontShorthand {
        style: style.unwrap_or(FontStyle::Normal),
        small_caps: small_caps.unwrap_or(false),
        weight: weight.unwrap_or(SpecFontWeight::Absolute(SpecNumber::Value(400.0))),
        stretch: stretch.unwrap_or(100.0),
        size,
        system_size: None,
        line_height,
        family,
    })
}

/// What the `font-variant` shorthand sets: the caps keyword (index into
/// [`CAPS_KEYWORDS`], `None` = normal) and whether anything we do not
/// render was present.
pub(crate) struct FontVariant {
    pub caps: Option<usize>,
    pub unsupported: bool,
}

/// `font-variant: normal | none | [ ... ]` (Fonts 4 §6.11): every
/// sub-property's keywords, each group at most once.
pub(crate) fn parse_font_variant(i: &mut Input<'_>) -> PResult<FontVariant> {
    if i.try_ident("normal") {
        return Ok(FontVariant {
            caps: None,
            unsupported: false,
        });
    }
    if i.try_ident("none") {
        return Ok(FontVariant {
            caps: None,
            unsupported: true,
        });
    }
    let mut groups: Vec<&[&str]> = Vec::new();
    groups.extend_from_slice(LIGATURE_GROUPS);
    groups.push(CAPS_KEYWORDS);
    groups.extend_from_slice(NUMERIC_GROUPS);
    groups.extend_from_slice(EAST_ASIAN_GROUPS);
    groups.push(&["sub", "super"]);
    groups.push(&["text", "emoji", "unicode"]);
    groups.push(&["historical-forms"]);
    let chosen = parse_keyword_groups(i, &groups)?;
    let caps_index = LIGATURE_GROUPS.len();
    let caps = chosen.get(caps_index).copied().flatten();
    let unsupported = chosen
        .iter()
        .enumerate()
        .any(|(g, c)| c.is_some() && g != caps_index);
    Ok(FontVariant { caps, unsupported })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;
    use crate::properties::ParserContext;

    fn with<T>(s: &str, f: impl FnOnce(&mut Input<'_>, &ParseCx<'_>) -> PResult<T>) -> Option<T> {
        let ctx = ParserContext::default();
        let cx = ParseCx::new(&ctx);
        let v = parse_component_values(s);
        let mut i = Input::new(&v);
        let r = f(&mut i, &cx).ok()?;
        i.is_exhausted().then_some(r)
    }

    #[test]
    fn families() {
        let f = with("Helvetica Neue, 'Segoe UI', sans-serif", |i, _| {
            parse_font_family(i)
        })
        .unwrap();
        assert_eq!(
            &*f,
            &[
                FamilyName::Named("Helvetica Neue".into()),
                FamilyName::Named("Segoe UI".into()),
                FamilyName::Generic(GenericFamily::SansSerif)
            ]
        );
        let f = with("serif foo", |i, _| parse_font_family(i)).unwrap();
        assert_eq!(&*f, &[FamilyName::Named("serif foo".into())]);
        assert!(with("inherit foo", |i, _| parse_font_family(i)).is_none());
        assert!(with("a,", |i, _| parse_font_family(i)).is_none());
    }

    #[test]
    fn weights_and_keywords() {
        assert_eq!(bolder(400.0), 700.0);
        assert_eq!(bolder(950.0), 950.0);
        assert_eq!(lighter(400.0), 100.0);
        assert_eq!(lighter(800.0), 700.0);
        assert!(with("1001", parse_font_weight).is_none());
        assert!(with("calc(2000)", parse_font_weight).is_some());
        assert_eq!(keyword_size(2, 16.0), 13.0);
        assert_eq!(keyword_size(3, 13.0), 13.0);
    }

    #[test]
    fn font_shorthand() {
        // CSS Fonts 4 §2.8 examples.
        let f = with("12px/14px sans-serif", parse_font_shorthand).unwrap();
        assert_eq!(f.size, SpecFontSize::Length(SpecLength::px(12.0)));
        assert_eq!(f.line_height, SpecLineHeight::Length(SpecLength::px(14.0)));
        let f = with("80% sans-serif", parse_font_shorthand).unwrap();
        assert_eq!(f.size, SpecFontSize::Length(SpecLength::Percent(80.0)));
        let f = with(
            "x-large/110% 'new century schoolbook', serif",
            parse_font_shorthand,
        )
        .unwrap();
        assert_eq!(f.size, SpecFontSize::Keyword(5));
        let f = with("bold italic large Palatino, serif", parse_font_shorthand).unwrap();
        assert_eq!(f.style, FontStyle::Italic);
        assert_eq!(f.weight, SpecFontWeight::Absolute(SpecNumber::Value(700.0)));
        let f = with("normal small-caps 120%/120% fantasy", parse_font_shorthand).unwrap();
        assert!(f.small_caps);
        let f = with(
            "condensed oblique 12pt \"Helvetica Neue\", serif",
            parse_font_shorthand,
        )
        .unwrap();
        assert_eq!(f.stretch, 75.0);
        assert!(
            with("menu", parse_font_shorthand)
                .unwrap()
                .system_size
                .is_some()
        );
        assert!(
            with("12px", parse_font_shorthand).is_none(),
            "family is required"
        );
        assert!(with("bold", parse_font_shorthand).is_none());
        assert!(
            with(
                "normal normal normal normal normal 12px a",
                parse_font_shorthand
            )
            .is_none()
        );
    }

    #[test]
    fn variants() {
        assert!(with("small-caps slashed-zero", |i, _| parse_font_variant(i)).is_some());
        assert!(with("small-caps all-small-caps", |i, _| parse_font_variant(i)).is_none());
        assert!(with("\"liga\" 1, \"kern\" off", parse_font_feature_settings).is_some());
        assert!(with("\"lig\" 1", parse_font_feature_settings).is_none());
        assert!(
            with("stylistic(foo) historical-forms", |i, _| {
                parse_font_variant_alternates(i)
            })
            .is_some()
        );
    }
}
