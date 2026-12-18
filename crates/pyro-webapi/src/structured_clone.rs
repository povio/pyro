//! Bounded in-realm value cloning. JS owns temporary graph roots; native checks
//! reject proxies and host wrappers without consulting user properties.
use pyro_js::{JsError, JsResult, Persistent, Scope};

/// `setup` is `[makeStub, wasmTracker]` from install.js `structuredClone`.
/// Defers evaluating `structured_clone.js` (34 KB) until the realm actually
/// invokes `structuredClone`, `postMessage`, `MessagePort`, or IndexedDB.
pub(crate) fn install(s: &Scope<'_>, _page: &crate::page::PageDom, setup: pyro_js::Value<'_>) -> JsResult<()> {
    let pair = setup.as_object().ok_or(JsError::ContextDestroyed)?;
    let make_stub = pair.get_index(0)?.as_object().ok_or(JsError::ContextDestroyed)?;
    let tracker = pair.get_index(1)?;
    let helpers = pair.get_index(2)?;
    s.keep_value("structured clone tracker", tracker);
    s.keep_value("structured clone helpers", helpers);
    if s.global_data::<crate::worker_scope::DedicatedWorkerGlobalScope>().is_some()
        || s.global_data::<crate::worker_scope::SharedWorkerGlobalScope>().is_some()
        || s.global_data::<crate::worker_scope::ServiceWorkerGlobalScope>().is_some()
    {
        return Ok(());
    }
    let init = s.function("structuredCloneInit", |s, _, _| {
        let page = crate::target::page_of(s)?;
        if let Some(f) = s.kept_value("structured clone public") {
            return Ok(f);
        }
        ensure_installed(s, &page, true)?;
        s.kept_value("structured clone public")
            .ok_or_else(|| JsError::dom("NotSupportedError", "structuredClone is unavailable in this realm"))
    })?;
    let stub = make_stub.call(None, &[init.value()])?;
    s.global().set_atom("structuredClone", stub)
}

/// Installs only the internal clone function (used by `MessagePort` / `clone_into`) in realms
/// like `AudioWorkletGlobalScope` that do not expose `globalThis.structuredClone`.
pub(crate) fn install_internal(s: &Scope<'_>, page: &crate::page::PageDom) -> JsResult<()> {
    ensure_installed(s, page, false).map(|_| ())
}

fn ensure_installed<'s>(
    s: &Scope<'s>,
    page: &crate::page::PageDom,
    cache_public: bool,
) -> JsResult<pyro_js::Object<'s>> {
    if let Some(clone) = page.structured_clones.borrow().get(&s.realm_id()).map(|p| p.get(s)) {
        if let Some(obj) = clone.as_object() {
            return Ok(obj);
        }
    }
    let factory = s.eval(include_str!("structured_clone.js"), Some("pyro://internal/structured_clone.js"), 1)?;
    let tracker = s.kept_value("structured clone tracker").unwrap_or_else(|| s.undefined());
    install_with_global(s, page, factory, tracker, cache_public)
}

fn install_with_global<'s>(
    s: &Scope<'s>,
    page: &crate::page::PageDom,
    factory: pyro_js::Value<'s>,
    tracker: pyro_js::Value<'s>,
    cache_public: bool,
) -> JsResult<pyro_js::Object<'s>> {
    // One native function serves the JS clone: `guard(value)` says whether
    // `value` is an ordinary object (no proxy, no host wrapper); with a mode
    // it is structured_clone.js's `host` (serializable/transferable hosts).
    let guard = s.function("cloneObjectGuard", |s, _, args| {
        let value = args.get(0);
        if args.len() > 1 {
            return match args.get(1).to_number()? as u32 {
                0 => {
                    // A FileSystemHandle: a new handle of the same entry. Its
                    // delivery depends on the receiving context (origin and
                    // secure context), so the message stays serialized until
                    // the receiver deserializes it (`messageerror` if refused).
                    if let Some(handle) = crate::opfs::handle_of(s, value) {
                        if let Some(marker) = args.get(3).as_object() {
                            marker.set_index(0, s.boolean(true))?;
                            return Ok(value);
                        }
                        if args.get(3).is_boolean() && args.get(3).to_bool() {
                            return Ok(value);
                        }
                        return crate::opfs::clone_handle(s, &handle);
                    }
                    if let Some(resource) = CodecResource::parts(s, value)? {
                        if args.get(2).to_bool() {
                            return Err(JsError::dom("DataCloneError", "WebCodecs resources cannot be serialized for storage."));
                        }
                        if let Some(marker) = args.get(3).as_object() {
                            marker.set_index(0, s.boolean(true))?;
                        }
                        return resource.wrap(s);
                    }
                    if let Some((kind, parts)) = crate::dom_rect::rect_parts(s, value) {
                        let data = crate::dom_rect::DomRectData::new(parts[0], parts[1], parts[2], parts[3]);
                        return Ok(if kind == "DOMRect" {
                            s.wrap_fresh::<crate::dom_rect::DomRect>(data, None)?.value()
                        } else {
                            s.wrap_fresh::<crate::dom_rect::DomRectReadOnly>(data, None)?.value()
                        });
                    }
                    if let Some(file_copy) = crate::file::clone_host(s, value)? {
                        return Ok(file_copy);
                    }
                    let copy = crate::crypto::clone_platform_object(s, value)?;
                    if !copy.is_undefined() {
                        if let Some(marker) = args.get(3).as_object() {
                            marker.set_index(0, s.boolean(true))?;
                        }
                        return Ok(copy);
                    }
                    Ok(s.undefined())
                }
                1 => Ok(crate::message_channel::prepare_transfer(s, value)?.unwrap_or_else(|| s.undefined())),
                // A platform object the script does not know (CryptoKey,
                // ImageBitmap), or undefined; asked only for a value it would
                // otherwise reject.
                3 => {
                    let copy = crate::crypto::clone_platform_object(s, value)?;
                    if !copy.is_undefined() {
                        // A CryptoKey is `[SecureContext]`: whether the receiver gets it is
                        // decided when it deserializes the message (`messageerror` if not).
                        if let Some(marker) = args.get(3).as_object() {
                            marker.set_index(0, s.boolean(true))?;
                        }
                        return Ok(copy);
                    }
                    match canvas_object(s, value, false)? {
                        Some(object) => crate::canvas::make_canvas_object(s, &object),
                        None => Ok(s.undefined()),
                    }
                }
                // A transferable ImageBitmap or OffscreenCanvas: its copy
                // here (the original is detached by mode 9), else undefined.
                10 => geometry_parts(s, value),
                11 => geometry_from_parts(s, value, args.get(2)),
                8 => {
                    if let Some(bridge) = crate::media_source::clone_handle_bridge(s, value)? {
                        if let Some(marker) = args.get(2).as_object() {
                            marker.set_index(0, s.boolean(true))?;
                        }
                        return crate::media_source::make_handle(s, bridge);
                    }
                    if let Some(track) = crate::media_stream::clone_track(s, value)? {
                        if let Some(marker) = args.get(2).as_object() {
                            marker.set_index(0, s.boolean(true))?;
                        }
                        return Ok(track);
                    }
                    match canvas_object(s, value, true)? {
                        Some(object) => crate::canvas::make_canvas_object(s, &object),
                        None => Ok(s.undefined()),
                    }
                }
                9 => {
                    if !crate::media_source::detach_handle(s, value)
                        && !crate::media_stream::detach_track(s, value)?
                    {
                        detach_canvas_object(s, value)?;
                    }
                    Ok(s.undefined())
                }
                // Snapshot the AudioData transfer now, but only close the
                // sender once graph traversal and validation have succeeded.
                12 => match crate::audio_data::parts(s, value)? {
                    Some(frame) => {
                        if let Some(marker) = args.get(2).as_object() {
                            marker.set_index(0, s.boolean(true))?;
                        }
                        crate::audio_data::wrap(s, &frame)
                    }
                    None => Ok(s.undefined()),
                },
                13 => Ok(s.boolean(crate::audio_data::parts(s, value)?.is_some())),
                // Whether a listed ImageBitmap or OffscreenCanvas can still be transferred, checked
                // once the value is serialized: DataCloneError when a getter detached it meanwhile.
                17 => Ok(s.boolean(
                    crate::media_source::can_transfer_handle(s, value)?
                        || crate::media_stream::can_transfer_track(s, value)?
                        || canvas_object(s, value, true)?.is_some(),
                )),
                14 => {
                    crate::audio_data::detach(s, value);
                    Ok(s.undefined())
                }
                // A VideoFrame was copied: its pixels now live in the message, which only an agent of the same
                // cluster may read, so the message stays serialized until delivery.
                19 => {
                    if let Some(marker) = args.get(2).as_object() {
                        marker.set_index(0, s.boolean(true))?;
                    }
                    Ok(s.undefined())
                }
                // A VideoFrame of another realm (a method called on a frame's window runs in that
                // window's realm): its state made into a frame of this one, when the agent cluster is the same.
                20 => {
                    let Some(frame) = FrameResource::parts(s, value)? else { return Ok(s.undefined()) };
                    if !crate::encoded_chunks::exposed_in(s) || frame.cluster != crate::target::page_of(s)?.agent_cluster() {
                        return Err(JsError::dom("DataCloneError", "The VideoFrame belongs to another agent cluster."));
                    }
                    frame.import(s)
                }
                // This realm's own VideoFrame class, where WebCodecs is exposed.
                22 => {
                    if !crate::encoded_chunks::exposed_in(s) {
                        return Ok(s.undefined());
                    }
                    let page = crate::target::page_of(s)?;
                    crate::canvas::VIDEO_FRAMES.module(s, &page)?.get_atom("VideoFrame")
                }
                // Closes a transferred VideoFrame of any realm once the message is serialized.
                21 => FrameResource::close(s, value).map(|_| s.undefined()),
                // A DOMException of the poster's realm during clone_into's second pass: `[name, message]` read by
                // that realm's own accessors (the receiver's do not know its slots), else undefined.
                23 => dom_exception_parts(s, value),
                // A QuotaExceededError of the poster's realm during clone_into's second pass.
                31 => quota_exceeded_parts(s, value),
                // The recorded bytes of a WebAssembly.Module of another realm of this VM.
                24 => module_bytes_of_other_realm(s, value),
                // `structuredClone` called on another realm's window: HTML "structured clone" deserializes in
                // the receiver's relevant realm, so that realm's clone makes the copy (`[copy]`, or undefined
                // when `value` is not the global of another realm of this VM).
                25 => clone_in_receiver_realm(s, value, args.get(2), args.get(3)),
                // RTCDataChannel transfer & RTCCertificate serialization across Window realms.
                26 => {
                    let res = crate::rtc::rtc_bridge_call(s, "canTransferDataChannel", &[value], false)?;
                    Ok(res.unwrap_or_else(|| s.undefined()))
                }
                27 => {
                    let res = crate::rtc::rtc_bridge_call(s, "prepareDataChannelTransfer", &[value], false)?;
                    Ok(res.unwrap_or_else(|| s.undefined()))
                }
                28 => {
                    let parts = value.as_object().ok_or_else(|| JsError::dom("DataCloneError", "Malformed RTCDataChannel"))?;
                    let res = crate::rtc::rtc_bridge_call(s, "completeDataChannelTransfer", &[parts.get_index(0)?, parts.get_index(1)?], true)?;
                    Ok(res.unwrap_or_else(|| s.undefined()))
                }
                29 => {
                    let res = match crate::rtc::rtc_bridge_call(s, "certParts", &[value], false)? {
                        Some(v) if !v.is_undefined() => Some(v),
                        _ => {
                            let cross = CLONE_SOURCE
                                .with(|c| c.borrow().as_ref().and_then(|w| w.upgrade()))
                                .filter(|r| r.id() != s.realm_id())
                                .or_else(|| {
                                    value
                                        .as_object()
                                        .and_then(|o| s.object_realm(o))
                                        .filter(|r| r.id() != s.realm_id())
                                });
                            if let Some(realm) = cross {
                                let ss = realm.scope()?;
                                crate::rtc::rtc_bridge_call(&ss, "certParts", &[ss.rehome(value)], false)?
                                    .map(|v| s.rehome(v))
                            } else {
                                None
                            }
                        }
                    };
                    Ok(res.unwrap_or_else(|| s.undefined()))
                }
                30 => {
                    let res = crate::rtc::rtc_bridge_call(s, "certFromParts", &[value], true)?;
                    Ok(res.unwrap_or_else(|| s.undefined()))
                }
                32 => {
                    let obj = value
                        .as_object()
                        .ok_or_else(|| JsError::dom("DataCloneError", "Expected SharedArrayBuffer"))?;
                    let contents = s.copy_shared_array_buffer_contents(obj).ok_or_else(|| {
                        JsError::dom("DataCloneError", "SharedArrayBuffer cannot be cloned")
                    })?;
                    s.make_shared_array_buffer(&contents).map(|o| o.value())
                }
                5 => prepare_stream_transfer(s, value),
                6 => complete_stream_transfer(s, value, args.get(2)).map(|()| s.undefined()),
                _ => crate::message_channel::complete_transfer(s, value, args.get(2)).map(|()| s.undefined()),
            };
        }
        let check: JsResult<bool> = (|| Ok(s.is_host_object(value)? || value.has_proxy_target()?))();
        match check {
            Ok(reject) => Ok(s.boolean(!reject)),
            Err(JsError::Unsupported(_)) => {
                Err(JsError::dom("NotSupportedError", "Native clone classification is unavailable"))
            }
            Err(error) => Err(error),
        }
    })?;
    let guard_root = Persistent::new(s, guard.value());
    let fail = s.function("cloneFailure", |_, _, args| {
        let name = if args.get(1).to_bool() { "NotSupportedError" } else { "DataCloneError" };
        Err(JsError::dom(name, args.get(0).to_string()?))
    })?;
    let fail_root = Persistent::new(s, fail.value());
    let dom_exception = s.dom_exception().ok_or(JsError::ContextDestroyed)?;
    let clone_helpers = s.kept_value("structured clone helpers").unwrap_or_else(|| s.undefined());
    let pair = factory
        .as_object()
        .expect("clone factory")
        .call(None, &[guard_root.get(s), fail_root.get(s), dom_exception.value(), tracker, clone_helpers])?;
    let pair = pair.as_object().expect("clone pair");
    let (public, internal) = (pair.get_index(0)?, pair.get_index(1)?);
    // Native users (MessagePort, postMessage) keep the original, unaffected
    // by page reassignment of `structuredClone`; released with the realm/page.
    page.structured_clones.borrow_mut().insert(s.realm_id(), Persistent::new(s, internal));
    if cache_public {
        s.keep_value("structured clone public", public);
    }
    internal.as_object().ok_or_else(|| JsError::dom("NotSupportedError", "structuredClone is unavailable in this realm"))
}

