//! `HTMLInputElement` (HTML §4.10.5), `HTMLTextAreaElement` (§4.10.11)
//! and `HTMLButtonElement` (§4.10.6): reflection, value modes with value
//! sanitization, checkedness with radio button groups, and
//! `indeterminate`.
//!
//! Values: an input or textarea whose dirty value flag is clear shows its
//! default value (the `value` attribute, or the textarea's child text
//! content); a value set by script is kept in [`super::super::HtmlState`]
//! and the element gets [`ElementState::DIRTY_VALUE`]. Displaying such a
//! value in the rendered control is Milestone 5 (forms).

use ferrite_dom::{Document, ElementState, NodeId, atoms};
use ferrite_script::{CallArgs, InterfaceDef, Realm, Throw, Value};

use super::super::super::dom_exception::dom_exception;
use super::super::super::{host, webidl, with_doc, wrap};
use super::super::reflect::{self, Enumerated, attr, this_element};
use super::super::{interface, text};
use super::{ENCTYPE, METHOD, action_url, form_owner, form_value, set_state_bit, tree_root};

const INPUT_I: &str = "HTMLInputElement";
const TEXTAREA_I: &str = "HTMLTextAreaElement";
const BUTTON_I: &str = "HTMLButtonElement";

/// HTML §4.10.5 the `type` attribute's keywords.
const INPUT_TYPE: Enumerated = Enumerated {
    keywords: &[
        ("hidden", "hidden"),
        ("text", "text"),
        ("search", "search"),
        ("tel", "tel"),
        ("url", "url"),
        ("email", "email"),
        ("password", "password"),
        ("date", "date"),
        ("month", "month"),
        ("week", "week"),
        ("time", "time"),
        ("datetime-local", "datetime-local"),
        ("number", "number"),
        ("range", "range"),
        ("color", "color"),
        ("checkbox", "checkbox"),
        ("radio", "radio"),
        ("file", "file"),
        ("submit", "submit"),
        ("image", "image"),
        ("reset", "reset"),
        ("button", "button"),
    ],
    missing: Some("text"),
    invalid: Some("text"),
    empty: None,
};

/// `formEnctype`: limited to known values, no missing value default.
const FORM_ENCTYPE: Enumerated = Enumerated {
    missing: None,
    ..ENCTYPE
};

/// `formMethod`: limited to known values, no missing value default.
const FORM_METHOD: Enumerated = Enumerated {
    missing: None,
    ..METHOD
};

/// HTML §4.10.6 button `type`.
const BUTTON_TYPE: Enumerated = Enumerated {
    keywords: &[
        ("submit", "submit"),
        ("reset", "reset"),
        ("button", "button"),
    ],
    missing: Some("submit"),
    invalid: Some("submit"),
    empty: None,
};

/// HTML §4.10.11 `wrap`.
const WRAP: Enumerated = Enumerated {
    keywords: &[("soft", "soft"), ("hard", "hard")],
    missing: Some("soft"),
    invalid: Some("soft"),
    empty: None,
};

/// HTML §4.10.5 `HTMLInputElement` (the selection, step and
/// `valueAs*` APIs and constraint validation arrive with Milestone 5).
pub(crate) const INPUT: InterfaceDef = interface(
    "HTMLInputElement",
    "HTMLElement",
    &[
        string!(INPUT_I, "accept", "accept"),
        string!(INPUT_I, "alt", "alt"),
        string!(INPUT_I, "autocomplete", "autocomplete"),
        boolean!(INPUT_I, "defaultChecked", "checked"),
        accessor!("checked", checked_get, checked_set),
        string!(INPUT_I, "dirName", "dirname"),
        boolean!(INPUT_I, "disabled", "disabled"),
        readonly!("form", input_form),
        readonly!("files", input_files),
        accessor!("formAction", input_form_action_get, input_form_action_set),
        enumerated!(INPUT_I, "formEnctype", "formenctype", &FORM_ENCTYPE),
        enumerated!(INPUT_I, "formMethod", "formmethod", &FORM_METHOD),
        boolean!(INPUT_I, "formNoValidate", "formnovalidate"),
        string!(INPUT_I, "formTarget", "formtarget"),
        unsigned_long!(INPUT_I, "height", "height", 0),
        accessor!("indeterminate", indeterminate_get, indeterminate_set),
        readonly!("list", input_list),
        string!(INPUT_I, "max", "max"),
        long_non_negative!(INPUT_I, "maxLength", "maxlength", -1),
        string!(INPUT_I, "min", "min"),
        long_non_negative!(INPUT_I, "minLength", "minlength", -1),
        boolean!(INPUT_I, "multiple", "multiple"),
        string!(INPUT_I, "name", "name"),
        string!(INPUT_I, "pattern", "pattern"),
        string!(INPUT_I, "placeholder", "placeholder"),
        boolean!(INPUT_I, "readOnly", "readonly"),
        boolean!(INPUT_I, "required", "required"),
        unsigned_long_positive!(INPUT_I, "size", "size", 20),
        url!(INPUT_I, "src", "src"),
        string!(INPUT_I, "step", "step"),
        enumerated!(INPUT_I, "type", "type", &INPUT_TYPE),
        string!(INPUT_I, "defaultValue", "value"),
        accessor!("value", input_value_get, input_value_set),
        unsigned_long!(INPUT_I, "width", "width", 0),
        // HTML §16.3 obsolete members.
        string!(INPUT_I, "align", "align"),
        string!(INPUT_I, "useMap", "usemap"),
    ],
    &[],
);

