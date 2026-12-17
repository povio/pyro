//! PNG/JPEG/YUV encoding, PNG decoding and pixel comparison.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::RgbaImage;

type ErasedTask = Box<dyn FnOnce() + Send + 'static>;

struct PoolJob {
    task: ErasedTask,
    remaining: Arc<AtomicUsize>,
    done: Arc<(Mutex<()>, Condvar)>,
    panicked: Arc<AtomicBool>,
}

struct SharedPool {
    queue: Mutex<VecDeque<PoolJob>>,
    wake: Condvar,
    shutdown: AtomicBool,
}

struct PoolState {
    pid: u32,
    pool: Arc<SharedPool>,
    handles: Vec<std::thread::JoinHandle<()>>,
}

static POOL: Mutex<Option<PoolState>> = Mutex::new(None);

pub(crate) fn num_cpus() -> usize {
    static CPUS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CPUS.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

fn worker_pool() -> Arc<SharedPool> {
    let pid = std::process::id();
    let mut guard = POOL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(state) = guard.as_ref() {
        if state.pid == pid {
            return state.pool.clone();
        }
        // Forked child inherited a pre-fork pool whose threads no longer exist;
        // detach the stale handles and start a fresh pool for this process.
        if let Some(stale) = guard.take() {
            std::mem::forget(stale.handles);
        }
    }
    let pool = Arc::new(SharedPool {
        queue: Mutex::new(VecDeque::new()),
        wake: Condvar::new(),
        shutdown: AtomicBool::new(false),
    });
    let workers = num_cpus().min(PNG_BANDS).saturating_sub(1);
    let mut handles = Vec::with_capacity(workers);
    for i in 0..workers {
        let p = pool.clone();
        if let Ok(handle) = std::thread::Builder::new().name(format!("pyro-pool-{i}")).spawn(move || loop {
            let job = {
                let mut q = p.queue.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(job) = q.pop_front() {
                        break Some(job);
                    }
                    if p.shutdown.load(Ordering::Acquire) {
                        break None;
                    }
                    q = p.wake.wait(q).unwrap_or_else(|e| e.into_inner());
                }
            };
            match job {
                Some(job) => run_pool_job(job),
                None => break,
            }
        }) {
            handles.push(handle);
        }
    }
    *guard = Some(PoolState { pid, pool: pool.clone(), handles });
    pool
}

/// Joins and tears down the persistent `pyro-pool-*` worker threads so the
/// process is single-threaded before `fork()`. Safe to call repeatedly; the
/// pool is lazily recreated on the next parallel encode/compare.
pub fn shutdown_worker_pool() {
    let state = {
        let mut guard = POOL.lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };
    let Some(state) = state else {
        return;
    };
    if state.pid != std::process::id() {
        std::mem::forget(state.handles);
        return;
    }
    {
        let _q = state.pool.queue.lock().unwrap_or_else(|e| e.into_inner());
        state.pool.shutdown.store(true, Ordering::Release);
        state.pool.wake.notify_all();
    }
    for handle in state.handles {
        let _ = handle.join();
    }
}

fn run_pool_job(job: PoolJob) {
    if catch_unwind(AssertUnwindSafe(job.task)).is_err() {
        job.panicked.store(true, Ordering::Release);
    }
    if job.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
        let (lock, cv) = &*job.done;
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        cv.notify_all();
    }
}

/// Runs `tasks` in parallel on a persistent small worker pool (plus the calling
/// thread), waiting for all tasks to finish before returning so borrowed
/// references in `tasks` remain valid. Keeping worker threads alive preserves
/// `thread_local! turbojpeg::Compressor` instances across frames.
pub(crate) fn run_parallel<'a, F>(mut tasks: Vec<F>) -> bool
where
    F: FnOnce() + Send + 'a,
{
    let n = tasks.len();
    if n == 0 {
        return true;
    }
    if n == 1 {
        let task = tasks.pop().unwrap();
        return catch_unwind(AssertUnwindSafe(task)).is_ok();
    }
    let pool = worker_pool();
    let remaining = Arc::new(AtomicUsize::new(n));
    let done = Arc::new((Mutex::new(()), Condvar::new()));
    let panicked = Arc::new(AtomicBool::new(false));

    // Guard ensures we wait for all workers to finish touching `'a` borrows
    // even if the calling thread unwinds.
    struct WaitGuard {
        remaining: Arc<AtomicUsize>,
        done: Arc<(Mutex<()>, Condvar)>,
    }
    impl Drop for WaitGuard {
        fn drop(&mut self) {
            let (lock, cv) = &*self.done;
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            while self.remaining.load(Ordering::Acquire) > 0 {
                g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        }
    }
    let _guard = WaitGuard { remaining: remaining.clone(), done: done.clone() };

    // Keep the first task for the calling thread; enqueue the rest for workers.
    let first = tasks.remove(0);
    {
        let mut q = pool.queue.lock().unwrap_or_else(|e| e.into_inner());
        for task in tasks {
            let boxed: Box<dyn FnOnce() + Send + 'a> = Box::new(task);
            // SAFETY: `_guard` blocks until `remaining == 0`, guaranteeing every
            // worker finishes executing `boxed` before `'a` ends.
            let erased: ErasedTask = unsafe { std::mem::transmute(boxed) };
            q.push_back(PoolJob {
                task: erased,
                remaining: remaining.clone(),
                done: done.clone(),
                panicked: panicked.clone(),
            });
        }
        pool.wake.notify_all();
    }

    // Run our own task on the calling thread.
    if catch_unwind(AssertUnwindSafe(first)).is_err() {
        panicked.store(true, Ordering::Release);
    }
    if remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
        let (lock, cv) = &*done;
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        cv.notify_all();
    }

    // Help drain any queued tasks so we never stall even on 1-core machines.
    while remaining.load(Ordering::Acquire) > 0 {
        let next = {
            let mut q = pool.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.pop_front()
        };
        match next {
            Some(job) => run_pool_job(job),
            None => {
                let (lock, cv) = &*done;
                let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                while remaining.load(Ordering::Acquire) > 0 {
                    g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
                }
                break;
            }
        }
    }
    drop(_guard);
    !panicked.load(Ordering::Acquire)
}

/// Minimum pixel count to use the parallel multi-band PNG encoder (~250 K px:
/// 1280x720 = 921 K px runs in 4 parallel bands on the warm worker pool, while
/// 2M+ px full-page and 4K captures scale across up to [`PNG_BANDS`] threads).
const PNG_PARALLEL_PIXELS: usize = 250_000;
/// Pixel count above which PNG encoding scales up to [`PNG_BANDS`] (8) bands.
const PNG_WIDE_PARALLEL_PIXELS: usize = 2_000_000;
/// Up to 8 horizontal bands for large PNGs (e.g. 54 MB full-page captures).
const PNG_BANDS: usize = 8;

/// Lossless RGBA8 PNG encoder.
///
/// Images of [`PNG_PARALLEL_PIXELS`] or more are Sub-filtered, compressed with
/// a PNG-tuned dynamic Huffman + zero-run RLE deflate encoder (identical tables
/// to `fdeflate`), Adler-32 checksummed, and CRC-32 framed in parallel
/// horizontal bands on [`worker_pool`] (one `IDAT` chunk per band, byte-aligned
/// via `Z_SYNC_FLUSH`, with `adler32_combine`). Smaller images use
/// `png::Encoder` with `Compression::Fastest` (`fdeflate`) + `Filter::Sub`.
pub fn encode_png(img: &RgbaImage) -> Vec<u8> {
    let pixels = img.width as usize * img.height as usize;
    if pixels >= PNG_PARALLEL_PIXELS && img.width > 0 && img.height > 0 {
        let max_bands = if pixels >= PNG_WIDE_PARALLEL_PIXELS { PNG_BANDS } else { 4 };
        let bands = num_cpus().min(max_bands).min(img.height as usize);
        if bands >= 2 {
            return encode_png_parallel(img, bands);
        }
    }
    encode_png_single(img)
}

fn encode_png_single(img: &RgbaImage) -> Vec<u8> {
    if img.width == 0 || img.height == 0 {
        let mut out = Vec::with_capacity(64);
        let mut enc = png::Encoder::new(&mut out, img.width, img.height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fastest);
        enc.set_filter(png::Filter::Sub);
        let mut w = enc.write_header().expect("png header");
        w.write_image_data(&img.data).expect("png data");
        w.finish().expect("png finish");
        return out;
    }
    let mut band = encode_png_band(&img.data, img.width as usize, true, true);
    band.payload.extend_from_slice(&band.adler.to_be_bytes());
    band.crc = crc32_update(crc32_update(0, b"IDAT"), &band.payload);
    let mut out = Vec::with_capacity(8 + 25 + 12 + band.payload.len() + 12);
    out.extend_from_slice(&PNG_SIGNATURE);
    write_ihdr(&mut out, img.width, img.height);
    out.extend_from_slice(&(band.payload.len() as u32).to_be_bytes());
    out.extend_from_slice(b"IDAT");
    out.extend_from_slice(&band.payload);
    out.extend_from_slice(&band.crc.to_be_bytes());
    out.extend_from_slice(&IEND_CHUNK);
    out
}

fn write_ihdr(out: &mut Vec<u8>, width: u32, height: u32) {
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA
    let ihdr_crc = crc32_update(crc32_update(0, b"IHDR"), &ihdr);
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(b"IHDR");
    out.extend_from_slice(&ihdr);
    out.extend_from_slice(&ihdr_crc.to_be_bytes());
}

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const IEND_CHUNK: [u8; 12] = [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82];

/// Slice-by-4 CRC-32 lookup tables (IEEE 802.3 polynomial).
const CRC32_TABLES: [[u32; 256]; 4] = {
    let mut t = [[0u32; 256]; 4];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if (c & 1) != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut i = 0usize;
    while i < 256 {
        let mut c = t[0][i];
        let mut k = 1;
        while k < 4 {
            c = t[0][(c & 0xFF) as usize] ^ (c >> 8);
            t[k][i] = c;
            k += 1;
        }
        i += 1;
    }
    t
};

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "crc")]
unsafe fn crc32_aarch64(mut crc: u32, data: &[u8]) -> u32 {
    use std::arch::aarch64::{__crc32b, __crc32d, __crc32h, __crc32w};
    crc = !crc;
    let mut chunks = data.chunks_exact(8);
    for chunk in &mut chunks {
        crc = __crc32d(crc, u64::from_le_bytes(chunk.try_into().unwrap()));
    }
    let mut rem = chunks.remainder();
    if rem.len() >= 4 {
        crc = __crc32w(crc, u32::from_le_bytes(rem[..4].try_into().unwrap()));
        rem = &rem[4..];
    }
    if rem.len() >= 2 {
        crc = __crc32h(crc, u16::from_le_bytes(rem[..2].try_into().unwrap()));
        rem = &rem[2..];
    }
    if let Some(&b) = rem.first() {
        crc = __crc32b(crc, b);
    }
    !crc
}

