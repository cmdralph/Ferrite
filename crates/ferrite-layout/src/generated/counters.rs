//! The generated-content pass: CSS counters (CSS Lists 3 §4), quotes (CSS
//! Generated Content 3 §2.3) and the `content` of `::before`, `::after`
//! and `::marker` (CSS Generated Content 3 §2, CSS Lists 3 §3.2), resolved
//! in tree order before boxes are built.
//!
//! # Counters
//!
//! The pass walks the flat tree in order: for each element its `::marker`,
//! `::before`, children and `::after` (CSS Pseudo 4 §4). Elements with
//! `display: none` (and their subtrees) and pseudo-elements that generate
//! no box do not take part (CSS Lists 3 §4.4). On each element, in order
//! (CSS Lists 3 §4.4): counters are inherited, `counter-reset`
//! instantiates, `counter-increment` (plus the implicit `list-item`
//! increment of list items unless `counter-increment` names `list-item`,
//! §4.5) increments, `counter-set` sets, and only then are counters used.
//!
//! The scoping algorithm of §4.4.1 ("inherit counters" / "instantiate a
//! counter") is implemented with one stack of instances per counter name:
//! an instance created by element E lives until E's parent is left, which
//! is exactly the set of elements that inherit it (E, its descendants, its
//! following siblings and theirs). Instantiating a counter whose
//! innermost instance was created by E or a previous sibling replaces it.
//! Using, incrementing or setting a counter that does not exist
//! instantiates it with value 0 first.
//!
//! `counter-reset: reversed(...)`: the computed `CounterChange` cannot
//! express it, so the HTML case is recognized directly: an HTML `<ol
//! reversed>` whose `counter-reset` names `list-item` resets it as a
//! reversed counter whose initial value is `start + 1` (HTML §15.3.7), or,
//! without a valid `start`, the value computed by the algorithm of CSS
//! Lists 3 §4.4.2 (one more than the number of items). The implicit
//! `list-item` increment is −1 inside a reversed counter.
//!
//! # Quotes
//!
//! The quote depth is a document-order counter: `open-quote` uses the
//! pair at the current depth (the last pair beyond it) and increments,
//! `close-quote` decrements first and is a no-op at depth 0;
//! `no-open-quote`/`no-close-quote` only change the depth. `quotes: auto`
//! uses typographic quotes for the content language (`lang`, nearest
//! ancestor).

use std::collections::HashMap;
use std::sync::Arc;

use ferrite_css::values::{Content, ContentItem, Display, ImageValue, ListStyleType};
use ferrite_css::{ComputedStyle, PseudoElement, StyleMap};
use ferrite_dom::{Document, DocumentKind, Namespace, NodeId, atoms};
use ferrite_gfx::compat::{self, CompatArea};

use super::counter_style::{self, MAX_COUNTER};
use super::{Generated, Piece};
use crate::ImageResources;
use crate::box_tree::build::MAX_DEPTH;

/// Bound on the text of one generated-content string.
const MAX_TEXT: usize = 1 << 20;
/// Bound on all generated text of a document (hostile `counters()` in
/// deeply nested elements would otherwise amplify memory).
const TOTAL_TEXT: usize = 16 << 20;
/// Bound on the elements visited by the look-ahead of reversed counters
/// over a whole pass (hostile nesting of reversed lists).
const REVERSED_BUDGET: usize = 4_000_000;

#[derive(Clone, Copy, Debug)]
struct Instance {
    value: i64,
    /// Depth of the frame (parent element) that owns it.
    owner: u32,
    reversed: bool,
}

struct Frame {
    /// The element (`None` for the document frame).
    element: Option<NodeId>,
    /// Counter names (indices) instantiated by children of this element.
    created: Vec<u32>,
}

pub(super) struct Pass<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    images: &'a ImageResources,
    names: HashMap<Arc<str>, u32>,
    stacks: Vec<Vec<Instance>>,
    frames: Vec<Frame>,
    /// Index of the `list-item` counter name.
    list_item: u32,
    quote_depth: usize,
    out: Generated,
    reversed_budget: usize,
    element_content_reported: bool,
    /// Generated text left before content is truncated.
    text_budget: usize,
}

fn add_counter(v: i64, d: i64) -> i64 {
    v.saturating_add(d).clamp(-MAX_COUNTER, MAX_COUNTER)
}

