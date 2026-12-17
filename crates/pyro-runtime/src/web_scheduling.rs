//! Prioritized Task Scheduling queues. A fixed priority or each mutable
//! TaskSignal has a FIFO task queue and a FIFO continuation queue
//! (`scheduler.yield()`) on the event loop. A continuation outranks tasks of
//! its own priority and is outranked by tasks of a higher one.
use super::{Cell, Instant, Rc, RefCell, Scheduler, Task, VecDeque};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum WebTaskPriority {
    Background,
    UserVisible,
    UserBlocking,
}

#[derive(Clone)]
pub enum WebPrioritySource {
    Fixed(WebTaskPriority),
    Signal(Rc<Cell<WebTaskPriority>>),
}

#[derive(Clone, Copy, Hash, Eq, PartialEq)]
enum SourceKey {
    Fixed(WebTaskPriority),
    Signal(usize),
}

/// A source's task queue or its continuation queue.
type QueueKey = (SourceKey, bool);

impl WebPrioritySource {
    #[inline]
    fn key(&self) -> SourceKey {
        match self {
            Self::Fixed(p) => SourceKey::Fixed(*p),
            Self::Signal(cell) => SourceKey::Signal(Rc::as_ptr(cell) as usize),
        }
    }

    #[inline]
    fn fixed_index(&self, continuation: bool) -> Option<usize> {
        match self {
            Self::Fixed(p) => Some((*p as usize) * 2 + usize::from(continuation)),
            Self::Signal(_) => None,
        }
    }
}

/// 56-bit FIFO order mask (supports > 7.2e16 tasks before wrap).
const ORDER_MASK: u64 = (1u64 << 56) - 1;
const CONT_BIT: u64 = 1u64 << 63;

#[inline]
fn pack_rank(prio_cont: u64, order: u64) -> u64 {
    ((prio_cont + 1) << 56) | ((!order) & ORDER_MASK)
}

struct Entry<S> {
    ready: Instant,
    order: u64,
    ambient: u64,
    task: Task<S>,
}

struct Slot<S> {
    generation: u32,
    entry: Option<Entry<S>>,
}

/// Drops canceled entries off the front; returns the first live one.
#[inline]
fn trim_front<'a, S>(entries: &mut VecDeque<u32>, slots: &'a [Slot<S>]) -> Option<&'a Entry<S>> {
    while let Some(&idx) = entries.front() {
        if let Some(entry) = slots[idx as usize].entry.as_ref() {
            return Some(entry);
        }
        entries.pop_front();
    }
    None
}

/// The six queues of the fixed priorities, indexed by `fixed_index`: higher
/// index, higher rank (priority, then continuation before task). A queue
/// keeps its buffer when it empties (a `postTask`/`yield` chain empties its
/// queue at every step), and `mask` has the bit of every queue that holds a
/// live entry, so the best one is its highest bit.
struct FixedQueues {
    entries: [VecDeque<u32>; 6],
    live: [u32; 6],
    mask: u8,
}

impl FixedQueues {
    fn new() -> Self {
        Self { entries: Default::default(), live: [0; 6], mask: 0 }
    }

    #[inline]
    fn push(&mut self, i: usize, slot: u32) {
        self.entries[i].push_back(slot);
        self.live[i] += 1;
        self.mask |= 1 << i;
    }

    /// One live entry of queue `i` left it (run or canceled).
    #[inline]
    fn release(&mut self, i: usize) {
        self.live[i] -= 1;
        if self.live[i] == 0 {
            // Only tombstones are left.
            self.entries[i].clear();
            self.mask &= !(1 << i);
        }
    }

    #[inline]
    fn best(&self) -> Option<usize> {
        (self.mask != 0).then(|| 7 - self.mask.leading_zeros() as usize)
    }
}

/// Compact 16-byte hot scan entry for an active signal queue.
/// Kept in a contiguous `Vec` so `take_ready` scans only 16 bytes + 1 priority byte per active signal.
#[derive(Clone, Copy)]
struct SignalScan {
    cell: *const Cell<WebTaskPriority>,
    /// Bit 63 = continuation flag; bits 0..56 = front entry's FIFO order.
    order_and_cont: u64,
}

struct SignalQueue {
    /// Retains the `Rc<Cell<WebTaskPriority>>` while this signal queue is non-empty,
    /// guaranteeing `SignalScan::cell` remains valid.
    _source: Rc<Cell<WebTaskPriority>>,
    key: (usize, bool),
    /// Inline front slot index (avoids `VecDeque` heap allocation for 1-element signal queues).
    head: u32,
    tail: Option<VecDeque<u32>>,
    live_count: usize,
}

