//! `CustomEvent` (DOM §2.4) and the event interfaces HTML and
//! XMLHttpRequest define: `ErrorEvent`, `PromiseRejectionEvent`,
//! `PageTransitionEvent`, `BeforeUnloadEvent`, `HashChangeEvent`,
//! `PopStateEvent`, `MessageEvent` and `ProgressEvent`, and CSSOM View's
//! `MediaQueryListEvent`.

use ferrite_script::{
    AttributeDef, CallArgs, ErrorKind, InterfaceDef, MethodDef, Object, Realm, Throw, Value,
};

use super::super::host;
use super::super::webidl::{
    boolean, dictionary_member, dom_string, double, require_args, sequence, unsigned_long,
};
use super::event::{
    Fields, construct_event, event_init, frozen_empty_array, initialize, this_event, type_arg,
    with_fields,
};

/// `MessageEvent` state (HTML "The MessageEvent interface").
pub(super) struct Message {
    pub data: Value,
    pub origin: String,
    pub last_event_id: String,
    /// The source is the Window (`source` is otherwise null; Ferrite has
    /// no `MessagePort` or `ServiceWorker` sources).
    pub source_window: bool,
    /// The `ports` frozen array (`[SameObject]`-like: the same array until
    /// `initMessageEvent()` replaces it).
    pub ports: Object,
}

impl Message {
    /// The state of a new `MessageEvent` before initialization: data
    /// null, empty strings, no source, no ports.
    pub(super) fn empty(realm: &mut dyn Realm) -> Result<Self, Throw> {
        Ok(Self {
            data: Value::Null,
            origin: String::new(),
            last_event_id: String::new(),
            source_window: false,
            ports: frozen_empty_array(realm)?,
        })
    }
}

/// `Object.freeze(object)` with the realm's original `Object.freeze`.
pub(super) fn freeze(realm: &mut dyn Realm, object: &Object) -> Result<(), Throw> {
    let host = host(realm)?;
    let freeze = host
        .bindings
        .events
        .originals
        .borrow()
        .as_ref()
        .map(|o| o.freeze.clone());
    match freeze {
        Some(freeze) => {
            realm.call(
                &Value::Object(freeze),
                &Value::Undefined,
                &[Value::Object(object.clone())],
            )?;
            Ok(())
        }
        None => Err(realm.new_error(
            ErrorKind::TypeError,
            "The event bindings are not installed.",
        )),
    }
}

/// A dictionary member with a default: the member's value, or `None` when
/// it is undefined (the caller applies the default).
fn member(realm: &mut dyn Realm, dict: &Value, key: &str) -> Result<Option<Value>, Throw> {
    match dictionary_member(realm, dict, key)? {
        Value::Undefined => Ok(None),
        v => Ok(Some(v)),
    }
}

fn string_member(realm: &mut dyn Realm, dict: &Value, key: &str) -> Result<String, Throw> {
    match member(realm, dict, key)? {
        Some(v) => dom_string(realm, &v),
        None => Ok(String::new()),
    }
}

// ----- CustomEvent -----

/// `new CustomEvent(type, eventInitDict)` (DOM §2.4): `detail` defaults
/// to null.
fn construct_custom_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "CustomEvent")?;
    let dict = args.arg(1);
    let init = event_init(realm, dict)?;
    let detail = member(realm, dict, "detail")?.unwrap_or(Value::Null);
    construct_event(
        realm,
        args,
        "CustomEvent",
        type_,
        init,
        Fields::Custom { detail },
    )
}

fn get_detail(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::Custom { detail } => Some(detail.clone()),
        _ => None,
    })
}

/// `initCustomEvent(type, bubbles, cancelable, detail)` (DOM §2.4).
fn init_custom_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_event(realm, args)?;
    if !matches!(&*data.fields.borrow(), Fields::Custom { .. }) {
        return Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"));
    }
    require_args(realm, args, 1, "initCustomEvent")?;
    let type_ = dom_string(realm, args.arg(0))?;
    let bubbles = boolean(args.arg(1));
    let cancelable = boolean(args.arg(2));
    let detail = match args.arg(3) {
        Value::Undefined => Value::Null,
        v => v.clone(),
    };
    if initialize(&data, type_, bubbles, cancelable)
        && let Fields::Custom { detail: d } = &mut *data.fields.borrow_mut()
    {
        *d = detail;
    }
    Ok(Value::Undefined)
}

