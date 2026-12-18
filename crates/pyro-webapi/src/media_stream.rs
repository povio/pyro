//! Media Capture and Streams (`MediaStream`, `MediaStreamTrack`, `ImageCapture`, ...) and the capture
//! sources behind them, made in JS (media_stream.js) on a realm's first use. `canvas.captureStream()`
//! and `HTMLMediaElement.captureStream()` call the module's helpers (`html.rs`, `media.rs`);
//! `navigator.mediaDevices` (media_devices.js) reaches `getUserMedia` and the device list through
//! [`stream_helper`]. The fake devices are the embedder's explicit option (`media_devices.rs`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Persistent, Scope, Value, WeakRealm};

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::page::{AgentCluster, PageDom, RemotePoster};
use crate::window::WindowHost;

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpMediaStream",
    source: include_str!("media_stream.js"),
    url: "pyro://internal/media_stream.js",
    natives: Some(natives),
};

pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    lazy_globals!(
        def,
        MODULE,
        "MediaStream",
        "MediaStreamTrack",
        "MediaStreamTrackEvent",
        "DeviceChangeEvent",
        "CanvasCaptureMediaStreamTrack",
        "OverconstrainedError",
        "MediaStreamTrackVideoStats",
        "MediaStreamTrackAudioStats",
        "ImageCapture",
        "CaptureController",
        "CapturedMouseEvent",
        "CropTarget",
        "RestrictionTarget",
        "BrowserCaptureMediaStreamTrack",
        "MediaStreamTrackProcessor",
        "MediaStreamTrackGenerator",
        "MediaStreamTrackHandle",
    );
}

pub(crate) fn define_worker_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    lazy_globals!(
        def,
        MODULE,
        "MediaStream",
        "MediaStreamTrack",
        "MediaStreamTrackEvent",
        "OverconstrainedError",
        "MediaStreamTrackVideoStats",
        "MediaStreamTrackAudioStats",
        "MediaStreamTrackProcessor",
        "MediaStreamTrackGenerator",
        "MediaStreamTrackHandle",
        "VideoTrackGenerator",
    );
}

pub(crate) fn define_legacy_generator_global<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    lazy_globals!(def, MODULE, "MediaStreamTrackGenerator");
}

#[derive(Clone, Copy)]
enum SourceEvent {
    Muted(bool),
    Ended,
}

struct WatcherEntry {
    sub_id: u64,
    poster: Option<RemotePoster>,
}

struct SharedSourceInner {
    muted: bool,
    ended: bool,
    live_count: usize,
    watchers: Vec<WatcherEntry>,
    latest_frame: Option<(u64, u32, u32, Arc<[u8]>)>,
}

pub(crate) struct SharedTrackSource {
    pub(crate) id: u64,
    owner_page_id: u64,
    width: AtomicU32,
    height: AtomicU32,
    inner: Mutex<SharedSourceInner>,
}

static NEXT_SOURCE_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_SUB_ID: AtomicU64 = AtomicU64::new(1);
static SHARED_SOURCES: LazyLock<Mutex<HashMap<u64, Arc<SharedTrackSource>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct LocalWatcher {
    sub_id: u64,
    page_id: u64,
    source: Arc<SharedTrackSource>,
    realm: WeakRealm,
    callback: Persistent,
    counted: bool,
}

thread_local! {
    static LOCAL_WATCHERS: RefCell<Vec<LocalWatcher>> = const { RefCell::new(Vec::new()) };
}

impl SharedTrackSource {
    fn create(owner_page_id: u64, width: u32, height: u32, muted: bool, ended: bool) -> Arc<Self> {
        let id = NEXT_SOURCE_ID.fetch_add(1, Ordering::Relaxed);
        let src = Arc::new(Self {
            id,
            owner_page_id,
            width: AtomicU32::new(width),
            height: AtomicU32::new(height),
            inner: Mutex::new(SharedSourceInner {
                muted,
                ended,
                live_count: 0,
                watchers: Vec::new(),
                latest_frame: None,
            }),
        });
        SHARED_SOURCES.lock().unwrap_or_else(|e| e.into_inner()).insert(id, src.clone());
        src
    }

