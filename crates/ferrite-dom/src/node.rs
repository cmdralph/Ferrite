//! Node payload types.

use std::collections::HashSet;
use std::num::NonZeroU32;

use smallvec::SmallVec;

use crate::atom::{Atom, atoms};

/// Index of a node in its [`Document`](crate::Document) arena. Stable for the
/// lifetime of the document; never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub(crate) NonZeroU32);

impl NodeId {
    /// Arena index (0-based).
    #[inline]
    pub fn index(self) -> usize {
        (self.0.get() - 1) as usize
    }

    /// Opaque integer form (stable, non-zero), e.g. for script wrappers and layer ids.
    #[inline]
    pub fn to_u32(self) -> u32 {
        self.0.get()
    }

    pub fn from_u32(v: u32) -> Option<NodeId> {
        NonZeroU32::new(v).map(NodeId)
    }
}

/// Element and attribute namespaces (Infra §8).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Namespace {
    /// The null namespace (most attributes).
    #[default]
    None,
    Html,
    Svg,
    MathMl,
    XLink,
    Xml,
    Xmlns,
    Other(Atom),
}

impl Namespace {
    pub const HTML_URL: &'static str = "http://www.w3.org/1999/xhtml";
    pub const SVG_URL: &'static str = "http://www.w3.org/2000/svg";
    pub const MATHML_URL: &'static str = "http://www.w3.org/1998/Math/MathML";
    pub const XLINK_URL: &'static str = "http://www.w3.org/1999/xlink";
    pub const XML_URL: &'static str = "http://www.w3.org/XML/1998/namespace";
    pub const XMLNS_URL: &'static str = "http://www.w3.org/2000/xmlns/";

    pub fn url(&self) -> &str {
        match self {
            Namespace::None => "",
            Namespace::Html => Self::HTML_URL,
            Namespace::Svg => Self::SVG_URL,
            Namespace::MathMl => Self::MATHML_URL,
            Namespace::XLink => Self::XLINK_URL,
            Namespace::Xml => Self::XML_URL,
            Namespace::Xmlns => Self::XMLNS_URL,
            Namespace::Other(a) => a.as_str(),
        }
    }

    pub fn from_url(url: &str) -> Namespace {
        match url {
            "" => Namespace::None,
            Self::HTML_URL => Namespace::Html,
            Self::SVG_URL => Namespace::Svg,
            Self::MATHML_URL => Namespace::MathMl,
            Self::XLINK_URL => Namespace::XLink,
            Self::XML_URL => Namespace::Xml,
            Self::XMLNS_URL => Namespace::Xmlns,
            other => Namespace::Other(Atom::from(other)),
        }
    }
}

/// A namespaced name. For HTML elements `prefix` is `None` and `local` is lowercase.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct QualName {
    pub prefix: Option<Atom>,
    pub ns: Namespace,
    pub local: Atom,
}

impl QualName {
    pub fn new(prefix: Option<Atom>, ns: Namespace, local: Atom) -> Self {
        Self { prefix, ns, local }
    }

    pub fn html(local: Atom) -> Self {
        Self::new(None, Namespace::Html, local)
    }

    /// Un-namespaced attribute name.
    pub fn attr(local: Atom) -> Self {
        Self::new(None, Namespace::None, local)
    }