const CUSTOM_EVENT: InterfaceDef = InterfaceDef {
    name: "CustomEvent",
    parent: Some("Event"),
    constructor: Some(construct_custom_event),
    constructor_length: 1,
    methods: &[MethodDef {
        name: "initCustomEvent",
        length: 1,
        f: init_custom_event,
    }],
    attributes: &[AttributeDef {
        name: "detail",
        get: get_detail,
        set: None,
    }],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- ErrorEvent -----

/// `new ErrorEvent(type, eventInitDict)` (HTML "runtime script errors"):
/// `ErrorEventInit` members in WebIDL order (`colno`, `error`, `filename`,
/// `lineno`, `message`); `error` has no default, so it stays undefined.
fn construct_error_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "ErrorEvent")?;
    let dict = args.arg(1);
    let init = event_init(realm, dict)?;
    let colno = match member(realm, dict, "colno")? {
        Some(v) => unsigned_long(realm, &v)?,
        None => 0,
    };
    let error = dictionary_member(realm, dict, "error")?;
    let filename = string_member(realm, dict, "filename")?;
    let lineno = match member(realm, dict, "lineno")? {
        Some(v) => unsigned_long(realm, &v)?,
        None => 0,
    };
    let message = string_member(realm, dict, "message")?;
    construct_event(
        realm,
        args,
        "ErrorEvent",
        type_,
        init,
        Fields::Error {
            message,
            filename,
            lineno,
            colno,
            error,
        },
    )
}

fn get_message(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::Error { message, .. } => Some(Value::from(message.as_str())),
        _ => None,
    })
}

fn get_filename(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::Error { filename, .. } => Some(Value::from(filename.as_str())),
        _ => None,
    })
}

fn get_lineno(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::Error { lineno, .. } => Some(Value::from(*lineno)),
        _ => None,
    })
}

fn get_colno(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::Error { colno, .. } => Some(Value::from(*colno)),
        _ => None,
    })
}

fn get_error(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::Error { error, .. } => Some(error.clone()),
        _ => None,
    })
}

const ERROR_EVENT: InterfaceDef = InterfaceDef {
    name: "ErrorEvent",
    parent: Some("Event"),
    constructor: Some(construct_error_event),
    constructor_length: 1,
    methods: &[],
    attributes: &[
        AttributeDef {
            name: "message",
            get: get_message,
            set: None,
        },
        AttributeDef {
            name: "filename",
            get: get_filename,
            set: None,
        },
        AttributeDef {
            name: "lineno",
            get: get_lineno,
            set: None,
        },
        AttributeDef {
            name: "colno",
            get: get_colno,
            set: None,
        },
        AttributeDef {
            name: "error",
            get: get_error,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- PromiseRejectionEvent -----

/// `new PromiseRejectionEvent(type, eventInitDict)` (HTML "unhandled
/// promise rejections"): the dictionary is required, and so is its
/// `promise` member (any object); `reason` has no default.
fn construct_promise_rejection_event(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    require_args(realm, args, 2, "PromiseRejectionEvent")?;
    let type_ = type_arg(realm, args, "PromiseRejectionEvent")?;
    let dict = args.arg(1);
    let init = event_init(realm, dict)?;
    let promise = match dictionary_member(realm, dict, "promise")? {
        Value::Object(o) => o,
        Value::Undefined => {
            return Err(realm.new_error(
                ErrorKind::TypeError,
                "Failed to read the 'promise' property from 'PromiseRejectionEventInit': \
                 Required member is undefined.",
            ));
        }
        _ => {
            return Err(realm.new_error(
                ErrorKind::TypeError,
                "Failed to read the 'promise' property from 'PromiseRejectionEventInit': \
                 The provided value is not of type 'object'.",
            ));
        }
    };
    let reason = dictionary_member(realm, dict, "reason")?;
    construct_event(
        realm,
        args,
        "PromiseRejectionEvent",
        type_,
        init,
        Fields::PromiseRejection {
            promise: Some(promise),
            reason,
        },
    )
}

fn get_promise(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::PromiseRejection { promise, .. } => {
            Some(promise.clone().map_or(Value::Null, Value::Object))
        }
        _ => None,
    })
}

fn get_reason(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::PromiseRejection { reason, .. } => Some(reason.clone()),
        _ => None,
    })
}

