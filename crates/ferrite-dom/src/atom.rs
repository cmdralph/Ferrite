//! Interned names (tag names, attribute names, ids, classes).
//!
//! Names in the static table are a `u32` index (pointer-cheap equality); other
//! strings are reference-counted. Invariant: [`Atom::from`] always returns the
//! static form for a string that is in the static table, so a static atom is
//! never equal to a dynamic one and the derived `Eq`/`Hash` are consistent.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, LazyLock};

#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Repr {
    Static(u32),
    Dynamic(Arc<str>),
}

#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Atom(Repr);

macro_rules! static_atoms {
    ($($konst:ident => $s:literal),* $(,)?) => {
        static STATIC_ATOM_STRS: &[&str] = &[$($s),*];

        #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
        #[repr(u32)]
        enum StaticIdx { $($konst),* }

        /// Pre-interned atoms: `atoms::DIV`, `atoms::HREF`, …
        pub mod atoms {
            $(pub const $konst: super::Atom = super::Atom::from_static_index(super::StaticIdx::$konst as u32);)*
        }
    };
}

static_atoms! {
    // ---- HTML elements ----
    A => "a", ABBR => "abbr", ADDRESS => "address", APPLET => "applet", AREA => "area",
    ARTICLE => "article", ASIDE => "aside", AUDIO => "audio", B => "b", BASE => "base",
    BASEFONT => "basefont", BDI => "bdi", BDO => "bdo", BGSOUND => "bgsound", BIG => "big",
    BLINK => "blink", BLOCKQUOTE => "blockquote", BODY => "body", BR => "br", BUTTON => "button",
    CANVAS => "canvas", CAPTION => "caption", CENTER => "center", CITE => "cite", CODE => "code",
    COL => "col", COLGROUP => "colgroup", DATA => "data", DATALIST => "datalist", DD => "dd",
    DEL => "del", DETAILS => "details", DFN => "dfn", DIALOG => "dialog", DIR => "dir",
    DIV => "div", DL => "dl", DT => "dt", EM => "em", EMBED => "embed", FIELDSET => "fieldset",
    FIGCAPTION => "figcaption", FIGURE => "figure", FONT => "font", FOOTER => "footer",
    FORM => "form", FRAME => "frame", FRAMESET => "frameset", H1 => "h1", H2 => "h2", H3 => "h3",
    H4 => "h4", H5 => "h5", H6 => "h6", HEAD => "head", HEADER => "header", HGROUP => "hgroup",
    HR => "hr", HTML => "html", I => "i", IFRAME => "iframe", IMAGE => "image", IMG => "img",
    INPUT => "input", INS => "ins", ISINDEX => "isindex", KBD => "kbd", KEYGEN => "keygen",
    LABEL => "label", LEGEND => "legend", LI => "li", LINK => "link", LISTING => "listing",
    MAIN => "main", MAP => "map", MARK => "mark", MARQUEE => "marquee", MENU => "menu",
    MENUITEM => "menuitem", META => "meta", METER => "meter", NAV => "nav", NOBR => "nobr",
    NOEMBED => "noembed", NOFRAMES => "noframes", NOSCRIPT => "noscript", OBJECT => "object",
    OL => "ol", OPTGROUP => "optgroup", OPTION => "option", OUTPUT => "output", P => "p",
    PARAM => "param", PICTURE => "picture", PLAINTEXT => "plaintext", PRE => "pre",
    PROGRESS => "progress", Q => "q", RB => "rb", RP => "rp", RT => "rt", RTC => "rtc",
    RUBY => "ruby", S => "s", SAMP => "samp", SCRIPT => "script", SEARCH => "search",
    SECTION => "section", SELECT => "select", SELECTEDCONTENT => "selectedcontent", SLOT => "slot",
    SMALL => "small", SOURCE => "source", SPAN => "span", STRIKE => "strike", STRONG => "strong",
    STYLE => "style", SUB => "sub", SUMMARY => "summary", SUP => "sup", TABLE => "table",
    TBODY => "tbody", TD => "td", TEMPLATE => "template", TEXTAREA => "textarea", TFOOT => "tfoot",
    TH => "th", THEAD => "thead", TIME => "time", TITLE => "title", TR => "tr", TRACK => "track",
    TT => "tt", U => "u", UL => "ul", VAR => "var", VIDEO => "video", WBR => "wbr", XMP => "xmp",
    // ---- SVG / MathML elements used by tree construction and rendering ----
    SVG => "svg", MATH => "math", FOREIGN_OBJECT => "foreignObject", DESC => "desc",
    MI => "mi", MO => "mo", MN => "mn", MS => "ms", MTEXT => "mtext",
    ANNOTATION_XML => "annotation-xml", MALIGNMARK => "malignmark", MGLYPH => "mglyph",
    PATH => "path", G => "g", RECT => "rect", CIRCLE => "circle", ELLIPSE => "ellipse",
    LINE => "line", POLYLINE => "polyline", POLYGON => "polygon", TEXT => "text", TSPAN => "tspan",
    DEFS => "defs", USE => "use", SYMBOL => "symbol", STOP => "stop",
    LINEAR_GRADIENT => "linearGradient", RADIAL_GRADIENT => "radialGradient",
    CLIP_PATH => "clipPath",
    // ---- attributes ----
    ID => "id", CLASS => "class", HREF => "href", SRC => "src", ALT => "alt", LANG => "lang",
    TYPE => "type", NAME => "name", VALUE => "value", CONTENT => "content", CHARSET => "charset",
    HTTP_EQUIV => "http-equiv", REL => "rel", MEDIA => "media", WIDTH => "width",
    HEIGHT => "height", ACTION => "action", METHOD => "method", ENCTYPE => "enctype",
    TARGET => "target", COLSPAN => "colspan", ROWSPAN => "rowspan", BORDER => "border",
    CELLPADDING => "cellpadding", CELLSPACING => "cellspacing", ALIGN => "align",
    VALIGN => "valign", BGCOLOR => "bgcolor", COLOR => "color", FACE => "face", SIZE => "size",
    CHECKED => "checked", SELECTED => "selected", DISABLED => "disabled", READONLY => "readonly",
    MULTIPLE => "multiple", PLACEHOLDER => "placeholder", FOR => "for", HIDDEN => "hidden",
    TABINDEX => "tabindex", CONTENTEDITABLE => "contenteditable", AUTOFOCUS => "autofocus",
    SRCSET => "srcset", SIZES => "sizes", CROSSORIGIN => "crossorigin", ASYNC => "async",
    DEFER => "defer", NOMODULE => "nomodule", ENCODING => "encoding",
    START => "start", REVERSED => "reversed", COLS => "cols", ROWS => "rows", WRAP => "wrap",
    MAXLENGTH => "maxlength", MINLENGTH => "minlength", PATTERN => "pattern", REQUIRED => "required",
    MIN => "min", MAX => "max", STEP => "step", LIST => "list", ACCEPT => "accept",
    AUTOCOMPLETE => "autocomplete", NOWRAP => "nowrap", BACKGROUND => "background",
    VLINK => "vlink",
    ALINK => "alink", HSPACE => "hspace", VSPACE => "vspace", FRAMEBORDER => "frameborder",
    SANDBOX => "sandbox", ALLOW => "allow", LOADING => "loading", DECODING => "decoding",
    REFERRERPOLICY => "referrerpolicy", INTEGRITY => "integrity", ROLE => "role",
    VIEWBOX => "viewBox", XMLNS => "xmlns", OPEN => "open", SHADOWROOTMODE => "shadowrootmode",
}

