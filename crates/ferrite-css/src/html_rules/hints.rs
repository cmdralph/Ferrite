//! HTML presentational hints (HTML §15 "Rendering": every rule marked
//! "expected to apply ... as presentational hints", plus the
//! attribute-mapping prose of §15.3.2–§15.5), as `(property, CSS value)`
//! pairs.
//!
//! <https://html.spec.whatwg.org/multipage/rendering.html>
//!
//! [`hint_declarations`] runs for every element of a page, so it
//! dispatches on the element's local-name atom through a table and returns
//! an empty (non-allocating) `Vec` for elements that have no hints.
//!
//! Inputs beyond the element's own attributes (the cascade must restyle
//! when they change):
//! - `td`/`th`: the `border`, `rules` and `cellpadding` attributes of the
//!   cell's table, and (for `th`) the `align` attribute of its row and row
//!   group;
//! - `tr`, `thead`/`tbody`/`tfoot`, `colgroup`: their table's `rules`;
//! - `a`/`area` with `href`: the document's body element's `link`/`alink`
//!   attributes and the element's `:active` state;
//! - in quirks mode, elements with default margins: their parent, siblings
//!   and children (§15.3.9 margin collapsing quirks).

use std::sync::LazyLock;

use ferrite_dom::atom::static_atom_count;
use ferrite_dom::{
    Atom, Document, ElementData, ElementState, Namespace, NodeData, NodeId, QuirksMode, atoms,
};
use ferrite_gfx::compat::{self, CompatArea};

use super::microsyntax::{
    Dimension, css_string, parse_dimension, parse_integer, parse_legacy_color,
    parse_legacy_font_size, parse_non_negative_integer, parse_nonzero_dimension, px, px_int,
    strip_ascii_ws,
};

/// One hint: a property name and its value as CSS text.
pub type Hint = (&'static str, String);

/// Element kinds with hints (or quirks-mode margin rules).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Other,
    Link,
    Body,
    Br,
    Canvas,
    Caption,
    Center,
    Col,
    Colgroup,
    Div,
    Embed,
    Font,
    Frameset,
    Heading,
    Hr,
    Iframe,
    Img,
    Input,
    Li,
    Marquee,
    Object,
    Ol,
    P,
    Pre,
    /// `thead`, `tbody`, `tfoot`.
    RowGroup,
    Table,
    Td,
    Th,
    Textarea,
    Tr,
    Ul,
    Video,
    /// The other elements with default margins (§15.3.9): `blockquote`,
    /// `dir`, `dl`, `listing`, `menu`, `plaintext`, `xmp`.
    MarginOnly,
}

impl Kind {
    /// HTML §15.3.9: "elements with default margins".
    fn has_default_margins(self) -> bool {
        matches!(
            self,
            Kind::MarginOnly | Kind::Heading | Kind::Ol | Kind::Ul | Kind::P | Kind::Pre
        )
    }
}

static KINDS: LazyLock<Vec<Kind>> = LazyLock::new(|| {
    let mut table = vec![Kind::Other; static_atom_count()];
    let entries = [
        (atoms::A, Kind::Link),
        (atoms::AREA, Kind::Link),
        (atoms::BODY, Kind::Body),
        (atoms::BR, Kind::Br),
        (atoms::CANVAS, Kind::Canvas),
        (atoms::CAPTION, Kind::Caption),
        (atoms::CENTER, Kind::Center),
        (atoms::COL, Kind::Col),
        (atoms::COLGROUP, Kind::Colgroup),
        (atoms::DIV, Kind::Div),
        (atoms::EMBED, Kind::Embed),
        (atoms::FONT, Kind::Font),
        (atoms::FRAMESET, Kind::Frameset),
        (atoms::H1, Kind::Heading),
        (atoms::H2, Kind::Heading),
        (atoms::H3, Kind::Heading),
        (atoms::H4, Kind::Heading),
        (atoms::H5, Kind::Heading),
        (atoms::H6, Kind::Heading),
        (atoms::HR, Kind::Hr),
        (atoms::IFRAME, Kind::Iframe),
        (atoms::IMG, Kind::Img),
        (atoms::INPUT, Kind::Input),
        (atoms::LI, Kind::Li),
        (atoms::MARQUEE, Kind::Marquee),
        (atoms::OBJECT, Kind::Object),
        (atoms::OL, Kind::Ol),
        (atoms::P, Kind::P),
        (atoms::PRE, Kind::Pre),
        (atoms::THEAD, Kind::RowGroup),
        (atoms::TBODY, Kind::RowGroup),
        (atoms::TFOOT, Kind::RowGroup),
        (atoms::TABLE, Kind::Table),
        (atoms::TD, Kind::Td),
        (atoms::TH, Kind::Th),
        (atoms::TEXTAREA, Kind::Textarea),
        (atoms::TR, Kind::Tr),
        (atoms::UL, Kind::Ul),
        (atoms::VIDEO, Kind::Video),
        (atoms::BLOCKQUOTE, Kind::MarginOnly),
        (atoms::DIR, Kind::MarginOnly),
        (atoms::DL, Kind::MarginOnly),
        (atoms::LISTING, Kind::MarginOnly),
        (atoms::MENU, Kind::MarginOnly),
        (atoms::PLAINTEXT, Kind::MarginOnly),
        (atoms::XMP, Kind::MarginOnly),
    ];
    for (atom, kind) in entries {
        if let Some(slot) = atom.static_index().and_then(|i| table.get_mut(i as usize)) {
            *slot = kind;
        }
    }
    table
});

