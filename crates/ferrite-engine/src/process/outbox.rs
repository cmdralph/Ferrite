//! The queue between the threads that make messages and the one thread that
//! writes them to a pipe, on either side of it.
//!
//! - One writer thread takes messages in the order they were queued, and
//!   encodes them: whoever queues a message does not pay for that.
//! - A message may replace one of its own kind that still waits
//!   ([`Slot`]): a mouse move that nobody has taken yet is not worth
//!   sending. The newer one takes its place at the end, so nothing is
//!   reordered *past* another message. All of this costs O(1): the slot
//!   remembers where its message waits, and a replaced message stays in the
//!   queue as a tombstone until the writer passes it.
//! - A frame waits in a slot of its own, and only one: a newer frame
//!   supersedes the waiting one, and goes to the end, behind everything
//!   queued so far.
//! - The queue is bounded in bytes ([`Outbox::push`] says when it is full),
//!   and body data of fetches is paced by the pipe: its producer asks
//!   [`Outbox::poll_room`] before it makes more, and waits (as a task, not as
//!   a thread) while too much body data waits. Nothing here blocks a thread
//!   for room.

use std::collections::{HashMap, VecDeque};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

/// Kinds of message of which only the newest one waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    MouseMove = 0,
    Resize = 1,
    Ping = 2,
    ScrollTo = 3,
}

const SLOTS: usize = 4;

/// How a message is queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Waits its turn.
    Plain,
    /// Replaces the waiting message of the slot.
    Replacing(Slot),
}

/// What [`Outbox::push`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Push {
    Queued,
    /// Queued, but more than the limit is waiting now: whoever reads the
    /// other end does not.
    Full,
    /// The outbox is closed: the message is gone.
    Closed,
}

/// What the writer takes next.
#[derive(Debug)]
pub(crate) enum Taken<T, F> {
    Message(T),
    Frame(F),
}

struct Entry<T> {
    /// `None`: replaced or taken; the entry only keeps its place.
    item: Option<T>,
    cost: usize,
    slot: Option<Slot>,
    body: bool,
}

struct Inner<T, F> {
    queue: VecDeque<Entry<T>>,
    /// Position (an ever-growing count) of `queue`'s front.
    front: u64,
    /// Position the next queued entry gets.
    next: u64,
    /// Where each slot's waiting message is.
    slots: [Option<u64>; SLOTS],
    /// The waiting frame, and the position it comes before.
    frame: Option<(u64, F)>,
    /// Messages waiting (entries that are not tombstones).
    waiting: usize,
    bytes: usize,
    body_bytes: usize,
    /// Tasks that wait for [`Outbox::poll_room`], by the id they gave: one
    /// each, however often it is polled.
    room_wakers: HashMap<u64, Waker>,
    closed: bool,
    /// No more messages will come: end when the queue is empty.
    finishing: bool,
}

/// Wakes tasks when it is dropped: held in a variable declared before a lock
/// guard, it wakes after the lock was let go.
struct WakeOnDrop(Vec<Waker>);

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        for waker in self.0.drain(..) {
            waker.wake();
        }
    }
}

/// See the module docs.
pub(crate) struct Outbox<T, F = ()> {
    inner: Mutex<Inner<T, F>>,
    /// Something to write, or the end.
    ready: Condvar,
    /// Waiting bytes at which [`Outbox::push`] reports [`Push::Full`].
    limit: usize,
    /// Waiting body bytes at which [`Outbox::poll_room`] says to wait.
    body_high: usize,
    /// Waiting body bytes under which the tasks that wait are woken: half of
    /// `body_high`, so that one wake buys room for many pieces and the
    /// tasks are not woken for every piece the writer takes.
    body_low: usize,
}

