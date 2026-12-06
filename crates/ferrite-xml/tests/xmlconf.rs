//! The W3C XML Conformance Test Suite (xmlconf), well-formedness subset:
//! "not-wf" documents must be rejected, "valid" and "invalid" ones (all
//! well-formed) accepted. Runs when the suite is vendored under
//! `tests/data/xmlconf/` (see the README there); without it the test
//! reports that it was skipped.
//!
//! Selection, for a non-validating, namespace-aware XML 1.0 (Fifth
//! Edition) processor that reads no external entities:
//! - `TYPE` `not-wf`, `valid` or `invalid` (`error` cases are not fatal);
//! - `RECOMMENDATION` XML 1.0 or Namespaces 1.0 (and their errata), not
//!   1.1; `VERSION` absent or 1.0; `EDITION` absent or including 5;
//! - not `NAMESPACE="no"` (documents that are only XML-well-formed);
//! - `not-wf` cases only with `ENTITIES="none"`: an error inside an
//!   external entity cannot be seen without reading it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use ferrite_dom::{Atom, Document, Namespace, NodeId};
use ferrite_xml::{XmlParseOptions, parse_xml_document};

/// Passing cases that must not regress, set once the suite is vendored.
const PASS_FLOOR: Option<usize> = None;

/// The per-suite catalogs (relative to `xmlconf/`) of the XML 1.0 and
/// Namespaces 1.0 tests.
const CATALOGS: &[&str] = &[
    "xmltest/xmltest.xml",
    "japanese/japanese.xml",
    "sun/sun-valid.xml",
    "sun/sun-invalid.xml",
    "sun/sun-not-wf.xml",
    "oasis/oasis.xml",
    "ibm/ibm_oasis_invalid.xml",
    "ibm/ibm_oasis_not-wf.xml",
    "ibm/ibm_oasis_valid.xml",
    "eduni/errata-2e/errata2e.xml",
    "eduni/errata-3e/errata3e.xml",
    "eduni/errata-4e/errata4e.xml",
    "eduni/namespaces/1.0/rmt-ns10.xml",
    "eduni/namespaces/errata-1e/errata1e.xml",
    "eduni/misc/ht-bh.xml",
];

fn suite_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/xmlconf/xmlconf")
}

fn attr<'d>(doc: &'d Document, n: NodeId, name: &str) -> Option<&'d str> {
    doc.element(n)?.get_attr(&Atom::from(name))
}

/// The `xml:base` chain of `n` (outermost first).
fn base_of(doc: &Document, n: NodeId) -> PathBuf {
    let mut parts: Vec<String> = doc
        .ancestors(n)
        .filter_map(|a| doc.element(a))
        .filter_map(|e| e.get_attr_ns(&Namespace::Xml, &Atom::from("base")))
        .map(str::to_string)
        .collect();
    parts.reverse();
    let mut base = PathBuf::new();
    for p in parts {
        base = base.join(p);
    }
    base
}

struct Case {
    id: String,
    path: PathBuf,
    expect_wf: bool,
}

fn selected(doc: &Document, n: NodeId) -> Option<bool> {
    let ty = attr(doc, n, "TYPE")?;
    let expect_wf = match ty {
        "not-wf" => false,
        "valid" | "invalid" => true,
        _ => return None,
    };
    let rec = attr(doc, n, "RECOMMENDATION").unwrap_or("XML1.0");
    if !(rec.starts_with("XML1.0") || rec.starts_with("NS1.0")) {
        return None;
    }
    if attr(doc, n, "VERSION").is_some_and(|v| v != "1.0") {
        return None;
    }
    if attr(doc, n, "EDITION").is_some_and(|e| !e.split_whitespace().any(|x| x == "5")) {
        return None;
    }
    if attr(doc, n, "NAMESPACE") == Some("no") {
        return None;
    }
    if !expect_wf && attr(doc, n, "ENTITIES").is_some_and(|e| e != "none") {
        return None;
    }
    Some(expect_wf)
}

fn cases(catalog: &Path) -> Vec<Case> {
    let Ok(bytes) = std::fs::read(catalog) else {
        return Vec::new();
    };
    let doc = parse_xml_document(&bytes, &XmlParseOptions::default()).document;
    let dir = catalog.parent().unwrap_or(Path::new("."));
    let test = Atom::from("TEST");
    doc.descendants(doc.root())
        .filter(|&n| doc.element(n).is_some_and(|e| e.name.local == test))
        .filter_map(|n| {
            let expect_wf = selected(&doc, n)?;
            let uri = attr(&doc, n, "URI")?;
            Some(Case {
                id: attr(&doc, n, "ID").unwrap_or(uri).to_string(),
                path: dir.join(base_of(&doc, n)).join(uri),
                expect_wf,
            })
        })
        .collect()
}

#[test]
fn xmlconf_wellformedness() {
    let root = suite_dir();
    if !root.is_dir() {
        println!(
            "xmlconf: not vendored at {} (see tests/data/xmlconf/README.md); skipped",
            root.display()
        );
        return;
    }
    let mut total = 0;
    let mut passed = 0;
    let mut failures = Vec::new();
    for catalog in CATALOGS {
        let list = cases(&root.join(catalog));
        let mut suite_pass = 0;
        for case in &list {
            let Ok(bytes) = std::fs::read(&case.path) else {
                failures.push(format!("{}: missing {}", case.id, case.path.display()));
                continue;
            };
            let result = parse_xml_document(&bytes, &XmlParseOptions::default());
            if result.error.is_none() == case.expect_wf {
                suite_pass += 1;
            } else {
                failures.push(format!(
                    "{} ({}): expected {}, got {:?}",
                    case.id,
                    if case.expect_wf { "wf" } else { "not-wf" },
                    if case.expect_wf {
                        "no error"
                    } else {
                        "an error"
                    },
                    result.error.map(|e| e.to_string())
                ));
            }
        }
        println!("xmlconf {catalog}: {suite_pass} / {}", list.len());
        total += list.len();
        passed += suite_pass;
    }
    println!("xmlconf total: {passed} / {total}");
    for f in failures.iter().take(200) {
        println!("  FAIL {f}");
    }
    if let Some(floor) = PASS_FLOOR {
        assert!(
            passed >= floor,
            "xmlconf regressed: {passed} < PASS_FLOOR {floor}"
        );
    }
}
