# Ferrite progress

**Current milestone:** 3 (Full CSS 2.1 and modern layout), not started; work is **paused** after Milestone 2
**Last updated:** 2026-12-02

## Resume here

**Status (2026-12-02):** Milestone 2 is done, merged, verified and committed
on `main`. At the owner's request, work paused here (weekly usage limit).
When the owner returns, start Milestone 3 directly. No re-planning or
confirmation is needed.

State of the repository:
- `main` holds everything; `git status` is clean. The Milestone 2 build and
  integration branches (`worktree-wf_3f8f3bfc-*`, `worktree-wf_38e4f881-*`)
  are fully merged. Their worktrees under `.claude/worktrees/` can be removed
  with `git worktree remove` (they hold only build output beyond the merged
  commits).
- Test status: TESTING.md (1185 workspace tests pass; WPT reftests 5890 /
  9127 with a baseline in `tests/baselines/wpt-reftests.txt`).

Milestone 3 plan (master prompt: "Full CSS 2.1 + flex/grid; Acid1, aim for
Acid2"):
1. Contracts first, then parallel worktree agents:
   - flexbox layout (CSS Flexbox 1);
   - grid layout (CSS Grid 2, incl. subgrid; the computed values already
     parse fully);
   - CSS 2.1 gaps from the WPT failures (`wpt run`, then triage by
     directory);
   - XHTML/XML parsing (1153 reftests are `.xht` parsed as HTML);
   - position: sticky;
   - the missing computed properties paint asked for (`clip`, `clip-path`,
     `border-image`, `background-clip: text`, text-underline-offset/position,
     the individual transform properties, `box-decoration-break`);
   - Acid1/Acid2 as reftests.
2. Integration round as in Milestone 2 (merge, fix, live sites, GUI
   verification), then update TESTING.md (raise the reftest baseline) and
   this file.

## Milestone status

| # | Milestone | Status |
|---|---|---|
| 1 | Foundations | **done** (Windows: type-checked only) |
| 2 | Static CSS rendering | **done** (Windows: type-checked only) |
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

## Milestone 2: done

"Wikipedia readable": met. Pass rates, live-site results and timings are
in TESTING.md.

- [x] **CSS** (ferrite-css):
  - CSS Syntax 3 tokenizer and parser with nesting (css-parsing-tests
    293/314, the rest allowlisted spec changes); stylesheet decoding.
  - Selectors 4 with a Bloom-filtered right-to-left matcher; Cascade 5
    (origins, layers, `revert`/`revert-layer`).
  - Media Queries 4/5, `@supports`, `@import`, `@layer`, `@font-face`
    parsing, nesting.
  - The property system: full Values 4 and calc, Color 4/5 (8054/8061),
    gradients, logical properties, vendor aliases, `var()`.
  - HTML §15 UA and quirks sheets with zero dropped declarations; every
    presentational hint; CLDR `quotes: auto`.
  - Incremental restyle with invalidation maps and style sharing.
- [x] **Layout** (ferrite-layout): box tree with anonymous boxes; block
  formatting with margin collapsing; floats; absolute/fixed positioning;
  replaced elements; overflow and scroll containers; inline layout (white
  space, UAX #14, UAX #9 bidi, vertical-align, justification,
  first-line/first-letter, text-overflow); tables (automatic/fixed,
  separated/collapsed borders); lists, counters, quotes, generated content;
  hit testing; incremental layout.
- [x] **Paint** (ferrite-paint): Appendix E order, backgrounds and
  gradients, borders, shadows, outlines, text decorations, images,
  markers, clips, scroll frames, transforms, filters, blend modes, fixed
  content.
- [x] **Engine** (ferrite-engine):
  - per-tab threads with panic recovery, navigation and URL fixup;
  - subresources (stylesheets, imports, srcset images, CSS images,
    favicons), image decoding off-thread;
  - hover, active and target states, cursors, link clicks, fragment
    navigation, session history with scroll restore;
  - error and internal pages (`ferrite://compat`, `ferrite://about`);
  - `HeadlessPage`.
- [x] **UI** (ferrite-ui):
  - tab strip; address bar (selection, IME, clipboard, undo);
    back/forward/reload/stop with platform and Windows-convention
    shortcuts; progress and security indicators; status bubble; zoom;
    crash overlay;
  - engine wiring with coalesced frames; `ferrite [URL...]`,
    `--screenshot --url`, `--capture`, `--compare-backends --url`;
  - automated GUI tests against real engine threads.
- [x] **Compositor**: native per-side borders, light-text dilation parity,
  fixed-position content, precise filter reach, pixelated images,
  `ListIndex` culling. Both backends snap axis-aligned edges; real pages
  pass the GPUI-vs-software comparison.
- [x] **Reftests**: the WPT runner (`wpt`, worker subprocesses, fuzzy
  matching, baselines). 5890/9127 overall; css/CSS2 85.5% of tests run.
- [x] **Fuzzing**: 10 targets (adds `css_parser`, `css_properties`,
  `css_cascade`); every finding fixed and kept as a regression.

## Known issues and constraints

- **Windows is unverified beyond type-checking.** The development host is
  macOS arm64. GPUI (at this pin) compiles HLSL only when the build machine
  is Windows, so release builds must be made on Windows, and a debug build
  only renders on the machine that built it. A Windows machine or CI runner
  is needed to build, link, test and run.
- `ferrite.exe` is a console-subsystem program (a console window opens when
  started from Explorer). Switching to the windows subsystem needs
  `AttachConsole` for the CLI modes; planned for Milestone 6.
- **Layout:**
  - Flex and grid containers are laid out as blocks (Milestone 3), so
    modern site headers and multi-column layouts stack.
  - `position: sticky` is laid out as relative.
  - Vertical writing modes are unsupported.
  - Floating `::first-letter` is laid out inline.
  - Thai/Lao/Khmer/Myanmar break only at spaces.
- **Images and fonts:** SVG images and inline `<svg>` (Milestone 10) and
  `@font-face` web fonts (Milestone 10) are unsupported, so icon fonts show
  as boxes.
- **Parsing:** XHTML (`.xht`, `application/xhtml+xml`) is parsed as HTML
  until an XML parser exists (Milestone 3).
- **Computed values missing for paint:** `clip`, `clip-path`,
  `border-image`, `background-clip: text`,
  `text-underline-offset/position`, the individual transform properties,
  `box-decoration-break` (parsed or reported, not rendered).
- **Scrolling and frames:**
  - A wheel over a nested scroll container can scroll both it and the page
    (no engine/UI arbitration yet).
  - Large new images are converted and uploaded on the UI thread (3–4 ms
    frame spikes on image-heavy pages).
- **Performance:** first-load text shaping through CoreText dominates the
  first layout of long pages (about 92 ms for the Falcon 9 list). A
  viewport change restyles every element with new `Arc`s; layout tolerates
  this by comparing values.
- **Network:** `http://github.com` (port 80) is unreachable from the
  development network. HSTS, certificate revocation and CT, Private Network
  Access, and DNS-cache partitioning are not implemented yet.
- Script-dependent reftests (545) and `reftest-wait` tests are NOTRUN until
  Milestone 4.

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
| image | 0.25.10 (features png, jpeg, gif, webp; ico in ferrite-engine, which also enables bmp) | image decoding |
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
