//! HTML §2.6.1 "Reflecting content attributes in IDL attributes", and the
//! microsyntax parsers it uses (HTML §2.3.4 "numbers").
//!
//! Every accessor first brand-checks `this` (WebIDL §3.7.6: the member's
//! interface must be implemented, else TypeError "Illegal invocation"),
//! then converts the argument (setters), then reads or writes the content
//! attribute through the mutation journal, and finally reports the change
//! with [`events::attribute_changed`].

use ferrite_dom::{Atom, Document, Namespace, NodeId, QualName};
use ferrite_script::{CallArgs, ErrorKind, Realm, Throw, Value};
use url::Url;

use super::super::dom_exception::dom_exception;
use super::super::{collections, events, webidl, with_doc, with_page, wrap};
use super::{inherits, interface_name};

/// The members of `HTMLOrSVGElement` (HTML §3.2.6) exist on HTML, SVG and
/// MathML elements: brand checks against this pseudo-interface accept all
/// three.
pub(crate) const HTML_OR_SVG: &str = "HTMLOrSVGElement";

/// Whether `node` is an element implementing interface `iface`.
pub(crate) fn implements(doc: &Document, node: NodeId, iface: &str) -> bool {
    let Some(e) = doc.element(node) else {
        return false;
    };
    match iface {
        HTML_OR_SVG => matches!(
            e.name.ns,
            Namespace::Html | Namespace::Svg | Namespace::MathMl
        ),
        "HTMLElement" => e.name.ns == Namespace::Html,
        "SVGElement" => e.name.ns == Namespace::Svg,
        "MathMLElement" => e.name.ns == Namespace::MathMl,
        _ => e.name.ns == Namespace::Html && inherits(interface_name(&e.name.local), iface),
    }
}

/// The element `this` wraps, if it implements `iface`; TypeError "Illegal
/// invocation" otherwise.
pub(crate) fn this_element(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
) -> Result<NodeId, Throw> {
    let node = wrap::this_node(realm, args)?;
    if with_doc(realm, |doc| implements(doc, node, iface))? {
        Ok(node)
    } else {
        Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
    }
}

/// The value of `element`'s un-namespaced attribute `name` (DOM "get an
/// attribute value" with a null namespace).
pub(crate) fn attr<'d>(doc: &'d Document, element: NodeId, name: &str) -> Option<&'d str> {
    doc.element(element)?.get_attr(&Atom::from(name))
}

/// Whether `element` has the un-namespaced attribute `name`.
pub(crate) fn has_attr(doc: &Document, element: NodeId, name: &str) -> bool {
    attr(doc, element, name).is_some()
}

/// Read attribute `name` of `element` (after `this_element`).
pub(crate) fn read_attr(
    realm: &mut dyn Realm,
    element: NodeId,
    name: &str,
) -> Result<Option<String>, Throw> {
    with_doc(realm, |doc| attr(doc, element, name).map(str::to_string))
}

/// DOM "set an attribute value" for an un-namespaced attribute, recorded
/// in the mutation journal, then the attribute change steps.
pub(crate) fn set_attr(
    realm: &mut dyn Realm,
    element: NodeId,
    name: &str,
    value: String,
) -> Result<(), Throw> {
    let local = Atom::from(name);
    let name = QualName::attr(local.clone());
    with_doc(realm, |doc| doc.set_attribute(element, name, value))?;
    events::attribute_changed(realm, element, &local)?;
    super::attribute_changed(realm, element, &local)
}

/// DOM "remove an attribute by namespace and local name" (null
/// namespace), then the attribute change steps if one was removed.
pub(crate) fn remove_attr(realm: &mut dyn Realm, element: NodeId, name: &str) -> Result<(), Throw> {
    let local = Atom::from(name);
    let removed = with_doc(realm, |doc| {
        doc.remove_attribute(element, &Namespace::None, &local)
    })?;
    if removed.is_some() {
        events::attribute_changed(realm, element, &local)?;
        super::attribute_changed(realm, element, &local)?;
    }
    Ok(())
}

/// Read attribute `name` of `this` after checking it implements `iface`,
/// in one page borrow.
fn this_attr(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
) -> Result<Option<String>, Throw> {
    let node = wrap::this_node(realm, args)?;
    let local = Atom::from(name);
    let read = with_doc(realm, |doc| {
        implements(doc, node, iface).then(|| {
            doc.element(node)
                .and_then(|e| e.get_attr(&local))
                .map(str::to_string)
        })
    })?;
    match read {
        Some(value) => Ok(value),
        None => Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation")),
    }
}

