//! Selectors Level 4 (<https://drafts.csswg.org/selectors-4/>): the
//! selector data model, specificity (§15 "Calculating a selector's
//! specificity") and serialization. Parsing lives in [`parser`], matching
//! in [`crate::matching`].
//!
//! A [`ComplexSelector`] stores its compound selectors **right to left**
//! (the subject first), each with the combinator that links it to the
//! compound on its left, which is the order right-to-left matching walks
//! them. Selectors are immutable after parsing and cheap to share: lists
//! are `Arc`-backed, so CSS Nesting's `&` (which stands for the parent rule's
//! whole selector list) references the parent list instead of copying it.

pub mod parser;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use ferrite_dom::{Atom, Namespace};

use crate::bloom::{AncestorHashes, hash_name};
use crate::computed::PseudoElement;

pub use parser::{
    SelectorError, SelectorParseContext, parse_selector_list, parse_selector_list_str,
};

/// Recursion depth bound for one selector (compounds along the matching
/// path plus nested selector depth). Deeper selectors are invalid, so
/// hostile selectors cannot overflow the stack during matching.
pub const MAX_SELECTOR_DEPTH: usize = 256;

/// Specificity (Selectors 4 §15 "Calculating a selector's specificity"): `(A, B, C)` packed as
/// `A << 20 | B << 10 | C`, each component saturating at 1023, so packed
/// values compare in specificity order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Specificity(pub u32);

impl Specificity {
    pub const ZERO: Specificity = Specificity(0);
    const MAX_COMPONENT: u32 = 1023;

    pub fn new(a: u32, b: u32, c: u32) -> Self {
        let m = Self::MAX_COMPONENT;
        Specificity((a.min(m) << 20) | (b.min(m) << 10) | c.min(m))
    }

    pub fn ids(self) -> u32 {
        self.0 >> 20
    }
    pub fn classes(self) -> u32 {
        (self.0 >> 10) & Self::MAX_COMPONENT
    }
    pub fn types(self) -> u32 {
        self.0 & Self::MAX_COMPONENT
    }

    /// Component-wise saturating sum.
    pub fn plus(self, o: Specificity) -> Specificity {
        Specificity::new(
            self.ids() + o.ids(),
            self.classes() + o.classes(),
            self.types() + o.types(),
        )
    }

    pub(crate) const ONE_ID: Specificity = Specificity(1 << 20);
    pub(crate) const ONE_CLASS: Specificity = Specificity(1 << 10);
    pub(crate) const ONE_TYPE: Specificity = Specificity(1);
}

/// A combinator (Selectors 4 §15; the column combinator is not supported).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Combinator {
    /// Whitespace.
    Descendant,
    /// `>`
    Child,
    /// `+`
    NextSibling,
    /// `~`
    LaterSibling,
}

impl Combinator {
    pub fn is_sibling(self) -> bool {
        matches!(self, Combinator::NextSibling | Combinator::LaterSibling)
    }
}

/// Namespace constraint of an attribute selector (§6.4).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AttrNamespace {
    /// `[*|attr]`
    Any,
    /// `[attr]` or `[|attr]`: attributes in no namespace.
    None,
    /// `[ns|attr]`
    Is(Namespace),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AttrOperator {
    /// `[a]`
    Exists,
    /// `[a=v]`
    Equals,
    /// `[a~=v]`
    Includes,
    /// `[a|=v]`
    DashMatch,
    /// `[a^=v]`
    Prefix,
    /// `[a$=v]`
    Suffix,
    /// `[a*=v]`
    Substring,
}

/// Case-sensitivity of an attribute value comparison (§6.3, HTML §4.16.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AttrCase {
    /// Default, or the `s` flag.
    Sensitive,
    /// The `i` flag: ASCII case-insensitive.
    Insensitive,
    /// No flag, and the attribute is in HTML's list of attributes whose
    /// values are ASCII case-insensitive on HTML elements (HTML §4.16.2).
    HtmlLegacy,
}

/// An attribute selector.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AttrSelector {
    pub ns: AttrNamespace,
    /// The name as written (matched against non-HTML elements).
    pub local: Atom,
    /// ASCII-lowercased name (matched against HTML elements).
    pub lower: Atom,
    pub op: AttrOperator,
    pub value: Box<str>,
    pub case: AttrCase,
}

