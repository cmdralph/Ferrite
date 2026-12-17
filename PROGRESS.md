# Ferrite progress

**Current milestone:** 4 (JavaScript and DOM APIs), in progress
**Last updated:** 2026-12-17 (a fresh session starts with HANDOFF.md)

## Resume here

**Status (2026-12-17):** Milestone 4 pass 5 is done: every tab runs in its own
process, a hung or crashed page ends alone, and scripting is on in the shipped
browser (`--no-javascript` turns it off).

Next (details and traps: HANDOFF.md):
1. The open findings of the pass under Known issues, "Processes and drawing".
2. A live-site report with scripting on, and the GPUI-vs-software comparison.
3. The largest causes of failing `testharness.js` subtests (TESTING.md).
4. Input methods on `HeadlessPage` for testdriver.

Waiting on the owner:
- Missing WPT helpers are downloads. The most useful: `check-layout-th.js`
  (827 tests), `testdriver.js` (113), `common/utils.js` (65),
  `common/reftest-wait.js` (20 reftests).
- The W3C XML Conformance Test Suite is not vendored (it is a download).
  The runner `crates/ferrite-xml/tests/xmlconf.rs` is ready for it.

## Milestone status

| # | Milestone | Status |
|---|---|---|
| 1 | Foundations | **done** (Windows: type-checked only) |
| 2 | Static CSS rendering | **done** (Windows: type-checked only) |
| 3 | Full CSS 2.1 and modern layout | **done** (Windows: type-checked only) |
| 4 | JavaScript and DOM APIs | in progress (pass 5 done; live sites remain) |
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

## Milestone 3: done

"Full CSS 2.1 plus flexbox and grid; Acid1, aim for Acid2": met. Acid1
(`css1/c5526c-display-000.xht`) and Acid2 (`acid2/test.html#top`) pass in
Ferrite's reftest suite with 0 differing pixels, and Acid2 with real fonts
is byte-identical to its reference screenshot. Pass rates, live-site
results, fuzzing and timings are in TESTING.md.

- [x] **XML** (new crate ferrite-xml): XML 1.0 Fifth Edition and
  Namespaces 1.0 with the internal DTD subset, XHTML entity names and
  hostile-input budgets; 212/212 spec-derived cases; all 10,653 vendored
  WPT XML documents parse. The engine parses XHTML/XML/`+xml` types with
  it, shows well-formedness errors like browsers do, loads
  `<?xml-stylesheet?>`, and shows unstyled XML as source. The harness no
  longer converts `.xht` to HTML.
- [x] **Flexbox** (Flexbox 1): all directions and wrapping, order, the
  full §9 algorithm with automatic minimum sizes and definite-size rules,
  alignment including `safe`, gaps, baselines, collapsed items, abspos
  static positions, intrinsic sizes (§9.9), per-item caches. css-flexbox:
  780 PASS (from 255).
- [x] **Grid** (Grid 2): templates with `repeat()`/auto-fill/auto-fit and
  named lines and areas, auto-placement (sparse and dense) on an interval
  occupancy map, the full track sizing algorithm, alignment and baselines,
  abspos in grid areas, aspect ratios, and subgrid in both axes with line
  names. css-grid: 712 PASS (from 537); outside masonry (`grid-lanes`) 608
  (from 214 once the earlier count's accidental masonry passes are
  removed); most remaining failures are masonry, which is out of scope.
- [x] **CSS 2.1 conformance** (css/CSS2 5,730 PASS of 5,932 run, from
  5,074):
  - text and inline: `::first-letter` punctuation (Unicode
    General_Category table), `::first-line` as a real box, small-caps
    synthesis, bidi formatting characters, forced breaks, floats met in a
    line, line boxes against floats over their whole height,
    `box-decoration-break: clone`;
  - blocks and positioning: the §10.3.7/§10.6.4 abspos solver,
    over-constrained margins by the containing block's direction,
    clearance, new formatting contexts beside floats, tree-order
    positioned fragments, hit testing over the Appendix E structure;
  - tables: collapsed borders painted once by the table, table-part
    backgrounds, `visibility: collapse`, anonymous-object fixes, tables as
    flex and grid items;
  - lists and generated content: outside markers on the first line,
    list-item and table-part pseudo-elements, flex/grid pseudo-elements.
