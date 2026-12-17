//! Test discovery: which files are reftests or testharness.js tests, what
//! reftests are compared with, with which fuzziness, and which ones cannot
//! run yet.
//!
//! WPT conventions implemented here (WPT "Test Types", "File Name
//! Flags", "Reftests"; manifest `tools/manifest/sourcefile.py`):
//!
//! - A **reftest** is a document (`.html`, `.htm`, `.xht`, `.xhtml`,
//!   `.svg`) with at least one `<link rel=match>` or `<link rel=mismatch>`.
//!   Reference files with their own reference links are reftests too, and
//!   form **reference chains** (see [`crate::runner`] for their semantics).
//! - Not tests: files in `resources`, `support` or `tools` directories, the
//!   top-level `common` directory, `css/common`, `css/CSS2/archive`; file
//!   names starting with `.`; `crashtests` directories and `-crash`,
//!   `-manual` and `-visual` files (other test types).
//! - testharness.js tests are not reftests, even with reference links. They
//!   are a second kind of test ([`TestKind::Testharness`]), reported and
//!   baselined separately: HTML and XHTML documents with a `<script src>`
//!   ending in `testharness.js`, and the window variant of every
//!   `.any.js` / `.window.js` file, whose test id is the wrapper
//!   document's (`dom/x.any.html`, `dom/x.window.html`; see
//!   [`crate::testharness`]). A file with **variants** (`<meta
//!   name=variant content="?a=b">`, `// META: variant=?a=b`) is one test per
//!   variant, with the id and the URL of the variant (`dom/x.html?a=b`), and
//!   the bare file is not a test, as in WPT's manifest (a variant is empty,
//!   or starts with `?` or `#`; others are ignored with a note). Worker
//!   tests cannot run: a `.worker.js` file, and a `.any.js` file whose
//!   `// META: global=` leaves out `window`, are NOTRUN entries (`needs a
//!   worker global`) under the ids WPT gives them (`dom/x.worker.html`,
//!   `dom/x.any.worker.html`). The worker variants of a `.any.js` file that
//!   also has a window variant are not listed. The same NOTRUN rules apply
//!   as for reftests (`.https.` etc., SVG documents, a root-relative script or
//!   `META: script=` include that is not vendored: `/resources/testdriver.js`,
//!   `/common/*.js`, ...), except that a `.sub.` file is run when the
//!   harness's server can substitute every `{{…}}` in it. Every testharness.js
//!   test is loaded from that server ([`Load::Http`], [`crate::server`]).
//! - **NOTRUN** (discovered and counted, but not rendered): print reftests
//!   (`-print` files or a `print` directory: they need paged rendering),
//!   `<meta name=flags>` containing `paged`, `interact`, `userstyle` or
//!   `animated`; `.sub.` reftests and `.https.`/`.h2.`/`.www.` files (they need
//!   wptserve); SVG documents (no SVG support); missing or non-local
//!   references; a root-relative `<script src>` (WPT's shared helpers, such
//!   as `/common/reftest-wait.js`) that is not in the vendored subset.
//! - Reftest documents that need HTTP (`<meta name=flags content=http>`, or
//!   a `.headers` file next to the document) are loaded from the loopback
//!   server ([`Load::Http`]); every other reftest document from a `file:` URL.
//! - **Fuzzy** annotations: [`crate::fuzzy`]; a per-reference annotation
//!   applies to the reference whose resolved URL equals the resolved
//!   prefix, an unprefixed one to every other reference of the file.
//!
//! Ferrite's own reftests are listed in `tests/reftests/reftest.list`:
//!
//! ```text
//! # comment
//! == block/margins-001.html block/margins-001-ref.html
//! != colors/red.html colors/green.html
//! == text/ahem-001.html text/ahem-001-ref.html fuzzy=0-1;0-20
//! ```
//!
//! Paths are relative to `tests/reftests/`; their documents may still carry
//! `<link rel=match>` chains and fuzzy annotations of their own. A path
//! starting with `/` names a file of the vendored WPT tree instead (WPT's
//! root-relative convention), so a vendored document can be tested without
//! a copy; a `#fragment` suffix loads the document with that fragment (the
//! navigation scrolls to it, [`crate::paths`]). The test id is `ferrite/`
//! followed by the test path as written, without the leading `/`:
//!
//! ```text
//! == /acid/acid2/test.html#top /acid/acid2/px-reference.html
//! ```
//!
//! is `ferrite/acid/acid2/test.html#top`. `#` starts a comment only at the
//! start of a line or after whitespace.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use ferrite_dom::{Atom, Document, NodeData};
use ferrite_html::ParseOptions;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::fuzzy::{Fuzzy, FuzzyAnnotation, parse_fuzzy};
use crate::paths::{FERRITE_PREFIX, Locations, file_part};
use crate::server;
use crate::source::{self, SourceKind};
use crate::testharness;

/// Largest document the harness parses (hostile-input guard).
pub const MAX_DOCUMENT_BYTES: u64 = 16 << 20;
/// Most variants of one file that become tests.
pub const MAX_VARIANTS: usize = 1000;
/// Deepest reference chain followed.
pub const MAX_CHAIN_DEPTH: usize = 16;
/// Most documents in one test's reference tree.
pub const MAX_TREE_NODES: usize = 64;

/// The relation between a test (or reference) and one of its references.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Relation {
    /// `rel=match`: the renderings must be equal (within the fuzziness).
    #[serde(rename = "==")]
    Match,
    /// `rel=mismatch`: the renderings must differ.
    #[serde(rename = "!=")]
    Mismatch,
}

impl Relation {
    pub fn as_str(self) -> &'static str {
        match self {
            Relation::Match => "==",
            Relation::Mismatch => "!=",
        }
    }
}

