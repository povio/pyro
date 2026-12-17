//! Timed waits of the loop. `std`'s `recv_timeout`/`park_timeout`/`sleep`
//! are kernel-coalesced on macOS: measured on macOS 27 (M1 Pro), a 16 ms
//! wait returned after 100-145 ms and a 100 ms wait after ~240 ms. The loop
//! therefore sleeps on a self-pipe that cross-thread posters write to, next
//! to the descriptors of an [`super::FdWatch`].
//!
//! The wait itself:
//! * macOS: `kevent(2)` with the deadline as a one-shot `EVFILT_TIMER` in
//!   nanoseconds marked `NOTE_CRITICAL` (exempt from timer coalescing).
//!   `poll(2)` counts whole milliseconds and is coalesced as well: measured
//!   on an M1 Pro, a 300 us wait returned ~960 us late, a 2.3 ms one ~1.46 ms
//!   late and a 16 ms one (an animation frame) ~2 ms late; a plain `kevent`
//!   timeout is coalesced alike (~2 ms at 16 ms). The critical timer returned
//!   within 13-23 us of each deadline.
//! * Linux/Android: `ppoll(2)` (nanosecond timeout).
//! * Other Unix: `poll(2)`, rounded up to whole milliseconds.
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

/// Write end, shared by every [`super::LoopHandle`]. Posters write only when
/// the loop sleeps and nobody has woken it yet (see `Inbox::sleeping`), so a
/// burst of posts costs one write per sleep.
pub(super) struct Notifier(OwnedFd);

/// Read end, owned by the loop. Once every notifier is gone the pipe reports
/// end-of-file for good, so later waits sleep on no descriptor (`hup`).
pub(super) struct Sleeper {
    read: OwnedFd,
    hup: std::cell::Cell<bool>,
    #[cfg(target_os = "macos")]
    kq: kq::Queue,
}

pub(super) fn pair() -> std::io::Result<(Sleeper, std::sync::Arc<Notifier>)> {
    let (read, write) = pipe()?;
    Ok((
        Sleeper {
            read,
            hup: std::cell::Cell::new(false),
            #[cfg(target_os = "macos")]
            kq: kq::Queue::new(),
        },
        std::sync::Arc::new(Notifier(write)),
    ))
}

fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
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
    Ok((read, write))
}

/// Rebind the existing descriptors so every already-cloned notifier uses
/// the child's pipe. Replacing just the loop's Arc would strand handles.
pub(super) unsafe fn reset_after_fork(sleeper: &Sleeper, notifier: &Notifier) -> std::io::Result<()> {
    let (fresh_read, fresh_write) = pipe()?;
    for (source, target) in
        [(fresh_read.as_raw_fd(), sleeper.read.as_raw_fd()), (fresh_write.as_raw_fd(), notifier.0.as_raw_fd())]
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
    sleeper.hup.set(false);
    sleeper.reset_queue();
    Ok(())
}

impl Notifier {
    /// Wakes the loop. A full pipe (EAGAIN) already holds a pending wake;
    /// EPIPE means the loop is gone and the post already failed or the task
    /// can never run; EINTR is retried. Anything else is a programming error
    /// (bad descriptor): surfaced in debug builds.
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
    /// A new kernel queue for the wait (after a fork: the parent's is not
    /// inherited). Nothing to do where the wait is `poll(2)`.
    pub(super) fn reset_queue(&self) {
        #[cfg(target_os = "macos")]
        self.kq.reset();
    }

