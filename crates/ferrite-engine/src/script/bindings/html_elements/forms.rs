//! Forms (HTML §4.10): `HTMLFormElement` with its controls collection and
//! named properties, `label`, `fieldset`, `legend`, `output`, `progress`,
//! `meter`, `datalist`, and the form owner (HTML §4.10.17.3). Text
//! controls live in [`controls`], `select` and its options in [`select`].
//!
//! State model (Milestone 4): checkedness, selectedness and dirty values
//! live in [`super::HtmlState`], keyed by element, with the DOM's
//! [`ElementState`] bits kept in step so selectors (`:checked`,
//! `:indeterminate`, `:placeholder-shown`) see script changes. Editing
//! and rendering of control values is Milestone 5 (forms).

pub(crate) mod controls;
pub(crate) mod select;

use ferrite_dom::{Document, ElementState, Namespace, NodeId, atoms};
use ferrite_script::{
    CallArgs, ErrorKind, HostData, InterfaceDef, LegacyHooks, Object, Realm, Throw, Value,
};

use super::super::collections::{self, Filter};
use super::super::wrap::NodeRef;
use super::super::{host, webidl, with_doc, with_page, wrap};
use super::reflect::{self, Enumerated, attr, has_attr, read_attr, this_element};
use super::{CollectionKind, interface, text};

pub(crate) use controls::{BUTTON, INPUT, TEXTAREA};
pub(crate) use select::{DATALIST, OPTGROUP, OPTION, OPTION_FACTORY, SELECT, SELECT_HOOKS};

const FORM_I: &str = "HTMLFormElement";

/// HTML §4.10.3 `enctype`/`formEnctype` keywords.
pub(crate) const ENCTYPE: Enumerated = Enumerated {
    keywords: &[
        (
            "application/x-www-form-urlencoded",
            "application/x-www-form-urlencoded",
        ),
        ("multipart/form-data", "multipart/form-data"),
        ("text/plain", "text/plain"),
    ],
    missing: Some("application/x-www-form-urlencoded"),
    invalid: Some("application/x-www-form-urlencoded"),
    empty: None,
};

/// HTML §4.10.3 `method` keywords.
pub(crate) const METHOD: Enumerated = Enumerated {
    keywords: &[("get", "get"), ("post", "post"), ("dialog", "dialog")],
    missing: Some("get"),
    invalid: Some("get"),
    empty: None,
};

/// HTML §4.10.18.6 form `autocomplete` (on/off).
const FORM_AUTOCOMPLETE: Enumerated = Enumerated {
    keywords: &[("on", "on"), ("off", "off")],
    missing: Some("on"),
    invalid: Some("on"),
    empty: None,
};

/// HTML §4.10.3 `HTMLFormElement` (submission — `submit()`,
/// `requestSubmit()`, `reset()` — and constraint validation are Milestone
/// 5, so those members are absent).
pub(crate) const FORM: InterfaceDef = interface(
    "HTMLFormElement",
    "HTMLElement",
    &[
        string!(FORM_I, "acceptCharset", "accept-charset"),
        accessor!("action", form_action_get, form_action_set),
        enumerated!(FORM_I, "autocomplete", "autocomplete", &FORM_AUTOCOMPLETE),
        enumerated!(FORM_I, "enctype", "enctype", &ENCTYPE),
        enumerated!(FORM_I, "encoding", "enctype", &ENCTYPE),
        enumerated!(FORM_I, "method", "method", &METHOD),
        string!(FORM_I, "name", "name"),
        boolean!(FORM_I, "noValidate", "novalidate"),
        string!(FORM_I, "target", "target"),
        string!(FORM_I, "rel", "rel"),
        tokens!(
            FORM_I,
            "relList",
            "rel",
            Some(super::reflect::ANCHOR_REL_SUPPORTED)
        ),
        readonly!("elements", form_elements),
        readonly!("length", form_length),
    ],
    &[],
);

const LABEL_I: &str = "HTMLLabelElement";

