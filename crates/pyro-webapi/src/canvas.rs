//! `CanvasRenderingContext2D`, `OffscreenCanvas` 2D contexts, `ImageBitmap`
//! and canvas pixels, rasterized by pyro-canvas (vello_cpu).
//!
//! - The drawing state (styles, line and shadow settings, text settings,
//!   the current transform, the clipping region) is kept, saved and
//!   restored like a browser's; `font` parses and serializes the CSS
//!   shorthand, defaulting to `10px sans-serif`.
//! - The current path is built with the transform applied (kurbo geometry,
//!   `canvas_path`), so `isPointInPath`/`isPointInStroke` answer for it and
//!   for a `Path2D`, and the rasterizer gets device-space paths.
//! - Each context owns an `pyro_canvas::Surface`: its bitmap is allocated on
//!   the first draw or pixel write (reading a canvas nothing was drawn on
//!   allocates nothing) and released when the canvas is resized.
//! - Text is shaped with Parley on the system fonts (`pyro_canvas::text`), for
//!   `fillText`/`strokeText` and `measureText`.
//! - Images reach the canvas through `drawImage`, `createPattern` and
//!   `createImageBitmap`: `<img>` pixels are decoded on first use from the
//!   bytes the embedder kept ([`PageDom::set_image_bytes`]), `<video>`s give
//!   their current frame (`media::current_frame`), canvases and
//!   `OffscreenCanvas`es by snapshot, `ImageBitmap`s by their handle.
//! - Cross-origin images make the canvas origin-unclean: pixel reads
//!   (`getImageData`, `toDataURL`, `toBlob`, `convertToBlob`) then throw
//!   `SecurityError`.
//!
//! - `ImageBitmap`s are serializable and transferable, `OffscreenCanvas`es
//!   (without a context) transferable, within a thread and to and from
//!   workers ([`CanvasObject`]). `transferControlToOffscreen` makes an
//!   `OffscreenCanvas` whose frames show on its `<canvas>` ([`Placeholder`]):
//!   the thread drawing on it commits each changed frame after its task.
//!
//! The value types (`CanvasGradient`, `CanvasPattern`, `Path2D`, `ImageData`,
//! `TextMetrics`, `ImageBitmap`, `OffscreenCanvas`, `DOMMatrix`, `DOMPoint`)
//! and `createImageBitmap` are made in JS (canvas2d.js) on a realm's first
//! use of any of them, in a window or a worker.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};

use kurbo::{Affine, BezPath, Point, Rect};
use pyro_canvas::{Bitmap, ClipPath, Color, Composite, DrawState, Paint, Pixmap, Surface};
use pyro_dom::canvas_color::Space;
use pyro_dom::text_metrics::{self, FontSpec};
use pyro_dom::NodeId;
use pyro_js::sys;
use pyro_js::{Args, ClassDef, JsClass, JsError, JsResult, NoParent, Object, Persistent, Scope, Value};

use crate::canvas_path::{closed, on_outline, point_in_fill, replay, stroke_outline, Builder, Path};
use crate::lazy_module::{lazy_globals, LazyModule};
use crate::node::node_value;
use crate::page::PageDom;
use crate::util::*;
use crate::window::WindowHost;

/// Text clusters, hit testing, ShapedText and drawing parts of a line (canvas/text_api.rs).
mod text_api;

const CONTEXT_2D: &str = "__lpCanvas2d";
/// The hidden slot of a `<canvas>` wrapper holding its `ImageBitmapRenderingContext`.
const BITMAP_RENDERER: &str = "__lpCanvasBitmapRenderer";
/// The painted surface updater of a `<canvas>`'s bitmaprenderer context (hidden on the canvas wrapper).
const BITMAP_RENDERER_SURFACE: &str = "__lpCanvasBitmapRendererSurface";
const CONTEXT_WEBGL: &str = "__lpCanvasWebGL";
const CONTEXT_WEBGL_KIND: &str = "__lpCanvasWebGLKind";
/// The OffscreenCanvas of an offscreen context (hidden on its wrapper).
const OFFSCREEN: &str = "__lpOffscreen";

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpCanvas2d",
    source: include_str!("canvas2d.js"),
    url: "pyro://internal/canvas2d.js",
    natives: Some(natives),
};

pub(crate) static VIDEO_FRAMES: LazyModule = LazyModule {
    key: "lpVideoFrames",
    source: include_str!("video_frame.js"),
    url: "pyro://internal/video_frame.js",
    natives: Some(|s| {
        let limits = s.object();
        limits.set_atom("maxSide", s.number(f64::from(pyro_canvas::MAX_SIDE)))?;
        limits.set_atom("maxArea", s.number(pyro_canvas::MAX_AREA as f64))?;
        limits.set_atom("isCanvasSource", s.function("isCanvasSource", |s, _, a| {
            Ok(s.boolean(is_frame_canvas_source(s, a.get(0))?))
        })?.value())?;
        limits.set_atom("canvasSnapshot", s.function("canvasSnapshot", |s, _, a| frame_canvas_snapshot(s, a.get(0)))?.value())?;
        Ok(limits)
    }),
};

pub(crate) fn define_video_globals<W>(def: &mut ClassDef<W>)
where
    W: JsClass,
    W::Data: WindowHost,
{
    lazy_globals!(def, VIDEO_FRAMES, "VideoFrame", "VideoColorSpace");
    crate::video_decoder::define(def);
}

/// Adds the lazy interface names to pyro-browser's `Window` class.
pub(crate) fn define_globals<W>(def: &mut ClassDef<W>)
where
    W: JsClass,
    W::Data: WindowHost,
{
    define_video_globals(def);
    lazy_globals!(
        def,
        MODULE,
        "DOMQuad",
        "DOMPointReadOnly",
        "DOMPoint",
        "SVGPoint",
        "DOMMatrixReadOnly",
        "DOMMatrix",
        "SVGMatrix",
        "SVGRect",
        "DOMRectList",
        "WebKitCSSMatrix",
        "Path2D",
        "ImageData",
        "CanvasGradient",
        "CanvasPattern",
        "TextMetrics",
        "CanvasFilter",
        "ImageBitmap",
        "ImageBitmapRenderingContext",
        "OffscreenCanvas",
    );
    def.promise_method("createImageBitmap", 1, |s, w, a| call_create_image_bitmap(s, WindowHost::page(w), a));
}

fn call_create_image_bitmap<'s>(s: &Scope<'s>, page: &Rc<PageDom>, a: Args<'s>) -> JsResult<Value<'s>> {
    let f = MODULE.module(s, page)?.get("createImageBitmap")?;
    let args: Vec<_> = (0..a.len()).map(|i| a.get(i)).collect();
    f.as_object()
        .ok_or_else(|| JsError::Type("createImageBitmap unavailable".into()))?
        .call(None, &args)
}

/// The same names on a worker's global (no `WebKitCSSMatrix` there).
pub(crate) fn define_worker_globals<W>(def: &mut ClassDef<W>)
where
    W: JsClass,
    W::Data: WindowHost,
{
    lazy_globals!(
        def,
        MODULE,
        "DOMQuad",
        "DOMPointReadOnly",
        "DOMPoint",
        "DOMMatrixReadOnly",
        "DOMMatrix",
        "Path2D",
        "ImageData",
        "CanvasGradient",
        "CanvasPattern",
        "TextMetrics",
        "CanvasFilter",
        "ImageBitmap",
        "ImageBitmapRenderingContext",
        "OffscreenCanvas",
    );
    def.promise_method("createImageBitmap", 1, |s, w, a| call_create_image_bitmap(s, WindowHost::page(w), a));
    crate::lazy_module::lazy_globals!(
        def,
        crate::webxr::MODULE,
        "WebGLRenderingContext",
        "WebGL2RenderingContext",
    );
}

pub(crate) fn rect_value<'s>(s: &Scope<'s>, _page: &Rc<PageDom>, readonly: bool, rect: pyro_dom::layout::Rect) -> JsResult<Value<'s>> {
    crate::dom_rect::rect_value(s, readonly, rect)
}

/// A `SVGRect` (`getBBox()`, `createSVGRect()`): a DOMRect whose members take finite numbers only.
pub(crate) fn svg_rect_value<'s>(s: &Scope<'s>, page: &Rc<PageDom>, rect: pyro_dom::layout::Rect) -> JsResult<Value<'s>> {
    MODULE.helper(s, page, "svgRectValue", &[s.number(rect.x), s.number(rect.y), s.number(rect.width), s.number(rect.height)])
}

/// The live `SVGRect` of an `SVGAnimatedRect` (`baseVal`, or `animVal` when `animated`): `read` returns
/// the four numbers and `write(index, number)` sets one.
pub(crate) fn view_box_rect<'s>(s: &Scope<'s>, page: &Rc<PageDom>, read: Object<'s>, write: Object<'s>, animated: bool) -> JsResult<Value<'s>> {
    MODULE.helper(s, page, "viewBoxRect", &[read.value(), write.value(), s.boolean(animated)])
}

pub(crate) fn rect_list<'s>(s: &Scope<'s>, page: &Rc<PageDom>, rects: &[Value<'s>]) -> JsResult<Value<'s>> {
    MODULE.helper(s, page, "rectList", &[s.array(rects)?.value()])
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let natives = s.object();
    natives.set_atom("worker", s.boolean(crate::worker_scope::is_worker(s)))?;
    let transform = s.function("parseTransform", |s, _, a| {
        let Some((matrix, is_2d)) = pyro_dom::stylo::matrix_from_css_text(&dom_string(a.get(0))?) else { return Ok(s.null()) };
        Ok(s.array(&[s.array(&matrix.map(|v| s.number(v)))?.value(), s.boolean(is_2d)])?.value())
    })?;
    natives.set_atom("parseTransform", transform.value())?;
    let parse = s.function("parseColor", |s, _this, a| {
        Ok(match canvas_color(&dom_string(a.get(0))?) {
            Some(c) => s.string(&c),
            None => s.null(),
        })
    })?;
    natives.set_atom("parseColor", parse.value())?;
    // `addColorStop`'s color: `[serialization, legacy]` (whether it was written in a legacy color
    // syntax, from the parser), or null.
    let parse_stop = s.function("parseStopColor", |s, _this, a| {
        Ok(match parsed_color(&dom_string(a.get(0))?) {
            Some(c) => s.array(&[s.string(&c.css), s.boolean(c.legacy)])?.value(),
            None => s.null(),
        })
    })?;
    natives.set_atom("parseStopColor", parse_stop.value())?;
    let is_blob =
        s.function("isBlob", |s, _this, a| Ok(s.boolean(s.unwrap::<crate::file::Blob>(a.get(0)).is_some())))?;
    natives.set_atom("isBlob", is_blob.value())?;
    let make_bitmap = s.function("makeBitmap", |s, _this, a| make_bitmap(s, a))?;
    natives.set_atom("makeBitmap", make_bitmap.value())?;
    // The language a new OffscreenCanvas inherits (HTML "new OffscreenCanvas" steps): that of the
    // document element in a window, unknown ("") in a worker.
    let inherited = s.function("inheritedLang", |s, _this, _a| {
        if crate::worker_scope::is_worker(s) {
            return Ok(s.string(""));
        }
        let page = crate::target::page_of(s)?;
        Ok(s.string(&document_language(&page).unwrap_or_default()))
    })?;
    natives.set_atom("inheritedLang", inherited.value())?;
    text_api::install(s, &natives)?;
    let offscreen = s.function("offscreenContext", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let (w, h) = (a.get(1).to_number()?, a.get(2).to_number()?);
        let settings = context_settings(&a.get(4).to_string()?);
        let lang = if a.get(5).is_string() { a.get(5).to_string()? } else { String::new() };
        let rtl = a.get(6).to_bool();
        let context = new_context(s, &page, Target::Offscreen, size_u32(w), size_u32(h), settings, lang, rtl)?;
        s.set_hidden(context, OFFSCREEN, a.get(0))?;
        page.canvas_used.set(true);
        // An OffscreenCanvas of `transferControlToOffscreen`: its frames go
        // to the placeholder `<canvas>`.
        if let (Some(placeholder), Some(c)) =
            (placeholder_of(a.get(3))?, s.unwrap::<OffscreenCanvasRenderingContext2D>(context.value()))
        {
            let mut commits = page.canvas_commits.borrow_mut();
            commits.retain(|c| c.surface.strong_count() > 0);
            c.placeholder_canvas.set(canvas_of_placeholder(&page, &placeholder));
            c.placeholder_owner.set(placeholder.owner);
            *c.placeholder.borrow_mut() = Some(placeholder.clone());
            commits.push(FrameCommit { surface: Rc::downgrade(&c.surface), clean: c.clean.clone(), placeholder, committed: Cell::new(None) });
        }
        Ok(context.value())
    })?;
    natives.set_atom("offscreenContext", offscreen.value())?;
    let offscreen_webgl = s.function("offscreenWebGLContext", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        crate::webxr::webgl_context(s, &page, a.get(0), a.get(1).to_bool(), a.get(2))
    })?;
    natives.set_atom("offscreenWebGLContext", offscreen_webgl.value())?;
    let transfer_webgl = s.function("transferWebGL", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let (w, h) = (size_u32(a.get(1).to_number()?), size_u32(a.get(2).to_number()?));
        let pixmap = match crate::webxr::webgl_transfer(s, &page, a.get(0)) {
            Ok(pixels) => match crate::encoding::buffer_source_bytes(s, pixels) {
                Ok(Some(bytes)) if bytes.len() == (w as usize) * (h as usize) * 4 => {
                    pyro_canvas::pixmap_from_straight(bytes, w, h).and_then(Bitmap::new)
                }
                _ => None,
            },
            _ => None,
        };
        bitmap_triple(s, ImageHandle { pixmap, width: w, height: h, clean: true, space: Space::Srgb, display_p3: None, unoriented: None, float_pixels: None, svg_bytes: None })
    })?;
    natives.set_atom("transferWebGL", transfer_webgl.value())?;
    // offscreenElementImageSize(placeholder or null, elementImage or element): HTML-in-Canvas
    // `OffscreenCanvas.getElementImageDefaultSize`.
    let element_size = s.function("offscreenElementImageSize", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let placeholder = placeholder_of(a.get(0))?;
        let canvas = placeholder.as_ref().and_then(|p| canvas_of_placeholder(&page, p));
        let owner = placeholder.as_ref().and_then(|p| p.owner);
        crate::html_in_canvas::offscreen_default_size(s, &page, canvas, owner, a.get(1))
    })?;
    natives.set_atom("offscreenElementImageSize", element_size.value())?;
    // offscreenUpdateElementGeometry(placeholder or null, element, options): HTML-in-Canvas
    // `OffscreenCanvas.updateElementGeometry`.
    let offscreen_update_geom = s.function("offscreenUpdateElementGeometry", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let Some(placeholder) = placeholder_of(a.get(0))? else {
            return Err(JsError::dom("InvalidStateError", "Failed to execute 'updateElementGeometry': The OffscreenCanvas has no placeholder canvas."));
        };
        let Some(owner) = placeholder.owner else {
            return Err(JsError::dom("InvalidStateError", "Failed to execute 'updateElementGeometry': The OffscreenCanvas has no placeholder canvas."));
        };
        let element = crate::html_in_canvas::geometry_target_for_owner(s, &page, owner, a.get(1))?;
        let (values, clip, preserve_order) = crate::html_in_canvas::parse_geometry_options(s, a.get(2))?;
        placeholder.queue_geometry(GeometryOp::Update { element, values, clip, preserve_order });
        Ok(s.undefined())
    })?;
    natives.set_atom("offscreenUpdateElementGeometry", offscreen_update_geom.value())?;
    // offscreenClearElementGeometry(placeholder or null, element): HTML-in-Canvas
    // `OffscreenCanvas.clearElementGeometry`.
    let offscreen_clear_geom = s.function("offscreenClearElementGeometry", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let Some(placeholder) = placeholder_of(a.get(0))? else {
            return Err(JsError::dom("InvalidStateError", "Failed to execute 'clearElementGeometry': The OffscreenCanvas has no placeholder canvas."));
        };
        let Some(owner) = placeholder.owner else {
            return Err(JsError::dom("InvalidStateError", "Failed to execute 'clearElementGeometry': The OffscreenCanvas has no placeholder canvas."));
        };
        let element = crate::html_in_canvas::geometry_target_for_owner(s, &page, owner, a.get(1))?;
        placeholder.queue_geometry(GeometryOp::Clear { element });
        Ok(s.undefined())
    })?;
    natives.set_atom("offscreenClearElementGeometry", offscreen_clear_geom.value())?;
    let resize = s.function("resizeContext", |s, _this, a| {
        if let Some(c) = s.unwrap::<OffscreenCanvasRenderingContext2D>(a.get(0)) {
            let (w, h) = (size_u32(a.get(1).to_number()?), size_u32(a.get(2).to_number()?));
            c.reset();
            c.surface.borrow_mut().resize(w, h);
        }
        Ok(s.undefined())
    })?;
    natives.set_atom("resizeContext", resize.value())?;
    let transfer = s.function("transferContext", |s, _this, a| {
        let c = s.unwrap::<OffscreenCanvasRenderingContext2D>(a.get(0)).ok_or(JsError::ContextDestroyed)?;
        c.no_open_layer("transferToImageBitmap()")?;
        let handle = {
            let mut surface = c.surface.borrow_mut();
            let handle = ImageHandle {
                pixmap: surface.snapshot(),
                width: surface.width(),
                height: surface.height(),
                clean: c.clean.get(),
                space: c.space,
                display_p3: None,
                unoriented: None,
                float_pixels: c.float_pixels.borrow().clone().map(Arc::new),
                svg_bytes: None,
            };
            let (w, h) = (surface.width(), surface.height());
            surface.resize(w, h);
            handle
        };
        bitmap_triple(s, handle)
    })?;
    natives.set_atom("transferContext", transfer.value())?;
    let encode = s.function("encodeContext", |s, _this, a| {
        let mime = dom_string(a.get(3))?;
        let quality = if a.get(4).is_undefined() { None } else { Some(a.get(4).to_number()?) };
        let (encoding, mime) = pyro_canvas::codec::encoding_for(&mime, quality);
        let bytes = match s.unwrap::<OffscreenCanvasRenderingContext2D>(a.get(0)) {
            Some(c) => {
                c.no_open_layer("convertToBlob()")?;
                if !c.clean.get() {
                    return Err(security_error());
                }
                encode_context_data(&c, encoding)
            }
            None => Surface::new(size_u32(a.get(1).to_number()?), size_u32(a.get(2).to_number()?)).encode(encoding),
        };
        let bytes = bytes.ok_or_else(|| JsError::dom("EncodingError", "The canvas could not be encoded."))?;
        crate::file::make_blob(s, bytes.into(), mime.into(), None)
    })?;
    natives.set_atom("encodeContext", encode.value())?;
    // blankBitmap(width, height): a transparent black ImageBitmap of that size (what a
    // bitmaprenderer OffscreenCanvas without a bitmap gives transferToImageBitmap).
    let blank = s.function("blankBitmap", |s, _this, a| {
        let (w, h) = (size_u32(a.get(0).to_number()?), size_u32(a.get(1).to_number()?));
        bitmap_triple(s, ImageHandle { pixmap: None, width: w, height: h, clean: true, space: Space::Srgb, display_p3: None, unoriented: None, float_pixels: None, svg_bytes: None })
    })?;
    natives.set_atom("blankBitmap", blank.value())?;
    // encodeImage(handle or null, width, height, type, quality): a bitmaprenderer OffscreenCanvas
    // as a Blob (convertToBlob): its bitmap, or transparent black of the canvas size.
    let encode_image = s.function("encodeImage", |s, _this, a| {
        let mime = dom_string(a.get(3))?;
        let quality = if a.get(4).is_undefined() { None } else { Some(a.get(4).to_number()?) };
        let (encoding, mime) = pyro_canvas::codec::encoding_for(&mime, quality);
        let handle = if a.get(0).is_null() { None } else { handle_of(a.get(0))? };
        let size = (size_u32(a.get(1).to_number()?), size_u32(a.get(2).to_number()?));
        let bytes = encode_handle(handle, size, encoding)?
            .ok_or_else(|| JsError::dom("EncodingError", "The canvas could not be encoded."))?;
        crate::file::make_blob(s, bytes.into(), mime.into(), None)
    })?;
    natives.set_atom("encodeImage", encode_image.value())?;
    // updateBitmapRenderer(canvasEl, handleOrNull): updates the registered Surface of an
    // HTMLCanvasElement's bitmaprenderer context so the page renderer paints the transferred bitmap.
    let update_br = s.function("updateBitmapRenderer", |s, _this, a| {
        let Some(el) = a.get(0).as_object() else { return Ok(s.undefined()) };
        let Some(updater) = s.get_hidden(el, BITMAP_RENDERER_SURFACE)?.and_then(|v| v.as_object()) else {
            return Ok(s.undefined());
        };
        updater.call(None, &[a.get(1)])?;
        Ok(s.undefined())
    })?;
    natives.set_atom("updateBitmapRenderer", update_br.value())?;
    Ok(natives)
}

/// A bitmaprenderer canvas's output encoded: `handle`'s pixels at its size, or transparent black
/// of `canvas` size without one. SecurityError for a bitmap that is not origin-clean.
fn encode_handle(
    handle: Option<ImageHandle>,
    canvas: (u32, u32),
    encoding: pyro_canvas::Encoding,
) -> JsResult<Option<Vec<u8>>> {
    let Some(handle) = handle else { return Ok(Surface::new(canvas.0, canvas.1).encode(encoding)) };
    if !handle.clean {
        return Err(security_error());
    }
    let handle = handle_in(handle, Space::Srgb);
    let mut surface = Surface::new(handle.width, handle.height);
    if let Some(image) = &handle.pixmap {
        let src = Rect::new(0.0, 0.0, f64::from(image.width()), f64::from(image.height()));
        let dst = Rect::new(0.0, 0.0, f64::from(handle.width), f64::from(handle.height));
        surface.draw_image(image, src, dst, &State::new().draw_state());
    }
    Ok(surface.encode(encoding))
}

/// What a `<canvas>`'s bitmaprenderer context shows (`element`: its wrapper): `None` without
/// such a context, `Some(None)` for transparent black of the canvas size (no bitmap, or null
/// transferred), else the bitmap at its own size.
fn renderer_output(s: &Scope<'_>, page: &Rc<PageDom>, element: Object<'_>) -> JsResult<Option<Option<ImageHandle>>> {
    let Some(context) = s.get_hidden(element, BITMAP_RENDERER)? else { return Ok(None) };
    let shown = MODULE.helper(s, page, "rendererImage", &[context])?;
    let Some(shown) = shown.as_object() else { return Ok(Some(None)) };
    Ok(Some(handle_of(shown.get_index(0)?)?))
}

fn size_u32(v: f64) -> u32 {
    if v.is_finite() && v > 0.0 {
        v.min(f64::from(u32::MAX)) as u32
    } else {
        0
    }
}

fn security_error() -> JsError {
    JsError::dom("SecurityError", "The canvas has been tainted by cross-origin data.")
}

/// A CSS color as canvas serializes it (`pyro_dom::canvas_color`): `#rrggbb`
/// or `rgba(r, g, b, a)` for legacy sRGB syntaxes, CSS serialization for the
/// rest. `currentcolor` is black (no element style applies). `None` when
/// `value` is not a CSS color: the caller keeps its previous value.
pub(crate) fn canvas_color(value: &str) -> Option<String> {
    parsed_color(value).map(|c| c.css)
}

fn parsed_color(value: &str) -> Option<pyro_dom::canvas_color::CanvasColor> {
    pyro_dom::canvas_color::parse(value, [0.0, 0.0, 0.0, 1.0])
}

/// `value` as a fill, stroke or shadow color of `c`: `currentcolor` is the
/// computed `color` of a connected `<canvas>` when the color is set, else
/// black (an OffscreenCanvas, a disconnected element).
fn context_color(c: &ContextData, value: &str) -> Option<pyro_dom::canvas_color::CanvasColor> {
    let black = [0.0, 0.0, 0.0, 1.0];
    let lower = value.to_ascii_lowercase();
    let needs_current = lower.contains("currentcolor");
    let needs_style = lower.contains("accentcolor");
    if needs_current || needs_style {
        if let Target::Element(canvas) = c.target {
            if let Some(layout) = c.page.try_layout() {
                let dom = c.page.dom.borrow();
                let current = if needs_current {
                    let color = layout.computed_style_value(&dom, canvas, "color");
                    pyro_dom::canvas_color::parse(&color, black).map_or(black, |v| v.rgba)
                } else {
                    black
                };
                if needs_style {
                    let style = layout.style().stylo_style(&dom, canvas);
                    return pyro_dom::canvas_color::parse_in_with_style_hdr(
                        value,
                        current,
                        c.space,
                        style.as_deref(),
                        Some(layout.viewport()),
                        c.float16 && c.tone_extended,
                    );
                }
                return pyro_dom::canvas_color::parse_in_with_style_hdr(
                    value,
                    current,
                    c.space,
                    None,
                    None,
                    c.float16 && c.tone_extended,
                );
            }
        }
    }
    pyro_dom::canvas_color::parse_in_with_style_hdr(
        value,
        black,
        c.space,
        None,
        None,
        c.float16 && c.tone_extended,
    )
}

/// The color of a [`canvas_color`] serialization.
fn color_of(serialized: &str) -> Color {
    if let Some(v) = serialized.strip_prefix('#').filter(|h| h.len() == 6).and_then(|h| u32::from_str_radix(h, 16).ok()) {
        return Color::from_rgba8((v >> 16) as u8, (v >> 8) as u8, v as u8, 255);
    }
    // `rgba(r, g, b, a)` as canvas_color prints it (the shadow color of every
    // draw): read directly; other serializations (`color(...)`, `lab(...)`)
    // go through the parser.
    if let Some(inner) = serialized.strip_prefix("rgba(").and_then(|r| r.strip_suffix(')')) {
        let parts: Vec<f32> = inner.split(',').filter_map(|p| p.trim().parse().ok()).collect();
        if let [r, g, b, a] = parts[..] {
            return Color::new([r / 255.0, g / 255.0, b / 255.0, a.clamp(0.0, 1.0)]);
        }
    }
    parsed_color(serialized).map_or(Color::BLACK, |c| Color::new(c.rgba))
}

/// A gradient or pattern's paint, made again when its record's version
/// changes (`addColorStop`, `setTransform`).
type PaintCache = Rc<RefCell<Option<(f64, Paint, bool)>>>;

#[derive(Clone)]
enum Style {
    Color(String, Color),
    /// A CanvasGradient or CanvasPattern of the context's realm.
    Object(Persistent, PaintCache),
}

#[derive(Clone)]
pub(crate) struct State {
    font: FontSpec,
    text_align: &'static str,
    text_baseline: &'static str,
    direction: &'static str,
    fill_style: Style,
    stroke_style: Style,
    global_alpha: f64,
    composite: &'static str,
    pub(crate) line_width: f64,
    pub(crate) line_cap: &'static str,
    pub(crate) line_join: &'static str,
    pub(crate) miter_limit: f64,
    line_dash: Vec<f64>,
    line_dash_offset: f64,
    shadow_blur: f64,
    shadow_color: String,
    /// `shadow_color` in the context's color space.
    shadow_rgba: Color,
    shadow_offset_x: f64,
    shadow_offset_y: f64,
    image_smoothing: bool,
    image_smoothing_quality: &'static str,
    filter: String,
    /// pyro: `filter` resolved for drawing (`None` for `none`): its value and the markup of the
    /// document's elements it references (`canvas_filter`).
    filter_spec: Option<pyro_canvas::CanvasFilter>,
    /// pyro: drawing with `filter` taints the canvas (a filter primitive
    /// colored from a link's visited-dependent `currentcolor`).
    filter_taints: bool,
    /// pyro: the `CanvasFilter` object `filter` was set to (what the getter returns); its
    /// rendering is `filter_spec`, `filter` then reads "none".
    filter_object: Option<Persistent>,
    letter_spacing: String,
    word_spacing: String,
    /// pyro: `lang` (any string; `inherit` by default). Stored only: text is shaped without it.
    lang: String,
    font_kerning: &'static str,
    text_rendering: &'static str,
    pub(crate) transform: Affine,
    /// The clipping region: the intersection of these (device space).
    clip: Rc<Vec<ClipPath>>,
}

impl State {
    pub(crate) fn new() -> Self {
        let black = Style::Color("#000000".into(), Color::BLACK);
        State {
            font: default_font(),
            text_align: "start",
            text_baseline: "alphabetic",
            direction: "inherit",
            fill_style: black.clone(),
            stroke_style: black,
            global_alpha: 1.0,
            composite: "source-over",
            line_width: 1.0,
            line_cap: "butt",
            line_join: "miter",
            miter_limit: 10.0,
            line_dash: Vec::new(),
            line_dash_offset: 0.0,
            shadow_blur: 0.0,
            shadow_color: "rgba(0, 0, 0, 0)".into(),
            shadow_rgba: Color::TRANSPARENT,
            shadow_offset_x: 0.0,
            shadow_offset_y: 0.0,
            image_smoothing: true,
            image_smoothing_quality: "low",
            filter: "none".into(),
            filter_spec: None,
            filter_taints: false,
            filter_object: None,
            letter_spacing: "0px".into(),
            word_spacing: "0px".into(),
            lang: "inherit".into(),
            font_kerning: "auto",
            text_rendering: "auto",
            transform: Affine::IDENTITY,
            clip: Rc::new(Vec::new()),
        }
    }

    fn draw_state(&self) -> DrawState<'_> {
        let shadow_color = self.shadow_rgba;
        DrawState {
            transform: self.transform,
            alpha: self.global_alpha as f32,
            composite: Composite::from_name(self.composite).unwrap_or(Composite::SourceOver),
            clip: &self.clip,
            shadow: (shadow_color.components[3] > 0.0).then(|| pyro_canvas::Shadow {
                color: shadow_color,
                blur: self.shadow_blur,
                offset: kurbo::Vec2::new(self.shadow_offset_x, self.shadow_offset_y),
            }),
            smoothing: self.image_smoothing,
            filter: self.filter_spec.as_ref(),
        }
    }

    pub(crate) fn stroke(&self) -> kurbo::Stroke {
        let cap = match self.line_cap {
            "round" => kurbo::Cap::Round,
            "square" => kurbo::Cap::Square,
            _ => kurbo::Cap::Butt,
        };
        let join = match self.line_join {
            "round" => kurbo::Join::Round,
            "bevel" => kurbo::Join::Bevel,
            _ => kurbo::Join::Miter,
        };
        let stroke =
            kurbo::Stroke::new(self.line_width).with_caps(cap).with_join(join).with_miter_limit(self.miter_limit);
        // A dash pattern of zeros draws a solid line, as no pattern does.
        if self.line_dash.iter().any(|d| *d > 0.0) {
            stroke.with_dashes(self.line_dash_offset, self.line_dash.iter().copied())
        } else {
            stroke
        }
    }
}

