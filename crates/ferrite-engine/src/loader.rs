//! The engine thread's single event channel and resource loading.
//!
//! Everything that can wake an engine thread arrives as a [`Msg`] on one
//! `std::sync::mpsc` channel: UI commands, network completions (fetches run
//! on `ferrite-net`'s tokio runtime and report through [`CollectSink`]),
//! and image decodes (run on rayon's pool). The engine thread therefore
//! never blocks on the network or on a decoder, and handles commands and
//! completions in arrival order.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;

use ferrite_gfx::ImageData;
use ferrite_net::{
    Bytes, Canceller, FetchEvent, FetchEventSink, NetError, NetService, Request, Response,
    ResponseHead, StatusCode, process_data_url,
};

use crate::images::{self, DecodeError, Decoded};
use crate::messages::EngineCommand;

/// Body size limits per resource kind.
pub(crate) const MAX_DOCUMENT_BYTES: usize = 128 << 20;
pub(crate) const MAX_STYLESHEET_BYTES: usize = 16 << 20;
pub(crate) const MAX_IMAGE_BYTES: usize = 64 << 20;
pub(crate) const MAX_FAVICON_BYTES: usize = 4 << 20;
pub(crate) const MAX_SCRIPT_BYTES: usize = 16 << 20;

/// Navigation progress messages are sent at most every this many bytes.
const PROGRESS_STEP: usize = 64 << 10;

/// Result of an off-thread decode.
#[derive(Debug)]
pub(crate) enum DecodeOutput {
    Image(Result<Decoded, DecodeError>),
    Favicon(Result<ImageData, DecodeError>),
}

/// One event for an engine thread.
#[derive(Debug)]
pub(crate) enum Msg {
    Command(EngineCommand),
    /// The response head of a navigation fetch (sent before the body).
    Head {
        token: u64,
        head: Box<ResponseHead>,
    },
    /// Body bytes received so far by a navigation fetch.
    Progress {
        token: u64,
        received: u64,
    },
    /// A fetch finished, with the whole body.
    Done {
        token: u64,
        result: Result<Box<Response>, NetError>,
    },
    /// An image decode finished.
    Decoded {
        token: u64,
        output: DecodeOutput,
    },
    /// Another tab changed `localStorage` (HTML §12.2.4): fire `storage`
    /// events at this tab's same-origin document.
    Storage(std::sync::Arc<crate::web_storage::StorageNotice>),
}

/// Whether a fetch reports its head and progress (navigations) or only
/// its completion (subresources).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SinkMode {
    Navigation,
    Subresource,
}

/// Collects a fetch's body on the network thread and forwards it to the
/// engine channel in one message (plus the head and throttled progress for
/// navigations), enforcing a body size limit.
struct CollectSink {
    tx: Sender<Msg>,
    token: u64,
    mode: SinkMode,
    max_bytes: usize,
    head: Option<Box<ResponseHead>>,
    body: Vec<u8>,
    next_progress: usize,
    finished: bool,
}

impl CollectSink {
    fn finish(&mut self, result: Result<Box<Response>, NetError>) -> bool {
        self.finished = true;
        let _ = self.tx.send(Msg::Done {
            token: self.token,
            result,
        });
        false
    }
}

impl FetchEventSink for CollectSink {
    fn deliver(&mut self, event: FetchEvent) -> bool {
        if self.finished {
            return false;
        }
        match event {
            FetchEvent::Head(head) => {
                if self.mode == SinkMode::Navigation
                    && self
                        .tx
                        .send(Msg::Head {
                            token: self.token,
                            head: head.clone(),
                        })
                        .is_err()
                {
                    return false;
                }
                self.head = Some(head);
                true
            }
            FetchEvent::Data(bytes) => {
                if self.body.len().saturating_add(bytes.len()) > self.max_bytes {
                    let limit = self.max_bytes as u64;
                    return self.finish(Err(NetError::BodyTooLarge { limit }));
                }
                self.body.extend_from_slice(&bytes);
                if self.mode == SinkMode::Navigation && self.body.len() >= self.next_progress {
                    self.next_progress = self.body.len() + PROGRESS_STEP;
                    return self
                        .tx
                        .send(Msg::Progress {
                            token: self.token,
                            received: self.body.len() as u64,
                        })
                        .is_ok();
                }
                true
            }
            FetchEvent::Done(Ok(summary)) => {
                let result = match self.head.take() {
                    Some(mut head) => {
                        head.timing = summary.timing;
                        Ok(Box::new(Response {
                            head: *head,
                            body: Bytes::from(std::mem::take(&mut self.body)),
                        }))
                    }
                    None => Err(NetError::Protocol(
                        "fetch finished without a response".into(),
                    )),
                };
                self.finish(result)
            }
            FetchEvent::Done(Err(error)) => self.finish(Err(error)),
        }
    }
}

