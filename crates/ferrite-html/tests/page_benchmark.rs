//! Parse-time benchmark on a real page. Ignored by default; run with
//!
//! ```text
//! FERRITE_BENCH_PAGE=/path/to/page.html \
//!   cargo test --release -p ferrite-html --test page_benchmark -- --ignored --nocapture
//! ```
//!
//! (e.g. `curl -o page.html 'https://en.wikipedia.org/wiki/Rust_(programming_language)'`).
//! Reports the best of several runs for tokenizing alone, for the whole
//! parse from bytes, and the resulting node count.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::time::{Duration, Instant};

use ferrite_dom::{Document, NodeData};
use ferrite_html::tokenizer::{State, Token, Tokenizer};
use ferrite_html::{ParseOptions, parse_document_bytes};

fn best_of<T>(runs: usize, mut f: impl FnMut() -> T) -> (Duration, T) {
    let mut best = Duration::MAX;
    let mut last = None;
    for _ in 0..runs {
        let start = Instant::now();
        let out = f();
        best = best.min(start.elapsed());
        last = Some(out);
    }
    (best, last.expect("at least one run"))
}

fn count_nodes(doc: &Document) -> (usize, usize) {
    let mut nodes = 0;
    let mut elements = 0;
    let mut stack = vec![doc.root()];
    while let Some(n) = stack.pop() {
        nodes += 1;
        if let NodeData::Element(e) = doc.data(n) {
            elements += 1;
            if let Some(c) = e.template_contents {
                stack.push(c);
            }
        }
        stack.extend(doc.children(n));
    }
    (nodes, elements)
}

fn tokenize(text: &str) -> usize {
    let mut t = Tokenizer::new();
    t.feed(text);
    t.end();
    let mut n = 0;
    loop {
        match t.next_token() {
            Some(Token::Eof) | None => return n,
            Some(Token::StartTag(tag)) => {
                n += 1;
                match tag.name.as_str() {
                    "script" => t.set_state(State::ScriptData),
                    "style" | "noscript" | "iframe" | "noembed" | "noframes" | "xmp" => {
                        t.set_state(State::Rawtext)
                    }
                    "title" | "textarea" => t.set_state(State::Rcdata),
                    _ => {}
                }
            }
            Some(_) => n += 1,
        }
    }
}

#[test]
#[ignore = "benchmark; needs FERRITE_BENCH_PAGE"]
fn parse_real_page() {
    let Ok(path) = std::env::var("FERRITE_BENCH_PAGE") else {
        eprintln!("FERRITE_BENCH_PAGE not set; skipping");
        return;
    };
    let bytes = std::fs::read(&path).expect("read page");
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (t_tok, tokens) = best_of(10, || tokenize(&text));
    let (t_parse, (doc, encoding)) = best_of(10, || {
        parse_document_bytes(&bytes, None, &ParseOptions::default())
    });
    let (nodes, elements) = count_nodes(&doc);
    let mb = bytes.len() as f64 / 1e6;
    println!("page: {path} ({mb:.2} MB, {})", encoding.name());
    println!(
        "tokenize: {tokens} tokens in {:.2} ms ({:.0} MB/s)",
        t_tok.as_secs_f64() * 1e3,
        mb / t_tok.as_secs_f64()
    );
    println!(
        "parse:    {nodes} nodes ({elements} elements) in {:.2} ms ({:.0} MB/s)",
        t_parse.as_secs_f64() * 1e3,
        mb / t_parse.as_secs_f64()
    );
}

/// Parses the page in a loop for profiling (`FERRITE_BENCH_SECONDS`, default 8).
#[test]
#[ignore = "profiling loop; needs FERRITE_BENCH_PAGE"]
fn parse_real_page_loop() {
    let Ok(path) = std::env::var("FERRITE_BENCH_PAGE") else {
        return;
    };
    let bytes = std::fs::read(&path).expect("read page");
    let seconds = std::env::var("FERRITE_BENCH_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8);
    let start = Instant::now();
    while start.elapsed().as_secs() < seconds {
        let _ = parse_document_bytes(&bytes, None, &ParseOptions::default());
    }
}
