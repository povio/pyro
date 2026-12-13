//! The `states.*` messages: a project's States (the core's `StatesCore`) over the daemon protocol,
//! and frames that show them.
//!
//! A frame showing a State is a page in the workspace's fork server (`pyro serve --fork`). It is
//! registered in the host's `Remotes`, next to the engine's live frames, so hover, select,
//! inspect, layers and edits reach it through the same `FrameHost` the live frames use. Its ids
//! come from a range of their own (`STATE_FRAME_BASE` and up), so they never meet the engine's.
//! Showing another State (or the live page) in a frame closes it and opens the new one in its
//! place: the frame id changes, and every client hears of it (`framesChanged`).
//!
//! The core's work that takes long (building a State, forking a page) runs on a thread of its
//! own: a connection's reader must keep acknowledging tiles meanwhile.

use std::sync::{Arc, Weak};

use serde_json::{json, Value};

use super::hub::{Conn, Hub, HubSink};
use super::server::{close_one, fail, frame_infos, frame_of, reply, FrameInfo, Inner};
use crate::engine::{FrameId, FrameSpec};
use crate::states::model::State;
use crate::states::{Phase, ServerPhase, ServerStatus, StateStatus, StatesCore, StatesListener};

/// State frames count up from here; the engine's count up from 1.
pub(super) const STATE_FRAME_BASE: u32 = 1_000_000;

/// Tells every connected client what the core reports. Called on the core's threads.
struct Announcer {
    hub: Arc<Hub>,
    core: Weak<StatesCore>,
}

impl StatesListener for Announcer {
    fn states_changed(&self, ids: Vec<String>) {
        let states: Vec<Value> = self.core.upgrade().map(|c| c.list().iter().map(summary).collect()).unwrap_or_default();
        self.hub.broadcast(&json!({"type": "states.changed", "ids": ids, "states": states}).to_string());
    }
    fn status_changed(&self, status: StateStatus) {
        self.hub.broadcast(&json!({"type": "states.status", "status": status_json(&status)}).to_string());
    }
    fn server_changed(&self, status: ServerStatus) {
        self.hub.broadcast(&json!({"type": "states.server", "server": server_json(&status)}).to_string());
    }
}

fn summary(s: &State) -> Value {
    serde_json::to_value(s.summary()).unwrap_or(Value::Null)
}

fn status_json(s: &StateStatus) -> Value {
    let phase = match s.phase {
        Phase::Building => "building",
        Phase::Ready => "ready",
        Phase::Failed => "failed",
    };
    json!({"id": s.id, "phase": phase, "message": s.message, "part": s.part, "buildMs": s.build_ms, "cached": s.cached, "hash": s.hash})
}

fn server_json(s: &ServerStatus) -> Value {
    let phase = match s.phase {
        ServerPhase::Stopped => "stopped",
        ServerPhase::Starting => "starting",
        ServerPhase::Running => "running",
        ServerPhase::Failed => "failed",
    };
    json!({"phase": phase, "appUrl": s.app_url, "pid": s.pid, "message": s.message, "starts": s.starts})
}

/// The core of the open project, made on first use.
fn core(inner: &Arc<Inner>) -> Result<Arc<StatesCore>, String> {
    let mut g = inner.states.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = g.as_ref() {
        return Ok(c.clone());
    }
    let (root, dev_url) = inner
        .project
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|p| (p.root.clone(), p.dev_url.clone()))
        .ok_or("Open a project first, so Space knows where its States are.")?;
    let c = StatesCore::new(&root, inner.cfg.pyro.clone());
    c.set_app_url(dev_url.as_deref());
    c.set_listener(Some(Arc::new(Announcer { hub: inner.hub.clone(), core: Arc::downgrade(&c) })));
    *g = Some(c.clone());
    Ok(c)
}

