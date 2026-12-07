//! Focus (HTML §6.6): the document's focused area, the focusing and
//! unfocusing steps with their focus events (UI Events §5.2: `blur`,
//! `focusout`, `focus`, `focusin`, in that order), the focus fixup rule,
//! and the element states `:focus`, `:focus-within` and `:focus-visible`
//! match on (Selectors 4 §9.2–§9.4), set with
//! [`crate::page::Page::move_state`] so styles invalidate.
//!
//! Model: one top-level document per realm, so the focus chain of an
//! element is the element and the document's viewport; moving the focus
//! between two elements fires `blur`/`focusout` at the old one and
//! `focus`/`focusin` at the new one, and focusing or blurring the viewport
//! fires nothing at the `Window` (it is in both chains). The window is
//! assumed to have system focus (the engine gets no window activation
//! messages), so `document.hasFocus()` is true for the page's document.
//!
//! Approximations: sequential (Tab) navigation and `autofocus` arrive in
//! Milestone 5; `focus()` does not scroll the element into view (the root
//! scroll position belongs to the engine; reported to
//! `ferrite://compat`); `contenteditable` hosts are not focusable yet.

use ferrite_dom::events::EventTarget;
use ferrite_dom::{Atom, Document, ElementState, Namespace, NodeData, NodeId, atoms};
use ferrite_gfx::compat::{CompatArea, report};
use ferrite_script::{CallArgs, Realm, Throw, Value};

use super::super::events::{EventInit, Flags};
use super::super::{host, webidl, with_doc, with_page, wrap};
use super::{InteractionState, fire_event, is_disabled_form_control, this_element};
use crate::page::Page;
use crate::script::ScriptHost;

/// Nested runs of the focus update steps (listeners that move the focus
/// from their focus or blur events) beyond which the focus stays put.
const MAX_FOCUS_DEPTH: u32 = 32;

/// HTML "rules for parsing integers" (§2.3.4.1): whether `value` is a
/// valid `tabindex` (an integer, possibly signed, after leading ASCII
/// whitespace; trailing garbage is ignored).
fn parses_as_integer(value: &str) -> bool {
    let rest = value.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let rest = rest
        .strip_prefix('-')
        .or_else(|| rest.strip_prefix('+'))
        .unwrap_or(rest);
    rest.starts_with(|c: char| c.is_ascii_digit())
}

/// Whether `node` is inside an `inert` subtree (HTML §6.3 "inert
/// subtrees": the `inert` attribute).
fn is_inert(doc: &Document, node: NodeId) -> bool {
    let inert = Atom::from("inert");
    doc.ancestors(node).any(|n| {
        doc.element(n)
            .is_some_and(|e| e.name.ns == Namespace::Html && e.has_attr(&inert))
    })
}

/// Whether `node` is an element that is a focusable area (HTML §6.6.2 "data
/// model", the table of focusable areas), apart from the requirement that
/// it be rendered ([`is_rendered`]): a hyperlink, a form control that is
/// not disabled, a `summary` that is its `details` element's summary,
/// media with controls, or any element with a valid `tabindex`; never
/// inside an `inert` subtree.
pub(crate) fn is_focusable(doc: &Document, node: NodeId) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    let has_tabindex = el.get_attr(&atoms::TABINDEX).is_some_and(parses_as_integer);
    let focusable = match el.name.ns {
        Namespace::Html => {
            let local = el.local_name();
            if is_disabled_form_control(doc, node) {
                false
            } else if local == &atoms::A || local == &atoms::AREA {
                el.has_attr(&atoms::HREF) || has_tabindex
            } else if local == &atoms::BUTTON
                || local == &atoms::SELECT
                || local == &atoms::TEXTAREA
            {
                true
            } else if local == &atoms::INPUT {
                !el.get_attr(&atoms::TYPE)
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("hidden"))
            } else if local == &atoms::SUMMARY {
                has_tabindex || is_summary_for_details(doc, node)
            } else if local == &atoms::AUDIO || local == &atoms::VIDEO {
                has_tabindex || el.has_attr(&Atom::from("controls"))
            } else {
                has_tabindex
            }
        }
        Namespace::Svg if el.local_name() == &atoms::A => {
            has_tabindex
                || el.has_attr(&atoms::HREF)
                || el.get_attr_ns(&Namespace::XLink, &atoms::HREF).is_some()
        }
        _ => has_tabindex,
    };
    focusable && !is_inert(doc, node)
}

