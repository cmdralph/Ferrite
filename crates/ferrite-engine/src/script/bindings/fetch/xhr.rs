//! `XMLHttpRequest`, `XMLHttpRequestEventTarget` and
//! `XMLHttpRequestUpload` (XHR Standard).
//!
//! Approximations, besides the ones in the module docs of [`super`]:
//! - `responseType` "document" is not supported: assigning it is ignored
//!   (as for any unknown enum value), and `responseXML` is always null.
//! - `send(document)` serializes the document as HTML, also for XML
//!   documents.
//! - The `timeout` is an event loop timer, so it counts the document's
//!   clock (virtual in tests); it is measured from the start of the
//!   fetch, also when `timeout` is set while the request is in flight.
//!
//! Script can run inside `send()` (argument conversion, event handlers)
//! and between the steps of the network events. After each such point the
//! code checks that the request it is working on is still the object's
//! current one (token, send flag, state, `epoch`) before it changes state.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use encoding_rs::Encoding;
use ferrite_dom::events::EventTarget;
use ferrite_gfx::compat::{CompatArea, report};
use ferrite_net::{
    Bytes, CacheMode, CredentialsMode, Destination, Method, MimeType, NetError, RedirectMode,
    RequestMode, ResponseHead,
};
use ferrite_script::{
    AttributeDef, CallArgs, ConstantDef, HostData, InterfaceDef, MAX_STRING_LENGTH, MethodDef,
    Object, Realm, Throw, Value,
};
use url::Url;

use super::super::body::{BodyKind, extract, package};
use super::super::dom_exception::dom_exception;
use super::super::events::target::{ObjectTarget, new_object_target, object_target_state};
use super::super::events::{EventInit, Flags, fire, handlers};
use super::super::webidl::{
    boolean, data_of, dom_string, nullable_dom_string, require_args, string_too_long, unsigned_long,
};
use super::super::wrap::node_of;
use super::super::{Callback, host, with_doc, with_page};
use super::headers::{
    HeaderList, byte_string, is_forbidden_method, is_forbidden_request_header, is_name, is_value,
    normalize_value,
};
use super::payload::SharedBody;
use super::request::normalize_method;
use super::{
    Context, Queued, Receiver, fetch_capacity_exhausted, finish, report_network_error, start,
    type_error,
};
use crate::script::ScriptHost;
use crate::script::bindings::window;

const UNSENT: u8 = 0;
const OPENED: u8 = 1;
const HEADERS_RECEIVED: u8 = 2;
const LOADING: u8 = 3;
const DONE: u8 = 4;

/// Progress events are fired at most this often while the body arrives
/// (XHR Standard "handle response end-of-body"'s note on throttling).
const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

/// `XMLHttpRequestResponseType`, the supported values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResponseKind {
    Empty,
    ArrayBuffer,
    Blob,
    Json,
    Text,
}

impl ResponseKind {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "" => Some(Self::Empty),
            "arraybuffer" => Some(Self::ArrayBuffer),
            "blob" => Some(Self::Blob),
            "json" => Some(Self::Json),
            "text" => Some(Self::Text),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "",
            Self::ArrayBuffer => "arraybuffer",
            Self::Blob => "blob",
            Self::Json => "json",
            Self::Text => "text",
        }
    }
}

/// What the response head says (XHR Standard "response").
struct ResponseInfo {
    status: u16,
    status_text: String,
    /// The headers script may see.
    headers: HeaderList,
    url: Url,
    mime: Option<MimeType>,
    /// `Content-Length`, or 0.
    length: u64,
}

/// The response objects built from the received bytes, until they change.
#[derive(Default)]
struct Cached {
    /// The text decoded from this many bytes.
    text: Option<(usize, String)>,
    /// `response` for "arraybuffer", "blob" and "json".
    object: Option<Value>,
}

/// The state of an `XMLHttpRequest` (XHR Standard §4.5 "Interface
/// XMLHttpRequest" internal slots), the state of its object target.
pub(super) struct XhrState {
    id: Cell<u64>,
    upload_id: Cell<u64>,
    upload: RefCell<Option<Object>>,
    ready_state: Cell<u8>,
    send_flag: Cell<bool>,
    sync_flag: Cell<bool>,
    upload_listener_flag: Cell<bool>,
    upload_complete_flag: Cell<bool>,
    timeout_ms: Cell<u32>,
    with_credentials: Cell<bool>,
    response_type: Cell<ResponseKind>,
    method: RefCell<String>,
    url: RefCell<Option<Url>>,
    request_headers: RefCell<HeaderList>,
    request_body: RefCell<Option<Bytes>>,
    /// The token of the fetch in flight (0: none).
    token: Cell<u64>,
    /// The id of the timeout timer (0: none).
    timer: Cell<u32>,
    /// Counts the `send()` calls, so that one that finds a newer call
    /// after running script knows it was replaced.
    epoch: Cell<u64>,
    /// When the fetch in flight was started (the `timeout` is measured from
    /// it).
    started: Cell<Option<std::time::Instant>>,
    /// The send in flight, for a `timeout` set after `send()`.
    op: RefCell<Weak<XhrOp>>,
    /// `None`: a network error (or nothing received).
    response: RefCell<Option<ResponseInfo>>,
    body: RefCell<Rc<SharedBody>>,
    override_mime: RefCell<Option<MimeType>>,
    cached: RefCell<Cached>,
    last_progress: Cell<Option<std::time::Instant>>,
}

