//! Prioritized Task Scheduling queues. A fixed priority or each mutable
//! TaskSignal has a FIFO task queue and a FIFO continuation queue
//! (`scheduler.yield()`) on the event loop. A continuation outranks tasks of
//! its own priority and is outranked by tasks of a higher one.
use super::{Cell, HashMap, Instant, Rc, RefCell, Scheduler, Task, VecDeque};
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
        while let Some(&idx) = self.entries.front() {
            if slots[idx as usize].entry.is_some() {
                return slots[idx as usize].entry.as_ref();
            }
            self.entries.pop_front();
        }
        None
    }
}

pub(super) struct WebQueues<S> {
    slots: Vec<Slot<S>>,
    free: Vec<u32>,
    live_count: usize,
    fixed: [Option<Queue>; 6],
    signals: HashMap<QueueKey, Queue>,
    next_order: u64,
}

impl<S> Default for WebQueues<S> {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
            live_count: 0,
            fixed: [None, None, None, None, None, None],
            signals: HashMap::new(),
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
            let q = self.fixed[fixed_idx].get_or_insert_with(|| Queue {
                source,
                continuation,
                entries: VecDeque::new(),
                live_count: 0,
            });
            q.live_count += 1;
            q.entries.push_back(slot_idx);
        } else {
            let key = (source.key(), continuation);
            let q = self.signals.entry(key).or_insert_with(|| Queue {
                source,
                continuation,
                entries: VecDeque::new(),
                live_count: 0,
            });
            q.live_count += 1;
            q.entries.push_back(slot_idx);
        }
        (slot_idx, generation)
    }

    fn remove(&mut self, key: QueueKey, slot_idx: u32, generation: u32) {
        let Some(slot) = self.slots.get_mut(slot_idx as usize) else {
            return;
        };
        if slot.generation != generation || slot.entry.is_none() {
            return;
        }
        slot.entry = None;
        slot.generation = slot.generation.wrapping_add(1);
        self.free.push(slot_idx);
        self.live_count -= 1;

        match key.0 {
            SourceKey::Fixed(p) => {
                let fixed_idx = (p as usize) * 2 + usize::from(key.1);
                if let Some(q) = &mut self.fixed[fixed_idx] {
                    q.live_count -= 1;
                    if q.live_count == 0 {
                        self.fixed[fixed_idx] = None;
                    }
                }
            }
            SourceKey::Signal(_) => {
                if let Some(q) = self.signals.get_mut(&key) {
                    q.live_count -= 1;
                    if q.live_count == 0 {
                        self.signals.remove(&key);
                    }
                }
            }
        }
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
            Signal(QueueKey),
        }

        let mut best_key: Option<(WebTaskPriority, bool, std::cmp::Reverse<u64>, Instant, Best)> = None;

        for (i, slot) in self.fixed.iter_mut().enumerate() {
            let Some(q) = slot.as_mut() else { continue };
            let Some(front) = q.trim_front(&self.slots) else {
                *slot = None;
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
                best_key = Some((cand_prio, cand_cont, cand_order, front.ready, Best::Fixed(i)));
            }
        }

        if !self.signals.is_empty() {
            for (&key, q) in self.signals.iter_mut() {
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
                    best_key = Some((cand_prio, cand_cont, cand_order, front.ready, Best::Signal(key)));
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
                let q = self.fixed[i].as_mut()?;
                let idx = q.entries.pop_front()?;
                q.live_count -= 1;
                if q.live_count == 0 {
                    self.fixed[i] = None;
                }
                idx
            }
            Best::Signal(key) => {
                let q = self.signals.get_mut(&key)?;
                let idx = q.entries.pop_front()?;
                q.live_count -= 1;
                if q.live_count == 0 {
                    self.signals.remove(&key);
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

    fn post_web(&self, source: WebPrioritySource, continuation: bool, delay: Duration, task: Task<S>) -> Box<dyn FnOnce()> {
        let now = Instant::now();
        if self.inner.virtual_now.get().unwrap_or(now).checked_add(delay).is_none() {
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
                    let mut web = inner.web.borrow_mut();
                    web.remove(key, slot.0, slot.1);
                    inner.web_len.set(web.len());
                }
            })
        } else {
            let inner = weak.clone();
            let task = RefCell::new(Some(task));
            let slot = Rc::new(Cell::new(None));
            let slot2 = slot.clone();
            let timer = self
                .set_timer_at(delay, false, true, false, move |_| {
                    if let (Some(inner), Some(task)) = (inner.upgrade(), task.take()) {
                        let mut web = inner.web.borrow_mut();
                        let s = web.push(source.clone(), continuation, ambient, task, Instant::now());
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
                        let mut web = inner.web.borrow_mut();
                        web.remove(key, slot_idx, generation);
                        inner.web_len.set(web.len());
                    }
                }
            })
        }
    }
}
