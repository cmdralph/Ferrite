//! CSSOM value serialization and the declaration-block object model
//! (CSSOM §6.6–§6.7, §9), for `element.style` and `getComputedStyle`.
//!
//! | Need | API |
//! |---|---|
//! | `style` attribute / `cssText` | [`StyleDeclaration::parse`], [`StyleDeclaration::css_text`] |
//! | `getPropertyValue`, `getPropertyPriority` | [`StyleDeclaration::property_value`], [`StyleDeclaration::property_priority`] |
//! | `setProperty`, `removeProperty` | [`StyleDeclaration::set_property`], [`StyleDeclaration::remove_property`] |
//! | `item(i)`, `length` | [`StyleDeclaration::item`], [`StyleDeclaration::len`] |
//! | IDL attribute names (`marginTop`, ...) | [`property_names`] |
//! | `getComputedStyle` | [`resolved_property_names`], [`resolved_value`], [`needs_layout`], [`UsedValues`] |
//!
//! # Model
//!
//! A [`StyleDeclaration`] holds longhand and custom property declarations in
//! declaration order, one per property. A shorthand expands to its longhands
//! (CSSOM 6.7.2: an omitted part is reset to its initial value) and is
//! recomposed on reading: [`StyleDeclaration::property_value`] on a
//! shorthand collapses the longhands as browsers do, or yields `""` when
//! they cannot be expressed together.
//!
//! Values the style system stores typed ([`crate::properties::longhands::Specified`])
//! serialize canonically ([`specified`]). Values it only validates (the
//! `Specified::Unstored` longhands, such as `transition-duration` or
//! `column-count`) keep their component values and serialize normalised
//! ([`tokens`]). A longhand declared through a shorthand whose tokens cannot
//! be split per longhand reads as `""`; the shorthand reads back as written.

mod initial;
mod resolved;
#[cfg(test)]
mod round_trip;
mod shorthands;
mod specified;
#[cfg(test)]
mod tests;
mod tokens;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use crate::parser::{parse_component_values, parse_declaration_list};
use crate::properties::longhands::{L, Specified};
use crate::properties::shorthands::{SHORTHANDS, Sh};
use crate::properties::{
    CssWideKeyword, DeclaredValue, ParserContext, PropId, PropertyDeclaration, SpecifiedValue,
    all_longhands, lookup,
};
use crate::syntax::{ComponentValue, RawDeclaration, Token};

pub use resolved::{UsedValues, needs_layout, resolved_property_names, resolved_value};

/// The name of a declared property.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Name {
    Longhand(L),
    Custom(Arc<str>),
}

impl Name {
    fn as_str(&self) -> &str {
        match self {
            Name::Longhand(l) => l.name(),
            Name::Custom(n) => n,
        }
    }
}

/// How a declaration's value is held.
#[derive(Clone, Debug)]
enum Stored {
    /// A typed specified value; `text` is its serialization.
    Typed(Arc<SpecifiedValue>),
    /// Component values of a value the style system does not store, or a
    /// custom property's tokens; `text` is their normalised text.
    Tokens,
    /// A CSS-wide keyword.
    Wide(CssWideKeyword),
    /// A value with `var()`/`env()`, parsed when computed. `text` is the
    /// original tokens when declared on this longhand, empty when it came
    /// from a shorthand (a pending-substitution value).
    Pending,
    /// A longhand of a shorthand whose tokens could not be split for it.
    Opaque,
}

/// The shorthand declaration that set a group of longhands, kept for
/// shorthands whose parts cannot be recomposed and for `var()`.
#[derive(Debug)]
struct Source {
    shorthand: PropId,
    text: String,
}

#[derive(Clone, Debug)]
struct Entry {
    name: Name,
    stored: Stored,
    text: Arc<str>,
    important: bool,
    source: Option<Arc<Source>>,
}

impl Entry {
    /// Whether replacing `self` by `other` changes nothing observable.
    fn same_as(&self, other: &Entry) -> bool {
        let kind = |e: &Entry| match &e.stored {
            Stored::Typed(_) => 0,
            Stored::Tokens => 1,
            Stored::Wide(k) => 2 + *k as u8,
            Stored::Pending => 10,
            Stored::Opaque => 11,
        };
        let typed_equal = match (&self.stored, &other.stored) {
            (Stored::Typed(a), Stored::Typed(b)) => a.value == b.value,
            _ => true,
        };
        kind(self) == kind(other)
            && typed_equal
            && self.important == other.important
            && self.text == other.text
            && match self.stored {
                Stored::Pending | Stored::Opaque => {
                    self.source.as_ref().map(|s| (&s.text, s.shorthand))
                        == other.source.as_ref().map(|s| (&s.text, s.shorthand))
                }
                _ => true,
            }
    }
}

