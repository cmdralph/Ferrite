//! The engine-neutral scripting contract.
//!
//! Everything outside this crate's backend modules — the event loop, the
//! DOM and Web API bindings — talks to JavaScript only through these types.
//! A backend (today [`crate::BoaEngine`]) implements [`ScriptEngine`] and
//! [`Realm`]; replacing the JavaScript engine means writing another backend,
//! nothing else.
//!
//! Model:
//! - A [`Realm`] is one JavaScript global environment (ECMA-262 §9.3), one
//!   per document. It is single-threaded (`!Send`) and lives on the tab's
//!   engine thread. [`ScriptEngine`] is the `Send + Sync` factory that the
//!   engine configuration carries to that thread.
//! - [`Value`] is a JavaScript value. Objects are opaque [`Object`] handles
//!   owned by the backend; a handle held from Rust keeps its object alive.
//! - Rust code exposed to JavaScript is a plain [`NativeFn`] pointer. A
//!   function or platform object can carry [`HostData`]
//!   (`Rc<dyn Any>`), which natives downcast to their own types; that is
//!   how a wrapper knows which DOM node it stands for, and how bindings
//!   brand-check `this` (WebIDL §3.2 "implements").
//! - WebIDL interfaces are declared with [`InterfaceDef`]: the backend
//!   creates the interface object and its prototype, chains it to the
//!   parent interface's prototype, and installs operations, attributes and
//!   constants (WebIDL §3.7).
//! - Natives receive `&mut dyn Realm` — the same realm, re-entrantly — so
//!   they can call back into JavaScript. Host state reached from a native
//!   (through [`Realm::embedder_data`]) must never stay borrowed across
//!   such a call.

use std::any::Any;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

/// Rust data attached to a platform object or native function.
pub type HostData = Rc<dyn Any>;

/// A JavaScript value.
#[derive(Clone, Debug, Default)]
pub enum Value {
    #[default]
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    /// A string. JavaScript strings are UTF-16; lone surrogates are
    /// replaced with U+FFFD when converted to Rust (WebIDL's USVString
    /// conversion, applied to every string).
    String(String),
    Object(Object),
    /// A Symbol or BigInt: carried through, never inspected by the host.
    Other(Opaque),
}

impl Value {
    pub fn is_undefined(&self) -> bool {
        matches!(self, Value::Undefined)
    }

    /// `undefined` or `null`.
    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Undefined | Value::Null)
    }

    pub fn as_object(&self) -> Option<&Object> {
        match self {
            Value::Object(o) => Some(o),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_number(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            _ => None,
        }
    }

    /// ECMA-262 §7.1.2 ToBoolean (BigInts count as truthy; the host never
    /// sees `0n` in practice, and treating it as true is the safe choice
    /// for flags).
    pub fn to_boolean(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => !(*n == 0.0 || n.is_nan()),
            Value::String(s) => !s.is_empty(),
            Value::Object(_) | Value::Other(_) => true,
        }
    }

    /// ECMA-262 §7.2.15 IsStrictlyEqual for the host's purposes (objects by
    /// identity; Symbols/BigInts compare unequal unless the same handle).
    pub fn strict_equals(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => a == b,
            (Value::String(a), Value::String(b)) => a == b,
            (Value::Object(a), Value::Object(b)) => a == b,
            (Value::Other(a), Value::Other(b)) => a.0.same(&*b.0),
            _ => false,
        }
    }
}

impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Value::Bool(v)
    }
}

impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Value::Number(v)
    }
}

impl From<i32> for Value {
    fn from(v: i32) -> Self {
        Value::Number(f64::from(v))
    }
}

impl From<u32> for Value {
    fn from(v: u32) -> Self {
        Value::Number(f64::from(v))
    }
}

impl From<String> for Value {
    fn from(v: String) -> Self {
        Value::String(v)
    }
}

impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Value::String(v.to_string())
    }
}

