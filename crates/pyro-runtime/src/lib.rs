//! Single-threaded event loop for a browser thread.
//!
//! * [`EventLoop<S>`] owns the queues and runs tasks with `&mut S` (the
//!   browser state owned by the thread).
//! * [`Scheduler<S>`] (`Rc`, `!Send`) posts tasks and timers from inside the
//!   thread, including from JavaScript callbacks that only have a realm.
//! * [`LoopHandle<S>`] (`Send + Clone`) posts tasks from other threads (network
//!   I/O, CDP socket) and wakes the loop; it fails cleanly once the loop is gone.
//!
//! Microtasks are drained by JavaScriptCore when the outermost API call
//! returns; after every task the loop calls [`LoopState::after_task`] (the
//! embedder's checkpoint: finalizer drain, observer delivery, ...).
//!
//! macOS, opt-in ([`EventLoop::enable_native_runloop_service`]): a loop that
//! owns a JavaScriptCore VM also runs one non-blocking pass of the thread's
//! `CFRunLoop` at a bounded interval, because JavaScriptCore binds a VM's
//! timers (GC activity callbacks, incremental sweeper, collector handoff,
//! deferred work) to the run loop of the thread that created the VM and
//! nothing else ever runs that loop. See [`native_runloop`].

mod web_scheduling;
pub use web_scheduling::{WebPrioritySource, WebTaskPriority};

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::mem::{ManuallyDrop, MaybeUninit};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Inline small-buffer storage capacity for tasks (fits most closures without heap allocation).
const INLINE_TASK_CAP: usize = 32;

#[repr(C, align(8))]
struct InlineBuf([MaybeUninit<u8>; INLINE_TASK_CAP]);

struct TaskVTable {
    call: unsafe fn(*mut u8, *mut ()),
    drop_fn: Option<unsafe fn(*mut u8)>,
}

/// Type-erased `FnOnce(&mut S)` with 32-byte inline storage (falls back to `Box` for larger closures).
/// Total size is 40 bytes (32B payload + 8B static vtable pointer).
struct InlineTask<S> {
    buf: InlineBuf,
    vtable: &'static TaskVTable,
    _marker: PhantomData<*mut S>,
}

impl<S> InlineTask<S> {
    #[inline]
    fn new<F: FnOnce(&mut S) + 'static>(f: F) -> Self {
        let mut buf = InlineBuf([MaybeUninit::uninit(); INLINE_TASK_CAP]);
        if std::mem::size_of::<F>() <= INLINE_TASK_CAP && std::mem::align_of::<F>() <= std::mem::align_of::<InlineBuf>() {
            unsafe fn call_inline<S, F: FnOnce(&mut S)>(ptr: *mut u8, state: *mut ()) {
                let f = unsafe { std::ptr::read(ptr.cast::<F>()) };
                f(unsafe { &mut *state.cast::<S>() });
            }
            unsafe fn drop_inline<F>(ptr: *mut u8) {
                unsafe { std::ptr::drop_in_place(ptr.cast::<F>()) };
            }
            struct VTableHolder<S, F>(PhantomData<(S, F)>);
            impl<S, F: FnOnce(&mut S) + 'static> VTableHolder<S, F> {
                const VTABLE: TaskVTable = TaskVTable {
                    call: call_inline::<S, F>,
                    drop_fn: if std::mem::needs_drop::<F>() {
                        Some(drop_inline::<F> as unsafe fn(*mut u8))
                    } else {
                        None
                    },
                };
            }
            // SAFETY: size and alignment of `F` fit inside `InlineBuf`.
            unsafe { std::ptr::write(buf.0.as_mut_ptr().cast::<F>(), f) };
            Self { buf, vtable: &VTableHolder::<S, F>::VTABLE, _marker: PhantomData }
        } else {
            unsafe fn call_boxed<S, F: FnOnce(&mut S)>(ptr: *mut u8, state: *mut ()) {
                let raw = unsafe { std::ptr::read(ptr.cast::<*mut F>()) };
                let f = unsafe { Box::from_raw(raw) };
                f(unsafe { &mut *state.cast::<S>() });
            }
            unsafe fn drop_boxed<F>(ptr: *mut u8) {
                let raw = unsafe { std::ptr::read(ptr.cast::<*mut F>()) };
                drop(unsafe { Box::from_raw(raw) });
            }
            struct VTableHolder<S, F>(PhantomData<(S, F)>);
            impl<S, F: FnOnce(&mut S) + 'static> VTableHolder<S, F> {
                const VTABLE: TaskVTable = TaskVTable {
                    call: call_boxed::<S, F>,
                    drop_fn: Some(drop_boxed::<F>),
                };
            }
            let raw = Box::into_raw(Box::new(f));
            // SAFETY: `*mut F` is 8 bytes aligned to 8, fits inside `InlineBuf`.
            unsafe { std::ptr::write(buf.0.as_mut_ptr().cast::<*mut F>(), raw) };
            Self { buf, vtable: &VTableHolder::<S, F>::VTABLE, _marker: PhantomData }
        }
    }

    #[inline]
    fn run(self, state: &mut S) {
        let mut this = ManuallyDrop::new(self);
        // SAFETY: `this.buf` holds the initialized closure (or box ptr); `ManuallyDrop` prevents double-drop.
        unsafe { (this.vtable.call)(this.buf.0.as_mut_ptr().cast::<u8>(), (state as *mut S).cast::<()>()) };
    }
}

impl<S> Drop for InlineTask<S> {
    fn drop(&mut self) {
        if let Some(drop_fn) = self.vtable.drop_fn {
            // SAFETY: task was never executed; `drop_fn` matches the stored representation.
            unsafe { drop_fn(self.buf.0.as_mut_ptr().cast::<u8>()) };
        }
    }
}

/// Timed waits of the loop. `std`'s `recv_timeout`/`park_timeout`/`sleep`
/// are kernel-coalesced on macOS: measured on macOS 27 (M1 Pro), a 16 ms
/// wait returned after 100-145 ms and a 100 ms wait after ~240 ms, while a
/// `poll(2)`/`kevent(2)` timeout returned within 2 ms of the request. Every
/// delayed timer, `requestAnimationFrame` and the scroll/debounce cadences
/// built on them inherited that lateness. The loop therefore sleeps in
/// `poll(2)` on a self-pipe that cross-thread posters write to.
#[cfg(unix)]
mod wake {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    /// Write end, shared by every [`super::LoopHandle`], and whether the
    /// loop is (about to be) asleep: posts write to the pipe only then.
    pub(super) struct Notifier(OwnedFd, Arc<AtomicBool>);
    /// Read end, owned by the loop. Once every notifier is gone the pipe
    /// reports POLLHUP for good, so later waits sleep on no descriptor.
    pub(super) struct Sleeper(OwnedFd, std::cell::Cell<bool>, Arc<AtomicBool>);

    pub(super) fn pair() -> std::io::Result<(Sleeper, Arc<Notifier>)> {
        let mut fds = [0i32; 2];
        // SAFETY: `fds` is a valid 2-element buffer for pipe(2).
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: pipe(2) returned two fresh descriptors we now own.
        let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        for fd in [&read, &write] {
            // SAFETY: valid descriptor; flags are plain ints.
            unsafe {
                let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
                if flags < 0 || libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
        }
        // A handle may post just as the loop (and the read end) goes away:
        // the write must fail with EPIPE, never raise SIGPIPE. Rust binaries
        // ignore SIGPIPE at startup; embedders may not, so pin it per fd.
        #[cfg(target_os = "macos")]
        // SAFETY: valid descriptor; F_SETNOSIGPIPE takes an int flag.
        if unsafe { libc::fcntl(write.as_raw_fd(), libc::F_SETNOSIGPIPE, 1) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let sleeping = Arc::new(AtomicBool::new(false));
        Ok((Sleeper(read, std::cell::Cell::new(false), sleeping.clone()), Arc::new(Notifier(write, sleeping))))
    }

    /// Rebind the existing descriptors so every already-cloned notifier uses
    /// the child's pipe. Replacing just the loop's Arc would strand handles.
    pub(super) unsafe fn reset_after_fork(sleeper: &Sleeper, notifier: &Notifier) -> std::io::Result<()> {
        let (fresh_read, fresh_write) = pair()?;
        for (source, target) in
            [(fresh_read.0.as_raw_fd(), sleeper.0.as_raw_fd()), (fresh_write.0.as_raw_fd(), notifier.0.as_raw_fd())]
        {
            // SAFETY: all descriptors are live; the caller has stopped posters.
            if unsafe { libc::dup2(source, target) } < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // dup2 clears the descriptor's close-on-exec flag.
            if unsafe { libc::fcntl(target, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        sleeper.1.set(false);
        sleeper.announce(false);
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn child_reset_isolates_existing_notifiers_from_parent_pipe() {
            let (sleeper, notifier) = pair().unwrap();
            let existing_handle = notifier.clone();
            // A duplicate retains the original kernel pipe, just as the parent's
            // descriptors do after fork. No fork from the threaded test harness.
            let parent_fd = unsafe { libc::dup(sleeper.0.as_raw_fd()) };
            assert!(parent_fd >= 0);
            let parent = unsafe { OwnedFd::from_raw_fd(parent_fd) };
            let parent_write_fd = unsafe { libc::dup(notifier.0.as_raw_fd()) };
            assert!(parent_write_fd >= 0);
            let _parent_write = unsafe { OwnedFd::from_raw_fd(parent_write_fd) };
            // SAFETY: no concurrent users can access these test-owned descriptors.
            unsafe { reset_after_fork(&sleeper, &notifier) }.unwrap();
            sleeper.announce(true);
            existing_handle.notify_if_sleeping();
            let mut byte = 0u8;
            assert_eq!(unsafe { libc::read(parent.as_raw_fd(), (&mut byte as *mut u8).cast(), 1) }, -1);
            assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EAGAIN));
            assert_eq!(unsafe { libc::read(sleeper.0.as_raw_fd(), (&mut byte as *mut u8).cast(), 1) }, 1);
        }
    }

    impl Notifier {
        /// Wakes the loop if it sleeps or is about to: called after the task
        /// is in the channel. Pairs with [`Sleeper::announce`] (both sides
        /// publish, fence, then read the other's state), so either this sees
        /// the flag or the loop sees the task before it blocks.
        /// Atomically clears the flag via `swap(false)` so a burst of concurrent
        /// posts while the loop is waking issues at most one `write(2)` syscall.
        #[inline]
        pub(super) fn notify_if_sleeping(&self) {
            std::sync::atomic::fence(Ordering::SeqCst);
            if self.1.load(Ordering::Relaxed) && self.1.swap(false, Ordering::AcqRel) {
                self.notify();
            }
        }

        /// Wakes the loop. A full pipe (EAGAIN) already holds a pending wake;
        /// EPIPE means the loop is gone and the channel send already failed
        /// or the task can never run; EINTR is retried. Anything else is a
        /// programming error (bad descriptor): surfaced in debug builds.
        pub(super) fn notify(&self) {
            loop {
                // SAFETY: one byte from a valid buffer to our descriptor.
                if unsafe { libc::write(self.0.as_raw_fd(), [1u8].as_ptr().cast(), 1) } == 1 {
                    return;
                }
                let err = std::io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::EAGAIN) | Some(libc::EPIPE) => return,
                    _ => {
                        debug_assert!(false, "event loop wake pipe write failed: {err}");
                        return;
                    }
                }
            }
        }
    }

    impl Sleeper {
        /// Marks the loop as going to sleep (`true`, before its last check of
        /// the task channel) or awake again (`false`).
        pub(super) fn announce(&self, sleeping: bool) {
            self.2.store(sleeping, Ordering::SeqCst);
            if sleeping {
                std::sync::atomic::fence(Ordering::SeqCst);
            }
        }

        /// Sleeps until `wait` elapses (forever when `None`) or a notifier
        /// writes or every notifier is gone. When `watch_pipe` is false, does
        /// not poll the wake pipe (all senders are already gone).
        pub(super) fn sleep(&self, wait: Option<Duration>, watch: Option<&super::FdWatch>, watch_pipe: bool) -> bool {
            // poll(2) counts whole milliseconds: round up so the loop never
            // wakes before a deadline and spins.
            let timeout = match wait {
                None => -1,
                Some(w) => {
                    i32::try_from(w.as_millis() + u128::from(w.subsec_nanos() % 1_000_000 != 0)).unwrap_or(i32::MAX)
                }
            };
            // Not while the owner has yet to hear of the last wake: a readable
            // descriptor (or one closed at the other end) stays ready and would
            // spin poll(2) until `take_ready()`.
            let watched = watch.filter(|w| !w.ready.get()).and_then(|w| {
                let events =
                    (if w.read.get() { libc::POLLIN } else { 0 }) | (if w.write.get() { libc::POLLOUT } else { 0 });
                (events != 0).then(|| libc::pollfd { fd: w.fd, events, revents: 0 })
            });
            let mut fds = [libc::pollfd { fd: self.0.as_raw_fd(), events: libc::POLLIN, revents: 0 }; 7];
            let pipe_watched = watch_pipe && !self.1.get();
            let mut nfds = 0;
            if pipe_watched {
                nfds += 1;
            }
            let first_watched = nfds;
            if let Some(w) = watched {
                fds[nfds] = w;
                nfds += 1;
            }
            // Not while the owner has yet to hear of the last wake: one that
            // is closed at the other end stays ready.
            let also = watch.filter(|w| !w.ready.get()).map_or([-1; 5], |w| w.also.get());
            for fd in also.into_iter().filter(|fd| *fd >= 0) {
                fds[nfds] = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                nfds += 1;
            }
            if nfds == 0 {
                // No notifier and no descriptor: a plain timed wait (still
                // poll(2), which is not coalesced). `None` would block forever:
                // callers never pass it once every sender is gone.
                // SAFETY: zero descriptors; poll only sleeps.
                unsafe { libc::poll(std::ptr::null_mut(), 0, timeout.max(0)) };
                return false;
            }
            // SAFETY: `nfds` initialized pollfds.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), nfds as libc::nfds_t, timeout) };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                // EINTR: the caller recomputes its wait and polls again.
                debug_assert!(err.raw_os_error() == Some(libc::EINTR), "event loop wake pipe poll failed: {err}");
                return pipe_watched;
            }
            if let Some(w) = watch {
                if fds[first_watched..nfds].iter().any(|fd| fd.revents != 0) {
                    w.ready.set(true);
                }
            }
            if !pipe_watched {
                return false;
            }
            let pipe = fds[0];
            if pipe.revents == 0 {
                return true;
            }
            // Drain pending wake bytes. A short read (< buf.len()) means the
            // pipe is already empty, avoiding a redundant EAGAIN read(2) syscall.
            let mut buf = [0u8; 64];
            loop {
                // SAFETY: valid buffer and descriptor; non-blocking read.
                let got = unsafe { libc::read(self.0.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                if got > 0 {
                    if (got as usize) < buf.len() {
                        break;
                    }
                    continue;
                }
                if got == 0 {
                    break; // write end closed: POLLHUP below records it
                }
                let err = std::io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::EAGAIN) => break,
                    _ => {
                        debug_assert!(false, "event loop wake pipe read failed: {err}");
                        break;
                    }
                }
            }
            if pipe.revents & libc::POLLHUP != 0 {
                self.1.set(true);
                return false;
            }
            true
        }
    }
}

