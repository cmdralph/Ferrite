//! Grouping content (HTML §4.4), text-level semantics (§4.5), edits
//! (§4.7), interactive `details`/`dialog` state (§4.11) and the obsolete
//! interfaces of HTML §16.3, which mostly reflect attributes; plus the
//! text helpers several element interfaces share (`a.text`, `title.text`,
//! `script.text`).

use ferrite_dom::{NodeData, NodeId};
use ferrite_script::{CallArgs, InterfaceDef, Realm, Throw, Value};

use super::super::dom_exception::dom_exception;
use super::super::{host, post_insert, webidl, with_doc};
use super::interface;
use super::reflect::{self, read_attr, set_attr, this_element};

/// HTML §16.3 "Requirements for implementations", obsolete `align` on headings, paragraphs and divs.
macro_rules! align_only {
    ($const:ident, $name:literal) => {
        pub(crate) const $const: InterfaceDef = interface(
            $name,
            "HTMLElement",
            &[string!($name, "align", "align")],
            &[],
        );
    };
}

align_only!(HEADING, "HTMLHeadingElement");
align_only!(PARAGRAPH, "HTMLParagraphElement");
align_only!(DIV, "HTMLDivElement");

const HR_I: &str = "HTMLHRElement";

/// HTML §4.4.2 `HTMLHRElement` (members from HTML §16.3).
pub(crate) const HR: InterfaceDef = interface(
    "HTMLHRElement",
    "HTMLElement",
    &[
        string!(HR_I, "align", "align"),
        string!(HR_I, "color", "color"),
        boolean!(HR_I, "noShade", "noshade"),
        string!(HR_I, "size", "size"),
        string!(HR_I, "width", "width"),
    ],
    &[],
);

/// HTML §4.4.3 `HTMLPreElement` (`pre`, `listing`, `xmp`).
pub(crate) const PRE: InterfaceDef = interface(
    "HTMLPreElement",
    "HTMLElement",
    &[long!("HTMLPreElement", "width", "width", 0)],
    &[],
);

/// HTML §4.4.4 `HTMLQuoteElement` (`blockquote`, `q`).
pub(crate) const QUOTE: InterfaceDef = interface(
    "HTMLQuoteElement",
    "HTMLElement",
    &[url!("HTMLQuoteElement", "cite", "cite")],
    &[],
);

const OL_I: &str = "HTMLOListElement";

/// HTML §4.4.5 `HTMLOListElement`.
pub(crate) const OLIST: InterfaceDef = interface(
    "HTMLOListElement",
    "HTMLElement",
    &[
        boolean!(OL_I, "reversed", "reversed"),
        long!(OL_I, "start", "start", 1),
        string!(OL_I, "type", "type"),
        boolean!(OL_I, "compact", "compact"),
    ],
    &[],
);

/// HTML §4.4.6 `HTMLUListElement`.
pub(crate) const ULIST: InterfaceDef = interface(
    "HTMLUListElement",
    "HTMLElement",
    &[
        boolean!("HTMLUListElement", "compact", "compact"),
        string!("HTMLUListElement", "type", "type"),
    ],
    &[],
);

/// HTML §4.4.7 `HTMLMenuElement`.
pub(crate) const MENU: InterfaceDef = interface(
    "HTMLMenuElement",
    "HTMLElement",
    &[boolean!("HTMLMenuElement", "compact", "compact")],
    &[],
);

/// HTML §4.4.8 `HTMLLIElement`.
pub(crate) const LI: InterfaceDef = interface(
    "HTMLLIElement",
    "HTMLElement",
    &[
        long!("HTMLLIElement", "value", "value", 0),
        string!("HTMLLIElement", "type", "type"),
    ],
    &[],
);

/// HTML §4.4.9 `HTMLDListElement`.
pub(crate) const DLIST: InterfaceDef = interface(
    "HTMLDListElement",
    "HTMLElement",
    &[boolean!("HTMLDListElement", "compact", "compact")],
    &[],
);

/// HTML §4.5.26 `HTMLSpanElement`.
pub(crate) const SPAN: InterfaceDef = interface("HTMLSpanElement", "HTMLElement", &[], &[]);

/// HTML §4.5.27 `HTMLBRElement`.
pub(crate) const BR: InterfaceDef = interface(
    "HTMLBRElement",
    "HTMLElement",
    &[string!("HTMLBRElement", "clear", "clear")],
    &[],
);

