//! `FormData` (XMLHttpRequest Standard §4) and "constructing the entry
//! list" of a form (HTML §4.10.21.4); the `multipart/form-data` coding is
//! in [`multipart`].
//!
//! Not implemented: the `formdata` event (there is no `FormDataEvent`
//! class), so `new FormData(form)` fires nothing and cannot be re-entered.
//! Controls whose directionality is `auto` count as `ltr` for `dirname`,
//! and no file input has files (file selection is a later milestone), so
//! each contributes the empty file the HTML Standard prescribes.

pub(crate) mod multipart;

use std::cell::RefCell;
use std::rc::Rc;

use ferrite_dom::{Document, Namespace, NodeId, atoms};
use ferrite_net::{Bytes, MimeType};
use ferrite_script::{
    CallArgs, ErrorKind, HostData, InterfaceDef, MethodDef, Object, Realm, Throw, Value,
};

use super::blob::{MAX_BLOB_BYTES, blob_data, new_file, now_millis};
use super::body::prototype_from;
use super::dom_exception::dom_exception;
use super::html_elements::forms::controls::{
    input_type, input_value, is_checked, textarea_api_value,
};
use super::html_elements::forms::select::{option_disabled, option_value, selected_options};
use super::html_elements::forms::{form_owner, tree_root};
use super::html_elements::reflect::attr;
use super::iterable::{PairIterable, define_pair_iterable};
use super::webidl::{data_of, dom_string, require_args, this_data};
use super::with_doc;
use super::wrap::node_of;

/// One entry of an entry list (XMLHttpRequest Standard §4.3): a name and
/// a string or a `File`.
#[derive(Clone)]
pub(crate) struct Entry {
    pub name: String,
    pub value: EntryValue,
}

/// An entry's value.
#[derive(Clone)]
pub(crate) enum EntryValue {
    Text(String),
    /// A `File` object.
    File(Object),
}

impl EntryValue {
    fn to_value(&self) -> Value {
        match self {
            EntryValue::Text(text) => Value::String(text.clone()),
            EntryValue::File(file) => Value::Object(file.clone()),
        }
    }
}

/// The state of a `FormData`: its entry list.
pub(crate) struct FormDataData {
    entries: RefCell<Vec<Entry>>,
}

/// A new `FormData` holding `entries`.
pub(crate) fn new_form_data(
    realm: &mut dyn Realm,
    proto: Option<&Object>,
    entries: Vec<Entry>,
) -> Result<Object, Throw> {
    let data = Rc::new(FormDataData {
        entries: RefCell::new(entries),
    });
    match proto {
        Some(proto) => Ok(realm.new_platform_object_with_proto(proto, data)),
        None => realm.new_platform_object("FormData", data),
    }
}

/// The entries of the `FormData` `value` is, if it is one.
pub(crate) fn entries_of(realm: &dyn Realm, value: &Value) -> Option<Vec<Entry>> {
    let data = data_of::<FormDataData>(realm, value)?;
    let entries = data.entries.borrow().clone();
    Some(entries)
}

/// The `multipart/form-data` body of `entries` and its boundary (Fetch
/// §5.1 "extract a body" for a `FormData`). RangeError beyond 1 GiB.
pub(crate) fn encode_multipart(
    realm: &mut dyn Realm,
    entries: &[Entry],
) -> Result<(Vec<u8>, String), Throw> {
    let mut fields = Vec::with_capacity(entries.len());
    for entry in entries {
        let name = entry.name.clone();
        fields.push(match &entry.value {
            EntryValue::Text(value) => multipart::Field::Text {
                name,
                value: value.clone(),
            },
            EntryValue::File(file) => {
                let Some(blob) = blob_data(realm, &Value::Object(file.clone())) else {
                    return Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"));
                };
                multipart::Field::File {
                    name,
                    filename: blob
                        .file
                        .as_ref()
                        .map(|f| f.name.clone())
                        .unwrap_or_default(),
                    content_type: blob.content_type.clone(),
                    bytes: blob.bytes.clone(),
                }
            }
        });
    }
    let boundary = multipart::random_boundary();
    match multipart::encode(&fields, &boundary, MAX_BLOB_BYTES) {
        Some(body) => Ok((body, boundary)),
        None => Err(realm.new_error(
            ErrorKind::RangeError,
            "The form data would be larger than 1 GiB.",
        )),
    }
}

