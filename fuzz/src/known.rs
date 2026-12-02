//! Reported-but-unfixed bugs that the harnesses step around, so a fuzzing
//! campaign can keep exploring instead of re-finding the same crash.
//!
//! Each known bug has an id listed in `regressions/README.md` together with
//! its reproducer. Harnesses guard the triggering check with
//! [`tolerated`]; in *strict* mode nothing is tolerated and the reproducers
//! fail again. Strict mode is on when the environment variable
//! `FERRITE_FUZZ_STRICT` is set to anything but `0` (for fuzz runs) or when
//! a test calls [`set_strict`] (the regression replay does). Once a bug is
//! fixed, delete its id from [`KNOWN`] and the guard around its check.

use std::cell::Cell;

/// Ids of the bugs currently tolerated in non-strict mode.
pub const KNOWN: &[&str] = &[];

thread_local! {
    /// 0 = not decided yet, 1 = lenient, 2 = strict. Per thread, so tests
    /// running in parallel can use different modes.
    static MODE: Cell<u8> = const { Cell::new(0) };
}

/// Forces strict (`true`) or lenient (`false`) mode on this thread.
pub fn set_strict(strict: bool) {
    MODE.with(|m| m.set(if strict { 2 } else { 1 }));
}

/// Whether strict mode is on.
pub fn strict() -> bool {
    match MODE.with(Cell::get) {
        0 => {
            let strict = std::env::var_os("FERRITE_FUZZ_STRICT").is_some_and(|v| v != "0");
            set_strict(strict);
            strict
        }
        mode => mode == 2,
    }
}

/// Whether the harness should step around known bug `id` (lenient mode and
/// the id is listed in [`KNOWN`]).
pub fn tolerated(id: &str) -> bool {
    !strict() && KNOWN.contains(&id)
}
