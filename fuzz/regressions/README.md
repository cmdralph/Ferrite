# Fuzz regressions

Reproducers of fuzzer findings, one file per finding, stored as raw harness
input bytes:

- `<target>/<name>`: crashes and invariant failures. `cargo test
  --manifest-path fuzz/Cargo.toml --release` replays them in strict mode
  (see `../src/known.rs`), so each one fails while its bug is open.
- `<target>/slow/<name>`: hangs and super-linear blow-ups. They are replayed
  the same way and must also finish within the 5 s budget (60 s unoptimized) of
  `../tests/regressions.rs` (sized so the buggy behaviour takes far longer
  and the fixed one far less).

`KNOWN_FAILING` lists the reproducers of reported, unfixed bugs. They only
run with `cargo test --manifest-path fuzz/Cargo.toml --release -- --ignored`,
which fails until every listed bug is fixed.

To reproduce one under libFuzzer instead:

```sh
FERRITE_FUZZ_STRICT=1 RUST_BACKTRACE=1 \
  cargo +nightly fuzz run -s none -a <target> fuzz/regressions/<target>/<name>
```

(`FERRITE_FUZZ_STRICT=1` re-enables checks that are guarded as known bugs.)
When a bug is fixed, remove its line from `KNOWN_FAILING`, its id from
`known::KNOWN` and the `known::tolerated(...)` guard in the harness, and keep
the reproducer here as a regression test.

The harness input layouts are documented on each harness function in
`../src/*.rs`. `cargo run --release --manifest-path fuzz/Cargo.toml --example
scene -- <file>` prints and times a `compositor_display_list` input;
`--example parse_time` measures how parse time grows with input size.

## Findings

Line numbers are as of 2026-12-01 (before the fixes) for the Milestone 1–2
findings and 2026-12-06 for the Milestone 3 ones. `KNOWN_FAILING` is empty.

