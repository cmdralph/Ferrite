# Handoff

Written 2026-12-14, at the end of Milestone 4 pass 3. Facts here were checked
against the code or a run that day unless marked **(unverified)**. Design
lives in `ARCHITECTURE.md`, history and known issues in `PROGRESS.md`, pass
rates in `TESTING.md`; this file does not repeat them.

## 1. Summary

Ferrite is a desktop web browser written from scratch in Rust: its own HTML,
CSS, layout, paint and DOM/Web API code, GPUI (Zed) for the window, Boa for
JavaScript. Eleven milestones; 1–3 are done, 4 (JavaScript and DOM APIs) has
four passes and three are done.

The last session finished pass 3: `fetch`/XHR with CORS, URL/Blob/FormData,
storage, history and `location`, `MutationObserver`, `element.style`,
`getComputedStyle`, `matchMedia`, geometry and scrolling, `structuredClone`.
Everything is merged to `main`. **The shipped browser still runs with
scripting off** (`script: None` in `engine_config`,
`crates/ferrite/src/main.rs`), because a page can crash the whole process
through Boa (section 4, issue 1). Scripts run only where a caller passes an
engine (`HeadlessPage::set_script_engine`, `EngineConfig::script`); today only
the engine's tests do. The WPT runner and `ferrite --screenshot` do not.

## 2. Goals & priorities

Overall goal: the owner's master prompt, saved at
`.claude/handoff/master-prompt.md` (not in git; section 9). Work through the
milestones in order, every one usable and measured before the next.

1. **Start here: run the WPT reftests that need script** (pass 4). 546 of the
   570 NOTRUN tests need it: 457 contain a `<script>`, 89 are
   `reftest-wait`. 523 of them need no new file. The plan and its traps are
   below.
2. **Run the vendored `testharness.js` tests.** About 2,150 such documents
   are in `tests/data/wpt` and the runner skips them all
   (`info.testharness` in `tests/src/manifest.rs`). About 1,070 of them,
   some 570 in `dom/`, need no further file. They test the pass 2 bindings
   directly and reuse item 1's plumbing. The rest need helpers that are not
   vendored (`check-layout-th.js`, `common/utils.js`, testdriver).
3. **Get the owner's choice on crash isolation** (issue 1) at the start,
   because the watchdog's design depends on it.
4. **Hang watchdog and hostile scripts** (issue 2).
5. **Input methods on `HeadlessPage`** (click, keys, pointer), for testdriver
   tests and our own. Only 2 reftests and about 90 testharness documents
   need them. Wrap `Engine::handle(Msg::Command(EngineCommand::Input(..)))`
   in `guarded`, then `wait_until_loaded`; `move_to` in the unit tests of
   `headless.rs` shows the call. Render first: hit testing needs layout.
6. **End of Milestone 4:** scripting on, then the release build, live-site
   report, GPUI-vs-software comparison and docs the master prompt asks for.
   `--screenshot` and `--compare-backends` build their pages in
   `crates/ferrite/src/headless.rs` and `compare.rs`, not through
   `engine_config`, so they need the engine too.

More WPT suites (fetch, CSSOM, storage) and the missing helpers are downloads
and need the owner's OK.

### Starting item 1

- **Engine:** set it and virtual time in `EngineRenderer::page()`
  (`tests/src/render.rs`), before the load. `tests/Cargo.toml` needs
  `ferrite-script.workspace = true`. Workers get no command-line options, so
  a switch must travel in the `Job` or the environment.
- **Stack:** give every thread that runs a test `ferrite_engine::TAB_STACK_SIZE`
  (16 MiB). `worker_main` (`tests/src/pool.rs`) uses the process's main
  thread (8 MiB on macOS) and `run_in_process` asks for 8 MiB; the nesting
  pre-scan is calibrated for 16.
- **NOTRUN** is decided at discovery from the static source of a test and its
  references; the first reason wins (`Discoverer::entry`,
  `tests/src/manifest.rs`). `--run-script-tests` lifts only the `script`
  reason and turns no engine on; `reftest-wait` has no switch.
- **Waiting:** `advance_time` runs timers but no `requestAnimationFrame`
  callbacks; each `render()` runs one frame of them without moving the
  clock. So loop, with a bound: `render()`, look at the root's class through
  `page.document()`, `advance_time(16 ms)`; take the display list from a last
  `render()`. Report a wait that never ends as TIMEOUT.
