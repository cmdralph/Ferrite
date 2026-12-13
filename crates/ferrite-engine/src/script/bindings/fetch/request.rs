//! `Request` (Fetch §5.4) and the request algorithms `fetch()` shares with
//! it: the constructor's validation, `clone()`, and building the network
//! request.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use ferrite_net::{
    CacheMode, CredentialsMode, Destination, Method, RedirectMode, Referrer, ReferrerPolicy,
    RequestMode,
};
use ferrite_script::{
    AttributeDef, CallArgs, HostData, InterfaceDef, MethodDef, Object, Realm, Throw, Value,
};
use url::Url;

use super::super::body::extract;
use super::super::events::abort::SignalRef;
use super::super::webidl::{
    boolean, data_of, dictionary_member, dom_string, require_args, this_data,
};
use super::super::with_page;
use super::headers::{
    Guard, HeaderList, HeadersData, byte_string, fill, is_forbidden_method, is_name,
};
use super::payload::{Body, HasBody, SharedBody};
use super::{following_signal, new_object, signal_ref, type_error};
use crate::page::Page;

body_mixin!(RequestData);

/// Declare an enum of WebIDL string values.
macro_rules! string_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(super) enum $name { $($variant),+ }

        impl $name {
            pub(super) fn parse(text: &str) -> Option<Self> {
                match text {
                    $($text => Some(Self::$variant),)+
                    _ => None,
                }
            }

            pub(super) fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }
    };
}

string_enum!(
    /// `RequestMode` (`navigate` is parsed but never accepted).
    Mode {
        SameOrigin => "same-origin",
        NoCors => "no-cors",
        Cors => "cors",
        Navigate => "navigate",
    }
);
string_enum!(
    /// `RequestCredentials`.
    Credentials {
        Omit => "omit",
        SameOrigin => "same-origin",
        Include => "include",
    }
);
string_enum!(
    /// `RequestCache`.
    Cache {
        Default => "default",
        NoStore => "no-store",
        Reload => "reload",
        Revalidate => "no-cache",
        Force => "force-cache",
        OnlyIfCached => "only-if-cached",
    }
);
string_enum!(
    /// `RequestRedirect`.
    Redirect {
        Follow => "follow",
        Error => "error",
        Manual => "manual",
    }
);
/// `RequestPriority`: only validated.
fn parse_priority(text: &str) -> Option<()> {
    matches!(text, "high" | "low" | "auto").then_some(())
}

/// A request's referrer (Fetch §2.2.5): no referrer, "client" (the
/// document), or a URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ReferrerValue {
    NoReferrer,
    Client,
    Url(Url),
}

/// The host data of a `Request`: its request (Fetch §2.2.5 "request").
pub(super) struct RequestData {
    pub(super) method: String,
    pub(super) url: Url,
    pub(super) headers: Rc<HeadersData>,
    headers_object: Object,
    body: RefCell<Option<Body>>,
    pub(super) referrer: ReferrerValue,
    /// `None`: the empty string, the document's policy.
    pub(super) referrer_policy: Option<ReferrerPolicy>,
    pub(super) mode: Mode,
    pub(super) credentials: Credentials,
    pub(super) cache: Cache,
    pub(super) redirect: Redirect,
    pub(super) integrity: String,
    pub(super) keepalive: bool,
    /// The request's own `AbortSignal` (following the one it was given).
    pub(super) signal: Object,
}

impl HasBody for RequestData {
    fn body(&self) -> &RefCell<Option<Body>> {
        &self.body
    }

    fn headers(&self) -> &HeadersData {
        &self.headers
    }
}

impl RequestData {
    /// The body's bytes (a request body is always complete).
    pub(super) fn body_bytes(&self) -> Option<ferrite_net::Bytes> {
        self.body.borrow().as_ref().and_then(|b| b.shared.bytes())
    }

    pub(super) fn signal_ref(&self, realm: &dyn Realm) -> Option<SignalRef> {
        signal_ref(realm, &self.signal)
    }
}

