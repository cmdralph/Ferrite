//! Shorthand serialization (CSSOM 6.7.2, CSS Cascade 5 §1.2, and each
//! property's "shortest serialization"): longhand texts recomposed into the
//! shorthand's grammar, parts equal to their initial value omitted.
//!
//! [`compose`] works on the serialized texts of the longhands in the
//! shorthand's table order and returns `None` when they cannot be expressed
//! as one value (different border sides for `border`, grid areas that do not
//! match the rows, ...). The caller has already handled CSS-wide keywords,
//! `var()` and importance.

use crate::properties::longhands::L;
use crate::properties::shorthands::Sh;
use crate::syntax::ComponentValue;

use super::initial::initial_text;
use super::tokens;

/// The longhand texts of one shorthand, addressable by longhand.
struct Parts<'a> {
    sh: Sh,
    texts: &'a [&'a str],
}

impl<'a> Parts<'a> {
    fn get(&self, l: L) -> &'a str {
        self.sh
            .longhands()
            .iter()
            .position(|x| *x == l)
            .and_then(|i| self.texts.get(i).copied())
            .unwrap_or("")
    }

    fn is_initial(&self, l: L) -> bool {
        self.get(l) == initial_text(l)
    }
}

/// Split a comma-separated list at top level (outside brackets, parentheses
/// and strings). Texts are our own serialization, so escapes are the
/// backslash and quote forms of CSSOM "serialize a string".
pub(crate) fn split_top(text: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut start = 0;
    for (i, c) in text.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            c if c == sep && depth == 0 => {
                out.push(text.get(start..i).unwrap_or("").trim());
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(text.get(start..).unwrap_or("").trim());
    out
}

/// Whitespace-separated items at top level.
fn split_words(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut start: Option<usize> = None;
    for (i, c) in text.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                quote = Some(c);
                start.get_or_insert(i);
            }
            '(' | '[' => {
                depth += 1;
                start.get_or_insert(i);
            }
            ')' | ']' => depth = depth.saturating_sub(1),
            ' ' if depth == 0 => {
                if let Some(s) = start.take() {
                    out.push(text.get(s..i).unwrap_or(""));
                }
            }
            _ => {
                start.get_or_insert(i);
            }
        }
    }
    if let Some(s) = start {
        out.push(text.get(s..).unwrap_or(""));
    }
    out
}

/// Four box values collapsed as far as they repeat.
fn four(t: &str, r: &str, b: &str, l: &str) -> String {
    let mut out = String::from(t);
    if t == b && r == l {
        if t != r {
            out.push(' ');
            out.push_str(r);
        }
        return out;
    }
    out.push(' ');
    out.push_str(r);
    out.push(' ');
    out.push_str(b);
    if r != l {
        out.push(' ');
        out.push_str(l);
    }
    out
}

fn pair(a: &str, b: &str) -> String {
    if a == b {
        a.to_string()
    } else {
        format!("{a} {b}")
    }
}

