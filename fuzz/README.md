# Ferrite fuzzing

[cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) (libFuzzer) targets
for the parts of Ferrite that eat hostile input. The crate lives outside the
main workspace (`exclude = ["fuzz"]` in the root `Cargo.toml`), has its own
`Cargo.lock` (seeded from the workspace lock so versions match) and depends
on the engine crates by path.

```
fuzz/
  src/            harness library: one function per target, shared helpers,
                  known.rs (reported bugs the harnesses step around)
  fuzz_targets/   one-line cargo-fuzz wrappers around src/
  tests/          replays corpus/ and regressions/ on stable (cargo test)
  corpus/<t>/     checked-in seed inputs (regenerate: scripts/make_seeds.py;
                  the ipc_* targets: examples/ipc_seeds.rs)
  regressions/    reproducers of findings, with the findings table (README.md)
  dicts/          libFuzzer dictionaries (html.dict, net.dict)
  examples/       debugging tools: scene (dump/time a compositor input),
                  parse_time (parse-time growth), tiny_scale (probe),
                  ipc_seeds (the ipc_* seed corpora), ipc_decode_time (codec
                  timing), mutate (a stand-in driver without nightly)
  scripts/        seed generator
```

## Setup

```sh
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz          # 0.13.x
```

The workspace pins stable 1.99.1 in `rust-toolchain.toml`; cargo-fuzz needs
nightly for `-Zsanitizer`/coverage instrumentation, so always pass
`+nightly`. The harness library itself (and the regression replay) builds
on the pinned stable toolchain.

## Targets