fn invoke_public_with_this<'s>(
    s: &Scope<'s>,
    this: pyro_js::Value<'s>,
    args: &pyro_js::Args<'s>,
) -> JsResult<pyro_js::Value<'s>> {
    let page = crate::target::page_of(s)?;
    let f = match s.kept_value("structured clone public").and_then(|v| v.as_object()) {
        Some(f) => f,
        None => {
            ensure_installed(s, &page, true)?;
            s.kept_value("structured clone public")
                .and_then(|v| v.as_object())
                .ok_or_else(|| JsError::dom("NotSupportedError", "structuredClone is unavailable in this realm"))?
        }
    };
    let argv: Vec<_> = (0..args.len()).map(|i| args.get(i)).collect();
    f.call(this.as_object(), &argv)
}

pub(crate) fn invoke_public<'s>(s: &Scope<'s>, args: &pyro_js::Args<'s>) -> JsResult<pyro_js::Value<'s>> {
    invoke_public_with_this(s, s.undefined(), args)
}

pub(crate) fn realm_clone<'s>(s: &Scope<'s>) -> JsResult<pyro_js::Object<'s>> {
    let page = crate::target::page_of(s)?;
    ensure_installed(s, &page, true)
}

/// StructuredSerializeWithTransfer + deserialize into `s`'s realm, with
/// `options` the `structuredClone` options argument (`{transfer}`). `value`
/// may come from another realm of the VM (a frame or popup posting here).
pub(crate) fn clone_value<'s>(
    s: &Scope<'s>,
    value: pyro_js::Value<'s>,
    options: pyro_js::Value<'s>,
) -> JsResult<pyro_js::Value<'s>> {
    realm_clone(s)?.call(None, &[value, options])
}

/// Clone a value for persistent storage, observing member access in graph order.
pub(crate) fn clone_for_storage<'s>(s: &Scope<'s>, value: pyro_js::Value<'s>) -> JsResult<pyro_js::Value<'s>> {
    let unused = s.undefined();
    realm_clone(s)?.call(None, &[value, unused, unused, unused, unused, unused, s.boolean(true)])
}

/// [`clone_value`] that also returns the new ports of the transferred
/// MessagePorts, in transfer-list order (a `MessageEvent`'s `ports`).
pub(crate) fn clone_with_ports<'s>(
    s: &Scope<'s>,
    value: pyro_js::Value<'s>,
    options: pyro_js::Value<'s>,
) -> JsResult<(pyro_js::Value<'s>, pyro_js::Object<'s>)> {
    let ports = s.array(&[])?;
    let value = realm_clone(s)?.call(None, &[value, options, ports.value()])?;
    Ok((value, ports))
}

thread_local! {
    /// The poster's realm while [`clone_into`] clones its first copy into
    /// the receiver: the streams that copy holds are the poster realm's, so
    /// that realm's streams module transfers them.
    static CLONE_SOURCE: std::cell::RefCell<Option<pyro_js::WeakRealm>> = const { std::cell::RefCell::new(None) };
}

