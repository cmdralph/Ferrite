//! `fetch()` (Fetch Standard §5), `Headers`, `Request`, `Response` and
//! `XMLHttpRequest` (XHR Standard), loading through the engine's loader.
//!
//! Layout:
//! - [`headers`]: header lists, the guards and `Headers`.
//! - [`payload`]: bodies that may still be arriving, shared by clones, and
//!   the `Body` mixin's reading operations.
//! - [`request`], [`response`]: the interfaces and the request/response
//!   algorithms.
//! - [`fetch_op`]: the `fetch()` method and the receiver of its network
//!   events.
//! - [`xhr`]: `XMLHttpRequest`, `XMLHttpRequestEventTarget` and
//!   `XMLHttpRequestUpload`.
//!
//! # Network events
//!
//! A script fetch is started with [`start`]. The loader reports it to the
//! engine thread as [`crate::loader::Msg::Script`] events (the head, the
//! body chunks, the end); the engine hands each to [`deliver`], which only
//! queues it in the fetch's inbox and queues one networking task on the
//! document's event loop (at most one per fetch, however many chunks
//! arrive). The task ([`drain`]) gives the inbox's events, in order, to the
//! fetch's [`Receiver`], which runs script. Events of fetches that are gone
//! (aborted, page replaced) are dropped. The page's own cancellation
//! (`Page::cancel_all`: Stop, navigation, `window.stop()`) cancels script
//! fetches too; their network error then reaches the receiver.
//!
//! A `keepalive` fetch (Fetch §5.6) is the exception: Stop and navigation
//! leave it running. Its request body and those of the document's other
//! keepalive fetches in flight may add up to 64 KiB (more is a network
//! error), and when the document goes away at most
//! [`crate::loader::MAX_OUTLIVING_KEEPALIVE`] of a tab's keepalive fetches
//! keep running, unobserved (their events are dropped; the rest are
//! cancelled). `navigator.sendBeacon` is not implemented.
//!
//! # What is not here
//!
//! - **No streams.** Ferrite has no `ReadableStream`, so
//!   `Request.prototype.body` and `Response.prototype.body` are left
//!   undefined (feature detection), and `duplex` only validates. Bodies are
//!   read whole, with `text()`, `json()`, `blob()`, ….
//! - **No subresource integrity.** There is no hash function in the
//!   workspace, and a request whose `integrity` is not empty must be
//!   verified or refused, so `fetch()` rejects it with a `TypeError` (and
//!   notes it in the compat log). `Request.integrity` stores the value.
//! - **No synchronous XMLHttpRequest**: `send()` of a request opened with
//!   `async` false throws a `NetworkError`, as blocking the tab thread
//!   would also block Stop and navigation.
//! - **Upload progress** is reported only as a whole: the upload events
//!   fire when the response head arrives (the network layer does not report
//!   how much of a request body it has sent).

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use ferrite_net::{
    Bytes, NetError, Origin, RedirectMode, Request, RequestMode, ResponseHead, ResponseType,
};
use ferrite_script::{CallArgs, Deferred, ErrorKind, Object, Realm, ScriptOrigin, Throw, Value};

use super::events::abort::SignalRef;
use super::{Task, host, with_page};
use crate::loader::ScriptEvent;
use crate::script::event_loop::TaskSource;
use crate::script::{ConsoleLevel, ScriptHost};

mod fetch_op;
pub(crate) mod headers;
#[macro_use]
mod payload;
mod request;
mod response;
mod xhr;

/// Most script fetches in flight per document; further ones fail.
pub(crate) const MAX_IN_FLIGHT: usize = 10_000;

/// What takes a script fetch's events, in order, on the event loop.
trait Receiver {
    fn receive(&self, realm: &mut dyn Realm, host: &Rc<ScriptHost>, token: u64, event: Queued);
}

