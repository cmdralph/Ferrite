//! Header lists, header guards and the `Headers` interface (Fetch §2.2.2
//! "headers", §5.2 "Headers class").
//!
//! Names and values are ByteStrings: a value is a `String` whose
//! characters are the header's bytes (U+0000..=U+00FF), so
//! [`super::latin1_bytes`] gives the bytes to send and [`super::latin1`]
//! reads received ones. Names are stored lowercase.
//!
//! A list holds at most [`MAX_HEADERS`] entries (a page-controlled size;
//! beyond it `append` throws a `TypeError`). The cap is far below what
//! [`HeaderMap`] can hold (24,576 names) so that the headers the network
//! layer adds, and the combining of equal names, always fit.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::rc::Rc;

use ferrite_net::{HeaderMap, HeaderName, HeaderValue};
use ferrite_script::{
    CallArgs, ErrorKind, HostData, InterfaceDef, MethodDef, Object, Realm, Throw, Value,
};

use super::super::iterable::{PairIterable, define_pair_iterable};
use super::super::webidl::{
    RecordErrors, dom_string, record, require_args, script_string, sequence, this_data,
};
use super::{is_iterable, latin1, latin1_bytes, new_object, type_error};

/// Most entries in one header list. [`HeaderMap`] panics beyond 24,576
/// distinct names and `ferrite-net` adds about twenty of its own, so this
/// stays well below that.
pub(crate) const MAX_HEADERS: usize = 4096;

/// Fetch §2.2.2 "guard".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Guard {
    Immutable,
    Request,
    RequestNoCors,
    Response,
    None,
}

/// Fetch §2.2.2 "header list": name/value pairs in order, duplicates kept.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HeaderList {
    /// Lowercase name, value.
    entries: Vec<(String, String)>,
}