    /// Sleeps until `wait` elapses (forever when `None`) or a notifier
    /// writes or every notifier is gone. Returns whether a notifier
    /// still exists (`false` once the write end is closed everywhere).
    pub(super) fn sleep(&self, wait: Option<Duration>, watch: Option<&super::FdWatch>) -> bool {
        // Not while the owner has yet to hear of the last wake: a readable
        // descriptor (or one closed at the other end) stays ready and would
        // spin the wait until `take_ready()`.
        let watched = watch.filter(|w| !w.ready.get()).and_then(|w| {
            let events =
                (if w.read.get() { libc::POLLIN } else { 0 }) | (if w.write.get() { libc::POLLOUT } else { 0 });
            (events != 0).then_some(libc::pollfd { fd: w.fd, events, revents: 0 })
        });
        let mut fds = [libc::pollfd { fd: self.read.as_raw_fd(), events: libc::POLLIN, revents: 0 }; 7];
        let mut nfds = 0;
        let pipe_watched = !self.hup.get();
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
        if nfds == 0 && wait.is_none() {
            // Nothing could ever wake this wait: callers never ask for it.
            return false;
        }
        let n = self.wait(&mut fds[..nfds], pipe_watched, wait);
        if n < 0 {
            let err = std::io::Error::last_os_error();
            // EINTR: the caller recomputes its wait and sleeps again.
            debug_assert!(err.raw_os_error() == Some(libc::EINTR), "event loop wait failed: {err}");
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
        // Drain the pending wake bytes (one per sleep normally). A short read
        // or EAGAIN ends the drain; EINTR retries; anything else is a
        // programming error (bad descriptor).
        let mut buf = [0u8; 64];
        let mut eof = false;
        loop {
            // SAFETY: valid buffer and descriptor; non-blocking read.
            let got = unsafe { libc::read(self.read.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if got > 0 {
                if (got as usize) < buf.len() && pipe.revents & libc::POLLHUP == 0 {
                    break;
                }
                continue;
            }
            if got == 0 {
                eof = true; // write end closed everywhere
                break;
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
        if eof || pipe.revents & libc::POLLHUP != 0 {
            self.hup.set(true);
            #[cfg(target_os = "macos")]
            self.kq.forget_pipe(self.read.as_raw_fd());
            return false;
        }
        true
    }

    /// poll(2) semantics over `fds` (`fds[0]` is the wake pipe when
    /// `pipe_watched`): fills `revents`, returns the count of ready entries
    /// or -1 with `errno` set.
    #[cfg(target_os = "macos")]
    fn wait(&self, fds: &mut [libc::pollfd], pipe_watched: bool, wait: Option<Duration>) -> i32 {
        self.kq.poll(fds, pipe_watched, wait)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn wait(&self, fds: &mut [libc::pollfd], _pipe_watched: bool, wait: Option<Duration>) -> i32 {
        let ts = wait.map(|w| libc::timespec {
            tv_sec: libc::time_t::try_from(w.as_secs()).unwrap_or(libc::time_t::MAX),
            tv_nsec: w.subsec_nanos() as _,
        });
        let tsp = ts.as_ref().map_or(std::ptr::null(), |t| t as *const libc::timespec);
        // SAFETY: `fds` are initialized pollfds; `tsp` is null or valid.
        unsafe { libc::ppoll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, tsp, std::ptr::null()) }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    fn wait(&self, fds: &mut [libc::pollfd], _pipe_watched: bool, wait: Option<Duration>) -> i32 {
        // poll(2) counts whole milliseconds: round up so the loop never
        // wakes before a deadline and spins.
        let timeout = match wait {
            None => -1,
            Some(w) => i32::try_from(w.as_millis() + u128::from(w.subsec_nanos() % 1_000_000 != 0)).unwrap_or(i32::MAX),
        };
        if fds.is_empty() {
            // SAFETY: zero descriptors; poll only sleeps.
            return unsafe { libc::poll(std::ptr::null_mut(), 0, timeout.max(0)) };
        }
        // SAFETY: `fds` are initialized pollfds.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) }
    }
}

/// The wait on macOS: `kevent(2)` with poll(2)'s interface.
///
/// The wake pipe stays registered (level-triggered) from the first wait on.
/// A watched descriptor is registered one-shot for each wait it takes part
/// in, and what did not fire is deleted at the start of the next wait: no
/// registration outlives the interest that asked for it, and a descriptor
/// that was closed meanwhile (the kernel drops its registrations) costs one
/// early return at most. The deadline is a one-shot critical timer.
#[cfg(target_os = "macos")]
mod kq {
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    /// `udata` of the wake pipe's registration.
    const PIPE: usize = usize::MAX;
    /// `udata` of deletions (their errors are ignored).
    const DELETE: usize = usize::MAX - 1;
    /// `ident` of the deadline timer (its own namespace, not a descriptor).
    const TIMER: usize = 1;

    pub(super) struct Queue {
        /// The kernel queue (-1: not made yet) and the process that made it.
        fd: Cell<i32>,
        pid: Cell<u32>,
        /// The wake pipe is registered on `fd`.
        pipe: Cell<bool>,
        /// One-shot registrations of watched descriptors that may not have
        /// fired yet: (descriptor, filter).
        armed: RefCell<Vec<(i32, i16)>>,
        timer: Cell<bool>,
    }

    fn change(ident: usize, filter: i16, flags: u16, fflags: u32, data: isize, udata: usize) -> libc::kevent {
        libc::kevent { ident, filter, flags, fflags, data, udata: udata as *mut libc::c_void }
    }

    impl Queue {
        pub(super) fn new() -> Queue {
            Queue {
                fd: Cell::new(-1),
                pid: Cell::new(0),
                pipe: Cell::new(false),
                armed: RefCell::new(Vec::new()),
                timer: Cell::new(false),
            }
        }

        /// Drops this process's queue (if any) and starts over. A queue made
        /// by another process (before a fork) is not inherited and its
        /// descriptor number is not ours to close.
        pub(super) fn reset(&self) {
            let fd = self.fd.replace(-1);
            if fd >= 0 && self.pid.get() == std::process::id() {
                // SAFETY: our own kqueue descriptor.
                unsafe { libc::close(fd) };
            }
            self.pipe.set(false);
            self.armed.borrow_mut().clear();
            self.timer.set(false);
        }

        /// The pipe hung up: it stays readable, so it leaves the queue.
        pub(super) fn forget_pipe(&self, pipe: i32) {
            if self.pipe.replace(false) && self.fd.get() >= 0 {
                let ch = change(pipe as usize, libc::EVFILT_READ, libc::EV_DELETE, 0, 0, DELETE);
                // SAFETY: valid queue and change list; no events requested.
                unsafe { libc::kevent(self.fd.get(), &ch, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
            }
        }

        /// The queue of this process, made on first use (and again in a
        /// forked child that did not reset it).
        fn queue(&self) -> i32 {
            let pid = std::process::id();
            if self.fd.get() >= 0 && self.pid.get() != pid {
                self.reset();
            }
            if self.fd.get() < 0 {
                // SAFETY: plain syscall.
                let fd = unsafe { libc::kqueue() };
                if fd >= 0 {
                    // SAFETY: valid descriptor.
                    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
                }
                self.fd.set(fd);
                self.pid.set(pid);
            }
            self.fd.get()
        }

        pub(super) fn poll(&self, fds: &mut [libc::pollfd], pipe_watched: bool, wait: Option<Duration>) -> i32 {
            let kq = self.queue();
            if kq < 0 {
                return -1;
            }
            let mut changes = [change(0, 0, 0, 0, 0, 0); 24];
            let mut nc = 0;
            let mut push = |ch: libc::kevent, nc: &mut usize| {
                changes[*nc] = ch;
                *nc += 1;
            };
            let mut armed = self.armed.borrow_mut();
            for (fd, filter) in armed.drain(..) {
                push(change(fd as usize, filter, libc::EV_DELETE, 0, 0, DELETE), &mut nc);
            }
            if self.timer.replace(false) {
                push(change(TIMER, libc::EVFILT_TIMER, libc::EV_DELETE, 0, 0, DELETE), &mut nc);
            }
            if pipe_watched && !self.pipe.get() {
                push(change(fds[0].fd as usize, libc::EVFILT_READ, libc::EV_ADD, 0, 0, PIPE), &mut nc);
                self.pipe.set(true);
            }
            let first = usize::from(pipe_watched);
            for (i, p) in fds.iter().enumerate().skip(first) {
                for (bit, filter) in [(libc::POLLIN, libc::EVFILT_READ), (libc::POLLOUT, libc::EVFILT_WRITE)] {
                    if p.events & bit != 0 {
                        push(change(p.fd as usize, filter, libc::EV_ADD | libc::EV_ONESHOT, 0, 0, i), &mut nc);
                        armed.push((p.fd, filter));
                    }
                }
            }
            let zero = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            let mut tsp: *const libc::timespec = std::ptr::null();
            match wait {
                Some(w) if w.is_zero() => tsp = &zero,
                Some(w) => {
                    let ns = isize::try_from(w.as_nanos()).unwrap_or(isize::MAX);
                    push(
                        change(
                            TIMER,
                            libc::EVFILT_TIMER,
                            libc::EV_ADD | libc::EV_ONESHOT,
                            libc::NOTE_NSECONDS | libc::NOTE_CRITICAL,
                            ns,
                            TIMER,
                        ),
                        &mut nc,
                    );
                    self.timer.set(true);
                }
                None => {}
            }
            let mut events = [change(0, 0, 0, 0, 0, 0); 32];
            // SAFETY: valid queue, change list of `nc` entries, event buffer
            // of its length, timeout null or valid.
            let n =
                unsafe { libc::kevent(kq, changes.as_ptr(), nc as i32, events.as_mut_ptr(), events.len() as i32, tsp) };
            if n < 0 {
                // Unknown which changes applied: the next wait deletes them
                // again (a deletion that finds nothing is ignored).
                return -1;
            }
            for p in fds.iter_mut() {
                p.revents = 0;
            }
            for ev in &events[..n as usize] {
                let udata = ev.udata as usize;
                if ev.flags & libc::EV_ERROR != 0 {
                    // A failed registration of a watched descriptor (closed,
                    // say) is what poll(2) reports as POLLNVAL.
                    if udata < fds.len() && ev.data != 0 {
                        fds[udata].revents |= libc::POLLNVAL;
                        armed.retain(|&(fd, filter)| !(fd as usize == ev.ident && filter == ev.filter));
                    }
                    continue;
                }
                if ev.filter == libc::EVFILT_TIMER {
                    if udata == TIMER {
                        self.timer.set(false);
                    }
                    continue;
                }
                let eof = if ev.flags & libc::EV_EOF != 0 { libc::POLLHUP } else { 0 };
                let ready = if ev.filter == libc::EVFILT_WRITE { libc::POLLOUT } else { libc::POLLIN };
                if udata == PIPE {
                    if pipe_watched {
                        fds[0].revents |= ready | eof;
                    }
                } else if udata < fds.len() {
                    fds[udata].revents |= ready | eof;
                    // One-shot: it is gone now.
                    armed.retain(|&(fd, filter)| !(fd as usize == ev.ident && filter == ev.filter));
                }
            }
            fds.iter().filter(|p| p.revents != 0).count() as i32
        }
    }

    impl Drop for Queue {
        fn drop(&mut self) {
            self.reset();
        }
    }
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
        let parent_fd = unsafe { libc::dup(sleeper.read.as_raw_fd()) };
        assert!(parent_fd >= 0);
        let parent = unsafe { OwnedFd::from_raw_fd(parent_fd) };
        let parent_write_fd = unsafe { libc::dup(notifier.0.as_raw_fd()) };
        assert!(parent_write_fd >= 0);
        let _parent_write = unsafe { OwnedFd::from_raw_fd(parent_write_fd) };
        // SAFETY: no concurrent users can access these test-owned descriptors.
        unsafe { reset_after_fork(&sleeper, &notifier) }.unwrap();
        existing_handle.notify();
        let mut byte = 0u8;
        assert_eq!(unsafe { libc::read(parent.as_raw_fd(), (&mut byte as *mut u8).cast(), 1) }, -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EAGAIN));
        assert_eq!(unsafe { libc::read(sleeper.read.as_raw_fd(), (&mut byte as *mut u8).cast(), 1) }, 1);
    }

    /// The wait wakes for the pipe and for its deadline, close to it.
    #[test]
    fn sleep_wakes_for_a_notify_and_near_its_deadline() {
        let (sleeper, notifier) = pair().unwrap();
        notifier.notify();
        let t = std::time::Instant::now();
        assert!(sleeper.sleep(Some(Duration::from_secs(5)), None));
        assert!(t.elapsed() < Duration::from_secs(1));
        // Drained: the next wait runs to its deadline.
        let mut late = Vec::new();
        for _ in 0..20 {
            let t = std::time::Instant::now();
            assert!(sleeper.sleep(Some(Duration::from_micros(1500)), None));
            let e = t.elapsed();
            assert!(e >= Duration::from_micros(1500), "woke early: {e:?}");
            late.push(e - Duration::from_micros(1500));
        }
        late.sort();
        // poll(2) elsewhere rounds to whole milliseconds.
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
        assert!(late[10] < Duration::from_micros(800), "median lateness {:?}", late[10]);
        drop(notifier);
        assert!(!sleeper.sleep(Some(Duration::from_secs(5)), None), "hung up");
        let t = std::time::Instant::now();
        assert!(!sleeper.sleep(Some(Duration::from_millis(20)), None));
        assert!(t.elapsed() >= Duration::from_millis(20));
    }
}
