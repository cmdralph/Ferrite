//! Streaming `Content-Encoding` decoding (RFC 9110 §8.4.1): gzip (RFC
//! 1952, including multi-member streams), deflate (RFC 1950 zlib, with a
//! fallback to raw RFC 1951 deflate as sent by some servers), brotli (RFC
//! 7932), and stacked codings such as `gzip, br`.
//!
//! The caller pulls the output in bounded chunks ([`ContentDecoder::pull`]),
//! at its own pace: a compression bomb is caught by the caller's body-size
//! limit, and a reader without room holds one chunk, however much a few
//! bytes of input decode to. Like mainstream browsers, truncated streams are
//! accepted (their decoded prefix is delivered) and gzip CRCs are not
//! verified; corrupt data is an error.

use std::panic::{AssertUnwindSafe, catch_unwind};

use brotli::enc::StandardAlloc;
use brotli::{BrotliDecompressStream, BrotliResult, BrotliState};
use bytes::Bytes;
use flate2::{Decompress, FlushDecompress, Status};
use http::HeaderMap;

use crate::error::NetError;
use crate::util::combined_header;

/// The most decoded bytes one [`ContentDecoder::pull`] returns.
const OUTPUT: usize = 64 * 1024;
/// The most bytes passed from one stage to the next at a time.
const CHUNK: usize = 32 * 1024;
/// More stacked codings than this is treated as hostile.
const MAX_CODINGS: usize = 8;
/// Upper bound on buffered gzip header bytes (extra field, name, comment).
const MAX_GZIP_HEADER: usize = 128 * 1024;

/// Input that was handed to a stage and not consumed yet.
#[derive(Default)]
struct Input {
    bytes: Vec<u8>,
    pos: usize,
}

impl Input {
    fn push(&mut self, more: &[u8]) {
        self.bytes.drain(..self.pos);
        self.pos = 0;
        self.bytes.extend_from_slice(more);
    }

    fn rest(&self) -> &[u8] {
        self.bytes.get(self.pos..).unwrap_or(&[])
    }

    fn consume(&mut self, n: usize) {
        self.pos = (self.pos + n).min(self.bytes.len());
    }

    fn clear(&mut self) {
        self.bytes.clear();
        self.pos = 0;
    }
}

/// Inflates into `out` until it has some output, the input is used up or
/// the deflate stream ends (`*done`). Returns the number of bytes produced;
/// zero means that it needs more input, or is done.
fn inflate(
    inflater: &mut Decompress,
    input: &mut Input,
    out: &mut [u8],
    done: &mut bool,
) -> Result<usize, NetError> {
    while !*done {
        let before_in = inflater.total_in();
        let before_out = inflater.total_out();
        let status = inflater
            .decompress(input.rest(), out, FlushDecompress::None)
            .map_err(|e| NetError::Decoding(format!("invalid deflate data: {e}")))?;
        let consumed = usize::try_from(inflater.total_in() - before_in).unwrap_or(usize::MAX);
        let produced = usize::try_from(inflater.total_out() - before_out).unwrap_or(0);
        input.consume(consumed);
        *done = status == Status::StreamEnd;
        if produced > 0 || consumed == 0 {
            return Ok(produced);
        }
    }
    Ok(0)
}

/// `deflate`: zlib-wrapped, or raw deflate when the first two bytes are not
/// a valid zlib header.
#[derive(Default)]
struct DeflateStage {
    input: Input,
    inflater: Option<Decompress>,
    done: bool,
}

fn looks_like_zlib(cmf: u8, flg: u8) -> bool {
    cmf & 0x0F == 8 && cmf >> 4 <= 7 && (u16::from(cmf) << 8 | u16::from(flg)) % 31 == 0
}

impl DeflateStage {
    fn pull(&mut self, out: &mut [u8]) -> Result<usize, NetError> {
        if self.inflater.is_none() {
            let &[cmf, flg, ..] = self.input.rest() else {
                return Ok(0);
            };
            self.inflater = Some(Decompress::new(looks_like_zlib(cmf, flg)));
        }
        let Some(inflater) = &mut self.inflater else {
            return Ok(0);
        };
        let produced = inflate(inflater, &mut self.input, out, &mut self.done)?;
        if self.done {
            // What follows the stream is ignored.
            self.input.clear();
        }
        Ok(produced)
    }

    /// Whether the deflate stream ended (or there was no input at all).
    fn is_complete(&self) -> bool {
        self.done || (self.inflater.is_none() && self.input.rest().is_empty())
    }

