//! Play a flow through real frames. Each link is played from a fresh frame of its `from` State:
//! the action is done on the element with real input (a click is a pointer down and up at the
//! element's centre, a fill is focus, select all and typing), `steps_between` run, and the page
//! reached is compared with State `to`: the route and a structural fingerprint of the screen
//! (the visible text of its elements, forms, dialogs; see `script`). A page that does not match is
//! **reported**, never accepted silently. Events go to a [`PlayListener`] so the canvas can
//! animate the walk; captures of each node (and of each step) are written when asked for.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::model::{Action, Flow, Link};
use super::record::{ask, PageIo};
use super::script::target_json;
use crate::engine::{FrameId, FrameSpec, Mouse};
use crate::review::capture::{Capturer, Image};
use crate::states::model::{Step, Target};
use crate::states::{LiveFrame, StatesCore};

/// What happens while a flow plays.
#[derive(Clone, Debug, PartialEq)]
pub enum PlayEvent {
    /// A node's State is open (the start, or the page a link reached). `link`: the link that led here.
    NodeEntered { node: String, link: Option<String>, frame: FrameId },
    /// A link's action or one of its `steps_between` ran (`index` 0 is the action).
    StepRun { link: String, index: u32, description: String, frame: FrameId },
    /// The page reached does not look like State `expected`.
    Mismatch { link: String, expected: String, detail: String },
    /// The link could not be played (the element was not found, the State is not ready ...).
    Failed { link: String, message: String },
    /// A picture was written.
    Captured { node: String, link: Option<String>, step: Option<u32>, file: String },
    Done { ok: bool },
}

pub trait PlayListener: Send + Sync {
    fn event(&self, event: PlayEvent);
}

impl<F: Fn(PlayEvent) + Send + Sync> PlayListener for F {
    fn event(&self, event: PlayEvent) {
        self(event)
    }
}

#[derive(Clone, Debug)]
pub struct PlayOptions {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    /// Frame ids from here up are used (and closed again).
    pub first_frame: FrameId,
    /// Write pictures of each node and step here (`<flow>/<nn>-<node>.png`, `<link>-step<k>.png`).
    pub capture_dir: Option<PathBuf>,
    /// Compare each page reached with its State. On by default.
    pub compare: bool,
    /// Fingerprints more alike than this (0 to 1) count as the same screen.
    pub similarity: f64,
}

