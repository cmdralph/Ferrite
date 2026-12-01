//! The "initial" through "after head" insertion modes and the "text" mode
//! (WHATWG HTML §13.2.6.4.1–§13.2.6.4.6, §13.2.6.4.8), plus the generic raw
//! text / RCDATA element parsing algorithms (§13.2.6.2).

use ferrite_dom::{Document, Namespace, NodeData, QuirksMode, atoms};

use super::insert::InsertionPoint;
use super::stack::is_html_named;
use super::{InsertionMode, Step, Tok, TokenizerControl, TreeBuilder, quirks, synthetic_tag};
use crate::tokenizer::{Doctype, State, Tag};

impl TreeBuilder {
    /// §13.2.6.4.1 The "initial" insertion mode (non-character tokens).
    pub(super) fn initial(&mut self, doc: &mut Document, t: Tok) -> Step {
        match t {
            t @ (Tok::Comment(_) | Tok::Pi { .. }) => {
                self.insert_markup_in_document(doc, &t);
                Step::Done
            }
            Tok::Doctype(d) => {
                self.insert_doctype(doc, &d);
                self.mode = InsertionMode::BeforeHtml;
                Step::Done
            }
            other => {
                self.initial_anything_else(doc);
                Step::Reprocess(other)
            }
        }
    }

    /// "Anything else" in the "initial" insertion mode.
    pub(super) fn initial_anything_else(&mut self, doc: &mut Document) {
        self.error("missing-doctype");
        doc.set_quirks_mode(QuirksMode::Quirks);
        self.mode = InsertionMode::BeforeHtml;
    }

    /// The DOCTYPE token steps of the "initial" insertion mode.
    fn insert_doctype(&mut self, doc: &mut Document, d: &Doctype) {
        if !quirks::is_conforming_doctype(d) {
            self.error("non-conforming-doctype");
        }
        let node = doc.create_doctype(
            d.name.clone().unwrap_or_default(),
            d.public_id.clone().unwrap_or_default(),
            d.system_id.clone().unwrap_or_default(),
        );
        let root = doc.root();
        let has_doctype_or_element = doc
            .children(root)
            .any(|c| matches!(doc.data(c), NodeData::Doctype(_) | NodeData::Element(_)));
        if !has_doctype_or_element {
            let _ = doc.append_child(root, node);
        }
        // Not an iframe srcdoc document, and the parser can change the mode.
        let mode = quirks::quirks_mode_for(d);
        if mode != QuirksMode::NoQuirks {
            doc.set_quirks_mode(mode);
        }
    }

    /// §13.2.6.4.2 The "before html" insertion mode.
    pub(super) fn before_html(&mut self, doc: &mut Document, t: Tok) -> Step {
        match t {
            Tok::Doctype(_) => {
                self.error("unexpected-doctype");
                Step::Done
            }
            t @ (Tok::Comment(_) | Tok::Pi { .. }) => {
                self.insert_markup_in_document(doc, &t);
                Step::Done
            }
            Tok::StartTag(tag) if tag.name == atoms::HTML => {
                self.insert_html_root(doc, &tag);
                self.mode = InsertionMode::BeforeHead;
                Step::Done
            }
            Tok::EndTag(tag) if !matches!(tag.name.as_str(), "head" | "body" | "html" | "br") => {
                self.error("unexpected-end-tag");
                Step::Done
            }
            other => {
                self.before_html_anything_else(doc);
                Step::Reprocess(other)
            }
        }
    }

    /// "Anything else" in the "before html" insertion mode.
    pub(super) fn before_html_anything_else(&mut self, doc: &mut Document) {
        self.insert_html_root(doc, &synthetic_tag(atoms::HTML));
        self.mode = InsertionMode::BeforeHead;
    }

    /// Create the `html` element, append it to the Document and push it.
    fn insert_html_root(&mut self, doc: &mut Document, tag: &Tag) {
        let root = doc.root();
        let el = self.create_element_for_token(doc, tag, Namespace::Html, atoms::HTML, root);
        self.insert_element_at(doc, el, InsertionPoint::append_to(root));
        self.push(doc, el);
    }