| Reproducer | Status | Owner | Finding |
|---|---|---|---|
| `html_tree_builder/slow/quadratic-body-attribute-merge` | fixed (attribute-name index in the tree builder; linear `add_attrs_if_missing`), high | ferrite-dom / ferrite-html | Quadratic time in `ElementData::add_attrs_if_missing` (`crates/ferrite-dom/src/node.rs:278`), called for every `<html>` and `<body>` start tag in "in body" (`crates/ferrite-html/src/tree_builder/rules_body.rs:74` and `:88`, HTML §13.2.6.4.7). Each call re-hashes *all* existing attributes into a fresh `HashSet` (or scans them pairwise), so N tags that each add one new attribute cost O(N²). Measured with `--example parse_time` (one `parse_document`, uninstrumented release): `<body a{i}>` × 5,000 (59 KB) 0.48 s, × 10,000 2.5 s, × 20,000 (249 KB) 7.9 s; `<html a{i}>` × 20,000 6.1 s. A 1 MB page stalls the engine thread for minutes. The reproducer is 20,000 `<body a{i}>` tags (harness prefix `02 00 01 ff ff ff ff`), about 17 s in the harness. Possible fixes: keep a name index on the element once it crosses the pairwise threshold, or cap the number of attributes merged into `html`/`body`. |
| `compositor_display_list/driver-nonfinite-viewport` | fixed (driver returns early for a non-finite/empty viewport; `Rect::intersection` rejects non-finite rects), medium | ferrite-compositor (+ ferrite-gfx) | The `Driver` culls against the raw `FrameParams::viewport` (`crates/ferrite-compositor/src/driver.rs:318-321`, plus the fallback bounds in `draw_fallback`). `Rect::intersection` (`crates/ferrite-gfx/src/geometry.rs:160`) uses `f32::max`/`min`, which ignore NaN, so a viewport with a NaN or infinite component intersects everything. The software backend maps such a viewport to `Rect::ZERO` (`FrameSetup::for_params`), so nothing is visible, yet the driver draws every item and rasterizes fallback layers up to `MAX_LAYER_EDGE`. Minimized input (17 bytes): `e4 01 00 00 00 00 00 00 01 74 10 ff ff ff ff ff ff`, which is a NaN-x 64×64 viewport and a no-capability backend; a transparent rect at (127,127) is still counted as drawn instead of culled. Fix: sanitize the viewport once in `composite_items` (non-finite → empty → cull everything), and consider making `Rect::intersection` return `None` for non-finite inputs. |
| `compositor_display_list/driver-nonfinite-viewport-slow` | fixed (same bug) | ferrite-compositor | The original slow unit (11 s under libFuzzer). With the NaN viewport the capability-limited path rasterizes 5 fallback layers (54 MB cached, 0.9 s uninstrumented) for a 1×1 output. A finite 64×64 viewport takes 26 µs. |
| `compositor_display_list/slow/nonfinite-viewport-nested-blur-timeout` | fixed (same bug); perf note open | ferrite-compositor | A libFuzzer timeout (>14 s instrumented). With the NaN viewport nothing is culled, and `software::render` spends 0.6–5 s (uninstrumented, varies with machine load) in `SoftwareCompositor::pop_group_impl` → `blur::blur_plane` and in `draw_box_shadow` → `blur_plane`, all for a 1×1 surface. Perf note: even at sane viewports the same list (nested stacking contexts with blur/drop-shadow filters and blurred box shadows) takes 133 ms at 64×64 @1x and 528 ms at 128×128 @2x, so group blur cost looks bounded by blur margins rather than by the visible area. |
| `compositor_display_list/slow/tiny-frame-scale-fallback` | fixed (driver clamps the scale to [1/64, 64]) | ferrite-compositor | `FrameParams::scale = 1e-9` with a large rotated/skewed stacking context on a GPUI-like backend: the fallback layer path takes about 0.3 s (uninstrumented) to produce a 1×1 layer, against 67 µs at scale 1 for the same viewport. The driver passes any finite positive scale through, and `SoftwareRasterizer` "honours small scales". The software backend clamps the scale to [1/64, 64] (`sanitize_scale`), and the driver could do the same. Kept as a guard. |
| `compositor_display_list/slow/drop-shadow-offset-group-extent` | passes the budget, perf note | ferrite-compositor | A libFuzzer timeout (10 s instrumented) with a *finite* 65×65 @3x viewport: about 0.25 s `software::render` plus 0.3 s for the first fallback frame, uninstrumented. A stacking context with two `drop-shadow` filters (offsets ≈220 px, blur 20–31 px) gets a group layer of `clip.inflate(Σ(3·blur + |offset|) · scale)` (`SoftwareCompositor::push_group_impl`, `crates/ferrite-compositor/src/software/compositor.rs:870-873`), about 3800² px for a 195² px output, and then blurs it several times (`apply_filters` → `blur_rgba`/`blur_a8`). The reach a drop shadow needs is the clip shifted by −offset and inflated by 3σ, not the clip inflated by \|offset\| + 3σ in every direction. Kept as a guard. |
| `html_encoding/stream-decoder-reuse` | fixed (`finished` flag; later calls return ""), low | ferrite-html | `encoding::StreamDecoder::decode_chunk` panics if it is called again after a call with `last = true`: `encoding_rs` asserts "Must not use a decoder that has finished." in `Decoder::max_utf8_buffer_length` (encoding_rs 0.8.44 `src/lib.rs:3882`), reached from `crates/ferrite-html/src/encoding.rs:118`. This is API misuse, but a stray extra "done" call in the network → parser glue would abort the engine thread. Input: `00 01 61 62 63 64` (no transport label, chunk size 1, bytes `abcd`). Fix: track a `finished` flag and return an empty string (or reset the decoder). |
| `net_url/psl-single-label-exception` | fixed (exception rules leave at least one label), low | ferrite-net | `PublicSuffixList::lookup` (`crates/ferrite-net/src/psl.rs:149` and `:174-177`): a single-label exception rule (`!b`) leaves `suffix_labels = 0`. `starts.get(label_count)` is then `None` and falls back to offset 0, so for `x.b` the public suffix is the whole name `x.b` while the registrable domain is `b`, which is shorter than its own public suffix. Only reachable with a custom list (`PublicSuffixList::parse`); the vendored list has no such rule. Input: `00 01 21 62` (`!b` as a custom list). Fix: ignore exception rules with fewer than two labels at parse time, or clamp `suffix_labels` to at least 1. |
| `net_data_url/fragment-opaque-path-trailing-space` | fixed (harness) | fuzz | Not an engine bug. The harness asserted that dropping a `data:` URL's fragment never changes the result, but `Url::set_fragment(None)` strips trailing spaces from an opaque path (URL Standard "potentially strip trailing spaces from an opaque path"), so `data:,h=b #g` and `data:,h=b` legitimately differ. ferrite-net's `process_data_url` follows Fetch §6 exactly. The harness now compares against a different fragment, and the reproducer is kept as a harness regression. |
| `css_parser/ident-dashdash-then-greater` | fixed, low | ferrite-css | `Ident("--")` followed by `Delim('>')` serialized as `-->`, which reads back as a CDC token (the CSS Syntax §9 comment-insertion table misses this pair); fixed in `syntax.rs`. |
| `layout_flex_grid/slow/huge-blur-shadows-full-res-mask` | fixed (large-σ shadows are rasterized and blurred at reduced resolution, upsampled over the visible part only: `software::shadow::low_res_coverage`), high | ferrite-compositor | A libFuzzer timeout (15 s) on the first layout campaign. The 257-byte input generates 1,272 copies of `<i style="box-shadow: 50vw 0vw 200em red; …">` (a 2,000 px blur). The software backend caps σ at `MAX_SHADOW_SIGMA` (400 device px) but blurred a full-resolution A8 mask covering the visible part of the shadow plus 3σ on every side (`crates/ferrite-compositor/src/software/shadow.rs:97-111`): 2,656 × 2,592 px for the harness's 256×192 viewport, about 65 ms per shadow, so 86 s for the page (uninstrumented release). Fixed: above σ = 32 the shape is filled into a 1/k-resolution mask (k = ⌊σ/6⌋, ≤ 64), blurred with σ′² ≈ σ²/k² − ¼ and sampled bilinearly at the visible pixels (as the filters' `blur_large` already did); within 8/255 of the full-resolution result (`low_resolution_blur_matches_the_full_resolution_one`). The input now takes 0.26 s. |
| `compositor_display_list/slow/huge-blur-shadow-full-res-mask` | fixed (same fix), high | ferrite-compositor | A timeout (and a slow unit one byte away) in the compositor campaign: a scene with a `blur_radius: 1e30` box shadow at scale 2 among ten others. `software::render` took 65–112 ms per frame uninstrumented (several frames per input, so >10 s under instrumentation on a loaded machine), all in `blur::blur_plane`; now about 5 ms. |
