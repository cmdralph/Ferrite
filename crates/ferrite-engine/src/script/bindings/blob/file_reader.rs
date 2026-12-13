//! `FileReader` (File API §6).
//!
//! A read is three queued tasks (`loadstart`, one `progress`, the result
//! with `load` and `loadend`), run in that order; the bytes are in memory
//! already, so nothing is read "in parallel". `abort()` bumps the read's
//! generation, which turns the tasks of the aborted read into no-ops (File
//! API §6.2.2 "discard any tasks that have not yet run").

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use encoding_rs::Encoding;
use ferrite_dom::events::EventTarget;
use ferrite_script::{
    AttributeDef, CallArgs, ConstantDef, ErrorKind, InterfaceDef, MethodDef, Realm, Throw, Value,
};

use super::super::dom_exception::dom_exception;
use super::super::events::target::{new_object_target, object_target_state};
use super::super::events::{EventInit, Flags, fire, handlers};
use super::super::webidl::{dom_string, require_args};
use super::super::window::base64;
use super::super::{Task, host};
use super::{BlobData, MAX_STRING_SOURCE, blob_data, copy_bytes};
use crate::script::bindings::body::prototype_from;
use crate::script::event_loop::{MAX_QUEUED_TASKS, TaskSource};

/// `readyState` values (File API §6.1).
const EMPTY: u16 = 0;
const LOADING: u16 = 1;
const DONE: u16 = 2;

/// Tasks one read queues.
const TASKS_PER_READ: usize = 3;

/// The state of a `FileReader`.
struct ReaderData {
    state: Cell<u16>,
    result: RefCell<Value>,
    error: RefCell<Value>,
    /// Incremented by every read and abort; tasks of an older read do
    /// nothing.
    generation: Cell<u64>,
}

/// How a read turns the bytes into a result (File API §6.4.2).
#[derive(Clone, Copy)]
enum Mode {
    ArrayBuffer,
    BinaryString,
    DataUrl,
    /// With the encoding the label argument named, if any.
    Text(Option<&'static Encoding>),
}

fn construct(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let proto = prototype_from(realm, args, "FileReader")?;
    let state = Rc::new(ReaderData {
        state: Cell::new(EMPTY),
        result: RefCell::new(Value::Null),
        error: RefCell::new(Value::Null),
        generation: Cell::new(0),
    });
    let (object, _) = new_object_target(realm, "FileReader", proto.as_ref(), Some(state))?;
    Ok(object.into())
}

/// The target id and state of `this`.
fn this_reader(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<(u64, Rc<ReaderData>), Throw> {
    match object_target_state::<ReaderData>(realm, args.this) {
        Some(found) => Ok(found),
        None => Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation")),
    }
}

fn fire_progress(realm: &mut dyn Realm, id: u64, type_: &str, loaded: usize, total: usize) {
    // Failing to fire is a binding failure with no one to tell.
    let _ = fire(
        realm,
        EventTarget::Object(id),
        type_,
        Flags::default(),
        EventInit::ProgressEvent {
            length_computable: true,
            loaded: loaded as f64,
            total: total as f64,
        },
    );
}

/// The `charset` parameter of a MIME type string, if any.
fn charset_of(mime: &str) -> Option<&str> {
    mime.split(';').skip(1).find_map(|parameter| {
        let (name, value) = parameter.split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| value.trim().trim_matches('"'))
    })
}

/// The result of a read (File API §6.4.2 "package data"), or why it
/// failed.
fn read_result(realm: &mut dyn Realm, blob: &BlobData, mode: Mode) -> Result<Value, &'static str> {
    const TOO_LARGE: &str = "The file is too large to read.";
    if !matches!(mode, Mode::ArrayBuffer) && blob.bytes.len() > MAX_STRING_SOURCE {
        return Err(TOO_LARGE);
    }
    match mode {
        Mode::ArrayBuffer => {
            let copy = copy_bytes(&blob.bytes).ok_or(TOO_LARGE)?;
            realm
                .new_array_buffer(copy)
                .map(Value::Object)
                .map_err(|_| TOO_LARGE)
        }
        Mode::BinaryString => Ok(blob
            .bytes
            .iter()
            .map(|&b| char::from(b))
            .collect::<String>()
            .into()),
        Mode::DataUrl => {
            let mime = if blob.content_type.is_empty() {
                "application/octet-stream"
            } else {
                &blob.content_type
            };
            Ok(format!("data:{mime};base64,{}", base64::encode(&blob.bytes)).into())
        }
        Mode::Text(label) => {
            let fallback = label
                .or_else(|| {
                    charset_of(&blob.content_type)
                        .and_then(|charset| Encoding::for_label(charset.as_bytes()))
                })
                .unwrap_or(encoding_rs::UTF_8);
            Ok(fallback.decode(&blob.bytes).0.into_owned().into())
        }
    }
}

