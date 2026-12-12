//! Staleness: does a demo still show what it showed at its last render?
//!
//! `check` replays the demo against the build as it is now and compares every step with the
//! fingerprint stored at the last render (`Demo::rendered`): the State's content hash, the resolved
//! focus boxes, and a perceptual hash of the picture. A step is stale when its State changed, a
//! focus target moved, was renamed or is lost, or the picture differs by more than
//! [`PHASH_THRESHOLD`] of 64 bits. The demo is stale when it was edited since, or any step is.

use std::sync::Arc;

use super::export::{walk_with, NoProgress, ProgressListener};
use super::model::{Demo, StepFingerprint};
use super::play::DemoHost;
use super::resolve::{Outcome, StepResolution};
use crate::review::capture::Image;

/// Pictures whose hashes differ in more of the 64 bits than this are different.
pub const PHASH_THRESHOLD: u32 = 8;

/// A 64-bit difference hash (hex): the picture scaled to 9 x 8 luma by averaging, each bit
/// whether a pixel is brighter than its right neighbour.
pub fn phash(img: &Image) -> String {
    if img.width == 0 || img.height == 0 {
        return "0000000000000000".into();
    }
    let (gw, gh) = (9usize, 8usize);
    let mut sum = vec![0f64; gw * gh];
    let mut cnt = vec![0f64; gw * gh];
    // Sample on a grid of at most ~4096 points per cell for speed.
    let sx = (img.width as usize / (gw * 64)).max(1);
    let sy = (img.height as usize / (gh * 64)).max(1);
    for y in (0..img.height as usize).step_by(sy) {
        let cy = y * gh / img.height as usize;
        for x in (0..img.width as usize).step_by(sx) {
            let cx = x * gw / img.width as usize;
            let i = (y * img.width as usize + x) * 4;
            let l = 0.299 * f64::from(img.rgba[i]) + 0.587 * f64::from(img.rgba[i + 1]) + 0.114 * f64::from(img.rgba[i + 2]);
            sum[cy * gw + cx] += l;
            cnt[cy * gw + cx] += 1.0;
        }
    }
    let g: Vec<f64> = sum.iter().zip(&cnt).map(|(s, c)| if *c > 0.0 { s / c } else { 0.0 }).collect();
    let mut bits = 0u64;
    for y in 0..gh {
        for x in 0..gw - 1 {
            bits <<= 1;
            // A tiny margin so a flat picture is all zeros and noise does not flip bits.
            if g[y * gw + x] > g[y * gw + x + 1] + 0.5 {
                bits |= 1;
            }
        }
    }
    format!("{bits:016x}")
}

