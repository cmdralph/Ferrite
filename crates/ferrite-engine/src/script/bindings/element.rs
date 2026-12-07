//! `Element` (DOM §4.9), the `ParentNode`/`ChildNode`/
//! `NonDocumentTypeChildNode`/`NonElementParentNode` mixins (DOM §4.2.6–
//! §4.2.8), and markup insertion (`innerHTML`, `outerHTML`,
//! `insertAdjacentHTML`; DOM Parsing).

use ferrite_script::{InterfaceDef, Realm, Throw};

/// DOM §4.9 `Element`.
pub(crate) const ELEMENT: InterfaceDef = InterfaceDef {
    name: "Element",
    parent: Some("Node"),
    constructor: None,
    constructor_length: 0,
    methods: &[],
    attributes: &[],
    constants: &[],
    static_methods: &[],
    global: true,
};

pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&ELEMENT)
}

/// Add the mixin members to `Document`, `DocumentFragment`, `Element`,
/// `DocumentType` and `CharacterData`.
pub(crate) fn install_mixins(_realm: &mut dyn Realm) -> Result<(), Throw> {
    Ok(())
}

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct ElementState {}