fn join_nonempty(parts: &[&str]) -> String {
    parts
        .iter()
        .copied()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `<line-width> || <line-style> || <color>` with initial parts omitted
/// (`none` when all are initial). A width is initial when it reads
/// `medium`: the caller hands that text in for a width the declaration
/// left out, and the written `3px` stays.
fn border_side(w: &str, s: &str, c: &str, omit: bool) -> String {
    // The caller passes `medium` for a width the shorthand filled in.
    let w_default = omit && w == "medium";
    let s_default = omit && s == "none";
    let c_default = omit && c == "currentcolor";
    let out = join_nonempty(&[
        if w_default { "" } else { w },
        if s_default { "" } else { s },
        if c_default { "" } else { c },
    ]);
    if out.is_empty() {
        "none".to_string()
    } else {
        out
    }
}

fn all_equal(items: &[&str]) -> bool {
    items.windows(2).all(|w| w[0] == w[1])
}

/// Whether a `<grid-line>` text is a lone custom identifier (for which an
/// omitted end copies the start): not `auto`, not a `span` or integer form,
/// and one word (an escape may hold a space).
fn is_ident_line(text: &str) -> bool {
    if text == "auto" || text == "span" || text.starts_with("span ") {
        return false;
    }
    let mut chars = text.chars().peekable();
    let numeric = match chars.peek() {
        None => return false,
        Some(c) if c.is_ascii_digit() => true,
        Some('+' | '-') => text
            .chars()
            .nth(1)
            .is_some_and(|c| c.is_ascii_digit() || c == '.'),
        _ => false,
    };
    if numeric {
        return false;
    }
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                // An escape: one character, or up to six hex digits and
                // the whitespace that ends them.
                if chars.next().is_some_and(|h| h.is_ascii_hexdigit()) {
                    for _ in 0..5 {
                        if chars.next_if(char::is_ascii_hexdigit).is_none() {
                            break;
                        }
                    }
                    chars.next_if(|c| *c == ' ');
                }
            }
            ' ' => return false,
            _ => {}
        }
    }
    true
}

fn omitted_line(start: &str) -> &str {
    if is_ident_line(start) { start } else { "auto" }
}