// ----------------------------------------------------------------------
// DOMString
// ----------------------------------------------------------------------

/// `DOMString` getter: the content attribute's value, or the empty string.
pub(crate) fn get_string(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
) -> Result<Value, Throw> {
    Ok(this_attr(realm, args, iface, name)?
        .unwrap_or_default()
        .into())
}

/// `DOMString` setter: set the content attribute to the given value.
pub(crate) fn set_string(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
) -> Result<Value, Throw> {
    let element = this_element(realm, args, iface)?;
    let value = webidl::dom_string(realm, args.arg(0))?;
    set_attr(realm, element, name, value)?;
    Ok(Value::Undefined)
}

/// `[LegacyNullToEmptyString] DOMString` setter.
pub(crate) fn set_string_null_empty(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
) -> Result<Value, Throw> {
    let element = this_element(realm, args, iface)?;
    let value = webidl::dom_string_null_empty(realm, args.arg(0))?;
    set_attr(realm, element, name, value)?;
    Ok(Value::Undefined)
}

/// Nullable `DOMString?` setter: `null` removes the content attribute.
pub(crate) fn set_nullable_string(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    _table: &Enumerated,
) -> Result<Value, Throw> {
    let element = this_element(realm, args, iface)?;
    match webidl::nullable_dom_string(realm, args.arg(0))? {
        Some(value) => set_attr(realm, element, name, value)?,
        None => remove_attr(realm, element, name)?,
    }
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// boolean
// ----------------------------------------------------------------------

/// `boolean` getter: whether the content attribute is present.
pub(crate) fn get_bool(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
) -> Result<Value, Throw> {
    Ok(this_attr(realm, args, iface, name)?.is_some().into())
}

/// `boolean` setter: false removes the attribute, true sets it to "".
pub(crate) fn set_bool(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
) -> Result<Value, Throw> {
    let element = this_element(realm, args, iface)?;
    if webidl::boolean(args.arg(0)) {
        set_attr(realm, element, name, String::new())?;
    } else {
        remove_attr(realm, element, name)?;
    }
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// URLs
// ----------------------------------------------------------------------

/// The base URL relative URLs of `element` resolve against: the
/// document base URL (HTML §2.4.1), honouring `<base href>`.
pub(crate) fn base_url(realm: &mut dyn Realm) -> Result<Url, Throw> {
    with_page(realm, |page| page.base_url.clone())
}

/// HTML §2.4.2 "encoding-parsing-and-serializing a URL" of `value`
/// against the document base URL; `None` on failure.
pub(crate) fn resolve_url(realm: &mut dyn Realm, value: &str) -> Result<Option<Url>, Throw> {
    with_page(realm, |page| page.resolve(value))
}

/// URL getter (HTML §2.6.1): missing → ""; otherwise the parsed URL
/// serialized, or the raw value when it does not parse.
pub(crate) fn get_url(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
) -> Result<Value, Throw> {
    let Some(value) = this_attr(realm, args, iface, name)? else {
        return Ok(Value::from(""));
    };
    Ok(match resolve_url(realm, &value)? {
        Some(url) => url.to_string().into(),
        None => value.into(),
    })
}

// ----------------------------------------------------------------------
// Enumerated attributes
// ----------------------------------------------------------------------

/// An enumerated attribute (HTML §2.3.3 "keywords and enumerated
/// attributes"): its keywords and the states they map to, named by each
/// state's canonical keyword.
#[derive(Debug)]
pub(crate) struct Enumerated {
    /// `(keyword, canonical keyword of its state)`; matched ASCII
    /// case-insensitively. A state without a keyword uses "".
    pub keywords: &'static [(&'static str, &'static str)],
    /// The missing value default's canonical keyword (`None`: no state).
    pub missing: Option<&'static str>,
    /// The invalid value default's canonical keyword (`None`: no state).
    pub invalid: Option<&'static str>,
    /// The empty value default, if "" is not a keyword.
    pub empty: Option<&'static str>,
}

impl Enumerated {
    /// The canonical keyword of the state `value` puts the attribute in
    /// (`None`: no state, so the IDL attribute returns "" or null).
    pub(crate) fn state(&self, value: Option<&str>) -> Option<&'static str> {
        let Some(value) = value else {
            return self.missing;
        };
        if let Some(&(_, canonical)) = self
            .keywords
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(value))
        {
            return Some(canonical);
        }
        if value.is_empty()
            && let Some(empty) = self.empty
        {
            return Some(empty);
        }
        self.invalid
    }
}

