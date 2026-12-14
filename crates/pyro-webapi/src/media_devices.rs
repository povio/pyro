//! `navigator.mediaDevices` (`MediaDevices`, Media Capture and Streams): made in JS
//! (media_devices.js). pyro has no capture device, so `enumerateDevices()` lists none and
//! `getUserMedia()` rejects with NotFoundError, as Chrome does on a machine without devices, unless
//! the embedder asked for the fake devices (`pyro serve --use-fake-device-for-media-stream`, Chrome's
//! switch of the same name): then a synthetic camera and microphone exist (media_stream.js) whose frames
//! and samples are computed, never a real capture. `[SecureContext]` (`crate::secure_context`).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use pyro_js::{JsError, JsResult, Object, Scope, Value};

use crate::lazy_module::LazyModule;
use crate::page::PageDom;

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpMediaDevices",
    source: include_str!("media_devices.js"),
    url: "pyro://internal/media_devices.js",
    natives: Some(natives),
};

static FAKE_DEVICES: AtomicBool = AtomicBool::new(false);

/// Embedder option: offer the fake camera and microphone (default off). Set before any page exists.
pub fn set_fake_devices(on: bool) {
    FAKE_DEVICES.store(on, Ordering::Relaxed);
}

pub(crate) fn fake_devices() -> bool {
    FAKE_DEVICES.load(Ordering::Relaxed)
}

static ORIGIN_DEVICE_SALTS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();

fn device_salts() -> &'static Mutex<HashMap<String, u64>> {
    ORIGIN_DEVICE_SALTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Rotates the per-origin `MediaDeviceInfo.deviceId` salt when site data/cookies are cleared.
pub fn rotate_origin_device_salt(origin: &str) {
    let mut map = device_salts().lock().unwrap_or_else(|e| e.into_inner());
    let entry = map.entry(origin.to_owned()).or_insert(0);
    *entry = entry.wrapping_add(1);
}

pub(crate) fn origin_device_salt(origin: &str) -> String {
    let epoch = device_salts().lock().unwrap_or_else(|e| e.into_inner()).get(origin).copied().unwrap_or(0);
    format!("{origin}#{epoch}")
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    let active = s.function("active", |s, _, _| {
        Ok(s.boolean(crate::target::page_of(s).is_ok_and(|p| p.is_fully_active())))
    })?;
    native.set_atom("active", active.value())?;
    // The media stream module's helpers (getUserMedia, the device list, ...), called as `stream(name, ...args)`.
    let stream = s.function("stream", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let name = a.get(0).to_string()?;
        let rest: Vec<Value<'_>> = (1..a.len()).map(|i| a.get(i)).collect();
        crate::media_stream::stream_helper(s, &page, &name, &rest)
    })?;
    native.set_atom("stream", stream.value())?;
    let when_activated = s.function("whenActivated", |s, _, a| {
        let page = crate::target::page_of(s)?;
        crate::lifecycle::defer_js_until_activated(s, &page, a.get(0))
    })?;
    native.set_atom("whenActivated", when_activated.value())?;
    let resolve_in_task = s.function("resolveInTask", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let deferred = s.deferred()?;
        let promise = deferred.promise.get(s);
        let value = pyro_js::Persistent::new(s, a.get(0));
        let realm = s.realm().downgrade();
        page.post_task(Box::new(move || {
            let _keep = &value;
            if let Some(realm) = realm.upgrade() {
                if let Ok(s) = realm.scope() {
                    let _ = deferred.resolve(&s, value.get(&s));
                }
            }
        }));
        Ok(promise)
    })?;
    native.set_atom("resolveInTask", resolve_in_task.value())?;
    Ok(native)
}

/// `MediaDevices` on a window global (absent outside a secure context).
pub(crate) fn define_globals<W>(def: &mut pyro_js::ClassDef<W>)
where
    W: pyro_js::JsClass,
    W::Data: crate::window::WindowHost,
{
    // `MediaDeviceInfo` and `InputDeviceInfo` are made by media_stream.js (they share its device model).
    def.global_value_accessor(
        "MediaDevices",
        |s, w| {
            let page = crate::window::WindowHost::page(w);
            if !crate::secure_context::secure(s, page) {
                return Ok(s.undefined());
            }
            MODULE.global(s, page, "MediaDevices")
        },
        |s, w, value| crate::lazy_module::replace(s, crate::window::WindowHost::page(w), "MediaDevices", value),
    );
    def.global_value_accessor(
        "MediaDeviceInfo",
        |s, w| device_info_global(s, w, "MediaDeviceInfo"),
        |s, w, value| crate::lazy_module::replace(s, crate::window::WindowHost::page(w), "MediaDeviceInfo", value),
    );
    def.global_value_accessor(
        "InputDeviceInfo",
        |s, w| device_info_global(s, w, "InputDeviceInfo"),
        |s, w, value| crate::lazy_module::replace(s, crate::window::WindowHost::page(w), "InputDeviceInfo", value),
    );
}

/// `MediaDeviceInfo` or `InputDeviceInfo` of media_stream.js (`[SecureContext]`).
fn device_info_global<'s, D: crate::window::WindowHost>(s: &Scope<'s>, w: &D, name: &str) -> JsResult<Value<'s>> {
    let page = crate::window::WindowHost::page(w);
    if !crate::secure_context::secure(s, page) {
        return Ok(s.undefined());
    }
    let value = crate::media_stream::MODULE.module(s, page)?.get(name)?;
    crate::lazy_module::replace(s, page, name, value)?;
    Ok(value)
}

/// `navigator.mediaDevices`: the realm's `MediaDevices` in a secure context.
pub(crate) fn media_devices<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    if page.is_disposed() {
        return Err(JsError::ContextDestroyed);
    }
    if !crate::secure_context::secure(s, page) {
        return Ok(s.undefined());
    }
    MODULE.module(s, page)?.get("mediaDevices")
}
