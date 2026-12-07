//! `<object>` elements (HTML §4.8.7 "The object element") that show an
//! image.
//!
//! For every `<object>` of the document the page runs the spec's algorithm
//! that determines what the element represents:
//!
//! - no `data` (or an empty one), or an unparsable URL: its fallback
//!   content (its children);
//! - step 3.1: a `type` attribute naming a type Ferrite does not support
//!   (anything but a non-XML `image/` type: nested documents need content
//!   navigables, which arrive with iframes, and there are no plugins) goes
//!   to fallback without fetching ("the user agent may jump to the step
//!   below labeled fallback without fetching the content");
//! - otherwise the resource is fetched. While it is not available the
//!   element shows its fallback content; a failed load (network error,
//!   HTTP error status) goes to fallback;
//! - step 3.7 determines the resource type from the `Content-Type`
//!   ("binary" `text/plain` and `application/octet-stream` defer to an
//!   `image/` type attribute), or without one from the `type` attribute or
//!   the sniffed type (MIME Sniffing §6.1 image patterns);
//! - step 3.8 "handler": an `image/` type that is not an XML MIME type is
//!   decoded (the decoder sniffs the format, as "apply the image sniffing
//!   rules" asks) and the element represents the image: layout finds it in
//!   [`ImageResources::by_node`](ferrite_layout::ImageResources), exactly
//!   like an `<img>`'s, and makes the element a replaced element with the
//!   image's natural size. An image that cannot be decoded goes to
//!   fallback. Any other type would need a content navigable: Ferrite
//!   cannot render one yet, so the element shows its fallback content and
//!   the case is reported (`ferrite://compat`); a type no navigable could
//!   display (`application/x-unknown`) falls back as in every browser.
//!
//! Nested objects run the same algorithm: an outer object showing its
//! fallback renders the inner ones (Acid2's eyes are a three-level chain
//! ending in a `data:` PNG); an outer object showing an image does not
//! render its children at all.

use std::sync::Arc;

use ferrite_dom::{NodeFlags, NodeId, atoms};
use ferrite_gfx::compat::{CompatArea, report};
use ferrite_layout::LoadedImage;
use ferrite_net::{Destination, MimeType, NetError, Response};

use super::{Decoding, Page, Pending};
use crate::images::{DecodeError, Decoded};
use crate::loader::MAX_IMAGE_BYTES;

/// Most `<object>` elements whose resources one document fetches.
const MAX_OBJECTS: usize = 1024;

/// What an `<object>` element represents (HTML §4.8.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ObjectState {
    /// Its resource is being fetched or decoded; meanwhile it shows its
    /// fallback content ("if the resource is not yet available ... jump
    /// to the step below labeled fallback").
    Loading,
    /// Its image, published in `ImageResources::by_node`.
    Image,
    /// Its fallback content (its children).
    Fallback,
}

/// MIME Sniffing §4.6: an XML MIME type is any MIME type whose subtype
/// ends in `+xml` or whose essence is `text/xml` or `application/xml`.
fn is_xml_mime(essence: &str) -> bool {
    essence.ends_with("+xml") || essence == "text/xml" || essence == "application/xml"
}

/// Whether the object handler shows a resource of this type as an image
/// (HTML §4.8.7 step 3.8: it starts with `image/` and is not an XML MIME
/// type).
pub(crate) fn is_image_type(essence: &str) -> bool {
    essence.starts_with("image/") && !is_xml_mime(essence)
}

/// The essence of a `type` attribute value, if it parses as a MIME type.
fn type_essence(value: &str) -> Option<String> {
    MimeType::parse(value.trim()).map(|m| m.essence())
}

/// MIME Sniffing §7.1 "rules for distinguishing if a resource is text or
/// binary": true when the resource header (its first 1445 bytes) has no
/// UTF-16/UTF-8 BOM and contains a binary data byte.
fn is_binary(body: &[u8]) -> bool {
    let header = body.get(..body.len().min(1445)).unwrap_or(&[]);
    if header.starts_with(&[0xFE, 0xFF])
        || header.starts_with(&[0xFF, 0xFE])
        || header.starts_with(&[0xEF, 0xBB, 0xBF])
    {
        return false;
    }
    header
        .iter()
        .any(|&b| matches!(b, 0x00..=0x08 | 0x0B | 0x0E..=0x1A | 0x1C..=0x1F))
}

