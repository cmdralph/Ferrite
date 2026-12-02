//! Element categories used by tree construction (WHATWG HTML §13.2.4.2,
//! §13.2.6.3, §13.2.6.5).
//!
//! All predicates take a [`QualName`]: unless a rule names another namespace,
//! an element named in the parsing rules is an element in the HTML namespace.

use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::LazyLock;

use ferrite_dom::{Atom, Namespace, QualName};

/// Category bits of an element name (see [`flags`]); computed once per
/// name from lookup tables indexed by static atom, instead of matching
/// strings, because the stack scans of tree construction ask these
/// questions for every open element.
pub(crate) mod flag {
    /// §13.2.4.2 "Special".
    pub const SPECIAL: u16 = 1 << 0;
    /// Ends every "has an element in (list item / button) scope" search.
    pub const SCOPE: u16 = 1 << 1;
    /// Additionally ends "in list item scope" (HTML `ol`, `ul`).
    pub const LIST_ITEM_SCOPE: u16 = 1 << 2;
    /// Additionally ends "in button scope" (HTML `button`).
    pub const BUTTON_SCOPE: u16 = 1 << 3;
    /// Ends "in table scope" (HTML `html`, `table`, `template`).
    pub const TABLE_SCOPE: u16 = 1 << 4;
    /// Popped by "generate implied end tags" (§13.2.6.3).
    pub const IMPLIED_END: u16 = 1 << 5;
    /// Popped by "generate all implied end tags thoroughly" (§13.2.6.3).
    pub const IMPLIED_END_THOROUGH: u16 = 1 << 6;
    /// May remain open at the end of the body (§13.2.6.4.7).
    pub const MAY_REMAIN_OPEN: u16 = 1 << 7;
    /// A MathML text integration point (§13.2.6).
    pub const MATHML_TEXT_IP: u16 = 1 << 8;
    /// Named in "reset the insertion mode appropriately" (§13.2.4.1).
    pub const RESETS_MODE: u16 = 1 << 9;
}

const HTML_SPECIAL: &[&str] = &[
    "address",
    "applet",
    "area",
    "article",
    "aside",
    "base",
    "basefont",
    "bgsound",
    "blockquote",
    "body",
    "br",
    "button",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dir",
    "div",
    "dl",
    "dt",
    "embed",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "iframe",
    "img",
    "input",
    "keygen",
    "li",
    "link",
    "listing",
    "main",
    "marquee",
    "menu",
    "meta",
    "nav",
    "noembed",
    "noframes",
    "noscript",
    "object",
    "ol",
    "p",
    "param",
    "plaintext",
    "pre",
    "script",
    "search",
    "section",
    "select",
    "source",
    "style",
    "summary",
    "table",
    "tbody",
    "td",
    "template",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "track",
    "ul",
    "wbr",
    "xmp",
];
const HTML_SCOPE: &[&str] = &[
    "applet", "caption", "html", "table", "td", "th", "marquee", "object", "select", "template",
];
const HTML_TABLE_SCOPE: &[&str] = &["html", "table", "template"];
const HTML_IMPLIED_END: &[&str] = &[
    "dd", "dt", "li", "optgroup", "option", "p", "rb", "rp", "rt", "rtc",
];
const HTML_IMPLIED_END_THOROUGH: &[&str] = &[
    "caption", "colgroup", "dd", "dt", "li", "optgroup", "option", "p", "rb", "rp", "rt", "rtc",
    "tbody", "td", "tfoot", "th", "thead", "tr",
];
const HTML_MAY_REMAIN_OPEN: &[&str] = &[
    "dd", "dt", "li", "optgroup", "option", "p", "rb", "rp", "rt", "rtc", "tbody", "td", "tfoot",
    "th", "thead", "tr", "body", "html",
];
const HTML_RESETS_MODE: &[&str] = &[
    "td", "th", "tr", "tbody", "thead", "tfoot", "caption", "colgroup", "table", "template",
    "head", "body", "frameset", "html",
];
const MATHML_TEXT_IP: &[&str] = &["mi", "mo", "mn", "ms", "mtext"];
/// MathML elements that are special and scope boundaries.
const MATHML_SPECIAL: &[&str] = &["mi", "mo", "mn", "ms", "mtext", "annotation-xml"];
/// SVG elements that are special and scope boundaries (HTML integration points).
const SVG_SPECIAL: &[&str] = &["foreignObject", "desc", "title"];

/// Every element name the tables mention, per namespace: a test checks that
/// each is a static atom (a dynamic atom always gets no flags).
#[cfg(test)]
pub(crate) const TABLE_NAMES: &[&[&str]] = &[
    HTML_SPECIAL,
    HTML_SCOPE,
    HTML_TABLE_SCOPE,
    HTML_IMPLIED_END,
    HTML_IMPLIED_END_THOROUGH,
    HTML_MAY_REMAIN_OPEN,
    HTML_RESETS_MODE,
    MATHML_TEXT_IP,
    MATHML_SPECIAL,
    SVG_SPECIAL,
];

