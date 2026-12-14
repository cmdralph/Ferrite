//! Structured cloning (HTML §2.7 "safe passing of structured data"):
//! values serialized to a form that holds no JavaScript handles, so it can
//! outlive its realm (`history.state` survives a reload) and be
//! deserialized into another one; and `window.structuredClone()`
//! (HTML §8.1.3).
//!
//! The serialized form is a flat table of records that refer to each other
//! by index, so shared references and cycles are plain indices, and neither
//! direction recurses over the value's depth: serializing walks an explicit
//! stack of frames, deserializing creates every object first and then fills
//! them in. Dropping a [`Serialized`] is not recursive either.
//!
//! Supported: primitives (including BigInt), Boolean, Number, String and
//! BigInt wrapper objects, `Date`, `RegExp` (its `lastIndex` is not kept),
//! `ArrayBuffer` (a resizable one keeps its maximum length), typed arrays
//! (a length-tracking one tracks the length of its clone's buffer) and
//! `DataView` (views on one buffer share it), `Array` (holes and extra
//! properties), ordinary objects, `Map`, `Set`, and `Error` objects (name,
//! message). Not supported, and a `DataCloneError`: functions, symbols,
//! proxies, DOM nodes and other platform objects, promises, weak
//! collections, shared or detached buffers, views that are out of bounds,
//! a `DataView` on a resizable buffer (whether it tracks the buffer's
//! length cannot be read), `Float16Array`. Transferring (`transfer`) is not
//! supported either, so `structuredClone(value, { transfer: [buffer] })`
//! throws.
//! Errors keep neither `stack` nor `cause`, and strings come across with
//! lone surrogates replaced by U+FFFD (the contract's string conversion).
//!
//! Memory: everything the serializer holds counts against [`MAX_BYTES`]
//! while it holds it, including the snapshots of a container's entries,
//! values and keys that were not visited yet (each share is released when
//! its entry is visited and charged as a record). The realm's readers are
//! given what is left and stop before they copy past it. What remains is
//! one copy of a page string at a time (a property value read through
//! [[Get]], and the source of a `RegExp`), dropped before the next is read
//! or charged right away.

use std::collections::HashMap;
use std::mem;

use ferrite_script::{
    Builtin, CallArgs, ErrorKind, ErrorMessage, NativeFn, Object, PropertyDef, Realm,
    SNAPSHOT_ITEM_BYTES, Throw, Value, ViewKind,
};

use super::dom_exception::dom_exception;
use super::webidl;
use super::window::{define_window_members, this_window};

/// The most memory a serialized value may take, counting each record at
/// [`RECORD_COST`] bytes plus its strings and buffers (HTML leaves the
/// limit to the user agent; a hostile page must not exhaust memory).
const MAX_BYTES: usize = 256 << 20;
/// The most records (values and properties) a serialized value may have.
const MAX_RECORDS: usize = 10_000_000;
/// What one record is taken to cost, beyond its own strings and bytes.
const RECORD_COST: usize = 32;
/// The most entries of `transfer` read (it must be empty anyway).
const MAX_TRANSFER: usize = 1 << 16;

/// A serialized value (HTML §2.7.3 "StructuredSerializeInternal").
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Serialized {
    root: Item,
    records: Vec<Record>,
    /// What the serializer charged for it (see [`RECORD_COST`]).
    bytes: usize,
}

/// A number compared by its bits, so a serialized `NaN` equals itself and
/// `-0` differs from `0`.
#[derive(Clone, Copy, Debug)]
struct Number(f64);

