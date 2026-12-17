//! An in-memory pipe with the behaviour of an operating system's: a reader
//! that waits for bytes and sees the end when the writer is gone, a writer
//! that waits when the pipe is full (so a peer that does not read pushes
//! back) and fails when the reader is gone. A [`PipeCloser`] ends both
//! sides from a third place, as the death of a process does.
//!
//! For tests of the process host and the renderer inside one process.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

struct State {
    bytes: VecDeque<u8>,
    capacity: usize,
    writer_gone: bool,
    reader_gone: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The read end.
pub(crate) struct PipeReader(Arc<Shared>);
/// The write end.
pub(crate) struct PipeWriter(Arc<Shared>);
/// Ends a pipe from anywhere.
#[derive(Clone)]
pub(crate) struct PipeCloser(Arc<Shared>);

/// A pipe that holds `capacity` bytes.
pub(crate) fn pipe(capacity: usize) -> (PipeReader, PipeWriter) {
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            bytes: VecDeque::new(),
            capacity: capacity.max(1),
            writer_gone: false,
            reader_gone: false,
        }),
        changed: Condvar::new(),
    });
    (PipeReader(shared.clone()), PipeWriter(shared))
}

impl PipeReader {
    pub(crate) fn closer(&self) -> PipeCloser {
        PipeCloser(self.0.clone())
    }
}

impl PipeWriter {
    #[cfg(test)]
    pub(crate) fn closer(&self) -> PipeCloser {
        PipeCloser(self.0.clone())
    }
}

impl PipeCloser {
    /// The reader sees the end, the writer an error.
    pub(crate) fn close(&self) {
        let mut state = self.0.lock();
        state.writer_gone = true;
        state.reader_gone = true;
        self.0.changed.notify_all();
    }
}

impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut state = self.0.lock();
        loop {
            if !state.bytes.is_empty() && !buf.is_empty() {
                let n = buf.len().min(state.bytes.len());
                for (slot, byte) in buf.iter_mut().zip(state.bytes.drain(..n)) {
                    *slot = byte;
                }
                self.0.changed.notify_all();
                return Ok(n);
            }
            if state.writer_gone || state.reader_gone || buf.is_empty() {
                return Ok(0);
            }
            state = self
                .0
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut state = self.0.lock();
        loop {
            if state.reader_gone {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            let room = state.capacity.saturating_sub(state.bytes.len());
            if room > 0 {
                let n = room.min(buf.len());
                state.bytes.extend(buf.iter().take(n));
                self.0.changed.notify_all();
                return Ok(n);
            }
            state = self
                .0
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for PipeReader {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.reader_gone = true;
        self.0.changed.notify_all();
    }
}

impl Drop for PipeWriter {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.writer_gone = true;
        self.0.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn bytes_pass_in_order_and_the_end_comes_after_them() {
        let (mut r, mut w) = pipe(4);
        let writer = std::thread::spawn(move || {
            w.write_all(b"hello, pipe").unwrap();
        });
        let mut all = Vec::new();
        r.read_to_end(&mut all).unwrap();
        writer.join().unwrap();
        assert_eq!(all, b"hello, pipe");
    }

    #[test]
    fn a_full_pipe_holds_the_writer_back_until_it_is_read() {
        let (mut r, mut w) = pipe(2);
        let writer = std::thread::spawn(move || w.write_all(&[1; 10]));
        std::thread::sleep(Duration::from_millis(50));
        assert!(!writer.is_finished());
        let mut sink = [0; 10];
        r.read_exact(&mut sink).unwrap();
        writer.join().unwrap().unwrap();
    }

    #[test]
    fn writing_after_the_reader_is_gone_fails_and_the_closer_ends_both_sides() {
        let (r, mut w) = pipe(2);
        let closer = w.closer();
        drop(r);
        assert_eq!(w.write(b"x").unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        let (mut r, mut w) = pipe(2);
        let closer2 = r.closer();
        let blocked = std::thread::spawn(move || w.write_all(&[0; 100]));
        std::thread::sleep(Duration::from_millis(30));
        closer2.close();
        assert!(blocked.join().unwrap().is_err());
        // What was in the pipe can still be read, and then it ends.
        let mut rest = Vec::new();
        r.read_to_end(&mut rest).unwrap();
        assert!(rest.len() <= 2);
        closer.close();
    }
}
