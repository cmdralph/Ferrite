//! The Public Suffix List and its matching algorithm
//! (<https://github.com/publicsuffix/list/wiki/Format#formal-algorithm>).
//!
//! The list is vendored at `data/public_suffix_list.dat` and parsed lazily
//! on first use. Both the ICANN and PRIVATE sections are used, as browsers
//! do for cookie and site decisions. Unicode rules are converted to their
//! ASCII (punycode) form with the URL Standard's domain-to-ASCII, which is
//! also the form `url::Url` hosts are in.

use std::collections::HashMap;
use std::sync::OnceLock;

/// The vendored list text.
const LIST_TEXT: &str = include_str!("../data/public_suffix_list.dat");

/// Which section of the list a rule came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    /// `===BEGIN ICANN DOMAINS===`.
    Icann,
    /// `===BEGIN PRIVATE DOMAINS===`.
    Private,
}

/// The rule kinds registered under one key. A key can carry several kinds,
/// e.g. `ck` has the wildcard `*.ck` while `www.ck` is an exception.
#[derive(Clone, Copy, Debug, Default)]
struct RuleSet {
    /// `foo.bar`: matches exactly `foo.bar`.
    normal: Option<Section>,
    /// `*.foo.bar`, stored under `foo.bar`: matches `<label>.foo.bar`.
    wildcard: Option<Section>,
    /// `!foo.bar`: an exception; the public suffix is `bar`.
    exception: Option<Section>,
}

/// The outcome of a public-suffix lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuffixMatch {
    /// The public suffix of the queried domain (lowercase ASCII).
    pub public_suffix: String,
    /// The registrable domain (public suffix plus one label), if the
    /// domain has a label to the left of its public suffix.
    pub registrable_domain: Option<String>,
    /// The section of the prevailing rule; `None` when only the implicit
    /// `*` rule matched (an unlisted TLD).
    pub section: Option<Section>,
}

/// A parsed public suffix list.
#[derive(Debug, Default)]
pub struct PublicSuffixList {
    rules: HashMap<String, RuleSet>,
}

