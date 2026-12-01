//! The table insertion modes (WHATWG HTML §13.2.6.4.9–§13.2.6.4.15),
//! non-character tokens. Character tokens are handled in `chars.rs`.

use ferrite_dom::{Document, atoms};

use super::tags::Scope;
use super::{InsertionMode, Step, Tok, TokenizerControl, TreeBuilder, synthetic_tag};
use crate::tokenizer::Tag;

const TABLE_CONTEXT: &[&str] = &["table", "template"];
const TABLE_BODY_CONTEXT: &[&str] = &["tbody", "tfoot", "thead", "template"];
const TABLE_ROW_CONTEXT: &[&str] = &["tr", "template"];

impl TreeBuilder {
    /// §13.2.6.4.9 The "in table" insertion mode.
    pub(super) fn in_table(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        t: Tok,
    ) -> Step {
        match t {
            t @ (Tok::Comment(_) | Tok::Pi { .. }) => {
                self.insert_markup(doc, &t, None);
                Step::Done
            }
            Tok::Doctype(_) => {
                self.error("unexpected-doctype");
                Step::Done
            }
            Tok::StartTag(tag) => self.in_table_start_tag(doc, ctl, tag),
            Tok::EndTag(tag) => match tag.name.as_str() {
                "table" => {
                    if !self.has_html_in_scope(doc, "table", Scope::Table) {
                        self.error("unexpected-end-tag");
                    } else {
                        self.pop_until_html(doc, "table");
                        self.reset_insertion_mode(doc);
                    }
                    Step::Done
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "tbody" | "td" | "tfoot"
                | "th" | "thead" | "tr" => {
                    self.error("unexpected-end-tag");
                    Step::Done
                }
                "template" => self.in_head(doc, ctl, Tok::EndTag(tag)),
                _ => self.in_table_anything_else(doc, ctl, Tok::EndTag(tag)),
            },
            Tok::Eof => self.in_body(doc, ctl, Tok::Eof),
            Tok::Characters(text) => {
                self.process_characters_in_mode(InsertionMode::InTable, doc, &text);
                Step::Done
            }
        }
    }

    fn in_table_start_tag(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        tag: Tag,
    ) -> Step {
        match tag.name.as_str() {
            "caption" => {
                self.clear_stack_back_to(doc, TABLE_CONTEXT);
                if self.refuse_if_full() {
                    return Step::Done;
                }
                self.insert_marker();
                self.insert_html_element(doc, &tag);
                self.mode = InsertionMode::InCaption;
                Step::Done
            }
            "colgroup" => {
                self.clear_stack_back_to(doc, TABLE_CONTEXT);
                if self.refuse_if_full() {
                    return Step::Done;
                }
                self.insert_html_element(doc, &tag);
                self.mode = InsertionMode::InColumnGroup;
                Step::Done
            }
            "col" => {
                self.clear_stack_back_to(doc, TABLE_CONTEXT);
                if self.refuse_if_full() {
                    return Step::Done;
                }
                self.insert_html_element(doc, &synthetic_tag(atoms::COLGROUP));
                self.mode = InsertionMode::InColumnGroup;
                Step::Reprocess(Tok::StartTag(tag))
            }
            "tbody" | "tfoot" | "thead" => {
                self.clear_stack_back_to(doc, TABLE_CONTEXT);
                if self.refuse_if_full() {
                    return Step::Done;
                }
                self.insert_html_element(doc, &tag);
                self.mode = InsertionMode::InTableBody;
                Step::Done
            }
            "td" | "th" | "tr" => {
                self.clear_stack_back_to(doc, TABLE_CONTEXT);
                if self.refuse_if_full() {
                    return Step::Done;
                }
                self.insert_html_element(doc, &synthetic_tag(atoms::TBODY));
                self.mode = InsertionMode::InTableBody;
                Step::Reprocess(Tok::StartTag(tag))
            }
            "table" => {
                self.error("nested-table");
                if !self.has_html_in_scope(doc, "table", Scope::Table) {
                    return Step::Done;
                }
                self.pop_until_html(doc, "table");
                self.reset_insertion_mode(doc);
                Step::Reprocess(Tok::StartTag(tag))
            }
            "style" | "script" | "template" => self.in_head(doc, ctl, Tok::StartTag(tag)),
            "input"
                if tag
                    .attr("type")
                    .is_some_and(|v| v.eq_ignore_ascii_case("hidden")) =>
            {
                self.error("hidden-input-in-table");
                self.insert_html_leaf(doc, &tag);
                self.acknowledge_self_closing();
                Step::Done
            }
            "form" => {
                self.error("form-in-table");
                let in_template = self.parsing_template_contents(doc);
                if self.form.is_some() && !in_template {
                    return Step::Done;
                }
                let el = self.insert_html_leaf(doc, &tag);
                if !in_template {
                    self.form = Some(el);
                }
                Step::Done
            }
            _ => self.in_table_anything_else(doc, ctl, Tok::StartTag(tag)),
        }
    }

    /// When the stack is at the depth limit, a table-part start tag (which
    /// would make the new element the current node and switch the insertion
    /// mode) is ignored. Returns `true` if the token must be ignored.
    fn refuse_if_full(&mut self) -> bool {
        if self.can_push() {
            false
        } else {
            self.error("nesting-depth-limit-reached");
            true
        }
    }

    /// "Anything else" in the "in table" insertion mode: process the token
    /// using the "in body" rules with foster parenting enabled.
    pub(super) fn in_table_anything_else(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        t: Tok,
    ) -> Step {
        self.error("foster-parented-content-in-table");
        self.foster_parenting = true;
        let step = self.in_body(doc, ctl, t);
        self.foster_parenting = false;
        step
    }

    /// §13.2.6.4.10 The "in table text" insertion mode: any non-character
    /// token flushes the pending table character tokens.
    pub(super) fn in_table_text(&mut self, doc: &mut Document, t: Tok) -> Step {
        self.flush_pending_table_text(doc);
        self.mode = self.original_mode;
        Step::Reprocess(t)
    }

    /// §13.2.6.4.11 The "in caption" insertion mode.
    pub(super) fn in_caption(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        t: Tok,
    ) -> Step {
        let ends_caption = match &t {
            Tok::EndTag(tag) => match tag.name.as_str() {
                "caption" => Some(false),
                "table" => Some(true),
                "body" | "col" | "colgroup" | "html" | "tbody" | "td" | "tfoot" | "th"
                | "thead" | "tr" => {
                    self.error("unexpected-end-tag");
                    return Step::Done;
                }
                _ => None,
            },
            Tok::StartTag(tag) => matches!(
                tag.name.as_str(),
                "caption" | "col" | "colgroup" | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr"
            )
            .then_some(true),
            _ => None,
        };
        let Some(reprocess) = ends_caption else {
            return self.in_body(doc, ctl, t);
        };
        if !self.has_html_in_scope(doc, "caption", Scope::Table) {
            self.error("unexpected-token-in-caption");
            return Step::Done;
        }
        self.generate_implied_end_tags(doc, None);
        if !self.current_is(doc, "caption") {
            self.error("end-tag-with-unclosed-elements");
        }
        self.pop_until_html(doc, "caption");
        self.clear_active_to_last_marker();
        self.mode = InsertionMode::InTable;
        if reprocess {
            Step::Reprocess(t)
        } else {
            Step::Done
        }
    }

    /// §13.2.6.4.12 The "in column group" insertion mode.
    pub(super) fn in_column_group(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        t: Tok,
    ) -> Step {
        match t {
            t @ (Tok::Comment(_) | Tok::Pi { .. }) => {
                self.insert_markup(doc, &t, None);
                Step::Done
            }
            Tok::Doctype(_) => {
                self.error("unexpected-doctype");
                Step::Done
            }
            Tok::StartTag(ref tag) if tag.name == atoms::HTML => self.in_body(doc, ctl, t),
            Tok::StartTag(ref tag) if tag.name == atoms::COL => {
                self.insert_html_leaf(doc, tag);
                self.acknowledge_self_closing();
                Step::Done
            }
            Tok::EndTag(ref tag) if tag.name == atoms::COLGROUP => {
                if self.current_is(doc, "colgroup") {
                    self.pop(doc);
                    self.mode = InsertionMode::InTable;
                } else {
                    self.error("unexpected-end-tag");
                }
                Step::Done
            }
            Tok::EndTag(ref tag) if tag.name == atoms::COL => {
                self.error("unexpected-end-tag");
                Step::Done
            }
            Tok::StartTag(ref tag) | Tok::EndTag(ref tag) if tag.name == atoms::TEMPLATE => {
                self.in_head(doc, ctl, t)
            }
            Tok::Eof => self.in_body(doc, ctl, t),
            other => {
                if self.current_is(doc, "colgroup") {
                    self.pop(doc);
                    self.mode = InsertionMode::InTable;
                    Step::Reprocess(other)
                } else {
                    self.error("unexpected-token-in-column-group");
                    Step::Done
                }
            }
        }
    }

    /// §13.2.6.4.13 The "in table body" insertion mode.
    pub(super) fn in_table_body(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        t: Tok,
    ) -> Step {
        match &t {
            Tok::StartTag(tag) => match tag.name.as_str() {
                "tr" => {
                    self.clear_stack_back_to(doc, TABLE_BODY_CONTEXT);
                    if self.refuse_if_full() {
                        return Step::Done;
                    }
                    self.insert_html_element(doc, tag);
                    self.mode = InsertionMode::InRow;
                    Step::Done
                }
                "th" | "td" => {
                    self.error("cell-outside-row");
                    self.clear_stack_back_to(doc, TABLE_BODY_CONTEXT);
                    if self.refuse_if_full() {
                        return Step::Done;
                    }
                    self.insert_html_element(doc, &synthetic_tag(atoms::TR));
                    self.mode = InsertionMode::InRow;
                    Step::Reprocess(t)
                }
                "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" => {
                    self.close_table_body_and_reprocess(doc, t)
                }
                _ => self.in_table(doc, ctl, t),
            },
            Tok::EndTag(tag) => match tag.name.as_str() {
                "tbody" | "tfoot" | "thead" => {
                    if !self.has_html_in_scope(doc, tag.name.as_str(), Scope::Table) {
                        self.error("unexpected-end-tag");
                        return Step::Done;
                    }
                    self.clear_stack_back_to(doc, TABLE_BODY_CONTEXT);
                    self.pop(doc);
                    self.mode = InsertionMode::InTable;
                    Step::Done
                }
                "table" => self.close_table_body_and_reprocess(doc, t),
                "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" | "tr" => {
                    self.error("unexpected-end-tag");
                    Step::Done
                }
                _ => self.in_table(doc, ctl, t),
            },
            _ => self.in_table(doc, ctl, t),
        }
    }

    /// Shared steps of "in table body" for table-structure start tags and
    /// the "table" end tag.
    fn close_table_body_and_reprocess(&mut self, doc: &mut Document, t: Tok) -> Step {
        let any_section = self.has_in_scope(doc, Scope::Table, |_, n| {
            n.ns == ferrite_dom::Namespace::Html
                && matches!(n.local.as_str(), "tbody" | "thead" | "tfoot")
        });
        if !any_section {
            self.error("unexpected-token-in-table-body");
            return Step::Done;
        }
        self.clear_stack_back_to(doc, TABLE_BODY_CONTEXT);
        self.pop(doc);
        self.mode = InsertionMode::InTable;
        Step::Reprocess(t)
    }

    /// §13.2.6.4.14 The "in row" insertion mode.
    pub(super) fn in_row(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        t: Tok,
    ) -> Step {
        match &t {
            Tok::StartTag(tag) => match tag.name.as_str() {
                "th" | "td" => {
                    self.clear_stack_back_to(doc, TABLE_ROW_CONTEXT);
                    if self.refuse_if_full() {
                        return Step::Done;
                    }
                    self.insert_html_element(doc, tag);
                    self.mode = InsertionMode::InCell;
                    self.insert_marker();
                    Step::Done
                }
                "caption" | "col" | "colgroup" | "tbody" | "tfoot" | "thead" | "tr" => {
                    self.close_row(doc, t)
                }
                _ => self.in_table(doc, ctl, t),
            },
            Tok::EndTag(tag) => match tag.name.as_str() {
                "tr" => {
                    if !self.has_html_in_scope(doc, "tr", Scope::Table) {
                        self.error("unexpected-end-tag");
                        return Step::Done;
                    }
                    self.clear_stack_back_to(doc, TABLE_ROW_CONTEXT);
                    self.pop(doc);
                    self.mode = InsertionMode::InTableBody;
                    Step::Done
                }
                "table" => self.close_row(doc, t),
                "tbody" | "tfoot" | "thead" => {
                    if !self.has_html_in_scope(doc, tag.name.as_str(), Scope::Table) {
                        self.error("unexpected-end-tag");
                        return Step::Done;
                    }
                    if !self.has_html_in_scope(doc, "tr", Scope::Table) {
                        return Step::Done;
                    }
                    self.clear_stack_back_to(doc, TABLE_ROW_CONTEXT);
                    self.pop(doc);
                    self.mode = InsertionMode::InTableBody;
                    Step::Reprocess(t)
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "td" | "th" => {
                    self.error("unexpected-end-tag");
                    Step::Done
                }
                _ => self.in_table(doc, ctl, t),
            },
            _ => self.in_table(doc, ctl, t),
        }
    }

    /// Shared steps of "in row" for table-structure start tags and the
    /// "table" end tag.
    fn close_row(&mut self, doc: &mut Document, t: Tok) -> Step {
        if !self.has_html_in_scope(doc, "tr", Scope::Table) {
            self.error("unexpected-token-in-row");
            return Step::Done;
        }
        self.clear_stack_back_to(doc, TABLE_ROW_CONTEXT);
        self.pop(doc);
        self.mode = InsertionMode::InTableBody;
        Step::Reprocess(t)
    }

    /// §13.2.6.4.15 The "in cell" insertion mode.
    pub(super) fn in_cell(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        t: Tok,
    ) -> Step {
        match &t {
            Tok::EndTag(tag) => match tag.name.as_str() {
                "td" | "th" => {
                    let local = tag.name.as_str();
                    if !self.has_html_in_scope(doc, local, Scope::Table) {
                        self.error("unexpected-end-tag");
                        return Step::Done;
                    }
                    self.generate_implied_end_tags(doc, None);
                    if !self.current_is(doc, local) {
                        self.error("end-tag-with-unclosed-elements");
                    }
                    self.pop_until_html(doc, local);
                    self.clear_active_to_last_marker();
                    self.mode = InsertionMode::InRow;
                    Step::Done
                }
                "body" | "caption" | "col" | "colgroup" | "html" => {
                    self.error("unexpected-end-tag");
                    Step::Done
                }
                "table" | "tbody" | "tfoot" | "thead" | "tr" => {
                    if !self.has_html_in_scope(doc, tag.name.as_str(), Scope::Table) {
                        self.error("unexpected-end-tag");
                        return Step::Done;
                    }
                    self.close_cell(doc);
                    Step::Reprocess(t)
                }
                _ => self.in_body(doc, ctl, t),
            },
            Tok::StartTag(tag)
                if matches!(
                    tag.name.as_str(),
                    "caption"
                        | "col"
                        | "colgroup"
                        | "tbody"
                        | "td"
                        | "tfoot"
                        | "th"
                        | "thead"
                        | "tr"
                ) =>
            {
                // The spec asserts a td or th is in table scope here; stay
                // robust if a hand-fed token stream breaks the invariant.
                let has_cell = self.has_in_scope(doc, Scope::Table, |_, n| {
                    n.ns == ferrite_dom::Namespace::Html && matches!(n.local.as_str(), "td" | "th")
                });
                if !has_cell {
                    self.error("unexpected-start-tag");
                    return Step::Done;
                }
                self.close_cell(doc);
                Step::Reprocess(t)
            }
            _ => self.in_body(doc, ctl, t),
        }
    }

    /// "Close the cell" (§13.2.6.4.15).
    fn close_cell(&mut self, doc: &mut Document) {
        self.generate_implied_end_tags(doc, None);
        if !self.current_is_one_of(doc, &["td", "th"]) {
            self.error("end-tag-with-unclosed-elements");
        }
        self.pop_until_html_one_of(doc, &["td", "th"]);
        self.clear_active_to_last_marker();
        self.mode = InsertionMode::InRow;
    }
}
