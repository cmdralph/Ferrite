//! The Console Standard's "Formatter" (§2.2.1) and a text "Printer"
//! (§2.2.3): JavaScript values rendered the way browsers show them in a
//! text console.
//!
//! - Top-level strings are printed raw; nested ones are quoted (`'x'`).
//! - Numbers as JavaScript prints them, with `-0` kept; BigInts as `12n`;
//!   Symbols as `Symbol(desc)`.
//! - Functions as `ƒ name()`.
//! - Arrays as `[1, 2, 3]` (holes as `empty × n`), objects as
//!   `{a: 1, b: 'x'}`, prefixed with their constructor's name when it is
//!   not `Object` (`Foo {x: 1}`), `Map(n) {k => v}`, `Set(n) {v}`, dates and
//!   regular expressions as their string forms, errors as their message
//!   (and, at the top level, their stack), DOM nodes as markup
//!   (`<div id="x" class="y">`).
//! - Objects nested deeper than [`MAX_DEPTH`] levels collapse to `{…}` /
//!   `Array(n)`; at most [`MAX_ITEMS`] entries of each container are shown;
//!   a value that contains itself prints `[Circular]`.
//!
//! Printing runs no page code (only `%s` converts its argument with
//! `%String%`, as the Formatter requires): properties are read as data
//! ([`Realm::own_property`]), accessors print as `[Getter]`, `[Setter]` or
//! `[Getter/Setter]` without being called, and a proxy prints as
//! `Proxy {…}` without its traps running. A hostile object costs bounded
//! work: at most [`MAX_VALUES`] values are visited and [`MAX_OUTPUT`] bytes
//! produced per message, and only the keys shown are listed
//! ([`Realm::own_keys_bounded`]). An exception from `%s` prints as
//! `[Exception: …]` instead of escaping `console.log`.

use ferrite_dom::NodeData;
use ferrite_dom::names::qualified_name;
use ferrite_script::{Object, OwnProperty, Realm, Throw, Value};

use super::super::dom_exception::DomExceptionData;
use super::super::webidl::data_of;
use super::super::{with_doc, wrap};
use crate::script::error_report;

/// Nesting levels expanded below the top-level value.
pub(crate) const MAX_DEPTH: usize = 2;
/// Entries shown per array, object, map or set.
pub(crate) const MAX_ITEMS: usize = 100;
/// Values visited per message.
pub(crate) const MAX_VALUES: usize = 2000;
/// Bytes per message (longer output ends with `…`).
pub(crate) const MAX_OUTPUT: usize = 32 * 1024;
/// Array indices examined per message (holes included).
const MAX_PROBES: usize = 4 * MAX_VALUES;
/// Prototype chain links followed to classify an object.
const MAX_PROTO_WALK: usize = 32;
/// Attributes shown per element.
const MAX_ATTRIBUTES: usize = 32;
/// Characters shown of an attribute value or a text node's data.
const MAX_NODE_TEXT: usize = 256;
/// Stack trace lines shown for an error or `console.trace()`.
pub(crate) const MAX_STACK_LINES: usize = 50;

/// Built-ins captured when the realm is set up, before page script can
/// replace them, so printing neither depends on nor calls page-modified
/// globals.
#[derive(Default)]
pub(crate) struct Originals {
    string: Option<Object>,
    parse_int: Option<Object>,
    parse_float: Option<Object>,
    object_proto: Option<Object>,
    error_proto: Option<Object>,
    date_proto: Option<Object>,
    date_to_string: Option<Object>,
    regexp_proto: Option<Object>,
    /// `RegExp.prototype`'s `source` getter and flag getters (with their
    /// letters, in `flags` order): they read a regular expression's
    /// internal slots, where its `toString` would read properties.
    regexp_source: Option<Object>,
    regexp_flags: Vec<(char, Object)>,
    map_proto: Option<Object>,
    map_size: Option<Object>,
    map_entries: Option<Object>,
    map_iterator_next: Option<Object>,
    set_proto: Option<Object>,
    set_size: Option<Object>,
    set_values: Option<Object>,
    set_iterator_next: Option<Object>,
}

fn object_of(v: Value) -> Option<Object> {
    match v {
        Value::Object(o) => Some(o),
        _ => None,
    }
}

/// `o[key]` if it is an object.
fn get_object(realm: &mut dyn Realm, o: Option<&Object>, key: &str) -> Option<Object> {
    realm.get(o?, key).ok().and_then(object_of)
}

