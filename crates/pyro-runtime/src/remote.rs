//! Cross-thread posting: an inbox the posters push to under a mutex and the
//! loop takes in whole batches.
//!
//! Compared with an `mpsc` channel read one message at a time: the loop
//! takes everything posted so far with one lock (swapping its drained
//! buffer in), looks at the inbox only once it has run what it took, and
//! counts started tasks locally instead of with an atomic per task. A
//! poster writes to the wake pipe only when the loop sleeps and no other
//! poster has woken it yet, so a burst wakes the loop once.
use super::{LoopClosed, RemoteTask};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

/// A remote task with the time it was posted (its readiness time).
pub(super) type Stamped<S> = (Instant, RemoteTask<S>);

pub(super) struct Shared<S> {
    inbox: Mutex<Inbox<S>>,
    /// Tasks in the inbox, written under the lock: the loop's look before
    /// it takes the lock, and the sleeping loop's last check.
    queued: AtomicUsize,
    /// Tasks ever accepted (wrapping); the loop counts the ones it started.
    posted: AtomicUsize,
    /// Live senders: every handle, plus the loop's own until `close_remote`.
    senders: AtomicUsize,
    #[cfg(not(unix))]
    wake: std::sync::Condvar,
}

struct Inbox<S> {
    tasks: VecDeque<Stamped<S>>,
    /// The loop is gone: posts fail.
    closed: bool,
    /// The loop sleeps (or is about to) and nobody has woken it yet.
    sleeping: bool,
}

impl<S> Shared<S> {
    pub(super) fn new() -> Shared<S> {
        Shared {
            inbox: Mutex::new(Inbox { tasks: VecDeque::new(), closed: false, sleeping: false }),
            queued: AtomicUsize::new(0),
            posted: AtomicUsize::new(0),
            senders: AtomicUsize::new(1),
            #[cfg(not(unix))]
            wake: std::sync::Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inbox<S>> {
        // Nothing user-supplied runs under the lock; recover from poisoning anyway.
        self.inbox.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queues `task`; returns whether the poster must wake the loop.
    pub(super) fn post(&self, task: Stamped<S>) -> Result<bool, LoopClosed> {
        let mut inbox = self.lock();
        if inbox.closed {
            drop(inbox);
            // Dropped without the lock: its destructor may post again.
            drop(task);
            return Err(LoopClosed);
        }
        // Counted before it can be seen (the loop takes it under the lock).
        self.posted.fetch_add(1, Ordering::Relaxed);
        inbox.tasks.push_back(task);
        self.queued.store(inbox.tasks.len(), Ordering::Release);
        Ok(std::mem::take(&mut inbox.sleeping))
    }

    /// Moves every queued task to the end of `local`.
    #[inline]
    pub(super) fn take_into(&self, local: &mut VecDeque<Stamped<S>>) {
        if self.queued.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut inbox = self.lock();
        if local.is_empty() {
            // The loop's drained buffer goes back to the posters.
            std::mem::swap(local, &mut inbox.tasks);
        } else {
            local.append(&mut inbox.tasks);
        }
        self.queued.store(0, Ordering::Relaxed);
    }

    /// No sender is left and nothing is queued: nothing can arrive.
    pub(super) fn disconnected(&self) -> bool {
        // Senders first: a last sender's post happens before its drop.
        self.senders.load(Ordering::Acquire) == 0 && self.queued.load(Ordering::Acquire) == 0
    }

    pub(super) fn posted(&self) -> usize {
        self.posted.load(Ordering::Acquire)
    }

    pub(super) fn add_sender(&self) {
        self.senders.fetch_add(1, Ordering::Relaxed);
    }

    /// Returns whether that was the last sender.
    pub(super) fn drop_sender(&self) -> bool {
        let last = self.senders.fetch_sub(1, Ordering::AcqRel) == 1;
        #[cfg(not(unix))]
        if last {
            let _inbox = self.lock();
            self.wake.notify_all();
        }
        last
    }

    /// The loop is about to sleep: returns `false` if tasks are already
    /// queued (taking them into `local` under the same lock).
    /// Pairs with [`Shared::post`]: both look at the inbox under the lock,
    /// so either the poster sees `sleeping` or the loop sees the task.
    #[cfg(unix)]
    pub(super) fn begin_sleep(&self, local: &mut VecDeque<Stamped<S>>) -> bool {
        let mut inbox = self.lock();
        if !inbox.tasks.is_empty() {
            if local.is_empty() {
                std::mem::swap(local, &mut inbox.tasks);
            } else {
                local.append(&mut inbox.tasks);
            }
            self.queued.store(0, Ordering::Relaxed);
            return false;
        }
        inbox.sleeping = true;
        true
    }

    /// Leaves the sleeping state and takes any queued tasks into `local`
    /// under one lock acquisition.
    #[cfg(unix)]
    pub(super) fn end_sleep_and_take(&self, local: &mut VecDeque<Stamped<S>>) {
        let mut inbox = self.lock();
        inbox.sleeping = false;
        if !inbox.tasks.is_empty() {
            if local.is_empty() {
                std::mem::swap(local, &mut inbox.tasks);
            } else {
                local.append(&mut inbox.tasks);
            }
            self.queued.store(0, Ordering::Relaxed);
        }
    }

    /// Waits until a post, the last sender's drop or `wait`, taking any
    /// queued tasks into `local` under the same lock; returns whether a
    /// sender is left.
    #[cfg(not(unix))]
    pub(super) fn sleep(&self, wait: Option<std::time::Duration>, local: &mut VecDeque<Stamped<S>>) -> bool {
        let mut inbox = self.lock();
        if inbox.tasks.is_empty() && self.senders.load(Ordering::Acquire) != 0 {
            inbox.sleeping = true;
            inbox = match wait {
                Some(w) => self.wake.wait_timeout(inbox, w).unwrap_or_else(|e| e.into_inner()).0,
                None => self.wake.wait(inbox).unwrap_or_else(|e| e.into_inner()),
            };
            inbox.sleeping = false;
        }
        if !inbox.tasks.is_empty() {
            if local.is_empty() {
                std::mem::swap(local, &mut inbox.tasks);
            } else {
                local.append(&mut inbox.tasks);
            }
            self.queued.store(0, Ordering::Relaxed);
        }
        drop(inbox);
        self.senders.load(Ordering::Acquire) != 0
    }

    #[cfg(not(unix))]
    pub(super) fn notify(&self) {
        self.wake.notify_one();
    }

    /// The loop is gone: later posts fail; queued tasks are dropped.
    pub(super) fn close(&self) {
        let tasks = {
            let mut inbox = self.lock();
            inbox.closed = true;
            self.queued.store(0, Ordering::Relaxed);
            std::mem::take(&mut inbox.tasks)
        };
        drop(tasks);
    }
}