const PROMISE_REJECTION_EVENT: InterfaceDef = InterfaceDef {
    name: "PromiseRejectionEvent",
    parent: Some("Event"),
    constructor: Some(construct_promise_rejection_event),
    constructor_length: 2,
    methods: &[],
    attributes: &[
        AttributeDef {
            name: "promise",
            get: get_promise,
            set: None,
        },
        AttributeDef {
            name: "reason",
            get: get_reason,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- PageTransitionEvent -----

/// `new PageTransitionEvent(type, eventInitDict)` (HTML "the
/// PageTransitionEvent interface").
fn construct_page_transition_event(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "PageTransitionEvent")?;
    let dict = args.arg(1);
    let init = event_init(realm, dict)?;
    let persisted = boolean(&dictionary_member(realm, dict, "persisted")?);
    construct_event(
        realm,
        args,
        "PageTransitionEvent",
        type_,
        init,
        Fields::PageTransition { persisted },
    )
}

fn get_persisted(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::PageTransition { persisted } => Some(Value::Bool(*persisted)),
        _ => None,
    })
}

const PAGE_TRANSITION_EVENT: InterfaceDef = InterfaceDef {
    name: "PageTransitionEvent",
    parent: Some("Event"),
    constructor: Some(construct_page_transition_event),
    constructor_length: 1,
    methods: &[],
    attributes: &[AttributeDef {
        name: "persisted",
        get: get_persisted,
        set: None,
    }],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- BeforeUnloadEvent -----

/// `BeforeUnloadEvent.returnValue` (HTML "the BeforeUnloadEvent
/// interface"): a string that shadows `Event.returnValue`; a non-empty
/// value asks the user to confirm leaving.
fn get_before_unload_return_value(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::BeforeUnload { return_value } => Some(Value::from(return_value.as_str())),
        _ => None,
    })
}

fn set_before_unload_return_value(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    let data = this_event(realm, args)?;
    if !matches!(&*data.fields.borrow(), Fields::BeforeUnload { .. }) {
        return Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"));
    }
    require_args(realm, args, 1, "returnValue")?;
    let value = dom_string(realm, args.arg(0))?;
    if let Fields::BeforeUnload { return_value } = &mut *data.fields.borrow_mut() {
        *return_value = value;
    }
    Ok(Value::Undefined)
}

const BEFORE_UNLOAD_EVENT: InterfaceDef = InterfaceDef {
    name: "BeforeUnloadEvent",
    parent: Some("Event"),
    constructor: None,
    constructor_length: 0,
    methods: &[],
    attributes: &[AttributeDef {
        name: "returnValue",
        get: get_before_unload_return_value,
        set: Some(set_before_unload_return_value),
    }],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- HashChangeEvent -----

/// `new HashChangeEvent(type, eventInitDict)` (HTML "the HashChangeEvent
/// interface"): members in WebIDL order, `newURL` before `oldURL`.
fn construct_hash_change_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "HashChangeEvent")?;
    let dict = args.arg(1);
    let init = event_init(realm, dict)?;
    let new_url = string_member(realm, dict, "newURL")?;
    let old_url = string_member(realm, dict, "oldURL")?;
    construct_event(
        realm,
        args,
        "HashChangeEvent",
        type_,
        init,
        Fields::HashChange { old_url, new_url },
    )
}

fn get_old_url(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::HashChange { old_url, .. } => Some(Value::from(old_url.as_str())),
        _ => None,
    })
}

fn get_new_url(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::HashChange { new_url, .. } => Some(Value::from(new_url.as_str())),
        _ => None,
    })
}

const HASH_CHANGE_EVENT: InterfaceDef = InterfaceDef {
    name: "HashChangeEvent",
    parent: Some("Event"),
    constructor: Some(construct_hash_change_event),
    constructor_length: 1,
    methods: &[],
    attributes: &[
        AttributeDef {
            name: "oldURL",
            get: get_old_url,
            set: None,
        },
        AttributeDef {
            name: "newURL",
            get: get_new_url,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- PopStateEvent -----

/// `new PopStateEvent(type, eventInitDict)` (HTML "the PopStateEvent
/// interface"): `hasUAVisualTransition`, then `state` (default null).
fn construct_pop_state_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "PopStateEvent")?;
    let dict = args.arg(1);
    let init = event_init(realm, dict)?;
    let has_ua_visual_transition =
        boolean(&dictionary_member(realm, dict, "hasUAVisualTransition")?);
    let state = member(realm, dict, "state")?.unwrap_or(Value::Null);
    construct_event(
        realm,
        args,
        "PopStateEvent",
        type_,
        init,
        Fields::PopState {
            state,
            has_ua_visual_transition,
        },
    )
}

fn get_state(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::PopState { state, .. } => Some(state.clone()),
        _ => None,
    })
}

fn get_has_ua_visual_transition(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::PopState {
            has_ua_visual_transition,
            ..
        } => Some(Value::Bool(*has_ua_visual_transition)),
        _ => None,
    })
}