/// Runs `f` with the scope of the realm whose streams module knows `value`
/// (`s`'s, or the poster's during [`clone_into`]'s second pass) and that
/// module's transfer kind, or returns `None`.
fn with_stream_realm<'s, T>(
    s: &Scope<'s>,
    value: pyro_js::Value<'s>,
    f: impl for<'x> FnOnce(&Scope<'x>, pyro_js::Value<'x>, String) -> JsResult<T>,
) -> JsResult<Option<T>> {
    if let Some(kind) = crate::streams::transfer_kind(s, value)? {
        let kind = kind.to_string()?;
        return f(s, value, kind).map(Some);
    }
    let source = CLONE_SOURCE.with(|c| c.borrow().as_ref().and_then(|w| w.upgrade()));
    let Some(source) = source.filter(|r| r.id() != s.realm_id()) else { return Ok(None) };
    let ss = source.scope()?;
    let value = ss.rehome(value);
    match crate::streams::transfer_kind(&ss, value)? {
        Some(kind) => {
            let kind = kind.to_string()?;
            f(&ss, value, kind).map(Some)
        }
        None => Ok(None),
    }
}

/// `structuredClone` with `receiver` the global of another realm of this VM (`otherWindow.structuredClone.call(
/// window, v)`): the value is cloned by that realm's own clone, so the copy's constructors and prototypes are the
/// receiver's. A cross-origin WindowProxy is a Proxy of the caller's realm and never matches; a receiver that is
/// not a realm's global object (or whose realm is the function's own) gets undefined and the ordinary clone.
fn clone_in_receiver_realm<'s>(
    s: &Scope<'s>,
    receiver: pyro_js::Value<'s>,
    value: pyro_js::Value<'s>,
    options: pyro_js::Value<'s>,
) -> JsResult<pyro_js::Value<'s>> {
    let Some(object) = receiver.as_object() else { return Ok(s.undefined()) };
    // The common call, on the function's own window: no work.
    if receiver.strict_equals(s.global().value()) {
        return Ok(s.undefined());
    }
    let Some(realm) = s.object_realm(object) else { return Ok(s.undefined()) };
    let target = realm.scope()?;
    let denied = || JsError::dom("SecurityError", "Blocked a frame from accessing a cross-origin frame.");
    // A WindowProxy of another origin is no window this one may clone for (the proxy lives in the caller's
    // realm, so the checks below would not see another realm in it): SecurityError before any work.
    if target.is_cross_origin_window(object) {
        return Err(denied());
    }
    // A popup handle: the popup's own window while it is accessible (Chrome clones in its realm),
    // a SecurityError once it is cross-origin or closed.
    let receiver = if target.is_popup_window_proxy(object) {
        match target.accessible_popup_window(object) {
            Ok(Some(window)) => s.rehome_object(window).value(),
            _ => return Err(denied()),
        }
    } else {
        receiver
    };
    let Some(realm) = receiver.as_object().and_then(|o| s.object_realm(o)) else { return Ok(s.undefined()) };
    if realm.id() == s.realm_id() {
        return Ok(s.undefined());
    }
    let target = realm.scope()?;
    if !receiver.strict_equals(target.global().value()) {
        return Ok(s.undefined());
    }
    let clone = realm_clone(&target)?;
    let copy = clone.call(None, &[target.rehome(value), target.rehome(options)])?;
    let copy = Persistent::new(&target, copy);
    Ok(s.array(&[copy.get(s)])?.value())
}

/// The bytes install.js recorded for the WebAssembly.Module `value`, asked of the realm that made it:
/// `window.postMessage` and `MessagePort.postMessage` run in the receiver's realm, so a module of
/// the poster's (another realm of the VM) is not in the running realm's record. Undefined when it
/// is not a recorded module.
fn module_bytes_of_other_realm<'s>(s: &Scope<'s>, value: pyro_js::Value<'s>) -> JsResult<pyro_js::Value<'s>> {
    let Some(realm) = value.as_object().and_then(|object| s.object_realm(object)) else { return Ok(s.undefined()) };
    let scope = realm.scope()?;
    let Some(modules) = scope.kept_value("structured clone tracker").and_then(|v| v.as_object()) else {
        return Ok(s.undefined());
    };
    let Some(bytes_of) = modules.get_atom("bytesOf")?.as_object() else { return Ok(s.undefined()) };
    let bytes = bytes_of.call(None, &[scope.rehome(value)])?;
    Ok(Persistent::new(&scope, bytes).get(s))
}

/// Read geometry slots in the source realm and construct copies in the receiving realm.
fn geometry_parts<'s>(s: &Scope<'s>, value: pyro_js::Value<'s>) -> JsResult<pyro_js::Value<'s>> {
    if let Some((kind, parts)) = crate::dom_rect::rect_parts(s, value) {
        let nums = s.array(&[s.number(parts[0]), s.number(parts[1]), s.number(parts[2]), s.number(parts[3])])?;
        return Ok(s.array(&[s.string(kind), nums.value()])?.value());
    }
    let Some(realm) = value.as_object().and_then(|object| s.object_realm(object)) else { return Ok(s.undefined()) };
    let scope = realm.scope()?;
    let page = crate::target::page_of(&scope)?;
    let Some(module) = crate::canvas::MODULE.existing(&scope, &page)? else { return Ok(s.undefined()) };
    let describe = module.get_atom("geometryParts")?.as_object().ok_or(JsError::ContextDestroyed)?;
    let result = describe.call(None, &[scope.rehome(value)])?;
    Ok(Persistent::new(&scope, result).get(s))
}

fn geometry_from_parts<'s>(s: &Scope<'s>, kind: pyro_js::Value<'s>, values: pyro_js::Value<'s>) -> JsResult<pyro_js::Value<'s>> {
    if let Ok(k) = kind.to_string() {
        if let Some(rect) = crate::dom_rect::rect_from_parts(s, &k, values)? {
            return Ok(rect);
        }
    }
    crate::canvas::MODULE.helper(s, &crate::target::page_of(s)?, "geometryFromParts", &[kind, values])
}

/// The ImageBitmap or OffscreenCanvas `value` as a [`crate::canvas::CanvasObject`]:
/// of `s`'s realm, or of the poster's during [`clone_into`]'s second pass.
fn canvas_object(
    s: &Scope<'_>,
    value: pyro_js::Value<'_>,
    transfer: bool,
) -> JsResult<Option<crate::canvas::CanvasObject>> {
    if let Some(object) = crate::canvas::canvas_object_of(s, value, transfer)? {
        return Ok(Some(object));
    }
    if let Some(realm) = value.as_object().and_then(|o| s.object_realm(o)).filter(|r| r.id() != s.realm_id()) {
        let os = realm.scope()?;
        if let Some(object) = crate::canvas::canvas_object_of(&os, os.rehome(value), transfer)? {
            return Ok(Some(object));
        }
    }
    let source = CLONE_SOURCE.with(|c| c.borrow().as_ref().and_then(|w| w.upgrade()));
    let Some(source) = source.filter(|r| r.id() != s.realm_id()) else { return Ok(None) };
    let ss = source.scope()?;
    crate::canvas::canvas_object_of(&ss, ss.rehome(value), transfer)
}

/// Clone mode 9: detaches a transferred ImageBitmap or OffscreenCanvas in
/// its realm.
fn detach_canvas_object(s: &Scope<'_>, value: pyro_js::Value<'_>) -> JsResult<()> {
    if crate::canvas::detach_canvas_object(s, value)? {
        return Ok(());
    }
    if let Some(realm) = value.as_object().and_then(|o| s.object_realm(o)).filter(|r| r.id() != s.realm_id()) {
        let os = realm.scope()?;
        if crate::canvas::detach_canvas_object(&os, os.rehome(value))? {
            return Ok(());
        }
    }
    let source = CLONE_SOURCE.with(|c| c.borrow().as_ref().and_then(|w| w.upgrade()));
    if let Some(source) = source.filter(|r| r.id() != s.realm_id()) {
        let ss = source.scope()?;
        crate::canvas::detach_canvas_object(&ss, ss.rehome(value))?;
    }
    Ok(())
}

/// Clone mode 5: for a transferable stream, `[new stream, ...its ports]` in
/// `s`'s realm, the ports not yet entangled; undefined for anything else.
fn prepare_stream_transfer<'s>(s: &Scope<'s>, value: pyro_js::Value<'s>) -> JsResult<pyro_js::Value<'s>> {
    let Some(kind) = with_stream_realm(s, value, |_, _, kind| Ok(kind))? else { return Ok(s.undefined()) };
    let info = s.array(&[])?;
    let ports = s.array(&[])?;
    for i in 0..if kind == "T" { 2 } else { 1 } {
        let port = crate::message_channel::fresh_port(s)?;
        ports.set_index(i, port)?;
        info.set_index(i + 1, port)?;
    }
    info.set_index(0, crate::streams::transfer_in(s, s.string(&kind), ports.value())?)?;
    Ok(info.value())
}