/// The getter of `proto`'s own accessor `key`, through the original
/// `Object.getOwnPropertyDescriptor`.
fn own_getter(
    realm: &mut dyn Realm,
    gopd: Option<&Object>,
    proto: Option<&Object>,
    key: &str,
) -> Option<Object> {
    let args = [
        Value::Object(proto?.clone()),
        Value::String(key.to_string()),
    ];
    let desc = realm
        .call(&Value::Object(gopd?.clone()), &Value::Undefined, &args)
        .ok()
        .and_then(object_of)?;
    get_object(realm, Some(&desc), "get")
}

/// `%MapIteratorPrototype%.next` (or the Set one): the `next` of an
/// iterator of a fresh collection.
fn iterator_next(
    realm: &mut dyn Realm,
    ctor: Option<&Object>,
    method: Option<&Object>,
) -> Option<Object> {
    let collection = realm.construct(ctor?, &[]).ok()?;
    let iterator = realm
        .call(
            &Value::Object(method?.clone()),
            &Value::Object(collection),
            &[],
        )
        .ok()
        .and_then(object_of)?;
    get_object(realm, Some(&iterator), "next")
}

impl Originals {
    /// Capture the built-ins from a fresh realm's global object. Anything
    /// missing is simply not recognised later.
    pub(crate) fn capture(realm: &mut dyn Realm) -> Self {
        let global = realm.global();
        let g = Some(&global);
        let object_ctor = get_object(realm, g, "Object");
        let gopd = get_object(realm, object_ctor.as_ref(), "getOwnPropertyDescriptor");
        let error = get_object(realm, g, "Error");
        let date = get_object(realm, g, "Date");
        let regexp = get_object(realm, g, "RegExp");
        let map = get_object(realm, g, "Map");
        let set = get_object(realm, g, "Set");
        let object_proto = get_object(realm, object_ctor.as_ref(), "prototype");
        let error_proto = get_object(realm, error.as_ref(), "prototype");
        let date_proto = get_object(realm, date.as_ref(), "prototype");
        let regexp_proto = get_object(realm, regexp.as_ref(), "prototype");
        let map_proto = get_object(realm, map.as_ref(), "prototype");
        let set_proto = get_object(realm, set.as_ref(), "prototype");
        let map_entries = get_object(realm, map_proto.as_ref(), "entries");
        let set_values = get_object(realm, set_proto.as_ref(), "values");
        // ECMA-262 §22.2.6.4 get RegExp.prototype.flags, in its order.
        const FLAGS: [(char, &str); 8] = [
            ('d', "hasIndices"),
            ('g', "global"),
            ('i', "ignoreCase"),
            ('m', "multiline"),
            ('s', "dotAll"),
            ('u', "unicode"),
            ('v', "unicodeSets"),
            ('y', "sticky"),
        ];
        let regexp_flags = FLAGS
            .iter()
            .filter_map(|&(letter, name)| {
                own_getter(realm, gopd.as_ref(), regexp_proto.as_ref(), name)
                    .map(|getter| (letter, getter))
            })
            .collect();
        Self {
            string: get_object(realm, g, "String"),
            parse_int: get_object(realm, g, "parseInt"),
            parse_float: get_object(realm, g, "parseFloat"),
            date_to_string: get_object(realm, date_proto.as_ref(), "toString"),
            regexp_source: own_getter(realm, gopd.as_ref(), regexp_proto.as_ref(), "source"),
            regexp_flags,
            map_size: own_getter(realm, gopd.as_ref(), map_proto.as_ref(), "size"),
            set_size: own_getter(realm, gopd.as_ref(), set_proto.as_ref(), "size"),
            map_iterator_next: iterator_next(realm, map.as_ref(), map_entries.as_ref()),
            set_iterator_next: iterator_next(realm, set.as_ref(), set_values.as_ref()),
            object_proto,
            error_proto,
            date_proto,
            regexp_proto,
            map_proto,
            map_entries,
            set_proto,
            set_values,
        }
    }
}

/// Call a captured built-in (`None` if it was not captured).
fn call(
    realm: &mut dyn Realm,
    f: Option<&Object>,
    this: &Value,
    args: &[Value],
) -> Option<Result<Value, Throw>> {
    Some(realm.call(&Value::Object(f?.clone()), this, args))
}

/// `%String%(v)`: Symbols included (`Symbol(desc)`).
pub(crate) fn string_of(
    realm: &mut dyn Realm,
    originals: &Originals,
    v: &Value,
) -> Result<String, Throw> {
    if let Value::String(s) = v {
        return Ok(s.clone());
    }
    match call(
        realm,
        originals.string.as_ref(),
        &Value::Undefined,
        std::slice::from_ref(v),
    ) {
        Some(result) => match result? {
            Value::String(s) => Ok(s),
            other => realm.to_string(&other),
        },
        None => realm.to_string(v),
    }
}

