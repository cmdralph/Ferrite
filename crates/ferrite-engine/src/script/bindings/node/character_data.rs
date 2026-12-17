//! The node interfaces other than `Node`, `Document` and `Element`:
//! `DocumentFragment` (DOM §4.7), `DocumentType` (§4.6),
//! `CharacterData` (§4.10), `Text` (§4.11), `CDATASection` (§4.12),
//! `ProcessingInstruction` (§4.13) and `Comment` (§4.14).
//!
//! `CDATASection` is defined for its prototype chain only: this DOM has
//! no CDATA section nodes (`createCDATASection()` reports that).

use ferrite_dom::{Document, NodeData, NodeId};
use ferrite_script::{CallArgs, ErrorKind, InterfaceDef, MAX_STRING_LENGTH, Realm, Throw, Value};

use super::base::{attributes, character_data, character_data_changed, methods};
use crate::script::bindings::dom_exception::throw_dom_error;
use crate::script::bindings::webidl::{
    dom_string, dom_string_null_empty, require_args, string_too_long, unsigned_long,
};
use crate::script::bindings::with_doc;
use crate::script::bindings::wrap::{construct_node_object, node_value, this_node};

const fn interface(
    name: &'static str,
    parent: &'static str,
    constructor: Option<ferrite_script::NativeFn>,
) -> InterfaceDef {
    InterfaceDef {
        name,
        parent: Some(parent),
        constructor,
        constructor_length: 0,
        methods: &[],
        attributes: &[],
        constants: &[],
        static_methods: &[],
        global: true,
    }
}

/// DOM §4.7 `DocumentFragment`.
pub(crate) const DOCUMENT_FRAGMENT: InterfaceDef =
    interface("DocumentFragment", "Node", Some(construct_fragment));

/// DOM §4.6 `DocumentType`.
pub(crate) const DOCUMENT_TYPE: InterfaceDef = InterfaceDef {
    attributes: attributes![
        "name" => doctype_name,
        "publicId" => doctype_public_id,
        "systemId" => doctype_system_id,
    ],
    ..interface("DocumentType", "Node", None)
};

/// DOM §4.10 `CharacterData`.
pub(crate) const CHARACTER_DATA: InterfaceDef = InterfaceDef {
    methods: methods![
        "substringData" / 2 => substring_data,
        "appendData" / 1 => append_data,
        "insertData" / 2 => insert_data,
        "deleteData" / 2 => delete_data,
        "replaceData" / 3 => replace_data,
    ],
    attributes: attributes![
        "data" => data_get / data_set,
        "length" => length,
    ],
    ..interface("CharacterData", "Node", None)
};

/// DOM §4.11 `Text`.
pub(crate) const TEXT: InterfaceDef = InterfaceDef {
    methods: methods!["splitText" / 1 => split_text],
    attributes: attributes!["wholeText" => whole_text],
    ..interface("Text", "CharacterData", Some(construct_text))
};

/// DOM §4.12 `CDATASection`.
pub(crate) const CDATA_SECTION: InterfaceDef = interface("CDATASection", "Text", None);

/// DOM §4.14 `Comment`.
pub(crate) const COMMENT: InterfaceDef =
    interface("Comment", "CharacterData", Some(construct_comment));

/// DOM §4.13 `ProcessingInstruction`.
pub(crate) const PROCESSING_INSTRUCTION: InterfaceDef = InterfaceDef {
    attributes: attributes!["target" => target],
    ..interface("ProcessingInstruction", "CharacterData", None)
};

/// The node `this` wraps when it is one `matches` accepts: "Illegal
/// invocation" otherwise.
fn this_kind(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    matches: fn(&NodeData) -> bool,
) -> Result<NodeId, Throw> {
    let node = this_node(realm, args)?;
    if with_doc(realm, |doc| matches(doc.data(node)))? {
        Ok(node)
    } else {
        Err(realm.new_error(ErrorKind::TypeError, "Illegal invocation"))
    }
}

fn is_character_data(data: &NodeData) -> bool {
    matches!(
        data,
        NodeData::Text(_) | NodeData::Comment(_) | NodeData::ProcessingInstruction { .. }
    )
}

