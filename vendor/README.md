# Vendored crates

`boa_engine` and `boa_string` 0.22.0, and `regress` 0.12.0, Boa's regular
expression engine, from crates.io, used through `[patch.crates-io]` in the
root `Cargo.toml`. `fuzz/` is a workspace of its own, which that table does
not reach; no fuzz target depends on Boa. One that does needs the same table
in `fuzz/Cargo.toml`.

Boa is licensed "Unlicense OR MIT" (the `license` field of each
`Cargo.toml`); the published packages contain no separate licence files. Its
authors and repository are named in the same files. `regress` is licensed
"MIT OR Apache-2.0"; its licence files are in the copy.

Left out of the copies: `benches/`, `tests/` (integration tests), the
`[[test]]`, `[[bench]]` and `[dev-dependencies]` tables that went with them,
`Cargo.lock`, `Cargo.toml.orig`, `.cargo_vcs_info.json`, `.cargo-ok`, and
`perf.md` of `regress`.

`vendor/` is not part of the workspace: `cargo fmt` leaves it alone
(`rustfmt.toml`), and so do `cargo clippy --workspace` and
`cargo test --workspace`.

## Why a patch

Native stack overflow and a failed allocation abort the process. In Boa
0.22 a page script can cause both: many built-ins and object operations
recurse over structures that the script builds, without a limit, and some
allocate room for a length that the script only writes down. The patch makes
them throw.

## The changes

Every change is marked `// FERRITE:` with the reason (`grep -rn FERRITE
vendor`).

### The native stack limit

- `vm/runtime_limits.rs`: `RuntimeLimits::native_stack_limit`, the lowest
  stack address scripts may reach (0, the default, is no limit),
  `regexp_alternatives_limit` and `json_nesting_limit`; `initial_capacity`, for vectors whose length
  a script chooses.
- `vm/mod.rs`: `Context::remaining_native_stack` (public) and
  `check_native_stack`, which compares the address of a local with the
  limit. It runs in `check_runtime_limits`, so on every [[Call]] and
  [[Construct]].
- `object/internal_methods/mod.rs`: it also runs in the four dispatchers
  `__get__`, `__try_get__`, `__has_property__` and `__set__`. Every other
  recursion (prototype chains, proxies, `JSON`, `flat`, `instanceof`, …)
  passes through one of these at each level.
- `builtins/eval/mod.rs`: direct `eval` is neither a call nor a property
  access, so `perform_eval` checks the limits itself.
- `error/mod.rs`, `vm/mod.rs`: exceeding the native stack limit or the
  recursion limit is a RangeError "Maximum call stack size exceeded" that
  scripts can catch, as in browsers (upstream: an uncatchable
  `RuntimeLimitError::Recursion`). `From<PanicError>` passes this error on
  where an operation "cannot fail" (`js_expect`).

### Errors in places that had none

- `builtins/function/mod.rs`, `native_function/mod.rs` (`function_call`,
  `function_construct`, `native_function_construct`): pop the operands when
  a call is refused.
- `object/operations.rs` (`call`, `construct`), `vm/mod.rs`
  (`handle_throw`): truncate the value stack after an exception. Upstream
  leaves the values of the frames that the exception left. They misaligned
  the caller's operands (`f(1, new Promise(() => g()), 2)` where `g` calls
  something that throws) and added up in a loop that catches exceptions.
- `builtins/async_generator/mod.rs` (`resume`),
  `builtins/iterable/async_from_sync_iterator.rs` (`create`, and its two
  callers), `vm/opcode/call/mod.rs` (`ImportCall`): an error instead of a
  panic. (`vm/completion_record.rs`: a method this leaves unused.)

### Recursion that does not go through a check

- `object/operations.rs`: `is_array_abstract` and `get_function_realm` are
  loops.
- `builtins/async_generator/mod.rs`: `await_return` reports whether the
  generator waits, and `drain_queue` loops (they called each other).
- `builtins/function/mod.rs`: the "is not a function" errors of `call` and
  `apply` name the type of the value instead of displaying it;
  `value/display/`: displaying a value stops at 16 levels.
- `builtins/eval/mod.rs`: at most 1,000 scopes around a direct eval. Boa
  walks and drops the chain of scopes by recursing.
- `builtins/regexp/mod.rs`: `regexp_alternatives_limit`, since `regress`
  recurses once per alternative.
- `builtins/json/mod.rs`: `json_nesting_limit`, since `JSON.parse` has the
  text parsed and compiled as a script, about 30 KiB of stack per level.
- `boa_string/src/vtable/slice.rs`: a slice of a slice keeps the string
  itself, not the slice, so that chains of slices are not dropped by
  recursing.