impl XhrState {
    fn new() -> Self {
        Self {
            id: Cell::new(0),
            upload_id: Cell::new(0),
            upload: RefCell::new(None),
            ready_state: Cell::new(UNSENT),
            send_flag: Cell::new(false),
            sync_flag: Cell::new(false),
            upload_listener_flag: Cell::new(false),
            upload_complete_flag: Cell::new(false),
            timeout_ms: Cell::new(0),
            with_credentials: Cell::new(false),
            response_type: Cell::new(ResponseKind::Empty),
            method: RefCell::new(String::new()),
            url: RefCell::new(None),
            request_headers: RefCell::new(HeaderList::new()),
            request_body: RefCell::new(None),
            token: Cell::new(0),
            timer: Cell::new(0),
            epoch: Cell::new(0),
            started: Cell::new(None),
            op: RefCell::new(Weak::new()),
            response: RefCell::new(None),
            body: RefCell::new(SharedBody::complete(Bytes::new())),
            override_mime: RefCell::new(None),
            cached: RefCell::new(Cached::default()),
            last_progress: Cell::new(None),
        }
    }

    /// The response is a network error (nothing of it is visible).
    fn clear_response(&self) {
        *self.response.borrow_mut() = None;
        *self.body.borrow_mut() = SharedBody::complete(Bytes::new());
        *self.cached.borrow_mut() = Cached::default();
    }
}

/// The host data of an `XMLHttpRequestUpload` object.
struct UploadState;

/// The XHR the native's `this` is.
fn this_xhr(realm: &mut dyn Realm, this: &Value) -> Result<Rc<XhrState>, Throw> {
    match object_target_state::<XhrState>(realm, this) {
        Some((_, state)) => Ok(state),
        None => Err(type_error(realm, "Illegal invocation")),
    }
}

fn dom_error(realm: &mut dyn Realm, name: &str, message: &str) -> Throw {
    dom_exception(realm, name, message)
}

// ----- events -----

fn has_listeners(realm: &mut dyn Realm, id: u64) -> bool {
    host(realm).is_ok_and(|host| {
        host.bindings
            .listeners
            .borrow()
            .has_any(EventTarget::Object(id))
    })
}

/// Fire event `type_` (no payload) at the object target `id`.
fn fire_event(realm: &mut dyn Realm, id: u64, type_: &str) {
    if has_listeners(realm, id) {
        let _ = fire(
            realm,
            EventTarget::Object(id),
            type_,
            Flags::default(),
            EventInit::Plain,
        );
    }
}

/// XHR "fire a progress event": `loaded` of `total` (0 when unknown).
fn fire_progress(realm: &mut dyn Realm, id: u64, type_: &str, loaded: u64, total: u64) {
    if has_listeners(realm, id) {
        let _ = fire(
            realm,
            EventTarget::Object(id),
            type_,
            Flags::default(),
            EventInit::ProgressEvent {
                length_computable: total != 0,
                loaded: loaded as f64,
                total: total as f64,
            },
        );
    }
}

/// The request that reached DONE under `epoch` is still the object's: no
/// handler has reopened, reset or resent it since.
fn still_done(xhr: &XhrState, epoch: u64) -> bool {
    xhr.epoch.get() == epoch && xhr.ready_state.get() == DONE
}

/// XHR "request error steps" for `event` (`error`, `abort`, `timeout`).
/// Handlers run between its events; once one has reopened, reset or resent
/// the object the rest of the steps are about a request that is gone, and
/// they stop.
fn request_error_steps(realm: &mut dyn Realm, xhr: &XhrState, event: &str) {
    xhr.ready_state.set(DONE);
    xhr.send_flag.set(false);
    xhr.clear_response();
    let epoch = xhr.epoch.get();
    let id = xhr.id.get();
    fire_event(realm, id, "readystatechange");
    if !still_done(xhr, epoch) {
        return;
    }
    if !xhr.upload_complete_flag.get() {
        xhr.upload_complete_flag.set(true);
        if xhr.upload_listener_flag.get() {
            let upload = xhr.upload_id.get();
            fire_progress(realm, upload, event, 0, 0);
            if !still_done(xhr, epoch) {
                return;
            }
            fire_progress(realm, upload, "loadend", 0, 0);
            if !still_done(xhr, epoch) {
                return;
            }
        }
    }
    fire_progress(realm, id, event, 0, 0);
    if still_done(xhr, epoch) {
        fire_progress(realm, id, "loadend", 0, 0);
    }
}

/// Stop the fetch in flight and its timeout timer.
fn terminate(host: &ScriptHost, xhr: &XhrState) {
    let token = xhr.token.replace(0);
    if token != 0 {
        finish(host, token, true);
    }
    clear_timer(host, xhr);
}

fn clear_timer(host: &ScriptHost, xhr: &XhrState) {
    let timer = xhr.timer.replace(0);
    if timer != 0 {
        host.bindings.event_loop.borrow_mut().clear_timer(timer);
    }
}

// ----- the network side -----

/// A send in flight: receives its fetch's events.
struct XhrOp {
    xhr: Rc<XhrState>,
    /// The XMLHttpRequest object, kept alive while the request is.
    _object: Object,
    url: String,
    method: String,
    origin: String,
    context: Context,
}

impl XhrOp {
    fn alive(&self, token: u64) -> bool {
        self.xhr.token.get() == token && self.xhr.send_flag.get()
    }

