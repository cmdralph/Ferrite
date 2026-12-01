//! Creating and inserting nodes (WHATWG HTML §13.2.6.1).

use ferrite_dom::{Atom, Document, Namespace, NodeData, NodeId, QualName, atoms};

use super::stack::is_html_named;
use super::{Tok, TreeBuilder, foreign, tags};
use crate::tokenizer::Tag;

/// An insertion location: a target parent and a reference child (§13.2.6.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct InsertionPoint {
    pub parent: NodeId,
    pub before: Option<NodeId>,
}

impl InsertionPoint {
    pub fn append_to(parent: NodeId) -> Self {
        Self {
            parent,
            before: None,
        }
    }
}

impl TreeBuilder {
    /// "The appropriate place for inserting a node" (§13.2.6.1), with the
    /// fragment-case redirection of the root `html` element applied ("the
    /// adjusted insertion location").
    pub(super) fn appropriate_place(
        &self,
        doc: &Document,
        override_target: Option<NodeId>,
    ) -> InsertionPoint {
        let mut target = match override_target.or_else(|| self.current_node()) {
            Some(t) => t,
            None => return InsertionPoint::append_to(doc.root()),
        };
        let mut before = None;
        if self.foster_parenting
            && super::stack::is_html_one_of(
                doc,
                target,
                &["table", "tbody", "tfoot", "thead", "tr"],
            )
        {
            let last_template = self
                .open
                .iter()
                .rposition(|&n| is_html_named(doc, n, "template"));
            let last_table = self
                .open
                .iter()
                .rposition(|&n| is_html_named(doc, n, "table"));
            match (last_template, last_table) {
                (Some(t), tb) if tb.is_none_or(|tb| t > tb) => {
                    if let Some(&tpl) = self.open.get(t) {
                        target = tpl;
                    }
                }
                (_, None) => {
                    let html = self.open.first().copied().unwrap_or(doc.root());
                    return self.adjust_location(InsertionPoint::append_to(html));
                }
                (_, Some(tb)) => {
                    let Some(&table) = self.open.get(tb) else {
                        return InsertionPoint::append_to(doc.root());
                    };
                    match doc.parent(table) {
                        Some(p) => {
                            target = p;
                            before = Some(table);
                        }
                        None => {
                            if let Some(&above) = tb.checked_sub(1).and_then(|i| self.open.get(i)) {
                                target = above;
                            }
                        }
                    }
                }
            }
        }
        if is_html_named(doc, target, "template") {
            // No content patching support: the insertion target is always
            // null, so nodes go into the template contents.
            if let Some(contents) = doc.template_contents(target) {
                return InsertionPoint::append_to(contents);
            }
        }
        self.adjust_location(InsertionPoint {
            parent: target,
            before,
        })
    }

    /// "The adjusted insertion location" (§13.2.6.1): the only redirection
    /// without a sanitizer is the fragment parser's root `html` element,
    /// whose insertions go to the DocumentFragment (§13.4).
    pub(super) fn adjust_location(&self, loc: InsertionPoint) -> InsertionPoint {
        match self.fragment {
            Some((root, fragment)) if loc.parent == root => InsertionPoint::append_to(fragment),
            _ => loc,
        }
    }

    /// "Create an element for a token" (§13.2.6.1) in namespace `ns` with
    /// local name `local` (already adjusted for SVG). Attributes are adjusted
    /// for `ns` (§13.2.6.1 "adjust SVG/MathML/foreign attributes").
    pub(super) fn create_element_for_token(
        &mut self,
        doc: &mut Document,
        tag: &Tag,
        ns: Namespace,
        local: Atom,
        intended_parent: NodeId,
    ) -> NodeId {
        let attrs = foreign::element_attributes(tag, &ns);
        if ns != Namespace::Html {
            for a in &attrs {
                if a.name.ns != Namespace::Xmlns {
                    continue;
                }
                let mismatch = if a.name.local.as_str() == "xmlns" {
                    a.value != ns.url()
                } else if a.name.local.as_str() == "xlink" {
                    a.value != Namespace::XLINK_URL
                } else {
                    false
                };
                if mismatch {
                    self.error("xmlns-attribute-namespace-mismatch");
                }
            }
        }
        let is_annotation_xml = ns == Namespace::MathMl && local == atoms::ANNOTATION_XML;
        let html_integration_point = is_annotation_xml
            && tag.attr("encoding").is_some_and(|v| {
                v.eq_ignore_ascii_case("text/html")
                    || v.eq_ignore_ascii_case("application/xhtml+xml")
            });
        let form_candidate = ns == Namespace::Html && tags::is_form_associated(local.as_str());
        let listed_with_form_attr = tags::is_listed(local.as_str()) && tag.attr("form").is_some();
        let el = doc.create_element(QualName::new(None, ns, local), attrs);
        if html_integration_point && let Some(e) = doc.element_mut(el) {
            e.mathml_html_integration_point = true;
        }
        if form_candidate
            && !listed_with_form_attr
            && self.context.is_none()
            && !self.parsing_template_contents(doc)
            && let Some(form) = self.form
            && same_tree(doc, intended_parent, form)
            && let Some(e) = doc.element_mut(el)
        {
            e.form_owner = Some(form);
        }
        el
    }

    /// "Insert an element at the adjusted insertion location" (§13.2.6.1),
    /// with the location already adjusted.
    pub(super) fn insert_element_at(
        &mut self,
        doc: &mut Document,
        el: NodeId,
        loc: InsertionPoint,
    ) {
        // A detached element without children is an inclusive ancestor only
        // of itself, which avoids an ancestor walk per inserted element.
        let is_ancestor = if doc.first_child(el).is_none() {
            el == loc.parent
        } else {
            doc.is_inclusive_ancestor(el, loc.parent)
        };
        if doc.parent(el).is_some() || is_ancestor {
            return;
        }
        if matches!(doc.data(loc.parent), NodeData::Document)
            && doc.element_children(loc.parent).next().is_some()
        {
            return;
        }
        if let Some(r) = loc.before
            && doc.parent(r) != Some(loc.parent)
        {
            return;
        }
        if doc.insert_before(loc.parent, el, loc.before).is_ok() {
            self.element_inserted(doc, el);
        }
    }

