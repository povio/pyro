//! The `fork()` call of fork mode, made so that the child has the parent's
//! JIT code.
//!
//! A template's pages have run JavaScript, so its heap is full of pointers
//! into JavaScriptCore's JIT pool (thunks, baseline code, inline caches). A
//! child is only usable if it has that memory at the same addresses.
//!
//! macOS copies most memory to a fork child lazily, but a `MAP_JIT` region
//! page by page during `fork()`, in a wait a signal may end
//! (`vm_map_fork_copy` -> `vm_object_copy_slowly` with `THREAD_ABORTSAFE`,
//! xnu `osfmk/vm`). When a page of the region is not there at once (another
//! thread holds it busy, the compressor holds it, no page is free) and a
//! signal for the forking thread has arrived since `fork()` began, the copy
//! gives up, and the kernel leaves the region out of the child without
//! failing the `fork()`. A template gets SIGCHLD whenever a child of it
//! exits, which is all the time under a test run. The child then died on its
//! first JavaScript call: a jump to an address in no region (SIGSEGV with
//! the PC inside the parent's pool), seen by its client only as a closed
//! connection.
//!
//! So [`fork`] blocks every signal on the calling thread across the call:
//! a blocked signal stays pending and interrupts nothing. And since nothing
//! else says that the kernel copied the region, the child looks before it
//! goes on, and a child without it is thrown away and forked again.

use std::os::fd::RawFd;

/// How often a fork whose child lost the JIT memory is made again.
const ATTEMPTS: usize = 4;

/// A batch of `fork()` calls sharing one signal mask and (for checked forks)
/// one verdict pipe.
pub(crate) struct Batch {
    regions: &'static [jit::Region],
    verdict: Option<(RawFd, RawFd)>,
    mask: libc::sigset_t,
    active: bool,
}

impl Batch {
    /// Blocks signals across the calling thread until [`Self::finish_parent`] or
    /// drop (or child return).
    ///
    /// # Safety
    /// As `fork()`: the calling thread is the only one any child goes on with.
    pub(crate) unsafe fn begin() -> Self {
        let regions = jit::regions();
        let mask = block_signals();
        Batch { regions, verdict: None, mask, active: true }
    }

    /// Checked fork (`conn`, `template`), retrying if the child lost a JIT
    /// region and reusing the batch's signal mask and verdict pipe.
    ///
    /// # Safety
    /// Caller's `fork()` contract.
    pub(crate) unsafe fn fork_checked(&mut self) -> libc::pid_t {
        if !self.regions.is_empty() && self.verdict.is_none() {
            self.verdict = verdict_pipe();
        }
        for attempt in 1..=ATTEMPTS {
            // SAFETY: caller's contract; signals are blocked across the batch.
            let pid = unsafe { libc::fork() };
            let error = std::io::Error::last_os_error().raw_os_error();
            if pid == 0 {
                // SAFETY: child owns its copies of `verdict` and `mask`.
                unsafe { verify_in_child(self.regions, self.verdict.take()) };
                restore_signals(&self.mask);
                self.active = false;
                return 0;
            }
            if pid < 0 {
                if let Some(error) = error {
                    set_errno(error);
                }
                return pid;
            }
            let whole = match self.verdict {
                // SAFETY: signals are blocked; child writes 1 byte before exiting or returning.
                Some((read, _)) => unsafe { read_verdict(read, pid) },
                None => true,
            };
            if whole {
                return pid;
            }
            // SAFETY: our child, which has exited or is about to.
            unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
            eprintln!("pyro: fork: the child did not get the JIT memory (attempt {attempt} of {ATTEMPTS}), forking again");
        }
        set_errno(libc::EAGAIN);
        -1
    }

