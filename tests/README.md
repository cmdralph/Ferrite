# Reftests and the WPT runner (`ferrite-tests`)

A reftest renders a test document and its reference documents and compares
the pixels ([WPT: Reftests](https://web-platform-tests.org/writing-tests/reftests.html)).
Ferrite renders every document through the whole engine
(`ferrite_engine::HeadlessPage`) and the software compositor, with the
deterministic Ahem test font standing in for **every** font, at 800×600 with
1 device px per CSS px on a white canvas.

```
tests/
├── src/            the harness (library) and src/bin/wpt.rs (the runner)
├── tests/smoke.rs  `cargo test` smoke test
├── data/wpt/       vendored WPT subset (see VENDORED_COMMIT)
├── reftests/       Ferrite's own reftests + reftest.list
├── baselines/      wpt-reftests.txt: every test that PASSes (sorted)
└── output/         failure images and run results (gitignored)
```

## Running

Release builds are about 20× faster than debug builds:

```sh
cargo run --release -p ferrite-tests --bin wpt -- run                 # everything (~9,100 tests)
cargo run --release -p ferrite-tests --bin wpt -- run css/CSS2/borders ferrite -j 3
cargo run --release -p ferrite-tests --bin wpt -- show css/CSS2/borders/border-001.xht
cargo run --release -p ferrite-tests --bin wpt -- list css/css-grid    # discovery only
cargo run --release -p ferrite-tests --bin wpt -- update-baselines    # run, then rewrite the baseline
cargo run --release -p ferrite-tests --bin wpt -- update-testing-md   # regenerate TESTING.md's section
cargo test -p ferrite-tests                                           # unit tests + smoke test
```

`wpt run` prints PASS / FAIL / TIMEOUT / CRASH / NOTRUN counts per directory,
writes `tests/output/results.json` (full runs) or `results-partial.json`,
and exits with status 1 if any test listed in the baseline did not pass
(regressed tests are re-run once first, to filter out flakes). Paths are WPT
paths (`css/CSS2/borders`), files or directories on disk, or `ferrite`.

Options: `-j N` worker processes (default: cores − 1; use 3 on a shared
machine), `--timeout SECS` (default 10; 30 in debug builds), `--images N|all`
(failure image sets to write, default 200), `--restart-after N`, `--no-retry`, `-v`.

Failures write `test.png`, `ref.png`, `diff.png` (differing pixels in red)
and `result.txt` to `tests/output/<test id>/`. `wpt show TEST` renders the
test and every reference into `tests/output/show/<test id>/`, writes the
preprocessed sources, and prints each comparison, the display-item counts
and the `ferrite://compat` reports.

## Robustness

Tests run in worker processes (`wpt worker`), one test at a time from a
shared queue. A test that takes longer than the timeout is TIMEOUT and its
worker is killed and restarted; a worker that dies (abort, stack overflow,
signal) gives CRASH for its current test and is restarted; panics are caught
in the worker and reported as CRASH. Workers are recycled every 1000 tests.
The smoke test runs the same harness on threads (`run_in_process`).

## What counts as a reftest

WPT conventions (manifest `sourcefile.py`): documents with
`<link rel=match>` / `<link rel=mismatch>`, outside `support`, `resources`,
`tools`, `crashtests` and `common` directories, not `-manual`/`-crash`/
`-visual`, not testharness.js tests. References with their own references
form chains. **NOTRUN**: print reftests, `<meta name=flags>` `paged`,
`interact`, `userstyle`, `animated`; `.sub.` and other wptserve-only files;
SVG documents; missing references; root-relative `<script src>` helpers that
are not vendored (the reason names the file).

Pass condition: at least one `match` reference matches (if there are any)
and every `mismatch` reference differs; a reference with references of its
own must pass in turn. Fuzzy annotations (`<meta name=fuzzy
content="[ref:]maxDifference=a-b;totalPixels=c-d">`) follow wptrunner:
`maxDifference` is the largest per-channel RGB difference, `totalPixels` the
number of differing pixels; without one the images must be identical.

### Scripts and the moment of the screenshot

Scripting is on for every document, on a virtual clock: timers and animation
frames run in order but cost no waiting. As in wptrunner
(`executors/test-wait.js`), the screenshot comes two animation frames after
the load. If the root element then has the class `reftest-wait`, a bubbling
`TestRendered` event is dispatched on it, and the screenshot comes two frames
after a script has removed the class. A class that is still there after 10 s
of page time, or when nothing is left to run, is TIMEOUT. Uncaught exceptions
and `console.error` messages are in a result's notes (`wpt show TEST`).

### Incremental updates

A document with scripts is rendered twice: as its scripts left it, through
the incremental style and layout updates, and once more with every style and
box computed from scratch. The two images must be equal. `wpt run` lists the
tests where they are not under **STALE**, and their notes give the number of
pixels; this does not change a test's verdict, but each is an engine bug.

### Blank renders

An engine that paints nothing would "pass" every `rel=match` test with two
blank images. Each worker therefore renders a canary page that must paint a
box. If the canary is blank, tests whose renders are all blank are FAIL. If
it paints, they are judged normally (blank "no red" references are common
and legitimate) and counted in the report's "blank" column so the PASSes
that rest on blank-vs-blank equality can be sanity-checked.

A second canary paints its box only from a script, after the load,
`TestRendered`, a frame and a timer. If it stays blank the worker refuses to
start, so broken scripting stops the run instead of failing hundreds of tests.

## URLs, XHTML and the root mapping

Documents load from `file:` URLs, so relative references resolve inside
`tests/data/wpt` as they would on wptserve. Root-relative references
(`/css/support/grid.css`) would resolve to the filesystem root, so the
harness maps `/<path>` to `tests/data/wpt/<path>` explicitly
(`Locations::map_root_relative`): for reference links during discovery, and
for every document the harness preprocesses. HTML documents without
root-relative references (other than `/fonts/…`, irrelevant since every font
is Ahem) go through `HeadlessPage::load_url`, so the engine decodes them.

XML documents (`.xht`, `.xhtml`, `.xml`, `.svg`; most of `css/CSS2`) go
through the engine's XML parser (`ferrite-xml`), as in a browser: by URL like
HTML documents, or, when they need the root mapping, as mapped bytes with
their XML content type (`HeadlessPage::load_bytes`). The mapping is XML-aware
(`src/source.rs`: rewritten values are escaped for XML, `<?xml-stylesheet?>`
`href`s are mapped); nothing else in their source is changed.

## Baseline and TESTING.md

`tests/baselines/wpt-reftests.txt` lists every PASS. Update it after an
intentional change with `wpt update-baselines [PATHS]` (runs PATHS; entries
outside PATHS are kept) or `wpt update-baselines --last-run` (takes the PASSes
of the last full run without running again), and commit it with the change;
a number may only go down with an explanation. `wpt update-testing-md`
regenerates the section of `TESTING.md` between the `wpt-reftests` markers
from the last full run (`--run` runs everything first).

## Ferrite's own reftests

`tests/reftests/reftest.list`:

```
== block/stacking-001.html block/stacking-001-ref.html
!= colors/mismatch-001.html colors/mismatch-001-notref.html
== some/test.html some/test-ref.html fuzzy=0-1;0-20
```

Test ids are `ferrite/<path>`. Write references with simpler features than
the test (positioned boxes, backgrounds), use `font: 20px/1 Ahem` for text,
and cite the spec section being tested in a comment.

Two extensions:

- A path starting with `/` names a file of the vendored WPT tree (WPT's
  root-relative convention), so a vendored document is tested without a
  copy: `== /css/CSS2/css1/c5526c-display-000.xht acid/acid1-ref.html` is
  Acid1 against a hand-written reference, with the id
  `ferrite/css/CSS2/css1/c5526c-display-000.xht` (`ferrite/` + the path).
- A `#fragment` suffix loads the document from its URL with that fragment:
  the navigation scrolls the viewport to the indicated part of the document
  (HTML §7.4.6.4) and the harness composites the 800×600 viewport at that
  scroll position (`HeadlessPage::scroll_position`), with fixed content and
  fixed backgrounds pinned to it, as a window shows it. Acid2 runs this way:
  `== /acid/acid2/test.html#top /acid/acid2/px-reference.html` (WPT's own
  `acid2/reftest.html` wraps it in an iframe and needs script).

`#` starts a comment only at the start of a line or after whitespace.
