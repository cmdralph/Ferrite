//! Ferrite's DOM: an arena of nodes addressed by [`NodeId`] (WHATWG DOM §4).
//!
//! Design: one [`Document`] owns a `Vec` of nodes; tree links are ids, not
//! pointers, so the tree is `Send + Sync`, trivially cloneable, has no
//! reference cycles, and can be read in parallel by the style system.
//! Every node carries [`NodeFlags`] dirty bits that drive incremental restyle,
//! relayout and repaint.

pub mod atom;
pub mod document;
pub mod dump;
pub mod mutation;
pub mod node;

pub use atom::{Atom, atoms};
pub use document::{Ancestors, Children, Descendants, Document, DocumentKind, HierarchyError};
pub use mutation::{MAX_JOURNAL, Mutation, Mutations};
pub use node::{
    Attribute, DoctypeData, ElementData, ElementState, Namespace, Node, NodeData, NodeFlags,
    NodeId, QualName, QuirksMode,
};