impl<T, F> Outbox<T, F> {
    pub(crate) fn new(limit: usize, body_high: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                queue: VecDeque::new(),
                front: 0,
                next: 0,
                slots: [None; SLOTS],
                frame: None,
                waiting: 0,
                bytes: 0,
                body_bytes: 0,
                room_wakers: HashMap::new(),
                closed: false,
                finishing: false,
            }),
            ready: Condvar::new(),
            limit,
            body_high,
            body_low: body_high / 2,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner<T, F>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue a message that costs `cost` bytes of memory while it waits.
    pub(crate) fn push(&self, item: T, cost: usize, kind: Kind) -> Push {
        let mut inner = self.lock();
        self.push_locked(&mut inner, item, cost, kind, false)
    }

    /// Queue body data. It does not wait: whoever makes body data asks
    /// [`poll_room`](Self::poll_room) first, so the most that can exceed the
    /// room is what a few producers made in the same moment.
    pub(crate) fn push_body(&self, item: T, cost: usize) -> Push {
        let mut inner = self.lock();
        self.push_locked(&mut inner, item, cost, Kind::Plain, true)
    }

    /// Ready when body data may be queued (there is room, or the outbox is
    /// closed and the data would only be dropped); otherwise the task `id` is
    /// woken when the writer has taken enough to leave room for much more.
    /// A task is registered once, however often it is polled.
    pub(crate) fn poll_room(&self, id: u64, cx: &mut Context<'_>) -> Poll<()> {
        let mut inner = self.lock();
        if inner.body_bytes < self.body_high || inner.closed {
            inner.room_wakers.remove(&id);
            return Poll::Ready(());
        }
        inner.room_wakers.insert(id, cx.waker().clone());
        Poll::Pending
    }

    /// The task that waited with this id is gone.
    pub(crate) fn forget_room(&self, id: u64) {
        let waker = self.lock().room_wakers.remove(&id);
        drop(waker);
    }

    /// Whether [`poll_room`](Self::poll_room) would wait now.
    #[cfg(test)]
    pub(crate) fn body_congested(&self) -> bool {
        let inner = self.lock();
        inner.body_bytes >= self.body_high && !inner.closed
    }

    fn push_locked(
        &self,
        inner: &mut Inner<T, F>,
        item: T,
        cost: usize,
        kind: Kind,
        body: bool,
    ) -> Push {
        if inner.closed || inner.finishing {
            return Push::Closed;
        }
        let slot = match kind {
            Kind::Plain => None,
            Kind::Replacing(slot) => {
                if let Some(position) = inner.slots[slot as usize].take() {
                    let index = position
                        .checked_sub(inner.front)
                        .and_then(|d| usize::try_from(d).ok())
                        .unwrap_or(usize::MAX);
                    if let Some(old) = inner.queue.get_mut(index)
                        && old.item.take().is_some()
                    {
                        inner.bytes = inner.bytes.saturating_sub(old.cost);
                        inner.waiting -= 1;
                    }
                }
                inner.slots[slot as usize] = Some(inner.next);
                Some(slot)
            }
        };
        inner.queue.push_back(Entry {
            item: Some(item),
            cost,
            slot,
            body,
        });
        inner.next += 1;
        inner.waiting += 1;
        inner.bytes = inner.bytes.saturating_add(cost);
        if body {
            inner.body_bytes = inner.body_bytes.saturating_add(cost);
        }
        let full = inner.bytes > self.limit;
        self.ready.notify_one();
        if full { Push::Full } else { Push::Queued }
    }

    /// Queue a frame behind everything queued so far; `merge(frame, older)`
    /// says what the newer frame takes over from the older one that waits.
    pub(crate) fn push_frame(&self, mut frame: F, merge: impl FnOnce(&mut F, F)) -> Push {
        let mut inner = self.lock();
        if inner.closed || inner.finishing {
            return Push::Closed;
        }
        if let Some((_, older)) = inner.frame.take() {
            merge(&mut frame, older);
        }
        inner.frame = Some((inner.next, frame));
        self.ready.notify_one();
        Push::Queued
    }

    /// The next thing to write, in order; waits for it. `None` when the
    /// outbox is closed, or finished and empty.
    pub(crate) fn next(&self) -> Option<Taken<T, F>> {
        // Declared first, so that it is dropped (and wakes) after the lock
        // is let go.
        let mut woken = WakeOnDrop(Vec::new());
        let mut inner = self.lock();
        loop {
            if inner.closed {
                return None;
            }
            // Past tombstones.
            while inner
                .queue
                .front()
                .is_some_and(|entry| entry.item.is_none())
            {
                inner.queue.pop_front();
                inner.front += 1;
            }
            let frame_due = inner
                .frame
                .as_ref()
                .is_some_and(|(before, _)| *before <= inner.front);
            if frame_due && let Some((_, frame)) = inner.frame.take() {
                return Some(Taken::Frame(frame));
            }
            if let Some(entry) = inner.queue.pop_front() {
                let position = inner.front;
                inner.front += 1;
                inner.waiting -= 1;
                inner.bytes = inner.bytes.saturating_sub(entry.cost);
                if entry.body {
                    inner.body_bytes = inner.body_bytes.saturating_sub(entry.cost);
                    if inner.body_bytes < self.body_low && !inner.room_wakers.is_empty() {
                        woken.0.extend(inner.room_wakers.drain().map(|(_, w)| w));
                    }
                }
                if let Some(slot) = entry.slot
                    && inner.slots[slot as usize] == Some(position)
                {
                    inner.slots[slot as usize] = None;
                }
                if let Some(item) = entry.item {
                    return Some(Taken::Message(item));
                }
                continue;
            }
            if inner.finishing {
                return None;
            }
            inner = self
                .ready
                .wait(inner)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Whether something waits.
    pub(crate) fn is_idle(&self) -> bool {
        let inner = self.lock();
        inner.waiting == 0 && inner.frame.is_none()
    }

    /// Bytes of messages waiting.
    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.lock().bytes
    }

    /// Whether [`close`](Self::close) was called.
    #[cfg(test)]
    pub(crate) fn is_closed(&self) -> bool {
        self.lock().closed
    }

    /// Drop what waits, refuse more, and wake everyone.
    pub(crate) fn close(&self) {
        let (queue, frame, wakers) = {
            let mut inner = self.lock();
            inner.closed = true;
            inner.waiting = 0;
            inner.bytes = 0;
            inner.body_bytes = 0;
            inner.slots = [None; SLOTS];
            (
                std::mem::take(&mut inner.queue),
                inner.frame.take(),
                WakeOnDrop(inner.room_wakers.drain().map(|(_, w)| w).collect()),
            )
        };
        self.ready.notify_all();
        drop(wakers);
        // What was queued is dropped outside the lock (a storage notice
        // gives its room back when it goes).
        drop(queue);
        drop(frame);
    }

    /// Refuse more messages, and end once what waits is taken.
    pub(crate) fn finish(&self) {
        self.lock().finishing = true;
        self.ready.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;

    type Q = Outbox<&'static str, u32>;

    fn drain(q: &Q) -> Vec<String> {
        q.finish();
        let mut out = Vec::new();
        while let Some(taken) = q.next() {
            out.push(match taken {
                Taken::Message(m) => m.to_string(),
                Taken::Frame(f) => format!("frame{f}"),
            });
        }
        out
    }

    #[test]
    fn messages_keep_their_order_and_a_newer_one_replaces_its_kind_at_the_end() {
        let q = Q::new(1 << 20, 1 << 20);
        let mv = |name| (name, 10, Kind::Replacing(Slot::MouseMove));
        for (name, cost, kind) in [mv("m1"), mv("m2")] {
            q.push(name, cost, kind);
        }
        q.push("click", 10, Kind::Plain);
        let (name, cost, kind) = mv("m3");
        q.push(name, cost, kind);
        q.push("resize1", 10, Kind::Replacing(Slot::Resize));
        q.push("resize2", 10, Kind::Replacing(Slot::Resize));
        assert_eq!(q.bytes(), 30, "replaced messages give their bytes back");
        assert_eq!(drain(&q), ["click", "m3", "resize2"]);
    }

    #[test]
    fn a_slot_is_free_again_once_its_message_was_taken() {
        let q = Q::new(1 << 20, 1 << 20);
        q.push("m1", 1, Kind::Replacing(Slot::MouseMove));
        assert!(matches!(q.next(), Some(Taken::Message("m1"))));
        q.push("click", 1, Kind::Plain);
        q.push("m2", 1, Kind::Replacing(Slot::MouseMove));
        q.push("m3", 1, Kind::Replacing(Slot::MouseMove));
        assert_eq!(drain(&q), ["click", "m3"]);
    }

    #[test]
    fn a_hung_peer_costs_a_constant_amount_of_memory_for_replaceable_messages() {
        let q = Q::new(1 << 20, 1 << 20);
        for _ in 0..200_000 {
            q.push("m", 64, Kind::Replacing(Slot::MouseMove));
            q.push("r", 64, Kind::Replacing(Slot::Resize));
        }
        assert_eq!(q.bytes(), 128);
        // The tombstones are dropped when the writer passes them.
        assert_eq!(drain(&q), ["m", "r"]);
    }

    #[test]
    fn one_frame_waits_and_comes_after_what_was_queued_before_it() {
        let q = Q::new(1 << 20, 1 << 20);
        q.push("a", 1, Kind::Plain);
        q.push_frame(1, |new, old| *new += old * 10);
        q.push("b", 1, Kind::Plain);
        // A newer frame takes the older one's place at the end, behind `b`.
        q.push_frame(2, |new, old| *new += old * 10);
        q.push("c", 1, Kind::Plain);
        assert_eq!(drain(&q), ["a", "b", "frame12", "c"]);
    }

    #[test]
    fn a_frame_with_nothing_before_it_is_taken_at_once() {
        let q = Q::new(1 << 20, 1 << 20);
        q.push_frame(5, |_, _| {});
        assert!(matches!(q.next(), Some(Taken::Frame(5))));
        assert!(q.is_idle());
    }

    #[test]
    fn a_full_queue_says_so_and_a_closed_one_refuses() {
        let q = Q::new(100, 1 << 20);
        assert_eq!(q.push("a", 60, Kind::Plain), Push::Queued);
        assert_eq!(q.push("b", 60, Kind::Plain), Push::Full);
        q.close();
        assert_eq!(q.push("c", 1, Kind::Plain), Push::Closed);
        assert_eq!(q.push_frame(1, |_, _| {}), Push::Closed);
        assert!(q.next().is_none());
        assert!(q.is_closed());
    }

    /// Counts how often it was woken.
    struct Counter(std::sync::atomic::AtomicUsize);

    impl std::task::Wake for Counter {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn body_data_asks_for_room_without_blocking_a_thread() {
        let q = Q::new(1 << 30, 200);
        let counter = Arc::new(Counter(std::sync::atomic::AtomicUsize::new(0)));
        let waker = Waker::from(counter.clone());
        let mut cx = Context::from_waker(&waker);
        let woken = || counter.0.load(std::sync::atomic::Ordering::SeqCst);

        assert_eq!(q.poll_room(1, &mut cx), Poll::Ready(()));
        assert_eq!(q.push_body("d1", 100), Push::Queued);
        assert_eq!(q.push_body("d2", 100), Push::Queued);
        assert!(q.body_congested());
        // The same task asking again is registered once.
        for _ in 0..1000 {
            assert_eq!(q.poll_room(1, &mut cx), Poll::Pending);
        }
        assert_eq!(q.lock().room_wakers.len(), 1);
        // Body data that was made in the same moment is not refused (the
        // producers ask first; the most that exceeds the room is a few
        // chunks).
        assert_eq!(q.push_body("d3", 100), Push::Queued);
        // Taking some is not enough: the task is woken only when the room is
        // worth a wake (half of the high-water mark).
        assert!(matches!(q.next(), Some(Taken::Message("d1"))));
        assert!(matches!(q.next(), Some(Taken::Message("d2"))));
        assert_eq!(woken(), 0);
        assert_eq!(q.poll_room(1, &mut cx), Poll::Ready(()), "there is room");
        assert_eq!(q.push_body("d4", 100), Push::Queued);
        assert_eq!(q.push_body("d5", 100), Push::Queued);
        assert_eq!(q.poll_room(1, &mut cx), Poll::Pending);
        assert!(matches!(q.next(), Some(Taken::Message("d3"))));
        assert!(matches!(q.next(), Some(Taken::Message("d4"))));
        assert_eq!(woken(), 0);
        assert!(matches!(q.next(), Some(Taken::Message("d5"))));
        assert_eq!(woken(), 1, "woken once, after the lock was let go");
        assert_eq!(q.poll_room(1, &mut cx), Poll::Ready(()));

        // A closed outbox wakes whoever waits, and nobody waits for it.
        assert_eq!(q.push_body("d6", 200), Push::Queued);
        assert_eq!(q.poll_room(2, &mut cx), Poll::Pending);
        q.close();
        assert_eq!(woken(), 2);
        assert_eq!(q.poll_room(2, &mut cx), Poll::Ready(()));
        assert_eq!(q.push_body("d7", 100), Push::Closed);
    }

    /// Thousands of tasks that wait cost a constant amount per wake and
    /// nothing per poll of a task that already waits.
    #[test]
    fn thousands_of_waiting_tasks_are_one_entry_each_and_woken_together() {
        let q = Q::new(1 << 40, 1000);
        assert_eq!(q.push_body("big", 1000), Push::Queued);
        let counter = Arc::new(Counter(std::sync::atomic::AtomicUsize::new(0)));
        let waker = Waker::from(counter.clone());
        let mut cx = Context::from_waker(&waker);
        let start = std::time::Instant::now();
        for _ in 0..3 {
            for id in 0..16_384 {
                assert_eq!(q.poll_room(id, &mut cx), Poll::Pending);
            }
        }
        assert_eq!(q.lock().room_wakers.len(), 16_384);
        assert!(matches!(q.next(), Some(Taken::Message("big"))));
        assert_eq!(counter.0.load(std::sync::atomic::Ordering::SeqCst), 16_384);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn next_waits_for_a_message_and_finish_ends_it() {
        let q = Arc::new(Q::new(1 << 20, 1 << 20));
        let reader = {
            let q = q.clone();
            std::thread::spawn(move || {
                let mut seen = Vec::new();
                while let Some(Taken::Message(m)) = q.next() {
                    seen.push(m);
                }
                seen
            })
        };
        q.push("x", 1, Kind::Plain);
        q.push("y", 1, Kind::Plain);
        q.finish();
        assert_eq!(reader.join().unwrap(), ["x", "y"]);
    }
}