/// Which `:nth-*()` pseudo-class (§14.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NthKind {
    Child,
    LastChild,
    OfType,
    LastOfType,
}

/// `:nth-child(An+B [of S])` and friends (§14.4).
#[derive(Clone, Debug)]
pub struct NthSelector {
    pub kind: NthKind,
    pub a: i32,
    pub b: i32,
    /// `of S` (only for `:nth-child`/`:nth-last-child`).
    pub of: Option<SelectorList>,
}

impl NthSelector {
    /// Whether a 1-based index matches `An+B` (§14.4.1): some n ≥ 0 with
    /// An + B = index.
    pub fn matches_index(&self, index: i32) -> bool {
        let (a, b) = (i64::from(self.a), i64::from(self.b));
        let diff = i64::from(index) - b;
        if a == 0 {
            diff == 0
        } else {
            diff % a == 0 && diff / a >= 0
        }
    }
}

/// Non-functional pseudo-classes we recognize.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PseudoClass {
    Root,
    Empty,
    // Child-indexed (§14.3–14.4): matched through the sibling index cache.
    FirstChild,
    LastChild,
    OnlyChild,
    FirstOfType,
    LastOfType,
    OnlyOfType,
    Scope,
    Defined,
    // Location (§10)
    AnyLink,
    Link,
    /// Never matches (history privacy).
    Visited,
    Target,
    // User action (§9)
    Hover,
    Active,
    Focus,
    FocusVisible,
    FocusWithin,
    // Input (§13)
    Enabled,
    Disabled,
    ReadOnly,
    ReadWrite,
    PlaceholderShown,
    Autofill,
    Default,
    Checked,
    Indeterminate,
    Valid,
    Invalid,
    InRange,
    OutOfRange,
    Required,
    Optional,
    UserValid,
    UserInvalid,
    // Element display state (HTML)
    Open,
    Modal,
    PopoverOpen,
    Fullscreen,
    PictureInPicture,
    // Resource state (§11)
    Playing,
    Paused,
    Seeking,
    Buffering,
    Stalled,
    Muted,
    VolumeLocked,
    /// `:host` outside a shadow tree: never matches (no shadow DOM yet).
    Host,
}