/// Another project was opened: the old one's States and the frames that show them go.
pub(super) fn project_changed(inner: &Arc<Inner>) {
    let old = inner.states.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(old) = old else { return };
    close_state_frames(inner);
    old.shutdown();
    inner.hub.broadcast(&json!({"type": "states.changed", "ids": [], "states": [], "reset": true}).to_string());
    inner.hub.broadcast(&json!({"type": "framesChanged", "frameInfos": frame_infos(inner), "replaced": []}).to_string());
}

/// The app's source changed (saved to source): the next build starts from a fresh load of the app.
pub(super) fn app_changed(inner: &Inner) {
    if let Some(c) = inner.states.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        c.bump_generation();
    }
}

/// States may have changed on disk: the core tells its listener when they did.
pub(super) fn rescan(inner: &Inner) {
    let core = inner.states.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(c) = core {
        c.rescan();
    }
}

/// The daemon stops: State frames close and the fork server with them.
pub(super) fn shutdown(inner: &Inner) {
    let core = inner.states.lock().unwrap_or_else(|e| e.into_inner()).take();
    close_state_frames(inner);
    if let Some(c) = core {
        c.shutdown();
    }
}

fn close_state_frames(inner: &Inner) {
    for f in inner.host.remotes.ids() {
        close_one(inner, f);
    }
}

fn frames_showing(inner: &Inner, state: &str) -> Vec<FrameId> {
    let infos = inner.infos.lock().unwrap_or_else(|e| e.into_inner());
    let mut v: Vec<FrameId> = infos.iter().filter(|(_, i)| i.state.as_deref() == Some(state)).map(|(f, _)| *f).collect();
    v.sort_unstable();
    v
}

fn list_json(inner: &Inner, core: &StatesCore, kind: &str) -> Value {
    let states = core.list();
    let statuses: Vec<Value> = states.iter().filter_map(|s| core.status(&s.id)).map(|s| status_json(&s)).collect();
    let frames: Vec<Value> = {
        let live = inner.live.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let infos = inner.infos.lock().unwrap_or_else(|e| e.into_inner());
        live.iter().filter_map(|f| infos.get(f).map(|i| json!({"frame": f, "state": i.state}))).collect()
    };
    json!({"type": kind, "states": states.iter().map(summary).collect::<Vec<_>>(), "statuses": statuses, "frames": frames, "server": server_json(&core.server_status())})
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.into()).spawn(f);
}

