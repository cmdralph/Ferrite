//! html5lib tree-construction tests, run through the public parser API.
//!
//! The suite now lives in WPT (`html/syntax/parsing/resources/*.dat`) and is
//! vendored into `tests/data/html5lib-tests/tree-construction`. Format
//! (<https://github.com/html5lib/html5lib-tests/blob/master/tree-construction/README.md>):
//! blocks start with `#data`; sections `#errors`, `#new-errors`,
//! `#document-fragment` (context element: `td`, `svg path`, `math mi`),
//! `#script-off`, `#script-on` and `#document` (the expected tree in the
//! `| ` dump format). Tests without a `#script-*` section run with
//! scripting both on and off and must pass in both. Parse errors are not
//! compared (their reporting is not normative).
//!
//! Every input is fed in one chunk; chunked feeding is the tokenizer's
//! concern and is tested there. Set `FERRITE_HTML5LIB_VERBOSE=1` to print
//! every failure (otherwise the first few are shown), and
//! `FERRITE_HTML5LIB_FILTER=<substring>` to run only matching files.

use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

use ferrite_dom::dump::html5lib_tree;
use ferrite_dom::{Atom, Document, Namespace, QualName};
use ferrite_html::{ParseOptions, parse_document, parse_fragment};

/// Minimum number of passing tests (out of 1,973 `#data` blocks).
///
/// This branch only has the placeholder tokenizer (it turns the whole input
/// into one character token), so end-to-end results are meaningless until
/// it is merged with the real tokenizer. The floor is therefore 0; the
/// integrator raises it to the achieved total after the merge so the pass
/// count can never silently regress. (Pre-merge check against the
/// in-progress real tokenizer: 1,967 pass, fed whole or one character at a
/// time; the 6 failures are the `scripted_*.dat` tests, which need script
/// execution.)
const PASS_FLOOR: usize = 0;

/// Failures printed when `FERRITE_HTML5LIB_VERBOSE` is unset.
const SHOWN_FAILURES: usize = 10;

#[derive(Debug, Default)]
struct TestCase {
    line: usize,
    data: String,
    fragment: Option<String>,
    script: Option<bool>,
    expected: String,
}

/// Split a `.dat` file into test cases.
fn parse_dat(contents: &str) -> Vec<TestCase> {
    const HEADERS: &[&str] = &[
        "#data",
        "#errors",
        "#new-errors",
        "#document-fragment",
        "#script-off",
        "#script-on",
        "#document",
        "#description",
    ];
    let mut cases = Vec::new();
    let mut sections: Vec<(String, Vec<&str>)> = Vec::new();
    let mut start_line = 0;
    let lines: Vec<&str> = contents.split('\n').collect();
    let finish =
        |sections: &mut Vec<(String, Vec<&str>)>, line: usize, cases: &mut Vec<TestCase>| {
            if sections.is_empty() {
                return;
            }
            let mut case = TestCase {
                line,
                ..TestCase::default()
            };
            for (name, body) in sections.drain(..) {
                let mut body = body;
                match name.as_str() {
                    "#data" => case.data = body.join("\n"),
                    "#document-fragment" => {
                        case.fragment = body.first().map(|s| s.trim().to_string());
                    }
                    "#script-off" => case.script = Some(false),
                    "#script-on" => case.script = Some(true),
                    "#document" => {
                        while body.last().is_some_and(|l| l.is_empty()) {
                            body.pop();
                        }
                        let mut expected = String::new();
                        for l in body {
                            expected.push_str(l);
                            expected.push('\n');
                        }
                        case.expected = expected;
                    }
                    _ => {}
                }
            }
            cases.push(case);
        };
    for (i, &line) in lines.iter().enumerate() {
        // A test starts with `#data`, or with an optional `#description`
        // followed by `#data`, at the start of the file or after a blank
        // line.
        let after_blank = i == 0 || lines.get(i - 1).is_some_and(|p| p.is_empty());
        let description_pending =
            sections.len() == 1 && sections.first().is_some_and(|(n, _)| n == "#description");
        let starts_test = (line == "#data" || line == "#description")
            && after_blank
            && !(line == "#data" && description_pending);
        if starts_test {
            // The blank separator line belongs to no section.
            if let Some((_, body)) = sections.last_mut()
                && body.last().is_some_and(|l| l.is_empty())
            {
                body.pop();
            }
            finish(&mut sections, start_line, &mut cases);
            start_line = i + 1;
            sections.push((line.to_string(), Vec::new()));
            continue;
        }
        if HEADERS.contains(&line) && !sections.is_empty() {
            sections.push((line.to_string(), Vec::new()));
            continue;
        }
        if let Some((_, body)) = sections.last_mut() {
            body.push(line);
        }
    }
    finish(&mut sections, start_line, &mut cases);
    cases
}

