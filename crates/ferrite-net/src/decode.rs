//! Streaming `Content-Encoding` decoding (RFC 9110 §8.4.1): gzip (RFC
//! 1952, including multi-member streams), deflate (RFC 1950 zlib, with a
//! fallback to raw RFC 1951 deflate as sent by some servers), brotli (RFC
//! 7932), and stacked codings such as `gzip, br`.
//!
//! Output is produced in bounded chunks through a callback so that a
//! compression bomb is caught by the caller's body-size limit instead of
//! exhausting memory. Like mainstream browsers, truncated streams are
//! accepted (their decoded prefix is delivered) and gzip CRCs are not
//! verified; corrupt data is an error.

use std::panic::{AssertUnwindSafe, catch_unwind};

use brotli::enc::StandardAlloc;
use brotli::{BrotliDecompressStream, BrotliResult, BrotliState};
use flate2::{Decompress, FlushDecompress, Status};
use http::HeaderMap;

use crate::error::NetError;
use crate::util::combined_header;

/// Size of each decoded output chunk.
const CHUNK: usize = 32 * 1024;
/// More stacked codings than this is treated as hostile.
const MAX_CODINGS: usize = 8;
/// Upper bound on buffered gzip header bytes (extra field, name, comment).
const MAX_GZIP_HEADER: usize = 128 * 1024;

/// The output callback: receives decoded bytes, may fail (size limits).
pub(crate) type Sink<'a> = dyn FnMut(&[u8]) -> Result<(), NetError> + 'a;

/// Runs `body` with `out` called for every produced chunk of `buf`.
fn emit(buf: &[u8], produced: usize, out: &mut Sink<'_>) -> Result<(), NetError> {
    match buf.get(..produced) {
        Some(chunk) if !chunk.is_empty() => out(chunk),
        _ => Ok(()),
    }
}

/// Inflates `input` with `inflater`, emitting output. Sets `*done` at the
/// end of the deflate stream and returns how many input bytes were
/// consumed (fewer than `input.len()` only when the stream ended).
fn inflate(
    inflater: &mut Decompress,
    mut input: &[u8],
    buf: &mut [u8],
    done: &mut bool,
    out: &mut Sink<'_>,
) -> Result<usize, NetError> {
    let total = input.len();
    loop {
        if *done {
            break;
        }
        let before_in = inflater.total_in();
        let before_out = inflater.total_out();
        let status = inflater
            .decompress(input, buf, FlushDecompress::None)
            .map_err(|e| NetError::Decoding(format!("invalid deflate data: {e}")))?;
        let consumed = usize::try_from(inflater.total_in() - before_in).unwrap_or(input.len());
        let produced = usize::try_from(inflater.total_out() - before_out).unwrap_or(0);
        input = input.get(consumed..).unwrap_or(&[]);
        emit(buf, produced, out)?;
        if status == Status::StreamEnd {
            *done = true;
            break;
        }
        // Continue while there is input left or the output buffer filled
        // up (more output may be pending).
        if (input.is_empty() && produced < buf.len()) || (consumed == 0 && produced == 0) {
            break;
        }
    }
    Ok(total - input.len())
}

/// `deflate`: zlib-wrapped, or raw deflate when the first two bytes are not
/// a valid zlib header.
struct DeflateStage {
    inflater: Option<Decompress>,
    pending: Vec<u8>,
    done: bool,
}

fn looks_like_zlib(cmf: u8, flg: u8) -> bool {
    cmf & 0x0F == 8 && cmf >> 4 <= 7 && (u16::from(cmf) << 8 | u16::from(flg)) % 31 == 0
}

impl DeflateStage {
    fn new() -> Self {
        Self {
            inflater: None,
            pending: Vec::new(),
            done: false,
        }
    }