/// HTML §4.11.2: a `summary` element is "the summary for its parent
/// details" when it is the first `summary` child of a `details` element.
fn is_summary_for_details(doc: &Document, node: NodeId) -> bool {
    let Some(parent) = doc.parent(node) else {
        return false;
    };
    doc.is_html_element(parent, &atoms::DETAILS)
        && doc
            .element_children(parent)
            .find(|&c| doc.is_html_element(c, &atoms::SUMMARY))
            == Some(node)
}

/// HTML "being rendered": the element has a box (computed style that is
/// not `display: none` or `display: contents`; descendants of `display:
/// none` have no computed style). The caller restyles first.
fn is_rendered(page: &Page, node: NodeId) -> bool {
    use ferrite_css::values::Display;
    page.styles()
        .get(node)
        .is_some_and(|s| !matches!(s.box_.display, Display::None | Display::Contents))
}

/// A text entry control (`textarea`, or an `input` whose type takes
/// typed text): focusing one always matches `:focus-visible` (Selectors 4
/// §9.4 suggested heuristics).
fn is_text_entry(doc: &Document, node: NodeId) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    if el.name.ns != Namespace::Html {
        return false;
    }
    if el.local_name() == &atoms::TEXTAREA {
        return true;
    }
    if el.local_name() != &atoms::INPUT {
        return false;
    }
    let ty = el
        .get_attr(&atoms::TYPE)
        .map(|t| t.trim().to_ascii_lowercase())
        .unwrap_or_default();
    // HTML §4.10.5: a missing or invalid type is the Text state.
    !matches!(
        ty.as_str(),
        "hidden"
            | "checkbox"
            | "radio"
            | "file"
            | "submit"
            | "image"
            | "reset"
            | "button"
            | "color"
            | "range"
    )
}

/// The document's focused element after the focus fixup rule (HTML §6.6.4:
/// when the focused area stops being a focusable area or leaves the
/// document, the viewport becomes the focused area; no events fire).
pub(crate) fn focused(host: &ScriptHost) -> Option<NodeId> {
    fixup(host);
    host.bindings.interaction.focused.get()
}

/// Apply the focus fixup rule ([`focused`]). Rendering is not checked
/// here (it needs a restyle); the engine runs this after every script
/// turn so `:focus-within` never lingers on ancestors of a removed
/// element.
pub(crate) fn fixup(host: &ScriptHost) {
    let state = &host.bindings.interaction;
    let Some(node) = state.focused.get() else {
        return;
    };
    let Some(mut page) = host.page().try_borrow_mut() else {
        return;
    };
    if page.doc.is_connected(node) && is_focusable(&page.doc, node) {
        return;
    }
    set_focused_area(&mut page, state, None, false);
}

/// Designate `new` as the focused area (`None`: the viewport) and move the
/// `:focus`, `:focus-within` and `:focus-visible` states to it.
fn set_focused_area(page: &mut Page, state: &InteractionState, new: Option<NodeId>, visible: bool) {
    let old = state.focused.replace(new);
    let old_visible = state.focus_visible.replace(new.is_some() && visible);
    let old_chain = state.focus_chain.take();
    let new_chain = page.element_chain(new);
    page.move_state(&old_chain, &new_chain, ElementState::FOCUS_WITHIN);
    let old_list: Vec<NodeId> = old.into_iter().collect();
    let new_list: Vec<NodeId> = new.into_iter().collect();
    page.move_state(&old_list, &new_list, ElementState::FOCUS);
    let old_visible_list = if old_visible { &old_list[..] } else { &[] };
    let new_visible_list = if visible { &new_list[..] } else { &[] };
    page.move_state(
        old_visible_list,
        new_visible_list,
        ElementState::FOCUS_VISIBLE,
    );
    *state.focus_chain.borrow_mut() = new_chain;
}