/// What a context draws into.
#[derive(Clone, Copy, PartialEq)]
enum Target {
    /// A `<canvas>`: its `width`/`height` attributes size the bitmap.
    Element(NodeId),
    /// An `OffscreenCanvas` (hidden on the wrapper as [`OFFSCREEN`]).
    Offscreen,
    /// A CSS Painting API `PaintRenderingContext2D` scaled by `dpr`.
    PaintWorklet { dpr: f64 },
}

pub struct ContextData {
    page: Rc<PageDom>,
    target: Target,
    /// An OffscreenCanvas's inherited language, set when it was created (`""`: explicitly
    /// unknown): what `lang = "inherit"` resolves to for it, whatever the document says later.
    inherited_lang: String,
    /// An OffscreenCanvas's inherited text direction (from `transferControlToOffscreen()`).
    inherited_rtl: bool,
    /// An OffscreenCanvas of `transferControlToOffscreen`: the placeholder `<canvas>` it draws
    /// for, the canvas whose ElementImages (and only those) it may draw.
    placeholder_canvas: Cell<Option<NodeId>>,
    /// Owner key of the placeholder `<canvas>` (preserved across worker transfer).
    placeholder_owner: Cell<Option<(usize, NodeId)>>,
    placeholder: RefCell<Option<Arc<Placeholder>>>,
    state: RefCell<State>,
    stack: RefCell<Vec<State>>,
    /// pyro: the layers `beginLayer` opened (innermost last); their pixels are in `surface`.
    layers: RefCell<Vec<Layer>>,
    path: RefCell<Path>,
    surface: Rc<RefCell<Surface>>,
    /// HTML "origin-clean": nothing cross-origin was drawn.
    clean: Rc<Cell<bool>>,
    /// The `colorSpace` of the context's settings: the space the bitmap's
    /// values are in.
    space: Space,
    /// pyro: `colorType: "float16"`. The bitmap stays 8-bit, which cannot keep a float canvas's
    /// values outside its gamut, so such a canvas does not convert pixels between color spaces
    /// ([`ContextData::pixel_space`]): it keeps the values it is given in whatever space they
    /// come, which round-trips them as a float canvas does (WPT color-type `*.f16*`).
    float16: bool,
    /// Optional unclamped straight-RGBA `f32` backing for `colorType: "float16"`
    /// canvases when float16 `ImageData` / `ImageBitmap` pixels are drawn or put.
    float_pixels: RefCell<Option<Vec<f32>>>,
    /// `toneMapping.mode === "extended"`.
    tone_extended: bool,
    /// `desynchronized` setting requested at context creation.
    desynchronized: bool,
    /// `willReadFrequently` setting requested at context creation.
    will_read_frequently: bool,
    /// `Dom::version()` at the last `sync_size` check (skipping attribute reads when unchanged).
    synced_dom_version: Cell<u64>,
    /// Reusable scratch path for `fillRect` / `strokeRect` / `clearRect` to avoid per-call Vec allocs.
    scratch_path: RefCell<Path>,
    /// Cached `(path2d_id, ops_len, transform, device_bez, closed_device_bez)` so repeated
    /// `fill(path2d)` / `stroke(path2d)` calls skip JS op-array replay and `closed()` cloning.
    path2d_cache: RefCell<Option<(u64, u32, Affine, BezPath, Option<BezPath>)>>,
}

/// pyro: an open layer (HTML canvas layers): what `beginLayer` saved of the state, like a
/// `save()` entry that only `endLayer` pops, and the filter `endLayer` applies to the layer.
struct Layer {
    saved: State,
    /// The length of the `save()` stack when the layer was opened: a `restore()` or `endLayer()`
    /// that finds the stack this long has the layer on top.
    depth: usize,
    filter: Option<pyro_canvas::CanvasFilter>,
    /// The filter paints with a color that `:visited` may decide (`canvas_filter`).
    taints: bool,
    /// The CTM was non-invertible when `beginLayer()` was called: the entire layer
    /// is non-rasterizable even if `setTransform` restores an invertible matrix inside.
    non_invertible: bool,
}

impl ContextData {
    /// HTML: an operation that would read the canvas's pixels or share them throws
    /// InvalidStateError while a layer is open.
    fn no_open_layer(&self, what: &str) -> JsResult<()> {
        if self.layers.borrow().is_empty() {
            return Ok(());
        }
        Err(JsError::dom("InvalidStateError", format!("{what} cannot be used while a layer is open: call endLayer() first.")))
    }

    /// The space pixels of space `other` are converted to on their way into or out of the
    /// bitmap: the context's color space, or `other` itself (no conversion) for a float16
    /// canvas.
    fn pixel_space(&self, other: Space) -> Space {
        if self.float16 {
            other
        } else {
            self.space
        }
    }

    fn base_transform(&self) -> Affine {
        match self.target {
            Target::PaintWorklet { dpr } if dpr != 1.0 && dpr.is_finite() && dpr > 0.0 => Affine::scale(dpr),
            _ => Affine::IDENTITY,
        }
    }

    fn reset(&self) {
        let mut state = State::new();
        state.transform = self.base_transform();
        *self.state.borrow_mut() = state;
        self.stack.borrow_mut().clear();
        // The layers' pixels go with the surface's reset (`Surface::resize`).
        self.layers.borrow_mut().clear();
        *self.path.borrow_mut() = Path::default();
        *self.float_pixels.borrow_mut() = None;
        // HTML: resetting the rendering context clears the bitmap and resets origin-clean.
        self.clean.set(true);
    }

    /// An element canvas whose size attributes changed without its IDL
    /// setters (`setAttribute`): reset as HTML does, before drawing or
    /// reading.
    fn sync_size(&self) {
        let Target::Element(canvas) = self.target else { return };
        let dom_version = self.page.dom.borrow().version();
        if dom_version == self.synced_dom_version.get() && self.page.canvas_placeholders.borrow().is_empty() {
            return;
        }
        let (w, h) = canvas_size(&self.page, canvas);
        self.synced_dom_version.set(dom_version);
        let mut surface = self.surface.borrow_mut();
        if surface.width() != w || surface.height() != h {
            surface.resize(w, h);
            drop(surface);
            self.reset();
        }
    }

    /// Notifies HTML-in-Canvas that this element canvas's bitmap was drawn into.
    fn notify_drawn(&self) {
        if let Target::Element(canvas) = self.target {
            crate::html_in_canvas::invalidate_drawn_canvas(&self.page, canvas);
        }
    }
}

fn default_font() -> FontSpec {
    text_metrics::parse_font("10px sans-serif", 10.0).expect("default canvas font")
}

fn to_canvas_space(space: pyro_canvas::codec::DecodedColorSpace) -> Space {
    match space {
        pyro_canvas::codec::DecodedColorSpace::Srgb => Space::Srgb,
        pyro_canvas::codec::DecodedColorSpace::SrgbLinear => Space::SrgbLinear,
        pyro_canvas::codec::DecodedColorSpace::DisplayP3 => Space::DisplayP3,
        pyro_canvas::codec::DecodedColorSpace::DisplayP3Linear => Space::DisplayP3Linear,
    }
}

fn root_font_metrics(c: &ContextData) -> (f64, f64) {
    let root = c.page.dom.borrow().document_element(c.page.document()).ok().flatten();
    let Some(root) = root else { return (16.0, 16.0 * 1.2) };
    crate::animation_events::layout_flush(&c.page, root);
    let size = c
        .page
        .try_layout()
        .map(|layout| layout.computed_style_value(&c.page.dom.borrow(), root, "font-size"))
        .as_deref()
        .and_then(|v| v.strip_suffix("px"))
        .and_then(|n| n.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n >= 0.0)
        .unwrap_or(16.0);
    (size, root_line_height(&c.page))
}

/// The size relative canvas `font` sizes resolve against: the computed
/// `font-size` of a connected `<canvas>`, else 10px (an OffscreenCanvas, a
/// disconnected element).
fn font_parent_size(c: &ContextData) -> f64 {
    let Target::Element(canvas) = c.target else { return 10.0 };
    let size = c.page.try_layout().map(|layout| layout.computed_style_value(&c.page.dom.borrow(), canvas, "font-size"));
    size.as_deref()
        .and_then(|v| v.strip_suffix("px"))
        .and_then(|n| n.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n >= 0.0)
        .unwrap_or(10.0)
}

/// The `line-height` the `lh` unit of a canvas `font` size resolves against: the computed
/// `line-height` of a connected `<canvas>`; `normal` (and an OffscreenCanvas or disconnected
/// canvas, which have no style) is 1.2 of `parent_size`, as `lh` of the other font-relative
/// units is approximated here.
fn font_parent_line_height(c: &ContextData, parent_size: f64) -> f64 {
    let Target::Element(canvas) = c.target else { return parent_size * 1.2 };
    let height = c.page.try_layout().map(|layout| layout.computed_style_value(&c.page.dom.borrow(), canvas, "line-height"));
    height
        .as_deref()
        .and_then(|v| v.strip_suffix("px"))
        .and_then(|n| n.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n >= 0.0)
        .unwrap_or(parent_size * 1.2)
}

/// pyro: a canvas `filter` value for drawing: `None` for `none` (or nothing); else the value
/// and the markup of the `<filter>` elements of the document its `url(#id)`s name (an `id` the
/// document lacks is left out: the filter then names nothing, and draws nothing filtered).
///
/// The flag says whether drawing with it taints the canvas: as in Blink, a
/// referenced `<filter>` inside a link (`<a href>`) whose flood or lighting
/// color takes `currentcolor` paints with a color that `:visited` may decide,
/// which a page must not read back.
fn fetch_external_svg(page: &PageDom, url: &url::Url) -> Option<String> {
    use pyro_net::{Destination, Request, ResponseEvent, ResponseKind};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let net_ref = page.net.borrow();
    let net = net_ref.as_ref()?;
    let net_url = pyro_net::Url::parse(url.as_str()).ok()?;
    let mut request = Request::get(net_url, Destination::Image);
    request.skip_interception = true;
    request.frame_id = page.request_context().frame_id;
    page.apply_request_defaults(&mut request);
    let (tx, rx) = mpsc::channel();
    let sink: pyro_net::ResponseSink = Box::new(move |event| {
        let _ = tx.send(event);
    });
    let id = net.next_request_id();
    crate::service_worker::route_blocking(page, net, id, request, sink);
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut body = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            net.cancel(id);
            return None;
        }
        match rx.recv_timeout(remaining) {
            Ok(ResponseEvent::Redirect { .. } | ResponseEvent::EarlyHints { .. }) => {}
            Ok(ResponseEvent::Response(head)) => {
                if !head.status.is_success() && !matches!(head.kind, ResponseKind::Opaque) {
                    net.cancel(id);
                    return None;
                }
            }
            Ok(ResponseEvent::Data(chunk)) => {
                if body.len() + chunk.len() > 4 * 1024 * 1024 {
                    net.cancel(id);
                    return None;
                }
                body.extend_from_slice(&chunk);
            }
            Ok(ResponseEvent::Finished { .. }) => break,
            Ok(ResponseEvent::Failed(_)) | Err(_) => return None,
        }
    }
    String::from_utf8(body).ok()
}

fn extract_svg_filter_element(svg: &str, id: &str) -> Option<String> {
    let mut search_from = 0usize;
    while let Some(rel) = svg[search_from..].find("<filter") {
        let start = search_from + rel;
        let after = svg.as_bytes().get(start + 7).copied();
        if !after.is_some_and(|b| b.is_ascii_whitespace() || b == b'>' || b == b'/') {
            search_from = start + 7;
            continue;
        }
        let Some(tag_end_rel) = svg[start..].find('>') else { break };
        let open_tag = &svg[start..start + tag_end_rel + 1];
        let has_id = open_tag.contains(&format!("id=\"{id}\"")) || open_tag.contains(&format!("id='{id}'"));
        if !has_id {
            search_from = start + tag_end_rel + 1;
            continue;
        }
        if open_tag.ends_with("/>") {
            return Some(open_tag.to_owned());
        }
        let mut depth = 1usize;
        let mut cursor = start + tag_end_rel + 1;
        while depth > 0 {
            let next_open = svg[cursor..].find("<filter");
            let next_close = svg[cursor..].find("</filter>");
            match (next_open, next_close) {
                (Some(o), Some(c)) if o < c => {
                    let b = svg.as_bytes().get(cursor + o + 7).copied();
                    if b.is_some_and(|ch| ch.is_ascii_whitespace() || ch == b'>' || ch == b'/') {
                        depth += 1;
                    }
                    cursor += o + 7;
                }
                (_, Some(c)) => {
                    depth -= 1;
                    cursor += c + "</filter>".len();
                }
                _ => return None,
            }
        }
        return Some(svg[start..cursor].to_owned());
    }
    None
}

fn resolve_filter_lh_rlh(input: &str, lh_px: f64, rlh_px: f64) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let is_num_start = bytes[i].is_ascii_digit()
            || ((bytes[i] == b'.' || bytes[i] == b'-' || bytes[i] == b'+')
                && i + 1 < bytes.len()
                && (bytes[i + 1].is_ascii_digit() || (bytes[i + 1] == b'.' && i + 2 < bytes.len() && bytes[i + 2].is_ascii_digit())));
        let prev_is_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'-' || bytes[i - 1] == b'_' || bytes[i - 1] == b'#');
        if is_num_start && !prev_is_ident {
            let num_start = i;
            if bytes[i] == b'-' || bytes[i] == b'+' {
                i += 1;
            }
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'.' {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if let Ok(num) = input[num_start..i].parse::<f64>() {
                let rest = &input[i..];
                let unit = if rest.len() >= 3 && rest[..3].eq_ignore_ascii_case("rlh") {
                    Some((3, rlh_px))
                } else if rest.len() >= 2 && rest[..2].eq_ignore_ascii_case("lh") {
                    Some((2, lh_px))
                } else {
                    None
                };
                if let Some((ulen, factor)) = unit {
                    let after = i + ulen;
                    let ident_continues = after < bytes.len() && (bytes[after].is_ascii_alphanumeric() || bytes[after] == b'-' || bytes[after] == b'_');
                    if !ident_continues {
                        use std::fmt::Write;
                        let _ = write!(out, "{}px", num * factor);
                        i = after;
                        continue;
                    }
                }
            }
            out.push_str(&input[num_start..i]);
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn root_line_height(page: &PageDom) -> f64 {
    let Ok(Some(root)) = page.dom.borrow().document_element(page.document()) else { return 16.0 * 1.2 };
    let dom = page.dom.borrow();
    if let Some(layout) = page.try_layout() {
        let lh = layout.computed_style_value(&dom, root, "line-height");
        if let Some(px) = lh.strip_suffix("px").and_then(|n| n.parse::<f64>().ok()).filter(|n| n.is_finite() && *n >= 0.0) {
            return px;
        }
        let fs = layout.computed_style_value(&dom, root, "font-size");
        if let Some(px) = fs.strip_suffix("px").and_then(|n| n.parse::<f64>().ok()).filter(|n| n.is_finite() && *n >= 0.0) {
            return px * 1.2;
        }
    }
    16.0 * 1.2
}

fn canvas_filter(page: &Rc<PageDom>, value: &str, lh_px: f64, rlh_px: f64) -> (Option<pyro_canvas::CanvasFilter>, bool) {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return (None, false);
    }
    if trimmed.contains("url(") {
        crate::animation_events::layout_flush(page, page.document());
    }
    let mut taints = false;
    let mut defs = String::new();
    let mut normalized = String::with_capacity(trimmed.len());
    let mut rest = trimmed;
    let base_url = {
        let dom = page.dom.borrow();
        let doc = page.document();
        dom.document_base_url(doc).ok().and_then(|s| url::Url::parse(&s).ok())
    };
    while let Some(at) = rest.find("url(") {
        normalized.push_str(&rest[..at]);
        let after = &rest[at + 4..];
        let Some(end) = after.find(')') else {
            normalized.push_str(&rest[at..]);
            rest = "";
            break;
        };
        let reference = after[..end].trim().trim_matches(|c| c == '"' || c == '\'');
        if let Some(id) = reference.strip_prefix('#') {
            let dom = page.dom.borrow();
            let doc = page.document();
            if let Some(el) = dom.get_element_by_id(doc, id).ok().flatten() {
                if let Ok(markup) = dom.xml_serialize(el) {
                    taints |= cross_origin_feimage_filter(&dom, doc, el);
                    if let Some(layout) = page.try_layout() {
                        taints |= layout.style().svg_filter_visited_differs(&dom, el);
                        defs.push_str(&inline_svg_filter_styles(&dom, &layout, el, &markup));
                    } else {
                        taints |= visited_dependent_filter(&dom, el, &markup);
                        defs.push_str(&markup);
                    }
                }
            }
            normalized.push_str("url(#");
            normalized.push_str(id);
            normalized.push(')');
        } else if let Some((doc_part, id)) = reference.split_once('#') {
            if !doc_part.is_empty() && !id.is_empty() {
                if let Some(resolved) = base_url.as_ref().and_then(|b| b.join(doc_part).ok()) {
                    if base_url.as_ref().is_some_and(|b| resolved.origin() != b.origin()) {
                        taints = true;
                    }
                    if let Some(svg_text) = fetch_external_svg(page, &resolved) {
                        if let Some(filter_markup) = extract_svg_filter_element(&svg_text, id) {
                            defs.push_str(&filter_markup);
                            normalized.push_str("url(#");
                            normalized.push_str(id);
                            normalized.push(')');
                        } else {
                            normalized.push_str(&rest[at..at + 4 + end + 1]);
                        }
                    } else {
                        normalized.push_str(&rest[at..at + 4 + end + 1]);
                    }
                } else {
                    normalized.push_str(&rest[at..at + 4 + end + 1]);
                }
            } else {
                normalized.push_str(&rest[at..at + 4 + end + 1]);
            }
        } else {
            normalized.push_str(&rest[at..at + 4 + end + 1]);
        }
        rest = &after[end + 1..];
    }
    normalized.push_str(rest);
    let defs = resolve_filter_lh_rlh(&defs, lh_px, rlh_px);
    let dom = page.dom.borrow();
    let doc = page.document();
    let Some(data) = dom.document_data(doc).ok() else { return (None, taints) };
    let resolved = resolve_filter_system_colors(&resolve_filter_lh_rlh(&normalized, lh_px, rlh_px));
    let spec = pyro_canvas::CanvasFilter {
        page: data.raster_budget.clone(),
        value: resolved,
        defs,
        transform: Affine::IDENTITY,
    };
    (Some(spec), taints)
}

/// Whether `<filter>` `el` contains an `<feImage>` whose `href`/`xlink:href` resolves to a
/// different origin than `doc` (taints a 2D canvas per HTML Canvas / Filter Effects).
fn cross_origin_feimage_filter(dom: &pyro_dom::Dom, doc: NodeId, el: NodeId) -> bool {
    let Ok(base_str) = dom.document_base_url(doc) else { return false };
    let Ok(base) = url::Url::parse(&base_str) else { return false };
    let Ok(desc) = dom.descendants(el) else { return false };
    for node in desc {
        let Ok(e) = dom.element(node) else { continue };
        if !(&*e.name.ns == "http://www.w3.org/2000/svg" && (&*e.name.local).eq_ignore_ascii_case("feImage")) {
            continue;
        }
        let href = dom
            .get_attribute(node, "href")
            .ok()
            .flatten()
            .or_else(|| dom.get_attribute_ns(node, Some("http://www.w3.org/1999/xlink"), "href").ok().flatten());
        let Some(href) = href.map(str::trim).filter(|h| !h.is_empty() && !h.starts_with('#')) else {
            continue;
        };
        let Ok(resolved) = base.join(href) else { continue };
        if !matches!(resolved.scheme(), "data" | "about") && resolved.origin() != base.origin() {
            return true;
        }
    }
    false
}

/// Replace CSS Color 4 system color keywords in a canvas `filter` string with their resolved
/// light-mode sRGB values (matching Stylo's `Device::system_color`) so `usvg` can parse them.
fn resolve_filter_system_colors(input: &str) -> String {
    fn system_color_rgb(word: &str) -> Option<&'static str> {
        match word.to_ascii_lowercase().as_str() {
            "accentcolor" => Some("rgb(0, 102, 204)"),
            "accentcolortext" => Some("rgb(255, 255, 255)"),
            "activetext" => Some("rgb(238, 0, 0)"),
            "linktext" => Some("rgb(0, 0, 238)"),
            "visitedtext" => Some("rgb(85, 26, 139)"),
            "buttonborder" | "activeborder" | "inactiveborder" | "threeddarkshadow"
            | "threedhighlight" | "threedlightshadow" | "threedshadow" | "windowframe" => Some("rgb(153, 153, 153)"),
            "buttonface" | "buttonhighlight" | "buttonshadow" | "threedface" => Some("rgb(239, 239, 239)"),
            "buttontext" | "canvastext" | "captiontext" | "infotext" | "menutext"
            | "windowtext" | "fieldtext" | "highlighttext" | "marktext" => Some("rgb(0, 0, 0)"),
            "canvas" | "activecaption" | "appworkspace" | "background" | "inactivecaption"
            | "infobackground" | "menu" | "scrollbar" | "window" | "field" => Some("rgb(255, 255, 255)"),
            "graytext" | "inactivecaptiontext" => Some("rgb(109, 109, 109)"),
            "highlight" => Some("rgb(0, 65, 198)"),
            "mark" => Some("rgb(255, 235, 59)"),
            "selecteditem" => Some("rgb(0, 102, 204)"),
            "selecteditemtext" => Some("rgb(255, 255, 255)"),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                i += 1;
            }
            let word = &input[start..i];
            // Skip function names (followed by '(') and url(...) contents.
            let is_fn = i < bytes.len() && bytes[i] == b'(';
            if is_fn && word.eq_ignore_ascii_case("url") {
                if let Some(close) = input[i..].find(')') {
                    out.push_str(&input[start..i + close + 1]);
                    i += close + 1;
                    continue;
                }
            }
            if let Some(rgb) = (!is_fn).then(|| system_color_rgb(word)).flatten() {
                out.push_str(rgb);
            } else {
                out.push_str(word);
            }
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// pyro: `value` as a canvas `filter` string: the filter to draw with and whether it taints, or
/// `None` when HTML ignores it: a value that does not parse as a <filter-value-list> or `none`
/// (CSS-wide keywords are not values here, WPT 2d.filter.value).
fn css_filter(c: &ContextData, value: &str) -> Option<(Option<pyro_canvas::CanvasFilter>, bool)> {
    let keyword = value.trim();
    if ["inherit", "initial", "unset", "revert", "revert-layer"].iter().any(|k| keyword.eq_ignore_ascii_case(k))
        || !pyro_dom::stylo::supports_declaration("filter", value)
    {
        return None;
    }
    let lh_px = c.state.borrow().font.size * 1.2;
    let rlh_px = root_line_height(&c.page);
    if matches!(c.target, Target::PaintWorklet { .. }) {
        let resolved = resolve_paint_worklet_filter_lengths(value);
        return Some(canvas_filter(&c.page, &resolved, lh_px, rlh_px));
    }
    Some(canvas_filter(&c.page, value, lh_px, rlh_px))
}

/// pyro: resolves CSS length units in a PaintRenderingContext2D `filter` string to `px`
/// (PaintWorklet has no viewport, so viewport units resolve to `0px`; font-relative units use the
/// initial `medium` 16px font size).
fn resolve_paint_worklet_filter_lengths(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        // Don't rewrite inside `url(...)`.
        if bytes[i..].len() >= 4 && input[i..i + 4].eq_ignore_ascii_case("url(") {
            if let Some(close) = input[i..].find(')') {
                out.push_str(&input[i..i + close + 1]);
                i += close + 1;
                continue;
            }
        }
        // Match a number followed immediately by a length unit.
        let is_num_start = bytes[i].is_ascii_digit()
            || ((bytes[i] == b'.' || bytes[i] == b'-' || bytes[i] == b'+')
                && i + 1 < bytes.len()
                && (bytes[i + 1].is_ascii_digit() || (bytes[i + 1] == b'.' && i + 2 < bytes.len() && bytes[i + 2].is_ascii_digit())));
        let prev_is_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'-' || bytes[i - 1] == b'_' || bytes[i - 1] == b'#');
        if is_num_start && !prev_is_ident {
            let num_start = i;
            if bytes[i] == b'-' || bytes[i] == b'+' {
                i += 1;
            }
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'.' {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let num_end = i;
            let unit_start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let unit = &input[unit_start..i];
            if !unit.is_empty() {
                if let Ok(n) = input[num_start..num_end].parse::<f64>() {
                    let px = match unit.to_ascii_lowercase().as_str() {
                        "vh" | "vw" | "vmin" | "vmax" | "vi" | "vb" | "svh" | "svw" | "lvh" | "lvw" | "dvh" | "dvw" => Some(0.0),
                        "em" | "rem" => Some(n * 16.0),
                        "ex" | "ch" => Some(n * 8.0),
                        "in" => Some(n * 96.0),
                        "cm" => Some(n * 96.0 / 2.54),
                        "mm" => Some(n * 96.0 / 25.4),
                        "pt" => Some(n * 96.0 / 72.0),
                        "pc" => Some(n * 16.0),
                        "q" => Some(n * 96.0 / 101.6),
                        _ => None,
                    };
                    if let Some(px) = px {
                        use std::fmt::Write as _;
                        let _ = write!(out, "{px}px");
                        continue;
                    }
                }
            }
            out.push_str(&input[num_start..i]);
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// pyro: the filter of a `CanvasFilter` object: `markup` is the `<filter>` canvas2d.js made of
/// its primitives, which the renderer puts in the SVG that filters a draw's output.
fn object_filter(page: &PageDom, markup: &str) -> Option<pyro_canvas::CanvasFilter> {
    let dom = page.dom.borrow();
    let data = dom.document_data(page.document()).ok()?;
    Some(pyro_canvas::CanvasFilter {
        page: data.raster_budget.clone(),
        value: "url(#pyro-canvas-filter)".to_string(),
        defs: markup.to_string(),
        transform: Affine::IDENTITY,
    })
}

fn refresh_url_filter(c: &ContextData) {
    let filter = {
        let state = c.state.borrow();
        if state.filter_object.is_some() || !state.filter.contains("url(") {
            return;
        }
        state.filter.clone()
    };
    if let Some((spec, taints)) = css_filter(c, &filter) {
        let mut state = c.state.borrow_mut();
        state.filter_spec = spec;
        state.filter_taints = taints;
    }
}

/// Inlines computed `flood-color`, `flood-opacity`, and `lighting-color` onto
/// SVG filter primitives in `markup` so `usvg` sees document stylesheet rules.
fn inline_svg_filter_styles(
    dom: &pyro_dom::Dom,
    layout: &pyro_dom::layout::Layout,
    filter_el: NodeId,
    markup: &str,
) -> String {
    let mut styles: Vec<(&'static str, String)> = Vec::new();
    let mut stack = vec![filter_el];
    let mut steps = 0usize;
    while let Some(id) = stack.pop() {
        steps += 1;
        if steps > 4096 {
            break;
        }
        if let Ok(el) = dom.element(id) {
            let local: &str = &el.name.local;
            let tag = if local.eq_ignore_ascii_case("feFlood") {
                Some(("feflood", true, false))
            } else if local.eq_ignore_ascii_case("feDropShadow") {
                Some(("fedropshadow", true, false))
            } else if local.eq_ignore_ascii_case("feDiffuseLighting") {
                Some(("fediffuselighting", false, true))
            } else if local.eq_ignore_ascii_case("feSpecularLighting") {
                Some(("fespecularlighting", false, true))
            } else {
                None
            };
            if let Some((name, has_flood, has_light)) = tag {
                let mut css = String::new();
                if has_flood {
                    let fc = layout.computed_style_value(dom, id, "flood-color");
                    if !fc.is_empty() {
                        css.push_str("flood-color:");
                        css.push_str(&fc);
                        css.push(';');
                    }
                    let fo = layout.computed_style_value(dom, id, "flood-opacity");
                    if !fo.is_empty() {
                        css.push_str("flood-opacity:");
                        css.push_str(&fo);
                        css.push(';');
                    }
                }
                if has_light {
                    let lc = layout.computed_style_value(dom, id, "lighting-color");
                    if !lc.is_empty() {
                        css.push_str("lighting-color:");
                        css.push_str(&lc);
                        css.push(';');
                    }
                }
                styles.push((name, css));
            }
        }
        if let Ok(children) = dom.children(id) {
            let kids: Vec<NodeId> = children.collect();
            for child in kids.into_iter().rev() {
                stack.push(child);
            }
        }
    }
    if styles.iter().all(|(_, css)| css.is_empty()) {
        return markup.to_owned();
    }
    let lower = markup.to_ascii_lowercase();
    let mut out = String::with_capacity(markup.len() + 128);
    let mut pos = 0usize;
    for (name, css) in styles {
        let needle = format!("<{name}");
        let mut search_from = pos;
        let Some(found) = (loop {
            let Some(rel) = lower[search_from..].find(&needle) else {
                break None;
            };
            let idx = search_from + rel;
            let next = lower.as_bytes().get(idx + needle.len()).copied();
            if next.is_some_and(|b| b.is_ascii_whitespace() || b == b'>' || b == b'/') {
                break Some(idx);
            }
            search_from = idx + needle.len();
        }) else {
            break;
        };
        let Some(gt_rel) = markup[found..].find('>') else {
            break;
        };
        let tag_end = found + gt_rel;
        if css.is_empty() {
            out.push_str(&markup[pos..=tag_end]);
            pos = tag_end + 1;
            continue;
        }
        let insert_at = if markup[..tag_end].ends_with('/') {
            tag_end - 1
        } else {
            tag_end
        };
        out.push_str(&markup[pos..insert_at]);
        out.push_str(" style=\"");
        out.push_str(&css.replace('"', "&quot;"));
        out.push('"');
        out.push_str(&markup[insert_at..=tag_end]);
        pos = tag_end + 1;
    }
    out.push_str(&markup[pos..]);
    out
}

/// Whether the filter `el` (serialized as `markup`) has a flood or lighting
/// color taken from `currentcolor` while inside a link, whose `color` the
/// `:visited` state may set.
fn visited_dependent_filter(dom: &pyro_dom::Dom, el: NodeId, markup: &str) -> bool {
    let lower = markup.to_ascii_lowercase();
    let colored = ["<feflood", "<fedropshadow", "<fediffuselighting", "<fespecularlighting"]
        .iter()
        .any(|primitive| lower.contains(primitive));
    if !colored || !lower.contains("currentcolor") {
        return false;
    }
    let mut node = dom.parent(el).ok().flatten();
    let mut steps = 0;
    while let Some(id) = node {
        steps += 1;
        if steps > 4096 {
            break;
        }
        let link = dom.element(id).is_ok_and(|e| &*e.name.local == "a")
            && (dom.get_attribute(id, "href").ok().flatten().is_some()
                || dom.get_attribute_ns(id, Some("http://www.w3.org/1999/xlink"), "href").ok().flatten().is_some());
        if link {
            return true;
        }
        node = dom.parent(id).ok().flatten();
    }
    false
}

/// A canvas element's content-attribute bitmap size (`width`/`height` attributes).
fn canvas_attr_size(page: &PageDom, canvas: NodeId) -> (u32, u32) {
    let dom = page.dom.borrow();
    let attr = |name: &str, default: u32| {
        crate::html::canvas_dimension(dom.get_attribute(canvas, name).ok().flatten().as_deref(), default)
    };
    (attr("width", 300), attr("height", 150))
}

/// A canvas element's bitmap size: its placeholder's size if transferred to an
/// OffscreenCanvas, else its `width`/`height` attributes.
fn canvas_size(page: &PageDom, canvas: NodeId) -> (u32, u32) {
    if let Some(frame) = placeholder_frame(page, canvas) {
        return (frame.width, frame.height);
    }
    canvas_attr_size(page, canvas)
}

#[derive(Clone, Copy)]
struct CanvasSettings {
    space: Space,
    float16: bool,
    opaque: bool,
    tone_extended: bool,
    desynchronized: bool,
    will_read_frequently: bool,
}

fn new_context<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    target: Target,
    w: u32,
    h: u32,
    settings: CanvasSettings,
    inherited_lang: String,
    inherited_rtl: bool,
) -> JsResult<Object<'s>> {
    let mut surface = Surface::new(w, h);
    // `alpha: false`: an opaque bitmap, black until drawn on.
    if settings.opaque {
        surface.set_opaque();
    }
    let data = ContextData {
        page: page.clone(),
        target,
        inherited_lang,
        inherited_rtl,
        placeholder_canvas: Cell::new(None),
        placeholder_owner: Cell::new(None),
        placeholder: RefCell::new(None),
        state: RefCell::new(State::new()),
        stack: RefCell::new(Vec::new()),
        layers: RefCell::new(Vec::new()),
        path: RefCell::new(Path::default()),
        surface: Rc::new(RefCell::new(surface)),
        clean: Rc::new(Cell::new(true)),
        space: settings.space,
        float16: settings.float16,
        float_pixels: RefCell::new(None),
        tone_extended: settings.tone_extended,
        desynchronized: settings.desynchronized,
        will_read_frequently: settings.will_read_frequently,
        synced_dom_version: Cell::new(u64::MAX),
        scratch_path: RefCell::new(Path::default()),
        path2d_cache: RefCell::new(None),
    };
    match target {
        Target::Element(canvas) => {
            page.register_canvas(canvas, Rc::downgrade(&data.surface), data.pixel_space(Space::Srgb), data.clean.clone());
            page.canvas_clean_flags.borrow_mut().insert(canvas, data.clean.clone());
            s.wrap::<CanvasRenderingContext2D>(data, None)
        }
        Target::Offscreen => s.wrap::<OffscreenCanvasRenderingContext2D>(data, None),
        Target::PaintWorklet { .. } => s.wrap::<PaintRenderingContext2D>(data, None),
    }
}

/// pyro: creates a `PaintRenderingContext2D` for CSS Painting API (`paint()`), returning the
/// wrapped JS context and its backing `Surface` (so the caller can read the RGBA pixels after
/// `paint()` returns).
pub(crate) fn new_paint_context<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    w: u32,
    h: u32,
    dpr: f64,
    opaque: bool,
) -> JsResult<(Object<'s>, Rc<RefCell<Surface>>)> {
    let mut surface = Surface::new(w, h);
    if opaque {
        surface.set_opaque();
    }
    let surface_rc = Rc::new(RefCell::new(surface));
    let mut state = State::new();
    let target = Target::PaintWorklet { dpr };
    if dpr != 1.0 && dpr.is_finite() && dpr > 0.0 {
        state.transform = Affine::scale(dpr);
    }
    let data = ContextData {
        page: page.clone(),
        target,
        inherited_lang: String::new(),
        inherited_rtl: false,
        placeholder_canvas: Cell::new(None),
        placeholder_owner: Cell::new(None),
        placeholder: RefCell::new(None),
        state: RefCell::new(state),
        stack: RefCell::new(Vec::new()),
        layers: RefCell::new(Vec::new()),
        path: RefCell::new(Path::default()),
        surface: surface_rc.clone(),
        clean: Rc::new(Cell::new(true)),
        space: Space::Srgb,
        float16: false,
        float_pixels: RefCell::new(None),
        tone_extended: false,
        desynchronized: false,
        will_read_frequently: false,
        synced_dom_version: Cell::new(u64::MAX),
        scratch_path: RefCell::new(Path::default()),
        path2d_cache: RefCell::new(None),
    };
    let obj = s.wrap::<PaintRenderingContext2D>(data, None)?;
    Ok((obj, surface_rc))
}

/// `HTMLCanvasElement.getContext(type)`: one 2D context per canvas; other
/// context types are unsupported (null).
pub fn get_context<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    canvas: NodeId,
    kind: &str,
    settings: Value<'s>,
) -> JsResult<Value<'s>> {
    if placeholder_frame(page, canvas).is_some() {
        return Err(JsError::dom(
            "InvalidStateError",
            "Failed to execute 'getContext' on 'HTMLCanvasElement': Cannot get context from a canvas that has transferred its control to offscreen.",
        ));
    }
    // One context per canvas: a type other than the first one asked for is null.
    if kind == "bitmaprenderer" {
        let element = node_value(s, page, Some(canvas))?;
        let element = element.as_object().ok_or(JsError::ContextDestroyed)?;
        if s.get_hidden(element, CONTEXT_2D)?.is_some() || s.get_hidden(element, CONTEXT_WEBGL)?.is_some() {
            return Ok(s.null());
        }
        if let Some(existing) = s.get_hidden(element, BITMAP_RENDERER)? {
            return Ok(existing);
        }
        let context = MODULE.helper(s, page, "bitmapRenderer", &[element.value()])?;
        let (w, h) = canvas_size(page, canvas);
        let surface = Rc::new(RefCell::new(Surface::new(w, h)));
        let clean = Rc::new(Cell::new(true));
        page.register_canvas(canvas, Rc::downgrade(&surface), Space::Srgb, clean);
        let updater = s.function("", move |s, _this, a| {
            if a.get(0).is_null() || a.get(0).is_undefined() {
                let mut surf = surface.borrow_mut();
                let (w, h) = (surf.width(), surf.height());
                surf.resize(w, h);
                return Ok(s.undefined());
            }
            if let Some(handle) = handle_of(a.get(0))? {
                let handle = handle_in(handle, Space::Srgb);
                let mut surf = surface.borrow_mut();
                surf.resize(handle.width, handle.height);
                if let Some(image) = &handle.pixmap {
                    let src = Rect::new(0.0, 0.0, f64::from(image.width()), f64::from(image.height()));
                    let dst = Rect::new(0.0, 0.0, f64::from(handle.width), f64::from(handle.height));
                    surf.draw_image(image, src, dst, &State::new().draw_state());
                }
            }
            Ok(s.undefined())
        })?;
        page.canvas_used.set(true);
        s.set_hidden(element, BITMAP_RENDERER, context)?;
        s.set_hidden(element, BITMAP_RENDERER_SURFACE, updater.value())?;
        crate::target::pin_wrapper_with_properties(s, element);
        return Ok(context);
    }
    if kind == "webgl" || kind == "experimental-webgl" || kind == "webgl2" {
        let is_v2 = kind == "webgl2";
        let norm = if is_v2 { "webgl2" } else { "webgl" };
        let element = node_value(s, page, Some(canvas))?;
        let element = element.as_object().ok_or(JsError::ContextDestroyed)?;
        if s.get_hidden(element, CONTEXT_2D)?.is_some() || s.get_hidden(element, BITMAP_RENDERER)?.is_some() {
            return Ok(s.null());
        }
        if let Some(existing) = s.get_hidden(element, CONTEXT_WEBGL)? {
            let prev_kind = s.get_hidden(element, CONTEXT_WEBGL_KIND)?.and_then(|v| v.to_string().ok());
            if prev_kind.as_deref() == Some(norm) {
                return Ok(existing);
            }
            return Ok(s.null());
        }
        let ctx = crate::webxr::webgl_context(s, page, element.value(), is_v2, settings)?;
        s.set_hidden(element, CONTEXT_WEBGL, ctx)?;
        s.set_hidden(element, CONTEXT_WEBGL_KIND, s.string(norm))?;
        crate::target::pin_wrapper_with_properties(s, element);
        return Ok(ctx);
    }
    if kind != "2d" {
        return Ok(s.null());
    }
    // CanvasRenderingContext2DSettings, converted member by member in
    // dictionary order on every call (canvas2d.js `contextSettings`); a cached
    // context ignores the result.
    let settings = context_settings(&MODULE.helper(s, page, "contextSettings", &[settings])?.to_string()?);
    let element = node_value(s, page, Some(canvas))?;
    let element = element.as_object().ok_or(JsError::ContextDestroyed)?;
    if let Some(existing) = s.get_hidden(element, CONTEXT_2D)? {
        return Ok(existing);
    }
    if s.get_hidden(element, BITMAP_RENDERER)?.is_some() || s.get_hidden(element, CONTEXT_WEBGL)?.is_some() {
        return Ok(s.null());
    }
    let (w, h) = canvas_size(page, canvas);
    let context = new_context(s, page, Target::Element(canvas), w, h, settings, String::new(), false)?;
    page.canvas_used.set(true);
    s.set_hidden(element, CONTEXT_2D, context.value())?;
    // The context lives on the element's wrapper, and the bitmap with it (the
    // page holds the surface weakly: `register_canvas`). A canvas made and
    // drawn on by script that keeps no reference to it (`createElement`,
    // `getContext`, `appendChild`, and the variable goes) would otherwise lose
    // its wrapper to the next collection, and with it its pixels: it paints
    // nothing, and `getContext` answers a new, blank context. So the wrapper
    // is kept as one script added a property to is: while the canvas is
    // connected, from whenever it connects.
    crate::target::pin_wrapper_with_properties(s, element);
    Ok(context.value())
}

