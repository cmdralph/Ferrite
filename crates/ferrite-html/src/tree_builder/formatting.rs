//! The list of active formatting elements (WHATWG HTML §13.2.4.3) and the
//! adoption agency algorithm (§13.2.6.4.7).

use ferrite_dom::{Atom, Document, Namespace, NodeData, NodeId};

use super::stack::qual_name;
use super::tags::{self, Scope};
use super::{
    FormattingElement, FormattingEntry, MAX_ACTIVE_FORMATTING_ELEMENTS, TreeBuilder, tag_clone_cost,
};
use crate::tokenizer::Tag;

/// Whether two tags have "the same tag name, namespace, and attributes" for
/// the Noah's Ark clause: names equal and the attribute sets equal as
/// unordered (name, value) pairs. Tokenizers drop duplicate attributes, so
/// set equality reduces to equal length plus inclusion. Small lists compare
/// pairwise; large ones via sorted copies to stay O(n log n).
fn same_token(a: &Tag, b: &Tag) -> bool {
    if a.name != b.name || a.attrs.len() != b.attrs.len() {
        return false;
    }
    if a.attrs.len() <= 8 {
        return a.attrs.iter().all(|x| {
            b.attrs
                .iter()
                .any(|y| y.name == x.name && y.value == x.value)
        });
    }
    fn key(t: &Tag) -> Vec<(&Atom, &str)> {
        let mut v: Vec<(&Atom, &str)> = t
            .attrs
            .iter()
            .map(|x| (&x.name, x.value.as_str()))
            .collect();
        v.sort_unstable();
        v
    }
    key(a) == key(b)
}

impl TreeBuilder {
    /// Index of the last marker, if any.
    fn last_marker(&self) -> Option<usize> {
        self.active
            .iter()
            .rposition(|e| matches!(e, FormattingEntry::Marker))
    }

    /// Position of `node` in the list of active formatting elements.
    pub(super) fn active_index(&self, node: NodeId) -> Option<usize> {
        self.active
            .iter()
            .rposition(|e| matches!(e, FormattingEntry::Element(fe) if fe.node == node))
    }

    pub(super) fn active_contains(&self, node: NodeId) -> bool {
        self.active_index(node).is_some()
    }

    pub(super) fn remove_from_active(&mut self, node: NodeId) {
        if let Some(i) = self.active_index(node) {
            self.active.remove(i);
        }
    }

    /// "Insert a marker at the end of the list of active formatting elements".
    pub(super) fn insert_marker(&mut self) {
        self.active.push(FormattingEntry::Marker);
    }

    /// "Push onto the list of active formatting elements" (§13.2.4.3),
    /// including the Noah's Ark clause and the [`MAX_ACTIVE_FORMATTING_ELEMENTS`]
    /// bound.
    pub(super) fn push_active(&mut self, node: NodeId, tag: Tag) {
        let start = self.last_marker().map_or(0, |m| m + 1);
        let mut same = 0usize;
        let mut earliest_same = None;
        let mut count = 0usize;
        for (i, e) in self.active.iter().enumerate().skip(start) {
            if let FormattingEntry::Element(fe) = e {
                count += 1;
                if same_token(&fe.tag, &tag) {
                    same += 1;
                    if earliest_same.is_none() {
                        earliest_same = Some(i);
                    }
                }
            }
        }
        if same >= 3
            && let Some(i) = earliest_same
        {
            self.active.remove(i);
            count -= 1;
        }
        if count >= MAX_ACTIVE_FORMATTING_ELEMENTS
            && let Some(i) = self
                .active
                .iter()
                .skip(start)
                .position(|e| matches!(e, FormattingEntry::Element(_)))
        {
            self.active.remove(start + i);
        }
        self.active
            .push(FormattingEntry::Element(FormattingElement { node, tag }));
    }

    /// "Clear the list of active formatting elements up to the last marker".
    pub(super) fn clear_active_to_last_marker(&mut self) {
        while let Some(e) = self.active.pop() {
            if matches!(e, FormattingEntry::Marker) {
                break;
            }
        }
    }

