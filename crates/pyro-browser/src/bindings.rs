//! Connects document bindings to the browser's lifecycle and task queues.

use crate::frames::FrameKey;
use crate::{Browser, ContextId, LoaderId, NavigateOpts, NavigationReason, ObserverCell};
use pyro_js::JsError;
use pyro_runtime::{LoopHandle, Scheduler, TaskSource};
use pyro_webapi::{NavigationRequest, PageDom, PageHooks, RemotePoster};
use std::rc::Rc;
use std::sync::Arc;

/// The network of one document's layout (`pyro_dom::layout::SubresourceLoader`):
/// what it is laid out with (images, fonts, imported sheets) loads through
/// [`Browser::fetch_layout_subresource`], as the document's own sub-resources
/// do, never through another context's client. The request starts in a task
/// of its own: a layout never waits for it (a request held by interception
/// needs this thread to be answered).
struct LayoutLoader {
    handle: LoopHandle<Browser>,
    frame: FrameKey,
    loader: LoaderId,
    /// pyro: the document's client (`crate::document_client`), which every key of its bodies names.
    document: String,
    bodies: Arc<pyro_dom::layout::SubresourceBodies>,
    /// The fonts this document's layout asked for (`document.fonts`, the load event).
    asked_fonts: std::sync::Mutex<std::collections::HashSet<pyro_dom::layout::LayoutBodyKey>>,
}

impl pyro_dom::layout::SubresourceLoader for LayoutLoader {
    /// pyro: as the screenshot's requests are made (a CSS `url()`'s request URL modifiers), so
    /// layout queries and screenshots agree; the response's checks are the browser's.
    fn load(
        &self,
        document: &str,
        url: String,
        kind: pyro_dom::layout::SubresourceKind,
        options: &pyro_dom::layout::SubresourceOptions,
        done: Box<dyn FnOnce(Result<pyro_dom::layout::LayoutBody, String>) + Send>,
    ) {
        let kind = match kind {
            pyro_dom::layout::SubresourceKind::Image | pyro_dom::layout::SubresourceKind::CorsImage => {
                crate::ResourceKind::Image
            }
            pyro_dom::layout::SubresourceKind::Font => crate::ResourceKind::Font,
            pyro_dom::layout::SubresourceKind::Style => crate::ResourceKind::Stylesheet,
            pyro_dom::layout::SubresourceKind::Document => crate::ResourceKind::Fetch,
        };
        let options = crate::SubresourceOptions {
            // CSS Fonts: a font is fetched in CORS mode ("anonymous"), so `Sec-Fetch-Mode: cors`
            // and a cross-origin font needs `Access-Control-Allow-Origin`, as in Chrome.
            crossorigin: options.crossorigin.clone().or_else(|| (kind == crate::ResourceKind::Font).then(|| "anonymous".to_owned())),
            integrity: options.integrity.clone(),
            referrer: options.referrer.clone(),
            referrer_policy: options.referrer_policy.as_deref().and_then(pyro_net::ReferrerPolicy::parse),
            client: None,
        };
        let (frame, loader) = (self.frame, self.loader.clone());
        // pyro: a frame document's request (one this geometry renders) is that document's, sent
        // as its frame's, only while it is that frame's document; never this document's.
        let other = (document != self.document).then(|| document.to_owned());
        // A closed loop drops `done`: its document is gone with the browser.
        let _ = self.handle.post(move |b| match other {
            None => b.fetch_layout_subresource(frame, &loader, url, kind, options, done),
            Some(client) => match b.live_client_frame(frame.page, &client) {
                Some((key, loader)) => b.fetch_layout_subresource(key, &loader, url, kind, options, done),
                None => done(Err(format!("{client}: no live document of the page"))),
            },
        });
    }

    fn bodies(&self) -> &Arc<pyro_dom::layout::SubresourceBodies> {
        &self.bodies
    }

    fn document(&self) -> String {
        self.document.clone()
    }

    fn font_asked(&self, key: &pyro_dom::layout::LayoutBodyKey) {
        if let Ok(mut asked) = self.asked_fonts.lock() {
            asked.insert(key.clone());
        }
    }

    fn asked_fonts(&self) -> Option<Vec<pyro_dom::layout::LayoutBodyKey>> {
        self.asked_fonts.lock().ok().map(|asked| asked.iter().cloned().collect())
    }

    fn asked_images(&self) -> Option<Vec<pyro_dom::layout::LayoutBodyKey>> {
        Some(self.bodies.pending_images(&self.document))
    }
}

struct Hooks {
    page: FrameKey,
    /// Browser context of the page: native request ids are only unique
    /// within its `NetClient`.
    context: ContextId,
    loader: LoaderId,
    sched: Scheduler<Browser>,
    handle: LoopHandle<Browser>,
    /// The browser's observer cell (shared, so later `set_observer` calls apply).
    observer: ObserverCell,
    frames: std::rc::Weak<crate::frames::FrameHost>,
}

impl Hooks {
    fn queue_media_fetch(
        &self, request: crate::media::ElementRequest, done: crate::media::MediaDone,
    ) -> Option<pyro_webapi::MediaFetchHandle> {
        let handle = crate::media::MediaFetch {
            cancelled: Rc::new(std::cell::Cell::new(false)),
            cancel: Rc::new(std::cell::RefCell::new(None)),
        };
        let (cancelled, slot) = (handle.cancelled.clone(), handle.cancel.clone());
        // A finished request has nothing to cancel.
        let finished = slot.clone();
        let done: crate::media::MediaDone = Box::new(move |result| {
            let cancel = finished.borrow_mut().take();
            if let Some(cancel) = cancel {
                cancel.disarm();
            }
            done(result);
        });
        let page = self.page;
        let loader = self.loader.clone();
        self.sched.post(TaskSource::Networking, move |b| {
            if cancelled.get() || !b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) {
                return;
            }
            let cancel = b.fetch_media(page, loader, request, done);
            if cancelled.get() {
                drop(cancel);
            } else {
                *slot.borrow_mut() = cancel;
            }
        });
        Some(Box::new(handle))
    }
}

/// Collects every active `PageDom` in `host`'s frame tree (optionally excluding `exclude`).
fn collect_tree_pages(host: &crate::frames::FrameHost, exclude: Option<FrameKey>, out: &mut Vec<Rc<pyro_webapi::PageDom>>) {
    let mut stack = vec![FrameKey { page: host.page, child: None }];
    while let Some(key) = stack.pop() {
        if Some(key) != exclude {
            out.extend(host.page_dom(key));
        }
        stack.extend(host.child_keys(key));
    }
}

fn disconnect_child_frame(
    host: &Rc<crate::frames::FrameHost>,
    page: FrameKey,
    loader: &crate::LoaderId,
    node: pyro_dom::NodeId,
    key: FrameKey,
) {
    // Chrome: the removed frame's documents get `pagehide` and `visibilitychange` (the frame's,
    // then its descendants'), and the frame itself `unload` when its container's `allow` lets it,
    // synchronously after the removal and before the frame goes. HTML's "destroy a child
    // navigable" fires none; pyro follows Chrome. This runs after the DOM mutation (the
    // post-removal flush), outside any DOM borrow: a listener may re-insert the iframe (a
    // Connected event the flush handles after this), remove other nodes, or navigate the parent.
    let documents = host.subtree_documents(key);
    if let Some(first) = documents.first() {
        if first.is_dispatching_load() {
            host.quiet_reinserts.borrow_mut().push((node, Rc::downgrade(first)));
        }
    }
    // `unload` fires at the frame's own document when its permissions policy allows it.
    let unload = documents.first().is_some_and(|d| pyro_webapi::permissions_policy::unload_allowed(d));
    for (i, document) in documents.iter().enumerate() {
        pyro_webapi::lifecycle::removed(document, i == 0 && unload);
    }
    // The listeners may have navigated or closed this page, or the frame may be gone already.
    if !host.matches(page, loader) {
        return;
    }
    if let Some(key) = host.owner(node).filter(|k| *k == key) {
        // The Navigation API's ongoing navigation of each removed document aborts while it is
        // still fully active (its `event.signal` listeners run), before the frame goes.
        host.abort_navigations_of_subtree(key);
        if host.owner(node).filter(|k| *k == key).is_some() {
            host.detach(key);
        }
    }
}

impl PageHooks for Hooks {
    fn container(&self) -> pyro_webapi::FrameContainer {
        use pyro_webapi::FrameContainer;
        let Some(host) = self.frames.upgrade() else { return FrameContainer::Detached };
        if !host.matches(self.page, &self.loader) {
            return FrameContainer::Detached;
        }
        if self.page.child.is_none() {
            return FrameContainer::Top;
        }
        let Some(owner) = host.with_frame(self.page, |f| f.owner).flatten() else { return FrameContainer::Detached };
        let parent = host.parent_key(self.page);
        match host.page_dom(parent) {
            Some(dom) if !dom.is_detached() => FrameContainer::Frame(dom, owner),
            _ => FrameContainer::Detached,
        }
    }

    fn activation_peers(&self) -> Vec<Rc<pyro_webapi::PageDom>> {
        let Some(host) = self.frames.upgrade() else { return Vec::new() };
        if !host.matches(self.page, &self.loader) {
            return Vec::new();
        }
        let mut out = Vec::new();
        // Ancestors, whatever their origin.
        let mut key = self.page;
        loop {
            let parent = host.parent_key(key);
            if parent == key {
                break;
            }
            out.extend(host.page_dom(parent));
            key = parent;
        }
        // Descendants of the same origin as this document.
        if !host.has_frame(self.page) {
            return out;
        }
        let mut stack: Vec<FrameKey> = host.child_keys(self.page).into_iter().collect();
        while let Some(child) = stack.pop() {
            if host.same_origin(self.page, child) {
                out.extend(host.page_dom(child));
            }
            stack.extend(host.child_keys(child));
        }
        out
    }

    fn same_origin_ancestors(&self) -> Vec<Rc<pyro_webapi::PageDom>> {
        let Some(host) = self.frames.upgrade() else { return Vec::new() };
        if !host.matches(self.page, &self.loader) {
            return Vec::new();
        }
        host.same_origin_ancestor_keys(self.page)
            .into_iter()
            .filter_map(|anc| host.page_dom(anc))
            .filter(|dom| !dom.is_disposed() && !dom.is_detached())
            .collect()
    }

    fn page_id_for_realm(&self, realm: pyro_js::RealmId) -> Option<u64> {
        let pages = self.browsing_context_group_pages();
        pages.into_iter().find(|p| p.owns_realm(realm)).map(|p| p.id())
    }

    fn script_window_relation(&self, source_page_id: u64) -> pyro_webapi::ScriptWindowRelation {
        use pyro_webapi::ScriptWindowRelation;
        let Some(host) = self.frames.upgrade() else { return ScriptWindowRelation::Other };
        if !host.matches(self.page, &self.loader) {
            return ScriptWindowRelation::Other;
        }
        if !host.has_frame(self.page) {
            return ScriptWindowRelation::Other;
        }
        // Check within this frame tree first (`self`, `descendant`, `ancestor`, `same-page`).
        let mut target_key = None;
        for k in host.keys() {
            if let Some(dom) = host.page_dom(k) {
                if dom.id() == source_page_id {
                    if dom.is_disposed() || dom.is_detached() || host.container_removed(k) {
                        return ScriptWindowRelation::Other;
                    }
                    target_key = Some(k);
                    break;
                }
            }
        }
        if let Some(target) = target_key {
            if !host.same_origin(self.page, target) {
                return ScriptWindowRelation::Other;
            }
            if target == self.page {
                return ScriptWindowRelation::SelfWindow;
            }
            let mut cur = target;
            for _ in 0..64 {
                let p = host.parent_key(cur);
                if p == cur {
                    break;
                }
                if p == self.page {
                    return ScriptWindowRelation::Descendant;
                }
                cur = p;
            }
            let mut cur = self.page;
            for _ in 0..64 {
                let p = host.parent_key(cur);
                if p == cur {
                    break;
                }
                if p == target {
                    return ScriptWindowRelation::Ancestor;
                }
                cur = p;
            }
            return ScriptWindowRelation::SamePage;
        }
        // Fallback: same-origin page elsewhere in the browsing context group (e.g. opener/popup).
        let Some(my_origin) = host.with_frame(self.page, |f| f.origin.clone()) else {
            return ScriptWindowRelation::Other;
        };
        if my_origin != "null" {
            for peer in self.browsing_context_group_pages() {
                if peer.id() == source_page_id && !peer.is_disposed() && !peer.is_frame_detached() {
                    if peer.origin_key() == my_origin {
                        return ScriptWindowRelation::SamePage;
                    }
                }
            }
        }
        ScriptWindowRelation::Other
    }

