//! `TextEncoder` and `TextDecoder` (Encoding Standard §8).
//!
//! `TextEncoder.prototype.encodeInto` is left undefined: the realm
//! contract can copy bytes out of a caller's buffer and allocate new ones
//! but cannot write into an existing `Uint8Array`.

use std::cell::RefCell;
use std::rc::Rc;

use encoding_rs::{DecoderResult, Encoding};
use ferrite_script::{
    AttributeDef, CallArgs, ErrorKind, InterfaceDef, MethodDef, Realm, Throw, Value,
};

use super::body::prototype_from;
use super::webidl::{boolean, dictionary_member, dom_string, this_data};

/// `encoding` of every `TextEncoder`.
const UTF8_NAME: &str = "utf-8";

/// A `TextEncoder`: no state.
struct EncoderData;

fn construct_encoder(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let proto = prototype_from(realm, args, "TextEncoder")?;
    let data = Rc::new(EncoderData);
    Ok(match proto {
        Some(proto) => realm.new_platform_object_with_proto(&proto, data),
        None => realm.new_platform_object("TextEncoder", data)?,
    }
    .into())
}

fn encoder_encoding(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_data::<EncoderData>(realm, args)?;
    Ok(UTF8_NAME.into())
}

/// `encode(input = "")` (Encoding Standard §8.2): the UTF-8 bytes of the
/// string (lone surrogates are already U+FFFD).
fn encoder_encode(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    this_data::<EncoderData>(realm, args)?;
    let input = match args.arg(0) {
        Value::Undefined => String::new(),
        v => dom_string(realm, v)?,
    };
    Ok(realm.new_uint8_array(input.into_bytes())?.into())
}

const ENCODER: InterfaceDef = InterfaceDef {
    name: "TextEncoder",
    parent: None,
    constructor: Some(construct_encoder),
    constructor_length: 0,
    methods: &[MethodDef {
        name: "encode",
        length: 0,
        f: encoder_encode,
    }],
    attributes: &[AttributeDef {
        name: "encoding",
        get: encoder_encoding,
        set: None,
    }],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// A `TextDecoder` (Encoding Standard §8.1): its encoding, flags and the
/// decoder that carries partial sequences between `stream` calls.
struct DecoderData {
    encoding: &'static Encoding,
    fatal: bool,
    ignore_bom: bool,
    decoder: RefCell<encoding_rs::Decoder>,
}

/// A fresh decoder: "BOM seen" is false, so a BOM of the encoding at the
/// start is dropped unless `ignoreBOM` is set. Neither variant switches
/// encodings on a BOM, as the standard `new_decoder` would.
fn new_decoder(encoding: &'static Encoding, ignore_bom: bool) -> encoding_rs::Decoder {
    if ignore_bom {
        encoding.new_decoder_without_bom_handling()
    } else {
        encoding.new_decoder_with_bom_removal()
    }
}

/// `new TextDecoder(label = "utf-8", options = {})`: RangeError for a
/// label that names no encoding or the "replacement" encoding.
fn construct_decoder(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let label = match args.arg(0) {
        Value::Undefined => "utf-8".to_string(),
        v => dom_string(realm, v)?,
    };
    let fatal = boolean(&dictionary_member(realm, args.arg(1), "fatal")?);
    let ignore_bom = boolean(&dictionary_member(realm, args.arg(1), "ignoreBOM")?);
    let encoding = Encoding::for_label(label.as_bytes())
        .filter(|&encoding| encoding != encoding_rs::REPLACEMENT);
    let Some(encoding) = encoding else {
        let message = format!(
            "Failed to construct 'TextDecoder': The encoding label provided ('{label}') is invalid."
        );
        return Err(realm.new_error(ErrorKind::RangeError, &message));
    };
    let data = DecoderData {
        encoding,
        fatal,
        ignore_bom,
        decoder: RefCell::new(new_decoder(encoding, ignore_bom)),
    };
    let data = Rc::new(data);
    let proto = prototype_from(realm, args, "TextDecoder")?;
    Ok(match proto {
        Some(proto) => realm.new_platform_object_with_proto(&proto, data),
        None => realm.new_platform_object("TextDecoder", data)?,
    }
    .into())
}

fn decoder_encoding(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<DecoderData>(realm, args)?;
    Ok(data.encoding.name().to_ascii_lowercase().into())
}

fn decoder_fatal(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_data::<DecoderData>(realm, args)?.fatal.into())
}