/// Bounded service of the thread's native run loop (macOS, opt-in).
///
/// Policy: at most one non-blocking `CFRunLoopRunInMode(default, 0, true)`
/// pass becomes due `max_idle` after the previous pass *completed* (a single
/// monotonic deadline; wakes for other reasons never move it, so frequent
/// pipe or timer wakes cannot starve it). The loop checks the deadline after
/// every completed task and after every wait, and shortens its idle wait to
/// the remaining time, so service also progresses while ready work keeps the
/// loop from sleeping. After every actual pass the loop calls
/// [`LoopState::after_native_runloop_pass`] exactly once.
///
/// Costs, stated: up to `1 / max_idle` idle wakes per second per opted-in
/// loop (4/s at the 250 ms default used by pyro-browser); a pass runs its
/// callbacks to completion (GC sweep slices of ~10 ms were observed, single
/// passes up to 60 ms), and the next task after such a pass is delayed by
/// that time. The deadline sets *eligibility* for a pass; it is not a timer
/// delivery guarantee under long tasks or OS scheduling. The precision of
/// pyro-runtime timers and remote wakes is unchanged: the wait primitive is
/// still `poll(2)` and is only ever shortened.
#[cfg(target_os = "macos")]
mod native_runloop {
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source_handled: u8) -> i32;
    }

    pub(super) struct Service {
        max_idle: Duration,
        next_due: Instant,
        /// Completed passes (tests assert one safe point per pass).
        pub(super) passes: u64,
    }

    impl Service {
        /// `max_idle` must be positive and representable as an `Instant`
        /// offset from now; both are validated here, at the capability boundary.
        pub(super) fn new(max_idle: Duration) -> Service {
            assert!(max_idle > Duration::ZERO, "native run-loop service interval must be positive");
            let next_due =
                Instant::now().checked_add(max_idle).expect("native run-loop service interval overflows Instant");
            Service { max_idle, next_due, passes: 0 }
        }

        pub(super) fn due(&self, now: Instant) -> bool {
            now >= self.next_due
        }

        /// Time until the next pass is due (zero when it already is).
        pub(super) fn remaining(&self, now: Instant) -> Duration {
            self.next_due.saturating_duration_since(now)
        }

        /// One non-blocking pass; the next one is due `max_idle` after this
        /// one completed. Call only between tasks on the owning thread.
        pub(super) fn pass(&mut self) {
            // SAFETY: CoreFoundation call on the current thread's own loop;
            // timeout zero never blocks on CF timing. No task is running and
            // no JavaScriptCore API call of this thread is on the stack.
            unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.0, 1) };
            self.passes += 1;
            self.next_due = Instant::now().checked_add(self.max_idle).expect("validated by Service::new");
        }
    }
}

/// HTML task sources (informational today; kept for ordering policies).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskSource {
    DomManipulation,
    UserInteraction,
    Networking,
    Navigation,
    Timer,
    Remote,
    Internal,
}

pub type Task<S> = Box<dyn FnOnce(&mut S)>;
pub type RemoteTask<S> = Box<dyn FnOnce(&mut S) + Send>;

/// Hooks the loop calls on the state between tasks.
pub trait LoopState {
    /// Called after every task (checkpoint for embedder work).
    fn after_task(&mut self) {}

    /// Called after every task's own work (script and callbacks, not the
    /// checkpoint of [`LoopState::after_task`]) with the wall-clock instants
    /// it started and ended at: long task timing.
    fn task_finished(&mut self, _start: Instant, _end: Instant) {}

    /// Whether [`LoopState::task_finished`] needs a wall-clock `end` instant.
    /// Defaults to `true` for compatibility; embedders whose `task_finished` is
    /// a no-op (or currently disabled) can return `false` to skip the post-task
    /// clock read.
    fn wants_task_timing(&self) -> bool {
        true
    }

    /// Called exactly once after every native run-loop pass (macOS, opted-in
    /// loops only): callbacks of that loop may have finalized objects or run
    /// host JavaScript, so this is the same safe point as
    /// [`LoopState::after_task`] by default.
    fn after_native_runloop_pass(&mut self) {
        self.after_task();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TimerId(pub u32);

enum TimerAction<S> {
    OneShot(InlineTask<S>),
    Repeating(Rc<dyn Fn(&mut S)>),
}

struct Timer<S> {
    action: TimerAction<S>,
    interval: Option<Duration>,
    ambient: u64,
    /// Task-source bookkeeping for `blocks_completion` style queries.
    keeps_alive: bool,
    is_frame: bool,
}

struct TimerSlot<S> {
    generation: u32,
    entry: Option<Timer<S>>,
}

enum FiredTimer<S> {
    OneShot { task: InlineTask<S>, ambient: u64, is_frame: bool },
    Repeating { task: Rc<dyn Fn(&mut S)>, ambient: u64, interval: Duration, is_frame: bool },
}

struct TimerSlab<S> {
    slots: Vec<TimerSlot<S>>,
    free: Vec<u32>,
    live_len: usize,
}

impl<S> Default for TimerSlab<S> {
    fn default() -> Self {
        Self { slots: Vec::new(), free: Vec::new(), live_len: 0 }
    }
}

impl<S> TimerSlab<S> {
    const IDX_MASK: u32 = 0xF_FFFF;
    const GEN_SHIFT: u32 = 20;
    const MAX_GEN: u32 = 0xFFF;

    #[inline]
    fn pack(idx: u32, generation: u32) -> TimerId {
        TimerId((generation << Self::GEN_SHIFT) | idx)
    }

    #[inline]
    fn unpack(id: TimerId) -> (usize, u32) {
        ((id.0 & Self::IDX_MASK) as usize, id.0 >> Self::GEN_SHIFT)
    }

    #[inline]
    fn next_gen(generation: u32) -> u32 {
        if generation >= Self::MAX_GEN { 1 } else { generation + 1 }
    }

    #[inline]
    fn insert(&mut self, timer: Timer<S>) -> TimerId {
        self.live_len += 1;
        if let Some(idx) = self.free.pop() {
            let slot = &mut self.slots[idx as usize];
            slot.entry = Some(timer);
            Self::pack(idx, slot.generation)
        } else {
            let idx = u32::try_from(self.slots.len()).expect("timer slab overflow");
            assert!(idx <= Self::IDX_MASK, "too many simultaneous timers");
            self.slots.push(TimerSlot { generation: 1, entry: Some(timer) });
            Self::pack(idx, 1)
        }
    }

    #[inline]
    fn is_live(&self, id: TimerId) -> bool {
        let (idx, generation) = Self::unpack(id);
        self.slots.get(idx).is_some_and(|s| s.generation == generation && s.entry.is_some())
    }

    #[inline]
    fn remove(&mut self, id: TimerId) -> Option<Timer<S>> {
        let (idx, generation) = Self::unpack(id);
        let slot = self.slots.get_mut(idx)?;
        if slot.generation != generation {
            return None;
        }
        let timer = slot.entry.take()?;
        slot.generation = Self::next_gen(slot.generation);
        self.free.push(idx as u32);
        self.live_len -= 1;
        Some(timer)
    }

    /// Removes one-shot timers in a single lookup (no `Rc::clone`), or clones
    /// the task for repeating timers. Returns `(fired, decremented_keepalive)`.
    #[inline]
    fn take_for_fire(&mut self, id: TimerId) -> Option<(FiredTimer<S>, bool)> {
        let (idx, generation) = Self::unpack(id);
        let slot = self.slots.get_mut(idx)?;
        if slot.generation != generation {
            return None;
        }
        let entry = slot.entry.as_ref()?;
        if let Some(interval) = entry.interval {
            let TimerAction::Repeating(ref task) = entry.action else { unreachable!() };
            let fired = FiredTimer::Repeating {
                task: task.clone(),
                ambient: entry.ambient,
                interval,
                is_frame: entry.is_frame,
            };
            Some((fired, false))
        } else {
            let timer = slot.entry.take()?;
            slot.generation = Self::next_gen(slot.generation);
            self.free.push(idx as u32);
            self.live_len -= 1;
            let TimerAction::OneShot(task) = timer.action else { unreachable!() };
            Some((
                FiredTimer::OneShot { task, ambient: timer.ambient, is_frame: timer.is_frame },
                timer.keeps_alive,
            ))
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.live_len
    }
}

#[derive(Clone, Copy)]
struct HeapEntry {
    stored_ns: i64,
    seq: u64,
    id: TimerId,
}

impl HeapEntry {
    #[inline]
    fn lt(self, other: Self) -> bool {
        (self.stored_ns, self.seq) < (other.stored_ns, other.seq)
    }
}

/// Compact 4-ary min-heap with lazy tombstone deletion on `clear_timer` and
/// bulk Floyd-heapify compaction when tombstones dominate.
struct TimerHeap {
    entries: Vec<HeapEntry>,
}

impl Default for TimerHeap {
    fn default() -> Self {
        Self { entries: Vec::new() }
    }
}

impl TimerHeap {
    #[inline]
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    fn peek(&self) -> Option<HeapEntry> {
        self.entries.first().copied()
    }

    #[inline]
    fn push(&mut self, entry: HeapEntry) {
        let pos = self.entries.len();
        self.entries.push(entry);
        self.sift_up(pos);
    }

    #[inline]
    fn pop(&mut self) -> Option<HeapEntry> {
        if self.entries.is_empty() {
            return None;
        }
        let top = self.entries.swap_remove(0);
        if !self.entries.is_empty() {
            self.sift_down(0);
        }
        Some(top)
    }

    fn retain_live<S>(&mut self, timers: &TimerSlab<S>) {
        self.entries.retain(|e| timers.is_live(e.id));
        let len = self.entries.len();
        if len > 1 {
            let mut i = (len - 2) >> 2;
            loop {
                self.sift_down(i);
                if i == 0 {
                    break;
                }
                i -= 1;
            }
        }
    }

    #[inline]
    fn sift_up(&mut self, mut pos: usize) {
        let entry = self.entries[pos];
        while pos > 0 {
            let parent = (pos - 1) >> 2;
            let p_entry = self.entries[parent];
            if !entry.lt(p_entry) {
                break;
            }
            self.entries[pos] = p_entry;
            pos = parent;
        }
        self.entries[pos] = entry;
    }

    #[inline]
    fn sift_down(&mut self, mut pos: usize) {
        let len = self.entries.len();
        let entry = self.entries[pos];
        loop {
            let first = (pos << 2) + 1;
            if first >= len {
                break;
            }
            let end = (first + 4).min(len);
            let mut best = first;
            let mut best_entry = self.entries[first];
            let mut c = first + 1;
            while c < end {
                let cand = self.entries[c];
                if cand.lt(best_entry) {
                    best = c;
                    best_entry = cand;
                }
                c += 1;
            }
            if !best_entry.lt(entry) {
                break;
            }
            self.entries[pos] = best_entry;
            pos = best;
        }
        self.entries[pos] = entry;
    }
}

struct Queues<S> {
    /// Local tasks with their ambient attribution and readiness time.
    tasks: VecDeque<(u64, Instant, TaskSource, InlineTask<S>)>,
    web: web_scheduling::WebQueues<S>,
    /// O(1) FIFO queue for zero-delay one-shot non-frame timers: `(stored_ns, seq, id)`.
    zero_timers: VecDeque<(i64, u64, TimerId)>,
    heap: TimerHeap,
    timers: TimerSlab<S>,
    /// Idle timers ([`Scheduler::set_idle_timer`]) in the order they were
    /// set; cleared ones stay until they reach the front.
    idle: VecDeque<TimerId>,
    /// Frame timers ([`Scheduler::set_frame_timer`]) not run yet: shifted
    /// deadline, timer and the time the loop leaves to other work after a frame.
    frames: Vec<(i64, TimerId, Duration)>,
}

impl<S> Default for Queues<S> {
    fn default() -> Self {
        Self {
            tasks: VecDeque::new(),
            web: web_scheduling::WebQueues::default(),
            zero_timers: VecDeque::new(),
            heap: TimerHeap::default(),
            timers: TimerSlab::default(),
            idle: VecDeque::new(),
            frames: Vec::new(),
        }
    }
}

impl<S> Queues<S> {
    #[inline]
    fn trim_zero_front(&mut self) {
        while let Some(&(_, _, id)) = self.zero_timers.front() {
            if self.timers.is_live(id) {
                break;
            }
            self.zero_timers.pop_front();
        }
    }

    #[inline]
    fn clean_heap_top(&mut self) {
        while let Some(he) = self.heap.peek() {
            if self.timers.is_live(he.id) {
                break;
            }
            self.heap.pop();
        }
    }

    /// Returns `(stored_ns, seq, id, from_zero)` of the earliest live timer.
    #[inline]
    fn peek_next_timer(&mut self) -> Option<(i64, u64, TimerId, bool)> {
        if !self.zero_timers.is_empty() {
            self.trim_zero_front();
        }
        if !self.heap.is_empty() {
            self.clean_heap_top();
        }
        let z = self.zero_timers.front().copied();
        let h = self.heap.peek();
        match (z, h) {
            (Some((z_ns, z_seq, z_id)), Some(he)) => {
                if (z_ns, z_seq) <= (he.stored_ns, he.seq) {
                    Some((z_ns, z_seq, z_id, true))
                } else {
                    Some((he.stored_ns, he.seq, he.id, false))
                }
            }
            (Some((z_ns, z_seq, z_id)), None) => Some((z_ns, z_seq, z_id, true)),
            (None, Some(he)) => Some((he.stored_ns, he.seq, he.id, false)),
            (None, None) => None,
        }
    }

    #[inline]
    fn min_frame_stored_ns(&self) -> i64 {
        self.frames.iter().map(|(ns, _, _)| *ns).min().unwrap_or(i64::MAX)
    }

    fn remove_frame(&mut self, id: TimerId) -> i64 {
        if let Some(pos) = self.frames.iter().position(|(_, f, _)| *f == id) {
            self.frames.swap_remove(pos);
        }
        self.min_frame_stored_ns()
    }
}

struct Inner<S> {
    queues: RefCell<Queues<S>>,
    web_len: Cell<usize>,
    seq: Cell<u64>,
    /// Tasks posted from this thread and timers set, ever ([`Scheduler::scheduled`]).
    scheduled: Cell<u64>,
    stop: Cell<bool>,
    /// Live timers with `keeps_alive` (kept in sync with `timers`).
    keepalive: Cell<usize>,
    /// Remote tasks posted and not started yet, shared with the handles.
    remote_pending: Arc<AtomicUsize>,
    /// Virtual time ([`Scheduler::set_virtual_now`]): the instant delayed
    /// timers count from instead of the real time.
    virtual_now: Cell<Option<Instant>>,
    /// Loop creation instant used as epoch for compact signed `i64` ns deadlines.
    origin: Instant,
    /// O(1) virtual-time shift for `advance_timers` (+) / `delay_timers` (-).
    /// Effective deadline of a stored deadline `s` is `s - clock_shift_ns`.
    clock_shift_ns: Cell<i64>,
    /// Minimum shifted deadline of any pending frame timer (`i64::MAX` if none).
    next_frame_at_ns: Cell<i64>,
    /// When the last frame timer finished and how long it ran.
    frame_ran: Cell<Option<(Instant, Duration)>>,
}

impl<S> Inner<S> {
    #[inline]
    fn instant_to_raw_ns(&self, t: Instant) -> i64 {
        if t >= self.origin {
            i64::try_from(t.duration_since(self.origin).as_nanos()).unwrap_or(i64::MAX)
        } else {
            -(i64::try_from(self.origin.duration_since(t).as_nanos()).unwrap_or(i64::MAX))
        }
    }

    #[inline]
    fn raw_ns_to_instant(&self, ns: i64) -> Instant {
        if ns >= 0 {
            self.origin.checked_add(Duration::from_nanos(ns as u64)).unwrap_or(self.origin)
        } else {
            self.origin.checked_sub(Duration::from_nanos(ns.unsigned_abs())).unwrap_or(self.origin)
        }
    }

    #[inline]
    fn instant_to_stored_ns(&self, t: Instant) -> i64 {
        self.instant_to_raw_ns(t).saturating_add(self.clock_shift_ns.get())
    }

    #[inline]
    fn stored_ns_to_instant(&self, stored_ns: i64) -> Instant {
        self.raw_ns_to_instant(stored_ns.saturating_sub(self.clock_shift_ns.get()))
    }

    /// Removes a timer by `id` from the slab (O(1) lazy tombstone in heap,
    /// compacted in bulk when tombstones dominate) and frame list.
    #[inline]
    fn remove_timer(&self, id: TimerId) -> bool {
        let mut q = self.queues.borrow_mut();
        let q = &mut *q;
        let Some(t) = q.timers.remove(id) else {
            return false;
        };
        if t.keeps_alive {
            self.keepalive.set(self.keepalive.get() - 1);
        }
        if t.is_frame {
            let next_ns = q.remove_frame(id);
            self.next_frame_at_ns.set(next_ns);
        }
        if q.heap.len() > 2 * q.timers.len() + 64 {
            q.heap.retain_live(&q.timers);
        }
        true
    }
}

/// In-thread scheduling handle.
pub struct Scheduler<S> {
    inner: Rc<Inner<S>>,
}

impl<S> Clone for Scheduler<S> {
    fn clone(&self) -> Self {
        Scheduler { inner: self.inner.clone() }
    }
}

impl<S: 'static> Scheduler<S> {
    #[inline]
    pub fn post(&self, source: TaskSource, task: impl FnOnce(&mut S) + 'static) {
        self.inner.scheduled.set(self.inner.scheduled.get() + 1);
        self.inner.queues.borrow_mut().tasks.push_back((ambient(), Instant::now(), source, InlineTask::new(task)));
    }

    /// How many tasks this thread has posted and timers (idle ones included)
    /// it has set so far. Two equal readings mean the code that ran between
    /// them scheduled nothing on this loop; tasks posted from other threads
    /// (a response on its way) are not counted.
    pub fn scheduled(&self) -> u64 {
        self.inner.scheduled.get()
    }

    /// Schedules `task` after `delay` (repeating every `delay` if `repeat`).
    /// `keeps_alive = false` marks timers that should not keep
    /// [`EventLoop::run_until_idle`] running (e.g. long polling intervals).
    pub fn set_timer(
        &self,
        delay: Duration,
        repeat: bool,
        keeps_alive: bool,
        task: impl Fn(&mut S) + 'static,
    ) -> TimerId {
        self.set_timer_at(delay, repeat, keeps_alive, true, task).0
    }

    /// A one-shot timer for a rendering opportunity (an animation frame).
    /// Once due it runs before every other ready task and timer, whatever
    /// became ready first: HTML updates the rendering between tasks, however
    /// many are waiting, so a page whose timers are always behind still gets
    /// its frames on time (and a client waiting for a frame its answer).
    /// After a frame the loop leaves other ready work as long as the frame
    /// took (`delay` at least) before the next one may run ahead again, so a
    /// chain of frames, each longer than the interval, has half of the thread
    /// at most and cannot starve tasks; until then (and under virtual time)
    /// the timer takes its turn by deadline like any other.
    pub fn set_frame_timer(&self, delay: Duration, keeps_alive: bool, task: impl Fn(&mut S) + 'static) -> TimerId {
        // (A frame timer is no task of whoever asked for the frame: the callbacks it runs carry their own
        // attribution, see `ambient`.)
        self.inner.scheduled.set(self.inner.scheduled.get() + 1);
        let base = match self.inner.virtual_now.get() {
            Some(now) if !delay.is_zero() => now,
            _ => Instant::now(),
        };
        let stored_ns = self.inner.instant_to_stored_ns(base + delay);
        let seq = self.inner.seq.get();
        self.inner.seq.set(seq + 1);
        if keeps_alive {
            self.inner.keepalive.set(self.inner.keepalive.get() + 1);
        }
        let mut q = self.inner.queues.borrow_mut();
        let id = q.timers.insert(Timer {
            action: TimerAction::OneShot(InlineTask::new(task)),
            interval: None,
            ambient: 0,
            keeps_alive,
            is_frame: true,
        });
        q.heap.push(HeapEntry { stored_ns, seq, id });
        q.frames.push((stored_ns, id, delay));
        if stored_ns < self.inner.next_frame_at_ns.get() {
            self.inner.next_frame_at_ns.set(stored_ns);
        }
        id
    }

    fn set_timer_at(
        &self,
        delay: Duration,
        repeat: bool,
        keeps_alive: bool,
        attributed: bool,
        task: impl Fn(&mut S) + 'static,
    ) -> (TimerId, Instant) {
        self.inner.scheduled.set(self.inner.scheduled.get() + 1);
        let ambient = if attributed { ambient() } else { 0 };
        let base = match self.inner.virtual_now.get() {
            Some(now) if repeat || !delay.is_zero() => now,
            _ => Instant::now(),
        };
        let at = base + delay;
        let stored_ns = self.inner.instant_to_stored_ns(at);
        let seq = self.inner.seq.get();
        self.inner.seq.set(seq + 1);
        if keeps_alive {
            self.inner.keepalive.set(self.inner.keepalive.get() + 1);
        }
        let action = if repeat {
            TimerAction::Repeating(Rc::new(task))
        } else {
            TimerAction::OneShot(InlineTask::new(task))
        };
        let mut q = self.inner.queues.borrow_mut();
        let id = q.timers.insert(Timer {
            action,
            interval: repeat.then_some(delay),
            ambient,
            keeps_alive,
            is_frame: false,
        });
        if !repeat && delay.is_zero() {
            q.zero_timers.push_back((stored_ns, seq, id));
        } else {
            q.heap.push(HeapEntry { stored_ns, seq, id });
        }
        (id, at)
    }

    /// Schedules `task` to run once the loop has nothing else ready: no
    /// queued task, due timer or posted remote task. Idle timers run in the
    /// order they were set, one per loop turn; [`Scheduler::clear_timer`]
    /// cancels one like any timer.
    pub fn set_idle_timer(&self, keeps_alive: bool, task: impl Fn(&mut S) + 'static) -> TimerId {
        self.inner.scheduled.set(self.inner.scheduled.get() + 1);
        if keeps_alive {
            self.inner.keepalive.set(self.inner.keepalive.get() + 1);
        }
        let mut q = self.inner.queues.borrow_mut();
        let id = q.timers.insert(Timer {
            action: TimerAction::OneShot(InlineTask::new(task)),
            interval: None,
            ambient: 0,
            keeps_alive,
            is_frame: false,
        });
        q.idle.push_back(id);
        id
    }

    #[inline]
    pub fn clear_timer(&self, id: TimerId) -> bool {
        self.inner.remove_timer(id)
    }

    /// Deadline of the earliest live timer, due or not.
    pub fn next_timer_deadline(&self) -> Option<Instant> {
        let stored_ns = self.inner.queues.borrow_mut().peek_next_timer()?.0;
        Some(self.inner.stored_ns_to_instant(stored_ns))
    }

    /// Makes every pending timer due `by` sooner, as if that much time had
    /// passed; their order is kept. For virtual time (pyro-browser's `clock`).
    #[inline]
    pub fn advance_timers(&self, by: Duration) {
        let by_ns = i64::try_from(by.as_nanos()).unwrap_or(i64::MAX);
        self.inner.clock_shift_ns.set(self.inner.clock_shift_ns.get().saturating_add(by_ns));
    }

    /// Makes every pending timer due `by` later; their order is kept.
    pub fn delay_timers(&self, by: Duration) {
        // Move any zero-delay timers into the heap before decreasing `clock_shift_ns`,
        // so `zero_timers` remains monotonically non-decreasing in shifted time.
        {
            let mut q = self.inner.queues.borrow_mut();
            let q = &mut *q;
            while let Some((stored_ns, seq, id)) = q.zero_timers.pop_front() {
                if q.timers.is_live(id) {
                    q.heap.push(HeapEntry { stored_ns, seq, id });
                }
            }
        }
        let by_ns = i64::try_from(by.as_nanos()).unwrap_or(i64::MAX);
        self.inner.clock_shift_ns.set(self.inner.clock_shift_ns.get().saturating_sub(by_ns));
    }

    /// Virtual time: delayed timers set from now on count from `now`
    /// (`None`: from the real time again). With `now` far enough ahead of
    /// the real time, no delayed timer comes due on its own; the embedder
    /// runs them with [`EventLoop::run_timer_due_by`]. Zero-delay one-shot
    /// timers still run as soon as the loop gets to them.
    pub fn set_virtual_now(&self, now: Option<Instant>) {
        self.inner.virtual_now.set(now);
    }

    pub fn virtual_now(&self) -> Option<Instant> {
        self.inner.virtual_now.get()
    }

    /// Asks the loop to return from `run*` after the current task.
    pub fn stop(&self) {
        self.inner.stop.set(true);
    }

    pub fn pending_tasks(&self) -> usize {
        self.inner.queues.borrow().tasks.len() + self.inner.web_len.get()
    }

    /// Remote tasks posted (from any thread) that have not started yet, e.g.
    /// a network completion on its way to the page.
    pub fn pending_remote_tasks(&self) -> usize {
        self.inner.remote_pending.load(Ordering::Acquire)
    }

    pub fn active_timers(&self) -> usize {
        self.inner.keepalive.get()
    }
}

/// Error returned when the loop that a [`LoopHandle`] targets has exited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopClosed;

impl std::fmt::Display for LoopClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("event loop has exited")
    }
}