/// HTML §4.10.11 `HTMLTextAreaElement`.
pub(crate) const TEXTAREA: InterfaceDef = interface(
    "HTMLTextAreaElement",
    "HTMLElement",
    &[
        string!(TEXTAREA_I, "autocomplete", "autocomplete"),
        unsigned_long_fallback!(TEXTAREA_I, "cols", "cols", 20),
        string!(TEXTAREA_I, "dirName", "dirname"),
        boolean!(TEXTAREA_I, "disabled", "disabled"),
        readonly!("form", textarea_form),
        long_non_negative!(TEXTAREA_I, "maxLength", "maxlength", -1),
        long_non_negative!(TEXTAREA_I, "minLength", "minlength", -1),
        string!(TEXTAREA_I, "name", "name"),
        string!(TEXTAREA_I, "placeholder", "placeholder"),
        boolean!(TEXTAREA_I, "readOnly", "readonly"),
        boolean!(TEXTAREA_I, "required", "required"),
        unsigned_long_fallback!(TEXTAREA_I, "rows", "rows", 2),
        enumerated!(TEXTAREA_I, "wrap", "wrap", &WRAP),
        readonly!("type", textarea_type),
        accessor!("defaultValue", textarea_default_get, textarea_default_set),
        accessor!("value", textarea_value_get, textarea_value_set),
        readonly!("textLength", textarea_text_length),
    ],
    &[],
);

/// HTML §4.10.6 `HTMLButtonElement`.
pub(crate) const BUTTON: InterfaceDef = interface(
    "HTMLButtonElement",
    "HTMLElement",
    &[
        boolean!(BUTTON_I, "disabled", "disabled"),
        readonly!("form", button_form),
        accessor!("formAction", button_form_action_get, button_form_action_set),
        enumerated!(BUTTON_I, "formEnctype", "formenctype", &FORM_ENCTYPE),
        enumerated!(BUTTON_I, "formMethod", "formmethod", &FORM_METHOD),
        boolean!(BUTTON_I, "formNoValidate", "formnovalidate"),
        string!(BUTTON_I, "formTarget", "formtarget"),
        string!(BUTTON_I, "name", "name"),
        enumerated!(BUTTON_I, "type", "type", &BUTTON_TYPE),
        string!(BUTTON_I, "value", "value"),
    ],
    &[],
);

// ----------------------------------------------------------------------
// Input types and value modes
// ----------------------------------------------------------------------

/// The canonical `type` of an input.
fn input_type(doc: &Document, input: NodeId) -> &'static str {
    INPUT_TYPE.state(attr(doc, input, "type")).unwrap_or("text")
}

/// HTML §4.10.5 "value mode" of the `value` IDL attribute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ValueMode {
    Value,
    Default,
    DefaultOn,
    Filename,
}

fn value_mode(kind: &str) -> ValueMode {
    match kind {
        "hidden" | "submit" | "image" | "reset" | "button" => ValueMode::Default,
        "checkbox" | "radio" => ValueMode::DefaultOn,
        "file" => ValueMode::Filename,
        _ => ValueMode::Value,
    }
}

fn strip_newlines(value: &str) -> String {
    value.chars().filter(|&c| c != '\n' && c != '\r').collect()
}

fn trim_ascii_whitespace(value: &str) -> &str {
    value.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r'))
}

