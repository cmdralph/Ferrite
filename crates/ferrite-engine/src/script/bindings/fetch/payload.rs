//! Bodies (Fetch §2.2.4 "body", §5.1 "Body mixin"): the bytes of a request
//! or response, which for a response may still be arriving, shared by a
//! response and its clones.
//!
//! A [`SharedBody`] collects the chunks the network delivers and settles
//! the promises of reads (`text()`, `json()`, …) waiting for it when it
//! completes or fails. Each `Request`/`Response` has its own [`Body`] over
//! one `SharedBody`, with its own "used" flag, so `clone()` shares the
//! bytes (also while they arrive) without copying them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use ferrite_net::{Bytes, MimeType};
use ferrite_script::{Deferred, Realm, Throw, Value};

use super::super::body::{BodyKind, package};
use super::headers::HeadersData;
use super::{settle, type_error};

/// Why a body failed.
#[derive(Clone, Debug)]
pub(super) enum Failure {
    /// A network error.
    Network,
    /// The fetch was aborted with this reason.
    Aborted(Value),
}

/// The bytes collected so far. The first chunk is kept as it came (the
/// common single-chunk body is never copied); later ones are appended to
/// one buffer.
enum Buffer {
    Empty,
    One(Bytes),
    Many(Vec<u8>),
}

enum Phase {
    Loading,
    Complete,
    Failed(Failure),
}

struct Waiter {
    deferred: Deferred,
    kind: BodyKind,
    mime: Option<MimeType>,
}

struct Inner {
    buffer: Buffer,
    phase: Phase,
    waiters: Vec<Waiter>,
}

/// A body's bytes.
pub(super) struct SharedBody {
    inner: RefCell<Inner>,
}

impl SharedBody {
    /// A body that is complete already.
    pub(super) fn complete(bytes: Bytes) -> Rc<Self> {
        Rc::new(Self {
            inner: RefCell::new(Inner {
                buffer: Buffer::One(bytes),
                phase: Phase::Complete,
                waiters: Vec::new(),
            }),
        })
    }

    /// A body whose bytes are still arriving.
    pub(super) fn loading() -> Rc<Self> {
        Rc::new(Self {
            inner: RefCell::new(Inner {
                buffer: Buffer::Empty,
                phase: Phase::Loading,
                waiters: Vec::new(),
            }),
        })
    }

    /// Append a chunk.
    pub(super) fn push(&self, chunk: Bytes) {
        let mut inner = self.inner.borrow_mut();
        if !matches!(inner.phase, Phase::Loading) || chunk.is_empty() {
            return;
        }
        inner.buffer = match std::mem::replace(&mut inner.buffer, Buffer::Empty) {
            Buffer::Empty => Buffer::One(chunk),
            Buffer::One(first) => {
                let mut all = Vec::with_capacity(first.len() + chunk.len());
                all.extend_from_slice(&first);
                all.extend_from_slice(&chunk);
                Buffer::Many(all)
            }
            Buffer::Many(mut all) => {
                all.extend_from_slice(&chunk);
                Buffer::Many(all)
            }
        };
    }

