//! The `fetch()` method (Fetch §5.6 "fetch method") and the receiver of
//! its network events.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use ferrite_gfx::compat::{CompatArea, report};
use ferrite_net::Destination;
use ferrite_script::{CallArgs, Deferred, Realm, Throw, Value};

use super::super::events::abort::AbortAlgorithm;
use super::super::webidl::require_args;
use super::super::window::{define_window_members, this_window};
use super::super::{host, with_page};
use super::payload::{Failure, SharedBody};
use super::{
    Context, Queued, Receiver, finish, report_network_error, response, settle, start, type_error,
};
use crate::script::ScriptHost;

/// Where a `fetch()` is.
enum Phase {
    /// The promise is pending: no response head yet.
    AwaitingHead,
    /// The promise resolved; the body (if script gets one) is arriving.
    Streaming(Option<Rc<SharedBody>>),
    Done,
}

/// One `fetch()` call in flight.
struct FetchOp {
    deferred: Deferred,
    phase: RefCell<Phase>,
    token: Cell<u64>,
    method: String,
    url: String,
    origin: String,
    context: Context,
}

impl FetchOp {
    /// The signal aborted (Fetch §5.6 step "abort the fetch() call"):
    /// reject the promise, or error the body being read, with `reason`,
    /// and stop the network request.
    fn abort(&self, realm: &mut dyn Realm, reason: &Value) {
        let Ok(host) = host(realm) else {
            return;
        };
        let phase = std::mem::replace(&mut *self.phase.borrow_mut(), Phase::Done);
        match phase {
            Phase::Done => return,
            Phase::AwaitingHead => {
                let _ = settle(realm, &self.deferred, Err(Throw(reason.clone())));
            }
            Phase::Streaming(Some(shared)) => {
                shared.fail(realm, Failure::Aborted(reason.clone()));
            }
            Phase::Streaming(None) => {}
        }
        finish(&host, self.token.get(), true);
    }

    fn on_head(
        &self,
        realm: &mut dyn Realm,
        host: &ScriptHost,
        token: u64,
        head: ferrite_net::ResponseHead,
    ) {
        if !matches!(*self.phase.borrow(), Phase::AwaitingHead) {
            return;
        }
        let head = match self.context.filter(head) {
            Ok(head) => head,
            Err(error) => {
                // Stop the body, then fail like any network error.
                finish(host, token, true);
                self.on_done(realm, host, token, Err(error));
                return;
            }
        };
        let hidden_body = matches!(
            head.response_type,
            ferrite_net::ResponseType::Opaque | ferrite_net::ResponseType::OpaqueRedirect
        );
        if hidden_body {
            // Script never sees this body: do not download it.
            finish(host, token, true);
        }
        match response::from_head(realm, &head) {
            Ok((object, shared)) => {
                *self.phase.borrow_mut() = Phase::Streaming(shared);
                let _ = settle(realm, &self.deferred, Ok(Value::Object(object)));
            }
            Err(error) => {
                *self.phase.borrow_mut() = Phase::Done;
                let _ = settle(realm, &self.deferred, Err(error));
            }
        }
    }

    fn on_done(
        &self,
        realm: &mut dyn Realm,
        host: &ScriptHost,
        token: u64,
        result: Result<(), ferrite_net::NetError>,
    ) {
        let phase = std::mem::replace(&mut *self.phase.borrow_mut(), Phase::Done);
        finish(host, token, false);
        match (phase, result) {
            (Phase::Done, _) => {}
            (Phase::Streaming(Some(shared)), Ok(())) => shared.finish(realm),
            (Phase::Streaming(None), Ok(())) => {}
            (Phase::AwaitingHead, Ok(())) => {
                let error = type_error(realm, "Failed to fetch");
                let _ = settle(realm, &self.deferred, Err(error));
            }
            (phase, Err(error)) => {
                if !error.is_cancelled() {
                    report_network_error(
                        host,
                        "fetch",
                        &self.method,
                        &self.url,
                        &self.origin,
                        &error,
                    );
                }
                match phase {
                    Phase::Streaming(Some(shared)) => shared.fail(realm, Failure::Network),
                    Phase::AwaitingHead => {
                        let error = type_error(realm, "Failed to fetch");
                        let _ = settle(realm, &self.deferred, Err(error));
                    }
                    _ => {}
                }
            }
        }
    }
}

impl Receiver for FetchOp {
    fn receive(&self, realm: &mut dyn Realm, host: &Rc<ScriptHost>, token: u64, event: Queued) {
        match event {
            Queued::Head(head) => self.on_head(realm, host, token, *head),
            Queued::Data(chunks) => {
                if let Phase::Streaming(Some(shared)) = &*self.phase.borrow() {
                    for chunk in chunks {
                        shared.push(chunk);
                    }
                }
            }
            Queued::Done(result) => self.on_done(realm, host, token, result),
        }
    }
}

/// `fetch(input, init)`: a promise for the response.
fn fetch(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let deferred = realm.new_promise();
    if let Err(error) = begin(realm, args, &deferred) {
        let _ = settle(realm, &deferred, Err(error));
    }
    Ok(Value::Object(deferred.promise))
}

/// Everything `fetch()` does before the network answers; errors reject
/// the promise.
fn begin(realm: &mut dyn Realm, args: &CallArgs<'_>, deferred: &Deferred) -> Result<(), Throw> {
    this_window(realm, args)?;
    require_args(realm, args, 1, "fetch")?;
    let request = super::request::build(realm, args.arg(0), args.arg(1))?;
    let signal = request.signal_ref(realm);
    if let Some(signal) = &signal
        && signal.aborted()
    {
        return Err(Throw(signal.reason()));
    }
    if !request.integrity.is_empty() {
        report(
            CompatArea::Script,
            "subresource integrity (fetch() with integrity metadata is refused)",
            "",
        );
        return Err(type_error(
            realm,
            "Failed to execute 'fetch': subresource integrity is not supported.",
        ));
    }
    let origin = with_page(realm, |page| page.url.origin().ascii_serialization())?;
    let net = with_page(realm, |page| {
        request.net_request(page, Destination::Fetch, None, false)
    })?;
    let context = Context::of(&net);
    let op = Rc::new(FetchOp {
        deferred: deferred.clone(),
        phase: RefCell::new(Phase::AwaitingHead),
        token: Cell::new(0),
        method: request.method.clone(),
        url: request.url.to_string(),
        origin,
        context,
    });
    let Some(token) = start(realm, net, request.keepalive, op.clone())? else {
        return Err(type_error(
            realm,
            "Failed to execute 'fetch': too many requests are in flight, or the keepalive request bodies are over 64 KiB.",
        ));
    };
    op.token.set(token);
    if let Some(signal) = signal {
        // Weak: the algorithm stays on a reused signal after the fetch.
        let weak = Rc::downgrade(&op);
        signal.add_algorithm(AbortAlgorithm::Steps(Box::new(move |realm, reason| {
            if let Some(op) = weak.upgrade() {
                op.abort(realm, reason);
            }
        })));
    }
    Ok(())
}

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    define_window_members(realm, &[("fetch", 1, fetch)], &[])
}
