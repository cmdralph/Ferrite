//! `HTMLElement` and the HTML element interfaces (HTML §3.2.8, §4) with
//! their reflected content attributes (HTML §2.6.1), plus the minimal
//! `SVGElement` and `MathMLElement` (the `HTMLOrSVGElement` mixin, HTML
//! §3.2.6).
//!
//! Layout:
//! - [`reflect`]: the reflection algorithms of HTML §2.6.1 as reusable
//!   accessors, and the brand check every member performs (`this` must be
//!   an element whose interface inherits the member's interface);
//! - [`element`]: `HTMLElement` itself and `HTMLOrSVGElement`;
//! - [`inner_text`]: `innerText`/`outerText` (HTML §3.2.8.1);
//! - [`hyperlink`]: `a`, `area`, `link`, `base` and
//!   `HTMLHyperlinkElementUtils` (HTML §4.6.4);
//! - [`embedded`]: images (with `new Image()`), media, canvas, iframes,
//!   objects, embeds, maps, sources and tracks;
//! - [`metadata`]: `script`, `style`, `meta`, `title`, `template`, `body`,
//!   `slot` and the other document metadata and scripting elements;
//! - [`table`]: the table element family (HTML §4.9);
//! - [`forms`]: form-associated elements (HTML §4.10) with `new
//!   Option()`, `HTMLFormControlsCollection` and `HTMLOptionsCollection`;
//! - [`text`]: the grouping, text-level, edit and obsolete elements that
//!   only reflect attributes.
//!
//! Every reflected setter goes through the mutation journal
//! (`Document::set_attribute`/`remove_attribute`) and then
//! [`super::attribute_changed`].

/// A read-write IDL attribute reflecting a content attribute with one of
/// the [`reflect`] algorithms: `reflect!(get_fn, set_fn, "Interface",
/// "idlName", "content-attr", extra args…)`.
macro_rules! reflect {
    ($get:path, $set:path, $iface:expr, $name:literal, $attr:literal $(, $extra:expr)*) => {{
        fn get(
            realm: &mut dyn ::ferrite_script::Realm,
            args: &::ferrite_script::CallArgs<'_>,
        ) -> Result<::ferrite_script::Value, ::ferrite_script::Throw> {
            $get(realm, args, $iface, $attr $(, $extra)*)
        }
        fn set(
            realm: &mut dyn ::ferrite_script::Realm,
            args: &::ferrite_script::CallArgs<'_>,
        ) -> Result<::ferrite_script::Value, ::ferrite_script::Throw> {
            $set(realm, args, $iface, $attr $(, $extra)*)
        }
        ::ferrite_script::AttributeDef {
            name: $name,
            get,
            set: Some(set),
        }
    }};
}

/// `DOMString` / `USVString` reflection (HTML §2.6.1).
macro_rules! string {
    ($iface:expr, $name:literal, $attr:literal) => {
        reflect!(
            $crate::script::bindings::html_elements::reflect::get_string,
            $crate::script::bindings::html_elements::reflect::set_string,
            $iface,
            $name,
            $attr
        )
    };
}

/// `[LegacyNullToEmptyString] DOMString` reflection (the legacy colour
/// attributes of `body`, `table`, `td`, `font`).
macro_rules! string_null_empty {
    ($iface:expr, $name:literal, $attr:literal) => {
        reflect!(
            $crate::script::bindings::html_elements::reflect::get_string,
            $crate::script::bindings::html_elements::reflect::set_string_null_empty,
            $iface,
            $name,
            $attr
        )
    };
}

/// `boolean` reflection.
macro_rules! boolean {
    ($iface:expr, $name:literal, $attr:literal) => {
        reflect!(
            $crate::script::bindings::html_elements::reflect::get_bool,
            $crate::script::bindings::html_elements::reflect::set_bool,
            $iface,
            $name,
            $attr
        )
    };
}

/// `USVString` URL reflection.
macro_rules! url {
    ($iface:expr, $name:literal, $attr:literal) => {
        reflect!(
            $crate::script::bindings::html_elements::reflect::get_url,
            $crate::script::bindings::html_elements::reflect::set_string,
            $iface,
            $name,
            $attr
        )
    };
}