    fn script_window_object<'s>(
        &self,
        scope: &pyro_js::Scope<'s>,
        target_page_id: u64,
    ) -> Option<pyro_js::Value<'s>> {
        let host = self.frames.upgrade()?;
        if !host.matches(self.page, &self.loader) || !host.has_frame(self.page) {
            return None;
        }
        for k in host.keys() {
            let Some(dom) = host.page_dom(k) else { continue };
            if dom.id() == target_page_id {
                if dom.is_disposed() || dom.is_detached() || host.container_removed(k) {
                    return None;
                }
                if !host.same_origin(self.page, k) {
                    return None;
                }
                return host.window_value(scope, self.page, k).ok();
            }
        }
        None
    }

    fn is_secure_context(&self) -> Option<bool> {
        let host = self.frames.upgrade()?;
        let nav = host.nav(self.page)?;
        Some(nav.with_url(|url| crate::window::frame_chain_secure(&host, self.page, url)))
    }

    fn embedder_trustworthy(&self) -> Option<bool> {
        let host = self.frames.upgrade()?;
        Some(crate::window::ancestor_trustworthy(&host, self.page))
    }

    fn frame_tree(&self) -> Vec<Rc<pyro_webapi::PageDom>> {
        let Some(host) = self.frames.upgrade() else { return Vec::new() };
        if !host.matches(self.page, &self.loader) {
            return Vec::new();
        }
        let mut out = Vec::new();
        collect_tree_pages(&host, Some(self.page), &mut out);
        out
    }
    fn browsing_context_group_pages(&self) -> Vec<Rc<pyro_webapi::PageDom>> {
        let Some(host) = self.frames.upgrade() else { return Vec::new() };
        if !host.matches(self.page, &self.loader) {
            return Vec::new();
        }
        let group = host.cluster_group.get();
        let mut out = Vec::new();
        collect_tree_pages(&host, Some(self.page), &mut out);
        let mut seen = vec![host.page];
        for peer in host.dom_group() {
            if peer.cluster_group.get() == group && !seen.contains(&peer.page) {
                seen.push(peer.page);
                collect_tree_pages(&peer, None, &mut out);
            }
        }
        if !host.popup.borrow().as_ref().is_some_and(|t| t.opener_cleared()) {
            let mut cur = host.opener.borrow().as_ref().and_then(std::rc::Weak::upgrade);
            while let Some(opener) = cur {
                if opener.cluster_group.get() != group || seen.contains(&opener.page) {
                    break;
                }
                seen.push(opener.page);
                collect_tree_pages(&opener, None, &mut out);
                for peer in opener.dom_group() {
                    if peer.cluster_group.get() == group && !seen.contains(&peer.page) {
                        seen.push(peer.page);
                        collect_tree_pages(&peer, None, &mut out);
                    }
                }
                if opener.popup.borrow().as_ref().is_some_and(|t| t.opener_cleared()) {
                    break;
                }
                cur = opener.opener.borrow().as_ref().and_then(std::rc::Weak::upgrade);
            }
        }
        out
    }

    fn top_level_origin(&self) -> Option<String> {
        let host = self.frames.upgrade()?;
        let origin = host.frame(FrameKey { page: self.page.page, child: None })?.origin;
        (origin != "null").then_some(origin)
    }

    fn refresh_frame_documents(&self, owners: &[pyro_dom::NodeId]) {
        let Some(host) = self.frames.upgrade() else { return };
        if !host.matches(self.page, &self.loader) {
            return;
        }
        let top = host.page_dom(FrameKey { page: self.page.page, child: None });
        crate::update_same_origin_frame_documents_of(&host, top.as_ref(), self.page, owners);
    }

    fn fetch_css_module(&self, url: &str) {
        let page = self.page;
        let loader = self.loader.clone();
        let url = url.to_owned();
        self.sched.post(TaskSource::Networking, move |b| {
            if b.doc(page).is_some_and(|d| d.main_frame.loader_id == loader) {
                b.fetch_css_module_for_shadow(page, url);
            }
        });
    }

    fn refresh_transition_frame_documents(&self) -> Vec<pyro_dom::geometry::TransitionFrame> {
        let Some(host) = self.frames.upgrade() else { return Vec::new() };
        if !host.matches(self.page, &self.loader) {
            return Vec::new();
        }
        let top = host.page_dom(FrameKey { page: self.page.page, child: None });
        crate::update_descendant_frame_documents_of(&host, top.as_ref(), self.page)
    }

    fn frame_detached(&self) -> bool {
        // Only a child frame can leave its page.
        self.page.child.is_some()
            && self.frames.upgrade().is_some_and(|host| host.with_frame(self.page, |_| ()).is_none())
    }

    fn focus_document_is_live(&self) -> bool {
        self.frames.upgrade().is_some_and(|host| {
            host.matches(self.page, &self.loader)
                && host.frame(self.page).and_then(|f| f.page_dom).is_some_and(|p| !p.is_disposed())
        })
    }

    fn is_focused(&self) -> bool {
        self.frames.upgrade().is_some_and(|host| host.is_focused(self.page, &self.loader))
    }

    fn ancestor_origins(&self) -> Vec<String> {
        self.frames
            .upgrade()
            .filter(|host| host.matches(self.page, &self.loader))
            .and_then(|host| host.nav(self.page))
            .map(|nav| nav.ancestor_origins())
            .unwrap_or_default()
    }

    fn window_has_focus(&self) -> bool {
        self.frames.upgrade().is_some_and(|host| host.document_has_focus(self.page, &self.loader))
    }

    fn request_focus(&self, target: pyro_webapi::FocusTarget, token: &pyro_webapi::FocusTransition) -> bool {
        self.frames.upgrade().is_some_and(|host| host.request_focus(self.page, &self.loader, target, token))
    }

    fn focus_child_frame(&self, owner: pyro_dom::NodeId, backward: bool) -> bool {
        let Some(host) = self.frames.upgrade().filter(|host| host.matches(self.page, &self.loader)) else {
            return false;
        };
        let Some(child_key) = host.owner(owner) else { return false };
        let Some(child_dom) = host.page_dom(child_key).filter(|p| !p.is_disposed()) else {
            return false;
        };
        pyro_webapi::input::focus_next_from(&child_dom, None, backward)
    }

    fn exit_frame_focus(&self, backward: bool) -> bool {
        let Some(host) = self.frames.upgrade().filter(|host| host.matches(self.page, &self.loader)) else {
            return false;
        };
        let Some((Some(parent_id), Some(owner))) = host.with_frame(self.page, |f| (f.parent.clone(), f.owner)) else {
            return false;
        };
        let Some(parent_key) = host.key(&parent_id) else { return false };
        let Some(parent_dom) = host.page_dom(parent_key).filter(|p| !p.is_disposed()) else {
            return false;
        };
        pyro_webapi::input::focus_next_from(&parent_dom, Some(owner), backward)
    }

    fn wants_link_hover(&self) -> bool {
        // Only a top-level document's rule sets start speculation, and only those with a pointer rule.
        self.page.child.is_none() && self.frames.upgrade().is_some_and(|host| host.pointer_rules.get())
    }

    fn link_hover(&self, link: Option<pyro_dom::NodeId>) {
        // Only a top-level document's rule sets start speculation (see `speculation_document_rules`).
        if self.page.child.is_some() {
            return;
        }
        let page = self.page;
        let loader = self.loader.clone();
        self.sched.post(TaskSource::UserInteraction, move |b| {
            if b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) {
                b.speculation_link_hover(page, link);
            }
        });
    }

    fn link_pointer_down(&self, link: pyro_dom::NodeId) {
        if self.page.child.is_some() {
            return;
        }
        let page = self.page;
        let loader = self.loader.clone();
        self.sched.post(TaskSource::UserInteraction, move |b| {
            if b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) {
                b.speculation_link_pointer_down(page, link);
            }
        });
    }

    fn post_task(&self, task: Box<dyn FnOnce()>) {
        let page = self.page;
        let frames = self.frames.clone();
        let loader = self.loader.clone();
        self.sched.post(TaskSource::DomManipulation, move |b| {
            let alive = b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader)
                || frames.upgrade().is_some_and(|h| h.frame(page).is_some_and(|f| f.loader_id == loader));
            if alive {
                task();
            }
        });
    }

    fn post_web_task(
        &self,
        priority: pyro_runtime::WebPrioritySource,
        delay: std::time::Duration,
        task: Box<dyn FnOnce()>,
    ) -> Option<Box<dyn FnOnce()>> {
        Some(self.sched.post_web_task(priority, delay, Box::new(move |_| task())))
    }

    fn post_web_continuation(
        &self,
        priority: pyro_runtime::WebPrioritySource,
        task: Box<dyn FnOnce()>,
    ) -> Option<Box<dyn FnOnce()>> {
        Some(self.sched.post_web_continuation(priority, Box::new(move |_| task())))
    }

    fn post_delayed_task(&self, delay: std::time::Duration, task: Box<dyn FnOnce()>) {
        let page = self.page;
        let frames = self.frames.clone();
        let loader = self.loader.clone();
        let task = std::cell::RefCell::new(Some(task));
        self.sched.set_timer(delay, false, true, move |b| {
            let alive = b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader)
                || frames.upgrade().is_some_and(|h| h.frame(page).is_some_and(|f| f.loader_id == loader));
            if alive {
                if let Some(task) = task.borrow_mut().take() {
                    task();
                }
            }
        });
    }

    fn fetch_media(
        &self,
        request: pyro_webapi::MediaRequest,
        done: Box<dyn FnOnce(Result<pyro_webapi::MediaResponse, String>)>,
    ) -> Option<pyro_webapi::MediaFetchHandle> {
        self.queue_media_fetch(crate::media::ElementRequest::Media(request), done)
    }

    fn fetch_text_track(
        &self, url: String, crossorigin: Option<String>, done: crate::media::MediaDone,
    ) -> Option<pyro_webapi::MediaFetchHandle> {
        self.queue_media_fetch(crate::media::ElementRequest::Track { url, crossorigin }, done)
    }

    fn set_media_timer(&self, delay: std::time::Duration, task: Box<dyn FnOnce()>) -> Option<u64> {
        let page = self.page;
        let loader = self.loader.clone();
        let task = std::cell::RefCell::new(Some(task));
        // Playback must not keep `run_until_idle` (or network idle) busy.
        let id = self.sched.set_timer(delay, false, false, move |b| {
            if b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) {
                let task = task.borrow_mut().take();
                if let Some(task) = task {
                    task();
                }
            }
        });
        Some(u64::from(id.0))
    }

    fn clear_media_timer(&self, id: u64) {
        if let Ok(id) = u32::try_from(id) {
            self.sched.clear_timer(pyro_runtime::TimerId(id));
        }
    }

    fn media_load_delay_released(&self) {
        let page = self.page;
        let loader = self.loader.clone();
        self.sched.post(TaskSource::Networking, move |b| {
            if b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) {
                b.maybe_fire_load(page);
            }
        });
    }

    fn claim_preload_resource(
        &self,
        request: pyro_webapi::PreloadClaimRequest,
        done: Box<dyn FnOnce(Option<Result<pyro_webapi::PreloadClaimResponse, String>>)>,
    ) -> bool {
        let page = self.page;
        let loader = self.loader.clone();
        self.sched.post(TaskSource::Networking, move |b| {
            let Some(frame) = b
                .doc(page)
                .filter(|p| p.main_frame.loader_id == loader)
                .map(|p| p.main_frame.clone())
            else {
                done(None);
                return;
            };
            let kind = match request.destination {
                pyro_net::csp::RequestDest::Font => crate::ResourceKind::Font,
                _ => crate::ResourceKind::Fetch,
            };
            let fetch_req = crate::FetchRequest {
                csp: request.csp,
                required_csp: None,
                required_connection_allowlist: None,
                initiator_origin: None,
                purpose: None,
                parser_priority: false,
                render_blocking: false,
                credentials: Some(request.credentials),
                post: None,
                url: request.url,
                kind,
                page: page.page,
                referrer: request.referrer,
                referrer_policy: Some(request.referrer_policy),
                frame_id: Some(frame.id.0),
                loader_id: Some(frame.loader_id.0),
                crossorigin: request.crossorigin.clone(),
                initiator: None,
                module: None,
                part: None,
                accept_signature: None,
                ch_width: None,
                integrity: request.integrity,
                initiator_url: None,
            };
            let done_cell = Rc::new(std::cell::RefCell::new(Some(done)));
            let make_completion = || -> crate::loader::FetchDone {
                let done_cb = done_cell.clone();
                Box::new(move |_, res| {
                    let Some(done) = done_cb.borrow_mut().take() else { return };
                    match res {
                        Ok(r) => done(Some(Ok(pyro_webapi::PreloadClaimResponse {
                            url: r.url,
                            status: r.status,
                            mime: r.mime,
                            charset: r.charset,
                            body: r.body.as_ref().clone(),
                            cors_same_origin: r.cors_same_origin,
                            opaque: r.opaque,
                        }))),
                        Err(e) => done(Some(Err(e))),
                    }
                })
            };
            let same_origin = frame.origin != "null" && crate::loader::origin_of(&fetch_req.url) == frame.origin;
            let retry_crossorigin = if kind == crate::ResourceKind::Fetch
                && same_origin
                && request.credentials == pyro_net::Credentials::SameOrigin
            {
                if fetch_req.crossorigin.as_deref() == Some("anonymous") {
                    Some(None)
                } else if fetch_req.crossorigin.is_none() {
                    Some(Some("anonymous".to_owned()))
                } else {
                    None
                }
            } else {
                None
            };
            match b.claim_preload(page, &fetch_req, make_completion()) {
                Ok(Some(cancel)) => cancel.disarm(),
                Ok(None) => {}
                Err(_) if retry_crossorigin.is_some() => {
                    let retry_req = crate::FetchRequest { crossorigin: retry_crossorigin.unwrap(), ..fetch_req };
                    match b.claim_preload(page, &retry_req, make_completion()) {
                        Ok(Some(cancel)) => cancel.disarm(),
                        Ok(None) => {}
                        Err(_) => {
                            if let Some(done) = done_cell.borrow_mut().take() {
                                done(None);
                            }
                        }
                    }
                }
                Err(_) => {
                    if let Some(done) = done_cell.borrow_mut().take() {
                        done(None);
                    }
                }
            }
        });
        true
    }

    fn navigate(&self, request: NavigationRequest) {
        self.start_navigation(request, None);
    }

    fn navigate_planned(
        &self,
        request: NavigationRequest,
        proceed: std::rc::Rc<dyn Fn() -> bool>,
    ) -> Option<NavigationRequest> {
        self.start_navigation(request, Some(proceed));
        None
    }
    fn popup_command(&self, popup: std::rc::Rc<pyro_webapi::PopupState>, command: pyro_webapi::PopupCommand) {
        let page = self.page;
        // The queue `navigate` uses, so this follows the popup's request.
        self.sched.post(TaskSource::Navigation, move |b| {
            b.emit(page.page, crate::PageEvent::PopupCommand { popup, command });
        });
    }

    fn close_window(&self) {
        let page = self.page;
        let loader = self.loader.clone();
        self.sched.post(TaskSource::Navigation, move |b| {
            // Only a popup is script-closable (Chrome: "Scripts may close
            // only the windows that were opened by them").
            if page.child.is_some() || !b.page(page.page).is_some_and(|p| p.script_closable) {
                return;
            }
            let Some(frame_id) =
                b.doc(page).filter(|p| p.main_frame.loader_id == loader).map(|p| p.main_frame.id.clone())
            else {
                return;
            };
            b.emit(page.page, crate::PageEvent::CloseRequested { frame_id });
        });
    }

    fn resize_window(&self, width: u32, height: u32) {
        let page = self.page;
        let loader = self.loader.clone();
        self.sched.post(TaskSource::DomManipulation, move |b| {
            // Only a popup's top-level context (the page checked its window features already).
            if page.child.is_some() || !b.page(page.page).is_some_and(|p| p.script_closable) {
                return;
            }
            if !b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) {
                return;
            }
            let Some(mut viewport) = b.page(page.page).map(|p| p.viewport.clone()) else { return };
            viewport.width = width;
            viewport.height = height;
            if let Some(p) = b.page_mut(page.page) {
                p.native_viewport = viewport.clone();
                p.frames.settings.borrow_mut().viewport = viewport.clone();
            }
            // (The window's `resize` event follows, as with a CDP metrics change.)
            let _ = b.set_viewport(page.page, viewport);
        });
    }

    fn file_chooser(&self, input: pyro_dom::NodeId, multiple: bool) {
        let page = self.page;
        let loader = self.loader.clone();
        self.sched.post(TaskSource::UserInteraction, move |b| {
            let Some(frame_id) =
                b.doc(page).filter(|p| p.main_frame.loader_id == loader).map(|p| p.main_frame.id.clone())
            else {
                return;
            };
            b.emit(page.page, crate::PageEvent::FileChooserOpened { frame_id, input, multiple });
        });
    }

    fn javascript_dialog(
        &self,
        kind: &'static str,
        message: String,
        default_prompt: Option<String>,
        url: String,
    ) -> Option<pyro_webapi::DialogAnswer> {
        // A live document's dialog may block in the embedder (its observer).
        let observer = self.observer.borrow().clone();
        let reported = crate::reported_page(&self.observer, self.page.page);
        let frame = self
            .frames
            .upgrade()
            .filter(|host| host.matches(self.page, &self.loader))
            .and_then(|host| host.with_frame(self.page, |f| f.id.clone()));
        // (A prerender nobody activated shows no dialog: HTML "restricted while prerendering".)
        if let (Some(observer), Some(frame)) = (observer.filter(|_| reported != crate::prerender::SILENT_PAGE), frame) {
            let answer =
                observer.javascript_dialog(reported, &frame, &url, kind, &message, default_prompt.as_deref());
            if answer.is_some() {
                return answer;
            }
        }
        let page = self.page;
        let loader = self.loader.clone();
        self.sched.post(TaskSource::UserInteraction, move |b| {
            let Some(frame_id) =
                b.doc(page).filter(|p| p.main_frame.loader_id == loader).map(|p| p.main_frame.id.clone())
            else {
                return;
            };
            b.emit(
                page.page,
                crate::PageEvent::JavascriptDialogOpening {
                    frame_id: frame_id.clone(),
                    kind: kind.into(),
                    message,
                    default_prompt,
                },
            );
            b.emit(page.page, crate::PageEvent::JavascriptDialogClosed { frame_id });
        });
        None
    }

    fn download(&self, request: pyro_webapi::DownloadRequest) {
        // HTML "download the hyperlink" fires a cancelable `navigate` event (push, `downloadRequest` the
        // attribute value) at the Navigation API: a `preventDefault()` cancels the download, an
        // `intercept()` turns it into a same-document navigation that downloads nothing; otherwise the
        // download goes on without `navigatesuccess` or `navigateerror`.
        let host = self.frames.upgrade().filter(|host| host.matches(self.page, &self.loader));
        if let Some((host, nav)) = host.as_ref().and_then(|host| Some((host, host.nav(self.page)?))) {
            let source = crate::nav::NavigateSource {
                element: request.source.and_then(|el| Some((host.frame(self.page)?.page_dom.clone()?, el))),
                user_initiated: request.user_initiated,
                download: Some(request.filename.clone()),
                ..Default::default()
            };
            match nav.navigate_event_from("push", &request.url, &source) {
                crate::nav::NavigateDecision::Cancel => return,
                crate::nav::NavigateDecision::Intercept => {
                    nav.commit_intercepted(&request.url, "push");
                    return;
                }
                crate::nav::NavigateDecision::Proceed => {}
            }
        }
        let page = self.page;
        let loader = self.loader.clone();
        self.sched.post(TaskSource::Navigation, move |b| {
            if b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) {
                b.start_download(page, request);
            }
        });
    }

    fn document_reopened(&self) {
        // At once, not in the task below: a navigation the same script
        // starts commits against the opened document.
        let host = self.frames.upgrade().filter(|host| host.matches(self.page, &self.loader));
        let nav = host.as_ref().and_then(|host| host.nav(self.page));
        if let Some(nav) = nav {
            nav.document_opened();
            // The open took the entry document's URL: the frame's current
            // history entry and location follow (HTML "URL and history
            // update steps", replacing the entry).
            let url = host.as_ref().and_then(|host| host.page_dom(self.page)).and_then(|page| {
                let dom = page.dom.borrow();
                let url = dom.document_data(page.document()).ok().map(|d| d.url.to_string());
                url
            });
            if let Some(url) = url.filter(|url| *url != nav.url()) {
                nav.document_opened_url(&url);
            }
        }
        // A child frame's opened document is loading again at once: its container's document
        // does not fire `load` before it does (`Browser::maybe_fire_load` reads the child's
        // flags; the task below resets the rest), as when a parent's script writes an external
        // script into it (WPT document-write/iframe_005).
        if let (Some(host), Some(id)) = (host.as_ref(), self.page.child) {
            if let Some(child) = host.children.borrow_mut().get_mut(&id) {
                child.main_frame.dom_content_loaded = false;
                child.main_frame.loaded = false;
            }
        }
        let sync_leaving = host
            .as_ref()
            .and_then(|host| host.nav(self.page))
            .is_some_and(|nav| nav.leaving_document());
        let page = self.page;
        let loader = self.loader.clone();
        self.sched.post(TaskSource::DomManipulation, move |b| {
            if b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) {
                b.document_reopened(page, sync_leaving);
            }
        });
    }

    fn stop_loading(&self) {
        // At once: the parser and the load steps check the count before
        // they go on, even within the script's own parser task.
        let host = self.frames.upgrade().filter(|host| host.matches(self.page, &self.loader));
        if let Some(page) = host.as_ref().and_then(|host| host.page_dom(self.page)) {
            if page.ready_state(page.document()) == "loading" {
                page.set_parser_aborted(true);
            }
        }
        if let Some(nav) = host.as_ref().and_then(|host| host.nav(self.page)) {
            nav.abort_document();
        }
        let page = self.page;
        let loader = self.loader.clone();
        self.sched.post(TaskSource::Navigation, move |b| {
            if b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) {
                b.stop_loading(page);
            }
        });
    }

    fn document_closed(&self) -> bool {
        let page = self.page;
        let loader = self.loader.clone();
        self.sched.post(TaskSource::DomManipulation, move |b| {
            if b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) {
                b.finish_written_document(page);
            }
        });
        true
    }

    fn streamed_script(&self, node: pyro_dom::NodeId, live: Rc<dyn Fn() -> bool>, ready: pyro_webapi::page::StreamScriptReady) {
        let page = self.page;
        let loader = self.loader.clone();
        self.sched.post(TaskSource::Networking, move |b| {
            if live() && b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) {
                b.fetch_streamed_script(page, node, live, ready);
            } else {
                ready(Box::new(|done| done()));
            }
        });
    }

    fn written_script_queued(&self) -> bool {
        let page = self.page;
        let loader = self.loader.clone();
        self.sched.post(TaskSource::Networking, move |b| {
            if b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) {
                b.prepare_written_scripts(page);
            }
        });
        true
    }

    fn network_delivery(&self, id: pyro_net::RequestId, frontier: pyro_net::NetworkDelivery) {
        // Clone the observer out of the cell first, as `emit_to` does: the
        // callback must not run under the cell borrow.
        let observer = self.observer.borrow().clone();
        let page = crate::reported_page(&self.observer, self.page.page);
        if let Some(observer) = observer.filter(|_| page != crate::prerender::SILENT_PAGE) {
            observer.on_network_delivery(page, self.context, &self.loader, id, frontier);
        }
    }

    fn worker_event(&self, event: pyro_webapi::WorkerEvent) {
        let observer = self.observer.borrow().clone();
        let page = crate::reported_page(&self.observer, self.page.page);
        if let Some(observer) = observer.filter(|_| page != crate::prerender::SILENT_PAGE) {
            observer.on_worker_event(page, event);
        }
    }

    fn request_animation_frame(&self) {
        if let Some(host) = self.frames.upgrade() {
            if host.matches(self.page, &self.loader) {
                if let Some(realm) = host.with_frame(self.page, |f| f.main_realm().cloned()).flatten() {
                    crate::window::request_frame(&realm);
                }
            }
        }
    }

    fn animation_frame_pending(&self) -> bool {
        let Some(host) = self.frames.upgrade() else { return false };
        if !host.matches(self.page, &self.loader) {
            return false;
        }
        let Some(realm) = host.with_frame(self.page, |f| f.main_realm().cloned()).flatten() else { return false };
        crate::window::animation_frame_pending(&realm)
    }

    fn request_rendering_frame(&self) {
        if let Some(host) = self.frames.upgrade() {
            if host.matches(self.page, &self.loader) {
                if let Some(realm) = host.with_frame(self.page, |f| f.main_realm().cloned()).flatten() {
                    crate::window::request_rendering_frame(&realm);
                }
            }
        }
    }

    fn iframe_connected(&self, node: pyro_dom::NodeId) {
        if let Some(host) = self.frames.upgrade() {
            if let Err(e) = host.connected(self.page, &self.loader, node) {
                if let Some(realm) = host.with_frame(self.page, |f| f.main_realm().cloned()).flatten() {
                    if let Ok(scope) = realm.scope() {
                        scope.report_exception(&e);
                    }
                }
            }
        }
    }
    fn script_connected(&self, node: pyro_dom::NodeId) {
        if let Some(host) = self.frames.upgrade() {
            if host.matches(self.page, &self.loader) {
                if let Some(frame) = host.frame(self.page) {
                    crate::loader::prepare_inserted_script(&frame, self.page, node, &self.sched);
                }
            }
        }
    }
    fn scroll_frame_into_view(&self) {
        let Some(host) = self.frames.upgrade() else { return };
        let mut key = self.page;
        while key.child.is_some() {
            let owner = host.with_frame(key, |f| f.owner).flatten();
            let parent = host.parent_key(key);
            if parent == key {
                break;
            }
            if let (Some(owner), Some(parent_dom)) = (owner, host.page_dom(parent)) {
                pyro_webapi::layout_api::scroll_element_into_view(&parent_dom, owner);
            }
            key = parent;
        }
    }
    fn frame_viewport_placement(&self) -> Option<(f64, f64, f64, f64)> {
        let host = self.frames.upgrade()?;
        let (parent_id, owner, child) = host.with_frame(self.page, |f| (f.parent.clone(), f.owner, f.page_dom.clone()))?;
        let parent_key = host.key(&parent_id?)?;
        let parent_dom = host.page_dom(parent_key)?;
        let child_dom = child?;
        pyro_webapi::layout_api::svg_subdoc_placement(&parent_dom, owner?, &child_dom)
    }
    fn iframe_disconnected(&self, node: pyro_dom::NodeId) {
        let Some(host) = self.frames.upgrade() else { return };
        if !host.matches(self.page, &self.loader) {
            return;
        }
        let Some(key) = host.owner(node).filter(|k| host.parent_key(*k) == self.page) else { return };
        disconnect_child_frame(&host, self.page, &self.loader, node, key);
    }
    fn object_disconnected(&self, node: pyro_dom::NodeId) {
        let Some(host) = self.frames.upgrade() else { return };
        if !host.matches(self.page, &self.loader) {
            return;
        }
        let Some(key) = host.owner(node).filter(|k| host.parent_key(*k) == self.page) else { return };
        let (page, loader) = (self.page, self.loader.clone());
        let weak_host = self.frames.clone();
        host.sched.post(pyro_runtime::TaskSource::DomManipulation, move |_| {
            let Some(host) = weak_host.upgrade() else { return };
            if !host.matches(page, &loader) {
                return;
            }
            if host.owner(node) == Some(key) {
                disconnect_child_frame(&host, page, &loader, node, key);
            }
        });
    }
    fn iframe_attribute_changed(&self, node: pyro_dom::NodeId, attr: pyro_webapi::IframeAttribute) {
        let Some(host) = self.frames.upgrade() else { return };
        if !host.matches(self.page, &self.loader) {
            return;
        }
        let Some((owner_host, key)) = host
            .owner_in_group(node)
            .filter(|(h, k)| !Rc::ptr_eq(h, &host) || h.parent_key(*k) == self.page)
        else {
            return;
        };
        // The container's `name` names its child navigable when that is created only: a later
        // change leaves the child's `window.name` as it is (as in Chrome; WPT
        // nested-browsing-contexts/name-attribute).
        if attr != pyro_webapi::IframeAttribute::Name && attr != pyro_webapi::IframeAttribute::Sandbox {
            if owner_host.frame(key).is_some() {
                owner_host.queue_attributes(key, None);
            }
        }
    }
    fn frame_document_value<'s>(
        &self,
        scope: &pyro_js::Scope<'s>,
        node: pyro_dom::NodeId,
    ) -> pyro_js::JsResult<Option<pyro_js::Value<'s>>> {
        let Some(host) = self.frames.upgrade() else { return Ok(Some(scope.null())) };
        let Some((owner_host, key)) = host.owner_in_group(node) else { return Ok(Some(scope.null())) };
        if owner_host.container_removed(key) {
            return Ok(Some(scope.null()));
        }
        if Rc::ptr_eq(&owner_host, &host) {
            host.document_value(scope, self.page, key).map(Some)
        } else {
            owner_host.document_value_across(scope, &host, self.page, key).map(Some)
        }
    }
    fn frame_page_dom(&self, node: pyro_dom::NodeId) -> Option<Rc<PageDom>> {
        let host = self.frames.upgrade()?;
        let (owner_host, key) = host.owner_in_group(node)?;
        if owner_host.container_removed(key) {
            return None;
        }
        owner_host.page_dom(key)
    }
    fn frame_margins(&self) -> (Option<f32>, Option<f32>) {
        let Some(host) = self.frames.upgrade() else { return (None, None) };
        let Some((parent_id, owner)) = host
            .frame(self.page)
            .and_then(|f| Some((f.parent.clone()?, f.owner?)))
        else {
            return (None, None);
        };
        let Some(parent_key) = host.key(&parent_id) else { return (None, None) };
        let Some(parent_page) = host.page_dom(parent_key) else { return (None, None) };
        let Ok(dom) = parent_page.dom.try_borrow() else { return (None, None) };
        let parse = |attr: &str| -> Option<f32> {
            let val = dom.get_attribute(owner, attr).ok()??;
            let bytes = val.trim_start_matches(|c: char| c.is_ascii_whitespace()).as_bytes();
            let (neg, rest) = match bytes.first() {
                Some(b'+') => (false, &bytes[1..]),
                Some(b'-') => (true, &bytes[1..]),
                _ => (false, bytes),
            };
            let mut acc: i64 = 0;
            let mut any = false;
            for &b in rest {
                if !b.is_ascii_digit() {
                    break;
                }
                any = true;
                acc = acc.saturating_mul(10).saturating_add((b - b'0') as i64);
            }
            if !any {
                return None;
            }
            if neg && acc > 0 {
                return None;
            }
            Some(acc as f32)
        };
        (parse("marginwidth"), parse("marginheight"))
    }
    fn frame_scrolling_disabled(&self) -> bool {
        let Some(host) = self.frames.upgrade() else { return false };
        let Some((parent_id, owner)) = host.frame(self.page).and_then(|f| Some((f.parent.clone()?, f.owner?))) else {
            return false;
        };
        let Some(parent_key) = host.key(&parent_id) else { return false };
        let Some(parent_page) = host.page_dom(parent_key) else { return false };
        let Ok(dom) = parent_page.dom.try_borrow() else { return false };
        dom.get_attribute(owner, "scrolling").ok().flatten().is_some_and(|v| {
            let v = v.trim();
            v.eq_ignore_ascii_case("no") || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("noscroll")
        })
    }
    fn autofocus_same_origin_ancestors(&self) -> bool {
        let Some(host) = self.frames.upgrade() else { return true };
        let Some(my_origin) = host.frame(self.page).map(|f| f.origin.clone()) else {
            return true;
        };
        let mut cur = self.page;
        for _ in 0..64 {
            let Some(parent_id) = host.frame(cur).and_then(|f| f.parent.clone()) else {
                return true;
            };
            let Some(parent_key) = host.key(&parent_id) else {
                return false;
            };
            let Some(parent_origin) = host.frame(parent_key).map(|f| f.origin.clone()) else {
                return false;
            };
            if parent_origin != my_origin {
                return false;
            }
            cur = parent_key;
        }
        true
    }
    fn sibling_realms(&self, scope: &pyro_js::Scope<'_>) -> Vec<pyro_js::Realm> {
        let Some(host) = self.frames.upgrade().filter(|h| h.has_children() || h.has_retired() || !h.dom_peers.borrow().is_empty()) else {
            return Vec::new();
        };
        host.sibling_realms(self.page, scope.realm_id())
    }
    fn foreign_child_window<'s>(
        &self,
        scope: &pyro_js::Scope<'s>,
        key: &str,
    ) -> pyro_js::JsResult<Option<pyro_js::Value<'s>>> {
        let Some(host) = self.frames.upgrade() else { return Ok(None) };
        let Some(window) = scope.global_data::<crate::window::Window>() else { return Ok(None) };
        let (Some(from), Some(from_key)) = (window.frame_host(), window.frame_key()) else { return Ok(None) };
        host.foreign_child(scope, self.page, key, (&from, from_key))
    }
    fn opener_window<'s>(&self, scope: &pyro_js::Scope<'s>) -> pyro_js::JsResult<pyro_js::Value<'s>> {
        match self.frames.upgrade() {
            Some(host) if host.matches(self.page, &self.loader) => host.opener_window(scope, self.page),
            _ => Ok(scope.null()),
        }
    }
    fn opener_page(&self) -> Option<Rc<PageDom>> {
        if self.page.child.is_some() {
            return None;
        }
        let host = self.frames.upgrade()?;
        if !host.matches(self.page, &self.loader) {
            return None;
        }
        let opener = host.opener.borrow().as_ref().and_then(std::rc::Weak::upgrade)?;
        let target = host
            .opener_frame
            .get()
            .filter(|k| k.page == opener.page && opener.frame(*k).is_some())
            .unwrap_or_else(|| FrameKey::from(opener.page));
        opener.page_dom(target)
    }
    fn is_auxiliary_browsing_context(&self) -> bool {
        self.page.child.is_none()
            && self
                .frames
                .upgrade()
                .is_some_and(|host| host.opener.borrow().as_ref().and_then(std::rc::Weak::upgrade).is_some())
    }

    fn coop_side(&self) -> Option<Rc<dyn std::any::Any>> {
        let host = self.frames.upgrade()?;
        if !host.matches(self.page, &self.loader) {
            return None;
        }
        Some(Rc::new(crate::coop_report::CoopSide { host: Rc::downgrade(&host), key: self.page }))
    }

    fn blank_navigation_coop(&self) -> Option<Box<dyn std::any::Any>> {
        let host = self.frames.upgrade()?;
        Some(Box::new(crate::loader::coop_of_blank_navigation_in(&host, self.page)))
    }

    fn coop_access(
        &self,
        scope: &pyro_js::Scope<'_>,
        target: &Rc<pyro_webapi::PageDom>,
        target_side: &dyn std::any::Any,
        property: &str,
        called: bool,
    ) {
        let Some(host) = self.frames.upgrade().filter(|h| h.matches(self.page, &self.loader)) else { return };
        let Some(side) = target_side.downcast_ref::<crate::coop_report::CoopSide>() else { return };
        crate::coop_report::access(&host, self.page, scope, target, side, property, called);
    }

    fn coop_forces_noopener(&self) -> bool {
        match self.frames.upgrade() {
            Some(host) if host.matches(self.page, &self.loader) => host.coop_forces_noopener(self.page),
            _ => false,
        }
    }

    fn target_window<'s>(&self, scope: &pyro_js::Scope<'s>, name: &str) -> Option<pyro_js::Value<'s>> {
        let host = self.frames.upgrade()?;
        if !host.matches(self.page, &self.loader) {
            return None;
        }
        let key = match host.ancestor_target(self.page, name, false) {
            Some(ancestor) => ancestor?,
            None => host.named_frame(self.page, name)?,
        };
        if let Some(child) = key.child {
            host.set_child_opener(child, self.page);
        }
        match host.window_value(scope, self.page, key) {
            Ok(v) => Some(v),
            Err(e) => {
                scope.report_exception(&e);
                None
            }
        }
    }

    fn frame_window<'s>(&self, scope: &pyro_js::Scope<'s>, node: pyro_dom::NodeId) -> Option<pyro_js::Value<'s>> {
        let host = self.frames.upgrade()?;
        if !host.matches(self.page, &self.loader) {
            return None;
        }
        let (owner_host, key) = host.owner_in_group(node)?;
        if owner_host.container_removed(key) && !owner_host.page_dom(key).is_some_and(|d| d.in_unload()) {
            return None;
        }
        let result = if Rc::ptr_eq(&owner_host, &host) {
            host.window_value(scope, self.page, key)
        } else {
            owner_host.foreign_window(scope, key, (&host, self.page))
        };
        match result {
            Ok(v) => Some(v),
            Err(e) => {
                scope.report_exception(&e);
                None
            }
        }
    }

    fn named_child_window<'s>(&self, scope: &pyro_js::Scope<'s>, name: &str) -> Option<Option<pyro_js::Value<'s>>> {
        if name.is_empty() {
            return None;
        }
        let host = self.frames.upgrade()?;
        let hash = pyro_dom::window_name_hash(name.encode_utf16());
        if !host.child_name_may_exist(hash) {
            return None;
        }
        if !host.matches(self.page, &self.loader) {
            return None;
        }
        let child = host
            .document_tree_child_keys(self.page)
            .into_iter()
            .find(|&c| !host.container_removed(c) && host.with_frame(c, |f| f.name == name).unwrap_or(false))?;
        if host.same_origin_domain(self.page, child) {
            host.window_value_for_incumbent(scope, self.page, child).ok().map(Some)
        } else {
            Some(None)
        }
    }

    fn named_child_may_exist(&self, hash: u64) -> bool {
        let Some(host) = self.frames.upgrade() else { return false };
        if !host.child_name_may_exist(hash) {
            return false;
        }
        if !host.matches(self.page, &self.loader) {
            return false;
        }
        host.document_tree_child_keys(self.page).into_iter().any(|c| {
            !host.container_removed(c)
                && host.with_frame(c, |f| !f.name.is_empty() && pyro_dom::window_name_hash(f.name.encode_utf16()) == hash).unwrap_or(false)
        })
    }

    fn remote_poster(&self) -> Option<RemotePoster> {
        let handle = self.handle.clone();
        let page = self.page;
        let loader = self.loader.clone();
        Some(Arc::new(move |task| {
            let loader = loader.clone();
            let _ = handle.post(move |b| {
                if b.has_live_loader(page, &loader) {
                    task();
                } else {
                    b.defer_bfcache_task_for_loader(page.page, &loader, task);
                }
            });
        }))
    }

    fn thread_poster(&self) -> Option<RemotePoster> {
        let handle = self.handle.clone();
        Some(Arc::new(move |task| {
            let _ = handle.post(move |_| task());
        }))
    }
}