/// An optional `DOMString data = ""` constructor argument.
fn initial_data(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<String, Throw> {
    match args.arg(0) {
        Value::Undefined => Ok(String::new()),
        v => dom_string(realm, v),
    }
}

/// `new DocumentFragment()`: its node document is the window's document.
fn construct_fragment(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = with_doc(realm, Document::create_fragment)?;
    let object = construct_node_object(realm, node, args.new_target, "DocumentFragment")?;
    Ok(Value::Object(object))
}

/// `new Text(data)`.
fn construct_text(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = initial_data(realm, args)?;
    let node = with_doc(realm, |doc| doc.create_text(data))?;
    let object = construct_node_object(realm, node, args.new_target, "Text")?;
    Ok(Value::Object(object))
}

/// `new Comment(data)`.
fn construct_comment(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = initial_data(realm, args)?;
    let node = with_doc(realm, |doc| doc.create_comment(data))?;
    let object = construct_node_object(realm, node, args.new_target, "Comment")?;
    Ok(Value::Object(object))
}

/// A string field of a doctype.
fn doctype_field(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    field: fn(&ferrite_dom::DoctypeData) -> &str,
) -> Result<Value, Throw> {
    let node = this_kind(realm, args, |d| matches!(d, NodeData::Doctype(_)))?;
    let value = with_doc(realm, |doc| match doc.data(node) {
        NodeData::Doctype(d) => field(d).to_owned(),
        _ => String::new(),
    })?;
    Ok(Value::String(value))
}

fn doctype_name(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    doctype_field(realm, args, |d| &d.name)
}

fn doctype_public_id(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    doctype_field(realm, args, |d| &d.public_id)
}

fn doctype_system_id(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    doctype_field(realm, args, |d| &d.system_id)
}

fn target(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_kind(realm, args, |d| {
        matches!(d, NodeData::ProcessingInstruction { .. })
    })?;
    let value = with_doc(realm, |doc| match doc.data(node) {
        NodeData::ProcessingInstruction { target, .. } => target.clone(),
        _ => String::new(),
    })?;
    Ok(Value::String(value))
}

fn this_character_data(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<NodeId, Throw> {
    this_kind(realm, args, is_character_data)
}

/// An `unsigned long` offset or count argument.
fn offset_arg(realm: &mut dyn Realm, args: &CallArgs<'_>, i: usize) -> Result<usize, Throw> {
    let n = unsigned_long(realm, args.arg(i))?;
    Ok(usize::try_from(n).unwrap_or(usize::MAX))
}

/// Run a data change; DOM errors become exceptions; a script parent's
/// children changed.
fn change_data(
    realm: &mut dyn Realm,
    node: NodeId,
    f: impl FnOnce(&mut Document) -> Result<(), ferrite_dom::error::DomError>,
) -> Result<Value, Throw> {
    with_doc(realm, f)?.map_err(|e| throw_dom_error(realm, &e))?;
    character_data_changed(realm, node)?;
    Ok(Value::Undefined)
}

/// [`change_data`] for "replace data" (DOM §4.10) of `count` code units at
/// `offset` with `data`: a RangeError if the node's data would be longer
/// than a string can be. Without it, data could double with every call.
fn splice_data(
    realm: &mut dyn Realm,
    node: NodeId,
    (offset, count): (usize, usize),
    data: &str,
    f: impl FnOnce(&mut Document) -> Result<(), ferrite_dom::error::DomError>,
) -> Result<Value, Throw> {
    let fits = with_doc(realm, |doc| {
        // UTF-16 never has more units than UTF-8 has bytes: the units are
        // counted near the limit only.
        let old = character_data(doc, node).unwrap_or_default();
        old.len().saturating_add(data.len()) <= MAX_STRING_LENGTH || {
            let length = doc.length_utf16(node);
            // An offset beyond the end is another error.
            let Some(after) = length.checked_sub(offset) else {
                return true;
            };
            length - count.min(after) + data.encode_utf16().count() <= MAX_STRING_LENGTH
        }
    })?;
    if !fits {
        return Err(string_too_long(realm));
    }
    change_data(realm, node, f)
}

fn data_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_character_data(realm, args)?;
    let data = with_doc(realm, |doc| {
        character_data(doc, node).unwrap_or_default().to_owned()
    })?;
    Ok(Value::String(data))
}

/// Setting `data` (`[LegacyNullToEmptyString]`): "replace data" of the
/// whole node.
fn data_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_character_data(realm, args)?;
    require_args(realm, args, 1, "CharacterData.data")?;
    let value = dom_string_null_empty(realm, args.arg(0))?;
    change_data(realm, node, |doc| {
        let length = doc.length_utf16(node);
        doc.replace_data(node, 0, length, &value)
    })
}