/// Enumerated getter: the canonical keyword of the attribute's state, or
/// "" when it is in no state (or a state without a keyword).
pub(crate) fn get_enum(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    table: &Enumerated,
) -> Result<Value, Throw> {
    let value = this_attr(realm, args, iface, name)?;
    Ok(table.state(value.as_deref()).unwrap_or("").into())
}

/// Enumerated setter: set the content attribute to the given value.
pub(crate) fn set_enum(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    _table: &Enumerated,
) -> Result<Value, Throw> {
    set_string(realm, args, iface, name)
}

/// Nullable enumerated getter: null when the attribute is in no state
/// (the missing value default with no keyword).
pub(crate) fn get_nullable_enum(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    table: &Enumerated,
) -> Result<Value, Throw> {
    let value = this_attr(realm, args, iface, name)?;
    Ok(table.state(value.as_deref()).into())
}

/// CORS settings attributes (HTML §2.5.4): `crossOrigin`.
pub(crate) const CROSS_ORIGIN: Enumerated = Enumerated {
    keywords: &[
        ("anonymous", "anonymous"),
        ("use-credentials", "use-credentials"),
    ],
    missing: None,
    invalid: Some("anonymous"),
    empty: Some("anonymous"),
};

/// Referrer policy attributes (HTML §2.5.5): `referrerPolicy`.
pub(crate) const REFERRER_POLICY: Enumerated = Enumerated {
    keywords: &[
        ("", ""),
        ("no-referrer", "no-referrer"),
        ("no-referrer-when-downgrade", "no-referrer-when-downgrade"),
        ("same-origin", "same-origin"),
        ("origin", "origin"),
        ("strict-origin", "strict-origin"),
        ("origin-when-cross-origin", "origin-when-cross-origin"),
        (
            "strict-origin-when-cross-origin",
            "strict-origin-when-cross-origin",
        ),
        ("unsafe-url", "unsafe-url"),
    ],
    missing: Some(""),
    invalid: Some(""),
    empty: None,
};

/// Lazy loading attributes (HTML §2.5.7): `loading`.
pub(crate) const LOADING: Enumerated = Enumerated {
    keywords: &[("lazy", "lazy"), ("eager", "eager")],
    missing: Some("eager"),
    invalid: Some("eager"),
    empty: None,
};

/// Fetch priority attributes (HTML §2.5.8): `fetchPriority`.
pub(crate) const FETCH_PRIORITY: Enumerated = Enumerated {
    keywords: &[("high", "high"), ("low", "low"), ("auto", "auto")],
    missing: Some("auto"),
    invalid: Some("auto"),
    empty: None,
};

// ----------------------------------------------------------------------
// Numbers (HTML §2.3.4)
// ----------------------------------------------------------------------

fn skip_ascii_whitespace(s: &[u8], mut i: usize) -> usize {
    while i < s.len() && matches!(s[i], b' ' | b'\t' | b'\n' | b'\x0c' | b'\r') {
        i += 1;
    }
    i
}

/// HTML §2.3.4.1 "rules for parsing integers". Values beyond the `i64`
/// range saturate (callers range-check against 32 bits).
pub(crate) fn parse_integer(input: &str) -> Option<i64> {
    let s = input.as_bytes();
    let mut i = skip_ascii_whitespace(s, 0);
    let mut sign = 1i64;
    match s.get(i) {
        None => return None,
        Some(b'-') => {
            sign = -1;
            i += 1;
        }
        Some(b'+') => i += 1,
        _ => {}
    }
    if !s.get(i).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let mut value: i64 = 0;
    while let Some(d) = s.get(i).filter(|b| b.is_ascii_digit()) {
        value = value.saturating_mul(10).saturating_add(i64::from(d - b'0'));
        i += 1;
    }
    Some(sign * value)
}

/// HTML §2.3.4.2 "rules for parsing non-negative integers".
pub(crate) fn parse_non_negative(input: &str) -> Option<i64> {
    // "-0" parses as zero, which is non-negative.
    parse_integer(input).filter(|&v| v >= 0)
}