/// The parsed `CanvasRenderingContext2DSettings` from canvas2d.js `contextSettings`
/// ("display-p3", "srgb float16", "srgb opaque tone-extended", ...).
fn context_settings(settings: &str) -> CanvasSettings {
    let mut words = settings.split(' ');
    let space = words.next().and_then(Space::parse).unwrap_or_default();
    let (mut float16, mut opaque, mut tone_extended, mut desynchronized, mut will_read_frequently) =
        (false, false, false, false, false);
    for word in words {
        float16 |= word == "float16";
        opaque |= word == "opaque";
        tone_extended |= word == "tone-extended";
        desynchronized |= word == "desync";
        will_read_frequently |= word == "will-read";
    }
    CanvasSettings { space, float16, opaque, tone_extended, desynchronized, will_read_frequently }
}

/// The `colorSpace` member of a settings dictionary (`default` when absent);
/// an unknown value is a TypeError (Web IDL enumeration).
fn space_member(settings: Value<'_>, default: Space) -> JsResult<Space> {
    let Some(settings) = settings.as_object() else { return Ok(default) };
    let value = settings.get_atom("colorSpace")?;
    if value.is_undefined() {
        return Ok(default);
    }
    let name = dom_string(value)?;
    Space::parse(&name).ok_or_else(|| {
        JsError::Type(
            format!("The provided value '{name}' is not a valid enum value of type PredefinedColorSpace.").into(),
        )
    })
}

/// `bitmap`'s values converted from `from` to `to` (the same bitmap when the
/// spaces are equal; `None` when there is no room for the copy).
fn convert_bitmap(bitmap: Bitmap, from: Space, to: Space) -> Option<Bitmap> {
    if from == to {
        return Some(bitmap);
    }
    let (w, h) = (u32::from(bitmap.width()), u32::from(bitmap.height()));
    let mut bytes = bitmap.data_as_u8_slice().to_vec();
    pyro_canvas::unpremultiply(&mut bytes);
    pyro_dom::canvas_color::convert_pixels(&mut bytes, from, to);
    pyro_canvas::pixmap_from_straight(bytes, w, h).and_then(Bitmap::new)
}

/// `handle` with its pixels in `space`.
fn handle_in(mut handle: ImageHandle, space: Space) -> ImageHandle {
    if space == Space::DisplayP3 {
        if let Some(p3) = handle.display_p3.take() {
            handle.pixmap = Some(p3);
            handle.space = Space::DisplayP3;
            return handle;
        }
    }
    if handle.space != space {
        if let Some(ref fp) = handle.float_pixels {
            let mut converted = (**fp).clone();
            pyro_dom::canvas_color::convert_float_pixels(&mut converted, handle.space, space);
            handle.float_pixels = Some(Arc::new(converted));
        }
        handle.pixmap = handle.pixmap.and_then(|p| convert_bitmap(p, handle.space, space));
        handle.space = space;
    }
    handle
}

/// The 2D context of a canvas element, if it has one.
fn element_context<'s>(s: &Scope<'s>, page: &Rc<PageDom>, canvas: NodeId) -> JsResult<Option<Value<'s>>> {
    let element = node_value(s, page, Some(canvas))?;
    let Some(element) = element.as_object() else { return Ok(None) };
    Ok(s.get_hidden(element, CONTEXT_2D)?.filter(|c| s.unwrap::<CanvasRenderingContext2D>(*c).is_some()))
}

/// HTML: setting a canvas's `width` or `height` clears its bitmap and resets
/// its context to the default state.
pub(crate) fn canvas_resized(s: &Scope<'_>, page: &Rc<PageDom>, canvas: NodeId) -> JsResult<()> {
    if let Some(c) = element_context(s, page, canvas)?.and_then(|v| s.unwrap::<CanvasRenderingContext2D>(v)) {
        c.reset();
        let (w, h) = canvas_size(page, canvas);
        c.surface.borrow_mut().resize(w, h);
        c.notify_drawn();
    }
    Ok(())
}

/// The canvas's pixels in `type` (PNG unless JPEG or WebP is asked for), or
/// `None` for a canvas without pixels (zero-sized or too large).
fn encode_canvas(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    canvas: NodeId,
    mime: &str,
    quality: Option<f64>,
) -> JsResult<Option<(Vec<u8>, &'static str)>> {
    let (encoding, mime) = pyro_canvas::codec::encoding_for(mime, quality);
    let bytes = match element_context(s, page, canvas)?.and_then(|v| s.unwrap::<CanvasRenderingContext2D>(v)) {
        Some(c) => {
            c.no_open_layer("Encoding the canvas")?;
            if !c.clean.get() {
                return Err(security_error());
            }
            c.sync_size();
            encode_context_data(&c, encoding)
        }
        None => {
            let element = node_value(s, page, Some(canvas))?;
            let renderer = match element.as_object() {
                Some(o) => renderer_output(s, page, o)?,
                None => None,
            };
            match renderer {
                // A bitmaprenderer canvas encodes its bitmap (transparent black without one).
                Some(bitmap) => encode_handle(bitmap, canvas_size(page, canvas), encoding)?,
                None => match placeholder_frame(page, canvas) {
                    Some(frame) => frame.surface().encode(encoding),
                    None => {
                        let (w, h) = canvas_size(page, canvas);
                        Surface::new(w, h).encode(encoding)
                    }
                },
            }
        }
    };
    Ok(bytes.map(|b| (b, mime)))
}

/// Encodes a 2D canvas context's pixels, preserving 16-bit PNG precision and linear->sRGB gamma
/// for JPEG when `float16` is active.
fn encode_context_data(c: &ContextData, encoding: pyro_canvas::Encoding) -> Option<Vec<u8>> {
    let cicp = match c.space {
        Space::Srgb => None,
        Space::SrgbLinear => Some([1, 8, 0, 1]),
        Space::DisplayP3 => Some([12, 13, 0, 1]),
        Space::DisplayP3Linear => Some([12, 8, 0, 1]),
    };
    if c.float16 {
        if let Some(ref fp) = *c.float_pixels.borrow() {
            let surface = c.surface.borrow();
            let (w, h) = (surface.width(), surface.height());
            drop(surface);
            if fp.len() == (w as usize) * (h as usize) * 4 {
                match encoding {
                    pyro_canvas::Encoding::Png => {
                        if c.tone_extended
                            && fp.chunks_exact(4).any(|p| p[0] > 1.0 || p[1] > 1.0 || p[2] > 1.0)
                        {
                            let pq_cicp = match c.space {
                                Space::Srgb | Space::SrgbLinear => [1, 16, 0, 1],
                                Space::DisplayP3 | Space::DisplayP3Linear => [12, 16, 0, 1],
                            };
                            let encode_pq = |v: f32| -> u16 {
                                let lin = match c.space {
                                    Space::Srgb | Space::DisplayP3 => pyro_dom::canvas_color::to_linear(v),
                                    Space::SrgbLinear | Space::DisplayP3Linear => v,
                                };
                                let l = (f64::from(lin.max(0.0)) * 203.0 / 10000.0).clamp(0.0, 1.0);
                                if l == 0.0 {
                                    return 0;
                                }
                                const M1: f64 = 2610.0 / 16384.0;
                                const M2: f64 = 2523.0 / 4096.0 * 128.0;
                                const C1: f64 = 3424.0 / 4096.0;
                                const C2: f64 = 2413.0 / 4096.0 * 32.0;
                                const C3: f64 = 2392.0 / 4096.0 * 32.0;
                                let lm1 = l.powf(M1);
                                let pq = ((C1 + C2 * lm1) / (1.0 + C3 * lm1)).powf(M2);
                                (pq * 65535.0).round() as u16
                            };
                            let rgba16: Vec<u16> = fp
                                .chunks_exact(4)
                                .flat_map(|p| {
                                    [
                                        encode_pq(p[0]),
                                        encode_pq(p[1]),
                                        encode_pq(p[2]),
                                        (p[3].clamp(0.0, 1.0) * 65535.0).round() as u16,
                                    ]
                                })
                                .collect();
                            return pyro_canvas::codec::encode_rgba16_png_with_cicp(&rgba16, w, h, Some(pq_cicp));
                        }
                        let rgba16: Vec<u16> = fp
                            .iter()
                            .map(|&v| (v.clamp(0.0, 1.0) * 65535.0).round() as u16)
                            .collect();
                        return pyro_canvas::codec::encode_rgba16_png_with_cicp(&rgba16, w, h, cicp);
                    }
                    pyro_canvas::Encoding::Jpeg(_)
                        if matches!(c.space, Space::SrgbLinear | Space::DisplayP3Linear) =>
                    {
                        let rgba8: Vec<u8> = fp
                            .chunks_exact(4)
                            .flat_map(|p| {
                                [
                                    (pyro_dom::canvas_color::from_linear(p[0].clamp(0.0, 1.0)) * 255.0).round() as u8,
                                    (pyro_dom::canvas_color::from_linear(p[1].clamp(0.0, 1.0)) * 255.0).round() as u8,
                                    (pyro_dom::canvas_color::from_linear(p[2].clamp(0.0, 1.0)) * 255.0).round() as u8,
                                    (p[3].clamp(0.0, 1.0) * 255.0).round() as u8,
                                ]
                            })
                            .collect();
                        return pyro_canvas::codec::encode_with_cicp(&rgba8, w, h, encoding, None);
                    }
                    _ => {}
                }
            }
        }
    }
    c.surface.borrow_mut().encode_with_cicp(encoding, cicp)
}

fn quality_arg(v: Value<'_>) -> JsResult<Option<f64>> {
    Ok(if v.is_number() { Some(v.to_number()?) } else { None })
}

/// `HTMLCanvasElement.toDataURL(type, quality)`: `data:,` for a canvas
/// without pixels.
pub(crate) fn to_data_url<'s>(s: &Scope<'s>, page: &Rc<PageDom>, canvas: NodeId, a: Args<'s>) -> JsResult<Value<'s>> {
    let mime = if a.get(0).is_undefined() { String::new() } else { dom_string(a.get(0))? };
    let quality = quality_arg(a.get(1))?;
    Ok(match encode_canvas(s, page, canvas, &mime, quality)? {
        Some((bytes, mime)) => {
            use base64::Engine as _;
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            s.string(&format!("data:{mime};base64,{encoded}"))
        }
        None => s.string("data:,"),
    })
}

/// `HTMLCanvasElement.toBlob(callback, type, quality)`: the canvas is
/// encoded now; the callback gets the Blob (null for a canvas without
/// pixels) in a task.
pub(crate) fn to_blob<'s>(s: &Scope<'s>, page: &Rc<PageDom>, canvas: NodeId, a: Args<'s>) -> JsResult<Value<'s>> {
    a.require(1, "HTMLCanvasElement.toBlob")?;
    let callback = a.get(0);
    if !callback.is_function() {
        return Err(JsError::Type(
            "Failed to execute 'toBlob' on 'HTMLCanvasElement': parameter 1 is not of type 'Function'.".into(),
        ));
    }
    let mime = if a.get(1).is_undefined() { String::new() } else { dom_string(a.get(1))? };
    let encoded = encode_canvas(s, page, canvas, &mime, quality_arg(a.get(2))?)?;
    let callback = Persistent::new(s, callback);
    let realm = s.realm().downgrade();
    page.post_task(Box::new(move || {
        let Some(realm) = realm.upgrade() else { return };
        let Ok(s) = realm.scope() else { return };
        let blob = match encoded {
            Some((bytes, mime)) => match crate::file::make_blob(&s, bytes.into(), mime.into(), None) {
                Ok(b) => b,
                Err(e) => return crate::lifecycle::report_diagnostic(&s, &e),
            },
            None => s.null(),
        };
        if let Some(f) = callback.get(&s).as_object() {
            if let Err(e) = f.call(None, &[blob]) {
                // Web IDL: a callback's exception is reported in the callback's own realm.
                let callback_realm = s.object_realm(f).filter(|r| !r.is_disposed());
                match callback_realm.as_ref().and_then(|r| r.scope().ok()) {
                    Some(cs) => cs.report_exception(&e),
                    None => s.report_exception(&e),
                }
            }
        }
    }));
    Ok(s.undefined())
}

// ---- Image handles ---------------------------------------------------------

#[derive(Clone)]
enum SvgBytes {
    Lease(Arc<pyro_raster::SourceLease>),
    Bytes(Arc<[u8]>),
}

impl SvgBytes {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Lease(l) => l.bytes(),
            Self::Bytes(b) => b,
        }
    }
}

/// Pixels an `ImageBitmap` or `CanvasPattern` holds.
#[derive(Clone)]
struct ImageHandle {
    /// `None`: transparent black.
    pixmap: Option<Bitmap>,
    width: u32,
    height: u32,
    clean: bool,
    /// The color space of `pixmap`'s values (a canvas's, an ImageData's;
    /// decoded images are sRGB unless decoded directly to Display P3).
    space: Space,
    /// Optional Display P3 pixels decoded directly from a non-sRGB, non-Display-P3 RGB ICC profile
    /// (e.g., Adobe RGB), used when drawn onto a Display P3 canvas without sRGB intermediate loss.
    display_p3: Option<Bitmap>,
    /// Unoriented pixels when created from an EXIF-oriented `<img>` via `createImageBitmap`,
    /// used when drawn onto a `<canvas style="image-orientation: none">`.
    unoriented: Option<Bitmap>,
    /// Optional unclamped straight-RGBA `f32` pixels (for float16 `ImageData` / `ImageBitmap`).
    float_pixels: Option<Arc<Vec<f32>>>,
    /// Original SVG bytes when created from an SVG `<img>`, `<image>`, or `Blob`, allowing
    /// `createImageBitmap` resize options to rasterize directly at target resolution.
    svg_bytes: Option<SvgBytes>,
}

thread_local! {
    static HANDED: RefCell<Option<ImageHandle>> = const { RefCell::new(None) };
}

/// A JS value holding `handle`: a native function whose call hands it over
/// ([`handle_of`]), so the pixels live exactly as long as the JS object
/// that keeps it (canvas2d.js keeps it private).
fn handle_object<'s>(s: &Scope<'s>, handle: ImageHandle) -> JsResult<Object<'s>> {
    s.function("", move |s, _this, _a| {
        HANDED.with(|h| *h.borrow_mut() = Some(handle.clone()));
        Ok(s.undefined())
    })
}

fn handle_of(v: Value<'_>) -> JsResult<Option<ImageHandle>> {
    let Some(f) = v.as_object().filter(|_| v.is_function()) else { return Ok(None) };
    HANDED.with(|h| h.borrow_mut().take());
    f.call(None, &[])?;
    Ok(HANDED.with(|h| h.borrow_mut().take()))
}

/// `[handle, width, height]` for canvas2d.js's `ImageBitmap`.
fn bitmap_triple<'s>(s: &Scope<'s>, handle: ImageHandle) -> JsResult<Value<'s>> {
    let (w, h) = (handle.width, handle.height);
    let object = handle_object(s, handle)?;
    Ok(s.array(&[object.value(), s.number(f64::from(w)), s.number(f64::from(h))])?.value())
}

fn is_frame_canvas_source(s: &Scope<'_>, value: Value<'_>) -> JsResult<bool> {
    if let Some(node) = s.unwrap::<crate::node::Node>(value) {
        let dom = node.page().dom.borrow();
        // Image sources whose pixels `image_source` reads: a canvas, an <img>, a <video> (its current frame)
        // and an SVG <image>.
        return Ok(dom.element(node.id).is_ok_and(|e| {
            (e.is_html() && matches!(&*e.name.local, "canvas" | "img" | "video")) || (!e.is_html() && &*e.name.local == "image")
        }));
    }
    let Some(realm) = value.as_object().and_then(|o| s.object_realm(o)) else { return Ok(false) };
    let home = realm.scope()?;
    let page = crate::target::page_of(&home)?;
    let Some(module) = MODULE.existing(&home, &page)? else { return Ok(false) };
    let brand = module.get_atom("frameCanvasSource")?.as_object().ok_or(JsError::ContextDestroyed)?;
    Ok(brand.call(None, &[home.rehome(value)])?.to_bool())
}

fn frame_canvas_snapshot<'s>(s: &Scope<'s>, value: Value<'s>) -> JsResult<Value<'s>> {
    let invalid = || JsError::dom("InvalidStateError", "The canvas image source has no usable bitmap.");
    let exhausted = || JsError::dom("QuotaExceededError", "The VideoFrame exceeds the raster budget.");
    if !is_frame_canvas_source(s, value)? {
        return Err(JsError::Type("Expected a canvas image source.".into()));
    }
    let realm = value.as_object().and_then(|o| s.object_realm(o)).ok_or_else(invalid)?;
    let home = realm.scope()?;
    let source_page = crate::target::page_of(&home)?;
    let source = image_source(&home, &source_page, home.rehome(value), "VideoFrame", false, None, true, Space::Srgb, false)?.ok_or_else(invalid)?;
    // The frame's pixels are sRGB (its colorSpace says so).
    let source = handle_in(source, Space::Srgb);
    if !source.clean {
        return Err(JsError::dom("SecurityError", "The canvas image source is not origin-clean."));
    }
    if !pyro_canvas::valid_size(source.width, source.height) {
        return Err(invalid());
    }
    let len = source.width as usize * source.height as usize * 4;
    let budget = crate::target::page_of(s)?.raster_budget().ok_or_else(invalid)?;
    let held = budget.reserve(len).map_err(|_| exhausted())?;
    let scratch = budget.reserve(len).map_err(|_| exhausted())?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(|_| exhausted())?;
    if let Some(bitmap) = source.pixmap {
        if u32::from(bitmap.width()) != source.width || u32::from(bitmap.height()) != source.height {
            return Err(invalid());
        }
        bytes.extend_from_slice(bitmap.data_as_u8_slice());
        pyro_canvas::unpremultiply(&mut bytes);
    } else {
        bytes.resize(len, 0);
    }
    let result = s.object();
    result.set_prototype(s.null());
    result.set_atom("data", crate::encoding::uint8_array(s, &bytes)?)?;
    drop(bytes);
    drop(scratch);
    result.set_atom("width", s.number(f64::from(source.width)))?;
    result.set_atom("height", s.number(f64::from(source.height)))?;
    result.set_atom("opaque", s.boolean(false))?;
    result.set_atom("colorSpace", s.string("srgb"))?;
    let lease = crate::image_decoder::image_lease(s, Rc::new(held))?;
    if let Err(error) = result.set_atom("lease", lease.value()) {
        lease.call(None, &[s.boolean(false)])?;
        return Err(error);
    }
    Ok(result.value())
}

