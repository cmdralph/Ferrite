//! The guard frame: how host → JavaScript entries keep Boa's value stack
//! aligned.
//!
//! Boa keeps the operands of every frame on one value stack. When a call
//! fails, the failing frame's unwinding normally truncates what it pushed,
//! but not always:
//! - a callee that fails before it runs (a class constructor called
//!   without `new`, a revoked proxy, a throwing `apply` trap getter, a
//!   runtime limit checked on entry) leaves the `this` value, the function
//!   and the arguments its caller pushed;
//! - an uncatchable runtime-limit error (loop iterations, value stack size)
//!   unwinds only to the nearest frame a host call created,
//!   and leaves that frame's whole region (prologue, arguments, registers,
//!   pending operands).
//!
//! Inside bytecode, such leftovers are cleared when the enclosing frame
//! returns. A host entry made from Rust has no enclosing frame of its own:
//! a native that reports a listener's exception and returns normally hands
//! the leftovers to the calling script, whose operands are then misaligned
//! (an outer call in progress pops the wrong function and arguments), and
//! an entry from the event loop (a timer, a promise job) leaves them at the
//! base of the stack for the realm's lifetime, until every call fails on
//! the value stack size limit.
//!
//! So each host entry that can run page code runs its Rust work from a
//! native ([`run`]) called by a strict JavaScript function: the guard
//! frame. What the work leaves on the value stack lies above the guard's
//! frame, and the guard always returns normally, so its return truncates
//! the stack to where it started (Boa's `handle_return`), for catchable
//! and uncatchable errors alike. The work's real outcome — a value, or an
//! error, uncatchable ones included — travels back through Rust
//! ([`guarded`]) and is returned unchanged.
//!
//! The guard itself must not be refused. Boa checks the recursion, value
//! stack and native stack limits when the guard frame is entered and again when it calls
//! [`run`]; a refusal there would leave the guard's own frame region behind.
//! Boa's counters (frames plus nested host calls, the value stack length)
//! are private, so [`headroom`] asks Boa: it calls a native that does
//! nothing with the limits lowered by what the guard needs. A native call
//! pops its operands before Boa checks the limits, so the probe leaves
//! nothing behind, whatever the answer. An entry the probe refuses fails
//! with Boa's own limit error and pushes nothing.
//!
//! The residual case: should the guard be refused anyway (the margins below
//! wrong for some future Boa), the work does not run, the entry fails with
//! Boa's limit error, and the guard's frame region — a few values — stays
//! on the stack.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use boa_engine::object::FunctionObjectBuilder;
use boa_engine::{Context, JsObject, JsResult, JsValue, NativeFunction, Source};

use super::convert::{js_string, stack_overflow};
use super::state::shared;

/// The source name of the guard frame, and the name of [`run`]: frames
/// carrying it are the host's, and error reports leave them out
/// ([`super::errors`]).
pub(crate) const HOST_FRAME: &str = "ferrite:host";

/// Recursion units the guard needs: its own frame and the host call that
/// entered it, both counted when it calls [`run`].
const GUARD_DEPTH: usize = 2;

/// Value stack slots the guard may use before [`run`] runs (its `this`
/// and function, its registers and the operands of the call to [`run`]);
/// the guard needs a handful.
const GUARD_VALUES: usize = 64;

/// Native stack, in bytes, that the last check on the way into [`run`] (the
/// guard frame's interpreter loop and the call it makes) may need beyond
/// the probe's: measured in a dev build, 200 bytes. (Dev builds optimize
/// Boa too.)
const GUARD_STACK: usize = 64 << 10;

/// Value stack slots a host construction of a native constructor pushes
/// before Boa checks the limits (`undefined`, the constructor, a few
/// arguments, the new target). Boa checks them *before* it takes those
/// operands off the stack, so constructing at the limit would leave them
/// behind; [`headroom`] for this many slots is checked first.
pub(crate) const CONSTRUCT_VALUES: usize = 8;