const POP_STATE_EVENT: InterfaceDef = InterfaceDef {
    name: "PopStateEvent",
    parent: Some("Event"),
    constructor: Some(construct_pop_state_event),
    constructor_length: 1,
    methods: &[],
    attributes: &[
        AttributeDef {
            name: "state",
            get: get_state,
            set: None,
        },
        AttributeDef {
            name: "hasUAVisualTransition",
            get: get_has_ua_visual_transition,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- MediaQueryListEvent -----

/// `new MediaQueryListEvent(type, eventInitDict)` (CSSOM View "the
/// MediaQueryListEvent interface"): `media` (default ""), then `matches`
/// (default false).
fn construct_media_query_list_event(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "MediaQueryListEvent")?;
    let dict = args.arg(1);
    let init = event_init(realm, dict)?;
    let media = string_member(realm, dict, "media")?;
    let matches = boolean(&dictionary_member(realm, dict, "matches")?);
    construct_event(
        realm,
        args,
        "MediaQueryListEvent",
        type_,
        init,
        Fields::MediaQuery { media, matches },
    )
}

fn get_media(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::MediaQuery { media, .. } => Some(Value::from(media.as_str())),
        _ => None,
    })
}

fn get_matches(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::MediaQuery { matches, .. } => Some(Value::Bool(*matches)),
        _ => None,
    })
}

const MEDIA_QUERY_LIST_EVENT: InterfaceDef = InterfaceDef {
    name: "MediaQueryListEvent",
    parent: Some("Event"),
    constructor: Some(construct_media_query_list_event),
    constructor_length: 1,
    methods: &[],
    attributes: &[
        AttributeDef {
            name: "media",
            get: get_media,
            set: None,
        },
        AttributeDef {
            name: "matches",
            get: get_matches,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- ProgressEvent -----

/// `new ProgressEvent(type, eventInitDict)` (XMLHttpRequest "interface
/// ProgressEvent"): `lengthComputable`, `loaded`, `total` (doubles).
fn construct_progress_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "ProgressEvent")?;
    let dict = args.arg(1);
    let init = event_init(realm, dict)?;
    let length_computable = boolean(&dictionary_member(realm, dict, "lengthComputable")?);
    let loaded = match member(realm, dict, "loaded")? {
        Some(v) => double(realm, &v)?,
        None => 0.0,
    };
    let total = match member(realm, dict, "total")? {
        Some(v) => double(realm, &v)?,
        None => 0.0,
    };
    construct_event(
        realm,
        args,
        "ProgressEvent",
        type_,
        init,
        Fields::Progress {
            length_computable,
            loaded,
            total,
        },
    )
}

fn get_length_computable(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::Progress {
            length_computable, ..
        } => Some(Value::Bool(*length_computable)),
        _ => None,
    })
}

fn get_loaded(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::Progress { loaded, .. } => Some(Value::Number(*loaded)),
        _ => None,
    })
}

fn get_total(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::Progress { total, .. } => Some(Value::Number(*total)),
        _ => None,
    })
}

const PROGRESS_EVENT: InterfaceDef = InterfaceDef {
    name: "ProgressEvent",
    parent: Some("Event"),
    constructor: Some(construct_progress_event),
    constructor_length: 1,
    methods: &[],
    attributes: &[
        AttributeDef {
            name: "lengthComputable",
            get: get_length_computable,
            set: None,
        },
        AttributeDef {
            name: "loaded",
            get: get_loaded,
            set: None,
        },
        AttributeDef {
            name: "total",
            get: get_total,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

// ----- MessageEvent -----

/// `MessageEventSource?`: only the Window (the other sources, `MessagePort`
/// and `ServiceWorker`, do not exist in Ferrite).
fn message_source(realm: &mut dyn Realm, v: &Value) -> Result<bool, Throw> {
    match v {
        Value::Undefined | Value::Null => Ok(false),
        Value::Object(o) if *o == realm.global() => Ok(true),
        _ => Err(realm.new_error(
            ErrorKind::TypeError,
            "The provided value is not of type '(WindowProxy or MessagePort or ServiceWorker)'.",
        )),
    }
}

/// `sequence<MessagePort>`: Ferrite has no `MessagePort` objects, so only
/// an empty sequence converts.
fn message_ports(realm: &mut dyn Realm, v: &Value) -> Result<(), Throw> {
    if sequence(realm, v, 1)?.is_empty() {
        Ok(())
    } else {
        Err(realm.new_error(
            ErrorKind::TypeError,
            "The provided value is not of type 'MessagePort'.",
        ))
    }
}

/// `new MessageEvent(type, eventInitDict)` (HTML "the MessageEvent
/// interface"): members in WebIDL order (`data`, `lastEventId`, `origin`,
/// `ports`, `source`).
fn construct_message_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "MessageEvent")?;
    let dict = args.arg(1);
    let init = event_init(realm, dict)?;
    let data = member(realm, dict, "data")?.unwrap_or(Value::Null);
    let last_event_id = string_member(realm, dict, "lastEventId")?;
    let origin = string_member(realm, dict, "origin")?;
    if let Some(ports) = member(realm, dict, "ports")? {
        message_ports(realm, &ports)?;
    }
    let source_value = dictionary_member(realm, dict, "source")?;
    let source_window = message_source(realm, &source_value)?;
    let message = Message {
        data,
        origin,
        last_event_id,
        source_window,
        ports: frozen_empty_array(realm)?,
    };
    construct_event(
        realm,
        args,
        "MessageEvent",
        type_,
        init,
        Fields::Message(message),
    )
}

fn get_data(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::Message(m) => Some(m.data.clone()),
        _ => None,
    })
}