/// HTML §2.3.4.3 "rules for parsing floating-point number values".
pub(crate) fn parse_float(input: &str) -> Option<f64> {
    let s = input.as_bytes();
    let mut i = skip_ascii_whitespace(s, 0);
    let mut text = String::new();
    match s.get(i) {
        None => return None,
        Some(b'-') => {
            text.push('-');
            i += 1;
            s.get(i)?;
        }
        Some(b'+') => {
            i += 1;
            s.get(i)?;
        }
        _ => {}
    }
    let digits_start = i;
    while s.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    if i == digits_start {
        // ".5": a fraction with no integer part.
        if !(s.get(i) == Some(&b'.') && s.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            return None;
        }
        text.push('0');
    } else {
        text.push_str(&input[digits_start..i]);
    }
    if s.get(i) == Some(&b'.') && s.get(i + 1).is_some_and(u8::is_ascii_digit) {
        let frac_start = i;
        i += 1;
        while s.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        text.push_str(&input[frac_start..i]);
    }
    if matches!(s.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        let mut exponent = String::from("e");
        match s.get(j) {
            Some(b'-') => {
                exponent.push('-');
                j += 1;
            }
            Some(b'+') => j += 1,
            _ => {}
        }
        let exp_digits = j;
        while s.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
        if j > exp_digits {
            exponent.push_str(&input[exp_digits..j]);
            text.push_str(&exponent);
        }
    }
    let value: f64 = text.parse().ok()?;
    // Rounding to ±2^1024 is an error; −0 becomes 0.
    if !value.is_finite() {
        return None;
    }
    Some(if value == 0.0 { 0.0 } else { value })
}

const LONG_MAX: i64 = 2_147_483_647;

fn index_size_error(realm: &mut dyn Realm) -> Throw {
    dom_exception(
        realm,
        "IndexSizeError",
        "The value provided is not in the allowed range.",
    )
}

/// `long` getter: the parsed integer if it is in range, else `default`.
pub(crate) fn get_long(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    default: i32,
) -> Result<Value, Throw> {
    let value = this_attr(realm, args, iface, name)?;
    Ok(long_value(value.as_deref(), default).into())
}

/// The `long` reflection of a content attribute value.
pub(crate) fn long_value(value: Option<&str>, default: i32) -> i32 {
    value
        .and_then(parse_integer)
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(default)
}

/// `long` setter: the value as a valid integer.
pub(crate) fn set_long(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    _default: i32,
) -> Result<Value, Throw> {
    let element = this_element(realm, args, iface)?;
    let value = webidl::long(realm, args.arg(0))?;
    set_attr(realm, element, name, value.to_string())?;
    Ok(Value::Undefined)
}

/// `long` limited to only non-negative numbers: getter.
pub(crate) fn get_long_non_negative(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    default: i32,
) -> Result<Value, Throw> {
    let value = this_attr(realm, args, iface, name)?;
    let parsed = value
        .as_deref()
        .and_then(parse_non_negative)
        .filter(|&v| v <= LONG_MAX)
        .and_then(|v| i32::try_from(v).ok());
    Ok(parsed.unwrap_or(default).into())
}

/// `long` limited to only non-negative numbers: setter (IndexSizeError on
/// negative values).
pub(crate) fn set_long_non_negative(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    _default: i32,
) -> Result<Value, Throw> {
    let element = this_element(realm, args, iface)?;
    let value = webidl::long(realm, args.arg(0))?;
    if value < 0 {
        return Err(index_size_error(realm));
    }
    set_attr(realm, element, name, value.to_string())?;
    Ok(Value::Undefined)
}

/// The `unsigned long` reflection of a content attribute value.
pub(crate) fn unsigned_long_value(value: Option<&str>, default: u32) -> u32 {
    value
        .and_then(parse_non_negative)
        .filter(|&v| v <= LONG_MAX)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(default)
}

/// `unsigned long` getter.
pub(crate) fn get_unsigned_long(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    default: u32,
) -> Result<Value, Throw> {
    let value = this_attr(realm, args, iface, name)?;
    Ok(unsigned_long_value(value.as_deref(), default).into())
}

