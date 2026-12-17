//! Where things live, and the explicit URL mapping between test ids, files
//! and the `file:` URLs documents are loaded from.
//!
//! # Test ids
//!
//! - WPT tests: the path relative to the WPT root with `/` separators,
//!   e.g. `css/CSS2/borders/border-001.xht` (the WPT "test path" without
//!   the leading slash).
//! - Ferrite's own reftests: `ferrite/` + the path relative to
//!   `tests/reftests/`, e.g. `ferrite/block/margins-001.html`.
//! - A *document* id (the test or a reference, [`crate::manifest::Doc`])
//!   may end in `#fragment`: the document is loaded from its URL with that
//!   fragment, so the navigation scrolls to the indicated part of the
//!   document (HTML §7.4.6.4) before it is rendered. Ferrite's own
//!   manifest uses this for Acid2 (`test.html#top`); WPT ids never carry
//!   one. The fragment is not part of the file path.
//! - A testharness.js test with *variants* (`<meta name=variant content="?file=x">`,
//!   `// META: variant=?mode=open`) has one test per variant, and its id is
//!   the file's followed by the variant: `html/x.html?file=x`,
//!   `dom/y.window.html?include=Node` (WPT's manifest does the same). The
//!   document is loaded from its URL with that query, so `location.search`
//!   shows it to the page. The query is not part of the file path either;
//!   the order in an id is path, `?query`, `#fragment`.
//!
//! # URL mapping
//!
//! Documents are loaded from `file:` URLs: `css/CSS2/x.xht` is
//! `file:///…/tests/data/wpt/css/CSS2/x.xht`, so relative references
//! (`support/a.png`, `../reference/b.xht`) resolve inside the vendored tree
//! exactly as on wptserve.
//!
//! WPT also uses *root-relative* references (`/fonts/ahem.css`,
//! `/css/support/grid.css`, `/css/reference/ref-filled-green-100px-square.xht`)
//! that wptserve resolves against the WPT root. Against a `file:` URL the
//! URL parser resolves them against the *filesystem* root (`file:///fonts/…`),
//! so the harness maps them explicitly with [`Locations::map_root_relative`]:
//! `/<path>` becomes `file:///…/tests/data/wpt/<path>`. The mapping is
//! applied
//! - to `rel=match` / `rel=mismatch` reference links (discovery), and
//! - to URL-bearing attributes and `url(…)` / `@import` references of every
//!   document the harness preprocesses (see [`crate::source`]): HTML and
//!   XML documents that contain root-relative references other than
//!   `/fonts/…`. Those are loaded with `HeadlessPage::load_html` (HTML) or
//!   `HeadlessPage::load_bytes` with their XML content type; every other
//!   document goes through `HeadlessPage::load_url`, so the engine's own
//!   byte decoding, encoding sniffing and parser choice are exercised.
//!
//! One root-relative path is mapped elsewhere: `/resources/testharnessreport.js`
//! (WPT's vendor hook for testharness.js tests) is served from
//! `tests/resources/testharnessreport.js`, our own report script; the files
//! under `tests/data/wpt` are never modified.
//!
//! `/fonts/…` references alone do not trigger preprocessing: every font is
//! the Ahem test font in reftests ([`ferrite_gfx::test_font::AhemFont`]), so
//! `/fonts/ahem.css` cannot change a rendering.
//!
//! Root-relative references inside *subresources* (a stylesheet that
//! `@import`s `/x.css`) are not rewritten; none of the vendored support
//! files use them.

use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use url::Url;

/// Prefix of the ids of Ferrite's own reftests.
pub const FERRITE_PREFIX: &str = "ferrite/";

/// The root-relative path (without the leading `/`) of WPT's
/// testharness.js report script, which [`Locations::map_root_relative`]
/// serves from `tests/resources` instead of the vendored stub.
pub const REPORT_SCRIPT_PATH: &str = "resources/testharnessreport.js";

/// The id (and URL) of the empty document, a valid reference
/// (`<link rel=match href=about:blank>`).
pub const ABOUT_BLANK: &str = "about:blank";

/// What the vendored WPT root, Ferrite's reftests and the harness's own
/// resources are called in anything stored or compared ([`Locations::neutralize`]).
const NEUTRAL_WPT: &str = "file:///wpt/";
const NEUTRAL_REFTESTS: &str = "file:///ferrite/";
const NEUTRAL_RESOURCES: &str = "file:///ferrite-resources/";

