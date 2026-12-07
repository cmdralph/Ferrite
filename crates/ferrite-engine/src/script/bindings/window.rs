//! The global object: `Window` (HTML §7.2), `Navigator`, `Screen`,
//! `Performance`, timers (HTML §8.6), `queueMicrotask` (§8.7),
//! animation frames (§8.10) and the `console` namespace (Console
//! Standard).

use ferrite_script::{InterfaceDef, Realm, Throw};

/// HTML §7.2.2 `Window`.
pub(crate) const WINDOW: InterfaceDef = InterfaceDef {
    name: "Window",
    parent: Some("EventTarget"),
    constructor: None,
    constructor_length: 0,
    methods: &[],
    attributes: &[],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// Define `Window` and make the global object a `Window` (its prototype
/// chain is `Window.prototype` → `EventTarget.prototype`).
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&WINDOW)?;
    let global = realm.global();
    if let Some(proto) = realm.interface_prototype("Window") {
        realm.set_prototype(&global, Some(&proto))?;
    }
    Ok(())
}

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct WindowState {}
