//! The UI ↔ engine message boundary. Everything here is plain data and
//! serde-serializable, so that it can cross into a tab's renderer process
//! ([`ferrite_ipc`] is the format).
//!
//! What does not survive a round trip: a [`Frame`]'s display list loses its
//! image table (the pixels). The renderer process sends the pixels as
//! separate messages and the browser puts the table back together
//! (`process::frames`); a [`EngineEvent::Favicon`]'s pixels do cross, as a
//! byte string. Decoding checks what the format can (types, lengths, a
//! favicon's size against its pixels), not what a value means: a float may be
//! NaN, a position outside the page. Whoever receives a message from a
//! renderer checks that.
//!
//! # Coordinates, zoom and scrolling
//!
//! - **Window points**: the UI's device-independent pixels; equal to CSS
//!   px at 100% page zoom. [`EngineCommand::Resize`] carries the page
//!   viewport in window points and the screen's device pixel ratio.
//! - **Page zoom** ([`EngineCommand::SetZoom`]) is applied by the engine:
//!   the layout viewport in CSS px is `viewport / zoom`, and media queries
//!   and image selection see a device pixel ratio of
//!   `device_pixel_ratio × zoom` (the rasterization scale). Display lists
//!   are always in CSS px; the UI draws them scaled by `zoom`.
//! - **Page coordinates**: CSS px from the top-left of the canvas (the
//!   root scroller's content). Every [`InputEvent`] position is in page
//!   coordinates: `window point relative to the page viewport / zoom +
//!   root scroll offset`. Frames, damage and [`EngineEvent::ScrolledTo`]
//!   use page coordinates too.
//! - **Root scrolling is UI-side**: the UI scrolls the root for wheel and
//!   trackpad input without a round trip and reports the result with
//!   [`EngineCommand::ScrollTo`], so the engine can paint the right region,
//!   save the position in session history and scroll by keyboard from it.
//!   The engine scrolls the root itself for fragment navigation, history
//!   traversal and keyboard scrolling, and reports it with
//!   [`EngineEvent::ScrolledTo`]; the UI applies that position (echoing it
//!   back with `ScrollTo` is harmless).
//! - **Nested scroll containers are engine-side**: the UI forwards every
//!   wheel event as [`InputEvent::Wheel`]; the engine scrolls the innermost
//!   user-scrollable container under the pointer (chaining outward while a
//!   container is at its limit) and sends a new frame with updated
//!   `PushScrollFrame` offsets. Known Milestone 2 limitation: there is no
//!   arbitration with root scrolling yet, so a wheel over a vertically
//!   scrollable nested box may scroll both.
//! - **Frames** are coalesced to at most one per ~16 ms while things change,
//!   and none are sent while the tab is hidden ([`EngineCommand::SetVisible`]).
//! - **Animation frames** (HTML §8.1.7.3 "update the rendering", §8.10
//!   `requestAnimationFrame`) are paced by the display: when the page has
//!   animation frame callbacks waiting, the engine sends
//!   [`EngineEvent::AnimationFrameRequested`] once (it does not repeat it
//!   until the request has been answered). The UI answers with exactly one
//!   [`EngineCommand::AnimationFrame`] from the next GPUI frame callback of
//!   the window showing the tab; several requests before that frame get one
//!   answer. Hidden tabs get no animation frames: the UI keeps the request
//!   pending and answers it at the first frame after the tab is shown.

use std::sync::Arc;

use ferrite_gfx::{ImageData, Point, Rect, Size};
use ferrite_paint::DisplayList;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TabId(pub u64);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    /// Cmd on macOS, Windows key elsewhere.
    pub platform: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    /// Only reported to the page: the traversal is the browser UI's, which
    /// sends [`EngineCommand::GoBack`] (it also handles presses outside the
    /// page, and only one of the two may act on a press).
    Back,
    /// As [`Self::Back`], with [`EngineCommand::GoForward`].
    Forward,
}

