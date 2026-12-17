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
               │                       ├─ ferrite-xml ── ferrite-html (XHTML entity names), ferrite-dom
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
| `ferrite-xml` | XML 1.0 (Fifth Edition) and Namespaces 1.0 parser following HTML "Parsing XML documents": encoding detection (BOM, transport, Appendix F, declaration), namespaced names, the internal DTD subset (entities, attribute defaults and normalization, parameter entities, conditional sections), the XHTML named character references, and an iterative serializer. External entities are never loaded; expansion depth (64), an expansion budget (8 MiB + 8× input) and the DOM depth limit (512) bound hostile input. Builds a `ferrite-dom` `Document` with `DocumentKind::Xml`. |
| `ferrite-dom` | Arena DOM. `Document` owns `Vec<Node>`; links are `NodeId`s. Interned `Atom` names. Dirty bits (`NodeFlags`). Mutation and traversal, the spec-level DOM algorithms the bindings call, the mutation journal, and the event dispatch algorithm (generic over the callback type). |
| `ferrite-css` | Tokenizer and parser (CSS Syntax 3), selectors (Selectors 4, right-to-left matching, ancestor bloom filter), cascade (Cascade 5, including `@layer`), computed values, the UA stylesheet, media queries, custom properties, `calc()`, and style invalidation. |
| `ferrite-layout` | Box tree generation and formatting contexts: block, inline, float, positioned, flex, grid and table. Line breaking (UAX #14 via `unicode-linebreak` plus our CSS Text rules), bidi (UAX #9 via `unicode-bidi`), and replaced elements. Incremental relayout. Text goes through `TextMeasurer`. |
| `ferrite-paint` | Display-list vocabulary plus the builder: walks the fragment tree in CSS 2.1 Appendix E order, emitting stacking contexts, clips, scroll frames and items. |
| `ferrite-compositor` | The `Compositor` trait (primitive backend interface), the shared `Driver` (culling, native-vs-fallback decision, layer cache), the software backend (tiny-skia), and the GPUI backend (feature `gpui`: a custom `Element` plus the GPUI text adapter). |
| `ferrite-script` | The engine-neutral scripting contract (`ScriptEngine`, `Realm`, `Value`, WebIDL `InterfaceDef`s, platform objects with host data, microtasks, promises, limits) and the Boa backend behind it (our patched copies of Boa 0.22 and its regex engine `regress` in `vendor/`, see §6a). Nothing outside this crate names a Boa type. |
| `ferrite-engine` | `Page`/`Tab`: document lifecycle, navigation, session history, frames, resource loading, scheduling, and the engine thread. Its `script` module holds the per-document script runtime, script loading, the event loop and the DOM/Web API bindings, written against `ferrite-script`'s contract (see §6a). |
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
- **Plain data.** Messages hold no handles into the engine. Fonts appear only
  as `FontId`s, and images travel in the display list's image table. All
  of them cross a process boundary (§3b).
- **The UI thread never blocks on an engine.** Engine→UI messages go over an
  async channel polled by a GPUI foreground task. UI→engine messages go over
  a channel that the engine's event loop waits on with a timeout until its
  next timer.
- **Crashes.** Each engine thread runs under `catch_unwind`. A panic becomes
  `EngineEvent::Crashed` and the UI shows a "tab crashed" page. That covers
  panics only: a native stack overflow or a failed allocation aborts the
  process, so scripts are kept away from both (§6a, "Native stack"). A
  process per tab contains the rest, and can be ended (§3b).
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

## 3b. Tabs in their own processes

Built in Milestone 4 pass 5. The guards inside Boa (§6a) stop the crashes we
know of; the process boundary contains the ones we do not, and is the only way
to end a hung script or survive a page that fills the memory. Code:
`crates/ferrite-engine/src/process/`, `crates/ferrite-ipc`.

- **Unit.** One renderer process per tab, started from the same executable
  with a hidden first argument (`--renderer`). `HeadlessPage` (tests, WPT,
  `--screenshot`) stays in process. `ProcessTab` offers what a tab thread
  offers, so `ferrite-ui` works with either.
- **What stays in the browser process:** window and compositor, network with
  cookies, HTTP cache and CORS, storage, the compat log. The renderer holds
  DOM, style, layout, paint and script, and asks for everything else. The
  browser treats what it receives as hostile: `validate_untrusted` checks every
  display list, sizes are checked before allocating, and the policy
  (`process/policy.rs`) makes or corrects whatever the browser can know.
- **Transport.** Length-prefixed messages over the child's stdin and stdout in
  our own compact binary serde format (`ferrite-ipc`), with one reader and one
  writer thread per tab. What waits for a renderer is bounded in bytes, body
  data waits without holding a network thread, and a renderer that floods its
  pipe is slowed down. A frame replaces an older one that still waits.
- **Images** are sent once per `ImageKey` and dropped on a release message;
  the browser keeps the same `Arc` for as long as the key lives, so the
  compositor's caches hold. **Fonts:** the renderer has its own text system
  and announces each font before the first frame that uses it; the browser
  maps the ids.
- **Watchdog.** The browser pings the visible tab and tabs that were sent
  something; the engine thread answers from its event loop. Without an answer
  the UI offers to wait or to close the page, and closing kills the process. A
  process that ends becomes `EngineEvent::Crashed`. A memory limit per
  renderer is sampled from outside (`process/memory.rs`). A closed tab has a
  short grace period for `pagehide`, storage and keepalive fetches.
- **Drawing is bounded.** The window composites on the UI thread, so a frame's
  fallback layers have a budget (`ferrite-compositor/src/driver/budget.rs`),
  about one second of work against hostile lists; past it, ranges are drawn in
  a simpler form and the compat log says so. Rasterizing away from the UI
  thread would remove the need.
- **No operating system sandbox.** It needs `unsafe` platform calls, which the
  owner has not granted: a renderer taken over by native code has the user's
  rights.
- **What the browser decides, and what it cannot (pass 5).** The browser
  makes what it can know itself: it tells the UI of a commit when it accepts
  the renderer's `Commit` (URL, and the lock from the response head it saw;
  the renderer's own `Committed` is dropped), it makes the `storage` notices
  for the other tabs from the writes it executed, and it chooses the URL of
  `document.cookie` (the document's, moved by `pushState`). A document has an
  origin, and with it `localStorage`, cookies and `Origin`, only if the
  browser delivered a response head for its URL in a navigation of this tab;
  an error page has an opaque origin. A commit that nothing granted is
  shown as a *refused* document: no origin, no storage, no local access and
  the neutral lock, so that a race in an honest page costs it rights and never
  the tab. Local pages (`file:`, `data:`, `ferrite:`) open after a user
  command that leads there, or from a local page itself. A cross-origin `no-cors` request has the methods and headers that
  Fetch allows without a preflight, and a document's own navigation is a
  plain `GET` with no author headers. **The limit:** a tab keeps its process
  when it goes to another site, so a renderer that has been taken over can
  navigate to any `http(s)` URL, get that site's response head, and then show
  its own content there, with that site's `localStorage` and script-visible
  cookies; the browser never sees the document being built, only what crosses
  the pipe. The remedy is a new process for a cross-site navigation. Likewise
  the body of a `no-cors` response is opaque to the page but does reach the
  renderer process. See `crates/ferrite-engine/src/process/policy.rs`.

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
gradient, box shadow, glyph run, image) and structural pairs: clips
(`PushClip`, `PushClipPath`, `PushTextClip`, all closed by `PopClip`),
stacking contexts (with `isolate` and `fixed` flags), scroll frames and
sticky frames. Each item reports conservative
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
| Images | native | `paint_image` with `RenderImage` (BGRA), cached per `ImageKey`. New images are converted on the UI thread up to a budget of 128×128 texels per frame (`SYNC_TEXELS_PER_FRAME`); larger images, and any beyond the budget, are converted on GPUI's background executor (`ImageResources::with_async_uploads`) and appear when done (GPUI's own atlas upload stays on the UI thread). Uploads get a one-texel clamp border and alpha-bled transparent texels (GPUI's atlas sampling neither clamps nor premultiplies). `image-rendering: pixelated` (`pixelated_images`): an integer nearest-neighbour upscale on upload, then GPUI's bilinear sampling (CSS Images 3 §5.2) |
| Rectangular clips, scroll frames | native | `with_content_mask` plus an offset |
| Rounded clips | fallback, except a rounded clip around a single filling image or fill, drawn as a rounded image/quad (`driver::fold_rounded_clip`) | software layer clipped by a mask |
| Clip paths (`clip-path`, `PushClipPath`) | rectangle paths (`inset()` without `round`, rectangular `polygon()`) fold to ordinary clips and are native; rounded-rectangle paths (`circle()`, `ellipse()`, `inset(… round …)`) fold to rounded clips and follow the Rounded clips row (`driver/clip_path.rs`); other paths fall back (`Capabilities::path_clips` is false on GPUI) | software layer clipped to the anti-aliased path with its fill rule |
| Text clips (`background-clip: text`, `PushTextClip`) | fallback (`Capabilities::text_clips` is false on GPUI) | the software backend draws the glyphs into a coverage mask (64 MiB budget for nested clips) and clips to it |
| Sticky frames (`PushStickyFrame`) | native | the driver computes the offset (CSS Position 3 §3.4, `driver/sticky.rs`) from the scroller's current offset and translates the content; inside a fallback layer the frame is replaced by its current translation before rasterizing |
| `background-attachment: fixed` | native | paint emits a clip of the painting area around a pass-through `fixed` stacking context holding the tiles in viewport coordinates; inside fallback ranges the driver pins it with the root scroll offset |
| Fixed-position content (`StackingContext.fixed`) | native | `push_viewport_transform`: placed against the viewport, not moved by the root scroll |
| Translation, axis-aligned scale | native | offset and scale folded into geometry |
| Rotation, skew | fallback | layer rasterized in parent space |
| Group opacity, blend modes, filters | fallback | layer, unless the group is a single leaf (opacity folded into its color). A blended context's layer includes the backdrop of its enclosing isolated group (Compositing 1 §3.2, `driver/backdrop.rs`) when only translations, scroll and sticky offsets separate them |
| Isolation (`StackingContext.isolate`) | native when nothing inside blends | paint sets `isolate` only on contexts with a blending child; the software backend gives such a group its own layer, and GPUI rasterizes the whole isolated context as one layer |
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
   are `Arc`-shared, and inherited-only changes short-circuit. Each element
   records whether its style used a viewport unit, so a viewport change
   that flips no media query restyles only those elements and their
   inheriting descendants.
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

## 6a. Scripting (Milestone 4)

**Where things live.** `ferrite-script` is only the contract plus the Boa
backend, so replacing the JavaScript engine means writing one backend
module. The event loop, script loading and every DOM/Web API binding live
in `ferrite-engine/src/script/` next to the `Page`, because bindings need
the page synchronously (layout queries such as `offsetWidth`, resource
loading, style invalidation); putting them in `ferrite-script` would need a
host trait mirroring most of `Page`. Pure algorithms with no JavaScript in
them stay in their crates: DOM §4 mutation algorithms, name validation,
token lists and the event dispatch algorithm in `ferrite-dom`,
`querySelector` matching in `ferrite-css`, Web Storage in `ferrite-store`.

**One realm per document, on the tab thread.** A `Realm` is `!Send` and is
created when a document commits; it is dropped with the page. The
`ScriptEngine` factory is the only `Send + Sync` piece (it travels in
`EngineConfig`; `None` disables scripting, which is also what internal and
error pages use).

**Shared page.** Natives receive only the realm, so the page is shared
single-threaded state (`PageRef`, an `Rc<RefCell<Page>>`) reachable through
the realm's embedder data. Invariant: no page borrow is held across a call
into JavaScript; JavaScript is entered only from code holding none, and
natives use `try_borrow` and throw on failure, so a re-entrancy bug becomes
a script error, never a panic.

**DOM memory model (unchanged).** Nodes stay in the arena for the
document's lifetime. A node's JavaScript wrapper is created on first use,
cached by `NodeId` for identity (`el === el`, expando properties survive),
and lives as long as the realm. Node reclamation for long-lived pages that
churn through many nodes is a possible later change (free list plus
generation-tagged ids); it would not change the binding contract.

**Mutations drive incremental updates.** While a page is live its document
records a mutation journal (`ferrite_dom::mutation`): child-list,
attribute and character-data records, bounded with an overflow flag. The
page drains it before styling and after each parser chunk and script:
records become stylist invalidations (the same selective invalidation as
§6) and incremental resource discovery (inserted `<link>`/`<style>`/`<img>`
/`<script>` start loading, removed ones unbind, changed `src`/`href`
rebind).

**Mutation observers** (`ferrite_dom::document::observers`) are queued at
mutation time, next to the journal but independent of it: the journal
merges changes and may overflow, while DOM §4.3 wants one record per
change. Registrations, transient registrations and the per-observer queues
are plain data in the document. Any new mutation path must record through
`Document::record`, `record_attribute` or `record_character_data`. The
bindings ask for one microtask when a closure over the page leaves records
behind; a document without observers pays one emptiness check per mutation.

**Requests to the engine.** Bindings act on the page at once whenever
script could see the difference. What only the engine can do (tell the UI,
start a navigation, take over a scroll position) they record, and
`Engine::apply_script_requests` carries it out. It runs after every place
that runs script: scripts, tasks, timers, animation frames, input events
and image decode reactions. It applies scrolling first, then URL and
history changes (the UI is told once, however many calls ran), then the
last navigation asked for.

**Session history** is shared between the engine and the realm
(`HistoryHandle`), so `pushState`, `location.hash` and `history.state` are
right on the next line. Fragment navigations scroll through the CSSOM View
code at once. A script's navigations and traversals carry its document as
the initiator, so every check on content navigations applies to them.
Entries have a stable id that a reload or traversal carries while its
fetch runs; the new document inherits the entry's state, scroll position
and restoration mode only if that entry still exists and the response was
not redirected.

**What the address bar may show.** `Committed` announces a new document,
`DocumentUrlChanged` a new URL of the same one (the UI keeps scroll
position, title and icon). A pending URL is shown only for navigations
started from the browser's own UI; when a navigation ends without a
document, the document's own URL is sent again. While such a navigation is
in flight, script can replace it only within five seconds of a user
gesture on the page (HTML's transient activation), and starting one clears
that activation.

**Geometry.** Measuring members flush style and layout, then read one
index of boxes cached per layout, so a loop of reads costs one layout. The
engine's scroll position is the only authority for the root; a script's
scroll shows in the window's view at once and the engine takes it over
once, so a later user scroll is never fought. `scroll`, `scrollend` and
`resize` fire in "update the rendering" before the animation frame
callbacks, and ask for a frame only if something could listen.

**Script fetches.** The network layer applies the whole CORS protocol
(tainting per hop, preflight and its cache, credentials) and says how each
response is tainted (`ResponseHead::response_type`); the bindings hand
script only the filtered response, and refuse a cross-origin response that
claims to be `basic`. Loader events go through one inbox per fetch and one
networking task at a time, so many chunks cannot flood the event loop.

**Style from script.** `element.style` parses the style attribute lazily
and caches it by the attribute's text; every write that changes something
goes through `Document::set_attribute`, so invalidation, the journal and
observers see an ordinary attribute change. Serialization, shorthand
composition and resolved values are pure code in `ferrite_css::cssom`.
`getComputedStyle` updates style on every read, and layout only for
properties whose resolved value depends on it.

**Structured cloning** turns a value into a flat table of records that
refer to each other by index and hold no JavaScript handles, so it can
outlive its realm (`history.state` survives reloads) and neither direction
recurses. The serializer charges every record as it goes; the limits of
its callers (256 MiB for a clone, 16 MiB per history entry and 64 MiB for
the list) use that count. What kind of built-in an object is comes from the
contract (`Realm::builtin`), not from the engine's types.

**Web Storage** (`ferrite_engine::web_storage`) belongs to the browser:
all tabs share one `WebStorage` from `EngineConfig`, whose lock is never
held while script runs. A change is posted to the other tabs that show a
document of the same origin, and each fires `storage` from its own event
loop. What waits for a tab is bounded in bytes and count. `sessionStorage` belongs to the tab and survives navigations
and crash recovery. Until profiles arrive (Milestone 6) `localStorage`
lives in memory.

**Runaway scripts.** Boa's loop-iteration and value-stack limits throw
uncatchable errors. A hung script can stall only its own tab thread; the UI
never waits on it, and the watchdog can end it (§3b).

**Native stack.** A stack overflow aborts the whole process, so scripts must
never reach the end of the stack. Tab threads have 32 MiB
(`TAB_STACK_SIZE`). Scripts may use the first 16 (`Limits::native_stack`);
the rest is always free for what a script can start at any depth and nothing
interrupts there: parsing and compiling source, regular expressions, garbage
collection, layout. Three mechanisms keep it that way:
- The vendored Boa (`vendor/`, patched; `vendor/README.md` lists every
  change) compares the stack address with the limit on every call, property
  operation and direct `eval`, and throws the RangeError "Maximum call stack
  size exceeded", which scripts can catch as in other browsers.
- Recursion that passes no such check was turned into a loop, or is bounded
  by a number derived from the same limit: scopes around `eval`, regular
  expression alternatives, JSON nesting.
- A pre-scan (`ferrite-script/src/boa/nesting.rs`) rejects source text nested
  too deeply for Boa's parser and compiler, in proportion to the same limit.

Vectors whose length a script only writes down start small; strings end at
2^29 - 24 code units, BigInts at 10^9 bits, and a regular expression match
has a budget for backtracking. Beyond these the script gets a RangeError, so
a length that it only writes down cannot abort the process. The bounds are
high: one call that multiplies a string near the limit can still take several
GB before it throws. The string limit is checked
centrally, on every result of a native function, and before that in whatever
multiplies lengths. Boa has no heap limit: memory filled by many objects still ends
the process. A module loader must cap modules per realm before it loads the
first one, because linking recurses along the import graph.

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
  threshold. Ferrite's own suite (`tests/reftests/reftest.list`) also runs
  vendored WPT documents by path (`/css/...`) and with a `#fragment`, which
  navigates and scrolls before rendering; Acid1 and Acid2 run this way.
- **WPT subset** (`tests/data/wpt`): css/CSS2, css-flexbox, css-grid, dom,
  html/syntax, as reftests and as `testharness.js` tests. Pass rates are
  tracked in `TESTING.md` and must never silently regress (the runner
  compares against checked-in baselines; for `testharness.js` they list
  every subtest that does not pass). All tests run with scripting on and a
  virtual clock, in worker processes, so a crash or hang costs one test.
  Every document that ran script is laid out again from scratch, and the
  runner lists it as STALE if the pixels differ: the check for incremental
  style and layout.
- **Fuzzing** (`fuzz/`, its own workspace, nightly + cargo-fuzz): 12
  targets, `html_tokenizer`, `html_tree_builder`, `html_encoding`,
  `net_data_url`, `net_url`, `net_cookies`, `css_parser`,
  `css_properties`, `css_cascade`, `xml_parser`, `compositor_display_list`
  and `layout_flex_grid` (generated flex/grid/subgrid documents through
  style, layout, paint and raster), each checking invariants beyond "no
  panic" (chunked = whole parse, serialize round trips, finite geometry,
  balanced display lists, driver only uses declared capabilities, a time
  limit per input, ...). `fuzz/tests/regressions.rs` replays the seed
  corpora and every reproducer on stable Rust.
- **Hostile input**: `crates/ferrite-html/tests/hostile_input.rs` times 85
  pathological markup families at n and 4n and asserts linear scaling and
  bounded amplification; `crates/ferrite-xml/tests/hostile_input.rs` covers
  entity expansion and deep documents; `tests/tests/hostile_layout.rs` runs
  19 hostile layout documents (huge grids, spans and gaps, 100,000 flex and
  grid items, deep nesting, huge blurs and polygons) through the whole
  pipeline within a time budget; `crates/ferrite-net/tests/adversarial.rs` and
  `tls.rs` run a scripted malicious server (decompression bombs, smuggling,
  slowloris, header floods, bad certificates, ...).

## 8a. Implementation map (Milestones 2 and 3)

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
  separated and collapsed borders, `visibility: collapse`), and
  `generated/` (counters, quotes, markers, `::before`/`::after`).
  `Layouter::layout_independent` dispatches on the box's inner display to
  `flex::layout_flex_container` (Flexbox 1 §9, with intrinsic sizes per
  §9.9), `grid::layout_grid_container` (Grid 2: `template`, `placement` on
  an interval occupancy map, `sizing` for the track sizing algorithm,
  `subgrid`, `ratio`) or block layout. Flex and grid keep small per-item
  multi-entry caches (`BoxCache::flex`, `BoxCache::grid_item`) so nested
  containers stay linear. Collapsed table borders are resolved into an edge
  grid and handed to paint as a `BoxFragmentKind::CollapsedBorders`
  fragment, the first child of the table grid box. `unicode` holds a
  General_Category table generated from the vendored `data/UnicodeData.txt`
  (regenerated by an ignored test) for `::first-letter` and
  `text-transform`. Fragments are cached per box, keyed by their inputs.
  Vertical writing modes are still laid out horizontally and reported.