impl HeaderList {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The list of a network response's headers (already filtered by
    /// [`ferrite_net::ResponseHead::visible_headers`]).
    pub(crate) fn from_net(headers: &HeaderMap) -> Self {
        Self {
            entries: headers
                .iter()
                .take(MAX_HEADERS)
                .map(|(name, value)| (name.as_str().to_owned(), latin1(value.as_bytes())))
                .collect(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Fetch "append".
    pub(crate) fn append(&mut self, name: &str, value: &str) {
        self.entries
            .push((name.to_ascii_lowercase(), value.to_owned()));
    }

    /// Fetch "combine": add `value` to the first header named `name`
    /// after ", ", or append it.
    pub(crate) fn combine(&mut self, name: &str, value: &str) {
        let name = name.to_ascii_lowercase();
        match self.entries.iter_mut().find(|(n, _)| *n == name) {
            Some((_, existing)) => {
                existing.push_str(", ");
                existing.push_str(value);
            }
            None => self.entries.push((name, value.to_owned())),
        }
    }

    /// The bytes of the first header named `name`, which "combine" extends.
    pub(crate) fn value_len(&self, name: &str) -> usize {
        self.entries
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map_or(0, |(_, value)| value.len())
    }

    /// Fetch "set": the first header named `name` gets `value`, the others
    /// go; appended if there is none.
    pub(crate) fn set(&mut self, name: &str, value: &str) {
        let name = name.to_ascii_lowercase();
        let mut found = false;
        self.entries.retain_mut(|(n, v)| {
            if *n != name {
                return true;
            }
            if found {
                return false;
            }
            found = true;
            *v = value.to_owned();
            true
        });
        if !found {
            self.entries.push((name, value.to_owned()));
        }
    }

    /// Fetch "delete".
    pub(crate) fn remove(&mut self, name: &str) {
        let name = name.to_ascii_lowercase();
        self.entries.retain(|(n, _)| *n != name);
    }

    /// Fetch "contains".
    pub(crate) fn contains(&self, name: &str) -> bool {
        let name = name.to_ascii_lowercase();
        self.entries.iter().any(|(n, _)| *n == name)
    }

    /// Fetch "get": the values of `name` joined by ", ".
    pub(crate) fn get(&self, name: &str) -> Option<String> {
        let name = name.to_ascii_lowercase();
        let mut values = self.entries.iter().filter(|(n, _)| *n == name);
        let mut combined = values.next()?.1.clone();
        for (_, value) in values {
            combined.push_str(", ");
            combined.push_str(value);
        }
        Some(combined)
    }

    /// Fetch "get, decode, and split" for list-valued headers is not
    /// needed; `Headers.getSetCookie()`: the values of every `Set-Cookie`.
    pub(crate) fn set_cookies(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|(n, _)| n == "set-cookie")
            .map(|(_, v)| v.clone())
            .collect()
    }

    /// Fetch "sort and combine": sorted by name, the values of one name
    /// combined with ", " except `set-cookie`, whose entries stay apart.
    pub(crate) fn sorted_combined(&self) -> Vec<(String, String)> {
        let mut sorted: Vec<&(String, String)> = self.entries.iter().collect();
        sorted.sort_by(|a, b| a.0.cmp(&b.0));
        let mut out: Vec<(String, String)> = Vec::with_capacity(sorted.len());
        for (name, value) in sorted {
            match out.last_mut() {
                Some((last, combined)) if last == name && name != "set-cookie" => {
                    combined.push_str(", ");
                    combined.push_str(value);
                }
                _ => out.push((name.clone(), value.clone())),
            }
        }
        out
    }

    /// The headers to send: one entry per name, values combined, in order
    /// of first appearance; `set-cookie` is never sent. Entries that are
    /// not valid HTTP header fields are dropped.
    pub(crate) fn to_net(&self) -> HeaderMap {
        let mut combined: Vec<(&str, String)> = Vec::new();
        let mut index: HashMap<&str, usize> = HashMap::new();
        for (name, value) in &self.entries {
            match index.entry(name.as_str()) {
                Entry::Occupied(slot) => {
                    let existing = &mut combined[*slot.get()].1;
                    existing.push_str(", ");
                    existing.push_str(value);
                }
                Entry::Vacant(slot) => {
                    slot.insert(combined.len());
                    combined.push((name, value.clone()));
                }
            }
        }
        let mut map = HeaderMap::new();
        for (name, value) in combined {
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_bytes(&latin1_bytes(&value)),
            ) && map.try_append(name, value).is_err()
            {
                break;
            }
        }
        map
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().map(|(n, v)| (n.as_str(), v.as_str()))
    }
}

// ----- the algorithms -----

/// Fetch §2.2.2 "header name": an HTTP token.
pub(crate) fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Fetch "normalize" a header value: leading and trailing HTTP whitespace
/// bytes removed.
pub(crate) fn normalize_value(value: &str) -> &str {
    value.trim_matches(|c: char| matches!(c, '\t' | '\n' | '\r' | ' '))
}

/// Fetch §2.2.2 "header value": no NUL, LF or CR (and no leading or
/// trailing whitespace).
pub(crate) fn is_value(value: &str) -> bool {
    !value.contains(['\0', '\n', '\r'])
        && !value.starts_with([' ', '\t'])
        && !value.ends_with([' ', '\t'])
}

/// Fetch §2.2.1 "forbidden method".
pub(crate) fn is_forbidden_method(method: &str) -> bool {
    ["CONNECT", "TRACE", "TRACK"]
        .iter()
        .any(|m| m.eq_ignore_ascii_case(method))
}

/// Fetch §2.2.2 "forbidden request-header".
pub(crate) fn is_forbidden_request_header(name: &str, value: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if matches!(
        name.as_str(),
        "accept-charset"
            | "accept-encoding"
            | "access-control-request-headers"
            | "access-control-request-method"
            | "connection"
            | "content-length"
            | "cookie"
            | "cookie2"
            | "date"
            | "dnt"
            | "expect"
            | "host"
            | "keep-alive"
            | "origin"
            | "referer"
            | "set-cookie"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "via"
    ) || name.starts_with("proxy-")
        || name.starts_with("sec-")
    {
        return true;
    }
    matches!(
        name.as_str(),
        "x-http-method" | "x-http-method-override" | "x-method-override"
    ) && value
        .split(',')
        .any(|m| is_forbidden_method(normalize_value(m)))
}

/// Fetch §2.2.2 "forbidden response-header name".
pub(crate) fn is_forbidden_response_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "set-cookie" | "set-cookie2"
    )
}

