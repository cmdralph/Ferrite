//! `DOMException` (WebIDL §2.8.1, §3.14.1) and throwing it from natives.

use std::rc::Rc;

use ferrite_dom::error::DomError;
use ferrite_script::{AttributeDef, CallArgs, ConstantDef, InterfaceDef, Realm, Throw, Value};

use super::webidl::{dom_string, this_data};

/// The state of a `DOMException` platform object.
#[derive(Debug)]
pub(crate) struct DomExceptionData {
    pub name: String,
    pub message: String,
}

/// WebIDL §2.8.1 "error names" table: the legacy `code` of a name (0 for
/// names without one).
pub(crate) fn legacy_code(name: &str) -> u16 {
    match name {
        "IndexSizeError" => 1,
        "HierarchyRequestError" => 3,
        "WrongDocumentError" => 4,
        "InvalidCharacterError" => 5,
        "NoModificationAllowedError" => 7,
        "NotFoundError" => 8,
        "NotSupportedError" => 9,
        "InUseAttributeError" => 10,
        "InvalidStateError" => 11,
        "SyntaxError" => 12,
        "InvalidModificationError" => 13,
        "NamespaceError" => 14,
        "InvalidAccessError" => 15,
        "TypeMismatchError" => 17,
        "SecurityError" => 18,
        "NetworkError" => 19,
        "AbortError" => 20,
        "URLMismatchError" => 21,
        "QuotaExceededError" => 22,
        "TimeoutError" => 23,
        "InvalidNodeTypeError" => 24,
        "DataCloneError" => 25,
        _ => 0,
    }
}

/// A new `DOMException` with `name` and `message`, ready to throw. If the
/// interface is somehow missing, a plain `Error` carrying the same text is
/// thrown instead, so callers never fail to throw.
pub(crate) fn dom_exception(realm: &mut dyn Realm, name: &str, message: &str) -> Throw {
    let data = Rc::new(DomExceptionData {
        name: name.to_string(),
        message: message.to_string(),
    });
    match realm.new_platform_object("DOMException", data) {
        Ok(object) => Throw(Value::Object(object)),
        Err(_) => realm.new_error(
            ferrite_script::ErrorKind::Error,
            &format!("{name}: {message}"),
        ),
    }
}

/// Throw the `DOMException` for a DOM algorithm's error.
pub(crate) fn throw_dom_error(realm: &mut dyn Realm, error: &DomError) -> Throw {
    dom_exception(realm, error.name(), &error.to_string())
}

/// `new DOMException(message = "", name = "Error")`, honouring NewTarget
/// so `class E extends DOMException {}` works.
fn construct(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let message = match args.arg(0) {
        Value::Undefined => String::new(),
        v => dom_string(realm, v)?,
    };
    let name = match args.arg(1) {
        Value::Undefined => "Error".to_string(),
        v => dom_string(realm, v)?,
    };
    let data = Rc::new(DomExceptionData { name, message });
    let proto = match args.new_target {
        Some(target) => match realm.get(target, "prototype")? {
            Value::Object(p) => Some(p),
            _ => None,
        },
        None => None,
    };
    let proto = match proto.or_else(|| realm.interface_prototype("DOMException")) {
        Some(p) => p,
        None => {
            return Ok(Value::Object(
                realm.new_platform_object("DOMException", data)?,
            ));
        }
    };
    Ok(Value::Object(
        realm.new_platform_object_with_proto(&proto, data),
    ))
}

fn get_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_data::<DomExceptionData>(realm, args)?
        .name
        .clone()
        .into())
}

fn get_message(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_data::<DomExceptionData>(realm, args)?
        .message
        .clone()
        .into())
}

fn get_code(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<DomExceptionData>(realm, args)?;
    Ok(u32::from(legacy_code(&data.name)).into())
}

const CONSTANTS: &[ConstantDef] = &[
    ConstantDef {
        name: "INDEX_SIZE_ERR",
        value: 1.0,
    },
    ConstantDef {
        name: "DOMSTRING_SIZE_ERR",
        value: 2.0,
    },
    ConstantDef {
        name: "HIERARCHY_REQUEST_ERR",
        value: 3.0,
    },
    ConstantDef {
        name: "WRONG_DOCUMENT_ERR",
        value: 4.0,
    },
    ConstantDef {
        name: "INVALID_CHARACTER_ERR",
        value: 5.0,
    },
    ConstantDef {
        name: "NO_DATA_ALLOWED_ERR",
        value: 6.0,
    },
    ConstantDef {
        name: "NO_MODIFICATION_ALLOWED_ERR",
        value: 7.0,
    },
    ConstantDef {
        name: "NOT_FOUND_ERR",
        value: 8.0,
    },
    ConstantDef {
        name: "NOT_SUPPORTED_ERR",
        value: 9.0,
    },
    ConstantDef {
        name: "INUSE_ATTRIBUTE_ERR",
        value: 10.0,
    },
    ConstantDef {
        name: "INVALID_STATE_ERR",
        value: 11.0,
    },
    ConstantDef {
        name: "SYNTAX_ERR",
        value: 12.0,
    },
    ConstantDef {
        name: "INVALID_MODIFICATION_ERR",
        value: 13.0,
    },
    ConstantDef {
        name: "NAMESPACE_ERR",
        value: 14.0,
    },
    ConstantDef {
        name: "INVALID_ACCESS_ERR",
        value: 15.0,
    },
    ConstantDef {
        name: "VALIDATION_ERR",
        value: 16.0,
    },
    ConstantDef {
        name: "TYPE_MISMATCH_ERR",
        value: 17.0,
    },
    ConstantDef {
        name: "SECURITY_ERR",
        value: 18.0,
    },
    ConstantDef {
        name: "NETWORK_ERR",
        value: 19.0,
    },
    ConstantDef {
        name: "ABORT_ERR",
        value: 20.0,
    },
    ConstantDef {
        name: "URL_MISMATCH_ERR",
        value: 21.0,
    },
    ConstantDef {
        name: "QUOTA_EXCEEDED_ERR",
        value: 22.0,
    },
    ConstantDef {
        name: "TIMEOUT_ERR",
        value: 23.0,
    },
    ConstantDef {
        name: "INVALID_NODE_TYPE_ERR",
        value: 24.0,
    },
    ConstantDef {
        name: "DATA_CLONE_ERR",
        value: 25.0,
    },
];

const INTERFACE: InterfaceDef = InterfaceDef {
    name: "DOMException",
    parent: None,
    constructor: Some(construct),
    constructor_length: 0,
    methods: &[],
    attributes: &[
        AttributeDef {
            name: "name",
            get: get_name,
            set: None,
        },
        AttributeDef {
            name: "message",
            get: get_message,
            set: None,
        },
        AttributeDef {
            name: "code",
            get: get_code,
            set: None,
        },
    ],
    constants: CONSTANTS,
    static_methods: &[],
    global: true,
};

/// Define `DOMException`, whose interface prototype object inherits from
/// `%Error.prototype%` (WebIDL §3.14.1), so `e instanceof Error` holds
/// and `Error.prototype.toString` gives "Name: message".
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&INTERFACE)?;
    let global = realm.global();
    let error = realm.get(&global, "Error")?;
    let error_proto = match &error {
        Value::Object(e) => realm.get(e, "prototype")?,
        _ => Value::Undefined,
    };
    if let (Some(proto), Value::Object(error_proto)) =
        (realm.interface_prototype("DOMException"), error_proto)
    {
        realm.set_prototype(&proto, Some(&error_proto))?;
    }
    Ok(())
}