- [x] **Paint and effects:** `clip`, `clip-path` (basic shapes and
  `path()`), `position: sticky`, isolation, `border-image`, underline
  offset/position, `background-clip: text`, `background-attachment:
  fixed`, tree-order painting, tiny repeated images, about:blank iframes
  painted transparent.
- [x] **Compositor:** clip paths (folded to clips where possible), sticky
  frames, isolation groups, text clips, backdrops for blend-mode fallback
  layers on GPUI, off-thread image conversion, reduced-resolution blur
  for huge shadows.
- [x] **Engine:** fragment scrolling used by screenshots and reftests,
  `<object>` images with fallback content, `HeadlessPage::load_bytes`,
  viewport-unit-aware restyle on resize.
- [x] **Form controls:** natural widths from `size`/`cols`, text-input and
  select baselines, `overflow: clip` inline-block baselines (found on
  docs.rs and GitHub).
- [x] **Hardening:** 12 fuzz targets (new `xml_parser`,
  `layout_flex_grid`), 19 whole-pipeline hostile layout documents; fixed
  grid auto-placement blow-ups and huge-blur shadow cost.
- [x] **Reftests:** 7,255 / 9,135 (from 5,890); Ferrite's own suite runs
  vendored WPT documents and `#fragment` URLs.

## Milestone 4: in progress

Run as fast passes (orchestrator plus 3–5 workers with disjoint files,
tiered verification, one review per pass). Design: ARCHITECTURE.md §6a.