/// The text of a Symbol or BigInt: `Symbol(desc)` or `12n`.
fn opaque_text(realm: &mut dyn Realm, originals: &Originals, v: &Value) -> String {
    match string_of(realm, originals, v) {
        Ok(s) if s.starts_with("Symbol(") => s,
        Ok(s) => format!("{s}n"),
        Err(_) => "Symbol()".to_string(),
    }
}

/// Whether `v` is a Symbol.
fn is_symbol(realm: &mut dyn Realm, originals: &Originals, v: &Value) -> bool {
    matches!(v, Value::Other(_))
        && string_of(realm, originals, v).is_ok_and(|s| s.starts_with("Symbol("))
}

/// A number as JavaScript prints it, except that `-0` keeps its sign (as
/// consoles show it).
fn number_text(realm: &mut dyn Realm, n: f64) -> String {
    if n == 0.0 && n.is_sign_negative() {
        return "-0".to_string();
    }
    realm
        .to_string(&Value::Number(n))
        .unwrap_or_else(|_| n.to_string())
}

/// `[Exception: TypeError: …]`: what a failed conversion prints as.
fn exception_text(realm: &mut dyn Realm, thrown: &Throw) -> String {
    let report = error_report(realm, thrown);
    format!("[Exception: {}]", report.message)
}

/// How an accessor property prints (its getter is not called).
fn accessor_text(get: bool, set: bool) -> &'static str {
    match (get, set) {
        (true, true) => "[Getter/Setter]",
        (false, true) => "[Setter]",
        _ => "[Getter]",
    }
}

/// The `    at …` lines of a stack trace, at most [`MAX_STACK_LINES`].
pub(crate) fn stack_frames(stack: &str) -> Vec<String> {
    stack
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("at "))
        .take(MAX_STACK_LINES)
        .map(|line| format!("    {line}"))
        .collect()
}

/// Console Standard §2.2.1 "Formatter" and §2.2.3 "Printer" for the
/// arguments of a logging method: the text of one message. If the first
/// argument is a string, its format specifiers are replaced — `%s` with
/// `%String%(arg)`, `%d`/`%i` with `%parseInt%(arg, 10)`, `%f` with
/// `%parseFloat%(arg)` (Symbols give `NaN`), `%o`/`%O` with the printed
/// value, `%c` (CSS) with nothing, `%%` with `%` — consuming the arguments
/// that follow it; specifiers without an argument stay as they are. Every
/// remaining argument is printed after it, separated by spaces.
pub(crate) fn format_message(
    realm: &mut dyn Realm,
    originals: &Originals,
    args: &[Value],
) -> String {
    let mut printer = Printer::new(realm, originals);
    let mut rest = args.iter();
    if let (Some(Value::String(target)), true) = (args.first(), args.len() > 1) {
        rest.next();
        printer.format(target, &mut rest);
    } else if let Some(first) = rest.next() {
        printer.top(first);
    }
    for arg in rest {
        if printer.full() {
            break;
        }
        printer.push(" ");
        printer.top(arg);
    }
    printer.finish()
}

/// One value printed as the top-level value of a message (strings raw).
pub(crate) fn print_value(realm: &mut dyn Realm, originals: &Originals, v: &Value) -> String {
    let mut printer = Printer::new(realm, originals);
    printer.top(v);
    printer.finish()
}

/// Whether `key` prints unquoted as an object key: an identifier or an
/// array index.
fn plain_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first.is_ascii_digit() {
        return key.bytes().all(|b| b.is_ascii_digit()) && (key == "0" || first != '0');
    }
    (first.is_alphabetic() || first == '_' || first == '$')
        && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

