//! `Blob` and `File` (File API §3, §4); `FileReader` is in
//! [`file_reader`].
//!
//! A blob's bytes are a shared [`Bytes`]: `slice()` and a single-part
//! constructor never copy, and a body extracted from a blob shares them
//! too. `Blob.prototype.stream` is left undefined (there are no streams
//! yet).

mod file_reader;

use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use ferrite_net::Bytes;
use ferrite_script::{
    AttributeDef, CallArgs, ErrorKind, InterfaceDef, MethodDef, Object, Realm, Throw, Value,
};

use super::Task;
use super::body::{prototype_from, utf8_decode};
use super::dom_exception::dom_exception;
use super::host;
use super::webidl::{data_of, dictionary_member, dom_string, require_args, sequence, this_data};
use crate::script::event_loop::TaskSource;

/// The largest blob (RangeError beyond it).
pub(crate) const MAX_BLOB_BYTES: usize = 1 << 30;
/// The longest sequence of parts or file bits.
const MAX_PARTS: usize = 1 << 20;
/// Operations that turn a blob into a string refuse blobs beyond this, so
/// the string (up to three times larger when decoded) stays manageable.
pub(crate) const MAX_STRING_SOURCE: usize = 1 << 28;

/// The state of a `Blob` or `File` (File API §3.1, §4.1).
pub(crate) struct BlobData {
    pub bytes: Bytes,
    /// The `type` (§3.1): empty, or ASCII lowercase printable characters.
    pub content_type: String,
    /// `Some` for a `File`.
    pub file: Option<FileInfo>,
}

/// What a `File` adds to a blob (File API §4.1).
pub(crate) struct FileInfo {
    pub name: String,
    /// `lastModified`: milliseconds since the epoch.
    pub last_modified: i64,
}

/// The blob (or file) `value` is, if it is one.
pub(crate) fn blob_data(realm: &dyn Realm, value: &Value) -> Option<Rc<BlobData>> {
    data_of::<BlobData>(realm, value)
}

/// A new `Blob` with `bytes` (shared, not copied) and `content_type`
/// (normalized as the `type` of the constructor's options is).
pub(crate) fn new_blob(
    realm: &mut dyn Realm,
    bytes: Bytes,
    content_type: &str,
) -> Result<Object, Throw> {
    create(
        realm,
        None,
        BlobData {
            bytes,
            content_type: normalize_type(content_type),
            file: None,
        },
    )
}

/// A new `File` named `name` (a blob that is not a file becomes one for
/// `FormData`, XHR Standard §4.3 "create an entry").
pub(crate) fn new_file(
    realm: &mut dyn Realm,
    bytes: Bytes,
    content_type: &str,
    name: String,
    last_modified: i64,
) -> Result<Object, Throw> {
    create(
        realm,
        None,
        BlobData {
            bytes,
            content_type: normalize_type(content_type),
            file: Some(FileInfo {
                name,
                last_modified,
            }),
        },
    )
}

fn create(realm: &mut dyn Realm, proto: Option<&Object>, data: BlobData) -> Result<Object, Throw> {
    let interface = if data.file.is_some() { "File" } else { "Blob" };
    let data = Rc::new(data);
    match proto {
        Some(proto) => Ok(realm.new_platform_object_with_proto(proto, data)),
        None => realm.new_platform_object(interface, data),
    }
}

/// File API §3.1 the `type` of a blob: empty if any character is outside
/// U+0020 to U+007E, else lowercased.
pub(crate) fn normalize_type(type_: &str) -> String {
    if type_.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        type_.to_ascii_lowercase()
    } else {
        String::new()
    }
}

/// The current time as a `lastModified` value.
pub(crate) fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// A copy of `bytes` that fails instead of aborting when memory runs out.
pub(crate) fn copy_bytes(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len()).ok()?;
    copy.extend_from_slice(bytes);
    Some(copy)
}

/// `long long` without `[EnforceRange]` or `[Clamp]` (WebIDL §3.2.4.6):
/// the integer part, modulo 2^64.
fn to_i64_wrapping(x: f64) -> i64 {
    if !x.is_finite() {
        return 0;
    }
    let integer = x.trunc();
    if integer.abs() < 9_223_372_036_854_775_808.0 {
        return integer as i64;
    }
    (integer.rem_euclid(18_446_744_073_709_551_616.0) as u64) as i64
}

/// `total + add`, or `None` beyond [`MAX_BLOB_BYTES`].
fn grow(total: usize, add: usize) -> Option<usize> {
    total.checked_add(add).filter(|&sum| sum <= MAX_BLOB_BYTES)
}

