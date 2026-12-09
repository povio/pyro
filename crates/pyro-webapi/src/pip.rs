//! Picture-in-Picture (https://w3c.github.io/picture-in-picture/): `HTMLVideoElement.requestPictureInPicture()`,
//! `disablePictureInPicture`, `Document.pictureInPictureEnabled` / `pictureInPictureElement` /
//! `exitPictureInPicture()`, `PictureInPictureWindow`, `PictureInPictureEvent`, and the `:picture-in-picture`
//! state. The state machine is in pip.js (made on a realm's first use); this file wires it to the members, and
//! gives it what only the engine has: the video's readiness and size, the window's transient activation, the
//! permissions policy and the element's DOM state.
//!
//! The same module serves Document Picture-in-Picture (https://wicg.github.io/document-picture-in-picture/):
//! `documentPictureInPicture.requestWindow()` opens a popup of the opener (`popup::open_document_pip`), which
//! shares the opener's user activation (`PageDom::link_document_pip`).
//!
//! pyro has no window system to float a video in: like headless Chrome, a request made with a user gesture by a
//! video that has a picture succeeds, and the page sees the document's state change.

use std::rc::Rc;

use pyro_dom::NodeId;
use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Scope, Value};

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::node::NodeData;
use crate::page::PageDom;
use crate::window::WindowHost;

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpPip",
    source: include_str!("pip.js"),
    url: "pyro://internal/pip.js",
    natives: Some(natives),
};

/// `PictureInPictureWindow`, `PictureInPictureEvent` and (secure contexts only, `crate::secure_context`) the
/// Document Picture-in-Picture interfaces on a window global.
pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    lazy_globals!(
        def,
        MODULE,
        "PictureInPictureWindow",
        "PictureInPictureEvent",
        "DocumentPictureInPicture",
        "DocumentPictureInPictureEvent"
    );
    // `[SecureContext] readonly attribute DocumentPictureInPicture documentPictureInPicture`: the realm's one object.
    def.global_getter("documentPictureInPicture", |s, w| MODULE.module(s, WindowHost::page(w))?.get_atom("documentPictureInPicture"));
}

/// The members of `HTMLVideoElement`.
pub(crate) fn define_video(def: &mut ClassDef<crate::html::HtmlVideoElement>) {
    // (`promise_method`: a call on anything but a video rejects instead of throwing.)
    def.promise_method("requestPictureInPicture", 0, |s, n, _a| {
        let element = crate::node::node_value(s, n.page(), Some(n.id))?;
        MODULE.helper(s, n.page(), "request", &[element])
    });
    def.accessor(
        "onenterpictureinpicture",
        |s, n| crate::target::event_handler(s, &n.target, "enterpictureinpicture"),
        |s, n, v| crate::target::set_event_handler(s, &n.target, "enterpictureinpicture", v),
    );
    def.accessor(
        "onleavepictureinpicture",
        |s, n| crate::target::event_handler(s, &n.target, "leavepictureinpicture"),
        |s, n, v| crate::target::set_event_handler(s, &n.target, "leavepictureinpicture", v),
    );
}

/// `Document.pictureInPictureEnabled`: the document is the active one of a browsing context and its permissions
/// policy allows `picture-in-picture` (a document without a browsing context has no Picture-in-Picture).
pub(crate) fn enabled(n: &NodeData) -> bool {
    let page = n.page();
    n.id == page.document()
        && page.dom.borrow().is_in_active_document(n.id)
        && crate::permissions_policy::feature_allowed(page, "picture-in-picture")
}

/// `DocumentOrShadowRoot.pictureInPictureElement`: the document's Picture-in-Picture element retargeted
/// against `root` (the document or a shadow root), or null when it is not in that tree (a video removed from the
/// document stays in Picture-in-Picture, but is no longer anyone's `pictureInPictureElement`).
pub(crate) fn element_for<'s>(s: &Scope<'s>, page: &Rc<PageDom>, root: NodeId) -> JsResult<Value<'s>> {
    let found = {
        let dom = page.dom.borrow();
        if root != page.document() && !dom.is_connected(root).unwrap_or(false) {
            return Ok(s.null());
        }
        let Some(el) = dom.picture_in_picture_element(page.document()) else { return Ok(s.null()) };
        dom.retarget_node(el, root).filter(|&c| {
            let Ok(top) = dom.root_node(c, false) else { return false };
            // A video need not be in the document to be in Picture-in-Picture (WPT picture-in-picture
            // `enter-picture-in-picture`: `new` videos, never inserted): the document answers for what is in
            // no shadow tree, as Chrome does; a shadow root only for what is in it.
            top == root || (root == page.document() && !dom.is_shadow_root(top).unwrap_or(true) && dom.node_document(c).is_ok_and(|d| d == root))
        })
    };
    match found {
        Some(id) => crate::node::node_value(s, page, Some(id)),
        None => Ok(s.null()),
    }
}

/// `Document.exitPictureInPicture()`.
pub(crate) fn exit<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    let page = n.page();
    MODULE.helper(s, page, "exit", &[s.boolean(n.id == page.document())])
}

/// Whether `node` is the document's Picture-in-Picture element: a video in Picture-in-Picture keeps playing when
/// it is removed from the document (the HTML removing steps do not pause it).
pub(crate) fn is_element(page: &PageDom, node: NodeId) -> bool {
    page.dom.borrow().picture_in_picture_element(page.document()) == Some(node)
}

