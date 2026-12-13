//! `HTMLSelectElement` (HTML §4.10.7), `HTMLOptionsCollection`,
//! `HTMLOptionElement` with `new Option()` (§4.10.10),
//! `HTMLOptGroupElement` (§4.10.9) and `HTMLDataListElement` (§4.10.8).
//!
//! Selectedness: an option's selectedness is its `selected` attribute
//! until script changes it (dirtiness), and the select's "selectedness
//! setting algorithm" is applied when the selection is read: a single
//! select whose display size is 1 shows the last selected option, or the
//! first enabled one when none is selected — unless script explicitly
//! deselected everything since the list of options last changed.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use ferrite_dom::{Document, NodeData, NodeId, atoms};
use ferrite_script::{
    CallArgs, ErrorKind, HostData, InterfaceDef, LegacyHooks, Realm, Throw, Value,
};

use super::super::super::collections::{self, Filter, Subclass};
use super::super::super::dom_exception::dom_exception;
use super::super::super::wrap::NodeRef;
use super::super::super::{host, node, post_insert, webidl, with_doc, wrap};
use super::super::reflect::{self, attr, has_attr, this_element};
use super::super::table::{insert, remove};
use super::super::{Factory, factory, interface, text};
use super::{collection_root, form_owner, form_value};
use crate::ConsoleLevel;
use crate::script::ScriptHost;

const SELECT_I: &str = "HTMLSelectElement";
const OPTION_I: &str = "HTMLOptionElement";

/// Options a script may create in one `length` or indexed assignment
/// (browsers cap these too; a hostile `select.length = 1e9` must not
/// allocate a billion elements).
const MAX_NEW_OPTIONS: usize = 100_000;

/// HTML §4.10.7 `HTMLSelectElement` (constraint validation and `labels`
/// arrive with Milestone 5).
pub(crate) const SELECT: InterfaceDef = interface(
    "HTMLSelectElement",
    "HTMLElement",
    &[
        string!(SELECT_I, "autocomplete", "autocomplete"),
        boolean!(SELECT_I, "disabled", "disabled"),
        readonly!("form", select_form),
        boolean!(SELECT_I, "multiple", "multiple"),
        string!(SELECT_I, "name", "name"),
        boolean!(SELECT_I, "required", "required"),
        unsigned_long!(SELECT_I, "size", "size", 0),
        readonly!("type", select_type),
        readonly!("options", select_options),
        accessor!("length", select_length_get, select_length_set),
        accessor!(
            "selectedIndex",
            select_selected_index_get,
            select_selected_index_set
        ),
        accessor!("value", select_value_get, select_value_set),
    ],
    &[
        method!("item", 1, select_item),
        method!("namedItem", 1, select_named_item),
        method!("add", 1, select_add),
        method!("remove", 0, select_remove),
    ],
);

/// HTML "The HTMLOptionsCollection interface", `HTMLOptionsCollection` (an `HTMLCollection` subclass).
pub(crate) const OPTIONS_COLLECTION: InterfaceDef = interface(
    "HTMLOptionsCollection",
    "HTMLCollection",
    &[
        accessor!("length", options_length_get, options_length_set),
        accessor!(
            "selectedIndex",
            options_selected_index_get,
            options_selected_index_set
        ),
    ],
    &[
        method!("add", 1, options_add),
        method!("remove", 1, options_remove),
    ],
);

/// HTML §4.10.8 `HTMLDataListElement`.
pub(crate) const DATALIST: InterfaceDef = interface(
    "HTMLDataListElement",
    "HTMLElement",
    &[readonly!("options", datalist_options)],
    &[],
);

/// HTML §4.10.9 `HTMLOptGroupElement`.
pub(crate) const OPTGROUP: InterfaceDef = interface(
    "HTMLOptGroupElement",
    "HTMLElement",
    &[
        boolean!("HTMLOptGroupElement", "disabled", "disabled"),
        string!("HTMLOptGroupElement", "label", "label"),
    ],
    &[],
);

/// HTML §4.10.10 `HTMLOptionElement`.
pub(crate) const OPTION: InterfaceDef = interface(
    "HTMLOptionElement",
    "HTMLElement",
    &[
        boolean!(OPTION_I, "disabled", "disabled"),
        readonly!("form", option_form),
        accessor!("label", option_label_get, option_label_set),
        boolean!(OPTION_I, "defaultSelected", "selected"),
        accessor!("selected", option_selected_get, option_selected_set),
        accessor!("value", option_value_get, option_value_set),
        accessor!("text", option_text_get, option_text_set),
        readonly!("index", option_index),
    ],
    &[],
);