/// Parse a received body as form data (Fetch §5.2 "package data"
/// `FormData`): `multipart/form-data` or
/// `application/x-www-form-urlencoded`; TypeError for anything else or a
/// body that is not well formed.
pub(crate) fn parse_body(
    realm: &mut dyn Realm,
    bytes: &Bytes,
    mime: Option<&MimeType>,
) -> Result<Object, Throw> {
    let essence = mime.map(MimeType::essence).unwrap_or_default();
    let entries = match essence.as_str() {
        "multipart/form-data" => {
            let boundary = mime.and_then(|mime| mime.parameter("boundary"));
            let parts = boundary.and_then(|boundary| multipart::parse(bytes, boundary));
            let Some(parts) = parts else {
                return Err(realm.new_error(
                    ErrorKind::TypeError,
                    "The body is not valid multipart/form-data.",
                ));
            };
            let mut entries = Vec::with_capacity(parts.len());
            for part in parts {
                let value = match part.filename {
                    Some(filename) => EntryValue::File(new_file(
                        realm,
                        part.body,
                        &part.content_type,
                        filename,
                        now_millis(),
                    )?),
                    None => EntryValue::Text(
                        encoding_rs::UTF_8
                            .decode_without_bom_handling(&part.body)
                            .0
                            .into_owned(),
                    ),
                };
                entries.push(Entry {
                    name: part.name,
                    value,
                });
            }
            entries
        }
        "application/x-www-form-urlencoded" => url::form_urlencoded::parse(bytes)
            .map(|(name, value)| Entry {
                name: name.into_owned(),
                value: EntryValue::Text(value.into_owned()),
            })
            .collect(),
        _ => {
            return Err(realm.new_error(
                ErrorKind::TypeError,
                "The body is neither multipart/form-data nor application/x-www-form-urlencoded.",
            ));
        }
    };
    new_form_data(realm, None, entries)
}

// ----------------------------------------------------------------------
// Constructing the entry list of a form
// ----------------------------------------------------------------------

/// A kind of control that contributes entries.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A `button` element.
    Button,
    /// An `input` of this canonical type.
    Input(&'static str),
    Select,
    Textarea,
}

/// A control whose entries are to be made, with the attributes read while
/// the document was borrowed.
struct Field {
    node: NodeId,
    kind: Kind,
    name: String,
    /// The `dirname` attribute, and the control's directionality.
    dirname: Option<(String, &'static str)>,
}

/// HTML §4.10.18.3: a submit button of a form: a `button` whose type is
/// not reset or button, or an `input` of type submit or image.
fn is_submit_button(doc: &Document, node: NodeId) -> bool {
    if doc.is_html_element(node, &atoms::BUTTON) {
        return !attr(doc, node, "type")
            .is_some_and(|t| t.eq_ignore_ascii_case("reset") || t.eq_ignore_ascii_case("button"));
    }
    doc.is_html_element(node, &atoms::INPUT) && matches!(input_type(doc, node), "submit" | "image")
}

/// The directionality `ltr` or `rtl` of `node`: its own or the nearest
/// ancestor's `dir`, else `ltr`.
fn direction(doc: &Document, node: NodeId) -> &'static str {
    for ancestor in doc.ancestors(node) {
        match attr(doc, ancestor, "dir") {
            Some(d) if d.eq_ignore_ascii_case("rtl") => return "rtl",
            Some(d) if d.eq_ignore_ascii_case("ltr") => return "ltr",
            _ => {}
        }
    }
    "ltr"
}

