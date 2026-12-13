//! `Response` (Fetch §5.5) and the responses `fetch()` produces.

use std::cell::RefCell;
use std::rc::Rc;

use ferrite_net::{ResponseHead, ResponseType};
use ferrite_script::{
    AttributeDef, CallArgs, ErrorKind, HostData, InterfaceDef, MethodDef, Object, Realm, Throw,
    Value,
};
use url::Url;

use super::super::body::extract;
use super::super::webidl::{dictionary_member, dom_string, require_args, this_data};
use super::super::with_page;
use super::headers::{Guard, HeaderList, HeadersData, byte_string, fill, new_headers};
use super::payload::{Body, HasBody, SharedBody};
use super::{new_object, type_error};

body_mixin!(ResponseData);

/// Fetch §2.2.6 "response type".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Basic,
    Cors,
    Default,
    Error,
    Opaque,
    OpaqueRedirect,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Basic => "basic",
            Kind::Cors => "cors",
            Kind::Default => "default",
            Kind::Error => "error",
            Kind::Opaque => "opaque",
            Kind::OpaqueRedirect => "opaqueredirect",
        }
    }
}

/// The host data of a `Response`: its response (Fetch §2.2.6).
pub(super) struct ResponseData {
    kind: Kind,
    /// The response's URL (the last of its URL list), if it has one.
    url: Option<Url>,
    status: u16,
    status_text: String,
    headers: Rc<HeadersData>,
    headers_object: Object,
    body: RefCell<Option<Body>>,
    redirected: bool,
}

impl HasBody for ResponseData {
    fn body(&self) -> &RefCell<Option<Body>> {
        &self.body
    }

    fn headers(&self) -> &HeadersData {
        &self.headers
    }
}

/// Fetch §2.2.6 "null body status".
fn is_null_body_status(status: u16) -> bool {
    matches!(status, 101 | 103 | 204 | 205 | 304)
}

/// Fetch §3.? "reason-phrase token": HTAB, SP, VCHAR, obs-text.
fn is_reason_phrase(text: &str) -> bool {
    text.chars().all(|c| {
        c == '\t'
            || c == ' '
            || ('\u{21}'..='\u{7e}').contains(&c)
            || ('\u{80}'..='\u{ff}').contains(&c)
    })
}

/// What a new response is made of.
struct Parts {
    kind: Kind,
    url: Option<Url>,
    status: u16,
    status_text: String,
    headers: HeaderList,
    guard: Guard,
    body: Option<Body>,
    redirected: bool,
}

/// A response with the given parts and a new `Headers` object.
fn make(realm: &mut dyn Realm, parts: Parts) -> Result<Rc<ResponseData>, Throw> {
    let Parts {
        kind,
        url,
        status,
        status_text,
        headers,
        guard,
        body,
        redirected,
    } = parts;
    let (headers_object, headers) = new_headers(realm, headers, guard)?;
    Ok(Rc::new(ResponseData {
        kind,
        url,
        status,
        status_text,
        headers,
        headers_object,
        body: RefCell::new(body),
        redirected,
    }))
}

fn response_object(
    realm: &mut dyn Realm,
    args: Option<&CallArgs<'_>>,
    data: Rc<ResponseData>,
) -> Result<Object, Throw> {
    let host_data: HostData = data;
    match args {
        Some(args) => new_object(realm, args, "Response", host_data),
        None => realm.new_platform_object("Response", host_data),
    }
}

/// The `Response` of a network response head (Fetch §4 "main fetch"
/// returns it filtered by its type): what script may see of it. Returns
/// the object and the body that is still arriving (none for responses
/// that have no body for script).
pub(super) fn from_head(
    realm: &mut dyn Realm,
    head: &ResponseHead,
) -> Result<(Object, Option<Rc<SharedBody>>), Throw> {
    let status = head.status.as_u16();
    let (kind, url, status, status_text, headers) = match head.response_type {
        ResponseType::Basic => (
            Kind::Basic,
            Some(head.url.clone()),
            status,
            head.status_text.clone(),
            HeaderList::from_net(&head.visible_headers()),
        ),
        ResponseType::Cors => (
            Kind::Cors,
            Some(head.url.clone()),
            status,
            head.status_text.clone(),
            HeaderList::from_net(&head.visible_headers()),
        ),
        ResponseType::Opaque => (Kind::Opaque, None, 0, String::new(), HeaderList::new()),
        ResponseType::OpaqueRedirect => (
            Kind::OpaqueRedirect,
            Some(head.url.clone()),
            0,
            String::new(),
            HeaderList::new(),
        ),
    };
    let shared = (matches!(kind, Kind::Basic | Kind::Cors) && !is_null_body_status(status))
        .then(SharedBody::loading);
    let data = make(
        realm,
        Parts {
            kind,
            url,
            status,
            status_text,
            headers,
            guard: Guard::Immutable,
            body: shared.clone().map(Body::new),
            redirected: head.redirected && matches!(kind, Kind::Basic | Kind::Cors),
        },
    )?;
    Ok((response_object(realm, None, data)?, shared))
}

