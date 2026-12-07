//! Tables (HTML §4.9): `HTMLTableElement` and its caption, column,
//! section, row and cell elements, with the table model's collections
//! (`rows`, `tBodies`, `cells`) and editing operations.

use ferrite_dom::{Atom, Document, NodeId, atoms};
use ferrite_script::{CallArgs, ErrorKind, InterfaceDef, Realm, Throw, Value};

use super::super::collections::{self, Filter};
use super::super::dom_exception::{dom_exception, throw_dom_error};
use super::super::{node, post_insert, webidl, with_doc, wrap};
use super::interface;
use super::reflect::{Enumerated, implements, this_element};

const TABLE_I: &str = "HTMLTableElement";
const SECTION_I: &str = "HTMLTableSectionElement";
const ROW_I: &str = "HTMLTableRowElement";
const CELL_I: &str = "HTMLTableCellElement";
const COL_I: &str = "HTMLTableColElement";

/// HTML §4.9.1 `HTMLTableElement`.
pub(crate) const TABLE: InterfaceDef = interface(
    "HTMLTableElement",
    "HTMLElement",
    &[
        accessor!("caption", caption_get, caption_set),
        accessor!("tHead", thead_get, thead_set),
        accessor!("tFoot", tfoot_get, tfoot_set),
        readonly!("tBodies", tbodies),
        readonly!("rows", table_rows_get),
        // HTML §16.3 obsolete members.
        string!(TABLE_I, "align", "align"),
        string!(TABLE_I, "border", "border"),
        string!(TABLE_I, "frame", "frame"),
        string!(TABLE_I, "rules", "rules"),
        string!(TABLE_I, "summary", "summary"),
        string!(TABLE_I, "width", "width"),
        string_null_empty!(TABLE_I, "bgColor", "bgcolor"),
        string_null_empty!(TABLE_I, "cellPadding", "cellpadding"),
        string_null_empty!(TABLE_I, "cellSpacing", "cellspacing"),
    ],
    &[
        method!("createCaption", 0, create_caption),
        method!("deleteCaption", 0, delete_caption),
        method!("createTHead", 0, create_thead),
        method!("deleteTHead", 0, delete_thead),
        method!("createTFoot", 0, create_tfoot),
        method!("deleteTFoot", 0, delete_tfoot),
        method!("createTBody", 0, create_tbody),
        method!("insertRow", 0, table_insert_row),
        method!("deleteRow", 1, table_delete_row),
    ],
);

/// HTML §4.9.2 `HTMLTableCaptionElement`.
pub(crate) const CAPTION: InterfaceDef = interface(
    "HTMLTableCaptionElement",
    "HTMLElement",
    &[string!("HTMLTableCaptionElement", "align", "align")],
    &[],
);

/// HTML §4.9.3–§4.9.4 `HTMLTableColElement` (`colgroup`, `col`).
pub(crate) const COL: InterfaceDef = interface(
    "HTMLTableColElement",
    "HTMLElement",
    &[
        unsigned_long_clamped!(COL_I, "span", "span", 1, 1, 1000),
        string!(COL_I, "align", "align"),
        string!(COL_I, "ch", "char"),
        string!(COL_I, "chOff", "charoff"),
        string!(COL_I, "vAlign", "valign"),
        string!(COL_I, "width", "width"),
    ],
    &[],
);

/// HTML §4.9.5–§4.9.7 `HTMLTableSectionElement` (`tbody`, `thead`,
/// `tfoot`).
pub(crate) const SECTION: InterfaceDef = interface(
    "HTMLTableSectionElement",
    "HTMLElement",
    &[
        readonly!("rows", section_rows_get),
        string!(SECTION_I, "align", "align"),
        string!(SECTION_I, "ch", "char"),
        string!(SECTION_I, "chOff", "charoff"),
        string!(SECTION_I, "vAlign", "valign"),
    ],
    &[
        method!("insertRow", 0, section_insert_row),
        method!("deleteRow", 1, section_delete_row),
    ],
);