    fn on_head(&self, realm: &mut dyn Realm, token: u64, head: &ResponseHead) {
        let xhr = &self.xhr;
        let length = head
            .header_str("content-length")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0);
        *xhr.response.borrow_mut() = Some(ResponseInfo {
            status: head.status.as_u16(),
            status_text: head.status_text.clone(),
            headers: HeaderList::from_net(&head.visible_headers()),
            url: head.url.clone(),
            mime: head.mime_type(),
            length,
        });
        *xhr.body.borrow_mut() = SharedBody::loading();
        *xhr.cached.borrow_mut() = Cached::default();
        // The request body is sent once the response arrives: its upload
        // events (XHR "process request end-of-body").
        if !xhr.upload_complete_flag.get() {
            xhr.upload_complete_flag.set(true);
            if xhr.upload_listener_flag.get() {
                let total = xhr
                    .request_body
                    .borrow()
                    .as_ref()
                    .map_or(0, |b| b.len() as u64);
                let upload = xhr.upload_id.get();
                fire_progress(realm, upload, "progress", total, total);
                if !self.alive(token) {
                    return;
                }
                fire_progress(realm, upload, "load", total, total);
                if !self.alive(token) {
                    return;
                }
                fire_progress(realm, upload, "loadend", total, total);
            }
        }
        if !self.alive(token) {
            return;
        }
        xhr.ready_state.set(HEADERS_RECEIVED);
        fire_event(realm, xhr.id.get(), "readystatechange");
    }

    fn on_data(&self, realm: &mut dyn Realm, host: &ScriptHost, token: u64, chunks: Vec<Bytes>) {
        let xhr = &self.xhr;
        let body = Rc::clone(&xhr.body.borrow());
        for chunk in chunks {
            body.push(chunk);
        }
        // XHR §4.5.6 "process response body" (processBodyChunk): at most
        // every 50 ms, enter LOADING if the head was just received, then
        // fire `readystatechange` (again with every chunk, for web
        // compatibility) and `progress`.
        let now = window::now(host);
        let due = xhr
            .last_progress
            .get()
            .is_none_or(|last| now.saturating_duration_since(last) >= PROGRESS_INTERVAL);
        if !due {
            return;
        }
        xhr.last_progress.set(Some(now));
        if xhr.ready_state.get() == HEADERS_RECEIVED {
            xhr.ready_state.set(LOADING);
        }
        fire_event(realm, xhr.id.get(), "readystatechange");
        if !self.alive(token) {
            return;
        }
        let total = xhr.response.borrow().as_ref().map_or(0, |r| r.length);
        fire_progress(realm, xhr.id.get(), "progress", body.len() as u64, total);
    }

    fn on_done(
        &self,
        realm: &mut dyn Realm,
        host: &ScriptHost,
        token: u64,
        result: Result<(), NetError>,
    ) {
        let xhr = &self.xhr;
        clear_timer(host, xhr);
        xhr.token.set(0);
        finish(host, token, false);
        match result {
            Err(error) => {
                if !error.is_cancelled() {
                    report_network_error(
                        host,
                        "XMLHttpRequest",
                        &self.method,
                        &self.url,
                        &self.origin,
                        &error,
                    );
                }
                request_error_steps(realm, xhr, "error");
            }
            Ok(()) => {
                // XHR "handle response end-of-body".
                let body = Rc::clone(&xhr.body.borrow());
                body.finish(realm);
                let transmitted = body.len() as u64;
                let length = xhr.response.borrow().as_ref().map_or(0, |r| r.length);
                let id = xhr.id.get();
                fire_progress(realm, id, "progress", transmitted, length);
                if xhr.token.get() != 0 || !xhr.send_flag.get() {
                    // The handler aborted this request, reopened the
                    // object or started another request: the state below
                    // is not this request's to set.
                    return;
                }
                xhr.ready_state.set(DONE);
                xhr.send_flag.set(false);
                let epoch = xhr.epoch.get();
                fire_event(realm, id, "readystatechange");
                if !still_done(xhr, epoch) {
                    return;
                }
                fire_progress(realm, id, "load", transmitted, length);
                if !still_done(xhr, epoch) {
                    return;
                }
                fire_progress(realm, id, "loadend", transmitted, length);
            }
        }
    }
}

impl Receiver for XhrOp {
    fn receive(&self, realm: &mut dyn Realm, host: &Rc<ScriptHost>, token: u64, event: Queued) {
        if !self.alive(token) {
            return;
        }
        match event {
            Queued::Head(head) => match self.context.filter(*head) {
                Ok(head) => self.on_head(realm, token, &head),
                Err(error) => {
                    // Not same-origin and not CORS-checked: a network error.
                    finish(host, token, true);
                    self.on_done(realm, host, token, Err(error));
                }
            },
            Queued::Data(chunks) => self.on_data(realm, host, token, chunks),
            Queued::Done(result) => self.on_done(realm, host, token, result),
        }
    }
}

/// The host data of the timeout timer's function.
struct TimeoutTimer {
    op: Weak<XhrOp>,
    token: u64,
}

/// The `timeout` elapsed: XHR "handle errors" with the timed out flag.
fn timeout_fired(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let Some(timer) = args
        .data
        .and_then(|d| Rc::clone(d).downcast::<TimeoutTimer>().ok())
    else {
        return Ok(Value::Undefined);
    };
    let Some(op) = timer.op.upgrade() else {
        return Ok(Value::Undefined);
    };
    let xhr = &op.xhr;
    xhr.timer.set(0);
    if !op.alive(timer.token) {
        return Ok(Value::Undefined);
    }
    let host = host(realm)?;
    terminate(&host, xhr);
    request_error_steps(realm, xhr, "timeout");
    Ok(Value::Undefined)
}