/// The submittable elements of `form`'s tree whose form owner is `form`
/// and that take part in the entry list at all: not inside a `datalist`,
/// not disabled (HTML §4.10.21.4 step 5.1).
fn gather(doc: &Document, form: NodeId) -> Vec<Field> {
    let root = tree_root(doc, form);
    let mut fields = Vec::new();
    let mut legends = ferrite_css::matching::FirstLegends::new();
    for node in doc.descendants(root) {
        let Some(element) = doc.element(node) else {
            continue;
        };
        if element.name.ns != Namespace::Html {
            continue;
        }
        let kind = match element.name.local.as_str() {
            "button" => Kind::Button,
            "input" => Kind::Input(input_type(doc, node)),
            "select" => Kind::Select,
            "textarea" => Kind::Textarea,
            _ => continue,
        };
        if form_owner(doc, node) != Some(form)
            || doc
                .ancestors(node)
                .skip(1)
                .any(|a| doc.is_html_element(a, &atoms::DATALIST))
            || ferrite_css::matching::is_disabled_cached(doc, node, element, &mut legends)
        {
            continue;
        }
        let dirname = attr(doc, node, "dirname")
            .filter(|d| !d.is_empty())
            .filter(|_| {
                matches!(
                    kind,
                    Kind::Textarea | Kind::Input("text" | "search" | "tel" | "url" | "email")
                )
            })
            .map(|d| (d.to_string(), direction(doc, node)));
        fields.push(Field {
            node,
            kind,
            name: attr(doc, node, "name").unwrap_or("").to_string(),
            dirname,
        });
    }
    fields
}

/// HTML §4.10.21.4 "constructing the entry list" for `form` with
/// `submitter`, whose type and form owner the caller checked.
fn construct_entry_list(
    realm: &mut dyn Realm,
    form: NodeId,
    submitter: Option<NodeId>,
) -> Result<Vec<Entry>, Throw> {
    let fields = with_doc(realm, |doc| gather(doc, form))?;
    let mut entries = Vec::new();
    let text = |name: &str, value: String| Entry {
        name: name.to_string(),
        value: EntryValue::Text(value),
    };
    for field in fields {
        let is_submitter = submitter == Some(field.node);
        let named = !field.name.is_empty();
        match field.kind {
            // Buttons contribute only when they are the submitter.
            Kind::Button | Kind::Input("submit" | "image" | "reset" | "button")
                if !is_submitter => {}
            Kind::Input("image") => {
                // The selected coordinate of a script-submitted form is (0, 0).
                let prefix = if named {
                    format!("{}.", field.name)
                } else {
                    String::new()
                };
                entries.push(text(&format!("{prefix}x"), "0".to_string()));
                entries.push(text(&format!("{prefix}y"), "0".to_string()));
            }
            _ if !named => {}
            Kind::Button => {
                let value = with_doc(realm, |doc| {
                    attr(doc, field.node, "value").unwrap_or("").to_string()
                })?;
                entries.push(text(&field.name, value));
            }
            Kind::Select => {
                let options = selected_options(realm, field.node)?;
                let values = with_doc(realm, |doc| {
                    options
                        .iter()
                        .filter(|&&o| !option_disabled(doc, o))
                        .map(|&o| option_value(doc, o))
                        .collect::<Vec<_>>()
                })?;
                entries.extend(values.into_iter().map(|v| text(&field.name, v)));
            }
            Kind::Textarea => {
                let value = textarea_api_value(realm, field.node)?;
                entries.push(text(&field.name, value));
                if let Some((dirname, dir)) = &field.dirname {
                    entries.push(text(dirname, (*dir).to_string()));
                }
            }
            Kind::Input("checkbox" | "radio") => {
                if with_doc(realm, |doc| is_checked(doc, field.node))? {
                    let value = input_value(realm, field.node)?;
                    entries.push(text(&field.name, value));
                }
            }
            Kind::Input("file") => {
                // No file is ever selected: the prescribed empty file.
                let file = new_file(
                    realm,
                    Bytes::new(),
                    "application/octet-stream",
                    String::new(),
                    now_millis(),
                )?;
                entries.push(Entry {
                    name: field.name,
                    value: EntryValue::File(file),
                });
            }
            Kind::Input(kind) => {
                let value = if kind == "hidden" && field.name.eq_ignore_ascii_case("_charset_") {
                    "UTF-8".to_string()
                } else {
                    input_value(realm, field.node)?
                };
                entries.push(text(&field.name, value));
                if let Some((dirname, dir)) = &field.dirname {
                    entries.push(text(dirname, (*dir).to_string()));
                }
            }
        }
    }
    Ok(entries)
}