fn too_large(realm: &mut dyn Realm) -> Throw {
    realm.new_error(
        ErrorKind::RangeError,
        "The blob would be larger than 1 GiB.",
    )
}

// ----------------------------------------------------------------------
// Constructing
// ----------------------------------------------------------------------

/// A converted `BlobPart` (File API §3.1).
enum Part {
    Blob(Rc<BlobData>),
    Bytes(Vec<u8>),
    Text(String),
}

/// `sequence<BlobPart>`: each element a blob, a buffer source (copied now,
/// so later changes to the buffer do not show) or a string.
fn convert_parts(realm: &mut dyn Realm, bits: &Value) -> Result<Vec<Part>, Throw> {
    let items = sequence(realm, bits, MAX_PARTS)?;
    let mut parts = Vec::with_capacity(items.len());
    let mut total = 0usize;
    for item in &items {
        let part = if let Some(blob) = blob_data(realm, item) {
            Part::Blob(blob)
        } else if let Some(bytes) = realm.buffer_source_bytes(item) {
            Part::Bytes(bytes)
        } else {
            Part::Text(dom_string(realm, item)?)
        };
        let size = match &part {
            Part::Blob(blob) => blob.bytes.len(),
            Part::Bytes(bytes) => bytes.len(),
            Part::Text(text) => text.len(),
        };
        let Some(grown) = grow(total, size) else {
            return Err(too_large(realm));
        };
        total = grown;
        parts.push(part);
    }
    Ok(parts)
}

/// File API §3.1 "convert line endings to native line ending".
fn to_native_endings(text: &str) -> String {
    const NATIVE: &str = if cfg!(windows) { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str(NATIVE);
            }
            '\n' => out.push_str(NATIVE),
            c => out.push(c),
        }
    }
    out
}

/// File API §3.1 "process blob parts": the concatenated bytes.
fn process_parts(realm: &mut dyn Realm, parts: Vec<Part>, native: bool) -> Result<Bytes, Throw> {
    if let [Part::Blob(blob)] = parts.as_slice() {
        return Ok(blob.bytes.clone());
    }
    let mut out: Vec<u8> = Vec::new();
    let mut add = |realm: &mut dyn Realm, bytes: &[u8]| -> Result<(), Throw> {
        if out.len().saturating_add(bytes.len()) > MAX_BLOB_BYTES
            || out.try_reserve(bytes.len()).is_err()
        {
            return Err(too_large(realm));
        }
        out.extend_from_slice(bytes);
        Ok(())
    };
    for part in &parts {
        match part {
            Part::Blob(blob) => add(realm, &blob.bytes)?,
            Part::Bytes(bytes) => add(realm, bytes)?,
            Part::Text(text) if native => add(realm, to_native_endings(text).as_bytes())?,
            Part::Text(text) => add(realm, text.as_bytes())?,
        }
    }
    Ok(out.into())
}

/// The members `BlobPropertyBag` has (File API §3.1), read in dictionary
/// order: `endings` then `type`. TypeError for an `endings` that is not an
/// `EndingType`.
fn blob_property_bag(realm: &mut dyn Realm, options: &Value) -> Result<(bool, String), Throw> {
    let native = match dictionary_member(realm, options, "endings")? {
        Value::Undefined => false,
        v => match dom_string(realm, &v)?.as_str() {
            "transparent" => false,
            "native" => true,
            other => {
                let message = format!(
                    "The provided value '{other}' is not a valid enum value of type EndingType."
                );
                return Err(realm.new_error(ErrorKind::TypeError, &message));
            }
        },
    };
    let type_ = match dictionary_member(realm, options, "type")? {
        Value::Undefined => String::new(),
        v => dom_string(realm, &v)?,
    };
    Ok((native, normalize_type(&type_)))
}

/// `new Blob(blobParts, options)`.
fn construct_blob(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let parts = match args.arg(0) {
        Value::Undefined => Vec::new(),
        bits => convert_parts(realm, bits)?,
    };
    let (native, content_type) = blob_property_bag(realm, args.arg(1))?;
    let bytes = process_parts(realm, parts, native)?;
    let proto = prototype_from(realm, args, "Blob")?;
    let data = BlobData {
        bytes,
        content_type,
        file: None,
    };
    Ok(create(realm, proto.as_ref(), data)?.into())
}

/// `new File(fileBits, fileName, options)`.
fn construct_file(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    require_args(realm, args, 2, "File constructor")?;
    let parts = convert_parts(realm, args.arg(0))?;
    let name = dom_string(realm, args.arg(1))?;
    let (native, content_type) = blob_property_bag(realm, args.arg(2))?;
    let last_modified = match dictionary_member(realm, args.arg(2), "lastModified")? {
        Value::Undefined => now_millis(),
        v => {
            let number = realm.to_number(&v)?;
            to_i64_wrapping(number)
        }
    };
    let bytes = process_parts(realm, parts, native)?;
    let proto = prototype_from(realm, args, "File")?;
    let data = BlobData {
        bytes,
        content_type,
        file: Some(FileInfo {
            name,
            last_modified,
        }),
    };
    Ok(create(realm, proto.as_ref(), data)?.into())
}