/// Fetch §2.2.2 "CORS-unsafe request-header byte".
fn is_cors_unsafe_byte(c: char) -> bool {
    let b = c as u32;
    (b < 0x20 && b != 0x09)
        || matches!(
            c,
            '"' | '(' | ')' | ':' | '<' | '>' | '?' | '@' | '[' | '\\' | ']' | '{' | '}' | '\u{7f}'
        )
}

/// Fetch §2.2.2 "no-CORS-safelisted request-header name".
fn is_no_cors_safelisted_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "accept" | "accept-language" | "content-language" | "content-type"
    )
}

/// Fetch §2.2.2 "CORS-safelisted request-header" with the no-CORS
/// restriction on `range` ("simple range header value").
pub(crate) fn is_no_cors_safelisted_request_header(name: &str, value: &str) -> bool {
    if !is_no_cors_safelisted_name(name) || value.len() > 128 {
        return false;
    }
    match name.to_ascii_lowercase().as_str() {
        "accept" => !value.chars().any(is_cors_unsafe_byte),
        "accept-language" | "content-language" => value.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, ' ' | '*' | ',' | '-' | '.' | ';' | '=')
        }),
        _ => {
            // content-type: no unsafe byte, and an essence of a form or
            // plain text type.
            if value.chars().any(is_cors_unsafe_byte) {
                return false;
            }
            let essence = value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            matches!(
                essence.as_str(),
                "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
            )
        }
    }
}

/// Why a header could not be added (a `TypeError` message).
pub(crate) type Rejection = &'static str;

/// Fetch "append a header" to `list` under `guard` (§5.2 `append()`
/// steps): `Err` for what makes `Headers.append` throw; `Ok` also when
/// the guard silently ignores the header.
pub(crate) fn append_guarded(
    list: &mut HeaderList,
    guard: Guard,
    name: &str,
    value: &str,
) -> Result<(), Rejection> {
    let value = normalize_value(value);
    if !is_name(name) {
        return Err("Invalid header name.");
    }
    if !is_value(value) {
        return Err("Invalid header value.");
    }
    if guard == Guard::Immutable {
        return Err("Headers are immutable.");
    }
    if guard == Guard::Request && is_forbidden_request_header(name, value) {
        return Ok(());
    }
    if guard == Guard::RequestNoCors {
        let temporary = match list.get(name) {
            Some(existing) => format!("{existing}, {value}"),
            None => value.to_owned(),
        };
        if !is_no_cors_safelisted_request_header(name, &temporary) {
            return Ok(());
        }
    }
    if guard == Guard::Response && is_forbidden_response_header(name) {
        return Ok(());
    }
    if list.len() >= MAX_HEADERS {
        return Err("Too many headers.");
    }
    list.append(name, value);
    Ok(())
}

/// Fetch §5.2 `set()`.
pub(crate) fn set_guarded(
    list: &mut HeaderList,
    guard: Guard,
    name: &str,
    value: &str,
) -> Result<(), Rejection> {
    let value = normalize_value(value);
    if !is_name(name) {
        return Err("Invalid header name.");
    }
    if !is_value(value) {
        return Err("Invalid header value.");
    }
    if guard == Guard::Immutable {
        return Err("Headers are immutable.");
    }
    if guard == Guard::Request && is_forbidden_request_header(name, value) {
        return Ok(());
    }
    if guard == Guard::RequestNoCors && !is_no_cors_safelisted_request_header(name, value) {
        return Ok(());
    }
    if guard == Guard::Response && is_forbidden_response_header(name) {
        return Ok(());
    }
    if list.len() >= MAX_HEADERS && !list.contains(name) {
        return Err("Too many headers.");
    }
    list.set(name, value);
    Ok(())
}

/// Fetch §5.2 `delete()`.
pub(crate) fn delete_guarded(
    list: &mut HeaderList,
    guard: Guard,
    name: &str,
) -> Result<(), Rejection> {
    if !is_name(name) {
        return Err("Invalid header name.");
    }
    if guard == Guard::Immutable {
        return Err("Headers are immutable.");
    }
    if guard == Guard::Request && is_forbidden_request_header(name, "") {
        return Ok(());
    }
    if guard == Guard::RequestNoCors && !is_no_cors_safelisted_name(name) {
        return Ok(());
    }
    if guard == Guard::Response && is_forbidden_response_header(name) {
        return Ok(());
    }
    list.remove(name);
    Ok(())
}