/// Does an element generate boxes for its children? (Replaced elements
/// and form controls do not; mirrors `box_tree::build`.)
fn renders_children(doc: &Document, n: NodeId) -> bool {
    let Some(el) = doc.element(n) else {
        return false;
    };
    if el.name.ns == Namespace::Svg {
        return el.local_name() != &atoms::SVG;
    }
    if el.name.ns != Namespace::Html {
        return true;
    }
    // Atom comparisons (interned names), no string compares.
    const LEAVES: [&ferrite_dom::Atom; 13] = [
        &atoms::IMG,
        &atoms::IFRAME,
        &atoms::CANVAS,
        &atoms::VIDEO,
        &atoms::EMBED,
        &atoms::OBJECT,
        &atoms::INPUT,
        &atoms::TEXTAREA,
        &atoms::SELECT,
        &atoms::METER,
        &atoms::PROGRESS,
        &atoms::BR,
        &atoms::WBR,
    ];
    let local = el.local_name();
    !LEAVES.contains(&local)
}

fn is_list_item(st: &ComputedStyle) -> bool {
    matches!(
        st.display(),
        Display::Normal {
            list_item: true,
            ..
        }
    )
}

impl<'a> Pass<'a> {
    pub(super) fn new(doc: &'a Document, styles: &'a StyleMap, images: &'a ImageResources) -> Self {
        Self {
            doc,
            styles,
            images,
            names: HashMap::from([(Arc::from("list-item"), 0)]),
            stacks: vec![Vec::new()],
            frames: Vec::new(),
            list_item: 0,
            quote_depth: 0,
            out: Generated::default(),
            reversed_budget: REVERSED_BUDGET,
            text_budget: TOTAL_TEXT,
            element_content_reported: false,
        }
    }

    pub(super) fn run(mut self) -> Generated {
        let Some(root) = self.doc.document_element() else {
            return self.out;
        };
        // Frame 0: the document (owner of the root's counters).
        self.frames.push(Frame {
            element: None,
            created: Vec::new(),
        });
        let styles: &'a StyleMap = self.styles;
        // Iterative walk: (node, entering).
        let mut stack: Vec<(NodeId, bool)> = vec![(root, true)];
        while let Some((n, entering)) = stack.pop() {
            if entering {
                let Some(st) = styles.get(n) else {
                    continue;
                };
                if st.display().is_none() || !self.doc.is_element(n) {
                    continue;
                }
                if self.frames.len() > MAX_DEPTH {
                    continue;
                }
                self.enter(n, st);
                stack.push((n, false));
                if renders_children(self.doc, n) {
                    // Children in reverse so the first is processed first.
                    let mut c = self.doc.last_child(n);
                    while let Some(ch) = c {
                        if self.doc.is_element(ch) {
                            stack.push((ch, true));
                        }
                        c = self.doc.prev_sibling(ch);
                    }
                }
            } else {
                self.exit(n);
            }
        }
        self.out
    }

    fn depth(&self) -> u32 {
        u32::try_from(self.frames.len().saturating_sub(1)).unwrap_or(u32::MAX)
    }

    fn name_index(&mut self, name: &Arc<str>) -> u32 {
        if let Some(&i) = self.names.get(name) {
            return i;
        }
        let i = u32::try_from(self.stacks.len()).unwrap_or(u32::MAX);
        self.names.insert(name.clone(), i);
        self.stacks.push(Vec::new());
        i
    }

    /// Instantiate counter `ni` owned by the frame at `owner` (CSS Lists 3
    /// §4.4.2).
    fn instantiate(&mut self, ni: u32, owner: u32, value: i64, reversed: bool) {
        let Some(stack) = self.stacks.get_mut(ni as usize) else {
            return;
        };
        let replace = stack.last().is_some_and(|i| i.owner == owner);
        if replace {
            stack.pop();
        }
        stack.push(Instance {
            value: value.clamp(-MAX_COUNTER, MAX_COUNTER),
            owner,
            reversed,
        });
        if !replace && let Some(f) = self.frames.get_mut(owner as usize) {
            f.created.push(ni);
        }
    }

    /// The innermost instance of `ni`, instantiated (value 0) when missing.
    fn innermost(&mut self, ni: u32, owner: u32) -> Option<&mut Instance> {
        if self.stacks.get(ni as usize).is_some_and(|s| s.is_empty()) {
            self.instantiate(ni, owner, 0, false);
        }
        self.stacks.get_mut(ni as usize)?.last_mut()
    }