/// How a document is handed to the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Load {
    /// `HeadlessPage::load_url` with its `file:` URL.
    Url,
    /// Root-relative URLs mapped by the harness
    /// ([`crate::source::preprocess`]), then `HeadlessPage::load_html`
    /// with the `file:` URL as base.
    PreprocessHtml,
    /// An XML document with root-relative URLs mapped by the harness, then
    /// `HeadlessPage::load_bytes` with its XML content type (the engine's
    /// XML parser).
    PreprocessXhtml,
    /// A testharness.js test or a reftest document that needs HTTP:
    /// `HeadlessPage::load_url` with its URL on the harness's loopback HTTP
    /// server ([`crate::server`]), which resolves
    /// root-relative URLs as WPT's server does, and builds the wrapper
    /// document of a `.any.js` / `.window.js` file
    /// ([`crate::testharness::any_wrapper`]; the document id names the
    /// wrapper, `dom/x.any.html`, the script is the file with the same
    /// name ending in `.js`).
    Http,
}

/// What a test is: a reftest (compared with its references) or a
/// testharness.js test (its own pass/fail reports). The two are run,
/// counted and baselined separately.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
pub enum TestKind {
    #[default]
    #[serde(rename = "reftest")]
    Reftest,
    #[serde(rename = "testharness")]
    Testharness,
}

impl TestKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TestKind::Reftest => "reftest",
            TestKind::Testharness => "testharness",
        }
    }
}

/// A document of a test's reference tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Doc {
    pub id: String,
    pub load: Load,
}

/// One reference of a test (or of a reference, for chains).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefNode {
    pub doc: Doc,
    pub relation: Relation,
    /// The allowance for comparing the parent document with this one.
    pub fuzzy: Fuzzy,
    /// This reference's own references (a reference chain).
    pub refs: Vec<RefNode>,
}

/// One discovered test (a reftest, or a testharness.js test, which has no
/// references).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestEntry {
    pub id: String,
    #[serde(default)]
    pub kind: TestKind,
    pub doc: Doc,
    pub refs: Vec<RefNode>,
    /// Why the test is not run, if it is not.
    pub notrun: Option<String>,
    /// Discovery notes (reference chains, ignored annotations, ...).
    pub notes: Vec<String>,
    /// `<meta name=timeout content=long>` (`// META: timeout=long`) on a
    /// testharness.js test: WPT gives it six times the normal timeout
    /// (60 s instead of 10 s), and so does the pool.
    #[serde(default)]
    pub long_timeout: bool,
}

impl TestEntry {
    /// Every document of the reference tree, test first (depth-first).
    pub fn documents(&self) -> Vec<&Doc> {
        let mut out = vec![&self.doc];
        let mut stack: Vec<&RefNode> = self.refs.iter().rev().collect();
        while let Some(r) = stack.pop() {
            out.push(&r.doc);
            stack.extend(r.refs.iter().rev());
        }
        out
    }
}

/// What discovery learned from one document.
#[derive(Clone, Debug, Default)]
struct FileInfo {
    exists: bool,
    too_large: bool,
    kind: Option<SourceKind>,
    svg: bool,
    /// Resolved reference ids, or `Err(url)` for references outside the
    /// served trees.
    refs: Vec<(Result<String, String>, Relation)>,
    /// Fuzzy annotations with resolved reference ids (`None` = default).
    fuzzy: Vec<(Option<Result<String, String>>, Fuzzy)>,
    invalid_fuzzy: Vec<String>,
    flags: Vec<String>,
    /// A `.headers` file sits next to the document (its response headers
    /// only exist on a server).
    headers_file: bool,
    testharness: bool,
    /// `<meta name=timeout content=long>`.
    timeout_long: bool,
    /// `<meta name=variant content=...>` values, in order.
    variants: Vec<String>,
    /// Root-relative script URLs that name no file of the served trees.
    missing_scripts: Vec<String>,
    needs_root_mapping: bool,
    /// The first `{{…}}` expression of a `.sub.` file that the server
    /// cannot substitute ([`crate::server::unsupported_substitution`]).
    unsupported_substitution: Option<String>,
}

impl FileInfo {
    /// How a reftest document is loaded. A document that declares
    /// `<meta name=flags content=http>` (WPT: "requires HTTP", as opposed to
    /// `file:`), or has a `.headers` file, is served by the loopback server:
    /// its transport charset, language or `Link` header cannot be seen on a
    /// `file:` URL, and the test would be about something else.
    fn load(&self) -> Load {
        if self.flags.iter().any(|f| f == "http") || self.headers_file {
            return Load::Http;
        }
        match self.kind {
            Some(SourceKind::Xhtml) if self.needs_root_mapping => Load::PreprocessXhtml,
            Some(SourceKind::Html) if self.needs_root_mapping => Load::PreprocessHtml,
            _ => Load::Url,
        }
    }

    fn fuzzy_for(&self, ref_id: &Result<String, String>) -> Fuzzy {
        self.fuzzy
            .iter()
            .find(|(r, _)| r.as_ref() == Some(ref_id))
            .or_else(|| self.fuzzy.iter().find(|(r, _)| r.is_none()))
            .map_or(Fuzzy::EXACT, |(_, f)| *f)
    }
}

fn source_kind(path: &Path) -> Option<(SourceKind, bool)> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => Some((SourceKind::Html, false)),
        "xht" | "xhtml" | "xml" => Some((SourceKind::Xhtml, false)),
        "svg" => Some((SourceKind::Xhtml, true)),
        _ => None,
    }
}

