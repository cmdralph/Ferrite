//! `<color>` parsing against the css-parsing-tests color suites
//! (`tests/data/css-parsing-tests/color*.json`, when vendored) and a
//! hand-written table of CSS Color 3/4 cases.
//!
//! Each suite entry is `[input, expected]` where `expected` is `null` for
//! an invalid color or the serialization of the parsed color. Ferrite
//! computes every color into sRGB, so the expected serialization is itself
//! parsed and the two results are compared in 8-bit sRGB (±1 per channel).

use std::path::PathBuf;

use ferrite_css::parse_declaration_list;
use ferrite_css::properties::{
    ApplicableDeclaration, ComputeContext, ParserContext, compute_style, parse_declaration,
};
use ferrite_gfx::Color;
use ferrite_gfx::test_font::AhemFont;

/// Parse `value` as the `color` property and compute it on a child of a
/// black-text root (so `currentcolor` is black).
fn color(value: &str) -> Option<Color> {
    let ctx = ParserContext::default();
    let raw = parse_declaration_list(&format!("color: {value}"));
    let first = raw.first()?;
    // The declaration must consist of exactly the color.
    if raw.len() != 1 {
        return None;
    }
    let decls = parse_declaration(first, &ctx).ok()?;
    let applicable: Vec<ApplicableDeclaration<'_>> = decls
        .iter()
        .map(|d| ApplicableDeclaration {
            decl: d,
            origin: ferrite_css::properties::Origin::Author,
            layer: u32::MAX,
            important: false,
        })
        .collect();
    let cctx = ComputeContext {
        viewport: ferrite_gfx::Size::new(800.0, 600.0),
        root_font_size: 16.0,
        fonts: &AhemFont,
        quirks: false,
        is_root: false,
        element: None,
        prefers_dark: false,
        device_pixel_ratio: 1.0,
    };
    let root = ferrite_css::ComputedStyle::initial();
    Some(compute_style(&applicable, Some(&root), false, &cctx).color())
}

fn close(a: Color, b: Color) -> bool {
    let (a, b) = (a.to_rgba8(), b.to_rgba8());
    a.iter().zip(b.iter()).all(|(x, y)| x.abs_diff(*y) <= 1)
}