impl PseudoClass {
    pub fn from_name(name: &str) -> Option<PseudoClass> {
        use PseudoClass::*;
        let lower = name.to_ascii_lowercase();
        Some(match lower.as_str() {
            "root" => Root,
            "empty" => Empty,
            "first-child" => FirstChild,
            "last-child" => LastChild,
            "only-child" => OnlyChild,
            "first-of-type" => FirstOfType,
            "last-of-type" => LastOfType,
            "only-of-type" => OnlyOfType,
            "scope" => Scope,
            "defined" => Defined,
            "any-link" => AnyLink,
            "link" => Link,
            "visited" => Visited,
            "target" => Target,
            "hover" => Hover,
            "active" => Active,
            "focus" => Focus,
            "focus-visible" => FocusVisible,
            "focus-within" => FocusWithin,
            "enabled" => Enabled,
            "disabled" => Disabled,
            "read-only" => ReadOnly,
            "read-write" => ReadWrite,
            "placeholder-shown" => PlaceholderShown,
            // Selectors 4 Appendix B: a legacy alias.
            "autofill" | "-webkit-autofill" => Autofill,
            "default" => Default,
            "checked" => Checked,
            "indeterminate" => Indeterminate,
            "valid" => Valid,
            "invalid" => Invalid,
            "in-range" => InRange,
            "out-of-range" => OutOfRange,
            "required" => Required,
            "optional" => Optional,
            "user-valid" => UserValid,
            "user-invalid" => UserInvalid,
            "open" => Open,
            "modal" => Modal,
            "popover-open" => PopoverOpen,
            "fullscreen" => Fullscreen,
            "picture-in-picture" => PictureInPicture,
            "playing" => Playing,
            "paused" => Paused,
            "seeking" => Seeking,
            "buffering" => Buffering,
            "stalled" => Stalled,
            "muted" => Muted,
            "volume-locked" => VolumeLocked,
            "host" => Host,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        use PseudoClass::*;
        match self {
            Root => "root",
            Empty => "empty",
            FirstChild => "first-child",
            LastChild => "last-child",
            OnlyChild => "only-child",
            FirstOfType => "first-of-type",
            LastOfType => "last-of-type",
            OnlyOfType => "only-of-type",
            Scope => "scope",
            Defined => "defined",
            AnyLink => "any-link",
            Link => "link",
            Visited => "visited",
            Target => "target",
            Hover => "hover",
            Active => "active",
            Focus => "focus",
            FocusVisible => "focus-visible",
            FocusWithin => "focus-within",
            Enabled => "enabled",
            Disabled => "disabled",
            ReadOnly => "read-only",
            ReadWrite => "read-write",
            PlaceholderShown => "placeholder-shown",
            Autofill => "autofill",
            Default => "default",
            Checked => "checked",
            Indeterminate => "indeterminate",
            Valid => "valid",
            Invalid => "invalid",
            InRange => "in-range",
            OutOfRange => "out-of-range",
            Required => "required",
            Optional => "optional",
            UserValid => "user-valid",
            UserInvalid => "user-invalid",
            Open => "open",
            Modal => "modal",
            PopoverOpen => "popover-open",
            Fullscreen => "fullscreen",
            PictureInPicture => "picture-in-picture",
            Playing => "playing",
            Paused => "paused",
            Seeking => "seeking",
            Buffering => "buffering",
            Stalled => "stalled",
            Muted => "muted",
            VolumeLocked => "volume-locked",
            Host => "host",
        }
    }

    /// User action pseudo-classes, the ones allowed after a pseudo-element
    /// (§3.6.3 "pseudo-compound selectors").
    pub fn is_user_action(self) -> bool {
        matches!(
            self,
            PseudoClass::Hover
                | PseudoClass::Active
                | PseudoClass::Focus
                | PseudoClass::FocusVisible
                | PseudoClass::FocusWithin
        )
    }
}

/// How an `:is()`-like list was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IsKind {
    Is,
    /// Zero specificity.
    Where,
    /// CSS Nesting's `&`: the parent rule's selectors.
    Nesting,
}

/// Directionality for `:dir()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextDirection {
    Ltr,
    Rtl,
}

/// A simple selector (§3.1), plus the internal relative-selector anchor.
#[derive(Clone, Debug)]
pub enum Simple {
    /// A type selector: `name` as written (matched against non-HTML
    /// elements), `lower` ASCII-lowercased (matched against HTML elements).
    LocalName {
        name: Atom,
        lower: Atom,
    },
    /// The element must be in this namespace (`Namespace::None` = no
    /// namespace). From `ns|E`, `|E` or a default namespace.
    Namespace(Namespace),
    Id(Atom),
    Class(Atom),
    Attr(Box<AttrSelector>),
    PseudoClass(PseudoClass),
    Nth(Box<NthSelector>),
    /// `:is()`, `:where()`, `&`.
    Is(IsKind, SelectorList),
    /// `:not()`
    Not(SelectorList),
    /// `:has()`: a list of relative selectors (each starts with
    /// [`Simple::RelativeAnchor`]).
    Has(SelectorList),
    /// `:lang()` language ranges.
    Lang(Arc<[Box<str>]>),
    /// `:dir()`; `None` for an unknown direction (valid, never matches).
    Dir(Option<TextDirection>),
    /// The anchor element of a relative selector (the `:has()` subject).
    RelativeAnchor,
    /// Valid but never matches (`:host()`, `:host-context()`, `:state()`).
    Never(Box<str>),
}

/// A compound selector and the combinator to the compound on its left.
#[derive(Clone, Debug)]
pub struct Compound {
    pub simples: Box<[Simple]>,
    /// Combinator between this compound and the next one to the left
    /// (`None` for the leftmost compound).
    pub combinator: Option<Combinator>,
}

