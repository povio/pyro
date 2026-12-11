//! Screencasts: CDP `Page.startScreencast`, `Page.screencastFrameAck` and
//! `Page.stopScreencast`, which Playwright records its videos with (and
//! Puppeteer's `page.screencast()`).
//!
//! A session's screencast sends a `Page.screencastFrame` when it starts and
//! then whenever what the page shows changes, as Chromium sends one per
//! compositor frame with damage. A change is noticed between loop tasks
//! ([`Screencasts::due`], as the driver's waiters notice DOM changes) from
//! what a render snapshot is made of ([`Look`]): the render stamp (DOM and
//! sheets), the viewport, the scroll positions, the hovered and focused
//! elements, the canvas and video bitmaps and the animated values (their
//! state, and the clock while a CSS animation, transition or Web Animation
//! moves: a frame per interval then). While those stay the same nothing is
//! rendered. A frame is rendered as a screenshot is (the page's
//! persistent document on the connection's render thread, `screenshot.rs`),
//! scaled into `maxWidth` x `maxHeight` in the display list rather than
//! after raster, and is dropped before raster when its display list hashes
//! as the last frame's (a change that shows nothing).
//!
//! Frames are capped: one starts at most every [`FRAME_INTERVAL`] (25 per
//! second; `everyNthFrame` divides that further) and one at a time, after the
//! client acked the last one sent (Chromium lets a few go unacked). A change
//! made while a frame renders or waits for its ack gets a frame of its own
//! once that one is acked, so the page's last state always has a frame.
//! Pages without a screencast pay nothing.
//!
//! Pyro's own format `yuv420p` (wright's `recordVideo`) skips image encoding:
//! frames of exactly `maxWidth` x `maxHeight` go as raw video to a Unix socket
//! the client listens on ([`RawSink`]), written on a thread of their own, and
//! the client acks each with a byte on the socket. No `Page.screencastFrame`
//! events.
//!
//! Pyro's own format `rgba` with `shm` (Pyro Studio's frames of forked
//! pages) skips the transport as well: the client makes a file and maps it,
//! and so does the process that serves the connection, a fork included
//! ([`ShmTarget`]). Each frame is the whole viewport at device pixels,
//! straight RGBA8, written after a fixed header ([`SHM_MAGIC`]) on the render
//! thread, from its framebuffer: only the damaged rows of a dirty-tile frame
//! are copied when the file holds the frame before. A small
//! `Pyro.screencastFrame` event then names the frame and its damage, and the
//! next is not written before `Page.screencastFrameAck`, so the client never
//! reads half a frame. `minInterval` (ms) sets the cap for this output.

#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pyro_browser::{Browser, PageId};
use pyro_render::worker::{Captured, ImageFormat};
use serde::Deserialize;
use serde_json::{json, Value};

use super::EngineHost;
use crate::msg::{CdpError, CdpResult};
use crate::network_protocol::base64_encode;
use crate::target::{PageCommand, PageKey};

/// Leads each frame on a [`RawSink`] socket: format and version (`yuv420p`,
/// BT.601 limited range), then width and height (u32), then the timestamp
/// (f64, seconds since the epoch, as `Page.screencastFrame`'s), little-endian.
/// The frame follows; the reader acks it with one byte.
#[cfg(unix)]
const RAW_MAGIC: &[u8; 4] = b"PYF1";

/// The raw socket's send buffer. macOS gives a Unix socket 8 KB: a 3840x2160
/// frame (12 MB) then took 1,500 reads, and Bun read 280 MB/s; with 4 MB
/// Bun reads it in 25 (3.6 GB/s).
#[cfg(unix)]
const RAW_SEND_BUFFER: libc::c_int = 4 << 20;

/// A raw screencast's output: a Unix socket the client listens on, written
/// on a thread of its own so that a slow reader holds neither the browser
/// nor the render thread. A frame counts as acked (`done`) when the reader
/// acks it, so frames come no faster than the client takes them. Dropped:
/// the socket is shut down, which also ends a write or a wait for an ack
/// (a frame cut short is the reader's to drop).
#[cfg(unix)]
pub(super) struct RawSink {
    frames: Option<Sender<(f64, Vec<u8>)>>,
    socket: UnixStream,
}