/// HTML §4.5.14 `HTMLDataElement`.
pub(crate) const DATA: InterfaceDef = interface(
    "HTMLDataElement",
    "HTMLElement",
    &[string!("HTMLDataElement", "value", "value")],
    &[],
);

/// HTML §4.5.15 `HTMLTimeElement`.
pub(crate) const TIME: InterfaceDef = interface(
    "HTMLTimeElement",
    "HTMLElement",
    &[string!("HTMLTimeElement", "dateTime", "datetime")],
    &[],
);

/// HTML §4.7.3 `HTMLModElement` (`ins`, `del`).
pub(crate) const MOD: InterfaceDef = interface(
    "HTMLModElement",
    "HTMLElement",
    &[
        url!("HTMLModElement", "cite", "cite"),
        string!("HTMLModElement", "dateTime", "datetime"),
    ],
    &[],
);

/// HTML §4.11.1 `HTMLDetailsElement`.
pub(crate) const DETAILS: InterfaceDef = interface(
    "HTMLDetailsElement",
    "HTMLElement",
    &[
        string!("HTMLDetailsElement", "name", "name"),
        boolean!("HTMLDetailsElement", "open", "open"),
    ],
    &[],
);

/// HTML §4.11.4 `HTMLDialogElement`: `open` and `returnValue` (showing
/// and closing dialogs is the top layer's, not here).
pub(crate) const DIALOG: InterfaceDef = interface(
    "HTMLDialogElement",
    "HTMLElement",
    &[
        boolean!("HTMLDialogElement", "open", "open"),
        accessor!("returnValue", return_value_get, return_value_set),
    ],
    &[],
);

const MARQUEE_I: &str = "HTMLMarqueeElement";

/// HTML §16.2 `HTMLMarqueeElement`: its attributes (the marquee is not
/// animated, so `start()`/`stop()` are absent).
pub(crate) const MARQUEE: InterfaceDef = interface(
    "HTMLMarqueeElement",
    "HTMLElement",
    &[
        string!(MARQUEE_I, "behavior", "behavior"),
        string!(MARQUEE_I, "bgColor", "bgcolor"),
        string!(MARQUEE_I, "direction", "direction"),
        string!(MARQUEE_I, "height", "height"),
        unsigned_long!(MARQUEE_I, "hspace", "hspace", 0),
        accessor!("loop", marquee_loop_get, marquee_loop_set),
        unsigned_long!(MARQUEE_I, "scrollAmount", "scrollamount", 6),
        unsigned_long!(MARQUEE_I, "scrollDelay", "scrolldelay", 85),
        boolean!(MARQUEE_I, "trueSpeed", "truespeed"),
        unsigned_long!(MARQUEE_I, "vspace", "vspace", 0),
        string!(MARQUEE_I, "width", "width"),
    ],
    &[],
);

/// HTML §16.3 `HTMLFontElement`.
pub(crate) const FONT: InterfaceDef = interface(
    "HTMLFontElement",
    "HTMLElement",
    &[
        string_null_empty!("HTMLFontElement", "color", "color"),
        string!("HTMLFontElement", "face", "face"),
        string!("HTMLFontElement", "size", "size"),
    ],
    &[],
);

/// HTML §16.3 `HTMLDirectoryElement`.
pub(crate) const DIRECTORY: InterfaceDef = interface(
    "HTMLDirectoryElement",
    "HTMLElement",
    &[boolean!("HTMLDirectoryElement", "compact", "compact")],
    &[],
);

/// HTML §16.3 `HTMLFrameSetElement`.
pub(crate) const FRAMESET: InterfaceDef = interface(
    "HTMLFrameSetElement",
    "HTMLElement",
    &[
        string!("HTMLFrameSetElement", "cols", "cols"),
        string!("HTMLFrameSetElement", "rows", "rows"),
    ],
    &[],
);

const FRAME_I: &str = "HTMLFrameElement";