    /// Spare fork without blocking the parent on `verdict_pipe`: signals remain
    /// blocked across `fork()`, and the spare child checks its JIT regions and
    /// `_exit(0)`s immediately (closing its template socket) if any were lost.
    ///
    /// # Safety
    /// Caller's `fork()` contract.
    pub(crate) unsafe fn fork_spare(&mut self) -> libc::pid_t {
        // SAFETY: caller's contract; signals are blocked across the batch.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            if let Some((read, write)) = self.verdict.take() {
                // SAFETY: spare does not report over the batch verdict pipe.
                unsafe {
                    libc::close(read);
                    libc::close(write);
                }
            }
            if !self.regions.iter().all(jit::Region::mapped) {
                // SAFETY: ends the spare at once; closing its fds wakes the template.
                unsafe { libc::_exit(0) };
            }
            restore_signals(&self.mask);
            self.active = false;
            return 0;
        }
        if pid < 0 {
            if let Some(error) = std::io::Error::last_os_error().raw_os_error() {
                set_errno(error);
            }
        }
        pid
    }

    /// Pipelined checked fork for burst connections: allocates a per-child
    /// verdict pipe and forks without blocking on `read_verdict()` so multiple
    /// children can verify JIT regions and start up concurrently. Call
    /// [`Self::finish_pipelined`] on each returned `(pid, read)` in the parent.
    ///
    /// # Safety
    /// Caller's `fork()` contract.
    pub(crate) unsafe fn fork_pipelined(&mut self) -> (libc::pid_t, Option<RawFd>) {
        let verdict = if self.regions.is_empty() { None } else { verdict_pipe() };
        // SAFETY: caller's contract; signals are blocked across the batch.
        let pid = unsafe { libc::fork() };
        let error = std::io::Error::last_os_error().raw_os_error();
        if pid == 0 {
            if let Some((read, write)) = self.verdict.take() {
                // SAFETY: child does not use the batch's shared verdict pipe.
                unsafe {
                    libc::close(read);
                    libc::close(write);
                }
            }
            // SAFETY: child owns its copies of `verdict` and `mask`.
            unsafe { verify_in_child(self.regions, verdict) };
            restore_signals(&self.mask);
            self.active = false;
            return (0, None);
        }
        if pid < 0 {
            if let Some((read, write)) = verdict {
                // SAFETY: parent's ends of the unused per-child verdict pipe.
                unsafe {
                    libc::close(read);
                    libc::close(write);
                }
            }
            if let Some(error) = error {
                set_errno(error);
            }
            return (pid, None);
        }
        let read = verdict.map(|(read, write)| {
            // SAFETY: parent only reads the verdict.
            unsafe { libc::close(write) };
            read
        });
        (pid, read)
    }

    /// Completes a pipelined fork in the parent by reading the child's JIT
    /// verdict and closing `read`. Returns `false` (and reaps `pid`) if the
    /// child lost a JIT region and must be retried.
    ///
    /// # Safety
    /// Must only be called in the parent with `(pid, read)` returned by
    /// [`Self::fork_pipelined`].
    pub(crate) unsafe fn finish_pipelined(&mut self, pid: libc::pid_t, read: Option<RawFd>) -> bool {
        let whole = match read {
            // SAFETY: signals are blocked; child writes 1 byte before exiting or returning.
            Some(read) => unsafe {
                let whole = read_verdict(read, pid);
                libc::close(read);
                whole
            },
            None => true,
        };
        if !whole {
            // SAFETY: our child, which has exited or is about to.
            unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
            eprintln!("pyro: fork: pipelined child {pid} did not get the JIT memory, retrying");
        }
        whole
    }

    /// Closes the batch verdict pipe and restores the signal mask in the parent.
    ///
    /// # Safety
    /// Must only be called in the parent at the end of the batch.
    pub(crate) unsafe fn finish_parent(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        if let Some((read, write)) = self.verdict.take() {
            // SAFETY: parent's ends of the batch verdict pipe.
            unsafe {
                libc::close(read);
                libc::close(write);
            }
        }
        restore_signals(&self.mask);
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        // SAFETY: if still active, this is the parent (children clear `active`).
        unsafe { self.finish_parent() };
    }
}

/// Checks `regions` in the child, sends the verdict if `verdict` is open,
/// closes both ends, and exits immediately if any region is missing.
unsafe fn verify_in_child(regions: &[jit::Region], verdict: Option<(RawFd, RawFd)>) {
    let whole = regions.iter().all(jit::Region::mapped);
    if let Some((read, write)) = verdict {
        // SAFETY: both ends are this process's copies.
        unsafe {
            libc::close(read);
            libc::write(write, [u8::from(whole)].as_ptr().cast(), 1);
            libc::close(write);
        }
    }
    if !whole {
        // Nothing of this process is usable: its first JavaScript
        // call would jump into memory it does not have.
        // SAFETY: ends the process at once.
        unsafe { libc::_exit(0) };
    }
}