    /// §13.2.6.4.3 The "before head" insertion mode.
    pub(super) fn before_head(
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
            Tok::StartTag(tag) if tag.name == atoms::HEAD => {
                let (el, _) = self.insert_html_element(doc, &tag);
                self.head = Some(el);
                self.mode = InsertionMode::InHead;
                Step::Done
            }
            Tok::EndTag(tag) if !matches!(tag.name.as_str(), "head" | "body" | "html" | "br") => {
                self.error("unexpected-end-tag");
                Step::Done
            }
            other => {
                self.before_head_anything_else(doc);
                Step::Reprocess(other)
            }
        }
    }

    /// "Anything else" in the "before head" insertion mode.
    pub(super) fn before_head_anything_else(&mut self, doc: &mut Document) {
        let (el, _) = self.insert_html_element(doc, &synthetic_tag(atoms::HEAD));
        self.head = Some(el);
        self.mode = InsertionMode::InHead;
    }

    /// §13.2.6.4.4 The "in head" insertion mode.
    pub(super) fn in_head(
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
            Tok::StartTag(tag) => self.in_head_start_tag(doc, ctl, tag),
            Tok::EndTag(tag) => match tag.name.as_str() {
                "head" => {
                    self.pop(doc);
                    self.mode = InsertionMode::AfterHead;
                    Step::Done
                }
                "body" | "html" | "br" => {
                    self.in_head_anything_else(doc);
                    Step::Reprocess(Tok::EndTag(tag))
                }
                "template" => {
                    self.end_template(doc);
                    Step::Done
                }
                _ => {
                    self.error("unexpected-end-tag");
                    Step::Done
                }
            },
            other => {
                self.in_head_anything_else(doc);
                Step::Reprocess(other)
            }
        }
    }

    fn in_head_start_tag(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        tag: Tag,
    ) -> Step {
        match tag.name.as_str() {
            "html" => self.in_body(doc, ctl, Tok::StartTag(tag)),
            "base" | "basefont" | "bgsound" | "link" | "meta" => {
                // `meta` charset/http-equiv encoding changes are the
                // encoding layer's job; the confidence is never "tentative"
                // once the tree builder runs on decoded text.
                self.insert_html_leaf(doc, &tag);
                self.acknowledge_self_closing();
                Step::Done
            }
            "title" => {
                self.parse_text_element(doc, ctl, &tag, State::Rcdata);
                Step::Done
            }
            "noscript" if self.scripting => {
                self.parse_text_element(doc, ctl, &tag, State::Rawtext);
                Step::Done
            }
            "noframes" | "style" => {
                self.parse_text_element(doc, ctl, &tag, State::Rawtext);
                Step::Done
            }
            "noscript" => {
                self.insert_html_element(doc, &tag);
                self.mode = InsertionMode::InHeadNoscript;
                Step::Done
            }
            "script" => {
                // Parser document, intended document and force async are
                // script-execution state (Milestone 4); the element is
                // created, inserted and pushed exactly like any other.
                self.insert_html_element_forced(doc, &tag);
                Self::switch_tokenizer(ctl, State::ScriptData, &tag.name);
                self.original_mode = self.mode;
                self.mode = InsertionMode::Text;
                Step::Done
            }
            "template" => {
                self.start_template(doc, &tag);
                Step::Done
            }
            "head" => {
                self.error("unexpected-start-tag");
                Step::Done
            }
            _ => {
                self.in_head_anything_else(doc);
                Step::Reprocess(Tok::StartTag(tag))
            }
        }
    }

    /// "Anything else" in the "in head" insertion mode.
    pub(super) fn in_head_anything_else(&mut self, doc: &mut Document) {
        self.pop(doc);
        self.mode = InsertionMode::AfterHead;
    }

    /// The "template" start tag in the "in head" insertion mode.
    fn start_template(&mut self, doc: &mut Document, tag: &Tag) {
        if !self.can_push() {
            self.error("nesting-depth-limit-reached");
            return;
        }
        self.insert_marker();
        self.frameset_ok = false;
        self.mode = InsertionMode::InTemplate;
        self.template_modes.push(InsertionMode::InTemplate);
        let loc = self.appropriate_place(doc, None);
        let template =
            self.create_element_for_token(doc, tag, Namespace::Html, atoms::TEMPLATE, loc.parent);
        self.push(doc, template);
        // "allow declarative shadow roots" is false and content patching is
        // unsupported, so every branch inserts the template normally.
        self.insert_element_at(doc, template, loc);
    }

    /// The "template" end tag in the "in head" insertion mode.
    pub(super) fn end_template(&mut self, doc: &mut Document) {
        if !self.template_on_stack() {
            self.error("unexpected-end-tag");
            return;
        }
        self.generate_implied_end_tags_thoroughly(doc);
        if !self.current_is(doc, "template") {
            self.error("unexpected-open-element-at-template-end");
        }
        self.pop_until_html(doc, "template");
        self.clear_active_to_last_marker();
        self.template_modes.pop();
        self.reset_insertion_mode(doc);
    }

    /// The generic raw text and RCDATA element parsing algorithms (§13.2.6.2).
    pub(super) fn parse_text_element(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        tag: &Tag,
        state: State,
    ) {
        self.insert_html_element_forced(doc, tag);
        Self::switch_tokenizer(ctl, state, &tag.name);
        self.original_mode = self.mode;
        self.mode = InsertionMode::Text;
    }

    /// §13.2.6.4.5 The "in head noscript" insertion mode.
    pub(super) fn in_head_noscript(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        t: Tok,
    ) -> Step {
        match t {
            Tok::Doctype(_) => {
                self.error("unexpected-doctype");
                Step::Done
            }
            Tok::StartTag(ref tag) if tag.name == atoms::HTML => self.in_body(doc, ctl, t),
            Tok::EndTag(ref tag) if tag.name == atoms::NOSCRIPT => {
                self.pop(doc);
                self.mode = InsertionMode::InHead;
                Step::Done
            }
            Tok::Comment(_) | Tok::Pi { .. } => self.in_head(doc, ctl, t),
            Tok::StartTag(ref tag)
                if matches!(
                    tag.name.as_str(),
                    "basefont" | "bgsound" | "link" | "meta" | "noframes" | "style"
                ) =>
            {
                self.in_head(doc, ctl, t)
            }
            Tok::StartTag(ref tag) if matches!(tag.name.as_str(), "head" | "noscript") => {
                self.error("unexpected-start-tag");
                Step::Done
            }
            Tok::EndTag(ref tag) if tag.name != atoms::BR => {
                self.error("unexpected-end-tag");
                Step::Done
            }
            other => {
                self.in_head_noscript_anything_else(doc);
                Step::Reprocess(other)
            }
        }
    }

    /// "Anything else" in the "in head noscript" insertion mode.
    pub(super) fn in_head_noscript_anything_else(&mut self, doc: &mut Document) {
        self.error("unexpected-token-in-head-noscript");
        self.pop(doc);
        self.mode = InsertionMode::InHead;
    }

    /// §13.2.6.4.6 The "after head" insertion mode.
    pub(super) fn after_head(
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
                "body" => {
                    self.insert_html_element(doc, &tag);
                    self.frameset_ok = false;
                    self.mode = InsertionMode::InBody;
                    Step::Done
                }
                "frameset" => {
                    self.insert_html_element(doc, &tag);
                    self.mode = InsertionMode::InFrameset;
                    Step::Done
                }
                "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script"
                | "style" | "template" | "title" => {
                    self.error("unexpected-start-tag-after-head");
                    let Some(head) = self.head else {
                        return Step::Done;
                    };
                    self.push(doc, head);
                    let step = self.in_head(doc, ctl, Tok::StartTag(tag));
                    self.remove_from_stack(doc, head);
                    step
                }
                "head" => {
                    self.error("unexpected-start-tag");
                    Step::Done
                }
                _ => {
                    self.after_head_anything_else(doc);
                    Step::Reprocess(Tok::StartTag(tag))
                }
            },
            Tok::EndTag(tag) => match tag.name.as_str() {
                "template" => self.in_head(doc, ctl, Tok::EndTag(tag)),
                "body" | "html" | "br" => {
                    self.after_head_anything_else(doc);
                    Step::Reprocess(Tok::EndTag(tag))
                }
                _ => {
                    self.error("unexpected-end-tag");
                    Step::Done
                }
            },
            other => {
                self.after_head_anything_else(doc);
                Step::Reprocess(other)
            }
        }
    }

    /// "Anything else" in the "after head" insertion mode.
    pub(super) fn after_head_anything_else(&mut self, doc: &mut Document) {
        self.insert_html_element(doc, &synthetic_tag(atoms::BODY));
        self.frameset_ok = true;
        self.mode = InsertionMode::InBody;
    }

    /// §13.2.6.4.8 The "text" insertion mode (non-character tokens).
    pub(super) fn text_mode(&mut self, doc: &mut Document, t: Tok) -> Step {
        match t {
            Tok::Eof => {
                self.error("eof-in-element-that-can-contain-only-text");
                // A script popped here is marked "already started" (it never
                // runs); script state belongs to Milestone 4.
                self.pop(doc);
                self.mode = self.original_mode;
                Step::Reprocess(Tok::Eof)
            }
            Tok::EndTag(tag) => {
                let current = self.current_node();
                self.pop(doc);
                self.mode = self.original_mode;
                match current {
                    Some(script)
                        if tag.name == atoms::SCRIPT
                            && self.context.is_none()
                            && is_html_named(doc, script, "script") =>
                    {
                        Step::Script(script)
                    }
                    _ => Step::Done,
                }
            }
            _ => {
                // The tokenizer only emits character, end tag and EOF tokens
                // in the RCDATA/RAWTEXT/script data states.
                self.error("unexpected-token-in-text-mode");
                Step::Done
            }
        }
    }
}
