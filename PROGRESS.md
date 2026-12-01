# Ferrite progress

**Current milestone:** 1 (Foundations), in progress
**Last updated:** 2026-12-01

## Milestone status

| # | Milestone | Status |
|---|---|---|
| 1 | Foundations | in progress |
| 2 | Static CSS rendering | not started |
| 3 | Full CSS 2.1 and modern layout | not started |
| 4 | JavaScript and DOM APIs | not started |
| 5 | Forms and interaction | not started |
| 6 | Browser features | not started |
| 7 | Customization | not started |
| 8 | Privacy and blocking | not started |
| 9 | Devtools and reader mode | not started |
| 10 | More web platform | not started |
| 11 | Performance and docs | not started |

## Milestone 1: done so far

- [x] Compared GPUI distributions and pinned upstream Zed v1.30.2 (`610ea4b8`). See ARCHITECTURE.md §1.
- [x] Cargo workspace (16 crates). Release profile: thin LTO, `codegen-units = 1`, strip.
- [x] GPUI hello-world window builds and runs on macOS. On macOS this needs `runtime_shaders` and `font-kit`.
- [x] `ferrite-gfx`: geometry, color, font/text traits, Ahem test font.
- [x] `ferrite-paint`: display-list vocabulary with validation and diffing.
- [x] `ferrite-dom`: arena DOM, atoms, mutation, traversal, dirty bits, html5lib dump.
- [x] `ferrite-compositor`: `Compositor` trait, `FallbackRasterizer`, `Driver` (culling, fallback decisions, layer cache).
- [x] Vendored html5lib tokenizer tests (6,824) and tree-construction tests (1,870, from WPT).
- [ ] HTML tokenizer and tree builder, with html5lib pass rates
- [ ] `ferrite-net`: HTTPS fetch (HTTP/1.1 + HTTP/2), redirects, compression, data:/file:
- [ ] Software compositor → PNG
- [ ] GPUI display-list element (rects + text) and placeholder chrome
- [ ] Windows verification

## Next

Milestone 1 implementation, running as a parallel workflow:
- tokenizer
- tree builder
- net
- software compositor
- GPUI backend and app shell

## Known issues and constraints

- The development host is macOS (arm64), so Windows is verified with
  `cargo check --target x86_64-pc-windows-msvc` only. Running on Windows
  must be confirmed on a Windows machine.
- GPUI Windows release builds need `fxc.exe` from the Windows SDK.

## Pinned versions

Toolchain: Rust **1.99.1** (`rust-toolchain.toml`).

| Crate | Version | Purpose |
|---|---|---|
| gpui, gpui_platform | git zed-industries/zed @ `610ea4b8de1c6e887f03563f067278002f41256e` (v1.30.2) | UI / windowing / GPU / text |
| tiny-skia | 0.12.0 | software rasterizer |
| unicode-bidi / unicode-linebreak / unicode-segmentation | 0.3.18 / 0.1.5 / 1.13.3 | text helpers |
| hyper / hyper-util / http / http-body-util / bytes | 1.13.0 / 0.1.21 / 1.6.0 / 0.1.5 / 1.12.2 | HTTP |
| h2 | 0.4.21 | HTTP/2 |
| rustls / tokio-rustls / webpki-roots | 0.23.46 / 0.26.6 / 1.0.12 | TLS (ring provider) |
| tokio | 1.54.1 | async runtime |
| url / encoding_rs | 2.5.9 / 0.8.44 | URL, Encoding |
| flate2 / brotli | 1.1.11 / 9.1.3 | decompression |
| image | 0.25.10 | PNG/JPEG/GIF/WebP decoding |
| boa_engine / boa_gc | 0.22.0 | JavaScript (behind `ScriptEngine`) |
| serde / serde_json / toml | 1.0.229 / 1.0.154 / 1.2.3 | serialization (serde_json for tests and devtools) |
| notify / rusqlite (bundled) / directories | 9.0.0 / 0.43.0 / 6.0.0 | config, storage |
| tracing / tracing-subscriber | 0.1.44 / 0.3.23 | logging |
| anyhow / thiserror / smallvec / bumpalo / rayon / futures | 1.0.105 / 2.0.21 / 1.16.6 / 3.20.4 / 1.12.0 / 0.3.34 | utilities |
| adblock | 0.13.6 (no `css-validation`, so no cssparser) | ad blocking |

The glue crates `http`, `http-body-util`, `bytes`, `tokio-rustls` and
`futures` are part of the hyper/rustls/GPUI ecosystems already in the graph.
