//! The Boa backend: [`BoaEngine`] implements the engine-neutral contract
//! ([`crate::api`]) on Boa.
//!
//! Layout:
//! - [`realm`]: the [`Realm`] implementation. It is written once, over a
//!   `BorrowMut<Context>`: the owning realm handed to the host holds the
//!   [`Context`]; natives get a view over the `&mut Context` Boa passes them
//!   — the same realm, re-entrantly.
//! - [`state`]: the per-realm state both of those see (interface table,
//!   embedder data, the microtask queue, unhandled rejections), reachable
//!   from the [`Context`] because it *is* the context's job executor and
//!   host hooks (ECMA-262 §9.5 Jobs, §27.2.1.9 HostPromiseRejectionTracker).
//! - [`convert`]: [`crate::Value`] ⇄ `JsValue`, thrown values ⇄ `JsError`.
//! - [`interfaces`]: native functions, WebIDL interface objects and
//!   platform objects (WebIDL §3.7).
//! - [`legacy`]: legacy platform objects (WebIDL §3.9), as proxies whose
//!   traps run WebIDL's internal methods.
//! - [`jobs`]: the microtask checkpoint (HTML §8.1.4.4).
//! - [`errors`]: error reports (HTML §8.1.4.7).
//! - [`guard`]: the guard frame every host → JavaScript entry runs in, so
//!   that a failing entry cannot leave values on Boa's value stack.
//! - [`props`]: property reads that run no script (fast paths, error
//!   reports, the console).
//! - [`structured`]: built-in objects for the host's structured clone.
//! - [`nesting`]: the pre-parse nesting bound that keeps Boa's recursive
//!   parser and compiler from overflowing the tab thread's stack.

mod convert;
mod errors;
mod guard;
mod interfaces;
mod jobs;
mod legacy;
mod nesting;
mod props;
mod realm;
mod state;
mod structured;

use std::borrow::{Borrow, BorrowMut};
use std::rc::Rc;

use boa_engine::Context;
use boa_engine::context::ContextBuilder;
use boa_engine::module::IdleModuleLoader;

use crate::api::{Realm, RealmOptions, ScriptEngine};

use self::realm::BoaRealm;
use self::state::Shared;

/// The Boa JavaScript engine (a stateless, `Send + Sync` realm factory).
#[derive(Clone, Copy, Debug, Default)]
pub struct BoaEngine;

impl BoaEngine {
    pub fn new() -> Self {
        Self
    }
}

impl ScriptEngine for BoaEngine {
    fn name(&self) -> &'static str {
        "boa"
    }

    fn new_realm(&self, options: &RealmOptions) -> Box<dyn Realm> {
        Box::new(BoaRealm::new(new_context(options)))
    }
}

/// Build the [`Context`] for one realm: our job executor and host hooks
/// (both the realm's [`Shared`] state), no module loading (classic scripts
/// only; the default loader would read modules from the working directory),
/// and the [`crate::Limits`] as Boa runtime limits.
fn new_context(options: &RealmOptions) -> OwnedContext {
    let shared = Rc::new(Shared::default());
    let built = ContextBuilder::new()
        .job_executor(Rc::clone(&shared))
        .host_hooks(Rc::clone(&shared))
        .module_loader(Rc::new(IdleModuleLoader))
        .build();
    #[allow(
        clippy::expect_used,
        reason = "invariant: ContextBuilder::build fails only for contexts that can block \
                  (Atomics.wait) while another context exists, or for the `intl` feature \
                  without a data provider; we request neither"
    )]
    let mut context = built.expect("a non-blocking Boa context without Intl always builds");

    let limits = options.limits;
    let runtime = context.runtime_limits_mut();
    runtime.set_loop_iteration_limit(limits.loop_iterations);
    runtime.set_recursion_limit(limits.recursion);
    runtime.set_stack_size_limit(limits.stack_size);

    shared.capture_originals(&mut context);
    OwnedContext(context)
}

/// The context owned by the realm handed to the host. Dropping it tears the
/// realm's [`Shared`] state down first, which breaks reference cycles that
/// run through host data (see [`state::Shared::teardown`]).
pub(crate) struct OwnedContext(Context);

impl Borrow<Context> for OwnedContext {
    fn borrow(&self) -> &Context {
        &self.0
    }
}

impl BorrowMut<Context> for OwnedContext {
    fn borrow_mut(&mut self) -> &mut Context {
        &mut self.0
    }
}

impl Drop for OwnedContext {
    fn drop(&mut self) {
        state::shared(&self.0).teardown();
    }
}
