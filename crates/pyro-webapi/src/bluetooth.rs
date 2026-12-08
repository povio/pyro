//! Web Bluetooth WebIDL surface and `BluetoothUUID` registry
//! (`https://webbluetoothcg.github.io/web-bluetooth/`), made in JS (`bluetooth.js`) on a realm's
//! first use. Secure-context gating hides `Navigator.prototype.bluetooth` and every Web Bluetooth
//! interface except `[Exposed=Window] BluetoothUUID` from insecure windows (`secure_context.rs`).

use std::rc::Rc;

use pyro_js::{ClassDef, JsClass, JsResult, Object, Persistent, Scope, Value};
use serde_json::{json, Value as Json};

use crate::bluetooth_emulation as emu;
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

fn err_json((name, message): (&'static str, String)) -> String {
    json!({ "ok": false, "name": name, "message": message }).to_string()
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
        "hasActivation",
        s.function("hasActivation", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.has_transient_activation())))?.value(),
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
    native.set_atom(
        "defer",
        s.function("defer", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let wr = s.realm().downgrade();
            let cb = Persistent::new(s, args.get(0));
            page.post_task(Box::new(move || {
                if let Some(realm) = wr.upgrade() {
                    if let Ok(scope) = realm.scope() {
                        if let Some(f) = cb.get(&scope).as_object() {
                            let _ = f.call(None, &[]);
                        }
                    }
                }
            }));
            Ok(s.undefined())
        })?
        .value(),
    )?;
    native.set_atom(
        "registerListener",
        s.function("registerListener", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let wr = s.realm().downgrade();
            let cb = Persistent::new(s, args.get(0));
            emu::register_listener(&page, wr, cb);
            Ok(s.undefined())
        })?
        .value(),
    )?;
    native.set_atom(
        "getAvailability",
        s.function("getAvailability", |s, _, _| {
            let page = crate::target::page_of(s)?;
            Ok(s.boolean(emu::get_availability(&page)))
        })?
        .value(),
    )?;
    native.set_atom(
        "getDevices",
        s.function("getDevices", |s, _, _| {
            let page = crate::target::page_of(s)?;
            Ok(s.string(&emu::get_devices(&page).to_string()))
        })?
        .value(),
    )?;
    native.set_atom(
        "forgetDevice",
        s.function("forgetDevice", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let addr = args.get(0).to_string()?;
            emu::forget_device(&page, &addr);
            Ok(s.undefined())
        })?
        .value(),
    )?;
    native.set_atom(
        "requestDevice",
        s.function("requestDevice", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let opts = args.get(0).to_string()?;
            let op_id = args.get(1).to_number()? as u64;
            let res = match emu::request_device(&page, &opts, op_id) {
                Ok(()) => json!({ "ok": true }).to_string(),
                Err(e) => err_json(e),
            };
            Ok(s.string(&res))
        })?
        .value(),
    )?;
    native.set_atom(
        "gattConnect",
        s.function("gattConnect", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let addr = args.get(0).to_string()?;
            let op_id = args.get(1).to_number()? as u64;
            let res = match emu::gatt_connect(&page, &addr, op_id) {
                Ok(Some(gen)) => json!({ "ok": true, "done": true, "connGen": gen }).to_string(),
                Ok(None) => json!({ "ok": true, "done": false }).to_string(),
                Err(e) => err_json(e),
            };
            Ok(s.string(&res))
        })?
        .value(),
    )?;
    native.set_atom(
        "gattDisconnect",
        s.function("gattDisconnect", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let addr = args.get(0).to_string()?;
            emu::gatt_disconnect(&page, &addr);
            Ok(s.undefined())
        })?
        .value(),
    )?;
    native.set_atom(
        "connStatus",
        s.function("connStatus", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let addr = args.get(0).to_string()?;
            let (connected, conn_gen) = emu::conn_status(&page, &addr);
            Ok(s.string(&json!({ "connected": connected, "connGen": conn_gen }).to_string()))
        })?
        .value(),
    )?;
    native.set_atom(
        "getPrimaryServices",
        s.function("getPrimaryServices", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let addr = args.get(0).to_string()?;
            let conn_gen = args.get(1).to_number()? as u64;
            let uuid = if args.get(2).is_nullish() { None } else { Some(args.get(2).to_string()?) };
            let res = match emu::get_primary_services(&page, &addr, conn_gen, uuid.as_deref()) {
                Ok(uuids) => json!({ "ok": true, "uuids": uuids }).to_string(),
                Err(e) => err_json(e),
            };
            Ok(s.string(&res))
        })?
        .value(),
    )?;
    native.set_atom(
        "getCharacteristics",
        s.function("getCharacteristics", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let addr = args.get(0).to_string()?;
            let conn_gen = args.get(1).to_number()? as u64;
            let svc = args.get(2).to_string()?;
            let uuid = if args.get(3).is_nullish() { None } else { Some(args.get(3).to_string()?) };
            let res = match emu::get_characteristics(&page, &addr, conn_gen, &svc, uuid.as_deref()) {
                Ok(list) => json!({ "ok": true, "characteristics": list }).to_string(),
                Err(e) => err_json(e),
            };
            Ok(s.string(&res))
        })?
        .value(),
    )?;
    native.set_atom(
        "getDescriptors",
        s.function("getDescriptors", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let addr = args.get(0).to_string()?;
            let conn_gen = args.get(1).to_number()? as u64;
            let svc = args.get(2).to_string()?;
            let ch = args.get(3).to_string()?;
            let uuid = if args.get(4).is_nullish() { None } else { Some(args.get(4).to_string()?) };
            let res = match emu::get_descriptors(&page, &addr, conn_gen, &svc, &ch, uuid.as_deref()) {
                Ok(uuids) => json!({ "ok": true, "uuids": uuids }).to_string(),
                Err(e) => err_json(e),
            };
            Ok(s.string(&res))
        })?
        .value(),
    )?;
    native.set_atom(
        "startCharOp",
        s.function("startCharOp", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let addr = args.get(0).to_string()?;
            let conn_gen = args.get(1).to_number()? as u64;
            let svc = args.get(2).to_string()?;
            let ch = args.get(3).to_string()?;
            let op_type = args.get(4).to_string()?;
            let data: Option<Vec<u8>> = if args.get(5).is_nullish() {
                None
            } else {
                serde_json::from_str(&args.get(5).to_string()?).ok()
            };
            let op_id = args.get(6).to_number()? as u64;
            let res = match emu::start_char_op(&page, &addr, conn_gen, &svc, &ch, &op_type, data, op_id) {
                Ok(pending) => json!({ "ok": true, "pending": pending }).to_string(),
                Err(e) => err_json(e),
            };
            Ok(s.string(&res))
        })?
        .value(),
    )?;
    native.set_atom(
        "startDescOp",
        s.function("startDescOp", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let addr = args.get(0).to_string()?;
            let conn_gen = args.get(1).to_number()? as u64;
            let svc = args.get(2).to_string()?;
            let ch = args.get(3).to_string()?;
            let desc = args.get(4).to_string()?;
            let op_type = args.get(5).to_string()?;
            let data: Option<Vec<u8>> = if args.get(6).is_nullish() {
                None
            } else {
                serde_json::from_str(&args.get(6).to_string()?).ok()
            };
            let op_id = args.get(7).to_number()? as u64;
            let res = match emu::start_desc_op(&page, &addr, conn_gen, &svc, &ch, &desc, &op_type, data, op_id) {
                Ok(()) => json!({ "ok": true }).to_string(),
                Err(e) => err_json(e),
            };
            Ok(s.string(&res))
        })?
        .value(),
    )?;
    native.set_atom(
        "isBlocklistedMfg",
        s.function("isBlocklistedMfg", |s, _, args| {
            let company = args.get(0).to_number()? as u16;
            let prefix: Vec<u8> = serde_json::from_str(&args.get(1).to_string()?).unwrap_or_default();
            let mask: Vec<u8> = serde_json::from_str(&args.get(2).to_string()?).unwrap_or_default();
            Ok(s.boolean(emu::is_manufacturer_data_blocklisted(company, &prefix, &mask)))
        })?
        .value(),
    )?;
    let _ = Json::Null;
    Ok(native)
}
