//! Document/window lifecycle events driven by the loader (pyro-browser).

use std::rc::Rc;

use pyro_dom::NodeId;
use pyro_js::{JsError, JsException, JsResult, Persistent, RealmId, Scope, Value};

use crate::event::{EventCore, EventData, EventInterface};
use crate::page::PageDom;
use crate::target::{fire, fire_with_target_override};

/// Sets `document.readyState` and fires `readystatechange` when it changes.
pub fn set_ready_state(page: &Rc<PageDom>, doc: NodeId, state: &'static str) {
    if page.ready_state(doc) == state {
        return;
    }
    page.set_ready_state(doc, state);
    if doc == page.document() {
        match state {
            "interactive" => page.note_timing(|t| &mut t.dom_interactive),
            "complete" => page.note_timing(|t| &mut t.dom_complete),
            _ => {}
        }
    }
    crate::input::fire_simple(page, doc, "readystatechange", false, false);
}

/// readyState=interactive, then `DOMContentLoaded` (bubbles to window).
pub fn dom_content_loaded(page: &Rc<PageDom>, doc: NodeId) {
    set_ready_state(page, doc, "interactive");
    flush_autofocus(page, doc);
    // pyro: the faces the styles use start loading (`document.fonts`, early measurements).
    page.start_font_loads();
    page.note_timing(|t| &mut t.dom_content_loaded_start);
    crate::input::fire_simple(page, doc, "DOMContentLoaded", true, false);
    page.note_timing(|t| &mut t.dom_content_loaded_end);
}

/// After parsing: the autofocus elements the parser inserted are flushed at the next rendering
/// update (HTML "flush autofocus candidates"), which the page may not have asked for yet.
fn flush_autofocus(page: &Rc<PageDom>, _doc: NodeId) {
    if page.dom.borrow().has_autofocus_insertions() {
        request_top_level_frames(page);
    }
}

/// A script-blocking style sheet is gone: the rendering update that skipped flushing the
/// autofocus candidates while it was pending must be followed by one that flushes them.
pub fn autofocus_unblocked(page: &Rc<PageDom>) {
    if !page.autofocus_processed.get() && (!page.autofocus_candidates.borrow().is_empty() || page.dom.borrow().has_autofocus_insertions()) {
        request_top_level_frames(page);
    }
}

/// Asks for a rendering update of the top-level page(s) sharing `page`'s DOM, whose flush
/// handles the autofocus candidates: a child frame's candidates join its top-level
/// document's, whose page may be idle (no animation frame of its own pending).
pub(crate) fn request_top_level_frames(page: &Rc<PageDom>) {
    if !page.is_nested_frame() {
        if let Some(hooks) = page.hooks() {
            hooks.request_animation_frame();
        }
        return;
    }
    let Some(realm) = page.main_world_realm() else { return };
    if realm.is_deferred() {
        return;
    }
    let Ok(scope) = realm.scope() else { return };
    for sibling in page.sibling_realms(&scope) {
        if sibling.is_deferred() {
            continue;
        }
        let Ok(s) = sibling.scope() else { continue };
        let Ok(other) = crate::target::page_of(&s) else { continue };
        if Rc::ptr_eq(&other.dom, &page.dom) && !other.is_nested_frame() && !other.is_disposed() {
            if let Some(hooks) = other.hooks() {
                hooks.request_animation_frame();
            }
        }
    }
}

/// The page whose top-level document's autofocus candidates `el` joins: its own document's
/// when that is a top-level one, the top-level `page`'s for a child frame of the same origin,
/// none in a cross-origin frame or a document without a browsing context.
fn autofocus_top_page(page: &Rc<PageDom>, el: NodeId) -> Option<Rc<PageDom>> {
    let doc = page.dom.borrow().node_document(el).ok()?;
    autofocus_top_page_of(page, doc)
}

/// [`autofocus_top_page`] for the document `doc` itself.
fn autofocus_top_page_of(page: &Rc<PageDom>, doc: NodeId) -> Option<Rc<PageDom>> {
    let owner = crate::custom::document_page(page, doc)?;
    if !owner.is_nested_frame() {
        return Some(owner);
    }
    (!page.is_nested_frame()
        && (owner.origin_key() == page.origin_key()
            || crate::permissions_policy::feature_delegated(&owner, "focus-without-user-activation")))
        .then(|| page.clone())
}

/// The last of HTML's dialog focusing steps: the dialog's top-level document (when same origin)
/// empties its autofocus candidates and has its autofocus processed.
pub(crate) fn dialog_processed_autofocus(page: &Rc<PageDom>, dialog: NodeId) {
    // Candidates already inserted are among those emptied (a child frame's page leaves its
    // insertions to the top-level page's flush).
    if !page.is_nested_frame() {
        collect_autofocus_candidates(page);
    }
    if let Some(top) = autofocus_top_page(page, dialog) {
        top.autofocus_candidates.borrow_mut().clear();
        top.autofocus_processed.set(true);
    }
}

