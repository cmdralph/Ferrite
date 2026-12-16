//! Embedded content (HTML §4.8): `HTMLImageElement` with `new Image()`
//! and `decode()`, `picture`/`source`, `iframe`, `embed`, `object`, the
//! media elements (attributes and constants only: media playback is not
//! implemented, so `play()` and friends are absent), `track`, `map`, and
//! `canvas` (its dimensions; rendering contexts are absent).

use ferrite_dom::events::EventTarget;
use ferrite_dom::{NodeId, atoms};
use ferrite_gfx::compat::{CompatArea, report};
use ferrite_script::{CallArgs, ConstantDef, InterfaceDef, Realm, Throw, Value};

use super::super::collections::{self, Filter};
use super::super::dom_exception::dom_exception;
use super::super::events::{EventInit, Flags};
use super::super::interaction::fire_event;
use super::super::{Task, host, webidl, with_doc, with_page, wrap};
use super::reflect::{
    self, CROSS_ORIGIN, Enumerated, FETCH_PRIORITY, LOADING, REFERRER_POLICY, SANDBOX_SUPPORTED,
    this_element,
};
use super::text::null_frame_get;
use super::{Factory, PendingDecode, factory, forms, interface, interface_with_constants};
use crate::page::Page;
use crate::script::event_loop::TaskSource;

const IMG: &str = "HTMLImageElement";

/// HTML §4.8.4.1 `decoding`.
const DECODING: Enumerated = Enumerated {
    keywords: &[("sync", "sync"), ("async", "async"), ("auto", "auto")],
    missing: Some("auto"),
    invalid: Some("auto"),
    empty: None,
};

/// HTML §4.8.3 `HTMLPictureElement`.
pub(crate) const PICTURE: InterfaceDef = interface("HTMLPictureElement", "HTMLElement", &[], &[]);

const SOURCE_I: &str = "HTMLSourceElement";

/// HTML §4.8.2 `HTMLSourceElement`.
pub(crate) const SOURCE: InterfaceDef = interface(
    "HTMLSourceElement",
    "HTMLElement",
    &[
        url!(SOURCE_I, "src", "src"),
        string!(SOURCE_I, "type", "type"),
        string!(SOURCE_I, "srcset", "srcset"),
        string!(SOURCE_I, "sizes", "sizes"),
        string!(SOURCE_I, "media", "media"),
        unsigned_long!(SOURCE_I, "width", "width", 0),
        unsigned_long!(SOURCE_I, "height", "height", 0),
    ],
    &[],
);

/// HTML §4.8.4.1 `HTMLImageElement`.
pub(crate) const IMAGE: InterfaceDef = interface(
    "HTMLImageElement",
    "HTMLElement",
    &[
        string!(IMG, "alt", "alt"),
        url!(IMG, "src", "src"),
        string!(IMG, "srcset", "srcset"),
        string!(IMG, "sizes", "sizes"),
        nullable_enumerated!(IMG, "crossOrigin", "crossorigin", &CROSS_ORIGIN),
        string!(IMG, "useMap", "usemap"),
        boolean!(IMG, "isMap", "ismap"),
        accessor!("width", image_width, image_width_set),
        accessor!("height", image_height, image_height_set),
        readonly!("naturalWidth", natural_width),
        readonly!("naturalHeight", natural_height),
        readonly!("complete", complete),
        readonly!("currentSrc", current_src),
        enumerated!(IMG, "referrerPolicy", "referrerpolicy", &REFERRER_POLICY),
        enumerated!(IMG, "decoding", "decoding", &DECODING),
        enumerated!(IMG, "loading", "loading", &LOADING),
        enumerated!(IMG, "fetchPriority", "fetchpriority", &FETCH_PRIORITY),
        // HTML §16.3 obsolete members.
        string!(IMG, "name", "name"),
        url!(IMG, "lowsrc", "lowsrc"),
        string!(IMG, "align", "align"),
        unsigned_long!(IMG, "hspace", "hspace", 0),
        unsigned_long!(IMG, "vspace", "vspace", 0),
        url!(IMG, "longDesc", "longdesc"),
        string_null_empty!(IMG, "border", "border"),
    ],
    &[method!("decode", 0, decode)],
);