- **ferrite-paint.** The builder walks the fragment tree in CSS 2.1
  Appendix E order and emits stacking contexts, clips, scroll frames,
  backgrounds (layers, gradients, tiling), borders, shadows, outlines, text
  with decorations, images and markers. Fixed-position boxes become
  top-level `StackingContext { fixed: true }`. Positioned boxes and
  z-index layers paint in tree order (keyed by ancestor paths, Appendix E
  steps 3, 8 and 9). `clip` and `clip-path` (`clip.rs`) open
  `PushClip`/`PushClipPath` around a stacking context; sticky boxes emit
  `PushStickyFrame` with their scrollport and constraint rectangles;
  contexts with a blending child get `isolate: true`; `border_image.rs`
  emits nine-patch pieces; `text_clip.rs` wraps `background-clip: text`
  layers in a `PushTextClip` of the box's glyph runs; `table.rs` paints
  collapsed borders after the table's backgrounds; fixed background layers
  become a clip around a pass-through fixed context (`background.rs`).
- **ferrite-compositor.** Besides the Milestone 2 driver, `driver/clip_path.rs`
  folds rectangular clip paths into clips, `driver/sticky.rs` computes
  sticky offsets, `resolve_range` (driver.rs) replaces sticky frames by
  their translation and pins fixed contexts inside fallback ranges, and
  `driver/backdrop.rs` gives blend-mode fallback layers their group's
  backdrop. The software backend clips to paths and to text coverage, and
  blurs huge shadows at reduced resolution.