/// Fetch §3.1.1 "normalize a method": the methods HTTP defines in
/// uppercase are uppercased.
pub(super) fn normalize_method(method: &str) -> String {
    for known in ["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT"] {
        if known.eq_ignore_ascii_case(method) {
            return known.to_owned();
        }
    }
    method.to_owned()
}

/// Whether `method` is a CORS-safelisted method.
fn is_safelisted_method(method: &str) -> bool {
    matches!(method, "GET" | "HEAD" | "POST")
}

fn enum_error(realm: &mut dyn Realm, value: &str, type_name: &str) -> Throw {
    type_error(
        realm,
        &format!("The provided value '{value}' is not a valid enum value of type {type_name}."),
    )
}

/// A dictionary member that is an enum: `None` when absent.
fn enum_member<T>(
    realm: &mut dyn Realm,
    init: &Value,
    key: &str,
    type_name: &str,
    parse: fn(&str) -> Option<T>,
) -> Result<Option<T>, Throw> {
    match dictionary_member(realm, init, key)? {
        Value::Undefined => Ok(None),
        v => {
            let text = dom_string(realm, &v)?;
            match parse(&text) {
                Some(value) => Ok(Some(value)),
                None => Err(enum_error(realm, &text, type_name)),
            }
        }
    }
}

fn parse_policy(text: &str) -> Option<Option<ReferrerPolicy>> {
    if text.is_empty() {
        Some(None)
    } else {
        ReferrerPolicy::parse(text).map(Some)
    }
}

/// `RequestInit`'s members, read in WebIDL's lexicographic order.
#[derive(Default)]
struct Init {
    any: bool,
    body: Option<Value>,
    cache: Option<Cache>,
    credentials: Option<Credentials>,
    headers: Option<Value>,
    integrity: Option<String>,
    keepalive: Option<bool>,
    method: Option<String>,
    mode: Option<Mode>,
    redirect: Option<Redirect>,
    referrer: Option<String>,
    referrer_policy: Option<Option<ReferrerPolicy>>,
    /// `Some(None)`: explicitly null.
    signal: Option<Option<Value>>,
}

fn read_init(realm: &mut dyn Realm, init: &Value) -> Result<Init, Throw> {
    let mut out = Init::default();
    let present = |v: &Value| !v.is_undefined();
    // Dictionary conversion visits the members in lexicographic order.
    let body = dictionary_member(realm, init, "body")?;
    if present(&body) {
        out.any = true;
        out.body = Some(body);
    }
    out.cache = enum_member(realm, init, "cache", "RequestCache", Cache::parse)?;
    out.credentials = enum_member(
        realm,
        init,
        "credentials",
        "RequestCredentials",
        Credentials::parse,
    )?;
    enum_member(realm, init, "duplex", "RequestDuplex", |s| {
        (s == "half").then_some(())
    })?;
    let headers = dictionary_member(realm, init, "headers")?;
    if present(&headers) {
        out.any = true;
        out.headers = Some(headers);
    }
    let integrity = dictionary_member(realm, init, "integrity")?;
    if present(&integrity) {
        out.integrity = Some(dom_string(realm, &integrity)?);
    }
    let keepalive = dictionary_member(realm, init, "keepalive")?;
    if present(&keepalive) {
        out.keepalive = Some(boolean(&keepalive));
    }
    let method = dictionary_member(realm, init, "method")?;
    if present(&method) {
        out.method = Some(byte_string(realm, &method)?);
    }
    out.mode = enum_member(realm, init, "mode", "RequestMode", Mode::parse)?;
    enum_member(realm, init, "priority", "RequestPriority", parse_priority)?;
    out.redirect = enum_member(realm, init, "redirect", "RequestRedirect", Redirect::parse)?;
    let referrer = dictionary_member(realm, init, "referrer")?;
    if present(&referrer) {
        out.referrer = Some(dom_string(realm, &referrer)?);
    }
    out.referrer_policy = enum_member(
        realm,
        init,
        "referrerPolicy",
        "ReferrerPolicy",
        parse_policy,
    )?;
    let signal = dictionary_member(realm, init, "signal")?;
    match &signal {
        Value::Undefined => {}
        Value::Null => {
            out.any = true;
            out.signal = Some(None);
        }
        Value::Object(o) if signal_ref(realm, o).is_some() => {
            out.any = true;
            out.signal = Some(Some(signal.clone()));
        }
        _ => {
            return Err(type_error(
                realm,
                "Failed to construct 'Request': member signal is not of type AbortSignal.",
            ));
        }
    }
    // `window` must be null (or absent).
    let window = dictionary_member(realm, init, "window")?;
    if !window.is_nullish() {
        return Err(type_error(
            realm,
            "Failed to construct 'Request': member window must be null.",
        ));
    }
    out.any |= out.cache.is_some()
        || out.credentials.is_some()
        || out.integrity.is_some()
        || out.keepalive.is_some()
        || out.method.is_some()
        || out.mode.is_some()
        || out.redirect.is_some()
        || out.referrer.is_some()
        || out.referrer_policy.is_some();
    Ok(out)
}