// ----------------------------------------------------------------------
// Members
// ----------------------------------------------------------------------

fn blob_size(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let blob = this_data::<BlobData>(realm, args)?;
    Ok(Value::Number(blob.bytes.len() as f64))
}

fn blob_type(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let blob = this_data::<BlobData>(realm, args)?;
    Ok(blob.content_type.clone().into())
}

/// `[Clamp] long long` (WebIDL §3.2.4.8 with `[Clamp]`): clamped to the
/// range of a 64-bit integer, ties rounded to even.
fn clamped_long_long(realm: &mut dyn Realm, v: &Value) -> Result<i64, Throw> {
    let x = realm.to_number(v)?;
    if x.is_nan() {
        return Ok(0);
    }
    // Saturating on both ends, which is the clamp.
    Ok(x.round_ties_even() as i64)
}

/// A position `index` relative to a blob of `size` bytes (File API §3.3.1
/// `slice`): negative counts from the end, then clamped to the blob.
fn relative_position(index: i64, size: usize) -> usize {
    let size = size as i128;
    let index = i128::from(index);
    let position = if index < 0 {
        (size + index).max(0)
    } else {
        index.min(size)
    };
    usize::try_from(position).unwrap_or(0)
}

/// `slice(start, end, contentType)`: a blob sharing the bytes.
fn blob_slice(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let blob = this_data::<BlobData>(realm, args)?;
    let start = match args.arg(0) {
        Value::Undefined => None,
        v => Some(clamped_long_long(realm, v)?),
    };
    let end = match args.arg(1) {
        Value::Undefined => None,
        v => Some(clamped_long_long(realm, v)?),
    };
    let content_type = match args.arg(2) {
        Value::Undefined => String::new(),
        v => dom_string(realm, v)?,
    };
    let size = blob.bytes.len();
    let start = start.map_or(0, |s| relative_position(s, size));
    let end = end.map_or(size, |e| relative_position(e, size));
    let bytes = blob.bytes.slice(start..end.max(start));
    Ok(new_blob(realm, bytes, &content_type)?.into())
}

/// A promise already rejected with `error` (WebIDL §3.2.11: an exception
/// thrown by an operation that returns a promise rejects it instead).
fn rejected(realm: &mut dyn Realm, error: Throw) -> Value {
    let deferred = realm.new_promise();
    // The reject function of a fresh promise cannot throw.
    let _ = realm.call(
        &Value::Object(deferred.reject.clone()),
        &Value::Undefined,
        &[error.0],
    );
    Value::Object(deferred.promise)
}

