//! HTML's rendering rules (HTML §15 "Rendering"): the user-agent style
//! sheet, quirks-mode additions, and presentational hints (HTML §15.3 and
//! the "maps to the pixel length property" family of rules in §2.3.4 /
//! §15.3.x).
//!
//! CONTRACT used by the cascade (through `crate::properties`).
//! PLACEHOLDER bodies until Milestone 2.

use ferrite_dom::{Document, NodeId};

use crate::properties::PropertyDeclaration;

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