/// Parse `text` against the document's base URL (a script-visible API
/// URL): `None` when it does not parse.
fn parse_url(realm: &mut dyn Realm, text: &str) -> Result<Option<Url>, Throw> {
    with_page(realm, |page| page.resolve(text))
}

/// Fetch §5.4 "new Request(input, init)", up to the `Request` object.
pub(super) fn build(
    realm: &mut dyn Realm,
    input: &Value,
    init: &Value,
) -> Result<Rc<RequestData>, Throw> {
    // Step 5 and 6: the input's request, or a new one for a URL.
    let input_request = data_of::<RequestData>(realm, input);
    let mut method;
    let url;
    let mut referrer;
    let mut referrer_policy;
    let mut mode;
    let mut credentials;
    let mut cache;
    let mut redirect;
    let mut integrity;
    let mut keepalive;
    let source_headers: HeaderList;
    let mut signal_source: Option<Value> = None;
    match &input_request {
        Some(request) => {
            method = request.method.clone();
            url = request.url.clone();
            referrer = request.referrer.clone();
            referrer_policy = request.referrer_policy;
            mode = request.mode;
            credentials = request.credentials;
            cache = request.cache;
            redirect = request.redirect;
            integrity = request.integrity.clone();
            keepalive = request.keepalive;
            source_headers = request.headers.snapshot();
            signal_source = Some(Value::Object(request.signal.clone()));
        }
        None => {
            let text = dom_string(realm, input)?;
            let Some(parsed) = parse_url(realm, &text)? else {
                return Err(type_error(
                    realm,
                    &format!("Failed to construct 'Request': Failed to parse URL from {text}"),
                ));
            };
            if !parsed.username().is_empty() || parsed.password().is_some() {
                return Err(type_error(
                    realm,
                    &format!(
                        "Failed to construct 'Request': Request cannot be constructed from a URL that includes credentials: {text}"
                    ),
                ));
            }
            method = "GET".to_owned();
            url = parsed;
            referrer = ReferrerValue::Client;
            referrer_policy = None;
            mode = Mode::Cors;
            credentials = Credentials::SameOrigin;
            cache = Cache::Default;
            redirect = Redirect::Follow;
            integrity = String::new();
            keepalive = false;
            source_headers = HeaderList::new();
        }
    }
    let init = read_init(realm, init)?;

    // Step 12 onwards: a non-empty init resets the referrer (§5.4 step 14).
    if init.any {
        if mode == Mode::Navigate {
            mode = Mode::SameOrigin;
        }
        referrer = ReferrerValue::Client;
        referrer_policy = None;
    }
    if let Some(text) = &init.referrer {
        referrer = if text.is_empty() {
            ReferrerValue::NoReferrer
        } else {
            let Some(parsed) = parse_url(realm, text)? else {
                return Err(type_error(
                    realm,
                    &format!("Failed to construct 'Request': Invalid referrer URL {text}"),
                ));
            };
            let own_origin = with_page(realm, |page| page.url.origin())?;
            if (parsed.scheme() == "about" && parsed.path() == "client")
                || parsed.origin() != own_origin
            {
                ReferrerValue::Client
            } else {
                ReferrerValue::Url(parsed)
            }
        };
    }
    if let Some(policy) = init.referrer_policy {
        referrer_policy = policy;
    }
    if let Some(m) = init.mode {
        mode = m;
    }
    if mode == Mode::Navigate {
        return Err(type_error(
            realm,
            "Failed to construct 'Request': Cannot construct a Request with a RequestInit whose mode member is set as 'navigate'.",
        ));
    }
    if let Some(c) = init.credentials {
        credentials = c;
    }
    if let Some(c) = init.cache {
        cache = c;
    }
    if cache == Cache::OnlyIfCached && mode != Mode::SameOrigin {
        return Err(type_error(
            realm,
            "Failed to construct 'Request': 'only-if-cached' can be set only with 'same-origin' mode.",
        ));
    }
    if let Some(r) = init.redirect {
        redirect = r;
    }
    if let Some(i) = init.integrity {
        integrity = i;
    }
    if let Some(k) = init.keepalive {
        keepalive = k;
    }
    if let Some(m) = &init.method {
        if !is_name(m) {
            return Err(type_error(
                realm,
                &format!("Failed to construct 'Request': '{m}' is not a valid HTTP method."),
            ));
        }
        if is_forbidden_method(m) {
            return Err(type_error(
                realm,
                &format!("Failed to construct 'Request': '{m}' HTTP method is unsupported."),
            ));
        }
        method = normalize_method(m);
    }
    if mode == Mode::NoCors {
        if !is_safelisted_method(&method) {
            return Err(type_error(
                realm,
                &format!(
                    "Failed to construct 'Request': '{method}' is unsupported in no-cors mode."
                ),
            ));
        }
        if !integrity.is_empty() {
            return Err(type_error(
                realm,
                "Failed to construct 'Request': integrity is not allowed in no-cors mode.",
            ));
        }
    }
    // The signal (§5.4 steps 27-29).
    match init.signal {
        Some(Some(signal)) => signal_source = Some(signal),
        Some(None) => signal_source = None,
        None => {}
    }
    let signal = following_signal(realm, signal_source.as_ref())?;

    // Headers (steps 32-33).
    let guard = if mode == Mode::NoCors {
        Guard::RequestNoCors
    } else {
        Guard::Request
    };
    let headers = Rc::new(HeadersData::new(HeaderList::new(), guard));
    match &init.headers {
        Some(value) => fill(realm, &headers, value)?,
        None => {
            for (name, value) in source_headers.iter() {
                // Every name and value was valid when the list was built.
                let _ = headers.append(name, value);
            }
        }
    }

    // Body (steps 34-37).
    let init_body = match &init.body {
        Some(Value::Null) | None => None,
        Some(value) => Some(value),
    };
    let input_body = input_request.as_ref().and_then(|r| r.body.borrow().clone());
    if (init_body.is_some() || input_body.is_some()) && matches!(method.as_str(), "GET" | "HEAD") {
        return Err(type_error(
            realm,
            "Failed to construct 'Request': Request with GET/HEAD method cannot have body.",
        ));
    }
    let body = if let Some(value) = init_body {
        let extracted = extract(realm, value)?;
        if let Some(content_type) = &extracted.content_type
            && !headers.contains("content-type")
        {
            headers
                .append("content-type", content_type)
                .map_err(|message| type_error(realm, message))?;
        }
        Some(Body::new(SharedBody::complete(extracted.bytes)))
    } else if let Some(input_body) = input_body {
        if input_body.is_used() {
            return Err(type_error(
                realm,
                "Failed to construct 'Request': Cannot construct a Request with a Request object that has already been used.",
            ));
        }
        input_body.mark_used();
        Some(Body::new(Rc::clone(&input_body.shared)))
    } else {
        None
    };

    let headers_object = headers_object(realm, &headers)?;
    Ok(Rc::new(RequestData {
        method,
        url,
        headers,
        headers_object,
        body: RefCell::new(body),
        referrer,
        referrer_policy,
        mode,
        credentials,
        cache,
        redirect,
        integrity,
        keepalive,
        signal,
    }))
}