    /// "Reconstruct the active formatting elements, if any" (§13.2.4.3).
    /// Does nothing while the stack is at the depth limit.
    pub(super) fn reconstruct_active_formatting(&mut self, doc: &mut Document) {
        let Some(last) = self.active.last() else {
            return;
        };
        match last {
            FormattingEntry::Marker => return,
            FormattingEntry::Element(fe) if self.stack_contains(fe.node) => return,
            FormattingEntry::Element(_) => {}
        }
        // Rewind to the entry after the last marker or open element.
        let mut i = self.active.len() - 1;
        while i > 0 {
            let prev = i - 1;
            let open = match self.active.get(prev) {
                Some(FormattingEntry::Marker) => true,
                Some(FormattingEntry::Element(fe)) => self.stack_contains(fe.node),
                None => true,
            };
            if open {
                break;
            }
            i = prev;
        }
        // Advance/create: re-open each remaining entry.
        while i < self.active.len() {
            if !self.can_push() {
                return;
            }
            let Some(FormattingEntry::Element(fe)) = self.active.get_mut(i) else {
                i += 1;
                continue;
            };
            // The entry's token moves to the new element's entry below, so
            // its attributes are copied once (into the DOM), not twice.
            let tag = std::mem::replace(&mut fe.tag, super::synthetic_tag(Atom::default()));
            let cost = tag_clone_cost(&tag);
            if !self.spend_clone_budget(cost) {
                self.restore_tag(i, tag);
                self.error("formatting-reconstruction-limit-reached");
                return;
            }
            let (new_el, pushed) = self.insert_html_element(doc, &tag);
            if !pushed {
                self.restore_tag(i, tag);
                return;
            }
            if let Some(slot) = self.active.get_mut(i) {
                *slot = FormattingEntry::Element(FormattingElement { node: new_el, tag });
            }
            i += 1;
        }
    }

    /// Put `tag` back into the element entry at `index` of the list of
    /// active formatting elements.
    fn restore_tag(&mut self, index: usize, tag: Tag) {
        if let Some(FormattingEntry::Element(fe)) = self.active.get_mut(index) {
            fe.tag = tag;
        }
    }

    /// The token for an element the adoption agency algorithm creates for
    /// the token of the entry at `index` in the list of active formatting
    /// elements: a copy of it, or, once the clone budget is exhausted (see
    /// [`TreeBuilder::spend_clone_budget`]), a copy without attributes. The
    /// budget is checked before anything is copied.
    fn adoption_clone_tag(&mut self, index: usize) -> Option<Tag> {
        let cost = match self.active.get(index) {
            Some(FormattingEntry::Element(fe)) => tag_clone_cost(&fe.tag),
            _ => return None,
        };
        let with_attrs = self.spend_clone_budget(cost);
        if !with_attrs {
            self.error("adoption-agency-clone-limit-reached");
            let _ = self.spend_clone_budget(super::CLONE_NODE_COST);
        }
        let Some(FormattingEntry::Element(fe)) = self.active.get(index) else {
            return None;
        };
        Some(if with_attrs {
            fe.tag.clone()
        } else {
            Tag {
                name: fe.tag.name.clone(),
                self_closing: fe.tag.self_closing,
                attrs: Vec::new(),
            }
        })
    }

