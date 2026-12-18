//! The render thread: one per CDP connection, created on first use. It owns
//! a [`Renderer`] (fonts, raster backend, sub-resource cache), so the
//! browser thread only builds a snapshot and goes on with its event loop.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::{
    compare, decode_png, diff_image, encode_jpeg, encode_png, encode_rgb24, encode_yuv420p, Area, Backend, DirtyTile,
    Fetcher, Painted, Renderer, RgbaImage, Snapshot, Timings,
};

/// A baseline, cached per name on the connection. The PNG is decoded on the
/// render thread the first time a render is compared with it (never on a
/// hash hit), then kept decoded.
pub type SharedBaselineImage = Arc<OnceLock<Result<RgbaImage, String>>>;

pub struct Baseline {
    /// xxh3 of the PNG bytes.
    pub digest: u64,
    png: Mutex<Option<Vec<u8>>>,
    image: SharedBaselineImage,
    /// Display-list hash of a render that matched it exactly (0: none yet).
    scene_hash: AtomicU64,
}

impl Baseline {
    pub fn from_png(png: Vec<u8>, scene_hash: Option<u64>) -> Baseline {
        let digest = crate::digest(&png);
        Self::from_png_with_shared(png, digest, scene_hash, Arc::new(OnceLock::new()))
    }

    pub fn from_png_with_shared(
        png: Vec<u8>,
        digest: u64,
        scene_hash: Option<u64>,
        image: SharedBaselineImage,
    ) -> Baseline {
        Baseline {
            digest,
            png: Mutex::new(Some(png)),
            image,
            scene_hash: AtomicU64::new(scene_hash.unwrap_or(0)),
        }
    }

    pub fn from_image(image: RgbaImage, scene_hash: Option<u64>) -> Baseline {
        Baseline {
            digest: 0,
            png: Mutex::new(None),
            image: Arc::new(OnceLock::from(Ok(image))),
            scene_hash: AtomicU64::new(scene_hash.unwrap_or(0)),
        }
    }