/// `s` as a single-quoted JavaScript string literal.
fn quoted(s: &str, out: &mut String) {
    out.push('\'');
    for c in s.chars() {
        match c {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('\'');
}

/// At most `max` characters of `s`, with `…` when cut.
fn ellipsize(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", s.get(..end).unwrap_or_default()),
        None => s.to_string(),
    }
}

/// An attribute value as written in markup (`"` escaped).
fn attribute_text(value: &str) -> String {
    ellipsize(value, MAX_NODE_TEXT).replace('"', "&quot;")
}

/// A DOM node as browsers' consoles print it in text form.
fn node_text(data: &NodeData) -> String {
    match data {
        NodeData::Element(element) => {
            let mut out = format!("<{}", qualified_name(&element.name));
            for attr in element.attrs.iter().take(MAX_ATTRIBUTES) {
                out.push(' ');
                out.push_str(&qualified_name(&attr.name));
                if !attr.value.is_empty() {
                    out.push_str("=\"");
                    out.push_str(&attribute_text(&attr.value));
                    out.push('"');
                }
            }
            if element.attrs.len() > MAX_ATTRIBUTES {
                out.push_str(" …");
            }
            out.push('>');
            out
        }
        NodeData::Text(text) => format!("#text \"{}\"", ellipsize(text, MAX_NODE_TEXT)),
        NodeData::Comment(text) => format!("<!--{}-->", ellipsize(text, MAX_NODE_TEXT)),
        NodeData::Document => "#document".to_string(),
        NodeData::DocumentFragment => "#document-fragment".to_string(),
        NodeData::Doctype(doctype) => format!("<!DOCTYPE {}>", doctype.name),
        NodeData::ProcessingInstruction { target, data } => {
            format!("<?{target} {}?>", ellipsize(data, MAX_NODE_TEXT))
        }
    }
}

/// What an object is, for printing.
enum Kind {
    Plain,
    Error,
    Date,
    RegExp,
    Map,
    Set,
}

/// Writes one message, bounded by [`MAX_OUTPUT`] and [`MAX_VALUES`].
struct Printer<'a> {
    realm: &'a mut dyn Realm,
    originals: &'a Originals,
    out: String,
    /// Values visited so far.
    visits: usize,
    /// Array indices examined so far.
    probes: usize,
    /// The objects being printed, outermost first (for `[Circular]`).
    stack: Vec<Object>,
    /// Output was cut short.
    truncated: bool,
}

impl<'a> Printer<'a> {
    fn new(realm: &'a mut dyn Realm, originals: &'a Originals) -> Self {
        Self {
            realm,
            originals,
            out: String::new(),
            visits: 0,
            probes: 0,
            stack: Vec::new(),
            truncated: false,
        }
    }

    fn full(&self) -> bool {
        self.truncated
    }

    /// Append `s`, cutting it (at a character boundary) at [`MAX_OUTPUT`].
    fn push(&mut self, s: &str) {
        if self.truncated {
            return;
        }
        let room = MAX_OUTPUT.saturating_sub(self.out.len());
        if s.len() <= room {
            self.out.push_str(s);
            return;
        }
        let mut end = room;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        self.out.push_str(s.get(..end).unwrap_or_default());
        self.truncated = true;
    }

    fn finish(mut self) -> String {
        if self.truncated {
            self.out.push('…');
        }
        self.out
    }

    /// The Formatter over `target`, consuming arguments from `rest`.
    fn format(&mut self, target: &str, rest: &mut std::slice::Iter<'_, Value>) {
        let mut text = String::new();
        let mut chars = target.chars().peekable();
        while let Some(c) = chars.next() {
            if text.len() > MAX_OUTPUT {
                break;
            }
            if c != '%' {
                text.push(c);
                continue;
            }
            let spec = match chars.peek() {
                Some(&spec @ ('s' | 'd' | 'i' | 'f' | 'o' | 'O' | 'c')) => spec,
                Some('%') => {
                    chars.next();
                    text.push('%');
                    continue;
                }
                _ => {
                    text.push('%');
                    continue;
                }
            };
            // A specifier without an argument stays as it is.
            let Some(current) = rest.as_slice().first().cloned() else {
                text.push('%');
                continue;
            };
            rest.next();
            chars.next();
            match spec {
                's' => match string_of(self.realm, self.originals, &current) {
                    Ok(s) => text.push_str(&s),
                    Err(thrown) => text.push_str(&exception_text(self.realm, &thrown)),
                },
                'd' | 'i' | 'f' => text.push_str(&self.numeric(spec, &current)),
                'o' | 'O' => {
                    self.push(&std::mem::take(&mut text));
                    self.value(&current, 0);
                }
                // `%c`: CSS styling, which a text console cannot show.
                _ => {}
            }
        }
        self.push(&text);
    }