impl Default for PlayOptions {
    fn default() -> Self {
        PlayOptions { width: 480, height: 360, scale: 1.0, first_frame: 9000, capture_dir: None, compare: true, similarity: 0.85 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mismatch {
    pub link: String,
    pub expected: String,
    pub detail: String,
    pub similarity: f64,
}

#[derive(Clone, Debug, Default)]
pub struct PlayReport {
    pub flow: String,
    /// Nodes entered, in order (the start first), each once.
    pub visited: Vec<String>,
    /// Links played to the end.
    pub links_played: Vec<String>,
    pub steps_run: u32,
    pub mismatches: Vec<Mismatch>,
    pub failures: Vec<(String, String)>,
    pub captures: Vec<PathBuf>,
}

impl PlayReport {
    pub fn ok(&self) -> bool {
        self.mismatches.is_empty() && self.failures.is_empty()
    }
}

/// A screen's fingerprint: its route and the set of what it shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Fingerprint {
    pub route: String,
    pub tokens: BTreeSet<String>,
}

impl Fingerprint {
    pub fn read(io: &dyn PageIo) -> Option<Fingerprint> {
        let v = ask(io, "fingerprint()");
        Some(Fingerprint { route: v.get("route")?.as_str()?.to_owned(), tokens: v.get("tokens")?.as_array()?.iter().filter_map(|t| t.as_str().map(str::to_owned)).collect() })
    }

    /// Jaccard similarity of what the two screens show.
    pub fn similarity(&self, other: &Fingerprint) -> f64 {
        let inter = self.tokens.intersection(&other.tokens).count() as f64;
        let union = self.tokens.union(&other.tokens).count() as f64;
        if union == 0.0 { 1.0 } else { inter / union }
    }

    /// Why `self` (reached) is not `expected`, or `None` when it is.
    pub fn mismatch(&self, expected: &Fingerprint, min_similarity: f64) -> Option<(String, f64)> {
        let sim = self.similarity(expected);
        let norm = |r: &str| {
            let r = r.trim_end_matches('?');
            if r.len() > 1 { r.trim_end_matches('/').to_owned() } else { r.to_owned() }
        };
        let mut why = Vec::new();
        if norm(&self.route) != norm(&expected.route) {
            why.push(format!("the page is at {} but the State is at {}", self.route, expected.route));
        }
        if sim < min_similarity {
            let only_here: Vec<&String> = self.tokens.difference(&expected.tokens).take(3).collect();
            let only_there: Vec<&String> = expected.tokens.difference(&self.tokens).take(3).collect();
            why.push(format!("it shows {:.0}% of what the State shows (extra: {only_here:?}, missing: {only_there:?})", sim * 100.0));
        }
        (!why.is_empty()).then(|| (why.join("; "), sim))
    }
}

/// An open frame of a State: a page to drive, and its pixels when the host can give them.
pub trait PlayFrame: PageIo {
    fn frame_id(&self) -> FrameId;
    /// The frame's latest pixels once it is quiet (`None`: this host does not capture).
    fn settled(&self, quiet: Duration, max: Duration) -> Option<Image>;
}

/// Where frames come from: [`CoreHost`] (a [`StatesCore`] in this process), or the UniFFI
/// `States` object's frames (`flows_ffi`), whose pixels go to the canvas.
pub trait PlayHost: Send + Sync {
    /// Opens State `state` at the size in frame `frame`; the page has painted when it returns.
    fn open(&self, state: &str, width: u32, height: u32, scale: f64, frame: FrameId) -> Result<Box<dyn PlayFrame>, String>;
}

/// Frames of a [`StatesCore`], captured by a [`Capturer`].
pub struct CoreHost(pub Arc<StatesCore>);

struct CoreFrame {
    frame: LiveFrame,
    cap: Capturer,
}

impl PageIo for CoreFrame {
    fn eval(&self, e: &str) -> Result<Value, String> {
        PageIo::eval(&self.frame, e)
    }
    fn mouse(&self, kind: Mouse, x: f64, y: f64, dx: f64, dy: f64) -> Result<(), String> {
        PageIo::mouse(&self.frame, kind, x, y, dx, dy)
    }
    fn text(&self, t: &str) -> Result<(), String> {
        PageIo::text(&self.frame, t)
    }
    fn key(&self, k: &str) -> Result<(), String> {
        PageIo::key(&self.frame, k)
    }
}

impl PlayFrame for CoreFrame {
    fn frame_id(&self) -> FrameId {
        self.frame.frame()
    }
    fn settled(&self, quiet: Duration, max: Duration) -> Option<Image> {
        self.cap.settled(quiet, max)
    }
}

impl PlayHost for CoreHost {
    fn open(&self, state: &str, width: u32, height: u32, scale: f64, frame: FrameId) -> Result<Box<dyn PlayFrame>, String> {
        let cap = Capturer::new();
        let spec = FrameSpec { url: String::new(), width, height, scale, mobile: false };
        let live = self.0.open(state, spec, frame, 0.0, Box::new(cap.clone()))?;
        if !cap.wait_after(0, Duration::from_secs(20)) {
            return Err(format!("State {state:?} did not paint"));
        }
        Ok(Box::new(CoreFrame { frame: live, cap }))
    }
}

fn open(host: &dyn PlayHost, state: &str, opts: &PlayOptions, id: FrameId) -> Result<Box<dyn PlayFrame>, String> {
    let f = host.open(state, opts.width, opts.height, opts.scale, id)?;
    let _ = ask(f.as_ref(), "install()");
    Ok(f)
}

/// Waits until the page has no request in flight for 120 ms (at most `max`).
pub fn wait_idle(io: &dyn PageIo, max: Duration) {
    let end = Instant::now() + max;
    let mut quiet_since: Option<Instant> = None;
    loop {
        let idle = ask(io, "idle()").as_bool().unwrap_or(true);
        let now = Instant::now();
        if idle {
            let since = *quiet_since.get_or_insert(now);
            if now.duration_since(since) >= Duration::from_millis(120) {
                return;
            }
        } else {
            quiet_since = None;
        }
        if now >= end {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn center(io: &dyn PageIo, t: &Target) -> Result<(f64, f64), String> {
    let v = ask(io, &format!("center({})", target_json(t)));
    match (v.get("x").and_then(Value::as_f64), v.get("y").and_then(Value::as_f64)) {
        (Some(x), Some(y)) => Ok((x, y)),
        _ => Err(format!("no element {}", serde_json::to_string(t).unwrap_or_default())),
    }
}

fn click(io: &dyn PageIo, t: &Target) -> Result<(), String> {
    let (x, y) = center(io, t)?;
    io.mouse(Mouse::Move, x, y, 0.0, 0.0)?;
    io.mouse(Mouse::Down, x, y, 0.0, 0.0)?;
    io.mouse(Mouse::Up, x, y, 0.0, 0.0)
}

fn focus(io: &dyn PageIo, t: &Target, select: bool) -> Result<(), String> {
    match ask(io, &format!("focus({}, {select})", target_json(t))).as_bool() {
        Some(true) => Ok(()),
        _ => click(io, t),
    }
}

/// Does what `action` says at `target` (`value`: the key or the text).
pub fn act(io: &dyn PageIo, action: Action, target: &Target, value: Option<&str>) -> Result<(), String> {
    match action {
        Action::Click => click(io, target),
        Action::Hover => {
            let (x, y) = center(io, target)?;
            io.mouse(Mouse::Move, x, y, 0.0, 0.0)
        }
        Action::Check | Action::Uncheck => {
            let want = action == Action::Check;
            let is = ask(io, &format!("isChecked({})", target_json(target)));
            if is.as_bool() == Some(want) {
                return Ok(());
            }
            click(io, target)
        }
        Action::Fill => {
            focus(io, target, true)?;
            io.text(value.unwrap_or(""))
        }
        Action::Press => {
            focus(io, target, false)?;
            io.key(value.unwrap_or("Enter"))
        }
        Action::Submit => {
            focus(io, target, false)?;
            io.key("Enter")
        }
    }
}

/// Runs one step of a State or a link.
pub fn run_step(io: &dyn PageIo, step: &Step) -> Result<(), String> {
    match step {
        Step::Click { target } => act(io, Action::Click, target, None),
        Step::Hover { target } => act(io, Action::Hover, target, None),
        Step::Fill { target, value } => act(io, Action::Fill, target, Some(value)),
        Step::Check { target } => act(io, Action::Check, target, None),
        Step::Uncheck { target } => act(io, Action::Uncheck, target, None),
        Step::Press { key, target: Some(t) } => act(io, Action::Press, t, Some(key)),
        Step::Press { key, target: None } => io.key(key),
        Step::Type { text } => io.text(text),
        Step::Wait { target: Some(t), .. } => {
            let end = Instant::now() + Duration::from_secs(10);
            while !ask(io, &format!("visible({})", target_json(t))).as_bool().unwrap_or(false) {
                if Instant::now() > end {
                    return Err(format!("{} did not show up", step.describe()));
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Ok(())
        }
        Step::Wait { ms: Some(ms), .. } => {
            std::thread::sleep(Duration::from_millis(u64::from(*ms)));
            Ok(())
        }
        Step::Wait { .. } => {
            wait_idle(io, Duration::from_secs(3));
            Ok(())
        }
        Step::Goto { route } => {
            let js = format!("(() => {{ location.href = {}; return true; }})()", Value::String(route.clone()));
            io.eval(&js).map(|_| ())?;
            std::thread::sleep(Duration::from_millis(300));
            wait_idle(io, Duration::from_secs(3));
            let _ = ask(io, "install()");
            Ok(())
        }
    }
}

struct Run<'a> {
    host: &'a dyn PlayHost,
    flow: &'a Flow,
    opts: &'a PlayOptions,
    listener: &'a dyn PlayListener,
    frames: AtomicU32,
    report: PlayReport,
    shots: u32,
    expected: HashMap<String, Option<Fingerprint>>,
    captured_nodes: BTreeSet<String>,
}

impl Run<'_> {
    fn id(&self) -> FrameId {
        self.frames.fetch_add(1, Ordering::SeqCst)
    }

    fn emit(&self, e: PlayEvent) {
        self.listener.event(e);
    }

    fn shot(&mut self, f: &dyn PlayFrame, node: &str, link: Option<&str>, step: Option<u32>) {
        let Some(dir) = &self.opts.capture_dir else { return };
        let Some(img) = f.settled(Duration::from_millis(120), Duration::from_secs(2)) else { return };
        let dir = dir.join(&self.flow.id);
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        self.shots += 1;
        let name = match (link, step) {
            (Some(l), Some(k)) => format!("{:02}-{l}-step{k}.png", self.shots),
            _ => format!("{:02}-{node}.png", self.shots),
        };
        let path = dir.join(&name);
        if std::fs::write(&path, img.to_png()).is_ok() {
            self.report.captures.push(path.clone());
            self.emit(PlayEvent::Captured { node: node.to_owned(), link: link.map(str::to_owned), step, file: path.to_string_lossy().into_owned() });
        }
    }

    /// The fingerprint of State `state`, opened on its own (read once per run).
    fn expected(&mut self, state: &str) -> Option<Fingerprint> {
        if let Some(f) = self.expected.get(state) {
            return f.clone();
        }
        let id = self.id();
        let fp = open(self.host, state, self.opts, id).ok().and_then(|o| {
            std::thread::sleep(Duration::from_millis(150));
            wait_idle(o.as_ref(), Duration::from_secs(3));
            Fingerprint::read(o.as_ref())
        });
        self.expected.insert(state.to_owned(), fp.clone());
        fp
    }

    fn enter(&mut self, node: &str, link: Option<&str>, frame: FrameId) {
        if !self.report.visited.iter().any(|n| n == node) {
            self.report.visited.push(node.to_owned());
        }
        self.emit(PlayEvent::NodeEntered { node: node.to_owned(), link: link.map(str::to_owned), frame });
    }

    fn play_link(&mut self, link: &Link) {
        let id = self.id();
        let o = match open(self.host, &link.from, self.opts, id) {
            Ok(o) => o,
            Err(e) => return self.fail(link, e),
        };
        wait_idle(o.as_ref(), Duration::from_secs(3));
        let mut index = 0;
        let mut go = |run: &mut Run, o: &Box<dyn PlayFrame>, what: String, f: &dyn Fn() -> Result<(), String>| -> Result<(), String> {
            f()?;
            run.report.steps_run += 1;
            run.emit(PlayEvent::StepRun { link: link.id.clone(), index, description: what, frame: o.frame_id() });
            wait_idle(o.as_ref(), Duration::from_secs(3));
            run.shot(o.as_ref(), &link.to, Some(&link.id), Some(index));
            index += 1;
            Ok(())
        };
        let r = go(self, &o, link.describe(), &|| act(o.as_ref(), link.action, &link.element, link.value.as_deref()));
        if let Err(e) = r {
            return self.fail(link, e);
        }
        for s in &link.steps_between {
            if let Err(e) = go(self, &o, s.describe(), &|| run_step(o.as_ref(), s)) {
                return self.fail(link, e);
            }
        }
        // Let the screen settle, then compare it with the State the link says it leads to.
        std::thread::sleep(Duration::from_millis(100));
        wait_idle(o.as_ref(), Duration::from_secs(3));
        if self.opts.compare {
            let reached = Fingerprint::read(o.as_ref());
            match (reached, self.expected(&link.to)) {
                (Some(r), Some(e)) => {
                    if let Some((detail, similarity)) = r.mismatch(&e, self.opts.similarity) {
                        self.report.mismatches.push(Mismatch { link: link.id.clone(), expected: link.to.clone(), detail: detail.clone(), similarity });
                        self.emit(PlayEvent::Mismatch { link: link.id.clone(), expected: link.to.clone(), detail });
                    }
                }
                (_, None) => {
                    let detail = format!("State {:?} could not be opened to compare with", link.to);
                    self.report.mismatches.push(Mismatch { link: link.id.clone(), expected: link.to.clone(), detail: detail.clone(), similarity: 0.0 });
                    self.emit(PlayEvent::Mismatch { link: link.id.clone(), expected: link.to.clone(), detail });
                }
                (None, _) => return self.fail(link, "the page could not be read after the action".into()),
            }
        }
        self.report.links_played.push(link.id.clone());
        self.enter(&link.to, Some(&link.id), o.frame_id());
        if self.captured_nodes.insert(link.to.clone()) {
            self.shot(o.as_ref(), &link.to, None, None);
        }
    }

    fn fail(&mut self, link: &Link, message: String) {
        self.report.failures.push((link.id.clone(), message.clone()));
        self.emit(PlayEvent::Failed { link: link.id.clone(), message });
    }
}

/// Plays `flow`: opens the start State, then every link reachable from it, breadth first.
pub fn play(host: &dyn PlayHost, flow: &Flow, opts: &PlayOptions, listener: &dyn PlayListener) -> Result<PlayReport, String> {
    if flow.start.is_empty() || !flow.has_node(&flow.start) {
        return Err("the flow has no start".into());
    }
    let mut run = Run { host, flow, opts, listener, frames: AtomicU32::new(opts.first_frame), report: PlayReport { flow: flow.id.clone(), ..PlayReport::default() }, shots: 0, expected: HashMap::new(), captured_nodes: BTreeSet::new() };
    run.enter(&flow.start, None, opts.first_frame);
    let start_id = run.id();
    match open(host, &flow.start, opts, start_id) {
        Ok(o) => {
            wait_idle(o.as_ref(), Duration::from_secs(3));
            run.captured_nodes.insert(flow.start.clone());
            run.shot(o.as_ref(), &flow.start, None, None);
        }
        Err(e) => {
            run.report.failures.push((String::new(), e.clone()));
            run.emit(PlayEvent::Failed { link: String::new(), message: e });
        }
    }
    let order = flow.reachable();
    for node in &order {
        for link in flow.out(node) {
            run.play_link(link);
        }
    }
    let ok = run.report.ok();
    run.emit(PlayEvent::Done { ok });
    Ok(run.report)
}

/// The `Wait`-style helper for tests and callers: the step list of a link (action first).
pub fn link_steps(link: &Link) -> Vec<Step> {
    let t = link.element.clone();
    let first = match link.action {
        Action::Click => Step::Click { target: t },
        Action::Hover => Step::Hover { target: t },
        Action::Check => Step::Check { target: t },
        Action::Uncheck => Step::Uncheck { target: t },
        Action::Fill => Step::Fill { target: t, value: link.value.clone().unwrap_or_default() },
        Action::Press => Step::Press { key: link.value.clone().unwrap_or_else(|| "Enter".into()), target: Some(t) },
        Action::Submit => Step::Press { key: "Enter".into(), target: Some(t) },
    };
    std::iter::once(first).chain(link.steps_between.iter().cloned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(route: &str, tokens: &[&str]) -> Fingerprint {
        Fingerprint { route: route.into(), tokens: tokens.iter().map(|s| s.to_string()).collect() }
    }

    #[test]
    fn fingerprints_compare_route_and_content() {
        let home = fp("/", &["h1|Pandas", "button|Add", "li|Panda", "li|Red panda"]);
        assert!(home.mismatch(&home.clone(), 0.85).is_none());
        // A trailing slash is the same route.
        assert!(fp("/about/", &["a"]).mismatch(&fp("/about", &["a"]), 0.85).is_none());
        let about = fp("/about", &["h1|About", "a|Home"]);
        let (why, sim) = about.mismatch(&home, 0.85).unwrap();
        assert!(why.contains("/about") && why.contains("shows 0%"), "{why}");
        assert_eq!(sim, 0.0);
        // Same route, one extra thing (a dialog): below the bar.
        let with_dialog = fp("/", &["h1|Pandas", "button|Add", "li|Panda", "li|Red panda", "dialog|Add item", "button|Save"]);
        assert!(with_dialog.mismatch(&home, 0.85).is_some());
        assert!(with_dialog.mismatch(&home, 0.5).is_none());
    }

    #[test]
    fn a_link_is_its_action_then_its_steps() {
        let l = Link {
            id: "x".into(),
            from: "a".into(),
            to: "b".into(),
            element: Target { label: Some("Name".into()), ..Target::default() },
            action: Action::Submit,
            steps_between: vec![Step::Wait { target: None, ms: None }],
            ..Link::default()
        };
        let s = link_steps(&l);
        assert_eq!(s.len(), 2);
        assert!(matches!(&s[0], Step::Press { key, target: Some(_) } if key == "Enter"));
    }
}