    fn value(&mut self, ni: u32, owner: u32) -> i64 {
        self.innermost(ni, owner).map_or(0, |i| i.value)
    }

    /// Apply `counter-reset`, `counter-increment` (with the implicit
    /// `list-item` one) and `counter-set` of `st` for an element or
    /// pseudo-element whose counters are owned by frame `owner`.
    fn apply_counters(&mut self, element: NodeId, st: &ComputedStyle, owner: u32, list_item: bool) {
        let c = &st.content;
        for ch in c.counter_reset.iter() {
            let ni = self.name_index(&ch.name);
            let reversed = &*ch.name == "list-item" && self.is_reversed_ol(element);
            if reversed {
                let start = self.reversed_start(element);
                self.instantiate(ni, owner, start, true);
            } else {
                self.instantiate(ni, owner, i64::from(ch.value), false);
            }
        }
        let names_list_item = c.counter_increment.iter().any(|x| &*x.name == "list-item");
        for ch in c.counter_increment.iter() {
            let ni = self.name_index(&ch.name);
            if let Some(inst) = self.innermost(ni, owner) {
                inst.value = add_counter(inst.value, i64::from(ch.value));
            }
        }
        if list_item && !names_list_item {
            let ni = self.list_item;
            if let Some(inst) = self.innermost(ni, owner) {
                let d = if inst.reversed { -1 } else { 1 };
                inst.value = add_counter(inst.value, d);
            }
        }
        for ch in c.counter_set.iter() {
            let ni = self.name_index(&ch.name);
            if let Some(inst) = self.innermost(ni, owner) {
                inst.value = i64::from(ch.value).clamp(-MAX_COUNTER, MAX_COUNTER);
            }
        }
    }

    fn is_reversed_ol(&self, element: NodeId) -> bool {
        self.doc.is_html_element(element, &atoms::OL)
            && self
                .doc
                .element(element)
                .is_some_and(|e| e.has_attr(&atoms::REVERSED))
    }

    /// Initial value of the reversed `list-item` counter of an HTML
    /// `<ol reversed>` (HTML §15.3.7, CSS Lists 3 §4.4.2).
    fn reversed_start(&mut self, ol: NodeId) -> i64 {
        let start = self
            .doc
            .element(ol)
            .and_then(|e| e.get_attr(&atoms::START))
            .and_then(parse_integer);
        if let Some(s) = start {
            return add_counter(s, 1);
        }
        // Look ahead through the list: every element in the scope of this
        // counter that increments it (list items not inside a nested
        // `list-item` reset) adds the negated increment; a `counter-set`
        // ends the count (CSS Lists 3 §4.4.2).
        let mut num: i64 = 0;
        let mut last_nonzero: i64 = 0;
        // (node, entering, shadowed-by-depth)
        let mut stack: Vec<(NodeId, bool)> = Vec::new();
        let mut c = self.doc.last_child(ol);
        while let Some(ch) = c {
            if self.doc.is_element(ch) {
                stack.push((ch, true));
            }
            c = self.doc.prev_sibling(ch);
        }
        // Depth of nested elements that reset `list-item` (their scope
        // shadows ours until their parent is left).
        let mut depth: usize = 0;
        let mut shadow_until: Vec<usize> = Vec::new();
        while let Some((n, entering)) = stack.pop() {
            if self.reversed_budget == 0 {
                compat::report(
                    CompatArea::Layout,
                    "reversed list numbering (budget exhausted)",
                    "nested reversed lists count their direct items only",
                );
                let items = self
                    .doc
                    .children(ol)
                    .filter(|&k| self.styles.get(k).is_some_and(|s| is_list_item(s)))
                    .count() as i64;
                return add_counter(items, 1);
            }
            self.reversed_budget -= 1;
            if !entering {
                depth -= 1;
                while shadow_until.last().is_some_and(|&d| d > depth) {
                    shadow_until.pop();
                }
                continue;
            }
            let Some(st) = self.styles.get(n) else {
                continue;
            };
            if st.display().is_none() {
                continue;
            }
            let resets = st
                .content
                .counter_reset
                .iter()
                .any(|x| &*x.name == "list-item");
            if resets {
                // Shadows its own subtree and its following siblings: until
                // its parent (at `depth`) is left.
                shadow_until.push(depth);
            }
            if shadow_until.is_empty() {
                let explicit = st
                    .content
                    .counter_increment
                    .iter()
                    .find(|x| &*x.name == "list-item")
                    .map(|x| i64::from(x.value));
                let inc = explicit.unwrap_or(if is_list_item(st) { -1 } else { 0 });
                let neg = -inc;
                if neg != 0 {
                    last_nonzero = neg;
                }
                if let Some(set) = st
                    .content
                    .counter_set
                    .iter()
                    .find(|x| &*x.name == "list-item")
                {
                    num = add_counter(num, i64::from(set.value));
                    break;
                }
                num = add_counter(num, neg);
            }
            depth += 1;
            stack.push((n, false));
            if renders_children(self.doc, n) {
                let mut c = self.doc.last_child(n);
                while let Some(ch) = c {
                    if self.doc.is_element(ch) {
                        stack.push((ch, true));
                    }
                    c = self.doc.prev_sibling(ch);
                }
            }
        }
        add_counter(num, last_nonzero)
    }

