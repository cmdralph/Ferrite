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
//! PLACEHOLDER IMPLEMENTATION: this file carries the agreed types and
//! signatures with minimal bodies. The real tables, parsers and
//! computation replace it in Milestone 2.

use std::sync::Arc;

use ferrite_dom::{Document, NodeId};
use ferrite_gfx::{Size, TextMeasurer};

use crate::computed::ComputedStyle;
use crate::syntax::{ComponentValue, RawDeclaration};

/// A longhand property (index into the property table).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LonghandId(pub u16);

/// CSS-wide keywords (CSS Cascade 5 §7.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CssWideKeyword {
    Initial,
    Inherit,
    Unset,
    Revert,
    RevertLayer,
}

/// A parsed, property-specific specified value. Opaque to the cascade.
#[derive(Clone, Debug, PartialEq)]
pub struct SpecifiedValue {
    _private: (),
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
}

/// Why a declaration was rejected (logged to ferrite://compat).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PropertyParseError {
    UnknownProperty,
    InvalidValue,
}

/// Parse one declaration into longhand declarations (shorthand expansion,
/// `!important` is carried separately by the caller).
pub fn parse_declaration(
    _decl: &RawDeclaration,
    _ctx: &ParserContext,
) -> Result<Vec<PropertyDeclaration>, PropertyParseError> {
    Err(PropertyParseError::UnknownProperty)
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
    _parent_is_flex_or_grid: bool,
    _ctx: &ComputeContext<'_>,
) -> ComputedStyle {
    let _ = decls;
    match parent {
        Some(p) => ComputedStyle::inherit_from(p),
        None => ComputedStyle::initial(),
    }
}

/// HTML presentational hints for an element (HTML §15.3 and the "maps to
/// the pixel length property" rules): `bgcolor`, `width`, `height`,
/// `align`, `valign`, `border`, `cellspacing`, `cellpadding`, `<font
/// color/face/size>`, `hspace`/`vspace`, `nowrap`, `hidden`, `dir`,
/// `<body text/link/...>`, and so on. They are author-origin declarations
/// with zero specificity, placed before all other author declarations.
pub fn presentational_hints(_doc: &Document, _element: NodeId) -> Vec<PropertyDeclaration> {
    Vec::new()
}

/// The user-agent stylesheet source (HTML §15 "Rendering", plus forms and
/// replaced elements).
pub fn user_agent_stylesheet() -> &'static str {
    ""
}

/// Quirks-mode-only UA additions (HTML §15.3.x "quirks mode" rules).
pub fn quirks_mode_stylesheet() -> &'static str {
    ""
}