/// UI Events §5.2 focus event flags: `focus`/`blur` do not bubble,
/// `focusin`/`focusout` do; none is cancelable; all are composed.
fn focus_flags(bubbles: bool) -> Flags {
    Flags {
        bubbles,
        cancelable: false,
        composed: true,
    }
}

/// HTML §6.6.4 "focusing steps" for `target` (`None`: the viewport)
/// followed by the "focus update steps": `blur` and `focusout` at the old
/// focused element (related target: the new one), then `focus` and
/// `focusin` at the new one (related target: the old one). The old element
/// loses the focus before its blur listeners run; if a listener moves the
/// focus elsewhere, or the target stops being focusable meanwhile, the
/// rest is abandoned. `visible`: indicate the focus (`:focus-visible`).
pub(crate) fn focusing_steps(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    target: Option<NodeId>,
    visible: bool,
) {
    let state = &host.bindings.interaction;
    if state.focus_depth.get() >= MAX_FOCUS_DEPTH {
        return;
    }
    fixup(host);
    let old = state.focused.get();
    if old == target {
        // Step 2: already the focused area.
        return;
    }
    state.focus_depth.set(state.focus_depth.get() + 1);
    focus_update_steps(realm, host, old, target, visible);
    state
        .focus_depth
        .set(state.focus_depth.get().saturating_sub(1));
}

fn focus_update_steps(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    old: Option<NodeId>,
    new: Option<NodeId>,
    visible: bool,
) {
    let state = &host.bindings.interaction;
    if let Some(old) = old {
        match host.page().try_borrow_mut() {
            Some(mut page) => set_focused_area(&mut page, state, None, false),
            None => return,
        }
        let target = EventTarget::Node(old);
        let related = EventInit::FocusEvent(new);
        fire_event(realm, host, target, "blur", focus_flags(false), related);
        fire_event(
            realm,
            host,
            target,
            "focusout",
            focus_flags(true),
            EventInit::FocusEvent(new),
        );
        if state.focused.get().is_some() {
            // A listener moved the focus.
            return;
        }
    }
    let Some(new) = new else {
        return;
    };
    {
        let Some(mut page) = host.page().try_borrow_mut() else {
            return;
        };
        if !(page.doc.is_connected(new) && is_focusable(&page.doc, new)) {
            return;
        }
        set_focused_area(&mut page, state, Some(new), visible);
    }
    let target = EventTarget::Node(new);
    fire_event(
        realm,
        host,
        target,
        "focus",
        focus_flags(false),
        EventInit::FocusEvent(old),
    );
    if state.focused.get() != Some(new) {
        return;
    }
    fire_event(
        realm,
        host,
        target,
        "focusin",
        focus_flags(true),
        EventInit::FocusEvent(old),
    );
}

/// The `:focus-visible` heuristic for focus moved by script (Selectors 4
/// §9.4): text entry controls always; otherwise unless the user last
/// interacted with a pointing device.
fn script_focus_visible(page: &Page, state: &InteractionState, node: NodeId) -> bool {
    is_text_entry(&page.doc, node) || !state.pointer_modality.get()
}

/// Indicate (or stop indicating) the focus of the focused element.
fn set_focus_visible(page: &mut Page, state: &InteractionState, visible: bool) {
    let Some(node) = state.focused.get() else {
        return;
    };
    if state.focus_visible.replace(visible) == visible {
        return;
    }
    let (old, new): (&[NodeId], &[NodeId]) = if visible {
        (&[], &[node])
    } else {
        (&[node], &[])
    };
    page.move_state(old, new, ElementState::FOCUS_VISIBLE);
}

