//! Helpers shared by the Boa backend integration tests.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use ferrite_script::{
    BoaEngine, Limits, Realm, RealmOptions, ScriptEngine, ScriptOrigin, Throw, Value,
};

/// The stack size of a tab's engine thread.
pub const TAB_STACK: usize = 32 << 20;

/// What a tab lets scripts use of it.
pub const TAB_NATIVE_STACK: usize = TAB_STACK / 2;

/// The name of the threads of [`on_tab_thread`].
const TAB_THREAD: &str = "tab";

/// A realm with the limits of a tab on a tab's thread, and the default ones
/// elsewhere (the test threads have 2 MiB of stack).
pub fn realm() -> Box<dyn Realm> {
    let mut limits = Limits::default();
    if std::thread::current().name() == Some(TAB_THREAD) {
        limits.native_stack = TAB_NATIVE_STACK;
    }
    realm_with_limits(limits)
}

pub fn realm_with_limits(limits: Limits) -> Box<dyn Realm> {
    BoaEngine.new_realm(&RealmOptions { limits })
}

/// Evaluate `src`, panicking with the error report if it throws.
pub fn eval(realm: &mut dyn Realm, src: &str) -> Value {
    match realm.eval_script(src, &ScriptOrigin::new("test.js")) {
        Ok(v) => v,
        Err(thrown) => panic!("script threw: {:?}", realm.error_report(&thrown)),
    }
}

/// Evaluate `src`, expecting it to throw.
pub fn eval_err(realm: &mut dyn Realm, src: &str) -> Throw {
    match realm.eval_script(src, &ScriptOrigin::new("test.js")) {
        Ok(v) => panic!("script did not throw; returned {v:?}"),
        Err(thrown) => thrown,
    }
}

/// The error report message of what `src` throws.
pub fn eval_err_message(realm: &mut dyn Realm, src: &str) -> String {
    let thrown = eval_err(realm, src);
    realm.error_report(&thrown).message
}

pub fn eval_bool(realm: &mut dyn Realm, src: &str) -> bool {
    match eval(realm, src) {
        Value::Bool(b) => b,
        other => panic!("{src} returned {other:?}, not a boolean"),
    }
}

pub fn eval_str(realm: &mut dyn Realm, src: &str) -> String {
    match eval(realm, src) {
        Value::String(s) => s,
        other => panic!("{src} returned {other:?}, not a string"),
    }
}

pub fn eval_num(realm: &mut dyn Realm, src: &str) -> f64 {
    match eval(realm, src) {
        Value::Number(n) => n,
        other => panic!("{src} returned {other:?}, not a number"),
    }
}

/// Run `f` on a thread with a tab thread's stack.
pub fn on_tab_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .name(TAB_THREAD.to_string())
        .stack_size(TAB_STACK)
        .spawn(f)
        .expect("spawn tab thread")
        .join()
        .expect("tab thread panicked")
}