    fn feed(&mut self, input: &[u8], buf: &mut [u8], out: &mut Sink<'_>) -> Result<(), NetError> {
        if self.done {
            return Ok(());
        }
        let data: Vec<u8>;
        let input = if self.inflater.is_none() {
            self.pending.extend_from_slice(input);
            if self.pending.len() < 2 {
                return Ok(());
            }
            let zlib = match (self.pending.first(), self.pending.get(1)) {
                (Some(&cmf), Some(&flg)) => looks_like_zlib(cmf, flg),
                _ => false,
            };
            self.inflater = Some(Decompress::new(zlib));
            data = std::mem::take(&mut self.pending);
            data.as_slice()
        } else {
            input
        };
        if let Some(inflater) = &mut self.inflater {
            let consumed = inflate(inflater, input, buf, &mut self.done, out)?;
            if consumed < input.len() {
                tracing::debug!(
                    "ignoring {} bytes after deflate stream",
                    input.len() - consumed
                );
            }
        }
        Ok(())
    }

    /// Whether the deflate stream ended (or there was no input at all).
    fn is_complete(&self) -> bool {
        self.done || (self.inflater.is_none() && self.pending.is_empty())
    }

    fn finish(&mut self, buf: &mut [u8], out: &mut Sink<'_>) -> Result<(), NetError> {
        if self.inflater.is_none() && !self.pending.is_empty() {
            // A single byte cannot be a zlib header; try raw deflate.
            let mut inflater = Decompress::new(false);
            let pending = std::mem::take(&mut self.pending);
            inflate(&mut inflater, &pending, buf, &mut self.done, out)?;
        }
        if !self.done && self.inflater.is_some() {
            tracing::debug!("deflate stream truncated; delivering decoded prefix");
        }
        Ok(())
    }
}

enum GzipState {
    Header,
    Body(Box<Decompress>),
    Trailer,
    /// After a member: another member may start, otherwise trailing data is
    /// ignored.
    BetweenMembers,
    Garbage,
}

/// `gzip` / `x-gzip`, possibly multi-member.
struct GzipStage {
    state: GzipState,
    buffer: Vec<u8>,
    members: usize,
}

/// Parses a gzip member header (RFC 1952 §2.3.1). `Ok(Some(len))` when
/// complete, `Ok(None)` when more bytes are needed.
fn parse_gzip_header(buf: &[u8]) -> Result<Option<usize>, NetError> {
    let invalid = || NetError::Decoding("invalid gzip header".into());
    if let Some(&id1) = buf.first()
        && id1 != 0x1f
    {
        return Err(invalid());
    }
    if let Some(&id2) = buf.get(1)
        && id2 != 0x8b
    {
        return Err(invalid());
    }
    if let Some(&cm) = buf.get(2)
        && cm != 8
    {
        return Err(NetError::Decoding(
            "unsupported gzip compression method".into(),
        ));
    }
    let Some(&flags) = buf.get(3) else {
        return Ok(None);
    };
    let mut pos = 10usize;
    if buf.len() < pos {
        return Ok(None);
    }
    if flags & 0x04 != 0 {
        // FEXTRA: XLEN little-endian, then XLEN bytes.
        let (Some(&lo), Some(&hi)) = (buf.get(pos), buf.get(pos + 1)) else {
            return Ok(None);
        };
        pos += 2 + usize::from(u16::from_le_bytes([lo, hi]));
    }
    for flag in [0x08u8, 0x10] {
        // FNAME, FCOMMENT: zero-terminated.
        if flags & flag != 0 {
            let Some(rest) = buf.get(pos..) else {
                return Ok(None);
            };
            match rest.iter().position(|&b| b == 0) {
                Some(nul) => pos += nul + 1,
                None => return Ok(None),
            }
        }
    }
    if flags & 0x02 != 0 {
        // FHCRC.
        pos += 2;
    }
    if buf.len() < pos {
        return Ok(None);
    }
    Ok(Some(pos))
}

impl GzipStage {
    fn new() -> Self {
        Self {
            state: GzipState::Header,
            buffer: Vec::new(),
            members: 0,
        }
    }

    fn feed(&mut self, input: &[u8], buf: &mut [u8], out: &mut Sink<'_>) -> Result<(), NetError> {
        if matches!(self.state, GzipState::Garbage) {
            return Ok(());
        }
        // All unconsumed bytes live in `buffer`; `offset` marks how far the
        // state machine got. Consumed bytes are dropped afterwards.
        self.buffer.extend_from_slice(input);
        let mut offset = 0usize;
        let result = self.process(&mut offset, buf, out);
        let consumed = offset.min(self.buffer.len());
        self.buffer.drain(..consumed);
        result
    }