impl Browser {
    pub(crate) fn create_document_bindings(
        &self,
        page: FrameKey,
        url: &str,
        loader: &LoaderId,
        allow_sticky_activation: bool,
    ) -> Result<Rc<PageDom>, JsError> {
        let state = self.page(page.page).ok_or(JsError::ContextDestroyed)?;
        let settings = crate::frames::Settings {
            local: self
                .contexts
                .iter()
                .find(|c| c.id == state.context)
                .ok_or(JsError::ContextDestroyed)?
                .local_storage
                .clone(),
            services: self.context_services(state.context).ok_or(JsError::ContextDestroyed)?,
            max_touch_points: state.max_touch_points,
            window_hidden: state.window_hidden,
            session: state.session_storage.clone(),
            net: self.context_net(state.context).cloned(),
            viewport: state.viewport.clone(),
            window_chrome: state.frames.settings.borrow().window_chrome,
            script_sizable: state.frames.settings.borrow().script_sizable,
            user_agent: state.user_agent_override.clone(),
            extra_headers: state.extra_http_headers.clone(),
            cache_disabled: state.cache_disabled,
            bypass_service_worker: state.bypass_service_worker,
            scripts: state.init_scripts.clone(),
            bindings: state.bindings.clone(),
        };
        *state.frames.settings.borrow_mut() = settings;
        if page.child.is_none() {
            *state.frames.root.borrow_mut() = state.main_frame.clone();
        }
        let dom = create(&state.frames, page, url, loader, allow_sticky_activation)?;
        // HTML "prerendering": every document of a prerender's tree, until it is activated.
        if state.prerender.is_some() {
            dom.set_prerendering(true);
        }
        if page.child.is_none() {
            if let Some(ticket) = &state.popup {
                ticket.attach_page(&dom);
            }
        }
        Ok(dom)
    }

