//! The timer deadlines: a min-heap of (deadline, sequence, timer).
//!
//! Shifting every deadline by the same amount (virtual time) keeps the heap
//! order, so it is done in place instead of `BinaryHeap`'s take-apart and
//! rebuild (3.3x faster over 50k timers). Pops go bottom-up (Floyd).
//! Binary: a 4-ary layout measured ~25% slower to pop over 300k timers on
//! an M1 Pro (more deadline comparisons per level outweighed the halved
//! depth).
use super::TimerId;
use std::time::{Duration, Instant};

pub(super) type Deadline = (Instant, u64, TimerId);

/// Children per node.
const ARITY: usize = 2;

#[derive(Default)]
pub(super) struct TimerHeap {
    v: Vec<Deadline>,
}

/// Earlier deadline first; the sequence (unique) keeps setting order on ties.
#[inline(always)]
fn less(a: &Deadline, b: &Deadline) -> bool {
    (a.0, a.1) < (b.0, b.1)
}

impl TimerHeap {
    #[inline]
    pub(super) fn len(&self) -> usize {
        self.v.len()
    }

    #[inline]
    pub(super) fn peek(&self) -> Option<&Deadline> {
        self.v.first()
    }

    pub(super) fn push(&mut self, d: Deadline) {
        self.v.push(d);
        self.sift_up(self.v.len() - 1);
    }

    pub(super) fn pop(&mut self) -> Option<Deadline> {
        let last = self.v.pop()?;
        if self.v.is_empty() {
            return Some(last);
        }
        let top = self.v[0];
        // Bottom-up: walk the hole down along the smaller child to a leaf
        // (no comparison with `last` on the way: it came from the bottom and
        // nearly always belongs there), then sift `last` up.
        let slice = self.v.as_mut_slice();
        let n = slice.len();
        let mut hole = 0;
        while 2 * hole + 2 < n {
            let left = 2 * hole + 1;
            let right = left + 1;
            let m = left + usize::from(less(&slice[right], &slice[left]));
            slice[hole] = slice[m];
            hole = m;
        }
        let left = 2 * hole + 1;
        if left < n {
            slice[hole] = slice[left];
            hole = left;
        }
        slice[hole] = last;
        self.sift_up(hole);
        Some(top)
    }

    /// Keeps the entries `keep` accepts.
    pub(super) fn retain(&mut self, keep: impl FnMut(&Deadline) -> bool) {
        self.v.retain(keep);
        self.heapify();
    }

    /// Every deadline `by` sooner (saturating at the clock's origin).
    pub(super) fn advance(&mut self, by: Duration) {
        let mut saturated = false;
        for d in &mut self.v {
            match d.0.checked_sub(by) {
                Some(at) => d.0 = at,
                None => saturated = true,
            }
        }
        // A deadline that could not move breaks the uniform shift.
        if saturated {
            self.heapify();
        }
    }

    /// Every deadline `by` later.
    pub(super) fn delay(&mut self, by: Duration) {
        for d in &mut self.v {
            d.0 += by;
        }
    }

    #[cfg(test)]
    pub(super) fn is_heap(&self) -> bool {
        (1..self.v.len()).all(|i| !less(&self.v[i], &self.v[(i - 1) / ARITY]))
    }

    fn heapify(&mut self) {
        let n = self.v.len();
        if n < 2 {
            return;
        }
        for i in (0..=(n - 2) / ARITY).rev() {
            self.sift_down(i);
        }
    }

    #[inline]
    fn sift_up(&mut self, mut i: usize) {
        let d = self.v[i];
        while i > 0 {
            let parent = (i - 1) / ARITY;
            if !less(&d, &self.v[parent]) {
                break;
            }
            self.v[i] = self.v[parent];
            i = parent;
        }
        self.v[i] = d;
    }

    #[inline]
    fn sift_down(&mut self, mut i: usize) {
        let slice = self.v.as_mut_slice();
        let n = slice.len();
        let d = slice[i];
        while 2 * i + 2 < n {
            let left = 2 * i + 1;
            let right = left + 1;
            let m = left + usize::from(less(&slice[right], &slice[left]));
            if !less(&slice[m], &d) {
                slice[i] = d;
                return;
            }
            slice[i] = slice[m];
            i = m;
        }
        let left = 2 * i + 1;
        if left < n && less(&slice[left], &d) {
            slice[i] = slice[left];
            i = left;
        }
        slice[i] = d;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pops in (deadline, sequence) order through pushes, pops, retains and
    /// shifts, matching a sorted reference.
    #[test]
    fn heap_pops_in_deadline_then_sequence_order() {
        let base = Instant::now();
        let mut h = TimerHeap::default();
        let mut reference: Vec<Deadline> = Vec::new();
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut rand = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for seq in 0..5000u64 {
            let d = (base + Duration::from_micros(rand() % 200), seq, TimerId(seq as u32));
            h.push(d);
            reference.push(d);
            if rand() % 3 == 0 {
                reference.sort_by_key(|d| (d.0, d.1));
                assert_eq!(h.pop(), Some(reference.remove(0)));
            }
        }
        assert!(h.is_heap());
        h.retain(|d| d.1 % 7 != 0);
        reference.retain(|d| d.1 % 7 != 0);
        h.delay(Duration::from_secs(1));
        h.advance(Duration::from_millis(500));
        for d in &mut reference {
            d.0 = d.0 + Duration::from_secs(1) - Duration::from_millis(500);
        }
        assert!(h.is_heap());
        reference.sort_by_key(|d| (d.0, d.1));
        assert_eq!(h.len(), reference.len());
        for d in reference {
            assert_eq!(h.pop(), Some(d));
        }
        assert_eq!(h.pop(), None);
    }
}