/// Reads the child's 1-byte JIT verification verdict from `read`.
unsafe fn read_verdict(read: RawFd, pid: libc::pid_t) -> bool {
    let mut byte = [1u8];
    // EOF (the child died before it answered) counts as whole:
    // whoever waits for the child learns of its end.
    let got = if pid > 0 { unsafe { libc::read(read, byte.as_mut_ptr().cast(), 1) } } else { 0 };
    got != 1 || byte[0] == 1
}

/// `fork()` whose child has the parent's JIT memory: the child's pid in the
/// parent, 0 in the child, -1 (with `errno`) when no child could be made.
///
/// # Safety
/// As `fork()`: the calling thread is the only one the child goes on with.
#[allow(dead_code)]
pub(crate) unsafe fn fork() -> libc::pid_t {
    // SAFETY: the caller's contract.
    unsafe { fork_checked(jit::regions(), || libc::fork()) }
}

/// [`fork`] over the regions the child must have, with the `fork()` itself
/// given (tests lose a region in it).
unsafe fn fork_checked(regions: &[jit::Region], mut fork: impl FnMut() -> libc::pid_t) -> libc::pid_t {
    for attempt in 1..=ATTEMPTS {
        let verdict = if regions.is_empty() { None } else { verdict_pipe() };
        let mask = block_signals();
        let pid = fork();
        let error = std::io::Error::last_os_error().raw_os_error();
        if pid == 0 {
            // SAFETY: child owns its copies of `verdict`.
            unsafe { verify_in_child(regions, verdict) };
            restore_signals(&mask);
            return 0;
        }
        let whole = match verdict {
            // SAFETY: both ends are this process's copies; signals are
            // still blocked, so the read is not interrupted.
            Some((read, write)) => unsafe {
                libc::close(write);
                let whole = read_verdict(read, pid);
                libc::close(read);
                whole
            },
            None => true,
        };
        restore_signals(&mask);
        if pid < 0 {
            if let Some(error) = error {
                set_errno(error);
            }
            return pid;
        }
        if whole {
            return pid;
        }
        // SAFETY: our child, which has exited or is about to.
        unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
        eprintln!("pyro: fork: the child did not get the JIT memory (attempt {attempt} of {ATTEMPTS}), forking again");
    }
    set_errno(libc::EAGAIN);
    -1
}

/// A pipe for the child's answer, both ends close-on-exec. Without one
/// (no descriptor left) the fork goes unchecked.
fn verdict_pipe() -> Option<(RawFd, RawFd)> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: `fds` has room for both ends.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return None;
        }
        for fd in fds {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    Some((fds[0], fds[1]))
}

/// Blocks every signal on this thread; the mask it had.
fn block_signals() -> libc::sigset_t {
    // SAFETY: both sets are valid for the calls.
    unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        let mut old: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::pthread_sigmask(libc::SIG_SETMASK, &all, &mut old);
        old
    }
}

fn restore_signals(mask: &libc::sigset_t) {
    // SAFETY: `mask` came from `block_signals`.
    unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, mask, std::ptr::null_mut()) };
}

pub(crate) fn get_errno() -> i32 {
    // SAFETY: the thread's own errno.
    unsafe {
        #[cfg(target_os = "macos")]
        {
            *libc::__error()
        }
        #[cfg(target_os = "linux")]
        {
            *libc::__errno_location()
        }
    }
}

pub(crate) fn set_errno(error: i32) {
    // SAFETY: the thread's own errno.
    unsafe {
        #[cfg(target_os = "macos")]
        {
            *libc::__error() = error;
        }
        #[cfg(target_os = "linux")]
        {
            *libc::__errno_location() = error;
        }
    }
}

/// JavaScriptCore's JIT memory in this process's address space.
#[cfg(target_os = "macos")]
mod jit {
    /// The tag JavaScriptCore maps its executable memory with
    /// (`VM_MEMORY_JAVASCRIPT_JIT_EXECUTABLE_ALLOCATOR`, `mach/vm_statistics.h`).
    pub(super) const TAG: u32 = 64;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(super) struct Region {
        pub(super) start: u64,
        pub(super) size: u64,
    }