/// WebIDL §3.7.2 legacy factory function `Option(text, value,
/// defaultSelected, selected)`.
pub(crate) const OPTION_FACTORY: Factory = factory("Option", "HTMLOptionElement", new_option, 0);

/// `HTMLSelectElement`'s indexed properties (its options).
pub(crate) static SELECT_HOOKS: LegacyHooks = LegacyHooks {
    index_count: Some(select_index_count),
    index_get: Some(select_index_get),
    index_set: Some(select_index_set),
    names: None,
    named_get: None,
    named_set: None,
    named_delete: None,
    override_builtins: false,
    unenumerable_names: false,
};

// ----------------------------------------------------------------------
// The list of options and selectedness
// ----------------------------------------------------------------------

/// HTML §4.10.7 "list of options": the `option` children of the select
/// and of its `optgroup` children, in tree order.
pub(crate) fn list_of_options(doc: &Document, select: NodeId) -> Vec<NodeId> {
    let mut options = Vec::new();
    for child in doc.element_children(select) {
        if doc.is_html_element(child, &atoms::OPTION) {
            options.push(child);
        } else if doc.is_html_element(child, &atoms::OPTGROUP) {
            options.extend(
                doc.element_children(child)
                    .filter(|&c| doc.is_html_element(c, &atoms::OPTION)),
            );
        }
    }
    options
}

/// The select an option belongs to (its parent, or its optgroup's).
fn option_select(doc: &Document, option: NodeId) -> Option<NodeId> {
    let parent = doc.parent(option)?;
    if doc.is_html_element(parent, &atoms::SELECT) {
        return Some(parent);
    }
    if doc.is_html_element(parent, &atoms::OPTGROUP) {
        return doc
            .parent(parent)
            .filter(|&g| doc.is_html_element(g, &atoms::SELECT));
    }
    None
}

/// HTML §4.10.10 an option is disabled if it or its parent optgroup has
/// the `disabled` attribute.
pub(crate) fn option_disabled(doc: &Document, option: NodeId) -> bool {
    has_attr(doc, option, "disabled")
        || doc.parent(option).is_some_and(|p| {
            doc.is_html_element(p, &atoms::OPTGROUP) && has_attr(doc, p, "disabled")
        })
}

/// HTML §4.10.7 "display size".
fn display_size(doc: &Document, select: NodeId) -> u32 {
    let multiple = has_attr(doc, select, "multiple");
    attr(doc, select, "size")
        .and_then(reflect::parse_non_negative)
        .filter(|&n| n > 0)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(if multiple { 4 } else { 1 })
}

/// A fingerprint of the list of options (an explicit "no selection"
/// lasts until the list changes).
fn options_signature(options: &[NodeId]) -> u64 {
    let mut hasher = DefaultHasher::new();
    options.hash(&mut hasher);
    hasher.finish()
}

/// The options of `select` that are selected, in tree order (HTML
/// §4.10.7 `selectedOptions`).
pub(crate) fn selected_options(
    realm: &mut dyn Realm,
    select: NodeId,
) -> Result<Vec<NodeId>, Throw> {
    let selection = selection(realm, select)?;
    Ok(selection
        .options
        .iter()
        .zip(&selection.selected)
        .filter(|(_, selected)| **selected)
        .map(|(option, _)| *option)
        .collect())
}

/// A memoized [`Selection`] with the document generation and the
/// selection version it was computed at.
pub(crate) type MemoizedSelection = (u64, u64, Rc<Selection>);

/// The selection state of a select, read without the page borrowed.
pub(crate) struct Selection {
    /// The list of options.
    options: Vec<NodeId>,
    /// Selectedness, parallel to `options`.
    selected: Vec<bool>,
    /// Each option's index in `options`.
    index: HashMap<NodeId, usize>,
}

impl Selection {
    /// Whether `option` is in the list of options and selected.
    fn is_selected(&self, option: NodeId) -> bool {
        self.index
            .get(&option)
            .and_then(|&i| self.selected.get(i))
            .copied()
            .unwrap_or(false)
    }
}

/// Note that an option's selectedness or a select's explicit "no
/// selection" changed (the memoized [`Selection`]s are stale).
fn selection_changed(host: &ScriptHost) {
    let version = &host.bindings.html.selection_version;
    version.set(version.get().wrapping_add(1));
}