    pub(crate) fn drain_dom_resources(&mut self, page: FrameKey) {
        let Some(host) = self.page(page.page).map(|p| p.frames.clone()) else { return };
        // CSP3 §6.3.2: a `<base>` the parser or a script made is checked against `base-uri` before the
        // requests it retargets (one `RefCell` read without one waiting).
        if host.dom.borrow().has_pending_base_checks() {
            for key in host.keys() {
                if let Some(bindings) = host.page_dom(key) {
                    pyro_webapi::csp::resolve_base_uri(&bindings);
                }
            }
        }
        self.apply_same_document_url(page);
        host.connect_rendered_objects(|parent| self.apply_same_document_url(parent));
        self.fetch_rendered_objects(&host);
        self.resume_lazy_frames(&host);
        host.refresh_media_visibility();
        let peers = host.dom_group();
        // Every frame's lazy and responsive images: check root directly and scan children once
        // so frames without deferred/offer/responsive images pay no per-frame doc lookup.
        self.fetch_rendered_images(page);
        self.reselect_responsive_images(page);
        if host.has_children() {
            let mut deferred_or_offer: crate::frames::FrameKeys = Default::default();
            let mut responsive: crate::frames::FrameKeys = Default::default();
            {
                let children = host.children.borrow();
                for (&id, d) in children.iter() {
                    let k = FrameKey { page: page.page, child: Some(id) };
                    if d.images.has_offers_or_deferred() {
                        deferred_or_offer.push(k);
                    }
                    if d.images.has_responsive() {
                        responsive.push(k);
                    }
                }
            }
            for k in deferred_or_offer {
                self.fetch_rendered_images(k);
            }
            for k in responsive {
                self.reselect_responsive_images(k);
            }
        }
        for peer in &peers {
            for key in peer.keys() {
                self.fetch_rendered_images(key);
            }
        }
        // Runs at every checkpoint: leave early when nothing is queued.
        let (iframe_events, resource_events) = {
            let dom = host.dom.borrow();
            (dom.has_iframe_events() || dom.has_media_events(), dom.has_resource_events())
        };
        if !iframe_events && !resource_events {
            return;
        }
        // Parser mutations have no native-callback boundary: flush before scripts.
        if iframe_events {
            for key in host.keys() {
                self.apply_same_document_url(key);
                if let Some(bindings) = host.page_dom(key) {
                    bindings.flush_iframe_events();
                }
            }
        }
        if !resource_events {
            return;
        }
        let events = host.dom.borrow_mut().take_resource_events();
        let mut has_unlinked = false;
        let mut has_img = false;
        for event in &events {
            if event.kind == pyro_dom::script::ResourceKind::Stylesheet
                && event.reason == pyro_dom::script::ResourceReason::Unlinked
            {
                has_unlinked = true;
            } else if event.kind == pyro_dom::script::ResourceKind::Img {
                has_img = true;
            }
        }
        // Links whose `rel` lost `stylesheet` since the last drain: one that has it back is a new
        // stylesheet link (`ResourceReason::Unlinked`).
        let unlinked: rustc_hash::FxHashSet<pyro_dom::NodeId> = if has_unlinked {
            events
                .iter()
                .filter(|event| {
                    event.kind == pyro_dom::script::ResourceKind::Stylesheet
                        && event.reason == pyro_dom::script::ResourceReason::Unlinked
                })
                .map(|event| event.node)
                .collect()
        } else {
            Default::default()
        };
        let mut stylesheet_nodes = rustc_hash::FxHashSet::default();
        let mut image_nodes = rustc_hash::FxHashSet::default();
        // `<img>`s this drain has only insertion events for (`Browser::image_inserted`).
        let image_inserted_only: rustc_hash::FxHashSet<pyro_dom::NodeId> = if has_img {
            let mut other = rustc_hash::FxHashSet::default();
            for event in &events {
                if event.kind == pyro_dom::script::ResourceKind::Img
                    && event.reason != pyro_dom::script::ResourceReason::Connected
                {
                    other.insert(event.node);
                }
            }
            events
                .iter()
                .filter(|event| event.kind == pyro_dom::script::ResourceKind::Img)
                .map(|event| event.node)
                .filter(|node| !other.contains(node))
                .collect()
        } else {
            Default::default()
        };
        let mut preload_nodes = rustc_hash::FxHashSet::default();
        // `<style>` elements processed by this drain (a parsed one's
        // insertion and pop come together): once each, until removed.
        let mut style_nodes = rustc_hash::FxHashSet::default();
        // Pre-index document -> frame key once instead of scanning `keys()` per event (O(E * F) -> O(E + F)).
        let host_docs: smallvec::SmallVec<[(Option<pyro_dom::NodeId>, FrameKey); 8]> = host
            .keys()
            .into_iter()
            .map(|key| (host.with_frame(key, |f| f.document).flatten(), key))
            .collect();
        let mut peer_docs: Option<Vec<(Rc<crate::frames::FrameHost>, smallvec::SmallVec<[(Option<pyro_dom::NodeId>, FrameKey); 4]>)>> = None;
        let mut last_doc: Option<(Option<pyro_dom::NodeId>, Rc<crate::frames::FrameHost>, FrameKey)> = None;
        let mut deferred: Vec<pyro_dom::script::ResourceEvent> = Vec::new();
        let mut img_targets: smallvec::SmallVec<[FrameKey; 4]> = smallvec::SmallVec::new();
        for event in events {
            let document = host.dom.borrow().owner_document(event.node).ok().flatten();
            let resolved = if let Some((cached_doc, ref cached_host, cached_key)) = last_doc {
                if cached_doc == document {
                    Some((cached_host.clone(), cached_key))
                } else {
                    None
                }
            } else {
                None
            };
            let found = resolved.or_else(|| {
                if let Some(&(_, key)) = host_docs.iter().find(|(d, _)| *d == document) {
                    last_doc = Some((document, host.clone(), key));
                    Some((host.clone(), key))
                } else if !peers.is_empty() {
                    let pdocs = peer_docs.get_or_insert_with(|| {
                        peers
                            .iter()
                            .map(|p| {
                                let docs = p
                                    .keys()
                                    .into_iter()
                                    .map(|key| (p.with_frame(key, |f| f.document).flatten(), key))
                                    .collect();
                                (p.clone(), docs)
                            })
                            .collect()
                    });
                    pdocs.iter().find_map(|(p, docs)| {
                        docs.iter().find(|(d, _)| *d == document).map(|&(_, key)| {
                            last_doc = Some((document, p.clone(), key));
                            (p.clone(), key)
                        })
                    })
                } else {
                    None
                }
            });
            let Some((frame_host, target)) = found
            else {
                // A document without a frame (createHTMLDocument, template contents) runs no
                // script: a script prepared at its insertion and moved here since lets go of
                // what prepare stashed (and the node it pinned).
                if event.kind == pyro_dom::script::ResourceKind::Script {
                    let _ = host.dom.borrow_mut().take_prepared_script(event.node);
                } else if event.kind == pyro_dom::script::ResourceKind::Img {
                    // HTML: adopting an `<img>` into an inactive document rejects pending `decode()` calls.
                    for h in std::iter::once(&host).chain(peers.iter()) {
                        for key in h.keys() {
                            if let Some(bindings) = h.page_dom(key) {
                                bindings.reject_image_decodes(event.node);
                            }
                        }
                    }
                } else if event.kind == pyro_dom::script::ResourceKind::StyleText
                    && (event.reason == pyro_dom::script::ResourceReason::Removed
                        || host.dom.borrow().is_connected(event.node).unwrap_or(false))
                {
                    // HTML: connected `<style>` elements load `@import`s even without a browsing context.
                    let target = FrameKey::from(host.page);
                    if event.reason == pyro_dom::script::ResourceReason::Removed {
                        style_nodes.remove(&event.node);
                        self.style_element_event(target, event.node, event.reason);
                    } else if !style_nodes.contains(&event.node)
                        && self.style_element_event(target, event.node, event.reason)
                    {
                        style_nodes.insert(event.node);
                    }
                }
                continue;
            };
            // A popup's initial about:blank document exists before the embedder registers its page
            // (`Browser::create_page_with`): an `<img>` the opener inserted into it meanwhile has no
            // document state to load for yet. The event waits in the queue for the drain after that.
            // So does a `<meta http-equiv=refresh>` it was given (WPT
            // coop-same-origin-allow-popups-document-write): its refresh starts with the page.
            let waits = matches!(
                event.kind,
                pyro_dom::script::ResourceKind::Img
                    | pyro_dom::script::ResourceKind::Meta
                    | pyro_dom::script::ResourceKind::Script
                    | pyro_dom::script::ResourceKind::Stylesheet
            );
            if waits && self.doc(target).is_none() {
                deferred.push(event);
                continue;
            }
            self.apply_same_document_url(target);
            let Some(bindings) = frame_host.page_dom(target) else {
                if event.kind == pyro_dom::script::ResourceKind::Script {
                    let _ = host.dom.borrow_mut().take_prepared_script(event.node);
                }
                continue;
            };
            if event.kind == pyro_dom::script::ResourceKind::Stylesheet {
                if stylesheet_nodes.insert(event.node) {
                    self.stylesheet_event(target, event.node, unlinked.contains(&event.node));
                }
            } else if event.kind == pyro_dom::script::ResourceKind::Img {
                if image_nodes.insert(event.node) {
                    // HTML: setting `src`/`srcset` restarts the request even for the same URL
                    // (a relevant mutation; a CORS or referrer policy state change is found by
                    // `image_event_with` itself).
                    let restart = event.reason == pyro_dom::script::ResourceReason::SourceChanged;
                    if image_inserted_only.contains(&event.node) {
                        self.image_inserted(target, event.node);
                    } else {
                        self.image_event_with(target, event.node, restart);
                    }
                    if !img_targets.contains(&target) {
                        img_targets.push(target);
                    }
                }
            } else if event.kind == pyro_dom::script::ResourceKind::Object {
                if image_nodes.insert(event.node) {
                    self.object_event(target, event.node);
                }
            } else if event.kind == pyro_dom::script::ResourceKind::Embed {
                if image_nodes.insert(event.node) {
                    self.embed_event(target, event.node);
                }
            } else if event.kind == pyro_dom::script::ResourceKind::Template {
                if event.reason != pyro_dom::script::ResourceReason::Removed {
                    self.template_src_event(target, event.node);
                }
            } else if event.kind == pyro_dom::script::ResourceKind::Preload {
                if preload_nodes.insert(event.node) {
                    self.preload_event(target, event.node);
                }
            } else if event.kind == pyro_dom::script::ResourceKind::Script {
                // Script-inserted (or `src`-changed) scripts: "already
                // started" makes repeats of one element no-ops. A removal concerns only a
                // speculation rules script (the DOM queues no other): its rule set goes.
                if event.reason == pyro_dom::script::ResourceReason::Removed {
                    self.speculation_script_removed(target, event.node);
                    self.web_bundle_script_removed(target, event.node);
                } else {
                    self.script_event(target, event.node);
                }
            } else if event.kind == pyro_dom::script::ResourceKind::SvgImage {
                if image_nodes.insert(event.node) {
                    self.svg_image_event(target, event.node);
                }
            } else if event.kind == pyro_dom::script::ResourceKind::SvgUse {
                pyro_webapi::svg_use::update(&bindings, event.node);
                self.svg_use_event(target, event.node);
            } else if event.kind == pyro_dom::script::ResourceKind::Meta {
                // HTML post-insertion steps for `<meta>`: referrer policy, default-style, and refresh.
                if event.reason == pyro_dom::script::ResourceReason::Connected {
                    if bindings.dom.borrow_mut().process_meta_post_insertion(event.node) {
                        bindings.layout.borrow_mut().style_mut().invalidate_preferred_sheets();
                    }
                    self.meta_refresh_event(target, event.node);
                }
            } else {
                bindings.apply_style_event(&event);
                if event.kind == pyro_dom::script::ResourceKind::StyleText {
                    if event.reason == pyro_dom::script::ResourceReason::Removed {
                        style_nodes.remove(&event.node);
                        self.style_element_event(target, event.node, event.reason);
                    } else if !style_nodes.contains(&event.node)
                        && self.style_element_event(target, event.node, event.reason)
                    {
                        style_nodes.insert(event.node);
                    }
                }
            }
        }
        if !deferred.is_empty() {
            host.dom.borrow_mut().requeue_resource_events(&deferred);
        }
        // Check lazy images newly queued during this drain (e.g. a `loading="lazy"` image mutated
        // or adopted into a loaded document at the end of a task).
        for target in img_targets {
            self.fetch_rendered_images(target);
        }
    }
}
impl Hooks {
    /// `PageHooks::navigate`, or `navigate_planned` with `proceed`: then the
    /// one task queued here asks `proceed` and fires the `navigate` event
    /// itself, so a planned submission keeps its place among the frame's
    /// navigations and traversals (it begins before a response to an earlier
    /// one can commit).
    fn start_navigation(&self, mut request: NavigationRequest, proceed: Option<std::rc::Rc<dyn Fn() -> bool>>) {
        let page = self.page;
        let loader = self.loader.clone();
        // A link or GET form targeting the name of a popup this document opened, and no frame of
        // the page: that popup navigates (as `window.open` with the name does), instead of a new
        // window opening.
        if let (Some(name), Some(host)) = (request.target.as_deref(), self.frames.upgrade()) {
            let named = !matches!(name.to_ascii_lowercase().as_str(), "" | "_blank" | "_self" | "_top" | "_parent");
            if named
                && request.method == "GET"
                && request.body.is_none()
                && !request.url.starts_with("javascript:")
                && host.matches(page, &loader)
                && host.named_frame(page, name).is_none()
            {
                if let Some(dom) = host.page_dom(page) {
                    if pyro_webapi::navigate_named_popup(&dom, name, &request.url, request.user_initiated) {
                        return;
                    }
                }
            }
        }
        // A navigation of the document's own frame is its latest one
        // (`PageDom::navigate` took the number): one started before its task
        // runs, also from its `navigate` event, supersedes it.
        let started = self
            .frames
            .upgrade()
            .and_then(|host| host.frame(page)?.page_dom.clone())
            .filter(|d| d.starts_document_navigation(&request))
            .map(|d| d.navigation_started());
        // `window.open` of a new browsing context: HTML creates its initial
        // about:blank document now, so the opener can script it before the
        // embedder makes the page (`Browser::create_page_with`).
        if let (Some(ticket), Some(host)) = (request.popup.as_ref(), self.frames.upgrade()) {
            let new_context = request.method == "GET"
                && host.matches(page, &loader)
                && request.target.as_deref().is_some_and(|t| {
                    !matches!(t.to_ascii_lowercase().as_str(), "" | "_self" | "_top" | "_parent")
                        && host.named_frame(page, t).is_none()
                })
                && host.frame(page).is_some_and(|f| !f.sandbox.popups_blocked);
            if new_context {
                match host.prebuild_popup(page, ticket.session_storage(), ticket.name().to_owned(), request.window_features, request.creator_base_url.as_deref()) {
                    Ok(mut prebuilt) => {
                        if request.url != "about:blank" && crate::matches_about_blank(&request.url) {
                            prebuilt.nav.update_initial_blank_url(&request.url);
                            prebuilt.frame.url = request.url.clone();
                        }
                        if let Some(dom) = &prebuilt.frame.page_dom {
                            // `window.open(url)` starts the initial navigation synchronously before
                            // returning the new WindowProxy, so listeners added after `open()` must
                            // not observe `beforeunload` for that initial about:blank navigation.
                            if !request.url.is_empty() && !request.url.eq_ignore_ascii_case("about:blank") {
                                dom.mark_before_unload_fired(true);
                            }
                            if ticket.explicit_blank() {
                                dom.note_blank_requested();
                            }
                            ticket.attach_page(dom);
                        }
                        ticket.set_prebuilt(Box::new(prebuilt));
                    }
                    Err(e) => eprintln!("pyro: cannot make the popup's initial document: {e:?}"),
                }
            }
        }
        // HTML "navigate" sets the target navigable's ongoing navigation as it is asked for: a link
        // or form aimed at another frame of the page (by name) supersedes what that frame was asked
        // to do before its task runs (a `javascript:` URL set on it by the link's onclick, WPT
        // navigating-across-documents/007), so that frame's document takes a new number now.
        // The number it took is kept for the task: a navigation of that frame asked for after this
        // one (its `location`, a link, a form aimed at it) is the later one, and wins (WPT
        // form-submit-iframe-then-location-navigate).
        let mut target_started = None;
        if let (Some(name), Some(host)) = (request.target.as_deref(), self.frames.upgrade()) {
            if !request.url.get(..11).is_some_and(|scheme| scheme.eq_ignore_ascii_case("javascript:")) {
                if let Some(key) = host.named_frame(page, name).filter(|key| *key != page) {
                    // A fragment navigation of that frame's document sets no ongoing navigation
                    // (HTML "navigate"): a link to `#` whose click submitted a form to the frame
                    // leaves the planned submission alone (WPT anchor-fragment-form-submit-withpath).
                    let fragment = request.method == "GET"
                        && request.body.is_none()
                        && host.nav(key).is_some_and(|nav| nav.is_fragment_navigation(&request.url));
                    if let Some(dom) = host.page_dom(key).filter(|_| !fragment) {
                        target_started = Some((key, dom.note_navigation_started()));
                    }
                }
            }
        }
        let user_gesture = self.frames.upgrade().and_then(|host| host.page_dom(page)).is_some_and(|dom| dom.window_open_user_gesture());
        // CSP: a `javascript:` URL is checked against the policies of the document that made
        // the request (the link's, the form's, `window.open`'s caller's), snapshotted now.
        let initiator = request
            .url
            .get(..11)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("javascript:"))
            .then(|| self.frames.upgrade().and_then(|host| host.page_dom(page)))
            .flatten()
            .map(|dom| pyro_webapi::csp::NavigationInitiator::of(&dom));
        let frames = self.frames.clone();
        // HTML "navigate" aborts the document the frame leaves: while this navigation's task is
        // queued the frame's document does not fire `load` (a link's `click()` or a form's
        // `submit()` during parsing: the container's `load` fires once, for the new document).
        // `PageNav::leaving_document` counts it, as it does for `location` navigations. Only a
        // navigation of the document's own frame to another document leaves it.
        let leaves = request.target.as_deref().is_none_or(|t| t.is_empty() || t.eq_ignore_ascii_case("_self"))
            && !request.url.get(..11).is_some_and(|scheme| scheme.eq_ignore_ascii_case("javascript:"));
        let own_nav = if leaves { frames.upgrade().and_then(|host| host.nav(page)) } else { None };
        let target_started = target_started.and_then(|(key, number)| {
            Some((std::rc::Rc::downgrade(&self.frames.upgrade()?.page_dom(key)?), key, number))
        });
        // A `javascript:` URL is run by a task of its own: the document's `load` waits for it.
        let js_nav = if request.url.get(..11).is_some_and(|scheme| scheme.eq_ignore_ascii_case("javascript:")) {
            frames.upgrade().and_then(|host| host.nav(page))
        } else {
            None
        };
        // A `javascript:` URL aimed at another frame of the page takes no number there (it is no
        // navigation of that document), but its task is superseded by a navigation asked for after it
        // (a link's own, behind the `onclick` that submitted the form; WPT navigating-across-documents/008):
        // the frame's number as it is now is what the task compares.
        let target_started = target_started.or_else(|| {
            if js_nav.is_none() || leaves {
                return None;
            }
            let host = self.frames.upgrade()?;
            let key = host.named_frame(page, request.target.as_deref()?).filter(|key| *key != page)?;
            let dom = host.page_dom(key)?;
            let number = dom.navigation_started();
            Some((std::rc::Rc::downgrade(&dom), key, number))
        });
        let task = NavigationTask { page, loader: loader.clone(), started, target_started, user_gesture, initiator };
        match proceed {
            None => {
                let Some(stops) = before_navigation(&frames, page, &loader, user_gesture, &mut request) else { return };
                if let Some(nav) = &own_nav {
                    nav.queue_leaving_navigation();
                }
                if let Some(nav) = &js_nav {
                    nav.queue_javascript_url();
                }
                self.sched.post(TaskSource::Navigation, move |b| {
                    if let Some(nav) = &own_nav {
                        nav.leaving_navigation_ran();
                    }
                    if let Some(nav) = &js_nav {
                        nav.javascript_url_ran();
                    }
                    run_navigation(b, task, stops, request, false)
                });
            }
            Some(proceed) => {
                if let Some(nav) = &own_nav {
                    nav.queue_leaving_navigation();
                }
                if let Some(nav) = &js_nav {
                    nav.queue_javascript_url();
                }
                self.sched.post(TaskSource::Navigation, move |b| {
                    if let Some(nav) = &own_nav {
                        nav.leaving_navigation_ran();
                    }
                    if let Some(nav) = &js_nav {
                        nav.javascript_url_ran();
                    }
                    if !b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) || !proceed() {
                        return;
                    }
                    let Some(stops) = before_navigation(&frames, page, &loader, user_gesture, &mut request) else { return };
                    run_navigation(b, task, stops, request, true);
                })
            }
        }
    }
}