/// Input events. Positions are in page coordinates (CSS px from the
/// top-left of the canvas: viewport-relative window point / zoom + root
/// scroll offset; see the module docs).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    MouseDown {
        position: Point,
        button: MouseButton,
        modifiers: Modifiers,
        click_count: u32,
    },
    MouseUp {
        position: Point,
        button: MouseButton,
        modifiers: Modifiers,
    },
    MouseMove {
        position: Point,
        modifiers: Modifiers,
    },
    MouseLeave,
    /// Scroll delta in CSS px (positive = content moves up / reveals below).
    /// The root is scrolled by the UI; the engine scrolls nested scroll
    /// containers under `position` (see the module docs).
    Wheel {
        position: Point,
        delta: Point,
        modifiers: Modifiers,
    },
    KeyDown {
        /// DOM `KeyboardEvent.key` value ("a", "Enter", "ArrowDown", …).
        key: String,
        modifiers: Modifiers,
        repeat: bool,
    },
    KeyUp {
        key: String,
        modifiers: Modifiers,
    },
    /// Committed text input (after IME composition).
    TextInput {
        text: String,
    },
}

/// Commands from the UI to a tab's engine thread.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum EngineCommand {
    /// Navigate to user input (a URL, a host like "wikipedia.org", or a search query).
    Navigate {
        input: String,
    },
    Reload {
        bypass_cache: bool,
    },
    Stop,
    GoBack,
    GoForward,
    /// Page viewport size in window points (CSS px at 100% zoom) and the
    /// screen's device pixel ratio. The engine applies the page zoom:
    /// layout viewport = `viewport / zoom`, effective DPR =
    /// `device_pixel_ratio × zoom` (see the module docs).
    Resize {
        viewport: Size,
        device_pixel_ratio: f32,
    },
    /// Page zoom factor (1.0 = 100%; clamped to 0.25–5). Changes the layout
    /// viewport (`viewport / zoom`) and the effective DPR (`dpr × zoom`).
    SetZoom(f32),
    /// The UI scrolled the root scroller to this position (page
    /// coordinates, CSS px; UI-driven smooth scrolling). Keeps the engine's
    /// root scroll offset, painted region and history entry up to date.
    ScrollTo(Point),
    Input(InputEvent),
    /// Tab became visible/hidden (hidden tabs throttle timers and rendering).
    SetVisible(bool),
    /// A display-synchronized rendering opportunity, answering
    /// [`EngineEvent::AnimationFrameRequested`]: the window showing the tab
    /// is drawing a frame (sent from GPUI's next-frame callback). The engine
    /// timestamps it on receipt and runs "update the rendering" (HTML
    /// §8.1.7.3): the animation frame callbacks with that timestamp, then
    /// style, layout and paint. See the module docs.
    AnimationFrame,
    Shutdown,
}

/// TLS/security state of the committed document, for the address bar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SecurityState {
    /// `ferrite:` / `about:` internal pages.
    Internal,
    /// `file:` or `data:`.
    Local,
    Insecure,
    Secure {
        protocol: String,
        cipher: String,
        certificate_subject: Option<String>,
    },
}

/// One rendered frame. Serialized without the display list's images (see
/// the module docs).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub display_list: Arc<DisplayList>,
    /// Damage in page coordinates since the previous frame (`None` = everything).
    pub damage: Option<Vec<Rect>>,
    /// Monotonic per tab.
    pub epoch: u64,
    /// Root scroll position the frame was built for.
    pub scroll: Point,
}

/// Most damage rectangles kept when frames are coalesced; beyond that the
/// damage becomes "everything".
pub const MAX_MERGED_DAMAGE: usize = 64;

/// Damage covering both an older frame's and a newer frame's changes
/// (`None` = everything). At most [`MAX_MERGED_DAMAGE`] rectangles come
/// out, however many go in.
pub fn merge_damage(older: Option<Vec<Rect>>, newer: Option<Vec<Rect>>) -> Option<Vec<Rect>> {
    let (mut older, newer) = (older?, newer?);
    if older.len().saturating_add(newer.len()) > MAX_MERGED_DAMAGE {
        return None;
    }
    older.extend(newer);
    Some(older)
}

impl Frame {
    /// This frame takes the place of `older`, which was never shown: the
    /// damage covers both (a viewer that skipped `older` still repaints what
    /// it changed). Everything else is this frame's own.
    pub fn supersede(&mut self, older: Frame) {
        self.damage = merge_damage(older.damage, self.damage.take());
    }
}

/// Mouse cursor requested by the page (CSS `cursor` used value).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorKind {
    Default,
    Pointer,
    Text,
    Crosshair,
    Move,
    NotAllowed,
    Wait,
    Progress,
    Help,
    ResizeEw,
    ResizeNs,
    Grab,
    Grabbing,
}