/// Fetch §5.5 "initialize a response": validate and apply `ResponseInit`
/// members to a new response with `body` (extracted bytes and the type
/// they imply).
fn initialize(
    realm: &mut dyn Realm,
    init: &Value,
    body: Option<(ferrite_net::Bytes, Option<String>)>,
) -> Result<Rc<ResponseData>, Throw> {
    // Members in lexicographic order: headers, status, statusText.
    let headers_init = dictionary_member(realm, init, "headers")?;
    let status = match dictionary_member(realm, init, "status")? {
        Value::Undefined => 200.0,
        v => {
            let x = realm.to_number(&v)?;
            // [EnforceRange] unsigned short.
            let x = x.trunc();
            if !x.is_finite() || !(0.0..=65535.0).contains(&x) {
                return Err(type_error(
                    realm,
                    "Failed to construct 'Response': Value is outside the 'unsigned short' value range.",
                ));
            }
            x
        }
    };
    let status_text = match dictionary_member(realm, init, "statusText")? {
        Value::Undefined => String::new(),
        v => byte_string(realm, &v)?,
    };
    if !(200.0..=599.0).contains(&status) {
        return Err(realm.new_error(
            ErrorKind::RangeError,
            "Failed to construct 'Response': The status provided is outside the range [200, 599].",
        ));
    }
    let status = status as u16;
    if !is_reason_phrase(&status_text) {
        return Err(type_error(
            realm,
            "Failed to construct 'Response': Invalid statusText.",
        ));
    }
    let headers = Rc::new(HeadersData::new(HeaderList::new(), Guard::Response));
    fill(realm, &headers, &headers_init)?;
    let body = match body {
        Some((bytes, content_type)) => {
            if is_null_body_status(status) {
                return Err(type_error(
                    realm,
                    "Failed to construct 'Response': Response with null body status cannot have body.",
                ));
            }
            if let Some(content_type) = content_type
                && !headers.contains("content-type")
            {
                headers
                    .append("content-type", &content_type)
                    .map_err(|message| type_error(realm, message))?;
            }
            Some(Body::new(SharedBody::complete(bytes)))
        }
        None => None,
    };
    let host_data: HostData = headers.clone();
    let headers_object = realm.new_platform_object("Headers", host_data)?;
    Ok(Rc::new(ResponseData {
        kind: Kind::Default,
        url: None,
        status,
        status_text,
        headers,
        headers_object,
        body: RefCell::new(body),
        redirected: false,
    }))
}

/// `new Response(body = null, init = {})` (Fetch §5.5).
fn construct(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let body = match args.arg(0) {
        Value::Undefined | Value::Null => None,
        value => {
            let extracted = extract(realm, value)?;
            Some((extracted.bytes, extracted.content_type))
        }
    };
    let data = initialize(realm, args.arg(1), body)?;
    Ok(Value::Object(response_object(realm, Some(args), data)?))
}

/// `Response.error()`.
fn static_error(realm: &mut dyn Realm, _: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = make(
        realm,
        Parts {
            kind: Kind::Error,
            url: None,
            status: 0,
            status_text: String::new(),
            headers: HeaderList::new(),
            guard: Guard::Immutable,
            body: None,
            redirected: false,
        },
    )?;
    Ok(Value::Object(response_object(realm, None, data)?))
}

/// `Response.redirect(url, status = 302)`.
fn static_redirect(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    require_args(realm, args, 1, "redirect")?;
    let text = dom_string(realm, args.arg(0))?;
    let status = match args.arg(1) {
        Value::Undefined => 302.0,
        v => {
            let x = realm.to_number(v)?.trunc();
            if !x.is_finite() || !(0.0..=65535.0).contains(&x) {
                return Err(type_error(
                    realm,
                    "Failed to execute 'redirect' on 'Response': Value is outside the 'unsigned short' value range.",
                ));
            }
            x
        }
    };
    let Some(url) = with_page(realm, |page| page.resolve(&text))? else {
        return Err(type_error(
            realm,
            &format!("Failed to execute 'redirect' on 'Response': Invalid URL {text}"),
        ));
    };
    if !matches!(status as u16, 301 | 302 | 303 | 307 | 308) {
        return Err(realm.new_error(
            ErrorKind::RangeError,
            "Failed to execute 'redirect' on 'Response': Invalid status code",
        ));
    }
    let mut headers = HeaderList::new();
    headers.append("location", url.as_str());
    let data = make(
        realm,
        Parts {
            kind: Kind::Default,
            url: None,
            status: status as u16,
            status_text: String::new(),
            headers,
            guard: Guard::Immutable,
            body: None,
            redirected: false,
        },
    )?;
    Ok(Value::Object(response_object(realm, None, data)?))
}