    fn process(
        &mut self,
        offset: &mut usize,
        buf: &mut [u8],
        out: &mut Sink<'_>,
    ) -> Result<(), NetError> {
        loop {
            let data = self.buffer.get(*offset..).unwrap_or(&[]);
            match &mut self.state {
                GzipState::Garbage => {
                    *offset = self.buffer.len();
                    return Ok(());
                }
                GzipState::Header | GzipState::BetweenMembers => {
                    if data.is_empty() {
                        return Ok(());
                    }
                    let between = matches!(self.state, GzipState::BetweenMembers);
                    match parse_gzip_header(data) {
                        Ok(Some(len)) => {
                            *offset += len;
                            self.state = GzipState::Body(Box::new(Decompress::new(false)));
                            self.members += 1;
                        }
                        Ok(None) => {
                            if data.len() > MAX_GZIP_HEADER {
                                return Err(NetError::Decoding("gzip header too large".into()));
                            }
                            return Ok(());
                        }
                        Err(e) => {
                            if between {
                                tracing::debug!("ignoring trailing data after gzip member");
                                self.state = GzipState::Garbage;
                                continue;
                            }
                            return Err(e);
                        }
                    }
                }
                GzipState::Body(inflater) => {
                    let mut done = false;
                    let consumed = inflate(inflater, data, buf, &mut done, out)?;
                    *offset += consumed;
                    if !done {
                        return Ok(());
                    }
                    self.state = GzipState::Trailer;
                }
                GzipState::Trailer => {
                    // CRC32 and ISIZE (8 bytes); not verified (browsers
                    // accept mismatches).
                    if data.len() < 8 {
                        return Ok(());
                    }
                    *offset += 8;
                    self.state = GzipState::BetweenMembers;
                }
            }
        }
    }

    /// Whether every member that started also ended (or there was no input
    /// at all).
    fn is_complete(&self) -> bool {
        match self.state {
            GzipState::BetweenMembers | GzipState::Garbage => true,
            GzipState::Header => self.members == 0 && self.buffer.is_empty(),
            GzipState::Body(_) | GzipState::Trailer => false,
        }
    }

