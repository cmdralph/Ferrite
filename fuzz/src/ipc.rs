//! Harnesses for `ferrite-ipc`, the codec and framing that carry what a
//! renderer process writes to the browser. That is hostile input: nothing
//! here may panic, loop, or allocate beyond what the input's own size
//! justifies.
//!
//! - [`decode`] (`ipc_decode`): arbitrary bytes through `ferrite_ipc::from_bytes`
//!   into one of the message types.
//! - [`framing`] (`ipc_framing`): `read_message` over a stream that hands out
//!   arbitrary chunks.
//! - [`display_list`] (`ipc_display_list`): a decoded `DisplayList` through
//!   the receiver's steps (`validate_untrusted`, `retain_map_fonts`) and, if
//!   it is valid and small, the software compositor and the driver.
//!
//! The frame decoder (`FrameDecoder`) and the policy checks live inside
//! `ferrite-engine`, which is not a dependency of this crate (it needs the
//! workspace's patched JavaScript engine) and whose internals stay private:
//! their hostile-input tests are unit tests in `crates/ferrite-engine`
//! (`process/frames.rs`, `hostile_input_never_panics` and friends). The
//! engine's own `EngineCommand` and `EngineEvent` are mirrored below by
//! types of the same shapes.

use std::any::type_name;
use std::collections::{BTreeMap, HashMap};
use std::io::{self, ErrorKind, Read};
use std::sync::Arc;

use ferrite_compositor::FrameParams;
use ferrite_css::properties::Origin;
use ferrite_css::{Device, StyleMap, Stylesheet, Stylist};
use ferrite_dom::{Document, atoms};
use ferrite_gfx::test_font::{AHEM_FONT_ID, AhemFont};
use ferrite_gfx::{Color, FontAnnouncement, FontId, ImageData, Point, Rect, Size};
use ferrite_html::{ParseOptions, parse_document};
use ferrite_ipc::{
    CodecError, MAX_MESSAGE_BYTES, expect_handshake, from_bytes, read_message, to_bytes,
    write_handshake, write_message,
};
use ferrite_layout::{ImageResources, LayoutContext, LayoutTree};
use ferrite_net::{FetchEvent, Request, ResponseHead};
use ferrite_paint::{DisplayItem, DisplayList, PaintContext, build_display_list};
use serde::{Deserialize, Serialize};

use crate::compositor::{capabilities, composite_checks, generate};
use crate::reader::ByteReader;

// ---------------------------------------------------------------------------
// Mirrors of the engine's message types (`ferrite_engine::messages`).

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub platform: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    Back,
    Forward,
}

/// Mirrors `InputEvent`: struct variants with nested structs, an enum and a
/// `u32`, strings, `bool`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum InputEventLike {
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
    Wheel {
        position: Point,
        delta: Point,
        modifiers: Modifiers,
    },
    KeyDown {
        key: String,
        modifiers: Modifiers,
        repeat: bool,
    },
    KeyUp {
        key: String,
        modifiers: Modifiers,
    },
    TextInput {
        text: String,
    },
}

/// Mirrors `EngineCommand`: unit, newtype and struct variants.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum EngineCommandLike {
    Navigate {
        input: String,
    },
    Reload {
        bypass_cache: bool,
    },
    Stop,
    GoBack,
    GoForward,
    Resize {
        viewport: Size,
        device_pixel_ratio: f32,
    },
    SetZoom(f32),
    ScrollTo(Point),
    Input(InputEventLike),
    SetVisible(bool),
    AnimationFrame,
    Shutdown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SecurityStateLike {
    Internal,
    Local,
    Insecure,
    Secure {
        protocol: String,
        cipher: String,
        certificate_subject: Option<String>,
    },
}

/// Mirrors `Frame` (a shared display list on the wire is the list itself).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FrameLike {
    pub display_list: Box<DisplayList>,
    pub damage: Option<Vec<Rect>>,
    pub epoch: u64,
    pub scroll: Point,
}

/// Mirrors the shapes of `EngineEvent`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum EngineEventLike {
    Frame(FrameLike),
    NavigationStarted {
        url: String,
        browser_initiated: bool,
    },
    Committed {
        url: String,
        security: SecurityStateLike,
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
    HoveredLink(Option<String>),
    ContentSizeChanged(Size),
    ScrolledTo(Point),
    Crashed {
        reason: String,
    },
}

