//! Property knowledge: the longhand/shorthand tables, property value parsing,
//! computed-value computation, and HTML presentational hints.
//!
//! CONTRACT between the cascade (`crate::cascade`, `crate::stylist`) and the
//! property code. The cascade never inspects specified values: it
//! - asks [`parse_declaration`] to turn a parsed declaration into longhand
//!   [`PropertyDeclaration`]s (shorthands are expanded at parse time;
//!   anything containing `var()` becomes [`DeclaredValue::WithVariables`]),
//! - collects, sorts and filters the applicable declarations for an element,
//! - and hands them to [`compute_style`] in ascending cascade priority.
//!
//! # Layout of this module
//!
//! | File | Contents |
//! |---|---|
//! | `longhands.rs` | the longhand table (`longhands!`), the `Specified` value type and every longhand grammar |
//! | `shorthands.rs` | the shorthand table and grammars |
//! | `numeric.rs` | lengths, numbers, angles, … and the math functions (CSS Values 4 §5–§10) |
//! | `color.rs` | `<color>` (CSS Color 4/5) |
//! | `image.rs` | `<url>`, `<position>`, `<image>`, gradients |
//! | `font.rs`, `effects.rs`, `grid.rs`, `content.rs` | grammars of those property families |
//! | `shapes.rs` | `clip-path`, `<basic-shape>` and SVG path data (CSS Masking 1, CSS Shapes 1) |
//! | `border_image.rs` | `border-image` and its longhands (CSS Backgrounds 3 §4) |
//! | `custom.rs` | custom properties and `var()`/`env()` substitution (CSS Variables 1) |
//! | `compute.rs` | [`compute_style`]: cascade value processing (CSS Cascade 5 §4) |

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use ferrite_dom::{Document, NodeId};
use ferrite_gfx::compat::{CompatArea, report};
use ferrite_gfx::{Color, Size, TextMeasurer};

use crate::computed::ComputedStyle;
use crate::syntax::{ComponentValue, RawDeclaration, Token};

pub(crate) mod border_image;
pub(crate) mod color;
pub(crate) mod compute;
pub(crate) mod content;
pub(crate) mod custom;
pub(crate) mod effects;
pub(crate) mod font;
pub(crate) mod grid;
pub(crate) mod image;
pub(crate) mod input;
pub(crate) mod longhands;
pub(crate) mod numeric;
pub(crate) mod shapes;
pub(crate) mod shorthands;

use input::Input;
use longhands::{L, LG, NA, RP, Specified};
use shorthands::Sh;

/// A longhand property (index into the property table).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LonghandId(pub u16);

impl LonghandId {
    /// Look up a longhand by its (lower-case) name. Aliases resolve to
    /// their target.
    pub fn from_name(name: &str) -> Option<LonghandId> {
        match lookup(name)? {
            PropId::Longhand(l) => Some(LonghandId(l as u16)),
            _ => None,
        }
    }

    /// The property's canonical name.
    pub fn name(self) -> &'static str {
        L::from_index(self.0).map_or("", L::name)
    }

    /// Whether the property is inherited by default.
    pub fn is_inherited(self) -> bool {
        L::from_index(self.0).is_some_and(L::inherited)
    }

    /// Number of longhands in the table.
    pub fn count() -> usize {
        longhands::COUNT
    }
}

/// CSS-wide keywords (CSS Cascade 5 §7.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CssWideKeyword {
    Initial,
    Inherit,
    Unset,
    Revert,
    RevertLayer,
}

impl CssWideKeyword {
    fn parse(ident: &str) -> Option<CssWideKeyword> {
        input::keyword(
            ident,
            &[
                ("initial", CssWideKeyword::Initial),
                ("inherit", CssWideKeyword::Inherit),
                ("unset", CssWideKeyword::Unset),
                ("revert", CssWideKeyword::Revert),
                ("revert-layer", CssWideKeyword::RevertLayer),
            ],
        )
    }

    /// The keyword if `values` is exactly one CSS-wide keyword.
    pub(crate) fn from_values(values: &[ComponentValue]) -> Option<CssWideKeyword> {
        let mut it = values.iter().filter(|v| !v.is_whitespace());
        match (it.next(), it.next()) {
            (Some(ComponentValue::Token(Token::Ident(s))), None) => CssWideKeyword::parse(s),
            _ => None,
        }
    }
}

