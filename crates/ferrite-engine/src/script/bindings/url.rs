//! `URL` (URL Standard §6.1) and `URLSearchParams` (§6.2).
//!
//! A URL's `searchParams` is one object for the URL's lifetime whose list
//! and the URL's query follow each other. Changing the list (the "update
//! steps") only marks the URL stale; the next read of the URL serializes
//! the list into its query, so a loop of `append` calls is linear instead
//! of reserializing the query every time. Setting `search` or `href`
//! replaces the list directly, which is why the two directions cannot
//! recurse. The component getters and setters are the URL Standard's, from
//! the `url` crate's `quirks` module, shared with `HTMLHyperlinkElementUtils`.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use ferrite_script::{
    AttributeDef, CallArgs, ConstantDef, ErrorKind, HostData, InterfaceDef, MethodDef, Object,
    OwnProperty, Realm, Throw, Value,
};
use url::Url;

use super::body::{has_enumerable_symbol, iterator_method, prototype_from};
use super::html_elements::hyperlink::{Component, apply_component, component_of};
use super::iterable::{PairIterable, define_pair_iterable};
use super::webidl::{dom_string, require_args, this_data};

/// Most pairs a `URLSearchParams` constructor takes from a sequence or a
/// record (RangeError beyond, protecting memory).
const MAX_INIT_PAIRS: usize = 1 << 20;
/// Most items of one pair (a pair of any other length is a TypeError, so
/// this only bounds the conversion).
const MAX_PAIR_ITEMS: usize = 1 << 12;

/// The state of a `URL` object (URL Standard §6.1).
pub(crate) struct UrlData {
    url: RefCell<Url>,
    /// The query object's list is newer than the URL's query.
    stale: Cell<bool>,
    /// The URL's "query object" (created with the first `searchParams`).
    query: RefCell<Option<(Object, Rc<ParamsData>)>>,
    /// The list the `search` setter parsed from its raw input while there
    /// is no query object yet: the object, when created, starts with it.
    pending_list: RefCell<Option<Vec<(String, String)>>>,
}

impl UrlData {
    fn new(url: Url) -> Self {
        Self {
            url: RefCell::new(url),
            stale: Cell::new(false),
            query: RefCell::new(None),
            pending_list: RefCell::new(None),
        }
    }

    /// The URL, after applying the query object's "update steps" if the
    /// list changed since.
    fn flush(&self) {
        if !self.stale.replace(false) {
            return;
        }
        let Some((_, params)) = &*self.query.borrow() else {
            return;
        };
        let serialized = serialize(&params.list.borrow());
        let query = if serialized.is_empty() {
            None
        } else {
            Some(serialized.as_str())
        };
        self.url.borrow_mut().set_query(query);
    }

    /// Run `f` on the up-to-date URL.
    fn with<R>(&self, f: impl FnOnce(&mut Url) -> R) -> R {
        self.flush();
        f(&mut self.url.borrow_mut())
    }

    /// The query object's list becomes the URL's query, parsed (the
    /// `href` setter's steps); without a query object, it will be made
    /// from the URL's query.
    fn reparse_query(&self) {
        self.stale.set(false);
        match &*self.query.borrow() {
            Some((_, params)) => {
                *params.list.borrow_mut() = parse(self.url.borrow().query().unwrap_or(""));
            }
            None => *self.pending_list.borrow_mut() = None,
        }
    }

    /// The query object's list becomes `list` (the `search` setter's last
    /// step: its raw input parsed, which the URL parser cut tabs and
    /// newlines from); without a query object, the object made later
    /// starts with it.
    fn set_list(&self, list: Vec<(String, String)>) {
        self.stale.set(false);
        match &*self.query.borrow() {
            Some((_, params)) => *params.list.borrow_mut() = list,
            None => *self.pending_list.borrow_mut() = Some(list),
        }
    }
}

/// The state of a `URLSearchParams` object: its list of name-value pairs.
pub(crate) struct ParamsData {
    list: RefCell<Vec<(String, String)>>,
    /// The URL this is the query object of.
    url: Weak<UrlData>,
}

impl ParamsData {
    /// URL Standard §6.2 "update steps", deferred (see the module docs).
    fn updated(&self) {
        if let Some(url) = self.url.upgrade() {
            url.stale.set(true);
        }
    }
}