#[inline]
fn kind_of(local: &Atom) -> Kind {
    local
        .static_index()
        .and_then(|i| KINDS.get(i as usize).copied())
        .unwrap_or(Kind::Other)
}

/// The value of the un-namespaced attribute `name`.
#[inline]
fn attr<'a>(el: &'a ElementData, name: &str) -> Option<&'a str> {
    el.attrs
        .iter()
        .find(|a| a.name.ns == Namespace::None && a.name.local.as_str() == name)
        .map(|a| a.value.as_str())
}

#[inline]
fn has_attr(el: &ElementData, name: &str) -> bool {
    attr(el, name).is_some()
}

/// `[name=value i]`: the attribute's whole value, ASCII case-insensitively.
#[inline]
fn attr_is(el: &ElementData, name: &str, value: &str) -> bool {
    attr(el, name).is_some_and(|v| v.eq_ignore_ascii_case(value))
}

fn html_element(doc: &Document, id: NodeId) -> Option<&ElementData> {
    doc.get(id)
        .and_then(|n| n.as_element())
        .filter(|e| e.name.ns == Namespace::Html)
}

fn is_html(doc: &Document, id: NodeId, local: &Atom) -> bool {
    html_element(doc, id).is_some_and(|e| &e.name.local == local)
}

/// The presentational hints of `element`, in the order the spec lists
/// them (later pairs win over earlier ones for the same property). Values
/// are CSS text for `property`; URLs are left relative (the caller parses
/// them with the document base URL). Unsupported features met here are
/// reported to the compat log.
///
/// Elements that are not HTML elements, and HTML elements without
/// relevant attributes, get an empty `Vec` without allocating.
pub fn hint_declarations(doc: &Document, element: NodeId) -> Vec<Hint> {
    let mut out = Vec::new();
    let Some(el) = html_element(doc, element) else {
        return out;
    };
    let kind = kind_of(&el.name.local);
    if kind == Kind::Other {
        return out;
    }
    let quirks = doc.quirks_mode() == QuirksMode::Quirks;
    match kind {
        Kind::Other | Kind::MarginOnly => {}
        Kind::Link => link(doc, el, &mut out),
        Kind::Body => body(el, &mut out),
        Kind::Br => br(el, &mut out),
        Kind::Canvas => aspect_ratio_integers(el, &mut out),
        Kind::Caption => {
            // §15.3.8
            if attr_is(el, "align", "bottom") {
                push(&mut out, "caption-side", "bottom");
            }
        }
        Kind::Center => {
            // §15.3.3: centers text and aligns descendants to the center.
            push(&mut out, "text-align", "-webkit-center");
        }
        Kind::Col => {
            // §15.3.8: maps to the dimension property 'width'.
            dimension(el, "width", "width", &mut out);
        }
        Kind::Colgroup => {
            // §15.3.8: table[rules=groups i] > colgroup.
            if parent_table_rules(doc, element).is_some_and(|r| r.eq_ignore_ascii_case("groups")) {
                push(&mut out, "border-inline-width", "1px");
                push(&mut out, "border-inline-style", "solid");
            }
        }
        Kind::Div => div_align(el, &mut out),
        Kind::Embed => {
            replaced_align(el, &mut out);
            space(el, &mut out);
            width_height(el, &mut out);
        }
        Kind::Font => font(el, &mut out),
        Kind::Frameset => compat::report(
            CompatArea::Html,
            "frameset",
            "frameset documents are not rendered (HTML §15.6)",
        ),
        Kind::Heading | Kind::P => {
            // §15.3.8 (hint rules for p and h1-h6).
            if let Some(v) = attr(el, "align").and_then(simple_text_align) {
                push(&mut out, "text-align", v);
            }
        }
        Kind::Hr => hr(el, &mut out),
        Kind::Iframe => {
            replaced_align(el, &mut out);
            width_height(el, &mut out);
            // §15.4.3: frameborder parsing as zero or as an error.
            if let Some(v) = attr(el, "frameborder")
                && parse_integer(v).is_none_or(|n| n == 0)
            {
                push(&mut out, "border-width", "0");
            }
        }
        Kind::Img => {
            replaced_align(el, &mut out);
            space(el, &mut out);
            border_attr(el, &mut out);
            width_height(el, &mut out);
            aspect_ratio_dimensions(el, &mut out);
        }
        Kind::Input => input(el, &mut out),
        Kind::Li => {
            list_type(el, true, true, &mut out);
            // §15.3.7: li value → counter-set.
            if let Some(v) = attr(el, "value").and_then(parse_integer) {
                out.push(("counter-set", format!("list-item {}", clamp_i32(v))));
            }
        }
        Kind::Marquee => {
            // §15.5.13
            bgcolor(el, &mut out);
            width_height(el, &mut out);
            space(el, &mut out);
            compat::report(
                CompatArea::Html,
                "marquee",
                "rendered as a static inline-block (no scrolling)",
            );
        }
        Kind::Object => {
            replaced_align(el, &mut out);
            space(el, &mut out);
            border_attr(el, &mut out);
            width_height(el, &mut out);
        }
        Kind::Ol => {
            list_type(el, true, false, &mut out);
            ol_counter(el, &mut out);
        }
        Kind::Pre => {
            // §15.3.3: pre[wrap] { white-space: pre-wrap; }
            if has_attr(el, "wrap") {
                push(&mut out, "white-space", "pre-wrap");
            }
        }
        Kind::RowGroup => {
            table_part(el, false, &mut out);
            // §15.3.8: table[rules=groups i] > thead/tbody/tfoot.
            if parent_table_rules(doc, element).is_some_and(|r| r.eq_ignore_ascii_case("groups")) {
                push(&mut out, "border-block-width", "1px");
                push(&mut out, "border-block-style", "solid");
            }
        }
        Kind::Table => table(el, &mut out),
        Kind::Td | Kind::Th => cell(doc, element, el, kind, quirks, &mut out),
        Kind::Textarea => textarea(el, &mut out),
        Kind::Tr => {
            table_part(el, false, &mut out);
            // §15.3.8: table[rules=rows i] > tr, ... > tbody > tr, ...
            if row_table(doc, element)
                .and_then(|t| html_element(doc, t))
                .and_then(|t| attr(t, "rules"))
                .is_some_and(|r| r.eq_ignore_ascii_case("rows"))
            {
                push(&mut out, "border-block-width", "1px");
                push(&mut out, "border-block-style", "solid");
            }
        }
        Kind::Ul => list_type(el, false, true, &mut out),
        Kind::Video => {
            width_height(el, &mut out);
            aspect_ratio_dimensions(el, &mut out);
        }
    }
    if quirks && kind.has_default_margins() {
        margin_collapsing_quirks(doc, element, kind, &mut out);
    }
    out
}