| Target | Drives | Checks beyond "no panic / no hang / no OOM" |
|---|---|---|
| `html_tokenizer` | `ferrite_html::tokenizer::Tokenizer` fed in fuzzer-chosen chunks; between tokens it calls `set_state` (all six states), `set_last_start_tag`, `set_cdata_allowed` and `insert_input`; drains to `Eof` | the token contract in `tokenizer/mod.rs`: `None` only before `end()`, `Eof` only after it and sticky, bounded token count (no non-consuming loops), lowercase tag/attribute names, no duplicate attributes, PI targets never `xml`, non-empty character tokens, 1-based error positions |
| `html_tree_builder` | `parse_document` (scripting on/off), the streaming `Parser` with chunked input and simulated `document.write` at every pending script, `parse_fragment` with one of 75 context elements (HTML/SVG/MathML, optional `form`/`div` parent, quirks modes, `annotation-xml` integration points); then `serialize` and re-parse | chunked parse == whole-input parse (serialization and html5lib dump), DOM arena consistency (parent/sibling/last-child links, no cycles, detached template contents), depth ≤ `MAX_TREE_DEPTH` + slack, no duplicate attributes, lowercase HTML names |
| `html_encoding` | `encoding::sniff` with transport labels (incl. `replacement`, UTF-16, junk, fuzzer-chosen), `parse_document_bytes` (meta-declaration restarts), `decode`, `StreamDecoder` in fuzzer-chosen chunk sizes, `prescan`, `xml_encoding`, the `<meta>` helpers, `change_the_encoding` | BOM > transport > prescan > default precedence and confidence, the bytes→document tree equals a parse of the bytes decoded with the reported encoding, streaming == one-shot decoding, decoder encoding after BOM sniffing, prescan never yields x-user-defined, "change the encoding" never switches to UTF-16/x-user-defined or away from UTF-16 |
| `net_data_url` | `process_data_url`, `MimeType::parse`/`parse_bytes`/`set_parameter`/`extract_from_headers`, `forgiving_base64_decode` | MIME records are normalized and survive serialize→parse; data: bodies never exceed the URL; the fragment does not matter (compared against a different fragment); base64 decode agrees with a reference encoder, ignores ASCII whitespace and optional padding |
| `net_url` | `Request::parse`, `Location` resolution (`base.join(value.trim())`, as redirects do), `Site::from_url`/`parse`, `is_potentially_trustworthy`, the PSL (vendored list and a list parsed from the input), `ReferrerPolicy::from_header_value`, `parse_cookie_date`/`parse_http_date`/`format_http_date` | sites round-trip through their display form, PSL results are suffixes with registrable = one label + public suffix (and idempotent on the vendored list), referrer tokens round-trip, every parsed date survives IMF-fixdate formatting, in-range times format/parse losslessly |
| `net_cookies` | a sequence of `CookieJar` operations: `set_document_cookie` (full RFC 6265bis §5.6 parser + §5.7 storage model with `__Host-`/`__Secure-` prefixes, Domain/Path/Max-Age/Expires/SameSite), `document_cookie`, `cookies_for_url`, `all_cookies`, `clear_site`, `remove`, `end_session`, clock advances, `restore`, third-party blocking | `len()` consistency after every mutation, per-domain (180) and total (3300) limits, no expired/oversized/CTL-containing cookies, expiry ≤ 400 days, `restore` is idempotent |
| `compositor_display_list` | a byte-driven generator producing every `DisplayItem` kind with arbitrary `f32` (NaN, ±inf, huge, raw bits), balanced or unbalanced push/pop, valid/missing/inconsistent images, filters and blend modes; rendered with `ferrite_compositor::software::render` at ≤128×128 CSS px, then composited through the `Driver` onto a backend with fuzzer-chosen `Capabilities` (fallback layers + layer cache, two frames) | surface ≤ `MAX_SURFACE_EDGE`/`MAX_SURFACE_PIXELS`, deterministic rendering, the driver only issues calls the capabilities allow (rounded clips, clip paths, text clips, transforms, filters, blend modes), fallback layer buffers match their size, layer cache bounded, same list → same number of layers, a non-finite viewport draws nothing |
| `css_parser` | the CSS tokenizer in both unicode-range modes, `parse_stylesheet`, `parse_declaration_list`, `parse_block_contents`, `parse_rule` / declaration / component value(s), comma-separated lists, An+B, unicode-range, `decode_stylesheet_bytes` with fuzzer-chosen transport and environment encodings | token-stream invariants (offsets, lines, bracket matching), tokenize and component-value round trips modulo merged whitespace, nesting ≤ `MAX_NESTING_DEPTH`, lowercase non-custom names, trimmed values, in-range lines, An+B serialize/re-parse, unicode-range validity |
| `css_properties` | `properties::parse_declaration` on fuzzed declaration lists (every longhand and shorthand, `var()`, CSS-wide keywords, quirks) and `compute_style` on a root → parent → child chain with author and UA origins, `!important`, a flex parent, fuzzed viewport and DPR | longhand ids in the table, shorthands expand to their own longhands, computing twice gives equal styles (so no NaN computed value), a child without declarations inherits the inherited groups unchanged |
| `css_cascade` | `Stylesheet::parse` of a fuzzed author and user sheet, then `Stylist::restyle` on a fixed document through up to 256 fuzzed DOM mutations (element state, classes, attributes, inserted/removed elements and text), device changes and incremental restyles, each followed by the matching `invalidate_*` call | after the last incremental restyle every element's (and pseudo-element's) computed style equals a fresh `Stylist`'s from scratch: no missed invalidation, no wrong style sharing, no NaN |
| `xml_parser` | `ferrite_xml::parse_xml_document` with a fuzzer-chosen transport charset (UTF-8/16, Latin-1, Shift_JIS, bogus), then `serialize_document` and a re-parse | an XML, no-quirks document; 1-based error positions; arena consistency, depth ≤ `MAX_DOM_DEPTH`, no duplicate attributes, at most one doctype and one element at the top; serialize → parse gives the same tree and the same serialization |
| `layout_flex_grid` | a generator (`src/layout.rs`) writing an HTML document plus a style sheet biased to flex and grid: nesting, `order`, `repeat()` counts up to a million, spans, named lines and areas, `subgrid`, `minmax()`/`fit-content()`, min/max sizes, percentages, gaps, alignment, up to 2,000 copies of an item, mixed with sticky, `clip-path`, `border-image`, isolation/blend modes, floats, tables and positioning; parsed, styled (`Stylist`), laid out (`LayoutTree`), painted (`build_display_list`) and rendered by the software compositor, then again after a viewport change (incremental restyle and relayout) | finite geometry everywhere: every fragment's rects, edges, baselines and glyph positions, the content size, and the display list (`validate()`: balanced, finite); bounded time (`slow/` reproducers are held to the replay budget). `--example layout_doc FILE` prints the generated document |

Each harness documents its input layout in its doc comment (`src/*.rs`):
most read a few control bytes first and treat the rest as the payload.