/// HTML §4.10.4 `HTMLLabelElement`.
pub(crate) const LABEL: InterfaceDef = interface(
    "HTMLLabelElement",
    "HTMLElement",
    &[
        readonly!("form", label_form),
        string!(LABEL_I, "htmlFor", "for"),
        readonly!("control", label_control),
    ],
    &[],
);

const OUTPUT_I: &str = "HTMLOutputElement";

/// HTML §4.10.12 `HTMLOutputElement`.
pub(crate) const OUTPUT: InterfaceDef = interface(
    "HTMLOutputElement",
    "HTMLElement",
    &[
        tokens!(OUTPUT_I, "htmlFor", "for", None),
        readonly!("form", output_form),
        string!(OUTPUT_I, "name", "name"),
        readonly!("type", output_type),
        accessor!("defaultValue", output_default_get, output_default_set),
        accessor!("value", output_value_get, output_value_set),
    ],
    &[],
);

const PROGRESS_I: &str = "HTMLProgressElement";

/// HTML §4.10.13 `HTMLProgressElement`.
pub(crate) const PROGRESS: InterfaceDef = interface(
    "HTMLProgressElement",
    "HTMLElement",
    &[
        accessor!("value", progress_value_get, progress_value_set),
        accessor!("max", progress_max_get, progress_max_set),
        readonly!("position", progress_position),
    ],
    &[],
);

const METER_I: &str = "HTMLMeterElement";

/// HTML §4.10.14 `HTMLMeterElement`.
pub(crate) const METER: InterfaceDef = interface(
    "HTMLMeterElement",
    "HTMLElement",
    &[
        accessor!("value", meter_value_get, meter_value_set),
        accessor!("min", meter_min_get, meter_min_set),
        accessor!("max", meter_max_get, meter_max_set),
        accessor!("low", meter_low_get, meter_low_set),
        accessor!("high", meter_high_get, meter_high_set),
        accessor!("optimum", meter_optimum_get, meter_optimum_set),
    ],
    &[],
);

const FIELDSET_I: &str = "HTMLFieldSetElement";

/// HTML §4.10.15 `HTMLFieldSetElement`.
pub(crate) const FIELDSET: InterfaceDef = interface(
    "HTMLFieldSetElement",
    "HTMLElement",
    &[
        boolean!(FIELDSET_I, "disabled", "disabled"),
        readonly!("form", fieldset_form),
        string!(FIELDSET_I, "name", "name"),
        readonly!("type", fieldset_type),
        readonly!("elements", fieldset_elements),
    ],
    &[],
);

/// HTML §4.10.16 `HTMLLegendElement`.
pub(crate) const LEGEND: InterfaceDef = interface(
    "HTMLLegendElement",
    "HTMLElement",
    &[
        readonly!("form", legend_form),
        string!("HTMLLegendElement", "align", "align"),
    ],
    &[],
);

/// `HTMLFormElement`'s indexed and named properties (HTML §4.10.3:
/// `[LegacyOverrideBuiltIns, LegacyUnenumerableNamedProperties]`).
pub(crate) static FORM_HOOKS: LegacyHooks = LegacyHooks {
    index_count: Some(form_index_count),
    index_get: Some(form_index_get),
    index_set: None,
    names: Some(form_names),
    named_get: Some(form_named_get),
    named_set: None,
    named_delete: None,
    override_builtins: true,
    unenumerable_names: true,
};

/// `HTMLFormControlsCollection.namedItem` and `RadioNodeList.value`.
const CONTROLS_COLLECTION: InterfaceDef = interface(
    "HTMLFormControlsCollection",
    "HTMLCollection",
    &[],
    &[method!("namedItem", 1, controls_named_item)],
);

const RADIO_NODE_LIST: InterfaceDef = interface(
    "RadioNodeList",
    "NodeList",
    &[accessor!(
        "value",
        radio_list_value_get,
        radio_list_value_set
    )],
    &[],
);

pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    // The collection subclasses need the collections area's interfaces.
    if realm.interface_prototype("HTMLCollection").is_some() {
        realm.define_interface(&CONTROLS_COLLECTION)?;
        realm.define_interface(&select::OPTIONS_COLLECTION)?;
    }
    if realm.interface_prototype("NodeList").is_some() {
        realm.define_interface(&RADIO_NODE_LIST)?;
    }
    Ok(())
}

// ----------------------------------------------------------------------
// Form owner and the form's controls
// ----------------------------------------------------------------------

/// Listed elements (HTML §4.10.2).
pub(crate) fn is_listed(doc: &Document, node: NodeId) -> bool {
    doc.element(node).is_some_and(|e| {
        e.name.ns == Namespace::Html
            && matches!(
                e.name.local.as_str(),
                "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea"
            )
    })
}

/// Labelable elements (HTML §4.10.2).
pub(crate) fn is_labelable(doc: &Document, node: NodeId) -> bool {
    doc.element(node).is_some_and(|e| {
        e.name.ns == Namespace::Html
            && match e.name.local.as_str() {
                "button" | "meter" | "output" | "progress" | "select" | "textarea" => true,
                "input" => !e
                    .get_attr(&atoms::TYPE)
                    .is_some_and(|t| t.eq_ignore_ascii_case("hidden")),
                _ => false,
            }
    })
}

/// Whether `node` is an `input` in the Image Button state.
fn is_image_button(doc: &Document, node: NodeId) -> bool {
    doc.is_html_element(node, &atoms::INPUT)
        && attr(doc, node, "type").is_some_and(|t| t.eq_ignore_ascii_case("image"))
}

/// The root of `node`'s tree (DOM "root").
pub(crate) fn tree_root(doc: &Document, node: NodeId) -> NodeId {
    doc.root_node(node)
}

/// HTML §4.10.17.3 the form owner of a form-associated element: the
/// `form` attribute's target (listed, connected elements), else the form
/// the parser associated it with while it stays in the same tree, else
/// its nearest ancestor `form`.
pub(crate) fn form_owner(doc: &Document, element: NodeId) -> Option<NodeId> {
    let e = doc.element(element)?;
    if is_listed(doc, element)
        && let Some(id) = e.get_attr(&atoms::FORM)
        && doc.is_connected(element)
    {
        if id.is_empty() {
            return None;
        }
        return doc
            .get_element_by_id(tree_root(doc, element), id)
            .filter(|&f| doc.is_html_element(f, &atoms::FORM));
    }
    if let Some(form) = e.form_owner
        && doc.is_html_element(form, &atoms::FORM)
        && tree_root(doc, form) == tree_root(doc, element)
    {
        return Some(form);
    }
    doc.ancestors(element)
        .skip(1)
        .find(|&a| doc.is_html_element(a, &atoms::FORM))
}

/// HTML §4.10.3 `form.elements`: the listed elements whose form owner is
/// the form (except image buttons), in tree order.
pub(crate) fn form_controls(doc: &Document, form: NodeId) -> Vec<NodeId> {
    let root = tree_root(doc, form);
    doc.descendants(root)
        .filter(|&n| {
            is_listed(doc, n) && !is_image_button(doc, n) && form_owner(doc, n) == Some(form)
        })
        .collect()
}

/// `fieldset.elements`: the listed element descendants.
fn fieldset_controls(doc: &Document, fieldset: NodeId) -> Vec<NodeId> {
    doc.descendants(fieldset)
        .skip(1)
        .filter(|&n| is_listed(doc, n))
        .collect()
}

/// The form's controls, memoized per document generation (the named
/// property getter runs on every property access of a form).
fn cached_controls(realm: &mut dyn Realm, form: NodeId) -> Result<Vec<NodeId>, Throw> {
    let host = host(realm)?;
    let generation = with_doc(realm, |doc| doc.generation())?;
    if let Some((g, list)) = host.bindings.html.form_controls.borrow().get(&form)
        && *g == generation
    {
        return Ok(list.clone());
    }
    let list = with_doc(realm, |doc| form_controls(doc, form))?;
    host.bindings
        .html
        .form_controls
        .borrow_mut()
        .insert(form, (generation, list.clone()));
    Ok(list)
}