    /// The bytes received so far.
    pub(super) fn with_bytes<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        match &self.inner.borrow().buffer {
            Buffer::Empty => f(&[]),
            Buffer::One(bytes) => f(bytes),
            Buffer::Many(bytes) => f(bytes),
        }
    }

    /// How many bytes were received so far.
    pub(super) fn len(&self) -> usize {
        self.with_bytes(<[u8]>::len)
    }

    /// The whole body as shared bytes (no copy), if it is complete.
    pub(super) fn bytes(&self) -> Option<Bytes> {
        let mut inner = self.inner.borrow_mut();
        if !matches!(inner.phase, Phase::Complete) {
            return None;
        }
        Some(Self::freeze(&mut inner.buffer))
    }

    fn freeze(buffer: &mut Buffer) -> Bytes {
        let bytes = match std::mem::replace(buffer, Buffer::Empty) {
            Buffer::Empty => Bytes::new(),
            Buffer::One(bytes) => bytes,
            Buffer::Many(all) => Bytes::from(all),
        };
        *buffer = Buffer::One(bytes.clone());
        bytes
    }

    /// The network delivered the whole body: settle the waiting reads.
    pub(super) fn finish(&self, realm: &mut dyn Realm) {
        let (waiters, bytes) = {
            let mut inner = self.inner.borrow_mut();
            if !matches!(inner.phase, Phase::Loading) {
                return;
            }
            inner.phase = Phase::Complete;
            let bytes = Self::freeze(&mut inner.buffer);
            (std::mem::take(&mut inner.waiters), bytes)
        };
        for waiter in waiters {
            let outcome = package(realm, waiter.kind, &bytes, waiter.mime.as_ref());
            // Settling a promise cannot throw.
            let _ = settle(realm, &waiter.deferred, outcome);
        }
    }

    /// The body failed: reject the waiting reads, and every later one.
    pub(super) fn fail(&self, realm: &mut dyn Realm, failure: Failure) {
        let waiters = {
            let mut inner = self.inner.borrow_mut();
            if !matches!(inner.phase, Phase::Loading) {
                return;
            }
            inner.phase = Phase::Failed(failure.clone());
            inner.buffer = Buffer::Empty;
            std::mem::take(&mut inner.waiters)
        };
        for waiter in waiters {
            let error = failure_error(realm, &failure);
            let _ = settle(realm, &waiter.deferred, Err(error));
        }
    }

    /// Read the body, of MIME type `mime`, as `kind` (Fetch §5.1 "consume
    /// body"): a promise.
    fn read(&self, realm: &mut dyn Realm, kind: BodyKind, mime: Option<MimeType>) -> Value {
        let deferred = realm.new_promise();
        let outcome = {
            let mut inner = self.inner.borrow_mut();
            match &inner.phase {
                Phase::Loading => {
                    inner.waiters.push(Waiter {
                        deferred: deferred.clone(),
                        kind,
                        mime,
                    });
                    return Value::Object(deferred.promise);
                }
                Phase::Complete => Ok(Self::freeze(&mut inner.buffer)),
                Phase::Failed(failure) => Err(failure.clone()),
            }
        };
        let outcome = match outcome {
            Ok(bytes) => package(realm, kind, &bytes, mime.as_ref()),
            Err(failure) => Err(failure_error(realm, &failure)),
        };
        let _ = settle(realm, &deferred, outcome);
        Value::Object(deferred.promise)
    }
}

fn failure_error(realm: &mut dyn Realm, failure: &Failure) -> Throw {
    match failure {
        Failure::Network => type_error(realm, "Failed to read the body: network error"),
        Failure::Aborted(reason) => Throw(reason.clone()),
    }
}

/// A request's or response's body: shared bytes and whether this object
/// has used (disturbed) them.
#[derive(Clone)]
pub(super) struct Body {
    pub(super) shared: Rc<SharedBody>,
    used: Rc<Cell<bool>>,
}

impl Body {
    pub(super) fn new(shared: Rc<SharedBody>) -> Self {
        Self {
            shared,
            used: Rc::new(Cell::new(false)),
        }
    }

    /// Fetch "unusable": the body has been used.
    pub(super) fn is_used(&self) -> bool {
        self.used.get()
    }

    pub(super) fn mark_used(&self) {
        self.used.set(true);
    }

    /// A body over the same bytes with its own "used" flag (`clone()`:
    /// Fetch "tee").
    pub(super) fn tee(&self) -> Self {
        Self::new(Rc::clone(&self.shared))
    }
}

/// Objects with a body (the `Body` mixin's `this`).
pub(super) trait HasBody: 'static {
    fn body(&self) -> &RefCell<Option<Body>>;
    fn headers(&self) -> &HeadersData;

    /// Fetch §5.1 "get the MIME type": what its `Content-Type` headers say.
    fn mime_type(&self) -> Option<MimeType> {
        MimeType::extract_from_headers(&self.headers().snapshot().to_net())
    }
}

/// `bodyUsed` (Fetch §5.1): true once the body was read.
pub(super) fn body_used(this: &impl HasBody) -> bool {
    this.body().borrow().as_ref().is_some_and(Body::is_used)
}

