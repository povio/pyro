//! Live motion recordings: the real frames of a page while a demo's actions play, with a visible
//! pointer drawn at the input positions and a ripple at every click, written to an MP4.
//!
//! **Frames** come from the page's own sink (the same RGBA the canvas shows: for State frames the
//! shared-memory screencast of `remote`), copied by a [`Tap`]. **Encoding** is `ffmpeg` on `PATH`
//! over a pipe of raw RGBA at a constant frame rate (libx264, yuv420p, even dimensions; VideoToolbox
//! `h264_videotoolbox` when libx264 is not in the build): a sampler thread writes exactly one frame
//! per tick of `1/fps` from the latest picture, so a page that does not change still produces
//! frames (duplicates) and the file's duration is the wall time. The repo's own raw `yuv420p`
//! screencast sink (`pyro-cdp`'s `RawSink`) is a Unix-socket path for a CDP client; here the frames
//! are already in this process as RGBA, so a socket and a second colour conversion would only add
//! work: ffmpeg does the one conversion.
//!
//! **Pointer and pacing.** `Tap::pointer` runs *before* the input is forwarded, so the recorder
//! lets the pointer glide to the target (about 350 ms) before the click goes through, and holds
//! briefly after it: the recorded actions are watchable, not instantaneous.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::export::{Progress, ProgressListener};
use super::model::Demo;
use super::play::{DemoHost, Replayer, Tap, FIRST_FRAME};
use crate::engine::Mouse;
use crate::review::capture::Image;

#[derive(Clone, Debug)]
pub struct RecordOptions {
    pub out: PathBuf,
    pub fps: u32,
    /// Device pixels per CSS px of the pages (the pointer is drawn at this scale).
    pub scale: f64,
    /// Held before the first action and after the last, ms.
    pub lead_ms: u64,
    pub tail_ms: u64,
    /// Held after each step, ms.
    pub step_hold_ms: u64,
    /// How long the pointer glides to a target before the input goes through, ms.
    pub glide_ms: u64,
    pub crf: u32,
    pub first_frame: u32,
}

impl RecordOptions {
    pub fn new(out: &Path) -> RecordOptions {
        RecordOptions { out: out.to_path_buf(), fps: 30, scale: 1.0, lead_ms: 600, tail_ms: 800, step_hold_ms: 900, glide_ms: 350, crf: 20, first_frame: FIRST_FRAME + 0x2000 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordReport {
    pub file: PathBuf,
    pub frames: u64,
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    pub seconds: f64,
    pub encoder: String,
}

// ───────────────────────────── the pointer ─────────────────────────────

/// Where the pointer is, and the clicks that rippled, in CSS px and ms since the recording began.
#[derive(Clone, Debug, Default)]
pub struct Pointer {
    from: Option<(f64, f64)>,
    to: Option<(f64, f64)>,
    moved_at: f64,
    down: bool,
    ripples: Vec<(f64, f64, f64)>,
}

const GLIDE_MS: f64 = 260.0;
const RIPPLE_MS: f64 = 480.0;

impl Pointer {
    pub fn moved(&mut self, x: f64, y: f64, t: f64) {
        let here = self.at(t);
        self.from = here.or(Some((x, y)));
        self.to = Some((x, y));
        self.moved_at = t;
    }

    pub fn pressed(&mut self, x: f64, y: f64, t: f64) {
        if self.to.is_none() {
            self.moved(x, y, t);
        }
        self.down = true;
        self.ripples.push((x, y, t));
    }

    pub fn released(&mut self) {
        self.down = false;
    }

    /// The pointer's position at time `t` (it eases to a new target), `None` before it was first seen.
    pub fn at(&self, t: f64) -> Option<(f64, f64)> {
        let (to, from) = (self.to?, self.from.unwrap_or(self.to?));
        let p = ((t - self.moved_at) / GLIDE_MS).clamp(0.0, 1.0);
        let e = 1.0 - (1.0 - p).powi(3);
        Some((from.0 + (to.0 - from.0) * e, from.1 + (to.1 - from.1) * e))
    }
}

fn blend(img: &mut Image, x: i64, y: i64, rgb: [u8; 3], a: f64) {
    if x < 0 || y < 0 || x >= i64::from(img.width) || y >= i64::from(img.height) || a <= 0.0 {
        return;
    }
    let i = (y as usize * img.width as usize + x as usize) * 4;
    for k in 0..3 {
        let old = f64::from(img.rgba[i + k]);
        img.rgba[i + k] = (old + (f64::from(rgb[k]) - old) * a.min(1.0)).round() as u8;
    }
}

/// The classic arrow, in CSS px with its tip at the origin.
const ARROW: [(f64, f64); 7] = [(0.0, 0.0), (0.0, 16.0), (4.0, 12.5), (7.0, 19.0), (9.5, 18.0), (6.5, 11.5), (11.5, 11.5)];

fn inside(poly: &[(f64, f64)], x: f64, y: f64) -> bool {
    let mut c = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a.1 > y) != (b.1 > y) && x < (b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0 {
            c = !c;
        }
        j = i;
    }
    c
}

fn fill_poly(img: &mut Image, poly: &[(f64, f64)], rgb: [u8; 3]) {
    let (x0, x1) = poly.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.0), b.max(p.0)));
    let (y0, y1) = poly.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.1), b.max(p.1)));
    for y in y0.floor() as i64..=y1.ceil() as i64 {
        for x in x0.floor() as i64..=x1.ceil() as i64 {
            // 3 x 3 samples for a soft edge.
            let mut n = 0;
            for sy in 0..3 {
                for sx in 0..3 {
                    if inside(poly, x as f64 + (f64::from(sx) + 0.5) / 3.0, y as f64 + (f64::from(sy) + 0.5) / 3.0) {
                        n += 1;
                    }
                }
            }
            if n > 0 {
                blend(img, x, y, rgb, f64::from(n) / 9.0);
            }
        }
    }
}

