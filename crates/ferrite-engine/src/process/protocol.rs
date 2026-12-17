//! What the browser and a renderer process say to each other, as serde
//! types for [`ferrite_ipc`] ([`write_message`](ferrite_ipc::write_message)
//! frames them).
//!
//! The browser reads [`FromRenderer`] as hostile input. Three things keep a
//! renderer from making the browser do more than it may:
//!
//! - An event crosses as a [`WireEvent`], which has no `Frame` (a display
//!   list is decoded and checked by `frames`, with its own limits) and none
//!   of the events only the browser sends.
//! - Everything that grows when decoded is bounded by its own `serde(with)`
//!   module (compat changes and entries, header maps, URLs).
//! - The ids that name things (`TabId`, the tab of a storage notice) are
//!   never read from a message: the connection says whose message it is.
//!   What the browser can know it makes itself: the `Committed` event, the
//!   storage notices, the URL of a document's cookies.
//!
//! What a message *means* is checked by the receiver: `host` runs it through
//! `Policy`.

use std::io::{self, Write};
use std::sync::Arc;

use ferrite_gfx::compat::{CompatChange, CompatEntry};
use ferrite_gfx::{ImageData, Size};
use ferrite_net::{ClientInfo, FetchEvent, Request};
use serde::{Deserialize, Serialize};

use super::frames::FrameMessage;
use crate::messages::{CursorKind, EngineCommand, EngineEvent, InputEvent, SecurityState, TabId};
use crate::web_storage::{StorageNotice, StorageOp, StorageReply};

/// Longest value of a `document.cookie` assignment the browser passes on
/// (a cookie is at most 4,096 bytes; some slack for what the jar tolerates).
pub(crate) const MAX_COOKIE_BYTES: usize = 64 << 10;

/// What the browser tells a renderer first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Init {
    pub tab: TabId,
    /// The engine's search URL template.
    pub search_url: String,
    /// What `navigator` reports.
    pub client: ClientInfo,
    pub viewport: Size,
    pub device_pixel_ratio: f32,
    /// Whether the tab runs scripts.
    pub scripting: bool,
    /// Address-bar input the tab starts with.
    pub initial: Option<String>,
}

/// Browser to renderer.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum ToRenderer {
    /// First, once.
    Init(Init),
    /// What the user did.
    Command(EngineCommand),
    /// A step of a fetch the renderer asked for.
    Fetch { id: u64, event: FetchEvent },
    /// The answer to [`FromRenderer::Call`] `call`.
    Reply { call: u64, reply: CallReply },
    /// Another tab changed `localStorage` (HTML §12.2.4).
    StorageNotice(Arc<StorageNotice>),
    /// Notices for the tab's document were dropped.
    StorageOverflow,
    /// Answer with [`FromRenderer::Pong`].
    Ping(u64),
}

/// Renderer to browser.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum FromRenderer {
    /// An event for the UI (never a frame).
    Event(WireEvent),
    /// A step of getting a frame across.
    Frame(FrameMessage),
    /// A network request (`request.origin` is checked and set by the
    /// browser). `max_bytes` is the most body the renderer takes.
    Fetch(Box<FetchRequest>),
    /// The renderer is no longer interested in this fetch.
    CancelFetch { id: u64 },
    /// The renderer commits the document at `url`: sent before the document
    /// can ask for anything.
    Commit { url: String },
    /// A question the tab thread waits for the answer to; `call` grows by
    /// one with every call. A change to `localStorage` is a call too: the
    /// browser makes the notice for the other tabs from what it executed.
    Call { call: u64, op: CallOp },
    /// The serialized origin of the committed document's `localStorage`
    /// (`None`: it has none).
    StorageOrigin(Option<String>),
    /// What the renderer's compat log recorded since the last time.
    Compat(#[serde(with = "ferrite_gfx::compat::wire_changes")] Vec<CompatChange>),
    /// The answer to [`ToRenderer::Ping`] `n` (and every earlier one).
    Pong(u64),
}

/// A fetch as it crosses.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FetchRequest {
    pub id: u64,
    pub request: Request,
    pub max_bytes: u64,
    /// Fetch §5.6 `keepalive`: the fetch outlives the renderer.
    pub keepalive: bool,
}