/// `this` of a `Blob` method returning a promise, or the rejected promise
/// to return.
fn this_blob(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Rc<BlobData>, Value> {
    this_data::<BlobData>(realm, args).map_err(|error| rejected(realm, error))
}

/// Queue a task on the file reading task source that settles `promise`
/// with the result of `produce` (File API §3.3 `text()` and friends: the
/// promise is resolved in a task, not synchronously). A full task queue
/// rejects the promise.
fn settle_later(
    realm: &mut dyn Realm,
    produce: impl FnOnce(&mut dyn Realm) -> Result<Value, Throw> + 'static,
) -> Result<Value, Throw> {
    let deferred = realm.new_promise();
    let promise = deferred.promise.clone();
    let reject = deferred.reject.clone();
    let task: Task = Box::new(move |realm, _| {
        let (settle, value) = match produce(realm) {
            Ok(value) => (&deferred.resolve, value),
            Err(Throw(reason)) => (&deferred.reject, reason),
        };
        // The promise capability's functions never throw.
        let _ = realm.call(&Value::Object(settle.clone()), &Value::Undefined, &[value]);
    });
    let queued = host(realm)?
        .bindings
        .event_loop
        .borrow_mut()
        .queue_task(TaskSource::Other, task);
    if !queued {
        let error = dom_exception(realm, "QuotaExceededError", "Too many tasks are pending.");
        // The promise capability's functions never throw.
        let _ = realm.call(&Value::Object(reject), &Value::Undefined, &[error.0]);
    }
    Ok(promise.into())
}

fn blob_text(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let blob = match this_blob(realm, args) {
        Ok(blob) => blob,
        Err(promise) => return Ok(promise),
    };
    settle_later(realm, move |realm| {
        if blob.bytes.len() > MAX_STRING_SOURCE {
            return Err(
                realm.new_error(ErrorKind::RangeError, "The blob is too large for a string.")
            );
        }
        Ok(utf8_decode(&blob.bytes).into_owned().into())
    })
}

fn blob_array_buffer(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let blob = match this_blob(realm, args) {
        Ok(blob) => blob,
        Err(promise) => return Ok(promise),
    };
    settle_later(realm, move |realm| {
        let Some(copy) = copy_bytes(&blob.bytes) else {
            return Err(too_large(realm));
        };
        Ok(realm.new_array_buffer(copy)?.into())
    })
}

fn blob_bytes(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let blob = match this_blob(realm, args) {
        Ok(blob) => blob,
        Err(promise) => return Ok(promise),
    };
    settle_later(realm, move |realm| {
        let Some(copy) = copy_bytes(&blob.bytes) else {
            return Err(too_large(realm));
        };
        Ok(realm.new_uint8_array(copy)?.into())
    })
}

/// `File.name`: TypeError on a blob that is not a file.
fn file_data(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Rc<BlobData>, Throw> {
    let data = this_data::<BlobData>(realm, args)?;
    if data.file.is_none() {
        return Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"));
    }
    Ok(data)
}

fn file_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = file_data(realm, args)?;
    Ok(data.file.as_ref().map(|f| f.name.clone()).into())
}

fn file_last_modified(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = file_data(realm, args)?;
    Ok(Value::Number(
        data.file.as_ref().map_or(0, |f| f.last_modified) as f64,
    ))
}

const BLOB: InterfaceDef = InterfaceDef {
    name: "Blob",
    parent: None,
    constructor: Some(construct_blob),
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "slice",
            length: 0,
            f: blob_slice,
        },
        MethodDef {
            name: "text",
            length: 0,
            f: blob_text,
        },
        MethodDef {
            name: "arrayBuffer",
            length: 0,
            f: blob_array_buffer,
        },
        MethodDef {
            name: "bytes",
            length: 0,
            f: blob_bytes,
        },
    ],
    attributes: &[
        AttributeDef {
            name: "size",
            get: blob_size,
            set: None,
        },
        AttributeDef {
            name: "type",
            get: blob_type,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

const FILE: InterfaceDef = InterfaceDef {
    name: "File",
    parent: Some("Blob"),
    constructor: Some(construct_file),
    constructor_length: 2,
    methods: &[],
    attributes: &[
        AttributeDef {
            name: "name",
            get: file_name,
            set: None,
        },
        AttributeDef {
            name: "lastModified",
            get: file_last_modified,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// Define `Blob`, `File` and `FileReader`.
pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&BLOB)?;
    realm.define_interface(&FILE)?;
    file_reader::install(realm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_are_normalized() {
        assert_eq!(
            normalize_type("Text/HTML;Charset=UTF-8"),
            "text/html;charset=utf-8"
        );
        assert_eq!(normalize_type("text/\u{e9}"), "");
        assert_eq!(normalize_type("a\tb"), "");
        assert_eq!(normalize_type(""), "");
    }

    #[test]
    fn blobs_are_capped_at_one_gibibyte() {
        assert_eq!(grow(0, MAX_BLOB_BYTES), Some(MAX_BLOB_BYTES));
        assert_eq!(grow(MAX_BLOB_BYTES, 1), None);
        assert_eq!(grow(usize::MAX, 1), None);
        assert_eq!(grow(MAX_BLOB_BYTES / 2, MAX_BLOB_BYTES / 2 + 1), None);
    }

    #[test]
    fn integers_wrap_like_long_long() {
        assert_eq!(to_i64_wrapping(f64::NAN), 0);
        assert_eq!(to_i64_wrapping(-5.9), -5);
        assert_eq!(to_i64_wrapping(9_223_372_036_854_775_808.0), i64::MIN);
        assert_eq!(to_i64_wrapping(1e300), 0);
    }

    #[test]
    fn slice_positions_follow_the_file_api() {
        assert_eq!(relative_position(2, 10), 2);
        assert_eq!(relative_position(20, 10), 10);
        assert_eq!(relative_position(-3, 10), 7);
        assert_eq!(relative_position(-30, 10), 0);
        assert_eq!(relative_position(i64::MIN, 10), 0);
        assert_eq!(relative_position(i64::MAX, 10), 10);
    }

    #[test]
    fn native_line_endings_replace_every_break() {
        let native = if cfg!(windows) { "\r\n" } else { "\n" };
        assert_eq!(
            to_native_endings("a\r\nb\rc\nd"),
            format!("a{native}b{native}c{native}d")
        );
    }
}