/// Pseudo-elements (§3.6, CSS Pseudo 4).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PseudoElementSelector {
    Before,
    After,
    Marker,
    FirstLine,
    FirstLetter,
    Placeholder,
    Selection,
    Backdrop,
    /// A standard pseudo-element we parse but do not render (yet):
    /// `::file-selector-button`, `::details-content`, `::target-text`, ...
    /// Valid, so selector lists containing it survive; its rules do not
    /// apply (reported to `ferrite://compat`).
    Unrendered(Box<str>),
    /// An unknown `::-webkit-*` pseudo-element: valid, never matches
    /// (Selectors 4 Appendix B).
    UnknownWebkit(Box<str>),
}

/// Standard, non-functional pseudo-elements without rendering support.
const UNRENDERED_PSEUDO_ELEMENTS: &[&str] = &[
    "file-selector-button",
    "details-content",
    "target-text",
    "search-text",
    "spelling-error",
    "grammar-error",
    "cue",
    "cue-region",
    "checkmark",
    "picker-icon",
];

impl PseudoElementSelector {
    pub fn from_name(name: &str) -> Option<PseudoElementSelector> {
        let lower = name.to_ascii_lowercase();
        Some(match lower.as_str() {
            "before" => PseudoElementSelector::Before,
            "after" => PseudoElementSelector::After,
            "marker" => PseudoElementSelector::Marker,
            "first-line" => PseudoElementSelector::FirstLine,
            "first-letter" => PseudoElementSelector::FirstLetter,
            "placeholder" => PseudoElementSelector::Placeholder,
            "selection" => PseudoElementSelector::Selection,
            "backdrop" => PseudoElementSelector::Backdrop,
            _ if UNRENDERED_PSEUDO_ELEMENTS.contains(&lower.as_str()) => {
                PseudoElementSelector::Unrendered(lower.into_boxed_str())
            }
            _ if lower.starts_with("-webkit-") => {
                PseudoElementSelector::UnknownWebkit(lower.into_boxed_str())
            }
            _ => return None,
        })
    }

    /// The legacy single-colon forms (§3.6.4).
    pub fn is_legacy_single_colon(name: &str) -> bool {
        ["before", "after", "first-line", "first-letter"]
            .iter()
            .any(|n| n.eq_ignore_ascii_case(name))
    }

    /// The box-generating pseudo-element this selects, if styles are
    /// computed for it.
    pub fn computed(&self) -> Option<PseudoElement> {
        Some(match self {
            PseudoElementSelector::Before => PseudoElement::Before,
            PseudoElementSelector::After => PseudoElement::After,
            PseudoElementSelector::Marker => PseudoElement::Marker,
            PseudoElementSelector::FirstLine => PseudoElement::FirstLine,
            PseudoElementSelector::FirstLetter => PseudoElement::FirstLetter,
            PseudoElementSelector::Placeholder => PseudoElement::Placeholder,
            PseudoElementSelector::Selection => PseudoElement::Selection,
            PseudoElementSelector::Backdrop
            | PseudoElementSelector::Unrendered(_)
            | PseudoElementSelector::UnknownWebkit(_) => {
                return None;
            }
        })
    }

    pub fn name(&self) -> &str {
        match self {
            PseudoElementSelector::Before => "before",
            PseudoElementSelector::After => "after",
            PseudoElementSelector::Marker => "marker",
            PseudoElementSelector::FirstLine => "first-line",
            PseudoElementSelector::FirstLetter => "first-letter",
            PseudoElementSelector::Placeholder => "placeholder",
            PseudoElementSelector::Selection => "selection",
            PseudoElementSelector::Backdrop => "backdrop",
            PseudoElementSelector::Unrendered(n) | PseudoElementSelector::UnknownWebkit(n) => n,
        }
    }
}

/// Summary bits computed once per complex selector.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SelectorFlags(pub u16);

impl SelectorFlags {
    /// Contains `:has()` somewhere.
    pub const HAS: SelectorFlags = SelectorFlags(1 << 0);
    /// Matching can differ between two elements with the same name, id,
    /// classes, state and parent style (structural and attribute-dependent
    /// pseudo-classes, attribute selectors, sibling combinators, `:has()`):
    /// the style sharing cache must re-check it.
    pub const REVALIDATE: SelectorFlags = SelectorFlags(1 << 1);
    /// Contains `:scope` / top-level `&`.
    pub const SCOPE: SelectorFlags = SelectorFlags(1 << 2);
    /// Never matches anything (`:visited`, unknown `-webkit-` pseudo-element, ...).
    pub const NEVER: SelectorFlags = SelectorFlags(1 << 3);