/// HTML §2.3.4.3 "valid floating-point number".
pub(crate) fn is_valid_float(value: &str) -> bool {
    let s = value.as_bytes();
    let mut i = 0;
    if s.first() == Some(&b'-') {
        i += 1;
    }
    let int_start = i;
    while s.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    let int_digits = i > int_start;
    let mut frac_digits = false;
    if s.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while s.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        frac_digits = i > start;
        if !frac_digits {
            return false;
        }
    }
    if !int_digits && !frac_digits {
        return false;
    }
    if matches!(s.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(s.get(i), Some(b'-' | b'+')) {
            i += 1;
        }
        let start = i;
        while s.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    i == s.len()
}

fn digits(s: &str, n: usize) -> Option<u32> {
    (s.len() == n && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => {
            29
        }
        _ => 28,
    }
}

/// HTML §2.3.5.1 "valid month string" body: year (four or more digits,
/// greater than zero) and month.
fn parse_month(value: &str) -> Option<(u32, u32)> {
    let (year, month) = value.rsplit_once('-')?;
    if year.len() < 4 || !year.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: u32 = year.parse().ok().filter(|&y| y > 0)?;
    let month = digits(month, 2).filter(|m| (1..=12).contains(m))?;
    Some((year, month))
}

/// HTML §2.3.5.2 "valid date string".
fn is_valid_date(value: &str) -> bool {
    let Some((ym, day)) = value.rsplit_once('-') else {
        return false;
    };
    let Some((year, month)) = parse_month(ym) else {
        return false;
    };
    digits(day, 2).is_some_and(|d| d >= 1 && d <= days_in_month(year, month))
}

/// HTML §2.3.5.8 "valid week string" (week 53 only in years that have
/// one: those starting on a Thursday, or leap years starting on a
/// Wednesday).
fn is_valid_week(value: &str) -> bool {
    let Some((year, week)) = value.split_once("-W") else {
        return false;
    };
    if year.len() < 4 || !year.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Some(year) = year.parse::<u32>().ok().filter(|&y| y > 0) else {
        return false;
    };
    let Some(week) = digits(week, 2) else {
        return false;
    };
    // Day of the week of 1 January (0 = Sunday), Gauss's algorithm.
    let y = year - 1;
    let jan1 = (1 + 5 * (y % 4) + 4 * (y % 100) + 6 * (y % 400)) % 7;
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let weeks = if jan1 == 4 || (leap && jan1 == 3) {
        53
    } else {
        52
    };
    (1..=weeks).contains(&week)
}

/// HTML §2.3.5.4 "valid time string".
fn is_valid_time(value: &str) -> bool {
    let mut parts = value.splitn(3, ':');
    let (Some(h), Some(m)) = (parts.next(), parts.next()) else {
        return false;
    };
    if !digits(h, 2).is_some_and(|h| h <= 23) || !digits(m, 2).is_some_and(|m| m <= 59) {
        return false;
    }
    let Some(seconds) = parts.next() else {
        return true;
    };
    let (whole, fraction) = match seconds.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (seconds, None),
    };
    digits(whole, 2).is_some_and(|s| s <= 59)
        && fraction
            .is_none_or(|f| (1..=3).contains(&f.len()) && f.bytes().all(|b| b.is_ascii_digit()))
}

/// HTML §2.3.5.5 "valid normalized local date and time string" of a valid
/// local date and time string (`None` if invalid): a `T` separator and the
/// shortest time form.
fn normalize_local_datetime(value: &str) -> Option<String> {
    let (date, time) = value.split_once(['T', ' '])?;
    if !is_valid_date(date) || !is_valid_time(time) {
        return None;
    }
    let mut time = time.to_string();
    if let Some((whole, fraction)) = time.clone().split_once('.') {
        let trimmed = fraction.trim_end_matches('0');
        time = if trimmed.is_empty() {
            whole.to_string()
        } else {
            format!("{whole}.{trimmed}")
        };
    }
    if time.len() == 8 && time.ends_with(":00") {
        time.truncate(5);
    }
    Some(format!("{date}T{time}"))
}