/// Per-namespace flag tables indexed by static atom index.
struct FlagTables {
    html: Vec<u16>,
    mathml: Vec<u16>,
    svg: Vec<u16>,
}

fn build_table(entries: &[(&[&str], u16)]) -> Vec<u16> {
    let mut table = vec![0u16; ferrite_dom::atom::static_atom_count()];
    for (names, bits) in entries {
        for name in *names {
            if let Some(slot) = Atom::from(*name)
                .static_index()
                .and_then(|i| table.get_mut(i as usize))
            {
                *slot |= bits;
            }
        }
    }
    table
}

static FLAG_TABLES: LazyLock<FlagTables> = LazyLock::new(|| FlagTables {
    html: build_table(&[
        (HTML_SPECIAL, flag::SPECIAL),
        (HTML_SCOPE, flag::SCOPE),
        (&["ol", "ul"], flag::LIST_ITEM_SCOPE),
        (&["button"], flag::BUTTON_SCOPE),
        (HTML_TABLE_SCOPE, flag::TABLE_SCOPE),
        (HTML_IMPLIED_END, flag::IMPLIED_END),
        (HTML_IMPLIED_END_THOROUGH, flag::IMPLIED_END_THOROUGH),
        (HTML_MAY_REMAIN_OPEN, flag::MAY_REMAIN_OPEN),
        (HTML_RESETS_MODE, flag::RESETS_MODE),
    ]),
    mathml: build_table(&[
        (MATHML_SPECIAL, flag::SPECIAL | flag::SCOPE),
        (MATHML_TEXT_IP, flag::MATHML_TEXT_IP),
    ]),
    svg: build_table(&[(SVG_SPECIAL, flag::SPECIAL | flag::SCOPE)]),
});

/// A 32-bit key of an element's local name for fast stack scans: equal for
/// names that are equal ASCII case-insensitively (so it serves both the
/// exact HTML end tag matches and foreign content's case-insensitive ones;
/// callers confirm a key match with a full comparison). The hash is keyed
/// per process ([`RandomState`]), so hostile documents cannot choose names
/// that collide with each other's keys.
pub(crate) fn name_key(local: &Atom) -> u32 {
    if let Some(key) = local
        .static_index()
        .and_then(|i| STATIC_NAME_KEYS.get(i as usize))
    {
        return *key;
    }
    hash_lowercase(local.as_str())
}

fn hash_lowercase(s: &str) -> u32 {
    let mut h = NAME_KEY_HASHER.build_hasher();
    for b in s.bytes() {
        h.write_u8(b.to_ascii_lowercase());
    }
    // Truncation is intended: the key is a filter, confirmed by comparison.
    h.finish() as u32
}

static NAME_KEY_HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);

/// [`name_key`] of every static atom, by static index.
static STATIC_NAME_KEYS: LazyLock<Vec<u32>> = LazyLock::new(|| {
    (0..ferrite_dom::atom::static_atom_count())
        .map(|i| {
            let atom = Atom::from_static_index(u32::try_from(i).unwrap_or(u32::MAX));
            hash_lowercase(atom.as_str())
        })
        .collect()
});

/// The category bits of an element named `name` (see [`flag`]).
#[inline]
pub(crate) fn flags(name: &QualName) -> u16 {
    let Some(i) = name.local.static_index() else {
        return 0;
    };
    let tables = &*FLAG_TABLES;
    let table = match name.ns {
        Namespace::Html => &tables.html,
        Namespace::MathMl => &tables.mathml,
        Namespace::Svg => &tables.svg,
        _ => return 0,
    };
    table.get(i as usize).copied().unwrap_or(0)
}

#[cfg(test)]
/// The "special" category (§13.2.4.2 "Special").
pub(crate) fn is_special(name: &QualName) -> bool {
    flags(name) & flag::SPECIAL != 0
}

/// The scope variants of §13.2.4.2 ("has an element in … scope").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// "has an element in scope".
    Default,
    /// "has an element in list item scope" (adds HTML `ol`, `ul`).
    ListItem,
    /// "has an element in button scope" (adds HTML `button`).
    Button,
    /// "has an element in table scope" (only HTML `html`, `table`, `template`).
    Table,
}

impl Scope {
    /// The flag bits that end a search in this scope.
    #[inline]
    pub(crate) fn boundary_flags(self) -> u16 {
        match self {
            Scope::Default => flag::SCOPE,
            Scope::ListItem => flag::SCOPE | flag::LIST_ITEM_SCOPE,
            Scope::Button => flag::SCOPE | flag::BUTTON_SCOPE,
            Scope::Table => flag::TABLE_SCOPE,
        }
    }
}

#[cfg(test)]
/// Whether `name` terminates a scope search of the given variant (§13.2.4.2).
pub(crate) fn is_scope_boundary(name: &QualName, scope: Scope) -> bool {
    flags(name) & scope.boundary_flags() != 0
}

