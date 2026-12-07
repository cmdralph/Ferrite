//! User interaction in the DOM: focus (HTML §6.6 "focus":
//! `HTMLElement.focus()`/`blur()`, `document.activeElement`,
//! `document.hasFocus()`), and `HTMLElement.click()` (HTML §6.4).

use ferrite_script::{Realm, Throw};

/// Add the interaction members to `HTMLElement`, `SVGElement` and
/// `Document`. Runs after every interface is defined.
pub(crate) fn install(_realm: &mut dyn Realm) -> Result<(), Throw> {
    Ok(())
}

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct InteractionState {}