impl PartialEq for Number {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

/// A serialized value: a primitive, or the index of an object's record.
#[derive(Clone, Debug, PartialEq)]
enum Item {
    Undefined,
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    /// Hexadecimal digits, with a leading `-` when negative.
    BigInt(String),
    Ref(u32),
}

/// A serialized object.
#[derive(Clone, Debug, PartialEq)]
enum Record {
    Boolean(bool),
    Number(Number),
    String(String),
    BigInt(String),
    Date(Number),
    RegExp {
        source: String,
        flags: String,
    },
    ArrayBuffer {
        bytes: Vec<u8>,
        /// `[[ArrayBufferMaxByteLength]]` of a resizable buffer.
        max_byte_length: Option<u64>,
    },
    View {
        kind: ViewKind,
        /// The record of the buffer (an `ArrayBuffer`).
        buffer: u32,
        byte_offset: u64,
        /// `None` for a typed array tracking the buffer's length.
        byte_length: Option<u64>,
    },
    Map(Vec<(Item, Item)>),
    Set(Vec<Item>),
    Error {
        kind: ErrorKind,
        message: Option<String>,
    },
    Array {
        length: u32,
        props: Vec<(String, Item)>,
    },
    Object(Vec<(String, Item)>),
}

impl Serialized {
    /// About how much memory the serialized value holds, in bytes: each
    /// value and property at [`RECORD_COST`], plus strings and buffers
    /// (what `history.state` is bounded by).
    pub(crate) fn byte_size(&self) -> usize {
        self.bytes
    }
}

/// HTML §2.7.5 "StructuredSerializeForStorage". A "DataCloneError"
/// `DOMException` for a value that cannot be serialized (or is too big);
/// anything a getter throws.
pub(crate) fn serialize(realm: &mut dyn Realm, value: &Value) -> Result<Serialized, Throw> {
    let global = realm.global();
    let mut serializer = Serializer {
        realm,
        global,
        records: Vec::new(),
        memory: HashMap::new(),
        stack: Vec::new(),
        count: 0,
        bytes: 0,
        held: 0,
    };
    let root = serializer.item(value.clone())?;
    while let Some((record, slot, child)) = serializer.next_child()? {
        let item = serializer.item(child)?;
        serializer.attach(record, slot, item);
    }
    Ok(Serialized {
        root,
        records: serializer.records,
        bytes: serializer.bytes,
    })
}

/// What the serializer still has to visit of a container.
enum Cursor {
    /// The enumerable own string keys of an `Array` or ordinary object,
    /// fixed when it was reached (HTML §2.7.3 step 26).
    Props {
        keys: Vec<String>,
        next: usize,
    },
    /// A snapshot of a `Map`'s entries: keys and values alternately. A
    /// child is taken out of it (left `undefined`) when it is visited.
    Map {
        entries: Vec<(Value, Value)>,
        next: usize,
    },
    Set {
        values: Vec<Value>,
        next: usize,
    },
}

struct Frame {
    object: Object,
    record: usize,
    cursor: Cursor,
}

/// Where a visited child goes in its parent's record.
enum Slot {
    Prop(String),
    MapKey,
    MapValue,
    SetValue,
}

struct Serializer<'a> {
    realm: &'a mut dyn Realm,
    global: Object,
    records: Vec<Record>,
    /// The "memory" map (HTML §2.7.3): each object seen, with its record.
    /// The keys keep the objects alive, so their identities stay valid.
    memory: HashMap<Object, u32>,
    /// The containers whose children are being visited, innermost last.
    stack: Vec<Frame>,
    count: usize,
    /// What the records made so far cost.
    bytes: usize,
    /// What the snapshots of the containers on the stack still hold.
    held: usize,
}

/// What a value of a snapshot counts while the snapshot holds it (the
/// realm's readers count the same).
fn held_cost(value: &Value) -> usize {
    match value {
        Value::String(s) => SNAPSHOT_ITEM_BYTES.saturating_add(s.len()),
        _ => SNAPSHOT_ITEM_BYTES,
    }
}

