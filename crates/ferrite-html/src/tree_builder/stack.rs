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

/// What the stack scans need to know about an entry of the stack of open
/// elements, cached when it is pushed (an element's name never changes), so
/// the scans that "walk the stack" (scope checks, "any other end tag", the
/// adoption agency's furthest block, …) read one contiguous array instead of
/// the DOM arena. The stack holds up to [`MAX_TREE_DEPTH`] elements and a
/// hostile document can make every token scan it, so this constant factor
/// matters.
#[derive(Clone, Debug)]
pub(super) struct OpenMeta {
    /// The element's qualified name (a placeholder for a non-element).
    pub name: QualName,
    /// `tags::flags` of the name.
    pub flags: u16,
}

/// The compact part of an entry's cached facts, kept in its own array so the
/// hot scans read 8 bytes per entry.
#[derive(Clone, Copy, Debug)]
pub(super) struct StackKey {
    /// `tags::name_key` of the local name.
    pub key: u32,
    /// `tags::flags` of the name.
    pub flags: u16,
    /// In the HTML namespace.
    pub html: bool,
}

impl OpenMeta {
    fn new(doc: &Document, el: NodeId) -> (Self, StackKey) {
        match qual_name(doc, el) {
            Some(name) => {
                let flags = tags::flags(name);
                let key = StackKey {
                    key: tags::name_key(&name.local),
                    flags,
                    html: name.ns == Namespace::Html,
                };
                (
                    Self {
                        flags,
                        name: name.clone(),
                    },
                    key,
                )
            }
            None => (
                Self {
                    name: QualName::new(None, Namespace::None, ferrite_dom::Atom::default()),
                    flags: 0,
                },
                StackKey {
                    key: 0,
                    flags: 0,
                    html: false,
                },
            ),
        }
    }
}

/// Size of the counting filter over the stack's name keys
/// (`TreeBuilder::key_buckets`): with at most [`MAX_TREE_DEPTH`] entries
/// and per-process random keys, a name absent from the stack finds its
/// bucket empty at least 7 times in 8, so "any other end tag" and its
/// foreign-content counterpart answer "not open" without a scan.
pub(super) const KEY_BUCKETS: usize = 4096;