/// The harness's directories.
#[derive(Clone, Debug)]
pub struct Locations {
    /// The `tests/` directory (this crate).
    pub tests_dir: PathBuf,
    /// The vendored WPT root (`tests/data/wpt`).
    pub wpt_root: PathBuf,
    /// Ferrite's own reftests (`tests/reftests`).
    pub reftests_dir: PathBuf,
    /// Failure images and run results (`tests/output`, gitignored).
    pub output_dir: PathBuf,
    /// The baseline of passing reftests.
    pub baseline_file: PathBuf,
    /// The baseline of testharness.js results (`tests/baselines/wpt-testharness.txt`).
    pub harness_baseline_file: PathBuf,
    /// Files the harness serves in place of WPT's own (`tests/resources`).
    pub resources_dir: PathBuf,
    /// `TESTING.md` at the repository root.
    pub testing_md: PathBuf,
    /// `file:` URL of `wpt_root`, ending in `/`.
    wpt_root_url: Url,
    /// What [`Self::neutralize`] replaces, in order.
    neutral: Vec<(String, &'static str)>,
    /// The ports of the loopback servers started for these locations
    /// ([`Self::note_server_port`]), shared by every clone.
    served_ports: Arc<Mutex<Vec<u16>>>,
}

impl Locations {
    /// The locations of this checkout: `tests/` is this crate's manifest
    /// directory (overridable with the `FERRITE_TESTS_DIR` environment
    /// variable, for a relocated checkout).
    pub fn from_env() -> Result<Self, String> {
        let dir = std::env::var_os("FERRITE_TESTS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
        Self::new(&dir)
    }

    /// The locations under `tests_dir`.
    pub fn new(tests_dir: &Path) -> Result<Self, String> {
        let tests_dir = std::fs::canonicalize(tests_dir)
            .map_err(|e| format!("{}: {e}", tests_dir.display()))?;
        let wpt_root = tests_dir.join("data").join("wpt");
        let wpt_root_url = dir_url(&wpt_root)?;
        let repo_root = tests_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        // The URL form first: the path form is part of it.
        let mut neutral = Vec::new();
        for (dir, stable) in [
            (wpt_root.clone(), NEUTRAL_WPT),
            (tests_dir.join("reftests"), NEUTRAL_REFTESTS),
            (tests_dir.join("resources"), NEUTRAL_RESOURCES),
        ] {
            neutral.push((dir_url(&dir)?.to_string(), stable));
        }
        for (dir, stable) in [
            (wpt_root.clone(), NEUTRAL_WPT),
            (tests_dir.join("reftests"), NEUTRAL_REFTESTS),
            (tests_dir.join("resources"), NEUTRAL_RESOURCES),
        ] {
            neutral.push((format!("{}/", dir.display()), stable));
        }
        Ok(Self {
            neutral,
            served_ports: Arc::default(),
            reftests_dir: tests_dir.join("reftests"),
            output_dir: tests_dir.join("output"),
            baseline_file: tests_dir.join("baselines").join("wpt-reftests.txt"),
            harness_baseline_file: tests_dir.join("baselines").join("wpt-testharness.txt"),
            resources_dir: tests_dir.join("resources"),
            testing_md: repo_root.join("TESTING.md"),
            wpt_root,
            wpt_root_url,
            tests_dir,
        })
    }

    /// `text` with the location of this checkout replaced by a stable name:
    /// the URL (`file:///…/tests/data/wpt/`) and the plain path
    /// (`/…/tests/data/wpt/`) of the WPT root become `file:///wpt/`, those of
    /// `tests/reftests` become `file:///ferrite/` and those of
    /// `tests/resources` `file:///ferrite-resources/`. Names and messages a
    /// page produces can show where the page was loaded from; they are stored
    /// and compared, so they must not depend on the checkout (nor show a
    /// home directory).
    ///
    /// The address of a loopback server of these locations
    /// (`127.0.0.1:<port>`, [`crate::server`]) becomes
    /// `web-platform.test:8000`: the port differs from run to run.
    pub fn neutralize(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (from, to) in &self.neutral {
            if out.contains(from.as_str()) {
                out = out.replace(from.as_str(), to);
            }
        }
        let ports = self
            .served_ports
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for port in ports.iter() {
            out = crate::server::neutralize_origin(&out, *port);
        }
        out
    }

    /// Record the port of a loopback server started for these locations
    /// (and their clones), so that [`Self::neutralize`] hides it.
    pub fn note_server_port(&self, port: u16) {
        let mut ports = self
            .served_ports
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !ports.contains(&port) {
            ports.push(port);
        }
    }

    /// The `file:` URL of the WPT root (ends in `/`).
    pub fn wpt_root_url(&self) -> &Url {
        &self.wpt_root_url
    }

    /// The file of a test or reference id, if the id is well formed
    /// (relative, no `..`, no empty components). A `?query` and a
    /// `#fragment` suffix are not part of the path.
    pub fn path_for_id(&self, id: &str) -> Option<PathBuf> {
        let (id, _) = split_fragment(id);
        let (id, _) = split_query(id);
        let (base, rest) = match id.strip_prefix(FERRITE_PREFIX) {
            Some(rest) => (&self.reftests_dir, rest),
            None => (&self.wpt_root, id),
        };
        if rest.is_empty()
            || rest
                .split('/')
                .any(|c| c.is_empty() || c == "." || c == "..")
        {
            return None;
        }
        let mut path = base.clone();
        for part in rest.split('/') {
            path.push(part);
        }
        Some(path)
    }

    /// The id of a file under the WPT root or `tests/reftests`.
    pub fn id_for_path(&self, path: &Path) -> Option<String> {
        let path = normalize(path);
        if let Ok(rel) = path.strip_prefix(&self.reftests_dir) {
            return join_components(rel).map(|r| format!("{FERRITE_PREFIX}{r}"));
        }
        if let Ok(rel) = path.strip_prefix(&self.wpt_root) {
            return join_components(rel);
        }
        None
    }

    /// The URL a document id is loaded from (`file:`, or `about:blank`),
    /// with the id's `?query` and `#fragment` if it has them.
    pub fn url_for_id(&self, id: &str) -> Option<Url> {
        if id == ABOUT_BLANK {
            return Url::parse(ABOUT_BLANK).ok();
        }
        let mut url = Url::from_file_path(self.path_for_id(id)?).ok()?;
        let (without_fragment, fragment) = split_fragment(id);
        if let (_, Some(query)) = split_query(without_fragment) {
            url.set_query(Some(query));
        }
        if let Some(fragment) = fragment {
            url.set_fragment(Some(fragment));
        }
        Some(url)
    }

    /// The id of the variant `variant` of the test file `file_id`: the
    /// file's id followed by the variant as a URL resolves it (`?a=b c` is
    /// `?a=b%20c`, so that an id never holds a space). A variant is empty
    /// (the file itself) or starts with `?` or `#`, as WPT's lint requires;
    /// `None` for anything else.
    pub fn variant_id(&self, file_id: &str, variant: &str) -> Option<String> {
        let variant = variant.trim();
        if variant.is_empty() {
            return Some(file_id.to_string());
        }
        if !variant.starts_with(['?', '#']) {
            return None;
        }
        let base = self.url_for_id(file_id)?;
        let joined = base.join(variant).ok()?;
        if joined.path() != base.path() {
            return None;
        }
        let mut id = file_id.to_string();
        if let Some(query) = joined.query() {
            id.push('?');
            id.push_str(query);
        }
        if let Some(fragment) = joined.fragment() {
            id.push('#');
            id.push_str(fragment);
        }
        Some(id)
    }

    /// The id of the file a `file:` URL inside the WPT root or
    /// `tests/reftests` names (query and fragment ignored).
    pub fn id_for_url(&self, url: &Url) -> Option<String> {
        if url.as_str() == ABOUT_BLANK {
            return Some(ABOUT_BLANK.to_string());
        }
        if url.scheme() != "file" {
            return None;
        }
        self.id_for_path(&url.to_file_path().ok()?)
    }

    /// The explicit root mapping: a root-relative reference (`/x/y`, not
    /// `//host/…`) becomes the `file:` URL of `<wpt root>/x/y`. `None` for
    /// anything else (relative, absolute or scheme-relative URLs keep
    /// their normal resolution).
    pub fn map_root_relative(&self, reference: &str) -> Option<Url> {
        let r = reference.trim_matches(|c: char| c.is_ascii_whitespace());
        let rest = r.strip_prefix('/')?;
        if rest.starts_with('/') || rest.starts_with('\\') {
            return None;
        }
        if rest == REPORT_SCRIPT_PATH {
            // WPT's `testharnessreport.js` is a stub for vendors to fill in;
            // ours reports the results to the runner (`tests/resources`).
            return Url::from_file_path(self.resources_dir.join("testharnessreport.js")).ok();
        }
        self.wpt_root_url.join(rest).ok()
    }

    /// Resolve `reference` (an `href`) found in the document at `base`:
    /// root-relative references through [`Self::map_root_relative`],
    /// everything else with the URL parser.
    pub fn resolve(&self, base: &Url, reference: &str) -> Option<Url> {
        match self.map_root_relative(reference) {
            Some(url) => Some(url),
            None => base.join(reference.trim()).ok(),
        }
    }

    /// The directory failure images of `id` are written to.
    pub fn output_dir_for(&self, id: &str) -> PathBuf {
        let mut dir = self.output_dir.clone();
        for part in id.split('/').filter(|p| !p.is_empty() && *p != "..") {
            dir.push(part);
        }
        dir
    }
}

/// A document id without its `#fragment`, and the fragment (`None` when
/// the id has none; `Some("")` for a trailing `#`).
pub fn split_fragment(id: &str) -> (&str, Option<&str>) {
    match id.split_once('#') {
        Some((doc, fragment)) => (doc, Some(fragment)),
        None => (id, None),
    }
}

/// A document id without its `?query` (the part after the first `?`; the
/// id must not have a fragment any more, see [`split_fragment`]).
pub fn split_query(id: &str) -> (&str, Option<&str>) {
    match id.split_once('?') {
        Some((doc, query)) => (doc, Some(query)),
        None => (id, None),
    }
}

/// The file part of a document id: without `?query` and `#fragment`.
pub fn file_part(id: &str) -> &str {
    split_query(split_fragment(id).0).0
}

fn dir_url(dir: &Path) -> Result<Url, String> {
    Url::from_directory_path(dir).map_err(|()| format!("{}: not an absolute path", dir.display()))
}

/// Lexically normalize `path` (resolve `.` and `..` without touching the
/// filesystem).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn join_components(rel: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(s) => parts.push(s.to_str()?.to_string()),
            _ => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locations() -> Locations {
        Locations::from_env().unwrap()
    }