/// Arm the timeout timer of the fetch `token` in flight to fire `delay_ms`
/// from now (XHR §4.5.6 "timeout": measured from the start of the
/// request).
fn arm_timeout(
    realm: &mut dyn Realm,
    host: &ScriptHost,
    xhr: &XhrState,
    op: &Rc<XhrOp>,
    token: u64,
    delay_ms: u32,
) {
    let data: HostData = Rc::new(TimeoutTimer {
        op: Rc::downgrade(op),
        token,
    });
    let function = realm.new_function("", 0, timeout_fired, Some(data));
    let now = window::now(host);
    let timer = host.bindings.event_loop.borrow_mut().add_timer(
        Callback {
            handler: Value::Object(function),
            args: Vec::new(),
        },
        i32::try_from(delay_ms).unwrap_or(i32::MAX),
        false,
        0,
        now,
    );
    xhr.timer.set(timer);
}

// ----- operations -----

fn construct(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let proto = super::prototype_from(realm, args, "XMLHttpRequest")?;
    let state = Rc::new(XhrState::new());
    let shared: Rc<dyn std::any::Any> = state.clone();
    let (object, id) = new_object_target(realm, "XMLHttpRequest", proto.as_ref(), Some(shared))?;
    state.id.set(id);
    let upload_state: Rc<dyn std::any::Any> = Rc::new(UploadState);
    let (upload, upload_id) =
        new_object_target(realm, "XMLHttpRequestUpload", None, Some(upload_state))?;
    state.upload_id.set(upload_id);
    *state.upload.borrow_mut() = Some(upload);
    Ok(Value::Object(object))
}

/// `open(method, url)` and `open(method, url, async, username, password)`
/// (XHR §4.5.1).
fn open(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    require_args(realm, args, 2, "open")?;
    let method = byte_string(realm, args.arg(0))?;
    let url_text = dom_string(realm, args.arg(1))?;
    let (is_async, username, password) = if args.args.len() > 2 {
        let is_async = boolean(args.arg(2));
        let username = nullable_dom_string(realm, args.arg(3))?;
        let password = nullable_dom_string(realm, args.arg(4))?;
        (is_async, username, password)
    } else {
        (true, None, None)
    };
    if !is_name(&method) {
        return Err(dom_error(
            realm,
            "SyntaxError",
            "Failed to execute 'open' on 'XMLHttpRequest': The method provided is not a valid HTTP method.",
        ));
    }
    if is_forbidden_method(&method) {
        return Err(dom_error(
            realm,
            "SecurityError",
            &format!(
                "Failed to execute 'open' on 'XMLHttpRequest': '{method}' HTTP method is unsupported."
            ),
        ));
    }
    let method = normalize_method(&method);
    let Some(mut url) = with_page(realm, |page| page.resolve(&url_text))? else {
        return Err(dom_error(
            realm,
            "SyntaxError",
            &format!("Failed to execute 'open' on 'XMLHttpRequest': Invalid URL {url_text}"),
        ));
    };
    if url.host().is_some() {
        if let Some(username) = &username {
            let _ = url.set_username(username);
        }
        if let Some(password) = &password {
            let _ = url.set_password(Some(password));
        }
    }
    if !is_async
        && (xhr.timeout_ms.get() != 0
            || xhr.with_credentials.get()
            || xhr.response_type.get() != ResponseKind::Empty)
    {
        return Err(dom_error(
            realm,
            "InvalidAccessError",
            "Failed to execute 'open' on 'XMLHttpRequest': Synchronous requests must not set a timeout, withCredentials or a responseType.",
        ));
    }
    let host = host(realm)?;
    terminate(&host, &xhr);
    xhr.send_flag.set(false);
    xhr.upload_listener_flag.set(false);
    xhr.sync_flag.set(!is_async);
    *xhr.method.borrow_mut() = method;
    *xhr.url.borrow_mut() = Some(url);
    *xhr.request_headers.borrow_mut() = HeaderList::new();
    *xhr.request_body.borrow_mut() = None;
    xhr.clear_response();
    xhr.last_progress.set(None);
    if xhr.ready_state.get() != OPENED {
        xhr.ready_state.set(OPENED);
        fire_event(realm, xhr.id.get(), "readystatechange");
    }
    Ok(Value::Undefined)
}

/// `setRequestHeader(name, value)` (XHR §4.5.2).
fn set_request_header(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    require_args(realm, args, 2, "setRequestHeader")?;
    let name = byte_string(realm, args.arg(0))?;
    let value = byte_string(realm, args.arg(1))?;
    if xhr.ready_state.get() != OPENED || xhr.send_flag.get() {
        return Err(dom_error(
            realm,
            "InvalidStateError",
            "Failed to execute 'setRequestHeader' on 'XMLHttpRequest': The object's state must be OPENED.",
        ));
    }
    let value = normalize_value(&value).to_owned();
    if !is_name(&name) || !is_value(&value) {
        return Err(dom_error(
            realm,
            "SyntaxError",
            "Failed to execute 'setRequestHeader' on 'XMLHttpRequest': The name or value provided is not valid.",
        ));
    }
    if is_forbidden_request_header(&name, &value) {
        return Ok(Value::Undefined);
    }
    let mut headers = xhr.request_headers.borrow_mut();
    if headers.len() >= super::headers::MAX_HEADERS && !headers.contains(&name) {
        drop(headers);
        return Err(type_error(realm, "Too many headers."));
    }
    // Both are counted in bytes, so that values can be at most half as long
    // as strings if they are not ASCII.
    let length = headers.value_len(&name).saturating_add(value.len());
    if length > MAX_STRING_LENGTH {
        drop(headers);
        return Err(string_too_long(realm));
    }
    headers.combine(&name, &value);
    Ok(Value::Undefined)
}