    fn enter(&mut self, n: NodeId, st: &'a ComputedStyle) {
        let styles: &'a StyleMap = self.styles;
        let owner = self.depth();
        let list_item = is_list_item(st);
        self.apply_counters(n, st, owner, list_item);
        if !self.element_content_reported && matches!(st.content.content, Content::Items(_)) {
            self.element_content_reported = true;
            compat::report(
                CompatArea::Layout,
                "content on elements (element replacement)",
                "only ::before/::after/::marker use content",
            );
        }
        // The element's own frame: owner of its children's counters.
        self.frames.push(Frame {
            element: Some(n),
            created: Vec::new(),
        });
        let me = self.depth();
        // ::marker (CSS Lists 3 §3.2), first child in tree order.
        if list_item {
            let ms = styles.pseudo(n, PseudoElement::Marker).map(|s| &**s);
            if let Some(pieces) = self.marker_content(n, st, ms, me) {
                self.out.markers.insert(n, pieces);
            }
        }
        // ::before.
        if let Some(ps) = styles.pseudo(n, PseudoElement::Before)
            && generates_box(ps)
        {
            let li = is_list_item(ps);
            self.apply_counters(n, ps, me, li);
            // A list-item ::before has a marker of its own (its
            // `::before::marker` uses the UA defaults).
            if li && let Some(pieces) = self.marker_content(n, ps, None, me) {
                self.out.before_markers.insert(n, pieces);
            }
            let pieces = self.content(n, ps, me);
            self.out.before.insert(n, pieces);
        }
    }