/// The selectedness of `select`'s options (HTML §4.10.7 "selectedness
/// setting algorithm" applied on read), memoized per select until the
/// document or the stored selectedness changes: reading `option.selected`
/// or `select[i]` for every option of a large select must not rebuild the
/// list of options each time.
fn selection(realm: &mut dyn Realm, select: NodeId) -> Result<Rc<Selection>, Throw> {
    let host = host(realm)?;
    let generation = with_doc(realm, |doc| doc.generation())?;
    let version = host.bindings.html.selection_version.get();
    if let Some((g, v, cached)) = host.bindings.html.selections.borrow().get(&select)
        && *g == generation
        && *v == version
    {
        return Ok(Rc::clone(cached));
    }
    let computed = Rc::new(compute_selection(realm, &host, select)?);
    host.bindings
        .html
        .selections
        .borrow_mut()
        .insert(select, (generation, version, Rc::clone(&computed)));
    Ok(computed)
}

/// [`selection`], computed.
fn compute_selection(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    select: NodeId,
) -> Result<Selection, Throw> {
    let options = with_doc(realm, |doc| list_of_options(doc, select))?;
    let stored: Vec<Option<bool>> = {
        let map = host.bindings.html.selectedness.borrow();
        options
            .iter()
            .map(|o| map.get(o).map(|&(s, _)| s))
            .collect()
    };
    let none = host
        .bindings
        .html
        .no_selection
        .borrow()
        .get(&select)
        .copied();
    with_doc(realm, |doc| {
        let mut selected: Vec<bool> = options
            .iter()
            .zip(&stored)
            .map(|(&o, s)| s.unwrap_or_else(|| has_attr(doc, o, "selected")))
            .collect();
        let multiple = has_attr(doc, select, "multiple");
        if !multiple {
            // Keep only the last selected option.
            if let Some(last) = selected.iter().rposition(|&s| s) {
                for (i, s) in selected.iter_mut().enumerate() {
                    *s = i == last;
                }
            } else if display_size(doc, select) == 1
                && none != Some(options_signature(&options))
                && let Some(first) = options.iter().position(|&o| !option_disabled(doc, o))
            {
                selected[first] = true;
            }
        }
        let index = options.iter().enumerate().map(|(i, &o)| (o, i)).collect();
        Selection {
            options,
            selected,
            index,
        }
    })
}

/// Set the selectedness of `option` (and its dirtiness if `dirty`).
fn store_selectedness(
    realm: &mut dyn Realm,
    option: NodeId,
    selected: bool,
    dirty: bool,
) -> Result<(), Throw> {
    let host = host(realm)?;
    {
        let mut map = host.bindings.html.selectedness.borrow_mut();
        let was_dirty = map.get(&option).is_some_and(|&(_, d)| d);
        map.insert(option, (selected, dirty || was_dirty));
    }
    selection_changed(&host);
    Ok(())
}

/// Select `index` (or nothing for `None`) among `select`'s options: every
/// option's selectedness becomes false, then the chosen one's true and
/// dirty (the `selectedIndex` setter).
fn select_index(realm: &mut dyn Realm, select: NodeId, index: Option<usize>) -> Result<(), Throw> {
    let options = with_doc(realm, |doc| list_of_options(doc, select))?;
    for (i, &option) in options.iter().enumerate() {
        let chosen = Some(i) == index;
        store_selectedness(realm, option, chosen, chosen)?;
    }
    let host = host(realm)?;
    {
        let mut none = host.bindings.html.no_selection.borrow_mut();
        if index.is_some_and(|i| i < options.len()) {
            none.remove(&select);
        } else {
            none.insert(select, options_signature(&options));
        }
    }
    selection_changed(&host);
    Ok(())
}

/// Set `option`'s selectedness from script: in a single select, selecting
/// one deselects the others.
fn set_option_selected(realm: &mut dyn Realm, option: NodeId, selected: bool) -> Result<(), Throw> {
    let select = with_doc(realm, |doc| option_select(doc, option))?;
    store_selectedness(realm, option, selected, true)?;
    let Some(select) = select else {
        return Ok(());
    };
    let host = host(realm)?;
    host.bindings.html.no_selection.borrow_mut().remove(&select);
    selection_changed(&host);
    let multiple = with_doc(realm, |doc| has_attr(doc, select, "multiple"))?;
    if selected && !multiple {
        let options = with_doc(realm, |doc| list_of_options(doc, select))?;
        for other in options.into_iter().filter(|&o| o != option) {
            store_selectedness(realm, other, false, false)?;
        }
    }
    Ok(())
}