    /// The adoption agency algorithm (§13.2.6.4.7) for an end tag (or the
    /// implied end of an `a`/`nobr` start tag) named `subject`. Returns
    /// `false` when the caller must instead "act as described in the "any
    /// other end tag" entry".
    pub(super) fn adoption_agency(&mut self, doc: &mut Document, subject: &Atom) -> bool {
        // Step 2.
        if let Some(cur) = self.current_node()
            && qual_name(doc, cur).is_some_and(|n| n.ns == Namespace::Html && &n.local == subject)
            && !self.active_contains(cur)
        {
            self.pop(doc);
            return true;
        }
        // Steps 3–4: the outer loop runs at most 8 times.
        for _ in 0..8 {
            // Formatting element: last element entry after the last marker
            // with tag name `subject`.
            let mut found = None;
            for (i, e) in self.active.iter().enumerate().rev() {
                match e {
                    FormattingEntry::Marker => break,
                    FormattingEntry::Element(fe) if &fe.tag.name == subject => {
                        found = Some((i, fe.node));
                        break;
                    }
                    FormattingEntry::Element(_) => {}
                }
            }
            let Some((fe_active_index, formatting)) = found else {
                return false;
            };
            let Some(fe_stack_index) = self.stack_index(formatting) else {
                self.error("adoption-agency-formatting-element-not-open");
                self.active.remove(fe_active_index);
                return true;
            };
            if !self.has_node_in_scope(doc, formatting, Scope::Default) {
                self.error("adoption-agency-formatting-element-not-in-scope");
                return true;
            }
            if self.current_node() != Some(formatting) {
                self.error("adoption-agency-misnested");
            }
            // Furthest block: the topmost special element below the
            // formatting element.
            let furthest = self
                .open_keys
                .iter()
                .enumerate()
                .skip(fe_stack_index + 1)
                .find(|(_, k)| k.flags & tags::flag::SPECIAL != 0)
                .and_then(|(i, _)| self.open.get(i).map(|&n| (i, n)));
            let Some((fb_stack_index, furthest_block)) = furthest else {
                self.pop_to_index(doc, fe_stack_index);
                self.remove_from_active(formatting);
                return true;
            };
            let Some(&common_ancestor) =
                fe_stack_index.checked_sub(1).and_then(|i| self.open.get(i))
            else {
                return true;
            };
            // The bookmark is an insertion index into `active` (counted with
            // the formatting element still present).
            let mut bookmark = fe_active_index;
            let mut node_index = fb_stack_index;
            let mut last_node = Some(furthest_block);
            let initial = self.appropriate_place(doc, Some(common_ancestor));
            if initial
                .before
                .is_some_and(|r| doc.parent(r) != Some(initial.parent))
            {
                last_node = None;
            }
            let mut inner = 0usize;
            let mut bookmark_moved = false;
            loop {
                inner += 1;
                // "Let node be the element immediately above node in the
                // stack" (removals below keep indices above stable).
                let Some(above) = node_index.checked_sub(1) else {
                    break;
                };
                node_index = above;
                let Some(&node) = self.open.get(node_index) else {
                    break;
                };
                if node == formatting {
                    break;
                }
                if inner > 3
                    && let Some(ai) = self.active_index(node)
                {
                    self.active.remove(ai);
                    if ai < bookmark {
                        bookmark -= 1;
                    }
                }
                let Some(ai) = self.active_index(node) else {
                    self.stack_remove(doc, node_index);
                    continue;
                };
                let Some(tag) = self.adoption_clone_tag(ai) else {
                    continue;
                };
                let new_el = self.create_element_for_token(
                    doc,
                    &tag,
                    Namespace::Html,
                    tag.name.clone(),
                    common_ancestor,
                );
                if let Some(slot) = self.active.get_mut(ai) {
                    *slot = FormattingEntry::Element(FormattingElement { node: new_el, tag });
                }
                if let Some(old) = self.stack_replace(doc, node_index, new_el) {
                    self.finish_removed_from_stack(doc, old);
                }
                if !bookmark_moved {
                    bookmark = ai + 1;
                    bookmark_moved = true;
                }
                if let Some(ln) = last_node {
                    doc.detach(ln);
                    let _ = doc.append_child(new_el, ln);
                }
                last_node = Some(new_el);
            }
            // Insert lastNode at the appropriate place with commonAncestor
            // as the override target.
            let loc = self.appropriate_place(doc, Some(common_ancestor));
            let ref_ok = loc.before.is_none_or(|r| doc.parent(r) == Some(loc.parent));
            if let Some(ln) = last_node {
                if doc.parent(ln).is_some() && ref_ok {
                    doc.detach(ln);
                }
                let doc_with_element = matches!(doc.data(loc.parent), NodeData::Document)
                    && doc.element_children(loc.parent).next().is_some();
                // `insert_before` refuses a cycle itself.
                if doc.parent(ln).is_none() && ref_ok && !doc_with_element {
                    let _ = doc.insert_before(loc.parent, ln, loc.before);
                }
            }
            // A new element for the formatting element's token takes the
            // furthest block's children and becomes its only child.
            let Some(fe_index_now) = self.active_index(formatting) else {
                return true;
            };
            let Some(tag) = self.adoption_clone_tag(fe_index_now) else {
                return true;
            };
            let new_el = self.create_element_for_token(
                doc,
                &tag,
                Namespace::Html,
                tag.name.clone(),
                furthest_block,
            );
            let _ = doc.reparent_children(furthest_block, new_el);
            let _ = doc.append_child(furthest_block, new_el);
            // Replace the formatting element in the list at the bookmark.
            self.active.remove(fe_index_now);
            if fe_index_now < bookmark {
                bookmark -= 1;
            }
            let at = bookmark.min(self.active.len());
            self.active.insert(
                at,
                FormattingEntry::Element(FormattingElement { node: new_el, tag }),
            );
            // Move it in the stack to just below the furthest block.
            self.remove_from_stack(doc, formatting);
            let at = self
                .stack_index(furthest_block)
                .map_or(self.open.len(), |i| i + 1);
            self.stack_insert(doc, at, new_el);
        }
        true
    }
}
