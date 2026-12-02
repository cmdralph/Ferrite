# Ferrite progress

**Current milestone:** 2 (Static CSS rendering), starting
**Last updated:** 2026-12-01

## Resume here

**Status (2026-12-01):** Milestone 2 is in progress. At the owner's request,
work pauses in a fully saved state once Milestone 2 is merged, verified and
committed. On resuming, continue with Milestone 3.

Milestone 2 in-flight state, while its workflow runs:
- `main` at `c925ac8b` holds every contract the agents build against.
- Each agent works in its own git worktree under `.claude/worktrees/` and
  commits to its own branch (`git worktree list`, `git branch`).
- Integration still to do: merge the branches into `main` (CSS syntax first,
  then cascade, properties and HTML rules; layout core, then inline and
  tables; then paint, engine, UI, reftests and compositor), resolve
  conflicts, run tests, clippy and fmt, check the live sites, update
  TESTING.md, PROGRESS.md and ARCHITECTURE.md, and commit.

## Milestone status

| # | Milestone | Status |
|---|---|---|
| 1 | Foundations | **done** (Windows: type-checked only) |
| 2 | Static CSS rendering | in progress |
| 3 | Full CSS 2.1 and modern layout | not started |
| 4 | JavaScript and DOM APIs | not started |
| 5 | Forms and interaction | not started |
| 6 | Browser features | not started |
| 7 | Customization | not started |
| 8 | Privacy and blocking | not started |
| 9 | Devtools and reader mode | not started |
| 10 | More web platform | not started |
| 11 | Performance and docs | not started |

## Milestone 1: done

Pass rates and fuzzing results: see TESTING.md.

- [x] Compared GPUI distributions and pinned upstream Zed v1.30.2 (`610ea4b8`). See ARCHITECTURE.md §1.
- [x] Cargo workspace (16 crates). Release profile: thin LTO, `codegen-units = 1`, strip.
- [x] GPUI hello-world window builds and runs on macOS. On macOS this needs `runtime_shaders` and `font-kit`.
- [x] `ferrite-gfx`: geometry, color, font/text traits, Ahem test font, `ferrite://compat` log.
- [x] `ferrite-dom`: arena DOM, atoms, mutation, traversal, dirty bits, element state, html5lib dump; iterative deep-tree operations.
- [x] `ferrite-html`: tokenizer (all 84 states, including processing instructions), tree builder (every insertion mode, 2025 `<select>` parsing), fragment parsing, encoding sniffing and `parse_document_bytes`, serializer. html5lib: tokenizer 7042/7042, tree 1967/1973, encoding 75/75 + 82/82. Hostile-input bounds (clone budget, depth limit, capped error lists, linear attribute merging).
- [x] `ferrite-net`: HTTPS over HTTP/1.1 and HTTP/2 (ALPN), own connection pool, redirects (Fetch §4.4), gzip/deflate/br, cookies, HTTP cache, `data:`/`file:`/`ferrite:`, interception hook. Reviewed as a malicious server; site-partitioned pools and TLS sessions; `Request::local_access` gate; Windows-safe `file:` paths.
- [x] Software compositor (tiny-skia) → PNG, with golden-image tests.
- [x] GPUI backend (`DisplayListElement`, `GpuiTextSystem` shared with engine threads), placeholder chrome, `--screenshot`, `--compare-backends` (automated in `cargo test`).
- [x] Fuzzing: 7 cargo-fuzz targets, every finding fixed and kept as a regression.
- [~] Windows: every crate type-checks for x86_64 and aarch64 MSVC (`docs/BUILDING-WINDOWS.md`). **Build, link and run are unverified** (no Windows machine; release builds must be made on Windows).
- [x] Milestone 2 contracts: CSS syntax/properties/stylist API, layout API and fragment tree, paint builder entry, engine messages and tab API; curated WPT subset vendored.

## Milestone 2: plan

Parallel agents against the committed contracts:
- CSS syntax, selectors and cascade
- CSS properties and values
- HTML rendering rules (UA sheet, presentational hints, quirks)
- layout core, then inline layout and tables/lists in parallel
- paint builder
- engine (page, navigation, loading)
- UI (address bar, tabs, input)
- reftest harness and WPT runner
- compositor polish

Integration and live-site verification follow.

## Known issues and constraints

- **Windows is unverified beyond type-checking.** The development host is
  macOS arm64. GPUI (at this pin) compiles HLSL only when the build machine
  is Windows, so release builds must be made on Windows, and a debug build
  only renders on the machine that built it. A Windows machine or CI runner
  is needed to build, link, test and run.
- `ferrite.exe` is a console-subsystem program (a console window opens when
  started from Explorer). Switching to the windows subsystem needs
  `AttachConsole` for the CLI modes; planned for Milestone 6.
- Windows-convention shortcuts (F5, Alt+D/F6, Ctrl+F4, Ctrl+Tab, mouse
  back/forward buttons) and a safer Ctrl+Q are planned for Milestone 2's UI
  work.
- GPUI backend: light text is dilated by GPUI on macOS but not by the
  software path; fractional edges are pixel-snapped; `image-rendering:
  pixelated` is drawn smooth; per-side borders go through the fallback path.
- `http://github.com` (port 80) is unreachable from the development network.
- Not yet implemented in `ferrite-net`: HSTS, certificate revocation and CT,
  Private Network Access, DNS-cache partitioning.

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

Fuzzing only (separate `fuzz/` workspace, nightly): `libfuzzer-sys` **0.4.13**,
cargo-fuzz 0.13.2.