// ----- the interface -----

/// The sorted and combined entries of a list, shared by iterators.
type SortedPairs = Rc<Vec<(String, String)>>;

/// The host data of a `Headers` object: its list and guard.
pub(crate) struct HeadersData {
    list: RefCell<HeaderList>,
    guard: Cell<Guard>,
    /// `list`'s sorted and combined entries (what iteration shows),
    /// dropped when the list changes, so iterating costs one sort.
    sorted: RefCell<Option<SortedPairs>>,
}

impl HeadersData {
    pub(crate) fn new(list: HeaderList, guard: Guard) -> Self {
        Self {
            list: RefCell::new(list),
            guard: Cell::new(guard),
            sorted: RefCell::new(None),
        }
    }

    pub(crate) fn guard(&self) -> Guard {
        self.guard.get()
    }

    /// A copy of the list.
    pub(crate) fn snapshot(&self) -> HeaderList {
        self.list.borrow().clone()
    }

    pub(crate) fn get(&self, name: &str) -> Option<String> {
        self.list.borrow().get(name)
    }

    pub(crate) fn contains(&self, name: &str) -> bool {
        self.list.borrow().contains(name)
    }

    fn mutate<R>(&self, f: impl FnOnce(&mut HeaderList, Guard) -> R) -> R {
        let result = f(&mut self.list.borrow_mut(), self.guard.get());
        self.sorted.take();
        result
    }

    /// Fetch `append()` on this list.
    pub(crate) fn append(&self, name: &str, value: &str) -> Result<(), Rejection> {
        self.mutate(|list, guard| append_guarded(list, guard, name, value))
    }

    fn sorted(&self) -> SortedPairs {
        let mut cache = self.sorted.borrow_mut();
        Rc::clone(cache.get_or_insert_with(|| Rc::new(self.list.borrow().sorted_combined())))
    }
}

/// A new `Headers` object with `list` and `guard`.
pub(crate) fn new_headers(
    realm: &mut dyn Realm,
    list: HeaderList,
    guard: Guard,
) -> Result<(Object, Rc<HeadersData>), Throw> {
    let data = Rc::new(HeadersData::new(list, guard));
    let object = realm.new_platform_object("Headers", data.clone())?;
    Ok((object, data))
}

/// A ByteString (WebIDL §3.2.9): TypeError if a character is above U+00FF.
pub(crate) fn byte_string(realm: &mut dyn Realm, value: &Value) -> Result<String, Throw> {
    let text = dom_string(realm, value)?;
    if text.chars().any(|c| c as u32 > 0xFF) {
        return Err(type_error(
            realm,
            "The string contains a character outside of the Latin1 range.",
        ));
    }
    Ok(text)
}

/// Fetch "fill" `headers` with a `HeadersInit` value (§5.2): a sequence of
/// name/value pairs, or a record.
pub(crate) fn fill(
    realm: &mut dyn Realm,
    headers: &HeadersData,
    init: &Value,
) -> Result<(), Throw> {
    let object = match init {
        Value::Undefined => return Ok(()),
        Value::Object(o) => o,
        _ => {
            return Err(type_error(
                realm,
                "The provided value is not of type '(sequence<sequence<ByteString>> or record<ByteString, ByteString>)'.",
            ));
        }
    };
    let mut pairs: Vec<(String, String)> = Vec::new();
    if is_iterable(realm, object)? {
        for entry in sequence(realm, init, MAX_HEADERS)? {
            let items = sequence(realm, &entry, 3)?;
            let [name, value] = items.as_slice() else {
                return Err(type_error(
                    realm,
                    "Each header must be a sequence of a name and a value.",
                ));
            };
            let name = byte_string(realm, name)?;
            let value = byte_string(realm, value)?;
            pairs.push((name, value));
        }
    } else {
        let errors = RecordErrors {
            too_many: (ErrorKind::TypeError, "Too many headers."),
            symbol: "A Symbol cannot be converted to a header name.",
        };
        pairs = record(
            realm,
            object,
            MAX_HEADERS,
            &errors,
            |realm, key| byte_string(realm, &Value::String(key.to_string())),
            byte_string,
        )?;
    }
    for (name, value) in pairs {
        headers
            .append(&name, &value)
            .map_err(|message| type_error(realm, message))?;
    }
    Ok(())
}