/// A parsed, property-specific specified value. Opaque to the cascade.
#[derive(Clone, Debug, PartialEq)]
pub struct SpecifiedValue {
    pub(crate) value: Specified,
}

/// A value containing `var()` / `env()` (CSS Variables 1 §3): parsed after
/// substitution at computed-value time. For a shorthand, every longhand gets
/// the same unparsed value with `from_shorthand` set.
#[derive(Clone, Debug, PartialEq)]
pub struct UnparsedValue {
    pub tokens: Arc<[ComponentValue]>,
    /// Name of the shorthand this came from, if any.
    pub from_shorthand: Option<&'static str>,
    /// Base URL for resolving `url()` after substitution.
    pub base_url: Option<Arc<str>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DeclaredValue {
    Value(Arc<SpecifiedValue>),
    CssWide(CssWideKeyword),
    WithVariables(Arc<UnparsedValue>),
}

/// One longhand (or custom property) declaration.
#[derive(Clone, Debug, PartialEq)]
pub enum PropertyDeclaration {
    Longhand {
        id: LonghandId,
        value: DeclaredValue,
    },
    /// `--name: <tokens>` (CSS Variables 1).
    Custom {
        name: Arc<str>,
        /// `None` for a CSS-wide keyword value.
        value: Option<Arc<[ComponentValue]>>,
        keyword: Option<CssWideKeyword>,
    },
}

/// Context for parsing values.
#[derive(Clone, Debug, Default)]
pub struct ParserContext {
    /// Base URL for resolving `url()` (stylesheet URL, or document base URL
    /// for `<style>` and `style=""`).
    pub base_url: Option<Arc<str>>,
    /// Quirks mode affects a few parsing rules (unitless lengths, hashless colors).
    pub quirks: bool,
    /// Parsing a built-in user-agent sheet: internal values that only the
    /// HTML rendering rules need (`text-align: -internal-center-or-inherit`)
    /// are accepted. Never set for page or user sheets.
    pub user_agent: bool,
}

/// Why a declaration was rejected (logged to ferrite://compat).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PropertyParseError {
    UnknownProperty,
    InvalidValue,
}

/// Per-property parsing context (internal): the parser context plus which
/// quirks apply to the property being parsed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ParseCx<'a> {
    pub ctx: &'a ParserContext,
    /// Unitless lengths are px (quirks mode, Values 4 Appendix C properties).
    pub quirky_length: bool,
    /// Hashless hex colors (quirks mode, Color 4 Appendix B properties).
    pub quirky_color: bool,
}

impl<'a> ParseCx<'a> {
    #[cfg(test)]
    pub(crate) fn new(ctx: &'a ParserContext) -> Self {
        Self {
            ctx,
            quirky_length: false,
            quirky_color: false,
        }
    }

    pub(crate) fn for_longhand(ctx: &'a ParserContext, l: L) -> Self {
        Self {
            ctx,
            quirky_length: ctx.quirks && l.flags() & longhands::QL != 0,
            quirky_color: ctx.quirks && l.flags() & longhands::QC != 0,
        }
    }

    fn for_shorthand(ctx: &'a ParserContext, sh: Sh) -> Self {
        Self {
            ctx,
            quirky_length: ctx.quirks && sh.quirky_length(),
            quirky_color: ctx.quirks && sh.quirky_color(),
        }
    }
}

/// Context for computing values (internal): how to resolve relative units
/// and colors.
pub(crate) struct CompCx<'a> {
    pub units: &'a dyn numeric::UnitResolver,
    /// The used color scheme is dark (for `light-dark()`).
    pub dark: bool,
    /// The element's computed `color` (for `currentcolor` inside mixes).
    pub current_color: Color,
    /// Device pixels per CSS px (for `image-set()`).
    pub dpr: f32,
}

/// A property name resolved through the tables.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PropId {
    Longhand(L),
    Shorthand(Sh),
    /// The `all` shorthand (CSS Cascade 5 §3.2).
    All,
}