/// WebIDL §3.7.2 legacy factory function `Image(width, height)`.
pub(crate) const IMAGE_FACTORY: Factory = factory("Image", "HTMLImageElement", new_image, 0);

const IFRAME_I: &str = "HTMLIFrameElement";

/// HTML §4.8.5 `HTMLIFrameElement` (nested navigables are not created, so
/// `contentDocument`/`contentWindow` are null).
pub(crate) const IFRAME: InterfaceDef = interface(
    "HTMLIFrameElement",
    "HTMLElement",
    &[
        url!(IFRAME_I, "src", "src"),
        string!(IFRAME_I, "srcdoc", "srcdoc"),
        string!(IFRAME_I, "name", "name"),
        tokens!(IFRAME_I, "sandbox", "sandbox", Some(SANDBOX_SUPPORTED)),
        string!(IFRAME_I, "allow", "allow"),
        boolean!(IFRAME_I, "allowFullscreen", "allowfullscreen"),
        string!(IFRAME_I, "width", "width"),
        string!(IFRAME_I, "height", "height"),
        enumerated!(
            IFRAME_I,
            "referrerPolicy",
            "referrerpolicy",
            &REFERRER_POLICY
        ),
        enumerated!(IFRAME_I, "loading", "loading", &LOADING),
        readonly!("contentDocument", null_frame_get),
        readonly!("contentWindow", null_frame_get),
        // HTML §16.3 obsolete members.
        string!(IFRAME_I, "align", "align"),
        string!(IFRAME_I, "scrolling", "scrolling"),
        string!(IFRAME_I, "frameBorder", "frameborder"),
        url!(IFRAME_I, "longDesc", "longdesc"),
        string_null_empty!(IFRAME_I, "marginHeight", "marginheight"),
        string_null_empty!(IFRAME_I, "marginWidth", "marginwidth"),
    ],
    &[],
);

const EMBED_I: &str = "HTMLEmbedElement";

/// HTML §4.8.6 `HTMLEmbedElement`.
pub(crate) const EMBED: InterfaceDef = interface(
    "HTMLEmbedElement",
    "HTMLElement",
    &[
        url!(EMBED_I, "src", "src"),
        string!(EMBED_I, "type", "type"),
        string!(EMBED_I, "width", "width"),
        string!(EMBED_I, "height", "height"),
        // HTML §16.3.
        string!(EMBED_I, "align", "align"),
        string!(EMBED_I, "name", "name"),
    ],
    &[],
);

const OBJECT_I: &str = "HTMLObjectElement";

/// HTML §4.8.7 `HTMLObjectElement`.
pub(crate) const OBJECT: InterfaceDef = interface(
    "HTMLObjectElement",
    "HTMLElement",
    &[
        url!(OBJECT_I, "data", "data"),
        string!(OBJECT_I, "type", "type"),
        string!(OBJECT_I, "name", "name"),
        readonly!("form", object_form),
        string!(OBJECT_I, "width", "width"),
        string!(OBJECT_I, "height", "height"),
        readonly!("contentDocument", null_frame_get),
        readonly!("contentWindow", null_frame_get),
        // HTML §16.3 obsolete members.
        string!(OBJECT_I, "align", "align"),
        string!(OBJECT_I, "archive", "archive"),
        string!(OBJECT_I, "code", "code"),
        boolean!(OBJECT_I, "declare", "declare"),
        unsigned_long!(OBJECT_I, "hspace", "hspace", 0),
        string!(OBJECT_I, "standby", "standby"),
        unsigned_long!(OBJECT_I, "vspace", "vspace", 0),
        url!(OBJECT_I, "codeBase", "codebase"),
        string!(OBJECT_I, "codeType", "codetype"),
        string!(OBJECT_I, "useMap", "usemap"),
        string_null_empty!(OBJECT_I, "border", "border"),
    ],
    &[],
);

const MEDIA_I: &str = "HTMLMediaElement";

/// HTML "Loading the media resource", `preload`: the user agent's default is metadata.
const PRELOAD: Enumerated = Enumerated {
    keywords: &[
        ("none", "none"),
        ("metadata", "metadata"),
        ("auto", "auto"),
        ("", "auto"),
    ],
    missing: Some("metadata"),
    invalid: Some("metadata"),
    empty: None,
};