/// HTML §4.9.8 `HTMLTableRowElement`.
pub(crate) const ROW: InterfaceDef = interface(
    "HTMLTableRowElement",
    "HTMLElement",
    &[
        readonly!("rowIndex", row_index),
        readonly!("sectionRowIndex", section_row_index),
        readonly!("cells", cells_get),
        string!(ROW_I, "align", "align"),
        string!(ROW_I, "ch", "char"),
        string!(ROW_I, "chOff", "charoff"),
        string!(ROW_I, "vAlign", "valign"),
        string_null_empty!(ROW_I, "bgColor", "bgcolor"),
    ],
    &[
        method!("insertCell", 0, insert_cell),
        method!("deleteCell", 1, delete_cell),
    ],
);

/// HTML §4.9.11 `scope`.
const SCOPE: Enumerated = Enumerated {
    keywords: &[
        ("row", "row"),
        ("col", "col"),
        ("rowgroup", "rowgroup"),
        ("colgroup", "colgroup"),
    ],
    missing: None,
    invalid: None,
    empty: None,
};

/// HTML §4.9.9–§4.9.11 `HTMLTableCellElement` (`td`, `th`).
pub(crate) const CELL: InterfaceDef = interface(
    "HTMLTableCellElement",
    "HTMLElement",
    &[
        unsigned_long_clamped!(CELL_I, "colSpan", "colspan", 1, 1, 1000),
        unsigned_long_clamped!(CELL_I, "rowSpan", "rowspan", 1, 0, 65534),
        string!(CELL_I, "headers", "headers"),
        readonly!("cellIndex", cell_index),
        enumerated!(CELL_I, "scope", "scope", &SCOPE),
        string!(CELL_I, "abbr", "abbr"),
        // HTML §16.3 obsolete members.
        string!(CELL_I, "align", "align"),
        string!(CELL_I, "axis", "axis"),
        string!(CELL_I, "height", "height"),
        string!(CELL_I, "width", "width"),
        string!(CELL_I, "ch", "char"),
        string!(CELL_I, "chOff", "charoff"),
        boolean!(CELL_I, "noWrap", "nowrap"),
        string!(CELL_I, "vAlign", "valign"),
        string_null_empty!(CELL_I, "bgColor", "bgcolor"),
    ],
    &[],
);

// ----------------------------------------------------------------------
// The table model's collections
// ----------------------------------------------------------------------

fn is(doc: &Document, node: NodeId, local: &Atom) -> bool {
    doc.is_html_element(node, local)
}

fn is_section(doc: &Document, node: NodeId) -> bool {
    is(doc, node, &atoms::THEAD) || is(doc, node, &atoms::TBODY) || is(doc, node, &atoms::TFOOT)
}

fn child_of(doc: &Document, parent: NodeId, local: &Atom) -> Option<NodeId> {
    doc.element_children(parent).find(|&c| is(doc, c, local))
}

fn rows_of(doc: &Document, parent: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    doc.element_children(parent)
        .filter(move |&c| is(doc, c, &atoms::TR))
}

/// HTML §4.9.1 `table.rows`: the `tr` children of the `thead` children,
/// then those of the table itself and of its `tbody` children (in tree
/// order), then those of the `tfoot` children.
pub(crate) fn table_rows(doc: &Document, table: NodeId) -> Vec<NodeId> {
    let mut rows = Vec::new();
    for c in doc.element_children(table) {
        if is(doc, c, &atoms::THEAD) {
            rows.extend(rows_of(doc, c));
        }
    }
    for c in doc.element_children(table) {
        if is(doc, c, &atoms::TR) {
            rows.push(c);
        } else if is(doc, c, &atoms::TBODY) {
            rows.extend(rows_of(doc, c));
        }
    }
    for c in doc.element_children(table) {
        if is(doc, c, &atoms::TFOOT) {
            rows.extend(rows_of(doc, c));
        }
    }
    rows
}

fn section_rows(doc: &Document, section: NodeId) -> Vec<NodeId> {
    rows_of(doc, section).collect()
}

fn row_cells(doc: &Document, row: NodeId) -> Vec<NodeId> {
    doc.element_children(row)
        .filter(|&c| is(doc, c, &atoms::TD) || is(doc, c, &atoms::TH))
        .collect()
}