/// Enumerated attribute reflection with a [`reflect::Enumerated`] table.
macro_rules! enumerated {
    ($iface:expr, $name:literal, $attr:literal, $table:expr) => {
        reflect!(
            $crate::script::bindings::html_elements::reflect::get_enum,
            $crate::script::bindings::html_elements::reflect::set_enum,
            $iface,
            $name,
            $attr,
            $table
        )
    };
}

/// Nullable enumerated attribute reflection (`crossOrigin`).
macro_rules! nullable_enumerated {
    ($iface:expr, $name:literal, $attr:literal, $table:expr) => {
        reflect!(
            $crate::script::bindings::html_elements::reflect::get_nullable_enum,
            $crate::script::bindings::html_elements::reflect::set_nullable_string,
            $iface,
            $name,
            $attr,
            $table
        )
    };
}

/// `long` reflection with a default.
macro_rules! long {
    ($iface:expr, $name:literal, $attr:literal, $default:expr) => {
        reflect!(
            $crate::script::bindings::html_elements::reflect::get_long,
            $crate::script::bindings::html_elements::reflect::set_long,
            $iface,
            $name,
            $attr,
            $default
        )
    };
}

/// `long` limited to only non-negative numbers.
macro_rules! long_non_negative {
    ($iface:expr, $name:literal, $attr:literal, $default:expr) => {
        reflect!(
            $crate::script::bindings::html_elements::reflect::get_long_non_negative,
            $crate::script::bindings::html_elements::reflect::set_long_non_negative,
            $iface,
            $name,
            $attr,
            $default
        )
    };
}

/// `unsigned long` reflection with a default.
macro_rules! unsigned_long {
    ($iface:expr, $name:literal, $attr:literal, $default:expr) => {
        reflect!(
            $crate::script::bindings::html_elements::reflect::get_unsigned_long,
            $crate::script::bindings::html_elements::reflect::set_unsigned_long,
            $iface,
            $name,
            $attr,
            $default
        )
    };
}

/// `unsigned long` limited to only positive numbers (IndexSizeError on 0).
macro_rules! unsigned_long_positive {
    ($iface:expr, $name:literal, $attr:literal, $default:expr) => {
        reflect!(
            $crate::script::bindings::html_elements::reflect::get_unsigned_long_positive,
            $crate::script::bindings::html_elements::reflect::set_unsigned_long_positive,
            $iface,
            $name,
            $attr,
            $default
        )
    };
}

/// `unsigned long` limited to only positive numbers with fallback.
macro_rules! unsigned_long_fallback {
    ($iface:expr, $name:literal, $attr:literal, $default:expr) => {
        reflect!(
            $crate::script::bindings::html_elements::reflect::get_unsigned_long_positive,
            $crate::script::bindings::html_elements::reflect::set_unsigned_long_fallback,
            $iface,
            $name,
            $attr,
            $default
        )
    };
}

/// `unsigned long` clamped to the range `[min, max]`.
macro_rules! unsigned_long_clamped {
    ($iface:expr, $name:literal, $attr:literal, $default:expr, $min:expr, $max:expr) => {
        reflect!(
            $crate::script::bindings::html_elements::reflect::get_unsigned_long_clamped,
            $crate::script::bindings::html_elements::reflect::set_unsigned_long_clamped,
            $iface,
            $name,
            $attr,
            $default,
            $min,
            $max
        )
    };
}

/// `DOMTokenList` reflection (`[PutForwards=value]`): `supported` is the
/// attribute's supported tokens, if it defines any.
macro_rules! tokens {
    ($iface:expr, $name:literal, $attr:literal, $supported:expr) => {
        reflect!(
            $crate::script::bindings::html_elements::reflect::get_tokens,
            $crate::script::bindings::html_elements::reflect::set_tokens,
            $iface,
            $name,
            $attr,
            $supported
        )
    };
}

/// A read-only IDL attribute backed by `$get`.
macro_rules! readonly {
    ($name:literal, $get:path) => {
        ::ferrite_script::AttributeDef {
            name: $name,
            get: $get,
            set: None,
        }
    };
}