/// Lightweight open-addressed hash table mapping `(signal_ptr, continuation) -> dense signal index`.
/// Avoids `std::collections::HashMap`'s SipHash overhead on pointer keys.
#[derive(Default)]
struct SignalMap {
    /// `(key_ptr, key_cont, value)` where `key_ptr == 0` is empty and `key_ptr == 1` is tombstone.
    entries: Vec<(usize, bool, u32)>,
    len: usize,
    tombstones: usize,
}

impl SignalMap {
    const EMPTY: usize = 0;
    const TOMBSTONE: usize = 1;

    #[inline]
    fn hash(ptr: usize, cont: bool) -> usize {
        // Fibonacci hashing on pointer + continuation bit.
        let x = (ptr as u64).wrapping_add(u64::from(cont)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        (x ^ (x >> 32)) as usize
    }

    #[inline]
    fn get(&self, ptr: usize, cont: bool) -> Option<u32> {
        let cap = self.entries.len();
        if cap == 0 {
            return None;
        }
        let mask = cap - 1;
        let mut idx = Self::hash(ptr, cont) & mask;
        loop {
            let (k, c, v) = self.entries[idx];
            if k == ptr && c == cont {
                return Some(v);
            }
            if k == Self::EMPTY {
                return None;
            }
            idx = (idx + 1) & mask;
        }
    }

    fn grow(&mut self) {
        let new_cap = if self.entries.is_empty() {
            16
        } else if self.len * 4 >= self.entries.len() * 3 {
            self.entries.len() * 2
        } else {
            // Rehash in place to clear tombstones without growing.
            self.entries.len()
        };
        let old = std::mem::replace(&mut self.entries, vec![(Self::EMPTY, false, 0); new_cap]);
        self.tombstones = 0;
        let mask = new_cap - 1;
        for (k, c, v) in old {
            if k > Self::TOMBSTONE {
                let mut idx = Self::hash(k, c) & mask;
                while self.entries[idx].0 != Self::EMPTY {
                    idx = (idx + 1) & mask;
                }
                self.entries[idx] = (k, c, v);
            }
        }
    }

    #[inline]
    fn insert(&mut self, ptr: usize, cont: bool, val: u32) {
        debug_assert!(ptr > Self::TOMBSTONE);
        if (self.len + self.tombstones + 1) * 4 >= self.entries.len() * 3 {
            self.grow();
        }
        let mask = self.entries.len() - 1;
        let mut idx = Self::hash(ptr, cont) & mask;
        let mut first_tombstone = None;
        loop {
            let (k, c, _) = self.entries[idx];
            if k == ptr && c == cont {
                self.entries[idx].2 = val;
                return;
            }
            if k == Self::TOMBSTONE && first_tombstone.is_none() {
                first_tombstone = Some(idx);
            } else if k == Self::EMPTY {
                let target = if let Some(t) = first_tombstone {
                    self.tombstones -= 1;
                    t
                } else {
                    idx
                };
                self.entries[target] = (ptr, cont, val);
                self.len += 1;
                return;
            }
            idx = (idx + 1) & mask;
        }
    }

    #[inline]
    fn update(&mut self, ptr: usize, cont: bool, val: u32) {
        let mask = self.entries.len() - 1;
        let mut idx = Self::hash(ptr, cont) & mask;
        loop {
            let (k, c, _) = self.entries[idx];
            if k == ptr && c == cont {
                self.entries[idx].2 = val;
                return;
            }
            debug_assert!(k != Self::EMPTY);
            idx = (idx + 1) & mask;
        }
    }

    #[inline]
    fn remove(&mut self, ptr: usize, cont: bool) -> Option<u32> {
        let cap = self.entries.len();
        if cap == 0 {
            return None;
        }
        let mask = cap - 1;
        let mut idx = Self::hash(ptr, cont) & mask;
        loop {
            let (k, c, v) = self.entries[idx];
            if k == ptr && c == cont {
                self.entries[idx] = (Self::TOMBSTONE, false, 0);
                self.len -= 1;
                self.tombstones += 1;
                return Some(v);
            }
            if k == Self::EMPTY {
                return None;
            }
            idx = (idx + 1) & mask;
        }
    }
}

pub(super) struct WebQueues<S> {
    slots: Vec<Slot<S>>,
    free: Vec<u32>,
    live_count: usize,
    fixed: FixedQueues,
    signal_scan: Vec<SignalScan>,
    signal_queues: Vec<Option<SignalQueue>>,
    signal_map: SignalMap,
    signal_live: usize,
    signal_cont_count: usize,
    signal_first_live: usize,
    /// True when live entries in `signal_scan` are in strictly increasing `order`,
    /// enabling O(1) early-exit on the first entry at max possible priority.
    signals_sorted: bool,
    /// Recycled `VecDeque` buffer from the last emptied multi-element signal queue.
    spare_signal_entries: Option<VecDeque<u32>>,
    next_order: u64,
}

impl<S> Default for WebQueues<S> {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
            live_count: 0,
            fixed: FixedQueues::new(),
            signal_scan: Vec::new(),
            signal_queues: Vec::new(),
            signal_map: SignalMap::default(),
            signal_live: 0,
            signal_cont_count: 0,
            signal_first_live: 0,
            signals_sorted: true,
            spare_signal_entries: None,
            next_order: 0,
        }
    }
}