/// HTML §4.10.5 "value sanitization algorithm" of input type `kind`.
fn sanitize(doc: &Document, input: NodeId, kind: &str, value: &str) -> String {
    match kind {
        "text" | "search" | "tel" | "password" => strip_newlines(value),
        "url" => trim_ascii_whitespace(&strip_newlines(value)).to_string(),
        "email" => {
            let value = strip_newlines(value);
            if attr(doc, input, "multiple").is_some() {
                value
                    .split(',')
                    .map(trim_ascii_whitespace)
                    .collect::<Vec<_>>()
                    .join(",")
            } else {
                trim_ascii_whitespace(&value).to_string()
            }
        }
        "number" => {
            if is_valid_float(value) {
                value.to_string()
            } else {
                String::new()
            }
        }
        "range" => sanitize_range(doc, input, value),
        "color" => {
            let valid = value.len() == 7
                && value.starts_with('#')
                && value[1..].bytes().all(|b| b.is_ascii_hexdigit());
            if valid {
                value.to_ascii_lowercase()
            } else {
                "#000000".to_string()
            }
        }
        "date" => keep_if(value, is_valid_date(value)),
        "month" => keep_if(value, parse_month(value).is_some()),
        "week" => keep_if(value, is_valid_week(value)),
        "time" => keep_if(value, is_valid_time(value)),
        "datetime-local" => normalize_local_datetime(value).unwrap_or_default(),
        _ => value.to_string(),
    }
}

fn keep_if(value: &str, valid: bool) -> String {
    if valid {
        value.to_string()
    } else {
        String::new()
    }
}

/// HTML §4.10.5.1.13 range sanitization: an invalid value becomes the
/// default value (the midpoint of the range); valid values are clamped to
/// [min, max].
fn sanitize_range(doc: &Document, input: NodeId, value: &str) -> String {
    let bound = |name: &str, default: f64| {
        attr(doc, input, name)
            .filter(|v| is_valid_float(v))
            .and_then(reflect::parse_float)
            .unwrap_or(default)
    };
    let min = bound("min", 0.0);
    let max = bound("max", 100.0);
    let max = if max < min { min } else { max };
    let number = if is_valid_float(value) {
        reflect::parse_float(value).unwrap_or(min)
    } else {
        min + (max - min) / 2.0
    };
    let clamped = number.clamp(min, max);
    format_number(clamped)
}

/// The shortest decimal representation of a finite number (the "best
/// representation" HTML asks for), without engine help.
fn format_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

// ----------------------------------------------------------------------
// value
// ----------------------------------------------------------------------

/// The element's dirty value, if its dirty value flag is set.
fn dirty_value(realm: &mut dyn Realm, element: NodeId) -> Result<Option<String>, Throw> {
    Ok(host(realm)?
        .bindings
        .html
        .values
        .borrow()
        .get(&element)
        .cloned())
}

/// Set `element`'s value and its dirty value flag.
fn set_dirty_value(realm: &mut dyn Realm, element: NodeId, value: String) -> Result<(), Throw> {
    host(realm)?
        .bindings
        .html
        .values
        .borrow_mut()
        .insert(element, value);
    set_state_bit(realm, element, ElementState::DIRTY_VALUE, true)
}

fn input_value_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let input = this_element(realm, args, INPUT_I)?;
    let dirty = dirty_value(realm, input)?;
    let value = with_doc(realm, |doc| {
        let kind = input_type(doc, input);
        match value_mode(kind) {
            ValueMode::Value => {
                let raw = dirty
                    .as_deref()
                    .unwrap_or_else(|| attr(doc, input, "value").unwrap_or(""));
                sanitize(doc, input, kind, raw)
            }
            ValueMode::Default => attr(doc, input, "value").unwrap_or("").to_string(),
            ValueMode::DefaultOn => attr(doc, input, "value").unwrap_or("on").to_string(),
            // No files are ever selected (file selection is Milestone 5).
            ValueMode::Filename => String::new(),
        }
    })?;
    Ok(value.into())
}

fn input_value_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let input = this_element(realm, args, INPUT_I)?;
    let value = webidl::dom_string_null_empty(realm, args.arg(0))?;
    let (mode, sanitized) = with_doc(realm, |doc| {
        let kind = input_type(doc, input);
        (value_mode(kind), sanitize(doc, input, kind, &value))
    })?;
    match mode {
        ValueMode::Value => set_dirty_value(realm, input, sanitized)?,
        ValueMode::Default | ValueMode::DefaultOn => {
            reflect::set_attr(realm, input, "value", value)?;
        }
        ValueMode::Filename => {
            if !value.is_empty() {
                return Err(dom_exception(
                    realm,
                    "InvalidStateError",
                    "A file input's value can only be set to the empty string.",
                ));
            }
        }
    }
    Ok(Value::Undefined)
}

fn input_files(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_element(realm, args, INPUT_I)?;
    Ok(Value::Null)
}