impl From<Object> for Value {
    fn from(v: Object) -> Self {
        Value::Object(v)
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    /// `None` becomes `null` (nullable WebIDL return values).
    fn from(v: Option<T>) -> Self {
        v.map_or(Value::Null, Into::into)
    }
}

/// What a backend puts behind an [`Object`] or [`Opaque`] handle.
pub trait Handle: Any {
    fn as_any(&self) -> &dyn Any;
    /// Whether both handles refer to the same JavaScript object (or the
    /// same Symbol/BigInt).
    fn same(&self, other: &dyn Handle) -> bool;
    /// Feed the object's identity to `state`: handles that are
    /// [`same`](Handle::same) hash equally, so [`Object`] can key a hash
    /// map (the structured clone's memory).
    fn hash_identity(&self, state: &mut dyn Hasher);
}

/// A handle to a JavaScript object of some realm.
#[derive(Clone)]
pub struct Object(pub Rc<dyn Handle>);

impl Object {
    /// The backend's handle, for downcasting inside the backend.
    pub fn handle(&self) -> &dyn Handle {
        &*self.0
    }
}

impl PartialEq for Object {
    fn eq(&self, other: &Self) -> bool {
        self.0.same(&*other.0)
    }
}

impl Eq for Object {}

impl Hash for Object {
    /// By identity, consistently with [`PartialEq`]. A handle keeps its
    /// object alive, so the hash is stable while the handle is held.
    fn hash<H: Hasher>(&self, state: &mut H) {
        let mut state = state;
        self.0.hash_identity(&mut state);
    }
}

impl fmt::Debug for Object {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Object")
    }
}

/// A handle to a Symbol or BigInt.
#[derive(Clone)]
pub struct Opaque(pub Rc<dyn Handle>);

impl fmt::Debug for Opaque {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Opaque")
    }
}

/// A thrown JavaScript value (an abrupt completion).
#[derive(Clone, Debug)]
pub struct Throw(pub Value);

/// The ECMAScript error constructors natives throw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Error,
    TypeError,
    RangeError,
    SyntaxError,
    ReferenceError,
    EvalError,
    UriError,
}

/// The element type of a typed array, or a `DataView`: the kinds of
/// [`Builtin::View`] (ECMA-262 §23.2 Table 71, §25.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ViewKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
    DataView,
}

impl ViewKind {
    /// Bytes per element (1 for a `DataView`).
    pub fn element_size(self) -> u64 {
        match self {
            ViewKind::Int8 | ViewKind::Uint8 | ViewKind::Uint8Clamped | ViewKind::DataView => 1,
            ViewKind::Int16 | ViewKind::Uint16 => 2,
            ViewKind::Int32 | ViewKind::Uint32 | ViewKind::Float32 => 4,
            ViewKind::Float64 | ViewKind::BigInt64 | ViewKind::BigUint64 => 8,
        }
    }
}

/// What a snapshot of a container's contents ([`Realm::map_entries`],
/// [`Realm::set_values`], [`Realm::own_keys_within`]) counts for each item
/// it holds, on top of the item's text: the readers' `budget` is in these
/// units, and a host that charges a snapshot while it lives charges the
/// same.
pub const SNAPSHOT_ITEM_BYTES: usize = 32;

/// The longest string that script can have, in UTF-16 code units (V8's
/// limit). Values that natives return are checked; a host that passes a
/// text it has put together in another way checks it itself.
pub const MAX_STRING_LENGTH: usize = (1 << 29) - 24;

/// What an object is, by its internal slots (ECMA-262 §10.4, §20–§25):
/// the answer of [`Realm::builtin`], with the shallow data a host needs
/// to copy the object (structured cloning, HTML §2.7).
#[derive(Clone, Debug)]
pub enum Builtin {
    /// An ordinary object with no internal slots (including instances of
    /// script classes): its own properties are all there is to it.
    Ordinary,
    /// An Array exotic object (§10.4.2).
    Array,
    /// An object with an `[[ErrorData]]` slot.
    Error,
    /// A `Map` (its entries: [`Realm::map_entries`]).
    Map,
    /// A `Set` (its values: [`Realm::set_values`]).
    Set,
    /// Anything else: functions, proxies, platform objects, promises,
    /// weak collections, Symbol wrappers, detached or shared buffers and
    /// views on them, and the like.
    Other,
    /// The data of the object (a wrapper's string or BigInt digits, a
    /// regular expression's source) is more than the `budget` given to
    /// [`Realm::builtin`]; none of it was copied.
    TooLarge,
    /// A `Boolean`, `Number`, `String` or `BigInt` wrapper object and its
    /// `[[BooleanData]]`, `[[NumberData]]`, `[[StringData]]` or
    /// `[[BigIntData]]` (as [`Realm::bigint_digits`] writes it).
    Boolean(bool),
    Number(f64),
    String(String),
    BigInt(String),
    /// A `Date` and its `[[DateValue]]` (NaN for an invalid date).
    Date(f64),
    /// A `RegExp`: `[[OriginalSource]]` (escaped as `source` shows it) and
    /// `[[OriginalFlags]]`.
    RegExp {
        source: String,
        flags: String,
    },
    /// An attached, non-shared `ArrayBuffer`: its current length and, for
    /// a resizable one, `[[ArrayBufferMaxByteLength]]`. Its bytes:
    /// [`Realm::buffer_source_bytes`].
    ArrayBuffer {
        byte_length: u64,
        max_byte_length: Option<u64>,
    },
    /// A typed array or `DataView` on an attached, non-shared buffer,
    /// within the buffer's bounds. `byte_length` is `None` for a
    /// length-tracking typed array (one that follows the length of a
    /// resizable buffer to its end). A `DataView` on a resizable buffer is
    /// [`Builtin::Other`]: whether it tracks the length cannot be told.
    View {
        kind: ViewKind,
        buffer: Object,
        byte_offset: u64,
        byte_length: Option<u64>,
    },
}