/// Prefixed and legacy names that alias a standard property (CSS
/// Compatibility Standard §3.4, and long-standing browser aliases).
const ALIASES: &[(&str, &str)] = &[
    ("word-wrap", "overflow-wrap"),
    ("grid-gap", "gap"),
    ("grid-row-gap", "row-gap"),
    ("grid-column-gap", "column-gap"),
    ("font-width", "font-stretch"),
    ("-webkit-align-items", "align-items"),
    ("-webkit-align-content", "align-content"),
    ("-webkit-align-self", "align-self"),
    ("-webkit-animation", "animation"),
    ("-webkit-animation-name", "animation-name"),
    ("-webkit-animation-duration", "animation-duration"),
    (
        "-webkit-animation-timing-function",
        "animation-timing-function",
    ),
    (
        "-webkit-animation-iteration-count",
        "animation-iteration-count",
    ),
    ("-webkit-animation-direction", "animation-direction"),
    ("-webkit-animation-play-state", "animation-play-state"),
    ("-webkit-animation-delay", "animation-delay"),
    ("-webkit-animation-fill-mode", "animation-fill-mode"),
    ("-webkit-backface-visibility", "backface-visibility"),
    ("-webkit-background-clip", "background-clip"),
    ("-webkit-background-origin", "background-origin"),
    ("-webkit-background-size", "background-size"),
    (
        "-webkit-border-bottom-left-radius",
        "border-bottom-left-radius",
    ),
    (
        "-webkit-border-bottom-right-radius",
        "border-bottom-right-radius",
    ),
    ("-webkit-border-top-left-radius", "border-top-left-radius"),
    ("-webkit-border-top-right-radius", "border-top-right-radius"),
    ("-webkit-border-radius", "border-radius"),
    ("-moz-border-radius", "border-radius"),
    ("-webkit-box-shadow", "box-shadow"),
    ("-moz-box-shadow", "box-shadow"),
    ("-webkit-box-sizing", "box-sizing"),
    ("-moz-box-sizing", "box-sizing"),
    ("-webkit-flex", "flex"),
    ("-webkit-flex-basis", "flex-basis"),
    ("-webkit-flex-direction", "flex-direction"),
    ("-webkit-flex-flow", "flex-flow"),
    ("-webkit-flex-grow", "flex-grow"),
    ("-webkit-flex-shrink", "flex-shrink"),
    ("-webkit-flex-wrap", "flex-wrap"),
    ("-webkit-filter", "filter"),
    ("-webkit-backdrop-filter", "backdrop-filter"),
    ("-webkit-justify-content", "justify-content"),
    ("-webkit-mask", "mask"),
    ("-webkit-mask-box-image", "mask-border"),
    ("-webkit-mask-box-image-outset", "mask-border-outset"),
    ("-webkit-mask-box-image-repeat", "mask-border-repeat"),
    ("-webkit-mask-box-image-slice", "mask-border-slice"),
    ("-webkit-mask-box-image-source", "mask-border-source"),
    ("-webkit-mask-box-image-width", "mask-border-width"),
    ("-webkit-mask-clip", "mask-clip"),
    ("-webkit-mask-composite", "mask-composite"),
    ("-webkit-mask-image", "mask-image"),
    ("-webkit-mask-origin", "mask-origin"),
    ("-webkit-mask-position", "mask-position"),
    ("-webkit-mask-repeat", "mask-repeat"),
    ("-webkit-mask-size", "mask-size"),
    ("-webkit-order", "order"),
    ("-webkit-perspective", "perspective"),
    ("-webkit-perspective-origin", "perspective-origin"),
    ("-webkit-transform", "transform"),
    ("-moz-transform", "transform"),
    ("-ms-transform", "transform"),
    ("-webkit-transform-origin", "transform-origin"),
    ("-moz-transform-origin", "transform-origin"),
    ("-ms-transform-origin", "transform-origin"),
    ("-webkit-transform-style", "transform-style"),
    ("-webkit-transition", "transition"),
    ("-moz-transition", "transition"),
    ("-webkit-transition-delay", "transition-delay"),
    ("-webkit-transition-duration", "transition-duration"),
    ("-webkit-transition-property", "transition-property"),
    (
        "-webkit-transition-timing-function",
        "transition-timing-function",
    ),
    ("-webkit-appearance", "appearance"),
    ("-moz-appearance", "appearance"),
    ("-webkit-user-select", "user-select"),
    ("-moz-user-select", "user-select"),
    ("-ms-user-select", "user-select"),
    ("-webkit-text-size-adjust", "text-size-adjust"),
    ("-moz-text-size-adjust", "text-size-adjust"),
    ("-ms-text-size-adjust", "text-size-adjust"),
    ("-webkit-clip-path", "clip-path"),
    ("-webkit-hyphens", "hyphens"),
    ("-ms-hyphens", "hyphens"),
    ("-webkit-hyphenate-character", "hyphenate-character"),
    ("-webkit-print-color-adjust", "print-color-adjust"),
    ("color-adjust", "print-color-adjust"),
    ("-webkit-font-feature-settings", "font-feature-settings"),
    ("-moz-font-feature-settings", "font-feature-settings"),
    ("-webkit-text-decoration", "text-decoration"),
    ("-webkit-text-decoration-line", "text-decoration-line"),
    ("-webkit-text-decoration-style", "text-decoration-style"),
    ("-webkit-text-decoration-color", "text-decoration-color"),
    (
        "-webkit-text-decoration-skip-ink",
        "text-decoration-skip-ink",
    ),
    ("-webkit-text-emphasis", "text-emphasis"),
    ("-webkit-text-emphasis-style", "text-emphasis-style"),
    ("-webkit-text-emphasis-color", "text-emphasis-color"),
    ("-webkit-text-emphasis-position", "text-emphasis-position"),
    ("-webkit-writing-mode", "writing-mode"),
    ("-webkit-text-orientation", "text-orientation"),
    ("-webkit-border-image", "border-image"),
    ("-webkit-columns", "columns"),
    ("-webkit-column-count", "column-count"),
    ("-webkit-column-gap", "column-gap"),
    ("-webkit-column-width", "column-width"),
    ("-webkit-column-rule", "column-rule"),
    ("-webkit-column-span", "column-span"),
    ("-moz-column-count", "column-count"),
    ("-moz-column-gap", "column-gap"),
    ("-webkit-box-decoration-break", "box-decoration-break"),
    ("-webkit-line-break", "line-break"),
    ("-webkit-ruby-position", "ruby-position"),
    ("-webkit-initial-letter", "initial-letter"),
    ("-webkit-font-kerning", "font-kerning"),
    ("-webkit-shape-outside", "shape-outside"),
];

