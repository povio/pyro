//! Media Source Extensions for Window and DedicatedWorker. A native MediaSource keeps its identity
//! for the object URL registry. Its wrapper traces its JS control state, and the presentation and
//! SourceBuffer wrappers share the same coded frames (`Arc<Mutex<CodedBuffer>>` so DedicatedWorker
//! `MediaSource`s can feed main-thread `HTMLMediaElement`s through `MediaSourceHandle`).
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Persistent, Scope, Value, WeakRealm};
use pyro_media::mse_buffer::{AppendMode, CodedBuffer, MediaType};

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::page::PageDom;
use crate::target::{page_of, EventTarget, EventTargetData};

static MODULE: LazyModule = LazyModule {
    key: "lpMediaSource",
    source: include_str!("media_source.js"),
    url: "pyro://internal/media_source.js",
    natives: Some(natives),
};

pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: crate::window::WindowHost,
{
    lazy_globals!(
        def,
        MODULE,
        "SourceBuffer",
        "SourceBufferList",
        "ManagedMediaSource",
        "ManagedSourceBuffer",
        "BufferedChangeEvent",
        "AudioTrack",
        "VideoTrack",
        "AudioTrackList",
        "VideoTrackList",
    );
}

pub(crate) fn element_tracks<'s>(s: &Scope<'s>, n: &crate::node::NodeData, is_video: bool) -> JsResult<Value<'s>> {
    let el = crate::node::node_value(s, n.page(), Some(n.id))?;
    let non_mse = match crate::media::non_mse_has_track(&n.page(), n.id, is_video) {
        Some(has) => s.boolean(has),
        None => s.undefined(),
    };
    MODULE.helper(s, n.page(), "elementTracks", &[el, s.boolean(is_video), non_mse])
}

pub(crate) type SharedBuffer = Arc<Mutex<CodedBuffer>>;
pub(crate) type Buffers = Vec<SharedBuffer>;

/// Snapshot pushed from a DedicatedWorker `MediaSource` to its attached main-thread `HTMLMediaElement`.
pub(crate) struct WorkerUpdate {
    pub(crate) status: String,
    pub(crate) duration: f64,
    pub(crate) buffered: Vec<(f64, f64)>,
    pub(crate) seekable: Vec<(f64, f64)>,
    pub(crate) metadata: bool,
    pub(crate) ended: bool,
    pub(crate) buffers: Buffers,
    pub(crate) encrypted: Vec<(&'static str, Vec<u8>)>,
}

pub(crate) struct BridgeState {
    pub(crate) attached: bool,
    pub(crate) worker_alive: bool,
    /// Posts `(attach: bool)` to the owning DedicatedWorker thread.
    pub(crate) to_worker: Option<Box<dyn Fn(bool) + Send>>,
    /// Posts `Some(update)` on buffer/duration/end changes or `None` when the worker terminates.
    pub(crate) to_main: Option<Box<dyn Fn(Option<WorkerUpdate>) + Send>>,
}

/// Cross-thread bridge between a DedicatedWorker `MediaSource` and the `HTMLMediaElement` that
/// attaches its `MediaSourceHandle`.
pub(crate) struct WorkerSourceBridge {
    pub(crate) state: Mutex<BridgeState>,
}

impl WorkerSourceBridge {
    fn new(to_worker: Option<Box<dyn Fn(bool) + Send>>) -> Self {
        Self {
            state: Mutex::new(BridgeState {
                attached: false,
                worker_alive: true,
                to_worker,
                to_main: None,
            }),
        }
    }

    pub(crate) fn send_update(&self, update: WorkerUpdate) {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cb) = guard.to_main.as_ref() {
            cb(Some(update));
        }
    }

    pub(crate) fn detach_from_main(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.to_main = None;
        if let Some(cb) = guard.to_worker.as_ref() {
            cb(false);
        }
    }
}

thread_local! {
    /// DedicatedWorker-owned `MediaSource`s on the current worker thread, keyed by bridge pointer.
    static WORKER_SOURCES: RefCell<HashMap<usize, (WeakRealm, Persistent, Arc<WorkerSourceBridge>)>> =
        RefCell::new(HashMap::new());
}