    #[test]
    fn ids_paths_and_urls_round_trip() {
        let l = locations();
        let id = "css/CSS2/borders/border-001.xht";
        let path = l.path_for_id(id).unwrap();
        assert!(path.starts_with(&l.wpt_root));
        assert_eq!(l.id_for_path(&path).as_deref(), Some(id));
        let url = l.url_for_id(id).unwrap();
        assert_eq!(url.scheme(), "file");
        assert_eq!(l.id_for_url(&url).as_deref(), Some(id));
        let own = "ferrite/block/x.html";
        assert!(l.path_for_id(own).unwrap().starts_with(&l.reftests_dir));
        assert_eq!(
            l.id_for_path(&l.path_for_id(own).unwrap()).as_deref(),
            Some(own)
        );
    }

    /// A document id may carry a fragment: it is part of the URL the
    /// document loads from, not of its path.
    #[test]
    fn fragments_are_part_of_the_url_not_the_path() {
        let l = locations();
        let id = "acid/acid2/test.html#top";
        assert_eq!(split_fragment(id), ("acid/acid2/test.html", Some("top")));
        assert_eq!(split_fragment("a.html"), ("a.html", None));
        assert_eq!(
            l.path_for_id(id),
            l.path_for_id("acid/acid2/test.html"),
            "the fragment is not a file name"
        );
        let url = l.url_for_id(id).unwrap();
        assert_eq!(url.fragment(), Some("top"));
        assert_eq!(l.id_for_url(&url).as_deref(), Some("acid/acid2/test.html"));
        assert_eq!(
            l.url_for_id("ferrite/a/b.html#x%20y").unwrap().fragment(),
            Some("x%20y")
        );
    }