- **Timeouts:** `HeadlessPage` waits up to 30 s for a load, the pool kills a
  worker after 10 s in release. Set `set_load_timeout` below that.
- **Not finishable as they are:** 21 `reftest-wait` tests load
  `/common/reftest-wait.js`, which is not vendored, for `takeScreenshot()`;
  6 (css-grid/grid-lanes/overflow) wait for a `TestRendered` event that the
  harness must dispatch on the root after the first render; 2 scripted tests
  need testdriver.
- **URLs:** the harness maps root-relative URLs only in attributes and CSS. A
  `/…` URL built inside a script resolves to the file system's root.
- **Tests that assert today's behaviour** and must be updated, not weakened:
  `engine_compat_reports_are_collected` (`render.rs`),
  `discovery_on_a_synthetic_tree` and
  `representative_reftests_keep_their_baseline` (`tests/tests/smoke.rs`).
- **Baseline:** it lists passes only, and `wpt run` fails only when one of
  them stops passing. Newly enabled tests that fail are silent: read the
  report, then `wpt update-baselines --last-run` and `wpt update-testing-md`.

## 3. Progress

Done in pass 3 (bindings under `crates/ferrite-engine/src/script/bindings/`):

| Area | Where | Tests (`crates/ferrite-engine/tests/`) |
|---|---|---|
| fetch, XHR, keepalive | `fetch/`; CORS and preflight cache in `ferrite-net` | `fetch.rs` |
| URL, encoding, Blob, File, FormData | `url.rs`, `encoding.rs`, `blob*`, `form_data*`, `body*` | `url_body.rs` |
| location, history, popstate | `navigation/`, `engine/navigation.rs`, `history.rs` | `navigation.rs`, `tab.rs` |
| Web Storage, structured clone | `storage.rs`, `web_storage.rs`, `structured_clone.rs`, `ferrite-script/src/boa/structured.rs` | `storage.rs`, `structured_clone.rs` |
| MutationObserver | `mutation_observer.rs`, `ferrite-dom/src/document/observers.rs` | `mutation_observer.rs` |
| style, computed style, matchMedia | `cssom/`, `ferrite-css/src/cssom/` | `cssom.rs` |
| geometry, scrolling | `geometry/` | `geometry.rs` |
| APIs working together | | `web_apis.rs` |

Nothing is half done and nothing is unmerged. Pass 4 has not been started.

## 4. Bugs & open issues

No test fails on a quiet machine. `PROGRESS.md`, "Known issues and
constraints", has the rest; these matter for what comes next:

1. **A page can abort the whole browser (open, blocks scripting).** Boa
   recurses on the native stack in its parser, compiler and several built-ins;
   a stack overflow is not a panic, so `catch_unwind` does not help. Both of
   these abort the process (run on 2026-12-14): `let a=[];
   for(let i=0;i<1e6;i++)a=[a]; JSON.stringify(a)` and
   `new RegExp('a|'.repeat(110000))`. Source nesting
   is already rejected by the pre-scan (`ferrite-script/src/boa/nesting.rs`);
   structures built at run time are not. Options put to the owner:
   - **A** tabs in their own processes: contains every crash and allows
     killing a hung tab; needs IPC, shared memory for images, and a text
     system in the child process.
   - **B** depth guards patched into Boa: small, fixes the known recursions
     and the operand-stack leftovers, but only what we find; means carrying a
     fork through `[patch]`.
   - **C** both (recommended).
2. **No hang detection (open).** Limits are per loop (`Limits` in
   `ferrite-script/src/api.rs`: 2^28 iterations, 2,048 calls), so nested
   loops and loops inside Boa's natives do not end. The pre-scan bounds each
   regex literal, but compiling one cannot be interrupted and several add
   up. A hung script stalls only its own tab. Closing that tab only detaches
   its thread (`TabHandle::drop`), which keeps running: inside one process a
   watchdog can report a hang, not end it.
3. **`chrome_capture` stalled once (open, cause unconfirmed).** Symptom: a
   300 s wait for a frame, three times in one period, then 16 of 16 runs
   passed with the same binary. Suspected: GPUI stops drawing for a window
   that is hidden or on a locked screen.