/// The `selected` attribute changed: options without dirtiness follow it
/// (and a newly selected option deselects the others of a single select).
pub(crate) fn selected_attribute_changed(
    realm: &mut dyn Realm,
    option: NodeId,
) -> Result<(), Throw> {
    if !with_doc(realm, |doc| doc.is_html_element(option, &atoms::OPTION))? {
        return Ok(());
    }
    let host = host(realm)?;
    let dirty = host
        .bindings
        .html
        .selectedness
        .borrow()
        .get(&option)
        .is_some_and(|&(_, d)| d);
    if dirty {
        return Ok(());
    }
    host.bindings.html.selectedness.borrow_mut().remove(&option);
    selection_changed(&host);
    let (selected, select) = with_doc(realm, |doc| {
        (
            has_attr(doc, option, "selected"),
            option_select(doc, option),
        )
    })?;
    if selected && let Some(select) = select {
        host.bindings.html.no_selection.borrow_mut().remove(&select);
        selection_changed(&host);
        let (multiple, options) = with_doc(realm, |doc| {
            (
                has_attr(doc, select, "multiple"),
                list_of_options(doc, select),
            )
        })?;
        if !multiple {
            for other in options.into_iter().filter(|&o| o != option) {
                store_selectedness(realm, other, false, false)?;
            }
        }
    }
    Ok(())
}

/// HTML §4.10.7: "If the multiple attribute is absent, whenever an
/// option element in the select element's list of options has its
/// selectedness set to true, and whenever an option element with its
/// selectedness set to true is inserted into the select element's list
/// of options, the user agent must set the selectedness of all the other
/// option elements in its list of options to false." Run for the nodes a
/// binding just inserted (an inserted `optgroup` brings its options), in
/// order. Parser-inserted options need no step: they are inserted in tree
/// order, which the read-time rule of [`compute_selection`] (the last
/// selected option wins) already follows.
pub(crate) fn options_inserted(realm: &mut dyn Realm, nodes: &[NodeId]) -> Result<(), Throw> {
    let inserted = with_doc(realm, |doc| {
        let mut inserted: Vec<(NodeId, NodeId)> = Vec::new();
        for &n in nodes {
            if doc.is_html_element(n, &atoms::OPTION) {
                inserted.extend(option_select(doc, n).map(|s| (n, s)));
            } else if doc.is_html_element(n, &atoms::OPTGROUP) {
                for option in doc
                    .element_children(n)
                    .filter(|&c| doc.is_html_element(c, &atoms::OPTION))
                {
                    inserted.extend(option_select(doc, option).map(|s| (option, s)));
                }
            }
        }
        inserted.retain(|&(_, select)| !has_attr(doc, select, "multiple"));
        inserted
    })?;
    if inserted.is_empty() {
        return Ok(());
    }
    let host = host(realm)?;
    for (option, select) in inserted {
        let stored = host
            .bindings
            .html
            .selectedness
            .borrow()
            .get(&option)
            .map(|&(s, _)| s);
        let selected = match stored {
            Some(s) => s,
            None => with_doc(realm, |doc| has_attr(doc, option, "selected"))?,
        };
        if !selected {
            continue;
        }
        let options = with_doc(realm, |doc| list_of_options(doc, select))?;
        for other in options.into_iter().filter(|&o| o != option) {
            store_selectedness(realm, other, false, false)?;
        }
        host.bindings.html.no_selection.borrow_mut().remove(&select);
        selection_changed(&host);
    }
    Ok(())
}

fn index_of_selected(selection: &Selection) -> i32 {
    selection
        .selected
        .iter()
        .position(|&s| s)
        .and_then(|i| i32::try_from(i).ok())
        .unwrap_or(-1)
}

// ----------------------------------------------------------------------
// HTMLSelectElement
// ----------------------------------------------------------------------

fn select_form(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, SELECT_I)?;
    form_value(realm, element)
}

fn select_type(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = this_element(realm, args, SELECT_I)?;
    let multiple = with_doc(realm, |doc| has_attr(doc, select, "multiple"))?;
    Ok(Value::from(if multiple {
        "select-multiple"
    } else {
        "select-one"
    }))
}

/// `select.options`.
static OPTIONS: Subclass = Subclass {
    interface: "HTMLOptionsCollection",
    compute: list_of_options,
    hooks: &OPTIONS_HOOKS,
};

/// `HTMLOptionsCollection`'s indexed and named properties: an
/// `HTMLCollection`'s with an indexed setter.
static OPTIONS_HOOKS: LegacyHooks = LegacyHooks {
    index_set: Some(options_index_set),
    ..collections::HTML_COLLECTION_HOOKS
};

/// `select.options`: the select's `HTMLOptionsCollection`.
fn options_collection(realm: &mut dyn Realm, select: NodeId) -> Result<Value, Throw> {
    collections::subclass_collection(realm, select, &OPTIONS).map(Value::Object)
}