    fn get(id: u64) -> Option<Arc<Self>> {
        SHARED_SOURCES.lock().unwrap_or_else(|e| e.into_inner()).get(&id).cloned()
    }

    fn inc_live(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !g.ended {
            g.live_count += 1;
        }
    }

    fn dec_live(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.live_count > 0 {
            g.live_count -= 1;
        }
        if g.live_count == 0 && !g.ended && g.watchers.is_empty() {
            drop(g);
            SHARED_SOURCES.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
        }
    }

    fn broadcast(&self, event: SourceEvent) {
        let targets: Vec<(u64, Option<RemotePoster>)> = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match event {
                SourceEvent::Muted(m) => {
                    if g.muted == m || g.ended {
                        return;
                    }
                    g.muted = m;
                }
                SourceEvent::Ended => {
                    if g.ended {
                        return;
                    }
                    g.ended = true;
                }
            }
            g.watchers.iter().map(|w| (w.sub_id, w.poster.clone())).collect()
        };
        for (sub_id, poster) in targets {
            let source_id = self.id;
            if let Some(poster) = poster {
                poster(Box::new(move || deliver_local_event(source_id, sub_id, event)));
            } else {
                deliver_local_event(source_id, sub_id, event);
            }
        }
    }

    fn remove_watcher(&self, sub_id: u64) {
        let empty = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.watchers.retain(|w| w.sub_id != sub_id);
            g.watchers.is_empty() && g.live_count == 0
        };
        if empty {
            SHARED_SOURCES.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
        }
    }
}

fn deliver_local_event(source_id: u64, sub_id: u64, event: SourceEvent) {
    let target = LOCAL_WATCHERS.with(|list| {
        let list = list.borrow();
        list.iter()
            .find(|w| w.sub_id == sub_id && w.source.id == source_id)
            .map(|w| (w.realm.clone(), w.callback.clone()))
    });
    let Some((weak_realm, cb)) = target else { return };
    let Some(realm) = weak_realm.upgrade() else { return };
    let Ok(s) = realm.scope() else { return };
    let Some(f) = cb.get(&s).as_object() else { return };
    let arg = match event {
        SourceEvent::Muted(m) => s.boolean(m),
        SourceEvent::Ended => s.null(),
    };
    if let Err(e) = f.call(None, &[arg]) {
        s.report_exception(&e);
    }
}

pub(crate) fn release_document(page: &PageDom) {
    let page_id = page.id();
    let owned: Vec<Arc<SharedTrackSource>> = {
        let map = SHARED_SOURCES.lock().unwrap_or_else(|e| e.into_inner());
        map.values().filter(|s| s.owner_page_id == page_id).cloned().collect()
    };
    for src in owned {
        src.broadcast(SourceEvent::Ended);
        SHARED_SOURCES.lock().unwrap_or_else(|e| e.into_inner()).remove(&src.id);
    }
    let removed: Vec<LocalWatcher> = LOCAL_WATCHERS.with(|list| {
        let mut list = list.borrow_mut();
        let mut keep = Vec::with_capacity(list.len());
        let mut out = Vec::new();
        for w in list.drain(..) {
            if w.page_id == page_id {
                out.push(w);
            } else {
                keep.push(w);
            }
        }
        *list = keep;
        out
    });
    for w in removed {
        if w.counted {
            w.source.dec_live();
        }
        w.source.remove_watcher(w.sub_id);
    }
}

pub(crate) fn worker_gone() {
    let removed: Vec<LocalWatcher> = LOCAL_WATCHERS.with(|list| list.borrow_mut().drain(..).collect());
    for w in removed {
        if w.counted {
            w.source.dec_live();
        }
        w.source.remove_watcher(w.sub_id);
    }
}

pub(crate) struct InFlightTrack {
    source: Arc<SharedTrackSource>,
    consumed: AtomicBool,
    counted: bool,
}

impl Drop for InFlightTrack {
    fn drop(&mut self) {
        if self.counted && !self.consumed.load(Ordering::Acquire) {
            self.source.dec_live();
        }
    }
}

