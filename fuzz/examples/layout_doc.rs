//! Prints the document and style sheet a `layout_flex_grid` input
//! generates, then times the harness on it.
//!
//! ```sh
//! cargo run --release --manifest-path fuzz/Cargo.toml --example layout_doc -- FILE
//! ```

use std::time::Instant;

fn main() {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: layout_doc FILE");
        std::process::exit(2);
    };
    let data = match std::fs::read(&path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{path}: {e}");
            std::process::exit(1);
        }
    };
    let (html, css) = ferrite_fuzz::layout::document(&data);
    println!("flags: {:#04x}", data.first().copied().unwrap_or(0));
    println!("--- sheet ({} bytes)\n{css}", css.len());
    println!("--- document ({} bytes)\n{html}", html.len());
    let start = Instant::now();
    ferrite_fuzz::layout::flex_grid(&data);
    println!("--- harness: {:.2?}", start.elapsed());
}
