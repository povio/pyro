//! Top-layer state of elements: modal dialogs (`:modal`) and showing
//! popovers (`:popover-open`), the top layer's order, the auto and hint
//! popover stacks and each showing popover's invoker. Removing an element
//! from its tree closes it and takes it out of all of them; `moveBefore`
//! keeps them.
//!
//! The topmost modal dialog blocks its document: everything outside it is
//! inert ([`Dom::is_inert`], and the computed `inert` the hit test and the
//! focus checks read).

use rustc_hash::{FxHashMap, FxHashSet};

use crate::dom::Dom;
use crate::error::DomResult;
use crate::node::NodeId;

/// The enumerated states of the HTML popover attribute. A missing attribute has no state.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PopoverType {
    Auto,
    Hint,
    Manual,
}

impl PopoverType {
    pub fn from_value(value: &str) -> Self {
        if value.is_empty() || value.eq_ignore_ascii_case("auto") {
            Self::Auto
        } else if value.eq_ignore_ascii_case("hint") {
            Self::Hint
        } else {
            Self::Manual
        }
    }

    pub fn keyword(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Hint => "hint",
            Self::Manual => "manual",
        }
    }
}

/// Which popover stack a showing popover belongs to (HTML "popover
/// attribute" states that have light dismiss).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PopoverStack {
    Auto,
    Hint,
}

#[derive(Default)]
pub(crate) struct TopLayer {
    /// Dialogs shown with `showModal()`.
    modal: FxHashSet<NodeId>,
    /// Elements whose fullscreen flag is set (`:fullscreen`; the embedder keeps the stack).
    fullscreen: FxHashSet<NodeId>,
    /// The active WebXR DOM overlay root element (`:xr-overlay`).
    xr_overlay: Option<NodeId>,
    /// Elements whose loaded image is animated (`:animated-image`).
    animated_images: FxHashSet<NodeId>,
    /// Active declarative WebMCP forms (`:tool-form-active`) and submit buttons (`:tool-submit-active`).
    pub(crate) tool_forms: FxHashSet<NodeId>,
    pub(crate) tool_submits: FxHashSet<NodeId>,
    /// Fullscreen elements a removal took out of fullscreen (their document at that time, the
    /// element), until the embedder queues the `fullscreenchange` the removing steps owe.
    removed_fullscreen: Vec<(NodeId, NodeId)>,
    /// The element in Picture-in-Picture of each document (`:picture-in-picture`; the embedder keeps the
    /// state): documents of one store (a page's frames) each have their own. It is not in the top layer: the
    /// window is the browser's, not the page's.
    picture_in_picture: rustc_hash::FxHashMap<NodeId, NodeId>,
    /// Popovers whose visibility state is "showing".
    popovers: FxHashSet<NodeId>,
    /// Showing elements whose popover attribute changed state during a DOM write.
    changed_popovers: Vec<NodeId>,
    /// `<dialog>` elements whose `open` attribute was removed during a DOM write.
    closed_dialogs: Vec<NodeId>,
    /// The document's top layer, bottom first: modal dialogs and showing
    /// popovers in the order they entered it.
    order: Vec<NodeId>,
    /// Each element's index in `order`, so its rank (asked per element of
    /// every render snapshot and hit test) costs no scan of the top layer.
    /// Entering on top and leaving from the top keep it; leaving from below
    /// marks it stale (`None`), and the next read rebuilds it once, so
    /// hiding many popovers in a row costs no renumbering each.
    rank: std::cell::RefCell<Option<FxHashMap<NodeId, usize>>>,
    /// Showing `popover=auto` popovers, bottom first, and the selects whose
    /// picker is open (it is an auto popover).
    auto_stack: Vec<NodeId>,
    /// Selects (customizable, `appearance: base-select`) whose picker is
    /// open: they match `:open` ([`Dom::set_select_picker_open`]).
    pickers: FxHashSet<NodeId>,
    /// `<input>` controls whose picker is open: they match `:open`
    /// ([`Dom::set_input_picker_open`]).
    input_pickers: FxHashSet<NodeId>,
    /// Showing `popover=hint` popovers, bottom first.
    hint_stack: Vec<NodeId>,
    /// The element that showed each showing popover (`popovertarget`,
    /// `commandfor`, `showPopover({source})`).
    invokers: FxHashMap<NodeId, NodeId>,
    /// Popovers whose implicit anchor is their invoker's `::interest-button` pseudo-element.
    interest_button_invokers: FxHashSet<NodeId>,
    /// Interest invokers that have interest, each with its target (`:interest-source`,
    /// `:interest-target`; [`Dom::set_interest`]).
    interest: FxHashMap<NodeId, NodeId>,
    /// Permission elements whose permission is granted (`:granted`; [`Dom::set_granted`]).
    granted: FxHashSet<NodeId>,
    /// `<option>` elements currently matching `:filtered` (combobox / filterable select).
    filtered_options: FxHashSet<NodeId>,
    /// Owner (`<datalist>` / `<select>`) -> active `<option>` matching `:active-option`.
    active_options: FxHashMap<NodeId, NodeId>,
    /// Elements no longer modal or showing that stay in `order` while an `overlay` transition
    /// runs (css-position-4 "remove from the top layer later"; [`Dom::keep_in_top_layer`]).
    pending: FxHashSet<NodeId>,
}

impl TopLayer {
    pub(crate) fn has_any_remove_state(&self) -> bool {
        !self.modal.is_empty()
            || !self.popovers.is_empty()
            || !self.pending.is_empty()
            || !self.pickers.is_empty()
            || !self.fullscreen.is_empty()
            || !self.interest.is_empty()
            || !self.granted.is_empty()
    }

    /// Puts `el` on top of the top layer (out of its place first, if in it).
    fn enter(&mut self, el: NodeId) {
        self.pending.remove(&el);
        self.exit(el);
        if let Some(rank) = self.rank.get_mut() {
            rank.insert(el, self.order.len());
        }
        self.order.push(el);
    }

    /// Takes `el` out of the top layer's order; the ones above it move down.
    fn exit(&mut self, el: NodeId) {
        if !self.pending.is_empty() && self.pending.contains(&el) {
            return;
        }
        let at = match self.rank.get_mut() {
            Some(rank) => rank.remove(&el),
            None => self.order.iter().position(|&e| e == el),
        };
        let Some(at) = at else { return };
        self.order.remove(at);
        if at != self.order.len() {
            *self.rank.get_mut() = None;
        }
    }

    /// `el`'s index in `order`.
    fn rank_of(&self, el: NodeId) -> Option<usize> {
        let mut rank = self.rank.borrow_mut();
        let rank = rank.get_or_insert_with(|| self.order.iter().enumerate().map(|(i, &e)| (e, i)).collect());
        rank.get(&el).copied()
    }

