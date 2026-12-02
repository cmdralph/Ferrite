//! Element-specific hooks the parser triggers: "finish parsing the children
//! of an element" (§13.2.4.2) runs the HTML element children parsed steps,
//! and inserting `option`/`selectedcontent` elements runs their insertion
//! steps. The only ones with a visible effect on the parsed tree are those of
//! the customizable `select` (WHATWG HTML §4.10.7 "The select element",
//! §4.10.10 "The option element", §4.10.17 "The selectedcontent element"):
//! a `selectedcontent` element inside a `select` mirrors a clone of the
//! selected `option`'s children.
//!
//! The DOM has no form-control state yet (Milestone 5), so selectedness is
//! derived from attributes: for a parser-built tree (no script, no user
//! interaction) the option selected by the "selectedness setting algorithm"
//! is the last option with a `selected` attribute, or else, when the display
//! size is 1, the first non-disabled option.
//!
//! The spec updates `selectedcontent` elements at several points during
//! parsing (option/selectedcontent insertion steps, which run while
//! connected, and option children parsed steps). Without script nothing can
//! observe the intermediate states, so this module records which `select`s
//! those steps would update and performs one update per `select` when
//! parsing stops; the final tree is the same, and the cost stays linear in
//! the number of updated selects instead of quadratic in their options.
//! The selectedness checks of the option children parsed steps (needed only
//! until a select is due for an update) share a work budget; past it an
//! option is assumed selected, which can at most add an update in a
//! pathological fragment parse. Once scripts can run during parsing
//! (Milestone 4) these steps move to the DOM layer and run eagerly.

use std::collections::HashSet;

use ferrite_dom::{Document, Namespace, NodeData, NodeId, atoms};

use super::stack::{is_html_named, is_html_one_of};
use super::{CLONE_NODE_COST, TreeBuilder};

/// The option's nearest ancestor `select` ("get the nearest ancestor
/// select", §4.10.10).
fn nearest_ancestor_select(doc: &Document, option: NodeId) -> Option<NodeId> {
    let mut seen_optgroup = false;
    let mut cur = doc.parent(option);
    while let Some(n) = cur {
        if is_html_one_of(doc, n, &["datalist", "hr", "option"]) {
            return None;
        }
        if is_html_named(doc, n, "optgroup") {
            if seen_optgroup {
                return None;
            }
            seen_optgroup = true;
        }
        if is_html_named(doc, n, "select") {
            return Some(n);
        }
        cur = doc.parent(n);
    }
    None
}

/// "Recalculate a selectedcontent element's disabledness" (§4.10.17):
/// returns the nearest ancestor `select` and whether the element is
/// disabled.
fn selectedcontent_select(doc: &Document, sc: NodeId) -> (Option<NodeId>, bool) {
    let mut nearest = None;
    let mut cur = doc.parent(sc);
    while let Some(n) = cur {
        if is_html_named(doc, n, "select") {
            if nearest.is_none() {
                nearest = Some(n);
            } else {
                return (nearest, true);
            }
        } else if is_html_one_of(doc, n, &["option", "selectedcontent"]) {
            return (nearest, true);
        }
        cur = doc.parent(n);
    }
    (nearest, false)
}

/// The next node after `node` in tree order within `root`, skipping
/// `node`'s descendants when `skip_children`.
fn next_in(doc: &Document, root: NodeId, node: NodeId, skip_children: bool) -> Option<NodeId> {
    if !skip_children && let Some(c) = doc.first_child(node) {
        return Some(c);
    }
    let mut n = node;
    loop {
        if n == root {
            return None;
        }
        if let Some(s) = doc.next_sibling(n) {
            return Some(s);
        }
        n = doc.parent(n)?;
    }
}

/// "Get the list of options" for a select (§4.10.7). `visited` is increased
/// by the number of nodes examined.
fn list_of_options(doc: &Document, select: NodeId, visited: &mut usize) -> Vec<NodeId> {
    let mut options = Vec::new();
    let mut node = doc.first_child(select);
    while let Some(n) = node {
        *visited = visited.saturating_add(1);
        if is_html_named(doc, n, "option") {
            options.push(n);
        }
        let skip = is_html_one_of(doc, n, &["select", "hr", "option", "datalist"])
            || (is_html_named(doc, n, "optgroup")
                && doc
                    .ancestors(n)
                    .skip(1)
                    .take_while(|&a| a != select)
                    .any(|a| is_html_named(doc, a, "optgroup")));
        node = next_in(doc, select, n, skip);
    }
    options
}