/// Clone mode 23: `[name, message]` of `value` if it is a DOMException of the realm that posted the
/// message being cloned ([`clone_into`]'s second pass); undefined for any other value and outside a
/// cross-realm clone. That realm's structured_clone.js reads it with its own accessors, which throw for
/// an object that is not a real DOMException.
fn dom_exception_parts<'s>(s: &Scope<'s>, value: pyro_js::Value<'s>) -> JsResult<pyro_js::Value<'s>> {
    let source = value
        .as_object()
        .and_then(|object| s.object_realm(object))
        .or_else(|| CLONE_SOURCE.with(|c| c.borrow().as_ref().and_then(|w| w.upgrade())));
    let Some(source) = source.filter(|r| r.id() != s.realm_id()) else { return Ok(s.undefined()) };
    let ss = source.scope()?;
    let Some(read) = realm_clone(&ss)?.get_atom("domParts")?.as_object() else { return Ok(s.undefined()) };
    let parts = read.call(None, &[ss.rehome(value)])?;
    let Some(parts) = parts.as_object() else { return Ok(s.undefined()) };
    let (name, message) = (parts.get_index(0)?.to_string()?, parts.get_index(1)?.to_string()?);
    Ok(s.array(&[s.string(&name), s.string(&message)])?.value())
}

/// Clone mode 31: `[message, quota, requested]` of `value` if it is a QuotaExceededError of the
/// poster's realm; undefined otherwise.
fn quota_exceeded_parts<'s>(s: &Scope<'s>, value: pyro_js::Value<'s>) -> JsResult<pyro_js::Value<'s>> {
    let source = value
        .as_object()
        .and_then(|object| s.object_realm(object))
        .or_else(|| CLONE_SOURCE.with(|c| c.borrow().as_ref().and_then(|w| w.upgrade())));
    let Some(source) = source.filter(|r| r.id() != s.realm_id()) else { return Ok(s.undefined()) };
    let ss = source.scope()?;
    let Some(read) = realm_clone(&ss)?.get_atom("qeeParts")?.as_object() else { return Ok(s.undefined()) };
    let parts = read.call(None, &[ss.rehome(value)])?;
    let Some(parts) = parts.as_object() else { return Ok(s.undefined()) };
    let message = parts.get_index(0)?.to_string()?;
    let quota = parts.get_index(1)?;
    let requested = parts.get_index(2)?;
    let q_val = if quota.is_null() { s.null() } else { s.number(quota.to_number()?) };
    let r_val = if requested.is_null() { s.null() } else { s.number(requested.to_number()?) };
    Ok(s.array(&[s.string(&message), q_val, r_val])?.value())
}

/// Clone mode 6: pipes `value` through new channels in its realm, whose
/// other ports move into the ports `info` (from mode 5) holds.
fn complete_stream_transfer<'s>(s: &Scope<'s>, value: pyro_js::Value<'s>, info: pyro_js::Value<'s>) -> JsResult<()> {
    let info = info.as_object().ok_or_else(|| JsError::dom("DataCloneError", "Invalid stream transfer"))?;
    let done = with_stream_realm(s, value, |ss, value, _| {
        let out = crate::streams::transfer_out(ss, value)?;
        let count = out.get_atom("length")?.to_number()? as u32;
        for i in 0..count {
            let from = s.rehome(out.get_index(i)?);
            crate::message_channel::complete_transfer(s, from, info.get_index(i + 1)?)?;
        }
        Ok(())
    })?;
    done.ok_or_else(|| JsError::dom("DataCloneError", "Value is not transferable"))
}

/// Local messages normally keep the receiver-realm clone. A graph containing
/// cluster-bound data stays serialized until delivery, since a MessagePort
/// (and its queue) can move to a different realm before it is started.
pub(crate) enum MessagePayload {
    Local(Persistent, Option<Persistent>),
    Serialized(WireMessage),
    ClusterDeferred {
        sender: pyro_js::WeakRealm,
        sender_cluster: crate::page::AgentCluster,
        value: Persistent,
        ports: Option<Persistent>,
    },
}

impl MessagePayload {
    pub(crate) fn read(self, receiver: &Scope<'_>) -> JsResult<(Persistent, Option<Persistent>)> {
        match self {
            Self::Local(value, ports) => Ok((value, ports)),
            Self::Serialized(message) => {
                let (value, ports) = decode_with_ports(receiver, &message)?;
                Ok((Persistent::new(receiver, value), ports.map(|p| Persistent::new(receiver, p.value()))))
            }
            Self::ClusterDeferred { sender, sender_cluster, value, ports } => {
                let rp = crate::target::page_of(receiver)?;
                if sender_cluster != rp.agent_cluster() || !rp.is_cross_origin_isolated() {
                    return Err(JsError::dom(
                        "DataCloneError",
                        "Shared memory cannot be delivered across agent clusters.",
                    ));
                }
                let realm = sender.upgrade().ok_or(JsError::ContextDestroyed)?;
                let ss = realm.scope()?;
                let options = match ports {
                    Some(ports) => {
                        let o = ss.object();
                        o.set_atom("transfer", ports.get(&ss))?;
                        o.value()
                    }
                    None => ss.undefined(),
                };
                clone_into(&ss, receiver, value.get(&ss), options)?.read(receiver)
            }
        }
    }
}

/// [`clone_with_ports`] of a message posted from `s`'s realm into `rs`'s
/// (a window or MessagePort of another realm). Whatever the clone throws at
/// the poster (a getter's exception, a transfer-list TypeError, a
/// DataCloneError) must belong to the poster's realm, never the receiver's:
/// a cross-origin receiver's error objects would hand the poster its
/// `Function`. So across realms the message is first cloned in `s` (user
/// code and errors stay there), and that copy, which holds only clonable
/// values, is cloned into `rs`, transferring the ports the first pass made;
/// an error of that second pass is reported as a realm-less DataCloneError.
/// Within one realm this is a single [`clone_with_ports`].
pub(crate) fn clone_into<'s, 'r>(
    s: &Scope<'s>,
    rs: &Scope<'r>,
    value: pyro_js::Value<'s>,
    options: pyro_js::Value<'s>,
) -> JsResult<MessagePayload> {
    let local = |value, ports: pyro_js::Object<'r>| {
        let has_ports = ports.get_atom("length")?.to_number()? > 0.;
        Ok(MessagePayload::Local(Persistent::new(rs, value), has_ports.then(|| Persistent::new(rs, ports.value()))))
    };
    let second = |value: pyro_js::Value<'r>, options: pyro_js::Value<'r>| {
        clone_with_ports(rs, value, options).map_err(|error| match error {
            JsError::Terminated | JsError::ContextDestroyed => error,
            JsError::Dom(e) if e.name == "DataCloneError" => JsError::Dom(e),
            _ => JsError::dom("DataCloneError", "The message could not be cloned into the receiving realm."),
        })
    };
    let from_source = |value: pyro_js::Value<'r>, options: pyro_js::Value<'r>| {
        let saved = CLONE_SOURCE.with(|c| c.replace(Some(s.realm().downgrade())));
        let result = second(value, options);
        CLONE_SOURCE.with(|c| *c.borrow_mut() = saved);
        result
    };
    let Ok(clone) = realm_clone(s) else {
        // No clone function in the poster's realm (an internal one): clone
        // straight into the receiver, still without leaking its errors.
        let (copy, ports) = from_source(rs.rehome(value), rs.rehome(options))?;
        return local(copy, ports);
    };
    let (ports, streams, resources) = (s.array(&[])?, s.array(&[])?, s.array(&[])?);
    let cluster_bound = s.array(&[s.boolean(false), s.boolean(false)])?;
    let copy = clone.call(None, &[
        value, options, ports.value(), s.undefined(), streams.value(), resources.value(), s.boolean(false), cluster_bound.value(),
    ])?;
    let must_serialize = cluster_bound.get_index(0)?.to_bool();
    let has_shared_memory = cluster_bound.get_index(1)?.to_bool();
    if !must_serialize && !has_shared_memory && s.realm_id() == rs.realm_id() {
        return local(rs.rehome(copy), rs.rehome_object(ports));
    }
    // The second pass transfers what the first one made: ports, streams,
    // then transferred canvas objects and AudioData frames.
    let port_count = ports.get_atom("length")?.to_number()? as u32;
    let stream_count = streams.get_atom("length")?.to_number()? as u32;
    let resource_count = resources.get_atom("length")?.to_number()? as u32;
    let options = if port_count + stream_count + resource_count > 0 {
        for i in 0..stream_count {
            ports.set_index(port_count + i, streams.get_index(i)?)?;
        }
        for i in 0..resource_count {
            ports.set_index(port_count + stream_count + i, resources.get_index(i)?)?;
        }
        let o = s.object();
        o.set_atom("transfer", ports.value())?;
        o.value()
    } else {
        s.undefined()
    };
    if must_serialize {
        return encode_message(s, copy, options).map(MessagePayload::Serialized);
    }
    if has_shared_memory {
        let same_cluster = matches!(
            (crate::target::page_of(s), crate::target::page_of(rs)),
            (Ok(sp), Ok(rp)) if sp.agent_cluster() == rp.agent_cluster() && rp.is_cross_origin_isolated()
        );
        if !same_cluster {
            let sender_cluster = crate::target::page_of(s)?.agent_cluster();
            let has_ports = port_count + stream_count + resource_count > 0;
            return Ok(MessagePayload::ClusterDeferred {
                sender: s.realm().downgrade(),
                sender_cluster,
                value: Persistent::new(s, copy),
                ports: has_ports.then(|| Persistent::new(s, ports.value())),
            });
        }
    }
    let (copy, ports) = from_source(rs.rehome(copy), rs.rehome(options))?;
    local(copy, ports)
}