    /// `vm_region_submap_short_info_64` (`mach/vm_region.h`, packed to 4).
    #[repr(C, packed(4))]
    #[derive(Default)]
    struct ShortInfo {
        protection: i32,
        max_protection: i32,
        inheritance: u32,
        offset: u64,
        user_tag: u32,
        ref_count: u32,
        shadow_depth: u16,
        external_pager: u8,
        share_mode: u8,
        is_submap: u32,
        behavior: i32,
        object_id: u32,
        user_wired_count: u16,
    }

    const VM_REGION_BASIC_INFO_64: i32 = 9;
    const VM_REGION_BASIC_INFO_COUNT_64: u32 = 9;

    unsafe extern "C" {
        fn mach_vm_region(
            task: libc::mach_port_t,
            address: *mut u64,
            size: *mut u64,
            flavor: i32,
            info: *mut i32,
            count: *mut u32,
            object_name: *mut libc::mach_port_t,
        ) -> libc::kern_return_t;
        fn mach_vm_region_recurse(
            task: libc::mach_port_t,
            address: *mut u64,
            size: *mut u64,
            depth: *mut u32,
            info: *mut i32,
            count: *mut u32,
        ) -> libc::kern_return_t;
        fn mach_port_deallocate(task: libc::mach_port_t, name: libc::mach_port_t) -> libc::kern_return_t;
    }

    /// The first region that ends after `address`, with its tag.
    fn region_from(address: u64) -> Option<(Region, u32)> {
        let mut start = address;
        let mut size = 0u64;
        // Depth 0: a submap (the shared cache) counts as one region.
        let mut depth = 0u32;
        let mut info = ShortInfo::default();
        let mut count = (std::mem::size_of::<ShortInfo>() / std::mem::size_of::<i32>()) as u32;
        // SAFETY: every pointer is to a local of the size the call is told.
        let result = unsafe {
            #[allow(deprecated)]
            let task = libc::mach_task_self();
            mach_vm_region_recurse(
                task,
                &mut start,
                &mut size,
                &mut depth,
                std::ptr::from_mut(&mut info).cast(),
                &mut count,
            )
        };
        (result == 0 && size > 0).then_some((Region { start, size }, info.user_tag))
    }

    impl Region {
        /// Whether this process has memory at the region's first address.
        pub(super) fn mapped(&self) -> bool {
            let mut start = self.start;
            let mut size = 0u64;
            let mut info = [0i32; VM_REGION_BASIC_INFO_COUNT_64 as usize];
            let mut count = VM_REGION_BASIC_INFO_COUNT_64;
            let mut object_name: libc::mach_port_t = 0;
            // SAFETY: every pointer is to a local sized for VM_REGION_BASIC_INFO_64.
            let result = unsafe {
                #[allow(deprecated)]
                let task = libc::mach_task_self();
                let kr = mach_vm_region(
                    task,
                    &mut start,
                    &mut size,
                    VM_REGION_BASIC_INFO_64,
                    info.as_mut_ptr(),
                    &mut count,
                    &mut object_name,
                );
                if object_name != 0 {
                    mach_port_deallocate(task, object_name);
                }
                kr
            };
            result == 0 && size > 0 && start <= self.start
        }
    }

    /// Every region of this process with JavaScriptCore's tag.
    pub(super) fn scan() -> Vec<Region> {
        let mut found = Vec::new();
        let mut address = 0u64;
        while let Some((region, tag)) = region_from(address) {
            if tag == TAG {
                found.push(region);
            }
            let Some(next) = region.start.checked_add(region.size) else { break };
            address = next;
        }
        found
    }

    /// The JIT regions of this process as they were at its first fork with
    /// any (or its ancestor's: a child has them where its parent did).
    /// JavaScriptCore reserves its pool once, with the first VM, so they are
    /// found once: the search walks the whole address space.
    pub(super) fn regions() -> &'static [Region] {
        static REGIONS: std::sync::OnceLock<Vec<Region>> = std::sync::OnceLock::new();
        if let Some(found) = REGIONS.get() {
            return found;
        }
        let found = scan();
        if found.is_empty() {
            return &[]; // no VM yet: look again at the next fork
        }
        REGIONS.get_or_init(|| found)
    }
}

/// Elsewhere a fork copies executable memory as it does any other.
#[cfg(not(target_os = "macos"))]
mod jit {
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(super) struct Region;

    impl Region {
        pub(super) fn mapped(&self) -> bool {
            true
        }
    }

