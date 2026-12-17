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

/// Lock-free counting filter for sampled live pointers so `freed()` can skip
/// `BUSY` TLS and `STATE` mutex locking for the >99% of allocations that were
/// never sampled — and stays unsaturated over long runs because counters are
/// decremented when sampled allocations are freed.
const FILTER_BUCKETS: usize = 65_536; // 128 KiB (2 bytes per bucket)
static SAMPLED_FILTER: [AtomicU16; FILTER_BUCKETS] = [const { AtomicU16::new(0) }; FILTER_BUCKETS];

#[inline]
fn filter_bucket(addr: usize) -> usize {
    let h = addr.wrapping_mul(0x9e37_79b9_7f4a_7c15_u64 as usize) >> 4;
    h & (FILTER_BUCKETS - 1)
}

#[inline]
fn filter_inc(addr: usize) {
    let slot = &SAMPLED_FILTER[filter_bucket(addr)];
    // Saturate at u16::MAX rather than wrapping back to 0.
    let _ = slot.fetch_update(Ordering::Release, Ordering::Relaxed, |v| v.checked_add(1));
}

#[inline]
fn filter_dec(addr: usize) {
    let slot = &SAMPLED_FILTER[filter_bucket(addr)];
    // Leave saturated buckets pinned at u16::MAX so live entries are never hidden.
    let _ = slot.fetch_update(Ordering::Release, Ordering::Relaxed, |v| {
        if v == 0 || v == u16::MAX { None } else { Some(v - 1) }
    });
}

/// The global allocator of a `heap-profile` build: mimalloc, watched.
pub struct Profiled(pub mimalloc::MiMalloc);

static ENABLED: AtomicBool = AtomicBool::new(false);
static DUMP_REQUESTED: AtomicBool = AtomicBool::new(false);
static INTERVAL: AtomicUsize = AtomicUsize::new(4096);

/// Per-thread sampler state collapsed into one TLS cell so the hot allocation
/// path does a single TLS lookup and a single countdown subtraction.
#[derive(Clone, Copy)]
struct ThreadSampler {
    /// Bytes remaining until the next sample (`<= 0` triggers a sample).
    remaining: isize,
    /// The drawn gap for the current sampling window (used to compute the
    /// bytes this sample stands for).
    gap: usize,
    /// Per-thread xorshift64* PRNG state (0 = unseeded).
    seed: u64,
    /// Set while the profiler itself runs: what it allocates is not sampled.
    busy: bool,
}

impl ThreadSampler {
    const INIT: Self = Self { remaining: 0, gap: 0, seed: 0, busy: false };
}

thread_local! {
    static SAMPLER: Cell<ThreadSampler> = const { Cell::new(ThreadSampler::INIT) };
}

/// The bytes until a thread's next sample: `interval` on average, uniform
/// between half and one and a half times it.
fn next_gap(interval: usize, seed: u64) -> (usize, u64) {
    // xorshift64*, seeded per thread from the address of its counter.
    let mut x = if seed == 0 { 0x9e37_79b9_7f4a_7c15 ^ SAMPLER.with(|s| s as *const _ as u64) } else { seed };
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

#[inline]
fn guarded(f: impl FnOnce()) {
    let _ = SAMPLER.try_with(|cell| {
        let mut s = cell.get();
        if !s.busy {
            s.busy = true;
            cell.set(s);
            f();
            let mut s = cell.get();
            s.busy = false;
            cell.set(s);
        }
    });
}

#[inline]
fn allocated(ptr: *mut u8, size: usize) {
    if !ENABLED.load(Ordering::Relaxed) || ptr.is_null() {
        return;
    }
    let trigger = SAMPLER.try_with(|cell| {
        let mut s = cell.get();
        if s.busy {
            return None;
        }
        if s.gap == 0 {
            let (gap, seed) = next_gap(INTERVAL.load(Ordering::Relaxed), s.seed);
            s.gap = gap;
            s.seed = seed;
            s.remaining = gap as isize;
        }
        let rem = s.remaining.saturating_sub(size.min(isize::MAX as usize) as isize);
        if rem > 0 {
            s.remaining = rem;
            cell.set(s);
            return None;
        }
        let sampled_bytes = s.gap.saturating_add(rem.unsigned_abs());
        let (next, seed) = next_gap(INTERVAL.load(Ordering::Relaxed), s.seed);
        s.gap = next;
        s.seed = seed;
        s.remaining = next as isize;
        s.busy = true;
        cell.set(s);
        Some(sampled_bytes)
    });
    match trigger {
        Ok(Some(sampled_bytes)) => {
            record_sample(ptr, sampled_bytes);
            if DUMP_REQUESTED.swap(false, Ordering::Relaxed) {
                dump();
            }
            let _ = SAMPLER.try_with(|cell| {
                let mut s = cell.get();
                s.busy = false;
                cell.set(s);
            });
        }
        Ok(None) => {
            if DUMP_REQUESTED.load(Ordering::Relaxed) {
                guarded(|| {
                    if DUMP_REQUESTED.swap(false, Ordering::Relaxed) {
                        dump();
                    }
                });
            }
        }
        Err(_) => {}
    }
}

#[cold]
#[inline(never)]
fn record_sample(ptr: *mut u8, sampled_bytes: usize) {
    let mut frames = [std::ptr::null_mut::<libc::c_void>(); DEPTH + 4];
    // SAFETY: `backtrace` writes at most the given number of frames.
    let count = unsafe { libc::backtrace(frames.as_mut_ptr(), frames.len() as libc::c_int) } as usize;
    // Skip profiler frames (record_sample, allocated, GlobalAlloc::alloc, __rust_alloc).
    let skip = 4.min(count);
    let mut raw_addrs = [0usize; DEPTH];
    let n = (count - skip).min(DEPTH);
    for i in 0..n {
        raw_addrs[i] = frames[skip + i] as usize;
    }
    let slice = &raw_addrs[..n];
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(state) = state.as_mut() {
        let id = if let Some(&existing) = state.stacks.get(slice) {
            existing
        } else {
            let next = state.stacks.len() as u32;
            state.stacks.insert(slice.into(), next);
            next
        };
        let addr = ptr as usize;
        if state.live.insert(addr, (id, sampled_bytes.min(u32::MAX as usize) as u32)).is_none() {
            filter_inc(addr);
        }
    }
}

#[inline]
fn freed(ptr: *mut u8) {
    if !ENABLED.load(Ordering::Relaxed) || ptr.is_null() {
        return;
    }
    let addr = ptr as usize;
    if SAMPLED_FILTER[filter_bucket(addr)].load(Ordering::Acquire) == 0 {
        return;
    }
    guarded(|| {
        if let Some(state) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            if state.live.remove(&addr).is_some() {
                filter_dec(addr);
            }
        }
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