/// A network event waiting in a fetch's inbox. Chunks that arrive back to
/// back are one `Data`.
enum Queued {
    Head(Box<ResponseHead>),
    Data(Vec<Bytes>),
    Done(Result<(), NetError>),
}

/// A script fetch in flight.
struct Inflight {
    inbox: RefCell<VecDeque<Queued>>,
    /// A task to drain the inbox is queued.
    scheduled: std::cell::Cell<bool>,
    receiver: Rc<dyn Receiver>,
}

/// The helpers captured before page script runs.
struct Helpers {
    /// `(o) => typeof o[Symbol.iterator] === 'function'`.
    is_iterable: Object,
    /// `AbortSignal.any`.
    signal_any: Object,
}

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct FetchState {
    inflight: RefCell<HashMap<u64, Rc<Inflight>>>,
    helpers: RefCell<Option<Helpers>>,
}

/// The context a response head is judged in: what its request asked for.
#[derive(Clone)]
pub(super) struct Context {
    origin: Option<Origin>,
    mode: RequestMode,
    redirect: RedirectMode,
}

impl Context {
    pub(super) fn of(request: &Request) -> Self {
        Self {
            origin: request.origin.clone(),
            mode: request.mode.unwrap_or_else(|| request.destination.mode()),
            redirect: request.redirect,
        }
    }

    /// Fetch §4.1 "main fetch" and §4.4 "HTTP fetch": the response type
    /// script gets. The network layer applies the CORS checks and sets the
    /// type ([`ResponseHead::response_type`]); as a second line of defence,
    /// this never trusts a `basic` response that is not same-origin:
    /// - `redirect: "manual"` turns a redirect status into an
    ///   opaque-redirect response;
    /// - a `no-cors` cross-origin response is opaque;
    /// - any other cross-origin `basic` response did not go through the
    ///   CORS check, which is a network error.
    pub(super) fn filter(&self, mut head: ResponseHead) -> Result<ResponseHead, NetError> {
        if self.redirect == RedirectMode::Manual
            && matches!(head.status.as_u16(), 301 | 302 | 303 | 307 | 308)
        {
            head.response_type = ResponseType::OpaqueRedirect;
            return Ok(head);
        }
        if head.response_type != ResponseType::Basic {
            return Ok(head);
        }
        let same_origin = |url: &url::Url| {
            url.scheme() == "data" || self.origin.as_ref().is_some_and(|o| url.origin() == *o)
        };
        if head.url_list.iter().chain([&head.url]).all(same_origin) {
            return Ok(head);
        }
        if self.mode == RequestMode::NoCors {
            head.response_type = ResponseType::Opaque;
            return Ok(head);
        }
        Err(NetError::Cors {
            reason: "the response is cross-origin and did not go through the CORS check".into(),
        })
    }
}

/// Define the interfaces and `fetch()`.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    capture_helpers(realm)?;
    headers::install(realm)?;
    request::install(realm)?;
    response::install(realm)?;
    xhr::install(realm)?;
    fetch_op::install(realm)
}

fn capture_helpers(realm: &mut dyn Realm) -> Result<(), Throw> {
    let origin = ScriptOrigin::new("ferrite:fetch");
    let is_iterable = realm.eval_script(
        "(function (iterator) { return function (o) { return typeof o[iterator] === 'function'; }; })(Symbol.iterator)",
        &origin,
    )?;
    let global = realm.global();
    let signal = realm.get(&global, "AbortSignal")?;
    let any = match &signal {
        Value::Object(o) => realm.get(o, "any")?,
        _ => Value::Undefined,
    };
    let (Value::Object(is_iterable), Value::Object(signal_any)) = (is_iterable, any) else {
        return Err(realm.new_error(
            ErrorKind::TypeError,
            "The realm lacks Symbol or AbortSignal.",
        ));
    };
    let host = host(realm)?;
    *host.bindings.fetch.helpers.borrow_mut() = Some(Helpers {
        is_iterable,
        signal_any,
    });
    Ok(())
}

// ----- starting and receiving -----

