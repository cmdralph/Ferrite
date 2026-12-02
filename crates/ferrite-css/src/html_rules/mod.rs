//! HTML's rendering rules (HTML Living Standard §15 "Rendering",
//! <https://html.spec.whatwg.org/multipage/rendering.html>): the
//! user-agent style sheet, the quirks-mode additions, and presentational
//! hints.
//!
//! CONTRACT used by the cascade (through `crate::properties`):
//! [`presentational_hints`], [`user_agent_stylesheet`] and
//! [`quirks_mode_stylesheet`].
//!
//! - [`user_agent_stylesheet`] (`ua.css`): every CSS rule of §15.3–§15.5,
//!   in spec order, plus the CSS Lists 3 `::marker` rule and Ferrite's
//!   Milestone 2 form-control look. Deviations from the spec text are
//!   commented in the sheet: `:heading(n)` is written as `hn`, rules mixing
//!   new pseudo-classes with old selectors are split, the notional
//!   `display-outside` values of `br`/`wbr` are left to layout, and closed
//!   `details` hide their content without a shadow tree.
//! - [`quirks_mode_stylesheet`] (`quirks.css`): the quirks-mode rules of
//!   §15.3.3, §15.3.7, §15.3.8, §15.3.10 and §15.4.2. Load it for
//!   `QuirksMode::Quirks` documents only (HTML's quirks rules do not apply
//!   in limited-quirks mode).
//! - [`presentational_hints`] / [`hint_declarations`]: every attribute
//!   mapping of §15 (see [`hints`] for the list of inputs the result
//!   depends on), plus the §15.3.9 margin collapsing quirks.
//! - [`microsyntax`]: the HTML §2.3.4 number rules, §2.3.6 legacy colors
//!   and §15.3.4 legacy font sizes.
//!
//! Not covered here (they belong to other stages): language-dependent
//! quotation marks (`quotes: auto`, CSS Generated Content 3 §4.1, in the
//! property code; HTML no longer has a `:lang()` quotes table), the
//! ISO-8859-8 visual-order bidi rules of §15.3.5 (they depend on the
//! document's encoding), the `<br>`/`<wbr>` line breaking of §15.3.4,
//! frames and framesets (§15.6), the body margins inherited from a
//! container `frame`/`iframe` (§15.3.2), and every Quirks Mode Standard
//! quirk (value parsing, selector matching and layout; none of them is a
//! style rule).

pub mod hints;
pub mod microsyntax;

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use ferrite_dom::{Document, NodeId};
use ferrite_gfx::compat::{self, CompatArea};

use crate::parser::parse_component_values;
use crate::properties::{self, ParserContext, PropertyDeclaration};
use crate::syntax::RawDeclaration;

pub use hints::{Hint, hint_declarations};

/// HTML presentational hints for an element (HTML §15, every rule marked as
/// a presentational hint, and the "maps to the pixel length / dimension /
/// aspect-ratio property" rules of §15.2): `bgcolor`, `background`,
/// `width`, `height`, `align`, `valign`, `border`, `frame`, `rules`,
/// `cellspacing`, `cellpadding`, `<font color/face/size>`,
/// `hspace`/`vspace`, `nowrap`, `<body text/link/alink/margin*>`, list
/// `type`/`start`/`reversed`/`value`, and so on. They are author-origin
/// declarations with zero specificity, placed before all other author
/// declarations, in the order returned (later wins).
///
/// The values come from [`hint_declarations`] and are parsed with
/// [`properties::parse_declaration`]; `url()` values resolve against
/// [`Document::base_url`]. A value the property code rejects is reported
/// to the compat log and skipped.
///
/// Pages repeat the same few hints thousands of times (`cellpadding` on
/// every cell, link colors on every link), so parsed hints are kept in a
/// small per-thread cache keyed by property and value text (except `url()`
/// values, which depend on the document's base URL).
pub fn presentational_hints(doc: &Document, element: NodeId) -> Vec<PropertyDeclaration> {
    let hints = hint_declarations(doc, element);
    if hints.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(hints.len());
    HINT_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        for (name, value) in hints {
            let parsed = if name == "background-image" {
                let ctx = ParserContext {
                    base_url: doc.base_url.clone(),
                    ..ParserContext::default()
                };
                parse_hint(name, &value, &ctx)
            } else {
                cache.get_or_parse(name, &value)
            };
            match parsed {
                Some(decls) => out.extend(decls.iter().cloned()),
                None => compat::report(
                    CompatArea::Css,
                    &format!("presentational hint rejected: {name}"),
                    &value,
                ),
            }
        }
    });
    out
}

/// Distinct parsed hints kept per thread (see [`presentational_hints`]).
const HINT_CACHE_CAPACITY: usize = 4096;

/// Parsed hints by property and value text; `None` caches a rejection.
#[derive(Default)]
struct HintCache {
    entries: usize,
    by_property: HashMap<&'static str, HashMap<String, ParsedHint>>,
}

type ParsedHint = Option<Arc<[PropertyDeclaration]>>;

impl HintCache {
    fn get_or_parse(&mut self, name: &'static str, value: &str) -> ParsedHint {
        if let Some(hit) = self.by_property.get(name).and_then(|m| m.get(value)) {
            return hit.clone();
        }
        let parsed = parse_hint(name, value, &ParserContext::default());
        if self.entries >= HINT_CACHE_CAPACITY {
            self.by_property.clear();
            self.entries = 0;
        }
        self.entries += 1;
        self.by_property
            .entry(name)
            .or_default()
            .insert(value.to_owned(), parsed.clone());
        parsed
    }
}

thread_local! {
    static HINT_CACHE: RefCell<HintCache> = RefCell::new(HintCache::default());
}

/// Parse one hint. Hint values are generated with units and `#`, so
/// quirks-mode value parsing never applies (`ctx.quirks` is false).
fn parse_hint(name: &str, value: &str, ctx: &ParserContext) -> ParsedHint {
    let raw = RawDeclaration {
        name: Arc::from(name),
        value: parse_component_values(value),
        important: false,
        line: 0,
    };
    properties::parse_declaration(&raw, ctx).ok().map(Arc::from)
}

/// The user-agent style sheet source (HTML §15 "Rendering", see `ua.css`).
pub fn user_agent_stylesheet() -> &'static str {
    include_str!("ua.css")
}

/// Quirks-mode-only user-agent additions (HTML §15, see `quirks.css`), to
/// be applied after [`user_agent_stylesheet`] in `QuirksMode::Quirks`
/// documents.
pub fn quirks_mode_stylesheet() -> &'static str {
    include_str!("quirks.css")
}
