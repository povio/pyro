//! One set of frames of both kinds: [`Host`] is the [`FrameHost`] the inspector, the edit
//! session, structure edits and write-back talk to. It sends a frame id to the in-process
//! [`Engine`] (a **Live** frame) or, when the id is in the [`Remotes`] registry, over CDP to the
//! fork the frame shows (a **State** frame, `states::LiveFrame`).
//!
//! The registry is how `Studio` (Live frames, edits) and `States` (State frames) know of each
//! other: `States::open_frame` registers its frame, `close_frame` and `shutdown` remove it, and
//! `Studio` reads the registry. Both default to [`Remotes::shared`], one registry per process,
//! so no call changes for the Swift side; a test (or an app with several workspaces) can make
//! its own with [`Remotes::new`].
//!
//! How a State frame answers, so that the same scripts work as on a Live frame:
//! * `query`/`eval`/`eval_many`: one `Runtime.evaluate` with `returnByValue` per frame (frames
//!   in parallel). A query first waits for the frame an earlier edit caused to be painted
//!   (at most 100 ms): a layout question before the paint would make the fork paint the whole
//!   viewport instead of the dirty tile.
//! * `hit_test`, `rect`: page script (`elementFromPoint`, `getBoundingClientRect`), one call.
//! * `generation`: a `MutationObserver` counter the first call installs in the page (plus a
//!   token of the page's window, so a reload moves it).
//! * `force`: hover and active are `Input.dispatchMouseEvent` at the element's centre, focus is
//!   `focus()` in page script; `set_scheme` is `Emulation.setEmulatedMedia`.
//! * `render_stats`: counted from the fork's `Pyro.screencastFrame` events.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use serde::Deserialize;

use crate::engine::{Engine, FrameId, Forced, Hit, Mouse, RenderStats};
use crate::host::{FrameHost, RectTuple};
use crate::states::LiveFrame;

/// Where a frame's "before" pixels (the surface it showed before the session's first edit) are
/// kept: the object that makes the frame's surfaces.
pub trait Holder: Send + Sync {
    /// Keeps the surface the frame shows now out of the rotation; whether there was one.
    fn hold(&self, frame: FrameId) -> bool;
    /// `(frame, IOSurfaceRef)` of what is held.
    fn held(&self) -> Vec<(FrameId, u64)>;
    /// Lets go of the held surfaces of `frame`.
    fn release(&self, frame: FrameId);
}

#[derive(Clone)]
pub struct Remote {
    pub frame: Arc<LiveFrame>,
    pub holder: Option<Arc<dyn Holder>>,
}

/// The State frames that are open, by frame id.
#[derive(Default)]
pub struct Remotes {
    map: RwLock<HashMap<FrameId, Remote>>,
    /// Frames opened or reset since the edit session last looked: they need the pending overrides.
    fresh: Mutex<Vec<FrameId>>,
}

impl Remotes {
    pub fn new() -> Arc<Remotes> {
        Arc::default()
    }

    /// The registry of this process: what `Studio::new` and `States::new` use.
    pub fn shared() -> Arc<Remotes> {
        static SHARED: OnceLock<Arc<Remotes>> = OnceLock::new();
        SHARED.get_or_init(Remotes::new).clone()
    }

    /// Makes `frame` known as State frame `id` (and fresh: it gets the session's overrides).
    pub fn register(&self, id: FrameId, frame: Arc<LiveFrame>, holder: Option<Arc<dyn Holder>>) {
        self.map.write().unwrap_or_else(|e| e.into_inner()).insert(id, Remote { frame, holder });
        self.mark_fresh(id);
    }

    pub fn unregister(&self, id: FrameId) {
        self.map.write().unwrap_or_else(|e| e.into_inner()).remove(&id);
        self.fresh.lock().unwrap_or_else(|e| e.into_inner()).retain(|f| *f != id);
    }