    /// A variant's query is part of the URL, not of the path; the fragment
    /// comes after it.
    #[test]
    fn queries_are_part_of_the_url_not_the_path() {
        let l = locations();
        let id = "html/syntax/parsing/html5lib_url.html?file=adoption01";
        assert_eq!(
            l.path_for_id(id),
            l.path_for_id("html/syntax/parsing/html5lib_url.html")
        );
        let url = l.url_for_id(id).unwrap();
        assert_eq!(url.query(), Some("file=adoption01"));
        assert_eq!(url.fragment(), None);
        assert_eq!(
            l.id_for_url(&url).as_deref(),
            Some("html/syntax/parsing/html5lib_url.html")
        );
        let both = l.url_for_id("dom/a.html?x=1&y=2#frag").unwrap();
        assert_eq!(
            (both.query(), both.fragment()),
            (Some("x=1&y=2"), Some("frag"))
        );
        assert_eq!(file_part("dom/a.html?x=1#frag"), "dom/a.html");
        assert_eq!(file_part("dom/a.html#frag?not-a-query"), "dom/a.html");
        // Variants: empty, a query, a fragment, both; encoded; never another path.
        let v = |variant: &str| l.variant_id("dom/a.html", variant);
        assert_eq!(v("").as_deref(), Some("dom/a.html"));
        assert_eq!(v("?mode=open").as_deref(), Some("dom/a.html?mode=open"));
        assert_eq!(v("#top").as_deref(), Some("dom/a.html#top"));
        assert_eq!(v("?a=b c#d").as_deref(), Some("dom/a.html?a=b%20c#d"));
        assert_eq!(v("other.html"), None);
        assert_eq!(v("/x/y.html?z"), None);
        assert_eq!(v("//host/x?y"), None);
        assert_eq!(
            l.variant_id("dom/a.window.html", "?include=Node")
                .as_deref(),
            Some("dom/a.window.html?include=Node")
        );
    }

