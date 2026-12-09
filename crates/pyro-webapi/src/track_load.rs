//! The track processing model. A load is selected at a stable state and is
//! tied to the track's document, source and generation across network tasks.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use pyro_dom::NodeId;
use pyro_js::Value;
use rustc_hash::FxHashMap;

use crate::page::{MediaFetchHandle, MediaResponse, PageDom};

const NONE: u16 = 0;
const LOADING: u16 = 1;
const LOADED: u16 = 2;
const ERROR: u16 = 3;

#[derive(PartialEq)]
struct Source {
    url: String,
    crossorigin: Option<String>,
}

struct Load {
    source: Source,
    generation: u64,
    ready: u16,
    fetch: Option<MediaFetchHandle>,
    blob: Option<(bytes::Bytes, String)>,
}

#[derive(Default)]
pub(super) struct Loads {
    tracks: RefCell<FxHashMap<NodeId, Load>>,
    generation: Cell<u64>,
    sweep_at: Cell<usize>,
}

impl Loads {
    pub(super) fn clear(&self) {
        self.tracks.borrow_mut().clear();
    }
}

pub(crate) fn track_ready_state(page: &PageDom, track: NodeId) -> u16 {
    page.media.track_loads.tracks.borrow().get(&track).map_or(NONE, |load| load.ready)
}

/// HTML "pending text tracks" of `media`: its track children whose load is
/// selected (mode showing or hidden) and not yet loaded or failed.
pub(crate) fn pending_tracks(page: &PageDom, media: NodeId) -> bool {
    let children = {
        let dom = page.dom.borrow();
        dom.element_children(media).into_iter().flatten().collect::<Vec<_>>()
    };
    let tracks = page.media.track_loads.tracks.borrow();
    children.iter().any(|child| tracks.get(child).is_some_and(|load| matches!(load.ready, NONE | LOADING)))
}

pub(super) fn media_parent(page: &PageDom, track: NodeId) -> Option<NodeId> {
    let dom = page.dom.borrow();
    let parent = dom.parent_element(track).ok()??;
    dom.element(parent)
        .is_ok_and(|e| e.is_html() && matches!(&*e.name.local, "audio" | "video"))
        .then_some(parent)
}

fn helper<T>(
    page: &Rc<PageDom>, node: NodeId, name: &str, text: Option<&str>,
    read: impl FnOnce(Value<'_>) -> pyro_js::JsResult<T>,
) -> Option<T> {
    let realm = page.main_world_realm()?;
    let scope = realm.scope().ok()?;
    let result = (|| {
        let element = crate::node::node_value(&scope, page, Some(node))?;
        let args = match text {
            Some(text) => vec![element, scope.string(text)],
            None => vec![element],
        };
        read(crate::text_tracks::helper(&scope, page, name, &args)?)
    })();
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            scope.report_exception(&error);
            None
        }
    }
}

pub(super) fn sync_parent(page: &Rc<PageDom>, media: NodeId) {
    helper(page, media, "syncMedia", None, |_| Ok(()));
}

/// The track URL used by both cue-list invalidation and resource selection.
pub(crate) fn track_url(page: &PageDom, track: NodeId) -> String {
    let dom = page.dom.borrow();
    dom.get_attribute(track, "src").ok().flatten()
        .filter(|s| !s.is_empty())
        .and_then(|s| url::Url::parse(&crate::html::resolve_url(&dom, track, s)).ok())
        .map(String::from)
        .unwrap_or_default()
}

fn source(page: &PageDom, track: NodeId, parent: NodeId) -> Source {
    let url = track_url(page, track);
    let dom = page.dom.borrow();
    let crossorigin = dom.get_attribute(parent, "crossorigin").ok().flatten().map(|v| {
        if v.eq_ignore_ascii_case("use-credentials") { "use-credentials".to_owned() } else { "anonymous".to_owned() }
    });
    Source { url, crossorigin }
}

fn current(page: &PageDom, node: NodeId, generation: u64) -> bool {
    !page.is_disposed() && page.dom.borrow().node_document(node).ok() == Some(page.document()) &&
        page.media.track_loads.tracks.borrow().get(&node).is_some_and(|s| s.generation == generation)
}