/// Compose the value of `sh` from its longhand texts (table order).
/// `omit_initial` drops border/outline parts that equal their initial value
/// (declared values do; resolved values keep them, as browsers do).
pub(super) fn compose(sh: Sh, texts: &[&str], omit_initial: bool) -> Option<String> {
    if texts.len() != sh.longhands().len() || texts.iter().any(|t| t.is_empty()) {
        return None;
    }
    let p = Parts { sh, texts };
    let omit = omit_initial;
    Some(match sh {
        Sh::Margin
        | Sh::Padding
        | Sh::Inset
        | Sh::BorderWidth
        | Sh::BorderStyle
        | Sh::BorderColor
        | Sh::ScrollMargin
        | Sh::ScrollPadding => four(texts[0], texts[1], texts[2], texts[3]),
        Sh::MarginBlock
        | Sh::MarginInline
        | Sh::PaddingBlock
        | Sh::PaddingInline
        | Sh::InsetBlock
        | Sh::InsetInline
        | Sh::BorderBlockWidth
        | Sh::BorderBlockStyle
        | Sh::BorderBlockColor
        | Sh::BorderInlineWidth
        | Sh::BorderInlineStyle
        | Sh::BorderInlineColor
        | Sh::OverscrollBehavior
        | Sh::ContainIntrinsicSize
        | Sh::Gap => pair(texts[0], texts[1]),
        Sh::BorderTop
        | Sh::BorderRight
        | Sh::BorderBottom
        | Sh::BorderLeft
        | Sh::BorderBlockStart
        | Sh::BorderBlockEnd
        | Sh::BorderInlineStart
        | Sh::BorderInlineEnd => border_side(texts[0], texts[1], texts[2], omit),
        Sh::Border => {
            // The four sides must agree, and border-image must be reset.
            let (w, s, c) = (&texts[0..4], &texts[4..8], &texts[8..12]);
            if !(all_equal(w) && all_equal(s) && all_equal(c)) {
                return None;
            }
            if !texts[12..17]
                .iter()
                .zip(&sh.longhands()[12..17])
                .all(|(t, l)| *t == initial_text(*l))
            {
                return None;
            }
            border_side(w[0], s[0], c[0], omit)
        }
        Sh::BorderBlock | Sh::BorderInline => {
            let (a, b) = (&texts[0..3], &texts[3..6]);
            if a != b {
                return None;
            }
            border_side(a[0], a[1], a[2], omit)
        }
        Sh::BorderRadius => {
            let mut h = Vec::with_capacity(4);
            let mut v = Vec::with_capacity(4);
            for t in texts {
                let w = split_words(t);
                h.push(*w.first()?);
                v.push(*w.get(1).unwrap_or(w.first()?));
            }
            let hs = four(h[0], h[1], h[2], h[3]);
            if h == v {
                hs
            } else {
                format!("{hs} / {}", four(v[0], v[1], v[2], v[3]))
            }
        }
        Sh::BorderImage => border_image(&p),
        Sh::Outline => {
            let (c, s, w) = (
                p.get(L::OutlineColor),
                p.get(L::OutlineStyle),
                p.get(L::OutlineWidth),
            );
            border_side(w, s, c, omit)
        }
        Sh::Background => background(&p)?,
        Sh::BackgroundPosition => {
            let xs = split_top(p.get(L::BackgroundPositionX), ',');
            let ys = split_top(p.get(L::BackgroundPositionY), ',');
            if xs.len() != ys.len() {
                return None;
            }
            xs.iter()
                .zip(&ys)
                .map(|(x, y)| format!("{x} {y}"))
                .collect::<Vec<_>>()
                .join(", ")
        }
        Sh::Font => font(&p)?,
        Sh::FontVariant => font_variant(&p),
        Sh::FontSynthesis => {
            let names = [
                (L::FontSynthesisWeight, "weight"),
                (L::FontSynthesisStyle, "style"),
                (L::FontSynthesisSmallCaps, "small-caps"),
                (L::FontSynthesisPosition, "position"),
            ];
            let on: Vec<&str> = names
                .iter()
                .filter(|(l, _)| p.get(*l) == "auto")
                .map(|(_, n)| *n)
                .collect();
            if on.is_empty() {
                "none".to_string()
            } else {
                on.join(" ")
            }
        }
        Sh::ListStyle => {
            let (pos, img, ty) = (
                p.get(L::ListStylePosition),
                p.get(L::ListStyleImage),
                p.get(L::ListStyleType),
            );
            let out = join_nonempty(&[
                if pos == "outside" { "" } else { pos },
                if img == "none" { "" } else { img },
                if ty == "disc" && img == "none" && pos == "outside" {
                    "disc"
                } else if ty == "disc" {
                    ""
                } else if ty == "none" && img == "none" {
                    "none"
                } else {
                    ty
                },
            ]);
            if out.is_empty() {
                "disc".to_string()
            } else {
                out
            }
        }
        Sh::Overflow => pair(texts[0], texts[1]),
        Sh::TextDecoration => {
            let out = join_nonempty(&[
                if p.is_initial(L::TextDecorationLine) {
                    ""
                } else {
                    p.get(L::TextDecorationLine)
                },
                if p.is_initial(L::TextDecorationThickness) {
                    ""
                } else {
                    p.get(L::TextDecorationThickness)
                },
                if p.is_initial(L::TextDecorationStyle) {
                    ""
                } else {
                    p.get(L::TextDecorationStyle)
                },
                if p.is_initial(L::TextDecorationColor) {
                    ""
                } else {
                    p.get(L::TextDecorationColor)
                },
            ]);
            if out.is_empty() {
                "none".to_string()
            } else {
                out
            }
        }
        Sh::TextEmphasis => {
            let out = join_nonempty(&[
                if p.is_initial(L::TextEmphasisStyle) {
                    ""
                } else {
                    p.get(L::TextEmphasisStyle)
                },
                if p.is_initial(L::TextEmphasisColor) {
                    ""
                } else {
                    p.get(L::TextEmphasisColor)
                },
            ]);
            if out.is_empty() {
                "none".to_string()
            } else {
                out
            }
        }
        Sh::WebkitTextStroke => {
            let c = p.get(L::WebkitTextStrokeColor);
            join_nonempty(&[
                p.get(L::WebkitTextStrokeWidth),
                if c == "currentcolor" { "" } else { c },
            ])
        }
        Sh::Flex => format!(
            "{} {} {}",
            p.get(L::FlexGrow),
            p.get(L::FlexShrink),
            p.get(L::FlexBasis)
        ),
        Sh::FlexFlow => {
            let (d, w) = (p.get(L::FlexDirection), p.get(L::FlexWrap));
            let out = join_nonempty(&[
                if d == "row" { "" } else { d },
                if w == "nowrap" { "" } else { w },
            ]);
            if out.is_empty() {
                "row".to_string()
            } else {
                out
            }
        }
        Sh::PlaceContent | Sh::PlaceItems | Sh::PlaceSelf => pair(texts[0], texts[1]),
        Sh::GridTemplate => grid_template(
            p.get(L::GridTemplateRows),
            p.get(L::GridTemplateColumns),
            p.get(L::GridTemplateAreas),
        )?,
        Sh::Grid => grid(&p)?,
        Sh::GridRow | Sh::GridColumn => {
            let (s, e) = (texts[0], texts[1]);
            if e == omitted_line(s) {
                s.to_string()
            } else {
                format!("{s} / {e}")
            }
        }
        Sh::GridArea => {
            // Longhand order: row-start, column-start, row-end, column-end.
            let (rs, cs, re, ce) = (texts[0], texts[1], texts[2], texts[3]);
            let mut n = 4;
            if ce == omitted_line(cs) {
                n = 3;
                if re == omitted_line(rs) {
                    n = 2;
                    if cs == omitted_line(rs) {
                        n = 1;
                    }
                }
            }
            [rs, cs, re, ce][..n].join(" / ")
        }
        Sh::WhiteSpace => white_space(&p)?,
        Sh::TextWrap => {
            let (m, s) = (p.get(L::TextWrapMode), p.get(L::TextWrapStyle));
            let out = join_nonempty(&[
                if m == "wrap" && s != "auto" { "" } else { m },
                if s == "auto" { "" } else { s },
            ]);
            if out.is_empty() {
                "wrap".to_string()
            } else {
                out
            }
        }
        Sh::Columns => {
            let (w, c) = (p.get(L::ColumnWidth), p.get(L::ColumnCount));
            match (w, c) {
                ("auto", "auto") => "auto".to_string(),
                ("auto", c) => c.to_string(),
                (w, "auto") => w.to_string(),
                (w, c) => format!("{w} {c}"),
            }
        }
        Sh::ColumnRule => {
            // The longhands are token texts; `medium` is the initial width.
            let (w, st, c) = (
                p.get(L::ColumnRuleWidth),
                p.get(L::ColumnRuleStyle),
                p.get(L::ColumnRuleColor),
            );
            let out = join_nonempty(&[
                if w == "medium" { "" } else { w },
                if st == "none" { "" } else { st },
                if c == "currentcolor" { "" } else { c },
            ]);
            if out.is_empty() {
                "medium".to_string()
            } else {
                out
            }
        }
        Sh::Transition => transition(&p)?,
        Sh::Animation => animation(&p)?,
        Sh::Container => {
            let (n, t) = (p.get(L::ContainerName), p.get(L::ContainerType));
            if t == "normal" {
                n.to_string()
            } else {
                format!("{n} / {t}")
            }
        }
        // Not recomposable: the declared text is used when available.
        Sh::Mask
        | Sh::MaskBorder
        | Sh::PageBreakBefore
        | Sh::PageBreakAfter
        | Sh::PageBreakInside
        | Sh::WebkitBoxOrient
        | Sh::WebkitBoxAlign
        | Sh::WebkitBoxPack
        | Sh::WebkitBoxFlex
        | Sh::WebkitBoxOrdinalGroup => return None,
    })
}