    /// The checkout's location never shows in names and messages: URL and
    /// plain path of the WPT root alike, whatever the checkout.
    #[test]
    fn the_checkout_location_is_neutralized() {
        let l = locations();
        let root_url = l.wpt_root_url().to_string();
        let root = format!("{}/", l.wpt_root.display());
        assert!(root_url.starts_with("file:///") && root_url.len() > "file:///wpt/".len());
        let n = |t: &str| l.neutralize(t);
        assert_eq!(
            n(&format!("Check {root_url}html/syntax/charset/a.html")),
            "Check file:///wpt/html/syntax/charset/a.html"
        );
        assert_eq!(
            n(&format!("x: {root}html/a.html:3:4 and {root_url}b.html")),
            "x: file:///wpt/html/a.html:3:4 and file:///wpt/b.html"
        );
        let reftests = format!("{}/ferrite/a.html", l.reftests_dir.display());
        assert_eq!(n(&reftests), "file:///ferrite/ferrite/a.html");
        let script = dir_url(&l.resources_dir).unwrap().join("x.js").unwrap();
        assert_eq!(n(script.as_str()), "file:///ferrite-resources/x.js");
        // Other text is untouched, also a similar prefix.
        assert_eq!(n("no path here"), "no path here");
        let sibling = format!("{}x/a.html", root.trim_end_matches('/'));
        assert_eq!(n(&sibling), sibling);
    }

    #[test]
    fn hostile_ids_are_rejected() {
        let l = locations();
        for id in [
            "",
            "../x",
            "css/../../x",
            "a//b",
            "ferrite/",
            "ferrite/../x",
            "./x",
        ] {
            assert!(l.path_for_id(id).is_none(), "{id}");
        }
        assert!(l.id_for_path(Path::new("/etc/passwd")).is_none());
    }

    #[test]
    fn root_relative_references_map_to_the_wpt_root() {
        let l = locations();
        let mapped = l.map_root_relative("/fonts/ahem.css").unwrap();
        assert_eq!(l.id_for_url(&mapped).as_deref(), Some("fonts/ahem.css"));
        // The report script of testharness.js is ours, not the vendored stub.
        let report = l
            .map_root_relative("/resources/testharnessreport.js")
            .unwrap();
        assert_eq!(
            report.to_file_path().unwrap(),
            l.resources_dir.join("testharnessreport.js")
        );
        assert!(l.resources_dir.join("testharnessreport.js").is_file());
        let harness = l.map_root_relative("/resources/testharness.js").unwrap();
        assert_eq!(
            l.id_for_url(&harness).as_deref(),
            Some("resources/testharness.js")
        );
        assert!(l.map_root_relative("//example.com/x").is_none());
        assert!(l.map_root_relative("support/x.png").is_none());
        assert!(l.map_root_relative("http://a/b").is_none());
        let blank = l.resolve(&l.wpt_root_url().clone(), "about:blank").unwrap();
        assert_eq!(l.id_for_url(&blank).as_deref(), Some(ABOUT_BLANK));
        assert_eq!(l.url_for_id(ABOUT_BLANK).unwrap().as_str(), ABOUT_BLANK);
        let base = l.url_for_id("css/CSS2/borders/border-001.xht").unwrap();
        let rel = l.resolve(&base, "../reference/a-ref.xht").unwrap();
        assert_eq!(
            l.id_for_url(&rel).as_deref(),
            Some("css/CSS2/reference/a-ref.xht")
        );
        let abs = l.resolve(&base, " /css/reference/ref.xht").unwrap();
        assert_eq!(l.id_for_url(&abs).as_deref(), Some("css/reference/ref.xht"));
    }
}