fn select_options(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = this_element(realm, args, SELECT_I)?;
    options_collection(realm, select)
}

fn option_count(realm: &mut dyn Realm, select: NodeId) -> Result<usize, Throw> {
    Ok(selection(realm, select)?.options.len())
}

/// The option at `index` in `select`'s list of options.
fn option_at(realm: &mut dyn Realm, select: NodeId, index: u32) -> Result<Option<NodeId>, Throw> {
    let selection = selection(realm, select)?;
    Ok(usize::try_from(index)
        .ok()
        .and_then(|i| selection.options.get(i).copied()))
}

fn select_length_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = this_element(realm, args, SELECT_I)?;
    Ok(Value::Number(option_count(realm, select)? as f64))
}

fn select_length_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = this_element(realm, args, SELECT_I)?;
    let length = webidl::unsigned_long(realm, args.arg(0))?;
    set_length(realm, select, length)
}

/// HTML "The HTMLOptionsCollection interface", `HTMLOptionsCollection.length` setter: append new options
/// or remove the last ones.
fn set_length(realm: &mut dyn Realm, select: NodeId, length: u32) -> Result<Value, Throw> {
    let options = with_doc(realm, |doc| list_of_options(doc, select))?;
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    if length > options.len() {
        let missing = length - options.len();
        if missing > MAX_NEW_OPTIONS {
            host(realm)?.console_message(
                ConsoleLevel::Warn,
                format!("select length {length} exceeds the supported maximum; ignored."),
            );
            return Ok(Value::Undefined);
        }
        append_blank_options(realm, select, missing)?;
    } else {
        for &option in options[length..].iter().rev() {
            remove(realm, option)?;
        }
    }
    Ok(Value::Undefined)
}

/// Append `count` new empty options to `select` as one fragment.
fn append_blank_options(realm: &mut dyn Realm, select: NodeId, count: usize) -> Result<(), Throw> {
    if count == 0 {
        return Ok(());
    }
    let (fragment, created) = with_doc(realm, |doc| {
        let fragment = doc.create_fragment();
        let mut created = Vec::with_capacity(count);
        for _ in 0..count {
            let option = doc.create_html_element("option", &[]);
            // Cannot fail: a fresh element appended to a fresh fragment.
            let _ = doc.append_child(fragment, option);
            created.push(option);
        }
        (fragment, created)
    })?;
    node::adopt_into(realm, fragment, select)?;
    let result = with_doc(realm, |doc| doc.pre_insert(fragment, select, None))?;
    if let Err(e) = result {
        return Err(super::super::super::dom_exception::throw_dom_error(
            realm, &e,
        ));
    }
    post_insert(realm, &created)
}

fn select_selected_index_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = this_element(realm, args, SELECT_I)?;
    let selection = selection(realm, select)?;
    Ok(index_of_selected(&selection).into())
}

fn select_selected_index_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = this_element(realm, args, SELECT_I)?;
    let index = webidl::long(realm, args.arg(0))?;
    select_index(realm, select, usize::try_from(index).ok())?;
    Ok(Value::Undefined)
}

/// HTML §4.10.7 `value`: the value of the first selected option, or "".
fn select_value_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = this_element(realm, args, SELECT_I)?;
    let selection = selection(realm, select)?;
    let first = selection
        .options
        .iter()
        .zip(&selection.selected)
        .find(|(_, s)| **s)
        .map(|(o, _)| *o);
    match first {
        Some(option) => Ok(with_doc(realm, |doc| option_value(doc, option))?.into()),
        None => Ok(Value::from("")),
    }
}

/// `value` setter: select the first option with that value (deselecting
/// all others).
fn select_value_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = this_element(realm, args, SELECT_I)?;
    let value = webidl::dom_string(realm, args.arg(0))?;
    let index = with_doc(realm, |doc| {
        list_of_options(doc, select)
            .iter()
            .position(|&o| option_value(doc, o) == value)
    })?;
    select_index(realm, select, index)?;
    Ok(Value::Undefined)
}

fn select_item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = this_element(realm, args, SELECT_I)?;
    webidl::require_args(realm, args, 1, "item")?;
    let index = webidl::unsigned_long(realm, args.arg(0))?;
    let option = option_at(realm, select, index)?;
    wrap::node_value(realm, option)
}

/// `namedItem(name)`: the first option whose id or name is `name`.
fn select_named_item(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = this_element(realm, args, SELECT_I)?;
    webidl::require_args(realm, args, 1, "namedItem")?;
    let name = webidl::dom_string(realm, args.arg(0))?;
    let option = named_option(realm, select, &name)?;
    wrap::node_value(realm, option)
}