    fn leave(&mut self, el: NodeId) {
        self.exit(el);
        self.auto_stack.retain(|&e| e != el);
        self.hint_stack.retain(|&e| e != el);
        self.invokers.remove(&el);
        self.interest_button_invokers.remove(&el);
    }

    fn stack(&mut self, which: PopoverStack) -> &mut Vec<NodeId> {
        match which {
            PopoverStack::Auto => &mut self.auto_stack,
            PopoverStack::Hint => &mut self.hint_stack,
        }
    }
}

impl Dom {
    /// Sets or clears a dialog's "is modal" flag; a modal dialog enters the
    /// top layer above everything in it.
    pub fn set_modal(&mut self, el: NodeId, modal: bool) -> DomResult<()> {
        self.check(el)?;
        let changed = if modal { self.top_layer.modal.insert(el) } else { self.top_layer.modal.remove(&el) };
        if changed {
            let tl = &mut self.top_layer;
            if modal {
                tl.enter(el);
            } else {
                tl.exit(el);
            }
            // An un-annotated bump: styles that read `:modal`, the inertness
            // the modal causes and the paint order start over.
            self.bump();
        }
        Ok(())
    }

    /// Sets or clears an element's fullscreen flag (Fullscreen: `:fullscreen` matches it). An
    /// element in fullscreen is in the top layer: it enters on top of everything in it, and a
    /// request on an element already fullscreen moves it back to the top (WPT fullscreen/api/
    /// fullscreen-reordering); leaving fullscreen takes it out again.
    pub fn set_fullscreen(&mut self, el: NodeId, fullscreen: bool) -> DomResult<()> {
        let i = self.check(el)?;
        // The document element is not moved to the top layer (`:not(:root):fullscreen`).
        let root = self.n(i).parent != crate::node::NIL && matches!(self.n(self.n(i).parent).kind, crate::node::NodeKind::Document(_));
        let tl = &mut self.top_layer;
        let changed = if fullscreen { tl.fullscreen.insert(el) } else { tl.fullscreen.remove(&el) };
        let moved = if root {
            false
        } else if fullscreen {
            let on_top = tl.order.last() == Some(&el);
            tl.enter(el);
            !on_top
        } else {
            // (Not one that is also a modal dialog or showing popover: it stays where it is.)
            let stays = tl.modal.contains(&el) || tl.popovers.contains(&el);
            if !stays {
                tl.exit(el);
            }
            changed && !stays
        };
        if changed || moved {
            // Styles that read `:fullscreen`, and the paint order, start over.
            self.bump();
        }
        Ok(())
    }

    /// Whether the element's fullscreen flag is set.
    pub fn is_fullscreen(&self, el: NodeId) -> bool {
        self.top_layer.fullscreen.contains(&el)
    }

    pub(crate) fn is_fullscreen_idx(&self, idx: u32) -> bool {
        !self.top_layer.fullscreen.is_empty() && self.top_layer.fullscreen.contains(&self.id_of(idx))
    }

    /// Makes `el` the element `:picture-in-picture` matches in its document (which then has no other), or
    /// (with `on` false) clears it when it is that element (Picture-in-Picture: the video in the
    /// Picture-in-Picture window). Styles that read the state start over.
    pub fn set_picture_in_picture(&mut self, el: NodeId, on: bool) -> DomResult<()> {
        self.check(el)?;
        let doc = self.node_document(el)?;
        let changed = if on {
            self.top_layer.picture_in_picture.insert(doc, el) != Some(el)
        } else {
            let before = self.top_layer.picture_in_picture.len();
            self.top_layer.picture_in_picture.retain(|_, &mut v| v != el);
            self.top_layer.picture_in_picture.len() != before
        };
        if changed {
            self.bump();
        }
        Ok(())
    }

    /// The element in Picture-in-Picture in `document`, if any.
    pub fn picture_in_picture_element(&self, document: NodeId) -> Option<NodeId> {
        self.top_layer.picture_in_picture.get(&document).copied()
    }

    pub(crate) fn is_picture_in_picture_idx(&self, idx: u32) -> bool {
        !self.top_layer.picture_in_picture.is_empty() && {
            let id = self.id_of(idx);
            self.top_layer.picture_in_picture.values().any(|&el| el == id)
        }
    }

    /// Whether the dialog was shown with `showModal()` and not closed since.
    pub fn is_modal(&self, el: NodeId) -> bool {
        self.top_layer.modal.contains(&el)
    }

    /// pyro: whether the element at `idx` is a dialog in the top layer: modal, or kept there
    /// after closing for its `overlay` transition ([`Dom::keep_in_top_layer`]). The UA sheet
    /// lays such a dialog out as a modal one (`:-moz-topmost-modal`, Chromium's
    /// `:-internal-dialog-in-top-layer`; WPT css-position `overlay/overlay-transition-dialog`).
    pub(crate) fn is_dialog_in_top_layer_idx(&self, idx: u32) -> bool {
        let tl = &self.top_layer;
        if tl.modal.is_empty() && tl.pending.is_empty() {
            return false;
        }
        let id = self.id_of(idx);
        tl.pending.contains(&id)
            || (tl.modal.contains(&id)
                && self.n(idx).element().is_some_and(|e| e.is_html() && &*e.name.local == "dialog"))
    }

    /// pyro: makes `el` the scope of an active element-scoped view transition (`Some`), or no
    /// longer one (`None`). The UA sheet gives a scope `view-transition-name: root` and
    /// `view-transition-scope: all` (`:-pyro-active-view-transition-scope`, as in Chrome). A
    /// scope that keeps its size (`Some(true)`, from the start of its transition until its update
    /// callback is done) is laid out at its border-box size from before (css-view-transitions-2:
    /// size containment with the last remembered size; not part of its computed style).
    pub fn set_view_transition_scope(&mut self, el: NodeId, state: Option<bool>) {
        let changed = match state {
            Some(contained) => self.view_transition_scopes.insert(el, contained) != Some(contained),
            None => self.view_transition_scopes.remove(&el).is_some(),
        };
        if changed {
            // (A state change of the element alone: its render state attribute.)
            self.bump();
            if let Ok(i) = self.check(el) {
                self.note(crate::dom::Change::State(i));
            }
        }
    }