/// Fetch §5.1 "consume body": a promise for the body packaged as `kind`;
/// rejected with a TypeError when the body was used already. A null body
/// reads as empty.
pub(super) fn consume(realm: &mut dyn Realm, this: &impl HasBody, kind: BodyKind) -> Value {
    let body = this.body().borrow().clone();
    let mime = this.mime_type();
    let Some(body) = body else {
        let deferred = realm.new_promise();
        let outcome = package(realm, kind, &Bytes::new(), mime.as_ref());
        let _ = settle(realm, &deferred, outcome);
        return Value::Object(deferred.promise);
    };
    if body.is_used() {
        let deferred = realm.new_promise();
        let error = type_error(realm, "Body is unusable: Body has already been read");
        let _ = settle(realm, &deferred, Err(error));
        return Value::Object(deferred.promise);
    }
    body.mark_used();
    body.shared.read(realm, kind, mime)
}

/// A `Body` mixin operation on a `T` (`text()`, `json()`, …): a promise
/// for the packaged body, rejected when `this` is not a `T`.
pub(super) fn body_op<T: HasBody>(
    realm: &mut dyn Realm,
    args: &ferrite_script::CallArgs<'_>,
    kind: BodyKind,
) -> Result<Value, Throw> {
    match super::super::webidl::data_of::<T>(realm, args.this) {
        Some(this) => Ok(consume(realm, &*this, kind)),
        None => {
            let error = type_error(realm, "Illegal invocation");
            Ok(super::rejected_promise(realm, error))
        }
    }
}

/// Define the `Body` mixin's operations (Fetch §5.1) for the interface
/// whose host data is `$ty`, as functions `array_buffer`, `blob`, `bytes`,
/// `form_data`, `json` and `text`.
macro_rules! body_mixin {
    ($ty:ty) => {
        fn array_buffer(
            realm: &mut dyn ferrite_script::Realm,
            args: &ferrite_script::CallArgs<'_>,
        ) -> Result<ferrite_script::Value, ferrite_script::Throw> {
            super::payload::body_op::<$ty>(realm, args, super::super::body::BodyKind::ArrayBuffer)
        }
        fn blob(
            realm: &mut dyn ferrite_script::Realm,
            args: &ferrite_script::CallArgs<'_>,
        ) -> Result<ferrite_script::Value, ferrite_script::Throw> {
            super::payload::body_op::<$ty>(realm, args, super::super::body::BodyKind::Blob)
        }
        fn bytes(
            realm: &mut dyn ferrite_script::Realm,
            args: &ferrite_script::CallArgs<'_>,
        ) -> Result<ferrite_script::Value, ferrite_script::Throw> {
            super::payload::body_op::<$ty>(realm, args, super::super::body::BodyKind::Bytes)
        }
        fn form_data(
            realm: &mut dyn ferrite_script::Realm,
            args: &ferrite_script::CallArgs<'_>,
        ) -> Result<ferrite_script::Value, ferrite_script::Throw> {
            super::payload::body_op::<$ty>(realm, args, super::super::body::BodyKind::FormData)
        }
        fn json(
            realm: &mut dyn ferrite_script::Realm,
            args: &ferrite_script::CallArgs<'_>,
        ) -> Result<ferrite_script::Value, ferrite_script::Throw> {
            super::payload::body_op::<$ty>(realm, args, super::super::body::BodyKind::Json)
        }
        fn text(
            realm: &mut dyn ferrite_script::Realm,
            args: &ferrite_script::CallArgs<'_>,
        ) -> Result<ferrite_script::Value, ferrite_script::Throw> {
            super::payload::body_op::<$ty>(realm, args, super::super::body::BodyKind::Text)
        }
        fn body_used(
            realm: &mut dyn ferrite_script::Realm,
            args: &ferrite_script::CallArgs<'_>,
        ) -> Result<ferrite_script::Value, ferrite_script::Throw> {
            let this = super::super::webidl::this_data::<$ty>(realm, args)?;
            Ok(ferrite_script::Value::Bool(super::payload::body_used(
                &*this,
            )))
        }
    };
}
