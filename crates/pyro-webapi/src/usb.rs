//! WebUSB (https://wicg.github.io/webusb/): `navigator.usb` (`USB`), `USBDevice` and the descriptor, transfer-result and
//! `USBConnectionEvent` interfaces, on windows and on dedicated, shared and service workers; secure contexts only. Made
//! in JS (usb.js) on a realm's first use.
//!
//! A headless browser has no chooser and no host USB stack here, so the real surface is: `getDevices()` resolves to the
//! devices the origin may use (none), `requestDevice()` ends with `NotFoundError` as when a user closes the chooser, and
//! both reject with `SecurityError` where Permissions Policy `usb` is off or the top-level origin is opaque.
//!
//! The devices a page can see come from the WebUSB Testing API (https://wicg.github.io/webusb/test/): `navigator.usb.test`
//! (`initialize`, `addFakeDevice`, `reset`, `onrequestdevice`, ...) adds fake devices, and the page-facing `USBDevice`
//! state machine (open/close, configurations, interface claims, endpoint checks, transfers) runs on them exactly as it
//! would on a real device. The test object exists only when the embedder turns test APIs on with
//! `PYRO_TEST_APIS=1` in the environment (the way Chrome keeps its MojoJS test bindings off in production): a production
//! page never sees `navigator.usb.test`.

use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Scope, Value};
use std::rc::Rc;

use crate::lazy_module::LazyModule;
use crate::page::PageDom;
use crate::window::WindowHost;

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpUsb",
    source: include_str!("usb.js"),
    url: "pyro://internal/usb.js",
    natives: Some(natives),
};

/// The interface objects on a window global (`[SecureContext]`: absent elsewhere; see `secure_context::GLOBALS`).
pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    macro_rules! global {
        ($($name:literal),+ $(,)?) => {$(
            def.global_value_accessor(
                $name,
                |s, w| {
                    let page = WindowHost::page(w);
                    if !crate::secure_context::secure(s, page) {
                        return Ok(s.undefined());
                    }
                    MODULE.global(s, page, $name)
                },
                |s, w, value| crate::lazy_module::replace(s, WindowHost::page(w), $name, value),
            );
        )+};
    }
    global!(
        "USB",
        "USBConnectionEvent",
        "USBDevice",
        "USBConfiguration",
        "USBInterface",
        "USBAlternateInterface",
        "USBEndpoint",
        "USBInTransferResult",
        "USBOutTransferResult",
        "USBIsochronousInTransferPacket",
        "USBIsochronousInTransferResult",
        "USBIsochronousOutTransferPacket",
        "USBIsochronousOutTransferResult",
    );
}

/// The same interface objects on a secure worker's global (the caller checks that it is secure).
pub(crate) fn install_worker(s: &Scope<'_>) -> JsResult<()> {
    macro_rules! interface {
        ($($name:ident),+ $(,)?) => {$({
            struct $name;
            impl pyro_js::LazyGlobalInterface for $name {
                const NAME: &'static str = stringify!($name);
                fn value<'s>(s: &Scope<'s>) -> JsResult<Value<'s>> {
                    MODULE.module(s, &crate::target::page_of(s)?)?.get_atom(Self::NAME)
                }
            }
            s.define_lazy_global_interface::<$name>()?;
        })+};
    }
    interface!(
        USB,
        USBConnectionEvent,
        USBDevice,
        USBConfiguration,
        USBInterface,
        USBAlternateInterface,
        USBEndpoint,
        USBInTransferResult,
        USBOutTransferResult,
        USBIsochronousInTransferPacket,
        USBIsochronousInTransferResult,
        USBIsochronousOutTransferPacket,
        USBIsochronousOutTransferResult,
    );
    Ok(())
}

/// `navigator.usb`: the realm's `USB` in a secure context, undefined elsewhere.
pub(crate) fn usb<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    if page.is_disposed() {
        return Err(JsError::ContextDestroyed);
    }
    if !crate::worker_scope::secure_worker(s).unwrap_or_else(|| crate::secure_context::secure(s, page)) {
        return Ok(s.undefined());
    }
    MODULE.module(s, page)?.get("usb")
}

/// Whether the embedder turned the spec test APIs on (`PYRO_TEST_APIS=1`): the only thing that makes `navigator.usb.test`
/// exist.
fn test_apis() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("PYRO_TEST_APIS").is_ok_and(|v| v.trim() == "1"))
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    native.set_atom("testApis", s.function("testApis", |s, _, _| Ok(s.boolean(test_apis())))?.value())?;
    // active(): the realm's document is fully active (a worker's page always is until it is torn down).
    native.set_atom("active", s.function("active", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?.value())?;
    // allowed(): Permissions Policy `usb` allows this realm. A refused use in a window is also reported
    // (`permissions-policy-violation`); a worker has the policy of the document that started it.
    native.set_atom(
        "allowed",
        s.function("allowed", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let allowed = if args.get(0).to_bool() && !crate::worker_scope::is_worker(s) {
                crate::permissions_policy::check_feature(s, &page, "usb")
            } else {
                crate::permissions_policy::feature_allowed(&page, "usb")
            };
            Ok(s.boolean(allowed))
        })?
        .value(),
    )?;
    // opaqueTop(): the top-level document's origin is opaque (a worker: its own origin is), where Chrome blocks WebUSB.
    native.set_atom(
        "opaqueTop",
        s.function("opaqueTop", |s, _, _| {
            let page = crate::target::page_of(s)?;
            let opaque = if crate::worker_scope::is_worker(s) {
                s.realm().origin().is_none()
            } else if page.is_nested_frame() {
                page.hooks().is_some_and(|h| h.top_level_origin().is_none())
            } else {
                page.has_opaque_origin()
            };
            Ok(s.boolean(opaque))
        })?
        .value(),
    )?;
    // activation(): the document has transient user activation (`requestDevice` needs it; it is not consumed).
    native.set_atom(
        "activation",
        s.function("activation", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.has_transient_activation())))?.value(),
    )?;
    Ok(native)
}