/// File API §6.2 "read operation", queueing the tasks.
fn start_read(
    realm: &mut dyn Realm,
    id: u64,
    reader: &Rc<ReaderData>,
    blob: Rc<BlobData>,
    mode: Mode,
) -> Result<Value, Throw> {
    if reader.state.get() == LOADING {
        return Err(dom_exception(
            realm,
            "InvalidStateError",
            "The FileReader is already reading.",
        ));
    }
    let host = host(realm)?;
    if host.bindings.event_loop.borrow().task_count() + TASKS_PER_READ > MAX_QUEUED_TASKS {
        return Err(dom_exception(
            realm,
            "QuotaExceededError",
            "Too many tasks are pending.",
        ));
    }
    reader.state.set(LOADING);
    *reader.result.borrow_mut() = Value::Null;
    *reader.error.borrow_mut() = Value::Null;
    let generation = reader.generation.get().wrapping_add(1);
    reader.generation.set(generation);
    let size = blob.bytes.len();

    let queue = |task: Task| {
        host.bindings
            .event_loop
            .borrow_mut()
            .queue_task(TaskSource::Other, task);
    };
    {
        let reader = Rc::clone(reader);
        queue(Box::new(move |realm, _| {
            if reader.generation.get() == generation {
                fire_progress(realm, id, "loadstart", 0, size);
            }
        }));
    }
    {
        let reader = Rc::clone(reader);
        queue(Box::new(move |realm, _| {
            if reader.generation.get() == generation && size > 0 {
                fire_progress(realm, id, "progress", size, size);
            }
        }));
    }
    {
        let reader = Rc::clone(reader);
        queue(Box::new(move |realm, _| {
            if reader.generation.get() != generation {
                return;
            }
            let outcome = read_result(realm, &blob, mode);
            reader.state.set(DONE);
            match outcome {
                Ok(result) => {
                    *reader.result.borrow_mut() = result;
                    fire_progress(realm, id, "load", size, size);
                }
                Err(message) => {
                    *reader.error.borrow_mut() =
                        dom_exception(realm, "NotReadableError", message).0;
                    fire_progress(realm, id, "error", 0, size);
                }
            }
            // A handler may have started another read.
            if reader.state.get() != LOADING {
                fire_progress(realm, id, "loadend", size, size);
            }
        }));
    }
    Ok(Value::Undefined)
}

/// The blob argument of the `readAs*` operations.
fn blob_argument(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    name: &str,
) -> Result<Rc<BlobData>, Throw> {
    require_args(realm, args, 1, name)?;
    blob_data(realm, args.arg(0)).ok_or_else(|| {
        let message = format!(
            "Failed to execute '{name}' on 'FileReader': parameter 1 is not of type 'Blob'."
        );
        realm.new_error(ErrorKind::TypeError, &message)
    })
}

fn read_as(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    name: &str,
    mode: Mode,
) -> Result<Value, Throw> {
    let (id, reader) = this_reader(realm, args)?;
    let blob = blob_argument(realm, args, name)?;
    start_read(realm, id, &reader, blob, mode)
}

fn read_as_array_buffer(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    read_as(realm, args, "readAsArrayBuffer", Mode::ArrayBuffer)
}

fn read_as_binary_string(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    read_as(realm, args, "readAsBinaryString", Mode::BinaryString)
}

fn read_as_data_url(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    read_as(realm, args, "readAsDataURL", Mode::DataUrl)
}

fn read_as_text(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (id, reader) = this_reader(realm, args)?;
    let blob = blob_argument(realm, args, "readAsText")?;
    let label = match args.arg(1) {
        Value::Undefined => None,
        v => Some(dom_string(realm, v)?),
    };
    let encoding = label.and_then(|label| Encoding::for_label(label.as_bytes()));
    start_read(realm, id, &reader, blob, Mode::Text(encoding))
}