/// What the task of a navigation the document asked for carries from when it was asked for.
struct NavigationTask {
    page: FrameKey,
    loader: LoaderId,
    /// The document's navigation number then (`PageDom::navigation_started`), for its own frame.
    started: Option<u64>,
    /// The same for the frame a `target` names (another of the page's): its document then, the
    /// frame and the number the request took. The task does not run once another navigation of
    /// that document has taken a later one.
    target_started: Option<(std::rc::Weak<PageDom>, FrameKey, u64)>,
    user_gesture: bool,
    /// The requesting document's CSP, for a `javascript:` URL.
    initiator: Option<pyro_webapi::csp::NavigationInitiator>,
}

/// What a navigation the document asked for does before its task: a fragment
/// navigation happens at once, and the target's `navigate` event may cancel
/// or intercept it (`None`: nothing is left to do). Otherwise the frame's
/// stop count for the task to compare (`document.open()` drops it).
fn before_navigation(
    frames: &std::rc::Weak<crate::frames::FrameHost>,
    page: FrameKey,
    loader: &LoaderId,
    user_gesture: bool,
    request: &mut NavigationRequest,
) -> Option<Option<u64>> {
    // HTML "navigate": a GET of the document's own URL with a fragment is
    // a fragment navigation, done at once (the URL has changed when the
    // link's `click()` returns) and never a reload.
    let own_frame = request.target.as_deref().is_none_or(|t| t.is_empty() || t.eq_ignore_ascii_case("_self"));
    // The frame the navigation is for: this one, or a frame of this page
    // the target names (`<a target>`, `<form target>`). Its `navigate`
    // event fires and its fragment navigations stay in its document, as
    // HTML "navigate" runs on the target navigable.
    // HTML "the rules for choosing a navigable" look the name up whatever noopener says
    // (noopener only keeps the opener unset and window.open's result null); a newly
    // created top-level traversable still gets the requested target name.
    let lookup_target = request.target.as_deref();
    let mut cross_origin_target = false;
    let mut same_origin_domain_target = true;
    let nav = frames.upgrade().filter(|host| host.matches(page, loader)).and_then(|host| {
        let key = if own_frame {
            Some(page)
        } else {
            request.target.as_deref().and_then(|t| match host.ancestor_target(page, t, user_gesture) {
                Some(ancestor) => ancestor,
                None => lookup_target.and_then(|t| host.named_frame(page, t)),
            })
        };
        cross_origin_target = key.is_some_and(|key| !host.same_origin(page, key));
        same_origin_domain_target = key.is_none_or(|key| host.same_origin_domain(page, key));
        key.and_then(|key| host.nav(key))
    });
    let get = request.method == "GET" && request.body.is_none();
    // URL Fragment Text Directives: the navigation the target document will commit (or the
    // fragment navigation below) has the activation of this one's initiator.
    if let Some(nav) = &nav {
        nav.directive_gesture.set(Some(user_gesture));
    }
    // What the `navigate` event says of where the navigation is from.
    let source = crate::nav::NavigateSource {
        element: request
            .source
            .filter(|_| !cross_origin_target && same_origin_domain_target)
            .and_then(|el| Some((frames.upgrade()?.frame(page)?.page_dom.clone()?, el))),
        form_entries: request.form_entries.take(),
        replace: request.replace,
        cross_origin: cross_origin_target,
        user_initiated: request.user_initiated,
        history_api: false,
        download: None,
    };
    if get && nav.as_ref().is_some_and(|nav| nav.navigate_to_fragment_from(&request.url, &source)) {
        return None;
    }
    {
        // Navigation API: the document's `navigate` event may cancel
        // or intercept the load. A cross-document navigation fires `navigate`
        // only when the initiator is same origin-domain with the target (HTML "navigate").
        if let Some(nav) =
            nav.as_ref().filter(|_| !request.url.starts_with("javascript:") && same_origin_domain_target)
        {
            // HTML "navigate" with history handling "auto": a navigation
            // to the document's own URL replaces its entry.
            // (Chrome keeps a POST of the document's own URL a push: only a request without a body
            // is converted, WPT navigate-form-userInitiated.)
            let kind = if request.replace || (get && request.url == nav.url()) { "replace" } else { "push" };
            match nav.navigate_event_from(kind, &request.url, &source) {
                crate::nav::NavigateDecision::Cancel => return None,
                crate::nav::NavigateDecision::Intercept => {
                    nav.commit_intercepted(&request.url, kind);
                    return None;
                }
                crate::nav::NavigateDecision::Proceed => {}
            }
        }
    }
    // `document.open()` before the task runs drops it (stop loading).
    Some(nav.filter(|_| own_frame).map(|nav| nav.stop_count()))
}

