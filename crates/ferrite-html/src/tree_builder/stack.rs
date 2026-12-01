//! The stack of open elements (WHATWG HTML §13.2.4.2), scope checks,
//! implied end tags (§13.2.6.3) and "reset the insertion mode
//! appropriately" (§13.2.4.1).

use ferrite_dom::{Document, Namespace, NodeId, QualName, atoms};

use super::tags::{self, Scope};
use super::{InsertionMode, MAX_TREE_DEPTH, TreeBuilder};

/// HTML element names whose number of occurrences on the stack of open
/// elements is tracked, so the frequent "has a p/select/… element in scope"
/// checks can answer "no" without walking the stack. None of these is a
/// formatting element, so the adoption agency algorithm's direct stack
/// edits (which only add and replace formatting elements) keep the counts
/// exact.
pub(super) const TRACKED: [&str; 9] = [
    "template", "p", "select", "button", "li", "ruby", "table", "body", "form",
];

/// Number of tracked names (the size of `TreeBuilder::open_counts`).
pub(super) const TRACKED_COUNT: usize = TRACKED.len();

fn tracked_index(name: &QualName) -> Option<usize> {
    if name.ns != Namespace::Html {
        return None;
    }
    TRACKED.iter().position(|&t| name.local.as_str() == t)
}

/// The qualified name of element `id`, if it is an element.
pub(super) fn qual_name(doc: &Document, id: NodeId) -> Option<&QualName> {
    doc.element(id).map(|e| &e.name)
}

/// Whether `id` is an HTML element with local name `local`.
pub(super) fn is_html_named(doc: &Document, id: NodeId, local: &str) -> bool {
    qual_name(doc, id).is_some_and(|n| n.ns == Namespace::Html && n.local.as_str() == local)
}

/// Whether `id` is an HTML element whose local name is one of `locals`.
pub(super) fn is_html_one_of(doc: &Document, id: NodeId, locals: &[&str]) -> bool {
    qual_name(doc, id)
        .is_some_and(|n| n.ns == Namespace::Html && locals.contains(&n.local.as_str()))
}

impl TreeBuilder {
    /// The current node: the bottommost node of the stack.
    pub(super) fn current_node(&self) -> Option<NodeId> {
        self.open.last().copied()
    }

    /// The adjusted current node (§13.2.4.2): the context element when the
    /// stack holds only the root `html` element (fragment case).
    pub(super) fn adjusted_current_node(&self) -> Option<NodeId> {
        match self.context {
            Some(ctx) if self.open.len() == 1 => Some(ctx),
            _ => self.current_node(),
        }
    }

    pub(super) fn current_is(&self, doc: &Document, local: &str) -> bool {
        self.current_node()
            .is_some_and(|n| is_html_named(doc, n, local))
    }

    pub(super) fn current_is_one_of(&self, doc: &Document, locals: &[&str]) -> bool {
        self.current_node()
            .is_some_and(|n| is_html_one_of(doc, n, locals))
    }

    /// Whether another element may be pushed (see [`MAX_TREE_DEPTH`]).
    pub(super) fn can_push(&self) -> bool {
        self.open.len() < MAX_TREE_DEPTH
    }

    /// Push `el` onto the stack (no depth check; callers decide).
    pub(super) fn push(&mut self, doc: &Document, el: NodeId) {
        if let Some(c) = qual_name(doc, el)
            .and_then(tracked_index)
            .and_then(|i| self.open_counts.get_mut(i))
        {
            *c = c.saturating_add(1);
        }
        self.open.push(el);
    }

    /// Bookkeeping for an element that has left the stack: "finish parsing
    /// the children of element" (§13.2.4.2).
    pub(super) fn finish_removed_from_stack(&mut self, doc: &mut Document, el: NodeId) {
        if let Some(c) = qual_name(doc, el)
            .and_then(tracked_index)
            .and_then(|i| self.open_counts.get_mut(i))
        {
            *c = c.saturating_sub(1);
        }
        self.finish_parsing_children(doc, el);
    }

    /// Number of open HTML elements named `local`, if that name is tracked.
    fn open_count(&self, local: &str) -> Option<u32> {
        let i = TRACKED.iter().position(|&t| t == local)?;
        self.open_counts.get(i).copied()
    }