    #[inline]
    pub fn contains(self, o: SelectorFlags) -> bool {
        self.0 & o.0 == o.0
    }
    #[inline]
    pub fn insert(&mut self, o: SelectorFlags) {
        self.0 |= o.0;
    }
}

/// A complex selector (§3.1), with its pseudo-element if any.
#[derive(Clone, Debug)]
pub struct ComplexSelector {
    /// Compounds right to left: `compounds[0]` is the subject.
    pub compounds: Box<[Compound]>,
    pub pseudo_element: Option<PseudoElementSelector>,
    pub specificity: Specificity,
    pub flags: SelectorFlags,
    /// Recursion depth of matching this selector (bounded by
    /// [`MAX_SELECTOR_DEPTH`]).
    pub depth: u16,
    /// Bloom-filter hashes of names some ancestor must have.
    pub ancestor_hashes: AncestorHashes,
}

/// A selector list. Cloning is cheap (`Arc`).
#[derive(Clone, Debug)]
pub struct SelectorList(pub Arc<[ComplexSelector]>);

impl SelectorList {
    pub fn new(selectors: Vec<ComplexSelector>) -> Self {
        SelectorList(Arc::from(selectors))
    }

    pub fn empty() -> Self {
        SelectorList(Arc::from(Vec::new()))
    }

    pub fn iter(&self) -> std::slice::Iter<'_, ComplexSelector> {
        self.0.iter()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The largest specificity in the list (`:is()`, `:not()`, `:has()`, `&`).
    pub fn max_specificity(&self) -> Specificity {
        self.iter()
            .map(|s| s.specificity)
            .max()
            .unwrap_or(Specificity::ZERO)
    }

    /// An identity key for caches (the list's allocation address).
    pub(crate) fn key(&self) -> usize {
        self.0.as_ptr() as usize
    }

    /// Serialize (CSSOM §6.7.1 "serialize a group of selectors").
    pub fn to_css(&self) -> String {
        let mut s = String::new();
        for (i, sel) in self.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            sel.write_css(&mut s);
        }
        s
    }

    /// Parse a selector list from text (no namespaces, no nesting context),
    /// e.g. for `querySelector` or tests.
    pub fn parse(css: &str) -> Result<SelectorList, SelectorError> {
        parse_selector_list_str(css, &SelectorParseContext::default())
    }
}

/// `@namespace` declarations in effect for a stylesheet (CSS Namespaces 3).
#[derive(Clone, Debug, Default)]
pub struct Namespaces {
    pub default: Option<Namespace>,
    /// Prefixes are case-sensitive.
    pub prefixes: HashMap<Box<str>, Namespace>,
}

impl ComplexSelector {
    /// The subject (rightmost) compound.
    pub fn subject(&self) -> Option<&Compound> {
        self.compounds.first()
    }

    /// Whether this is a relative selector (its leftmost compound is the
    /// `:has()` anchor).
    pub fn is_relative(&self) -> bool {
        self.compounds.last().is_some_and(|c| {
            c.simples
                .iter()
                .any(|s| matches!(s, Simple::RelativeAnchor))
        })
    }

    /// Serialize (CSSOM §6.7.2 "serialize a selector").
    pub fn to_css(&self) -> String {
        let mut s = String::new();
        self.write_css(&mut s);
        s
    }

    fn write_css(&self, out: &mut String) {
        let n = self.compounds.len();
        for i in (0..n).rev() {
            let Some(c) = self.compounds.get(i) else {
                continue;
            };
            let is_anchor = c
                .simples
                .iter()
                .any(|s| matches!(s, Simple::RelativeAnchor));
            if !is_anchor {
                write_compound(c, out);
            }
            if i > 0 {
                // The combinator between compound i and i-1 is stored on i-1.
                let comb = self
                    .compounds
                    .get(i - 1)
                    .and_then(|c| c.combinator)
                    .unwrap_or(Combinator::Descendant);
                let text = match comb {
                    Combinator::Descendant => " ",
                    Combinator::Child => " > ",
                    Combinator::NextSibling => " + ",
                    Combinator::LaterSibling => " ~ ",
                };
                if is_anchor {
                    out.push_str(text.trim_start());
                } else {
                    out.push_str(text);
                }
            }
        }
        if let Some(pe) = &self.pseudo_element {
            out.push_str("::");
            out.push_str(pe.name());
        }
    }