/// Events from a tab's engine thread to the UI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum EngineEvent {
    Frame(Frame),
    /// A navigation to `url` started. `browser_initiated`: the user started
    /// it from the browser's own UI (a typed URL, the Reload, Back and
    /// Forward buttons); only then does the address bar show the pending
    /// `url`. A page's own navigations and clicked links leave it alone, so
    /// a page cannot make the bar name another site while it stays on
    /// screen.
    NavigationStarted {
        url: String,
        browser_initiated: bool,
    },
    /// A new document was committed: the UI starts afresh (URL bar,
    /// security indicator, title, favicon, scroll position). Same-document
    /// navigations send [`EngineEvent::DocumentUrlChanged`] instead.
    Committed {
        url: String,
        security: SecurityState,
    },
    /// The current document's URL and security state, with the document
    /// itself unchanged: after a fragment navigation, `pushState()` and
    /// `replaceState()`, a traversal within the document, and whenever a
    /// navigation ends without a commit (`204`/`205`, Stop, one a
    /// same-document navigation cancelled), so the address bar shows the
    /// document on screen again. The UI updates the URL and the security
    /// indicator and nothing else (title, favicon, hovered link, cursor,
    /// load error and scroll stay).
    DocumentUrlChanged {
        url: String,
        security: SecurityState,
    },
    /// The document title (`<title>` with whitespace collapsed; the file
    /// name for text and image documents; the URL when there is none).
    TitleChanged(String),
    /// 0.0–1.0.
    LoadProgress(f32),
    /// Loading ended: the document and its subresources (style sheets,
    /// imports, images) loaded or failed, or the user pressed Stop.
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
    /// Hovered link URL for the status bubble (`None` to hide).
    HoveredLink(Option<String>),
    /// Canvas size and root scroll limits changed.
    ContentSizeChanged(Size),
    /// The engine scrolled the root (e.g. fragment navigation, keyboard,
    /// history traversal); page coordinates.
    ScrolledTo(Point),
    Favicon(#[serde(with = "favicon")] Option<Arc<ImageData>>),
    /// The engine thread panicked or failed; the UI shows a crash page.
    Crashed {
        reason: String,
    },
    /// The page has animation frame callbacks (`requestAnimationFrame`)
    /// waiting: answer with one [`EngineCommand::AnimationFrame`] at the
    /// next frame of the window showing the tab (not while it is hidden).
    /// Sent once per outstanding request. See the module docs.
    AnimationFrameRequested,
    /// The tab's event loop has not answered for several seconds (a script
    /// that does not end, or very long work). Sent by the browser side of a
    /// tab in its own process, never by an engine.
    Unresponsive,
    /// The event loop answers again after [`EngineEvent::Unresponsive`].
    Responsive,
}

/// A favicon's pixels as a byte string (not a sequence of numbers), and
/// checked against its size when decoded.
pub(crate) mod favicon {
    use std::fmt;
    use std::sync::Arc;

    use ferrite_gfx::ImageData;
    use serde::de::{self, Deserializer, SeqAccess, Visitor};
    use serde::ser::{Serialize, Serializer};
    use serde::{Deserialize, Serialize as SerializeDerive};

    struct Bytes<'a>(&'a [u8]);

    impl Serialize for Bytes<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.serialize_bytes(self.0)
        }
    }

    struct ByteBuf(Vec<u8>);

    impl<'de> Deserialize<'de> for ByteBuf {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = ByteBuf;

                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("a byte string")
                }

                fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<ByteBuf, E> {
                    Ok(ByteBuf(v.to_vec()))
                }

                fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<ByteBuf, E> {
                    Ok(ByteBuf(v))
                }

                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<ByteBuf, A::Error> {
                    // Self-describing formats only; never trust the hint.
                    let mut bytes = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(4096));
                    while let Some(byte) = seq.next_element()? {
                        bytes.push(byte);
                    }
                    Ok(ByteBuf(bytes))
                }
            }
            deserializer.deserialize_byte_buf(V)
        }
    }

    #[derive(SerializeDerive)]
    struct WireOut<'a> {
        width: u32,
        height: u32,
        rgba: Bytes<'a>,
    }

    #[derive(Deserialize)]
    struct WireIn {
        width: u32,
        height: u32,
        rgba: ByteBuf,
    }

    pub fn serialize<S: Serializer>(
        image: &Option<Arc<ImageData>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        image
            .as_ref()
            .map(|image| WireOut {
                width: image.width,
                height: image.height,
                rgba: Bytes(&image.rgba),
            })
            .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Arc<ImageData>>, D::Error> {
        let Some(wire) = Option::<WireIn>::deserialize(deserializer)? else {
            return Ok(None);
        };
        ImageData::new(wire.width, wire.height, wire.rgba.0)
            .map(|image| Some(Arc::new(image)))
            .ok_or_else(|| de::Error::custom("the favicon's pixels do not fit its size"))
    }
}