/// Called when a DedicatedWorker tears down or is terminated: marks every `MediaSource` created on
/// this thread as dead and notifies any attached main-thread media element.
pub(crate) fn worker_gone() {
    let entries: Vec<_> = WORKER_SOURCES.with(|map| map.borrow_mut().drain().collect());
    for (_, (_, _, bridge)) in entries {
        let mut guard = bridge.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.worker_alive = false;
        guard.to_worker = None;
        if let Some(cb) = guard.to_main.take() {
            drop(guard);
            cb(None);
        }
    }
}

fn ranges_from_js(v: Value<'_>) -> JsResult<Vec<(f64, f64)>> {
    let a = v.as_object().ok_or(JsError::ContextDestroyed)?;
    let len = a.get_atom("length")?.to_number()? as u32;
    (0..len / 2).map(|i| Ok((a.get_index(i * 2)?.to_number()?, a.get_index(i * 2 + 1)?.to_number()?))).collect()
}

fn handle_worker_command(key: usize, attach_flag: bool) {
    let entry = WORKER_SOURCES.with(|map| {
        map.borrow().get(&key).map(|(r, p, b)| (r.clone(), p.clone(), b.clone()))
    });
    let Some((weak_realm, persistent, bridge)) = entry else { return };
    let Some(realm) = weak_realm.upgrade() else { return };
    let Ok(s) = realm.scope() else { return };
    let Some(source_obj) = persistent.get(&s).as_object() else { return };
    if attach_flag {
        let p_clone = persistent.clone();
        let b_clone = bridge.clone();
        let Ok(notify) = s.function("workerMediaSourceChanged", move |s, _, a| {
            let Some(obj) = p_clone.get(s).as_object() else { return Ok(s.undefined()) };
            let status = a.get(0).to_string()?;
            let duration = a.get(1).to_number()?;
            let buffered = ranges_from_js(a.get(2))?;
            let seekable = ranges_from_js(a.get(3))?;
            let metadata = a.get(4).to_bool();
            let ended = a.get(5).to_bool();
            let buffers = presentation(s, obj)?;
            let encrypted = take_encrypted(s, obj)?;
            b_clone.send_update(WorkerUpdate {
                status,
                duration,
                buffered,
                seekable,
                metadata,
                ended,
                buffers,
                encrypted,
            });
            Ok(s.undefined())
        }) else {
            return;
        };
        let _ = attach(&s, source_obj, notify.value(), s.null());
    } else {
        let _ = detach(&s, source_obj);
    }
}

pub struct MediaSourceHandleData {
    bridge: RefCell<Option<Arc<WorkerSourceBridge>>>,
    detached: Cell<bool>,
    used_as_src_object: Cell<bool>,
}

pub struct MediaSourceHandle;

impl JsClass for MediaSourceHandle {
    const NAME: &'static str = "MediaSourceHandle";
    type Data = MediaSourceHandleData;
    type Parent = pyro_js::NoParent;

    fn define(def: &mut ClassDef<Self>) {
        def.constructor(0, |_, _, _| Err(JsError::Type("Illegal constructor".into())));
    }
}

pub(crate) fn handle_exposed_in(s: &Scope<'_>) -> bool {
    if crate::worker_scope::is_worker(s) {
        s.global_data::<crate::worker_scope::DedicatedWorkerGlobalScope>().is_some()
    } else {
        true
    }
}

pub(crate) fn can_transfer_handle(s: &Scope<'_>, value: Value<'_>) -> JsResult<bool> {
    let Some(h) = s.unwrap::<MediaSourceHandle>(value) else {
        return Ok(false);
    };
    if h.detached.get() || h.used_as_src_object.get() || h.bridge.borrow().is_none() {
        return Err(JsError::dom("DataCloneError", "MediaSourceHandle cannot be transferred."));
    }
    Ok(true)
}

pub(crate) fn clone_handle_bridge(s: &Scope<'_>, value: Value<'_>) -> JsResult<Option<Arc<WorkerSourceBridge>>> {
    let Some(h) = s.unwrap::<MediaSourceHandle>(value) else {
        return Ok(None);
    };
    if h.detached.get() || h.used_as_src_object.get() {
        return Err(JsError::dom("DataCloneError", "MediaSourceHandle cannot be transferred."));
    }
    let out = h.bridge.borrow().clone();
    Ok(out)
}