/// Parse one document for discovery.
fn inspect(locations: &Locations, id: &str) -> FileInfo {
    let mut info = FileInfo::default();
    if id == crate::paths::ABOUT_BLANK {
        info.exists = true;
        return info;
    }
    let Some(path) = locations.path_for_id(id) else {
        return info;
    };
    let Some((kind, svg)) = source_kind(&path) else {
        info.exists = path.is_file();
        return info;
    };
    info.kind = Some(kind);
    info.svg = svg;
    let Ok(meta) = std::fs::metadata(&path) else {
        return info;
    };
    if !meta.is_file() {
        return info;
    }
    info.exists = true;
    let mut sidecar = path.clone().into_os_string();
    sidecar.push(".headers");
    info.headers_file = Path::new(&sidecar).is_file();
    if meta.len() > MAX_DOCUMENT_BYTES {
        info.too_large = true;
        return info;
    }
    let Ok(bytes) = std::fs::read(&path) else {
        info.exists = false;
        return info;
    };
    if path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.contains(".sub."))
    {
        info.unsupported_substitution = server::unsupported_substitution(&bytes);
    }
    let opts = ParseOptions { scripting: true };
    let doc = match kind {
        // XML documents are discovered with the XML parser the engine
        // renders them with (a partial document after an error).
        SourceKind::Xhtml => {
            let text = source::decode_xml(&bytes);
            info.needs_root_mapping = source::needs_root_mapping(&text, kind, locations);
            ferrite_xml::parse_xml_document(&bytes, &ferrite_xml::XmlParseOptions::default())
                .document
        }
        SourceKind::Html => {
            let (text, _) = source::decode_html(&bytes);
            info.needs_root_mapping = source::needs_root_mapping(&text, kind, locations);
            ferrite_html::parse_document(&text, &opts)
        }
    };
    let Some(base) = locations.url_for_id(id) else {
        return info;
    };
    collect(&doc, &base, locations, &mut info);
    info
}

fn has_token(value: &str, token: &str) -> bool {
    value
        .split_ascii_whitespace()
        .any(|t| t.eq_ignore_ascii_case(token))
}

fn collect(doc: &Document, base: &url::Url, locations: &Locations, info: &mut FileInfo) {
    let rel = Atom::from("rel");
    let href = Atom::from("href");
    let name = Atom::from("name");
    let content = Atom::from("content");
    let src = Atom::from("src");
    let resolve = |r: &str| -> Result<String, String> {
        match locations.resolve(base, r) {
            Some(url) => locations.id_for_url(&url).ok_or_else(|| url.to_string()),
            None => Err(r.to_string()),
        }
    };
    let mut raw_fuzzy: Vec<FuzzyAnnotation> = Vec::new();
    for node in doc.descendants(doc.root()) {
        let NodeData::Element(e) = doc.data(node) else {
            continue;
        };
        match e.local_name().as_str() {
            "link" => {
                let Some(r) = e.get_attr(&rel) else { continue };
                let relation = if has_token(r, "match") {
                    Relation::Match
                } else if has_token(r, "mismatch") {
                    Relation::Mismatch
                } else {
                    continue;
                };
                if let Some(h) = e.get_attr(&href) {
                    info.refs.push((resolve(h), relation));
                }
            }
            "meta" => {
                let n = e.get_attr(&name).unwrap_or("");
                let c = e.get_attr(&content).unwrap_or("");
                if n.eq_ignore_ascii_case("timeout") && c.trim().eq_ignore_ascii_case("long") {
                    info.timeout_long = true;
                } else if n.eq_ignore_ascii_case("variant") {
                    // WPT: only a meta element with a `content` attribute.
                    if e.get_attr(&content).is_some() {
                        info.variants.push(c.to_string());
                    }
                } else if n.eq_ignore_ascii_case("fuzzy") {
                    match parse_fuzzy(c) {
                        Some(a) => raw_fuzzy.push(a),
                        None => info.invalid_fuzzy.push(c.chars().take(80).collect()),
                    }
                } else if n.eq_ignore_ascii_case("flags") {
                    info.flags
                        .extend(c.split_ascii_whitespace().map(str::to_ascii_lowercase));
                }
            }
            "script" => {
                let Some(url) = e.get_attr(&src).map(str::trim_ascii) else {
                    continue;
                };
                if url.ends_with("testharness.js") {
                    info.testharness = true;
                }
                // The file the URL names, also when the mapping serves it from
                // outside the WPT tree (`/resources/testharnessreport.js`).
                let found = || {
                    locations
                        .resolve(base, url)
                        .and_then(|u| u.to_file_path().ok())
                        .is_some_and(|p| p.is_file())
                };
                if url.starts_with('/') && !found() {
                    info.missing_scripts.push(url.to_string());
                }
            }
            _ => {}
        }
    }
    for a in raw_fuzzy {
        let key = a.reference.as_deref().map(resolve);
        info.fuzzy.push((key, a.fuzzy));
    }
}

/// File-name conventions of one path (relative to the WPT root).
#[derive(Debug, PartialEq, Eq)]
enum NameClass {
    NotATest,
    Print,
    /// Needs wptserve features the harness's server does not have
    /// (`.https.`, `.h2.`, `.www.`).
    NeedsServer(String),
    /// A `.sub.` file: wptserve substitutes `{{…}}` in it. The harness's
    /// server can, for the expressions of [`crate::server::substitute`].
    Substituted,
    Candidate,
}