fn table_bodies(doc: &Document, table: NodeId) -> Vec<NodeId> {
    doc.element_children(table)
        .filter(|&c| is(doc, c, &atoms::TBODY))
        .collect()
}

fn table_rows_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let table = this_element(realm, args, TABLE_I)?;
    let filter = Filter::Custom {
        name: "rows",
        compute: table_rows,
    };
    collections::html_collection(realm, table, filter).map(Value::Object)
}

fn tbodies(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let table = this_element(realm, args, TABLE_I)?;
    let filter = Filter::Custom {
        name: "tBodies",
        compute: table_bodies,
    };
    collections::html_collection(realm, table, filter).map(Value::Object)
}

fn section_rows_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let section = this_element(realm, args, SECTION_I)?;
    let filter = Filter::Custom {
        name: "rows",
        compute: section_rows,
    };
    collections::html_collection(realm, section, filter).map(Value::Object)
}

fn cells_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let row = this_element(realm, args, ROW_I)?;
    let filter = Filter::Custom {
        name: "cells",
        compute: row_cells,
    };
    collections::html_collection(realm, row, filter).map(Value::Object)
}

// ----------------------------------------------------------------------
// Tree changes
// ----------------------------------------------------------------------

/// Create an HTML element `local` of the document.
fn create(realm: &mut dyn Realm, local: &str) -> Result<NodeId, Throw> {
    with_doc(realm, |doc| doc.create_html_element(local, &[]))
}

/// Pre-insert `node` into `parent` before `child`, with adoption and the
/// post-insertion steps.
pub(crate) fn insert(
    realm: &mut dyn Realm,
    node_id: NodeId,
    parent: NodeId,
    child: Option<NodeId>,
) -> Result<(), Throw> {
    node::adopt_into(realm, node_id, parent)?;
    match with_doc(realm, |doc| doc.pre_insert(node_id, parent, child))? {
        Ok(_) => post_insert(realm, &[node_id]),
        Err(e) => Err(throw_dom_error(realm, &e)),
    }
}

/// DOM "remove" `node` (no-op without a parent).
pub(crate) fn remove(realm: &mut dyn Realm, node_id: NodeId) -> Result<(), Throw> {
    with_doc(realm, |doc| doc.remove(node_id))
}

fn index_size_error(realm: &mut dyn Realm) -> Throw {
    dom_exception(
        realm,
        "IndexSizeError",
        "The index is not in the allowed range.",
    )
}

/// The optional `long index = -1` argument.
fn index_arg(realm: &mut dyn Realm, args: &CallArgs<'_>, i: usize) -> Result<i32, Throw> {
    match args.arg(i) {
        Value::Undefined => Ok(-1),
        v => webidl::long(realm, v),
    }
}

fn caption_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let table = this_element(realm, args, TABLE_I)?;
    let caption = with_doc(realm, |doc| child_of(doc, table, &atoms::CAPTION))?;
    wrap::node_value(realm, caption)
}

/// The nullable element argument of a setter, checked against `iface`
/// (TypeError otherwise).
fn element_arg(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
) -> Result<Option<NodeId>, Throw> {
    let v = args.arg(0);
    if v.is_nullish() {
        return Ok(None);
    }
    let node = wrap::node_of(realm, v);
    let ok = match node {
        Some(n) => with_doc(realm, |doc| implements(doc, n, iface))?,
        None => false,
    };
    match node {
        Some(n) if ok => Ok(Some(n)),
        _ => {
            let message = format!("The provided value is not of type '{iface}'.");
            Err(realm.new_error(ErrorKind::TypeError, &message))
        }
    }
}

/// `caption` setter: remove the first caption, then insert the new one
/// as the first child.
fn caption_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let table = this_element(realm, args, TABLE_I)?;
    let caption = element_arg(realm, args, "HTMLTableCaptionElement")?;
    if let Some(old) = with_doc(realm, |doc| child_of(doc, table, &atoms::CAPTION))? {
        remove(realm, old)?;
    }
    if let Some(caption) = caption {
        let first = with_doc(realm, |doc| doc.first_child(table))?;
        insert(realm, caption, table, first)?;
    }
    Ok(Value::Undefined)
}