    /// The decoded image (decoding it on first use).
    pub fn image(&self) -> Result<&RgbaImage, String> {
        self.image
            .get_or_init(|| {
                let png = self.png.lock().ok().and_then(|mut p| p.take()).unwrap_or_default();
                decode_png(&png).map_err(|e| format!("baseline: {e}"))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    pub fn scene_hash(&self) -> Option<u64> {
        Some(self.scene_hash.load(Ordering::Acquire)).filter(|h| *h != 0)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MatchOptions {
    /// Largest per-channel difference a pixel may have and still match.
    pub tolerance: u8,
    /// Differing pixels allowed.
    pub max_diff_pixels: Option<u64>,
    /// Differing pixels allowed as a fraction of the image. With both set,
    /// the smaller limit applies (Playwright's comparators.js); with
    /// neither, no pixel may differ.
    pub max_diff_ratio: Option<f64>,
    pub backend: Backend,
}

impl MatchOptions {
    /// Playwright fails when `count > limit` with an unfloored ratio limit;
    /// for an integer count that is `count > floor(limit)`.
    pub fn allowed(&self, width: u32, height: u32) -> u64 {
        let by_ratio = self.max_diff_ratio.map(|r| (r.clamp(0.0, 1.0) * width as f64 * height as f64).floor() as u64);
        match (self.max_diff_pixels, by_ratio) {
            (Some(p), Some(r)) => p.min(r),
            (p, r) => p.or(r).unwrap_or(0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg(u8),
    /// Raw pixels at the render's size, nothing encoded (pyro's own formats).
    Raw(RawFormat),
    /// A raw video frame of exactly this size ([`crate::encode_yuv420p`]):
    /// the render at the top left, gray around it (screencasts).
    Yuv420p {
        width: u32,
        height: u32,
    },
}

/// [`ImageFormat::Raw`] pixel layouts, by ffmpeg's `-pix_fmt` names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawFormat {
    /// The render's straight RGBA as it is: no conversion at all.
    Rgba,
    /// RGB, 3 bytes a pixel.
    Rgb24,
    /// I420, BT.601 limited range ([`crate::encode_yuv420p`]).
    Yuv420p,
}

impl ImageFormat {
    /// Encodes a borrowed `image` without copying `image.data`.
    pub(crate) fn encode_ref(self, image: &RgbaImage) -> Result<Vec<u8>, String> {
        match self {
            ImageFormat::Png => Ok(encode_png(image)),
            ImageFormat::Jpeg(q) => encode_jpeg(image, q),
            ImageFormat::Raw(RawFormat::Rgba) => Ok(image.data.clone()),
            ImageFormat::Raw(RawFormat::Rgb24) => Ok(encode_rgb24(image)),
            ImageFormat::Raw(RawFormat::Yuv420p) => Ok(encode_yuv420p(image, image.width, image.height)),
            ImageFormat::Yuv420p { width, height } => Ok(encode_yuv420p(image, width, height)),
        }
    }

    /// Encodes `image`, returning the encoded bytes and (when the format did
    /// not consume `image.data` directly) the buffer so the renderer can reuse it.
    fn encode_recycle(self, image: RgbaImage) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
        match self {
            ImageFormat::Raw(RawFormat::Rgba) => Ok((image.data, None)),
            other => Ok((other.encode_ref(&image)?, Some(image.data))),
        }
    }
}

pub struct Captured {
    /// Empty when written to the capture's file.
    pub bytes: Vec<u8>,
    /// How many bytes the image is (returned or written).
    pub size: usize,
    pub width: u32,
    pub height: u32,
    pub scene_hash: u64,
    pub timings: Timings,
}

#[derive(Debug)]
pub struct MatchOutcome {
    pub pass: bool,
    /// Passed on the display-list hash: no raster, no compare.
    pub hash_hit: bool,
    /// No baseline was given: the render is returned as `actual`.
    pub recorded: bool,
    pub diff_pixels: u64,
    pub scene_hash: u64,
    pub width: u32,
    pub height: u32,
    pub timings: Timings,
    /// PNG of the render, when recorded or failed.
    pub actual: Option<Vec<u8>>,
    /// PNG of the difference, when failed.
    pub diff: Option<Vec<u8>>,
}

/// What [`Job::RasterLive`] hands its `done`: the viewport's framebuffer
/// (straight RGBA8, `width * 4` a row), borrowed from the render thread.
pub struct LiveFrame<'a> {
    pub pixels: &'a [u8],
    pub width: u32,
    pub height: u32,
    /// The framebuffer's hash before this frame, when this frame was a dirty
    /// tile over it: a reader that holds that frame needs `damage` only.
    pub base_hash: Option<u64>,
    pub scene_hash: u64,
    /// `(x, y, width, height)` in device pixels; the whole frame when
    /// `base_hash` is `None`. Empty: the pixels are `base_hash`'s.
    pub damage: (u32, u32, u32, u32),
    pub timings: Timings,
}

pub enum Job {
    Capture {
        snapshot: Snapshot,
        area: Area,
        format: ImageFormat,
        backend: Backend,
        fetcher: Arc<dyn Fetcher>,
        /// Appends the image to this file (or FIFO) instead of returning it.
        out: Option<PathBuf>,
        done: Box<dyn FnOnce(Result<Captured, String>) + Send>,
    },
    Match {
        snapshot: Snapshot,
        area: Area,
        baseline: Option<Arc<Baseline>>,
        opts: MatchOptions,
        fetcher: Arc<dyn Fetcher>,
        done: Box<dyn FnOnce(Result<MatchOutcome, String>) + Send>,
    },
    /// A screencast frame: a [`Job::Capture`] on the CPU, unless the display
    /// list hashes as `unless` (the previous frame's), when nothing is
    /// rasterized and `done` gets `None`.
    Frame {
        snapshot: Snapshot,
        area: Area,
        format: ImageFormat,
        unless: Option<u64>,
        fetcher: Arc<dyn Fetcher>,
        done: Box<dyn FnOnce(Result<Option<Captured>, String>) + Send>,
    },
    /// `Page.printToPDF`.
    Pdf {
        snapshot: Snapshot,
        opts: crate::PdfOptions,
        fetcher: Arc<dyn Fetcher>,
        done: Box<dyn FnOnce(Result<crate::PdfOutput, String>) + Send>,
    },
    /// Writes pages painted elsewhere ([`crate::Renderer::paint_pdf_page`]).
    PdfWrite { paint: Box<crate::PdfPaint>, done: Box<dyn FnOnce(Result<crate::PdfOutput, String>) + Send> },
    /// Rasterizes and encodes a scene already painted on the browser thread's single document.
    RasterCapture {
        painted: Painted,
        /// When `Some(page)` on CPU backend, caches the rasterized framebuffer in
        /// `RenderWorker`'s `live_fb` for subsequent [`Job::RasterDirtyTile`] updates.
        cache_fb_page: Option<u64>,
        format: ImageFormat,
        backend: Backend,
        out: Option<PathBuf>,
        done: Box<dyn FnOnce(Result<Captured, String>) + Send>,
    },
    /// Rasterizes a partial dirty-rect tile into `RenderWorker`'s cached viewport framebuffer
    /// and encodes the full image (zero `BaseDocument` on `RenderWorker`).
    RasterDirtyTile {
        tile: DirtyTile,
        format: ImageFormat,
        out: Option<PathBuf>,
        done: Box<dyn FnOnce(Result<Captured, String>) + Send>,
    },
    /// A live viewport frame for a reader of pixels (the shared-memory
    /// screencast): a [`Job::RasterCapture`] or [`Job::RasterDirtyTile`] that
    /// hands `done` the cached framebuffer itself, nothing encoded or copied.
    RasterLive {
        paint: crate::LiveCapturePaint,
        done: Box<dyn for<'a> FnOnce(Result<LiveFrame<'a>, String>) + Send>,
    },
    /// Rasterizes and encodes a screencast frame already painted on the browser thread.
    RasterFrame {
        painted: Painted,
        format: ImageFormat,
        unless: Option<u64>,
        done: Box<dyn FnOnce(Result<Option<Captured>, String>) + Send>,
    },
    /// Rasterizes and compares a screenshot assertion already painted on the browser thread.
    RasterMatch {
        painted: Painted,
        cache_fb_page: Option<u64>,
        baseline: Option<Arc<Baseline>>,
        opts: MatchOptions,
        done: Box<dyn FnOnce(Result<MatchOutcome, String>) + Send>,
    },
    /// Compares a cached viewport framebuffer on `RenderWorker` directly against `baseline`
    /// without re-painting on the browser thread or re-rasterizing.
    RasterMatchCached {
        scene_hash: u64,
        width: u32,
        height: u32,
        baseline: Option<Arc<Baseline>>,
        opts: MatchOptions,
        done: Box<dyn FnOnce(Result<MatchOutcome, String>) + Send>,
    },
    /// Drops a page's persistent document ([`crate::Live`]).
    Forget { page: u64 },
}

/// The render thread has exited.
#[derive(Debug)]
pub struct WorkerGone;

/// Handle to the render thread; dropping it ends the thread after the
/// queued jobs.
pub struct RenderWorker {
    tx: Sender<Job>,
    live_fb_key: Arc<Mutex<Option<(u64, u32, u32)>>>,
}

/// Run on the render thread a second after its last job ([`set_idle_release`]).
static IDLE_RELEASE: OnceLock<fn()> = OnceLock::new();

/// How long the render thread waits without a job before it runs the
/// [`set_idle_release`] hook.
const IDLE_RELEASE_AFTER: Duration = Duration::from_secs(1);

/// Registers what the render thread runs once a second has passed since its
/// last job: an allocator with per-thread heaps (the executable's) returns
/// the pages of what the render freed and of the images the browser thread
/// freed since, which only the thread that allocated them can (a closed SPA
/// after one screenshot: about 2 MB).
pub fn set_idle_release(release: fn()) {
    let _ = IDLE_RELEASE.set(release);
}

/// The render thread's stack: a main thread's, as the browser threads have.
const RENDER_STACK_BYTES: usize = 8 * 1024 * 1024;

impl RenderWorker {
    pub fn spawn() -> std::io::Result<RenderWorker> {
        let (tx, rx) = channel::<Job>();
        let live_fb_key = Arc::new(Mutex::new(None));
        let worker_fb_key = live_fb_key.clone();
        // The browser thread's stack (pyro-cdp `BROWSER_STACK_BYTES`): the render lays the page out
        // again, once per tree level as there, and paints it recursively. Those recursions grow the
        // stack on demand (blitz-dom `util::ensure_stack`), so no depth overflows it; 8 MB keeps
        // pages up to about 3,000 levels on the thread's own stack, without mapping segments.
        std::thread::Builder::new().name("pyro-render".into()).stack_size(RENDER_STACK_BYTES).spawn(move || {
            let mut renderer: Option<Renderer> = None;
            // A job ran since the idle hook did.
            let mut due = false;
            loop {
                let job = if due {
                    match rx.recv_timeout(IDLE_RELEASE_AFTER) {
                        Ok(job) => job,
                        Err(RecvTimeoutError::Timeout) => {
                            *worker_fb_key.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            if let Ok(job) = rx.try_recv() {
                                let r = renderer.get_or_insert_with(Renderer::new);
                                run(r, job);
                                *worker_fb_key.lock().unwrap_or_else(|e| e.into_inner()) = r.live_fb_key();
                                due = true;
                                continue;
                            }
                            if let Some(r) = renderer.as_mut() {
                                r.trim_idle_caches();
                            }
                            if let Some(release) = IDLE_RELEASE.get() {
                                release();
                            }
                            due = false;
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match rx.recv() {
                        Ok(job) => job,
                        Err(_) => break,
                    }
                };
                let r = renderer.get_or_insert_with(Renderer::new);
                run(r, job);
                *worker_fb_key.lock().unwrap_or_else(|e| e.into_inner()) = r.live_fb_key();
                due = true;
            }
        })?;
        Ok(RenderWorker { tx, live_fb_key })
    }

    /// Queues a job; `Err` when the thread is gone.
    pub fn submit(&self, job: Job) -> Result<(), WorkerGone> {
        if matches!(
            job,
            Job::Forget { .. }
                | Job::Capture { .. }
                | Job::RasterCapture { .. }
                | Job::RasterDirtyTile { .. }
                | Job::RasterLive { .. }
                | Job::Match { .. }
        ) {
            *self.live_fb_key.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        self.tx.send(job).map_err(|_| WorkerGone)
    }

    /// Submits [`Job::RasterMatchCached`] only if `RenderWorker`'s `live_fb` is
    /// guaranteed to hold `(scene_hash, width, height)` when the job runs.
    pub fn try_submit_cached_match(
        &self,
        scene_hash: u64,
        width: u32,
        height: u32,
        baseline: Option<Arc<Baseline>>,
        opts: MatchOptions,
        done: Box<dyn FnOnce(Result<MatchOutcome, String>) + Send>,
    ) -> Result<bool, WorkerGone> {
        let guard = self.live_fb_key.lock().unwrap_or_else(|e| e.into_inner());
        if *guard == Some((scene_hash, width, height)) {
            self.tx
                .send(Job::RasterMatchCached { scene_hash, width, height, baseline, opts, done })
                .map_err(|_| WorkerGone)?;
            return Ok(true);
        }
        Ok(false)
    }
}

fn run(r: &mut Renderer, job: Job) {
    match job {
        Job::Capture { snapshot, area, format, backend, fetcher, out, done } => {
            let out = guarded(r, &snapshot, |r| capture(r, &snapshot, area, format, backend, &fetcher, out.as_deref()));
            done(out);
        }
        Job::Match { snapshot, area, baseline, opts, fetcher, done } => {
            let out =
                guarded(r, &snapshot, |r| match_baseline(r, &snapshot, area, baseline.as_deref(), opts, &fetcher));
            done(out);
        }
        Job::Frame { snapshot, area, format, unless, fetcher, done } => {
            let out = guarded(r, &snapshot, |r| frame(r, &snapshot, area, format, unless, &fetcher));
            done(out);
        }
        Job::Pdf { snapshot, opts, fetcher, done } => {
            let out = guarded(r, &snapshot, |r| r.print_pdf(&snapshot, &fetcher, &opts).map_err(|e| e.to_string()));
            done(out);
        }
        Job::PdfWrite { paint, done } => {
            let out = catch_unwind(AssertUnwindSafe(|| r.write_pdf(*paint).map_err(|e| e.to_string())))
                .unwrap_or_else(|_| Err("the PDF writer panicked".into()));
            done(out);
        }
        Job::RasterCapture { painted, cache_fb_page, format, backend, out, done } => {
            let res = catch_unwind(AssertUnwindSafe(|| {
                raster_capture(r, painted, cache_fb_page, format, backend, out.as_deref())
            }))
            .unwrap_or_else(|_| Err("the rasterizer panicked".into()));
            done(res);
        }
        Job::RasterDirtyTile { tile, format, out, done } => {
            let res = catch_unwind(AssertUnwindSafe(|| raster_dirty_tile(r, tile, format, out.as_deref())))
                .unwrap_or_else(|_| Err("the rasterizer panicked".into()));
            done(res);
        }
        Job::RasterLive { paint, done } => {
            let res = catch_unwind(AssertUnwindSafe(|| r.raster_live(paint)))
                .unwrap_or_else(|_| Err("the rasterizer panicked".into()));
            match res {
                Ok((base_hash, scene_hash, damage, timings)) => {
                    let Some((pixels, width, height)) = r.live_fb_pixels() else {
                        return done(Err("live framebuffer cache miss".into()));
                    };
                    done(Ok(LiveFrame { pixels, width, height, base_hash, scene_hash, damage, timings }));
                }
                Err(e) => done(Err(e)),
            }
        }
        Job::RasterFrame { painted, format, unless, done } => {
            let res = catch_unwind(AssertUnwindSafe(|| raster_frame(r, painted, format, unless)))
                .unwrap_or_else(|_| Err("the rasterizer panicked".into()));
            done(res);
        }
        Job::RasterMatch { painted, cache_fb_page, baseline, opts, done } => {
            let res = catch_unwind(AssertUnwindSafe(|| {
                raster_match_baseline(r, painted, cache_fb_page, baseline.as_deref(), opts)
            }))
            .unwrap_or_else(|_| Err("the rasterizer panicked".into()));
            done(res);
        }
        Job::RasterMatchCached { scene_hash, width, height, baseline, opts, done } => {
            let res = catch_unwind(AssertUnwindSafe(|| {
                raster_match_cached(r, scene_hash, width, height, baseline.as_deref(), opts)
            }))
            .unwrap_or_else(|_| Err("the rasterizer panicked".into()));
            done(res);
        }
        Job::Forget { page } => r.forget(page),
    }
}

/// Runs a render; a panic becomes an error, and drops the page's persistent
/// document (it may be half updated).
fn guarded<T>(
    r: &mut Renderer,
    snap: &Snapshot,
    f: impl FnOnce(&mut Renderer) -> Result<T, String>,
) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(|| f(&mut *r))).unwrap_or_else(|panic| {
        if let Some(live) = &snap.live {
            r.forget(live.page);
        }
        let what = panic
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        Err(format!("renderer panicked: {what}"))
    })
}

/// A render, encoded as `format`; appended to the file `out` instead of
/// returned when given. [`Timings::cpu`]: the process's CPU time meanwhile.
pub fn capture(
    r: &mut Renderer,
    snap: &Snapshot,
    area: Area,
    format: ImageFormat,
    backend: Backend,
    fetcher: &Arc<dyn Fetcher>,
    out: Option<&Path>,
) -> Result<Captured, String> {
    let cpu = process_cpu();
    let (image, scene_hash, mut timings) = r.render(snap, area, backend, fetcher).map_err(|e| e.to_string())?;
    let (width, height) = (image.width, image.height);
    let t = Instant::now();
    let (mut bytes, recycled) = format.encode_recycle(image)?;
    if let Some(buf) = recycled {
        r.recycle_rgba(buf);
    }
    timings.encode = t.elapsed();
    let size = bytes.len();
    if let Some(path) = out {
        let t = Instant::now();
        append(path, &bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        timings.write = t.elapsed();
        bytes = Vec::new();
    }
    timings.cpu = process_cpu().saturating_sub(cpu);
    Ok(Captured { bytes, size, width, height, scene_hash, timings })
}

/// User and system CPU time of this process so far.
#[cfg(unix)]
pub fn process_cpu() -> Duration {
    // SAFETY: getrusage fills the struct it is given.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };
    let time = |t: libc::timeval| Duration::new(t.tv_sec as u64, t.tv_usec as u32 * 1000);
    time(usage.ru_utime) + time(usage.ru_stime)
}

#[cfg(windows)]
pub fn process_cpu() -> Duration {
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn GetProcessTimes(
            process: *mut std::ffi::c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }
    let (mut c, mut e, mut k, mut u) = (FileTime::default(), FileTime::default(), FileTime::default(), FileTime::default());
    // SAFETY: valid out-pointers for the current process pseudo-handle.
    if unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) } == 0 {
        return Duration::ZERO;
    }
    let to_100ns = |ft: FileTime| ((u64::from(ft.high)) << 32) | u64::from(ft.low);
    let total_100ns = to_100ns(k).saturating_add(to_100ns(u));
    Duration::from_nanos(total_100ns.saturating_mul(100))
}

#[cfg(not(any(unix, windows)))]
pub fn process_cpu() -> Duration {
    Duration::ZERO
}

/// Longest a write to a capture's file may make no progress (a FIFO whose
/// reader stopped reading) before the capture fails.
#[cfg(unix)]
const WRITE_STALL: Duration = Duration::from_secs(30);

/// Appends `bytes` to `path`, created if missing. A FIFO must have a reader
/// (else this fails at once, rather than wait for one); while it does not
/// read, the write waits up to [`WRITE_STALL`].
#[cfg(unix)]
fn append(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new().append(true).create(true).custom_flags(libc::O_NONBLOCK).open(path)?;
    let fd = file.as_raw_fd();
    let mut rest = bytes;
    while !rest.is_empty() {
        match file.write(rest) {
            Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
            Ok(n) => rest = &rest[n..],
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                let mut poll = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
                // SAFETY: one valid pollfd.
                let ready = unsafe { libc::poll(&mut poll, 1, WRITE_STALL.as_millis() as libc::c_int) };
                if ready == 0 {
                    return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "the reader took nothing for 30 s"));
                }
                if ready < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn append(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().append(true).create(true).open(path)?;
    file.write_all(bytes)
}

/// [`capture`] on the CPU, or `None` without raster or encoding when the
/// display list hashes as `unless` (the same pixels: see `hash.rs`).
pub fn frame(
    r: &mut Renderer,
    snap: &Snapshot,
    area: Area,
    format: ImageFormat,
    unless: Option<u64>,
    fetcher: &Arc<dyn Fetcher>,
) -> Result<Option<Captured>, String> {
    let painted = r.paint(snap, area, fetcher).map_err(|e| e.to_string())?;
    let scene_hash = painted.hash;
    if unless == Some(scene_hash) {
        return Ok(None);
    }
    let (image, mut timings) = r.raster(painted, Backend::Cpu);
    let (width, height) = (image.width, image.height);
    let t = Instant::now();
    let (bytes, recycled) = format.encode_recycle(image)?;
    if let Some(buf) = recycled {
        r.recycle_rgba(buf);
    }
    timings.encode = t.elapsed();
    Ok(Some(Captured { size: bytes.len(), bytes, width, height, scene_hash, timings }))
}

pub fn raster_capture(
    r: &mut Renderer,
    painted: Painted,
    cache_fb_page: Option<u64>,
    format: ImageFormat,
    backend: Backend,
    out: Option<&Path>,
) -> Result<Captured, String> {
    let cpu = process_cpu();
    if let Some(res) = r.try_raster_and_encode_fused(&painted, format, backend, cache_fb_page) {
        let (mut bytes, scene_hash, width, height, mut timings) = res?;
        let size = bytes.len();
        if let Some(path) = out {
            let t = Instant::now();
            append(path, &bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            timings.write = t.elapsed();
            bytes = Vec::new();
        }
        timings.cpu = process_cpu().saturating_sub(cpu);
        return Ok(Captured { bytes, size, width, height, scene_hash, timings });
    }
    let (image, scene_hash, mut timings) = r.raster_live_capture(painted, backend, cache_fb_page);
    let (width, height) = (image.width, image.height);
    let t = Instant::now();
    let (mut bytes, recycled) = format.encode_recycle(image)?;
    if let Some(buf) = recycled {
        r.recycle_rgba(buf);
    }
    timings.encode = t.elapsed();
    let size = bytes.len();
    if let Some(path) = out {
        let t = Instant::now();
        append(path, &bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        timings.write = t.elapsed();
        bytes = Vec::new();
    } else if let Some(page) = cache_fb_page.filter(|_| backend == Backend::Cpu) {
        r.cache_live_fb_encoded(page, width, height, format, &bytes);
    }
    timings.cpu = process_cpu().saturating_sub(cpu);
    Ok(Captured { bytes, size, width, height, scene_hash, timings })
}

pub fn raster_dirty_tile(
    r: &mut Renderer,
    tile: DirtyTile,
    format: ImageFormat,
    out: Option<&Path>,
) -> Result<Captured, String> {
    let cpu = process_cpu();
    if tile.scroll_delta == (0, 0) && (tile.rect.2 == 0 || tile.rect.3 == 0) {
        if let Some((mut bytes, scene_hash)) =
            r.take_cached_live_fb_encoded(tile.page, tile.full_width, tile.full_height, format)
        {
            let mut timings = tile.timings;
            let size = bytes.len();
            if let Some(path) = out {
                let t = Instant::now();
                append(path, &bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
                timings.write = t.elapsed();
                bytes = Vec::new();
            }
            timings.cpu = process_cpu().saturating_sub(cpu);
            return Ok(Captured {
                bytes,
                size,
                width: tile.full_width,
                height: tile.full_height,
                scene_hash,
                timings,
            });
        }
    }
    let page = tile.page;
    let (width, height) = (tile.full_width, tile.full_height);
    let (mut bytes, scene_hash, mut timings) = if matches!(format, ImageFormat::Raw(RawFormat::Rgba)) {
        let (image, scene_hash, mut timings) = r.raster_dirty_tile(tile).map_err(|e| e.to_string())?;
        let t = Instant::now();
        let (bytes, recycled) = format.encode_recycle(image)?;
        if let Some(buf) = recycled {
            r.recycle_rgba(buf);
        }
        timings.encode = t.elapsed();
        (bytes, scene_hash, timings)
    } else {
        r.raster_dirty_tile_encoded(tile, format)?
    };
    let size = bytes.len();
    if let Some(path) = out {
        let t = Instant::now();
        append(path, &bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        timings.write = t.elapsed();
        bytes = Vec::new();
    } else {
        r.cache_live_fb_encoded(page, width, height, format, &bytes);
    }
    timings.cpu = process_cpu().saturating_sub(cpu);
    Ok(Captured { bytes, size, width, height, scene_hash, timings })
}

pub fn raster_frame(
    r: &mut Renderer,
    painted: Painted,
    format: ImageFormat,
    unless: Option<u64>,
) -> Result<Option<Captured>, String> {
    let scene_hash = painted.hash;
    if unless == Some(scene_hash) {
        return Ok(None);
    }
    if let Some(bytes) = r.try_take_live_fb_encoded_by_hash(scene_hash, painted.width, painted.height, format) {
        return Ok(Some(Captured {
            size: bytes.len(),
            bytes,
            width: painted.width,
            height: painted.height,
            scene_hash,
            timings: painted.timings,
        }));
    }
    let (image, mut timings) = if let Some(hit) = r.try_reuse_live_fb(&painted) {
        hit
    } else {
        r.raster(painted, Backend::Cpu)
    };
    let (width, height) = (image.width, image.height);
    let t = Instant::now();
    let (bytes, recycled) = format.encode_recycle(image)?;
    if let Some(buf) = recycled {
        r.recycle_rgba(buf);
    }
    timings.encode = t.elapsed();
    Ok(Some(Captured { size: bytes.len(), bytes, width, height, scene_hash, timings }))
}

fn compare_image_with_baseline(
    image: &RgbaImage,
    scene_hash: u64,
    mut timings: Timings,
    baseline: Option<&Baseline>,
    opts: MatchOptions,
) -> Result<MatchOutcome, String> {
    let (width, height) = (image.width, image.height);
    let outcome = |pass, hash_hit, diff_pixels, timings| MatchOutcome {
        pass,
        hash_hit,
        recorded: false,
        diff_pixels,
        scene_hash,
        width,
        height,
        timings,
        actual: None,
        diff: None,
    };
    let Some(b) = baseline else {
        let t = Instant::now();
        let actual = encode_png(image);
        timings.encode = t.elapsed();
        let mut o = outcome(true, false, 0, timings);
        o.recorded = true;
        o.actual = Some(actual);
        return Ok(o);
    };
    let t = Instant::now();
    let expected = b.image()?;
    timings.decode = t.elapsed();
    let t = Instant::now();
    let allowed = opts.allowed(width, height);
    let cmp = compare(image, expected, opts.tolerance, Some(allowed));
    timings.compare = t.elapsed();
    let pass = cmp.diff_pixels <= allowed;
    if cmp.equal && opts.backend == Backend::Cpu {
        b.scene_hash.store(scene_hash, Ordering::Release);
    }
    if pass {
        return Ok(outcome(true, false, cmp.diff_pixels, timings));
    }
    let t = Instant::now();
    let full = compare(image, expected, opts.tolerance, None);
    let diff = diff_image(image, expected, opts.tolerance);
    timings.compare += t.elapsed();
    let t = Instant::now();
    let mut o = outcome(false, false, full.diff_pixels, timings);
    o.actual = Some(encode_png(image));
    o.diff = Some(encode_png(&diff));
    o.timings.encode = t.elapsed();
    Ok(o)
}

pub fn raster_match_cached(
    r: &mut Renderer,
    scene_hash: u64,
    width: u32,
    height: u32,
    baseline: Option<&Baseline>,
    opts: MatchOptions,
) -> Result<MatchOutcome, String> {
    if let Some(b) = baseline {
        if opts.backend == Backend::Cpu && b.scene_hash() == Some(scene_hash) {
            return Ok(MatchOutcome {
                pass: true,
                hash_hit: true,
                recorded: false,
                diff_pixels: 0,
                scene_hash,
                width,
                height,
                timings: Timings::default(),
                actual: None,
                diff: None,
            });
        }
    }
    r.with_live_fb_by_hash(scene_hash, width, height, |image| {
        compare_image_with_baseline(image, scene_hash, Timings::default(), baseline, opts)
    })
    .ok_or_else(|| "live framebuffer cache miss".to_string())?
}

pub fn raster_match_baseline(
    r: &mut Renderer,
    painted: Painted,
    cache_fb_page: Option<u64>,
    baseline: Option<&Baseline>,
    opts: MatchOptions,
) -> Result<MatchOutcome, String> {
    let (scene_hash, width, height) = (painted.hash, painted.width, painted.height);
    if let Some(b) = baseline {
        if opts.backend == Backend::Cpu && b.scene_hash() == Some(scene_hash) {
            return Ok(MatchOutcome {
                pass: true,
                hash_hit: true,
                recorded: false,
                diff_pixels: 0,
                scene_hash,
                width,
                height,
                timings: painted.timings,
                actual: None,
                diff: None,
            });
        }
    }
    let (image, timings) = if opts.backend == Backend::Cpu {
        if let Some(hit) = r.try_reuse_live_fb(&painted) {
            hit
        } else {
            let (image, timings) = r.raster(painted, opts.backend);
            if let Some(page) = cache_fb_page {
                r.cache_live_fb_from_image(page, scene_hash, &image);
            }
            (image, timings)
        }
    } else {
        r.raster(painted, opts.backend)
    };
    let res = compare_image_with_baseline(&image, scene_hash, timings, baseline, opts);
    r.recycle_rgba(image.data);
    res
}

pub fn match_baseline(
    r: &mut Renderer,
    snap: &Snapshot,
    area: Area,
    baseline: Option<&Baseline>,
    opts: MatchOptions,
    fetcher: &Arc<dyn Fetcher>,
) -> Result<MatchOutcome, String> {
    let painted = r.paint(snap, area, fetcher).map_err(|e| e.to_string())?;
    let (scene_hash, width, height) = (painted.hash, painted.width, painted.height);
    let outcome = |pass, hash_hit, diff_pixels, timings| MatchOutcome {
        pass,
        hash_hit,
        recorded: false,
        diff_pixels,
        scene_hash,
        width,
        height,
        timings,
        actual: None,
        diff: None,
    };
    if let Some(b) = baseline {
        // The hash stands for the pixels of the CPU backend only.
        if opts.backend == Backend::Cpu && b.scene_hash() == Some(scene_hash) {
            return Ok(outcome(true, true, 0, painted.timings));
        }
    }
    let (image, mut timings) = if opts.backend == Backend::Cpu {
        if let Some(hit) = r.try_reuse_live_fb(&painted) {
            hit
        } else {
            r.raster(painted, opts.backend)
        }
    } else {
        r.raster(painted, opts.backend)
    };
    let Some(b) = baseline else {
        let t = Instant::now();
        let actual = encode_png(&image);
        timings.encode = t.elapsed();
        r.recycle_rgba(image.data);
        let mut o = outcome(true, false, 0, timings);
        o.recorded = true;
        o.actual = Some(actual);
        return Ok(o);
    };
    let t = Instant::now();
    let expected = b.image()?;
    timings.decode = t.elapsed();
    let t = Instant::now();
    let allowed = opts.allowed(width, height);
    let cmp = compare(&image, expected, opts.tolerance, Some(allowed));
    timings.compare = t.elapsed();
    let pass = cmp.diff_pixels <= allowed;
    if cmp.equal && opts.backend == Backend::Cpu {
        b.scene_hash.store(scene_hash, Ordering::Release);
    }
    if pass {
        r.recycle_rgba(image.data);
        return Ok(outcome(true, false, cmp.diff_pixels, timings));
    }
    // Failed: count every differing pixel for the report, then the images.
    let t = Instant::now();
    let full = compare(&image, expected, opts.tolerance, None);
    let diff = diff_image(&image, expected, opts.tolerance);
    timings.compare += t.elapsed();
    let t = Instant::now();
    let mut o = outcome(false, false, full.diff_pixels, timings);
    o.actual = Some(encode_png(&image));
    o.diff = Some(encode_png(&diff));
    o.timings.encode = t.elapsed();
    r.recycle_rgba(image.data);
    Ok(o)
}