fn decoder_ignore_bom(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    Ok(this_data::<DecoderData>(realm, args)?.ignore_bom.into())
}

/// Why decoding failed.
enum DecodeError {
    /// `fatal` and the input was malformed.
    Malformed,
    /// The output would not fit in memory.
    TooLarge,
}

/// Encoding Standard §8.1 "decode" with the stream's decoder: `last` when
/// the stream ends. The decoder is left in its partial state for a
/// following call unless `last`, or on an error.
fn decode_chunk(
    data: &DecoderData,
    decoder: &mut encoding_rs::Decoder,
    input: &[u8],
    last: bool,
) -> Result<String, DecodeError> {
    let capacity = if data.fatal {
        decoder.max_utf8_buffer_length_without_replacement(input.len())
    } else {
        decoder.max_utf8_buffer_length(input.len())
    }
    .ok_or(DecodeError::TooLarge)?;
    let mut output = String::new();
    output
        .try_reserve(capacity)
        .map_err(|_| DecodeError::TooLarge)?;
    if data.fatal {
        let (result, _) = decoder.decode_to_string_without_replacement(input, &mut output, last);
        match result {
            DecoderResult::InputEmpty => {}
            DecoderResult::Malformed(..) => return Err(DecodeError::Malformed),
            // The buffer was sized for the whole input.
            DecoderResult::OutputFull => return Err(DecodeError::TooLarge),
        }
    } else {
        let (_, _, _) = decoder.decode_to_string(input, &mut output, last);
    }
    Ok(output)
}

/// `decode(input, options)` (Encoding Standard §8.1): TypeError for
/// malformed input when `fatal`, and for an `input` that is not a buffer
/// source.
fn decoder_decode(realm: &mut dyn Realm, args: &CallArgs<'_>) -> Result<Value, Throw> {
    let data = this_data::<DecoderData>(realm, args)?;
    let input = match args.arg(0) {
        Value::Undefined => Vec::new(),
        v => realm.buffer_source_bytes(v).ok_or_else(|| {
            realm.new_error(
                ErrorKind::TypeError,
                "Failed to execute 'decode' on 'TextDecoder': \
                 The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.",
            )
        })?,
    };
    let stream = boolean(&dictionary_member(realm, args.arg(1), "stream")?);
    let result = {
        let mut decoder = data.decoder.borrow_mut();
        let result = decode_chunk(&data, &mut decoder, &input, !stream);
        // The end of a stream, or an error, starts the next decode afresh.
        if !stream || result.is_err() {
            *decoder = new_decoder(data.encoding, data.ignore_bom);
        }
        result
    };
    match result {
        Ok(text) => Ok(text.into()),
        Err(DecodeError::Malformed) => Err(realm.new_error(
            ErrorKind::TypeError,
            "Failed to execute 'decode' on 'TextDecoder': The encoded data was not valid.",
        )),
        Err(DecodeError::TooLarge) => Err(realm.new_error(
            ErrorKind::RangeError,
            "Failed to execute 'decode' on 'TextDecoder': The input is too large.",
        )),
    }
}

const DECODER: InterfaceDef = InterfaceDef {
    name: "TextDecoder",
    parent: None,
    constructor: Some(construct_decoder),
    constructor_length: 0,
    methods: &[MethodDef {
        name: "decode",
        length: 0,
        f: decoder_decode,
    }],
    attributes: &[
        AttributeDef {
            name: "encoding",
            get: decoder_encoding,
            set: None,
        },
        AttributeDef {
            name: "fatal",
            get: decoder_fatal,
            set: None,
        },
        AttributeDef {
            name: "ignoreBOM",
            get: decoder_ignore_bom,
            set: None,
        },
    ],
    constants: &[],
    static_methods: &[],
    global: true,
};

/// Define `TextEncoder` and `TextDecoder`.
pub(super) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    realm.define_interface(&ENCODER)?;
    realm.define_interface(&DECODER)
}