#[derive(Clone)]
pub(crate) struct TransferredTrack {
    meta_json: String,
    source: Arc<SharedTrackSource>,
    cluster: AgentCluster,
    in_flight: Option<Arc<InFlightTrack>>,
}

impl TransferredTrack {
    pub(crate) fn readable_in(&self, page: &PageDom) -> bool {
        self.cluster == page.agent_cluster()
    }

    pub(crate) fn wrap<'s>(&self, s: &Scope<'s>) -> JsResult<Value<'s>> {
        let page = crate::target::page_of(s)?;
        if !self.readable_in(&page) {
            return Err(JsError::dom("DataCloneError", "MediaStreamTrack belongs to another agent cluster"));
        }
        let (muted, ended, w, h) = {
            let g = self.source.inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                g.muted,
                g.ended,
                self.source.width.load(Ordering::Relaxed),
                self.source.height.load(Ordering::Relaxed),
            )
        };
        let res = MODULE.helper(
            s,
            &page,
            "importTrack",
            &[
                s.string(&self.meta_json),
                s.number(self.source.id as f64),
                s.boolean(muted),
                s.boolean(ended),
                s.number(f64::from(w)),
                s.number(f64::from(h)),
            ],
        )?;
        if let Some(guard) = self.in_flight.as_ref() {
            if guard.counted && !guard.consumed.swap(true, Ordering::AcqRel) {
                self.source.dec_live();
            }
        }
        Ok(res)
    }
}

fn export_in_owner_realm<'s>(
    s: &Scope<'s>,
    value: Value<'s>,
    mode: &str,
) -> JsResult<Option<(Value<'s>, crate::page::AgentCluster)>> {
    let Some(realm) = value.as_object().and_then(|o| s.object_realm(o)) else {
        return Ok(None);
    };
    let scope = realm.scope()?;
    let page = crate::target::page_of(&scope)?;
    let Some(module) = MODULE.existing(&scope, &page)? else {
        return Ok(None);
    };
    let export = module.get_atom("exportTrack")?.as_object().ok_or(JsError::ContextDestroyed)?;
    let result = export.call(None, &[scope.rehome(value), scope.string(mode)])?;
    if result.is_nullish() {
        return Ok(None);
    }
    Ok(Some((Persistent::new(&scope, result).get(s), page.agent_cluster())))
}

pub(crate) fn can_transfer_track(s: &Scope<'_>, value: Value<'_>) -> JsResult<bool> {
    Ok(export_in_owner_realm(s, value, "probe")?.is_some())
}

pub(crate) fn detach_track(s: &Scope<'_>, value: Value<'_>) -> JsResult<bool> {
    Ok(export_in_owner_realm(s, value, "detach")?.is_some())
}

fn export_track_inner(s: &Scope<'_>, value: Value<'_>, for_wire: bool) -> JsResult<Option<TransferredTrack>> {
    let Some((parts, cluster)) = export_in_owner_realm(s, value, "export")? else {
        return Ok(None);
    };
    let arr = parts.as_object().ok_or_else(|| JsError::dom("DataCloneError", "Malformed MediaStreamTrack"))?;
    let meta_json = arr.get_index(0)?.to_string()?;
    let source_id = arr.get_index(1)?.to_number()? as u64;
    let live = arr.get_index(2)?.to_bool();
    let source = SharedTrackSource::get(source_id)
        .ok_or_else(|| JsError::dom("DataCloneError", "MediaStreamTrack source is unavailable"))?;
    let in_flight = if for_wire && live {
        source.inc_live();
        Some(Arc::new(InFlightTrack {
            source: source.clone(),
            consumed: AtomicBool::new(false),
            counted: true,
        }))
    } else if !for_wire && live {
        // Same-VM clone holds live count until wrap() consumes it.
        source.inc_live();
        Some(Arc::new(InFlightTrack {
            source: source.clone(),
            consumed: AtomicBool::new(false),
            counted: true,
        }))
    } else {
        None
    };
    Ok(Some(TransferredTrack {
        meta_json,
        source,
        cluster,
        in_flight,
    }))
}