impl<S> WebQueues<S> {
    fn push(
        &mut self,
        source: WebPrioritySource,
        continuation: bool,
        ambient: u64,
        task: Task<S>,
        now: Instant,
    ) -> (u32, u32) {
        let order = self.next_order;
        self.next_order = (order + 1) & ORDER_MASK;
        let entry = Entry { ready: now, order, ambient, task };
        let (slot_idx, generation) = match self.free.pop() {
            Some(idx) => {
                let slot = &mut self.slots[idx as usize];
                slot.entry = Some(entry);
                (idx, slot.generation)
            }
            None => {
                let idx = u32::try_from(self.slots.len()).expect("web task slot overflow");
                self.slots.push(Slot { generation: 0, entry: Some(entry) });
                (idx, 0)
            }
        };
        self.live_count += 1;
        if let Some(fixed_idx) = source.fixed_index(continuation) {
            self.fixed.push(fixed_idx, slot_idx);
        } else if let WebPrioritySource::Signal(cell) = source {
            let ptr = Rc::as_ptr(&cell) as usize;
            if let Some(sig_idx) = self.signal_map.get(ptr, continuation) {
                let q = self.signal_queues[sig_idx as usize].as_mut().expect("live signal queue");
                q.live_count += 1;
                let tail = q.tail.get_or_insert_with(|| self.spare_signal_entries.take().unwrap_or_default());
                tail.push_back(slot_idx);
            } else {
                let sig_idx = u32::try_from(self.signal_queues.len()).expect("signal queue overflow");
                let raw_cell = Rc::as_ptr(&cell);
                let order_and_cont = (if continuation { CONT_BIT } else { 0 }) | order;
                self.signal_scan.push(SignalScan { cell: raw_cell, order_and_cont });
                self.signal_queues.push(Some(SignalQueue {
                    _source: cell,
                    key: (ptr, continuation),
                    head: slot_idx,
                    tail: None,
                    live_count: 1,
                }));
                self.signal_map.insert(ptr, continuation, sig_idx);
                self.signal_live += 1;
                if continuation {
                    self.signal_cont_count += 1;
                }
            }
        }
        (slot_idx, generation)
    }

    fn compact_signals(&mut self) {
        let mut write = 0usize;
        for read in self.signal_first_live..self.signal_scan.len() {
            if !self.signal_scan[read].cell.is_null() {
                if write != read {
                    self.signal_scan[write] = self.signal_scan[read];
                    self.signal_queues[write] = self.signal_queues[read].take();
                    let key = self.signal_queues[write].as_ref().unwrap().key;
                    self.signal_map.update(key.0, key.1, write as u32);
                }
                write += 1;
            }
        }
        self.signal_scan.truncate(write);
        self.signal_queues.truncate(write);
        self.signal_first_live = 0;
    }

    fn remove_signal_queue(&mut self, sig_idx: usize) {
        let removed = self.signal_queues[sig_idx].take().expect("live signal queue");
        self.signal_scan[sig_idx].cell = std::ptr::null();
        self.signal_map.remove(removed.key.0, removed.key.1);
        self.signal_live -= 1;
        if removed.key.1 {
            self.signal_cont_count -= 1;
        }
        if let Some(mut tail) = removed.tail {
            if self.spare_signal_entries.is_none() && tail.capacity() <= 4096 {
                tail.clear();
                self.spare_signal_entries = Some(tail);
            }
        }
        if self.signal_live == 0 {
            self.signal_scan.clear();
            self.signal_queues.clear();
            self.signal_first_live = 0;
            self.signals_sorted = true;
        } else {
            if sig_idx == self.signal_first_live {
                while self.signal_first_live < self.signal_scan.len()
                    && self.signal_scan[self.signal_first_live].cell.is_null()
                {
                    self.signal_first_live += 1;
                }
            }
            if self.signal_scan.len() - self.signal_first_live > 2 * self.signal_live + 32 {
                self.compact_signals();
            }
        }
    }