/// The `Headers` object of `data` (made once).
fn headers_object(realm: &mut dyn Realm, data: &Rc<HeadersData>) -> Result<Object, Throw> {
    let host_data: HostData = data.clone();
    realm.new_platform_object("Headers", host_data)
}

impl RequestData {
    /// Fetch §5.4 `clone()` (§3.? "clone a request"): a request with a copy
    /// of the headers, the same body bytes and a signal following this
    /// one's.
    fn duplicate(&self, realm: &mut dyn Realm) -> Result<Rc<Self>, Throw> {
        let headers = Rc::new(HeadersData::new(
            self.headers.snapshot(),
            self.headers.guard(),
        ));
        let headers_object = headers_object(realm, &headers)?;
        let signal = following_signal(realm, Some(&Value::Object(self.signal.clone())))?;
        Ok(Rc::new(Self {
            method: self.method.clone(),
            url: self.url.clone(),
            headers,
            headers_object,
            body: RefCell::new(self.body.borrow().as_ref().map(Body::tee)),
            referrer: self.referrer.clone(),
            referrer_policy: self.referrer_policy,
            mode: self.mode,
            credentials: self.credentials,
            cache: self.cache,
            redirect: self.redirect,
            integrity: self.integrity.clone(),
            keepalive: self.keepalive,
            signal,
        }))
    }