/// The engine's pointer focus (HTML §6.6.4: activating a click focusable
/// area runs the focusing steps for it): on `mousedown` (not canceled),
/// focus the first focusable inclusive ancestor of the element under the
/// pointer, or the viewport when there is none.
pub(crate) fn focus_for_pointer(realm: &mut dyn Realm, host: &ScriptHost, hit: Option<NodeId>) {
    let state = &host.bindings.interaction;
    state.pointer_modality.set(true);
    let target = {
        let Some(page) = host.page().try_borrow() else {
            return;
        };
        let doc = &page.doc;
        let chain = page.element_chain(hit.filter(|&n| doc.is_connected(n)));
        chain
            .into_iter()
            .find(|&n| is_focusable(doc, n))
            .map(|n| (n, is_text_entry(doc, n)))
    };
    match target {
        Some((node, visible)) => focusing_steps(realm, host, Some(node), visible),
        None => focusing_steps(realm, host, None, false),
    }
}

/// `HTMLOrSVGElement.focus(options)` (HTML §6.6.6 "focus management
/// APIs").
pub(crate) fn focus(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    // FocusOptions, members in lexicographic order (WebIDL §3.2.17).
    let options = args.arg(0).clone();
    let focus_visible = match webidl::dictionary_member(realm, &options, "focusVisible")? {
        Value::Undefined => None,
        v => Some(webidl::boolean(&v)),
    };
    let prevent_scroll = webidl::boolean(&webidl::dictionary_member(
        realm,
        &options,
        "preventScroll",
    )?);
    let host = host(realm)?;
    let state = &host.bindings.interaction;
    // Step 1: "locked for focus".
    if !state.locked_for_focus.borrow_mut().insert(node) {
        return Ok(Value::Undefined);
    }
    let candidate = with_page(realm, |page| {
        // Focusability depends on rendering: bring styles up to date.
        page.update_style();
        let ok =
            page.doc.is_connected(node) && is_focusable(&page.doc, node) && is_rendered(page, node);
        ok.then(|| focus_visible.unwrap_or_else(|| script_focus_visible(page, state, node)))
    });
    let result = match candidate {
        Ok(Some(visible)) => {
            // Step 2.
            focusing_steps(realm, &host, Some(node), visible);
            // Step 3: indicate the focus as asked when it was already
            // here.
            if state.focused.get() == Some(node)
                && let Some(v) = focus_visible
                && let Some(mut page) = host.page().try_borrow_mut()
            {
                set_focus_visible(&mut page, state, v);
            }
            // Step 4.
            if !prevent_scroll && state.focused.get() == Some(node) {
                report(
                    CompatArea::Script,
                    "focus() does not scroll the element into view",
                    "",
                );
            }
            Ok(Value::Undefined)
        }
        Ok(None) => Ok(Value::Undefined),
        Err(thrown) => Err(thrown),
    };
    state.locked_for_focus.borrow_mut().remove(&node);
    result
}

/// `HTMLOrSVGElement.blur()` (HTML §6.6.6): the unfocusing steps, which
/// move the focus to the viewport when this element has it.
pub(crate) fn blur(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let node = this_element(realm, args)?;
    let host = host(realm)?;
    if focused(&host) == Some(node) {
        focusing_steps(realm, &host, None, false);
    }
    Ok(Value::Undefined)
}