    pub(super) fn regions() -> &'static [Region] {
        &[]
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    const SIZE: usize = 32 << 20;
    /// The part of the region that has pages (JIT code).
    const USED: usize = SIZE / 4;

    unsafe extern "C" {
        fn mach_vm_read_overwrite(
            task: libc::mach_port_t,
            address: u64,
            size: u64,
            data: u64,
            out_size: *mut u64,
        ) -> libc::kern_return_t;
    }

    /// A region as JavaScriptCore reserves its pool, with pages in its first quarter.
    fn jit_region() -> jit::Region {
        // SAFETY: a new anonymous mapping, written only while this thread may write JIT memory.
        unsafe {
            let start = libc::mmap(
                std::ptr::null_mut(),
                SIZE,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT,
                // The tag travels in the descriptor argument (VM_MAKE_TAG).
                (jit::TAG << 24) as i32,
                0,
            );
            assert_ne!(start, libc::MAP_FAILED, "{}", std::io::Error::last_os_error());
            libc::pthread_jit_write_protect_np(0);
            for offset in (0..USED).step_by(4096) {
                start.cast::<u8>().add(offset).write(0xd6);
            }
            libc::pthread_jit_write_protect_np(1);
            jit::Region { start: start as u64, size: SIZE as u64 }
        }
    }