pub(super) fn handle(inner: &Arc<Inner>, conn: &Arc<Conn>, v: &Value) {
    let kind = v["type"].as_str().unwrap_or("");
    let core = match core(inner) {
        Ok(c) => c,
        Err(e) => return fail(conn, v, &e),
    };
    let text = |key: &str| v[key].as_str().map(str::to_owned);
    match kind {
        "states.list" => reply(conn, v, list_json(inner, &core, "states.list")),
        "states.get" => {
            let Some(id) = text("id") else { return fail(conn, v, "id required") };
            let got = if v["resolved"].as_bool().unwrap_or(false) { core.resolve(&id).map_err(|e| e.to_string()) } else { core.get(&id).ok_or_else(|| format!("There is no State {id:?}.")) };
            match got {
                Ok(s) => reply(conn, v, json!({"type": "states.state", "id": id, "resolved": v["resolved"].as_bool().unwrap_or(false), "state": serde_json::to_value(&s).unwrap_or(Value::Null), "summary": summary(&s)})),
                Err(e) => fail(conn, v, &e),
            }
        }
        "states.create" => {
            let Some(name) = text("name") else { return fail(conn, v, "name required") };
            match core.create(&name, v["base"].as_str()) {
                Ok(s) => reply(conn, v, json!({"type": "states.created", "state": summary(&s)})),
                Err(e) => fail(conn, v, &e.to_string()),
            }
        }
        "states.update" => match serde_json::from_value::<State>(v["state"].clone()) {
            Ok(s) => match core.update(s) {
                Ok(s) => reply(conn, v, json!({"type": "states.updated", "state": summary(&s)})),
                Err(e) => fail(conn, v, &e.to_string()),
            },
            Err(e) => fail(conn, v, &format!("That is not a State: {e}")),
        },
        "states.rename" | "states.duplicate" => {
            let (Some(id), Some(name)) = (text("id"), text("name")) else { return fail(conn, v, "id and name required") };
            let (done, out) = if kind == "states.rename" { (core.rename(&id, &name), "states.renamed") } else { (core.duplicate(&id, &name), "states.duplicated") };
            match done {
                Ok(s) => reply(conn, v, json!({"type": out, "state": summary(&s)})),
                Err(e) => fail(conn, v, &e.to_string()),
            }
        }
        "states.delete" => {
            let Some(id) = text("id") else { return fail(conn, v, "id required") };
            let shown = frames_showing(inner, &id);
            match core.delete(&id) {
                Ok(()) => {
                    reply(conn, v, json!({"type": "states.deleted", "id": id, "frames": shown}));
                    // Frames that showed it go back to the live page.
                    if !shown.is_empty() {
                        let (inner, conn) = (inner.clone(), conn.clone());
                        spawn("space-daemon-states-delete", move || {
                            for f in shown {
                                if let Err(e) = show_frame(&inner, Some(&conn), Some(f), None, None) {
                                    conn.send_text(&json!({"type": "states.error", "message": e, "frame": f}).to_string());
                                }
                            }
                        });
                    }
                }
                Err(e) => fail(conn, v, &e.to_string()),
            }
        }
        "states.materialize" => {
            let ids: Vec<String> = v["ids"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()).unwrap_or_default();
            let (conn, v) = (conn.clone(), v.clone());
            spawn("space-daemon-states-build", move || {
                let statuses = if ids.is_empty() { core.materialize(None) } else { core.materialize(Some(&ids)) };
                reply(&conn, &v, json!({"type": "states.materialized", "statuses": statuses.iter().map(status_json).collect::<Vec<_>>()}));
            });
        }
        "states.show" | "states.openFrame" => {
            let frame = if kind == "states.show" {
                match frame_of(v) {
                    Some(f) => Some(f),
                    None => return fail(conn, v, "frame required"),
                }
            } else {
                None
            };
            let state = text("state");
            if kind == "states.openFrame" && state.is_none() {
                return fail(conn, v, "state required");
            }
            let size = (v["width"].as_u64().unwrap_or(1280) as u32, v["height"].as_u64().unwrap_or(900) as u32, v["dpr"].as_f64().unwrap_or(1.0), v["mobile"].as_bool().unwrap_or(false));
            let (inner, conn, v) = (inner.clone(), conn.clone(), v.clone());
            spawn("space-daemon-states-show", move || match show_frame(&inner, Some(&conn), frame, state, Some(size)) {
                Ok(body) => reply(&conn, &v, body),
                Err(e) => fail(&conn, &v, &e),
            });
        }
        "states.reset" => {
            let Some(f) = frame_of(v) else { return fail(conn, v, "frame required") };
            let Some(r) = inner.host.remotes.get(f) else { return fail(conn, v, "That frame does not show a State.") };
            let (inner, conn, v) = (inner.clone(), conn.clone(), v.clone());
            spawn("space-daemon-states-reset", move || match r.frame.reset() {
                Ok(()) => {
                    inner.host.remotes.mark_fresh(f);
                    reply(&conn, &v, json!({"type": "states.resetDone", "frame": f}));
                }
                Err(e) => fail(&conn, &v, &e),
            });
        }
        other => fail(conn, v, &format!("unknown message type {other:?}")),
    }
}