pub(crate) fn detach_handle(s: &Scope<'_>, value: Value<'_>) -> bool {
    let Some(h) = s.unwrap::<MediaSourceHandle>(value) else {
        return false;
    };
    h.detached.set(true);
    *h.bridge.borrow_mut() = None;
    true
}

pub(crate) fn make_handle<'s>(s: &Scope<'s>, bridge: Arc<WorkerSourceBridge>) -> JsResult<Value<'s>> {
    if !handle_exposed_in(s) {
        return Err(JsError::dom("DataCloneError", "MediaSourceHandle is not exposed in this context."));
    }
    Ok(s.wrap::<MediaSourceHandle>(
        MediaSourceHandleData {
            bridge: RefCell::new(Some(bridge)),
            detached: Cell::new(false),
            used_as_src_object: Cell::new(false),
        },
        None,
    )?
    .value())
}

/// Called synchronously when `HTMLMediaElement.srcObject = value`: if `value` is a
/// `MediaSourceHandle`, marks it as used (forbidding any future transfer even if `srcObject` is
/// cleared immediately) and returns `Some(bridge)` (or `Some(None)` if already detached).
pub(crate) fn mark_handle_used(s: &Scope<'_>, value: Value<'_>) -> Option<Option<Arc<WorkerSourceBridge>>> {
    let h = s.unwrap::<MediaSourceHandle>(value)?;
    h.used_as_src_object.set(true);
    let out = h.bridge.borrow().clone();
    Some(out)
}

pub struct MediaSourceData {
    pub target: EventTargetData,
    buffers: Arc<Mutex<Buffers>>,
}

pub struct MediaSource;

fn control<'s>(s: &Scope<'s>, source: Object<'s>, op: &str, args: &[Value<'s>]) -> JsResult<Value<'s>> {
    let f = s.get_hidden(source, "lpSourceControl")?.and_then(|v| v.as_object()).ok_or(JsError::ContextDestroyed)?;
    let mut values = Vec::with_capacity(args.len() + 1);
    values.push(s.string(op));
    values.extend_from_slice(args);
    f.call(None, &values)
}

pub(crate) fn attach<'s>(s: &Scope<'s>, source: Object<'s>, notify: Value<'s>, element: Value<'s>) -> JsResult<bool> {
    Ok(control(s, source, "attach", &[notify, element])?.to_bool())
}

pub(crate) fn detach<'s>(s: &Scope<'s>, source: Object<'s>) -> JsResult<()> {
    control(s, source, "detach", &[])?;
    Ok(())
}

pub(crate) fn presentation(s: &Scope<'_>, source: Object<'_>) -> JsResult<Buffers> {
    let d = s.unwrap::<MediaSource>(source.value()).ok_or(JsError::ContextDestroyed)?;
    let buffers = d.buffers.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Ok(buffers)
}

/// The protection initialization data (`encrypted` events) of init segments appended to this source's
/// buffers since the last call: `(initDataType, initData)`.
pub(crate) fn take_encrypted(s: &Scope<'_>, source: Object<'_>) -> JsResult<Vec<(&'static str, Vec<u8>)>> {
    let buffers = presentation(s, source)?;
    let mut found = Vec::new();
    for buffer in buffers {
        for e in buffer.lock().unwrap_or_else(|e| e.into_inner()).take_encrypted() {
            found.push((e.init_data_type, e.init_data));
        }
    }
    Ok(found)
}

fn source_object<'s>(s: &Scope<'s>, d: &MediaSourceData) -> JsResult<Object<'s>> {
    crate::target::target_object(s, &d.target.page, d.target.key)?.ok_or(JsError::ContextDestroyed)
}

