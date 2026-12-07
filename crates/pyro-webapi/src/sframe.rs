//! WebRTC Encoded Transform SFrame interfaces and streams.

use pyro_js::{ClassDef, JsClass, JsResult, Object, Scope, Value};

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::window::WindowHost;

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpSFrame",
    source: include_str!("sframe.js"),
    url: "pyro://internal/sframe.js",
    natives: Some(natives),
};

/// Exposes the SFrame classes on a Window realm.
pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    lazy_globals!(
        def,
        MODULE,
        "RTCRtpSFrameEncryptor",
        "RTCRtpSFrameDecryptor",
        "RTCRtpSFrameEncrypter",
        "RTCRtpSFrameDecrypter",
        "SFrameEncryptorStream",
        "SFrameDecryptorStream",
        "SFrameEncrypterStream",
        "SFrameDecrypterStream",
        "SFrameTransformErrorEvent",
    );
}

/// Returns the internal bridge object for an `RTCRtpSFrameEncryptor`/`RTCRtpSFrameDecryptor`, or `null`.
pub(crate) fn transform_bridge<'s>(s: &Scope<'s>, value: Value<'s>, role: &str) -> JsResult<Value<'s>> {
    let Ok(page) = crate::target::page_of(s) else {
        return Ok(s.null());
    };
    let Some(module) = MODULE.existing(s, &page)? else {
        return Ok(s.null());
    };
    let func = module.get_atom("transformBridge")?;
    let Some(func) = func.as_object() else {
        return Ok(s.null());
    };
    func.call(None, &[value, s.string(role)])
}

/// Installs worker-exposed SFrame classes (`SFrameEncryptorStream`, `SFrameDecryptorStream`,
/// `SFrameTransformErrorEvent`, plus `-er` aliases) on a DedicatedWorkerGlobalScope.
pub(crate) fn install_worker(s: &Scope<'_>) -> JsResult<()> {
    macro_rules! worker_iface {
        ($struct_name:ident, $js_name:literal) => {
            struct $struct_name;
            impl pyro_js::LazyGlobalInterface for $struct_name {
                const NAME: &'static str = $js_name;
                fn value<'s>(s: &Scope<'s>) -> JsResult<Value<'s>> {
                    MODULE.module(s, &crate::target::page_of(s)?)?.get_atom(Self::NAME)
                }
            }
            s.define_lazy_global_interface::<$struct_name>()?;
        };
    }
    worker_iface!(SFrameEncryptorStream, "SFrameEncryptorStream");
    worker_iface!(SFrameDecryptorStream, "SFrameDecryptorStream");
    worker_iface!(SFrameEncrypterStream, "SFrameEncrypterStream");
    worker_iface!(SFrameDecrypterStream, "SFrameDecrypterStream");
    worker_iface!(SFrameTransformErrorEvent, "SFrameTransformErrorEvent");
    Ok(())
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    native.set_atom(
        "active",
        s.function("active", |s, _, _| {
            Ok(s.boolean(crate::target::page_of(s)?.is_fully_active()))
        })?
        .value(),
    )?;
    Ok(native)
}
