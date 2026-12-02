//! Debug tree dumps, including the html5lib-tests tree format
//! (<https://github.com/html5lib/html5lib-tests/blob/master/tree-construction/README.md>).

use std::fmt::Write;

use crate::document::Document;
use crate::node::{Namespace, NodeData, NodeId};

/// Serialize the children of `root` in the html5lib-tests `#document` format
/// (each line starts with `| `). `<template>` contents appear under a
/// `content` pseudo-node, as the format requires.
///
/// Iterative (an explicit work stack), so arbitrarily deep trees cannot
/// overflow the call stack. Note that the format itself indents every line
/// by its depth, so the output of a very deep tree is quadratic in size.
pub fn html5lib_tree(doc: &Document, root: NodeId) -> String {
    let mut out = String::new();
    // (node, depth) in pop order.
    let mut work: Vec<(NodeId, usize)> = Vec::new();
    push_children(doc, root, 0, &mut work);
    while let Some((id, depth)) = work.pop() {
        dump_node(doc, id, depth, &mut out, &mut work);
    }
    out
}

/// Queue the children of `parent` at `depth`, first child on top.
fn push_children(doc: &Document, parent: NodeId, depth: usize, work: &mut Vec<(NodeId, usize)>) {
    let start = work.len();
    work.extend(doc.children(parent).map(|c| (c, depth)));
    if let Some(pending) = work.get_mut(start..) {
        pending.reverse();
    }
}

fn indent(out: &mut String, depth: usize) {
    out.push_str("| ");
    for _ in 0..depth {
        out.push_str("  ");
    }
}

/// Write the lines of `id` itself (its attributes and, for a template, the
/// `content` pseudo-node) and queue its children and template contents.
fn dump_node(
    doc: &Document,
    id: NodeId,
    depth: usize,
    out: &mut String,
    work: &mut Vec<(NodeId, usize)>,
) {
    indent(out, depth);
    match &doc.node(id).data {
        NodeData::Document | NodeData::DocumentFragment => {
            out.push_str("#document-fragment\n");
        }
        NodeData::Doctype(d) => {
            if d.public_id.is_empty() && d.system_id.is_empty() {
                let _ = writeln!(out, "<!DOCTYPE {}>", d.name);
            } else {
                let _ = writeln!(
                    out,
                    "<!DOCTYPE {} \"{}\" \"{}\">",
                    d.name, d.public_id, d.system_id
                );
            }
        }
        NodeData::Text(t) => {
            let _ = writeln!(out, "\"{t}\"");
        }
        NodeData::Comment(c) => {
            let _ = writeln!(out, "<!-- {c} -->");
        }
        NodeData::ProcessingInstruction { target, data } => {
            let _ = writeln!(out, "<?{target} {data}?>");
        }
        NodeData::Element(e) => {
            let prefix = match e.name.ns {
                Namespace::Svg => "svg ",
                Namespace::MathMl => "math ",
                _ => "",
            };
            let _ = writeln!(out, "<{prefix}{}>", e.name.local);
            let mut attrs: Vec<(String, &str)> = e
                .attrs
                .iter()
                .map(|a| {
                    let name = match a.name.ns {
                        Namespace::XLink => format!("xlink {}", a.name.local),
                        Namespace::Xml => format!("xml {}", a.name.local),
                        Namespace::Xmlns => format!("xmlns {}", a.name.local),
                        _ => a.name.local.to_string(),
                    };
                    (name, a.value.as_str())
                })
                .collect();
            attrs.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            for (name, value) in attrs {
                indent(out, depth + 1);
                let _ = writeln!(out, "{name}=\"{value}\"");
            }
            if let Some(contents) = e.template_contents {
                indent(out, depth + 1);
                out.push_str("content\n");
                // The children go below the contents on the stack, so the
                // contents are written first.
                push_children(doc, id, depth + 1, work);
                push_children(doc, contents, depth + 2, work);
                return;
            }
        }
    }
    push_children(doc, id, depth + 1, work);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dump_format() {
        let mut d = Document::new();
        let dt = d.create_doctype("html", "", "");
        let html = d.create_html_element("html", &[("lang", "en"), ("class", "x")]);
        d.append_child(d.root(), dt).unwrap();
        d.append_child(d.root(), html).unwrap();
        d.append_text(html, "hi").unwrap();
        assert_eq!(
            html5lib_tree(&d, d.root()),
            "| <!DOCTYPE html>\n| <html>\n|   class=\"x\"\n|   lang=\"en\"\n|   \"hi\"\n"
        );
    }

    #[test]
    fn template_contents_come_before_children() {
        let mut d = Document::new();
        let t = d.create_html_element("template", &[]);
        d.append_child(d.root(), t).unwrap();
        let contents = d.template_contents(t).unwrap();
        d.append_text(contents, "in").unwrap();
        d.append_text(t, "out").unwrap();
        assert_eq!(
            html5lib_tree(&d, d.root()),
            "| <template>\n|   content\n|     \"in\"\n|   \"out\"\n"
        );
    }

    #[test]
    fn deep_tree_does_not_recurse() {
        // The format indents by depth, so a full dump is quadratic in size;
        // a few thousand levels on a deliberately tiny stack still catch a
        // recursive implementation.
        let mut d = Document::new();
        let mut cur = d.root();
        for _ in 0..3_000 {
            let el = d.create_html_element("b", &[]);
            d.append_child(cur, el).unwrap();
            cur = el;
        }
        let dump = std::thread::Builder::new()
            .stack_size(64 * 1024)
            .spawn(move || html5lib_tree(&d, d.root()))
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(dump.lines().count(), 3_000);
        assert!(dump.ends_with(&format!("| {}<b>\n", "  ".repeat(2_999))));
    }
}
