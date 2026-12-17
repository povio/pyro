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
    let trailer = band.adler.to_be_bytes();
    band.payload.extend_from_slice(&trailer);
    band.crc = crc32_update(band.crc, &trailer);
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
            #[cfg(target_arch = "aarch64")]
            {
                use std::arch::aarch64::{vld1q_u8, vst1q_u8, vsubq_u8};
                let mut i = 4usize;
                let end = stride - ((stride - 4) & 15);
                // SAFETY: `i + 16 <= stride == row.len() == dst.len()` and `i >= 4`.
                unsafe {
                    let src_ptr = row.as_ptr();
                    let dst_ptr = dst.as_mut_ptr();
                    while i < end {
                        let cur = vld1q_u8(src_ptr.add(i));
                        let prev = vld1q_u8(src_ptr.add(i - 4));
                        vst1q_u8(dst_ptr.add(i), vsubq_u8(cur, prev));
                        i += 16;
                    }
                }
                while i < stride {
                    dst[i] = row[i].wrapping_sub(row[i - 4]);
                    i += 1;
                }
            }
            #[cfg(not(target_arch = "aarch64"))]
            {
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
            }
        } else {
            dst.copy_from_slice(row);
        }
        adler = adler32_update(adler, &row_buf);
        writer.write_row(&row_buf);
    }

    let payload = writer.finish(!is_last);
    // Compute the IDAT CRC on the worker thread for every band; the last band folds
    // only the 4-byte combined Adler-32 trailer on the main thread.
    let crc = crc32_update(crc32_update(0, b"IDAT"), &payload);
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
        let trailer = combined_adler.to_be_bytes();
        last.payload.extend_from_slice(&trailer);
        last.crc = crc32_update(last.crc, &trailer);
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

pub(crate) fn crc32_update_pub(crc: u32, data: &[u8]) -> u32 {
    crc32_update(crc, data)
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
    let pixels = img.data.len() / 4;
    let out_len = pixels * 3;
    if out_len == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(out_len);
    let src = &img.data[..pixels * 4];
    if pixels >= BAND_PIXELS {
        let bands = num_cpus().min(BANDS);
        if bands >= 2 {
            // Split on 16-pixel boundaries so every band hits the full NEON loop.
            let pixels_per_band = ((pixels.div_ceil(bands) + 15) & !15).max(16);
            let dst = &mut out.spare_capacity_mut()[..out_len];
            let tasks: Vec<_> = src
                .chunks(pixels_per_band * 4)
                .zip(dst.chunks_mut(pixels_per_band * 3))
                .map(|(s, d)| move || encode_rgb24_slice(s, d))
                .collect();
            run_parallel(tasks);
            // SAFETY: every byte in `0..out_len` was initialized by `encode_rgb24_slice`.
            unsafe {
                out.set_len(out_len);
            }
            return out;
        }
    }
    encode_rgb24_slice(src, &mut out.spare_capacity_mut()[..out_len]);
    // SAFETY: every byte in `0..out_len` was initialized by `encode_rgb24_slice`.
    unsafe {
        out.set_len(out_len);
    }
    out
}