- **Pass 1 (foundations):** the `ferrite-script` contract and the Boa
  backend; the DOM mutation journal; spec-level DOM algorithms, name
  validation, token lists and live-collection filters (`ferrite-dom`);
  `querySelector` matching (`ferrite-css::query`); the event dispatch
  algorithm and listener registries (`ferrite-dom::events`); Web Storage
  backends (`ferrite-store`); the shared page, journal-driven incremental
  discovery and invalidation, streaming parsing and classic script loading
  in `ferrite-engine`; the event loop's queues and the GPUI frame protocol
  for `requestAnimationFrame`.
  *Done.* Tier 3: fmt, workspace clippy (macOS, Windows x64 and ARM64)
  and tests clean; WPT 7255 (baseline). The pass review found three ways
  for deeply nested source to slip past the nesting pre-scan and overflow
  the stack (fixed: the scanner now follows both readings of every
  undecided `/` and was hardened against six further bypasses), an
  unbounded journal (old values now capped at 64 MiB per drain) and a
  quadratic copy when appending text with recording on (fixed); dynamic
  scripts inserted and removed in one script (jQuery's `globalEval`) are
  now prepared synchronously (`bindings::post_insert`).
- **Pass 2 (bindings):** `Window`, `Document`, `Node`/`Element`/`Text`/…,
  HTML element interfaces with reflected attributes, `querySelector*`,
  events (`EventTarget`, `Event`, `CustomEvent`, `MouseEvent`, `KeyboardEvent`,
  default actions from engine input), `classList`, `dataset`,
  `innerHTML`/`outerHTML`/`textContent`, `console`, timers,
  `queueMicrotask`, `DOMContentLoaded`/`load`.
  *Done.* Tier 3: fmt, workspace clippy (macOS, Windows x64 and ARM64)
  and all 2,084 workspace tests clean; WPT 7255 (baseline). The pass
  review confirmed about 50 defects, all fixed with regression tests:
  - **Boa VM stack.** Every host-to-JS entry (callbacks, listeners,
    timers, microtask and promise jobs) now runs in a JS guard frame, so
    a call that fails before the callee runs, or hits a runtime limit,
    no longer leaves operands behind. Error reporting and the console
    printer run no page code (no getters, no proxy traps).
    `unhandledrejection`/`rejectionhandled` follow HTML's order.
  - **Nesting pre-scan.** Eight more ways past it were closed: postfix
    `++`/`--` after ambiguous names, `let` and a line break, `||`
    chains, and chains that Boa deep-copies (`LIGHT` raised to 3). The
    scanner stays linear.
  - **DOM correctness:**
    - `cloneNode`/`importNode` copy a script's "already started" flag.
    - Text and fragments are created in the right document.
    - `Attr.ownerDocument` follows adoption.
    - Template contents have their own inert owner document.
    - The fragment parser takes quirks mode from the context's document.
    - Parser-created attributes are journaled.
  - **Quadratic patterns removed:**
    - Live collections are keyed on per-document change stamps
      (tree, elements, class, id, name).
    - `getElementById` answers from the id index.
    - Nodes keep an O(1) connected bit.
    - Indexed `dataset`/`attributes` lookups.
    - Cached form, radio and `select` state.
    - An iterative `innerText`.
  - **Events:**
    - Pointer events fire before the compatibility mouse events.
    - No navigation during unload.
    - Events in inert and script-created documents stop at their document.
    - Event-handler targets and errors follow HTML.
    - Dispatch is O(path).
  - **Forms:**
    - Checkedness matches `:checked`.
    - Radio groups are settled on insertion, with scripting on or off.
    - `range` values snap to `step`.
    - Fixed `progress.position`, `tabIndex` defaults and
      `select.add(o, select)`.
- **Pass 3 (Web APIs):**
  - `fetch`/`Headers`/`Request`/`Response`/`AbortController` and
    `XMLHttpRequest`, with the CORS protocol, preflights and their cache in
    `ferrite-net`; `keepalive` requests outlive their document.
  - `URL`/`URLSearchParams`, `TextEncoder`/`TextDecoder`, `Blob`/`File`/
    `FileReader`, `FormData` (multipart both ways).
  - `localStorage`/`sessionStorage` with `storage` events between tabs, and
    `structuredClone`.
  - `history`, `location`, `popstate`/`hashchange`, scroll restoration.
  - `MutationObserver`, `requestAnimationFrame`.
  - `element.style`, `getComputedStyle`, `matchMedia`, `CSS.supports`/
    `escape`.
  - CSSOM View: `getBoundingClientRect`, `offset*`, `client*`, `scroll*`,
    `elementFromPoint`, `scrollIntoView`, `scroll`/`resize` events.

  *Done.* Tier 3 at `34adfa6d`: fmt and clippy clean, 2,651 tests passed and
  none failed (36 ignored) in two full runs in a row, WPT unchanged (7,255
  of 9,135 pass, 570 not run), fuzz regressions pass, release build works,
  Windows type-checks for x64 and ARM64. Reviewed area by area, with every finding
  checked by a second reader: 59 findings on the nine branches, 9 on the
  last two, then 14, 5 and 4 on the fixes. All are fixed, nearly all with a
  regression test, except one that is now a known issue. The last four
  fixes were tested but not reviewed again.
  The ones that mattered most:
  - **Security.** `history.state` no longer crosses origins through a
    redirect or an in-flight traversal; the address bar shows a pending
    URL only for navigations the user started, and goes back to the
    document's own when one ends without a document; a page cannot cancel
    the user's navigation without a gesture; header lists cannot panic
    the network layer.
  - **Same-document URL changes** have their own event
    (`DocumentUrlChanged`), so `pushState` keeps the window's scroll
    position, title and icon.
  - **CSSOM round trips.** `cssText` output parses back to the same
    declarations (one exception under Known issues); a table-driven test
    covers every shorthand.
  - **Bounds.** Storage notices, mutation records, structured clones and
    `keepalive` requests are all bounded in bytes; `scrollIntoView`,
    `FormData` of disabled fieldsets and observer bookkeeping are linear.
  - **The nesting pre-scan** gained its second round: regex literals that
    Boa reads where the scanner reads a division, back references times
    named groups, and lookahead copies are all bounded.
- **Pass 4 (hardening):**
  - **Scripted reftests.** The runner runs scripts with a virtual clock and
    follows WPT's `reftest-wait` protocol. 523 of the 546 tests that need
    script now run; the others need files that are not vendored.
  - **`testharness.js` tests** run in the same runner, with variants, their
    own baseline of failing subtests and their own section in TESTING.md.
  - **Fresh-layout check.** Every document that ran script is rendered again
    from scratch; a difference is an incremental style or layout bug. It
    found seven such tests; all are fixed.
  - **Engine fixes found by these tests.** `load`/`error` events of `<img>`
    and their order before the window's `load`; `HTMLStyleElement.disabled`;
    restyling of children that take a non-inherited value from their parent;
    rebuilt pseudo-elements; the used track list in `getComputedStyle` of a
    grid; percentage and stretched heights in intrinsic sizes of flex
    containers; sizes of grid items with an aspect ratio; definite heights
    of absolutely positioned boxes.
  - **Guards in Boa.** Boa 0.22.0 and its regex engine `regress` 0.12.0 are
    vendored and patched (`vendor/`), so a script that recurses too deeply
    gets a RangeError instead of ending the process, and the length of every
    string, buffer, BigInt and backtrack stack is bounded (ARCHITECTURE.md
    §6a, "Native stack"). One call near those bounds can still take several
    GB. The
    review also led to fixes of Boa's own bugs: panics in 84 built-ins, and
    the order of iterator closes and `finally` blocks.
  - **Two reftests left the baseline** on purpose: `grid-lanes/subgrid/
    …/row-auto-placed-subgrid-standalone-columns-007` and `-008`. `display:
    grid-lanes` is unsupported, and they matched only while an empty grid
    item with an aspect ratio wrongly had no size.

  Results at `c298ec9b`: 2,782 tests pass, 0 fail, 37 ignored; WPT reftests
  7,708 of 9,088 run pass (7,255 before), `testharness.js` 566 of 1,308 tests
  and 13,568 of 21,891 subtests; no crash, no regression, no STALE document;
  fuzz regressions pass; Windows type-checks.

- **Pass 5 (a process per tab):** `ferrite-ipc` (binary serde format and
  framing), the renderer process and its host, policy, watchdog and memory
  limit (`ferrite-engine/src/process`), the "page not responding" UI, a
  drawing budget in the compositor, a loopback HTTP server in the WPT runner,
  and scripting on in the browser, `--screenshot` and `--compare-backends`.
  Design: ARCHITECTURE.md §3b; costs: TESTING.md.
  *Done.* The pass review confirmed 21 findings (5 blockers), all fixed; the
  second look at the fixes found 23 more, of which the ones not fixed are
  listed below. Results: at `01f18a34`,
  3,144 tests pass, 0 fail, 38 ignored; WPT reftests 7,720 pass;
  `testharness.js` 584 of 1,309 tests and 13,787 of 27,164 subtests (more
  subtests are reached than before, because the html5lib data now loads); no
  crash, no regression; Windows type-checks.

## Known issues and constraints

- **Processes and drawing (open after pass 5).** The first two are limits of
  the design, the others findings of the last review:
  - **A tab keeps its process across sites,** so a taken-over renderer can ask
    for another site's page and show its own content under that URL
    (ARCHITECTURE.md §3b). The remedy is a new process per cross-site
    navigation.
  - **No operating system sandbox:** it needs `unsafe`, an owner decision.
  - **Honest pages that still get simplified** at large windows: seven or more
    full-window radial gradients at 2560x1440 (the pixel limit; the cure is one
    shared layer for adjacent backgrounds), and hundreds of small rounded clips
    inside a blurred or rounded full-window box (masks are charged, and made,
    as large as the whole layer instead of the clip).
  - **Faded images past the budget** fill in over several frames.
  - **A renderer that exits behind a long backlog** can lose its last messages
    if the browser needs more than 250 ms to read them.
  - **A page whose drawing is longer than 600 MiB** (a text of about 60 MB on
    one page) keeps its last picture; the compat log says so.
- **The vendored Boa must be carried to new versions** by hand
  (`vendor/README.md` has the steps). Its `experimental` feature must stay
  off, and a module loader must cap modules per realm first.
- **The nesting pre-scan can refuse a valid script** with more than 2^23 code
  units on one line between a `/` that it cannot classify and the next one
  (`ferrite-script/src/boa/nesting.rs`).
- **An async generator ended by the loop limit after an `await`** never
  settles its promises. The script was terminated anyway.
- **Script bindings (pass 2 residuals):**
  - **Host-held values are never collected in a cycle.** Values held in
    Rust host data stay GC roots for the realm's lifetime because host
    data is not traced. Examples: CustomEvent `detail`, ErrorEvent
    `error`.
  - **Slow appends to connected parents.** Deep `appendChild` chains
    (5 s at depth 20,000 in a debug build) and many children under one parent are
    superlinear. The cost is in `ferrite-css`
    `Stylist::invalidate_children_change` →
    `invalidation::apply_unchanged`.
  - **Table collections over-invalidate.** `table.rows`, `tBodies` and
    `cells` use custom filters, so they are rebuilt after any element
    change, such as a `className` write in a loop. They need a tree-only
    stamp.
  - **Radio groups and form `id` changes.** Radio-group exclusivity is
    not re-run when a form's `id` changes. It is re-run only when a
    control's `name`, `type` or `form` changes, or when it is inserted.
  - **Pointer events are partial.** Pointer capture and `pointercancel`
    are not modeled, and `setPointerCapture` is not exposed. A canceled
    `pointerdown` also skips focus, as Chromium does.
  - **WindowProperties deviations.** The Window's named properties
    object accepts property definitions and reports `EventTarget` as its
    `@@toStringTag`.
  - **`Location` navigations** before the document has loaded replace the
    entry unless a trusted listener is running; HTML asks for transient
    activation.
  - **No source positions in console entries.**
  - **`HeadlessPage` has no input methods yet.** They are needed for WPT
    testdriver.
  - **Images outside the document** (`new Image()` never inserted) start no
    request and fire no event. Setting `src` to the value it has fires no
    second `load`.
  - **Lost `on*` attributes on journal overflow.** If one parser chunk
    overflows the mutation journal (more than 2^20 records), its
    parser-made `on*` attributes are not compiled. Other journal
    consumers have the same limit.
- **Nesting pre-scan limits.** Lexing and compiling a regex literal takes
  time and memory in proportion to its length (0.1 s for 8 million plain
  characters, over a minute for as many of `[\S]` with the `iu` flags) and
  cannot be interrupted; several literals just under the
  bounds add up. Very long `v`-flag literals, 250 or more `\p{…}` in one
  literal, and very long one-line divisions next to `'['` strings can be
  rejected although they are valid.
- **Web APIs (pass 3 residuals):**
  - **fetch/XHR:** no streams (`Response.body`), no `integrity` (such
    requests are refused), no synchronous XHR, no `responseType =
    "document"`; upload progress is reported once, as a whole. Preflights
    are invisible to the interception hook, and clearing the HTTP cache
    does not clear the preflight cache.
  - **Geometry:** scrollbars are overlays, so `clientWidth` never
    excludes them; `scrollIntoView` assumes left-to-right; smooth
    scrolling jumps; scroll offsets of containers are clamped when they
    are measured.
  - **Storage:** `localStorage` lives in memory until profiles arrive
    (Milestone 6). When frames get documents (Milestone 10), `storage`
    events must also reach same-origin frames of the tab that wrote.
  - **Structured clone:** functions, platform objects (including `Blob`
    and `File`), `DataView`s on resizable buffers and transfer lists throw
    `DataCloneError`; lone surrogates become U+FFFD.
  - **CSSOM:** no `document.styleSheets`/`CSSStyleSheet`; transition and
    animation longhands, the SVG paint properties and pseudo-elements
    without a box read as empty; 3D `rotate` values read back normalised.
    A longhand removed from a `var()` shorthand is written to the style
    attribute as `revert-layer`, or as the value of an earlier logical or
    physical counterpart. That is exact in horizontal left-to-right text
    only, and not when the counterpart comes from a `var()` shorthand too.
  - **Layout:** a grid container with a fixed height in a column flexbox
    measures its content with that height, so centred items can make its
    automatic minimum size too large. An absolutely positioned box with
    `height: fit-content`, `min-content` or `max-content` and both `top`
    and `bottom` is stretched between them instead of fitting its content.
  - **Forms:** a control moved to another form of the same tree keeps the
    form owner the parser gave it (Milestone 5).

- **Windows is unverified beyond type-checking.** The development host is
  macOS arm64. GPUI (at this pin) compiles HLSL only when the build machine
  is Windows, so release builds must be made on Windows, and a debug build
  only renders on the machine that built it. A Windows machine or CI runner
  is needed to build, link, test and run.
- `ferrite.exe` is a console-subsystem program (a console window opens when
  started from Explorer). Switching to the windows subsystem needs
  `AttachConsole` for the CLI modes; planned for Milestone 6.
- **Layout:**
  - Vertical writing modes are unsupported (reported): flex containers in
    a vertical writing mode are laid out as blocks, grid containers as
    horizontal-tb grids.
  - Masonry (`grid-lanes`), container queries (`@container`, `cq*` units)
    and `flex-wrap: balance` are unsupported; GitHub's features section is
    about 1,500 px too tall without container queries.
  - Floating `::first-letter` is laid out inline.
  - Thai/Lao/Khmer/Myanmar break only at spaces.
  - Text inside text-entry controls (input values, placeholders,
    textarea contents) and the selected option of a `<select>` is not
    painted (button-type inputs do show their labels); `<select>` width is estimated from character
    counts. Form controls arrive in Milestone 5.
  - `<embed>` images and `<object>` documents (HTML, SVG) show their
    placeholder or fallback; they need content navigables.
  - `background-attachment: fixed` inside scroll containers, sticky boxes
    or effect groups scrolls with the page (reported).
  - `text-decoration-skip-ink` is not implemented (no per-glyph ink
    bounds in `TextMeasurer`).
- **Images and fonts:** SVG images and inline `<svg>` (Milestone 10) and
  `@font-face` web fonts (Milestone 10) are unsupported, so icon fonts show
  as boxes.
- **XML:** SVG documents are parsed but not rendered (Milestone 10);
  external DTDs and entities are never loaded (by design).
- **Scrolling and frames:**
  - A wheel over a nested scroll container can scroll both it and the page
    (no engine/UI arbitration yet).
  - GPUI's atlas upload of a large new image (1.3–1.6 ms for 1.2
    Mtexels) and first-time glyph draws stay on the UI thread; image
    conversion itself is off-thread.
  - On GPUI, `background-clip: text`, non-rectangular clip paths and
    blend modes are software fallback layers; MDN scrolls at p95 16.5 ms
    because of existing fallback layers.
