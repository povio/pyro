//! Page-owned focus routing. Registry and DOM borrows never cross event dispatch.
use crate::frames::{FrameHost, FrameKey};
use crate::{Browser, Frame, LoaderId, PageId};
use pyro_webapi::{FocusTarget, FocusTransition};
use std::rc::Rc;

pub(crate) struct FocusState {
    target: FrameKey,
    transition: Option<FocusTransition>,
    window_focused: bool,
}
impl FocusState {
    pub fn new(page: PageId) -> Self {
        Self { target: page.into(), transition: None, window_focused: true }
    }
}

/// What focus routing reads of a frame, snapshotted: the document it had,
/// its bindings and its owner element in the parent.
struct FocusLink {
    key: FrameKey,
    loader_id: LoaderId,
    page_dom: Option<Rc<pyro_webapi::PageDom>>,
    owner: Option<pyro_dom::NodeId>,
}

impl FrameHost {
    /// Root-to-leaf snapshots. A missing ancestor invalidates the entire chain.
    fn focus_chain(&self, leaf: FrameKey) -> Option<Vec<FocusLink>> {
        let mut chain = Vec::new();
        let mut key = leaf;
        loop {
            let (link, parent) = self.with_frame(key, |f| {
                let link =
                    FocusLink { key, loader_id: f.loader_id.clone(), page_dom: f.page_dom.clone(), owner: f.owner };
                (link, f.parent.clone())
            })?;
            chain.push(link);
            match parent {
                Some(id) => key = self.key(&id)?,
                None => break,
            }
        }
        chain.reverse();
        Some(chain)
    }

    /// The length of [`Self::focus_chain`] of `leaf`.
    fn focus_depth(&self, leaf: FrameKey) -> Option<usize> {
        let mut depth = 0;
        let mut key = leaf;
        loop {
            let parent = self.with_frame(key, |f| f.parent.clone())?;
            depth += 1;
            match parent {
                Some(id) => key = self.key(&id)?,
                None => return Some(depth),
            }
        }
    }

    fn focus_chain_current(&self, chain: &[FocusLink], token: &FocusTransition) -> bool {
        token.is_current()
            && chain.iter().all(|link| {
                self.matches(link.key, &link.loader_id) && link.page_dom.as_ref().is_some_and(|p| !p.is_disposed())
            })
    }

    pub fn is_focused(&self, key: FrameKey, loader: &LoaderId) -> bool {
        self.focus.borrow().target == key
            && self.matches(key, loader)
            && self.page_dom(key).is_some_and(|p| !p.is_disposed())
    }

    pub fn window_has_focus(&self) -> bool {
        self.focus.borrow().window_focused
    }

    /// HTML `document.hasFocus()`: the top-level browsing context has system focus, and `key` is
    /// the focused frame or an ancestor of it.
    pub fn document_has_focus(&self, key: FrameKey, loader: &LoaderId) -> bool {
        let state = self.focus.borrow();
        if !state.window_focused || !self.matches(key, loader) {
            return false;
        }
        let mut cur = state.target;
        loop {
            if cur == key {
                return true;
            }
            let parent = self.parent_key(cur);
            if parent == cur {
                return false;
            }
            cur = parent;
        }
    }

    /// Updates this top-level window's focus state (e.g. when a popup opens or closes),
    /// dispatching `blur`/`focus` to the currently focused leaf frame without clearing
    /// `document.activeElement` so focus restores cleanly when the popup closes.
    pub fn set_window_focused(&self, focused: bool) {
        let target = {
            let mut state = self.focus.borrow_mut();
            if state.window_focused == focused {
                return;
            }
            state.window_focused = focused;
            state.target
        };
        if let Some(page) = self.page_dom(target).filter(|p| !p.is_disposed()) {
            if focused {
                if let Some(chain) = self.focus_chain(target) {
                    let seq = pyro_webapi::next_focus_seq();
                    for link in &chain {
                        if let Some(p) = &link.page_dom {
                            p.set_sw_focus_seq(seq);
                        }
                    }
                }
            }
            pyro_webapi::input::fire_window_focus_transition(&page, focused);
        }
    }