fn border_image(p: &Parts<'_>) -> String {
    let src = p.get(L::BorderImageSource);
    let slice = p.get(L::BorderImageSlice);
    let width = p.get(L::BorderImageWidth);
    let outset = p.get(L::BorderImageOutset);
    let repeat = p.get(L::BorderImageRepeat);
    let mut geometry = String::new();
    let w_init = p.is_initial(L::BorderImageWidth);
    let o_init = p.is_initial(L::BorderImageOutset);
    if !p.is_initial(L::BorderImageSlice) || !w_init || !o_init {
        geometry.push_str(slice);
        if !w_init || !o_init {
            geometry.push_str(" / ");
            if !w_init {
                geometry.push_str(width);
            }
            if !o_init {
                geometry.push_str(" / ");
                geometry.push_str(outset);
            }
        }
    }
    let out = join_nonempty(&[
        if src == "none" { "" } else { src },
        &geometry,
        if p.is_initial(L::BorderImageRepeat) {
            ""
        } else {
            repeat
        },
    ]);
    if out.is_empty() {
        "none".to_string()
    } else {
        out
    }
}

fn background(p: &Parts<'_>) -> Option<String> {
    let images = split_top(p.get(L::BackgroundImage), ',');
    let n = images.len();
    let lists: Vec<Vec<&str>> = [
        L::BackgroundPositionX,
        L::BackgroundPositionY,
        L::BackgroundSize,
        L::BackgroundRepeat,
        L::BackgroundAttachment,
        L::BackgroundOrigin,
        L::BackgroundClip,
    ]
    .iter()
    .map(|l| split_top(p.get(*l), ','))
    .collect();
    if lists.iter().any(|l| l.is_empty()) {
        return None;
    }
    let color = p.get(L::BackgroundColor);
    let mut layers = Vec::with_capacity(n);
    for (k, image) in images.iter().enumerate() {
        let at = |i: usize| lists[i][k % lists[i].len()];
        let (x, y, size, repeat, attach, origin, clip) =
            (at(0), at(1), at(2), at(3), at(4), at(5), at(6));
        let mut parts: Vec<String> = Vec::new();
        if *image != "none" {
            parts.push((*image).to_string());
        }
        if (x, y) != ("0%", "0%") || size != "auto" {
            let mut pos = format!("{x} {y}");
            if size != "auto" {
                pos.push_str(" / ");
                pos.push_str(size);
            }
            parts.push(pos);
        }
        if repeat != "repeat" {
            parts.push(repeat.to_string());
        }
        if attach != "scroll" {
            parts.push(attach.to_string());
        }
        if (origin, clip) != ("padding-box", "border-box") {
            parts.push(origin.to_string());
            if clip != origin {
                parts.push(clip.to_string());
            }
        }
        if k + 1 == n && color != "rgba(0, 0, 0, 0)" {
            parts.push(color.to_string());
        }
        layers.push(if parts.is_empty() {
            "none".to_string()
        } else {
            parts.join(" ")
        });
    }
    Some(layers.join(", "))
}