/// How many of the 64 bits differ (64 when either is not a hash).
pub fn hamming(a: &str, b: &str) -> u32 {
    match (u64::from_str_radix(a, 16), u64::from_str_radix(b, 16)) {
        (Ok(a), Ok(b)) => (a ^ b).count_ones(),
        _ => 64,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StepCheck {
    pub step: String,
    /// Why this step is stale (empty: it is as it was).
    pub reasons: Vec<String>,
    /// Focus target problems, as `index: detail`.
    pub focus: Vec<String>,
    pub phash: String,
    pub phash_distance: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CheckReport {
    pub demo: String,
    pub stale: bool,
    /// The whole demo's reasons ("step 2: ..."), for the library.
    pub reasons: Vec<String>,
    pub steps: Vec<StepCheck>,
}

fn focus_reasons(res: &StepResolution) -> Vec<String> {
    res.targets
        .iter()
        .filter(|t| t.outcome != Outcome::Same)
        .map(|t| format!("focus {}: {}", t.index + 1, t.detail))
        .collect()
}

/// Replays `demo` and compares it with its last render. A demo never rendered is stale ("never rendered").
pub fn check(host: &Arc<dyn DemoHost>, demo: &Demo, scale: f64, progress: &dyn ProgressListener) -> Result<CheckReport, String> {
    let d = Arc::new(demo.clone());
    let mut report = CheckReport { demo: demo.id.clone(), stale: false, reasons: Vec::new(), steps: Vec::new() };
    let Some(rec) = demo.rendered.clone() else {
        report.stale = true;
        report.reasons.push("never rendered".into());
        return Ok(report);
    };
    if rec.demo_hash != demo.content_hash() {
        report.stale = true;
        report.reasons.push("the demo was edited since the render".into());
    }
    let scale = if rec.scale > 0.0 { rec.scale } else { scale };
    let mut broken: Vec<(usize, String)> = Vec::new();
    walk_with(host, &d, scale, super::play::FIRST_FRAME + 0x1000, progress, &mut |s| {
        let step = &d.steps[s.index];
        let was: Option<&StepFingerprint> = rec.steps.iter().find(|f| f.step == step.id);
        let mut reasons = Vec::new();
        let mut distance = None;
        let ph = phash(&s.after.0);
        let focus = focus_reasons(&s.after.1);
        match was {
            None => reasons.push("the step was not in the last render".to_owned()),
            Some(f) => {
                if !f.state_hash.is_empty() && !s.state_hash.is_empty() && f.state_hash != s.state_hash {
                    reasons.push(format!("State {:?} changed", step.state));
                }
                for t in s.after.1.targets.iter().filter(|t| t.outcome != Outcome::Same) {
                    reasons.push(format!("focus {} {}", t.index + 1, t.detail));
                }
                if !f.phash.is_empty() {
                    let dist = hamming(&f.phash, &ph);
                    distance = Some(dist);
                    if dist > PHASH_THRESHOLD {
                        reasons.push(format!("the picture changed ({dist} of 64 hash bits differ)"));
                    }
                }
            }
        }
        report.steps.push(StepCheck { step: step.id.clone(), reasons, focus, phash: ph, phash_distance: distance });
        Ok(())
    }, Some(&mut |i, m| broken.push((i, m))))?;
    for (i, m) in broken {
        let step = StepCheck { step: d.steps[i].id.clone(), reasons: vec![format!("the step could not be replayed: {m}")], focus: Vec::new(), phash: String::new(), phash_distance: None };
        let at = report.steps.iter().position(|s| d.steps.iter().position(|x| x.id == s.step).is_some_and(|p| p > i)).unwrap_or(report.steps.len());
        report.steps.insert(at, step);
    }
    for (i, s) in report.steps.iter().enumerate() {
        for r in &s.reasons {
            report.reasons.push(format!("step {}: {r}", i + 1));
        }
    }
    report.stale = report.stale || report.steps.iter().any(|s| !s.reasons.is_empty());
    Ok(report)
}

/// `check` without progress.
pub fn check_quiet(host: &Arc<dyn DemoHost>, demo: &Demo, scale: f64) -> Result<CheckReport, String> {
    check(host, demo, scale, &NoProgress)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: u32, h: u32, flip: bool) -> Image {
        let mut img = Image::filled(w, h, [0, 0, 0, 255]);
        for y in 0..h {
            for x in 0..w {
                let v = if flip { 255 - (x * 255 / w) as u8 } else { (x * 255 / w) as u8 };
                img.set(x, y, [v, v, v, 255]);
            }
        }
        img
    }

    #[test]
    fn the_hash_is_stable_across_scale_and_differs_for_different_pictures() {
        let a = phash(&gradient(360, 240, false));
        assert_eq!(a, phash(&gradient(360, 240, false)));
        let b = phash(&gradient(1080, 720, false));
        assert!(hamming(&a, &b) <= 2, "{a} {b}");
        let c = phash(&gradient(360, 240, true));
        assert!(hamming(&a, &c) > PHASH_THRESHOLD, "{a} {c}");
        assert_eq!(hamming("zz", &a), 64);
        // A small change (a button label) in a busy page stays under the bar.
        let mut d = gradient(360, 240, false);
        for y in 100..110 {
            for x in 20..40 {
                d.set(x, y, [255, 255, 255, 255]);
            }
        }
        assert!(hamming(&a, &phash(&d)) <= PHASH_THRESHOLD);
    }
}