/// HTML's autofocus insertion steps for the elements inserted since the last flush: each
/// moves to the end of its top-level document's candidates, unless that document already
/// processed autofocus.
fn collect_autofocus_candidates(page: &Rc<PageDom>) {
    let inserted = page.dom.borrow_mut().take_autofocus_insertions();
    for (el, inserted_into) in inserted {
        // The document it was inserted into, as the insertion steps ran there (a script may have
        // adopted it into another top-level browsing context's document since: it stays this
        // one's candidate and the flush skips it); none when that document has no page any more.
        let Some(top) = autofocus_top_page_of(page, inserted_into) else { continue };
        if top.autofocus_processed.get() {
            continue;
        }
        let mut candidates = top.autofocus_candidates.borrow_mut();
        candidates.retain(|&c| c != el);
        candidates.push(el);
    }
}

/// HTML "flush autofocus candidates" for the top-level document of `page`, at its rendering
/// update (before the scroll steps and the animation frame callbacks). The first candidate
/// that is (or delegates to) a focusable area in a fully active document of this top-level
/// one gets focus, unless something is focused already or a URL fragment targets an element;
/// either way autofocus is then processed for good. An element in a `<dialog>` is left to
/// the dialog's own focusing steps.
pub fn flush_autofocus_candidates(page: &Rc<PageDom>) {
    if page.is_disposed() {
        return;
    }
    // A child frame's rendering update hands its document's new candidates to the top-level
    // page's next one.
    if page.is_nested_frame() {
        if page.dom.borrow().has_autofocus_insertions() {
            request_top_level_frames(page);
        }
        return;
    }
    collect_autofocus_candidates(page);
    if page.autofocus_processed.get() || page.autofocus_candidates.borrow().is_empty() {
        return;
    }
    let doc = page.document();
    let settled = {
        let dom = page.dom.borrow();
        dom.focused(doc).ok().flatten().is_some()
            || page.had_url_target.get()
            || dom.url_target_element(doc).is_some()
    };
    if settled {
        page.autofocus_candidates.borrow_mut().clear();
        page.autofocus_processed.set(true);
        return;
    }
    loop {
        let el = {
            let mut candidates = page.autofocus_candidates.borrow_mut();
            if candidates.is_empty() {
                return;
            }
            candidates.remove(0)
        };
        let Some((owner, target)) = autofocus_target(page, el) else { continue };
        page.autofocus_candidates.borrow_mut().clear();
        page.autofocus_processed.set(true);
        crate::input::focus_element(&owner, target);
        return;
    }
}

/// The candidate `el`'s page and what takes focus for it, if anything.
fn autofocus_target(page: &Rc<PageDom>, el: NodeId) -> Option<(Rc<PageDom>, NodeId)> {
    let doc = page.dom.borrow().node_document(el).ok()?;
    let owner = crate::custom::document_page(page, doc)?;
    if !owner.is_fully_active() {
        return None;
    }
    // HTML "flush autofocus candidates": a candidate whose node document now belongs to another
    // top-level browsing context's document is skipped (a child frame of this page's is fine,
    // provided every ancestor up to the top-level document is same-origin, or Permissions Policy
    // explicitly delegated `focus-without-user-activation` to the frame).
    if !Rc::ptr_eq(&owner, page)
        && (!owner.is_nested_frame()
            || (!owner.hooks().is_none_or(|h| h.autofocus_same_origin_ancestors())
                && !crate::permissions_policy::feature_delegated(&owner, "focus-without-user-activation")))
    {
        return None;
    }
    if !crate::input::allow_focus_steps(&owner) {
        return None;
    }
    let target = {
        let layout = owner.layout();
        let dom = owner.dom.borrow();
        if !dom.is_connected(el).unwrap_or(false)
            || owner.had_url_target.get()
            || dom.url_target_element(doc).is_some()
        {
            return None;
        }
        let mut ancestor = dom.parent(el).ok().flatten();
        while let Some(a) = ancestor {
            if dom.element(a).is_ok_and(|e| e.is_html() && &*e.name.local == "dialog") {
                return None;
            }
            ancestor = dom.parent(a).ok().flatten();
        }
        let area = |n: NodeId| crate::input::is_focusable_area(&layout, &dom, n);
        if area(el) {
            Some(el)
        } else if dom.is_delegates_focus_host(el) {
            dom.focus_delegate(el, &area)
        } else {
            None
        }
    }?;
    Some((owner, target))
}

/// readyState=complete, then `load` and `pageshow` at the window (with
/// `doc` as their target).
pub fn load(page: &Rc<PageDom>, doc: NodeId) {
    load_event(page, doc);
    finish_load(page, doc);
}

/// [`load`] up to the window's `load` event: readyState "complete" and `load`. A frame's container
/// gets its own `load` event next, and the document's `pageshow` follows that ([`finish_load`]; Chrome
/// and WPT navigation-api/ordering-and-transition/navigate-cross-document-event-order).
pub fn load_event(page: &Rc<PageDom>, doc: NodeId) {
    if doc == page.document() && page.dom.borrow().url_target_element(doc).is_some() {
        page.had_url_target.set(true);
    }
    set_ready_state(page, doc, "complete");
    page.start_font_loads();
    fire_svg_load_events(page, doc);
    if let Some(w) = window_key(page, doc) {
        page.note_timing(|t| &mut t.load_start);
        if !crate::target::unheard(page, "load") {
            let ev = EventCore::trusted(page, EventInterface::Event, "load", false, false);
            // While the window's `load` runs: a frame of this document's own iframe re-inserted now
            // stays on its initial document (pyro-browser `FrameHost::connected`, as in Chrome).
            let outer = page.dispatching_load.replace(true);
            fire_for_document(page, w, doc, &ev);
            page.dispatching_load.set(outer);
        }
        page.note_timing(|t| &mut t.load_end);
    }
    if doc == page.document() {
        page.mark_load_complete();
    }
}

