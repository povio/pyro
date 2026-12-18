//! The ordered, byte-budgeted outbound channel of one CDP connection.
//!
//! Small frames (`<= INLINE_MAX`) are coalesced into a contiguous byte buffer
//! under a lightweight mutex so:
//! - producers immediately return their `OutFrame` buffer to the thread-local
//!   pool (zero cross-thread malloc/free churn);
//! - single-frame consumers (`try_recv`/`recv`) swap the entire pending batch
//!   into consumer-local storage in O(1) (one lock per burst instead of per
//!   frame);
//! - streaming socket writers (`recv_chunk`) emit an entire burst of frames in
//!   one contiguous `write(2)` syscall.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Waker;

use crate::target::Sink;
use crate::ws::{FrameBytes, OutFrame};

/// Default limit of encoded bytes queued for a client that is not reading.
pub const DEFAULT_OUTBOUND_BUDGET: usize = 64 * 1024 * 1024;

/// Frames at or below this wire length are copied into the contiguous inline
/// buffer; larger frames are passed through zero-copy in `large`.
const INLINE_MAX: usize = 4096;

/// Sentinel in `lens` indicating the next frame is in `large`.
const LARGE_SENTINEL: u32 = u32::MAX;

/// Retain buffer capacity up to this bound across swaps.
const MAX_RETAIN_BYTES: usize = 256 * 1024;

struct Queue {
    bytes: Vec<u8>,
    lens: VecDeque<u32>,
    large: VecDeque<FrameBytes>,
    closed: bool,
    waiter: Option<Waker>,
}

struct Shared {
    queue: Mutex<Queue>,
    queued: AtomicUsize,
    limit: usize,
    exceeded: AtomicBool,
    senders: AtomicUsize,
    /// Wakes the thread that drains the channel when it may be asleep (the
    /// browser thread serving the connection): set once by that thread.
    waker: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
}

/// Cloneable handle to a connection's outbound frames. Clones share one
/// ordered channel, so asynchronous responses (e.g. `awaitPromise`) and
/// synchronous ones interleave in the order they are produced on the
/// browser thread.
///
/// Protocol events cannot be dropped selectively, so when a client lets more
/// than the budget accumulate the connection is marked exceeded: nothing more
/// is queued and the writer closes the connection (1008).
pub struct Outbox {
    shared: Arc<Shared>,
}

impl Clone for Outbox {
    fn clone(&self) -> Self {
        self.shared.senders.fetch_add(1, Ordering::Relaxed);
        Self { shared: self.shared.clone() }
    }
}

impl Drop for Outbox {
    fn drop(&mut self) {
        if self.shared.senders.fetch_sub(1, Ordering::AcqRel) == 1 {
            let waiter = {
                let mut q = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
                q.closed = true;
                q.waiter.take()
            };
            if let Some(w) = waiter {
                w.wake();
            }
        }
    }
}

/// Receiving end used by the connection writer.
pub struct OutboundRx {
    shared: Arc<Shared>,
    local_bytes: Vec<u8>,
    local_pos: usize,
    local_lens: VecDeque<u32>,
    local_large: VecDeque<FrameBytes>,
    closed: bool,
}

pub enum Outbound {
    Frame(FrameBytes),
    /// The budget was exceeded; the connection must be closed.
    Exceeded,
}

/// A coalesced chunk of one or more complete WebSocket frames ready for a
/// single socket write.
pub enum OutboundChunk<'a> {
    Bytes(&'a [u8]),
    Large(FrameBytes),
    Exceeded,
    Closed,
}

