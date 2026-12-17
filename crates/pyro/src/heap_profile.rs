//! Sampling profile of the live Rust heap (feature `heap-profile`; not in
//! shipped builds). Answers "who owns the Rust heap right now" for a running
//! `serve`, fork children included, without slowing it enough to change what
//! it does.
//!
//! `PYRO_HEAP_PROFILE=<path prefix>` turns it on. Every
//! `PYRO_HEAP_PROFILE_INTERVAL` bytes a thread allocates (4096 by
//! default, on average: each gap is drawn between half and one and a half
//! times that, so a loop that allocates a fixed number of bytes per turn does
//! not hand every sample to the same one of its allocations) the allocation
//! that crosses the mark is recorded with its call stack and stands for the
//! bytes since the last one; freeing it removes them. `SIGUSR2` asks for a
//! dump, written by the next allocation of any thread to
//! `<prefix>.<pid>.<n>.heap`:
//!
//! ```text
//! load 0x<address of the executable's Mach-O header> interval <bytes>
//! <live bytes> <live samples> <return address> <return address> ...
//! ```
//!
//! one line per call stack, innermost frame first. `bench/scripts/heap-profile.mjs`
//! turns the addresses into symbols (`atos`) and sums by owner.
//!
//! Two more files say what the allocator holds beyond the live bytes:
//! `<prefix>.<pid>.<n>.areas`, one line per allocator page (`dump_areas`), and
//! `<prefix>.<pid>.<n>.sparse.heap`, the same profile restricted to the
//! samples in pages of small and medium blocks that are less than half in
//! use: the owners whose few live blocks keep mostly free pages.
//!
//! Allocations made before `main` and by the profiler itself are not counted;
//! JavaScriptCore's own heap is not Rust's and is not seen at all.

use rustc_hash::FxHashMap;
use std::alloc::{GlobalAlloc, Layout};
use std::cell::Cell;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
use std::sync::Mutex;

/// Lock-free counting filter of the live samples, so that `freed()` skips
/// the `STATE` lock for the blocks that were never sampled (nearly all).
/// Each slot counts the entries of `State::live` whose address hashes to it:
/// raised when a sample is added, lowered when one is removed, so a slot
/// goes back to zero once its samples are freed. A plain bitset only ever
/// gained bits: after a few million samples every bit was set and every
/// free in the process took the lock.
const FILTER_SLOTS: usize = 1 << 16; // 128 KiB (2 bytes per slot), untouched until used
static SAMPLED_FILTER: [AtomicU16; FILTER_SLOTS] = [const { AtomicU16::new(0) }; FILTER_SLOTS];

#[inline]
fn filter_slot(addr: usize) -> usize {
    (addr.wrapping_mul(0x9e37_79b9_7f4a_7c15_u64 as usize) >> 20) & (FILTER_SLOTS - 1)
}

#[inline]
fn filter_inc(slot: usize) {
    // Saturate at u16::MAX rather than wrapping back to 0.
    let _ = SAMPLED_FILTER[slot].try_update(Ordering::Release, Ordering::Relaxed, |v| v.checked_add(1));
}

#[inline]
fn filter_dec(slot: usize) {
    // Leave saturated slots pinned at u16::MAX so live entries are never hidden.
    let _ = SAMPLED_FILTER[slot].try_update(Ordering::Release, Ordering::Relaxed, |v| {
        if v == 0 || v == u16::MAX { None } else { Some(v - 1) }
    });
}

/// The global allocator of a `heap-profile` build: mimalloc, watched.
pub struct Profiled(pub mimalloc::MiMalloc);

static ENABLED: AtomicBool = AtomicBool::new(false);
static DUMP_REQUESTED: AtomicBool = AtomicBool::new(false);
static INTERVAL: AtomicUsize = AtomicUsize::new(4096);