/// `application/x-www-form-urlencoded` parser (URL Standard §5.1).
pub(crate) fn parse(input: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(input.as_bytes())
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect()
}

/// `application/x-www-form-urlencoded` serializer (URL Standard §5.2).
pub(crate) fn serialize(list: &[(String, String)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (name, value) in list {
        serializer.append_pair(name, value);
    }
    serializer.finish()
}

/// The list of the `URLSearchParams` `value` is, if it is one.
pub(crate) fn search_params_of(realm: &dyn Realm, value: &Value) -> Option<Vec<(String, String)>> {
    let params = super::webidl::data_of::<ParamsData>(realm, value)?;
    let list = params.list.borrow().clone();
    Some(list)
}

/// A new `URLSearchParams` with `list`.
pub(crate) fn new_search_params(
    realm: &mut dyn Realm,
    proto: Option<&Object>,
    list: Vec<(String, String)>,
) -> Result<Object, Throw> {
    let data = Rc::new(ParamsData {
        list: RefCell::new(list),
        url: Weak::new(),
    });
    match proto {
        Some(proto) => Ok(realm.new_platform_object_with_proto(proto, data)),
        None => realm.new_platform_object("URLSearchParams", data),
    }
}

// ----------------------------------------------------------------------
// URL
// ----------------------------------------------------------------------

/// URL Standard "URL parser" of `input` against the optional `base`
/// (itself parsed first), `None` on failure.
fn parse_url(input: &str, base: Option<&str>) -> Option<Url> {
    match base {
        Some(base) => {
            let base = Url::parse(base).ok()?;
            Url::options().base_url(Some(&base)).parse(input).ok()
        }
        None => Url::parse(input).ok(),
    }
}

fn invalid_url(realm: &mut dyn Realm, what: &str) -> Throw {
    let message = format!("Failed to construct 'URL': {what} is not a valid URL.");
    realm.new_error(ErrorKind::TypeError, &message)
}

/// The `url` and optional `base` arguments of the constructor and of the
/// static `parse` and `canParse`, in IDL order.
fn url_arguments(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    operation: &str,
) -> Result<(String, Option<String>), Throw> {
    require_args(realm, args, 1, operation)?;
    let input = dom_string(realm, args.arg(0))?;
    let base = match args.arg(1) {
        Value::Undefined => None,
        v => Some(dom_string(realm, v)?),
    };
    Ok((input, base))
}

fn new_url(realm: &mut dyn Realm, proto: Option<&Object>, url: Url) -> Result<Object, Throw> {
    let data = Rc::new(UrlData::new(url));
    match proto {
        Some(proto) => Ok(realm.new_platform_object_with_proto(proto, data)),
        None => realm.new_platform_object("URL", data),
    }
}

/// `new URL(url, base)`.
fn construct_url(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (input, base) = url_arguments(realm, args, "URL constructor")?;
    let Some(url) = parse_url(&input, base.as_deref()) else {
        let what = format!("'{input}'");
        return Err(invalid_url(realm, &what));
    };
    let proto = prototype_from(realm, args, "URL")?;
    Ok(new_url(realm, proto.as_ref(), url)?.into())
}

/// `URL.parse(url, base)`: null instead of a TypeError.
fn static_parse(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (input, base) = url_arguments(realm, args, "URL.parse")?;
    match parse_url(&input, base.as_deref()) {
        Some(url) => Ok(new_url(realm, None, url)?.into()),
        None => Ok(Value::Null),
    }
}

/// `URL.canParse(url, base)`.
fn static_can_parse(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let (input, base) = url_arguments(realm, args, "URL.canParse")?;
    Ok(parse_url(&input, base.as_deref()).is_some().into())
}

fn href_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<UrlData>(realm, args)?;
    Ok(data.with(|url| url.to_string()).into())
}

/// The `href` setter: TypeError for a string that does not parse.
fn href_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<UrlData>(realm, args)?;
    require_args(realm, args, 1, "href setter")?;
    let value = dom_string(realm, args.arg(0))?;
    let Some(url) = parse_url(&value, None) else {
        let what = format!("'{value}'");
        return Err(invalid_url(realm, &what));
    };
    *data.url.borrow_mut() = url;
    data.reparse_query();
    Ok(Value::Undefined)
}

macro_rules! component_accessors {
    ($($get:ident, $set:ident, $component:ident;)*) => {$(
        fn $get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            let data = this_data::<UrlData>(realm, args)?;
            Ok(data
                .with(|url| component_of(Some(url), Component::$component))
                .into())
        }
        fn $set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            set_component(realm, args, Component::$component)
        }
    )*};
}