/// Whether [`MAX_IN_FLIGHT`] script fetches are in flight already.
fn fetch_capacity_exhausted(host: &ScriptHost) -> bool {
    host.bindings.fetch.inflight.borrow().len() >= MAX_IN_FLIGHT
}

/// Start `request` as a script fetch whose events go to `receiver`.
/// `None` when there are too many fetches in flight, or a keepalive fetch
/// would take its document's keepalive request bodies over their limit.
fn start(
    realm: &mut dyn Realm,
    request: ferrite_net::Request,
    keepalive: bool,
    receiver: Rc<dyn Receiver>,
) -> Result<Option<u64>, Throw> {
    let host = host(realm)?;
    if fetch_capacity_exhausted(&host) {
        return Ok(None);
    }
    let Some(token) = with_page(realm, |page| page.start_script_fetch(request, keepalive))? else {
        return Ok(None);
    };
    host.bindings.fetch.inflight.borrow_mut().insert(
        token,
        Rc::new(Inflight {
            inbox: RefCell::new(VecDeque::new()),
            scheduled: std::cell::Cell::new(false),
            receiver,
        }),
    );
    Ok(Some(token))
}

/// The script fetch `token` is over (`cancel`: stop the network request
/// as well, an abort). Its late events are dropped.
fn finish(host: &ScriptHost, token: u64, cancel: bool) {
    host.bindings.fetch.inflight.borrow_mut().remove(&token);
    if let Some(mut page) = host.page().try_borrow_mut() {
        page.end_script_fetch(token, cancel);
    }
}

/// An event of script fetch `token` arrived (engine message handling: no
/// script runs here). Queue it, and a networking task to run it unless
/// one is queued already. If the event loop is full the event waits for
/// the next one to retry.
pub(crate) fn deliver(host: &Rc<ScriptHost>, token: u64, event: ScriptEvent) {
    let Some(inflight) = host.bindings.fetch.inflight.borrow().get(&token).cloned() else {
        return;
    };
    {
        let mut inbox = inflight.inbox.borrow_mut();
        match event {
            ScriptEvent::Head(head) => inbox.push_back(Queued::Head(head)),
            ScriptEvent::Data(bytes) => match inbox.back_mut() {
                Some(Queued::Data(chunks)) => chunks.push(bytes),
                _ => inbox.push_back(Queued::Data(vec![bytes])),
            },
            ScriptEvent::Done(result) => inbox.push_back(Queued::Done(result)),
        }
    }
    if inflight.scheduled.get() {
        return;
    }
    let task: Task = Box::new(move |realm, host| drain(realm, host, token));
    let queued = host
        .bindings
        .event_loop
        .borrow_mut()
        .queue_task(TaskSource::Networking, task);
    inflight.scheduled.set(queued);
}

/// The networking task: give the fetch's receiver its queued events, in
/// order, until none are left or the fetch is over.
fn drain(realm: &mut dyn Realm, host: &Rc<ScriptHost>, token: u64) {
    loop {
        let Some(inflight) = host.bindings.fetch.inflight.borrow().get(&token).cloned() else {
            return;
        };
        let next = inflight.inbox.borrow_mut().pop_front();
        let Some(next) = next else {
            inflight.scheduled.set(false);
            return;
        };
        inflight.receiver.receive(realm, host, token, next);
    }
}

// ----- shared helpers -----

/// A TypeError to throw.
fn type_error(realm: &mut dyn Realm, message: &str) -> Throw {
    realm.new_error(ErrorKind::TypeError, message)
}

/// Resolve or reject `deferred` with the outcome.
fn settle(
    realm: &mut dyn Realm,
    deferred: &Deferred,
    outcome: Result<Value, Throw>,
) -> Result<(), Throw> {
    let (function, value) = match outcome {
        Ok(value) => (&deferred.resolve, value),
        Err(Throw(value)) => (&deferred.reject, value),
    };
    realm.call(
        &Value::Object(function.clone()),
        &Value::Undefined,
        &[value],
    )?;
    Ok(())
}

