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

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use ferrite_dom::{Document, ElementState, Namespace, NodeId, atoms, tree};
use ferrite_script::{
    CallArgs, ErrorKind, HostData, InterfaceDef, LegacyHooks, Object, Realm, Throw, Value,
};

use super::super::collections::{self, Filter, Subclass};
use super::super::wrap::NodeRef;
use super::super::{host, webidl, with_doc, with_page, wrap};
use super::reflect::{self, Enumerated, attr, has_attr, read_attr, this_element};
use super::{interface, text};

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

/// DOM `getElementById` over the tree rooted at `root`: the first element
/// in tree order whose ID is `id`. Found through the document's id index,
/// in time proportional to the elements carrying that id (the form
/// owner of every control with a `form` attribute is looked up this way,
/// so a tree walk per control would make listing a form's controls
/// quadratic).
pub(crate) fn element_by_id(doc: &Document, root: NodeId, id: &str) -> Option<NodeId> {
    let mut first: Option<NodeId> = None;
    for n in doc.elements_with_id(id) {
        if doc.root_node(n) != root {
            continue;
        }
        first = match first {
            Some(f)
                if doc.compare_document_position(f, n) & tree::DOCUMENT_POSITION_FOLLOWING != 0 =>
            {
                Some(f)
            }
            _ => Some(n),
        };
    }
    first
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
        return element_by_id(doc, tree_root(doc, element), id)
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

/// A form's controls and named properties (HTML §4.10.3), built in one
/// pass and memoized per document generation: the named property getter
/// runs on every property access of a form (`[LegacyOverrideBuiltIns]`),
/// so it must not walk the controls each time.
pub(crate) struct FormIndex {
    /// `form.elements`, in tree order.
    controls: Vec<NodeId>,
    /// The controls by `id` and by `name`, each list in tree order.
    controls_by_name: HashMap<Box<str>, Vec<NodeId>>,
    /// The form's `img` elements by `id` and by `name` (consulted only
    /// when no control has the name).
    images_by_name: HashMap<Box<str>, Vec<NodeId>>,
    /// The supported property names, in order, without duplicates.
    names: Vec<Box<str>>,
}

impl FormIndex {
    fn build(doc: &Document, form: NodeId) -> Self {
        let controls = form_controls(doc, form);
        let mut names: Vec<Box<str>> = Vec::new();
        let mut seen: HashSet<Box<str>> = HashSet::new();
        let mut index = |nodes: &[NodeId], names: &mut Vec<Box<str>>| {
            let mut by_name: HashMap<Box<str>, Vec<NodeId>> = HashMap::new();
            for &n in nodes {
                let (id, name) = id_and_name(doc, n);
                for value in [id, name.filter(|&v| Some(v) != id)].into_iter().flatten() {
                    by_name.entry(value.into()).or_default().push(n);
                    if seen.insert(value.into()) {
                        names.push(value.into());
                    }
                }
            }
            by_name
        };
        let controls_by_name = index(&controls, &mut names);
        let images_by_name = index(&form_images(doc, form), &mut names);
        Self {
            controls,
            controls_by_name,
            images_by_name,
            names,
        }
    }

    /// The controls named `name`, else the images named `name`.
    fn named(&self, name: &str) -> &[NodeId] {
        self.controls_by_name
            .get(name)
            .or_else(|| self.images_by_name.get(name))
            .map_or(&[], Vec::as_slice)
    }
}

/// The form's [`FormIndex`] for the current document generation.
fn form_index(realm: &mut dyn Realm, form: NodeId) -> Result<Rc<FormIndex>, Throw> {
    let host = host(realm)?;
    let generation = with_doc(realm, |doc| doc.generation())?;
    if let Some((g, index)) = host.bindings.html.form_controls.borrow().get(&form)
        && *g == generation
    {
        return Ok(Rc::clone(index));
    }
    let index = Rc::new(with_doc(realm, |doc| FormIndex::build(doc, form))?);
    host.bindings
        .html
        .form_controls
        .borrow_mut()
        .insert(form, (generation, Rc::clone(&index)));
    Ok(index)
}

/// `form.elements`.
pub(crate) static FORM_CONTROLS: Subclass = Subclass {
    interface: "HTMLFormControlsCollection",
    compute: form_controls,
    hooks: &collections::HTML_COLLECTION_HOOKS,
};

/// The root of the `subclass` collection `this` (its members' `this`);
/// TypeError "Illegal invocation" for anything else.
pub(crate) fn collection_root(
    realm: &mut dyn Realm,
    this: &Value,
    subclass: &'static Subclass,
) -> Result<NodeId, Throw> {
    collections::subclass_root(realm, this, subclass)
        .ok_or_else(|| realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
}

fn form_elements(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let form = this_element(realm, args, FORM_I)?;
    collections::subclass_collection(realm, form, &FORM_CONTROLS).map(Value::Object)
}

fn form_length(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let form = this_element(realm, args, FORM_I)?;
    let count = form_index(realm, form)?.controls.len();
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
    Ok(u32::try_from(form_index(realm, form)?.controls.len()).unwrap_or(u32::MAX))
}

fn form_index_get(
    realm: &mut dyn Realm,
    data: &HostData,
    index: u32,
) -> Result<Option<Value>, Throw> {
    let Some(form) = form_ref(data) else {
        return Ok(None);
    };
    let form_index = form_index(realm, form)?;
    match usize::try_from(index)
        .ok()
        .and_then(|i| form_index.controls.get(i))
    {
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
    let index = form_index(realm, form)?;
    Ok(index.names.iter().map(|n| n.to_string()).collect())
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
    let index = form_index(realm, form)?;
    let candidates = index.named(name);
    match candidates {
        [] => Ok(None),
        &[one] => wrap::node_object(realm, one).map(|o| Some(Value::Object(o))),
        _ => radio_node_list(realm, form, candidates.to_vec()).map(|o| Some(Value::Object(o))),
    }
}

/// A `RadioNodeList` of `form`'s controls `nodes` (a snapshot: the list
/// is not live).
fn radio_node_list(
    realm: &mut dyn Realm,
    form: NodeId,
    nodes: Vec<NodeId>,
) -> Result<Object, Throw> {
    let list = collections::radio_node_list(realm, form, nodes)?;
    if let Some(proto) = realm.interface_prototype("RadioNodeList") {
        realm.set_prototype(&list, Some(&proto))?;
    }
    Ok(list)
}

/// HTML "The HTMLFormControlsCollection interface", `HTMLFormControlsCollection.namedItem(name)`: null, the
/// one matching control, or a `RadioNodeList`.
fn controls_named_item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let form = collection_root(realm, args.this, &FORM_CONTROLS)?;
    webidl::require_args(realm, args, 1, "namedItem")?;
    let name = webidl::dom_string(realm, args.arg(0))?;
    if name.is_empty() {
        return Ok(Value::Null);
    }
    let index = form_index(realm, form)?;
    let candidates = index
        .controls_by_name
        .get(name.as_str())
        .map_or(&[][..], Vec::as_slice);
    match candidates {
        [] => Ok(Value::Null),
        &[one] => wrap::node_object(realm, one).map(Value::Object),
        _ => radio_node_list(realm, form, candidates.to_vec()).map(Value::Object),
    }
}

/// The nodes of the `RadioNodeList` `this` (from its host data, never
/// through its observable indexed properties); TypeError "Illegal
/// invocation" for anything else (WebIDL §3.7.6: `this` must implement
/// the interface, whatever its prototype says).
fn radio_list_this(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Vec<NodeId>, Throw> {
    collections::radio_node_list_nodes(realm, args.this)
        .ok_or_else(|| realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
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
    let nodes = radio_list_this(realm, args)?;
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
    let nodes = radio_list_this(realm, args)?;
    let value = webidl::dom_string(realm, args.arg(0))?;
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

/// `position`: −1 for an indeterminate progress bar (no `value`
/// attribute), else the current value / max. The current value of a
/// determinate bar is its parsed `value`, or zero when that does not
/// parse (HTML §4.10.13).
fn progress_position(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, PROGRESS_I)?;
    if !has(realm, element, "value")? {
        return Ok(Value::Number(-1.0));
    }
    let max = progress_max(realm, element)?;
    let value = float_attr(realm, element, "value")?.map_or(0.0, |v| v.clamp(0.0, max));
    Ok((value / max).into())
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
        // A radio button's group changes with its name, its type and (for
        // the `form` attribute) its form owner.
        "name" | "type" | "form" => controls::radio_group_changed(realm, element),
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