The `ipc_*` targets cover what the browser reads from a renderer process.
`ipc_decode` and `ipc_display_list` stand in for the frame decoder
(`FrameDecoder`) and the policy checks, which are `pub(crate)` in
`ferrite-engine` and are covered by unit tests there
(`process/frames.rs`: `hostile_input_never_panics` and
`mutated_message_sequences_never_panic_and_only_good_frames_come_out`). Their
seeds come from real values (`cargo run --release --manifest-path
fuzz/Cargo.toml --example ipc_seeds`): requests, response heads and fetch
events built with `ferrite-net`, mirrors of the engine's commands and events,
display lists painted from small pages and the lists of the compositor
corpus. The fuzz crate forbids `unsafe`, so allocation cannot be counted with
an allocator of its own. What the decoder guarantees is a unit test in
`ferrite-ipc` (`what_a_decoder_may_reserve_is_bounded_by_the_bytes_left`): the
size hint of a sequence or map is at most the number of bytes left, so
`Vec::with_capacity` reserves up to `size_of::<element>() × bytes left`, and
serde caps one sequence at 1 MiB. That is bounded, not proportional: while a
decode runs, the reservations of every open nesting level are live at once
(a 4 KB display list can reserve a few hundred KB in its items, text-clip runs
and glyphs), so transient memory is at most depth × 1 MiB plus a term
proportional to the input, and a successfully decoded value holds about its
own size. The framing target checks the buffer's capacity, and
`-rss_limit_mb` catches gross violations; the peak RSS of the stable runs
is in the campaign log.

## Running

From the repository root:

```sh
# Build everything (no sanitizer: our crates are 100% safe Rust, so ASan
# adds cost without catching anything; -a keeps debug assertions and
# overflow checks on, which is where most Rust fuzz findings come from).
cargo +nightly fuzz build -s none -a

# Run one target. The first corpus dir receives new inputs (work/ is
# git-ignored); the second is the read-only seed corpus.
T=html_tree_builder
mkdir -p fuzz/work/$T
cargo +nightly fuzz run -s none -a $T fuzz/work/$T fuzz/corpus/$T -- \
    -max_total_time=300 -timeout=10 -rss_limit_mb=2048 -max_len=16384

# Several cores for one target:
cargo +nightly fuzz run -s none -a $T fuzz/work/$T fuzz/corpus/$T -- \
    -fork=4 -max_total_time=1800 -timeout=10 -rss_limit_mb=2048

# Without a nightly toolchain: a mutation loop over the seeds on stable (no
# coverage feedback, so much weaker; it finds shallow crashes and hangs).
cargo run --release --manifest-path fuzz/Cargo.toml --example mutate -- \
    ipc_decode 300 [RNG_SEED] [MAX_LEN]

# All targets, 5 minutes each:
for T in $(cargo +nightly fuzz list); do
  mkdir -p fuzz/work/$T
  cargo +nightly fuzz run -s none -a $T fuzz/work/$T fuzz/corpus/$T -- \
      -max_total_time=300 -timeout=10 -rss_limit_mb=2048 -max_len=16384
done
```

Recommended flags: `-timeout=10` turns hangs and quadratic blow-ups into
findings, `-rss_limit_mb=2048` turns runaway allocation into an OOM finding
(the compositor caps surfaces at 128 MiB, so anything near 2 GiB is a bug).
Use `-max_len=4096` for the `net_*`, `ipc_framing`, `ipc_display_list`,
compositor and `layout_flex_grid`
targets (the layout generator turns 4 KB into documents of up to 160
elements plus copies; about 10 inputs/s instrumented, so a
`-timeout=10` hit is worth a look with `--example layout_doc`). Add
`-dict=fuzz/dicts/html.dict` for the `html_*` targets and
`-dict=fuzz/dicts/net.dict` for the `net_*` targets. To hunt super-linear
behaviour, also run the HTML targets with
`-len_control=0 -max_len=65536`, which uses big inputs from the start, and
measure suspects directly:

```sh
cargo run --release --manifest-path fuzz/Cargo.toml --example parse_time -- \
    '<body a{i}>' 5000 10000 20000      # time ×4 per size ×2 = quadratic
```

Known, already-reported bugs are stepped around by default so a campaign
keeps exploring (see `src/known.rs`); set `FERRITE_FUZZ_STRICT=1` to check
them too.