    pub fn is_html(&self, local: &Atom) -> bool {
        self.ns == Namespace::Html && &self.local == local
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attribute {
    pub name: QualName,
    pub value: String,
}

impl Attribute {
    pub fn new(name: QualName, value: impl Into<String>) -> Self {
        Self {
            name,
            value: value.into(),
        }
    }
}

/// Document compatibility mode (DOM §4.5 "mode"), set by the parser from the doctype.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum QuirksMode {
    #[default]
    NoQuirks,
    LimitedQuirks,
    Quirks,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DoctypeData {
    pub name: String,
    pub public_id: String,
    pub system_id: String,
}

/// Above this many pairwise comparisons, [`ElementData::add_attrs_if_missing`]
/// switches to a hash set.
const PAIRWISE_ATTR_CHECK_LIMIT: usize = 256;

/// Whether an attribute feeds [`ElementData`]'s cached `id`/`classes`, so
/// changing it must refresh them. Other changes skip the (linear) refresh.
fn is_cached_attr(ns: &Namespace, local: &Atom) -> bool {
    *ns == Namespace::None && (*local == atoms::ID || *local == atoms::CLASS)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElementData {
    pub name: QualName,
    pub attrs: Vec<Attribute>,
    /// For `<template>`: its DocumentFragment contents (HTML §4.12.3).
    pub template_contents: Option<NodeId>,
    /// Cached value of the `id` attribute.
    pub id: Option<Atom>,
    /// Cached, whitespace-split `class` attribute.
    pub classes: SmallVec<[Atom; 2]>,
    /// Parser-set flag for MathML `annotation-xml` HTML integration points (HTML §13.2.6.2 + §13.2.6.5).
    pub mathml_html_integration_point: bool,
    /// Form owner set by the parser's form element pointer (HTML §4.10.17.3).
    pub form_owner: Option<NodeId>,
    /// Dynamic state matched by user-action and input pseudo-classes. Change
    /// it through `Document::set_element_state` so dependent styles are
    /// invalidated.
    pub state: ElementState,
}

impl ElementData {
    pub fn new(name: QualName, attrs: Vec<Attribute>) -> Self {
        let mut e = Self {
            name,
            attrs,
            template_contents: None,
            id: None,
            classes: SmallVec::new(),
            mathml_html_integration_point: false,
            form_owner: None,
            state: ElementState::default(),
        };
        e.refresh_caches();
        e
    }

    fn refresh_caches(&mut self) {
        self.id = self
            .get_attr(&atoms::ID)
            .filter(|v| !v.is_empty())
            .map(Atom::from);
        self.classes = self
            .get_attr(&atoms::CLASS)
            .map(|v| {
                v.split(|c: char| c.is_ascii_whitespace())
                    .filter(|s| !s.is_empty())
                    .map(Atom::from)
                    .collect()
            })
            .unwrap_or_default();
    }

    /// Value of the un-namespaced attribute `local`.
    pub fn get_attr(&self, local: &Atom) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| a.name.ns == Namespace::None && &a.name.local == local)
            .map(|a| a.value.as_str())
    }

    pub fn get_attr_ns(&self, ns: &Namespace, local: &Atom) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| &a.name.ns == ns && &a.name.local == local)
            .map(|a| a.value.as_str())
    }

    pub fn has_attr(&self, local: &Atom) -> bool {
        self.get_attr(local).is_some()
    }

    /// Set (or add) an un-namespaced attribute. Returns the old value.
    pub fn set_attr(&mut self, local: Atom, value: impl Into<String>) -> Option<String> {
        let value = value.into();
        let cached = is_cached_attr(&Namespace::None, &local);
        let old = match self
            .attrs
            .iter_mut()
            .find(|a| a.name.ns == Namespace::None && a.name.local == local)
        {
            Some(a) => Some(std::mem::replace(&mut a.value, value)),
            None => {
                self.attrs
                    .push(Attribute::new(QualName::attr(local), value));
                None
            }
        };
        if cached {
            self.refresh_caches();
        }
        old
    }

    /// Set (or add) a namespaced attribute matching on `(ns, local)`.
    pub fn set_attr_ns(&mut self, name: QualName, value: impl Into<String>) -> Option<String> {
        let value = value.into();
        let cached = is_cached_attr(&name.ns, &name.local);
        let old = match self
            .attrs
            .iter_mut()
            .find(|a| a.name.ns == name.ns && a.name.local == name.local)
        {
            Some(a) => Some(std::mem::replace(&mut a.value, value)),
            None => {
                self.attrs.push(Attribute::new(name, value));
                None
            }
        };
        if cached {
            self.refresh_caches();
        }
        old
    }

    pub fn remove_attr(&mut self, local: &Atom) -> Option<String> {
        let pos = self
            .attrs
            .iter()
            .position(|a| a.name.ns == Namespace::None && &a.name.local == local)?;
        let a = self.attrs.remove(pos);
        if is_cached_attr(&Namespace::None, local) {
            self.refresh_caches();
        }
        Some(a.value)
    }

    /// Add each attribute whose name isn't already present (the parser's
    /// "add the attribute ... if not already present" step). Returns true if any were added.
    ///
    /// Linear in the total number of attributes: large lists (hostile
    /// `<html>`/`<body>` start tags can carry hundreds of thousands) are
    /// checked through a hash set instead of pairwise.
    pub fn add_attrs_if_missing(&mut self, attrs: impl IntoIterator<Item = Attribute>) -> bool {
        let incoming: Vec<Attribute> = attrs.into_iter().collect();
        if incoming.is_empty() {
            return false;
        }
        let mut changed = false;
        let mut cached = false;
        // Pairwise checking costs about `incoming × (existing + incoming)`.
        let pairwise = self
            .attrs
            .len()
            .saturating_add(incoming.len())
            .saturating_mul(incoming.len());
        if pairwise <= PAIRWISE_ATTR_CHECK_LIMIT {
            for attr in incoming {
                if !self
                    .attrs
                    .iter()
                    .any(|a| a.name.ns == attr.name.ns && a.name.local == attr.name.local)
                {
                    cached |= is_cached_attr(&attr.name.ns, &attr.name.local);
                    self.attrs.push(attr);
                    changed = true;
                }
            }
        } else {
            let mut present: HashSet<(Namespace, Atom)> = self
                .attrs
                .iter()
                .map(|a| (a.name.ns.clone(), a.name.local.clone()))
                .collect();
            for attr in incoming {
                if present.insert((attr.name.ns.clone(), attr.name.local.clone())) {
                    cached |= is_cached_attr(&attr.name.ns, &attr.name.local);
                    self.attrs.push(attr);
                    changed = true;
                }
            }
        }
        if cached {
            self.refresh_caches();
        }
        changed
    }

    /// Append attributes the caller has established are not present yet
    /// (e.g. through its own index of this element's attribute names), with
    /// no per-attribute search. Appending a name that is present creates a
    /// duplicate, so callers must check.
    pub fn append_new_attrs(&mut self, attrs: impl IntoIterator<Item = Attribute>) {
        let mut cached = false;
        for attr in attrs {
            cached |= is_cached_attr(&attr.name.ns, &attr.name.local);
            self.attrs.push(attr);
        }
        if cached {
            self.refresh_caches();
        }
    }

    pub fn local_name(&self) -> &Atom {
        &self.name.local
    }

    pub fn is_html(&self, local: &Atom) -> bool {
        self.name.is_html(local)
    }

    pub fn has_class(&self, class: &Atom) -> bool {
        self.classes.iter().any(|c| c == class)
    }
}

