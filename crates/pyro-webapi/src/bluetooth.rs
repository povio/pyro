//! Web Bluetooth WebIDL surface and `BluetoothUUID` registry
//! (`https://webbluetoothcg.github.io/web-bluetooth/`), made in JS (`bluetooth.js`) on a realm's
//! first use. Secure-context gating hides `Navigator.prototype.bluetooth` and every Web Bluetooth
//! interface except `[Exposed=Window] BluetoothUUID` from insecure windows (`secure_context.rs`).

use std::rc::Rc;

use pyro_js::{ClassDef, JsClass, JsResult, Object, Scope, Value};

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::page::PageDom;
use crate::window::WindowHost;

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpBluetooth",
    source: include_str!("bluetooth.js"),
    url: "pyro://internal/bluetooth.js",
    natives: Some(natives),
};

/// Defines the Web Bluetooth globals on a window (`BluetoothUUID` unconditionally, the rest
/// `[SecureContext]` so insecure realms observe `undefined` before `secure_context` strips them).
pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    lazy_globals!(def, MODULE, "BluetoothUUID");
    macro_rules! secure_global {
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
    secure_global!(
        "Bluetooth",
        "BluetoothDevice",
        "BluetoothRemoteGATTServer",
        "BluetoothRemoteGATTService",
        "BluetoothRemoteGATTCharacteristic",
        "BluetoothRemoteGATTDescriptor",
        "BluetoothCharacteristicProperties",
        "BluetoothManufacturerDataMap",
        "BluetoothServiceDataMap",
        "BluetoothAdvertisingEvent",
        "ValueEvent",
        "BluetoothDataFilter",
        "BluetoothManufacturerDataFilter",
        "BluetoothServiceDataFilter",
        "BluetoothLEScanFilter",
        "BluetoothLEScan",
        "BluetoothPermissionResult",
        "BluetoothLEScanPermissionResult",
    );
}

/// `navigator.bluetooth`: the realm's `[SameObject]` `Bluetooth` in a secure context, `undefined` elsewhere.
pub(crate) fn bluetooth<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    if !crate::secure_context::secure(s, page) {
        return Ok(s.undefined());
    }
    MODULE.module(s, page)?.get_atom("bluetooth")
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    native.set_atom("active", s.function("active", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?.value())?;
    native.set_atom(
        "allowed",
        s.function("allowed", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let allowed = if args.get(0).to_bool() {
                crate::permissions_policy::check_feature(s, &page, "bluetooth")
            } else {
                crate::permissions_policy::feature_allowed(&page, "bluetooth")
            };
            Ok(s.boolean(allowed))
        })?
        .value(),
    )?;
    native.set_atom(
        "opaqueTop",
        s.function("opaqueTop", |s, _, _| {
            let page = crate::target::page_of(s)?;
            let opaque = if page.is_nested_frame() {
                page.hooks().is_some_and(|h| h.top_level_origin().is_none())
            } else {
                page.has_opaque_origin()
            };
            Ok(s.boolean(opaque))
        })?
        .value(),
    )?;
    native.set_atom(
        "permissionStatus",
        s.function("permissionStatus", |s, _, _| {
            let page = crate::target::page_of(s)?;
            crate::navigator_extras::global(s, &page, "PermissionStatus")
        })?
        .value(),
    )?;
    native.set_atom(
        "whenActivated",
        s.function("whenActivated", |s, _, args| {
            let page = crate::target::page_of(s)?;
            crate::lifecycle::defer_js_until_activated(s, &page, args.get(0))
        })?
        .value(),
    )?;
    Ok(native)
}