fn font(p: &Parts<'_>) -> Option<String> {
    // The reset-only longhands must be initial.
    for l in [
        L::FontVariantLigatures,
        L::FontVariantNumeric,
        L::FontVariantEastAsian,
        L::FontVariantPosition,
        L::FontVariantAlternates,
        L::FontVariantEmoji,
        L::FontFeatureSettings,
        L::FontVariationSettings,
        L::FontKerning,
        L::FontOpticalSizing,
        L::FontSizeAdjust,
        L::FontLanguageOverride,
        L::FontPalette,
    ] {
        if !p.is_initial(l) {
            return None;
        }
    }
    // Only the keyword stretches fit in `font`; the resolved value is a
    // percentage, of which 100% is `normal`.
    let stretch = match p.get(L::FontStretch) {
        "100%" | "normal" => "",
        other if other.ends_with('%') => return None,
        other => other,
    };
    let lh = p.get(L::LineHeight);
    let size = if lh == "normal" {
        p.get(L::FontSize).to_string()
    } else {
        format!("{}/{lh}", p.get(L::FontSize))
    };
    let skip = |l: L| {
        if p.is_initial(l) { "" } else { p.get(l) }
    };
    Some(join_nonempty(&[
        skip(L::FontStyle),
        skip(L::FontVariantCaps),
        skip(L::FontWeight),
        stretch,
        &size,
        p.get(L::FontFamily),
    ]))
}