/// The `message` of an `Error` object, as [`Realm::error_message`] reads it.
#[derive(Clone, Debug, PartialEq)]
pub enum ErrorMessage {
    /// No own data property `message`.
    Absent,
    /// Its ToString.
    Text(String),
    /// Longer than the `budget`.
    TooLarge,
}

/// A thrown value described for reporting (console, `window.onerror`,
/// HTML §8.1.4.7 "report an exception").
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ErrorReport {
    /// `"TypeError: x is not a function"`, or ToString of a non-Error
    /// thrown value.
    pub message: String,
    /// Script URL (or `ScriptOrigin::name`) where it was thrown, if known.
    pub filename: String,
    /// 1-based; 0 when unknown.
    pub line: u32,
    /// 1-based; 0 when unknown.
    pub column: u32,
    /// The backend's stack trace, if it has one.
    pub stack: Option<String>,
}

/// Where a script came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptOrigin {
    /// The script's URL (external scripts) or the document URL (inline
    /// scripts, event handlers). Used in error reports and stack traces.
    pub name: String,
    /// 1-based line of the script's first character in `name` (inline
    /// scripts start mid-document). Error positions are reported relative
    /// to this.
    pub start_line: u32,
    /// HTML §8.1.4.1 "muted errors": a cross-origin classic script's errors
    /// are reported as "Script error." with no position.
    pub muted_errors: bool,
}

impl ScriptOrigin {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            start_line: 1,
            muted_errors: false,
        }
    }
}

/// The arguments of a native call.
pub struct CallArgs<'a> {
    pub this: &'a Value,
    pub args: &'a [Value],
    /// `Some` when called as a constructor (`new F()`): ECMA-262 NewTarget.
    pub new_target: Option<&'a Object>,
    /// The [`HostData`] the function was created with
    /// ([`Realm::new_function`]).
    pub data: Option<&'a HostData>,
}

impl CallArgs<'_> {
    /// Argument `i`, or `undefined` when missing.
    pub fn arg(&self, i: usize) -> &Value {
        const UNDEFINED: &Value = &Value::Undefined;
        self.args.get(i).unwrap_or(UNDEFINED)
    }
}

