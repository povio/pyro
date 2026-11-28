//! Remote Playback (`RemotePlayback`, `HTMLMediaElement.remote`): made in JS (remote_playback.js). A
//! headless browser has no remote playback device, so the interface is state and validation: the
//! availability is false, `prompt()` finds no device.

use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Scope, Value};

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::node::{node_value, NodeData};
use crate::window::WindowHost;

static MODULE: LazyModule = LazyModule {
    key: "lpRemotePlayback",
    source: include_str!("remote_playback.js"),
    url: "pyro://internal/remote_playback.js",
    natives: Some(natives),
};

pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    lazy_globals!(def, MODULE, "RemotePlayback");
}

/// `media.remote`: the element's `RemotePlayback` ([SameObject], kept by the module per realm).
pub(crate) fn remote<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    let element = node_value(s, n.page(), Some(n.id))?;
    let make = MODULE.module(s, n.page())?.get("remoteOf")?;
    make.as_object().ok_or_else(|| JsError::Type("interface is unavailable".into()))?.call(None, &[element])
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    // info(media) -> bit 1: `disableremoteplayback` is present; bit 2: the media element's document
    // is fully active (not detached by a removed frame or a navigation); bit 4: that document has
    // transient activation.
    let info = s.function("info", |s, _, a| {
        let n = s
            .unwrap::<crate::node::Node>(a.get(0))
            .ok_or_else(|| JsError::Type("The provided value is not of type 'HTMLMediaElement'.".into()))?;
        let page = n.page();
        let mut bits = 0.0;
        if page.dom.borrow().has_attribute(n.id, "disableremoteplayback").unwrap_or(false) {
            bits += 1.0;
        }
        if page.is_fully_active() {
            bits += 2.0;
            if page.has_transient_activation() {
                bits += 4.0;
            }
        }
        Ok(s.number(bits))
    })?;
    native.set_atom("info", info.value())?;
    // consumeActivation(media): HTML "consume user activation" of the element's document.
    let consume = s.function("consumeActivation", |s, _, a| {
        if let Some(n) = s.unwrap::<crate::node::Node>(a.get(0)) {
            n.page().consume_transient_activation();
        }
        Ok(s.undefined())
    })?;
    native.set_atom("consumeActivation", consume.value())?;
    Ok(native)
}