/// A read-write IDL attribute backed by `$get` and `$set`.
macro_rules! accessor {
    ($name:literal, $get:path, $set:path) => {
        ::ferrite_script::AttributeDef {
            name: $name,
            get: $get,
            set: Some($set),
        }
    };
}

/// An operation.
macro_rules! method {
    ($name:literal, $length:expr, $f:path) => {
        ::ferrite_script::MethodDef {
            name: $name,
            length: $length,
            f: $f,
        }
    };
}

pub(crate) mod element;
pub(crate) mod embedded;
pub(crate) mod forms;
pub(crate) mod hyperlink;
pub(crate) mod inner_text;
pub(crate) mod metadata;
pub(crate) mod reflect;
pub(crate) mod table;
pub(crate) mod text;

#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use ferrite_dom::{Atom, NodeId};
use ferrite_script::{
    AttributeDef, ConstantDef, Deferred, InterfaceDef, LegacyHooks, MethodDef, NativeFn, Realm,
    Throw,
};

/// An interface with no constructor, defined as a global property.
pub(crate) const fn interface(
    name: &'static str,
    parent: &'static str,
    attributes: &'static [AttributeDef],
    methods: &'static [MethodDef],
) -> InterfaceDef {
    InterfaceDef {
        name,
        parent: Some(parent),
        constructor: None,
        constructor_length: 0,
        methods,
        attributes,
        constants: &[],
        static_methods: &[],
        global: true,
    }
}

/// [`interface`] with constants.
pub(crate) const fn interface_with_constants(
    name: &'static str,
    parent: &'static str,
    attributes: &'static [AttributeDef],
    methods: &'static [MethodDef],
    constants: &'static [ConstantDef],
) -> InterfaceDef {
    InterfaceDef {
        constants,
        ..interface(name, parent, attributes, methods)
    }
}

/// A legacy factory function (WebIDL §3.7.2: `Image`, `Option`, `Audio`):
/// `name` constructs an element implementing `interface`.
pub(crate) struct Factory {
    pub name: &'static str,
    pub interface: &'static str,
    pub constructor: NativeFn,
    pub length: u32,
}

pub(crate) const fn factory(
    name: &'static str,
    interface: &'static str,
    constructor: NativeFn,
    length: u32,
) -> Factory {
    Factory {
        name,
        interface,
        constructor,
        length,
    }
}

/// The legacy factory functions, defined after [`INTERFACES`].
const FACTORIES: &[Factory] = &[
    embedded::IMAGE_FACTORY,
    embedded::AUDIO_FACTORY,
    forms::OPTION_FACTORY,
];

/// Every element interface, in definition order (parents first).
pub(crate) const INTERFACES: &[InterfaceDef] = &[
    element::HTML_ELEMENT,
    interface("HTMLUnknownElement", "HTMLElement", &[], &[]),
    element::SVG_ELEMENT,
    element::MATHML_ELEMENT,
    // Document metadata, sections, scripting (HTML §4.1–§4.3, §4.12).
    metadata::HTML,
    metadata::HEAD,
    metadata::TITLE,
    hyperlink::BASE,
    hyperlink::LINK,
    metadata::META,
    metadata::STYLE,
    metadata::BODY,
    metadata::SCRIPT,
    metadata::TEMPLATE,
    metadata::SLOT,
    // Grouping, text-level, edits, obsolete (HTML §4.4, §4.5, §4.7, §16).
    text::HEADING,
    text::PARAGRAPH,
    text::HR,
    text::PRE,
    text::QUOTE,
    text::OLIST,
    text::ULIST,
    text::MENU,
    text::LI,
    text::DLIST,
    text::DIV,
    text::SPAN,
    text::BR,
    text::DATA,
    text::TIME,
    text::MOD,
    text::DETAILS,
    text::DIALOG,
    text::MARQUEE,
    text::FONT,
    text::DIRECTORY,
    text::FRAMESET,
    text::FRAME,
    text::PARAM,
    // Links (HTML §4.5.1, §4.8.14).
    hyperlink::ANCHOR,
    hyperlink::AREA,
    // Embedded content (HTML §4.8).
    embedded::PICTURE,
    embedded::SOURCE,
    embedded::IMAGE,
    embedded::IFRAME,
    embedded::EMBED,
    embedded::OBJECT,
    embedded::MEDIA,
    embedded::VIDEO,
    embedded::AUDIO,
    embedded::TRACK,
    embedded::MAP,
    embedded::CANVAS,
    // Tables (HTML §4.9).
    table::TABLE,
    table::CAPTION,
    table::COL,
    table::SECTION,
    table::ROW,
    table::CELL,
    // Forms (HTML §4.10).
    forms::FORM,
    forms::LABEL,
    forms::INPUT,
    forms::BUTTON,
    forms::SELECT,
    forms::DATALIST,
    forms::OPTGROUP,
    forms::OPTION,
    forms::TEXTAREA,
    forms::OUTPUT,
    forms::PROGRESS,
    forms::METER,
    forms::FIELDSET,
    forms::LEGEND,
    // Legacy factory functions (WebIDL §3.7.2).
];

