//! Debug tree dumps, including the html5lib-tests tree format
//! (<https://github.com/html5lib/html5lib-tests/blob/master/tree-construction/README.md>).

use std::fmt::Write;

use crate::document::Document;
use crate::node::{Namespace, NodeData, NodeId};

/// Serialize the children of `root` in the html5lib-tests `#document` format
/// (each line starts with `| `). `<template>` contents appear under a
/// `content` pseudo-node, as the format requires.
pub fn html5lib_tree(doc: &Document, root: NodeId) -> String {
    let mut out = String::new();
    for child in doc.children(root) {
        dump_node(doc, child, 0, &mut out);
    }
    out
}

fn indent(out: &mut String, depth: usize) {
    out.push_str("| ");
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn dump_node(doc: &Document, id: NodeId, depth: usize, out: &mut String) {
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
                for c in doc.children(contents) {
                    dump_node(doc, c, depth + 2, out);
                }
            }
        }
    }
    for c in doc.children(id) {
        dump_node(doc, c, depth + 1, out);
    }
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
}