    /// `%d`/`%i` (`%parseInt%(v, 10)`) or `%f` (`%parseFloat%(v)`).
    fn numeric(&mut self, spec: char, v: &Value) -> String {
        if is_symbol(self.realm, self.originals, v) {
            return "NaN".to_string();
        }
        let result = if spec == 'f' {
            call(
                self.realm,
                self.originals.parse_float.as_ref(),
                &Value::Undefined,
                std::slice::from_ref(v),
            )
        } else {
            call(
                self.realm,
                self.originals.parse_int.as_ref(),
                &Value::Undefined,
                &[v.clone(), Value::Number(10.0)],
            )
        };
        match result {
            Some(Ok(Value::Number(n))) => number_text(self.realm, n),
            Some(Err(thrown)) => exception_text(self.realm, &thrown),
            _ => "NaN".to_string(),
        }
    }

    /// A top-level value: strings raw, errors with their stack.
    fn top(&mut self, v: &Value) {
        match v {
            Value::String(s) => self.push(s),
            Value::Object(o)
                if data_of::<DomExceptionData>(self.realm, v).is_none()
                    && matches!(self.kind(o), Kind::Error) =>
            {
                self.visits += 1;
                let report = error_report(self.realm, &Throw(v.clone()));
                self.push(&report.message);
                for frame in stack_frames(report.stack.as_deref().unwrap_or_default()) {
                    self.push("\n");
                    self.push(&frame);
                }
            }
            _ => self.value(v, 0),
        }
    }

    /// A value at nesting `depth` (strings quoted).
    fn value(&mut self, v: &Value, depth: usize) {
        if self.truncated {
            return;
        }
        self.visits += 1;
        if self.visits > MAX_VALUES {
            self.truncated = true;
            return;
        }
        match v {
            Value::Undefined => self.push("undefined"),
            Value::Null => self.push("null"),
            Value::Bool(b) => self.push(if *b { "true" } else { "false" }),
            Value::Number(n) => {
                let text = number_text(self.realm, *n);
                self.push(&text);
            }
            Value::String(s) => {
                let mut text = String::with_capacity(s.len().min(MAX_OUTPUT) + 2);
                quoted(s, &mut text);
                self.push(&text);
            }
            Value::Other(_) => {
                let text = opaque_text(self.realm, self.originals, v);
                self.push(&text);
            }
            Value::Object(o) => self.object(o, depth),
        }
    }

    fn object(&mut self, o: &Object, depth: usize) {
        if self.stack.iter().any(|seen| seen == o) {
            self.push("[Circular]");
            return;
        }
        let v = Value::Object(o.clone());
        if self.realm.is_proxy(o) {
            // Its target is only reachable through its traps.
            self.push("Proxy {…}");
            return;
        }
        if self.realm.is_callable(&v) {
            let name = match self.realm.own_property(o, "name") {
                Ok(Some(OwnProperty::Data {
                    value: Value::String(name),
                    ..
                })) => name,
                _ => String::new(),
            };
            let text = if name.is_empty() {
                "ƒ ()".to_string()
            } else {
                format!("ƒ {}()", ellipsize(&name, MAX_NODE_TEXT))
            };
            self.push(&text);
            return;
        }
        if let Some(node) = wrap::node_of(self.realm, &v) {
            let text = with_doc(self.realm, |doc| doc.get(node).map(|n| node_text(&n.data)))
                .ok()
                .flatten()
                .unwrap_or_else(|| "#node".to_string());
            self.push(&text);
            return;
        }
        if let Some(e) = data_of::<DomExceptionData>(self.realm, &v) {
            let text = if e.message.is_empty() {
                e.name.clone()
            } else {
                format!("{}: {}", e.name, e.message)
            };
            self.push(&text);
            return;
        }
        let is_array = self.realm.is_array(&v);
        match is_array {
            Ok(true) => return self.within(o, |p| p.array(o, depth)),
            Err(thrown) => {
                // A revoked proxy.
                let text = exception_text(self.realm, &thrown);
                self.push(&text);
                return;
            }
            Ok(false) => {}
        }
        match self.kind(o) {
            Kind::Error => {
                let report = error_report(self.realm, &Throw(v));
                self.push(&report.message);
            }
            Kind::Date => self.date(o, depth),
            Kind::RegExp => self.regexp(o, depth),
            Kind::Map => self.within(o, |p| p.collection(o, depth, true)),
            Kind::Set => self.within(o, |p| p.collection(o, depth, false)),
            Kind::Plain => self.within(o, |p| p.plain(o, depth)),
        }
    }

    /// Print `o`'s contents with `o` on the stack.
    fn within(&mut self, o: &Object, f: impl FnOnce(&mut Self)) {
        self.stack.push(o.clone());
        f(self);
        self.stack.pop();
    }

    /// `o`'s prototype, unless only a proxy trap could tell.
    fn prototype_of(&mut self, o: &Object) -> Option<Object> {
        if self.realm.is_proxy(o) {
            return None;
        }
        self.realm.get_prototype(o).ok().flatten()
    }

