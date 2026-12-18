//! What the Swift shell sees of Review (UniFFI): PNGs of frames, a diff of two pictures, and the
//! report Share puts in a pull request.
//!
//! Captures: the canvas draws frames as `IOSurface`s; `capture_surface_png` reads one (the
//! `surface` of a `FrameInfo`, or a `BeforeInfo` of `Studio.edit_before`) as a PNG at device
//! pixels. For "every State x size": open each with `States.open_frame`, wait until it is quiet,
//! capture its latest surface.
//!
//! A report is a folder (`report.json`, and `<screen>.before|after|diff|side-by-side.png` for each
//! screen that changed). Pictures reach a pull request only through `attach_markdown`, which pushes
//! them to an orphan branch: see `review::report` for why. `markdown` never pushes.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::review::capture::{decode_png, Image};
use crate::review::diff::{diff, side_by_side, Options};
use crate::review::report::{self, Pair, Report};

#[derive(Debug, uniffi::Error)]
pub enum ReviewError {
    Failed { message: String },
}

impl std::fmt::Display for ReviewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReviewError::Failed { message } => f.write_str(message),
        }
    }
}
impl std::error::Error for ReviewError {}

fn failed(e: impl ToString) -> ReviewError {
    ReviewError::Failed { message: e.to_string() }
}

#[derive(uniffi::Record)]
pub struct DiffBox {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(uniffi::Record)]
pub struct DiffInfo {
    pub changed_pixels: u64,
    pub antialiased_pixels: u64,
    pub percent: f64,
    pub boxes: Vec<DiffBox>,
    pub size_changed: bool,
    /// Changed pixels in red over a dimmed "after".
    pub diff_png: Vec<u8>,
    pub side_by_side_png: Vec<u8>,
}

/// One screen to compare: a name and its pictures (PNG). A missing side means the screen is new or gone.
#[derive(uniffi::Record)]
pub struct ReviewPair {
    pub name: String,
    pub before_png: Option<Vec<u8>>,
    pub after_png: Option<Vec<u8>>,
}

#[derive(uniffi::Record)]
pub struct ReviewReportInfo {
    pub dir: String,
    pub screens: u32,
    pub changed: u32,
    /// `report.json`'s content.
    pub json: String,
    /// The pull request section, text only.
    pub markdown: String,
}

#[derive(uniffi::Record)]
pub struct PublishedImages {
    pub commit: String,
    /// The Markdown with the pictures linked.
    pub markdown: String,
    /// Whether the branch was pushed.
    pub pushed: bool,
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceLock(surface: *const c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(surface: *const c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetBaseAddress(surface: *const c_void) -> *mut u8;
    fn IOSurfaceGetBytesPerRow(surface: *const c_void) -> usize;
    fn IOSurfaceGetWidth(surface: *const c_void) -> usize;
    fn IOSurfaceGetHeight(surface: *const c_void) -> usize;
}

/// `kIOSurfaceLockReadOnly`.
const READ_ONLY: u32 = 1;

/// Copies an RGBA `IOSurface` (the pointer of a `FrameInfo.surface`) out.
fn read_surface(ptr: u64) -> Result<Image, String> {
    if ptr == 0 {
        return Err("no surface".into());
    }
    let s = ptr as *const c_void;
    // SAFETY: `ptr` is an `IOSurfaceRef` the shell holds (a frame's current surface, or a
    // held "before" one); it stays alive for this call. The surface is locked read-only while
    // its rows are copied, each `width * 4` bytes from a row of `stride` bytes.
    unsafe {
        let (w, h) = (IOSurfaceGetWidth(s), IOSurfaceGetHeight(s));
        if IOSurfaceLock(s, READ_ONLY, std::ptr::null_mut()) != 0 {
            return Err("the surface could not be locked".into());
        }
        let (base, stride) = (IOSurfaceGetBaseAddress(s), IOSurfaceGetBytesPerRow(s));
        let mut rgba = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            rgba.extend_from_slice(std::slice::from_raw_parts(base.add(y * stride), w * 4));
        }
        IOSurfaceUnlock(s, READ_ONLY, std::ptr::null_mut());
        Ok(Image::new(w as u32, h as u32, rgba))
    }
}

fn opts(threshold: f64) -> Options {
    Options { threshold: if threshold > 0.0 { threshold } else { Options::default().threshold }, ..Options::default() }
}

fn info(dir: &Path, r: &Report) -> ReviewReportInfo {
    ReviewReportInfo {
        dir: dir.to_string_lossy().into_owned(),
        screens: r.entries.len() as u32,
        changed: r.changed().len() as u32,
        json: std::fs::read_to_string(dir.join("report.json")).unwrap_or_default(),
        markdown: report::markdown(r, &Default::default()),
    }
}

fn load(dir: &str) -> Result<Report, ReviewError> {
    let text = std::fs::read_to_string(Path::new(dir).join("report.json")).map_err(|e| failed(format!("no report in {dir}: {e}")))?;
    serde_json::from_str(&text).map_err(|e| failed(format!("report.json: {e}")))
}

#[derive(uniffi::Object)]
pub struct Review;

#[uniffi::export]
impl Review {
    #[uniffi::constructor]
    pub fn new() -> Arc<Review> {
        Arc::new(Review)
    }