    /// Recompute flags, depth and ancestor hashes after the compounds
    /// changed (parsing, nesting resolution).
    pub(crate) fn finish(&mut self) {
        let mut flags = SelectorFlags::default();
        let mut nested_depth = 0usize;
        for c in self.compounds.iter() {
            if c.combinator.is_some_and(Combinator::is_sibling) {
                flags.insert(SelectorFlags::REVALIDATE);
            }
            for s in c.simples.iter() {
                simple_flags(s, &mut flags, &mut nested_depth);
            }
        }
        // Pseudo-elements without styles never match anything we render
        // (and are not "supported" for `@supports selector()`).
        if self
            .pseudo_element
            .as_ref()
            .is_some_and(|pe| pe.computed().is_none())
        {
            flags.insert(SelectorFlags::NEVER);
        }
        self.flags = flags;
        let depth = self.compounds.len().saturating_add(nested_depth);
        self.depth = u16::try_from(depth).unwrap_or(u16::MAX);
        self.ancestor_hashes = compute_ancestor_hashes(&self.compounds);
    }
}

fn simple_flags(s: &Simple, flags: &mut SelectorFlags, nested_depth: &mut usize) {
    let mut nested = |list: &SelectorList, flags: &mut SelectorFlags| {
        for sel in list.iter() {
            *nested_depth = (*nested_depth).max(usize::from(sel.depth));
            flags.insert(SelectorFlags(
                sel.flags.0
                    & (SelectorFlags::HAS.0 | SelectorFlags::REVALIDATE.0 | SelectorFlags::SCOPE.0),
            ));
        }
    };
    match s {
        Simple::PseudoClass(pc) => {
            use PseudoClass::*;
            match pc {
                // Content-, position-, group- or attribute-dependent:
                // elements with equal names, ids and classes can differ.
                Empty | FirstChild | LastChild | OnlyChild | FirstOfType | LastOfType
                | OnlyOfType | Checked | Default | Indeterminate | PlaceholderShown | Valid
                | Invalid | InRange | OutOfRange | AnyLink | Link | Enabled | Disabled
                | ReadOnly | ReadWrite | Required | Optional | Open | Muted => {
                    flags.insert(SelectorFlags::REVALIDATE);
                }
                Scope | Root => flags.insert(SelectorFlags::SCOPE),
                _ => {}
            }
        }
        Simple::Nth(nth) => {
            flags.insert(SelectorFlags::REVALIDATE);
            if let Some(of) = &nth.of {
                nested(of, flags);
            }
        }
        Simple::Dir(_) | Simple::Attr(_) => flags.insert(SelectorFlags::REVALIDATE),
        Simple::Is(_, list) | Simple::Not(list) => nested(list, flags),
        Simple::Has(list) => {
            flags.insert(SelectorFlags::HAS);
            flags.insert(SelectorFlags::REVALIDATE);
            nested(list, flags);
        }
        _ => {}
    }
}