/// `postMessage(message, transfer)` / `postMessage(message, options)` as the
/// `structuredClone` options argument: a sequence is the transfer list.
pub(crate) fn transfer_options<'s>(s: &Scope<'s>, arg: Option<pyro_js::Value<'s>>) -> JsResult<pyro_js::Value<'s>> {
    Ok(match arg {
        Some(v) if v.is_array() => {
            let o = s.object();
            o.set_atom("transfer", v)?;
            o.value()
        }
        Some(v) => v,
        None => s.undefined(),
    })
}

/// WebCodecs serialization retains the media resource and its source agent
/// cluster. Neither the JavaScript wrapper nor its detached state is shared.
#[derive(Clone)]
enum CodecResource {
    Chunk(crate::encoded_chunks::EncodedChunk),
    Audio(crate::audio_data::AudioResource),
    Frame(FrameResource),
    /// The bytes of a WebAssembly.Module (install.js `wasmStreaming`'s tracker made it from them)
    /// and the agent cluster that serialized it: only that cluster can deserialize it
    /// (WebAssembly Web API "serialization": a module crosses agent clusters never).
    Module { bytes: bytes::Bytes, cluster: crate::page::AgentCluster },
    /// A transferred DedicatedWorker `MediaSourceHandle`: only deserializable in Window or
    /// DedicatedWorkerGlobalScope of the same agent cluster.
    MediaSourceHandle {
        bridge: std::sync::Arc<crate::media_source::WorkerSourceBridge>,
        cluster: crate::page::AgentCluster,
    },
    /// A transferred `MediaStreamTrack` (Window <-> DedicatedWorker).
    MediaStreamTrack(crate::media_stream::TransferredTrack),
    /// A `SharedArrayBuffer` serialized for `postMessage` / `BroadcastChannel` where
    /// cross-VM shared backing memory is not supported (always fails on delivery with `DataCloneError` -> `messageerror`).
    /// A `SharedArrayBuffer` backing store shared across realms/workers in the same agent cluster.
    SharedArrayBuffer {
        contents: std::sync::Arc<pyro_js::SharedSabContents>,
        cluster: crate::page::AgentCluster,
    },
}

/// A VideoFrame's state (video_frame.js `exportFrame`): JSON metadata and the pixel bytes, with the agent
/// cluster that made it. A VideoFrame is plain script state, so the other parts of the resource are rebuilt by
/// `importFrame` in the receiving realm.
#[derive(Clone)]
struct FrameResource {
    meta: String,
    data: bytes::Bytes,
    cluster: crate::page::AgentCluster,
}

impl FrameResource {
    /// Runs `exportFrame(value, probe)` in the realm that made `value` (which may not be `s`'s): `None` when
    /// `value` is not a VideoFrame, else its result. A closed frame throws DataCloneError.
    fn export<'s>(s: &Scope<'s>, value: pyro_js::Value<'s>, probe: Option<&str>) -> JsResult<Option<(pyro_js::Value<'s>, crate::page::AgentCluster)>> {
        let Some(realm) = value.as_object().and_then(|o| s.object_realm(o)) else { return Ok(None) };
        let scope = realm.scope()?;
        let page = crate::target::page_of(&scope)?;
        let Some(module) = crate::canvas::VIDEO_FRAMES.existing(&scope, &page)? else { return Ok(None) };
        let export = module.get_atom("exportFrame")?.as_object().ok_or(JsError::ContextDestroyed)?;
        let probe = probe.map_or_else(|| scope.undefined(), |p| scope.string(p));
        let result = export.call(None, &[scope.rehome(value), probe])?;
        if result.is_nullish() {
            return Ok(None);
        }
        Ok(Some((Persistent::new(&scope, result).get(s), page.agent_cluster())))
    }

    /// Whether `value` is a live VideoFrame.
    fn is_frame(s: &Scope<'_>, value: pyro_js::Value<'_>) -> JsResult<bool> {
        Ok(Self::export(s, value, Some("probe"))?.is_some())
    }

    /// Closes a VideoFrame (a transferred one, once its message is serialized).
    fn close(s: &Scope<'_>, value: pyro_js::Value<'_>) -> JsResult<bool> {
        Ok(Self::export(s, value, Some("close"))?.is_some())
    }

    fn parts(s: &Scope<'_>, value: pyro_js::Value<'_>) -> JsResult<Option<Self>> {
        let Some((parts, cluster)) = Self::export(s, value, None)? else { return Ok(None) };
        let parts = parts.as_object().ok_or_else(|| JsError::dom("DataCloneError", "Malformed VideoFrame"))?;
        let meta = parts.get_index(0)?.to_string()?;
        let data = crate::encoding::buffer_source_bytes(s, parts.get_index(1)?)?
            .ok_or_else(|| JsError::dom("DataCloneError", "Malformed VideoFrame"))?;
        Ok(Some(Self { meta, data: bytes::Bytes::from(data), cluster }))
    }

    fn import<'s>(&self, s: &Scope<'s>) -> JsResult<pyro_js::Value<'s>> {
        let page = crate::target::page_of(s)?;
        crate::canvas::VIDEO_FRAMES.helper(
            s,
            &page,
            "importFrame",
            &[s.string(&self.meta), crate::encoding::uint8_array(s, &self.data)?],
        )
    }
}

impl CodecResource {
    fn parts(s: &Scope<'_>, value: pyro_js::Value<'_>) -> JsResult<Option<Self>> {
        if let Some(chunk) = crate::encoded_chunks::parts(s, value) {
            return Ok(Some(Self::Chunk(chunk)));
        }
        Ok(crate::audio_data::parts(s, value)?.map(Self::Audio))
    }

    fn wrap<'s>(&self, s: &Scope<'s>) -> JsResult<pyro_js::Value<'s>> {
        match self {
            Self::Chunk(chunk) => crate::encoded_chunks::wrap(s, chunk),
            Self::Audio(frame) => crate::audio_data::wrap(s, frame),
            Self::Frame(frame) => frame.import(s),
            // The bytes, as a Uint8Array nothing else holds: `wasmModules.make` compiles them.
            Self::Module { bytes, .. } => crate::encoding::uint8_array(s, bytes),
            Self::MediaSourceHandle { bridge, .. } => crate::media_source::make_handle(s, bridge.clone()),
            Self::MediaStreamTrack(track) => track.wrap(s),
            Self::SharedArrayBuffer { contents, .. } => {
                s.make_shared_array_buffer(contents).map(|o| o.value())
            }
        }
    }

    fn readable_in(&self, page: &crate::PageDom) -> bool {
        match self {
            Self::Chunk(chunk) => chunk.readable_in(page),
            Self::Audio(frame) => frame.readable_in(page),
            Self::Frame(frame) => frame.cluster == page.agent_cluster(),
            Self::Module { cluster, .. } => *cluster == page.agent_cluster(),
            Self::MediaSourceHandle { cluster, .. } => *cluster == page.agent_cluster(),
            Self::MediaStreamTrack(track) => track.readable_in(page),
            Self::SharedArrayBuffer { cluster, .. } => *cluster == page.agent_cluster(),
        }
    }

    fn byte_length(&self) -> usize {
        match self {
            Self::Chunk(chunk) => chunk.byte_length(),
            Self::Audio(frame) => frame.byte_length(),
            Self::Frame(frame) => frame.data.len() + frame.meta.len(),
            Self::Module { bytes, .. } => bytes.len(),
            Self::MediaSourceHandle { .. } => 0,
            Self::MediaStreamTrack(_) => 0,
            Self::SharedArrayBuffer { .. } => 0,
        }
    }

    /// Whether deserializing it needs WebCodecs exposed in the receiving realm.
    fn needs_webcodecs(&self) -> bool {
        !matches!(
            self,
            Self::Module { .. }
                | Self::MediaSourceHandle { .. }
                | Self::MediaStreamTrack(_)
                | Self::SharedArrayBuffer { .. }
        )
    }
}

