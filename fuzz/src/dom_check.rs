//! Structural invariants of parser-built DOM trees.

use std::collections::HashSet;

use ferrite_dom::{Document, Namespace, NodeData, NodeId};
use ferrite_html::MAX_TREE_DEPTH;

/// Slack over [`MAX_TREE_DEPTH`] for the tree depth measured from the root
/// passed to [`check_tree`]: the document node itself, the elements the
/// "text" insertion mode may push one past the limit, a text child at the
/// bottom. Template contents fragments do not count as a level.
pub const DEPTH_SLACK: usize = 8;

/// Summary of a checked tree.
#[derive(Clone, Copy, Debug, Default)]
pub struct TreeStats {
    pub nodes: usize,
    pub max_depth: usize,
}

/// Walks the tree under `root` (descending into template contents) and
/// asserts that the arena links are consistent (parent, sibling and
/// last-child pointers agree; no cycles; template contents are detached
/// fragments), that the depth stays within the parser's documented bound
/// and that elements carry no duplicate attributes.
pub fn check_tree(doc: &Document, root: NodeId) -> TreeStats {
    let limit = doc.len();
    let mut stats = TreeStats::default();
    let mut stack = vec![(root, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        stats.nodes += 1;
        assert!(
            stats.nodes <= limit,
            "tree under {root:?} visits more nodes than the arena holds: cycle"
        );
        stats.max_depth = stats.max_depth.max(depth);
        assert!(
            depth <= MAX_TREE_DEPTH + DEPTH_SLACK,
            "tree depth {depth} exceeds MAX_TREE_DEPTH ({MAX_TREE_DEPTH}) + {DEPTH_SLACK}"
        );

        let mut prev: Option<NodeId> = None;
        let mut child = doc.first_child(node);
        let mut siblings = 0usize;
        while let Some(c) = child {
            siblings += 1;
            assert!(siblings <= limit, "sibling list of {node:?} is cyclic");
            assert_eq!(
                doc.parent(c),
                Some(node),
                "child {c:?} has the wrong parent"
            );
            assert_eq!(doc.prev_sibling(c), prev, "prev_sibling of {c:?} is wrong");
            stack.push((c, depth + 1));
            prev = Some(c);
            child = doc.next_sibling(c);
        }
        assert_eq!(
            doc.last_child(node),
            prev,
            "last_child of {node:?} is wrong"
        );

        match doc.data(node) {
            NodeData::Element(e) => {
                assert!(!e.name.local.as_str().is_empty(), "element with empty name");
                if e.name.ns == Namespace::Html {
                    assert!(
                        !e.name
                            .local
                            .as_str()
                            .bytes()
                            .any(|b| b.is_ascii_uppercase()),
                        "HTML element name {:?} is not lowercase",
                        e.name.local
                    );
                }
                // Linear-time duplicate check (a quadratic check here would
                // mask the parser's own timing on attribute-heavy inputs).
                let mut seen = HashSet::with_capacity(e.attrs.len());
                for a in &e.attrs {
                    assert!(
                        seen.insert((&a.name.ns, &a.name.local)),
                        "duplicate attribute {:?} on {:?}",
                        a.name,
                        e.name
                    );
                }
                if let Some(contents) = e.template_contents {
                    assert!(
                        matches!(doc.data(contents), NodeData::DocumentFragment),
                        "template contents is not a fragment"
                    );
                    assert_eq!(doc.parent(contents), None, "template contents is attached");
                    // The contents fragment adds no parser stack depth:
                    // its children sit directly above the template.
                    stack.push((contents, depth));
                }
            }
            NodeData::Text(_)
            | NodeData::Comment(_)
            | NodeData::ProcessingInstruction { .. }
            | NodeData::Doctype(_) => {
                assert!(prev.is_none(), "leaf node {node:?} has children");
            }
            NodeData::Document | NodeData::DocumentFragment => {}
        }
    }
    stats
}