    /// pyro: makes `el` a root whose view transition is active (`Some(types)`: `:active-view-transition`
    /// matches it from `startViewTransition()` until the transition is done, and
    /// `:active-view-transition-type()` matches any of `types`), or no longer one (`None`)
    /// (css-view-transitions-2 "active view transition"). The caller leaves out the reserved types.
    pub fn set_view_transition_active(&mut self, el: NodeId, types: Option<Vec<String>>) {
        let changed = match types {
            Some(types) => {
                let types: Box<[Box<str>]> = types.into_iter().map(String::into_boxed_str).collect();
                self.view_transition_actives.insert(el, types.clone()).as_deref() != Some(&*types)
            }
            None => self.view_transition_actives.remove(&el).is_some(),
        };
        if changed {
            self.bump();
            if let Ok(i) = self.check(el) {
                self.note(crate::dom::Change::State(i));
            }
        }
    }

    /// The types of the active view transition `idx` is the root of ([`Dom::set_view_transition_active`]).
    pub(crate) fn view_transition_active_idx(&self, idx: u32) -> Option<&[Box<str>]> {
        if self.view_transition_actives.is_empty() {
            return None;
        }
        self.view_transition_actives.get(&self.id_of(idx)).map(|types| &**types)
    }

    /// pyro: whether the element at `idx` is the scope of an active element-scoped view
    /// transition (`Some`), and whether it keeps its size ([`Dom::set_view_transition_scope`]).
    pub(crate) fn view_transition_scope_idx(&self, idx: u32) -> Option<bool> {
        if self.view_transition_scopes.is_empty() {
            return None;
        }
        self.view_transition_scopes.get(&self.id_of(idx)).copied()
    }

    pub(crate) fn is_modal_idx(&self, idx: u32) -> bool {
        !self.top_layer.modal.is_empty() && self.top_layer.modal.contains(&self.id_of(idx))
    }

    /// The modal dialog highest in the top layer: the one that blocks the
    /// document.
    pub fn topmost_modal(&self) -> Option<NodeId> {
        if self.top_layer.modal.is_empty() {
            return None;
        }
        // The modal dialogs are a handful, the top layer can be large.
        let tl = &self.top_layer;
        tl.modal.iter().filter_map(|&e| Some((tl.rank_of(e)?, e))).max_by_key(|&(r, _)| r).map(|(_, e)| e)
    }

    /// The highest-ranked modal dialog in `doc` (`Document` NodeId).
    pub fn topmost_modal_for(&self, doc: NodeId) -> Option<NodeId> {
        let doc_idx = self.check(doc).ok()?;
        self.topmost_modal_in(doc_idx)
    }

    /// The highest-ranked modal dialog in `doc` (`owner_doc` index).
    fn topmost_modal_in(&self, doc: u32) -> Option<NodeId> {
        if self.top_layer.modal.is_empty() {
            return None;
        }
        let tl = &self.top_layer;
        tl.modal
            .iter()
            .filter_map(|&e| {
                let idx = self.check(e).ok()?;
                (self.n(idx).owner_doc == doc).then(|| Some((tl.rank_of(e)?, e))).flatten()
            })
            .max_by_key(|&(r, _)| r)
            .map(|(_, e)| e)
    }

    /// The highest-ranked modal dialog or fullscreen element in the top layer:
    /// both block the rest of the document and escape ancestor `inert` (HTML
    /// "blocked by a modal dialog" and Fullscreen inertness).
    pub fn topmost_blocking(&self) -> Option<NodeId> {
        if self.top_layer.modal.is_empty() && self.top_layer.fullscreen.is_empty() {
            return None;
        }
        let tl = &self.top_layer;
        tl.modal
            .iter()
            .chain(tl.fullscreen.iter())
            .filter_map(|&e| Some((tl.rank_of(e)?, e)))
            .max_by_key(|&(r, _)| r)
            .map(|(_, e)| e)
    }

    /// The highest-ranked modal dialog or fullscreen element in `doc` (`Document` NodeId).
    pub fn topmost_blocking_for(&self, doc: NodeId) -> Option<NodeId> {
        let doc_idx = self.check(doc).ok()?;
        self.topmost_blocking_in(doc_idx)
    }

    /// The highest-ranked modal dialog or fullscreen element in `doc` (`owner_doc` index).
    fn topmost_blocking_in(&self, doc: u32) -> Option<NodeId> {
        if self.top_layer.modal.is_empty() && self.top_layer.fullscreen.is_empty() {
            return None;
        }
        let tl = &self.top_layer;
        tl.modal
            .iter()
            .chain(tl.fullscreen.iter())
            .filter_map(|&e| {
                let idx = self.check(e).ok()?;
                (self.n(idx).owner_doc == doc).then(|| Some((tl.rank_of(e)?, e))).flatten()
            })
            .max_by_key(|&(r, _)| r)
            .map(|(_, e)| e)
    }

    /// Sets a popover's visibility state: showing (`true`) or hidden. A
    /// showing popover enters the top layer; a hidden one leaves it and its
    /// popover stack.
    pub fn set_popover_showing(&mut self, el: NodeId, showing: bool) -> DomResult<()> {
        self.check(el)?;
        let changed = if showing { self.top_layer.popovers.insert(el) } else { self.top_layer.popovers.remove(&el) };
        if changed {
            if showing {
                self.top_layer.enter(el);
            } else {
                self.top_layer.leave(el);
            }
            // An un-annotated bump: styles that read `:popover-open` start over.
            self.bump();
        }
        Ok(())
    }

    /// Takes `el` out of the showing popovers and both popover stacks whatever its state (a node
    /// [`Dom::set_popover_showing`] refuses, or one left on a stack while not showing), so that
    /// "hide all popovers until" always makes progress.
    pub fn drop_popover(&mut self, el: NodeId) {
        if self.top_layer.popovers.remove(&el) {
            self.bump();
        }
        if self.top_layer.pickers.contains(&el) {
            let _ = self.set_select_picker_open(el, false);
        }
        self.top_layer.leave(el);
    }

    /// Opens or closes a select's picker. An open picker is an auto popover: it is on top of
    /// the auto popover stack (other auto popovers, dialogs and light dismiss close it) and the
    /// select matches `:open`. The bindings run the steps around it (`popover.rs`).
    pub fn set_select_picker_open(&mut self, el: NodeId, open: bool) -> DomResult<()> {
        let i = self.check(el)?;
        let changed = if open { self.top_layer.pickers.insert(el) } else { self.top_layer.pickers.remove(&el) };
        self.top_layer.auto_stack.retain(|&e| e != el);
        if open {
            self.top_layer.auto_stack.push(el);
        }
        if changed {
            self.bump();
            self.note(crate::dom::Change::State(i));
        }
        Ok(())
    }