fn input_form(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, INPUT_I)?;
    form_value(realm, element)
}

fn input_form_action_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, INPUT_I)?;
    action_url(realm, element, "formaction")
}

fn input_form_action_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect::set_string(realm, args, INPUT_I, "formaction")
}

/// HTML §4.10.5 `list`: the `datalist` the `list` attribute names, if the
/// attribute applies to the input's type.
fn input_list(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let input = this_element(realm, args, INPUT_I)?;
    let list = with_doc(realm, |doc| {
        let applies = !matches!(
            input_type(doc, input),
            "hidden"
                | "password"
                | "checkbox"
                | "radio"
                | "file"
                | "submit"
                | "image"
                | "reset"
                | "button"
        );
        let id = attr(doc, input, "list").filter(|_| applies)?;
        doc.get_element_by_id(tree_root(doc, input), id)
            .filter(|&d| doc.is_html_element(d, &atoms::DATALIST))
    })?;
    wrap::node_value(realm, list)
}

fn indeterminate_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let input = this_element(realm, args, INPUT_I)?;
    let on = with_doc(realm, |doc| {
        doc.element(input)
            .is_some_and(|e| e.state.contains(ElementState::INDETERMINATE))
    })?;
    Ok(on.into())
}

fn indeterminate_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let input = this_element(realm, args, INPUT_I)?;
    let on = webidl::boolean(args.arg(0));
    set_state_bit(realm, input, ElementState::INDETERMINATE, on)?;
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// Checkedness
// ----------------------------------------------------------------------

/// HTML §4.10.5 checkedness of `input`: script-set (dirty) checkedness,
/// else the `checked` attribute.
pub(crate) fn checkedness(realm: &mut dyn Realm, input: NodeId) -> Result<bool, Throw> {
    let stored = host(realm)?
        .bindings
        .html
        .checkedness
        .borrow()
        .get(&input)
        .copied();
    match stored {
        Some((checked, _)) => Ok(checked),
        None => super::has(realm, input, "checked"),
    }
}

/// Make the `CHECKED` state bit (checkedness differing from the `checked`
/// attribute, as the style system reads it) match `checked`.
fn sync_checked_bit(realm: &mut dyn Realm, input: NodeId, checked: bool) -> Result<(), Throw> {
    let attribute = super::has(realm, input, "checked")?;
    set_state_bit(realm, input, ElementState::CHECKED, checked != attribute)
}

/// HTML "Radio Button state (type=radio)", "radio button group": the other radio buttons with
/// the same form owner, tree and non-empty name.
fn radio_group(doc: &Document, radio: NodeId) -> Vec<NodeId> {
    let Some(name) = attr(doc, radio, "name").filter(|n| !n.is_empty()) else {
        return Vec::new();
    };
    let owner = form_owner(doc, radio);
    doc.descendants(tree_root(doc, radio))
        .filter(|&n| {
            n != radio
                && doc.is_html_element(n, &atoms::INPUT)
                && input_type(doc, n) == "radio"
                && attr(doc, n, "name") == Some(name)
                && form_owner(doc, n) == owner
        })
        .collect()
}

/// Set `input`'s checkedness (and, if `dirty`, its dirty checkedness
/// flag); checking a radio button unchecks the rest of its group.
pub(crate) fn set_checkedness(
    realm: &mut dyn Realm,
    input: NodeId,
    checked: bool,
    dirty: bool,
) -> Result<(), Throw> {
    let host = host(realm)?;
    {
        let mut map = host.bindings.html.checkedness.borrow_mut();
        let was_dirty = map.get(&input).is_some_and(|&(_, d)| d);
        map.insert(input, (checked, dirty || was_dirty));
    }
    sync_checked_bit(realm, input, checked)?;
    if !checked {
        return Ok(());
    }
    let others = with_doc(realm, |doc| {
        if input_type(doc, input) == "radio" {
            radio_group(doc, input)
        } else {
            Vec::new()
        }
    })?;
    for other in others {
        if !checkedness(realm, other)? {
            continue;
        }
        {
            let mut map = host.bindings.html.checkedness.borrow_mut();
            let was_dirty = map.get(&other).is_some_and(|&(_, d)| d);
            map.insert(other, (false, was_dirty));
        }
        sync_checked_bit(realm, other, false)?;
    }
    Ok(())
}

fn checked_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let input = this_element(realm, args, INPUT_I)?;
    Ok(checkedness(realm, input)?.into())
}