### Allocations

- `initial_capacity` instead of the length: `builtins/array/mod.rs` (join,
  toLocaleString, sort), `builtins/json/mod.rs`,
  `builtins/typed_array/builtin.rs`, `object/operations.rs`
  (`create_list_from_array_like`, which also refuses more than 2^24
  elements), `value/conversions/`, `error/mod.rs`.
- `builtins/string/mod.rs`: the longest string is 2^29 - 24 code units, as
  in V8 (upstream: 2^32 - 1). `check_length` and `concat_checked` throw the
  RangeError. `boa_string/src/lib.rs`: the backstop, a panic (which unwinds)
  at 2^32.
- `native_function/mod.rs` (`native_function_call`): no native returns a
  longer string. Built-ins, getters, the traps of native proxies and the
  functions of the host all pass here, so no result can be fed back and grow
  without end, whatever built it.
- Before that, whatever can make a string longer by more than a constant
  factor counts while it builds: `+`, templates, `concat`, `join`,
  `toLocaleString`, `repeat`, `padStart`, `padEnd`, `replace`, `replaceAll`,
  `String.raw`, `JSON.stringify`. So do those whose factor is large or whose
  intermediate results are: `encodeURI`, `escape`, `RegExp.escape`,
  `normalize` (up to 18 times), `toUpperCase` (3), `anchor` and its like,
  `toString` of errors and regular expressions.
- `builtins/json/mod.rs`: `JSON.stringify` builds one buffer instead of a
  string for every level, and counts separators and indentation, too. An
  array whose brackets and commas alone are too long is refused at once.
- `bigint.rs`: shifts and multiplication have the limit that `pow` has; a
  shifted zero is zero, whatever the distance.
- `vm/shadow_stack.rs`: `Error.stack` cuts the names of functions (1,024
  code units) and paths (65,536), which it repeats for every frame.
- `builtins/regexp/mod.rs`: a pattern has at most 2^20 code units.
- `regress/src/classicalbacktrack.rs`: a match keeps at most 15 million
  entries for backtracking (600 MB), then `Matches::try_next`
  (`regress/src/exec.rs`) is an error, and `builtins/regexp/mod.rs` throws a
  RangeError. A loop adds entries in every iteration, also where it reads no
  character (`/(?:()){4294967295}x/`), so the length of the subject does not
  bound them. The check is in `run_loop`, the only way back in a program.

## What the patch does not cover

- Memory as such. Boa has no heap limit: a script can still fill the memory
  with many objects of any kind.
- Modules. Loading, linking and evaluating modules recurses along the
  import graph and along chains of `export * from`, in seven functions of
  `module/source.rs`, mostly unchecked; a chain can be extended one
  `import()` at a time. Ferrite loads no modules (`IdleModuleLoader`).
  **A module loader must limit the number of modules per realm** (or make
  those functions loops) before it loads the first one.
- The `experimental` feature, which Ferrite does not enable. Its
  `ArrayBuffer.prototype.transfer` allocates a length that a script chooses,
  and it has calls of `expect` that fail at the native stack limit
  (`Promise.allKeyed`).
- Constant factors: strings and buffers of the greatest length are still
  large, and some built-ins take several times as much (the keys of a
  string object, 16 bytes for each character; a pattern of `RegExp`, about
  100 for each, 2,700 for `\p{L}`).
- Time. A regular expression can take exponential time.
- The parser and compiler, which recurse over source text. The embedder
  bounds its nesting before Boa sees it
  (`crates/ferrite-script/src/boa/nesting.rs`).

## Moving to a new Boa version

1. Commit unmodified copies of the new `boa_engine`, `boa_string` and the
   `regress` they ask for, with the same files left out, and change nothing
   else.
2. `git diff <commit of the old unmodified copies> -- vendor` is the patch.
   Apply it (`git apply --3way`), and drop what upstream has fixed.
3. Look for new recursion and new allocations: calls of
   `self.__*__`-style internal methods that bypass the four dispatchers,
   functions that take no `Context` and call themselves, `assert!` and
   `expect` on results that can now be errors (`grep -n "\.expect("`),
   `with_capacity` and `reserve`, and new built-ins whose result is longer
   than their input.
4. `regress` may have changed: measure the stack an alternative takes
   (`ALTERNATIVE_STACK` in `nesting.rs`), and a level of JSON
   (`JSON_LEVEL_STACK`).
5. Run `cargo test -p ferrite-script -p ferrite-engine --test hostile_stack`
   in debug and release (an overflow aborts the test process), and
   `boa_speed` in `crates/ferrite-script/tests/` before and after.