/// A synchronous question of a renderer's tab thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum CallOp {
    /// `localStorage` of the committed document's origin.
    Storage { origin: String, op: StorageOp },
    /// `document.cookie`, read, for the document at `url`. The browser uses
    /// the URL only if it is of the committed document's origin (after a
    /// `pushState` the engine's URL is ahead of the browser's); else the
    /// committed document's own.
    Cookies { url: String },
    /// `document.cookie = value`, for the document at `url` (as above).
    SetCookie { url: String, cookie: String },
    /// The browser's compat log, for `ferrite://compat`.
    CompatSnapshot,
}

/// The answer to a [`CallOp`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum CallReply {
    Storage(StorageReply),
    Cookies(String),
    /// The call has no result.
    Done,
    Compat {
        #[serde(with = "ferrite_gfx::compat::wire_entries")]
        entries: Vec<CompatEntry>,
        dropped: u64,
    },
}

/// [`EngineEvent`] as a renderer may send it: without `Frame`, and without
/// the events that only the browser sends.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum WireEvent {
    NavigationStarted {
        url: String,
        browser_initiated: bool,
    },
    Committed {
        url: String,
        security: SecurityState,
    },
    DocumentUrlChanged {
        url: String,
        security: SecurityState,
    },
    TitleChanged(String),
    LoadProgress(f32),
    LoadFinished,
    LoadFailed {
        url: String,
        error: String,
    },
    HistoryChanged {
        can_go_back: bool,
        can_go_forward: bool,
    },
    CursorChanged(CursorKind),
    HoveredLink(Option<String>),
    ContentSizeChanged(Size),
    ScrolledTo(ferrite_gfx::Point),
    Favicon(#[serde(with = "crate::messages::favicon")] Option<Arc<ImageData>>),
    Crashed {
        reason: String,
    },
    AnimationFrameRequested,
}

impl WireEvent {
    /// The wire form of `event`; a frame, or an event that only the browser
    /// sends, comes back as the error.
    pub(crate) fn from_event(event: EngineEvent) -> Result<Self, EngineEvent> {
        Ok(match event {
            EngineEvent::NavigationStarted {
                url,
                browser_initiated,
            } => Self::NavigationStarted {
                url,
                browser_initiated,
            },
            EngineEvent::Committed { url, security } => Self::Committed { url, security },
            EngineEvent::DocumentUrlChanged { url, security } => {
                Self::DocumentUrlChanged { url, security }
            }
            EngineEvent::TitleChanged(title) => Self::TitleChanged(title),
            EngineEvent::LoadProgress(progress) => Self::LoadProgress(progress),
            EngineEvent::LoadFinished => Self::LoadFinished,
            EngineEvent::LoadFailed { url, error } => Self::LoadFailed { url, error },
            EngineEvent::HistoryChanged {
                can_go_back,
                can_go_forward,
            } => Self::HistoryChanged {
                can_go_back,
                can_go_forward,
            },
            EngineEvent::CursorChanged(cursor) => Self::CursorChanged(cursor),
            EngineEvent::HoveredLink(link) => Self::HoveredLink(link),
            EngineEvent::ContentSizeChanged(size) => Self::ContentSizeChanged(size),
            EngineEvent::ScrolledTo(point) => Self::ScrolledTo(point),
            EngineEvent::Favicon(icon) => Self::Favicon(icon),
            EngineEvent::Crashed { reason } => Self::Crashed { reason },
            EngineEvent::AnimationFrameRequested => Self::AnimationFrameRequested,
            other @ (EngineEvent::Frame(_)
            | EngineEvent::Unresponsive
            | EngineEvent::Responsive) => {
                return Err(other);
            }
        })
    }