    /// Opens or closes an `<input>`'s picker. An open picker is an auto popover: it is on top of
    /// the auto popover stack (other auto popovers, dialogs and light dismiss close it) and the
    /// input matches `:open`.
    pub fn set_input_picker_open(&mut self, el: NodeId, open: bool) -> DomResult<()> {
        let i = self.check(el)?;
        let changed = if open {
            self.top_layer.input_pickers.insert(el)
        } else {
            self.top_layer.input_pickers.remove(&el)
        };
        self.top_layer.auto_stack.retain(|&e| e != el);
        if open {
            self.top_layer.auto_stack.push(el);
        }
        if changed {
            self.bump();
            self.note(crate::dom::Change::State(i));
        }
        Ok(())
    }

    /// Gives an interest invoker interest in its target (`Some`), or takes it away (`None`): the
    /// invoker matches `:interest-source` and the target `:interest-target` meanwhile. The
    /// bindings run the steps around it (`pyro-webapi/src/interest.rs`). One invoker has one
    /// target at a time, a target can have several invokers interested.
    pub fn set_interest(&mut self, invoker: NodeId, target: Option<NodeId>) -> DomResult<()> {
        let ii = self.check(invoker)?;
        let old = match target {
            Some(t) => {
                let ti = self.check(t)?;
                let old = self.top_layer.interest.insert(invoker, t);
                if old == Some(t) {
                    return Ok(());
                }
                self.note(crate::dom::Change::State(ti));
                old
            }
            None => self.top_layer.interest.remove(&invoker),
        };
        if let Some(old) = old.filter(|&o| Some(o) != target) {
            if let Ok(oi) = self.check(old) {
                self.note(crate::dom::Change::State(oi));
            }
        }
        if old.is_some() || target.is_some() {
            self.bump();
            self.note(crate::dom::Change::State(ii));
        }
        Ok(())
    }

    /// Whether a permission element's permission is granted (`:granted`; the bindings keep it
    /// up to date, `pyro-webapi/src/permission_element.rs`). Only a change restyles.
    pub fn set_granted(&mut self, el: NodeId, granted: bool) -> DomResult<()> {
        let i = self.check(el)?;
        let changed = if granted { self.top_layer.granted.insert(el) } else { self.top_layer.granted.remove(&el) };
        if changed {
            self.bump();
            self.note(crate::dom::Change::State(i));
        }
        Ok(())
    }

    pub(crate) fn is_granted_idx(&self, idx: u32) -> bool {
        !self.top_layer.granted.is_empty() && self.top_layer.granted.contains(&self.id_of(idx))
    }

    /// Set or clear the active WebXR DOM overlay root element (`:xr-overlay`).
    pub fn set_xr_overlay(&mut self, el: Option<NodeId>) {
        let prev = self.top_layer.xr_overlay;
        if prev == el {
            return;
        }
        self.top_layer.xr_overlay = el;
        self.bump();
        if let Some(p) = prev.and_then(|id| self.check(id).ok()) {
            self.note(crate::dom::Change::State(p));
        }
        if let Some(n) = el.and_then(|id| self.check(id).ok()) {
            self.note(crate::dom::Change::State(n));
        }
    }

    pub(crate) fn is_xr_overlay_idx(&self, idx: u32) -> bool {
        self.top_layer.xr_overlay == Some(self.id_of(idx))
    }

    /// Set or clear whether `el` has a loaded animated image (`:animated-image`).
    pub fn set_animated_image(&mut self, el: NodeId, animated: bool) {
        let changed = if animated {
            self.top_layer.animated_images.insert(el)
        } else {
            self.top_layer.animated_images.remove(&el)
        };
        if changed {
            self.bump();
            if let Ok(idx) = self.check(el) {
                self.note(crate::dom::Change::State(idx));
            }
        }
    }

    /// Returns all currently registered animated image elements.
    pub fn animated_images(&self) -> Vec<NodeId> {
        self.top_layer.animated_images.iter().copied().collect()
    }

    pub(crate) fn is_animated_image_idx(&self, idx: u32) -> bool {
        !self.top_layer.animated_images.is_empty() && self.top_layer.animated_images.contains(&self.id_of(idx))
    }

    /// Set or clear `:tool-form-active` on `form` and `:tool-submit-active` on `submitter`.
    pub fn set_tool_active(&mut self, form: NodeId, submitter: Option<NodeId>, active: bool) {
        let changed_form = if active {
            self.top_layer.tool_forms.insert(form)
        } else {
            self.top_layer.tool_forms.remove(&form)
        };
        if changed_form {
            self.bump();
            if let Ok(idx) = self.check(form) {
                self.note(crate::dom::Change::State(idx));
            }
        }
        if let Some(sub) = submitter {
            let changed_sub = if active {
                self.top_layer.tool_submits.insert(sub)
            } else {
                self.top_layer.tool_submits.remove(&sub)
            };
            if changed_sub {
                self.bump();
                if let Ok(idx) = self.check(sub) {
                    self.note(crate::dom::Change::State(idx));
                }
            }
        }
    }

    pub fn is_tool_form_active(&self, el: NodeId) -> bool {
        !self.top_layer.tool_forms.is_empty() && self.top_layer.tool_forms.contains(&el)
    }

    pub(crate) fn is_tool_form_active_idx(&self, idx: u32) -> bool {
        !self.top_layer.tool_forms.is_empty() && self.top_layer.tool_forms.contains(&self.id_of(idx))
    }

    pub(crate) fn is_tool_submit_active_idx(&self, idx: u32) -> bool {
        !self.top_layer.tool_submits.is_empty() && self.top_layer.tool_submits.contains(&self.id_of(idx))
    }

    /// Sets the active `@navigation` transition URLs `(at, from, to)`; returns true if changed.
    pub fn set_navigation_urls(
        &mut self,
        urls: (Option<String>, Option<String>, Option<String>),
    ) -> bool {
        if self.navigation_urls == urls {
            return false;
        }
        self.navigation_urls = urls;
        self.bump();
        true
    }

    /// Active `@navigation` transition URLs `(at, from, to)`.
    pub fn navigation_urls(&self) -> &(Option<String>, Option<String>, Option<String>) {
        &self.navigation_urls
    }

    /// Sets the active `:navigation-source` element (link, submitter, or form).
    pub fn set_navigation_source(&mut self, el: Option<NodeId>) {
        if self.navigation_source == el {
            return;
        }
        let old = self.navigation_source.take();
        self.navigation_source = el;
        self.bump();
        if let Some(id) = old {
            if let Ok(idx) = self.check(id) {
                self.note(crate::dom::Change::State(idx));
            }
        }
        if let Some(id) = el {
            if let Ok(idx) = self.check(id) {
                self.note(crate::dom::Change::State(idx));
            }
        }
    }

    /// Active `:navigation-source` element (link, submitter, or form).
    pub fn navigation_source(&self) -> Option<NodeId> {
        self.navigation_source
    }