fn font_variant(p: &Parts<'_>) -> String {
    let order = [
        L::FontVariantLigatures,
        L::FontVariantAlternates,
        L::FontVariantCaps,
        L::FontVariantNumeric,
        L::FontVariantEastAsian,
        L::FontVariantPosition,
        L::FontVariantEmoji,
    ];
    let out = order
        .iter()
        .filter(|l| p.get(**l) != "normal")
        .map(|l| p.get(*l))
        .collect::<Vec<_>>()
        .join(" ");
    if out.is_empty() {
        "normal".to_string()
    } else {
        out
    }
}

fn white_space(p: &Parts<'_>) -> Option<String> {
    let (c, w, t) = (
        p.get(L::WhiteSpaceCollapse),
        p.get(L::TextWrapMode),
        p.get(L::WhiteSpaceTrim),
    );
    if t != "none" {
        return None;
    }
    Some(
        match (c, w) {
            ("collapse", "wrap") => "normal",
            ("collapse", "nowrap") => "nowrap",
            ("preserve", "nowrap") => "pre",
            ("preserve", "wrap") => "pre-wrap",
            ("preserve-breaks", "wrap") => "pre-line",
            ("break-spaces", "wrap") => "break-spaces",
            _ => return Some(format!("{c} {w}")),
        }
        .to_string(),
    )
}

/// `grid-template` from its three longhand texts (CSS Grid 2 §7.4).
fn grid_template(rows: &str, cols: &str, areas: &str) -> Option<String> {
    if areas == "none" {
        if rows == "none" && cols == "none" {
            return Some("none".to_string());
        }
        return Some(format!("{rows} / {cols}"));
    }
    // `"a b" 10px "c d" 20px / 1fr 2fr`: the rows' tracks go after the
    // area strings, names before them.
    let strings = split_words(areas);
    let items = split_words(rows);
    // The areas form takes an <explicit-track-list> after the `/`, and
    // plain <track-size>s for the rows: no repeat(), no subgrid.
    let not_explicit = |t: &str| t.contains("repeat(") || t.starts_with("subgrid");
    if rows == "none" || not_explicit(rows) || not_explicit(cols) {
        return None;
    }
    let mut out = Vec::new();
    let mut row = 0;
    let mut pending: Vec<&str> = Vec::new();
    for item in items {
        if item.starts_with('[') {
            pending.push(item);
        } else {
            out.append(&mut pending);
            out.push(strings.get(row)?);
            out.push(item);
            row += 1;
        }
    }
    out.append(&mut pending);
    if row != strings.len() {
        return None;
    }
    let mut text = out.join(" ");
    if cols != "none" {
        text.push_str(" / ");
        text.push_str(cols);
    }
    Some(text)
}

fn grid(p: &Parts<'_>) -> Option<String> {
    let rows = p.get(L::GridTemplateRows);
    let cols = p.get(L::GridTemplateColumns);
    let areas = p.get(L::GridTemplateAreas);
    let ar = p.get(L::GridAutoRows);
    let ac = p.get(L::GridAutoColumns);
    let flow = p.get(L::GridAutoFlow);
    if ar == "auto" && ac == "auto" && flow == "row" {
        return grid_template(rows, cols, areas);
    }
    if areas != "none" {
        return None;
    }
    let dense = flow.ends_with("dense");
    let auto_flow = if dense {
        "auto-flow dense"
    } else {
        "auto-flow"
    };
    if flow.starts_with("row") && rows == "none" && ac == "auto" {
        // `[ auto-flow && dense? ] <'grid-auto-rows'>? / <'grid-template-columns'>`
        let mut s = auto_flow.to_string();
        if ar != "auto" {
            s.push(' ');
            s.push_str(ar);
        }
        return Some(format!("{s} / {cols}"));
    }
    if flow.starts_with("column") && cols == "none" && ar == "auto" {
        // `<'grid-template-rows'> / [ auto-flow && dense? ] <'grid-auto-columns'>?`
        let mut s = auto_flow.to_string();
        if ac != "auto" {
            s.push(' ');
            s.push_str(ac);
        }
        return Some(format!("{rows} / {s}"));
    }
    None
}