/// Every scalar and container the format has, nested (the codec's own
/// depth limit must stop the recursion).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Tree {
    Unit,
    Leaf(u8),
    Pair(Box<Tree>, Option<Box<Tree>>),
    List(Vec<Tree>),
    Map(BTreeMap<u32, Tree>),
    Text {
        s: String,
        c: char,
    },
    Numbers {
        a: i64,
        b: u64,
        c: f32,
        d: f64,
        e: i16,
        f: bool,
        g: (u16, i8, i32, u32),
    },
    Bytes(Vec<u8>),
}

// ---------------------------------------------------------------------------
// ipc_decode

/// Decodes `payload` as a `T`. Whatever decodes must encode, decode again
/// and encode to the same bytes (the encoding is canonical: the input may
/// have longer integers, and values such as URLs are normalized, so the
/// input itself is not compared), must be about as big as the input said
/// (no allocation out of proportion to the message), and must be exactly
/// one value (a byte less or more is an error).
fn round_trip<T: Serialize + for<'de> Deserialize<'de>>(payload: &[u8]) -> Option<T> {
    let value = from_bytes::<T>(payload).ok()?;
    let name = type_name::<T>();
    let first = match to_bytes(&value) {
        Ok(bytes) => bytes,
        Err(e) => panic!("a decoded {name} does not encode: {e}"),
    };
    // Re-encoding may expand (percent-encoding, punycode: at most about
    // threefold) but never by orders of magnitude.
    assert!(
        first.len() <= payload.len().saturating_mul(8).saturating_add(256),
        "{} bytes decode to a {name} of {} bytes",
        payload.len(),
        first.len()
    );
    let again = match from_bytes::<T>(&first) {
        Ok(value) => value,
        Err(e) => panic!("the encoding of a decoded {name} does not decode: {e}"),
    };
    let second = match to_bytes(&again) {
        Ok(bytes) => bytes,
        Err(e) => panic!("a decoded {name} does not encode again: {e}"),
    };
    assert!(
        first == second,
        "{name}: decode, encode, decode, encode is not stable"
    );
    if let Some((_, shorter)) = payload.split_last() {
        assert!(
            from_bytes::<T>(shorter).is_err(),
            "{name} decodes from a prefix of its own encoding"
        );
    }
    let mut longer = payload.to_vec();
    longer.push(0);
    assert_eq!(
        from_bytes::<T>(&longer).err(),
        Some(CodecError::TrailingBytes(1)),
        "{name} accepts trailing bytes"
    );
    Some(value)
}

/// `ipc_decode`: the first byte picks the type, the rest is the message:
/// 0 `Request`, 1 `ResponseHead`, 2 `FetchEvent`, 3 `EngineCommand`-like,
/// 4 `EngineEvent`-like (with a frame), 5 `DisplayList`, 6
/// `FontAnnouncement`, 7 `Vec<FontAnnouncement>`, 8 `ImageData`, 9 a
/// nesting stress type with every scalar.
pub fn decode(data: &[u8]) {
    let Some((&which, payload)) = data.split_first() else {
        return;
    };
    match which % 10 {
        0 => {
            round_trip::<Request>(payload);
        }
        1 => {
            round_trip::<ResponseHead>(payload);
        }
        2 => {
            round_trip::<FetchEvent>(payload);
        }
        3 => {
            round_trip::<EngineCommandLike>(payload);
        }
        4 => {
            round_trip::<EngineEventLike>(payload);
        }
        5 => {
            if let Some(list) = round_trip::<DisplayList>(payload) {
                // What the receiver does first; total on any list.
                let _ = list.validate_untrusted();
            }
        }
        6 => {
            round_trip::<FontAnnouncement>(payload);
        }
        7 => {
            round_trip::<Vec<FontAnnouncement>>(payload);
        }
        8 => {
            if let Some(image) = round_trip::<ImageData>(payload) {
                assert!(
                    image.width > 0
                        && image.height > 0
                        && image.rgba.len() as u64
                            == u64::from(image.width) * u64::from(image.height) * 4,
                    "a decoded image does not fill its size"
                );
            }
        }
        _ => {
            round_trip::<Tree>(payload);
        }
    }
}

// ---------------------------------------------------------------------------
// ipc_framing

/// A stream that hands out its bytes in the chunk sizes of a schedule,
/// interleaves `Interrupted` errors, and may fail after `fail_at` bytes
/// (`ConnectionReset`) instead of ending. It never returns `Ok(0)` before
/// its end, because that means end of stream.
struct Chunked<'a> {
    data: &'a [u8],
    sizes: Vec<usize>,
    next: usize,
    interrupt: bool,
    tick: u32,
    /// Bytes handed out so far.
    delivered: usize,
    /// When `Some`, the stream fails (instead of ending) once drained.
    fails: bool,
}

