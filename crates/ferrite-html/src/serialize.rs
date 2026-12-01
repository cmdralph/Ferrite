//! HTML fragment serialization (WHATWG HTML §13.3 "Serializing HTML
//! fragments"): the `innerHTML`/`outerHTML` getters.
//!
//! The traversal is iterative (an explicit work stack), so arbitrarily deep
//! trees — including ones built by script, which the parser's depth limit
//! does not cover — cannot overflow the call stack. Shadow roots, `is`
//! values and custom element registries do not exist in the DOM yet, so the
//! corresponding steps never apply.

use ferrite_dom::{Document, ElementData, Namespace, NodeData, NodeId, QualName};

/// Options for serialization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SerializeOptions {
    /// Whether scripting is enabled for the nodes: text inside an HTML
    /// `noscript` element is then emitted literally (§13.3). Default: `true`.
    pub scripting: bool,
}

impl Default for SerializeOptions {
    fn default() -> Self {
        Self { scripting: true }
    }
}

/// The HTML fragment serialization algorithm (§13.3): serialize the
/// children of `node` (an element, document or fragment; a `template`
/// serializes its template contents). This is the `innerHTML` getter.
pub fn serialize_children(doc: &Document, node: NodeId) -> String {
    serialize_children_with(doc, node, &SerializeOptions::default())
}

/// [`serialize_children`] with explicit options.
pub fn serialize_children_with(doc: &Document, node: NodeId, opts: &SerializeOptions) -> String {
    let mut out = String::new();
    if let NodeData::Element(e) = doc.data(node) {
        if serializes_as_void(e) {
            return out;
        }
        let content = e
            .template_contents
            .filter(|_| is_html_template(e))
            .unwrap_or(node);
        serialize_list(doc, child_work(doc, content), opts, &mut out);
    } else {
        serialize_list(doc, child_work(doc, node), opts, &mut out);
    }
    out
}

/// Serialize `node` itself followed by its descendants (the `outerHTML`
/// getter for elements). Documents and fragments serialize their children;
/// other nodes serialize as they would as a child.
pub fn serialize_node(doc: &Document, node: NodeId) -> String {
    serialize_node_with(doc, node, &SerializeOptions::default())
}

/// [`serialize_node`] with explicit options.
pub fn serialize_node_with(doc: &Document, node: NodeId, opts: &SerializeOptions) -> String {
    match doc.data(node) {
        NodeData::Document | NodeData::DocumentFragment => serialize_children_with(doc, node, opts),
        _ => {
            let mut out = String::new();
            serialize_list(doc, vec![Work::Node(node)], opts, &mut out);
            out
        }
    }
}

/// An element "serializes as void" if it is a void element or one of the
/// legacy names listed in §13.3 (HTML namespace only).
fn serializes_as_void(e: &ElementData) -> bool {
    e.name.ns == Namespace::Html
        && matches!(
            e.name.local.as_str(),
            "area"
                | "base"
                | "br"
                | "col"
                | "embed"
                | "hr"
                | "img"
                | "input"
                | "link"
                | "meta"
                | "source"
                | "track"
                | "wbr"
                | "basefont"
                | "bgsound"
                | "frame"
                | "keygen"
                | "param"
        )
}

fn is_html_template(e: &ElementData) -> bool {
    e.name.ns == Namespace::Html && e.name.local.as_str() == "template"
}

enum Work {
    /// Serialize this node (and its subtree).
    Node(NodeId),
    /// Emit the end tag of this element.
    EndTag(NodeId),
}

/// Work items for the children of `parent`, in pop order (reversed).
fn child_work(doc: &Document, parent: NodeId) -> Vec<Work> {
    let mut v: Vec<Work> = doc.children(parent).map(Work::Node).collect();
    v.reverse();
    v
}

/// The element's tag name for serialization: the local name for HTML, SVG
/// and MathML elements, otherwise the qualified name.
fn push_tag_name(out: &mut String, name: &QualName) {
    match name.ns {
        Namespace::Html | Namespace::Svg | Namespace::MathMl => out.push_str(&name.local),
        _ => push_qualified(out, name),
    }
}

fn push_qualified(out: &mut String, name: &QualName) {
    if let Some(prefix) = &name.prefix {
        out.push_str(prefix);
        out.push(':');
    }
    out.push_str(&name.local);
}

/// An attribute's serialized name (§13.3).
fn push_attr_name(out: &mut String, name: &QualName) {
    match name.ns {
        Namespace::None => out.push_str(&name.local),
        Namespace::Xml => {
            out.push_str("xml:");
            out.push_str(&name.local);
        }
        Namespace::Xmlns if name.local.as_str() == "xmlns" => out.push_str("xmlns"),
        Namespace::Xmlns => {
            out.push_str("xmlns:");
            out.push_str(&name.local);
        }
        Namespace::XLink => {
            out.push_str("xlink:");
            out.push_str(&name.local);
        }
        _ => push_qualified(out, name),
    }
}