    pub(crate) fn into_event(self) -> EngineEvent {
        match self {
            Self::NavigationStarted {
                url,
                browser_initiated,
            } => EngineEvent::NavigationStarted {
                url,
                browser_initiated,
            },
            Self::Committed { url, security } => EngineEvent::Committed { url, security },
            Self::DocumentUrlChanged { url, security } => {
                EngineEvent::DocumentUrlChanged { url, security }
            }
            Self::TitleChanged(title) => EngineEvent::TitleChanged(title),
            Self::LoadProgress(progress) => EngineEvent::LoadProgress(progress),
            Self::LoadFinished => EngineEvent::LoadFinished,
            Self::LoadFailed { url, error } => EngineEvent::LoadFailed { url, error },
            Self::HistoryChanged {
                can_go_back,
                can_go_forward,
            } => EngineEvent::HistoryChanged {
                can_go_back,
                can_go_forward,
            },
            Self::CursorChanged(cursor) => EngineEvent::CursorChanged(cursor),
            Self::HoveredLink(link) => EngineEvent::HoveredLink(link),
            Self::ContentSizeChanged(size) => EngineEvent::ContentSizeChanged(size),
            Self::ScrolledTo(point) => EngineEvent::ScrolledTo(point),
            Self::Favicon(icon) => EngineEvent::Favicon(icon),
            Self::Crashed { reason } => EngineEvent::Crashed { reason },
            Self::AnimationFrameRequested => EngineEvent::AnimationFrameRequested,
        }
    }
}

/// Encode `message` into `buffer` (replacing its content) and write it as
/// one framed message. The caller flushes.
pub(crate) fn write<T: Serialize>(
    stream: &mut impl Write,
    buffer: &mut Vec<u8>,
    message: &T,
) -> io::Result<()> {
    buffer.clear();
    ferrite_ipc::to_writer_buf(message, buffer)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let result = ferrite_ipc::write_message(stream, buffer);
    // One huge message (an image) must not keep its memory.
    if buffer.capacity() > 16 << 20 {
        *buffer = Vec::new();
    }
    result
}

/// The answer for an area that is not there (the browser is gone, or the
/// document has no right to the origin it names).
pub(crate) fn empty_storage_reply(op: &StorageOp) -> StorageReply {
    match op {
        StorageOp::Get(_) | StorageOp::Key(_) => StorageReply::Text(None),
        StorageOp::Len => StorageReply::Count(0),
        StorageOp::Keys => StorageReply::Keys(Vec::new()),
        StorageOp::Set(..) | StorageOp::Remove(_) | StorageOp::Clear => {
            StorageReply::Changed(Ok(None))
        }
    }
}

/// What an event of this kind is for the flood control: the cost, in
/// thousandths of a token. Frames, fonts and images are paced by the
/// renderer's outbox and cost nothing here.
pub(crate) fn token_cost(message: &FromRenderer) -> u32 {
    match message {
        FromRenderer::Frame(_) => 0,
        // A call waits for its answer; the renderer asking faster than the
        // browser answers only fills its own pipe. (A write to
        // `localStorage` is one call and nothing more: the browser makes the
        // notice for the other tabs.)
        FromRenderer::Call { .. } => 100,
        _ => 1000,
    }
}

/// How many bytes make a token of the byte limit.
pub(crate) const BYTES_PER_TOKEN: usize = 4096;

/// What a message of `len` encoded bytes costs the byte limit, in thousandths
/// of a token (of [`BYTES_PER_TOKEN`] bytes). Frames cost nothing (the
/// renderer's outbox paces them, and their images have their own limit).
pub(crate) fn byte_cost(message: &FromRenderer, len: usize) -> u32 {
    if matches!(message, FromRenderer::Frame(_)) {
        return 0;
    }
    u32::try_from(len.saturating_mul(1000) / BYTES_PER_TOKEN).unwrap_or(u32::MAX)
}

/// Bytes of memory a queued message holds on to, about; for the bound of
/// the browser's outbox.
pub(crate) fn queued_cost(message: &ToRenderer) -> usize {
    const BASE: usize = 128;
    BASE + match message {
        ToRenderer::Fetch {
            event: FetchEvent::Data(bytes),
            ..
        } => bytes.len(),
        ToRenderer::Fetch { .. } => 2048,
        ToRenderer::Command(EngineCommand::Navigate { input }) => input.len(),
        ToRenderer::Command(EngineCommand::Input(
            InputEvent::TextInput { text } | InputEvent::KeyDown { key: text, .. },
        )) => text.len(),
        ToRenderer::Reply { reply, .. } => match reply {
            CallReply::Cookies(text) => text.len(),
            CallReply::Storage(StorageReply::Text(Some(text))) => text.len(),
            CallReply::Storage(StorageReply::Keys(keys)) => {
                keys.iter().map(|key| key.len() + 8).sum()
            }
            CallReply::Compat { entries, .. } => entries.len() * 256,
            _ => 0,
        },
        ToRenderer::StorageNotice(notice) => notice.size(),
        ToRenderer::Init(init) => init.search_url.len(),
        _ => 0,
    }
}