#[inline]
fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("crc") {
            return unsafe { crc32_aarch64(crc, data) };
        }
    }
    crc = !crc;
    let mut chunks = data.chunks_exact(4);
    for chunk in &mut chunks {
        crc ^= u32::from_le_bytes(chunk.try_into().unwrap());
        crc = CRC32_TABLES[3][(crc & 0xFF) as usize]
            ^ CRC32_TABLES[2][((crc >> 8) & 0xFF) as usize]
            ^ CRC32_TABLES[1][((crc >> 16) & 0xFF) as usize]
            ^ CRC32_TABLES[0][(crc >> 24) as usize];
    }
    for &b in chunks.remainder() {
        crc = CRC32_TABLES[0][((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn adler32_neon(adler: u32, mut data: &[u8]) -> u32 {
    use std::arch::aarch64::{
        vaddq_u16, vaddq_u32, vaddvq_u32, vdupq_n_u32, vget_high_u8, vget_low_u8, vld1_u8,
        vld1q_u8, vmull_u8, vpadalq_u16, vpaddlq_u8,
    };
    const BASE: u64 = 65521;
    const NMAX: usize = 5536; // 346 * 16 <= 5552
    static W_LO: [u8; 8] = [16, 15, 14, 13, 12, 11, 10, 9];
    static W_HI: [u8; 8] = [8, 7, 6, 5, 4, 3, 2, 1];
    let (w_lo, w_hi) = unsafe { (vld1_u8(W_LO.as_ptr()), vld1_u8(W_HI.as_ptr())) };

    let mut s1 = (adler & 0xFFFF) as u64;
    let mut s2 = (adler >> 16) as u64;
    while !data.is_empty() {
        let n = data.len().min(NMAX);
        let (chunk, rest) = data.split_at(n);
        let mut blocks = chunk.chunks_exact(16);
        let num_blocks = blocks.len();
        if num_blocks > 0 {
            s2 += s1 * (num_blocks as u64 * 16);
            let mut vs1_prev = vdupq_n_u32(0);
            let mut vs1 = vdupq_n_u32(0);
            let mut vweighted = vdupq_n_u32(0);
            for b in &mut blocks {
                vs1_prev = vaddq_u32(vs1_prev, vs1);
                let v = unsafe { vld1q_u8(b.as_ptr()) };
                let p16 = vpaddlq_u8(v);
                vs1 = vpadalq_u16(vs1, p16);
                let lo = vmull_u8(vget_low_u8(v), w_lo);
                let hi = vmull_u8(vget_high_u8(v), w_hi);
                vweighted = vpadalq_u16(vweighted, vaddq_u16(lo, hi));
            }
            s1 += vaddvq_u32(vs1) as u64;
            s2 += (vaddvq_u32(vs1_prev) as u64) * 16 + vaddvq_u32(vweighted) as u64;
        }
        for &b in blocks.remainder() {
            s1 += b as u64;
            s2 += s1;
        }
        s1 %= BASE;
        s2 %= BASE;
        data = rest;
    }
    ((s2 as u32) << 16) | (s1 as u32)
}

#[inline]
#[allow(unused_mut)]
fn adler32_update(adler: u32, mut data: &[u8]) -> u32 {
    #[cfg(target_arch = "aarch64")]
    {
        return unsafe { adler32_neon(adler, data) };
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        const BASE: u32 = 65521;
        // 5552 is the largest n such that 255*n*(n+1)/2 + (n+1)*(BASE-1) <= u32::MAX.
        const NMAX: usize = 5552;
        let mut s1 = adler & 0xFFFF;
        let mut s2 = adler >> 16;
        while !data.is_empty() {
            let n = data.len().min(NMAX);
            let (chunk, rest) = data.split_at(n);
            let mut blocks = chunk.chunks_exact(16);
            for b in &mut blocks {
                s2 += s1 * 16
                    + (b[0] as u32) * 16
                    + (b[1] as u32) * 15
                    + (b[2] as u32) * 14
                    + (b[3] as u32) * 13
                    + (b[4] as u32) * 12
                    + (b[5] as u32) * 11
                    + (b[6] as u32) * 10
                    + (b[7] as u32) * 9
                    + (b[8] as u32) * 8
                    + (b[9] as u32) * 7
                    + (b[10] as u32) * 6
                    + (b[11] as u32) * 5
                    + (b[12] as u32) * 4
                    + (b[13] as u32) * 3
                    + (b[14] as u32) * 2
                    + (b[15] as u32);
                s1 += b[0] as u32
                    + b[1] as u32
                    + b[2] as u32
                    + b[3] as u32
                    + b[4] as u32
                    + b[5] as u32
                    + b[6] as u32
                    + b[7] as u32
                    + b[8] as u32
                    + b[9] as u32
                    + b[10] as u32
                    + b[11] as u32
                    + b[12] as u32
                    + b[13] as u32
                    + b[14] as u32
                    + b[15] as u32;
            }
            for &b in blocks.remainder() {
                s1 += b as u32;
                s2 += s1;
            }
            s1 %= BASE;
            s2 %= BASE;
            data = rest;
        }
        (s2 << 16) | s1
    }
}

#[inline]
fn adler32_combine(adler1: u32, adler2: u32, len2: usize) -> u32 {
    const BASE: u64 = 65521;
    let rem = (len2 as u64) % BASE;
    let mut sum1 = (adler1 & 0xFFFF) as u64;
    let mut sum2 = (rem * sum1) % BASE;
    sum1 += (adler2 & 0xFFFF) as u64 + BASE - 1;
    sum2 += (adler1 >> 16) as u64 + (adler2 >> 16) as u64 + BASE - rem;
    if sum1 >= BASE {
        sum1 -= BASE;
    }
    if sum1 >= BASE {
        sum1 -= BASE;
    }
    if sum2 >= (BASE << 1) {
        sum2 -= BASE << 1;
    }
    if sum2 >= BASE {
        sum2 -= BASE;
    }
    ((sum2 << 16) | sum1) as u32
}

const fn bit_reverse(mut v: u16, bits: u8) -> u16 {
    let mut out = 0u16;
    let mut i = 0;
    while i < bits {
        out = (out << 1) | (v & 1);
        v >>= 1;
        i += 1;
    }
    out
}

/// PNG-tuned dynamic Huffman code lengths (same distribution as `fdeflate`:
/// 2-bit `0x00`, 3-bit `0x01`/`0xFF`, 1-bit distance-1 code).
const PNG_HUFFMAN_LENGTHS: [u8; 286] = [
    2, 3, 4, 5, 5, 6, 6, 7, 7, 7, 8, 8, 8, 8, 8, 9, 9, 9, 9, 9, 9, 9, 10, 10, 10, 10, 10, 10, 10,
    10, 10, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12,
    12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12,
    12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12,
    12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12,
    12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12,
    12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12,
    12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12,
    12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 11, 11, 11, 11, 11, 11, 11,
    11, 11, 11, 10, 11, 10, 10, 10, 10, 10, 10, 10, 10, 10, 9, 9, 9, 9, 9, 8, 9, 8, 8, 8, 8, 8, 7,
    7, 7, 6, 6, 6, 5, 4, 3, 12, 12, 12, 9, 9, 11, 10, 11, 11, 10, 11, 11, 11, 11, 11, 11, 12, 11,
    12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 9,
];

/// Canonical bit-reversed Huffman codes for [`PNG_HUFFMAN_LENGTHS`].
const PNG_HUFFMAN_CODES: [u16; 286] = {
    let mut bl_count = [0u16; 16];
    let mut i = 0;
    while i < 286 {
        bl_count[PNG_HUFFMAN_LENGTHS[i] as usize] += 1;
        i += 1;
    }
    let mut next_code = [0u16; 16];
    let mut code = 0u16;
    let mut bits = 1;
    while bits < 16 {
        code = (code + bl_count[bits - 1]) << 1;
        next_code[bits] = code;
        bits += 1;
    }
    let mut codes = [0u16; 286];
    let mut i = 0;
    while i < 286 {
        let len = PNG_HUFFMAN_LENGTHS[i];
        if len > 0 {
            codes[i] = bit_reverse(next_code[len as usize], len);
            next_code[len as usize] += 1;
        }
        i += 1;
    }
    codes
};

/// Dynamic Huffman deflate block header for [`PNG_HUFFMAN_LENGTHS`] (51 bytes +
/// 5 bits; byte 0 has `BFINAL=1`, cleared to `BFINAL=0` for non-final bands).
const PNG_DEFLATE_BLOCK_HEADER: [u8; 52] = [
    237, 192, 3, 160, 36, 89, 150, 198, 241, 255, 119, 238, 141, 200, 204, 167, 114, 75, 99, 174,
    109, 219, 182, 109, 219, 182, 109, 219, 182, 109, 105, 140, 158, 150, 74, 175, 158, 50, 51, 34,
    238, 249, 118, 183, 106, 122, 166, 135, 59, 107, 213, 15,
];

struct FastDeflateWriter {
    out: Vec<u8>,
    buf: u64,
    nbits: u8,
}

impl FastDeflateWriter {
    fn new(capacity: usize, write_zlib_header: bool, is_last_block: bool) -> Self {
        let mut out = Vec::with_capacity(capacity);
        if write_zlib_header {
            // CMF=0x78 (deflate, 32K window), FLG=0x01 (check bits valid, no dict).
            out.extend_from_slice(&[0x78, 0x01]);
        }
        let mut header = PNG_DEFLATE_BLOCK_HEADER;
        if !is_last_block {
            header[0] &= !1; // Clear BFINAL bit for non-last bands.
        }
        out.extend_from_slice(&header[..51]);
        let mut w = Self { out, buf: 0, nbits: 0 };
        w.write_bits(header[51] as u64, 5);
        w
    }

    #[inline(always)]
    fn write_bits(&mut self, bits: u64, nbits: u8) {
        self.buf |= bits << self.nbits;
        self.nbits += nbits;
        if self.nbits >= 64 {
            self.out.extend_from_slice(&self.buf.to_le_bytes());
            self.nbits -= 64;
            self.buf = bits.checked_shr((nbits - self.nbits) as u32).unwrap_or(0);
        }
    }

    #[inline(always)]
    unsafe fn write_bits_raw(buf: &mut u64, nbits: &mut u8, dst: &mut *mut u8, bits: u64, n: u8) {
        *buf |= bits << *nbits;
        *nbits += n;
        if *nbits >= 64 {
            unsafe {
                std::ptr::copy_nonoverlapping(buf.to_le_bytes().as_ptr(), *dst, 8);
                *dst = dst.add(8);
            }
            *nbits -= 64;
            *buf = bits.checked_shr((n - *nbits) as u32).unwrap_or(0);
        }
    }

    #[inline(always)]
    unsafe fn write_zero_run_raw(buf: &mut u64, nbits: &mut u8, dst: &mut *mut u8, mut run: usize) {
        // Precomputed 6x length-258 + distance-1 (6 * 10 = 60 bits, 1548 zeros).
        const SYM285: u64 = PNG_HUFFMAN_CODES[285] as u64;
        const SIX_258: u64 = SYM285
            | (SYM285 << 10)
            | (SYM285 << 20)
            | (SYM285 << 30)
            | (SYM285 << 40)
            | (SYM285 << 50);

        unsafe {
            // Emit one literal 0x00 first so distance=1 always stays inside this band.
            Self::write_bits_raw(buf, nbits, dst, PNG_HUFFMAN_CODES[0] as u64, PNG_HUFFMAN_LENGTHS[0]);
            run -= 1;
            while run >= 1548 {
                Self::write_bits_raw(buf, nbits, dst, SIX_258, 60);
                run -= 1548;
            }
            while run >= 258 {
                // Length 258 (sym 285) + distance 1 (1 zero bit in this table).
                Self::write_bits_raw(buf, nbits, dst, SYM285, PNG_HUFFMAN_LENGTHS[285] + 1);
                run -= 258;
            }
            if run > 4 {
                let (sym, extra_bits, extra_val) = match run {
                    5..=10 => (257 + (run - 3), 0u8, 0u64),
                    11..=18 => (265 + ((run - 11) >> 1), 1, ((run - 11) & 1) as u64),
                    19..=34 => (269 + ((run - 19) >> 2), 2, ((run - 19) & 3) as u64),
                    35..=66 => (273 + ((run - 35) >> 3), 3, ((run - 35) & 7) as u64),
                    67..=130 => (277 + ((run - 67) >> 4), 4, ((run - 67) & 15) as u64),
                    _ => (281 + ((run - 131) >> 5), 5, ((run - 131) & 31) as u64),
                };
                let code_len = PNG_HUFFMAN_LENGTHS[sym];
                let bits = (PNG_HUFFMAN_CODES[sym] as u64) | (extra_val << code_len);
                // Distance 1 is 1 zero bit right after extra_val.
                Self::write_bits_raw(buf, nbits, dst, bits, code_len + extra_bits + 1);
            } else if run > 0 {
                // PNG_HUFFMAN_CODES[0] == 0, length == 2 bits.
                Self::write_bits_raw(buf, nbits, dst, 0, (run as u8) * PNG_HUFFMAN_LENGTHS[0]);
            }
        }
    }

    fn write_row(&mut self, data: &[u8]) {
        // Max code length is 12 bits (1.5 bytes/input byte), so 2*len + 64 never overflows.
        self.out.reserve(data.len() * 2 + 64);
        let mut buf = self.buf;
        let mut nbits = self.nbits;
        let base_len = self.out.len();
        // SAFETY: `self.out` has at least `data.len() * 2 + 64` bytes of spare capacity,
        // and each input byte writes at most 12 bits (1.5 bytes).
        unsafe {
            let start_ptr = self.out.as_mut_ptr().add(base_len);
            let mut dst = start_ptr;
            // Write filter byte (data[0]) separately so pixel deltas stay 4-byte aligned.
            let body = if let Some((&first, rest)) = data.split_first() {
                Self::write_bits_raw(
                    &mut buf,
                    &mut nbits,
                    &mut dst,
                    PNG_HUFFMAN_CODES[first as usize] as u64,
                    PNG_HUFFMAN_LENGTHS[first as usize],
                );
                rest
            } else {
                data
            };

            let mut run = 0usize;
            let mut chunks = body.chunks_exact(8);
            for chunk in &mut chunks {
                let word = u64::from_le_bytes(chunk.try_into().unwrap());
                if word == 0 {
                    run += 8;
                    continue;
                }
                if run > 0 {
                    let extra = (word.trailing_zeros() / 8) as usize;
                    Self::write_zero_run_raw(&mut buf, &mut nbits, &mut dst, run + extra);
                    run = 0;
                    if extra > 0 {
                        let tail = (word.leading_zeros() / 8) as usize;
                        for &b in &chunk[extra..8 - tail] {
                            Self::write_bits_raw(
                                &mut buf,
                                &mut nbits,
                                &mut dst,
                                PNG_HUFFMAN_CODES[b as usize] as u64,
                                PNG_HUFFMAN_LENGTHS[b as usize],
                            );
                        }
                        run = tail;
                        continue;
                    }
                }
                let tail = (word.leading_zeros() / 8) as usize;
                if tail > 0 {
                    for &b in &chunk[..8 - tail] {
                        Self::write_bits_raw(
                            &mut buf,
                            &mut nbits,
                            &mut dst,
                            PNG_HUFFMAN_CODES[b as usize] as u64,
                            PNG_HUFFMAN_LENGTHS[b as usize],
                        );
                    }
                    run = tail;
                    continue;
                }
                // Max 4 * 12 = 48 bits per write_bits call (<= 64).
                let n0 = PNG_HUFFMAN_LENGTHS[chunk[0] as usize];
                let n1 = PNG_HUFFMAN_LENGTHS[chunk[1] as usize];
                let n2 = PNG_HUFFMAN_LENGTHS[chunk[2] as usize];
                let n3 = PNG_HUFFMAN_LENGTHS[chunk[3] as usize];
                let b0 = (PNG_HUFFMAN_CODES[chunk[0] as usize] as u64)
                    | ((PNG_HUFFMAN_CODES[chunk[1] as usize] as u64) << n0)
                    | ((PNG_HUFFMAN_CODES[chunk[2] as usize] as u64) << (n0 + n1))
                    | ((PNG_HUFFMAN_CODES[chunk[3] as usize] as u64) << (n0 + n1 + n2));
                Self::write_bits_raw(&mut buf, &mut nbits, &mut dst, b0, n0 + n1 + n2 + n3);

                let n4 = PNG_HUFFMAN_LENGTHS[chunk[4] as usize];
                let n5 = PNG_HUFFMAN_LENGTHS[chunk[5] as usize];
                let n6 = PNG_HUFFMAN_LENGTHS[chunk[6] as usize];
                let n7 = PNG_HUFFMAN_LENGTHS[chunk[7] as usize];
                let b1 = (PNG_HUFFMAN_CODES[chunk[4] as usize] as u64)
                    | ((PNG_HUFFMAN_CODES[chunk[5] as usize] as u64) << n4)
                    | ((PNG_HUFFMAN_CODES[chunk[6] as usize] as u64) << (n4 + n5))
                    | ((PNG_HUFFMAN_CODES[chunk[7] as usize] as u64) << (n4 + n5 + n6));
                Self::write_bits_raw(&mut buf, &mut nbits, &mut dst, b1, n4 + n5 + n6 + n7);
            }
            if run > 0 {
                Self::write_zero_run_raw(&mut buf, &mut nbits, &mut dst, run);
            }
            for &b in chunks.remainder() {
                Self::write_bits_raw(
                    &mut buf,
                    &mut nbits,
                    &mut dst,
                    PNG_HUFFMAN_CODES[b as usize] as u64,
                    PNG_HUFFMAN_LENGTHS[b as usize],
                );
            }
            let written = dst.offset_from(start_ptr) as usize;
            self.out.set_len(base_len + written);
        }
        self.buf = buf;
        self.nbits = nbits;
    }

    fn finish(mut self, sync_flush: bool) -> Vec<u8> {
        // End-of-block (symbol 256).
        self.write_bits(PNG_HUFFMAN_CODES[256] as u64, PNG_HUFFMAN_LENGTHS[256]);
        if sync_flush {
            // Non-final stored block header: 3 zero bits, pad to byte, LEN=0, NLEN=0xFFFF.
            self.write_bits(0, 3);
        }
        if self.nbits % 8 != 0 {
            self.write_bits(0, 8 - (self.nbits % 8));
        }
        if self.nbits > 0 {
            let nbytes = (self.nbits / 8) as usize;
            self.out.extend_from_slice(&self.buf.to_le_bytes()[..nbytes]);
        }
        if sync_flush {
            self.out.extend_from_slice(&[0x00, 0x00, 0xFF, 0xFF]);
        }
        self.out
    }
}

pub(crate) struct PngBand {
    pub(crate) payload: Vec<u8>,
    pub(crate) adler: u32,
    pub(crate) raw_len: usize,
    pub(crate) crc: u32,
}

/// Position-independent cached PNG strips for O(dirty-strip) incremental re-encoding
/// and O(exposed-strip) scroll-aligned re-encoding.
pub(crate) struct CachedPngBands {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rows_per_band: usize,
    pub(crate) bands: Vec<PngBand>,
}

/// Strip height used for cached incremental PNG encoding (24 rows -> 30 strips at 720p,
/// divides 120px scroll steps cleanly and keeps dirty-tile re-encoding to 1–2 strips).
pub(crate) const CACHED_PNG_STRIP_ROWS: usize = 24;

pub(crate) fn encode_png_band(rgba: &[u8], width: usize, is_first: bool, is_last: bool) -> PngBand {
    let stride = width * 4;
    let rows = rgba.len() / stride;
    let mut row_buf = vec![0u8; stride + 1];
    row_buf[0] = 1; // Filter::Sub
    let mut writer = FastDeflateWriter::new(rgba.len() / 8 + 128, is_first, is_last);
    let mut adler = 1u32;

    for row in rgba.chunks_exact(stride) {
        let dst = &mut row_buf[1..];
        if stride >= 4 {
            dst[..4].copy_from_slice(&row[..4]);
            let mut dst_chunks = dst[4..].chunks_exact_mut(16);
            let mut cur_chunks = row[4..].chunks_exact(16);
            let mut prev_chunks = row[..stride - 4].chunks_exact(16);
            for ((dc, cc), pc) in dst_chunks.by_ref().zip(cur_chunks.by_ref()).zip(prev_chunks.by_ref()) {
                for i in 0..16 {
                    dc[i] = cc[i].wrapping_sub(pc[i]);
                }
            }
            for ((d, &cur), &prev) in dst_chunks
                .into_remainder()
                .iter_mut()
                .zip(cur_chunks.remainder())
                .zip(prev_chunks.remainder())
            {
                *d = cur.wrapping_sub(prev);
            }
        } else {
            dst.copy_from_slice(row);
        }
        adler = adler32_update(adler, &row_buf);
        writer.write_row(&row_buf);
    }

    let payload = writer.finish(!is_last);
    let crc = if is_last {
        0 // Computed after appending combined Adler-32.
    } else {
        crc32_update(crc32_update(0, b"IDAT"), &payload)
    };
    PngBand { payload, adler, raw_len: rows * (stride + 1), crc }
}

fn encode_png_parallel(img: &RgbaImage, bands: usize) -> Vec<u8> {
    let width = img.width as usize;
    let height = img.height as usize;
    let stride = width * 4;
    let rows_per_band = height.div_ceil(bands);
    let chunks: Vec<&[u8]> = img.data.chunks(rows_per_band * stride).collect();
    let n = chunks.len();
    let mut results: Vec<Option<PngBand>> = (0..n).map(|_| None).collect();
    let tasks: Vec<_> = chunks
        .into_iter()
        .zip(results.iter_mut())
        .enumerate()
        .map(|(i, (band, slot))| {
            let is_first = i == 0;
            let is_last = i + 1 == n;
            move || {
                *slot = Some(encode_png_band(band, width, is_first, is_last));
            }
        })
        .collect();
    run_parallel(tasks);

    let mut parts: Vec<PngBand> = results.into_iter().map(|r| r.expect("png band")).collect();
    let mut combined_adler = parts[0].adler;
    for part in &parts[1..] {
        combined_adler = adler32_combine(combined_adler, part.adler, part.raw_len);
    }
    if let Some(last) = parts.last_mut() {
        last.payload.extend_from_slice(&combined_adler.to_be_bytes());
        last.crc = crc32_update(crc32_update(0, b"IDAT"), &last.payload);
    }

    let total_idat: usize = parts.iter().map(|p| 12 + p.payload.len()).sum();
    let mut out = Vec::with_capacity(8 + 25 + total_idat + 12);
    out.extend_from_slice(&PNG_SIGNATURE);
    write_ihdr(&mut out, img.width, img.height);

    for part in parts {
        out.extend_from_slice(&(part.payload.len() as u32).to_be_bytes());
        out.extend_from_slice(b"IDAT");
        out.extend_from_slice(&part.payload);
        out.extend_from_slice(&part.crc.to_be_bytes());
    }
    out.extend_from_slice(&IEND_CHUNK);
    out
}

pub(crate) fn adler32_combine_pub(adler1: u32, adler2: u32, len2: usize) -> u32 {
    adler32_combine(adler1, adler2, len2)
}

pub(crate) fn crc32_idat_pub(payload: &[u8]) -> u32 {
    crc32_update(crc32_update(0, b"IDAT"), payload)
}

pub(crate) fn assemble_png_standard(width: u32, height: u32, parts: &[PngBand]) -> Vec<u8> {
    let total_idat: usize = parts.iter().map(|p| 12 + p.payload.len()).sum();
    let mut out = Vec::with_capacity(8 + 25 + total_idat + 12);
    out.extend_from_slice(&PNG_SIGNATURE);
    write_ihdr(&mut out, width, height);
    for part in parts {
        out.extend_from_slice(&(part.payload.len() as u32).to_be_bytes());
        out.extend_from_slice(b"IDAT");
        out.extend_from_slice(&part.payload);
        out.extend_from_slice(&part.crc.to_be_bytes());
    }
    out.extend_from_slice(&IEND_CHUNK);
    out
}

/// Assembles a valid PNG from position-independent `Z_SYNC_FLUSH` (`is_first=false, is_last=false`)
/// `PngBand`s by bracketing them with a 2-byte zlib header IDAT and a 9-byte `BFINAL=1` + Adler-32
/// trailer IDAT. Every band can be replaced or shifted independently with zero recompression.
pub(crate) fn assemble_png_from_independent_bands(width: u32, height: u32, bands: &[PngBand]) -> Vec<u8> {
    let mut combined_adler = 1u32;
    for part in bands {
        combined_adler = adler32_combine(combined_adler, part.adler, part.raw_len);
    }
    let total_idat: usize = 14 + bands.iter().map(|p| 12 + p.payload.len()).sum::<usize>() + 21;
    let mut out = Vec::with_capacity(8 + 25 + total_idat + 12);
    out.extend_from_slice(&PNG_SIGNATURE);
    write_ihdr(&mut out, width, height);

    // 2-byte zlib header IDAT chunk (CMF=0x78, FLG=0x01).
    let hdr = [0x78u8, 0x01];
    let hdr_crc = crc32_update(crc32_update(0, b"IDAT"), &hdr);
    out.extend_from_slice(&2u32.to_be_bytes());
    out.extend_from_slice(b"IDAT");
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&hdr_crc.to_be_bytes());

    for part in bands {
        out.extend_from_slice(&(part.payload.len() as u32).to_be_bytes());
        out.extend_from_slice(b"IDAT");
        out.extend_from_slice(&part.payload);
        out.extend_from_slice(&part.crc.to_be_bytes());
    }

    // Final empty stored block (BFINAL=1, BTYPE=00, LEN=0, NLEN=0xFFFF) + combined Adler-32.
    let adler_be = combined_adler.to_be_bytes();
    let trailer = [0x01u8, 0x00, 0x00, 0xFF, 0xFF, adler_be[0], adler_be[1], adler_be[2], adler_be[3]];
    let trailer_crc = crc32_update(crc32_update(0, b"IDAT"), &trailer);
    out.extend_from_slice(&(trailer.len() as u32).to_be_bytes());
    out.extend_from_slice(b"IDAT");
    out.extend_from_slice(&trailer);
    out.extend_from_slice(&trailer_crc.to_be_bytes());

    out.extend_from_slice(&IEND_CHUNK);
    out
}

/// Encodes `img` into position-independent `CACHED_PNG_STRIP_ROWS`-row bands in parallel,
/// returning both the assembled PNG bytes and the `CachedPngBands` for future dirty/scroll updates.
pub(crate) fn encode_png_cached(img: &RgbaImage) -> (Vec<u8>, CachedPngBands) {
    let width = img.width as usize;
    let height = img.height as usize;
    let stride = width * 4;
    let rows_per_band = CACHED_PNG_STRIP_ROWS.min(height.max(1));
    let chunks: Vec<&[u8]> = img.data.chunks(rows_per_band * stride).collect();
    let n = chunks.len();
    let mut results: Vec<Option<PngBand>> = (0..n).map(|_| None).collect();
    let workers = num_cpus().min(PNG_BANDS).min(n.max(1));
    if workers >= 2 && width * height >= PNG_PARALLEL_PIXELS {
        let group_size = n.div_ceil(workers);
        let tasks: Vec<_> = chunks
            .chunks(group_size)
            .zip(results.chunks_mut(group_size))
            .map(|(chunk_group, slot_group)| {
                move || {
                    for (band_rgba, slot) in chunk_group.iter().zip(slot_group.iter_mut()) {
                        *slot = Some(encode_png_band(band_rgba, width, false, false));
                    }
                }
            })
            .collect();
        run_parallel(tasks);
    } else {
        for (band_rgba, slot) in chunks.into_iter().zip(results.iter_mut()) {
            *slot = Some(encode_png_band(band_rgba, width, false, false));
        }
    }
    let bands: Vec<PngBand> = results.into_iter().map(|r| r.expect("png band")).collect();
    let bytes = assemble_png_from_independent_bands(img.width, img.height, &bands);
    (bytes, CachedPngBands { width: img.width, height: img.height, rows_per_band, bands })
}

/// Incrementally re-encodes only the PNG bands overlapping `[dirty_y0, dirty_y1)` (and optionally
/// shifts unchanged bands on band-aligned vertical scrolls), then reassembles the PNG.
pub(crate) fn update_png_bands(
    cache: &mut CachedPngBands,
    img: &RgbaImage,
    dirty_y0: u32,
    dirty_y1: u32,
    scroll_dy: i32,
) -> Vec<u8> {
    let width = img.width as usize;
    let height = img.height as usize;
    let stride = width * 4;
    let rpb = cache.rows_per_band;
    let n = cache.bands.len();

    let (re_b0, re_b1) = if scroll_dy != 0 {
        let abs_dy = scroll_dy.unsigned_abs() as usize;
        if abs_dy % rpb == 0 && height % rpb == 0 {
            let shift = (abs_dy / rpb).min(n);
            if scroll_dy > 0 {
                // Content scrolled down: pixels moved up by `shift` bands; bottom `shift` bands are dirty.
                cache.bands.rotate_left(shift);
                (n.saturating_sub(shift), n)
            } else {
                // Content scrolled up: pixels moved down by `shift` bands; top `shift` bands are dirty.
                cache.bands.rotate_right(shift);
                (0, shift)
            }
        } else {
            // Unaligned vertical scroll: re-encode all bands in parallel.
            (0, n)
        }
    } else {
        let b0 = (dirty_y0 as usize / rpb).min(n);
        let b1 = (dirty_y1 as usize).div_ceil(rpb).min(n);
        (b0, b1)
    };

    let count = re_b1.saturating_sub(re_b0);
    if count >= 4 {
        let workers = num_cpus().min(PNG_BANDS).min(count);
        let group_size = count.div_ceil(workers);
        let tasks: Vec<_> = cache.bands[re_b0..re_b1]
            .chunks_mut(group_size)
            .enumerate()
            .map(|(g, slice)| {
                let start_band = re_b0 + g * group_size;
                move || {
                    for (offset, slot) in slice.iter_mut().enumerate() {
                        let bi = start_band + offset;
                        let y0 = bi * rpb;
                        let y1 = (y0 + rpb).min(height);
                        *slot = encode_png_band(&img.data[y0 * stride..y1 * stride], width, false, false);
                    }
                }
            })
            .collect();
        run_parallel(tasks);
    } else {
        for bi in re_b0..re_b1 {
            let y0 = bi * rpb;
            let y1 = (y0 + rpb).min(height);
            cache.bands[bi] = encode_png_band(&img.data[y0 * stride..y1 * stride], width, false, false);
        }
    }
    assemble_png_from_independent_bands(img.width, img.height, &cache.bands)
}

/// Position-independent cached JPEG MCU-row strips for O(dirty-strip) incremental re-encoding.
pub(crate) struct CachedJpegBands {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) quality: u8,
    pub(crate) rows_per_band: usize,
    pub(crate) header: Vec<u8>,
    pub(crate) ecs_parts: Vec<Vec<u8>>,
}

pub(crate) fn jpeg_segments(jpeg: &[u8]) -> Option<(usize, usize, usize)> {
    let (mut at, mut sof) = (2, None);
    while at + 4 <= jpeg.len() && jpeg[at] == 0xFF {
        let marker = jpeg[at + 1];
        let end = at + 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
        match marker {
            0xC0 => sof = Some(at),
            0xDA => return Some((sof?, at, end)),
            _ => {}
        }
        at = end;
    }
    None
}

pub(crate) fn extract_jpeg_ecs(jpeg: &[u8]) -> Result<Vec<u8>, String> {
    let bad = || "the JPEG encoder wrote an unexpected stream".to_string();
    let (_, _, data) = jpeg_segments(jpeg).ok_or_else(bad)?;
    let ecs = jpeg.get(data..jpeg.len().saturating_sub(2)).filter(|_| jpeg.ends_with(&[0xFF, 0xD9])).ok_or_else(bad)?;
    Ok(ecs.to_vec())
}

pub(crate) fn assemble_jpeg_from_cached(header: &[u8], ecs_parts: &[Vec<u8>]) -> Vec<u8> {
    let total = header.len() + ecs_parts.iter().map(|e| e.len() + 2).sum::<usize>() + 2;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(header);
    for (i, ecs) in ecs_parts.iter().enumerate() {
        out.extend_from_slice(ecs);
        if i + 1 < ecs_parts.len() {
            out.extend_from_slice(&[0xFF, 0xD0 + (i % 8) as u8]);
        }
    }
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

pub(crate) fn build_jpeg_header(first_jpeg: &[u8], height: u16, interval: u16) -> Result<Vec<u8>, String> {
    let bad = || "the JPEG encoder wrote an unexpected stream".to_string();
    let (sof, sos, data) = jpeg_segments(first_jpeg).ok_or_else(bad)?;
    let mut header = Vec::with_capacity(data + 6);
    header.extend_from_slice(&first_jpeg[..sos]);
    header[sof + 5..sof + 7].copy_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[0xFF, 0xDD, 0, 4]);
    header.extend_from_slice(&interval.to_be_bytes());
    header.extend_from_slice(&first_jpeg[sos..data]);
    Ok(header)
}

/// Encodes `img` into 32-row (2 MCU-row) cached JPEG strips in parallel for fast dirty-tile updates.
pub(crate) fn encode_jpeg_cached(img: &RgbaImage, quality: u8) -> Result<(Vec<u8>, Option<CachedJpegBands>), String> {
    if img.width > 65535 || img.height > 65535 {
        return Err(format!("{}x{} exceeds the JPEG limit of 65535", img.width, img.height));
    }
    let quality = quality.clamp(1, 100);
    let (width, height) = (img.width as usize, img.height as usize);
    let rows_per_band = 32usize; // 2 MCU rows (32px)
    let mcu_interval = (rows_per_band / 16) * width.div_ceil(16);
    if height <= rows_per_band || mcu_interval > usize::from(u16::MAX) {
        return Ok((encode_jpeg(img, quality)?, None));
    }
    let stride = width * 4;
    let chunks: Vec<&[u8]> = img.data.chunks(rows_per_band * stride).collect();
    let n = chunks.len();
    let mut raw_parts: Vec<Result<Vec<u8>, String>> = (0..n).map(|_| Err("jpeg band".into())).collect();
    let workers = num_cpus().min(BANDS).min(n.max(1));
    if workers >= 2 && width * height >= BAND_PIXELS {
        let group_size = n.div_ceil(workers);
        let tasks: Vec<_> = chunks
            .chunks(group_size)
            .zip(raw_parts.chunks_mut(group_size))
            .map(|(cg, sg)| {
                move || {
                    for (band, slot) in cg.iter().zip(sg.iter_mut()) {
                        *slot = compress_jpeg(band, width, band.len() / stride, quality);
                    }
                }
            })
            .collect();
        run_parallel(tasks);
    } else {
        for (band, slot) in chunks.into_iter().zip(raw_parts.iter_mut()) {
            *slot = compress_jpeg(band, width, band.len() / stride, quality);
        }
    }
    let parts = raw_parts.into_iter().collect::<Result<Vec<_>, String>>()?;
    let header = build_jpeg_header(&parts[0], height as u16, mcu_interval as u16)?;
    let ecs_parts: Vec<Vec<u8>> = parts.iter().map(|p| extract_jpeg_ecs(p)).collect::<Result<_, _>>()?;
    let bytes = assemble_jpeg_from_cached(&header, &ecs_parts);
    Ok((
        bytes,
        Some(CachedJpegBands { width: img.width, height: img.height, quality, rows_per_band, header, ecs_parts }),
    ))
}

/// Incrementally re-encodes only the JPEG MCU-row strips overlapping `[dirty_y0, dirty_y1)`.
pub(crate) fn update_jpeg_bands(
    cache: &mut CachedJpegBands,
    img: &RgbaImage,
    dirty_y0: u32,
    dirty_y1: u32,
    scroll_dy: i32,
) -> Result<Vec<u8>, String> {
    let width = img.width as usize;
    let height = img.height as usize;
    let stride = width * 4;
    let rpb = cache.rows_per_band;
    let n = cache.ecs_parts.len();
    let quality = cache.quality;

    let (re_b0, re_b1) = if scroll_dy != 0 {
        let abs_dy = scroll_dy.unsigned_abs() as usize;
        if abs_dy % rpb == 0 && height % rpb == 0 {
            let shift = (abs_dy / rpb).min(n);
            if scroll_dy > 0 {
                cache.ecs_parts.rotate_left(shift);
                (n.saturating_sub(shift), n)
            } else {
                cache.ecs_parts.rotate_right(shift);
                (0, shift)
            }
        } else {
            (0, n)
        }
    } else {
        let b0 = (dirty_y0 as usize / rpb).min(n);
        let b1 = (dirty_y1 as usize).div_ceil(rpb).min(n);
        (b0, b1)
    };

    let count = re_b1.saturating_sub(re_b0);
    if count >= 4 {
        let workers = num_cpus().min(BANDS).min(count);
        let group_size = count.div_ceil(workers);
        let mut errs: Vec<Result<(), String>> = (0..workers).map(|_| Ok(())).collect();
        let tasks: Vec<_> = cache.ecs_parts[re_b0..re_b1]
            .chunks_mut(group_size)
            .zip(errs.iter_mut())
            .enumerate()
            .map(|(g, (slice, err_slot))| {
                let start_band = re_b0 + g * group_size;
                move || {
                    for (offset, slot) in slice.iter_mut().enumerate() {
                        let bi = start_band + offset;
                        let y0 = bi * rpb;
                        let y1 = (y0 + rpb).min(height);
                        match compress_jpeg(&img.data[y0 * stride..y1 * stride], width, y1 - y0, quality)
                            .and_then(|j| extract_jpeg_ecs(&j))
                        {
                            Ok(ecs) => *slot = ecs,
                            Err(e) => {
                                *err_slot = Err(e);
                                return;
                            }
                        }
                    }
                }
            })
            .collect();
        run_parallel(tasks);
        for e in errs {
            e?;
        }
    } else {
        for bi in re_b0..re_b1 {
            let y0 = bi * rpb;
            let y1 = (y0 + rpb).min(height);
            let jpeg = compress_jpeg(&img.data[y0 * stride..y1 * stride], width, y1 - y0, quality)?;
            cache.ecs_parts[bi] = extract_jpeg_ecs(&jpeg)?;
        }
    }
    Ok(assemble_jpeg_from_cached(&cache.header, &cache.ecs_parts))
}

/// Baseline JPEG at `quality` (1-100, libjpeg's scale), alpha dropped, with
/// 4:2:0 chroma subsampling: Chromium's JPEG screenshots and screencast
/// frames (Skia's encoder) are 4:2:0 at every quality, 100 included.
///
/// libjpeg-turbo, one compressor per thread. A 3840x2160 render (M1 Max, CPU
/// time per encode at q95, photo / gradient / text page): 108 / 64 / 71 ms
/// with jpeg-encoder's scalar 4:4:4, 43 / 24 / 27 ms with libjpeg-turbo 4:4:4
/// (the same bytes), 25 / 13 / 16 ms with 4:2:0.
///
/// An image of [`BAND_PIXELS`] or more is encoded in bands of whole MCU rows
/// on up to [`BANDS`] threads, spliced into one JPEG with restart markers
/// between them ([`splice`]): the same pixels once decoded, for about the same
/// CPU time, in 0.35-0.55 of the time (3840x2160, 4 bands).
pub fn encode_jpeg(img: &RgbaImage, quality: u8) -> Result<Vec<u8>, String> {
    if img.width > 65535 || img.height > 65535 {
        return Err(format!("{}x{} exceeds the JPEG limit of 65535", img.width, img.height));
    }
    let bands = if img.width as usize * img.height as usize >= BAND_PIXELS {
        num_cpus().min(BANDS)
    } else {
        1
    };
    encode_jpeg_in(img, quality, bands)
}

/// [`encode_jpeg`] in up to `bands` bands.
fn encode_jpeg_in(img: &RgbaImage, quality: u8, bands: usize) -> Result<Vec<u8>, String> {
    let quality = quality.clamp(1, 100);
    let (width, height) = (img.width as usize, img.height as usize);
    let mcu_rows = height.div_ceil(16);
    let bands = bands.min(mcu_rows);
    let rows = mcu_rows.div_ceil(bands.max(1)) * 16;
    // The restart interval (MCUs per band) is a u16.
    if bands <= 1 || rows / 16 * width.div_ceil(16) > usize::from(u16::MAX) {
        return compress_jpeg(&img.data, width, height, quality);
    }
    let chunks: Vec<&[u8]> = img.data.chunks(rows * width * 4).collect();
    let mut results: Vec<Result<Vec<u8>, String>> =
        (0..chunks.len()).map(|_| Err("the JPEG encoder panicked".into())).collect();
    let tasks: Vec<_> = chunks
        .into_iter()
        .zip(results.iter_mut())
        .map(|(band, slot)| {
            move || {
                *slot = compress_jpeg(band, width, band.len() / (width * 4), quality);
            }
        })
        .collect();
    run_parallel(tasks);
    let parts = results.into_iter().collect::<Result<Vec<_>, String>>()?;
    splice(&parts, height as u16, (rows / 16 * width.div_ceil(16)) as u16)
}

/// Images of at least this many pixels (1280x720 is 921 K, 3840x2160 is 8.3 M) are encoded in bands.
const BAND_PIXELS: usize = 500_000;
/// At most this many bands (threads): 8 encoded 3840x2160 no faster than 4.
const BANDS: usize = 4;

/// One JPEG of `height` rows of RGBA, on this thread's compressor.
pub(crate) fn compress_jpeg(rgba: &[u8], width: usize, height: usize, quality: u8) -> Result<Vec<u8>, String> {
    thread_local! {
        static COMPRESSOR: RefCell<Option<turbojpeg::Compressor>> = const { RefCell::new(None) };
    }
    COMPRESSOR.with(|slot| {
        let mut slot = slot.borrow_mut();
        let c = match slot.as_mut() {
            Some(c) => c,
            None => slot.insert(turbojpeg::Compressor::new().map_err(|e| e.to_string())?),
        };
        c.set_quality(i32::from(quality)).map_err(|e| e.to_string())?;
        c.set_subsamp(turbojpeg::Subsamp::Sub2x2).map_err(|e| e.to_string())?;
        let image =
            turbojpeg::Image { pixels: rgba, width, pitch: width * 4, height, format: turbojpeg::PixelFormat::RGBA };
        c.compress_to_vec(image).map_err(|e| e.to_string())
    })
}

/// The bands of one image, each a baseline JPEG of the same width, tables and
/// sampling, as one JPEG of `height` rows: the first band's headers with its
/// height replaced and a restart interval of `interval` MCUs (one band's)
/// added, then each band's entropy-coded data, a restart marker between two.
/// A restart resets the DC predictions, as each band's encoding started with.
fn splice(parts: &[Vec<u8>], height: u16, interval: u16) -> Result<Vec<u8>, String> {
    /// Offsets of the SOF0 and SOS segments, and where the entropy-coded data starts.
    fn segments(jpeg: &[u8]) -> Option<(usize, usize, usize)> {
        let (mut at, mut sof) = (2, None);
        while at + 4 <= jpeg.len() && jpeg[at] == 0xFF {
            let marker = jpeg[at + 1];
            let end = at + 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
            match marker {
                0xC0 => sof = Some(at),
                0xDA => return Some((sof?, at, end)),
                _ => {}
            }
            at = end;
        }
        None
    }
    let bad = || "the JPEG encoder wrote an unexpected stream".to_string();
    let (sof, sos, data) = segments(&parts[0]).ok_or_else(bad)?;
    let mut out = Vec::with_capacity(parts.iter().map(Vec::len).sum::<usize>() + 16);
    out.extend_from_slice(&parts[0][..sos]);
    out[sof + 5..sof + 7].copy_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&[0xFF, 0xDD, 0, 4]);
    out.extend_from_slice(&interval.to_be_bytes());
    out.extend_from_slice(&parts[0][sos..data]);
    for (i, part) in parts.iter().enumerate() {
        let (_, _, data) = segments(part).ok_or_else(bad)?;
        let ecs =
            part.get(data..part.len().saturating_sub(2)).filter(|_| part.ends_with(&[0xFF, 0xD9])).ok_or_else(bad)?;
        out.extend_from_slice(ecs);
        if i + 1 < parts.len() {
            out.extend_from_slice(&[0xFF, 0xD0 + (i % 8) as u8]);
        }
    }
    out.extend_from_slice(&[0xFF, 0xD9]);
    Ok(out)
}

/// The image's RGB, 3 bytes a pixel (ffmpeg's `rgb24`), alpha dropped.
pub fn encode_rgb24(img: &RgbaImage) -> Vec<u8> {
    let npix = img.data.len() / 4;
    let out_len = npix * 3;
    let mut out = Vec::with_capacity(out_len);
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        out.set_len(out_len);
        let mut src = img.data.as_ptr();
        let mut dst = out.as_mut_ptr();
        let mut rem = npix;
        while rem >= 16 {
            let rgba = vld4q_u8(src);
            let rgb = uint8x16x3_t(rgba.0, rgba.1, rgba.2);
            vst3q_u8(dst, rgb);
            src = src.add(64);
            dst = dst.add(48);
            rem -= 16;
        }
        while rem > 0 {
            *dst = *src;
            *dst.add(1) = *src.add(1);
            *dst.add(2) = *src.add(2);
            src = src.add(4);
            dst = dst.add(3);
            rem -= 1;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        out.resize(out_len, 0);
        for (o, p) in out.chunks_exact_mut(3).zip(img.data.chunks_exact(4)) {
            o.copy_from_slice(&p[..3]);
        }
    }
    out
}

/// Gray padding of [`encode_yuv420p`] frames (ffmpeg's `gray`, as Playwright
/// pads): RGB 128, 128, 128, and its luma.
const PAD_RGB: i32 = 128;
const PAD_Y: u8 = 126;

/// A video frame of `width` x `height` as ffmpeg's `yuv420p` (I420: the Y
/// plane, then U and V at half resolution rounded up), BT.601 limited range
/// as VP8 takes it: `img` at the top left and gray where it does not reach,
/// as Playwright's recorder pads frames to the video size. Alpha is dropped;
/// chroma is the mean of each 2x2 block. A frame of [`BAND_PIXELS`] or more
/// is converted in bands on up to [`BANDS`] threads: 3840x2160 took 6 ms on
/// one thread, 2 on four (M1 Max).
pub fn encode_yuv420p(img: &RgbaImage, width: u32, height: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let total = w * h + 2 * cw * ch;
    if total == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(total);
    // SAFETY: `yuv420p_band` overwrites every single byte of `ys`, `us`, and `vs`.
    unsafe { out.set_len(total); }
    let bands = if w * h >= BAND_PIXELS {
        num_cpus().min(BANDS).min(ch)
    } else {
        1
    };
    // Chroma rows per band; each covers two luma rows.
    let rows = ch.div_ceil(bands);
    let (ys, uv) = out.split_at_mut(w * h);
    let (us, vs) = uv.split_at_mut(cw * ch);
    let parts = ys.chunks_mut(2 * rows * w).zip(us.chunks_mut(rows * cw)).zip(vs.chunks_mut(rows * cw));
    if bands > 1 {
        let tasks: Vec<_> = parts
            .enumerate()
            .map(|(k, ((y, u), v))| move || yuv420p_band(img, w, h, k * rows, y, u, v))
            .collect();
        run_parallel(tasks);
    } else {
        for (k, ((y, u), v)) in parts.enumerate() {
            yuv420p_band(img, w, h, k * rows, y, u, v);
        }
    }
    out
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn luma_row_neon(src: &[u8], dst: &mut [u8]) {
    use std::arch::aarch64::*;
    let n = dst.len();
    let mut i = 0usize;
    let c_r = vdup_n_u8(66);
    let c_g = vdup_n_u8(129);
    let c_b = vdup_n_u8(25);
    let c_128 = vdupq_n_u16(128);
    let c_16 = vdup_n_u8(16);
    while i + 16 <= n {
        let px = unsafe { vld4q_u8(src.as_ptr().add(i * 4)) };
        let lo = vmlal_u8(vmlal_u8(vmlal_u8(c_128, vget_low_u8(px.0), c_r), vget_low_u8(px.1), c_g), vget_low_u8(px.2), c_b);
        let hi = vmlal_u8(vmlal_u8(vmlal_u8(c_128, vget_high_u8(px.0), c_r), vget_high_u8(px.1), c_g), vget_high_u8(px.2), c_b);
        let y_lo = vadd_u8(vshrn_n_u16::<8>(lo), c_16);
        let y_hi = vadd_u8(vshrn_n_u16::<8>(hi), c_16);
        unsafe { vst1q_u8(dst.as_mut_ptr().add(i), vcombine_u8(y_lo, y_hi)) };
        i += 16;
    }
    for (p, out) in src[i * 4..].chunks_exact(4).zip(&mut dst[i..]) {
        *out = luma(p[0].into(), p[1].into(), p[2].into());
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn chroma_row_neon(r0: &[u8], r1: &[u8], urow: &mut [u8], vrow: &mut [u8]) {
    use std::arch::aarch64::*;
    let inner = urow.len();
    let mut cx = 0usize;
    let c_512 = vdupq_n_s32(512);
    let c_128 = vdupq_n_s32(128);
    while cx + 8 <= inner {
        let p0 = unsafe { vld4q_u8(r0.as_ptr().add(cx * 8)) };
        let p1 = unsafe { vld4q_u8(r1.as_ptr().add(cx * 8)) };
        let r_sum = vaddq_u16(vpaddlq_u8(p0.0), vpaddlq_u8(p1.0));
        let g_sum = vaddq_u16(vpaddlq_u8(p0.1), vpaddlq_u8(p1.1));
        let b_sum = vaddq_u16(vpaddlq_u8(p0.2), vpaddlq_u8(p1.2));

        let r_lo = vreinterpretq_s32_u32(vmovl_u16(vget_low_u16(r_sum)));
        let g_lo = vreinterpretq_s32_u32(vmovl_u16(vget_low_u16(g_sum)));
        let b_lo = vreinterpretq_s32_u32(vmovl_u16(vget_low_u16(b_sum)));

        let r_hi = vreinterpretq_s32_u32(vmovl_u16(vget_high_u16(r_sum)));
        let g_hi = vreinterpretq_s32_u32(vmovl_u16(vget_high_u16(g_sum)));
        let b_hi = vreinterpretq_s32_u32(vmovl_u16(vget_high_u16(b_sum)));

        // U = ((-38*r - 74*g + 112*b + 512) >> 10) + 128
        let u_lo = vaddq_s32(
            vshrq_n_s32::<10>(vmlsq_n_s32(vmlsq_n_s32(vmlaq_n_s32(c_512, b_lo, 112), r_lo, 38), g_lo, 74)),
            c_128,
        );
        let u_hi = vaddq_s32(
            vshrq_n_s32::<10>(vmlsq_n_s32(vmlsq_n_s32(vmlaq_n_s32(c_512, b_hi, 112), r_hi, 38), g_hi, 74)),
            c_128,
        );
        // V = ((112*r - 94*g - 18*b + 512) >> 10) + 128
        let v_lo = vaddq_s32(
            vshrq_n_s32::<10>(vmlsq_n_s32(vmlsq_n_s32(vmlaq_n_s32(c_512, r_lo, 112), g_lo, 94), b_lo, 18)),
            c_128,
        );
        let v_hi = vaddq_s32(
            vshrq_n_s32::<10>(vmlsq_n_s32(vmlsq_n_s32(vmlaq_n_s32(c_512, r_hi, 112), g_hi, 94), b_hi, 18)),
            c_128,
        );

        let u16_vec = vcombine_u16(vreinterpret_u16_s16(vmovn_s32(u_lo)), vreinterpret_u16_s16(vmovn_s32(u_hi)));
        let v16_vec = vcombine_u16(vreinterpret_u16_s16(vmovn_s32(v_lo)), vreinterpret_u16_s16(vmovn_s32(v_hi)));
        unsafe {
            vst1_u8(urow.as_mut_ptr().add(cx), vmovn_u16(u16_vec));
            vst1_u8(vrow.as_mut_ptr().add(cx), vmovn_u16(v16_vec));
        }
        cx += 8;
    }
    for (((a, b), u), v) in r0[cx * 8..]
        .chunks_exact(8)
        .zip(r1[cx * 8..].chunks_exact(8))
        .zip(&mut urow[cx..])
        .zip(&mut vrow[cx..])
    {
        let r = i32::from(a[0]) + i32::from(a[4]) + i32::from(b[0]) + i32::from(b[4]);
        let g = i32::from(a[1]) + i32::from(a[5]) + i32::from(b[1]) + i32::from(b[5]);
        let bl = i32::from(a[2]) + i32::from(a[6]) + i32::from(b[2]) + i32::from(b[6]);
        (*u, *v) = chroma(r, g, bl);
    }
}

/// The rows of an [`encode_yuv420p`] frame from chroma row `cy0` on: `ys`
/// holds its luma rows (from `2 * cy0`), `us` and `vs` its chroma rows.
fn yuv420p_band(img: &RgbaImage, w: usize, h: usize, cy0: usize, ys: &mut [u8], us: &mut [u8], vs: &mut [u8]) {
    let cw = w.div_ceil(2);
    let (iw, ih) = ((img.width as usize).min(w), (img.height as usize).min(h));
    let stride = img.width as usize * 4;
    for (i, yrow) in ys.chunks_exact_mut(w).enumerate() {
        let y = 2 * cy0 + i;
        if y < ih {
            let src = &img.data[y * stride..y * stride + iw * 4];
            #[cfg(target_arch = "aarch64")]
            unsafe {
                luma_row_neon(src, &mut yrow[..iw]);
            }
            #[cfg(not(target_arch = "aarch64"))]
            for (p, out) in src.chunks_exact(4).zip(&mut yrow[..iw]) {
                *out = luma(p[0].into(), p[1].into(), p[2].into());
            }
            yrow[iw..].fill(PAD_Y);
        } else {
            yrow.fill(PAD_Y);
        }
    }
    // Pixels of a 2x2 block past the frame's last odd row or column repeat the edge.
    let px = |x: usize, y: usize| -> [i32; 3] {
        let (x, y) = (x.min(w - 1), y.min(h - 1));
        if x < iw && y < ih {
            let i = y * stride + x * 4;
            [img.data[i].into(), img.data[i + 1].into(), img.data[i + 2].into()]
        } else {
            [PAD_RGB; 3]
        }
    };
    for (i, (urow, vrow)) in us.chunks_exact_mut(cw).zip(vs.chunks_exact_mut(cw)).enumerate() {
        let (y0, y1) = (2 * (cy0 + i), 2 * (cy0 + i) + 1);
        // Whole blocks inside the image: the fast path.
        let inner = if y1 < ih { iw / 2 } else { 0 };
        if inner > 0 {
            let r0 = &img.data[y0 * stride..y0 * stride + inner * 8];
            let r1 = &img.data[y1 * stride..y1 * stride + inner * 8];
            #[cfg(target_arch = "aarch64")]
            unsafe {
                chroma_row_neon(r0, r1, &mut urow[..inner], &mut vrow[..inner]);
            }
            #[cfg(not(target_arch = "aarch64"))]
            for (((a, b), u), v) in
                r0.chunks_exact(8).zip(r1.chunks_exact(8)).zip(&mut urow[..inner]).zip(&mut vrow[..inner])
            {
                let r = i32::from(a[0]) + i32::from(a[4]) + i32::from(b[0]) + i32::from(b[4]);
                let g = i32::from(a[1]) + i32::from(a[5]) + i32::from(b[1]) + i32::from(b[5]);
                let bl = i32::from(a[2]) + i32::from(a[6]) + i32::from(b[2]) + i32::from(b[6]);
                (*u, *v) = chroma(r, g, bl);
            }
        }
        for cx in inner..cw {
            let (x0, x1) = (2 * cx, 2 * cx + 1);
            let [a, b, c, d] = [px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1)];
            let sum = |k: usize| a[k] + b[k] + c[k] + d[k];
            (urow[cx], vrow[cx]) = chroma(sum(0), sum(1), sum(2));
        }
    }
}

/// BT.601 limited-range luma of an RGB pixel.
#[inline]
fn luma(r: i32, g: i32, b: i32) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8
}

/// BT.601 limited-range chroma of the sums of four pixels' channels.
#[inline]
fn chroma(r: i32, g: i32, b: i32) -> (u8, u8) {
    ((((-38 * r - 74 * g + 112 * b + 512) >> 10) + 128) as u8, (((112 * r - 94 * g - 18 * b + 512) >> 10) + 128) as u8)
}

/// Any PNG (palette, gray, 16-bit) to RGBA8.
pub fn decode_png(bytes: &[u8]) -> Result<RgbaImage, String> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(
        png::Transformations::EXPAND | png::Transformations::ALPHA | png::Transformations::STRIP_16,
    );
    let mut reader = dec.read_info().map_err(|e| format!("not a PNG: {e}"))?;
    let size = reader.output_buffer_size().ok_or("PNG too large")?;
    let mut data = vec![0; size];
    let info = reader.next_frame(&mut data).map_err(|e| format!("bad PNG: {e}"))?;
    data.truncate(info.buffer_size());
    let data = match info.color_type {
        png::ColorType::Rgba => data,
        png::ColorType::GrayscaleAlpha => data.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        other => return Err(format!("unsupported PNG color type {other:?}")),
    };
    Ok(RgbaImage { width: info.width, height: info.height, data })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompareResult {
    /// No pixel differs by more than the tolerance (sizes equal).
    pub equal: bool,
    /// Pixels whose largest per-channel difference exceeds the tolerance.
    /// With `stop_after`, counting stops past that many. A size mismatch
    /// counts every pixel of the larger image.
    pub diff_pixels: u64,
}

/// Compares `a` with `b`. `tolerance`: largest allowed per-channel absolute
/// difference (0 = exact). `stop_after`: stop counting once more than this
/// many pixels differ (the verdict is known).
pub fn compare(a: &RgbaImage, b: &RgbaImage, tolerance: u8, stop_after: Option<u64>) -> CompareResult {
    if a.width != b.width || a.height != b.height {
        let n = (a.width as u64 * a.height as u64).max(b.width as u64 * b.height as u64);
        return CompareResult { equal: false, diff_pixels: n };
    }
    if a.data == b.data {
        return CompareResult { equal: true, diff_pixels: 0 };
    }
    let mut diff = 0u64;
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        let vtol = unsafe { vdupq_n_u8(tolerance) };
        let len = a.data.len();
        let mut i = 0usize;
        while i + 64 <= len {
            unsafe {
                let pa = a.data.as_ptr().add(i);
                let pb = b.data.as_ptr().add(i);
                let g0 = vreinterpretq_u32_u8(vcgtq_u8(vabdq_u8(vld1q_u8(pa), vld1q_u8(pb)), vtol));
                let g1 = vreinterpretq_u32_u8(vcgtq_u8(vabdq_u8(vld1q_u8(pa.add(16)), vld1q_u8(pb.add(16))), vtol));
                let g2 = vreinterpretq_u32_u8(vcgtq_u8(vabdq_u8(vld1q_u8(pa.add(32)), vld1q_u8(pb.add(32))), vtol));
                let g3 = vreinterpretq_u32_u8(vcgtq_u8(vabdq_u8(vld1q_u8(pa.add(48)), vld1q_u8(pb.add(48))), vtol));
                let any = vorrq_u32(vorrq_u32(g0, g1), vorrq_u32(g2, g3));
                if vmaxvq_u32(any) != 0 {
                    let count4 = |g: uint32x4_t| -> u64 {
                        // Each non-zero u32 lane becomes 0xFFFF_FFFF; vaddvq_u32(vshrq_n_u32::<31>(vtstq_u32(g, g))) counts differing pixels.
                        vaddvq_u32(vshrq_n_u32::<31>(vtstq_u32(g, g))) as u64
                    };
                    diff += count4(g0) + count4(g1) + count4(g2) + count4(g3);
                    if stop_after.is_some_and(|n| diff > n) {
                        return CompareResult { equal: false, diff_pixels: diff };
                    }
                }
            }
            i += 64;
        }
        for (pa, pb) in a.data[i..].chunks_exact(4).zip(b.data[i..].chunks_exact(4)) {
            if channel_diff(pa, pb) > tolerance {
                diff += 1;
                if stop_after.is_some_and(|n| diff > n) {
                    return CompareResult { equal: false, diff_pixels: diff };
                }
            }
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        for (ca, cb) in a.data.chunks(64).zip(b.data.chunks(64)) {
            if ca == cb {
                continue;
            }
            for (pa, pb) in ca.chunks_exact(4).zip(cb.chunks_exact(4)) {
                if channel_diff(pa, pb) > tolerance {
                    diff += 1;
                    if stop_after.is_some_and(|n| diff > n) {
                        return CompareResult { equal: false, diff_pixels: diff };
                    }
                }
            }
        }
    }
    CompareResult { equal: diff == 0, diff_pixels: diff }
}

fn channel_diff(a: &[u8], b: &[u8]) -> u8 {
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
}

#[inline]
fn fade_gray(p: &[u8]) -> [u8; 4] {
    let l = ((p[0] as u32 + p[1] as u32 + p[2] as u32) / 3) as u8;
    let f = 192 + l / 4;
    [f, f, f, 255]
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn diff_same_size_neon(actual: &[u8], expected: &[u8], out: &mut [u8], tolerance: u8) {
    use std::arch::aarch64::*;
    let len = actual.len();
    let mut i = 0usize;
    let vtol = vdupq_n_u8(tolerance);
    let c_192 = vdupq_n_u8(192);
    let c_255 = vdupq_n_u8(255);
    let c_0 = vdupq_n_u8(0);
    while i + 64 <= len {
        let (rgba, b_rgba) = unsafe {
            let pa = actual.as_ptr().add(i);
            let pb = expected.as_ptr().add(i);
            (vld4q_u8(pa), vld4q_u8(pb))
        };

        // Compute faded gray for 16 pixels: f = 192 + ((r + g + b) / 3) / 4.
        let sum_lo = vaddq_u16(vaddl_u8(vget_low_u8(rgba.0), vget_low_u8(rgba.1)), vmovl_u8(vget_low_u8(rgba.2)));
        let sum_hi = vaddq_u16(vaddl_u8(vget_high_u8(rgba.0), vget_high_u8(rgba.1)), vmovl_u8(vget_high_u8(rgba.2)));
        // Exact integer division by 3 for 0..=765: (2 * sum * 10923) >> 16 == sum / 3.
        let div_lo = vreinterpretq_u16_s16(vqdmulhq_n_s16(vreinterpretq_s16_u16(sum_lo), 10923));
        let div_hi = vreinterpretq_u16_s16(vqdmulhq_n_s16(vreinterpretq_s16_u16(sum_hi), 10923));
        let l = vcombine_u8(vmovn_u16(div_lo), vmovn_u16(div_hi));
        let f = vaddq_u8(c_192, vshrq_n_u8::<2>(l));

        // Check per-pixel diff > tolerance across 4 RGBA channels.
        let m_r = vcgtq_u8(vabdq_u8(rgba.0, b_rgba.0), vtol);
        let m_g = vcgtq_u8(vabdq_u8(rgba.1, b_rgba.1), vtol);
        let m_b = vcgtq_u8(vabdq_u8(rgba.2, b_rgba.2), vtol);
        let m_a = vcgtq_u8(vabdq_u8(rgba.3, b_rgba.3), vtol);
        let mask = vorrq_u8(vorrq_u8(m_r, m_g), vorrq_u8(m_b, m_a));

        let out_r = vbslq_u8(mask, c_255, f);
        let out_gb = vbslq_u8(mask, c_0, f);
        unsafe { vst4q_u8(out.as_mut_ptr().add(i), uint8x16x4_t(out_r, out_gb, out_gb, c_255)) };
        i += 64;
    }
    for ((pa, pb), dst) in actual[i..].chunks_exact(4).zip(expected[i..].chunks_exact(4)).zip(out[i..].chunks_exact_mut(4)) {
        if channel_diff(pa, pb) <= tolerance {
            dst.copy_from_slice(&fade_gray(pa));
        } else {
            dst.copy_from_slice(&[255, 0, 0, 255]);
        }
    }
}

/// Differing pixels red over a faded gray copy of `actual`. Sizes may
/// differ: the image covers both, area outside one of them counts as
/// differing.
pub fn diff_image(actual: &RgbaImage, expected: &RgbaImage, tolerance: u8) -> RgbaImage {
    let (w, h) = (actual.width.max(expected.width), actual.height.max(expected.height));
    let len = w as usize * h as usize * 4;
    if actual.width == expected.width && actual.height == expected.height {
        let mut data = Vec::with_capacity(len);
        #[cfg(target_arch = "aarch64")]
        unsafe {
            data.set_len(len);
            if w as usize * h as usize >= BAND_PIXELS {
                let bands = num_cpus().min(BANDS);
                let rows_per_band = (h as usize).div_ceil(bands);
                let chunk_bytes = rows_per_band * (w as usize) * 4;
                let tasks: Vec<_> = actual
                    .data
                    .chunks(chunk_bytes)
                    .zip(expected.data.chunks(chunk_bytes))
                    .zip(data.chunks_mut(chunk_bytes))
                    .map(|((ca, cb), co)| move || diff_same_size_neon(ca, cb, co, tolerance))
                    .collect();
                run_parallel(tasks);
            } else {
                diff_same_size_neon(&actual.data, &expected.data, &mut data, tolerance);
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            data.resize(len, 0);
            for ((ca, cb), out) in actual.data.chunks(64).zip(expected.data.chunks(64)).zip(data.chunks_mut(64)) {
                if ca == cb {
                    for (p, dst) in ca.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
                        dst.copy_from_slice(&fade_gray(p));
                    }
                    continue;
                }
                for ((pa, pb), dst) in ca.chunks_exact(4).zip(cb.chunks_exact(4)).zip(out.chunks_exact_mut(4)) {
                    if channel_diff(pa, pb) <= tolerance {
                        dst.copy_from_slice(&fade_gray(pa));
                    } else {
                        dst.copy_from_slice(&[255, 0, 0, 255]);
                    }
                }
            }
        }
        return RgbaImage { width: w, height: h, data };
    }
    let mut data = vec![0u8; len];
    let min_w = actual.width.min(expected.width) as usize;
    let min_h = actual.height.min(expected.height) as usize;
    let a_stride = actual.width as usize * 4;
    let e_stride = expected.width as usize * 4;
    let d_stride = w as usize * 4;
    for y in 0..h as usize {
        let d_row = &mut data[y * d_stride..(y + 1) * d_stride];
        if y < min_h {
            let a_row = &actual.data[y * a_stride..y * a_stride + min_w * 4];
            let e_row = &expected.data[y * e_stride..y * e_stride + min_w * 4];
            for ((pa, pb), dst) in a_row.chunks_exact(4).zip(e_row.chunks_exact(4)).zip(d_row[..min_w * 4].chunks_exact_mut(4)) {
                if channel_diff(pa, pb) <= tolerance {
                    dst.copy_from_slice(&fade_gray(pa));
                } else {
                    dst.copy_from_slice(&[255, 0, 0, 255]);
                }
            }
            for dst in d_row[min_w * 4..].chunks_exact_mut(4) {
                dst.copy_from_slice(&[255, 0, 0, 255]);
            }
        } else {
            for dst in d_row.chunks_exact_mut(4) {
                dst.copy_from_slice(&[255, 0, 0, 255]);
            }
        }
    }
    RgbaImage { width: w, height: h, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test image with detail in every channel: gradients, a checkerboard and noise.
    fn busy(width: u32, height: u32) -> RgbaImage {
        let mut seed = 0x2545_f491_u32;
        let mut data = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            for x in 0..width {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let check = if (x / 7 + y / 5) % 2 == 0 { 60 } else { 0 };
                data.extend_from_slice(&[
                    (x * 255 / width) as u8,
                    (y * 255 / height) as u8 ^ check,
                    (seed & 0x3f) as u8 + 100,
                    255,
                ]);
            }
        }
        RgbaImage { width, height, data }
    }

    fn decode(jpeg: &[u8]) -> Vec<u8> {
        image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg).unwrap().to_rgb8().into_raw()
    }

    /// Bands spliced with restart markers decode to exactly the pixels of one encode, whatever
    /// the band count, the last band's height (not a whole MCU row) and the width (not one either).
    #[test]
    fn jpeg_bands_decode_as_one_encode() {
        for (w, h) in [(333, 250), (64, 16), (1000, 49)] {
            let img = busy(w, h);
            let one = encode_jpeg_in(&img, 90, 1).unwrap();
            assert!(!one.windows(2).any(|m| m == [0xFF, 0xDD]), "one band: no restart interval");
            for bands in [2, 3, 4] {
                let banded = encode_jpeg_in(&img, 90, bands).unwrap();
                let restarts = banded.windows(2).filter(|m| m[0] == 0xFF && (0xD0..=0xD7).contains(&m[1])).count();
                let rows = (h as usize).div_ceil(16).div_ceil(bands) * 16;
                assert_eq!(
                    restarts,
                    (h as usize).div_ceil(rows) - 1,
                    "{w}x{h} in {bands}: a restart between two bands"
                );
                assert_eq!(decode(&banded), decode(&one), "{w}x{h} in {bands} bands");
            }
        }
    }

    /// Luma and chroma of known colors (BT.601 limited range, as ffmpeg's yuv420p is read),
    /// gray where the image does not reach, chroma the mean of each 2x2 block, odd sizes.
    #[test]
    fn yuv420p_frames() {
        assert_eq!(luma(128, 128, 128), PAD_Y);
        let px = |c: [u8; 3]| [c[0], c[1], c[2], 255];
        // 2x2: white, black / red, red.
        let img = RgbaImage {
            width: 2,
            height: 2,
            data: [px([255; 3]), px([0; 3]), px([255, 0, 0]), px([255, 0, 0])].concat(),
        };
        let f = encode_yuv420p(&img, 2, 2);
        assert_eq!(&f[..4], &[235, 16, 82, 82]);
        // Chroma of the block's mean color: (191, 64, 64).
        assert_eq!(&f[4..], &[chroma(765, 255, 255).0, chroma(765, 255, 255).1]);
        assert_eq!(chroma(4 * 255, 0, 0), (90, 240), "red");
        // A 1x1 white image in a 3x3 frame: gray around it; the odd edge's chroma repeats it.
        let one = RgbaImage { width: 1, height: 1, data: px([255; 3]).to_vec() };
        let f = encode_yuv420p(&one, 3, 3);
        assert_eq!(f.len(), 9 + 2 * 4);
        assert_eq!(&f[..9], &[235, PAD_Y, PAD_Y, PAD_Y, PAD_Y, PAD_Y, PAD_Y, PAD_Y, PAD_Y]);
        assert_eq!(&f[9..13], &[128; 4], "white and gray have no chroma");
        // A larger image than the frame is cut.
        let big = busy(10, 10);
        let f = encode_yuv420p(&big, 4, 2);
        assert_eq!(f[3], luma(big.data[12].into(), big.data[13].into(), big.data[14].into()));
    }

    /// A large frame converted in bands on threads is the frame converted in one, also with
    /// an odd height and a padded edge.
    #[test]
    fn yuv420p_bands_convert_as_one() {
        let img = busy(2601, 1599);
        let (w, h): (usize, usize) = (2602, 1601);
        let banded = encode_yuv420p(&img, w as u32, h as u32);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let mut one = vec![0u8; w * h + 2 * cw * ch];
        let (ys, uv) = one.split_at_mut(w * h);
        let (us, vs) = uv.split_at_mut(cw * ch);
        yuv420p_band(&img, w, h, 0, ys, us, vs);
        assert!(banded == one, "bands differ from one conversion");
    }

    #[test]
    fn png_parallel_bands_roundtrip_bit_exact() {
        for (w, h) in [(333, 250), (64, 17), (1000, 49), (600, 500)] {
            let img = busy(w, h);
            for bands in [2, 3, 4] {
                let encoded = encode_png_parallel(&img, bands);
                let decoded = decode_png(&encoded).expect("decode_png parallel");
                assert_eq!(decoded, img, "busy {w}x{h} in {bands} bands");
                let via_image = image::load_from_memory_with_format(&encoded, image::ImageFormat::Png)
                    .expect("image crate decode")
                    .to_rgba8();
                assert_eq!(via_image.as_raw(), &img.data, "image crate {w}x{h} in {bands} bands");
            }
        }
        // Solid flat image exercises long zero runs (> 258 bytes) across multiple bands.
        let solid = RgbaImage { width: 640, height: 480, data: [240, 244, 248, 255].repeat(640 * 480) };
        let encoded = encode_png(&solid);
        assert_eq!(decode_png(&encoded).expect("solid decode"), solid);
        // Translucent image exercises non-255 alpha preservation.
        let mut alpha = busy(512, 512);
        for (i, p) in alpha.data.chunks_exact_mut(4).enumerate() {
            p[3] = (i % 256) as u8;
        }
        let encoded = encode_png(&alpha);
        assert_eq!(decode_png(&encoded).expect("alpha decode"), alpha);
    }
}
