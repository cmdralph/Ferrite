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
        Ok(Self {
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

    /// The `file:` URL of the WPT root (ends in `/`).
    pub fn wpt_root_url(&self) -> &Url {
        &self.wpt_root_url
    }

    /// The file of a test or reference id, if the id is well formed
    /// (relative, no `..`, no empty components). A `#fragment` suffix is
    /// not part of the path.
    pub fn path_for_id(&self, id: &str) -> Option<PathBuf> {
        let (id, _) = split_fragment(id);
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
    /// with the id's `#fragment` if it has one.
    pub fn url_for_id(&self, id: &str) -> Option<Url> {
        if id == ABOUT_BLANK {
            return Url::parse(ABOUT_BLANK).ok();
        }
        let mut url = Url::from_file_path(self.path_for_id(id)?).ok()?;
        if let (_, Some(fragment)) = split_fragment(id) {
            url.set_fragment(Some(fragment));
        }
        Some(url)
    }

    /// The id of a `file:` URL inside the WPT root or `tests/reftests`
    /// (query and fragment ignored).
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