static NAME_TABLE: LazyLock<HashMap<&'static str, PropId>> = LazyLock::new(|| {
    let mut m = HashMap::new();
    for (k, l) in longhands::ALL.iter().enumerate() {
        if let Some(n) = longhands::NAMES.get(k) {
            m.insert(*n, PropId::Longhand(*l));
        }
    }
    for (sh, name, _) in shorthands::SHORTHANDS {
        m.insert(*name, PropId::Shorthand(*sh));
    }
    m.insert("all", PropId::All);
    for (alias, target) in ALIASES {
        if let Some(t) = m.get(target).copied() {
            m.insert(*alias, t);
        }
    }
    m
});

/// Every legacy alias name (for the CSSOM property list).
pub(crate) fn alias_names() -> impl Iterator<Item = &'static str> {
    ALIASES.iter().map(|(alias, _)| *alias)
}

pub(crate) fn lookup(name: &str) -> Option<PropId> {
    if name.bytes().any(|b| b.is_ascii_uppercase()) {
        return NAME_TABLE.get(name.to_ascii_lowercase().as_str()).copied();
    }
    NAME_TABLE.get(name).copied()
}

/// The longhands a shorthand (or alias of one) expands to, for the cascade
/// and devtools. `None` for unknown names and longhands.
pub fn shorthand_longhands(name: &str) -> Option<Vec<LonghandId>> {
    match lookup(name)? {
        PropId::Shorthand(sh) => Some(
            sh.longhands()
                .iter()
                .map(|l| LonghandId(*l as u16))
                .collect(),
        ),
        PropId::All => Some(all_longhands().map(|l| LonghandId(l as u16)).collect()),
        PropId::Longhand(_) => None,
    }
}

