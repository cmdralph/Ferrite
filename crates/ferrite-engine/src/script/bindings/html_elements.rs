//! `HTMLElement` and the HTML element interfaces (HTML §3.2.8, §4) with
//! their reflected content attributes (HTML §2.6.1), plus the minimal
//! `SVGElement` and `MathMLElement`.

use ferrite_dom::Atom;
use ferrite_script::{InterfaceDef, LegacyHooks, Realm, Throw};

const fn interface(name: &'static str, parent: &'static str) -> InterfaceDef {
    InterfaceDef {
        name,
        parent: Some(parent),
        constructor: None,
        constructor_length: 0,
        methods: &[],
        attributes: &[],
        constants: &[],
        static_methods: &[],
        global: true,
    }
}

/// In definition order (parents first).
pub(crate) const INTERFACES: &[InterfaceDef] = &[
    interface("HTMLElement", "Element"),
    interface("HTMLUnknownElement", "HTMLElement"),
    interface("SVGElement", "Element"),
    interface("MathMLElement", "Element"),
];

/// The interface of an HTML element with local name `local` (HTML §4's
/// "DOM interface" of each element; HTML §3.2.2 "element interfaces").
pub(crate) fn interface_name(_local: &Atom) -> &'static str {
    "HTMLElement"
}

pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    for def in INTERFACES {
        realm.define_interface(def)?;
    }
    Ok(())
}

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct HtmlState {}

/// The indexed/named property hooks of an HTML element whose interface is
/// a legacy platform object (`HTMLFormElement`, `HTMLSelectElement`).
pub(crate) fn legacy_hooks(_local: &Atom) -> Option<&'static LegacyHooks> {
    None
}