fn classify_name(rel: &str) -> NameClass {
    let parts: Vec<&str> = rel.split('/').collect();
    let Some((file, dirs)) = parts.split_last() else {
        return NameClass::NotATest;
    };
    if file.starts_with('.') || dirs.is_empty() {
        return NameClass::NotATest;
    }
    if dirs
        .iter()
        .any(|d| matches!(*d, "resources" | "support" | "tools" | "crashtests"))
        || dirs[0] == "common"
        || dirs.starts_with(&["css", "common"])
        || dirs.starts_with(&["css", "CSS2", "archive"])
    {
        return NameClass::NotATest;
    }
    let stem = file.rsplit_once('.').map_or(*file, |(s, _)| s);
    let mut pieces = stem.split('.');
    let base = pieces.next().unwrap_or("");
    let meta_flags: Vec<&str> = pieces.collect();
    let type_flag = base.rsplit_once('-').map(|(_, t)| t);
    if matches!(type_flag, Some("manual" | "crash" | "visual")) {
        return NameClass::NotATest;
    }
    if type_flag == Some("print") || dirs.contains(&"print") {
        return NameClass::Print;
    }
    if let Some(f) = meta_flags
        .iter()
        .find(|f| matches!(**f, "https" | "h2" | "www"))
    {
        return NameClass::NeedsServer((*f).to_string());
    }
    if meta_flags.contains(&"sub") {
        return NameClass::Substituted;
    }
    NameClass::Candidate
}

/// Shared discovery state: a cache of inspected files.
struct Discoverer<'a> {
    locations: &'a Locations,
    cache: Mutex<HashMap<String, Arc<FileInfo>>>,
}