impl JsClass for MediaSource {
    const NAME: &'static str = "MediaSource";
    type Data = MediaSourceData;
    type Parent = EventTarget;

    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &MediaSourceData| &d.target);
        def.constructor(0, |s, nt, _a| {
            let page = page_of(s)?;
            let target = EventTargetData::new(&page);
            let pyro_dom::events::TargetKey::Other(k) = target.key else { unreachable!() };
            let key = page.other_identity(k);
            let source = s.wrap_new::<MediaSource>(
                MediaSourceData { target, buffers: Arc::new(Mutex::new(Vec::new())) },
                nt,
                Some(key),
            )?;
            let state = MODULE.helper(s, &page, "control", &[source.value()])?;
            s.set_hidden(source, "lpSourceControl", state)?;
            if s.global_data::<crate::worker_scope::DedicatedWorkerGlobalScope>().is_some() {
                let poster = page.hooks().and_then(|h| h.remote_poster());
                let bridge = Arc::new(WorkerSourceBridge::new(None));
                let bridge_key = Arc::as_ptr(&bridge) as usize;
                if let Some(poster) = poster {
                    bridge.state.lock().unwrap_or_else(|e| e.into_inner()).to_worker = Some(Box::new(move |attach| {
                        poster(Box::new(move || handle_worker_command(bridge_key, attach)));
                    }));
                }
                let handle = make_handle(s, bridge.clone())?;
                s.set_hidden(source, "lpHandle", handle)?;
                WORKER_SOURCES.with(|map| {
                    map.borrow_mut().insert(bridge_key, (s.realm().downgrade(), Persistent::new(s, source.value()), bridge));
                });
            }
            Ok(source)
        });
        def.getter_this("readyState", |s, _, this| control(s, this, "readyState", &[]));
        def.getter_this("sourceBuffers", |s, _, this| control(s, this, "sourceBuffers", &[]));
        def.getter_this("activeSourceBuffers", |s, _, this| control(s, this, "activeSourceBuffers", &[]));
        def.accessor(
            "duration",
            |s, d| control(s, source_object(s, d)?, "duration", &[]),
            |s, d, v| {
                control(s, source_object(s, d)?, "setDuration", &[v])?;
                Ok(())
            },
        );
        def.method_this("addSourceBuffer", 1, |s, _, this, a| {
            a.require(1, "MediaSource.addSourceBuffer")?;
            control(s, this, "add", &[a.get(0)])
        });
        def.method_this("removeSourceBuffer", 1, |s, _, this, a| {
            a.require(1, "MediaSource.removeSourceBuffer")?;
            control(s, this, "remove", &[a.get(0)])
        });
        def.method_this("endOfStream", 0, |s, _, this, a| control(s, this, "end", &[a.get(0)]));
        def.method_this("setLiveSeekableRange", 2, |s, _, this, a| {
            a.require(2, "MediaSource.setLiveSeekableRange")?;
            control(s, this, "setLive", &[a.get(0), a.get(1)])
        });
        def.method_this("clearLiveSeekableRange", 0, |s, _, this, _| control(s, this, "clearLive", &[]));
        def.static_method("isTypeSupported", 1, |s, a| {
            a.require(1, "MediaSource.isTypeSupported")?;
            Ok(s.boolean(MediaType::parse(&a.get(0).to_string()?).is_some()))
        });
        def.accessor(
            "onsourceopen",
            |s, d| crate::target::event_handler(s, &d.target, "sourceopen"),
            |s, d, v| crate::target::set_event_handler(s, &d.target, "sourceopen", v),
        );
        def.accessor(
            "onsourceended",
            |s, d| crate::target::event_handler(s, &d.target, "sourceended"),
            |s, d, v| crate::target::set_event_handler(s, &d.target, "sourceended", v),
        );
        def.accessor(
            "onsourceclose",
            |s, d| crate::target::event_handler(s, &d.target, "sourceclose"),
            |s, d, v| crate::target::set_event_handler(s, &d.target, "sourceclose", v),
        );
    }
}