/// `unsigned long` setter: values above 2^31−1 store the default.
pub(crate) fn set_unsigned_long(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    default: u32,
) -> Result<Value, Throw> {
    let element = this_element(realm, args, iface)?;
    let value = webidl::unsigned_long(realm, args.arg(0))?;
    let stored = if i64::from(value) <= LONG_MAX {
        value
    } else {
        default
    };
    set_attr(realm, element, name, stored.to_string())?;
    Ok(Value::Undefined)
}

/// The "limited to only positive numbers" reflection of a value.
pub(crate) fn positive_value(value: Option<&str>, default: u32) -> u32 {
    value
        .and_then(parse_non_negative)
        .filter(|&v| v > 0 && v <= LONG_MAX)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(default)
}

/// `unsigned long` limited to only positive numbers (with or without
/// fallback): getter.
pub(crate) fn get_unsigned_long_positive(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    default: u32,
) -> Result<Value, Throw> {
    let value = this_attr(realm, args, iface, name)?;
    Ok(positive_value(value.as_deref(), default).into())
}

/// `unsigned long` limited to only positive numbers: setter
/// (IndexSizeError on 0).
pub(crate) fn set_unsigned_long_positive(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    default: u32,
) -> Result<Value, Throw> {
    let element = this_element(realm, args, iface)?;
    let value = webidl::unsigned_long(realm, args.arg(0))?;
    if value == 0 {
        return Err(index_size_error(realm));
    }
    let stored = if i64::from(value) <= LONG_MAX {
        value
    } else {
        default
    };
    set_attr(realm, element, name, stored.to_string())?;
    Ok(Value::Undefined)
}

/// `unsigned long` limited to only positive numbers with fallback:
/// setter (0 and out-of-range values store the default).
pub(crate) fn set_unsigned_long_fallback(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    default: u32,
) -> Result<Value, Throw> {
    let element = this_element(realm, args, iface)?;
    let value = webidl::unsigned_long(realm, args.arg(0))?;
    let stored = if value > 0 && i64::from(value) <= LONG_MAX {
        value
    } else {
        default
    };
    set_attr(realm, element, name, stored.to_string())?;
    Ok(Value::Undefined)
}

/// The "clamped to the range [min, max]" reflection of a value.
pub(crate) fn clamped_value(value: Option<&str>, default: u32, min: u32, max: u32) -> u32 {
    match value.and_then(parse_non_negative) {
        None => default,
        Some(v) if v < i64::from(min) => min,
        Some(v) if v > i64::from(max) => max,
        Some(v) => u32::try_from(v).unwrap_or(default),
    }
}

/// `unsigned long` clamped to a range: getter.
pub(crate) fn get_unsigned_long_clamped(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    default: u32,
    min: u32,
    max: u32,
) -> Result<Value, Throw> {
    let value = this_attr(realm, args, iface, name)?;
    Ok(clamped_value(value.as_deref(), default, min, max).into())
}

/// `unsigned long` clamped to a range: setter (as `unsigned long`).
pub(crate) fn set_unsigned_long_clamped(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    default: u32,
    _min: u32,
    _max: u32,
) -> Result<Value, Throw> {
    set_unsigned_long(realm, args, iface, name, default)
}

/// `double` getter: the parsed floating-point number, else `default`.
pub(crate) fn get_double(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    default: f64,
) -> Result<Value, Throw> {
    let value = this_attr(realm, args, iface, name)?;
    Ok(value
        .as_deref()
        .and_then(parse_float)
        .unwrap_or(default)
        .into())
}

/// The "best representation of the number as a floating-point number"
/// (HTML §2.3.4.3): ECMAScript Number::toString.
pub(crate) fn float_string(realm: &mut dyn Realm, value: f64) -> Result<String, Throw> {
    realm.to_string(&Value::Number(value))
}

/// `double` setter.
pub(crate) fn set_double(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
    _default: f64,
) -> Result<Value, Throw> {
    let element = this_element(realm, args, iface)?;
    let value = webidl::double(realm, args.arg(0))?;
    let text = float_string(realm, value)?;
    set_attr(realm, element, name, text)?;
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// DOMTokenList
// ----------------------------------------------------------------------

/// `DOMTokenList` getter: the element's token list for the attribute
/// (one object per element and attribute).
pub(crate) fn get_tokens(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &'static str,
    supported: Option<&'static [&'static str]>,
) -> Result<Value, Throw> {
    let element = this_element(realm, args, iface)?;
    collections::token_list(realm, element, name, supported).map(Value::Object)
}