/// Parse a fragment context such as `td`, `svg path` or `math mi`.
fn context_name(spec: &str) -> QualName {
    match spec.split_once(' ') {
        Some(("svg", local)) => QualName::new(None, Namespace::Svg, Atom::from(local)),
        Some(("math", local)) => QualName::new(None, Namespace::MathMl, Atom::from(local)),
        _ => QualName::html(Atom::from(spec)),
    }
}

/// Parse a test input and dump the result in the html5lib format.
fn run_case(case: &TestCase, scripting: bool) -> String {
    let opts = ParseOptions { scripting };
    match &case.fragment {
        Some(ctx) => {
            let mut doc = Document::new();
            let context = doc.create_element(context_name(ctx), Vec::new());
            let fragment = parse_fragment(&mut doc, context, &case.data, &opts);
            html5lib_tree(&doc, fragment)
        }
        None => {
            let doc = parse_document(&case.data, &opts);
            html5lib_tree(&doc, doc.root())
        }
    }
}

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/data/html5lib-tests/tree-construction")
}

#[test]
// While PASS_FLOOR is 0 (placeholder tokenizer) the floor check is trivially
// true; it becomes meaningful once the integrator raises the floor.
#[allow(clippy::absurd_extreme_comparisons)]
fn html5lib_tree_construction() {
    let verbose = std::env::var_os("FERRITE_HTML5LIB_VERBOSE").is_some();
    let filter = std::env::var("FERRITE_HTML5LIB_FILTER").ok();
    let mut files: Vec<PathBuf> = std::fs::read_dir(data_dir())
        .expect("tree-construction test directory")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "dat"))
        .filter(|p| {
            filter
                .as_deref()
                .is_none_or(|f| p.to_string_lossy().contains(f))
        })
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no .dat files found in {:?}", data_dir());

    let (mut total, mut passed, mut panics) = (0usize, 0usize, 0usize);
    let mut shown = 0usize;
    let mut report = String::new();
    for path in &files {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let contents = std::fs::read_to_string(path).expect("readable .dat file");
        let cases = parse_dat(&contents);
        let mut file_passed = 0usize;
        for case in &cases {
            let modes: &[bool] = match case.script {
                Some(true) => &[true],
                Some(false) => &[false],
                None => &[true, false],
            };
            let mut ok = true;
            for &scripting in modes {
                match catch_unwind(AssertUnwindSafe(|| run_case(case, scripting))) {
                    Ok(actual) if actual == case.expected => {}
                    Ok(actual) => {
                        ok = false;
                        if verbose || shown < SHOWN_FAILURES {
                            shown += 1;
                            let _ = writeln!(
                                report,
                                "FAIL {name}:{} (scripting {}){}\n#data\n{}\n#expected\n{}#actual\n{}",
                                case.line,
                                if scripting { "on" } else { "off" },
                                case.fragment
                                    .as_deref()
                                    .map(|c| format!(" fragment <{c}>"))
                                    .unwrap_or_default(),
                                case.data,
                                case.expected,
                                actual
                            );
                        }
                        break;
                    }
                    Err(_) => {
                        ok = false;
                        panics += 1;
                        let _ = writeln!(report, "PANIC {name}:{}\n{}", case.line, case.data);
                        break;
                    }
                }
            }
            total += 1;
            if ok {
                passed += 1;
                file_passed += 1;
            }
        }
        let note = if name.starts_with("scripted_") {
            " (needs script execution)"
        } else {
            ""
        };
        println!("{name}: {file_passed}/{}{note}", cases.len());
    }
    print!("{report}");
    println!(
        "html5lib tree construction: {passed}/{total} passed ({:.1}%), floor {PASS_FLOOR}",
        if total == 0 {
            0.0
        } else {
            passed as f64 * 100.0 / total as f64
        }
    );
    assert_eq!(panics, 0, "the parser panicked on {panics} test(s)");
    assert!(
        passed >= PASS_FLOOR,
        "html5lib tree construction regressed: {passed} < floor {PASS_FLOOR}"
    );
}

#[test]
fn dat_parser_splits_sections() {
    let cases = parse_dat(
        "#data\n<p>a\n\nb\n#errors\n(1,1): x\n#document\n| <html>\n|   \"a\n\nb\"\n\n#data\n\n#errors\n#document-fragment\nsvg path\n#script-off\n#document\n\n#description\nwhy\n#data\nx\n#errors\n#document\n| \"x\"\n",
    );
    assert_eq!(cases.len(), 3);
    assert_eq!(cases[2].data, "x");
    assert_eq!(cases[2].expected, "| \"x\"\n");
    assert_eq!(cases[0].data, "<p>a\n\nb");
    assert_eq!(cases[0].expected, "| <html>\n|   \"a\n\nb\"\n");
    assert_eq!(cases[1].data, "");
    assert_eq!(cases[1].fragment.as_deref(), Some("svg path"));
    assert_eq!(cases[1].script, Some(false));
    assert_eq!(cases[1].expected, "");
    assert_eq!(context_name("svg path").ns, Namespace::Svg);
    assert_eq!(context_name("td").ns, Namespace::Html);
}