impl std::error::Error for LoopClosed {}

/// A remote task with the time it was posted (its readiness time).
type Stamped<S> = (Instant, RemoteTask<S>);

/// Cross-thread posting handle. Tasks are delivered in posting order.
pub struct LoopHandle<S> {
    tx: mpsc::Sender<Stamped<S>>,
    /// The loop's count of posted, not yet started remote tasks.
    pending: Arc<AtomicUsize>,
    #[cfg(unix)]
    wake: Arc<wake::Notifier>,
}

impl<S> Clone for LoopHandle<S> {
    fn clone(&self) -> Self {
        LoopHandle {
            tx: self.tx.clone(),
            pending: self.pending.clone(),
            #[cfg(unix)]
            wake: self.wake.clone(),
        }
    }
}

impl<S> LoopHandle<S> {
    pub fn post(&self, task: impl FnOnce(&mut S) + Send + 'static) -> Result<(), LoopClosed> {
        // Counted before it can be seen, so the count never runs behind.
        self.pending.fetch_add(1, Ordering::AcqRel);
        if self.tx.send((Instant::now(), Box::new(task))).is_err() {
            self.pending.fetch_sub(1, Ordering::AcqRel);
            return Err(LoopClosed);
        }
        #[cfg(unix)]
        self.wake.notify_if_sleeping();
        Ok(())
    }
}

/// Why a `run*` call returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    /// The predicate became true.
    Done,
    /// No tasks, no keep-alive timers and no remote senders left.
    Idle,
    /// The deadline passed.
    TimedOut,
    /// [`Scheduler::stop`] was called.
    Stopped,
}

pub struct EventLoop<S> {
    sched: Scheduler<S>,
    tx: Option<mpsc::Sender<Stamped<S>>>,
    rx: mpsc::Receiver<Stamped<S>>,
    /// The loop's own notifier handle; dropped with `tx` by `close_remote`.
    #[cfg(unix)]
    wake_tx: Option<Arc<wake::Notifier>>,
    #[cfg(unix)]
    sleeper: wake::Sleeper,
    /// Remote tasks received from `rx`, in posting order, awaiting their turn.
    remote: VecDeque<Stamped<S>>,
    remote_open: bool,
    /// A descriptor the loop also waits on while it sleeps (see [`FdWatch`]).
    fd_watch: Option<Rc<FdWatch>>,
    #[cfg(target_os = "macos")]
    service: Option<native_runloop::Service>,
}

/// A descriptor (e.g. a client socket) the loop waits on next to its own wake
/// pipe, so the owner can do its I/O on the loop's thread without a thread of
/// its own. The owner sets which readiness it wants; when the loop wakes for
/// it, [`FdWatch::take_ready`] reports so. Interest must be dropped while the
/// owner will not act on it, or a ready descriptor keeps the loop awake.
#[derive(Debug)]
pub struct FdWatch {
    #[cfg_attr(not(unix), allow(dead_code))]
    fd: i32,
    read: Cell<bool>,
    write: Cell<bool>,
    ready: Cell<bool>,
    /// Descriptors the loop wakes for as well once they are readable or
    /// closed at the other end (-1: none).
    #[cfg_attr(not(unix), allow(dead_code))]
    also: Cell<[i32; 5]>,
}

impl FdWatch {
    pub fn new(fd: i32) -> Rc<FdWatch> {
        Rc::new(FdWatch {
            fd,
            read: Cell::new(false),
            write: Cell::new(false),
            ready: Cell::new(false),
            also: Cell::new([-1; 5]),
        })
    }

    /// Wakes the loop for up to five more descriptors too, whatever the
    /// interest in the first: when one is readable or its other end is
    /// closed (a pipe whose writer is the process this one lives for). A
    /// negative descriptor is none. One wake until the owner has asked
    /// ([`FdWatch::take_ready`]), which must then read it or stop watching:
    /// a descriptor that stays readable wakes the loop again.
    pub fn also_wake_for(&self, fds: [i32; 5]) {
        self.also.set(fds);
    }

    pub fn set_interest(&self, read: bool, write: bool) {
        self.read.set(read);
        self.write.set(write);
    }

    /// Whether the loop woke for this descriptor since the last call.
    pub fn take_ready(&self) -> bool {
        self.ready.replace(false)
    }
}

impl<S: LoopState + 'static> Default for EventLoop<S> {
    fn default() -> Self {
        Self::new()
    }
}

enum NextWork<S> {
    Local { ambient: u64, task: InlineTask<S> },
    Web { ambient: u64, task: Task<S> },
    Remote { task: RemoteTask<S> },
    Timer { fired: FiredTimer<S>, is_due_frame: bool },
}

