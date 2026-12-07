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
  corpus/<t>/     checked-in seed inputs (regenerate: scripts/make_seeds.py)
  regressions/    reproducers of findings, with the findings table (README.md)
  dicts/          libFuzzer dictionaries (html.dict, net.dict)
  examples/       debugging tools: scene (dump/time a compositor input),
                  parse_time (parse-time growth), tiny_scale (probe)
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

Each harness documents its input layout in its doc comment (`src/*.rs`):
most read a few control bytes first and treat the rest as the payload.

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
Use `-max_len=4096` for the `net_*` and compositor targets. Add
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
