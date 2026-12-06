//! XML serialization of DOM nodes (DOM Parsing and Serialization, "XML
//! serialization", with the "require well-formed" flag unset), for
//! `XMLSerializer`-style output, devtools, and the parser's round-trip
//! check.
//!
//! The output reparses to the same tree when the tree came from
//! [`crate::parse_xml_document`]: namespace declarations are emitted where
//! the DOM has its `xmlns` attributes, and a declaration is generated only
//! when an element or attribute namespace is not in scope (trees built by
//! script or the HTML parser). Beyond the DOM Parsing algorithm, tab, line
//! feed and carriage return are escaped in attribute values and carriage
//! return in text, so attribute-value normalization and end-of-line
//! handling on reparsing restore them exactly. CDATA sections are not
//! represented in the DOM; their text is escaped like any other text. An
//! HTML `template` element is serialized with its template contents.
//!
//! Iterative: trees of any depth serialize without recursion.

use std::collections::HashMap;

use ferrite_dom::{Atom, Document, Namespace, NodeData, NodeId, atoms};

/// HTML void elements (HTML §13.1.2) plus the legacy ones DOM Parsing
/// serializes the same way: written `<br />` when they have no children.
const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];

/// Serialize the children of the Document node (the doctype, comments,
/// processing instructions and the document element).
pub fn serialize_document(doc: &Document) -> String {
    serialize_children(doc, doc.root())
}

/// Serialize `node` and its descendants (`outerHTML` for XML).
pub fn serialize_node(doc: &Document, node: NodeId) -> String {
    let mut s = Serializer::new(doc);
    s.run(node, true);
    s.out
}

/// Serialize the children of `node` (`innerHTML` for XML).
pub fn serialize_children(doc: &Document, node: NodeId) -> String {
    let mut s = Serializer::new(doc);
    s.run(node, false);
    s.out
}

enum Step {
    Enter(NodeId),
    /// Close an element: its tag name and the scope mark to restore.
    Exit(String, usize),
}

struct Serializer<'d> {
    doc: &'d Document,
    out: String,
    /// In-scope bindings: prefix (`None` = default namespace) → namespace.
    bindings: HashMap<Option<Atom>, Vec<Namespace>>,
    undo: Vec<Option<Atom>>,
    generated: usize,
}

impl<'d> Serializer<'d> {
    fn new(doc: &'d Document) -> Self {
        let mut bindings = HashMap::new();
        bindings.insert(Some(Atom::from("xml")), vec![Namespace::Xml]);
        Self {
            doc,
            out: String::new(),
            bindings,
            undo: Vec::new(),
            generated: 0,
        }
    }

    fn lookup(&self, prefix: &Option<Atom>) -> Namespace {
        self.bindings
            .get(prefix)
            .and_then(|v| v.last())
            .cloned()
            .unwrap_or_default()
    }

    fn bind(&mut self, prefix: Option<Atom>, ns: Namespace) {
        self.bindings.entry(prefix.clone()).or_default().push(ns);
        self.undo.push(prefix);
    }

    fn pop_to(&mut self, mark: usize) {
        while self.undo.len() > mark {
            if let Some(p) = self.undo.pop()
                && let Some(v) = self.bindings.get_mut(&p)
            {
                v.pop();
            }
        }
    }

    /// The children to serialize for `node` (template contents for an
    /// HTML template).
    fn child_parent(&self, node: NodeId) -> NodeId {
        self.doc.template_contents(node).unwrap_or(node)
    }

    fn run(&mut self, node: NodeId, include_self: bool) {
        let mut stack: Vec<Step> = Vec::new();
        if include_self {
            stack.push(Step::Enter(node));
        } else {
            let parent = self.child_parent(node);
            let kids: Vec<NodeId> = self.doc.children(parent).collect();
            stack.extend(kids.into_iter().rev().map(Step::Enter));
        }
        while let Some(step) = stack.pop() {
            match step {
                Step::Exit(name, mark) => {
                    self.out.push_str("</");
                    self.out.push_str(&name);
                    self.out.push('>');
                    self.pop_to(mark);
                }
                Step::Enter(n) => self.enter(n, &mut stack),
            }
        }
    }