/// `Response.json(data, init = {})`: a JSON body.
fn static_json(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    require_args(realm, args, 1, "json")?;
    let Some(text) = realm.json_stringify(args.arg(0))? else {
        return Err(type_error(
            realm,
            "Failed to execute 'json' on 'Response': The data is not JSON serializable",
        ));
    };
    let data = initialize(
        realm,
        args.arg(1),
        Some((text.into_bytes().into(), Some("application/json".into()))),
    )?;
    Ok(Value::Object(response_object(realm, None, data)?))
}

fn type_(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_data::<ResponseData>(realm, args)?.kind.as_str().into())
}

fn url(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_data::<ResponseData>(realm, args)?;
    Ok(match &this.url {
        Some(url) => {
            let mut url = url.clone();
            url.set_fragment(None);
            url.as_str().into()
        }
        None => "".into(),
    })
}

fn redirected(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::Bool(
        this_data::<ResponseData>(realm, args)?.redirected,
    ))
}

fn status(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::Number(f64::from(
        this_data::<ResponseData>(realm, args)?.status,
    )))
}

fn ok(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::Bool(
        (200..=299).contains(&this_data::<ResponseData>(realm, args)?.status),
    ))
}

fn status_text(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_data::<ResponseData>(realm, args)?
        .status_text
        .clone()
        .into())
}

fn headers(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::Object(
        this_data::<ResponseData>(realm, args)?
            .headers_object
            .clone(),
    ))
}

/// `clone()` (Fetch §5.5): TypeError if the body was used; the clone
/// shares the body's bytes, which may still be arriving.
fn clone(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_data::<ResponseData>(realm, args)?;
    if super::payload::body_used(&*this) {
        return Err(type_error(
            realm,
            "Failed to execute 'clone' on 'Response': Response body is already used",
        ));
    }
    let data = make(
        realm,
        Parts {
            kind: this.kind,
            url: this.url.clone(),
            status: this.status,
            status_text: this.status_text.clone(),
            headers: this.headers.snapshot(),
            guard: this.headers.guard(),
            body: this.body.borrow().as_ref().map(Body::tee),
            redirected: this.redirected,
        },
    )?;
    Ok(Value::Object(response_object(realm, None, data)?))
}

/// Fetch §5.5 `Response`. `body` is undefined: there are no streams (see the
/// module docs of [`super`]).
const RESPONSE: InterfaceDef = InterfaceDef {
    name: "Response",
    parent: None,
    constructor: Some(construct),
    constructor_length: 0,
    methods: &[
        MethodDef {
            name: "clone",
            length: 0,
            f: clone,
        },
        MethodDef {
            name: "arrayBuffer",
            length: 0,
            f: array_buffer,
        },
        MethodDef {
            name: "blob",
            length: 0,
            f: blob,
        },
        MethodDef {
            name: "bytes",
            length: 0,
            f: bytes,
        },
        MethodDef {
            name: "formData",
            length: 0,
            f: form_data,
        },
        MethodDef {
            name: "json",
            length: 0,
            f: json,
        },
        MethodDef {
            name: "text",
            length: 0,
            f: text,
        },
    ],
    attributes: &[
        AttributeDef {
            name: "type",
            get: type_,
            set: None,
        },
        AttributeDef {
            name: "url",
            get: self::url,
            set: None,
        },
        AttributeDef {
            name: "redirected",
            get: redirected,
            set: None,
        },
        AttributeDef {
            name: "status",
            get: self::status,
            set: None,
        },
        AttributeDef {
            name: "ok",
            get: ok,
            set: None,
        },
        AttributeDef {
            name: "statusText",
            get: status_text,
            set: None,
        },
        AttributeDef {
            name: "headers",
            get: self::headers,
            set: None,
        },
        AttributeDef {
            name: "bodyUsed",
            get: body_used,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[
        MethodDef {
            name: "error",
            length: 0,
            f: static_error,
        },
        MethodDef {
            name: "redirect",
            length: 1,
            f: static_redirect,
        },
        MethodDef {
            name: "json",
            length: 1,
            f: static_json,
        },
    ],
    global: true,
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&RESPONSE)
}