- **Performance:** first-load text shaping through CoreText dominates the
  first layout of long pages (70 ms for the Falcon 9 list). Display-list
  build is 2.9–3.9 ms on the Falcon 9 page against 2.4–2.6 ms in
  Milestone 2 (2.5% more items).
- **Flaky under load:** the wall-clock tests (`hostile_inputs_scale_linearly`
  in ferrite-html and ferrite-xml, `hostile_sheets_scale_linearly`, and
  ferrite-layout's perf time bounds and flex ratio, and in ferrite-engine
  `many_semicolons_in_a_header_cost_linear_time` and
  `iterating_a_large_select_scales_linearly`) can fail when parallel
  builds saturate the machine; they pass on rerun (see TESTING.md).
- **Network:** `http://github.com` (port 80) is unreachable from the
  development network. HSTS, certificate revocation and CT, Private Network
  Access, and DNS-cache partitioning are not implemented yet.
- **WPT runner:** `testharness.js` tests come from a loopback server since
  pass 5, so the 173 html5lib variants load their data; they now fail for want
  of `iframe.contentDocument` and `URL.createObjectURL`.
  `dom/nodes/name-validation.html` is close to the 10 s limit and can time out
  on a busy machine. Six `NodeList-static-length-getter-tampered` tests run
  into their 60 s limit: indexing a `NodeList` is too slow.