fn named_option(
    realm: &mut dyn Realm,
    select: NodeId,
    name: &str,
) -> Result<Option<NodeId>, Throw> {
    if name.is_empty() {
        return Ok(None);
    }
    with_doc(realm, |doc| {
        list_of_options(doc, select)
            .into_iter()
            .find(|&o| attr(doc, o, "id") == Some(name) || attr(doc, o, "name") == Some(name))
    })
}

/// `(HTMLOptionElement or HTMLOptGroupElement)` argument.
fn option_or_group_arg(realm: &mut dyn Realm, v: &Value) -> Result<NodeId, Throw> {
    let node = wrap::node_of(realm, v);
    let ok = match node {
        Some(n) => with_doc(realm, |doc| {
            doc.is_html_element(n, &atoms::OPTION) || doc.is_html_element(n, &atoms::OPTGROUP)
        })?,
        None => false,
    };
    match node {
        Some(n) if ok => Ok(n),
        _ => Err(realm.new_error(
            ErrorKind::TypeError,
            "The provided value is not an HTMLOptionElement or HTMLOptGroupElement.",
        )),
    }
}

/// HTML "The HTMLOptionsCollection interface", `HTMLOptionsCollection.add(element, before)` on `select`.
fn add_option(realm: &mut dyn Realm, select: NodeId, args: &CallArgs<'_>) -> Result<Value, Throw> {
    webidl::require_args(realm, args, 1, "add")?;
    let element = option_or_group_arg(realm, args.arg(0))?;
    // `before`: `(HTMLElement or long)?`.
    enum Before {
        None,
        Element(NodeId),
        Index(i32),
    }
    let before = match args.arg(1) {
        Value::Undefined | Value::Null => Before::None,
        v @ Value::Object(_) => match wrap::node_of(realm, v) {
            Some(n) if with_doc(realm, |doc| reflect::implements(doc, n, "HTMLElement"))? => {
                Before::Element(n)
            }
            _ => Before::Index(webidl::long(realm, v)?),
        },
        v => Before::Index(webidl::long(realm, v)?),
    };
    // Step 1: an ancestor of the select cannot be added.
    let is_ancestor = with_doc(realm, |doc| doc.is_inclusive_ancestor(element, select))?;
    if is_ancestor {
        return Err(dom_exception(
            realm,
            "HierarchyRequestError",
            "The element is an ancestor of the select.",
        ));
    }
    let reference = match before {
        Before::None => None,
        Before::Element(n) => {
            // A descendant: the select itself is not one.
            let inside = with_doc(realm, |doc| {
                n != select && doc.is_inclusive_ancestor(select, n)
            })?;
            if !inside {
                return Err(dom_exception(
                    realm,
                    "NotFoundError",
                    "The reference element is not in the select.",
                ));
            }
            Some(n)
        }
        Before::Index(i) => with_doc(realm, |doc| {
            usize::try_from(i)
                .ok()
                .and_then(|i| list_of_options(doc, select).get(i).copied())
        })?,
    };
    if reference == Some(element) {
        return Ok(Value::Undefined);
    }
    let parent = match reference {
        Some(r) => with_doc(realm, |doc| doc.parent(r))?.unwrap_or(select),
        None => select,
    };
    insert(realm, element, parent, reference)?;
    Ok(Value::Undefined)
}

fn select_add(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = this_element(realm, args, SELECT_I)?;
    add_option(realm, select, args)
}

/// `remove()` removes the select itself (`ChildNode.remove()`);
/// `remove(index)` removes that option.
fn select_remove(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = this_element(realm, args, SELECT_I)?;
    if args.args.is_empty() {
        remove(realm, select)?;
        return Ok(Value::Undefined);
    }
    let index = webidl::long(realm, args.arg(0))?;
    remove_option_at(realm, select, index)
}

fn remove_option_at(realm: &mut dyn Realm, select: NodeId, index: i32) -> Result<Value, Throw> {
    let option = with_doc(realm, |doc| {
        usize::try_from(index)
            .ok()
            .and_then(|i| list_of_options(doc, select).get(i).copied())
    })?;
    if let Some(option) = option {
        remove(realm, option)?;
    }
    Ok(Value::Undefined)
}

fn select_ref(data: &HostData) -> Option<NodeId> {
    data.downcast_ref::<NodeRef>().map(|r| r.0)
}

fn select_index_count(realm: &mut dyn Realm, data: &HostData) -> Result<u32, Throw> {
    let Some(select) = select_ref(data) else {
        return Ok(0);
    };
    Ok(u32::try_from(option_count(realm, select)?).unwrap_or(u32::MAX))
}

