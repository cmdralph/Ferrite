//! The "in template", "after body" and frameset insertion modes (WHATWG
//! HTML §13.2.6.4.16–§13.2.6.4.21), non-character tokens.

use ferrite_dom::{Document, atoms};

use super::{InsertionMode, Step, Tok, TokenizerControl, TreeBuilder};

impl TreeBuilder {
    /// §13.2.6.4.16 The "in template" insertion mode.
    pub(super) fn in_template(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        t: Tok,
    ) -> Step {
        use InsertionMode as M;
        match &t {
            Tok::Comment(_) | Tok::Pi { .. } | Tok::Doctype(_) | Tok::Characters(_) => {
                self.in_body(doc, ctl, t)
            }
            Tok::StartTag(tag) => {
                let next = match tag.name.as_str() {
                    "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script"
                    | "style" | "template" | "title" => return self.in_head(doc, ctl, t),
                    "caption" | "colgroup" | "tbody" | "tfoot" | "thead" => M::InTable,
                    "col" => M::InColumnGroup,
                    "tr" => M::InTableBody,
                    "td" | "th" => M::InRow,
                    _ => M::InBody,
                };
                self.template_modes.pop();
                self.template_modes.push(next);
                self.mode = next;
                Step::Reprocess(t)
            }
            Tok::EndTag(tag) if tag.name == atoms::TEMPLATE => self.in_head(doc, ctl, t),
            Tok::EndTag(_) => {
                self.error("unexpected-end-tag");
                Step::Done
            }
            Tok::Eof => {
                if !self.template_on_stack() {
                    self.stop_parsing(doc);
                    return Step::Done;
                }
                self.error("eof-in-template");
                self.pop_until_html(doc, "template");
                self.clear_active_to_last_marker();
                self.template_modes.pop();
                self.reset_insertion_mode(doc);
                Step::Reprocess(t)
            }
        }
    }

    /// §13.2.6.4.17 The "after body" insertion mode.
    pub(super) fn after_body(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        t: Tok,
    ) -> Step {
        match t {
            t @ (Tok::Comment(_) | Tok::Pi { .. }) => {
                self.insert_markup_in_html(doc, &t);
                Step::Done
            }
            Tok::Doctype(_) => {
                self.error("unexpected-doctype");
                Step::Done
            }
            Tok::StartTag(ref tag) if tag.name == atoms::HTML => self.in_body(doc, ctl, t),
            Tok::EndTag(ref tag) if tag.name == atoms::HTML => {
                if self.context.is_some() {
                    self.error("unexpected-end-tag");
                } else {
                    self.mode = InsertionMode::AfterAfterBody;
                }
                Step::Done
            }
            Tok::Eof => {
                self.stop_parsing(doc);
                Step::Done
            }
            other => {
                self.error("unexpected-token-after-body");
                self.mode = InsertionMode::InBody;
                Step::Reprocess(other)
            }
        }
    }

    /// §13.2.6.4.18 The "in frameset" insertion mode.
    pub(super) fn in_frameset(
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
            Tok::StartTag(tag) => match tag.name.as_str() {
                "html" => self.in_body(doc, ctl, Tok::StartTag(tag)),
                "frameset" => {
                    self.insert_html_element(doc, &tag);
                    Step::Done
                }
                "frame" => {
                    self.insert_html_leaf(doc, &tag);
                    self.acknowledge_self_closing();
                    Step::Done
                }
                "noframes" => self.in_head(doc, ctl, Tok::StartTag(tag)),
                _ => {
                    self.error("unexpected-start-tag-in-frameset");
                    Step::Done
                }
            },
            Tok::EndTag(ref tag) if tag.name == atoms::FRAMESET => {
                if self.open.len() <= 1 {
                    self.error("unexpected-end-tag");
                    return Step::Done;
                }
                self.pop(doc);
                if self.context.is_none() && !self.current_is(doc, "frameset") {
                    self.mode = InsertionMode::AfterFrameset;
                }
                Step::Done
            }
            Tok::Eof => {
                if self.open.len() > 1 {
                    self.error("eof-in-frameset");
                }
                self.stop_parsing(doc);
                Step::Done
            }
            _ => {
                self.error("unexpected-token-in-frameset");
                Step::Done
            }
        }
    }

    /// §13.2.6.4.19 The "after frameset" insertion mode.
    pub(super) fn after_frameset(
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
            Tok::EndTag(ref tag) if tag.name == atoms::HTML => {
                self.mode = InsertionMode::AfterAfterFrameset;
                Step::Done
            }
            Tok::StartTag(ref tag) if tag.name == atoms::NOFRAMES => self.in_head(doc, ctl, t),
            Tok::Eof => {
                self.stop_parsing(doc);
                Step::Done
            }
            _ => {
                self.error("unexpected-token-after-frameset");
                Step::Done
            }
        }
    }

    /// §13.2.6.4.20 The "after after body" insertion mode.
    pub(super) fn after_after_body(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        t: Tok,
    ) -> Step {
        match t {
            t @ (Tok::Comment(_) | Tok::Pi { .. }) => {
                self.insert_markup_in_document(doc, &t);
                Step::Done
            }
            Tok::Doctype(_) => self.in_body(doc, ctl, t),
            Tok::StartTag(ref tag) if tag.name == atoms::HTML => self.in_body(doc, ctl, t),
            Tok::Eof => {
                self.stop_parsing(doc);
                Step::Done
            }
            other => {
                self.error("unexpected-token-after-after-body");
                self.mode = InsertionMode::InBody;
                Step::Reprocess(other)
            }
        }
    }

    /// §13.2.6.4.21 The "after after frameset" insertion mode.
    pub(super) fn after_after_frameset(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        t: Tok,
    ) -> Step {
        match t {
            t @ (Tok::Comment(_) | Tok::Pi { .. }) => {
                self.insert_markup_in_document(doc, &t);
                Step::Done
            }
            Tok::Doctype(_) => self.in_body(doc, ctl, t),
            Tok::StartTag(ref tag) if tag.name == atoms::HTML => self.in_body(doc, ctl, t),
            Tok::StartTag(ref tag) if tag.name == atoms::NOFRAMES => self.in_head(doc, ctl, t),
            Tok::Eof => {
                self.stop_parsing(doc);
                Step::Done
            }
            _ => {
                self.error("unexpected-token-after-after-frameset");
                Step::Done
            }
        }
    }
}