impl PublicSuffixList {
    /// The vendored list, parsed once.
    pub fn global() -> &'static Self {
        static LIST: OnceLock<PublicSuffixList> = OnceLock::new();
        LIST.get_or_init(|| Self::parse(LIST_TEXT))
    }

    /// Parses list text in the publicsuffix.org format: one rule per line,
    /// `//` comments, the first whitespace-delimited token of a line is the
    /// rule, and section markers in comments.
    pub fn parse(text: &str) -> Self {
        let mut rules: HashMap<String, RuleSet> = HashMap::new();
        let mut section = Section::Icann;
        for line in text.lines() {
            let line = line.trim();
            if let Some(comment) = line.strip_prefix("//") {
                if comment.contains("===BEGIN PRIVATE DOMAINS===") {
                    section = Section::Private;
                } else if comment.contains("===BEGIN ICANN DOMAINS===") {
                    section = Section::Icann;
                }
                continue;
            }
            let Some(rule) = line.split_whitespace().next() else {
                continue;
            };
            let (kind, body) = if let Some(rest) = rule.strip_prefix('!') {
                (2u8, rest)
            } else if let Some(rest) = rule.strip_prefix("*.") {
                (1u8, rest)
            } else {
                (0u8, rule)
            };
            let Some(key) = to_ascii_domain(body) else {
                continue;
            };
            let entry = rules.entry(key).or_default();
            match kind {
                0 => entry.normal = Some(section),
                1 => entry.wildcard = Some(section),
                _ => entry.exception = Some(section),
            }
        }
        Self { rules }
    }

    /// Number of distinct rule keys (for diagnostics).
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// Whether the list has no rules.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Runs the formal algorithm on `domain`. The input is lowercased; one
    /// trailing dot (a fully-qualified name) is ignored for matching and
    /// preserved in the results. Returns `None` for inputs that are not
    /// domains: empty, an empty label (leading dot, `..`), or IP literals.
    pub fn lookup(&self, domain: &str) -> Option<SuffixMatch> {
        let lowered = domain.to_ascii_lowercase();
        let (name, trailing_dot) = match lowered.strip_suffix('.') {
            Some(stripped) => (stripped, true),
            None => (lowered.as_str(), false),
        };
        if name.is_empty() || name.starts_with('[') || name.parse::<std::net::Ipv4Addr>().is_ok() {
            return None;
        }
        if name.split('.').any(str::is_empty) {
            return None;
        }
        // Byte offsets of each label's start.
        let mut starts = vec![0usize];
        for (i, b) in name.bytes().enumerate() {
            if b == b'.' {
                starts.push(i + 1);
            }
        }
        let label_count = starts.len();

        // Step 2: the implicit "*" rule (one label).
        let mut suffix_labels = 1usize;
        let mut section = None;
        let mut exception_labels: Option<(usize, Section)> = None;
        for (i, &start) in starts.iter().enumerate() {
            let suffix = name.get(start..).unwrap_or("");
            let labels_here = label_count - i;
            if let Some(set) = self.rules.get(suffix) {
                if let Some(s) = set.exception
                    && exception_labels.is_none()
                {
                    // Step 5: an exception rule drops its leftmost label.
                    exception_labels = Some((labels_here - 1, s));
                }
                // `>=`: a listed one-label rule (`com`) matches as many
                // labels as the implicit `*` rule but still sets the
                // section (it is not an unlisted TLD).
                if let Some(s) = set.normal
                    && labels_here >= suffix_labels
                {
                    suffix_labels = labels_here;
                    section = Some(s);
                }
            }
            // A wildcard `*.X` matches this suffix when X is the remainder.
            if let Some(&next_start) = starts.get(i + 1)
                && let Some(set) = self.rules.get(name.get(next_start..).unwrap_or(""))
                && let Some(s) = set.wildcard
                && labels_here > suffix_labels
            {
                suffix_labels = labels_here;
                section = Some(s);
            }
        }
        // Step 3: an exception rule prevails over all others.
        if let Some((labels, s)) = exception_labels {
            // A single-label exception (`!b`) would leave an empty suffix;
            // fall back to the implicit `*` rule so the public suffix and the
            // registrable domain stay consistent.
            suffix_labels = labels.max(1);
            section = Some(s);
        }

        let suffix_start = label_count
            .checked_sub(suffix_labels)
            .and_then(|i| starts.get(i).copied())
            .unwrap_or(0);
        let mut public_suffix = name.get(suffix_start..).unwrap_or("").to_string();
        let registrable = label_count
            .checked_sub(suffix_labels + 1)
            .and_then(|i| starts.get(i).copied())
            .and_then(|start| name.get(start..))
            .map(str::to_string);
        let mut registrable_domain = registrable;
        if trailing_dot {
            public_suffix.push('.');
            if let Some(r) = &mut registrable_domain {
                r.push('.');
            }
        }
        Some(SuffixMatch {
            public_suffix,
            registrable_domain,
            section,
        })
    }

    /// The registrable domain ("eTLD+1") of `domain`, or `None` when the
    /// domain is itself a public suffix or not a domain.
    pub fn registrable_domain(&self, domain: &str) -> Option<String> {
        self.lookup(domain)?.registrable_domain
    }

    /// The public suffix of `domain`.
    pub fn public_suffix(&self, domain: &str) -> Option<String> {
        self.lookup(domain).map(|m| m.public_suffix)
    }

    /// Whether `domain` is exactly a public suffix (including single-label
    /// names under the implicit `*` rule, e.g. `localhost`).
    pub fn is_public_suffix(&self, domain: &str) -> bool {
        self.lookup(domain)
            .is_some_and(|m| m.registrable_domain.is_none())
    }
}

