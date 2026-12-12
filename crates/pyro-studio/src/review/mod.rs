//! Review (phase 10): captures of frames at device pixels, a pixel diff with anti-aliasing
//! tolerance, and the report Share puts in a pull request.
//!
//! * [`capture`]: PNG/RGBA images, the [`capture::Capturer`] sink, State captures.
//! * [`diff`]: the diff, changed-region boxes, the diff image and the side-by-side composite.
//! * [`report`]: before/after/diff files per screen, the Markdown section, pictures on an orphan branch.
//!
//! The UniFFI object over this is `review_ffi::Review`.

pub mod capture;
pub mod diff;
pub mod report;

#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::sync::Arc;

#[cfg(unix)]
use crate::engine::FrameId;
#[cfg(unix)]
use crate::states::StatesCore;

/// A size to capture at: CSS px and the device scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

/// Captures every State of `states` at every size into `dir` as `<state>@<w>x<h>.png`
/// (device pixels), and returns the files. The States must be materialized. `first_frame`:
/// frame ids from there up are used and closed again.
#[cfg(unix)]
pub fn capture_all(core: &Arc<StatesCore>, states: &[String], sizes: &[Size], dir: &Path, first_frame: FrameId) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let mut files = Vec::new();
    let mut frame = first_frame;
    for s in states {
        for z in sizes {
            let img = capture::capture_state(core, s, z.width, z.height, z.scale, frame)?;
            frame += 1;
            let name = capture::capture_name(s, z.width, z.height);
            std::fs::write(dir.join(&name), img.to_png()).map_err(|e| format!("cannot write {name}: {e}"))?;
            files.push(name);
        }
    }
    Ok(files)
}