/// SVG 2 "svg element load event": the outermost `<svg>` element's `load` (non-bubbling, not
/// cancelable) at the element once its document is complete, before the window's `load`. This is
/// what runs `<svg onload>` of an inline `<svg>` and of the root of a standalone SVG document (the
/// root's handler is the element's own, not the Window's). Chrome (checked in headless Chrome):
/// every connected outermost `<svg>` (also one inside `<foreignObject>`) at that point gets it,
/// after readyState "complete" and before the window's `load`; one inserted later gets nothing.
/// Not done: a NESTED `<svg>` (and other SVG elements) fires its `load` when the parser reaches its
/// end tag, before `DOMContentLoaded`; the parser has no hook for that.
///
/// Cost: one pre-order walk of the document per document load, and only when a `load` listener or
/// handler exists anywhere (`unheard`).
fn fire_svg_load_events(page: &Rc<PageDom>, doc: NodeId) {
    if crate::target::unheard(page, "load") {
        return;
    }
    let outermost: Vec<NodeId> = {
        let Ok(dom) = page.dom.try_borrow() else { return };
        let Ok(walk) = dom.descendants(doc) else { return };
        let svg = markup5ever::ns!(svg);
        let found: Vec<NodeId> = walk.filter(|&id| {
            let Ok(e) = dom.element(id) else { return false };
            if e.namespace() != &svg || &*e.name.local != "svg" {
                return false;
            }
            // Outermost: the parent is no SVG element (a `<foreignObject>`'s content starts anew).
            !dom.parent(id)
                .ok()
                .flatten()
                .and_then(|p| dom.element(p).ok())
                .is_some_and(|p| p.namespace() == &svg && &*p.name.local != "foreignObject")
        })
        .collect();
        found
    };
    for id in outermost {
        // A handler may have removed a later element or navigated away.
        if page.is_disposed() || !page.dom.try_borrow().is_ok_and(|d| d.is_connected(id).unwrap_or(false)) {
            continue;
        }
        crate::input::fire_simple(page, id, "load", false, false);
    }
}

/// The rest of [`load`]: `pageshow`, the SMIL clock and the document counting as completely loaded.
pub fn finish_load(page: &Rc<PageDom>, doc: NodeId) {
    // (A frame was counted as completely loaded for its container's `load`: its `pageshow` handlers
    // still run before the document is, as HTML's "replace" while loading says.)
    if doc == page.document() {
        page.unset_completely_loaded();
        if page.dom.borrow().url_target_element(doc).is_some() {
            page.had_url_target.set(true);
        }
    }
    if let Some(w) = window_key(page, doc) {
        if !crate::target::unheard(page, "pageshow") {
            fire_for_document(page, w, doc, &page_transition_event(page, "pageshow"));
        }
        // The SMIL clock of the document started with `load`: its animations begin.
        if doc == page.document() {
            crate::smil::start(page);
        }
    }
    if doc == page.document() {
        page.set_completely_loaded();
    }
}

/// HTML fires a document's `load`, `pageshow`, `pagehide`, `unload` and
/// `beforeunload` at its Window with the legacy target override flag: the
/// Window's listeners run (it is the whole path, at the target phase) and
/// the event's `target` is the document, as in Chrome (`event.target ===
/// document`, `event.currentTarget === window`). Returns false if canceled.
fn fire_for_document(page: &PageDom, window: pyro_dom::events::TargetKey, doc: NodeId, event: &EventData) -> bool {
    let doc_key = page.dom.borrow().node_key(doc);
    match doc_key {
        Some(doc_key) => fire_with_target_override(page, window, doc_key, event),
        None => fire(page, window, event),
    }
}

/// HTML "fire a page transition event": `pageshow` or `pagehide`, a
/// PageTransitionEvent that bubbles and is cancelable (`persisted` false:
/// there is no back/forward cache).
fn page_transition_event(page: &Rc<PageDom>, ty: &str) -> EventData {
    page_transition_event_persisted(page, ty, false)
}

fn page_transition_event_persisted(page: &Rc<PageDom>, ty: &str, persisted: bool) -> EventData {
    let ev = EventCore::trusted(page, EventInterface::PageTransitionEvent, ty, true, true);
    ev.fields.borrow_mut().persisted = persisted;
    ev
}