fn checked_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let input = this_element(realm, args, INPUT_I)?;
    let checked = webidl::boolean(args.arg(0));
    set_checkedness(realm, input, checked, true)?;
    Ok(Value::Undefined)
}

/// The `checked` attribute changed: without dirty checkedness the
/// checkedness follows it.
pub(crate) fn checked_attribute_changed(realm: &mut dyn Realm, input: NodeId) -> Result<(), Throw> {
    if !with_doc(realm, |doc| doc.is_html_element(input, &atoms::INPUT))? {
        return Ok(());
    }
    let host = host(realm)?;
    let dirty = host
        .bindings
        .html
        .checkedness
        .borrow()
        .get(&input)
        .is_some_and(|&(_, d)| d);
    if dirty {
        let checked = checkedness(realm, input)?;
        return sync_checked_bit(realm, input, checked);
    }
    host.bindings.html.checkedness.borrow_mut().remove(&input);
    let checked = super::has(realm, input, "checked")?;
    if checked {
        set_checkedness(realm, input, true, false)
    } else {
        sync_checked_bit(realm, input, false)
    }
}

// ----------------------------------------------------------------------
// textarea, button
// ----------------------------------------------------------------------

fn textarea_form(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, TEXTAREA_I)?;
    form_value(realm, element)
}

fn textarea_type(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_element(realm, args, TEXTAREA_I)?;
    Ok(Value::from("textarea"))
}

/// HTML §4.10.11 `defaultValue`: the child text content.
fn textarea_default_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    text::child_text(realm, args, TEXTAREA_I)
}

fn textarea_default_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    text::replace_all_text(realm, args, TEXTAREA_I)
}

/// Normalize line breaks to LF (the textarea's API value).
fn normalize_newlines(value: &str) -> String {
    value.replace("\r\n", "\n").replace('\r', "\n")
}

/// HTML §4.10.11 the API value: the raw value (dirty, else the child
/// text content) with newlines normalized.
fn textarea_api_value(realm: &mut dyn Realm, element: NodeId) -> Result<String, Throw> {
    let raw = match dirty_value(realm, element)? {
        Some(v) => v,
        None => with_doc(realm, |doc| text::child_text_content(doc, element))?,
    };
    Ok(normalize_newlines(&raw))
}

fn textarea_value_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, TEXTAREA_I)?;
    Ok(textarea_api_value(realm, element)?.into())
}

fn textarea_value_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, TEXTAREA_I)?;
    let value = webidl::dom_string_null_empty(realm, args.arg(0))?;
    set_dirty_value(realm, element, value)?;
    Ok(Value::Undefined)
}

/// `textLength`: the API value's length in UTF-16 code units.
fn textarea_text_length(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, TEXTAREA_I)?;
    let value = textarea_api_value(realm, element)?;
    Ok(Value::Number(value.encode_utf16().count() as f64))
}

fn button_form(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, BUTTON_I)?;
    form_value(realm, element)
}

fn button_form_action_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, BUTTON_I)?;
    action_url(realm, element, "formaction")
}

fn button_form_action_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect::set_string(realm, args, BUTTON_I, "formaction")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floating_point_validity() {
        for ok in ["0", "-1.5", ".5", "1e10", "1E-3", "12.25e+2"] {
            assert!(is_valid_float(ok), "{ok}");
        }
        for bad in ["", "+1", "1.", "-", "1e", " 1", "1 ", "0x10", "--1"] {
            assert!(!is_valid_float(bad), "{bad}");
        }
    }

    #[test]
    fn date_and_time_microsyntaxes() {
        assert!(is_valid_date("2024-02-29"));
        assert!(!is_valid_date("2023-02-29"));
        assert!(!is_valid_date("0000-01-01"));
        assert!(is_valid_date("12345-12-31"));
        assert!(parse_month("2024-12").is_some());
        assert!(parse_month("2024-13").is_none());
        assert!(is_valid_week("2020-W53"));
        assert!(!is_valid_week("2021-W53"));
        assert!(is_valid_time("23:59:59.999"));
        assert!(!is_valid_time("24:00"));
        assert_eq!(
            normalize_local_datetime("2024-01-02 03:04:00").as_deref(),
            Some("2024-01-02T03:04")
        );
        assert_eq!(
            normalize_local_datetime("2024-01-02T03:04:05.500").as_deref(),
            Some("2024-01-02T03:04:05.5")
        );
        assert_eq!(normalize_local_datetime("2024-01-02"), None);
    }
}
