//! `ferrite-script`: JavaScript for Ferrite.
//!
//! [`api`] is the engine-neutral contract ([`ScriptEngine`], [`Realm`],
//! [`Value`], WebIDL [`InterfaceDef`]s) that the event loop and the DOM and
//! Web API bindings (in `ferrite-engine`) are written against. The backend
//! implementing it wraps Boa; swapping JavaScript engines means replacing
//! the backend module and nothing outside this crate. [`BoaEngine`] is that
//! backend.

pub mod api;
mod boa;

pub use api::{
    AttributeDef, Builtin, CallArgs, ConstantDef, Deferred, ErrorKind, ErrorMessage, ErrorReport,
    Handle, HostData, HostMicrotask, IndexCount, IndexedGetter, IndexedSetter, InterfaceDef,
    LegacyHooks, Limits, MAX_STRING_LENGTH, MethodDef, Microtask, NamedDeleter, NamedGetter,
    NamedSetter, NativeFn, Object, Opaque, OwnProperty, PropertyDef, PropertyNames, Realm,
    RealmOptions, SNAPSHOT_ITEM_BYTES, ScriptEngine, ScriptOrigin, Throw, Value, ViewKind,
};
pub use boa::BoaEngine;