component_accessors! {
    protocol_get, protocol_set, Protocol;
    username_get, username_set, Username;
    password_get, password_set, Password;
    host_get, host_set, Host;
    hostname_get, hostname_set, Hostname;
    port_get, port_set, Port;
    pathname_get, pathname_set, Pathname;
    search_get, search_set, Search;
    hash_get, hash_set, Hash;
}

fn origin_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<UrlData>(realm, args)?;
    Ok(data
        .with(|url| component_of(Some(url), Component::Origin))
        .into())
}

/// A component setter: the URL Standard's setter steps; `search` also
/// replaces the query object's list.
fn set_component(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    component: Component,
) -> Result<Value, Throw> {
    let data = this_data::<UrlData>(realm, args)?;
    require_args(realm, args, 1, "setter")?;
    let value = dom_string(realm, args.arg(0))?;
    data.flush();
    let applied = apply_component(&mut data.url.borrow_mut(), component, &value);
    if applied && component == Component::Search {
        data.set_list(parse(value.strip_prefix('?').unwrap_or(&value)));
    }
    Ok(Value::Undefined)
}

/// `searchParams`: the URL's query object, the same object every time.
fn search_params_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<UrlData>(realm, args)?;
    if let Some((object, _)) = &*data.query.borrow() {
        return Ok(object.clone().into());
    }
    let list = match data.pending_list.borrow_mut().take() {
        Some(list) => list,
        None => parse(data.url.borrow().query().unwrap_or("")),
    };
    let params = Rc::new(ParamsData {
        list: RefCell::new(list),
        url: Rc::downgrade(&data),
    });
    let object = realm.new_platform_object("URLSearchParams", Rc::clone(&params) as HostData)?;
    *data.query.borrow_mut() = Some((object.clone(), params));
    Ok(object.into())
}

/// `toString()` and `toJSON()`: the `href`.
fn to_string(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    href_get(realm, args)
}

macro_rules! attribute {
    ($name:literal, $get:ident) => {
        AttributeDef {
            name: $name,
            get: $get,
            set: None,
        }
    };
    ($name:literal, $get:ident, $set:ident) => {
        AttributeDef {
            name: $name,
            get: $get,
            set: Some($set),
        }
    };
}

const URL_INTERFACE: InterfaceDef = InterfaceDef {
    name: "URL",
    parent: None,
    constructor: Some(construct_url),
    constructor_length: 1,
    methods: &[
        MethodDef {
            name: "toJSON",
            length: 0,
            f: to_string,
        },
        MethodDef {
            name: "toString",
            length: 0,
            f: to_string,
        },
    ],
    attributes: &[
        attribute!("href", href_get, href_set),
        attribute!("origin", origin_get),
        attribute!("protocol", protocol_get, protocol_set),
        attribute!("username", username_get, username_set),
        attribute!("password", password_get, password_set),
        attribute!("host", host_get, host_set),
        attribute!("hostname", hostname_get, hostname_set),
        attribute!("port", port_get, port_set),
        attribute!("pathname", pathname_get, pathname_set),
        attribute!("search", search_get, search_set),
        attribute!("searchParams", search_params_get),
        attribute!("hash", hash_get, hash_set),
    ],
    constants: &[] as &[ConstantDef],
    static_methods: &[
        MethodDef {
            name: "canParse",
            length: 1,
            f: static_can_parse,
        },
        MethodDef {
            name: "parse",
            length: 1,
            f: static_parse,
        },
    ],
    global: true,
};

// ----------------------------------------------------------------------
// URLSearchParams
// ----------------------------------------------------------------------

