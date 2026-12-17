# Handoff

Written 2026-12-17, at the end of Milestone 4 pass 4. Facts here were checked
against the code or a run in that pass unless marked **(unverified)**. Design
lives in `ARCHITECTURE.md`, history and known issues in `PROGRESS.md`, pass
rates in `TESTING.md`; this file does not repeat them.

## 1. Summary

Ferrite is a desktop web browser written from scratch in Rust: its own HTML,
CSS, layout, paint and DOM/Web API code, GPUI (Zed) for the window, Boa for
JavaScript. Eleven milestones; 1–3 are done, 4 (JavaScript and DOM APIs) is in
progress.

Pass 4 did two things:
- **The WPT runner runs scripts:** reftests that need script, `reftest-wait`,
  and the `testharness.js` tests, each with a baseline.
- **Scripts can no longer overflow the native stack,** and the length of every
  string, buffer, BigInt and backtrack stack is bounded. Boa 0.22.0 (`boa_engine`, `boa_string`) and
  its regex engine `regress` 0.12.0 are vendored and patched in `vendor/`.

**The shipped browser still runs with scripting off** (`script: None` in
`engine_config`, `crates/ferrite/src/main.rs`): a page can still hang its tab
for ever or fill the memory, which ends every tab. That needs a process per
tab, which the owner has chosen and which comes next.

## 2. Goals & priorities

Overall goal: the owner's master prompt, saved at
`.claude/handoff/master-prompt.md` (not in git; section 9). Work through the
milestones in order, every one usable and measured before the next.

1. **Start here: tabs in their own processes.** The design, with its order of
   work, is ARCHITECTURE.md §3b. Two questions go to the owner before the
   transport is built (section 10).
   - First step, needs no answer: make every message serializable, with
     round-trip tests. `EngineCommand` and display lists derive serde already;
     `EngineEvent`, `Frame` and the image table do not
     (`crates/ferrite-engine/src/messages.rs`).
   - Second, also without an answer: put `NetService` and `WebStorage` behind
     interfaces that a pipe can serve, and try GPUI's text system in a process
     without a window. If that fails, the design of fonts changes, so try it
     early.
2. **Hang watchdog,** part of the same work: ping, offer to wait or close,
   kill the process.
3. **Scripting on in the shipped binary,** then what the master prompt asks
   for at the end of Milestone 4: live-site report, GPUI-vs-software
   comparison, docs. `--screenshot` and `--compare-backends` build their pages
   in `crates/ferrite/src/headless.rs` and `compare.rs`, not through
   `engine_config`, so they need the engine too.
4. **Raise the `testharness.js` pass rate.** By failing subtests: Web
   Animations (about 1,000), `DOMParser` (about 500), iframes (64 tests time
   out), `Range`, `TreeWalker`/`NodeFilter`, `createCDATASection`,
   `document.contentType`. TESTING.md lists the most frequent messages.
5. **A loopback HTTP server in the WPT runner.** 173 html5lib variants fail
   because the engine rightly blocks `fetch()` from `file:` pages.
6. **Input methods on `HeadlessPage`** (click, keys, pointer), for testdriver
   and our own tests. Wrap
   `Engine::handle(Msg::Command(EngineCommand::Input(..)))` in `guarded`, then
   `wait_until_loaded`; `move_to` in the unit tests of `headless.rs` shows the
   call. Render first: hit testing needs layout.

Items 4 to 6 are independent of 1 to 3 and of each other, so they can run in
parallel with them.

## 3. Progress

Done in pass 4; PROGRESS.md has the list, TESTING.md the numbers:

| Area | Where |
|---|---|
| Scripted reftests, `reftest-wait`, virtual clock | `tests/src/` (`render.rs`, `runner.rs`, `manifest.rs`, `pool.rs`) |
| `testharness.js` tests, variants, subtest baseline | same; `tests/baselines/wpt-testharness.txt` |
| STALE check (incremental result against a fresh layout) | same; TESTING.md |
| Engine fixes the tests led to | `ferrite-layout`, `ferrite-css`, `ferrite-engine` |
| Stack guards and limits | `vendor/` (read `vendor/README.md`), `crates/ferrite-script/src/boa/nesting.rs` |