#[inline]
fn bucket(key: u32) -> usize {
    key as usize & (KEY_BUCKETS - 1)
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
        self.mark_on_stack(el, true);
        let (meta, key) = OpenMeta::new(doc, el);
        self.count_key(key.key, true);
        self.open_meta.push(meta);
        self.open_keys.push(key);
    }

    /// Update the counting filter for an entry with name key `key` that
    /// joins (`added`) or leaves the stack.
    fn count_key(&mut self, key: u32, added: bool) {
        if let Some(c) = self.key_buckets.get_mut(bucket(key)) {
            *c = if added {
                c.saturating_add(1)
            } else {
                c.saturating_sub(1)
            };
        }
    }

    /// False if no entry of the stack has name key `key` (see
    /// [`KEY_BUCKETS`]); true means "maybe".
    pub(super) fn may_have_name_key(&self, key: u32) -> bool {
        self.key_buckets.get(bucket(key)).is_none_or(|&c| c != 0)
    }

    /// Insert `el` into the stack at `index` (the adoption agency
    /// algorithm's direct stack edit; `el` is a formatting element, whose
    /// name is not tracked by `open_counts`).
    pub(super) fn stack_insert(&mut self, doc: &Document, index: usize, el: NodeId) {
        let index = index.min(self.open.len());
        self.open.insert(index, el);
        self.mark_on_stack(el, true);
        let (meta, key) = OpenMeta::new(doc, el);
        self.count_key(key.key, true);
        self.open_meta.insert(index.min(self.open_meta.len()), meta);
        self.open_keys.insert(index.min(self.open_keys.len()), key);
    }

    /// Replace the stack entry at `index` with `el` (the adoption agency
    /// algorithm: a formatting element replaced by its copy). Returns the
    /// element that was there; the caller finishes it.
    pub(super) fn stack_replace(
        &mut self,
        doc: &Document,
        index: usize,
        el: NodeId,
    ) -> Option<NodeId> {
        let old = std::mem::replace(self.open.get_mut(index)?, el);
        self.mark_on_stack(old, false);
        self.mark_on_stack(el, true);
        let (meta, key) = OpenMeta::new(doc, el);
        if let Some(slot) = self.open_meta.get_mut(index) {
            *slot = meta;
        }
        self.count_key(key.key, true);
        if let Some(slot) = self.open_keys.get_mut(index) {
            let old_key = std::mem::replace(slot, key).key;
            self.count_key(old_key, false);
        }
        Some(old)
    }

    /// Remove the stack entry at `index` and finish its element.
    pub(super) fn stack_remove(&mut self, doc: &mut Document, index: usize) -> Option<NodeId> {
        if index >= self.open.len() {
            return None;
        }
        let el = self.open.remove(index);
        self.mark_on_stack(el, false);
        if index < self.open_meta.len() {
            self.open_meta.remove(index);
        }
        if index < self.open_keys.len() {
            let key = self.open_keys.remove(index).key;
            self.count_key(key, false);
        }
        self.finish_removed_from_stack(doc, el);
        Some(el)
    }

    /// The cached facts about the stack entry at `index`.
    pub(super) fn meta(&self, index: usize) -> Option<&OpenMeta> {
        self.open_meta.get(index)
    }

    /// The cached facts about the current node.
    pub(super) fn current_meta(&self) -> Option<&OpenMeta> {
        self.open_meta.last()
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
        self.mark_on_stack(el, false);
        self.open_meta.pop();
        if let Some(k) = self.open_keys.pop() {
            self.count_key(k.key, false);
        }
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
        if let Some(i) = self.open_meta.iter().rposition(|m| pred(&m.name)) {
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
            if !self.current_meta().is_some_and(|m| pred(&m.name)) {
                break;
            }
            self.pop(doc);
        }
    }

    /// While the current node's category bits intersect `flags`, pop it.
    /// Never pops the topmost element.
    fn pop_while_flags(&mut self, doc: &mut Document, flags: u16, except: Option<&str>) {
        while self.open.len() > 1 {
            let Some(m) = self.current_meta() else {
                break;
            };
            if m.flags & flags == 0 || except.is_some_and(|e| m.name.local.as_str() == e) {
                break;
            }
            self.pop(doc);
        }
    }

    /// "Remove an element from the stack of open elements given element".
    pub(super) fn remove_from_stack(&mut self, doc: &mut Document, node: NodeId) -> bool {
        match self.open.iter().rposition(|&n| n == node) {
            Some(i) => self.stack_remove(doc, i).is_some(),
            None => false,
        }
    }

    /// Whether `node` is on the stack of open elements, in O(1): the list
    /// of active formatting elements asks this for each of its entries on
    /// every character token (§13.2.4.3 "reconstruct the active formatting
    /// elements").
    pub(super) fn stack_contains(&self, node: NodeId) -> bool {
        let i = node.index();
        self.on_stack
            .get(i / 64)
            .is_some_and(|word| word & (1u64 << (i % 64)) != 0)
    }

    /// Record that `node` joined (`on`) or left the stack. An element is on
    /// the stack at most once (every push is of a newly created element).
    fn mark_on_stack(&mut self, node: NodeId, on: bool) {
        let i = node.index();
        let word = i / 64;
        if on && word >= self.on_stack.len() {
            self.on_stack.resize(word + 1, 0);
        }
        if let Some(w) = self.on_stack.get_mut(word) {
            if on {
                *w |= 1u64 << (i % 64);
            } else {
                *w &= !(1u64 << (i % 64));
            }
        }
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
        _doc: &Document,
        scope: Scope,
        target: impl Fn(NodeId, &QualName) -> bool,
    ) -> bool {
        let boundary = scope.boundary_flags();
        for (&n, m) in self.open.iter().zip(&self.open_meta).rev() {
            if target(n, &m.name) {
                return true;
            }
            if m.flags & boundary != 0 {
                return false;
            }
        }
        false
    }

    /// "Has an X element in scope" for an HTML element named `local`.
    pub(super) fn has_html_in_scope(&self, _doc: &Document, local: &str, scope: Scope) -> bool {
        if self.open_count(local) == Some(0) {
            return false;
        }
        let local = ferrite_dom::Atom::from(local);
        let key = tags::name_key(&local);
        if !self.may_have_name_key(key) {
            return false;
        }
        let boundary = scope.boundary_flags();
        for (i, k) in self.open_keys.iter().enumerate().rev() {
            if k.html
                && k.key == key
                && self.open_meta.get(i).is_some_and(|m| m.name.local == local)
            {
                return true;
            }
            if k.flags & boundary != 0 {
                return false;
            }
        }
        false
    }

    /// "Has a particular element in scope" for the node `node`.
    pub(super) fn has_node_in_scope(&self, _doc: &Document, node: NodeId, scope: Scope) -> bool {
        let boundary = scope.boundary_flags();
        for (&n, k) in self.open.iter().zip(&self.open_keys).rev() {
            if n == node {
                return true;
            }
            if k.flags & boundary != 0 {
                return false;
            }
        }
        false
    }

    /// The index of the entry "any other end tag" (§13.2.6.4.7) acts on for
    /// an end tag named `name`: the topmost HTML element of that name, if
    /// no special element is above it.
    pub(super) fn any_other_end_tag_target(&self, name: &ferrite_dom::Atom) -> Option<usize> {
        let key = tags::name_key(name);
        if !self.may_have_name_key(key) {
            return None;
        }
        for (i, k) in self.open_keys.iter().enumerate().rev() {
            if k.html
                && k.key == key
                && self.open_meta.get(i).is_some_and(|m| &m.name.local == name)
            {
                return Some(i);
            }
            if k.flags & tags::flag::SPECIAL != 0 {
                return None;
            }
        }
        None
    }

    /// The index of the last (bottommost) HTML element named `local` on the
    /// stack (`local` must be one of the [`TRACKED`] names).
    pub(super) fn last_open_html(&self, local: &ferrite_dom::Atom) -> Option<usize> {
        if self.open_count(local.as_str()) == Some(0) {
            return None;
        }
        self.open_meta
            .iter()
            .rposition(|m| m.name.ns == Namespace::Html && &m.name.local == local)
    }

    /// The compact cached facts of the stack entry at `index`.
    pub(super) fn stack_key(&self, index: usize) -> Option<StackKey> {
        self.open_keys.get(index).copied()
    }

    /// "Generate implied end tags" (§13.2.6.3), optionally excluding the
    /// HTML element named `except`.
    pub(super) fn generate_implied_end_tags(&mut self, doc: &mut Document, except: Option<&str>) {
        self.pop_while_flags(doc, tags::flag::IMPLIED_END, except);
    }

    /// "Generate all implied end tags thoroughly" (§13.2.6.3).
    pub(super) fn generate_implied_end_tags_thoroughly(&mut self, doc: &mut Document) {
        self.pop_while_flags(doc, tags::flag::IMPLIED_END_THOROUGH, None);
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
    pub(super) fn has_unclosed_body_content(&self, _doc: &Document) -> bool {
        self.open_keys
            .iter()
            .any(|k| k.flags & tags::flag::MAY_REMAIN_OPEN == 0)
    }

    /// "Reset the insertion mode appropriately" (§13.2.4.1).
    pub(super) fn reset_insertion_mode(&mut self, doc: &Document) {
        use InsertionMode as M;
        for i in (0..self.open.len()).rev() {
            let last = i == 0;
            let name = match self.context {
                Some(ctx) if last => match qual_name(doc, ctx) {
                    Some(name) => name,
                    None => continue,
                },
                _ => match (self.open_keys.get(i), self.open_meta.get(i)) {
                    (Some(k), Some(m)) if k.flags & tags::flag::RESETS_MODE != 0 || last => &m.name,
                    // Not named in the algorithm's list: keep looking.
                    _ => continue,
                },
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