/// `this` as a `Document` node: TypeError "Illegal invocation" otherwise.
fn this_document(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<NodeId, Throw> {
    let node = wrap::this_node(realm, args)?;
    let is_document = with_doc(realm, |doc| {
        doc.get(node)
            .is_some_and(|n| matches!(n.data, NodeData::Document))
    })?;
    if is_document {
        Ok(node)
    } else {
        Err(realm.new_error(ferrite_script::ErrorKind::TypeError, "Illegal invocation"))
    }
}

/// The body element of the document node `document` (HTML §3.1.3: the
/// first `body` or `frameset` child of its document element).
fn body_of(doc: &Document, document: NodeId) -> Option<NodeId> {
    let html = doc.element_children(document).next()?;
    doc.element_children(html)
        .find(|&c| doc.is_html_element(c, &atoms::BODY) || doc.is_html_element(c, &atoms::FRAMESET))
}

/// `DocumentOrShadowRoot.activeElement` (HTML §6.6.6): the focused
/// element, else the body element, else the document element, else null.
/// Documents created by script have no focused area of their own.
pub(crate) fn active_element(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    let host = host(realm)?;
    let focused = focused(&host);
    let candidate = with_doc(realm, |doc| {
        if let Some(f) = focused
            && document == doc.root()
        {
            return Some(f);
        }
        body_of(doc, document).or_else(|| doc.element_children(document).next())
    })?;
    wrap::node_value(realm, candidate)
}

/// `Document.hasFocus()` (HTML §6.6.6 "has focus steps"): true for the
/// page's document (its window is assumed to have system focus), false for
/// documents created by script (they have no navigable).
pub(crate) fn has_focus(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let document = this_document(realm, args)?;
    let is_page = with_doc(realm, |doc| document == doc.root())?;
    Ok(Value::Bool(is_page))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(html: &str) -> Document {
        ferrite_html::parse_document(html, &ferrite_html::ParseOptions::default())
    }

    fn by_id(doc: &Document, id: &str) -> NodeId {
        doc.get_element_by_id(doc.root(), id)
            .unwrap_or_else(|| panic!("no #{id}"))
    }

    #[test]
    fn tabindex_values_parse_as_integers() {
        assert!(parses_as_integer("0"));
        assert!(parses_as_integer(" -1"));
        assert!(parses_as_integer("+3x"));
        assert!(!parses_as_integer(""));
        assert!(!parses_as_integer("x1"));
        assert!(!parses_as_integer("-"));
        assert!(!parses_as_integer("\u{a0}1"));
    }

    #[test]
    fn focusable_areas() {
        let d = doc("<a id=link href=x>l</a><a id=anchor>a</a>\
             <button id=b></button><button id=bd disabled></button>\
             <input id=text><input id=hidden type=HIDDEN>\
             <div id=div></div><div id=tab tabindex=-1></div><div id=badtab tabindex=x></div>\
             <details><summary id=sum>s</summary><summary id=sum2>t</summary></details>\
             <video id=v controls></video><video id=v2></video>\
             <div inert><button id=inert_b></button></div>\
             <svg><a id=svga href=x></a><rect id=rect tabindex=0></rect><circle id=c></circle></svg>");
        for id in ["link", "b", "text", "tab", "sum", "v", "svga", "rect"] {
            assert!(is_focusable(&d, by_id(&d, id)), "{id}");
        }
        for id in [
            "anchor", "bd", "hidden", "div", "badtab", "sum2", "v2", "inert_b", "c",
        ] {
            assert!(!is_focusable(&d, by_id(&d, id)), "{id}");
        }
    }

    #[test]
    fn text_entry_controls() {
        let d = doc(
            "<input id=a><input id=b type=Email><input id=c type=checkbox>\
             <textarea id=d></textarea><input id=e type=bogus><button id=f></button>",
        );
        assert!(is_text_entry(&d, by_id(&d, "a")));
        assert!(is_text_entry(&d, by_id(&d, "b")));
        assert!(!is_text_entry(&d, by_id(&d, "c")));
        assert!(is_text_entry(&d, by_id(&d, "d")));
        assert!(is_text_entry(&d, by_id(&d, "e")));
        assert!(!is_text_entry(&d, by_id(&d, "f")));
    }
}