/// Rust code callable from JavaScript.
pub type NativeFn = fn(&mut dyn Realm, &CallArgs<'_>) -> Result<Value, Throw>;

/// A WebIDL regular operation (method).
#[derive(Clone, Copy, Debug)]
pub struct MethodDef {
    pub name: &'static str,
    /// The function's `length` (number of required arguments).
    pub length: u32,
    pub f: NativeFn,
}

/// A WebIDL attribute: an accessor property on the prototype.
#[derive(Clone, Copy, Debug)]
pub struct AttributeDef {
    pub name: &'static str,
    pub get: NativeFn,
    /// `None` for readonly attributes (assignment is ignored in sloppy
    /// mode and throws in strict mode, as for any getter-only accessor).
    pub set: Option<NativeFn>,
}

/// A WebIDL constant: on both the interface object and the prototype.
#[derive(Clone, Copy, Debug)]
pub struct ConstantDef {
    pub name: &'static str,
    pub value: f64,
}

/// A WebIDL interface (WebIDL §3.7).
#[derive(Clone, Copy, Debug)]
pub struct InterfaceDef {
    pub name: &'static str,
    /// The inherited interface, which must already be defined.
    pub parent: Option<&'static str>,
    /// The constructor operation. `None`: calling or constructing the
    /// interface object throws a TypeError ("Illegal constructor"). Called
    /// only as a constructor (`new_target` is `Some`); calling the
    /// interface object without `new` throws a TypeError.
    pub constructor: Option<NativeFn>,
    /// The interface object's `length`.
    pub constructor_length: u32,
    pub methods: &'static [MethodDef],
    pub attributes: &'static [AttributeDef],
    pub constants: &'static [ConstantDef],
    pub static_methods: &'static [MethodDef],
    /// Define the interface object as a global property (writable,
    /// configurable, non-enumerable). False keeps it reachable only
    /// through [`Realm::interface_object`].
    pub global: bool,
}

/// Indexed property getter of a legacy platform object: the value at
/// `index`, or `None` exactly when `index` is not a supported property
/// index.
pub type IndexedGetter = fn(&mut dyn Realm, &HostData, u32) -> Result<Option<Value>, Throw>;
/// Indexed property setter.
pub type IndexedSetter = fn(&mut dyn Realm, &HostData, u32, &Value) -> Result<(), Throw>;
/// Named property getter: the value of `name`, or `None` exactly when
/// `name` is not a supported property name. Called on property lookups,
/// so it must be cheap (no tree walk per call).
pub type NamedGetter = fn(&mut dyn Realm, &HostData, &str) -> Result<Option<Value>, Throw>;
/// Named property setter.
pub type NamedSetter = fn(&mut dyn Realm, &HostData, &str, &Value) -> Result<(), Throw>;
/// Named property deleter: `false` when the property cannot be deleted.
pub type NamedDeleter = fn(&mut dyn Realm, &HostData, &str) -> Result<bool, Throw>;
/// The number of supported property indices (they are `0..n`).
pub type IndexCount = fn(&mut dyn Realm, &HostData) -> Result<u32, Throw>;
/// The supported property names, in order.
pub type PropertyNames = fn(&mut dyn Realm, &HostData) -> Result<Vec<String>, Throw>;

/// The indexed and named properties of a legacy platform object (WebIDL
/// §3.9: `NodeList`, `HTMLCollection`, `DOMTokenList`, `DOMStringMap`,
/// `Storage`, …).
///
/// The backend implements the object's [[GetOwnProperty]], [[Set]],
/// [[DefineOwnProperty]], [[Delete]], [[PreventExtensions]] and
/// [[OwnPropertyKeys]] as WebIDL §3.9.1–§3.9.7 describe, calling these
/// hooks with the object's [`HostData`]. Everything else — the prototype,
/// expando properties, brand checks through [`Realm::host_data`] — behaves
/// as for any platform object.
#[derive(Clone, Copy, Debug, Default)]
pub struct LegacyHooks {
    /// With `index_get`: the object supports indexed properties.
    pub index_count: Option<IndexCount>,
    pub index_get: Option<IndexedGetter>,
    /// `None`: assigning an index fails (TypeError in strict code) and
    /// defining one returns false.
    pub index_set: Option<IndexedSetter>,
    /// With `named_get`: the object supports named properties.
    pub names: Option<PropertyNames>,
    pub named_get: Option<NamedGetter>,
    pub named_set: Option<NamedSetter>,
    pub named_delete: Option<NamedDeleter>,
    /// `[LegacyOverrideBuiltIns]`: named properties shadow the prototype
    /// chain (`DOMStringMap`, `HTMLFormElement`, `Document`).
    pub override_builtins: bool,
    /// `[LegacyUnenumerableNamedProperties]` (`HTMLCollection`,
    /// `NamedNodeMap`, `Window`'s named properties object, …).
    pub unenumerable_names: bool,
}

/// An own property as [`Realm::own_property`] reads it: a data property's
/// value, but only whether an accessor has a getter and a setter (calling
/// them would run script).
#[derive(Clone, Debug)]
pub enum OwnProperty {
    Data {
        value: Value,
        enumerable: bool,
    },
    Accessor {
        get: bool,
        set: bool,
        enumerable: bool,
    },
}

/// A property to define with [`Realm::define_property`].
#[derive(Clone, Debug)]
pub enum PropertyDef {
    Data {
        value: Value,
        writable: bool,
        enumerable: bool,
        configurable: bool,
    },
    Accessor {
        get: Option<NativeFn>,
        set: Option<NativeFn>,
        enumerable: bool,
        configurable: bool,
    },
    /// An accessor whose functions carry `data` ([`CallArgs::data`]): one
    /// native pair serves many properties, each told which it is by its
    /// data (`CSSStyleDeclaration`'s hundreds of property attributes).
    AccessorWithData {
        get: Option<NativeFn>,
        set: Option<NativeFn>,
        data: HostData,
        enumerable: bool,
        configurable: bool,
    },
}

/// A promise and its resolving functions (ECMA-262 §27.2.1.5
/// NewPromiseCapability). Call `resolve`/`reject` with [`Realm::call`].
#[derive(Clone, Debug)]
pub struct Deferred {
    pub promise: Object,
    pub resolve: Object,
    pub reject: Object,
}

/// Host code run as a microtask.
pub type HostMicrotask = Box<dyn FnOnce(&mut dyn Realm)>;

/// A microtask queued by the host.
pub enum Microtask {
    /// Call this function with no arguments and `this` undefined
    /// (`queueMicrotask`); an exception is reported like an uncaught one.
    Callback(Object),
    /// Run host code (MutationObserver notification, HTML §8.1.4.4 and DOM
    /// §4.3.3). It reports its own exceptions.
    Host(HostMicrotask),
}

/// Bounds on runaway scripts. Exceeding `loop_iterations` or `stack_size`
/// throws an error that scripts cannot catch, so a hostile `while(true){}`
/// ends with an error report instead of hanging the tab. Exceeding
/// `recursion` or `native_stack` throws a RangeError ("Maximum call stack
/// size exceeded") that they can catch, as in browsers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Loop iterations in one function call, all its loops together.
    pub loop_iterations: u64,
    /// Nested calls.
    pub recursion: usize,
    /// Value stack slots.
    pub stack_size: usize,
    /// Bytes of the thread's native stack scripts may use, counted from
    /// the shallowest point at which the thread has created a realm (as
    /// this one is created).
    ///
    /// The thread must have at least as much again below that: it is for
    /// what a script can start at any depth and nothing interrupts there
    /// (parsing and compiling source text, regular expressions, garbage
    /// collection, the host's own functions). The nesting of source text is
    /// bounded in proportion.
    ///
    /// The default is for threads of 2 MiB, Rust's default.
    pub native_stack: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            loop_iterations: 1 << 28,
            recursion: 2048,
            stack_size: 1 << 20,
            native_stack: 1 << 20,
        }
    }
}