    fn finish(&mut self) {
        if self.inflater.is_none() && !self.input.rest().is_empty() {
            // A single byte cannot be a zlib header; try raw deflate.
            self.inflater = Some(Decompress::new(false));
        }
        if !self.done && self.inflater.is_some() {
            tracing::debug!("deflate stream truncated; delivering decoded prefix");
        }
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
    input: Input,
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
            input: Input::default(),
            members: 0,
        }
    }

    fn pull(&mut self, out: &mut [u8]) -> Result<usize, NetError> {
        loop {
            let data = self.input.rest();
            match &mut self.state {
                GzipState::Garbage => {
                    self.input.clear();
                    return Ok(0);
                }
                GzipState::Header | GzipState::BetweenMembers => {
                    if data.is_empty() {
                        return Ok(0);
                    }
                    match parse_gzip_header(data) {
                        Ok(Some(len)) => {
                            self.input.consume(len);
                            self.state = GzipState::Body(Box::new(Decompress::new(false)));
                            self.members += 1;
                        }
                        Ok(None) if data.len() > MAX_GZIP_HEADER => {
                            return Err(NetError::Decoding("gzip header too large".into()));
                        }
                        Ok(None) => return Ok(0),
                        Err(_) if matches!(self.state, GzipState::BetweenMembers) => {
                            tracing::debug!("ignoring trailing data after gzip member");
                            self.state = GzipState::Garbage;
                        }
                        Err(e) => return Err(e),
                    }
                }
                GzipState::Body(inflater) => {
                    let mut done = false;
                    let produced = inflate(inflater, &mut self.input, out, &mut done)?;
                    if done {
                        self.state = GzipState::Trailer;
                    }
                    if produced > 0 || !done {
                        return Ok(produced);
                    }
                }
                GzipState::Trailer => {
                    // CRC32 and ISIZE (8 bytes); not verified (browsers
                    // accept mismatches).
                    if data.len() < 8 {
                        return Ok(0);
                    }
                    self.input.consume(8);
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
            GzipState::Header => self.members == 0 && self.input.rest().is_empty(),
            GzipState::Body(_) | GzipState::Trailer => false,
        }
    }

    fn finish(&mut self) -> Result<(), NetError> {
        match &self.state {
            GzipState::Header if !self.input.rest().is_empty() && self.members == 0 => {
                // A partial header is either a truncated stream or not gzip.
                parse_gzip_header(self.input.rest()).map(|_| ())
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
    input: Input,
    done: bool,
    /// The decoder was given input.
    started: bool,
    /// The decoder may have more output without more input.
    more: bool,
}

impl BrotliStage {
    fn new() -> Self {
        Self {
            state: BrotliState::new(
                StandardAlloc::default(),
                StandardAlloc::default(),
                StandardAlloc::default(),
            ),
            input: Input::default(),
            done: false,
            started: false,
            more: false,
        }
    }

    fn pull(&mut self, out: &mut [u8]) -> Result<usize, NetError> {
        if self.done {
            // What follows the stream is ignored.
            self.input.clear();
            return Ok(0);
        }
        while self.more || !self.input.rest().is_empty() {
            self.started = true;
            let input = self.input.rest();
            let mut available_in = input.len();
            let mut input_offset = 0usize;
            let mut available_out = out.len();
            let mut output_offset = 0usize;
            let mut total_out = 0usize;
            let result = BrotliDecompressStream(
                &mut available_in,
                &mut input_offset,
                input,
                &mut available_out,
                &mut output_offset,
                out,
                &mut total_out,
                &mut self.state,
            );
            self.input.consume(input_offset);
            self.more = matches!(result, BrotliResult::NeedsMoreOutput);
            match result {
                BrotliResult::ResultFailure => {
                    return Err(NetError::Decoding("invalid brotli data".into()));
                }
                BrotliResult::ResultSuccess => {
                    self.done = true;
                    return Ok(output_offset);
                }
                BrotliResult::NeedsMoreInput => return Ok(output_offset),
                BrotliResult::NeedsMoreOutput if output_offset > 0 => return Ok(output_offset),
                BrotliResult::NeedsMoreOutput => {}
            }
        }
        Ok(0)
    }

    /// Whether the brotli stream ended (or there was no input at all).
    fn is_complete(&self) -> bool {
        self.done || !self.started
    }

    fn finish(&self) {
        if self.started && !self.done {
            tracing::debug!("brotli stream truncated; delivering decoded prefix");
        }
    }
}

enum Stage {
    Gzip(GzipStage),
    Deflate(DeflateStage),
    Brotli(Box<BrotliStage>),
}

impl Stage {
    fn push(&mut self, input: &[u8]) {
        match self {
            Self::Gzip(s) => s.input.push(input),
            Self::Deflate(s) => s.input.push(input),
            Self::Brotli(s) => s.input.push(input),
        }
    }

    /// Some output, at most `out.len()` bytes. Zero: it needs more input.
    fn pull(&mut self, out: &mut [u8]) -> Result<usize, NetError> {
        match self {
            Self::Gzip(s) => s.pull(out),
            Self::Deflate(s) => s.pull(out),
            Self::Brotli(s) => s.pull(out),
        }
    }

    /// No input follows (there may be output after this).
    fn finish(&mut self) -> Result<(), NetError> {
        match self {
            Self::Gzip(s) => s.finish()?,
            Self::Deflate(s) => s.finish(),
            Self::Brotli(s) => s.finish(),
        }
        Ok(())
    }

    fn is_complete(&self) -> bool {
        match self {
            Self::Gzip(s) => s.is_complete(),
            Self::Deflate(s) => s.is_complete(),
            Self::Brotli(s) => s.is_complete(),
        }
    }
}

struct StageSlot {
    stage: Stage,
    /// Output of the stage before this one, on its way in.
    buf: Vec<u8>,
    finished: bool,
}

/// Some output of the last stage, which takes its input from the one before
/// it, and so on. Zero: the first stage needs more input, or (`ended`) all
/// is decoded.
fn pull_chain(slots: &mut [StageSlot], ended: bool, out: &mut [u8]) -> Result<usize, NetError> {
    let Some((last, before)) = slots.split_last_mut() else {
        return Ok(0);
    };
    loop {
        let produced = last.stage.pull(out)?;
        if produced > 0 {
            return Ok(produced);
        }
        let n = pull_chain(before, ended, &mut last.buf)?;
        if n > 0 {
            last.stage.push(last.buf.get(..n).unwrap_or(&[]));
        } else if ended && !last.finished {
            last.finished = true;
            last.stage.finish()?;
        } else {
            return Ok(0);
        }
    }
}

/// A streaming decoder for a response's content codings: [`push`](Self::push)
/// input, then [`pull`](Self::pull) until it gives nothing; after the last
/// input call [`end`](Self::end) and pull once more.
pub(crate) struct ContentDecoder {
    /// Stages in decoding order (the reverse of the header's order).
    slots: Vec<StageSlot>,
    out: Vec<u8>,
    ended: bool,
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
                "deflate" => Stage::Deflate(DeflateStage::default()),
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
                    finished: false,
                })
                .collect(),
            out: vec![0; OUTPUT],
            ended: false,
            failed: false,
        }))
    }

    /// Hands over another chunk of the encoded body.
    pub(crate) fn push(&mut self, input: &[u8]) {
        if let Some(first) = self.slots.first_mut() {
            first.stage.push(input);
        }
    }

    /// The encoded body is over.
    pub(crate) fn end(&mut self) {
        self.ended = true;
    }

    /// The next piece of the decoded body, at most [`OUTPUT`] bytes, or
    /// `None` when the decoder needs more input.
    pub(crate) fn pull(&mut self) -> Result<Option<Bytes>, NetError> {
        if self.failed {
            return Err(NetError::Decoding("decoder already failed".into()));
        }
        let Self {
            slots, out, ended, ..
        } = self;
        // A decoder panic is a bug in a third-party decoder on hostile
        // input: a decoding error, after which the decoder is not used.
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut filled = 0;
            while let Some(room) = out.get_mut(filled..).filter(|room| !room.is_empty()) {
                match pull_chain(slots, *ended, room)? {
                    0 => break,
                    n => filled += n,
                }
            }
            Ok(filled)
        }))
        .unwrap_or_else(|_| {
            Err(NetError::Decoding(
                "decoder failed on malformed input".into(),
            ))
        });
        match result {
            Ok(filled) => Ok(self
                .out
                .get(..filled)
                .filter(|decoded| !decoded.is_empty())
                .map(Bytes::copy_from_slice)),
            Err(e) => {
                self.failed = true;
                Err(e)
            }
        }
    }

    /// Whether every coding's stream reached its end. A truncated stream is
    /// delivered (as browsers do) but must not be stored in the HTTP cache
    /// as if it were the complete response.
    pub(crate) fn is_complete(&self) -> bool {
        !self.failed && self.slots.iter().all(|slot| slot.stage.is_complete())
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
            decoder.push(piece);
            while let Some(c) = decoder.pull()? {
                out.extend_from_slice(&c);
            }
        }
        decoder.end();
        while let Some(c) = decoder.pull()? {
            out.extend_from_slice(&c);
        }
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
        decoder.push(body);
        while decoder.pull().unwrap().is_some() {}
        decoder.end();
        while decoder.pull().unwrap().is_some() {}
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

    /// Whatever a few bytes decode to, the caller gets (and holds) one
    /// piece at a time, and all of it if it wants: long runs are honest.
    #[test]
    fn long_runs_come_in_bounded_pieces() {
        let zeros = vec![0u8; 50 << 20];
        for (encoding, bomb) in [
            ("gzip", gzip(&zeros)),
            ("deflate", zlib(&zeros)),
            ("br", brotli(&zeros)),
            ("gzip, br", brotli(&gzip(&zeros))),
        ] {
            assert!(bomb.len() < 100_000);
            let mut headers = HeaderMap::new();
            headers.insert("content-encoding", HeaderValue::from_static(encoding));
            let mut decoder = ContentDecoder::from_headers(&headers).unwrap().unwrap();
            decoder.push(&bomb);
            decoder.end();
            let mut total = 0usize;
            while let Some(piece) = decoder.pull().unwrap() {
                assert!(piece.len() <= OUTPUT && piece.iter().all(|b| *b == 0));
                total += piece.len();
            }
            assert_eq!(total, zeros.len(), "{encoding}");
            assert!(decoder.is_complete());
        }
    }
}