#[cfg(test)]
mod tests {
    use ferrite_gfx::{Color, CornerRadii};
    use ferrite_paint::DisplayItem;

    use super::*;

    /// A table of cases that fails to compile when a variant has none: each
    /// row is a pattern for its variant and samples of it. The `match` over
    /// the patterns must be exhaustive, and each sample must match the
    /// pattern of its row.
    macro_rules! variant_cases {
        ($name:ident: $ty:ty { $($pat:pat => [$($sample:expr),+ $(,)?]),+ $(,)? }) => {
            fn $name() -> Vec<$ty> {
                #[allow(dead_code, reason = "only its exhaustiveness matters")]
                fn every_variant_has_a_row(value: &$ty) {
                    match value {
                        $($pat => {}),+
                    }
                }
                let mut samples: Vec<$ty> = Vec::new();
                $(
                    for sample in [$($sample),+] {
                        assert!(matches!(&sample, $pat), "{sample:?} is not in its row");
                        samples.push(sample);
                    }
                )+
                samples
            }
        };
    }

    fn round_trip<T>(value: &T)
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
    {
        let bytes = ferrite_ipc::to_bytes(value).expect("encodes");
        let back: T = ferrite_ipc::from_bytes(&bytes).expect("decodes");
        assert_eq!(&back, value);
        // The same bytes cut anywhere are an error, never a panic.
        for end in 0..bytes.len().min(512) {
            assert!(ferrite_ipc::from_bytes::<T>(&bytes[..end]).is_err());
        }
    }

    const MODS: Modifiers = Modifiers {
        shift: true,
        control: false,
        alt: true,
        platform: false,
    };

    fn point(x: f32, y: f32) -> Point {
        Point { x, y }
    }

    variant_cases!(input_events: InputEvent {
        InputEvent::MouseDown { .. } => [
            InputEvent::MouseDown {
                position: point(1.5, -2.0),
                button: MouseButton::Left,
                modifiers: MODS,
                click_count: 3,
            },
            InputEvent::MouseDown {
                position: point(0.0, 0.0),
                button: MouseButton::Forward,
                modifiers: Modifiers::default(),
                click_count: u32::MAX,
            },
        ],
        InputEvent::MouseUp { .. } => [InputEvent::MouseUp {
            position: point(3.0, 4.0),
            button: MouseButton::Middle,
            modifiers: MODS,
        }],
        InputEvent::MouseMove { .. } => [InputEvent::MouseMove {
            position: point(5.0, 6.0),
            modifiers: Modifiers::default(),
        }],
        InputEvent::MouseLeave => [InputEvent::MouseLeave],
        InputEvent::Wheel { .. } => [InputEvent::Wheel {
            position: point(7.0, 8.0),
            delta: point(0.0, -120.0),
            modifiers: MODS,
        }],
        InputEvent::KeyDown { .. } => [InputEvent::KeyDown {
            key: "ArrowDown".into(),
            modifiers: MODS,
            repeat: true,
        }],
        InputEvent::KeyUp { .. } => [InputEvent::KeyUp {
            key: "é".into(),
            modifiers: Modifiers::default(),
        }],
        InputEvent::TextInput { .. } => [InputEvent::TextInput { text: "日本語 😀".into() }],
    });