#[inline]
fn push(out: &mut Vec<Hint>, property: &'static str, value: &str) {
    out.push((property, value.to_owned()));
}

fn clamp_i32(v: i64) -> i64 {
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX))
}

// --- shared attribute mappings (HTML §15.2) ------------------------------------

/// "Maps to the dimension property": rules for parsing dimension values.
fn dimension(el: &ElementData, name: &str, property: &'static str, out: &mut Vec<Hint>) {
    if let Some(d) = attr(el, name).and_then(parse_dimension) {
        out.push((property, d.to_css()));
    }
}

/// "Maps to the dimension property (ignoring zero)".
fn dimension_ignoring_zero(
    el: &ElementData,
    name: &str,
    property: &'static str,
    out: &mut Vec<Hint>,
) {
    if let Some(d) = attr(el, name).and_then(parse_nonzero_dimension) {
        out.push((property, d.to_css()));
    }
}

/// `width`/`height` map to the dimension properties `width`/`height`.
fn width_height(el: &ElementData, out: &mut Vec<Hint>) {
    dimension(el, "width", "width", out);
    dimension(el, "height", "height", out);
}

/// `hspace` maps to the dimension properties margin-left/right, `vspace`
/// to margin-top/bottom (§15.4.3, §15.5.13).
fn space(el: &ElementData, out: &mut Vec<Hint>) {
    if let Some(d) = attr(el, "hspace").and_then(parse_dimension) {
        let v = d.to_css();
        out.push(("margin-left", v.clone()));
        out.push(("margin-right", v));
    }
    if let Some(d) = attr(el, "vspace").and_then(parse_dimension) {
        let v = d.to_css();
        out.push(("margin-top", v.clone()));
        out.push(("margin-bottom", v));
    }
}

/// "Map to the aspect-ratio property (using dimension rules)" (§15.2) for
/// `width`/`height`: both present, both parse as dimension values, and
/// neither is a percentage.
fn aspect_ratio_dimensions(el: &ElementData, out: &mut Vec<Hint>) {
    let (Some(w), Some(h)) = (
        attr(el, "width").and_then(parse_dimension),
        attr(el, "height").and_then(parse_dimension),
    ) else {
        return;
    };
    if let (Dimension::Length(w), Dimension::Length(h)) = (w, h) {
        out.push(("aspect-ratio", aspect_ratio(w, h)));
    }
}