    /// The network request for this request, made by `page`'s document
    /// (Fetch §4.1 "main fetch" inputs). `use_cors_preflight` is XHR's
    /// upload-listener flag.
    pub(super) fn net_request(
        &self,
        page: &Page,
        destination: Destination,
        timeout: Option<Duration>,
        use_cors_preflight: bool,
    ) -> ferrite_net::Request {
        let mut request = page.script_request(self.url.clone(), destination);
        request.method = Method::from_bytes(self.method.as_bytes()).unwrap_or(Method::GET);
        request.headers = self.headers.snapshot().to_net();
        request.body = self.body_bytes();
        request.mode = Some(match self.mode {
            Mode::SameOrigin => RequestMode::SameOrigin,
            Mode::NoCors => RequestMode::NoCors,
            Mode::Cors => RequestMode::Cors,
            Mode::Navigate => RequestMode::Navigate,
        });
        request.use_cors_preflight = use_cors_preflight;
        request.credentials = match self.credentials {
            Credentials::Omit => CredentialsMode::Omit,
            Credentials::SameOrigin => CredentialsMode::SameOrigin,
            Credentials::Include => CredentialsMode::Include,
        };
        request.cache_mode = match self.cache {
            Cache::Default => CacheMode::Default,
            Cache::NoStore => CacheMode::NoStore,
            Cache::Reload => CacheMode::Reload,
            Cache::Revalidate => CacheMode::NoCache,
            Cache::Force => CacheMode::ForceCache,
            Cache::OnlyIfCached => CacheMode::OnlyIfCached,
        };
        request.redirect = match self.redirect {
            Redirect::Follow => RedirectMode::Follow,
            Redirect::Error => RedirectMode::Error,
            Redirect::Manual => RedirectMode::Manual,
        };
        match &self.referrer {
            ReferrerValue::NoReferrer => request.referrer = Referrer::NoReferrer,
            ReferrerValue::Client => {}
            ReferrerValue::Url(url) => request.referrer = Referrer::Url(url.clone()),
        }
        if let Some(policy) = self.referrer_policy {
            request.referrer_policy = policy;
        }
        request.timeout = timeout;
        request
    }
}

// ----- the interface -----

fn construct(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    require_args(realm, args, 1, "Request")?;
    let data = build(realm, args.arg(0), args.arg(1))?;
    let object = new_request_object(realm, Some(args), data)?;
    Ok(Value::Object(object))
}

/// The `Request` object for `data`.
fn new_request_object(
    realm: &mut dyn Realm,
    args: Option<&CallArgs<'_>>,
    data: Rc<RequestData>,
) -> Result<Object, Throw> {
    let host_data: HostData = data;
    match args {
        Some(args) => new_object(realm, args, "Request", host_data),
        None => realm.new_platform_object("Request", host_data),
    }
}