/// A serialized message, independent of any realm (`worker_wire.js`): on
/// its way to another VM, or kept by session history.
pub struct WireMessage {
    text: String,
    buffers: Vec<Vec<u8>>,
    /// Bytes of the Blobs and Files it holds (shared, immutable).
    blobs: Vec<bytes::Bytes>,
    /// The MessagePorts it transfers, in transfer-list order: each is
    /// claimed by the deserialization that makes its new port, and closed
    /// if the message is dropped first.
    ports: Vec<crate::port_link::TransitEnd>,
    /// How many of `ports` the sender listed (the event's `ports`); the
    /// rest carry the transferred streams.
    listed_ports: usize,
    /// The ImageBitmaps (pixels shared, not copied) and transferred
    /// OffscreenCanvases it holds.
    canvases: Vec<crate::canvas::CanvasObject>,
    /// Encoded chunks and AudioData frames share immutable byte storage.
    codecs: Vec<CodecResource>,
    /// The FileSystemHandles it holds (shared locators of the same entries).
    handles: Vec<crate::opfs::Handle>,
    /// The key bytes of the CryptoKeys it holds. They never are a value of script: the wire's tree holds an index.
    keys: Vec<crate::crypto::WireKey>,
}

impl WireMessage {
    #[cfg(test)]
    pub(crate) fn empty() -> Self {
        WireMessage {
            text: String::new(),
            buffers: Vec::new(),
            blobs: Vec::new(),
            ports: Vec::new(),
            listed_ports: 0,
            canvases: Vec::new(),
            codecs: Vec::new(),
            handles: Vec::new(),
            keys: Vec::new(),
        }
    }
    #[cfg(test)]
    pub(crate) fn carrying(port: crate::port_link::TransitEnd) -> Self {
        WireMessage { ports: vec![port], listed_ports: 1, ..Self::empty() }
    }
    /// What the message holds in memory while queued.
    pub fn size(&self) -> usize {
        self.text.len()
            + self.buffers.iter().map(Vec::len).sum::<usize>()
            + self.blobs.iter().map(bytes::Bytes::len).sum::<usize>()
            + self.codecs.iter().map(CodecResource::byte_length).sum::<usize>()
            + self.keys.iter().map(crate::crypto::WireKey::len).sum::<usize>()
            + 64 * (1 + self.ports.len() + self.canvases.len() + self.codecs.len() + self.handles.len())
    }
    /// The pipe sides it carries.
    pub(crate) fn transit_ends(&self) -> &[crate::port_link::TransitEnd] {
        &self.ports
    }
    #[cfg(test)]
    pub(crate) fn sized(bytes: usize) -> Self {
        WireMessage { text: "x".repeat(bytes), ..Self::empty() }
    }
    /// Whether it transfers the port on the other side of `link` (posting
    /// a port's entangled peer through it loses the message, as in HTML).
    pub(crate) fn carries_peer_of(&self, link: &crate::port_link::Link) -> bool {
        self.ports.iter().any(|p| p.is_peer_of(link))
    }
    /// Clones a storage-serialized message (no transferred ports or codec resources).
    pub(crate) fn clone_storage(&self) -> Self {
        debug_assert!(self.ports.is_empty() && self.codecs.is_empty());
        WireMessage {
            text: self.text.clone(),
            buffers: self.buffers.clone(),
            blobs: self.blobs.clone(),
            ports: Vec::new(),
            listed_ports: 0,
            canvases: self.canvases.clone(),
            codecs: Vec::new(),
            handles: self.handles.clone(),
            keys: self.keys.clone(),
        }
    }
}