/// The body of `send()`'s argument: bytes and the content type they
/// imply, and whether the body is text (its charset is UTF-8).
fn send_body(
    realm: &mut dyn Realm,
    value: &Value,
) -> Result<Option<(Bytes, Option<String>)>, Throw> {
    if value.is_nullish() {
        return Ok(None);
    }
    if let Some(node) = node_of(realm, value) {
        let serialized = with_doc(realm, |doc| {
            matches!(doc.data(node), ferrite_dom::NodeData::Document)
                .then(|| ferrite_html::serialize::serialize_node(doc, node))
        })?;
        if let Some(html) = serialized {
            return Ok(Some((
                html.into_bytes().into(),
                Some("text/html;charset=UTF-8".into()),
            )));
        }
    }
    let body = extract(realm, value)?;
    Ok(Some((body.bytes, body.content_type)))
}

/// `send(body)` (XHR §4.5.6).
fn send(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    // WebIDL converts the argument before the steps run, and the
    // conversion can run script (a `toString()` that calls back into this
    // object): everything is read after it.
    let body = send_body(realm, args.arg(0))?;
    if xhr.ready_state.get() != OPENED || xhr.send_flag.get() {
        return Err(dom_error(
            realm,
            "InvalidStateError",
            "Failed to execute 'send' on 'XMLHttpRequest': The object's state must be OPENED.",
        ));
    }
    let method = xhr.method.borrow().clone();
    let body = if matches!(method.as_str(), "GET" | "HEAD") {
        None
    } else {
        body
    };
    if let Some((_, content_type)) = &body {
        let mut headers = xhr.request_headers.borrow_mut();
        match (headers.get("content-type"), content_type) {
            (None, Some(content_type)) => headers.set("content-type", content_type),
            (Some(existing), Some(ct)) if ct.ends_with("charset=UTF-8") => {
                // A text body is UTF-8: an author's other charset is
                // replaced.
                if let Some(mut mime) = MimeType::parse(&existing)
                    && mime
                        .charset()
                        .is_some_and(|c| !c.eq_ignore_ascii_case("utf-8"))
                {
                    mime.set_parameter("charset", "UTF-8");
                    headers.set("content-type", &mime.to_string());
                }
            }
            _ => {}
        }
    }
    let body = body.map(|(bytes, _)| bytes);
    let host = host(realm)?;
    let id = xhr.id.get();
    if xhr.sync_flag.get() {
        // Blocking the tab thread would also block Stop and navigation.
        report(
            CompatArea::Script,
            "synchronous XMLHttpRequest (not supported)",
            "",
        );
        xhr.ready_state.set(DONE);
        xhr.clear_response();
        return Err(dom_error(
            realm,
            "NetworkError",
            "Failed to execute 'send' on 'XMLHttpRequest': synchronous requests are not supported.",
        ));
    }
    if fetch_capacity_exhausted(&host) {
        return Err(dom_error(
            realm,
            "NetworkError",
            "Failed to execute 'send' on 'XMLHttpRequest': too many requests are in flight.",
        ));
    }
    let upload_listener = host
        .bindings
        .listeners
        .borrow()
        .has_any(EventTarget::Object(xhr.upload_id.get()));
    xhr.upload_listener_flag.set(upload_listener);
    xhr.upload_complete_flag.set(body.is_none());
    *xhr.request_body.borrow_mut() = body.clone();
    xhr.clear_response();
    xhr.last_progress.set(None);
    let Some(url) = xhr.url.borrow().clone() else {
        return Err(dom_error(
            realm,
            "InvalidStateError",
            "The request has no URL.",
        ));
    };
    let origin = with_page(realm, |page| page.url.origin().ascii_serialization())?;
    let credentials = if xhr.with_credentials.get() {
        CredentialsMode::Include
    } else {
        CredentialsMode::SameOrigin
    };
    let headers = xhr.request_headers.borrow().to_net();
    let net_method = Method::from_bytes(method.as_bytes()).unwrap_or(Method::GET);
    let net = with_page(realm, |page| {
        let mut request = page.script_request(url.clone(), Destination::Xhr);
        request.method = net_method;
        request.headers = headers;
        request.body = body.clone();
        request.mode = Some(RequestMode::Cors);
        request.use_cors_preflight = upload_listener;
        request.credentials = credentials;
        request.redirect = RedirectMode::Follow;
        request.cache_mode = CacheMode::Default;
        request
    })?;
    let Value::Object(object) = args.this.clone() else {
        return Err(type_error(realm, "Illegal invocation"));
    };
    let context = Context::of(&net);
    let op = Rc::new(XhrOp {
        xhr: Rc::clone(&xhr),
        _object: object,
        url: url.to_string(),
        method,
        origin,
        context,
    });
    // XHR §4.5.6 steps 9-11: set the send flag, fire `loadstart` (and the
    // upload's), and only then fetch; a handler that aborts, reopens or
    // sends again keeps this request from ever being made.
    xhr.send_flag.set(true);
    let epoch = xhr.epoch.get().wrapping_add(1);
    xhr.epoch.set(epoch);
    let current =
        || xhr.epoch.get() == epoch && xhr.ready_state.get() == OPENED && xhr.send_flag.get();
    fire_progress(realm, id, "loadstart", 0, 0);
    if current() && !xhr.upload_complete_flag.get() && xhr.upload_listener_flag.get() {
        let total = xhr
            .request_body
            .borrow()
            .as_ref()
            .map_or(0, |b| b.len() as u64);
        fire_progress(realm, xhr.upload_id.get(), "loadstart", 0, total);
    }
    if !current() {
        return Ok(Value::Undefined);
    }
    let Some(token) = start(realm, net, false, op.clone())? else {
        // The handlers filled the last in-flight slots.
        request_error_steps(realm, &xhr, "error");
        return Ok(Value::Undefined);
    };
    xhr.token.set(token);
    xhr.started.set(Some(window::now(&host)));
    *xhr.op.borrow_mut() = Rc::downgrade(&op);
    let timeout = xhr.timeout_ms.get();
    if timeout != 0 {
        arm_timeout(realm, &host, &xhr, &op, token, timeout);
    }
    Ok(Value::Undefined)
}