/// Rust work waiting for [`run`].
pub(crate) type GuardedWork = Box<dyn FnOnce(&mut Context)>;

/// The realm's guard frame and headroom probe.
#[derive(Clone)]
pub(crate) struct Guard {
    /// `function () { run(); }`, strict, closing over [`run`].
    frame: JsObject,
    /// A native function that does nothing ([`headroom`]).
    probe: JsObject,
}

/// Create the guard of a fresh context. `None` if Boa fails to compile it
/// (it cannot, short of running out of memory); host entries then run
/// unguarded.
pub(crate) fn create(context: &mut Context) -> Option<Guard> {
    const SOURCE: &str = "(function (run) {\n\
        'use strict';\n\
        return function () { run(); };\n\
    })";
    let run = FunctionObjectBuilder::new(context.realm(), NativeFunction::from_fn_ptr(run))
        .name(js_string(HOST_FRAME))
        .length(0)
        .build();
    let probe = FunctionObjectBuilder::new(context.realm(), NativeFunction::from_fn_ptr(nothing))
        .name(js_string(HOST_FRAME))
        .length(0)
        .build();
    let source = Source::from_bytes(SOURCE).with_path(Path::new(HOST_FRAME));
    let factory = context.eval(source).ok()?.as_callable()?;
    let frame = factory
        .call(&JsValue::undefined(), &[run.into()], context)
        .ok()?
        .as_callable()?;
    Some(Guard {
        frame,
        probe: probe.into(),
    })
}

/// The native the guard frame calls: run the innermost pending work.
fn run(_: &JsValue, _: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    if let Some(work) = shared(context).pop_guarded() {
        work(context);
    }
    Ok(JsValue::undefined())
}

/// The headroom probe.
fn nothing(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::undefined())
}

/// Fail with Boa's limit error unless `depth` more recursion units and
/// `values` more value stack slots are available, and the native stack the
/// guard needs: Boa's own check, run by
/// calling the probe with the limits lowered by that much. Leaves nothing
/// on the value stack either way.
pub(crate) fn headroom(context: &mut Context, depth: usize, values: usize) -> JsResult<()> {
    let Some(guard) = shared(context).guard() else {
        return Ok(());
    };
    let limits = context.runtime_limits();
    let mut lowered = limits;
    lowered.set_recursion_limit(limits.recursion_limit().saturating_sub(depth));
    lowered.set_stack_size_limit(limits.stack_size_limit().saturating_sub(values));
    if limits.native_stack_limit() != 0 {
        // The stack grows down: a higher address is less stack.
        lowered.set_native_stack_limit(limits.native_stack_limit().saturating_add(GUARD_STACK));
    }
    context.set_runtime_limits(lowered);
    let probed = guard.probe.call(&JsValue::undefined(), &[], context);
    context.set_runtime_limits(limits);
    probed.map(drop)
}

/// Run `work` inside the guard frame and return its outcome unchanged.
///
/// Fails with Boa's limit error, without running `work`, when the guard
/// cannot be entered ([`headroom`]). Without a guard (a context this
/// backend did not set up), `work` runs directly.
pub(crate) fn guarded<T: 'static>(
    context: &mut Context,
    work: impl FnOnce(&mut Context) -> JsResult<T> + 'static,
) -> JsResult<T> {
    let state = shared(context);
    let Some(guard) = state.guard() else {
        return work(context);
    };
    headroom(context, GUARD_DEPTH, GUARD_VALUES)?;
    let outcome: Rc<RefCell<Option<JsResult<T>>>> = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&outcome);
    state.push_guarded(Box::new(move |context: &mut Context| {
        let result = work(context);
        *slot.borrow_mut() = Some(result);
    }));
    let entered = guard.frame.call(&JsValue::undefined(), &[], context);
    let result = outcome.borrow_mut().take();
    match result {
        Some(result) => result,
        None => {
            // The residual case: refused before `run`, so the work is still
            // the innermost pending one.
            drop(state.pop_guarded());
            Err(entered.err().unwrap_or_else(|| stack_overflow()))
        }
    }
}