Nothing is half done and nothing is unmerged. Per-tab processes have a design
but no code.

## 4. Bugs & open issues

`PROGRESS.md`, "Known issues and constraints", has the full list; these matter
for what comes next:

1. **A page can fill the memory (open, blocks scripting).** Boa has no heap
   limit. Single strings, buffers and BigInts are bounded, the sum of many
   objects is not. One call can still take a few GB near the string limit
   (2^29 - 24 units; `encodeURIComponent` 2.7 GB, measured). Contained only by a process per tab.
2. **A hung script cannot be ended (open, blocks scripting).** The limit
   counts the loop iterations of one function call (2^28) and covers bytecode
   only: a loop that calls a function with a loop, loops inside Boa's natives
   (`[].concat` of an array-like of length 2^53 - 1), regular expressions and
   `try { f() } finally { f() }` recursion run on. Lexing one hostile regex
   literal can take a minute. It stalls only its own tab.
3. **An uncatchable limit after an `await` in an async generator** leaves its
   promises unsettled (`vm/opcode/await/mod.rs` ignores the result). The
   script was terminated anyway.
4. **The pre-scan can refuse a valid script:** more than 2^23 code units on
   one line between a `/` that it cannot classify (`f(t/2, …`) and the next
   `/`. Documented at the top of `nesting.rs`.
5. **Slow paths found by the tests:** indexing a `NodeList` (six tests run
   into their 60 s limit), and `appendChild` chains to depth 20,000 (5 s in a
   debug build, `invalidation::apply_unchanged` in `ferrite-css`).
6. **A script that waits for the clock in a loop** never ends under the
   virtual clock (`Event-timestamp-safe-resolution.html`, TIMEOUT).
7. **`chrome_capture` stalled once (open, cause unconfirmed):** a 300 s wait
   for a frame. Suspected: GPUI stops drawing for a hidden window.
8. **Wall-clock tests fail under load (accepted).** They pass on a quiet
   machine: names with `_linear*`, ferrite-layout's `perf.rs`/`flex_perf.rs`/
   `text_perf.rs`, `script_navigations_and_the_back_button_reach_listeners_and_the_ui`;
   in WPT `dom/nodes/name-validation.html` (close to its 10 s limit).
9. **Windows was never run**, only type-checked (`docs/BUILDING-WINDOWS.md`),
   although it is the first-priority platform. Needs a Windows machine.

## 5. Fixes made (do not undo)

From this pass:
- **Caught exceptions left operands on Boa's value stack,** until it was full,
  which scripts cannot catch. `handle_exception_at` truncates it. This is only
  right because **no operand may be in use across a handler**; `return`
  therefore keeps its value in a register while `finally` blocks run.
- **Each loop and array pattern closes its own iterator,** innermost first,
  between the `finally` blocks around it. Upstream closed all at once, in the
  wrong order, and could panic.
- **`new Function(params, body)` is scanned as two texts,** as Boa parses
  them. As one text, a comment opened in the parameters hid the body.
- **String length is checked centrally,** in `native_function_call`, so no
  native can return a string that grows when fed back. Whatever multiplies
  lengths also counts while it builds.
- **`document.write` splits text** into a new node at the string limit.
- **`wait_until_loaded` waits for images only until the document is
  complete.** A `src` switched by a late script otherwise held it for 30 s.
- **An empty grid and an empty `grid-template-*`** are told apart in
  `getComputedStyle` (`used::axis_tracks`).

From earlier passes:
- **`has_runnable_work`** (`script/scheduler.rs`) reads the clock after the
  wakeup; before, headless pages stopped waiting with tasks queued.
- **Boa's `for_each_native` on maps and sets** never returns if an entry was
  deleted under a live iterator. Use `OrderedMap`/`OrderedSet`, and not Boa's
  `TryFromJs` for `HashMap` and `BTreeMap`.
- **`history.state`** belongs to a history entry with a stable id; it once
  leaked to another origin.
- **Address bar:** a pending URL shows only for navigations started from the
  browser's UI. Script may replace the user's navigation only with transient
  activation (HTML §6.4.2).
- **One mouse Back click went back twice:** the window acts on the press, the
  engine only reports it to the page.
