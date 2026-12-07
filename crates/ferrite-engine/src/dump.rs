//! Text dumps of a page's DOM, computed styles, fragment tree and display
//! list, for debugging, tests and the CLI.

use std::fmt::Write as _;

use ferrite_css::StyleMap;
use ferrite_dom::{Document, NodeData, NodeId};
use ferrite_layout::LayoutTree;
use ferrite_layout::fragment::{BoxFragmentKind, Fragment};
use ferrite_paint::{DisplayItem, DisplayList};

/// Lines emitted at most per dump (huge pages).
const MAX_LINES: usize = 200_000;

/// `tag#id.class1.class2` for an element, `#text` etc. otherwise.
pub(crate) fn describe_node(doc: &Document, node: NodeId) -> String {
    let Some(n) = doc.get(node) else {
        return "?".into();
    };
    match &n.data {
        NodeData::Element(e) => {
            let mut s = e.local_name().as_str().to_string();
            if let Some(id) = &e.id {
                s.push('#');
                s.push_str(id.as_str());
            }
            for c in &e.classes {
                s.push('.');
                s.push_str(c.as_str());
            }
            s
        }
        NodeData::Text(_) => "#text".into(),
        NodeData::Comment(_) => "#comment".into(),
        NodeData::Document => "#document".into(),
        NodeData::Doctype(_) => "#doctype".into(),
        NodeData::DocumentFragment => "#fragment".into(),
        NodeData::ProcessingInstruction { .. } => "#pi".into(),
    }
}

/// The DOM in html5lib test format.
pub(crate) fn dump_dom(doc: &Document) -> String {
    ferrite_dom::dump::html5lib_tree(doc, doc.root())
}

/// A summary of every element's computed style.
pub(crate) fn dump_styles(doc: &Document, styles: &StyleMap) -> String {
    let mut out = String::new();
    let mut stack: Vec<(NodeId, usize)> = vec![(doc.root(), 0)];
    let mut lines = 0;
    while let Some((n, depth)) = stack.pop() {
        if doc.is_element(n) {
            lines += 1;
            if lines > MAX_LINES {
                out.push_str("…\n");
                break;
            }
            let indent = "  ".repeat(depth.min(64));
            match styles.get(n) {
                Some(s) => {
                    let _ = writeln!(
                        out,
                        "{indent}{}: display={:?} position={:?} float={:?} width={:?} height={:?} font-size={} color={:?} background={:?}",
                        describe_node(doc, n),
                        s.display(),
                        s.position(),
                        s.box_.float,
                        s.box_.width,
                        s.box_.height,
                        s.font_size(),
                        s.color(),
                        s.background_color(),
                    );
                }
                None => {
                    let _ = writeln!(out, "{indent}{}: (no style)", describe_node(doc, n));
                }
            }
        }
        let children: Vec<NodeId> = doc.children(n).collect();
        let child_depth = if doc.is_element(n) { depth + 1 } else { depth };
        for c in children.into_iter().rev() {
            stack.push((c, child_depth));
        }
    }
    out
}

fn rect_str(r: &ferrite_gfx::Rect) -> String {
    format!("({}, {}) {}×{}", r.x(), r.y(), r.width(), r.height())
}

/// The fragment tree, one fragment per line (rects relative to the parent
/// fragment, as layout stores them).
pub(crate) fn dump_layout(doc: &Document, layout: &LayoutTree) -> String {
    let mut out = String::new();
    let tree = layout.fragments();
    let _ = writeln!(
        out,
        "content size {}×{}, initial containing block {}",
        layout.content_size().width,
        layout.content_size().height,
        rect_str(&tree.initial_containing_block)
    );
    let Some(root) = tree.root.as_ref() else {
        out.push_str("(no fragments)\n");
        return out;
    };
    let root = Fragment::Box(root.clone());
    let mut stack: Vec<(&Fragment, usize)> = vec![(&root, 0)];
    let mut lines = 0;
    while let Some((f, depth)) = stack.pop() {
        lines += 1;
        if lines > MAX_LINES {
            out.push_str("…\n");
            break;
        }
        let indent = "  ".repeat(depth.min(64));
        match f {
            Fragment::Box(b) => {
                let kind = match &b.kind {
                    BoxFragmentKind::Block => "Block".to_string(),
                    BoxFragmentKind::Inline { .. } => "Inline".to_string(),
                    BoxFragmentKind::AtomicInline => "AtomicInline".to_string(),
                    BoxFragmentKind::Replaced(r) => format!("Replaced({r:?})"),
                    BoxFragmentKind::Marker => "Marker".to_string(),
                    BoxFragmentKind::CollapsedBorders(c) => {
                        format!("CollapsedBorders({} pieces)", c.segments.len())
                    }
                };
                let node = b
                    .node
                    .map(|n| describe_node(doc, n))
                    .unwrap_or_else(|| "anonymous".into());
                let pseudo = b.pseudo.map(|p| format!("::{p:?}")).unwrap_or_default();
                let _ = writeln!(
                    out,
                    "{indent}{kind} {node}{pseudo} {}{}",
                    rect_str(&b.border_box),
                    b.scroll_id
                        .map(|id| format!(" scroll#{id}"))
                        .unwrap_or_default()
                );
                for c in b.children.iter().rev() {
                    stack.push((c, depth + 1));
                }
            }
            Fragment::Line(l) => {
                let _ = writeln!(
                    out,
                    "{indent}Line {} baseline {}",
                    rect_str(&l.rect),
                    l.baseline
                );
                for c in l.children.iter().rev() {
                    stack.push((c, depth + 1));
                }
            }
            Fragment::Text(t) => {
                let text: String = t.text.chars().take(80).collect();
                let _ = writeln!(out, "{indent}Text {:?} {}", text, rect_str(&t.rect));
            }
        }
    }
    out
}

/// The display list, one item per line.
pub(crate) fn dump_display_list(list: &DisplayList) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "canvas {}×{} {:?}, {} items, {} images",
        list.canvas_size.width,
        list.canvas_size.height,
        list.canvas_color,
        list.items.len(),
        list.images.len()
    );
    let mut depth = 0usize;
    for item in list.items.iter().take(MAX_LINES) {
        if matches!(
            item,
            DisplayItem::PopClip
                | DisplayItem::PopStackingContext
                | DisplayItem::PopScrollFrame
                | DisplayItem::PopStickyFrame
        ) {
            depth = depth.saturating_sub(1);
        }
        let mut line = format!("{item:?}");
        if line.len() > 300 {
            let mut end = 300;
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            line.truncate(end);
            line.push('…');
        }
        let _ = writeln!(out, "{}{line}", "  ".repeat(depth.min(64)));
        if matches!(
            item,
            DisplayItem::PushClip { .. }
                | DisplayItem::PushClipPath(_)
                | DisplayItem::PushTextClip { .. }
                | DisplayItem::PushStackingContext(_)
                | DisplayItem::PushScrollFrame { .. }
                | DisplayItem::PushStickyFrame(_)
        ) {
            depth += 1;
        }
    }
    out
}