static STATIC_LOOKUP: LazyLock<HashMap<&'static str, u32>> = LazyLock::new(|| {
    STATIC_ATOM_STRS
        .iter()
        .enumerate()
        .map(|(i, s)| (*s, i as u32))
        .collect()
});

impl Atom {
    #[doc(hidden)]
    pub const fn from_static_index(i: u32) -> Self {
        Atom(Repr::Static(i))
    }

    pub fn as_str(&self) -> &str {
        match &self.0 {
            Repr::Static(i) => STATIC_ATOM_STRS.get(*i as usize).copied().unwrap_or(""),
            Repr::Dynamic(s) => s,
        }
    }

    /// Lowercases ASCII before interning (HTML tag/attribute names in HTML documents).
    pub fn from_ascii_lowercase(s: &str) -> Self {
        if s.bytes().any(|b| b.is_ascii_uppercase()) {
            Atom::from(s.to_ascii_lowercase().as_str())
        } else {
            Atom::from(s)
        }
    }

    pub fn eq_ignore_ascii_case(&self, other: &str) -> bool {
        self.as_str().eq_ignore_ascii_case(other)
    }

    pub fn is_empty(&self) -> bool {
        self.as_str().is_empty()
    }
}

impl From<&str> for Atom {
    fn from(s: &str) -> Self {
        match STATIC_LOOKUP.get(s) {
            Some(&i) => Atom(Repr::Static(i)),
            None => Atom(Repr::Dynamic(Arc::from(s))),
        }
    }
}

impl From<String> for Atom {
    fn from(s: String) -> Self {
        Atom::from(s.as_str())
    }
}

impl std::ops::Deref for Atom {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq<str> for Atom {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for Atom {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl fmt::Debug for Atom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.as_str())
    }
}

impl fmt::Display for Atom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Default for Atom {
    fn default() -> Self {
        Atom::from("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_and_dynamic() {
        assert_eq!(Atom::from("div"), atoms::DIV);
        assert_eq!(atoms::DIV.as_str(), "div");
        assert_eq!(atoms::FOREIGN_OBJECT.as_str(), "foreignObject");
        let d = Atom::from("my-element");
        assert_eq!(d, Atom::from(String::from("my-element")));
        assert_ne!(d, atoms::DIV);
        assert_eq!(Atom::from_ascii_lowercase("DiV"), atoms::DIV);
    }
}

#[cfg(test)]
mod table_tests {
    use super::*;

    #[test]
    fn static_table_has_no_duplicates() {
        assert_eq!(STATIC_LOOKUP.len(), STATIC_ATOM_STRS.len());
    }
}
