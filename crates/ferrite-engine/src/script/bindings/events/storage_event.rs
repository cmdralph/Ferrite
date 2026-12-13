//! `StorageEvent` (HTML §12.2.4 "the StorageEvent interface"): the event
//! fired at the Window of other documents when `localStorage` changes.

use ferrite_script::{
    AttributeDef, CallArgs, ErrorKind, InterfaceDef, MethodDef, Object, Realm, Throw, Value,
};

use super::super::storage::is_storage;
use super::super::webidl::{
    boolean, dictionary_member, dom_string, nullable_dom_string, require_args,
};
use super::event::{
    Fields, construct_event, event_init, initialize, this_event, type_arg, with_fields,
};

/// The state of a `StorageEvent`.
pub(super) struct Storage {
    pub key: Option<String>,
    pub old_value: Option<String>,
    pub new_value: Option<String>,
    pub url: String,
    pub storage_area: Option<Object>,
}

impl Storage {
    /// A new event before initialization: null members, an empty `url`.
    pub(super) fn empty() -> Self {
        Self {
            key: None,
            old_value: None,
            new_value: None,
            url: String::new(),
            storage_area: None,
        }
    }
}

/// `Storage?` (a `Storage` object, `null` or `undefined`): TypeError for
/// any other value.
fn storage_area(realm: &mut dyn Realm, value: &Value) -> Result<Option<Object>, Throw> {
    match value {
        Value::Undefined | Value::Null => Ok(None),
        Value::Object(o) if is_storage(realm, value) => Ok(Some(o.clone())),
        _ => Err(realm.new_error(
            ErrorKind::TypeError,
            "Failed to convert value to 'Storage'.",
        )),
    }
}

/// `new StorageEvent(type, eventInitDict)`: the `StorageEventInit` members
/// in WebIDL order (`key`, `newValue`, `oldValue`, `storageArea`, `url`).
fn construct_storage_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let type_ = type_arg(realm, args, "StorageEvent")?;
    let dict = args.arg(1);
    let init = event_init(realm, dict)?;
    let member = dictionary_member(realm, dict, "key")?;
    let key = nullable_dom_string(realm, &member)?;
    let member = dictionary_member(realm, dict, "newValue")?;
    let new_value = nullable_dom_string(realm, &member)?;
    let member = dictionary_member(realm, dict, "oldValue")?;
    let old_value = nullable_dom_string(realm, &member)?;
    let area = dictionary_member(realm, dict, "storageArea")?;
    let storage_area = storage_area(realm, &area)?;
    let url = match dictionary_member(realm, dict, "url")? {
        Value::Undefined => String::new(),
        v => dom_string(realm, &v)?,
    };
    construct_event(
        realm,
        args,
        "StorageEvent",
        type_,
        init,
        Fields::Storage(Storage {
            key,
            old_value,
            new_value,
            url,
            storage_area,
        }),
    )
}

macro_rules! getter {
    ($name:ident, $field:ident, $convert:expr) => {
        fn $name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            with_fields(realm, args, |f| match f {
                Fields::Storage(s) => Some($convert(&s.$field)),
                _ => None,
            })
        }
    };
}

getter!(get_key, key, |v: &Option<String>| Value::from(v.clone()));
getter!(get_old_value, old_value, |v: &Option<String>| Value::from(
    v.clone()
));
getter!(get_new_value, new_value, |v: &Option<String>| Value::from(
    v.clone()
));
getter!(get_url, url, |v: &String| Value::from(v.as_str()));
getter!(get_storage_area, storage_area, |v: &Option<Object>| {
    v.clone().map_or(Value::Null, Value::Object)
});

/// `initStorageEvent(type, bubbles, cancelable, key, oldValue, newValue,
/// url, storageArea)`: every argument after `type` is optional.
fn init_storage_event(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_event(realm, args)?;
    if !matches!(&*data.fields.borrow(), Fields::Storage(_)) {
        return Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"));
    }
    require_args(realm, args, 1, "initStorageEvent")?;
    let type_ = dom_string(realm, args.arg(0))?;
    let bubbles = boolean(args.arg(1));
    let cancelable = boolean(args.arg(2));
    let key = nullable_dom_string(realm, args.arg(3))?;
    let old_value = nullable_dom_string(realm, args.arg(4))?;
    let new_value = nullable_dom_string(realm, args.arg(5))?;
    let url = match args.arg(6) {
        Value::Undefined => String::new(),
        v => dom_string(realm, v)?,
    };
    let area = storage_area(realm, args.arg(7))?;
    if initialize(&data, type_, bubbles, cancelable)
        && let Fields::Storage(s) = &mut *data.fields.borrow_mut()
    {
        *s = Storage {
            key,
            old_value,
            new_value,
            url,
            storage_area: area,
        };
    }
    Ok(Value::Undefined)
}

const STORAGE_EVENT: InterfaceDef = InterfaceDef {
    name: "StorageEvent",
    parent: Some("Event"),
    constructor: Some(construct_storage_event),
    constructor_length: 1,
    methods: &[MethodDef {
        name: "initStorageEvent",
        length: 1,
        f: init_storage_event,
    }],
    attributes: &[
        AttributeDef {
            name: "key",
            get: get_key,
            set: None,
        },
        AttributeDef {
            name: "oldValue",
            get: get_old_value,
            set: None,
        },
        AttributeDef {
            name: "newValue",
            get: get_new_value,
            set: None,
        },
        AttributeDef {
            name: "url",
            get: get_url,
            set: None,
        },
        AttributeDef {
            name: "storageArea",
            get: get_storage_area,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&STORAGE_EVENT)
}