/// The declarations of a style attribute (CSSOM 6.6 `CSSStyleDeclaration`).
#[derive(Clone, Debug, Default)]
pub struct StyleDeclaration {
    entries: Vec<Entry>,
    /// Position of each name in `entries`, built once the block is large.
    index: Option<HashMap<Name, usize>>,
}

/// Blocks above this many declarations use a hash index.
const INDEX_THRESHOLD: usize = 24;

/// A longhand's initial value: how it is stored and its text.
type Initial = Option<(Stored, Arc<str>)>;

/// Initial values as stored values, built once.
static INITIALS: LazyLock<Vec<Initial>> = LazyLock::new(|| {
    let cx = ParserContext::default();
    crate::properties::longhands::ALL
        .iter()
        .map(|l| {
            let text = initial::initial_text(*l);
            let values = parse_component_values(text);
            let parsed = crate::properties::parse_value(PropId::Longhand(*l), &values, &cx)?;
            let (_, v) = parsed.into_iter().next()?;
            match v? {
                Specified::Unstored => Some((Stored::Tokens, Arc::from(text))),
                other => {
                    let t = specified::serialize(&other)?;
                    Some((
                        Stored::Typed(Arc::new(SpecifiedValue { value: other })),
                        Arc::from(t),
                    ))
                }
            }
        })
        .collect()
});

fn initial_entry(l: L, important: bool, source: Option<Arc<Source>>) -> Entry {
    match INITIALS.get(l as usize).and_then(|e| e.clone()) {
        Some((stored, text)) => Entry {
            name: Name::Longhand(l),
            stored,
            text,
            important,
            source,
        },
        None => Entry {
            name: Name::Longhand(l),
            stored: Stored::Wide(CssWideKeyword::Initial),
            text: Arc::from("initial"),
            important,
            source,
        },
    }
}

fn wide_keyword(kw: CssWideKeyword) -> &'static str {
    match kw {
        CssWideKeyword::Initial => "initial",
        CssWideKeyword::Inherit => "inherit",
        CssWideKeyword::Unset => "unset",
        CssWideKeyword::Revert => "revert",
        CssWideKeyword::RevertLayer => "revert-layer",
    }
}

/// Resolve a property name the way the CSSOM does: custom properties are
/// case-sensitive, others are ASCII case-insensitive.
fn resolve_name(property: &str) -> Option<PropKind> {
    if property.starts_with("--") {
        return Some(PropKind::Custom(Arc::from(property)));
    }
    match lookup(property)? {
        PropId::Longhand(l) => Some(PropKind::Longhand(l)),
        other => Some(PropKind::Shorthand(other)),
    }
}

enum PropKind {
    Custom(Arc<str>),
    Longhand(L),
    Shorthand(PropId),
}

/// The longhands of a shorthand (or `all`).
fn longhands_of(id: PropId) -> Vec<L> {
    match id {
        PropId::Shorthand(sh) => sh.longhands().to_vec(),
        PropId::All => all_longhands().collect(),
        PropId::Longhand(l) => vec![l],
    }
}

/// How a declaration list interacts with what is already there.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Parsing a style attribute: an earlier `!important` declaration wins
    /// over a later normal one.
    Parse,
    /// `setProperty`: replace.
    Set,
}

impl StyleDeclaration {
    /// Parse the declarations of a style attribute or `cssText` (CSSOM 6.6;
    /// CSS Syntax 3 §5.4.5). Invalid declarations are dropped; later
    /// declarations override earlier ones except where the earlier one is
    /// `!important`.
    pub fn parse(css: &str, cx: &ParserContext) -> Self {
        let mut out = StyleDeclaration::default();
        for raw in parse_declaration_list(css) {
            if let Some(entries) = declaration_entries(&raw, cx) {
                out.apply(entries, Mode::Parse);
            }
        }
        out
    }