/// HTML "unload" when entering BFCache: fires `pagehide` (`persisted: true`) and transitions
/// visibility to `"hidden"` with `visibilitychange`, without firing `unload` or disposing.
pub fn enter_bfcache(page: &Rc<PageDom>) {
    if page.is_disposed() || page.scripting_disabled() {
        page.set_hidden(true);
        return;
    }
    let Some(window) = page.window_target() else {
        page.set_hidden(true);
        return;
    };
    let doc = page.document();
    if page.has_view_transition_module.get() {
        if let Some(realm) = page.main_world_realm() {
            if !realm.is_deferred() {
                if let Ok(s) = realm.scope() {
                    crate::view_transition::skip_all_for_bfcache(&s, page);
                }
            }
        }
    }
    if page.dom.try_borrow().is_ok_and(|dom| dom.has_listeners(window)) {
        fire_for_document(page, window, doc, &page_transition_event_persisted(page, "pagehide", true));
    }
    let was_hidden = page.is_hidden();
    page.set_hidden(true);
    let listens = page.dom.try_borrow().is_ok_and(|dom| {
        dom.has_listeners(window) || dom.node_key(doc).is_some_and(|key| dom.has_listeners(key))
    });
    if !was_hidden && listens {
        crate::input::fire_simple(page, doc, "visibilitychange", true, false);
    }
    crate::fetch_later::flush(page);
    crate::webtransport::close_for_bfcache(page);
}

/// HTML "reactivate" when restoring a document from BFCache: transitions visibility to `"visible"`
/// with `visibilitychange`, resets reveal state so the next rendering update fires `pagereveal`,
/// fires `pageshow` (`persisted: true`) at the Window, and records `back-forward-cache-restoration`.
pub fn restore_from_bfcache(page: &Rc<PageDom>) {
    if page.is_disposed() {
        return;
    }
    let restoration_start = crate::event::page_now_ms(page);
    let new_nav_id = page.timeline().allocate_navigation_id();
    page.timeline().adopt_navigation_id(new_nav_id);
    page.revealed.set(false);
    let was_hidden = page.is_hidden();
    page.set_hidden(false);
    if page.scripting_disabled() {
        return;
    }
    let Some(window) = page.window_target() else { return };
    let doc = page.document();
    let listens = page.dom.try_borrow().is_ok_and(|dom| {
        dom.has_listeners(window) || dom.node_key(doc).is_some_and(|key| dom.has_listeners(key))
    });
    if was_hidden && listens {
        crate::input::fire_simple(page, doc, "visibilitychange", true, false);
    }
    let pageshow_start = crate::event::page_now_ms(page).max(restoration_start + 0.1);
    if page.dom.try_borrow().is_ok_and(|dom| dom.has_listeners(window)) {
        fire_for_document(page, window, doc, &page_transition_event_persisted(page, "pageshow", true));
    }
    let pageshow_end = crate::event::page_now_ms(page).max(pageshow_start);
    crate::perf::timeline::report_bfcache_restoration(page, restoration_start, pageshow_start, pageshow_end);
    for task in page.take_bfcache_deferred() {
        task();
    }
    for task in page.bfcache_gate().take_deferred() {
        task();
    }
}

/// HTML "prompt to unload" for a document about to be navigated away from:
/// fires `beforeunload` (cancelable) at its Window, the document as its
/// target. Returns whether a listener asked for the prompt (canceled the
/// event or set `returnValue`). There is nobody to answer one, and Chrome
/// shows none without a user gesture, so the embedder navigates either way.
pub fn before_unload(page: &Rc<PageDom>) -> bool {
    if page.is_disposed() || page.scripting_disabled() || page.is_document_pip() {
        return false;
    }
    let Some(window) = page.window_target() else { return false };
    if !page.dom.borrow().has_listeners(window) {
        return false;
    }
    let ev = EventCore::trusted(page, EventInterface::BeforeUnloadEvent, "beforeunload", false, true);
    page.enter_before_unload();
    page.enter_ignore_opens_during_unload();
    let canceled = !fire_for_document(page, window, page.document(), &ev);
    page.leave_ignore_opens_during_unload();
    page.leave_before_unload();
    let asked = ev.fields.borrow().data.as_deref().is_some_and(|text| !text.is_empty());
    canceled || asked
}

/// Aborts active document-owned network loads (`EventSource`, `XMLHttpRequest`, `fetch()`),
/// used by `window.stop()` and by `document.open()` when an ongoing navigation is aborted.
pub fn stop_document_loads(page: &Rc<PageDom>) {
    crate::event_source::stop_document(page);
    crate::xhr::stop_document(page);
    crate::fetch::stop_document(page);
}

/// HTML "unload" of a document being navigated away from or closed, as
/// Chrome runs it (no back/forward cache): `pagehide` (persisted false) at
/// the Window, the visibility state becomes "hidden" with
/// `visibilitychange` at the document (bubbling to the Window), then
/// `unload` at the Window (`pagehide` and `unload` with the document as
/// their target). Runs once per document. Documents without listeners for
/// any of them only get the flag set: no event is made.
/// The embedder calls it for a navigable before its descendants, and keeps
/// the network running afterwards, so keepalive requests made by the
/// listeners (`sendBeacon`, `fetch(.., {keepalive})`) go out.
pub fn unload(page: &Rc<PageDom>) {
    unload_document(page, crate::permissions_policy::unload_allowed(page), false);
}