/// MIME Sniffing §6.1 "matching an image type pattern" (the "computed MIME
/// type" of a resource without `Content-Type`, as far as images go).
fn sniff_image(body: &[u8]) -> Option<&'static str> {
    let starts = |p: &[u8]| body.starts_with(p);
    if starts(&[0x00, 0x00, 0x01, 0x00]) || starts(&[0x00, 0x00, 0x02, 0x00]) {
        Some("image/x-icon")
    } else if starts(b"BM") {
        Some("image/bmp")
    } else if starts(b"GIF87a") || starts(b"GIF89a") {
        Some("image/gif")
    } else if starts(b"RIFF") && body.get(8..14) == Some(b"WEBPVP".as_slice()) {
        Some("image/webp")
    } else if starts(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if starts(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else {
        None
    }
}

/// HTML §4.8.7 step 3.7 "determine the resource type" (Ferrite does not
/// strictly obey `Content-Type`, and has no plugins). `None` is "unknown",
/// which leads to fallback.
pub(crate) fn resource_type(
    content_type: Option<&MimeType>,
    type_attr: Option<&str>,
    body: &[u8],
) -> Option<String> {
    const OCTET_STREAM: &str = "application/octet-stream";
    let attr = type_attr.and_then(type_essence);
    match content_type {
        Some(ct) => {
            let essence = ct.essence();
            let binary = essence == OCTET_STREAM || (essence == "text/plain" && is_binary(body));
            if !binary {
                return Some(essence);
            }
            // A binary resource: an `image/` type attribute decides.
            match attr {
                Some(a) if a != OCTET_STREAM && is_image_type(&a) => Some(a),
                _ => None,
            }
        }
        None => {
            let tentative = attr.or_else(|| sniff_image(body).map(str::to_owned))?;
            (tentative != OCTET_STREAM).then_some(tentative)
        }
    }
}

impl Page {
    /// HTML §4.8.7 steps 3.1–3.5 for one `<object>` (found by discovery,
    /// inserted later, or whose `data`/`type` changed).
    pub(super) fn start_object(&mut self, node: NodeId) {
        let Some(el) = self.doc.element(node) else {
            return;
        };
        let data = el.get_attr(&atoms::DATA).map(str::trim).unwrap_or("");
        let type_attr = el.get_attr(&atoms::TYPE).map(str::to_owned);
        if data.is_empty() {
            // Nothing to show but the children (`classid` plugins are not
            // supported).
            if let Some(classid) = el.get_attr(&ferrite_dom::Atom::from("classid")) {
                report(
                    CompatArea::Html,
                    "<object classid> plugin (fallback content rendered)",
                    classid,
                );
            }
            self.objects.insert(node, ObjectState::Fallback);
            return;
        }
        let data = data.to_owned();
        // Step 3.1: a type attribute Ferrite does not support.
        if let Some(t) = &type_attr {
            let supported = type_essence(t).is_some_and(|e| is_image_type(&e));
            if !supported {
                report(
                    CompatArea::Html,
                    "<object> with a document or plugin type (fallback content rendered)",
                    t,
                );
                self.objects.insert(node, ObjectState::Fallback);
                return;
            }
        }
        // Step 3.2: parse the URL.
        let Some(url) = self.resolve(&data) else {
            self.objects.insert(node, ObjectState::Fallback);
            return;
        };
        if self.objects.len() >= MAX_OBJECTS {
            report(
                CompatArea::Html,
                "too many <object> elements (rest show fallback)",
                "",
            );
            self.objects.insert(node, ObjectState::Fallback);
            return;
        }
        let url_arc: Arc<str> = Arc::from(url.as_str());
        let request = self.subresource_request(url, Destination::Other, None);
        self.start_fetch(
            request,
            Pending::Object {
                node,
                url: url_arc,
                type_attr,
            },
            MAX_IMAGE_BYTES,
            super::SheetBlocking::default(),
        );
        self.objects.insert(node, ObjectState::Loading);
    }

    /// Steps 3.6–3.8: the fetch finished.
    pub(super) fn object_fetched(
        &mut self,
        node: NodeId,
        url: Arc<str>,
        type_attr: Option<String>,
        result: Result<Box<Response>, NetError>,
    ) {
        // The element left the document (or its `data` changed) meanwhile.
        if self.objects.get(&node) != Some(&ObjectState::Loading) {
            self.loads_done += 1;
            return;
        }
        let response = match result {
            Ok(r) if r.head.ok() => r,
            other => {
                // "If the load failed (e.g. there was an HTTP 404 error,
                // there was a DNS error), ... jump to the step below
                // labeled fallback."
                self.loads_done += 1;
                let reason = match other {
                    Err(e) => e.to_string(),
                    Ok(r) => super::http_status_reason(&r),
                };
                self.load_failed(&url, reason);
                self.object_fallback(node);
                return;
            }
        };
        let content_type = response.head.mime_type();
        let ty = resource_type(content_type.as_ref(), type_attr.as_deref(), &response.body);
        match ty {
            Some(t) if is_image_type(&t) && !response.body.is_empty() => {
                let token = self.env.loader.token();
                self.decoding.insert(token, Decoding::Object { node, url });
                self.env.loader.spawn_decode(token, response.body, false);
            }
            other => {
                self.loads_done += 1;
                if let Some(t) = other.filter(|t| !is_image_type(t)) {
                    report(
                        CompatArea::Html,
                        "<object> with a document or plugin type (fallback content rendered)",
                        &t,
                    );
                }
                self.object_fallback(node);
            }
        }
    }

    /// The image of an `<object>` was decoded (or could not be).
    pub(super) fn object_decoded(
        &mut self,
        node: NodeId,
        url: &Arc<str>,
        result: Result<Decoded, DecodeError>,
    ) {
        let decoded = match result {
            Ok(d) => d,
            Err(e) => {
                // "If the image cannot be rendered, e.g. because it is
                // malformed or in an unsupported format, jump to the step
                // below labeled fallback."
                if let Some(feature) = e.unsupported {
                    report(CompatArea::Image, feature, &e.detail);
                }
                self.load_failed(url, format!("undecodable <object> image: {}", e.detail));
                self.object_fallback(node);
                return;
            }
        };
        if self.objects.get(&node) != Some(&ObjectState::Loading) {
            return;
        }
        let bytes = decoded.data.rgba.len();
        if self.decoded_bytes.saturating_add(bytes) > super::MAX_DECODED_BYTES {
            report(
                CompatArea::Image,
                "decoded image memory limit reached (image dropped)",
                &crate::internal_pages::ellipsize(url, 200),
            );
            self.object_fallback(node);
            return;
        }
        self.decoded_bytes += bytes;
        let (width, height) = (decoded.data.width, decoded.data.height);
        let key = self.key_for(url);
        self.decoded.insert(key, Arc::new(decoded.data));
        self.resources
            .by_node
            .insert(node, LoadedImage { key, width, height });
        self.objects.insert(node, ObjectState::Image);
        // The element turns from an ordinary element with children into a
        // replaced element: its boxes are rebuilt.
        self.doc
            .mark_dirty(node, NodeFlags::CHILDREN_DIRTY | NodeFlags::LAYOUT_DIRTY);
        self.repaint = true;
    }

    /// Step 4 ("fallback"): the element represents its children.
    fn object_fallback(&mut self, node: NodeId) {
        let was = self.objects.insert(node, ObjectState::Fallback);
        if self.resources.by_node.remove(&node).is_some() || was == Some(ObjectState::Image) {
            self.doc
                .mark_dirty(node, NodeFlags::CHILDREN_DIRTY | NodeFlags::LAYOUT_DIRTY);
        }
    }

    /// What an `<object>` represents (tests, diagnostics).
    #[cfg(test)]
    pub(crate) fn object_state(&self, node: NodeId) -> Option<ObjectState> {
        self.objects.get(&node).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mime(s: &str) -> MimeType {
        MimeType::parse(s).unwrap()
    }

    #[test]
    fn image_types_exclude_xml() {
        assert!(is_image_type("image/png"));
        assert!(is_image_type("image/x-unknown"));
        assert!(!is_image_type("image/svg+xml"));
        assert!(!is_image_type("text/html"));
        assert!(!is_image_type("application/x-unknown"));
    }

    /// HTML §4.8.7 step 3.7, every branch.
    #[test]
    fn resource_types() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0];
        // Content-Type wins unless binary.
        assert_eq!(
            resource_type(Some(&mime("application/x-unknown")), None, b"ERROR").as_deref(),
            Some("application/x-unknown")
        );
        assert_eq!(
            resource_type(
                Some(&mime("text/html; charset=utf-8")),
                Some("image/png"),
                b"<p>"
            )
            .as_deref(),
            Some("text/html")
        );
        // Binary: an image type attribute decides, other attributes do not.
        let octet = mime("application/octet-stream");
        assert_eq!(
            resource_type(Some(&octet), Some("image/png"), &png).as_deref(),
            Some("image/png")
        );
        assert_eq!(resource_type(Some(&octet), Some("text/html"), &png), None);
        assert_eq!(resource_type(Some(&octet), None, &png), None);
        // text/plain is binary only with binary bytes.
        let plain = mime("text/plain");
        assert_eq!(
            resource_type(Some(&plain), Some("image/gif"), b"hello").as_deref(),
            Some("text/plain")
        );
        assert_eq!(
            resource_type(Some(&plain), Some("image/gif"), &png).as_deref(),
            Some("image/gif")
        );
        assert_eq!(
            resource_type(Some(&plain), Some("image/gif"), b"\xEF\xBB\xBF\x01").as_deref(),
            Some("text/plain")
        );
        // No Content-Type: the attribute, else the sniffed type.
        assert_eq!(
            resource_type(None, Some("image/jpeg"), b"x").as_deref(),
            Some("image/jpeg")
        );
        assert_eq!(
            resource_type(None, None, &png).as_deref(),
            Some("image/png")
        );
        assert_eq!(resource_type(None, None, b"plain"), None);
        assert_eq!(
            resource_type(None, Some("application/octet-stream"), &png),
            None
        );
    }

    #[test]
    fn image_patterns() {
        assert_eq!(sniff_image(b"GIF89a..."), Some("image/gif"));
        assert_eq!(sniff_image(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff_image(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(sniff_image(b"BM"), Some("image/bmp"));
        assert_eq!(sniff_image(b"<svg"), None);
    }
}
