//! The microtask checkpoint (HTML §8.1.4.4 "perform a microtask
//! checkpoint"): run the realm's one FIFO queue — promise jobs (ECMA-262
//! §27.2.2) and host microtasks alike — until it is empty.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll, Waker};

use boa_engine::job::NativeAsyncJob;
use boa_engine::{Context, JsValue};

use crate::api::Throw;

use super::convert::js_to_throw;
use super::realm::BoaRealm;
use super::state::{Pending, shared};

/// Run queued jobs until the queue is empty, including jobs queued while
/// running. Exceptions escaping promise jobs and `queueMicrotask` callbacks
/// are collected, not propagated: one failing job does not stop the others.
pub(crate) fn drain(context: &mut Context) -> Vec<Throw> {
    let state = shared(context);
    let mut escaped = Vec::new();
    while let Some(job) = state.dequeue() {
        let result = match job {
            Pending::Promise(job) => job.call(context).map(drop),
            Pending::Generic(job) => job.call(context).map(drop),
            Pending::Async(job) => poll_once(job, context),
            Pending::Callback(callback) => {
                callback.call(&JsValue::undefined(), &[], context).map(drop)
            }
            Pending::Host(task) => {
                task(&mut BoaRealm::new(&mut *context));
                Ok(())
            }
        };
        if let Err(error) = result {
            escaped.push(js_to_throw(error, context));
        }
    }
    escaped
}

/// Run an async job (dynamic `import()`, FinalizationRegistry cleanup) as
/// far as it goes synchronously. Nothing here ever wakes a suspended job
/// (there is no module loading and no timer source behind them), so a job
/// still pending after one poll is dropped.
fn poll_once(job: NativeAsyncJob, context: &mut Context) -> Result<(), boa_engine::JsError> {
    let cell = RefCell::new(context);
    let mut future = job.call(&cell);
    let mut task_context = TaskContext::from_waker(Waker::noop());
    match Pin::new(&mut future).poll(&mut task_context) {
        Poll::Ready(result) => result.map(drop),
        Poll::Pending => {
            tracing::debug!("dropping an async job that did not complete synchronously");
            Ok(())
        }
    }
}