/// `abort()` (XHR §4.5.7).
fn abort(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    let host = host(realm)?;
    terminate(&host, &xhr);
    let state = xhr.ready_state.get();
    if (state == OPENED && xhr.send_flag.get()) || state == HEADERS_RECEIVED || state == LOADING {
        request_error_steps(realm, &xhr, "abort");
    }
    if xhr.ready_state.get() == DONE {
        xhr.ready_state.set(UNSENT);
        xhr.clear_response();
    }
    Ok(Value::Undefined)
}

fn get_response_header(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    require_args(realm, args, 1, "getResponseHeader")?;
    let name = byte_string(realm, args.arg(0))?;
    let response = xhr.response.borrow();
    Ok(response.as_ref().and_then(|r| r.headers.get(&name)).into())
}

fn get_all_response_headers(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    let response = xhr.response.borrow();
    let mut out = String::new();
    if let Some(response) = response.as_ref() {
        for (name, value) in response.headers.sorted_combined() {
            out.push_str(&name);
            out.push_str(": ");
            out.push_str(&value);
            out.push_str("\r\n");
        }
    }
    Ok(out.into())
}

/// `overrideMimeType(mime)` (XHR §4.5.8).
fn override_mime_type(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    require_args(realm, args, 1, "overrideMimeType")?;
    let text = dom_string(realm, args.arg(0))?;
    if matches!(xhr.ready_state.get(), LOADING | DONE) {
        return Err(dom_error(
            realm,
            "InvalidStateError",
            "Failed to execute 'overrideMimeType' on 'XMLHttpRequest': MimeType cannot be overridden when the state is LOADING or DONE.",
        ));
    }
    *xhr.override_mime.borrow_mut() =
        MimeType::parse(&text).or_else(|| MimeType::parse("application/octet-stream"));
    Ok(Value::Undefined)
}

// ----- attributes -----

fn ready_state(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::Number(f64::from(
        this_xhr(realm, args.this)?.ready_state.get(),
    )))
}

fn get_timeout(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::Number(f64::from(
        this_xhr(realm, args.this)?.timeout_ms.get(),
    )))
}

fn set_timeout(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    require_args(realm, args, 1, "timeout")?;
    let value = unsigned_long(realm, args.arg(0))?;
    if xhr.sync_flag.get() {
        return Err(dom_error(
            realm,
            "InvalidAccessError",
            "Failed to set the 'timeout' property on 'XMLHttpRequest': Timeouts cannot be set for synchronous requests made from a document.",
        ));
    }
    xhr.timeout_ms.set(value);
    // XHR §4.5.1: the timeout is measured from the start of the request,
    // also when it is set (or cleared) while the request is in flight.
    let token = xhr.token.get();
    let op = xhr.op.borrow().upgrade();
    if let (true, Some(op), Some(started)) = (token != 0, op, xhr.started.get()) {
        let host = host(realm)?;
        clear_timer(&host, &xhr);
        if value != 0 {
            let elapsed = window::now(&host).saturating_duration_since(started);
            let remaining = u128::from(value).saturating_sub(elapsed.as_millis());
            let remaining = u32::try_from(remaining).unwrap_or(u32::MAX);
            arm_timeout(realm, &host, &xhr, &op, token, remaining);
        }
    }
    Ok(Value::Undefined)
}

fn get_with_credentials(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::Bool(
        this_xhr(realm, args.this)?.with_credentials.get(),
    ))
}

fn set_with_credentials(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    require_args(realm, args, 1, "withCredentials")?;
    let value = boolean(args.arg(0));
    if !matches!(xhr.ready_state.get(), UNSENT | OPENED) || xhr.send_flag.get() {
        return Err(dom_error(
            realm,
            "InvalidStateError",
            "Failed to set the 'withCredentials' property on 'XMLHttpRequest': The value may only be set if the object's state is UNSENT or OPENED.",
        ));
    }
    xhr.with_credentials.set(value);
    Ok(Value::Undefined)
}

fn upload(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    let upload = xhr.upload.borrow().clone();
    Ok(upload.map_or(Value::Null, Value::Object))
}

fn response_url(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    let response = xhr.response.borrow();
    Ok(match response.as_ref() {
        Some(r) => {
            let mut url = r.url.clone();
            url.set_fragment(None);
            url.as_str().into()
        }
        None => "".into(),
    })
}

fn status(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    let status = xhr.response.borrow().as_ref().map_or(0, |r| r.status);
    Ok(Value::Number(f64::from(status)))
}