    /// Called by native bindings before local focusing steps, including no-op
    /// local requests: a document's remembered active element is not the page's
    /// active frame. A false result means handled here, stale, or superseded.
    pub fn request_focus(
        &self,
        source: FrameKey,
        loader: &LoaderId,
        target: FocusTarget,
        token: &FocusTransition,
    ) -> bool {
        if !self.matches(source, loader) || !token.is_current() {
            return false;
        }
        let redirected = match target {
            FocusTarget::Element(node) => self.owner(node),
            _ => None,
        };
        let destination = redirected.unwrap_or(source);
        let Some(chain) = self.focus_chain(destination) else { return false };
        if !self.focus_chain_current(&chain, token) {
            return false;
        }
        let previous_target = {
            let mut state = self.focus.borrow_mut();
            if let Some(previous) = state.transition.replace(token.clone()) {
                if !previous.ptr_eq(token) {
                    previous.cancel();
                }
            }
            let previous_target = state.target;
            if !matches!(target, FocusTarget::Blur(_)) {
                state.target = destination;
            }
            previous_target
        };
        // Explicit blur changes the document's active element, not frame identity.
        if matches!(target, FocusTarget::Blur(_)) {
            return token.is_current();
        }
        // Fast path: single-frame page already focused — no other frames to blur
        // and no ancestor frames to focus.
        if previous_target == destination && chain.len() == 1 && self.children.borrow().is_empty() {
            let seq = pyro_webapi::next_focus_seq();
            if let Some(p) = &chain[0].page_dom {
                p.set_sw_focus_seq(seq);
            }
            return token.is_current();
        }
        // Reentry can interrupt a previous chain halfway through. Reconcile all
        // currently focused documents, deepest first; this scan clears stale
        // flags and never chooses the destination frame.
        let mut old: Vec<_> = self
            .keys()
            .into_iter()
            .filter_map(|key| {
                let depth = self.focus_depth(key)?;
                Some((depth, key, self.with_frame(key, |f| f.page_dom.clone())?))
            })
            .collect();
        old.sort_by_key(|(depth, _, _)| std::cmp::Reverse(*depth));
        for (_, key, page) in old {
            if !self.focus_chain_current(&chain, token) {
                return false;
            }
            let Some(page) = page else { continue };
            let current = page.dom.borrow().focused(page.document()).ok().flatten();
            // Local native steps preserve same-document relatedTarget.
            if current.is_some() && !chain.iter().any(|link| link.key == key) {
                pyro_webapi::input::blur_document_with_transition(&page, token);
            }
        }
        for pair in chain.windows(2) {
            if !self.focus_chain_current(&chain, token) {
                return false;
            }
            if let (Some(page), Some(owner)) = (&pair[0].page_dom, pair[1].owner) {
                pyro_webapi::input::focus_owner_with_transition(page, owner, token);
            }
        }
        if !self.focus_chain_current(&chain, token) {
            return false;
        }
        if !matches!(target, FocusTarget::Blur(_)) {
            let seq = pyro_webapi::next_focus_seq();
            for link in &chain {
                if let Some(p) = &link.page_dom {
                    p.set_sw_focus_seq(seq);
                }
            }
        }
        // Window `blur`/`focus` follow the focused frame (the leaf), as in Chrome: the previous
        // focused frame's Window gets `blur` even when it stays an ancestor of the new one
        // (focus-event-after-iframe-gets-focus.html expects `outerlog:windowblur`), and only the
        // new focused frame's Window gets `focus`, not each ancestor that entered the chain.
        if previous_target != destination {
            let old = self.focus_chain(previous_target).unwrap_or_default();
            if let Some(page) = old.last().and_then(|link| link.page_dom.as_ref()) {
                pyro_webapi::lifecycle::window_focus(page, false);
            }
            if !self.focus_chain_current(&chain, token) {
                return false;
            }
            if let Some(page) = chain.last().and_then(|link| link.page_dom.as_ref()) {
                pyro_webapi::lifecycle::window_focus(page, true);
            }
            if !self.focus_chain_current(&chain, token) {
                return false;
            }
        }
        if redirected.is_some() {
            if let Some(page) = &chain.last().expect("nonempty chain").page_dom {
                pyro_webapi::input::focus_window_with_transition(page, token);
            }
            false
        } else {
            true
        }
    }

    /// Called before removing/replacing documents, without dispatching JS. A
    /// detached focused subtree resets the entire chain to the root body, never
    /// its old editing selection; navigation retains the frame identity.
    pub fn invalidate_focus(&self, key: FrameKey, detached: bool) {
        let selected = self.focus.borrow().target;
        let Some(chain) = self.focus_chain(selected) else { return };
        if !chain.iter().any(|link| link.key == key) {
            return;
        }
        let fallback = if detached { self.page.into() } else { key };
        {
            let mut state = self.focus.borrow_mut();
            if let Some(token) = state.transition.take() {
                token.cancel();
            }
            state.target = fallback;
        }
        for link in chain {
            if detached || link.key == key {
                if let Some(page) = link.page_dom {
                    pyro_webapi::input::clear_document_focus(&page);
                }
            }
        }
    }

    /// Resets the host's active focus target to `key` without clearing `key`'s
    /// document focus (used when parking a document in BFCache).
    pub fn park_focus(&self, key: FrameKey) {
        let selected = self.focus.borrow().target;
        let Some(chain) = self.focus_chain(selected) else { return };
        if !chain.iter().any(|link| link.key == key) {
            return;
        }
        let mut state = self.focus.borrow_mut();
        if let Some(token) = state.transition.take() {
            token.cancel();
        }
        state.target = key;
    }
}

impl Browser {
    /// Fresh, owned snapshot of the page's active frame. Inspector evaluation
    /// does not select a frame. Call again for each input command; no registry
    /// borrow or remembered editable target escapes through this accessor.
    pub fn focused_frame(&self, page: PageId) -> Option<Frame> {
        self.sync_root(page);
        let host = &self.page(page)?.frames;
        let key = host.focus.borrow().target;
        let frame = host.frame(key)?;
        if frame.page_dom.as_ref().is_none_or(|p| p.is_disposed()) || frame.main_realm().is_none_or(|r| r.is_disposed())
        {
            return None;
        }
        Some(frame)
    }
}