- **XHTML scripts run after the whole document is parsed,** so
  `cascade-import-dynamic-001` and `-002` fail. They need a streaming XML
  parser.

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
| boa_engine / boa_string / boa_gc | 0.22.0 (`boa_engine`, `boa_string` and its regex engine `regress` 0.12.0 vendored and patched in `vendor/`) | JavaScript (behind `ScriptEngine`) |
| serde / serde_json / toml | 1.0.229 / 1.0.154 / 1.2.3 | serialization (serde_json for tests and devtools) |
| notify / rusqlite (bundled) / directories | 9.0.0 / 0.43.0 / 6.0.0 | config, storage |
| tracing / tracing-subscriber | 0.1.44 / 0.3.23 | logging |
| anyhow / thiserror / smallvec / bumpalo / rayon / futures | 1.0.105 / 2.0.21 / 1.16.6 / 3.20.4 / 1.12.0 / 0.3.34 | utilities |
| adblock | 0.13.6 (no `css-validation`, so no cssparser) | ad blocking |

The glue crates `http`, `http-body-util`, `bytes`, `tokio-rustls` and
`futures` are part of the hyper/rustls/GPUI ecosystems already in the graph.

Fuzzing only (separate `fuzz/` workspace, nightly): `libfuzzer-sys` **0.4.13**,
cargo-fuzz 0.13.2.