/// Validates an `ImageBitmapSource` argument for Shape Detection (`FaceDetector`/`BarcodeDetector`/`TextDetector`).
pub(crate) fn check_shape_detection_source(s: &Scope<'_>, page: &Rc<PageDom>, value: Value<'_>) -> JsResult<()> {
    let not_source = || {
        JsError::Type("Failed to execute 'detect': parameter 1 is not of type 'ImageBitmapSource'.".into())
    };
    if !value.is_object() {
        return Err(not_source());
    }
    if s.unwrap::<crate::file::Blob>(value).is_some() {
        return Err(JsError::dom("NotSupportedError", "Blob image sources are not supported."));
    }
    if let Some(n) = s.unwrap::<crate::node::Node>(value) {
        let source_page = n.page().clone();
        let (is_html, local) = {
            let dom = source_page.dom.borrow();
            let e = dom.element(n.id).map_err(|_| not_source())?;
            (e.is_html(), e.name.local.to_string())
        };
        if !is_html && local == "image" {
            return Err(JsError::dom("NotSupportedError", "SVGImageElement image sources are not supported."));
        }
        if is_html && local == "img" {
            if !source_page.image_complete(n.id) {
                return Err(JsError::dom("InvalidStateError", "The HTMLImageElement provided is not complete."));
            }
            let has_source = {
                let dom = source_page.dom.borrow();
                let in_picture = dom
                    .parent(n.id)
                    .ok()
                    .flatten()
                    .and_then(|p| dom.element(p).ok())
                    .is_some_and(|e| e.is_html() && &*e.name.local == "picture");
                in_picture
                    || ["src", "srcset"].iter().any(|name| {
                        dom.get_attribute(n.id, name).ok().flatten().is_some_and(|v| !v.trim().is_empty())
                    })
            };
            if !has_source {
                return Err(JsError::dom("InvalidStateError", "The HTMLImageElement provided has no source."));
            }
            return match source_page.dom.borrow().natural_size(n.id) {
                Some((w, h)) if w <= 0.0 || h <= 0.0 => Ok(()),
                Some(_) => {
                    source_page.adopt_available_image_bytes(n.id);
                    if let Some((_, clean)) = source_page.image_pixmap_raw(n.id, false) {
                        if !clean {
                            return Err(JsError::dom("SecurityError", "The HTMLImageElement provided is not origin-clean."));
                        }
                    }
                    Ok(())
                }
                None => Err(JsError::dom("InvalidStateError", "The HTMLImageElement provided is in the 'broken' state.")),
            };
        }
        if is_html && local == "video" {
            let Some((_, clean)) = crate::media::current_frame(&source_page, n.id) else {
                return Err(JsError::dom("InvalidStateError", "The HTMLVideoElement has no current frame."));
            };
            if !clean {
                return Err(JsError::dom("SecurityError", "The HTMLVideoElement provided is not origin-clean."));
            }
            return Ok(());
        }
        if is_html && local == "canvas" {
            let (w, h) = canvas_size(&source_page, n.id);
            if w == 0 || h == 0 {
                return Ok(());
            }
            if let Some(handle) = image_source(s, page, value, "detect", false, None, true, Space::Srgb, false)? {
                if !handle.clean {
                    return Err(JsError::dom("SecurityError", "The canvas image source is not origin-clean."));
                }
            }
            return Ok(());
        }
        return Err(not_source());
    }
    let Some(realm) = value.as_object().and_then(|o| s.object_realm(o)) else {
        return Err(not_source());
    };
    let home = realm.scope()?;
    let source_page = crate::target::page_of(&home)?;
    let source = MODULE.helper(&home, &source_page, "sourceOf", &[home.rehome(value), home.boolean(true)])?;
    if source.is_null() {
        if let Some(module) = VIDEO_FRAMES.existing(&home, &source_page)? {
            if let Some(source_of) = module.get("canvasSource")?.as_object() {
                if !source_of.call(None, &[home.rehome(value), home.boolean(true)])?.is_null() {
                    return Err(JsError::dom("NotSupportedError", "VideoFrame image sources are not supported."));
                }
            }
        }
        return Err(not_source());
    }
    let Some(desc) = source.as_object().filter(|_| source.is_array()) else {
        return Err(not_source());
    };
    match desc.get_index(0)?.to_number()? as u32 {
        0 => {
            let Some(handle) = handle_of(desc.get_index(1)?)? else {
                return Err(JsError::dom("InvalidStateError", "The ImageBitmap is closed."));
            };
            if !handle.clean {
                return Err(JsError::dom("SecurityError", "The ImageBitmap provided is not origin-clean."));
            }
            Ok(())
        }
        1 => {
            let (w, h) = (size_u32(desc.get_index(2)?.to_number()?), size_u32(desc.get_index(3)?.to_number()?));
            if w == 0 || h == 0 {
                return Ok(());
            }
            if let Some(c) = home.unwrap::<OffscreenCanvasRenderingContext2D>(desc.get_index(1)?) {
                if !c.clean.get() {
                    return Err(JsError::dom("SecurityError", "The OffscreenCanvas provided is not origin-clean."));
                }
            }
            Ok(())
        }
        2 => {
            let data = desc.get_index(1)?;
            let empty = data.as_object().is_none_or(|o| o.get_atom("byteLength").ok().and_then(|v| v.to_number().ok()).unwrap_or(0.0) == 0.0);
            if empty {
                return Err(JsError::dom("InvalidStateError", "The ImageData buffer has been detached."));
            }
            Ok(())
        }
        3 => Err(JsError::dom("NotSupportedError", "Blob image sources are not supported.")),
        5 => Err(JsError::dom("NotSupportedError", "VideoFrame image sources are not supported.")),
        _ => Err(not_source()),
    }
}

/// Extracts `(width, height)` from an SVG root's `viewBox` attribute when present and positive.
fn svg_viewbox_size(bytes: &[u8]) -> Option<(f64, f64)> {
    let head = std::str::from_utf8(&bytes[..bytes.len().min(4096)]).ok()?;
    let lower = head.to_ascii_lowercase();
    let svg_start = lower.find("<svg")?;
    let tag_end = lower[svg_start..].find('>')? + svg_start;
    let tag = &head[svg_start..tag_end];
    let vb_idx = lower[svg_start..tag_end].find("viewbox")? + svg_start;
    let after = tag[vb_idx - svg_start + 7..].trim_start();
    let after = after.strip_prefix('=')?.trim_start();
    let quote = after.chars().next().filter(|&c| c == '"' || c == '\'')?;
    let val = after[1..].split(quote).next()?;
    let nums: Vec<f64> = val
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<f64>().ok())
        .collect();
    if nums.len() == 4 && nums[2].is_finite() && nums[3].is_finite() && nums[2] > 0.0 && nums[3] > 0.0 {
        Some((nums[2], nums[3]))
    } else {
        None
    }
}

/// An image argument's pixels: `Ok(None)` when it has none to give yet
/// (an image still loading, a video), errors as HTML specifies.
fn image_source(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    value: Value<'_>,
    what: &str,
    image_data: bool,
    draw_target: Option<Target>,
    color_space_conversion: bool,
    target_space: Space,
    ignore_exif: bool,
) -> JsResult<Option<ImageHandle>> {
    let not_source = || {
        JsError::Type(format!(
            "Failed to execute '{what}': The provided value is not of type '(CSSImageValue or HTMLCanvasElement or HTMLImageElement or HTMLVideoElement or ImageBitmap or OffscreenCanvas or SVGImageElement or VideoFrame)'."
        ).into())
    };
    if let Some(n) = s.unwrap::<crate::node::Node>(value) {
        let source_page = n.page().clone();
        let local = {
            let dom = source_page.dom.borrow();
            let e = dom.element(n.id).map_err(|_| not_source())?;
            if !e.is_html() && &*e.name.local != "image" {
                return Err(not_source());
            }
            e.name.local.to_string()
        };
        return match local.as_str() {
            "img" => {
                if !source_page.image_complete(n.id) {
                    return Ok(None);
                }
                // pyro: HTML "check the usability of the image argument", as Chromium applies it:
                // only an image whose source failed to load or decode is broken (an error); one
                // without a source (no, empty or removed src) or with a zero natural dimension is
                // not usable and draws nothing (WPT 2d.drawImage.incomplete.*,
                // 2d.pattern.image.{nosrc,zeroheight,incomplete.*}, 2d.drawImage.zerosource.image).
                // An image whose source was emptied or removed keeps no data, even when the
                // element still holds what it showed before.
                let has_source = {
                    let dom = source_page.dom.borrow();
                    let in_picture = dom
                        .parent(n.id)
                        .ok()
                        .flatten()
                        .and_then(|p| dom.element(p).ok())
                        .is_some_and(|e| e.is_html() && &*e.name.local == "picture");
                    in_picture
                        || ["src", "srcset"].iter().any(|name| {
                            dom.get_attribute(n.id, name).ok().flatten().is_some_and(|v| !v.trim().is_empty())
                        })
                };
                if !has_source {
                    return Ok(None);
                }
                // An image that loaded before the document used a canvas API kept no bytes of its
                // own: the list of available images has them.
                source_page.adopt_available_image_bytes(n.id);
                let natural = source_page.dom.borrow().natural_size(n.id);
                let svg_no_size = natural.is_none() && image_data && source_page.image_is_svg(n.id);
                if !svg_no_size {
                    match natural {
                        Some((w, h)) if w > 0.0 && h > 0.0 => {}
                        Some(_) => return Ok(None),
                        None => {
                            return Err(JsError::dom(
                                "InvalidStateError",
                                "The HTMLImageElement provided is in the 'broken' state.",
                            ));
                        }
                    }
                }
                // pyro: drawn as the image element's `image-orientation` shows it (Blink; the
                // source of the preference is not specified, w3c/csswg-drafts#4666).
                // createImageBitmap (`image_data`) takes the image's own media, as its EXIF
                // orientation shows it, whatever the element's style (WPT
                // imagebitmap-replication-exif-orientation).
                let from_image = if image_data {
                    !ignore_exif
                } else {
                    let src_oriented = {
                        let dom = source_page.dom.borrow();
                        source_page.layout.borrow().computed_style_value(&dom, n.id, "image-orientation") != "none"
                    };
                    let dst_oriented = match draw_target {
                        Some(Target::Element(canvas)) => {
                            let dom = page.dom.borrow();
                            page.layout.borrow().computed_style_value(&dom, canvas, "image-orientation") != "none"
                        }
                        _ => true,
                    };
                    src_oriented && dst_oriented
                };
                // pyro: an SVG image's size (and any image with `Content-DPR` / pixel density)
                // is its natural size, whatever its bitmap's: the source rectangle maps onto it.
                // When `from_image` is false for a raster image, `pixmap` is unoriented so its
                // own dimensions (which may swap width/height) must be used instead of `natural`.
                let is_svg = source_page.image_is_svg(n.id);
                let natural = (from_image || is_svg)
                    .then(|| {
                        source_page
                            .dom
                            .borrow()
                            .natural_size(n.id)
                            .filter(|(w, h)| *w >= 1.0 && *h >= 1.0)
                    })
                    .flatten()
                    .or_else(|| {
                        svg_no_size.then(|| {
                            source_page
                                .image_svg_lease(n.id)
                                .and_then(|b| svg_viewbox_size(b.bytes()))
                                .unwrap_or((300.0, 150.0))
                        })
                    });
                let svg_bytes = (image_data && is_svg)
                    .then(|| source_page.image_svg_lease(n.id).map(SvgBytes::Lease))
                    .flatten();
                if !color_space_conversion {
                    return Ok(source_page.image_pixmap_raw(n.id, from_image).map(|(pixmap, clean)| ImageHandle {
                        width: natural.map_or(u32::from(pixmap.width()), |(w, _)| w.round() as u32),
                        height: natural.map_or(u32::from(pixmap.height()), |(_, h)| h.round() as u32),
                        pixmap: Some(pixmap),
                        clean,
                        space: Space::Srgb,
                        display_p3: None,
                        unoriented: None,
                        float_pixels: None,
                        svg_bytes: svg_bytes.clone(),
                    }));
                }
                Ok(source_page.image_pixmap_with_space(n.id, from_image).map(|(pixmap, clean, decoded_space, display_p3, float_pixels)| {
                    let space = to_canvas_space(decoded_space);
                    let unoriented = if image_data && !is_svg && !ignore_exif {
                        source_page.image_pixmap_with_space(n.id, false).map(|(p, _, _, _, _)| p)
                    } else {
                        None
                    };
                    ImageHandle {
                        width: natural.map_or(u32::from(pixmap.width()), |(w, _)| w.round() as u32),
                        height: natural.map_or(u32::from(pixmap.height()), |(_, h)| h.round() as u32),
                        pixmap: Some(pixmap),
                        clean,
                        space,
                        display_p3,
                        unoriented,
                        float_pixels,
                        svg_bytes,
                    }
                }))
            }
            "canvas" => {
                let (w, h) = canvas_size(&source_page, n.id);
                if w == 0 || h == 0 {
                    return Err(JsError::dom(
                        "InvalidStateError",
                        "The image argument is a canvas element with a width or height of 0.",
                    ));
                }
                // The context is hidden on the wrapper passed in (the realm that
                // made it may be another same-origin window's).
                let context = match value.as_object() {
                    Some(o) => s.get_hidden(o, CONTEXT_2D)?,
                    None => None,
                };
                let handle = match context.and_then(|v| s.unwrap::<CanvasRenderingContext2D>(v)) {
                    Some(c) => {
                        c.no_open_layer("Using the canvas as an image")?;
                        c.sync_size();
                        let pixmap = c.surface.borrow_mut().snapshot();
                        ImageHandle {
                            pixmap,
                            width: w,
                            height: h,
                            clean: c.clean.get(),
                            space: c.space,
                            display_p3: None,
                            unoriented: None,
                            float_pixels: c.float_pixels.borrow().clone().map(Arc::new),
                            svg_bytes: None,
                        }
                    }
                    None => {
                        let renderer = match value.as_object() {
                            Some(o) => renderer_output(s, page, o)?,
                            None => None,
                        };
                        match renderer {
                            // A bitmaprenderer canvas is its bitmap, at the bitmap's size.
                            Some(Some(bitmap)) => bitmap,
                            Some(None) => {
                                ImageHandle { pixmap: None, width: w, height: h, clean: true, space: Space::Srgb, display_p3: None, unoriented: None, float_pixels: None, svg_bytes: None }
                            }
                            // A placeholder shows its OffscreenCanvas's last frame.
                            None => match placeholder_frame(&source_page, n.id) {
                                Some(frame) => ImageHandle {
                                    pixmap: frame.bitmap,
                                    width: frame.width,
                                    height: frame.height,
                                    clean: frame.clean,
                                    space: Space::Srgb,
                                    display_p3: None,
                                    unoriented: None,
                                    float_pixels: None,
                                    svg_bytes: None,
                                },
                                None => {
                                    ImageHandle { pixmap: None, width: w, height: h, clean: true, space: Space::Srgb, display_p3: None, unoriented: None, float_pixels: None, svg_bytes: None }
                                }
                            },
                        }
                    }
                };
                Ok(Some(handle))
            }
            // The frame shown now (pyro-media); nothing before HAVE_CURRENT_DATA
            // or without a decoder for the video.
            "video" => Ok(crate::media::current_frame(&source_page, n.id).and_then(|(frame, clean)| {
                let pixmap = pyro_canvas::pixmap_from_straight((*frame.rgba).clone(), frame.width, frame.height)?;
                let display_p3 = frame
                    .display_p3
                    .as_deref()
                    .and_then(|p3| pyro_canvas::pixmap_from_straight(p3.clone(), frame.width, frame.height))
                    .and_then(Bitmap::new);
                Some(ImageHandle {
                    pixmap: Bitmap::new(pixmap),
                    width: frame.width,
                    height: frame.height,
                    clean,
                    space: Space::Srgb,
                    display_p3,
                    unoriented: None,
                    float_pixels: None,
                    svg_bytes: None,
                })
            })),
            // pyro: an SVG `<image>`: the image of its `href` from the list of available images
            // (nothing while it is not loaded), shown as the element's `image-orientation` says
            // (an opaque image as its EXIF orientation says).
            "image" => {
                let (url, cors, from_image) = {
                    let dom = source_page.dom.borrow();
                    let href = dom
                        .get_attribute(n.id, "href")
                        .ok()
                        .flatten()
                        .or_else(|| dom.get_attribute_ns(n.id, Some("http://www.w3.org/1999/xlink"), "href").ok().flatten())
                        .map(str::to_owned);
                    let Some(href) = href.filter(|h| !h.trim().is_empty()) else { return Ok(None) };
                    let cors = match dom.get_attribute(n.id, "crossorigin").ok().flatten() {
                        None => 0,
                        Some(v) if v.eq_ignore_ascii_case("use-credentials") => 2,
                        Some(_) => 1,
                    };
                    let from_image =
                        source_page.layout.borrow().computed_style_value(&dom, n.id, "image-orientation") != "none";
                    (crate::html::resolve_url(&dom, n.id, href.trim()), cors, from_image)
                };
                let Some(image) = source_page.available_image(&url, cors) else {
                    // An image whose request gave no image is broken: InvalidStateError (WPT
                    // 2d.pattern.svgimage.nonexistent); one still loading draws nothing.
                    if source_page.svg_image_broken(n.id, &url) {
                        return Err(JsError::dom(
                            "InvalidStateError",
                            "The SVGImageElement provided is in the 'broken' state.",
                        ));
                    }
                    return Ok(None);
                };
                let Some((bytes, clean)) = image.bytes else { return Ok(None) };
                let oriented = from_image || !clean;
                let Some(budget) = source_page.raster_budget() else { return Ok(None) };
                let Some(pixmap) = pyro_canvas::codec::decode_bitmap(bytes.bytes(), oriented, &budget) else {
                    return Ok(None);
                };
                let (w, h) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
                let svg_bytes = (image_data && pyro_canvas::codec::is_svg(bytes.bytes())).then(|| SvgBytes::Lease(bytes.clone()));
                Ok(Some(ImageHandle { pixmap: Some(pixmap), width: w, height: h, clean, space: Space::Srgb, display_p3: None, unoriented: None, float_pixels: None, svg_bytes }))
            }
            _ => Err(not_source()),
        };
    }
    if !value.is_object() {
        return Err(not_source());
    }
    let mut source = MODULE.helper(s, page, "sourceOf", &[value, s.boolean(image_data)])?;
    if source.is_null() {
        if let Some(module) = VIDEO_FRAMES.existing(s, page)? {
            if let Some(source_of) = module.get("canvasSource")?.as_object() {
                let use_orientation = match draw_target {
                    Some(Target::Element(canvas)) => {
                        page.layout().computed_style_value(&page.dom.borrow(), canvas, "image-orientation") != "none"
                    }
                    _ => true,
                };
                let space_arg = s.string(match target_space {
                    Space::DisplayP3 => "display-p3",
                    _ => "srgb",
                });
                source = source_of.call(None, &[value, s.boolean(use_orientation), space_arg])?;
            }
        }
    }
    let Some(desc) = source.as_object().filter(|_| source.is_array()) else { return Err(not_source()) };
    let kind = desc.get_index(0)?.to_number()? as u32;
    match kind {
        0 => {
            let mut handle = handle_of(desc.get_index(1)?)?;
            if !image_data {
                if let (Some(h), Some(Target::Element(canvas))) = (handle.as_mut(), draw_target) {
                    if page.layout().computed_style_value(&page.dom.borrow(), canvas, "image-orientation") == "none" {
                        if let Some(unoriented) = h.unoriented.clone() {
                            h.width = u32::from(unoriented.width());
                            h.height = u32::from(unoriented.height());
                            h.pixmap = Some(unoriented);
                        }
                    }
                }
            }
            Ok(handle)
        }
        1 => {
            let (w, h) = (size_u32(desc.get_index(2)?.to_number()?), size_u32(desc.get_index(3)?.to_number()?));
            if w == 0 || h == 0 {
                return Err(JsError::dom(
                    "InvalidStateError",
                    "The image argument is an OffscreenCanvas with a width or height of 0.",
                ));
            }
            Ok(Some(match s.unwrap::<OffscreenCanvasRenderingContext2D>(desc.get_index(1)?) {
                Some(c) => {
                    c.no_open_layer("Using the OffscreenCanvas as an image")?;
                    let pixmap = c.surface.borrow_mut().snapshot();
                    ImageHandle {
                        pixmap,
                        width: w,
                        height: h,
                        clean: c.clean.get(),
                        space: c.space,
                        display_p3: None,
                        unoriented: None,
                        float_pixels: c.float_pixels.borrow().clone().map(Arc::new),
                        svg_bytes: None,
                    }
                }
                None => ImageHandle { pixmap: None, width: w, height: h, clean: true, space: Space::Srgb, display_p3: None, unoriented: None, float_pixels: None, svg_bytes: None },
            }))
        }
        // An ImageData or a buffer-backed VideoFrame, both with straight RGBA
        // pixels. A frame may specify a display size different from the bitmap.
        2 | 5 => {
            let (w, h) = (size_u32(desc.get_index(2)?.to_number()?), size_u32(desc.get_index(3)?.to_number()?));
            let data = typed_bytes(s, desc.get_index(1)?)?;
            let pixmap = pyro_canvas::pixmap_from_straight(data, w, h).and_then(Bitmap::new);
            let (width, height, space, float_pixels) = if kind == 5 {
                let space = desc.get_index(6)?;
                let space = if space.is_string() { Space::parse(&space.to_string()?) } else { None };
                (size_u32(desc.get_index(4)?.to_number()?), size_u32(desc.get_index(5)?.to_number()?), space.unwrap_or(Space::Srgb), None)
            } else {
                // An ImageData's values are in its colorSpace.
                let space = desc.get_index(4)?;
                let space = if space.is_string() { Space::parse(&space.to_string()?) } else { None };
                let float_pixels = if desc.get_index(5)?.is_object() {
                    let bytes = typed_bytes(s, desc.get_index(5)?)?;
                    let floats: Vec<f32> = bytes
                        .chunks_exact(4)
                        .map(|c| f32::from_ne_bytes([c[0], c[1], c[2], c[3]]))
                        .collect();
                    (floats.len() == (w as usize) * (h as usize) * 4).then(|| Arc::new(floats))
                } else {
                    None
                };
                (w, h, space.unwrap_or_default(), float_pixels)
            };
            Ok(Some(ImageHandle { pixmap, width, height, clean: true, space, display_p3: None, unoriented: None, float_pixels, svg_bytes: None }))
        }
        3 => {
            let blob = s.unwrap::<crate::file::Blob>(desc.get_index(1)?).ok_or_else(not_source)?;
            let budget = page.raster_budget().ok_or_else(|| JsError::dom("InvalidStateError", "No active document."))?;
            let svg_bytes = (image_data && pyro_canvas::codec::is_svg(&blob.bytes))
                .then(|| SvgBytes::Bytes(Arc::from(&*blob.bytes)));
            let oriented = !ignore_exif;
            let (pixmap, space, display_p3) = if !color_space_conversion {
                let pixmap = pyro_canvas::codec::decode_raw_png_bitmap(&blob.bytes, &budget)
                    .or_else(|| pyro_canvas::codec::decode_bitmap(&blob.bytes, oriented, &budget))
                    .ok_or_else(|| JsError::dom("InvalidStateError", "The source image could not be decoded."))?;
                (pixmap, Space::Srgb, None)
            } else if let Some(wide) =
                pyro_canvas::codec::decode_wide_gamut_bitmap(&blob.bytes, oriented, &budget)
            {
                (wide.pixmap, to_canvas_space(wide.space), wide.display_p3)
            } else {
                // As its EXIF orientation shows it (unless imageOrientation is "none").
                (
                    pyro_canvas::codec::decode_bitmap(&blob.bytes, oriented, &budget)
                        .ok_or_else(|| JsError::dom("InvalidStateError", "The source image could not be decoded."))?,
                    Space::Srgb,
                    None,
                )
            };
            let (w, h) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
            Ok(Some(ImageHandle { pixmap: Some(pixmap), width: w, height: h, clean: true, space, display_p3, unoriented: None, float_pixels: None, svg_bytes }))
        }
        // pyro: a CSSImageValue: the image of its `url()` from the list of available images
        // (nothing while it is not loaded), shown as its EXIF orientation says.
        4 => {
            let text = desc.get_index(1)?.to_string()?;
            let Some(url) = css_url_of(&text) else { return Ok(None) };
            let Some(image) = page.available_image(&url, 0) else { return Ok(None) };
            let Some((bytes, clean)) = image.bytes else { return Ok(None) };
            let Some(budget) = page.raster_budget() else { return Ok(None) };
            let Some(pixmap) = pyro_canvas::codec::decode_bitmap(bytes.bytes(), true, &budget) else {
                return Ok(None);
            };
            let (w, h) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
            let svg_bytes = (image_data && pyro_canvas::codec::is_svg(bytes.bytes())).then(|| SvgBytes::Lease(bytes));
            Ok(Some(ImageHandle { pixmap: Some(pixmap), width: w, height: h, clean, space: Space::Srgb, display_p3: None, unoriented: None, float_pixels: None, svg_bytes }))
        }
        _ => Err(not_source()),
    }
}

/// Validates an `ImageBitmapSource` for Shape Detection (`FaceDetector`, `BarcodeDetector`, `TextDetector`):
/// returns `Ok(true)` for a usable non-empty image, `Ok(false)` for a zero-dimension SVG/image,
/// or `Err(InvalidStateError / SecurityError / TypeError)`.
pub(crate) fn inspect_image_bitmap_source<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    value: Value<'s>,
    what: &str,
) -> JsResult<bool> {
    let mut is_svg_image = false;
    if let Some(n) = s.unwrap::<crate::node::Node>(value) {
        let source_page = n.page().clone();
        let local = {
            let dom = source_page.dom.borrow();
            dom.element(n.id)
                .ok()
                .filter(|e| e.is_html() || &*e.name.local == "image")
                .map(|e| e.name.local.to_string())
        };
        match local.as_deref() {
            Some("img") => {
                if !source_page.image_complete(n.id) || source_page.dom.borrow().natural_size(n.id).is_none() {
                    return Err(JsError::dom(
                        "InvalidStateError",
                        "The HTMLImageElement provided is in an incomplete or broken state.",
                    ));
                }
            }
            Some("video") => {
                if crate::media::current_frame(&source_page, n.id).is_none() {
                    return Err(JsError::dom(
                        "InvalidStateError",
                        "The HTMLVideoElement provided has no decoded frame.",
                    ));
                }
            }
            Some("image") => is_svg_image = true,
            _ => {}
        }
    }
    match image_source(s, page, value, what, true, None, true, Space::Srgb, false)? {
        Some(handle) => {
            if !handle.clean {
                return Err(JsError::dom("SecurityError", "The image source is cross-origin tainted."));
            }
            Ok(handle.width > 0 && handle.height > 0)
        }
        None if is_svg_image => Err(JsError::dom(
            "InvalidStateError",
            "The SVGImageElement provided is in an incomplete or broken state.",
        )),
        None => Ok(false),
    }
}

/// pyro: the URL of a computed `url("...")` (a CSSImageValue's text), unescaped.
fn css_url_of(text: &str) -> Option<String> {
    let inner = text.trim().strip_prefix("url(")?.strip_suffix(')')?.trim();
    let unquoted = match inner.chars().next()? {
        q @ ('"' | '\'') => inner.strip_prefix(q)?.strip_suffix(q)?,
        _ => inner,
    };
    let mut out = String::with_capacity(unquoted.len());
    let mut chars = unquoted.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.extend(chars.next());
        } else {
            out.push(c);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// `createImageBitmap` (canvas2d.js): `[handle, width, height]` of the
/// source's pixels, cropped, resized and flipped as asked.
fn make_bitmap<'s>(s: &Scope<'s>, a: Args<'s>) -> JsResult<Value<'s>> {
    let page = crate::target::page_of(s)?;
    page.canvas_used.set(true);
    let what = "Window.createImageBitmap";
    let color_space_conversion = if a.len() > 6 { a.get(6).to_bool() } else { true };
    let ignore_exif = a.len() > 7 && a.get(7).to_bool();
    let Some(source) = image_source(s, &page, a.get(0), what, true, None, color_space_conversion, Space::Srgb, ignore_exif)? else {
        return Err(JsError::dom("InvalidStateError", "The source image could not be decoded."));
    };
    let crop = match a.get(1).as_object() {
        Some(c) => {
            let v: Vec<f64> = (0..4).map(|i| c.get_index(i).and_then(|v| v.to_number())).collect::<JsResult<_>>()?;
            Rect::new(v[0], v[1], v[0] + v[2], v[1] + v[3]).abs()
        }
        None => Rect::new(0.0, 0.0, f64::from(source.width), f64::from(source.height)),
    };
    let (rw, rh) = (size_u32(a.get(2).to_number()?), size_u32(a.get(3).to_number()?));
    let flip = a.get(4).to_bool();
    let smooth = a.get(5).to_bool();
    let (cw, ch) = (crop.width(), crop.height());
    let (w, h) = match (rw, rh) {
        (0, 0) => (cw.round() as u32, ch.round() as u32),
        (w, 0) => (w, ((f64::from(w) * ch / cw).round() as u32).max(1)),
        (0, h) => (((f64::from(h) * cw / ch).round() as u32).max(1), h),
        (w, h) => (w, h),
    };
    if !pyro_canvas::valid_size(w, h) {
        return Err(JsError::dom("InvalidStateError", "The ImageBitmap could not be allocated."));
    }
    let whole = crop == Rect::new(0.0, 0.0, f64::from(source.width), f64::from(source.height));
    let passthrough = whole && (w, h) == (source.width, source.height) && !flip;
    let svg_sized = if !passthrough && ((w, h) != (source.width, source.height) || !whole) {
        source.svg_bytes.as_ref().and_then(|svg| {
            let budget = page.raster_budget()?;
            if whole {
                let bmp = pyro_canvas::codec::decode_svg_bitmap_at_size(svg.as_slice(), w, h, &budget)?;
                if !flip {
                    return Some(bmp);
                }
                let mut surface = Surface::new(w, h);
                let mut state = State::new();
                state.transform = Affine::new([1.0, 0.0, 0.0, -1.0, 0.0, f64::from(h)]);
                surface.draw_image(&bmp, Rect::new(0.0, 0.0, f64::from(w), f64::from(h)), Rect::new(0.0, 0.0, f64::from(w), f64::from(h)), &state.draw_state());
                surface.snapshot()
            } else {
                let sw = ((f64::from(source.width) * f64::from(w) / cw).round() as u32).max(1);
                let sh = ((f64::from(source.height) * f64::from(h) / ch).round() as u32).max(1);
                let bmp = pyro_canvas::codec::decode_svg_bitmap_at_size(svg.as_slice(), sw, sh, &budget)?;
                let sx = f64::from(sw) / f64::from(source.width);
                let sy = f64::from(sh) / f64::from(source.height);
                let scaled_crop = Rect::new(crop.x0 * sx, crop.y0 * sy, crop.x1 * sx, crop.y1 * sy);
                let mut surface = Surface::new(w, h);
                let mut state = State::new();
                state.image_smoothing = smooth;
                if flip {
                    state.transform = Affine::new([1.0, 0.0, 0.0, -1.0, 0.0, f64::from(h)]);
                }
                surface.draw_image(&bmp, scaled_crop, Rect::new(0.0, 0.0, f64::from(w), f64::from(h)), &state.draw_state());
                surface.snapshot()
            }
        })
    } else {
        None
    };
    let transform_bitmap = |image: Bitmap| {
        let mut surface = Surface::new(w, h);
        let mut state = State::new();
        state.image_smoothing = smooth;
        if flip {
            state.transform = Affine::new([1.0, 0.0, 0.0, -1.0, 0.0, f64::from(h)]);
        }
        surface.draw_image(&image, crop, Rect::new(0.0, 0.0, f64::from(w), f64::from(h)), &state.draw_state());
        surface.snapshot()
    };
    let is_svg_sized = svg_sized.is_some();
    let pixmap = if is_svg_sized {
        svg_sized
    } else if passthrough {
        source.pixmap
    } else {
        source.pixmap.and_then(&transform_bitmap)
    };
    let display_p3 = if is_svg_sized {
        None
    } else if passthrough {
        source.display_p3
    } else {
        source.display_p3.and_then(&transform_bitmap)
    };
    let unoriented = if passthrough { source.unoriented } else { None };
    let float_pixels = if whole && (w, h) == (source.width, source.height) && !flip {
        source.float_pixels
    } else {
        None
    };
    bitmap_triple(s, ImageHandle { pixmap, width: w, height: h, clean: source.clean, space: source.space, display_p3, unoriented, float_pixels, svg_bytes: source.svg_bytes })
}

/// A new `Float32Array` holding `floats`.
fn f32_array<'s>(s: &Scope<'s>, floats: &[f32]) -> JsResult<Value<'s>> {
    let ctx = s.ctx();
    let mut exc = std::ptr::null();
    // SAFETY: JSObjectMakeTypedArray allocates a zeroed Float32Array owned by JSC;
    // the floats are copied in before control returns to JS.
    unsafe {
        let obj = sys::JSObjectMakeTypedArray(ctx, sys::kJSTypedArrayTypeFloat32Array, floats.len(), &mut exc);
        if !exc.is_null() || obj.is_null() {
            return Err(JsError::Range("Out of memory at ImageData creation.".into()));
        }
        if !floats.is_empty() {
            let ptr = sys::JSObjectGetTypedArrayBytesPtr(ctx, obj, &mut exc) as *mut f32;
            if !exc.is_null() {
                return Err(JsError::Range("Out of memory at ImageData creation.".into()));
            }
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(floats.as_ptr(), ptr, floats.len());
            }
        }
        Ok(Value::from_raw(ctx, obj as sys::JSValueRef))
    }
}