fn method(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_data::<RequestData>(realm, args)?.method.clone().into())
}

fn url(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_data::<RequestData>(realm, args)?.url.as_str().into())
}

fn headers(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::Object(
        this_data::<RequestData>(realm, args)?
            .headers_object
            .clone(),
    ))
}

fn destination(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_data::<RequestData>(realm, args)?;
    Ok("".into())
}

fn referrer(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(match &this_data::<RequestData>(realm, args)?.referrer {
        ReferrerValue::NoReferrer => "".into(),
        ReferrerValue::Client => "about:client".into(),
        ReferrerValue::Url(url) => url.as_str().into(),
    })
}

fn referrer_policy(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_data::<RequestData>(realm, args)?
        .referrer_policy
        .map_or("", ReferrerPolicy::as_str)
        .into())
}

fn mode(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_data::<RequestData>(realm, args)?.mode.as_str().into())
}

fn credentials(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_data::<RequestData>(realm, args)?
        .credentials
        .as_str()
        .into())
}

fn cache(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_data::<RequestData>(realm, args)?.cache.as_str().into())
}

fn redirect(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_data::<RequestData>(realm, args)?
        .redirect
        .as_str()
        .into())
}

fn integrity(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_data::<RequestData>(realm, args)?
        .integrity
        .clone()
        .into())
}

fn keepalive(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::Bool(
        this_data::<RequestData>(realm, args)?.keepalive,
    ))
}

fn is_navigation(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_data::<RequestData>(realm, args)?;
    Ok(Value::Bool(false))
}

fn signal(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(Value::Object(
        this_data::<RequestData>(realm, args)?.signal.clone(),
    ))
}

fn duplex(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_data::<RequestData>(realm, args)?;
    Ok("half".into())
}

/// `clone()` (Fetch §5.4): TypeError if the body was used.
fn clone(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let this = this_data::<RequestData>(realm, args)?;
    if super::payload::body_used(&*this) {
        return Err(type_error(
            realm,
            "Failed to execute 'clone' on 'Request': Request body is already used",
        ));
    }
    let copy = this.duplicate(realm)?;
    Ok(Value::Object(new_request_object(realm, None, copy)?))
}

/// Fetch §5.4 `Request`. `body` is undefined: there are no streams (see the
/// module docs of [`super`]).
const REQUEST: InterfaceDef = InterfaceDef {
    name: "Request",
    parent: None,
    constructor: Some(construct),
    constructor_length: 1,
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
            name: "method",
            get: self::method,
            set: None,
        },
        AttributeDef {
            name: "url",
            get: self::url,
            set: None,
        },
        AttributeDef {
            name: "headers",
            get: self::headers,
            set: None,
        },
        AttributeDef {
            name: "destination",
            get: destination,
            set: None,
        },
        AttributeDef {
            name: "referrer",
            get: referrer,
            set: None,
        },
        AttributeDef {
            name: "referrerPolicy",
            get: referrer_policy,
            set: None,
        },
        AttributeDef {
            name: "mode",
            get: self::mode,
            set: None,
        },
        AttributeDef {
            name: "credentials",
            get: self::credentials,
            set: None,
        },
        AttributeDef {
            name: "cache",
            get: self::cache,
            set: None,
        },
        AttributeDef {
            name: "redirect",
            get: self::redirect,
            set: None,
        },
        AttributeDef {
            name: "integrity",
            get: self::integrity,
            set: None,
        },
        AttributeDef {
            name: "keepalive",
            get: self::keepalive,
            set: None,
        },
        AttributeDef {
            name: "isReloadNavigation",
            get: is_navigation,
            set: None,
        },
        AttributeDef {
            name: "isHistoryNavigation",
            get: is_navigation,
            set: None,
        },
        AttributeDef {
            name: "signal",
            get: self::signal,
            set: None,
        },
        AttributeDef {
            name: "duplex",
            get: duplex,
            set: None,
        },
        AttributeDef {
            name: "bodyUsed",
            get: body_used,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&REQUEST)
}