- **ferrite-xml.** `parser` (document, elements, namespaces), `dtd`
  (internal subset, entities, attribute defaults), `encoding`, `chars`,
  `cursor`, `serialize` and `pseudo` (processing-instruction pseudo
  attributes for `xml-stylesheet`). The first well-formedness error stops
  the parse and keeps the partial document with a line and column.
- **ferrite-engine.** Each tab is a thread running an event loop over one
  channel, which receives commands, network completions and off-thread
  (rayon) image decodes. A `Page` owns the document, Stylist, StyleMap,
  LayoutTree and images, and coalesces restyle → layout → paint into at
  most one `Frame` per tick. Panics are caught per command and turn into
  `Crashed` plus a fresh page. `HeadlessPage` is the synchronous variant
  used by reftests and `--screenshot`. Responses are classified as
  `ContentKind::{Html, Xml, Svg, Text, Image, Unsupported}`: XML types go
  through ferrite-xml (an error shows the partial document under a banner;
  unstyled XML shows its source), and `<?xml-stylesheet?>` loads style
  sheets. `page/objects.rs` fetches `<object>` data and turns image objects
  into replaced elements, rendering fallback content otherwise (HTML
  §4.8.7). A fragment navigation scrolls the page and sets `:target`;
  `HeadlessPage::scroll_position` exposes the scroll for screenshots and
  reftests.
- **ferrite-ui.** Thin GPUI views over pure, unit-tested models
  (`line_editor`, `tab_model`, `engine_bridge`). Engine events arrive
  through a non-blocking channel, with frames coalesced per tab.
- **tests (ferrite-tests).** The WPT reftest runner (`wpt` binary) uses
  worker subprocesses (for timeout and crash isolation), fuzzy matching,
  baselines in `tests/baselines/`, and failure PNGs in `tests/output/`.
  `.xht`, `.xhtml`, `.xml` and `.svg` documents load by URL through the
  engine's XML path; ones with root-relative URLs are rewritten with an
  XML-aware mapping and loaded as bytes with their XML content type.

## 9. Planned seams

- **A process per site.** Frames get documents in Milestone 10; nothing in
  §3b assumes that a process has only one page.
- **GPU backend.** Implement `Compositor` with every capability set.
- **Custom JS engine.** Implement `ScriptEngine`. Bindings target our trait,
  never Boa directly.
- **Accessibility.** Boxes keep their `NodeId` and computed role inputs, so
  an AccessKit tree can be derived from the box tree.