pub(crate) fn export_track_wire(s: &Scope<'_>, value: Value<'_>) -> JsResult<Option<TransferredTrack>> {
    export_track_inner(s, value, true)
}

pub(crate) fn clone_track<'s>(s: &Scope<'s>, value: Value<'s>) -> JsResult<Option<Value<'s>>> {
    let Some(transferred) = export_track_inner(s, value, false)? else {
        return Ok(None);
    };
    transferred.wrap(s).map(Some)
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    let active = s.function("active", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?;
    native.set_atom("active", active.value())?;
    let close_writable = s.function("closeWritable", |s, _, args| {
        let page = crate::target::page_of(s)?;
        let m = crate::streams::module(s, &page)?;
        if let Some(f) = m.get_atom("closeWritable")?.as_object() {
            return f.call(None, &[args.get(0)]);
        }
        Ok(s.undefined())
    })?;
    native.set_atom("closeWritable", close_writable.value())?;
    let note_track = s.function("noteTrack", |s, _, a| {
        if let Ok(page) = crate::target::page_of(s) {
            let delta = a.get(0).to_number().unwrap_or(1.0) as isize;
            page.note_media_track(delta);
        }
        Ok(s.undefined())
    })?;
    native.set_atom("noteTrack", note_track.value())?;
    // now(): the document's clock, `performance.now()`'s (`Event.timeStamp`'s): read natively, so that a page
    // that deleted or replaced `performance` (or has none, as an embedder's window may not) cannot make a track's
    // statistics, a fake camera's frame index or a stream throw a ReferenceError out of this module.
    let now = s.function("now", |s, _, _| Ok(s.number(crate::event::page_now_ms(&*crate::target::page_of(s)?))))?;
    native.set_atom("now", now.value())?;
    let fake = s.function("fakeDevices", |s, _, _| Ok(s.boolean(crate::media_devices::fake_devices())))?;
    native.set_atom("fakeDevices", fake.value())?;
    let device_salt = s.function("deviceSalt", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.string(&crate::media_devices::origin_device_salt(&page.origin_key())))
    })?;
    native.set_atom("deviceSalt", device_salt.value())?;
    // policy(feature): whether the document's permissions policy lets it use `feature` (`camera`,
    // `microphone`); a refusal is also reported (`crate::permissions_policy::check_feature`).
    let policy = s.function("policy", |s, _, args| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(crate::permissions_policy::check_feature(s, &page, &args.get(0).to_string()?)))
    })?;
    native.set_atom("policy", policy.value())?;
    let permission = s.function("permission", |s, _, args| {
        let page = crate::target::page_of(s)?;
        Ok(s.string(crate::navigator_extras::permission_state(&page, &args.get(0).to_string()?).as_str()))
    })?;
    native.set_atom("permission", permission.value())?;
    let kinds = s.function("elementKinds", |s, _, a| crate::media::capture_kinds(s, a.get(0)))?;
    native.set_atom("elementKinds", kinds.value())?;
    // setStreamFrame(el, width, height, rgba): the frame of the element's srcObject stream (media.rs).
    let frame = s.function("setStreamFrame", |s, _, a| crate::media::set_stream_frame(s, a.get(0), a.get(1), a.get(2), a.get(3)))?;
    native.set_atom("setStreamFrame", frame.value())?;
    let end_stream = s.function("endStreamElement", |s, _, a| crate::media::end_stream_element(s, a.get(0)))?;
    native.set_atom("endStreamElement", end_stream.value())?;
    // displayFrame(element | null): the page painted for a display capture (`getDisplayMedia()`).
    let display = s.function("displayFrame", |s, _, a| display_frame(s, a.get(0)))?;
    native.set_atom("displayFrame", display.value())?;
    // displayViewport(): [width, height] of the viewport within the capture limits.
    let viewport = s.function("displayViewport", |s, _, _| {
        let page = crate::target::page_of(s)?;
        let (w, h) = display_viewport(&page);
        Ok(s.array(&[s.number(f64::from(w)), s.number(f64::from(h))])?.value())
    })?;
    native.set_atom("displayViewport", viewport.value())?;
    // canvasDrawn(canvas): 0 if nothing was drawn, 1 for a 2D/placeholder canvas, 2 for a WebGL canvas.
    let drawn = s.function("canvasDrawn", |s, _, a| {
        let n = s.unwrap::<crate::node::Node>(a.get(0)).ok_or_else(|| JsError::Type("The provided value is not of type 'HTMLCanvasElement'.".into()))?;
        let page = n.page();
        let kind = if page.webgl_drawn_canvases.borrow().contains(&n.id) {
            2.0
        } else if page.canvas_has_pixels(n.id) {
            1.0
        } else {
            0.0
        };
        Ok(s.number(kind))
    })?;
    native.set_atom("canvasDrawn", drawn.value())?;
    // consumeActivation(): HTML "consume user activation" if the document has transient activation; whether it had.
    let activation = s.function("consumeActivation", |s, _, _| {
        let page = crate::target::page_of(s)?;
        let had = page.has_transient_activation();
        if had {
            page.consume_transient_activation();
        }
        Ok(s.boolean(had))
    })?;
    native.set_atom("consumeActivation", activation.value())?;
    let create_shared_source = s.function("createSharedSource", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let w = a.get(0).to_number()? as u32;
        let h = a.get(1).to_number()? as u32;
        let muted = a.get(2).to_bool();
        let ended = a.get(3).to_bool();
        let src = SharedTrackSource::create(page.id(), w, h, muted, ended);
        Ok(s.number(src.id as f64))
    })?;
    native.set_atom("createSharedSource", create_shared_source.value())?;
    let set_source_muted = s.function("setSourceMuted", |s, _, a| {
        let id = a.get(0).to_number()? as u64;
        let muted = a.get(1).to_bool();
        if let Some(src) = SharedTrackSource::get(id) {
            src.broadcast(SourceEvent::Muted(muted));
        }
        Ok(s.undefined())
    })?;
    native.set_atom("setSourceMuted", set_source_muted.value())?;
    let end_source = s.function("endSharedSource", |s, _, a| {
        let id = a.get(0).to_number()? as u64;
        if let Some(src) = SharedTrackSource::get(id) {
            src.broadcast(SourceEvent::Ended);
        }
        Ok(s.undefined())
    })?;
    native.set_atom("endSharedSource", end_source.value())?;
    let set_source_size = s.function("setSourceSize", |s, _, a| {
        let id = a.get(0).to_number()? as u64;
        let w = a.get(1).to_number()? as u32;
        let h = a.get(2).to_number()? as u32;
        if let Some(src) = SharedTrackSource::get(id) {
            src.width.store(w, Ordering::Relaxed);
            src.height.store(h, Ordering::Relaxed);
        }
        Ok(s.undefined())
    })?;
    native.set_atom("setSourceSize", set_source_size.value())?;
    let set_source_frame = s.function("setSourceFrame", |s, _, a| {
        let id = a.get(0).to_number()? as u64;
        let w = a.get(1).to_number()? as u32;
        let h = a.get(2).to_number()? as u32;
        let data_val = a.get(3);
        let bytes = crate::encoding::buffer_source_bytes(s, data_val)?.unwrap_or_default();
        let expected = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        if w == 0 || h == 0 || bytes.len() != expected {
            return Ok(s.undefined());
        }
        if let Some(src) = SharedTrackSource::get(id) {
            src.width.store(w, Ordering::Relaxed);
            src.height.store(h, Ordering::Relaxed);
            let mut g = src.inner.lock().unwrap_or_else(|e| e.into_inner());
            let seq = g.latest_frame.as_ref().map_or(1, |f| f.0 + 1);
            g.latest_frame = Some((seq, w, h, Arc::from(bytes)));
        }
        Ok(s.undefined())
    })?;
    native.set_atom("setSourceFrame", set_source_frame.value())?;
    let get_source_frame = s.function("getSourceFrame", |s, _, a| {
        let id = a.get(0).to_number()? as u64;
        let Some(src) = SharedTrackSource::get(id) else {
            return Ok(s.null());
        };
        let frame = {
            let g = src.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.latest_frame.clone()
        };
        let Some((seq, w, h, bytes)) = frame else {
            return Ok(s.null());
        };
        let obj = s.object();
        obj.set_atom("seq", s.number(seq as f64))?;
        obj.set_atom("width", s.number(w as f64))?;
        obj.set_atom("height", s.number(h as f64))?;
        let arr = s.uint8_array(&bytes)?;
        obj.set_atom("data", arr.value())?;
        Ok(obj.value())
    })?;
    native.set_atom("getSourceFrame", get_source_frame.value())?;
    let source_live_delta = s.function("sourceLiveDelta", |s, _, a| {
        let id = a.get(0).to_number()? as u64;
        let delta = a.get(1).to_number()? as i32;
        if let Some(src) = SharedTrackSource::get(id) {
            if delta > 0 {
                src.inc_live();
            } else if delta < 0 {
                src.dec_live();
            }
        }
        Ok(s.undefined())
    })?;
    native.set_atom("sourceLiveDelta", source_live_delta.value())?;
    let subscribe_source = s.function("subscribeSource", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let id = a.get(0).to_number()? as u64;
        let cb = a.get(1);
        let counted = a.get(2).to_bool();
        let Some(src) = SharedTrackSource::get(id) else {
            return Ok(s.number(0.0));
        };
        let sub_id = NEXT_SUB_ID.fetch_add(1, Ordering::Relaxed);
        let poster = page.remote_poster();
        {
            let mut g = src.inner.lock().unwrap_or_else(|e| e.into_inner());
            if counted && !g.ended {
                g.live_count += 1;
            }
            g.watchers.push(WatcherEntry {
                sub_id,
                poster,
            });
        }
        LOCAL_WATCHERS.with(|list| {
            list.borrow_mut().push(LocalWatcher {
                sub_id,
                page_id: page.id(),
                source: src,
                realm: s.realm().downgrade(),
                callback: Persistent::new(s, cb),
                counted,
            });
        });
        Ok(s.number(sub_id as f64))
    })?;
    native.set_atom("subscribeSource", subscribe_source.value())?;
    let unsubscribe_source = s.function("unsubscribeSource", |s, _, a| {
        let id = a.get(0).to_number()? as u64;
        let sub_id = a.get(1).to_number()? as u64;
        let dec = a.get(2).to_bool();
        let removed = LOCAL_WATCHERS.with(|list| {
            let mut list = list.borrow_mut();
            list.iter()
                .position(|w| w.sub_id == sub_id && w.source.id == id)
                .map(|idx| list.remove(idx))
        });
        if let Some(w) = removed {
            if dec && w.counted {
                w.source.dec_live();
            }
            w.source.remove_watcher(sub_id);
        }
        Ok(s.undefined())
    })?;
    native.set_atom("unsubscribeSource", unsubscribe_source.value())?;
    Ok(native)
}