impl<'a> Discoverer<'a> {
    fn info(&self, id: &str) -> Arc<FileInfo> {
        if let Some(i) = self
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
        {
            return i.clone();
        }
        let info = Arc::new(inspect(self.locations, id));
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_string(), info.clone());
        info
    }

    /// The ids of the tests a file makes: its own, or one per variant (see
    /// the module docs), and notes about variants that were ignored. A file
    /// none of whose variants is valid is run as itself.
    fn test_ids(&self, file_id: &str, variants: &[String]) -> (Vec<String>, Vec<String>) {
        if variants.is_empty() {
            return (vec![file_id.to_string()], Vec::new());
        }
        let mut ids: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        if variants.len() > MAX_VARIANTS {
            notes.push(format!(
                "{} variants: only the first {MAX_VARIANTS} are tests",
                variants.len()
            ));
        }
        let mut seen: HashSet<String> = HashSet::new();
        for v in variants.iter().take(MAX_VARIANTS) {
            match self.locations.variant_id(file_id, v) {
                Some(id) if seen.insert(id.clone()) => ids.push(id),
                Some(_) => {}
                None => notes.push(format!(
                    "ignored variant {:?} (it must start with ? or #)",
                    v.chars().take(80).collect::<String>()
                )),
            }
        }
        if ids.is_empty() {
            ids.push(file_id.to_string());
        }
        notes.sort();
        notes.dedup();
        (ids, notes)
    }

    /// The entries of a testharness.js document: one per variant.
    fn harness_entries(&self, id: &str, info: &FileInfo, class: &NameClass) -> Vec<TestEntry> {
        let notrun = if let NameClass::NeedsServer(f) = class {
            Some(format!("needs wptserve (.{f}.)"))
        } else if info.too_large {
            Some("document too large".into())
        } else if info.svg {
            Some("SVG document".into())
        } else if let Some(expr) = &info.unsupported_substitution {
            Some(format!("needs wptserve substitution {expr}"))
        } else {
            info.missing_scripts
                .first()
                .map(|url| format!("missing script {url}"))
        };
        let (ids, notes) = self.test_ids(id, &info.variants);
        ids.into_iter()
            .map(|test_id| TestEntry {
                id: test_id.clone(),
                kind: TestKind::Testharness,
                doc: Doc {
                    id: test_id,
                    load: Load::Http,
                },
                refs: Vec::new(),
                notrun: notrun.clone(),
                notes: notes.clone(),
                long_timeout: info.timeout_long,
            })
            .collect()
    }

    /// The entries of a `.any.js` / `.window.js` / `.worker.js` file: the
    /// window variant (one entry per variant), or, for a file without one,
    /// NOTRUN entries for the worker tests it makes.
    fn any_js_entries(&self, js_id: &str, class: &NameClass) -> Vec<TestEntry> {
        let (Some(id), Some(path)) = (
            testharness::wrapper_id(js_id),
            self.locations.path_for_id(js_id),
        ) else {
            return Vec::new();
        };
        let too_large = std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_DOCUMENT_BYTES);
        let bytes = if too_large {
            Vec::new()
        } else {
            match std::fs::read(&path) {
                Ok(b) => b,
                Err(_) => return Vec::new(),
            }
        };
        let meta = testharness::parse_any_js(&String::from_utf8_lossy(&bytes));
        let Some(base) = self.locations.url_for_id(js_id) else {
            return Vec::new();
        };
        let missing = meta.scripts.iter().find(|s| {
            !self
                .locations
                .resolve(&base, s)
                .and_then(|u| u.to_file_path().ok())
                .is_some_and(|p| p.is_file())
        });
        let unsupported = matches!(class, NameClass::Substituted)
            .then(|| server::unsupported_substitution(&bytes))
            .flatten();
        let notrun = if let NameClass::NeedsServer(f) = class {
            Some(format!("needs wptserve (.{f}.)"))
        } else if too_large {
            Some("document too large".into())
        } else if let Some(expr) = unsupported {
            Some(format!("needs wptserve substitution {expr}"))
        } else {
            missing.map(|s| format!("missing script {s}"))
        };
        // (test id, NOTRUN reason) of the tests of this file.
        let mut tests: Vec<(String, Option<String>)> = Vec::new();
        if js_id.ends_with(".worker.js") {
            tests.push((id, Some("needs a worker global".into())));
        } else if meta.includes_window() {
            tests.push((id, notrun));
        } else {
            for g in meta.globals() {
                if let Some((test_id, reason)) = testharness::global_test(js_id, &g) {
                    tests.push((test_id, Some(reason)));
                }
            }
        }
        let mut out = Vec::new();
        for (file_test_id, reason) in tests {
            let (ids, notes) = self.test_ids(&file_test_id, &meta.variants);
            for test_id in ids {
                out.push(TestEntry {
                    id: test_id.clone(),
                    kind: TestKind::Testharness,
                    doc: Doc {
                        id: test_id,
                        load: Load::Http,
                    },
                    refs: Vec::new(),
                    notrun: reason.clone(),
                    notes: notes.clone(),
                    long_timeout: meta.timeout_long,
                });
            }
        }
        out
    }

    /// Build the entry for `id` whose `info` has references.
    fn entry(&self, id: &str, info: &FileInfo, extra_refs: Vec<RefNode>) -> TestEntry {
        let mut problems: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut seen: HashSet<(Relation, String, String)> = HashSet::new();
        let mut nodes = 1usize;
        let mut refs = extra_refs;
        refs.extend(self.refs_of(
            id,
            info,
            0,
            &mut seen,
            &mut nodes,
            &mut problems,
            &mut notes,
        ));
        let entry_doc = Doc {
            id: id.to_string(),
            load: info.load(),
        };
        let mut notrun: Option<String> = None;
        let mut set = |reason: String| {
            if notrun.is_none() {
                notrun = Some(reason);
            }
        };
        if let Some(p) = problems.first() {
            set(p.clone());
        }
        if info.too_large {
            set("document too large".into());
        }
        // Scan the whole tree for features that cannot run.
        let mut stack: Vec<String> = vec![id.to_string()];
        let mut stack_refs: Vec<&RefNode> = refs.iter().collect();
        while let Some(r) = stack_refs.pop() {
            stack.push(r.doc.id.clone());
            stack_refs.extend(r.refs.iter());
        }
        for doc_id in &stack {
            let i = self.info(doc_id);
            let own = doc_id == id;
            if i.svg {
                set("SVG document".into());
            }
            if let Some(url) = i.missing_scripts.first() {
                set(format!("missing script {url}"));
            }
            for f in &i.flags {
                if matches!(f.as_str(), "paged" | "interact" | "userstyle" | "animated") {
                    set(format!("flag {f}"));
                }
            }
            for bad in &i.invalid_fuzzy {
                notes.push(format!(
                    "ignored malformed fuzzy annotation in {}: {bad:?}",
                    if own { "test" } else { doc_id.as_str() }
                ));
            }
        }
        notes.sort();
        notes.dedup();
        TestEntry {
            id: id.to_string(),
            kind: TestKind::Reftest,
            doc: entry_doc,
            refs,
            notrun,
            notes,
            long_timeout: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn refs_of(
        &self,
        id: &str,
        info: &FileInfo,
        depth: usize,
        seen: &mut HashSet<(Relation, String, String)>,
        nodes: &mut usize,
        problems: &mut Vec<String>,
        notes: &mut Vec<String>,
    ) -> Vec<RefNode> {
        let mut out = Vec::new();
        for (target, relation) in &info.refs {
            let ref_id = match target {
                Ok(r) => r.clone(),
                Err(url) => {
                    problems.push(format!("reference outside the test tree: {url}"));
                    continue;
                }
            };
            // wptrunner's cycle rule: a comparison already made is not
            // repeated (A == B == A does not re-compare B with A).
            let key = {
                let (a, b) = if id <= ref_id.as_str() {
                    (id.to_string(), ref_id.clone())
                } else {
                    (ref_id.clone(), id.to_string())
                };
                (*relation, a, b)
            };
            if !seen.insert(key) {
                continue;
            }
            *nodes += 1;
            if *nodes > MAX_TREE_NODES {
                problems.push("reference tree too large".into());
                break;
            }
            let ref_info = self.info(&ref_id);
            if !ref_info.exists {
                problems.push(format!("missing reference {ref_id}"));
                continue;
            }
            let chain = if ref_info.refs.is_empty() || ref_info.testharness {
                Vec::new()
            } else if depth + 1 >= MAX_CHAIN_DEPTH {
                problems.push("reference chain too deep".into());
                Vec::new()
            } else {
                notes.push("reference chain".into());
                self.refs_of(&ref_id, &ref_info, depth + 1, seen, nodes, problems, notes)
            };
            out.push(RefNode {
                doc: Doc {
                    id: ref_id.clone(),
                    load: ref_info.load(),
                },
                relation: *relation,
                fuzzy: info.fuzzy_for(&Ok(ref_id)),
                refs: chain,
            });
        }
        out
    }
}

/// What discovery found.
#[derive(Debug, Default)]
pub struct Discovered {
    pub reftests: Vec<TestEntry>,
    pub testharness: Vec<TestEntry>,
}

/// Every reftest under the WPT root (and Ferrite's own, from
/// `tests/reftests/reftest.list`), sorted by id, restricted to ids under
/// one of `filters` (id prefixes; empty = everything).
pub fn discover(locations: &Locations, filters: &[String]) -> Result<Vec<TestEntry>, String> {
    discover_kinds(locations, filters, true, false).map(|d| d.reftests)
}

/// Every testharness.js test under the WPT root, sorted by id, restricted
/// like [`discover`].
pub fn discover_testharness(
    locations: &Locations,
    filters: &[String],
) -> Result<Vec<TestEntry>, String> {
    discover_kinds(locations, filters, false, true).map(|d| d.testharness)
}

/// Discovery of the kinds asked for in one walk of the tree.
pub fn discover_kinds(
    locations: &Locations,
    filters: &[String],
    reftests: bool,
    testharness: bool,
) -> Result<Discovered, String> {
    let d = Discoverer {
        locations,
        cache: Mutex::new(HashMap::new()),
    };
    // A file is selected by the id of the test it makes (`x.any.js` makes
    // `x.any.html`), or by the id of one of its worker tests, by the file
    // part of the filter (a variant's query selects among the file's tests
    // below).
    let test_id =
        |file_id: &str| testharness::wrapper_id(file_id).unwrap_or_else(|| file_id.to_string());
    let wanted = |id: &str| {
        filters.is_empty()
            || filters.iter().any(|f| {
                let f = file_part(f);
                id_matches(&test_id(id), f) || testharness::source_id(f).as_deref() == Some(id)
            })
    };
    // Whether a test of file `file_id` is selected: by its own id, or by
    // the id of its file (which selects all its variants and worker tests).
    let selected = |e: &TestEntry, file_id: &str| {
        filters.is_empty()
            || filters.iter().any(|f| {
                id_matches(&e.id, f)
                    || (!f.contains(['?', '#']) && id_matches(&test_id(file_id), f))
            })
    };
    let is_own = |f: &String| f.trim_matches('/') == "ferrite" || f.starts_with(FERRITE_PREFIX);
    // Walk only what the filters name.
    let mut roots: Vec<PathBuf> = Vec::new();
    if filters.is_empty() {
        roots.push(locations.wpt_root.clone());
    } else {
        for f in filters.iter().filter(|f| !is_own(f)) {
            let f = f.trim_matches('/');
            // A test id made from a script names that script.
            let source = testharness::source_id(f);
            match locations.path_for_id(f) {
                Some(p) if p.exists() => roots.push(p),
                _ if f.is_empty() => roots.push(locations.wpt_root.clone()),
                _ => {
                    if let Some(p) = source.and_then(|s| locations.path_for_id(&s))
                        && p.is_file()
                    {
                        roots.push(p);
                    }
                }
            }
        }
    }
    let mut files: Vec<String> = Vec::new();
    for root in &roots {
        let mut visit = |path: &Path| {
            if (source_kind(path).is_some() || is_any_js(path))
                && let Some(id) = locations.id_for_path(path)
            {
                files.push(id);
            }
        };
        if root.is_file() {
            visit(root);
        } else {
            walk(root, &mut visit)?;
        }
    }
    files.sort();
    files.dedup();
    files.retain(|id| wanted(id));
    files.sort();
    let classes: Vec<(String, NameClass)> = files
        .into_iter()
        .map(|id| {
            let c = classify_name(&id);
            (id, c)
        })
        .filter(|(_, c)| *c != NameClass::NotATest)
        .collect();
    let entries: Vec<(String, Vec<TestEntry>)> = classes
        .par_iter()
        .map(|(id, class)| {
            let entries = if testharness::wrapper_id(id).is_some() {
                if testharness {
                    d.any_js_entries(id, class)
                } else {
                    Vec::new()
                }
            } else {
                let info = d.info(id);
                if info.testharness {
                    if testharness {
                        d.harness_entries(id, &info, class)
                    } else {
                        Vec::new()
                    }
                } else if info.refs.is_empty() || !reftests {
                    Vec::new()
                } else {
                    let mut e = d.entry(id, &info, Vec::new());
                    match class {
                        NameClass::Print => e.notrun = Some("print reftest".into()),
                        NameClass::NeedsServer(f) => {
                            e.notrun = Some(format!("needs wptserve (.{f}.)"));
                        }
                        // Reftests are loaded from `file:` URLs.
                        NameClass::Substituted => {
                            e.notrun = Some("needs wptserve (.sub.)".into());
                        }
                        _ => {}
                    }
                    vec![e]
                }
            };
            (id.clone(), entries)
        })
        .collect();
    let mut found = Discovered::default();
    for (file_id, list) in entries {
        for e in list {
            if !selected(&e, &file_id) {
                continue;
            }
            match e.kind {
                TestKind::Reftest => found.reftests.push(e),
                TestKind::Testharness => found.testharness.push(e),
            }
        }
    }
    if reftests && (filters.is_empty() || filters.iter().any(is_own)) {
        for e in own_reftests(locations, &d)? {
            if filters.is_empty() || filters.iter().any(|f| id_matches(&e.id, f)) {
                found.reftests.push(e);
            }
        }
    }
    for list in [&mut found.reftests, &mut found.testharness] {
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list.dedup_by(|a, b| a.id == b.id);
    }
    Ok(found)
}

/// A `.any.js` or `.window.js` file (the scripts WPT wraps in documents).
fn is_any_js(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| testharness::wrapper_id(n).is_some())
}

