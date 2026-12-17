//! Times `ferrite_ipc` encoding and decoding of a glyph-heavy display list,
//! the main cost of a frame crossing the process boundary: the shape of the
//! engine's `large_frame_timing` test (10,000 items, 8,000 of them glyph
//! runs of 50 glyphs, i.e. 400,000 glyphs) without the engine around it.
//! Prints the best of several rounds.
//!
//! ```sh
//! cargo run --release --manifest-path fuzz/Cargo.toml --example ipc_decode_time
//! ```

use std::hint::black_box;
use std::time::Instant;

use ferrite_gfx::{Color, CornerRadii, FontId, GlyphId, Point, Rect, Size};
use ferrite_paint::{DisplayItem, DisplayList, Glyph, GlyphRun};

fn run(font: u32, text: &str) -> GlyphRun {
    let mut x = 10.0;
    let glyphs = text
        .chars()
        .map(|c| {
            let glyph = Glyph {
                id: GlyphId(c as u32 % 4096),
                origin: Point::new(x, 100.5),
            };
            x += 7.25;
            glyph
        })
        .collect();
    GlyphRun {
        font: FontId(font),
        size: 16.0,
        color: Color::BLACK,
        glyphs,
        bounds: Rect::new(10.0, 90.0, x - 10.0, 20.0),
        is_color: false,
    }
}

fn best_ms<T>(rounds: usize, mut f: impl FnMut() -> T) -> f64 {
    (0..rounds)
        .map(|_| {
            let start = Instant::now();
            black_box(f());
            start.elapsed().as_secs_f64() * 1e3
        })
        .fold(f64::MAX, f64::min)
}

fn main() {
    let text = "The quick brown fox jumps over the lazy dog, again";
    let mut list = DisplayList::new(Size::new(800.0, 20_000.0), Color::WHITE);
    for i in 0..10_000u32 {
        list.push(if i % 5 == 0 {
            DisplayItem::Rect {
                rect: Rect::new(0.0, i as f32, 300.0, 18.0),
                radii: CornerRadii::ZERO,
                color: Color::from_hex_rgb(0xEEEEEE),
            }
        } else {
            DisplayItem::Text(run(3, text))
        });
    }
    let glyphs = list
        .items
        .iter()
        .map(|i| match i {
            DisplayItem::Text(r) => r.glyphs.len(),
            _ => 0,
        })
        .sum::<usize>();
    let bytes = match ferrite_ipc::to_bytes(&list) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("{e}");
            return;
        }
    };
    // `ROUNDS=n` sets the rounds (default 30); `ONLY=decode` skips encoding,
    // to attach a profiler to the decoder.
    let rounds = std::env::var("ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let only_decode = std::env::var("ONLY").is_ok_and(|v| v == "decode");
    let encode = if only_decode {
        f64::NAN
    } else {
        best_ms(rounds, || ferrite_ipc::to_bytes(&list))
    };
    let decode = best_ms(rounds, || ferrite_ipc::from_bytes::<DisplayList>(&bytes));
    println!(
        "{} items, {glyphs} glyphs, {} KiB: encode {encode:.2} ms, decode {decode:.2} ms ({:.1} ns per glyph)",
        list.items.len(),
        bytes.len() / 1024,
        decode * 1e6 / glyphs as f64
    );
}