impl Serializer<'_> {
    fn data_clone_error(&mut self, message: &str) -> Throw {
        dom_exception(self.realm, "DataCloneError", message)
    }

    fn too_large(&mut self) -> Throw {
        self.data_clone_error("The value is too large to be cloned.")
    }

    /// Whether the records and snapshots so far are within the limits.
    fn check(&mut self) -> Result<(), Throw> {
        if self.count > MAX_RECORDS || self.bytes.saturating_add(self.held) > MAX_BYTES {
            return Err(self.too_large());
        }
        Ok(())
    }

    /// Account for one more record of `size` bytes of its own.
    fn charge(&mut self, size: usize) -> Result<(), Throw> {
        self.count += 1;
        self.bytes = self.bytes.saturating_add(RECORD_COST.saturating_add(size));
        self.check()
    }

    /// Count a snapshot of `size` bytes until it is [released](Self::release)
    /// piece by piece.
    fn hold(&mut self, size: usize) -> Result<(), Throw> {
        self.held = self.held.saturating_add(size);
        self.check()
    }

    fn release(&mut self, size: usize) {
        self.held = self.held.saturating_sub(size);
    }

    /// How much the next record's own data (a string, a snapshot) may
    /// take: what the limit leaves after the record itself.
    fn budget(&self) -> usize {
        MAX_BYTES
            .saturating_sub(self.bytes.saturating_add(self.held))
            .saturating_sub(RECORD_COST)
    }

    /// HTML §2.7.3 steps 3–24: the serialized form of `value`, and for a
    /// container a frame to visit its children later.
    fn item(&mut self, value: Value) -> Result<Item, Throw> {
        match value {
            Value::Undefined => self.charge(0).map(|()| Item::Undefined),
            Value::Null => self.charge(0).map(|()| Item::Null),
            Value::Bool(b) => self.charge(0).map(|()| Item::Bool(b)),
            Value::Number(n) => self.charge(0).map(|()| Item::Number(Number(n))),
            Value::String(s) => {
                self.charge(s.len())?;
                Ok(Item::String(s))
            }
            Value::Other(opaque) => {
                let Some(bits) = self.realm.bigint_bits(&opaque) else {
                    return Err(self.data_clone_error("A Symbol could not be cloned."));
                };
                // The digits are built only when they fit (a BigInt of
                // `bits` bits has at most a quarter of that many, plus the
                // sign).
                let digits = usize::try_from(bits.div_ceil(4)).unwrap_or(usize::MAX);
                if digits.saturating_add(1) > self.budget() {
                    return Err(self.too_large());
                }
                match self.realm.bigint_digits(&opaque) {
                    Some(digits) => {
                        self.charge(digits.len())?;
                        Ok(Item::BigInt(digits))
                    }
                    None => Err(self.data_clone_error("A Symbol could not be cloned.")),
                }
            }
            Value::Object(object) => self.object(&object),
        }
    }

    fn object(&mut self, object: &Object) -> Result<Item, Throw> {
        if let Some(&index) = self.memory.get(object) {
            return self.charge(0).map(|()| Item::Ref(index));
        }
        if *object == self.global || self.realm.host_data(object).is_some() {
            return Err(self.data_clone_error("A platform object could not be cloned."));
        }
        let budget = self.budget();
        let record = match self.realm.builtin(object, budget) {
            Builtin::Ordinary => {
                self.container(object, Record::Object(Vec::new()))?;
                return self.reference(object);
            }
            Builtin::Array => {
                let length = self.realm.get(object, "length")?;
                let length = self.realm.to_number(&length)?;
                // Array lengths are integers up to 2^32 - 1.
                let length = length as u32;
                self.container(
                    object,
                    Record::Array {
                        length,
                        props: Vec::new(),
                    },
                )?;
                return self.reference(object);
            }
            Builtin::Map => {
                let Some(entries) = self.realm.map_entries(object, budget) else {
                    return Err(self.too_large());
                };
                let held = entries.iter().fold(0usize, |sum, (key, value)| {
                    sum.saturating_add(held_cost(key))
                        .saturating_add(held_cost(value))
                });
                self.hold(held)?;
                self.push(object, Record::Map(Vec::new()), |record| Frame {
                    object: object.clone(),
                    record,
                    cursor: Cursor::Map { entries, next: 0 },
                })?;
                return self.reference(object);
            }
            Builtin::Set => {
                let Some(values) = self.realm.set_values(object, budget) else {
                    return Err(self.too_large());
                };
                let held = values
                    .iter()
                    .fold(0usize, |sum, value| sum.saturating_add(held_cost(value)));
                self.hold(held)?;
                self.push(object, Record::Set(Vec::new()), |record| Frame {
                    object: object.clone(),
                    record,
                    cursor: Cursor::Set { values, next: 0 },
                })?;
                return self.reference(object);
            }
            Builtin::TooLarge => return Err(self.too_large()),
            Builtin::Error => self.error(object)?,
            Builtin::Boolean(b) => Record::Boolean(b),
            Builtin::Number(n) => Record::Number(Number(n)),
            Builtin::String(s) => {
                self.charge(s.len())?;
                Record::String(s)
            }
            Builtin::BigInt(digits) => {
                self.charge(digits.len())?;
                Record::BigInt(digits)
            }
            Builtin::Date(time) => Record::Date(Number(time)),
            Builtin::RegExp { source, flags } => {
                self.charge(source.len() + flags.len())?;
                Record::RegExp { source, flags }
            }
            Builtin::ArrayBuffer {
                byte_length,
                max_byte_length,
            } => {
                // The size is checked before the bytes are copied.
                self.charge(usize::try_from(byte_length).unwrap_or(usize::MAX))?;
                let value = Value::Object(object.clone());
                match self.realm.buffer_source_bytes(&value) {
                    Some(bytes) => Record::ArrayBuffer {
                        bytes,
                        max_byte_length,
                    },
                    None => return Err(self.data_clone_error("The buffer could not be cloned.")),
                }
            }
            Builtin::View {
                kind,
                buffer,
                byte_offset,
                byte_length,
            } => {
                // The buffer first (HTML §2.7.3 step 23): views on one
                // buffer share its record.
                let Item::Ref(buffer) = self.object(&buffer)? else {
                    return Err(self.data_clone_error("The buffer could not be cloned."));
                };
                Record::View {
                    kind,
                    buffer,
                    byte_offset,
                    byte_length,
                }
            }
            Builtin::Other => {
                let message = if self.realm.is_callable(&Value::Object(object.clone())) {
                    "A function could not be cloned."
                } else {
                    "The object could not be cloned."
                };
                return Err(self.data_clone_error(message));
            }
        };
        self.charge(0)?;
        let index = self.push_record(object, record)?;
        Ok(Item::Ref(index))
    }

    /// The memorized record of `object`, which was just given one.
    fn reference(&mut self, object: &Object) -> Result<Item, Throw> {
        match self.memory.get(object) {
            Some(&index) => Ok(Item::Ref(index)),
            None => Err(self.data_clone_error("The object could not be cloned.")),
        }
    }

    /// Add `record` for `object` to the table and the memory.
    fn push_record(&mut self, object: &Object, record: Record) -> Result<u32, Throw> {
        let Ok(index) = u32::try_from(self.records.len()) else {
            return Err(self.data_clone_error("The value is too large to be cloned."));
        };
        self.records.push(record);
        self.memory.insert(object.clone(), index);
        Ok(index)
    }

    /// Add the record of a container and a frame to visit its children.
    fn push(
        &mut self,
        object: &Object,
        record: Record,
        frame: impl FnOnce(usize) -> Frame,
    ) -> Result<(), Throw> {
        self.charge(0)?;
        let index = self.push_record(object, record)?;
        self.stack.push(frame(index as usize));
        Ok(())
    }

    /// An `Array` or ordinary object: its enumerable own string keys, with
    /// the cost of the keys checked before they are built, and counted
    /// while they wait to be visited.
    fn container(&mut self, object: &Object, record: Record) -> Result<(), Throw> {
        let room = MAX_RECORDS.saturating_sub(self.count);
        let budget = self.budget();
        let Some((keys, total)) = self.realm.own_keys_within(object, room, budget)? else {
            return Err(self.too_large());
        };
        if total > room {
            return Err(self.too_large());
        }
        let held = keys.iter().fold(0usize, |sum, key| {
            sum.saturating_add(SNAPSHOT_ITEM_BYTES)
                .saturating_add(key.len())
        });
        self.hold(held)?;
        self.push(object, record, |record| Frame {
            object: object.clone(),
            record,
            cursor: Cursor::Props { keys, next: 0 },
        })
    }

    /// HTML §2.7.3 step 15 (`Error`): `name` through [[Get]], and `message`
    /// when it is an own data property.
    fn error(&mut self, object: &Object) -> Result<Record, Throw> {
        let name = self.realm.get(object, "name")?;
        let kind = match name.as_str() {
            Some("EvalError") => ErrorKind::EvalError,
            Some("RangeError") => ErrorKind::RangeError,
            Some("ReferenceError") => ErrorKind::ReferenceError,
            Some("SyntaxError") => ErrorKind::SyntaxError,
            Some("TypeError") => ErrorKind::TypeError,
            Some("URIError") => ErrorKind::UriError,
            _ => ErrorKind::Error,
        };
        let budget = self.budget();
        let message = match self.realm.error_message(object, budget)? {
            ErrorMessage::Absent => None,
            ErrorMessage::Text(message) => {
                self.charge(message.len())?;
                Some(message)
            }
            ErrorMessage::TooLarge => return Err(self.too_large()),
        };
        Ok(Record::Error { kind, message })
    }

    /// The next child of the innermost container still to be visited, with
    /// its parent's record and slot; `None` when everything is done.
    ///
    /// Children are read one at a time, in order, so a getter's side
    /// effects happen where the specification puts them (and a property a
    /// getter deleted is skipped, HTML §2.7.3 step 26.3).
    fn next_child(&mut self) -> Result<Option<(usize, Slot, Value)>, Throw> {
        loop {
            let Some(frame) = self.stack.last_mut() else {
                return Ok(None);
            };
            let record = frame.record;
            match &mut frame.cursor {
                Cursor::Props { keys, next } => {
                    let Some(key) = keys.get_mut(*next) else {
                        self.stack.pop();
                        continue;
                    };
                    let key = mem::take(key);
                    *next += 1;
                    let object = frame.object.clone();
                    self.release(SNAPSHOT_ITEM_BYTES.saturating_add(key.len()));
                    if self.realm.own_property(&object, &key)?.is_none() {
                        continue;
                    }
                    self.charge(key.len())?;
                    let value = self.realm.get(&object, &key)?;
                    return Ok(Some((record, Slot::Prop(key), value)));
                }
                Cursor::Map { entries, next } => {
                    let Some(entry) = entries.get_mut(*next / 2) else {
                        self.stack.pop();
                        continue;
                    };
                    let (slot, child) = if *next % 2 == 0 {
                        (Slot::MapKey, mem::replace(&mut entry.0, Value::Undefined))
                    } else {
                        (Slot::MapValue, mem::replace(&mut entry.1, Value::Undefined))
                    };
                    *next += 1;
                    self.release(held_cost(&child));
                    return Ok(Some((record, slot, child)));
                }
                Cursor::Set { values, next } => {
                    let Some(value) = values.get_mut(*next) else {
                        self.stack.pop();
                        continue;
                    };
                    let child = mem::replace(value, Value::Undefined);
                    *next += 1;
                    self.release(held_cost(&child));
                    return Ok(Some((record, Slot::SetValue, child)));
                }
            }
        }
    }

    /// Put the serialized child in its parent's record.
    fn attach(&mut self, record: usize, slot: Slot, item: Item) {
        match (self.records.get_mut(record), slot) {
            (Some(Record::Object(props) | Record::Array { props, .. }), Slot::Prop(key)) => {
                props.push((key, item))
            }
            (Some(Record::Map(entries)), Slot::MapKey) => entries.push((item, Item::Undefined)),
            (Some(Record::Map(entries)), Slot::MapValue) => {
                if let Some(entry) = entries.last_mut() {
                    entry.1 = item;
                }
            }
            (Some(Record::Set(values)), Slot::SetValue) => values.push(item),
            _ => {}
        }
    }
}