/// Finishes unloading a document whose `pagehide` and `visibilitychange` already ran while
/// attempting BFCache entry (after `pagehide`, a blocking feature remained open).
pub fn unload_after_bfcache_pagehide(page: &Rc<PageDom>) {
    unload_document(page, crate::permissions_policy::unload_allowed(page), true);
}

/// HTML "prerendering navigable activation" at one document of the activated tree: it is no longer
/// prerendering (so its visibility state follows its window), `activation_start` (ms since its time
/// origin) is what `PerformanceNavigationTiming.activationStart` reports, `prerenderingchange` fires
/// at the document (not bubbling, not cancelable), then the calls its APIs delayed while it
/// prerendered run in the order they were made. The embedder calls it for every document of the
/// tree, top-level first. A document that was not prerendering is left alone.
pub fn activate_prerender(page: &Rc<PageDom>, activation_start: f64) {
    if page.is_disposed() || !page.is_prerendering() {
        return;
    }
    page.finish_prerendering(activation_start);
    crate::sensors::state_changed(page);
    if !page.scripting_disabled() && page.window_target().is_some() {
        crate::input::fire_simple(page, page.document(), "prerenderingchange", false, false);
    }
    for work in page.take_activation_queue() {
        work();
    }
}

/// HTML "update the visibility state" for a document whose window was minimized or restored
/// (`Browser.setWindowBounds` with a `windowState`): `document.visibilityState` / `hidden` change and
/// `visibilitychange` fires at the document (bubbling to the Window) when the state really changed. A
/// document already unloaded is hidden for good and ignores it.
pub fn set_window_hidden(page: &Rc<PageDom>, hidden: bool) {
    if page.is_disposed() || page.is_unloaded() || page.window_hidden() == hidden {
        return;
    }
    crate::perf::timeline::ensure_initial_visibility(page);
    page.set_window_hidden_state(hidden);
    crate::perf::timeline::report_visibility(page, hidden);
    // A document that was hidden before it was revealed starts no inbound view transition, even if it
    // is visible again by then (css-view-transitions-2; Chrome skips it when the page hides while waiting).
    if hidden {
        page.drop_inbound_transition();
    }
    if !page.scripting_disabled() && page.window_target().is_some() {
        crate::input::fire_simple(page, page.document(), "visibilitychange", true, false);
    }
    // Generic Sensor "focused area and visibility": a reading withheld from the hidden document is delivered
    // when it is visible again, and the sensors stop receiving when it hides. `state_changed` posts a task, so a
    // delivered `reading` event is queued after the `visibilitychange` event fired above (the spec's
    // "update the visibility state" runs the event, then the sensors' "visible" steps).
    crate::sensors::state_changed(page);
}

/// The events of a document whose frame was removed from its parent (its iframe left the document),
/// as Chrome fires them, synchronously after the removal: `pagehide` and `visibilitychange` (now
/// hidden), and `unload` only when `fire_unload` (the frame being removed, when its container's
/// permissions policy allows `unload`; never its descendants). HTML's "destroy a child navigable"
/// fires none of them; pyro follows Chrome.
pub fn removed(page: &Rc<PageDom>, fire_unload: bool) {
    unload_document(page, fire_unload, false);
}

fn unload_document(page: &Rc<PageDom>, fire_unload: bool, pagehide_already_fired: bool) {
    // Once per document, marked before any listener runs: one that removes an ancestor frame unloads
    // that frame's documents, this one among them, which must not get its events again.
    if page.is_disposed() || page.is_unloaded() || !page.start_unloading() {
        return;
    }
    crate::window::abort_orientation_lock(page);
    crate::pip::unload_document(page);
    // A document that is going away shows no payment sheet (the top-level page's other frames may show theirs).
    crate::payment::release_document(page);
    let window = page.window_target().filter(|_| !page.scripting_disabled());
    let Some(window) = window else { return page.set_hidden(true) };
    let doc = page.document();
    let listens = |page: &PageDom| match page.dom.try_borrow() {
        Ok(dom) => (dom.has_listeners(window), dom.node_key(doc).is_some_and(|key| dom.has_listeners(key))),
        Err(_) => (false, false),
    };
    page.enter_ignore_opens_during_unload();
    if !pagehide_already_fired {
        if listens(page).0 {
            fire_for_document(page, window, doc, &page_transition_event(page, "pagehide"));
        }
        // A minimized window's document is hidden already: the state does not change, so no event.
        let was_hidden = page.is_hidden();
        page.set_hidden(true);
        let (window_listens, document_listens) = listens(page);
        if !was_hidden && (document_listens || window_listens) {
            crate::input::fire_simple(page, doc, "visibilitychange", true, false);
        }
    }
    // A listener may have added an `unload` one: look again.
    if fire_unload && page.dom.try_borrow().is_ok_and(|dom| dom.has_listeners(window)) {
        let ev = EventCore::trusted(page, EventInterface::Event, "unload", false, false);
        fire_for_document(page, window, doc, &ev);
    }
    page.leave_ignore_opens_during_unload();
    // The document is no longer fully active: its deferred fetches go out now, those its
    // `pagehide` and `unload` listeners queued included (Fetch "process deferred fetches").
    crate::fetch_later::flush(page);
    crate::webtransport::close_for_bfcache(page);
}