/// A collection this area defines over `root`, as the `HTMLCollection`
/// subclass `iface`, registered so its members can find the root.
pub(crate) fn subclass_collection(
    realm: &mut dyn Realm,
    root: NodeId,
    kind: CollectionKind,
    filter: Filter<'_>,
    iface: &str,
) -> Result<Object, Throw> {
    let host = host(realm)?;
    let collection = collections::html_collection(realm, root, filter)?;
    let known = host
        .bindings
        .html
        .collections
        .borrow()
        .iter()
        .any(|(o, r, k)| *r == root && *k == kind && *o == collection);
    if !known {
        if let Some(proto) = realm.interface_prototype(iface) {
            realm.set_prototype(&collection, Some(&proto))?;
        }
        let mut registered = host.bindings.html.collections.borrow_mut();
        registered.retain(|(_, r, k)| !(*r == root && *k == kind));
        registered.push((collection.clone(), root, kind));
    }
    Ok(collection)
}

/// The root and kind of a collection this area created (`this` of the
/// collection subclasses' members); TypeError "Illegal invocation" for
/// anything else.
pub(crate) fn collection_root(
    realm: &mut dyn Realm,
    this: &Value,
    kind: CollectionKind,
) -> Result<NodeId, Throw> {
    let host = host(realm)?;
    let found = match this {
        Value::Object(o) => host
            .bindings
            .html
            .collections
            .borrow()
            .iter()
            .find(|(c, _, k)| *k == kind && c == o)
            .map(|(_, root, _)| *root),
        _ => None,
    };
    found.ok_or_else(|| realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
}

fn form_elements(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let form = this_element(realm, args, FORM_I)?;
    subclass_collection(
        realm,
        form,
        CollectionKind::FormControls,
        Filter::Custom {
            name: "elements",
            compute: form_controls,
        },
        "HTMLFormControlsCollection",
    )
    .map(Value::Object)
}

fn form_length(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let form = this_element(realm, args, FORM_I)?;
    let count = cached_controls(realm, form)?.len();
    Ok(Value::Number(count as f64))
}

/// `action` getter: the URL, or the document URL when missing or empty.
fn form_action_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let form = this_element(realm, args, FORM_I)?;
    action_url(realm, form, "action")
}

fn form_action_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect::set_string(realm, args, FORM_I, "action")
}

/// HTML §4.10.18.6 `action`/`formAction`: the reflected URL, except that
/// a missing or empty attribute returns the document's URL.
pub(crate) fn action_url(
    realm: &mut dyn Realm,
    element: NodeId,
    name: &str,
) -> Result<Value, Throw> {
    let value = read_attr(realm, element, name)?.unwrap_or_default();
    if value.is_empty() {
        return Ok(with_page(realm, |page| page.url.to_string())?.into());
    }
    Ok(match reflect::resolve_url(realm, &value)? {
        Some(url) => url.to_string(),
        None => value,
    }
    .into())
}

/// The element-or-null value of a form-associated element's `form`.
pub(crate) fn form_value(realm: &mut dyn Realm, element: NodeId) -> Result<Value, Throw> {
    let form = with_doc(realm, |doc| form_owner(doc, element))?;
    wrap::node_value(realm, form)
}

fn form_ref(data: &HostData) -> Option<NodeId> {
    data.downcast_ref::<NodeRef>().map(|r| r.0)
}

fn form_index_count(realm: &mut dyn Realm, data: &HostData) -> Result<u32, Throw> {
    let Some(form) = form_ref(data) else {
        return Ok(0);
    };
    Ok(u32::try_from(cached_controls(realm, form)?.len()).unwrap_or(u32::MAX))
}

