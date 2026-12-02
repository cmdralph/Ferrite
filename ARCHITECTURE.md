# Ferrite architecture

Ferrite is a desktop web browser with its own engine, written in Rust. The UI
and platform layer is GPUI (Zed's GPU UI framework). Everything that touches
web content is ours: HTML parsing, the DOM, CSS, layout, painting, the
script bindings, and the display list. Infrastructure crates are pinned
exactly (see `PROGRESS.md` § Pinned versions).

Rules that shape every crate:

- **No browser engine dependencies.** No Chromium, CEF, WebKit, Gecko, Servo,
  system webview, Servo component crates (`html5ever`, `cssparser`,
  `selectors`, `stylo`, `webrender`), or third-party page-layout engines.
  GPUI uses taffy for its own chrome layout, never for page content.
- **Engine code never touches GPUI types.** This is enforced by the crate
  graph: no engine crate depends on `gpui`.
- **The web is hostile.** Malformed input degrades gracefully and never
  panics. No `unwrap`/`expect` outside tests. Recursion and allocation are
  bounded, and unsupported features are logged to `ferrite://compat`.

---

## 1. GPUI distribution (decision record)

| Option | Status (2026-12-01) | Verdict |
|---|---|---|
| crates.io `gpui` 0.2.2 | Published Oct 2025. Single crate, from before the platform split. 14 months behind upstream. | Rejected: stale, and its API differs from today's. |
| crates.io `gpui-ce` 0.3.0 | Community fork. | Rejected: it is a separate package family, and its maintenance is uncertain. |
| **Upstream Zed, git, pinned** | `zed-industries/zed` at tag **v1.30.2** (stable), commit **`610ea4b8de1c6e887f03563f067278002f41256e`** (2026-11-25). Zed pins toolchain 1.98.1 for this tag. | **Chosen.** |

Why upstream:

- It is the API Zed itself ships: `gpui`, plus `gpui_platform` for platform
  selection, plus the `gpui_macos`, `gpui_windows` and `gpui_linux` crates.
- The Windows DirectX backend is maintained because Zed ships on Windows.
- A stable release tag is a known-good point.
- Exactly one GPUI package family is in the dependency graph:
  `gpui`/`gpui_*` from one git revision.

Consequences and caveats, all handled in the workspace:

- **Patches.** Patches in a git dependency's workspace are *not* applied to
  consumers, so we mirror Zed's `[patch.crates-io]` entries that affect
  GPUI's graph (`async-task`, `calloop`, `khronos-egl`) at the same
  revisions.
- **macOS shaders.** By default GPUI precompiles Metal shaders with
  `xcrun metal`, which needs full Xcode. Our `ferrite` crate enables
  `gpui_platform/runtime_shaders` by default (`macos-runtime-shaders`
  feature), so Command Line Tools are enough.
- **macOS text.** `gpui_platform/font-kit` must be enabled or GPUI renders no
  text on macOS.
- **Windows shaders.** At this pin GPUI's build script compiles HLSL with
  `fxc.exe` only when the *build machine* is Windows, and there is no
  `GPUI_SHADERS_BYTES` override, so release builds must be made on Windows.
  Debug builds compile the shaders at run time from the absolute
  `shaders.hlsl` path baked in at build time, so a debug `.exe` only renders
  on the machine that built it. From macOS/Linux, `cargo check --target
  x86_64-pc-windows-msvc` works with the stub recipe in
  `docs/BUILDING-WINDOWS.md`; nothing can be linked or run there.
- **Bumping GPUI.** Bump the pin deliberately: change the rev in one place
  (`[workspace.dependencies]`), re-sync the mirrored patches, and run the full
  test suite plus the GPUI-vs-software comparison.

## 2. Crates

```
ferrite (bin) ─┬─ ferrite-ui ──────────┬─ ferrite-compositor[gpui] ─┬─ ferrite-paint ── ferrite-gfx
               │   (GPUI chrome)       │                            └─ tiny-skia
               ├─ ferrite-engine ──────┼─ ferrite-script (boa) ─┐
               │   (Page/Tab, threads) ├─ ferrite-layout ───────┼─ ferrite-css ── ferrite-dom
               │                       ├─ ferrite-paint         │
               │                       ├─ ferrite-html ─────────┴─ ferrite-dom
               │                       └─ ferrite-net (hyper, rustls, tokio)
               ├─ ferrite-config · ferrite-store (SQLite) · ferrite-blocker (adblock)
               └─ gpui, gpui_platform
tests/ (ferrite-tests): reftest harness + WPT runner (software compositor only)
```

| Crate | Responsibility |
|---|---|
| `ferrite` | Binary (plus a small library target for its testable CLI pieces). Creates the GPUI platform, shares its text system with the engine, opens windows, and wires channels. CLI: `ferrite [URL...]` (one tab per URL), headless `--screenshot OUT.png [--url URL]` (via `HeadlessPage` and the software backend), and with feature `gpui-capture` `--capture` (offscreen window capture with frame stats) and `--compare-backends` (GPUI-vs-software diff). |
| `ferrite-gfx` | Shared vocabulary with no dependencies: geometry (`Rect`, `Transform2D`, `CornerRadii`), `Color`, the font interfaces (`TextMeasurer`, `GlyphRasterizer`, `FontId`, `GlyphId`), and the deterministic Ahem-style test font. Added so layout, paint and the compositors share types without depending on each other. |
| `ferrite-net` | HTTP/1.1 + HTTP/2 (hyper + h2, ALPN), TLS (rustls + webpki-roots), connection pooling, redirects (Fetch §4.4), decompression (gzip/deflate/br), cookies (RFC 6265bis, stored per registrable domain), HTTP cache (RFC 9111 subset, keyed by credentials mode), `data:`/`file:`/`ferrite:` schemes, and a request interception hook for the blocker. Connection pools and TLS session caches are partitioned by top-level site; only requests with `Request::local_access` (browser-initiated, or from `file:`/app documents) may load `file:`/`ferrite:`. It owns the shared tokio runtime. |
| `ferrite-html` | Tokenizer (§13.2.5) and tree builder (§13.2.6: every insertion mode, adoption agency, foster parenting, templates, foreign content), fragment parsing (§13.4), encoding sniffing (§13.2.3) and `parse_document_bytes` (meta-driven change-the-encoding restart, §13.2.3.4), and the serializer (§13.3). Hostile-input bounds: depth limit 512, a clone budget for formatting reconstruction / adoption agency / `selectedcontent` copies, capped error lists. |
| `ferrite-dom` | Arena DOM. `Document` owns `Vec<Node>`; links are `NodeId`s. Interned `Atom` names. Dirty bits (`NodeFlags`). Mutation and traversal. Events arrive in M4. |
| `ferrite-css` | Tokenizer and parser (CSS Syntax 3), selectors (Selectors 4, right-to-left matching, ancestor bloom filter), cascade (Cascade 5, including `@layer`), computed values, the UA stylesheet, media queries, custom properties, `calc()`, and style invalidation. |
| `ferrite-layout` | Box tree generation and formatting contexts: block, inline, float, positioned, flex, grid and table. Line breaking (UAX #14 via `unicode-linebreak` plus our CSS Text rules), bidi (UAX #9 via `unicode-bidi`), and replaced elements. Incremental relayout. Text goes through `TextMeasurer`. |
| `ferrite-paint` | Display-list vocabulary plus the builder: walks the fragment tree in CSS 2.1 Appendix E order, emitting stacking contexts, clips, scroll frames and items. |
| `ferrite-compositor` | The `Compositor` trait (primitive backend interface), the shared `Driver` (culling, native-vs-fallback decision, layer cache), the software backend (tiny-skia), and the GPUI backend (feature `gpui`: a custom `Element` plus the GPUI text adapter). |
| `ferrite-script` | `ScriptEngine` trait, the Boa backend, DOM/Web API bindings, and the event loop. |
| `ferrite-engine` | `Page`/`Tab`: document lifecycle, navigation, session history, frames, resource loading, scheduling, and the engine thread. |
| `ferrite-ui` | All chrome in GPUI. Every user operation is a GPUI action. |
| `ferrite-config`, `ferrite-store`, `ferrite-blocker` | TOML config with hot reload; SQLite storage (history, bookmarks, sessions, site settings, workspaces); EasyList/EasyPrivacy through Brave's `adblock`. |

## 3. Threading model and the message boundary

```
 ┌──────────── UI thread (GPUI owns it) ────────────┐      ┌──── engine thread, one per tab ────┐
 │ windows, chrome, input, compositor driver,       │ cmd  │ DOM · style · layout · paint · JS │
 │ GPUI backend, layer cache, scroll offsets        │─────▶│ event loop (tasks/microtasks/     │
 │                                                  │◀─────│ timers/rAF)                        │
 └──────────────────────────────────────────────────┘ evt  └──────────────┬────────────────────┘
        ▲ fallback-layer rasterization on GPUI background executor        │ fetch requests
        │                                                                 ▼
        │                                              ┌──── network: shared tokio runtime ──┐
        └──────────────────────────────────────────────│ hyper/h2, TLS, cookies, cache,      │
                                                       │ blocker hook                        │
                                                       └─────────────────────────────────────┘
```

- **UI → engine.** `EngineCommand`: navigate, reload, input events in CSS px,
  resize, scroll-settled, focus, find, devtools requests, rendering
  opportunities driven by GPUI frame callbacks.
- **Engine → UI.** `EngineEvent`: `Frame { display_list: Arc<DisplayList>,
  damage, epoch }`, title, URL, load progress, security state,
  history-state, cursor, a crash report, and devtools data.
- **Plain data.** Every message is serde-serializable. Fonts appear only as
  `FontId`s, and images travel in the display list's image table. Moving a
  tab into its own process later swaps the channel for IPC (and the image
  table for shared memory) with no engine rewrite.
- **The UI thread never blocks on an engine.** Engine→UI messages go over an
  async channel polled by a GPUI foreground task. UI→engine messages go over
  a channel that the engine's event loop waits on with a timeout until its
  next timer.
- **Crashes.** Each engine thread runs under `catch_unwind`. A panic becomes
  `EngineEvent::Crashed` and the UI shows a "tab crashed" page. Hangs are
  detected through heartbeat timeouts. Boa runtime limits bound runaway
  scripts. True preemption arrives with process isolation.
- **Text across threads.** The `ferrite` binary creates the GPUI platform
  itself (`gpui_platform::current_platform`). It takes
  `Platform::text_system()`, which is the same `Arc<dyn PlatformTextSystem>`
  that GPUI's `App` wraps and that is `Send + Sync`, wraps it in
  a single `GpuiTextSystem` (implementing both `TextMeasurer` and
  `GlyphRasterizer`), and hands it to engine threads as
  `Arc<dyn TextMeasurer>`. Engine code sees only our trait. The
  `FontId`/`GlyphId` values it produces are the ones the window paints with
  (`Window::paint_glyph`), so no translation table is needed.

## 3a. Coordinate conventions (UI ↔ engine)

Documented in `crates/ferrite-engine/src/messages.rs`:
- `EngineCommand::Resize` carries the viewport in window points (CSS px at
  100% zoom) plus the raw screen DPR; the engine applies `SetZoom` (layout
  viewport = viewport / zoom, effective DPR = DPR × zoom). The UI never
  divides by zoom itself for Resize.
- `InputEvent` positions are page coordinates: (window point − viewport
  origin) / zoom + root scroll.
- The UI scrolls the root itself (wheel, keyboard) and reports it with
  `ScrollTo`; the engine scrolls nested scroll containers and reports
  fragment navigations with `ScrolledTo`.

## 4. Data flow

```
bytes ─▶ ferrite-net (decompress) ─▶ encoding sniff (BOM → transport → <meta> prescan → default)
      ─▶ UTF-8 ─▶ input stream preprocessing (CRLF) ─▶ tokenizer ─▶ tree builder ─▶ DOM
      ─▶ style: match (bloom-filtered, right-to-left) → cascade (origin, layer, specificity, order)
                → computed values (per element, shared via Arc)
      ─▶ box tree (display types, anonymous boxes, ::before/::after)
      ─▶ layout: formatting contexts → fragment tree (positions, sizes, line boxes, glyph runs)
      ─▶ paint: stacking-context tree (Appendix E order) → DisplayList (flat push/pop items)
      ─▶ channel ─▶ UI thread ─▶ Driver ─▶ Compositor backend (GPUI | software) ─▶ screen / PNG
```

## 5. Display list and compositor

The display list (`ferrite-paint::display_list`) is flat, balanced and
serializable. It holds leaf items (rect, border, linear/radial/conic
gradient, box shadow, glyph run, image) and structural pairs
(clip, stacking context, scroll frame). Each item reports conservative
`paint_bounds`. `DisplayList::diff_bounds` computes item-level damage.

The `Compositor` trait is the primitive backend interface. A backend declares
`Capabilities`. The shared `Driver` walks the list and, for every leaf item
and structural range, either calls the backend natively or rasterizes the
range with the software backend (`FallbackRasterizer`) into a `RasterLayer`.
It then draws that layer with `draw_layer`. Layers are cached by content
hash plus scale, evicted after 120 idle frames or when over a 256 MB cap, so
unchanged fallback content is never re-rasterized. A future GPU backend
implements the same trait with every capability set.

### GPUI-native vs. software-fallback split

| Feature | GPUI backend | How |
|---|---|---|
| Solid rects, circular radii | native | `paint_quad` |
| Uniform solid border (one color, width and style) | native | `paint_quad` with border |
| Per-side widths/colors (solid) | native (`per_side_solid_borders`) | one color: a `paint_quad` with per-side edge widths (radii included); several colors with square corners: quads plus corner triangles; several colors with radii stay on fallback |
| Dashed/dotted/double/groove/ridge/inset/outset borders | fallback | software layer |
| 2-stop linear gradient | native | GPUI `linear_gradient` background |
| Multi-stop linear, radial, conic | fallback | software layer |
| Outer and inset box shadows with blur | native | `paint_drop_shadows`, `paint_inset_shadows` (spread by inflating bounds) |
| Glyph runs | native | `paint_glyph`; color glyphs via `paint_emoji` |
| Images | native | `paint_image` with `RenderImage` (BGRA), cached per `ImageKey`. Uploads get a one-texel clamp border and alpha-bled transparent texels (GPUI's atlas sampling neither clamps nor premultiplies). `image-rendering: pixelated` (`pixelated_images`): an integer nearest-neighbour upscale on upload, then GPUI's bilinear sampling (CSS Images 3 §5.2) |
| Rectangular clips, scroll frames | native | `with_content_mask` plus an offset |
| Rounded clips | fallback, except a rounded clip around a single filling image or fill, drawn as a rounded image/quad (`driver::fold_rounded_clip`) | software layer clipped by a mask |
| Fixed-position content (`StackingContext.fixed`) | native | `push_viewport_transform`: placed against the viewport, not moved by the root scroll |
| Translation, axis-aligned scale | native | offset and scale folded into geometry |
| Rotation, skew | fallback | layer rasterized in parent space |
| Group opacity, blend modes, filters | fallback | layer, unless the group is a single leaf (opacity folded into its color) |
| `<canvas>` | layer | canvas backing store is a tiny-skia pixmap drawn as an image |

The **software backend** (`tiny-skia`) implements everything. It is used
for fallback layers, for headless `--screenshot`, and for every reftest, so
tests are deterministic and GPU-independent. Text in software layers comes
from `GlyphRasterizer`: GPUI's rasterizer in the app, and the Ahem box font
in tests.

**Cross-backend check.** `Window::render_to_image()` (GPUI `test-support`
feature, behind our `gpui-capture` feature) renders the GPUI scene
offscreen. The `--compare-backends DIR` CLI mode renders the same display
list through both backends viewport by viewport and writes `gpui.png`,
`software.png`, `diff.png` and `stats.txt` (per-region attribution to the
topmost display item). `crates/ferrite/tests/compare_backends.rs` runs it
under `cargo test` with thresholds in `ferrite::backend_diff`
(see TESTING.md); it skips where there is no GUI session.

Parity rules: both backends snap axis-aligned fills, borders, image
destinations and rectangular clips to device pixels as GPUI does (rotated
and skewed content stays anti-aliased), and on macOS the software glyph path
applies GPUI's light-text dilation (`GlyphRasterRequest.dilation`,
`GlyphRasterizer::dilation_for_color`). `--compare-backends DIR --url URL
[--viewports N]` checks real pages the same way.

**Culling.** `Driver::composite_shared` indexes a list once (`ListIndex`:
per-range bounds) and skips whole structural ranges outside the viewport;
fallback layer bounds snap to a 256 px grid so small scrolls reuse cached
layers. A scroll container's content may be split into several
`PushScrollFrame` ranges with the same `ScrollId` (descendants painting in
different Appendix E phases); the same offset applies to all of them.

## 6. Incremental update strategy

Every layer keeps dirty state, so work is proportional to what changed:

1. **DOM.** Each node carries `NodeFlags`: `STYLE_DIRTY`,
   `DESCENDANT_STYLE_DIRTY`, `CHILDREN_DIRTY`, `LAYOUT_DIRTY`,
   `DESCENDANT_LAYOUT_DIRTY`, `PAINT_DIRTY` and `CONTENT_DIRTY`. Mutations
   set the bit on the node and the matching `DESCENDANT_*` marker up the
   ancestor chain, stopping early when an ancestor is already marked.
   `Document::generation` is a cheap "anything changed" counter.
2. **Style invalidation.** Stylesheets are compiled into invalidation maps
   keyed by id, class, attribute name and tag. An attribute, class or id
   change marks only the elements whose matching could change: self,
   descendants for descendant combinators, and siblings for `+`/`~`.
   Restyle walks only the `DESCENDANT_STYLE_DIRTY` paths. Computed styles
   are `Arc`-shared, and inherited-only changes short-circuit.
3. **Box tree.** Only subtrees under `CHILDREN_DIRTY` nodes, or nodes whose
   `display` changed, are rebuilt.
4. **Layout.** Each box caches its last input (containing-block size,
   available space) and output fragment. A clean box with identical input
   reuses its fragment. Dirtiness propagates to the nearest layout boundary
   (absolutely positioned, fixed-size, or a containing block whose size
   cannot change).
5. **Paint.** Display items are built per stacking context and reused when
   that context's subtree is clean. The new list is diffed against the
   previous one to produce damage rectangles sent with the frame.
6. **Compositor.** The damage rectangles invalidate cached fallback layers
   and scroll layers. Scrolling only changes the driver's scroll offsets;
   the display list and layers stay.

## 7. Text

- Layout calls `TextMeasurer::shape(text, font, size)` per bidi run and font
  run. Line breaking, `white-space` processing, bidi reordering, justification
  and inline layout are ours. GPUI does the shaping and font fallback
  (CoreText, DirectWrite, cosmic-text).
- `@font-face` fonts are installed from bytes with
  `TextMeasurer::register_font_data`, which maps to GPUI `add_fonts`
  (Milestone 10; WOFF2 decoding is ours).
- **Tests** use `ferrite_gfx::test_font::AhemFont`: 1em advance per
  character, 0.8em ascent, 0.2em descent, and box glyphs. This matches WPT's
  Ahem conventions, so layout tests are exact and portable.

## 8. Testing

- `ferrite-html`: html5lib tokenizer tests (`tests/data/html5lib-tests/tokenizer`)
  and tree-construction tests. Those now live in WPT
  `html/syntax/parsing/resources/*.dat` and are vendored into
  `tests/data/html5lib-tests/tree-construction`. They run under
  `cargo test` with scripting both on and off, and report a pass rate.
- **Reftests** (`tests/`): an HTML test and its reference are each rendered
  through the full pipeline into the software compositor with the Ahem font,
  then compared with a per-channel tolerance and a max-differing-pixels
  threshold.
- **WPT subset** (`tests/data/wpt`): css/CSS2, css-flexbox, css-grid, dom,
  html/syntax. Pass rates are tracked in `TESTING.md` and must never
  silently regress (the runner compares against a checked-in baseline).
- **Fuzzing** (`fuzz/`, its own workspace, nightly + cargo-fuzz): targets
  `html_tokenizer`, `html_tree_builder`, `html_encoding`, `net_data_url`,
  `net_url`, `net_cookies` and `compositor_display_list`, each checking
  invariants beyond "no panic" (chunked = whole parse, serialize round
  trips, driver only uses declared capabilities, ...). The CSS parser target
  arrives with the CSS parser in Milestone 2. `fuzz/tests/regressions.rs`
  replays the seed corpora and every reproducer on stable Rust.
- **Hostile input**: `crates/ferrite-html/tests/hostile_input.rs` times 85
  pathological markup families at n and 4n and asserts linear scaling and
  bounded amplification; `crates/ferrite-net/tests/adversarial.rs` and
  `tls.rs` run a scripted malicious server (decompression bombs, smuggling,
  slowloris, header floods, bad certificates, ...).

## 8a. Implementation map (Milestone 2)

Each crate's `lib.rs` documents its internal architecture in detail; this
is the overview.

- **ferrite-css.** `tokenizer` and `parser` implement CSS Syntax 3 (current
  Editor's Draft, including nesting; nesting depth capped at 256). `rules`
  builds the typed rule tree (`@media`, `@supports`, `@layer`, `@import`,
  `@font-face`, nesting). `selectors` parses Selectors 4, and `matching`
  matches right to left with an ancestor Bloom filter (`bloom`) and rule
  buckets by id, class and tag. `cascade` orders declarations by origin,
  importance, layer, specificity and order (Cascade 5).
  `properties::compute_style` performs value processing (`var()` with cycle
  detection, CSS-wide keywords including `revert` and `revert-layer`, and
  computed values), producing `Arc`-grouped `ComputedStyle`s whose unchanged
  groups stay pointer-equal. `html_rules` holds the HTML §15 UA and quirks
  sheets and the presentational hints. `Stylist::restyle` walks only dirty
  paths, shares styles between siblings, and marks `LAYOUT_DIRTY` or
  `PAINT_DIRTY` by comparing style groups. `invalidation` maps attribute,
  class, id, state and structural changes to the elements that must
  restyle.
- **ferrite-layout.** A persistent box tree (`box_tree`: an arena of boxes
  rebuilt only under dirty nodes) feeds `flow::Layouter`. The Layouter
  handles block formatting contexts with margin collapsing,
  `float::FloatContext`, absolute/fixed positioning, replaced elements,
  overflow and scroll containers. It delegates to `inline/` (white space,
  UAX #14 line breaking, UAX #9 bidi, shaping with an LRU cache,
  vertical-align, justification, `::first-line`/`::first-letter`), `table/`
  (CSS 2.1 §17 / Tables 3: anonymous objects, automatic and fixed layout,
  separated and collapsed borders), and `generated/` (counters, quotes,
  markers, `::before`/`::after`). Fragments are cached per box, keyed by
  their inputs. Flex and grid containers are laid out as blocks until
  Milestone 3 (reported to `ferrite://compat`).
- **ferrite-paint.** The builder walks the fragment tree in CSS 2.1
  Appendix E order and emits stacking contexts, clips, scroll frames,
  backgrounds (layers, gradients, tiling), borders, shadows, outlines, text
  with decorations, images and markers. Fixed-position boxes become
  top-level `StackingContext { fixed: true }`.
- **ferrite-engine.** Each tab is a thread running an event loop over one
  channel, which receives commands, network completions and off-thread
  (rayon) image decodes. A `Page` owns the document, Stylist, StyleMap,
  LayoutTree and images, and coalesces restyle → layout → paint into at
  most one `Frame` per tick. Panics are caught per command and turn into
  `Crashed` plus a fresh page. `HeadlessPage` is the synchronous variant
  used by reftests and `--screenshot`.
- **ferrite-ui.** Thin GPUI views over pure, unit-tested models
  (`line_editor`, `tab_model`, `engine_bridge`). Engine events arrive
  through a non-blocking channel, with frames coalesced per tab.
- **tests (ferrite-tests).** The WPT reftest runner (`wpt` binary) uses
  worker subprocesses (for timeout and crash isolation), fuzzy matching,
  baselines in `tests/baselines/`, and failure PNGs in `tests/output/`.
  `.xht` files are converted to HTML by the harness until an XML parser
  exists.

## 9. Planned seams

- **Out-of-process tabs.** The message boundary is already plain data;
  replace the channels with IPC.
- **GPU backend.** Implement `Compositor` with every capability set.
- **Custom JS engine.** Implement `ScriptEngine`. Bindings target our trait,
  never Boa directly.
- **Accessibility.** Boxes keep their `NodeId` and computed role inputs, so
  an AccessKit tree can be derived from the box tree.