/// `[PutForwards=value]`: assigning sets the content attribute (the
/// token list's `value` setter).
pub(crate) fn set_tokens(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &'static str,
    _supported: Option<&'static [&'static str]>,
) -> Result<Value, Throw> {
    set_string(realm, args, iface, name)
}

/// The rel keywords of `a`/`area` that browsers process (HTML §4.6.6
/// "link types", "Effect on a and area": the supported tokens of their
/// `relList`).
pub(crate) const ANCHOR_REL_SUPPORTED: &[&str] = &["noreferrer", "noopener", "opener"];

/// The rel keywords Ferrite processes on `link` elements (the supported
/// tokens of `link.relList`).
pub(crate) const LINK_REL_SUPPORTED: &[&str] = &["stylesheet", "icon", "alternate"];

/// `iframe.sandbox` supported tokens (HTML §4.8.5).
pub(crate) const SANDBOX_SUPPORTED: &[&str] = &[
    "allow-downloads",
    "allow-forms",
    "allow-modals",
    "allow-orientation-lock",
    "allow-pointer-lock",
    "allow-popups",
    "allow-popups-to-escape-sandbox",
    "allow-presentation",
    "allow-same-origin",
    "allow-scripts",
    "allow-top-navigation",
    "allow-top-navigation-by-user-activation",
    "allow-top-navigation-to-custom-protocols",
];

/// The `blocking` attribute's supported tokens (HTML §2.5.8 "blocking
/// attributes").
pub(crate) const BLOCKING_SUPPORTED: &[&str] = &["render"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_follow_the_html_rules() {
        assert_eq!(parse_integer("  42px"), Some(42));
        assert_eq!(parse_integer("-7"), Some(-7));
        assert_eq!(parse_integer("+3"), Some(3));
        assert_eq!(parse_integer("\u{a0}3"), None);
        assert_eq!(parse_integer(""), None);
        assert_eq!(parse_integer("-"), None);
        assert_eq!(parse_integer("x1"), None);
        assert_eq!(parse_integer("99999999999999999999999"), Some(i64::MAX));
        assert_eq!(parse_non_negative("-0"), Some(0));
        assert_eq!(parse_non_negative("-1"), None);
    }

    #[test]
    fn floats_follow_the_html_rules() {
        assert_eq!(parse_float("1.5e2x"), Some(150.0));
        assert_eq!(parse_float(".5"), Some(0.5));
        assert_eq!(parse_float("5."), Some(5.0));
        assert_eq!(parse_float("-0"), Some(0.0));
        assert_eq!(parse_float("+2"), Some(2.0));
        assert_eq!(parse_float("1e"), Some(1.0));
        assert_eq!(parse_float("1e400"), None);
        assert_eq!(parse_float("."), None);
        assert_eq!(parse_float("abc"), None);
        assert_eq!(parse_float(" \t 3"), Some(3.0));
    }

    #[test]
    fn numeric_reflection_ranges() {
        assert_eq!(long_value(Some("2147483648"), 7), 7);
        assert_eq!(long_value(Some("-2147483648"), 7), i32::MIN);
        assert_eq!(unsigned_long_value(Some("-1"), 3), 3);
        assert_eq!(unsigned_long_value(Some("2147483647"), 3), 2147483647);
        assert_eq!(unsigned_long_value(Some("2147483648"), 3), 3);
        assert_eq!(positive_value(Some("0"), 1), 1);
        assert_eq!(clamped_value(Some("0"), 1, 1, 1000), 1);
        assert_eq!(clamped_value(Some("5000"), 1, 1, 1000), 1000);
        assert_eq!(clamped_value(Some("x"), 1, 1, 1000), 1);
    }

    #[test]
    fn enumerated_states() {
        assert_eq!(CROSS_ORIGIN.state(None), None);
        assert_eq!(CROSS_ORIGIN.state(Some("")), Some("anonymous"));
        assert_eq!(
            CROSS_ORIGIN.state(Some("USE-credentials")),
            Some("use-credentials")
        );
        assert_eq!(CROSS_ORIGIN.state(Some("bogus")), Some("anonymous"));
        assert_eq!(LOADING.state(Some("LAZY")), Some("lazy"));
        assert_eq!(REFERRER_POLICY.state(Some("x")), Some(""));
    }
}