fn create_caption(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let table = this_element(realm, args, TABLE_I)?;
    if let Some(caption) = with_doc(realm, |doc| child_of(doc, table, &atoms::CAPTION))? {
        return wrap::node_object(realm, caption).map(Value::Object);
    }
    let caption = create(realm, "caption")?;
    let first = with_doc(realm, |doc| doc.first_child(table))?;
    insert(realm, caption, table, first)?;
    wrap::node_object(realm, caption).map(Value::Object)
}

fn delete_first(realm: &mut dyn Realm, args: &CallArgs<'_>, local: &Atom) -> Result<Value, Throw> {
    let table = this_element(realm, args, TABLE_I)?;
    if let Some(old) = with_doc(realm, |doc| child_of(doc, table, local))? {
        remove(realm, old)?;
    }
    Ok(Value::Undefined)
}

fn delete_caption(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    delete_first(realm, args, &atoms::CAPTION)
}

fn thead_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let table = this_element(realm, args, TABLE_I)?;
    let thead = with_doc(realm, |doc| child_of(doc, table, &atoms::THEAD))?;
    wrap::node_value(realm, thead)
}

/// Where a `thead` goes: before the first element child that is neither
/// a `caption` nor a `colgroup`.
fn thead_position(doc: &Document, table: NodeId) -> Option<NodeId> {
    doc.element_children(table)
        .find(|&c| !is(doc, c, &atoms::CAPTION) && !is(doc, c, &atoms::COLGROUP))
}

fn hierarchy_error(realm: &mut dyn Realm, what: &str) -> Throw {
    dom_exception(
        realm,
        "HierarchyRequestError",
        &format!("The provided element is not a {what} element."),
    )
}

fn thead_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let table = this_element(realm, args, TABLE_I)?;
    let section = element_arg(realm, args, SECTION_I)?;
    if let Some(s) = section
        && !with_doc(realm, |doc| is(doc, s, &atoms::THEAD))?
    {
        return Err(hierarchy_error(realm, "thead"));
    }
    if let Some(old) = with_doc(realm, |doc| child_of(doc, table, &atoms::THEAD))? {
        remove(realm, old)?;
    }
    if let Some(section) = section {
        let before = with_doc(realm, |doc| thead_position(doc, table))?;
        insert(realm, section, table, before)?;
    }
    Ok(Value::Undefined)
}

fn create_thead(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let table = this_element(realm, args, TABLE_I)?;
    if let Some(thead) = with_doc(realm, |doc| child_of(doc, table, &atoms::THEAD))? {
        return wrap::node_object(realm, thead).map(Value::Object);
    }
    let thead = create(realm, "thead")?;
    let before = with_doc(realm, |doc| thead_position(doc, table))?;
    insert(realm, thead, table, before)?;
    wrap::node_object(realm, thead).map(Value::Object)
}

fn delete_thead(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    delete_first(realm, args, &atoms::THEAD)
}

fn tfoot_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let table = this_element(realm, args, TABLE_I)?;
    let tfoot = with_doc(realm, |doc| child_of(doc, table, &atoms::TFOOT))?;
    wrap::node_value(realm, tfoot)
}

fn tfoot_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let table = this_element(realm, args, TABLE_I)?;
    let section = element_arg(realm, args, SECTION_I)?;
    if let Some(s) = section
        && !with_doc(realm, |doc| is(doc, s, &atoms::TFOOT))?
    {
        return Err(hierarchy_error(realm, "tfoot"));
    }
    if let Some(old) = with_doc(realm, |doc| child_of(doc, table, &atoms::TFOOT))? {
        remove(realm, old)?;
    }
    if let Some(section) = section {
        insert(realm, section, table, None)?;
    }
    Ok(Value::Undefined)
}