impl Read for Chunked<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.interrupt {
            self.tick = self.tick.wrapping_add(1);
            if self.tick.is_multiple_of(3) {
                return Err(ErrorKind::Interrupted.into());
            }
        }
        if buf.is_empty() {
            return Ok(0);
        }
        if self.data.is_empty() {
            return if self.fails {
                Err(ErrorKind::ConnectionReset.into())
            } else {
                Ok(0)
            };
        }
        let size = if self.sizes.is_empty() {
            usize::MAX
        } else {
            let size = self.sizes.get(self.next % self.sizes.len()).copied();
            self.next += 1;
            size.unwrap_or(1)
        };
        let n = size.min(buf.len()).min(self.data.len());
        let (head, rest) = self.data.split_at(n);
        if let Some(out) = buf.get_mut(..n) {
            out.copy_from_slice(head);
        }
        self.data = rest;
        self.delivered += n;
        Ok(n)
    }
}

/// What reading a whole stream gives: the messages, then how it ended.
#[derive(Debug, PartialEq)]
enum Ending {
    /// Clean end between two messages.
    End,
    Error(ErrorKind),
}

/// The framing, parsed again by hand: a `u32` length, then that many bytes.
/// `fails`: running out of bytes is a `ConnectionReset`, not an end.
fn reference(stream: &[u8], fails: bool) -> (Vec<Vec<u8>>, Ending) {
    let ran_out = if fails {
        ErrorKind::ConnectionReset
    } else {
        ErrorKind::UnexpectedEof
    };
    let mut messages = Vec::new();
    let mut rest = stream;
    loop {
        if rest.is_empty() {
            let ending = if fails {
                Ending::Error(ErrorKind::ConnectionReset)
            } else {
                Ending::End
            };
            return (messages, ending);
        }
        let Some((header, after)) = rest.split_first_chunk::<4>() else {
            return (messages, Ending::Error(ran_out));
        };
        let len = u32::from_le_bytes(*header) as usize;
        if len > MAX_MESSAGE_BYTES {
            return (messages, Ending::Error(ErrorKind::InvalidData));
        }
        let Some((body, after)) = after.split_at_checked(len) else {
            return (messages, Ending::Error(ran_out));
        };
        messages.push(body.to_vec());
        rest = after;
    }
}

/// Reads `stream` to its end with `read_message`; checks that the buffer
/// stays in proportion to the bytes that arrived (never the announced
/// length).
fn read_all(mut stream: Chunked<'_>) -> (Vec<Vec<u8>>, Ending) {
    let mut messages = Vec::new();
    let mut buffer = Vec::new();
    loop {
        let result = read_message(&mut stream, &mut buffer);
        assert!(
            buffer.capacity() <= stream.delivered.saturating_mul(4) + 64 * 1024,
            "a buffer of {} bytes after {} bytes arrived",
            buffer.capacity(),
            stream.delivered
        );
        match result {
            Ok(true) => messages.push(buffer.clone()),
            Ok(false) => return (messages, Ending::End),
            Err(e) => return (messages, Ending::Error(e.kind())),
        }
        assert!(
            messages.len() <= stream.delivered / 4 + 1,
            "more messages than headers"
        );
    }
}