/// HTML §4.8.11 `HTMLMediaElement`: the content attributes, the state
/// constants, and the network and ready states of an element that never
/// loads media (Ferrite has no media pipeline).
pub(crate) const MEDIA: InterfaceDef = interface_with_constants(
    "HTMLMediaElement",
    "HTMLElement",
    &[
        url!(MEDIA_I, "src", "src"),
        readonly!("currentSrc", empty_string),
        nullable_enumerated!(MEDIA_I, "crossOrigin", "crossorigin", &CROSS_ORIGIN),
        readonly!("networkState", zero),
        enumerated!(MEDIA_I, "preload", "preload", &PRELOAD),
        readonly!("readyState", zero),
        boolean!(MEDIA_I, "autoplay", "autoplay"),
        boolean!(MEDIA_I, "loop", "loop"),
        boolean!(MEDIA_I, "controls", "controls"),
        boolean!(MEDIA_I, "defaultMuted", "muted"),
    ],
    &[method!("canPlayType", 1, can_play_type)],
    &[
        ConstantDef {
            name: "NETWORK_EMPTY",
            value: 0.0,
        },
        ConstantDef {
            name: "NETWORK_IDLE",
            value: 1.0,
        },
        ConstantDef {
            name: "NETWORK_LOADING",
            value: 2.0,
        },
        ConstantDef {
            name: "NETWORK_NO_SOURCE",
            value: 3.0,
        },
        ConstantDef {
            name: "HAVE_NOTHING",
            value: 0.0,
        },
        ConstantDef {
            name: "HAVE_METADATA",
            value: 1.0,
        },
        ConstantDef {
            name: "HAVE_CURRENT_DATA",
            value: 2.0,
        },
        ConstantDef {
            name: "HAVE_FUTURE_DATA",
            value: 3.0,
        },
        ConstantDef {
            name: "HAVE_ENOUGH_DATA",
            value: 4.0,
        },
    ],
);

const VIDEO_I: &str = "HTMLVideoElement";

/// HTML §4.8.9 `HTMLVideoElement`.
pub(crate) const VIDEO: InterfaceDef = interface(
    "HTMLVideoElement",
    "HTMLMediaElement",
    &[
        unsigned_long!(VIDEO_I, "width", "width", 0),
        unsigned_long!(VIDEO_I, "height", "height", 0),
        readonly!("videoWidth", zero),
        readonly!("videoHeight", zero),
        url!(VIDEO_I, "poster", "poster"),
        boolean!(VIDEO_I, "playsInline", "playsinline"),
    ],
    &[],
);

/// HTML §4.8.10 `HTMLAudioElement`.
pub(crate) const AUDIO: InterfaceDef = interface("HTMLAudioElement", "HTMLMediaElement", &[], &[]);

/// WebIDL §3.7.2 legacy factory function `Audio(src)`.
pub(crate) const AUDIO_FACTORY: Factory = factory("Audio", "HTMLAudioElement", new_audio, 0);

const TRACK_I: &str = "HTMLTrackElement";

/// HTML "The track element", `track.kind`.
const TRACK_KIND: Enumerated = Enumerated {
    keywords: &[
        ("subtitles", "subtitles"),
        ("captions", "captions"),
        ("descriptions", "descriptions"),
        ("chapters", "chapters"),
        ("metadata", "metadata"),
    ],
    missing: Some("subtitles"),
    invalid: Some("metadata"),
    empty: None,
};

/// HTML §4.8.11 `HTMLTrackElement` (text tracks are not loaded).
pub(crate) const TRACK: InterfaceDef = interface_with_constants(
    "HTMLTrackElement",
    "HTMLElement",
    &[
        enumerated!(TRACK_I, "kind", "kind", &TRACK_KIND),
        url!(TRACK_I, "src", "src"),
        string!(TRACK_I, "srclang", "srclang"),
        string!(TRACK_I, "label", "label"),
        boolean!(TRACK_I, "default", "default"),
        readonly!("readyState", zero),
    ],
    &[],
    &[
        ConstantDef {
            name: "NONE",
            value: 0.0,
        },
        ConstantDef {
            name: "LOADING",
            value: 1.0,
        },
        ConstantDef {
            name: "LOADED",
            value: 2.0,
        },
        ConstantDef {
            name: "ERROR",
            value: 3.0,
        },
    ],
);

