//! The `console` namespace (Console Standard): logging with format
//! specifiers, `assert`, `count`, `group`, `time`, `table`, `trace`, and
//! the printer that renders JavaScript values into the page's console
//! buffer.

use ferrite_script::{Realm, Throw};

/// Define the `console` namespace object on the global.
pub(crate) fn install(_realm: &mut dyn Realm) -> Result<(), Throw> {
    Ok(())
}

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct ConsoleState {}