4. **Wall-clock tests fail under load (accepted).** They pass when rerun on
   a quiet machine: `hostile_inputs_scale_linearly`,
   `hostile_sheets_scale_linearly`, ferrite-layout's `perf.rs`/`flex_perf.rs`/
   `text_perf.rs`, `many_semicolons_in_a_header_cost_linear_time` (100 ms
   limit, took 105 ms once), `iterating_a_large_select_scales_linearly`,
   `script_navigations_and_the_back_button_reach_listeners_and_the_ui`.
5. **Slow appends (open).** An `appendChild` chain to depth 20,000 takes
   5 s in a debug build; the cost is
   `Stylist::invalidate_children_change` → `invalidation::apply_unchanged` in
   `ferrite-css`.
6. **`Location` navigation** decides "replace because not loaded yet" from
   the trusted-listener check (`handling_user_input_event`), not from
   transient activation. Rarely visible.
7. **Windows was never run**, only type-checked (`docs/BUILDING-WINDOWS.md`),
   although it is the first-priority platform. Needs a Windows machine.

1,310 WPT reftests fail. The largest causes are features that are missing on
purpose so far: `display` values of CSS Grid Lanes, vertical writing modes,
`text-orientation`.

## 5. Fixes made (do not undo)

- **Headless pages stopped waiting with tasks still queued.**
  `has_runnable_work` (`script/scheduler.rs`) compared "now" for queued tasks
  with a clock reading taken before it. Read the clock after the wakeup. It
  showed only as a rare failure of `file_reader_reads_in_all_four_ways`.
- **`structuredClone` hung on some `Map`s and `Set`s.** Boa's
  `JsMap::for_each_native`/`JsSet::for_each_native` never return if an entry
  was deleted under a live iterator. `boa/structured.rs` walks
  `OrderedMap`/`OrderedSet` instead. Boa's `TryFromJs` for `HashMap` and
  `BTreeMap` has the same loop: do not use it.
- **`history.state` leaked to another origin** through redirects and
  in-flight traversals. History entries have a stable id, and a new document
  inherits state only from that entry and only without a redirect.
- **Address-bar spoofing.** A pending URL shows only for navigations started
  from the browser's UI (`NavigationStarted { browser_initiated }`); every
  navigation that ends without a document sends `DocumentUrlChanged`.
- **A page could cancel the user's navigation.** Script may replace it only
  with transient activation (5 s, HTML §6.4.2). A mouse `pointerup` is not a
  trigger, and starting a browser navigation clears the activation.
- **`pushState` reset scroll, title and icon,** because it was announced as
  `Committed`. Same-document changes have their own event.
- **One mouse Back click went back twice.** The window acts on the press; the
  engine only reports the button to the page.
- **Auto margins of grid items are free space, not content**
  (`content_block_size` in `ferrite-layout/src/flex/item.rs`); fragments now
  store used margins, so readers of `BoxFragment::margin` must think about
  `auto`.
- **`cssText` did not parse back to the same block.** Covered by the
  table-driven `ferrite-css/src/cssom/round_trip.rs`; add a row for every new
  shorthand.
- **Quadratic or unbounded work on hostile input** was removed from storage
  notices, observer queues, clone budgets, `scrollIntoView`, fieldsets and
  header lists. Keep the tests named `*_linear*` and `*_limit*`.

## 6. Decisions & rationale

- **Bindings live in `ferrite-engine`, not `ferrite-script`,** because they
  need the page synchronously. `ferrite-script` is only the contract
  (`ScriptEngine`, `Realm`) and the Boa backend; no Boa type leaves it, so the
  planned own JS engine stays a drop-in swap. A new `Realm` method must also
  be added to the fake realm in `crates/ferrite-engine/tests/scripts.rs`.
- **Shared page as `Rc<RefCell<Page>>`, never borrowed across a call into
  JavaScript.** Natives use `try_borrow` and throw, so a re-entrancy bug is a
  script error, not a panic.
- **What only the engine can do is recorded and carried out after the
  script** (`Engine::apply_script_requests`: scrolling, URL and history, then
  navigation). Rejected: calling the engine from natives (re-entrancy).
- **Mutation observers are queued at mutation time,** apart from the mutation
  journal, which merges changes and may overflow.
- **Structured clones are flat, handle-free tables with byte budgets,** so
  `history.state` outlives its realm and nothing recurses.
- **`WebStorage` is shared by all tabs through `EngineConfig`;** events go
  only to tabs of the same origin.
- **Removing one longhand of a `var()` shorthand writes
  `<longhand>: revert-layer`** behind it, because no CSS text says "except
  this one". It is not exact in every writing mode. The exact alternative,
  having the cascade read the `StyleDeclaration` instead of the attribute
  text, was too large for the benefit.