/// The encoding of a message in which a renderer says the title changed
/// (for the test renderers that misbehave).
pub(crate) fn title_event(title: &str) -> Vec<u8> {
    ferrite_ipc::to_bytes(&FromRenderer::Event(WireEvent::TitleChanged(
        title.to_string(),
    )))
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use ferrite_net::{NetError, Request};
    use ferrite_store::StorageChange;

    use super::*;

    fn round_trip<T>(value: &T) -> T
    where
        T: Serialize + for<'de> Deserialize<'de>,
    {
        let bytes = ferrite_ipc::to_bytes(value).unwrap();
        ferrite_ipc::from_bytes(&bytes).unwrap()
    }

    #[test]
    fn every_engine_event_but_the_browsers_and_frames_has_a_wire_form() {
        let events = [
            EngineEvent::NavigationStarted {
                url: "https://a.test/".into(),
                browser_initiated: true,
            },
            EngineEvent::Committed {
                url: "https://a.test/".into(),
                security: SecurityState::Insecure,
            },
            EngineEvent::DocumentUrlChanged {
                url: "https://a.test/#x".into(),
                security: SecurityState::Internal,
            },
            EngineEvent::TitleChanged("t".into()),
            EngineEvent::LoadProgress(0.5),
            EngineEvent::LoadFinished,
            EngineEvent::LoadFailed {
                url: "u".into(),
                error: "e".into(),
            },
            EngineEvent::HistoryChanged {
                can_go_back: true,
                can_go_forward: false,
            },
            EngineEvent::CursorChanged(CursorKind::Pointer),
            EngineEvent::HoveredLink(Some("l".into())),
            EngineEvent::HoveredLink(None),
            EngineEvent::ContentSizeChanged(Size::new(1.0, 2.0)),
            EngineEvent::ScrolledTo(ferrite_gfx::Point::new(3.0, 4.0)),
            EngineEvent::Favicon(None),
            EngineEvent::Favicon(ImageData::new(1, 1, vec![1, 2, 3, 4]).map(Arc::new)),
            EngineEvent::Crashed { reason: "r".into() },
            EngineEvent::AnimationFrameRequested,
        ];
        for event in events {
            let wire = WireEvent::from_event(event.clone()).unwrap();
            let back = round_trip(&wire).into_event();
            assert_eq!(back, event);
        }
        assert!(WireEvent::from_event(EngineEvent::Unresponsive).is_err());
        assert!(WireEvent::from_event(EngineEvent::Responsive).is_err());
    }

    #[test]
    fn the_browsers_own_events_do_not_decode_as_wire_events() {
        // `Unresponsive` and `Responsive` are the last two variants of
        // `EngineEvent`: their indices are past the end of `WireEvent`.
        for event in [EngineEvent::Unresponsive, EngineEvent::Responsive] {
            let bytes = ferrite_ipc::to_bytes(&event).unwrap();
            assert!(ferrite_ipc::from_bytes::<WireEvent>(&bytes).is_err());
        }
        for index in 15..=255u8 {
            assert!(ferrite_ipc::from_bytes::<WireEvent>(&[index]).is_err());
        }
    }

    #[test]
    fn messages_round_trip() {
        let init = ToRenderer::Init(Init {
            tab: TabId(7),
            search_url: "https://s.test/?q=%s".into(),
            client: ClientInfo {
                user_agent: "UA".into(),
                accept_language: "en".into(),
            },
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 2.0,
            scripting: true,
            initial: Some("example.com".into()),
        });
        let bytes = ferrite_ipc::to_bytes(&init).unwrap();
        let back: ToRenderer = ferrite_ipc::from_bytes(&bytes).unwrap();
        assert_eq!(format!("{init:?}"), format!("{back:?}"));

        let to = [
            ToRenderer::Command(EngineCommand::GoBack),
            ToRenderer::Fetch {
                id: 3,
                event: FetchEvent::Data(ferrite_net::Bytes::from_static(b"body")),
            },
            ToRenderer::Fetch {
                id: 4,
                event: FetchEvent::Done(Err(NetError::Cancelled)),
            },
            ToRenderer::Reply {
                call: 9,
                reply: CallReply::Storage(StorageReply::Changed(Ok(Some(StorageChange {
                    key: Some("k".into()),
                    old: None,
                    new: Some("v".into()),
                })))),
            },
            ToRenderer::Reply {
                call: 10,
                reply: CallReply::Compat {
                    entries: Vec::new(),
                    dropped: 3,
                },
            },
            ToRenderer::StorageNotice(Arc::new(StorageNotice {
                origin: "https://a.test".into(),
                key: None,
                old_value: None,
                new_value: None,
                url: "https://a.test/".into(),
            })),
            ToRenderer::StorageOverflow,
            ToRenderer::Ping(5),
        ];
        for message in to {
            let bytes = ferrite_ipc::to_bytes(&message).unwrap();
            let back: ToRenderer = ferrite_ipc::from_bytes(&bytes).unwrap();
            assert_eq!(format!("{message:?}"), format!("{back:?}"));
        }

        let request = Request::parse("https://a.test/x").unwrap();
        let from = [
            FromRenderer::Event(WireEvent::LoadFinished),
            FromRenderer::Fetch(Box::new(FetchRequest {
                id: 1,
                request,
                max_bytes: 10,
                keepalive: true,
            })),
            FromRenderer::CancelFetch { id: 1 },
            FromRenderer::Commit {
                url: "about:blank".into(),
            },
            FromRenderer::Call {
                call: 1,
                op: CallOp::Storage {
                    origin: "https://a.test".into(),
                    op: StorageOp::Set("a".into(), "b".into()),
                },
            },
            FromRenderer::Call {
                call: 2,
                op: CallOp::SetCookie {
                    url: "https://a.test/".into(),
                    cookie: "a=b".into(),
                },
            },
            FromRenderer::StorageOrigin(Some("https://a.test".into())),
            FromRenderer::Compat(Vec::new()),
            FromRenderer::Pong(2),
        ];
        for message in from {
            let bytes = ferrite_ipc::to_bytes(&message).unwrap();
            let back: FromRenderer = ferrite_ipc::from_bytes(&bytes).unwrap();
            assert_eq!(format!("{message:?}"), format!("{back:?}"));
        }
    }

    #[test]
    fn hostile_bytes_decode_to_errors_and_never_allocate_from_a_length() {
        // Every prefix of a valid message, and every byte flipped, either
        // decodes or is an error; none panics.
        let message = FromRenderer::Call {
            call: 1,
            op: CallOp::Storage {
                origin: "https://a.test".into(),
                op: StorageOp::Set("key".into(), "value".into()),
            },
        };
        let bytes = ferrite_ipc::to_bytes(&message).unwrap();
        for end in 0..bytes.len() {
            assert!(ferrite_ipc::from_bytes::<FromRenderer>(&bytes[..end]).is_err());
        }
        for i in 0..bytes.len() {
            for flip in [0x01, 0x80, 0xff] {
                let mut copy = bytes.clone();
                copy[i] ^= flip;
                let _ = ferrite_ipc::from_bytes::<FromRenderer>(&copy);
            }
        }
        // A string announcing 2^60 bytes, and a compat list announcing as
        // many changes.
        let mut huge = vec![0x04, 0x00]; // any variant: the length follows
        huge.extend_from_slice(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x10]);
        let _ = ferrite_ipc::from_bytes::<FromRenderer>(&huge);
        let mut compat = vec![0x07];
        compat.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x0f]);
        assert!(ferrite_ipc::from_bytes::<FromRenderer>(&compat).is_err());
    }

    #[test]
    fn calls_cost_less_than_events_and_frames_nothing() {
        assert_eq!(token_cost(&FromRenderer::Pong(1)), 1000);
        assert_eq!(
            token_cost(&FromRenderer::Call {
                call: 1,
                op: CallOp::Cookies {
                    url: "https://a.test/".into()
                }
            }),
            100
        );
        assert_eq!(
            token_cost(&FromRenderer::Frame(FrameMessage::ReleaseImage(1))),
            0
        );
    }

    #[test]
    fn queued_costs_follow_what_a_message_holds() {
        let big = ToRenderer::Fetch {
            id: 1,
            event: FetchEvent::Data(ferrite_net::Bytes::from(vec![0; 10_000])),
        };
        assert!(queued_cost(&big) >= 10_000);
        assert!(queued_cost(&ToRenderer::Ping(1)) < 1000);
    }
}