    pub(crate) fn is_navigation_source_idx(&self, idx: u32) -> bool {
        self.navigation_source == Some(self.id_of(idx))
    }

    /// True if any rare global render-state table (top-layer, popovers, view transitions,
    /// fullscreen, PiP, interest, granted, XR overlay, animated images, WebMCP tools,
    /// filtered/active options, navigation source) is non-empty.
    #[inline]
    pub(crate) fn has_any_global_render_state(&self) -> bool {
        let tl = &self.top_layer;
        !tl.popovers.is_empty()
            || !tl.modal.is_empty()
            || !tl.pending.is_empty()
            || !tl.fullscreen.is_empty()
            || !tl.picture_in_picture.is_empty()
            || !tl.interest.is_empty()
            || !tl.granted.is_empty()
            || tl.xr_overlay.is_some()
            || !tl.animated_images.is_empty()
            || !tl.tool_forms.is_empty()
            || !tl.tool_submits.is_empty()
            || !tl.filtered_options.is_empty()
            || !tl.active_options.is_empty()
            || !tl.pickers.is_empty()
            || !tl.input_pickers.is_empty()
            || !self.view_transition_scopes.is_empty()
            || !self.view_transition_actives.is_empty()
            || self.navigation_source.is_some()
    }

    /// The target `invoker` has interest in.
    pub fn interest_target_of(&self, invoker: NodeId) -> Option<NodeId> {
        self.top_layer.interest.get(&invoker).copied()
    }

    /// The invokers that have interest in `target`.
    pub fn interest_sources_of(&self, target: NodeId) -> Vec<NodeId> {
        self.top_layer.interest.iter().filter(|&(_, &t)| t == target).map(|(&s, _)| s).collect()
    }

    pub(crate) fn is_interest_source_idx(&self, idx: u32) -> bool {
        !self.top_layer.interest.is_empty() && self.top_layer.interest.contains_key(&self.id_of(idx))
    }

    pub(crate) fn is_interest_target_idx(&self, idx: u32) -> bool {
        // A handful of invokers have interest at a time.
        !self.top_layer.interest.is_empty() && {
            let id = self.id_of(idx);
            self.top_layer.interest.values().any(|&t| t == id)
        }
    }

    /// Whether a select's picker is open.
    pub fn is_select_picker_open(&self, el: NodeId) -> bool {
        !self.top_layer.pickers.is_empty() && self.top_layer.pickers.contains(&el)
    }

    /// Whether an `<input>`'s picker is open.
    pub fn is_input_picker_open(&self, el: NodeId) -> bool {
        !self.top_layer.input_pickers.is_empty() && self.top_layer.input_pickers.contains(&el)
    }

    /// Sets or clears `:filtered` on an `<option>` element.
    pub fn set_option_filtered(&mut self, option: NodeId, filtered: bool) -> DomResult<()> {
        let idx = self.check(option)?;
        let changed = if filtered {
            self.top_layer.filtered_options.insert(option)
        } else {
            self.top_layer.filtered_options.remove(&option)
        };
        if changed {
            self.bump();
            self.note(crate::dom::Change::State(idx));
        }
        Ok(())
    }

    pub fn is_option_filtered(&self, option: NodeId) -> bool {
        !self.top_layer.filtered_options.is_empty() && self.top_layer.filtered_options.contains(&option)
    }

    pub(crate) fn is_option_filtered_idx(&self, idx: u32) -> bool {
        !self.top_layer.filtered_options.is_empty() && self.top_layer.filtered_options.contains(&self.id_of(idx))
    }

    /// Sets or clears `:active-option` for `owner` (`<datalist>` or `<select>`).
    pub fn set_active_option(&mut self, owner: NodeId, option: Option<NodeId>) -> DomResult<()> {
        self.check(owner)?;
        let old = match option {
            Some(opt) => {
                self.check(opt)?;
                let prev = self.top_layer.active_options.insert(owner, opt);
                if prev == Some(opt) {
                    return Ok(());
                }
                if let Ok(oi) = self.check(opt) {
                    self.note(crate::dom::Change::State(oi));
                }
                prev
            }
            None => self.top_layer.active_options.remove(&owner),
        };
        if let Some(prev) = old.filter(|&o| Some(o) != option) {
            if let Ok(pi) = self.check(prev) {
                self.note(crate::dom::Change::State(pi));
            }
        }
        if old.is_some() || option.is_some() {
            self.bump();
        }
        Ok(())
    }

    pub fn active_option_for(&self, owner: NodeId) -> Option<NodeId> {
        self.top_layer.active_options.get(&owner).copied()
    }

    pub(crate) fn is_active_option_idx(&self, idx: u32) -> bool {
        !self.top_layer.active_options.is_empty() && {
            let id = self.id_of(idx);
            self.top_layer.active_options.values().any(|&o| o == id)
        }
    }

    pub(crate) fn is_select_picker_open_idx(&self, idx: u32) -> bool {
        !self.top_layer.pickers.is_empty() && self.top_layer.pickers.contains(&self.id_of(idx))
    }

    pub(crate) fn is_input_picker_open_idx(&self, idx: u32) -> bool {
        !self.top_layer.input_pickers.is_empty()
            && self.top_layer.input_pickers.contains(&self.id_of(idx))
    }

    pub fn open_select_pickers_empty(&self) -> bool {
        self.top_layer.pickers.is_empty()
    }

    /// Open customizable-select pickers in bottom-to-top auto-stack order.
    pub fn open_select_pickers(&self) -> Vec<NodeId> {
        if self.top_layer.pickers.is_empty() {
            return Vec::new();
        }
        self.top_layer
            .auto_stack
            .iter()
            .copied()
            .filter(|e| self.top_layer.pickers.contains(e))
            .collect()
    }

    pub fn is_select_invoker_descendant(&self, select: NodeId, node: NodeId) -> bool {
        if node == select {
            return true;
        }
        let Ok(sel) = self.check(select) else { return false };
        let Ok(mut cur) = self.check(node) else { return false };
        let nil = crate::node::NIL;
        let first_el = {
            let mut c = self.n(sel).first_child;
            while c != nil && !self.n(c).is_element() {
                c = self.n(c).next;
            }
            c
        };
        if first_el == nil || self.html_local(first_el).map(|l| &**l) != Some("button") {
            return false;
        }
        while cur != nil && cur != sel {
            if cur == first_el {
                return true;
            }
            cur = self.n(cur).parent;
        }
        false
    }