fn select_index_get(
    realm: &mut dyn Realm,
    data: &HostData,
    index: u32,
) -> Result<Option<Value>, Throw> {
    let Some(select) = select_ref(data) else {
        return Ok(None);
    };
    match option_at(realm, select, index)? {
        Some(o) => wrap::node_object(realm, o).map(|o| Some(Value::Object(o))),
        None => Ok(None),
    }
}

/// `select[index] = option`: as `select.options[index] = option`.
fn select_index_set(
    realm: &mut dyn Realm,
    data: &HostData,
    index: u32,
    value: &Value,
) -> Result<(), Throw> {
    match select_ref(data) {
        Some(select) => set_option_at(realm, select, index, value),
        None => Ok(()),
    }
}

/// `options[index] = option`.
fn options_index_set(
    realm: &mut dyn Realm,
    data: &HostData,
    index: u32,
    value: &Value,
) -> Result<(), Throw> {
    match collections::subclass_data_root(data, &OPTIONS) {
        Some(select) => set_option_at(realm, select, index, value),
        None => Ok(()),
    }
}

/// HTML §4.10.7 the `HTMLOptionsCollection` indexed setter, on the
/// options of `select`: null removes the option at `index`; past the end,
/// blank options pad the list up to `index`.
fn set_option_at(
    realm: &mut dyn Realm,
    select: NodeId,
    index: u32,
    value: &Value,
) -> Result<(), Throw> {
    if value.is_nullish() {
        remove_option_at(realm, select, i32::try_from(index).unwrap_or(i32::MAX))?;
        return Ok(());
    }
    let option = match wrap::node_of(realm, value) {
        Some(n) if with_doc(realm, |doc| doc.is_html_element(n, &atoms::OPTION))? => n,
        _ => {
            return Err(realm.new_error(
                ErrorKind::TypeError,
                "The provided value is not an HTMLOptionElement.",
            ));
        }
    };
    let options = with_doc(realm, |doc| list_of_options(doc, select))?;
    let index = usize::try_from(index).unwrap_or(usize::MAX);
    if index >= options.len() {
        let missing = index - options.len();
        if missing > MAX_NEW_OPTIONS {
            host(realm)?.console_message(
                ConsoleLevel::Warn,
                format!("option index {index} exceeds the supported maximum; ignored."),
            );
            return Ok(());
        }
        append_blank_options(realm, select, missing)?;
        insert(realm, option, select, None)?;
    } else {
        let old = options[index];
        if old != option {
            let parent = with_doc(realm, |doc| doc.parent(old))?.unwrap_or(select);
            node::adopt_into(realm, option, parent)?;
            let result = with_doc(realm, |doc| doc.replace_child_checked(old, option, parent))?;
            if let Err(e) = result {
                return Err(super::super::super::dom_exception::throw_dom_error(
                    realm, &e,
                ));
            }
            post_insert(realm, &[option])?;
        }
    }
    Ok(())
}

// ----------------------------------------------------------------------
// HTMLOptionsCollection
// ----------------------------------------------------------------------

fn options_root(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<NodeId, Throw> {
    collection_root(realm, args.this, &OPTIONS)
}

fn options_length_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = options_root(realm, args)?;
    Ok(Value::Number(option_count(realm, select)? as f64))
}

fn options_length_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = options_root(realm, args)?;
    let length = webidl::unsigned_long(realm, args.arg(0))?;
    set_length(realm, select, length)
}

fn options_selected_index_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = options_root(realm, args)?;
    let selection = selection(realm, select)?;
    Ok(index_of_selected(&selection).into())
}

fn options_selected_index_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = options_root(realm, args)?;
    let index = webidl::long(realm, args.arg(0))?;
    select_index(realm, select, usize::try_from(index).ok())?;
    Ok(Value::Undefined)
}

fn options_add(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = options_root(realm, args)?;
    add_option(realm, select, args)
}

fn options_remove(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let select = options_root(realm, args)?;
    webidl::require_args(realm, args, 1, "remove")?;
    let index = webidl::long(realm, args.arg(0))?;
    remove_option_at(realm, select, index)
}

// ----------------------------------------------------------------------
// datalist, option
// ----------------------------------------------------------------------

fn datalist_options(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, "HTMLDataListElement")?;
    super::super::super::collections::html_collection(
        realm,
        element,
        Filter::Custom {
            name: "options",
            compute: |doc, root| {
                doc.descendants(root)
                    .skip(1)
                    .filter(|&n| doc.is_html_element(n, &atoms::OPTION))
                    .collect()
            },
        },
    )
    .map(Value::Object)
}