    /// The content language: the nearest `lang` attribute (HTML §3.2.6.2).
    fn lang(&self) -> Option<&'a str> {
        let doc: &'a Document = self.doc;
        let start = self.frames.last().and_then(|f| f.element)?;
        let mut cur = Some(start);
        let mut guard = 0;
        while let Some(e) = cur {
            if let Some(l) = doc.element(e).and_then(|el| el.get_attr(&atoms::LANG)) {
                return Some(l);
            }
            cur = doc.parent_element(e);
            guard += 1;
            if guard > MAX_DEPTH {
                break;
            }
        }
        None
    }

    fn exit(&mut self, n: NodeId) {
        let me = self.depth();
        let styles: &'a StyleMap = self.styles;
        if let Some(ps) = styles.pseudo(n, PseudoElement::After)
            && generates_box(ps)
        {
            let li = is_list_item(ps);
            self.apply_counters(n, ps, me, li);
            if li && let Some(pieces) = self.marker_content(n, ps, None, me) {
                self.out.after_markers.insert(n, pieces);
            }
            let pieces = self.content(n, ps, me);
            self.out.after.insert(n, pieces);
        }
        // Leave the element: counters its children created go out of scope.
        if let Some(f) = self.frames.pop() {
            for ni in f.created {
                if let Some(stack) = self.stacks.get_mut(ni as usize) {
                    while stack.last().is_some_and(|i| i.owner >= me) {
                        stack.pop();
                    }
                }
            }
        }
    }

    /// The contents of a list item's `::marker`, or `None` for no marker.
    fn marker_content(
        &mut self,
        n: NodeId,
        st: &ComputedStyle,
        ms: Option<&ComputedStyle>,
        me: u32,
    ) -> Option<Arc<[Piece]>> {
        match ms.map(|m| &m.content.content) {
            Some(Content::None) => return None,
            Some(Content::Items(_)) => {
                let ms = ms?;
                return Some(self.content(n, ms, me));
            }
            _ => {}
        }
        // `list-style-image` (a valid, loaded image), else the counter
        // style (CSS Lists 3 §3.2).
        if let Some(ImageValue::Url(u)) = &st.inherited.list_style_image
            && self.images.by_url.contains_key(u)
        {
            return Some(Arc::from(vec![
                Piece::Image(u.clone()),
                Piece::Text(" ".into()),
            ]));
        }
        if let Some(ImageValue::Gradient(_)) = &st.inherited.list_style_image {
            compat::report(
                CompatArea::Layout,
                "list-style-image: <gradient>",
                "gradient markers fall back to list-style-type",
            );
        }
        let ty = &st.inherited.list_style_type;
        if matches!(ty, ListStyleType::None) {
            return None;
        }
        let ni = self.list_item;
        let value = self.value(ni, me);
        let text = counter_style::marker(ty, value)?;
        Some(Arc::from(vec![Piece::Text(text.into())]))
    }

    /// Resolve a pseudo-element's `content` (CSS Generated Content 3 §2).
    fn content(&mut self, element: NodeId, ps: &ComputedStyle, owner: u32) -> Arc<[Piece]> {
        let Content::Items(items) = &ps.content.content else {
            return Arc::from(Vec::new());
        };
        let mut pieces: Vec<Piece> = Vec::new();
        let mut text = String::new();
        for item in items {
            if text.len() > MAX_TEXT {
                break;
            }
            match item {
                ContentItem::String(s) => text.push_str(s),
                ContentItem::Attr(name) => {
                    if let Some(el) = self.doc.element(element) {
                        // DOM §4.9 "get an attribute by name": for an HTML
                        // element in an HTML document the name is ASCII
                        // lowercased (the HTML parser lowercases attribute
                        // names, so this matches case-insensitively);
                        // elsewhere (XML documents, foreign elements) the
                        // match is case-sensitive.
                        let html =
                            self.doc.kind == DocumentKind::Html && el.name.ns == Namespace::Html;
                        let atom = if html && name.bytes().any(|c| c.is_ascii_uppercase()) {
                            ferrite_dom::Atom::from(name.to_ascii_lowercase().as_str())
                        } else {
                            ferrite_dom::Atom::from(&**name)
                        };
                        if let Some(v) = el.get_attr(&atom) {
                            text.push_str(v);
                        }
                    }
                }
                ContentItem::Counter(name, style) => {
                    let ni = self.name_index(name);
                    let v = self.value(ni, owner);
                    if let Some(s) = counter_style::representation(style, v) {
                        text.push_str(&s);
                    }
                }
                ContentItem::Counters(name, sep, style) => {
                    let ni = self.name_index(name);
                    let _ = self.innermost(ni, owner);
                    let values: Vec<i64> = self
                        .stacks
                        .get(ni as usize)
                        .map(|s| s.iter().map(|i| i.value).collect())
                        .unwrap_or_default();
                    for (i, v) in values.iter().enumerate() {
                        if i > 0 {
                            text.push_str(sep);
                        }
                        if let Some(s) = counter_style::representation(style, *v) {
                            text.push_str(&s);
                        }
                        if text.len() > MAX_TEXT {
                            break;
                        }
                    }
                }
                ContentItem::OpenQuote => {
                    let lang = self.lang();
                    if let Some((open, _)) = quote_pair(ps, lang, self.quote_depth) {
                        text.push_str(&open);
                    }
                    self.quote_depth = self.quote_depth.saturating_add(1);
                }
                ContentItem::CloseQuote => {
                    if self.quote_depth > 0 {
                        self.quote_depth -= 1;
                        let lang = self.lang();
                        if let Some((_, close)) = quote_pair(ps, lang, self.quote_depth) {
                            text.push_str(&close);
                        }
                    }
                }
                ContentItem::NoOpenQuote => {
                    self.quote_depth = self.quote_depth.saturating_add(1);
                }
                ContentItem::NoCloseQuote => {
                    self.quote_depth = self.quote_depth.saturating_sub(1);
                }
                // Only available images generate boxes (an image that is
                // still loading or failed renders nothing); recording
                // availability here makes a later load change the pieces,
                // which rebuilds the boxes.
                ContentItem::Image(ImageValue::Url(u)) if self.images.by_url.contains_key(u) => {
                    if !text.is_empty() {
                        pieces.push(Piece::Text(std::mem::take(&mut text).into()));
                    }
                    pieces.push(Piece::Image(u.clone()));
                }
                ContentItem::Image(ImageValue::Url(_)) => {}
                ContentItem::Image(ImageValue::Gradient(_)) => compat::report(
                    CompatArea::Layout,
                    "content: <gradient>",
                    "gradients in content are not rendered",
                ),
            }
        }
        if !text.is_empty() {
            pieces.push(Piece::Text(text.into()));
        }
        let used: usize = pieces
            .iter()
            .map(|p| match p {
                Piece::Text(t) => t.len(),
                Piece::Image(_) => 0,
            })
            .sum();
        if used > self.text_budget {
            if self.text_budget > 0 {
                compat::report(
                    CompatArea::Layout,
                    "generated content limit",
                    "more than 16 MiB of generated text; the rest is dropped",
                );
            }
            self.text_budget = 0;
            return Arc::from(Vec::new());
        }
        self.text_budget -= used;
        Arc::from(pieces)
    }
}