/// Up to four hashes of names that must appear on ancestors (compounds
/// reached from the subject through child/descendant combinators only;
/// compounds behind a sibling combinator are siblings of an ancestor).
fn compute_ancestor_hashes(compounds: &[Compound]) -> AncestorHashes {
    let mut out = [0u32; 4];
    let mut n = 0usize;
    let mut push = |h: u32, out: &mut AncestorHashes| {
        if n < 4 && !out.contains(&h) {
            if let Some(slot) = out.get_mut(n) {
                *slot = h;
            }
            n += 1;
        }
    };
    // Ids and classes are more selective than tag names: two passes.
    for pass in 0..2 {
        for i in 1..compounds.len() {
            // The combinator to the right of compound i is stored on i-1.
            let is_ancestor = compounds
                .get(i - 1)
                .and_then(|c| c.combinator)
                .is_some_and(|c| matches!(c, Combinator::Child | Combinator::Descendant));
            if !is_ancestor {
                continue;
            }
            let Some(c) = compounds.get(i) else { continue };
            for s in c.simples.iter() {
                match (pass, s) {
                    (0, Simple::Id(a) | Simple::Class(a)) => push(hash_name(a), &mut out),
                    (1, Simple::LocalName { lower, .. }) => push(hash_name(lower), &mut out),
                    _ => {}
                }
            }
        }
    }
    // `:is()`/`:where()`/`&` with a single selector, in any compound: the
    // element matching that compound is the subject, an ancestor of it,
    // or a sibling of one of those, so the inner selector's own ancestors
    // are ancestors of the subject too (`:is(.missing div)` is rejected
    // by the filter instead of walking a deep ancestor chain).
    for c in compounds {
        for s in c.simples.iter() {
            if let Simple::Is(_, list) = s
                && let [inner] = &*list.0
            {
                for &h in inner.ancestor_hashes.iter().filter(|&&h| h != 0) {
                    push(h, &mut out);
                }
            }
        }
    }
    out
}

fn write_ident(s: &str, out: &mut String) {
    let tokens = [crate::syntax::Token::Ident(Arc::from(s))];
    out.push_str(&crate::syntax::serialize_tokens(&tokens));
}

fn write_string(s: &str, out: &mut String) {
    let tokens = [crate::syntax::Token::String(Arc::from(s))];
    out.push_str(&crate::syntax::serialize_tokens(&tokens));
}

fn write_compound(c: &Compound, out: &mut String) {
    let start = out.len();
    for s in c.simples.iter() {
        write_simple(s, out);
    }
    if out.len() == start {
        out.push('*');
    }
}

fn write_simple(s: &Simple, out: &mut String) {
    match s {
        Simple::LocalName { name, .. } => write_ident(name, out),
        Simple::Namespace(ns) => {
            // Serialized as a prefix-less constraint; the prefix is not kept.
            if *ns == Namespace::None {
                out.push('|');
            }
        }
        Simple::Id(id) => {
            out.push('#');
            write_ident(id, out);
        }
        Simple::Class(c) => {
            out.push('.');
            write_ident(c, out);
        }
        Simple::Attr(a) => {
            out.push('[');
            match &a.ns {
                AttrNamespace::Any => out.push_str("*|"),
                AttrNamespace::None => {}
                AttrNamespace::Is(ns) => {
                    let _ = write!(out, "{}|", ns.url());
                }
            }
            write_ident(&a.local, out);
            let op = match a.op {
                AttrOperator::Exists => "",
                AttrOperator::Equals => "=",
                AttrOperator::Includes => "~=",
                AttrOperator::DashMatch => "|=",
                AttrOperator::Prefix => "^=",
                AttrOperator::Suffix => "$=",
                AttrOperator::Substring => "*=",
            };
            if a.op != AttrOperator::Exists {
                out.push_str(op);
                write_string(&a.value, out);
                match a.case {
                    AttrCase::Insensitive => out.push_str(" i"),
                    AttrCase::Sensitive | AttrCase::HtmlLegacy => {}
                }
            }
            out.push(']');
        }
        Simple::PseudoClass(pc) => {
            out.push(':');
            out.push_str(pc.name());
        }
        Simple::Nth(nth) => {
            let name = match nth.kind {
                NthKind::Child => "nth-child",
                NthKind::LastChild => "nth-last-child",
                NthKind::OfType => "nth-of-type",
                NthKind::LastOfType => "nth-last-of-type",
            };
            let _ = write!(out, ":{name}(");
            write_anb(nth.a, nth.b, out);
            if let Some(of) = &nth.of {
                out.push_str(" of ");
                out.push_str(&of.to_css());
            }
            out.push(')');
        }
        Simple::Is(kind, list) => match kind {
            IsKind::Is => {
                let _ = write!(out, ":is({})", list.to_css());
            }
            IsKind::Where => {
                let _ = write!(out, ":where({})", list.to_css());
            }
            IsKind::Nesting => out.push('&'),
        },
        Simple::Not(list) => {
            let _ = write!(out, ":not({})", list.to_css());
        }
        Simple::Has(list) => {
            let _ = write!(out, ":has({})", list.to_css());
        }
        Simple::Lang(ranges) => {
            out.push_str(":lang(");
            for (i, r) in ranges.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_string(r, out);
            }
            out.push(')');
        }
        Simple::Dir(d) => {
            let d = match d {
                Some(TextDirection::Ltr) => "ltr",
                Some(TextDirection::Rtl) => "rtl",
                None => "unknown",
            };
            let _ = write!(out, ":dir({d})");
        }
        Simple::RelativeAnchor => {}
        Simple::Never(text) => out.push_str(text),
    }
}