/// `abort()` (File API §6.2.2): an unfinished read ends with `abort` and
/// (unless a handler started a new read) `loadend`; otherwise the result is cleared.
fn abort(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (id, reader) = this_reader(realm, args)?;
    *reader.result.borrow_mut() = Value::Null;
    if reader.state.get() != LOADING {
        return Ok(Value::Undefined);
    }
    reader.state.set(DONE);
    reader
        .generation
        .set(reader.generation.get().wrapping_add(1));
    fire_progress(realm, id, "abort", 0, 0);
    // An `abort` handler may have started another read.
    if reader.state.get() != LOADING {
        fire_progress(realm, id, "loadend", 0, 0);
    }
    Ok(Value::Undefined)
}

fn ready_state(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (_, reader) = this_reader(realm, args)?;
    Ok(u32::from(reader.state.get()).into())
}

fn result(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (_, reader) = this_reader(realm, args)?;
    let value = reader.result.borrow().clone();
    Ok(value)
}

fn error(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (_, reader) = this_reader(realm, args)?;
    let value = reader.error.borrow().clone();
    Ok(value)
}

/// The getter and setter of event handler IDL attribute `$name`.
macro_rules! event_handler {
    ($get:ident, $set:ident, $name:literal) => {
        fn $get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            let (id, _) = this_reader(realm, args)?;
            handlers::event_handler_value(realm, EventTarget::Object(id), $name)
        }
        fn $set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            let (id, _) = this_reader(realm, args)?;
            require_args(realm, args, 1, $name)?;
            let object = args.this.as_object().cloned();
            handlers::set_event_handler_value(
                realm,
                EventTarget::Object(id),
                object.as_ref(),
                $name,
                args.arg(0),
            )?;
            Ok(Value::Undefined)
        }
    };
}

event_handler!(get_onloadstart, set_onloadstart, "onloadstart");
event_handler!(get_onprogress, set_onprogress, "onprogress");
event_handler!(get_onload, set_onload, "onload");
event_handler!(get_onabort, set_onabort, "onabort");
event_handler!(get_onerror, set_onerror, "onerror");
event_handler!(get_onloadend, set_onloadend, "onloadend");

const FILE_READER: InterfaceDef = InterfaceDef {
    name: "FileReader",
    parent: Some("EventTarget"),
    constructor: Some(construct),
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "readAsArrayBuffer",
            length: 1,
            f: read_as_array_buffer,
        },
        MethodDef {
            name: "readAsBinaryString",
            length: 1,
            f: read_as_binary_string,
        },
        MethodDef {
            name: "readAsText",
            length: 1,
            f: read_as_text,
        },
        MethodDef {
            name: "readAsDataURL",
            length: 1,
            f: read_as_data_url,
        },
        MethodDef {
            name: "abort",
            length: 0,
            f: abort,
        },
    ],
    attributes: &[
        AttributeDef {
            name: "readyState",
            get: ready_state,
            set: None,
        },
        AttributeDef {
            name: "result",
            get: result,
            set: None,
        },
        AttributeDef {
            name: "error",
            get: error,
            set: None,
        },
        AttributeDef {
            name: "onloadstart",
            get: get_onloadstart,
            set: Some(set_onloadstart),
        },
        AttributeDef {
            name: "onprogress",
            get: get_onprogress,
            set: Some(set_onprogress),
        },
        AttributeDef {
            name: "onload",
            get: get_onload,
            set: Some(set_onload),
        },
        AttributeDef {
            name: "onabort",
            get: get_onabort,
            set: Some(set_onabort),
        },
        AttributeDef {
            name: "onerror",
            get: get_onerror,
            set: Some(set_onerror),
        },
        AttributeDef {
            name: "onloadend",
            get: get_onloadend,
            set: Some(set_onloadend),
        },
    ],
    constants: &[
        ConstantDef {
            name: "EMPTY",
            value: 0.0,
        },
        ConstantDef {
            name: "LOADING",
            value: 1.0,
        },
        ConstantDef {
            name: "DONE",
            value: 2.0,
        },
    ],
    static_methods: &[],
    global: true,
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&FILE_READER)
}