    /// `o[key]` if reading it runs no script: the value of a data property
    /// found on the prototype chain (`None` at a getter or a proxy).
    fn data_get(&mut self, o: &Object, key: &str) -> Option<Value> {
        let mut current = o.clone();
        for _ in 0..MAX_PROTO_WALK {
            if self.realm.is_proxy(&current) {
                return None;
            }
            match self.realm.own_property(&current, key).ok()? {
                Some(OwnProperty::Data { value, .. }) => return Some(value),
                Some(OwnProperty::Accessor { .. }) => return None,
                None => current = self.prototype_of(&current)?,
            }
        }
        None
    }

    /// Classify `o` by the built-in prototypes on its prototype chain.
    fn kind(&mut self, o: &Object) -> Kind {
        let originals = self.originals;
        let is = |p: &Object, original: &Option<Object>| original.as_ref() == Some(p);
        let mut current = self.prototype_of(o);
        for _ in 0..MAX_PROTO_WALK {
            let Some(proto) = current else {
                return Kind::Plain;
            };
            if is(&proto, &originals.object_proto) {
                return Kind::Plain;
            }
            if is(&proto, &originals.error_proto) {
                return Kind::Error;
            }
            if is(&proto, &originals.date_proto) {
                return Kind::Date;
            }
            if is(&proto, &originals.regexp_proto) {
                return Kind::RegExp;
            }
            if is(&proto, &originals.map_proto) {
                return Kind::Map;
            }
            if is(&proto, &originals.set_proto) {
                return Kind::Set;
            }
            current = self.prototype_of(&proto);
        }
        Kind::Plain
    }

    /// A date as the original `Date.prototype.toString` prints it (from
    /// its time value); an object merely inheriting from `Date.prototype`
    /// prints as a plain object.
    fn date(&mut self, o: &Object, depth: usize) {
        let this = Value::Object(o.clone());
        let to_string = self.originals.date_to_string.as_ref();
        match call(self.realm, to_string, &this, &[]) {
            Some(Ok(Value::String(s))) => self.push(&s),
            _ => self.within(o, |p| p.plain(o, depth)),
        }
    }

    /// A regular expression as `/source/flags`, from its internal slots
    /// through the original `source` and flag getters (ECMA-262 §22.2.6.13
    /// `toString` would read `source` and `flags` as properties); an object
    /// merely inheriting from `RegExp.prototype` prints as a plain object.
    fn regexp(&mut self, o: &Object, depth: usize) {
        let this = Value::Object(o.clone());
        let originals = self.originals;
        let Some(Ok(Value::String(source))) =
            call(self.realm, originals.regexp_source.as_ref(), &this, &[])
        else {
            return self.within(o, |p| p.plain(o, depth));
        };
        let mut text = format!("/{source}/");
        for (letter, getter) in &originals.regexp_flags {
            if let Ok(Value::Bool(true)) =
                self.realm.call(&Value::Object(getter.clone()), &this, &[])
            {
                text.push(*letter);
            }
        }
        self.push(&text);
    }

    /// The name of `o`'s constructor, when it is worth showing (not
    /// `Object`).
    fn constructor_name(&mut self, o: &Object) -> Option<String> {
        let name = self
            .constructor_name_property(o)
            .or_else(|| self.string_tag(o))?;
        Some(ellipsize(&name, MAX_NODE_TEXT))
    }

    /// `o`'s prototype's `constructor.name`, unless it is `Object`'s (data
    /// properties only).
    fn constructor_name_property(&mut self, o: &Object) -> Option<String> {
        let proto = self.prototype_of(o)?;
        if self.originals.object_proto.as_ref() == Some(&proto) {
            return None;
        }
        let Some(Value::Object(ctor)) = self.data_get(&proto, "constructor") else {
            return None;
        };
        match self.data_get(&ctor, "name") {
            Some(Value::String(name)) if !name.is_empty() && name != "Object" => Some(name),
            _ => None,
        }
    }

    /// The tag `Object.prototype.toString` would report (`Math`, `JSON`),
    /// unless it is `Object` ([`Realm::to_string_tag`]: no getter runs).
    fn string_tag(&mut self, o: &Object) -> Option<String> {
        let tag = self.realm.to_string_tag(o);
        (!tag.is_empty() && tag != "Object").then_some(tag)
    }

