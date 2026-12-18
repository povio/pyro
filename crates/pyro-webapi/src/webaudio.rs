//! Web Audio: `AudioContext`, `OfflineAudioContext`, `AudioBuffer`, the
//! source nodes (`AudioBufferSourceNode`, `OscillatorNode`,
//! `ConstantSourceNode`), `GainNode` and `AudioParam` automation, made in JS
//! (webaudio.js) on a realm's first use of any of them.
//!
//! An `OfflineAudioContext` renders its graph in blocks (128 frames by default) when
//! `startRendering()` runs. A real-time `AudioContext` has no output device:
//! its `currentTime` advances on the document clock while it runs and its
//! sources end on time; the graph is computed for the quanta that clock passed
//! only while something observes it (a worklet node, a script processor, an
//! analyser), and what reaches the destination is dropped.
//!
//! `decodeAudioData` decodes with pyro-media (Symphonia and opus-pure) on a
//! thread of its own, made for the call, and resamples to the context's
//! rate; the promise settles in a task on the page's thread.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use pyro_js::sys;
use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Persistent, Scope, Value, WeakRealm};
use rustc_hash::FxHashMap;

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::page::PageDom;
use crate::window::WindowHost;

static MODULE: LazyModule = LazyModule {
    key: "lpWebAudio",
    source: include_str!("webaudio.js"),
    url: "pyro://internal/webaudio.js",
    natives: Some(natives),
};

/// Adds the lazy interface names to pyro-browser's `Window` class.
pub(crate) fn define_globals<W>(def: &mut ClassDef<W>)
where
    W: JsClass,
    W::Data: WindowHost,
{
    lazy_globals!(
        def,
        MODULE,
        "BaseAudioContext",
        "AudioContext",
        "AudioPlaybackStats",
        "OfflineAudioContext",
        "AudioBuffer",
        "AudioParam",
        "AudioNode",
        "AudioDestinationNode",
        "AudioScheduledSourceNode",
        "AudioBufferSourceNode",
        "OscillatorNode",
        "PeriodicWave",
        "ConstantSourceNode",
        "GainNode",
        "WaveShaperNode",
        "AnalyserNode",
        "DelayNode",
        "ConvolverNode",
        "DynamicsCompressorNode",
        "StereoPannerNode",
        "PannerNode",
        "AudioListener",
        "BiquadFilterNode",
        "IIRFilterNode",
        "ChannelMergerNode",
        "ChannelSplitterNode",
        "OfflineAudioCompletionEvent",
        "AudioParamMap",
        "AudioWorkletNode",
        "AudioProcessingEvent",
        "ScriptProcessorNode",
        "MediaStreamAudioDestinationNode",
        "MediaStreamAudioSourceNode",
        "MediaStreamTrackAudioSourceNode",
        "MediaElementAudioSourceNode",
        "AudioSinkInfo",
    );
}

/// Decodes in flight: their realm and the JS completion callback.
struct Pending {
    realm: WeakRealm,
    done: Persistent,
}

thread_local! {
    static PENDING: RefCell<FxHashMap<u32, Pending>> = RefCell::new(FxHashMap::default());
    static NEXT: Cell<u32> = const { Cell::new(1) };
}