/// The interface of an HTML element with local name `local`: HTML §3.2.2
/// "element interface" — the obsolete elements of HTML §16 first, then
/// the "DOM interface" each element's definition in HTML §4 gives, then
/// `HTMLElement` for valid custom element names and `HTMLUnknownElement`
/// for everything else.
pub(crate) fn interface_name(local: &Atom) -> &'static str {
    match local.as_str() {
        // Step 1: obsolete elements without an interface.
        "applet" | "bgsound" | "blink" | "isindex" | "keygen" | "multicol" | "nextid"
        | "spacer" => "HTMLUnknownElement",
        // Step 2: obsolete elements that are plain `HTMLElement`s.
        "acronym" | "basefont" | "big" | "center" | "nobr" | "noembed" | "noframes"
        | "plaintext" | "rb" | "rtc" | "strike" | "tt" => "HTMLElement",
        // Step 3.
        "listing" | "xmp" | "pre" => "HTMLPreElement",
        // Step 4: the interfaces HTML §4 and §16 define.
        "abbr" | "address" | "article" | "aside" | "b" | "bdi" | "bdo" | "cite" | "code" | "dd"
        | "dfn" | "dt" | "em" | "figcaption" | "figure" | "footer" | "header" | "hgroup" | "i"
        | "kbd" | "main" | "mark" | "nav" | "noscript" | "rp" | "rt" | "ruby" | "s" | "samp"
        | "search" | "section" | "small" | "strong" | "sub" | "summary" | "sup" | "u" | "var"
        | "wbr" => "HTMLElement",
        "a" => "HTMLAnchorElement",
        "area" => "HTMLAreaElement",
        "audio" => "HTMLAudioElement",
        "base" => "HTMLBaseElement",
        "blockquote" | "q" => "HTMLQuoteElement",
        "body" => "HTMLBodyElement",
        "br" => "HTMLBRElement",
        "button" => "HTMLButtonElement",
        "canvas" => "HTMLCanvasElement",
        "caption" => "HTMLTableCaptionElement",
        "col" | "colgroup" => "HTMLTableColElement",
        "data" => "HTMLDataElement",
        "datalist" => "HTMLDataListElement",
        "del" | "ins" => "HTMLModElement",
        "details" => "HTMLDetailsElement",
        "dialog" => "HTMLDialogElement",
        "dir" => "HTMLDirectoryElement",
        "div" => "HTMLDivElement",
        "dl" => "HTMLDListElement",
        "embed" => "HTMLEmbedElement",
        "fieldset" => "HTMLFieldSetElement",
        "font" => "HTMLFontElement",
        "form" => "HTMLFormElement",
        "frame" => "HTMLFrameElement",
        "frameset" => "HTMLFrameSetElement",
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => "HTMLHeadingElement",
        "head" => "HTMLHeadElement",
        "hr" => "HTMLHRElement",
        "html" => "HTMLHtmlElement",
        "iframe" => "HTMLIFrameElement",
        "img" => "HTMLImageElement",
        "input" => "HTMLInputElement",
        "label" => "HTMLLabelElement",
        "legend" => "HTMLLegendElement",
        "li" => "HTMLLIElement",
        "link" => "HTMLLinkElement",
        "map" => "HTMLMapElement",
        "marquee" => "HTMLMarqueeElement",
        "menu" => "HTMLMenuElement",
        "meta" => "HTMLMetaElement",
        "meter" => "HTMLMeterElement",
        "object" => "HTMLObjectElement",
        "ol" => "HTMLOListElement",
        "optgroup" => "HTMLOptGroupElement",
        "option" => "HTMLOptionElement",
        "output" => "HTMLOutputElement",
        "p" => "HTMLParagraphElement",
        "param" => "HTMLParamElement",
        "picture" => "HTMLPictureElement",
        "progress" => "HTMLProgressElement",
        "script" => "HTMLScriptElement",
        "select" => "HTMLSelectElement",
        "slot" => "HTMLSlotElement",
        "source" => "HTMLSourceElement",
        "span" => "HTMLSpanElement",
        "style" => "HTMLStyleElement",
        "table" => "HTMLTableElement",
        "tbody" | "thead" | "tfoot" => "HTMLTableSectionElement",
        "td" | "th" => "HTMLTableCellElement",
        "template" => "HTMLTemplateElement",
        "textarea" => "HTMLTextAreaElement",
        "time" => "HTMLTimeElement",
        "title" => "HTMLTitleElement",
        "tr" => "HTMLTableRowElement",
        "track" => "HTMLTrackElement",
        "ul" => "HTMLUListElement",
        "video" => "HTMLVideoElement",
        // Steps 6 and 7.
        name if is_valid_custom_element_name(name) => "HTMLElement",
        _ => "HTMLUnknownElement",
    }
}