/// Longhands reset by `all`: every longhand except `direction` and
/// `unicode-bidi` (Cascade 5 §3.2); logical longhands are covered by their
/// physical counterparts.
pub(crate) fn all_longhands() -> impl Iterator<Item = L> {
    longhands::ALL
        .iter()
        .copied()
        .filter(|l| l.flags() & (NA | LG) == 0)
}

fn longhand_decl(l: L, value: DeclaredValue) -> PropertyDeclaration {
    PropertyDeclaration::Longhand {
        id: LonghandId(l as u16),
        value,
    }
}

/// Whether the value could only be the initial keyword of a parse-only
/// property (so there is nothing to report).
fn is_trivially_initial(id: PropId, values: &[ComponentValue]) -> bool {
    let mut it = values.iter().filter(|v| !v.is_whitespace());
    match (it.next(), it.next()) {
        (Some(ComponentValue::Token(Token::Ident(s))), None) => {
            ["normal", "auto", "none", "visible", "initial"]
                .iter()
                .any(|k| s.eq_ignore_ascii_case(k))
                || (id == PropId::Longhand(L::FieldSizing) && s.eq_ignore_ascii_case("fixed"))
        }
        _ => false,
    }
}

/// Parse one declaration into longhand declarations (shorthand expansion,
/// `!important` is carried separately by the caller).
///
/// Values containing `var()` or `env()` are kept unparsed
/// ([`DeclaredValue::WithVariables`]); values that are exactly a CSS-wide
/// keyword become [`DeclaredValue::CssWide`] (for a shorthand, on every
/// longhand). Unsupported features that are parsed but not rendered are
/// reported to the compat log.
pub fn parse_declaration(
    decl: &RawDeclaration,
    ctx: &ParserContext,
) -> Result<Vec<PropertyDeclaration>, PropertyParseError> {
    let name: &str = &decl.name;
    if name.starts_with("--") {
        return Ok(vec![parse_custom(&decl.name, &decl.value)]);
    }
    let id = lookup(name).ok_or(PropertyParseError::UnknownProperty)?;
    let longs: Vec<L> = match id {
        PropId::Longhand(l) => vec![l],
        PropId::Shorthand(sh) => sh.longhands().to_vec(),
        PropId::All => all_longhands().collect(),
    };
    if let Some(kw) = CssWideKeyword::from_values(&decl.value) {
        return Ok(longs
            .into_iter()
            .map(|l| longhand_decl(l, DeclaredValue::CssWide(kw)))
            .collect());
    }
    if custom::contains_var(&decl.value) {
        let unparsed = Arc::new(UnparsedValue {
            tokens: Arc::from(decl.value.as_slice()),
            from_shorthand: match id {
                PropId::Shorthand(sh) => Some(sh.name()),
                PropId::All => Some("all"),
                PropId::Longhand(_) => None,
            },
            base_url: ctx.base_url.clone(),
        });
        return Ok(longs
            .into_iter()
            .map(|l| longhand_decl(l, DeclaredValue::WithVariables(Arc::clone(&unparsed))))
            .collect());
    }
    let expanded = parse_value(id, &decl.value, ctx).ok_or(PropertyParseError::InvalidValue)?;
    if !is_trivially_initial(id, &decl.value) {
        let reportable = match id {
            PropId::Longhand(l) => l.flags() & RP != 0,
            PropId::Shorthand(sh) => sh.longhands().iter().all(|l| l.flags() & RP != 0),
            PropId::All => false,
        };
        if reportable {
            let canonical = match id {
                PropId::Longhand(l) => l.name(),
                PropId::Shorthand(sh) => sh.name(),
                PropId::All => "all",
            };
            report(CompatArea::Css, canonical, "parsed, not rendered");
        }
    }
    Ok(expanded
        .into_iter()
        .map(|(l, v)| {
            longhand_decl(
                l,
                match v {
                    Some(value) => DeclaredValue::Value(Arc::new(SpecifiedValue { value })),
                    None => DeclaredValue::CssWide(CssWideKeyword::Initial),
                },
            )
        })
        .collect())
}