#[inline]
fn encode_rgb24_slice(src: &[u8], dst: &mut [std::mem::MaybeUninit<u8>]) {
    let pixels = src.len() / 4;
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{uint8x16x3_t, vld4q_u8, vst3q_u8};
        let chunks = pixels / 16;
        // SAFETY: `src` has `pixels * 4 >= chunks * 64` bytes; `dst` has `pixels * 3` bytes.
        unsafe {
            let mut sp = src.as_ptr();
            let mut dp = dst.as_mut_ptr() as *mut u8;
            for _ in 0..chunks {
                let rgba = vld4q_u8(sp);
                vst3q_u8(dp, uint8x16x3_t(rgba.0, rgba.1, rgba.2));
                sp = sp.add(64);
                dp = dp.add(48);
            }
            for _ in (chunks * 16)..pixels {
                std::ptr::copy_nonoverlapping(sp, dp, 3);
                sp = sp.add(4);
                dp = dp.add(3);
            }
        }
        return;
    }
    #[cfg(not(target_arch = "aarch64"))]
    for (o, p) in dst.chunks_exact_mut(3).zip(src.chunks_exact(4)) {
        o[0].write(p[0]);
        o[1].write(p[1]);
        o[2].write(p[2]);
    }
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
    use std::mem::MaybeUninit;
    let (w, h) = (width as usize, height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let total = w * h + 2 * cw * ch;
    if total == 0 {
        return Vec::new();
    }
    let mut out: Vec<u8> = Vec::with_capacity(total);
    let bands = if w * h >= BAND_PIXELS {
        num_cpus().min(BANDS).min(ch)
    } else {
        1
    };
    // Chroma rows per band; each covers two luma rows.
    let rows = ch.div_ceil(bands);
    let spare: &mut [MaybeUninit<u8>] = &mut out.spare_capacity_mut()[..total];
    let (ys, uv) = spare.split_at_mut(w * h);
    let (us, vs) = uv.split_at_mut(cw * ch);
    let parts = ys.chunks_mut(2 * rows * w).zip(us.chunks_mut(rows * cw)).zip(vs.chunks_mut(rows * cw));
    if bands > 1 {
        let tasks: Vec<_> = parts
            .enumerate()
            .map(|(k, ((y, u), v))| move || yuv420p_band(img, w, h, k * rows, y, u, v))
            .collect();
        assert!(run_parallel(tasks), "yuv420p worker panicked");
    } else {
        for (k, ((y, u), v)) in parts.enumerate() {
            yuv420p_band(img, w, h, k * rows, y, u, v);
        }
    }
    // SAFETY: `yuv420p_band` initializes every byte of `ys`, `us`, and `vs` across all bands.
    unsafe {
        out.set_len(total);
    }
    out
}