fn form_index_get(
    realm: &mut dyn Realm,
    data: &HostData,
    index: u32,
) -> Result<Option<Value>, Throw> {
    let Some(form) = form_ref(data) else {
        return Ok(None);
    };
    let controls = cached_controls(realm, form)?;
    match usize::try_from(index).ok().and_then(|i| controls.get(i)) {
        Some(&node) => wrap::node_object(realm, node).map(|o| Some(Value::Object(o))),
        None => Ok(None),
    }
}

/// The `id` and `name` values of `node`.
fn id_and_name(doc: &Document, node: NodeId) -> (Option<&str>, Option<&str>) {
    (
        attr(doc, node, "id").filter(|v| !v.is_empty()),
        attr(doc, node, "name").filter(|v| !v.is_empty()),
    )
}

/// HTML §4.10.3 the form's supported property names: the ids and names
/// of its controls, then of its `img` elements, without duplicates (the
/// past names map is not kept).
fn form_names(realm: &mut dyn Realm, data: &HostData) -> Result<Vec<String>, Throw> {
    let Some(form) = form_ref(data) else {
        return Ok(Vec::new());
    };
    let controls = cached_controls(realm, form)?;
    with_doc(realm, |doc| {
        let mut names: Vec<String> = Vec::new();
        let mut push = |v: Option<&str>| {
            if let Some(v) = v
                && !names.iter().any(|n| n == v)
            {
                names.push(v.to_string());
            }
        };
        for &c in &controls {
            let (id, name) = id_and_name(doc, c);
            push(id);
            push(name);
        }
        for img in form_images(doc, form) {
            let (id, name) = id_and_name(doc, img);
            push(id);
            push(name);
        }
        names
    })
}

/// The `img` elements whose form owner is `form`.
fn form_images(doc: &Document, form: NodeId) -> Vec<NodeId> {
    doc.descendants(form)
        .skip(1)
        .filter(|&n| doc.is_html_element(n, &atoms::IMG) && form_owner(doc, n) == Some(form))
        .collect()
}

/// HTML §4.10.3 "determine the value of a named property": the one
/// control (or image) with that id or name, or a `RadioNodeList` of all
/// of them.
fn form_named_get(
    realm: &mut dyn Realm,
    data: &HostData,
    name: &str,
) -> Result<Option<Value>, Throw> {
    let Some(form) = form_ref(data) else {
        return Ok(None);
    };
    let controls = cached_controls(realm, form)?;
    let matches = |doc: &Document, n: NodeId| {
        let (id, nm) = id_and_name(doc, n);
        id == Some(name) || nm == Some(name)
    };
    let mut candidates = with_doc(realm, |doc| {
        controls
            .iter()
            .copied()
            .filter(|&n| matches(doc, n))
            .collect::<Vec<_>>()
    })?;
    if candidates.is_empty() {
        candidates = with_doc(realm, |doc| {
            form_images(doc, form)
                .into_iter()
                .filter(|&n| matches(doc, n))
                .collect()
        })?;
    }
    match candidates.len() {
        0 => Ok(None),
        1 => wrap::node_object(realm, candidates[0]).map(|o| Some(Value::Object(o))),
        _ => radio_node_list(realm, candidates).map(|o| Some(Value::Object(o))),
    }
}

/// A `RadioNodeList` of `nodes` (a snapshot: the list is not live).
fn radio_node_list(realm: &mut dyn Realm, nodes: Vec<NodeId>) -> Result<Object, Throw> {
    let list = collections::static_node_list(realm, nodes)?;
    if let Some(proto) = realm.interface_prototype("RadioNodeList") {
        realm.set_prototype(&list, Some(&proto))?;
    }
    Ok(list)
}