/// A copy of the bytes of a typed array (an `ImageData`'s data).
fn typed_bytes(s: &Scope<'_>, v: Value<'_>) -> JsResult<Vec<u8>> {
    Ok(crate::encoding::buffer_source_bytes(s, v)?.unwrap_or_default())
}

/// A new `Uint8ClampedArray` holding `bytes`.
fn clamped_array<'s>(s: &Scope<'s>, bytes: &[u8]) -> JsResult<Value<'s>> {
    let ctx = s.ctx();
    let mut exc = std::ptr::null();
    // SAFETY: JSObjectMakeTypedArray allocates a zeroed array of `len` bytes
    // owned by JSC; the bytes are copied in before control returns to JS.
    unsafe {
        let obj = sys::JSObjectMakeTypedArray(ctx, sys::kJSTypedArrayTypeUint8ClampedArray, bytes.len(), &mut exc);
        if !exc.is_null() || obj.is_null() {
            return Err(JsError::Range("Out of memory at ImageData creation.".into()));
        }
        if !bytes.is_empty() {
            let ptr = sys::JSObjectGetTypedArrayBytesPtr(ctx, obj, &mut exc) as *mut u8;
            if !exc.is_null() {
                return Err(JsError::Range("Out of memory at ImageData creation.".into()));
            }
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            }
        }
        Ok(Value::from_raw(ctx, obj as sys::JSValueRef))
    }
}

// ---- Paints ------------------------------------------------------------------

/// The paint of a style, and whether it is origin-clean. `None`: it paints
/// nothing.
fn paint_of(s: &Scope<'_>, c: &ContextData, style: &Style) -> JsResult<Option<(Paint, bool)>> {
    let (object, cache) = match style {
        Style::Color(_, color) => return Ok(Some((Paint::Color(*color), true))),
        Style::Object(o, cache) => (o.get(s), cache),
    };
    let record = module_helper(s, c, "paintRecord", &[object])?;
    let Some(record) = record.as_object() else { return Ok(None) };
    let version = record.get_atom("version")?.to_number()?;
    if let Some((v, paint, clean)) = &*cache.borrow() {
        if *v == version {
            return Ok(Some((paint.clone(), *clean)));
        }
    }
    let made = if record.get_atom("stops")?.is_object() {
        gradient_paint(record, c.space)?.map(|g| (Paint::Gradient(Arc::new(g)), true))
    } else {
        pattern_paint(record)?
    };
    if let Some((paint, clean)) = &made {
        *cache.borrow_mut() = Some((version, paint.clone(), *clean));
    }
    Ok(made)
}

fn numbers(array: Object<'_>) -> JsResult<Vec<f64>> {
    let len = array.get_atom("length")?.to_number()? as u32;
    (0..len).map(|i| array.get_index(i)?.to_number()).collect()
}

fn gradient_paint(record: Object<'_>, space: Space) -> JsResult<Option<pyro_canvas::Gradient>> {
    let kind = record.get_atom("kind")?.to_string()?;
    let Some(args) = record.get_atom("args")?.as_object() else { return Ok(None) };
    let v = numbers(args)?;
    let Some(stops) = record.get_atom("stops")?.as_object() else { return Ok(None) };
    let len = stops.get_atom("length")?.to_number()? as u32;
    let mut list = Vec::with_capacity(len as usize / 2);
    // A stop written in a non-legacy color syntax (`color()`, `lab()`, `color-mix()`, `rgb(from ...)`)
    // makes the gradient interpolate in Oklab, as Chrome does; the parser said so when it was added.
    let oklab = record.get_atom("nonLegacy")?.to_bool();
    let cs_val = record.get_atom("colorInterpolationMethod")?;
    let interpolation_cs = if cs_val.is_string() {
        use pyro_canvas::peniko::color::ColorSpaceTag;
        match cs_val.to_string()?.as_str() {
            "srgb" => Some(ColorSpaceTag::Srgb),
            // LinearSrgb and DisplayP3Linear share D65 white point and linear gamma, so linear interpolation is identical.
            "srgb-linear" | "display-p3-linear" => Some(ColorSpaceTag::LinearSrgb),
            "display-p3" => Some(ColorSpaceTag::DisplayP3),
            "a98-rgb" => Some(ColorSpaceTag::A98Rgb),
            "prophoto-rgb" => Some(ColorSpaceTag::ProphotoRgb),
            "rec2020" => Some(ColorSpaceTag::Rec2020),
            "lab" => Some(ColorSpaceTag::Lab),
            "oklab" => Some(ColorSpaceTag::Oklab),
            "xyz" | "xyz-d65" => Some(ColorSpaceTag::XyzD65),
            "xyz-d50" => Some(ColorSpaceTag::XyzD50),
            "hsl" => Some(ColorSpaceTag::Hsl),
            "hwb" => Some(ColorSpaceTag::Hwb),
            "lch" => Some(ColorSpaceTag::Lch),
            "oklch" => Some(ColorSpaceTag::Oklch),
            _ => None,
        }
    } else if oklab {
        Some(pyro_canvas::peniko::color::ColorSpaceTag::Oklab)
    } else {
        None
    };
    let hue_val = record.get_atom("hueInterpolationMethod")?;
    let hue_direction = if hue_val.is_string() {
        use pyro_canvas::peniko::color::HueDirection;
        match hue_val.to_string()?.as_str() {
            "longer" => HueDirection::Longer,
            "increasing" => HueDirection::Increasing,
            "decreasing" => HueDirection::Decreasing,
            _ => HueDirection::Shorter,
        }
    } else {
        pyro_canvas::peniko::color::HueDirection::Shorter
    };
    for i in (0..len).step_by(2) {
        let offset = stops.get_index(i)?.to_number()? as f32;
        // Stops keep their serialization (currentcolor is black); painted
        // in the context's color space.
        let stop = stops.get_index(i + 1)?.to_string()?;
        let color = match space {
            Space::Srgb => color_of(&stop),
            _ => pyro_dom::canvas_color::parse_in(&stop, [0.0, 0.0, 0.0, 1.0], space)
                .map_or(Color::BLACK, |c| Color::new(c.rgba)),
        };
        list.push((offset, color));
    }
    let p = |i: usize| Point::new(v[i], v[i + 1]);
    let kind = match (kind.as_str(), v.len()) {
        ("linear", 4) => pyro_canvas::GradientKind::Linear { start: p(0), end: p(2) },
        ("radial", 6) => {
            pyro_canvas::GradientKind::Radial { start: p(0), start_radius: v[2], end: p(3), end_radius: v[5] }
        }
        ("conic", 3) => pyro_canvas::GradientKind::Conic { center: p(1), angle: v[0] },
        _ => return Ok(None),
    };
    Ok(Some(pyro_canvas::Gradient { kind, stops: list, interpolation_cs, hue_direction }))
}

fn pattern_paint(record: Object<'_>) -> JsResult<Option<(Paint, bool)>> {
    let Some(handle) = handle_of(record.get_atom("image")?)? else { return Ok(None) };
    let repetition = record.get_atom("repetition")?.to_string()?;
    let t = record.get_atom("transform")?.as_object().map(numbers).transpose()?.unwrap_or_default();
    let transform = if t.len() == 6 { Affine::new([t[0], t[1], t[2], t[3], t[4], t[5]]) } else { Affine::IDENTITY };
    // A transparent source paints nothing visible: a 1x1 transparent image
    // keeps the pattern's geometry rules simple.
    let Some(image) = handle.pixmap.or_else(|| Bitmap::new(Pixmap::new(1, 1))) else { return Ok(None) };
    let pattern = pyro_canvas::Pattern {
        image,
        repeat_x: matches!(repetition.as_str(), "repeat" | "repeat-x"),
        repeat_y: matches!(repetition.as_str(), "repeat" | "repeat-y"),
        transform,
    };
    Ok(Some((Paint::Pattern(Arc::new(pattern)), handle.clean)))
}

// ---- Drawing -------------------------------------------------------------------

/// Filter Effects 1 § 15 ("Security"): `<feDisplacementMap>` whose `in2` displacement map comes
/// from a tainted source (a tainted canvas's `SourceGraphic`/`SourceAlpha`, or a tainted
/// `FillPaint`/`StrokePaint` pattern) must have no effect.
fn filter_displaced_by_tainted(s: &Scope<'_>, c: &ContextData, fill_style: &Style, stroke_style: &Style, defs: &str) -> JsResult<bool> {
    let lower = defs.to_ascii_lowercase();
    if !lower.contains("<fedisplacementmap") {
        return Ok(false);
    }
    let has_in2 = |name: &str| {
        lower.contains(&format!("in2=\"{name}\"")) || lower.contains(&format!("in2='{name}'"))
    };
    if !c.clean.get() && (has_in2("sourcealpha") || has_in2("sourcegraphic") || !lower.contains("in2=")) {
        return Ok(true);
    }
    if has_in2("fillpaint") {
        if let Some((_, clean)) = paint_of(s, c, fill_style)? {
            if !clean {
                return Ok(true);
            }
        }
    }
    if has_in2("strokepaint") {
        if let Some((_, clean)) = paint_of(s, c, stroke_style)? {
            if !clean {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Draws with the fill or stroke style: `draw` gets the surface, the paint
/// and the state.
fn with_paint(
    s: &Scope<'_>,
    c: &ContextData,
    fill: bool,
    draw: impl FnOnce(&mut Surface, &Paint, &State),
) -> JsResult<()> {
    c.sync_size();
    refresh_url_filter(c);
    {
        let state = c.state.borrow();
        if state.filter_spec.as_ref().is_none_or(|f| f.defs.is_empty()) {
            let chosen = if fill { &state.fill_style } else { &state.stroke_style };
            if let Style::Color(_, color) = chosen {
                if state.filter_taints {
                    c.clean.set(false);
                }
                let paint = Paint::Color(*color);
                draw(&mut c.surface.borrow_mut(), &paint, &state);
                c.notify_drawn();
                return Ok(());
            }
        }
    }
    let (style, fill_style, stroke_style, filter_defs) = {
        let state = c.state.borrow();
        let chosen = if fill { state.fill_style.clone() } else { state.stroke_style.clone() };
        let defs = state.filter_spec.as_ref().map(|f| f.defs.clone());
        (chosen, state.fill_style.clone(), state.stroke_style.clone(), defs)
    };
    // No page script runs while the state is borrowed: reading the style
    // object (canvas2d.js records) happens before.
    let Some((paint, clean)) = paint_of(s, c, &style)? else { return Ok(()) };
    if !clean || c.state.borrow().filter_taints {
        c.clean.set(false);
    }
    let suppress_filter = match filter_defs.as_deref() {
        Some(defs) if !defs.is_empty() => filter_displaced_by_tainted(s, c, &fill_style, &stroke_style, defs)?,
        _ => false,
    };
    if suppress_filter {
        let mut state = c.state.borrow().clone();
        state.filter_spec = None;
        draw(&mut c.surface.borrow_mut(), &paint, &state);
    } else {
        let state = c.state.borrow();
        draw(&mut c.surface.borrow_mut(), &paint, &state);
    }
    c.notify_drawn();
    Ok(())
}

/// The fill rule argument at `a[i]` (absent: nonzero).
fn fill_rule(a: &Args<'_>, i: usize, what: &str) -> JsResult<bool> {
    let rule = a.get(i);
    if rule.is_undefined() {
        return Ok(false);
    }
    match dom_string(rule)?.as_str() {
        "nonzero" => Ok(false),
        "evenodd" => Ok(true),
        other => Err(JsError::Type(format!(
            "Failed to execute '{what}': The provided value '{other}' is not a valid enum value of type CanvasFillRule."
        ).into())),
    }
}

/// The path of `fill`/`stroke`/`clip` (a Path2D at `a[0]`, else the current
/// path) in device coordinates, and the index of the next argument.
fn path_arg(s: &Scope<'_>, c: &ContextData, a: &Args<'_>, what: &str) -> JsResult<(BezPath, usize)> {
    if a.get(0).is_object() {
        let Some(ops) = path2d_arg(s, c, a)? else {
            return Err(JsError::Type(format!("Failed to execute '{what}': parameter 1 is not of type 'Path2D'.").into()));
        };
        let mut path = Path::default();
        replay(ops, &mut path, c.state.borrow().transform)?;
        return Ok((path.bez, 1));
    }
    Ok((c.path.borrow().bez.clone(), 0))
}

/// `fillText`/`strokeText`.
fn draw_text(s: &Scope<'_>, c: &ContextData, a: Args<'_>, fill: bool) -> JsResult<()> {
    let what = if fill { "CanvasRenderingContext2D.fillText" } else { "CanvasRenderingContext2D.strokeText" };
    a.require(3, what)?;
    let text = dom_string(a.get(0))?;
    let (x, y) = (a.get(1).to_number()?, a.get(2).to_number()?);
    let max_width = if a.get(3).is_undefined() { None } else { Some(a.get(3).to_number()?) };
    if !x.is_finite() || !y.is_finite() || max_width.is_some_and(|m| !m.is_finite() || m <= 0.0) {
        return Ok(());
    }
    let state = c.state.borrow();
    let layout = layout_text(c, &text, &state);
    if layout.runs.is_empty() {
        return Ok(());
    }
    let scale = match max_width {
        Some(m) if layout.width > m => m / layout.width,
        _ => 1.0,
    };
    let width = layout.width * scale;
    let dx = match align_of(c, &state) {
        Align::Center => -width / 2.0,
        Align::Right => -width,
        Align::Left => 0.0,
    };
    let dy = baseline_shift(state.text_baseline, &layout);
    let stroke = (!fill).then(|| state.stroke());
    drop(state);
    with_paint(s, c, fill, |surface, paint, state| {
        surface.text(&layout, Point::new(x + dx, y + dy), scale, stroke.as_ref(), paint, &state.draw_state());
    })
}

enum Align {
    Left,
    Center,
    Right,
}

/// Whether `canvas` has right-to-left directionality (computed CSS `direction` when connected,
/// or walking ancestors' `dir` attribute when disconnected or before layout).
fn element_is_rtl(page: &PageDom, canvas: NodeId) -> bool {
    if page.try_layout().is_some_and(|layout| {
        page.dom.try_borrow().is_ok_and(|dom| layout.computed_style_value(&dom, canvas, "direction") == "rtl")
    }) {
        return true;
    }
    page.dom.try_borrow().is_ok_and(|dom| {
        let mut cur = Some(canvas);
        while let Some(id) = cur {
            if let Ok(Some(dir)) = dom.get_attribute(id, "dir") {
                if dir.eq_ignore_ascii_case("rtl") {
                    return true;
                }
                if dir.eq_ignore_ascii_case("ltr") {
                    return false;
                }
            }
            cur = dom.parent(id).ok().flatten();
        }
        false
    })
}

/// Whether text is right-to-left: `direction`, where `inherit` is the computed `direction` of a
/// `<canvas>` (its `dir` or an ancestor's) and left-to-right for an OffscreenCanvas (or the
/// placeholder `<canvas>`'s inherited direction if created by `transferControlToOffscreen()`).
fn is_rtl(c: &ContextData, state: &State) -> bool {
    match state.direction {
        "rtl" => true,
        "ltr" => false,
        _ => match c.target {
            Target::Element(canvas) => element_is_rtl(&c.page, canvas),
            Target::Offscreen => match c.placeholder_canvas.get() {
                Some(canvas) => element_is_rtl(&c.page, canvas),
                None => c.inherited_rtl,
            },
            Target::PaintWorklet { .. } => false,
        },
    }
}

/// `textAlign` resolved for the direction ([`is_rtl`]).
fn align_of(c: &ContextData, state: &State) -> Align {
    let rtl = is_rtl(c, state);
    match state.text_align {
        "center" => Align::Center,
        "left" => Align::Left,
        "right" => Align::Right,
        "end" if !rtl => Align::Right,
        "start" if rtl => Align::Right,
        _ => Align::Left,
    }
}

/// pyro: a CSS <length> as its number and lowercase unit (unitless zero is `px`), `None` for
/// anything else (other units, percentages, keywords, non-finite numbers).
fn spacing_parts(value: &str) -> Option<(f64, String)> {
    let v = value.trim_matches(|c: char| c.is_ascii_whitespace()).as_bytes();
    // A CSS number: sign, digits, fraction, then an exponent only when `e` is followed by
    // digits (so `1em` and `1ex` keep their unit).
    let digits = |from: usize| from + v[from..].iter().take_while(|b| b.is_ascii_digit()).count();
    let mut i = usize::from(matches!(v.first(), Some(b'+' | b'-')));
    let mut end = digits(i);
    if v.get(end) == Some(&b'.') && digits(end + 1) > end + 1 {
        end = digits(end + 1);
    }
    if end == i {
        return None;
    }
    if matches!(v.get(end), Some(b'e' | b'E')) {
        i = end + 1 + usize::from(matches!(v.get(end + 1), Some(b'+' | b'-')));
        if digits(i) > i {
            end = digits(i);
        }
    }
    let number = std::str::from_utf8(&v[..end]).ok()?;
    let unit = std::str::from_utf8(&v[end..]).ok()?;
    let n: f64 = number.parse().ok().filter(|n: &f64| n.is_finite())?;
    // -0 serializes as 0.
    let n = if n == 0.0 { 0.0 } else { n };
    let unit = unit.to_ascii_lowercase();
    if unit.is_empty() {
        return (n == 0.0).then(|| (0.0, "px".to_string()));
    }
    const UNITS: &[&str] = &[
        "px", "cm", "mm", "q", "in", "pt", "pc", "em", "rem", "ex", "rex", "ch", "rch", "ic", "ric", "cap", "rcap",
        "lh", "rlh",
    ];
    UNITS.contains(&unit.as_str()).then_some((n, unit))
}

/// The value `letterSpacing`/`wordSpacing` keep for `value`, `None` to ignore it.
fn spacing_length(value: &str) -> Option<String> {
    spacing_parts(value).map(|(n, unit)| format!("{n}{unit}"))
}

fn spacing_px(value: &str, font_size: f64) -> f32 {
    let Some((n, unit)) = spacing_parts(value) else { return 0.0 };
    // Font-relative units against the canvas font (16px for the root's), as approximations of
    // the font's own metrics where they differ (ex, cap, ch: half or 0.7 of the em).
    (n * match unit.as_str() {
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        "q" => 96.0 / 101.6,
        "in" => 96.0,
        "pt" => 96.0 / 72.0,
        "pc" => 16.0,
        "em" | "ic" => font_size,
        "ex" | "ch" => font_size / 2.0,
        "cap" => font_size * 0.7,
        "lh" => font_size * 1.2,
        "rem" | "ric" => 16.0,
        "rex" | "rch" => 8.0,
        "rcap" => 16.0 * 0.7,
        "rlh" => 16.0 * 1.2,
        _ => 1.0,
    }) as f32
}

/// The language of `page`'s document element (a window's OffscreenCanvas inherits it).
fn document_language(page: &PageDom) -> Option<String> {
    let dom = page.dom.try_borrow().ok()?;
    let root = dom.document_element(page.document()).ok()??;
    dom.language(root).ok()?
}

/// The language canvas text is shaped for: `lang`, where `inherit` is the language of a
/// `<canvas>` (its or an ancestor's `lang`, else the document's) and, for an OffscreenCanvas,
/// the one it inherited when it was created; `None` when unknown (`""`).
fn text_lang(c: &ContextData, state: &State) -> Option<String> {
    let lang = match (state.lang.as_str(), c.target) {
        ("inherit", Target::Element(canvas)) => c.page.dom.try_borrow().ok()?.language(canvas).ok()??,
        ("inherit", Target::Offscreen | Target::PaintWorklet { .. }) => c.inherited_lang.clone(),
        (lang, _) => lang.to_owned(),
    };
    (!lang.is_empty()).then_some(lang)
}

fn layout_text(c: &ContextData, text: &str, state: &State) -> pyro_canvas::text::TextLayout {
    let page = &*c.page;
    let lang = text_lang(c, state);
    let font = &state.font;
    let style = pyro_canvas::text::TextStyle {
        family: &font.family,
        size: font.size as f32,
        weight: f32::from(font.weight),
        stretch: crate::font_loading::parse_stretch_ratio(font.stretch).unwrap_or(1.0),
        italic: font.style != "normal",
        letter_spacing: spacing_px(&state.letter_spacing, font.size),
        word_spacing: spacing_px(&state.word_spacing, font.size),
        lang: lang.as_deref(),
        variant_caps: font.variant_caps,
        kerning: state.font_kerning != "none",
        // The paragraph direction is the context's `direction` (a canvas's CSS one when
        // `inherit`), not the first strong character's: Chromium's canvas text, and what the
        // clusters of `TextMetrics` (text_api.rs) are shaped with, so both agree with measureText.
        rtl: Some(is_rtl(c, state)),
    };
    let (key, faces) = canvas_web_faces(page, &font.family);
    pyro_canvas::text::layout_with_faces(text, &style, key, &faces)
}

/// pyro: the web faces canvas text in `page`'s realm draws `family` (a CSS family list) with: the
/// loaded faces of the realm's `FontFaceSet` (a document's or a worker's) and, in a document, the
/// `@font-face` rules whose `url()` source its layout loaded, each only when the list names its
/// family. The key names the set (no faces: plain layout); the faces are made once per key.
pub(crate) fn canvas_web_faces(page: &PageDom, family: &str) -> (u64, Rc<Vec<pyro_canvas::text::WebFace>>) {
    use std::hash::{Hash, Hasher};
    // Unquoted generic keywords never match `@font-face` / `FontFace`; quoted ones (e.g. `"serif"`) can.
    const GENERIC: [&str; 17] = [
        "serif",
        "sans-serif",
        "monospace",
        "cursive",
        "fantasy",
        "system-ui",
        "math",
        "emoji",
        "fangsong",
        "ui-serif",
        "ui-sans-serif",
        "ui-monospace",
        "ui-rounded",
        "generic(fangsong)",
        "generic(kai)",
        "generic(khmer-mul)",
        "generic(nastaliq)",
    ];
    let wanted: Vec<String> = family
        .split(',')
        .filter_map(|f| {
            let trimmed = f.trim();
            let quoted = (trimmed.starts_with('"') && trimmed.ends_with('"'))
                || (trimmed.starts_with('\'') && trimmed.ends_with('\''));
            let unquoted = trimmed
                .trim_matches(|c| c == '"' || c == '\'')
                .trim()
                .to_ascii_lowercase();
            if unquoted.is_empty() || (!quoted && GENERIC.contains(&unquoted.as_str())) {
                return None;
            }
            Some(unquoted)
        })
        .collect();
    // Generic families only (the common case): no face can be named by them.
    if wanted.is_empty() {
        return (0, Rc::default());
    }
    let named = |name: &str| {
        let name = name.trim().trim_matches(|c| c == '"' || c == '\'').trim().to_ascii_lowercase();
        wanted.iter().any(|w| *w == name)
    };
    let (generation, script) = page.canvas_faces();
    let script: Vec<&pyro_canvas::text::WebFace> = script.iter().filter(|f| named(&f.family)).collect();
    let mut css = Vec::new();
    for face in page.css_font_faces().iter().filter(|f| named(&f.family)) {
        let loaded = face.sources.iter().find_map(|source| match source {
            pyro_dom::font_face::FontSource::Url(url, _, modifiers) => page.font_url_bytes(url, modifiers).map(|bytes| (url.clone(), bytes)),
            pyro_dom::font_face::FontSource::Local(_) => None,
        });
        if let Some((url, bytes)) = loaded {
            css.push((face.family.clone(), url, bytes));
        }
    }
    if script.is_empty() && css.is_empty() {
        return (0, Rc::default());
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (page as *const PageDom as usize).hash(&mut hasher);
    generation.hash(&mut hasher);
    for face in &script {
        face.family.hash(&mut hasher);
        face.data.id().hash(&mut hasher);
        face.width.map(f32::to_bits).hash(&mut hasher);
    }
    for (family, url, bytes) in &css {
        family.hash(&mut hasher);
        url.hash(&mut hasher);
        (Arc::as_ptr(bytes) as usize, bytes.len()).hash(&mut hasher);
    }
    let key = hasher.finish().max(1);
    let faces = page.canvas_face_cache(key, || {
        let mut faces: Vec<pyro_canvas::text::WebFace> = script.iter().map(|f| (*f).clone()).collect();
        for (family, _, bytes) in css {
            let compressed = matches!(bytes.get(..4), Some(b"wOFF" | b"wOF2"));
            let face = if compressed {
                crate::font_loading::sfnt_bytes(bytes.to_vec()).map(|sfnt| pyro_canvas::text::WebFace::new(family, sfnt))
            } else {
                Some(pyro_canvas::text::WebFace::shared(family, bytes))
            };
            faces.extend(face);
        }
        faces
    });
    (key, faces)
}

/// `drawImage` with 3, 5 or 9 arguments.
fn draw_image<'s>(s: &Scope<'s>, c: &ContextData, a: Args<'s>) -> JsResult<Value<'s>> {
    let what = "CanvasRenderingContext2D.drawImage";
    a.require(3, what)?;
    let n = a.len();
    if !matches!(n, 3 | 5) && n < 9 {
        return Err(JsError::Type(format!("Failed to execute 'drawImage' on 'CanvasRenderingContext2D': Valid arities are: [3, 5, 9], but {n} arguments provided.").into()));
    }
    let Some(source) = image_source(s, &c.page, a.get(0), what, false, Some(c.target), true, c.space, false)? else { return Ok(s.undefined()) };
    let v = finite_args_from_8(&a, 1, if n >= 9 { 8 } else { n - 1 })?;
    let Some(v) = v else { return Ok(s.undefined()) };
    // HTML: the source is converted to the canvas's color space.
    let space = c.pixel_space(source.space);
    let source = handle_in(source, space);
    let (sw, sh) = (f64::from(source.width), f64::from(source.height));
    let (src, dst) = match v.len() {
        2 => (Rect::new(0.0, 0.0, sw, sh), Rect::new(v[0], v[1], v[0] + sw, v[1] + sh)),
        4 => (Rect::new(0.0, 0.0, sw, sh), Rect::new(v[0], v[1], v[0] + v[2], v[1] + v[3])),
        _ => (Rect::new(v[0], v[1], v[0] + v[2], v[1] + v[3]), Rect::new(v[4], v[5], v[4] + v[6], v[5] + v[7])),
    };
    if !source.clean {
        c.clean.set(false);
    }
    c.sync_size();
    refresh_url_filter(c);
    let state = c.state.borrow().clone();
    if state.filter_taints {
        c.clean.set(false);
    }
    // A source with no bitmap yet (a canvas without a context) is drawn as
    // transparent black, which `copy`, `source-in`, ... do not ignore.
    let Some(image) = source.pixmap else {
        c.surface.borrow_mut().draw_transparent_image(source.width, source.height, src, dst, &state.draw_state());
        c.notify_drawn();
        return Ok(s.undefined());
    };
    // The source's size may differ from its pixels' (a canvas snapshot is
    // its bitmap); map the source rectangle onto the pixels.
    let (px, py) = (f64::from(image.width()) / sw.max(1.0), f64::from(image.height()) / sh.max(1.0));
    let src = Rect::new(src.x0 * px, src.y0 * py, src.x1 * px, src.y1 * py);
    c.surface.borrow_mut().draw_image(&image, src, dst, &state.draw_state());
    c.notify_drawn();
    if c.float16 {
        if let Some(ref src_fp) = source.float_pixels {
            let (cw, ch) = {
                let s = c.surface.borrow();
                (s.width() as usize, s.height() as usize)
            };
            let mut dst_fp = c.float_pixels.borrow_mut();
            let buf = dst_fp.get_or_insert_with(|| vec![0.0f32; cw * ch * 4]);
            if buf.len() != cw * ch * 4 {
                buf.resize(cw * ch * 4, 0.0);
            }
            let (sw_u, sh_u) = (source.width as usize, source.height as usize);
            let dx0 = dst.x0.round() as isize;
            let dy0 = dst.y0.round() as isize;
            let dw = dst.width().round().max(0.0) as isize;
            let dh = dst.height().round().max(0.0) as isize;
            if state.transform == Affine::IDENTITY && dw == sw_u as isize && dh == sh_u as isize && src.x0 == 0.0 && src.y0 == 0.0 {
                for sy in 0..sh_u {
                    let dy = dy0 + sy as isize;
                    if dy < 0 || dy >= ch as isize {
                        continue;
                    }
                    for sx in 0..sw_u {
                        let dx = dx0 + sx as isize;
                        if dx < 0 || dx >= cw as isize {
                            continue;
                        }
                        let si = (sy * sw_u + sx) * 4;
                        let di = ((dy as usize) * cw + (dx as usize)) * 4;
                        buf[di..di + 4].copy_from_slice(&src_fp[si..si + 4]);
                    }
                }
            }
        }
    }
    Ok(s.undefined())
}

fn draw_element_target_scale(args: &[f64], element_w: f64, element_h: f64) -> f64 {
    let scale = match args.len() {
        4 => {
            let sx = if element_w > 0.0 { args[2].abs() / element_w } else { 1.0 };
            let sy = if element_h > 0.0 { args[3].abs() / element_h } else { 1.0 };
            sx.max(sy)
        }
        n if n >= 8 => {
            let sx = if args[2].abs() > 0.0 { args[6].abs() / args[2].abs() } else { 1.0 };
            let sy = if args[3].abs() > 0.0 { args[7].abs() / args[3].abs() } else { 1.0 };
            sx.max(sy)
        }
        _ => 1.0,
    };
    if scale.is_finite() && scale > 1.0 { scale.clamp(1.0, 4.0) } else { 1.0 }
}

/// HTML-in-Canvas `drawElementImage(element, dx, dy)`, `(element, dx, dy, dw, dh)`,
/// `(element, sx, sy, sw, sh, dx, dy)` (the destination as large as the source) and
/// `(element, sx, sy, sw, sh, dx, dy, dw, dh)`, each with a trailing options dictionary: draws a drawable element of this context's
/// `<canvas content=drawable>`, painted alone at its CSS size (`crate::html_in_canvas::element_image`,
/// which throws InvalidStateError for an element it may not draw), as `drawImage` draws a bitmap
/// (the source rectangle in the element's CSS px). Returns the transform from the element's box to
/// the canvas grid: the current transform, then the destination's offset and scale. Only this
/// method reaches the element painting; nothing else in the context changes.
fn draw_element_image<'s>(s: &Scope<'s>, c: &ContextData, a: Args<'s>) -> JsResult<Value<'s>> {
    a.require(3, "CanvasRenderingContext2D.drawElementImage")?;
    let mut n = a.len();
    // A trailing DrawElementImageOptions dictionary ({preserveElementGeometry}).
    let options = (matches!(n, 4 | 6 | 8 | 10) && a.get(n - 1).is_object()).then(|| a.get(n - 1));
    if options.is_some() {
        n -= 1;
    }
    let preserve = match options.and_then(|o| o.as_object()) {
        Some(o) => o.get("preserveElementGeometry")?.to_bool(),
        None => false,
    };
    if !matches!(n, 3 | 5 | 7) && n < 9 {
        return Err(JsError::Type(format!("Failed to execute 'drawElementImage' on 'CanvasRenderingContext2D': Valid arities are: [3, 5, 7, 9], but {n} arguments provided.").into()));
    }
    // An ElementImage (`captureElementImage`) draws what it captured.
    let closed = s.unwrap::<crate::html_in_canvas::ElementImageClass>(a.get(0)).is_some_and(|image| image.closed.get());
    let snapshot_element = s.unwrap::<crate::html_in_canvas::ElementImageClass>(a.get(0)).map(|image| image.element);
    let snapshot = s.unwrap::<crate::html_in_canvas::ElementImageClass>(a.get(0)).map(|image| {
        crate::html_in_canvas::ElementImage {
            width: image.paint_width,
            height: image.paint_height,
            offset_x: image.offset_x,
            offset_y: image.offset_y,
            pixels: image.pixels.as_ref().map(|(w, h, data)| (*w, *h, (**data).clone())),
            taints: image.taints,
            blend_mode: image.blend_mode.clone(),
            scene: image.scene.clone(),
        }
    });
    let element = match snapshot {
        Some(_) => None,
        None => Some(
            s.unwrap::<crate::node::Node>(a.get(0))
                .filter(|node| Rc::ptr_eq(&node.page().dom, &c.page.dom) && node.page().dom.borrow().element(node.id).is_ok())
                .map(|node| node.id)
                .ok_or_else(|| JsError::Type("Failed to execute 'drawElementImage' on 'CanvasRenderingContext2D': parameter 1 is not of type '(Element or ElementImage)'.".into()))?,
        ),
    };
    // The canvas an ElementImage must come from: this context's `<canvas>`, or the placeholder
    // of an OffscreenCanvas that took its control. A standalone OffscreenCanvas has none.
    let (canvas, owner_key) = match c.target {
        Target::Element(canvas) => (Some(canvas), Some(crate::html_in_canvas::owner_key(&c.page, canvas))),
        Target::Offscreen => (c.placeholder_canvas.get(), c.placeholder_owner.get()),
        Target::PaintWorklet { .. } => (None, None),
    };
    let Some(owner_key) = owner_key else {
        return Err(JsError::dom("InvalidStateError", "Failed to execute 'drawElementImage': The canvas has no drawable content."));
    };
    if element.is_some() && !matches!(c.target, Target::Element(_)) {
        return Err(JsError::dom("InvalidStateError", "Failed to execute 'drawElementImage': An Element can only be drawn by the 2D context of its <canvas>."));
    }
    if let Some(from) = s.unwrap::<crate::html_in_canvas::ElementImageClass>(a.get(0)).map(|image| image.owner) {
        if from != owner_key {
            return Err(JsError::dom("InvalidStateError", "Failed to execute 'drawElementImage': The ElementImage was captured from a different canvas."));
        }
    }
    if closed {
        return Err(JsError::dom("InvalidStateError", "Failed to execute 'drawElementImage': The ElementImage is closed."));
    }
    // WebIDL: the numbers are converted (their valueOf run) before the method's steps can throw.
    let v = finite_args_from_8(&a, 1, if n >= 9 { 8 } else { n - 1 })?;
    let mut paint_scale = 1.0;
    let image = match (snapshot, element, canvas) {
        (Some(mut image), _, _) => {
            if let (Some(ref args), Some(ref scene)) = (&v, &image.scene) {
                let target_scale = draw_element_target_scale(args, image.width, image.height);
                if target_scale > 1.0 {
                    if let Some((pw, ph, rgba, ox, oy)) = scene.rasterize(target_scale) {
                        paint_scale = target_scale;
                        image.offset_x = ox;
                        image.offset_y = oy;
                        image.pixels = Some((pw, ph, rgba));
                    }
                }
            }
            image
        }
        (None, Some(element), Some(canvas)) => {
            if let Some(ref args) = v {
                let (pw, ph) = {
                    let layout = c.page.layout();
                    let dom = c.page.dom.borrow();
                    let r = layout.bounding_client_rect(&dom, element);
                    (r.width, r.height)
                };
                paint_scale = draw_element_target_scale(args, pw, ph);
            }
            let needs_backdrop = v.as_ref().is_some() && {
                let layout = c.page.layout();
                let dom = c.page.dom.borrow();
                layout
                    .style()
                    .computed_value(&dom, element, "backdrop-filter")
                    .is_some_and(|val| val != "none")
            };
            let canvas_backdrop = if needs_backdrop {
                let v = v.as_ref().unwrap();
                let (dx, dy) = if v.len() >= 6 { (v[4], v[5]) } else { (v[0], v[1]) };
                let state = c.state.borrow();
                let pt = state.transform * kurbo::Point::new(dx, dy);
                let mut surface = c.surface.borrow_mut();
                let (bw, bh) = (surface.width(), surface.height());
                surface.straight_rgba().map(|rgba| (bw, bh, rgba, pt.x, pt.y))
            } else {
                None
            };
            crate::html_in_canvas::element_image_with_backdrop(
                &c.page,
                canvas,
                element,
                paint_scale,
                canvas_backdrop.as_ref().map(|(w, h, rgba, dx, dy)| (*w, *h, rgba.as_slice(), *dx, *dy)),
            )?
        }
        _ => return Ok(s.undefined()),
    };
    let Some(v) = v else { return Ok(s.undefined()) };
    let (w, h) = (image.width, image.height);
    let (gx, gy) = match (v.len(), c.target, canvas) {
        (2 | 6, Target::Element(_), Some(canvas)) => crate::html_in_canvas::canvas_grid_scale(&c.page, canvas),
        (2 | 6, Target::Offscreen, _) => *c.placeholder.borrow().as_ref().map(|p| p.grid_scale.lock().unwrap_or_else(|e| e.into_inner())).as_deref().unwrap_or(&(1.0, 1.0)),
        _ => (1.0, 1.0),
    };
    let (src, dst) = match v.len() {
        2 => (Rect::new(0.0, 0.0, w, h), Rect::new(v[0], v[1], v[0] + w * gx, v[1] + h * gy)),
        4 => (Rect::new(0.0, 0.0, w, h), Rect::new(v[0], v[1], v[0] + v[2], v[1] + v[3])),
        6 => (Rect::new(v[0], v[1], v[0] + v[2], v[1] + v[3]), Rect::new(v[4], v[5], v[4] + v[2].abs() * gx, v[5] + v[3].abs() * gy)),
        _ => (Rect::new(v[0], v[1], v[0] + v[2], v[1] + v[3]), Rect::new(v[4], v[5], v[4] + v[6], v[5] + v[7])),
    };
    // A negative width or height moves the rectangle's origin instead of mirroring the element
    // (Chrome; WPT drawElementImage-dest-rect/-src-rect read the element transform back).
    let (src, dst) = (src.abs(), dst.abs());
    c.sync_size();
    refresh_url_filter(c);
    let state = c.state.borrow().clone();
    // Privacy: what the page must not read back (an image of unknown origin, a nested
    // document) leaves the canvas not origin-clean, as a cross-origin drawImage;
    // so does a filter that taints (as drawImage's `filter_taints`).
    if image.taints || state.filter_taints {
        c.clean.set(false);
    }
    if let Some((pw, ph, rgba)) = image.pixels {
        // Painted in premultiplied sRGB, converted to the canvas's color space; the source
        // rectangle maps onto the pixels (`paint_scale` pixels per CSS px).
        let bitmap = pyro_canvas::pixmap_from_premultiplied(rgba, pw, ph)
            .and_then(Bitmap::new)
            .and_then(|bitmap| convert_bitmap(bitmap, Space::Srgb, c.space));
        if let Some(bitmap) = bitmap {
            let src = Rect::new(
                (src.x0 - image.offset_x) * paint_scale,
                (src.y0 - image.offset_y) * paint_scale,
                (src.x1 - image.offset_x) * paint_scale,
                (src.y1 - image.offset_y) * paint_scale,
            );
            let mut draw_state = state.draw_state();
            if draw_state.composite == Composite::SourceOver {
                if let Some(blend) = image.blend_mode.as_deref().and_then(Composite::from_name) {
                    draw_state.composite = blend;
                }
            }
            c.surface.borrow_mut().draw_image(&bitmap, src, dst, &draw_state);
        }
    }
    c.notify_drawn();
    let scale = |to: f64, from: f64| if from != 0.0 { to / from } else { 1.0 };
    let place = Affine::translate((dst.x0, dst.y0))
        * Affine::scale_non_uniform(scale(dst.width(), src.width()), scale(dst.height(), src.height()))
        * Affine::translate((-src.x0, -src.y0));
    let [ma, mb, mc, md, me, mf] = (state.transform * place).as_coeffs();
    // The element's geometry follows where it was drawn, unless asked to keep it; it is hit
    // testable there, on top of what was drawn before.
    let clip = (v.len() >= 6).then(|| [src.x0, src.y0, src.width(), src.height()]);
    match c.target {
        Target::Element(canvas) => {
            if let Some(element) = element.or(snapshot_element) {
                if !preserve {
                    crate::html_in_canvas::set_drawn_transform(&c.page, canvas, element, vec![ma, mb, mc, md, me, mf]);
                    crate::html_in_canvas::set_drawn_clip(&c.page, canvas, element, clip);
                }
                crate::html_in_canvas::note_drawn(&c.page, canvas, element);
            }
        }
        Target::Offscreen => {
            if !preserve {
                if let (Some(element), Some(placeholder)) = (element.or(snapshot_element), c.placeholder.borrow().as_ref()) {
                    placeholder.queue_geometry(GeometryOp::Draw {
                        element,
                        transform: vec![ma, mb, mc, md, me, mf],
                        clip,
                    });
                }
            }
        }
        Target::PaintWorklet { .. } => {}
    }
    let args = [ma, mb, mc, md, me, mf].map(|v| s.number(v));
    module_helper(s, c, "matrix", &args)
}

struct Args8 {
    buf: [f64; 8],
    len: usize,
}

impl std::ops::Deref for Args8 {
    type Target = [f64];
    fn deref(&self) -> &[f64] {
        &self.buf[..self.len]
    }
}

fn finite_args_from_8(a: &Args<'_>, from: usize, n: usize) -> JsResult<Option<Args8>> {
    debug_assert!(n <= 8);
    let mut buf = [0.0f64; 8];
    let mut all_finite = true;
    for i in 0..n {
        let x = a.get(from + i).to_number()?;
        buf[i] = x;
        all_finite &= x.is_finite();
    }
    Ok(all_finite.then_some(Args8 { buf, len: n }))
}

/// `getImageData(sx, sy, sw, sh, settings)`.
fn get_image_data<'s>(s: &Scope<'s>, c: &ContextData, a: Args<'s>) -> JsResult<Value<'s>> {
    a.require(4, "CanvasRenderingContext2D.getImageData")?;
    let (mut x, mut y, mut w, mut h) = (long(a.get(0))?, long(a.get(1))?, long(a.get(2))?, long(a.get(3))?);
    if w == 0 || h == 0 {
        return Err(JsError::dom(
            "IndexSizeError",
            format!("The source {} is 0.", if w == 0 { "width" } else { "height" }),
        ));
    }
    c.no_open_layer("getImageData()")?;
    // ImageDataSettings.colorSpace: the context's when absent.
    let space = space_member(a.get(4), c.space)?;
    // ImageDataSettings.pixelFormat (validated by canvas2d.js): float data
    // is made from the 8-bit pixels.
    let settings = a.get(4);
    let (format, is_float16) = if settings.is_undefined() || settings.is_null() {
        (s.string("rgba-unorm8"), false)
    } else {
        let f = module_helper(s, c, "pixelFormatOf", &[settings])?;
        let is_fp = c.float16 && f.to_string().is_ok_and(|s| s == "rgba-float16");
        (f, is_fp)
    };
    if !c.clean.get() {
        return Err(security_error());
    }
    if w < 0 {
        x += w;
        w = -w;
    }
    if h < 0 {
        y += h;
        h = -h;
    }
    if (w as u64) * (h as u64) > pyro_canvas::MAX_AREA {
        return Err(JsError::Range("Out of memory at ImageData creation.".into()));
    }
    c.sync_size();
    if is_float16 {
        if let Some(ref fp) = *c.float_pixels.borrow() {
            let (cw, ch) = {
                let s = c.surface.borrow();
                (s.width() as i64, s.height() as i64)
            };
            if fp.len() == (cw as usize) * (ch as usize) * 4 {
                let mut out = vec![0.0f32; (w as usize) * (h as usize) * 4];
                for row in 0..h {
                    let sy = y + row;
                    if sy < 0 || sy >= ch {
                        continue;
                    }
                    for col in 0..w {
                        let sx = x + col;
                        if sx < 0 || sx >= cw {
                            continue;
                        }
                        let si = ((sy as usize) * (cw as usize) + (sx as usize)) * 4;
                        let di = ((row as usize) * (w as usize) + (col as usize)) * 4;
                        out[di..di + 4].copy_from_slice(&fp[si..si + 4]);
                    }
                }
                let data = f32_array(s, &out)?;
                return module_helper(s, c, "imageDataOf", &[data, s.number(w as f64), s.number(h as f64), s.string(space.name()), format]);
            }
        }
    }
    let mut pixels = c.surface.borrow_mut().get_image_data(x, y, w as u32, h as u32);
    let src_space = c.pixel_space(space);
    if src_space != space {
        pyro_dom::canvas_color::convert_pixels(&mut pixels, src_space, space);
    }
    let data = clamped_array(s, &pixels)?;
    module_helper(s, c, "imageDataOf", &[data, s.number(w as f64), s.number(h as f64), s.text_string(space.name()), format])
}

/// `putImageData(imagedata, dx, dy, dirtyX, dirtyY, dirtyWidth, dirtyHeight)`.
fn put_image_data<'s>(s: &Scope<'s>, c: &ContextData, a: Args<'s>) -> JsResult<Value<'s>> {
    a.require(3, "CanvasRenderingContext2D.putImageData")?;
    let info = module_helper(s, c, "imageInfo", &[a.get(0)])?;
    let Some(info) = info.as_object() else {
        return Err(JsError::Type(
            "Failed to execute 'putImageData' on 'CanvasRenderingContext2D': parameter 1 is not of type 'ImageData'."
                .into(),
        ));
    };
    c.no_open_layer("putImageData()")?;
    let (iw, ih) = (info.get_index(0)?.to_number()? as i64, info.get_index(1)?.to_number()? as i64);
    let (dx, dy) = (long(a.get(1))?, long(a.get(2))?);
    let (mut bx, mut by, mut bw, mut bh) = (0, 0, iw, ih);
    if a.len() >= 7 {
        (bx, by, bw, bh) = (long(a.get(3))?, long(a.get(4))?, long(a.get(5))?, long(a.get(6))?);
        if bw < 0 {
            bx += bw;
            bw = -bw;
        }
        if bh < 0 {
            by += bh;
            bh = -bh;
        }
        if bx < 0 {
            bw += bx;
            bx = 0;
        }
        if by < 0 {
            bh += by;
            by = 0;
        }
        bw = bw.min(iw - bx);
        bh = bh.min(ih - by);
    }
    if bw <= 0 || bh <= 0 {
        return Ok(s.undefined());
    }
    let raw_data = info.get_index(2)?;
    let from = info.get_index(3)?;
    let from = if from.is_string() { Space::parse(&from.to_string()?) } else { None };
    let from = from.unwrap_or_default();
    let dst_space = c.pixel_space(from);
    // Zero-copy fast path: Uint8ClampedArray in matching color space (no unorm8Of JS round-trip, no Vec<u8> copy).
    let is_clamped = raw_data.as_object().is_some_and(|o| {
        let mut exc = std::ptr::null();
        let ty = unsafe { sys::JSValueGetTypedArrayType(s.ctx(), o.as_raw() as sys::JSValueRef, &mut exc) };
        exc.is_null() && ty == sys::kJSTypedArrayTypeUint8ClampedArray
    });
    c.sync_size();
    if is_clamped && from == dst_space {
        let handled = crate::encoding::with_buffer_source_bytes(s, raw_data, |bytes| {
            c.surface.borrow_mut().put_image_data(
                bytes,
                iw as u32,
                ih as u32,
                dx,
                dy,
                (bx as u32, by as u32, bw as u32, bh as u32),
            );
        })?;
        if handled.is_some() {
            c.notify_drawn();
            return Ok(s.undefined());
        }
    }
    // Float data is put as its 8-bit copy.
    let pixels = if is_clamped { raw_data } else { module_helper(s, c, "unorm8Of", &[raw_data])? };
    let mut data = typed_bytes(s, pixels)?;
    // The ImageData's values are converted to the canvas's color space.
    if from != dst_space {
        pyro_dom::canvas_color::convert_pixels(&mut data, from, dst_space);
    }
    c.surface.borrow_mut().put_image_data(
        &data,
        iw as u32,
        ih as u32,
        dx,
        dy,
        (bx as u32, by as u32, bw as u32, bh as u32),
    );
    c.notify_drawn();
    Ok(s.undefined())
}

// ---- The context ----------------------------------------------------------

fn finite_args<const N: usize>(a: &Args<'_>) -> JsResult<Option<[f64; N]>> {
    let mut v = [0.0f64; N];
    let mut all_finite = true;
    for (i, slot) in v.iter_mut().enumerate() {
        let x = a.get(i).to_number()?;
        *slot = x;
        all_finite &= x.is_finite();
    }
    Ok(all_finite.then_some(v))
}

/// Web IDL `double` arguments: non-finite values throw.
fn doubles<const N: usize>(a: &Args<'_>, what: &str) -> JsResult<[f64; N]> {
    a.require(N, what)?;
    let mut v = [0.0f64; N];
    for (i, slot) in v.iter_mut().enumerate() {
        *slot = a.get(i).to_number()?;
    }
    if v.iter().any(|x| !x.is_finite()) {
        return Err(JsError::Type(format!("Failed to execute '{what}': The provided double value is non-finite.").into()));
    }
    Ok(v)
}

/// Web IDL `[EnforceRange] long`.
fn long(v: Value<'_>) -> JsResult<i64> {
    // pyro: every caller's argument is `[EnforceRange] long` (createImageData, getImageData,
    // putImageData): NaN, infinities and values out of the long range throw a TypeError (WPT
    // 2d.imageData.{create2,get,put}.nonfinite).
    let n = v.to_number()?;
    let t = n.trunc();
    if !n.is_finite() || !(-2_147_483_648.0..=2_147_483_647.0).contains(&t) {
        return Err(JsError::Type("Value is outside the 'long' value range.".into()));
    }
    Ok(t as i64)
}

fn module_helper<'s>(s: &Scope<'s>, c: &ContextData, name: &'static str, args: &[Value<'s>]) -> JsResult<Value<'s>> {
    MODULE.helper_atom(s, &c.page, name, args)
}

fn style_value<'s>(s: &Scope<'s>, style: &Style) -> Value<'s> {
    match style {
        Style::Color(c, _) => s.string(c),
        Style::Object(o, _) => o.get(s),
    }
}