#[test]
fn hand_written_color_cases() {
    // (input, Some([r, g, b, a]) or None for invalid)
    let cases: &[(&str, Option<[u8; 4]>)] = &[
        // CSS Color 3/4: hex.
        ("#000", Some([0, 0, 0, 255])),
        ("#00", None),
        ("#0000", Some([0, 0, 0, 0])),
        ("#00000", None),
        ("#000000", Some([0, 0, 0, 255])),
        ("#0000000", None),
        ("#00000000", Some([0, 0, 0, 0])),
        ("#123456789", None),
        ("#FFFfff", Some([255, 255, 255, 255])),
        ("#abcdefg", None),
        ("#ABC", Some([0xaa, 0xbb, 0xcc, 255])),
        ("#f0f8", Some([255, 0, 255, 0x88])),
        // Keywords.
        ("red", Some([255, 0, 0, 255])),
        ("RED", Some([255, 0, 0, 255])),
        ("transparent", Some([0, 0, 0, 0])),
        ("rebeccapurple", Some([0x66, 0x33, 0x99, 255])),
        ("grey", Some([128, 128, 128, 255])),
        ("currentcolor", Some([0, 0, 0, 255])),
        ("cornflower", None),
        ("\"red\"", None),
        // rgb()/rgba(): legacy and modern syntax.
        ("rgb(0, 51, 255)", Some([0, 51, 255, 255])),
        ("rgb(0%, 20%, 100%)", Some([0, 51, 255, 255])),
        ("rgb(0, 20%, 100%)", None),
        ("rgb(0 51 255)", Some([0, 51, 255, 255])),
        ("rgb(0 20% 255)", Some([0, 51, 255, 255])),
        ("rgb(0, 51, 255, 0.2)", Some([0, 51, 255, 51])),
        ("rgba(0, 51, 255, 20%)", Some([0, 51, 255, 51])),
        ("rgb(0 51 255 / 0.2)", Some([0, 51, 255, 51])),
        ("rgb(0 51 255 / 20%)", Some([0, 51, 255, 51])),
        ("rgb(0, 51, 255 / 0.2)", None),
        ("rgb(0 51 255, 0.2)", None),
        ("rgb(-51, 306, 0)", Some([0, 255, 0, 255])),
        ("rgb(42.5, 0, 0)", Some([43, 0, 0, 255])),
        ("rgb(0, 0, 0, 2)", Some([0, 0, 0, 255])),
        ("rgb(0, 0, 0, -1)", Some([0, 0, 0, 0])),
        ("rgb(0, 0)", None),
        ("rgb(0, 0, 0, 0, 0)", None),
        ("rgb()", None),
        ("rgb(none none none)", Some([0, 0, 0, 255])),
        ("rgb(none, 0, 0)", None),
        ("RGBA(255, 255, 255, 1)", Some([255, 255, 255, 255])),
        ("rgb(calc(255) calc(50% + 0%) 0)", Some([255, 128, 0, 255])),
        // hsl()/hsla().
        ("hsl(120, 100%, 50%)", Some([0, 255, 0, 255])),
        ("hsl(120deg, 100%, 50%)", Some([0, 255, 0, 255])),
        ("hsl(120 100% 50%)", Some([0, 255, 0, 255])),
        ("hsl(120 100 50)", Some([0, 255, 0, 255])),
        ("hsl(120, 100, 50)", None),
        ("hsl(0.33333turn 100% 50%)", Some([0, 255, 0, 255])),
        ("hsl(-240 100% 50%)", Some([0, 255, 0, 255])),
        ("hsl(480 100% 50%)", Some([0, 255, 0, 255])),
        ("hsla(240, 100%, 50%, 0.5)", Some([0, 0, 255, 128])),
        ("hsl(0, -10%, 50%)", Some([128, 128, 128, 255])),
        ("hsl(none 0% 50%)", Some([128, 128, 128, 255])),
        ("hsl(10px 100% 50%)", None),
        // hwb().
        ("hwb(120 0% 0%)", Some([0, 255, 0, 255])),
        ("hwb(120 100% 100%)", Some([128, 128, 128, 255])),
        ("hwb(120, 0%, 0%)", None),
        // lab/lch/oklab/oklch (CSS Color 4 §8, §9).
        ("lab(50% 0 0)", Some([119, 119, 119, 255])),
        ("lch(50% 0 0)", Some([119, 119, 119, 255])),
        ("oklab(50% 0 0)", Some([99, 99, 99, 255])),
        ("oklch(0.5 0 0)", Some([99, 99, 99, 255])),
        ("lab(100 0 0 / 0.5)", Some([255, 255, 255, 128])),
        ("lab(0, 0, 0)", None),
        ("oklch(62.8% 0.2577 29.23)", Some([255, 0, 0, 255])),
        // color() (CSS Color 4 §10).
        ("color(srgb 0 0.2 1)", Some([0, 51, 255, 255])),
        ("color(srgb 0% 20% 100% / 50%)", Some([0, 51, 255, 128])),
        ("color(xyz 0 0 0)", Some([0, 0, 0, 255])),
        ("color(srgb 1 1)", None),
        ("color(unknown 1 1 1)", None),
        // Color 5.
        ("color-mix(in srgb, red, blue)", Some([128, 0, 128, 255])),
        ("color-mix(in srgb, red 0%, blue)", Some([0, 0, 255, 255])),
        ("color-mix(in srgb, red 0%, blue 0%)", None),
        ("color-mix(in srgb, red -10%, blue)", None),
        ("light-dark(red, blue)", Some([255, 0, 0, 255])),
        ("rgb(from rgb(10 20 30) b g r)", Some([30, 20, 10, 255])),
        // System colors (light scheme).
        ("CanvasText", Some([0, 0, 0, 255])),
        ("LinkText", Some([0, 0, 0xee, 255])),
    ];
    let mut failures = Vec::new();
    for (input, want) in cases {
        let got = color(input).filter(|_| {
            // An invalid declaration leaves the initial color; distinguish
            // by also checking validity directly.
            let raw = parse_declaration_list(&format!("color: {input}"));
            raw.first()
                .is_some_and(|d| parse_declaration(d, &ParserContext::default()).is_ok())
        });
        let ok = match (got, want) {
            (None, None) => true,
            (Some(g), Some(w)) => close(g, Color::from_rgba8(w[0], w[1], w[2], w[3])),
            _ => false,
        };
        if !ok {
            failures.push(format!(
                "{input}: got {:?}, want {want:?}",
                got.map(Color::to_rgba8)
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

fn suite_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/css-parsing-tests")
}

#[test]
fn css_parsing_tests_color_suites() {
    let Ok(entries) = std::fs::read_dir(suite_dir()) else {
        eprintln!("css-parsing-tests not vendored; skipping");
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("color") && n.ends_with(".json"))
        })
        .collect();
    files.sort();
    if files.is_empty() {
        eprintln!("no color*.json files in the vendored css-parsing-tests; skipping");
        return;
    }
    let ctx = ParserContext::default();
    let valid = |s: &str| {
        let raw = parse_declaration_list(&format!("color: {s}"));
        raw.len() == 1
            && raw
                .first()
                .is_some_and(|d| parse_declaration(d, &ctx).is_ok())
    };
    let mut total = 0;
    let mut passed = 0;
    let mut failures = Vec::new();
    for f in &files {
        let Ok(text) = std::fs::read_to_string(f) else {
            continue;
        };
        let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(&text)
        else {
            continue;
        };
        for pair in items.chunks(2) {
            let [input, expected] = pair else { continue };
            let Some(input) = input.as_str() else {
                continue;
            };
            total += 1;
            let ok = match expected {
                serde_json::Value::Null => !valid(input),
                serde_json::Value::String(exp) => {
                    valid(input)
                        && matches!((color(input), color(exp)), (Some(a), Some(b)) if close(a, b))
                }
                _ => false,
            };
            if ok {
                passed += 1;
            } else if failures.len() < 50 {
                failures.push(format!("{}: {input:?} -> {expected}", f.display()));
            }
        }
    }
    eprintln!("css-parsing-tests color suites: {passed}/{total}");
    for f in &failures {
        eprintln!("  FAIL {f}");
    }
    assert!(
        total == 0 || passed * 100 >= total * 95,
        "{passed}/{total} color tests passed"
    );
}
