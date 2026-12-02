//! Times one `parse_document` (and one serialization) per input size to
//! spot super-linear behaviour: the input is a raw HTML *unit* that is
//! repeated `n` times, optionally between a prefix and a suffix.
//!
//! ```sh
//! cargo run --release --manifest-path fuzz/Cargo.toml --example parse_time -- \
//!     '<body a{i}>' 5000 10000 20000
//! ```
//!
//! `{i}` in the unit is replaced by the repetition index. Prints the time per
//! size and the growth factor relative to the previous size (≈ the size ratio
//! for linear behaviour, its square for quadratic).

use std::time::{Duration, Instant};

use ferrite_html::{ParseOptions, parse_document, serialize_children};

fn build(prefix: &str, unit: &str, suffix: &str, n: usize) -> String {
    let mut s = String::with_capacity(prefix.len() + suffix.len() + unit.len() * n + 8 * n);
    s.push_str(prefix);
    for i in 0..n {
        if unit.contains("{i}") {
            s.push_str(&unit.replace("{i}", &i.to_string()));
        } else {
            s.push_str(unit);
        }
    }
    s.push_str(suffix);
    s
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(unit) = args.first() else {
        eprintln!("usage: parse_time <unit> <n>... [--prefix P] [--suffix S]");
        std::process::exit(2);
    };
    let mut prefix = String::new();
    let mut suffix = String::new();
    let mut sizes = Vec::new();
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--prefix" => prefix = it.next().cloned().unwrap_or_default(),
            "--suffix" => suffix = it.next().cloned().unwrap_or_default(),
            n => match n.parse::<usize>() {
                Ok(n) => sizes.push(n),
                Err(_) => {
                    eprintln!("bad size {n:?}");
                    std::process::exit(2);
                }
            },
        }
    }
    let mut previous: Option<(usize, Duration)> = None;
    for n in sizes {
        let input = build(&prefix, unit, &suffix, n);
        let t = Instant::now();
        let doc = parse_document(&input, &ParseOptions::default());
        let parse = t.elapsed();
        let t = Instant::now();
        let html = serialize_children(&doc, doc.root());
        let ser = t.elapsed();
        let growth = previous
            .map(|(pn, pt)| {
                format!(
                    "  (size x{:.1}, time x{:.1})",
                    n as f64 / pn as f64,
                    parse.as_secs_f64() / pt.as_secs_f64().max(1e-9)
                )
            })
            .unwrap_or_default();
        println!(
            "n={n:>7} input={:>9}B nodes={:>8} parse={parse:>12.3?} serialize={ser:>10.3?} out={}B{growth}",
            input.len(),
            doc.len(),
            html.len()
        );
        previous = Some((n, parse));
    }
}