thread_local! {
    /// Blob bytes of the message being encoded or decoded on this thread
    /// (saved and restored around each, so nested messages keep their own).
    static WIRE_BLOBS: std::cell::RefCell<Vec<bytes::Bytes>> = const { std::cell::RefCell::new(Vec::new()) };
    /// As `WIRE_BLOBS`, for ImageBitmaps and OffscreenCanvases.
    static WIRE_CANVASES: std::cell::RefCell<Vec<crate::canvas::CanvasObject>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static WIRE_CODECS: std::cell::RefCell<Vec<CodecResource>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// As `WIRE_BLOBS`, for FileSystemHandles.
    static WIRE_HANDLES: std::cell::RefCell<Vec<crate::opfs::Handle>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// As `WIRE_BLOBS`, for the bytes of CryptoKeys: moved natively, so no script (the wire's own, which runs after
    /// page script may have replaced `Object.keys`, `Array.isArray`...) ever holds them.
    static WIRE_KEYS: std::cell::RefCell<Vec<crate::crypto::WireKey>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Takes the CryptoKey `key` into the message being encoded; the index to put in the wire's tree.
pub(crate) fn wire_push_key(key: crate::crypto::WireKey) -> usize {
    WIRE_KEYS.with_borrow_mut(|keys| {
        keys.push(key);
        keys.len() - 1
    })
}

/// Key `index` of the message being decoded.
pub(crate) fn wire_key(index: usize) -> Option<crate::crypto::WireKey> {
    WIRE_KEYS.with_borrow(|keys| keys.get(index).cloned())
}

/// `host` of worker_wire.js.
fn wire_host<'s>(s: &Scope<'s>, args: &pyro_js::Args<'s>) -> JsResult<pyro_js::Value<'s>> {
    let value = args.get(0);
    match args.get(1).to_number()? as u32 {
        0 => {
            if let Some((bytes, mime, file)) = crate::file::blob_parts_of(s, value) {
                let index = WIRE_BLOBS.with(|b| {
                    let mut b = b.borrow_mut();
                    b.push(bytes);
                    b.len() - 1
                });
                let (name, modified) = match file {
                    Some((name, modified)) => (s.string(&name), s.number(modified)),
                    None => (s.null(), s.number(0.0)),
                };
                let parts = [s.string("F"), s.number(index as f64), s.string(&mime), name, modified];
                return Ok(s.array(&parts)?.value());
            }
            if crate::file::is_file_list(s, value) {
                let copy = crate::file::clone_host(s, value)?.and_then(|v| v.as_object());
                let files = s.array(&[s.string("L")])?;
                if let Some(copy) = copy {
                    let count = crate::file::file_list_len(s, copy.value());
                    for i in 0..count {
                        files.set_index(i as u32 + 1, copy.get_index(i as u32)?)?;
                    }
                }
                return Ok(files.value());
            }
            if let Some(parts) = crate::crypto::serialize_key(s, value)? {
                return Ok(s.array(&[s.string("K"), parts])?.value());
            }
            if let Some(handle) = crate::opfs::handle_of(s, value) {
                let index = WIRE_HANDLES.with_borrow_mut(|handles| {
                    handles.push(handle);
                    handles.len() - 1
                });
                return Ok(s.array(&[s.string("O"), s.number(index as f64)])?.value());
            }
            // An ImageBitmap, or an OffscreenCanvas (the copy holds one only
            // when it is transferred).
            if let Some(object) = crate::canvas::canvas_object_of(s, value, true)? {
                let index = WIRE_CANVASES.with(|c| {
                    let mut c = c.borrow_mut();
                    c.push(object);
                    c.len() - 1
                });
                return Ok(s.array(&[s.string("C"), s.number(index as f64)])?.value());
            }
            Ok(s.undefined())
        }
        1 => {
            let tree = value.as_object().ok_or_else(|| JsError::dom("DataCloneError", "Malformed message"))?;
            let index = tree.get_index(1)?.to_number()? as usize;
            let bytes = WIRE_BLOBS.with(|b| b.borrow().get(index).cloned());
            let bytes = bytes.ok_or_else(|| JsError::dom("DataCloneError", "Malformed message"))?;
            let mime = tree.get_index(2)?.to_string()?;
            let name = tree.get_index(3)?;
            let file = if name.is_null() { None } else { Some((name.to_string()?, tree.get_index(4)?.to_number()?)) };
            crate::file::make_blob(s, bytes, mime, file)
        }
        2 => {
            let files = value.as_object().ok_or_else(|| JsError::dom("DataCloneError", "Malformed message"))?;
            crate::file::make_file_list(s, files)
        }
        3 => crate::crypto::deserialize_key(s, value),
        4 => Ok(s.boolean(crate::message_channel::is_transferable_port(s, value)?)),
        5 => Ok(crate::streams::transfer_kind(s, value)?.unwrap_or_else(|| s.undefined())),
        6 => Ok(crate::streams::transfer_out(s, value)?.value()),
        8 => {
            if crate::media_source::can_transfer_handle(s, value)? {
                return Ok(s.string("H"));
            }
            if crate::media_stream::can_transfer_track(s, value)? {
                return Ok(s.string("MT"));
            }
            if crate::audio_data::parts(s, value)?.is_some() {
                return Ok(s.string("A"));
            }
            if FrameResource::is_frame(s, value)? {
                return Ok(s.string("V"));
            }
            Ok(match crate::canvas::canvas_object_of(s, value, true)? {
                Some(_) => s.string("C"),
                None => s.undefined(),
            })
        }
        9 => {
            if !crate::media_source::detach_handle(s, value)
                && !crate::media_stream::detach_track(s, value)?
                && !crate::audio_data::detach(s, value)
                && !FrameResource::close(s, value)?
            {
                crate::canvas::detach_canvas_object(s, value)?;
            }
            Ok(s.undefined())
        }
        10 => {
            let index = value.to_number()? as usize;
            let object = WIRE_CANVASES.with(|c| c.borrow().get(index).cloned());
            let object = object.ok_or_else(|| JsError::dom("DataCloneError", "Malformed message"))?;
            crate::canvas::make_canvas_object(s, &object)
        }
        11 => {
            let Some(resource) = CodecResource::parts(s, value)? else { return Ok(s.undefined()) };
            let index = WIRE_CODECS.with_borrow_mut(|codecs| {
                let index = codecs.len();
                codecs.push(resource);
                index
            });
            Ok(s.number(index as f64))
        }
        12 => {
            let index = value.to_number()? as usize;
            let resource = WIRE_CODECS.with_borrow(|codecs| codecs.get(index).cloned())
                .ok_or_else(|| JsError::dom("DataCloneError", "Malformed WebCodecs resource"))?;
            resource.wrap(s)
        }
        // A VideoFrame's state, stored beside the text; the 'Q' record it returns is restored by mode 12.
        19 => {
            let Some(frame) = FrameResource::parts(s, value)? else { return Ok(s.undefined()) };
            let index = WIRE_CODECS.with_borrow_mut(|codecs| {
                let index = codecs.len();
                codecs.push(CodecResource::Frame(frame));
                index
            });
            Ok(s.number(index as f64))
        }
        // The FileSystemHandle of a decoded 'O' tree (its index).
        18 => {
            let index = value.to_number()? as usize;
            let handle = WIRE_HANDLES.with_borrow(|handles| handles.get(index).cloned())
                .ok_or_else(|| JsError::dom("DataCloneError", "Malformed message"))?;
            crate::opfs::clone_handle(s, &handle)
        }
        // The bytes (a Uint8Array) of a WebAssembly.Module of this realm: stored beside the text
        // with the sender's agent cluster; host(index, 12) gives them back to the receiver.
        23 => {
            let bytes = crate::encoding::buffer_source_bytes(s, value)?
                .ok_or_else(|| JsError::dom("DataCloneError", "Invalid WebAssembly.Module"))?;
            let cluster = crate::target::page_of(s)?.agent_cluster();
            let index = WIRE_CODECS.with_borrow_mut(|codecs| {
                codecs.push(CodecResource::Module { bytes: bytes::Bytes::from(bytes), cluster });
                codecs.len() - 1
            });
            Ok(s.number(index as f64))
        }
        24 => module_bytes_of_other_realm(s, value),
        // A transferred MediaSourceHandle: stored beside the text with the sender's agent cluster.
        25 => {
            let Some(bridge) = crate::media_source::clone_handle_bridge(s, value)? else {
                return Ok(s.undefined());
            };
            let cluster = crate::target::page_of(s)?.agent_cluster();
            let index = WIRE_CODECS.with_borrow_mut(|codecs| {
                codecs.push(CodecResource::MediaSourceHandle { bridge, cluster });
                codecs.len() - 1
            });
            Ok(s.number(index as f64))
        }
        // A transferred MediaStreamTrack: stored beside the text with its shared source and cluster.
        31 => {
            let Some(track) = crate::media_stream::export_track_wire(s, value)? else {
                return Ok(s.undefined());
            };
            let index = WIRE_CODECS.with_borrow_mut(|codecs| {
                codecs.push(CodecResource::MediaStreamTrack(track));
                codecs.len() - 1
            });
            Ok(s.number(index as f64))
        }
        // A SharedArrayBuffer shared via its thread-safe backing store (`ArrayBufferContents`).
        32 => {
            let obj = value
                .as_object()
                .ok_or_else(|| JsError::dom("DataCloneError", "Expected SharedArrayBuffer"))?;
            let contents = s.copy_shared_array_buffer_contents(obj).ok_or_else(|| {
                JsError::dom("DataCloneError", "SharedArrayBuffer cannot be cloned")
            })?;
            let cluster = crate::target::page_of(s)?.agent_cluster();
            let index = WIRE_CODECS.with_borrow_mut(|codecs| {
                codecs.push(CodecResource::SharedArrayBuffer {
                    contents: std::sync::Arc::new(contents),
                    cluster,
                });
                codecs.len() - 1
            });
            Ok(s.number(index as f64))
        }
        15 => geometry_parts(s, value),
        16 => geometry_from_parts(s, value, args.get(2)),
        13 => crate::canvas::MODULE.helper(s, &crate::target::page_of(s)?, "imageInfo", &[value]),
        14 => {
            let tree = value.as_object().ok_or_else(|| JsError::dom("DataCloneError", "Malformed ImageData"))?;
            crate::canvas::MODULE.helper(s, &crate::target::page_of(s)?, "imageDataOf", &[
                args.get(2), tree.get_index(1)?, tree.get_index(2)?, tree.get_index(3)?,
            ])
        }
        26 => {
            let res = crate::rtc::rtc_bridge_call(s, "canTransferDataChannel", &[value], false)?;
            Ok(res.unwrap_or_else(|| s.undefined()))
        }
        27 => {
            let res = crate::rtc::rtc_bridge_call(s, "prepareDataChannelTransfer", &[value], false)?;
            Ok(res.unwrap_or_else(|| s.undefined()))
        }
        28 => {
            let parts = value.as_object().ok_or_else(|| JsError::dom("DataCloneError", "Malformed RTCDataChannel"))?;
            let res = crate::rtc::rtc_bridge_call(s, "completeDataChannelTransfer", &[parts.get_index(0)?, parts.get_index(1)?], true)?;
            Ok(res.unwrap_or_else(|| s.undefined()))
        }
        29 => {
            let res = crate::rtc::rtc_bridge_call(s, "certParts", &[value], false)?;
            Ok(res.unwrap_or_else(|| s.undefined()))
        }
        30 => {
            if s.global().get_atom("RTCCertificate")?.is_undefined() {
                return Err(JsError::dom("DataCloneError", "RTCCertificate is not exposed in workers."));
            }
            let res = crate::rtc::rtc_bridge_call(s, "certFromParts", &[value], true)?;
            Ok(res.unwrap_or_else(|| s.undefined()))
        }
        _ => {
            let parts = value.as_object().ok_or_else(|| JsError::dom("DataCloneError", "Malformed message"))?;
            crate::streams::transfer_in(s, parts.get_index(0)?, parts.get_index(1)?)
        }
    }
}

/// The realm's `[encode, decode]`, compiled on its first use.
fn wire_functions<'s>(s: &Scope<'s>) -> JsResult<(pyro_js::Object<'s>, pyro_js::Object<'s>)> {
    let page = crate::target::page_of(s)?;
    let cached = page.worker_wire.borrow().get(&s.realm_id()).map(|p| p.get(s));
    let pair = match cached {
        Some(pair) => pair,
        None => {
            let fail = s.function("wireFailure", |_, _, args| {
                let name = if args.get(1).to_bool() { "NotSupportedError" } else { "DataCloneError" };
                Err(JsError::dom(name, args.get(0).to_string()?))
            })?;
            let fail_root = Persistent::new(s, fail.value());
            let host = s.function("wireHost", |s, _, args| wire_host(s, &args))?;
            let host_root = Persistent::new(s, host.value());
            let dom_exception = s.dom_exception().ok_or(JsError::ContextDestroyed)?;
            let factory =
                s.eval(include_str!("worker_wire.js"), Some("pyro://internal/worker-wire.js"), 1)?;
            // The realm's recorded WebAssembly modules (install.js).
            let modules = s.kept_value("structured clone tracker").unwrap_or_else(|| s.undefined());
            let pair = factory
                .as_object()
                .expect("wire factory")
                .call(None, &[fail_root.get(s), host_root.get(s), dom_exception.value(), modules])?;
            page.worker_wire.borrow_mut().insert(s.realm_id(), Persistent::new(s, pair));
            pair
        }
    };
    let pair = pair.as_object().expect("wire pair");
    Ok((pair.get_index(0)?.as_object().expect("encode"), pair.get_index(1)?.as_object().expect("decode")))
}

/// Compiles the realm's message functions now, if it has none yet.
pub(crate) fn prepare_wire(s: &Scope<'_>) -> JsResult<()> {
    wire_functions(s).map(|_| ())
}

/// StructuredSerialize for another VM. `options` is `postMessage`'s second
/// argument (a transfer list or `{transfer}`); listed ArrayBuffers are detached.
pub fn encode_message<'s>(s: &Scope<'s>, value: pyro_js::Value<'s>, options: pyro_js::Value<'s>) -> JsResult<WireMessage> {
    encode(s, value, options, false)
}

/// StructuredSerializeForStorage for persistent state such as history entries.
pub fn encode_for_storage<'s>(s: &Scope<'s>, value: pyro_js::Value<'s>) -> JsResult<WireMessage> {
    encode(s, value, s.undefined(), true)
}