/// Draws the pointer, its press dot and the click ripples at time `t` (ms) onto `img`, whose pixels
/// are `scale` per CSS px.
pub fn draw_pointer(img: &mut Image, p: &Pointer, t: f64, scale: f64) {
    for &(rx, ry, t0) in &p.ripples {
        let age = t - t0;
        if !(0.0..RIPPLE_MS).contains(&age) {
            continue;
        }
        let q = age / RIPPLE_MS;
        let (cx, cy) = (rx * scale, ry * scale);
        let radius = (6.0 + 26.0 * q) * scale;
        let half = 1.6 * scale;
        let alpha = 0.85 * (1.0 - q);
        let r = (radius + half + 1.0).ceil() as i64;
        for y in cy as i64 - r..=cy as i64 + r {
            for x in cx as i64 - r..=cx as i64 + r {
                let d = ((x as f64 + 0.5 - cx).powi(2) + (y as f64 + 0.5 - cy).powi(2)).sqrt();
                let edge = (half + 0.5 - (d - radius).abs()).clamp(0.0, 1.0);
                blend(img, x, y, [59, 130, 246], alpha * edge);
            }
        }
    }
    let Some((x, y)) = p.at(t) else { return };
    let (cx, cy) = (x * scale, y * scale);
    if p.down {
        let r = 9.0 * scale;
        for yy in (cy - r) as i64..=(cy + r) as i64 {
            for xx in (cx - r) as i64..=(cx + r) as i64 {
                if ((xx as f64 + 0.5 - cx).powi(2) + (yy as f64 + 0.5 - cy).powi(2)).sqrt() <= r {
                    blend(img, xx, yy, [59, 130, 246], 0.35);
                }
            }
        }
    }
    let s = scale * 1.15;
    let outline: Vec<(f64, f64)> = ARROW.iter().map(|&(ax, ay)| (cx + ax * s, cy + ay * s)).collect();
    fill_poly(img, &outline, [0, 0, 0]);
    // The white inside: the arrow shrunk about its centroid.
    let (mx, my) = (ARROW.iter().map(|a| a.0).sum::<f64>() / 7.0, ARROW.iter().map(|a| a.1).sum::<f64>() / 7.0);
    let inner: Vec<(f64, f64)> = ARROW.iter().map(|&(ax, ay)| (cx + (mx + (ax - mx) * 0.66) * s + 0.9 * s * 0.5, cy + (my + (ay - my) * 0.66) * s + 0.9 * s * 0.5)).collect();
    fill_poly(img, &inner, [255, 255, 255]);
}