fn create_tfoot(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let table = this_element(realm, args, TABLE_I)?;
    if let Some(tfoot) = with_doc(realm, |doc| child_of(doc, table, &atoms::TFOOT))? {
        return wrap::node_object(realm, tfoot).map(Value::Object);
    }
    let tfoot = create(realm, "tfoot")?;
    insert(realm, tfoot, table, None)?;
    wrap::node_object(realm, tfoot).map(Value::Object)
}

fn delete_tfoot(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    delete_first(realm, args, &atoms::TFOOT)
}

/// `createTBody()`: a new `tbody` right after the last `tbody` child (or
/// at the end).
fn create_tbody(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let table = this_element(realm, args, TABLE_I)?;
    let tbody = create(realm, "tbody")?;
    let before = with_doc(realm, |doc| {
        table_bodies(doc, table)
            .last()
            .and_then(|&last| doc.next_sibling(last))
    })?;
    insert(realm, tbody, table, before)?;
    wrap::node_object(realm, tbody).map(Value::Object)
}

/// HTML §4.9.1 `insertRow(index)`.
fn table_insert_row(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let table = this_element(realm, args, TABLE_I)?;
    let index = index_arg(realm, args, 0)?;
    let (rows, last_body) = with_doc(realm, |doc| {
        (
            table_rows(doc, table),
            table_bodies(doc, table).last().copied(),
        )
    })?;
    let count = rows.len();
    if index < -1 || usize::try_from(index).is_ok_and(|i| i > count) {
        return Err(index_size_error(realm));
    }
    let row = create(realm, "tr")?;
    if rows.is_empty() {
        match last_body {
            Some(body) => insert(realm, row, body, None)?,
            None => {
                let body = create(realm, "tbody")?;
                // A fresh `tr` into a fresh `tbody` cannot violate the
                // hierarchy constraints.
                let _ = with_doc(realm, |doc| doc.append_child(body, row))?;
                insert(realm, body, table, None)?;
            }
        }
    } else if index == -1 || usize::try_from(index).is_ok_and(|i| i == count) {
        let parent = with_doc(realm, |doc| rows.last().and_then(|&r| doc.parent(r)))?;
        insert(realm, row, parent.unwrap_or(table), None)?;
    } else {
        let reference = usize::try_from(index)
            .ok()
            .and_then(|i| rows.get(i).copied());
        let parent = with_doc(realm, |doc| reference.and_then(|r| doc.parent(r)))?;
        insert(realm, row, parent.unwrap_or(table), reference)?;
    }
    wrap::node_object(realm, row).map(Value::Object)
}

/// `deleteRow(index)` on a list of rows: −1 removes the last row (if
/// any); other indices outside the list throw IndexSizeError.
fn delete_row_of(realm: &mut dyn Realm, rows: &[NodeId], index: i32) -> Result<Value, Throw> {
    let target = if index == -1 {
        rows.last().copied()
    } else {
        match usize::try_from(index).ok().and_then(|i| rows.get(i)) {
            Some(&row) => Some(row),
            None => return Err(index_size_error(realm)),
        }
    };
    if let Some(row) = target {
        remove(realm, row)?;
    }
    Ok(Value::Undefined)
}

fn table_delete_row(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let table = this_element(realm, args, TABLE_I)?;
    webidl::require_args(realm, args, 1, "deleteRow")?;
    let index = webidl::long(realm, args.arg(0))?;
    let rows = with_doc(realm, |doc| table_rows(doc, table))?;
    delete_row_of(realm, &rows, index)
}

/// Insert a new `local` child of `parent` at `index` among `items` (−1
/// or `items.len()` appends).
fn insert_at(
    realm: &mut dyn Realm,
    parent: NodeId,
    items: &[NodeId],
    index: i32,
    local: &str,
) -> Result<Value, Throw> {
    let count = items.len();
    if index < -1 || usize::try_from(index).is_ok_and(|i| i > count) {
        return Err(index_size_error(realm));
    }
    let new = create(realm, local)?;
    let reference = usize::try_from(index)
        .ok()
        .and_then(|i| items.get(i).copied());
    insert(realm, new, parent, reference)?;
    wrap::node_object(realm, new).map(Value::Object)
}