/// "Map to the aspect-ratio property" (§15.2): both attributes parse as
/// non-negative integers (`canvas`).
fn aspect_ratio_integers(el: &ElementData, out: &mut Vec<Hint>) {
    if let (Some(w), Some(h)) = (
        attr(el, "width").and_then(parse_non_negative_integer),
        attr(el, "height").and_then(parse_non_negative_integer),
    ) {
        // Exact below the clamp in `number`.
        out.push(("aspect-ratio", aspect_ratio(w as f64, h as f64)));
    }
}

fn aspect_ratio(w: f64, h: f64) -> String {
    let w = super::microsyntax::number(w);
    let h = super::microsyntax::number(h);
    format!("auto {w} / {h}")
}

/// `bgcolor` → `background-color` (legacy color).
fn bgcolor(el: &ElementData, out: &mut Vec<Hint>) {
    if let Some(c) = attr(el, "bgcolor").and_then(parse_legacy_color) {
        out.push(("background-color", c.to_css()));
    }
}

/// `background` (non-empty) → `background-image`. The URL is resolved
/// against the document base URL when the value is parsed (the caller's
/// `ParserContext::base_url`).
fn background(el: &ElementData, out: &mut Vec<Hint>) {
    if let Some(v) = attr(el, "background") {
        let v = strip_ascii_ws(v);
        if !v.is_empty() {
            out.push(("background-image", format!("url({})", css_string(v))));
        }
    }
}

/// `align` on `embed`, `iframe`, `img`, `object` and image buttons
/// (§15.4.3).
fn replaced_align(el: &ElementData, out: &mut Vec<Hint>) {
    let Some(v) = attr(el, "align") else { return };
    let (property, value) = if v.eq_ignore_ascii_case("left") {
        ("float", "left")
    } else if v.eq_ignore_ascii_case("right") {
        ("float", "right")
    } else if v.eq_ignore_ascii_case("top") {
        ("vertical-align", "top")
    } else if v.eq_ignore_ascii_case("baseline") {
        ("vertical-align", "baseline")
    } else if v.eq_ignore_ascii_case("texttop") {
        ("vertical-align", "text-top")
    } else if v.eq_ignore_ascii_case("absmiddle") || v.eq_ignore_ascii_case("abscenter") {
        ("vertical-align", "middle")
    } else if v.eq_ignore_ascii_case("bottom") {
        ("vertical-align", "bottom")
    } else if v.eq_ignore_ascii_case("center") || v.eq_ignore_ascii_case("middle") {
        // "aligns the vertical middle of the element with the parent
        // element's baseline": no standard vertical-align value does
        // this; 'middle' adds half the parent's x-height.
        compat::report(
            CompatArea::Css,
            "align=middle on replaced elements",
            "approximated with vertical-align: middle (HTML §15.4.3)",
        );
        ("vertical-align", "middle")
    } else {
        return;
    };
    push(out, property, value);
}

/// `border` on `img`, `object` and image buttons (§15.4.3): a value
/// greater than zero sets all four border widths and solid styles.
fn border_attr(el: &ElementData, out: &mut Vec<Hint>) {
    if let Some(n) = attr(el, "border").and_then(parse_non_negative_integer)
        && n > 0
    {
        out.push(("border-width", px_int(n)));
        push(out, "border-style", "solid");
    }
}

/// `align` on `p` and `h1`–`h6` (§15.3.8 hints).
fn simple_text_align(v: &str) -> Option<&'static str> {
    ["left", "right", "center", "justify"]
        .into_iter()
        .find(|k| v.eq_ignore_ascii_case(k))
}

/// The legacy alignment of `div` (§15.3.3) and table parts (§15.3.8):
/// `center`/`middle` center text and align descendants (the
/// `-webkit-center` family does both), `justify` justifies.
fn legacy_text_align(v: &str) -> Option<&'static str> {
    if v.eq_ignore_ascii_case("center") || v.eq_ignore_ascii_case("middle") {
        Some("-webkit-center")
    } else if v.eq_ignore_ascii_case("left") {
        Some("-webkit-left")
    } else if v.eq_ignore_ascii_case("right") {
        Some("-webkit-right")
    } else if v.eq_ignore_ascii_case("justify") {
        Some("justify")
    } else {
        None
    }
}

fn div_align(el: &ElementData, out: &mut Vec<Hint>) {
    if let Some(v) = attr(el, "align").and_then(legacy_text_align) {
        push(out, "text-align", v);
    }
}

// --- §15.3.2 The page -----------------------------------------------------------

