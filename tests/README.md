# Reftests, testharness.js tests and the WPT runner (`ferrite-tests`)

The runner runs two kinds of tests from the vendored WPT subset
(`tests/data/wpt`) and Ferrite's own reftests: **reftests**, which compare
pixels, and **testharness.js tests**, which report their own results (see
[testharness.js tests](#testharnessjs-tests) below). The two are discovered
by one walk, run by the same worker pool, and reported, counted and
baselined separately.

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
├── resources/      testharnessreport.js: the report script served to testharness.js tests
├── baselines/      wpt-reftests.txt: every reftest that PASSes (sorted);
│                   wpt-testharness.txt: every testharness.js test, with its failing subtests
└── output/         failure images and run results (gitignored)
```

## Running

Release builds are about 20× faster than debug builds:

```sh
cargo run --release -p ferrite-tests --bin wpt -- run                 # everything (~9,100 reftests + ~2,200 testharness.js tests)
cargo run --release -p ferrite-tests --bin wpt -- run --type testharness dom   # one kind, one directory
cargo run --release -p ferrite-tests --bin wpt -- run css/CSS2/borders ferrite -j 3
cargo run --release -p ferrite-tests --bin wpt -- show css/CSS2/borders/border-001.xht
cargo run --release -p ferrite-tests --bin wpt -- show dom/abort/event.any.html   # a testharness.js test: its subtests
cargo run --release -p ferrite-tests --bin wpt -- list css/css-grid    # discovery only
cargo run --release -p ferrite-tests --bin wpt -- update-baselines    # run, then rewrite the baseline
cargo run --release -p ferrite-tests --bin wpt -- update-testing-md   # regenerate TESTING.md's section
cargo test -p ferrite-tests                                           # unit tests + smoke test
```

`wpt run` prints PASS / FAIL / TIMEOUT / CRASH / NOTRUN counts per directory
for each kind, writes `tests/output/results.json` (reftests) and
`results-testharness.json` (full runs) or the `-partial` files, and exits
with status 1 if a test regressed against its baseline (regressed tests are
re-run once first, to filter out flakes; each test whose first result the
re-run replaced is named, with its first status and message, and keeps a
`flaky:` note) or a baselined test is no longer in the run (removed from
discovery: its coverage is lost). A baselined test that is now NOTRUN is a
regression. Paths are WPT paths
(`css/CSS2/borders`, `dom/abort/event.any.html`), files or directories on
disk, or `ferrite` (the WPT root directory selects the WPT tests only, not
`ferrite`); a `.any.js` / `.window.js` / `.worker.js` path selects the test
it makes, and a file with variants (below) selects all of them, or one with
its query (`html/syntax/parsing/html5lib_url.html?file=svg`; a query that
names no test is an error, not an empty run); they filter both kinds. `--type reftest|testharness|all`
(default `all`) picks the kinds; `update-baselines`, `update-testing-md`,
`show` and `list` handle both.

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

A document in which script may have run (it has a `script` element or an
event handler attribute such as `onload=`, or its source has a `<script`
start tag, since a script can remove itself) is rendered twice: as its
scripts left it, through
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

## Reftest baseline and TESTING.md

`tests/baselines/wpt-reftests.txt` lists every PASS. Update it after an
intentional change with `wpt update-baselines [PATHS]` (runs PATHS; entries
outside PATHS are kept) or `wpt update-baselines --last-run` (takes the PASSes
of the last full run without running again; it cannot be combined with PATHS,
because it takes the whole run), and commit it with the change;
a number may only go down with an explanation. `wpt update-testing-md`
regenerates the section of `TESTING.md` between the `wpt-reftests` markers
from the last full run (`--run` runs everything first); the testharness.js
section between the `wpt-testharness` markers is regenerated the same way.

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

## testharness.js tests

A document is a testharness.js test when it has a `<script src>` ending in
`testharness.js` (HTML and XHTML; SVG documents are NOTRUN: no SVG support).
`.any.js` and `.window.js` files are tests too: the server builds the
wrapper document WPT's server builds (testharness.js, the report script,
the `// META: script=` includes, `<div id=log>`, the file) and the runner
runs its window variant, under the id WPT's manifest gives it:
`dom/x.any.html`, `dom/x.window.html`. **Variants** (`<meta name=variant content="?a=b">`,
`// META: variant=?a=b`) are expanded as WPT's manifest does: one test per
variant, whose id is the file's followed by the variant
(`html/syntax/parsing/html5lib_url.html?file=svg`,
`dom/idlharness.window.html?include=Node`), loaded from the URL with that
query (the page sees it in `location.search`); the bare file is not a test
when it has variants. A variant is empty (the bare file) or starts with `?` or
`#`; others are ignored, with a note on the entries. Worker tests cannot
run: a `.worker.js` file and a `.any.js` file whose `// META: global=` leaves
out `window` are NOTRUN (`needs a worker global`) under the ids WPT gives
them (`dom/x.worker.html`, `dom/x.any.worker.html`, `...sharedworker.html`,
`...serviceworker.html`); the worker variants of a `.any.js` file that also
has a window variant are not listed. The NOTRUN rules are the reftests'
(`.https.`/`.h2.`/`.www.` files; a `.sub.` file runs when the server can
substitute every `{{…}}` in it, else the reason names the first it cannot),
and a root-relative script or
`META: script=` include that is not vendored (`/resources/testdriver.js`,
`/resources/check-layout-th.js`, `/common/*.js`, ...; the reason names it).
WPT's rules for what is not a test (`support/`, `resources/`, `-manual`,
...) apply.

**Served over HTTP.** Every testharness.js test is loaded from a loopback
HTTP server (`src/server.rs`), as WPT's server serves it, not from a `file:`
URL: the engine rightly blocks `fetch()` and `XMLHttpRequest` from `file:`
pages (the html5lib variants of `html/syntax/parsing` need them), and tests
look at their URL, origin, MIME types and headers. Each worker process
starts its own server (`EngineRenderer::new`) on a free port of `127.0.0.1`
(and only there) and stops it when it ends; root-relative URLs resolve
natively, so the document is not preprocessed. Reftests stay on `file:`
URLs, except the documents that need HTTP: `<meta name=flags content=http>`
(WPT: "requires HTTP"; 22 CSS2 documents: stylesheet and transport charsets,
`Content-Language`, `Link`) or a `.headers` file next to the document; they
are loaded from the server like a test (their references and the other
documents are not). Before each test the cookie jar and the HTTP cache are emptied (one
origin per worker).

The server answers `GET` and `HEAD` (one request per connection, one thread
per connection, at most 64 at once). It serves regular files below
`tests/data/wpt` and nothing else, apart from
`/resources/testharnessreport.js`, which is `tests/resources/testharnessreport.js`:
paths are percent-decoded, then `.`, `..`, empty components, `\` and NUL are
404, the file is canonicalized and a symlink that leads out of the root is
404. `Content-Type` is by extension, as WPT's server has it (`.html`
`text/html`, `.xht` and `.xhtml` `application/xhtml+xml`, `.xml`
`application/xml`, `.js` `text/javascript`, `.css`, `.json`, images, fonts;
unknown: `application/octet-stream`); no charset is added. A `.headers` file
next to a file (`x.html.headers`: `Name: value` lines) sets or replaces
response headers (`Content-Type: …; charset=…` included). Files with `.sub.`
in the name are substituted: `{{host}}` (`127.0.0.1`), `{{ports[http][0]}}`,
`{{location[server|scheme|host|hostname|port|path|query]}}` and
`{{GET[name]}}` (HTML-escaped in markup). Not supported: other substitutions
(`{{domains[...]}}`, `{{hosts[...]}}`, `{{headers[...]}}`, `uuid()`, ports
other than the first HTTP port: a `.sub.` test that uses one is NOTRUN, and
the file is a 500 that names it), `.sub.headers`, `__dir__.headers`
(none vendored), `.asis`, ranges, conditional requests, keep-alive, TLS
(`.https.` and `.h2.` tests), other host names (`.www.` and cross-origin
tests) and WebSockets. **Python handlers are not run:** `.py` is 404 (WPT's
`stash`, `slow.py` and the like), and a test's notes say what it asked for in
vain (`server: no Python handler for /x.py`, `server: not found: /y`).

The port differs from run to run: `127.0.0.1:<port>` is written
`web-platform.test:8000` in everything stored or compared
(`Locations::neutralize`).

**Results.** `/resources/testharnessreport.js` is `tests/resources/testharnessreport.js`
(for the server, and for reftest documents, `Locations::map_root_relative`);
nothing under `tests/data/wpt` is modified. The report script calls
`setup({output: false})` (no result table is built in the page) and keeps
the results from `add_result_callback` / `add_completion_callback` in one
non-enumerable window property. After every step the runner reads it with
`HeadlessPage::evaluate_to_string`.

**Time.** The page runs on the virtual clock. The loop renders a frame,
advances, polls: 16 ms frames for the first half second and while
animation frame callbacks wait, then steps that double up to a second
while only timers and tasks are left (timers still run at their due times,
in order, inside a step). It stops when the harness reports, when the
harness's own timeout (10 s, 60 s with `<meta name=timeout content=long>`)
plus 2 s of page time has passed, when nothing is left to run, or when the
wall-clock budget (8 s in release, 24 s in debug builds, below the pool's
timeout) is spent. The page's clock never runs more than 20 page ms per
wall ms ahead after the first 200 ms: replies from other threads (`fetch()`
of a URL on the server) come in wall time, and without this pacing a test that
waits for one would time out in virtual time before the reply arrived.
A busy-wait on `performance.now()` or `Date.now()` never ends on a frozen
clock (`dom/events/Event-timestamp-safe-resolution.html`).

**Statuses.** A test PASSes when the harness status is OK and every subtest
passed; TIMEOUT when the harness never completed (the loop gave up) or its
status is TIMEOUT; CRASH on an engine panic or a worker that died; FAIL
otherwise (harness status ERROR or PRECONDITION_FAILED, a failing subtest,
a document that cannot be loaded). Subtest statuses are PASS, FAIL,
TIMEOUT, NOTRUN and PRECONDITION_FAILED. Subtest names can repeat; names
over 200 characters are cut to 200 and end in `…#` and a hash of the whole
name (so names that differ only after the cut stay distinct; the report
script itself cuts names at 1000 characters); messages are cut to 300. A
test with more than 20,000 subtests is a harness ERROR (the rest are not
looked at), never a PASS. Names, messages and notes never show where the
checkout is: the WPT root (as a `file:` URL or a path) is written
`file:///wpt/`, `tests/reftests` `file:///ferrite/`, `tests/resources`
`file:///ferrite-resources/` and the server's `127.0.0.1:<port>`
`web-platform.test:8000`, before a name is cut and hashed
(`Locations::neutralize`), so baselines are the same in every checkout.

**Canary.** Before the first testharness.js test, each worker runs a tiny
document with one passing, one failing and one async test and checks that
the report says exactly that (`render::HARNESS_CANARY_HTML`); if not, every
test fails with that message instead of with a hundred different ones.

**Baseline** (`tests/baselines/wpt-testharness.txt`, sorted by id, JSON
strings for names):

```
dom/abort/event.any.html OK 16/16
dom/nodes/Node-textContent.html OK 79/81
  FAIL "For Element nodes, textContent should be the concatenation"
  FAIL "Duplicate names appear once per subtest"
dom/ranges/Range-set.html TIMEOUT 1/12
  FAIL "Range.setStart"
  PASS "Range.setEnd"
html/syntax/parsing/html5lib_url.html?file=svg OK 9/9
```

One line per test that ran (harness status or CRASH, subtests passed/total),
then one line per subtest that did not pass; a test whose harness status is
not OK also lists the subtests that pass (`PASS` lines). It shrinks as the
engine improves. A test **regressed** when it is now NOTRUN, or crashes or
times out and did not before, its harness status was OK and is not, fewer
subtests pass, a subtest fails that the baseline does not list (matched by
name, duplicates as a multiset; a test whose harness had not completed
cleanly before may list more subtests than the baseline knows when it gets
further), or, for such a test, a subtest the baseline lists as passing does
not pass any more (so a newly reached passing subtest cannot hide a lost
one). `wpt run` exits 1 on regressions after one re-run of the regressed
tests, and when a baselined test is not found any more; `wpt update-baselines --type testharness`
(`--last-run` to reuse the last full run) rewrites it.

**Flakiness.** The page's clock is virtual and paced against replies from
other threads, and nothing in a report depends on timing, so results do not
depend on the machine: four full runs (on a machine under a load of 65+)
gave identical statuses, harness statuses, subtest names, subtest statuses
and messages for every test, except `dom/nodes/name-validation.html`. It is
CPU-bound in the script engine (3 s on a quiet machine, 7-9 s under that
load) and timed out at the pool's 10 s once. No test names its subtests
after a date or a random value, so no generic exclusion rule was needed;
the rule is the wall-clock one: a test that does not finish within the
budget is TIMEOUT, `wpt run` re-runs regressed tests once on one worker (a
slow test passes then), and a baseline that records such a test as TIMEOUT
is replaced by `wpt update-baselines` when it passes.

**Report.** Per directory: tests fully passing / total and subtests passed /
total, the NOTRUN reasons and the most frequent causes of failing subtests
(messages with literals and numbers folded away). `TESTING.md` has the
second generated section, between the `wpt-testharness` markers.