    /// Number of declarations (`CSSStyleDeclaration.length`).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The name of the `index`th declaration: a longhand or custom
    /// property, in declaration order.
    pub fn item(&self, index: usize) -> Option<&str> {
        self.entries.get(index).map(|e| e.name.as_str())
    }

    /// CSSOM 6.6.1 `getPropertyValue`: the serialization of a longhand, a
    /// shorthand (CSSOM 6.7.2) or a custom property; `""` when absent.
    pub fn property_value(&self, property: &str) -> String {
        match resolve_name(property) {
            None => String::new(),
            Some(PropKind::Custom(n)) => self
                .get(&Name::Custom(n))
                .map(|e| e.text.to_string())
                .unwrap_or_default(),
            Some(PropKind::Longhand(l)) => self
                .get(&Name::Longhand(l))
                .map(|e| e.text.to_string())
                .unwrap_or_default(),
            Some(PropKind::Shorthand(id)) => self.shorthand_value(id).unwrap_or_default(),
        }
    }

    /// CSSOM 6.6.1 `getPropertyPriority`: `"important"` when the property
    /// (all of a shorthand's longhands) is important.
    pub fn property_priority(&self, property: &str) -> &'static str {
        let important = match resolve_name(property) {
            None => false,
            Some(PropKind::Custom(n)) => self.get(&Name::Custom(n)).is_some_and(|e| e.important),
            Some(PropKind::Longhand(l)) => {
                self.get(&Name::Longhand(l)).is_some_and(|e| e.important)
            }
            Some(PropKind::Shorthand(id)) => {
                let ls = longhands_of(id);
                !ls.is_empty()
                    && ls
                        .iter()
                        .all(|l| self.get(&Name::Longhand(*l)).is_some_and(|e| e.important))
            }
        };
        if important { "important" } else { "" }
    }

    /// CSSOM 6.6.1 `setProperty` after the empty-value case: parse `value`
    /// for `property` and set it (and its longhands, for a shorthand).
    /// `false` when nothing changed: an unknown property, a value that does
    /// not parse, or the same value and priority as before. An empty (or
    /// whitespace-only) value removes the property, as the IDL does.
    pub fn set_property(
        &mut self,
        property: &str,
        value: &str,
        important: bool,
        cx: &ParserContext,
    ) -> bool {
        let Some(kind) = resolve_name(property) else {
            return false;
        };
        let name: Arc<str> = match &kind {
            PropKind::Custom(n) => Arc::clone(n),
            PropKind::Longhand(l) => Arc::from(l.name()),
            PropKind::Shorthand(PropId::Shorthand(sh)) => Arc::from(sh.name()),
            PropKind::Shorthand(_) => Arc::from("all"),
        };
        let values = parse_component_values(value);
        if values.iter().all(ComponentValue::is_whitespace) {
            return self.remove_property(property);
        }
        if !is_valid_value(&values, matches!(kind, PropKind::Custom(_))) {
            return false;
        }
        let raw = RawDeclaration {
            name,
            value: values,
            important,
            line: 0,
        };
        match declaration_entries(&raw, cx) {
            Some(entries) => self.apply(entries, Mode::Set),
            None => false,
        }
    }

    /// CSSOM 6.6.1 `removeProperty`: remove a longhand or custom property,
    /// or every longhand of a shorthand. Whether anything was removed.
    pub fn remove_property(&mut self, property: &str) -> bool {
        let names: Vec<Name> = match resolve_name(property) {
            None => return false,
            Some(PropKind::Custom(n)) => vec![Name::Custom(n)],
            Some(PropKind::Longhand(l)) => vec![Name::Longhand(l)],
            Some(PropKind::Shorthand(id)) => {
                longhands_of(id).into_iter().map(Name::Longhand).collect()
            }
        };
        let doomed: HashSet<&Name> = names.iter().collect();
        let before = self.entries.len();
        self.entries.retain(|e| !doomed.contains(&e.name));
        if self.entries.len() == before {
            return false;
        }
        self.index = None;
        true
    }

    /// CSSOM 6.7.2 "serialize a CSS declaration block": declarations whose
    /// longhands make up a shorthand are collapsed into it.
    pub fn css_text(&self) -> String {
        let mut out = String::new();
        let mut done: HashSet<&Name> = HashSet::new();
        let all_n = all_longhands().count();
        for e in &self.entries {
            if done.contains(&e.name) {
                continue;
            }
            let mut written = false;
            if let Name::Longhand(l) = e.name {
                // `all` first, then shorthands from the most longhands down.
                let mut candidates: Vec<PropId> = Vec::new();
                if self.entries.len() >= all_n && all_longhands().any(|a| a == l) {
                    candidates.push(PropId::All);
                }
                candidates.extend(shorthands_of(l).iter().map(|s| PropId::Shorthand(*s)));
                for id in candidates {
                    let ls = longhands_of(id);
                    let Some(parts) = ls
                        .iter()
                        .map(|l| self.get(&Name::Longhand(*l)))
                        .collect::<Option<Vec<&Entry>>>()
                    else {
                        continue;
                    };
                    let imp = parts.first().is_some_and(|p| p.important);
                    if parts.iter().any(|p| p.important != imp) {
                        continue;
                    }
                    let Some(value) = self.shorthand_value(id).filter(|v| !v.is_empty()) else {
                        continue;
                    };
                    let sname = match id {
                        PropId::Shorthand(sh) => sh.name(),
                        _ => "all",
                    };
                    push_declaration(&mut out, sname, &value, imp);
                    for p in parts {
                        done.insert(&p.name);
                    }
                    written = true;
                    break;
                }
            }
            if !written {
                if matches!(e.stored, Stored::Pending | Stored::Opaque) && e.text.is_empty() {
                    // A longhand of a shorthand that could not be recomposed:
                    // browsers omit it (the shorthand's own text is not a
                    // declaration of this longhand).
                    if let Some(src) = &e.source
                        && let Some(first) = self.first_of_source(src)
                        && std::ptr::eq(first, e)
                    {
                        let sname = match src.shorthand {
                            PropId::Shorthand(sh) => sh.name(),
                            _ => "all",
                        };
                        push_declaration(&mut out, sname, &src.text, e.important);
                    }
                } else {
                    push_declaration(&mut out, e.name.as_str(), &e.text, e.important);
                }
                done.insert(&e.name);
            }
        }
        out
    }

    // --- internals ---------------------------------------------------------

    fn find(&self, name: &Name) -> Option<usize> {
        match &self.index {
            Some(ix) => ix.get(name).copied(),
            None => self.entries.iter().position(|e| &e.name == name),
        }
    }

    fn get(&self, name: &Name) -> Option<&Entry> {
        self.find(name).and_then(|i| self.entries.get(i))
    }

    fn first_of_source(&self, src: &Arc<Source>) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|e| e.source.as_ref().is_some_and(|s| Arc::ptr_eq(s, src)))
    }

    /// Set or append `entries`; whether anything changed.
    fn apply(&mut self, entries: Vec<Entry>, mode: Mode) -> bool {
        let mut changed = false;
        for e in entries {
            match self.find(&e.name) {
                Some(i) => {
                    let Some(old) = self.entries.get(i) else {
                        continue;
                    };
                    if mode == Mode::Parse && old.important && !e.important {
                        continue;
                    }
                    if old.same_as(&e) {
                        continue;
                    }
                    if let Some(slot) = self.entries.get_mut(i) {
                        *slot = e;
                        changed = true;
                    }
                }
                None => {
                    if self.index.is_none() && self.entries.len() >= INDEX_THRESHOLD {
                        self.index = Some(
                            self.entries
                                .iter()
                                .enumerate()
                                .map(|(i, e)| (e.name.clone(), i))
                                .collect(),
                        );
                    }
                    if let Some(ix) = &mut self.index {
                        ix.insert(e.name.clone(), self.entries.len());
                    }
                    self.entries.push(e);
                    changed = true;
                }
            }
        }
        changed
    }

    /// CSSOM 6.7.2: the value of a shorthand, `None` when it cannot be
    /// expressed.
    fn shorthand_value(&self, id: PropId) -> Option<String> {
        let ls = longhands_of(id);
        let parts: Vec<&Entry> = ls
            .iter()
            .map(|l| self.get(&Name::Longhand(*l)))
            .collect::<Option<Vec<_>>>()?;
        let first = *parts.first()?;
        if parts.iter().any(|p| p.important != first.important) {
            return None;
        }
        // CSS-wide keywords: all the same, or not expressible.
        let wide: Vec<Option<CssWideKeyword>> = parts
            .iter()
            .map(|p| match p.stored {
                Stored::Wide(k) => Some(k),
                _ => None,
            })
            .collect();
        if wide.iter().any(Option::is_some) {
            let k = wide.first().copied().flatten()?;
            return wide
                .iter()
                .all(|w| *w == Some(k))
                .then(|| wide_keyword(k).to_string());
        }
        let source_text = || {
            let src = first.source.as_ref()?;
            let same = parts
                .iter()
                .all(|p| p.source.as_ref().is_some_and(|s| Arc::ptr_eq(s, src)));
            (same && src.shorthand == id).then(|| src.text.clone())
        };
        if parts
            .iter()
            .any(|p| matches!(p.stored, Stored::Pending | Stored::Opaque))
        {
            return source_text();
        }
        let PropId::Shorthand(sh) = id else {
            return None;
        };
        let texts: Vec<&str> = parts.iter().map(|p| &*p.text).collect();
        shorthands::compose(sh, &texts, true).or_else(source_text)
    }
}