/// Display capture limits: no paint, buffer or canvas of a capture is larger than this (a side, and the area in
/// pixels), so a page cannot make a capture allocate by its own size.
const DISPLAY_MAX_SIDE: u32 = 8192;
const DISPLAY_MAX_PIXELS: u64 = 1 << 24;
const ELEMENT_MAX_SIDE: u32 = 4096;

/// A size within the capture limits (at least 1x1; the height gives way when the area is too big).
fn clamp_display_size(w: u32, h: u32) -> (u32, u32) {
    let w = w.clamp(1, DISPLAY_MAX_SIDE);
    let mut h = h.clamp(1, DISPLAY_MAX_SIDE);
    if u64::from(w) * u64::from(h) > DISPLAY_MAX_PIXELS {
        h = ((DISPLAY_MAX_PIXELS / u64::from(w)) as u32).max(1);
    }
    (w, h)
}

/// The viewport's size for a display capture, read here (never through the page's own `innerWidth`).
fn display_viewport(page: &PageDom) -> (u32, u32) {
    page.sync_mobile_layout();
    let (w, h) = page.layout().window_size();
    clamp_display_size(w, h)
}

/// What a display capture takes of a painted image of `width` x `height` straight RGBA pixels: the part `view`
/// = [x, y, width, height] of it (the viewport; `None`: all of it), as `(width, height, rgba)`. The cut is made
/// FIRST and what the page must not read back (`taints`: an image or nested document of unknown origin in the
/// paint) is replaced by opaque black at the cut size, so no buffer of the image's full size is made for it.
/// `None` when there is nothing to take.
fn display_pixels(rgba: &[u8], width: usize, height: usize, taints: bool, view: Option<[usize; 4]>) -> Option<(usize, usize, Vec<u8>)> {
    if width == 0 || height == 0 || rgba.len() != width.checked_mul(height)?.checked_mul(4)? {
        return None;
    }
    let (x, y, cw, ch) = match view {
        Some([x, y, w, h]) => {
            let (x, y) = (x.min(width), y.min(height));
            (x, y, w.min(width - x), h.min(height - y))
        }
        None => (0, 0, width, height),
    };
    if cw == 0 || ch == 0 {
        return None;
    }
    if taints {
        return Some((cw, ch, [0u8, 0, 0, 255].repeat(cw * ch)));
    }
    if (cw, ch) == (width, height) {
        return Some((cw, ch, rgba.to_vec()));
    }
    let mut cut = Vec::with_capacity(cw * ch * 4);
    for row in y..y + ch {
        let start = (row * width + x) * 4;
        cut.extend_from_slice(&rgba[start..start + cw * 4]);
    }
    Some((cw, ch, cut))
}