/// HTML "The HTMLFormControlsCollection interface", `HTMLFormControlsCollection.namedItem(name)`: null, the
/// one matching control, or a `RadioNodeList`.
fn controls_named_item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let form = collection_root(realm, args.this, CollectionKind::FormControls)?;
    webidl::require_args(realm, args, 1, "namedItem")?;
    let name = webidl::dom_string(realm, args.arg(0))?;
    if name.is_empty() {
        return Ok(Value::Null);
    }
    let controls = cached_controls(realm, form)?;
    let candidates = with_doc(realm, |doc| {
        controls
            .iter()
            .copied()
            .filter(|&n| {
                let (id, nm) = id_and_name(doc, n);
                id == Some(name.as_str()) || nm == Some(name.as_str())
            })
            .collect::<Vec<_>>()
    })?;
    match candidates.len() {
        0 => Ok(Value::Null),
        1 => wrap::node_object(realm, candidates[0]).map(Value::Object),
        _ => radio_node_list(realm, candidates).map(Value::Object),
    }
}

/// The nodes of a `RadioNodeList` (read through its indexed properties).
fn list_nodes(realm: &mut dyn Realm, list: &Object) -> Result<Vec<NodeId>, Throw> {
    let mut nodes = Vec::new();
    // A RadioNodeList holds at most a form's controls.
    for i in 0..u32::MAX {
        let v = realm.get(list, &i.to_string())?;
        match wrap::node_of(realm, &v) {
            Some(n) => nodes.push(n),
            None => break,
        }
    }
    Ok(nodes)
}

fn radio_list_this(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Object, Throw> {
    match args.this {
        Value::Object(o)
            if realm
                .interface_prototype("RadioNodeList")
                .is_some_and(|p| realm.get_prototype(o).ok().flatten() == Some(p)) =>
        {
            Ok(o.clone())
        }
        _ => Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation")),
    }
}

/// The radio buttons of a `RadioNodeList`'s nodes.
fn radio_buttons(doc: &Document, nodes: &[NodeId]) -> Vec<NodeId> {
    nodes
        .iter()
        .copied()
        .filter(|&n| {
            doc.is_html_element(n, &atoms::INPUT)
                && attr(doc, n, "type").is_some_and(|t| t.eq_ignore_ascii_case("radio"))
        })
        .collect()
}

/// HTML "The HTMLFormControlsCollection interface", `RadioNodeList.value`: the value of the first checked
/// radio button, or "".
fn radio_list_value_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let list = radio_list_this(realm, args)?;
    let nodes = list_nodes(realm, &list)?;
    let radios = with_doc(realm, |doc| radio_buttons(doc, &nodes))?;
    for radio in radios {
        if controls::checkedness(realm, radio)? {
            let value = read_attr(realm, radio, "value")?.unwrap_or_else(|| "on".to_string());
            return Ok(value.into());
        }
    }
    Ok(Value::from(""))
}

/// `RadioNodeList.value` setter: check the first radio button whose value
/// is the given value.
fn radio_list_value_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let list = radio_list_this(realm, args)?;
    let value = webidl::dom_string(realm, args.arg(0))?;
    let nodes = list_nodes(realm, &list)?;
    let target = with_doc(realm, |doc| {
        radio_buttons(doc, &nodes)
            .into_iter()
            .find(|&r| attr(doc, r, "value").unwrap_or("on") == value)
    })?;
    if let Some(radio) = target {
        controls::set_checkedness(realm, radio, true, true)?;
    }
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------------
// label, output, fieldset, legend
// ----------------------------------------------------------------------

/// HTML §4.10.4 the labeled control: the `for` target if labelable, else
/// the first labelable descendant.
fn labeled_control(doc: &Document, label: NodeId) -> Option<NodeId> {
    if let Some(id) = attr(doc, label, "for") {
        return doc
            .get_element_by_id(tree_root(doc, label), id)
            .filter(|&c| is_labelable(doc, c));
    }
    doc.descendants(label)
        .skip(1)
        .find(|&n| is_labelable(doc, n))
}

fn label_control(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let label = this_element(realm, args, LABEL_I)?;
    let control = with_doc(realm, |doc| labeled_control(doc, label))?;
    wrap::node_value(realm, control)
}