/// Shows `state` (`None`: the live page) in `frame`, or in a new frame when `frame` is `None`. The
/// old frame closes once the new one is open; its size, scale and `keep` carry over.
fn show_frame(inner: &Arc<Inner>, conn: Option<&Arc<Conn>>, frame: Option<FrameId>, state: Option<String>, size: Option<(u32, u32, f64, bool)>) -> Result<Value, String> {
    let old = match frame {
        Some(f) => Some(inner.infos.lock().unwrap_or_else(|e| e.into_inner()).get(&f).cloned().ok_or("There is no such frame.")?),
        None => None,
    };
    let (w, h, dpr, mobile) = match (&old, size) {
        (Some(o), _) => (o.width, o.height, o.dpr, o.mobile),
        (None, Some(s)) => s,
        (None, None) => (1280, 900, 1.0, false),
    };
    let dev_url = inner.project.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|p| p.dev_url.clone());
    let (new_id, eff_dpr, url) = match &state {
        Some(id) => {
            let core = core(inner)?;
            if core.get(id).is_none() {
                return Err(format!("There is no State {id:?}."));
            }
            if core.app_url().is_none() {
                return Err("Space does not know the address of your dev server yet, so it cannot build a State. Open the project with its dev server address.".into());
            }
            let built = core.materialize(Some(std::slice::from_ref(id)));
            let status = built.into_iter().find(|s| s.id == *id).or_else(|| core.status(id));
            match status {
                Some(s) if s.phase == Phase::Ready => {}
                Some(s) => return Err(format!("The State {id:?} is not ready: {}", if s.message.is_empty() { "it did not build." } else { &s.message })),
                None => return Err(format!("The State {id:?} was not built.")),
            }
            let new_id = inner.next_state_frame.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let spec = FrameSpec { url: String::new(), width: w, height: h, scale: dpr, mobile };
            let live = core.open(id, spec, new_id, 0.0, Box::new(HubSink(inner.hub.clone())))?;
            // A State may set the device scale itself.
            let eff = core.resolve(id).ok().and_then(|s| s.environment.dpr).unwrap_or(dpr);
            inner.hub.dprs.lock().unwrap_or_else(|e| e.into_inner()).insert(new_id, eff);
            inner.host.remotes.register(new_id, Arc::new(live), None);
            (new_id, eff, core.app_url().unwrap_or_default())
        }
        None => {
            let url = old.as_ref().filter(|o| o.state.is_none()).map(|o| o.url.clone()).or(dev_url).ok_or("There is no page to show: type the address of your dev server first.")?;
            let id = inner.host.engine.open(FrameSpec { url: url.clone(), width: w, height: h, scale: dpr, mobile })?;
            inner.hub.dprs.lock().unwrap_or_else(|e| e.into_inner()).insert(id, dpr);
            (id, dpr, url)
        }
    };
    inner.infos.lock().unwrap_or_else(|e| e.into_inner()).insert(new_id, FrameInfo { url, width: w, height: h, dpr: eff_dpr, mobile, keep: true, state: state.clone() });
    {
        let mut live = inner.live.lock().unwrap_or_else(|e| e.into_inner());
        match frame.and_then(|o| live.iter().position(|x| *x == o)) {
            Some(p) => live[p] = new_id,
            None => live.push(new_id),
        }
        inner.session.lock().unwrap_or_else(|e| e.into_inner()).set_frames(live.clone());
    }
    if let Some(o) = frame {
        close_one(inner, o);
    }
    if let Some(c) = conn {
        inner.hub.subscribe(c, new_id);
    }
    // Pending edits show on the new page too.
    {
        let mut s = inner.session.lock().unwrap_or_else(|e| e.into_inner());
        if !s.pending().is_empty() {
            let _ = s.reapply(&inner.host, &[new_id]);
        }
    }
    let replaced: Vec<Value> = frame.map(|o| json!([o, new_id])).into_iter().collect();
    inner.hub.broadcast(&json!({"type": "framesChanged", "frameInfos": frame_infos(inner), "replaced": replaced}).to_string());
    Ok(json!({"type": "states.shown", "oldFrame": frame, "frame": new_id, "state": state, "width": (f64::from(w) * eff_dpr).round() as u32, "height": (f64::from(h) * eff_dpr).round() as u32, "cssWidth": w, "cssHeight": h, "dpr": eff_dpr}))
}