fn push_declaration(out: &mut String, name: &str, value: &str, important: bool) {
    if !out.is_empty() {
        out.push(' ');
    }
    out.push_str(name);
    out.push_str(": ");
    out.push_str(value);
    if important {
        out.push_str(" !important");
    }
    out.push(';');
}

/// Shorthands containing `l`, most longhands first, excluding the legacy
/// aliases that browsers never serialize into.
fn shorthands_of(l: L) -> &'static [Sh] {
    static MAP: LazyLock<Vec<Vec<Sh>>> = LazyLock::new(|| {
        let mut m: Vec<Vec<Sh>> = vec![Vec::new(); crate::properties::longhands::COUNT];
        for (sh, _, ls) in SHORTHANDS {
            if matches!(
                sh,
                Sh::PageBreakBefore
                    | Sh::PageBreakAfter
                    | Sh::PageBreakInside
                    | Sh::WebkitBoxOrient
                    | Sh::WebkitBoxAlign
                    | Sh::WebkitBoxPack
                    | Sh::WebkitBoxFlex
                    | Sh::WebkitBoxOrdinalGroup
            ) {
                continue;
            }
            for l in *ls {
                if let Some(v) = m.get_mut(*l as usize) {
                    v.push(*sh);
                }
            }
        }
        for v in &mut m {
            v.sort_by_key(|s| std::cmp::Reverse(s.longhands().len()));
        }
        m
    });
    MAP.get(l as usize).map_or(&[], Vec::as_slice)
}