    /// Pop the current node off the stack of open elements.
    pub(super) fn pop(&mut self, doc: &mut Document) -> Option<NodeId> {
        let el = self.open.pop()?;
        self.finish_removed_from_stack(doc, el);
        Some(el)
    }

    /// Pop elements until (and including) the one at `index`.
    pub(super) fn pop_to_index(&mut self, doc: &mut Document, index: usize) {
        while self.open.len() > index {
            if self.pop(doc).is_none() {
                break;
            }
        }
    }

    /// "Repeatedly pop the current node off the stack of open elements until
    /// an element matching `pred` has been popped". If no element on the
    /// stack matches, nothing is popped (the spec only invokes this when one
    /// does; this keeps the root `html` element safe regardless).
    pub(super) fn pop_until(&mut self, doc: &mut Document, pred: impl Fn(&QualName) -> bool) {
        if let Some(i) = self
            .open
            .iter()
            .rposition(|&n| qual_name(doc, n).is_some_and(&pred))
        {
            self.pop_to_index(doc, i);
        }
    }

    /// Pop until an HTML element named `local` has been popped.
    pub(super) fn pop_until_html(&mut self, doc: &mut Document, local: &str) {
        self.pop_until(doc, |n| {
            n.ns == Namespace::Html && n.local.as_str() == local
        });
    }

    /// Pop until an HTML element whose name is one of `locals` has been popped.
    pub(super) fn pop_until_html_one_of(&mut self, doc: &mut Document, locals: &[&str]) {
        self.pop_until(doc, |n| {
            n.ns == Namespace::Html && locals.contains(&n.local.as_str())
        });
    }

    /// Pop until `node` has been popped (no-op if it is not on the stack).
    pub(super) fn pop_until_node(&mut self, doc: &mut Document, node: NodeId) {
        if let Some(i) = self.open.iter().rposition(|&n| n == node) {
            self.pop_to_index(doc, i);
        }
    }

    /// While the current node matches `pred`, pop it. Never pops the
    /// topmost element.
    pub(super) fn pop_while(&mut self, doc: &mut Document, pred: impl Fn(&QualName) -> bool) {
        while self.open.len() > 1 {
            let Some(cur) = self.current_node() else {
                break;
            };
            if !qual_name(doc, cur).is_some_and(&pred) {
                break;
            }
            self.pop(doc);
        }
    }

    /// "Remove an element from the stack of open elements given element".
    pub(super) fn remove_from_stack(&mut self, doc: &mut Document, node: NodeId) -> bool {
        match self.open.iter().rposition(|&n| n == node) {
            Some(i) => {
                self.open.remove(i);
                self.finish_removed_from_stack(doc, node);
                true
            }
            None => false,
        }
    }

    pub(super) fn stack_contains(&self, node: NodeId) -> bool {
        self.open.contains(&node)
    }

    pub(super) fn stack_index(&self, node: NodeId) -> Option<usize> {
        self.open.iter().rposition(|&n| n == node)
    }

    /// "There is a template element on the stack of open elements".
    pub(super) fn template_on_stack(&self) -> bool {
        self.open_count("template").is_some_and(|c| c > 0)
    }

    /// "The parser is parsing template contents" (§13.2.4.4).
    pub(super) fn parsing_template_contents(&self, doc: &Document) -> bool {
        self.template_on_stack()
            || self
                .context
                .is_some_and(|c| is_html_named(doc, c, "template"))
    }

    /// The generic "has an element in a specific scope" algorithm
    /// (§13.2.4.2): walk from the current node upwards; match on `target`,
    /// fail on a scope boundary.
    pub(super) fn has_in_scope(
        &self,
        doc: &Document,
        scope: Scope,
        target: impl Fn(NodeId, &QualName) -> bool,
    ) -> bool {
        for &n in self.open.iter().rev() {
            let Some(name) = qual_name(doc, n) else {
                continue;
            };
            if target(n, name) {
                return true;
            }
            if tags::is_scope_boundary(name, scope) {
                return false;
            }
        }
        false
    }

    /// "Has an X element in scope" for an HTML element named `local`.
    pub(super) fn has_html_in_scope(&self, doc: &Document, local: &str, scope: Scope) -> bool {
        if self.open_count(local) == Some(0) {
            return false;
        }
        self.has_in_scope(doc, scope, |_, n| {
            n.ns == Namespace::Html && n.local.as_str() == local
        })
    }