fn body(el: &ElementData, out: &mut Vec<Hint>) {
    // The first attribute that exists maps to the pixel length property;
    // if it does not parse, the 8px default (the UA sheet's body margin)
    // applies. (The container frame's attributes are not consulted: frame
    // documents are not rendered yet.)
    let vertical = attr(el, "marginheight").or_else(|| attr(el, "topmargin"));
    if let Some(n) = vertical.and_then(parse_non_negative_integer) {
        let v = px_int(n);
        out.push(("margin-top", v.clone()));
        out.push(("margin-bottom", v));
    }
    let horizontal = attr(el, "marginwidth").or_else(|| attr(el, "leftmargin"));
    if let Some(n) = horizontal.and_then(parse_non_negative_integer) {
        let v = px_int(n);
        out.push(("margin-left", v.clone()));
        out.push(("margin-right", v));
    }
    background(el, out);
    bgcolor(el, out);
    if let Some(c) = attr(el, "text").and_then(parse_legacy_color) {
        out.push(("color", c.to_css()));
    }
}

/// `link`/`alink` of the document's body element color `:link` and
/// `:any-link:active` elements (§15.3.2). The current text maps them to
/// the document's LinkText/ActiveText system colors; a hint on each link
/// element is equivalent for the UA's `:link`/`:any-link:active` rules.
/// Nothing matches `:visited` (history is not exposed), so `vlink` never
/// applies.
fn link(doc: &Document, el: &ElementData, out: &mut Vec<Hint>) {
    if !has_attr(el, "href") {
        return;
    }
    let Some(body) = doc
        .body()
        .filter(|&b| is_html(doc, b, &atoms::BODY))
        .and_then(|b| html_element(doc, b))
    else {
        return;
    };
    let active = el.state.contains(ElementState::ACTIVE);
    let color = active
        .then(|| attr(body, "alink").and_then(parse_legacy_color))
        .flatten()
        .or_else(|| attr(body, "link").and_then(parse_legacy_color));
    if let Some(c) = color {
        out.push(("color", c.to_css()));
    }
}

// --- §15.3.3 / §15.3.4 ----------------------------------------------------------

fn br(el: &ElementData, out: &mut Vec<Hint>) {
    let Some(v) = attr(el, "clear") else { return };
    let value = if v.eq_ignore_ascii_case("left") {
        "left"
    } else if v.eq_ignore_ascii_case("right") {
        "right"
    } else if v.eq_ignore_ascii_case("all") || v.eq_ignore_ascii_case("both") {
        "both"
    } else {
        return;
    };
    push(out, "clear", value);
}

fn font(el: &ElementData, out: &mut Vec<Hint>) {
    if let Some(c) = attr(el, "color").and_then(parse_legacy_color) {
        out.push(("color", c.to_css()));
    }
    if let Some(face) = attr(el, "face")
        && !strip_ascii_ws(face).is_empty()
    {
        push(out, "font-family", face);
    }
    if let Some(size) = attr(el, "size").and_then(parse_legacy_font_size) {
        push(out, "font-size", size);
    }
}

// --- §15.3.7 Lists ------------------------------------------------------------

/// `type` on `ol` (`ordered`), `ul` (`unordered`) or `li` (both).
fn list_type(el: &ElementData, ordered: bool, unordered: bool, out: &mut Vec<Hint>) {
    let Some(v) = attr(el, "type") else { return };
    // ol[type="1"], [type=a s], [type=A s], [type=i s], [type=I s]:
    // case-sensitive.
    let ordered_value = match v {
        "1" => Some("decimal"),
        "a" => Some("lower-alpha"),
        "A" => Some("upper-alpha"),
        "i" => Some("lower-roman"),
        "I" => Some("upper-roman"),
        _ => None,
    };
    if ordered && let Some(value) = ordered_value {
        push(out, "list-style-type", value);
        return;
    }
    // ul[type=none i], disc, circle, square: case-insensitive.
    if unordered
        && let Some(value) = ["none", "disc", "circle", "square"]
            .into_iter()
            .find(|k| v.eq_ignore_ascii_case(k))
    {
        push(out, "list-style-type", value);
    }
}

/// `ol` `start` and `reversed` → `counter-reset` on `list-item`.
fn ol_counter(el: &ElementData, out: &mut Vec<Hint>) {
    let start = attr(el, "start").and_then(parse_integer).map(clamp_i32);
    if has_attr(el, "reversed") {
        let value = match start {
            Some(v) => format!("reversed(list-item) {}", clamp_i32(v + 1)),
            None => "reversed(list-item)".to_owned(),
        };
        out.push(("counter-reset", value));
    } else if let Some(v) = start {
        out.push(("counter-reset", format!("list-item {}", clamp_i32(v - 1))));
    }
}

// --- §15.3.8 Tables -----------------------------------------------------------

fn is_rules_value(v: &str) -> bool {
    ["none", "groups", "rows", "cols", "all"]
        .into_iter()
        .any(|k| v.eq_ignore_ascii_case(k))
}