/// The task of a navigation the document asked for: nothing if the document
/// was replaced, opened or has started another navigation since.
fn run_navigation(b: &mut Browser, task: NavigationTask, stops: Option<u64>, mut request: NavigationRequest, planned: bool) {
    let NavigationTask { page, loader, started, target_started, user_gesture, initiator } = task;
    if !b.doc(page).is_some_and(|p| {
        p.main_frame.loader_id == loader
            && stops.is_none_or(|stops| p.nav.stop_count() == stops)
            && started.is_none_or(|n| p.main_frame.page_dom.as_ref().is_none_or(|d| d.navigation_started() == n))
    }) {
        return;
    }
    // HTML "navigate": the target navigable's ongoing navigation is the latest asked for. A
    // newer one of the same document (a later form submission to the frame, `location`)
    // replaced this one; a frame that has a new document since is another matter.
    if let Some((dom, key, number)) = &target_started {
        let superseded = b.doc(*key).and_then(|p| p.main_frame.page_dom.clone()).is_some_and(|current| {
            dom.upgrade().is_some_and(|asked| Rc::ptr_eq(&asked, &current)) && current.navigation_started() != *number
        });
        if superseded {
            return;
        }
    }
    // `_parent` and `_top` choose an ancestor (noopener or not), unless sandboxing forbids it.
    let ancestor = request.target.as_deref().and_then(|t| b.page(page.page)?.frames.ancestor_target(page, t, user_gesture));
    if ancestor == Some(None) {
        return;
    }
    let named = match ancestor {
        Some(target) => target,
        None => request.target.as_deref().and_then(|t| b.page(page.page)?.frames.named_frame(page, t)),
    };
    let opens_context = named.is_none()
        && request
            .target
            .as_deref()
            .is_some_and(|t| !matches!(t.to_ascii_lowercase().as_str(), "" | "_self" | "_top" | "_parent"));
    // `window.open("javascript:...")`: the popup opens on its initial
    // about:blank document, and the script runs there (HTML navigates
    // the new browsing context to the javascript: URL), not in the
    // opener.
    let mut popup_script = None;
    if opens_context && request.method == "GET" {
        if let Some(source) = javascript_url_source(&request.url) {
            // If targeting an existing named popup, check initiator & target CSP on that popup
            // instead of opening a new window, and navigate it when allowed.
            if let Some(name) = request.target.as_deref().filter(|n| !n.eq_ignore_ascii_case("_blank")) {
                if let Some(dom) = b.doc(page).and_then(|p| p.main_frame.page_dom.clone()) {
                    if let Some(target_dom) = pyro_webapi::named_popup_page(&dom, name) {
                        let same_origin = target_dom.origin_key() == dom.origin_key()
                            && (target_dom.document_isolation() != 0) == (dom.document_isolation() != 0);
                        let mut allowed = same_origin
                            && initiator.as_ref().is_none_or(|i| i.allows_javascript_url(&request.url));
                        if allowed {
                            let same_doc = initiator.as_ref().is_some_and(|i| Rc::ptr_eq(&i.page, &target_dom));
                            if !same_doc {
                                allowed = pyro_webapi::csp::NavigationInitiator::of(&target_dom)
                                    .allows_javascript_url(&request.url);
                            }
                        }
                        if allowed {
                            let _ = pyro_webapi::navigate_named_popup(&dom, name, &request.url, request.user_initiated);
                        }
                        return;
                    }
                }
            }
            // A blocked script does not run; the popup still opens, on about:blank.
            let allowed = initiator.as_ref().is_none_or(|i| i.allows_javascript_url(&request.url));
            let source = if allowed {
                if let Some(init) = initiator.as_ref() {
                    if let Some(init_realm) = init.page.main_world_realm() {
                        init_realm
                            .scope()
                            .ok()
                            .and_then(|init_scope| pyro_webapi::trusted_types::javascript_url_script(&init_scope, &init.page, &source))
                    } else {
                        Some(source)
                    }
                } else {
                    Some(source)
                }
            } else {
                None
            };
            let realm = request.popup.as_ref().and_then(|ticket| {
                let prebuilt = ticket.take_prebuilt()?;
                let realm = prebuilt.downcast_ref::<crate::frames::PrebuiltPopup>().and_then(|p| {
                    let root = p.host.root.borrow();
                    let realm = root.main_realm().cloned();
                    realm
                });
                ticket.set_prebuilt(prebuilt);
                realm
            });
            // Without a popup made ahead (noopener), the new window's
            // initial about:blank document has an opaque origin of its
            // own: HTML "navigate" ignores a javascript: URL whose
            // initiator is not same origin-domain with it, so the
            // window opens on about:blank and the script never runs.
            // One the initiator's CSP blocks runs nowhere either: the
            // popup opens on about:blank.
            popup_script = realm.zip(source);
            request.url = "about:blank".into();
        }
    }
    // HTML "navigate to a javascript: URL": the script runs in the
    // target document; a string result replaces that document.
    if let Some(source) = javascript_url_source(&request.url).filter(|_| !opens_context) {
        // Only for a target same origin(-domain) with the initiator: a cross-origin
        // iframe's `_top`/`_parent` or named target runs no script in that document.
        if named.is_some_and(|t| !b.page(page.page).is_some_and(|p| p.frames.same_origin_domain(page, t))) {
            return;
        }
        // CSP `script-src-elem` of the initiator: blocked, nothing runs.
        if initiator.as_ref().is_some_and(|i| !i.allows_javascript_url(&request.url)) {
            return;
        }
        let target = named.unwrap_or(page);
        let realm = b.doc(target).and_then(|p| p.main_frame.main_realm().cloned());
        let target_dom = b.doc(target).and_then(|p| p.main_frame.page_dom.clone());
        // CSP `script-src-elem` of the target document (if different from the initiator).
        if let Some(target_dom) = &target_dom {
            let same_doc = initiator.as_ref().is_some_and(|i| Rc::ptr_eq(&i.page, target_dom));
            if !same_doc && !pyro_webapi::csp::NavigationInitiator::of(target_dom).allows_javascript_url(&request.url) {
                return;
            }
        }
        let source = if let Some(init) = initiator.as_ref() {
            let Some(init_realm) = init.page.main_world_realm() else { return };
            let Ok(init_scope) = init_realm.scope() else { return };
            let Some(s) = pyro_webapi::trusted_types::javascript_url_script(&init_scope, &init.page, &source) else { return };
            s
        } else {
            source
        };
        let started = target_dom.as_ref().map(|d| d.navigation_started());
        let result = realm
            .as_ref()
            .and_then(|realm| realm.scope().ok())
            .and_then(|scope| crate::frames::javascript_url_result(&scope, &source));
        // A navigation the script started in the target (a form's `submit()`, `location`) wins
        // over the string result (HTML "navigate to a javascript: URL": the navigable's ongoing
        // navigation changed; WPT jsurl-form-submit, anchor-jsurl-form-submit).
        let navigated = target_dom.as_ref().map(|d| d.navigation_started()) != started;
        if let Some(html) = result.filter(|_| !navigated) {
            let _ = b.begin_javascript_result(target, html);
        }
        return;
    }
    let new_context = opens_context;
    // `_blank` (and any name that is not a frame of this page) opens a
    // popup page; the embedder creates and navigates it.
    if new_context {
        if request.method == "POST" {
            let post = (
                request.body.unwrap_or_default(),
                request.content_type.unwrap_or_else(|| "application/x-www-form-urlencoded".into()),
            );
            if b.popup_posts.len() >= 64 {
                b.popup_posts.remove(0);
            }
            b.popup_posts.push((page.page, request.url.clone(), post));
            // If targeting an existing named popup, navigate it instead of opening a new window.
            if let Some(name) = request.target.as_deref().filter(|n| !n.eq_ignore_ascii_case("_blank")) {
                if let Some(dom) = b.doc(page).and_then(|p| p.main_frame.page_dom.clone()) {
                    if pyro_webapi::navigate_named_popup(&dom, name, &request.url, request.user_initiated) {
                        return;
                    }
                }
            }
        }
        let frame = b.doc(page).map(|p| (p.main_frame.id.clone(), p.main_frame.sandbox.popups_blocked));
        // HTML "popup sandboxing flag set": the popup takes the sandbox of the document
        // that opened it unless that allows popups to escape it.
        let sandbox = b.doc(page).map(|p| p.main_frame.sandbox).filter(|s| s.propagates_to_popups);
        if let (Some(ticket), Some(sandbox)) = (request.popup.as_ref(), sandbox) {
            ticket.set_sandbox_bits(sandbox.to_bits());
        }
        // A popup with no opener (`noopener`, so no ticket) takes the flags as well: a sandboxed
        // document must not shed its sandbox by opening a window without an opener.
        let sandbox_bits = sandbox.map_or(0, |s| s.to_bits());
        // The popup's `opener` is this frame's window, a child frame's too.
        if let Some(ticket) = request.popup.as_ref() {
            ticket.set_opener_child(page.child);
        }
        // Cross-Origin-Opener-Policy: a window made opener-less because of it has no name either.
        let coop_unnamed = b.page(page.page).is_some_and(|p| p.frames.coop_forces_noopener(page));
        // Connection-Allowlist: a new window's navigation is a connection of the document that
        // asked for it (`window.open`, a link with a target), not of the new window, whose empty
        // document has no allowlist the popup's own load would be checked against
        // (`Browser::navigate_frame_with_handling` guards a navigation by its frame's document).
        // A refused one still opens the window, but on about:blank: the violation is reported to
        // the initiator and the URL is never requested. An allowed one keeps the guard for the popup's
        // first navigation (`Browser::popup_allowlist_guards`), which checks each redirect hop.
        let initiator = b.doc(page).and_then(|p| p.main_frame.page_dom.clone());
        let guard = initiator.as_ref().and_then(|dom| pyro_webapi::csp::allowlist_navigation_guard(dom, &request.url));
        let refused = guard.as_ref().is_some_and(|guard| guard.blocks_request());
        let url = if refused { "about:blank".to_owned() } else { request.url };
        // An allowed one: the popup's first navigation takes the guard, so its redirects are checked.
        if let (Some(dom), Some(guard), false) = (initiator, guard, refused) {
            if b.popup_allowlist_guards.len() >= 64 {
                b.popup_allowlist_guards.remove(0);
            }
            b.popup_allowlist_guards.push((page.page, url.clone(), dom, guard));
        }
        if let Some((frame_id, false)) = frame {
            let from_link_or_form = request.source.is_some();
            let popup_ticket = request.popup.clone();
            b.emit(
                page.page,
                crate::PageEvent::PopupRequested {
                    frame_id,
                    url,
                    opener: request.opener,
                    ticket: request.popup,
                    window_features: request.window_features,
                    window_name: if coop_unnamed { String::new() } else { request.target.unwrap_or_default() },
                    user_gesture,
                    referrer: b.doc(page).and_then(|p| p.main_frame.navigation_referrer()),
                    referrer_policy: request.referrer_policy.or_else(|| b.doc(page)?.main_frame.page_dom.as_ref().map(|d| d.referrer_policy())),
                    // The opener's document started it, opaque or not (a referrer says nothing for an opaque one).
                    initiator_origin: b.doc(page).map_or_else(|| "null".into(), |p| p.main_frame.origin.clone()),
                    initiator_document: b.doc(page).and_then(|p| p.main_frame.page_dom.as_ref().map(|d| d.id())),
                    sandbox_bits,
                },
            );
            // HTML "rules for choosing a navigable" (`_blank`): creating the new navigable
            // consumes the opener's transient user activation.
            if let Some(dom) = b.doc(page).and_then(|p| p.main_frame.page_dom.clone()) {
                // (`window.open` consumed it in the call itself, `window::window_open`: a request with no
                // source element is one, and a user activation given since stays.)
                if from_link_or_form {
                    dom.consume_transient_activation();
                }
            }
            if let Some((realm, source)) = popup_script {
                if let Some(ticket) = popup_ticket {
                    // Defer evaluation until after adopt_popup so window.open("javascript:...")
                    // runs its script in a queued task (HTML "navigate to a javascript: URL").
                    b.popup_documents.retain(|(t, _)| t.strong_count() > 0);
                    if b.popup_documents.len() >= 64 {
                        b.popup_documents.remove(0);
                    }
                    b.popup_documents.push((Rc::downgrade(&ticket), (realm, source)));
                }
            }
        }
        return;
    }
    let result = if new_context {
        Err(JsError::Unsupported(&"form POST to a new window"))
    } else {
        // A top-level frame another frame navigates to about:blank takes that frame's COOP.
        let target = named.unwrap_or(page);
        if target.child.is_none() && target != page && crate::matches_about_blank(&request.url) {
            b.blank_initiator = Some((target, page));
        }
        // A local-scheme target takes the policy container of the document that navigates it (`page`'s,
        // not the target frame's or its parent's): HTML "determining navigation params policy container".
        let initiator_csp = b.doc(page).and_then(|p| p.main_frame.page_dom.as_ref().and_then(|dom| crate::initiator_csp(&request.url, dom)));
        // CSP `form-action`: check redirects of form submissions against the submitting document's policies.
        let is_form = request.method == "POST"
            || request.source.is_some_and(|node| {
                b.doc(page)
                    .and_then(|p| p.main_frame.page_dom.clone())
                    .is_some_and(|dom| dom.dom.borrow().element(node).is_ok_and(|e| &*e.name.local == "form"))
            });
        if is_form {
            b.pending_form_action_guard = b
                .doc(page)
                .and_then(|p| p.main_frame.page_dom.clone())
                .and_then(|dom| {
                    let url = url::Url::parse(&request.url).ok()?;
                    if let Some(allow_guard) = pyro_webapi::csp::allowlist_guard(&dom, &url) {
                        if allow_guard.blocks_request() {
                            return Some((target, dom, allow_guard));
                        }
                    }
                    let list = pyro_webapi::csp::policy_list(&dom)?;
                    let guard = pyro_net::csp::RequestCsp::new(
                        list,
                        pyro_net::csp::CspRequest::new(url, pyro_net::csp::RequestDest::FormAction),
                    );
                    Some((target, dom, guard))
                });
        }
        let initiator_base_url = request.creator_base_url.clone().or_else(|| {
            b.doc(page).and_then(|p| {
                p.main_frame.page_dom.as_ref().and_then(|dom| {
                    dom.dom.borrow().document_base_url(dom.document()).ok().map(str::to_owned)
                })
            })
        });
        let navigated = b.navigate_frame_with_handling(
            target,
            NavigateOpts {
                post: request.body.map(|body| (body, request.content_type.unwrap_or_default())),
                url: request.url,
                reason: if request.method == "POST" {
                    NavigationReason::FormPost
                } else {
                    NavigationReason::Anchor
                },
                cdp_request_id: None,
                referrer: b.doc(page).and_then(|p| p.main_frame.navigation_referrer()),
                // The link's own policy, else that of the document that navigates
                // (not of the frame a `target` names).
                referrer_policy: request.referrer_policy.or_else(|| {
                    b.doc(page).and_then(|p| p.main_frame.page_dom.as_ref().map(|d| d.referrer_policy()))
                }),
                // The submitting or linking document (`page`), not the frame a `target` names: a form
                // retargeted at a frame showing another site is still that form's document's navigation.
                initiator_origin: Some(b.doc(page).map_or_else(|| "null".into(), |p| p.main_frame.origin.clone())),
                initiator_document: b.doc(page).and_then(|p| p.main_frame.page_dom.as_ref().map(|dom| dom.id())),
                initiator_csp,
                initiator_base_url,
                user_activated: Some(user_gesture),
            },
            if request.replace { crate::HistoryHandling::Replace } else { crate::HistoryHandling::Push },
        )
        .map(|loader| {
            // `_top`/`_parent` of a top-level page, or the frame's own name, is this frame too.
            if planned && named.is_none_or(|n| n == page) {
                if let Some(mut state) = b.doc_mut(page) {
                    state.pending_planned = Some(loader);
                }
            }
        });
        // (Taken by the about:blank commit, unless the navigation went elsewhere.)
        b.blank_initiator = None;
        b.pending_form_action_guard = None;
        navigated
    };
    if let Err(e) = result {
        if let Some(realm) = b.doc(page).and_then(|p| p.main_frame.main_realm().cloned()) {
            if let Ok(scope) = realm.scope() {
                scope.report_exception(&e);
            }
        }
    }
}