fn construct(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = Rc::new(HeadersData::new(HeaderList::new(), Guard::None));
    fill(realm, &data, args.arg(0))?;
    let host_data: HostData = data;
    Ok(Value::Object(new_object(
        realm, args, "Headers", host_data,
    )?))
}

fn append(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let headers = this_data::<HeadersData>(realm, args)?;
    require_args(realm, args, 2, "append")?;
    let name = byte_string(realm, args.arg(0))?;
    let value = byte_string(realm, args.arg(1))?;
    headers
        .append(&name, &value)
        .map_err(|message| type_error(realm, message))?;
    Ok(Value::Undefined)
}

fn delete(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let headers = this_data::<HeadersData>(realm, args)?;
    require_args(realm, args, 1, "delete")?;
    let name = byte_string(realm, args.arg(0))?;
    headers
        .mutate(|list, guard| delete_guarded(list, guard, &name))
        .map_err(|message| type_error(realm, message))?;
    Ok(Value::Undefined)
}

fn get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let headers = this_data::<HeadersData>(realm, args)?;
    require_args(realm, args, 1, "get")?;
    let name = byte_string(realm, args.arg(0))?;
    if !is_name(&name) {
        return Err(type_error(realm, "Invalid header name."));
    }
    Ok(headers.get(&name).into())
}

fn get_set_cookie(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let headers = this_data::<HeadersData>(realm, args)?;
    let values = headers
        .list
        .borrow()
        .set_cookies()
        .into_iter()
        .map(Value::String)
        .collect();
    Ok(Value::Object(realm.new_array(values)))
}

fn has(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let headers = this_data::<HeadersData>(realm, args)?;
    require_args(realm, args, 1, "has")?;
    let name = byte_string(realm, args.arg(0))?;
    if !is_name(&name) {
        return Err(type_error(realm, "Invalid header name."));
    }
    Ok(Value::Bool(headers.contains(&name)))
}

fn set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let headers = this_data::<HeadersData>(realm, args)?;
    require_args(realm, args, 2, "set")?;
    let name = byte_string(realm, args.arg(0))?;
    let value = byte_string(realm, args.arg(1))?;
    headers
        .mutate(|list, guard| set_guarded(list, guard, &name, &value))
        .map_err(|message| type_error(realm, message))?;
    Ok(Value::Undefined)
}

/// Fetch §5.2 `Headers`.
const HEADERS: InterfaceDef = InterfaceDef {
    name: "Headers",
    parent: None,
    constructor: Some(construct),
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "append",
            length: 2,
            f: append,
        },
        MethodDef {
            name: "delete",
            length: 1,
            f: delete,
        },
        MethodDef {
            name: "get",
            length: 1,
            f: get,
        },
        MethodDef {
            name: "getSetCookie",
            length: 0,
            f: get_set_cookie,
        },
        MethodDef {
            name: "has",
            length: 1,
            f: has,
        },
        MethodDef {
            name: "set",
            length: 2,
            f: set,
        },
    ],
    attributes: &[],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// `Headers`' `iterable<ByteString, ByteString>`: the sorted and combined