impl Outbox {
    pub fn channel(limit: usize) -> (Outbox, OutboundRx) {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue {
                bytes: Vec::new(),
                lens: VecDeque::new(),
                large: VecDeque::new(),
                closed: false,
                waiter: None,
            }),
            queued: AtomicUsize::new(0),
            limit,
            exceeded: AtomicBool::new(false),
            senders: AtomicUsize::new(1),
            waker: std::sync::OnceLock::new(),
        });
        (
            Outbox { shared: shared.clone() },
            OutboundRx {
                shared,
                local_bytes: Vec::new(),
                local_pos: 0,
                local_lens: VecDeque::new(),
                local_large: VecDeque::new(),
                closed: false,
            },
        )
    }

    /// Queues a frame; frames for a closed or over-budget connection are dropped.
    pub fn push(&self, frame: OutFrame) {
        let _t = crate::perf::span("outbox.push");
        if self.shared.exceeded.load(Ordering::Acquire) {
            return;
        }
        let frame = frame.finish_text();
        let len = frame.as_ref().len();
        let queued = self.shared.queued.fetch_add(len, Ordering::AcqRel) + len;
        if queued > self.shared.limit {
            self.shared.queued.fetch_sub(len, Ordering::AcqRel);
            self.exceed();
            return;
        }
        let waiter = {
            let mut q = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            if q.closed {
                self.shared.queued.fetch_sub(len, Ordering::AcqRel);
                return;
            }
            if len <= INLINE_MAX {
                q.bytes.extend_from_slice(frame.as_ref());
                q.lens.push_back(len as u32);
                // `frame` drops after the lock releases, returning its buffer to
                // this producer thread's TLS pool.
            } else {
                q.lens.push_back(LARGE_SENTINEL);
                q.large.push_back(frame);
            }
            q.waiter.take()
        };
        if let Some(w) = waiter {
            w.wake();
        }
    }

    /// Marks the connection over budget and wakes the writer, which closes
    /// it (1008). Used for the outbound queue and other per-connection
    /// budgets (queued engine events).
    pub fn exceed(&self) {
        if !self.shared.exceeded.swap(true, Ordering::AcqRel) {
            let waiter = {
                let mut q = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
                q.waiter.take()
            };
            if let Some(w) = waiter {
                w.wake();
            }
            if let Some(wake) = self.shared.waker.get() {
                wake();
            }
        }
    }

    /// Called by [`Outbox::exceed`] from any thread, so a reader that polls
    /// [`OutboundRx::try_recv`] on its own loop notices without waiting.
    pub fn set_waker(&self, wake: Box<dyn Fn() + Send + Sync>) {
        let _ = self.shared.waker.set(wake);
    }

    pub fn is_exceeded(&self) -> bool {
        self.shared.exceeded.load(Ordering::Relaxed)
    }

    /// Encoded bytes waiting to be written (diagnostics/tests).
    pub fn queued_bytes(&self) -> usize {
        self.shared.queued.load(Ordering::Relaxed)
    }
}

impl Drop for OutboundRx {
    fn drop(&mut self) {
        // Mark closed so producers stop queueing after the receiver is gone.
        let mut q = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.closed = true;
        q.bytes.clear();
        q.lens.clear();
        q.large.clear();
    }
}

impl OutboundRx {
    fn refill_local(&mut self) -> bool {
        if !self.local_lens.is_empty() {
            return true;
        }
        if self.closed {
            return false;
        }
        self.local_bytes.clear();
        if self.local_bytes.capacity() > MAX_RETAIN_BYTES {
            self.local_bytes.shrink_to(MAX_RETAIN_BYTES);
        }
        self.local_pos = 0;
        let mut q = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.lens.is_empty() {
            if q.closed {
                self.closed = true;
            }
            return false;
        }
        std::mem::swap(&mut self.local_bytes, &mut q.bytes);
        std::mem::swap(&mut self.local_lens, &mut q.lens);
        std::mem::swap(&mut self.local_large, &mut q.large);
        if q.closed {
            self.closed = true;
        }
        true
    }

    fn pop_local(&mut self) -> Option<Outbound> {
        let tag = self.local_lens.pop_front()?;
        let frame = if tag == LARGE_SENTINEL {
            self.local_large.pop_front().expect("large sentinel matches large queue")
        } else {
            let len = tag as usize;
            let start = self.local_pos;
            self.local_pos = start + len;
            FrameBytes::from_wire_slice(&self.local_bytes[start..start + len])
        };
        self.shared.queued.fetch_sub(frame.as_ref().len(), Ordering::AcqRel);
        Some(Outbound::Frame(frame))
    }