/// HTML §4.8.13 `HTMLMapElement`.
pub(crate) const MAP: InterfaceDef = interface(
    "HTMLMapElement",
    "HTMLElement",
    &[
        string!("HTMLMapElement", "name", "name"),
        readonly!("areas", map_areas),
    ],
    &[],
);

/// HTML §4.12.5 `HTMLCanvasElement`: its dimensions (rendering contexts
/// are not implemented, so `getContext()` is absent).
pub(crate) const CANVAS: InterfaceDef = interface(
    "HTMLCanvasElement",
    "HTMLElement",
    &[
        unsigned_long!("HTMLCanvasElement", "width", "width", 300),
        unsigned_long!("HTMLCanvasElement", "height", "height", 150),
    ],
    &[],
);

fn zero(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_element(realm, args, "HTMLElement")?;
    Ok(Value::Number(0.0))
}

fn empty_string(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_element(realm, args, MEDIA_I)?;
    Ok(Value::from(""))
}

/// HTML §4.8.11.3 `canPlayType()`: "" (Ferrite can play no media type).
fn can_play_type(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_element(realm, args, MEDIA_I)?;
    webidl::require_args(realm, args, 1, "canPlayType")?;
    webidl::dom_string(realm, args.arg(0))?;
    Ok(Value::from(""))
}

fn object_form(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, OBJECT_I)?;
    let form = with_doc(realm, |doc| forms::form_owner(doc, element))?;
    wrap::node_value(realm, form)
}

/// HTML §4.8.13 `map.areas`: the `area` descendants of the map.
fn map_areas(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let element = this_element(realm, args, "HTMLMapElement")?;
    collections::html_collection(
        realm,
        element,
        Filter::Custom {
            name: "areas",
            compute: |doc, root| {
                doc.descendants(root)
                    .skip(1)
                    .filter(|&n| doc.is_html_element(n, &atoms::AREA))
                    .collect()
            },
        },
    )
    .map(Value::Object)
}

// ----------------------------------------------------------------------
// Image state
// ----------------------------------------------------------------------

/// The image's request state, as `complete`, `naturalWidth` and
/// `decode()` see it (HTML §4.8.4.1 "image request" states).
#[derive(Clone, Debug, PartialEq)]
enum ImageState {
    /// No `src` or `srcset` (or an empty `src` without `srcset`).
    Empty,
    /// Completely available, with its density-corrected natural size.
    Available { width: u32, height: u32 },
    /// Broken: the URL did not parse, or the fetch or decode failed.
    Broken,
    /// Being fetched (or not started: the image is not in the document).
    Pending,
}

/// The URL the image's current request is for (HTML §4.8.4.3 "update the
/// image data": the selected source resolved against the base URL), with
/// `srcset` candidates and `<source media>` chosen for the page's device.
fn current_url(page: &Page, image: NodeId) -> Option<String> {
    let selected = crate::srcset::select_image_source(&page.doc, image, page.device())?;
    page.resolve(selected.url.trim()).map(|u| u.to_string())
}

fn image_state(page: &mut Page, image: NodeId) -> ImageState {
    // Script changes to `src`/`srcset` are bound once the journal is
    // applied.
    page.apply_mutations();
    let doc = &page.doc;
    let src = reflect::attr(doc, image, "src");
    let srcset = reflect::attr(doc, image, "srcset");
    if srcset.is_none() && src.is_none_or(str::is_empty) {
        return ImageState::Empty;
    }
    // An element outside the document takes no part in layout, but its
    // request goes on and its image is just as available.
    if let Some(loaded) = page
        .resources()
        .by_node
        .get(&image)
        .copied()
        .or_else(|| page.img_loaded(image))
    {
        return ImageState::Available {
            width: loaded.width,
            height: loaded.height,
        };
    }
    let Some(url) = current_url(page, image) else {
        return ImageState::Broken;
    };
    if page.failed_loads().iter().any(|f| f.url == url) {
        ImageState::Broken
    } else {
        ImageState::Pending
    }
}