/// The `HTMLFormElement` argument `form`, TypeError otherwise.
fn form_argument(realm: &mut dyn Realm, value: &Value) -> Result<NodeId, Throw> {
    let form = node_of(realm, value).filter(|&node| {
        with_doc(realm, |doc| doc.is_html_element(node, &atoms::FORM)).unwrap_or(false)
    });
    form.ok_or_else(|| {
        realm.new_error(
            ErrorKind::TypeError,
            "Failed to construct 'FormData': parameter 1 is not of type 'HTMLFormElement'.",
        )
    })
}

/// The `submitter` argument, an `HTMLElement` or null.
fn submitter_argument(realm: &mut dyn Realm, value: &Value) -> Result<Option<NodeId>, Throw> {
    if value.is_nullish() {
        return Ok(None);
    }
    let element = node_of(realm, value).filter(|&node| {
        with_doc(realm, |doc| {
            doc.element(node)
                .is_some_and(|e| e.name.ns == Namespace::Html)
        })
        .unwrap_or(false)
    });
    match element {
        Some(node) => Ok(Some(node)),
        None => Err(realm.new_error(
            ErrorKind::TypeError,
            "Failed to construct 'FormData': parameter 2 is not of type 'HTMLElement'.",
        )),
    }
}

/// `new FormData(form, submitter)` (XMLHttpRequest Standard §4.3).
fn construct(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let mut entries = Vec::new();
    if !args.arg(0).is_undefined() {
        let form = form_argument(realm, args.arg(0))?;
        let submitter = submitter_argument(realm, args.arg(1))?;
        if let Some(submitter) = submitter {
            if !with_doc(realm, |doc| is_submit_button(doc, submitter))? {
                return Err(realm.new_error(
                    ErrorKind::TypeError,
                    "Failed to construct 'FormData': The specified element is not a submit button.",
                ));
            }
            if with_doc(realm, |doc| form_owner(doc, submitter))? != Some(form) {
                return Err(dom_exception(
                    realm,
                    "NotFoundError",
                    "The specified element is not owned by this form element.",
                ));
            }
        }
        entries = construct_entry_list(realm, form, submitter)?;
    }
    let proto = prototype_from(realm, args, "FormData")?;
    Ok(new_form_data(realm, proto.as_ref(), entries)?.into())
}

// ----------------------------------------------------------------------
// Members
// ----------------------------------------------------------------------

/// XMLHttpRequest Standard §4.3 "create an entry": `name` and the
/// `value` and `filename` arguments of `append()` and `set()`, which are
/// `(name, USVString value)` or `(name, Blob blobValue, filename)`; a blob
/// that is not a file becomes a `File` named "blob", and a file or blob
/// with a filename becomes a file with that name.
fn entry_from_args(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    operation: &str,
) -> Result<Entry, Throw> {
    require_args(realm, args, 2, operation)?;
    let name = dom_string(realm, args.arg(0))?;
    let Some(blob) = blob_data(realm, args.arg(1)) else {
        if args.args.len() >= 3 {
            let message = format!(
                "Failed to execute '{operation}' on 'FormData': parameter 2 is not of type 'Blob'."
            );
            return Err(realm.new_error(ErrorKind::TypeError, &message));
        }
        let value = dom_string(realm, args.arg(1))?;
        return Ok(Entry {
            name,
            value: EntryValue::Text(value),
        });
    };
    let filename = match args.arg(2) {
        Value::Undefined => None,
        v => Some(dom_string(realm, v)?),
    };
    let file = match (&blob.file, filename, args.arg(1)) {
        (Some(_), None, Value::Object(file)) => file.clone(),
        (file, filename, _) => {
            let filename = filename
                .or_else(|| file.as_ref().map(|f| f.name.clone()))
                .unwrap_or_else(|| "blob".to_string());
            let last_modified = file.as_ref().map_or_else(now_millis, |f| f.last_modified);
            new_file(
                realm,
                blob.bytes.clone(),
                &blob.content_type,
                filename,
                last_modified,
            )?
        }
    };
    Ok(Entry {
        name,
        value: EntryValue::File(file),
    })
}