fn color_object_rgba(v: Value<'_>) -> JsResult<Option<[f32; 4]>> {
    let Some(obj) = v.as_object() else { return Ok(None) };
    let r = obj.get("r")?;
    let g = obj.get("g")?;
    let b = obj.get("b")?;
    if r.is_undefined() || g.is_undefined() || b.is_undefined() {
        return Ok(None);
    }
    let a = obj.get("a")?;
    let rn = r.to_number()?;
    let gn = g.to_number()?;
    let bn = b.to_number()?;
    let an = if a.is_undefined() { 1.0 } else { a.to_number()? };
    if !(rn.is_finite() && gn.is_finite() && bn.is_finite() && an.is_finite()) {
        return Ok(None);
    }
    Ok(Some([
        (rn as f32).clamp(0.0, 1.0),
        (gn as f32).clamp(0.0, 1.0),
        (bn as f32).clamp(0.0, 1.0),
        (an as f32).clamp(0.0, 1.0),
    ]))
}

fn set_style(s: &Scope<'_>, c: &ContextData, v: Value<'_>, fill: bool) -> JsResult<()> {
    let color = |text: String| context_color(c, &text).map(|c| Style::Color(c.css, Color::new(c.rgba)));
    let style = if v.is_object() {
        if module_helper(s, c, "isFillStyle", &[v])?.to_bool() {
            let style = Style::Object(Persistent::new(s, v), Rc::default());
            // HTML: setting a style to a pattern that is not origin-clean
            // makes the canvas origin-unclean at once (not when it paints).
            if let Some((_, false)) = paint_of(s, c, &style)? {
                c.clean.set(false);
            }
            style
        } else if let Some(rgba) = color_object_rgba(v)? {
            let [r, g, b, a] = rgba;
            let css = if a == 1.0 {
                format!("color(srgb {r} {g} {b})")
            } else {
                format!("color(srgb {r} {g} {b} / {a})")
            };
            Style::Color(css, Color::new(rgba))
        } else {
            // Any other object is converted to a string, as for a color.
            match color(dom_string(v)?) {
                Some(style) => style,
                None => return Ok(()),
            }
        }
    } else {
        match color(dom_string(v)?) {
            Some(style) => style,
            None => return Ok(()),
        }
    };
    let mut state = c.state.borrow_mut();
    if fill {
        state.fill_style = style;
    } else {
        state.stroke_style = style;
    }
    Ok(())
}

/// A number attribute: non-finite values (and those `valid` rejects) are ignored.
macro_rules! number_state {
    ($def:ident, $name:literal, $field:ident, $valid:expr) => {
        $def.accessor(
            $name,
            |s, c| Ok(s.number(c.state.borrow().$field)),
            |_s, c, v| {
                let n = v.to_number()?;
                let valid: fn(f64) -> bool = $valid;
                if n.is_finite() && valid(n) {
                    c.state.borrow_mut().$field = n;
                }
                Ok(())
            },
        );
    };
}

/// An enumerated attribute: values outside `$values` are ignored.
macro_rules! enum_state {
    ($def:ident, $name:literal, $field:ident, [$($value:literal),+]) => {
        $def.accessor(
            $name,
            |s, c| Ok(s.string(c.state.borrow().$field)),
            |_s, c, v| {
                let v = dom_string(v)?;
                if let Some(&keyword) = [$($value),+].iter().find(|k| **k == v) {
                    c.state.borrow_mut().$field = keyword;
                }
                Ok(())
            },
        );
    };
}

/// A CSS-valued string attribute kept as given (`filter`, spacing).
macro_rules! string_state {
    ($def:ident, $name:literal, $field:ident) => {
        $def.accessor(
            $name,
            |s, c| Ok(s.string(&c.state.borrow().$field)),
            |_s, c, v| {
                c.state.borrow_mut().$field = dom_string(v)?;
                Ok(())
            },
        );
    };
}

/// pyro: `letterSpacing`/`wordSpacing`: a value that is not a CSS <length> is ignored, one that
/// is is kept serialized (WPT 2d.text.drawing.style.*.spacing).
macro_rules! spacing_state {
    ($def:ident, $name:literal, $field:ident) => {
        $def.accessor(
            $name,
            |s, c| Ok(s.string(&c.state.borrow().$field)),
            |_s, c, v| {
                if let Some(value) = spacing_length(&dom_string(v)?) {
                    c.state.borrow_mut().$field = value;
                }
                Ok(())
            },
        );
    };
}

/// `drawFocusIfNeeded([path,] element)`: when `element` is focused and is
/// fallback content of this context's `<canvas>`, the path (the current
/// one by default) is outlined with a focus ring: a 2 px ring in the
/// platform focus color (Chromium's auto outline, #101010), inside the
/// clipping region but without the shadow, global alpha, compositing or
/// filter.
fn draw_focus_if_needed<'s>(s: &Scope<'s>, c: &ContextData, a: Args<'s>) -> JsResult<Value<'s>> {
    let what = "CanvasRenderingContext2D.drawFocusIfNeeded";
    a.require(1, what)?;
    // One argument is the element: the current path is outlined.
    let (path, next) = if a.len() >= 2 { path_arg(s, c, &a, what)? } else { (c.path.borrow().bez.clone(), 0) };
    let not_element = || {
        JsError::Type(
            format!("Failed to execute 'drawFocusIfNeeded' on 'CanvasRenderingContext2D': parameter {} is not of type 'Element'.", next + 1)
                .into(),
        )
    };
    let node = s.unwrap::<crate::node::Node>(a.get(next)).ok_or_else(not_element)?;
    let Target::Element(canvas) = c.target else { return Ok(s.undefined()) };
    let shown = {
        let dom = c.page.dom.borrow();
        if dom.element(node.id).is_err() {
            return Err(not_element());
        }
        let focused = dom.node_document(node.id).ok().and_then(|doc| dom.focused(doc).ok().flatten());
        focused == Some(node.id) && node.id != canvas && dom.contains(canvas, node.id).unwrap_or(false)
    };
    if !shown || path.elements().is_empty() {
        return Ok(s.undefined());
    }
    c.sync_size();
    let state = c.state.borrow();
    let draw = DrawState {
        transform: Affine::IDENTITY,
        alpha: 1.0,
        composite: Composite::SourceOver,
        clip: &state.clip,
        shadow: None,
        smoothing: state.image_smoothing,
        filter: None,
    };
    let ring = Paint::Color(Color::from_rgba8(0x10, 0x10, 0x10, 255));
    c.surface.borrow_mut().stroke(&path, &kurbo::Stroke::new(2.0), &ring, &draw);
    Ok(s.undefined())
}

/// The path argument of `fill`/`stroke`/`clip`/`isPointIn*`: a Path2D at
/// `a[0]`, or None.
fn path2d_arg<'s>(s: &Scope<'s>, c: &ContextData, a: &Args<'s>) -> JsResult<Option<Object<'s>>> {
    if !a.get(0).is_object() {
        return Ok(None);
    }
    let ops = module_helper(s, c, "pathOps", &[a.get(0)])?;
    Ok(ops.as_object())
}

fn is_point_in<'s>(s: &Scope<'s>, c: &ContextData, a: Args<'s>, stroke: bool) -> JsResult<Value<'s>> {
    let what =
        if stroke { "CanvasRenderingContext2D.isPointInStroke" } else { "CanvasRenderingContext2D.isPointInPath" };
    let ops = path2d_arg(s, c, &a)?;
    if a.get(0).is_object() && ops.is_none() {
        return Err(JsError::Type(format!("Failed to execute '{what}': parameter 1 is not of type 'Path2D'.").into()));
    }
    let base = usize::from(ops.is_some());
    a.require(base + 2, what)?;
    let x = a.get(base).to_number()?;
    let y = a.get(base + 1).to_number()?;
    let evenodd = fill_rule(&a, base + 2, what)?;
    let p = Point::new(x, y);
    if !x.is_finite() || !y.is_finite() {
        return Ok(s.boolean(false));
    }
    let state = c.state.borrow().clone();
    let inside = |path: &BezPath| {
        if stroke {
            // The path and the point in the current user space, where the
            // line width and dashes apply (as drawing strokes); nothing is
            // inside under a transform that cannot be inverted.
            let t = state.transform;
            let det = t.determinant();
            if det == 0.0 || !det.is_finite() || !t.as_coeffs().iter().all(|v| v.is_finite()) {
                return false;
            }
            let user = t.inverse() * path.clone();
            let (outline, k) = stroke_outline(&user, &state);
            let q = t.inverse() * p;
            let q = Point::new(q.x * k, q.y * k);
            outline.winding(q) != 0 || on_outline(&outline, q)
        } else {
            // HTML: nothing is inside under a transform that cannot be
            // inverted (scale(0, 0)); an overflowing determinant
            // (scale(Number.MAX_VALUE)) still inverts.
            let t = state.transform;
            if t.determinant() == 0.0 || !t.as_coeffs().iter().all(|v| v.is_finite()) {
                return false;
            }
            point_in_fill(path, p, evenodd)
        }
    };
    let result = match ops {
        Some(ops) => {
            let mut path = Path::default();
            replay(ops, &mut path, state.transform)?;
            inside(&path.bez)
        }
        None => inside(&c.path.borrow().bez),
    };
    Ok(s.boolean(result))
}

/// Baseline offsets from the alphabetic baseline (up is positive) for
/// `textBaseline`, given the primary font's ascent, descent and `BASE` table.
fn baseline_shift(baseline: &str, layout: &pyro_canvas::text::TextLayout) -> f64 {
    let (ascent, descent) = (layout.ascent, layout.descent);
    match baseline {
        "top" => ascent,
        "hanging" => hanging_baseline(layout),
        "middle" => (ascent - descent) / 2.0,
        "ideographic" => ideographic_baseline(layout),
        "bottom" => -descent,
        _ => 0.0,
    }
}