    /// Top-layer rank for an element inside an open `<select>`'s `::picker(select)` (its
    /// non-invoker descendants paint and hit-test above document flow).
    pub(crate) fn open_select_picker_rank(&self, node: NodeId) -> Option<usize> {
        if self.top_layer.pickers.is_empty() {
            return None;
        }
        let mut cur = self.parent_element(node).ok().flatten();
        while let Some(el) = cur {
            if self.is_select_picker_open(el) && !self.is_select_invoker_descendant(el, node) {
                return Some(self.top_layer.order.len());
            }
            cur = self.parent_element(el).ok().flatten();
        }
        None
    }

    /// Whether the popover's visibility state is "showing".
    pub fn is_popover_showing(&self, el: NodeId) -> bool {
        self.top_layer.popovers.contains(&el)
    }

    pub(crate) fn is_popover_showing_idx(&self, idx: u32) -> bool {
        !self.top_layer.popovers.is_empty() && self.top_layer.popovers.contains(&self.id_of(idx))
    }

    pub(crate) fn popover_attribute_changed(&mut self, idx: u32, old: Option<&str>, new: Option<&str>) {
        if self.is_popover_showing_idx(idx) && old.map(PopoverType::from_value) != new.map(PopoverType::from_value) {
            let el = self.id_of(idx);
            if !self.top_layer.changed_popovers.contains(&el) {
                self.top_layer.changed_popovers.push(el);
                self.touch_hook();
            }
        }
    }

    /// Whether a removal took an element out of fullscreen since the embedder last asked.
    pub fn has_removed_fullscreen(&self) -> bool {
        !self.top_layer.removed_fullscreen.is_empty()
    }