/// Options for a new realm.
#[derive(Clone, Debug, Default)]
pub struct RealmOptions {
    pub limits: Limits,
}

/// A JavaScript engine: creates realms. Shared by every tab, so it is a
/// `Send + Sync` factory; the realms it creates are single-threaded.
pub trait ScriptEngine: Send + Sync {
    /// Short engine name for `ferrite://version` and logs.
    fn name(&self) -> &'static str;
    fn new_realm(&self, options: &RealmOptions) -> Box<dyn Realm>;
}

/// One JavaScript global environment.
///
/// Every operation that can run JavaScript (getters, `toString`, Proxy
/// traps) returns `Result<_, Throw>`. None panics on hostile input.
pub trait Realm {
    // ----- running code -----

    /// Parse and run a classic script (ECMA-262 ScriptEvaluation) in the
    /// global scope. Returns the completion value. Runs no microtasks: the
    /// caller performs the checkpoint ([`Realm::run_microtasks`]).
    fn eval_script(&mut self, source: &str, origin: &ScriptOrigin) -> Result<Value, Throw>;

    /// Call `f` (TypeError if not callable).
    fn call(&mut self, f: &Value, this: &Value, args: &[Value]) -> Result<Value, Throw>;

    /// `new f(...args)` (TypeError if not a constructor).
    fn construct(&mut self, f: &Object, args: &[Value]) -> Result<Object, Throw>;

    fn is_callable(&self, v: &Value) -> bool;

    // ----- microtasks (HTML §8.1.4.4 "perform a microtask checkpoint") -----

    fn queue_microtask(&mut self, task: Microtask);

    /// Run promise jobs and queued microtasks, in FIFO order, until the
    /// queue is empty (including jobs queued while running). Returns the
    /// exceptions that escaped `Microtask::Callback`s and promise jobs, for
    /// the host to report.
    fn run_microtasks(&mut self) -> Vec<Throw>;

    /// Promises rejected with no handler since the last call, minus those
    /// that got a handler since (HTML §8.1.4.7 "unhandled promise
    /// rejections"): `(promise, reason)`.
    fn take_unhandled_rejections(&mut self) -> Vec<(Object, Value)>;
    /// Promises that got their first handler after
    /// [`Realm::take_unhandled_rejections`] returned them (HTML §8.1.4.7
    /// HostPromiseRejectionTracker "handle": the `rejectionhandled`
    /// event), in that order.
    fn take_handled_rejections(&mut self) -> Vec<Object>;

    // ----- conversions (ECMA-262 §7.1) -----