/// `ipc_framing`: byte 0 flags (bit 0 `Interrupted` errors between reads,
/// bit 1 a stream that fails instead of ending, bit 2 chunks 64 times
/// larger, bit 3 check the handshake first), byte 1 the number of chunk
/// sizes (0 to 15), then the sizes (each plus one), then the stream.
///
/// Whatever the chunking, `read_message` must return the messages and the
/// ending that a hand-written parser finds, never panic, and keep its
/// buffer in proportion to the bytes that arrived. Messages written with
/// `write_message` must read back.
pub fn framing(data: &[u8]) {
    let mut r = ByteReader::new(data);
    let flags = r.u8();
    let count = usize::from(r.u8() & 15);
    let scale = if flags & 4 != 0 { 64 } else { 1 };
    let sizes: Vec<usize> = (0..count)
        .map(|_| (usize::from(r.u8()) + 1) * scale)
        .collect();
    let stream = r.rest();
    let make = |bytes| Chunked {
        data: bytes,
        sizes: sizes.clone(),
        next: 0,
        interrupt: flags & 1 != 0,
        tick: 0,
        delivered: 0,
        fails: flags & 2 != 0,
    };

    if flags & 8 != 0 {
        // Must not panic; the result depends on whether the stream starts
        // with the handshake, which the next block checks for the one that
        // does.
        let _ = expect_handshake(&mut make(stream));
    }
    let want = reference(stream, flags & 2 != 0);
    let got = read_all(make(stream));
    assert_eq!(got, want, "read_message disagrees with the reference");

    // Written messages come back whatever the chunking: the stream's own
    // bytes cut into up to three payloads.
    let cut = stream.len() / 3;
    let payloads = [
        stream.get(..cut).unwrap_or_default(),
        stream.get(cut..2 * cut).unwrap_or_default(),
        stream.get(2 * cut..).unwrap_or_default(),
    ];
    let mut written = Vec::new();
    if write_handshake(&mut written).is_err() {
        panic!("writing to a Vec failed");
    }
    for payload in payloads {
        if let Err(e) = write_message(&mut written, payload) {
            panic!("a {} byte message was refused: {e}", payload.len());
        }
    }
    let mut reader = Chunked {
        fails: false,
        ..make(&written)
    };
    if let Err(e) = expect_handshake(&mut reader) {
        panic!("a written handshake was refused: {e}");
    }
    let mut buffer = Vec::new();
    for payload in payloads {
        match read_message(&mut reader, &mut buffer) {
            Ok(true) => assert_eq!(buffer, payload, "a written message came back changed"),
            other => panic!("a written message was not read back: {other:?}"),
        }
    }
    assert!(
        matches!(read_message(&mut reader, &mut buffer), Ok(false)),
        "the end of the written stream was not seen"
    );
}

// ---------------------------------------------------------------------------
// ipc_display_list

/// Most items of a list that is composited (the compositors have their own
/// harness for big ones).
const MAX_COMPOSITED_ITEMS: usize = 256;

/// The text of every `<style>` element.
fn style_text(doc: &Document) -> String {
    let mut css = String::new();
    for n in doc.descendants(doc.root()) {
        if doc.is_html_element(n, &atoms::STYLE) {
            css.push_str(&doc.text_content(n));
        }
    }
    css
}

/// The display list of `html` at `viewport` (Ahem as the only font), as the
/// engine builds it. Used for seeds and timing.
pub fn page_display_list(html: &str, viewport: Size) -> DisplayList {
    let mut doc = parse_document(html, &ParseOptions { scripting: false });
    let sheet = Arc::new(Stylesheet::parse(
        &style_text(&doc),
        None,
        Origin::Author,
        false,
    ));
    let mut stylist = Stylist::new(Device {
        viewport,
        ..Device::default()
    });
    stylist.set_author_sheets(vec![sheet]);
    let mut styles = StyleMap::new();
    stylist.restyle(&mut doc, &mut styles, &AhemFont);
    let images = ImageResources::default();
    let mut tree = LayoutTree::new();
    tree.layout(
        &mut doc,
        &LayoutContext {
            styles: &styles,
            text: &AhemFont,
            images: &images,
            viewport,
        },
    );
    let decoded = BTreeMap::new();
    let offsets = HashMap::new();
    build_display_list(&PaintContext {
        doc: &doc,
        styles: &styles,
        layout: &tree,
        images: &decoded,
        resources: &images,
        scroll_offsets: &offsets,
        visible: Rect::new(0.0, 0.0, viewport.width, viewport.height),
    })
}

/// What the browser does before it looks at a frame's image table: every
/// key an `Image` item names gets a pixel (the frame decoder fills the real
/// table).
fn fill_image_table(list: &mut DisplayList) {
    for item in &list.items {
        if let DisplayItem::Image { image, .. } = item
            && let Some(pixel) = ImageData::new(1, 1, vec![0x40; 4])
        {
            list.images.entry(*image).or_insert_with(|| Arc::new(pixel));
        }
    }
}

/// The pops that close every push of `items` still open (and the ones the
/// list has too many of are not among them).
fn closers(items: &[DisplayItem]) -> Vec<DisplayItem> {
    let mut open = Vec::new();
    for item in items {
        match item {
            DisplayItem::PushClip { .. }
            | DisplayItem::PushClipPath(_)
            | DisplayItem::PushTextClip { .. } => open.push(DisplayItem::PopClip),
            DisplayItem::PushStackingContext(_) => open.push(DisplayItem::PopStackingContext),
            DisplayItem::PushScrollFrame { .. } => open.push(DisplayItem::PopScrollFrame),
            DisplayItem::PushStickyFrame(_) => open.push(DisplayItem::PopStickyFrame),
            DisplayItem::PopClip
            | DisplayItem::PopStackingContext
            | DisplayItem::PopScrollFrame
            | DisplayItem::PopStickyFrame => {
                open.pop();
            }
            _ => {}
        }
    }
    open.reverse();
    open
}