fn table(el: &ElementData, out: &mut Vec<Hint>) {
    // table[align]
    if let Some(v) = attr(el, "align") {
        if v.eq_ignore_ascii_case("left") {
            push(out, "float", "left");
        } else if v.eq_ignore_ascii_case("right") {
            push(out, "float", "right");
        } else if v.eq_ignore_ascii_case("center") {
            push(out, "margin-inline-start", "auto");
            push(out, "margin-inline-end", "auto");
        }
    }
    // table[rules=...] { border-style: hidden; border-collapse: collapse; }
    if attr(el, "rules").is_some_and(is_rules_value) {
        push(out, "border-style", "hidden");
        push(out, "border-collapse", "collapse");
    }
    // The border attribute maps to the pixel length properties
    // border-*-width, 1px if it does not parse; table[border] { border-style:
    // outset } only if border is not equivalent to zero.
    if let Some(b) = attr(el, "border") {
        let n = parse_non_negative_integer(b);
        out.push(("border-width", px_int(n.unwrap_or(1))));
        if n != Some(0) {
            push(out, "border-style", "outset");
        }
    }
    // table[frame=...]
    if let Some(f) = attr(el, "frame") {
        let style = [
            ("void", "hidden"),
            ("above", "outset hidden hidden hidden"),
            ("below", "hidden hidden outset hidden"),
            ("hsides", "outset hidden outset hidden"),
            ("lhs", "hidden hidden hidden outset"),
            ("rhs", "hidden outset hidden hidden"),
            ("vsides", "hidden outset"),
            ("box", "outset"),
            ("border", "outset"),
        ]
        .into_iter()
        .find(|(k, _)| f.eq_ignore_ascii_case(k));
        if let Some((_, style)) = style {
            push(out, "border-style", style);
        }
    }
    if let Some(n) = attr(el, "cellspacing").and_then(parse_non_negative_integer) {
        out.push(("border-spacing", px_int(n)));
    }
    dimension_ignoring_zero(el, "width", "width", out);
    dimension(el, "height", "height", out);
    background(el, out);
    bgcolor(el, out);
    if let Some(c) = attr(el, "bordercolor").and_then(parse_legacy_color) {
        out.push(("border-color", c.to_css()));
    }
}

/// `align`, `valign`, `background`, `bgcolor` and `height` of `thead`,
/// `tbody`, `tfoot`, `tr` (and `td`/`th`, with `cell` set: their heights
/// ignore zero).
fn table_part(el: &ElementData, cell: bool, out: &mut Vec<Hint>) {
    if let Some(v) = attr(el, "align") {
        if v.eq_ignore_ascii_case("absmiddle") {
            push(out, "text-align", "center");
        } else if let Some(a) = legacy_text_align(v) {
            push(out, "text-align", a);
        }
    }
    if let Some(v) = attr(el, "valign")
        && let Some(k) = ["top", "middle", "bottom", "baseline"]
            .into_iter()
            .find(|k| v.eq_ignore_ascii_case(k))
    {
        push(out, "vertical-align", k);
    }
    background(el, out);
    bgcolor(el, out);
    if cell {
        dimension_ignoring_zero(el, "width", "width", out);
        dimension_ignoring_zero(el, "height", "height", out);
    } else {
        dimension(el, "height", "height", out);
    }
}

/// Whether an `align` value would set `text-align` on a table part.
fn is_table_part_align(v: &str) -> bool {
    v.eq_ignore_ascii_case("absmiddle") || legacy_text_align(v).is_some()
}

/// The table of a `tr` whose parent is a `table`, or a `thead`/`tbody`/
/// `tfoot` child of a `table` (the structure the §15.3.8 selectors use).
fn row_table(doc: &Document, tr: NodeId) -> Option<NodeId> {
    let parent = doc.parent(tr)?;
    let p = html_element(doc, parent)?;
    if p.name.local == atoms::TABLE {
        return Some(parent);
    }
    if [atoms::THEAD, atoms::TBODY, atoms::TFOOT].contains(&p.name.local) {
        let grand = doc.parent(parent)?;
        return is_html(doc, grand, &atoms::TABLE).then_some(grand);
    }
    None
}

/// The `rules` attribute of the parent `table` of a row group or colgroup.
fn parent_table_rules(doc: &Document, element: NodeId) -> Option<&str> {
    let parent = doc.parent(element)?;
    let t = html_element(doc, parent).filter(|t| t.name.local == atoms::TABLE)?;
    attr(t, "rules")
}