/// Parse a property value (no CSS-wide keywords, no `var()`): the
/// longhands it sets, `None` values meaning "initial".
pub(crate) fn parse_value(
    id: PropId,
    values: &[ComponentValue],
    ctx: &ParserContext,
) -> Option<shorthands::Expanded> {
    match id {
        PropId::Longhand(l) => {
            let cx = ParseCx::for_longhand(ctx, l);
            let mut i = Input::new(values);
            let v = longhands::parse_longhand(l, &mut i, &cx).ok()?;
            Some(vec![(l, Some(v))])
        }
        PropId::Shorthand(sh) => {
            let cx = ParseCx::for_shorthand(ctx, sh);
            let mut i = Input::new(values);
            shorthands::parse_shorthand(sh, &mut i, &cx).ok()
        }
        // `all` only accepts CSS-wide keywords.
        PropId::All => None,
    }
}

fn parse_custom(name: &Arc<str>, value: &[ComponentValue]) -> PropertyDeclaration {
    if let Some(kw) = CssWideKeyword::from_values(value) {
        return PropertyDeclaration::Custom {
            name: Arc::clone(name),
            value: None,
            keyword: Some(kw),
        };
    }
    // Leading and trailing whitespace is not part of the value (CSS
    // Variables 1 §2).
    let start = value
        .iter()
        .position(|v| !v.is_whitespace())
        .unwrap_or(value.len());
    let end = value
        .iter()
        .rposition(|v| !v.is_whitespace())
        .map_or(start, |e| e + 1);
    PropertyDeclaration::Custom {
        name: Arc::clone(name),
        value: Some(Arc::from(value.get(start..end).unwrap_or(&[]))),
        keyword: None,
    }
}

/// Cascade origin (CSS Cascade 5 §6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Origin {
    UserAgent,
    User,
    Author,
}

/// One declaration applicable to an element, in the order the cascade
/// sorted it (lowest priority first). `layer` is the cascade-layer order
/// (higher = later layer; unlayered declarations use `u32::MAX`), needed
/// for `revert` / `revert-layer`.
#[derive(Clone, Copy, Debug)]
pub struct ApplicableDeclaration<'a> {
    pub decl: &'a PropertyDeclaration,
    pub origin: Origin,
    pub layer: u32,
    pub important: bool,
}

/// Inputs needed to compute values (CSS Values 4: font-relative and
/// viewport-percentage lengths are absolutized at computed-value time).
pub struct ComputeContext<'a> {
    /// Viewport size in CSS px (for vw/vh/vmin/vmax and media).
    pub viewport: Size,
    /// The root element's computed font size (for `rem`).
    pub root_font_size: f32,
    /// Font metrics for `ex`, `ch`, `cap`, `ic` and `line-height: normal` hints.
    pub fonts: &'a dyn TextMeasurer,
    pub quirks: bool,
    /// True for the root element (blockification, `rem` basis).
    pub is_root: bool,
    /// The element (for `attr()` in `content`, and form-control UA rules).
    pub element: Option<(&'a Document, NodeId)>,
    /// The user prefers a dark color scheme (`Device::prefers_dark`): picks
    /// the dark branch of `light-dark()` for elements whose `color-scheme`
    /// allows it.
    pub prefers_dark: bool,
    /// Device pixels per CSS px (`Device::device_pixel_ratio`): selects
    /// `image-set()` candidates and snaps border widths.
    pub device_pixel_ratio: f32,
}