    variant_cases!(commands: EngineCommand {
        EngineCommand::Navigate { .. } => [EngineCommand::Navigate { input: "example.org".into() }],
        EngineCommand::Reload { .. } => [
            EngineCommand::Reload { bypass_cache: true },
            EngineCommand::Reload { bypass_cache: false },
        ],
        EngineCommand::Stop => [EngineCommand::Stop],
        EngineCommand::GoBack => [EngineCommand::GoBack],
        EngineCommand::GoForward => [EngineCommand::GoForward],
        EngineCommand::Resize { .. } => [EngineCommand::Resize {
            viewport: Size { width: 800.0, height: 600.0 },
            device_pixel_ratio: 2.0,
        }],
        EngineCommand::SetZoom(_) => [EngineCommand::SetZoom(1.25)],
        EngineCommand::ScrollTo(_) => [EngineCommand::ScrollTo(point(0.0, 300.5))],
        EngineCommand::Input(_) => [
            EngineCommand::Input(InputEvent::MouseLeave),
            EngineCommand::Input(InputEvent::TextInput { text: String::new() }),
        ],
        EngineCommand::SetVisible(_) => [
            EngineCommand::SetVisible(true),
            EngineCommand::SetVisible(false),
        ],
        EngineCommand::AnimationFrame => [EngineCommand::AnimationFrame],
        EngineCommand::Shutdown => [EngineCommand::Shutdown],
    });

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect {
            origin: point(x, y),
            size: Size {
                width: w,
                height: h,
            },
        }
    }

    fn frame(epoch: u64, damage: Option<Vec<Rect>>) -> Frame {
        let mut list = DisplayList::new(
            Size {
                width: 800.0,
                height: 2400.0,
            },
            Color::new(1.0, 1.0, 1.0, 1.0),
        );
        list.push(DisplayItem::Rect {
            rect: rect(0.0, 0.0, 10.0, 10.0),
            radii: CornerRadii::default(),
            color: Color::new(1.0, 0.0, 0.0, 1.0),
        });
        Frame {
            display_list: Arc::new(list),
            damage,
            epoch,
            scroll: point(0.0, 12.0),
        }
    }

    fn security_states() -> Vec<SecurityState> {
        vec![
            SecurityState::Internal,
            SecurityState::Local,
            SecurityState::Insecure,
            SecurityState::Secure {
                protocol: "TLSv1.3".into(),
                cipher: "TLS_AES_128_GCM_SHA256".into(),
                certificate_subject: Some("example.org".into()),
            },
            SecurityState::Secure {
                protocol: String::new(),
                cipher: String::new(),
                certificate_subject: None,
            },
        ]
    }

    variant_cases!(events: EngineEvent {
        EngineEvent::Frame(_) => [
            EngineEvent::Frame(frame(1, None)),
            EngineEvent::Frame(frame(u64::MAX, Some(vec![rect(1.0, 2.0, 3.0, 4.0)]))),
        ],
        EngineEvent::NavigationStarted { .. } => [
            EngineEvent::NavigationStarted {
                url: "https://example.org/".into(),
                browser_initiated: true,
            },
            EngineEvent::NavigationStarted { url: String::new(), browser_initiated: false },
        ],
        EngineEvent::Committed { .. } => [
            EngineEvent::Committed {
                url: "https://example.org/".into(),
                security: security_states().remove(3),
            },
            EngineEvent::Committed {
                url: "ferrite://compat".into(),
                security: SecurityState::Internal,
            },
        ],
        EngineEvent::DocumentUrlChanged { .. } => [
            EngineEvent::DocumentUrlChanged {
                url: "file:///tmp/a.html#x".into(),
                security: SecurityState::Local,
            },
            EngineEvent::DocumentUrlChanged {
                url: "http://example.org/".into(),
                security: SecurityState::Insecure,
            },
        ],
        EngineEvent::TitleChanged(_) => [EngineEvent::TitleChanged("Titel \u{fc}".into())],
        EngineEvent::LoadProgress(_) => [EngineEvent::LoadProgress(0.5)],
        EngineEvent::LoadFinished => [EngineEvent::LoadFinished],
        EngineEvent::LoadFailed { .. } => [EngineEvent::LoadFailed {
            url: "https://example.org/".into(),
            error: "connection refused".into(),
        }],
        EngineEvent::HistoryChanged { .. } => [EngineEvent::HistoryChanged {
            can_go_back: true,
            can_go_forward: false,
        }],
        EngineEvent::CursorChanged(_) => [
            EngineEvent::CursorChanged(CursorKind::Default),
            EngineEvent::CursorChanged(CursorKind::Pointer),
            EngineEvent::CursorChanged(CursorKind::Text),
            EngineEvent::CursorChanged(CursorKind::Crosshair),
            EngineEvent::CursorChanged(CursorKind::Move),
            EngineEvent::CursorChanged(CursorKind::NotAllowed),
            EngineEvent::CursorChanged(CursorKind::Wait),
            EngineEvent::CursorChanged(CursorKind::Progress),
            EngineEvent::CursorChanged(CursorKind::Help),
            EngineEvent::CursorChanged(CursorKind::ResizeEw),
            EngineEvent::CursorChanged(CursorKind::ResizeNs),
            EngineEvent::CursorChanged(CursorKind::Grab),
            EngineEvent::CursorChanged(CursorKind::Grabbing),
        ],
        EngineEvent::HoveredLink(_) => [
            EngineEvent::HoveredLink(Some("https://example.org/a".into())),
            EngineEvent::HoveredLink(None),
        ],
        EngineEvent::ContentSizeChanged(_) => [
            EngineEvent::ContentSizeChanged(Size { width: 1000.0, height: 5000.0 }),
        ],
        EngineEvent::ScrolledTo(_) => [EngineEvent::ScrolledTo(point(0.0, 99.0))],
        EngineEvent::Favicon(_) => [
            EngineEvent::Favicon(None),
            EngineEvent::Favicon(ImageData::new(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]).map(Arc::new)),
        ],
        EngineEvent::Crashed { .. } => [EngineEvent::Crashed { reason: "signal 11".into() }],
        EngineEvent::AnimationFrameRequested => [EngineEvent::AnimationFrameRequested],
        EngineEvent::Unresponsive => [EngineEvent::Unresponsive],
        EngineEvent::Responsive => [EngineEvent::Responsive],
    });

    #[test]
    fn every_input_event_survives_the_message_format() {
        for event in input_events() {
            round_trip(&event);
        }
    }

    #[test]
    fn every_command_survives_the_message_format() {
        for command in commands() {
            round_trip(&command);
        }
    }

    #[test]
    fn every_event_survives_the_message_format() {
        for event in events() {
            round_trip(&event);
        }
        for security in security_states() {
            round_trip(&security);
        }
    }

    #[test]
    fn a_frame_crosses_without_its_images() {
        let mut list = DisplayList::new(
            Size {
                width: 1.0,
                height: 1.0,
            },
            Color::TRANSPARENT,
        );
        list.images.insert(
            ferrite_gfx::ImageKey(7),
            Arc::new(ImageData::new(1, 1, vec![0, 0, 0, 255]).unwrap()),
        );
        let frame = Frame {
            display_list: Arc::new(list),
            damage: None,
            epoch: 4,
            scroll: point(1.0, 2.0),
        };
        let bytes = ferrite_ipc::to_bytes(&frame).unwrap();
        let back: Frame = ferrite_ipc::from_bytes(&bytes).unwrap();
        assert!(back.display_list.images.is_empty());
        assert_eq!(
            (back.epoch, back.scroll, &back.damage),
            (4, frame.scroll, &None)
        );
    }

    #[test]
    fn favicon_pixels_are_a_byte_string_and_must_fit_their_size() {
        let pixels = vec![9u8; 4 * 4 * 4];
        let event = EngineEvent::Favicon(ImageData::new(4, 4, pixels.clone()).map(Arc::new));
        let bytes = ferrite_ipc::to_bytes(&event).unwrap();
        // A tag, 4 and 4, the length, and the pixels as they are.
        assert!(bytes.len() <= pixels.len() + 8, "{} bytes", bytes.len());
        assert!(bytes.windows(pixels.len()).any(|window| window == pixels));

        // The same message with a size that does not match its pixels.
        let mut lie = bytes.clone();
        let size_at = bytes.iter().position(|&b| b == 4).unwrap();
        lie[size_at] = 5;
        assert!(ferrite_ipc::from_bytes::<EngineEvent>(&lie).is_err());
    }

    #[test]
    fn a_newer_frame_covers_the_damage_of_the_one_it_replaces() {
        let (a, b) = (rect(0.0, 0.0, 1.0, 1.0), rect(5.0, 5.0, 1.0, 1.0));
        let mut newer = frame(2, Some(vec![b]));
        newer.supersede(frame(1, Some(vec![a])));
        assert_eq!(newer.damage, Some(vec![a, b]));
        assert_eq!(newer.epoch, 2, "the rest is the newer frame's");
        // Everything damaged, in either of them, is everything.
        let mut newer = frame(2, None);
        newer.supersede(frame(1, Some(vec![a])));
        assert_eq!(newer.damage, None);
        let mut newer = frame(2, Some(vec![b]));
        newer.supersede(frame(1, None));
        assert_eq!(newer.damage, None);
        // Too many rectangles become everything.
        assert_eq!(
            merge_damage(Some(vec![a; MAX_MERGED_DAMAGE]), Some(vec![a])),
            None
        );
        assert_eq!(
            merge_damage(Some(vec![a; MAX_MERGED_DAMAGE - 1]), Some(vec![a]))
                .map(|damage| damage.len()),
            Some(MAX_MERGED_DAMAGE)
        );
    }
}