    /// Next frame in order; `None` once every [`Outbox`] is dropped.
    pub async fn recv(&mut self) -> Option<Outbound> {
        std::future::poll_fn(|cx| {
            if self.shared.exceeded.load(Ordering::Acquire) {
                return std::task::Poll::Ready(Some(Outbound::Exceeded));
            }
            if let Some(item) = self.pop_local() {
                return std::task::Poll::Ready(Some(item));
            }
            if self.closed {
                return std::task::Poll::Ready(None);
            }
            self.local_bytes.clear();
            if self.local_bytes.capacity() > MAX_RETAIN_BYTES {
                self.local_bytes.shrink_to(MAX_RETAIN_BYTES);
            }
            self.local_pos = 0;
            {
                let mut q = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
                if self.shared.exceeded.load(Ordering::Acquire) {
                    return std::task::Poll::Ready(Some(Outbound::Exceeded));
                }
                if !q.lens.is_empty() {
                    std::mem::swap(&mut self.local_bytes, &mut q.bytes);
                    std::mem::swap(&mut self.local_lens, &mut q.lens);
                    std::mem::swap(&mut self.local_large, &mut q.large);
                    if q.closed {
                        self.closed = true;
                    }
                } else if q.closed {
                    self.closed = true;
                    return std::task::Poll::Ready(None);
                } else {
                    q.waiter = Some(cx.waker().clone());
                    return std::task::Poll::Pending;
                }
            }
            std::task::Poll::Ready(self.pop_local())
        })
        .await
    }

    /// Awaits and returns the next coalesced chunk of complete WebSocket frames
    /// (up to `max_bytes` of contiguous inline frames, or one large frame) for
    /// single-syscall socket writing.
    pub async fn recv_chunk(&mut self, max_bytes: usize) -> OutboundChunk<'_> {
        let ready = std::future::poll_fn(|cx| {
            if self.shared.exceeded.load(Ordering::Acquire) {
                return std::task::Poll::Ready(1u8);
            }
            if !self.local_lens.is_empty() {
                return std::task::Poll::Ready(2u8);
            }
            if self.closed {
                return std::task::Poll::Ready(0u8);
            }
            self.local_bytes.clear();
            if self.local_bytes.capacity() > MAX_RETAIN_BYTES {
                self.local_bytes.shrink_to(MAX_RETAIN_BYTES);
            }
            self.local_pos = 0;
            let mut q = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            if self.shared.exceeded.load(Ordering::Acquire) {
                return std::task::Poll::Ready(1u8);
            }
            if !q.lens.is_empty() {
                std::mem::swap(&mut self.local_bytes, &mut q.bytes);
                std::mem::swap(&mut self.local_lens, &mut q.lens);
                std::mem::swap(&mut self.local_large, &mut q.large);
                if q.closed {
                    self.closed = true;
                }
                std::task::Poll::Ready(2u8)
            } else if q.closed {
                self.closed = true;
                std::task::Poll::Ready(0u8)
            } else {
                q.waiter = Some(cx.waker().clone());
                std::task::Poll::Pending
            }
        })
        .await;

        match ready {
            0 => OutboundChunk::Closed,
            1 => OutboundChunk::Exceeded,
            _ => self.take_local_chunk(max_bytes),
        }
    }

    fn take_local_chunk(&mut self, max_bytes: usize) -> OutboundChunk<'_> {
        if self.local_lens.front() == Some(&LARGE_SENTINEL) {
            self.local_lens.pop_front();
            let frame = self.local_large.pop_front().expect("large sentinel matches large queue");
            self.shared.queued.fetch_sub(frame.as_ref().len(), Ordering::AcqRel);
            return OutboundChunk::Large(frame);
        }
        let start = self.local_pos;
        let mut total = 0usize;
        while let Some(&tag) = self.local_lens.front() {
            if tag == LARGE_SENTINEL {
                break;
            }
            let len = tag as usize;
            if total > 0 && total + len > max_bytes {
                break;
            }
            self.local_lens.pop_front();
            total += len;
        }
        self.local_pos = start + total;
        self.shared.queued.fetch_sub(total, Ordering::AcqRel);
        OutboundChunk::Bytes(&self.local_bytes[start..start + total])
    }

    /// Synchronous counterpart to [`OutboundRx::recv_chunk`]: returns the next
    /// coalesced chunk of complete frames without blocking or copying inline
    /// frames into `FrameBytes`.
    pub fn try_recv_chunk(&mut self, max_bytes: usize) -> Option<OutboundChunk<'_>> {
        if self.shared.exceeded.load(Ordering::Acquire) {
            return Some(OutboundChunk::Exceeded);
        }
        if !self.local_lens.is_empty() {
            return Some(self.take_local_chunk(max_bytes));
        }
        if self.closed {
            return Some(OutboundChunk::Closed);
        }
        if self.shared.queued.load(Ordering::Acquire) == 0 && self.shared.senders.load(Ordering::Acquire) > 0 {
            return None;
        }
        if !self.refill_local() {
            return self.closed.then_some(OutboundChunk::Closed);
        }
        Some(self.take_local_chunk(max_bytes))
    }

    /// Whether the budget was exceeded (the connection must close with 1008).
    pub fn is_exceeded(&self) -> bool {
        self.shared.exceeded.load(Ordering::Acquire)
    }

    /// Whether frames (or an exceeded marker) are queued waiting to be received.
    pub fn has_pending(&self) -> bool {
        !self.local_lens.is_empty()
            || self.shared.queued.load(Ordering::Acquire) > 0
            || self.shared.exceeded.load(Ordering::Acquire)
    }

    /// Next queued frame without waiting (tests, synchronous drivers).
    pub fn try_recv(&mut self) -> Option<Outbound> {
        if self.shared.exceeded.load(Ordering::Relaxed) {
            return Some(Outbound::Exceeded);
        }
        if let Some(item) = self.pop_local() {
            return Some(item);
        }
        if self.shared.queued.load(Ordering::Acquire) == 0 {
            return None;
        }
        if !self.refill_local() {
            return None;
        }
        self.pop_local()
    }
}