/// Converts a rule or domain to lowercase ASCII via the URL Standard's
/// domain-to-ASCII (UTS #46). Returns `None` if conversion fails.
fn to_ascii_domain(domain: &str) -> Option<String> {
    if domain.is_ascii() {
        return Some(domain.to_ascii_lowercase());
    }
    let ascii = url::quirks::domain_to_ascii(domain);
    if ascii.is_empty() { None } else { Some(ascii) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fuzz regression `net_url/psl-single-label-exception`.
    #[test]
    fn single_label_exception_rule_is_consistent() {
        let list = PublicSuffixList::parse("!b\n");
        let m = list.lookup("x.b").expect("domain");
        assert_eq!(m.public_suffix, "b");
        assert_eq!(m.registrable_domain.as_deref(), Some("x.b"));
    }

    /// Runs the official `tests/test_psl.txt` vectors (vendored) against
    /// the vendored list. Inputs and expectations are converted to ASCII
    /// the way the test harness specifies.
    #[test]
    fn official_test_vectors() {
        let list = PublicSuffixList::global();
        let text = include_str!("../data/test_psl.txt");
        let mut total = 0;
        let mut passed = 0;
        let mut failures = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            let Some(args) = line
                .strip_prefix("checkPublicSuffix(")
                .and_then(|l| l.strip_suffix(");"))
            else {
                continue;
            };
            let parse_arg = |s: &str| -> Option<String> {
                let s = s.trim();
                if s == "null" {
                    None
                } else {
                    Some(s.trim_matches('\'').to_string())
                }
            };
            let mut parts = args.splitn(2, ',');
            let input = parts.next().and_then(parse_arg);
            let expected = parts.next().and_then(parse_arg);
            total += 1;
            let actual = input.as_deref().and_then(|domain| {
                let ascii = to_ascii_domain(domain)?;
                list.registrable_domain(&ascii)
            });
            let expected_ascii = expected.as_deref().and_then(to_ascii_domain);
            if actual == expected_ascii {
                passed += 1;
            } else {
                failures.push(format!(
                    "{input:?}: expected {expected_ascii:?}, got {actual:?}"
                ));
            }
        }
        println!("PSL test vectors: {passed}/{total} passed");
        assert!(total > 60, "test vectors not found");
        assert!(failures.is_empty(), "failures: {failures:#?}");
    }

    #[test]
    fn wildcard_and_exception() {
        let list = PublicSuffixList::parse(
            "ck\n*.ck\n!www.ck\ncom\n// ===BEGIN PRIVATE DOMAINS===\nblogspot.com\n",
        );
        assert_eq!(list.public_suffix("a.b.ck").as_deref(), Some("b.ck"));
        assert_eq!(list.registrable_domain("a.b.ck").as_deref(), Some("a.b.ck"));
        assert_eq!(list.registrable_domain("www.ck").as_deref(), Some("www.ck"));
        assert_eq!(
            list.registrable_domain("x.www.ck").as_deref(),
            Some("www.ck")
        );
        assert_eq!(
            list.registrable_domain("foo.blogspot.com").as_deref(),
            Some("foo.blogspot.com")
        );
        assert_eq!(
            list.lookup("foo.blogspot.com").map(|m| m.section),
            Some(Some(Section::Private))
        );
        assert!(list.is_public_suffix("blogspot.com"));
        assert!(list.is_public_suffix("localhost"));
        assert!(!list.is_public_suffix("example.com"));
        // A listed one-label rule reports its section; an unlisted TLD
        // (implicit `*` rule) reports none.
        assert_eq!(
            list.lookup("example.com").map(|m| m.section),
            Some(Some(Section::Icann))
        );
        assert_eq!(list.lookup("example.zz").map(|m| m.section), Some(None));
        assert_eq!(list.public_suffix("example.com").as_deref(), Some("com"));
    }

    #[test]
    fn odd_inputs_do_not_panic() {
        let list = PublicSuffixList::global();
        for input in [
            "",
            ".",
            "..",
            "a..b",
            ".com",
            "com.",
            "example.com.",
            "127.0.0.1",
            "[::1]",
            "é.com",
            "\u{0}",
        ] {
            let _ = list.lookup(input);
        }
        assert_eq!(
            list.registrable_domain("example.com.").as_deref(),
            Some("example.com.")
        );
        assert_eq!(list.registrable_domain("127.0.0.1"), None);
    }

    #[test]
    fn real_world() {
        let list = PublicSuffixList::global();
        assert!(list.len() > 5000);
        assert_eq!(
            list.registrable_domain("www.bbc.co.uk").as_deref(),
            Some("bbc.co.uk")
        );
        assert_eq!(
            list.registrable_domain("user.github.io").as_deref(),
            Some("user.github.io")
        );
        assert_eq!(
            list.registrable_domain("a.b.example.com").as_deref(),
            Some("example.com")
        );
        assert!(list.is_public_suffix("co.uk"));
        assert!(list.is_public_suffix("github.io"));
    }
}
