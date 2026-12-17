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
    fn key(&self) -> SourceKey {
        match self {
            Self::Fixed(p) => SourceKey::Fixed(*p),
            Self::Signal(cell) => SourceKey::Signal(Rc::as_ptr(cell) as usize),
        }
    }

    fn priority(&self) -> WebTaskPriority {
        match self {
            Self::Fixed(p) => *p,
            Self::Signal(cell) => cell.get(),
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

/// The priority of fixed queue `i` (`fixed_index`).
const FIXED_PRIORITY: [WebTaskPriority; 3] =
    [WebTaskPriority::Background, WebTaskPriority::UserVisible, WebTaskPriority::UserBlocking];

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

struct Queue {
    source: WebPrioritySource,
    continuation: bool,
    /// Slot indices into `WebQueues::slots`. Canceled entries become tombstones
    /// (`slot.entry.is_none()`) and are skipped lazily from the front.
    entries: VecDeque<u32>,
    live_count: usize,
}

impl Queue {
    fn trim_front<'a, S>(&mut self, slots: &'a [Slot<S>]) -> Option<&'a Entry<S>> {
        trim_front(&mut self.entries, slots)
    }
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

pub(super) struct WebQueues<S> {
    slots: Vec<Slot<S>>,
    free: Vec<u32>,
    live_count: usize,
    fixed: FixedQueues,
    /// Active `TaskSignal` queues (typically 0–4 at a time): compact linear
    /// scan avoids SipHash overhead on push/remove/take_ready.
    signals: Vec<(QueueKey, Queue)>,
    /// Recycled `VecDeque` buffer from the last emptied signal queue.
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
            signals: Vec::new(),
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
        self.next_order = order.wrapping_add(1);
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
        } else {
            let key = (source.key(), continuation);
            if let Some((_, q)) = self.signals.iter_mut().find(|(k, _)| *k == key) {
                q.live_count += 1;
                q.entries.push_back(slot_idx);
            } else {
                let mut entries = self.spare_signal_entries.take().unwrap_or_default();
                entries.push_back(slot_idx);
                self.signals.push((key, Queue { source, continuation, entries, live_count: 1 }));
            }
        }
        (slot_idx, generation)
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
            SourceKey::Signal(_) => {
                if let Some(pos) = self.signals.iter().position(|(k, _)| *k == key) {
                    let q = &mut self.signals[pos].1;
                    q.live_count -= 1;
                    if q.live_count == 0 {
                        let (_, mut removed_q) = self.signals.swap_remove(pos);
                        if self.spare_signal_entries.is_none() && removed_q.entries.capacity() <= 4096 {
                            removed_q.entries.clear();
                            self.spare_signal_entries = Some(removed_q.entries);
                        }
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
        #[derive(Clone, Copy)]
        enum Best {
            Fixed(usize),
            Signal(usize),
        }

        let mut best_key: Option<(WebTaskPriority, bool, std::cmp::Reverse<u64>, Instant, Best)> = None;

        // Among the fixed queues the highest-ranked non-empty one wins
        // outright (their ranks are distinct).
        if let Some(i) = self.fixed.best() {
            let front = trim_front(&mut self.fixed.entries[i], &self.slots).expect("live entry in a masked queue");
            best_key =
                Some((FIXED_PRIORITY[i / 2], i % 2 == 1, std::cmp::Reverse(front.order), front.ready, Best::Fixed(i)));
        }

        if !self.signals.is_empty() {
            for (pos, (_, q)) in self.signals.iter_mut().enumerate() {
                let Some(front) = q.trim_front(&self.slots) else {
                    continue;
                };
                let cand_prio = q.source.priority();
                let cand_cont = q.continuation;
                let cand_order = std::cmp::Reverse(front.order);
                let replace = match best_key {
                    None => true,
                    Some((bp, bc, bo, _, _)) => (cand_prio, cand_cont, cand_order) > (bp, bc, bo),
                };
                if replace {
                    best_key = Some((cand_prio, cand_cont, cand_order, front.ready, Best::Signal(pos)));
                }
            }
        }

        let (prio, cont, _, front_ready, which) = best_key?;
        let resumes = cont && prio >= WebTaskPriority::UserVisible;
        if !resumes && ordinary.is_some_and(|at| at <= front_ready) {
            return None;
        }

        let slot_idx = match which {
            Best::Fixed(i) => {
                let idx = self.fixed.entries[i].pop_front()?;
                self.fixed.release(i);
                idx
            }
            Best::Signal(pos) => {
                let q = &mut self.signals[pos].1;
                let idx = q.entries.pop_front()?;
                q.live_count -= 1;
                if q.live_count == 0 {
                    let (_, mut removed_q) = self.signals.swap_remove(pos);
                    if self.spare_signal_entries.is_none() && removed_q.entries.capacity() <= 4096 {
                        removed_q.entries.clear();
                        self.spare_signal_entries = Some(removed_q.entries);
                    }
                }
                idx
            }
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
                let mut web = self.inner.web.borrow_mut();
                let slot = web.push(source, continuation, ambient, task, now);
                self.inner.web_len.set(web.len());
                slot
            };
            Box::new(move || {
                if let Some(inner) = weak.upgrade() {
                    let removed = {
                        let mut web = inner.web.borrow_mut();
                        let removed = web.remove(key, slot.0, slot.1);
                        inner.web_len.set(web.len());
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
                        let mut web = inner.web.borrow_mut();
                        let s = web.push(source.clone(), continuation, ambient, task, inner.stamp());
                        inner.web_len.set(web.len());
                        slot2.set(Some(s));
                    }
                })
                .0;
            Box::new(move || {
                if let Some(inner) = weak.upgrade() {
                    inner.remove_timer(timer);
                    inner.maybe_compact();
                    if let Some((slot_idx, generation)) = slot.get() {
                        let removed = {
                            let mut web = inner.web.borrow_mut();
                            let removed = web.remove(key, slot_idx, generation);
                            inner.web_len.set(web.len());
                            removed
                        };
                        drop(removed);
                    }
                }
            })
        }
    }
}
