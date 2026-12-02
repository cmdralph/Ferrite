//! Hostile input for the property layer: the CSS parser fuzz corpus and
//! generated token soups go through every property's grammar and through
//! `compute_style`. Nothing may panic, and computed values stay finite.

use std::path::PathBuf;
use std::sync::Arc;

use ferrite_css::computed::ComputedStyle;
use ferrite_css::parse_declaration_list;
use ferrite_css::properties::{
    ApplicableDeclaration, ComputeContext, LonghandId, Origin, ParserContext, PropertyDeclaration,
    compute_style, parse_declaration,
};
use ferrite_css::values::*;
use ferrite_gfx::test_font::AhemFont;

fn ctx() -> ComputeContext<'static> {
    ComputeContext {
        viewport: ferrite_gfx::Size::new(1024.0, 768.0),
        root_font_size: 16.0,
        fonts: &AhemFont,
        quirks: true,
        is_root: false,
        element: None,
        prefers_dark: true,
        device_pixel_ratio: 2.0,
    }
}

fn finite_lp(l: &LengthPercentage) -> bool {
    match l {
        LengthPercentage::Px(v) | LengthPercentage::Percent(v) => v.is_finite(),
        LengthPercentage::Calc(c) => c.eval(100.0).is_finite(),
    }
}

fn check(style: &ComputedStyle) {
    assert!(style.font.size.is_finite() && style.font.size >= 0.0);
    assert!(style.box_.opacity.is_finite());
    for s in &style.border.sides {
        assert!(s.width.is_finite() && s.width >= 0.0);
    }
    for m in &style.spacing.margin {
        if let LengthPercentageOrAuto::Length(l) = m {
            assert!(finite_lp(l));
        }
    }
    for p in &style.spacing.padding {
        assert!(finite_lp(p));
    }
    let c = style.color();
    assert!(c.r.is_finite() && c.g.is_finite() && c.b.is_finite() && c.a.is_finite());
}

/// Parse `css` as a declaration block in standards and quirks mode and
/// compute a style from it under a parent computed from the same block.
fn exercise(css: &str) {
    for quirks in [false, true] {
        let pctx = ParserContext {
            base_url: Some(Arc::from("https://example.org/")),
            quirks,
            ..ParserContext::default()
        };
        let decls: Vec<PropertyDeclaration> = parse_declaration_list(css)
            .iter()
            .flat_map(|d| parse_declaration(d, &pctx).unwrap_or_default())
            .collect();
        let applicable: Vec<ApplicableDeclaration<'_>> = decls
            .iter()
            .enumerate()
            .map(|(k, d)| ApplicableDeclaration {
                decl: d,
                origin: if k % 3 == 0 {
                    Origin::UserAgent
                } else {
                    Origin::Author
                },
                layer: (k % 2) as u32,
                important: k % 5 == 0,
            })
            .collect();
        let parent = compute_style(
            &applicable,
            None,
            false,
            &ComputeContext {
                is_root: true,
                ..ctx()
            },
        );
        check(&parent);
        let child = compute_style(&applicable, Some(&parent), true, &ctx());
        check(&child);
    }
}

#[test]
fn fuzz_corpus_through_every_property() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/corpus/css_parser");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        eprintln!("no fuzz corpus at {}; skipping", dir.display());
        return;
    };
    let names: Vec<&'static str> = (0..LonghandId::count())
        .map(|i| LonghandId(i as u16).name())
        .collect();
    let mut files = 0;
    for e in entries.filter_map(Result::ok) {
        let Ok(bytes) = std::fs::read(e.path()) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let text: String = text.chars().take(20_000).collect();
        exercise(&text);
        // The whole input as the value of a rotating subset of properties.
        let mut block = String::new();
        for (k, n) in names.iter().enumerate() {
            if k % 7 == files % 7 {
                block.push_str(n);
                block.push(':');
                block.push_str(&text.replace(['{', '}', ';'], " "));
                block.push(';');
            }
        }
        exercise(&block);
        files += 1;
    }
    eprintln!("exercised {files} corpus files");
}

/// xorshift64*: deterministic token soup generation.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[(self.next() % items.len() as u64) as usize]
    }
}

