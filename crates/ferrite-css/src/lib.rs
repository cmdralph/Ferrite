//! Ferrite's style system.
//!
//! - [`values`]: computed-value types (CSS Values & Units 4 and property specs)
//! - [`computed`]: [`ComputedStyle`], the style contract consumed by layout and paint
//!
//! Milestone 2 adds: syntax (CSS Syntax 3), selectors (Selectors 4), cascade
//! (Cascade 5), the UA stylesheet, media queries and style invalidation.

pub mod computed;
pub mod values;

pub use computed::{ComputedStyle, PseudoElement};