/// Per-item lists of a transition or animation, cycled to `n` items.
fn item_lists<'a>(p: &Parts<'a>, ls: &[L]) -> (usize, Vec<Vec<&'a str>>) {
    let lists: Vec<Vec<&str>> = ls.iter().map(|l| split_top(p.get(*l), ',')).collect();
    let n = lists.first().map_or(0, Vec::len);
    (n, lists)
}

fn transition(p: &Parts<'_>) -> Option<String> {
    let (n, lists) = item_lists(
        p,
        &[
            L::TransitionProperty,
            L::TransitionDuration,
            L::TransitionTimingFunction,
            L::TransitionDelay,
            L::TransitionBehavior,
        ],
    );
    if lists.iter().any(|l| l.is_empty()) {
        return None;
    }
    let mut items = Vec::with_capacity(n);
    for k in 0..n {
        let at = |i: usize| lists[i][k % lists[i].len()];
        let (prop, dur, ease, delay, beh) = (at(0), at(1), at(2), at(3), at(4));
        let mut parts = vec![prop];
        if dur != "0s" || delay != "0s" {
            parts.push(dur);
        }
        if ease != "ease" {
            parts.push(ease);
        }
        if delay != "0s" {
            parts.push(delay);
        }
        if beh != "normal" {
            parts.push(beh);
        }
        items.push(parts.join(" "));
    }
    Some(items.join(", "))
}

fn animation(p: &Parts<'_>) -> Option<String> {
    let (n, lists) = item_lists(
        p,
        &[
            L::AnimationName,
            L::AnimationDuration,
            L::AnimationTimingFunction,
            L::AnimationDelay,
            L::AnimationIterationCount,
            L::AnimationDirection,
            L::AnimationFillMode,
            L::AnimationPlayState,
        ],
    );
    if lists.iter().any(|l| l.is_empty()) {
        return None;
    }
    let mut items = Vec::with_capacity(n);
    for k in 0..n {
        let at = |i: usize| lists[i][k % lists[i].len()];
        let (name, dur, ease, delay, iter, dir, fill, play) =
            (at(0), at(1), at(2), at(3), at(4), at(5), at(6), at(7));
        let mut parts = vec![name];
        if dur != "0s" || delay != "0s" {
            parts.push(dur);
        }
        if ease != "ease" {
            parts.push(ease);
        }
        if delay != "0s" {
            parts.push(delay);
        }
        if iter != "1" {
            parts.push(iter);
        }
        if dir != "normal" {
            parts.push(dir);
        }
        if fill != "none" {
            parts.push(fill);
        }
        if play != "running" {
            parts.push(play);
        }
        items.push(parts.join(" "));
    }
    Some(items.join(", "))
}

/// Split the tokens of a shorthand into the longhands that the style system
/// does not store (`Specified::Unstored`): per-longhand normalised text.
/// `None` when the shorthand's tokens are not split (those longhands are
/// then opaque and the shorthand reads back as written).
pub(super) fn split_unstored(sh: Sh, values: &[ComponentValue]) -> Option<Vec<(L, String)>> {
    match sh {
        Sh::Transition => tokens::split_transition(values),
        Sh::Animation => tokens::split_animation(values),
        Sh::ScrollMargin | Sh::ScrollPadding => tokens::split_box(values, sh.longhands()),
        Sh::OverscrollBehavior => tokens::split_pair(values, sh.longhands()),
        Sh::ContainIntrinsicSize => tokens::split_contain_intrinsic(values, sh.longhands()),
        Sh::Columns => tokens::split_columns(values),
        Sh::ColumnRule => tokens::split_column_rule(values),
        Sh::Container => tokens::split_container(values),
        Sh::PageBreakBefore | Sh::PageBreakAfter | Sh::PageBreakInside => {
            tokens::split_page_break(values, *sh.longhands().first()?)
        }
        _ => None,
    }
}