/// "Escaping a string" (§13.3): `&`, U+00A0, `<` and `>` always; `"` in
/// attribute mode.
fn push_escaped(out: &mut String, s: &str, attribute_mode: bool) {
    let mut last = 0;
    for (i, c) in s.char_indices() {
        let replacement = match c {
            '&' => "&amp;",
            '\u{A0}' => "&nbsp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' if attribute_mode => "&quot;",
            _ => continue,
        };
        out.push_str(s.get(last..i).unwrap_or(""));
        out.push_str(replacement);
        last = i + c.len_utf8();
    }
    out.push_str(s.get(last..).unwrap_or(""));
}

/// Whether a Text child of `parent` is emitted literally (§13.3 "If current
/// node is a Text node").
fn is_raw_text_parent(doc: &Document, parent: Option<NodeId>, opts: &SerializeOptions) -> bool {
    let Some(e) = parent.and_then(|p| doc.element(p)) else {
        return false;
    };
    if e.name.ns != Namespace::Html {
        return false;
    }
    match e.name.local.as_str() {
        "style" | "script" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext" => true,
        "noscript" => opts.scripting,
        _ => false,
    }
}

fn serialize_list(doc: &Document, mut work: Vec<Work>, opts: &SerializeOptions, out: &mut String) {
    while let Some(item) = work.pop() {
        match item {
            Work::EndTag(id) => {
                if let Some(e) = doc.element(id) {
                    out.push_str("</");
                    push_tag_name(out, &e.name);
                    out.push('>');
                }
            }
            Work::Node(id) => match doc.data(id) {
                NodeData::Element(e) => {
                    out.push('<');
                    push_tag_name(out, &e.name);
                    for a in &e.attrs {
                        out.push(' ');
                        push_attr_name(out, &a.name);
                        out.push_str("=\"");
                        push_escaped(out, &a.value, true);
                        out.push('"');
                    }
                    out.push('>');
                    if serializes_as_void(e) {
                        continue;
                    }
                    work.push(Work::EndTag(id));
                    let content = e
                        .template_contents
                        .filter(|_| is_html_template(e))
                        .unwrap_or(id);
                    work.extend(child_work(doc, content));
                }
                NodeData::Text(t) => {
                    if is_raw_text_parent(doc, doc.parent(id), opts) {
                        out.push_str(t);
                    } else {
                        push_escaped(out, t, false);
                    }
                }
                NodeData::Comment(c) => {
                    out.push_str("<!--");
                    out.push_str(c);
                    out.push_str("-->");
                }
                NodeData::ProcessingInstruction { target, data } => {
                    out.push_str("<?");
                    out.push_str(target);
                    out.push(' ');
                    out.push_str(data);
                    out.push_str("?>");
                }
                NodeData::Doctype(d) => {
                    out.push_str("<!DOCTYPE ");
                    out.push_str(&d.name);
                    out.push('>');
                }
                NodeData::Document | NodeData::DocumentFragment => {
                    work.extend(child_work(doc, id));
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping() {
        let mut s = String::new();
        push_escaped(&mut s, "a&b<c>d\"e\u{A0}f", false);
        assert_eq!(s, "a&amp;b&lt;c&gt;d\"e&nbsp;f");
        let mut s = String::new();
        push_escaped(&mut s, "a&b<c>d\"e", true);
        assert_eq!(s, "a&amp;b&lt;c&gt;d&quot;e");
    }

    #[test]
    fn builds_by_hand() {
        let mut d = Document::new();
        let div = d.create_html_element("div", &[("title", "x\"y")]);
        let br = d.create_html_element("br", &[]);
        let style = d.create_html_element("style", &[]);
        d.append_text(div, "1 < 2").unwrap();
        d.append_child(div, br).unwrap();
        d.append_child(div, style).unwrap();
        d.append_text(style, "a > b & c").unwrap();
        assert_eq!(
            serialize_node(&d, div),
            "<div title=\"x&quot;y\">1 &lt; 2<br><style>a > b & c</style></div>"
        );
        assert_eq!(
            serialize_children(&d, div),
            "1 &lt; 2<br><style>a > b & c</style>"
        );
        assert_eq!(serialize_children(&d, br), "");
    }

    #[test]
    fn deep_tree_does_not_recurse() {
        let mut d = Document::new();
        // Build bottom-up so each insertion's cycle check is O(1).
        let mut cur = d.create_html_element("span", &[]);
        for _ in 1..100_000 {
            let parent = d.create_html_element("span", &[]);
            d.append_child(parent, cur).unwrap();
            cur = parent;
        }
        let root = d.create_html_element("div", &[]);
        d.append_child(root, cur).unwrap();
        let s = serialize_children(&d, root);
        assert_eq!(s.len(), 100_000 * "<span></span>".len());
    }
}
