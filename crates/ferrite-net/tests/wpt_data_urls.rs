//! Runs the vendored WPT `fetch/data-urls` and `mimesniff/mime-types`
//! vectors through the public API and reports pass rates.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use ferrite_net::{MimeType, Url, process_data_url};
use serde_json::Value;

fn load(name: &str) -> Vec<Value> {
    let path = format!("{}/data/{name}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).expect("vendored WPT data");
    serde_json::from_str(&text).expect("valid JSON")
}

fn bytes(value: &Value) -> Option<Vec<u8>> {
    value
        .as_array()?
        .iter()
        .map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
        .collect()
}

/// The outcome of fetching a data: URL string, as WPT observes it: `None`
/// for a network error (including URL parse failures).
fn fetch_data(input: &str) -> Option<(String, Vec<u8>)> {
    let url = Url::parse(input).ok()?;
    let data = process_data_url(&url)?;
    Some((data.mime_type.to_string(), data.body))
}

fn report(name: &str, passed: usize, total: usize, failures: &[String]) {
    println!(
        "{name}: {passed}/{total} passed ({:.1}%)",
        100.0 * passed as f64 / total.max(1) as f64
    );
    for failure in failures {
        println!("  FAIL {failure}");
    }
}

#[test]
fn wpt_data_urls() {
    let tests = load("data-urls.json");
    let mut passed = 0;
    let mut failures = Vec::new();
    for test in &tests {
        let Some(case) = test.as_array() else {
            continue;
        };
        let input = case[0].as_str().expect("input");
        let expected = match case.get(1) {
            Some(Value::String(mime)) => Some((mime.clone(), bytes(&case[2]).expect("bytes"))),
            _ => None,
        };
        let actual = fetch_data(input);
        if actual == expected {
            passed += 1;
        } else {
            failures.push(format!("{input:?}: expected {expected:?}, got {actual:?}"));
        }
    }
    report("WPT data-urls.json", passed, tests.len(), &failures);
    assert_eq!(passed, tests.len(), "data: URL failures");
}

#[test]
fn wpt_base64() {
    let tests = load("base64.json");
    let mut passed = 0;
    let mut failures = Vec::new();
    for test in &tests {
        let case = test.as_array().expect("case");
        let input = case[0].as_str().expect("input");
        let expected = bytes(&case[1]);
        // As in WPT's base64.any.js: fetch("data:;base64," + input).
        let actual = fetch_data(&format!("data:;base64,{input}")).map(|(_, body)| body);
        if actual == expected {
            passed += 1;
        } else {
            failures.push(format!("{input:?}: expected {expected:?}, got {actual:?}"));
        }
    }
    report("WPT base64.json", passed, tests.len(), &failures);
    assert_eq!(passed, tests.len(), "forgiving-base64 failures");
}

#[test]
fn wpt_mime_types() {
    let tests = load("mime-types.json");
    let mut total = 0;
    let mut passed = 0;
    let mut failures = Vec::new();
    for test in &tests {
        let Some(case) = test.as_object() else {
            continue;
        };
        total += 1;
        let input = case["input"].as_str().expect("input");
        let expected = case["output"].as_str().map(str::to_string);
        let actual = MimeType::parse(input).map(|m| m.to_string());
        if actual == expected {
            passed += 1;
        } else {
            failures.push(format!("{input:?}: expected {expected:?}, got {actual:?}"));
        }
    }
    report("WPT mime-types.json", passed, total, &failures);
    assert_eq!(passed, total, "MIME type failures");
}