    /// `[1, 2, 3]`, or `Array(n)` beyond [`MAX_DEPTH`].
    fn array(&mut self, o: &Object, depth: usize) {
        let length = match self.realm.own_property(o, "length") {
            Ok(Some(OwnProperty::Data {
                value: Value::Number(n),
                ..
            })) if n.is_finite() && n >= 0.0 => n as u64,
            Ok(_) => 0,
            Err(thrown) => {
                let text = exception_text(self.realm, &thrown);
                self.push(&text);
                return;
            }
        };
        if depth > MAX_DEPTH {
            self.push(&format!("Array({length})"));
            return;
        }
        self.push("[");
        let mut shown = 0usize;
        let mut holes = 0u64;
        let mut index = 0u64;
        let mut first = true;
        let flush_holes = |p: &mut Self, holes: &mut u64, first: &mut bool| {
            if *holes > 0 {
                if !*first {
                    p.push(", ");
                }
                *first = false;
                p.push(&format!("empty × {holes}"));
                *holes = 0;
            }
        };
        while index < length && shown < MAX_ITEMS && !self.truncated {
            // Each index costs a probe, so a huge sparse array (a run of
            // holes) costs bounded work.
            if self.probes >= MAX_PROBES {
                break;
            }
            self.probes += 1;
            let key = index.to_string();
            match self.realm.own_property(o, &key) {
                Ok(None) => {
                    holes += 1;
                    // A long run of holes costs one entry.
                    if holes == 1 {
                        shown += 1;
                    }
                }
                Ok(Some(property)) => {
                    flush_holes(self, &mut holes, &mut first);
                    if !first {
                        self.push(", ");
                    }
                    first = false;
                    self.property(property, depth);
                    shown += 1;
                }
                Err(thrown) => {
                    let text = exception_text(self.realm, &thrown);
                    self.push(&text);
                    break;
                }
            }
            index += 1;
        }
        flush_holes(self, &mut holes, &mut first);
        if index < length && !self.truncated {
            if !first {
                self.push(", ");
            }
            self.push(&format!("… {} more items", length - index));
        }
        self.push("]");
    }

    /// `{a: 1, 'b-c': 2}`, prefixed with the constructor's name; `{…}`
    /// beyond [`MAX_DEPTH`].
    fn plain(&mut self, o: &Object, depth: usize) {
        if let Some(name) = self.constructor_name(o) {
            self.push(&name);
            self.push(" ");
        }
        if depth > MAX_DEPTH {
            self.push("{…}");
            return;
        }
        let (keys, total) = match self.realm.own_keys_bounded(o, MAX_ITEMS) {
            Ok(keys) => keys,
            Err(thrown) => {
                let text = exception_text(self.realm, &thrown);
                self.push(&text);
                return;
            }
        };
        self.push("{");
        let mut shown = 0usize;
        for key in &keys {
            if self.truncated {
                break;
            }
            if shown > 0 {
                self.push(", ");
            }
            if plain_key(key) {
                self.push(key);
            } else {
                let mut text = String::new();
                quoted(key, &mut text);
                self.push(&text);
            }
            self.push(": ");
            match self.realm.own_property(o, key) {
                Ok(Some(property)) => self.property(property, depth),
                // Deleted since it was listed.
                Ok(None) => self.push("undefined"),
                Err(thrown) => {
                    let text = exception_text(self.realm, &thrown);
                    self.push(&text);
                }
            }
            shown += 1;
        }
        if total > shown && !self.truncated {
            if shown > 0 {
                self.push(", ");
            }
            self.push(&format!("… {} more", total - shown));
        }
        self.push("}");
    }

    /// An own property's value (nested at `depth + 1`), or what its
    /// accessor prints as.
    fn property(&mut self, property: OwnProperty, depth: usize) {
        match property {
            OwnProperty::Data { value, .. } => self.value(&value, depth + 1),
            OwnProperty::Accessor { get, set, .. } => self.push(accessor_text(get, set)),
        }
    }