/// The generator's list reduced to what `validate_untrusted` accepts: every
/// item that would make the list invalid (unbalanced pops, non-finite
/// numbers) is left out, and the open pushes are closed. Most generated
/// lists are invalid as they are, so without this the compositing half of
/// [`display_list`] would hardly run in structured mode.
fn sanitized(generated: &DisplayList) -> DisplayList {
    let mut list = DisplayList::new(
        Size::new(
            if generated.canvas_size.width.is_finite() {
                generated.canvas_size.width
            } else {
                128.0
            },
            if generated.canvas_size.height.is_finite() {
                generated.canvas_size.height
            } else {
                128.0
            },
        ),
        Color::WHITE,
    );
    list.images = generated.images.clone();
    for item in &generated.items {
        list.items.push(item.clone());
        let mut closed = list.clone();
        closed.items.extend(closers(&list.items));
        fill_image_table(&mut closed);
        if closed.validate_untrusted().is_err() {
            list.items.pop();
        }
    }
    let closing = closers(&list.items);
    list.items.extend(closing);
    list
}

/// `ipc_display_list`: byte 0 flags (bit 0: the rest is a seed for the
/// compositor harness's generator and its list, encoded, is what gets
/// decoded; bit 7 with it: the list is first reduced to a valid one; bits 1 and 2 the font mapping: 0 everything to Ahem, 1 odd ids
/// dropped, 2 all dropped, 3 id 0 dropped), bytes 1 and 2 the capabilities
/// of the compositing backend, bits 3 and 4 the device scale and bits 5 and
/// 6 the viewport size (raw mode); then the encoded list (or the generator's input).
///
/// The list decodes, re-encodes to a stable encoding, and goes through the
/// receiver's steps: the image table is filled, `validate_untrusted` runs,
/// `retain_map_fonts` maps fonts (a list that was valid stays valid; only
/// the mapped font ids remain), and a valid list of at most 256 items is
/// rendered and composited with every check of `compositor_display_list`.
pub fn display_list(data: &[u8]) {
    let mut r = ByteReader::new(data);
    let flags = r.u8();
    let caps = capabilities(r.u16());
    let rest = r.rest();

    let generated;
    let (bytes, scene_params, scene_header): (Vec<u8>, _, _) = if flags & 1 != 0 {
        let mut scene = generate(rest);
        if flags & 0x80 != 0 {
            scene.list = sanitized(&scene.list);
        }
        generated = scene;
        let bytes = match to_bytes(&generated.list) {
            Ok(bytes) => bytes,
            Err(e) => panic!("a generated display list does not encode: {e}"),
        };
        (bytes, Some(&generated.params), generated.header)
    } else {
        (rest.to_vec(), None, 0)
    };

    let Some(mut list) = round_trip::<DisplayList>(&bytes) else {
        return;
    };
    fill_image_table(&mut list);
    let valid = list.validate_untrusted().is_ok();

    let mut mapped_to_ahem = true;
    let mode = (flags >> 1) & 3;
    list.retain_map_fonts(|font: FontId| match mode {
        0 => Some(AHEM_FONT_ID),
        1 => font.0.is_multiple_of(2).then_some(AHEM_FONT_ID),
        2 => None,
        _ => (font.0 != 0).then_some(AHEM_FONT_ID),
    });
    list.for_each_font(|font| mapped_to_ahem &= font == AHEM_FONT_ID);
    assert!(mapped_to_ahem, "a font id survived the mapping");
    if mode == 2 {
        assert!(
            !list.items.iter().any(|i| matches!(i, DisplayItem::Text(_))),
            "a text run survived a mapping that drops every font"
        );
    }
    let still_valid = list.validate_untrusted();
    assert!(
        !valid || still_valid.is_ok(),
        "mapping fonts made a valid list invalid: {still_valid:?}"
    );
    if still_valid.is_err() || list.items.len() > MAX_COMPOSITED_ITEMS {
        return;
    }

    let params = match scene_params {
        Some(params) => *params,
        None => {
            let edge = |bits: u8| f32::from(32 + 32 * (bits & 3));
            FrameParams {
                viewport: Rect::new(0.0, 0.0, edge(flags >> 5), edge(flags >> 5 ^ 1)),
                scale: [1.0, 2.0, 0.5, 1.5][usize::from((flags >> 3) & 3)],
                clear_color: Color::WHITE,
            }
        }
    };
    let scroll = HashMap::new();
    composite_checks(scene_header, list, &params, caps, &scroll);
}