/// The rules for parsing non-negative integers (§2.3.4.1), saturating.
fn parse_non_negative_integer(s: &str) -> Option<u64> {
    let s = s.trim_start_matches(['\t', '\n', '\x0C', '\r', ' ']);
    let (negative, s) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let digits = s
        .get(..s.bytes().take_while(u8::is_ascii_digit).count())
        .unwrap_or("");
    if digits.is_empty() {
        return None;
    }
    let value = digits.bytes().fold(0u64, |acc, d| {
        acc.saturating_mul(10)
            .saturating_add(u64::from(d.saturating_sub(b'0')))
    });
    // "-0" is zero, which is not negative.
    (!negative || value == 0).then_some(value)
}

/// An option is disabled if it has a `disabled` attribute or is a child of
/// an `optgroup` with one (§4.10.10).
fn option_disabled(doc: &Document, option: NodeId) -> bool {
    let has_disabled = |n: NodeId| doc.element(n).is_some_and(|e| e.has_attr(&atoms::DISABLED));
    has_disabled(option)
        || doc
            .parent(option)
            .is_some_and(|p| is_html_named(doc, p, "optgroup") && has_disabled(p))
}

/// The option a single-selection `select` has selected after the
/// selectedness setting algorithm, for a parser-built tree.
fn selected_option(doc: &Document, select: NodeId, visited: &mut usize) -> Option<NodeId> {
    let options = list_of_options(doc, select, visited);
    if let Some(&last) = options
        .iter()
        .rev()
        .find(|&&o| doc.element(o).is_some_and(|e| e.has_attr(&atoms::SELECTED)))
    {
        return Some(last);
    }
    let display_size = doc
        .element(select)
        .and_then(|e| e.get_attr(&atoms::SIZE))
        .and_then(parse_non_negative_integer)
        .unwrap_or(1);
    if display_size != 1 {
        return None;
    }
    options.into_iter().find(|&o| !option_disabled(doc, o))
}

fn has_multiple(doc: &Document, select: NodeId) -> bool {
    doc.element(select)
        .is_some_and(|e| e.has_attr(&atoms::MULTIPLE))
}

/// The clone budget cost of a deep clone of `root` (template contents
/// included), or `None` if it exceeds `limit` (the walk stops there).
fn deep_clone_cost(doc: &Document, root: NodeId, limit: u64) -> Option<u64> {
    let mut cost = 0u64;
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        let bytes = match doc.data(n) {
            NodeData::Text(t) | NodeData::Comment(t) => t.len(),
            NodeData::ProcessingInstruction { target, data } => target.len() + data.len(),
            NodeData::Element(e) => {
                if let Some(contents) = e.template_contents {
                    stack.push(contents);
                }
                e.attrs
                    .iter()
                    .map(|a| a.name.local.len() + a.value.len())
                    .sum()
            }
            _ => 0,
        };
        cost = cost
            .saturating_add(CLONE_NODE_COST)
            .saturating_add(bytes as u64);
        if cost > limit {
            return None;
        }
        stack.extend(doc.children(n));
    }
    Some(cost)
}

/// "Update a select's descendant selectedcontent elements" (§4.10.17).
/// Every enabled `selectedcontent` gets its own deep clone of the selected
/// option's children, which is quadratic for hostile input (many
/// `selectedcontent`s, a big option); the clones are paid from the clone
/// budget (see `TreeBuilder::spend_clone_budget`), and once it is exhausted
/// the remaining `selectedcontent`s are left empty.
fn update_selectedcontents(doc: &mut Document, select: NodeId, budget: &mut u64) {
    if has_multiple(doc, select) {
        return;
    }
    let targets: Vec<NodeId> = doc
        .descendants(select)
        .skip(1)
        .filter(|&n| is_html_named(doc, n, "selectedcontent"))
        .filter(|&n| !selectedcontent_select(doc, n).1)
        .collect();
    if targets.is_empty() {
        return;
    }
    let option = selected_option(doc, select, &mut 0);
    let mut exhausted = false;
    for sc in targets {
        while let Some(c) = doc.first_child(sc) {
            doc.detach(c);
        }
        if exhausted {
            continue;
        }
        let Some(option) = option else {
            continue;
        };
        // "Clone an option into a selectedcontent". The option's children
        // are listed per target: clearing an earlier target may have
        // removed some of them (a `selectedcontent` can contain the option).
        let children: Vec<NodeId> = doc.children(option).collect();
        for child in children {
            let Some(cost) = deep_clone_cost(doc, child, *budget) else {
                tracing::debug!("selectedcontent clone budget exhausted");
                *budget = 0;
                exhausted = true;
                break;
            };
            *budget = budget.saturating_sub(cost);
            let clone = doc.clone_node(child, true);
            let removed: Vec<NodeId> = doc
                .descendants(clone)
                .filter(|&n| {
                    doc.element(n).is_some_and(|e| match e.name.ns {
                        Namespace::Html => matches!(
                            e.name.local.as_str(),
                            "script" | "frame" | "iframe" | "embed" | "object"
                        ),
                        Namespace::Svg => e.name.local == atoms::SCRIPT,
                        _ => false,
                    })
                })
                .collect();
            if removed.contains(&clone) {
                continue;
            }
            for r in removed {
                doc.detach(r);
            }
            let _ = doc.append_child(sc, clone);
        }
    }
}