#[test]
fn generated_token_soups() {
    const PIECES: &[&str] = &[
        "0",
        "1",
        "-1",
        "1e38",
        "-1e38",
        "0.5",
        "1px",
        "-2em",
        "50%",
        "3vw",
        "2rem",
        "1ex",
        "4ch",
        "1lh",
        "1cqw",
        "90deg",
        "1turn",
        "2s",
        "1x",
        "2fr",
        "auto",
        "none",
        "inherit",
        "initial",
        "revert",
        "red",
        "#fff",
        "#12345678",
        "currentcolor",
        "transparent",
        "calc(",
        "min(",
        "max(",
        "clamp(",
        "round(",
        "mod(",
        "abs(",
        "sign(",
        "sin(",
        "pow(",
        "var(",
        "--a",
        "--b",
        "env(",
        "rgb(",
        "hsl(",
        "lab(",
        "oklch(",
        "color(",
        "color-mix(",
        "light-dark(",
        "in",
        "srgb",
        "from",
        "r",
        "g",
        "b",
        "linear-gradient(",
        "radial-gradient(",
        "conic-gradient(",
        "image-set(",
        "url(x.png)",
        "repeat(",
        "minmax(",
        "fit-content(",
        "span",
        "/",
        ",",
        ")",
        "(",
        "[",
        "]",
        "+",
        "-",
        "*",
        "infinity",
        "NaN",
        "pi",
        "e",
        "solid",
        "dashed",
        "bold",
        "italic",
        "serif",
        "\"str\"",
        "center",
        "left",
        "top",
        "right",
        "bottom",
        "cover",
        "contain",
        "no-repeat",
        "inset",
        "flex",
        "grid",
        "block",
        "inline",
        "contents",
        "translate(",
        "rotate(",
        "scale(",
        "matrix(",
        "blur(",
        "drop-shadow(",
        "counter(",
        "attr(",
        "open-quote",
        "!important",
        "-webkit-box",
        "\\",
    ];
    let props = [
        "width",
        "margin",
        "padding",
        "border",
        "border-radius",
        "background",
        "background-position",
        "color",
        "font",
        "font-size",
        "line-height",
        "transform",
        "filter",
        "box-shadow",
        "text-shadow",
        "grid",
        "grid-template",
        "grid-area",
        "flex",
        "display",
        "content",
        "--x",
        "opacity",
        "z-index",
        "transition",
        "aspect-ratio",
        "letter-spacing",
        "inset",
        "outline",
        "list-style",
        "text-decoration",
        "place-items",
        "counter-reset",
        "quotes",
        "cursor",
        "clip",
        "mask",
        "font-family",
        "white-space",
        "gap",
    ];
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for round in 0..3000 {
        let mut css = String::new();
        for _ in 0..4 {
            let prop = rng.pick(&props);
            css.push_str(prop);
            css.push(':');
            let n = 1 + (rng.next() % 12) as usize;
            for _ in 0..n {
                css.push_str(rng.pick(PIECES));
                if !rng.next().is_multiple_of(3) {
                    css.push(' ');
                }
            }
            css.push(';');
        }
        if round % 10 == 0 {
            // Give var() something to substitute, including cycles.
            css.push_str("--a: var(--b) 1px; --b: var(--a); --c: calc(var(--d) * 2); --d: 3px;");
        }
        exercise(&css);
    }
}

#[test]
fn deep_and_wide_values() {
    let deep_var = format!("width: {}1px{}", "var(--z, ".repeat(200), ")".repeat(200));
    let deep_fn = format!(
        "color: {}red{}",
        "light-dark(".repeat(100),
        ", blue)".repeat(100)
    );
    let deep_mix = format!(
        "color: {}red{}",
        "color-mix(in srgb, ".repeat(40),
        ", blue)".repeat(40)
    );
    let chain: String = (0..2000)
        .map(|k| format!("--v{k}: var(--v{}, 1px);", k + 1))
        .collect();
    let wide_grid = format!("grid-template-columns: {}", "[a] 1px ".repeat(5000));
    let many_shadows = format!("box-shadow: {}", vec!["1px 1px red"; 3000].join(","));
    let long_list = format!("transition: {}", vec!["opacity 1s"; 3000].join(","));
    let big_counters = format!("counter-reset: {}", "c 99999999999 ".repeat(2000));
    for css in [
        deep_var,
        deep_fn,
        deep_mix,
        chain + "width: var(--v0)",
        wide_grid,
        many_shadows,
        long_list,
        big_counters,
    ] {
        let start = std::time::Instant::now();
        exercise(&css);
        assert!(
            start.elapsed().as_secs() < 20,
            "slow input: {}",
            &css[..80.min(css.len())]
        );
    }
}