fn cell(
    doc: &Document,
    element: NodeId,
    el: &ElementData,
    kind: Kind,
    quirks: bool,
    out: &mut Vec<Hint>,
) {
    let row = doc.parent(element).filter(|&p| is_html(doc, p, &atoms::TR));
    // The UA's `th { text-align: center }` stands for "th whose parent's
    // computed text-align is initial" (§15.3.8). When the row or its row
    // group has an align hint, the parent's value is not initial, so the
    // th inherits instead.
    if kind == Kind::Th
        && !attr(el, "align").is_some_and(is_table_part_align)
        && let Some(row) = row
    {
        let row_aligned = |id: NodeId| {
            html_element(doc, id)
                .and_then(|e| attr(e, "align"))
                .is_some_and(is_table_part_align)
        };
        let group_aligned = doc
            .parent(row)
            .filter(|&g| {
                html_element(doc, g).is_some_and(|e| {
                    [atoms::THEAD, atoms::TBODY, atoms::TFOOT].contains(&e.name.local)
                })
            })
            .is_some_and(row_aligned);
        if row_aligned(row) || group_aligned {
            push(out, "text-align", "inherit");
        }
    }
    table_part(el, true, out);
    if has_attr(el, "nowrap") {
        // In quirks mode a nowrap cell with a width that is a (nonzero)
        // length gets white-space: normal instead.
        let width_is_length = attr(el, "width")
            .and_then(parse_nonzero_dimension)
            .is_some_and(|d| matches!(d, Dimension::Length(_)));
        let value = if quirks && width_is_length {
            "normal"
        } else {
            "nowrap"
        };
        push(out, "white-space", value);
    }
    let Some(table) = row
        .and_then(|r| row_table(doc, r))
        .and_then(|t| html_element(doc, t))
    else {
        return;
    };
    // table[border] > ... > td: only if border is not equivalent to zero.
    if let Some(b) = attr(table, "border")
        && parse_non_negative_integer(b) != Some(0)
    {
        push(out, "border-width", "1px");
        push(out, "border-style", "inset");
    }
    if let Some(r) = attr(table, "rules") {
        if ["none", "groups", "rows"]
            .into_iter()
            .any(|k| r.eq_ignore_ascii_case(k))
        {
            push(out, "border-width", "1px");
            push(out, "border-style", "none");
        } else if r.eq_ignore_ascii_case("cols") {
            push(out, "border-width", "1px");
            push(out, "border-block-style", "none");
            push(out, "border-inline-style", "solid");
        } else if r.eq_ignore_ascii_case("all") {
            push(out, "border-width", "1px");
            push(out, "border-style", "solid");
        }
    }
    // cellpadding applies to the cells of the table.
    if let Some(n) = attr(table, "cellpadding").and_then(parse_non_negative_integer) {
        out.push(("padding", px_int(n)));
    }
}

// --- §15.3.11 hr ----------------------------------------------------------------

fn hr(el: &ElementData, out: &mut Vec<Hint>) {
    if let Some(v) = attr(el, "align") {
        let margins = if v.eq_ignore_ascii_case("left") {
            Some(("0", "auto"))
        } else if v.eq_ignore_ascii_case("right") {
            Some(("auto", "0"))
        } else if v.eq_ignore_ascii_case("center") {
            Some(("auto", "auto"))
        } else {
            None
        };
        if let Some((left, right)) = margins {
            push(out, "margin-left", left);
            push(out, "margin-right", right);
        }
    }
    let color = attr(el, "color");
    let colored_or_noshade = color.is_some() || has_attr(el, "noshade");
    if colored_or_noshade {
        push(out, "border-style", "solid");
    }
    if let Some(c) = color.and_then(parse_legacy_color) {
        out.push(("color", c.to_css()));
    }
    if let Some(n) = attr(el, "size").and_then(parse_non_negative_integer) {
        if colored_or_noshade {
            // Half the value on each side (n is at most i64::MAX; the
            // clamp in `px` bounds the text).
            out.push(("border-width", px(n as f64 / 2.0)));
        } else if n == 1 {
            push(out, "border-bottom-width", "0");
        } else if n > 1 {
            out.push(("height", px_int(n - 2)));
        }
    }
    dimension(el, "width", "width", out);
}

// --- §15.4 / §15.5 form controls --------------------------------------------------

/// The `type` values of input elements whose state is not Text-like
/// (anything else, including invalid values, is the Text state or one of
/// the text-entry states).
const NON_TEXT_INPUT_TYPES: [&str; 16] = [
    "hidden",
    "checkbox",
    "radio",
    "file",
    "image",
    "range",
    "color",
    "submit",
    "reset",
    "button",
    "date",
    "month",
    "week",
    "time",
    "datetime-local",
    "number",
];

fn input(el: &ElementData, out: &mut Vec<Hint>) {
    let ty = attr(el, "type");
    if ty.is_some_and(|t| t.eq_ignore_ascii_case("image")) {
        // §15.4.3 image buttons.
        replaced_align(el, out);
        space(el, out);
        border_attr(el, out);
        width_height(el, out);
        aspect_ratio_dimensions(el, out);
        return;
    }
    let text_like = ty.is_none_or(|t| {
        !NON_TEXT_INPUT_TYPES
            .iter()
            .any(|k| t.eq_ignore_ascii_case(k))
    });
    if text_like {
        // Milestone 2 approximation of the intrinsic inline size of
        // text-entry inputs (§15.5.6: (size - 1) × average + maximum
        // character width, size defaulting to 20), until form controls get
        // real intrinsic sizes (Milestone 5). Not a presentational hint in
        // the spec; author CSS still wins.
        let size = attr(el, "size")
            .and_then(parse_non_negative_integer)
            .filter(|&n| n > 0)
            .unwrap_or(20)
            .min(100_000);
        out.push(("width", format!("{size}ch")));
    }
}