/// Defines `MediaSource.prototype.handle` (DedicatedWorker-only `[SameObject]` readonly getter),
/// `MediaSource.canConstructInDedicatedWorker` (`true`), and lazy `SourceBuffer`/`SourceBufferList`
/// interfaces in a DedicatedWorker realm.
pub(crate) fn install_worker_handle(s: &Scope<'_>) -> JsResult<()> {
    macro_rules! lazy_if {
        ($name:ident) => {{
            struct $name;
            impl pyro_js::LazyGlobalInterface for $name {
                const NAME: &'static str = stringify!($name);
                fn value<'s>(s: &Scope<'s>) -> JsResult<Value<'s>> {
                    let page = page_of(s)?;
                    MODULE.module(s, &page)?.get_atom(Self::NAME)
                }
            }
            s.define_lazy_global_interface::<$name>()?;
        }};
    }
    lazy_if!(SourceBuffer);
    lazy_if!(SourceBufferList);
    lazy_if!(ManagedMediaSource);
    lazy_if!(ManagedSourceBuffer);
    lazy_if!(BufferedChangeEvent);

    let hook = s.function("workerMediaSourceHook", |s, _, a| {
        let proto = a.get(0);
        let ctor = a.get(1);
        let getter = s.function("get handle", |s, this, _| {
            if s.unwrap::<MediaSource>(this).is_none() {
                return Err(JsError::Type("Illegal invocation".into()));
            }
            let obj = this.as_object().ok_or_else(|| JsError::Type("Illegal invocation".into()))?;
            Ok(s.get_hidden(obj, "lpHandle")?.unwrap_or_else(|| s.null()))
        })?;
        let define = s.eval(
            "(function(proto, ctor, getHandle) { \
               Object.defineProperty(proto, 'handle', { get: getHandle, enumerable: true, configurable: true }); \
               const d = Object.getOwnPropertyDescriptor({ get canConstructInDedicatedWorker() { return true; } }, 'canConstructInDedicatedWorker'); \
               Object.defineProperty(ctor, 'canConstructInDedicatedWorker', d); \
             })",
            None,
            1,
        )?;
        if let Some(f) = define.as_object() {
            f.call(None, &[proto, ctor, getter.value()])?;
        }
        Ok(s.undefined())
    })?;
    s.after_populate::<MediaSource>(hook)?;
    Ok(())
}

/// `URL.createObjectURL(mediaSource)`: a blob URL registered as a media-source
/// entry, which no fetch resolves.
pub(crate) fn object_url(s: &Scope<'_>, page: &PageDom) -> JsResult<String> {
    let origin = crate::storage::tuple_origin(s, page).unwrap_or_else(|| "null".into());
    Ok(format!("blob:{origin}/{}", crate::crypto::random_uuid()?))
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<MediaSource>();
    engine.register::<MediaSourceHandle>();
}