- **Auto margins of grid items are free space,** not content; readers of
  `BoxFragment::margin` must think about `auto`.
- **`cssText` round trips** are covered by the table in
  `ferrite-css/src/cssom/round_trip.rs`; add a row for every new shorthand.
- **Quadratic or unbounded work on hostile input:** keep the tests named
  `*_linear*` and `*_limit*`.

## 6. Decisions & rationale

- **Both protections, guards first** (owner, 2026-12-16: "C, do both"). Guards
  stop the crashes we know; the process boundary contains the rest.
- **The stack check compares addresses** in Boa's calls, property dispatchers
  and `eval`. Scripts get 16 MiB of the tab thread's 32; the rest is always
  free for parsing, regexes, garbage collection and layout started at any
  depth. A depth counter alone is not enough, because frames differ too much
  in size; Boa's own limit of 2,048 nested calls (`Limits::recursion`) stays
  on beside it and raises the same RangeError.
- **`regress` is vendored too,** because only its matcher can bound what
  backtracking keeps; a limit on the subject does not (`/(?:()){3000000}x/`).
- **Vendored, not a git fork:** nothing here is pushed, and the diff against
  the commit of unmodified copies is the patch.
- **Two reftests left the baseline on purpose** (`grid-lanes/subgrid/…
  standalone-columns-007` and `-008`): unsupported `grid-lanes`, matched by
  accident.
- **Bindings live in `ferrite-engine`, not `ferrite-script`,** because they
  need the page synchronously. `ferrite-script` is only the contract and the
  Boa backend; no Boa type leaves it. A new `Realm` method must also be added
  to the fake realm in `crates/ferrite-engine/tests/scripts.rs`.
- **Shared page as `Rc<RefCell<Page>>`, never borrowed across a call into
  JavaScript.** Natives use `try_borrow` and throw.
- **What only the engine can do is recorded and carried out after the script**
  (`Engine::apply_script_requests`).
- **Removing one longhand of a `var()` shorthand writes
  `<longhand>: revert-layer`** behind it, because no CSS text says "except
  this one".
- **Missing features stay undefined** so feature detection works, and are
  reported to the compat log.

## 7. Research notes

- **Boa 0.22.0:** `vendor/README.md` says what each change is for, what is not
  covered, and how to move to a new version. Its `experimental` feature must
  stay off. A module loader must cap modules per realm before it loads the
  first one, because linking recurses along the import graph. Where Boa reads
  `/` as a regex and a scanner reads a division: top of `boa/nesting.rs`.
- **GPUI** (Zed `610ea4b`): macOS reports a swipe as
  `MouseDown(Navigate(..))` with no release; bubble listeners run in reverse
  paint order, so the content hears an event before the window root; no blend
  modes; HLSL compiles only on Windows.
- **Specs** that settled arguments: ECMA-262 §14.7.5.7 and §14.15.3 (iterator
  close and `finally`); HTML §6.4.2 (activation), §7.4 (session history); CSSOM
  §6.6–6.7 (declaration blocks); CSS Cascade 5 (`revert-layer`); Fetch §4.

## 8. Structure

```
crates/ferrite          binary, CLI, engine_config
crates/ferrite-ui       window and chrome; browser_window.rs, tab_model.rs
   │  EngineCommand ↓   ↑ EngineEvent   (ferrite-engine/src/messages.rs)
crates/ferrite-engine   tab.rs (engine thread) → engine.rs + engine/*.rs
   │                    page.rs + page/ (DOM, style, layout, resources)
   │                    script/ (event loop, parsing, bindings/)
   │                    headless.rs (HeadlessPage: tests, WPT, --screenshot)
   ├─ ferrite-script    api.rs (contract), boa/ (backend) → vendor/ (patched Boa)
   ├─ ferrite-dom · ferrite-html · ferrite-xml · ferrite-css · ferrite-layout
   ├─ ferrite-paint → ferrite-compositor (software and GPUI backends)
   └─ ferrite-net · ferrite-store
tests/                  WPT and reftest runner: src/bin/wpt.rs, manifest.rs (discovery),
                        render.rs, runner.rs, pool.rs (workers), report.rs (baselines)
```

