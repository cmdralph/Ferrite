//! Document compatibility mode from the DOCTYPE token (WHATWG HTML
//! §13.2.6.4.1, the "initial" insertion mode, "A DOCTYPE token").

use ferrite_dom::QuirksMode;

use crate::tokenizer::Doctype;

/// Public identifiers that put the document in quirks mode when they match
/// exactly (ASCII case-insensitively).
const QUIRKS_PUBLIC_EXACT: &[&str] = &[
    "-//W3O//DTD W3 HTML Strict 3.0//EN//",
    "-/W3C/DTD HTML 4.0 Transitional/EN",
    "HTML",
];

/// System identifier that puts the document in quirks mode when it matches
/// exactly (ASCII case-insensitively).
const QUIRKS_SYSTEM_EXACT: &str = "http://www.ibm.com/data/dtd/v11/ibmxhtml1-transitional.dtd";

/// Public identifier prefixes that put the document in quirks mode.
const QUIRKS_PUBLIC_PREFIXES: &[&str] = &[
    "+//Silmaril//dtd html Pro v0r11 19970101//",
    "-//AS//DTD HTML 3.0 asWedit + extensions//",
    "-//AdvaSoft Ltd//DTD HTML 3.0 asWedit + extensions//",
    "-//IETF//DTD HTML 2.0 Level 1//",
    "-//IETF//DTD HTML 2.0 Level 2//",
    "-//IETF//DTD HTML 2.0 Strict Level 1//",
    "-//IETF//DTD HTML 2.0 Strict Level 2//",
    "-//IETF//DTD HTML 2.0 Strict//",
    "-//IETF//DTD HTML 2.0//",
    "-//IETF//DTD HTML 2.1E//",
    "-//IETF//DTD HTML 3.0//",
    "-//IETF//DTD HTML 3.2 Final//",
    "-//IETF//DTD HTML 3.2//",
    "-//IETF//DTD HTML 3//",
    "-//IETF//DTD HTML Level 0//",
    "-//IETF//DTD HTML Level 1//",
    "-//IETF//DTD HTML Level 2//",
    "-//IETF//DTD HTML Level 3//",
    "-//IETF//DTD HTML Strict Level 0//",
    "-//IETF//DTD HTML Strict Level 1//",
    "-//IETF//DTD HTML Strict Level 2//",
    "-//IETF//DTD HTML Strict Level 3//",
    "-//IETF//DTD HTML Strict//",
    "-//IETF//DTD HTML//",
    "-//Metrius//DTD Metrius Presentational//",
    "-//Microsoft//DTD Internet Explorer 2.0 HTML Strict//",
    "-//Microsoft//DTD Internet Explorer 2.0 HTML//",
    "-//Microsoft//DTD Internet Explorer 2.0 Tables//",
    "-//Microsoft//DTD Internet Explorer 3.0 HTML Strict//",
    "-//Microsoft//DTD Internet Explorer 3.0 HTML//",
    "-//Microsoft//DTD Internet Explorer 3.0 Tables//",
    "-//Netscape Comm. Corp.//DTD HTML//",
    "-//Netscape Comm. Corp.//DTD Strict HTML//",
    "-//O'Reilly and Associates//DTD HTML 2.0//",
    "-//O'Reilly and Associates//DTD HTML Extended 1.0//",
    "-//O'Reilly and Associates//DTD HTML Extended Relaxed 1.0//",
    "-//SQ//DTD HTML 2.0 HoTMetaL + extensions//",
    "-//SoftQuad Software//DTD HoTMetaL PRO 6.0::19990601::extensions to HTML 4.0//",
    "-//SoftQuad//DTD HoTMetaL PRO 4.0::19971010::extensions to HTML 4.0//",
    "-//Spyglass//DTD HTML 2.0 Extended//",
    "-//Sun Microsystems Corp.//DTD HotJava HTML//",
    "-//Sun Microsystems Corp.//DTD HotJava Strict HTML//",
    "-//W3C//DTD HTML 3 1995-03-24//",
    "-//W3C//DTD HTML 3.2 Draft//",
    "-//W3C//DTD HTML 3.2 Final//",
    "-//W3C//DTD HTML 3.2//",
    "-//W3C//DTD HTML 3.2S Draft//",
    "-//W3C//DTD HTML 4.0 Frameset//",
    "-//W3C//DTD HTML 4.0 Transitional//",
    "-//W3C//DTD HTML Experimental 19960712//",
    "-//W3C//DTD HTML Experimental 970421//",
    "-//W3C//DTD W3 HTML//",
    "-//W3O//DTD W3 HTML 3.0//",
    "-//WebTechs//DTD Mozilla HTML 2.0//",
    "-//WebTechs//DTD Mozilla HTML//",
];

/// Prefixes that mean quirks mode when the system identifier is missing (or
/// empty), and limited-quirks mode when it is present and non-empty.
const HTML401_PREFIXES: &[&str] = &[
    "-//W3C//DTD HTML 4.01 Frameset//",
    "-//W3C//DTD HTML 4.01 Transitional//",
];