    fn enter(&mut self, n: NodeId, stack: &mut Vec<Step>) {
        let doc = self.doc;
        match doc.data(n) {
            NodeData::Text(t) => escape_text(t, &mut self.out),
            NodeData::Comment(t) => {
                self.out.push_str("<!--");
                self.out.push_str(t);
                self.out.push_str("-->");
            }
            NodeData::ProcessingInstruction { target, data } => {
                self.out.push_str("<?");
                self.out.push_str(target);
                self.out.push(' ');
                self.out.push_str(data);
                self.out.push_str("?>");
            }
            NodeData::Doctype(d) => {
                self.out.push_str("<!DOCTYPE ");
                self.out.push_str(&d.name);
                if !d.public_id.is_empty() {
                    self.out.push_str(" PUBLIC ");
                    push_literal(&d.public_id, &mut self.out);
                    self.out.push(' ');
                    push_literal(&d.system_id, &mut self.out);
                } else if !d.system_id.is_empty() {
                    self.out.push_str(" SYSTEM ");
                    push_literal(&d.system_id, &mut self.out);
                }
                self.out.push('>');
            }
            NodeData::Document | NodeData::DocumentFragment => {
                let kids: Vec<NodeId> = doc.children(n).collect();
                stack.extend(kids.into_iter().rev().map(Step::Enter));
            }
            NodeData::Element(e) => {
                let mark = self.undo.len();
                // The element's own declarations come into scope first.
                for a in &e.attrs {
                    if a.name.ns != Namespace::Xmlns {
                        continue;
                    }
                    if a.name.prefix.is_none() && a.name.local == atoms::XMLNS {
                        self.bind(None, Namespace::from_url(&a.value));
                    } else if a.name.prefix.is_some() {
                        self.bind(Some(a.name.local.clone()), Namespace::from_url(&a.value));
                    }
                }
                let mut extra: Vec<(String, String)> = Vec::new();
                let tag = self.tag_name(&e.name, &mut extra);
                self.out.push('<');
                self.out.push_str(&tag);
                let named: Vec<(String, &str, bool)> = e
                    .attrs
                    .iter()
                    .map(|a| {
                        let name = self.attribute_name(&a.name, &mut extra);
                        (name, a.value.as_str(), a.name.ns == Namespace::Xmlns)
                    })
                    .collect();
                for (name, value) in &extra {
                    self.out.push(' ');
                    self.out.push_str(name);
                    self.out.push_str("=\"");
                    escape_attr(value, &mut self.out);
                    self.out.push('"');
                }
                for (name, value, is_declaration) in named {
                    // A generated declaration replaces a conflicting one
                    // (only possible in trees not built by the parser).
                    if is_declaration && extra.iter().any(|(n, _)| *n == name) {
                        continue;
                    }
                    self.out.push(' ');
                    self.out.push_str(&name);
                    self.out.push_str("=\"");
                    escape_attr(value, &mut self.out);
                    self.out.push('"');
                }
                let parent = self.child_parent(n);
                let kids: Vec<NodeId> = doc.children(parent).collect();
                if kids.is_empty() {
                    if e.name.ns == Namespace::Html {
                        if VOID_ELEMENTS.contains(&e.name.local.as_str()) {
                            self.out.push_str(" />");
                        } else {
                            self.out.push_str("></");
                            self.out.push_str(&tag);
                            self.out.push('>');
                        }
                    } else {
                        self.out.push_str("/>");
                    }
                    self.pop_to(mark);
                    return;
                }
                self.out.push('>');
                stack.push(Step::Exit(tag, mark));
                stack.extend(kids.into_iter().rev().map(Step::Enter));
            }
        }
    }

    /// The qualified name to write for an element, declaring its namespace
    /// when it is not in scope.
    fn tag_name(
        &mut self,
        name: &ferrite_dom::QualName,
        extra: &mut Vec<(String, String)>,
    ) -> String {
        match &name.prefix {
            Some(p) => {
                if self.lookup(&Some(p.clone())) != name.ns {
                    if name.ns == Namespace::None {
                        // A prefixed name without a namespace cannot be
                        // written; drop the prefix and undeclare the default.
                        if self.lookup(&None) != Namespace::None {
                            self.bind(None, Namespace::None);
                            extra.push(("xmlns".into(), String::new()));
                        }
                        return name.local.to_string();
                    }
                    self.bind(Some(p.clone()), name.ns.clone());
                    extra.push((format!("xmlns:{p}"), name.ns.url().to_string()));
                }
                format!("{p}:{}", name.local)
            }
            None => {
                if self.lookup(&None) != name.ns {
                    self.bind(None, name.ns.clone());
                    extra.push(("xmlns".into(), name.ns.url().to_string()));
                }
                name.local.to_string()
            }
        }
    }

    /// The qualified name to write for an attribute, declaring a prefix for
    /// its namespace when needed.
    fn attribute_name(
        &mut self,
        name: &ferrite_dom::QualName,
        extra: &mut Vec<(String, String)>,
    ) -> String {
        match &name.ns {
            Namespace::None => name.local.to_string(),
            Namespace::Xmlns => {
                if name.prefix.is_none() && name.local == atoms::XMLNS {
                    "xmlns".into()
                } else {
                    format!("xmlns:{}", name.local)
                }
            }
            Namespace::Xml => format!("xml:{}", name.local),
            ns => {
                if let Some(p) = &name.prefix
                    && self.lookup(&Some(p.clone())) == *ns
                {
                    return format!("{p}:{}", name.local);
                }
                // Any prefix already bound to the namespace.
                let bound = self
                    .bindings
                    .iter()
                    .find(|(k, v)| k.is_some() && v.last() == Some(ns))
                    .and_then(|(k, _)| k.clone());
                if let Some(p) = bound {
                    return format!("{p}:{}", name.local);
                }
                let prefix = match &name.prefix {
                    Some(p) if self.lookup(&Some(p.clone())) == Namespace::None => p.clone(),
                    _ => loop {
                        self.generated += 1;
                        let candidate = Atom::from(format!("ns{}", self.generated).as_str());
                        if self.lookup(&Some(candidate.clone())) == Namespace::None {
                            break candidate;
                        }
                    },
                };
                self.bind(Some(prefix.clone()), ns.clone());
                extra.push((format!("xmlns:{prefix}"), ns.url().to_string()));
                format!("{prefix}:{}", name.local)
            }
        }
    }
}

/// A quoted literal (system or public identifier).
fn push_literal(s: &str, out: &mut String) {
    let q = if s.contains('"') { '\'' } else { '"' };
    out.push(q);
    out.push_str(s);
    out.push(q);
}

fn escape_text(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
}

fn escape_attr(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
}
