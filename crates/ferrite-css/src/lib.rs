//! Ferrite's style system.
//!
//! - [`syntax`]: CSS Syntax 3 tokens and component values
//! - [`stylist`]: public entry point ([`Stylist`], [`StyleMap`], [`Stylesheet`], [`Device`])
//! - [`properties`]: property tables, value parsing, computation
//! - [`html_rules`]: HTML §15 rendering rules (UA sheet, quirks sheet, presentational hints)
//! - [`values`]: computed-value types
//! - [`computed`]: [`ComputedStyle`], the contract consumed by layout and paint
//!
//! Milestone 2 adds the tokenizer and parser (CSS Syntax 3), selectors
//! (Selectors 4), the cascade (Cascade 5), media queries and style
//! invalidation.

pub mod computed;
pub mod html_rules;
pub mod properties;
pub mod stylist;
pub mod syntax;
pub mod values;

pub use computed::{ComputedStyle, PseudoElement};
pub use stylist::{Device, FontFaceRule, RestyleStats, StyleMap, Stylesheet, Stylist};