Each binding module has a `State`, held in `bindings/mod.rs`, and an
`install(realm)`. Files that many changes touch: `bindings/mod.rs`,
`engine.rs`, `bindings/events.rs`, `bindings/window.rs`. Test helpers are in
`crates/ferrite-engine/tests/js/mod.rs` (`page`, `eval`, `run_clean`,
`on_tab_thread`) and `common/` beside it. A test that runs script needs a
thread with `TAB_STACK_SIZE`.

## 9. How to work here

Rust 1.99.1 came from Homebrew's `rustup` and is not on `PATH`:

```bash
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p ferrite-engine --test navigation      # one area
bash .claude/handoff/tier3.sh                       # everything, about 20 minutes
cargo run -p ferrite -- https://example.com
cargo run -p ferrite -- --screenshot out.png --url https://example.com
cargo build --release -p ferrite-tests --bin wpt    # again after every engine change
target/release/wpt run css/css-grid                 # part of WPT; no path: everything
target/release/wpt show css/CSS2/borders/border-001.xht
target/release/wpt update-baselines --last-run      # after reading the report
target/release/wpt update-testing-md                # TESTING.md's sections, from the last full run
cargo test --release --manifest-path fuzz/Cargo.toml  # replay fuzz findings (not in tier3.sh)
```

`.claude/handoff/` is local (ignored through `.git/info/exclude`), so it is
missing from a fresh clone:
- `master-prompt.md`: the owner's specification.
- `worker-rules.md`: rules to name in every worker brief.
- `tier3.sh`: format, lint, tests, WPT, release build, Windows lint
  (`tier3.sh windows` for the last one only). Logs in `target/tier3/`.
- `attack.rs`: runs a hostile script file against a page; put it in
  `crates/ferrite-engine/examples/` to build it, and do not commit it there.
- `winstub/`: check-only compiler stubs for the Windows lint.

Build `ferrite` and `wpt` with separate cargo commands; combined, only `wpt`
is built and `target/release/ferrite` goes stale.

Conventions: format and clippy clean at every commit; a commit per meaningful
step, ending with the co-author line the session's instructions give; cite
the spec section on non-trivial algorithms; WPT passes never silently regress;
update `PROGRESS.md`, `TESTING.md` and `ARCHITECTURE.md` in the pass that
changes them. Changes in `vendor/` carry `// FERRITE:` and a line in
`vendor/README.md`; `vendor/` is not a workspace member, so clippy does not
see it.

The owner's way of working is in the project memory
(`execution-mode-fast-passes`): an orchestrator, 3–5 `worker` agents on
disjoint files, one full check and one `reviewer` per pass, 60–90 minutes.

## 10. Reminders & gotchas

From the owner:
- The hard constraints and engineering rules of the master prompt hold
  without exception: no foreign engine code, only the crates it names, no
  `unwrap` or `unsafe` outside its exceptions, never fake support. Never
  weaken a test.
- Downloads need their OK. Granted so far: the Rust toolchain and the crates
  in `Cargo.lock`. Not granted: the W3C XML suite, more WPT suites and helpers.
- Ask before deleting.

Waiting for an answer:
- **Message format between processes:** a compact binary format needs a crate
  the master prompt does not name. JSON works without one but is slow for
  display lists.
- **An operating system sandbox** for the renderer process needs `unsafe`
  platform calls.
- **WPT helpers** (downloads): `check-layout-th.js` (827 tests),
  `testdriver.js` (113), `common/utils.js` (65), `common/reftest-wait.js` (20).
- **The W3C XML suite** (download).
- **Removing this pass's merged worktrees and branches** (section 12).

Traps:
- Do not `cd` into a worktree: the session's working directory moves there and
  cannot go back by `cd`. Use `git -C` and absolute paths.
- `~/.claude/agents/worker.md` points to "Worker rules in CLAUDE.md", which
  does not exist. Put `.claude/handoff/worker-rules.md` in the brief.
- Never share one `CARGO_TARGET_DIR` between worktrees: cargo silently reuses
  another worktree's build of our crates. Clone the cache with `cp -cR` and
  `touch` the sources, as the worker rules say.