pub(crate) fn check_track_resource(page: &Rc<PageDom>, node: NodeId) {
    if page.is_disposed() || page.dom.borrow().node_document(node).ok() != Some(page.document()) { return }
    // Reflect the URL mutation synchronously, including for an unattached
    // track whose preexisting, live cue list is still accessible to script.
    helper(page, node, "clearCues", None, |_| Ok(()));
    let loads = &page.media.track_loads;
    let Some(parent) = media_parent(page, node) else {
        // A completed resource belongs to the TextTrack. Keep it across
        // removal/reinsertion. Discard unfinished work and its network handle.
        let url = track_url(page, node);
        let mut tracks = loads.tracks.borrow_mut();
        if tracks.get(&node).is_some_and(|load| load.ready < LOADED || load.source.url != url) {
            tracks.remove(&node);
        }
        return;
    };
    let key = source(page, node, parent);
    let enabled = helper(page, node, "trackMode", None, |v| v.to_string())
        .is_some_and(|m| m == "showing" || m == "hidden");
    let (old, aborted) = {
        let mut tracks = loads.tracks.borrow_mut();
        if tracks.get(&node).is_some_and(|load| load.source == key) { return }
        let old = tracks.remove(&node);
        let aborted = old.as_ref().is_some_and(|load| load.ready == LOADING);
        (old, aborted)
    };
    if let Some(previous) = old {
        // A parent CORS change selects a new resource even when the src
        // attribute did not change. Its old parsed cues must not duplicate.
        if previous.source.url == key.url && previous.source.crossorigin != key.crossorigin {
            helper(page, node, "resetResourceCues", None, |_| Ok(()));
        }
        drop(previous);
    }
    if !enabled {
        // A track no longer selected stops being pending.
        crate::media::text_tracks_settled(page, parent);
        return;
    }
    let generation = loads.generation.get().wrapping_add(1);
    loads.generation.set(generation);
    {
        let mut tracks = loads.tracks.borrow_mut();
        if tracks.len() >= loads.sweep_at.get() {
            let dom = page.dom.borrow();
            tracks.retain(|node, _| dom.is_alive(*node));
            loads.sweep_at.set((tracks.len() * 2).max(64));
        }
        let blob = url::Url::parse(&key.url)
            .ok()
            .filter(|u| u.scheme() == "blob")
            .and_then(|_| page.blob_url(&key.url));
        tracks.insert(node, Load { source: key, generation, ready: NONE, fetch: None, blob });
    }
    // Keep detached `<track>` and its `<video>`/`<audio>` parent wrappers alive
    // while the track resource load is in flight so GC cannot drop `onload`.
    page.keep_node(node.index());
    page.keep_node(parent.index());
    let weak = Rc::downgrade(page);
    page.post_task(Box::new(move || {
        let Some(page) = weak.upgrade() else { return };
        if !current(&page, node, generation) {
            unkeep_if_detached(&page, node);
            unkeep_if_detached(&page, parent);
            return;
        }
        if aborted {
            page.media.track_loads.tracks.borrow_mut().get_mut(&node).unwrap().ready = ERROR;
            crate::input::fire_simple(&page, node, "error", false, false);
            if let Some(parent) = media_parent(&page, node) {
                crate::media::text_tracks_settled(&page, parent);
            }
            if !current(&page, node, generation) {
                unkeep_if_detached(&page, node);
                unkeep_if_detached(&page, parent);
                return;
            }
        }
        let Some(parent) = media_parent(&page, node) else {
            unkeep_if_detached(&page, node);
            unkeep_if_detached(&page, parent);
            return;
        };
        let key = source(&page, node, parent);
        if !page.media.track_loads.tracks.borrow().get(&node).is_some_and(|l| l.source == key) {
            unkeep_if_detached(&page, node);
            unkeep_if_detached(&page, parent);
            check_track_resource(&page, node);
            return;
        }
        // Mode may change again before the queued selection begins.
        if helper(&page, node, "trackMode", None, |v| v.to_string()).is_none_or(|m| m == "disabled") {
            page.media.track_loads.tracks.borrow_mut().remove(&node);
            unkeep_if_detached(&page, node);
            unkeep_if_detached(&page, parent);
            crate::media::text_tracks_settled(&page, parent);
            return;
        }
        let blob = {
            let mut tracks = page.media.track_loads.tracks.borrow_mut();
            let load = tracks.get_mut(&node).unwrap();
            load.ready = LOADING;
            load.blob.take()
        };
        if let Some((bytes, mime)) = blob {
            finish(&page, node, parent, generation, Ok(MediaResponse {
                status: 200,
                mime,
                body: bytes.to_vec(),
                partial: None,
                clean: true,
                opaque: false,
            }));
            return;
        }
        let Some(hooks) = page.hooks().filter(|_| !key.url.is_empty()) else {
            finish(&page, node, parent, generation, Err("no text track resource".into()));
            return;
        };
        let weak = Rc::downgrade(&page);
        let handle = hooks.fetch_text_track(key.url, key.crossorigin, Box::new(move |result| {
            if let Some(page) = weak.upgrade() { finish(&page, node, parent, generation, result); }
        }));
        if let Some(load) = page.media.track_loads.tracks.borrow_mut().get_mut(&node) {
            if load.generation == generation && load.ready == LOADING { load.fetch = handle; }
        };
    }));
}

fn unkeep_if_detached(page: &PageDom, node: NodeId) {
    if !page.dom.borrow().is_in_active_document(node) {
        page.unkeep_node(None, node.index());
    }
}

fn finish(page: &Rc<PageDom>, node: NodeId, pinned_parent: NodeId, generation: u64, result: Result<MediaResponse, String>) {
    if !current(page, node, generation) {
        unkeep_if_detached(page, node);
        unkeep_if_detached(page, pinned_parent);
        return;
    }
    let Some(parent) = media_parent(page, node) else {
        unkeep_if_detached(page, node);
        unkeep_if_detached(page, pinned_parent);
        return;
    };
    if !page.media.track_loads.tracks.borrow().get(&node).is_some_and(|l| l.source == source(page, node, parent)) {
        unkeep_if_detached(page, node);
        unkeep_if_detached(page, pinned_parent);
        check_track_resource(page, node);
        return;
    }
    let success = result.ok().filter(|r| (200..300).contains(&r.status) && r.clean && r.partial.is_none())
        .is_some_and(|r| helper(page, node, "loadText", Some(&String::from_utf8_lossy(&r.body)), |v| Ok(v.to_bool())) == Some(true));
    if !current(page, node, generation) {
        unkeep_if_detached(page, node);
        unkeep_if_detached(page, pinned_parent);
        return;
    }
    {
        let mut tracks = page.media.track_loads.tracks.borrow_mut();
        let load = tracks.get_mut(&node).unwrap();
        load.ready = if success { LOADED } else { ERROR };
        load.fetch.take();
    }
    crate::input::fire_simple(page, node, if success { "load" } else { "error" }, false, false);
    unkeep_if_detached(page, node);
    unkeep_if_detached(page, pinned_parent);
    if let Some(parent) = media_parent(page, node) {
        crate::media::text_tracks_settled(page, parent);
    }
}