/// HTML §2.7.6 "StructuredDeserialize": a new value in `realm`.
pub(crate) fn deserialize(realm: &mut dyn Realm, serialized: &Serialized) -> Result<Value, Throw> {
    let mut objects: Vec<Option<Object>> = Vec::with_capacity(serialized.records.len());
    // Every object but the views, which need their buffers.
    for record in &serialized.records {
        let object = match record {
            Record::Boolean(b) => Some(realm.new_wrapper(&Value::Bool(*b))?),
            Record::Number(n) => Some(realm.new_wrapper(&Value::Number(n.0))?),
            Record::String(s) => Some(realm.new_wrapper(&Value::String(s.clone()))?),
            Record::BigInt(digits) => {
                let value = realm.new_bigint(digits)?;
                Some(realm.new_wrapper(&value)?)
            }
            Record::Date(time) => Some(realm.new_date(time.0)?),
            Record::RegExp { source, flags } => Some(realm.new_regexp(source, flags)?),
            Record::ArrayBuffer {
                bytes,
                max_byte_length: None,
            } => Some(realm.new_array_buffer(bytes.clone())?),
            Record::ArrayBuffer {
                bytes,
                max_byte_length: Some(max_byte_length),
            } => Some(realm.new_resizable_array_buffer(bytes.clone(), *max_byte_length)?),
            Record::View { .. } => None,
            Record::Map(_) => Some(realm.new_map()),
            Record::Set(_) => Some(realm.new_set()),
            Record::Error { kind, message } => {
                let Throw(Value::Object(error)) =
                    realm.new_error(*kind, message.as_deref().unwrap_or_default())
                else {
                    return Err(dom_exception(
                        realm,
                        "DataCloneError",
                        "The error could not be cloned.",
                    ));
                };
                if message.is_none() {
                    realm.delete(&error, "message")?;
                }
                Some(error)
            }
            Record::Array { length, .. } => {
                let array = realm.new_array(Vec::new());
                realm.set(&array, "length", Value::from(*length))?;
                Some(array)
            }
            Record::Object(_) => Some(realm.new_object()),
        };
        objects.push(object);
    }
    for (index, record) in serialized.records.iter().enumerate() {
        if let Record::View {
            kind,
            buffer,
            byte_offset,
            byte_length,
        } = record
        {
            let buffer = objects.get(*buffer as usize).and_then(Option::as_ref);
            let Some(buffer) = buffer else {
                return Err(dom_exception(
                    realm,
                    "DataCloneError",
                    "The view's buffer is missing.",
                ));
            };
            let view = realm.new_view(*kind, &buffer.clone(), *byte_offset, *byte_length)?;
            objects[index] = Some(view);
        }
    }
    // Fill in the containers (a cycle may now refer to any object).
    for (record, object) in serialized.records.iter().zip(&objects) {
        let Some(object) = object else { continue };
        match record {
            Record::Object(props) | Record::Array { props, .. } => {
                for (key, item) in props {
                    let value = resolve(realm, &objects, item)?;
                    // CreateDataProperty: never a setter, `__proto__` is
                    // just a key.
                    realm.define_property(
                        object,
                        key,
                        PropertyDef::Data {
                            value,
                            writable: true,
                            enumerable: true,
                            configurable: true,
                        },
                    )?;
                }
            }
            Record::Map(entries) => {
                for (key, value) in entries {
                    let key = resolve(realm, &objects, key)?;
                    let value = resolve(realm, &objects, value)?;
                    realm.map_insert(object, key, value)?;
                }
            }
            Record::Set(values) => {
                for value in values {
                    let value = resolve(realm, &objects, value)?;
                    realm.set_insert(object, value)?;
                }
            }
            _ => {}
        }
    }
    resolve(realm, &objects, &serialized.root)
}