// ───────────────────────────── the recorder ─────────────────────────────

struct Shared {
    latest: Option<Image>,
    pointer: Pointer,
}

/// Records what it is given: install it as a frame's tap (`DemoFrame::set_tap`), or feed
/// pictures with [`Recorder::push`]. The encoder runs on its own thread until [`Recorder::finish`].
pub struct Recorder {
    shared: Arc<Mutex<Shared>>,
    t0: Instant,
    glide: Duration,
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<std::thread::JoinHandle<Result<RecordReport, String>>>>,
}

impl Recorder {
    /// Starts the encoder thread; frames are written once the first picture is in.
    pub fn start(opts: &RecordOptions) -> Result<Arc<Recorder>, String> {
        let ffmpeg = which_ffmpeg()?;
        let shared = Arc::new(Mutex::new(Shared { latest: None, pointer: Pointer::default() }));
        let stop = Arc::new(AtomicBool::new(false));
        let t0 = Instant::now();
        let worker = {
            let (shared, stop, opts, ffmpeg) = (shared.clone(), stop.clone(), opts.clone(), ffmpeg);
            std::thread::spawn(move || encode_loop(&ffmpeg, &opts, &shared, &stop, t0))
        };
        Ok(Arc::new(Recorder { shared, t0, glide: Duration::from_millis(opts.glide_ms), stop, worker: Mutex::new(Some(worker)) }))
    }

    fn ms(&self) -> f64 {
        self.t0.elapsed().as_secs_f64() * 1000.0
    }

    /// The latest picture (what the next frame shows).
    pub fn push(&self, image: Image) {
        self.shared.lock().unwrap().latest = Some(image);
    }

    /// Stops, flushes the encoder and reports the file.
    pub fn finish(&self) -> Result<RecordReport, String> {
        self.stop.store(true, Ordering::SeqCst);
        let w = self.worker.lock().unwrap().take().ok_or("the recording was finished already")?;
        w.join().map_err(|_| "the encoder thread panicked".to_owned())?
    }
}

impl Tap for Recorder {
    fn frame(&self, image: &Image) {
        self.push(image.clone());
    }

    fn pointer(&self, kind: Mouse, x: f64, y: f64) {
        let t = self.ms();
        match kind {
            Mouse::Move => {
                self.shared.lock().unwrap().pointer.moved(x, y, t);
                // Let the pointer arrive in the video before the page gets the move.
                std::thread::sleep(self.glide);
            }
            Mouse::Down => {
                self.shared.lock().unwrap().pointer.pressed(x, y, t);
                std::thread::sleep(Duration::from_millis(90));
            }
            Mouse::Up => {
                self.shared.lock().unwrap().pointer.released();
                std::thread::sleep(Duration::from_millis(160));
            }
            Mouse::Wheel => {}
        }
    }
}

/// The ffmpeg to use: the one on `PATH` (or `FFMPEG`).
pub fn which_ffmpeg() -> Result<PathBuf, String> {
    let name = std::env::var_os("FFMPEG").map_or_else(|| PathBuf::from("ffmpeg"), PathBuf::from);
    match Command::new(&name).arg("-version").output() {
        Ok(o) if o.status.success() => Ok(name),
        _ => Err("ffmpeg is not on PATH (set FFMPEG to its path): a motion recording needs it to encode the video".to_owned()),
    }
}

fn encoder_for(ffmpeg: &Path) -> (String, Vec<String>) {
    let has = |name: &str| Command::new(ffmpeg).args(["-hide_banner", "-encoders"]).output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(name));
    if has("libx264 ") || has(" libx264") {
        ("libx264".into(), vec!["-c:v".into(), "libx264".into(), "-preset".into(), "veryfast".into(), "-crf".into(), "20".into()])
    } else if has("h264_videotoolbox") {
        ("h264_videotoolbox".into(), vec!["-c:v".into(), "h264_videotoolbox".into(), "-b:v".into(), "12M".into()])
    } else {
        ("mpeg4".into(), vec!["-c:v".into(), "mpeg4".into(), "-q:v".into(), "3".into()])
    }
}