/// `sequence<sequence<USVString>>` (a pair of any other length is a
/// TypeError) or `record<USVString, USVString>`, per the init union's
/// conversion (WebIDL §3.2.30): an object with an `@@iterator` method is a
/// sequence, any other object a record.
fn init_from_object(realm: &mut dyn Realm, init: &Value) -> Result<Vec<(String, String)>, Throw> {
    let Value::Object(object) = init else {
        return Ok(Vec::new());
    };
    if iterator_method(realm, init)?.is_some() {
        let items = realm.iterate(init, MAX_INIT_PAIRS)?;
        let mut list = Vec::with_capacity(items.len());
        for item in &items {
            let mut pair = Vec::with_capacity(2);
            if !matches!(item, Value::Object(_)) {
                return Err(realm.new_error(
                    ErrorKind::TypeError,
                    "Failed to construct 'URLSearchParams': \
                     The provided value cannot be converted to a sequence.",
                ));
            }
            for part in realm.iterate(item, MAX_PAIR_ITEMS)? {
                pair.push(dom_string(realm, &part)?);
            }
            let (Some(value), Some(name), true) = (pair.pop(), pair.pop(), pair.is_empty()) else {
                return Err(realm.new_error(
                    ErrorKind::TypeError,
                    "Failed to construct 'URLSearchParams': \
                     Each query pair must be an iterable [name, value] tuple.",
                ));
            };
            list.push((name, value));
        }
        return Ok(list);
    }
    let keys = realm.own_keys(object)?;
    if keys.len() > MAX_INIT_PAIRS {
        return Err(realm.new_error(ErrorKind::RangeError, "Too many properties."));
    }
    // WebIDL §3.2.20 record conversion: before each [[Get]], the key must
    // still be an own enumerable property (a getter may have removed or
    // hidden it). A proxy's keys cannot be checked without running traps.
    let proxy = realm.is_proxy(object);
    let mut list = Vec::with_capacity(keys.len());
    for key in keys {
        if !proxy {
            let enumerable = match realm.own_property(object, &key)? {
                Some(OwnProperty::Data { enumerable, .. })
                | Some(OwnProperty::Accessor { enumerable, .. }) => enumerable,
                None => false,
            };
            if !enumerable {
                continue;
            }
        }
        let value = realm.get(object, &key)?;
        list.push((key, dom_string(realm, &value)?));
    }
    // Symbol keys follow the string keys; converting one to a USVString
    // throws.
    if has_enumerable_symbol(realm, object)? {
        return Err(realm.new_error(
            ErrorKind::TypeError,
            "Failed to construct 'URLSearchParams': \
             A Symbol cannot be converted to a string.",
        ));
    }
    Ok(list)
}

/// `new URLSearchParams(init)` (URL Standard §6.2).
fn construct_params(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let list = match args.arg(0) {
        Value::Undefined => Vec::new(),
        init @ Value::Object(_) => init_from_object(realm, init)?,
        other => {
            let text = dom_string(realm, other)?;
            parse(text.strip_prefix('?').unwrap_or(&text))
        }
    };
    let proto = prototype_from(realm, args, "URLSearchParams")?;
    Ok(new_search_params(realm, proto.as_ref(), list)?.into())
}

/// The optional `value` argument of `delete()` and `has()`.
fn optional_value(realm: &mut dyn Realm, v: &Value) -> Result<Option<String>, Throw> {
    match v {
        Value::Undefined => Ok(None),
        v => dom_string(realm, v).map(Some),
    }
}

fn params_append(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let params = this_data::<ParamsData>(realm, args)?;
    require_args(realm, args, 2, "append")?;
    let name = dom_string(realm, args.arg(0))?;
    let value = dom_string(realm, args.arg(1))?;
    params.list.borrow_mut().push((name, value));
    params.updated();
    Ok(Value::Undefined)
}

fn params_delete(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let params = this_data::<ParamsData>(realm, args)?;
    require_args(realm, args, 1, "delete")?;
    let name = dom_string(realm, args.arg(0))?;
    let value = optional_value(realm, args.arg(1))?;
    params
        .list
        .borrow_mut()
        .retain(|(n, v)| !(*n == name && value.as_ref().is_none_or(|value| value == v)));
    params.updated();
    Ok(Value::Undefined)
}

fn params_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let params = this_data::<ParamsData>(realm, args)?;
    require_args(realm, args, 1, "get")?;
    let name = dom_string(realm, args.arg(0))?;
    let found = params
        .list
        .borrow()
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, v)| v.clone());
    Ok(found.into())
}

fn params_get_all(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let params = this_data::<ParamsData>(realm, args)?;
    require_args(realm, args, 1, "getAll")?;
    let name = dom_string(realm, args.arg(0))?;
    let values: Vec<Value> = params
        .list
        .borrow()
        .iter()
        .filter(|(n, _)| *n == name)
        .map(|(_, v)| Value::String(v.clone()))
        .collect();
    Ok(realm.new_array(values).into())
}