/// The value an [`Item`] stands for.
fn resolve(realm: &mut dyn Realm, objects: &[Option<Object>], item: &Item) -> Result<Value, Throw> {
    Ok(match item {
        Item::Undefined => Value::Undefined,
        Item::Null => Value::Null,
        Item::Bool(b) => Value::Bool(*b),
        Item::Number(n) => Value::Number(n.0),
        Item::String(s) => Value::String(s.clone()),
        Item::BigInt(digits) => realm.new_bigint(digits)?,
        Item::Ref(index) => match objects.get(*index as usize).and_then(Option::as_ref) {
            Some(object) => Value::Object(object.clone()),
            None => {
                return Err(dom_exception(
                    realm,
                    "DataCloneError",
                    "The value could not be cloned.",
                ));
            }
        },
    })
}

/// `structuredClone(value, options)` (HTML §8.1.3, WebIDL
/// `StructuredSerializeOptions`): `value` serialized and deserialized. A
/// non-empty `transfer` is a `DataCloneError`: transferring is not
/// supported.
fn structured_clone(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_window(realm, args)?;
    webidl::require_args(realm, args, 1, "structuredClone")?;
    let transfer = webidl::dictionary_member(realm, args.arg(1), "transfer")?;
    if !transfer.is_undefined() {
        let transfer = webidl::sequence(realm, &transfer, MAX_TRANSFER)?;
        if transfer
            .iter()
            .any(|item| !matches!(item, Value::Object(_)))
        {
            return Err(realm.new_error(
                ErrorKind::TypeError,
                "Failed to execute 'structuredClone': transfer must contain only objects.",
            ));
        }
        if !transfer.is_empty() {
            return Err(dom_exception(
                realm,
                "DataCloneError",
                "Failed to execute 'structuredClone': transferring objects is not supported.",
            ));
        }
    }
    let serialized = serialize(realm, args.arg(0))?;
    deserialize(realm, &serialized)
}

const OPERATIONS: &[(&str, u32, NativeFn)] = &[("structuredClone", 1, structured_clone)];

/// Define `window.structuredClone`.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    define_window_members(realm, OPERATIONS, &[])
}