/// `label.form`: the labeled control's form owner, if it is
/// form-associated.
fn label_form(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let label = this_element(realm, args, LABEL_I)?;
    let form = with_doc(realm, |doc| {
        let control = labeled_control(doc, label)?;
        form_owner(doc, control)
    })?;
    wrap::node_value(realm, form)
}

fn output_form(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, OUTPUT_I)?;
    form_value(realm, element)
}

fn output_type(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_element(realm, args, OUTPUT_I)?;
    Ok(Value::from("output"))
}

/// HTML §4.10.12 the output's default value override (`None`: null).
fn output_override(realm: &mut dyn Realm, element: NodeId) -> Result<Option<String>, Throw> {
    Ok(host(realm)?
        .bindings
        .html
        .output_overrides
        .borrow()
        .get(&element)
        .cloned())
}

fn output_default_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, OUTPUT_I)?;
    match output_override(realm, element)? {
        Some(value) => Ok(value.into()),
        None => Ok(with_doc(realm, |doc| doc.text_content(element))?.into()),
    }
}

fn output_default_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, OUTPUT_I)?;
    let value = webidl::dom_string(realm, args.arg(0))?;
    if output_override(realm, element)?.is_none() {
        text::string_replace_all(realm, element, &value)?;
    } else {
        host(realm)?
            .bindings
            .html
            .output_overrides
            .borrow_mut()
            .insert(element, value);
    }
    Ok(Value::Undefined)
}

fn output_value_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, OUTPUT_I)?;
    Ok(with_doc(realm, |doc| doc.text_content(element))?.into())
}

/// `output.value` setter: the default value override keeps the old
/// default value, then the children are replaced.
fn output_value_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, OUTPUT_I)?;
    let value = webidl::dom_string(realm, args.arg(0))?;
    if output_override(realm, element)?.is_none() {
        let default = with_doc(realm, |doc| doc.text_content(element))?;
        host(realm)?
            .bindings
            .html
            .output_overrides
            .borrow_mut()
            .insert(element, default);
    }
    text::string_replace_all(realm, element, &value)?;
    Ok(Value::Undefined)
}

fn fieldset_form(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, FIELDSET_I)?;
    form_value(realm, element)
}

fn fieldset_type(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_element(realm, args, FIELDSET_I)?;
    Ok(Value::from("fieldset"))
}

fn fieldset_elements(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, FIELDSET_I)?;
    collections::html_collection(
        realm,
        element,
        Filter::Custom {
            name: "elements",
            compute: fieldset_controls,
        },
    )
    .map(Value::Object)
}

/// HTML §4.10.16 `legend.form`: its parent fieldset's form owner.
fn legend_form(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, "HTMLLegendElement")?;
    let form = with_doc(realm, |doc| {
        let parent = doc
            .parent(element)
            .filter(|&p| doc.is_html_element(p, &atoms::FIELDSET))?;
        form_owner(doc, parent)
    })?;
    wrap::node_value(realm, form)
}

// ----------------------------------------------------------------------
// progress, meter
// ----------------------------------------------------------------------

fn float_attr(realm: &mut dyn Realm, element: NodeId, name: &str) -> Result<Option<f64>, Throw> {
    Ok(read_attr(realm, element, name)?
        .as_deref()
        .and_then(reflect::parse_float))
}

/// Set a numeric content attribute to the best representation of a
/// `double` argument.
fn set_float_attr(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
    name: &str,
) -> Result<Value, Throw> {
    reflect::set_double(realm, args, iface, name, 0.0)
}

/// HTML §4.10.13 `progress.max`: limited to positive numbers, default 1.
fn progress_max(realm: &mut dyn Realm, element: NodeId) -> Result<f64, Throw> {
    Ok(float_attr(realm, element, "max")?
        .filter(|&m| m > 0.0)
        .unwrap_or(1.0))
}

fn progress_value_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, PROGRESS_I)?;
    let max = progress_max(realm, element)?;
    let value = float_attr(realm, element, "value")?.map_or(0.0, |v| v.clamp(0.0, max));
    Ok(value.into())
}

fn progress_value_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    set_float_attr(realm, args, PROGRESS_I, "value")
}