fn textarea(el: &ElementData, out: &mut Vec<Hint>) {
    // §15.5.17: wrap=off → white-space: pre.
    if attr_is(el, "wrap", "off") {
        push(out, "white-space", "pre");
    }
    // Milestone 2 approximation of the textarea effective width and height
    // (§15.5.17: cols × average character width, rows × line height;
    // scroll bars are not drawn yet). Not hints in the spec.
    let cols = attr(el, "cols")
        .and_then(parse_non_negative_integer)
        .filter(|&n| n > 0)
        .unwrap_or(20)
        .min(100_000);
    let rows = attr(el, "rows")
        .and_then(parse_non_negative_integer)
        .filter(|&n| n > 0)
        .unwrap_or(2)
        .min(100_000);
    out.push(("width", format!("{cols}ch")));
    // `line-height: normal` is about 1.2em; `rows` is at most 100000, so
    // tenths of an em stay exact integers.
    let tenths = rows * 12;
    out.push(("height", format!("{}.{}em", tenths / 10, tenths % 10)));
}

// --- §15.3.9 Margin collapsing quirks ------------------------------------------------

/// A node is substantial if it is a text node that is not inter-element
/// whitespace, or an element node.
fn is_substantial(doc: &Document, id: NodeId) -> bool {
    match doc.get(id).map(|n| &n.data) {
        Some(NodeData::Element(_)) => true,
        Some(NodeData::Text(t)) => !t.chars().all(super::microsyntax::is_ascii_ws),
        _ => false,
    }
}

/// An element is blank if none of its children are substantial.
fn is_blank(doc: &Document, id: NodeId) -> bool {
    !doc.children(id).any(|c| is_substantial(doc, c))
}

fn has_substantial_previous_sibling(doc: &Document, id: NodeId) -> bool {
    let mut cur = doc.prev_sibling(id);
    while let Some(s) = cur {
        if is_substantial(doc, s) {
            return true;
        }
        cur = doc.prev_sibling(s);
    }
    false
}

fn has_substantial_following_sibling(doc: &Document, id: NodeId) -> bool {
    let mut cur = doc.next_sibling(id);
    while let Some(s) = cur {
        if is_substantial(doc, s) {
            return true;
        }
        cur = doc.next_sibling(s);
    }
    false
}

/// HTML §15.3.9, quirks mode only. The spec states these as UA-level
/// rules; Selectors cannot express "substantial" siblings or "blank"
/// elements, so they are hints here (author level, zero specificity: author
/// rules still win, and only `revert` could tell the difference).
fn margin_collapsing_quirks(doc: &Document, element: NodeId, kind: Kind, out: &mut Vec<Hint>) {
    let Some(parent) = doc.parent(element) else {
        return;
    };
    let Some(p) = html_element(doc, parent) else {
        return;
    };
    let in_cell = p.name.local == atoms::TD || p.name.local == atoms::TH;
    if !in_cell && p.name.local != atoms::BODY {
        return;
    }
    let mut start_zero = false;
    let mut end_zero = false;
    let mut blank = None;
    if !has_substantial_previous_sibling(doc, element) {
        start_zero = true;
        let b = is_blank(doc, element);
        blank = Some(b);
        end_zero = b;
    }
    if in_cell {
        let no_following = !has_substantial_following_sibling(doc, element);
        if no_following && blank.unwrap_or_else(|| is_blank(doc, element)) {
            start_zero = true;
        }
        if no_following && kind == Kind::P {
            end_zero = true;
        }
    }
    if start_zero {
        push(out, "margin-block-start", "0");
    }
    if end_zero {
        push(out, "margin-block-end", "0");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_table_covers_static_atoms() {
        assert_eq!(kind_of(&atoms::TD), Kind::Td);
        assert_eq!(kind_of(&atoms::SPAN), Kind::Other);
        assert_eq!(kind_of(&Atom::from("custom-element")), Kind::Other);
        assert_eq!(KINDS.len(), static_atom_count());
    }

    #[test]
    fn non_elements_and_foreign_elements_have_no_hints() {
        let mut doc = Document::new();
        let root = doc.root();
        assert!(hint_declarations(&doc, root).is_empty());
        let svg = doc.create_element(
            ferrite_dom::QualName::new(None, Namespace::Svg, atoms::IMG),
            vec![ferrite_dom::Attribute::new(
                ferrite_dom::QualName::attr(atoms::WIDTH),
                "10",
            )],
        );
        assert!(hint_declarations(&doc, svg).is_empty());
        let text = doc.create_text("x");
        assert!(hint_declarations(&doc, text).is_empty());
    }
}