fn encode_loop(ffmpeg: &Path, opts: &RecordOptions, shared: &Mutex<Shared>, stop: &AtomicBool, t0: Instant) -> Result<RecordReport, String> {
    let fps = opts.fps.max(1);
    let tick = Duration::from_secs_f64(1.0 / f64::from(fps));
    // Wait for the first picture.
    let first = loop {
        if let Some(i) = shared.lock().unwrap().latest.clone() {
            break i;
        }
        if stop.load(Ordering::SeqCst) {
            return Err("no picture arrived before the recording stopped".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let (w, h) = (first.width, first.height);
    if let Some(p) = opts.out.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let (name, enc) = encoder_for(ffmpeg);
    let mut child = Command::new(ffmpeg)
        .args(["-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", &format!("{w}x{h}"), "-framerate", &fps.to_string(), "-i", "-"])
        .args(["-vf", "crop=trunc(iw/2)*2:trunc(ih/2)*2,format=yuv420p"])
        .args(&enc)
        .args(["-movflags", "+faststart", "-r", &fps.to_string()])
        .arg(&opts.out)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run ffmpeg: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("no ffmpeg stdin")?;
    let start = Instant::now();
    let mut frames = 0u64;
    let mut last = first;
    loop {
        // Frame `frames` is due at start + frames * tick; write every frame that is due (a slow
        // tick catches up with duplicates so the duration stays the wall time).
        let due = (start.elapsed().as_secs_f64() / tick.as_secs_f64()).floor() as u64 + 1;
        let stopping = stop.load(Ordering::SeqCst);
        while frames < due || (stopping && frames == 0) {
            let (img, pointer) = {
                let g = shared.lock().unwrap();
                (g.latest.clone(), g.pointer.clone())
            };
            if let Some(i) = img {
                if i.width == w && i.height == h {
                    last = i;
                }
            }
            let mut frame = last.clone();
            let t = (t0.elapsed().as_secs_f64() * 1000.0).min(f64::MAX);
            draw_pointer(&mut frame, &pointer, t, opts.scale);
            if stdin.write_all(&frame.rgba).is_err() {
                return Err(format!("ffmpeg stopped: {}", read_stderr(&mut child)));
            }
            frames += 1;
        }
        if stopping {
            break;
        }
        let next = start + Duration::from_secs_f64(frames as f64 * tick.as_secs_f64());
        if let Some(wait) = next.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait.min(tick));
        }
    }
    drop(stdin);
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("ffmpeg failed: {}", read_stderr(&mut child)));
    }
    Ok(RecordReport { file: opts.out.clone(), frames, fps, width: w & !1, height: h & !1, seconds: frames as f64 / f64::from(fps), encoder: name })
}

fn read_stderr(child: &mut std::process::Child) -> String {
    use std::io::Read;
    let mut s = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut s);
    }
    s.trim().to_owned()
}