/// Per-node payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeData {
    Document,
    Doctype(DoctypeData),
    DocumentFragment,
    Element(ElementData),
    Text(String),
    Comment(String),
    ProcessingInstruction { target: String, data: String },
}

impl NodeData {
    /// DOM `nodeType`.
    pub fn node_type(&self) -> u16 {
        match self {
            NodeData::Element(_) => 1,
            NodeData::Text(_) => 3,
            NodeData::ProcessingInstruction { .. } => 7,
            NodeData::Comment(_) => 8,
            NodeData::Document => 9,
            NodeData::Doctype(_) => 10,
            NodeData::DocumentFragment => 11,
        }
    }
}

/// Element state that is not expressed in attributes, matched by the
/// dynamic pseudo-classes (Selectors 4 §9 user action, §13 input, §10
/// location): `:hover`, `:active`, `:focus`, `:focus-visible`,
/// `:focus-within`, `:target`, and the form-state classes whose value is not
/// a plain attribute (`:checked` after user interaction, `:indeterminate`,
/// `:placeholder-shown`, `:autofill`, `:user-invalid`, ...). `:visited` is
/// never matched (history privacy), so it has no bit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ElementState(pub u32);

impl ElementState {
    pub const HOVER: ElementState = ElementState(1 << 0);
    pub const ACTIVE: ElementState = ElementState(1 << 1);
    pub const FOCUS: ElementState = ElementState(1 << 2);
    pub const FOCUS_VISIBLE: ElementState = ElementState(1 << 3);
    /// Set on every inclusive ancestor of the focused element.
    pub const FOCUS_WITHIN: ElementState = ElementState(1 << 4);
    /// The document's target element (URL fragment, HTML §7.4.6.3).
    pub const TARGET: ElementState = ElementState(1 << 5);
    /// Checkedness differs from the `checked` attribute (Milestone 5).
    pub const CHECKED: ElementState = ElementState(1 << 6);
    pub const INDETERMINATE: ElementState = ElementState(1 << 7);
    pub const PLACEHOLDER_SHOWN: ElementState = ElementState(1 << 8);
    pub const USER_INVALID: ElementState = ElementState(1 << 9);
    pub const USER_VALID: ElementState = ElementState(1 << 10);
    pub const AUTOFILL: ElementState = ElementState(1 << 11);
    /// `<dialog open>`/popover showing via script, fullscreen, ... (M4+).
    pub const OPEN: ElementState = ElementState(1 << 12);
    pub const MODAL: ElementState = ElementState(1 << 13);
    pub const POPOVER_OPEN: ElementState = ElementState(1 << 14);
    /// Value differs from the default (dirty value flag, `:default` logic, M5).
    pub const DIRTY_VALUE: ElementState = ElementState(1 << 15);