/// list.
static ITERABLE: PairIterable = PairIterable {
    interface: "Headers",
    iterator_tag: "Headers Iterator",
    implements: |data| data.is::<HeadersData>(),
    pair: |realm, data, index| {
        let Some(headers) = data.downcast_ref::<HeadersData>() else {
            return Ok(None);
        };
        let sorted = headers.sorted();
        let Some((name, value)) = sorted.get(index) else {
            return Ok(None);
        };
        // Combined values can be longer than any that script has passed.
        let value = script_string(realm, value.as_str())?;
        Ok(Some((name.as_str().into(), value)))
    },
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&HEADERS)?;
    define_pair_iterable(realm, &ITERABLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(entries: &[(&str, &str)]) -> HeaderList {
        let mut l = HeaderList::new();
        for (n, v) in entries {
            l.append(n, v);
        }
        l
    }

    #[test]
    fn names_are_tokens_and_values_have_no_line_breaks() {
        assert!(is_name("Content-Type"));
        assert!(is_name("x_y.z~"));
        assert!(!is_name(""));
        assert!(!is_name("a b"));
        assert!(!is_name("a:b"));
        assert!(!is_name("caf\u{e9}"));
        assert!(is_value("text/html; charset=utf-8"));
        assert!(is_value("caf\u{e9}"));
        assert!(!is_value("a\nb"));
        assert!(!is_value("a\0b"));
        assert!(!is_value(" a"));
        assert_eq!(normalize_value(" \t a b \r\n"), "a b");
    }

    #[test]
    fn get_combines_and_set_replaces_the_first() {
        let mut l = list(&[("A", "1"), ("b", "x"), ("a", "2")]);
        assert_eq!(l.get("a").as_deref(), Some("1, 2"));
        assert_eq!(l.get("missing"), None);
        l.set("A", "3");
        assert_eq!(l.get("a").as_deref(), Some("3"));
        assert_eq!(l.iter().collect::<Vec<_>>(), [("a", "3"), ("b", "x")]);
        l.remove("a");
        assert!(!l.contains("a"));
    }

    #[test]
    fn combine_appends_to_the_first_match() {
        let mut l = list(&[("a", "1")]);
        l.combine("A", "2");
        l.combine("b", "3");
        assert_eq!(l.iter().collect::<Vec<_>>(), [("a", "1, 2"), ("b", "3")]);
    }

    #[test]
    fn iteration_is_sorted_with_set_cookie_apart() {
        let l = list(&[
            ("b", "2"),
            ("Set-Cookie", "x=1"),
            ("a", "1"),
            ("B", "3"),
            ("set-cookie", "y=2"),
        ]);
        assert_eq!(
            l.sorted_combined(),
            [
                ("a".into(), "1".into()),
                ("b".into(), "2, 3".into()),
                ("set-cookie".into(), "x=1".into()),
                ("set-cookie".into(), "y=2".into()),
            ]
        );
        assert_eq!(l.set_cookies(), ["x=1", "y=2"]);
    }

    #[test]
    fn forbidden_request_headers() {
        for name in [
            "Accept-Encoding",
            "Cookie",
            "Host",
            "Proxy-Authorization",
            "Sec-Fetch-Mode",
            "sec-x",
            "Content-Length",
            "Origin",
            "Referer",
            "Transfer-Encoding",
        ] {
            assert!(is_forbidden_request_header(name, "x"), "{name}");
        }
        assert!(!is_forbidden_request_header("X-Custom", "x"));
        assert!(!is_forbidden_request_header("Authorization", "x"));
        assert!(is_forbidden_request_header(
            "X-HTTP-Method-Override",
            "trace"
        ));
        assert!(is_forbidden_request_header("x-http-method", "GET, CONNECT"));
        assert!(!is_forbidden_request_header(
            "x-http-method-override",
            "PUT"
        ));
        assert!(is_forbidden_response_header("Set-Cookie"));
        assert!(!is_forbidden_response_header("Content-Type"));
    }

    #[test]
    fn the_request_guard_ignores_forbidden_names_silently() {
        let mut l = HeaderList::new();
        assert_eq!(
            append_guarded(&mut l, Guard::Request, "Cookie", "a=b"),
            Ok(())
        );
        assert_eq!(l.len(), 0);
        assert_eq!(append_guarded(&mut l, Guard::Request, "X-A", "1"), Ok(()));
        assert_eq!(l.len(), 1);
        assert_eq!(set_guarded(&mut l, Guard::Request, "Host", "x"), Ok(()));
        assert_eq!(delete_guarded(&mut l, Guard::Request, "Host"), Ok(()));
        assert_eq!(l.len(), 1);
    }

    #[test]
    fn the_no_cors_guard_keeps_safelisted_headers_only() {
        let g = Guard::RequestNoCors;
        let mut l = HeaderList::new();
        assert_eq!(append_guarded(&mut l, g, "X-A", "1"), Ok(()));
        assert_eq!(append_guarded(&mut l, g, "Accept", "text/html"), Ok(()));
        assert_eq!(
            append_guarded(&mut l, g, "Content-Type", "application/json"),
            Ok(())
        );
        assert_eq!(
            append_guarded(&mut l, g, "Content-Type", "text/plain"),
            Ok(())
        );
        assert_eq!(
            append_guarded(&mut l, g, "Accept-Language", "en-US,en;q=0.5"),
            Ok(())
        );
        assert_eq!(append_guarded(&mut l, g, "Accept", "a(b"), Ok(()));
        assert_eq!(
            l.iter().collect::<Vec<_>>(),
            [
                ("accept", "text/html"),
                ("content-type", "text/plain"),
                ("accept-language", "en-US,en;q=0.5")
            ]
        );
        assert_eq!(delete_guarded(&mut l, g, "X-A"), Ok(()));
        assert_eq!(delete_guarded(&mut l, g, "accept"), Ok(()));
        assert!(!l.contains("accept"));
    }

    #[test]
    fn immutable_and_response_guards() {
        let mut l = list(&[("a", "1")]);
        assert!(append_guarded(&mut l, Guard::Immutable, "b", "1").is_err());
        assert!(set_guarded(&mut l, Guard::Immutable, "a", "2").is_err());
        assert!(delete_guarded(&mut l, Guard::Immutable, "a").is_err());
        assert_eq!(
            append_guarded(&mut l, Guard::Response, "Set-Cookie", "x"),
            Ok(())
        );
        assert!(!l.contains("set-cookie"));
        assert!(append_guarded(&mut l, Guard::None, "bad name", "x").is_err());
        assert!(append_guarded(&mut l, Guard::None, "ok", "a\nb").is_err());
        assert_eq!(append_guarded(&mut l, Guard::None, "ok", "  v  "), Ok(()));
        assert_eq!(l.get("ok").as_deref(), Some("v"));
    }

    #[test]
    fn header_count_is_bounded() {
        let mut l = HeaderList::new();
        for i in 0..MAX_HEADERS {
            l.append(&format!("h{i}"), "v");
        }
        assert!(append_guarded(&mut l, Guard::None, "more", "v").is_err());
        assert!(set_guarded(&mut l, Guard::None, "h5", "w").is_ok());
        assert!(set_guarded(&mut l, Guard::None, "new", "w").is_err());
    }

    #[test]
    fn values_are_latin1_bytes() {
        let mut l = HeaderList::new();
        l.append("x-a", "caf\u{e9}");
        let net = l.to_net();
        assert_eq!(net.get("x-a").map(|v| v.as_bytes()), Some(&b"caf\xe9"[..]));
        let back = HeaderList::from_net(&net);
        assert_eq!(back.get("x-a").as_deref(), Some("caf\u{e9}"));
    }

    #[test]
    fn to_net_combines_names_and_drops_invalid_entries() {
        let l = list(&[("a", "1"), ("b", "x"), ("a", "2"), ("bad name", "v")]);
        let net = l.to_net();
        assert_eq!(net.get("a").map(|v| v.as_bytes()), Some(&b"1, 2"[..]));
        assert_eq!(net.len(), 2);
    }

    #[test]
    fn safelisted_content_types() {
        assert!(is_no_cors_safelisted_request_header(
            "content-type",
            "text/plain;charset=UTF-8"
        ));
        assert!(is_no_cors_safelisted_request_header(
            "Content-Type",
            "multipart/form-data; boundary=x"
        ));
        assert!(!is_no_cors_safelisted_request_header(
            "content-type",
            "application/json"
        ));
        assert!(!is_no_cors_safelisted_request_header(
            "accept",
            &"a".repeat(129)
        ));
        assert!(!is_no_cors_safelisted_request_header("authorization", "x"));
    }

    #[test]
    fn forbidden_methods() {
        assert!(is_forbidden_method("trace"));
        assert!(is_forbidden_method("CONNECT"));
        assert!(is_forbidden_method("Track"));
        assert!(!is_forbidden_method("PATCH"));
    }
}