#[cfg(unix)]
impl RawSink {
    fn connect(
        path: &str,
        size: (u32, u32),
        done: impl Fn(Result<(), String>) + Send + 'static,
    ) -> std::io::Result<RawSink> {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        let socket = UnixStream::connect(path)?;
        // SAFETY: a valid socket descriptor and an int option of the right size.
        unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                (&RAW_SEND_BUFFER as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
        let mut out = socket.try_clone()?;
        let (frames, rx) = channel::<(f64, Vec<u8>)>();
        std::thread::Builder::new().name("pyro-screencast".into()).spawn(move || {
            for (timestamp, frame) in rx {
                let mut head = [0u8; 20];
                head[..4].copy_from_slice(RAW_MAGIC);
                head[4..8].copy_from_slice(&size.0.to_le_bytes());
                head[8..12].copy_from_slice(&size.1.to_le_bytes());
                head[12..].copy_from_slice(&timestamp.to_le_bytes());
                let mut ack = [0u8; 1];
                let written =
                    out.write_all(&head).and_then(|()| out.write_all(&frame)).and_then(|()| out.read_exact(&mut ack));
                let failed = written.is_err();
                done(written.map_err(|e| e.to_string()));
                if failed {
                    break;
                }
            }
        })?;
        Ok(RawSink { frames: Some(frames), socket })
    }

    fn send(&self, timestamp: f64, frame: Vec<u8>) {
        if let Some(frames) = &self.frames {
            let _ = frames.send((timestamp, frame));
        }
    }
}

#[cfg(unix)]
impl Drop for RawSink {
    fn drop(&mut self) {
        self.frames = None;
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
    }
}

#[cfg(not(unix))]
pub(super) struct RawSink;

#[cfg(not(unix))]
impl RawSink {
    fn connect(
        _path: &str,
        _size: (u32, u32),
        _done: impl Fn(Result<(), String>) + Send + 'static,
    ) -> std::io::Result<RawSink> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "raw Unix-socket screencast is not supported on Windows",
        ))
    }

    fn send(&self, _timestamp: f64, _frame: Vec<u8>) {}
}

/// Leads a shared-memory screencast's file ([`ShmTarget`]). Little-endian,
/// [`SHM_HEADER`] bytes: magic, version (u32, 1), seq (u64, from 1; 0: no
/// frame yet), width, height, stride (u32, bytes a row), flags (u32, bit 0:
/// the whole frame was written), damage x, y, width, height (u32, device
/// px), the pixels' offset (u32), zeros. Straight RGBA8 pixels follow.
const SHM_MAGIC: &[u8; 4] = b"PYSF";
const SHM_VERSION: u32 = 1;
const SHM_HEADER: usize = 64;

