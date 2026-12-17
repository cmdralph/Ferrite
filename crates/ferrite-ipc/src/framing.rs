//! Messages on a byte stream: a little-endian `u32` length, then the
//! payload. Each side first sends a fixed [handshake](write_handshake), so
//! that a stray byte on the stream (a library printing to stdout) is an
//! error and never read as a length.

use std::io::{self, ErrorKind, Read, Write};

/// Largest payload. The largest message is one decoded image (128 million
/// pixels of 4 bytes).
pub const MAX_MESSAGE_BYTES: usize = 600 << 20;

const HANDSHAKE: [u8; 8] = *b"FERRITE\x01";

/// Open the stream in one direction.
pub fn write_handshake(stream: &mut impl Write) -> io::Result<()> {
    stream.write_all(&HANDSHAKE)
}

/// Read and check the other side's handshake.
pub fn expect_handshake(stream: &mut impl Read) -> io::Result<()> {
    let mut seen = [0; HANDSHAKE.len()];
    stream.read_exact(&mut seen)?;
    if seen == HANDSHAKE {
        Ok(())
    } else {
        Err(io::Error::new(
            ErrorKind::InvalidData,
            "the stream does not start with the handshake",
        ))
    }
}

/// Write one message. The caller flushes a buffered `stream`.
pub fn write_message(stream: &mut impl Write, payload: &[u8]) -> io::Result<()> {
    let len = u32::try_from(payload.len())
        .ok()
        .filter(|_| payload.len() <= MAX_MESSAGE_BYTES)
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "the message is too long"))?;
    stream.write_all(&len.to_le_bytes())?;
    stream.write_all(payload)
}

/// Read one message into `buffer` (replacing its content). Returns false
/// when the stream ended before a message began. `buffer` grows with the
/// bytes that arrive, not with the length announced.
pub fn read_message(stream: &mut impl Read, buffer: &mut Vec<u8>) -> io::Result<bool> {
    buffer.clear();
    let mut header = [0; 4];
    let mut filled = 0;
    while filled < header.len() {
        match stream.read(header.get_mut(filled..).unwrap_or_default()) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let len = u32::from_le_bytes(header) as usize;
    if len > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "the announced message is too long",
        ));
    }
    let read = stream.take(len as u64).read_to_end(buffer)?;
    if read == len {
        Ok(true)
    } else {
        Err(ErrorKind::UnexpectedEof.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hands out one byte per call.
    struct Trickle<'a>(&'a [u8]);

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let (Some((&first, rest)), Some(slot)) = (self.0.split_first(), buf.first_mut()) else {
                return Ok(0);
            };
            *slot = first;
            self.0 = rest;
            Ok(1)
        }
    }

    #[test]
    fn messages_round_trip_through_any_chunking() {
        let mut stream = Vec::new();
        write_handshake(&mut stream).unwrap();
        for payload in [&b"one"[..], b"", &[7; 5000]] {
            write_message(&mut stream, payload).unwrap();
        }
        let mut reader = Trickle(&stream);
        let mut buffer = Vec::new();
        expect_handshake(&mut reader).unwrap();
        for payload in [&b"one"[..], b"", &[7; 5000]] {
            assert!(read_message(&mut reader, &mut buffer).unwrap());
            assert_eq!(buffer, payload);
        }
        assert!(!read_message(&mut reader, &mut buffer).unwrap(), "the end");
    }

    #[test]
    fn a_broken_stream_is_an_error() {
        let mut buffer = Vec::new();
        assert!(read_message(&mut &[1, 0][..], &mut buffer).is_err());
        assert!(read_message(&mut &[2, 0, 0, 0, 9][..], &mut buffer).is_err());
        assert!(expect_handshake(&mut &b"INFO log line"[..]).is_err());
    }

    #[test]
    fn announced_lengths_allocate_nothing() {
        let mut buffer = Vec::new();
        let announced = (MAX_MESSAGE_BYTES as u32).to_le_bytes();
        assert!(read_message(&mut &announced[..], &mut buffer).is_err());
        assert!(buffer.capacity() < 1 << 16, "{}", buffer.capacity());
        assert!(read_message(&mut &u32::MAX.to_le_bytes()[..], &mut buffer).is_err());
    }
}