- **Missing features stay undefined** so feature detection works, and are
  reported to the compat log.

## 7. Research notes

- **Boa 0.22.0** (`~/.cargo/registry/src/*/boa_engine-0.22.0`):
  - A failed call leaves operands on the VM stack; the root cause is in
    `JsObject::call`/`construct` and `Script::evaluate`. Our guard frame
    (`ferrite-script/src/boa/guard.rs`) works around it.
  - Loop and recursion limits throw uncatchable errors and cover bytecode
    only, not natives.
  - `regress` builds and walks alternation as a right-nested chain, hence the
    stack overflow at about 110,000 alternatives, and copies the rest of a
    literal at every lookahead.
  - Where Boa reads `/` as a regex and a scanner reads a division is
    documented at the top of `boa/nesting.rs`.
- **GPUI** (Zed `610ea4b`):
  - macOS reports a swipe as `MouseDown(Navigate(..))` with no release
    (`gpui_macos/src/events.rs`).
  - Bubble listeners run in reverse paint order, so the content hears an
    event before the window root.
  - No blend modes, and HLSL compiles only on Windows.
- **Specs** that settled arguments: HTML §6.4.2 (activation), §7.4 (session
  history), §2.7 (structured clone); CSSOM §6.6–6.7 (declaration blocks); CSS
  Logical 1 §4 (logical and physical longhands); CSS Cascade 5
  (`revert-layer`); Fetch §4 (CORS, preflight); DOM §4.3 (observers).

## 8. Structure

```
crates/ferrite          binary, CLI, engine_config
crates/ferrite-ui       window and chrome; browser_window.rs, tab_model.rs
   │  EngineCommand ↓   ↑ EngineEvent   (ferrite-engine/src/messages.rs)
crates/ferrite-engine   tab.rs (engine thread) → engine.rs + engine/*.rs
   │                    page.rs + page/ (DOM, style, layout, resources)
   │                    script/ (event loop, parsing, bindings/)
   │                    headless.rs (HeadlessPage: tests, WPT, --screenshot)
   ├─ ferrite-script    api.rs (contract), boa/ (backend)
   ├─ ferrite-dom · ferrite-html · ferrite-xml · ferrite-css · ferrite-layout
   ├─ ferrite-paint → ferrite-compositor (software and GPUI backends)
   └─ ferrite-net · ferrite-store
tests/                  WPT and reftest runner: src/bin/wpt.rs, manifest.rs (discovery),
                        render.rs, runner.rs, pool.rs (workers), report.rs (baseline)
```

Each binding module has a `State`, held in `bindings/mod.rs`, and an
`install(realm)`. Files that many changes touch: `bindings/mod.rs`,
`engine.rs`, `bindings/events.rs`, `bindings/window.rs`. Test helpers are in
`crates/ferrite-engine/tests/js/mod.rs` (`page`, `eval`, `run_clean`,
`on_tab_thread`) and `common/` beside it.

## 9. How to work here

Rust 1.99.1 came from Homebrew's `rustup` and is not on `PATH`:

```bash
export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p ferrite-engine --test navigation      # one area
bash .claude/handoff/tier3.sh                       # everything, 10–20 minutes
cargo run -p ferrite -- https://example.com
cargo run -p ferrite -- --screenshot out.png --url https://example.com
cargo build --release -p ferrite-tests --bin wpt    # again after every engine change
target/release/wpt run css/css-grid                 # part of WPT; no path: everything, 5 s
cargo test --release --manifest-path fuzz/Cargo.toml  # replay fuzz findings (not in tier3.sh)
target/release/wpt show css/CSS2/borders/border-001.xht
target/release/wpt update-testing-md                # TESTING.md's section, from the last full run
```

`.claude/handoff/` is local (ignored through `.git/info/exclude`), so it is
missing from a fresh clone:
- `master-prompt.md`: the owner's specification.
- `worker-rules.md`: rules to name in every worker brief.
- `tier3.sh`: format, lint, tests, WPT, release build, Windows lint
  (`tier3.sh windows` for the last one only). Logs in `target/tier3/`.
- `winstub/`: check-only compiler stubs for the Windows lint.

Build `ferrite` and `wpt` with separate cargo commands; combined, only `wpt`
is built and `target/release/ferrite` goes stale.