fn progress_max_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, PROGRESS_I)?;
    Ok(progress_max(realm, element)?.into())
}

/// `max` is limited to only positive numbers: other values are ignored.
fn progress_max_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, PROGRESS_I)?;
    let value = webidl::double(realm, args.arg(0))?;
    if value > 0.0 {
        let text = reflect::float_string(realm, value)?;
        reflect::set_attr(realm, element, "max", text)?;
    }
    Ok(Value::Undefined)
}

/// `position`: value / max for a determinate progress bar, else −1.
fn progress_position(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, PROGRESS_I)?;
    let Some(value) = float_attr(realm, element, "value")? else {
        return Ok(Value::Number(-1.0));
    };
    let max = progress_max(realm, element)?;
    Ok((value.clamp(0.0, max) / max).into())
}

/// HTML §4.10.14 the meter's boundary values: (min, max, value, low,
/// high, optimum), each clamped as the element's definition requires.
fn meter_values(realm: &mut dyn Realm, element: NodeId) -> Result<[f64; 6], Throw> {
    let min = float_attr(realm, element, "min")?.unwrap_or(0.0);
    let max = float_attr(realm, element, "max")?.unwrap_or(1.0).max(min);
    let value = float_attr(realm, element, "value")?
        .unwrap_or(0.0)
        .clamp(min, max);
    let low = float_attr(realm, element, "low")?
        .unwrap_or(min)
        .clamp(min, max);
    let high = float_attr(realm, element, "high")?
        .unwrap_or(max)
        .clamp(low, max);
    let optimum = float_attr(realm, element, "optimum")?
        .unwrap_or((min + max) / 2.0)
        .clamp(min, max);
    Ok([min, max, value, low, high, optimum])
}

macro_rules! meter_member {
    ($get:ident, $set:ident, $index:expr, $attr:literal) => {
        fn $get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            let element = this_element(realm, args, METER_I)?;
            Ok(meter_values(realm, element)?[$index].into())
        }
        fn $set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
            set_float_attr(realm, args, METER_I, $attr)
        }
    };
}

meter_member!(meter_min_get, meter_min_set, 0, "min");
meter_member!(meter_max_get, meter_max_set, 1, "max");
meter_member!(meter_value_get, meter_value_set, 2, "value");
meter_member!(meter_low_get, meter_low_set, 3, "low");
meter_member!(meter_high_get, meter_high_set, 4, "high");
meter_member!(meter_optimum_get, meter_optimum_set, 5, "optimum");

// ----------------------------------------------------------------------
// Attribute change steps
// ----------------------------------------------------------------------

/// Keep the form state that depends on content attributes in step after
/// `local` changed on `element` (see [`super::attribute_changed`]).
pub(crate) fn attribute_changed(
    realm: &mut dyn Realm,
    element: NodeId,
    local: &ferrite_dom::Atom,
) -> Result<(), Throw> {
    match local.as_str() {
        "checked" => controls::checked_attribute_changed(realm, element),
        "selected" => select::selected_attribute_changed(realm, element),
        "nonce" => super::element::nonce_changed(realm, element),
        _ => Ok(()),
    }
}

/// Set or clear `bit` in `element`'s state, telling the style system.
pub(crate) fn set_state_bit(
    realm: &mut dyn Realm,
    element: NodeId,
    bit: ElementState,
    on: bool,
) -> Result<(), Throw> {
    with_page(realm, |page| {
        let has = page
            .doc
            .element(element)
            .is_some_and(|e| e.state.contains(bit));
        if has != on {
            if on {
                page.move_state(&[], &[element], bit);
            } else {
                page.move_state(&[element], &[], bit);
            }
        }
    })
}

/// Whether `element` has the boolean attribute `name` (for other form
/// modules).
pub(crate) fn has(realm: &mut dyn Realm, element: NodeId, name: &str) -> Result<bool, Throw> {
    with_doc(realm, |doc| has_attr(doc, element, name))
}