    /// "Has a particular element in scope" for the node `node`.
    pub(super) fn has_node_in_scope(&self, doc: &Document, node: NodeId, scope: Scope) -> bool {
        self.has_in_scope(doc, scope, |n, _| n == node)
    }

    /// "Generate implied end tags" (§13.2.6.3), optionally excluding the
    /// HTML element named `except`.
    pub(super) fn generate_implied_end_tags(&mut self, doc: &mut Document, except: Option<&str>) {
        self.pop_while(doc, |n| {
            tags::has_implied_end_tag(n) && except != Some(n.local.as_str())
        });
    }

    /// "Generate all implied end tags thoroughly" (§13.2.6.3).
    pub(super) fn generate_implied_end_tags_thoroughly(&mut self, doc: &mut Document) {
        self.pop_while(doc, tags::has_implied_end_tag_thoroughly);
    }

    /// "Close a p element" (§13.2.6.4.7).
    pub(super) fn close_p_element(&mut self, doc: &mut Document) {
        self.generate_implied_end_tags(doc, Some("p"));
        if !self.current_is(doc, "p") {
            self.error("unexpected-open-element-when-closing-p");
        }
        self.pop_until_html(doc, "p");
    }

    /// "If the stack of open elements has a p element in button scope, then
    /// close a p element."
    pub(super) fn close_p_if_in_button_scope(&mut self, doc: &mut Document) {
        if self.has_html_in_scope(doc, "p", Scope::Button) {
            self.close_p_element(doc);
        }
    }

    /// Pop until the current node is an HTML element named one of `locals`
    /// ("clear the stack back to a table/table body/table row context",
    /// §13.2.6.4.9, §13.2.6.4.13, §13.2.6.4.14). The `html` element always
    /// stops the loop.
    pub(super) fn clear_stack_back_to(&mut self, doc: &mut Document, locals: &[&str]) {
        self.pop_while(doc, |n| {
            !(n.ns == Namespace::Html
                && (n.local == atoms::HTML || locals.contains(&n.local.as_str())))
        });
    }

    /// A node in the stack that is not allowed to remain open at the end of
    /// the body (parse-error check of §13.2.6.4.7).
    pub(super) fn has_unclosed_body_content(&self, doc: &Document) -> bool {
        self.open.iter().any(|&n| {
            qual_name(doc, n).is_some_and(|name| !tags::may_remain_open_at_body_end(name))
        })
    }

    /// "Reset the insertion mode appropriately" (§13.2.4.1).
    pub(super) fn reset_insertion_mode(&mut self, doc: &Document) {
        use InsertionMode as M;
        for i in (0..self.open.len()).rev() {
            let last = i == 0;
            let Some(mut node) = self.open.get(i).copied() else {
                continue;
            };
            if last && let Some(ctx) = self.context {
                node = ctx;
            }
            let Some(name) = qual_name(doc, node) else {
                continue;
            };
            if name.ns != Namespace::Html {
                if last {
                    self.mode = M::InBody;
                    return;
                }
                continue;
            }
            let mode = match name.local.as_str() {
                "td" | "th" if !last => Some(M::InCell),
                "tr" => Some(M::InRow),
                "tbody" | "thead" | "tfoot" => Some(M::InTableBody),
                "caption" => Some(M::InCaption),
                "colgroup" => Some(M::InColumnGroup),
                "table" => Some(M::InTable),
                "template" => Some(self.template_modes.last().copied().unwrap_or(M::InTemplate)),
                "head" if !last => Some(M::InHead),
                "body" => Some(M::InBody),
                "frameset" => Some(M::InFrameset),
                "html" => Some(if self.head.is_none() {
                    M::BeforeHead
                } else {
                    M::AfterHead
                }),
                _ => None,
            };
            if let Some(mode) = mode {
                self.mode = mode;
                return;
            }
            if last {
                self.mode = M::InBody;
                return;
            }
        }
        self.mode = M::InBody;
    }

    /// "Stop parsing" (§13.2.7): pop every node off the stack.
    pub(super) fn stop_parsing(&mut self, doc: &mut Document) {
        self.pop_to_index(doc, 0);
        self.flush_selectedcontent_updates(doc);
        self.stopped = true;
    }
}
