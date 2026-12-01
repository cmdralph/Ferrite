//! Element categories used by tree construction (WHATWG HTML §13.2.4.2,
//! §13.2.6.3, §13.2.6.5).
//!
//! All predicates take a [`QualName`]: unless a rule names another namespace,
//! an element named in the parsing rules is an element in the HTML namespace.

use ferrite_dom::{Namespace, QualName};

/// The "special" category (§13.2.4.2 "Special").
pub(crate) fn is_special(name: &QualName) -> bool {
    match name.ns {
        Namespace::Html => matches!(
            name.local.as_str(),
            "address"
                | "applet"
                | "area"
                | "article"
                | "aside"
                | "base"
                | "basefont"
                | "bgsound"
                | "blockquote"
                | "body"
                | "br"
                | "button"
                | "caption"
                | "center"
                | "col"
                | "colgroup"
                | "dd"
                | "details"
                | "dir"
                | "div"
                | "dl"
                | "dt"
                | "embed"
                | "fieldset"
                | "figcaption"
                | "figure"
                | "footer"
                | "form"
                | "frame"
                | "frameset"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "head"
                | "header"
                | "hgroup"
                | "hr"
                | "html"
                | "iframe"
                | "img"
                | "input"
                | "keygen"
                | "li"
                | "link"
                | "listing"
                | "main"
                | "marquee"
                | "menu"
                | "meta"
                | "nav"
                | "noembed"
                | "noframes"
                | "noscript"
                | "object"
                | "ol"
                | "p"
                | "param"
                | "plaintext"
                | "pre"
                | "script"
                | "search"
                | "section"
                | "select"
                | "source"
                | "style"
                | "summary"
                | "table"
                | "tbody"
                | "td"
                | "template"
                | "textarea"
                | "tfoot"
                | "th"
                | "thead"
                | "title"
                | "tr"
                | "track"
                | "ul"
                | "wbr"
                | "xmp"
        ),
        Namespace::MathMl => matches!(
            name.local.as_str(),
            "mi" | "mo" | "mn" | "ms" | "mtext" | "annotation-xml"
        ),
        Namespace::Svg => matches!(name.local.as_str(), "foreignObject" | "desc" | "title"),
        _ => false,
    }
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

/// Whether `name` terminates a scope search of the given variant (§13.2.4.2).
pub(crate) fn is_scope_boundary(name: &QualName, scope: Scope) -> bool {
    let local = name.local.as_str();
    match scope {
        Scope::Table => {
            name.ns == Namespace::Html && matches!(local, "html" | "table" | "template")
        }
        Scope::Default | Scope::ListItem | Scope::Button => {
            let base = match name.ns {
                Namespace::Html => matches!(
                    local,
                    "applet"
                        | "caption"
                        | "html"
                        | "table"
                        | "td"
                        | "th"
                        | "marquee"
                        | "object"
                        | "select"
                        | "template"
                ),
                Namespace::MathMl => matches!(
                    local,
                    "mi" | "mo" | "mn" | "ms" | "mtext" | "annotation-xml"
                ),
                Namespace::Svg => matches!(local, "foreignObject" | "desc" | "title"),
                _ => false,
            };
            base || match scope {
                Scope::ListItem => name.ns == Namespace::Html && matches!(local, "ol" | "ul"),
                Scope::Button => name.ns == Namespace::Html && local == "button",
                _ => false,
            }
        }
    }
}

/// Elements popped by "generate implied end tags" (§13.2.6.3).
pub(crate) fn has_implied_end_tag(name: &QualName) -> bool {
    name.ns == Namespace::Html
        && matches!(
            name.local.as_str(),
            "dd" | "dt" | "li" | "optgroup" | "option" | "p" | "rb" | "rp" | "rt" | "rtc"
        )
}

/// Elements popped by "generate all implied end tags thoroughly" (§13.2.6.3).
pub(crate) fn has_implied_end_tag_thoroughly(name: &QualName) -> bool {
    name.ns == Namespace::Html
        && matches!(
            name.local.as_str(),
            "caption"
                | "colgroup"
                | "dd"
                | "dt"
                | "li"
                | "optgroup"
                | "option"
                | "p"
                | "rb"
                | "rp"
                | "rt"
                | "rtc"
                | "tbody"
                | "td"
                | "tfoot"
                | "th"
                | "thead"
                | "tr"
        )
}

/// Elements that may legitimately remain open at the end of `<body>`
/// (§13.2.6.4.7, "An end-of-file token" / "An end tag whose tag name is
/// "body""): anything else open is a parse error.
pub(crate) fn may_remain_open_at_body_end(name: &QualName) -> bool {
    name.ns == Namespace::Html
        && matches!(
            name.local.as_str(),
            "dd" | "dt"
                | "li"
                | "optgroup"
                | "option"
                | "p"
                | "rb"
                | "rp"
                | "rt"
                | "rtc"
                | "tbody"
                | "td"
                | "tfoot"
                | "th"
                | "thead"
                | "tr"
                | "body"
                | "html"
        )
}

/// A MathML text integration point (§13.2.6 "MathML text integration point").
pub(crate) fn is_mathml_text_integration_point(name: &QualName) -> bool {
    name.ns == Namespace::MathMl
        && matches!(name.local.as_str(), "mi" | "mo" | "mn" | "ms" | "mtext")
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
    use ferrite_dom::Atom;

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
    fn scopes() {
        assert!(is_scope_boundary(&html("table"), Scope::Default));
        assert!(is_scope_boundary(&html("ul"), Scope::ListItem));
        assert!(!is_scope_boundary(&html("ul"), Scope::Default));
        assert!(is_scope_boundary(&html("button"), Scope::Button));
        assert!(!is_scope_boundary(&html("td"), Scope::Table));
        assert!(is_scope_boundary(&html("template"), Scope::Table));
    }
}