/// HTML §4.13.2 "valid custom element name": a `PotentialCustomElementName`
/// that is not one of the reserved hyphenated names SVG and MathML use.
pub(crate) fn is_valid_custom_element_name(name: &str) -> bool {
    const RESERVED: &[&str] = &[
        "annotation-xml",
        "color-profile",
        "font-face",
        "font-face-src",
        "font-face-uri",
        "font-face-format",
        "font-face-name",
        "missing-glyph",
    ];
    let mut chars = name.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_lowercase()) {
        return false;
    }
    let mut hyphen = false;
    for c in chars {
        if c == '-' {
            hyphen = true;
        }
        let pcen = matches!(c,
            '-' | '.' | '0'..='9' | '_' | 'a'..='z' | '\u{B7}'
            | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{37D}'
            | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}' | '\u{203F}'..='\u{2040}'
            | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
            | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}');
        if !pcen {
            return false;
        }
    }
    hyphen && !RESERVED.contains(&name)
}

/// The parent of interface `name` among [`INTERFACES`] (`None` past
/// `HTMLElement`).
fn parent_interface(name: &str) -> Option<&'static str> {
    INTERFACES
        .iter()
        .find(|def| def.name == name)
        .and_then(|def| def.parent)
}

/// Whether interface `derived` is `base` or inherits from it.
pub(crate) fn inherits(derived: &'static str, base: &str) -> bool {
    let mut current = Some(derived);
    // The element interfaces are at most four levels deep.
    for _ in 0..8 {
        match current {
            Some(name) if name == base => return true,
            Some(name) => current = parent_interface(name),
            None => return false,
        }
    }
    false
}

pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    for def in INTERFACES {
        realm.define_interface(def)?;
    }
    for f in FACTORIES {
        realm.define_legacy_factory(f.name, f.interface, f.constructor, f.length)?;
    }
    element::install(realm)?;
    hyperlink::install(realm)?;
    forms::install(realm)?;
    Ok(())
}

/// A pending `HTMLImageElement.decode()` (HTML §4.8.4.1): settled by
/// [`settle_image_decodes`] once the image is available or broken.
pub(crate) struct PendingDecode {
    pub image: NodeId,
    /// The image's current URL when `decode()` was called: a change of
    /// source rejects the promise.
    pub url: Option<String>,
    pub deferred: Deferred,
}