/// Compute the style of an element (or pseudo-element) from its applicable
/// declarations, given the parent's computed style (`None` for the root).
/// Performs `var()` substitution, CSS-wide keyword handling,
/// computed-value conversion and the display fixups of CSS Display 3 §2.7
/// (root, floats, abspos, flex/grid items: the caller passes
/// `parent_is_flex_or_grid`).
pub fn compute_style(
    decls: &[ApplicableDeclaration<'_>],
    parent: Option<&ComputedStyle>,
    parent_is_flex_or_grid: bool,
    ctx: &ComputeContext<'_>,
) -> ComputedStyle {
    compute::compute_style(decls, parent, parent_is_flex_or_grid, ctx)
}

// The HTML rendering rules (presentational hints, UA and quirks style
// sheets) live in `crate::html_rules`; re-exported here for the cascade.
pub use crate::html_rules::{presentational_hints, quirks_mode_stylesheet, user_agent_stylesheet};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_declaration_list;

    fn parse(css: &str) -> Vec<PropertyDeclaration> {
        let ctx = ParserContext::default();
        parse_declaration_list(css)
            .iter()
            .flat_map(|d| parse_declaration(d, &ctx).unwrap_or_default())
            .collect()
    }

    #[test]
    fn names_and_aliases() {
        assert_eq!(
            LonghandId::from_name("color").map(LonghandId::name),
            Some("color")
        );
        assert_eq!(
            LonghandId::from_name("word-wrap").map(LonghandId::name),
            Some("overflow-wrap")
        );
        assert_eq!(
            LonghandId::from_name("-webkit-box-sizing").map(LonghandId::name),
            Some("box-sizing")
        );
        assert!(LonghandId::from_name("margin").is_none());
        assert_eq!(shorthand_longhands("margin").map(|v| v.len()), Some(4));
        assert_eq!(
            shorthand_longhands("-webkit-border-radius").map(|v| v.len()),
            Some(4)
        );
        assert!(LonghandId::from_name("color").is_some_and(LonghandId::is_inherited));
        assert!(!LonghandId::from_name("display").is_some_and(LonghandId::is_inherited));
    }

    #[test]
    fn declarations() {
        let d = parse(
            "color: red; margin: 1px 2px; --x: 1px ; width: var(--x); font: inherit; all: initial",
        );
        assert!(matches!(
            &d[0],
            PropertyDeclaration::Longhand {
                value: DeclaredValue::Value(_),
                ..
            }
        ));
        assert_eq!(d.iter().filter(|d| matches!(d, PropertyDeclaration::Longhand { id, value: DeclaredValue::Value(_) } if id.name().starts_with("margin-"))).count(), 4);
        let custom = d.iter().find_map(|d| match d {
            PropertyDeclaration::Custom { name, value, .. } => Some((name.clone(), value.clone())),
            _ => None,
        });
        let (n, v) = custom.unwrap();
        assert_eq!(&*n, "--x");
        assert_eq!(v.unwrap().len(), 1, "surrounding whitespace trimmed");
        assert!(d.iter().any(|d| matches!(
            d,
            PropertyDeclaration::Longhand {
                value: DeclaredValue::WithVariables(_),
                ..
            }
        )));
        assert!(d.iter().any(|d| matches!(
            d,
            PropertyDeclaration::Longhand {
                value: DeclaredValue::CssWide(CssWideKeyword::Inherit),
                ..
            }
        )));
        let all = d
            .iter()
            .filter(|d| {
                matches!(
                    d,
                    PropertyDeclaration::Longhand {
                        value: DeclaredValue::CssWide(CssWideKeyword::Initial),
                        ..
                    }
                )
            })
            .count();
        assert!(all > 200);
        let ctx = ParserContext::default();
        let raw = parse_declaration_list("colr: red; color: 12px; all: red");
        for r in &raw {
            assert!(parse_declaration(r, &ctx).is_err());
        }
    }

    #[test]
    fn var_in_shorthand_marks_every_longhand() {
        let d = parse("margin: var(--m) 0");
        assert_eq!(d.len(), 4);
        for x in &d {
            let PropertyDeclaration::Longhand {
                value: DeclaredValue::WithVariables(u),
                ..
            } = x
            else {
                panic!()
            };
            assert_eq!(u.from_shorthand, Some("margin"));
        }
    }

    #[test]
    fn quirks_only_where_listed() {
        let ctx = ParserContext {
            quirks: true,
            ..Default::default()
        };
        let ok = |css: &str| {
            parse_declaration_list(css)
                .iter()
                .all(|d| parse_declaration(d, &ctx).is_ok())
        };
        assert!(ok(
            "width: 10; margin: 1 2; border-width: 3; background-position: 1 2; color: ff0000; border-color: 00f"
        ));
        assert!(!ok("flex-basis: 10"));
        assert!(!ok("background: 10 10"));
        assert!(!ok("background-color: calc(1)"));
        assert!(!ok("outline-color: ff0000"));
        let std = ParserContext::default();
        assert!(
            parse_declaration_list("width: 10")
                .iter()
                .all(|d| parse_declaration(d, &std).is_err())
        );
    }
}