/// The hanging baseline above the alphabetic one: the font's `BASE` table's, else 80% of the
/// ascent (Chromium).
fn hanging_baseline(layout: &pyro_canvas::text::TextLayout) -> f64 {
    layout.baselines.hanging.unwrap_or(layout.ascent * 0.8)
}

/// The ideographic baseline above the alphabetic one: the font's `BASE` table's, else the
/// descent below it (Chromium).
fn ideographic_baseline(layout: &pyro_canvas::text::TextLayout) -> f64 {
    layout.baselines.ideographic.unwrap_or(-layout.descent)
}

use kurbo::Shape as _;

pub struct CanvasRenderingContext2D;
impl JsClass for CanvasRenderingContext2D {
    const NAME: &'static str = "CanvasRenderingContext2D";
    type Data = ContextData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        ContextData::define_members(def);
        def.method("drawFocusIfNeeded", 1, draw_focus_if_needed);
    }
}

pub struct OffscreenCanvasRenderingContext2D;
impl JsClass for OffscreenCanvasRenderingContext2D {
    const NAME: &'static str = "OffscreenCanvasRenderingContext2D";
    type Data = ContextData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        ContextData::define_members(def);
    }
}

pub struct PaintRenderingContext2D;
impl JsClass for PaintRenderingContext2D {
    const NAME: &'static str = "PaintRenderingContext2D";
    type Data = ContextData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.not_exposed();
        ContextData::define_members(def);
    }
}

impl ContextData {
    /// HTML includes the same drawing mixins on two distinct interfaces.
    /// Register each operation against the brand of its owning prototype.
    fn define_members<C: JsClass<Data = ContextData>>(def: &mut ClassDef<C>) {
        def.getter_this("canvas", |s, c, this| match c.target {
            Target::Element(canvas) => node_value(s, &c.page, Some(canvas)),
            Target::Offscreen => Ok(s.get_hidden(this, OFFSCREEN)?.unwrap_or_else(|| s.null())),
            Target::PaintWorklet { .. } => Ok(s.undefined()),
        });
        def.method("getContextAttributes", 0, |s, c, _a| {
            let o = s.object();
            o.set_atom("alpha", s.boolean(!c.surface.borrow().is_opaque()))?;
            o.set_atom("colorSpace", s.string(c.space.name()))?;
            o.set_atom("colorType", s.string(if c.float16 { "float16" } else { "unorm8" }))?;
            o.set_atom("desynchronized", s.boolean(c.desynchronized))?;
            let tone = s.object();
            tone.set_atom("mode", s.string(if c.tone_extended { "extended" } else { "standard" }))?;
            o.set_atom("toneMapping", tone.value())?;
            o.set_atom("willReadFrequently", s.boolean(c.will_read_frequently))?;
            Ok(o.value())
        });
        def.pure_method("isContextLost", 0, |s, _c, _a| Ok(s.boolean(false)));
        def.method("reset", 0, |s, c, _a| {
            c.reset();
            let mut surface = c.surface.borrow_mut();
            let (w, h) = (surface.width(), surface.height());
            surface.resize(w, h);
            Ok(s.undefined())
        });
        def.accessor(
            "font",
            |s, c| Ok(s.string(&c.state.borrow().font.serialize())),
            |_s, c, v| {
                // Invalid values are ignored; em/% resolve against the
                // canvas element's computed font-size, else 10px. The
                // shorthand also sets fontVariantCaps and fontStretch.
                let value = dom_string(v)?;
                let size = font_parent_size(c);
                let lower = value.to_ascii_lowercase();
                // The style read for `lh` or root-relative units is made only when a value uses them.
                let lh = if lower.contains("lh") { font_parent_line_height(c, size) } else { size * 1.2 };
                let (root_size, root_lh) = if ["rem", "rlh", "rex", "rch", "rcap", "ric"].iter().any(|u| lower.contains(u)) {
                    root_font_metrics(c)
                } else {
                    (16.0, 16.0 * 1.2)
                };
                if let Some(font) = text_metrics::parse_font_with_root(&value, size, lh, root_size, root_lh) {
                    c.state.borrow_mut().font = font;
                }
                Ok(())
            },
        );
        enum_state!(def, "textAlign", text_align, ["start", "end", "left", "right", "center"]);
        enum_state!(
            def,
            "textBaseline",
            text_baseline,
            ["top", "hanging", "middle", "alphabetic", "ideographic", "bottom"]
        );
        enum_state!(def, "direction", direction, ["ltr", "rtl", "inherit"]);
        enum_state!(def, "lineCap", line_cap, ["butt", "round", "square"]);
        enum_state!(def, "lineJoin", line_join, ["round", "bevel", "miter"]);
        enum_state!(def, "imageSmoothingQuality", image_smoothing_quality, ["low", "medium", "high"]);
        enum_state!(def, "fontKerning", font_kerning, ["auto", "normal", "none"]);
        def.accessor(
            "fontStretch",
            |s, c| Ok(s.string(c.state.borrow().font.stretch)),
            |_s, c, v| {
                let v = dom_string(v)?;
                if let Some(&keyword) = text_metrics::STRETCHES.iter().find(|k| **k == v) {
                    c.state.borrow_mut().font.stretch = keyword;
                }
                Ok(())
            },
        );
        def.accessor(
            "fontVariantCaps",
            |s, c| Ok(s.string(c.state.borrow().font.variant_caps)),
            |_s, c, v| {
                let v = dom_string(v)?;
                if let Some(&keyword) = text_metrics::VARIANT_CAPS.iter().find(|k| **k == v) {
                    c.state.borrow_mut().font.variant_caps = keyword;
                }
                Ok(())
            },
        );
        enum_state!(
            def,
            "textRendering",
            text_rendering,
            ["auto", "optimizeSpeed", "optimizeLegibility", "geometricPrecision"]
        );
        number_state!(def, "globalAlpha", global_alpha, |n| (0.0..=1.0).contains(&n));
        number_state!(def, "lineWidth", line_width, |n| n > 0.0);
        number_state!(def, "miterLimit", miter_limit, |n| n > 0.0);
        number_state!(def, "lineDashOffset", line_dash_offset, |_| true);
        number_state!(def, "shadowBlur", shadow_blur, |n| n >= 0.0);
        number_state!(def, "shadowOffsetX", shadow_offset_x, |_| true);
        number_state!(def, "shadowOffsetY", shadow_offset_y, |_| true);
        def.accessor(
            "filter",
            |s, c| {
                let state = c.state.borrow();
                Ok(match &state.filter_object {
                    Some(object) => object.get(s),
                    None => s.string(&state.filter),
                })
            },
            |s, c, v| {
                // pyro: `(DOMString or CanvasFilter)`: a CanvasFilter is kept as the object (the
                // getter returns it) and drawn through the <filter> it made.
                if v.is_object() {
                    let markup = module_helper(s, c, "filterMarkup", &[v])?;
                    if markup.is_string() {
                        let spec = object_filter(&c.page, &markup.to_string()?);
                        let mut state = c.state.borrow_mut();
                        state.filter = "none".into();
                        state.filter_spec = spec;
                        state.filter_taints = false;
                        state.filter_object = Some(Persistent::new(s, v));
                        return Ok(());
                    }
                }
                let value = dom_string(v)?;
                let Some((spec, taints)) = css_filter(c, &value) else { return Ok(()) };
                let mut state = c.state.borrow_mut();
                state.filter = value;
                state.filter_spec = spec;
                state.filter_taints = taints;
                state.filter_object = None;
                Ok(())
            },
        );
        spacing_state!(def, "letterSpacing", letter_spacing);
        spacing_state!(def, "wordSpacing", word_spacing);
        string_state!(def, "lang", lang);
        def.accessor(
            "globalCompositeOperation",
            |s, c| Ok(s.string(c.state.borrow().composite)),
            |_s, c, v| {
                let v = dom_string(v)?;
                if let Some((name, _)) = Composite::ALL.iter().find(|(k, _)| *k == v) {
                    c.state.borrow_mut().composite = name;
                }
                Ok(())
            },
        );
        def.accessor(
            "imageSmoothingEnabled",
            |s, c| Ok(s.boolean(c.state.borrow().image_smoothing)),
            |_s, c, v| {
                c.state.borrow_mut().image_smoothing = v.to_bool();
                Ok(())
            },
        );
        def.accessor(
            "shadowColor",
            |s, c| Ok(s.string(&c.state.borrow().shadow_color)),
            |_s, c, v| {
                if let Some(color) = context_color(c, &dom_string(v)?) {
                    let mut state = c.state.borrow_mut();
                    state.shadow_rgba = Color::new(color.rgba);
                    state.shadow_color = color.css;
                }
                Ok(())
            },
        );
        def.accessor(
            "fillStyle",
            |s, c| Ok(style_value(s, &c.state.borrow().fill_style)),
            |s, c, v| set_style(s, c, v, true),
        );
        def.accessor(
            "strokeStyle",
            |s, c| Ok(style_value(s, &c.state.borrow().stroke_style)),
            |s, c, v| set_style(s, c, v, false),
        );
        def.method("measureText", 1, |s, c, a| {
            let text = arg_string(&a, 0, "CanvasRenderingContext2D.measureText")?;
            let state = c.state.borrow();
            let layout = layout_text(c, &text, &state);
            let (width, ascent, descent) = (layout.width, layout.ascent, layout.descent);
            // Where the text starts relative to the alignment point.
            let start = match align_of(c, &state) {
                Align::Center => -width / 2.0,
                Align::Right => -width,
                Align::Left => 0.0,
            };
            let shift = baseline_shift(state.text_baseline, &layout);
            let ink = layout.ink.unwrap_or_default();
            let font_size = state.font.size;
            let (em_ascent, em_descent) = if ascent + descent > 0.0 {
                let em_asc = font_size * ascent / (ascent + descent);
                (em_asc, font_size - em_asc)
            } else {
                (font_size / 2.0, font_size / 2.0)
            };
            let values = [
                width,
                -(start + ink.x0),
                start + ink.x1,
                ascent - shift,
                descent + shift,
                -ink.y0 - shift,
                ink.y1 + shift,
                em_ascent - shift,
                em_descent + shift,
                hanging_baseline(&layout) - shift,
                -shift,
                ideographic_baseline(&layout) - shift,
            ];
            let snap = text_api::snapshot(s, c, &text, &state, is_rtl(c, &state))?;
            drop(state);
            let values: Vec<Value<'_>> = values.iter().map(|v| s.number(*v)).collect();
            let array = s.array(&values)?;
            module_helper(s, c, "textMetrics", &[array.value(), snap])
        });
        text_api::define(def);
        def.method("save", 0, |s, c, _a| {
            let state = c.state.borrow().clone();
            c.stack.borrow_mut().push(state);
            Ok(s.undefined())
        });
        def.method("restore", 0, |s, c, _a| {
            // pyro: HTML canvas layers: a layer opened since the last `save()` is not popped by
            // `restore()`, only by `endLayer()`.
            let layer_on_top = c.layers.borrow().last().is_some_and(|l| l.depth == c.stack.borrow().len());
            if layer_on_top {
                return Err(JsError::dom("InvalidStateError", "restore() cannot close a layer: call endLayer() first."));
            }
            if let Some(state) = c.stack.borrow_mut().pop() {
                *c.state.borrow_mut() = state;
            }
            Ok(s.undefined())
        });

        def.method("beginLayer", 0, |s, c, a| {
            // The options (and so any exception of reading them) before the state is touched.
            let given = module_helper(s, c, "layerFilter", &[a.get(0)])?;
            let option = match given.as_object() {
                Some(pair) => {
                    let text = pair.get_index(1)?.to_string()?;
                    if pair.get_index(0)?.to_number()? == 1.0 {
                        Some((object_filter(&c.page, &text), false))
                    } else {
                        // A string HTML would ignore as `filter` names no filter here.
                        Some(css_filter(c, &text).unwrap_or((None, false)))
                    }
                }
                None => None,
            };
            c.sync_size();
            let saved = c.state.borrow().clone();
            // The layer's own filter is from options; `ctx.filter` (in `saved`) applies on top at endLayer.
            let (filter, taints) = option.unwrap_or((None, false));
            let non_invertible = {
                let det = saved.transform.determinant();
                !(det != 0.0 && det.is_finite() && saved.transform.as_coeffs().iter().all(|v| v.is_finite()))
            };
            {
                // A layer draws with the compositing, shadow, clip and filter of the state that
                // opened it once, as a whole (`endLayer`): inside it they start over.
                let mut state = c.state.borrow_mut();
                state.global_alpha = 1.0;
                state.composite = "source-over";
                state.shadow_blur = 0.0;
                state.shadow_color = "rgba(0, 0, 0, 0)".into();
                state.shadow_rgba = Color::TRANSPARENT;
                state.shadow_offset_x = 0.0;
                state.shadow_offset_y = 0.0;
                state.filter = "none".into();
                state.filter_spec = None;
                state.filter_taints = false;
                state.filter_object = None;
                state.clip = Rc::new(Vec::new());
            }
            let depth = c.stack.borrow().len();
            c.layers.borrow_mut().push(Layer { saved, depth, filter, taints, non_invertible });
            c.surface.borrow_mut().begin_layer();
            Ok(s.undefined())
        });
        def.method("endLayer", 0, |s, c, _a| {
            c.sync_size();
            let layer = {
                let mut layers = c.layers.borrow_mut();
                if !layers.last().is_some_and(|l| l.depth == c.stack.borrow().len()) {
                    return Err(JsError::dom(
                        "InvalidStateError",
                        "endLayer() needs the layer opened by beginLayer() to be the latest of save() and beginLayer().",
                    ));
                }
                layers.pop().expect("a layer on top")
            };
            // The state `beginLayer` saved, as `restore()` brings back a saved one.
            *c.state.borrow_mut() = layer.saved;
            if layer.non_invertible {
                c.surface.borrow_mut().discard_layer();
                return Ok(s.undefined());
            }
            if layer.taints {
                c.clean.set(false);
            }
            let state = c.state.borrow();
            let draw = state.draw_state();
            c.surface.borrow_mut().end_layer(&draw, layer.filter.as_ref());
            Ok(s.undefined())
        });

        // Transforms.
        def.method("getTransform", 0, |s, c, _a| {
            let t = c.base_transform().inverse() * c.state.borrow().transform;
            let [a, b, cc, d, e, f] = t.as_coeffs();
            let args = [a, b, cc, d, e, f].map(|v| s.number(v));
            module_helper(s, c, "matrix", &args)
        });
        def.method("setTransform", 0, |s, c, a| {
            let m = if a.len() >= 6 {
                let Some(v) = finite_args::<6>(&a)? else { return Ok(s.undefined()) };
                v
            } else {
                let array = module_helper(s, c, "matrix2D", &[a.get(0)])?;
                let array = array.as_object().ok_or(JsError::ContextDestroyed)?;
                let mut m = [0.0; 6];
                for (i, slot) in m.iter_mut().enumerate() {
                    *slot = array.get_index(i as u32)?.to_number()?;
                }
                if m.iter().any(|v| !v.is_finite()) {
                    return Ok(s.undefined());
                }
                m
            };
            c.state.borrow_mut().transform = c.base_transform() * Affine::new(m);
            Ok(s.undefined())
        });
        def.method("resetTransform", 0, |s, c, _a| {
            c.state.borrow_mut().transform = c.base_transform();
            Ok(s.undefined())
        });
        def.method("transform", 6, |s, c, a| {
            a.require(6, "CanvasRenderingContext2D.transform")?;
            if let Some(v) = finite_args::<6>(&a)? {
                let mut state = c.state.borrow_mut();
                state.transform *= Affine::new(v);
            }
            Ok(s.undefined())
        });
        def.method("translate", 2, |s, c, a| {
            a.require(2, "CanvasRenderingContext2D.translate")?;
            if let Some(v) = finite_args::<2>(&a)? {
                let mut state = c.state.borrow_mut();
                state.transform *= Affine::translate((v[0], v[1]));
            }
            Ok(s.undefined())
        });
        def.method("rotate", 1, |s, c, a| {
            a.require(1, "CanvasRenderingContext2D.rotate")?;
            if let Some(v) = finite_args::<1>(&a)? {
                let mut state = c.state.borrow_mut();
                state.transform *= Affine::rotate(v[0]);
            }
            Ok(s.undefined())
        });
        def.method("scale", 2, |s, c, a| {
            a.require(2, "CanvasRenderingContext2D.scale")?;
            if let Some(v) = finite_args::<2>(&a)? {
                let mut state = c.state.borrow_mut();
                state.transform *= Affine::scale_non_uniform(v[0], v[1]);
            }
            Ok(s.undefined())
        });

        // The current path. Non-finite arguments add nothing.
        def.method("beginPath", 0, |s, c, _a| {
            c.path.borrow_mut().clear();
            Ok(s.undefined())
        });
        def.method("closePath", 0, |s, c, _a| {
            c.path.borrow_mut().close();
            Ok(s.undefined())
        });
        macro_rules! path_method {
            ($name:literal, $n:literal, |$b:ident, $v:ident| $body:expr) => {
                def.method($name, $n, |s, c, a| {
                    a.require($n, concat!("CanvasRenderingContext2D.", $name))?;
                    if let Some($v) = finite_args::<$n>(&a)? {
                        let t = c.state.borrow().transform;
                        let mut path = c.path.borrow_mut();
                        let mut $b = Builder { path: &mut path, t };
                        $body;
                    }
                    Ok(s.undefined())
                });
            };
        }
        path_method!("moveTo", 2, |b, v| b.move_to(v[0], v[1]));
        path_method!("lineTo", 2, |b, v| b.line_to(v[0], v[1]));
        path_method!("quadraticCurveTo", 4, |b, v| b.quad_to(v[0], v[1], v[2], v[3]));
        path_method!("bezierCurveTo", 6, |b, v| b.cubic_to((v[0], v[1]), (v[2], v[3]), v[4], v[5]));
        path_method!("rect", 4, |b, v| b.rect(v[0], v[1], v[2], v[3]));
        def.method("arcTo", 5, |s, c, a| {
            a.require(5, "CanvasRenderingContext2D.arcTo")?;
            let Some(v) = finite_args::<5>(&a)? else { return Ok(s.undefined()) };
            if v[4] < 0.0 {
                return Err(JsError::dom("IndexSizeError", format!("The radius provided ({}) is negative.", v[4])));
            }
            let t = c.state.borrow().transform;
            Builder { path: &mut c.path.borrow_mut(), t }.arc_to(v[0], v[1], v[2], v[3], v[4]);
            Ok(s.undefined())
        });
        def.method("arc", 5, |s, c, a| {
            a.require(5, "CanvasRenderingContext2D.arc")?;
            let Some(v) = finite_args::<5>(&a)? else { return Ok(s.undefined()) };
            if v[2] < 0.0 {
                return Err(JsError::dom("IndexSizeError", format!("The radius provided ({}) is negative.", v[2])));
            }
            let ccw = a.get(5).to_bool();
            let t = c.state.borrow().transform;
            Builder { path: &mut c.path.borrow_mut(), t }.ellipse(v[0], v[1], v[2], v[2], 0.0, v[3], v[4], ccw);
            Ok(s.undefined())
        });
        def.method("ellipse", 7, |s, c, a| {
            a.require(7, "CanvasRenderingContext2D.ellipse")?;
            let Some(v) = finite_args::<7>(&a)? else { return Ok(s.undefined()) };
            if v[2] < 0.0 || v[3] < 0.0 {
                let which = if v[2] < 0.0 { "major" } else { "minor" };
                let r = if v[2] < 0.0 { v[2] } else { v[3] };
                return Err(JsError::dom(
                    "IndexSizeError",
                    format!("The {which}-axis radius provided ({r}) is negative."),
                ));
            }
            let ccw = a.get(7).to_bool();
            let t = c.state.borrow().transform;
            Builder { path: &mut c.path.borrow_mut(), t }.ellipse(v[0], v[1], v[2], v[3], v[4], v[5], v[6], ccw);
            Ok(s.undefined())
        });
        def.method("roundRect", 4, |s, c, a| {
            a.require(4, "CanvasRenderingContext2D.roundRect")?;
            let radii = if a.get(4).is_undefined() { s.number(0.0) } else { a.get(4) };
            let radii = module_helper(s, c, "roundRectRadii", &[radii])?;
            let (Some(v), Some(radii)) = (finite_args::<4>(&a)?, radii.as_object()) else { return Ok(s.undefined()) };
            let mut r = [0.0; 8];
            for (i, slot) in r.iter_mut().enumerate() {
                *slot = radii.get_index(i as u32)?.to_number()?;
            }
            let t = c.state.borrow().transform;
            Builder { path: &mut c.path.borrow_mut(), t }.round_rect(v[0], v[1], v[2], v[3], r);
            Ok(s.undefined())
        });
        def.pure_method("isPointInPath", 2, |s, c, a| is_point_in(s, c, a, false));
        def.pure_method("isPointInStroke", 2, |s, c, a| is_point_in(s, c, a, true));

        // Drawing.
        def.method("fill", 0, |s, c, a| {
            if a.get(0).is_object() {
                let Some(ops) = path2d_arg(s, c, &a)? else {
                    return Err(JsError::Type(
                        "Failed to execute 'CanvasRenderingContext2D.fill': parameter 1 is not of type 'Path2D'.".into(),
                    ));
                };
                let evenodd = fill_rule(&a, 1, "CanvasRenderingContext2D.fill")?;
                let id = ops.get_atom("_id")?.to_number()? as u64;
                let len = ops.get_atom("length")?.to_number()? as u32;
                let transform = c.state.borrow().transform;
                {
                    let mut cache = c.path2d_cache.borrow_mut();
                    let hit = cache.as_ref().is_some_and(|(cid, clen, ct, _, _)| *cid == id && *clen == len && *ct == transform);
                    if !hit {
                        let mut path = Path::default();
                        replay(ops, &mut path, transform)?;
                        let cl = closed(&path.bez);
                        *cache = Some((id, len, transform, path.bez, Some(cl)));
                    } else if cache.as_ref().unwrap().4.is_none() {
                        let cl = closed(&cache.as_ref().unwrap().3);
                        cache.as_mut().unwrap().4 = Some(cl);
                    }
                }
                let cache = c.path2d_cache.borrow();
                let closed_path = cache.as_ref().unwrap().4.as_ref().unwrap();
                with_paint(s, c, true, |surface, paint, state| surface.fill(closed_path, evenodd, paint, &state.draw_state()))?;
                return Ok(s.undefined());
            }
            let evenodd = fill_rule(&a, 0, "CanvasRenderingContext2D.fill")?;
            let path = closed(&c.path.borrow().bez);
            with_paint(s, c, true, |surface, paint, state| surface.fill(&path, evenodd, paint, &state.draw_state()))?;
            Ok(s.undefined())
        });
        def.method("stroke", 0, |s, c, a| {
            if a.get(0).is_object() {
                let Some(ops) = path2d_arg(s, c, &a)? else {
                    return Err(JsError::Type(
                        "Failed to execute 'CanvasRenderingContext2D.stroke': parameter 1 is not of type 'Path2D'.".into(),
                    ));
                };
                let id = ops.get_atom("_id")?.to_number()? as u64;
                let len = ops.get_atom("length")?.to_number()? as u32;
                let transform = c.state.borrow().transform;
                {
                    let mut cache = c.path2d_cache.borrow_mut();
                    let hit = cache.as_ref().is_some_and(|(cid, clen, ct, _, _)| *cid == id && *clen == len && *ct == transform);
                    if !hit {
                        let mut path = Path::default();
                        replay(ops, &mut path, transform)?;
                        *cache = Some((id, len, transform, path.bez, None));
                    }
                }
                let cache = c.path2d_cache.borrow();
                let bez = &cache.as_ref().unwrap().3;
                with_paint(s, c, false, |surface, paint, state| {
                    surface.stroke(bez, &state.stroke(), paint, &state.draw_state())
                })?;
                return Ok(s.undefined());
            }
            let path = c.path.borrow();
            with_paint(s, c, false, |surface, paint, state| {
                surface.stroke(&path.bez, &state.stroke(), paint, &state.draw_state())
            })?;
            Ok(s.undefined())
        });
        def.method("clip", 0, |s, c, a| {
            let (path, next) = path_arg(s, c, &a, "CanvasRenderingContext2D.clip")?;
            let evenodd = fill_rule(&a, next, "CanvasRenderingContext2D.clip")?;
            let clip = ClipPath { path: closed(&path), evenodd };
            Rc::make_mut(&mut c.state.borrow_mut().clip).push(clip);
            Ok(s.undefined())
        });
        def.method("fillRect", 4, |s, c, a| {
            a.require(4, "CanvasRenderingContext2D.fillRect")?;
            let Some(v) = finite_args::<4>(&a)? else { return Ok(s.undefined()) };
            if v[2] == 0.0 || v[3] == 0.0 {
                return Ok(s.undefined());
            }
            let t = c.state.borrow().transform;
            {
                let mut path = c.scratch_path.borrow_mut();
                path.clear();
                Builder { path: &mut path, t }.rect(v[0], v[1], v[2], v[3]);
            }
            let path = c.scratch_path.borrow();
            with_paint(s, c, true, |surface, paint, state| surface.fill(&path.bez, false, paint, &state.draw_state()))?;
            if c.float16 {
                let state = c.state.borrow();
                if state.transform == Affine::IDENTITY
                    && state.clip.is_empty()
                    && state.filter_spec.is_none()
                    && state.composite == "source-over"
                {
                    if let Style::Color(ref css, _) = state.fill_style {
                        if let Some(parsed) = context_color(c, css) {
                            let (cw, ch) = {
                                let surf = c.surface.borrow();
                                (surf.width() as usize, surf.height() as usize)
                            };
                            let mut dst_fp = c.float_pixels.borrow_mut();
                            let buf = dst_fp.get_or_insert_with(|| vec![0.0f32; cw * ch * 4]);
                            if buf.len() != cw * ch * 4 {
                                buf.resize(cw * ch * 4, 0.0);
                            }
                            let (x0, x1) = (v[0].min(v[0] + v[2]).floor().max(0.0) as usize, v[0].max(v[0] + v[2]).ceil().min(cw as f64) as usize);
                            let (y0, y1) = (v[1].min(v[1] + v[3]).floor().max(0.0) as usize, v[1].max(v[1] + v[3]).ceil().min(ch as f64) as usize);
                            let src_a = (parsed.rgba[3] * (state.global_alpha as f32)).clamp(0.0, 1.0);
                            let [sr, sg, sb, _] = parsed.rgba;
                            for py in y0..y1 {
                                for px in x0..x1 {
                                    let idx = (py * cw + px) * 4;
                                    if src_a >= 1.0 {
                                        buf[idx] = sr;
                                        buf[idx + 1] = sg;
                                        buf[idx + 2] = sb;
                                        buf[idx + 3] = 1.0;
                                    } else if src_a > 0.0 {
                                        let dst_a = buf[idx + 3];
                                        let out_a = src_a + dst_a * (1.0 - src_a);
                                        if out_a > 0.0 {
                                            buf[idx] = (sr * src_a + buf[idx] * dst_a * (1.0 - src_a)) / out_a;
                                            buf[idx + 1] = (sg * src_a + buf[idx + 1] * dst_a * (1.0 - src_a)) / out_a;
                                            buf[idx + 2] = (sb * src_a + buf[idx + 2] * dst_a * (1.0 - src_a)) / out_a;
                                        }
                                        buf[idx + 3] = out_a;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Ok(s.undefined())
        });
        def.method("strokeRect", 4, |s, c, a| {
            a.require(4, "CanvasRenderingContext2D.strokeRect")?;
            let Some(v) = finite_args::<4>(&a)? else { return Ok(s.undefined()) };
            let t = c.state.borrow().transform;
            let mut path = Path::default();
            let mut b = Builder { path: &mut path, t };
            if v[2] == 0.0 && v[3] == 0.0 {
                return Ok(s.undefined());
            } else if v[2] == 0.0 || v[3] == 0.0 {
                // pyro: a closed subpath of the two corners, as Chromium strokes it (WPT
                // 2d.strokeRect.zero.4/5): joins at both ends, no caps.
                b.move_to(v[0], v[1]);
                b.line_to(v[0] + v[2], v[1] + v[3]);
                b.path.close();
            } else {
                b.rect(v[0], v[1], v[2], v[3]);
            }
            with_paint(s, c, false, |surface, paint, state| {
                surface.stroke(&path.bez, &state.stroke(), paint, &state.draw_state())
            })?;
            Ok(s.undefined())
        });
        def.method("clearRect", 4, |s, c, a| {
            a.require(4, "CanvasRenderingContext2D.clearRect")?;
            if let Some(v) = finite_args::<4>(&a)? {
                c.sync_size();
                let state = c.state.borrow();
                let rect = Rect::new(v[0], v[1], v[0] + v[2], v[1] + v[3]);
                c.surface.borrow_mut().clear_rect(rect, state.transform, &state.clip);
                c.notify_drawn();
            }
            Ok(s.undefined())
        });
        def.method("fillText", 3, |s, c, a| {
            draw_text(s, c, a, true)?;
            Ok(s.undefined())
        });
        def.method("strokeText", 3, |s, c, a| {
            draw_text(s, c, a, false)?;
            Ok(s.undefined())
        });
        def.method("drawImage", 3, draw_image);
        def.method("drawElementImage", 3, draw_element_image);
        // Focus rings are not drawn.
        def.method("setLineDash", 1, |s, c, a| {
            a.require(1, "CanvasRenderingContext2D.setLineDash")?;
            let mut dash = s.convert_sequence(
                a.get(0),
                "Failed to execute 'setLineDash' on 'CanvasRenderingContext2D'",
                |_s, v| v.to_number(),
            )?;
            if dash.iter().any(|v| !v.is_finite() || *v < 0.0) {
                return Ok(s.undefined());
            }
            if dash.len() % 2 == 1 {
                dash.extend_from_within(..);
            }
            c.state.borrow_mut().line_dash = dash;
            Ok(s.undefined())
        });
        def.pure_method("getLineDash", 0, |s, c, _a| {
            let values: Vec<Value<'_>> = c.state.borrow().line_dash.iter().map(|v| s.number(*v)).collect();
            Ok(s.array(&values)?.value())
        });

        // Styles.
        def.method("createLinearGradient", 4, |s, c, a| {
            let v = doubles::<4>(&a, "CanvasRenderingContext2D.createLinearGradient")?;
            gradient(s, c, "linear", &v)
        });
        def.method("createRadialGradient", 6, |s, c, a| {
            let v = doubles::<6>(&a, "CanvasRenderingContext2D.createRadialGradient")?;
            if v[2] < 0.0 || v[5] < 0.0 {
                let r = if v[2] < 0.0 { v[2] } else { v[5] };
                return Err(JsError::dom("IndexSizeError", format!("The radius provided ({r}) is negative.")));
            }
            gradient(s, c, "radial", &v)
        });
        def.method("createConicGradient", 3, |s, c, a| {
            let v = doubles::<3>(&a, "CanvasRenderingContext2D.createConicGradient")?;
            gradient(s, c, "conic", &v)
        });
        def.method("createPattern", 2, |s, c, a| {
            let what = "CanvasRenderingContext2D.createPattern";
            a.require(2, what)?;
            let source = image_source(s, &c.page, a.get(0), what, false, None, true, c.space, false)?;
            let repetition = if a.get(1).is_null() { String::new() } else { dom_string(a.get(1))? };
            let repetition = match repetition.as_str() {
                "" | "repeat" => "repeat",
                "repeat-x" => "repeat-x",
                "repeat-y" => "repeat-y",
                "no-repeat" => "no-repeat",
                other => {
                    return Err(JsError::dom(
                        "SyntaxError",
                        format!(
                        "The provided type ('{other}') is not one of 'repeat', 'no-repeat', 'repeat-x', or 'repeat-y'."
                    ),
                    ))
                }
            };
            let Some(source) = source else { return Ok(s.null()) };
            let space = c.pixel_space(source.space);
            let handle = handle_object(s, handle_in(source, space))?;
            module_helper(s, c, "pattern", &[s.string(repetition), handle.value()])
        });

        // Pixels.
        def.method("createImageData", 1, |s, c, a| {
            a.require(1, "CanvasRenderingContext2D.createImageData")?;
            if a.get(0).is_object() {
                let size = module_helper(s, c, "imageSize", &[a.get(0)])?;
                let Some(size) = size.as_object() else {
                    return Err(JsError::Type(
                        "Failed to execute 'createImageData' on 'CanvasRenderingContext2D': parameter 1 is not of type 'ImageData'."
                            .into(),
                    ));
                };
                let settings = s.object();
                settings.set_atom("colorSpace", size.get_index(2)?)?;
                settings.set_atom("pixelFormat", size.get_index(3)?)?;
                return module_helper(s, c, "imageData", &[size.get_index(0)?, size.get_index(1)?, settings.value()]);
            }
            a.require(2, "CanvasRenderingContext2D.createImageData")?;
            let (w, h) = (long(a.get(0))?, long(a.get(1))?);
            if w == 0 || h == 0 {
                return Err(JsError::dom(
                    "IndexSizeError",
                    format!("The source {} is 0.", if w == 0 { "width" } else { "height" }),
                ));
            }
            // ImageDataSettings with the context's color space when it names none.
            module_helper(
                s,
                c,
                "imageDataIn",
                &[s.number(w.abs() as f64), s.number(h.abs() as f64), a.get(2), s.string(c.space.name())],
            )
        });
        def.method("getImageData", 4, get_image_data);
        def.method("putImageData", 3, put_image_data);
    }
}

fn gradient<'s>(s: &Scope<'s>, c: &ContextData, kind: &str, args: &[f64]) -> JsResult<Value<'s>> {
    let values: Vec<Value<'_>> = args.iter().map(|v| s.number(*v)).collect();
    let array = s.array(&values)?;
    module_helper(s, c, "gradient", &[s.string(kind), array.value()])
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<CanvasRenderingContext2D>();
    register_worker(engine);
}

pub(crate) fn register_worker(engine: &pyro_js::Engine) {
    engine.register::<OffscreenCanvasRenderingContext2D>();
    engine.register::<PaintRenderingContext2D>();
}

// ---- Transfer and placeholders ----------------------------------------------

/// The last frame an `OffscreenCanvas` committed to its placeholder
/// `<canvas>` (HTML "update the rendering" of the offscreen canvas). Shared
/// between the thread drawing (a worker's, or the page's own) and the
/// page's, which paints it.
#[derive(Clone, Debug)]
enum GeometryOp {
    Draw {
        element: NodeId,
        transform: Vec<f64>,
        clip: Option<[f64; 4]>,
    },
    Update {
        element: NodeId,
        values: Option<Vec<f64>>,
        clip: Option<[f64; 4]>,
        preserve_order: bool,
    },
    Clear {
        element: NodeId,
    },
}

#[derive(Default)]
pub struct Placeholder {
    frame: Mutex<PlaceholderFrame>,
    owner: Option<(usize, NodeId)>,
    poster: Option<crate::page::RemotePoster>,
    grid_scale: Mutex<(f64, f64)>,
    pending_geometry: Mutex<Vec<GeometryOp>>,
    geometry_scheduled: std::sync::atomic::AtomicBool,
}

/// A committed frame, premultiplied; its straight-alpha rows are made once
/// per frame, when the page is painted.
#[derive(Clone, Default)]
pub(crate) struct PlaceholderFrame {
    bitmap: Option<Bitmap>,
    width: u32,
    height: u32,
    clean: bool,
    straight: Option<Arc<Vec<u8>>>,
}

impl PlaceholderFrame {
    /// A surface holding the frame (to encode it).
    fn surface(&self) -> Surface {
        let mut surface = Surface::new(self.width, self.height);
        if let Some(bitmap) = &self.bitmap {
            let rect = Rect::new(0.0, 0.0, f64::from(self.width), f64::from(self.height));
            surface.draw_image(bitmap, rect, rect, &State::new().draw_state());
        }
        surface
    }
}

impl Placeholder {
    fn frame(&self) -> std::sync::MutexGuard<'_, PlaceholderFrame> {
        self.frame.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn commit(&self, bitmap: Option<Bitmap>, width: u32, height: u32, clean: bool) {
        *self.frame() = PlaceholderFrame { bitmap, width, height, clean, straight: None };
    }

    fn queue_geometry(self: &Arc<Self>, op: GeometryOp) {
        self.pending_geometry.lock().unwrap_or_else(|e| e.into_inner()).push(op);
        if !self.geometry_scheduled.swap(true, std::sync::atomic::Ordering::AcqRel) {
            PENDING_GEOMETRY_PLACEHOLDERS.with(|pending| pending.borrow_mut().push(Arc::clone(self)));
        }
    }

    /// The frame's straight RGBA rows, `None` while it has no pixels.
    fn rgba(&self) -> Option<(u32, u32, Arc<Vec<u8>>)> {
        let mut frame = self.frame();
        let bitmap = frame.bitmap.as_ref()?;
        if frame.straight.is_none() {
            let mut data = bitmap.data_as_u8_slice().to_vec();
            pyro_canvas::unpremultiply(&mut data);
            frame.straight = Some(Arc::new(data));
        }
        Some((frame.width, frame.height, frame.straight.clone()?))
    }

    /// The frame's premultiplied RGBA rows, `None` while it has no pixels.
    fn premultiplied_rgba(&self) -> Option<(u32, u32, Arc<Vec<u8>>)> {
        let frame = self.frame();
        let bitmap = frame.bitmap.as_ref()?;
        Some((frame.width, frame.height, Arc::new(bitmap.data_as_u8_slice().to_vec())))
    }
}

fn drain_placeholder_geometry(owner_page_id: usize, canvas: NodeId, placeholder: Arc<Placeholder>) {
    placeholder.geometry_scheduled.store(false, std::sync::atomic::Ordering::Release);
    let ops = std::mem::take(&mut *placeholder.pending_geometry.lock().unwrap_or_else(|e| e.into_inner()));
    if ops.is_empty() {
        return;
    }
    let Some(page) = crate::html_in_canvas::find_owner_page(owner_page_id) else {
        return;
    };
    sync_placeholder_sizes(&page);
    let mut elements = Vec::new();
    for op in ops {
        let el = match op {
            GeometryOp::Draw { element, transform, clip } => {
                crate::html_in_canvas::apply_draw_geometry(&page, canvas, element, transform, clip);
                element
            }
            GeometryOp::Update { element, values, clip, preserve_order } => {
                let _ = crate::html_in_canvas::apply_geometry_update(&page, canvas, element, values, clip, preserve_order);
                element
            }
            GeometryOp::Clear { element } => {
                let _ = crate::html_in_canvas::clear_geometry(&page, canvas, element);
                element
            }
        };
        if !elements.contains(&el) {
            elements.push(el);
        }
    }
    crate::html_in_canvas::dispatch_geometry_update(&page, canvas, elements);
}

/// An offscreen context of this thread whose frames go to a placeholder.
pub(crate) struct FrameCommit {
    surface: Weak<RefCell<Surface>>,
    clean: Rc<Cell<bool>>,
    placeholder: Arc<Placeholder>,
    /// The surface's generation and size last committed.
    committed: Cell<Option<(u64, u32, u32, bool)>>,
}

/// After a task: each offscreen context drawing for a placeholder whose
/// bitmap changed commits it (the pixels are shared, not copied). Free on a
/// thread without one.
pub(crate) fn commit_frames(page: &PageDom) {
    let Ok(commits) = page.canvas_commits.try_borrow() else { return };
    if commits.is_empty() {
        drop(commits);
        flush_pending_geometry();
        sync_placeholder_sizes(page);
        return;
    }
    let mut gone = false;
    for commit in commits.iter() {
        let Some(surface) = commit.surface.upgrade() else {
            gone = true;
            continue;
        };
        let Ok(mut surface) = surface.try_borrow_mut() else { continue };
        surface.flush();
        let now = (surface.generation(), surface.width(), surface.height(), commit.clean.get());
        if commit.committed.get() != Some(now) {
            commit.committed.set(Some(now));
            commit.placeholder.commit(surface.snapshot(), now.1, now.2, now.3);
        }
    }
    drop(commits);
    if gone {
        page.canvas_commits.borrow_mut().retain(|c| c.surface.strong_count() > 0);
    }
    flush_pending_geometry();
    sync_placeholder_sizes(page);
}

fn flush_pending_geometry() {
    let pending = PENDING_GEOMETRY_PLACEHOLDERS.with(|p| std::mem::take(&mut *p.borrow_mut()));
    for placeholder in pending {
        if let (Some(poster), Some((owner_page_id, canvas))) = (&placeholder.poster, placeholder.owner) {
            let p = Arc::clone(&placeholder);
            poster(Box::new(move || drain_placeholder_geometry(owner_page_id, canvas, p)));
        }
    }
}

/// HTML "update the placeholder canvas" of an OffscreenCanvas resize: the committed frame's size
/// becomes the placeholder `<canvas>`'s `width` and `height` attributes, a task after the resize
/// (WPT offscreencanvas.resize). Free without a placeholder.
fn sync_placeholder_sizes(page: &PageDom) {
    let (resized, all): (Vec<(NodeId, u32, u32)>, Vec<(NodeId, Arc<Placeholder>)>) = {
        let Ok(list) = page.canvas_placeholders.try_borrow() else { return };
        let resized = list
            .iter()
            .filter_map(|(canvas, placeholder)| {
                let (w, h) = {
                    let frame = placeholder.frame();
                    (frame.width, frame.height)
                };
                (canvas_attr_size(page, *canvas) != (w, h)).then_some((*canvas, w, h))
            })
            .collect();
        let all = list.iter().map(|(c, p)| (*c, Arc::clone(p))).collect();
        (resized, all)
    };
    for (canvas, w, h) in resized {
        let (cw, ch) = canvas_attr_size(page, canvas);
        let mut dom = page.dom.borrow_mut();
        dom.set_canvas_placeholder_size(canvas, w, h);
        if cw != w {
            let _ = dom.set_attribute(canvas, "width", &w.to_string());
        }
        if ch != h {
            let _ = dom.set_attribute(canvas, "height", &h.to_string());
        }
    }
    for (canvas, placeholder) in all {
        *placeholder.grid_scale.lock().unwrap_or_else(|e| e.into_inner()) = crate::html_in_canvas::canvas_grid_scale(page, canvas);
    }
}

/// The `width` / `height` setters of an `HTMLCanvasElement` whose control was transferred to an
/// OffscreenCanvas throw InvalidStateError, even for the value it has (HTML: the IDL setters
/// check "placeholder canvas element"; the content attributes are not guarded).
pub(crate) fn ensure_not_placeholder(page: &PageDom, canvas: NodeId, attribute: &str) -> JsResult<()> {
    if placeholder_frame(page, canvas).is_some() {
        return Err(JsError::dom(
            "InvalidStateError",
            format!("Cannot resize canvas after call to transferControlToOffscreen(): the {attribute} cannot be set."),
        ));
    }
    Ok(())
}

/// The `<canvas>` whose control was transferred to the OffscreenCanvas `placeholder` belongs to.
fn canvas_of_placeholder(page: &PageDom, placeholder: &Arc<Placeholder>) -> Option<NodeId> {
    page.canvas_placeholders.borrow().iter().find(|(_, p)| Arc::ptr_eq(p, placeholder)).map(|(canvas, _)| *canvas)
}

/// The frame shown on `canvas` if its control was transferred.
fn placeholder_frame(page: &PageDom, canvas: NodeId) -> Option<PlaceholderFrame> {
    let list = page.canvas_placeholders.borrow();
    if list.is_empty() {
        return None;
    }
    list.iter().find(|(id, _)| *id == canvas).map(|(_, p)| p.frame().clone())
}

thread_local! {
    static PLACEHOLDER_HANDED: RefCell<Option<Arc<Placeholder>>> = const { RefCell::new(None) };
    static PENDING_GEOMETRY_PLACEHOLDERS: RefCell<Vec<Arc<Placeholder>>> = const { RefCell::new(Vec::new()) };
}

/// A JS value holding `placeholder` (canvas2d.js keeps it private on the
/// OffscreenCanvas), as [`handle_object`] holds pixels.
fn placeholder_object<'s>(s: &Scope<'s>, placeholder: Arc<Placeholder>) -> JsResult<Value<'s>> {
    Ok(s.function("", move |s, _this, _a| {
        PLACEHOLDER_HANDED.with(|h| *h.borrow_mut() = Some(placeholder.clone()));
        Ok(s.undefined())
    })?
    .value())
}

fn placeholder_of(v: Value<'_>) -> JsResult<Option<Arc<Placeholder>>> {
    let Some(f) = v.as_object().filter(|_| v.is_function()) else { return Ok(None) };
    PLACEHOLDER_HANDED.with(|h| h.borrow_mut().take());
    f.call(None, &[])?;
    Ok(PLACEHOLDER_HANDED.with(|h| h.borrow_mut().take()))
}

/// `HTMLCanvasElement.transferControlToOffscreen()`: an OffscreenCanvas of
/// the canvas's size whose committed frames the canvas shows.
pub(crate) fn transfer_control_to_offscreen<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    canvas: NodeId,
) -> JsResult<Value<'s>> {
    if element_context(s, page, canvas)?.is_some() {
        return Err(JsError::dom(
            "InvalidStateError",
            "Failed to execute 'transferControlToOffscreen' on 'HTMLCanvasElement': Cannot transfer control from a canvas that has a rendering context.",
        ));
    }
    if placeholder_frame(page, canvas).is_some() {
        return Err(JsError::dom(
            "InvalidStateError",
            "Failed to execute 'transferControlToOffscreen' on 'HTMLCanvasElement': Cannot transfer control from a canvas for more than one time.",
        ));
    }
    let (w, h) = canvas_size(page, canvas);
    crate::html_in_canvas::register_owner_page(page);
    let placeholder = Arc::new(Placeholder {
        frame: Mutex::new(PlaceholderFrame { width: w, height: h, clean: true, ..Default::default() }),
        owner: Some(crate::html_in_canvas::owner_key(page, canvas)),
        poster: page.remote_poster(),
        grid_scale: Mutex::new(crate::html_in_canvas::canvas_grid_scale(page, canvas)),
        pending_geometry: Mutex::new(Vec::new()),
        geometry_scheduled: std::sync::atomic::AtomicBool::new(false),
    });
    page.canvas_placeholders.borrow_mut().push((canvas, placeholder.clone()));
    page.dom.borrow_mut().set_canvas_placeholder_size(canvas, w, h);
    page.canvas_used.set(true);
    let handle = placeholder_object(s, placeholder)?;
    // "transferControlToOffscreen" steps: the OffscreenCanvas inherits the canvas's language and direction.
    let lang = page.dom.try_borrow().ok().and_then(|dom| dom.language(canvas).ok().flatten()).unwrap_or_default();
    let rtl = element_is_rtl(page, canvas);
    MODULE.helper(
        s,
        page,
        "offscreenOf",
        &[s.number(f64::from(w)), s.number(f64::from(h)), handle, s.string(&lang), s.boolean(rtl)],
    )
}

/// An `ImageBitmap` or `OffscreenCanvas` on its way to another realm or
/// thread (StructuredSerialize, or its transfer).
#[derive(Clone)]
pub(crate) enum CanvasObject {
    Bitmap {
        pixmap: Option<Bitmap>,
        width: u32,
        height: u32,
        space: Space,
        display_p3: Option<Bitmap>,
        float_pixels: Option<Arc<Vec<f32>>>,
    },
    Offscreen { width: f64, height: f64, placeholder: Option<Arc<Placeholder>>, lang: String, rtl: bool },
    ElementImage {
        width: f64,
        height: f64,
        paint_width: f64,
        paint_height: f64,
        offset_x: f64,
        offset_y: f64,
        pixels: Option<(u32, u32, Arc<Vec<u8>>)>,
        taints: bool,
        blend_mode: Option<String>,
        scene: Option<Arc<dyn pyro_dom::geometry::ElementScene>>,
        owner: (usize, NodeId),
        element: NodeId,
    },
}

/// The [`CanvasObject`] of `value` if it is an ImageBitmap (or, being
/// transferred, an OffscreenCanvas or ElementImage) of `s`'s realm. DataCloneError for a
/// detached one or a bitmap that is not origin-clean; InvalidStateError for
/// an OffscreenCanvas with a context. A realm that never made a canvas
/// value costs one lookup.
pub(crate) fn canvas_object_of(s: &Scope<'_>, value: Value<'_>, transfer: bool) -> JsResult<Option<CanvasObject>> {
    if !value.is_object() {
        return Ok(None);
    }
    if let Some(image) = s.unwrap::<crate::html_in_canvas::ElementImageClass>(value) {
        if !transfer {
            return Err(JsError::dom("DataCloneError", "ElementImage cannot be cloned, only transferred."));
        }
        if image.closed.get() {
            return Err(JsError::dom("DataCloneError", "Cannot transfer a closed ElementImage."));
        }
        return Ok(Some(CanvasObject::ElementImage {
            width: image.width,
            height: image.height,
            paint_width: image.paint_width,
            paint_height: image.paint_height,
            offset_x: image.offset_x,
            offset_y: image.offset_y,
            pixels: image.pixels.clone(),
            taints: image.taints,
            blend_mode: image.blend_mode.clone(),
            scene: image.scene.clone(),
            owner: image.owner,
            element: image.element,
        }));
    }
    let page = crate::target::page_of(s)?;
    let Some(module) = MODULE.existing(s, &page)? else { return Ok(None) };
    let describe = module.get("describeTransferable")?;
    let describe = describe.as_object().ok_or(JsError::ContextDestroyed)?;
    let parts = describe.call(None, &[value, s.boolean(transfer)])?;
    let Some(parts) = parts.as_object().filter(|_| parts.is_array()) else { return Ok(None) };
    if parts.get_index(0)?.to_number()? == 0.0 {
        let handle =
            handle_of(parts.get_index(1)?)?.ok_or_else(|| JsError::dom("DataCloneError", "Invalid ImageBitmap"))?;
        if !handle.clean {
            return Err(JsError::dom("DataCloneError", "An ImageBitmap that is not origin-clean could not be cloned."));
        }
        return Ok(Some(CanvasObject::Bitmap {
            pixmap: handle.pixmap,
            width: handle.width,
            height: handle.height,
            space: handle.space,
            display_p3: handle.display_p3,
            float_pixels: handle.float_pixels,
        }));
    }
    Ok(Some(CanvasObject::Offscreen {
        width: parts.get_index(1)?.to_number()?,
        height: parts.get_index(2)?.to_number()?,
        placeholder: placeholder_of(parts.get_index(3)?)?,
        lang: if parts.get_index(4)?.is_string() { parts.get_index(4)?.to_string()? } else { String::new() },
        rtl: parts.get_index(5)?.to_bool(),
    }))
}

/// Detaches a transferred ImageBitmap or OffscreenCanvas of `s`'s realm;
/// false when `value` is neither.
pub(crate) fn detach_canvas_object(s: &Scope<'_>, value: Value<'_>) -> JsResult<bool> {
    if let Some(image) = s.unwrap::<crate::html_in_canvas::ElementImageClass>(value) {
        image.closed.set(true);
        return Ok(true);
    }
    let page = crate::target::page_of(s)?;
    let Some(module) = MODULE.existing(s, &page)? else { return Ok(false) };
    let detach = module.get("detachTransferable")?;
    let detach = detach.as_object().ok_or(JsError::ContextDestroyed)?;
    Ok(detach.call(None, &[value])?.to_bool())
}

/// The ImageBitmap or OffscreenCanvas of `object` in `s`'s realm.
pub(crate) fn make_canvas_object<'s>(s: &Scope<'s>, object: &CanvasObject) -> JsResult<Value<'s>> {
    let page = crate::target::page_of(s)?;
    page.canvas_used.set(true);
    match object {
        CanvasObject::Bitmap { pixmap, width, height, space, display_p3, float_pixels } => {
            let handle = ImageHandle {
                pixmap: pixmap.clone(),
                width: *width,
                height: *height,
                clean: true,
                space: *space,
                display_p3: display_p3.clone(),
                unoriented: None,
                float_pixels: float_pixels.clone(),
                svg_bytes: None,
            };
            let made = bitmap_triple(s, handle)?;
            MODULE.helper(s, &page, "bitmapOf", &[made])
        }
        CanvasObject::Offscreen { width, height, placeholder, lang, rtl } => {
            let handle = match placeholder {
                Some(p) => placeholder_object(s, p.clone())?,
                None => s.null(),
            };
            MODULE.helper(s, &page, "offscreenOf", &[s.number(*width), s.number(*height), handle, s.string(lang), s.boolean(*rtl)])
        }
        CanvasObject::ElementImage { width, height, paint_width, paint_height, offset_x, offset_y, pixels, taints, blend_mode, scene, owner, element } => {
            let snapshot = crate::html_in_canvas::ElementSnapshot {
                width: *width,
                height: *height,
                paint_width: *paint_width,
                paint_height: *paint_height,
                offset_x: *offset_x,
                offset_y: *offset_y,
                pixels: pixels.clone(),
                taints: *taints,
                blend_mode: blend_mode.clone(),
                scene: scene.clone(),
                closed: Cell::new(false),
                owner: *owner,
                element: *element,
            };
            Ok(s.wrap::<crate::html_in_canvas::ElementImageClass>(snapshot, None)?.value())
        }
    }
}