/// This area's per-realm state ([`super::State`]). Every map is keyed by
/// node, so it grows at most with the document, never per call.
#[derive(Default)]
pub(crate) struct HtmlState {
    /// HTML §4.10.5.4 / §4.10.11: the value of `input`/`textarea` elements
    /// whose dirty value flag is set (their value no longer follows the
    /// `value` attribute or the text content). Interim model until
    /// Milestone 5 (forms) gives controls real editable values: script-set
    /// values live here and are not yet rendered.
    pub values: RefCell<HashMap<NodeId, String>>,
    /// HTML §4.10.5 the inputs whose dirty checkedness flag is set, with
    /// whether they had the `checked` attribute when their checkedness
    /// was last expressed in the `CHECKED` state bit (the checkedness
    /// itself is the attribute and the bit: [`forms::controls`]).
    pub dirty_checkedness: RefCell<HashMap<NodeId, bool>>,
    /// The checked radio buttons by name ([`forms::controls::CheckedRadios`]).
    pub checked_radios: RefCell<forms::controls::CheckedRadios>,
    /// HTML §4.10.10 selectedness of options that script changed:
    /// `(selectedness, dirtiness)`. Options without an entry follow their
    /// `selected` attribute.
    pub selectedness: RefCell<HashMap<NodeId, (bool, bool)>>,
    /// Selects whose selection script cleared (`selectedIndex = -1`), with
    /// a fingerprint of their list of options at the time: until the list
    /// changes, no option is selected by default.
    pub no_selection: RefCell<HashMap<NodeId, u64>>,
    /// Each select's computed selection, memoized with the document
    /// generation and the [`Self::selection_version`] it was computed at.
    pub selections: RefCell<HashMap<NodeId, forms::select::MemoizedSelection>>,
    /// Changes whenever `selectedness` or `no_selection` changes.
    pub selection_version: Cell<u64>,
    /// HTML §4.10.12 the default value override of `output` elements.
    pub output_overrides: RefCell<HashMap<NodeId, String>>,
    /// The [[CryptographicNonce]] slot of elements whose `nonce` was set
    /// (by script, or by a change of the content attribute).
    pub nonces: RefCell<HashMap<NodeId, String>>,
    /// HTML §4.11.4 `dialog.returnValue`.
    pub return_values: RefCell<HashMap<NodeId, String>>,
    /// Form controls and named properties by form, memoized per document
    /// generation (the named property getter of `HTMLFormElement` runs on
    /// every property access).
    pub form_controls: RefCell<HashMap<NodeId, (u64, Rc<forms::FormIndex>)>>,
    /// `decode()` promises waiting for their image.
    pub decodes: RefCell<Vec<PendingDecode>>,
}

/// The indexed/named property hooks of an HTML element whose interface is
/// a legacy platform object (`HTMLFormElement`, `HTMLSelectElement`).
pub(crate) fn legacy_hooks(local: &Atom) -> Option<&'static LegacyHooks> {
    match local.as_str() {
        "form" => Some(&forms::FORM_HOOKS),
        "select" => Some(&forms::SELECT_HOOKS),
        _ => None,
    }
}

/// Queue the `load` and `error` events of `<img>` elements whose requests
/// finished, then settle the `HTMLImageElement.decode()` promises whose
/// image became available (resolve) or broken, or whose source changed
/// (reject with an `EncodingError`). The engine calls this after image
/// loads finish. Returns whether any promise was settled (its reactions
/// are queued).
pub(crate) fn settle_image_decodes(realm: &mut dyn Realm) -> Result<bool, Throw> {
    embedded::queue_image_events(realm)?;
    embedded::settle_decodes(realm)
}

/// HTML attribute change steps this area owns, for content attributes
/// changed by any binding (`setAttribute`, `removeAttribute`, reflection):
/// keeps an input's dirty checkedness and an option's dirty selectedness
/// visible to selectors after the `checked`/`selected` attribute changes.
pub(crate) fn attribute_changed(
    realm: &mut dyn Realm,
    element: NodeId,
    local: &Atom,
) -> Result<(), Throw> {
    forms::attribute_changed(realm, element, local)
}

/// The insertion steps this area owns, for nodes a binding just inserted
/// (see [`super::post_insert`]): an option inserted with its selectedness
/// set deselects the other options of a single select. Radio button
/// groups are settled when the page applies the insertion
/// ([`forms::controls::radios_connected`]).
pub(crate) fn inserted(realm: &mut dyn Realm, nodes: &[NodeId]) -> Result<(), Throw> {
    forms::select::options_inserted(realm, nodes)
}