/// A thread's sampling state, one thread-local for the allocation path.
struct Tls {
    /// Set while the profiler itself runs: what it allocates is not sampled.
    busy: Cell<bool>,
    /// Bytes this thread allocated since its last sample.
    since: Cell<usize>,
    /// The gap to this thread's next sample (0: not drawn yet).
    gap: Cell<usize>,
    /// The state of the generator that draws the gaps (0: not seeded yet).
    seed: Cell<u64>,
}

thread_local! {
    static TLS: Tls = const {
        Tls { busy: Cell::new(false), since: Cell::new(0), gap: Cell::new(0), seed: Cell::new(0) }
    };
}

/// The bytes until a thread's next sample: `interval` on average, uniform
/// between half and one and a half times it.
fn next_gap(interval: usize, seed: u64, tls: &Tls) -> (usize, u64) {
    // xorshift64*, seeded per thread from the address of its state.
    let mut x = if seed == 0 { 0x9e37_79b9_7f4a_7c15 ^ (tls as *const Tls as u64) } else { seed };
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    let r = x.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33;
    (interval / 2 + (r as usize) % interval.max(1), x)
}

/// Frames kept per sample, after the profiler's own.
const DEPTH: usize = 40;

struct State {
    prefix: String,
    dumps: u32,
    /// Sampled live block → (call stack, bytes it stands for).
    live: FxHashMap<usize, (u32, u32)>,
    stacks: FxHashMap<Box<[usize]>, u32>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// Reads the environment; call first thing in `main`.
pub fn init() {
    let Ok(prefix) = std::env::var("PYRO_HEAP_PROFILE") else { return };
    if let Some(interval) = std::env::var("PYRO_HEAP_PROFILE_INTERVAL").ok().and_then(|v| v.parse().ok()) {
        INTERVAL.store(interval, Ordering::Relaxed);
    }
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(State { prefix, dumps: 0, live: FxHashMap::default(), stacks: FxHashMap::default() });
    extern "C" fn request_dump(_signal: libc::c_int) {
        DUMP_REQUESTED.store(true, Ordering::Relaxed);
    }
    // SAFETY: the handler only stores to an atomic.
    unsafe { libc::signal(libc::SIGUSR2, request_dump as *const () as libc::sighandler_t) };
    ENABLED.store(true, Ordering::Relaxed);
}

/// Runs `f` unless the profiler is already running on this thread.
fn guarded(tls: &Tls, f: impl FnOnce()) {
    if !tls.busy.replace(true) {
        f();
        tls.busy.set(false);
    }
}

#[inline]
fn allocated(ptr: *mut u8, size: usize) {
    if !ENABLED.load(Ordering::Relaxed) || ptr.is_null() {
        return;
    }
    let _ = TLS.try_with(|tls| {
        if tls.busy.get() {
            return;
        }
        let since = tls.since.get() + size;
        tls.since.set(since);
        let mut gap = tls.gap.get();
        if gap == 0 {
            let (next, seed) = next_gap(INTERVAL.load(Ordering::Relaxed), tls.seed.get(), tls);
            tls.gap.set(next);
            tls.seed.set(seed);
            gap = next;
        }
        let sample = since >= gap;
        if !sample && !DUMP_REQUESTED.load(Ordering::Relaxed) {
            return;
        }
        guarded(tls, || {
            if sample {
                tls.since.set(0);
                let (next, seed) = next_gap(INTERVAL.load(Ordering::Relaxed), tls.seed.get(), tls);
                tls.gap.set(next);
                tls.seed.set(seed);
                record(ptr as usize, since);
            }
            if DUMP_REQUESTED.swap(false, Ordering::Relaxed) {
                dump();
            }
        });
    });
}

/// Adds the block at `addr`, standing for `bytes`, to the live samples with
/// the call stack that allocated it. Never inlined, so that the first frame
/// is always this function's own and the only one dropped; the allocator's
/// frames after it (`pyro::heap_profile`, `__rust_alloc`, ...) are kept, and
/// `bench/scripts/heap-profile.mjs` passes over them.
#[cold]
#[inline(never)]
fn record(addr: usize, bytes: usize) {
    const KEPT: usize = DEPTH + 3;
    let mut frames = [std::ptr::null_mut::<libc::c_void>(); KEPT + 1];
    // SAFETY: `backtrace` writes at most the given number of frames.
    let count = unsafe { libc::backtrace(frames.as_mut_ptr(), frames.len() as libc::c_int) } as usize;
    let mut stack = [0usize; KEPT];
    let frames = &frames[1.min(count)..count];
    for (to, from) in stack.iter_mut().zip(frames) {
        *to = *from as usize;
    }
    let stack = &stack[..frames.len()];
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = state.as_mut() else { return };
    // A stack seen before (most samples) is found without boxing it.
    let id = match state.stacks.get(stack) {
        Some(id) => *id,
        None => {
            let id = state.stacks.len() as u32;
            state.stacks.insert(stack.into(), id);
            id
        }
    };
    // A block freed while the profiler ran on its thread kept its entry: its
    // address, sampled again, replaces it and is counted once.
    if state.live.insert(addr, (id, bytes.min(u32::MAX as usize) as u32)).is_none() {
        filter_inc(filter_slot(addr));
    }
}

#[inline]
fn freed(ptr: *mut u8) {
    if !ENABLED.load(Ordering::Relaxed) || ptr.is_null() {
        return;
    }
    let addr = ptr as usize;
    let slot = filter_slot(addr);
    if SAMPLED_FILTER[slot].load(Ordering::Acquire) == 0 {
        return;
    }
    let _ = TLS.try_with(|tls| {
        guarded(tls, || {
            if let Some(state) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                if state.live.remove(&addr).is_some() {
                    filter_dec(slot);
                }
            }
        });
    });
}