impl Sink for Outbox {
    fn send(&mut self, frame: OutFrame) {
        self.push(frame);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(len: usize) -> OutFrame {
        let mut f = OutFrame::with_capacity(len);
        f.payload().extend(std::iter::repeat_n(b'x', len));
        f
    }

    #[tokio::test]
    async fn budget_marks_exceeded_and_stops_queueing() {
        let (out, mut rx) = Outbox::channel(300);
        out.push(frame(100));
        out.push(frame(100));
        assert!(out.queued_bytes() > 200);
        out.push(frame(100)); // exceeds 300 with headers
        out.push(frame(1));
        assert!(matches!(rx.recv().await, Some(Outbound::Exceeded)));
    }

    #[tokio::test]
    async fn overflow_wakes_a_waiting_receiver() {
        let (out, mut rx) = Outbox::channel(50);
        let waiter = tokio::spawn(async move { rx.recv().await });
        tokio::task::yield_now().await;
        out.push(frame(100)); // larger than the whole budget
        let woke = tokio::time::timeout(std::time::Duration::from_secs(2), waiter).await;
        assert!(matches!(woke, Ok(Ok(Some(Outbound::Exceeded)))), "receiver must wake on overflow");
        drop(out);
    }

    #[tokio::test]
    async fn draining_releases_budget() {
        let (out, mut rx) = Outbox::channel(250);
        for _ in 0..10 {
            out.push(frame(100));
            assert!(matches!(rx.recv().await, Some(Outbound::Frame(_))));
        }
        assert_eq!(out.queued_bytes(), 0);
        assert!(!rx.has_pending());
        out.push(frame(10));
        assert!(rx.has_pending());
        assert!(matches!(rx.recv().await, Some(Outbound::Frame(_))));
        assert!(!rx.has_pending());
        drop(out);
        assert!(rx.recv().await.is_none());
    }

    #[test]
    fn try_recv_chunk_coalesces_inline_and_splits_large_frames() {
        let (out, mut rx) = Outbox::channel(DEFAULT_OUTBOUND_BUDGET);
        assert!(matches!(rx.try_recv_chunk(4096), None));
        out.push(frame(32));
        out.push(frame(48));
        out.push(frame(5000));
        out.push(frame(16));
        match rx.try_recv_chunk(64 * 1024) {
            Some(OutboundChunk::Bytes(b)) => assert_eq!(b.len(), (2 + 32) + (2 + 48)),
            _ => panic!("expected coalesced inline chunk"),
        }
        match rx.try_recv_chunk(64 * 1024) {
            Some(OutboundChunk::Large(f)) => assert_eq!(f.as_ref().len(), 4 + 5000),
            _ => panic!("expected large frame"),
        }
        match rx.try_recv_chunk(64 * 1024) {
            Some(OutboundChunk::Bytes(b)) => assert_eq!(b.len(), 2 + 16),
            _ => panic!("expected trailing inline chunk"),
        }
        assert!(rx.try_recv_chunk(64 * 1024).is_none());
        drop(out);
        assert!(matches!(rx.try_recv_chunk(64 * 1024), Some(OutboundChunk::Closed)));
    }
}
