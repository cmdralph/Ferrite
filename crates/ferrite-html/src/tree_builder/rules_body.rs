//! The "in body" insertion mode (WHATWG HTML §13.2.6.4.7), non-character
//! tokens. Character tokens are handled in `chars.rs`.

use ferrite_dom::{Atom, Attribute, Document, Namespace, NodeId, QualName, QuirksMode, atoms};

use super::stack::is_html_named;
use super::tags::{self, Scope};
use super::{
    FormattingEntry, InsertionMode, MergeIndex, Step, Tok, TokenizerControl, TreeBuilder,
    synthetic_tag,
};
use crate::tokenizer::{State, Tag};

const HEADINGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];

/// Convert a token's attributes into un-namespaced DOM attributes.
fn plain_attrs(tag: &Tag) -> Vec<Attribute> {
    tag.attrs
        .iter()
        .map(|a| Attribute::new(QualName::attr(a.name.clone()), a.value.clone()))
        .collect()
}

impl TreeBuilder {
    /// §13.2.6.4.7 The "in body" insertion mode.
    pub(super) fn in_body(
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
            Tok::StartTag(tag) => self.in_body_start_tag(doc, ctl, tag),
            Tok::EndTag(tag) => self.in_body_end_tag(doc, ctl, tag),
            Tok::Eof => self.in_body_eof(doc, ctl),
            Tok::Characters(text) => {
                self.process_characters_in_mode(InsertionMode::InBody, doc, &text);
                Step::Done
            }
        }
    }

    fn in_body_eof(&mut self, doc: &mut Document, ctl: &mut dyn TokenizerControl) -> Step {
        if !self.template_modes.is_empty() {
            return self.in_template(doc, ctl, Tok::Eof);
        }
        if self.has_unclosed_body_content(doc) {
            self.error("eof-with-unclosed-elements");
        }
        self.stop_parsing(doc);
        Step::Done
    }

    fn in_body_start_tag(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        mut tag: Tag,
    ) -> Step {
        match tag.name.as_str() {
            "html" => {
                self.error("unexpected-start-tag");
                if !self.template_on_stack()
                    && let Some(&html) = self.open.first()
                {
                    self.merge_attributes(doc, html, &tag);
                }
            }
            "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script" | "style"
            | "template" | "title" => return self.in_head(doc, ctl, Tok::StartTag(tag)),
            "body" => {
                self.error("unexpected-start-tag");
                let body = self.open.get(1).copied();
                if let Some(body) = body
                    && is_html_named(doc, body, "body")
                    && !self.template_on_stack()
                {
                    self.frameset_ok = false;
                    self.merge_attributes(doc, body, &tag);
                }
            }
            "frameset" => {
                self.error("unexpected-start-tag");
                let body = self.open.get(1).copied();
                if let Some(body) = body
                    && is_html_named(doc, body, "body")
                    && self.frameset_ok
                {
                    doc.detach(body);
                    self.pop_to_index(doc, 1);
                    self.insert_html_element(doc, &tag);
                    self.mode = InsertionMode::InFrameset;
                }
            }
            "address" | "article" | "aside" | "blockquote" | "center" | "details" | "dialog"
            | "dir" | "div" | "dl" | "fieldset" | "figcaption" | "figure" | "footer" | "header"
            | "hgroup" | "main" | "menu" | "nav" | "ol" | "p" | "search" | "section"
            | "summary" | "ul" => {
                self.close_p_if_in_button_scope(doc);
                self.insert_html_element(doc, &tag);
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.close_p_if_in_button_scope(doc);
                if self.current_is_one_of(doc, HEADINGS) {
                    self.error("nested-heading");
                    self.pop(doc);
                }
                self.insert_html_element(doc, &tag);
            }
            "pre" | "listing" => {
                self.close_p_if_in_button_scope(doc);
                self.insert_html_element(doc, &tag);
                self.ignore_lf = true;
                self.frameset_ok = false;
            }
            "form" => {
                let in_template = self.parsing_template_contents(doc);
                if self.form.is_some() && !in_template {
                    self.error("nested-form");
                } else {
                    self.close_p_if_in_button_scope(doc);
                    let (el, _) = self.insert_html_element(doc, &tag);
                    if !in_template {
                        self.form = Some(el);
                    }
                }
            }
            "li" => {
                self.frameset_ok = false;
                self.close_list_item(doc, &["li"]);
                self.close_p_if_in_button_scope(doc);
                self.insert_html_element(doc, &tag);
            }
            "dd" | "dt" => {
                self.frameset_ok = false;
                self.close_list_item(doc, &["dd", "dt"]);
                self.close_p_if_in_button_scope(doc);
                self.insert_html_element(doc, &tag);
            }
            "plaintext" => {
                self.close_p_if_in_button_scope(doc);
                self.insert_html_element(doc, &tag);
                ctl.set_state(State::Plaintext);
            }
            "button" => {
                if self.has_html_in_scope(doc, "button", Scope::Default) {
                    self.error("nested-button");
                    self.generate_implied_end_tags(doc, None);
                    self.pop_until_html(doc, "button");
                }
                self.reconstruct_active_formatting(doc);
                self.insert_html_element(doc, &tag);
                self.frameset_ok = false;
            }
            "a" => {
                let existing = self.active.iter().rev().find_map(|e| match e {
                    FormattingEntry::Marker => Some(None),
                    FormattingEntry::Element(fe) if fe.tag.name == atoms::A => Some(Some(fe.node)),
                    FormattingEntry::Element(_) => None,
                });
                if let Some(Some(existing)) = existing {
                    self.error("nested-a");
                    self.run_adoption_agency(doc, &atoms::A);
                    self.remove_from_active(existing);
                    self.remove_from_stack(doc, existing);
                }
                self.reconstruct_active_formatting(doc);
                self.insert_formatting_element(doc, tag);
            }
            "b" | "big" | "code" | "em" | "font" | "i" | "s" | "small" | "strike" | "strong"
            | "tt" | "u" => {
                self.reconstruct_active_formatting(doc);
                self.insert_formatting_element(doc, tag);
            }
            "nobr" => {
                self.reconstruct_active_formatting(doc);
                if self.has_html_in_scope(doc, "nobr", Scope::Default) {
                    self.error("nested-nobr");
                    self.run_adoption_agency(doc, &atoms::NOBR);
                    self.reconstruct_active_formatting(doc);
                }
                self.insert_formatting_element(doc, tag);
            }
            "applet" | "marquee" | "object" => {
                self.reconstruct_active_formatting(doc);
                let (_, pushed) = self.insert_html_element(doc, &tag);
                if pushed {
                    self.insert_marker();
                }
                self.frameset_ok = false;
            }
            "table" => {
                if doc.quirks_mode() != QuirksMode::Quirks {
                    self.close_p_if_in_button_scope(doc);
                }
                if !self.can_push() {
                    self.error("nesting-depth-limit-reached");
                    return Step::Done;
                }
                self.insert_html_element(doc, &tag);
                self.frameset_ok = false;
                self.mode = InsertionMode::InTable;
            }
            "area" | "br" | "embed" | "img" | "keygen" | "wbr" => {
                self.reconstruct_active_formatting(doc);
                self.insert_html_leaf(doc, &tag);
                self.acknowledge_self_closing();
                self.frameset_ok = false;
            }
            "input" => {
                if self
                    .context
                    .is_some_and(|c| is_html_named(doc, c, "select"))
                {
                    self.error("input-in-select-fragment");
                    return Step::Done;
                }
                if self.has_html_in_scope(doc, "select", Scope::Default) {
                    self.error("input-in-select");
                    self.pop_until_html(doc, "select");
                }
                self.reconstruct_active_formatting(doc);
                self.insert_html_leaf(doc, &tag);
                self.acknowledge_self_closing();
                if !tag
                    .attr("type")
                    .is_some_and(|v| v.eq_ignore_ascii_case("hidden"))
                {
                    self.frameset_ok = false;
                }
            }
            "param" | "source" | "track" => {
                self.insert_html_leaf(doc, &tag);
                self.acknowledge_self_closing();
            }
            "hr" => {
                self.close_p_if_in_button_scope(doc);
                if self.has_html_in_scope(doc, "select", Scope::Default) {
                    self.generate_implied_end_tags(doc, None);
                    if self.has_html_in_scope(doc, "option", Scope::Default)
                        || self.has_html_in_scope(doc, "optgroup", Scope::Default)
                    {
                        self.error("hr-in-option");
                    }
                }
                self.insert_html_leaf(doc, &tag);
                self.acknowledge_self_closing();
                self.frameset_ok = false;
            }
            "image" => {
                self.error("image-start-tag");
                tag.name = atoms::IMG;
                return Step::Reprocess(Tok::StartTag(tag));
            }
            "textarea" => {
                self.insert_html_element_forced(doc, &tag);
                self.ignore_lf = true;
                Self::switch_tokenizer(ctl, State::Rcdata, &tag.name);
                self.original_mode = self.mode;
                self.frameset_ok = false;
                self.mode = InsertionMode::Text;
            }
            "xmp" => {
                self.close_p_if_in_button_scope(doc);
                self.reconstruct_active_formatting(doc);
                self.frameset_ok = false;
                self.parse_text_element(doc, ctl, &tag, State::Rawtext);
            }
            "iframe" => {
                self.frameset_ok = false;
                self.parse_text_element(doc, ctl, &tag, State::Rawtext);
            }
            "noembed" => self.parse_text_element(doc, ctl, &tag, State::Rawtext),
            "noscript" if self.scripting => {
                self.parse_text_element(doc, ctl, &tag, State::Rawtext);
            }
            "select" => {
                if self
                    .context
                    .is_some_and(|c| is_html_named(doc, c, "select"))
                {
                    self.error("nested-select");
                } else if self.has_html_in_scope(doc, "select", Scope::Default) {
                    self.error("nested-select");
                    self.pop_until_html(doc, "select");
                } else {
                    self.reconstruct_active_formatting(doc);
                    self.insert_html_element(doc, &tag);
                    self.frameset_ok = false;
                }
            }
            "option" => {
                if self.has_html_in_scope(doc, "select", Scope::Default) {
                    self.generate_implied_end_tags(doc, Some("optgroup"));
                    if self.has_html_in_scope(doc, "option", Scope::Default) {
                        self.error("nested-option");
                    }
                } else if self.current_is(doc, "option") {
                    self.pop(doc);
                }
                self.reconstruct_active_formatting(doc);
                self.insert_html_element(doc, &tag);
            }
            "optgroup" => {
                if self.has_html_in_scope(doc, "select", Scope::Default) {
                    self.generate_implied_end_tags(doc, None);
                    if self.has_html_in_scope(doc, "option", Scope::Default)
                        || self.has_html_in_scope(doc, "optgroup", Scope::Default)
                    {
                        self.error("nested-optgroup");
                    }
                } else if self.current_is(doc, "option") {
                    self.pop(doc);
                }
                self.reconstruct_active_formatting(doc);
                self.insert_html_element(doc, &tag);
            }
            "rb" | "rtc" => {
                if self.has_html_in_scope(doc, "ruby", Scope::Default) {
                    self.generate_implied_end_tags(doc, None);
                    if !self.current_is(doc, "ruby") {
                        self.error("misnested-ruby-annotation");
                    }
                }
                self.insert_html_element(doc, &tag);
            }
            "rp" | "rt" => {
                if self.has_html_in_scope(doc, "ruby", Scope::Default) {
                    self.generate_implied_end_tags(doc, Some("rtc"));
                    if !self.current_is_one_of(doc, &["rtc", "ruby"]) {
                        self.error("misnested-ruby-annotation");
                    }
                }
                self.insert_html_element(doc, &tag);
            }
            "math" => {
                self.reconstruct_active_formatting(doc);
                self.insert_foreign_root(doc, &tag, Namespace::MathMl);
            }
            "svg" => {
                self.reconstruct_active_formatting(doc);
                self.insert_foreign_root(doc, &tag, Namespace::Svg);
            }
            "caption" | "col" | "colgroup" | "frame" | "head" | "tbody" | "td" | "tfoot" | "th"
            | "thead" | "tr" => {
                self.error("unexpected-start-tag");
            }
            _ => {
                self.reconstruct_active_formatting(doc);
                self.insert_html_element(doc, &tag);
            }
        }
        Step::Done
    }

    /// "For each attribute on the token, check to see if the attribute is
    /// already present on the [`html`/`body`] element. If it is not, add
    /// the attribute and its corresponding value to that element"
    /// (§13.2.6.4.7).
    ///
    /// A hostile document can repeat such start tags (`<html a0><html a1>…`),
    /// so checking against the element's whole attribute list each time
    /// would be quadratic. The names are kept in an index per element,
    /// which is trusted while the element's attribute count is what this
    /// parser left it at and no script has run since (scripts are the only
    /// other writers during parsing); otherwise it is rebuilt.
    fn merge_attributes(&mut self, doc: &mut Document, el: NodeId, tag: &Tag) {
        if tag.attrs.is_empty() {
            return;
        }
        let Some(len) = doc.element(el).map(|e| e.attrs.len()) else {
            return;
        };
        if self.merge_index.get(&el).is_none_or(|ix| ix.len != len) {
            let names = doc
                .element(el)
                .map(|e| {
                    e.attrs
                        .iter()
                        .map(|a| (a.name.ns.clone(), a.name.local.clone()))
                        .collect()
                })
                .unwrap_or_default();
            self.merge_index.insert(el, MergeIndex { len, names });
        }
        let Some(ix) = self.merge_index.get_mut(&el) else {
            return;
        };
        let new: Vec<Attribute> = plain_attrs(tag)
            .into_iter()
            .filter(|a| ix.names.insert((a.name.ns.clone(), a.name.local.clone())))
            .collect();
        ix.len = len + new.len();
        if !new.is_empty()
            && let Some(e) = doc.element_mut(el)
        {
            e.append_new_attrs(new);
        }
    }

    /// The `math`/`svg` start tag steps: insert a foreign element (the
    /// attribute adjustments happen in element creation) and pop it again if
    /// self-closing.
    fn insert_foreign_root(&mut self, doc: &mut Document, tag: &Tag, ns: Namespace) {
        let (_, pushed) = self.insert_foreign_element(doc, tag, ns, tag.name.clone());
        if tag.self_closing {
            if pushed {
                self.pop(doc);
            }
            self.acknowledge_self_closing();
        }
    }

    /// Insert a formatting element and push it onto the list of active
    /// formatting elements (only if it went onto the stack).
    fn insert_formatting_element(&mut self, doc: &mut Document, tag: Tag) {
        let (el, pushed) = self.insert_html_element(doc, &tag);
        if pushed {
            self.push_active(el, tag);
        }
    }

    /// The loop shared by the "li" and "dd"/"dt" start tags: close an open
    /// list item of one of `names`, stopping at special elements other than
    /// `address`, `div` and `p`.
    fn close_list_item(&mut self, doc: &mut Document, names: &[&str]) {
        for i in (0..self.open.len()).rev() {
            let Some(m) = self.meta(i) else {
                continue;
            };
            let html = m.name.ns == Namespace::Html;
            if html && names.contains(&m.name.local.as_str()) {
                let local = m.name.local.clone();
                self.generate_implied_end_tags(doc, Some(local.as_str()));
                if !self.current_is(doc, local.as_str()) {
                    self.error("unclosed-list-item");
                }
                self.pop_until_html(doc, local.as_str());
                return;
            }
            if m.flags & tags::flag::SPECIAL != 0
                && !(html && matches!(m.name.local.as_str(), "address" | "div" | "p"))
            {
                return;
            }
        }
    }

    fn in_body_end_tag(
        &mut self,
        doc: &mut Document,
        ctl: &mut dyn TokenizerControl,
        tag: Tag,
    ) -> Step {
        match tag.name.as_str() {
            "template" => return self.in_head(doc, ctl, Tok::EndTag(tag)),
            "body" | "html" => {
                if !self.has_html_in_scope(doc, "body", Scope::Default) {
                    self.error("unexpected-end-tag");
                    return Step::Done;
                }
                if self.has_unclosed_body_content(doc) {
                    self.error("end-tag-with-unclosed-elements");
                }
                self.mode = InsertionMode::AfterBody;
                if tag.name == atoms::HTML {
                    return Step::Reprocess(Tok::EndTag(tag));
                }
            }
            "address" | "article" | "aside" | "blockquote" | "button" | "center" | "details"
            | "dialog" | "dir" | "div" | "dl" | "fieldset" | "figcaption" | "figure" | "footer"
            | "header" | "hgroup" | "listing" | "main" | "menu" | "nav" | "ol" | "pre"
            | "search" | "section" | "select" | "summary" | "ul" => {
                self.close_element_in_scope(doc, &tag.name, Scope::Default, true);
            }
            "form" => self.in_body_end_form(doc),
            "p" => {
                if !self.has_html_in_scope(doc, "p", Scope::Button) {
                    self.error("end-tag-p-without-open-p");
                    let p = synthetic_tag(atoms::P);
                    if self.can_push() {
                        self.insert_html_element(doc, &p);
                    } else {
                        self.insert_html_leaf(doc, &p);
                        return Step::Done;
                    }
                }
                self.close_p_element(doc);
            }
            "li" => {
                self.close_element_in_scope(doc, &tag.name, Scope::ListItem, false);
            }
            "dd" | "dt" => {
                self.close_element_in_scope(doc, &tag.name, Scope::Default, false);
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let any_heading = self.has_in_scope(doc, Scope::Default, |_, n| {
                    n.ns == Namespace::Html && HEADINGS.contains(&n.local.as_str())
                });
                if !any_heading {
                    self.error("unexpected-end-tag");
                    return Step::Done;
                }
                self.generate_implied_end_tags(doc, None);
                if !self.current_is(doc, tag.name.as_str()) {
                    self.error("misnested-heading-end-tag");
                }
                self.pop_until_html_one_of(doc, HEADINGS);
            }
            "a" | "b" | "big" | "code" | "em" | "font" | "i" | "nobr" | "s" | "small"
            | "strike" | "strong" | "tt" | "u" => self.run_adoption_agency(doc, &tag.name),
            "applet" | "marquee" | "object" => {
                if self.close_element_in_scope(doc, &tag.name, Scope::Default, true) {
                    self.clear_active_to_last_marker();
                }
            }
            "br" => {
                self.error("end-tag-br");
                self.reconstruct_active_formatting(doc);
                self.insert_html_leaf(doc, &synthetic_tag(atoms::BR));
                self.frameset_ok = false;
            }
            _ => self.any_other_end_tag(doc, &tag.name),
        }
        Step::Done
    }

    /// The common shape of many end tag rules: if the stack has an HTML
    /// element named `name` in `scope`, generate implied end tags (all of
    /// them when `all_implied`, otherwise all except `name`), report a parse
    /// error if the current node is not that element, and pop until it has
    /// been popped. Returns whether the element was in scope.
    fn close_element_in_scope(
        &mut self,
        doc: &mut Document,
        name: &Atom,
        scope: Scope,
        all_implied: bool,
    ) -> bool {
        let local = name.as_str();
        if !self.has_html_in_scope(doc, local, scope) {
            self.error("unexpected-end-tag");
            return false;
        }
        self.generate_implied_end_tags(doc, if all_implied { None } else { Some(local) });
        if !self.current_is(doc, local) {
            self.error("end-tag-with-unclosed-elements");
        }
        self.pop_until_html(doc, local);
        true
    }

    /// The "form" end tag in the "in body" insertion mode.
    fn in_body_end_form(&mut self, doc: &mut Document) {
        if !self.parsing_template_contents(doc) {
            let node = self.form.take();
            let Some(node) = node.filter(|&n| self.has_node_in_scope(doc, n, Scope::Default))
            else {
                self.error("unexpected-end-tag");
                return;
            };
            self.generate_implied_end_tags(doc, None);
            if self.current_node() != Some(node) {
                self.error("end-tag-with-unclosed-elements");
            }
            self.remove_from_stack(doc, node);
        } else {
            if !self.has_html_in_scope(doc, "form", Scope::Default) {
                self.error("unexpected-end-tag");
                return;
            }
            self.generate_implied_end_tags(doc, None);
            if !self.current_is(doc, "form") {
                self.error("end-tag-with-unclosed-elements");
            }
            self.pop_until_html(doc, "form");
        }
    }

    /// "Run the adoption agency algorithm for the token" named `subject`,
    /// including its "act as described in the "any other end tag" entry"
    /// exit.
    fn run_adoption_agency(&mut self, doc: &mut Document, subject: &Atom) {
        if !self.adoption_agency(doc, subject) {
            self.any_other_end_tag(doc, subject);
        }
    }

    /// "Any other end tag" in the "in body" insertion mode.
    pub(super) fn any_other_end_tag(&mut self, doc: &mut Document, name: &Atom) {
        // This runs for every stray end tag, over up to `MAX_TREE_DEPTH`
        // entries, so it scans the compact cached stack keys.
        let found = self
            .any_other_end_tag_target(name)
            .and_then(|i| self.open.get(i).copied());
        let Some(node) = found else {
            self.error("unexpected-end-tag");
            return;
        };
        self.generate_implied_end_tags(doc, Some(name.as_str()));
        if self.current_node() != Some(node) {
            self.error("end-tag-with-unclosed-elements");
        }
        self.pop_until_node(doc, node);
    }
}