/// Records the whole demo: every step's page and action, with the pointer, into one MP4.
/// Steps on another State or size cut to a new page (the picture changes size only when the
/// sizes differ: use one size per demo for a recording, or the frames of other sizes are skipped).
pub fn record_demo(host: &Arc<dyn DemoHost>, demo: &Demo, opts: &RecordOptions, progress: &dyn ProgressListener) -> Result<RecordReport, String> {
    if demo.steps.is_empty() {
        return Err("the demo has no steps".into());
    }
    let rec = Recorder::start(opts)?;
    let demo = Arc::new(demo.clone());
    let mut rp = Replayer::new(host.clone(), demo.clone(), opts.scale, opts.first_frame);
    let total = demo.steps.len() as u32;
    let run = (|| -> Result<(), String> {
        for (i, step) in demo.steps.iter().enumerate() {
            progress.progress(Progress { stage: "record".into(), done: i as u32, total, message: format!("step {}: {}", i + 1, step.label) });
            let e = rp.enter(step, false).map_err(|m| format!("step {}: {m}", i + 1))?;
            let f = rp.frame()?;
            if e.new_frame {
                f.set_tap(Some(rec.clone() as Arc<dyn Tap>));
                if let Some(img) = rp.picture()? {
                    rec.push(img);
                }
                std::thread::sleep(Duration::from_millis(if i == 0 { opts.lead_ms } else { 250 }));
            }
            rp.run_action(step, &mut |_, _| {}).map_err(|m| format!("step {}: {m}", i + 1))?;
            std::thread::sleep(Duration::from_millis(opts.step_hold_ms));
        }
        std::thread::sleep(Duration::from_millis(opts.tail_ms));
        Ok(())
    })();
    rp.close();
    let report = rec.finish();
    run?;
    let r = report?;
    progress.progress(Progress { stage: "record".into(), done: total, total, message: format!("{} ({:.1} s, {})", r.file.display(), r.seconds, r.encoder) });
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_eases_to_its_target() {
        let mut p = Pointer::default();
        assert!(p.at(0.0).is_none());
        p.moved(100.0, 50.0, 0.0);
        assert_eq!(p.at(0.0), Some((100.0, 50.0)), "the first sighting is where it appears");
        p.moved(200.0, 150.0, 1000.0);
        let mid = p.at(1000.0 + GLIDE_MS / 2.0).unwrap();
        assert!(mid.0 > 100.0 && mid.0 < 200.0 && mid.1 > 50.0 && mid.1 < 150.0, "{mid:?}");
        assert_eq!(p.at(1000.0 + GLIDE_MS * 2.0), Some((200.0, 150.0)));
    }

    #[test]
    fn the_pointer_and_ripples_are_drawn_on_a_synthetic_frame() {
        let blank = Image::filled(200, 120, [240, 240, 240, 255]);
        let mut p = Pointer::default();
        p.moved(40.0, 30.0, 0.0);
        let mut a = blank.clone();
        draw_pointer(&mut a, &p, 0.0, 1.0);
        // The tip is dark (the outline), inside the arrow is white, far away is untouched.
        let tip = a.pixel(41, 32);
        assert!(tip[0] < 100, "outline at the tip: {tip:?}");
        assert_eq!(a.pixel(150, 100), [240, 240, 240, 255]);
        assert_ne!(a, blank);
        let white_inside = (28..45).flat_map(|y| (38..50).map(move |x| (x, y))).any(|(x, y)| a.pixel(x, y)[0] == 255);
        assert!(white_inside, "the arrow has a white body");
        // A click ripple is a blue ring around the click, gone after its time.
        p.pressed(40.0, 30.0, 100.0);
        let mut b = blank.clone();
        draw_pointer(&mut b, &p, 100.0 + RIPPLE_MS / 2.0, 1.0);
        let q = 0.5;
        let radius = 6.0 + 26.0 * q;
        let ring = b.pixel((40.0 + radius) as u32, 30);
        assert!(ring[2] > ring[0] + 20, "a blue ring at radius {radius}: {ring:?}");
        let mut c = blank.clone();
        p.released();
        draw_pointer(&mut c, &p, 100.0 + RIPPLE_MS + 50.0, 1.0);
        assert_eq!(c.pixel((40.0 + radius) as u32, 30), [240, 240, 240, 255], "the ripple is gone");
        // At 2x the same point is drawn at twice the pixels.
        let mut d = Image::filled(400, 240, [240, 240, 240, 255]);
        let mut q2 = Pointer::default();
        q2.moved(40.0, 30.0, 0.0);
        draw_pointer(&mut d, &q2, 0.0, 2.0);
        assert!(d.pixel(82, 64)[0] < 100);
    }

    #[test]
    fn a_recorder_writes_a_constant_frame_rate_video_with_duplicates_when_idle() {
        let Ok(_) = which_ffmpeg() else {
            eprintln!("SKIPPED: no ffmpeg on PATH");
            return;
        };
        let out = std::env::temp_dir().join(format!("pyro-demos-rec-{}.mp4", std::process::id()));
        let mut o = RecordOptions::new(&out);
        o.fps = 24;
        let rec = Recorder::start(&o).unwrap();
        rec.push(Image::filled(64, 48, [10, 80, 160, 255]));
        std::thread::sleep(Duration::from_millis(500));
        rec.push(Image::filled(64, 48, [200, 80, 10, 255]));
        std::thread::sleep(Duration::from_millis(500));
        let r = rec.finish().unwrap();
        assert!(r.frames >= 22 && r.frames <= 28, "{r:?}");
        assert_eq!((r.width, r.height, r.fps), (64, 48, 24));
        assert!(out.is_file());
        let _ = std::fs::remove_file(&out);
    }
}