- 16 GB of memory is the limit, not the 10 cores: `CARGO_BUILD_JOBS=2` per
  worker. The debug `hostile_stack` test binaries peak at about 6 GB
  (`ferrite-engine`) and 13 GB (`ferrite-script`): never two at a time, and
  not beside other builds.
- A stack overflow in a test aborts the whole test binary, with no `FAILED`
  line: look for "signal" in the log.
- macOS 27.0.1 rounds window heights up to odd numbers, so window tests ask
  for 601 or 641.
- Looks wrong, is deliberate: `css_text()` writing `revert-layer`;
  `Back`/`Forward` doing nothing in `Engine::mouse_down`; the `fetch.rs` test
  helper accepting network errors on the console at any time.
- `HeadlessPage::evaluate_script` also waits for what the script started, so a
  fast network answer can arrive before it returns.

## 11. Efficiency notes

Cost time:
- **The Boa guards took four rounds** (build, 16 findings, 7 more, 2 more).
  The stack part held from the start; the allocation limits did not, because
  each was added where someone had thought of it. Look for the one place all
  results pass first.
- **A fix in a compiler or VM needs a differential test.** What ended the
  rounds was 26,000 random programs compared with node and JavaScriptCore, not
  more reading.
- `cargo test --workspace` takes about 6 minutes. During work, run only the
  crate and test file you touched.
- Disk scans or parallel builds during a test run make the wall-clock tests
  fail.
- zsh does not split `$VAR` into words, so `for f in $FILES` runs once. macOS
  has no `timeout`.
- Do not wait with `until ! pgrep -f '<command>'`: the loop's own text contains
  the command. Start the command in the background and use its completion
  notice.
- Old worktrees fill the disk. Remove a pass's worktrees once they are merged
  (ask first).
- Piped cargo commands hide the exit code: search the log for `FAILED` and
  `error`.
- A test that fails once and then passes is not always load. Read the
  assertion before rerunning.

Worked well:
- One reviewer per area, then a second agent that tries to refute each
  finding.
- An attacker agent that writes and runs hostile scripts, beside the reader:
  each found what the other missed.
- Running each new test against the old code before trusting it.
- The STALE check: it needs no expected result and found seven incremental
  layout and style bugs.

## 12. Current state check

Checked 2026-12-17, macOS arm64, Rust 1.99.1.

- **Branch:** `main` contains `m4-pass4`. There is no remote; nothing has been
  pushed.
- **Last commits:** `9cf0154c` (last code change), the docs of the pass, the
  merge into `main`, then this file.
- **Uncommitted changes:** none in the main checkout. One worktree
  (`wf_5abc2eb8-738-3`) holds an uncommitted attack harness,
  `crates/ferrite-engine/examples/attack.rs`: it runs a script file against a
  page. A copy is in `.claude/handoff/attack.rs`.
- **Leftovers, all merged; removal needs the owner's OK:** 12 worktrees in
  `.claude/worktrees/` (`wf_d8764692-c34-1` to `-4`, `wf_c738e55d-ac8-1` to
  `-3`, `wf_02e96770-c76-1` to `-3`, `wf_5abc2eb8-738-3`, `wf_feaad779-80b-1`)
  with their branches, and the branches `m4-pass2-integration`, `m4-pass3`
  and `m4-pass4`.
- **Results at `c298ec9b`:**

| Check | Result |
|---|---|
| fmt; clippy for the workspace and for `gpui-capture` | clean |
| `cargo test --workspace` | 2,782 passed, 0 failed, 37 ignored |
| WPT reftests (9,135) | 7,708 pass, 1,380 fail, 47 not run; no crash, timeout or regression |
| WPT `testharness.js` (2,428) | 566 pass, 653 fail, 89 time out, 1,120 not run; 13,568 of 21,891 subtests |
| Fuzz regressions and seeds | pass; no new fuzzing campaign in this pass |
| Release build of `ferrite` | builds; not started by hand in this check |
| Windows x64 and ARM64 | type-check only; never run on Windows |

The last code change, `9cf0154c` (`Array.prototype.join`), came after this run. On
it, the whole WPT run gave the same numbers, and clippy and the tests of
`ferrite-script` (debug; partly release) and the script tests of
`ferrite-engine` passed; it adds one test. It has had no second review.