/// The `disablepictureinpicture` attribute of `node` changed: the element in Picture-in-Picture leaves when it
/// is set.
pub(crate) fn attribute_changed(page: &Rc<PageDom>, node: NodeId) {
    if !is_element(page, node) {
        return;
    }
    let Some(realm) = page.main_world_realm() else { return };
    let Ok(s) = realm.scope() else { return };
    let done = crate::node::node_value(&s, page, Some(node)).and_then(|element| MODULE.helper(&s, page, "attributeChanged", &[element]));
    if let Err(error) = done {
        s.report_exception(&error);
    }
}

/// Exits Picture-in-Picture when the document is unloaded (Picture-in-Picture § 5.1).
pub(crate) fn unload_document(page: &Rc<PageDom>) {
    if page.dom.borrow().picture_in_picture_element(page.document()).is_none() {
        return;
    }
    let Some(realm) = page.main_world_realm() else { return };
    let Ok(s) = realm.scope() else { return };
    if let Err(error) = MODULE.helper(&s, page, "unload", &[]) {
        s.report_exception(&error);
    }
}

fn node_of<'s>(s: &Scope<'s>, value: Value<'s>) -> JsResult<impl std::ops::Deref<Target = NodeData> + 's> {
    s.unwrap::<crate::node::Node>(value).ok_or_else(|| JsError::Type("The provided value is not of type 'HTMLVideoElement'.".into()))
}

/// `native.fire(target, event)` of pip.js: dispatches `event` (an `Event` made in
/// the module) as a trusted one, at a node or at an `EventTarget` the module made.
pub(crate) fn fire<'s>(s: &Scope<'s>, a: &pyro_js::Args<'s>) -> JsResult<Value<'s>> {
    let event = s.unwrap::<crate::event::Event>(a.get(1)).ok_or(JsError::ContextDestroyed)?.clone();
    event.state.borrow_mut().is_trusted = true;
    if let Some(n) = s.unwrap::<crate::node::Node>(a.get(0)) {
        let page = n.page().clone();
        if let Some(key) = crate::input::key_of(&page, n.id) {
            crate::target::fire(&page, key, &event);
        }
    } else {
        let target = s.unwrap::<crate::target::EventTarget>(a.get(0)).ok_or(JsError::ContextDestroyed)?;
        crate::target::fire(&target.page, target.key, &event);
    }
    Ok(s.undefined())
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    crate::video_decoder::install_queue_tasks(s, &native)?;
    // [readyState, has a video track, videoWidth, videoHeight] of a video.
    native.set_atom(
        "info",
        s.function("info", |s, _, a| {
            let n = node_of(s, a.get(0))?;
            let (ready, video, width, height) = crate::media::pip_info(&n);
            let info = s.array(&[s.number(f64::from(ready)), s.boolean(video), s.number(f64::from(width)), s.number(f64::from(height))])?;
            Ok(info.value())
        })?
        .value(),
    )?;
    native.set_atom(
        "policy",
        s.function("policy", |s, _, a| {
            let n = node_of(s, a.get(0))?;
            Ok(s.boolean(crate::permissions_policy::check_feature(s, n.page(), "picture-in-picture")))
        })?
        .value(),
    )?;
    native.set_atom(
        "activation",
        s.function("activation", |s, _, a| {
            let n = node_of(s, a.get(0))?;
            Ok(s.boolean(n.page().has_transient_activation()))
        })?
        .value(),
    )?;
    native.set_atom(
        "consume",
        s.function("consume", |s, _, a| {
            let n = node_of(s, a.get(0))?;
            n.page().consume_transient_activation();
            Ok(s.undefined())
        })?
        .value(),
    )?;
    native.set_atom(
        "flag",
        s.function("flag", |s, _, a| {
            let n = node_of(s, a.get(0))?;
            let _ = n.page().dom.borrow_mut().set_picture_in_picture(n.id, a.get(1).to_bool());
            Ok(s.undefined())
        })?
        .value(),
    )?;
    // Document Picture-in-Picture: this window may open one (a top-level window that is not itself one).
    native.set_atom(
        "topLevel",
        s.function("topLevel", |s, _, _| {
            let page = crate::target::page_of(s)?;
            Ok(s.boolean(matches!(page.container(), crate::page::FrameContainer::Top) && !page.is_document_pip()))
        })?
        .value(),
    )?;
    native.set_atom(
        "takeActivation",
        s.function("takeActivation", |s, _, _| {
            let page = crate::target::page_of(s)?;
            let active = page.has_transient_activation();
            if active {
                page.consume_transient_activation();
            }
            Ok(s.boolean(active))
        })?
        .value(),
    )?;
    // The opener's WindowProxy for a new Picture-in-Picture window of the requested size (0: the browser's).
    native.set_atom(
        "open",
        s.function("open", |s, _, a| {
            let page = crate::target::page_of(s)?;
            let size = |v: Value<'_>| v.to_number().map(|n| if n.is_finite() && n > 0.0 { n.min(f64::from(u32::MAX)) as u32 } else { 0 });
            crate::popup::open_document_pip(s, &page, size(a.get(0))?, size(a.get(1))?)
        })?
        .value(),
    )?;
    // A trusted event at a node or at an EventTarget made in pip.js.
    native.set_atom("fire", s.function("fire", |s, _, a| fire(s, &a))?.value())?;
    Ok(native)
}