/// The script of a `javascript:` URL (HTML "evaluate a javascript: URL": the
/// percent-decoded rest of the URL), or `None` for any other URL.
pub(crate) fn javascript_url_source(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if parsed.scheme() != "javascript" {
        return None;
    }
    let s = parsed.as_str();
    let rest = s.strip_prefix("javascript:")?;
    Some(percent_encoding::percent_decode_str(rest).decode_utf8_lossy().into_owned())
}

/// Every about:blank document's markup.
/// HTML: an about:blank document has html, head and body and no doctype, so
/// it is in quirks mode (`compatMode` "BackCompat"), as in Chrome.
const BLANK_MARKUP: &str = "<html><head></head><body></body></html>";
/// The nodes `BLANK_MARKUP` makes: the document, html, head, body.
const BLANK_NODES: usize = 4;

/// An about:blank document has nodes beyond the ones it was made with: a
/// script or `Runtime.evaluate` filled it through DOM APIs (an inserted
/// iframe, whose documents are its own, included). A shadow tree is not
/// among the document's descendants: one attached to body (the only one of
/// the four that can host one) counts as well.
pub(crate) fn blank_document_has_content(page_dom: &PageDom) -> bool {
    let dom = page_dom.dom.borrow();
    let Ok(nodes) = dom.descendants(page_dom.document()) else { return true };
    nodes
        .take(BLANK_NODES + 1)
        .enumerate()
        .any(|(i, node)| i == BLANK_NODES || dom.shadow_root(node).is_ok_and(|root| root.is_some()))
}

/// A frame's document's origin for policy checks: its URL's, an about: document's parent's,
/// `None` when opaque (a sandboxed frame, a data: URL).
pub(crate) fn frame_origin(host: &crate::frames::FrameHost, key: FrameKey, url: &str, opaque: bool) -> Option<String> {
    if opaque {
        return None;
    }
    if url.starts_with("about:") {
        let parent = host.parent_key(key);
        if parent == key {
            // A top-level about: document (a popup's initial one): the origin it inherited from
            // its creator, which the frame records.
            return host.with_frame(key, |f| f.origin.clone()).filter(|o| o != "null");
        }
        let pd = host.frame(parent).and_then(|f| f.page_dom.clone())?;
        let parent_url = pd.dom.borrow().document_url_parsed(pd.document()).ok().flatten().map(|u| u.to_string())?;
        return frame_origin(host, parent, &parent_url, pd.has_opaque_origin());
    }
    let origin = crate::loader::origin_of(url);
    (origin != "null").then_some(origin)
}

/// The permissions policy a document at `url` starts with ([`pyro_webapi::permissions_policy`]): for
/// a child frame, what it inherits through its container (its `allow` / `allowfullscreen` /
/// `allowpaymentrequest` attributes as the navigation began, or the feature's default allowlist)
/// from its parent document's policy; a top-level document inherits nothing. Its own
/// `Permissions-Policy` header joins when the document commits.
fn permissions_policy_in(
    host: &crate::frames::FrameHost,
    key: FrameKey,
    url: &str,
    opaque: bool,
) -> pyro_webapi::permissions_policy::PermissionsPolicy {
    use pyro_webapi::permissions_policy::{inherit, Container, PermissionsPolicy};
    let child_origin = frame_origin(host, key, url, opaque);
    let parent = host.parent_key(key);
    if parent == key {
        return PermissionsPolicy::top_level(child_origin);
    }
    let (Some(frame), Some(pd)) = (host.frame(key), host.frame(parent).and_then(|f| f.page_dom.clone())) else {
        return PermissionsPolicy::top_level(child_origin);
    };
    // The container policy as it was when this navigation began.
    let container = frame.fullscreen_container.clone();
    let parent_url = pd.dom.borrow().document_url_parsed(pd.document()).ok().flatten().map(|u| u.to_string()).unwrap_or_default();
    let parent_origin = frame_origin(host, parent, &parent_url, pd.has_opaque_origin());
    // The origin the document was loaded from, which an opaque (sandboxed) document's `'src'` match uses.
    let child_precursor = if url.starts_with("about:") {
        parent_origin.clone()
    } else {
        Some(crate::loader::origin_of(url)).filter(|o| o != "null")
    };
    let sandbox_src_matches = container
        .sandbox_src_url
        .as_deref()
        .is_none_or(|src| src == url.split('#').next().unwrap_or(url));
    let container_arg = Container {
        allowfullscreen: container.allowfullscreen,
        allowpaymentrequest: container.allowpaymentrequest,
        allow: container.allow.as_deref(),
        parent_origin: parent_origin.as_deref(),
        declared_origin: container.declared_origin.as_deref(),
        sandboxed: container.sandboxed,
        sandbox_src_origin: container.sandbox_src_origin.as_deref().filter(|_| sandbox_src_matches),
        child_precursor: child_precursor.as_deref(),
        opaque_src: container.opaque_src,
    };
    if let Some(allow_attr) = container.allow.as_deref() {
        if !url.starts_with("about:") || container.src.is_none() {
            pyro_webapi::permissions_policy::report_potential_violations(
                &pd,
                allow_attr,
                container.src.as_deref(),
                &container_arg,
                child_origin.as_deref(),
            );
        }
    }
    inherit(&pd, &container_arg, child_origin.as_deref())
}

