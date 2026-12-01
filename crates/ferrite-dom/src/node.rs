//! Node payload types.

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
        self.refresh_caches();
        old
    }

    /// Set (or add) a namespaced attribute matching on `(ns, local)`.
    pub fn set_attr_ns(&mut self, name: QualName, value: impl Into<String>) -> Option<String> {
        let value = value.into();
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
        self.refresh_caches();
        old
    }

    pub fn remove_attr(&mut self, local: &Atom) -> Option<String> {
        let pos = self
            .attrs
            .iter()
            .position(|a| a.name.ns == Namespace::None && &a.name.local == local)?;
        let a = self.attrs.remove(pos);
        self.refresh_caches();
        Some(a.value)
    }

    /// Add each attribute whose name isn't already present (the parser's
    /// "add the attribute ... if not already present" step). Returns true if any were added.
    pub fn add_attrs_if_missing(&mut self, attrs: impl IntoIterator<Item = Attribute>) -> bool {
        let mut changed = false;
        for attr in attrs {
            if !self
                .attrs
                .iter()
                .any(|a| a.name.ns == attr.name.ns && a.name.local == attr.name.local)
            {
                self.attrs.push(attr);
                changed = true;
            }
        }
        if changed {
            self.refresh_caches();
        }
        changed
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