type Decoded = Result<(u32, Vec<Vec<f32>>), String>;

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let natives = s.object();
    natives.set_atom(
        "foreignImpulseInfo",
        s.function("foreignImpulseInfo", |s, _, a| {
            let value = a.get(0);
            let Some(owner) = value.as_object().and_then(|o| s.object_realm(o)) else { return Ok(s.undefined()) };
            if owner.id() == s.realm_id() || owner.is_disposed() {
                return Ok(s.undefined());
            }
            let scope = owner.scope()?;
            let page = crate::target::page_of(&scope)?;
            let Some(module) = MODULE.existing(&scope, &page)? else { return Ok(s.undefined()) };
            let info = module
                .get_atom("localImpulseInfo")?
                .as_object()
                .expect("private Web Audio module")
                .call(None, &[value])?;
            Ok(Persistent::new(&scope, info).get(s))
        })?
        .value(),
    )?;
    // `getOutputTimestamp` of another realm's AudioContext (an iframe's method called on this
    // realm's context): the owner module's `localOutputTimestamp`, its result handed over.
    natives.set_atom(
        "foreignOutputTimestamp",
        s.function("foreignOutputTimestamp", |s, _, a| {
            let value = a.get(0);
            let Some(owner) = value.as_object().and_then(|o| s.object_realm(o)) else { return Ok(s.undefined()) };
            if owner.id() == s.realm_id() || owner.is_disposed() {
                return Ok(s.undefined());
            }
            let scope = owner.scope()?;
            let page = crate::target::page_of(&scope)?;
            let Some(module) = MODULE.existing(&scope, &page)? else { return Ok(s.undefined()) };
            let stamp = module
                .get_atom("localOutputTimestamp")?
                .as_object()
                .expect("private Web Audio module")
                .call(None, &[value])?;
            Ok(Persistent::new(&scope, stamp).get(s))
        })?
        .value(),
    )?;
    // HTML "fully active": false once the document was replaced or its frame removed (its contexts
    // are closed, their constructors throw and their promises reject).
    natives.set_atom(
        "fullyActive",
        s.function("fullyActive", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?.value(),
    )?;
    natives.set_atom("makeConvolver", s.function("makeConvolver", make_convolver)?.value())?;
    // The Media Capture module's side of MediaStreamAudioDestinationNode / SourceNode: an audio track over
    // a source object (media_stream.js protocol), the source behind a track, and the audio output ids.
    natives.set_atom(
        "makeAudioTrack",
        s.function("makeAudioTrack", |s, _, a| {
            let page = crate::target::page_of(s)?;
            crate::media_stream::stream_helper(s, &page, "makeTrack", &[s.string("audio"), a.get(0)])
        })?
        .value(),
    )?;
    natives.set_atom(
        "streamTrackSource",
        s.function("streamTrackSource", |s, _, a| {
            let page = crate::target::page_of(s)?;
            crate::media_stream::stream_helper(s, &page, "trackSource", &[a.get(0)])
        })?
        .value(),
    )?;
    natives.set_atom(
        "outputDeviceIds",
        s.function("outputDeviceIds", |s, _, _| {
            let page = crate::target::page_of(s)?;
            crate::media_stream::stream_helper(s, &page, "outputDeviceIds", &[])
        })?
        .value(),
    )?;
    natives.set_atom(
        "speakerSelectionAllowed",
        s.function("speakerSelectionAllowed", |s, _, _| {
            let page = crate::target::page_of(s)?;
            Ok(s.boolean(crate::permissions_policy::check_feature(s, &page, "speaker-selection")))
        })?
        .value(),
    )?;
    let decode = s.function("decode", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let bytes = crate::encoding::buffer_source_bytes(s, a.get(0))?.unwrap_or_default();
        let rate = a.get(1).to_number()?;
        let rate = if rate.is_finite() && rate > 0.0 { rate as u32 } else { 48_000 };
        let done = a.get(2);
        if !done.is_function() {
            return Err(JsError::Type("decode: no callback".into()));
        }
        let id = NEXT.with(|n| {
            let id = n.get();
            n.set(id.wrapping_add(1).max(1));
            id
        });
        PENDING.with(|p| {
            p.borrow_mut().insert(id, Pending { realm: s.realm().downgrade(), done: Persistent::new(s, done) })
        });
        start(&page, id, bytes, rate);
        Ok(s.undefined())
    })?;
    natives.set_atom("decode", decode.value())?;
    let activated = s.function("activated", |s, _this, _a| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(crate::media::webaudio_autoplay_allowed(&page)))
    })?;
    natives.set_atom("activated", activated.value())?;
    // `media-playback-while-not-visible`: the document's policy disables it and its frame is not
    // rendered now (a context does not run, `resume()` rejects).
    let blocked = s.function("mediaBlocked", |s, _this, _a| {
        let page = crate::target::page_of(s)?;
        let blocked = crate::media::frame_hidden_by_policy(&page);
        if blocked {
            page.media_audio_blocked.set(true);
        }
        Ok(s.boolean(blocked))
    })?;
    natives.set_atom("mediaBlocked", blocked.value())?;
    let can_update_stats = s.function("canUpdatePlaybackStats", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean((page.is_fully_active() && !page.is_hidden()) || matches!(
            crate::navigator_extras::permission_state(&page, "microphone"),
            crate::navigator_extras::PermissionSetting::Granted
        )))
    })?;
    natives.set_atom("canUpdatePlaybackStats", can_update_stats.value())?;
    // A timer that does not keep the page busy (a real-time context's
    // sources end on it, as media playback timers do): (ms, fn) -> id.
    let timer = s.function("timer", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let ms = a.get(0).to_number()?;
        let delay = crate::util::delay_from_ms(ms);
        let callback = Persistent::new(s, a.get(1));
        let realm = s.realm().downgrade();
        let Some(hooks) = page.hooks() else { return Ok(s.number(-1.0)) };
        let id = hooks.set_media_timer(
            delay,
            Box::new(move || {
                let Some(realm) = realm.upgrade() else { return };
                let Ok(s) = realm.scope() else { return };
                if let Some(f) = callback.get(&s).as_object() {
                    if let Err(e) = f.call(None, &[]) {
                        s.report_exception(&e);
                    }
                }
            }),
        );
        Ok(s.number(id.map_or(-1.0, |id| id as f64)))
    })?;
    natives.set_atom("timer", timer.value())?;
    let clear = s.function("clearTimer", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let id = a.get(0).to_number()?;
        if id >= 0.0 {
            if let Some(hooks) = page.hooks() {
                hooks.clear_media_timer(id as u64);
            }
        }
        Ok(s.undefined())
    })?;
    natives.set_atom("clearTimer", clear.value())?;
    // audioWorklet(sampleRate, quantum) -> [AudioWorklet, host getter] (crate::audio_worklet) for one context.
    let audio_worklet = s.function("audioWorklet", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let rate = a.get(0).to_number()?;
        let quantum = a.get(1).to_number()?;
        crate::audio_worklet::make(s, &page, rate, quantum)
    })?;
    natives.set_atom("audioWorklet", audio_worklet.value())?;
    // mediaElementAudio(el, sampleRate) -> Float32Array[] | null (decoded PCM for MediaElementAudioSourceNode).
    let media_audio = s.function("mediaElementAudio", |s, _this, a| {
        let Some(bytes) = crate::media::clean_audio_bytes(s, a.get(0)) else {
            return Ok(s.null());
        };
        let rate = (a.get(1).to_number()? as u32).max(1);
        let Ok((_, channels)) = self::decode(&bytes, rate) else {
            return Ok(s.null());
        };
        let values = channels.iter().map(|ch| float32_array(s, ch)).collect::<JsResult<Vec<_>>>()?;
        Ok(s.array(&values)?.value())
    })?;
    natives.set_atom("mediaElementAudio", media_audio.value())?;
    // BaseAudioContext.audioWorklet is [SecureContext].
    let page = crate::target::page_of(s)?;
    natives.set_atom("secureContext", s.boolean(crate::secure_context::secure(s, &page)))?;
    Ok(natives)
}