fn window_key(page: &PageDom, _doc: NodeId) -> Option<pyro_dom::events::TargetKey> {
    page.window_target()
}

/// HTML "report an exception" for a Window, installed on page realms as
/// their `pyro_js::ExceptionReporter`: an uncaught exception of a callback
/// the platform invoked (listener, timer, observer, script evaluation) fires
/// a trusted, cancelable `error` ErrorEvent at the Window right away, with
/// `message`/`filename`/`lineno`/`colno`/`error` from the thrown value.
/// Returns true when a listener canceled the event (`window.onerror`
/// returning true, `preventDefault()`): the caller then skips the console
/// report. While the event is dispatched the page is "in error reporting
/// mode": an exception of one of its listeners is reported but fires no
/// second event. A disposed page, a page without scripting and the error
/// of a realm that has no Window get no event. As in Chrome, only the
/// listeners of the world that threw see the event: an isolated world's
/// exception never reaches the page's `onerror`, and a page exception stays
/// out of content scripts. Dispatch runs script, so a report made while the
/// DOM is borrowed is replayed from a task.
pub fn report_exception(s: &Scope<'_>, exception: &JsException) -> bool {
    let Ok(page) = crate::target::page_of(s) else { return false };
    if page.is_disposed() || page.scripting_disabled() || s.realm().is_disposed() || page.error_reporting.get() {
        return false;
    }
    let Some(target) = page.window_target() else { return false };
    if page.dom.try_borrow_mut().is_err() {
        // The caller holds the DOM: dispatch (and the console report an
        // unhandled event leads to) from a task of its own. Without an
        // embedder to post it the exception is only reported.
        let (Some(value), Some(hooks)) = (exception.value.clone(), page.hooks()) else { return false };
        let realm = s.realm().downgrade();
        hooks.post_task(Box::new(move || {
            let Some(realm) = realm.upgrade() else { return };
            let Ok(s) = realm.scope() else { return };
            s.report_exception(&JsError::thrown(value));
        }));
        return true;
    }
    let ev = EventCore::trusted(&page, EventInterface::ErrorEvent, "error", false, true);
    // HTML "muted errors": an exception from a classic script fetched CORS-cross-origin reports
    // "Script error." with no location and a null error (the console report keeps the details).
    if exception.url.as_deref().is_some_and(|url| page.script_errors_muted(url)) {
        let mut fields = ev.fields.borrow_mut();
        fields.message = "Script error.".to_owned();
        fields.filename = String::new();
        fields.lineno = 0;
        fields.colno = 0;
        fields.error = Some(pyro_js::Persistent::new(s, s.null()));
    } else {
        let mut fields = ev.fields.borrow_mut();
        fields.message = format!("Uncaught {}", exception.text());
        fields.filename = match &exception.url {
            Some(url) => url.clone(),
            None => page.dom.borrow().document_data(page.document()).map(|d| d.url.to_string()).unwrap_or_default(),
        };
        fields.lineno = exception.line.unwrap_or(0);
        fields.colno = exception.column.unwrap_or(0);
        fields.error = exception.value.clone();
    }
    page.error_reporting.set(true);
    page.error_event_world.set(Some((ev.id, s.realm_id())));
    // Every listener runs before the microtasks they queue (the error is
    // reported inside the script's run, before its clean-up checkpoint).
    let not_canceled = {
        let (p, e) = (page.clone(), ev.clone());
        s.in_script_frame(move |_s| fire(&p, target, &e)).unwrap_or_else(|_| fire(&page, target, &ev))
    };
    page.error_event_world.set(None);
    page.error_reporting.set(false);
    if not_canceled {
        page.reported_errors.set(page.reported_errors.get().saturating_add(1));
    }
    !not_canceled
}

/// Reports an engine diagnostic (a script that failed to load) to the
/// console/CDP hooks only. It is no script exception, so no `error` event
/// fires at the Window: Chrome fires `error` at the element and logs.
pub fn report_diagnostic(s: &Scope<'_>, error: &JsError) {
    let Ok(page) = crate::target::page_of(s) else { return s.report_exception(error) };
    let was = page.error_reporting.replace(true);
    s.report_exception(error);
    page.error_reporting.set(was);
}

pub use crate::view_transition::Outbound;

/// HTML "reveal" (update the rendering, before the animation frame callbacks): the first
/// rendering update of a document fires `pagereveal` at its Window, once: a PageRevealEvent whose
/// `viewTransition` is the inbound cross-document view transition when the document was handed the
/// old state of the document it replaced (`PageDom::set_inbound_transition`, of its origin) and
/// opts in, else null. The transition's new state is captured right after the listeners ran, in the same
/// update, before the animation frame callbacks (css-view-transitions-2 "setup the inbound
/// transition"). A document that requests no animation frame gets one after its load when it
/// listens ([`reveal_pending`]). Pyro has no back/forward cache, so no restored document is
/// revealed again.
pub fn reveal(page: &Rc<PageDom>, scope: &Scope<'_>) {
    // A prerendering document is revealed once it is activated.
    if page.is_prerendering() || page.revealed.replace(true) {
        return;
    }
    let inbound = page.inbound_transition.take();
    let Some(w) = page.window_target() else { return };
    let ev = EventCore::trusted(page, EventInterface::PageRevealEvent, "pagereveal", false, false);
    let transition = inbound.and_then(|from| crate::view_transition::start_inbound(scope, page, from));
    ev.fields.borrow_mut().view_transition = transition.clone();
    fire(page, w, &ev);
    if let Some(transition) = transition {
        crate::view_transition::reveal_done(scope, page, &transition);
    }
    page.clear_crossdoc_if_done();
}