fn status_text(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    let text = xhr
        .response
        .borrow()
        .as_ref()
        .map(|r| r.status_text.clone())
        .unwrap_or_default();
    Ok(text.into())
}

fn get_response_type(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_xhr(realm, args.this)?
        .response_type
        .get()
        .as_str()
        .into())
}

/// The `responseType` setter (XHR §4.5.1): "document" (unsupported) is
/// ignored, like any value outside the enum.
fn set_response_type(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    require_args(realm, args, 1, "responseType")?;
    let text = dom_string(realm, args.arg(0))?;
    let Some(kind) = ResponseKind::parse(&text) else {
        return Ok(Value::Undefined);
    };
    if matches!(xhr.ready_state.get(), LOADING | DONE) {
        return Err(dom_error(
            realm,
            "InvalidStateError",
            "Failed to set the 'responseType' property on 'XMLHttpRequest': The response type cannot be set if the object's state is LOADING or DONE.",
        ));
    }
    if xhr.sync_flag.get() {
        return Err(dom_error(
            realm,
            "InvalidAccessError",
            "Failed to set the 'responseType' property on 'XMLHttpRequest': The response type cannot be changed for synchronous requests made from a document.",
        ));
    }
    xhr.response_type.set(kind);
    Ok(Value::Undefined)
}

/// XHR "get a final MIME type": the overriding one, else the response's
/// (`text/xml` when it has none).
fn final_mime_type(xhr: &XhrState) -> Option<MimeType> {
    let overriding = xhr.override_mime.borrow().clone();
    overriding
        .or_else(|| xhr.response.borrow().as_ref().and_then(|r| r.mime.clone()))
        .or_else(|| MimeType::new("text", "xml"))
}

/// XHR "get a final encoding" and "text response": the received bytes
/// decoded with the charset of the final MIME type (UTF-8 when none; a
/// byte order mark wins).
fn text_response(xhr: &XhrState) -> String {
    let body = Rc::clone(&xhr.body.borrow());
    let len = body.len();
    if let Some((cached_len, text)) = &xhr.cached.borrow().text
        && *cached_len == len
    {
        return text.clone();
    }
    let encoding = {
        let override_mime = xhr.override_mime.borrow();
        let response = xhr.response.borrow();
        let charset = override_mime
            .as_ref()
            .and_then(MimeType::charset)
            .or_else(|| {
                response
                    .as_ref()
                    .and_then(|r| r.mime.as_ref())
                    .and_then(MimeType::charset)
            });
        charset
            .and_then(|c| Encoding::for_label(c.as_bytes()))
            .unwrap_or(encoding_rs::UTF_8)
    };
    let text = body.with_bytes(|bytes| encoding.decode(bytes).0.into_owned());
    xhr.cached.borrow_mut().text = Some((len, text.clone()));
    text
}

/// `responseText` (XHR §4.5.9).
fn response_text(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    if !matches!(
        xhr.response_type.get(),
        ResponseKind::Empty | ResponseKind::Text
    ) {
        return Err(dom_error(
            realm,
            "InvalidStateError",
            "Failed to read the 'responseText' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'text'.",
        ));
    }
    if !matches!(xhr.ready_state.get(), LOADING | DONE) || xhr.response.borrow().is_none() {
        return Ok("".into());
    }
    Ok(text_response(&xhr).into())
}

/// `response` (XHR §4.5.9).
fn response(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    let kind = match xhr.response_type.get() {
        ResponseKind::Empty | ResponseKind::Text => {
            if !matches!(xhr.ready_state.get(), LOADING | DONE) || xhr.response.borrow().is_none() {
                return Ok("".into());
            }
            return Ok(text_response(&xhr).into());
        }
        ResponseKind::ArrayBuffer => BodyKind::ArrayBuffer,
        ResponseKind::Blob => BodyKind::Blob,
        ResponseKind::Json => BodyKind::Json,
    };
    if xhr.ready_state.get() != DONE || xhr.response.borrow().is_none() {
        return Ok(Value::Null);
    }
    if let Some(value) = xhr.cached.borrow().object.clone() {
        return Ok(value);
    }
    let body = Rc::clone(&xhr.body.borrow());
    let mime = final_mime_type(&xhr);
    let value = match body.bytes() {
        Some(bytes) => package(realm, kind, &bytes, mime.as_ref()).unwrap_or(Value::Null),
        None => Value::Null,
    };
    xhr.cached.borrow_mut().object = Some(value.clone());
    Ok(value)
}

/// `responseXML`: documents are not supported, so it is null.
fn response_xml(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let xhr = this_xhr(realm, args.this)?;
    if !matches!(xhr.response_type.get(), ResponseKind::Empty) {
        return Err(dom_error(
            realm,
            "InvalidStateError",
            "Failed to read the 'responseXML' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'document'.",
        ));
    }
    Ok(Value::Null)
}

// ----- event handlers -----

/// The id of the event target `this` (an XHR or an upload object).
fn handler_target(realm: &mut dyn Realm, this: &Value) -> Result<(u64, Object), Throw> {
    if let (Some(target), Value::Object(object)) = (data_of::<ObjectTarget>(realm, this), this)
        && target
            .state
            .as_ref()
            .is_some_and(|s| s.is::<XhrState>() || s.is::<UploadState>())
    {
        return Ok((target.id, object.clone()));
    }
    Err(type_error(realm, "Illegal invocation"))
}

fn get_handler(realm: &mut dyn Realm, args: &CallArgs<'_>, name: &str) -> Result<Value, Throw> {
    let (id, _) = handler_target(realm, args.this)?;
    handlers::event_handler_value(realm, EventTarget::Object(id), name)
}