fn form_append(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<FormDataData>(realm, args)?;
    let entry = entry_from_args(realm, args, "append")?;
    data.entries.borrow_mut().push(entry);
    Ok(Value::Undefined)
}

fn form_delete(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<FormDataData>(realm, args)?;
    require_args(realm, args, 1, "delete")?;
    let name = dom_string(realm, args.arg(0))?;
    data.entries.borrow_mut().retain(|e| e.name != name);
    Ok(Value::Undefined)
}

fn form_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<FormDataData>(realm, args)?;
    require_args(realm, args, 1, "get")?;
    let name = dom_string(realm, args.arg(0))?;
    let value = data
        .entries
        .borrow()
        .iter()
        .find(|e| e.name == name)
        .map(|e| e.value.to_value());
    Ok(value.unwrap_or(Value::Null))
}

fn form_get_all(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<FormDataData>(realm, args)?;
    require_args(realm, args, 1, "getAll")?;
    let name = dom_string(realm, args.arg(0))?;
    let values: Vec<Value> = data
        .entries
        .borrow()
        .iter()
        .filter(|e| e.name == name)
        .map(|e| e.value.to_value())
        .collect();
    Ok(realm.new_array(values).into())
}

fn form_has(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<FormDataData>(realm, args)?;
    require_args(realm, args, 1, "has")?;
    let name = dom_string(realm, args.arg(0))?;
    let found = data.entries.borrow().iter().any(|e| e.name == name);
    Ok(found.into())
}

/// `set()`: replace the first entry named `name` in place and drop the
/// others; append when there is none.
fn form_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<FormDataData>(realm, args)?;
    let entry = entry_from_args(realm, args, "set")?;
    let mut entries = data.entries.borrow_mut();
    match entries.iter().position(|e| e.name == entry.name) {
        Some(first) => {
            let name = entry.name.clone();
            entries[first] = entry;
            let mut index = 0;
            entries.retain(|e| {
                index += 1;
                index - 1 == first || e.name != name
            });
        }
        None => entries.push(entry),
    }
    Ok(Value::Undefined)
}

const FORM_DATA: InterfaceDef = InterfaceDef {
    name: "FormData",
    parent: None,
    constructor: Some(construct),
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "append",
            length: 2,
            f: form_append,
        },
        MethodDef {
            name: "delete",
            length: 1,
            f: form_delete,
        },
        MethodDef {
            name: "get",
            length: 1,
            f: form_get,
        },
        MethodDef {
            name: "getAll",
            length: 1,
            f: form_get_all,
        },
        MethodDef {
            name: "has",
            length: 1,
            f: form_has,
        },
        MethodDef {
            name: "set",
            length: 2,
            f: form_set,
        },
    ],
    attributes: &[],
    constants: &[],
    static_methods: &[],
    global: true,
};

static FORM_DATA_ITERABLE: PairIterable = PairIterable {
    interface: "FormData",
    iterator_tag: "FormData Iterator",
    implements: |data: &HostData| data.is::<FormDataData>(),
    pair: |_, data, index| {
        let pair = data
            .downcast_ref::<FormDataData>()
            .and_then(|form| form.entries.borrow().get(index).cloned());
        Ok(pair.map(|e| (Value::String(e.name.clone()), e.value.to_value())))
    },
};

/// Define `FormData`.
pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&FORM_DATA)?;
    define_pair_iterable(realm, &FORM_DATA_ITERABLE)
}