## When it finds something

Crashes land in `fuzz/artifacts/<target>/{crash,timeout,oom}-<hash>`.

```sh
# Reproduce (prints the panic message and backtrace):
RUST_BACKTRACE=1 cargo +nightly fuzz run -s none -a $T fuzz/artifacts/$T/crash-<hash>
# Minimize:
cargo +nightly fuzz tmin -s none -a $T fuzz/artifacts/$T/crash-<hash>
# Inspect as an escaped string:
cargo +nightly fuzz fmt $T fuzz/artifacts/$T/minimized-from-<hash>
```

Then copy the minimized input to `fuzz/regressions/<target>/<short-name>`
(hangs and blow-ups go to `fuzz/regressions/<target>/slow/`, which the
replay also holds to a time budget) and describe it in the findings table
in `fuzz/regressions/README.md`. Slow units are not crashes, so `tmin` cannot
shrink them directly. Either shrink them by hand with `--example scene`
(compositor) or `--example parse_time` (HTML), or turn the slowness into an
assertion first. If the bug is not fixed
yet, also list it in `fuzz/regressions/KNOWN_FAILING` (and, if it would
keep the fuzzer from exploring, guard the check with
`known::tolerated("<id>")` and add the id to `known::KNOWN`).

## Regression replay (stable, no cargo-fuzz needed)

```sh
cargo test --manifest-path fuzz/Cargo.toml --release
# Reproducers of open bugs (expected to fail until fixed):
cargo test --manifest-path fuzz/Cargo.toml --release -- --ignored
```

This runs every file in `regressions/<target>/` (strict mode) and every seed
in `corpus/<target>/` through the same harness functions the fuzzers use.

## Coverage

```sh
cargo +nightly fuzz coverage $T fuzz/work/$T fuzz/corpus/$T
# then llvm-cov show/report on fuzz/coverage/$T/coverage.profdata
```

## Lint and format

```sh
cd fuzz && cargo fmt && cargo clippy --all-targets -- -D warnings
```

## Campaign log

2026-12-01, macOS arm64, `-s none -a`, single process per target unless
noted, with the machine shared with other build jobs (so exec/s are low).
Findings are listed in `regressions/README.md`.

| Target | Runs (time) | Flags | Result |
|---|---|---|---|
| `html_tokenizer` | 1.85 M (6 min) + 0.57 M (5.5 min) + 0.58 M (4.5 min) | `-max_len=16384`; then `-len_control=0 -max_len=65536`; then `-dict=dicts/html.dict` | clean |
| `html_tree_builder` | 756 K (6 min) + 276 K (5.5 min) + 197 K (5.5 min) | as above; third run with `-dict=dicts/html.dict` | clean; stress sweep (`--example parse_time`, 70 patterns) found the quadratic `<html>`/`<body>` attribute merge |
| `html_encoding` | 997 K (5.5 min) + 279 K (5.5 min) | `-max_len=4096`; second run adds `parse_document_bytes` and `-dict` | the `StreamDecoder` reuse panic (seed replay); otherwise clean |
| `net_data_url` | 20 K + 329 K (5.5 min) | `-max_len=4096` | one harness bug (fragment invariant), fixed; then clean |
| `net_url` | 9 K + 294 K (5.5 min) + 949 K (4 min) | `-max_len=4096`; third run `-dict=dicts/net.dict` | PSL single-label exception (custom lists only); then clean |
| `net_cookies` | 250 K (5.5 min) | `-max_len=4096` | clean |
| `compositor_display_list` | 12 K (6 min) + 6.4 K (4 min) + 1.7 K (2.5 min) + 14.7 K (5.5 min, 2 workers) | `-max_len=4096`; last run `-fork=2 -ignore_timeouts=1` | one slow unit and two timeouts (the non-finite-viewport culling bug, two perf notes); no crashes and no OOM (peak RSS 591 MB against the 2048 MB limit) |
| `css_parser` | 492 K (6 min) + 439 K (7 min) | `-max_len=16384` | one round-trip bug (`--` followed by `>` serialized as `-->`), fixed; second run clean |

2026-12-06 (Milestone 3), macOS arm64, `-s none -a`, 8 minutes per target,
three targets at a time, `-timeout=10 -rss_limit_mb=2048`, with the
dictionaries and `-max_len` above, on a machine shared with other build
jobs (load average 25–30, so exec/s are low).