    /// The elements removals took out of fullscreen in `document`, for the embedder to queue
    /// the Fullscreen removing steps' `fullscreenchange`; other documents' stay queued.
    pub fn take_removed_fullscreen(&mut self, document: NodeId) -> Vec<NodeId> {
        let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.top_layer.removed_fullscreen).into_iter().partition(|&(d, _)| d == document);
        self.top_layer.removed_fullscreen = rest;
        mine.into_iter().map(|(_, el)| el).collect()
    }

    /// Whether a `dialog` element was ever created in this DOM: until then no dialog can be open.
    pub fn dialog_seen(&self) -> bool {
        self.dialog_seen
    }

    pub fn has_changed_popovers(&self) -> bool {
        !self.top_layer.changed_popovers.is_empty()
    }

    pub fn has_closed_dialogs(&self) -> bool {
        !self.top_layer.closed_dialogs.is_empty()
    }

    pub fn clear_closed_dialog(&mut self, el: NodeId) {
        self.top_layer.closed_dialogs.retain(|&e| e != el);
    }

    /// Return `<dialog>` elements whose `open` attribute was removed in `document`.
    pub fn take_closed_dialogs(&mut self, document: NodeId) -> Vec<NodeId> {
        let mut closed = Vec::new();
        for el in std::mem::take(&mut self.top_layer.closed_dialogs) {
            if self.node_document(el).ok() == Some(document) {
                closed.push(el);
            } else {
                self.top_layer.closed_dialogs.push(el);
            }
        }
        closed
    }

    /// Return showing elements belonging to this document. Nodes disconnected or
    /// collected since the mutation have already left the top layer.
    pub fn take_changed_popovers(&mut self, document: NodeId) -> Vec<NodeId> {
        let mut changed = Vec::new();
        for el in std::mem::take(&mut self.top_layer.changed_popovers) {
            if self.is_popover_showing(el) {
                if self.node_document(el).ok() == Some(document) {
                    changed.push(el);
                } else {
                    self.top_layer.changed_popovers.push(el);
                }
            }
        }
        changed
    }

    /// Pushes a showing popover on top of its popover stack.
    pub fn push_popover_stack(&mut self, el: NodeId, which: PopoverStack) {
        if self.top_layer.popovers.contains(&el) {
            let stack = self.top_layer.stack(which);
            stack.retain(|&e| e != el);
            stack.push(el);
        }
    }

    /// A popover stack, bottom first.
    pub fn popover_stack(&self, which: PopoverStack) -> &[NodeId] {
        match which {
            PopoverStack::Auto => &self.top_layer.auto_stack,
            PopoverStack::Hint => &self.top_layer.hint_stack,
        }
    }

    /// Records the element that showed a showing popover (its invoker).
    pub fn set_popover_invoker(&mut self, el: NodeId, invoker: Option<NodeId>) {
        self.top_layer.interest_button_invokers.remove(&el);
        let prev = self.top_layer.invokers.get(&el).copied();
        let next = match invoker {
            Some(i) if self.top_layer.popovers.contains(&el) => {
                self.top_layer.invokers.insert(el, i);
                Some(i)
            }
            _ => {
                self.top_layer.invokers.remove(&el);
                None
            }
        };
        if prev != next {
            self.bump();
            for inv in [prev, next].into_iter().flatten() {
                if let Ok(idx) = self.check(inv) {
                    self.note(crate::dom::Change::State(idx));
                }
            }
        }
    }

    /// Marks whether a showing popover's implicit anchor is its invoker's `::interest-button`.
    pub fn set_popover_interest_button_anchor(&mut self, el: NodeId, is_button: bool) {
        if is_button && self.top_layer.popovers.contains(&el) && self.top_layer.invokers.contains_key(&el) {
            if self.top_layer.interest_button_invokers.insert(el) {
                self.bump();
            }
        } else if self.top_layer.interest_button_invokers.remove(&el) {
            self.bump();
        }
    }

    /// The element that showed the showing popover `el`.
    pub fn popover_invoker(&self, el: NodeId) -> Option<NodeId> {
        self.top_layer.invokers.get(&el).copied()
    }

    /// Whether any showing popover has an invoker (sequential focus navigation's fast path).
    pub(crate) fn has_popover_invokers(&self) -> bool {
        !self.top_layer.invokers.is_empty()
    }

    /// Each showing popover with an invoker, and that invoker.
    pub(crate) fn popover_invoker_pairs(&self) -> Vec<(NodeId, NodeId)> {
        self.top_layer.invokers.iter().map(|(&popover, &invoker)| (popover, invoker)).collect()
    }

    pub fn popover_anchor_keys(&self) -> Vec<(u64, u64)> {
        use crate::snapshot::render_key;
        self.top_layer
            .invokers
            .iter()
            .map(|(&popover, &source)| {
                let tag = if self.top_layer.interest_button_invokers.contains(&popover) {
                    3u64 << 62
                } else {
                    0
                };
                (render_key(popover), render_key(source) | tag)
            })
            .collect()
    }

    /// Keeps `el` in the top layer when it next stops being modal or showing, until
    /// [`Dom::finish_top_layer_exit`]: an `overlay` transition keeps it rendered there
    /// (css-position-4 §4.1). Its popover stack and invoker go as usual.
    pub fn keep_in_top_layer(&mut self, el: NodeId) {
        if self.top_layer.rank_of(el).is_some() {
            self.top_layer.pending.insert(el);
        }
    }

    /// Takes `el`, kept by [`Dom::keep_in_top_layer`], out of the top layer if it is no longer
    /// modal or showing. Whether it left.
    pub fn finish_top_layer_exit(&mut self, el: NodeId) -> bool {
        if !self.top_layer.pending.remove(&el) {
            return false;
        }
        if self.top_layer.modal.contains(&el) || self.top_layer.popovers.contains(&el) {
            return false;
        }
        self.top_layer.exit(el);
        self.bump();
        true
    }

    /// The elements [`Dom::keep_in_top_layer`] keeps in the top layer that are no longer modal or
    /// showing.
    pub fn top_layer_leaving(&self) -> Vec<NodeId> {
        let tl = &self.top_layer;
        tl.pending.iter().copied().filter(|e| !tl.modal.contains(e) && !tl.popovers.contains(e)).collect()
    }

    /// The top layer, bottom first.
    pub fn top_layer(&self) -> &[NodeId] {
        &self.top_layer.order
    }

    /// The position of `el` in the top layer (0 at the bottom).
    pub(crate) fn top_layer_rank(&self, el: NodeId) -> Option<usize> {
        if self.top_layer.order.is_empty() {
            return None;
        }
        self.top_layer.rank_of(el)
    }

    pub fn in_top_layer(&self, el: NodeId) -> bool {
        self.top_layer_rank(el).is_some()
    }

    /// Whether `el` is inert: it or a shadow-including ancestor has the
    /// `inert` attribute, or a modal dialog / fullscreen element blocks its
    /// document and `el` is outside the topmost one.
    pub fn is_inert(&self, el: NodeId) -> bool {
        let Ok(start) = self.check(el) else { return false };
        let mut blocking_idx = None;
        if let Some(blocking) = self.topmost_blocking_in(self.n(start).owner_doc) {
            if let Ok(m) = self.check(blocking) {
                if !self.shadow_including_inclusive_ancestor(m, start) {
                    return true;
                }
                blocking_idx = Some(m);
            }
        }
        let mut i = start;
        loop {
            if self
                .n(i)
                .element()
                .is_some_and(|e| e.is_html() && e.attr_local(&markup5ever::local_name!("inert")).is_some())
            {
                return true;
            }
            if blocking_idx == Some(i) {
                return false;
            }
            let parent = self.n(i).parent;
            i = match &self.n(i).kind {
                crate::node::NodeKind::Fragment(f) if f.shadow.is_some() => f.host,
                _ if parent != crate::node::NIL => parent,
                _ => return false,
            };
        }
    }

    /// Whether the topmost modal dialog blocks `el` and `el` does not lead
    /// to it: in the dialog's document, neither inside the dialog nor a
    /// shadow-including ancestor of it. One empty-set check without a
    /// modal dialog.
    pub fn blocked_by_modal(&self, el: NodeId) -> bool {
        let Ok(e) = self.check(el) else { return false };
        let Some(modal) = self.topmost_modal_in(self.n(e).owner_doc) else { return false };
        let Ok(m) = self.check(modal) else { return false };
        !self.shadow_including_inclusive_ancestor(m, e)
            && !self.shadow_including_inclusive_ancestor(e, m)
    }

    /// Element `i` lost its `open` attribute: a modal dialog is no longer
    /// modal (it would otherwise keep its document inert while hidden), and
    /// any `<dialog>` closing via attribute removal queues close steps.
    pub(crate) fn top_layer_open_removed(&mut self, i: u32) {
        let is_dialog = self
            .n(i)
            .element()
            .is_some_and(|e| e.is_html() && e.name.local == markup5ever::local_name!("dialog"));
        if !is_dialog {
            return;
        }
        let id = self.id_of(i);
        if self.top_layer.modal.contains(&id) {
            let _ = self.set_modal(id, false);
        }
        if !self.top_layer.closed_dialogs.contains(&id) {
            self.top_layer.closed_dialogs.push(id);
        }
    }

    /// HTML removing steps: a removed dialog is no longer modal and a removed
    /// popover is hidden (no events), as are those inside the removed subtree.
    pub(crate) fn top_layer_before_remove(&mut self, node: u32) {
        if self.top_layer.modal.is_empty()
            && self.top_layer.popovers.is_empty()
            && self.top_layer.pending.is_empty()
            && self.top_layer.pickers.is_empty()
            && self.top_layer.fullscreen.is_empty()
            && self.top_layer.interest.is_empty()
            && self.top_layer.granted.is_empty()
        {
            return;
        }
        // The popovers this removal hides: those whose invokers they hold are hidden with them.
        let mut hidden: Vec<NodeId> = Vec::new();
        for i in self.shadow_including_subtree(node) {
            let id = self.id_of(i);
            // A removed element is no longer `:granted` (the bindings set it again on connecting).
            if !self.top_layer.granted.is_empty() && self.top_layer.granted.remove(&id) {
                self.bump();
            }
            if !self.top_layer.filtered_options.is_empty() && self.top_layer.filtered_options.remove(&id) {
                self.bump();
            }
            if !self.top_layer.active_options.is_empty() {
                let before = self.top_layer.active_options.len();
                self.top_layer.active_options.retain(|&owner, &mut opt| owner != id && opt != id);
                if self.top_layer.active_options.len() != before {
                    self.bump();
                }
            }
            // A removed invoker or target no longer has interest (no event; a handful of
            // invokers have interest at a time, so this is a scan of those only).
            if !self.top_layer.interest.is_empty() {
                let before = self.top_layer.interest.len();
                self.top_layer.interest.retain(|&s, &mut t| s != id && t != id);
                if self.top_layer.interest.len() != before {
                    self.bump();
                }
            }
            // Fullscreen "removing steps": a removed element is no longer fullscreen (its
            // document's fullscreen stack drops it when next read).
            if self.top_layer.fullscreen.contains(&id) {
                // The document it was fullscreen in is read before the removal moves it on
                // (adopting into another document removes it from this one first).
                if let Ok(doc) = self.node_document(id) {
                    self.top_layer.removed_fullscreen.push((doc, id));
                    self.touch_hook();
                }
                self.top_layer.fullscreen.remove(&id);
                // ...and no longer in the top layer (unless it is also a modal dialog or showing
                // popover, whose own steps below take it out).
                if !self.top_layer.modal.contains(&id) && !self.top_layer.popovers.contains(&id) {
                    self.top_layer.exit(id);
                }
                self.bump();
            }
            // A removed select's or input's picker closes.
            if self.top_layer.pickers.contains(&id) {
                let _ = self.set_select_picker_open(id, false);
            }
            if self.top_layer.input_pickers.contains(&id) {
                let _ = self.set_input_picker_open(id, false);
            }
            if self.top_layer.pending.remove(&id) {
                self.top_layer.exit(id);
                self.bump();
            }
            let was_modal = self.top_layer.modal.remove(&id);
            // HTML "hide popover" (no events) of a removed showing popover closes the popovers
            // above it in its stack first.
            if self.top_layer.popovers.contains(&id) {
                for which in [PopoverStack::Auto, PopoverStack::Hint] {
                    let stack = self.top_layer.stack(which);
                    if let Some(at) = stack.iter().position(|&e| e == id) {
                        let above: Vec<NodeId> = stack[at + 1..].to_vec();
                        for el in above.into_iter().rev() {
                            self.top_layer.popovers.remove(&el);
                            self.top_layer.leave(el);
                            hidden.push(el);
                        }
                    }
                }
            }
            let was_showing = self.top_layer.popovers.remove(&id);
            if was_showing {
                hidden.push(id);
            }
            if was_modal || was_showing {
                self.top_layer.leave(id);
                self.bump();
            }
        }
        // Popovers invoked from inside a popover this removal hid (a hint whose invoker was in a
        // removed auto popover) are hidden with it, and those invoked from them. Removing only an
        // invoker closes nothing (WPT popovers/popover-target-element-disabled).
        while !hidden.is_empty() {
            let holders: Vec<u32> = hidden.iter().filter_map(|&h| self.check(h).ok()).collect();
            let invoked: Vec<NodeId> = self
                .top_layer
                .invokers
                .iter()
                .filter(|(_, invoker)| {
                    self.check(**invoker)
                        .is_ok_and(|inv| holders.iter().any(|&h| self.shadow_including_inclusive_ancestor(h, inv)))
                })
                .map(|(popover, _)| *popover)
                .filter(|popover| self.top_layer.popovers.contains(popover))
                .collect();
            for &el in &invoked {
                self.top_layer.popovers.remove(&el);
                self.top_layer.leave(el);
            }
            if !invoked.is_empty() {
                self.bump();
            }
            hidden = invoked;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::DocumentKind;

    #[test]
    fn interest_state_is_set_replaced_and_dropped_with_its_nodes() {
        let mut dom = Dom::new();
        let doc = dom.create_document(DocumentKind::Html, "about:blank");
        let first = dom.create_element(doc, "button").unwrap();
        let second = dom.create_element(doc, "button").unwrap();
        let target = dom.create_element(doc, "div").unwrap();
        let other = dom.create_element(doc, "div").unwrap();
        dom.set_interest(first, Some(target)).unwrap();
        dom.set_interest(second, Some(target)).unwrap();
        assert_eq!(dom.interest_target_of(first), Some(target));
        assert_eq!(dom.interest_sources_of(target).len(), 2);
        // An invoker has one target at a time.
        dom.set_interest(first, Some(other)).unwrap();
        assert_eq!(dom.interest_sources_of(target), vec![second]);
        assert_eq!(dom.interest_sources_of(other), vec![first]);
        dom.set_interest(second, None).unwrap();
        assert_eq!(dom.interest_target_of(second), None);
        // The removing steps drop the interest of a removed invoker.
        let first_idx = dom.check(first).unwrap();
        dom.top_layer_before_remove(first_idx);
        assert_eq!(dom.interest_target_of(first), None);
    }

    #[test]
    fn granted_state_follows_set_granted_and_ends_with_the_node() {
        let mut dom = Dom::new();
        let doc = dom.create_document(DocumentKind::Html, "about:blank");
        let el = dom.create_element(doc, "geolocation").unwrap();
        let idx = dom.check(el).unwrap();
        assert!(!dom.is_granted_idx(idx));
        dom.set_granted(el, true).unwrap();
        assert!(dom.is_granted_idx(idx));
        dom.set_granted(el, false).unwrap();
        assert!(!dom.is_granted_idx(idx));
        dom.set_granted(el, true).unwrap();
        dom.top_layer_before_remove(idx);
        assert!(!dom.is_granted_idx(idx));
    }

    #[test]
    fn dropping_stale_popover_exposes_next_stack_entry() {
        let mut dom = Dom::new();
        let doc = dom.create_document(DocumentKind::Html, "about:blank");
        let next = dom.create_element(doc, "div").unwrap();
        let stale = dom.create_element(doc, "div").unwrap();
        for popover in [next, stale] {
            dom.set_popover_showing(popover, true).unwrap();
            dom.push_popover_stack(popover, PopoverStack::Auto);
        }
        dom.set_popover_invoker(stale, Some(next));
        assert!(dom.top_layer.popovers.remove(&stale));

        dom.set_popover_showing(stale, false).unwrap();
        assert_eq!(dom.popover_stack(PopoverStack::Auto), [next, stale]);

        dom.drop_popover(stale);
        assert_eq!(dom.popover_stack(PopoverStack::Auto), [next]);
        assert_eq!(dom.top_layer(), [next]);
        assert_eq!(dom.popover_invoker(stale), None);
        assert!(dom.is_popover_showing(next));
    }

    #[test]
    fn each_document_has_its_own_picture_in_picture_element() {
        let mut dom = Dom::new();
        let doc = dom.create_document(DocumentKind::Html, "about:blank");
        let other = dom.create_document(DocumentKind::Html, "about:blank");
        let first = dom.create_element(doc, "video").unwrap();
        let second = dom.create_element(doc, "video").unwrap();
        let framed = dom.create_element(other, "video").unwrap();
        assert_eq!(dom.picture_in_picture_element(doc), None);
        dom.set_picture_in_picture(first, true).unwrap();
        dom.set_picture_in_picture(framed, true).unwrap();
        assert_eq!(dom.picture_in_picture_element(doc), Some(first));
        assert_eq!(dom.picture_in_picture_element(other), Some(framed));
        // An element that is not in it leaving changes nothing.
        dom.set_picture_in_picture(second, false).unwrap();
        assert_eq!(dom.picture_in_picture_element(doc), Some(first));
        // A second element takes the document's place, not the other document's.
        dom.set_picture_in_picture(second, true).unwrap();
        assert_eq!(dom.picture_in_picture_element(doc), Some(second));
        assert_eq!(dom.picture_in_picture_element(other), Some(framed));
        dom.set_picture_in_picture(second, false).unwrap();
        assert_eq!(dom.picture_in_picture_element(doc), None);
        assert_eq!(dom.picture_in_picture_element(other), Some(framed));
    }
}
