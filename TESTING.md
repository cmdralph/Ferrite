# Ferrite test results

Pass rates per suite, updated after every milestone. A number here may only
go down with an explanation in the same commit: suites with a floor
(`PASS_FLOOR`, reftest baselines) fail `cargo test` on a silent regression.

**Last updated:** 2026-12-01 (end of Milestone 1)
**Host:** macOS arm64, Rust 1.99.1. Windows is type-checked only (see
`docs/BUILDING-WINDOWS.md`).

## Conformance suites

| Suite | Source | Result | Enforced by |
|---|---|---|---|
| html5lib tokenizer: tokens, error codes and positions | html5lib-tests `c5495c5` | **7042 / 7042** (100%) | `crates/ferrite-html/tests/html5lib_tokenizer.rs` |
| html5lib tokenizer, chunked streaming | same | 7042 / 7042 | same |
| html5lib tree construction | WPT `b6236071` `html/syntax/parsing/resources/*.dat` | **1967 / 1973** (99.7%) | `html5lib_tree.rs`, `PASS_FLOOR = 1967` |
| html5lib encoding: prescan | html5lib-tests | **75 / 75** | `encoding_sniffing.rs` |
| html5lib encoding: parser-level, also via `parse_document_bytes` | html5lib-tests | **82 / 82** | `encoding_sniffing.rs` |
| html5lib serializer | html5lib-tests | all pass | `serialize.rs` |
| WPT `fetch/data-urls` | WPT | **72 / 72** | `crates/ferrite-net/tests/wpt_data_urls.rs` |
| WPT forgiving-base64 | WPT | **80 / 80** | same |
| WPT MIME type parsing | WPT | **74 / 74** | same |
| Public Suffix List test vectors | publicsuffix/list `tests/test_psl.txt` | all pass | `psl.rs` unit test |

The six failing tree-construction tests need a script-enabled
`document.write` / `<script>` execution model (Milestone 4).

Reftests (WPT `css/CSS2`, `css-flexbox`, `css-grid`, about 9,100 tests in
the vendored subset) start in Milestone 2.

## Robustness

| Check | Result |
|---|---|
| HTML hostile-input families (85 pathological patterns at n and 4n, about 10 MB each) | all scale linearly; every family under 2 s at 10 MB in release (`hostile_input.rs`; the 10 MB absolute-time test is `#[ignore]`) |
| HTML amplification (formatting reconstruction, adoption agency, `selectedcontent` clones) | bounded by the clone budget |
| Network: malicious server (decompression bombs, smuggling, slowloris, header floods, 1xx floods, framing errors) | 33 / 33 (`crates/ferrite-net/tests/adversarial.rs`) |
| Network: TLS (h2 via ALPN, TLS 1.2-only servers, wrong name, untrusted CA, plain text on https, SNI for IP hosts) | 9 / 9 (`tls.rs`, local CA fixtures) |
| Compositor robustness (hostile f32 values, unbalanced push/pop, missing images) | all pass (`crates/ferrite-compositor/tests/robustness.rs`) |

## Fuzzing

cargo-fuzz 0.13.2 on nightly 1.102.0 (2026-11-30), `-timeout=10 -rss_limit_mb=2048`.
Each target ran for at least 5 minutes, most several times:

| Target | Approx. executions | Findings |
|---|---|---|
| `html_tokenizer` | 3.0 M | none |
| `html_tree_builder` | 1.2 M | quadratic `<html>`/`<body>` attribute merge (fixed) |
| `html_encoding` | 1.3 M | `StreamDecoder` panics after the last chunk (fixed) |
| `net_data_url` | 350 K | harness bug only |
| `net_url` | 1.25 M | PSL single-label exception inconsistency (fixed) |
| `net_cookies` | 250 K | none |
| `compositor_display_list` | 35 K | driver ignored non-finite viewports (fixed); tiny scale slow (fixed: clamped) |

All reproducers live in `fuzz/regressions/` and are replayed on stable Rust
by `cargo test --release --manifest-path fuzz/Cargo.toml` together with the
645 seed inputs; `KNOWN_FAILING` is empty. Open performance note: group
layers for large-offset `drop-shadow` filters are oversized (bounded, kept as
a slow-input guard).

## Backend comparison (GPUI vs software)

`ferrite --compare-backends DIR` on the extended demo page, macOS, scale
factor 2 (`crates/ferrite/tests/compare_backends.rs` runs it under
`cargo test` at 800×600):

| Metric | 1024×768 window | Limit |
|---|---|---|
| Max channel delta | 95 | n/a |
| Pixels differing by > 2 | 0.563% | n/a |
| Pixels differing by > 8 | 0.421% | 1.5% |
| Pixels differing by > 32 | 0.054% | 0.25% |
| Worst non-text region, > 32 | 0.26% | 2% |
| Worst text region, > 32 | 11.35% | 25% |
| Software fallback layers drawn through GPUI | max delta 1 | n/a |

About 94% of the remaining large differences come from GPUI dilating
light-coloured glyphs on macOS, which the software glyph path does not do
yet. The rest is GPUI snapping fractional edges to device pixels.
Thresholds are measured only on macOS at scale 2.

## Unit and integration tests

`cargo test --workspace`: **483 passed, 0 failed, 16 ignored** (the ignored
tests need the network, a quiet machine, or a local benchmark page).
`cargo clippy --workspace --all-targets -- -D warnings` and
`cargo fmt --all -- --check` are clean.

## Live sites (network layer only in Milestone 1)

Release-mode `ferrite-net` fetches, all HTTP 200: en.wikipedia.org (h2,
261 KB), news.ycombinator.com (HTTP/1.1, 32.5 KB), docs.rs (h2), github.com
(h2, 538 KB), lobste.rs (h2), theguardian.com (h2, 1.43 MB), bbc.com/news
(h2, 375 KB). `http://github.com` (port 80) could not be reached from the
test network; `curl` fails the same way. Rendering these sites starts in
Milestone 2.

## Release build

`cargo build --release -p ferrite` (thin LTO, `codegen-units = 1`, strip):
2 min 10 s from a warm dependency cache on macOS arm64 (10 cores), an
8.3 MB binary. `ferrite --screenshot` renders the demo page headlessly.