    fn to_string(&mut self, v: &Value) -> Result<String, Throw>;
    fn to_number(&mut self, v: &Value) -> Result<f64, Throw>;

    // ----- objects -----

    fn global(&self) -> Object;
    /// An ordinary object inheriting from `Object.prototype`.
    fn new_object(&mut self) -> Object;
    fn new_array(&mut self, items: Vec<Value>) -> Object;
    fn is_array(&mut self, v: &Value) -> Result<bool, Throw>;
    /// `[[Get]]` with a string key (array indices are strings too).
    fn get(&mut self, obj: &Object, key: &str) -> Result<Value, Throw>;
    /// `[[Set]]`; throws when the assignment fails (strict semantics).
    fn set(&mut self, obj: &Object, key: &str, value: Value) -> Result<(), Throw>;
    fn has(&mut self, obj: &Object, key: &str) -> Result<bool, Throw>;
    fn delete(&mut self, obj: &Object, key: &str) -> Result<bool, Throw>;
    /// `[[DefineOwnProperty]]`; throws when it fails.
    fn define_property(&mut self, obj: &Object, key: &str, def: PropertyDef) -> Result<(), Throw>;
    /// Own enumerable string-keyed property names, in property order
    /// (`Object.keys`).
    fn own_keys(&mut self, obj: &Object) -> Result<Vec<String>, Throw>;
    /// Whether `obj` is a Proxy exotic object (ECMA-262 §10.5) made by
    /// script. Legacy platform objects
    /// ([`Realm::new_legacy_platform_object`]) are not: their internal
    /// methods are the host's.
    fn is_proxy(&self, obj: &Object) -> bool;
    /// `obj`'s own property `key` as its [[GetOwnProperty]] reports it,
    /// read without running script: no getter, setter or proxy trap runs
    /// (a legacy platform object answers through the host's hooks, WebIDL
    /// §3.9.1). `Ok(None)` when there is no such property, and for a
    /// [proxy](Realm::is_proxy), whose answer would need a trap.
    fn own_property(&mut self, obj: &Object, key: &str) -> Result<Option<OwnProperty>, Throw>;
    /// The first `max` names [`Realm::own_keys`] would return, and how many
    /// it would return in all, without running script and without building
    /// the names beyond the first `max` (a typed array or String object
    /// counts its indices from its length). A [proxy](Realm::is_proxy) has
    /// none (its keys would need a trap).
    fn own_keys_bounded(
        &mut self,
        obj: &Object,
        max: usize,
    ) -> Result<(Vec<String>, usize), Throw> {
        Ok(self
            .own_keys_within(obj, max, usize::MAX)?
            .unwrap_or_default())
    }
    /// [`Realm::own_keys_bounded`] that also stops once the names it has
    /// built take more than `budget` (each counts [`SNAPSHOT_ITEM_BYTES`]
    /// plus its UTF-8 length): `None` then, with no name beyond the
    /// budget copied.
    fn own_keys_within(
        &mut self,
        obj: &Object,
        max: usize,
        budget: usize,
    ) -> Result<Option<(Vec<String>, usize)>, Throw>;
    /// The tag `Object.prototype.toString` (ECMA-262 §20.1.3.6) shows for
    /// `obj` — `"Math"` for `[object Math]` — without running script: an
    /// `@@toStringTag` behind a getter or a proxy is not consulted, the
    /// built-in tag (`Object`, `Array`, `Function`, `Error`, …) is used
    /// instead.
    fn to_string_tag(&mut self, obj: &Object) -> String;
    fn get_prototype(&mut self, obj: &Object) -> Result<Option<Object>, Throw>;
    fn set_prototype(&mut self, obj: &Object, proto: Option<&Object>) -> Result<(), Throw>;
    /// Iterate an iterable (ECMA-262 GetIterator + IteratorStep), taking at
    /// most `max` values (RangeError beyond).
    fn iterate(&mut self, iterable: &Value, max: usize) -> Result<Vec<Value>, Throw>;

    // ----- functions -----

    /// A built-in function object running `f`, with `name` and `length`,
    /// carrying `data` (passed back in [`CallArgs::data`]). Not a
    /// constructor.
    fn new_function(
        &mut self,
        name: &str,
        length: u32,
        f: NativeFn,
        data: Option<HostData>,
    ) -> Object;

    // ----- WebIDL interfaces and platform objects -----