    /// Runs this test again in a process of its own (it forks, and aims signals at itself).
    fn in_own_process(test: &str, marker: &str) -> bool {
        if std::env::var_os(marker).is_some() {
            return true;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(marker, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        false
    }

    #[test]
    fn the_jit_regions_of_the_process_are_found_by_their_tag() {
        let region = jit_region();
        assert!(jit::scan().contains(&region), "{region:?} not in {:?}", jit::scan());
        assert!(region.mapped());
        // SAFETY: the mapping made above, used by nothing else.
        unsafe { libc::munmap(region.start as *mut libc::c_void, SIZE) };
        assert!(!region.mapped());
        assert!(!jit::scan().contains(&region));
    }

    /// The kernel leaves a `MAP_JIT` region out of a fork child when a signal
    /// arrives while `fork()` waits for one of the region's pages. Here other
    /// threads keep the pages busy (they copy the region, as `fork()` does)
    /// and one more signals the forking thread, as children that exit do.
    /// With a plain `fork()` about one child in ten came up without the
    /// region (M1, macOS 27.2).
    #[test]
    fn a_signal_during_fork_does_not_cost_the_child_its_jit_memory() {
        if !in_own_process(
            "fork_call::tests::a_signal_during_fork_does_not_cost_the_child_its_jit_memory",
            "PYRO_FORK_CALL_SIGNAL_TEST",
        ) {
            return;
        }
        extern "C" fn ignore(_: libc::c_int) {}
        // SAFETY: a handler that does nothing.
        unsafe { libc::signal(libc::SIGCHLD, ignore as *const () as libc::sighandler_t) };
        let region = jit_region();
        static STOP: AtomicBool = AtomicBool::new(false);
        let forker = unsafe { libc::pthread_self() } as usize;
        let mut helpers = Vec::new();
        for _ in 0..4 {
            helpers.push(std::thread::spawn(move || {
                let mut copy = vec![0u8; USED];
                let mut copied = 0u64;
                while !STOP.load(Ordering::Relaxed) {
                    // SAFETY: reads this process's own region into `copy`, which is as large.
                    unsafe {
                        #[allow(deprecated)]
                        let task = libc::mach_task_self();
                        mach_vm_read_overwrite(task, region.start, USED as u64, copy.as_mut_ptr() as u64, &mut copied);
                    }
                }
            }));
        }
        helpers.push(std::thread::spawn(move || {
            while !STOP.load(Ordering::Relaxed) {
                // SAFETY: the forking thread outlives this one (it joins it).
                unsafe { libc::pthread_kill(forker as libc::pthread_t, libc::SIGCHLD) };
                std::thread::sleep(std::time::Duration::from_micros(5));
            }
        }));
        let mut lost = 0;
        for _ in 0..300 {
            // The regions to check are left out: this test is about what the
            // kernel does when signals are blocked, not about the second try.
            // SAFETY: the child only asks the kernel about its memory and exits.
            let pid = unsafe { fork_checked(&[], || libc::fork()) };
            assert!(pid >= 0, "{}", std::io::Error::last_os_error());
            if pid == 0 {
                // SAFETY: ends the child at once.
                unsafe { libc::_exit(if region.mapped() { 0 } else { 7 }) };
            }
            let mut status = 0;
            // SAFETY: our child.
            while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 {}
            lost += usize::from(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 7);
        }
        STOP.store(true, Ordering::Relaxed);
        for helper in helpers {
            helper.join().unwrap();
        }
        assert_eq!(lost, 0, "children without the parent's JIT region, of 300");
    }

    #[test]
    fn a_child_without_the_jit_memory_is_forked_again() {
        if !in_own_process(
            "fork_call::tests::a_child_without_the_jit_memory_is_forked_again",
            "PYRO_FORK_CALL_RETRY_TEST",
        ) {
            return;
        }
        let region = jit_region();
        let mut forks = 0;
        // SAFETY: each child only unmaps its copy of the region or exits.
        let pid = unsafe {
            fork_checked(&[region], || {
                forks += 1;
                let pid = libc::fork();
                if pid == 0 && forks < 3 {
                    // What the kernel does to the child of an interrupted copy.
                    libc::munmap(region.start as *mut libc::c_void, SIZE);
                }
                pid
            })
        };
        assert!(pid >= 0, "{}", std::io::Error::last_os_error());
        if pid == 0 {
            // SAFETY: ends the child at once.
            unsafe { libc::_exit(if region.mapped() { 0 } else { 7 }) };
        }
        assert_eq!(forks, 3, "the third child was the first with the region");
        let mut status = 0;
        // SAFETY: our child.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0, "the child handed out has the region");

        // A child that never has it: the fork fails instead of handing one out.
        // SAFETY: as above.
        let pid = unsafe {
            fork_checked(&[region], || {
                let pid = libc::fork();
                if pid == 0 {
                    libc::munmap(region.start as *mut libc::c_void, SIZE);
                }
                pid
            })
        };
        assert_eq!(pid, -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EAGAIN));
    }

    #[test]
    fn batch_reuses_verdict_pipe_and_runs_unchecked_spares() {
        if !in_own_process(
            "fork_call::tests::batch_reuses_verdict_pipe_and_runs_unchecked_spares",
            "PYRO_FORK_CALL_BATCH_TEST",
        ) {
            return;
        }
        let region = jit_region();
        // SAFETY: single-threaded test process; children only exit immediately.
        let mut batch = unsafe { Batch::begin() };
        let mut pids = Vec::new();
        for _ in 0..3 {
            let pid = unsafe { batch.fork_checked() };
            assert!(pid >= 0, "{}", std::io::Error::last_os_error());
            if pid == 0 {
                unsafe { libc::_exit(if region.mapped() { 0 } else { 7 }) };
            }
            pids.push(pid);
        }
        for _ in 0..2 {
            let pid = unsafe { batch.fork_spare() };
            assert!(pid >= 0, "{}", std::io::Error::last_os_error());
            if pid == 0 {
                unsafe { libc::_exit(if region.mapped() { 0 } else { 7 }) };
            }
            pids.push(pid);
        }
        unsafe { batch.finish_parent() };
        for pid in pids {
            let mut status = 0;
            assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
            assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);
        }
    }

    #[test]
    fn batch_pipelines_multiple_forks() {
        if !in_own_process(
            "fork_call::tests::batch_pipelines_multiple_forks",
            "PYRO_FORK_CALL_PIPELINED_TEST",
        ) {
            return;
        }
        let region = jit_region();
        // SAFETY: single-threaded test process; children only exit immediately.
        let mut batch = unsafe { Batch::begin() };
        let mut pending = Vec::new();
        for _ in 0..4 {
            let (pid, read) = unsafe { batch.fork_pipelined() };
            assert!(pid >= 0, "{}", std::io::Error::last_os_error());
            if pid == 0 {
                drop(pending);
                unsafe { libc::_exit(if region.mapped() { 0 } else { 7 }) };
            }
            pending.push((pid, read));
        }
        for (pid, read) in &pending {
            assert!(unsafe { batch.finish_pipelined(*pid, *read) });
        }
        unsafe { batch.finish_parent() };
        for (pid, _) in pending {
            let mut status = 0;
            assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
            assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);
        }
    }
}