fn section_insert_row(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let section = this_element(realm, args, SECTION_I)?;
    let index = index_arg(realm, args, 0)?;
    let rows = with_doc(realm, |doc| section_rows(doc, section))?;
    insert_at(realm, section, &rows, index, "tr")
}

fn section_delete_row(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let section = this_element(realm, args, SECTION_I)?;
    webidl::require_args(realm, args, 1, "deleteRow")?;
    let index = webidl::long(realm, args.arg(0))?;
    let rows = with_doc(realm, |doc| section_rows(doc, section))?;
    delete_row_of(realm, &rows, index)
}

fn insert_cell(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let row = this_element(realm, args, ROW_I)?;
    let index = index_arg(realm, args, 0)?;
    let cells = with_doc(realm, |doc| row_cells(doc, row))?;
    insert_at(realm, row, &cells, index, "td")
}

fn delete_cell(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let row = this_element(realm, args, ROW_I)?;
    webidl::require_args(realm, args, 1, "deleteCell")?;
    let index = webidl::long(realm, args.arg(0))?;
    let cells = with_doc(realm, |doc| row_cells(doc, row))?;
    let target = if index == -1 {
        cells.last().copied()
    } else {
        match usize::try_from(index).ok().and_then(|i| cells.get(i)) {
            Some(&cell) => Some(cell),
            None => return Err(index_size_error(realm)),
        }
    };
    if let Some(cell) = target {
        remove(realm, cell)?;
    }
    Ok(Value::Undefined)
}

fn position_value(position: Option<usize>) -> Value {
    position
        .and_then(|p| i32::try_from(p).ok())
        .unwrap_or(-1)
        .into()
}

/// HTML §4.9.8 `rowIndex`: the row's index in its table's `rows`, if its
/// parent is the table or a section whose parent is a table.
fn row_index(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let row = this_element(realm, args, ROW_I)?;
    let position = with_doc(realm, |doc| {
        let parent = doc.parent(row)?;
        let table = if is(doc, parent, &atoms::TABLE) {
            parent
        } else if is_section(doc, parent) {
            doc.parent(parent).filter(|&t| is(doc, t, &atoms::TABLE))?
        } else {
            return None;
        };
        table_rows(doc, table).iter().position(|&r| r == row)
    })?;
    Ok(position_value(position))
}

/// HTML §4.9.8 `sectionRowIndex`: the index in the parent table's or
/// section's `rows`.
fn section_row_index(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let row = this_element(realm, args, ROW_I)?;
    let position = with_doc(realm, |doc| {
        let parent = doc.parent(row)?;
        let rows = if is(doc, parent, &atoms::TABLE) {
            table_rows(doc, parent)
        } else if is_section(doc, parent) {
            section_rows(doc, parent)
        } else {
            return None;
        };
        rows.iter().position(|&r| r == row)
    })?;
    Ok(position_value(position))
}

/// HTML §4.9.11 `cellIndex`: the index in the parent row's `cells`.
fn cell_index(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let cell = this_element(realm, args, CELL_I)?;
    let position = with_doc(realm, |doc| {
        let parent = doc.parent(cell).filter(|&p| is(doc, p, &atoms::TR))?;
        row_cells(doc, parent).iter().position(|&c| c == cell)
    })?;
    Ok(position_value(position))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_rows_follow_the_html_order() {
        let mut doc = Document::new();
        let table = doc.create_html_element("table", &[]);
        let foot = doc.create_html_element("tfoot", &[]);
        let f1 = doc.create_html_element("tr", &[]);
        let body = doc.create_html_element("tbody", &[]);
        let b1 = doc.create_html_element("tr", &[]);
        let direct = doc.create_html_element("tr", &[]);
        let head = doc.create_html_element("thead", &[]);
        let h1 = doc.create_html_element("tr", &[]);
        for (p, c) in [
            (table, foot),
            (foot, f1),
            (table, body),
            (body, b1),
            (table, direct),
            (table, head),
            (head, h1),
        ] {
            doc.append_child(p, c).unwrap();
        }
        assert_eq!(table_rows(&doc, table), vec![h1, b1, direct, f1]);
    }
}