/// Starts fetches and decodes that report back to one engine channel.
/// Cheap to clone; every page of a tab shares the token counter, so a late
/// completion for a page that is gone never matches a live token.
#[derive(Clone)]
pub(crate) struct Loader {
    net: Option<Arc<NetService>>,
    tx: Sender<Msg>,
    tokens: Arc<AtomicU64>,
}

impl Loader {
    pub(crate) fn new(net: Option<Arc<NetService>>, tx: Sender<Msg>) -> Self {
        Self {
            net,
            tx,
            tokens: Arc::new(AtomicU64::new(1)),
        }
    }

    /// A fresh token.
    pub(crate) fn token(&self) -> u64 {
        self.tokens.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn sender(&self) -> &Sender<Msg> {
        &self.tx
    }

    /// Start a fetch. Without a network service only `data:` URLs load
    /// (decoded locally); everything else fails as blocked.
    pub(crate) fn fetch(
        &self,
        request: Request,
        mode: SinkMode,
        max_bytes: usize,
    ) -> (u64, Option<Canceller>) {
        let token = self.token();
        let Some(net) = &self.net else {
            self.fetch_offline(token, &request, mode);
            return (token, None);
        };
        let sink = CollectSink {
            tx: self.tx.clone(),
            token,
            mode,
            max_bytes,
            head: None,
            body: Vec::new(),
            next_progress: PROGRESS_STEP,
            finished: false,
        };
        let (_, canceller) = net.fetch_with_sink(request, sink);
        (token, Some(canceller))
    }

    fn fetch_offline(&self, token: u64, request: &Request, mode: SinkMode) {
        let result = if request.url.scheme() == "data" {
            match process_data_url(&request.url) {
                Some(data) => Ok(Box::new(Response::with_content_type(
                    request.url.clone(),
                    StatusCode::OK,
                    &data.mime_type.to_string(),
                    data.body,
                ))),
                None => Err(NetError::InvalidUrl(format!(
                    "malformed data: URL {}",
                    request.url
                ))),
            }
        } else {
            Err(NetError::Blocked {
                reason: "offline: no network service".into(),
            })
        };
        if mode == SinkMode::Navigation
            && let Ok(response) = &result
        {
            let _ = self.tx.send(Msg::Head {
                token,
                head: Box::new(response.head.clone()),
            });
        }
        let _ = self.tx.send(Msg::Done { token, result });
    }

    /// Decode an image on rayon's pool. Decoder panics (bugs in a codec
    /// meeting hostile data) are caught: rayon would otherwise abort the
    /// process.
    pub(crate) fn spawn_decode(&self, token: u64, bytes: Bytes, favicon: bool) {
        let tx = self.tx.clone();
        rayon::spawn(move || {
            let output = if favicon {
                DecodeOutput::Favicon(
                    catch_unwind(AssertUnwindSafe(|| images::decode_favicon(&bytes)))
                        .unwrap_or_else(|_| Err(decoder_panicked())),
                )
            } else {
                DecodeOutput::Image(
                    catch_unwind(AssertUnwindSafe(|| images::decode(&bytes)))
                        .unwrap_or_else(|_| Err(decoder_panicked())),
                )
            };
            let _ = tx.send(Msg::Decoded { token, output });
        });
    }
}

fn decoder_panicked() -> DecodeError {
    DecodeError {
        unsupported: Some("image decoder failure"),
        detail: "the decoder panicked".into(),
    }
}
