//! Media Capture and Streams (`MediaStream`, `MediaStreamTrack`, `ImageCapture`, ...) and the capture
//! sources behind them, made in JS (media_stream.js) on a realm's first use. `canvas.captureStream()`
//! and `HTMLMediaElement.captureStream()` call the module's helpers (`html.rs`, `media.rs`);
//! `navigator.mediaDevices` (media_devices.js) reaches `getUserMedia` and the device list through
//! [`stream_helper`]. The fake devices are the embedder's explicit option (`media_devices.rs`).

use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Scope, Value};

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::page::PageDom;
use crate::window::WindowHost;
use std::rc::Rc;

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpMediaStream",
    source: include_str!("media_stream.js"),
    url: "pyro://internal/media_stream.js",
    natives: Some(natives),
};

pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    lazy_globals!(
        def,
        MODULE,
        "MediaStream",
        "MediaStreamTrack",
        "MediaStreamTrackEvent",
        "CanvasCaptureMediaStreamTrack",
        "OverconstrainedError",
        "MediaStreamTrackVideoStats",
        "MediaStreamTrackAudioStats",
        "ImageCapture",
        "CaptureController",
        "CropTarget",
        "RestrictionTarget",
        "BrowserCaptureMediaStreamTrack",
        "MediaStreamTrackProcessor",
        "MediaStreamTrackGenerator",
    );
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    let active = s.function("active", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?;
    native.set_atom("active", active.value())?;
    let fake = s.function("fakeDevices", |s, _, _| Ok(s.boolean(crate::media_devices::fake_devices())))?;
    native.set_atom("fakeDevices", fake.value())?;
    // policy(feature): whether the document's permissions policy lets it use `feature` (`camera`,
    // `microphone`); a refusal is also reported (`crate::permissions_policy::check_feature`).
    let policy = s.function("policy", |s, _, args| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(crate::permissions_policy::check_feature(s, &page, &args.get(0).to_string()?)))
    })?;
    native.set_atom("policy", policy.value())?;
    let kinds = s.function("elementKinds", |s, _, a| crate::media::capture_kinds(s, a.get(0)))?;
    native.set_atom("elementKinds", kinds.value())?;
    // setStreamFrame(el, width, height, rgba): the frame of the element's srcObject stream (media.rs).
    let frame = s.function("setStreamFrame", |s, _, a| crate::media::set_stream_frame(s, a.get(0), a.get(1), a.get(2), a.get(3)))?;
    native.set_atom("setStreamFrame", frame.value())?;
    // displayFrame(element | null): the page painted for a display capture (`getDisplayMedia()`).
    let display = s.function("displayFrame", |s, _, a| display_frame(s, a.get(0)))?;
    native.set_atom("displayFrame", display.value())?;
    // canvasDrawn(canvas): whether anything was drawn on the canvas's 2D surface (a canvas read but never drawn on
    // has no bitmap, so `captureStream()` has no frame of it).
    let drawn = s.function("canvasDrawn", |s, _, a| {
        let n = s.unwrap::<crate::node::Node>(a.get(0)).ok_or_else(|| JsError::Type("The provided value is not of type 'HTMLCanvasElement'.".into()))?;
        Ok(s.boolean(n.page().canvas_has_pixels(n.id)))
    })?;
    native.set_atom("canvasDrawn", drawn.value())?;
    // consumeActivation(): HTML "consume user activation" if the document has transient activation; whether it had.
    let activation = s.function("consumeActivation", |s, _, _| {
        let page = crate::target::page_of(s)?;
        let had = page.has_transient_activation();
        if had {
            page.consume_transient_activation();
        }
        Ok(s.boolean(had))
    })?;
    native.set_atom("consumeActivation", activation.value())?;
    Ok(native)
}

/// What a display capture shows (`getDisplayMedia()`): the document element painted at one pixel per CSS
/// px (the whole document from its origin; the caller crops the viewport), or `element` painted alone
/// (Element Capture), as `[width, height, rgba]`; `null` when there is nothing to paint. This is the
/// painter `drawElementImage` uses (`GeometrySource::element_image`); it runs only when a frame is
/// asked for, never on a timer. Frames of same-origin iframes are refreshed first, as a screenshot does.
fn display_frame<'s>(s: &Scope<'s>, element: Value<'s>) -> JsResult<Value<'s>> {
    let page = crate::target::page_of(s)?;
    let target = if element.is_nullish() {
        None
    } else {
        let n = s.unwrap::<crate::node::Node>(element).ok_or_else(|| JsError::Type("The provided value is not of type 'Element'.".into()))?;
        Some(n.id)
    };
    let owners: Vec<pyro_dom::NodeId> = {
        let dom = page.dom.borrow();
        let root = match target {
            Some(n) => Some(n),
            None => dom.document_element(page.document()).ok().flatten(),
        };
        let found: Vec<pyro_dom::NodeId> = match root.and_then(|root| dom.descendants(root).ok()) {
            Some(nodes) => nodes
                .filter(|&node| dom.element(node).is_ok_and(|e| e.is_html() && matches!(&*e.name.local, "iframe" | "object" | "embed" | "frame")))
                .collect(),
            None => Vec::new(),
        };
        found
    };
    if !owners.is_empty() {
        if let Some(hooks) = page.hooks() {
            hooks.refresh_frame_documents(&owners);
        }
    }
    let layout = page.layout();
    let dom = page.dom.borrow();
    let node = match target {
        Some(n) => Some(n),
        None => dom.document_element(page.document()).ok().flatten(),
    };
    let Some(node) = node else { return Ok(s.null()) };
    if !dom.is_connected(node).unwrap_or(false) {
        return Ok(s.null());
    }
    // (The rect query syncs the renderer's document, which the painting below reads.)
    let _ = layout.bounding_client_rect(&dom, node);
    let key = pyro_dom::snapshot::render_key(node);
    let Some(image) = layout.synced_geometry_source(&dom).and_then(|source| source.element_image(key, 1.0)) else {
        return Ok(s.null());
    };
    if image.pixel_width == 0 || image.pixel_height == 0 || image.rgba.len() != image.pixel_width as usize * image.pixel_height as usize * 4 {
        return Ok(s.null());
    }
    let bytes = crate::encoding::uint8_array(s, &image.rgba)?;
    Ok(s.array(&[s.number(f64::from(image.pixel_width)), s.number(f64::from(image.pixel_height)), bytes])?.value())
}

/// Calls helper `name` of this realm's media stream module.
pub(crate) fn stream_helper<'s>(s: &Scope<'s>, page: &Rc<PageDom>, name: &str, args: &[Value<'s>]) -> JsResult<Value<'s>> {
    MODULE.helper(s, page, name, args)
}