fn load_address() -> usize {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn _dyld_get_image_header(index: u32) -> *const libc::c_void;
        }
        // SAFETY: image 0 is the executable and always exists.
        unsafe { _dyld_get_image_header(0) as usize }
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
}

fn dump() {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = state.as_mut() else { return };
    let mut by_stack: FxHashMap<u32, (u64, u64)> = FxHashMap::default();
    for (id, bytes) in state.live.values() {
        let entry = by_stack.entry(*id).or_default();
        entry.0 += u64::from(*bytes);
        entry.1 += 1;
    }
    let path = format!("{}.{}.{}.heap", state.prefix, std::process::id(), state.dumps);
    // What the profiler itself holds in the same heap: every call stack
    // seen so far, and one entry per live sample.
    let own = state.stacks.keys().map(|s| s.len() * 8).sum::<usize>()
        + state.stacks.capacity() * 21
        + state.live.capacity() * 17;
    let mut pages = dump_areas(&format!("{}.{}.{}.areas", state.prefix, std::process::id(), state.dumps), own);
    // The samples that sit in a page of small or medium blocks with less
    // than half of its committed bytes in use: who keeps the allocator's
    // mostly free pages. A second profile in the same format.
    pages.sort_unstable_by_key(|row| row[5]);
    let mut sparse: FxHashMap<u32, (u64, u64)> = FxHashMap::default();
    for (at, (id, bytes)) in &state.live {
        let next = pages.partition_point(|row| row[5] <= *at);
        let Some(&[size, reserved, committed, used, _, start]) = next.checked_sub(1).map(|i| &pages[i]) else { continue };
        if *at < start + reserved && size <= 65536 && used * 2 < committed {
            let entry = sparse.entry(*id).or_default();
            entry.0 += u64::from(*bytes);
            entry.1 += 1;
        }
    }
    let sparse_path = format!("{}.{}.{}.sparse.heap", state.prefix, std::process::id(), state.dumps);
    state.dumps += 1;
    for (path, by_stack) in [(path, by_stack), (sparse_path, sparse)] {
        let Ok(file) = std::fs::File::create(&path) else { return };
        let mut out = std::io::BufWriter::new(file);
        let _ = writeln!(out, "load {:#x} interval {}", load_address(), INTERVAL.load(Ordering::Relaxed));
        for (stack, id) in &state.stacks {
            let Some((bytes, samples)) = by_stack.get(id) else { continue };
            let _ = write!(out, "{bytes} {samples}");
            for frame in stack.iter() {
                let _ = write!(out, " {frame:#x}");
            }
            let _ = writeln!(out);
        }
    }
}