    /// A frame's pixels, as PNG at device pixels.
    pub fn capture_surface_png(&self, surface: u64) -> Result<Vec<u8>, ReviewError> {
        Ok(read_surface(surface).map_err(failed)?.to_png())
    }

    /// `before` against `after` (PNGs). `threshold` 0 means the default (0.1).
    pub fn diff_pngs(&self, before: Vec<u8>, after: Vec<u8>, threshold: f64) -> Result<DiffInfo, ReviewError> {
        let (b, a) = (decode_png(&before).map_err(failed)?, decode_png(&after).map_err(failed)?);
        let d = diff(&b, &a, &opts(threshold));
        Ok(DiffInfo {
            changed_pixels: d.changed,
            antialiased_pixels: d.antialiased,
            percent: d.percent,
            boxes: d.boxes.iter().map(|r| DiffBox { x: r.x, y: r.y, width: r.width, height: r.height }).collect(),
            size_changed: d.size_changed,
            diff_png: d.image.to_png(),
            side_by_side_png: side_by_side(&b, &a, &d.image).to_png(),
        })
    }

    /// Compares the pairs and writes the report folder `dir`.
    pub fn build_report(&self, pairs: Vec<ReviewPair>, dir: String, threshold: f64) -> Result<ReviewReportInfo, ReviewError> {
        let pairs: Result<Vec<Pair>, String> = pairs
            .into_iter()
            .map(|p| {
                let dec = |b: Option<Vec<u8>>| b.map(|b| decode_png(&b)).transpose();
                Ok(Pair { before: dec(p.before_png).map_err(|e| format!("{}: {e}", p.name))?, after: dec(p.after_png).map_err(|e| format!("{}: {e}", p.name))?, name: p.name })
            })
            .collect();
        let r = report::build(&pairs.map_err(failed)?, Path::new(&dir), &opts(threshold)).map_err(failed)?;
        Ok(info(Path::new(&dir), &r))
    }

    /// Compares two folders of captures by file name (`<state>@<w>x<h>.png`).
    pub fn build_report_from_dirs(&self, before_dir: String, after_dir: String, dir: String, threshold: f64) -> Result<ReviewReportInfo, ReviewError> {
        let pairs = report::pairs_from_dirs(Path::new(&before_dir), Path::new(&after_dir)).map_err(failed)?;
        let r = report::build(&pairs, Path::new(&dir), &opts(threshold)).map_err(failed)?;
        Ok(info(Path::new(&dir), &r))
    }

    /// The pull request section for a report folder, text only (never pushes).
    pub fn markdown(&self, dir: String) -> Result<String, ReviewError> {
        Ok(report::markdown(&load(&dir)?, &Default::default()))
    }

    /// Opt-in: pushes the report's pictures to the orphan branch `branch` of `remote` (under `key/`,
    /// for example `pr-42`) and returns the Markdown with them linked. `push` false commits locally only.
    pub fn attach_markdown(&self, dir: String, repo: String, key: String, remote: String, branch: String, push: bool) -> Result<PublishedImages, ReviewError> {
        let r = load(&dir)?;
        let (commit, urls) = report::publish_images(&PathBuf::from(repo), &r, &key, &remote, &branch, push).map_err(failed)?;
        Ok(PublishedImages { commit, markdown: report::markdown(&r, &urls), pushed: push })
    }
}