    /// `Map(n) {k => v}` or `Set(n) {v}` through the original built-ins;
    /// an object merely inheriting from their prototypes prints as a plain
    /// object.
    fn collection(&mut self, o: &Object, depth: usize, is_map: bool) {
        let originals = self.originals;
        let (size, iterate, next, label) = if is_map {
            (
                &originals.map_size,
                &originals.map_entries,
                &originals.map_iterator_next,
                "Map",
            )
        } else {
            (
                &originals.set_size,
                &originals.set_values,
                &originals.set_iterator_next,
                "Set",
            )
        };
        let this = Value::Object(o.clone());
        let size = match call(self.realm, size.as_ref(), &this, &[]) {
            Some(Ok(Value::Number(n))) => n,
            _ => return self.plain(o, depth),
        };
        self.push(&format!("{label}({size})"));
        if depth > MAX_DEPTH {
            return;
        }
        let iterator = match call(self.realm, iterate.as_ref(), &this, &[]) {
            Some(Ok(Value::Object(iterator))) => Value::Object(iterator),
            _ => return,
        };
        self.push(" {");
        let mut shown = 0usize;
        while !self.truncated {
            let step = match call(self.realm, next.as_ref(), &iterator, &[]) {
                Some(Ok(Value::Object(step))) => step,
                _ => break,
            };
            if matches!(self.realm.get(&step, "done"), Ok(Value::Bool(true))) {
                break;
            }
            if shown >= MAX_ITEMS {
                self.push(", …");
                break;
            }
            if shown > 0 {
                self.push(", ");
            }
            let item = self.realm.get(&step, "value").unwrap_or_default();
            match (&item, is_map) {
                (Value::Object(entry), true) => {
                    let key = self.realm.get(entry, "0").unwrap_or_default();
                    let value = self.realm.get(entry, "1").unwrap_or_default();
                    self.value(&key, depth + 1);
                    self.push(" => ");
                    self.value(&value, depth + 1);
                }
                _ => self.value(&item, depth + 1),
            }
            shown += 1;
        }
        self.push("}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_print_like_javascript_source() {
        assert!(plain_key("a"));
        assert!(plain_key("$_x9"));
        assert!(plain_key("0"));
        assert!(plain_key("12"));
        assert!(!plain_key("012"));
        assert!(!plain_key("a-b"));
        assert!(!plain_key(""));
        assert!(!plain_key("1a"));
    }

    #[test]
    fn strings_are_quoted_and_escaped() {
        let mut out = String::new();
        quoted("it's\n\\", &mut out);
        assert_eq!(out, "'it\\'s\\n\\\\'");
    }

    #[test]
    fn long_text_is_ellipsized() {
        assert_eq!(ellipsize("abc", 3), "abc");
        assert_eq!(ellipsize("abcd", 3), "abc…");
        assert_eq!(ellipsize("ééé", 2), "éé…");
    }

    #[test]
    fn stack_frames_keep_at_lines() {
        let frames = stack_frames("Error: x\n    at f (a.js:1:2)\n  at g (a.js:3:4)\n");
        assert_eq!(frames, vec!["    at f (a.js:1:2)", "    at g (a.js:3:4)"]);
    }

    #[test]
    fn nodes_print_as_markup() {
        use ferrite_dom::{Atom, Attribute, DoctypeData, ElementData, QualName};
        let attr =
            |name: &str, value: &str| Attribute::new(QualName::attr(Atom::from(name)), value);
        let div = ElementData::new(
            QualName::html(Atom::from("div")),
            vec![
                attr("id", "x"),
                attr("class", "y"),
                attr("title", "say \"hi\""),
                attr("hidden", ""),
            ],
        );
        assert_eq!(
            node_text(&NodeData::Element(div)),
            "<div id=\"x\" class=\"y\" title=\"say &quot;hi&quot;\" hidden>"
        );
        let many = ElementData::new(
            QualName::html(Atom::from("p")),
            (0..MAX_ATTRIBUTES + 1)
                .map(|i| attr(&format!("a{i}"), "v"))
                .collect(),
        );
        assert!(node_text(&NodeData::Element(many)).ends_with("a31=\"v\" …>"));
        assert_eq!(
            node_text(&NodeData::Text("hello".to_string())),
            "#text \"hello\""
        );
        assert_eq!(
            node_text(&NodeData::Text("x".repeat(MAX_NODE_TEXT + 5))),
            format!("#text \"{}…\"", "x".repeat(MAX_NODE_TEXT))
        );
        assert_eq!(
            node_text(&NodeData::Comment("note".to_string())),
            "<!--note-->"
        );
        assert_eq!(node_text(&NodeData::Document), "#document");
        assert_eq!(node_text(&NodeData::DocumentFragment), "#document-fragment");
        let doctype = DoctypeData {
            name: "html".to_string(),
            public_id: String::new(),
            system_id: String::new(),
        };
        assert_eq!(node_text(&NodeData::Doctype(doctype)), "<!DOCTYPE html>");
        assert_eq!(
            node_text(&NodeData::ProcessingInstruction {
                target: "xml-stylesheet".to_string(),
                data: "href=\"a.css\"".to_string(),
            }),
            "<?xml-stylesheet href=\"a.css\"?>"
        );
    }
}