fn make_buffer<'s>(s: &Scope<'s>, source: Value<'s>, ty: &str) -> JsResult<Value<'s>> {
    let source = s.unwrap::<MediaSource>(source).ok_or(JsError::ContextDestroyed)?;
    let ty = MediaType::parse_for_buffer(ty).ok_or_else(|| JsError::dom("NotSupportedError", "Unsupported SourceBuffer type."))?;
    let state = Arc::new(Mutex::new(CodedBuffer::new(ty)));
    let registered = Arc::downgrade(&source.buffers);
    let model = state.clone();
    let function = s.function("codedBuffer", move |s, _, a| {
        let op = a.get(0).to_string()?;
        let result = match op.as_str() {
            "canAppend" => s.boolean(model.lock().unwrap_or_else(|e| e.into_inner()).can_append(a.get(1).to_number()? as usize)),
            "append" => {
                let bytes = crate::encoding::buffer_source_bytes(s, a.get(1))?.ok_or(JsError::ContextDestroyed)?;
                let init = model
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .append(&bytes)
                    .map_err(|_| JsError::Type("Invalid media segment.".into()))?;
                s.boolean(init)
            }
            "remove" => {
                model.lock().unwrap_or_else(|e| e.into_inner()).remove(a.get(1).to_number()?, a.get(2).to_number()?);
                s.undefined()
            }
            "reset" => {
                model.lock().unwrap_or_else(|e| e.into_inner()).reset_parser();
                s.undefined()
            }
            "change" => {
                let ty = MediaType::parse_for_buffer(&a.get(1).to_string()?)
                    .ok_or_else(|| JsError::dom("NotSupportedError", "Unsupported type."))?;
                model.lock().unwrap_or_else(|e| e.into_inner()).change_type(ty);
                s.undefined()
            }
            "mode" => {
                let mode =
                    if a.get(1).to_string()? == "sequence" { AppendMode::Sequence } else { AppendMode::Segments };
                model.lock().unwrap_or_else(|e| e.into_inner()).set_mode(mode);
                s.undefined()
            }
            "window" => {
                model.lock().unwrap_or_else(|e| e.into_inner()).set_window(a.get(1).to_number()?, a.get(2).to_number()?);
                s.undefined()
            }
            "offset" => s.number(model.lock().unwrap_or_else(|e| e.into_inner()).timestamp_offset()),
            "setOffset" => {
                model.lock().unwrap_or_else(|e| e.into_inner()).set_timestamp_offset(a.get(1).to_number()?);
                s.undefined()
            }
            "partial" => s.boolean(model.lock().unwrap_or_else(|e| e.into_inner()).partial_segment()),
            "trackKinds" => {
                let kinds = model
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .track_buffers()
                    .iter()
                    .fold(0u8, |kinds, track| kinds | if track.track().width > 0 { 2 } else { 1 });
                s.number(f64::from(kinds))
            }
            "tracksMeta" => {
                let flat: Vec<_> = model
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .track_buffers()
                    .iter()
                    .flat_map(|track| [s.string(&track.track().id.to_string()), s.boolean(track.track().width > 0)])
                    .collect();
                s.array(&flat)?.value()
            }
            "initialized" => s.boolean(model.lock().unwrap_or_else(|e| e.into_inner()).initialized()),
            "initDuration" => model.lock().unwrap_or_else(|e| e.into_inner()).init_duration().map_or_else(|| s.null(), |t| s.number(t)),
            "highestStart" => model.lock().unwrap_or_else(|e| e.into_inner()).highest_start().map_or_else(|| s.null(), |t| s.number(t)),
            "highestEnd" => s.number(model.lock().unwrap_or_else(|e| e.into_inner()).highest_end()),
            "ranges" => {
                let flat: Vec<_> = model
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .ranges(a.get(1).to_bool())
                    .into_iter()
                    .flat_map(|(a, b)| [s.number(a), s.number(b)])
                    .collect();
                s.array(&flat)?.value()
            }
            "release" => {
                if let Some(list) = registered.upgrade() {
                    list.lock().unwrap_or_else(|e| e.into_inner()).retain(|buf| !Arc::ptr_eq(buf, &model));
                }
                s.undefined()
            }
            _ => return Err(JsError::Type("Unknown coded-buffer operation.".into())),
        };
        Ok(result)
    })?;
    source.buffers.lock().unwrap_or_else(|e| e.into_inner()).push(state);
    Ok(function.value())
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let methods = s.object();
    methods.set_atom(
        "typeKinds",
        s.function("typeKinds", |s, _, a| {
            let kinds = MediaType::parse_for_buffer(&a.get(0).to_string()?)
                .map_or(0, |ty| u8::from(ty.has_audio()) | (u8::from(ty.has_video()) << 1));
            Ok(s.number(f64::from(kinds)))
        })?
        .value(),
    )?;
    methods.set_atom(
        "generatesTimestamps",
        s.function("generatesTimestamps", |s, _, a| {
            let gen_ts = MediaType::parse_for_buffer(&a.get(0).to_string()?).is_some_and(|ty| ty.generates_timestamps());
            Ok(s.boolean(gen_ts))
        })?
        .value(),
    )?;
    methods.set_atom(
        "makeBuffer",
        s.function("makeBuffer", |s, _, a| make_buffer(s, a.get(0), &a.get(1).to_string()?))?.value(),
    )?;
    methods.set_atom(
        "timeRanges",
        s.function("timeRanges", |s, _, a| crate::media::mse_time_ranges(s, a.get(0)))?.value(),
    )?;
    methods.set_atom(
        "updateTimeRanges",
        s.function("updateTimeRanges", |s, _, a| crate::media::mse_update_time_ranges(s, a.get(0), a.get(1)))?.value(),
    )?;
    methods.set_atom(
        "textTrackList",
        s.function("textTrackList", |s, _, _| {
            let page = crate::target::page_of(s)?;
            crate::text_tracks::helper(s, &page, "bufferList", &[])
        })?
        .value(),
    )?;
    methods.set_atom(
        "fire",
        s.function("fire", |s, _, a| {
            let target = s.unwrap::<EventTarget>(a.get(0)).ok_or(JsError::ContextDestroyed)?;
            let ty = a.get(1).to_string()?;
            let event =
                crate::event::EventCore::trusted(&target.page, crate::event::EventInterface::Event, &ty, false, false);
            crate::target::fire(&target.page, target.key, &event);
            Ok(s.undefined())
        })?
        .value(),
    )?;
    crate::video_decoder::install_queue_tasks(s, &methods)?;
    methods.set_atom("isWorker", s.boolean(crate::worker_scope::is_worker(s)))?;
    Ok(methods)
}
