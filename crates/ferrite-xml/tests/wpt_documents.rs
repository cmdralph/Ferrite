//! Every XML document of the vendored WPT subset (`tests/data/wpt`: `.xht`,
//! `.xhtml`, `.xml`, `.svg`) parses; the well-formed ones without errors.
//! The documents WPT itself marks as not well-formed are listed in
//! [`NOT_WELL_FORMED`].

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use ferrite_xml::{XmlParseOptions, parse_xml_document};

/// Vendored documents that are not well-formed XML on purpose (paths
/// relative to the WPT root): empty documents and HTML served as XML.
const NOT_WELL_FORMED: &[&str] = &[
    "dom/nodes/Document-createElement-namespace-tests/empty.svg",
    "dom/nodes/Document-createElement-namespace-tests/empty.xhtml",
    "dom/nodes/Document-createElement-namespace-tests/empty.xml",
    "dom/nodes/Document-createElement-namespace-tests/minimal_html.svg",
    "dom/nodes/Document-createElement-namespace-tests/minimal_html.xhtml",
    "dom/nodes/Document-createElement-namespace-tests/minimal_html.xml",
];

fn xml_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            xml_files(&path, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e, "xht" | "xhtml" | "xml" | "svg"))
        {
            out.push(path);
        }
    }
}

#[test]
fn wpt_xml_documents_are_well_formed() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/wpt");
    let mut files = Vec::new();
    xml_files(&root, &mut files);
    files.sort();
    let mut failures = Vec::new();
    for path in &files {
        let bytes = std::fs::read(path).unwrap();
        let result = parse_xml_document(&bytes, &XmlParseOptions::default());
        let id = path
            .strip_prefix(&root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        if let Some(e) = result.error
            && !NOT_WELL_FORMED.contains(&id.as_str())
        {
            failures.push(format!("{id}: {e}"));
        }
    }
    println!(
        "WPT XML documents: {} / {} well-formed",
        files.len() - failures.len(),
        files.len()
    );
    assert!(
        files.len() > 1000,
        "WPT subset not found at {}",
        root.display()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