    fn finish(&mut self) -> Result<(), NetError> {
        match &self.state {
            GzipState::Header if !self.buffer.is_empty() && self.members == 0 => {
                // A partial header is either a truncated stream or not gzip.
                parse_gzip_header(&self.buffer).map(|_| ())
            }
            GzipState::Body(_) | GzipState::Trailer => {
                tracing::debug!("gzip stream truncated; delivering decoded prefix");
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

/// `br`.
struct BrotliStage {
    state: BrotliState<StandardAlloc, StandardAlloc, StandardAlloc>,
    done: bool,
    started: bool,
}

impl BrotliStage {
    fn new() -> Self {
        Self {
            state: BrotliState::new(
                StandardAlloc::default(),
                StandardAlloc::default(),
                StandardAlloc::default(),
            ),
            done: false,
            started: false,
        }
    }

    fn feed(&mut self, input: &[u8], buf: &mut [u8], out: &mut Sink<'_>) -> Result<(), NetError> {
        if self.done || input.is_empty() {
            return Ok(());
        }
        self.started = true;
        let mut available_in = input.len();
        let mut input_offset = 0usize;
        let mut total_out = 0usize;
        loop {
            let mut available_out = buf.len();
            let mut output_offset = 0usize;
            let result = BrotliDecompressStream(
                &mut available_in,
                &mut input_offset,
                input,
                &mut available_out,
                &mut output_offset,
                buf,
                &mut total_out,
                &mut self.state,
            );
            emit(buf, output_offset, out)?;
            match result {
                BrotliResult::NeedsMoreOutput => continue,
                BrotliResult::NeedsMoreInput => return Ok(()),
                BrotliResult::ResultSuccess => {
                    self.done = true;
                    if available_in > 0 {
                        tracing::debug!("ignoring {available_in} bytes after brotli stream");
                    }
                    return Ok(());
                }
                BrotliResult::ResultFailure => {
                    return Err(NetError::Decoding("invalid brotli data".into()));
                }
            }
        }
    }

    /// Whether the brotli stream ended (or there was no input at all).
    fn is_complete(&self) -> bool {
        self.done || !self.started
    }

    fn finish(&mut self) -> Result<(), NetError> {
        if self.started && !self.done {
            tracing::debug!("brotli stream truncated; delivering decoded prefix");
        }
        Ok(())
    }
}

enum Stage {
    Gzip(GzipStage),
    Deflate(DeflateStage),
    Brotli(Box<BrotliStage>),
}

impl Stage {
    fn feed(&mut self, input: &[u8], buf: &mut [u8], out: &mut Sink<'_>) -> Result<(), NetError> {
        match self {
            Self::Gzip(s) => s.feed(input, buf, out),
            Self::Deflate(s) => s.feed(input, buf, out),
            Self::Brotli(s) => s.feed(input, buf, out),
        }
    }

    fn finish(&mut self, buf: &mut [u8], out: &mut Sink<'_>) -> Result<(), NetError> {
        match self {
            Self::Gzip(s) => s.finish(),
            Self::Deflate(s) => s.finish(buf, out),
            Self::Brotli(s) => s.finish(),
        }
    }

    fn is_complete(&self) -> bool {
        match self {
            Self::Gzip(s) => s.is_complete(),
            Self::Deflate(s) => s.is_complete(),
            Self::Brotli(s) => s.is_complete(),
        }
    }
}

/// One output buffer per stage so that a stage's output can be fed into the
/// next stage while the stage keeps its own buffer borrowed.
struct StageSlot {
    stage: Stage,
    buf: Vec<u8>,
}

fn feed_chain(slots: &mut [StageSlot], input: &[u8], out: &mut Sink<'_>) -> Result<(), NetError> {
    match slots.split_first_mut() {
        None => out(input),
        Some((first, rest)) => {
            let StageSlot { stage, buf } = first;
            stage.feed(input, buf, &mut |chunk: &[u8]| feed_chain(rest, chunk, out))
        }
    }
}

fn finish_chain(slots: &mut [StageSlot], out: &mut Sink<'_>) -> Result<(), NetError> {
    match slots.split_first_mut() {
        None => Ok(()),
        Some((first, rest)) => {
            let StageSlot { stage, buf } = first;
            stage.finish(buf, &mut |chunk: &[u8]| feed_chain(rest, chunk, out))?;
            finish_chain(rest, out)
        }
    }
}

/// A streaming decoder for a response's content codings.
pub(crate) struct ContentDecoder {
    /// Stages in decoding order (the reverse of the header's order).
    slots: Vec<StageSlot>,
    failed: bool,
}

impl ContentDecoder {
    /// Builds a decoder for the response's `Content-Encoding`. Returns
    /// `Ok(None)` when no decoding is needed: no header, only `identity`,
    /// or an unknown coding (passed through untouched, as browsers do).
    pub(crate) fn from_headers(headers: &HeaderMap) -> Result<Option<Self>, NetError> {
        let Some(value) = combined_header(headers, "content-encoding") else {
            return Ok(None);
        };
        let mut stages = Vec::new();
        for coding in value.split(',') {
            let coding = coding.trim().to_ascii_lowercase();
            let stage = match coding.as_str() {
                "" | "identity" => continue,
                "gzip" | "x-gzip" => Stage::Gzip(GzipStage::new()),
                "deflate" => Stage::Deflate(DeflateStage::new()),
                "br" => Stage::Brotli(Box::new(BrotliStage::new())),
                other => {
                    tracing::debug!("unknown content coding {other:?}; passing body through");
                    return Ok(None);
                }
            };
            stages.push(stage);
        }
        if stages.is_empty() {
            return Ok(None);
        }
        if stages.len() > MAX_CODINGS {
            return Err(NetError::Decoding(format!(
                "too many content codings ({})",
                stages.len()
            )));
        }
        stages.reverse();
        Ok(Some(Self {
            slots: stages
                .into_iter()
                .map(|stage| StageSlot {
                    stage,
                    buf: vec![0; CHUNK],
                })
                .collect(),
            failed: false,
        }))
    }

    /// Decodes another chunk of the encoded body.
    pub(crate) fn feed(&mut self, input: &[u8], out: &mut Sink<'_>) -> Result<(), NetError> {
        if self.failed {
            return Err(NetError::Decoding("decoder already failed".into()));
        }
        let slots = &mut self.slots;
        let result = catch_unwind(AssertUnwindSafe(|| feed_chain(slots, input, out)));
        self.check(result)
    }

    /// Flushes the decoder at the end of the body.
    pub(crate) fn finish(&mut self, out: &mut Sink<'_>) -> Result<(), NetError> {
        if self.failed {
            return Err(NetError::Decoding("decoder already failed".into()));
        }
        let slots = &mut self.slots;
        let result = catch_unwind(AssertUnwindSafe(|| finish_chain(slots, out)));
        self.check(result)
    }

    /// Whether every coding's stream reached its end. A truncated stream is
    /// delivered (as browsers do) but must not be stored in the HTTP cache
    /// as if it were the complete response.
    pub(crate) fn is_complete(&self) -> bool {
        !self.failed && self.slots.iter().all(|slot| slot.stage.is_complete())
    }

    /// Converts a decoder panic (a bug in a third-party decoder on hostile
    /// input) into a decoding error and poisons the decoder.
    fn check(&mut self, result: std::thread::Result<Result<(), NetError>>) -> Result<(), NetError> {
        match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => {
                self.failed = true;
                Err(e)
            }
            Err(_) => {
                self.failed = true;
                Err(NetError::Decoding(
                    "decoder failed on malformed input".into(),
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;
    use std::io::Write;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn raw_deflate(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn brotli(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut w = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
            w.write_all(data).unwrap();
        }
        out
    }

    fn decode_with(encoding: &str, body: &[u8], chunk: usize) -> Result<Vec<u8>, NetError> {
        let mut headers = HeaderMap::new();
        headers.insert("content-encoding", HeaderValue::from_str(encoding).unwrap());
        let Some(mut decoder) = ContentDecoder::from_headers(&headers)? else {
            return Ok(body.to_vec());
        };
        let mut out = Vec::new();
        for piece in body.chunks(chunk.max(1)) {
            decoder.feed(piece, &mut |c: &[u8]| {
                out.extend_from_slice(c);
                Ok(())
            })?;
        }
        decoder.finish(&mut |c: &[u8]| {
            out.extend_from_slice(c);
            Ok(())
        })?;
        Ok(out)
    }

    fn sample() -> Vec<u8> {
        (0..200_000u32)
            .flat_map(|i| (i % 251).to_le_bytes())
            .collect()
    }

    #[test]
    fn single_codings_any_chunking() {
        let data = sample();
        for chunk in [1, 7, 4096, 1 << 20] {
            if chunk == 1 {
                // Byte-at-a-time over a small input keeps the test fast.
                let small = &data[..5000];
                assert_eq!(decode_with("gzip", &gzip(small), 1).unwrap(), small);
                assert_eq!(decode_with("br", &brotli(small), 1).unwrap(), small);
                assert_eq!(decode_with("deflate", &zlib(small), 1).unwrap(), small);
                continue;
            }
            assert_eq!(decode_with("gzip", &gzip(&data), chunk).unwrap(), data);
            assert_eq!(decode_with("x-gzip", &gzip(&data), chunk).unwrap(), data);
            assert_eq!(decode_with("deflate", &zlib(&data), chunk).unwrap(), data);
            assert_eq!(
                decode_with("deflate", &raw_deflate(&data), chunk).unwrap(),
                data
            );
            assert_eq!(decode_with("br", &brotli(&data), chunk).unwrap(), data);
        }
    }

    #[test]
    fn stacked_codings() {
        let data = b"hello stacked world".repeat(100);
        // Content-Encoding: gzip, br means gzip was applied first.
        let encoded = brotli(&gzip(&data));
        assert_eq!(decode_with("gzip, br", &encoded, 100).unwrap(), data);
        let encoded = gzip(&zlib(&data));
        assert_eq!(decode_with("deflate,gzip", &encoded, 3).unwrap(), data);
        assert_eq!(
            decode_with("identity, gzip", &gzip(&data), 50).unwrap(),
            data
        );
    }

    #[test]
    fn multi_member_gzip_and_trailing_garbage() {
        let mut body = gzip(b"first ");
        body.extend(gzip(b"second"));
        assert_eq!(decode_with("gzip", &body, 5).unwrap(), b"first second");
        let mut body = gzip(b"data");
        body.extend_from_slice(b"\0\0garbage");
        assert_eq!(decode_with("gzip", &body, 64).unwrap(), b"data");
    }

    #[test]
    fn gzip_header_fields() {
        let mut builder = flate2::GzBuilder::new()
            .filename("name.txt")
            .comment("a comment")
            .extra(vec![1, 2, 3])
            .write(Vec::new(), flate2::Compression::fast());
        builder.write_all(b"with header fields").unwrap();
        let body = builder.finish().unwrap();
        assert_eq!(
            decode_with("gzip", &body, 3).unwrap(),
            b"with header fields"
        );
    }

    #[test]
    fn truncated_streams_are_lenient() {
        let data = sample();
        let gz = gzip(&data);
        let out = decode_with("gzip", &gz[..gz.len() / 2], 1000).unwrap();
        assert!(!out.is_empty() && data.starts_with(&out));
        let br = brotli(&data);
        let out = decode_with("br", &br[..br.len() / 2], 1000).unwrap();
        assert!(data.starts_with(&out));
        assert_eq!(decode_with("gzip", &[], 10).unwrap(), b"");
    }

    fn completeness(encoding: &str, body: &[u8]) -> bool {
        let mut headers = HeaderMap::new();
        headers.insert("content-encoding", HeaderValue::from_str(encoding).unwrap());
        let mut decoder = ContentDecoder::from_headers(&headers).unwrap().unwrap();
        let mut sink = |_: &[u8]| Ok(());
        decoder.feed(body, &mut sink).unwrap();
        decoder.finish(&mut sink).unwrap();
        decoder.is_complete()
    }

    #[test]
    fn truncation_is_detected() {
        let data = sample();
        for (encoding, encoded) in [
            ("gzip", gzip(&data)),
            ("deflate", zlib(&data)),
            ("deflate", raw_deflate(&data)),
            ("br", brotli(&data)),
            ("gzip, br", brotli(&gzip(&data))),
        ] {
            assert!(completeness(encoding, &encoded), "{encoding}");
            let half = &encoded[..encoded.len() / 2];
            assert!(!completeness(encoding, half), "{encoding} truncated");
        }
        // Empty bodies are complete; a gzip member without its trailer and
        // a partial header are not.
        assert!(completeness("gzip", b""));
        assert!(completeness("br", b""));
        let gz = gzip(b"abc");
        assert!(!completeness("gzip", &gz[..gz.len() - 4]));
        assert!(!completeness("gzip", &gz[..5]));
    }

    #[test]
    fn corrupt_data_errors() {
        assert!(decode_with("gzip", b"this is not gzip at all", 4).is_err());
        assert!(decode_with("br", &[0xff; 64], 4).is_err());
        let mut bad = gzip(&sample());
        for b in bad.iter_mut().skip(20).take(200) {
            *b ^= 0x5a;
        }
        assert!(decode_with("gzip", &bad, 512).is_err());
        assert!(decode_with("gzip,gzip,gzip,gzip,gzip,gzip,gzip,gzip,gzip", b"x", 1).is_err());
    }

    #[test]
    fn unknown_coding_passes_through() {
        assert_eq!(decode_with("zstd", b"raw", 1).unwrap(), b"raw");
        assert_eq!(decode_with("identity", b"raw", 1).unwrap(), b"raw");
    }

    #[test]
    fn output_limit_stops_bombs() {
        let zeros = vec![0u8; 50 << 20];
        let bomb = gzip(&zeros);
        assert!(bomb.len() < 100_000);
        let mut headers = HeaderMap::new();
        headers.insert("content-encoding", HeaderValue::from_static("gzip"));
        let mut decoder = ContentDecoder::from_headers(&headers).unwrap().unwrap();
        let mut total = 0usize;
        let limit = 1 << 20;
        let result = decoder.feed(&bomb, &mut |c: &[u8]| {
            total += c.len();
            if total > limit {
                Err(NetError::BodyTooLarge {
                    limit: limit as u64,
                })
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(NetError::BodyTooLarge { .. })));
        assert!(total <= limit + CHUNK);
    }
}