/// A promise rejected with `error`: how promise-returning operations
/// report a failed conversion or brand check (WebIDL §3.7.6).
fn rejected_promise(realm: &mut dyn Realm, error: Throw) -> Value {
    let deferred = realm.new_promise();
    // The reject function of a fresh promise cannot throw.
    let _ = settle(realm, &deferred, Err(error));
    Value::Object(deferred.promise)
}

/// The prototype for a constructor's new object: `NewTarget.prototype`
/// when it is an object (subclasses), else `interface`'s prototype.
fn prototype_from(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    interface: &str,
) -> Result<Option<Object>, Throw> {
    if let Some(new_target) = args.new_target
        && let Value::Object(proto) = realm.get(new_target, "prototype")?
    {
        return Ok(Some(proto));
    }
    Ok(realm.interface_prototype(interface))
}

/// A platform object of `interface` with host data `data`, honouring
/// NewTarget.
fn new_object(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    interface: &str,
    data: ferrite_script::HostData,
) -> Result<Object, Throw> {
    match prototype_from(realm, args, interface)? {
        Some(proto) => Ok(realm.new_platform_object_with_proto(&proto, data)),
        None => realm.new_platform_object(interface, data),
    }
}

/// Whether the script value `v` has a `Symbol.iterator` method.
fn is_iterable(realm: &mut dyn Realm, v: &Object) -> Result<bool, Throw> {
    let function = host(realm)?
        .bindings
        .fetch
        .helpers
        .borrow()
        .as_ref()
        .map(|h| h.is_iterable.clone());
    let Some(function) = function else {
        return Ok(false);
    };
    let result = realm.call(
        &Value::Object(function),
        &Value::Undefined,
        &[Value::Object(v.clone())],
    )?;
    Ok(result.to_boolean())
}

/// A new `AbortSignal` that follows `source` (DOM §3.2 "create a dependent
/// abort signal"; a fresh signal that never aborts without a source), as
/// `Request.signal` does (Fetch §5.4 step 29).
fn following_signal(realm: &mut dyn Realm, source: Option<&Value>) -> Result<Object, Throw> {
    let function = host(realm)?
        .bindings
        .fetch
        .helpers
        .borrow()
        .as_ref()
        .map(|h| h.signal_any.clone());
    let Some(function) = function else {
        return Err(type_error(realm, "AbortSignal is unavailable."));
    };
    let sources = realm.new_array(source.cloned().into_iter().collect());
    let signal = realm.call(
        &Value::Object(function),
        &Value::Undefined,
        &[Value::Object(sources)],
    )?;
    match signal {
        Value::Object(o) => Ok(o),
        _ => Err(type_error(realm, "AbortSignal.any returned no signal.")),
    }
}

/// The [`SignalRef`] of a signal object made by [`following_signal`].
fn signal_ref(realm: &dyn Realm, signal: &Object) -> Option<SignalRef> {
    super::events::abort::signal_of(realm, &Value::Object(signal.clone()))
}

/// What a failed network fetch is called in the console.
fn report_network_error(
    host: &ScriptHost,
    api: &str,
    method: &str,
    url: &str,
    origin: &str,
    error: &NetError,
) {
    let message = match error {
        NetError::Cors { reason } => format!(
            "Access to {api} at '{url}' from origin '{origin}' has been blocked by CORS policy: {reason}"
        ),
        other => format!("{api} failed loading: {method} \"{url}\": {other}"),
    };
    host.console_message(ConsoleLevel::Error, message);
}

/// ECMA-262 ToString of an HTTP status line's reason phrase and the like:
/// bytes as Latin-1 characters (WebIDL ByteString).
pub(crate) fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

/// A ByteString's bytes (every character is at most U+00FF).
pub(crate) fn latin1_bytes(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u32 as u8).collect()
}