/// What a display capture shows (`getDisplayMedia()`): the document element painted at one pixel per CSS
/// px and cut to the viewport (the scroll position and size, read natively: nothing the page can patch or
/// coerce is consulted, and no value is converted while the DOM is borrowed), or `element` painted alone
/// (Element Capture), as `[width, height, rgba]`; `null` when there is nothing to paint or the paint would
/// exceed the capture limits (a document or element larger than [`DISPLAY_MAX_PIXELS`] gives no frame).
/// This is the painter `drawElementImage` uses (`GeometrySource::element_image`); it runs only when a
/// frame is asked for, never on a timer. Frames of same-origin iframes are refreshed first, as a screenshot
/// does. Painted content the page must not read back is black (see [`display_pixels`]).
fn display_frame<'s>(s: &Scope<'s>, element: Value<'s>) -> JsResult<Value<'s>> {
    let page = crate::target::page_of(s)?;
    let target = if element.is_nullish() {
        None
    } else {
        let n = s.unwrap::<crate::node::Node>(element).ok_or_else(|| JsError::Type("The provided value is not of type 'Element'.".into()))?;
        Some(n.id)
    };
    let owners: Vec<pyro_dom::NodeId> = {
        let dom = page.dom.borrow();
        let root = match target {
            Some(n) => Some(n),
            None => dom.document_element(page.document()).ok().flatten(),
        };
        let found: Vec<pyro_dom::NodeId> = match root.and_then(|root| dom.descendants(root).ok()) {
            Some(nodes) => nodes
                .filter(|&node| dom.element(node).is_ok_and(|e| e.is_html() && matches!(&*e.name.local, "iframe" | "object" | "embed" | "frame")))
                .collect(),
            None => Vec::new(),
        };
        found
    };
    if !owners.is_empty() {
        if let Some(hooks) = page.hooks() {
            hooks.refresh_frame_documents(&owners);
        }
    }
    let (vw, vh) = display_viewport(&page);
    let layout = page.layout();
    let dom = page.dom.borrow();
    let node = match target {
        Some(n) => Some(n),
        None => dom.document_element(page.document()).ok().flatten(),
    };
    let Some(node) = node else { return Ok(s.null()) };
    if !dom.is_connected(node).unwrap_or(false) {
        return Ok(s.null());
    }
    // (The rect query syncs the renderer's document, which the painting below reads; it also bounds the paint.)
    let rect = layout.bounding_client_rect(&dom, node);
    // (An element captured alone is held to a few thousand pixels a side: it is a region of the page, not the page.)
    let max_side = f64::from(if target.is_some() { ELEMENT_MAX_SIDE } else { DISPLAY_MAX_SIDE });
    let too_big = |w: f64, h: f64| !(w <= max_side && h <= max_side && w * h <= DISPLAY_MAX_PIXELS as f64);
    if too_big(rect.width, rect.height) {
        return Ok(s.null());
    }
    let key = pyro_dom::snapshot::render_key(node);
    let Some(image) = layout.synced_geometry_source(&dom).and_then(|source| source.element_image(key, 1.0)) else {
        return Ok(s.null());
    };
    let (width, height) = (image.pixel_width as usize, image.pixel_height as usize);
    if too_big(width as f64, height as f64) {
        return Ok(s.null());
    }
    let view = target.is_none().then(|| {
        let x = layout.scroll_x().max(0) as usize;
        let y = layout.scroll_y().max(0) as usize;
        [x, y, vw as usize, vh as usize]
    });
    let Some((w, h, rgba)) = display_pixels(&image.rgba, width, height, image.taints, view) else { return Ok(s.null()) };
    let bytes = crate::encoding::uint8_array(s, &rgba)?;
    Ok(s.array(&[s.number(w as f64), s.number(h as f64), bytes])?.value())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: usize, h: usize) -> Vec<u8> {
        (0..w * h).flat_map(|i| [(i % 251) as u8 + 1, 7, 9, 255]).collect()
    }

    #[test]
    fn tainted_content_becomes_opaque_black_at_the_cut_size() {
        let rgba = image(100, 80);
        let (w, h, out) = display_pixels(&rgba, 100, 80, true, Some([10, 20, 30, 40])).unwrap();
        assert_eq!((w, h, out.len()), (30, 40, 30 * 40 * 4));
        assert!(out.chunks_exact(4).all(|p| p == [0, 0, 0, 255]), "no source pixel survives");
        // Past the image's end the cut shrinks, and black follows the shrunk size.
        let (w, h, out) = display_pixels(&rgba, 100, 80, true, Some([90, 70, 50, 50])).unwrap();
        assert_eq!((w, h, out.len()), (10, 10, 400));
        // Nothing to take: no frame at all.
        assert!(display_pixels(&rgba, 100, 80, true, Some([100, 0, 10, 10])).is_none());
        assert!(display_pixels(&rgba, 100, 80, true, Some([0, 0, 0, 10])).is_none());
    }

    #[test]
    fn a_huge_painted_image_is_cut_before_anything_the_size_of_the_image_is_made() {
        // A viewport-sized black for a tall page: the buffer is the cut's, not the page's.
        let rgba = vec![200u8; 50 * 4000 * 4];
        let (w, h, out) = display_pixels(&rgba, 50, 4000, true, Some([0, 3000, 50, 20])).unwrap();
        assert_eq!((w, h, out.len()), (50, 20, 50 * 20 * 4));
    }

    #[test]
    fn clean_content_is_cut_to_the_view() {
        let rgba = image(6, 4);
        let (w, h, out) = display_pixels(&rgba, 6, 4, false, Some([2, 1, 3, 2])).unwrap();
        assert_eq!((w, h), (3, 2));
        assert_eq!(&out[..4], &rgba[(6 + 2) * 4..(6 + 2) * 4 + 4]);
        assert_eq!(&out[3 * 4..3 * 4 + 4], &rgba[(2 * 6 + 2) * 4..(2 * 6 + 2) * 4 + 4]);
        assert_eq!(display_pixels(&rgba, 6, 4, false, None).unwrap().2, rgba);
        assert!(display_pixels(&rgba[..10], 6, 4, false, None).is_none(), "a short buffer is refused");
    }

    #[test]
    fn display_sizes_are_clamped() {
        assert_eq!(clamp_display_size(0, 0), (1, 1));
        assert_eq!(clamp_display_size(100_000, 100_000), (8192, 2048));
        assert_eq!(clamp_display_size(1280, 720), (1280, 720));
    }
}

/// Calls helper `name` of this realm's media stream module.
pub(crate) fn stream_helper<'s>(s: &Scope<'s>, page: &Rc<PageDom>, name: &str, args: &[Value<'s>]) -> JsResult<Value<'s>> {
    MODULE.helper(s, page, name, args)
}