fn encode<'s>(
    s: &Scope<'s>,
    value: pyro_js::Value<'s>,
    options: pyro_js::Value<'s>,
    for_storage: bool,
) -> JsResult<WireMessage> {
    let page = crate::target::page_of(s)?;
    let clone = ensure_installed(s, &page, true)?.value();
    let (encode, _) = wire_functions(s)?;
    let saved = WIRE_BLOBS.with(|b| b.take());
    let saved_canvases = WIRE_CANVASES.with(|c| c.take());
    let saved_codecs = WIRE_CODECS.with(|c| c.take());
    let saved_handles = WIRE_HANDLES.with(|h| h.take());
    let saved_keys = WIRE_KEYS.with(|k| k.take());
    let pair = encode.call(None, &[clone, value, options, s.boolean(for_storage)]);
    let handles = WIRE_HANDLES.with(|h| h.replace(saved_handles));
    let keys = WIRE_KEYS.with(|k| k.replace(saved_keys));
    let codecs = WIRE_CODECS.with(|c| c.replace(saved_codecs));
    let blobs = WIRE_BLOBS.with(|b| b.replace(saved));
    let canvases = WIRE_CANVASES.with(|c| c.replace(saved_canvases));
    let pair = pair?;
    let pair = pair.as_object().expect("encoded pair");
    let text = pair.get_index(0)?.to_string()?;
    let list = pair.get_index(1)?;
    let list = list.as_object().expect("buffer list");
    let count = list.get_atom("length")?.to_number()? as u32;
    let mut buffers = Vec::with_capacity(count as usize);
    for i in 0..count {
        let bytes = crate::encoding::buffer_source_bytes(s, list.get_index(i)?)?;
        buffers.push(bytes.ok_or_else(|| JsError::dom("DataCloneError", "Detached ArrayBuffer"))?);
    }
    // The whole message serialized: only now are its ports detached. All
    // are checked again first (user code ran during the walk), so none is
    // detached unless all can be.
    let list = pair.get_index(2)?;
    let list = list.as_object().expect("port list");
    let count = list.get_atom("length")?.to_number()? as u32;
    let mut sent = Vec::with_capacity(count as usize);
    for i in 0..count {
        let port = list.get_index(i)?;
        if !crate::message_channel::is_transferable_port(s, port)? {
            return Err(JsError::dom("DataCloneError", "Invalid MessagePort transfer"));
        }
        sent.push(port);
    }
    let mut ports = Vec::with_capacity(sent.len());
    for port in sent {
        ports.push(crate::message_channel::export_port(s, port)?);
    }
    let listed_ports = (pair.get_index(3)?.to_number()? as usize).min(ports.len());
    Ok(WireMessage { text, buffers, blobs, ports, listed_ports, canvases, codecs, handles, keys })
}

/// StructuredDeserialize into `s`'s realm.
pub fn decode_message<'s>(s: &Scope<'s>, message: &WireMessage) -> JsResult<pyro_js::Value<'s>> {
    decode_with_ports(s, message).map(|(value, _)| value)
}

/// Whether `message` encoded a `SharedArrayBuffer` marker that requires an
/// in-process agent-cluster transfer rather than wire serialization.
pub(crate) fn has_shared_memory_denied(_message: &WireMessage) -> bool {
    false
}

/// Captures a structured clone in `s`'s realm (preserving `SharedArrayBuffer`
/// references while snapshotting non-shared data) for same-thread
/// `BroadcastChannel` delivery inside the same agent cluster.
pub(crate) fn snapshot_for_cluster_channel<'s>(s: &Scope<'s>, value: pyro_js::Value<'s>) -> JsResult<Persistent> {
    let copy = clone_value(s, value, s.undefined())?;
    Ok(Persistent::new(s, copy))
}

/// Completes a same-thread `BroadcastChannel` clone carrying a `SharedArrayBuffer`
/// from `sender` into `receiver`.
pub(crate) fn deliver_cluster_message<'s>(
    sender: &pyro_js::Realm,
    receiver: &Scope<'s>,
    snapshot: &Persistent,
) -> JsResult<Persistent> {
    let ss = sender.scope()?;
    let options = ss.undefined();
    clone_into(&ss, receiver, snapshot.get(&ss), options)?.read(receiver).map(|(v, _)| v)
}

/// [`decode_message`] that also returns the new ports of the MessagePorts
/// the message transfers, in transfer-list order (a `MessageEvent`'s
/// `ports`), or `None` when it transfers none. A message's ports are
/// claimed by its first deserialization: a second one fails.
pub(crate) fn decode_with_ports<'s>(
    s: &Scope<'s>,
    message: &WireMessage,
) -> JsResult<(pyro_js::Value<'s>, Option<pyro_js::Object<'s>>)> {
    // Reject an incompatible recipient before claiming any transferred ports.
    if !message.codecs.is_empty() {
        let page = crate::target::page_of(s)?;
        let exposed = crate::encoded_chunks::exposed_in(s);
        if message.codecs.iter().any(|resource| (resource.needs_webcodecs() && !exposed) || !resource.readable_in(&page)) {
            return Err(JsError::dom("DataCloneError", "Serialized resources are not available to the receiving agent cluster"));
        }
        if message.codecs.iter().any(|r| matches!(r, CodecResource::Module { .. })) && !crate::csp::wasm_allowed(&page) {
            return Err(JsError::dom(
                "DataCloneError",
                "Refused to deserialize WebAssembly.Module because neither 'wasm-unsafe-eval' nor 'unsafe-eval' is an allowed source of script in the Content Security Policy",
            ));
        }
    }
    let (_, decode) = wire_functions(s)?;
    let list = s.array(&[])?;
    for (i, bytes) in message.buffers.iter().enumerate() {
        list.set_index(i as u32, crate::encoding::array_buffer(s, bytes)?)?;
    }
    let run = |ports: pyro_js::Value<'s>| {
        let saved = WIRE_BLOBS.with(|b| b.replace(message.blobs.clone()));
        let saved_canvases = WIRE_CANVASES.with(|c| c.replace(message.canvases.clone()));
        let saved_codecs = WIRE_CODECS.with(|c| c.replace(message.codecs.clone()));
        let saved_handles = WIRE_HANDLES.with(|h| h.replace(message.handles.clone()));
        let saved_keys = WIRE_KEYS.with(|k| k.replace(message.keys.clone()));
        let result = decode.call(None, &[s.string(&message.text), list.value(), ports]);
        WIRE_KEYS.with(|k| *k.borrow_mut() = saved_keys);
        WIRE_HANDLES.with(|h| *h.borrow_mut() = saved_handles);
        WIRE_CODECS.with(|c| *c.borrow_mut() = saved_codecs);
        WIRE_BLOBS.with(|b| *b.borrow_mut() = saved);
        WIRE_CANVASES.with(|c| *c.borrow_mut() = saved_canvases);
        result
    };
    if message.ports.is_empty() {
        // Most messages transfer nothing: no ports array to make.
        return run(s.undefined()).map(|value| (value, None));
    }
    let ports = s.array(&[])?;
    let mut made = Vec::with_capacity(message.ports.len());
    let mut result = Ok(());
    for (i, transit) in message.ports.iter().enumerate() {
        match crate::message_channel::import_port(s, transit) {
            Ok((port, inner)) => {
                made.push(inner);
                if let Err(e) = ports.set_index(i as u32, port) {
                    result = Err(e);
                    break;
                }
            }
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }
    let result = result.and_then(|()| run(ports.value()));
    match result {
        Ok(value) if message.listed_ports == 0 => Ok((value, None)),
        Ok(value) if message.listed_ports == made.len() => Ok((value, Some(ports))),
        Ok(value) => {
            // The event's `ports` are the listed ones, not the streams' ports.
            let listed = s.array(&[])?;
            for i in 0..message.listed_ports {
                listed.set_index(i as u32, ports.get_index(i as u32)?)?;
            }
            Ok((value, Some(listed)))
        }
        Err(error) => {
            // No one can reach the ports made so far: let their partners go.
            for port in made {
                crate::message_channel::close_inner(&port);
            }
            Err(error)
        }
    }
}

/// This module's part of [`crate::thread_state::reset_thread`]: what of its
/// per-thread state still holds something, if any does.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    if CLONE_SOURCE.with(|c| c.borrow().is_some()) {
        return Some("structured_clone::CLONE_SOURCE");
    }
    if WIRE_BLOBS.with(|b| !b.borrow().is_empty()) {
        return Some("structured_clone::WIRE_BLOBS");
    }
    if WIRE_CANVASES.with(|c| !c.borrow().is_empty()) {
        return Some("structured_clone::WIRE_CANVASES");
    }
    if WIRE_KEYS.with_borrow(|keys| !keys.is_empty()) {
        return Some("structured_clone::WIRE_KEYS");
    }
    if WIRE_HANDLES.with_borrow(|handles| !handles.is_empty()) {
        return Some("structured_clone::WIRE_HANDLES");
    }
    WIRE_CODECS.with_borrow(|codecs| !codecs.is_empty()).then_some("structured_clone::WIRE_CODECS")
}