/// Whether `id` is selected by `filter`: the id itself, a directory prefix,
/// or, for a filter that names a file without a query or fragment, its
/// variants (`dom/x.html` selects `dom/x.html?mode=open`). A filter with a
/// query or fragment selects exactly that id. The empty filter (the WPT
/// root directory) selects every id except Ferrite's own reftests, which
/// discovery only lists for the filter `ferrite` or no filter at all.
pub fn id_matches(id: &str, filter: &str) -> bool {
    let f = filter.trim_matches('/');
    if f.is_empty() {
        return !id.starts_with(FERRITE_PREFIX);
    }
    if id == f {
        return true;
    }
    if f.contains(['?', '#']) {
        return false;
    }
    id.strip_prefix(f)
        .is_some_and(|rest| rest.starts_with(['/', '?', '#']))
}

/// Whether `id` is inside the scope of a run over `filters` (no filters:
/// everything).
pub fn in_scope(id: &str, filters: &[String]) -> bool {
    filters.is_empty() || filters.iter().any(|f| id_matches(id, f))
}

/// Recursively visit regular files under `dir` (sorted, symlinks not
/// followed, depth-bounded).
fn walk(dir: &Path, f: &mut dyn FnMut(&Path)) -> Result<(), String> {
    let mut stack: Vec<(PathBuf, usize)> = vec![(dir.to_path_buf(), 0)];
    while let Some((d, depth)) = stack.pop() {
        let rd = std::fs::read_dir(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries.into_iter().rev() {
            let Ok(t) = e.file_type() else { continue };
            let p = e.path();
            if t.is_dir() && depth < 32 {
                stack.push((p, depth + 1));
            } else if t.is_file() {
                f(&p);
            }
        }
    }
    Ok(())
}

/// The name of Ferrite's own manifest.
pub const OWN_MANIFEST: &str = "reftest.list";

fn own_reftests(locations: &Locations, d: &Discoverer<'_>) -> Result<Vec<TestEntry>, String> {
    let path = locations.reftests_dir.join(OWN_MANIFEST);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    // Test id → (test document id, references).
    let mut by_test: BTreeMap<String, (String, Vec<RefNode>)> = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = strip_comment(line).trim();
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split_ascii_whitespace().collect();
        let bad = || {
            format!(
                "{}:{}: expected `== test ref [fuzzy=a-b;c-d]`",
                path.display(),
                n + 1
            )
        };
        let (rel, test, reference) = match fields.as_slice() {
            [rel, t, r] | [rel, t, r, _] => (*rel, *t, *r),
            _ => return Err(bad()),
        };
        let relation = match rel {
            "==" => Relation::Match,
            "!=" => Relation::Mismatch,
            _ => return Err(bad()),
        };
        let fuzzy = match fields.get(3) {
            Some(f) => {
                let v = f.strip_prefix("fuzzy=").ok_or_else(bad)?;
                parse_fuzzy(v).ok_or_else(bad)?.fuzzy
            }
            None => Fuzzy::EXACT,
        };
        let test_id = format!("{FERRITE_PREFIX}{}", test.trim_start_matches('/'));
        let (Some(test_doc), Some(ref_id)) = (own_doc_id(test), own_doc_id(reference)) else {
            return Err(bad());
        };
        if locations.path_for_id(&test_doc).is_none() || locations.path_for_id(&ref_id).is_none() {
            return Err(bad());
        }
        let ref_info = d.info(&ref_id);
        let slot = by_test
            .entry(test_id)
            .or_insert_with(|| (test_doc.clone(), Vec::new()));
        if slot.0 != test_doc {
            return Err(bad());
        }
        slot.1.push(RefNode {
            doc: Doc {
                id: ref_id,
                load: ref_info.load(),
            },
            relation,
            fuzzy,
            refs: Vec::new(),
        });
    }
    let mut out = Vec::new();
    for (test_id, (test_doc, refs)) in by_test {
        let info = d.info(&test_doc);
        let missing: Vec<String> = std::iter::once(&test_doc)
            .chain(refs.iter().map(|r| &r.doc.id))
            .filter(|id| !d.info(id).exists)
            .cloned()
            .collect();
        let mut e = d.entry(&test_doc, &info, refs);
        e.id = test_id;
        if let Some(m) = missing.first() {
            e.notrun = Some(format!("missing document {m}"));
        }
        out.push(e);
    }
    Ok(out)
}