/// Whether the document is still to be revealed and its Window listens for `pagereveal` (or
/// holds an inbound transition / cross-document navigation state): the embedder then asks for a
/// rendering opportunity once the document has loaded, so a document that never requests an
/// animation frame is revealed too.
pub fn reveal_pending(page: &PageDom) -> bool {
    !page.revealed.get()
        && !page.is_prerendering()
        && !page.is_disposed()
        && (page.has_inbound_transition()
            || page.has_crossdoc_navigation()
            || page.window_target().is_some_and(|w| page.dom.try_borrow().is_ok_and(|dom| dom.has_listeners(w))))
}

/// HTML `pageswap` at the Window of a document that a cross-document navigation is about to
/// replace, before it unloads. `activation` makes the event's NavigationActivation (null for a
/// navigation to another origin); it runs only when the Window has listeners, which is all the
/// event costs otherwise.
///
/// `outbound`: the origin of the document of a same-origin navigation (no cross-origin hop of its
/// redirects) that may transition. When the document opts in (`@view-transition`) the event carries
/// the outbound view transition, the old state is captured after the listeners ran (css-view-
/// transitions-2 "setup the outbound transition"; also without a listener), after `before_capture`
/// ran, and handed back for the document that replaces this one unless a listener skipped the
/// transition.
pub fn page_swap(
    page: &Rc<PageDom>,
    scope: Option<&Scope<'_>>,
    outbound: Option<&str>,
    activation: impl FnOnce() -> Option<pyro_js::Persistent>,
    before_capture: impl FnOnce(),
) -> Option<Outbound> {
    if page.is_disposed() || page.scripting_disabled() {
        return None;
    }
    let window = page.window_target()?;
    let started = std::time::Instant::now();
    let terminations = pyro_js::terminations();
    let transition = match (scope, outbound) {
        (Some(scope), Some(_)) => crate::view_transition::outbound_types(page)
            .and_then(|types| crate::view_transition::start_outbound(scope, page, &types)),
        _ => None,
    };
    if page.dom.try_borrow().is_ok_and(|dom| dom.has_listeners(window)) {
        let ev = EventCore::trusted(page, EventInterface::PageSwapEvent, "pageswap", false, false);
        {
            let mut fields = ev.fields.borrow_mut();
            fields.activation = activation();
            fields.view_transition = transition.clone();
        }
        fire(page, window, &ev);
    }
    let (scope, origin, transition) = (scope?, outbound?, transition?);
    // A dispatch the watchdog cut short (a runaway listener) aborts the transition, as one that took too long.
    if pyro_js::terminations() != terminations {
        return None;
    }
    // The rendering update that follows `pageswap` runs its animation frame callbacks before the
    // old state is captured.
    before_capture();
    crate::view_transition::finish_outbound(scope, page, &transition, origin, started)
}

/// `popstate` at the window (history traversal / back-forward).
pub fn popstate(page: &Rc<PageDom>, state: Option<Persistent>) {
    let Some(w) = page.window_target() else { return };
    let ev = EventCore::trusted(page, EventInterface::PopStateEvent, "popstate", false, false);
    ev.fields.borrow_mut().state = state;
    fire(page, w, &ev);
}

/// HTML "focus update steps" for a document entering (`focus`) or leaving (`blur`) the page's
/// focus chain: a FocusEvent at its Window, which does not bubble.
pub fn window_focus(page: &Rc<PageDom>, focused: bool) {
    // A document that loses focus gives up its pointer lock.
    if !focused {
        crate::pointer_lock::release(page);
    }
    // Sensor readings go to the focused document and the ones of its origin.
    crate::sensors::state_changed(page);
    let Some(w) = page.window_target() else { return };
    let ev = EventCore::trusted(page, EventInterface::FocusEvent, if focused { "focus" } else { "blur" }, false, false);
    fire(page, w, &ev);
    if focused {
        crate::navigator_extras::flush_pending_clipboard_change(page);
    }
}

/// `hashchange` at the window.
pub fn hashchange(page: &Rc<PageDom>, old_url: &str, new_url: &str) {
    let Some(w) = page.window_target() else { return };
    let ev = EventCore::trusted(page, EventInterface::HashChangeEvent, "hashchange", false, false);
    {
        let mut f = ev.fields.borrow_mut();
        f.old_url = old_url.to_owned();
        f.new_url = new_url.to_owned();
    }
    fire(page, w, &ev);
}