    fn advance_signal_head(&mut self, sig_idx: usize) -> bool {
        let q = self.signal_queues[sig_idx].as_mut().expect("live signal queue");
        if let Some(tail) = q.tail.as_mut() {
            while let Some(next_slot) = tail.pop_front() {
                if let Some(entry) = self.slots[next_slot as usize].entry.as_ref() {
                    q.head = next_slot;
                    let cont_bit = self.signal_scan[sig_idx].order_and_cont & CONT_BIT;
                    self.signal_scan[sig_idx].order_and_cont = cont_bit | entry.order;
                    self.signals_sorted = false;
                    return true;
                }
            }
        }
        false
    }

    /// Cancels a queued task; returns it, to be dropped by the caller once
    /// the queues are no longer borrowed (its destructor may post).
    #[must_use]
    fn remove(&mut self, key: QueueKey, slot_idx: u32, generation: u32) -> Option<Task<S>> {
        let slot = self.slots.get_mut(slot_idx as usize)?;
        if slot.generation != generation {
            return None;
        }
        let entry = slot.entry.take()?;
        slot.generation = slot.generation.wrapping_add(1);
        self.free.push(slot_idx);
        self.live_count -= 1;

        match key.0 {
            SourceKey::Fixed(p) => {
                self.fixed.release((p as usize) * 2 + usize::from(key.1));
            }
            SourceKey::Signal(ptr) => {
                if let Some(sig_idx) = self.signal_map.get(ptr, key.1) {
                    let sig_idx = sig_idx as usize;
                    let q = self.signal_queues[sig_idx].as_mut().expect("live signal queue");
                    q.live_count -= 1;
                    if q.live_count == 0 {
                        self.remove_signal_queue(sig_idx);
                    } else if q.head == slot_idx && !self.advance_signal_head(sig_idx) {
                        self.remove_signal_queue(sig_idx);
                    }
                }
            }
        }
        Some(entry.task)
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        self.live_count
    }

    /// Compare the actual selected entry's readiness against ordinary
    /// sources, so a stream of new high-priority jobs cannot jump ahead of
    /// an already ready timer, network completion, or CDP task. A
    /// continuation of user-visible or higher priority resumes the task that
    /// yielded before ordinary work (Chrome: `yield()` from a timer resumes
    /// before the next ready timer).
    pub(super) fn take_ready(&mut self, ordinary: Option<Instant>) -> Option<(u64, Task<S>)> {
        if self.live_count == 0 {
            return None;
        }

        // Fast path: O(1) lookup of highest-priority non-empty fixed queue via bitmask.
        let mut best_fixed: usize = usize::MAX;
        let mut best_rank: u64 = 0;
        let mut best_prio_cont: u8 = 0;

        if let Some(i) = self.fixed.best() {
            let front = trim_front(&mut self.fixed.entries[i], &self.slots).expect("live entry in a masked queue");
            best_fixed = i;
            best_prio_cont = i as u8;
            best_rank = pack_rank(i as u64, front.order);
        }

        // Compact 16-byte scan over active signal queues (no HashMap, no VecDeque, no slab reads).
        // When `signals_sorted` is true, the first entry at max possible priority is provably optimal.
        let mut best_sig: usize = usize::MAX;
        if self.signal_live > 0 {
            let max_prio_cont: u64 = if self.signal_cont_count > 0 { 5 } else { 4 };
            let sorted = self.signals_sorted;
            let start = self.signal_first_live;
            let slice = &self.signal_scan[start..];
            for (offset, scan) in slice.iter().enumerate() {
                if scan.cell.is_null() {
                    continue;
                }
                // SAFETY: `self.signal_queues[start + offset]` owns an `Rc` keeping `scan.cell` live.
                let prio = unsafe { (*scan.cell).get() } as u64;
                let cont = scan.order_and_cont >> 63;
                let prio_cont = (prio << 1) | cont;
                let rank = pack_rank(prio_cont, scan.order_and_cont);
                if rank > best_rank {
                    best_rank = rank;
                    best_prio_cont = prio_cont as u8;
                    best_sig = start + offset;
                    if sorted && prio_cont == max_prio_cont {
                        break;
                    }
                }
            }
        }

        if best_rank == 0 {
            return None;
        }

        let resumes = (best_prio_cont & 1) != 0 && best_prio_cont >= ((WebTaskPriority::UserVisible as u8) << 1);
        let front_slot_idx = if best_sig != usize::MAX {
            self.signal_queues[best_sig].as_ref()?.head
        } else {
            *self.fixed.entries[best_fixed].front()?
        };

        if !resumes {
            let front_ready = self.slots[front_slot_idx as usize].entry.as_ref()?.ready;
            if ordinary.is_some_and(|at| at <= front_ready) {
                return None;
            }
        }

        let slot_idx = if best_sig != usize::MAX {
            let q = self.signal_queues[best_sig].as_mut()?;
            let idx = q.head;
            q.live_count -= 1;
            if q.live_count == 0 {
                self.remove_signal_queue(best_sig);
            } else if !self.advance_signal_head(best_sig) {
                self.remove_signal_queue(best_sig);
            }
            idx
        } else {
            let idx = self.fixed.entries[best_fixed].pop_front()?;
            self.fixed.release(best_fixed);
            idx
        };

        let slot = &mut self.slots[slot_idx as usize];
        let entry = slot.entry.take()?;
        slot.generation = slot.generation.wrapping_add(1);
        self.free.push(slot_idx);
        self.live_count -= 1;
        Some((entry.ambient, entry.task))
    }
}