/// A line of the own manifest without its comment: `#` starts one at the
/// start of the line or after whitespace (elsewhere it is a fragment).
fn strip_comment(line: &str) -> &str {
    let mut prev_space = true;
    for (i, c) in line.char_indices() {
        if c == '#' && prev_space {
            return &line[..i];
        }
        prev_space = c.is_ascii_whitespace();
    }
    line
}

/// The document id of a path in the own manifest: relative to
/// `tests/reftests/` (`ferrite/…`), or with a leading `/` relative to the
/// WPT root; an optional `#fragment` is kept. `None` for an empty path.
fn own_doc_id(path: &str) -> Option<String> {
    match path.strip_prefix('/') {
        Some(wpt) if !wpt.is_empty() && !wpt.starts_with('/') => Some(wpt.to_string()),
        Some(_) => None,
        None if path.is_empty() || path.starts_with('#') => None,
        None => Some(format!("{FERRITE_PREFIX}{path}")),
    }
}

/// The most variant ids [`find_test`] lists in its error.
const SHOWN_VARIANTS: usize = 5;

/// Fail when a filter that names a variant (it has a `?query` or a
/// `#fragment`, and selects exactly that id) selects no test of `found`: a
/// typo in the query, or a file that has no such variant. Without this the
/// run would select nothing and succeed.
pub fn check_variant_filters(filters: &[String], found: &Discovered) -> Result<(), String> {
    for f in filters.iter().filter(|f| f.contains(['?', '#'])) {
        let selects = |list: &[TestEntry]| list.iter().any(|e| id_matches(&e.id, f));
        if !selects(&found.reftests) && !selects(&found.testharness) {
            return Err(format!(
                "{f}: no such variant (a variant is a test id with the ?query or #fragment \
                 that `wpt list --ids` shows; or the kind is excluded by --type)"
            ));
        }
    }
    Ok(())
}