Conventions: format and clippy clean at every commit; a commit per meaningful
step, ending with the co-author line the session's instructions give; cite
the spec section on non-trivial algorithms; WPT passes never silently regress
(baseline `tests/baselines/wpt-reftests.txt`, 7,255); update `PROGRESS.md`,
`TESTING.md` and `ARCHITECTURE.md` in the pass that changes them.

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
  in `Cargo.lock`. Not granted: the W3C XML suite, more WPT suites.
- Ask before deleting. Waiting for an answer: the crash-isolation choice and
  the XML suite.

Traps:
- `~/.claude/agents/worker.md` points to "Worker rules in CLAUDE.md", which
  does not exist. Put `.claude/handoff/worker-rules.md` in the brief.
- Never share one `CARGO_TARGET_DIR` between worktrees: cargo silently reuses
  another worktree's build of our crates. Clone the cache with `cp -cR` and
  `touch` the sources, as the worker rules say.
- 16 GB of memory is the limit, not the 10 cores: `CARGO_BUILD_JOBS=2` per
  worker.
- macOS 27.0.1 rounds window heights up to odd numbers, so window tests ask
  for 601 or 641.
- Looks wrong, is deliberate: `css_text()` writing `revert-layer`;
  `Back`/`Forward` doing nothing in `Engine::mouse_down`; the `fetch.rs` test
  helper accepting network errors on the console at any time.
- `HeadlessPage::evaluate_script` also waits for what the script started, so a
  fast network answer can arrive before it returns.

## 11. Efficiency notes

Cost time:
- **Pass 3 was too big** (nine areas, about four times the planned length).
  Its review rounds found 59 + 9, 14, 5 and 4 real defects. Keep a pass to
  three to five areas and stop re-reviewing when only low findings are left.
- `cargo test --workspace` takes about 5.5 minutes. The slow binaries are
  `fetch` (40 s), `ferrite-dom`'s unit tests (39 s) and `boa_nesting` (23 s).
  During work, run only the crate and test file you touched.
- Disk scans (`du` over the worktrees) or parallel builds during a test run
  make the wall-clock tests fail.
- zsh does not split `$VAR` into words, so `for f in $FILES` runs once. Use
  an array. macOS has no `timeout`.
- Do not wait with `until ! pgrep -f '<command>'`: the loop's own text
  contains the command, so two such loops wait for each other for ever (two
  ran for 15 hours). Start the command in the background and use its
  completion notice. Before ending a session, look for leftover shells.
- Old worktrees fill the disk: 22 of them held about 70 GB. Remove a pass's
  worktrees once they are merged (ask first).
- Piped cargo commands hide the exit code: search the log for `FAILED` and
  `error`.
- A test that fails once and then passes is not always load. Three full runs
  in a row each lost a different test: one to a wrong test helper, one to
  load, one to a real event loop bug. Read the assertion before rerunning.

Worked well:
- One reviewer per area, then a second agent that tries to refute each
  finding. Nearly everything that survived was real.
- Running each new test against the old code before trusting it.
- Settling shared interfaces before starting workers, so branches merged with
  almost no conflicts.
- Letting an agent without the conversation check this file against the code:
  it found 11 wrong or misleading statements.

## 12. Current state check

Checked 2026-12-14, macOS arm64, Rust 1.99.1.

- **Branch:** `main`, ahead of `m4-pass3` by docs only. `m4-pass3` and
  `m4-pass2-integration` are merged leftovers; no worktrees remain. There is
  no remote; nothing has been pushed.
- **Last commits:** `34adfa6d` (last code change), `d10aeddb` (docs and
  `fuzz/Cargo.lock`), `3df6c836` (`PROGRESS.md`), then this file.
- **Uncommitted changes:** none. No stashes.
- **Results at `34adfa6d`:**

| Check | Result |
|---|---|
| fmt; clippy for the workspace and for `gpui-capture` | clean |
| `cargo test --workspace`, twice in a row | 2,651 passed, 0 failed, 36 ignored each time |
| WPT (9,135 tests) | 7,255 pass, 1,310 fail, 570 not run, no crash or timeout; unchanged |
| Fuzz regressions and seeds | pass; no new fuzzing campaign in this pass |
| Release build of `ferrite` | builds; not started by hand in this check |
| Windows x64 and ARM64 | type-check only; never run on Windows |

The last four fixes (`48eccbf9`, `34adfa6d`) have tests but no second review.
