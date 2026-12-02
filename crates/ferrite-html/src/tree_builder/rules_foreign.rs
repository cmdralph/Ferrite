//! The rules for parsing tokens in foreign content (WHATWG HTML §13.2.6.5),
//! non-character tokens. Character tokens are handled in `chars.rs`.

use ferrite_dom::{Atom, Document, Namespace, atoms};

use super::stack::qual_name;
use super::{Step, Tok, TokenizerControl, TreeBuilder, foreign, tags};
use crate::tokenizer::Tag;

impl TreeBuilder {
    /// §13.2.6.5 The rules for parsing tokens in foreign content.
    pub(super) fn step_foreign(
        &mut self,
        doc: &mut Document,
        _ctl: &mut dyn TokenizerControl,
        t: Tok,
    ) -> Step {
        match t {
            Tok::Characters(text) => {
                self.foreign_characters(doc, &text);
                Step::Done
            }
            t @ (Tok::Comment(_) | Tok::Pi { .. }) => {
                self.insert_markup(doc, &t, None);
                Step::Done
            }
            Tok::Doctype(_) => {
                self.error("unexpected-doctype");
                Step::Done
            }
            Tok::StartTag(tag) if foreign::is_breakout_start_tag(&tag) => {
                self.break_out_of_foreign_content(doc);
                Step::ReprocessAsHtml(Tok::StartTag(tag))
            }
            Tok::EndTag(tag) if tag.name == atoms::BR || tag.name == atoms::P => {
                self.break_out_of_foreign_content(doc);
                Step::ReprocessAsHtml(Tok::EndTag(tag))
            }
            Tok::StartTag(tag) => self.foreign_start_tag(doc, tag),
            Tok::EndTag(tag) => self.foreign_end_tag(doc, tag),
            // The dispatcher always sends end-of-file to HTML content.
            Tok::Eof => Step::ReprocessAsHtml(Tok::Eof),
        }
    }

    /// The breakout steps: parse error, then pop until the current node is a
    /// MathML text integration point, an HTML integration point, or an HTML
    /// element.
    fn break_out_of_foreign_content(&mut self, doc: &mut Document) {
        self.error("html-tag-in-foreign-content");
        while self.open.len() > 1 {
            let Some(cur) = self.current_node() else {
                break;
            };
            let stop = qual_name(doc, cur).is_none_or(|n| {
                n.ns == Namespace::Html || tags::is_mathml_text_integration_point(n)
            }) || self.is_html_integration_point(doc, cur);
            if stop {
                break;
            }
            self.pop(doc);
        }
    }

    /// "Any other start tag" in foreign content.
    fn foreign_start_tag(&mut self, doc: &mut Document, tag: Tag) -> Step {
        let ns = self
            .adjusted_current_node()
            .and_then(|n| qual_name(doc, n))
            .map_or(Namespace::Html, |n| n.ns.clone());
        let local = if ns == Namespace::Svg {
            foreign::adjust_svg_tag_name(tag.name.as_str())
                .map_or_else(|| tag.name.clone(), Atom::from)
        } else {
            tag.name.clone()
        };
        let (el, pushed) = self.insert_foreign_element(doc, &tag, ns, local);
        if tag.self_closing {
            self.acknowledge_self_closing();
            if pushed {
                if tag.name == atoms::SCRIPT
                    && qual_name(doc, el).is_some_and(|n| n.ns == Namespace::Svg)
                {
                    return self.svg_script_end(doc);
                }
                self.pop(doc);
            }
        }
        Step::Done
    }

    /// The "script" end tag steps for an SVG `script` current node: pop it
    /// and surface it to the driver (the SVG rules would process it now).
    fn svg_script_end(&mut self, doc: &mut Document) -> Step {
        let Some(script) = self.pop(doc) else {
            return Step::Done;
        };
        if self.context.is_none() {
            Step::Script(script)
        } else {
            Step::Done
        }
    }

    /// End tags in foreign content.
    fn foreign_end_tag(&mut self, doc: &mut Document, tag: Tag) -> Step {
        if tag.name == atoms::SCRIPT
            && self
                .current_node()
                .and_then(|n| qual_name(doc, n))
                .is_some_and(|n| n.ns == Namespace::Svg && n.local == atoms::SCRIPT)
        {
            return self.svg_script_end(doc);
        }
        // "Any other end tag": walk down from the current node through
        // foreign elements looking for one with the token's name (ASCII
        // case-insensitively); reaching an HTML element hands the token to
        // the HTML rules, reaching the topmost element ignores it.
        let Some(top) = self.open.len().checked_sub(1) else {
            return Step::Done;
        };
        // The cached stack keys (see `stack::StackKey`) are ASCII
        // case-insensitive, like the comparison; a key match is confirmed
        // with the name.
        let key = tags::name_key(&tag.name);
        let matches_token = |tb: &TreeBuilder, i: usize| {
            tb.meta(i).is_some_and(|m| {
                m.name.local == tag.name
                    || m.name
                        .local
                        .as_str()
                        .eq_ignore_ascii_case(tag.name.as_str())
            })
        };
        let current_matches =
            self.stack_key(top).is_some_and(|k| k.key == key) && matches_token(self, top);
        if !current_matches {
            self.error("unexpected-end-tag-in-foreign-content");
        }
        if !self.may_have_name_key(key) {
            // No open element has the name, so the walk cannot match: it
            // ends at the first HTML element below the current node, at the
            // latest the root `html` element at index 0.
            if top == 0 {
                return Step::Done;
            }
            if self.stack_key(0).is_some_and(|k| k.html) {
                return Step::ReprocessAsHtml(Tok::EndTag(tag));
            }
        }
        let mut target = None;
        for (i, k) in self.open_keys.iter().enumerate().rev() {
            if i < top && k.html {
                break;
            }
            if i == 0 {
                return Step::Done;
            }
            if k.key == key && matches_token(self, i) {
                target = Some(i);
                break;
            }
        }
        match target {
            Some(i) => {
                self.pop_to_index(doc, i);
                Step::Done
            }
            None => Step::ReprocessAsHtml(Tok::EndTag(tag)),
        }
    }
}