fn this_image_state(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<ImageState, Throw> {
    let image = this_element(realm, args, IMG)?;
    with_page(realm, |page| image_state(page, image))
}

fn natural_width(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(match this_image_state(realm, args)? {
        ImageState::Available { width, .. } => width,
        _ => 0,
    }
    .into())
}

fn natural_height(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(match this_image_state(realm, args)? {
        ImageState::Available { height, .. } => height,
        _ => 0,
    }
    .into())
}

/// HTML §4.8.4.1 `complete`: no source, or the request completed (the
/// image is available or broken).
fn complete(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok((this_image_state(realm, args)? != ImageState::Pending).into())
}

/// HTML §4.8.4.1 `currentSrc`: the current request's URL, or "".
fn current_src(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let image = this_element(realm, args, IMG)?;
    let url = with_page(realm, |page| {
        page.apply_mutations();
        current_url(page, image)
    })?;
    Ok(url.unwrap_or_default().into())
}

/// The rendered content-box size of `image` if it is being rendered.
fn rendered_size(page: &mut Page, image: NodeId) -> Option<(f32, f32)> {
    page.flush_layout();
    let style = page.styles().get(image)?.clone();
    let border_box = *page.layout_tree().border_boxes(image).first()?;
    let basis = page
        .doc
        .parent(image)
        .and_then(|p| page.layout_tree().border_boxes(p).first().copied())
        .map_or(0.0, |r| r.size.width);
    let sides = &style.border.sides;
    let padding = &style.spacing.padding;
    let width = border_box.size.width
        - sides[1].width
        - sides[3].width
        - padding[1].resolve(basis)
        - padding[3].resolve(basis);
    let height = border_box.size.height
        - sides[0].width
        - sides[2].width
        - padding[0].resolve(basis)
        - padding[2].resolve(basis);
    Some((width.max(0.0), height.max(0.0)))
}

/// HTML §4.8.4.1 `width`/`height`: the rendered size when being rendered,
/// else the natural size when available, else 0.
fn image_dimension(
    realm: &mut dyn Realm,
    args: &CallArgs<'_>,
    horizontal: bool,
) -> Result<Value, Throw> {
    let image = this_element(realm, args, IMG)?;
    let value = with_page(realm, |page| {
        if let Some((w, h)) = rendered_size(page, image) {
            let v = if horizontal { w } else { h };
            // The IDL attribute is an `unsigned long`.
            return v.round() as u32;
        }
        match image_state(page, image) {
            ImageState::Available { width, height } => {
                if horizontal {
                    width
                } else {
                    height
                }
            }
            _ => 0,
        }
    })?;
    Ok(value.into())
}

fn image_width(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    image_dimension(realm, args, true)
}

fn image_height(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    image_dimension(realm, args, false)
}

/// Setting `width`/`height` reflects the content attribute.
fn image_width_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect::set_unsigned_long(realm, args, IMG, "width", 0)
}

fn image_height_set(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    reflect::set_unsigned_long(realm, args, IMG, "height", 0)
}

/// Most `decode()` promises pending at once; beyond, new calls reject
/// (a page cannot grow the list without bound).
const MAX_PENDING_DECODES: usize = 4096;

fn encoding_error(realm: &mut dyn Realm) -> Value {
    dom_exception(
        realm,
        "EncodingError",
        "The source image cannot be decoded.",
    )
    .0
}

/// HTML §4.8.4.1 `decode()`: a promise resolved once the image is
/// available, rejected with an `EncodingError` if it is (or becomes)
/// broken, or if its source changes first.
fn decode(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let image = this_element(realm, args, IMG)?;
    let deferred = realm.new_promise();
    let (state, url) = with_page(realm, |page| {
        let state = image_state(page, image);
        (state, current_url(page, image))
    })?;
    let promise = Value::Object(deferred.promise.clone());
    match state {
        ImageState::Available { .. } => {
            realm.call(
                &Value::Object(deferred.resolve),
                &Value::Undefined,
                &[Value::Undefined],
            )?;
        }
        ImageState::Empty | ImageState::Broken => {
            let error = encoding_error(realm);
            realm.call(&Value::Object(deferred.reject), &Value::Undefined, &[error])?;
        }
        ImageState::Pending => {
            let host = host(realm)?;
            let mut decodes = host.bindings.html.decodes.borrow_mut();
            if decodes.len() >= MAX_PENDING_DECODES {
                drop(decodes);
                let error = encoding_error(realm);
                realm.call(&Value::Object(deferred.reject), &Value::Undefined, &[error])?;
            } else {
                decodes.push(PendingDecode {
                    image,
                    url,
                    deferred,
                });
            }
        }
    }
    Ok(promise)
}