pub(crate) fn create(
    host: &Rc<crate::frames::FrameHost>,
    page: FrameKey,
    url: &str,
    loader: &LoaderId,
    allow_sticky_activation: bool,
) -> Result<Rc<PageDom>, JsError> {
    let frame = host.frame(page).ok_or(JsError::ContextDestroyed)?;
    let settings = host.settings.borrow().clone();
    let dom = host.dom.clone();
    let doc = if crate::matches_about_blank(url) {
        pyro_dom::parse::parse_document(&dom, url, BLANK_MARKUP)
    } else {
        dom.borrow_mut().create_document(pyro_dom::DocumentKind::Html, url)
    };
    if page.child.is_some() {
        let parent = host.page_dom(host.parent_key(page)).ok_or(JsError::ContextDestroyed)?;
        dom.borrow_mut().inherit_raster_budget(doc, parent.document()).map_err(|e| JsError::type_error(format!("{e:?}")))?;
    }
    dom.borrow_mut().set_document_active(doc, true).map_err(|e| JsError::type_error(format!("{e:?}")))?;
    dom.borrow_mut().set_allow_declarative_shadow_roots(doc, true).map_err(|e| JsError::type_error(format!("{e:?}")))?;
    dom.borrow_mut().set_resource_tracking(true);
    dom.borrow_mut()
        .set_document_base_url(
            doc,
            (crate::matches_about_blank(url) || crate::matches_about_srcdoc(url)).then_some(frame.base_url.as_str()),
        )
        .map_err(|e| JsError::type_error(format!("{e:?}")))?;
    let bindings = PageDom::new(dom, doc);
    // Before anything lays the document out: what its layout loads goes out
    // as its page's requests do.
    bindings.set_subresource_loader(Arc::new(LayoutLoader {
        handle: host.handle.clone(),
        frame: page,
        loader: loader.clone(),
        // (The new document's loader: the frame still names the previous one here.)
        document: format!("{}#{}", frame.id.0, loader.0),
        bodies: host.layout_bodies.clone(),
        asked_fonts: Default::default(),
    }));
    let (is_popup, left, top) = settings.window_chrome;
    bindings.set_window_chrome(is_popup, left, top);
    bindings.set_script_sizable(settings.script_sizable);
    // HTML "credentialless": a frame whose container has the attribute, and every frame below a
    // credentialless one, is in the anonymous partition of its top-level document: its own cookies
    // and storage areas, shared by the credentialless frames of that document alone.
    let partition = (page.child.is_some()
        && (frame.fullscreen_container.credentialless
            || host.page_dom(host.parent_key(page)).is_some_and(|parent| parent.is_credentialless())))
    .then(|| host.page_dom(FrameKey { page: page.page, child: None }))
    .flatten()
    .map(|root| root.credentialless_partition());
    let (local, session) = match &partition {
        Some(partition) => (partition.local(), partition.session()),
        None => (settings.local, settings.session),
    };
    bindings.set_storage_namespaces(local, session);
    bindings.set_anonymous(partition.as_ref().map(|partition| partition.anonymous()));
    let mut viewport = settings.viewport;
    // Only the main frame lays out as a phone; frames take their iframe's box.
    viewport.mobile &= page.child.is_none();
    bindings.set_viewport(viewport);
    if page.child.is_some() {
        bindings.set_frame_viewport_source(frame_viewport_source(host, &frame, Rc::downgrade(&bindings), doc));
    }
    // pyro: its iframes showing responsively embedded documents take their content's size.
    bindings.set_responsive_frames_source(Some(crate::responsive_frames::source(host, page)));
    bindings.set_nested_frame(page.child.is_some());
    // HTML "prerendering": the documents of a prerendering page's frames, the initial about:blank
    // ones included, are prerendering too.
    if page.child.is_some() && host.page_dom(host.parent_key(page)).is_some_and(|parent| parent.is_prerendering()) {
        bindings.set_prerendering(true);
    }
    bindings.set_opaque_origin(frame.sandbox.opaque);
    // HTML § 7.4.2.2: preserve sticky user activation (but not transient activation)
    // when navigating a browsing context to a same-origin document without cross-origin redirects.
    if allow_sticky_activation {
        if let Some(prev) = frame.page_dom.as_ref().filter(|p| p.has_dom_sticky_activation()) {
            let prev_url = prev
                .dom
                .borrow()
                .document_url_parsed(prev.document())
                .ok()
                .flatten()
                .map(|u| u.to_string())
                .unwrap_or_default();
            let prev_origin = frame_origin(host, page, &prev_url, prev.has_opaque_origin());
            let new_origin = frame_origin(host, page, url, frame.sandbox.opaque);
            if prev_origin.is_some() && prev_origin == new_origin {
                bindings.inherit_sticky_activation();
            }
        }
    }
    // CSP `'self'` in a sandboxed document: its precursor origin, the one it would have without
    // the sandbox (Chrome): its URL's for a fetched document, else (about:blank, about:srcdoc)
    // its parent's own `'self'`.
    let precursor = frame.sandbox.opaque.then(|| {
        let own = pyro_net::Url::parse(url)
            .ok()
            .map(|url| url.origin())
            .filter(|origin| origin.is_tuple())
            .map(|origin| origin.ascii_serialization());
        own.or_else(|| {
            page.child
                .and_then(|_| host.page_dom(host.parent_key(page)))
                .and_then(|parent| pyro_webapi::csp::self_origin(&parent))
        })
    });
    bindings.set_csp_precursor_origin(precursor.flatten());
    let own_site = pyro_net::Url::parse(&frame.origin).ok().and_then(|url| pyro_net::cookies::partition_key(&url));
    let (top_level_site, same_site) = if page.child.is_some() {
        let parent = host.page_dom(host.parent_key(page)).ok_or(JsError::ContextDestroyed)?;
        let top = parent.cookie_partition_key();
        // A frame under a top-level document without a site is partitioned under that document.
        bindings.set_storage_top_id(Some(parent.storage_top_id()));
        let same = own_site.is_some() && own_site == top && parent.cookie_site_context() == pyro_net::cookies::SiteContext::SameSite;
        (top, same)
    } else {
        let same = own_site.is_some();
        (own_site, same)
    };
    // Storage Access API: the grant of a same-origin navigation the frame started itself is kept.
    if host.storage_access_carry.borrow_mut().remove(&loader.0).is_some_and(|origin| origin == crate::loader::origin_of(url)) {
        bindings.set_storage_access_granted(true);
    }
    bindings.set_cookie_context(top_level_site, if same_site { pyro_net::cookies::SiteContext::SameSite } else { pyro_net::cookies::SiteContext::CrossSite });
    // The origin's identity, which an opaque origin needs (`PageDom::origin_key`).
    bindings.set_opaque_origin_token(frame.opaque_origin);
    bindings.set_origin_keyed(host.origin_keyed(&frame.origin));
    bindings.set_window_agent_cluster(host.cluster_group.get(), crate::frames::agent_cluster_key(&host, &frame, 0));
    // Fetch deferred-fetch quota: a frame of its parent's origin shares the parent's control
    // document's; any other (a sandboxed one without allow-same-origin included) has its own
    // minimal one.
    // Origins compare as the frames hold them (`frame_origin_key`: sandboxing and the origin an
    // about:blank or srcdoc document inherits are already applied), not by the new document's URL.
    if page.child.is_some() {
        let parent_key = host.parent_key(page);
        let parent = host.page_dom(parent_key);
        let same_origin = host
            .frame(parent_key)
            .is_some_and(|parent| crate::frames::frame_origin_key(&parent) == crate::frames::frame_origin_key(&frame));
        // Fetch "reserve deferred-fetch quota": the container reserves the normal quota when its
        // `allow` enables "deferred-fetch" for the origin it navigates to (its `src`'s, before any
        // redirect), else the minimal one. A normal reservation is this document's to use only
        // when "deferred-fetch" is enabled for its own origin too (`Some(true)`); after a
        // redirect to another origin it has none (`Some(false)`). `None`: the minimal quota.
        let delegated = parent.as_ref().and_then(|pd| {
            let parent_url =
                pd.dom.borrow().document_url_parsed(pd.document()).ok().flatten().map(|u| u.to_string()).unwrap_or_default();
            let parent_origin = frame_origin(host, parent_key, &parent_url, pd.has_opaque_origin());
            let child_origin = frame_origin(host, page, url, frame.sandbox.opaque);
            let container = frame.fullscreen_container.clone();
            let enabled_for = |origin: Option<&str>| {
                pyro_webapi::permissions_policy::container_allows(
                    "deferred-fetch",
                    container.allow.as_deref(),
                    parent_origin.as_deref(),
                    container.declared_origin.as_deref(),
                    origin,
                ) == Some(true)
            };
            enabled_for(container.declared_origin.as_deref()).then(|| enabled_for(child_origin.as_deref()))
        });
        pyro_webapi::fetch_later::join_quota(&bindings, parent.as_deref(), same_origin, delegated);
    }
    // The document's permissions policy: inherited through its container when the document is made
    // (every gate asks `pyro_webapi::permissions_policy::feature_allowed`); its header joins at commit.
    bindings.set_permissions_policy(permissions_policy_in(host, page, url, frame.sandbox.opaque));
    // A document whose policy disables `media-playback-while-not-visible` has the host check its
    // frame's rendering (iframe media pausing).
    if page.child.is_some() && !bindings.media_while_hidden_allowed() {
        host.media_policy_frames.set(true);
    }
    bindings.set_max_touch_points(settings.max_touch_points);
    bindings.set_window_hidden_state(settings.window_hidden);
    bindings
        .set_user_agent_override(settings.user_agent)
        .map_err(|e| JsError::type_error(format!("invalid request defaults: {e}")))?;
    bindings.set_extra_http_headers(settings.extra_headers);
    bindings.set_cache_disabled(settings.cache_disabled);
    bindings.set_bypass_service_worker(settings.bypass_service_worker);
    bindings.set_scripting_disabled(frame.sandbox.scripts_disabled);
    bindings.set_popups_sandboxed(frame.sandbox.popups_blocked);
    bindings.set_navigation_sandboxed(frame.sandbox.navigation_blocked);
    bindings.set_document_domain_sandboxed(frame.sandbox.document_domain_blocked);
    // HTML: `about:blank` / `about:srcdoc` aliases its parent's origin including
    // live `document.domain` mutations (when not sandboxed with an opaque origin).
    if page.child.is_some() && !frame.sandbox.opaque && (crate::matches_about_blank(url) || crate::matches_about_srcdoc(url)) {
        let parent_key = host.parent_key(page);
        let same_origin = host
            .with_frame(parent_key, |pf| pf.origin == frame.origin && pf.origin != "null")
            .unwrap_or(false);
        if same_origin {
            if let Some(parent_dom) = host.page_dom(parent_key) {
                bindings.share_document_domain(&parent_dom);
            }
        }
    }
    bindings.set_automatic_features_sandboxed(frame.sandbox.automatic_features_blocked);
    bindings.set_forms_sandboxed(frame.sandbox.forms_blocked);
    bindings.set_storage_access_sandboxed(frame.sandbox.storage_access_blocked);
    bindings.set_presentation_sandboxed(frame.sandbox.presentation_blocked);
    bindings.set_request_context(pyro_webapi::RequestContext {
        frame_id: Some(frame.id.0),
        loader_id: Some(loader.0.clone()),
    });
    bindings.create_window_target(doc);
    bindings.set_ready_state(doc, "loading");
    *bindings.net.borrow_mut() = settings.net;
    bindings.set_hooks(Some(Rc::new(Hooks {
        page,
        context: host.context,
        loader: loader.clone(),
        sched: host.sched.clone(),
        handle: host.handle.clone(),
        observer: host.observer.clone(),
        frames: Rc::downgrade(host),
    })));
    // After hooks and the frame id: `document_created` checks `page.hooks()`, and a navigation a
    // service worker handled reserved the new client's id under the frame id.
    bindings.set_context_services(settings.services);
    Ok(bindings)
}

/// A child document's viewport: its iframe's content box in the parent's
/// layout, with the parent viewport's other metrics. Read again only when
/// the parent's layout inputs changed; `None` before the parent lays the
/// iframe out (or while either document is borrowed).
/// pyro: a responsively embedded `document` lays out in its initial viewport on the axes its iframe
/// takes from its content (css-sizing-4 `frame-sizing`; the iframe's size without the content's:
/// the default object size, 300x150), so the size it gives does not feed back into itself (WPT
/// css-sizing `responsive-iframe/responsive-iframe-icb`). Until it opts in (a navigation still
/// parsing its head), it sees its iframe's current box.
fn frame_viewport_source(
    host: &Rc<crate::frames::FrameHost>,
    frame: &crate::Frame,
    child: std::rc::Weak<PageDom>,
    document: pyro_dom::NodeId,
) -> Option<pyro_webapi::FrameViewportSource> {
    let owner = frame.owner?;
    let parent = host.key(frame.parent.as_ref()?)?;
    let parent = Rc::downgrade(&host.page_dom(parent)?);
    type Synced = (((u64, u64, u32, u32), u64), Option<pyro_dom::IntrinsicDims>, pyro_dom::media::Viewport);
    let last: std::cell::RefCell<Option<Synced>> = Default::default();
    Some(Rc::new(move || {
        let parent = parent.upgrade()?;
        let child_svg_dims = child.upgrade().and_then(|c| {
            let dom = c.dom.try_borrow().ok()?;
            pyro_dom::layout::Layout::svg_document_intrinsic_dims(&dom, c.document())
        });
        let layout = parent.try_layout()?;
        let dom = parent.dom.try_borrow().ok()?;
        let stamp = layout.observation_stamp(&dom);
        if let Some((s, dims, v)) = last.borrow().as_ref() {
            // The stamp covers the parent's viewport (a style generation).
            if *s == stamp && *dims == child_svg_dims {
                return Some(v.clone());
            }
        }
        let (mut width, mut height) = child_svg_dims
            .and_then(|dims| layout.svg_subdoc_placement(&dom, owner, dims))
            .map(|(_, _, fw, fh)| (fw, fh))
            .or_else(|| layout.content_size(&dom, owner))?;
        if dom.frame_content_size(owner).is_some() && dom.is_responsively_embedded(document) {
            let (by_width, by_height) = layout.frame_sizing_axes(&dom, owner);
            if by_width {
                width = 300.0;
            }
            if by_height {
                height = 150.0;
            }
        }
        let mut viewport = layout.viewport().clone();
        let owner_zoom = layout.effective_zoom(&dom, owner);
        if owner_zoom > 0.0 && owner_zoom != 1.0 {
            width /= owner_zoom;
            height /= owner_zoom;
            viewport.device_scale_factor *= owner_zoom;
        }
        if let Some(scheme) = layout.frame_color_scheme(&dom, owner) {
            viewport.color_scheme = scheme;
        }
        viewport.screen_width.get_or_insert(viewport.width);
        viewport.screen_height.get_or_insert(viewport.height);
        viewport.width = width.round() as u32;
        viewport.height = height.round() as u32;
        viewport.mobile = false;
        *last.borrow_mut() = Some((stamp, child_svg_dims, viewport.clone()));
        Some(viewport)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PageEvent, PageId, PageObserver};
    use std::cell::{Cell, RefCell};

    type Seen = (PageId, ContextId, LoaderId, pyro_net::RequestId, pyro_net::NetworkDelivery);

    /// Unregisters itself from the browser's observer cell during the
    /// callback, which needs the cell not to be borrowed at that point.
    struct SelfRemoving {
        cell: ObserverCell,
        calls: Cell<u32>,
        seen: RefCell<Vec<Seen>>,
    }

    impl PageObserver for SelfRemoving {
        fn on_page_event(&self, _page: PageId, _event: &PageEvent) {}
        fn on_network_delivery(
            &self,
            page: PageId,
            context: ContextId,
            loader: &LoaderId,
            request: pyro_net::RequestId,
            frontier: pyro_net::NetworkDelivery,
        ) {
            self.calls.set(self.calls.get() + 1);
            self.seen.borrow_mut().push((page, context, loader.clone(), request, frontier));
            *self.cell.try_borrow_mut().expect("observer cell borrowed during the callback") = None;
        }
    }

    #[test]
    fn network_delivery_forwards_identity_without_holding_the_observer_cell() {
        let event_loop = pyro_runtime::EventLoop::<Browser>::new();
        let cell: ObserverCell = Rc::new(RefCell::new(None));
        let observer =
            Rc::new(SelfRemoving { cell: cell.clone(), calls: Cell::new(0), seen: RefCell::new(Vec::new()) });
        *cell.borrow_mut() = Some(observer.clone());
        let hooks = Hooks {
            page: PageId(3).into(),
            context: ContextId(7),
            loader: LoaderId("L1".into()),
            sched: event_loop.scheduler(),
            handle: event_loop.handle(),
            observer: cell.clone(),
            frames: std::rc::Weak::new(),
        };
        let frontier = pyro_net::NetworkDelivery { response: true, data_bytes: 5, terminal: false };
        hooks.network_delivery(pyro_net::RequestId(1), frontier);
        // The observer removed itself: later deliveries reach nobody.
        hooks.network_delivery(pyro_net::RequestId(1), pyro_net::NetworkDelivery { terminal: true, ..frontier });
        assert_eq!(observer.calls.get(), 1);
        assert_eq!(
            observer.seen.borrow().as_slice(),
            [(PageId(3), ContextId(7), LoaderId("L1".into()), pyro_net::RequestId(1), frontier)]
        );
        assert!(cell.borrow().is_none());
    }
}
