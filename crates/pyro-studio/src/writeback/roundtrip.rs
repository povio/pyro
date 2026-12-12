//! The round trip of Apply to code: write the files, format them, wait for the dev server's HMR to
//! reach the page, drop the session's overrides of the written changes (so the page is not
//! double-styled) and check that what the page shows without them equals what the overrides gave.
//! When HMR does not arrive in time, or a value differs, the overrides stay and it is reported.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::adapter::Options;
use super::tailwind::{parse_color, px_of};
use super::{format_files, plan, FormatReport, WritePlan};
use crate::edit::{Change, EditIntent, EditSession};
use crate::engine::Engine;

#[derive(Clone, Debug)]
pub struct Verified {
    pub change: u64,
    pub ok: bool,
    /// What the override showed before the write.
    pub expected: Option<String>,
    /// What the page shows after HMR, without the override.
    pub actual: Option<String>,
}

pub struct Outcome {
    pub plan: WritePlan,
    pub written: Vec<PathBuf>,
    pub format: FormatReport,
    /// The page took the new source (HMR or reload) within the timeout.
    pub hmr: bool,
    pub verified: Vec<Verified>,
    /// Changes whose overrides are still live (HMR did not arrive, or the value differed).
    pub kept: Vec<u64>,
    pub error: Option<String>,
}

/// The page's render stamp: it moves whenever the DOM or styles change, which after the write
/// is HMR (a re-render, a swapped stylesheet) or a reload. The session's own overrides were
/// applied before the stamp was first read.
fn count(engine: &Engine, frame: crate::engine::FrameId) -> i64 {
    engine.generation(frame).map_or(-2, |g| g as i64)
}

pub fn apply(session: &Mutex<EditSession>, engine: &Engine, root: &Path, opts: &Options, timeout: Duration) -> Outcome {
    let lock = || session.lock().unwrap_or_else(|e| e.into_inner());
    let (changes, frames) = {
        let s = lock();
        (s.pending(), s.frames().to_vec())
    };
    let the_plan = plan(&changes, root, opts);
    let mut out = Outcome { plan: the_plan.clone(), written: vec![], format: FormatReport::default(), hmr: false, verified: vec![], kept: vec![], error: None };
    let ids = the_plan.written();
    if ids.is_empty() {
        return out;
    }
    let Some(&frame) = frames.first() else {
        out.error = Some("no frame is open".into());
        return out;
    };
    // What the overrides show now, and the page's HMR counter.
    let expected = lock().read_back(engine, &ids).unwrap_or_default();
    let before = count(engine, frame);

    match the_plan.apply() {
        Ok(files) => out.written = files,
        Err(e) => {
            out.error = Some(e);
            out.kept = ids;
            return out;
        }
    }
    out.format = format_files(root, &out.written);

    // Wait for the page to take the source, then for it to be quiet.
    let start = Instant::now();
    let mut last = (before, Instant::now());
    let mut moved = false;
    // A text-only edit changes nothing the render stamp can see: the override already put the new
    // text in the DOM, so HMR re-rendering to the same text moves nothing. For those, look at
    // the element itself: drop the overrides now and then, and when the page shows the written
    // value without them, the page has the source.
    let text_only = !ids.is_empty() && ids.iter().all(|id| changes.iter().find(|c| c.id == *id).is_some_and(|c| matches!(c.intent, EditIntent::SetText { .. })));
    let mut last_probe = Instant::now();
    while start.elapsed() < timeout {
        std::thread::sleep(Duration::from_millis(100));
        if text_only && !moved && last_probe.elapsed() > Duration::from_millis(800) {
            last_probe = Instant::now();
            let mut s = lock();
            let _ = s.release(engine, &ids);
            let now = s.read_back(engine, &ids).unwrap_or_default();
            let all = expected.iter().all(|(id, exp)| {
                let act = now.iter().find(|n| n.0 == *id).and_then(|n| n.1.clone());
                let intent = changes.iter().find(|c| c.id == *id).map(|c| &c.intent);
                same(intent, exp.as_deref(), act.as_deref())
            });
            if !all {
                let _ = s.restore(engine, &ids);
            }
            drop(s);
            if all {
                moved = true;
                break;
            }
            last = (count(engine, frame), Instant::now());
            continue;
        }
        let n = count(engine, frame);
        if n != last.0 {
            last = (n, Instant::now());
            moved = n != before || moved;
        } else if moved && last.1.elapsed() > Duration::from_millis(600) {
            break;
        }
    }
    let _ = before;
    out.hmr = moved;
    if !moved {
        out.kept = ids;
        out.error = Some("The files are written, but the page did not take the new source in time (is the dev server running with HMR?). The overrides stay so the page still shows the edit.".into());
        return out;
    }

    // Drop the overrides and compare.
    let mut s = lock();
    let _ = s.release(engine, &ids);
    let now = s.read_back(engine, &ids).unwrap_or_default();
    let mut ok_ids = Vec::new();
    let mut bad = Vec::new();
    for (id, exp) in &expected {
        let act = now.iter().find(|n| n.0 == *id).and_then(|n| n.1.clone());
        let kind = changes.iter().find(|c| c.id == *id).map(|c| &c.intent);
        let ok = same(kind, exp.as_deref(), act.as_deref());
        out.verified.push(Verified { change: *id, ok, expected: exp.clone(), actual: act });
        if ok {
            ok_ids.push(*id);
        } else {
            bad.push(*id);
        }
    }
    s.forget(&ok_ids);
    if !bad.is_empty() {
        let _ = s.restore(engine, &bad);
    }
    out.kept = bad;
    out
}

/// Whether two page values are the same thing (colours and lengths compare by value).
pub fn same(intent: Option<&EditIntent>, a: Option<&str>, b: Option<&str>) -> bool {
    let (Some(a), Some(b)) = (a, b) else { return a == b };
    let (a, b) = (a.trim(), b.trim());
    if a == b {
        return true;
    }
    match intent {
        Some(EditIntent::SetClass { .. }) => {
            let set = |s: &str| {
                let mut v: Vec<String> = s.split_whitespace().map(str::to_string).collect();
                v.sort();
                v
            };
            set(a) == set(b)
        }
        Some(EditIntent::SetText { .. }) => a.split_whitespace().eq(b.split_whitespace()),
        _ => {
            if let (Some(x), Some(y)) = (parse_color(a), parse_color(b)) {
                return (x.r, x.g, x.b) == (y.r, y.g, y.b) && (x.a - y.a).abs() < 0.01;
            }
            if let (Some(x), Some(y)) = (px_of(a), px_of(b)) {
                return (x - y).abs() < 0.01;
            }
            if let (Ok(x), Ok(y)) = (a.parse::<f64>(), b.parse::<f64>()) {
                return (x - y).abs() < 0.001;
            }
            a.split_whitespace().eq(b.split_whitespace())
        }
    }
}

#[allow(dead_code)]
fn _types(_: &Change) {}