/// What the allocator holds against what is in use (returned as rows of
/// block size, reserved, committed, in use, thread, first block): one line
/// `<block size> <bytes reserved> <bytes committed> <bytes in use> <thread>`
/// per allocator page, after `# profiler <bytes>` (what the profiler's own
/// tables hold) and `# thread <id>` (the dumping thread). `<thread>` is the
/// page's owner as mimalloc numbers threads, 0 or 4 for a page whose thread
/// ended. The difference between the heap's footprint and the live bytes of
/// the profile is here: pages kept for a few live blocks, and pages of
/// threads that have not collected. Read while other threads allocate, so
/// the counts are approximate.
fn dump_areas(path: &str, profiler: usize) -> Vec<[usize; 6]> {
    use std::ffi::c_void;
    #[repr(C)]
    struct Area {
        blocks: *mut c_void,
        reserved: usize,
        committed: usize,
        used: usize,
        block_size: usize,
        full_block_size: usize,
        /// The `mi_page_t`, whose first word is its thread's id and two flag
        /// bits (mimalloc v3's layout: this is a diagnostic build).
        page: *const usize,
    }
    type Visitor = extern "C" fn(*const c_void, *const Area, *mut c_void, usize, *mut c_void) -> bool;
    unsafe extern "C" {
        fn mi_heap_main() -> *mut c_void;
        fn mi_heap_visit_blocks(heap: *mut c_void, visit_blocks: bool, visitor: Visitor, arg: *mut c_void) -> bool;
    }
    /// (block size, reserved, committed, in use, thread, first block).
    type Row = [usize; 6];
    extern "C" fn visit(_heap: *const c_void, area: *const Area, _block: *mut c_void, _size: usize, arg: *mut c_void) -> bool {
        // SAFETY: mimalloc passes a valid area and the vector given below.
        let (area, rows) = unsafe { (&*area, &mut *(arg as *mut Vec<Row>)) };
        // No allocation in here: the visitor runs inside the allocator.
        if rows.len() < rows.capacity() {
            // SAFETY: the page outlives the visit of its area.
            let thread = unsafe { area.page.read_volatile() } & !3;
            rows.push([
                area.full_block_size,
                area.reserved,
                area.committed,
                area.used * area.full_block_size,
                thread,
                area.blocks as usize,
            ]);
        }
        true
    }
    let mut rows: Vec<Row> = Vec::with_capacity(16384);
    // A block of this thread's, to name the thread as mimalloc does.
    let probe = Box::new(0u64);
    // SAFETY: mimalloc's public API; the visitor only reads the area.
    unsafe { mi_heap_visit_blocks(mi_heap_main(), false, visit, (&raw mut rows).cast()) };
    let at = &raw const *probe as usize;
    let me = rows.iter().find(|r| r[0] <= 64 && (r[5]..r[5] + r[1]).contains(&at)).map_or(0, |r| r[4]);
    let Ok(file) = std::fs::File::create(path) else { return rows };
    let mut out = std::io::BufWriter::new(file);
    rows.sort_unstable();
    let _ = writeln!(out, "# profiler {profiler}");
    let _ = writeln!(out, "# thread {me}");
    for [size, reserved, committed, used, thread, _] in &rows {
        let _ = writeln!(out, "{size} {reserved} {committed} {used} {thread}");
    }
    rows
}

// SAFETY: every call is forwarded to mimalloc unchanged; the bookkeeping
// around it never touches the block.
unsafe impl GlobalAlloc for Profiled {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { self.0.alloc(layout) };
        allocated(ptr, layout.size());
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { self.0.alloc_zeroed(layout) };
        allocated(ptr, layout.size());
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        freed(ptr);
        unsafe { self.0.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        freed(ptr);
        let new = unsafe { self.0.realloc(ptr, layout, new_size) };
        allocated(new, new_size);
        new
    }
}