/// Prefixes that always mean limited-quirks mode.
const LIMITED_QUIRKS_PREFIXES: &[&str] = &[
    "-//W3C//DTD XHTML 1.0 Frameset//",
    "-//W3C//DTD XHTML 1.0 Transitional//",
];

fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    haystack
        .as_bytes()
        .get(..prefix.len())
        .is_some_and(|h| h.eq_ignore_ascii_case(prefix.as_bytes()))
}

/// The DOCTYPE token's conformance check (§13.2.6.4.1): a parse error unless
/// the name is "html", the public identifier is missing and the system
/// identifier is missing or "about:legacy-compat".
pub(crate) fn is_conforming_doctype(d: &Doctype) -> bool {
    d.name.as_deref() == Some("html")
        && d.public_id.is_none()
        && d.system_id
            .as_deref()
            .is_none_or(|s| s == "about:legacy-compat")
}

/// Determine the document mode a DOCTYPE token selects (§13.2.6.4.1). The
/// caller skips this for iframe `srcdoc` documents and when the parser cannot
/// change the mode.
pub(crate) fn quirks_mode_for(d: &Doctype) -> QuirksMode {
    if d.force_quirks || d.name.as_deref() != Some("html") {
        return QuirksMode::Quirks;
    }
    let public = d.public_id.as_deref();
    let system = d.system_id.as_deref();
    if let Some(p) = public {
        if QUIRKS_PUBLIC_EXACT
            .iter()
            .any(|q| p.eq_ignore_ascii_case(q))
        {
            return QuirksMode::Quirks;
        }
        if QUIRKS_PUBLIC_PREFIXES
            .iter()
            .any(|q| starts_with_ignore_ascii_case(p, q))
        {
            return QuirksMode::Quirks;
        }
    }
    if system.is_some_and(|s| s.eq_ignore_ascii_case(QUIRKS_SYSTEM_EXACT)) {
        return QuirksMode::Quirks;
    }
    let system_missing_or_empty = system.is_none_or(str::is_empty);
    if let Some(p) = public {
        let html401 = HTML401_PREFIXES
            .iter()
            .any(|q| starts_with_ignore_ascii_case(p, q));
        if html401 && system_missing_or_empty {
            return QuirksMode::Quirks;
        }
        if LIMITED_QUIRKS_PREFIXES
            .iter()
            .any(|q| starts_with_ignore_ascii_case(p, q))
        {
            return QuirksMode::LimitedQuirks;
        }
        if html401 && !system_missing_or_empty {
            return QuirksMode::LimitedQuirks;
        }
    }
    QuirksMode::NoQuirks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(name: Option<&str>, public: Option<&str>, system: Option<&str>) -> Doctype {
        Doctype {
            name: name.map(str::to_string),
            public_id: public.map(str::to_string),
            system_id: system.map(str::to_string),
            force_quirks: false,
        }
    }

    #[test]
    fn modes() {
        assert_eq!(
            quirks_mode_for(&dt(Some("html"), None, None)),
            QuirksMode::NoQuirks
        );
        assert_eq!(
            quirks_mode_for(&dt(Some("foo"), None, None)),
            QuirksMode::Quirks
        );
        assert_eq!(
            quirks_mode_for(&dt(Some("html"), Some("html"), None)),
            QuirksMode::Quirks
        );
        assert_eq!(
            quirks_mode_for(&dt(
                Some("html"),
                Some("-//W3C//DTD HTML 4.01 Transitional//EN"),
                None
            )),
            QuirksMode::Quirks
        );
        assert_eq!(
            quirks_mode_for(&dt(
                Some("html"),
                Some("-//W3C//DTD HTML 4.01 Transitional//EN"),
                Some("http://www.w3.org/TR/html4/loose.dtd")
            )),
            QuirksMode::LimitedQuirks
        );
        assert_eq!(
            quirks_mode_for(&dt(
                Some("html"),
                Some("-//w3c//dtd xhtml 1.0 transitional//en"),
                None
            )),
            QuirksMode::LimitedQuirks
        );
        assert_eq!(
            quirks_mode_for(&dt(
                Some("html"),
                None,
                Some("http://www.ibm.com/data/dtd/v11/IBMXHTML1-transitional.dtd")
            )),
            QuirksMode::Quirks
        );
        let mut forced = dt(Some("html"), None, None);
        forced.force_quirks = true;
        assert_eq!(quirks_mode_for(&forced), QuirksMode::Quirks);
    }

    #[test]
    fn conformance() {
        assert!(is_conforming_doctype(&dt(Some("html"), None, None)));
        assert!(is_conforming_doctype(&dt(
            Some("html"),
            None,
            Some("about:legacy-compat")
        )));
        assert!(!is_conforming_doctype(&dt(Some("html"), Some(""), None)));
    }
}