/// `load` / `error` of a script, stylesheet, image or iframe element. Call
/// from a separate task (the loader decides scheduling).
pub fn resource_loaded(page: &Rc<PageDom>, el: NodeId, ok: bool) {
    // An `xml-stylesheet` processing instruction's sheet has no load or error event (no element).
    if page.dom.borrow().node_type(el).is_ok_and(|ty| ty == pyro_dom::NodeType::ProcessingInstruction) {
        return;
    }
    let prev = pyro_runtime::ambient();
    let amb = if prev == 0 { page.node_ambient(el) } else { 0 };
    if amb != 0 {
        pyro_runtime::set_ambient(amb);
    }
    crate::input::fire_simple(page, el, if ok { "load" } else { "error" }, false, false);
    if amb != 0 {
        pyro_runtime::set_ambient(prev);
    }
}

/// Forgets per-realm state of a disposed realm (navigation, world removal):
/// window listener holder and pinned wrappers.
pub fn realm_disposed(page: &PageDom, realm: RealmId) {
    realm_detached(page, realm);
    page.unregister_realm(realm);
    page.forget_realm_wrappers(realm);
}

/// `realm_disposed` for a realm that lingers after its document was
/// detached ([`PageDom::detach`]): its loads and observers end and the
/// bindings drop their roots into it, but its wrappers stay registered, so
/// a node keeps its wrapper while script still reaches the document.
pub fn realm_detached(page: &PageDom, realm: RealmId) {
    page.web_tasks.cancel_realm(realm);
    crate::crypto_subtle::public_key::cancel(page.id(), Some(realm));
    crate::fetch::cancel_realm(page, realm);
    crate::websocket::cancel_realm(realm);
    crate::webtransport::cancel_realm(realm);
    crate::direct_sockets::cancel_realm(realm);
    crate::cookie_store::events::detach(page, realm);
    crate::dbsc_observer::cancel_realm(page, realm);
    crate::xhr::detach_realm(page, realm);
    crate::file_reader::cancel_realm(page, realm);
    crate::mutation_observer::cancel_realm(page, realm);
    crate::intersection_observer::cancel_realm(page, realm);
    crate::resize_observer::cancel_realm(page, realm);
    page.encoding_helpers.borrow_mut().remove(&realm);
    page.blob_parts.borrow_mut().remove(&realm);
    page.header_helpers.borrow_mut().remove(&realm);
    page.url_params_helpers.borrow_mut().remove(&realm);
    crate::custom::realm_disposed(page, realm);
    page.window_holders.borrow_mut().remove(&realm);
    page.window_listeners.borrow_mut().remove(&realm);
    drop(page.same_objects.borrow_mut().remove(&realm));
    drop(page.structured_clones.borrow_mut().remove(&realm));
    drop(page.define_properties.borrow_mut().remove(&realm));
    drop(page.event_unforgeables.borrow_mut().remove(&realm));
    drop(page.document_unforgeables.borrow_mut().remove(&realm));
    page.pinned.borrow_mut().retain(|(r, _), _| *r != realm);
}

/// The loader fetched the parser-blocking script `node` written to the
/// script-created parser (`PageHooks::written_script_queued`).
pub fn written_script_fetched(page: &Rc<PageDom>, node: NodeId, url: &str, source: Result<String, String>) {
    crate::html::written_script_fetched(page, node, url, source);
}

/// Defers `work` behind a Promise until `page` leaves prerendering (`PageDom::when_activated`);
/// runs `work` synchronously when `page` is not prerendering.
pub(crate) fn defer_until_activated<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    work: impl for<'a> FnOnce(&Scope<'a>, &Rc<PageDom>) -> JsResult<Value<'a>> + 'static,
) -> JsResult<Value<'s>> {
    if !page.is_prerendering() {
        return work(s, page);
    }
    let deferred = s.deferred()?;
    let promise = deferred.promise.get(s);
    let realm = s.realm().downgrade();
    let weak = Rc::downgrade(page);
    if let Some(immediate) = page.when_activated(Box::new(move || {
        let Some(realm) = realm.upgrade() else { return };
        let Ok(s) = realm.scope() else { return };
        let Some(page) = weak.upgrade().filter(|p| !p.is_disposed()) else { return };
        match work(&s, &page) {
            Ok(v) => {
                let _ = deferred.resolve(&s, v);
            }
            Err(e) => {
                let err = e.to_value(&s);
                let _ = deferred.reject(&s, err);
            }
        }
    })) {
        immediate();
    }
    Ok(promise)
}

/// Defers JS zero-arg `callback` via [`defer_until_activated`] when `page` is prerendering.
pub(crate) fn defer_js_until_activated<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    callback: Value<'s>,
) -> JsResult<Value<'s>> {
    let Some(cb) = callback.as_object() else {
        return Err(JsError::Type("expected callback".into()));
    };
    if !page.is_prerendering() {
        return cb.call(None, &[]);
    }
    let persisted = pyro_js::Persistent::new(s, callback);
    defer_until_activated(s, page, move |s, _| {
        let _keep = &persisted;
        let Some(cb) = persisted.get(s).as_object() else {
            return Ok(s.undefined());
        };
        cb.call(None, &[])
    })
}