    pub fn clear(&self) {
        self.map.write().unwrap_or_else(|e| e.into_inner()).clear();
        self.fresh.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn get(&self, id: FrameId) -> Option<Remote> {
        self.map.read().unwrap_or_else(|e| e.into_inner()).get(&id).cloned()
    }

    pub fn contains(&self, id: FrameId) -> bool {
        self.map.read().unwrap_or_else(|e| e.into_inner()).contains_key(&id)
    }

    /// Ids of the open State frames, ascending.
    pub fn ids(&self) -> Vec<FrameId> {
        let mut v: Vec<FrameId> = self.map.read().unwrap_or_else(|e| e.into_inner()).keys().copied().collect();
        v.sort_unstable();
        v
    }

    pub fn all(&self) -> Vec<(FrameId, Remote)> {
        let mut v: Vec<(FrameId, Remote)> = self.map.read().unwrap_or_else(|e| e.into_inner()).iter().map(|(k, v)| (*k, v.clone())).collect();
        v.sort_by_key(|x| x.0);
        v
    }

    /// The frame was opened or reset (a fresh fork): the session puts its overrides back.
    pub fn mark_fresh(&self, id: FrameId) {
        let mut f = self.fresh.lock().unwrap_or_else(|e| e.into_inner());
        if !f.contains(&id) {
            f.push(id);
        }
    }

    pub fn take_fresh(&self) -> Vec<FrameId> {
        std::mem::take(&mut *self.fresh.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Live frames in an [`Engine`], State frames in a [`Remotes`] registry.
pub struct Host {
    pub engine: Engine,
    pub remotes: Arc<Remotes>,
}

impl Host {
    pub fn new(engine: Engine, remotes: Arc<Remotes>) -> Host {
        Host { engine, remotes }
    }

    fn remote(&self, frame: FrameId) -> Option<Arc<LiveFrame>> {
        self.remotes.get(frame).map(|r| r.frame)
    }
}

const HIT_JS: &str = "(function(x,y){const el=document.elementFromPoint(x,y);if(!el)return null;const p=[];let n=el,src=null;while(n.parentElement){if(src===null&&n.hasAttribute('data-pyro-src'))src=n.getAttribute('data-pyro-src');p.push(Array.prototype.indexOf.call(n.parentElement.children,n));n=n.parentElement}if(src===null&&n.hasAttribute('data-pyro-src'))src=n.getAttribute('data-pyro-src');const r=el.getBoundingClientRect();return{tag:el.tagName.toLowerCase(),id:el.getAttribute('id')||'',classes:el.getAttribute('class')||'',rect:[r.x,r.y,r.width,r.height],path:p.reverse(),source:src}})";

const RESOLVE_JS: &str = "let e=document.documentElement;for(const i of p){e=e&&e.children[i]}if(!e)return null;";

const GENERATION_JS: &str = "(function(){let G=window.__pyroGen;if(!G){G=window.__pyroGen={tok:Math.floor(Math.random()*1048576),n:0,o:null};G.o=new MutationObserver(r=>{G.n+=r.length});G.o.observe(document,{subtree:true,childList:true,attributes:true,characterData:true})}G.n+=G.o.takeRecords().length;return G.tok*1073741824+G.n})()";

#[derive(Deserialize)]
struct RawHit {
    tag: String,
    id: String,
    classes: String,
    rect: [f64; 4],
    path: Vec<u32>,
    source: Option<String>,
}

fn json_arg<T: serde::Serialize + ?Sized>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

impl FrameHost for Host {
    fn query(&self, frame: FrameId, source: String) -> Result<String, String> {
        match self.remote(frame) {
            Some(r) => r.query_json(&source),
            None => self.engine.query(frame, source),
        }
    }

    fn eval(&self, frame: FrameId, source: String) -> Result<String, String> {
        match self.remote(frame) {
            Some(r) => r.edit_json(&source),
            None => self.engine.eval(frame, source),
        }
    }

    fn eval_many(&self, frames: Vec<FrameId>, source: String) -> Vec<Result<String, String>> {
        let remotes: Vec<Option<Arc<LiveFrame>>> = frames.iter().map(|f| self.remote(*f)).collect();
        if remotes.iter().all(Option::is_none) {
            return self.engine.eval_many(frames, source);
        }
        let live: Vec<FrameId> = frames.iter().zip(&remotes).filter(|(_, r)| r.is_none()).map(|(f, _)| *f).collect();
        let mut out: Vec<Option<Result<String, String>>> = vec![None; frames.len()];
        std::thread::scope(|s| {
            // Each fork on a thread of its own: they answer at the same time.
            let handles: Vec<_> = remotes
                .iter()
                .enumerate()
                .filter_map(|(i, r)| r.as_ref().map(|r| (i, r)))
                .map(|(i, r)| {
                    let source = &source;
                    (i, s.spawn(move || r.edit_json(source)))
                })
                .collect();
            if !live.is_empty() {
                let mut answers = self.engine.eval_many(live, source.clone()).into_iter();
                for (i, r) in remotes.iter().enumerate() {
                    if r.is_none() {
                        out[i] = Some(answers.next().unwrap_or_else(|| Err("the engine stopped".into())));
                    }
                }
            }
            for (i, h) in handles {
                out[i] = Some(h.join().unwrap_or_else(|_| Err("the frame's thread panicked".into())));
            }
        });
        out.into_iter().map(|o| o.unwrap_or_else(|| Err("no answer".into()))).collect()
    }

    fn hit_test(&self, frame: FrameId, x: f64, y: f64) -> Option<Hit> {
        let Some(r) = self.remote(frame) else { return self.engine.hit_test(frame, x, y) };
        let json = r.query_json(&format!("{HIT_JS}({x},{y})")).ok()?;
        let h: RawHit = serde_json::from_str::<Option<RawHit>>(&json).ok()??;
        Some(Hit { tag: h.tag, id: h.id, classes: h.classes, rect: (h.rect[0], h.rect[1], h.rect[2], h.rect[3]), path: h.path, source: h.source })
    }

    fn rect(&self, frame: FrameId, path: Vec<u32>) -> Option<RectTuple> {
        let Some(r) = self.remote(frame) else { return self.engine.rect(frame, path) };
        let script = format!("(function(p){{{RESOLVE_JS}const r=e.getBoundingClientRect();return [r.x,r.y,r.width,r.height]}})({})", json_arg(&path));
        let v: Option<[f64; 4]> = serde_json::from_str(&r.query_json(&script).ok()?).ok()?;
        v.map(|v| (v[0], v[1], v[2], v[3]))
    }

    fn generation(&self, frame: FrameId) -> Option<u64> {
        let Some(r) = self.remote(frame) else { return self.engine.generation(frame) };
        // Not a question about the layout: no wait for pending paints.
        r.query_json_now(GENERATION_JS).ok()?.parse::<f64>().ok().map(|n| n as u64)
    }

    fn force(&self, frame: FrameId, path: Vec<u32>, state: Forced) -> bool {
        let Some(r) = self.remote(frame) else { return self.engine.force(frame, path, state) };
        let focus = |visible: bool| {
            format!(
                "(function(p){{let e=document.documentElement;for(const i of p){{e=e&&e.children[i]}}if(!e||!e.focus)return 0;e.focus({{focusVisible:{visible}}});return document.activeElement===e?1:0}})({})",
                json_arg(&path)
            )
        };
        match state {
            Forced::None => {
                let (w, h) = r.viewport();
                let (x, y) = (f64::from(w) - 1.0, f64::from(h) - 1.0);
                if r.pressed.swap(false, Ordering::Relaxed) {
                    let _ = r.pointer(Mouse::Up, x, y);
                }
                let _ = r.pointer(Mouse::Move, x, y);
                let _ = r.edit_json("(function(){const a=document.activeElement;if(a&&a!==document.body&&a.blur)a.blur();return 1})()");
                true
            }
            Forced::Hover | Forced::Active => {
                let script = format!("(function(p){{{RESOLVE_JS}const r=e.getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2]}})({})", json_arg(&path));
                let Some(c) = r.query_json(&script).ok().and_then(|j| serde_json::from_str::<Option<[f64; 2]>>(&j).ok().flatten()) else { return false };
                let _ = r.pointer(Mouse::Move, c[0], c[1]);
                if state == Forced::Active {
                    r.pressed.store(true, Ordering::Relaxed);
                    let _ = r.pointer(Mouse::Down, c[0], c[1]);
                }
                true
            }
            Forced::Focus | Forced::FocusVisible => r.edit_json(&focus(state == Forced::FocusVisible)).is_ok_and(|v| v == "1"),
        }
    }

    fn set_scheme(&self, frame: FrameId, dark: bool) {
        match self.remote(frame) {
            Some(r) => {
                let _ = r.set_scheme(dark);
            }
            None => self.engine.set_scheme(frame, dark),
        }
    }

    fn render_stats(&self, frame: FrameId) -> Option<RenderStats> {
        match self.remote(frame) {
            Some(r) => r.render_stats(),
            None => self.engine.render_stats(frame),
        }
    }

    fn flush(&self, frame: FrameId) {
        match self.remote(frame) {
            Some(r) => r.flush(),
            None => self.engine.flush(),
        }
    }

    fn navigate(&self, frame: FrameId, url: String) -> bool {
        // A State frame runs in another process and has its route: only a live frame loads a URL.
        self.remote(frame).is_none() && FrameHost::navigate(&self.engine, frame, url)
    }
}