fn params_has(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let params = this_data::<ParamsData>(realm, args)?;
    require_args(realm, args, 1, "has")?;
    let name = dom_string(realm, args.arg(0))?;
    let value = optional_value(realm, args.arg(1))?;
    let found = params
        .list
        .borrow()
        .iter()
        .any(|(n, v)| *n == name && value.as_ref().is_none_or(|value| value == v));
    Ok(found.into())
}

/// `set()`: the first pair named `name` gets `value` and the others go;
/// without one, the pair is appended.
fn params_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let params = this_data::<ParamsData>(realm, args)?;
    require_args(realm, args, 2, "set")?;
    let name = dom_string(realm, args.arg(0))?;
    let value = dom_string(realm, args.arg(1))?;
    {
        let mut list = params.list.borrow_mut();
        match list.iter().position(|(n, _)| *n == name) {
            Some(first) => {
                list[first].1 = value;
                let mut index = 0;
                list.retain(|(n, _)| {
                    index += 1;
                    index - 1 == first || *n != name
                });
            }
            None => list.push((name, value)),
        }
    }
    params.updated();
    Ok(Value::Undefined)
}

/// `sort()`: stable, by name's UTF-16 code units.
fn params_sort(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let params = this_data::<ParamsData>(realm, args)?;
    params
        .list
        .borrow_mut()
        .sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
    params.updated();
    Ok(Value::Undefined)
}

fn params_size(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let params = this_data::<ParamsData>(realm, args)?;
    let size = params.list.borrow().len();
    Ok(Value::Number(size as f64))
}

fn params_to_string(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let params = this_data::<ParamsData>(realm, args)?;
    let text = serialize(&params.list.borrow());
    Ok(text.into())
}

const PARAMS_INTERFACE: InterfaceDef = InterfaceDef {
    name: "URLSearchParams",
    parent: None,
    constructor: Some(construct_params),
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "append",
            length: 2,
            f: params_append,
        },
        MethodDef {
            name: "delete",
            length: 1,
            f: params_delete,
        },
        MethodDef {
            name: "get",
            length: 1,
            f: params_get,
        },
        MethodDef {
            name: "getAll",
            length: 1,
            f: params_get_all,
        },
        MethodDef {
            name: "has",
            length: 1,
            f: params_has,
        },
        MethodDef {
            name: "set",
            length: 2,
            f: params_set,
        },
        MethodDef {
            name: "sort",
            length: 0,
            f: params_sort,
        },
        MethodDef {
            name: "toString",
            length: 0,
            f: params_to_string,
        },
    ],
    attributes: &[attribute!("size", params_size)],
    constants: &[],
    static_methods: &[],
    global: true,
};

static PARAMS_ITERABLE: PairIterable = PairIterable {
    interface: "URLSearchParams",
    iterator_tag: "URLSearchParams Iterator",
    implements: |data: &HostData| data.is::<ParamsData>(),
    pair: |_, data, index| {
        let pair = data
            .downcast_ref::<ParamsData>()
            .and_then(|params| params.list.borrow().get(index).cloned());
        Ok(pair.map(|(name, value)| (Value::String(name), Value::String(value))))
    },
};

/// Define `URL` and `URLSearchParams`.
pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&URL_INTERFACE)?;
    realm.define_interface(&PARAMS_INTERFACE)?;
    define_pair_iterable(realm, &PARAMS_ITERABLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializer_and_parser_round_trip() {
        let list = parse("a=1&b=x+y%26&&c&=d&a=%E2%82%AC");
        assert_eq!(
            list,
            [
                ("a", "1"),
                ("b", "x y&"),
                ("c", ""),
                ("", "d"),
                ("a", "\u{20ac}")
            ]
            .map(|(n, v)| (n.to_string(), v.to_string()))
        );
        assert_eq!(serialize(&list), "a=1&b=x+y%26&c=&=d&a=%E2%82%AC");
        assert_eq!(serialize(&[]), "");
    }

    #[test]
    fn urls_parse_against_bases() {
        assert_eq!(
            parse_url("../x?y#z", Some("https://a.test/b/c/d")).map(|u| u.to_string()),
            Some("https://a.test/b/x?y#z".to_string())
        );
        assert!(parse_url("/x", None).is_none());
        assert!(parse_url("/x", Some("not a url")).is_none());
        assert!(parse_url("https://exa mple.test/", None).is_none());
    }
}