/// HTML §16.3 `HTMLFrameElement` (frames are not loaded: no nested
/// documents).
pub(crate) const FRAME: InterfaceDef = interface(
    "HTMLFrameElement",
    "HTMLElement",
    &[
        string!(FRAME_I, "name", "name"),
        string!(FRAME_I, "scrolling", "scrolling"),
        url!(FRAME_I, "src", "src"),
        string!(FRAME_I, "frameBorder", "frameborder"),
        url!(FRAME_I, "longDesc", "longdesc"),
        boolean!(FRAME_I, "noResize", "noresize"),
        readonly!("contentDocument", null_frame_get),
        readonly!("contentWindow", null_frame_get),
        string_null_empty!(FRAME_I, "marginHeight", "marginheight"),
        string_null_empty!(FRAME_I, "marginWidth", "marginwidth"),
    ],
    &[],
);

const PARAM_I: &str = "HTMLParamElement";

/// HTML §16.3 `HTMLParamElement`.
pub(crate) const PARAM: InterfaceDef = interface(
    "HTMLParamElement",
    "HTMLElement",
    &[
        string!(PARAM_I, "name", "name"),
        string!(PARAM_I, "value", "value"),
        string!(PARAM_I, "type", "type"),
        string!(PARAM_I, "valueType", "valuetype"),
    ],
    &[],
);

/// `contentDocument`/`contentWindow` of navigable containers: Ferrite
/// creates no nested navigables yet, so there is no content to expose.
pub(crate) fn null_frame_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect::this_element(realm, args, "HTMLElement")?;
    Ok(Value::Null)
}

fn return_value_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, "HTMLDialogElement")?;
    let host = host(realm)?;
    let value = host
        .bindings
        .html
        .return_values
        .borrow()
        .get(&element)
        .cloned()
        .unwrap_or_default();
    Ok(value.into())
}

fn return_value_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, "HTMLDialogElement")?;
    let value = webidl::dom_string(realm, args.arg(0))?;
    host(realm)?
        .bindings
        .html
        .return_values
        .borrow_mut()
        .insert(element, value);
    Ok(Value::Undefined)
}

/// HTML §16.2 `marquee.loop`: the parsed integer if it is −1 or positive,
/// else −1.
fn marquee_loop_get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, MARQUEE_I)?;
    let value = read_attr(realm, element, "loop")?;
    let parsed = reflect::long_value(value.as_deref(), -1);
    Ok((if parsed == -1 || parsed > 0 {
        parsed
    } else {
        -1
    })
    .into())
}

/// HTML §16.2 `marquee.loop` setter: IndexSizeError unless −1 or positive.
fn marquee_loop_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, MARQUEE_I)?;
    let value = webidl::long(realm, args.arg(0))?;
    if value != -1 && value <= 0 {
        return Err(dom_exception(
            realm,
            "IndexSizeError",
            "The value provided is not -1 or a positive number.",
        ));
    }
    set_attr(realm, element, "loop", value.to_string())?;
    Ok(Value::Undefined)
}

/// The descendant text content of `this` (DOM `textContent` of an
/// element).
pub(crate) fn descendant_text(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
) -> Result<Value, Throw> {
    let element = this_element(realm, args, iface)?;
    Ok(with_doc(realm, |doc| doc.text_content(element))?.into())
}

/// HTML "child text content": the data of `this`'s Text children.
pub(crate) fn child_text(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
) -> Result<Value, Throw> {
    let element = this_element(realm, args, iface)?;
    Ok(with_doc(realm, |doc| child_text_content(doc, element))?.into())
}

/// HTML "child text content" of `node`.
pub(crate) fn child_text_content(doc: &ferrite_dom::Document, node: NodeId) -> String {
    let mut out = String::new();
    for child in doc.children(node) {
        if let NodeData::Text(t) = &doc.node(child).data {
            out.push_str(t);
        }
    }
    out
}

/// DOM "string replace all" with the converted argument within `this`.
pub(crate) fn replace_all_text(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    iface: &str,
) -> Result<Value, Throw> {
    let element = this_element(realm, args, iface)?;
    let value = webidl::dom_string(realm, args.arg(0))?;
    string_replace_all(realm, element, &value)?;
    Ok(Value::Undefined)
}

/// DOM "string replace all" with `value` within `element`, running the
/// post-insertion steps for the new Text node.
pub(crate) fn string_replace_all(
    realm: &mut dyn Realm,
    element: NodeId,
    value: &str,
) -> Result<(), Throw> {
    let inserted = with_doc(realm, |doc| {
        doc.set_text_content(element, Some(value));
        doc.first_child(element)
    })?;
    if let Some(text) = inserted {
        post_insert(realm, &[text])?;
    }
    Ok(())
}