/// A canvas bitmap for rendering: its element, size and straight RGBA rows.
pub type CanvasBitmap = (NodeId, u32, u32, Arc<Vec<u8>>);

impl PageDom {
    /// `space`: the color space the bitmap's values are in ([`ContextData::pixel_space`] of sRGB:
    /// the context's, none for a float16 canvas, which keeps the values it is given).
    pub(crate) fn register_canvas(&self, canvas: NodeId, surface: Weak<RefCell<Surface>>, space: Space, clean: Rc<Cell<bool>>) {
        let mut list = self.canvas_surfaces.borrow_mut();
        list.retain(|(_, s, _, _, _)| s.strong_count() > 0);
        list.push((canvas, surface, space, clean, RefCell::new(None)));
    }

    /// Whether the 2D surface of `canvas` has a bitmap (something was drawn on it or written to it): reading a
    /// canvas nothing was drawn on allocates none. A canvas with an offscreen placeholder shows its commits.
    pub(crate) fn canvas_has_pixels(&self, canvas: NodeId) -> bool {
        if self.webgl_drawn_canvases.borrow().contains(&canvas) {
            return true;
        }
        if self.canvas_placeholders.borrow().iter().any(|(c, _)| *c == canvas) {
            return true;
        }
        self.canvas_surfaces.borrow().iter().any(|(c, surface, _, _, _)| {
            *c == canvas && surface.upgrade().is_some_and(|s| s.try_borrow().is_ok_and(|s| s.is_allocated()))
        })
    }

    pub(crate) fn is_canvas_tainted(&self, canvas: NodeId) -> bool {
        self.canvas_clean_flags.borrow().get(&canvas).is_some_and(|c| !c.get())
    }

    /// The bitmaps of this document's canvases that were drawn on, for
    /// painting them (a screenshot), in sRGB: a canvas of another color space
    /// (`colorSpace: "display-p3"`) shows its values converted, as Chromium
    /// does (WPT css/filter-effects `fecolormatrix-display-p3`). Empty, at the
    /// cost of a borrow, on a page that never made a 2D context.
    pub fn canvas_bitmaps(&self) -> Vec<CanvasBitmap> {
        self.canvas_bitmaps_filtered(false)
    }

    /// Origin-clean canvas bitmaps only (HTML-in-Canvas privacy: tainted nested canvases are not drawn).
    pub(crate) fn clean_canvas_bitmaps(&self) -> Vec<CanvasBitmap> {
        self.canvas_bitmaps_filtered(true)
    }

    /// Canvas elements whose 2D context is not origin-clean.
    pub(crate) fn tainted_canvases(&self) -> Vec<NodeId> {
        self.canvas_surfaces
            .borrow()
            .iter()
            .filter_map(|(canvas, surface, _, clean, _)| {
                (surface.strong_count() > 0 && !clean.get()).then_some(*canvas)
            })
            .collect()
    }

    fn canvas_bitmaps_filtered(&self, clean_only: bool) -> Vec<CanvasBitmap> {
        let list = self.canvas_surfaces.borrow();
        let mut out = Vec::new();
        for (canvas, surface, space, clean, converted) in list.iter() {
            if clean_only && !clean.get() {
                continue;
            }
            let Some(surface) = surface.upgrade() else {
                converted.borrow_mut().take();
                continue;
            };
            let mut surface = surface.borrow_mut();
            let (w, h) = canvas_size(self, *canvas);
            if (surface.width(), surface.height()) != (w, h) || !surface.is_allocated() {
                continue;
            }
            if let Some(mut rgba) = surface.straight_rgba() {
                if *space != Space::Srgb {
                    // (Converted once per drawn bitmap: the same rows, the same `Arc`, which the
                    // renderer keeps its image for. The source is held weakly: its pixels go
                    // when the surface draws again, its allocation keeps its address unique.)
                    let mut converted = converted.borrow_mut();
                    rgba = match &*converted {
                        Some((source, srgb)) if std::ptr::eq(source.as_ptr(), Arc::as_ptr(&rgba)) => srgb.clone(),
                        _ => {
                            let mut srgb = rgba.as_ref().clone();
                            pyro_dom::canvas_color::convert_pixels(&mut srgb, *space, Space::Srgb);
                            let srgb = Arc::new(srgb);
                            *converted = Some((Arc::downgrade(&rgba), srgb.clone()));
                            srgb
                        }
                    };
                }
                out.push((*canvas, w, h, rgba));
            }
        }
        drop(list);
        // Canvases whose control went offscreen show the committed frame.
        for (canvas, placeholder) in self.canvas_placeholders.borrow().iter() {
            if let Some((w, h, rgba)) = placeholder.rgba() {
                out.push((*canvas, w, h, rgba));
            }
        }
        // WebGL canvases that presented a default drawing buffer.
        for (canvas, (w, h, rgba)) in self.webgl_bitmaps.borrow().iter() {
            out.push((*canvas, *w, *h, rgba.clone()));
        }
        out
    }

    /// Like [`Self::canvas_bitmaps`], but returns `(node, w, h, rgba, premultiplied)` so sRGB
    /// `<canvas content=drawable>` bitmaps avoid a lossy premul -> straight -> premul 1/255
    /// roundtrip when compositing HTML-in-Canvas ink overflow onto the page.
    pub fn canvas_bitmaps_for_render(&self) -> Vec<(NodeId, u32, u32, Arc<Vec<u8>>, bool)> {
        let list = self.canvas_surfaces.borrow();
        let mut out = Vec::new();
        for (canvas, surface, space, _, converted) in list.iter() {
            let Some(surface) = surface.upgrade() else {
                converted.borrow_mut().take();
                continue;
            };
            let mut surface = surface.borrow_mut();
            let (w, h) = canvas_size(self, *canvas);
            if (surface.width(), surface.height()) != (w, h) || !surface.is_allocated() {
                continue;
            }
            let drawable = self.dom.try_borrow().is_ok_and(|dom| crate::html_in_canvas::is_drawable_canvas(&dom, *canvas));
            if drawable && *space == Space::Srgb {
                if let Some(rgba) = surface.premultiplied_rgba() {
                    out.push((*canvas, w, h, rgba, true));
                }
            } else if let Some(mut rgba) = surface.straight_rgba() {
                if *space != Space::Srgb {
                    let mut converted = converted.borrow_mut();
                    rgba = match &*converted {
                        Some((source, srgb)) if std::ptr::eq(source.as_ptr(), Arc::as_ptr(&rgba)) => srgb.clone(),
                        _ => {
                            let mut srgb = rgba.as_ref().clone();
                            pyro_dom::canvas_color::convert_pixels(&mut srgb, *space, Space::Srgb);
                            let srgb = Arc::new(srgb);
                            *converted = Some((Arc::downgrade(&rgba), srgb.clone()));
                            srgb
                        }
                    };
                }
                out.push((*canvas, w, h, rgba, false));
            }
        }
        drop(list);
        for (canvas, placeholder) in self.canvas_placeholders.borrow().iter() {
            let drawable = self.dom.try_borrow().is_ok_and(|dom| crate::html_in_canvas::is_drawable_canvas(&dom, *canvas));
            if drawable {
                if let Some((w, h, rgba)) = placeholder.premultiplied_rgba() {
                    out.push((*canvas, w, h, rgba, true));
                }
            } else if let Some((w, h, rgba)) = placeholder.rgba() {
                out.push((*canvas, w, h, rgba, false));
            }
        }
        // WebGL canvases that presented a default drawing buffer.
        for (canvas, (w, h, rgba)) in self.webgl_bitmaps.borrow().iter() {
            out.push((*canvas, *w, *h, rgba.clone(), false));
        }
        out
    }
}

/// This module's part of [`crate::thread_state::reset_thread`]: what of its
/// per-thread state still holds something, if any does.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    if HANDED.with(|h| h.borrow().is_some()) {
        return Some("canvas::HANDED");
    }
    PLACEHOLDER_HANDED.with(|h| h.borrow().is_some()).then_some("canvas::PLACEHOLDER_HANDED")
}
