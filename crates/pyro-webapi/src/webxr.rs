//! WebXR Device API (`navigator.xr`, `XRSystem`, `XRSession`, `XRFrame`, ...) and WebXR Test API
//! (`navigator.xr.test`), plus lightweight WebGL1/WebGL2 rendering contexts for `XRWebGLLayer` and
//! `XRWebGLBinding`, implemented in JS (`webxr.js`) on a realm's first use. `[SecureContext]`.

use std::rc::Rc;

use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Scope, Value};

use crate::lazy_module::LazyModule;
use crate::page::PageDom;
use crate::window::WindowHost;

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpWebXR",
    source: include_str!("webxr.js"),
    url: "pyro://internal/webxr.js",
    natives: Some(natives),
};

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    let active = s.function("active", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?;
    native.set_atom("active", active.value())?;
    let has_activation = s.function("hasActivation", |s, _, _| {
        Ok(s.boolean(crate::target::page_of(s)?.has_transient_activation()))
    })?;
    native.set_atom("hasActivation", has_activation.value())?;
    let consume_activation = s.function("consumeActivation", |s, _, _| {
        crate::target::page_of(s)?.consume_transient_activation();
        Ok(s.undefined())
    })?;
    native.set_atom("consumeActivation", consume_activation.value())?;
    let notify_activation = s.function("notifyActivation", |s, _, _| {
        crate::target::page_of(s)?.notify_input_activation();
        Ok(s.undefined())
    })?;
    native.set_atom("notifyActivation", notify_activation.value())?;
    let set_dom_overlay = s.function("setDomOverlay", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let node = crate::node::opt_node_arg(s, a.get(0), "setDomOverlay").ok().flatten();
        page.dom.borrow_mut().set_xr_overlay(node);
        Ok(s.undefined())
    })?;
    native.set_atom("setDomOverlay", set_dom_overlay.value())?;
    let xr_allowed = s.function("xrSpatialTrackingAllowed", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(crate::permissions_policy::check_feature(s, &page, "xr-spatial-tracking")))
    })?;
    native.set_atom("xrSpatialTrackingAllowed", xr_allowed.value())?;
    let mark_drawn = s.function("markDrawn", |s, _, a| {
        if let Ok(el) = crate::node::node_arg(s, a.get(0), "markDrawn") {
            let page = crate::target::page_of(s)?;
            page.webgl_drawn_canvases.borrow_mut().insert(el);
            let w = a.get(2).to_number().unwrap_or(0.0) as u32;
            let h = a.get(3).to_number().unwrap_or(0.0) as u32;
            if w > 0 && h > 0 {
                if let Ok(Some(bytes)) = crate::encoding::buffer_source_bytes(s, a.get(1)) {
                    if bytes.len() == (w as usize) * (h as usize) * 4 {
                        page.webgl_bitmaps.borrow_mut().insert(el, (w, h, std::sync::Arc::new(bytes)));
                    }
                }
            }
            crate::html_in_canvas::invalidate_drawn_canvas(&page, el);
        }
        Ok(s.undefined())
    })?;
    native.set_atom("markDrawn", mark_drawn.value())?;
    let when_activated = s.function("whenActivated", |s, _, a| {
        let page = crate::target::page_of(s)?;
        crate::lifecycle::defer_js_until_activated(s, &page, a.get(0))
    })?;
    native.set_atom("whenActivated", when_activated.value())?;
    Ok(native)
}

macro_rules! secure_xr_globals {
    ($def:expr, $($name:literal),* $(,)?) => {
        $(
            $def.global_value_accessor(
                $name,
                |s, w| {
                    let page = w.page();
                    if !crate::secure_context::secure(s, page) {
                        return Ok(s.undefined());
                    }
                    MODULE.global(s, page, $name)
                },
                |s, w, value| crate::lazy_module::replace(s, w.page(), $name, value),
            );
        )*
    };
}

pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    secure_xr_globals!(
        def,
        "XRSystem",
        "XRSession",
        "XRRenderState",
        "XRFrame",
        "XRSpace",
        "XRReferenceSpace",
        "XRBoundedReferenceSpace",
        "XRView",
        "XRViewport",
        "XRRigidTransform",
        "XRPose",
        "XRViewerPose",
        "XRInputSource",
        "XRInputSourceArray",
        "XRLayer",
        "XRWebGLLayer",
        "XRWebGLBinding",
        "XRGPUBinding",
        "XRSessionEvent",
        "XRInputSourceEvent",
        "XRInputSourcesChangeEvent",
        "XRReferenceSpaceEvent",
        "XRRay",
        "XRHitTestSource",
        "XRTransientInputHitTestSource",
        "XRHitTestResult",
        "XRTransientInputHitTestResult",
        "XRAnchor",
        "XRAnchorSet",
        "XRPlane",
        "XRPlaneSet",
        "XRLightProbe",
        "XRLightEstimate",
        "XRDepthInformation",
        "XRCPUDepthInformation",
        "XRWebGLDepthInformation",
        "XRGPUDepthInformation",
        "XRCamera",
        "XRHand",
        "XRJointSpace",
        "XRJointPose",
        "XRCompositionLayer",
        "XRProjectionLayer",
        "XRQuadLayer",
        "XRCylinderLayer",
        "XREquirectLayer",
        "XRCubeLayer",
        "XRSubImage",
        "XRWebGLSubImage",
        "XRMediaBinding",
        "XRMediaQuadLayer",
        "XRMediaCylinderLayer",
        "XRMediaEquirectLayer",
        "XRDOMOverlayState",
        "XRVisibilityMaskChangeEvent",
        "XRPermissionStatus",
        "XRLayerEvent",
    );
    define_webgl_globals(def);
}

/// Registers the lazy WebGL interface names on `Window` or `WorkerGlobalScope`.
pub(crate) fn define_webgl_globals<W>(def: &mut ClassDef<W>)
where
    W: JsClass,
    W::Data: WindowHost,
{
    crate::lazy_module::lazy_globals!(
        def,
        MODULE,
        "WebGLRenderingContext",
        "WebGL2RenderingContext",
        "WebGLObject",
        "WebGLFramebuffer",
        "WebGLTexture",
        "WebGLRenderbuffer",
        "WebGLBuffer",
        "WebGLShader",
        "WebGLProgram",
        "WebGLUniformLocation",
        "WebGLActiveInfo",
        "WebGLShaderPrecisionFormat",
        "WebGLContextEvent",
        "WebGLQuery",
        "WebGLSampler",
        "WebGLSync",
        "WebGLTransformFeedback",
        "WebGLVertexArrayObject",
    );
}

/// `navigator.xr`: the realm's `XRSystem` in a secure context.
pub(crate) fn xr<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    if page.is_disposed() {
        return Err(JsError::ContextDestroyed);
    }
    if !crate::secure_context::secure(s, page) {
        return Ok(s.undefined());
    }
    MODULE.module(s, page)?.get("xr")
}

/// Creates a lightweight `WebGLRenderingContext` or `WebGL2RenderingContext` for `canvas.getContext`.
pub(crate) fn webgl_context<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    canvas: Value<'s>,
    is_webgl2: bool,
    settings: Value<'s>,
) -> JsResult<Value<'s>> {
    MODULE.helper(s, page, "createWebGLContext", &[canvas, s.boolean(is_webgl2), settings])
}

/// Snapshots and clears the WebGL context's default drawing buffer for `transferToImageBitmap`.
pub(crate) fn webgl_transfer<'s>(s: &Scope<'s>, page: &Rc<PageDom>, gl: Value<'s>) -> JsResult<Value<'s>> {
    MODULE.helper(s, page, "transferWebGLPixels", &[gl])
}