    /// Create the interface object and interface prototype object for
    /// `def` (WebIDL §3.7.1, §3.7.3). Throws when the parent is unknown or
    /// the name is already defined.
    fn define_interface(&mut self, def: &InterfaceDef) -> Result<(), Throw>;
    /// Define `name` as a legacy factory function of the defined
    /// interface `interface` (WebIDL §3.7.2 `[LegacyFactoryFunction]`), as
    /// a global property (writable, configurable, non-enumerable): a
    /// constructor running `constructor` (calling it without `new` throws a
    /// TypeError) whose `prototype` is the interface prototype object, so
    /// `Image.prototype === HTMLImageElement.prototype`. Throws when the
    /// interface is unknown.
    fn define_legacy_factory(
        &mut self,
        name: &'static str,
        interface: &str,
        constructor: NativeFn,
        length: u32,
    ) -> Result<(), Throw>;
    fn interface_object(&self, name: &str) -> Option<Object>;
    fn interface_prototype(&self, name: &str) -> Option<Object>;
    /// A platform object implementing interface `name` (its prototype is
    /// the interface prototype object), carrying `data`.
    fn new_platform_object(&mut self, name: &str, data: HostData) -> Result<Object, Throw>;
    /// A platform object with an explicit prototype (constructors honouring
    /// NewTarget: `class X extends Event {}`), carrying `data`.
    fn new_platform_object_with_proto(&mut self, proto: &Object, data: HostData) -> Object;
    /// The host data of a platform object (`None` for any other value).
    /// Legacy platform objects are platform objects; an object the page
    /// builds around one (`new Proxy(list, {})`) is not.
    fn host_data(&self, obj: &Object) -> Option<HostData>;
    /// A legacy platform object (WebIDL §3.9) implementing interface
    /// `name`, carrying `data`, whose indexed and named properties come
    /// from `hooks`.
    fn new_legacy_platform_object(
        &mut self,
        name: &str,
        data: HostData,
        hooks: &'static LegacyHooks,
    ) -> Result<Object, Throw>;
    /// A legacy platform object with an explicit prototype (the named
    /// properties object between `Window.prototype` and
    /// `EventTarget.prototype`, WebIDL §3.7.4).
    fn new_legacy_platform_object_with_proto(
        &mut self,
        proto: &Object,
        data: HostData,
        hooks: &'static LegacyHooks,
    ) -> Object;
    /// Give interface `name`'s prototype the iteration members WebIDL
    /// derives from an indexed property getter: `@@iterator` is
    /// %Array.prototype.values% (§3.7.9). With `value_iterator` (an
    /// `iterable<V>` declaration, §3.7.10) `entries`, `keys`, `values` and
    /// `forEach` are %Array.prototype%'s too.
    fn define_indexed_iteration(&mut self, name: &str, value_iterator: bool) -> Result<(), Throw>;
    /// An iterator prototype object (WebIDL §3.7.10.2 "iterator prototype
    /// object", §3.7.11): inherits from %Iterator.prototype%, with an
    /// enumerable `next` method running `next` and `tag` as its
    /// `@@toStringTag`.
    fn new_iterator_prototype(&mut self, tag: &str, next: NativeFn) -> Result<Object, Throw>;
    /// Define `method` as `obj[@@iterator]` (writable, configurable,
    /// non-enumerable: WebIDL §3.7.9).
    fn define_iterator_method(&mut self, obj: &Object, method: &Object) -> Result<(), Throw>;

    // ----- errors -----

    /// A new error object of `kind` with `message`, ready to throw.
    fn new_error(&mut self, kind: ErrorKind, message: &str) -> Throw;
    /// Describe a thrown value for reporting. (Muting cross-origin errors
    /// is the caller's: it knows which script ran.)
    fn error_report(&mut self, thrown: &Throw) -> ErrorReport;

    // ----- promises -----

    fn new_promise(&mut self) -> Deferred;

    // ----- binary data -----

    fn new_array_buffer(&mut self, bytes: Vec<u8>) -> Result<Object, Throw>;
    fn new_uint8_array(&mut self, bytes: Vec<u8>) -> Result<Object, Throw>;
    /// A copy of the bytes of an ArrayBuffer, typed array or DataView
    /// (WebIDL BufferSource); `None` for anything else.
    fn buffer_source_bytes(&mut self, v: &Value) -> Option<Vec<u8>>;

    // ----- built-in objects (what structured cloning copies) -----
    //
    // None of the readers runs script (no getter, proxy trap or
    // overridable method): they read internal slots. The constructors use
    // the realm's own intrinsics, never the global names a page may have
    // replaced, and a `*_insert` appends to the internal slot without
    // calling `Map.prototype.set` or `Set.prototype.add`.