    /// Create an element for `tag` in `ns`, insert it at the appropriate
    /// place and return it, without touching the stack.
    fn create_and_insert(
        &mut self,
        doc: &mut Document,
        tag: &Tag,
        ns: Namespace,
        local: Atom,
    ) -> NodeId {
        let loc = self.appropriate_place(doc, None);
        let el = self.create_element_for_token(doc, tag, ns, local, loc.parent);
        self.insert_element_at(doc, el, loc);
        el
    }

    /// "Insert a foreign element" (§13.2.6.1) with an explicit local name.
    /// Returns the element and whether it was pushed onto the stack (it is
    /// not when the stack is at [`super::MAX_TREE_DEPTH`]).
    pub(super) fn insert_foreign_element(
        &mut self,
        doc: &mut Document,
        tag: &Tag,
        ns: Namespace,
        local: Atom,
    ) -> (NodeId, bool) {
        let el = self.create_and_insert(doc, tag, ns, local);
        if self.can_push() {
            self.push(doc, el);
            (el, true)
        } else {
            self.error("nesting-depth-limit-reached");
            (el, false)
        }
    }

    /// "Insert an HTML element" for `tag` (§13.2.6.1), subject to the depth
    /// limit (see [`TreeBuilder::insert_foreign_element`]).
    pub(super) fn insert_html_element(&mut self, doc: &mut Document, tag: &Tag) -> (NodeId, bool) {
        self.insert_foreign_element(doc, tag, Namespace::Html, tag.name.clone())
    }

    /// "Insert an HTML element" that is always pushed: used for elements
    /// parsed in the "text" insertion mode, which pops them at their end tag,
    /// so they exceed the depth limit by at most one.
    pub(super) fn insert_html_element_forced(&mut self, doc: &mut Document, tag: &Tag) -> NodeId {
        let el = self.create_and_insert(doc, tag, Namespace::Html, tag.name.clone());
        self.push(doc, el);
        el
    }

    /// "Insert an HTML element for the token. Immediately pop the current
    /// node off the stack of open elements." The element never needs to be
    /// on the stack, so this inserts it directly; "finish parsing the
    /// children" still runs for it.
    pub(super) fn insert_html_leaf(&mut self, doc: &mut Document, tag: &Tag) -> NodeId {
        let el = self.create_and_insert(doc, tag, Namespace::Html, tag.name.clone());
        self.finish_parsing_children(doc, el);
        el
    }

    /// "Insert a character" (§13.2.6.1) for a run of characters. Text merges
    /// into a preceding Text node at the insertion point ("flush pending
    /// text"); text destined for the Document node is dropped.
    pub(super) fn insert_text(&mut self, doc: &mut Document, text: &str) {
        if text.is_empty() {
            return;
        }
        let loc = self.appropriate_place(doc, None);
        if matches!(doc.data(loc.parent), NodeData::Document) {
            return;
        }
        if let Some(r) = loc.before
            && doc.parent(r) != Some(loc.parent)
        {
            return;
        }
        let _ = doc.insert_text_before(loc.parent, text, loc.before);
    }

    /// "Insert a comment" / "insert a processing instruction" (§13.2.6.1)
    /// for a comment or processing instruction token, at `loc` or at the
    /// appropriate place. Other tokens are ignored.
    pub(super) fn insert_markup(
        &mut self,
        doc: &mut Document,
        token: &Tok,
        loc: Option<InsertionPoint>,
    ) {
        let loc = match loc {
            Some(l) => self.adjust_location(l),
            None => self.appropriate_place(doc, None),
        };
        if let Some(r) = loc.before
            && doc.parent(r) != Some(loc.parent)
        {
            return;
        }
        let node = match token {
            Tok::Comment(data) => doc.create_comment(data.as_str()),
            Tok::Pi { target, data } => {
                doc.create_processing_instruction(target.as_str(), data.as_str())
            }
            _ => return,
        };
        let _ = doc.insert_before(loc.parent, node, loc.before);
    }

    /// Insert a comment or processing instruction as the last child of the
    /// Document node.
    pub(super) fn insert_markup_in_document(&mut self, doc: &mut Document, token: &Tok) {
        let root = doc.root();
        self.insert_markup(doc, token, Some(InsertionPoint::append_to(root)));
    }

    /// Insert a comment or processing instruction as the last child of the
    /// first element on the stack (the `html` element; redirected to the
    /// fragment in the fragment case).
    pub(super) fn insert_markup_in_html(&mut self, doc: &mut Document, token: &Tok) {
        let target = self.open.first().copied().unwrap_or(doc.root());
        self.insert_markup(doc, token, Some(InsertionPoint::append_to(target)));
    }

    /// Hook run after the parser inserted an element.
    fn element_inserted(&mut self, doc: &mut Document, el: NodeId) {
        let Some(e) = doc.element(el) else {
            return;
        };
        if e.name.ns != Namespace::Html {
            return;
        }
        if e.name.local == atoms::OPTION || e.name.local == atoms::SELECTEDCONTENT {
            self.select_related_inserted(doc, el);
        }
    }
}

/// Whether `a` and `b` are in the same tree (share a root).
fn same_tree(doc: &Document, a: NodeId, b: NodeId) -> bool {
    doc.ancestors(a).last() == doc.ancestors(b).last()
}