/// Reject values `setProperty` must not accept: a top-level `!important`,
/// semicolons, bad strings and urls, unbalanced closers.
fn is_valid_value(values: &[ComponentValue], custom: bool) -> bool {
    let bad = |t: &Token| {
        matches!(
            t,
            Token::Semicolon
                | Token::BadString
                | Token::BadUrl
                | Token::CloseParen
                | Token::CloseSquare
                | Token::CloseCurly
        )
    };
    if values
        .iter()
        .any(|v| matches!(v, ComponentValue::Token(t) if bad(t)))
    {
        return false;
    }
    // A trailing `!important` is not part of a value.
    let sig: Vec<&ComponentValue> = values.iter().filter(|v| !v.is_whitespace()).collect();
    let ends_important = matches!(
        sig.as_slice(),
        [.., ComponentValue::Token(Token::Delim('!')), ComponentValue::Token(Token::Ident(i))]
            if i.eq_ignore_ascii_case("important")
    );
    let _ = custom;
    !ends_important
}

/// Turn a parsed declaration into declaration entries (`None`: invalid).
fn declaration_entries(raw: &RawDeclaration, cx: &ParserContext) -> Option<Vec<Entry>> {
    let decls = crate::properties::parse_declaration(raw, cx).ok()?;
    let id = if raw.name.starts_with("--") {
        None
    } else {
        Some(lookup(&raw.name)?)
    };
    let whole_wide = CssWideKeyword::from_values(&raw.value).is_some();
    let source = match id {
        Some(PropId::Shorthand(sh)) => Some(Arc::new(Source {
            shorthand: PropId::Shorthand(sh),
            text: if whole_wide {
                tokens::shorthand_text(&raw.value)
            } else if crate::properties::custom::contains_var(&raw.value) {
                tokens::trimmed_text(&raw.value)
            } else {
                tokens::shorthand_text(&raw.value)
            },
        })),
        Some(PropId::All) => Some(Arc::new(Source {
            shorthand: PropId::All,
            text: tokens::shorthand_text(&raw.value),
        })),
        _ => None,
    };
    // Token-level splits of shorthands whose longhands are not stored.
    let split: Option<Vec<(L, String)>> = match id {
        Some(PropId::Shorthand(sh)) if !whole_wide => shorthands::split_unstored(sh, &raw.value),
        _ => None,
    };
    let mut out = Vec::with_capacity(decls.len());
    for d in decls {
        match d {
            PropertyDeclaration::Custom {
                name,
                value,
                keyword,
            } => {
                let (stored, text) = match (keyword, value) {
                    (Some(k), _) => (Stored::Wide(k), wide_keyword(k).to_string()),
                    (None, Some(v)) => (Stored::Tokens, tokens::trimmed_text(&v)),
                    (None, None) => (Stored::Tokens, String::new()),
                };
                out.push(Entry {
                    name: Name::Custom(name),
                    stored,
                    text: Arc::from(text),
                    important: raw.important,
                    source: None,
                });
            }
            PropertyDeclaration::Longhand { id: lid, value } => {
                let l = L::from_index(lid.0)?;
                let from_shorthand = source.is_some();
                let e = match value {
                    DeclaredValue::Value(sv) => match &sv.value {
                        Specified::Unstored => {
                            let (stored, text) = if from_shorthand {
                                match split
                                    .as_ref()
                                    .and_then(|s| s.iter().find(|(sl, _)| *sl == l))
                                {
                                    Some((_, t)) => (Stored::Tokens, t.clone()),
                                    None => (Stored::Opaque, String::new()),
                                }
                            } else {
                                (Stored::Tokens, tokens::normalized_text(&raw.value, l))
                            };
                            Entry {
                                name: Name::Longhand(l),
                                stored,
                                text: Arc::from(text),
                                important: raw.important,
                                source: source.clone(),
                            }
                        }
                        typed => {
                            let text = specified::serialize(typed)?;
                            Entry {
                                name: Name::Longhand(l),
                                stored: Stored::Typed(sv),
                                text: Arc::from(text),
                                important: raw.important,
                                source: source.clone(),
                            }
                        }
                    },
                    DeclaredValue::CssWide(kw) => {
                        if whole_wide {
                            Entry {
                                name: Name::Longhand(l),
                                stored: Stored::Wide(kw),
                                text: Arc::from(wide_keyword(kw)),
                                important: raw.important,
                                source: source.clone(),
                            }
                        } else {
                            // A part the shorthand left out: its initial value.
                            initial_entry(l, raw.important, source.clone())
                        }
                    }
                    DeclaredValue::WithVariables(_) => Entry {
                        name: Name::Longhand(l),
                        stored: Stored::Pending,
                        text: Arc::from(if from_shorthand {
                            String::new()
                        } else {
                            tokens::trimmed_text(&raw.value)
                        }),
                        important: raw.important,
                        source: source.clone(),
                    },
                };
                out.push(e);
            }
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Property names
// ---------------------------------------------------------------------------

/// CSSOM §2.1 "serialize an identifier" (`CSS.escape()`): `ident` as an
/// identifier that tokenizes back to the same string.
pub fn escape_identifier(ident: &str) -> String {
    let mut out = String::with_capacity(ident.len());
    crate::syntax::serialize_ident(ident, &mut out);
    out
}

/// Every supported property name and alias (lower case, dashed), for the
/// `CSSStyleDeclaration` IDL attributes: longhands, shorthands, `all` and
/// legacy aliases (`word-wrap`, `-webkit-transform`, ...). Custom properties
/// are not listed.
pub fn property_names() -> &'static [&'static str] {
    static NAMES: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
        let mut v: Vec<&'static str> = crate::properties::longhands::NAMES.to_vec();
        v.extend(SHORTHANDS.iter().map(|(_, n, _)| *n));
        v.push("all");
        v.extend(
            crate::properties::alias_names().filter(|n| crate::properties::lookup(n).is_some()),
        );
        v.sort_unstable();
        v.dedup();
        v
    });
    NAMES.as_slice()
}