/// HTML §4.8.4.3 "update the image data": queue an element task on the DOM
/// manipulation task source to fire `load` at each `<img>` whose current
/// request finished, or `error` at each whose request failed. The image
/// delays the document's load event until its task has run
/// ([`Page::img_event_fired`]); a task the queue refuses does not.
pub(crate) fn queue_image_events(realm: &mut dyn Realm) -> Result<(), Throw> {
    let host = host(realm)?;
    let mut queued = 0;
    for (node, ok) in with_page(realm, Page::take_img_events)? {
        let type_ = if ok { "load" } else { "error" };
        let task: Task = Box::new(move |realm, host| {
            fire_event(
                realm,
                host,
                EventTarget::Node(node),
                type_,
                Flags::default(),
                EventInit::Plain,
            );
            if let Some(mut page) = host.page().try_borrow_mut() {
                // The handler's own changes (a new `src`) start their
                // requests before this one stops delaying the load event.
                page.apply_mutations();
                page.img_event_fired();
            }
        });
        let accepted = host
            .bindings
            .event_loop
            .borrow_mut()
            .queue_task(TaskSource::DomManipulation, task);
        if accepted {
            queued += 1;
        } else {
            report(
                CompatArea::Script,
                "task queue full (img load/error event dropped)",
                "",
            );
        }
    }
    with_page(realm, |page| page.img_event_tasks_queued(queued))
}

/// Settle pending `decode()` promises (see
/// [`super::settle_image_decodes`]).
pub(crate) fn settle_decodes(realm: &mut dyn Realm) -> Result<bool, Throw> {
    let host = host(realm)?;
    let pending = std::mem::take(&mut *host.bindings.html.decodes.borrow_mut());
    if pending.is_empty() {
        return Ok(false);
    }
    let mut keep = Vec::new();
    let mut settled = Vec::new();
    with_page(realm, |page| {
        for decode in pending {
            let state = image_state(page, decode.image);
            let url = current_url(page, decode.image);
            if url != decode.url {
                settled.push((decode, false));
                continue;
            }
            match state {
                ImageState::Pending => keep.push(decode),
                ImageState::Available { .. } => settled.push((decode, true)),
                ImageState::Empty | ImageState::Broken => settled.push((decode, false)),
            }
        }
    })?;
    host.bindings.html.decodes.borrow_mut().extend(keep);
    let any = !settled.is_empty();
    for (decode, ok) in settled {
        if ok {
            realm.call(
                &Value::Object(decode.deferred.resolve),
                &Value::Undefined,
                &[Value::Undefined],
            )?;
        } else {
            let error = encoding_error(realm);
            realm.call(
                &Value::Object(decode.deferred.reject),
                &Value::Undefined,
                &[error],
            )?;
        }
    }
    Ok(any)
}

/// `new Image(width, height)`: a new `img` element of the document with
/// the given dimensions.
fn new_image(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let width = match args.arg(0) {
        Value::Undefined => None,
        v => Some(webidl::unsigned_long(realm, v)?),
    };
    let height = match args.arg(1) {
        Value::Undefined => None,
        v => Some(webidl::unsigned_long(realm, v)?),
    };
    let mut attrs: Vec<(&str, String)> = Vec::new();
    if let Some(w) = width {
        attrs.push(("width", w.to_string()));
    }
    if let Some(h) = height {
        attrs.push(("height", h.to_string()));
    }
    let element = with_doc(realm, |doc| {
        let attrs: Vec<(&str, &str)> = attrs.iter().map(|(k, v)| (*k, v.as_str())).collect();
        doc.create_html_element("img", &attrs)
    })?;
    wrap::node_object(realm, element).map(Value::Object)
}

/// `new Audio(src)`: a new `audio` element with `preload=auto` and the
/// given `src`.
fn new_audio(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let src = match args.arg(0) {
        Value::Undefined => None,
        v => Some(webidl::dom_string(realm, v)?),
    };
    let element = with_doc(realm, |doc| {
        let mut attrs = vec![("preload", "auto")];
        if let Some(src) = &src {
            attrs.push(("src", src.as_str()));
        }
        doc.create_html_element("audio", &attrs)
    })?;
    wrap::node_object(realm, element).map(Value::Object)
}
