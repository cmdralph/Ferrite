//! `<color>` parsing against the css-parsing-tests color suites
//! (`tests/data/css-parsing-tests/color_*.json`, vendored at the commit in
//! `VENDORED_COMMIT`) and a hand-written table of CSS Color 3/4/5 cases.
//!
//! Each suite entry is `[input, expected]` where `expected` is `null` for
//! an invalid color, the serialization of the parsed color, or for
//! `light-dark()` a `[light, dark]` pair. Ferrite computes every color into
//! sRGB, so the expected serialization is itself parsed and the two
//! results are compared in 8-bit sRGB (±1 per channel). The suites
//! serialize `device-cmyk()` as `color(device-cmyk ...)`, which is not
//! `<color>` syntax: the runner reads it back as `device-cmyk(...)`.
//!
//! ```text
//! cargo test -p ferrite-css --test color_parsing -- --nocapture   # pass rates
//! ```

#![allow(clippy::expect_used)]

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
    color_in_scheme(value, false)
}

/// [`color`], with a dark used color scheme (`color-scheme: dark`, for
/// the dark branch of `light-dark()`).
fn color_in_scheme(value: &str, dark: bool) -> Option<Color> {
    let ctx = ParserContext::default();
    let raw = parse_declaration_list(&format!("color: {value}"));
    let first = raw.first()?;
    // The declaration must consist of exactly the color.
    if raw.len() != 1 {
        return None;
    }
    let mut decls = Vec::new();
    if dark {
        for d in parse_declaration_list("color-scheme: dark") {
            decls.extend(parse_declaration(&d, &ctx).ok()?);
        }
    }
    decls.extend(parse_declaration(first, &ctx).ok()?);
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
        prefers_dark: dark,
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

/// Suite entries Ferrite deliberately does not pass, by input prefix, with
/// the reason.
const SUITE_ALLOWLIST: &[(&str, &str)] = &[
    (
        "color(--valid",
        "custom color spaces need @color-profile (CSS Color 5 §11), which is \
         not supported: the declaration is rejected",
    ),
    (
        "light-dark(device-cmyk(0 81% 81% 30%), color(--valid",
        "the dark branch is a custom color space (see above)",
    ),
];

/// The suites serialize `device-cmyk()` as `color(device-cmyk ...)`.
fn expected_syntax(s: &str) -> String {
    match s.strip_prefix("color(device-cmyk ") {
        Some(rest) => format!("device-cmyk({rest}"),
        None => s.to_owned(),
    }
}

fn suite_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/css-parsing-tests")
}

#[test]
fn css_parsing_tests_color_suites() {
    let entries = std::fs::read_dir(suite_dir()).expect("vendored css-parsing-tests");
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
    assert!(!files.is_empty(), "no color_*.json files vendored");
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
    let mut allowed = 0;
    let mut failures = Vec::new();
    let matches = |input: &str, exp: &serde_json::Value, dark: bool| match exp {
        serde_json::Value::Null => color_in_scheme(input, dark).is_none() || !valid(input),
        serde_json::Value::String(exp) => {
            valid(input)
                && matches!(
                    (color_in_scheme(input, dark), color_in_scheme(&expected_syntax(exp), dark)),
                    (Some(a), Some(b)) if close(a, b)
                )
        }
        _ => false,
    };
    for f in &files {
        let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("?");
        let (mut file_total, mut file_passed) = (0, 0);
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
            file_total += 1;
            let ok = match expected {
                // `light-dark()`: [light, dark].
                serde_json::Value::Array(pair) => match pair.as_slice() {
                    [serde_json::Value::Null, serde_json::Value::Null] => !valid(input),
                    [light, dark] => matches(input, light, false) && matches(input, dark, true),
                    _ => false,
                },
                exp => matches(input, exp, false),
            };
            if ok {
                passed += 1;
                file_passed += 1;
            } else if SUITE_ALLOWLIST.iter().any(|(p, _)| input.starts_with(p)) {
                allowed += 1;
            } else {
                failures.push(format!("{name}: {input:?} -> {expected}"));
            }
        }
        eprintln!("  {name}: {file_passed}/{file_total}");
    }
    eprintln!("css-parsing-tests color suites: {passed}/{total} ({allowed} allowlisted)");
    for f in &failures {
        eprintln!("  FAIL {f}");
    }
    assert!(total > 8000, "only {total} color tests found");
    assert!(
        failures.is_empty(),
        "{} unexpected failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