impl<S: 'static> Scheduler<S> {
    /// Returns cancellation of both a delayed admission timer and a ready task.
    pub fn post_web_task(&self, source: WebPrioritySource, delay: Duration, task: Task<S>) -> Box<dyn FnOnce()> {
        self.post_web(source, false, delay, task)
    }

    /// Queues a `scheduler.yield()` continuation; returns its cancellation.
    pub fn post_web_continuation(&self, source: WebPrioritySource, task: Task<S>) -> Box<dyn FnOnce()> {
        self.post_web(source, true, Duration::ZERO, task)
    }

    fn post_web(
        &self,
        source: WebPrioritySource,
        continuation: bool,
        delay: Duration,
        task: Task<S>,
    ) -> Box<dyn FnOnce()> {
        let now = self.inner.stamp();
        if !delay.is_zero() && self.inner.virtual_now.get().unwrap_or(now).checked_add(delay).is_none() {
            // A valid WebIDL duration beyond this platform's clock range
            // cannot become ready. The owner can still abort the task.
            return Box::new(|| {});
        }
        let ambient = super::ambient();
        let key = (source.key(), continuation);
        let weak = Rc::downgrade(&self.inner);
        if delay.is_zero() {
            self.inner.scheduled.set(self.inner.scheduled.get() + 1);
            let slot = {
                let mut q = self.inner.queues.borrow_mut();
                let slot = q.web.push(source, continuation, ambient, task, now);
                self.inner.web_len.set(q.web.len());
                slot
            };
            Box::new(move || {
                if let Some(inner) = weak.upgrade() {
                    let removed = {
                        let mut q = inner.queues.borrow_mut();
                        let removed = q.web.remove(key, slot.0, slot.1);
                        inner.web_len.set(q.web.len());
                        removed
                    };
                    drop(removed);
                }
            })
        } else {
            let inner = weak.clone();
            let task = RefCell::new(Some(task));
            let slot = Rc::new(Cell::new(None));
            let slot2 = slot.clone();
            let timer = self
                .set_timer_at(delay, false, true, false, false, move |_| {
                    if let (Some(inner), Some(task)) = (inner.upgrade(), task.take()) {
                        let mut q = inner.queues.borrow_mut();
                        let s = q.web.push(source.clone(), continuation, ambient, task, inner.stamp());
                        inner.web_len.set(q.web.len());
                        slot2.set(Some(s));
                    }
                })
                .0;
            Box::new(move || {
                if let Some(inner) = weak.upgrade() {
                    inner.remove_timer(timer);
                    if let Some((slot_idx, generation)) = slot.get() {
                        let removed = {
                            let mut q = inner.queues.borrow_mut();
                            let removed = q.web.remove(key, slot_idx, generation);
                            inner.web_len.set(q.web.len());
                            removed
                        };
                        drop(removed);
                    }
                }
            })
        }
    }
}
