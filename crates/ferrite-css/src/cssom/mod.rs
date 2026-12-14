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

use crate::parser::{
    parse_component_values, parse_declaration_list, parse_declaration_list_with_text,
};
use crate::properties::longhands::{L, Specified, to_physical};
use crate::properties::shorthands::{SHORTHANDS, Sh};
use crate::properties::{
    CssWideKeyword, DeclaredValue, ParserContext, PropId, PropertyDeclaration, SpecifiedValue,
    all_longhands, lookup,
};
use crate::syntax::{ComponentValue, RawDeclaration, Token};
use crate::values::{Direction, WritingMode};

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
    /// Declaration order: ascending along `StyleDeclaration::entries`, set
    /// when the entry is appended, kept when it is replaced in place.
    seq: u64,
    /// The initial value a shorthand filled in for a part it left out (as
    /// against a part the author wrote, which may equal the initial value).
    implicit: bool,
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
    /// The [`Entry::seq`] of each name, built once the block is large. A
    /// sequence number stays valid when entries before it are removed, so a
    /// removal does not invalidate the index; the position is a binary
    /// search over the (sorted) sequence numbers.
    index: Option<HashMap<Name, u64>>,
    /// The sequence number of the next appended entry.
    next_seq: u64,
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
            seq: 0,
            implicit: true,
        },
        None => Entry {
            name: Name::Longhand(l),
            stored: Stored::Wide(CssWideKeyword::Initial),
            text: Arc::from("initial"),
            important,
            source,
            seq: 0,
            implicit: true,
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
        let cx = &as_written(cx);
        let mut out = StyleDeclaration::default();
        for (raw, text) in parse_declaration_list_with_text(css) {
            if let Some(entries) = declaration_entries(&raw, text.as_deref(), cx) {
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
    /// not parse, or the same value and priority as before. An empty value
    /// removes the property; a whitespace-only one is a value like any
    /// other (an empty custom property, or invalid).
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
        let cx = &as_written(cx);
        let name: Arc<str> = match &kind {
            PropKind::Custom(n) => Arc::clone(n),
            PropKind::Longhand(l) => Arc::from(l.name()),
            PropKind::Shorthand(PropId::Shorthand(sh)) => Arc::from(sh.name()),
            PropKind::Shorthand(_) => Arc::from("all"),
        };
        if value.is_empty() {
            return self.remove_property(property);
        }
        let values = parse_component_values(value);
        if !is_valid_value(&values, matches!(kind, PropKind::Custom(_))) {
            return false;
        }
        let raw = RawDeclaration {
            name,
            value: values,
            important,
            line: 0,
        };
        let text = matches!(kind, PropKind::Custom(_))
            .then(|| value.trim_matches([' ', '\t', '\n', '\r', '\x0C']));
        match declaration_entries(&raw, text, cx) {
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
        // Sequence numbers do not move when entries go: only the names do.
        if let Some(ix) = &mut self.index {
            for n in &names {
                ix.remove(n);
            }
        }
        true
    }

    /// CSSOM 6.7.2 "serialize a CSS declaration block": declarations whose
    /// longhands make up a shorthand are collapsed into it.
    ///
    /// A shorthand that could not be recomposed (`var()`, an unsplit
    /// shorthand) is written as the author wrote it, at the first
    /// declaration of a longhand it covers and before anything that
    /// overrides one of its longhands. A longhand removed from the block
    /// afterwards is written as `<longhand>: revert-layer` right behind it,
    /// with the shorthand's importance: the style attribute is a cascade
    /// layer of its own, so that rolls it back to what it was before the
    /// attribute, which is what removing it means. Where the block also
    /// declares the longhand's logical or physical counterpart before the
    /// shorthand, removing it uncovers that one, so the counterpart's value
    /// is written instead. No text says this for every writing mode: the
    /// counterpart is the one of horizontal left-to-right text. A block
    /// parsed from the result holds these declarations where the removed
    /// longhand read `""`.
    pub fn css_text(&self) -> String {
        let live = self.live_sources();
        let mut w = CssTextWriter {
            out: String::new(),
            done: HashSet::new(),
            deferred: live
                .iter()
                .filter_map(|l| l.anchor.map(|a| (a, l)))
                .flat_map(|(a, l)| l.members.iter().filter(move |m| **m != a))
                .copied()
                .collect(),
            live,
        };
        let all_n = all_longhands().count();
        let mut all_failed = self.entries.len() < all_n;
        for e in &self.entries {
            if w.done.contains(&e.name) || w.deferred.contains(&e.name) {
                continue;
            }
            let l = match &e.name {
                Name::Custom(n) => {
                    push_declaration(&mut w.out, &escape_identifier(n), &e.text, e.important);
                    continue;
                }
                Name::Longhand(l) => *l,
            };
            w.flush(&[l]);
            if w.done.contains(&e.name) {
                continue;
            }
            // `all` first, then shorthands from the most longhands down.
            let mut candidates: Vec<PropId> = Vec::new();
            if !all_failed && is_in_all(l) {
                candidates.push(PropId::All);
            }
            candidates.extend(shorthands_of(l).iter().map(|s| PropId::Shorthand(*s)));
            let mut written = false;
            for id in candidates {
                let ls = longhands_of(id);
                let parts = ls
                    .iter()
                    .map(|l| self.get(&Name::Longhand(*l)))
                    .collect::<Option<Vec<&Entry>>>();
                let value = parts.as_deref().and_then(|parts| {
                    let imp = parts.first()?.important;
                    if parts.iter().any(|p| p.important != imp) || self.interleaved(id, parts) {
                        return None;
                    }
                    self.shorthand_value(id)
                        .filter(|v| !v.is_empty())
                        .map(|v| (v, imp))
                });
                let (Some(parts), Some((value, imp))) = (parts, value) else {
                    if id == PropId::All {
                        all_failed = true;
                    }
                    continue;
                };
                w.flush(&ls);
                let sname = match id {
                    PropId::Shorthand(sh) => sh.name(),
                    _ => "all",
                };
                push_declaration(&mut w.out, sname, &value, imp);
                for p in parts {
                    w.done.insert(&p.name);
                }
                written = true;
                break;
            }
            if !written {
                // A longhand of a shorthand that cannot be recomposed and
                // is left without it has no text of its own.
                if !(matches!(e.stored, Stored::Pending | Stored::Opaque) && e.text.is_empty()) {
                    push_declaration(&mut w.out, e.name.as_str(), &e.text, e.important);
                }
                w.done.insert(&e.name);
            }
        }
        // A source whose anchor was never reached is not lost.
        for k in 0..w.live.len() {
            w.write_sources(&mut vec![k]);
        }
        w.out
    }

    // --- internals ---------------------------------------------------------

    fn find(&self, name: &Name) -> Option<usize> {
        match &self.index {
            Some(ix) => {
                let seq = *ix.get(name)?;
                self.entries.binary_search_by_key(&seq, |e| e.seq).ok()
            }
            None => self.entries.iter().position(|e| &e.name == name),
        }
    }

    fn get(&self, name: &Name) -> Option<&Entry> {
        self.find(name).and_then(|i| self.entries.get(i))
    }

    /// The shorthand declarations that cannot be recomposed from their
    /// longhands, with the longhands they set.
    fn live_sources(&self) -> Vec<LiveSource<'_>> {
        let mut by_ptr: HashMap<*const Source, usize> = HashMap::new();
        let mut live: Vec<LiveSource<'_>> = Vec::new();
        for e in &self.entries {
            let Some(src) = &e.source else { continue };
            if matches!(e.stored, Stored::Pending | Stored::Opaque) && e.text.is_empty() {
                by_ptr.entry(Arc::as_ptr(src)).or_insert_with(|| {
                    live.push(LiveSource {
                        src: Arc::clone(src),
                        important: e.important,
                        members: Vec::new(),
                        owned: Vec::new(),
                        removed: Vec::new(),
                        anchor: None,
                        written: false,
                        active: false,
                    });
                    live.len() - 1
                });
            }
        }
        if live.is_empty() {
            return live;
        }
        for e in &self.entries {
            let Some(src) = &e.source else { continue };
            if let Some(k) = by_ptr.get(&Arc::as_ptr(src))
                && let Some(l) = live.get_mut(*k)
            {
                l.members.push(&e.name);
                if let Name::Longhand(lh) = e.name {
                    l.owned.push(lh);
                    // A counterpart declared before this member would lose
                    // to it: the source goes after that counterpart.
                    if counterparts(lh).iter().any(|c| {
                        !longhands_of_contains(l.src.shorthand, *c)
                            && self.get(&Name::Longhand(*c)).is_some_and(|x| x.seq < e.seq)
                    }) {
                        l.anchor = Some(&e.name);
                    }
                }
            }
        }
        for l in &mut live {
            let last = l.members.iter().filter_map(|m| self.get(m)).map(|e| e.seq);
            let last = last.max().unwrap_or(0);
            l.removed = longhands_of(l.src.shorthand)
                .into_iter()
                .filter(|lh| self.get(&Name::Longhand(*lh)).is_none())
                .map(|lh| {
                    let uncovered = self.uncovered_counterpart(lh, last, l.important);
                    (lh, uncovered.unwrap_or("revert-layer"))
                })
                .collect();
        }
        live
    }

    /// The value of the counterpart of `removed` that takes effect in
    /// horizontal left-to-right text, if it is declared before sequence
    /// number `before` with the same importance (another importance wins or
    /// loses whatever the order).
    fn uncovered_counterpart(&self, removed: L, before: u64, important: bool) -> Option<&str> {
        let physical = |l| to_physical(l, WritingMode::HorizontalTb, Direction::Ltr);
        counterparts(removed)
            .iter()
            .filter(|c| physical(**c) == physical(removed))
            .filter_map(|c| self.get(&Name::Longhand(*c)))
            .filter(|e| e.seq < before && e.important == important && !e.text.is_empty())
            .max_by_key(|e| e.seq)
            .map(|e| &*e.text)
    }

    /// Whether collapsing `parts` into `id` at the position of the first of
    /// them would change which of a longhand and its logical or physical
    /// counterpart wins (CSSOM 6.7.2): a counterpart that is not one of the
    /// parts, declared after the first part and before the part it
    /// conflicts with.
    fn interleaved(&self, id: PropId, parts: &[&Entry]) -> bool {
        if id == PropId::All {
            return false;
        }
        let Some(first) = parts.iter().map(|p| p.seq).min() else {
            return false;
        };
        parts.iter().any(|p| {
            let Name::Longhand(l) = p.name else {
                return false;
            };
            counterparts(l).iter().any(|c| {
                !longhands_of_contains(id, *c)
                    && self
                        .get(&Name::Longhand(*c))
                        .is_some_and(|x| x.seq > first && x.seq < p.seq)
            })
        })
    }

    /// Whether a declaration of `name` that comes later than the entry with
    /// sequence number `seq` is its logical or physical counterpart.
    fn has_later_counterpart(&self, name: &Name, seq: u64) -> bool {
        let Name::Longhand(l) = name else {
            return false;
        };
        counterparts(*l)
            .iter()
            .any(|c| self.get(&Name::Longhand(*c)).is_some_and(|x| x.seq > seq))
    }

    fn push_entry(&mut self, mut e: Entry) {
        e.seq = self.next_seq;
        self.next_seq += 1;
        if self.index.is_none() && self.entries.len() >= INDEX_THRESHOLD {
            self.index = Some(
                self.entries
                    .iter()
                    .map(|e| (e.name.clone(), e.seq))
                    .collect(),
            );
        }
        if let Some(ix) = &mut self.index {
            ix.insert(e.name.clone(), e.seq);
        }
        self.entries.push(e);
    }

    /// Set or append `entries`; whether anything changed. CSSOM 6.6.1 "set
    /// a CSS declaration": an existing declaration is replaced in place,
    /// unless a later declaration is its logical or physical counterpart
    /// (CSS Logical 1 §4), which would then win: it is removed and appended.
    fn apply(&mut self, entries: Vec<Entry>, mode: Mode) -> bool {
        let mut changed = false;
        for mut e in entries {
            let Some(i) = self.find(&e.name) else {
                self.push_entry(e);
                changed = true;
                continue;
            };
            let Some(old) = self.entries.get(i) else {
                continue;
            };
            if mode == Mode::Parse && old.important && !e.important {
                continue;
            }
            if self.has_later_counterpart(&e.name, old.seq) {
                self.entries.remove(i);
                self.push_entry(e);
                changed = true;
            } else if old.same_as(&e) {
                // Nothing observable changes, but the shorthand that
                // declared it last is the one that reads back.
                if let Some(slot) = self.entries.get_mut(i) {
                    slot.source = e.source;
                    slot.implicit = e.implicit;
                }
            } else if let Some(slot) = self.entries.get_mut(i) {
                e.seq = slot.seq;
                *slot = e;
                changed = true;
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
        // A border or outline width the shorthand filled in is left out of
        // it; one the author wrote stays, even when it is the initial 3px.
        let keeps_width = matches!(
            sh,
            Sh::BorderWidth | Sh::BorderBlockWidth | Sh::BorderInlineWidth
        );
        let texts: Vec<&str> = parts
            .iter()
            .map(|p| match p.name {
                Name::Longhand(l) if p.implicit && !keeps_width && is_line_width(l) => "medium",
                _ => &*p.text,
            })
            .collect();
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

/// A shorthand declaration whose text has to be written as the author
/// wrote it, because the longhands it set cannot be recomposed.
struct LiveSource<'a> {
    src: Arc<Source>,
    important: bool,
    /// Every entry that carries the source.
    members: Vec<&'a Name>,
    /// The longhands of those entries.
    owned: Vec<L>,
    /// The longhands of the shorthand that are no longer in the block, each
    /// with the value that stands for its absence.
    removed: Vec<(L, &'a str)>,
    /// The last member that has a logical or physical counterpart declared
    /// before it (and not part of the shorthand): where the source is
    /// written, so that it comes after that counterpart (CSSOM 6.7.2, CSS
    /// Logical 1 §4). Without one, the source goes at its first member.
    anchor: Option<&'a Name>,
    written: bool,
    /// On the stack of [`CssTextWriter::flush`].
    active: bool,
}

impl LiveSource<'_> {
    fn pending(&self) -> bool {
        !self.written
    }

    fn covers(&self, l: L) -> bool {
        longhands_of_contains(self.src.shorthand, l)
    }
}

/// Whether the value of a `border`-like shorthand has a `<line-width>`: a
/// length, a number, a keyword or a math function (the colors that are
/// functions are not widths).
fn declares_line_width(values: &[ComponentValue]) -> bool {
    values.iter().any(|v| match v {
        ComponentValue::Token(Token::Dimension(..) | Token::Number(..)) => true,
        ComponentValue::Token(Token::Ident(i)) => ["thin", "medium", "thick"]
            .iter()
            .any(|k| i.eq_ignore_ascii_case(k)),
        ComponentValue::Function { name, .. } => ![
            "rgb",
            "rgba",
            "hsl",
            "hsla",
            "hwb",
            "lab",
            "lch",
            "oklab",
            "oklch",
            "color",
            "color-mix",
            "light-dark",
        ]
        .iter()
        .any(|k| name.eq_ignore_ascii_case(k)),
        _ => false,
    })
}

/// The width longhands of `border-*` and `outline`.
fn is_line_width(l: L) -> bool {
    matches!(
        l,
        L::BorderTopWidth
            | L::BorderRightWidth
            | L::BorderBottomWidth
            | L::BorderLeftWidth
            | L::BorderBlockStartWidth
            | L::BorderBlockEndWidth
            | L::BorderInlineStartWidth
            | L::BorderInlineEndWidth
            | L::OutlineWidth
    )
}

/// Whether `l` is a longhand of `id` (or of `all`).
fn longhands_of_contains(id: PropId, l: L) -> bool {
    match id {
        PropId::Shorthand(sh) => sh.longhands().contains(&l),
        PropId::All => is_in_all(l),
        PropId::Longhand(x) => x == l,
    }
}

/// Whether `all` resets `l`.
fn is_in_all(l: L) -> bool {
    static SET: LazyLock<Vec<bool>> = LazyLock::new(|| {
        let mut v = vec![false; crate::properties::longhands::COUNT];
        for a in all_longhands() {
            if let Some(slot) = v.get_mut(a as usize) {
                *slot = true;
            }
        }
        v
    });
    SET.get(l as usize).copied().unwrap_or(false)
}

/// The longhands whose declaration competes with `l` for the same used
/// slot in some writing mode and direction: the logical longhands `l` can
/// map to if it is physical, the physical ones if it is logical (CSS
/// Logical 1 §4).
fn counterparts(l: L) -> &'static [L] {
    static MAP: LazyLock<Vec<Vec<L>>> = LazyLock::new(|| {
        use crate::properties::longhands::logical;
        let mut m: Vec<Vec<L>> = vec![Vec::new(); crate::properties::longhands::COUNT];
        for lg in crate::properties::longhands::ALL {
            if logical(*lg).is_none() {
                continue;
            }
            for wm in [
                WritingMode::HorizontalTb,
                WritingMode::VerticalRl,
                WritingMode::VerticalLr,
            ] {
                for dir in [Direction::Ltr, Direction::Rtl] {
                    let p = to_physical(*lg, wm, dir);
                    if p == *lg {
                        continue;
                    }
                    if let Some(v) = m.get_mut(*lg as usize)
                        && !v.contains(&p)
                    {
                        v.push(p);
                    }
                    if let Some(v) = m.get_mut(p as usize)
                        && !v.contains(lg)
                    {
                        v.push(*lg);
                    }
                }
            }
        }
        m
    });
    MAP.get(l as usize).map_or(&[], Vec::as_slice)
}

/// The text of a declaration block while it is written.
struct CssTextWriter<'a> {
    out: String,
    /// Longhands whose declaration is already part of the text.
    done: HashSet<&'a Name>,
    /// Members of a source that waits for its anchor: skipped until the
    /// source is written, which puts them in `done`.
    deferred: HashSet<&'a Name>,
    live: Vec<LiveSource<'a>>,
}

impl<'a> CssTextWriter<'a> {
    /// Write the shorthand declarations that set one of `parts` and are not
    /// yet written, before whatever is about to be written for `parts`
    /// (which has to override them). A source goes after every source that
    /// sets a longhand it ends up owning the value of.
    fn flush(&mut self, parts: &[L]) {
        for k in 0..self.live.len() {
            if self.live.get(k).is_some_and(|s| s.pending())
                && self
                    .live
                    .get(k)
                    .is_some_and(|s| parts.iter().any(|l| s.covers(*l)))
            {
                let mut stack = vec![k];
                self.write_sources(&mut stack);
            }
        }
    }

    fn write_sources(&mut self, stack: &mut Vec<usize>) {
        while let Some(&top) = stack.last() {
            let Some(cur) = self.live.get(top) else {
                stack.pop();
                continue;
            };
            if !cur.pending() {
                stack.pop();
                continue;
            }
            let before = self.live.iter().enumerate().position(|(p, other)| {
                p != top
                    && other.pending()
                    && !other.active
                    && cur.owned.iter().any(|l| other.covers(*l))
            });
            if let Some(p) = before {
                if let Some(c) = self.live.get_mut(top) {
                    c.active = true;
                }
                stack.push(p);
                continue;
            }
            let Some(cur) = self.live.get_mut(top) else {
                stack.pop();
                continue;
            };
            cur.written = true;
            cur.active = false;
            let sname = match cur.src.shorthand {
                PropId::Shorthand(sh) => sh.name(),
                _ => "all",
            };
            push_declaration(&mut self.out, sname, &cur.src.text, cur.important);
            for name in &cur.members {
                self.done.insert(name);
            }
            for (l, value) in &cur.removed {
                push_declaration(&mut self.out, l.name(), value, cur.important);
            }
            stack.pop();
        }
    }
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

/// The context declarations are parsed in here: as the caller's, but
/// `url()` is kept as the author wrote it (CSSOM 6.7.2 serializes the
/// specified value; the page's style attribute is resolved against the
/// document base when the style system parses it).
fn as_written(cx: &ParserContext) -> ParserContext {
    ParserContext {
        base_url: Some(Arc::clone(&crate::properties::image::URL_AS_WRITTEN)),
        ..cx.clone()
    }
}

/// Whether `text`, written as the value of a custom property and followed
/// by more declarations, is the same value `tokens` and ends where it
/// should: text that relies on the end of the input to close a string, a
/// block or a comment would swallow what follows it.
fn custom_text_is_closed(text: &str, tokens: &[ComponentValue]) -> bool {
    let probe = format!("--a:{text};--b:1");
    matches!(
        parse_declaration_list(&probe).as_slice(),
        [a, b] if &*a.name == "--a"
            && &*b.name == "--b"
            && !a.important
            && tokens::trimmed_text(&a.value) == tokens::trimmed_text(tokens)
    )
}

/// Turn a parsed declaration into declaration entries (`None`: invalid).
/// `custom_text` is the value of a custom property as written.
fn declaration_entries(
    raw: &RawDeclaration,
    custom_text: Option<&str>,
    cx: &ParserContext,
) -> Option<Vec<Entry>> {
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
    // `border: solid` fills in a `3px` width that the author did not write.
    let width_implicit = !whole_wide
        && matches!(
            id,
            Some(PropId::Shorthand(
                Sh::Border
                    | Sh::BorderTop
                    | Sh::BorderRight
                    | Sh::BorderBottom
                    | Sh::BorderLeft
                    | Sh::BorderBlock
                    | Sh::BorderInline
                    | Sh::BorderBlockStart
                    | Sh::BorderBlockEnd
                    | Sh::BorderInlineStart
                    | Sh::BorderInlineEnd
                    | Sh::Outline
            ))
        )
        && !declares_line_width(&raw.value);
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
                    // The author's text (CSS Variables 1 §2), unless it
                    // cannot stand in a block without the input's end.
                    (None, Some(v)) => (
                        Stored::Tokens,
                        match custom_text {
                            Some(t) if custom_text_is_closed(t, &v) => t.to_string(),
                            _ => tokens::trimmed_text(&v),
                        },
                    ),
                    (None, None) => (Stored::Tokens, String::new()),
                };
                out.push(Entry {
                    name: Name::Custom(name),
                    stored,
                    text: Arc::from(text),
                    important: raw.important,
                    source: None,
                    seq: 0,
                    implicit: false,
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
                                seq: 0,
                                implicit: false,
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
                                seq: 0,
                                implicit: width_implicit && is_line_width(l),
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
                                seq: 0,
                                implicit: false,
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
                        seq: 0,
                        implicit: false,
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
