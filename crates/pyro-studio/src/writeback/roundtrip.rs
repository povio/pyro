//! The round trip of Apply to code: write the files, format them, wait for the dev server's HMR to
//! reach the page, drop the session's overrides of the written changes (so the page is not
//! double-styled) and check that what the page shows without them equals what the overrides gave.
//! When HMR does not arrive in time, or a value differs, the overrides stay and it is reported.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::adapter::Options;
// Colour and length parsing live beside Tailwind's tables but compare plain CSS values.
use super::tailwind::{parse_color, px_of};
use super::{format_files, plan, FormatReport, WritePlan};
use crate::edit::{Change, EditIntent, EditSession};
use crate::host::FrameHost;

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
fn count(engine: &dyn FrameHost, frame: crate::engine::FrameId) -> i64 {
    engine.generation(frame).map_or(-2, |g| g as i64)
}

pub fn apply(session: &Mutex<EditSession>, engine: &dyn FrameHost, root: &Path, opts: &Options, timeout: Duration) -> Outcome {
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
    // What the overrides show now, and the page's HMR counter. A page that reloaded since the edit (a dev server's own
    // reload, a re-render that replaced the element) no longer carries them, and what it shows then is the original:
    // put them back first, so the value checked after the write is the edit's and not the one it replaced.
    let expected = {
        let mut s = lock();
        let plain: Vec<u64> = ids.iter().copied().filter(|id| changes.iter().find(|c| c.id == *id).is_some_and(|c| !c.intent.is_structural())).collect();
        if s.view() != crate::edit::View::Before && !plain.is_empty() {
            let _ = s.restore(engine, &plain);
        }
        s.read_back(engine, &ids).unwrap_or_default()
    };
    // Structure previews: what the page's tree looks like with them, and then without them. React
    // owns the DOM, and an update that finds nodes where it did not put them fails, so the
    // previews come off before the files are written; HMR then brings the real thing.
    let struct_ids: Vec<u64> = ids.iter().copied().filter(|id| changes.iter().find(|c| c.id == *id).is_some_and(|c| c.intent.is_structural())).collect();
    let expected_tree = if struct_ids.is_empty() { None } else { engine.query(frame, TREE_JS.to_string()).ok() };
    if !struct_ids.is_empty() {
        let _ = lock().suspend_structure(engine);
    }
    let before = count(engine, frame);

    match the_plan.apply() {
        Ok(files) => out.written = files,
        Err(e) => {
            out.error = Some(e);
            out.kept = ids;
            if !struct_ids.is_empty() {
                let _ = lock().resume_structure(engine);
            }
            return out;
        }
    }
    out.format = format_files(root, &out.written);

    // Plain files served as they are: nothing tells the page, so reload it here.
    let static_only = out.written.iter().all(|f| f.extension().is_some_and(|e| matches!(e.to_str(), Some("html" | "htm" | "css"))));
    let manual = static_only && super::detect::detect(root).reload == super::detect::Reload::None;
    let mut reloaded = false;
    if manual {
        reloaded = reload_frames(engine, &frames, timeout);
    }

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
    while !manual && start.elapsed() < timeout {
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
    // A dev server that does not reload by itself: when the files are plain HTML/CSS, reload here.
    if !moved && !manual && static_only {
        reloaded = reload_frames(engine, &frames, timeout);
    }
    let moved = moved || reloaded;
    out.hmr = moved;
    if !moved {
        if !struct_ids.is_empty() {
            let _ = lock().resume_structure(engine);
        }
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
        if struct_ids.contains(id) {
            continue;
        }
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
    if let Some(exp) = &expected_tree {
        let act = engine.query(frame, TREE_JS.to_string()).ok();
        let ok = act.as_deref().is_some_and(|a| tree_matches(exp, a));
        for id in &struct_ids {
            out.verified.push(Verified { change: *id, ok, expected: Some(exp.clone()), actual: act.clone() });
            if ok {
                ok_ids.push(*id);
            } else {
                bad.push(*id);
            }
        }
    }
    s.forget(&ok_ids);
    if !bad.is_empty() {
        let _ = s.restore(engine, &bad);
    }
    out.kept = bad;
    out
}

/// Loads each frame's page again and waits until it is ready; whether any frame was reloaded.
/// The edit session's overrides do not survive it, which is the point: what is shown is the file.
pub fn reload_frames(engine: &dyn FrameHost, frames: &[crate::engine::FrameId], timeout: Duration) -> bool {
    let mut any = false;
    let mut pending = Vec::new();
    for &f in frames {
        let Ok(url) = engine.query(f, "location.href".into()) else { continue };
        let url: String = serde_json::from_str(&url).unwrap_or_default();
        if url.is_empty() || engine.eval(f, "window.__pyroReload=1;0".into()).is_err() {
            continue;
        }
        if engine.navigate(f, url) {
            pending.push(f);
            any = true;
        }
    }
    let start = Instant::now();
    for f in pending {
        while start.elapsed() < timeout.min(Duration::from_secs(20)) {
            std::thread::sleep(Duration::from_millis(80));
            if engine.query(f, "typeof window.__pyroReload==='undefined'&&document.readyState==='complete'".into()).is_ok_and(|v| v == "true") {
                break;
            }
        }
    }
    // A moment for layout and the first paint.
    std::thread::sleep(Duration::from_millis(150));
    any
}

/// The page's element tree as `[tag, own text, [children]]`; a component placeholder is `["*"]`.
pub const TREE_JS: &str = "(function(){const w=e=>{if(e.hasAttribute('data-pyro-placeholder'))return ['*'];const t=[...e.childNodes].filter(n=>n.nodeType===3).map(n=>n.data).join('').replace(/\\s+/g,' ').trim();return [e.tagName.toLowerCase(),t,[...e.children].filter(c=>!['SCRIPT','STYLE','TEMPLATE'].includes(c.tagName)).map(w)]};return w(document.body)})()";

/// Whether the tree after HMR is the tree the preview showed (a placeholder matches any element).
pub fn tree_matches(expected: &str, actual: &str) -> bool {
    fn same(e: &serde_json::Value, a: &serde_json::Value) -> bool {
        let (Some(e), Some(a)) = (e.as_array(), a.as_array()) else { return false };
        if e.first().and_then(|t| t.as_str()) == Some("*") {
            return true;
        }
        if e.len() < 3 || a.len() < 3 || e[0] != a[0] || e[1] != a[1] {
            return false;
        }
        let (ec, ac) = (e[2].as_array(), a[2].as_array());
        match (ec, ac) {
            (Some(ec), Some(ac)) => ec.len() == ac.len() && ec.iter().zip(ac).all(|(x, y)| same(x, y)),
            _ => false,
        }
    }
    match (serde_json::from_str::<serde_json::Value>(expected), serde_json::from_str::<serde_json::Value>(actual)) {
        (Ok(e), Ok(a)) => same(&e, &a),
        _ => false,
    }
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