/// Copy a binding-owned Float32Array before doing any more JS work.
fn samples(s: &Scope<'_>, value: Value<'_>) -> JsResult<Vec<f32>> {
    let bytes = crate::encoding::buffer_source_bytes(s, value)?
        .ok_or_else(|| JsError::Type("Expected convolution samples".into()))?;
    Ok(bytes.chunks_exact(4).map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]])).collect())
}

fn make_convolver<'s>(s: &Scope<'s>, _this: Value<'s>, args: pyro_js::Args<'s>) -> JsResult<Value<'s>> {
    use pyro_media::convolution::Convolver;
    let channels = args.get(0).as_object().ok_or_else(|| JsError::Type("Expected impulse channels".into()))?;
    let count = channels.get_atom("length")?.to_number()? as u32;
    if !matches!(count, 1 | 2 | 4) {
        return Err(JsError::Type("Invalid impulse channel count".into()));
    }
    let mut ir = Vec::with_capacity(count as usize);
    for ch in 0..count {
        ir.push(samples(s, channels.get_index(ch)?)?);
    }
    let rate = args.get(1).to_number()?;
    let engine =
        Convolver::new(&ir, rate, args.get(2).to_bool()).ok_or_else(|| JsError::Type("Invalid impulse data".into()))?;
    if let Some(report) = sys::spi::get().report_extra_memory_cost {
        // SAFETY: this is the live calling context on its owning thread.
        unsafe {
            report(s.ctx(), engine.heap_bytes());
        }
    }
    let engine = RefCell::new(engine);
    Ok(s.function("renderConvolution", move |s, _, args| {
        let left = samples(s, args.get(0))?;
        let right = if args.get(1).is_undefined() { None } else { Some(samples(s, args.get(1))?) };
        if right.as_ref().is_some_and(|channel| channel.len() != left.len()) {
            return Err(JsError::Type("Mismatched convolution channel lengths".into()));
        }
        let mut out = [vec![0.; left.len()], vec![0.; left.len()]];
        let [out_left, out_right] = &mut out;
        let count =
            engine.borrow_mut().render_block(&left, right.as_deref(), args.get(2).to_bool(), out_left, out_right);
        let values = out[..count].iter().map(|ch| float32_array(s, ch)).collect::<JsResult<Vec<_>>>()?;
        Ok(s.array(&values)?.value())
    })?
    .value())
}

fn decode(bytes: &[u8], rate: u32) -> Decoded {
    let decoded = pyro_media::audio::decode(bytes)?;
    // A result longer than an AudioBuffer can be (its length is an unsigned long) is a decode error,
    // found before the resampler allocates it.
    let frames = decoded.len() as u128;
    if decoded.sample_rate != rate && frames * u128::from(rate) / u128::from(decoded.sample_rate.max(1)) > u128::from(u32::MAX) {
        return Err("the resampled audio is longer than an AudioBuffer can be".into());
    }
    let channels = if decoded.sample_rate == rate {
        decoded.channels
    } else {
        decoded.channels.iter().map(|c| pyro_media::audio::resample(c, decoded.sample_rate, rate)).collect()
    };
    Ok((rate, channels))
}