/// The rows of an [`encode_yuv420p`] frame from chroma row `cy0` on: `ys`
/// holds its luma rows (from `2 * cy0`), `us` and `vs` its chroma rows.
fn yuv420p_band(
    img: &RgbaImage,
    w: usize,
    h: usize,
    cy0: usize,
    ys: &mut [std::mem::MaybeUninit<u8>],
    us: &mut [std::mem::MaybeUninit<u8>],
    vs: &mut [std::mem::MaybeUninit<u8>],
) {
    use std::mem::MaybeUninit;
    let cw = w.div_ceil(2);
    let (iw, ih) = ((img.width as usize).min(w), (img.height as usize).min(h));
    let stride = img.width as usize * 4;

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

    let chroma_rows = us.len() / cw;
    let mut y_rem = ys;
    for i in 0..chroma_rows {
        let (y0, y1) = (2 * (cy0 + i), 2 * (cy0 + i) + 1);
        let (yrow0, rest) = y_rem.split_at_mut(w);
        let (yrow1_opt, next_rem) = if rest.len() >= w {
            let (r1, r2) = rest.split_at_mut(w);
            (Some(r1), r2)
        } else {
            (None, rest)
        };
        y_rem = next_rem;
        let urow = &mut us[i * cw..(i + 1) * cw];
        let vrow = &mut vs[i * cw..(i + 1) * cw];

        if let Some(yrow1) = yrow1_opt {
            if y1 < ih {
                let inner = iw / 2;
                let r0 = &img.data[y0 * stride..y0 * stride + iw * 4];
                let r1 = &img.data[y1 * stride..y1 * stride + iw * 4];
                let mut cx = 0usize;

                #[cfg(target_arch = "aarch64")]
                {
                    let vec_blocks = inner / 8; // 8 chroma pixels = 16 luma pixels per row
                    if vec_blocks > 0 {
                        // SAFETY: `vec_blocks * 16 <= iw <= w` and `vec_blocks * 8 <= inner <= cw`.
                        unsafe {
                            yuv420p_pair_neon(
                                r0.as_ptr(),
                                r1.as_ptr(),
                                yrow0.as_mut_ptr().cast::<u8>(),
                                yrow1.as_mut_ptr().cast::<u8>(),
                                urow.as_mut_ptr().cast::<u8>(),
                                vrow.as_mut_ptr().cast::<u8>(),
                                vec_blocks,
                            );
                        }
                        cx = vec_blocks * 8;
                    }
                }

                // Remaining whole 2x2 blocks inside `iw`.
                while cx < inner {
                    let x = cx * 2;
                    let a = &r0[x * 4..x * 4 + 8];
                    let b = &r1[x * 4..x * 4 + 8];
                    let (r00, g00, b00): (i32, i32, i32) = (a[0].into(), a[1].into(), a[2].into());
                    let (r01, g01, b01): (i32, i32, i32) = (a[4].into(), a[5].into(), a[6].into());
                    let (r10, g10, b10): (i32, i32, i32) = (b[0].into(), b[1].into(), b[2].into());
                    let (r11, g11, b11): (i32, i32, i32) = (b[4].into(), b[5].into(), b[6].into());
                    yrow0[x].write(luma(r00, g00, b00));
                    yrow0[x + 1].write(luma(r01, g01, b01));
                    yrow1[x].write(luma(r10, g10, b10));
                    yrow1[x + 1].write(luma(r11, g11, b11));
                    let (cu, cv) = chroma(r00 + r01 + r10 + r11, g00 + g01 + g10 + g11, b00 + b01 + b10 + b11);
                    urow[cx].write(cu);
                    vrow[cx].write(cv);
                    cx += 1;
                }
                // Trailing odd pixel column inside `iw`.
                if inner * 2 < iw {
                    let x = inner * 2;
                    let a = &r0[x * 4..x * 4 + 4];
                    let b = &r1[x * 4..x * 4 + 4];
                    yrow0[x].write(luma(a[0].into(), a[1].into(), a[2].into()));
                    yrow1[x].write(luma(b[0].into(), b[1].into(), b[2].into()));
                }
                yrow0[iw..].fill(MaybeUninit::new(PAD_Y));
                yrow1[iw..].fill(MaybeUninit::new(PAD_Y));
                for cxi in inner..cw {
                    let (x0, x1) = (2 * cxi, 2 * cxi + 1);
                    let [a, b, c, d] = [px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1)];
                    let sum = |k: usize| a[k] + b[k] + c[k] + d[k];
                    let (cu, cv) = chroma(sum(0), sum(1), sum(2));
                    urow[cxi].write(cu);
                    vrow[cxi].write(cv);
                }
                continue;
            }
            // One or both rows are past `ih`: fill luma rows and chroma edges.
            for (y, yrow) in [(y0, yrow0), (y1, yrow1)] {
                if y < ih {
                    let src = &img.data[y * stride..y * stride + iw * 4];
                    for (p, out) in src.chunks_exact(4).zip(&mut yrow[..iw]) {
                        out.write(luma(p[0].into(), p[1].into(), p[2].into()));
                    }
                    yrow[iw..].fill(MaybeUninit::new(PAD_Y));
                } else {
                    yrow.fill(MaybeUninit::new(PAD_Y));
                }
            }
        } else {
            // Final odd row of an odd-height frame.
            if y0 < ih {
                let src = &img.data[y0 * stride..y0 * stride + iw * 4];
                for (p, out) in src.chunks_exact(4).zip(&mut yrow0[..iw]) {
                    out.write(luma(p[0].into(), p[1].into(), p[2].into()));
                }
                yrow0[iw..].fill(MaybeUninit::new(PAD_Y));
            } else {
                yrow0.fill(MaybeUninit::new(PAD_Y));
            }
        }
        for cx in 0..cw {
            let (x0, x1) = (2 * cx, 2 * cx + 1);
            let [a, b, c, d] = [px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1)];
            let sum = |k: usize| a[k] + b[k] + c[k] + d[k];
            let (cu, cv) = chroma(sum(0), sum(1), sum(2));
            urow[cx].write(cu);
            vrow[cx].write(cv);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn yuv420p_pair_neon(
    mut r0: *const u8,
    mut r1: *const u8,
    mut y0: *mut u8,
    mut y1: *mut u8,
    mut u: *mut u8,
    mut v: *mut u8,
    blocks: usize,
) {
    use std::arch::aarch64::*;
    unsafe {
        let c66 = vdup_n_u8(66);
        let c129 = vdup_n_u8(129);
        let c25 = vdup_n_u8(25);
        let c128_u16 = vdupq_n_u16(128);
        let c16_u8 = vdup_n_u8(16);

        let c512 = vdupq_n_s32(512);
        let c128_s16 = vdupq_n_s16(128);
        let cm38 = vdup_n_s16(-38);
        let cm74 = vdup_n_s16(-74);
        let c112 = vdup_n_s16(112);
        let cm94 = vdup_n_s16(-94);
        let cm18 = vdup_n_s16(-18);

        for _ in 0..blocks {
            let p0 = vld4q_u8(r0);
            let p1 = vld4q_u8(r1);

            // Row 0 luma (16 pixels): (((66*r + 129*g + 25*b + 128) >> 8) + 16)
            let mut y0_lo = vmlal_u8(c128_u16, vget_low_u8(p0.0), c66);
            y0_lo = vmlal_u8(y0_lo, vget_low_u8(p0.1), c129);
            y0_lo = vmlal_u8(y0_lo, vget_low_u8(p0.2), c25);
            let y0_lo8 = vadd_u8(vshrn_n_u16(y0_lo, 8), c16_u8);

            let mut y0_hi = vmlal_u8(c128_u16, vget_high_u8(p0.0), c66);
            y0_hi = vmlal_u8(y0_hi, vget_high_u8(p0.1), c129);
            y0_hi = vmlal_u8(y0_hi, vget_high_u8(p0.2), c25);
            let y0_hi8 = vadd_u8(vshrn_n_u16(y0_hi, 8), c16_u8);
            vst1q_u8(y0, vcombine_u8(y0_lo8, y0_hi8));

            // Row 1 luma (16 pixels)
            let mut y1_lo = vmlal_u8(c128_u16, vget_low_u8(p1.0), c66);
            y1_lo = vmlal_u8(y1_lo, vget_low_u8(p1.1), c129);
            y1_lo = vmlal_u8(y1_lo, vget_low_u8(p1.2), c25);
            let y1_lo8 = vadd_u8(vshrn_n_u16(y1_lo, 8), c16_u8);

            let mut y1_hi = vmlal_u8(c128_u16, vget_high_u8(p1.0), c66);
            y1_hi = vmlal_u8(y1_hi, vget_high_u8(p1.1), c129);
            y1_hi = vmlal_u8(y1_hi, vget_high_u8(p1.2), c25);
            let y1_hi8 = vadd_u8(vshrn_n_u16(y1_hi, 8), c16_u8);
            vst1q_u8(y1, vcombine_u8(y1_lo8, y1_hi8));

            // 2x2 channel sums (8 chroma pixels, each in 0..=1020)
            let rs = vreinterpretq_s16_u16(vpadalq_u8(vpaddlq_u8(p0.0), p1.0));
            let gs = vreinterpretq_s16_u16(vpadalq_u8(vpaddlq_u8(p0.1), p1.1));
            let bs = vreinterpretq_s16_u16(vpadalq_u8(vpaddlq_u8(p0.2), p1.2));

            let (r_lo, r_hi) = (vget_low_s16(rs), vget_high_s16(rs));
            let (g_lo, g_hi) = (vget_low_s16(gs), vget_high_s16(gs));
            let (b_lo, b_hi) = (vget_low_s16(bs), vget_high_s16(bs));

            // U = (((-38*r - 74*g + 112*b + 512) >> 10) + 128)
            let mut u_lo = vmlal_s16(c512, r_lo, cm38);
            u_lo = vmlal_s16(u_lo, g_lo, cm74);
            u_lo = vmlal_s16(u_lo, b_lo, c112);

            let mut u_hi = vmlal_s16(c512, r_hi, cm38);
            u_hi = vmlal_s16(u_hi, g_hi, cm74);
            u_hi = vmlal_s16(u_hi, b_hi, c112);

            let u16v = vaddq_s16(vcombine_s16(vshrn_n_s32(u_lo, 10), vshrn_n_s32(u_hi, 10)), c128_s16);
            vst1_u8(u, vmovn_u16(vreinterpretq_u16_s16(u16v)));

            // V = (((112*r - 94*g - 18*b + 512) >> 10) + 128)
            let mut v_lo = vmlal_s16(c512, r_lo, c112);
            v_lo = vmlal_s16(v_lo, g_lo, cm94);
            v_lo = vmlal_s16(v_lo, b_lo, cm18);

            let mut v_hi = vmlal_s16(c512, r_hi, c112);
            v_hi = vmlal_s16(v_hi, g_hi, cm94);
            v_hi = vmlal_s16(v_hi, b_hi, cm18);

            let v16v = vaddq_s16(vcombine_s16(vshrn_n_s32(v_lo, 10), vshrn_n_s32(v_hi, 10)), c128_s16);
            vst1_u8(v, vmovn_u16(vreinterpretq_u16_s16(v16v)));

            r0 = r0.add(64);
            r1 = r1.add(64);
            y0 = y0.add(16);
            y1 = y1.add(16);
            u = u.add(8);
            v = v.add(8);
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
    let mut diff = 0u64;
    // Single pass: 256-byte (64-pixel) memcmp skips equal regions at memory bandwidth
    // without a redundant full-buffer pre-scan when any pixel differs.
    if tolerance == 0 {
        for (ca, cb) in a.data.chunks(256).zip(b.data.chunks(256)) {
            if ca == cb {
                continue;
            }
            for (pa, pb) in ca.chunks_exact(4).zip(cb.chunks_exact(4)) {
                if pa != pb {
                    diff += 1;
                    if stop_after.is_some_and(|n| diff > n) {
                        return CompareResult { equal: false, diff_pixels: diff };
                    }
                }
            }
        }
    } else {
        #[cfg(target_arch = "aarch64")]
        {
            use std::arch::aarch64::*;
            let len = a.data.len().min(b.data.len());
            let chunks = len / 64;
            let vtol = unsafe { vdupq_n_u8(tolerance) };
            let mut offset = 0usize;
            for _ in 0..chunks {
                // SAFETY: `offset + 64 <= len <= a.data.len(), b.data.len()`.
                let any_diff = unsafe {
                    let pa = a.data.as_ptr().add(offset);
                    let pb = b.data.as_ptr().add(offset);
                    let m0 = vcgtq_u8(vabdq_u8(vld1q_u8(pa), vld1q_u8(pb)), vtol);
                    let m1 = vcgtq_u8(vabdq_u8(vld1q_u8(pa.add(16)), vld1q_u8(pb.add(16))), vtol);
                    let m2 = vcgtq_u8(vabdq_u8(vld1q_u8(pa.add(32)), vld1q_u8(pb.add(32))), vtol);
                    let m3 = vcgtq_u8(vabdq_u8(vld1q_u8(pa.add(48)), vld1q_u8(pb.add(48))), vtol);
                    let any = vorrq_u8(vorrq_u8(m0, m1), vorrq_u8(m2, m3));
                    if vmaxvq_u32(vreinterpretq_u32_u8(any)) == 0 {
                        0u64
                    } else {
                        let c0 = vshrq_n_u32(vmvnq_u32(vceqzq_u32(vreinterpretq_u32_u8(m0))), 31);
                        let c1 = vshrq_n_u32(vmvnq_u32(vceqzq_u32(vreinterpretq_u32_u8(m1))), 31);
                        let c2 = vshrq_n_u32(vmvnq_u32(vceqzq_u32(vreinterpretq_u32_u8(m2))), 31);
                        let c3 = vshrq_n_u32(vmvnq_u32(vceqzq_u32(vreinterpretq_u32_u8(m3))), 31);
                        vaddvq_u32(vaddq_u32(vaddq_u32(c0, c1), vaddq_u32(c2, c3))) as u64
                    }
                };
                if any_diff > 0 {
                    if let Some(limit) = stop_after {
                        if diff + any_diff > limit {
                            return CompareResult { equal: false, diff_pixels: limit + 1 };
                        }
                    }
                    diff += any_diff;
                }
                offset += 64;
            }
            for (pa, pb) in a.data[offset..len].chunks_exact(4).zip(b.data[offset..len].chunks_exact(4)) {
                if channel_diff(pa, pb) > tolerance {
                    diff += 1;
                    if stop_after.is_some_and(|n| diff > n) {
                        return CompareResult { equal: false, diff_pixels: diff };
                    }
                }
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        for (ca, cb) in a.data.chunks(256).zip(b.data.chunks(256)) {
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

/// Differing pixels red over a faded gray copy of `actual`. Sizes may
/// differ: the image covers both, area outside one of them counts as
/// differing.
pub fn diff_image(actual: &RgbaImage, expected: &RgbaImage, tolerance: u8) -> RgbaImage {
    let (w, h) = (actual.width.max(expected.width), actual.height.max(expected.height));
    let byte_len = w as usize * h as usize * 4;
    if actual.width == expected.width && actual.height == expected.height {
        #[cfg(target_arch = "aarch64")]
        {
            use std::arch::aarch64::*;
            let mut data: Vec<u8> = Vec::with_capacity(byte_len);
            let pixels = byte_len / 4;
            let blocks = pixels / 16;
            // SAFETY: `actual.data` and `expected.data` have `byte_len` bytes, and `data` has
            // capacity `byte_len`. Every byte in `0..byte_len` is initialized before `set_len`.
            unsafe {
                let mut pa = actual.data.as_ptr();
                let mut pb = expected.data.as_ptr();
                let mut dst = data.as_mut_ptr();
                let vtol = vdupq_n_u8(tolerance);
                let c2731 = vdupq_n_s16(2731);
                let c192 = vdupq_n_u8(192);
                let c255 = vdupq_n_u8(255);
                for _ in 0..blocks {
                    let a4 = vld4q_u8(pa);
                    let b4 = vld4q_u8(pb);
                    let dr = vabdq_u8(a4.0, b4.0);
                    let dg = vabdq_u8(a4.1, b4.1);
                    let db = vabdq_u8(a4.2, b4.2);
                    let da = vabdq_u8(a4.3, b4.3);
                    let maxd = vmaxq_u8(vmaxq_u8(dr, dg), vmaxq_u8(db, da));
                    let is_diff = vcgtq_u8(maxd, vtol);

                    // Exact `(r + g + b) / 12` for sums in `0..=765` via `sqdmulh(s, 2731) == (s * 2731) >> 15`.
                    let s_lo = vreinterpretq_s16_u16(vaddw_u8(
                        vaddl_u8(vget_low_u8(a4.0), vget_low_u8(a4.1)),
                        vget_low_u8(a4.2),
                    ));
                    let s_hi = vreinterpretq_s16_u16(vaddw_u8(
                        vaddl_u8(vget_high_u8(a4.0), vget_high_u8(a4.1)),
                        vget_high_u8(a4.2),
                    ));
                    let q_lo = vreinterpretq_u16_s16(vqdmulhq_s16(s_lo, c2731));
                    let q_hi = vreinterpretq_u16_s16(vqdmulhq_s16(s_hi, c2731));
                    let f = vaddq_u8(vcombine_u8(vmovn_u16(q_lo), vmovn_u16(q_hi)), c192);

                    let out_r = vorrq_u8(f, is_diff);
                    let out_g = vbicq_u8(f, is_diff);
                    vst4q_u8(dst, uint8x16x4_t(out_r, out_g, out_g, c255));
                    pa = pa.add(64);
                    pb = pb.add(64);
                    dst = dst.add(64);
                }
                let done = blocks * 64;
                for i in (done..byte_len).step_by(4) {
                    let sa = &actual.data[i..i + 4];
                    let sb = &expected.data[i..i + 4];
                    let px = if channel_diff(sa, sb) <= tolerance { fade_gray(sa) } else { [255, 0, 0, 255] };
                    std::ptr::copy_nonoverlapping(px.as_ptr(), data.as_mut_ptr().add(i), 4);
                }
                data.set_len(byte_len);
            }
            return RgbaImage { width: w, height: h, data };
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            let mut data = vec![0u8; byte_len];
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
            return RgbaImage { width: w, height: h, data };
        }
    }
    let mut data = vec![0u8; byte_len];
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
        let total = w * h + 2 * cw * ch;
        let mut one: Vec<u8> = Vec::with_capacity(total);
        {
            let spare = &mut one.spare_capacity_mut()[..total];
            let (ys, uv) = spare.split_at_mut(w * h);
            let (us, vs) = uv.split_at_mut(cw * ch);
            yuv420p_band(&img, w, h, 0, ys, us, vs);
        }
        unsafe { one.set_len(total); }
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

    #[test]
    fn yuv420p_and_rgb24_match_scalar_bit_exact() {
        let scalar_yuv = |img: &RgbaImage, width: u32, height: u32| -> Vec<u8> {
            let (w, h) = (width as usize, height as usize);
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            let (iw, ih) = ((img.width as usize).min(w), (img.height as usize).min(h));
            let stride = img.width as usize * 4;
            let mut out = vec![0u8; w * h + 2 * cw * ch];
            let (ys, uv) = out.split_at_mut(w * h);
            let (us, vs) = uv.split_at_mut(cw * ch);
            for y in 0..h {
                for x in 0..w {
                    ys[y * w + x] = if x < iw && y < ih {
                        let o = y * stride + x * 4;
                        luma(img.data[o].into(), img.data[o + 1].into(), img.data[o + 2].into())
                    } else {
                        PAD_Y
                    };
                }
            }
            let px = |x: usize, y: usize| -> [i32; 3] {
                let (x, y) = (x.min(w - 1), y.min(h - 1));
                if x < iw && y < ih {
                    let o = y * stride + x * 4;
                    [img.data[o].into(), img.data[o + 1].into(), img.data[o + 2].into()]
                } else {
                    [PAD_RGB; 3]
                }
            };
            for cy in 0..ch {
                for cx in 0..cw {
                    let [a, b, c, d] = [px(2 * cx, 2 * cy), px(2 * cx + 1, 2 * cy), px(2 * cx, 2 * cy + 1), px(2 * cx + 1, 2 * cy + 1)];
                    (us[cy * cw + cx], vs[cy * cw + cx]) =
                        chroma(a[0] + b[0] + c[0] + d[0], a[1] + b[1] + c[1] + d[1], a[2] + b[2] + c[2] + d[2]);
                }
            }
            out
        };
        for &(iw, ih, fw, fh) in &[(16, 2, 16, 2), (33, 19, 33, 19), (64, 48, 64, 48), (50, 30, 64, 40), (70, 50, 49, 33)] {
            let img = busy(iw, ih);
            assert_eq!(encode_yuv420p(&img, fw, fh), scalar_yuv(&img, fw, fh), "yuv {iw}x{ih}->{fw}x{fh}");
            let scalar_rgb: Vec<u8> = img.data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
            assert_eq!(encode_rgb24(&img), scalar_rgb, "rgb24 {iw}x{ih}");
        }
        // Extreme corner colors (0 and 255 in every channel combination) across 16+ pixels.
        let mut ext = Vec::new();
        for r in [0u8, 255] {
            for g in [0u8, 255] {
                for b in [0u8, 255] {
                    ext.extend_from_slice(&[r, g, b, 255, b, r, g, 0, g, b, r, 128, r, r, r, 255]);
                }
            }
        }
        let img = RgbaImage { width: 16, height: 2, data: ext };
        assert_eq!(encode_yuv420p(&img, 16, 2), scalar_yuv(&img, 16, 2), "yuv extremes");
        // Parallel encode_rgb24 path (> BAND_PIXELS) with odd pixel count.
        let large = busy(801, 653);
        let scalar_large: Vec<u8> = large.data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        assert_eq!(encode_rgb24(&large), scalar_large, "rgb24 parallel 801x653");
    }

    #[test]
    fn png_small_single_band_roundtrip_bit_exact() {
        for (w, h) in [(1, 1), (2, 1), (3, 3), (17, 13), (64, 17), (200, 100)] {
            let img = busy(w, h);
            let encoded = encode_png(&img);
            assert_eq!(decode_png(&encoded).expect("decode_png small"), img, "small {w}x{h}");
            let via_image = image::load_from_memory_with_format(&encoded, image::ImageFormat::Png)
                .expect("image crate small")
                .to_rgba8();
            assert_eq!(via_image.as_raw(), &img.data, "image crate small {w}x{h}");
        }
    }

    #[test]
    fn diff_image_and_compare_tol_match_scalar_bit_exact() {
        let scalar_diff = |actual: &RgbaImage, expected: &RgbaImage, tol: u8| -> Vec<u8> {
            let mut out = Vec::with_capacity(actual.data.len());
            for (pa, pb) in actual.data.chunks_exact(4).zip(expected.data.chunks_exact(4)) {
                if channel_diff(pa, pb) <= tol {
                    out.extend_from_slice(&fade_gray(pa));
                } else {
                    out.extend_from_slice(&[255, 0, 0, 255]);
                }
            }
            out
        };
        for &(w, h) in &[(1, 1), (17, 5), (64, 19)] {
            let a = busy(w, h);
            let mut b = a.clone();
            for (i, px) in b.data.chunks_exact_mut(4).enumerate() {
                if i % 5 == 0 {
                    px[i % 4] = px[i % 4].wrapping_add(3);
                } else if i % 7 == 0 {
                    px[(i + 1) % 4] = px[(i + 1) % 4].wrapping_add(12);
                }
            }
            for tol in [0u8, 3, 4, 12] {
                let got = diff_image(&a, &b, tol);
                assert_eq!(got.data, scalar_diff(&a, &b, tol), "diff_image {w}x{h} tol={tol}");
                let expected_diffs = a
                    .data
                    .chunks_exact(4)
                    .zip(b.data.chunks_exact(4))
                    .filter(|(pa, pb)| channel_diff(pa, pb) > tol)
                    .count() as u64;
                let res = compare(&a, &b, tol, None);
                assert_eq!(res.diff_pixels, expected_diffs, "compare {w}x{h} tol={tol}");
                assert_eq!(res.equal, expected_diffs == 0);
                if expected_diffs > 3 {
                    let stopped = compare(&a, &b, tol, Some(3));
                    assert!(!stopped.equal);
                    assert_eq!(stopped.diff_pixels, 4);
                }
            }
        }
        // Exhaustive check of `(r + g + b) / 12` across all 0..=765 sums.
        let mut ext = Vec::new();
        for s in 0u32..=765 {
            let r = s.min(255) as u8;
            let g = (s.saturating_sub(255)).min(255) as u8;
            let b = (s.saturating_sub(510)).min(255) as u8;
            ext.extend_from_slice(&[r, g, b, 255]);
        }
        let img = RgbaImage { width: 766, height: 1, data: ext };
        assert_eq!(diff_image(&img, &img, 0).data, scalar_diff(&img, &img, 0));
    }
}