    #[inline]
    pub fn contains(self, o: ElementState) -> bool {
        self.0 & o.0 == o.0
    }
    #[inline]
    pub fn intersects(self, o: ElementState) -> bool {
        self.0 & o.0 != 0
    }
    #[inline]
    pub fn insert(&mut self, o: ElementState) {
        self.0 |= o.0;
    }
    #[inline]
    pub fn remove(&mut self, o: ElementState) {
        self.0 &= !o.0;
    }
    #[inline]
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for ElementState {
    type Output = ElementState;
    fn bitor(self, o: ElementState) -> ElementState {
        ElementState(self.0 | o.0)
    }
}

impl std::ops::BitXor for ElementState {
    type Output = ElementState;
    fn bitxor(self, o: ElementState) -> ElementState {
        ElementState(self.0 ^ o.0)
    }
}

/// Dirty bits used for incremental restyle / relayout / repaint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct NodeFlags(pub u16);

impl NodeFlags {
    /// This node's own computed style must be recomputed.
    pub const STYLE_DIRTY: NodeFlags = NodeFlags(1 << 0);
    /// Some descendant has `STYLE_DIRTY` (ancestor chain marker).
    pub const DESCENDANT_STYLE_DIRTY: NodeFlags = NodeFlags(1 << 1);
    /// This node's children list changed (box tree must be rebuilt for it).
    pub const CHILDREN_DIRTY: NodeFlags = NodeFlags(1 << 2);
    /// This node's layout must be recomputed.
    pub const LAYOUT_DIRTY: NodeFlags = NodeFlags(1 << 3);
    /// Some descendant needs layout (ancestor chain marker).
    pub const DESCENDANT_LAYOUT_DIRTY: NodeFlags = NodeFlags(1 << 4);
    /// Paint output for this node changed without a layout change.
    pub const PAINT_DIRTY: NodeFlags = NodeFlags(1 << 5);
    /// Text content or attribute changed (generic "content changed").
    pub const CONTENT_DIRTY: NodeFlags = NodeFlags(1 << 6);

    #[inline]
    pub fn contains(self, o: NodeFlags) -> bool {
        self.0 & o.0 == o.0
    }
    #[inline]
    pub fn intersects(self, o: NodeFlags) -> bool {
        self.0 & o.0 != 0
    }
    #[inline]
    pub fn insert(&mut self, o: NodeFlags) {
        self.0 |= o.0;
    }
    #[inline]
    pub fn remove(&mut self, o: NodeFlags) {
        self.0 &= !o.0;
    }
    #[inline]
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for NodeFlags {
    type Output = NodeFlags;
    fn bitor(self, o: NodeFlags) -> NodeFlags {
        NodeFlags(self.0 | o.0)
    }
}

/// A node: tree links + payload + dirty bits.
#[derive(Clone, Debug)]
pub struct Node {
    pub(crate) parent: Option<NodeId>,
    pub(crate) first_child: Option<NodeId>,
    pub(crate) last_child: Option<NodeId>,
    pub(crate) prev_sibling: Option<NodeId>,
    pub(crate) next_sibling: Option<NodeId>,
    /// For a `<template>`'s contents DocumentFragment: the template element
    /// (DOM §4.8 "host"; HTML §4.12.3 "template contents"). Followed by the
    /// host-including ancestor checks that keep a template out of its own
    /// contents.
    pub(crate) host: Option<NodeId>,
    /// Whether the node's root is a Document (DOM §4.2.1 "connected", there
    /// being no shadow trees): kept by insertion and removal, so the check
    /// is O(1) rather than a walk to the root.
    pub(crate) in_document: bool,
    /// The [`Document::generation`](crate::Document::generation) at which
    /// this node's child list last changed (0: never), for caches over one
    /// node's children (`childNodes`, `children`).
    pub(crate) children_changed: u64,
    pub data: NodeData,
    pub flags: NodeFlags,
}

impl Node {
    pub(crate) fn new(data: NodeData) -> Self {
        Self {
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            host: None,
            in_document: matches!(data, NodeData::Document),
            children_changed: 0,
            data,
            flags: NodeFlags::STYLE_DIRTY | NodeFlags::LAYOUT_DIRTY,
        }
    }

    pub fn parent(&self) -> Option<NodeId> {
        self.parent
    }
    pub fn first_child(&self) -> Option<NodeId> {
        self.first_child
    }
    pub fn last_child(&self) -> Option<NodeId> {
        self.last_child
    }
    pub fn prev_sibling(&self) -> Option<NodeId> {
        self.prev_sibling
    }
    pub fn next_sibling(&self) -> Option<NodeId> {
        self.next_sibling
    }
    /// The template element whose contents this DocumentFragment is.
    pub fn host(&self) -> Option<NodeId> {
        self.host
    }

    pub fn as_element(&self) -> Option<&ElementData> {
        match &self.data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn as_element_mut(&mut self) -> Option<&mut ElementData> {
        match &mut self.data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match &self.data {
            NodeData::Text(t) => Some(t),
            _ => None,
        }
    }

    pub fn is_element(&self) -> bool {
        matches!(self.data, NodeData::Element(_))
    }

    pub fn is_text(&self) -> bool {
        matches!(self.data, NodeData::Text(_))
    }
}