/// HTML §4.10.10 `option.form`: its select's form owner.
fn option_form(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let option = this_element(realm, args, OPTION_I)?;
    let form = with_doc(realm, |doc| {
        option_select(doc, option).and_then(|s| form_owner(doc, s))
    })?;
    wrap::node_value(realm, form)
}

/// HTML §4.10.10 `option.text`: the descendant text (skipping `script`
/// elements' text) with ASCII whitespace stripped and collapsed.
fn option_text(doc: &Document, option: NodeId) -> String {
    let mut raw = String::new();
    for n in doc.descendants(option).skip(1) {
        let NodeData::Text(t) = &doc.node(n).data else {
            continue;
        };
        let in_script = doc
            .ancestors(n)
            .skip(1)
            .take_while(|&a| a != option)
            .any(|a| {
                doc.is_html_element(a, &atoms::SCRIPT)
                    || doc.is_element_named(a, &ferrite_dom::Namespace::Svg, &atoms::SCRIPT)
            });
        if !in_script {
            raw.push_str(t);
        }
    }
    crate::page::collapse_whitespace(&raw)
}

/// `option.value`: the `value` attribute, else the text.
pub(crate) fn option_value(doc: &Document, option: NodeId) -> String {
    match attr(doc, option, "value") {
        Some(v) => v.to_string(),
        None => option_text(doc, option),
    }
}

fn option_text_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let option = this_element(realm, args, OPTION_I)?;
    Ok(with_doc(realm, |doc| option_text(doc, option))?.into())
}

fn option_text_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    text::replace_all_text(realm, args, OPTION_I)
}

fn option_value_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let option = this_element(realm, args, OPTION_I)?;
    Ok(with_doc(realm, |doc| option_value(doc, option))?.into())
}

fn option_value_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect::set_string(realm, args, OPTION_I, "value")
}

/// `option.label`: the `label` attribute if present, else the text.
fn option_label_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let option = this_element(realm, args, OPTION_I)?;
    let label = with_doc(realm, |doc| match attr(doc, option, "label") {
        Some(l) => l.to_string(),
        None => option_text(doc, option),
    })?;
    Ok(label.into())
}

fn option_label_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect::set_string(realm, args, OPTION_I, "label")
}

fn option_selected_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let option = this_element(realm, args, OPTION_I)?;
    let select = with_doc(realm, |doc| option_select(doc, option))?;
    if let Some(select) = select {
        return Ok(selection(realm, select)?.is_selected(option).into());
    }
    let stored = host(realm)?
        .bindings
        .html
        .selectedness
        .borrow()
        .get(&option)
        .copied();
    Ok(match stored {
        Some((s, _)) => s,
        None => with_doc(realm, |doc| has_attr(doc, option, "selected"))?,
    }
    .into())
}

fn option_selected_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let option = this_element(realm, args, OPTION_I)?;
    let selected = webidl::boolean(args.arg(0));
    set_option_selected(realm, option, selected)?;
    Ok(Value::Undefined)
}

/// `option.index`: the index in its select's list of options, else 0.
fn option_index(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let option = this_element(realm, args, OPTION_I)?;
    let index = match with_doc(realm, |doc| option_select(doc, option))? {
        Some(select) => selection(realm, select)?
            .index
            .get(&option)
            .copied()
            .unwrap_or(0),
        None => 0,
    };
    Ok(Value::Number(index as f64))
}

/// `new Option(text, value, defaultSelected, selected)`.
fn new_option(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let text = match args.arg(0) {
        Value::Undefined => String::new(),
        v => webidl::dom_string(realm, v)?,
    };
    let value = match args.arg(1) {
        Value::Undefined => None,
        v => Some(webidl::dom_string(realm, v)?),
    };
    let default_selected = webidl::boolean(args.arg(2));
    let selected = webidl::boolean(args.arg(3));
    let option = with_doc(realm, |doc| {
        let mut attrs: Vec<(&str, &str)> = Vec::new();
        if let Some(value) = &value {
            attrs.push(("value", value.as_str()));
        }
        if default_selected {
            attrs.push(("selected", ""));
        }
        let option = doc.create_html_element("option", &attrs);
        if !text.is_empty() {
            let t = doc.create_text(text.as_str());
            // Cannot fail: fresh nodes.
            let _ = doc.append_child(option, t);
        }
        option
    })?;
    if selected != default_selected {
        store_selectedness(realm, option, selected, false)?;
    }
    wrap::node_object(realm, option).map(Value::Object)
}