impl<S: LoopState + 'static> EventLoop<S> {
    /// Give a forked child its own wake pipe before restarting any threads.
    /// The inherited pipe is shared with the parent and siblings, while their
    /// task queues are private: another process could otherwise steal a wake.
    ///
    /// # Safety
    /// Call only in the single-threaded child after fork, before any thread can
    /// post through a LoopHandle. On error the child must exit, not resume.
    #[cfg(unix)]
    pub unsafe fn reset_after_fork(&self) -> std::io::Result<()> {
        if let Some(notifier) = &self.wake_tx {
            // SAFETY: the caller guarantees no concurrent notifier users.
            unsafe { wake::reset_after_fork(&self.sleeper, notifier) }?;
        }
        Ok(())
    }

    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        #[cfg(unix)]
        let (sleeper, wake_tx) = wake::pair().expect("event loop wake pipe");
        EventLoop {
            #[cfg(unix)]
            wake_tx: Some(wake_tx),
            #[cfg(unix)]
            sleeper,
            sched: Scheduler {
                inner: Rc::new(Inner {
                    queues: RefCell::new(Queues::default()),
                    web_len: Cell::new(0),
                    seq: Cell::new(0),
                    scheduled: Cell::new(0),
                    stop: Cell::new(false),
                    keepalive: Cell::new(0),
                    remote_pending: Arc::default(),
                    virtual_now: Cell::new(None),
                    origin: Instant::now(),
                    clock_shift_ns: Cell::new(0),
                    next_frame_at_ns: Cell::new(i64::MAX),
                    frame_ran: Cell::new(None),
                }),
            },
            tx: Some(tx),
            rx,
            remote: VecDeque::new(),
            remote_open: true,
            fd_watch: None,
            #[cfg(target_os = "macos")]
            service: None,
        }
    }

    /// Opts this loop into bounded service of the thread's native run loop
    /// (see [`native_runloop`]): for loops that own a JavaScriptCore VM on
    /// this thread, for the VM's whole lifetime. `max_idle` must be positive.
    #[cfg(target_os = "macos")]
    pub fn enable_native_runloop_service(&mut self, max_idle: Duration) {
        self.service = Some(native_runloop::Service::new(max_idle));
    }

    /// Ends the service (for embedders that drop the VM before the loop).
    #[cfg(target_os = "macos")]
    pub fn disable_native_runloop_service(&mut self) {
        self.service = None;
    }

    /// Runs one native run-loop pass if one is due, then the safe point.
    /// Called only between tasks, never with a task or JavaScriptCore call on
    /// the stack. Never adds keep-alive work: idle detection is unaffected.
    #[cfg(target_os = "macos")]
    fn service_if_due(&mut self, state: &mut S, now: Instant) {
        if let Some(service) = &mut self.service {
            if service.due(now) {
                service.pass();
                state.after_native_runloop_pass();
            }
        }
    }

    /// Shortens an idle wait to the time left until the next pass is due.
    #[cfg(target_os = "macos")]
    fn service_wait(&self, wait: Option<Duration>, now: Instant) -> Option<Duration> {
        match &self.service {
            Some(service) => {
                let remaining = service.remaining(now);
                Some(wait.map_or(remaining, |w| w.min(remaining)))
            }
            None => wait,
        }
    }

    /// Also waits on `watch`'s descriptor while sleeping (`None` stops).
    pub fn watch_fd(&mut self, watch: Option<Rc<FdWatch>>) {
        self.fd_watch = watch;
    }

    pub fn scheduler(&self) -> Scheduler<S> {
        self.sched.clone()
    }

    /// A new cross-thread handle. Handles created before
    /// [`EventLoop::close_remote`] keep working until dropped.
    pub fn handle(&self) -> LoopHandle<S> {
        LoopHandle {
            tx: self.tx.clone().expect("remote posting closed"),
            pending: self.sched.inner.remote_pending.clone(),
            #[cfg(unix)]
            wake: self.wake_tx.clone().expect("remote posting closed"),
        }
    }

    /// Drops the loop's own sender so `run_until_idle` can finish once all
    /// external handles are gone.
    pub fn close_remote(&mut self) {
        self.tx = None;
        #[cfg(unix)]
        {
            self.wake_tx = None;
        }
    }

    #[inline]
    fn execute_task(
        &self,
        state: &mut S,
        task_start: Instant,
        ambient: u64,
        need_end: bool,
        task: impl FnOnce(&mut S),
    ) -> Instant {
        begin_task(ambient);
        task(state);
        let task_end = if need_end || state.wants_task_timing() {
            let end = Instant::now();
            state.task_finished(task_start, end);
            end
        } else {
            task_start
        };
        next_task();
        state.after_task();
        end_task();
        task_end
    }

    /// Runs one ready task or due timer. Returns false if nothing was ready.
    pub fn run_one(&mut self, state: &mut S) -> bool {
        self.run_one_at(state, Instant::now()).is_some()
    }

    fn run_one_at(&mut self, state: &mut S, now: Instant) -> Option<Instant> {
        self.pull_remote();

        let inner = &self.sched.inner;
        let remote_at = self.remote.front().map(|(at, _)| *at);

        // Single RefCell borrow for all queue selection and dequeueing.
        let next: Option<NextWork<S>> = {
            let mut q = inner.queues.borrow_mut();
            let q = &mut *q;

            let has_timers = !q.zero_timers.is_empty() || !q.heap.is_empty();
            let has_frames = !q.frames.is_empty();
            let now_shifted = if has_timers || has_frames {
                inner.instant_to_stored_ns(now)
            } else {
                0
            };

            // 1. Due frame timer first (1-instruction skip when next_frame_at_ns > now_shifted).
            let mut picked: Option<NextWork<S>> = None;
            if has_frames && now_shifted >= inner.next_frame_at_ns.get() && inner.virtual_now.get().is_none() {
                let last = inner.frame_ran.get();
                let mut best_i: Option<usize> = None;
                let mut best_ns = i64::MAX;
                for (i, &(at_ns, _, gap)) in q.frames.iter().enumerate() {
                    if at_ns <= now_shifted
                        && at_ns < best_ns
                        && last.is_none_or(|(end, ran)| now >= end + ran.max(gap))
                    {
                        best_ns = at_ns;
                        best_i = Some(i);
                    }
                }
                if let Some(i) = best_i {
                    let id = q.frames.swap_remove(i).1;
                    inner.next_frame_at_ns.set(q.min_frame_stored_ns());
                    if let Some(t) = q.timers.remove(id) {
                        if t.keeps_alive {
                            inner.keepalive.set(inner.keepalive.get() - 1);
                        }
                        let TimerAction::OneShot(task) = t.action else { unreachable!() };
                        picked = Some(NextWork::Timer {
                            fired: FiredTimer::OneShot { task, ambient: t.ambient, is_frame: true },
                            is_due_frame: true,
                        });
                    }
                }
            }

            if picked.is_none() {
                let local_at = q.tasks.front().map(|(_, at, _, _)| *at);
                let timer_due = if has_timers {
                    q.peek_next_timer().and_then(|(stored_ns, _, id, from_zero)| {
                        (stored_ns <= now_shifted).then(|| (inner.stored_ns_to_instant(stored_ns), id, from_zero))
                    })
                } else {
                    None
                };
                let timer_at = timer_due.map(|(at, _, _)| at);
                let earliest_page = match (local_at, timer_at) {
                    (Some(l), Some(t)) => Some(l.min(t)),
                    (l, t) => l.or(t),
                };

                // 2. Web prioritized tasks / continuations.
                if inner.web_len.get() > 0 {
                    let ordinary = match (earliest_page, remote_at) {
                        (Some(p), Some(r)) => Some(p.min(r)),
                        (p, r) => p.or(r),
                    };
                    if let Some((ambient, task)) = q.web.take_ready(ordinary) {
                        inner.web_len.set(q.web.len());
                        picked = Some(NextWork::Web { ambient, task });
                    }
                }

                // 3. Remote task if strictly earlier than earliest page work.
                if picked.is_none() {
                    if let Some(r) = remote_at {
                        if earliest_page.is_none_or(|p| r < p) {
                            let (_, task) = self.remote.pop_front().expect("remote front");
                            inner.remote_pending.fetch_sub(1, Ordering::AcqRel);
                            picked = Some(NextWork::Remote { task });
                        }
                    }
                }

                // 4. Local task vs due timer (ties favor timer).
                if picked.is_none() {
                    let run_timer = match (local_at, timer_at) {
                        (Some(l), Some(t)) => t <= l,
                        (None, Some(_)) => true,
                        _ => false,
                    };
                    if run_timer {
                        let (_, id, from_zero) = timer_due.unwrap();
                        if from_zero {
                            q.zero_timers.pop_front();
                        } else {
                            q.heap.pop();
                        }
                        if let Some((fired, dec_keepalive)) = q.timers.take_for_fire(id) {
                            if dec_keepalive {
                                inner.keepalive.set(inner.keepalive.get() - 1);
                            }
                            if let FiredTimer::Repeating { interval, .. } = &fired {
                                let next_stored_ns =
                                    inner.instant_to_stored_ns(now + (*interval).max(Duration::from_millis(1)));
                                let seq = inner.seq.get();
                                inner.seq.set(seq + 1);
                                q.heap.push(HeapEntry { stored_ns: next_stored_ns, seq, id });
                            } else if matches!(fired, FiredTimer::OneShot { is_frame: true, .. }) {
                                let next_ns = q.remove_frame(id);
                                inner.next_frame_at_ns.set(next_ns);
                            }
                            picked = Some(NextWork::Timer { fired, is_due_frame: false });
                        }
                    } else if let Some((ambient, _, _, task)) = q.tasks.pop_front() {
                        picked = Some(NextWork::Local { ambient, task });
                    }
                }

                // 5. Idle timers when nothing else is ready.
                if picked.is_none() && !q.idle.is_empty() {
                    while let Some(id) = q.idle.pop_front() {
                        if let Some(t) = q.timers.remove(id) {
                            if t.keeps_alive {
                                inner.keepalive.set(inner.keepalive.get() - 1);
                            }
                            let TimerAction::OneShot(task) = t.action else { unreachable!() };
                            picked = Some(NextWork::Local { ambient: t.ambient, task });
                            break;
                        }
                    }
                }
            }

            picked
        };

        #[cfg(target_os = "macos")]
        let need_service_end = self.service.is_some();
        #[cfg(not(target_os = "macos"))]
        let need_service_end = false;

        match next? {
            NextWork::Local { ambient, task } => {
                Some(self.execute_task(state, now, ambient, need_service_end, |s| task.run(s)))
            }
            NextWork::Web { ambient, task } => {
                Some(self.execute_task(state, now, ambient, need_service_end, task))
            }
            NextWork::Remote { task } => {
                Some(self.execute_task(state, now, 0, need_service_end, task))
            }
            NextWork::Timer { fired, is_due_frame } => {
                let (is_frame, end) = match fired {
                    FiredTimer::OneShot { task, ambient, is_frame } => {
                        let need_end = need_service_end || is_frame || is_due_frame;
                        let end = self.execute_task(state, now, ambient, need_end, |s| task.run(s));
                        (is_frame || is_due_frame, end)
                    }
                    FiredTimer::Repeating { task, ambient, is_frame, .. } => {
                        let need_end = need_service_end || is_frame;
                        let end = self.execute_task(state, now, ambient, need_end, move |s| task(s));
                        (is_frame, end)
                    }
                };
                if is_frame {
                    inner.frame_ran.set(Some((end, end.saturating_duration_since(now))));
                }
                Some(end)
            }
        }
    }

    /// Moves every remote task already posted into the ordered remote queue.
    #[inline]
    fn pull_remote(&mut self) {
        if self.sched.inner.remote_pending.load(Ordering::Acquire) == self.remote.len() {
            return;
        }
        self.pull_remote_slow();
    }

    #[cold]
    fn pull_remote_slow(&mut self) {
        loop {
            match self.rx.try_recv() {
                Ok(task) => self.remote.push_back(task),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.remote_open = false;
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => return,
            }
        }
    }

    /// Virtual time: runs the earliest timer if it is due by `at` (an
    /// interval is rescheduled from `at`), then the embedder's checkpoint.
    pub fn run_timer_due_by(&mut self, state: &mut S, at: Instant) -> bool {
        self.run_due_timer_at(state, at).is_some()
    }

    fn run_due_timer_at(&mut self, state: &mut S, now: Instant) -> Option<Instant> {
        let inner = &self.sched.inner;
        let now_shifted = inner.instant_to_stored_ns(now);
        let fired = {
            let mut q = inner.queues.borrow_mut();
            let q = &mut *q;
            let (stored_ns, _, id, from_zero) = q.peek_next_timer()?;
            if stored_ns > now_shifted {
                return None;
            }
            if from_zero {
                q.zero_timers.pop_front();
            } else {
                q.heap.pop();
            }
            let (fired, dec_keepalive) = q.timers.take_for_fire(id)?;
            if dec_keepalive {
                inner.keepalive.set(inner.keepalive.get() - 1);
            }
            if let FiredTimer::Repeating { interval, .. } = &fired {
                let next_stored_ns = inner.instant_to_stored_ns(now + (*interval).max(Duration::from_millis(1)));
                let seq = inner.seq.get();
                inner.seq.set(seq + 1);
                q.heap.push(HeapEntry { stored_ns: next_stored_ns, seq, id });
            } else if matches!(fired, FiredTimer::OneShot { is_frame: true, .. }) {
                let next_ns = q.remove_frame(id);
                inner.next_frame_at_ns.set(next_ns);
            }
            fired
        };
        let (is_frame, end) = match fired {
            FiredTimer::OneShot { task, ambient, is_frame } => {
                let end = self.execute_task(state, now, ambient, is_frame, |s| task.run(s));
                (is_frame, end)
            }
            FiredTimer::Repeating { task, ambient, is_frame, .. } => {
                let end = self.execute_task(state, now, ambient, is_frame, move |s| task(s));
                (is_frame, end)
            }
        };
        if is_frame {
            inner.frame_ran.set(Some((end, end.saturating_duration_since(now))));
        }
        Some(end)
    }

    /// Blocks until `wait` elapses, a remote task is posted, or every remote
    /// sender is gone. Returns false once no sender is left.
    #[cfg(unix)]
    fn sleep(&mut self, wait: Option<Duration>) -> bool {
        // Posters write to the wake pipe only while the loop is announced as
        // sleeping; a task posted before the announcement is caught here.
        self.sleeper.announce(true);
        let senders_left = match self.rx.try_recv() {
            Ok(task) => {
                self.remote.push_back(task);
                true
            }
            // No sender left: the sleeper still waits out `wait` (as before).
            Err(_) => self.sleeper.sleep(wait, self.fd_watch.as_deref(), true),
        };
        self.sleeper.announce(false);
        senders_left
    }

    #[cfg(not(unix))]
    fn sleep(&mut self, wait: Option<Duration>) -> bool {
        let msg = match wait {
            Some(w) => self.rx.recv_timeout(w).map_err(|e| matches!(e, mpsc::RecvTimeoutError::Disconnected)),
            None => self.rx.recv().map_err(|_| true),
        };
        match msg {
            Ok(task) => {
                self.remote.push_back(task);
                true
            }
            Err(disconnected) => !disconnected,
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let stored_ns = self.sched.inner.queues.borrow_mut().peek_next_timer()?.0;
        Some(self.sched.inner.stored_ns_to_instant(stored_ns))
    }

    fn has_keepalive_work(&self) -> bool {
        !self.remote.is_empty()
            || self.sched.inner.web_len.get() > 0
            || self.sched.active_timers() > 0
            || !self.sched.inner.queues.borrow().tasks.is_empty()
    }

    /// Runs until `done(state)` is true, the deadline passes, the loop is
    /// stopped, or (when `stop_when_idle`) nothing can make progress.
    pub fn run_until(
        &mut self,
        state: &mut S,
        deadline: Option<Instant>,
        stop_when_idle: bool,
        mut done: impl FnMut(&mut S) -> bool,
    ) -> RunOutcome {
        loop {
            if done(state) {
                return RunOutcome::Done;
            }
            if self.sched.inner.stop.replace(false) {
                return RunOutcome::Stopped;
            }
            let now = Instant::now();
            // Checked between tasks too: a busy queue cannot outrun the deadline.
            if deadline.is_some_and(|d| now >= d) {
                return RunOutcome::TimedOut;
            }
            if let Some(after) = self.run_one_at(state, now) {
                // Service stays bounded while ready work keeps the loop awake.
                #[cfg(target_os = "macos")]
                self.service_if_due(state, after);
                let _ = after;
                continue;
            }
            // Idle mode does not wait for future remote messages: there is no
            // way to know whether any will come (queued ones ran in run_one).
            if stop_when_idle && !self.has_keepalive_work() {
                return RunOutcome::Idle;
            }
            let wake = [self.next_deadline(), deadline].into_iter().flatten().min();
            let wait = wake.map(|w| w.saturating_duration_since(now));
            if !self.remote_open {
                // No sender left: nothing can arrive; wait for the deadline.
                let Some(w) = wait else { return RunOutcome::Idle };
                #[cfg(target_os = "macos")]
                let w = self.service_wait(Some(w), now).unwrap_or(w);
                self.sleep(Some(w));
                #[cfg(target_os = "macos")]
                self.service_if_due(state, Instant::now());
                continue;
            }
            // Posted tasks are pulled by run_one on the next iteration, ordered
            // against page work (a timer may have become due before the post).
            #[cfg(target_os = "macos")]
            let wait = self.service_wait(wait, now);
            let mut senders_left = self.sleep(wait);
            #[cfg(target_os = "macos")]
            self.service_if_due(state, Instant::now());
            match self.rx.try_recv() {
                Ok(task) => self.remote.push_back(task),
                Err(mpsc::TryRecvError::Disconnected) => senders_left = false,
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if !senders_left {
                // Every sender is gone (including ours after close_remote).
                self.remote_open = false;
                if wake.is_none() {
                    return RunOutcome::Idle;
                }
            }
        }
    }

    /// Runs until no task or keep-alive timer remains (does not wait for
    /// remote messages that are not queued yet) or the deadline passes.
    pub fn run_until_idle(&mut self, state: &mut S, deadline: Option<Instant>) -> RunOutcome {
        self.run_until(state, deadline, true, |_| false)
    }
}

/// How long a thread goes without work before [`IdleWatch`] looks at it, and
/// the span it then measures: a thread is quiet one step after its last
/// noted work at the earliest, and two steps after it when nothing else ran.
pub const IDLE_STEP: Duration = Duration::from_millis(500);

/// The CPU time a thread may use in one [`IDLE_STEP`] and still count as
/// quiet (1%): a page's polling timer stays below it, a page that is still
/// loading or a worker that is still fetching does not.
const IDLE_CPU: Duration = Duration::from_millis(5);

/// Tells a loop when its thread has gone quiet, for work worth doing only
/// then (a collection of the garbage a burst of script left behind). The
/// owner notes its work ([`IdleWatch::note_work`]: a command, a wake-up),
/// waits until [`IdleWatch::deadline`] and asks [`IdleWatch::quiet`], which
/// compares the thread's CPU time over the last step: work the owner does
/// not see (the page's own timers and network callbacks) keeps the thread
/// busy as well, and noted work alone would call a booting page quiet.
#[derive(Default)]
pub struct IdleWatch {
    next: Option<Instant>,
    /// The thread's CPU time at the last look since the last noted work.
    sample: Option<Duration>,
}

impl IdleWatch {
    pub const fn new() -> Self {
        Self { next: None, sample: None }
    }

    /// Work ran at `now`: the next look is one step later.
    pub fn note_work(&mut self, now: Instant) {
        self.next = Some(now + IDLE_STEP);
        self.sample = None;
    }

    /// When to call [`IdleWatch::quiet`] (`None`: no work since the last
    /// time it said yes).
    pub fn deadline(&self) -> Option<Instant> {
        self.next
    }

    /// Whether the thread used next to no CPU since the previous look. The
    /// first look after noted work only takes the reading. `true` ends the
    /// watch until work is noted again; `false` asks for another look one
    /// step later.
    pub fn quiet(&mut self, now: Instant) -> bool {
        let cpu = thread_cpu_time();
        match (std::mem::replace(&mut self.sample, cpu), cpu) {
            (Some(before), Some(cpu)) if cpu.saturating_sub(before) <= IDLE_CPU => {
                self.next = None;
                self.sample = None;
                true
            }
            // No clock for the thread: never quiet, and nothing to wait for.
            (_, None) => {
                self.next = None;
                false
            }
            _ => {
                self.next = Some(now + IDLE_STEP);
                false
            }
        }
    }
}

/// CPU time the calling thread has used.
fn thread_cpu_time() -> Option<Duration> {
    #[cfg(unix)]
    {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: valid timespec out-pointer.
        let done = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
        (done == 0).then(|| Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32))
    }
    #[cfg(not(unix))]
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread_cpu() -> Duration {
        #[cfg(unix)]
        {
            let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: valid timespec out-pointer.
            unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
            Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
        }
        #[cfg(not(unix))]
        Duration::ZERO
    }

    /// A thread that sleeps is quiet at the second look; one that works in
    /// between is not, and noted work starts the watch over.
    #[test]
    fn idle_watch_is_quiet_after_a_step_without_cpu() {
        let mut watch = IdleWatch::new();
        assert!(watch.deadline().is_none());
        let start = Instant::now();
        watch.note_work(start);
        assert_eq!(watch.deadline(), Some(start + IDLE_STEP));
        assert!(!watch.quiet(start), "the first look only takes the reading");
        // By CPU time, not wall time: on a loaded machine the thread may get little of it.
        let before = thread_cpu();
        while thread_cpu() - before < Duration::from_millis(20) {
            std::hint::black_box((0..1000u64).sum::<u64>());
        }
        assert!(!watch.quiet(Instant::now()), "20 ms of CPU since the last look");
        assert!(watch.deadline().is_some());
        std::thread::sleep(Duration::from_millis(20));
        assert!(watch.quiet(Instant::now()));
        assert!(watch.deadline().is_none());
        watch.note_work(Instant::now());
        assert!(!watch.quiet(Instant::now()));
    }

    /// With every remote sender gone, the loop still waits for its deadline
    /// without spinning (the hung-up wake pipe must not be polled again).
    #[test]
    fn idle_wait_without_senders_sleeps_instead_of_spinning() {
        let mut lp = EventLoop::<St>::new();
        lp.close_remote();
        let mut st = St::default();
        let s = lp.scheduler();
        let fired = Rc::new(Cell::new(false));
        let f = fired.clone();
        s.set_timer(Duration::from_millis(60), false, true, move |_| f.set(true));
        let start = Instant::now();
        let cpu0 = thread_cpu();
        let r = lp.run_until(&mut st, Some(start + Duration::from_millis(500)), false, |_| fired.get());
        let cpu = thread_cpu() - cpu0;
        assert_eq!(r, RunOutcome::Done);
        assert!(start.elapsed() >= Duration::from_millis(60));
        assert!(start.elapsed() < Duration::from_millis(120), "late: {:?}", start.elapsed());
        assert!(cpu < Duration::from_millis(15), "spun for {cpu:?} of {:?}", start.elapsed());
        assert!(!lp.remote_open);
    }

    /// A task and a timer carry the attribution that was ambient when they were posted and have it
    /// set while they run; one posted without runs with none, and an attribution set inside a task
    /// is gone with it (`ambient`).
    #[test]
    fn tasks_and_timers_carry_the_ambient_attribution_they_were_posted_under() {
        let mut lp = EventLoop::<St>::new();
        let mut st = St::default();
        let s = lp.scheduler();
        let seen = Rc::new(RefCell::new(Vec::<(&'static str, u64)>::new()));
        let (s2, seen2) = (s.clone(), seen.clone());
        s.post(TaskSource::Internal, move |_| {
            set_ambient(7);
            let (timer_seen, post_seen) = (seen2.clone(), seen2.clone());
            s2.set_timer(Duration::from_millis(1), false, true, move |_| timer_seen.borrow_mut().push(("timer", ambient())));
            s2.post(TaskSource::Internal, move |_| post_seen.borrow_mut().push(("post", ambient())));
        });
        assert_eq!(lp.run_until_idle(&mut st, Some(Instant::now() + Duration::from_secs(2))), RunOutcome::Idle);
        let mut got = seen.borrow().clone();
        got.sort();
        assert_eq!(got, vec![("post", 7), ("timer", 7)]);
        assert_eq!(ambient(), 0, "no attribution outside a task");
        let after = Rc::new(Cell::new(u64::MAX));
        let a = after.clone();
        s.post(TaskSource::Internal, move |_| a.set(ambient()));
        assert_eq!(lp.run_until_idle(&mut st, Some(Instant::now() + Duration::from_secs(2))), RunOutcome::Idle);
        assert_eq!(after.get(), 0, "a task posted with none runs with none");
    }

    /// `scheduled` counts what this thread asked the loop to run (a task, a
    /// timer, an idle timer). Running them, a repeating timer's next round
    /// and a post from another thread do not move it.
    #[test]
    fn scheduled_counts_the_tasks_and_timers_this_thread_asked_for() {
        let mut lp = EventLoop::<St>::new();
        let handle = lp.handle();
        let mut st = St::default();
        let s = lp.scheduler();
        assert_eq!(s.scheduled(), 0);
        s.post(TaskSource::DomManipulation, |st| st.log.push("task".into()));
        assert_eq!(s.scheduled(), 1);
        let every = s.set_timer(Duration::from_millis(1), true, true, |st| st.log.push("tick".into()));
        assert_eq!(s.scheduled(), 2);
        s.set_idle_timer(true, |st| st.log.push("idle".into()));
        assert_eq!(s.scheduled(), 3);
        handle.post(|st| st.log.push("remote".into())).unwrap();
        let count = |st: &St, what: &str| st.log.iter().filter(|l| *l == what).count();
        let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_secs(5)), false, |st| {
            count(st, "tick") >= 2 && count(st, "task") == 1 && count(st, "idle") == 1 && count(st, "remote") == 1
        });
        assert_eq!(r, RunOutcome::Done, "{:?}", st.log);
        s.clear_timer(every);
        assert_eq!(s.scheduled(), 3, "{:?}", st.log);
    }

    /// `task_seq` is one number for the whole of a task (and another for its
    /// checkpoint), a new one for the next task, and `None` between tasks.
    #[test]
    fn task_seq_is_stable_within_a_task_and_none_between_tasks() {
        let mut lp = EventLoop::<St>::new();
        let mut st = St::default();
        let s = lp.scheduler();
        assert_eq!(task_seq(), None);
        let seen = Rc::new(RefCell::new(Vec::new()));
        for _ in 0..2 {
            let seen = seen.clone();
            s.post(TaskSource::DomManipulation, move |_| {
                let first = task_seq();
                std::thread::sleep(Duration::from_millis(2));
                seen.borrow_mut().push((first, task_seq()));
            });
        }
        assert!(lp.run_one(&mut st));
        assert!(lp.run_one(&mut st));
        assert_eq!(task_seq(), None);
        let seen = seen.borrow();
        assert!(seen.iter().all(|(a, b)| a.is_some() && a == b), "{seen:?}");
        assert_ne!(seen[0].0, seen[1].0);
    }

    /// A remote post while the loop sleeps on a far deadline wakes it promptly
    /// and the task runs; nothing is lost when the post lands around the wait.
    #[test]
    fn remote_post_wakes_a_sleeping_loop_promptly() {
        let mut lp = EventLoop::<St>::new();
        let handle = lp.handle();
        let mut st = St::default();
        for round in 0..20 {
            let h = handle.clone();
            let delay = Duration::from_micros(200 * round);
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                h.post(|st| st.log.push("remote".into())).unwrap();
            });
            let start = Instant::now();
            let before = st.log.len();
            let r = lp.run_until(&mut st, Some(start + Duration::from_secs(5)), false, |st| st.log.len() > before);
            assert_eq!(r, RunOutcome::Done);
            assert!(start.elapsed() < Duration::from_millis(100), "round {round}: {:?}", start.elapsed());
        }
        assert_eq!(st.log.len(), 20);
    }

    /// Posters skip the wake pipe while the loop is awake. Racing posts from
    /// another thread, with and without pauses that let the loop fall asleep,
    /// must never be missed: each one runs, in order, well before the deadline.
    #[test]
    fn posts_racing_the_loop_falling_asleep_are_never_missed() {
        let mut lp = EventLoop::<St>::new();
        let handle = lp.handle();
        let mut st = St::default();
        const N: u32 = 20_000;
        let poster = std::thread::spawn(move || {
            for i in 0..N {
                handle.post(move |st| st.log.push(i.to_string())).unwrap();
                match i % 97 {
                    0 => std::thread::sleep(Duration::from_micros(200)),
                    1..=3 => std::thread::yield_now(),
                    _ => {}
                }
            }
        });
        let r = lp
            .run_until(&mut st, Some(Instant::now() + Duration::from_secs(20)), false, |st| st.log.len() == N as usize);
        poster.join().unwrap();
        assert_eq!(r, RunOutcome::Done, "lost a wake-up after {} tasks", st.log.len());
        assert!(st.log.iter().enumerate().all(|(i, v)| v == &i.to_string()));
    }

    /// A watched descriptor wakes the sleeping loop when it becomes readable;
    /// without interest a ready descriptor does not keep the loop awake.
    #[cfg(unix)]
    #[test]
    fn watched_descriptor_wakes_the_loop_only_with_interest() {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        let (mut tx, rx) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut lp = EventLoop::<St>::new();
        let _handle = lp.handle();
        let mut st = St::default();
        let watch = FdWatch::new(rx.as_raw_fd());
        watch.set_interest(true, false);
        lp.watch_fd(Some(watch.clone()));
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            tx.write_all(b"x").unwrap();
            tx
        });
        let start = Instant::now();
        let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_secs(5)), false, |_| watch.take_ready());
        assert_eq!(r, RunOutcome::Done);
        assert!(start.elapsed() < Duration::from_secs(1), "woke after {:?}", start.elapsed());
        let _tx = writer.join().unwrap();
        // Still readable (nothing read), but no interest: the loop sleeps until the deadline.
        watch.set_interest(false, false);
        let cpu = thread_cpu();
        let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_millis(100)), false, |_| watch.take_ready());
        assert_eq!(r, RunOutcome::TimedOut);
        assert!(thread_cpu() - cpu < Duration::from_millis(30), "spun while the descriptor stayed ready");
    }

    /// A descriptor watched beside the first wakes the loop when its other
    /// end closes, once: it stays ready, and the loop still sleeps until the
    /// owner has taken the wake.
    #[cfg(unix)]
    #[test]
    fn a_descriptor_watched_as_well_wakes_the_loop_when_its_other_end_closes() {
        use std::os::fd::AsRawFd;
        let (_idle_tx, idle_rx) = std::os::unix::net::UnixStream::pair().unwrap();
        let (owner, ours) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut lp = EventLoop::<St>::new();
        let _handle = lp.handle();
        let mut st = St::default();
        let watch = FdWatch::new(idle_rx.as_raw_fd());
        watch.set_interest(true, false);
        watch.also_wake_for([-1, -1, -1, -1, ours.as_raw_fd()]);
        lp.watch_fd(Some(watch.clone()));
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            drop(owner);
        });
        let start = Instant::now();
        let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_secs(5)), false, |_| watch.ready.get());
        assert_eq!(r, RunOutcome::Done);
        assert!(start.elapsed() < Duration::from_secs(1), "woke after {:?}", start.elapsed());
        closer.join().unwrap();
        // Not taken yet: no second wake for the same end.
        let cpu = thread_cpu();
        let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_millis(100)), false, |_| false);
        assert_eq!(r, RunOutcome::TimedOut);
        assert!(thread_cpu() - cpu < Duration::from_millis(30), "spun while the descriptor stayed ready");
        assert!(watch.take_ready());
    }

    /// A primary watched descriptor wakes the loop once and does not spin
    /// `poll(2)` while `ready` remains untaken (for example during nested
    /// `Snapshot::command` runs in `fork.rs` while clients connect to `listener`).
    #[cfg(unix)]
    #[test]
    fn a_primary_watched_descriptor_does_not_spin_while_ready_is_untaken() {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        let (mut tx, rx) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut lp = EventLoop::<St>::new();
        let _handle = lp.handle();
        let mut st = St::default();
        let watch = FdWatch::new(rx.as_raw_fd());
        watch.set_interest(true, false);
        lp.watch_fd(Some(watch.clone()));
        tx.write_all(b"x").unwrap();
        let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_secs(5)), false, |_| watch.ready.get());
        assert_eq!(r, RunOutcome::Done);
        // Not taken yet: the loop must sleep instead of spinning on the readable fd.
        let cpu = thread_cpu();
        let mut polls = 0usize;
        let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_millis(100)), false, |_| {
            polls += 1;
            false
        });
        assert_eq!(r, RunOutcome::TimedOut);
        assert!(thread_cpu() - cpu < Duration::from_millis(30), "spun while the primary descriptor stayed ready");
        assert!(polls < 10, "expected sleep without spinning, got {polls} polls");
        assert!(watch.take_ready());
    }

    /// Many posts without the loop running fill the wake pipe; every task still
    /// runs once, in order, and the loop does not block on the full pipe.
    #[test]
    fn posts_beyond_the_wake_pipe_capacity_all_run_in_order() {
        let mut lp = EventLoop::<St>::new();
        let handle = lp.handle();
        let mut st = St::default();
        for i in 0..70_000u32 {
            handle.post(move |st| st.log.push(i.to_string())).unwrap();
        }
        let r =
            lp.run_until(&mut st, Some(Instant::now() + Duration::from_secs(10)), false, |st| st.log.len() == 70_000);
        assert_eq!(r, RunOutcome::Done);
        assert!(st.log.iter().enumerate().all(|(i, v)| v == &i.to_string()));
        // The drained pipe still wakes for later posts.
        handle.post(|st| st.log.push("after".into())).unwrap();
        let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_secs(5)), false, |st| {
            st.log.last().is_some_and(|v| v == "after")
        });
        assert_eq!(r, RunOutcome::Done);
    }

    /// Dropping the last handle while the loop sleeps with no deadline and no
    /// work ends the remote phase promptly with Idle (as recv() returning
    /// Disconnected did); with a deadline the loop keeps waiting for it.
    #[test]
    fn dropping_every_sender_during_the_wait_is_noticed() {
        let mut lp = EventLoop::<St>::new();
        let handle = lp.handle();
        lp.close_remote();
        let mut st = St::default();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            drop(handle);
        });
        let start = Instant::now();
        let r = lp.run_until(&mut st, None, false, |_| false);
        assert_eq!(r, RunOutcome::Idle);
        assert!(start.elapsed() < Duration::from_millis(500), "{:?}", start.elapsed());
        assert!(!lp.remote_open);
        // With a deadline and no senders, the loop waits (without the pipe) until it.
        let start = Instant::now();
        let r = lp.run_until(&mut st, Some(start + Duration::from_millis(40)), false, |_| false);
        assert_eq!(r, RunOutcome::TimedOut);
        assert!(
            start.elapsed() >= Duration::from_millis(40) && start.elapsed() < Duration::from_millis(100),
            "{:?}",
            start.elapsed()
        );
    }

    /// Posting after the loop (and its wake pipe read end) is gone fails
    /// cleanly: no SIGPIPE, no panic, LoopClosed from the channel.
    #[test]
    fn post_after_the_loop_is_dropped_fails_cleanly() {
        let lp = EventLoop::<St>::new();
        let handle = lp.handle();
        drop(lp);
        assert!(handle.post(|_| {}).is_err());
        // Direct notifier write with the read end closed: EPIPE path, no signal.
        #[cfg(unix)]
        handle.wake.notify();
    }

    /// A delayed timer fires close to its deadline while the loop sleeps
    /// (macOS coalesces std sleeps by ~100-140 ms; the loop waits in poll).
    #[test]
    fn short_timers_fire_close_to_their_deadline_while_idle() {
        let mut lp = EventLoop::<St>::new();
        let _handle = lp.handle(); // a live remote sender: the loop sleeps in its wake wait, not in idle exit
        let mut st = St::default();
        let s = lp.scheduler();
        let mut lateness = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            let fired = Rc::new(Cell::new(false));
            let f = fired.clone();
            s.set_timer(Duration::from_millis(16), false, true, move |_| f.set(true));
            let r = lp.run_until(&mut st, Some(start + Duration::from_millis(500)), false, |_| fired.get());
            assert_eq!(r, RunOutcome::Done);
            lateness.push(start.elapsed().saturating_sub(Duration::from_millis(16)));
        }
        lateness.sort();
        assert!(lateness[2] < Duration::from_millis(40), "median lateness {:?} (all {:?})", lateness[2], lateness);
    }

    /// Idle timers wait for queued tasks (including ones those tasks queue)
    /// and due timers, run in order, and can be cleared.
    #[test]
    fn idle_timers_run_when_nothing_else_is_ready() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let mut st = St::default();
        s.set_idle_timer(true, |st| st.log.push("idle1".into()));
        let cleared = s.set_idle_timer(true, |st| st.log.push("cleared".into()));
        s.set_idle_timer(true, |st| st.log.push("idle2".into()));
        assert!(s.clear_timer(cleared));
        let inner = s.clone();
        s.post(TaskSource::DomManipulation, move |st| {
            st.log.push("task".into());
            inner.post(TaskSource::DomManipulation, |st| st.log.push("chained".into()));
        });
        s.set_timer(Duration::ZERO, false, true, |st| st.log.push("timer".into()));
        assert_eq!(lp.run_until_idle(&mut st, Some(Instant::now() + Duration::from_secs(2))), RunOutcome::Idle);
        assert_eq!(st.log, ["task", "timer", "chained", "idle1", "idle2"]);
        assert_eq!(s.active_timers(), 0);
    }

    /// Remote tasks count as pending from their post until they start.
    #[test]
    fn remote_tasks_are_pending_until_they_run() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let h = lp.handle();
        let seen = Rc::new(Cell::new(usize::MAX));
        let probe = s.clone();
        h.post(|st| st.log.push("a".into())).unwrap();
        h.post(|st| st.log.push("b".into())).unwrap();
        assert_eq!(s.pending_remote_tasks(), 2);
        let mut first = true;
        lp.run_until(&mut St::default(), None, false, |st| {
            if st.log.len() == 1 && first {
                first = false;
                seen.set(probe.pending_remote_tasks());
            }
            st.log.len() == 2
        });
        assert_eq!(seen.get(), 1);
        assert_eq!(s.pending_remote_tasks(), 0);
    }

    #[derive(Default)]
    struct St {
        log: Vec<String>,
        checkpoints: u32,
        /// Safe points after native run-loop passes (macOS), counted apart
        /// from task checkpoints so per-task assertions keep exact counts.
        pass_safe_points: u32,
    }
    impl LoopState for St {
        fn after_task(&mut self) {
            self.checkpoints += 1;
        }
        fn after_native_runloop_pass(&mut self) {
            self.pass_safe_points += 1;
        }
    }

    #[test]
    fn web_priority_uses_the_selected_jobs_readiness_against_other_sources() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let mut state = St::default();
        let _ = s.post_web_task(WebPrioritySource::Fixed(WebTaskPriority::Background), Duration::ZERO,
            Box::new(|s| s.log.push("low".into())));
        lp.handle().post(|s| s.log.push("remote".into())).unwrap();
        s.set_timer(Duration::ZERO, false, true, |s| s.log.push("timer".into()));
        s.post(TaskSource::Internal, |s| s.log.push("local".into()));
        let _ = s.post_web_task(WebPrioritySource::Fixed(WebTaskPriority::UserBlocking), Duration::ZERO,
            Box::new(|s| s.log.push("high".into())));
        while lp.run_one(&mut state) {}
        assert_eq!(state.log.len(), 5);
        assert!(state.log[..3].contains(&"remote".to_string()));
        assert!(state.log[..3].contains(&"timer".to_string()));
        assert!(state.log[..3].contains(&"local".to_string()));
        assert_eq!(&state.log[3..], ["high", "low"]);
    }

    #[test]
    fn web_continuations_outrank_tasks_of_their_priority_only() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let mut state = St::default();
        let post = |p, c: bool, name: &'static str| {
            let task: Task<St> = Box::new(move |s: &mut St| s.log.push(name.into()));
            let _ = if c {
                s.post_web_continuation(WebPrioritySource::Fixed(p), task)
            } else {
                s.post_web_task(WebPrioritySource::Fixed(p), Duration::ZERO, task)
            };
        };
        post(WebTaskPriority::Background, false, "bg-task");
        post(WebTaskPriority::UserVisible, false, "uv-task");
        post(WebTaskPriority::UserBlocking, false, "ub-task");
        post(WebTaskPriority::Background, true, "bg-cont");
        post(WebTaskPriority::UserVisible, true, "uv-cont");
        post(WebTaskPriority::UserBlocking, true, "ub-cont");
        while lp.run_one(&mut state) {}
        assert_eq!(state.log, ["ub-cont", "ub-task", "uv-cont", "uv-task", "bg-cont", "bg-task"]);
    }

    #[test]
    fn user_visible_continuations_resume_before_ready_ordinary_tasks() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let mut state = St::default();
        s.set_timer(Duration::ZERO, false, true, |s| s.log.push("timer".into()));
        s.post(TaskSource::Internal, |s| s.log.push("local".into()));
        let _ = s.post_web_continuation(WebPrioritySource::Fixed(WebTaskPriority::Background),
            Box::new(|s| s.log.push("bg-cont".into())));
        let _ = s.post_web_continuation(WebPrioritySource::Fixed(WebTaskPriority::UserVisible),
            Box::new(|s| s.log.push("uv-cont".into())));
        while lp.run_one(&mut state) {}
        assert_eq!(state.log[0], "uv-cont");
        assert_eq!(state.log[3], "bg-cont");
    }

    #[test]
    fn canceled_web_tasks_release_queue_entries_and_delayed_timers() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let mut state = St::default();
        let cancel_ready = s.post_web_task(WebPrioritySource::Fixed(WebTaskPriority::UserVisible), Duration::ZERO,
            Box::new(|_| panic!("canceled ready task ran")));
        let cancel_delayed = s.post_web_task(WebPrioritySource::Fixed(WebTaskPriority::UserBlocking), Duration::from_secs(60),
            Box::new(|_| panic!("canceled delayed task ran")));
        cancel_ready();
        cancel_delayed();
        assert_eq!(s.pending_tasks(), 0);
        assert_eq!(s.active_timers(), 0);
        assert!(!lp.run_one(&mut state));
    }

    #[test]
    fn web_signal_priority_changes_and_cancellations_are_respected() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let mut state = St::default();
        let sig_a = Rc::new(Cell::new(WebTaskPriority::Background));
        let sig_b = Rc::new(Cell::new(WebTaskPriority::UserVisible));
        let _c1 = s.post_web_task(
            WebPrioritySource::Signal(sig_a.clone()),
            Duration::ZERO,
            Box::new(|s| s.log.push("a1".into())),
        );
        let c2 = s.post_web_task(
            WebPrioritySource::Signal(sig_a.clone()),
            Duration::ZERO,
            Box::new(|s| s.log.push("a2-canceled".into())),
        );
        let _c3 = s.post_web_task(
            WebPrioritySource::Signal(sig_b.clone()),
            Duration::ZERO,
            Box::new(|s| s.log.push("b1".into())),
        );
        // Raise sig_a above sig_b after enqueuing, and cancel a2.
        sig_a.set(WebTaskPriority::UserBlocking);
        c2();
        while lp.run_one(&mut state) {}
        assert_eq!(state.log, ["a1", "b1"]);
        assert_eq!(s.pending_tasks(), 0);
    }

    #[test]
    fn advance_and_delay_timers_preserve_order_with_zero_delay_timers() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let mut state = St::default();
        s.set_timer(Duration::from_secs(10), false, true, |s| s.log.push("t10".into()));
        s.set_timer(Duration::from_secs(20), false, true, |s| s.log.push("t20".into()));
        s.set_timer(Duration::ZERO, false, true, |s| s.log.push("t0".into()));
        // Delaying pushes t0 into the future too; advancing brings them due in order.
        s.delay_timers(Duration::from_secs(5));
        assert!(!lp.run_one(&mut state));
        s.advance_timers(Duration::from_secs(6));
        assert!(lp.run_one(&mut state));
        assert_eq!(state.log, ["t0"]);
        assert!(!lp.run_one(&mut state));
        s.advance_timers(Duration::from_secs(10));
        assert!(lp.run_one(&mut state));
        assert_eq!(state.log, ["t0", "t10"]);
        s.advance_timers(Duration::from_secs(10));
        assert!(lp.run_one(&mut state));
        assert_eq!(state.log, ["t0", "t10", "t20"]);
    }

    #[test]
    fn inline_and_boxed_tasks_run_and_drop_cleanly() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let h = lp.handle();
        let mut state = St::default();
        let dropped = Rc::new(Cell::new(0u32));
        struct TrackDrop(Rc<Cell<u32>>, [u64; 8]);
        impl Drop for TrackDrop {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        // Oversized (>32B) local task executed.
        let t1 = TrackDrop(dropped.clone(), [1; 8]);
        s.post(TaskSource::Internal, move |st| {
            let _ = &t1;
            st.log.push(format!("big-{}", t1.1[0]));
        });
        // Oversized (>32B) timer cleared before firing (tests Drop path).
        let t2 = TrackDrop(dropped.clone(), [2; 8]);
        let id = s.set_timer(Duration::from_secs(60), false, true, move |_| {
            let _ = (&t2, t2.1[0]);
        });
        assert!(s.clear_timer(id));
        assert_eq!(dropped.get(), 1);
        // Oversized (>32B) remote task executed.
        let big_send = [7u64; 8];
        h.post(move |st| st.log.push(format!("rem-{}", big_send[0]))).unwrap();
        while lp.run_one(&mut state) {}
        assert_eq!(dropped.get(), 2);
        assert!(state.log.contains(&"big-1".to_string()));
        assert!(state.log.contains(&"rem-7".to_string()));
    }

    #[test]
    fn tasks_then_timers_in_deadline_order() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        // Queued before any timer is registered, so it is ready before every
        // deadline regardless of scheduling pauses (readiness order).
        s.post(TaskSource::DomManipulation, |st| st.log.push("task".into()));
        // Registered shortest first: each later deadline is at least as late
        // as the earlier ones however long the gap between registrations.
        s.set_timer(Duration::from_millis(5), false, true, |st| st.log.push("t5".into()));
        s.set_timer(Duration::from_millis(20), false, true, |st| st.log.push("t20".into()));
        let cleared = s.set_timer(Duration::from_millis(1), false, true, |st| st.log.push("never".into()));
        assert!(s.clear_timer(cleared));
        let mut st = St::default();
        let r = lp.run_until_idle(&mut st, Some(Instant::now() + Duration::from_secs(2)));
        assert_eq!(r, RunOutcome::Idle);
        assert_eq!(st.log, ["task", "t5", "t20"]);
        assert_eq!(st.checkpoints, 3);
    }

    #[test]
    fn interval_repeats_until_cleared() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let s2 = s.clone();
        let id = Rc::new(Cell::new(TimerId(0)));
        let id2 = id.clone();
        id.set(s.set_timer(Duration::from_millis(2), true, true, move |st| {
            st.log.push("i".into());
            if st.log.len() == 3 {
                s2.clear_timer(id2.get());
            }
        }));
        let mut st = St::default();
        lp.run_until_idle(&mut st, Some(Instant::now() + Duration::from_secs(2)));
        assert_eq!(st.log.len(), 3);
    }

    #[test]
    fn remote_posts_wake_the_loop_and_fail_after_exit() {
        let mut lp = EventLoop::<St>::new();
        let h = lp.handle();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            h.post(|st| st.log.push("remote".into())).unwrap();
            h
        });
        let mut st = St::default();
        let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_secs(5)), false, |st| !st.log.is_empty());
        assert_eq!(r, RunOutcome::Done);
        assert_eq!(st.log, ["remote"]);
        let h = t.join().unwrap();
        drop(lp);
        assert_eq!(h.post(|_| {}), Err(LoopClosed));
    }

    #[test]
    fn busy_queue_respects_deadline() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        fn repost(s: Scheduler<St>) {
            let s2 = s.clone();
            s.post(TaskSource::Internal, move |_| repost(s2));
        }
        repost(s.clone());
        let mut st = St::default();
        let start = Instant::now();
        let r = lp.run_until(&mut st, Some(start + Duration::from_millis(30)), false, |_| false);
        assert_eq!(r, RunOutcome::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn cleared_timers_do_not_accumulate() {
        let lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        for _ in 0..10_000 {
            let id = s.set_timer(Duration::from_secs(3600), false, true, |_| {});
            s.clear_timer(id);
        }
        assert!(lp.sched.inner.queues.borrow().heap.len() <= 65, "heap {}", lp.sched.inner.queues.borrow().heap.len());
        assert_eq!(s.active_timers(), 0);
        assert_eq!(lp.next_deadline(), None);
    }

    /// Posts a task that logs `name{n}` and re-posts itself until `n == last`
    /// (the shape of a MessageChannel scheduler loop that keeps working).
    fn chain(s: &Scheduler<St>, n: u32, last: u32) {
        let s2 = s.clone();
        s.post(TaskSource::DomManipulation, move |st| {
            st.log.push(format!("task{n}"));
            if n < last {
                chain(&s2, n + 1, last);
            }
        });
    }

    #[test]
    fn self_reposting_tasks_do_not_starve_due_timers() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        // A due timer registered before the chain is ready before every task.
        s.set_timer(Duration::ZERO, false, true, |st| st.log.push("timer".into()));
        chain(&s, 1, 20);
        let mut st = St::default();
        lp.run_until_idle(&mut st, Some(Instant::now() + Duration::from_secs(5)));
        assert_eq!(st.log.len(), 21);
        assert_eq!(st.log[0], "timer", "{:?}", st.log);
    }

    #[test]
    fn timer_registered_during_a_chain_runs_before_tasks_queued_after_it() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let s2 = s.clone();
        s.post(TaskSource::DomManipulation, move |st| {
            st.log.push("task1".into());
            // Queued before the timer: runs first.
            chain(&s2, 2, 2);
            // Strictly separate the readiness instants (ties favor the timer).
            std::thread::sleep(Duration::from_micros(50));
            s2.set_timer(Duration::ZERO, false, true, |st| st.log.push("timer".into()));
            std::thread::sleep(Duration::from_micros(50));
            // Queued after the timer became ready: runs after it.
            chain(&s2, 3, 5);
        });
        let mut st = St::default();
        lp.run_until_idle(&mut st, Some(Instant::now() + Duration::from_secs(5)));
        assert_eq!(st.log, ["task1", "task2", "timer", "task3", "task4", "task5"]);
    }

    #[test]
    fn future_and_cleared_timers_do_not_preempt_queued_tasks() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let later = s.set_timer(Duration::from_secs(60), false, true, |st| st.log.push("later".into()));
        let cleared = s.set_timer(Duration::ZERO, false, true, |st| st.log.push("cleared".into()));
        assert!(s.clear_timer(cleared));
        chain(&s, 1, 3);
        let mut st = St::default();
        let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_secs(5)), false, |st| st.log.len() == 3);
        assert_eq!(r, RunOutcome::Done);
        assert_eq!(st.log, ["task1", "task2", "task3"]);
        assert!(s.clear_timer(later));
    }

    #[test]
    fn interval_ticks_interleave_with_a_busy_chain() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let s2 = s.clone();
        let id = Rc::new(Cell::new(TimerId(0)));
        let id2 = id.clone();
        id.set(s.set_timer(Duration::from_millis(1), true, true, move |st| {
            st.log.push("tick".into());
            if st.log.iter().filter(|l| *l == "tick").count() == 3 {
                s2.clear_timer(id2.get());
            }
        }));
        // Each task busy-waits 2 ms, so interval deadlines keep coming due.
        fn busy(s: &Scheduler<St>, n: u32) {
            let s2 = s.clone();
            s.post(TaskSource::DomManipulation, move |st| {
                let start = Instant::now();
                while start.elapsed() < Duration::from_millis(2) {}
                st.log.push(format!("task{n}"));
                if n < 10 {
                    busy(&s2, n + 1);
                }
            });
        }
        busy(&s, 1);
        let mut st = St::default();
        lp.run_until_idle(&mut st, Some(Instant::now() + Duration::from_secs(5)));
        let first_tick = st.log.iter().position(|l| l == "tick").unwrap();
        let last_task = st.log.iter().rposition(|l| l.starts_with("task")).unwrap();
        assert!(first_tick < last_task, "ticks starved behind the chain: {:?}", st.log);
        assert_eq!(st.log.iter().filter(|l| *l == "tick").count(), 3);
    }

    /// `n` zero-delay timers that each busy-wait 1 ms and set themselves
    /// again: a page whose timers are always behind.
    fn timer_backlog(s: &Scheduler<St>, n: u32) {
        fn again(s: &Scheduler<St>, k: u32) {
            let s2 = s.clone();
            s.set_timer(Duration::ZERO, false, true, move |st| {
                let start = Instant::now();
                while start.elapsed() < Duration::from_millis(1) {}
                st.log.push(format!("timer{k}"));
                if st.log.len() < 400 {
                    again(&s2, k);
                }
            });
        }
        for k in 0..n {
            again(s, k);
        }
    }

    #[test]
    fn a_due_frame_timer_runs_ahead_of_a_backlog_of_due_timers() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        timer_backlog(&s, 50);
        // Set after the 50 timers, due 5 ms later: by deadline alone it would
        // wait for a whole round of the backlog (50 ms).
        s.set_frame_timer(Duration::from_millis(5), true, |st| st.log.push("frame".into()));
        let mut st = St::default();
        lp.run_until_idle(&mut st, Some(Instant::now() + Duration::from_secs(10)));
        let frame = st.log.iter().position(|l| l == "frame").expect("frame ran");
        // 5 ms of 1 ms timers, then the frame (slack for a loaded machine).
        assert!((3..=20).contains(&frame), "frame at {frame}: {:?}", &st.log[..frame.min(60)]);
    }

    #[test]
    fn frame_timers_leave_other_work_as_long_as_the_frame_took() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        timer_backlog(&s, 20);
        // A frame loop whose frames (8 ms) are longer than the interval (4 ms):
        // each next frame is due as soon as the last one ends.
        fn frame(s: &Scheduler<St>) {
            let s2 = s.clone();
            s.set_frame_timer(Duration::from_millis(4), true, move |st| {
                st.log.push("frame".into());
                if st.log.len() < 400 {
                    frame(&s2);
                }
                let start = Instant::now();
                while start.elapsed() < Duration::from_millis(8) {}
            });
        }
        frame(&s);
        let mut st = St::default();
        lp.run_until_idle(&mut st, Some(Instant::now() + Duration::from_secs(20)));
        let frames = st.log.iter().filter(|l| *l == "frame").count();
        let timers = st.log.len() - frames;
        // 8 ms of 1 ms timers after every 8 ms frame: about 8 timers per frame.
        assert!(frames >= 20, "{frames} frames: {:?}", st.log);
        assert!(timers >= 4 * frames, "timers starved: {timers} timers, {frames} frames");
        assert!(!st.log.windows(2).any(|w| w[0] == "frame" && w[1] == "frame"), "two frames in a row: {:?}", st.log);
    }

    #[test]
    fn cleared_and_virtual_time_frame_timers_do_not_run_ahead() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let cleared = s.set_frame_timer(Duration::ZERO, true, |st| st.log.push("cleared".into()));
        assert!(s.clear_timer(cleared));
        // Virtual time: deadline order only, on the embedder's clock.
        let now = Instant::now() + Duration::from_secs(3600);
        s.set_virtual_now(Some(now));
        s.set_timer(Duration::from_millis(1), false, true, |st| st.log.push("timer".into()));
        s.set_frame_timer(Duration::from_millis(2), true, |st| st.log.push("frame".into()));
        let mut st = St::default();
        assert!(!lp.run_one(&mut st));
        s.advance_timers(Duration::from_secs(3600));
        std::thread::sleep(Duration::from_millis(3));
        while lp.run_one(&mut st) {}
        assert_eq!(st.log, ["timer", "frame"]);
    }

    #[test]
    fn remote_posted_while_a_task_runs_waits_for_page_work_ready_before_it() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let h = lp.handle();
        let s2 = s.clone();
        s.post(TaskSource::DomManipulation, move |st| {
            st.log.push("task".into());
            // Due-vs-CDP shape: a zero-delay timer, then a message from another
            // thread (a CDP command) arrives while this task is still running.
            s2.set_timer(Duration::ZERO, false, true, |st| st.log.push("timer".into()));
            std::thread::sleep(Duration::from_micros(50));
            let h = h.clone();
            std::thread::spawn(move || h.post(|st| st.log.push("remote".into())).unwrap()).join().unwrap();
            std::thread::sleep(Duration::from_micros(50));
            // Queued after the remote was posted: runs after it.
            chain(&s2, 1, 1);
        });
        let mut st = St::default();
        lp.run_until_idle(&mut st, Some(Instant::now() + Duration::from_secs(5)));
        assert_eq!(st.log, ["task", "timer", "remote", "task1"]);
        assert_eq!(st.checkpoints, 4);
    }

    #[test]
    fn remote_posted_before_page_work_runs_first_in_posting_order() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let h = lp.handle();
        h.post(|st| st.log.push("remote1".into())).unwrap();
        h.post(|st| st.log.push("remote2".into())).unwrap();
        std::thread::sleep(Duration::from_micros(50));
        s.set_timer(Duration::ZERO, false, true, |st| st.log.push("timer".into()));
        chain(&s, 1, 1);
        let mut st = St::default();
        lp.run_until_idle(&mut st, Some(Instant::now() + Duration::from_secs(5)));
        assert_eq!(st.log, ["remote1", "remote2", "timer", "task1"]);
    }

    #[test]
    fn self_reposting_page_work_does_not_starve_remote_messages() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        let h = lp.handle();
        // An endless chain (a MessageChannel scheduler that never yields) and
        // an endless zero-delay timer loop: a remote message posted meanwhile
        // runs once the work that was ready before it is done.
        fn forever(s: &Scheduler<St>, h: LoopHandle<St>, n: u32) {
            let s2 = s.clone();
            s.post(TaskSource::DomManipulation, move |st| {
                st.log.push(format!("task{n}"));
                let h2 = h.clone();
                forever(&s2, h, n + 1);
                if n == 3 {
                    std::thread::sleep(Duration::from_micros(50));
                    h2.post(|st| st.log.push("remote".into())).unwrap();
                }
            });
        }
        fn ticks(s: &Scheduler<St>) {
            let s2 = s.clone();
            s.set_timer(Duration::ZERO, false, true, move |_| ticks(&s2));
        }
        forever(&s, lp.handle(), 1);
        ticks(&s);
        drop(h);
        let mut st = St::default();
        let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_secs(5)), false, |st| {
            st.log.iter().any(|l| l == "remote")
        });
        assert_eq!(r, RunOutcome::Done);
        // task4 was queued before the remote was posted, task5 after it; the
        // timer loop's deadlines before the post ran in between.
        assert_eq!(st.log, ["task1", "task2", "task3", "task4", "remote"]);
    }

    #[test]
    fn remote_and_local_chains_interleave_by_readiness() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        // Each task waits before re-posting, so every re-post is strictly
        // later than the other chain's pending entry.
        fn remote(h: LoopHandle<St>, n: u32) {
            let h2 = h.clone();
            h.post(move |st| {
                st.log.push(format!("r{n}"));
                std::thread::sleep(Duration::from_micros(50));
                if n < 3 {
                    remote(h2, n + 1);
                }
            })
            .unwrap();
        }
        fn local(s: &Scheduler<St>, n: u32) {
            let s2 = s.clone();
            s.post(TaskSource::DomManipulation, move |st| {
                st.log.push(format!("l{n}"));
                std::thread::sleep(Duration::from_micros(50));
                if n < 3 {
                    local(&s2, n + 1);
                }
            });
        }
        local(&s, 1);
        std::thread::sleep(Duration::from_micros(50));
        remote(lp.handle(), 1);
        let mut st = St::default();
        lp.run_until(&mut st, Some(Instant::now() + Duration::from_secs(5)), false, |st| st.log.len() == 6);
        assert_eq!(st.log, ["l1", "r1", "l2", "r2", "l3", "r3"]);
    }

    #[test]
    fn deadline_and_stop() {
        let mut lp = EventLoop::<St>::new();
        let s = lp.scheduler();
        s.set_timer(Duration::from_secs(60), false, true, |_| {});
        let mut st = St::default();
        let start = Instant::now();
        let r = lp.run_until(&mut st, Some(start + Duration::from_millis(30)), true, |_| false);
        assert_eq!(r, RunOutcome::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(5));
        let s2 = s.clone();
        s.post(TaskSource::Internal, move |_| s2.stop());
        assert_eq!(lp.run_until(&mut st, None, false, |_| false), RunOutcome::Stopped);
    }

    /// Native run-loop service (macOS, opt-in). Public CoreFoundation timers
    /// stand in for JavaScriptCore's timers on the owning thread's loop.
    /// Bounds are generous; tests marked "stress" exercise behavior under
    /// load and are not proofs of an exact interleaving.
    #[cfg(target_os = "macos")]
    mod native_service {
        use super::*;
        use std::ffi::c_void;
        use std::sync::{Arc, Mutex};

        type Ref = *const c_void;
        #[repr(C)]
        struct TimerContext {
            version: isize,
            info: *mut c_void,
            retain: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
            release: Option<unsafe extern "C" fn(*const c_void)>,
            copy_description: Option<unsafe extern "C" fn(*const c_void) -> Ref>,
        }
        #[link(name = "CoreFoundation", kind = "framework")]
        extern "C" {
            static kCFRunLoopDefaultMode: Ref;
            fn CFRunLoopGetCurrent() -> Ref;
            fn CFAbsoluteTimeGetCurrent() -> f64;
            fn CFRunLoopTimerCreate(
                allocator: Ref,
                fire_date: f64,
                interval: f64,
                flags: usize,
                order: isize,
                callout: unsafe extern "C" fn(Ref, *mut c_void),
                context: *const TimerContext,
            ) -> Ref;
            fn CFRunLoopAddTimer(rl: Ref, timer: Ref, mode: Ref);
            fn CFRunLoopTimerInvalidate(timer: Ref);
            fn CFRelease(cf: Ref);
        }

        /// Shared with the timer callback; `fired` is read by the loop thread.
        struct ForeignCtx {
            fired: Arc<Mutex<Option<Instant>>>,
            action: Option<Box<dyn Fn() + Send>>,
        }
        unsafe extern "C" fn foreign_fire(_t: Ref, info: *mut c_void) {
            // SAFETY: `info` is the boxed context kept alive until the timer
            // is invalidated. Nothing here can panic.
            let ctx = unsafe { &*info.cast::<ForeignCtx>().cast_const() };
            if let Ok(mut f) = ctx.fired.lock() {
                f.get_or_insert_with(Instant::now);
            }
            if let Some(a) = &ctx.action {
                a();
            }
        }
        struct Foreign {
            fired: Arc<Mutex<Option<Instant>>>,
            timer: usize,
            _ctx: Box<ForeignCtx>,
        }
        /// Creates a timer due now on the loop `rl` (any thread may call this).
        fn foreign_on(rl: usize, action: Option<Box<dyn Fn() + Send>>) -> Foreign {
            let fired = Arc::new(Mutex::new(None));
            let ctx = Box::new(ForeignCtx { fired: fired.clone(), action });
            let info = std::ptr::from_ref::<ForeignCtx>(&ctx).cast_mut().cast::<c_void>();
            let tc = TimerContext { version: 0, info, retain: None, release: None, copy_description: None };
            // SAFETY: public CF calls; the context box outlives the timer.
            let timer = unsafe {
                let t =
                    CFRunLoopTimerCreate(std::ptr::null(), CFAbsoluteTimeGetCurrent(), 0.0, 0, 0, foreign_fire, &tc);
                assert!(!t.is_null());
                CFRunLoopAddTimer(rl as Ref, t, kCFRunLoopDefaultMode);
                t
            };
            Foreign { fired, timer: timer as usize, _ctx: ctx }
        }
        impl Foreign {
            fn fired(&self) -> bool {
                self.fired.lock().unwrap().is_some()
            }
        }
        impl Drop for Foreign {
            fn drop(&mut self) {
                // SAFETY: created by `foreign_on`; invalidation ends callouts.
                unsafe {
                    CFRunLoopTimerInvalidate(self.timer as Ref);
                    CFRelease(self.timer as Ref);
                }
            }
        }
        fn current_loop() -> usize {
            // SAFETY: query only.
            unsafe { CFRunLoopGetCurrent() as usize }
        }
        const SERVICE: Duration = Duration::from_millis(250);

        #[test]
        fn service_is_off_by_default_and_adds_no_safe_points() {
            let mut lp = EventLoop::<St>::new();
            let mut st = St::default();
            let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_millis(300)), false, |_| false);
            assert_eq!(r, RunOutcome::TimedOut);
            assert_eq!(st.pass_safe_points, 0);
            assert_eq!(st.checkpoints, 0);
        }

        #[test]
        #[should_panic(expected = "must be positive")]
        fn enabling_with_a_zero_interval_is_rejected() {
            EventLoop::<St>::new().enable_native_runloop_service(Duration::ZERO);
        }

        #[test]
        fn enabled_service_runs_at_a_bounded_idle_interval_without_spinning() {
            let mut lp = EventLoop::<St>::new();
            lp.enable_native_runloop_service(SERVICE);
            let mut st = St::default();
            let cpu0 = thread_cpu();
            let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_millis(1100)), false, |_| false);
            let cpu = thread_cpu() - cpu0;
            assert_eq!(r, RunOutcome::TimedOut);
            assert!((3..=6).contains(&st.pass_safe_points), "{} passes in 1.1 s", st.pass_safe_points);
            assert_eq!(st.pass_safe_points as u64, lp.service.as_ref().unwrap().passes, "one safe point per pass");
            assert!(cpu < Duration::from_millis(50), "spent {cpu:?} of CPU idling");
        }

        #[test]
        fn cross_thread_armed_timer_during_an_indefinite_wait_is_serviced_within_the_cap() {
            let mut lp = EventLoop::<St>::new();
            lp.enable_native_runloop_service(SERVICE);
            let rl = current_loop();
            let slot: Arc<Mutex<Option<Foreign>>> = Arc::new(Mutex::new(None));
            let slot2 = slot.clone();
            let armed_at = Arc::new(Mutex::new(None));
            let armed_at2 = armed_at.clone();
            let arming = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                *armed_at2.lock().unwrap() = Some(Instant::now());
                *slot2.lock().unwrap() = Some(foreign_on(rl, None));
            });
            let mut st = St::default();
            let fired = |_: &mut St| slot.lock().unwrap().as_ref().is_some_and(Foreign::fired);
            // No pyro-runtime work at all: without the service this wait is indefinite (3 s here).
            let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_secs(3)), false, fired);
            arming.join().unwrap();
            assert_eq!(r, RunOutcome::Done, "timer armed from another thread must be serviced");
            let at = slot.lock().unwrap().as_ref().unwrap().fired.lock().unwrap().unwrap();
            let latency = at.saturating_duration_since(armed_at.lock().unwrap().unwrap());
            assert!(
                latency < Duration::from_millis(700),
                "serviced {latency:?} after arming (cap 250 ms + coalescing)"
            );
            assert!(st.pass_safe_points >= 1);
            drop(slot.lock().unwrap().take());
        }

        #[test]
        fn without_the_service_a_cross_thread_armed_timer_is_never_serviced() {
            let mut lp = EventLoop::<St>::new();
            let rl = current_loop();
            let slot: Arc<Mutex<Option<Foreign>>> = Arc::new(Mutex::new(None));
            let slot2 = slot.clone();
            let arming = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                *slot2.lock().unwrap() = Some(foreign_on(rl, None));
            });
            let mut st = St::default();
            let fired = |_: &mut St| slot.lock().unwrap().as_ref().is_some_and(Foreign::fired);
            let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_millis(1200)), false, fired);
            arming.join().unwrap();
            assert_eq!(r, RunOutcome::TimedOut, "baseline discriminator: nothing runs the loop");
            assert_eq!(st.pass_safe_points, 0);
            drop(slot.lock().unwrap().take());
        }

        #[test]
        fn short_timers_stay_precise_with_the_service_enabled() {
            let mut lp = EventLoop::<St>::new();
            lp.enable_native_runloop_service(SERVICE);
            let s = lp.scheduler();
            let mut st = St::default();
            let mut lateness = Vec::new();
            for _ in 0..5 {
                let start = Instant::now();
                let fired = Rc::new(Cell::new(false));
                let f = fired.clone();
                s.set_timer(Duration::from_millis(16), false, true, move |_| f.set(true));
                let r = lp.run_until(&mut st, Some(start + Duration::from_millis(500)), false, |_| fired.get());
                assert_eq!(r, RunOutcome::Done);
                lateness.push(start.elapsed().saturating_sub(Duration::from_millis(16)));
            }
            lateness.sort();
            assert!(lateness[2] < Duration::from_millis(40), "median lateness {:?} (all {:?})", lateness[2], lateness);
        }

        #[test]
        fn remote_posts_wake_promptly_with_the_service_enabled() {
            let mut lp = EventLoop::<St>::new();
            lp.enable_native_runloop_service(SERVICE);
            let h = lp.handle();
            let posted = Arc::new(Mutex::new(None));
            let posted2 = posted.clone();
            let poster = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                *posted2.lock().unwrap() = Some(Instant::now());
                h.post(|st| st.log.push("remote".into())).unwrap();
            });
            let mut st = St::default();
            let r =
                lp.run_until(&mut st, Some(Instant::now() + Duration::from_secs(3)), false, |st| !st.log.is_empty());
            let ran = Instant::now();
            poster.join().unwrap();
            assert_eq!(r, RunOutcome::Done);
            let latency = ran.saturating_duration_since(posted.lock().unwrap().unwrap());
            assert!(latency < Duration::from_millis(50), "remote task ran {latency:?} after posting");
        }

        #[test]
        fn frequent_early_wakes_do_not_push_the_service_deadline() {
            // stress: a 10 ms repeating timer plus remote posts every ~15 ms keep
            // waking the loop early for 1 s; service must still happen ~4 times.
            let mut lp = EventLoop::<St>::new();
            lp.enable_native_runloop_service(SERVICE);
            let s = lp.scheduler();
            let h = lp.handle();
            s.set_timer(Duration::from_millis(10), true, true, |_| {});
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop2 = stop.clone();
            let poster = std::thread::spawn(move || {
                let mut n = 0u32;
                while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
                    if h.post(|_| {}).is_err() {
                        break;
                    }
                    n += 1;
                    std::thread::sleep(Duration::from_millis(15));
                }
                n
            });
            let mut st = St::default();
            let r = lp.run_until(&mut st, Some(Instant::now() + Duration::from_millis(1000)), false, |_| false);
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let posts = poster.join().unwrap();
            assert_eq!(r, RunOutcome::TimedOut);
            assert!(posts >= 10, "poster only managed {posts} posts");
            assert!(
                (3..=6).contains(&st.pass_safe_points),
                "{} passes in 1 s under constant wakes",
                st.pass_safe_points
            );
        }

        #[test]
        fn sustained_ready_work_is_serviced_without_ever_sleeping() {
            // stress: a self-reposting chain keeps run_one busy for ~700 ms (no
            // idle wait is reached); remote posts interleave. Service must still
            // progress at least twice, after completed tasks.
            let mut lp = EventLoop::<St>::new();
            lp.enable_native_runloop_service(SERVICE);
            let s = lp.scheduler();
            let h = lp.handle();
            let start = Instant::now();
            fn chain(s: Scheduler<St>, start: Instant) {
                let next = s.clone();
                s.post(TaskSource::Internal, move |st| {
                    st.log.push("c".into());
                    if start.elapsed() < Duration::from_millis(700) {
                        chain(next, start);
                    }
                });
            }
            chain(s.clone(), start);
            let poster = std::thread::spawn(move || {
                for _ in 0..200 {
                    h.post(|st| st.log.push("r".into())).unwrap();
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
            let mut st = St::default();
            let r = lp.run_until(&mut st, Some(start + Duration::from_secs(5)), false, |st| {
                st.log.iter().filter(|l| *l == "r").count() == 200 && start.elapsed() >= Duration::from_millis(700)
            });
            poster.join().unwrap();
            assert_eq!(r, RunOutcome::Done);
            assert!(st.pass_safe_points >= 2, "{} passes during 700 ms of continuous work", st.pass_safe_points);
            assert_eq!(st.pass_safe_points as u64, lp.service.as_ref().unwrap().passes);
            assert_eq!(st.log.iter().filter(|l| *l == "r").count(), 200);
        }

        #[test]
        fn callback_posting_local_work_or_stopping_takes_effect_promptly() {
            let mut lp = EventLoop::<St>::new();
            lp.enable_native_runloop_service(SERVICE);
            let s = lp.scheduler();
            // The callback box is `Send` (shared with the cross-thread helper), so
            // it signals through a flag that a loop task turns into `stop()`.
            let want_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let want_stop2 = want_stop.clone();
            let f = foreign_on(
                current_loop(),
                Some(Box::new(move || want_stop2.store(true, std::sync::atomic::Ordering::Relaxed))),
            );
            let s2 = s.clone();
            let ws = want_stop.clone();
            s.set_timer(Duration::from_millis(5), true, true, move |_| {
                if ws.load(std::sync::atomic::Ordering::Relaxed) {
                    s2.stop();
                }
            });
            let mut st = St::default();
            let start = Instant::now();
            let r = lp.run_until(&mut st, Some(start + Duration::from_secs(5)), false, |_| false);
            assert_eq!(r, RunOutcome::Stopped);
            assert!(f.fired());
            assert!(start.elapsed() < Duration::from_secs(1), "took {:?}", start.elapsed());
        }

        #[test]
        fn run_until_idle_still_stops_on_lp_keepalive_only() {
            let mut lp = EventLoop::<St>::new();
            lp.enable_native_runloop_service(SERVICE);
            let s = lp.scheduler();
            s.set_timer(Duration::from_millis(50), false, true, |st| st.log.push("t50".into()));
            let mut st = St::default();
            let start = Instant::now();
            let r = lp.run_until_idle(&mut st, Some(start + Duration::from_secs(3)));
            assert_eq!(r, RunOutcome::Idle);
            assert_eq!(st.log, ["t50"]);
            assert!(start.elapsed() < Duration::from_millis(400), "idle detection delayed to {:?}", start.elapsed());
        }

        #[test]
        fn repeated_loops_with_the_service_on_one_thread() {
            for _ in 0..50 {
                let mut lp = EventLoop::<St>::new();
                lp.enable_native_runloop_service(Duration::from_millis(1));
                let s = lp.scheduler();
                s.set_timer(Duration::from_millis(2), false, true, |_| {});
                let mut st = St::default();
                assert_eq!(lp.run_until_idle(&mut st, Some(Instant::now() + Duration::from_secs(2))), RunOutcome::Idle);
                lp.disable_native_runloop_service();
            }
        }
    }
}

#[derive(Clone, Copy)]
struct TaskTls {
    seq: u64,
    depth: u32,
    ambient: u64,
}

thread_local! {
    static TASK_TLS: Cell<TaskTls> = const { Cell::new(TaskTls { seq: 0, depth: 0, ambient: 0 }) };
    /// The ambient values of the tasks a running task interrupted (nested event loops).
    static AMBIENT_OUTER: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The attribution the code running now carries (0: none): an opaque number an embedder sets with
/// [`set_ambient`] while it handles something whose follow-up work it wants to recognise (Soft
/// Navigations: the user interaction a task descends from). Every task and timer posted while it
/// is non-zero carries it and has it set when it runs, until its task (checkpoint included) ends,
/// when the value of the task that was interrupted, if any, returns; every task runs with 0 unless
/// it was posted with a non-zero one. Posting with 0 costs one thread-local read.
pub fn ambient() -> u64 {
    TASK_TLS.with(|tls| tls.get().ambient)
}

/// Sets what [`ambient`] reads, until the end of the running task.
pub fn set_ambient(id: u64) {
    TASK_TLS.with(|tls| {
        let mut st = tls.get();
        st.ambient = id;
        tls.set(st);
    });
}

/// While a task of this thread's event loop runs (or its checkpoint), a
/// number that changes at every task boundary; `None` between tasks. Code
/// that must see one consistent state for the whole of a task keys its
/// cache by it: the animation clock layout samples stays put within a task,
/// as a browser samples its timelines once per frame and not at each query.
pub fn task_seq() -> Option<u64> {
    TASK_TLS.with(|tls| {
        let st = tls.get();
        (st.depth > 0).then_some(st.seq)
    })
}

/// How many tasks of this thread's loops are running now, the innermost
/// included: 1 inside an ordinary task, more inside a task run by a nested
/// event loop (a task that itself calls `run_until`/`run_one`, as a spin
/// of the event loop does); 0 between tasks. Read from
/// [`LoopState::task_finished`] (it runs before the task counts as ended),
/// it is the depth of the task that finished.
pub fn task_depth() -> u32 {
    TASK_TLS.with(|tls| tls.get().depth)
}

fn next_task() {
    TASK_TLS.with(|tls| {
        let mut st = tls.get();
        st.seq = st.seq.wrapping_add(1);
        tls.set(st);
    });
}

fn begin_task(ambient: u64) {
    let (outer_depth, outer_ambient) = TASK_TLS.with(|tls| {
        let mut st = tls.get();
        let outer_depth = st.depth;
        let outer_ambient = st.ambient;
        st.seq = st.seq.wrapping_add(1);
        st.depth = outer_depth + 1;
        st.ambient = ambient;
        tls.set(st);
        (outer_depth, outer_ambient)
    });
    if outer_depth > 0 {
        AMBIENT_OUTER.with(|stack| stack.borrow_mut().push(outer_ambient));
    }
}

fn end_task() {
    let depth_after = TASK_TLS.with(|tls| {
        let mut st = tls.get();
        st.seq = st.seq.wrapping_add(1);
        st.depth = st.depth.saturating_sub(1);
        let depth_after = st.depth;
        if depth_after == 0 {
            st.ambient = 0;
        }
        tls.set(st);
        depth_after
    });
    if depth_after > 0 {
        let outer = AMBIENT_OUTER.with(|stack| stack.borrow_mut().pop()).unwrap_or(0);
        TASK_TLS.with(|tls| {
            let mut st = tls.get();
            st.ambient = outer;
            tls.set(st);
        });
    }
}