| Target | Runs (time) | Peak RSS | Result |
|---|---|---|---|
| `html_tokenizer` | 418 K (8 min) | 40 MB | clean |
| `html_tree_builder` | 260 K (8 min) | 53 MB | clean |
| `html_encoding` | 152 K (8 min) | 49 MB | clean |
| `net_data_url` | 354 K (8 min) | 37 MB | clean |
| `net_url` | 483 K (8 min) | 42 MB | clean |
| `net_cookies` | 305 K (8 min) | 40 MB | clean |
| `css_parser` | 232 K (8 min) | 42 MB | clean |
| `css_properties` | 292 K (8 min) | 45 MB | clean |
| `css_cascade` | 15 K (8 min) | 60 MB | clean |
| `xml_parser` | 756 K (8 min) | 41 MB | clean |
| `compositor_display_list` | 12 K (stopped at a timeout) + 14 K (8 min) | 76 MB | a timeout and a slow unit: full-resolution masks for huge box-shadow blurs (fixed); second run clean |
| `layout_flex_grid` | 0.4 K (stopped at a timeout) + 2.3 K (8 min) | 353 MB | a timeout: the same huge-blur shadow cost through `box-shadow: … 200em` (fixed); second run clean. The hostile-input tests (`tests/tests/hostile_layout.rs`) found two grid placement blow-ups the fuzzer is too slow to reach (huge spans with auto placement, dense packing of 100k items), fixed in `ferrite-layout` |
| `ipc_decode` | `ferrite_ipc::from_bytes` into `ferrite_net::{Request, ResponseHead, FetchEvent}`, `ferrite_gfx::{FontAnnouncement, ImageData}`, `ferrite_paint::DisplayList`, mirrors of the engine's `EngineCommand` and `EngineEvent` (`src/ipc.rs`; the engine itself is not a dependency of this crate) and a nesting stress type with every scalar; the first byte picks the type | whatever decodes encodes, decodes again and encodes to the same bytes (canonical form: inputs with longer integers or un-normalized URLs differ from it), the re-encoding is at most `8 × input + 256` bytes (no value out of proportion to its message: allocation itself cannot be counted, see below), exactly one value (a byte less or more is an error) |
| `ipc_framing` | `read_message` over a stream that hands out fuzzer-chosen chunk sizes, with `Interrupted` errors between reads and an optional failing end; `expect_handshake`; messages written with `write_message` read back | the messages and the ending equal those of a hand-written parser (clean end, `UnexpectedEof`, `ConnectionReset`, `InvalidData` over `MAX_MESSAGE_BYTES`), whatever the chunking; the buffer's capacity stays within `4 × bytes delivered + 64 KiB` (an announced length allocates nothing) |
| `ipc_display_list` | a `DisplayList` decoded from the input, or (flag) from the encoding of the compositor generator's list, optionally reduced to a valid one; then the receiver's steps: the image table filled, `validate_untrusted`, `retain_map_fonts` with four mappings, and for a valid list of at most 256 items the software `render` and the `Driver` through fuzzer-chosen `Capabilities` (`compositor::composite_checks`, as `compositor_display_list`) | a valid list stays valid after the font mapping, only mapped font ids remain, a mapping that drops every font leaves no text run, and every check of `compositor_display_list` |

2026-12-17 (Milestone 4 pass 5), macOS arm64. The nightly toolchain and
cargo-fuzz are not installed on this machine, so the three `ipc_*` targets
were not run under libFuzzer. They ran for 5 minutes each (in parallel, on a
shared machine) through `--example mutate`, a mutation loop over the seeds
with no coverage feedback, built with `--release` like the other targets;
the stable replay (`cargo test --release`) passes.

| Target | Runs (5 min) | Peak RSS | Result |
|---|---|---|---|
| `ipc_decode` | 335 M (`-max_len 16384`) | 6 MB | clean |
| `ipc_framing` | 116 M (`-max_len 4096`) | 4 MB | clean |
| `ipc_display_list` | 4.8 M (`-max_len 4096`) | 34 MB | clean |

(An earlier 5-minute run of each, without the RSS measurement, did 452 M,
140 M and 7.6 M runs, also clean. The three ran at once on a shared machine.)

Run these again with `cargo +nightly fuzz` (see Running) when a nightly is
available.