fn set_handler(realm: &mut dyn Realm, args: &CallArgs<'_>, name: &str) -> Result<Value, Throw> {
    let (id, object) = handler_target(realm, args.this)?;
    require_args(realm, args, 1, name)?;
    handlers::set_event_handler_value(
        realm,
        EventTarget::Object(id),
        Some(&object),
        name,
        args.arg(0),
    )?;
    Ok(Value::Undefined)
}

/// Getter and setter functions for event handler IDL attributes.
macro_rules! handler_attributes {
    ($(($get:ident, $set:ident, $name:literal)),+ $(,)?) => {
        $(
            fn $get(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
                get_handler(realm, args, $name)
            }
            fn $set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
                set_handler(realm, args, $name)
            }
        )+
    };
}

handler_attributes!(
    (get_onloadstart, set_onloadstart, "onloadstart"),
    (get_onprogress, set_onprogress, "onprogress"),
    (get_onabort, set_onabort, "onabort"),
    (get_onerror, set_onerror, "onerror"),
    (get_onload, set_onload, "onload"),
    (get_ontimeout, set_ontimeout, "ontimeout"),
    (get_onloadend, set_onloadend, "onloadend"),
    (
        get_onreadystatechange,
        set_onreadystatechange,
        "onreadystatechange"
    ),
);

/// XHR `XMLHttpRequestEventTarget`.
const EVENT_TARGET: InterfaceDef = InterfaceDef {
    name: "XMLHttpRequestEventTarget",
    parent: Some("EventTarget"),
    constructor: None,
    constructor_length: 0,
    methods: &[],
    attributes: &[
        AttributeDef {
            name: "onloadstart",
            get: get_onloadstart,
            set: Some(set_onloadstart),
        },
        AttributeDef {
            name: "onprogress",
            get: get_onprogress,
            set: Some(set_onprogress),
        },
        AttributeDef {
            name: "onabort",
            get: get_onabort,
            set: Some(set_onabort),
        },
        AttributeDef {
            name: "onerror",
            get: get_onerror,
            set: Some(set_onerror),
        },
        AttributeDef {
            name: "onload",
            get: get_onload,
            set: Some(set_onload),
        },
        AttributeDef {
            name: "ontimeout",
            get: get_ontimeout,
            set: Some(set_ontimeout),
        },
        AttributeDef {
            name: "onloadend",
            get: get_onloadend,
            set: Some(set_onloadend),
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

const UPLOAD: InterfaceDef = InterfaceDef {
    name: "XMLHttpRequestUpload",
    parent: Some("XMLHttpRequestEventTarget"),
    constructor: None,
    constructor_length: 0,
    methods: &[],
    attributes: &[],
    constants: &[],
    static_methods: &[],
    global: true,
};

const STATES: &[ConstantDef] = &[
    ConstantDef {
        name: "UNSENT",
        value: 0.0,
    },
    ConstantDef {
        name: "OPENED",
        value: 1.0,
    },
    ConstantDef {
        name: "HEADERS_RECEIVED",
        value: 2.0,
    },
    ConstantDef {
        name: "LOADING",
        value: 3.0,
    },
    ConstantDef {
        name: "DONE",
        value: 4.0,
    },
];

const XHR: InterfaceDef = InterfaceDef {
    name: "XMLHttpRequest",
    parent: Some("XMLHttpRequestEventTarget"),
    constructor: Some(construct),
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "open",
            length: 2,
            f: open,
        },
        MethodDef {
            name: "setRequestHeader",
            length: 2,
            f: set_request_header,
        },
        MethodDef {
            name: "send",
            length: 0,
            f: send,
        },
        MethodDef {
            name: "abort",
            length: 0,
            f: abort,
        },
        MethodDef {
            name: "getResponseHeader",
            length: 1,
            f: get_response_header,
        },
        MethodDef {
            name: "getAllResponseHeaders",
            length: 0,
            f: get_all_response_headers,
        },
        MethodDef {
            name: "overrideMimeType",
            length: 1,
            f: override_mime_type,
        },
    ],
    attributes: &[
        AttributeDef {
            name: "onreadystatechange",
            get: get_onreadystatechange,
            set: Some(set_onreadystatechange),
        },
        AttributeDef {
            name: "readyState",
            get: ready_state,
            set: None,
        },
        AttributeDef {
            name: "timeout",
            get: get_timeout,
            set: Some(set_timeout),
        },
        AttributeDef {
            name: "withCredentials",
            get: get_with_credentials,
            set: Some(set_with_credentials),
        },
        AttributeDef {
            name: "upload",
            get: upload,
            set: None,
        },
        AttributeDef {
            name: "responseURL",
            get: response_url,
            set: None,
        },
        AttributeDef {
            name: "status",
            get: status,
            set: None,
        },
        AttributeDef {
            name: "statusText",
            get: status_text,
            set: None,
        },
        AttributeDef {
            name: "responseType",
            get: get_response_type,
            set: Some(set_response_type),
        },
        AttributeDef {
            name: "response",
            get: response,
            set: None,
        },
        AttributeDef {
            name: "responseText",
            get: response_text,
            set: None,
        },
        AttributeDef {
            name: "responseXML",
            get: response_xml,
            set: None,
        },
    ],
    constants: STATES,
    static_methods: &[],
    global: true,
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&EVENT_TARGET)?;
    realm.define_interface(&UPLOAD)?;
    realm.define_interface(&XHR)
}