impl TreeBuilder {
    /// "Finish parsing the children of element" (§13.2.4.2): runs the HTML
    /// element children parsed steps. Only `option` has steps with an
    /// effect on the tree (§4.10.10 "The option HTML element children parsed
    /// steps").
    pub(super) fn finish_parsing_children(&mut self, doc: &mut Document, el: NodeId) {
        let sc = &self.selectedcontent;
        if sc.selects.is_empty() || !is_html_named(doc, el, "option") {
            return;
        }
        let Some(select) = nearest_ancestor_select(doc, el) else {
            return;
        };
        // A select that is already due for an update needs no further
        // events: the final update sees the final state.
        if !sc.selects.contains(&select) || sc.dirty_set.contains(&select) {
            return;
        }
        // "If select is null or option's selectedness is false, return."
        // Computing selectedness walks the select's options; past the work
        // budget, assume it may be selected (the final update then decides).
        let selected = if sc.budget == 0 {
            true
        } else {
            let mut visited = 0;
            let selected = selected_option(doc, select, &mut visited) == Some(el);
            self.selectedcontent.budget = self.selectedcontent.budget.saturating_sub(visited);
            selected
        };
        if selected {
            self.mark_select_dirty(select);
        }
    }

    /// The `option` / `selectedcontent` HTML element insertion (and
    /// post-connection) steps.
    pub(super) fn select_related_inserted(&mut self, doc: &mut Document, el: NodeId) {
        if is_html_named(doc, el, "selectedcontent") {
            let (select, disabled) = selectedcontent_select(doc, el);
            let Some(select) = select else {
                return;
            };
            self.selectedcontent.selects.insert(select);
            if !disabled && !has_multiple(doc, select) && doc.is_connected(el) {
                self.mark_select_dirty(select);
            }
        } else if !self.selectedcontent.selects.is_empty() {
            let Some(select) = nearest_ancestor_select(doc, el) else {
                return;
            };
            if self.selectedcontent.selects.contains(&select) && doc.is_connected(el) {
                self.mark_select_dirty(select);
            }
        }
    }

    fn mark_select_dirty(&mut self, select: NodeId) {
        if self.selectedcontent.dirty_set.insert(select) {
            self.selectedcontent.dirty.push(select);
        }
    }

    /// Perform the recorded `selectedcontent` updates (when parsing stops).
    pub(super) fn flush_selectedcontent_updates(&mut self, doc: &mut Document) {
        self.selectedcontent.dirty_set.clear();
        for select in std::mem::take(&mut self.selectedcontent.dirty) {
            update_selectedcontents(doc, select, &mut self.clone_budget);
        }
    }
}

/// Parser-side state for the `selectedcontent` steps.
#[derive(Debug)]
pub(super) struct SelectedContentState {
    /// `select` elements that have (or had) a parser-inserted
    /// `selectedcontent` descendant.
    selects: HashSet<NodeId>,
    /// `select`s whose `selectedcontent` descendants are updated when parsing
    /// stops, in the order they became due.
    dirty: Vec<NodeId>,
    dirty_set: HashSet<NodeId>,
    /// Remaining node visits for selectedness checks (bounds the work for
    /// hostile selects with huge option lists).
    budget: usize,
}

impl Default for SelectedContentState {
    fn default() -> Self {
        Self {
            selects: HashSet::new(),
            dirty: Vec::new(),
            dirty_set: HashSet::new(),
            budget: 1 << 20,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_negative_integers() {
        assert_eq!(parse_non_negative_integer(" 3"), Some(3));
        assert_eq!(parse_non_negative_integer("+12px"), Some(12));
        assert_eq!(parse_non_negative_integer("-1"), None);
        assert_eq!(parse_non_negative_integer(""), None);
        assert_eq!(
            parse_non_negative_integer("99999999999999999999999"),
            Some(u64::MAX)
        );
    }
}