#[cfg(test)]
/// Elements popped by "generate implied end tags" (§13.2.6.3).
pub(crate) fn has_implied_end_tag(name: &QualName) -> bool {
    flags(name) & flag::IMPLIED_END != 0
}

#[cfg(test)]
/// Elements popped by "generate all implied end tags thoroughly" (§13.2.6.3).
pub(crate) fn has_implied_end_tag_thoroughly(name: &QualName) -> bool {
    flags(name) & flag::IMPLIED_END_THOROUGH != 0
}

#[cfg(test)]
/// Elements that may legitimately remain open at the end of `<body>`
/// (§13.2.6.4.7, "An end-of-file token" / "An end tag whose tag name is
/// "body""): anything else open is a parse error.
pub(crate) fn may_remain_open_at_body_end(name: &QualName) -> bool {
    flags(name) & flag::MAY_REMAIN_OPEN != 0
}

/// A MathML text integration point (§13.2.6 "MathML text integration point").
pub(crate) fn is_mathml_text_integration_point(name: &QualName) -> bool {
    flags(name) & flag::MATHML_TEXT_IP != 0
}

/// Form-associated elements (§4.10.2): the parser associates these with the
/// form element pointer.
pub(crate) fn is_form_associated(local: &str) -> bool {
    matches!(
        local,
        "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea" | "img"
    )
}

/// Listed elements (§4.10.2): form-associated elements with a `form`
/// content attribute.
pub(crate) fn is_listed(local: &str) -> bool {
    matches!(
        local,
        "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea"
    )
}

/// ASCII whitespace as the tree builder sees it: U+0009, U+000A, U+000C,
/// U+000D, U+0020 (§13.2.6.4, "A character token that is one of …").
#[inline]
pub(crate) fn is_html_whitespace(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | b'\x0C' | b'\r' | b' ')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn html(local: &str) -> QualName {
        QualName::html(Atom::from(local))
    }

    #[test]
    fn categories() {
        assert!(is_special(&html("div")));
        assert!(is_special(&html("select")));
        assert!(!is_special(&html("span")));
        assert!(!is_special(&html("option")));
        assert!(is_special(&QualName::new(
            None,
            Namespace::Svg,
            Atom::from("foreignObject")
        )));
        assert!(!is_special(&QualName::new(
            None,
            Namespace::Svg,
            Atom::from("div")
        )));
    }

    #[test]
    fn every_table_name_is_a_static_atom() {
        for names in TABLE_NAMES {
            for name in *names {
                assert!(
                    Atom::from(*name).static_index().is_some(),
                    "{name} must be in ferrite_dom's static atom table"
                );
            }
        }
    }

    #[test]
    fn name_keys_ignore_ascii_case() {
        let k = |s: &str| name_key(&Atom::from(s));
        assert_eq!(k("foreignObject"), k("foreignobject"));
        assert_eq!(k("my-Element"), k("my-element"));
        assert_eq!(k("div"), k("DIV"));
        assert_ne!(k("div"), k("span"));
    }

    #[test]
    fn flags_match_the_spec_lists() {
        let math = |l: &str| QualName::new(None, Namespace::MathMl, Atom::from(l));
        let svg = |l: &str| QualName::new(None, Namespace::Svg, Atom::from(l));
        assert!(is_special(&math("annotation-xml")));
        assert!(!is_special(&math("mrow")));
        assert!(is_mathml_text_integration_point(&math("mtext")));
        assert!(!is_mathml_text_integration_point(&math("annotation-xml")));
        assert!(!is_mathml_text_integration_point(&html("mi")));
        assert!(is_scope_boundary(&svg("desc"), Scope::Button));
        assert!(!is_scope_boundary(&svg("desc"), Scope::Table));
        assert!(!is_special(&svg("title").clone_with_ns(Namespace::None)));
        assert!(has_implied_end_tag(&html("rtc")));
        assert!(!has_implied_end_tag(&html("tbody")));
        assert!(has_implied_end_tag_thoroughly(&html("tbody")));
        assert!(may_remain_open_at_body_end(&html("html")));
        assert!(!may_remain_open_at_body_end(&html("div")));
        assert!(!is_special(&html("my-element")));
        // Upper-case local names in HTML are never special (the tokenizer
        // lowercases; DOM-created elements may not be).
        assert!(!is_special(&html("DIV")));
    }

    trait WithNs {
        fn clone_with_ns(&self, ns: Namespace) -> QualName;
    }
    impl WithNs for QualName {
        fn clone_with_ns(&self, ns: Namespace) -> QualName {
            QualName::new(None, ns, self.local.clone())
        }
    }

    #[test]
    fn scopes() {
        assert!(is_scope_boundary(&html("table"), Scope::Default));
        assert!(is_scope_boundary(&html("ul"), Scope::ListItem));
        assert!(!is_scope_boundary(&html("ul"), Scope::Default));
        assert!(is_scope_boundary(&html("button"), Scope::Button));
        assert!(!is_scope_boundary(&html("td"), Scope::Table));
        assert!(is_scope_boundary(&html("template"), Scope::Table));
    }
}