/// `length` in UTF-16 code units.
fn length(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_character_data(realm, args)?;
    let length = with_doc(realm, |doc| doc.length_utf16(node))?;
    Ok(Value::from(u32::try_from(length).unwrap_or(u32::MAX)))
}

fn substring_data(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_character_data(realm, args)?;
    require_args(realm, args, 2, "CharacterData.substringData")?;
    let offset = offset_arg(realm, args, 0)?;
    let count = offset_arg(realm, args, 1)?;
    let s = with_doc(realm, |doc| doc.substring_data(node, offset, count))?
        .map_err(|e| throw_dom_error(realm, &e))?;
    Ok(Value::String(s))
}

fn append_data(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_character_data(realm, args)?;
    require_args(realm, args, 1, "CharacterData.appendData")?;
    let data = dom_string(realm, args.arg(0))?;
    splice_data(realm, node, (0, 0), &data, |doc| {
        doc.append_data(node, &data)
    })
}

fn insert_data(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_character_data(realm, args)?;
    require_args(realm, args, 2, "CharacterData.insertData")?;
    let offset = offset_arg(realm, args, 0)?;
    let data = dom_string(realm, args.arg(1))?;
    splice_data(realm, node, (offset, 0), &data, |doc| {
        doc.insert_data(node, offset, &data)
    })
}

fn delete_data(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_character_data(realm, args)?;
    require_args(realm, args, 2, "CharacterData.deleteData")?;
    let offset = offset_arg(realm, args, 0)?;
    let count = offset_arg(realm, args, 1)?;
    change_data(realm, node, |doc| doc.delete_data(node, offset, count))
}

fn replace_data(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_character_data(realm, args)?;
    require_args(realm, args, 3, "CharacterData.replaceData")?;
    let offset = offset_arg(realm, args, 0)?;
    let count = offset_arg(realm, args, 1)?;
    let data = dom_string(realm, args.arg(2))?;
    splice_data(realm, node, (offset, count), &data, |doc| {
        doc.replace_data(node, offset, count, &data)
    })
}

/// `splitText(offset)` (DOM §4.11 "split a Text node"): the new node
/// shares the original's node document, also when it has no parent to
/// be inserted into.
fn split_text(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_kind(realm, args, |d| matches!(d, NodeData::Text(_)))?;
    require_args(realm, args, 1, "Text.splitText")?;
    let offset = offset_arg(realm, args, 0)?;
    let new = with_doc(realm, |doc| {
        let new = doc.split_text(node, offset)?;
        let document = doc.node_document(node);
        doc.assign_to_document(new, document);
        Ok(new)
    })?
    .map_err(|e| throw_dom_error(realm, &e))?;
    character_data_changed(realm, node)?;
    node_value(realm, Some(new))
}

/// `wholeText`: the data of the contiguous Text nodes around this one,
/// in tree order.
fn whole_text(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_kind(realm, args, |d| matches!(d, NodeData::Text(_)))?;
    let text = with_doc(realm, |doc| {
        let is_text = |n: NodeId| matches!(doc.data(n), NodeData::Text(_));
        let mut start = node;
        while let Some(prev) = doc.prev_sibling(start).filter(|&p| is_text(p)) {
            start = prev;
        }
        let mut out = String::new();
        let mut cur = Some(start);
        while let Some(c) = cur.filter(|&c| is_text(c)) {
            out.push_str(doc.text(c).unwrap_or_default());
            cur = doc.next_sibling(c);
        }
        out
    })?;
    Ok(Value::String(text))
}
