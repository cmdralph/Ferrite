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

- `vm/mod.rs` (`handle_exception_at`): a handler is entered with nothing on
  the value stack above the frame's registers. Upstream leaves the operands
  that were pending (also those of a call that is refused) and the values of
  the frames that the exception left. They added up in a loop that catches
  exceptions, until the value stack was full, which scripts cannot catch, and
  they could be taken for the value of a `return`. This relies on the
  bytecompiler: **no operand may be in use across a handler.** `try`,
  `for`-`of` and function bodies are statements, which have no operands
  pending; array patterns, the only handlers inside expressions, always throw
  again. The value of a `return`, which upstream keeps on the stack while
  `finally` blocks run, is in a register of each `finally` block.
- `object/operations.rs` (`call`, `construct`): truncate the value stack
  after an exception, for natives that handle it and return. The leftovers
  misaligned the caller's operands (`f(1, new Promise(() => g()), 2)` where
  `g` calls something that throws).
- `builtins/async_generator/mod.rs` (`resume`),
  `builtins/iterable/async_from_sync_iterator.rs` (`create`, and its two
  callers), `vm/opcode/call/mod.rs` (`ImportCall`): an error instead of a
  panic. (`vm/completion_record.rs`: a method this leaves unused.)
- `builtins/async_generator/mod.rs`: a generator that a runtime limit ends
  settles its requests in a promise job (`drain_later_if_refused`), and
  `complete_step` keeps a request whose promise it could not settle.
  Otherwise the generator's promises never settle.

### Iterators and `finally` blocks

Upstream closes the iterators of all loops that a `return()` leaves at once,
before the `finally` blocks inside them, forgets others, and then panics
("iterator stack should have at least an iterator") or closes the wrong one.
The rule here: **each loop or array pattern closes its own iterator when
control leaves it**, so that closes and `finally` blocks run from the inside
out, as ECMA-262 orders them (§14.7.5.7, §14.15.3, §7.4.11).

- `vm/code_block.rs` (`Handler::iterator_count`), `vm/mod.rs`
  (`handle_exception_at`), `bytecompiler/mod.rs`
  (`current_open_iterators_count`): a handler knows how many iterators of its
  frame are open where its range begins, and drops the others. What throws
  (`next()` in a pattern, the head of a `for`-`in`) need not clean up.
- `bytecompiler/utils.rs` (`close_iterator_and_rethrow`, in place of
  `close_active_iterators`): the handler of a `for`-`of` loop and of an array
  pattern, for exceptions and for `return()`.
- `bytecompiler/jump_control.rs` (`jump_record_actions`, in place of three
  copies): what `break`, `continue` and `return` do on their way: `finally`
  blocks, and closes behind the end of each loop, where its own handler does
  not see their exceptions. The index into the jump table of a `finally`
  block is known only when the jump is performed there; upstream takes
  another jump's.
- `bytecompiler/statement/try.rs`: one form of `finally` for `try` with and
  without `catch`. It takes the exception out of the VM
  (`pending_exception`) and the value of a `return()` out of the accumulator,
  which a later `return()` or the end of the function would take for theirs.
- `bytecompiler/expression/mod.rs`: `return()` at a `yield*` goes through the
  handlers, as at a `yield`.
- `vm/opcode/iteration/iterator.rs`: an iterator stays open in the VM if
  `next()` or `value` throws, and one that is done is not stepped again
  (`const [a, b] = …`, §8.6.2); a `for`-`in` loop closes
  none (an `Object.prototype.return` of the page was called).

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
- `builtins/json/mod.rs`: `JSON.stringify` writes all levels into one buffer
  (upstream: a string for every level, and one for its indentation), whose
  length is checked as it grows. An array whose brackets and commas alone are
  too long for what is left is refused at once.
- `vm/mod.rs` (`unfinished_strings`): the calls of `JSON.stringify` and
  `Array.prototype.toLocaleString` that are active at one time count
  together, so nested arrays, `toJSON` methods and getters cannot have each
  level hold a long string of its own.
- `builtins/array/mod.rs` (`join`): concatenates its list every 65,536
  entries. An entry takes 32 bytes and can be a separator of one character,
  so the longest string took 17.7 GB (now 1.2).
- `bigint.rs`: shifts and multiplication have the limit that `pow` has; a
  shifted zero is zero, whatever the distance.
- `vm/shadow_stack.rs`: `Error.stack` cuts the names of functions (1,024
  code units) and paths (65,536), which it repeats for every frame.
- `builtins/regexp/mod.rs`: a pattern that is compiled has at most 2^20 code
  units. This is too late for literals, which Boa's lexer has `regress`
  validate: `crates/ferrite-script/src/boa/nesting.rs` refuses those of more
  than 2^23 before Boa sees the source.
- `regress/src/classicalbacktrack.rs`: a match keeps at most 15 million
  entries for backtracking (600 MB), then `Matches::try_next`
  (`regress/src/exec.rs`) is an error, and `builtins/regexp/mod.rs` throws a
  RangeError. A loop adds entries in every iteration, also where it reads no
  character (`/(?:()){4294967295}x/`), so the length of the subject does not
  bound them. The check is in `run_loop`, the only way back in a program.

### Panics of built-ins

A panic ends the page. `no_builtin_panics` in
`crates/ferrite-script/tests/boa_patches.rs` calls the functions of the
standard library with arguments that change the receiver.

- `builtins/temporal/`: `copy_of` in `mod.rs` replaces every
  `JsObject::downcast_ref`, whose borrow was held while arguments and options
  were converted, which runs page code. A mechanical replacement: in a new
  version, do it again instead of merging.
- `builtins/dataview/mod.rs` (`get_view_value`, `set_view_value`): the same.
- `builtins/array_buffer/mod.rs` (`slice`): copies what is left if page code
  shrinks the buffer during the call.
- `builtins/object/mod.rs` (`__lookupSetter__`): an accessor may have no
  [[Set]] field.
- `builtins/typed_array/builtin.rs` (`filter`): a TypeError, not an engine
  error, if the callback shrinks the buffer of a BigInt array.

## What the patch does not cover

- Memory as such. Boa has no heap limit: a script can still fill the memory
  with many objects of any kind.
- What other built-ins hold while page code runs inside them (the result so
  far of `replace` with a function, `String.raw`, `join`): each call is
  bounded, the calls around it do not count.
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
  large, and some built-ins take several times as much, up to several GB in
  one call near the limit (`encodeURIComponent`: 2.7 GB; the keys of a string
  object, 16 bytes for each character; a pattern of `RegExp`, about 100 for
  each, 2,700 for `\p{L}`).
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
   than their input. New `push_handler` calls in the bytecompiler, and new
   values that it leaves on the value stack across statements (see
   `handle_exception_at`).
4. `regress` may have changed: measure the stack an alternative takes
   (`ALTERNATIVE_STACK` in `nesting.rs`), and a level of JSON
   (`JSON_LEVEL_STACK`).
5. Run `cargo test -p ferrite-script -p ferrite-engine --test hostile_stack`
   in debug and release (an overflow aborts the test process), then all of
   `cargo test -p ferrite-script`, which includes `boa_patches`, and
   `boa_speed` in `crates/ferrite-script/tests/` before and after.