/// Does a `::before`/`::after` style generate a box (CSS Generated Content
/// 3 §2: `content: normal`/`none` generate none)?
pub(super) fn generates_box(ps: &ComputedStyle) -> bool {
    !ps.display().is_none() && matches!(ps.content.content, Content::Items(_))
}

/// The quote pair for nesting `depth` (the last pair beyond the list).
fn quote_pair(st: &ComputedStyle, lang: Option<&str>, depth: usize) -> Option<(String, String)> {
    match &st.inherited.quotes {
        Some(q) => {
            let (o, c) = q.get(depth).or_else(|| q.last())?;
            Some((o.to_string(), c.to_string()))
        }
        None => {
            let pairs = auto_quotes(lang);
            let (o, c) = pairs.get(depth.min(1)).copied()?;
            Some((o.to_owned(), c.to_owned()))
        }
    }
}

/// `quotes: auto`: quotes for the content language (CLDR delimiters for a
/// few common languages; English otherwise).
fn auto_quotes(lang: Option<&str>) -> [(&'static str, &'static str); 2] {
    let primary = lang
        .unwrap_or("")
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match primary.as_str() {
        "de" | "cs" | "sk" | "lt" | "bg" => [("„", "“"), ("‚", "‘")],
        "fr" | "es" | "it" | "pt" | "ca" | "el" | "nb" | "no" | "ru" | "uk" | "be" => {
            [("«", "»"), ("“", "”")]
        }
        "pl" | "nl" | "ro" | "hu" => [("„", "”"), ("«", "»")],
        "sv" | "fi" => [("”", "”"), ("’", "’")],
        "da" => [("“", "”"), ("‘", "’")],
        "ja" => [("「", "」"), ("『", "』")],
        "zh" => {
            let l = lang.unwrap_or("").to_ascii_lowercase();
            if l.contains("hant") || l.ends_with("-tw") || l.ends_with("-hk") {
                [("「", "」"), ("『", "』")]
            } else {
                [("“", "”"), ("‘", "’")]
            }
        }
        _ => [("“", "”"), ("‘", "’")],
    }
}

/// HTML "rules for parsing integers" (§2.3.4.1), clamped.
pub(super) fn parse_integer(s: &str) -> Option<i64> {
    let s = s.trim_start_matches(['\t', '\n', '\x0c', '\r', ' ']);
    let (neg, rest) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let digits = rest.get(..end)?;
    if digits.is_empty() {
        return None;
    }
    let mut v: i64 = 0;
    for b in digits.bytes() {
        v = v.saturating_mul(10).saturating_add(i64::from(b - b'0'));
    }
    let v = if neg { -v } else { v };
    Some(v.clamp(-MAX_COUNTER, MAX_COUNTER))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers() {
        assert_eq!(parse_integer(" -12x"), Some(-12));
        assert_eq!(parse_integer("+3"), Some(3));
        assert_eq!(parse_integer("x"), None);
        assert_eq!(parse_integer("99999999999999999999"), Some(MAX_COUNTER));
    }

    #[test]
    fn auto_quotes_by_language() {
        assert_eq!(auto_quotes(Some("de-DE"))[0], ("„", "“"));
        assert_eq!(auto_quotes(Some("ja"))[1], ("『", "』"));
        assert_eq!(auto_quotes(None)[0], ("“", "”"));
    }
}