/// A file mapped shared and writable, whole.
struct ShmMap {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: the mapping is this struct's alone and lives until it drops; it is
// used behind `ShmTarget`'s mutex.
unsafe impl Send for ShmMap {}

impl ShmMap {
    #[cfg(unix)]
    fn open(path: &str) -> std::io::Result<ShmMap> {
        use std::os::fd::AsRawFd;
        let file = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
        let len = usize::try_from(file.metadata()?.len()).unwrap_or(usize::MAX);
        if len < SHM_HEADER {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("the file is {len} bytes: size it for the header ({SHM_HEADER}) and width * height * 4"),
            ));
        }
        // SAFETY: a valid descriptor and its length; the mapping outlives the descriptor.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        Ok(ShmMap { ptr: ptr.cast(), len })
    }

    #[cfg(not(unix))]
    fn open(_path: &str) -> std::io::Result<ShmMap> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "shared-memory screencast is not supported on Windows"))
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` maps `len` writable bytes until drop.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for ShmMap {
    fn drop(&mut self) {
        #[cfg(unix)]
        // SAFETY: the mapping made in `open`.
        unsafe {
            libc::munmap(self.ptr.cast(), self.len);
        }
    }
}

struct ShmState {
    map: ShmMap,
    seq: u64,
    /// The frame the file holds: scene hash, width, height.
    held: Option<(u64, u32, u32)>,
}

/// A frame written to a shared-memory screencast's file.
pub(super) struct ShmFrame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub damage: (u32, u32, u32, u32),
    /// Every row was copied (else the damage's only).
    pub full: bool,
    pub raster_ms: f64,
    pub copy_ms: f64,
}

pub(super) enum ShmWritten {
    Frame(ShmFrame),
    /// The file holds these pixels already.
    Same,
    /// The frame does not fit the file: nothing was written.
    TooLarge { width: u32, height: u32, needed: usize, size: usize },
}

/// A shared-memory screencast's output: the client's file, mapped in this
/// process. Written on the render thread (`Job::RasterLive`).
#[derive(Clone)]
pub(super) struct ShmTarget(Arc<Mutex<ShmState>>);

impl ShmTarget {
    fn open(path: &str) -> std::io::Result<ShmTarget> {
        let mut map = ShmMap::open(path)?;
        let head = &mut map.bytes()[..SHM_HEADER];
        head.fill(0);
        head[..4].copy_from_slice(SHM_MAGIC);
        head[4..8].copy_from_slice(&SHM_VERSION.to_le_bytes());
        Ok(ShmTarget(Arc::new(Mutex::new(ShmState { map, seq: 0, held: None }))))
    }

    /// Writes a frame: `pixels` is the whole viewport (`width * 4` a row),
    /// `damage` what changed since the frame hashed `base` (`None`: all).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn write(
        &self,
        pixels: &[u8],
        width: u32,
        height: u32,
        base: Option<u64>,
        hash: u64,
        damage: (u32, u32, u32, u32),
        raster_ms: f64,
    ) -> Result<ShmWritten, String> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let stride = width as usize * 4;
        let len = stride * height as usize;
        if pixels.len() < len {
            return Err("the frame is shorter than its size".into());
        }
        let size = state.map.len;
        if SHM_HEADER + len > size {
            state.held = None;
            return Ok(ShmWritten::TooLarge { width, height, needed: SHM_HEADER + len, size });
        }
        if state.held == Some((hash, width, height)) {
            return Ok(ShmWritten::Same);
        }
        let (x, y, w, h) = damage;
        let within = u64::from(x) + u64::from(w) <= u64::from(width) && u64::from(y) + u64::from(h) <= u64::from(height);
        let partial = within && base.is_some_and(|base| state.held == Some((base, width, height)));
        if partial && (w == 0 || h == 0) {
            state.held = Some((hash, width, height));
            return Ok(ShmWritten::Same);
        }
        let started = Instant::now();
        state.seq += 1;
        let seq = state.seq;
        let damage = if partial { damage } else { (0, 0, width, height) };
        let out = state.map.bytes();
        let (head, body) = out.split_at_mut(SHM_HEADER);
        if partial {
            let (x, row) = (x as usize * 4, w as usize * 4);
            for line in y as usize..(y + h) as usize {
                let at = line * stride + x;
                body[at..at + row].copy_from_slice(&pixels[at..at + row]);
            }
        } else {
            body[..len].copy_from_slice(&pixels[..len]);
        }
        let fields = [width, height, stride as u32, u32::from(!partial), damage.0, damage.1, damage.2, damage.3, SHM_HEADER as u32];
        head[8..16].copy_from_slice(&seq.to_le_bytes());
        for (i, v) in fields.iter().enumerate() {
            head[16 + i * 4..20 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        state.held = Some((hash, width, height));
        let copy_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(ShmWritten::Frame(ShmFrame { seq, width, height, damage, full: !partial, raster_ms, copy_ms }))
    }
}

/// Shortest time between the starts of two frames of a screencast.
pub(crate) const FRAME_INTERVAL: Duration = Duration::from_millis(40);

/// What a frame of a page would show, short of rendering it: what its
/// render snapshot is made of.
#[derive(Debug)]
struct Look {
    /// `PageDom::render_stamp`: the document, its DOM and its sheets.
    stamp: (u64, u64, u64),
    /// Viewport (CSS px), device scale factor, dark and print media.
    view: (u32, u32, u64, bool, bool),
    scroll: (u64, u64),
    element_scroll: Vec<(u64, (f64, f64))>,
    sticky_offsets: Vec<(u64, (f64, f64))>,
    /// The current scroll targets (scroll marker selection).
    scroll_targets: Vec<(u64, u64)>,
    hovered: Option<u64>,
    focused: Option<u64>,
    /// Canvas and video bitmaps: a changed one is a new `Arc` (held here,
    /// so its address is not reused by the next).
    bitmaps: Vec<(pyro_dom::NodeId, Arc<Vec<u8>>)>,
    /// `PageDom::animation_stamp`: the animations' state, and the clock while
    /// one moves.
    animations: u64,
}

impl PartialEq for Look {
    fn eq(&self, other: &Look) -> bool {
        self.stamp == other.stamp
            && self.view == other.view
            && self.scroll == other.scroll
            && self.element_scroll == other.element_scroll
            && self.sticky_offsets == other.sticky_offsets
            && self.scroll_targets == other.scroll_targets
            && self.hovered == other.hovered
            && self.focused == other.focused
            && self.bitmaps.len() == other.bitmaps.len()
            && self.bitmaps.iter().zip(&other.bitmaps).all(|(a, b)| a.0 == b.0 && Arc::ptr_eq(&a.1, &b.1))
            && self.animations == other.animations
    }
}

/// The [`Look`] of `pid`'s main document (`None`: no page or document).
fn look(browser: &Browser, pid: PageId) -> Option<Look> {
    let dom = browser.page(pid)?.main_frame.page_dom.as_ref()?;
    let v = dom.render_view();
    Some(Look {
        stamp: dom.render_stamp(),
        view: (v.width, v.height, v.device_scale_factor.to_bits(), v.dark, v.print),
        scroll: (v.scroll_x.to_bits(), v.scroll_y.to_bits()),
        element_scroll: v.element_scroll,
        sticky_offsets: v.sticky_offsets,
        scroll_targets: v.scroll_targets,
        hovered: v.hovered,
        focused: v.focused,
        bitmaps: v.canvases.into_iter().map(|(node, _, _, rgba, _)| (node, rgba)).collect(),
        animations: dom.animation_stamp(),
    })
}

/// A frame on the render thread.
struct Rendering {
    token: u64,
    /// The page when its snapshot was taken.
    look: Look,
    background: Option<[u8; 4]>,
    /// When the snapshot was taken (seconds since the epoch).
    timestamp: f64,
    metadata: Value,
    /// A shared-memory frame: its paint on the browser thread.
    paint_ms: f64,
}

struct Screencast {
    session: String,
    page: PageKey,
    pid: PageId,
    /// Chromium's screencast session id: every frame carries it, an ack
    /// names it.
    id: u32,
    format: ImageFormat,
    /// Where `yuv420p` frames go (instead of events).
    sink: Option<RawSink>,
    /// Where `rgba` frames go (announced by `Pyro.screencastFrame`).
    shm: Option<ShmTarget>,
    /// `maxWidth`, `maxHeight` (device px).
    max: (Option<u32>, Option<u32>),
    interval: Duration,
    /// The page (and background override) the last rendered frame showed;
    /// `None` until the first.
    seen: Option<(Look, Option<[u8; 4]>)>,
    /// Display-list hash of the last frame sent.
    hash: Option<u64>,
    rendering: Option<Rendering>,
    /// A frame was sent and not acked yet.
    unacked: bool,
    /// No frame starts before.
    next: Instant,
}

impl Screencast {
    fn idle(&self) -> bool {
        self.rendering.is_none() && !self.unacked
    }

    fn changed(&self, look: &Look) -> bool {
        self.seen.as_ref().is_none_or(|(seen, _)| seen != look)
    }
}

/// The screencasts of a connection's sessions (at most one per session).
#[derive(Default)]
pub(crate) struct Screencasts {
    list: Vec<Screencast>,
    next_id: u32,
}

impl Screencasts {
    pub(super) fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
    /// Whether a screencast would start a frame now: free to, and its page
    /// changed since its last frame. Called between loop tasks.
    pub(super) fn due(&self, browser: &Browser) -> bool {
        if self.list.is_empty() {
            return false;
        }
        let now = Instant::now();
        self.list.iter().any(|s| s.idle() && now >= s.next && look(browser, s.pid).is_some_and(|l| s.changed(&l)))
    }

    /// When a screencast that waits out its interval may start its next
    /// frame: the loop wakes then to look for a change made meanwhile.
    pub(super) fn next_deadline(&self) -> Option<Instant> {
        if self.list.is_empty() {
            return None;
        }
        let now = Instant::now();
        self.list.iter().filter(|s| s.idle() && s.next > now).map(|s| s.next).min()
    }

    pub(super) fn forget_page(&mut self, page: PageKey) {
        self.list.retain(|s| s.page != page);
    }

    pub(super) fn forget_session(&mut self, session: &str) {
        self.list.retain(|s| s.session != session);
    }

    pub(super) fn clear(&mut self) {
        self.list.clear();
    }
}

impl EngineHost {
    /// `Page.startScreencast`: `format` (`png`, Chromium's default, or
    /// `jpeg` at `quality`, default 80), `maxWidth`/`maxHeight` (device px:
    /// frames are scaled down to fit), `everyNthFrame` (frames at most every
    /// n × 40 ms). Starting again restarts with the new parameters.
    ///
    /// Pyro's `format: "yuv420p"` with `socket` (a Unix socket path the
    /// client listens on): frames of exactly `maxWidth` x `maxHeight`, the
    /// page scaled down to fit at the top left and gray around it, go there
    /// raw ([`RawSink`], [`RAW_MAGIC`]) instead of as events.
    pub(super) fn start_screencast(&mut self, cmd: &PageCommand<'_, '_>) -> CdpResult<Option<Value>> {
        #[derive(Deserialize, Default)]
        #[serde(rename_all = "camelCase")]
        struct P {
            format: Option<String>,
            quality: Option<i64>,
            max_width: Option<i64>,
            max_height: Option<i64>,
            every_nth_frame: Option<i64>,
            socket: Option<String>,
            shm: Option<String>,
            min_interval: Option<f64>,
        }
        let p = cmd.command.params::<Option<P>>()?.unwrap_or_default();
        let positive = |v: Option<i64>| v.filter(|v| *v > 0).map(|v| v.min(i64::from(u32::MAX)) as u32);
        let max = (positive(p.max_width), positive(p.max_height));
        // As Chromium: a quality out of 0-100 is the default.
        let quality = p.quality.filter(|q| (0..=100).contains(q)).unwrap_or(80) as u8;
        let format = match p.format.as_deref() {
            None | Some("png") => ImageFormat::Png,
            Some("jpeg") => ImageFormat::Jpeg(quality),
            Some("yuv420p") => match max {
                (Some(width), Some(height)) if width <= pyro_render::MAX_WIDTH && height <= pyro_render::MAX_HEIGHT => {
                    ImageFormat::Yuv420p { width, height }
                }
                _ => {
                    return Err(CdpError::invalid_params(format!(
                        "format 'yuv420p' needs maxWidth and maxHeight, the frame size (at most {}x{})",
                        pyro_render::MAX_WIDTH,
                        pyro_render::MAX_HEIGHT
                    )))
                }
            },
            Some("rgba") => ImageFormat::Raw(pyro_render::worker::RawFormat::Rgba),
            Some(other) => {
                return Err(CdpError::invalid_params(format!(
                    "format '{other}' is not supported (jpeg, png, and pyro's yuv420p and rgba)"
                )))
            }
        };
        let pid = self.pages.get(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?.id;
        let every = p.every_nth_frame.filter(|n| *n > 0).unwrap_or(1).min(1000) as u32;
        self.screencasts.forget_session(cmd.session_id);
        let id = self.screencasts.next_id.wrapping_add(1).max(1);
        self.screencasts.next_id = id;
        let sink = match (format, p.socket.as_deref()) {
            (ImageFormat::Yuv420p { width, height }, Some(path)) => {
                let deliver = self.renders.deliver(self.thread.handle());
                let done = move |r| deliver(super::screenshot::Finished::Written(id, r));
                let sink = RawSink::connect(path, (width, height), done).map_err(|e| {
                    CdpError::server(format!("Page.startScreencast: cannot write frames to socket {path}: {e}"))
                })?;
                Some(sink)
            }
            (ImageFormat::Yuv420p { .. }, None) => {
                return Err(CdpError::invalid_params("format 'yuv420p' needs socket, a Unix socket to write frames to"))
            }
            _ => None,
        };
        let shm = match (format, p.shm.as_deref()) {
            (ImageFormat::Raw(_), Some(path)) => Some(ShmTarget::open(path).map_err(|e| {
                CdpError::server(format!("Page.startScreencast: cannot map the shared-memory file {path}: {e}"))
            })?),
            (ImageFormat::Raw(_), None) => {
                return Err(CdpError::invalid_params(
                    "format 'rgba' needs shm, the path of a file the client made and sized for its frames",
                ))
            }
            _ => None,
        };
        // The shared-memory output's own cap; the others keep Chromium's.
        let interval = match (&shm, p.min_interval) {
            (Some(_), Some(ms)) if ms.is_finite() => Duration::from_secs_f64(ms.clamp(0.0, 60_000.0) / 1000.0),
            _ => FRAME_INTERVAL,
        };
        let casts = &mut self.screencasts;
        casts.list.push(Screencast {
            session: cmd.session_id.to_owned(),
            page: cmd.page,
            pid,
            id,
            format,
            sink,
            shm,
            max,
            interval: interval * every,
            seen: None,
            hash: None,
            rendering: None,
            unacked: false,
            next: Instant::now(),
        });
        Ok(Some(json!({})))
    }

    /// `Page.screencastFrameAck`: the client has the last frame; an ack of
    /// an earlier screencast changes nothing.
    pub(super) fn screencast_frame_ack(&mut self, cmd: &PageCommand<'_, '_>) -> CdpResult<Option<Value>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct P {
            session_id: i64,
        }
        let p: P = cmd.command.params()?;
        let session = cmd.session_id;
        if let Some(s) = self.screencasts.list.iter_mut().find(|s| s.session == session) {
            if i64::from(s.id) == p.session_id {
                s.unacked = false;
            }
        }
        Ok(Some(json!({})))
    }

    /// `Page.stopScreencast`: no frame after this reply.
    pub(super) fn stop_screencast(&mut self, cmd: &PageCommand<'_, '_>) -> CdpResult<Option<Value>> {
        self.screencasts.forget_session(cmd.session_id);
        Ok(Some(json!({})))
    }

    /// Starts a frame for each screencast that is free to and whose page
    /// changed since its last frame (from `flush`).
    pub(super) fn service_screencasts(&mut self) {
        if self.screencasts.list.is_empty() {
            return;
        }
        let now = Instant::now();
        for i in 0..self.screencasts.list.len() {
            let s = &self.screencasts.list[i];
            if !s.idle() || now < s.next {
                continue;
            }
            let (pid, page) = (s.pid, s.page);
            let Some(look) = look(&self.thread.browser, pid) else { continue };
            let background = self.pages.get(&page).and_then(|p| p.background_override);
            if s.seen.as_ref().is_some_and(|(seen, b)| *seen == look && *b == background) {
                continue;
            }
            let (max, format, unless) = (s.max, s.format, s.hash);
            // When the snapshot is taken.
            let timestamp = epoch_seconds();
            if let Some(shm) = s.shm.clone() {
                let started = self.render_shm_frame(pid, shm);
                let s = &mut self.screencasts.list[i];
                s.next = now + s.interval;
                match started {
                    Ok((token, paint_ms)) => {
                        s.rendering = Some(Rendering { token, look, background, timestamp, metadata: Value::Null, paint_ms });
                    }
                    Err(e) => {
                        s.seen = Some((look, background));
                        let (session, id) = (s.session.clone(), s.id);
                        self.event("Pyro.screencastError", &json!({ "sessionId": id, "message": e.message }), &session);
                    }
                }
                continue;
            }
            let started = self.render_frame(pid, max, format, unless);
            let s = &mut self.screencasts.list[i];
            s.next = now + s.interval;
            match started {
                Ok((token, view)) => {
                    let metadata = json!({
                        "offsetTop": 0, "pageScaleFactor": 1,
                        "deviceWidth": view.width, "deviceHeight": view.height,
                        "scrollOffsetX": view.scroll_x, "scrollOffsetY": view.scroll_y,
                        "timestamp": timestamp,
                    });
                    s.rendering = Some(Rendering { token, look, background, timestamp, metadata, paint_ms: 0.0 });
                }
                // Not retried until the page changes again.
                Err(_) => s.seen = Some((look, background)),
            }
        }
    }

    /// A frame left the render thread: sent, unless its display list was
    /// the last frame's (`None`) or it failed (dropped, as Chromium drops a
    /// frame it cannot encode).
    pub(super) fn screencast_rendered(&mut self, token: u64, result: Result<Option<Captured>, String>) {
        let Some(s) = self.screencasts.list.iter_mut().find(|s| s.rendering.as_ref().is_some_and(|r| r.token == token))
        else {
            return;
        };
        let Some(r) = s.rendering.take() else { return };
        s.seen = Some((r.look, r.background));
        let Ok(Some(frame)) = result else { return };
        s.hash = Some(frame.scene_hash);
        s.unacked = true;
        if let Some(sink) = &s.sink {
            // Acked by `screencast_written` once the client acked it on the socket.
            sink.send(r.timestamp, frame.bytes);
            return;
        }
        let params = json!({ "data": base64_encode(&frame.bytes), "metadata": r.metadata, "sessionId": s.id });
        let session = s.session.clone();
        self.event("Page.screencastFrame", &params, &session);
    }

    /// A shared-memory frame left the render thread, written to the file:
    /// announced (`Pyro.screencastFrame`) and not followed by another until
    /// the client acks it. A frame that does not fit the file, or failed, is
    /// a `Pyro.screencastError` and is not retried until the page changes.
    pub(super) fn screencast_shm_rendered(&mut self, token: u64, result: Result<ShmWritten, String>) {
        let Some(s) = self.screencasts.list.iter_mut().find(|s| s.rendering.as_ref().is_some_and(|r| r.token == token))
        else {
            return;
        };
        let Some(r) = s.rendering.take() else { return };
        s.seen = Some((r.look, r.background));
        let (session, id) = (s.session.clone(), s.id);
        // A dirty tile with no framebuffer under it (the render thread dropped it when idle, or
        // another job replaced it): the next frame is painted whole, at once.
        if matches!(&result, Err(m) if m.contains("live framebuffer cache miss")) {
            s.seen = None;
            let pid = s.pid;
            if let Some(dom) = self.thread.browser.page(pid).and_then(|p| p.main_frame.page_dom.clone()) {
                super::blitz_geometry::forget_live_viewport(&dom);
            }
            return;
        }
        let (method, params) = match result {
            Ok(ShmWritten::Same) => return,
            Ok(ShmWritten::Frame(f)) => {
                s.unacked = true;
                let (x, y, w, h) = f.damage;
                let params = json!({
                    "sessionId": id, "seq": f.seq, "width": f.width, "height": f.height,
                    "damage": [x, y, w, h], "full": f.full, "timestamp": r.timestamp,
                    "paintMs": r.paint_ms, "rasterMs": f.raster_ms, "copyMs": f.copy_ms,
                });
                ("Pyro.screencastFrame", params)
            }
            Ok(ShmWritten::TooLarge { width, height, needed, size }) => {
                let message = format!("a {width}x{height} frame needs {needed} bytes and the shared-memory file is {size}");
                let params = json!({ "sessionId": id, "message": message, "width": width, "height": height, "needed": needed, "size": size });
                ("Pyro.screencastError", params)
            }
            Err(message) => ("Pyro.screencastError", json!({ "sessionId": id, "message": message })),
        };
        self.event(method, &params, &session);
    }

    /// A raw frame of screencast `id` was written to its socket and acked
    /// by the client, or could not be: the reader is gone, and the
    /// screencast ends.
    pub(super) fn screencast_written(&mut self, id: u32, result: Result<(), String>) {
        let list = &mut self.screencasts.list;
        match result {
            Ok(()) => {
                if let Some(s) = list.iter_mut().find(|s| s.id == id) {
                    s.unacked = false;
                }
            }
            Err(_) => list.retain(|s| s.id != id),
        }
    }
}

/// Chromium's frame timestamp: seconds since the Unix epoch.
fn epoch_seconds() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}