/// Decodes on a thread of its own when the embedder can post back, else in
/// a task.
fn start(page: &Rc<PageDom>, id: u32, bytes: Vec<u8>, rate: u32) {
    if let Some(poster) = page.remote_poster() {
        let spawned = std::thread::Builder::new().name("pyro-audio-decode".into()).spawn(move || {
            let result = decode(&bytes, rate);
            poster(Box::new(move || finish(id, result)));
        });
        if spawned.is_ok() {
            return;
        }
        // Out of threads: the decode fails as a decode error would.
        page.post_task(Box::new(move || finish(id, Err("could not start decoding".into()))));
        return;
    }
    page.post_task(Box::new(move || finish(id, decode(&bytes, rate))));
}

/// Hands a decode's result to its JS callback: `(null, [rate, ...channels])`
/// or `(message)`.
fn finish(id: u32, result: Decoded) {
    let Some(pending) = PENDING.with(|p| p.borrow_mut().remove(&id)) else { return };
    let Some(realm) = pending.realm.upgrade() else { return };
    let Ok(s) = realm.scope() else { return };
    let run = || -> JsResult<()> {
        let Some(done) = pending.done.get(&s).as_object() else { return Ok(()) };
        match result {
            Ok((rate, channels)) => {
                let mut values = vec![s.number(f64::from(rate))];
                for channel in &channels {
                    values.push(float32_array(&s, channel)?);
                }
                let list = s.array(&values)?;
                done.call(None, &[s.null(), list.value()])?;
            }
            Err(message) => {
                done.call(None, &[s.string(&message)])?;
            }
        }
        Ok(())
    };
    if let Err(e) = run() {
        s.report_exception(&e);
    }
}

/// A new `Float32Array` holding `samples`.
fn float32_array<'s>(s: &Scope<'s>, samples: &[f32]) -> JsResult<Value<'s>> {
    let ctx = s.ctx();
    let mut exc = std::ptr::null();
    // SAFETY: JSObjectMakeTypedArray allocates a zeroed array of
    // `samples.len()` floats owned by JSC; they are copied in before control
    // returns to JS.
    unsafe {
        let obj = sys::JSObjectMakeTypedArray(ctx, sys::kJSTypedArrayTypeFloat32Array, samples.len(), &mut exc);
        if !exc.is_null() || obj.is_null() {
            return Err(JsError::Range("Array buffer allocation failed".into()));
        }
        if !samples.is_empty() {
            let ptr = sys::JSObjectGetTypedArrayBytesPtr(ctx, obj, &mut exc) as *mut f32;
            if !exc.is_null() {
                return Err(JsError::Range("Array buffer allocation failed".into()));
            }
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(samples.as_ptr(), ptr, samples.len());
            }
        }
        Ok(Value::from_raw(ctx, obj as sys::JSValueRef))
    }
}

/// The document's frame became rendered or not rendered while its permissions policy disables
/// `media-playback-while-not-visible` (`crate::media::refresh_frame_rendered`): running
/// real-time contexts of the main-world realm are interrupted, interrupted ones run again.
/// Nothing happens in a realm that never made the module (no contexts).
pub(crate) fn frame_rendered_changed(page: &Rc<PageDom>, rendered: bool) {
    let Some(realm) = page.main_world_realm() else { return };
    let Ok(s) = realm.scope() else { return };
    let Ok(Some(module)) = MODULE.existing(&s, page) else { return };
    let Some(notify) = module.get_atom("frameRendered").ok().and_then(|v| v.as_object()) else { return };
    if let Err(e) = notify.call(None, &[s.boolean(rendered)]) {
        s.report_exception(&e);
    }
}

/// Returns whether `value` is an `AudioContext` instance created by this module.
pub(crate) fn is_audio_context<'s>(s: &Scope<'s>, page: &Rc<PageDom>, value: Value<'s>) -> JsResult<bool> {
    let Some(module) = MODULE.existing(s, page)? else { return Ok(false) };
    let Some(ctor) = module.get("AudioContext")?.as_object() else { return Ok(false) };
    value.instance_of(ctor)
}

/// This module's part of [`crate::thread_state::reset_thread`]: what of its
/// per-thread state still holds something, if any does.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    if PENDING.with(|p| !p.borrow().is_empty()) {
        return Some("webaudio::PENDING");
    }
    NEXT.set(1);
    None
}