/// CSSOM §6.7.1 serialization of `An+B`.
fn write_anb(a: i32, b: i32, out: &mut String) {
    match (a, b) {
        (0, b) => {
            let _ = write!(out, "{b}");
        }
        (a, b) => {
            match a {
                1 => out.push('n'),
                -1 => out.push_str("-n"),
                a => {
                    let _ = write!(out, "{a}n");
                }
            }
            if b > 0 {
                let _ = write!(out, "+{b}");
            } else if b < 0 {
                let _ = write!(out, "{b}");
            }
        }
    }
}

/// HTML §4.16.2: attributes whose values are matched ASCII
/// case-insensitively on HTML elements (absent an `s` flag).
pub(crate) fn is_html_case_insensitive_attribute(lower_name: &str) -> bool {
    const LIST: &[&str] = &[
        "accept",
        "accept-charset",
        "align",
        "alink",
        "axis",
        "bgcolor",
        "charset",
        "checked",
        "clear",
        "codetype",
        "color",
        "compact",
        "declare",
        "defer",
        "dir",
        "direction",
        "disabled",
        "enctype",
        "face",
        "frame",
        "hreflang",
        "http-equiv",
        "lang",
        "language",
        "link",
        "media",
        "method",
        "multiple",
        "nohref",
        "noresize",
        "noshade",
        "nowrap",
        "readonly",
        "rel",
        "rev",
        "rules",
        "scope",
        "scrolling",
        "selected",
        "shape",
        "target",
        "text",
        "type",
        "valign",
        "valuetype",
        "vlink",
    ];
    LIST.binary_search(&lower_name).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specificity_packing() {
        let s = Specificity::new(1, 2, 3);
        assert_eq!((s.ids(), s.classes(), s.types()), (1, 2, 3));
        assert!(Specificity::new(0, 0, 1000) < Specificity::new(0, 1, 0));
        assert!(Specificity::new(0, 1023, 1023) < Specificity::new(1, 0, 0));
        let big = Specificity::new(5000, 5000, 5000);
        assert_eq!((big.ids(), big.classes(), big.types()), (1023, 1023, 1023));
        assert_eq!(big.plus(big), big);
    }

    #[test]
    fn html_list_is_sorted() {
        assert!(is_html_case_insensitive_attribute("type"));
        assert!(is_html_case_insensitive_attribute("accept"));
        assert!(is_html_case_insensitive_attribute("vlink"));
        assert!(!is_html_case_insensitive_attribute("class"));
        assert!(!is_html_case_insensitive_attribute("href"));
    }

    #[test]
    fn nth_index() {
        let nth = |a, b| NthSelector {
            kind: NthKind::Child,
            a,
            b,
            of: None,
        };
        let odd = nth(2, 1);
        assert!(odd.matches_index(1) && odd.matches_index(3) && !odd.matches_index(2));
        let first3 = nth(-1, 3);
        assert!(first3.matches_index(1) && first3.matches_index(3) && !first3.matches_index(4));
        let exact = nth(0, 5);
        assert!(exact.matches_index(5) && !exact.matches_index(4));
        let all = nth(1, 0);
        assert!(all.matches_index(1) && all.matches_index(100));
        let extreme = nth(i32::MIN, i32::MAX);
        assert!(extreme.matches_index(i32::MAX));
        assert!(!extreme.matches_index(1));
    }
}