    /// What `obj` is: see [`Builtin`]. Text of the object is copied only
    /// up to `budget` bytes ([`Builtin::TooLarge`] beyond).
    fn builtin(&mut self, obj: &Object, budget: usize) -> Builtin;
    /// A snapshot of a `Map`'s entries in insertion order (empty for any
    /// other object): `None` when it holds more than `budget` (each value
    /// counts [`SNAPSHOT_ITEM_BYTES`] plus the UTF-8 length of a string),
    /// with no string beyond the budget copied.
    fn map_entries(&mut self, obj: &Object, budget: usize) -> Option<Vec<(Value, Value)>>;
    /// A snapshot of a `Set`'s values in insertion order (empty for any
    /// other object): `None` beyond `budget`, as [`Realm::map_entries`].
    fn set_values(&mut self, obj: &Object, budget: usize) -> Option<Vec<Value>>;
    /// How many bits the BigInt `v` has (its magnitude's), so that a host
    /// can bound [`Realm::bigint_digits`] before it builds them; `None`
    /// for a Symbol.
    fn bigint_bits(&self, v: &Opaque) -> Option<u64>;
    /// The hexadecimal digits of a BigInt, with a leading `-` when it is
    /// negative; `None` for a Symbol. (Hexadecimal because converting a
    /// BigInt of millions of bits to decimal takes quadratic time.) A
    /// BigInt of `n` bits has about `n / 4` digits: see
    /// [`Realm::bigint_bits`].
    fn bigint_digits(&self, v: &Opaque) -> Option<String>;
    /// The `message` an `Error` object holds as an own data property, as
    /// text (ToString; this runs script for a non-string, like
    /// [`Realm::to_string`]); never more than `budget` bytes of it is
    /// copied.
    fn error_message(&mut self, obj: &Object, budget: usize) -> Result<ErrorMessage, Throw>;
    /// The BigInt with these hexadecimal digits (optionally signed); a
    /// SyntaxError if `digits` is not a hexadecimal integer.
    fn new_bigint(&mut self, digits: &str) -> Result<Value, Throw>;
    /// The wrapper object of a Boolean, Number, String or BigInt
    /// primitive (ECMA-262 §7.1.18 ToObject); a TypeError for any other
    /// value.
    fn new_wrapper(&mut self, primitive: &Value) -> Result<Object, Throw>;
    /// A `Date` with this time value.
    fn new_date(&mut self, time: f64) -> Result<Object, Throw>;
    /// A `RegExp` with this pattern and flags (SyntaxError if either is
    /// invalid); its `lastIndex` is 0.
    fn new_regexp(&mut self, source: &str, flags: &str) -> Result<Object, Throw>;
    /// A resizable `ArrayBuffer` of these bytes that can grow to
    /// `max_byte_length` bytes (a RangeError if that is less than their
    /// number).
    fn new_resizable_array_buffer(
        &mut self,
        bytes: Vec<u8>,
        max_byte_length: u64,
    ) -> Result<Object, Throw>;
    /// A typed array or `DataView` of `kind` on the `ArrayBuffer`
    /// `buffer`: `byte_length` bytes from `byte_offset` (a multiple of the
    /// element size; a RangeError if they exceed the buffer). `None` for
    /// `byte_length` makes a typed array track the length of a resizable
    /// buffer to its end (a TypeError for a `DataView`).
    fn new_view(
        &mut self,
        kind: ViewKind,
        buffer: &Object,
        byte_offset: u64,
        byte_length: Option<u64>,
    ) -> Result<Object, Throw>;
    /// An empty `Map`.
    fn new_map(&mut self) -> Object;
    /// Append an entry to `map` (a `Map`; ignored for any other object).
    fn map_insert(&mut self, map: &Object, key: Value, value: Value) -> Result<(), Throw>;
    /// An empty `Set`.
    fn new_set(&mut self) -> Object;
    /// Add a value to `set` (a `Set`; ignored for any other object).
    fn set_insert(&mut self, set: &Object, value: Value) -> Result<(), Throw>;

    // ----- JSON (ECMA-262 §25.5) -----

    fn json_parse(&mut self, text: &str) -> Result<Value, Throw>;
    /// `None` when the value has no JSON representation (`undefined`, a
    /// function).
    fn json_stringify(&mut self, v: &Value) -> Result<Option<String>, Throw>;

    // ----- embedder -----

    /// Data the embedder attaches to the realm (the bindings' host state).
    fn set_embedder_data(&mut self, data: HostData);
    fn embedder_data(&self) -> Option<HostData>;
}