/// Load one entry by id (for `wpt show`): a WPT test of either kind or a
/// Ferrite reftest. The id of a file with variants selects its only variant;
/// with several, the error lists them: `show` runs one test.
pub fn find_test(locations: &Locations, id: &str) -> Result<Option<TestEntry>, String> {
    let all = discover_kinds(locations, &[id.to_string()], true, true)?;
    check_variant_filters(&[id.to_string()], &all)?;
    let mut found: Vec<TestEntry> = all.reftests.into_iter().chain(all.testharness).collect();
    // Only the file's own variants count: a directory is not a test.
    let file = file_part(id);
    found.retain(|e| e.id == id || file_part(&e.id) == file);
    if let Some(i) = found.iter().position(|e| e.id == id) {
        return Ok(Some(found.swap_remove(i)));
    }
    match found.len() {
        0 => Ok(None),
        1 => Ok(found.pop()),
        n => {
            let mut ids: Vec<&str> = found.iter().map(|e| e.id.as_str()).collect();
            ids.sort_unstable();
            let shown: Vec<&str> = ids.iter().take(SHOWN_VARIANTS).copied().collect();
            let more = if n > SHOWN_VARIANTS { ", ..." } else { "" };
            Err(format!(
                "{id} has {n} variants; name one of them with its ?query or #fragment: {}{more}",
                shown.join(", ")
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_conventions() {
        assert_eq!(classify_name("css/CSS2/a/b-001.xht"), NameClass::Candidate);
        assert_eq!(
            classify_name("css/CSS2/a/support/b.html"),
            NameClass::NotATest
        );
        assert_eq!(classify_name("common/a.html"), NameClass::NotATest);
        assert_eq!(classify_name("css/common/a.html"), NameClass::NotATest);
        assert_eq!(classify_name("dom/crashtests/a.html"), NameClass::NotATest);
        assert_eq!(classify_name("css/x/a-manual.html"), NameClass::NotATest);
        assert_eq!(classify_name("css/x/a-crash.html"), NameClass::NotATest);
        assert_eq!(classify_name("css/x/a-print.html"), NameClass::Print);
        assert_eq!(classify_name("css/print/a.html"), NameClass::Print);
        assert_eq!(classify_name("css/x/a.sub.html"), NameClass::Substituted);
        assert_eq!(
            classify_name("css/x/a.https.html"),
            NameClass::NeedsServer("https".into())
        );
        assert_eq!(
            classify_name("css/x/a.sub.https.html"),
            NameClass::NeedsServer("https".into())
        );
        assert_eq!(
            classify_name("css/x/a.tentative.html"),
            NameClass::Candidate
        );
        assert_eq!(classify_name("css/x/.hidden.html"), NameClass::NotATest);
        assert_eq!(classify_name("top.html"), NameClass::NotATest);
    }

    #[test]
    fn filters_match_ids_and_directories() {
        assert!(id_matches("css/CSS2/a.xht", "css"));
        assert!(id_matches("css/CSS2/a.xht", "css/CSS2/"));
        assert!(id_matches("css/CSS2/a.xht", "css/CSS2/a.xht"));
        assert!(!id_matches("css/CSS2x/a.xht", "css/CSS2"));
        assert!(id_matches("anything", ""));
        // The WPT root does not select Ferrite's own reftests.
        assert!(!id_matches("ferrite/a.html", ""));
        assert!(id_matches("ferrite/a.html", "ferrite"));
        assert!(!in_scope("ferrite/a.html", &[String::new()]));
        assert!(in_scope("ferrite/a.html", &[]));
        assert!(in_scope(
            "ferrite/a.html",
            &[String::new(), "ferrite".into()]
        ));
        // A file selects its variants, a variant only itself.
        assert!(id_matches("dom/a.html?x=1", "dom/a.html"));
        assert!(id_matches("dom/a.html#top", "dom/a.html"));
        assert!(id_matches("dom/a.html?x=1", "dom/a.html?x=1"));
        assert!(!id_matches("dom/a.html?x=10", "dom/a.html?x=1"));
        assert!(!id_matches("dom/a.html?x=1", "dom/a.html?x=2"));
        assert!(!id_matches("dom/a.html", "dom/a.html?x=1"));
        assert!(!id_matches("dom/a.htmlx", "dom/a.html"));
        assert!(!id_matches("dom/a.html?x=1/b", "dom/a.html?x=1"));
    }

    #[test]
    fn own_manifest_paths_and_comments() {
        assert_eq!(
            strip_comment("== a.html b.html # note"),
            "== a.html b.html "
        );
        assert_eq!(strip_comment("# all comment"), "");
        assert_eq!(
            strip_comment("== /acid/acid2/test.html#top r.html"),
            "== /acid/acid2/test.html#top r.html"
        );
        assert_eq!(
            own_doc_id("/acid/acid2/test.html#top").as_deref(),
            Some("acid/acid2/test.html#top")
        );
        assert_eq!(
            own_doc_id("acid/acid1-ref.html").as_deref(),
            Some("ferrite/acid/acid1-ref.html")
        );
        assert_eq!(own_doc_id("//host/x"), None);
        assert_eq!(own_doc_id("/"), None);
    }

    /// The vendored Acid tests run as Ferrite reftests: by WPT path, with
    /// a fragment for Acid2, under `ferrite/` test ids.
    #[test]
    fn own_manifest_references_vendored_documents() {
        let l = Locations::from_env().unwrap();
        let entries = discover(&l, &["ferrite".to_string()]).unwrap();
        let acid2 = entries
            .iter()
            .find(|e| e.id == "ferrite/acid/acid2/test.html#top")
            .expect("Acid2 is listed");
        assert_eq!(acid2.doc.id, "acid/acid2/test.html#top");
        assert_eq!(acid2.doc.load, Load::Url);
        assert_eq!(acid2.refs[0].doc.id, "acid/acid2/px-reference.html");
        assert_eq!(acid2.notrun, None);
        let acid1 = entries
            .iter()
            .find(|e| e.doc.id == "css/CSS2/css1/c5526c-display-000.xht")
            .expect("Acid1 is listed");
        assert_eq!(acid1.id, "ferrite/css/CSS2/css1/c5526c-display-000.xht");
        assert_eq!(acid1.refs[0].doc.id, "ferrite/acid/acid1-ref.html");
    }

    #[test]
    fn has_token_is_ascii_case_insensitive() {
        assert!(has_token("help Match", "match"));
        assert!(!has_token("mismatch", "match"));
        assert!(has_token("  reftest-wait other", "reftest-wait"));
    }
}