fn get_origin(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::Message(m) => Some(Value::from(m.origin.as_str())),
        _ => None,
    })
}

fn get_last_event_id(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::Message(m) => Some(Value::from(m.last_event_id.as_str())),
        _ => None,
    })
}

fn get_source(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let is_window = with_fields(realm, args, |f| match f {
        Fields::Message(m) => Some(m.source_window),
        _ => None,
    })?;
    Ok(if is_window {
        Value::Object(realm.global())
    } else {
        Value::Null
    })
}

fn get_ports(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    with_fields(realm, args, |f| match f {
        Fields::Message(m) => Some(Value::Object(m.ports.clone())),
        _ => None,
    })
}

/// `initMessageEvent(type, bubbles, cancelable, data, origin,
/// lastEventId, source, ports)` (HTML), arguments in declaration order.
fn init_message_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let event = this_event(realm, args)?;
    if !matches!(&*event.fields.borrow(), Fields::Message(_)) {
        return Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"));
    }
    require_args(realm, args, 1, "initMessageEvent")?;
    let type_ = dom_string(realm, args.arg(0))?;
    let bubbles = boolean(args.arg(1));
    let cancelable = boolean(args.arg(2));
    let data = match args.arg(3) {
        Value::Undefined => Value::Null,
        v => v.clone(),
    };
    let origin = match args.arg(4) {
        Value::Undefined => String::new(),
        v => dom_string(realm, v)?,
    };
    let last_event_id = match args.arg(5) {
        Value::Undefined => String::new(),
        v => dom_string(realm, v)?,
    };
    let source_window = message_source(realm, args.arg(6))?;
    if !args.arg(7).is_undefined() {
        message_ports(realm, args.arg(7))?;
    }
    let ports = frozen_empty_array(realm)?;
    if initialize(&event, type_, bubbles, cancelable)
        && let Fields::Message(m) = &mut *event.fields.borrow_mut()
    {
        *m = Message {
            data,
            origin,
            last_event_id,
            source_window,
            ports,
        };
    }
    Ok(Value::Undefined)
}

const MESSAGE_EVENT: InterfaceDef = InterfaceDef {
    name: "MessageEvent",
    parent: Some("Event"),
    constructor: Some(construct_message_event),
    constructor_length: 1,
    methods: &[MethodDef {
        name: "initMessageEvent",
        length: 1,
        f: init_message_event,
    }],
    attributes: &[
        AttributeDef {
            name: "data",
            get: get_data,
            set: None,
        },
        AttributeDef {
            name: "origin",
            get: get_origin,
            set: None,
        },
        AttributeDef {
            name: "lastEventId",
            get: get_last_event_id,
            set: None,
        },
        AttributeDef {
            name: "source",
            get: get_source,
            set: None,
        },
        AttributeDef {
            name: "ports",
            get: get_ports,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    for def in [
        &CUSTOM_EVENT,
        &ERROR_EVENT,
        &PROMISE_REJECTION_EVENT,
        &PAGE_TRANSITION_EVENT,
        &BEFORE_UNLOAD_EVENT,
        &HASH_CHANGE_EVENT,
        &POP_STATE_EVENT,
        &PROGRESS_EVENT,
        &MEDIA_QUERY_LIST_EVENT,
        &MESSAGE_EVENT,
    ] {
        realm.define_interface(def)?;
    }
    Ok(())
}
